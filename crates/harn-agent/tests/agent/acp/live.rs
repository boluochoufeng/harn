//! Exercises ACP session lifecycles, agent capabilities and account isolation.

use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

use harn_agent::acp::{AcpAgent, AcpDriver};
use harn_agent::{AgentDriver, AuthStatus, DriverError, DriverEvent, TurnFailureKind, TurnRequest};
use harn_protocol::{
    ApprovalDecision, ApprovalOptionKind, EnvVar, HttpHeader, McpServerSpec,
    ReasoningEffortCatalog, ToolAutoReview,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::acp as support;
use support::{collect, mock_config, mock_driver, next, probe_spec, session_spec, turn_id};

fn mock(root: &Path, agent: AcpAgent, scenario: &str) -> (AcpDriver, PathBuf) {
    let record = root.join("record.json");
    let driver = mock_driver(
        agent,
        vec![
            "--scenario".into(),
            scenario.into(),
            "--record".into(),
            record.to_string_lossy().into_owned(),
        ],
    );
    (driver, record)
}

fn recorded(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("mock must write a record"))
        .expect("mock record is valid JSON")
}

#[tokio::test]
async fn probe_discovers_metadata_models_modes_and_isolation() {
    let root = TempDir::new().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "basic");
    let health = driver.probe_health(probe_spec(&home)).await.unwrap();
    assert_eq!(health.agent_name.as_deref(), Some("Mock ACP"));
    assert_eq!(health.cli_version.as_deref(), Some("1.2.3"));
    assert_eq!(health.models.len(), 2);
    assert_eq!(
        health.quota_support,
        harn_protocol::ProviderQuotaSupport::None
    );
    assert!(
        health
            .models
            .iter()
            .all(|m| m.reasoning_efforts == ReasoningEffortCatalog::Unsupported)
    );
    assert!(health.models[0].is_default);
    assert_eq!(health.allowed_permission_modes[1].id, "interactive");
    assert_eq!(
        health.allowed_permission_modes[1].description.as_deref(),
        Some("Ask first.")
    );
    assert_eq!(health.default_permission_mode.as_deref(), Some("auto"));
    let rec = recorded(&record);
    assert_eq!(rec["env"]["HOME"], home.to_str().unwrap());
    assert_eq!(
        rec["env"]["XDG_CONFIG_HOME"],
        home.join(".config").to_str().unwrap()
    );
    assert_eq!(
        rec["env"]["XDG_DATA_HOME"],
        home.join(".local/share").to_str().unwrap()
    );
    assert_eq!(
        rec["env"]["XDG_CACHE_HOME"],
        home.join(".cache").to_str().unwrap()
    );
    assert_eq!(
        rec["env"]["XDG_STATE_HOME"],
        home.join(".local/state").to_str().unwrap()
    );
    assert!(!Path::new(rec["cwd"].as_str().unwrap()).exists());
    let frames = rec["inbound"].as_array().unwrap();
    #[cfg(unix)]
    assert_eq!(frames[1]["params"]["cwd"], rec["cwd"]);
    assert_eq!(frames.last().unwrap()["method"], "session/close");

    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "no-info");
    let health = driver.probe_health(probe_spec(&home)).await.unwrap();
    assert_eq!(health.agent_name.as_deref(), Some("Qwen Code"));
    assert_eq!(health.cli_version, None);

    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "auth-required");
    let health = driver.probe_health(probe_spec(&home)).await.unwrap();
    assert_eq!(
        health.auth,
        AuthStatus::Unauthenticated {
            guidance: harn_agent::build_auth_guidance(
                harn_protocol::DriverKind::Qwen,
                Some(&home),
                Some("Authenticate using Mock ACP: Mock Login")
            ),
        }
    );

    let mut config = mock_config(vec![]);
    config.launch_override.as_mut().unwrap().executable = home.join("missing-binary");
    let driver = AcpDriver::with_config(AcpAgent::Qwen, config);
    assert!(matches!(
        driver.probe_health(probe_spec(&home)).await,
        Err(DriverError::CliNotInstalled {
            driver: harn_protocol::DriverKind::Qwen,
            install_hint: Some(_),
            ..
        })
    ));
}

#[tokio::test]
async fn subscription_is_independent_of_auth_and_quota() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Agy, "tier");
    let health = driver.probe_health(probe_spec(root.path())).await.unwrap();
    assert_eq!(health.auth, AuthStatus::Unknown);
    assert!(health.quota.is_none());
    let tier = health.tier.unwrap();
    assert_eq!(tier.id, "test-id");
    assert_eq!(tier.name, "Test Plan");
}

#[cfg(unix)]
#[tokio::test]
async fn agy_quota_uses_the_instance_home_without_an_acp_handshake() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new().unwrap();
    let home = root.path();
    let script = home.join("agy");
    std::fs::write(
        &script,
        r#"#!/bin/sh
test "$*" = "usage --json" && test "$XDG_CONFIG_HOME" = "$HOME/.config" || exit 2
cat "$HOME/usage.json"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = mock_config(vec![]);
    config.launch_override.as_mut().unwrap().executable = script;
    let driver = AcpDriver::with_config(AcpAgent::Agy, config.clone());
    assert!(
        AcpDriver::with_config(AcpAgent::Qwen, config)
            .refresh_quota(probe_spec(home))
            .await
            .unwrap()
            .is_none()
    );
    assert!(driver.refresh_quota(probe_spec(home)).await.is_err());
    std::fs::write(home.join("usage.json"), r#"{"command":{"data":{"groups":[
        {"name":"Gemini","buckets":[
            {"id":"week","name":"Weekly","remaining_fraction":0.25,"reset_time":"2026-12-13T08:02:05.123Z"},
            {"id":"5h","name":"Five hours","remaining_fraction":0}]},
        {"name":"Other","buckets":[{"id":"other","name":"Weekly","reset_time":"2026-12-13T09:02:05+01:00"}]}
    ]}}}"#).unwrap();
    let quota = driver
        .refresh_quota(probe_spec(home))
        .await
        .unwrap()
        .unwrap();
    assert!(quota.buckets.is_empty());
    let groups = &quota.model_groups;
    assert_eq!(groups[0].name, "Gemini");
    assert_eq!(groups[0].pools[0].remaining_basis_points, Some(2500));
    assert_eq!(groups[0].pools[0].resets_at_ms, Some(1_797_148_925_123));
    assert_eq!(groups[0].pools[1].remaining_basis_points, Some(0));
    assert_eq!(groups[1].pools[0].remaining_basis_points, None);
    assert_eq!(groups[1].pools[0].resets_at_ms, Some(1_797_148_925_000));
    std::fs::write(home.join("usage.json"), r#"{"command":"invalid"}"#).unwrap();
    assert!(driver.refresh_quota(probe_spec(home)).await.is_err());
}

#[tokio::test]
async fn model_probe_preserves_default_and_scopes_effort_to_the_requested_model() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "effort");
    let mut spec = probe_spec(root.path());
    spec.model_id = Some("model-b".into());
    let health = driver.probe_health(spec).await.unwrap();
    let models = health.models;
    assert!(models[0].is_default);
    assert_eq!(
        models[0].reasoning_efforts,
        ReasoningEffortCatalog::RequiresModelProbe
    );
    assert!(!models[1].is_default);
    let ReasoningEffortCatalog::Supported { options, .. } = &models[1].reasoning_efforts else {
        panic!("selected model advertises efforts")
    };
    assert_eq!(
        options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
        ["low", "high"]
    );
}

#[tokio::test]
async fn resumed_session_applies_each_effort_before_prompt_and_tracks_config_updates() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Agy, "effort");
    let mut spec = session_spec(root.path(), "interactive");
    spec.system_prompt_append = Some("Session only".into());
    spec.existing_session_id = Some("saved".into());
    let mut session = driver.start_session(spec).await.unwrap();
    let updates = session.model_updates().unwrap();
    for (index, (prompt, effort, expected)) in [
        ("first", Some("low"), "low"),
        ("inherit", None, "low"),
        ("reset", Some("low"), "high"),
        ("reapply", Some("low"), "low"),
    ]
    .into_iter()
    .enumerate()
    {
        let request = TurnRequest::new(turn_id(index as u64 + 1), prompt)
            .with_reasoning_effort(effort.map(str::to_owned));
        let mut stream = session.send_turn(request).await.unwrap();
        assert!(matches!(
            collect(&mut stream).await.last(),
            Some(DriverEvent::TurnCompleted { .. })
        ));
        assert!(matches!(
            &updates.borrow().as_ref().unwrap().reasoning_efforts,
            ReasoningEffortCatalog::Supported { default: Some(active), .. } if active == expected
        ));
    }
    let mismatch =
        TurnRequest::new(turn_id(5), "must not be sent").with_reasoning_effort(Some("high".into()));
    assert!(matches!(
        session.send_turn(mismatch).await,
        Err(DriverError::Protocol { message, .. }) if message.contains("did not select")
    ));
    let rejected = TurnRequest::new(turn_id(6), "must not be sent")
        .with_reasoning_effort(Some("xhigh".into()));
    assert!(matches!(
        session.send_turn(rejected).await,
        Err(DriverError::ProviderRpc { code: -32602, .. })
    ));
    session.close().await.unwrap();

    let rec = recorded(&record);
    let frames = rec["inbound"].as_array().unwrap();
    assert_eq!(frames[1]["method"], "session/resume");
    assert_eq!(
        rec["inbound"].to_string().matches("Session only").count(),
        1
    );
    let order: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame["method"].as_str()? {
            "session/set_config_option" if frame["params"]["configId"] == "thinking" => {
                frame["params"]["value"].as_str()
            }
            "session/prompt" => frame["params"]["prompt"][0]["text"].as_str(),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        [
            "low", "first", "inherit", "reset", "low", "reapply", "high", "xhigh"
        ]
    );
}

#[tokio::test]
async fn missing_or_stale_effort_rejects_the_turn_before_sending() {
    let root = TempDir::new().unwrap();
    for scenario in ["basic", "effort"] {
        let (driver, record) = mock(root.path(), AcpAgent::Agy, scenario);
        let mut spec = session_spec(root.path(), "interactive");
        spec.model_id = Some("model-b".into());
        let mut session = driver.start_session(spec).await.unwrap();
        let request = TurnRequest::new(turn_id(1), "must not be sent")
            .with_reasoning_effort(Some("xhigh".into()));
        assert!(matches!(
            session.send_turn(request).await,
            Err(DriverError::Protocol { .. })
        ));
        session.close().await.unwrap();
        assert!(
            !recorded(&record)["inbound"]
                .as_array()
                .unwrap()
                .iter()
                .any(|frame| frame["method"] == "session/prompt")
        );
    }
}

#[tokio::test]
async fn worker_bridge_is_appended_to_new_resume_and_load() {
    let root = TempDir::new().unwrap();
    let mut spec = session_spec(root.path(), "interactive");
    spec.worker_bridge = Some(crate::support::worker_bridge());
    spec.shared_mcp_servers.push(McpServerSpec::Stdio {
        name: "local".into(),
        command: "echo".into(),
        args: vec![],
        env: vec![],
    });
    for (scenario, method) in [
        ("basic", "session/new"),
        ("resume", "session/resume"),
        ("load", "session/load"),
    ] {
        let (driver, record) = mock(root.path(), AcpAgent::Agy, scenario);
        spec.existing_session_id = (scenario != "basic").then(|| "saved".into());
        driver
            .start_session(spec.clone())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let rec = recorded(&record);
        let frame = &rec["inbound"][1];
        assert_eq!(frame["method"], method);
        let servers = frame["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0]["name"], "local");
        assert_eq!(
            servers[1],
            json!({
                "name": "harn_workers", "command": "/mock/harnd",
                "args": ["mcp-worker-bridge", "--socket", "/mock/socket"],
                "env": [{"name": "HARN_WORKER_BOOTSTRAP", "value": "mock-worker-bootstrap"}]
            })
        );
    }
}

#[tokio::test]
async fn worker_bridge_rejects_collisions_before_spawn_and_redacts_stderr_without_meta() {
    let root = TempDir::new().unwrap();
    let mut spec = session_spec(root.path(), "interactive");
    spec.worker_bridge = Some(crate::support::worker_bridge());
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "startup-stderr");
    for (name, key) in [("harn_workers", "KEY"), ("shared", "HARN_WORKER_BOOTSTRAP")] {
        spec.shared_mcp_servers = vec![McpServerSpec::Stdio {
            name: name.into(),
            command: "echo".into(),
            args: vec![],
            env: vec![EnvVar {
                name: key.into(),
                value: "shared".into(),
            }],
        }];
        assert!(matches!(
            driver.start_session(spec.clone()).await,
            Err(DriverError::Protocol { .. })
        ));
        assert!(!record.exists());
    }
    spec.shared_mcp_servers.clear();
    let err = driver
        .start_session(spec)
        .await
        .err()
        .expect("startup-stderr exits during setup");
    assert!(err.to_string().contains("mock startup failed: [REDACTED]"));
    assert!(!format!("{err:?}").contains("mock-worker-bootstrap"));
}

#[tokio::test]
async fn rejects_invalid_remote_mcp_before_spawning_even_without_transport_support() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "basic");
    let mut spec = session_spec(root.path(), "interactive");
    spec.shared_mcp_servers.push(McpServerSpec::Sse {
        name: "remote".into(),
        url: "https://example.invalid".into(),
        headers: ["Token", "token"]
            .map(|name| HttpHeader {
                name: name.into(),
                value: "secret".into(),
            })
            .into(),
    });
    assert!(matches!(driver.start_session(spec).await,
        Err(DriverError::Protocol { message, .. }) if !message.contains("secret")));
    assert!(!record.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn session_preserves_symlinked_workspace_cwd() {
    let root = TempDir::new().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&workspace, &link).unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "basic");
    let spec = session_spec(&link, "interactive");
    let session = driver.start_session(spec).await.unwrap();
    session.close().await.unwrap();

    let rec = recorded(&record);
    assert_eq!(rec["inbound"][1]["params"]["cwd"], link.to_str().unwrap());
}

#[test]
fn mock_rejects_mismatched_and_relative_cwd() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let root = TempDir::new().unwrap();
    let workspace = root.path().join("workspace");
    let other = root.path().join("other");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other).unwrap();
    let launch = mock_config(vec![]).launch_override.unwrap();
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}
    });
    for cwd in [other.to_str().unwrap(), "."] {
        let mut child = Command::new(&launch.executable)
            .args(&launch.args)
            .current_dir(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.as_mut().unwrap();
        let session = serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        });
        writeln!(stdin, "{init}\n{session}").unwrap();
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "mock accepted cwd {cwd:?}");
        assert!(stderr.contains("AssertionError"), "cwd {cwd:?}: {stderr}");
    }
}

#[tokio::test]
async fn session_enforces_mode_model_and_mcp_capabilities() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "basic");
    let mut spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    spec.model_id = Some("model-b".to_owned());
    spec.shared_mcp_servers = vec![
        McpServerSpec::Stdio {
            name: "local".into(),
            command: "/mock".into(),
            args: vec!["arg".into()],
            env: vec![EnvVar {
                name: "TOKEN".into(),
                value: "secret-value".into(),
            }],
        },
        McpServerSpec::Http {
            name: "http".into(),
            url: "https://example.invalid/http".into(),
            headers: vec![HttpHeader {
                name: "Authorization".into(),
                value: "Bearer secret".into(),
            }],
        },
        McpServerSpec::Sse {
            name: "sse".into(),
            url: "https://example.invalid/sse".into(),
            headers: Vec::new(),
        },
    ];
    let session = driver.start_session(spec.clone()).await.unwrap();
    assert_eq!(session.provider_session_id(), Some("mock-session"));
    session.close().await.unwrap();
    let rec = recorded(&record);
    assert_eq!(
        std::fs::canonicalize(rec["cwd"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(root.path()).unwrap()
    );
    let frames = rec["inbound"].as_array().unwrap();
    assert_eq!(
        frames[1]["params"]["mcpServers"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        frames[1]["params"]["mcpServers"][0]["env"][0]["value"],
        "secret-value"
    );
    assert_eq!(frames[2]["method"], "session/set_config_option");
    assert_eq!(frames[2]["params"]["configId"], "model-selector");
    assert_eq!(frames[2]["params"]["value"], "model-b");
    assert_eq!(frames[3]["method"], "session/set_config_option");
    assert_eq!(frames[3]["params"]["configId"], "mode");
    assert_eq!(frames[3]["params"]["value"], "interactive");
    assert_eq!(frames[4]["method"], "session/close");

    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "remote-mcp");
    driver
        .start_session(spec.clone())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let rec = recorded(&record);
    let servers = rec["inbound"][1]["params"]["mcpServers"]
        .as_array()
        .unwrap();
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[1]["type"], "http");
    assert_eq!(servers[1]["headers"][0]["value"], "Bearer secret");
    assert_eq!(servers[2]["type"], "sse");
    let debug = format!("{spec:?}");
    assert!(debug.contains("mock"));
    assert!(debug.contains("local"));
    assert!(debug.contains("arg"));
    assert!(!debug.contains("secret-value"));
    assert!(!debug.contains("Bearer secret"));

    spec.permission_mode = None;
    assert!(matches!(
        driver.start_session(spec.clone()).await,
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    spec.permission_mode = Some("ask".to_owned());
    assert!(
        matches!(driver.start_session(spec.clone()).await, Err(DriverError::UnsupportedPermissionMode { mode, .. }) if mode == "ask")
    );
    spec.permission_mode = Some("interactive".to_owned());
    spec.model_id = Some("unknown-model".to_owned());
    assert!(matches!(
        driver.start_session(spec.clone()).await,
        Err(DriverError::Protocol { .. })
    ));
    spec.model_id = None;
    for scenario in ["mode-mismatch", "missing-mode-readback"] {
        let (driver, _) = mock(root.path(), AcpAgent::Qwen, scenario);
        assert!(matches!(
            driver.start_session(spec.clone()).await,
            Err(DriverError::UnsupportedPermissionMode { .. })
        ));
    }
}

#[tokio::test]
async fn agent_without_modes_skips_selection_and_rejects_explicit_modes() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "no-modes");
    let mut spec = session_spec(root.path(), "interactive");
    assert!(matches!(
        driver.start_session(spec.clone()).await,
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    spec.permission_mode = None;
    driver
        .start_session(spec)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    assert_eq!(recorded(&record)["inbound"][2]["method"], "session/close");
}

#[tokio::test]
async fn requested_model_requires_selector_and_mode_rpc_follows_advertised_choices() {
    let root = TempDir::new().unwrap();
    let mut spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    spec.model_id = Some("model-a".to_owned());
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "no-model-selector");
    assert!(matches!(
        driver.start_session(spec.clone()).await,
        Err(DriverError::Protocol { message, .. }) if message.contains("model selector")
    ));

    spec.model_id = None;
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "legacy-mode");
    driver
        .start_session(spec.clone())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let rec = recorded(&record);
    assert_eq!(rec["inbound"][2]["method"], "session/set_mode");
    assert_eq!(rec["inbound"][2]["params"]["modeId"], "interactive");

    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "config-only-mode");
    driver
        .start_session(spec)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let rec = recorded(&record);
    let frames = rec["inbound"].as_array().unwrap();
    assert_eq!(frames[2]["method"], "session/set_config_option");
    assert_eq!(frames[2]["params"]["configId"], "mode");
    assert_eq!(frames[2]["params"]["value"], "interactive");
    assert_eq!(frames[3]["method"], "session/close");
}

#[tokio::test]
async fn agy_instructions_are_only_sent_on_supported_session_handshakes() {
    let root = TempDir::new().unwrap();
    let text = "Keep answers \"brief\".\nUse Chinese.";
    for (scenario, agent, append, expected) in [
        ("append", AcpAgent::Agy, Some(text), Some("session/new")),
        ("resume", AcpAgent::Agy, Some(text), Some("session/resume")),
        ("load", AcpAgent::Agy, Some(text), Some("session/load")),
        ("append", AcpAgent::Agy, None, None),
        ("basic", AcpAgent::Agy, Some(text), None),
        ("append", AcpAgent::Qwen, Some(text), None),
    ] {
        let (driver, record) = mock(root.path(), agent, scenario);
        let mut spec = session_spec(root.path(), "interactive");
        spec.system_prompt_append = append.map(str::to_owned);
        spec.existing_session_id = Some("saved".into());
        let session = driver.start_session(spec).await.unwrap();
        session.close().await.unwrap();
        let frames = recorded(&record);
        let setup = &frames["inbound"][1];
        if let Some(method) = expected {
            assert_eq!(setup["method"], method);
            assert_eq!(
                setup["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
                text
            );
        } else {
            assert!(setup["params"].get("_meta").is_none());
        }
    }
    let (driver, record) = mock(root.path(), AcpAgent::Agy, "append");
    let health = driver.probe_health(probe_spec(root.path())).await.unwrap();
    assert_eq!(health.supports_system_prompt_append, Some(true));
    assert_eq!(
        health.models[0].reasoning_efforts,
        ReasoningEffortCatalog::Unsupported
    );
    assert_eq!(
        health.models[1].reasoning_efforts,
        ReasoningEffortCatalog::RequiresModelProbe
    );
    assert_eq!(
        health.quota_support,
        harn_protocol::ProviderQuotaSupport::Independent
    );
    assert!(
        recorded(&record)["inbound"][1]["params"]
            .get("_meta")
            .is_none()
    );

    let (driver, _) = mock(root.path(), AcpAgent::Agy, "append-error");
    let mut spec = session_spec(root.path(), "interactive");
    spec.system_prompt_append = Some(text.into());
    assert!(matches!(driver.start_session(spec).await,
        Err(DriverError::ProviderRpc {message, ..}) if message == "rejected [REDACTED]"));

    let (driver, _) = mock(root.path(), AcpAgent::Agy, "append-stderr");
    let mut spec = session_spec(root.path(), "interactive");
    spec.system_prompt_append = Some(text.into());
    assert!(matches!(driver.start_session(spec).await,
        Err(DriverError::Runtime {message}) if message.contains("[REDACTED]") && !message.contains("brief")));
}

#[tokio::test]
async fn short_instructions_do_not_rewrite_unrelated_prompt_errors() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Agy, "append");
    let mut spec = session_spec(root.path(), "interactive");
    spec.system_prompt_append = Some("prompt".into());
    let mut session = driver.start_session(spec).await.unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), "rpc-error"))
        .await
        .unwrap();
    let events = collect(&mut stream).await;
    assert!(
        matches!(events.last(), Some(DriverEvent::TurnFailed {failure, ..})
        if failure.message == "prompt rejected: [REDACTED]")
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn resumes_or_loads_existing_sessions_when_advertised() {
    let root = TempDir::new().unwrap();
    let mut spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    spec.existing_session_id = Some("prior-session".to_owned());
    for (scenario, method, native_id) in [
        ("resume", "session/resume", "prior-session"),
        ("load", "session/load", "prior-session"),
        ("basic", "session/new", "mock-session"),
    ] {
        let (driver, record) = mock(root.path(), AcpAgent::Qwen, scenario);
        let session = driver.start_session(spec.clone()).await.unwrap();
        assert_eq!(session.provider_session_id(), Some(native_id));
        session.close().await.unwrap();
        let rec = recorded(&record);
        assert_eq!(rec["inbound"][1]["method"], method);
        assert_eq!(rec["inbound"][2]["method"], "session/set_config_option");
        assert_eq!(rec["inbound"][2]["params"]["configId"], "mode");
        assert_eq!(rec["inbound"][2]["params"]["value"], "interactive");
    }
}

#[tokio::test]
async fn agy_reviews_follow_tool_ids_and_do_not_create_permission_requests() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Agy, "auto-review");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec).await.unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), "test"))
        .await
        .unwrap();
    let escalation = ToolAutoReview::Escalated {
        mode: "accept-edits".into(),
        trigger: Some("default_fallback".into()),
        rationale: None,
    };
    let mut requests = 0;
    let mut results = Vec::new();
    while let Some(event) = next(&mut stream).await {
        match event {
            DriverEvent::ApprovalRequested {
                approval_id,
                auto_review,
                options,
                ..
            } => {
                requests += 1;
                assert_eq!(auto_review.as_ref(), Some(&escalation));
                assert_eq!(options[2].kind, ApprovalOptionKind::DenyOnce);
                session
                    .resolve_approval(&approval_id, ApprovalDecision::Deny { reason: None })
                    .await
                    .unwrap();
            }
            DriverEvent::ToolCallCompleted {
                tool_call_id,
                result,
                ..
            } => {
                results.push((tool_call_id, result.status, result.auto_review));
            }
            _ => {}
        }
    }
    assert_eq!(requests, 1);
    assert_eq!(
        results,
        [
            (
                "edit".into(),
                harn_agent::ToolCallStatus::Completed,
                Some(ToolAutoReview::Approved {
                    mode: "accept-edits".into()
                })
            ),
            (
                "call-1\nopaque-id".into(),
                harn_agent::ToolCallStatus::Declined,
                Some(escalation)
            ),
        ]
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn streaming_approvals_and_cancellation_are_independent_of_stream_consumption() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "basic");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec).await.unwrap();
    let mut approval_ids = Vec::new();
    for (number, decision) in [
        (
            1,
            Some(ApprovalDecision::SelectOption {
                option_id: "persist".into(),
            }),
        ),
        (
            2,
            Some(ApprovalDecision::Deny {
                reason: Some("no".into()),
            }),
        ),
        (3, None),
    ] {
        let id = turn_id(number);
        let mut stream = session
            .send_turn(TurnRequest::new(id.clone(), "test"))
            .await
            .unwrap();
        assert!(
            session
                .send_turn(TurnRequest::new(turn_id(999), "overlap"))
                .await
                .is_err()
        );
        let approval_id = loop {
            if let DriverEvent::ApprovalRequested {
                approval_id,
                tool_call_id,
                options,
                ..
            } = next(&mut stream).await.unwrap()
            {
                assert_eq!(
                    tool_call_id.as_deref(),
                    Some(format!("call-{number}\nopaque-id").as_str())
                );
                assert_eq!(options[0].label, "Always allow \"echo\"");
                assert_eq!(options[0].kind, ApprovalOptionKind::AllowAlways);
                break approval_id;
            }
        };
        assert!(!approval_ids.contains(&approval_id));
        approval_ids.push(approval_id.clone());
        assert!(matches!(
            session
                .resolve_approval(
                    &approval_id,
                    ApprovalDecision::SelectOption {
                        option_id: "bogus".into()
                    }
                )
                .await,
            Err(DriverError::InvalidApproval { .. })
        ));
        if let Some(decision) = decision {
            session
                .resolve_approval(&approval_id, decision)
                .await
                .unwrap();
        } else {
            session.cancel_turn(&id).await.unwrap();
        }
        let events = collect(&mut stream).await;
        let expected = match number {
            1 => harn_agent::ToolCallStatus::Completed,
            2 => harn_agent::ToolCallStatus::Declined,
            _ => harn_agent::ToolCallStatus::Cancelled,
        };
        assert!(events.iter().any(|event| matches!(event, DriverEvent::ToolCallCompleted { result, .. } if result.status == expected)));
        if number == 3 {
            assert!(matches!(
                events.last(),
                Some(DriverEvent::TurnInterrupted { .. })
            ));
        } else {
            assert!(matches!(
                events.last(),
                Some(DriverEvent::TurnCompleted { .. })
            ));
            assert!(events.iter().any(|event| matches!(event, DriverEvent::AssistantMessageCompleted { text, .. } if text == "done")));
        }
        assert!(
            session
                .resolve_approval(&approval_id, ApprovalDecision::AllowOnce)
                .await
                .is_err()
        );
    }
    session.close().await.unwrap();
    let rec = recorded(&record);
    let outcomes: Vec<_> = rec["inbound"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|frame| frame["result"]["outcome"].as_object())
        .collect();
    assert_eq!(outcomes[0]["optionId"], "persist");
    assert_eq!(outcomes[1]["optionId"], "reject");
    assert_eq!(outcomes[2]["outcome"], "cancelled");
}

#[tokio::test]
async fn stalled_stream_allows_approval_cancel_and_close_while_draining_in_order() {
    use serde_json::json;
    use tokio::time::timeout;

    /// Exceeds the event channel capacity while leaving room to read the watch update.
    const CHUNKS: usize = 350;
    /// Bounds control requests independently of the paused stream.
    const WAIT: Duration = Duration::from_secs(3);
    let root = TempDir::new().unwrap();
    let fixture = root.path().join("burst.ndjson");
    let mut lines = Vec::new();
    let mut frame = |direction: &str, frame: Value| {
        lines.push(json!({"direction":direction, "frame":frame}).to_string());
    };
    let client = "client_to_server";
    let server = "server_to_client";
    frame(client, json!({"id":1,"method":"initialize"}));
    frame(server, json!({"id":1,"result":{"protocolVersion":1}}));
    frame(client, json!({"id":2,"method":"session/new"}));
    frame(server, json!({"id":2,"result":{"sessionId":"burst"}}));
    // Watch notifications prove the actor has read the preceding frames without polling the stream.
    let marker = |model: &str| {
        json!({"method":"session/update","params":{"sessionId":"burst",
        "update":{"sessionUpdate":"config_option_update","configOptions":[
            {"id":"model","type":"select","name":"Model","currentValue":model,
             "options":[{"value":model,"name":model}]}]}}})
    };
    for id in 3..=5 {
        frame(
            client,
            json!({"id":id,"method":"session/prompt","params":{"sessionId":"burst",
            "prompt":[{"type":"text","text":"test"}]}}),
        );
        if id == 3 {
            frame(
                server,
                json!({"id":7,"method":"session/request_permission","params":{"sessionId":"burst",
                "toolCall":{"toolCallId":"tool","title":"Read"},
                "options":[{"optionId":"yes","name":"Allow","kind":"allow_once"}]}}),
            );
        }
        for n in 0..CHUNKS {
            frame(
                server,
                json!({"method":"session/update","params":{"sessionId":"burst",
                "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":n.to_string()}}}}),
            );
        }
        frame(server, marker(&id.to_string()));
        if id == 3 {
            frame(
                client,
                json!({"jsonrpc":"2.0","id":7,"result":{"outcome":{"outcome":"selected","optionId":"yes"}}}),
            );
            frame(server, json!({"id":id,"result":{"stopReason":"end_turn"}}));
            frame(server, marker("draining"));
        } else {
            frame(
                client,
                json!({"method":"session/cancel","params":{"sessionId":"burst"}}),
            );
            frame(server, json!({"id":id,"result":{"stopReason":"cancelled"}}));
        }
    }
    std::fs::write(&fixture, lines.join("\n")).unwrap();
    let driver = mock_driver(
        AcpAgent::Qwen,
        vec!["--fixture".into(), fixture.display().to_string()],
    );
    let mut spec = session_spec(root.path(), "interactive");
    spec.permission_mode = None;
    let mut session = driver.start_session(spec).await.unwrap();
    let mut model = session.model_updates().unwrap();
    for number in 1..=3 {
        let id = turn_id(number);
        let mut stream = session
            .send_turn(TurnRequest::new(id.clone(), "test"))
            .await
            .unwrap();
        timeout(WAIT, model.changed()).await.unwrap().unwrap();
        if number == 1 {
            let approval = loop {
                if let DriverEvent::ApprovalRequested { approval_id, .. } =
                    next(&mut stream).await.unwrap()
                {
                    break approval_id;
                }
            };
            timeout(
                WAIT,
                session.resolve_approval(&approval, ApprovalDecision::AllowOnce),
            )
            .await
            .unwrap()
            .unwrap();
            timeout(WAIT, model.changed()).await.unwrap().unwrap();
            assert!(matches!(
                session
                    .send_turn(TurnRequest::new(turn_id(99), "overlap"))
                    .await,
                Err(DriverError::TurnAlreadyActive)
            ));
        } else if number == 2 {
            timeout(WAIT, session.cancel_turn(&id))
                .await
                .unwrap()
                .unwrap();
        } else {
            timeout(WAIT, session.close()).await.unwrap().unwrap();
            return;
        }
        let mut chunks = 0;
        loop {
            match next(&mut stream).await.unwrap() {
                DriverEvent::AssistantMessageDelta { delta, .. } => {
                    assert_eq!(delta, chunks.to_string());
                    chunks += 1;
                }
                DriverEvent::TurnCompleted { .. } if number == 1 => break,
                DriverEvent::TurnInterrupted { .. } if number == 2 => break,
                _ => {}
            }
        }
        assert_eq!(chunks, CHUNKS);
    }
}

#[tokio::test]
async fn premature_eof_flushes_reasoning_and_fails_turn() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "basic");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec).await.unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), "eof"))
        .await
        .unwrap();
    let events = collect(&mut stream).await;
    assert!(
        matches!(&events[2], DriverEvent::ReasoningCompleted { summary_parts, .. } if summary_parts == &["thinking"])
    );
    assert!(
        matches!(events.last(), Some(DriverEvent::TurnFailed { failure, .. })
        if failure.message.contains("ACP prompt exited unexpectedly") &&
            failure.message.contains("exit status"))
    );
    assert!(matches!(
        session
            .send_turn(TurnRequest::new(turn_id(2), "unreachable"))
            .await,
        Err(DriverError::SessionClosed)
    ));
    assert!(matches!(
        session.cancel_turn(&turn_id(1)).await,
        Err(DriverError::SessionClosed)
    ));
    assert!(session.close().await.is_err());
}

#[tokio::test]
async fn broken_pipe_preserves_session_closed_for_prompt_and_cancel() {
    let root = TempDir::new().unwrap();
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();

    // The child closes stdin but keeps stdout open, forcing the request write failure
    // rather than the actor's normal EOF path.
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "closed-stdin");
    let mut session = driver.start_session(spec.clone()).await.unwrap();
    assert!(matches!(
        session
            .send_turn(TurnRequest::new(turn_id(1), "unreachable"))
            .await,
        Err(DriverError::SessionClosed)
    ));
    assert!(matches!(
        session.close().await,
        Err(DriverError::SessionClosed)
    ));

    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "basic");
    let mut session = driver.start_session(spec).await.unwrap();
    let id = turn_id(1);
    let mut stream = session
        .send_turn(TurnRequest::new(id.clone(), "closed-stdin"))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut stream).await,
        Some(DriverEvent::TurnStarted { .. })
    ));
    // The mock closes stdin before publishing this thought chunk.
    assert!(matches!(
        next(&mut stream).await,
        Some(DriverEvent::ReasoningDelta { .. })
    ));
    assert!(matches!(
        session.cancel_turn(&id).await,
        Err(DriverError::SessionClosed)
    ));
    let events = collect(&mut stream).await;
    assert!(matches!(
        events.last(),
        Some(DriverEvent::TurnFailed { .. })
    ));
    assert!(matches!(
        session.close().await,
        Err(DriverError::SessionClosed)
    ));
}

#[tokio::test]
async fn prompt_rpc_errors_keep_authentication_and_numeric_code_classification() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "basic");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec).await.unwrap();
    for (number, prompt, expected) in [
        (
            1,
            "auth-required",
            TurnFailureKind::Unauthorized {
                guidance: harn_agent::build_auth_guidance(
                    harn_protocol::DriverKind::Qwen,
                    Some(&root.path().join("home")),
                    Some("prompt rejected"),
                ),
            },
        ),
        (
            2,
            "rpc-error",
            TurnFailureKind::Other {
                raw_code: Some("-32004".into()),
            },
        ),
    ] {
        let mut stream = session
            .send_turn(TurnRequest::new(turn_id(number), prompt))
            .await
            .unwrap();
        let events = collect(&mut stream).await;
        assert!(
            matches!(events.last(), Some(DriverEvent::TurnFailed { failure, .. })
            if failure.kind == expected && failure.message == "prompt rejected")
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn oversized_frame_is_rejected_before_newline() {
    let root = TempDir::new().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "oversized-frame");
    let result = driver.probe_health(probe_spec(&home)).await;
    assert!(matches!(result, Err(DriverError::Protocol { message, .. })
        if message.contains("exceeds maximum size")));
}

#[tokio::test]
async fn unknown_updates_are_ignored_but_malformed_known_updates_fail() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "basic");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec.clone()).await.unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), "unknown-update"))
        .await
        .unwrap();
    let events = collect(&mut stream).await;
    assert!(events.iter().any(|event| matches!(
        event, DriverEvent::AssistantMessageCompleted { text, .. } if text == "done")));
    assert!(matches!(
        events.last(),
        Some(DriverEvent::TurnCompleted { .. })
    ));
    session.close().await.unwrap();

    for prompt in [
        "malformed-update",
        "malformed-nested-update",
        "malformed-usage-update",
        "partial-usage-update",
    ] {
        let mut session = driver.start_session(spec.clone()).await.unwrap();
        let mut stream = session
            .send_turn(TurnRequest::new(turn_id(1), prompt))
            .await
            .unwrap();
        let events = collect(&mut stream).await;
        assert!(matches!(
            events.last(),
            Some(DriverEvent::TurnFailed { .. })
        ));
        assert!(matches!(
            session.close().await,
            Err(DriverError::Protocol {
                source: Some(_),
                ..
            })
        ));
    }
}

#[tokio::test]
async fn startup_errors_preserve_json_sources_and_redact_stderr() {
    const SECRET: &str = "source-secret";

    let root = TempDir::new().unwrap();
    let mut spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    spec.shared_mcp_servers = vec![McpServerSpec::Stdio {
        name: "local".into(),
        command: "/mock".into(),
        args: Vec::new(),
        env: vec![EnvVar {
            name: "TOKEN".into(),
            value: SECRET.into(),
        }],
    }];
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "startup-stderr");
    let err = driver
        .start_session(spec.clone())
        .await
        .err()
        .expect("mock startup exits");
    assert!(matches!(&err, DriverError::Runtime { message }
        if message.contains("mock startup failed: [REDACTED]") && message.contains("37")));
    assert!(!format!("{err:?}").contains(SECRET));

    let mut config = mock_config(vec!["--scenario".into(), "startup-timeout".into()]);
    config.handshake_timeout = Duration::from_secs(1);
    let driver = AcpDriver::with_config(AcpAgent::Qwen, config);
    let err = driver
        .start_session(spec.clone())
        .await
        .err()
        .expect("mock startup times out");
    assert!(matches!(&err, DriverError::Runtime { message }
        if message.contains("ACP session setup timed out")
            && message.contains("mock startup failed: [REDACTED]")
            && message.contains("exit status")));
    assert!(!format!("{err:?}").contains(SECRET));

    for scenario in ["malformed-json", "malformed-schema"] {
        let (driver, _) = mock(root.path(), AcpAgent::Qwen, scenario);
        let err = driver
            .start_session(spec.clone())
            .await
            .err()
            .expect("invalid startup JSON");
        let source = std::error::Error::source(&err).expect("JSON error source is preserved");
        let source = source.downcast_ref::<serde_json::Error>().unwrap();
        if scenario == "malformed-json" {
            assert!(source.is_syntax());
            assert_eq!(source.line(), 1);
            assert!(source.column() > 0);
        } else {
            assert!(source.is_data());
            assert!(source.to_string().contains("invalid-protocol-version"));
        }
    }
}

#[tokio::test]
async fn malformed_optional_end_turn_usage_does_not_fabricate_counts() {
    let root = TempDir::new().unwrap();
    let (driver, _) = mock(root.path(), AcpAgent::Qwen, "partial-end-usage");
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    let mut session = driver.start_session(spec).await.unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), "partial usage"))
        .await
        .unwrap();
    while let Some(event) = next(&mut stream).await {
        if let DriverEvent::ApprovalRequested { approval_id, .. } = event {
            session
                .resolve_approval(&approval_id, ApprovalDecision::AllowSession)
                .await
                .unwrap();
            break;
        }
    }
    let events = collect(&mut stream).await;
    let usage: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DriverEvent::UsageReported { usage, .. } => Some(usage),
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].context_used_tokens, Some(12));
    assert_eq!(usage[0].context_window_tokens, Some(100));
    assert_eq!(usage[0].output_tokens, None);
    assert_eq!(usage[0].input_tokens, None);
    assert_eq!(usage[0].total_tokens, None);
    assert!(matches!(
        events.last(),
        Some(DriverEvent::TurnCompleted { .. })
    ));
    session.close().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn close_and_drop_sweep_descendants() {
    let root = TempDir::new().unwrap();
    for close in [true, false] {
        let (driver, record) = mock(root.path(), AcpAgent::Qwen, "descendant");
        let session = driver
            .start_session(session_spec(root.path(), "interactive"))
            .await
            .unwrap();
        let pid = recorded(&record)["child"].as_u64().unwrap();
        let status = PathBuf::from(format!("/proc/{pid}/status"));
        assert!(status.exists());
        if close {
            session.close().await.unwrap();
        } else {
            drop(session);
        }
        // The OS may leave a dead orphan as a zombie until its new parent reaps it.
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Ok(text) = std::fs::read_to_string(&status) {
                if text.contains("State:\tZ") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn close_and_drop_reap_processes() {
    let root = TempDir::new().unwrap();
    let spec = session_spec(root.path(), "interactive");
    std::fs::create_dir(spec.isolated_home_dir.as_ref().unwrap()).unwrap();
    for close in [true, false] {
        let (driver, record) = mock(root.path(), AcpAgent::Qwen, "ignore-eof");
        let session = driver.start_session(spec.clone()).await.unwrap();
        let pid = recorded(&record)["pid"].as_u64().unwrap();
        let start = Instant::now();
        if close {
            session.close().await.unwrap();
        } else {
            drop(session);
            assert!(start.elapsed() < Duration::from_millis(100));
        }
        let process = PathBuf::from(format!("/proc/{pid}"));
        tokio::time::timeout(Duration::from_secs(3), async {
            while process.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires locally installed ACP CLI; uses a fresh isolated account home"]
async fn isolated_local_acp_smoke() {
    for agent in [AcpAgent::Agy, AcpAgent::Qwen, AcpAgent::Cursor] {
        let driver = AcpDriver::new(agent);
        let root = TempDir::new().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let health = driver.probe_health(probe_spec(&home)).await.unwrap();
        assert_eq!(health.kind, agent.driver_kind());
        assert!(health.agent_name.is_some());
    }
}

#[tokio::test]
async fn form_validates_and_redacts_before_sending_typed_content() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Agy, "forms");
    let mut session = driver
        .start_session(session_spec(root.path(), "interactive"))
        .await
        .unwrap();
    let choices =
        json!([{"title":"Same","const":"a","description":"first"},{"title":"Same","const":"b"}]);
    let schema = json!({"type":"object","required":["password","count"],"properties":{
        "choice":{"type":"string","oneOf":choices,"title":"Choice","description":"Pick"},
        "count":{"type":"integer","minimum":1,"maximum":3},
        "enum":{"type":"string","enum":["red","blue"]},
        "flag":{"type":"boolean"},
        "hidden":{"type":"string","writeOnly":true},
        "meta":{"type":"string","_meta":{"secret":true}},
        "number":{"type":"number","minimum":0.5,"maximum":1.5},
        "password":{"type":"string","format":"password","minLength":2,"maxLength":4},
        "tags":{"type":"array","items":{"type":"string","enum":["red","blue","green"]},"minItems":2,"maxItems":2},
        "titled":{"type":"array","items":{"anyOf":choices}}
    }});
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id(1), schema.to_string()))
        .await
        .unwrap();
    let (id, message, items) = loop {
        if let DriverEvent::QuestionAsked {
            approval_id,
            message,
            questions,
            tool_call_id,
            is_blocking,
            ..
        } = next(&mut stream).await.unwrap()
        {
            assert!(is_blocking);
            assert_eq!(tool_call_id.as_deref(), Some("tool"));
            break (approval_id, message, questions);
        }
    };
    assert_eq!(message.as_deref(), Some("Configure"));
    assert_eq!(items[0].header.as_deref(), Some("Choice"));
    assert_eq!(items[0].question, "Pick");
    assert_eq!(items[0].required, Some(false));
    assert_eq!(items[0].constraint, None);
    assert_eq!(items[0].options[0].label, "Same (a)");
    assert_eq!(items[0].options[0].description.as_deref(), Some("first"));
    assert_eq!(items[1].required, Some(true));
    assert_eq!(
        items[1].constraint,
        Some(harn_protocol::QuestionConstraint::Integer {
            min: Some(1),
            max: Some(3),
        })
    );
    assert_eq!(
        items[6].constraint,
        Some(harn_protocol::QuestionConstraint::Number {
            min: harn_protocol::FiniteF64::try_new(0.5),
            max: harn_protocol::FiniteF64::try_new(1.5),
        })
    );
    assert_eq!(items[7].required, Some(true));
    assert_eq!(
        items[7].constraint,
        Some(harn_protocol::QuestionConstraint::Text {
            min_length: Some(2),
            max_length: Some(4),
        })
    );
    assert_eq!(
        items[8].constraint,
        Some(harn_protocol::QuestionConstraint::Selection {
            min_items: Some(2),
            max_items: Some(2),
        })
    );
    assert_eq!(items[3].options[1].label, "No");
    assert_eq!(
        items
            .iter()
            .filter(|q| q.is_secret)
            .map(|q| q.id.as_str())
            .collect::<Vec<_>>(),
        ["hidden", "meta", "password"]
    );
    assert!(items[7].allow_other && items[7].options.is_empty());
    assert!(
        items[8..]
            .iter()
            .all(|q| q.allow_multiple && !q.allow_other)
    );
    let answers:std::collections::BTreeMap<String,Vec<String>>=serde_json::from_value(json!({
        "choice":["Same (a)"],"count":["3"],"enum":["red"],"flag":["yEs"],"number":["0.5"],"password":["隐私🔐"],
        "tags":["red","blue","red"],"titled":["Same (b)","a"]
    })).unwrap();
    for (field, values) in [
        ("password", vec![]),
        ("password", vec![" "]),
        ("password", vec!["x"]),
        ("password", vec!["private-value"]),
        ("count", vec!["4"]),
        ("number", vec!["NaN"]),
        ("number", vec!["0.4"]),
        ("flag", vec!["maybe"]),
        ("tags", vec!["red"]),
        ("tags", vec!["red", "blue", "green"]),
        ("enum", vec!["orange"]),
        ("choice", vec!["Same"]),
        ("titled", vec!["other"]),
    ] {
        let mut invalid = answers.clone();
        invalid.insert(
            field.into(),
            values.into_iter().map(str::to_owned).collect(),
        );
        let error = session.answer_question(&id, invalid).await.unwrap_err();
        let err_text = error.to_string();
        assert!(matches!(error, DriverError::InvalidApproval { .. }));
        assert!(
            err_text
                .to_ascii_lowercase()
                .contains(&field.to_ascii_lowercase()),
            "expected error {err_text:?} to mention field {field:?}"
        );
        assert!(
            !err_text.contains("private-value") && !err_text.contains("隐私"),
            "error leaked submitted secret: {err_text:?}"
        );
    }
    session.answer_question(&id, answers).await.unwrap();
    let events = collect(&mut stream).await;
    assert!(
        matches!(events.first(),Some(DriverEvent::ApprovalResolved{approval_id,..}) if approval_id==&id)
    );
    assert!(
        matches!(events.last(), Some(DriverEvent::TurnFailed { failure, .. })
                if failure.message.contains("[REDACTED]") && !failure.message.contains("隐私"))
    );
    assert!(matches!(
        session.answer_question(&id, Default::default()).await,
        Err(DriverError::InvalidApproval { .. })
    ));
    session.close().await.unwrap();
    let rec = recorded(&record);
    assert_eq!(
        rec["inbound"][0]["params"]["clientCapabilities"]["elicitation"],
        json!({"form":{}})
    );
    let response = rec["inbound"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["result"]["action"] == "accept")
        .unwrap();
    assert_eq!(
        response,
        &json!({"jsonrpc":"2.0","id":"form","result":{"action":"accept","content":{
            "choice":"a","count":3,"enum":"red","flag":true,"number":0.5,"password":"隐私🔐",
            "tags":["red","blue"],"titled":["b","a"]
        }}})
    );
}

#[tokio::test]
async fn form_scopes_unsupported_schemas_confirmations_and_cancellation() {
    let root = TempDir::new().unwrap();
    let (driver, record) = mock(root.path(), AcpAgent::Qwen, "forms");
    let mut session = driver
        .start_session(session_spec(root.path(), "interactive"))
        .await
        .unwrap();
    for (i, prompt) in ["unsupported", "Accept", "Decline", "finish", "cancel"]
        .into_iter()
        .enumerate()
    {
        let id = turn_id(i as u64);
        let mut stream = session
            .send_turn(TurnRequest::new(id.clone(), prompt))
            .await
            .unwrap();
        let mut resolved = false;
        while let Some(event) = next(&mut stream).await {
            match event {
                DriverEvent::QuestionAsked {
                    approval_id,
                    questions,
                    ..
                } => {
                    assert_ne!(prompt, "unsupported");
                    assert_eq!(questions[0].header.as_deref(), Some("Check"));
                    assert_eq!(questions[0].id, "__elicitation_confirm__");
                    assert_eq!(questions[0].required, Some(true));
                    assert_eq!(questions[0].constraint, None);
                    assert_eq!(questions[0].options[0].label, "Accept");
                    match prompt {
                        "cancel" => session.cancel_turn(&id).await.unwrap(),
                        "finish" => {}
                        _ => session
                            .answer_question(
                                &approval_id,
                                [(questions[0].id.clone(), vec![prompt.into()])].into(),
                            )
                            .await
                            .unwrap(),
                    }
                }
                DriverEvent::ApprovalResolved { .. } => resolved = true,
                DriverEvent::TurnFailed { .. } => {
                    panic!("valid form requests must not fail the turn")
                }
                _ => {}
            }
        }
        assert_eq!(resolved, prompt != "unsupported");
    }
    session.close().await.unwrap();
    let rec = recorded(&record);
    let results = rec["inbound"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["id"] == "form")
        .map(|f| f["result"].clone())
        .collect::<Vec<_>>();
    let cancel = json!({"action":"cancel"});
    let decline = json!({"action":"decline"});
    assert_eq!(
        results,
        [
            cancel.clone(),
            cancel.clone(),
            cancel.clone(),
            decline.clone(),
            decline.clone(),
            decline.clone(),
            decline.clone(),
            json!({"action":"accept","content":{}}),
            decline,
            cancel.clone(),
            cancel
        ]
    );
}

#[tokio::test]
async fn interrupted_agy_reaps_cooperative_and_wedged_agents_while_qwen_continues() {
    for (agent, prompt) in [
        (AcpAgent::Agy, "test"),
        (AcpAgent::Agy, "wedged"),
        (AcpAgent::Qwen, "test"),
        (AcpAgent::Cursor, "test"),
    ] {
        let root = TempDir::new().unwrap();
        let (driver, record) = mock(root.path(), agent, "basic");
        let mut session = driver
            .start_session(session_spec(root.path(), "interactive"))
            .await
            .unwrap();
        let id = turn_id(1);
        let mut stream = session
            .send_turn(TurnRequest::new(id.clone(), prompt))
            .await
            .unwrap();
        loop {
            match next(&mut stream).await.unwrap() {
                DriverEvent::ApprovalRequested { .. } if prompt != "wedged" => break,
                DriverEvent::QuestionAsked { .. } => break,
                _ => {}
            }
        }
        session.cancel_turn(&id).await.unwrap();
        if prompt == "wedged" {
            // Stall the receiver beyond the mock's 500 ms shutdown timeout.
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        let events = collect(&mut stream).await;
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, DriverEvent::ApprovalResolved { .. }))
                .count(),
            if prompt == "wedged" { 2 } else { 1 }
        );
        assert!(events.iter().any(|event| matches!(
            event, DriverEvent::ToolCallCompleted { result, .. }
                if result.status == harn_agent::ToolCallStatus::Cancelled
        )));
        assert!(matches!(
            events.last(),
            Some(DriverEvent::TurnInterrupted { .. })
        ));
        let next = session
            .send_turn(TurnRequest::new(turn_id(2), "unknown-update"))
            .await;
        if agent == AcpAgent::Agy {
            assert!(matches!(next, Err(DriverError::SessionClosed)));
        } else {
            assert!(matches!(
                collect(&mut next.unwrap()).await.last(),
                Some(DriverEvent::TurnCompleted { .. })
            ));
        }
        session.close().await.unwrap();
        let rec = recorded(&record);
        if agent == AcpAgent::Agy {
            assert!(
                rec["inbound"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|f| f["method"] != "session/close")
            );
        }
        #[cfg(target_os = "linux")]
        assert!(!Path::new(&format!("/proc/{}", rec["pid"])).exists());
    }
}
