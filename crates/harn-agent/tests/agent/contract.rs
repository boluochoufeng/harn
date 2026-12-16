//! Object-safety and dyn-dispatch contract tests for [`harn_agent::AgentDriver`] and [`harn_agent::AgentSession`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use harn_agent::codex::resolve_allowed_permission_modes;
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, ModelInfo, SandboxLaunchPolicy,
    SessionStartSpec, TurnRequest,
};
use harn_protocol::{
    ApprovalDecision, ApprovalId, DriverKind, McpServerSpec, ReasoningEffortCatalog,
    ReasoningEffortOption, ThreadId, TurnId,
};

struct VecEventStream {
    items: VecDeque<Result<DriverEvent, DriverError>>,
}

impl Stream for VecEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.items.pop_front())
    }
}

struct FakeSession {
    provider_session_id: String,
    resolved: Arc<Mutex<Vec<(ApprovalId, ApprovalDecision)>>>,
    cancelled: Arc<Mutex<Vec<TurnId>>>,
    closed: Arc<Mutex<bool>>,
}

impl AgentSession for FakeSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.provider_session_id)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let TurnRequest { turn_id, .. } = request;
        let stream: EventStream = Box::pin(VecEventStream {
            items: VecDeque::from([
                Ok(DriverEvent::TurnStarted {
                    turn_id: turn_id.clone(),
                    provider_turn_id: Some("prov_trn_1".to_owned()),
                }),
                Ok(DriverEvent::TurnCompleted {
                    turn_id,
                    duration_ms: Some(12),
                }),
            ]),
        });
        Box::pin(async move { Ok(stream) })
    }

    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let approval_id = approval_id.clone();
        Box::pin(async move {
            self.resolved
                .lock()
                .expect("fake resolved lock must not be poisoned")
                .push((approval_id, decision));
            Ok(())
        })
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        let turn_id = turn_id.clone();
        Box::pin(async move {
            self.cancelled
                .lock()
                .expect("fake cancelled lock must not be poisoned")
                .push(turn_id);
            Ok(())
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async move {
            *self
                .closed
                .lock()
                .expect("fake closed lock must not be poisoned") = true;
            Ok(())
        })
    }
}

struct FakeDriver {
    resolved: Arc<Mutex<Vec<(ApprovalId, ApprovalDecision)>>>,
    cancelled: Arc<Mutex<Vec<TurnId>>>,
    closed: Arc<Mutex<bool>>,
}

impl AgentDriver for FakeDriver {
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
        Box::pin(async {
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some("0.173.0".to_owned()),
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: Some("pro".to_owned()),
                },
                models: vec![ModelInfo {
                    id: "gpt-6.2-sol".to_owned(),
                    display_name: "GPT-6.2 Sol".to_owned(),
                    is_default: true,
                    reasoning_efforts: ReasoningEffortCatalog::Supported {
                        options: ["low", "high"]
                            .map(|id| ReasoningEffortOption {
                                id: id.to_owned(),
                                label: None,
                            })
                            .to_vec(),
                        default: Some("medium".to_owned()),
                    },
                }],
                allowed_permission_modes: resolve_allowed_permission_modes(&[], None),
                default_permission_mode: Some("auto".to_owned()),
                quota: None,
            })
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let resolved = Arc::clone(&self.resolved);
        let cancelled = Arc::clone(&self.cancelled);
        let closed = Arc::clone(&self.closed);
        Box::pin(async move {
            let session: Box<dyn AgentSession> = Box::new(FakeSession {
                provider_session_id: spec
                    .existing_session_id
                    .unwrap_or_else(|| "prov_thr_new".to_owned()),
                resolved,
                cancelled,
                closed,
            });
            Ok(session)
        })
    }
}

fn poll_ready<T>(mut fut: Pin<Box<dyn std::future::Future<Output = T> + Send + '_>>) -> T {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => panic!("fake future must resolve immediately"),
    }
}

fn drain_stream(mut stream: EventStream) -> Vec<DriverEvent> {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut events = Vec::new();
    loop {
        match stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ev))) => events.push(ev),
            Poll::Ready(Some(Err(err))) => panic!("unexpected stream error: {err}"),
            Poll::Ready(None) => return events,
            Poll::Pending => panic!("fake event stream must resolve immediately"),
        }
    }
}

#[test]
fn object_safe_driver_and_session_traits_work_through_dyn_dispatch() {
    let resolved = Arc::new(Mutex::new(Vec::new()));
    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(Mutex::new(false));

    let driver: Arc<dyn AgentDriver> = Arc::new(FakeDriver {
        resolved: Arc::clone(&resolved),
        cancelled: Arc::clone(&cancelled),
        closed: Arc::clone(&closed),
    });

    assert_eq!(driver.kind(), DriverKind::Codex);
    assert_eq!(
        driver.instance_profile().static_default_permission_mode,
        Some("auto")
    );

    let health = poll_ready(driver.probe_health(DriverProbeSpec::default())).unwrap();
    assert_eq!(health.cli_version.as_deref(), Some("0.173.0"));
    assert_eq!(health.models.len(), 1);

    let spec = SessionStartSpec {
        thread_id: ThreadId::try_new("thr_01").unwrap(),
        workspace_path: PathBuf::from("/workspace/demo-repo"),
        model_id: Some("gpt-6.2-sol".to_owned()),
        permission_mode: Some("auto".to_owned()),
        isolated_home_dir: None,
        system_prompt_append: None,
        existing_session_id: None,
        shared_mcp_servers: vec![McpServerSpec::Stdio {
            name: "docs".to_owned(),
            command: "npx".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
        }],
        worker_bridge: None,
        sandbox_scope: SandboxLaunchPolicy::Direct,
    };

    let mut session = poll_ready(driver.start_session(spec)).unwrap();
    assert_eq!(session.provider_session_id(), Some("prov_thr_new"));

    let turn_id = TurnId::try_new("trn_01").unwrap();
    let stream = poll_ready(session.send_turn(TurnRequest::new(turn_id.clone(), "hello"))).unwrap();
    let events = drain_stream(stream);
    assert_eq!(events.len(), 2);

    let approval_id = ApprovalId::try_new("codex_req_0").unwrap();
    poll_ready(session.resolve_approval(&approval_id, ApprovalDecision::AllowOnce)).unwrap();
    poll_ready(session.cancel_turn(&turn_id)).unwrap();
    poll_ready(session.close()).unwrap();

    assert_eq!(resolved.lock().unwrap().len(), 1);
    assert_eq!(cancelled.lock().unwrap().as_slice(), &[turn_id]);
    assert!(*closed.lock().unwrap());
}
