//! Pure synchronous state machine translating Codex `app-server` wire frames into [`DriverEvent`]s.
//!
//! Designed with zero I/O dependencies so both `A1.1` offline fixture replay tests and `A1.2` live
//! `codex app-server --stdio` sessions share the exact same deterministic translation logic.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use harn_protocol::{
    AgentActivity, ApprovalAction, ApprovalDecision, ApprovalId, AssistantMessagePhase,
    ContextCompactionPhase, FileChangeEntry, PlanStep, PlanStepStatus, QuotaSnapshot,
    RPC_CODE_METHOD_NOT_FOUND, ToolAutoReview, TurnId,
};
use serde::Deserialize;
use serde_json::Value;

use crate::codex::frame::{
    CodexInboundFrame, CodexOutboundFrame, CodexRpcError, CodexRpcResponse,
    CodexServerNotification, CodexServerRequest, CodexWireId, decode_inbound_line,
};
use crate::codex::items::{
    Tier1ToolItemKind, decode_context_compaction_id, decode_sub_agent_activity,
    decode_tier1_tool_item, map_tool_status, non_empty_trimmed_opt,
};
use crate::codex::permission::{
    CodexApprovalPolicy, CodexApprovalsReviewer, CodexExpectedPermissions, CodexPermissionMode,
    CodexSandboxMode, codex_approval_options, reported_codex_permission_mode,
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
    RawFileChangeEntry, RawQuestionItem, RawTokenUsage, RawTurnError, SERVER_REQ_COMMAND_APPROVAL,
    SERVER_REQ_FILE_CHANGE_APPROVAL, SERVER_REQ_PERMISSIONS_APPROVAL, SERVER_REQ_USER_INPUT,
    build_approval_decision_response, build_permissions_approval_response,
    build_user_input_response, parse_message_phase, parse_quota_snapshot,
    parse_thread_envelope_result, parse_turn_start_result,
};
use crate::driver::AuthStatus;
use crate::error::DriverError;
use crate::event::{
    CommandAction, DriverEvent, ToolCallInput, ToolCallKind, ToolCallResult, TurnFailure,
    TurnFailureKind,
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

#[derive(Debug, Clone)]
enum PendingServerRequestKind {
    CommandExecution,
    FileChange,
    Permissions { requested: Value },
    UserInput,
}

#[derive(Debug, Clone)]
struct PendingServerRequest {
    approval_id: ApprovalId,
    turn_id: Option<TurnId>,
    kind: PendingServerRequestKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DirectAutoReviewScope {
    Command,
    ApplyPatch,
    McpToolCall,
    RequestPermissions,
}

#[derive(Debug, Clone)]
struct RecordedAutoReview {
    mode: String,
    status: String,
    risk_level: Option<String>,
    rationale: Option<String>,
    escalated_to_user: bool,
}

impl RecordedAutoReview {
    fn risk_token(&self) -> Option<String> {
        self.risk_level
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|level| format!("risk_{level}"))
    }

    fn escalation_trigger(&self) -> Option<String> {
        match self.status.as_str() {
            "timedOut" => Some("timed_out".to_owned()),
            "aborted" => Some("aborted".to_owned()),
            "denied" => self.risk_token().or_else(|| Some("denied".to_owned())),
            other => self.risk_token().or_else(|| Some(other.to_owned())),
        }
    }

    fn to_escalated_review(&self) -> Option<ToolAutoReview> {
        if self.status == "approved" {
            return None;
        }
        Some(ToolAutoReview::Escalated {
            mode: self.mode.clone(),
            trigger: self.escalation_trigger(),
            rationale: self.rationale.clone(),
        })
    }

    fn into_completed_review(self) -> Option<ToolAutoReview> {
        if self.status == "approved" {
            return Some(ToolAutoReview::Approved { mode: self.mode });
        }
        if self.escalated_to_user {
            let trigger = self.escalation_trigger();
            return Some(ToolAutoReview::Escalated {
                mode: self.mode,
                trigger,
                rationale: self.rationale,
            });
        }
        if self.status == "denied" {
            let reason = self.risk_token();
            return Some(ToolAutoReview::Denied {
                mode: self.mode,
                reason,
                rationale: self.rationale,
            });
        }
        // `timedOut` / `aborted` without a user approval request are neither approved, denied, nor escalated.
        None
    }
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

    /// Encodes a client response frame answering a pending server approval request.
    ///
    /// Does not remove the pending server request until `serverRequest/resolved` confirms it on
    /// the wire (matching live `codex app-server` sequencing).
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already resolved, or
    /// refers to a structured user-input prompt rather than a binary/scoped approval.
    pub fn encode_approval_response(
        &self,
        approval_id: &ApprovalId,
        decision: &ApprovalDecision,
    ) -> Result<CodexOutboundFrame, DriverError> {
        let server_req_id = self
            .approval_to_server_request
            .get(approval_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "no pending Codex approval request matches this approval_id".to_owned(),
            })?;
        let pending = self
            .pending_server_requests
            .get(server_req_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "pending server request state missing for approval_id".to_owned(),
            })?;

        match &pending.kind {
            PendingServerRequestKind::CommandExecution | PendingServerRequestKind::FileChange => {
                build_approval_decision_response(
                    server_req_id.clone(),
                    approval_id.as_str(),
                    decision,
                )
            }
            PendingServerRequestKind::Permissions { requested } => {
                build_permissions_approval_response(
                    server_req_id.clone(),
                    approval_id.as_str(),
                    requested,
                    decision,
                )
            }
            PendingServerRequestKind::UserInput => Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "request is a structured user-input prompt, not an approval decision"
                    .to_owned(),
            }),
        }
    }

    /// Encodes a client response frame answering a pending `item/tool/requestUserInput` prompt.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already resolved, or
    /// refers to a command/file/permissions approval rather than a structured user-input prompt.
    pub fn encode_user_input_response(
        &self,
        approval_id: &ApprovalId,
        answers: &BTreeMap<String, Vec<String>>,
    ) -> Result<CodexOutboundFrame, DriverError> {
        let server_req_id = self
            .approval_to_server_request
            .get(approval_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "no pending Codex user-input request matches this approval_id".to_owned(),
            })?;
        let pending = self
            .pending_server_requests
            .get(server_req_id)
            .ok_or_else(|| DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "pending server request state missing for approval_id".to_owned(),
            })?;

        if !matches!(pending.kind, PendingServerRequestKind::UserInput) {
            return Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "request is an approval prompt, not a structured user-input request"
                    .to_owned(),
            });
        }

        Ok(build_user_input_response(server_req_id.clone(), answers))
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
                self.auth_status = Some(parsed.to_auth_status());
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
                self.bind_turn_ids(provider_turn_id, turn_id);
                Ok(Vec::new())
            }
            PendingClientRequest::TurnInterrupt { .. } | PendingClientRequest::Other { .. } => {
                Ok(Vec::new())
            }
        }
    }

    fn handle_server_request(
        &mut self,
        req: CodexServerRequest,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let params = req.params.unwrap_or(Value::Null);

        match req.method.as_str() {
            SERVER_REQ_COMMAND_APPROVAL => self.handle_command_approval_request(req.id, params),
            SERVER_REQ_FILE_CHANGE_APPROVAL => {
                self.handle_file_change_approval_request(req.id, params)
            }
            SERVER_REQ_PERMISSIONS_APPROVAL => {
                self.handle_permissions_approval_request(req.id, params)
            }
            SERVER_REQ_USER_INPUT => self.handle_user_input_request(req.id, params),
            other => {
                tracing::debug!(
                    method = other,
                    id = %req.id,
                    "queueing JSON-RPC -32601 reply for unsupported Codex server request"
                );
                self.outbound_responses
                    .push_back(CodexOutboundFrame::ServerRequestError {
                        id: req.id,
                        error: CodexRpcError {
                            code: RPC_CODE_METHOD_NOT_FOUND,
                            message: format!("unsupported Codex server request method: {other}"),
                            data: None,
                        },
                    });
                Ok(Vec::new())
            }
        }
    }

    fn handle_command_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawCommandApprovalParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/commandExecution/requestApproval params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let command = parsed.display_command();
        let callback_approval_id = non_empty_trimmed_opt(parsed.approval_id.as_deref());
        let is_write_stdin = parsed.kind.as_deref() == Some("writeStdin");
        let (auto_review, tool_call_id) = if is_write_stdin {
            let review = callback_approval_id
                .and_then(|cb_id| {
                    self.turn.completed_stdin_auto_reviews.remove(&(
                        parsed.turn_id.clone(),
                        parsed.item_id.clone(),
                        cb_id.to_owned(),
                    ))
                })
                .and_then(|recorded| recorded.to_escalated_review());
            // Keep child stdin prompts detached from the parent command item so they neither
            // mark a running command as Proposed nor overwrite its own auto-review badge.
            (review, None)
        } else if callback_approval_id.is_some() {
            // Child execve / callback prompts do not represent the parent command's own review.
            (None, None)
        } else {
            (
                self.escalate_auto_review(DirectAutoReviewScope::Command, &parsed.item_id),
                Some(parsed.item_id),
            )
        };
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::CommandExecution,
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id,
            action: ApprovalAction::CommandExecution {
                command,
                cwd: parsed.cwd,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_file_change_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawFileChangeApprovalParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/fileChange/requestApproval params",
                    err,
                )
            })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let changes = self
            .turn
            .in_flight_file_changes
            .get(&parsed.item_id)
            .cloned()
            .unwrap_or_default();
        let auto_review =
            self.escalate_auto_review(DirectAutoReviewScope::ApplyPatch, &parsed.item_id);
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::FileChange,
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id: Some(parsed.item_id),
            action: ApprovalAction::FileChange {
                changes,
                grant_root: parsed.grant_root,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_permissions_approval_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawPermissionsApprovalParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/permissions/requestApproval params",
                    err,
                )
            })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        let auto_review = parsed.item_id.as_deref().and_then(|item_id| {
            self.escalate_auto_review(DirectAutoReviewScope::RequestPermissions, item_id)
        });
        self.register_pending_server_request(
            id,
            approval_id.clone(),
            Some(turn_id.clone()),
            PendingServerRequestKind::Permissions {
                requested: parsed.permissions.clone(),
            },
        );
        Ok(vec![DriverEvent::ApprovalRequested {
            auto_review,
            turn_id,
            approval_id,
            tool_call_id: parsed.item_id,
            action: ApprovalAction::Permissions {
                cwd: parsed.cwd,
                requested: parsed.permissions,
                reason: parsed.reason,
            },
            options: codex_approval_options(),
        }])
    }

    fn handle_user_input_request(
        &mut self,
        id: CodexWireId,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawUserInputParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/tool/requestUserInput params", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let approval_id = approval_id_for_server_request(&turn_id, &id);
        if parsed.is_blocking {
            self.register_pending_server_request(
                id,
                approval_id.clone(),
                Some(turn_id.clone()),
                PendingServerRequestKind::UserInput,
            );
        } else {
            // Codex still awaits the RPC response when the user can reply in a later turn.
            self.outbound_responses
                .push_back(build_user_input_response(id, &BTreeMap::new()));
        }
        Ok(vec![DriverEvent::QuestionAsked {
            turn_id,
            approval_id,
            tool_call_id: parsed.item_id,
            is_blocking: parsed.is_blocking,
            questions: parsed
                .questions
                .into_iter()
                .map(RawQuestionItem::into_question_item)
                .collect(),
        }])
    }

    fn register_pending_server_request(
        &mut self,
        id: CodexWireId,
        approval_id: ApprovalId,
        turn_id: Option<TurnId>,
        kind: PendingServerRequestKind,
    ) {
        self.approval_to_server_request
            .insert(approval_id.clone(), id.clone());
        self.pending_server_requests.insert(
            id,
            PendingServerRequest {
                approval_id,
                turn_id,
                kind,
            },
        );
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
        Ok(vec![DriverEvent::TurnStarted {
            turn_id,
            provider_turn_id: Some(provider_turn_id),
        }])
    }

    fn handle_item_started(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemNotificationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/started params", err)
        })?;
        let item_type = parsed
            .item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match item_type {
            "userMessage" | "reasoning" => Ok(Vec::new()),
            "agentMessage" => {
                let item: RawAgentMessageItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode started agentMessage item",
                            err,
                        )
                    })?;
                if let Some(phase) = parse_message_phase(item.phase.as_deref()) {
                    self.turn.in_flight_agent_phases.insert(item.id, phase);
                }
                Ok(Vec::new())
            }
            "commandExecution" => {
                let item: RawCommandExecutionItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode started commandExecution item",
                            err,
                        )
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let actions = item
                    .command_actions
                    .into_iter()
                    .filter_map(RawCommandAction::into_command_action)
                    .collect();
                Ok(vec![DriverEvent::ToolCallStarted {
                    turn_id,
                    tool_call_id: item.id,
                    kind: ToolCallKind::CommandExecution,
                    input: ToolCallInput::Command {
                        command: item.command,
                        cwd: item.cwd,
                        description: None,
                        actions,
                    },
                }])
            }
            "fileChange" => {
                let item: RawFileChangeItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json("failed to decode started fileChange item", err)
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let changes: Vec<FileChangeEntry> = item
                    .changes
                    .into_iter()
                    .map(RawFileChangeEntry::into_entry)
                    .collect();
                self.turn
                    .in_flight_file_changes
                    .insert(item.id.clone(), changes.clone());
                Ok(vec![DriverEvent::ToolCallStarted {
                    turn_id,
                    tool_call_id: item.id,
                    kind: ToolCallKind::FileChange,
                    input: ToolCallInput::FileChange { changes },
                }])
            }
            "contextCompaction" => {
                let id = decode_context_compaction_id(parsed.item)?;
                self.turn
                    .context_compaction_item_turns
                    .insert(parsed.turn_id.clone());
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                if !self
                    .turn
                    .in_flight_compaction_items
                    .iter()
                    .any(|(existing, _)| existing == &id)
                {
                    self.turn
                        .in_flight_compaction_items
                        .push((id.clone(), turn_id.clone()));
                }
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity: AgentActivity::ContextCompaction {
                        phase: ContextCompactionPhase::Active,
                    },
                }])
            }
            "subAgentActivity" => {
                let Some((id, activity)) = decode_sub_agent_activity(parsed.item)? else {
                    return Ok(Vec::new());
                };
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                self.turn
                    .emitted_sub_agent_activities
                    .insert(id.clone(), activity.clone());
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity,
                }])
            }
            other => {
                if let Some(tier1_kind) = Tier1ToolItemKind::from_wire_type(other) {
                    let decoded = decode_tier1_tool_item(tier1_kind, parsed.item)?;
                    let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                    let input = decoded.to_generic_input();
                    self.turn.in_flight_tool_items.insert(
                        decoded.id.clone(),
                        (decoded.kind, decoded.title, decoded.arguments),
                    );
                    return Ok(vec![DriverEvent::ToolCallStarted {
                        turn_id,
                        tool_call_id: decoded.id,
                        kind: decoded.kind,
                        input,
                    }]);
                }
                tracing::debug!(
                    item_type = other,
                    "ignoring unrecognized started Codex item"
                );
                Ok(Vec::new())
            }
        }
    }

    fn handle_agent_message_delta(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/agentMessage/delta params", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let phase = self
            .turn
            .in_flight_agent_phases
            .get(&parsed.item_id)
            .copied();
        Ok(vec![DriverEvent::AssistantMessageDelta {
            turn_id,
            item_id: parsed.item_id,
            delta: parsed.delta,
            phase,
        }])
    }

    fn handle_reasoning_delta(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawReasoningDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/reasoning/summaryTextDelta params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        Ok(vec![DriverEvent::ReasoningDelta {
            turn_id,
            item_id: parsed.item_id,
            summary_index: parsed.summary_index,
            delta: parsed.delta,
        }])
    }

    fn handle_command_output_delta(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/commandExecution/outputDelta params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        Ok(vec![DriverEvent::ToolCallOutputDelta {
            turn_id,
            tool_call_id: parsed.item_id,
            delta: parsed.delta,
        }])
    }

    fn handle_item_completed(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemNotificationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/completed params", err)
        })?;
        let item_type = parsed
            .item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match item_type {
            "userMessage" => Ok(Vec::new()),
            "agentMessage" => {
                let item: RawAgentMessageItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode completed agentMessage item",
                            err,
                        )
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let cached_phase = self.turn.in_flight_agent_phases.remove(&item.id);
                let phase = parse_message_phase(item.phase.as_deref()).or(cached_phase);
                Ok(vec![DriverEvent::AssistantMessageCompleted {
                    turn_id,
                    item_id: item.id,
                    text: item.text,
                    phase,
                }])
            }
            "reasoning" => {
                let item: RawReasoningItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json("failed to decode completed reasoning item", err)
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::ReasoningCompleted {
                    turn_id,
                    item_id: item.id,
                    summary_parts: item.summary,
                }])
            }
            "commandExecution" => self.complete_command_item(&parsed.turn_id, parsed.item),
            "fileChange" => self.complete_file_change_item(&parsed.turn_id, parsed.item),
            "contextCompaction" => {
                let id = decode_context_compaction_id(parsed.item)?;
                self.turn
                    .context_compaction_item_turns
                    .insert(parsed.turn_id.clone());
                self.turn
                    .in_flight_compaction_items
                    .retain(|(existing_id, _)| existing_id != &id);
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity: AgentActivity::ContextCompaction {
                        phase: ContextCompactionPhase::Completed,
                    },
                }])
            }
            "subAgentActivity" => {
                let Some((id, activity)) = decode_sub_agent_activity(parsed.item)? else {
                    return Ok(Vec::new());
                };
                if self.turn.emitted_sub_agent_activities.remove(&id).as_ref() == Some(&activity) {
                    return Ok(Vec::new());
                }
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity,
                }])
            }
            other => {
                if let Some(tier1_kind) = Tier1ToolItemKind::from_wire_type(other) {
                    let mut decoded = decode_tier1_tool_item(tier1_kind, parsed.item)?;
                    let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                    let previous = self.turn.in_flight_tool_items.remove(&decoded.id);
                    let auto_review = if tier1_kind == Tier1ToolItemKind::McpToolCall {
                        self.take_auto_review(DirectAutoReviewScope::McpToolCall, &decoded.id)
                    } else {
                        None
                    };
                    let needs_final_input = match previous {
                        None => true,
                        Some((prev_kind, prev_title, prev_args)) => {
                            // Retain start-time fields omitted from sparser completion payloads.
                            decoded.arguments =
                                merge_retained_arguments(prev_args.as_ref(), decoded.arguments);
                            prev_kind != decoded.kind
                                || prev_title != decoded.title
                                || prev_args != decoded.arguments
                        }
                    };
                    let final_input = needs_final_input.then(|| decoded.to_generic_input());
                    return Ok(vec![DriverEvent::ToolCallCompleted {
                        turn_id,
                        tool_call_id: decoded.id,
                        kind: decoded.kind,
                        result: ToolCallResult {
                            auto_review,
                            final_input,
                            status: decoded.status,
                            output: decoded.output,
                            exit_code: None,
                            duration_ms: decoded.duration_ms,
                            file_changes: Vec::new(),
                        },
                    }]);
                }
                tracing::debug!(
                    item_type = other,
                    "ignoring unrecognized completed Codex item"
                );
                Ok(Vec::new())
            }
        }
    }

    fn complete_command_item(
        &mut self,
        provider_turn_id: &str,
        raw_item: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let item: RawCommandExecutionItem = serde_json::from_value(raw_item).map_err(|err| {
            DriverError::protocol_json("failed to decode completed commandExecution item", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(provider_turn_id)?;
        let status = map_tool_status(item.status.as_deref(), item.exit_code);
        let auto_review = self.take_auto_review(DirectAutoReviewScope::Command, &item.id);
        Ok(vec![DriverEvent::ToolCallCompleted {
            turn_id,
            tool_call_id: item.id,
            kind: ToolCallKind::CommandExecution,
            result: ToolCallResult {
                auto_review,
                final_input: None,
                status,
                output: item.aggregated_output,
                exit_code: item.exit_code,
                duration_ms: item.duration_ms,
                file_changes: Vec::new(),
            },
        }])
    }

    fn complete_file_change_item(
        &mut self,
        provider_turn_id: &str,
        raw_item: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let item: RawFileChangeItem = serde_json::from_value(raw_item).map_err(|err| {
            DriverError::protocol_json("failed to decode completed fileChange item", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(provider_turn_id)?;
        let cached = self.turn.in_flight_file_changes.remove(&item.id);
        let file_changes = if item.changes.is_empty() {
            cached.unwrap_or_default()
        } else {
            item.changes
                .into_iter()
                .map(RawFileChangeEntry::into_entry)
                .collect()
        };
        let status = map_tool_status(item.status.as_deref(), None);
        let auto_review = self.take_auto_review(DirectAutoReviewScope::ApplyPatch, &item.id);
        Ok(vec![DriverEvent::ToolCallCompleted {
            turn_id,
            tool_call_id: item.id,
            kind: ToolCallKind::FileChange,
            result: ToolCallResult {
                auto_review,
                final_input: None,
                status,
                output: None,
                exit_code: None,
                duration_ms: None,
                file_changes,
            },
        }])
    }

    fn handle_mcp_tool_call_progress(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawMcpToolCallProgressParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json("failed to decode item/mcpToolCall/progress params", err)
            })?;
        if parsed.message.is_empty() {
            return Ok(Vec::new());
        }
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let delta = if parsed.message.ends_with('\n') {
            parsed.message
        } else {
            format!("{}\n", parsed.message)
        };
        Ok(vec![DriverEvent::ToolCallOutputDelta {
            turn_id,
            tool_call_id: parsed.item_id,
            delta,
        }])
    }

    fn handle_thread_compacted(&mut self, params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawThreadCompactedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode thread/compacted params", err)
        })?;
        if self
            .turn
            .context_compaction_item_turns
            .contains(&parsed.turn_id)
        {
            return Ok(Vec::new());
        }
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        self.synthetic_compaction_seq += 1;
        let activity_id = format!(
            "compaction:{}:{}",
            parsed.turn_id, self.synthetic_compaction_seq
        );
        Ok(vec![DriverEvent::AgentActivity {
            turn_id,
            activity_id,
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
        }])
    }

    fn handle_auto_approval_review_started(params: Value) -> Result<Vec<DriverEvent>, DriverError> {
        let _parsed: RawAutoApprovalReviewParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/autoApprovalReview/started params",
                    err,
                )
            })?;
        Ok(Vec::new())
    }

    fn handle_auto_approval_review_completed(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawAutoApprovalReviewParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json(
                    "failed to decode item/autoApprovalReview/completed params",
                    err,
                )
            })?;
        if parsed.review.status == "inProgress" {
            return Ok(Vec::new());
        }
        let Some(target_item_id) = parsed.target_item_id.filter(|id| !id.trim().is_empty()) else {
            return Ok(Vec::new());
        };
        let Some(action) = parsed.action else {
            return Ok(Vec::new());
        };
        let mode = self.auto_review_mode();
        let recorded = RecordedAutoReview {
            mode,
            status: parsed.review.status,
            risk_level: parsed.review.risk_level,
            rationale: non_empty_trimmed_opt(parsed.review.rationale.as_deref()).map(str::to_owned),
            escalated_to_user: false,
        };

        let direct_scope = match action.action_type.as_str() {
            "command" => Some(DirectAutoReviewScope::Command),
            "applyPatch" => Some(DirectAutoReviewScope::ApplyPatch),
            "mcpToolCall" => Some(DirectAutoReviewScope::McpToolCall),
            "requestPermissions" => Some(DirectAutoReviewScope::RequestPermissions),
            _ => None,
        };
        if let Some(scope) = direct_scope {
            let key = (scope, target_item_id);
            // Keep an existing human escalation intact if a parent item runs another review.
            if let Some(existing) = self.turn.completed_auto_reviews.get(&key)
                && existing.escalated_to_user
                && recorded.status == "approved"
            {
                return Ok(Vec::new());
            }
            self.turn.completed_auto_reviews.insert(key, recorded);
        } else if action.action_type == "writeStdin" {
            // Child stdin reviews share the parent command's `targetItemId`; scope them by
            // `(turnId, targetItemId, approvalId)` so they never overwrite parent results.
            if let (Some(turn_id), Some(cb_id)) = (
                non_empty_trimmed_opt(parsed.turn_id.as_deref()),
                non_empty_trimmed_opt(action.approval_id.as_deref()),
            ) {
                self.turn.completed_stdin_auto_reviews.insert(
                    (turn_id.to_owned(), target_item_id, cb_id.to_owned()),
                    recorded,
                );
            }
        }
        // Skip `execve` sub-reviews and `networkAccess` (no 1:1 parent item attribution).
        Ok(Vec::new())
    }

    fn auto_review_mode(&self) -> String {
        if let Some(mode) = self.reported_permission_mode() {
            return mode.mode_id().to_owned();
        }
        self.approvals_reviewer
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("auto_review")
            .to_owned()
    }

    fn escalate_auto_review(
        &mut self,
        scope: DirectAutoReviewScope,
        item_id: &str,
    ) -> Option<ToolAutoReview> {
        let review = self
            .turn
            .completed_auto_reviews
            .get_mut(&(scope, item_id.to_owned()))?;
        let escalated = review.to_escalated_review()?;
        review.escalated_to_user = true;
        Some(escalated)
    }

    fn take_auto_review(
        &mut self,
        scope: DirectAutoReviewScope,
        item_id: &str,
    ) -> Option<ToolAutoReview> {
        self.turn
            .completed_auto_reviews
            .remove(&(scope, item_id.to_owned()))
            .and_then(RecordedAutoReview::into_completed_review)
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
        let failure = parsed.error.into_turn_failure(cached_reset);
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
                    .map(|raw| raw.into_turn_failure(cached_reset))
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

fn merge_retained_arguments(prev: Option<&Value>, next: Option<Value>) -> Option<Value> {
    match (prev, next) {
        (Some(Value::Object(prev_map)), Some(Value::Object(mut next_map))) => {
            for (key, value) in prev_map {
                next_map.entry(key.clone()).or_insert_with(|| value.clone());
            }
            Some(Value::Object(next_map))
        }
        (Some(prev_val), None) => Some(prev_val.clone()),
        (_, next_val) => next_val,
    }
}

/// Deterministically derives an injective, turn-scoped [`ApprovalId`] from a canonical [`TurnId`]
/// and Codex server request ID.
///
/// Scoping by a length-prefixed [`TurnId`] plus typed wire tag (`i:` vs `s:`) prevents both
/// process-restart counter reuse (`0, 1, ...`) and collisions between integer and string wire IDs
/// across arbitrary turn identifiers. String wire IDs containing whitespace, control characters,
/// or `%` are percent-encoded.
#[must_use]
#[expect(
    clippy::missing_panics_doc,
    reason = "prefix starts with ASCII, turn_id has no control chars, and wire suffix is non-empty ASCII/percent-encoded, so ApprovalId::try_new is infallible"
)]
pub fn approval_id_for_server_request(turn_id: &TurnId, id: &CodexWireId) -> ApprovalId {
    let turn = turn_id.as_str();
    let prefix = format!("codex_{}:{turn}:", turn.len());
    let raw = match id {
        CodexWireId::Int(n) => format!("{prefix}i:{n}"),
        CodexWireId::String(s) => {
            let mut buf = String::with_capacity(prefix.len() + "s:".len() + s.len());
            buf.push_str(&prefix);
            buf.push_str("s:");
            for ch in s.chars() {
                if ch.is_control() || ch.is_whitespace() || ch == '%' {
                    for byte in ch.to_string().as_bytes() {
                        use std::fmt::Write as _;
                        let _ = write!(buf, "%{byte:02X}");
                    }
                } else {
                    buf.push(ch);
                }
            }
            buf
        }
    };
    ApprovalId::try_new(raw).expect(
        "turn-scoped codex approval ID is non-empty, has non-whitespace boundaries, and contains no control characters",
    )
}

// ---------------------------------------------------------------------------
// Lenient notification & server-request parameter payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThreadStatus {
    #[serde(rename = "type")]
    status_type: String,
    #[serde(default)]
    active_flags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawThreadStatusChangedParams {
    status: RawThreadStatus,
}

#[derive(Debug, Deserialize)]
struct RawTurnStartedInner {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTurnStartedParams {
    #[serde(default)]
    thread_id: Option<String>,
    turn: RawTurnStartedInner,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTurnCompletedInner {
    id: String,
    status: String,
    #[serde(default)]
    error: Option<RawTurnError>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawTurnCompletedParams {
    turn: RawTurnCompletedInner,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItemNotificationParams {
    turn_id: String,
    item: Value,
}

#[derive(Debug, Deserialize)]
struct RawAgentMessageItem {
    id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    phase: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawReasoningItem {
    id: String,
    #[serde(default)]
    summary: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RawCommandAction {
    Read {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    ListFiles {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    Search {
        #[serde(default)]
        query: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    Unknown {
        #[serde(default)]
        command: Option<String>,
    },
    #[serde(other)]
    Other,
}

impl RawCommandAction {
    fn into_command_action(self) -> Option<CommandAction> {
        match self {
            Self::Read {
                name,
                path,
                command,
            } => Some(CommandAction::Read {
                name,
                path: path.unwrap_or_default(),
                command,
            }),
            Self::ListFiles { path, command } => Some(CommandAction::ListFiles { path, command }),
            Self::Search {
                query,
                path,
                command,
            } => Some(CommandAction::Search {
                query,
                path,
                command,
            }),
            Self::Unknown { command } => {
                let command = command?.trim().to_owned();
                if command.is_empty() {
                    return None;
                }
                Some(CommandAction::Run { command })
            }
            Self::Other => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommandExecutionItem {
    id: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    command_actions: Vec<RawCommandAction>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    aggregated_output: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawFileChangeItem {
    id: String,
    #[serde(default)]
    changes: Vec<RawFileChangeEntry>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItemDeltaParams {
    turn_id: String,
    item_id: String,
    delta: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpToolCallProgressParams {
    turn_id: String,
    item_id: String,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThreadCompactedParams {
    turn_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAutoApprovalReviewAction {
    #[serde(rename = "type")]
    action_type: String,
    #[serde(default)]
    approval_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGuardianApprovalReview {
    status: String,
    #[serde(default)]
    risk_level: Option<String>,
    #[serde(default)]
    rationale: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAutoApprovalReviewParams {
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    target_item_id: Option<String>,
    #[serde(default)]
    action: Option<RawAutoApprovalReviewAction>,
    review: RawGuardianApprovalReview,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReasoningDeltaParams {
    turn_id: String,
    item_id: String,
    #[serde(default)]
    summary_index: u32,
    delta: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTurnPlan {
    turn_id: String,
    plan: Vec<RawPlanStep>,
    explanation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawPlanStep {
    step: String,
    status: RawPlanStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum RawPlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTurnDiffUpdatedParams {
    turn_id: String,
    diff: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTokenUsageUpdatedParams {
    #[serde(default)]
    turn_id: Option<String>,
    token_usage: RawTokenUsage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawServerRequestResolvedParams {
    request_id: CodexWireId,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawErrorNotificationParams {
    error: RawTurnError,
    #[serde(default)]
    will_retry: bool,
    #[serde(default)]
    turn_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommandApprovalParams {
    turn_id: String,
    item_id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    command_actions: Option<Vec<Value>>,
    #[serde(default)]
    network_approval_context: Option<Value>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

impl RawCommandApprovalParams {
    fn display_command(&self) -> String {
        if let Some(cmd) = self.command.as_deref()
            && !cmd.is_empty()
        {
            return cmd.to_owned();
        }
        if let Some(actions) = &self.command_actions
            && let Some(cmd) = actions
                .iter()
                .filter_map(|action| action.get("command").and_then(Value::as_str))
                .find(|cmd| !cmd.is_empty())
        {
            return cmd.to_owned();
        }
        if let Some(net) = &self.network_approval_context {
            if let Some(host) = net.get("host").and_then(Value::as_str)
                && !host.is_empty()
            {
                return format!("network access: {host}");
            }
            return "managed network access".to_owned();
        }
        if let Some(reason) = self.reason.as_deref()
            && !reason.is_empty()
        {
            return reason.to_owned();
        }
        "(command approval request)".to_owned()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFileChangeApprovalParams {
    turn_id: String,
    item_id: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    grant_root: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPermissionsApprovalParams {
    turn_id: String,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    permissions: Value,
    #[serde(default)]
    reason: Option<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUserInputParams {
    turn_id: String,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default = "default_true")]
    is_blocking: bool,
    #[serde(default)]
    questions: Vec<RawQuestionItem>,
}
