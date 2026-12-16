//! Ignored smoke test exercising the real local `codex` CLI through `harnd`.

use harn_agent::AuthStatus;
use harn_daemon::{DaemonConfig, DaemonServer};
use harn_protocol::{
    DriverKind, HomeIsolation, METHOD_PROJECT_ADD, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_THREAD_CREATE, METHOD_THREAD_SEND_MESSAGE,
    METHOD_WORKSPACE_REGISTER_LOCAL, ProbeFreshness, ProjectAddParams, ProjectAddResult,
    ProviderAddInstanceParams, ProviderAddInstanceResult, ProviderHealthStatus,
    ProviderProbeHealthParams, ProviderProbeHealthResult, ThreadCreateParams, ThreadCreateResult,
    ThreadSendMessageParams, ThreadStatus, WorkspaceRegisterLocalParams,
    WorkspaceRegisterLocalResult,
};

use super::scripted_driver::wait_for_thread_status;
use crate::common::{RpcClient, ShortTempDir};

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
            default_permission_mode,
            ..
        } => {
            assert!(cli_version.as_deref().is_some_and(|v| !v.is_empty()));
            assert!(matches!(auth, AuthStatus::Unauthenticated { .. }));
            assert_ne!(models.as_slice(), []);
            assert!(allowed_permission_modes.iter().any(|m| m.id == "read-only"));
            assert!(allowed_permission_modes.iter().any(|m| m.id == "auto"));
            assert_eq!(default_permission_mode.as_deref(), Some("auto"));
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
                permission_mode: Some("read-only".to_owned()),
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
