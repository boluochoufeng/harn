//! Synthetic Codex plan, web search, MCP, dynamic/collab/image item, and compaction translation tests.

use harn_agent::codex::CodexTranslator;
use harn_agent::{DriverEvent, ToolCallInput, ToolCallKind, ToolCallStatus};
use harn_protocol::{AgentActivity, ContextCompactionPhase, SubAgentActivityKind, TurnId};
use serde_json::json;

#[test]
fn codex_plan_updates_replace_the_turn_checklist() {
    let mut translator = CodexTranslator::new();
    let events = translator
        .feed_inbound_line(
            &json!({"method":"turn/plan/updated","params":{
        "threadId":"thread","turnId":"turn","explanation":"Check first",
        "plan":[{"step":"Inspect","status":"completed"},{"step":"Run","status":"inProgress"}]
    }}).to_string(),
        )
        .unwrap();
    let [
        DriverEvent::PlanUpdated {
            turn_id,
            steps,
            explanation,
        },
    ] = events.as_slice()
    else {
        panic!("expected a single plan snapshot");
    };
    assert_eq!(turn_id.as_str(), "turn");
    assert_eq!(explanation.as_deref(), Some("Check first"));
    assert_eq!(steps[0].status, harn_protocol::PlanStepStatus::Completed);
    assert_eq!(steps[1].status, harn_protocol::PlanStepStatus::InProgress);
    assert_eq!(steps[1].step, "Run");
}

#[test]
fn codex_web_search_variants_and_completion_refinement() {
    let mut translator = CodexTranslator::new();

    // 1. Placeholder start (`query: ""`, `action: null`) refines on completion with structured results.
    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": { "type": "webSearch", "id": "ws_1", "query": "", "action": null }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_ws").unwrap(),
            tool_call_id: "ws_1".to_owned(),
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic {
                title: "web".to_owned(),
                arguments: None,
            },
        }]
    );

    let completed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_1",
                        "query": "rust 2024 edition",
                        "action": { "type": "search", "query": "rust 2024 edition", "queries": ["rust 2024"] },
                        "results": [
                            { "title": "Rust Edition Guide", "url": "https://doc.rust-lang.org/edition-guide/", "snippet": "What's new in 2024" }
                        ]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(completed.len(), 1);
    assert!(matches!(
        &completed[0],
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind: ToolCallKind::Search,
            result,
            ..
        } if tool_call_id == "ws_1"
            && result.status == ToolCallStatus::Completed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: Some(args) })
                    if title == "rust 2024 edition"
                        && args["action"] == "search"
                        && args["query"] == "rust 2024 edition"
            )
            && result.output.as_deref() == Some("- Rust Edition Guide (https://doc.rust-lang.org/edition-guide/)\n  What's new in 2024")
    ));

    // 2. `openPage` maps to `Fetch` without emitting a duplicate start when unchanged.
    let open_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_2",
                        "query": "",
                        "action": { "type": "openPage", "url": "https://example.com/guide" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        open_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Fetch,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "https://example.com/guide"
    ));
    let open_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_2",
                        "query": "",
                        "action": { "type": "openPage", "url": "https://example.com/guide" },
                        "results": null
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(open_done.len(), 1);
    assert!(matches!(
        &open_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::Fetch,
            result,
            ..
        } if result.status == ToolCallStatus::Completed
            && result.output.is_none()
            && result.final_input.is_none()
    ));

    // 3. `findInPage`, `search` with `queries`-only, and `other` fallback.
    let find_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_3",
                        "query": "",
                        "action": { "type": "findInPage", "url": "https://example.com/docs", "pattern": "async" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        find_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "async in https://example.com/docs"
    ));

    let queries_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_4",
                        "query": "",
                        "action": { "type": "search", "query": null, "queries": ["harn", "codex"] }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        queries_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "harn, codex"
    ));

    let other_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_5",
                        "query": "fallback query",
                        "action": { "type": "other" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        other_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "fallback query"
    ));
}

#[test]
fn codex_mcp_tool_call_streams_progress_and_extracts_result_or_error() {
    let mut translator = CodexTranslator::new();

    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_1",
                        "server": "context7",
                        "tool": "query-docs",
                        "arguments": { "libraryId": "/tokio-rs/tokio" },
                        "status": "inProgress"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        started.as_slice(),
        [DriverEvent::ToolCallStarted {
            tool_call_id,
            kind: ToolCallKind::Generic,
            input: ToolCallInput::Generic { title, arguments: Some(args) },
            ..
        }] if tool_call_id == "mcp_1"
            && title == "context7/query-docs"
            && args["libraryId"] == "/tokio-rs/tokio"
    ));

    // Progress notifications emit newline-terminated output deltas and drop empty lines.
    let prog1 = translator
        .feed_inbound_line(
            &json!({
                "method": "item/mcpToolCall/progress",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "itemId": "mcp_1",
                    "message": "Resolving docs index..."
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        prog1,
        vec![DriverEvent::ToolCallOutputDelta {
            turn_id: TurnId::try_new("turn_mcp").unwrap(),
            tool_call_id: "mcp_1".to_owned(),
            delta: "Resolving docs index...\n".to_owned(),
        }]
    );

    let prog_empty = translator
        .feed_inbound_line(
            &json!({
                "method": "item/mcpToolCall/progress",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "itemId": "mcp_1",
                    "message": ""
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(prog_empty.is_empty());

    let done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_1",
                        "server": "context7",
                        "tool": "query-docs",
                        "arguments": { "libraryId": "/tokio-rs/tokio" },
                        "status": "completed",
                        "durationMs": 315,
                        "result": {
                            "content": [{ "type": "text", "text": "Use tokio::select! carefully." }],
                            "structuredContent": { "hits": 1 }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        done.as_slice(),
        [DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind: ToolCallKind::Generic,
            result,
            ..
        }] if tool_call_id == "mcp_1"
            && result.status == ToolCallStatus::Completed
            && result.final_input.is_none()
            && result.duration_ms == Some(315)
            && result.output.as_deref() == Some("Use tokio::select! carefully.")
    ));

    // Failed MCP tool (completed-only) carries `final_input` on `ToolCallCompleted` instead of a
    // synthetic start; empty content falls back to `structuredContent`.
    let failed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_err",
                        "server": "github",
                        "tool": "list_issues",
                        "arguments": {},
                        "status": "failed",
                        "error": { "message": "HTTP 503 upstream unavailable" },
                        "durationMs": 42
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(failed.len(), 1);
    assert!(matches!(
        &failed[0],
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            result,
            ..
        } if tool_call_id == "mcp_err"
            && result.status == ToolCallStatus::Failed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title == "github/list_issues"
            )
            && result.output.as_deref() == Some("HTTP 503 upstream unavailable")
            && result.duration_ms == Some(42)
    ));

    let structured_only = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_struct",
                        "server": "",
                        "tool": "ping",
                        "arguments": null,
                        "status": "completed",
                        "result": { "content": [], "structuredContent": { "ok": true } }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(structured_only.len(), 1);
    assert!(matches!(
        &structured_only[0],
        DriverEvent::ToolCallCompleted { result, .. }
            if matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: None }) if title == "ping"
            ) && result.output.as_deref().is_some_and(|out| out.contains("\"ok\": true"))
    ));
}

#[test]
fn codex_dynamic_collab_subagent_and_image_items_translate_cleanly() {
    let mut translator = CodexTranslator::new();

    // 1. `dynamicToolCall` with namespace + `contentItems` + inline `data:` URL suppression + `success: false`.
    let dyn_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "dynamicToolCall",
                        "id": "dyn_1",
                        "namespace": "calendar",
                        "tool": "create_event",
                        "arguments": { "title": "Standup" },
                        "status": "completed",
                        "success": false,
                        "contentItems": [
                            { "type": "inputText", "text": "Calendar conflict" },
                            { "type": "inputImage", "imageUrl": "https://img.example/slot.png" },
                            { "type": "inputImage", "imageUrl": "//ab例.org/x.png" },
                            { "type": "inputImage", "imageUrl": "data:image/png;base64,iVBORw0KGgoAAAANS" },
                            { "type": "inputAudio", "audioUrl": "data:audio/wav;base64,UklGRg==" },
                            { "type": "inputImage", "imageUrl": "data:;base64,AAAA" }
                        ],
                        "durationMs": 77
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(dyn_done.len(), 1);
    assert!(matches!(
        &dyn_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::Generic,
            result,
            ..
        } if result.status == ToolCallStatus::Failed
            && result.duration_ms == Some(77)
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title == "calendar/create_event"
            )
            && result.output.as_deref()
                == Some("Calendar conflict\n[image: https://img.example/slot.png]\n[image: //ab例.org/x.png]\n[image: image/png]\n[audio: audio/wav]\n[image: inline data]")
    ));

    // 2. `collabAgentToolCall` maps to `ToolCallKind::SubAgent` with humanized action name.
    let collab_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_1",
                        "tool": "spawnAgent",
                        "status": "inProgress",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_b", "thr_sub_a"],
                        "agentsStates": {},
                        "prompt": "Audit tests"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        collab_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::SubAgent,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "spawn agent"
    ));
    let collab_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_1",
                        "tool": "spawnAgent",
                        "status": "interrupted",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_b", "thr_sub_a"],
                        "agentsStates": {
                            "thr_sub_b": { "status": "completed", "message": "all green" },
                            "thr_sub_a": { "status": "interrupted", "message": null }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(collab_done.len(), 1);
    // Completion omitted `prompt`; retained start-time fields prevent overwriting/clobbering it.
    assert!(matches!(
        &collab_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::SubAgent,
            result,
            ..
        } if result.status == ToolCallStatus::Cancelled
            && result.final_input.is_none()
            && result.output.as_deref() == Some("thr_sub_a: interrupted\nthr_sub_b: completed — all green")
    ));

    // When completion adds new fields (`receiverThreadIds`) while omitting `prompt`, `final_input`
    // merges both so start-time `prompt` is preserved alongside newly discovered fields.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_merge",
                        "tool": "spawnAgent",
                        "status": "inProgress",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": [],
                        "agentsStates": {},
                        "prompt": "Check migration"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    let collab_merged = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_merge",
                        "tool": "spawnAgent",
                        "status": "completed",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_new"],
                        "agentsStates": {
                            "thr_sub_new": { "status": "completed", "message": "done" }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(collab_merged.len(), 1);
    assert!(matches!(
        &collab_merged[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::SubAgent,
            result,
            ..
        } if matches!(
            &result.final_input,
            Some(ToolCallInput::Generic { arguments: Some(args), .. })
                if args["prompt"] == "Check migration"
                    && args["receiverThreadIds"] == json!(["thr_sub_new"])
        )
    ));

    // 3. `subAgentActivity` emits neutral `AgentActivity` once per identical started+completed pair
    //    and once for completed-only lifecycle items.
    let sub_paired_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_1",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "started",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        sub_paired_start,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            activity_id: "sa_1".to_owned(),
            activity: AgentActivity::SubAgent {
                agent_path: "reviewer".to_owned(),
                agent_thread_id: Some("thr_sub_1".to_owned()),
                activity: SubAgentActivityKind::Started,
                model: Some("gpt-5.4".to_owned()),
                reasoning_effort: Some("high".to_owned()),
            },
        }]
    );
    let sub_paired_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_1",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "started",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(sub_paired_done.is_empty());

    let sub_completed_only = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_2",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "interrupted"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        sub_completed_only,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            activity_id: "sa_2".to_owned(),
            activity: AgentActivity::SubAgent {
                agent_path: "reviewer".to_owned(),
                agent_thread_id: Some("thr_sub_1".to_owned()),
                activity: SubAgentActivityKind::Interrupted,
                model: None,
                reasoning_effort: None,
            },
        }]
    );

    // 4. `imageView` maps to `ToolCallKind::Read` with path title and arguments.
    let img_view_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageView",
                        "id": "iv_1",
                        "path": "/workspace/demo-repo/screenshots/login.png"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        img_view_start,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            tool_call_id: "iv_1".to_owned(),
            kind: ToolCallKind::Read,
            input: ToolCallInput::Generic {
                title: "/workspace/demo-repo/screenshots/login.png".to_owned(),
                arguments: Some(json!({ "path": "/workspace/demo-repo/screenshots/login.png" })),
            },
        }]
    );

    // 5. `imageGeneration` uses `ToolCallKind::ImageGeneration`, omits base64 `result`, refines
    //    `savedPath`/`revisedPrompt` via `final_input`, and maps `failure`.
    let img_gen_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_1",
                        "status": "inProgress",
                        "result": ""
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        img_gen_start,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            tool_call_id: "ig_1".to_owned(),
            kind: ToolCallKind::ImageGeneration,
            input: ToolCallInput::Generic {
                title: String::new(),
                arguments: None,
            },
        }]
    );
    let img_gen_ok = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_1",
                        "status": "completed",
                        "result": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB_SECRET_BASE64_BLOB",
                        "savedPath": "/workspace/demo-repo/diagram.png",
                        "revisedPrompt": "Minimal architecture diagram"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(img_gen_ok.len(), 1);
    assert!(matches!(
        &img_gen_ok[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::ImageGeneration,
            result,
            ..
        } if result.status == ToolCallStatus::Completed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: None })
                    if title == "/workspace/demo-repo/diagram.png"
            )
            && result.output.as_deref()
                == Some("Saved to: /workspace/demo-repo/diagram.png\nPrompt: Minimal architecture diagram")
    ));

    let img_gen_fail = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_2",
                        "status": "failed",
                        "result": "",
                        "failure": { "type": "usageLimitExceeded", "limitId": "images", "resetsAt": 1_796_888_118 }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(img_gen_fail.len(), 1);
    assert!(matches!(
        &img_gen_fail[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::ImageGeneration,
            result,
            ..
        } if result.status == ToolCallStatus::Failed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title.is_empty()
            )
            && result.output.as_deref() == Some("Failed: usage limit exceeded (images)")
    ));
}

#[test]
fn codex_context_compaction_deduplicates_deprecated_thread_compacted() {
    let mut translator = CodexTranslator::new();

    // Turn 1: `contextCompaction` item emits neutral `AgentActivity` phases and deduplicates `thread/compacted`.
    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c1",
                    "item": { "type": "contextCompaction", "id": "cmp_1" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_c1").unwrap(),
            activity_id: "cmp_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Active,
            },
        }]
    );

    let completed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c1",
                    "item": { "type": "contextCompaction", "id": "cmp_1" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        completed,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_c1").unwrap(),
            activity_id: "cmp_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
        }]
    );

    let dup = translator
        .feed_inbound_line(
            &json!({
                "method": "thread/compacted",
                "params": { "threadId": "thr_1", "turnId": "turn_c1" }
            })
            .to_string(),
        )
        .unwrap();
    assert!(dup.is_empty());

    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "id": "turn_c1", "status": "completed" } }
            })
            .to_string(),
        )
        .unwrap();

    // Turn 2: standalone deprecated `thread/compacted` emits one Completed compaction activity.
    let legacy = translator
        .feed_inbound_line(
            &json!({
                "method": "thread/compacted",
                "params": { "threadId": "thr_1", "turnId": "turn_c2" }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(legacy.len(), 1);
    assert!(matches!(
        &legacy[0],
        DriverEvent::AgentActivity {
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
            ..
        }
    ));

    // Turn 3: interrupted turn marks an active compaction as Interrupted before TurnInterrupted.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c3",
                    "item": { "type": "contextCompaction", "id": "cmp_3" }
                }
            })
            .to_string(),
        )
        .unwrap();
    let interrupted = translator
        .feed_inbound_line(
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "id": "turn_c3", "status": "interrupted" } }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        interrupted,
        vec![
            DriverEvent::AgentActivity {
                turn_id: TurnId::try_new("turn_c3").unwrap(),
                activity_id: "cmp_3".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Interrupted,
                },
            },
            DriverEvent::TurnInterrupted {
                turn_id: TurnId::try_new("turn_c3").unwrap(),
                duration_ms: None,
            },
        ]
    );
}
