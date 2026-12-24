//! Pure synchronous state machine translating Codex `app-server` wire frames into [`DriverEvent`]s.
//!
//! Designed with zero I/O dependencies so both `A1.1` offline fixture replay tests and `A1.2` live
//! `codex app-server --stdio` sessions share the exact same deterministic translation logic.

mod approvals;
mod auto_review;
mod item_decoders;
mod items;
mod wire;

use std::collections::{HashMap, HashSet, VecDeque};

use harn_protocol::{
    AgentActivity, ApprovalId, AssistantMessagePhase, ContextCompactionPhase, FileChangeEntry,
    PlanStep, PlanStepStatus, QuotaSnapshot, TurnId,
};
use serde_json::Value;

use crate::codex::frame::{
    CodexInboundFrame, CodexOutboundFrame, CodexRpcResponse, CodexServerNotification, CodexWireId,
    decode_inbound_line,
};
use crate::codex::permission::{
    CodexApprovalPolicy, CodexApprovalsReviewer, CodexExpectedPermissions, CodexPermissionMode,
    CodexSandboxMode, reported_codex_permission_mode,
};
use crate::codex::protocol::{
    CodexAccountReadResult, CodexInitializeResult, METHOD_ACCOUNT_RATE_LIMITS_READ,
    METHOD_ACCOUNT_READ, METHOD_INITIALIZE, METHOD_THREAD_DELETE, METHOD_THREAD_RESUME,
    METHOD_THREAD_START, METHOD_TURN_INTERRUPT, METHOD_TURN_START, NOTIF_AGENT_MESSAGE_DELTA,
    NOTIF_AUTO_APPROVAL_REVIEW_COMPLETED, NOTIF_AUTO_APPROVAL_REVIEW_STARTED,
    NOTIF_COMMAND_OUTPUT_DELTA, NOTIF_ERROR, NOTIF_ITEM_COMPLETED, NOTIF_ITEM_STARTED,
    NOTIF_MCP_TOOL_CALL_PROGRESS, NOTIF_RATE_LIMITS_UPDATED, NOTIF_REASONING_SUMMARY_PART_ADDED,
    NOTIF_REASONING_SUMMARY_TEXT_DELTA, NOTIF_SERVER_REQUEST_RESOLVED, NOTIF_THREAD_COMPACTED,
    NOTIF_THREAD_STARTED, NOTIF_THREAD_STATUS_CHANGED, NOTIF_TOKEN_USAGE_UPDATED,
    NOTIF_TURN_COMPLETED, NOTIF_TURN_DIFF_UPDATED, NOTIF_TURN_PLAN_UPDATED, NOTIF_TURN_STARTED,
    parse_quota_snapshot, parse_thread_envelope_result, parse_turn_start_result,
};
use crate::driver::AuthStatus;
use crate::error::DriverError;
use crate::event::{DriverEvent, ToolCallKind, TurnFailure, TurnFailureKind};

pub use approvals::approval_id_for_server_request;

use approvals::PendingServerRequest;
use auto_review::{DirectAutoReviewScope, RecordedAutoReview};
use wire::{
    RawErrorNotificationParams, RawPlanStatus, RawServerRequestResolvedParams,
    RawThreadStatusChangedParams, RawTokenUsageUpdatedParams, RawTurnCompletedParams,
    RawTurnDiffUpdatedParams, RawTurnPlan, RawTurnStartedParams,
};

/// Observed Codex thread status from `thread/status/changed` notifications.
///
/// Informational only: `turn/completed` (not `thread/status/changed -> idle`) is the authoritative
/// turn completion boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CodexThreadStatus {
    /// Thread is idle or status has not been reported yet.
    #[default]
    Idle,
    /// Thread is actively executing a turn.
    Active {
        /// Whether Codex signaled `"waitingOnApproval"` in `activeFlags`.
        waiting_on_approval: bool,
        /// Whether Codex signaled `"waitingOnUserInput"` in `activeFlags`.
        waiting_on_user_input: bool,
    },
    /// Thread entered a terminal system error state (`{"type": "systemError"}`).
    SystemError,
    /// Thread is not loaded (for example, after `thread/delete`).
    NotLoaded,
}

/// Kind of in-flight client RPC request awaiting a correlated [`CodexRpcResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PendingClientRequest {
    /// `initialize` handshake request.
    Initialize,
    /// `account/read` auth probe.
    AccountRead,
    /// `account/rateLimits/read` quota probe.
    RateLimitsRead,
    /// `thread/start` session creation.
    ThreadStart {
        /// Explicitly requested permission axes to verify against Codex's effective response
        /// (all `None` for `own`; `approvals_reviewer: None` for `full-access`).
        expected_permissions: CodexExpectedPermissions,
    },
    /// `thread/resume` session rehydration.
    ThreadResume {
        /// Explicitly requested permission axes to verify against Codex's effective response
        /// (all `None` for `own`; `approvals_reviewer: None` for `full-access`).
        expected_permissions: CodexExpectedPermissions,
    },
    /// `thread/delete` thread removal.
    ThreadDelete,
    /// `turn/start` bound to a canonical Harn [`TurnId`].
    TurnStart {
        /// Canonical Harn turn identifier to associate with Codex's provider turn ID.
        turn_id: TurnId,
    },
    /// `turn/interrupt` for an active Harn [`TurnId`].
    TurnInterrupt {
        /// Canonical Harn turn identifier being interrupted.
        turn_id: TurnId,
    },
    /// Any other client RPC method whose response is ignored by the translator.
    Other {
        /// Raw RPC method name.
        method: String,
    },
}

/// Pure synchronous state machine converting Codex wire frames into normalized [`DriverEvent`]s.
///
/// Tracks:
/// - Independent client-request and server-request ID maps (preventing ID collision starting at `0`)
/// - Bidirectional `provider_turn_id <-> TurnId` mapping
/// - In-flight `fileChange` items keyed by `itemId` for joining diffs onto `fileChange` approvals
/// - In-flight `agentMessage` phases (`commentary` vs `final_answer`) for delta attribution
/// - Sparse-merged [`QuotaSnapshot`] cache
/// - Buffered non-retryable terminal errors deduplicated onto `turn/completed(status="failed")`
#[derive(Debug, Default)]
pub struct CodexTranslator {
    initialize_info: Option<CodexInitializeResult>,
    provider_thread_id: Option<String>,
    effective_approval_policy: Option<String>,
    effective_sandbox_type: Option<String>,
    approvals_reviewer: Option<String>,
    hydrated_turn_count: usize,
    thread_status: CodexThreadStatus,
    /// Scopes login commands to the credentials used by this session.
    pub(super) isolated_home: Option<std::path::PathBuf>,
    auth_status: Option<AuthStatus>,
    quota_snapshot: Option<QuotaSnapshot>,
    pending_client_requests: HashMap<CodexWireId, PendingClientRequest>,
    awaiting_turn_starts: VecDeque<TurnId>,
    provider_to_harn_turn: HashMap<String, TurnId>,
    harn_to_provider_turn: HashMap<TurnId, String>,
    pending_server_requests: HashMap<CodexWireId, PendingServerRequest>,
    approval_to_server_request: HashMap<ApprovalId, CodexWireId>,
    turn: TurnTranslationState,
    synthetic_compaction_seq: u64,
    outbound_responses: VecDeque<CodexOutboundFrame>,
}

#[derive(Debug, Default)]
struct TurnTranslationState {
    // MCP elicitations may omit turnId even during a live turn.
    active_id: Option<TurnId>,
    in_flight_file_changes: HashMap<String, Vec<FileChangeEntry>>,
    in_flight_agent_phases: HashMap<String, AssistantMessagePhase>,
    in_flight_tool_items: HashMap<String, (ToolCallKind, String, Option<Value>)>,
    in_flight_compaction_items: Vec<(String, TurnId)>,
    context_compaction_item_turns: HashSet<String>,
    emitted_sub_agent_activities: HashMap<String, AgentActivity>,
    completed_auto_reviews: HashMap<(DirectAutoReviewScope, String), RecordedAutoReview>,
    completed_stdin_auto_reviews: HashMap<(String, String, String), RecordedAutoReview>,
    pending_terminal_errors: HashMap<String, TurnFailure>,
}

impl CodexTranslator {
    /// Creates a fresh [`CodexTranslator`] with empty session state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns metadata from the completed `initialize` handshake, if received.
    #[must_use]
    pub const fn initialize_info(&self) -> Option<&CodexInitializeResult> {
        self.initialize_info.as_ref()
    }

    /// Returns the provider-native Codex thread identifier once established.
    #[must_use]
    pub fn provider_thread_id(&self) -> Option<&str> {
        self.provider_thread_id.as_deref()
    }

    /// Returns the effective `approvalPolicy` reported by Codex on `thread/start` or `thread/resume`.
    #[must_use]
    pub fn effective_approval_policy(&self) -> Option<&str> {
        self.effective_approval_policy.as_deref()
    }

    /// Returns the effective sandbox type reported by Codex on `thread/start` or `thread/resume`.
    #[must_use]
    pub fn effective_sandbox_type(&self) -> Option<&str> {
        self.effective_sandbox_type.as_deref()
    }

    /// Returns the `approvalsReviewer` value reported by Codex on `thread/start` or `thread/resume`.
    #[must_use]
    pub fn approvals_reviewer(&self) -> Option<&str> {
        self.approvals_reviewer.as_deref()
    }

    /// Honestly maps Codex's effective thread policy readback into a [`CodexPermissionMode`], or
    /// `None` when custom `config.toml` settings do not exactly match a named mode.
    #[must_use]
    pub fn reported_permission_mode(&self) -> Option<CodexPermissionMode> {
        reported_codex_permission_mode(
            self.effective_approval_policy.as_deref(),
            self.effective_sandbox_type.as_deref(),
            self.approvals_reviewer.as_deref(),
        )
    }

    /// Returns the number of hydrated turns reported by `thread/resume`.
    #[must_use]
    pub const fn hydrated_turn_count(&self) -> usize {
        self.hydrated_turn_count
    }

    /// Returns the last observed Codex thread status from `thread/status/changed`.
    #[must_use]
    pub const fn thread_status(&self) -> &CodexThreadStatus {
        &self.thread_status
    }

    /// Returns the latest probed [`AuthStatus`] from `account/read`, if received.
    #[must_use]
    pub const fn auth_status(&self) -> Option<&AuthStatus> {
        self.auth_status.as_ref()
    }

    /// Returns the latest sparse-merged [`QuotaSnapshot`], if any quota frame has been seen.
    #[must_use]
    pub const fn quota_snapshot(&self) -> Option<&QuotaSnapshot> {
        self.quota_snapshot.as_ref()
    }

    /// Resolves a canonical Harn [`TurnId`] to Codex's provider-native turn identifier.
    #[must_use]
    pub fn provider_turn_id(&self, turn_id: &TurnId) -> Option<&str> {
        self.harn_to_provider_turn.get(turn_id).map(String::as_str)
    }

    /// Resolves a provider-native Codex turn identifier to its canonical Harn [`TurnId`].
    #[must_use]
    pub fn harn_turn_id(&self, provider_turn_id: &str) -> Option<&TurnId> {
        self.provider_to_harn_turn.get(provider_turn_id)
    }

    /// Returns the number of currently unresolved server approval / user-input requests.
    #[must_use]
    pub fn pending_approval_count(&self) -> usize {
        self.pending_server_requests.len()
    }

    /// Returns the number of currently in-flight client RPC requests awaiting responses.
    #[must_use]
    pub fn pending_client_request_count(&self) -> usize {
        self.pending_client_requests.len()
    }

    /// Registers an outbound client RPC request so its later response is routed accurately.
    pub fn register_client_request(&mut self, id: CodexWireId, request: PendingClientRequest) {
        if let PendingClientRequest::TurnStart { turn_id } = &request {
            self.awaiting_turn_starts.push_back(turn_id.clone());
        }
        if let Some(PendingClientRequest::TurnStart { turn_id }) =
            self.pending_client_requests.insert(id, request)
            && let Some(pos) = self
                .awaiting_turn_starts
                .iter()
                .position(|existing| existing == &turn_id)
        {
            self.awaiting_turn_starts.remove(pos);
        }
    }

    /// Registers an outbound [`CodexOutboundFrame`] if it is a client RPC request.
    ///
    /// For `turn/start` requests, `turn_id` must supply the canonical Harn [`TurnId`] to bind to
    /// Codex's returned provider turn ID.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Protocol`] if a `turn/start` request is registered without a `turn_id`.
    pub fn register_outbound_frame(
        &mut self,
        frame: &CodexOutboundFrame,
        turn_id: Option<TurnId>,
    ) -> Result<(), DriverError> {
        let CodexOutboundFrame::ClientRequest { id, method, params } = frame else {
            return Ok(());
        };
        let expected_permissions = CodexExpectedPermissions {
            approval_policy: params
                .as_ref()
                .and_then(|p| p.get("approvalPolicy"))
                .and_then(Value::as_str)
                .and_then(CodexApprovalPolicy::from_wire_value),
            sandbox: params
                .as_ref()
                .and_then(|p| p.get("sandbox"))
                .and_then(Value::as_str)
                .and_then(CodexSandboxMode::from_wire_value),
            approvals_reviewer: params
                .as_ref()
                .and_then(|p| p.get("approvalsReviewer"))
                .and_then(Value::as_str)
                .and_then(CodexApprovalsReviewer::from_wire_value),
        };
        let pending = match method.as_str() {
            METHOD_INITIALIZE => PendingClientRequest::Initialize,
            METHOD_ACCOUNT_READ => PendingClientRequest::AccountRead,
            METHOD_ACCOUNT_RATE_LIMITS_READ => PendingClientRequest::RateLimitsRead,
            METHOD_THREAD_START => PendingClientRequest::ThreadStart {
                expected_permissions,
            },
            METHOD_THREAD_RESUME => PendingClientRequest::ThreadResume {
                expected_permissions,
            },
            METHOD_THREAD_DELETE => PendingClientRequest::ThreadDelete,
            METHOD_TURN_START => {
                let turn_id = turn_id.ok_or_else(|| {
                    DriverError::protocol("registering `turn/start` requires a canonical TurnId")
                })?;
                PendingClientRequest::TurnStart { turn_id }
            }
            METHOD_TURN_INTERRUPT => match turn_id {
                Some(turn_id) => PendingClientRequest::TurnInterrupt { turn_id },
                None => PendingClientRequest::Other {
                    method: method.clone(),
                },
            },
            _ => PendingClientRequest::Other {
                method: method.clone(),
            },
        };
        self.register_client_request(id.clone(), pending);
        Ok(())
    }

    /// Drains automatic replies for non-blocking questions and unsupported server requests.
    #[must_use]
    pub fn drain_outbound_responses(&mut self) -> Vec<CodexOutboundFrame> {
        self.outbound_responses.drain(..).collect()
    }

    /// Takes a buffered non-retryable terminal error for `turn_id` if the stream terminated
    /// unexpectedly before `turn/completed` arrived.
    #[must_use]
    pub fn take_pending_terminal_error(&mut self, turn_id: &TurnId) -> Option<TurnFailure> {
        let provider_id = self.harn_to_provider_turn.get(turn_id)?.clone();
        self.turn.pending_terminal_errors.remove(&provider_id)
    }

    /// Decodes a single inbound NDJSON line and feeds it into the state machine.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Protocol`] on malformed JSON or framing, or [`DriverError::ProviderRpc`]
    /// if the frame is a JSON-RPC error response to a client request.
    pub fn feed_inbound_line(&mut self, line: &str) -> Result<Vec<DriverEvent>, DriverError> {
        let frame = decode_inbound_line(line)?;
        self.feed_inbound_frame(frame)
    }

    /// Feeds a decoded [`CodexInboundFrame`] into the state machine, returning zero or more
    /// normalized [`DriverEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Protocol`] if a known method carries malformed required fields, or
    /// [`DriverError::ProviderRpc`] if the server returned an error response to a client request.
    pub fn feed_inbound_frame(
        &mut self,
        frame: CodexInboundFrame,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        match frame {
            CodexInboundFrame::ClientResponse(resp) => self.handle_client_response(resp),
            CodexInboundFrame::ServerRequest(req) => self.handle_server_request(req),
            CodexInboundFrame::ServerNotification(notif) => self.handle_server_notification(notif),
        }
    }

    fn bind_turn_ids(&mut self, provider_turn_id: String, turn_id: TurnId) {
        if let Some(pos) = self
            .awaiting_turn_starts
            .iter()
            .position(|id| id == &turn_id)
        {
            self.awaiting_turn_starts.remove(pos);
        }
        self.harn_to_provider_turn
            .insert(turn_id.clone(), provider_turn_id.clone());
        self.provider_to_harn_turn.insert(provider_turn_id, turn_id);
    }

    fn resolve_or_bind_turn_start(
        &mut self,
        provider_turn_id: &str,
    ) -> Result<TurnId, DriverError> {
        if let Some(existing) = self.provider_to_harn_turn.get(provider_turn_id) {
            return Ok(existing.clone());
        }
        if let Some(pending) = self.awaiting_turn_starts.pop_front() {
            self.bind_turn_ids(provider_turn_id.to_owned(), pending.clone());
            return Ok(pending);
        }
        self.resolve_or_fallback_turn_id(provider_turn_id)
    }

    fn resolve_or_fallback_turn_id(
        &mut self,
        provider_turn_id: &str,
    ) -> Result<TurnId, DriverError> {
        if let Some(existing) = self.provider_to_harn_turn.get(provider_turn_id) {
            return Ok(existing.clone());
        }
        let fallback = TurnId::try_new(provider_turn_id).map_err(|err| {
            DriverError::protocol(format!(
                "invalid provider turnId `{provider_turn_id}` for fallback TurnId: {err}"
            ))
        })?;
        self.bind_turn_ids(provider_turn_id.to_owned(), fallback.clone());
        Ok(fallback)
    }

    fn merge_and_emit_quota(&mut self, incoming: QuotaSnapshot) -> DriverEvent {
        let snapshot = if let Some(existing) = &mut self.quota_snapshot {
            existing.merge_sparse(incoming);
            existing.clone()
        } else {
            let mut fresh = QuotaSnapshot::default();
            fresh.merge_sparse(incoming);
            self.quota_snapshot = Some(fresh.clone());
            fresh
        };
        DriverEvent::QuotaUpdated { snapshot }
    }

    fn handle_client_response(
        &mut self,
        resp: CodexRpcResponse,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let pending = resp
            .id()
            .and_then(|id| self.pending_client_requests.remove(id));

        let result = match resp {
            CodexRpcResponse::Ok { result, .. } => result,
            CodexRpcResponse::Err { error, .. } => {
                if let Some(PendingClientRequest::TurnStart { turn_id }) = pending
                    && let Some(pos) = self
                        .awaiting_turn_starts
                        .iter()
                        .position(|id| id == &turn_id)
                {
                    self.awaiting_turn_starts.remove(pos);
                }
                return Err(DriverError::ProviderRpc {
                    code: error.code,
                    message: error.message,
                });
            }
        };

        let Some(pending) = pending else {
            return Ok(Vec::new());
        };

        match pending {
            PendingClientRequest::Initialize => {
                let parsed: CodexInitializeResult =
                    serde_json::from_value(result).map_err(|err| {
                        DriverError::protocol_json("failed to decode codex initialize result", err)
                    })?;
                self.initialize_info = Some(parsed);
                Ok(Vec::new())
            }
            PendingClientRequest::AccountRead => {
                let parsed: CodexAccountReadResult =
                    serde_json::from_value(result).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode codex account/read result",
                            err,
                        )
                    })?;
                self.auth_status = Some(parsed.to_auth_status(self.isolated_home.as_deref()));
                Ok(Vec::new())
            }
            PendingClientRequest::RateLimitsRead => {
                let snapshot = parse_quota_snapshot(result)?;
                Ok(vec![self.merge_and_emit_quota(snapshot)])
            }
            PendingClientRequest::ThreadStart {
                expected_permissions,
            } => {
                let parsed = parse_thread_envelope_result(result)?;
                expected_permissions.verify_response(
                    parsed.approval_policy.as_deref(),
                    parsed.sandbox_type.as_deref(),
                    parsed.approvals_reviewer.as_deref(),
                )?;
                self.provider_thread_id = Some(parsed.thread_id);
                self.effective_approval_policy = parsed.approval_policy;
                self.effective_sandbox_type = parsed.sandbox_type;
                self.approvals_reviewer = parsed.approvals_reviewer;
                Ok(Vec::new())
            }
            PendingClientRequest::ThreadResume {
                expected_permissions,
            } => {
                let parsed = parse_thread_envelope_result(result)?;
                expected_permissions.verify_response(
                    parsed.approval_policy.as_deref(),
                    parsed.sandbox_type.as_deref(),
                    parsed.approvals_reviewer.as_deref(),
                )?;
                self.provider_thread_id = Some(parsed.thread_id);
                self.effective_approval_policy = parsed.approval_policy;
                self.effective_sandbox_type = parsed.sandbox_type;
                self.approvals_reviewer = parsed.approvals_reviewer;
                self.hydrated_turn_count = parsed.hydrated_turn_count;
                Ok(Vec::new())
            }
            PendingClientRequest::ThreadDelete => {
                self.provider_thread_id = None;
                self.thread_status = CodexThreadStatus::NotLoaded;
                Ok(Vec::new())
            }
            PendingClientRequest::TurnStart { turn_id } => {
                let provider_turn_id = parse_turn_start_result(result)?;
                self.turn.active_id = Some(turn_id.clone());
                self.bind_turn_ids(provider_turn_id, turn_id);
                Ok(Vec::new())
            }
            PendingClientRequest::TurnInterrupt { .. } | PendingClientRequest::Other { .. } => {
                Ok(Vec::new())
            }
        }
    }

    fn handle_server_notification(
        &mut self,
        notif: CodexServerNotification,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let params = notif.params.unwrap_or(Value::Null);
        match notif.method.as_str() {
            NOTIF_THREAD_STARTED | NOTIF_REASONING_SUMMARY_PART_ADDED => Ok(Vec::new()),
            NOTIF_THREAD_STATUS_CHANGED => {
                self.handle_thread_status_changed(params)?;
                Ok(Vec::new())
            }
            NOTIF_TURN_STARTED => self.handle_turn_started(params),
            NOTIF_ITEM_STARTED => self.handle_item_started(params),
            NOTIF_AGENT_MESSAGE_DELTA => self.handle_agent_message_delta(params),
            NOTIF_REASONING_SUMMARY_TEXT_DELTA => self.handle_reasoning_delta(params),
            NOTIF_COMMAND_OUTPUT_DELTA => self.handle_command_output_delta(params),
            NOTIF_MCP_TOOL_CALL_PROGRESS => self.handle_mcp_tool_call_progress(params),
            NOTIF_THREAD_COMPACTED => self.handle_thread_compacted(params),
            NOTIF_AUTO_APPROVAL_REVIEW_STARTED => Self::handle_auto_approval_review_started(params),
            NOTIF_AUTO_APPROVAL_REVIEW_COMPLETED => {
                self.handle_auto_approval_review_completed(params)
            }
            NOTIF_ITEM_COMPLETED => self.handle_item_completed(params),
            NOTIF_TURN_PLAN_UPDATED => {
                let parsed: RawTurnPlan = serde_json::from_value(params).map_err(|err| {
                    DriverError::protocol_json("failed to decode turn/plan/updated params", err)
                })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let steps = parsed
                    .plan
                    .into_iter()
                    .map(|entry| PlanStep {
                        step: entry.step,
                        status: match entry.status {
                            RawPlanStatus::Pending => PlanStepStatus::Pending,
                            RawPlanStatus::InProgress => PlanStepStatus::InProgress,
                            RawPlanStatus::Completed => PlanStepStatus::Completed,
                        },
                    })
                    .collect();
                Ok(vec![DriverEvent::PlanUpdated {
                    turn_id,
                    steps,
                    explanation: parsed.explanation,
                }])
            }
            NOTIF_TURN_DIFF_UPDATED => self.handle_turn_diff_updated(params),
            NOTIF_TOKEN_USAGE_UPDATED => self.handle_token_usage_updated(params),
            NOTIF_RATE_LIMITS_UPDATED => {
                let snapshot = parse_quota_snapshot(params)?;
                Ok(vec![self.merge_and_emit_quota(snapshot)])
            }
            NOTIF_SERVER_REQUEST_RESOLVED => self.handle_server_request_resolved(params),
            NOTIF_ERROR => self.handle_error_notification(params),
            NOTIF_TURN_COMPLETED => self.handle_turn_completed(params),
            other => {
                tracing::debug!(method = other, "ignoring non-chat Codex notification");
                Ok(Vec::new())
            }
        }
    }

    fn handle_thread_status_changed(&mut self, params: Value) -> Result<(), DriverError> {
        let parsed: RawThreadStatusChangedParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json("failed to decode thread/status/changed params", err)
            })?;
        self.thread_status = match parsed.status.status_type.as_str() {
            "idle" => CodexThreadStatus::Idle,
            "active" => CodexThreadStatus::Active {
                waiting_on_approval: parsed
                    .status
                    .active_flags
                    .iter()
                    .any(|f| f == "waitingOnApproval"),
                waiting_on_user_input: parsed
                    .status
                    .active_flags
                    .iter()
                    .any(|f| f == "waitingOnUserInput"),
            },
            "systemError" => CodexThreadStatus::SystemError,
            "notLoaded" => CodexThreadStatus::NotLoaded,
            other => {
                tracing::debug!(status = other, "ignoring unrecognized Codex thread status");
                self.thread_status.clone()
            }
        };
        Ok(())
    }

    fn handle_turn_started(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawTurnStartedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode turn/started params", err)
        })?;
        if self.provider_thread_id.is_none()
            && let Some(thread_id) = parsed.thread_id
        {
            self.provider_thread_id = Some(thread_id);
        }
        let provider_turn_id = parsed.turn.id;
        let turn_id = self.resolve_or_bind_turn_start(&provider_turn_id)?;
        self.turn.active_id = Some(turn_id.clone());
        Ok(vec![DriverEvent::TurnStarted {
            turn_id,
            provider_turn_id: Some(provider_turn_id),
        }])
    }

    fn handle_turn_diff_updated(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawTurnDiffUpdatedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode turn/diff/updated params", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        Ok(vec![DriverEvent::TurnDiffUpdated {
            turn_id,
            diff: parsed.diff,
        }])
    }

    fn handle_token_usage_updated(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawTokenUsageUpdatedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode thread/tokenUsage/updated params", err)
        })?;
        // Only attach a Harn TurnId when already bound — rehydrated usage from a prior turn
        // during `thread/resume` legitimately reports `turn_id: None` rather than stealing an
        // awaiting new turn's ID.
        let turn_id = parsed
            .turn_id
            .as_deref()
            .and_then(|id| self.provider_to_harn_turn.get(id))
            .cloned();
        let usage = parsed.token_usage.into_usage_report();
        Ok(vec![DriverEvent::UsageReported { turn_id, usage }])
    }

    fn handle_server_request_resolved(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawServerRequestResolvedParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json("failed to decode serverRequest/resolved params", err)
            })?;
        let Some(pending) = self.pending_server_requests.remove(&parsed.request_id) else {
            return Ok(Vec::new());
        };
        self.approval_to_server_request.remove(&pending.approval_id);
        Ok(vec![DriverEvent::ApprovalResolved {
            turn_id: pending.turn_id,
            approval_id: pending.approval_id,
        }])
    }

    fn handle_error_notification(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawErrorNotificationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode codex error notification params", err)
        })?;

        if parsed.will_retry {
            let turn_id = parsed
                .turn_id
                .as_deref()
                .and_then(|id| self.provider_to_harn_turn.get(id))
                .cloned();
            return Ok(vec![DriverEvent::TransientError {
                turn_id,
                message: parsed.error.message,
                additional_details: parsed.error.additional_details,
            }]);
        }

        // Terminal error: buffer for deduplication with the immediately following
        // `turn/completed(status="failed")` barrier.
        let cached_reset = self
            .quota_snapshot
            .as_ref()
            .and_then(QuotaSnapshot::earliest_reset_at_ms);
        let failure = parsed
            .error
            .into_turn_failure(cached_reset, self.isolated_home.as_deref());
        if let Some(provider_turn_id) = parsed.turn_id {
            self.turn
                .pending_terminal_errors
                .insert(provider_turn_id, failure);
        }
        Ok(Vec::new())
    }

    fn handle_turn_completed(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawTurnCompletedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode turn/completed params", err)
        })?;
        let provider_turn_id = parsed.turn.id;
        let turn_id = self.resolve_or_fallback_turn_id(&provider_turn_id)?;
        let buffered_failure = self.turn.pending_terminal_errors.remove(&provider_turn_id);
        let duration_ms = parsed.turn.duration_ms;

        let lingering_compactions = std::mem::take(&mut self.turn.in_flight_compaction_items);
        self.turn = TurnTranslationState::default();
        self.pending_server_requests.retain(|_, pending| {
            if pending.turn_id.as_ref() == Some(&turn_id) {
                self.approval_to_server_request.remove(&pending.approval_id);
                false
            } else {
                true
            }
        });

        let mut events = Vec::new();
        if parsed.turn.status == "interrupted" {
            for (activity_id, compaction_turn_id) in lingering_compactions {
                events.push(DriverEvent::AgentActivity {
                    turn_id: compaction_turn_id,
                    activity_id,
                    activity: AgentActivity::ContextCompaction {
                        phase: ContextCompactionPhase::Interrupted,
                    },
                });
            }
        }

        let event = match parsed.turn.status.as_str() {
            "completed" => DriverEvent::TurnCompleted {
                turn_id,
                duration_ms,
            },
            "interrupted" => DriverEvent::TurnInterrupted {
                turn_id,
                duration_ms,
            },
            "failed" => {
                let cached_reset = self
                    .quota_snapshot
                    .as_ref()
                    .and_then(QuotaSnapshot::earliest_reset_at_ms);
                let failure = parsed
                    .turn
                    .error
                    .map(|raw| raw.into_turn_failure(cached_reset, self.isolated_home.as_deref()))
                    .or(buffered_failure)
                    .unwrap_or_else(|| TurnFailure {
                        kind: TurnFailureKind::Other { raw_code: None },
                        message: "Codex turn failed without error details".to_owned(),
                        additional_details: None,
                    });
                DriverEvent::TurnFailed {
                    turn_id,
                    failure,
                    duration_ms,
                }
            }
            other => {
                tracing::debug!(
                    status = other,
                    "treating unrecognized turn/completed status as completed"
                );
                DriverEvent::TurnCompleted {
                    turn_id,
                    duration_ms,
                }
            }
        };
        events.push(event);
        Ok(events)
    }
}
