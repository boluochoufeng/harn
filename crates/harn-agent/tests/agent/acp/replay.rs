//! Typed ACP transcript decoding and playback through the same live driver used by harnd.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema as acp;
use harn_agent::acp::AcpAgent;
use harn_agent::{AgentDriver, DriverEvent, ToolCallKind, ToolCallStatus, TurnRequest};
use harn_protocol::{ApprovalDecision, ApprovalOptionKind, ReasoningEffortCatalog, UsageScope};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::support::acp as support;
use support::{collect, mock_driver, next, probe_spec, session_spec, turn_id};

struct Transcript {
    path: PathBuf,
    frames: Vec<Value>,
    prompts: Vec<String>,
    thoughts: String,
    messages: String,
    tools: Vec<String>,
}

fn decode<T: DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone())
        .expect("captured ACP frame must decode into its schema type")
}

impl Transcript {
    fn read(name: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let frames: Vec<Value> = std::fs::read_to_string(&path)
            .expect("fixture file is present")
            .lines()
            .map(|line| serde_json::from_str(line).expect("fixture line contains JSON"))
            .collect();
        let mut transcript = Self {
            path,
            frames,
            prompts: Vec::new(),
            thoughts: String::new(),
            messages: String::new(),
            tools: Vec::new(),
        };
        let mut client_requests = BTreeMap::new();
        let mut server_requests = BTreeMap::new();
        for entry in &transcript.frames {
            let frame = &entry["frame"];
            assert_eq!(frame["jsonrpc"], "2.0");
            let client = entry["direction"] == "client_to_server";
            let params = &frame["params"];
            if let Some(method) = frame["method"].as_str() {
                if let Some(id) = frame.get("id") {
                    let requests = if client {
                        &mut client_requests
                    } else {
                        &mut server_requests
                    };
                    requests.insert(decode::<acp::RequestId>(id), method);
                }
                match method {
                    "initialize" => {
                        let _: acp::InitializeRequest = decode(params);
                    }
                    "session/new" => {
                        let _: acp::NewSessionRequest = decode(params);
                    }
                    "session/set_mode" => {
                        let _: acp::SetSessionModeRequest = decode(params);
                    }
                    "session/prompt" => {
                        let prompt: acp::PromptRequest = decode(params);
                        let acp::ContentBlock::Text(text) = &prompt.prompt[0] else {
                            panic!("fixture prompt is text")
                        };
                        transcript.prompts.push(text.text.clone());
                    }
                    "session/cancel" => {
                        let _: acp::CancelNotification = decode(params);
                    }
                    "session/request_permission" => {
                        let _: acp::RequestPermissionRequest = decode(params);
                    }
                    "session/update" => {
                        let update: acp::SessionNotification = decode(params);
                        match update.update {
                            acp::SessionUpdate::AgentThoughtChunk(chunk) => {
                                let acp::ContentBlock::Text(text) = chunk.content else {
                                    panic!("fixture thought is text")
                                };
                                transcript.thoughts.push_str(&text.text);
                            }
                            acp::SessionUpdate::AgentMessageChunk(chunk) => {
                                let acp::ContentBlock::Text(text) = chunk.content else {
                                    panic!("fixture message is text")
                                };
                                transcript.messages.push_str(&text.text);
                            }
                            acp::SessionUpdate::ToolCall(call) => {
                                transcript.tools.push(call.tool_call_id.to_string());
                            }
                            _ => {}
                        }
                    }
                    _ => panic!("unrecognized fixture method {method}"),
                }
            } else {
                let requests = if client {
                    &mut server_requests
                } else {
                    &mut client_requests
                };
                let response: acp::Response<Value> = decode(frame);
                let acp::Response::Result { id, result } = response else {
                    panic!("fixture RPC response succeeds")
                };
                match requests
                    .remove(&id)
                    .expect("fixture response corresponds to a request")
                {
                    "initialize" => {
                        let _: acp::InitializeResponse = decode(&result);
                    }
                    "session/new" => {
                        let _: acp::NewSessionResponse = decode(&result);
                    }
                    "session/set_mode" => {
                        let _: acp::SetSessionModeResponse = decode(&result);
                    }
                    "session/prompt" => {
                        let _: acp::PromptResponse = decode(&result);
                    }
                    "session/request_permission" => {
                        let _: acp::RequestPermissionResponse = decode(&result);
                    }
                    method => panic!("unrecognized fixture response {method}"),
                }
            }
        }
        assert!(client_requests.is_empty());
        assert!(server_requests.is_empty());
        transcript
    }

    async fn replay(&self, home: &Path, agent: AcpAgent, mode: &str) -> Vec<DriverEvent> {
        let driver = mock_driver(
            agent,
            vec!["--fixture".into(), self.path.to_string_lossy().into_owned()],
        );
        let health = driver
            .probe_health(probe_spec(home))
            .await
            .expect("fixture initialization and session probe succeed");
        assert_eq!(health.kind, agent.driver_kind());
        let expected = match agent {
            AcpAgent::Agy => (
                Some(if self.path.ends_with("acp_agy_1_5_31_subagent.ndjson") {
                    "1.5.31"
                } else {
                    "1.5.23"
                }),
                8,
                vec!["default", "accept-edits", "auto", "plan"],
                Some("auto"),
            ),
            AcpAgent::Qwen => (
                Some("1.0.0-preview.2"),
                1,
                vec!["default", "acceptEdits", "auto", "dontAsk", "yolo"],
                Some("auto"),
            ),
            AcpAgent::Cursor => (None, 56, vec!["agent", "plan", "ask"], Some("agent")),
            _ => panic!("unknown fixture agent"),
        };
        assert_eq!(health.cli_version.as_deref(), expected.0);
        assert_eq!(health.models.len(), expected.1);
        assert_eq!(health.models.iter().filter(|m| m.is_default).count(), 1);
        assert_eq!(
            health
                .allowed_permission_modes
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            expected.2
        );
        assert_eq!(health.default_permission_mode.as_deref(), expected.3);
        if agent == AcpAgent::Agy {
            let selected = health
                .models
                .iter()
                .find(|model| model.is_default)
                .expect("Agy fixture selects a default model");
            let ReasoningEffortCatalog::Supported { options, default } =
                &selected.reasoning_efforts
            else {
                panic!("Agy fixture advertises efforts")
            };
            assert_eq!(
                options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
                ["low", "medium", "high", "xhigh"]
            );
            assert_eq!(options[3].label.as_deref(), Some("Extra"));
            assert_eq!(default.as_deref(), Some("high"));
            assert!(
                health
                    .models
                    .iter()
                    .filter(|model| !model.is_default)
                    .all(|model| model.reasoning_efforts
                        == ReasoningEffortCatalog::RequiresModelProbe)
            );
        }
        if agent == AcpAgent::Cursor {
            assert_eq!(health.agent_name.as_deref(), Some("Cursor Agent"));
            assert!(
                health
                    .models
                    .iter()
                    .any(|model| model.id == "grok-4.6[effort=high,fast=true]" && model.is_default)
            );
        }
        let mut session = driver
            .start_session(session_spec(
                home.parent()
                    .expect("isolated home sits under fixture workspace"),
                mode,
            ))
            .await
            .expect("fixture session startup succeeds");
        let mut events = Vec::new();
        let mut approval_count = 0;
        for (index, prompt) in self.prompts.iter().enumerate() {
            let id = turn_id(index as u64 + 1);
            let mut stream = session
                .send_turn(TurnRequest::new(id.clone(), prompt.clone()))
                .await
                .expect("replay prompt accepted");
            if index == 1 {
                session
                    .cancel_turn(&id)
                    .await
                    .expect("second fixture turn supports cancellation");
            }
            while let Some(event) = next(&mut stream).await {
                if let DriverEvent::ApprovalRequested {
                    approval_id,
                    options,
                    ..
                } = &event
                {
                    approval_count += 1;
                    if agent == AcpAgent::Qwen {
                        assert_eq!(options[0].label, "Always allow \"python3\"");
                        assert_eq!(options[0].kind, ApprovalOptionKind::AllowAlways);
                        assert_eq!(options[0].option_id, "proceed_always_and_save");
                    }
                    let decision = match (
                        agent,
                        self.path
                            .file_name()
                            .expect("fixture path names a file")
                            .to_str()
                            .expect("fixture filename is UTF-8"),
                        approval_count,
                    ) {
                        (AcpAgent::Agy, "acp_agy_deny.ndjson", _) | (AcpAgent::Qwen, _, 1) => {
                            ApprovalDecision::Deny { reason: None }
                        }
                        _ => ApprovalDecision::AllowOnce,
                    };
                    session
                        .resolve_approval(approval_id, decision)
                        .await
                        .expect("fixture permission outcome is valid");
                }
                events.push(event);
            }
            if index == 0 {
                assert!(
                    matches!(events.last(), Some(DriverEvent::TurnCompleted { .. })),
                    "{events:?}"
                );
            } else {
                assert!(matches!(
                    events.last(),
                    Some(DriverEvent::TurnInterrupted { .. })
                ));
            }
            assert!(collect(&mut stream).await.is_empty());
        }
        session
            .close()
            .await
            .expect("fixture process shuts down cleanly");
        let thoughts: String = events
            .iter()
            .filter_map(|event| match event {
                DriverEvent::ReasoningCompleted { summary_parts, .. } => {
                    Some(summary_parts.concat())
                }
                _ => None,
            })
            .collect();
        assert_eq!(thoughts, self.thoughts);
        let messages: String = events
            .iter()
            .filter_map(|event| match event {
                DriverEvent::AssistantMessageCompleted { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(messages, self.messages);
        let thoughts_delta: String = events
            .iter()
            .filter_map(|event| match event {
                DriverEvent::ReasoningDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thoughts_delta, self.thoughts);
        let message_delta: String = events
            .iter()
            .filter_map(|event| match event {
                DriverEvent::AssistantMessageDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(message_delta, self.messages);
        let starts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                DriverEvent::ToolCallStarted { tool_call_id, .. } => Some(tool_call_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, self.tools);
        events
    }
}

async fn fixture(name: &str, agent: AcpAgent, mode: &str, frames: usize) -> Vec<DriverEvent> {
    let transcript = Transcript::read(name);
    assert_eq!(transcript.frames.len(), frames);
    let root = tempfile::tempdir().expect("fixture workspace temp dir is available");
    let home = root.path().join("home");
    std::fs::create_dir(&home).expect("fixture isolated home is created");
    transcript.replay(&home, agent, mode).await
}

fn completions(events: &[DriverEvent]) -> Vec<(ToolCallKind, ToolCallStatus, Option<i32>)> {
    events
        .iter()
        .filter_map(|event| match event {
            DriverEvent::ToolCallCompleted { kind, result, .. } => {
                Some((*kind, result.status, result.exit_code))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn agy_allow_turn_and_cancel_replay() {
    let events = fixture("acp_agy_turn.ndjson", AcpAgent::Agy, "default", 25).await;
    for event in &events {
        match event {
            DriverEvent::ApprovalRequested { auto_review, .. } => assert!(auto_review.is_none()),
            DriverEvent::ToolCallCompleted { result, .. } => assert!(result.auto_review.is_none()),
            _ => {}
        }
    }
    assert_eq!(
        completions(&events),
        vec![
            (ToolCallKind::Read, ToolCallStatus::Completed, None),
            (
                ToolCallKind::CommandExecution,
                ToolCallStatus::Completed,
                Some(0)
            ),
        ]
    );
    let usage: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DriverEvent::UsageReported { usage, .. } => Some(usage),
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 4);
    assert_eq!(usage[0].context_used_tokens, Some(0));
    assert_eq!(usage[1].context_used_tokens, Some(10884));
    assert_eq!(usage[2].context_used_tokens, Some(11168));
    assert_eq!(usage[3].input_tokens, Some(13137 + 8634));
    assert_eq!(usage[3].output_tokens, Some(281));
    assert_eq!(usage[3].reasoning_output_tokens, Some(132));
    assert_eq!(usage[3].cached_input_tokens, Some(8634));
    assert_eq!(usage[3].scope, UsageScope::Incremental);
}

#[tokio::test]
async fn agy_deny_ends_turn_without_assistant_text() {
    let events = fixture("acp_agy_deny.ndjson", AcpAgent::Agy, "default", 20).await;
    assert_eq!(
        completions(&events),
        vec![
            (ToolCallKind::Read, ToolCallStatus::Completed, None),
            (
                ToolCallKind::CommandExecution,
                ToolCallStatus::Declined,
                None
            ),
        ]
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DriverEvent::AssistantMessageDelta { .. }))
    );
}

#[tokio::test]
async fn qwen_explicit_mode_parallel_tools_and_zero_usage() {
    let events = fixture("acp_qwen_turn.ndjson", AcpAgent::Qwen, "default", 101).await;
    assert_eq!(
        completions(&events),
        vec![
            (ToolCallKind::Read, ToolCallStatus::Completed, None),
            (
                ToolCallKind::CommandExecution,
                ToolCallStatus::Declined,
                None
            ),
            (
                ToolCallKind::CommandExecution,
                ToolCallStatus::Completed,
                None
            ),
        ]
    );
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DriverEvent::ApprovalRequested { approval_id, .. } => Some(approval_id),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let usage = events
        .iter()
        .find_map(|event| match event {
            DriverEvent::UsageReported { usage, .. } => Some(usage),
            _ => None,
        })
        .unwrap();
    assert_eq!(usage.input_tokens, Some(0));
    assert_eq!(usage.output_tokens, Some(0));
    assert_eq!(usage.total_tokens, Some(0));
    assert_eq!(usage.reasoning_output_tokens, None);
    assert_eq!(usage.context_window_tokens, None);
}

#[tokio::test]
async fn cursor_missing_identity_usage_and_newline_tool_ids() {
    let events = fixture("acp_cursor_turn.ndjson", AcpAgent::Cursor, "agent", 57).await;
    assert_eq!(
        completions(&events),
        vec![
            (ToolCallKind::Read, ToolCallStatus::Completed, None),
            (
                ToolCallKind::CommandExecution,
                ToolCallStatus::Completed,
                Some(0)
            ),
        ]
    );
    assert!(events.iter().all(|event| match event {
        DriverEvent::ToolCallStarted { tool_call_id, .. }
        | DriverEvent::ToolCallCompleted { tool_call_id, .. }
        | DriverEvent::ToolCallOutputDelta { tool_call_id, .. } => tool_call_id.contains('\n'),
        _ => !matches!(event, DriverEvent::UsageReported { .. }),
    }));
}

#[tokio::test]
async fn agy_subagent_replay_closes_each_model_step_before_usage() {
    let events = fixture(
        "acp_agy_1_5_31_subagent.ndjson",
        AcpAgent::Agy,
        "default",
        25,
    )
    .await;
    assert!(events.iter().any(|event|matches!(event,DriverEvent::ToolCallStarted {kind:ToolCallKind::SubAgent,input:harn_agent::ToolCallInput::Generic {title,..},..} if title=="File Reader")));
    assert_eq!(
        completions(&events),
        [(ToolCallKind::SubAgent, ToolCallStatus::Completed, None)]
    );
    let mut messages = Vec::new();
    for (i, event) in events.iter().enumerate() {
        if let DriverEvent::AssistantMessageCompleted { item_id, text, .. } = event {
            assert!(matches!(events[i + 1], DriverEvent::UsageReported { .. }));
            messages.push((item_id, text, i));
        }
    }
    assert_eq!(messages.len(), 2);
    assert_ne!(messages[0].0, messages[1].0);
    assert!(messages[0].1.contains("waiting for its response"));
    assert!(messages[1].1.contains("读取结果"));
    let reasoning = events
        .iter()
        .rposition(|e| matches!(e, DriverEvent::ReasoningCompleted { .. }))
        .unwrap();
    assert!(messages[0].2 < reasoning && reasoning < messages[1].2);
    assert!(
        matches!(&events[reasoning],DriverEvent::ReasoningCompleted{item_id,..} if item_id!=messages[1].0)
    );
    assert!(matches!(
        events.last(),
        Some(DriverEvent::TurnCompleted { .. })
    ));
}
