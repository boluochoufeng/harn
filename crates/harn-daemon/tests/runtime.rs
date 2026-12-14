//! End-to-end runtime integration tests for `harn-daemon`:
//! full thread state machine, approvals/questions, cancel, rate limits & `QuotaTracker`,
//! `system.subscribe_events` `after_seq` replay + live push, restart resume, and shutdown cleanup.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use harn_agent::acp::{AcpAgent, AcpDriver, AcpDriverConfig, AcpLaunch};
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, ModelInfo, QuestionItem, QuestionOption,
    SessionStartSpec, ToolCallInput, ToolCallKind, ToolCallResult, ToolCallStatus, TurnFailure,
    TurnFailureKind, TurnRequest,
};
use harn_daemon::{BoundedLineReader, DaemonConfig, DaemonServer, DriverRegistry};
use harn_ledger::QuotaAvailability;
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    AssistantMessageEvent, AssistantMessagePhase, ClientKind, DriverKind,
    EventAppendedNotification, EventKind, EventPayload, EventSeq, FocusCounts,
    FocusCountsChangedNotification, HomeIsolation, MAX_FRAME_BYTES, METHOD_PROJECT_ADD,
    METHOD_PROJECT_LIST, METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_ANSWER_QUESTION,
    METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST,
    METHOD_THREAD_MARK_READ, METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE,
    METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_REGISTER_LOCAL, NOTIF_EVENT_APPENDED,
    NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_QUOTA_UPDATED, NOTIF_THREAD_STATUS_CHANGED, PROTOCOL_VERSION,
    PermissionModeOption, PlanStepStatus, ProbeFreshness, ProjectAddParams, ProjectAddResult,
    ProjectListParams, ProjectListResult, ProviderAddInstanceParams, ProviderAddInstanceResult,
    ProviderHealthStatus, ProviderListInstancesResult, ProviderProbeHealthParams,
    ProviderProbeHealthResult, ProviderRefreshQuotaParams, ProviderRefreshQuotaResult, QuotaBucket,
    QuotaSnapshot, QuotaUpdatedNotification, QuotaWindow, RPC_CODE_INVALID_STATE_TRANSITION,
    RequestId, RpcErrorKind, RpcFrame, RpcNotification, RpcRequest, RpcResponse, SystemHelloParams,
    SystemHelloResult, SystemStatusResult, SystemSubscribeEventsParams,
    SystemSubscribeEventsResult, ThreadAnswerQuestionParams, ThreadAnswerQuestionResult,
    ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult,
    ThreadEventsParams, ThreadEventsResult, ThreadListParams, ThreadListResult,
    ThreadMarkReadParams, ThreadMarkReadResult, ThreadResolveApprovalParams,
    ThreadResolveApprovalResult, ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus,
    ThreadStatusChangedNotification, ToolResultEvent, TurnId, UsageReport, UsageScope,
    WorkspaceListParams, WorkspaceListResult, WorkspaceRegisterLocalParams,
    WorkspaceRegisterLocalResult, decode_frame, encode_ndjson_line,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir {
    root: PathBuf,
}

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("hg1-{tag}-{pid}-{seq}"));
        fs::create_dir_all(&root).expect("short temp dir should be created");
        Self { root }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("h")
    }

    fn make_dir(&self, rel: &str) -> PathBuf {
        let dir = self.root.join(rel);
        fs::create_dir_all(&dir).expect("workspace fixture dir should be created");
        dir
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct RpcClient {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: i64,
    buffered_notifications: Vec<RpcNotification>,
}

impl RpcClient {
    async fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path)
            .await
            .expect("client should connect to harnd socket");
        let (read_half, write_half) = stream.into_split();
        let mut client = Self {
            reader: BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES),
            writer: write_half,
            next_id: 1,
            buffered_notifications: Vec::new(),
        };
        let hello: SystemHelloResult = client
            .call(
                METHOD_SYSTEM_HELLO,
                Some(SystemHelloParams {
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: ClientKind::Cli,
                }),
            )
            .await;
        assert_eq!(hello.harnd_version, env!("CARGO_PKG_VERSION"));
        client
    }

    async fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> R {
        match self.call_raw(method, params).await {
            RpcResponse::Ok { result, .. } => {
                serde_json::from_value(result).expect("rpc result should deserialize")
            }
            RpcResponse::Err { error, .. } => {
                panic!("unexpected rpc error calling {method}: {error:?}")
            }
        }
    }

    async fn call_err<P: Serialize>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> harn_protocol::RpcErrorObject {
        match self.call_raw(method, params).await {
            RpcResponse::Err { error, .. } => error,
            RpcResponse::Ok { result, .. } => {
                panic!("expected rpc error calling {method}, got ok: {result}")
            }
        }
    }

    async fn call_raw<P: Serialize>(&mut self, method: &str, params: Option<P>) -> RpcResponse {
        let id = RequestId::Int(self.next_id);
        self.next_id += 1;
        let params_val = params.map(|p| serde_json::to_value(p).expect("params should serialize"));
        let line = encode_ndjson_line(&RpcFrame::Request(RpcRequest::new(
            id.clone(),
            method,
            params_val,
        )))
        .expect("request frame should encode");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write should succeed");
        self.writer.flush().await.expect("flush should succeed");

        loop {
            let frame = self.recv_frame().await;
            match frame {
                RpcFrame::Response(resp) => {
                    assert_eq!(resp.id(), Some(&id));
                    return resp;
                }
                RpcFrame::Notification(notif) => {
                    self.buffered_notifications.push(notif);
                }
                RpcFrame::Request(req) => panic!("unexpected server request: {req:?}"),
            }
        }
    }

    async fn recv_frame(&mut self) -> RpcFrame {
        let line = time::timeout(Duration::from_secs(5), self.reader.next_line())
            .await
            .expect("reading frame timed out")
            .expect("frame read failed")
            .expect("unexpected EOF while waiting for frame");
        decode_frame(&line).expect("server frame must be valid JSON-RPC")
    }

    async fn next_notification(&mut self) -> RpcNotification {
        if !self.buffered_notifications.is_empty() {
            return self.buffered_notifications.remove(0);
        }
        match self.recv_frame().await {
            RpcFrame::Notification(notif) => notif,
            other => panic!("expected notification, got {other:?}"),
        }
    }
}

struct MpscEventStream {
    rx: mpsc::UnboundedReceiver<Result<DriverEvent, DriverError>>,
}

impl Stream for MpscEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

type RecordedQuestionAnswer = (ApprovalId, BTreeMap<String, Vec<String>>);

#[derive(Debug, Default)]
struct FakeDriverTelemetry {
    finish: Arc<Notify>,
    start_specs: Mutex<Vec<SessionStartSpec>>,
    sent_prompts: Mutex<Vec<String>>,
    sent_efforts: Mutex<Vec<Option<String>>>,
    resolved_approvals: Mutex<Vec<(ApprovalId, ApprovalDecision)>>,
    answered_questions: Mutex<Vec<RecordedQuestionAnswer>>,
    cancelled_turns: Mutex<Vec<TurnId>>,
    closed_sessions: AtomicUsize,
}

/// Scripted fake Codex driver that reacts deterministically to prompt directives:
/// - `"approval_and_question"`: emits tool call + `ApprovalRequested` -> waits for resolve ->
///   emits echoed `ApprovalResolved` + `QuestionAsked` -> waits for answer -> emits cumulative usage
///   (twice to test dedup) + assistant delta/completed + `TurnCompleted`.
/// - `"two_approvals"`: emits two simultaneous `ApprovalRequested` prompts back-to-back and waits
///   for both to be resolved before completing.
/// - `"deny_approval"`: emits `ApprovalRequested` -> waits for resolve -> completes cleanly.
/// - `"wait_cancel"`: emits assistant delta and waits until `cancel_turn` is called -> `TurnInterrupted`.
/// - `"wait_cancel_in_approval"`: emits `ApprovalRequested` and waits until `cancel_turn` -> `TurnInterrupted`.
/// - `"rate_limit"`: emits `QuotaUpdated` + `TurnFailed(RateLimited)`.
/// - `"stream_rate_limit_err"`: emits a post-start `Err(DriverError::RateLimited)` on the stream.
/// - `"usage_boot1"` / `"usage_boot2"`: emits Codex-style cross-restart cumulative usage totals.
/// - `"lag_fill"` / `"lag_evict"`: fills the Unix socket buffer and overflows the 1,024-slot ring.
/// - `"hold_open"`: stays open until session is closed (for shutdown/reconcile tests).
/// - anything else: emits assistant delta + completed + `TurnCompleted` immediately.
struct ScriptedFakeDriver {
    model: Option<ModelInfo>,
    telemetry: Arc<FakeDriverTelemetry>,
    session_counter: AtomicU64,
    quota_used_percent: Mutex<u32>,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
    close_entered: Arc<Notify>,
    close_gate: Mutex<Option<Arc<Notify>>>,
}

impl ScriptedFakeDriver {
    fn new() -> Self {
        Self {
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

    fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.start_gate.lock().expect("start_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.start_entered), gate)
    }

    fn pause_next_close(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.close_gate.lock().expect("close_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.close_entered), gate)
    }

    fn set_probe_quota_percent(&self, percent: u32) {
        *self
            .quota_used_percent
            .lock()
            .expect("quota mutex poisoned") = percent;
    }

    fn telemetry(&self) -> Arc<FakeDriverTelemetry> {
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
        DriverKind::Codex
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        harn_agent::codex::CodexDriver::new().instance_profile()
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
                        id: "own".to_owned(),
                        label: "Own".to_owned(),
                        description: None,
                        is_read_only_hint: None,
                    },
                    PermissionModeOption {
                        id: "ask".to_owned(),
                        label: "Ask".to_owned(),
                        description: None,
                        is_read_only_hint: Some(false),
                    },
                ],
                default_permission_mode: Some("own".to_owned()),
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
        self.cancel_notify.notify_one();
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

    match prompt.as_str() {
        "approval_and_question" => {
            script_approval_and_question(&tx, turn_id, &signals.approval, &signals.question).await;
        }
        "two_approvals" => script_two_approvals(&tx, turn_id, &signals.approval).await,
        "deny_approval" => script_deny_approval(&tx, turn_id, &signals.approval).await,
        "wait_complete" => {
            signals.finish.notified().await;
            script_echo(&tx, turn_id, &prompt);
        }
        "wait_cancel" => {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                turn_id: turn_id.clone(),
                item_id: "msg_cancel".to_owned(),
                delta: "Working...".to_owned(),
                phase: Some(AssistantMessagePhase::Commentary),
            }));
            signals.cancel.notified().await;
            let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                turn_id,
                duration_ms: Some(20),
            }));
        }
        "wait_cancel_in_approval" => {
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
            signals.cancel.notified().await;
            let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                turn_id,
                duration_ms: Some(15),
            }));
        }
        "rate_limit" => script_rate_limit(&tx, turn_id),
        "stream_rate_limit_err" => {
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
                is_secret: false,
            },
            QuestionItem {
                id: "token".into(),
                header: None,
                question: "Access token?".into(),
                options: vec![],
                allow_other: true,
                is_secret: true,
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
        let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
            turn_id: turn_id.clone(),
            item_id: "msg_evict".to_owned(),
            delta: format!("{idx} "),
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

async fn seed_project_ws_provider(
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
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: project.project.id.clone(),
                path: repo_dir.display().to_string(),
                name: Some("main".to_owned()),
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let prov: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex Work".to_owned(),
                isolation,
            }),
        )
        .await;
    (project.project.id, ws.workspace.id, prov.instance)
}

async fn create_thread(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    provider_instance_id: &harn_protocol::ProviderInstanceId,
    title: Option<&str>,
) -> harn_protocol::Thread {
    let res: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: workspace_id.clone(),
                provider_instance_id: provider_instance_id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("ask".to_owned()),
                title: title.map(str::to_owned),
            }),
        )
        .await;
    res.thread
}

async fn send_message(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    text: &str,
) -> ThreadSendMessageResult {
    client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread_id.clone(),
                text: text.to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await
}

async fn wait_for_thread_status(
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

async fn assert_provider_probe_and_quota(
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

    let home_dir = PathBuf::from(
        instance
            .isolated_home_dir
            .as_ref()
            .expect("managed isolation must allocate home dir"),
    );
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

    let listed_prov: ProviderListInstancesResult = client
        .call::<serde_json::Value, _>(METHOD_PROVIDER_LIST_INSTANCES, None)
        .await;
    assert_eq!(listed_prov.instances.len(), 1);

    let probe: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(probe.instances.len(), 1);
    assert!(matches!(
        probe.instances[0].health,
        ProviderHealthStatus::Healthy { .. }
    ));

    fake_driver.set_probe_quota_percent(35);
    let refreshed: ProviderRefreshQuotaResult = client
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(instance.id.clone()),
            }),
        )
        .await;
    assert_eq!(
        refreshed.quotas[0]
            .quota_snapshot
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

async fn assert_invalid_approval_transitions(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    approval_id: &ApprovalId,
) {
    let overlap_err = client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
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

async fn assert_approval_and_question_turn(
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

#[tokio::test]
async fn full_lifecycle_approvals_questions_usage_dedup_and_invalid_transitions() {
    let temp = ShortTempDir::new("life");
    let project_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (project_id, workspace_id, provider) =
        seed_project_ws_provider(&mut client, &project_dir, HomeIsolation::Managed).await;
    assert_provider_probe_and_quota(&mut client, &fake_driver, &project_id, &provider).await;

    let thread = create_thread(
        &mut client,
        &workspace_id,
        &provider.id,
        Some("Lifecycle test"),
    )
    .await;
    assert_eq!(thread.status, ThreadStatus::Idle);
    let mut subscriber = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = subscriber
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(workspace_id.clone()),
            }),
        )
        .await;
    assert_approval_and_question_turn(&mut client, &workspace_id, &thread.id).await;

    let at_ready = wait_for_thread_status(&mut client, &workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(at_ready.total_input_tokens, 150);
    assert_eq!(at_ready.total_output_tokens, 50);
    assert_eq!(
        at_ready.provider_session_id.as_deref(),
        Some("fake_codex_session_1")
    );

    let mark_res: ThreadMarkReadResult = client
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                thread_id: thread.id.clone(),
            }),
        )
        .await;
    assert!(mark_res.ok);

    let final_status: SystemStatusResult = client
        .call::<serde_json::Value, _>(METHOD_SYSTEM_STATUS, None)
        .await;
    assert_eq!(final_status.active_turns, 0);
    assert_eq!(final_status.focus_counts, FocusCounts::default());

    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread.id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    assert_eq!(
        events
            .events
            .iter()
            .filter(|e| e.kind() == EventKind::ApprovalResolved)
            .count(),
        1,
        "echoed approval resolution must dedup"
    );
    assert_eq!(
        events
            .events
            .iter()
            .filter(|e| e.kind() == EventKind::QuestionAnswered)
            .count(),
        1,
        "question answer must record once"
    );

    let plan = events
        .events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::PlanUpdated(plan) => Some(plan),
            _ => None,
        })
        .unwrap();
    assert_eq!(plan.steps[0].status, PlanStepStatus::InProgress);
    let answered = events
        .events
        .iter()
        .find(|e| e.kind() == EventKind::QuestionAnswered)
        .unwrap();
    let EventPayload::QuestionAnswered(answered_payload) = &answered.payload else {
        panic!("expected QuestionAnswered payload");
    };
    assert_eq!(answered_payload.answers["env"][0], "staging");
    assert_eq!(answered_payload.answers["token"][0], "[REDACTED]");
    assert_eq!(
        telemetry.answered_questions.lock().unwrap()[0].1["token"][0],
        "private-test-answer"
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private-test-answer")
    );
    loop {
        let notif = subscriber.next_notification().await;
        if notif.method == NOTIF_EVENT_APPENDED {
            let event: harn_protocol::EventAppendedNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            if event.seq == answered.seq {
                assert_eq!(event.payload, answered.payload);
                break;
            }
        }
    }
    drop(subscriber);
    assert_deny_approval_turn(&mut client, &workspace_id, &thread.id).await;

    assert_eq!(telemetry.resolved_approvals.lock().unwrap().len(), 2);
    assert_eq!(telemetry.answered_questions.lock().unwrap().len(), 1);

    drop(client);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
}

async fn assert_deny_approval_turn(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    thread_id: &harn_protocol::ThreadId,
) {
    let _ = send_message(client, thread_id, "deny_approval").await;
    let _ = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let deny_res: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new("apr_deny_1").expect("static id valid"),
                decision: ApprovalDecision::Deny {
                    reason: Some("unsafe command".to_owned()),
                },
            }),
        )
        .await;
    assert!(deny_res.ok);
    let _ = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
}

#[tokio::test]
async fn provider_instructions_are_persisted_per_agy_instance_and_clearable() {
    use harn_protocol::{
        METHOD_PROVIDER_SET_SYSTEM_PROMPT, ProviderInstance, ProviderSetSystemPromptParams,
        RPC_CODE_INVALID_PARAMS,
    };
    let temp = ShortTempDir::new("instructions");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    for driver_kind in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
        let created: ProviderAddInstanceResult = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind,
                    isolation: HomeIsolation::Managed,
                    label: driver_kind.to_string(),
                }),
            )
            .await;
        let params = ProviderSetSystemPromptParams {
            instance_id: created.instance.id,
            system_prompt_append: "Keep answers brief.".into(),
        };
        if driver_kind == DriverKind::Agy {
            let updated: ProviderInstance = client
                .call(METHOD_PROVIDER_SET_SYSTEM_PROMPT, Some(params))
                .await;
            assert_eq!(
                updated.system_prompt_append.as_deref(),
                Some("Keep answers brief.")
            );
        } else {
            let error = client
                .call_err(METHOD_PROVIDER_SET_SYSTEM_PROMPT, Some(params))
                .await;
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
        }
    }
    let list: ProviderListInstancesResult = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(
        list.instances[0].system_prompt_append.as_deref(),
        Some("Keep answers brief.")
    );
    assert!(list.instances[1].system_prompt_append.is_none());
    let cleared: ProviderInstance = client
        .call(
            METHOD_PROVIDER_SET_SYSTEM_PROMPT,
            Some(ProviderSetSystemPromptParams {
                instance_id: list.instances[0].id.clone(),
                system_prompt_append: "  \n".into(),
            }),
        )
        .await;
    assert!(cleared.system_prompt_append.is_none());
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn acp_live_rpc_approvals_cancel_and_persist_events() {
    let temp = ShortTempDir::new("acp");
    let repo = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let mock = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../harn-agent/tests/mock_acp_agent.py")
        .canonicalize()
        .unwrap();
    let record = temp.root.join("acp-record.json");
    let driver = AcpDriver::with_config(
        AcpAgent::Agy,
        AcpDriverConfig {
            launch_override: Some(AcpLaunch {
                executable: "python3".into(),
                args: vec![
                    mock.display().to_string(),
                    "--record".into(),
                    record.display().to_string(),
                ],
            }),
            ..AcpDriverConfig::default()
        },
    );
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(driver)),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("ACP".into()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: project.project.id,
                path: repo.display().to_string(),
                name: None,
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                isolation: HomeIsolation::Managed,
                label: "Mock ACP".into(),
            }),
        )
        .await;
    assert_eq!(provider.instance.driver_kind, DriverKind::Agy);
    let health: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(provider.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    let ProviderHealthStatus::Healthy {
        models,
        allowed_permission_modes,
        ..
    } = &health.instances[0].health
    else {
        panic!(
            "mock ACP health probe failed: {:?}",
            health.instances[0].health
        );
    };
    assert_eq!(models.len(), 2);
    assert!(
        allowed_permission_modes
            .iter()
            .any(|mode| mode.id == "interactive")
    );
    let probe_record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(
        probe_record["env"]["HOME"],
        provider.instance.isolated_home_dir.as_deref().unwrap()
    );
    let workspace_id = ws.workspace.id;
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: workspace_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("model-b".into()),
                permission_mode: Some("interactive".into()),
                title: None,
            }),
        )
        .await;
    let thread_id = thread.thread.id;
    for decision in [
        Some(ApprovalDecision::SelectOption {
            option_id: "persist".into(),
        }),
        Some(ApprovalDecision::Deny {
            reason: Some("declined".into()),
        }),
        None,
    ] {
        let _ = send_message(&mut client, &thread_id, "mock turn").await;
        let pending = wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
            matches!(status, ThreadStatus::NeedsDecision { .. })
        })
        .await;
        let ThreadStatus::NeedsDecision { approval_id, .. } = pending.status else {
            panic!("ACP turn must be waiting for a human decision");
        };
        if let Some(decision) = decision {
            let result: ThreadResolveApprovalResult = client
                .call(
                    METHOD_THREAD_RESOLVE_APPROVAL,
                    Some(ThreadResolveApprovalParams {
                        thread_id: thread_id.clone(),
                        approval_id,
                        decision,
                    }),
                )
                .await;
            assert!(result.ok);
            wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
                matches!(status, ThreadStatus::Ready)
            })
            .await;
        } else {
            let result: ThreadCancelTurnResult = client
                .call(
                    METHOD_THREAD_CANCEL_TURN,
                    Some(ThreadCancelTurnParams {
                        thread_id: thread_id.clone(),
                    }),
                )
                .await;
            assert!(result.ok);
            wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
                matches!(status, ThreadStatus::Idle)
            })
            .await;
        }
    }
    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread_id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    let count = |kind| {
        events
            .events
            .iter()
            .filter(|event| event.kind() == kind)
            .count()
    };
    assert_eq!(count(EventKind::ApprovalRequested), 3);
    assert_eq!(count(EventKind::TurnCompleted), 2);
    assert_eq!(count(EventKind::TurnCancelled), 1);
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCall(tc) if tc.tool_call_id == "call-1\nopaque-id"
    )));
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::AssistantMessage(AssistantMessageEvent::Completed { text, .. })
            if text == "done"
    )));
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult(ToolResultEvent::Completed {
            status: ToolCallStatus::Declined,
            ..
        })
    )));
    drop(client);
    server.shutdown().await.unwrap();

    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let persisted: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id,
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    assert_eq!(persisted, events);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_turn_and_rate_limit_error_retry_flow() {
    let temp = ShortTempDir::new("cancel-rl");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (_project_id, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thread = create_thread(&mut client, &ws_id, &prov.id, None).await;
    let thread_id = thread.id;

    // 1. Cancel while Running -> Idle.
    let _ = send_message(&mut client, &thread_id, "wait_cancel").await;
    let cancel_res: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thread_id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;

    // 2. Cancel while NeedsDecision -> Idle.
    let _ = send_message(&mut client, &thread_id, "wait_cancel_in_approval").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let cancel_res2: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thread_id.clone(),
            }),
        )
        .await;
    assert!(cancel_res2.ok);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;

    // 3. Rate limit failure -> Error + QuotaTracker marks account rate limited -> retry succeeds.
    let _ = send_message(&mut client, &thread_id, "rate_limit").await;
    let errored = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert_eq!(
        errored.status,
        ThreadStatus::Error {
            code: "rate_limited".to_owned(),
            message: "usage limit exceeded".to_owned(),
        }
    );
    assert_eq!(
        server.quota_availability(&prov.id),
        QuotaAvailability::RateLimited {
            earliest_reset_at_ms: Some(4_102_444_800_000),
        }
    );

    let _ = send_message(&mut client, &thread_id, "hello after retry").await;
    let recovered = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(recovered.status, ThreadStatus::Ready);

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_during_session_launch_converges_cleanly_without_orphaning_session() {
    let temp = ShortTempDir::new("launch-cancel");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Launch cancel")).await;

    let (start_entered, release_start) = fake_driver.pause_next_start();
    let send_thread_id = thr.id.clone();
    let send_task = tokio::spawn(async move {
        let err = c1
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    thread_id: send_thread_id,
                    text: "should never reach driver".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        (c1, err)
    });

    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("timed out waiting for driver start_session");
    let cancel_res: ThreadCancelTurnResult = c2
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thr.id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);

    // Still Running while launch finishes cleanly; now release `start_session`.
    release_start.notify_one();
    let (mut c1, send_err) = send_task.await.unwrap();
    assert_eq!(send_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let after = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;
    assert_eq!(after.status, ThreadStatus::Idle);
    assert!(telemetry.sent_prompts.lock().unwrap().is_empty());

    // Subsequent send reuses the cleanly parked session and finishes Ready.
    let _ = send_message(&mut c1, &thr.id, "after launch cancel").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 1);

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
}

async fn resolve_approval_once(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    apr_id: &str,
) {
    let res: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new(apr_id).expect("static approval id is valid"),
                decision: ApprovalDecision::AllowOnce,
            }),
        )
        .await;
    assert!(res.ok);
}

#[tokio::test]
async fn simultaneous_approvals_queue_in_order_with_strict_chronology() {
    let temp = ShortTempDir::new("par-apr");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut client, &ws_id, &prov.id, Some("Parallel approvals")).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;

    let _ = send_message(&mut client, &thr.id, "two_approvals").await;
    // Wait for `ApprovalRequested(apr_par_1)` AND the marker emitted AFTER `apr_par_2`, proving
    // `apr_par_2` is already queued in `pending_decisions` before we resolve `apr_par_1`.
    let mut saw_apr_1 = false;
    let mut saw_queued_marker = false;
    while !(saw_apr_1 && saw_queued_marker) {
        let notif = sub.next_notification().await;
        if notif.method == NOTIF_EVENT_APPENDED {
            let ev: EventAppendedNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            match &ev.payload {
                EventPayload::ApprovalRequested(req) => {
                    assert_eq!(req.approval_id.as_str(), "apr_par_1");
                    saw_apr_1 = true;
                }
                EventPayload::AssistantMessage(AssistantMessageEvent::Delta { delta, .. })
                    if delta == "queued_both" =>
                {
                    saw_queued_marker = true;
                }
                _ => {}
            }
        }
    }
    resolve_approval_once(&mut client, &thr.id, "apr_par_1").await;

    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(
            s,
            ThreadStatus::NeedsDecision { approval_id, .. } if approval_id.as_str() == "apr_par_2"
        )
    })
    .await;
    resolve_approval_once(&mut client, &thr.id, "apr_par_2").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    // Verify canonical chronology: resolved(1) < requested(2) < resolved(2) < completed.
    let history: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thr.id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    let seq_of = |kind: EventKind, apr: Option<&str>| {
        history
            .events
            .iter()
            .find(|e| {
                e.kind() == kind
                    && apr.is_none_or(|id| match &e.payload {
                        EventPayload::ApprovalRequested(ev) => ev.approval_id.as_str() == id,
                        EventPayload::ApprovalResolved(ev) => ev.approval_id.as_str() == id,
                        EventPayload::QuestionAsked(ev) => ev.approval_id.as_str() == id,
                        EventPayload::QuestionAnswered(ev) => ev.approval_id.as_str() == id,
                        _ => false,
                    })
            })
            .map(|e| e.seq)
            .expect("expected event in history")
    };
    assert!(
        seq_of(EventKind::ApprovalResolved, Some("apr_par_1"))
            < seq_of(EventKind::ApprovalRequested, Some("apr_par_2"))
    );
    assert!(
        seq_of(EventKind::ApprovalResolved, Some("apr_par_2"))
            < seq_of(EventKind::TurnCompleted, None)
    );

    drop(sub);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_start_stream_error_evicts_cached_session_and_rejects_relative_path() {
    async fn next_model(client: &mut RpcClient) -> Option<ModelInfo> {
        loop {
            let notif = client.next_notification().await;
            if notif.method == harn_protocol::NOTIF_THREAD_MODEL_CHANGED {
                return serde_json::from_value::<harn_protocol::ThreadModelChangedNotification>(
                    notif.params.unwrap(),
                )
                .unwrap()
                .model;
            }
        }
    }

    let temp = ShortTempDir::new("stream-err");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let mut driver = ScriptedFakeDriver::new();
    driver.model = Some(ModelInfo {
        id: "live".into(),
        display_name: "Live".into(),
        is_default: true,
        reasoning_efforts: harn_protocol::ReasoningEffortCatalog::Supported {
            options: ["low".into()]
                .into_iter()
                .map(|id| harn_protocol::ReasoningEffortOption { id, label: None })
                .collect(),
            default: Some("low".into()),
        },
    });
    let fake_driver = Arc::new(driver);
    let telemetry = fake_driver.telemetry();
    let server =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(fake_driver))
            .await
            .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let rel_err = client
        .call_err(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: "./relative".to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(rel_err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut client, &ws_id, &prov.id, Some("Stream err")).await;

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    let _ = send_message(&mut client, &thr.id, "prime session").await;
    assert_eq!(next_model(&mut sub).await.unwrap().id, "live");
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let _ = send_message(&mut client, &thr.id, "stream_rate_limit_err").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);

    assert_eq!(next_model(&mut sub).await, None);
    let _ = send_message(&mut client, &thr.id, "retry cleanly").await;
    assert_eq!(next_model(&mut sub).await.unwrap().id, "live");
    drop(sub);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 2);

    drop(client);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
async fn cancel_during_broken_session_close_blocks_overlap_and_emits_single_terminal_event() {
    let temp = ShortTempDir::new("close-cancel");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Close cancel race")).await;

    let (close_entered, release_close) = fake_driver.pause_next_close();
    let _ = send_message(&mut c1, &thr.id, "stream_rate_limit_err").await;
    time::timeout(Duration::from_secs(5), close_entered.notified())
        .await
        .expect("timed out waiting for broken session close to begin");

    // Cancel while the broken session is mid-close: must record intent without exposing Idle.
    let cancel_res: ThreadCancelTurnResult = c2
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thr.id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);

    let overlap_err = c2
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thr.id.clone(),
                text: "must not overlap closing session".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    assert_eq!(overlap_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    // Release close -> consumer converges cleanly to Idle with exactly one terminal event.
    release_close.notify_one();
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);

    let history: ThreadEventsResult = c2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thr.id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    let cancelled_count = history
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::TurnCancelled)
        .count();
    let error_count = history
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::Error)
        .count();
    assert_eq!((cancelled_count, error_count), (1, 0));

    // Subsequent send starts a clean resumed session and completes Ready.
    let _ = send_message(&mut c1, &thr.id, "resumed after close").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 2);

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
async fn resumed_session_after_restart_does_not_double_count_cumulative_usage() {
    let temp = ShortTempDir::new("resume-usage");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());

    let (ws_id, thr_id) = {
        let server1 = DaemonServer::start_with_drivers(
            &config,
            DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
        )
        .await
        .unwrap();
        let mut c1 = RpcClient::connect(server1.socket_path()).await;
        let (_prj, ws_id, prov) =
            seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
        let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Usage resume")).await;
        let _ = send_message(&mut c1, &thr.id, "usage_boot1").await;
        let done = wait_for_thread_status(&mut c1, &ws_id, &thr.id, |s| {
            matches!(s, ThreadStatus::Ready)
        })
        .await;
        assert_eq!(
            (done.total_input_tokens, done.total_output_tokens),
            (18_381, 45)
        );
        drop(c1);
        server1.shutdown().await.unwrap();
        (ws_id, thr.id)
    };

    let server2 = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut c2 = RpcClient::connect(server2.socket_path()).await;
    let _ = send_message(&mut c2, &thr_id, "usage_boot2").await;
    let done2 = wait_for_thread_status(&mut c2, &ws_id, &thr_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(
        (done2.total_input_tokens, done2.total_output_tokens),
        (36_830, 56)
    );

    drop(c2);
    server2.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_rate_limit_without_snapshot_reaches_live_and_reconnecting_clients() {
    let temp = ShortTempDir::new("limit");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws_id, provider) = seed_project_ws_provider(
        &mut client,
        &temp.make_dir("repo"),
        HomeIsolation::HostDefault,
    )
    .await;
    let thread = create_thread(&mut client, &ws_id, &provider.id, None).await;
    let expected = QuotaAvailability::RateLimited {
        earliest_reset_at_ms: Some(4_102_444_800_000),
    };
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    send_message(&mut client, &thread.id, "stream_rate_limit_err").await;
    let live = loop {
        let notif = sub.next_notification().await;
        if notif.method == NOTIF_QUOTA_UPDATED {
            break serde_json::from_value::<QuotaUpdatedNotification>(notif.params.unwrap())
                .unwrap();
        }
    };
    assert_eq!(live.provider_instance_id, provider.id);
    assert_eq!(live.quota_availability, expected);
    assert_eq!(live.quota_snapshot, None);
    assert_eq!(live.updated_at_ms, None);
    let listed: ProviderListInstancesResult = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(listed.instances[0].quota_availability, expected);

    let mut reconnect = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = reconnect
        .call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>)
        .await;
    let mut catalog_seen = false;
    loop {
        let notif = reconnect.next_notification().await;
        match notif.method.as_str() {
            harn_protocol::NOTIF_CATALOG_SNAPSHOT => {
                let catalog: harn_protocol::CatalogSnapshotNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                assert_eq!(catalog.provider_instances, listed.instances);
                catalog_seen = true;
            }
            NOTIF_QUOTA_UPDATED => {
                assert_eq!(
                    serde_json::from_value::<QuotaUpdatedNotification>(notif.params.unwrap())
                        .unwrap(),
                    live
                );
                break;
            }
            _ => {}
        }
    }
    assert!(catalog_seen);
    drop((client, sub, reconnect));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn lagged_subscriber_resyncs_catalog_status_focus_and_quota_projections() {
    let temp = ShortTempDir::new("lag-resync");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut ctrl, &ws_id, &prov.id, Some("Lag test")).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_SNAPSHOT
    );
    assert_eq!(
        sub.next_notification().await.method,
        NOTIF_THREAD_STATUS_CHANGED
    );
    assert_eq!(
        sub.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );

    // 1. Fill `sub`'s Unix socket send/recv buffer so its writer blocks while `sub` is idle.
    let _ = send_message(&mut ctrl, &thr.id, "lag_fill").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    // 2. Emit `quota.updated` (35%) while `sub` is blocked, then push >1024 events so that
    //    notification is evicted from the broadcast ring and can ONLY arrive via lag resync.
    fake_driver.set_probe_quota_percent(35);
    let _: ProviderProbeHealthResult = ctrl
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(prov.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    let _ = send_message(&mut ctrl, &thr.id, "lag_evict").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let _: ThreadMarkReadResult = ctrl
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                thread_id: thr.id.clone(),
            }),
        )
        .await;

    // This delta is still in the ring but is superseded by the recovery snapshot.
    let added = create_thread(&mut ctrl, &ws_id, &prov.id, Some("During lag")).await;
    let mut saw_catalog = false;
    let mut saw_idle = false;
    let mut saw_zero_focus = false;
    let mut saw_quota_35 = false;
    let deadline = time::Instant::now() + Duration::from_secs(10);
    while !(saw_catalog && saw_idle && saw_zero_focus && saw_quota_35) {
        assert!(
            time::Instant::now() < deadline,
            "timed out waiting for lag projection resync (catalog={saw_catalog}, idle={saw_idle}, focus={saw_zero_focus}, quota={saw_quota_35})"
        );
        let notif = sub.next_notification().await;
        match notif.method.as_str() {
            harn_protocol::NOTIF_CATALOG_SNAPSHOT => {
                let catalog: harn_protocol::CatalogSnapshotNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                assert!(catalog.threads.contains(&added));
                saw_catalog = true;
            }
            harn_protocol::NOTIF_CATALOG_CHANGED => panic!("stale catalog delta during recovery"),
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if st.thread_id == thr.id && st.status == ThreadStatus::Idle {
                    saw_idle = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let fc: FocusCountsChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if FocusCounts::from(fc) == FocusCounts::default() {
                    saw_zero_focus = true;
                }
            }
            NOTIF_QUOTA_UPDATED => {
                let q: QuotaUpdatedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                let used = q
                    .quota_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.buckets.first())
                    .and_then(|b| b.primary.as_ref())
                    .map(|p| p.used_percent);
                if q.provider_instance_id == prov.id && used == Some(35) {
                    saw_quota_35 = true;
                }
            }
            _ => {}
        }
    }

    let fresh = create_thread(&mut ctrl, &ws_id, &prov.id, Some("After recovery")).await;
    let change = sub.next_notification().await;
    assert_eq!(change.method, harn_protocol::NOTIF_CATALOG_CHANGED);
    assert_eq!(change.params.unwrap()["thread"]["id"], fresh.id.as_str());

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn initial_subscribe_reconnect_resyncs_offline_mark_read_without_new_events() {
    let temp = ShortTempDir::new("reconn-proj");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut ctrl, &ws_id, &prov.id, Some("Reconnect state")).await;

    let _ = send_message(&mut ctrl, &thr.id, "finish before disconnect").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let before_disconnect: ThreadEventsResult = ctrl
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thr.id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    let last_seen_seq = before_disconnect.events.last().unwrap().seq;

    // While the subscriber is offline, another client marks the thread read (no canonical event!).
    let _: ThreadMarkReadResult = ctrl
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                thread_id: thr.id.clone(),
            }),
        )
        .await;

    // Reconnecting with `after_seq = last_seen_seq` must still push Idle + zero FocusCounts.
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let sub_res: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: last_seen_seq,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    assert_eq!(sub_res.latest_event_seq, last_seen_seq);

    let mut saw_idle = false;
    let mut saw_zero_focus = false;
    let deadline = time::Instant::now() + Duration::from_secs(5);
    while !(saw_idle && saw_zero_focus) {
        assert!(
            time::Instant::now() < deadline,
            "timed out waiting for reconnect projection snapshot"
        );
        let notif = sub.next_notification().await;
        match notif.method.as_str() {
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if st.thread_id == thr.id && st.status == ThreadStatus::Idle {
                    saw_idle = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let fc: FocusCountsChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if FocusCounts::from(fc) == FocusCounts::default() {
                    saw_zero_focus = true;
                }
            }
            NOTIF_EVENT_APPENDED => panic!("unexpected canonical event after latest seq"),
            _ => {}
        }
    }

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

async fn collect_ws_notifications(
    sub: &mut RpcClient,
    ws1_id: &harn_protocol::WorkspaceId,
    prov_id: &harn_protocol::ProviderInstanceId,
    after_seq: EventSeq,
    second_turn_id: &TurnId,
) -> Vec<EventSeq> {
    let mut seen_seqs = Vec::new();
    let mut seen_set = HashSet::new();
    let mut saw_second_complete = false;
    let mut saw_status_ready = false;
    let mut saw_focus = false;
    let mut saw_quota = false;

    let deadline = time::Instant::now() + Duration::from_secs(5);
    while !(saw_second_complete && saw_status_ready && saw_focus && saw_quota) {
        assert!(
            time::Instant::now() < deadline,
            "timed out collecting push notifications"
        );
        let notif = sub.next_notification().await;
        let params = notif.params.expect("notification must have params");
        match notif.method.as_str() {
            NOTIF_EVENT_APPENDED => {
                let ev: EventAppendedNotification =
                    serde_json::from_value(params).expect("event.appended must deserialize");
                assert_eq!(&ev.workspace_id, ws1_id, "workspace filter violated");
                assert!(ev.seq > after_seq, "replayed event <= after_seq");
                assert!(seen_set.insert(ev.seq), "duplicate event seq {}", ev.seq);
                if let Some(&prev) = seen_seqs.last() {
                    assert!(ev.seq > prev, "non-monotonic seq: {} <= {}", ev.seq, prev);
                }
                seen_seqs.push(ev.seq);
                if ev.kind() == EventKind::TurnCompleted
                    && ev.turn_id.as_ref() == Some(second_turn_id)
                {
                    saw_second_complete = true;
                }
            }
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(params).expect("thread.status_changed must deserialize");
                assert_eq!(&st.workspace_id, ws1_id);
                if st.status == ThreadStatus::Ready {
                    saw_status_ready = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let _fc: FocusCountsChangedNotification =
                    serde_json::from_value(params).expect("focus.counts_changed must deserialize");
                saw_focus = true;
            }
            NOTIF_QUOTA_UPDATED => {
                let q: QuotaUpdatedNotification =
                    serde_json::from_value(params).expect("quota.updated must deserialize");
                assert_eq!(&q.provider_instance_id, prov_id);
                saw_quota = true;
            }
            other => panic!("unexpected notification method {other}"),
        }
    }
    seen_seqs
}

#[tokio::test]
async fn subscribe_events_replays_after_seq_filters_workspace_and_streams_zero_dup() {
    let temp = ShortTempDir::new("sub");
    let repo_dir = temp.make_dir("repo");
    let ws2_dir = temp.make_dir("ws2");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;

    let (project_id, ws1_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let ws2: WorkspaceRegisterLocalResult = ctrl
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id,
                path: ws2_dir.display().to_string(),
                name: Some("ws2".to_owned()),
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let t1 = create_thread(&mut ctrl, &ws1_id, &prov.id, Some("t1")).await;
    let t2 = create_thread(&mut ctrl, &ws2.workspace.id, &prov.id, Some("t2")).await;

    // Run turn 1 on t1 and turn 1 on t2 before subscribing.
    let first_send = send_message(&mut ctrl, &t1.id, "first on ws1").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws1_id, &t1.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let _ = send_message(&mut ctrl, &t2.id, "noise on ws2").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws2.workspace.id, &t2.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let sub_res: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: first_send.event_seq,
                workspace_id: Some(ws1_id.clone()),
            }),
        )
        .await;
    assert!(sub_res.subscribed);
    assert!(sub_res.latest_event_seq > first_send.event_seq);

    let second_send = send_message(&mut ctrl, &t1.id, "second live on ws1").await;
    let _: ProviderProbeHealthResult = ctrl
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(prov.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;

    let seen_seqs = collect_ws_notifications(
        &mut sub,
        &ws1_id,
        &prov.id,
        first_send.event_seq,
        &second_send.turn_id,
    )
    .await;

    // Confirm the subscribed connection still handles normal RPC requests cleanly (cancel-safe reader).
    let status_on_sub: SystemStatusResult = sub
        .call::<serde_json::Value, _>(METHOD_SYSTEM_STATUS, None)
        .await;
    assert_eq!(status_on_sub.active_turns, 0);

    let persisted: ThreadEventsResult = ctrl
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: t1.id,
                after_seq: Some(first_send.event_seq),
                limit: Some(100),
            }),
        )
        .await;
    let persisted_seqs: Vec<EventSeq> = persisted.events.iter().map(|e| e.seq).collect();
    assert_eq!(
        seen_seqs, persisted_seqs,
        "replayed+live seqs must match store exactly"
    );

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

async fn run_restart_boot1(
    config: &DaemonConfig,
    repo_dir: &Path,
) -> (
    harn_protocol::WorkspaceId,
    harn_protocol::ThreadId,
    harn_protocol::ThreadId,
    String,
) {
    let driver1 = Arc::new(ScriptedFakeDriver::new());
    let telemetry1 = driver1.telemetry();
    let server1 =
        DaemonServer::start_with_drivers(config, DriverRegistry::empty().with_driver(driver1))
            .await
            .expect("boot 1 server should start");
    let mut c1 = RpcClient::connect(server1.socket_path()).await;

    let (_project_id, ws_id, prov) =
        seed_project_ws_provider(&mut c1, repo_dir, HomeIsolation::Managed).await;
    let thread_a = create_thread(&mut c1, &ws_id, &prov.id, Some("Thread A")).await;
    let thread_b = create_thread(&mut c1, &ws_id, &prov.id, Some("Thread B")).await;

    let _ = send_message(&mut c1, &thread_a.id, "turn one").await;
    let ready_a = wait_for_thread_status(&mut c1, &ws_id, &thread_a.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let saved_session_id = ready_a
        .provider_session_id
        .expect("provider_session_id must be persisted after first turn");

    // Start an in-flight turn on thread B that stays open across daemon shutdown.
    let _ = send_message(&mut c1, &thread_b.id, "hold_open").await;
    let _ = wait_for_thread_status(&mut c1, &ws_id, &thread_b.id, |s| {
        matches!(s, ThreadStatus::Running { .. })
    })
    .await;

    drop(c1);
    server1
        .shutdown()
        .await
        .expect("boot 1 shutdown should succeed");
    assert_eq!(telemetry1.closed_sessions.load(Ordering::Acquire), 2);
    (ws_id, thread_a.id, thread_b.id, saved_session_id)
}

#[tokio::test]
async fn restart_preserves_history_reconciles_interrupted_and_resumes_provider_session() {
    let temp = ShortTempDir::new("restart");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());

    let (ws_id, resumed_thread_id, interrupted_thread_id, saved_session_id) =
        run_restart_boot1(&config, &repo_dir).await;

    // Boot 2: restart daemon on the same data_dir with a fresh FakeAgentDriver.
    let driver2 = Arc::new(ScriptedFakeDriver::new());
    let telemetry2 = driver2.telemetry();
    let server2 =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(driver2))
            .await
            .unwrap();
    let mut c2 = RpcClient::connect(server2.socket_path()).await;

    // 1. Thread A's history is preserved intact across restart.
    let history_a: ThreadEventsResult = c2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: resumed_thread_id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    assert!(
        history_a.events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::AssistantMessage(AssistantMessageEvent::Completed { text, .. })
                if text == "Echo: turn one"
        )),
        "history must preserve turn one output"
    );

    // 2. Thread B was reconciled on boot from Running -> Error so it isn't permanently wedged.
    let listed: ThreadListResult = c2
        .call(
            METHOD_THREAD_LIST,
            Some(ThreadListParams {
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    let b_after_boot = listed
        .threads
        .iter()
        .find(|t| t.id == interrupted_thread_id)
        .unwrap();
    assert!(
        matches!(
            &b_after_boot.status,
            ThreadStatus::Error { code, .. } if code == "daemon_restarted"
        ),
        "interrupted thread B must reconcile to Error on boot, got {:?}",
        b_after_boot.status
    );

    // 3. Sending turn 2 on Thread A passes `existing_session_id == Some(saved_session_id)` to resume!
    let _ = send_message(&mut c2, &resumed_thread_id, "turn two resumed").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &resumed_thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    {
        let specs = telemetry2.start_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].existing_session_id.as_deref(),
            Some(saved_session_id.as_str()),
            "resumed turn must carry persisted provider_session_id"
        );
    }

    // 4. Reconciled Thread B can accept a new message and recover cleanly.
    let _ = send_message(&mut c2, &interrupted_thread_id, "retry after restart").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &interrupted_thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    drop(c2);
    server2.shutdown().await.unwrap();
    assert_eq!(telemetry2.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
#[ignore = "requires local `codex` CLI binary; runs in isolated temporary HARN_HOME"]
async fn live_codex_isolated_daemon_probe_and_auth_preflight_smoke() {
    let temp = ShortTempDir::new("codex-smoke");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());

    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_dir.display().to_string(),
                name: Some("codex-smoke".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: project.project.id,
                path: repo_dir.display().to_string(),
                name: None,
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let prov: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Isolated Codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    // Probing real Codex in a fresh managed isolated home must succeed and report Unauthenticated.
    let probe: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(prov.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(probe.instances.len(), 1);
    match &probe.instances[0].health {
        ProviderHealthStatus::Healthy {
            cli_version,
            auth,
            models,
            allowed_permission_modes,
            ..
        } => {
            assert!(cli_version.as_deref().is_some_and(|v| !v.is_empty()));
            assert!(matches!(auth, AuthStatus::Unauthenticated { .. }));
            assert_ne!(models.as_slice(), []);
            assert!(allowed_permission_modes.iter().any(|m| m.id == "ask"));
        }
        other => panic!("expected Healthy probe from real codex, got {other:?}"),
    }

    // Sending a message on an unauthenticated isolated account must return -32020 driver_unavailable
    // and transition the thread to Error cleanly.
    let thr: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id.clone(),
                provider_instance_id: prov.instance.id,
                model_id: None,
                permission_mode: Some("ask".to_owned()),
                title: Some("Smoke".to_owned()),
            }),
        )
        .await;
    let err = client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thr.thread.id.clone(),
                text: "Hello Codex".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    assert_eq!(err.code, harn_protocol::RPC_CODE_DRIVER_UNAVAILABLE);

    let after = wait_for_thread_status(&mut client, &ws.workspace.id, &thr.thread.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert!(matches!(
        after.status,
        ThreadStatus::Error { code, .. } if code == "driver_unavailable"
    ));

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn forwards_per_turn_reasoning_effort_and_rejects_blank() {
    let temp = ShortTempDir::new("effort");
    let project_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(fake_driver))
            .await
            .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (_project_id, workspace_id, provider) =
        seed_project_ws_provider(&mut client, &project_dir, HomeIsolation::Managed).await;
    let thread = create_thread(&mut client, &workspace_id, &provider.id, Some("Effort")).await;

    let blank_err = client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread.id.clone(),
                text: "Hello".to_owned(),
                context: None,
                reasoning_effort: Some("   ".to_owned()),
            }),
        )
        .await;
    assert_eq!(blank_err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    let _res: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread.id.clone(),
                text: "[Context: File · src/main.rs]\n\nThink deeply".to_owned(),
                context: Some(harn_protocol::PromptContext {
                    body_text: "Think deeply".to_owned(),
                    attachments: vec![harn_protocol::PromptAttachment::File {
                        id: "a".into(),
                        label: "src/main.rs".into(),
                        payload: "src/main.rs".into(),
                        file_path: "src/main.rs".into(),
                    }],
                }),
                reasoning_effort: Some("xhigh".to_owned()),
            }),
        )
        .await;
    let _ = wait_for_thread_status(&mut client, &workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let history: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread.id.clone(),
                after_seq: None,
                limit: None,
            }),
        )
        .await;
    let EventPayload::UserMessage(user) = &history.events[0].payload else {
        panic!("expected UserMessage payload");
    };
    let user_ctx = user.context.as_ref().expect("user context should exist");
    assert!(
        matches!(&user_ctx.attachments[0], harn_protocol::PromptAttachment::File { file_path, .. } if file_path == "src/main.rs")
    );
    assert_eq!(user_ctx.body_text, "Think deeply");
    assert_eq!(
        telemetry.sent_prompts.lock().unwrap()[0],
        "[Context: File · src/main.rs]\n\nThink deeply"
    );

    assert_eq!(
        telemetry
            .sent_efforts
            .lock()
            .expect("sent_efforts mutex poisoned")
            .as_slice(),
        &[Some("xhigh".to_owned())]
    );

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn thread_queue_survives_disconnect_and_pauses_on_failure_and_stop() {
    use harn_protocol::{
        METHOD_THREAD_QUEUE, NOTIF_THREAD_QUEUE_CHANGED, QueueAction, QueuedMessage, ThreadQueue,
        ThreadQueueChangedNotification, ThreadQueueParams,
    };

    async fn next_queue(client: &mut RpcClient) -> ThreadQueue {
        loop {
            let notif = client.next_notification().await;
            if notif.method == NOTIF_THREAD_QUEUE_CHANGED {
                let changed: ThreadQueueChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                return changed.queue;
            }
        }
    }

    let temp = ShortTempDir::new("queue");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()),
        DriverRegistry::empty().with_driver(driver),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) =
        seed_project_ws_provider(&mut client, &temp.make_dir("repo"), HomeIsolation::Managed).await;
    let id = create_thread(&mut client, &ws, &provider.id, None).await.id;
    let turn = send_message(&mut client, &id, "wait_complete").await;
    let params = |revision, action| {
        Some(ThreadQueueParams {
            thread_id: id.clone(),
            revision,
            action,
        })
    };
    let enqueue = |text: &str| QueueAction::Enqueue {
        turn_id: turn.turn_id.clone(),
        message: QueuedMessage {
            text: text.into(),
            context: None,
            reasoning_effort: Some("high".into()),
        },
    };
    let mut queue = ThreadQueue::default();
    for action in [
        enqueue("rate_limit"),
        enqueue("draft"),
        enqueue("remove"),
        enqueue("wait_cancel"),
        enqueue("last"),
        QueueAction::Remove { index: 2 },
        QueueAction::Edit {
            context: None,
            index: 1,
            text: "edited".into(),
        },
        QueueAction::Move { index: 1, to: 0 },
        QueueAction::Pause,
        QueueAction::Resume,
    ] {
        queue = client
            .call(METHOD_THREAD_QUEUE, params(queue.revision, action))
            .await;
    }
    client
        .call_err(
            METHOD_THREAD_QUEUE,
            params(1, QueueAction::Remove { index: 0 }),
        )
        .await;
    drop(client);
    telemetry.finish.notify_one();
    let mut client = RpcClient::connect(server.socket_path()).await;
    wait_for_thread_status(&mut client, &ws, &id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    queue = client
        .call(METHOD_THREAD_QUEUE, params(0, QueueAction::Get))
        .await;
    let _: SystemSubscribeEventsResult = client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: turn.event_seq,
                workspace_id: Some(ws.clone()),
            }),
        )
        .await;
    assert_eq!(next_queue(&mut client).await, queue);
    assert!(queue.paused);
    assert_eq!(queue.items.len(), 2);
    assert_eq!(
        telemetry.sent_prompts.lock().unwrap().as_slice(),
        ["wait_complete", "edited", "rate_limit"]
    );
    assert_eq!(
        telemetry.sent_efforts.lock().unwrap()[1].as_deref(),
        Some("high")
    );
    let resumed: ThreadQueue = client
        .call(
            METHOD_THREAD_QUEUE,
            params(queue.revision, QueueAction::Resume),
        )
        .await;
    assert_eq!(next_queue(&mut client).await, resumed);
    let _: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: id.clone(),
            }),
        )
        .await;
    wait_for_thread_status(&mut client, &ws, &id, |s| *s == ThreadStatus::Idle).await;
    queue = client
        .call(METHOD_THREAD_QUEUE, params(0, QueueAction::Get))
        .await;
    assert!(queue.paused);
    assert_eq!(queue.items[0].text, "last");
    let _: ThreadQueue = client
        .call(
            METHOD_THREAD_QUEUE,
            params(queue.revision, QueueAction::Resume),
        )
        .await;
    wait_for_thread_status(&mut client, &ws, &id, |s| *s == ThreadStatus::Ready).await;
    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: id.clone(),
                after_seq: None,
                limit: None,
            }),
        )
        .await;
    let prompts: Vec<_> = events
        .events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::UserMessage(msg) => Some(msg.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        prompts,
        [
            "wait_complete",
            "edited",
            "rate_limit",
            "wait_cancel",
            "last"
        ]
    );
    assert_eq!(*telemetry.sent_prompts.lock().unwrap(), prompts);
    drop(client);
    server.shutdown().await.unwrap();
}

struct BarrierProbeDriver {
    kind: DriverKind,
    probe_calls: Arc<AtomicUsize>,
    probe_version: Arc<Mutex<String>>,
    probe_quota_percent: Arc<Mutex<u32>>,
    probe_entered: Arc<Notify>,
    probe_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    concurrency_barrier: Arc<Mutex<Option<Arc<tokio::sync::Barrier>>>>,
}

impl BarrierProbeDriver {
    fn new(kind: DriverKind, initial_version: &str) -> Self {
        Self {
            kind,
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_version: Arc::new(Mutex::new(initial_version.to_owned())),
            probe_quota_percent: Arc::new(Mutex::new(15)),
            probe_entered: Arc::new(Notify::new()),
            probe_gate: Arc::new(Mutex::new(None)),
            concurrency_barrier: Arc::new(Mutex::new(None)),
        }
    }
}

impl AgentDriver for BarrierProbeDriver {
    fn kind(&self) -> DriverKind {
        self.kind
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        if self.kind == DriverKind::Agy {
            AcpDriver::new(AcpAgent::Agy).instance_profile()
        } else {
            harn_agent::codex::CodexDriver::new().instance_profile()
        }
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let kind = self.kind;
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_version = Arc::clone(&self.probe_version);
        let probe_quota_percent = Arc::clone(&self.probe_quota_percent);
        let probe_entered = Arc::clone(&self.probe_entered);
        let gate = self
            .probe_gate
            .lock()
            .expect("probe_gate mutex poisoned")
            .clone();
        let barrier = self
            .concurrency_barrier
            .lock()
            .expect("concurrency_barrier mutex poisoned")
            .clone();
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            probe_entered.notify_waiters();
            if let Some(b) = barrier {
                b.wait().await;
            }
            if let Some(g) = gate {
                g.notified().await;
            }
            let version = probe_version
                .lock()
                .expect("probe_version mutex poisoned")
                .clone();
            let used_percent = *probe_quota_percent
                .lock()
                .expect("probe_quota_percent mutex poisoned");
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind,
                agent_name: Some(format!("{kind:?}")),
                cli_version: Some(version),
                auth: AuthStatus::Authenticated {
                    auth_mode: "token".to_owned(),
                    plan_type: None,
                },
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: (kind == DriverKind::Codex).then(|| "own".to_owned()),
                quota: Some(QuotaSnapshot {
                    model_groups: Vec::new(),
                    plan_type: Some("pro".to_owned()),
                    ordinary_usage_allowed: Some(true),
                    buckets: vec![QuotaBucket {
                        limit_id: "primary".to_owned(),
                        limit_name: Some("Primary".to_owned()),
                        primary: Some(QuotaWindow {
                            used_percent,
                            window_duration_mins: Some(300),
                            resets_at_ms: None,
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

    fn refresh_quota(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        let used_percent = *self
            .probe_quota_percent
            .lock()
            .expect("probe_quota_percent mutex poisoned");
        let barrier = self
            .concurrency_barrier
            .lock()
            .expect("concurrency_barrier mutex poisoned")
            .clone();
        Box::pin(async move {
            if let Some(barrier) = barrier {
                barrier.wait().await;
            }
            Ok(Some(QuotaSnapshot {
                model_groups: Vec::new(),
                plan_type: Some("pro".to_owned()),
                ordinary_usage_allowed: Some(true),
                buckets: vec![QuotaBucket {
                    limit_id: "primary".to_owned(),
                    limit_name: Some("Primary".to_owned()),
                    primary: Some(QuotaWindow {
                        used_percent,
                        window_duration_mins: Some(300),
                        resets_at_ms: None,
                    }),
                    secondary: None,
                    credits: None,
                    spend_control_reached: Some(false),
                    plan_type: Some("pro".to_owned()),
                    rate_limit_reached_type: None,
                }],
            }))
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let kind = self.kind;
        Box::pin(async move {
            Err(DriverError::CliNotInstalled {
                driver: kind,
                detail: "not used in probe test".to_owned(),
                install_hint: None,
            })
        })
    }
}

#[tokio::test]
async fn provider_probe_health_caches_deduplicates_singleflight_and_probes_instances_concurrently()
{
    let temp = ShortTempDir::new("hcache");
    let codex_driver = Arc::new(BarrierProbeDriver::new(DriverKind::Codex, "codex-1.0"));
    let acp_driver = Arc::new(BarrierProbeDriver::new(DriverKind::Agy, "acp-1.0"));

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&codex_driver) as Arc<dyn AgentDriver>);
    registry.register(Arc::clone(&acp_driver) as Arc<dyn AgentDriver>);

    let server =
        DaemonServer::start_with_drivers(&DaemonConfig::from_data_dir(temp.data_dir()), registry)
            .await
            .unwrap();

    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let codex_inst: ProviderAddInstanceResult = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex A".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let acp_inst: ProviderAddInstanceResult = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                label: "ACP B".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // 1. Multi-instance concurrent probing: a 2-party barrier deadlocks unless Codex and ACP
    //    are probed concurrently.
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    *codex_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));
    *acp_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));

    let all_health: ProviderProbeHealthResult = time::timeout(
        Duration::from_secs(2),
        c1.call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: None,
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        ),
    )
    .await
    .expect("multi-instance health probes must execute concurrently without serial deadlock");
    assert_eq!(all_health.instances.len(), 2);
    assert_eq!(all_health.instances[0].instance_id, codex_inst.instance.id);
    assert_eq!(all_health.instances[1].instance_id, acp_inst.instance.id);
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(acp_driver.probe_calls.load(Ordering::SeqCst), 1);

    let refreshed: ProviderRefreshQuotaResult = time::timeout(
        Duration::from_secs(2),
        c1.call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams { instance_id: None }),
        ),
    )
    .await
    .expect("both quota refreshes must reach the two-party barrier concurrently");
    assert_eq!(refreshed.quotas.len(), 2);
    assert_eq!(refreshed.quotas[0].instance_id, codex_inst.instance.id);
    assert_eq!(refreshed.quotas[1].instance_id, acp_inst.instance.id);

    *codex_driver.concurrency_barrier.lock().unwrap() = None;
    *acp_driver.concurrency_barrier.lock().unwrap() = None;

    // 2. Cache hit: a second `CachedOrProbe` call does NOT invoke either driver again.
    *codex_driver.probe_version.lock().unwrap() = "codex-2.0".to_owned();
    let cached: ProviderProbeHealthResult = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    match &cached.instances[0].health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-1.0"));
        }
        other => panic!("expected cached Healthy status, got {other:?}"),
    }

    // 3. `provider.refresh_quota` updates canonical persisted quota in `provider.list_instances`
    //    without re-probing health (health response omits duplicated quota).
    *codex_driver.probe_quota_percent.lock().unwrap() = 77;
    let refreshed_quota: ProviderRefreshQuotaResult = c1
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(codex_inst.instance.id.clone()),
            }),
        )
        .await;
    assert_eq!(
        refreshed_quota.quotas[0]
            .quota_snapshot
            .as_ref()
            .and_then(|q| q.buckets.first())
            .and_then(|b| b.primary.as_ref())
            .map(|w| w.used_percent),
        Some(77)
    );
    let listed: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    let codex_listed = listed
        .instances
        .iter()
        .find(|inst| inst.id == codex_inst.instance.id)
        .expect("codex instance must be listed");
    assert_eq!(
        codex_listed
            .quota_snapshot
            .as_ref()
            .and_then(|q| q.buckets.first())
            .and_then(|b| b.primary.as_ref())
            .map(|w| w.used_percent),
        Some(77)
    );
    let after_quota: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        after_quota.instances[0].health,
        ProviderHealthStatus::Healthy { .. }
    ));

    // 4. `ForceRefresh` bypasses cache and updates the cached snapshot to `codex-2.0`.
    let forced: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 2);
    match &forced.instances[0].health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-2.0"));
        }
        other => panic!("expected forced Healthy status, got {other:?}"),
    }

    // 5. Singleflight coalescing: `ForceRefresh` on c1 + concurrent `CachedOrProbe` (for an uncached
    //    model_id on ACP) from c1 and c2 triggers only 1 underlying driver probe.
    let gate = Arc::new(Notify::new());
    *acp_driver.probe_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let acp_id = acp_inst.instance.id.clone();

    let fut1 = c1.call::<_, ProviderProbeHealthResult>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: Some(acp_id.clone()),
            model_id: Some("claude-opus".to_owned()),
            freshness: ProbeFreshness::CachedOrProbe,
        }),
    );
    let fut2 = c2.call::<_, ProviderProbeHealthResult>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: Some(acp_id),
            model_id: Some("claude-opus".to_owned()),
            freshness: ProbeFreshness::CachedOrProbe,
        }),
    );

    let entered = Arc::clone(&acp_driver.probe_entered);
    let release_task = tokio::spawn(async move {
        entered.notified().await;
        // Let both clients attach to the in-flight probe before releasing.
        time::sleep(Duration::from_millis(40)).await;
        gate.notify_waiters();
    });

    let (r1, r2) = tokio::join!(fut1, fut2);
    release_task.await.unwrap();
    assert_eq!(r1.instances[0].health, r2.instances[0].health);
    assert_eq!(
        acp_driver.probe_calls.load(Ordering::SeqCst),
        2,
        "concurrent singleflight callers must coalesce onto a single driver probe"
    );

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
}

/// Configurable ACP probe driver used to test `thread.create` default permission mode resolution
/// and singleflight reuse across normal, unsafe-only, and unauthenticated agents.
struct ConfigurableAcpProbeDriver {
    probe_calls: Arc<AtomicUsize>,
    probe_entered: Arc<Notify>,
    probe_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    health: Arc<Mutex<DriverHealth>>,
}

impl ConfigurableAcpProbeDriver {
    fn new(health: DriverHealth) -> Self {
        Self {
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_entered: Arc::new(Notify::new()),
            probe_gate: Arc::new(Mutex::new(None)),
            health: Arc::new(Mutex::new(health)),
        }
    }
}

impl AgentDriver for ConfigurableAcpProbeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Cursor
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        AcpDriver::new(AcpAgent::Cursor).instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_entered = Arc::clone(&self.probe_entered);
        let gate = self
            .probe_gate
            .lock()
            .expect("probe_gate mutex poisoned")
            .clone();
        let health = Arc::clone(&self.health);
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            probe_entered.notify_waiters();
            if let Some(g) = gate {
                g.notified().await;
            }
            Ok(health.lock().expect("health mutex poisoned").clone())
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async {
            Err(DriverError::CliNotInstalled {
                driver: DriverKind::Cursor,
                detail: "unused in thread_create probe test".to_owned(),
                install_hint: None,
            })
        })
    }
}

#[tokio::test]
async fn stale_slow_probe_cannot_rollback_newer_force_refresh_or_refresh_quota() {
    let temp = ShortTempDir::new("qrace");
    let driver = Arc::new(BarrierProbeDriver::new(DriverKind::Codex, "codex-old"));

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);

    let server =
        DaemonServer::start_with_drivers(&DaemonConfig::from_data_dir(temp.data_dir()), registry)
            .await
            .unwrap();

    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: None,
            }),
        )
        .await;
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_SNAPSHOT
    );
    let initial_focus = time::timeout(Duration::from_secs(2), sub.next_notification())
        .await
        .expect("expected initial focus.counts_changed on subscribe");
    assert_eq!(initial_focus.method, NOTIF_FOCUS_COUNTS_CHANGED);

    let inst = c1
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex Race".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;

    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_CHANGED
    );

    // 1. Start slow `CachedOrProbe` (captures 15% quota when it finishes).
    let slow_gate = Arc::new(Notify::new());
    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&slow_gate));

    let entered = Arc::clone(&driver.probe_entered);
    let slow_fut = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let inst_id = inst.id.clone();
        async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call::<_, ProviderProbeHealthResult>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: Some(inst_id),
                        model_id: None,
                        freshness: ProbeFreshness::CachedOrProbe,
                    }),
                )
                .await
        }
    });
    entered.notified().await;

    // 2. While the slow probe is still running, run a fast `ForceRefresh` returning 77% quota.
    *driver.probe_gate.lock().unwrap() = None;
    *driver.probe_version.lock().unwrap() = "codex-new".to_owned();
    *driver.probe_quota_percent.lock().unwrap() = 77;
    let forced: ProviderProbeHealthResult = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(inst.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert!(matches!(
        &forced.instances[0].health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("codex-new")
    ));

    // Drain the 77% `quota.updated` notification from the forced refresh.
    let notif = time::timeout(Duration::from_secs(2), sub.next_notification())
        .await
        .expect("expected quota.updated from forced refresh");
    assert_eq!(notif.method, NOTIF_QUOTA_UPDATED);
    let q_notif: QuotaUpdatedNotification = serde_json::from_value(notif.params.unwrap()).unwrap();
    assert_eq!(
        q_notif.quota_snapshot.unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        77
    );

    // 3. Now release the slow probe (force it to read 15% when returning) and verify it does NOT
    //    roll back the persisted 77% quota, emit a stale 15% broadcast, or overwrite cached health.
    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_version.lock().unwrap() = "codex-stale".to_owned();
    slow_gate.notify_waiters();
    let _ = slow_fut.await.unwrap();

    // No stale 15% notification may arrive.
    let extra = time::timeout(Duration::from_millis(80), sub.next_notification()).await;
    assert!(
        extra.is_err(),
        "stale slow probe must not broadcast quota.updated"
    );

    let listed: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    assert_eq!(
        listed.instances[0].quota_snapshot.as_ref().unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        77,
        "persisted quota must remain at 77% after superseded slow probe finishes"
    );

    let cached: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(inst.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert!(matches!(
        &cached.instances[0].health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("codex-new")
    ));

    // 4. Slow health probe (started BEFORE `provider.refresh_quota`) must not roll back an 88%
    //    `provider.refresh_quota` snapshot even when no newer health probe supersedes it.
    let slow_gate2 = Arc::new(Notify::new());
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&slow_gate2));
    let entered2 = Arc::clone(&driver.probe_entered);
    let slow_fut2 = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let inst_id = inst.id.clone();
        async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call::<_, ProviderProbeHealthResult>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: Some(inst_id),
                        model_id: None,
                        freshness: ProbeFreshness::ForceRefresh,
                    }),
                )
                .await
        }
    });
    entered2.notified().await;

    *driver.probe_quota_percent.lock().unwrap() = 88;
    let refreshed: ProviderRefreshQuotaResult = c2
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(inst.id.clone()),
            }),
        )
        .await;
    assert_eq!(
        refreshed.quotas[0].quota_snapshot.as_ref().unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        88
    );

    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_version.lock().unwrap() = "codex-v3".to_owned();
    slow_gate2.notify_waiters();
    let _ = slow_fut2.await.unwrap();

    let listed_after: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    assert_eq!(
        listed_after.instances[0]
            .quota_snapshot
            .as_ref()
            .unwrap()
            .buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        88,
        "quota ticket ordering must block older health probe from rolling back newer refresh_quota"
    );

    drop(c1);
    drop(c2);
    drop(sub);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn thread_create_resolves_omitted_acp_permission_mode_via_singleflight_and_guards_unsafe_defaults()
 {
    let temp = ShortTempDir::new("acp2b");
    let repo = temp.make_dir("repo");
    let driver = Arc::new(ConfigurableAcpProbeDriver::new(DriverHealth {
        kind: DriverKind::Cursor,
        agent_name: Some("Cursor".to_owned()),
        cli_version: Some("1.0".to_owned()),
        supports_system_prompt_append: None,
        quota_support: harn_protocol::ProviderQuotaSupport::None,
        tier: None,
        auth: AuthStatus::Unknown,
        models: Vec::new(),
        allowed_permission_modes: vec![
            PermissionModeOption {
                id: "agent".to_owned(),
                label: "Agent".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "plan".to_owned(),
                label: "Plan".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "ask".to_owned(),
                label: "Ask".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
        ],
        default_permission_mode: Some("agent".to_owned()),
        quota: None,
    }));

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);

    let server =
        DaemonServer::start_with_drivers(&DaemonConfig::from_data_dir(temp.data_dir()), registry)
            .await
            .unwrap();

    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("ACP2B".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: project.project.id,
                path: repo.display().to_string(),
                name: None,
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "Cursor ACP".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;

    // 1. Early `thread.create` omitting `permission_mode` joins the in-flight singleflight boot
    //    probe (1 driver call total) and persists the driver's recommended `"agent"` mode.
    let gate = Arc::new(Notify::new());
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let entered = Arc::clone(&driver.probe_entered);

    let boot_probe = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let pid = provider.id.clone();
        async move {
            let mut c = RpcClient::connect(&sock).await;
            c.call::<_, ProviderProbeHealthResult>(
                METHOD_PROVIDER_PROBE_HEALTH,
                Some(ProviderProbeHealthParams {
                    instance_id: Some(pid),
                    model_id: None,
                    freshness: ProbeFreshness::CachedOrProbe,
                }),
            )
            .await
        }
    });
    entered.notified().await;

    let early_create = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let wid = ws.workspace.id.clone();
        let pid = provider.id.clone();
        async move {
            let mut c = RpcClient::connect(&sock).await;
            c.call::<_, ThreadCreateResult>(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    workspace_id: wid,
                    provider_instance_id: pid,
                    model_id: None,
                    permission_mode: None,
                    title: Some("Early Cursor Thread".to_owned()),
                }),
            )
            .await
        }
    });

    time::sleep(Duration::from_millis(40)).await;
    gate.notify_waiters();
    let _ = boot_probe.await.unwrap();
    let created = early_create.await.unwrap();
    assert_eq!(created.thread.permission_mode.as_deref(), Some("agent"));
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        1,
        "thread.create must coalesce onto the in-flight boot probe"
    );

    // 2. Provider with multiple modes and no safe default (`default_permission_mode: None`)
    //    rejects omitted `permission_mode`, while explicit `permission_mode` skips probing.
    *driver.probe_gate.lock().unwrap() = None;
    {
        let mut h = driver.health.lock().unwrap();
        h.allowed_permission_modes = vec![
            PermissionModeOption {
                id: "auto".to_owned(),
                label: "Auto".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "yolo".to_owned(),
                label: "YOLO".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
        ];
        h.default_permission_mode = None;
    }
    let unsafe_provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "AutoOnly ACP".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;

    let err = client
        .call_err(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id.clone(),
                model_id: None,
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert_eq!(err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    // Explicit mode succeeds immediately without re-probing.
    let calls_before_explicit = driver.probe_calls.load(Ordering::SeqCst);
    let explicit: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id.clone(),
                model_id: None,
                permission_mode: Some("yolo".to_owned()),
                title: None,
            }),
        )
        .await;
    assert_eq!(explicit.thread.permission_mode.as_deref(), Some("yolo"));
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        calls_before_explicit
    );

    driver
        .health
        .lock()
        .unwrap()
        .allowed_permission_modes
        .clear();
    let _: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(unsafe_provider.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    let defaults: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id,
                model_id: Some("  ".to_owned()),
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert_eq!(defaults.thread.model_id, None);
    assert_eq!(defaults.thread.permission_mode, None);

    // An unauthenticated agent may advertise no modes until login.
    {
        let mut h = driver.health.lock().unwrap();
        h.auth = AuthStatus::Unauthenticated {
            login_hint: Some("Run login first".to_owned()),
        };
        h.allowed_permission_modes = Vec::new();
        h.default_permission_mode = None;
    }
    let unauth_provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "Unauth ACP".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;
    let unauth_err = client
        .call_err(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id,
                provider_instance_id: unauth_provider.id,
                model_id: None,
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert!(
        unauth_err.message.contains("authentication"),
        "expected unauthenticated error, got: {unauth_err:?}"
    );

    drop(client);
    server.shutdown().await.unwrap();
}

/// Session scriptable to block on the Nth `send_turn`, return `SessionClosed` on the Nth send,
/// or emit a terminal `TurnFailed` event for shutdown/rate-limit/auth regression tests.
struct ScriptedShutdownDriver {
    start_calls: Arc<AtomicUsize>,
    send_calls: Arc<AtomicUsize>,
    second_start_entered: Arc<Notify>,
    second_start_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_entered: Arc<Notify>,
    second_send_block: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_returns_closed: Arc<Mutex<bool>>,
    first_turn_release: Arc<Mutex<Option<Arc<Notify>>>>,
    first_turn_failure: Arc<Mutex<Option<TurnFailure>>>,
    probe_calls: Arc<AtomicUsize>,
    probe_version: Arc<Mutex<String>>,
    refresh_entered: Arc<Notify>,
    refresh_gate: Arc<Mutex<Option<Arc<Notify>>>>,
}

impl ScriptedShutdownDriver {
    fn new() -> Self {
        Self {
            start_calls: Arc::new(AtomicUsize::new(0)),
            send_calls: Arc::new(AtomicUsize::new(0)),
            second_start_entered: Arc::new(Notify::new()),
            second_start_gate: Arc::new(Mutex::new(None)),
            second_send_entered: Arc::new(Notify::new()),
            second_send_block: Arc::new(Mutex::new(None)),
            second_send_returns_closed: Arc::new(Mutex::new(false)),
            first_turn_release: Arc::new(Mutex::new(None)),
            first_turn_failure: Arc::new(Mutex::new(None)),
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_version: Arc::new(Mutex::new("v1".to_owned())),
            refresh_entered: Arc::new(Notify::new()),
            refresh_gate: Arc::new(Mutex::new(None)),
        }
    }
}

struct ScriptedShutdownSession {
    sid: String,
    send_calls: Arc<AtomicUsize>,
    second_send_entered: Arc<Notify>,
    second_send_block: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_returns_closed: Arc<Mutex<bool>>,
    first_turn_release: Arc<Mutex<Option<Arc<Notify>>>>,
    first_turn_failure: Arc<Mutex<Option<TurnFailure>>>,
}

impl AgentSession for ScriptedShutdownSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.sid)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let n = self.send_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let second_send_entered = Arc::clone(&self.second_send_entered);
        let second_send_block = Arc::clone(&self.second_send_block);
        let second_send_returns_closed = Arc::clone(&self.second_send_returns_closed);
        let first_turn_release = Arc::clone(&self.first_turn_release);
        let first_turn_failure = Arc::clone(&self.first_turn_failure);
        Box::pin(async move {
            if n == 2 {
                if *second_send_returns_closed
                    .lock()
                    .expect("second_send_returns_closed mutex poisoned")
                {
                    return Err(DriverError::SessionClosed);
                }
                let gate = second_send_block
                    .lock()
                    .expect("second_send_block mutex poisoned")
                    .clone();
                if let Some(g) = gate {
                    second_send_entered.notify_one();
                    g.notified().await;
                }
            }
            let (tx, rx) = mpsc::unbounded_channel();
            let release_gate = if n == 1 {
                first_turn_release
                    .lock()
                    .expect("first_turn_release mutex poisoned")
                    .take()
            } else {
                None
            };
            let failure = if n == 1 {
                first_turn_failure
                    .lock()
                    .expect("first_turn_failure mutex poisoned")
                    .take()
            } else {
                None
            };
            let terminal = match failure {
                Some(failure) => DriverEvent::TurnFailed {
                    turn_id: request.turn_id,
                    failure,
                    duration_ms: Some(1),
                },
                None => DriverEvent::TurnCompleted {
                    turn_id: request.turn_id,
                    duration_ms: Some(1),
                },
            };
            if let Some(gate) = release_gate {
                tokio::spawn(async move {
                    gate.notified().await;
                    let _ = tx.send(Ok(terminal));
                });
            } else {
                let _ = tx.send(Ok(terminal));
            }
            let stream: EventStream = Box::pin(MpscEventStream { rx });
            Ok(stream)
        })
    }

    fn resolve_approval(
        &self,
        _approval_id: &ApprovalId,
        _decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn answer_question(
        &self,
        _approval_id: &ApprovalId,
        _answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn cancel_turn(&self, _turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }
}

impl AgentDriver for ScriptedShutdownDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        harn_agent::codex::CodexDriver::new().instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_version = Arc::clone(&self.probe_version);
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            let ver = probe_version
                .lock()
                .expect("probe_version mutex poisoned")
                .clone();
            Ok(DriverHealth {
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some(ver),
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: None,
                },
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: Some("own".to_owned()),
                quota: None,
            })
        })
    }

    fn refresh_quota(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        let entered = Arc::clone(&self.refresh_entered);
        let gate = self
            .refresh_gate
            .lock()
            .expect("refresh_gate mutex poisoned")
            .clone();
        Box::pin(async move {
            entered.notify_waiters();
            if let Some(g) = gate {
                g.notified().await;
            }
            Ok(Some(QuotaSnapshot {
                model_groups: Vec::new(),
                plan_type: Some("pro".to_owned()),
                ordinary_usage_allowed: Some(true),
                buckets: vec![QuotaBucket {
                    limit_id: "codex".to_owned(),
                    limit_name: Some("Codex".to_owned()),
                    primary: Some(QuotaWindow {
                        used_percent: 10,
                        window_duration_mins: Some(300),
                        resets_at_ms: None,
                    }),
                    secondary: None,
                    credits: None,
                    spend_control_reached: Some(false),
                    plan_type: Some("pro".to_owned()),
                    rate_limit_reached_type: None,
                }],
            }))
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let n = self.start_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let second_start_entered = Arc::clone(&self.second_start_entered);
        let second_start_gate = Arc::clone(&self.second_start_gate);
        let send_calls = Arc::clone(&self.send_calls);
        let second_send_entered = Arc::clone(&self.second_send_entered);
        let second_send_block = Arc::clone(&self.second_send_block);
        let second_send_returns_closed = Arc::clone(&self.second_send_returns_closed);
        let first_turn_release = Arc::clone(&self.first_turn_release);
        let first_turn_failure = Arc::clone(&self.first_turn_failure);
        Box::pin(async move {
            if n == 2 {
                let gate = second_start_gate
                    .lock()
                    .expect("second_start_gate mutex poisoned")
                    .clone();
                if let Some(g) = gate {
                    second_start_entered.notify_waiters();
                    g.notified().await;
                }
            }
            Ok(Box::new(ScriptedShutdownSession {
                sid: format!("scripted-sid-{n}"),
                send_calls,
                second_send_entered,
                second_send_block,
                second_send_returns_closed,
                first_turn_release,
                first_turn_failure,
            }) as Box<dyn AgentSession>)
        })
    }
}

#[tokio::test]
async fn shutdown_unblocks_stalled_queued_send_and_aborts_stale_session_retry() {
    // Part 1: Auto-queued successor blocked inside `session.send_turn` must release the session
    // slot immediately on shutdown instead of deadlocking `DaemonRuntime::shutdown()`.
    {
        let temp = ShortTempDir::new("qshut");
        let repo = temp.make_dir("repo");
        let driver = Arc::new(ScriptedShutdownDriver::new());
        let release_turn1 = Arc::new(Notify::new());
        let stall_gate = Arc::new(Notify::new());
        *driver.first_turn_release.lock().unwrap() = Some(Arc::clone(&release_turn1));
        *driver.second_send_block.lock().unwrap() = Some(Arc::clone(&stall_gate));

        let mut registry = DriverRegistry::empty();
        registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
        let server = DaemonServer::start_with_drivers(
            &DaemonConfig::from_data_dir(temp.data_dir()),
            registry,
        )
        .await
        .unwrap();

        let mut client = RpcClient::connect(server.socket_path()).await;
        let project: ProjectAddResult = client
            .call(
                METHOD_PROJECT_ADD,
                Some(ProjectAddParams {
                    root_path: repo.display().to_string(),
                    name: Some("QShut".to_owned()),
                    default_base_ref: None,
                }),
            )
            .await;
        let ws: WorkspaceRegisterLocalResult = client
            .call(
                METHOD_WORKSPACE_REGISTER_LOCAL,
                Some(WorkspaceRegisterLocalParams {
                    project_id: project.project.id,
                    path: repo.display().to_string(),
                    name: None,
                    branch_or_change: None,
                    base_ref: None,
                }),
            )
            .await;
        let provider: ProviderAddInstanceResult = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind: DriverKind::Codex,
                    label: "Codex".to_owned(),
                    isolation: HomeIsolation::HostDefault,
                }),
            )
            .await;
        let thread: ThreadCreateResult = client
            .call(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    workspace_id: ws.workspace.id,
                    provider_instance_id: provider.instance.id,
                    model_id: None,
                    permission_mode: Some("own".to_owned()),
                    title: None,
                }),
            )
            .await;

        // Start turn 1 (held open by `release_turn1`), enqueue turn 2 while turn 1 is running,
        // then release turn 1 so the stream consumer's automatic queue dispatch enters the stalled
        // `session.send_turn` outside `run_owned`.
        let turn1: ThreadSendMessageResult = client
            .call(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    thread_id: thread.thread.id.clone(),
                    text: "turn 1".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;

        let _: harn_protocol::ThreadQueue = client
            .call(
                harn_protocol::METHOD_THREAD_QUEUE,
                Some(harn_protocol::ThreadQueueParams {
                    thread_id: thread.thread.id.clone(),
                    revision: 0,
                    action: harn_protocol::QueueAction::Enqueue {
                        turn_id: turn1.turn_id,
                        message: harn_protocol::QueuedMessage {
                            text: "turn 2 auto-queued stalled".to_owned(),
                            context: None,
                            reasoning_effort: None,
                        },
                    },
                }),
            )
            .await;

        let second_entered = Arc::clone(&driver.second_send_entered);
        release_turn1.notify_one();
        time::timeout(Duration::from_secs(2), second_entered.notified())
            .await
            .expect("auto-queued turn 2 should enter stalled session.send_turn");
        drop(client);

        time::timeout(Duration::from_secs(2), server.shutdown())
            .await
            .expect("shutdown must not hang while auto-queued send_turn holds slot write guard")
            .expect("shutdown should complete cleanly");
    }

    // Part 2: Stale-session replacement (`driver.start_session` retry) must abort on shutdown
    // instead of blocking teardown or submitting a prompt after shutdown begins.
    {
        let temp = ShortTempDir::new("rshut");
        let repo = temp.make_dir("repo");
        let driver = Arc::new(ScriptedShutdownDriver::new());
        let retry_gate = Arc::new(Notify::new());
        *driver.second_send_returns_closed.lock().unwrap() = true;
        *driver.second_start_gate.lock().unwrap() = Some(Arc::clone(&retry_gate));

        let mut registry = DriverRegistry::empty();
        registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
        let server = DaemonServer::start_with_drivers(
            &DaemonConfig::from_data_dir(temp.data_dir()),
            registry,
        )
        .await
        .unwrap();

        let mut client = RpcClient::connect(server.socket_path()).await;
        let project: ProjectAddResult = client
            .call(
                METHOD_PROJECT_ADD,
                Some(ProjectAddParams {
                    root_path: repo.display().to_string(),
                    name: Some("RShut".to_owned()),
                    default_base_ref: None,
                }),
            )
            .await;
        let ws: WorkspaceRegisterLocalResult = client
            .call(
                METHOD_WORKSPACE_REGISTER_LOCAL,
                Some(WorkspaceRegisterLocalParams {
                    project_id: project.project.id,
                    path: repo.display().to_string(),
                    name: None,
                    branch_or_change: None,
                    base_ref: None,
                }),
            )
            .await;
        let provider: ProviderAddInstanceResult = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind: DriverKind::Codex,
                    label: "Codex".to_owned(),
                    isolation: HomeIsolation::HostDefault,
                }),
            )
            .await;
        let thread: ThreadCreateResult = client
            .call(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    workspace_id: ws.workspace.id,
                    provider_instance_id: provider.instance.id,
                    model_id: None,
                    permission_mode: Some("own".to_owned()),
                    title: None,
                }),
            )
            .await;

        let _: ThreadSendMessageResult = client
            .call(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    thread_id: thread.thread.id.clone(),
                    text: "turn 1".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        let deadline = time::Instant::now() + Duration::from_secs(2);
        loop {
            let list: ThreadListResult = client
                .call(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
                .await;
            if list.threads[0].status == ThreadStatus::Ready {
                break;
            }
            assert!(time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(10)).await;
        }

        let retry_entered = Arc::clone(&driver.second_start_entered);
        let sock = server.socket_path().to_path_buf();
        let tid = thread.thread.id.clone();
        let _sender = tokio::spawn(async move {
            let mut c = RpcClient::connect(&sock).await;
            let _ = c
                .call_raw(
                    METHOD_THREAD_SEND_MESSAGE,
                    Some(ThreadSendMessageParams {
                        thread_id: tid,
                        text: "turn 2 triggers stale retry".to_owned(),
                        context: None,
                        reasoning_effort: None,
                    }),
                )
                .await;
        });
        retry_entered.notified().await;
        drop(client);

        time::timeout(Duration::from_secs(2), server.shutdown())
            .await
            .expect("shutdown must abort paused stale-session replacement promptly")
            .expect("shutdown should succeed cleanly");
        assert_eq!(
            driver.send_calls.load(Ordering::SeqCst),
            2,
            "shutdown must prevent submitting a third prompt onto a replacement session"
        );
    }
}

#[tokio::test]
async fn older_quota_request_cannot_clear_rate_limit_mark_and_unauthorized_invalidates_health() {
    let temp = ShortTempDir::new("rlmark");
    let repo = temp.make_dir("repo");
    let driver = Arc::new(ScriptedShutdownDriver::new());

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
    let server =
        DaemonServer::start_with_drivers(&DaemonConfig::from_data_dir(temp.data_dir()), registry)
            .await
            .unwrap();

    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("RLMark".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: project.project.id,
                path: repo.display().to_string(),
                name: None,
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;
    let thread = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: None,
                permission_mode: Some("own".to_owned()),
                title: None,
            }),
        )
        .await
        .thread;

    // 1. Start slow `provider.refresh_quota` (ticket 1), pause before driver returns.
    let refresh_gate = Arc::new(Notify::new());
    *driver.refresh_gate.lock().unwrap() = Some(Arc::clone(&refresh_gate));
    let refresh_entered = Arc::clone(&driver.refresh_entered);
    let sock = server.socket_path().to_path_buf();
    let pid = provider.id.clone();
    let slow_refresh = tokio::spawn(async move {
        let mut c = RpcClient::connect(&sock).await;
        c.call::<_, ProviderRefreshQuotaResult>(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(pid),
            }),
        )
        .await
    });
    refresh_entered.notified().await;

    // 2. While refresh is in flight, a turn fails with `RateLimited` -> advances ticket and marks
    //    the account rate-limited in QuotaTracker.
    let future_reset_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
        + 600_000;
    *driver.first_turn_failure.lock().unwrap() = Some(TurnFailure {
        kind: TurnFailureKind::RateLimited {
            reset_at_ms: Some(future_reset_ms),
        },
        message: "usage limit exceeded".to_owned(),
        additional_details: None,
    });
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread.id.clone(),
                text: "hit rate limit".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let deadline = time::Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(
            server.quota_availability(&provider.id),
            QuotaAvailability::RateLimited { .. }
        ) {
            break;
        }
        assert!(time::Instant::now() < deadline);
        time::sleep(Duration::from_millis(10)).await;
    }

    // 3. Release older `refresh_quota` (10% available): it must NOT clear RateLimited and must
    //    NOT fabricate a fresh snapshot when no prior snapshot existed.
    refresh_gate.notify_waiters();
    let refresh_res = slow_refresh.await.unwrap();
    assert!(
        refresh_res.quotas[0].quota_snapshot.is_none(),
        "rejected refresh with no prior snapshot must not fabricate fresh quota"
    );
    assert!(
        matches!(
            server.quota_availability(&provider.id),
            QuotaAvailability::RateLimited { .. }
        ),
        "older quota refresh must not clear newer rate-limit mark"
    );

    // 4. Terminal `TurnFailureKind::Unauthorized` invalidates cached health so the next
    //    `CachedOrProbe` re-probes instead of serving stale cached health for 5 minutes.
    let h1: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(provider.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(driver.probe_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        &h1.instances[0].health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("v1")
    ));

    // Create a second thread whose first turn fails with Unauthorized.
    driver.send_calls.store(0, Ordering::SeqCst);
    *driver.first_turn_failure.lock().unwrap() = Some(TurnFailure {
        kind: TurnFailureKind::Unauthorized {
            http_status_code: Some(401),
        },
        message: "token expired".to_owned(),
        additional_details: None,
    });
    *driver.probe_version.lock().unwrap() = "v2-after-unauth".to_owned();
    let thread2 = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.workspace.id,
                provider_instance_id: provider.id.clone(),
                model_id: None,
                permission_mode: Some("own".to_owned()),
                title: None,
            }),
        )
        .await
        .thread;
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread2.id.clone(),
                text: "trigger unauthorized".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let deadline = time::Instant::now() + Duration::from_secs(2);
    loop {
        let list: ThreadListResult = client
            .call(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
            .await;
        if list
            .threads
            .iter()
            .any(|t| t.id == thread2.id && matches!(t.status, ThreadStatus::Error { .. }))
        {
            break;
        }
        assert!(time::Instant::now() < deadline);
        time::sleep(Duration::from_millis(10)).await;
    }

    let h2: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(provider.id),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        2,
        "terminal Unauthorized turn failure must invalidate cached health"
    );
    assert!(matches!(
        &h2.instances[0].health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("v2-after-unauth")
    ));

    drop(client);
    server.shutdown().await.unwrap();
}
