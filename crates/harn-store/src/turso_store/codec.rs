//! Internal Turso row decoders, parameter helpers, and error mapping.

use harn_protocol::{
    AnnotationId, AnnotationStatus, DiffScope, DiffSide, DriverKind, EnvironmentId, EventKind,
    EventPayload, EventSeq, ProjectId, ProviderInstanceId, ThreadId, ThreadStatus, TurnId, VcsKind,
    WorkspaceId,
};
use turso::{Row, Value};

use crate::error::StoreError;
use crate::models::{
    AnnotationRecord, EnvironmentKind, EnvironmentRecord, ProjectRecord, ProviderInstanceRecord,
    StoredEvent, StoredWorkspaceEvent, ThreadRecord, WorkspaceRecord, decode_thread_status,
};

/// Translates an internal [`turso::Error`] without leaking third-party types across the crate API.
pub(super) fn map_turso_error(err: turso::Error) -> StoreError {
    match err {
        turso::Error::Constraint(message) => StoreError::ConstraintViolation { message },
        turso::Error::Corrupt(detail) => StoreError::CorruptedData {
            location: "database",
            detail,
        },
        turso::Error::BatchStatementFailed { error, .. } => map_turso_error(*error),
        other => StoreError::Database(other.to_string()),
    }
}

pub(super) fn opt_str_value(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::Text(text.to_owned()),
        None => Value::Null,
    }
}

pub(super) fn opt_i64_value(value: Option<i64>) -> Value {
    match value {
        Some(num) => Value::Integer(num),
        None => Value::Null,
    }
}

pub(super) fn req_text(
    row: &Row,
    idx: usize,
    location: &'static str,
) -> Result<String, StoreError> {
    match row.get_value(idx).map_err(map_turso_error)? {
        Value::Text(text) => Ok(text),
        other => Err(StoreError::CorruptedData {
            location,
            detail: format!("expected TEXT column, found {other:?}"),
        }),
    }
}

pub(super) fn opt_text(
    row: &Row,
    idx: usize,
    location: &'static str,
) -> Result<Option<String>, StoreError> {
    match row.get_value(idx).map_err(map_turso_error)? {
        Value::Null => Ok(None),
        Value::Text(text) => Ok(Some(text)),
        other => Err(StoreError::CorruptedData {
            location,
            detail: format!("expected nullable TEXT column, found {other:?}"),
        }),
    }
}

pub(super) fn req_i64(row: &Row, idx: usize, location: &'static str) -> Result<i64, StoreError> {
    match row.get_value(idx).map_err(map_turso_error)? {
        Value::Integer(num) => Ok(num),
        other => Err(StoreError::CorruptedData {
            location,
            detail: format!("expected INTEGER column, found {other:?}"),
        }),
    }
}

pub(super) fn opt_i64(
    row: &Row,
    idx: usize,
    location: &'static str,
) -> Result<Option<i64>, StoreError> {
    match row.get_value(idx).map_err(map_turso_error)? {
        Value::Null => Ok(None),
        Value::Integer(num) => Ok(Some(num)),
        other => Err(StoreError::CorruptedData {
            location,
            detail: format!("expected nullable INTEGER column, found {other:?}"),
        }),
    }
}

pub(super) fn req_u64(row: &Row, idx: usize, location: &'static str) -> Result<u64, StoreError> {
    let raw = req_i64(row, idx, location)?;
    u64::try_from(raw).map_err(|_| StoreError::CorruptedData {
        location,
        detail: format!("expected non-negative INTEGER, found {raw}"),
    })
}

pub(super) fn req_u32(row: &Row, idx: usize, location: &'static str) -> Result<u32, StoreError> {
    let raw = req_i64(row, idx, location)?;
    u32::try_from(raw).map_err(|_| StoreError::CorruptedData {
        location,
        detail: format!("expected u32-range INTEGER, found {raw}"),
    })
}

fn opt_u16(row: &Row, idx: usize, location: &'static str) -> Result<Option<u16>, StoreError> {
    let Some(raw) = opt_i64(row, idx, location)? else {
        return Ok(None);
    };
    u16::try_from(raw)
        .map(Some)
        .map_err(|_| StoreError::CorruptedData {
            location,
            detail: format!("expected u16-range INTEGER, found {raw}"),
        })
}

fn opt_u32(row: &Row, idx: usize, location: &'static str) -> Result<Option<u32>, StoreError> {
    let Some(raw) = opt_i64(row, idx, location)? else {
        return Ok(None);
    };
    u32::try_from(raw)
        .map(Some)
        .map_err(|_| StoreError::CorruptedData {
            location,
            detail: format!("expected u32-range INTEGER, found {raw}"),
        })
}

fn parse_id<T, E>(
    raw: String,
    location: &'static str,
    ctor: fn(String) -> Result<T, E>,
) -> Result<T, StoreError>
where
    E: std::fmt::Display,
{
    ctor(raw).map_err(|err| StoreError::CorruptedData {
        location,
        detail: err.to_string(),
    })
}

fn parse_opt_id<T, E>(
    raw: Option<String>,
    location: &'static str,
    ctor: fn(String) -> Result<T, E>,
) -> Result<Option<T>, StoreError>
where
    E: std::fmt::Display,
{
    raw.map(|value| parse_id(value, location, ctor)).transpose()
}

fn decode_driver_kind(raw: &str) -> Result<DriverKind, StoreError> {
    raw.parse::<DriverKind>()
        .map_err(|err| StoreError::CorruptedData {
            location: "provider_instances.driver_kind",
            detail: err.to_string(),
        })
}

pub(super) fn decode_environment_row(row: &Row) -> Result<EnvironmentRecord, StoreError> {
    let id = parse_id(
        req_text(row, 0, "environments.id")?,
        "environments.id",
        EnvironmentId::try_new,
    )?;
    let kind_raw = req_text(row, 1, "environments.kind")?;
    let kind = kind_raw
        .parse::<EnvironmentKind>()
        .map_err(|err| StoreError::CorruptedData {
            location: "environments.kind",
            detail: err.to_string(),
        })?;
    Ok(EnvironmentRecord {
        id,
        kind,
        label: req_text(row, 2, "environments.label")?,
        ssh_alias: opt_text(row, 3, "environments.ssh_alias")?,
        ssh_target: opt_text(row, 4, "environments.ssh_target")?,
        remote_arch: opt_text(row, 5, "environments.remote_arch")?,
        harnd_version: opt_text(row, 6, "environments.harnd_version")?,
        created_at_ms: req_i64(row, 7, "environments.created_at_ms")?,
        updated_at_ms: req_i64(row, 8, "environments.updated_at_ms")?,
    })
}

pub(super) fn decode_project_row(row: &Row) -> Result<ProjectRecord, StoreError> {
    let id = parse_id(
        req_text(row, 0, "projects.id")?,
        "projects.id",
        ProjectId::try_new,
    )?;
    let root = opt_text(row, 8, "workspaces.id")?.ok_or_else(|| StoreError::CorruptedData {
        location: "projects",
        detail: format!("project {id} is missing its project_folder root workspace"),
    })?;
    Ok(ProjectRecord {
        id,
        root_workspace_id: parse_id(root, "workspaces.id", WorkspaceId::try_new)?,
        environment_id: parse_id(
            req_text(row, 1, "projects.environment_id")?,
            "projects.environment_id",
            EnvironmentId::try_new,
        )?,
        name: req_text(row, 2, "projects.name")?,
        root_path: req_text(row, 3, "projects.root_path")?,
        default_base_ref: req_text(row, 4, "projects.default_base_ref")?,
        shared_config_json: req_text(row, 5, "projects.shared_config_json")?,
        created_at_ms: req_i64(row, 6, "projects.created_at_ms")?,
        updated_at_ms: req_i64(row, 7, "projects.updated_at_ms")?,
    })
}

pub(super) fn decode_workspace_row(row: &Row) -> Result<WorkspaceRecord, StoreError> {
    let vcs_raw = req_text(row, 4, "workspaces.vcs_kind")?;
    let vcs_kind = vcs_raw
        .parse::<VcsKind>()
        .map_err(|err| StoreError::CorruptedData {
            location: "workspaces.vcs_kind",
            detail: err.to_string(),
        })?;
    Ok(WorkspaceRecord {
        id: parse_id(
            req_text(row, 0, "workspaces.id")?,
            "workspaces.id",
            WorkspaceId::try_new,
        )?,
        project_id: parse_id(
            req_text(row, 1, "workspaces.project_id")?,
            "workspaces.project_id",
            ProjectId::try_new,
        )?,
        parent_workspace_id: parse_opt_id(
            opt_text(row, 2, "workspaces.parent_workspace_id")?,
            "workspaces.parent_workspace_id",
            WorkspaceId::try_new,
        )?,
        name: req_text(row, 3, "workspaces.name")?,
        vcs_kind,
        path: req_text(row, 5, "workspaces.path")?,
        branch_or_change: req_text(row, 6, "workspaces.branch_or_change")?,
        base_ref: req_text(row, 7, "workspaces.base_ref")?,
        preview_port: opt_u16(row, 8, "workspaces.preview_port")?,
        memory_limit_mb: opt_u32(row, 9, "workspaces.memory_limit_mb")?,
        sort_order: req_i64(row, 10, "workspaces.sort_order")?,
        created_at_ms: req_i64(row, 11, "workspaces.created_at_ms")?,
        updated_at_ms: req_i64(row, 12, "workspaces.updated_at_ms")?,
    })
}

pub(super) fn decode_provider_instance_row(
    row: &Row,
) -> Result<ProviderInstanceRecord, StoreError> {
    let driver_raw = req_text(row, 1, "provider_instances.driver_kind")?;
    Ok(ProviderInstanceRecord {
        id: parse_id(
            req_text(row, 0, "provider_instances.id")?,
            "provider_instances.id",
            ProviderInstanceId::try_new,
        )?,
        driver_kind: decode_driver_kind(&driver_raw)?,
        isolation: match req_text(row, 2, "provider_instances.isolation")?.as_str() {
            "managed" => harn_protocol::HomeIsolation::Managed,
            "host_default" => harn_protocol::HomeIsolation::HostDefault,
            other => {
                return Err(StoreError::CorruptedData {
                    location: "provider_instances.isolation",
                    detail: other.into(),
                });
            }
        },
        label: req_text(row, 3, "provider_instances.label")?,
        system_prompt: opt_text(row, 4, "provider_instances.system_prompt")?,
        worker_access: serde_json::from_value(serde_json::Value::String(req_text(
            row,
            5,
            "provider_instances.worker_access",
        )?))?,
        revision: req_u64(row, 6, "provider_instances.revision")?,
        created_at_ms: req_i64(row, 7, "provider_instances.created_at_ms")?,
        updated_at_ms: req_i64(row, 8, "provider_instances.updated_at_ms")?,
    })
}

pub(super) fn decode_thread_status_at(
    row: &Row,
    offset: usize,
) -> Result<ThreadStatus, StoreError> {
    let status = req_text(row, offset, "threads.status")?;
    let active_turn_id = opt_text(row, offset + 1, "threads.active_turn_id")?;
    let pending_approval_id = opt_text(row, offset + 2, "threads.pending_approval_id")?;
    let error_code = opt_text(row, offset + 3, "threads.error_code")?;
    let error_message = opt_text(row, offset + 4, "threads.error_message")?;
    decode_thread_status(
        &status,
        active_turn_id,
        pending_approval_id,
        error_code,
        error_message,
    )
}

fn optional_thread_setting(
    row: &Row,
    idx: usize,
    location: &'static str,
) -> Result<Option<String>, StoreError> {
    let value = opt_text(row, idx, location)?;
    if value.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(StoreError::CorruptedData {
            location,
            detail: "expected a nonblank value or NULL".to_owned(),
        });
    }
    Ok(value)
}

/// Derives the thread role from the stored dispatch depth.
pub(super) fn decode_role(
    row: &Row,
    index: usize,
) -> Result<harn_protocol::ThreadRole, StoreError> {
    let depth = u8::try_from(req_i64(row, index, "threads.dispatch_depth")?).map_err(|err| {
        StoreError::CorruptedData {
            location: "threads.dispatch_depth",
            detail: err.to_string(),
        }
    })?;
    Ok(match std::num::NonZeroU8::new(depth) {
        None => harn_protocol::ThreadRole::User,
        Some(dispatch_depth) => harn_protocol::ThreadRole::Worker { dispatch_depth },
    })
}
/// Reads a thread from the canonical column order.
pub(super) fn decode_thread_row(row: &Row) -> Result<ThreadRecord, StoreError> {
    Ok(ThreadRecord {
        role: decode_role(row, 17)?,
        hold_auto_wake: req_i64(row, 18, "threads.hold_auto_wake")? != 0,
        id: parse_id(
            req_text(row, 0, "threads.id")?,
            "threads.id",
            ThreadId::try_new,
        )?,
        workspace_id: parse_id(
            req_text(row, 1, "threads.workspace_id")?,
            "threads.workspace_id",
            WorkspaceId::try_new,
        )?,
        parent_thread_id: parse_opt_id(
            opt_text(row, 2, "threads.parent_thread_id")?,
            "threads.parent_thread_id",
            ThreadId::try_new,
        )?,
        provider_instance_id: parse_id(
            req_text(row, 3, "threads.provider_instance_id")?,
            "threads.provider_instance_id",
            ProviderInstanceId::try_new,
        )?,
        model_id: optional_thread_setting(row, 4, "threads.model_id")?,
        permission_mode: optional_thread_setting(row, 5, "threads.permission_mode")?,
        provider_session_id: opt_text(row, 6, "threads.provider_session_id")?,
        title: req_text(row, 7, "threads.title")?,
        status: decode_thread_status_at(row, 8)?,
        total_input_tokens: req_u64(row, 13, "threads.total_input_tokens")?,
        total_output_tokens: req_u64(row, 14, "threads.total_output_tokens")?,
        created_at_ms: req_i64(row, 15, "threads.created_at_ms")?,
        updated_at_ms: req_i64(row, 16, "threads.updated_at_ms")?,
    })
}

pub(super) fn decode_event_row(row: &Row) -> Result<StoredEvent, StoreError> {
    let kind_raw = req_text(row, 3, "events.kind")?;
    let kind = kind_raw
        .parse::<EventKind>()
        .map_err(|err| StoreError::CorruptedData {
            location: "events.kind",
            detail: err.to_string(),
        })?;
    let payload_json = req_text(row, 4, "events.payload_json")?;
    let payload = EventPayload::from_kind_and_json(kind, &payload_json).map_err(|err| {
        StoreError::CorruptedData {
            location: "events.payload_json",
            detail: err.to_string(),
        }
    })?;
    Ok(StoredEvent {
        seq: EventSeq::new(req_i64(row, 0, "events.seq")?),
        thread_id: parse_id(
            req_text(row, 1, "events.thread_id")?,
            "events.thread_id",
            ThreadId::try_new,
        )?,
        turn_id: parse_opt_id(
            opt_text(row, 2, "events.turn_id")?,
            "events.turn_id",
            TurnId::try_new,
        )?,
        payload,
        created_at_ms: req_i64(row, 5, "events.created_at_ms")?,
    })
}

pub(super) fn decode_workspace_event_row(row: &Row) -> Result<StoredWorkspaceEvent, StoreError> {
    let kind_raw = req_text(row, 4, "events.kind")?;
    let kind = kind_raw
        .parse::<EventKind>()
        .map_err(|err| StoreError::CorruptedData {
            location: "events.kind",
            detail: err.to_string(),
        })?;
    let payload_json = req_text(row, 5, "events.payload_json")?;
    let payload = EventPayload::from_kind_and_json(kind, &payload_json).map_err(|err| {
        StoreError::CorruptedData {
            location: "events.payload_json",
            detail: err.to_string(),
        }
    })?;
    let workspace_id = parse_id(
        req_text(row, 2, "threads.workspace_id")?,
        "threads.workspace_id",
        WorkspaceId::try_new,
    )?;
    let event = StoredEvent {
        seq: EventSeq::new(req_i64(row, 0, "events.seq")?),
        thread_id: parse_id(
            req_text(row, 1, "events.thread_id")?,
            "events.thread_id",
            ThreadId::try_new,
        )?,
        turn_id: parse_opt_id(
            opt_text(row, 3, "events.turn_id")?,
            "events.turn_id",
            TurnId::try_new,
        )?,
        payload,
        created_at_ms: req_i64(row, 6, "events.created_at_ms")?,
    };
    Ok(StoredWorkspaceEvent {
        event,
        workspace_id,
    })
}

pub(super) const ANNOTATION_SELECT_COLUMNS: &str = "id, workspace_id, file_path, side, scope, start_line, end_line, hunk_fingerprint, anchor_json, body_md, status, sent_thread_id, sent_turn_id, created_at_ms, updated_at_ms, revision";

pub(super) fn decode_annotation_row(row: &Row) -> Result<AnnotationRecord, StoreError> {
    let side_raw = req_text(row, 3, "diff_annotations.side")?;
    let side = side_raw
        .parse::<DiffSide>()
        .map_err(|err| StoreError::CorruptedData {
            location: "diff_annotations.side",
            detail: err.to_string(),
        })?;
    let scope_raw = req_text(row, 4, "diff_annotations.scope")?;
    let scope = scope_raw
        .parse::<DiffScope>()
        .map_err(|err| StoreError::CorruptedData {
            location: "diff_annotations.scope",
            detail: err.to_string(),
        })?;
    let start_line = req_u32(row, 5, "diff_annotations.start_line")?;
    let end_line = req_u32(row, 6, "diff_annotations.end_line")?;
    if start_line == 0 || end_line < start_line {
        return Err(StoreError::CorruptedData {
            location: "diff_annotations.start_line",
            detail: format!("invalid line range {start_line}..={end_line}"),
        });
    }
    let status_raw = req_text(row, 10, "diff_annotations.status")?;
    let status =
        status_raw
            .parse::<AnnotationStatus>()
            .map_err(|err| StoreError::CorruptedData {
                location: "diff_annotations.status",
                detail: err.to_string(),
            })?;
    Ok(AnnotationRecord {
        revision: req_u64(row, 15, "diff_annotations.revision")?,
        id: parse_id(
            req_text(row, 0, "diff_annotations.id")?,
            "diff_annotations.id",
            AnnotationId::try_new,
        )?,
        workspace_id: parse_id(
            req_text(row, 1, "diff_annotations.workspace_id")?,
            "diff_annotations.workspace_id",
            WorkspaceId::try_new,
        )?,
        file_path: req_text(row, 2, "diff_annotations.file_path")?,
        side,
        scope,
        start_line,
        end_line,
        hunk_fingerprint: req_text(row, 7, "diff_annotations.hunk_fingerprint")?,
        anchor_json: req_text(row, 8, "diff_annotations.anchor_json")?,
        body_md: req_text(row, 9, "diff_annotations.body_md")?,
        status,
        sent_thread_id: parse_opt_id(
            opt_text(row, 11, "diff_annotations.sent_thread_id")?,
            "diff_annotations.sent_thread_id",
            ThreadId::try_new,
        )?,
        sent_turn_id: parse_opt_id(
            opt_text(row, 12, "diff_annotations.sent_turn_id")?,
            "diff_annotations.sent_turn_id",
            TurnId::try_new,
        )?,
        created_at_ms: req_i64(row, 13, "diff_annotations.created_at_ms")?,
        updated_at_ms: req_i64(row, 14, "diff_annotations.updated_at_ms")?,
    })
}
