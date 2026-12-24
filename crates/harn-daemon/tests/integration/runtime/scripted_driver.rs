//! Scripted fake agent driver and shared RPC helpers for runtime integration tests.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, ModelInfo, QuestionItem, QuestionOption,
    SessionStartSpec, ToolCallInput, ToolCallKind, ToolCallResult, ToolCallStatus, TurnFailure,
    TurnFailureKind, TurnRequest,
};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    AssistantMessagePhase, DriverKind, FocusCounts, HomeIsolation, METHOD_PROJECT_ADD,
    METHOD_PROJECT_LIST, METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA, METHOD_SYSTEM_STATUS,
    METHOD_THREAD_ANSWER_QUESTION, METHOD_THREAD_CREATE, METHOD_THREAD_LIST,
    METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_LIST,
    PermissionModeOption, ProbeFreshness, ProjectAddParams, ProjectAddResult, ProjectListParams,
    ProjectListResult, ProviderAddInstanceParams, ProviderHealthStatus, ProviderProbeHealthParams,
    ProviderRefreshQuotaParams, QuotaBucket, QuotaSnapshot, QuotaWindow,
    RPC_CODE_INVALID_STATE_TRANSITION, RpcErrorKind, SystemStatusResult,
    ThreadAnswerQuestionParams, ThreadAnswerQuestionResult, ThreadCreateParams, ThreadCreateResult,
    ThreadListParams, ThreadListResult, ThreadResolveApprovalParams, ThreadResolveApprovalResult,
    ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus, TurnId, UsageReport,
    UsageScope, WorkspaceListParams, WorkspaceListResult,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time;

use crate::common::{MpscEventStream, RpcClient};

pub(super) type RecordedQuestionAnswer = (ApprovalId, BTreeMap<String, Vec<String>>);

#[derive(Debug, Default)]
pub(super) struct FakeDriverTelemetry {
    /// Exercises runtimes that cannot reuse an interrupted process.
    pub(super) restart_after_interrupt: std::sync::atomic::AtomicBool,
    /// Fails a launch after recording its spec and releasing the startup gate.
    pub(super) fail_next_start: std::sync::atomic::AtomicBool,
    /// Makes one submission fail after the driver receives the prompt.
    pub(super) fail_next_send: std::sync::atomic::AtomicBool,
    /// Counts cancellation requests that lose their acknowledgement.
    pub(super) cancel_errors_remaining: AtomicUsize,
    pub(super) finish: Arc<Notify>,
    pub(super) start_specs: Mutex<Vec<SessionStartSpec>>,
    pub(super) sent_prompts: Mutex<Vec<String>>,
    pub(super) sent_efforts: Mutex<Vec<Option<String>>>,
    pub(super) resolved_approvals: Mutex<Vec<(ApprovalId, ApprovalDecision)>>,
    pub(super) answered_questions: Mutex<Vec<RecordedQuestionAnswer>>,
    pub(super) cancelled_turns: Mutex<Vec<TurnId>>,
    pub(super) closed_sessions: AtomicUsize,
}

/// Sets the number of chunks of each kind sent before the reconnect checkpoint.
pub(super) const STREAM_CHUNKS: usize = 32;

/// Scripted fake Codex driver that reacts deterministically to prompt directives:
/// - `"approval_and_question"`: emits tool call + `ApprovalRequested` -> waits for resolve ->
///   emits echoed `ApprovalResolved` + `QuestionAsked` -> waits for answer -> emits cumulative usage
///   (twice to test dedup) + assistant delta/completed + `TurnCompleted`.
/// - `"two_approvals"`: emits two simultaneous `ApprovalRequested` prompts back-to-back and waits
///   for both to be resolved before completing.
/// - `"deny_approval"`: emits `ApprovalRequested` -> waits for resolve -> completes cleanly.
/// - `"stream_chunks"`: pauses after streaming three item kinds until the test releases completion.
/// - `"wait_cancel"`: emits assistant delta and waits until `cancel_turn` is called -> `TurnInterrupted`.
/// - `"wait_cancel_in_approval"`: emits `ApprovalRequested` and waits until `cancel_turn` -> `TurnInterrupted`.
/// - `"rate_limit"`: emits `QuotaUpdated` + `TurnFailed(RateLimited)`.
/// - `"stream_rate_limit_err"`: emits a post-start `Err(DriverError::RateLimited)` on the stream.
/// - `"usage_boot1"` / `"usage_boot2"`: emits Codex-style cross-restart cumulative usage totals.
/// - `"lag_fill"` / `"lag_evict"`: fills the Unix socket buffer and overflows the 1,024-slot ring.
/// - `"hold_open"`: stays open until session is closed (for shutdown/reconcile tests).
/// - anything else: emits assistant delta + completed + `TurnCompleted` immediately.
pub(super) struct ScriptedFakeDriver {
    pub(super) kind: DriverKind,
    pub(super) model: Option<ModelInfo>,
    telemetry: Arc<FakeDriverTelemetry>,
    session_counter: AtomicU64,
    quota_used_percent: Mutex<u32>,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
    close_entered: Arc<Notify>,
    close_gate: Mutex<Option<Arc<Notify>>>,
}

impl ScriptedFakeDriver {
    pub(super) fn new() -> Self {
        Self {
            kind: DriverKind::Codex,
            model: None,
            telemetry: Arc::new(FakeDriverTelemetry::default()),
            session_counter: AtomicU64::new(0),
            quota_used_percent: Mutex::new(20),
            start_entered: Arc::new(Notify::new()),
            start_gate: Mutex::new(None),
            close_entered: Arc::new(Notify::new()),
            close_gate: Mutex::new(None),
        }
    }

    pub(super) fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.start_gate.lock().expect("start_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.start_entered), gate)
    }

    pub(super) fn pause_next_close(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.close_gate.lock().expect("close_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.close_entered), gate)
    }

    pub(super) fn set_probe_quota_percent(&self, percent: u32) {
        *self
            .quota_used_percent
            .lock()
            .expect("quota mutex poisoned") = percent;
    }

    pub(super) fn telemetry(&self) -> Arc<FakeDriverTelemetry> {
        Arc::clone(&self.telemetry)
    }
}

struct ScriptedFakeSession {
    model: Option<watch::Sender<Option<ModelInfo>>>,
    provider_session_id: String,
    telemetry: Arc<FakeDriverTelemetry>,
    approval_notify: Arc<Notify>,
    question_notify: Arc<Notify>,
    cancel_notify: Arc<Notify>,
    close_notify: Arc<Notify>,
    close_entered: Arc<Notify>,
    close_gate: Option<Arc<Notify>>,
}

impl AgentDriver for ScriptedFakeDriver {
    fn kind(&self) -> DriverKind {
        self.kind
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        if self.kind == DriverKind::Agy {
            return harn_agent::acp::AcpDriver::new(harn_agent::acp::AcpAgent::Agy)
                .instance_profile();
        }
        let mut profile = harn_agent::codex::CodexDriver::new().instance_profile();
        profile.restart_session_after_interrupt = self
            .telemetry
            .restart_after_interrupt
            .load(Ordering::Acquire);
        profile
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let used_percent = *self
            .quota_used_percent
            .lock()
            .expect("quota mutex poisoned");
        Box::pin(async move {
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some("0.174.0-fake".to_owned()),
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: Some("pro".to_owned()),
                },
                models: vec![ModelInfo {
                    id: "gpt-5-codex".to_owned(),
                    display_name: "GPT-5 Codex".to_owned(),
                    is_default: true,
                    reasoning_efforts: harn_protocol::ReasoningEffortCatalog::Supported {
                        options: ["low".to_owned(), "high".to_owned()]
                            .into_iter()
                            .map(|id| harn_protocol::ReasoningEffortOption { id, label: None })
                            .collect(),
                        default: Some("medium".to_owned()),
                    },
                }],
                allowed_permission_modes: vec![
                    PermissionModeOption {
                        id: "read-only".to_owned(),
                        label: "Read-only".to_owned(),
                        description: None,
                        is_read_only_hint: Some(true),
                    },
                    PermissionModeOption {
                        id: "auto".to_owned(),
                        label: "Approve for me".to_owned(),
                        description: None,
                        is_read_only_hint: Some(false),
                    },
                ],
                default_permission_mode: Some("auto".to_owned()),
                quota: Some(QuotaSnapshot {
                    model_groups: Vec::new(),
                    plan_type: Some("pro".to_owned()),
                    ordinary_usage_allowed: Some(used_percent < 100),
                    buckets: vec![QuotaBucket {
                        limit_id: "codex".to_owned(),
                        limit_name: Some("Codex".to_owned()),
                        primary: Some(QuotaWindow {
                            used_percent,
                            window_duration_mins: Some(300),
                            resets_at_ms: Some(4_102_444_800_000),
                        }),
                        secondary: None,
                        credits: None,
                        spend_control_reached: Some(false),
                        plan_type: Some("pro".to_owned()),
                        rate_limit_reached_type: None,
                    }],
                }),
            })
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let provider_session_id = spec.existing_session_id.clone().unwrap_or_else(|| {
            let n = self.session_counter.fetch_add(1, Ordering::Relaxed) + 1;
            format!("fake_codex_session_{n}")
        });
        self.telemetry
            .start_specs
            .lock()
            .expect("start_specs mutex poisoned")
            .push(spec);
        let gate = self
            .start_gate
            .lock()
            .expect("start_gate mutex poisoned")
            .take();
        let close_gate = self
            .close_gate
            .lock()
            .expect("close_gate mutex poisoned")
            .take();
        let model = self
            .model
            .clone()
            .map(|model| watch::Sender::new(Some(model)));
        let entered = Arc::clone(&self.start_entered);
        let close_entered = Arc::clone(&self.close_entered);
        let telemetry = Arc::clone(&self.telemetry);
        Box::pin(async move {
            if let Some(gate) = gate {
                entered.notify_one();
                gate.notified().await;
            }
            if telemetry.fail_next_start.swap(false, Ordering::SeqCst) {
                return Err(DriverError::SessionClosed);
            }
            let session: Box<dyn AgentSession> = Box::new(ScriptedFakeSession {
                model,
                provider_session_id,
                telemetry,
                approval_notify: Arc::new(Notify::new()),
                question_notify: Arc::new(Notify::new()),
                cancel_notify: Arc::new(Notify::new()),
                close_notify: Arc::new(Notify::new()),
                close_entered,
                close_gate,
            });
            Ok(session)
        })
    }
}

impl AgentSession for ScriptedFakeSession {
    fn model_updates(&self) -> Option<watch::Receiver<Option<ModelInfo>>> {
        self.model.as_ref().map(watch::Sender::subscribe)
    }

    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.provider_session_id)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let TurnRequest {
            turn_id,
            prompt,
            reasoning_effort,
        } = request;
        self.telemetry
            .sent_prompts
            .lock()
            .expect("sent_prompts mutex poisoned")
            .push(prompt.clone());
        self.telemetry
            .sent_efforts
            .lock()
            .expect("sent_efforts mutex poisoned")
            .push(reasoning_effort);
        if self.telemetry.fail_next_send.swap(false, Ordering::SeqCst) {
            return Box::pin(async { Err(DriverError::SessionClosed) });
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let signals = ScriptedSignals {
            finish: Arc::clone(&self.telemetry.finish),
            approval: Arc::clone(&self.approval_notify),
            question: Arc::clone(&self.question_notify),
            cancel: Arc::clone(&self.cancel_notify),
            close: Arc::clone(&self.close_notify),
        };

        tokio::spawn(run_scripted_turn(tx, turn_id, prompt, signals));

        let stream: EventStream = Box::pin(MpscEventStream { rx });
        Box::pin(async move { Ok(stream) })
    }

    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        self.telemetry
            .resolved_approvals
            .lock()
            .expect("resolved_approvals mutex poisoned")
            .push((approval_id.clone(), decision));
        self.approval_notify.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn answer_question(
        &self,
        approval_id: &ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        self.telemetry
            .answered_questions
            .lock()
            .expect("answered_questions mutex poisoned")
            .push((approval_id.clone(), answers));
        self.question_notify.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        self.telemetry
            .cancelled_turns
            .lock()
            .expect("cancelled_turns mutex poisoned")
            .push(turn_id.clone());
        if turn_id.as_str() == "trn_orphan_unknown" {
            let turn_id = turn_id.clone();
            return Box::pin(async move { Err(DriverError::UnknownTurn { turn_id }) });
        }
        self.cancel_notify.notify_one();
        if self
            .telemetry
            .cancel_errors_remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Box::pin(async {
                Err(DriverError::RateLimited {
                    message: "cancel failed".into(),
                    reset_at_ms: None,
                })
            });
        }
        Box::pin(async { Ok(()) })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async move {
            if let Some(gate) = self.close_gate {
                self.close_entered.notify_one();
                gate.notified().await;
            }
            self.telemetry
                .closed_sessions
                .fetch_add(1, Ordering::AcqRel);
            self.close_notify.notify_waiters();
            Ok(())
        })
    }
}

type EventTx = mpsc::UnboundedSender<Result<DriverEvent, DriverError>>;

struct ScriptedSignals {
    finish: Arc<Notify>,
    approval: Arc<Notify>,
    question: Arc<Notify>,
    cancel: Arc<Notify>,
    close: Arc<Notify>,
}

async fn run_scripted_turn(tx: EventTx, turn_id: TurnId, prompt: String, signals: ScriptedSignals) {
    let _ = tx.send(Ok(DriverEvent::TurnStarted {
        turn_id: turn_id.clone(),
        provider_turn_id: Some(format!("prov_{turn_id}")),
    }));

    let directive = prompt
        .strip_prefix("Review only. Do not modify files or repository state.\n\n")
        .or_else(|| {
            prompt
                .strip_prefix("Work in the isolated worktree on ")?
                .split_once("\n\n")
                .map(|(_, task)| task)
        })
        .unwrap_or(&prompt);
    match directive {
        "worker_usage" => emit_dedup_usage_and_finish(&tx, turn_id),
        "worker_acp" => {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                turn_id: turn_id.clone(),
                item_id: "acp".into(),
                text: "ACP result".into(),
                phase: None,
            }));
            let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                turn_id,
                duration_ms: None,
            }));
        }
        "worker_denied" => {
            let _ = tx.send(Ok(DriverEvent::ToolCallCompleted {
                turn_id: turn_id.clone(),
                tool_call_id: "denied".into(),
                kind: ToolCallKind::CommandExecution,
                result: ToolCallResult {
                    auto_review: None,
                    final_input: None,
                    status: ToolCallStatus::Declined,
                    output: None,
                    exit_code: None,
                    duration_ms: None,
                    file_changes: Vec::new(),
                },
            }));
            let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                turn_id,
                duration_ms: None,
            }));
        }
        "worker_eof" => {}

        "approval_and_question" => {
            script_approval_and_question(&tx, turn_id, &signals.approval, &signals.question).await;
        }
        "two_approvals" => script_two_approvals(&tx, turn_id, &signals.approval).await,
        "deny_approval" => script_deny_approval(&tx, turn_id, &signals.approval).await,
        "stream_chunks" => {
            for i in 0..STREAM_CHUNKS {
                let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                    turn_id: turn_id.clone(),
                    item_id: "msg".into(),
                    delta: format!("{i} "),
                    phase: None,
                }));
                let _ = tx.send(Ok(DriverEvent::ReasoningDelta {
                    turn_id: turn_id.clone(),
                    item_id: "reason".into(),
                    summary_index: 0,
                    delta: "r".into(),
                }));
                let _ = tx.send(Ok(DriverEvent::ToolCallOutputDelta {
                    turn_id: turn_id.clone(),
                    tool_call_id: "tool".into(),
                    delta: "t".into(),
                }));
            }
            signals.finish.notified().await;
            let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                turn_id: turn_id.clone(),
                item_id: "msg".into(),
                delta: "done".into(),
                phase: None,
            }));
            let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                turn_id: turn_id.clone(),
                item_id: "msg".into(),
                text: (0..STREAM_CHUNKS)
                    .map(|i| format!("{i} "))
                    .chain(["done".into()])
                    .collect(),
                phase: None,
            }));
            let _ = tx.send(Ok(DriverEvent::ReasoningCompleted {
                turn_id: turn_id.clone(),
                item_id: "reason".into(),
                summary_parts: vec!["r".repeat(STREAM_CHUNKS)],
            }));
            let _ = tx.send(Ok(DriverEvent::ToolCallCompleted {
                turn_id: turn_id.clone(),
                tool_call_id: "tool".into(),
                kind: ToolCallKind::CommandExecution,
                result: ToolCallResult {
                    status: ToolCallStatus::Completed,
                    output: Some("t".repeat(STREAM_CHUNKS)),
                    exit_code: Some(0),
                    final_input: None,
                    auto_review: None,
                    duration_ms: None,
                    file_changes: Vec::new(),
                },
            }));
            let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                turn_id,
                duration_ms: None,
            }));
        }
        "wait_question" => {
            signals.finish.notified().await;
            let _ = tx.send(Ok(DriverEvent::QuestionAsked {
                turn_id: turn_id.clone(),
                approval_id: ApprovalId::try_new("apr_optional")
                    .expect("script uses a valid approval ID"),
                tool_call_id: None,
                message: None,
                is_blocking: false,
                questions: vec![QuestionItem {
                    id: "question".into(),
                    header: None,
                    question: "private question".into(),
                    options: Vec::new(),
                    allow_other: true,
                    allow_multiple: false,
                    is_secret: false,
                    required: None,
                    constraint: None,
                }],
            }));
            script_echo(&tx, turn_id, &prompt);
        }
        "wait_complete" => {
            signals.finish.notified().await;
            script_echo(&tx, turn_id, &prompt);
        }
        "wait_cancel" | "delayed_cancel" => {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                turn_id: turn_id.clone(),
                item_id: "msg_cancel".to_owned(),
                delta: "Working...".to_owned(),
                phase: Some(AssistantMessagePhase::Commentary),
            }));
            signals.cancel.notified().await;
            if directive == "delayed_cancel" {
                signals.finish.notified().await;
            }
            let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                turn_id,
                duration_ms: Some(20),
            }));
        }
        "wait_cancel_in_approval" | "complete_in_approval" => {
            let _ = tx.send(Ok(DriverEvent::ApprovalRequested {
                auto_review: None,
                turn_id: turn_id.clone(),
                approval_id: ApprovalId::try_new("apr_cancel_1")
                    .expect("static approval id is valid"),
                tool_call_id: None,
                action: ApprovalAction::CommandExecution {
                    command: "sleep 99".to_owned(),
                    cwd: None,
                    reason: None,
                },
                options: Vec::new(),
            }));
            if prompt == "complete_in_approval" {
                let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                    turn_id,
                    duration_ms: None,
                }));
                return;
            }
            signals.cancel.notified().await;
            let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                turn_id,
                duration_ms: Some(15),
            }));
        }
        "rate_limit" | "rate_limit_after_cancel" => {
            if directive == "rate_limit_after_cancel" {
                signals.cancel.notified().await;
            }
            script_rate_limit(&tx, turn_id);
        }
        "expiring_limit" => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the test clock is after 1970");
            let reset =
                i64::try_from(now.as_millis()).expect("Unix milliseconds fit in i64") + 2500;
            let _ = tx.send(Err(DriverError::RateLimited {
                message: "temporary limit".to_owned(),
                reset_at_ms: Some(reset),
            }));
        }
        "stream_rate_limit_err" => {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                turn_id,
                item_id: "interrupted".into(),
                delta: "before error".into(),
                phase: None,
            }));
            let _ = tx.send(Err(DriverError::RateLimited {
                message: "stream rate limit error".to_owned(),
                reset_at_ms: Some(4_102_444_800_000),
            }));
        }
        "usage_boot1" => script_cumulative_usage(&tx, turn_id, &[(18_381, 45)]),
        "usage_boot2" => script_cumulative_usage(&tx, turn_id, &[(18_381, 45), (36_830, 56)]),
        "lag_fill" => script_lag_fill(&tx, turn_id),
        "lag_evict" => script_lag_evict(&tx, turn_id),
        "hold_open" => {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                turn_id: turn_id.clone(),
                item_id: "msg_hold".to_owned(),
                delta: "holding".to_owned(),
                phase: None,
            }));
            signals.close.notified().await;
        }
        other => script_echo(&tx, turn_id, other),
    }
}

async fn script_approval_and_question(
    tx: &EventTx,
    turn_id: TurnId,
    approval_notify: &Notify,
    question_notify: &Notify,
) {
    let _ = tx.send(Ok(DriverEvent::ToolCallStarted {
        turn_id: turn_id.clone(),
        tool_call_id: "tc_1".to_owned(),
        kind: ToolCallKind::CommandExecution,
        input: ToolCallInput::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            description: None,
            actions: Vec::new(),
        },
    }));
    let apr_id = ApprovalId::try_new("apr_cmd_1").expect("static approval id is valid");
    let _ = tx.send(Ok(DriverEvent::ApprovalRequested {
        auto_review: None,
        turn_id: turn_id.clone(),
        approval_id: apr_id.clone(),
        tool_call_id: Some("tc_1".to_owned()),
        action: ApprovalAction::CommandExecution {
            command: "cargo test".to_owned(),
            cwd: None,
            reason: Some("run unit tests".to_owned()),
        },
        options: vec![
            ApprovalOption {
                option_id: "accept".to_owned(),
                label: "Allow once".to_owned(),
                kind: ApprovalOptionKind::AllowOnce,
            },
            ApprovalOption {
                option_id: "decline".to_owned(),
                label: "Deny".to_owned(),
                kind: ApprovalOptionKind::DenyOnce,
            },
        ],
    }));

    approval_notify.notified().await;
    // Echo ApprovalResolved just like real Codex does (must be deduplicated!).
    let _ = tx.send(Ok(DriverEvent::ApprovalResolved {
        turn_id: Some(turn_id.clone()),
        approval_id: apr_id,
    }));
    let _ = tx.send(Ok(DriverEvent::ToolCallCompleted {
        turn_id: turn_id.clone(),
        tool_call_id: "tc_1".to_owned(),
        kind: ToolCallKind::CommandExecution,
        result: ToolCallResult {
            auto_review: None,
            final_input: None,
            status: ToolCallStatus::Completed,
            output: Some("test result: ok".to_owned()),
            exit_code: Some(0),
            duration_ms: Some(15),
            file_changes: Vec::new(),
        },
    }));

    let _ = tx.send(Ok(DriverEvent::PlanUpdated {
        turn_id: turn_id.clone(),
        steps: vec![harn_protocol::PlanStep {
            step: "Confirm target".into(),
            status: harn_protocol::PlanStepStatus::InProgress,
        }],
        explanation: None,
    }));
    let q_id = ApprovalId::try_new("apr_q_1").expect("static question id is valid");
    let _ = tx.send(Ok(DriverEvent::QuestionAsked {
        turn_id: turn_id.clone(),
        approval_id: q_id.clone(),
        tool_call_id: None,
        message: None,
        is_blocking: true,
        questions: vec![
            QuestionItem {
                id: "env".to_owned(),
                header: Some("Target".to_owned()),
                question: "Which target?".to_owned(),
                options: vec![QuestionOption {
                    label: "staging".to_owned(),
                    description: None,
                }],
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: None,
                constraint: None,
            },
            QuestionItem {
                id: "token".into(),
                header: None,
                question: "Access token?".into(),
                options: vec![],
                allow_other: true,
                allow_multiple: false,
                is_secret: true,
                required: None,
                constraint: None,
            },
        ],
    }));

    question_notify.notified().await;
    let _ = tx.send(Ok(DriverEvent::ApprovalResolved {
        turn_id: Some(turn_id.clone()),
        approval_id: q_id,
    }));

    emit_dedup_usage_and_finish(tx, turn_id);
}

fn emit_dedup_usage_and_finish(tx: &EventTx, turn_id: TurnId) {
    // Emit two cumulative reports: high-water dedup must add 100+40 then 50+10 = 150/50.
    for (input, output) in [(100, 40), (150, 50)] {
        let _ = tx.send(Ok(DriverEvent::UsageReported {
            turn_id: Some(turn_id.clone()),
            usage: UsageReport {
                scope: UsageScope::Cumulative,
                input_tokens: Some(input),
                output_tokens: Some(output),
                total_tokens: Some(input + output),
                ..UsageReport::default()
            },
        }));
    }
    let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
        turn_id: turn_id.clone(),
        item_id: "msg_1".to_owned(),
        delta: "All tests ".to_owned(),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
        turn_id: turn_id.clone(),
        item_id: "msg_1".to_owned(),
        text: "All tests passed.".to_owned(),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(42),
    }));
}

async fn script_two_approvals(tx: &EventTx, turn_id: TurnId, approval_notify: &Notify) {
    for (id, cmd) in [("apr_par_1", "echo one"), ("apr_par_2", "echo two")] {
        let _ = tx.send(Ok(DriverEvent::ApprovalRequested {
            auto_review: None,
            turn_id: turn_id.clone(),
            approval_id: ApprovalId::try_new(id).expect("static approval id is valid"),
            tool_call_id: None,
            action: ApprovalAction::CommandExecution {
                command: cmd.to_owned(),
                cwd: None,
                reason: None,
            },
            options: Vec::new(),
        }));
    }
    // Emit a marker AFTER both approval requests so the test can deterministically confirm the
    // consumer has already processed and queued `apr_par_2` before resolving `apr_par_1`.
    let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
        turn_id: turn_id.clone(),
        item_id: "msg_par_marker".to_owned(),
        delta: "queued_both".to_owned(),
        phase: Some(AssistantMessagePhase::Commentary),
    }));
    approval_notify.notified().await;
    approval_notify.notified().await;
    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
        turn_id: turn_id.clone(),
        item_id: "msg_par".to_owned(),
        text: "both approved".to_owned(),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(12),
    }));
}

fn script_cumulative_usage(tx: &EventTx, turn_id: TurnId, reports: &[(u64, u64)]) {
    for &(input, output) in reports {
        let _ = tx.send(Ok(DriverEvent::UsageReported {
            turn_id: Some(turn_id.clone()),
            usage: UsageReport {
                scope: UsageScope::Cumulative,
                input_tokens: Some(input),
                output_tokens: Some(output),
                total_tokens: Some(input + output),
                ..UsageReport::default()
            },
        }));
    }
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(5),
    }));
}

fn script_lag_fill(tx: &EventTx, turn_id: TurnId) {
    let chunk = "x".repeat(16 * 1024);
    for _ in 0..80 {
        let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
            turn_id: turn_id.clone(),
            item_id: "msg_fill".to_owned(),
            delta: chunk.clone(),
            phase: Some(AssistantMessagePhase::FinalAnswer),
        }));
    }
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(10),
    }));
}

fn script_lag_evict(tx: &EventTx, turn_id: TurnId) {
    for idx in 0..1_100 {
        let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
            turn_id: turn_id.clone(),
            item_id: format!("msg_evict_{idx}"),
            text: format!("{idx} "),
            phase: Some(AssistantMessagePhase::FinalAnswer),
        }));
    }
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(10),
    }));
}

async fn script_deny_approval(tx: &EventTx, turn_id: TurnId, approval_notify: &Notify) {
    let apr_id = ApprovalId::try_new("apr_deny_1").expect("static approval id is valid");
    let _ = tx.send(Ok(DriverEvent::ApprovalRequested {
        auto_review: None,
        turn_id: turn_id.clone(),
        approval_id: apr_id,
        tool_call_id: None,
        action: ApprovalAction::CommandExecution {
            command: "rm -rf /tmp/foo".to_owned(),
            cwd: None,
            reason: None,
        },
        options: Vec::new(),
    }));
    approval_notify.notified().await;
    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
        turn_id: turn_id.clone(),
        item_id: "msg_deny".to_owned(),
        text: "Understood, skipping command.".to_owned(),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(10),
    }));
}

fn script_rate_limit(tx: &EventTx, turn_id: TurnId) {
    let _ = tx.send(Ok(DriverEvent::QuotaUpdated {
        snapshot: QuotaSnapshot {
            model_groups: Vec::new(),
            plan_type: Some("pro".to_owned()),
            ordinary_usage_allowed: Some(false),
            buckets: vec![QuotaBucket {
                limit_id: "codex".to_owned(),
                limit_name: Some("Codex".to_owned()),
                primary: Some(QuotaWindow {
                    used_percent: 100,
                    window_duration_mins: Some(300),
                    resets_at_ms: Some(4_102_444_800_000),
                }),
                secondary: None,
                credits: None,
                spend_control_reached: Some(false),
                plan_type: Some("pro".to_owned()),
                rate_limit_reached_type: Some("rate_limit_reached".to_owned()),
            }],
        },
    }));
    let _ = tx.send(Ok(DriverEvent::TurnFailed {
        turn_id,
        failure: TurnFailure {
            kind: TurnFailureKind::RateLimited {
                reset_at_ms: Some(4_102_444_800_000),
            },
            message: "usage limit exceeded".to_owned(),
            additional_details: None,
        },
        duration_ms: Some(5),
    }));
}

fn script_echo(tx: &EventTx, turn_id: TurnId, text: &str) {
    let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
        turn_id: turn_id.clone(),
        item_id: format!("msg_{turn_id}"),
        delta: format!("Echo: {text}"),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
        turn_id: turn_id.clone(),
        item_id: format!("msg_{turn_id}"),
        text: format!("Echo: {text}"),
        phase: Some(AssistantMessagePhase::FinalAnswer),
    }));
    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
        turn_id,
        duration_ms: Some(5),
    }));
}

pub(super) async fn seed_project_ws_provider(
    client: &mut RpcClient,
    repo_dir: &Path,
    isolation: HomeIsolation,
) -> (
    harn_protocol::ProjectId,
    harn_protocol::WorkspaceId,
    harn_protocol::ProviderInstance,
) {
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_dir.display().to_string(),
                name: Some("demo".to_owned()),
                default_base_ref: Some("main".to_owned()),
            }),
        )
        .await;
    let prov: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Codex Work".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation,
            }),
        )
        .await;
    (project.project.id, project.workspace.id, prov)
}

pub(super) async fn create_thread(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    provider_instance_id: &harn_protocol::ProviderInstanceId,
    title: Option<&str>,
) -> harn_protocol::Thread {
    let res: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: workspace_id.clone(),
                provider_instance_id: provider_instance_id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                title: title.map(str::to_owned),
            }),
        )
        .await;
    res.thread
}

pub(super) async fn send_message(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    text: &str,
) -> ThreadSendMessageResult {
    client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread_id.clone(),
                text: text.to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await
}

pub(super) async fn wait_for_thread_status(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    thread_id: &harn_protocol::ThreadId,
    predicate: impl Fn(&ThreadStatus) -> bool,
) -> harn_protocol::Thread {
    let deadline = time::Instant::now() + Duration::from_secs(5);
    loop {
        let listed: ThreadListResult = client
            .call(
                METHOD_THREAD_LIST,
                Some(ThreadListParams {
                    workspace_id: Some(workspace_id.clone()),
                }),
            )
            .await;
        if let Some(thread) = listed.threads.into_iter().find(|t| &t.id == thread_id)
            && predicate(&thread.status)
        {
            return thread;
        }
        assert!(
            time::Instant::now() < deadline,
            "timed out waiting for expected status on thread {thread_id}"
        );
        time::sleep(Duration::from_millis(15)).await;
    }
}

pub(super) async fn assert_provider_probe_and_quota(
    client: &mut RpcClient,
    fake_driver: &ScriptedFakeDriver,
    project_id: &harn_protocol::ProjectId,
    instance: &harn_protocol::ProviderInstance,
) {
    let listed_projects: ProjectListResult = client
        .call(METHOD_PROJECT_LIST, Some(ProjectListParams::default()))
        .await;
    assert_eq!(listed_projects.projects.len(), 1);
    let listed_ws: WorkspaceListResult = client
        .call(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project_id.clone()),
            }),
        )
        .await;
    assert_eq!(listed_ws.workspaces.len(), 1);

    let harn_protocol::ProviderIsolation::Managed { home_dir } = &instance.isolation else {
        panic!("expected managed home")
    };
    let home_dir = PathBuf::from(home_dir);
    assert!(home_dir.is_dir());
    assert_eq!(
        fs::metadata(&home_dir)
            .expect("home dir metadata should be readable")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        instance.id.as_str(),
        instance.id.as_str().to_ascii_lowercase()
    );

    let listed_prov: Vec<harn_protocol::ProviderInstance> = client
        .call::<serde_json::Value, _>(METHOD_PROVIDER_LIST_INSTANCES, None)
        .await;
    assert_eq!(listed_prov.len(), 1);

    let probe: harn_protocol::ProviderInstanceHealth = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: instance.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;

    assert!(matches!(probe.health, ProviderHealthStatus::Healthy { .. }));

    fake_driver.set_probe_quota_percent(35);
    let refreshed: harn_protocol::ProviderQuota = client
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: instance.id.clone(),
            }),
        )
        .await;
    assert_eq!(
        refreshed
            .snapshot
            .as_ref()
            .expect("quota snapshot expected")
            .buckets[0]
            .primary
            .as_ref()
            .expect("primary quota window expected")
            .used_percent,
        35
    );
}

pub(super) async fn assert_invalid_approval_transitions(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    approval_id: &ApprovalId,
) {
    let overlap_err = client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread_id.clone(),
                text: "overlap".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    assert_eq!(overlap_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert_eq!(
        overlap_err.kind(),
        Some(&RpcErrorKind::InvalidStateTransition)
    );

    let bad_apr_err = client
        .call_err(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new("apr_wrong").expect("static id valid"),
                decision: ApprovalDecision::AllowOnce,
            }),
        )
        .await;
    assert_eq!(bad_apr_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let wrong_answer_err = client
        .call_err(
            METHOD_THREAD_ANSWER_QUESTION,
            Some(ThreadAnswerQuestionParams {
                thread_id: thread_id.clone(),
                approval_id: approval_id.clone(),
                answers: BTreeMap::new(),
            }),
        )
        .await;
    assert_eq!(wrong_answer_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
}

pub(super) async fn assert_approval_and_question_turn(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    thread_id: &harn_protocol::ThreadId,
) {
    let sent = send_message(client, thread_id, "approval_and_question").await;
    let at_approval = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let approval_id = match &at_approval.status {
        ThreadStatus::NeedsDecision {
            turn_id,
            approval_id,
        } => {
            assert_eq!(turn_id, &sent.turn_id);
            approval_id.clone()
        }
        other => panic!("expected NeedsDecision, got {other:?}"),
    };
    assert_eq!(approval_id.as_str(), "apr_cmd_1");

    let mid_status: SystemStatusResult = client
        .call::<serde_json::Value, _>(METHOD_SYSTEM_STATUS, None)
        .await;
    assert_eq!(mid_status.active_turns, 1);
    assert_eq!(
        mid_status.focus_counts,
        FocusCounts {
            needs_decision: 1,
            ready: 0,
            error: 0,
        }
    );

    assert_invalid_approval_transitions(client, thread_id, &approval_id).await;

    let approve_res: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id,
                decision: ApprovalDecision::AllowOnce,
            }),
        )
        .await;
    assert!(approve_res.ok);

    let _ = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(
            s,
            ThreadStatus::NeedsDecision { approval_id, .. } if approval_id.as_str() == "apr_q_1"
        )
    })
    .await;

    let wrong_method_err = client
        .call_err(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new("apr_q_1").expect("static id valid"),
                decision: ApprovalDecision::AllowOnce,
            }),
        )
        .await;
    assert_eq!(wrong_method_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let answer_res: ThreadAnswerQuestionResult = client
        .call(
            METHOD_THREAD_ANSWER_QUESTION,
            Some(ThreadAnswerQuestionParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new("apr_q_1").expect("static id valid"),
                answers: BTreeMap::from([
                    ("env".to_owned(), vec!["staging".to_owned()]),
                    ("token".to_owned(), vec!["private-test-answer".to_owned()]),
                ]),
            }),
        )
        .await;
    assert!(answer_res.ok);
}
