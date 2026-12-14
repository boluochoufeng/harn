//! Output formatting for `harn` subcommands (human-readable and JSON modes).

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use harn_protocol::{
    AgentActivity, ApprovalAction, ApprovalDecision, ApprovalResolution, AssistantMessageEvent,
    AuthStatus, ContextCompactionPhase, EventKind, EventPayload, Project, ProjectAddResult,
    ProjectListResult, ProjectRemoveResult, ProviderAddInstanceResult, ProviderHealthStatus,
    ProviderInstance, ProviderListInstancesResult, ProviderProbeHealthResult,
    ProviderRefreshQuotaResult, QuestionItem, ReasoningEvent, SubAgentActivityKind,
    SystemHelloResult, SystemStatusResult, Thread, ThreadCreateResult, ThreadEvent,
    ThreadEventsResult, ThreadListResult, ThreadSendMessageResult, ThreadStatus, ToolCallEvent,
    ToolCallInput, ToolCallStatus, ToolResultEvent, TurnId, Workspace, WorkspaceCreateResult,
    WorkspaceId, WorkspaceListResult, WorkspaceRegisterLocalResult, WorkspaceRemoveResult,
};
use serde::Serialize;

use crate::cli::OutputFormat;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

pub(crate) fn render_json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string_pretty(value).context("failed to format output as json")
}

pub(crate) fn render_status(
    format: OutputFormat,
    socket_path: &Path,
    hello: &SystemHelloResult,
    status: &SystemStatusResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(status),
        OutputFormat::Human => Ok(render_human_status(socket_path, hello, status)),
    }
}

pub(crate) fn render_project_list(format: OutputFormat, res: &ProjectListResult) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.projects.is_empty() {
                return Ok("No projects registered.".to_owned());
            }
            let mut out = String::new();
            let _ = writeln!(out, "{:<28} {:<18} {:<10} PATH", "ID", "NAME", "BASE_REF");
            for project in &res.projects {
                let _ = writeln!(
                    out,
                    "{:<28} {:<18} {:<10} {}",
                    project.id, project.name, project.default_base_ref, project.root_path
                );
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_project_added(format: OutputFormat, res: &ProjectAddResult) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_project_line(&res.project)),
    }
}

pub(crate) fn render_project_removed(
    format: OutputFormat,
    res: &ProjectRemoveResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            let mut out = format!("project removed: {}", res.project_id);
            if !res.removed_workspace_ids.is_empty() {
                let ids: Vec<&str> = res
                    .removed_workspace_ids
                    .iter()
                    .map(WorkspaceId::as_str)
                    .collect();
                let _ = write!(out, " removed_workspace_ids=[{}]", ids.join(", "));
            }
            Ok(out)
        }
    }
}

fn format_project_line(project: &Project) -> String {
    format!(
        "project {} ({}) path={} base_ref={}",
        project.id, project.name, project.root_path, project.default_base_ref
    )
}

pub(crate) fn render_workspace_list(
    format: OutputFormat,
    res: &WorkspaceListResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.workspaces.is_empty() {
                return Ok("No workspaces registered.".to_owned());
            }
            let mut out = String::new();
            let _ = writeln!(
                out,
                "{:<28} {:<28} {:<13} {:<20} {:<26} {:<16} PATH",
                "ID", "PROJECT", "VCS", "BRANCH", "PARENT", "NAME"
            );
            for ws in &res.workspaces {
                let parent = ws
                    .parent_workspace_id
                    .as_ref()
                    .map_or("-", WorkspaceId::as_str);
                let _ = writeln!(
                    out,
                    "{:<28} {:<28} {:<13} {:<20} {:<26} {:<16} {}",
                    ws.id.as_str(),
                    ws.project_id.as_str(),
                    ws.vcs_kind.as_str(),
                    ws.branch_or_change,
                    parent,
                    ws.name,
                    ws.path
                );
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_workspace_created(
    format: OutputFormat,
    res: &WorkspaceCreateResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_workspace_line(&res.workspace)),
    }
}

pub(crate) fn render_workspace_removed(
    format: OutputFormat,
    res: &WorkspaceRemoveResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            let removed: Vec<&str> = res
                .removed_workspace_ids
                .iter()
                .map(WorkspaceId::as_str)
                .collect();
            let mut out = format!(
                "workspace removed: removed_workspace_ids=[{}]",
                removed.join(", ")
            );
            if !res.detached_child_ids.is_empty() {
                let detached: Vec<&str> = res
                    .detached_child_ids
                    .iter()
                    .map(WorkspaceId::as_str)
                    .collect();
                let _ = write!(out, " detached_child_ids=[{}]", detached.join(", "));
            }
            Ok(out)
        }
    }
}

pub(crate) fn render_workspace_registered(
    format: OutputFormat,
    res: &WorkspaceRegisterLocalResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_workspace_line(&res.workspace)),
    }
}

fn format_workspace_line(ws: &Workspace) -> String {
    let mut out = format!(
        "workspace {} ({}) project={} vcs={} branch={} base_ref={}",
        ws.id, ws.name, ws.project_id, ws.vcs_kind, ws.branch_or_change, ws.base_ref
    );
    if let Some(parent_id) = &ws.parent_workspace_id {
        let _ = write!(out, " parent={parent_id}");
    }
    let _ = write!(out, " path={}", ws.path);
    out
}

pub(crate) fn render_provider_list(
    format: OutputFormat,
    res: &ProviderListInstancesResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.instances.is_empty() {
                return Ok("No provider instances configured.".to_owned());
            }
            let mut out = String::new();
            let _ = writeln!(out, "{:<28} {:<8} {:<18} HOME", "ID", "DRIVER", "LABEL");
            for inst in &res.instances {
                let home = inst
                    .isolated_home_dir
                    .as_deref()
                    .unwrap_or("<host-default>");
                let _ = writeln!(
                    out,
                    "{:<28} {:<8} {:<18} {}",
                    inst.id, inst.driver_kind, inst.label, home
                );
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_provider_added(
    format: OutputFormat,
    res: &ProviderAddInstanceResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_provider_line(&res.instance)),
    }
}

fn format_provider_line(inst: &ProviderInstance) -> String {
    let home = inst
        .isolated_home_dir
        .as_deref()
        .unwrap_or("<host-default>");
    format!(
        "provider {} ({}) driver={} home={}",
        inst.id, inst.label, inst.driver_kind, home
    )
}

pub(crate) fn render_provider_probe(
    format: OutputFormat,
    res: &ProviderProbeHealthResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.instances.is_empty() {
                return Ok("No provider instances to probe.".to_owned());
            }
            let mut out = String::new();
            for entry in &res.instances {
                match &entry.health {
                    ProviderHealthStatus::Healthy {
                        cli_version,
                        auth,
                        models,
                        allowed_permission_modes,
                        ..
                    } => {
                        let ver = cli_version.as_deref().unwrap_or("unknown");
                        let auth_str = format_auth_status(auth);
                        let modes: Vec<&str> = allowed_permission_modes
                            .iter()
                            .map(|m| m.id.as_str())
                            .collect();
                        let _ = writeln!(
                            out,
                            "{} ({}, {}): healthy version={} auth={} models={} modes=[{}]",
                            entry.instance_id,
                            entry.label,
                            entry.driver_kind,
                            ver,
                            auth_str,
                            models.len(),
                            modes.join(",")
                        );
                    }
                    ProviderHealthStatus::Unavailable { error } => {
                        let _ = writeln!(
                            out,
                            "{} ({}, {}): unavailable ({}) {}",
                            entry.instance_id,
                            entry.label,
                            entry.driver_kind,
                            error.code,
                            error.message
                        );
                    }
                    _ => {
                        let _ = writeln!(
                            out,
                            "{} ({}, {}): unknown health status",
                            entry.instance_id, entry.label, entry.driver_kind
                        );
                    }
                }
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_provider_quota(
    format: OutputFormat,
    res: &ProviderRefreshQuotaResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.quotas.is_empty() {
                return Ok("No provider instances configured.".to_owned());
            }
            let mut out = String::new();
            for entry in &res.quotas {
                if let Some(error) = &entry.refresh_error {
                    let _ = writeln!(out, "{}: quota refresh failed ({error})", entry.instance_id);
                }
                if let Some(snap) = &entry.quota_snapshot {
                    if !snap.model_groups.is_empty() {
                        for group in &snap.model_groups {
                            let pools = group
                                .pools
                                .iter()
                                .map(|pool| {
                                    let pct = pool.remaining_basis_points.map_or_else(
                                        || "?".to_owned(),
                                        |bp| format!("{}%", f64::from(bp) / 100.0),
                                    );
                                    format!("{}={pct}", pool.id)
                                })
                                .collect::<Vec<_>>();
                            let _ = writeln!(
                                out,
                                "{} ({}): {} remaining [{}]",
                                entry.instance_id,
                                entry.driver_kind,
                                group.name,
                                pools.join(", ")
                            );
                        }
                        if snap.buckets.is_empty() {
                            continue;
                        }
                    }
                    let plan = snap.plan_type.as_deref().unwrap_or("unknown");
                    let bucket_summary: Vec<String> = snap
                        .buckets
                        .iter()
                        .map(|b| {
                            let pct = b
                                .primary
                                .as_ref()
                                .map_or_else(|| "?".to_owned(), |w| format!("{}%", w.used_percent));
                            format!("{}={pct}", b.limit_id)
                        })
                        .collect();
                    let _ = writeln!(
                        out,
                        "{} ({}): plan={} buckets=[{}]",
                        entry.instance_id,
                        entry.driver_kind,
                        plan,
                        bucket_summary.join(", ")
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{} ({}): quota unavailable",
                        entry.instance_id, entry.driver_kind
                    );
                }
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_thread_list(format: OutputFormat, res: &ThreadListResult) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.threads.is_empty() {
                return Ok("No threads found.".to_owned());
            }
            let mut out = String::new();
            let _ = writeln!(
                out,
                "{:<28} {:<16} {:<10} {:<18} TITLE",
                "ID", "STATUS", "MODE", "TOKENS(in/out)"
            );
            for thr in &res.threads {
                let tokens = format!("{}/{}", thr.total_input_tokens, thr.total_output_tokens);
                let _ = writeln!(
                    out,
                    "{:<28} {:<16} {:<10} {:<18} {}",
                    thr.id,
                    format_thread_status_short(&thr.status),
                    thr.permission_mode.as_deref().unwrap_or("<default>"),
                    tokens,
                    thr.title
                );
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn render_thread_created(
    format: OutputFormat,
    res: &ThreadCreateResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_thread_summary(&res.thread)),
    }
}

fn format_thread_summary(thr: &Thread) -> String {
    let model = thr.model_id.as_deref().unwrap_or("<default>");
    format!(
        "thread {} ({}) workspace={} provider={} model={} mode={} status={}",
        thr.id,
        thr.title,
        thr.workspace_id,
        thr.provider_instance_id,
        model,
        thr.permission_mode.as_deref().unwrap_or("<default>"),
        format_thread_status_short(&thr.status)
    )
}

pub(crate) fn render_send_result(
    format: OutputFormat,
    res: &ThreadSendMessageResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format!(
            "turn {} started (event_seq={})",
            res.turn_id, res.event_seq
        )),
    }
}

pub(crate) fn render_thread_events(
    format: OutputFormat,
    res: &ThreadEventsResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.events.is_empty() {
                return Ok("No events found.".to_owned());
            }
            let completed_keys: std::collections::HashSet<(Option<&TurnId>, EventKind, &str)> = res
                .events
                .iter()
                .filter(|ev| suppresses_deltas(&ev.payload))
                .filter_map(|ev| {
                    delta_item_key(&ev.payload).map(|key| (ev.turn_id.as_ref(), ev.kind(), key))
                })
                .collect();

            let mut out = String::new();
            for event in &res.events {
                if let Some(line) = format_human_event(event, &completed_keys) {
                    let _ = writeln!(out, "{line}");
                }
            }
            if let Some(last) = res.events.last() {
                let _ = writeln!(out, "-- cursor: --after {}", last.seq);
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

fn suppresses_deltas(payload: &EventPayload) -> bool {
    match payload {
        EventPayload::AssistantMessage(AssistantMessageEvent::Completed { .. })
        | EventPayload::Reasoning(ReasoningEvent::Completed { .. }) => true,
        EventPayload::ToolResult(ToolResultEvent::Completed { output, .. }) => {
            output.as_deref().is_some_and(|s| !s.trim().is_empty())
        }
        _ => false,
    }
}

fn delta_item_key(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::AssistantMessage(
            AssistantMessageEvent::Delta { item_id, .. }
            | AssistantMessageEvent::Completed { item_id, .. },
        )
        | EventPayload::Reasoning(
            ReasoningEvent::Delta { item_id, .. } | ReasoningEvent::Completed { item_id, .. },
        ) => Some(item_id.as_str()),
        EventPayload::ToolResult(
            ToolResultEvent::Delta { tool_call_id, .. }
            | ToolResultEvent::Completed { tool_call_id, .. },
        ) => Some(tool_call_id.as_str()),
        _ => None,
    }
}

fn format_human_event(
    event: &ThreadEvent,
    completed_keys: &std::collections::HashSet<(Option<&TurnId>, EventKind, &str)>,
) -> Option<String> {
    if event.payload.is_delta() {
        if let Some(key) = delta_item_key(&event.payload)
            && completed_keys.contains(&(event.turn_id.as_ref(), event.kind(), key))
        {
            return None;
        }
        let delta = match &event.payload {
            EventPayload::AssistantMessage(AssistantMessageEvent::Delta { delta, .. })
            | EventPayload::Reasoning(ReasoningEvent::Delta { delta, .. })
            | EventPayload::ToolResult(ToolResultEvent::Delta { delta, .. }) => delta.as_str(),
            _ => "",
        };
        return Some(format!("#{} [{}:delta] {}", event.seq, event.kind(), delta));
    }

    let detail = format_event_detail(&event.payload);
    Some(format!("#{} [{}] {}", event.seq, event.kind(), detail))
}

pub(crate) fn format_event_detail(payload: &EventPayload) -> String {
    match payload {
        EventPayload::UserMessage(ev) => ev.text.clone(),
        EventPayload::AssistantMessage(AssistantMessageEvent::Delta { delta, .. })
        | EventPayload::Reasoning(ReasoningEvent::Delta { delta, .. })
        | EventPayload::ToolResult(ToolResultEvent::Delta { delta, .. }) => delta.clone(),
        EventPayload::AssistantMessage(AssistantMessageEvent::Completed { text, .. }) => {
            text.clone()
        }
        EventPayload::Reasoning(ReasoningEvent::Completed { summary_parts, .. }) => {
            summary_parts.join(" ")
        }
        EventPayload::PlanUpdated(ev) => {
            let mut parts = vec![format!("{} step(s)", ev.steps.len())];
            if let Some(expl) = ev.explanation.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(expl.trim().to_owned());
            }
            parts.join(" — ")
        }
        EventPayload::AgentActivity(ev) => format_agent_activity_detail(&ev.activity),
        EventPayload::ToolCall(ev) => format_tool_call_summary(ev),
        EventPayload::ToolResult(ToolResultEvent::Completed {
            tool_call_id,
            status,
            output,
            exit_code,
            ..
        }) => {
            let status_str = format_tool_call_status(*status);
            let mut summary = match exit_code {
                Some(code) => format!("{tool_call_id} {status_str} (exit={code})"),
                None => format!("{tool_call_id} {status_str}"),
            };
            if let Some(body) = output
                .as_deref()
                .map(str::trim_end)
                .filter(|s| !s.trim().is_empty())
            {
                if body.contains('\n') {
                    for line in body.lines() {
                        let _ = write!(summary, "\n  {line}");
                    }
                } else {
                    let _ = write!(summary, ": {}", body.trim());
                }
            }
            summary
        }
        EventPayload::ApprovalRequested(ev) => format!(
            "approval_id={} {}",
            ev.approval_id,
            format_approval_action_summary(&ev.action)
        ),
        EventPayload::ApprovalResolved(ev) => format!(
            "approval_id={} ({})",
            ev.approval_id,
            format_approval_resolution(&ev.resolution)
        ),
        EventPayload::QuestionAsked(ev) => format!(
            "approval_id={} {}",
            ev.approval_id,
            format_questions_summary(&ev.questions)
        ),
        EventPayload::QuestionAnswered(ev) => format!("approval_id={}", ev.approval_id),
        EventPayload::TurnStarted(ev) => format!("turn_id={}", ev.turn_id),
        EventPayload::TurnCompleted(ev) => match ev.duration_ms {
            Some(ms) => format!("turn_id={} ({ms}ms)", ev.turn_id),
            None => format!("turn_id={}", ev.turn_id),
        },
        EventPayload::TurnCancelled(ev) => match ev.duration_ms {
            Some(ms) => format!("turn_id={} ({ms}ms)", ev.turn_id),
            None => format!("turn_id={}", ev.turn_id),
        },
        EventPayload::HandoffIn(ev) => ev
            .summary
            .clone()
            .or_else(|| ev.source_thread_title.clone())
            .unwrap_or_else(|| "handoff".to_owned()),
        EventPayload::UsageReported(ev) => {
            format!(
                "+{}in/+{}out",
                ev.delta_input_tokens, ev.delta_output_tokens
            )
        }
        EventPayload::Error(ev) => format!("{}: {}", ev.code, ev.message),
        _ => format!("{payload:?}"),
    }
}

pub(crate) fn format_tool_call_summary(tc: &ToolCallEvent) -> String {
    match &tc.input {
        ToolCallInput::Command {
            command,
            description,
            ..
        } => match description.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(desc) => format!("{desc} ($ {command})"),
            None => format!("$ {command}"),
        },
        ToolCallInput::FileChange { changes } => {
            let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
            if paths.is_empty() {
                "file_change".to_owned()
            } else {
                format!("file_change: {}", paths.join(", "))
            }
        }
        ToolCallInput::Generic { title, .. } => title.clone(),
        _ => format!("{:?}", tc.kind),
    }
}

pub(crate) fn format_approval_action_summary(action: &ApprovalAction) -> String {
    match action {
        ApprovalAction::CommandExecution {
            command,
            cwd,
            reason,
        } => {
            let mut summary = format!("command: {command}");
            append_optional_kv(&mut summary, "cwd", cwd.as_deref());
            append_optional_reason(&mut summary, reason.as_deref());
            summary
        }
        ApprovalAction::FileChange {
            changes,
            grant_root,
            reason,
        } => {
            let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
            let mut summary = if paths.is_empty() {
                "file_change".to_owned()
            } else {
                format!("file_change: {}", paths.join(", "))
            };
            append_optional_kv(&mut summary, "grant_root", grant_root.as_deref());
            append_optional_reason(&mut summary, reason.as_deref());
            summary
        }
        ApprovalAction::Permissions {
            cwd,
            requested,
            reason,
        } => {
            let mut summary = match reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                Some(r) => format!("permissions: {r}"),
                None => "permissions elevation".to_owned(),
            };
            append_optional_kv(&mut summary, "cwd", cwd.as_deref());
            let _ = write!(summary, " requested={requested}");
            summary
        }
        ApprovalAction::ToolCall { title, .. } => format!("tool_call: {title}"),
        _ => format!("{action:?}"),
    }
}

fn append_optional_kv(out: &mut String, key: &str, value: Option<&str>) {
    if let Some(val) = value.map(str::trim).filter(|v| !v.is_empty()) {
        let _ = write!(out, " ({key}={val})");
    }
}

fn append_optional_reason(out: &mut String, reason: Option<&str>) {
    if let Some(text) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        let _ = write!(out, " — {text}");
    }
}

pub(crate) fn format_questions_summary(questions: &[QuestionItem]) -> String {
    if questions.is_empty() {
        return "no questions".to_owned();
    }
    questions
        .iter()
        .map(format_single_question)
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_single_question(item: &QuestionItem) -> String {
    let mut out = format!("{}: {}", item.id, item.question);
    if !item.options.is_empty() {
        let choices = item
            .options
            .iter()
            .map(|opt| opt.label.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        let _ = write!(out, " choices=[{choices}]");
    }
    if item.is_secret {
        out.push_str(" [secret]");
    }
    if item.allow_other {
        out.push_str(" [free-text]");
    }
    out
}

pub(crate) fn format_agent_activity_detail(activity: &AgentActivity) -> String {
    match activity {
        AgentActivity::ContextCompaction { phase } => {
            let phase_str = match phase {
                ContextCompactionPhase::Active => "active",
                ContextCompactionPhase::Completed => "completed",
                ContextCompactionPhase::Interrupted => "interrupted",
                _ => "unknown",
            };
            format!("context_compaction ({phase_str})")
        }
        AgentActivity::SubAgent {
            agent_path,
            activity,
            ..
        } => {
            let state = match activity {
                SubAgentActivityKind::Started => "started",
                SubAgentActivityKind::Interacted => "interacted",
                SubAgentActivityKind::Interrupted => "interrupted",
                SubAgentActivityKind::Completed => "completed",
                _ => "unknown",
            };
            format!("sub_agent {agent_path} ({state})")
        }
        _ => format!("{activity:?}"),
    }
}

fn format_tool_call_status(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Declined => "declined",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Cancelled => "cancelled",
        _ => "unknown",
    }
}

fn format_approval_resolution(resolution: &ApprovalResolution) -> String {
    match resolution {
        ApprovalResolution::Provider => "provider".to_owned(),
        ApprovalResolution::User { decision } => match decision {
            ApprovalDecision::AllowOnce => "allow_once".to_owned(),
            ApprovalDecision::AllowSession => "allow_session".to_owned(),
            ApprovalDecision::SelectOption { option_id } => format!("select_option:{option_id}"),
            ApprovalDecision::Deny { reason: Some(r) } => format!("deny ({r})"),
            ApprovalDecision::Deny { reason: None } => "deny".to_owned(),
            _ => "user".to_owned(),
        },
        _ => "resolved".to_owned(),
    }
}

fn format_thread_status_short(status: &ThreadStatus) -> String {
    match status {
        ThreadStatus::Idle => "idle".to_owned(),
        ThreadStatus::Running { .. } => "running".to_owned(),
        ThreadStatus::NeedsDecision { approval_id, .. } => {
            format!("needs_decision({approval_id})")
        }
        ThreadStatus::Ready => "ready".to_owned(),
        ThreadStatus::Error { code, .. } => format!("error({code})"),
        _ => "unknown".to_owned(),
    }
}

fn format_auth_status(auth: &AuthStatus) -> String {
    match auth {
        AuthStatus::Authenticated {
            auth_mode,
            plan_type,
        } => match plan_type {
            Some(plan) => format!("authenticated({auth_mode}/{plan})"),
            None => format!("authenticated({auth_mode})"),
        },
        AuthStatus::Unauthenticated { .. } => "unauthenticated".to_owned(),
        _ => "unknown".to_owned(),
    }
}

fn render_human_status(
    socket_path: &Path,
    hello: &SystemHelloResult,
    status: &SystemStatusResult,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "harnd v{} ({}/{})",
        hello.harnd_version, hello.host_os, hello.host_arch
    );
    let _ = writeln!(out, "socket: {}", socket_path.display());
    let _ = writeln!(out, "events: seq {}", hello.latest_event_seq);
    let _ = writeln!(
        out,
        "focus: needs_decision={} ready={} error={}",
        status.focus_counts.needs_decision, status.focus_counts.ready, status.focus_counts.error
    );
    let _ = writeln!(out, "active_turns: {}", status.active_turns);
    let _ = writeln!(out, "memory_rss: {}", format_rss(status.memory_rss_bytes));
    let _ = write!(
        out,
        "cgroup_v2: {}",
        if status.cgroup_available {
            "available"
        } else {
            "unavailable"
        }
    );
    out
}

fn format_rss(bytes: u64) -> String {
    if bytes == 0 {
        return "unavailable".to_owned();
    }

    if bytes >= GIB {
        let tenths = bytes.saturating_mul(10) / GIB;
        format!("{}.{} GiB ({bytes} B)", tenths / 10, tenths % 10)
    } else if bytes >= MIB {
        let tenths = bytes.saturating_mul(10) / MIB;
        format!("{}.{} MiB ({bytes} B)", tenths / 10, tenths % 10)
    } else if bytes >= KIB {
        let tenths = bytes.saturating_mul(10) / KIB;
        format!("{}.{} KiB ({bytes} B)", tenths / 10, tenths % 10)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use harn_protocol::{EventSeq, FocusCounts};

    use super::*;

    fn sample_hello() -> SystemHelloResult {
        SystemHelloResult {
            harnd_version: "0.1.0".to_owned(),
            host_arch: "x86_64".to_owned(),
            host_os: "linux".to_owned(),
            latest_event_seq: EventSeq::new(42),
        }
    }

    fn sample_status() -> SystemStatusResult {
        SystemStatusResult {
            focus_counts: FocusCounts {
                needs_decision: 1,
                ready: 2,
                error: 3,
            },
            active_turns: 0,
            memory_rss_bytes: 12 * MIB + 512 * KIB,
            cgroup_available: true,
        }
    }

    #[test]
    fn renders_valid_json_matching_system_status_result() {
        let rendered = render_status(
            OutputFormat::Json,
            Path::new("/tmp/harnd.sock"),
            &sample_hello(),
            &sample_status(),
        )
        .unwrap();

        let parsed: SystemStatusResult = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed, sample_status());
    }

    #[test]
    fn renders_human_summary_with_all_fields() {
        let rendered = render_status(
            OutputFormat::Human,
            Path::new("/tmp/harnd.sock"),
            &sample_hello(),
            &sample_status(),
        )
        .unwrap();

        assert!(rendered.contains("harnd v0.1.0 (linux/x86_64)"));
        assert!(rendered.contains("socket: /tmp/harnd.sock"));
        assert!(rendered.contains("events: seq 42"));
        assert!(rendered.contains("focus: needs_decision=1 ready=2 error=3"));
        assert!(rendered.contains("active_turns: 0"));
        assert!(rendered.contains("memory_rss: 12.5 MiB (13107200 B)"));
        assert!(rendered.contains("cgroup_v2: available"));
    }

    #[test]
    fn formats_rss_thresholds_cleanly() {
        assert_eq!(format_rss(0), "unavailable");
        assert_eq!(format_rss(512), "512 B");
        assert_eq!(format_rss(2 * KIB), "2.0 KiB (2048 B)");
        assert_eq!(format_rss(3 * GIB), "3.0 GiB (3221225472 B)");
    }

    fn sample_workspace(
        id: &str,
        parent: Option<&str>,
        vcs_kind: harn_protocol::VcsKind,
        branch: &str,
    ) -> Workspace {
        Workspace {
            id: WorkspaceId::try_new(id).unwrap(),
            project_id: harn_protocol::ProjectId::try_new("prj_demo").unwrap(),
            parent_workspace_id: parent.map(|p| WorkspaceId::try_new(p).unwrap()),
            name: format!("ws-{branch}"),
            vcs_kind,
            path: format!("/tmp/wt/{id}"),
            branch_or_change: branch.to_owned(),
            base_ref: "main".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 0,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        }
    }

    #[test]
    fn renders_project_and_workspace_results_human_and_json() {
        let child_ws = sample_workspace(
            "ws_child",
            Some("ws_parent"),
            harn_protocol::VcsKind::GitWorktree,
            "fix/token",
        );
        let created = WorkspaceCreateResult {
            workspace: child_ws.clone(),
        };
        let created_json = render_workspace_created(OutputFormat::Json, &created).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkspaceCreateResult>(&created_json).unwrap(),
            created
        );
        let created_human = render_workspace_created(OutputFormat::Human, &created).unwrap();
        assert!(created_human.contains("ws_child"));
        assert!(created_human.contains("vcs=git_worktree"));
        assert!(created_human.contains("branch=fix/token"));
        assert!(created_human.contains("base_ref=main"));
        assert!(created_human.contains("parent=ws_parent"));
        assert!(created_human.contains("path=/tmp/wt/ws_child"));

        let root_ws =
            sample_workspace("ws_parent", None, harn_protocol::VcsKind::GitBranch, "main");
        let list = WorkspaceListResult {
            workspaces: vec![root_ws, child_ws],
        };
        let list_human = render_workspace_list(OutputFormat::Human, &list).unwrap();
        assert!(list_human.contains("VCS"));
        assert!(list_human.contains("BRANCH"));
        assert!(list_human.contains("PARENT"));
        assert!(list_human.contains("git_branch"));
        assert!(list_human.contains("git_worktree"));
        assert!(list_human.contains("ws_parent"));

        let ws_rm = WorkspaceRemoveResult {
            removed_workspace_ids: vec![WorkspaceId::try_new("ws_parent").unwrap()],
            detached_child_ids: vec![WorkspaceId::try_new("ws_child").unwrap()],
        };
        let ws_rm_json = render_workspace_removed(OutputFormat::Json, &ws_rm).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkspaceRemoveResult>(&ws_rm_json).unwrap(),
            ws_rm
        );
        let ws_rm_human = render_workspace_removed(OutputFormat::Human, &ws_rm).unwrap();
        assert!(ws_rm_human.contains("removed_workspace_ids=[ws_parent]"));
        assert!(ws_rm_human.contains("detached_child_ids=[ws_child]"));

        let ws_rm_no_detached = WorkspaceRemoveResult {
            removed_workspace_ids: vec![WorkspaceId::try_new("ws_leaf").unwrap()],
            detached_child_ids: Vec::new(),
        };
        let ws_rm_leaf_human =
            render_workspace_removed(OutputFormat::Human, &ws_rm_no_detached).unwrap();
        assert!(ws_rm_leaf_human.contains("removed_workspace_ids=[ws_leaf]"));
        assert!(!ws_rm_leaf_human.contains("detached_child_ids"));

        let prj_rm = ProjectRemoveResult {
            project_id: harn_protocol::ProjectId::try_new("prj_demo").unwrap(),
            removed_workspace_ids: vec![
                WorkspaceId::try_new("ws_parent").unwrap(),
                WorkspaceId::try_new("ws_child").unwrap(),
            ],
        };
        let prj_rm_json = render_project_removed(OutputFormat::Json, &prj_rm).unwrap();
        assert_eq!(
            serde_json::from_str::<ProjectRemoveResult>(&prj_rm_json).unwrap(),
            prj_rm
        );
        let prj_rm_human = render_project_removed(OutputFormat::Human, &prj_rm).unwrap();
        assert!(prj_rm_human.contains("prj_demo"));
        assert!(prj_rm_human.contains("removed_workspace_ids=[ws_parent, ws_child]"));

        let prj_rm_empty = ProjectRemoveResult {
            project_id: harn_protocol::ProjectId::try_new("prj_empty").unwrap(),
            removed_workspace_ids: Vec::new(),
        };
        let prj_rm_empty_human =
            render_project_removed(OutputFormat::Human, &prj_rm_empty).unwrap();
        assert!(prj_rm_empty_human.contains("prj_empty"));
        assert!(!prj_rm_empty_human.contains("removed_workspace_ids"));
    }

    #[test]
    fn formats_approval_action_details_including_permissions_and_roots() {
        let perms = ApprovalAction::Permissions {
            cwd: Some("/repo/work".to_owned()),
            requested: serde_json::json!({ "network": { "enabled": true } }),
            reason: Some("fetch package index".to_owned()),
        };
        assert_eq!(
            format_approval_action_summary(&perms),
            r#"permissions: fetch package index (cwd=/repo/work) requested={"network":{"enabled":true}}"#
        );

        let perms_no_reason = ApprovalAction::Permissions {
            cwd: None,
            requested: serde_json::json!({ "fileSystem": { "write": ["/tmp"] } }),
            reason: None,
        };
        assert_eq!(
            format_approval_action_summary(&perms_no_reason),
            r#"permissions elevation requested={"fileSystem":{"write":["/tmp"]}}"#
        );

        let file_change = ApprovalAction::FileChange {
            changes: vec![harn_protocol::FileChangeEntry {
                path: "src/lib.rs".to_owned(),
                change: harn_protocol::FileChangeKind::Update { move_path: None },
                diff: None,
            }],
            grant_root: Some("/repo".to_owned()),
            reason: Some("apply refactor".to_owned()),
        };
        assert_eq!(
            format_approval_action_summary(&file_change),
            "file_change: src/lib.rs (grant_root=/repo) — apply refactor"
        );

        let cmd = ApprovalAction::CommandExecution {
            command: "cargo test".to_owned(),
            cwd: Some("/repo".to_owned()),
            reason: Some("verify build".to_owned()),
        };
        assert_eq!(
            format_approval_action_summary(&cmd),
            "command: cargo test (cwd=/repo) — verify build"
        );
    }

    #[test]
    fn formats_questions_with_ids_choices_and_flags() {
        let questions = vec![
            QuestionItem {
                id: "env".to_owned(),
                header: Some("Environment".to_owned()),
                question: "Target environment?".to_owned(),
                options: vec![
                    harn_protocol::QuestionOption {
                        label: "staging".to_owned(),
                        description: Some("Pre-prod".to_owned()),
                    },
                    harn_protocol::QuestionOption {
                        label: "prod".to_owned(),
                        description: None,
                    },
                ],
                allow_other: false,
                is_secret: false,
            },
            QuestionItem {
                id: "api_key".to_owned(),
                header: None,
                question: "Enter token".to_owned(),
                options: Vec::new(),
                allow_other: true,
                is_secret: true,
            },
        ];

        assert_eq!(
            format_questions_summary(&questions),
            "env: Target environment? choices=[staging | prod]; api_key: Enter token [secret] [free-text]"
        );
    }

    #[test]
    fn renders_tool_result_output_once_and_preserves_deltas_when_completed_has_no_output() {
        let thr_id = harn_protocol::ThreadId::try_new("thr_1").unwrap();
        let trn_1 = TurnId::try_new("trn_1").unwrap();
        let trn_2 = TurnId::try_new("trn_2").unwrap();
        let mk = |seq: i64, turn_id: &TurnId, payload: EventPayload| ThreadEvent {
            seq: harn_protocol::EventSeq::new(seq),
            thread_id: thr_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload,
            created_at_ms: 1_000 + seq,
        };

        let events = ThreadEventsResult {
            events: vec![
                mk(
                    1,
                    &trn_1,
                    EventPayload::ToolResult(ToolResultEvent::Delta {
                        tool_call_id: "tc_1".to_owned(),
                        delta: "chunk1 ".to_owned(),
                    }),
                ),
                mk(
                    2,
                    &trn_1,
                    EventPayload::ToolResult(ToolResultEvent::Completed {
                        tool_call_id: "tc_1".to_owned(),
                        kind: harn_protocol::ToolCallKind::CommandExecution,
                        status: ToolCallStatus::Completed,
                        output: Some("chunk1 done\n".to_owned()),
                        exit_code: Some(0),
                        duration_ms: Some(12),
                        file_changes: Vec::new(),
                        input: None,
                        auto_review: None,
                    }),
                ),
                mk(
                    3,
                    &trn_1,
                    EventPayload::ToolResult(ToolResultEvent::Completed {
                        tool_call_id: "tc_2".to_owned(),
                        kind: harn_protocol::ToolCallKind::CommandExecution,
                        status: ToolCallStatus::Failed,
                        output: Some("line 1\nline 2\n".to_owned()),
                        exit_code: Some(1),
                        duration_ms: None,
                        file_changes: Vec::new(),
                        input: None,
                        auto_review: None,
                    }),
                ),
                // Turn 2 reuses `tc_1` with stream-only output; turn 1's completion must not hide it.
                mk(
                    4,
                    &trn_2,
                    EventPayload::ToolResult(ToolResultEvent::Delta {
                        tool_call_id: "tc_1".to_owned(),
                        delta: "turn2 stream-only output".to_owned(),
                    }),
                ),
                mk(
                    5,
                    &trn_2,
                    EventPayload::ToolResult(ToolResultEvent::Completed {
                        tool_call_id: "tc_1".to_owned(),
                        kind: harn_protocol::ToolCallKind::CommandExecution,
                        status: ToolCallStatus::Completed,
                        output: None,
                        exit_code: Some(0),
                        duration_ms: None,
                        file_changes: Vec::new(),
                        input: None,
                        auto_review: None,
                    }),
                ),
            ],
        };

        let rendered = render_thread_events(OutputFormat::Human, &events).unwrap();
        assert!(!rendered.contains("[tool_result:delta] chunk1 "));
        assert!(rendered.contains("#2 [tool_result] tc_1 completed (exit=0): chunk1 done"));
        assert!(rendered.contains("#3 [tool_result] tc_2 failed (exit=1)\n  line 1\n  line 2"));
        assert!(rendered.contains("#4 [tool_result:delta] turn2 stream-only output"));
        assert!(rendered.contains("#5 [tool_result] tc_1 completed (exit=0)"));
    }
}
