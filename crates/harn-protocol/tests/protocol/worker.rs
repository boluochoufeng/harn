//! Exercises worker identity, tagged states and canonical event storage.

use harn_protocol::{
    ClientKind, EventPayload, SystemHelloParams, ThreadRole, WorkerBatchChangedNotification,
    WorkerBatchId, WorkerDispatchParams, WorkerRunId, WorkerTaskTarget,
};
use serde_json::json;

use super::common::assert_json_round_trip;

#[test]
fn worker_roles_and_targets_reject_invalid_states() {
    assert!(WorkerBatchId::try_new(" ").is_err());
    assert!(WorkerRunId::try_new("bad\nid").is_err());
    let root = ThreadRole::default();
    assert!(root.can_dispatch_workers(1));
    assert!(!root.is_worker());
    let role: ThreadRole =
        serde_json::from_value(json!({"kind":"worker","dispatch_depth":1})).unwrap();
    assert!(role.is_worker());
    assert!(!role.can_dispatch_workers(1));
    assert_json_round_trip(&role);
    assert!(
        serde_json::from_value::<ThreadRole>(json!({"kind":"worker","dispatch_depth":0})).is_err()
    );
    assert!(
        serde_json::from_value::<WorkerTaskTarget>(json!({
            "target":"existing_worker","provider_instance_id":"wrong_target"
        }))
        .is_err()
    );
    let hello: SystemHelloParams = serde_json::from_value(json!({
        "client_kind":"worker_bridge","bootstrap_token":"token","protocol_version":1
    }))
    .unwrap();
    assert_eq!(hello.client_kind, ClientKind::WorkerBridge);
    assert_json_round_trip(&hello);
    let dispatch: WorkerDispatchParams = serde_json::from_value(json!({
        "parent_thread_id":"parent","wake_mode":"auto","tasks":[
            {"target":{"target":"new_thread","workspace":{"mode":"inherit"},"provider_instance_id":"account"},"brief":"review"},
            {"target":{"target":"existing_worker","worker_thread_id":"child"},"brief":"verify","paths":["src"]}
        ]
    })).unwrap();
    assert_json_round_trip(&dispatch);
    assert_eq!(
        serde_json::to_value(&dispatch).unwrap()["tasks"][0],
        json!({
            "target": {"target": "new_thread","workspace":{"mode":"inherit"}, "provider_instance_id": "account"},
            "brief": "review",
            "paths": []
        })
    );
}

#[test]
fn worker_events_and_settled_projection_preserve_child_turn() {
    let provider = json!({"instance_id":null,"driver_kind":"codex","label":"account"});
    let run = json!({"run_id":"run","worker_thread_id":"child","child_turn_id":"turn",
        "workspace":{"mode":"inherit"},"write_access":"read_only","provider":provider,"brief_preview":"review"});
    for (kind, payload) in [
        (
            "worker_dispatched",
            json!({"batch_id":"batch","wake_mode":"auto","runs":[run]}),
        ),
        (
            "worker_brief",
            json!({"batch_id":"batch","run_id":"run","parent_thread_id":"parent",
            "brief":"review","paths":[],"workspace":{"mode":"inherit"},"write_access":"read_only"}),
        ),
        (
            "worker_wake",
            json!({"runs":[{"batch_id":"batch","run_id":"run","worker_thread_id":"child",
            "child_turn_id":"turn","outcome_kind":"completed","summary":"done","workspace":{"mode":"inherit"},"changes":{"kind":"not_tracked"}}]}),
        ),
    ] {
        let event =
            EventPayload::from_kind_and_json(kind.parse().unwrap(), &payload.to_string()).unwrap();
        assert_json_round_trip(&event);
        let (stored_kind, stored) = event.to_kind_and_json().unwrap();
        assert_eq!(stored_kind.as_str(), kind);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).unwrap(),
            payload
        );
    }
    let projection = json!({"parent_thread_id":"parent","workspace_id":"ws","batch":{
        "parent_thread_id":"parent","workspace_id":"ws","batch_id":"batch","origin":{"kind":"explicit"},
        "wake_mode":"manual","created_at_ms":1,"runs":[{"run_id":"run","worker_thread_id":null,"workspace":{"mode":"inherit"},"write_access":"read_only",
        "provider":provider,"child_turn_id":"turn","brief":"review","created_at_ms":1,
        "status":{"state":"settled","settled_at_ms":2,"outcome":{"kind":"completed","changes":{"kind":"not_tracked"},
        "summary":{"kind":"empty_after_denial","denied_tool_count":1},"usage":{"input_tokens":2,"output_tokens":0}},
        "delivery":{"state":"uncertain_delivery","parent_turn_id":"attempt"}}}]
    }});
    let notification: WorkerBatchChangedNotification =
        serde_json::from_value(projection.clone()).unwrap();
    assert_eq!(serde_json::to_value(notification).unwrap(), projection);
}
