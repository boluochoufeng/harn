//! Stateless error mappers, DTO converters, path validators, and driver-event payload translators.

use std::fs;
use std::path::{Path, PathBuf};

use harn_agent::{DriverError, DriverEvent, EventStream, TurnFailure, TurnFailureKind};

use harn_protocol::{
    AgentActivityEvent, AssistantMessageEvent, ErrorEvent, EventPayload, PlanUpdatedEvent, Project,
    ProviderInstance, QueuedMessage, ReasoningEvent, RpcErrorKind, RpcErrorObject, StreamDelta,
    Thread, ThreadEvent, ToolCallEvent, ToolResultEvent, UserMessageEvent, Workspace,
};
use harn_store::{
    ProjectRecord, ProviderInstanceRecord, StoreError, StoredEvent, ThreadRecord, WorkspaceRecord,
};

/// Maps a persistent [`StoreError`] to a §4.4 structured JSON-RPC error object.
#[must_use]
pub fn map_store_error(err: &StoreError) -> RpcErrorObject {
    match err {
        StoreError::NotFound { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::NotFound, err.to_string())
        }
        StoreError::AnnotationConflict { annotation_ids } => RpcErrorObject::from_kind(
            RpcErrorKind::AnnotationConflict {
                annotation_ids: annotation_ids.clone(),
            },
            err.to_string(),
        ),
        StoreError::InvalidStateTransition { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, err.to_string())
        }
        _ => RpcErrorObject::internal_error(err.to_string()),
    }
}

/// Maps a [`DriverError`] into a §4.4 structured JSON-RPC error object.
#[must_use]
pub fn map_driver_error(err: &DriverError) -> RpcErrorObject {
    match err {
        DriverError::CliNotInstalled { install_hint, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::DriverUnavailable {
                install_hint: install_hint.clone(),
            },
            err.to_string(),
        ),
        DriverError::Unauthenticated { guidance, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::AuthenticationRequired {
                guidance: guidance.clone(),
            },
            err.to_string(),
        ),
        DriverError::RateLimited { reset_at_ms, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::RateLimited {
                reset_at_ms: *reset_at_ms,
            },
            err.to_string(),
        ),
        DriverError::InvalidApproval { .. } | DriverError::UnknownTurn { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, err.to_string())
        }
        DriverError::UnsupportedPermissionMode { .. } => {
            RpcErrorObject::invalid_params(err.to_string())
        }
        _ => RpcErrorObject::internal_error(err.to_string()),
    }
}

pub(crate) fn map_create_error(err: &StoreError, entity: &'static str) -> RpcErrorObject {
    match err {
        StoreError::ConstraintViolation { message } => {
            RpcErrorObject::invalid_params(format!("cannot create {entity}: {message}"))
        }
        other => map_store_error(other),
    }
}

pub(super) fn classify_driver_error_code(err: &DriverError) -> (&'static str, Option<i64>) {
    match err {
        DriverError::Unauthenticated { .. } => ("authentication_required", None),
        DriverError::CliNotInstalled { .. } => ("driver_unavailable", None),
        DriverError::RateLimited { reset_at_ms, .. } => ("rate_limited", *reset_at_ms),
        DriverError::ContextWindowExceeded { .. } => ("context_window_exceeded", None),
        DriverError::SessionClosed => ("driver_crashed", None),
        _ => ("driver_error", None),
    }
}

pub(super) fn classify_turn_failure(failure: &TurnFailure) -> (String, Option<i64>) {
    match &failure.kind {
        TurnFailureKind::RateLimited { reset_at_ms } => ("rate_limited".to_owned(), *reset_at_ms),
        TurnFailureKind::Unauthorized { .. } => ("authentication_required".to_owned(), None),
        TurnFailureKind::ContextWindowExceeded => ("context_window_exceeded".to_owned(), None),
        TurnFailureKind::ServerOverloaded => ("server_overloaded".to_owned(), None),
        TurnFailureKind::SandboxError => ("sandbox_error".to_owned(), None),
        TurnFailureKind::ConnectionFailed { .. } => ("connection_failed".to_owned(), None),
        TurnFailureKind::Other { raw_code } => (
            raw_code
                .clone()
                .filter(|code| !code.trim().is_empty())
                .unwrap_or_else(|| "driver_error".to_owned()),
            None,
        ),
        _ => ("driver_error".to_owned(), None),
    }
}

pub(super) async fn next_stream_item(
    stream: &mut EventStream,
) -> Option<Result<DriverEvent, DriverError>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

pub(crate) fn validate_existing_directory(
    raw: &str,
    field: &'static str,
) -> Result<PathBuf, RpcErrorObject> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must not be empty"
        )));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must be an absolute path: {trimmed}"
        )));
    }
    let meta = fs::metadata(path).map_err(|err| {
        RpcErrorObject::invalid_params(format!("{field} is not accessible ({trimmed}): {err}"))
    })?;
    if !meta.is_dir() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must be an existing directory: {trimmed}"
        )));
    }
    fs::canonicalize(path).map_err(|err| {
        RpcErrorObject::invalid_params(format!("failed to canonicalize {field} ({trimmed}): {err}"))
    })
}

pub(crate) fn path_to_utf8(path: &Path, field: &'static str) -> Result<String, RpcErrorObject> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| RpcErrorObject::invalid_params(format!("{field} must be valid UTF-8")))
}

pub(crate) fn resolve_optional_label(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn project_to_dto(record: ProjectRecord) -> Project {
    Project {
        id: record.id,
        environment_id: record.environment_id,
        name: record.name,
        root_path: record.root_path,
        root_workspace_id: record.root_workspace_id,
        default_base_ref: record.default_base_ref,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

pub(crate) fn workspace_to_dto(record: WorkspaceRecord) -> Workspace {
    Workspace {
        id: record.id,
        project_id: record.project_id,
        parent_workspace_id: record.parent_workspace_id,
        name: record.name,
        vcs_kind: record.vcs_kind,
        path: record.path,
        branch_or_change: record.branch_or_change,
        base_ref: record.base_ref,
        preview_port: record.preview_port,
        memory_limit_mb: record.memory_limit_mb,
        sort_order: record.sort_order,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

/// Resolves the private credential directory for managed accounts.
pub(super) fn managed_home(
    homes: &harn_ledger::AccountHomes,
    record: &ProviderInstanceRecord,
) -> Option<PathBuf> {
    (record.isolation == harn_protocol::HomeIsolation::Managed).then(|| {
        homes
            .resolve_home_dir(&record.id)
            .expect("daemon-generated account IDs are safe path segments")
    })
}

/// Materializes account isolation using the current daemon data directory.
pub(super) fn provider_to_dto(
    record: ProviderInstanceRecord,
    homes: &harn_ledger::AccountHomes,
) -> ProviderInstance {
    use harn_protocol::{ProviderIsolation, ProviderSettings};
    let isolation = match managed_home(homes, &record) {
        Some(home) => ProviderIsolation::Managed {
            home_dir: home.display().to_string(),
        },
        None => ProviderIsolation::HostDefault,
    };
    ProviderInstance {
        id: record.id,
        driver_kind: record.driver_kind,
        isolation,
        settings: ProviderSettings {
            label: record.label,
            system_prompt: record.system_prompt,
            worker_access: record.worker_access,
        },
        revision: record.revision,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

/// Includes the materialized account in revision conflicts and reports duplicate labels.
pub(super) fn map_provider_error(
    err: &StoreError,
    homes: &harn_ledger::AccountHomes,
) -> RpcErrorObject {
    match err {
        StoreError::ProviderConflict { current } => RpcErrorObject::from_kind(
            RpcErrorKind::ProviderConflict {
                current: Box::new(provider_to_dto((**current).clone(), homes)),
            },
            err.to_string(),
        ),
        StoreError::ConstraintViolation { .. } => RpcErrorObject::invalid_params(
            "an account with that label already exists for this driver",
        ),
        _ => map_store_error(err),
    }
}

pub(super) fn thread_to_dto(record: ThreadRecord) -> Thread {
    Thread {
        role: record.role,
        hold_auto_wake: record.hold_auto_wake,
        id: record.id,
        workspace_id: record.workspace_id,
        parent_thread_id: record.parent_thread_id,
        provider_instance_id: record.provider_instance_id,
        model_id: record.model_id,
        permission_mode: record.permission_mode,
        provider_session_id: record.provider_session_id,
        title: record.title,
        status: record.status,
        total_input_tokens: record.total_input_tokens,
        total_output_tokens: record.total_output_tokens,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

pub(crate) fn stored_event_to_dto(record: StoredEvent) -> ThreadEvent {
    ThreadEvent {
        seq: record.seq,
        thread_id: record.thread_id,
        turn_id: record.turn_id,
        payload: record.payload,
        created_at_ms: record.created_at_ms,
    }
}

pub(super) fn user_message_payload(
    message: &QueuedMessage,
    client_request_id: Option<harn_protocol::ClientRequestId>,
) -> EventPayload {
    EventPayload::UserMessage(UserMessageEvent {
        client_request_id,
        text: message.text.clone(),
        context: message.context.clone(),
    })
}

/// Routes incremental output exclusively to live subscribers.
pub(super) fn map_stream_delta_driver_event(event: &DriverEvent) -> Option<StreamDelta> {
    match event {
        DriverEvent::AssistantMessageDelta {
            item_id,
            delta,
            phase,
            ..
        } => Some(StreamDelta::AssistantMessage {
            item_id: item_id.clone(),
            delta: delta.clone(),
            phase: *phase,
        }),
        DriverEvent::ReasoningDelta {
            item_id,
            summary_index,
            delta,
            ..
        } => Some(StreamDelta::Reasoning {
            item_id: item_id.clone(),
            summary_index: *summary_index,
            delta: delta.clone(),
        }),
        DriverEvent::ToolCallOutputDelta {
            tool_call_id,
            delta,
            ..
        } => Some(StreamDelta::ToolOutput {
            tool_call_id: tool_call_id.clone(),
            delta: delta.clone(),
        }),
        _ => None,
    }
}

/// Converts immutable content milestones to canonical events.
pub(super) fn map_durable_content_driver_event(event: &DriverEvent) -> Option<EventPayload> {
    match event {
        DriverEvent::PlanUpdated {
            steps, explanation, ..
        } => Some(EventPayload::PlanUpdated(PlanUpdatedEvent {
            steps: steps.clone(),
            explanation: explanation.clone(),
        })),
        DriverEvent::AssistantMessageCompleted {
            item_id,
            text,
            phase,
            ..
        } => Some(EventPayload::AssistantMessage(AssistantMessageEvent {
            incomplete: false,
            item_id: item_id.clone(),
            text: text.clone(),
            phase: *phase,
        })),
        DriverEvent::ReasoningCompleted {
            item_id,
            summary_parts,
            ..
        } => Some(EventPayload::Reasoning(ReasoningEvent {
            item_id: item_id.clone(),
            summary_parts: summary_parts.clone(),
            duration_ms: None,
        })),
        DriverEvent::ToolCallStarted {
            tool_call_id,
            kind,
            input,
            ..
        } => Some(EventPayload::ToolCall(ToolCallEvent {
            tool_call_id: tool_call_id.clone(),
            kind: *kind,
            input: input.clone(),
        })),
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind,
            result,
            ..
        } => Some(EventPayload::ToolResult(ToolResultEvent {
            tool_call_id: tool_call_id.clone(),
            kind: *kind,
            status: result.status,
            output: result.output.clone(),
            exit_code: result.exit_code,
            duration_ms: result.duration_ms,
            file_changes: result.file_changes.clone(),
            input: result.final_input.clone().map(Box::new),
            auto_review: result.auto_review.clone().map(Box::new),
        })),
        DriverEvent::AgentActivity {
            activity_id,
            activity,
            ..
        } => Some(EventPayload::AgentActivity(AgentActivityEvent {
            activity_id: activity_id.clone(),
            activity: activity.clone(),
        })),
        DriverEvent::TransientError {
            message,
            additional_details,
            ..
        } => Some(EventPayload::Error(ErrorEvent {
            auth_guidance: None,
            code: "transient_error".to_owned(),
            message: message.clone(),
            transient: true,
            additional_details: additional_details.clone(),
            reset_at_ms: None,
            limit_mb: None,
            install_hint: None,
        })),
        _ => None,
    }
}

pub(super) fn cap_thread_events_by_budget(
    rows: Vec<StoredEvent>,
    max_bytes: usize,
) -> Result<Vec<ThreadEvent>, RpcErrorObject> {
    let mut events = Vec::with_capacity(rows.len());
    let mut total_bytes: usize = 0;

    for row in rows {
        let dto = stored_event_to_dto(row);
        let encoded_len = serde_json::to_vec(&dto)
            .map_err(|err| {
                RpcErrorObject::internal_error(format!(
                    "failed to encode thread event {}: {err}",
                    dto.seq
                ))
            })?
            .len();
        let entry_bytes = encoded_len.saturating_add(1);

        if events.is_empty() && entry_bytes > max_bytes {
            return Err(RpcErrorObject::internal_error(format!(
                "thread event seq {} exceeds maximum thread.events response budget ({encoded_len} > {max_bytes} bytes)",
                dto.seq
            )));
        }
        if !events.is_empty() && total_bytes.saturating_add(entry_bytes) > max_bytes {
            break;
        }

        total_bytes = total_bytes.saturating_add(entry_bytes);
        events.push(dto);
    }

    Ok(events)
}

#[cfg(test)]
mod tests {
    use harn_agent::DriverError;
    use harn_protocol::{
        DriverKind, EventSeq, RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR,
        RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_NOT_FOUND,
        RPC_CODE_RATE_LIMITED, RpcErrorKind, ThreadId,
    };
    use harn_store::StoreError;

    use super::*;

    fn make_stored_event(seq: i64, text: &str) -> StoredEvent {
        StoredEvent {
            seq: EventSeq::new(seq),
            thread_id: ThreadId::try_new("thr_budget_1").unwrap(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: text.to_owned(),
                context: None,
            }),
            created_at_ms: 1_000 + seq,
        }
    }

    #[test]
    fn thread_events_budget_truncates_page_cleanly_so_caller_can_continue() {
        let rows = vec![
            make_stored_event(1, &"a".repeat(80)),
            make_stored_event(2, &"b".repeat(80)),
            make_stored_event(3, &"c".repeat(80)),
        ];
        // Each serialized ThreadEvent is ~180 bytes; a 400-byte budget fits 2 events and stops before #3.
        let page1 = cap_thread_events_by_budget(rows.clone(), 400).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].seq, EventSeq::new(1));
        assert_eq!(page1[1].seq, EventSeq::new(2));

        // Continuing after seq 2 delivers the remaining event.
        let page2 = cap_thread_events_by_budget(rows[2..].to_vec(), 400).unwrap();
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].seq, EventSeq::new(3));
    }

    #[test]
    fn thread_events_budget_errors_when_single_event_exceeds_budget() {
        let rows = vec![make_stored_event(7, &"x".repeat(512))];
        let err = cap_thread_events_by_budget(rows, 200).unwrap_err();
        assert_eq!(err.code, RPC_CODE_INTERNAL_ERROR);
        assert!(err.message.contains("seq 7"));
    }

    #[test]
    fn maps_store_errors_to_structured_rpc_codes() {
        let not_found = StoreError::NotFound {
            entity: "thread",
            id: "thr_missing".to_owned(),
        };
        let mapped_not_found = map_store_error(&not_found);
        assert_eq!(mapped_not_found.code, RPC_CODE_NOT_FOUND);
        assert_eq!(mapped_not_found.kind(), Some(&RpcErrorKind::NotFound));

        let invalid_transition = StoreError::InvalidStateTransition {
            entity: "thread",
            id: "thr_1".to_owned(),
            reason: "already running".to_owned(),
        };
        let mapped_transition = map_store_error(&invalid_transition);
        assert_eq!(mapped_transition.code, RPC_CODE_INVALID_STATE_TRANSITION);
        assert_eq!(
            mapped_transition.kind(),
            Some(&RpcErrorKind::InvalidStateTransition)
        );

        let closed = StoreError::Closed;
        let mapped_closed = map_store_error(&closed);
        assert_eq!(mapped_closed.code, RPC_CODE_INTERNAL_ERROR);
        assert_eq!(mapped_closed.kind(), None);

        let constraint = StoreError::ConstraintViolation {
            message: "UNIQUE failed".to_owned(),
        };
        assert_eq!(map_store_error(&constraint).code, RPC_CODE_INTERNAL_ERROR);
    }

    #[test]
    fn maps_driver_errors_to_section_4_4_rpc_codes() {
        let missing = DriverError::CliNotInstalled {
            driver: DriverKind::Codex,
            detail: "not on PATH".to_owned(),
            install_hint: Some("npm i -g @openai/codex".to_owned()),
        };
        let mapped_missing = map_driver_error(&missing);
        assert_eq!(mapped_missing.code, RPC_CODE_DRIVER_UNAVAILABLE);
        assert_eq!(
            mapped_missing.kind(),
            Some(&RpcErrorKind::DriverUnavailable {
                install_hint: Some("npm i -g @openai/codex".to_owned()),
            })
        );

        let guidance = harn_agent::build_auth_guidance(DriverKind::Codex, None, None);
        let login = map_driver_error(&DriverError::Unauthenticated {
            driver: DriverKind::Codex,
            detail: "sign in".into(),
            guidance: guidance.clone(),
        });
        assert_eq!(login.code, harn_protocol::RPC_CODE_AUTHENTICATION_REQUIRED);
        assert_eq!(
            login.kind(),
            Some(&RpcErrorKind::AuthenticationRequired { guidance })
        );

        let rate_limited = DriverError::RateLimited {
            message: "slow down".to_owned(),
            reset_at_ms: Some(1_800_000_000_000),
        };
        let mapped_rl = map_driver_error(&rate_limited);
        assert_eq!(mapped_rl.code, RPC_CODE_RATE_LIMITED);
        assert_eq!(
            mapped_rl.kind(),
            Some(&RpcErrorKind::RateLimited {
                reset_at_ms: Some(1_800_000_000_000),
            })
        );

        let bad_mode = DriverError::UnsupportedPermissionMode {
            mode: "yolo".to_owned(),
            reason: "unknown".to_owned(),
        };
        assert_eq!(map_driver_error(&bad_mode).code, RPC_CODE_INVALID_PARAMS);

        let bad_approval = DriverError::InvalidApproval {
            approval_id: "apr_1".to_owned(),
            reason: "expired".to_owned(),
        };
        assert_eq!(
            map_driver_error(&bad_approval).code,
            RPC_CODE_INVALID_STATE_TRANSITION
        );
    }
}
