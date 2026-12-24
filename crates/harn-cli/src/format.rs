//! Output formatting for `harn` subcommands (human-readable and JSON modes).

use std::fmt::Write as _;

use anyhow::{Context as _, Result};
use harn_protocol::{
    AgentActivity, ApprovalAction, ApprovalDecision, ApprovalResolution, AuthStatus,
    ContextCompactionPhase, DaemonIdentity, DispatchOrigin, EventPayload, EventSeq, Project,
    ProjectAddResult, ProjectListResult, ProjectRemoveResult, ProviderAddInstanceResult,
    ProviderHealthStatus, ProviderInstance, ProviderListInstancesResult, ProviderProbeHealthResult,
    ProviderRefreshQuotaResult, ProviderRemoveInstanceResult, QuestionConstraint, QuestionItem,
    QuotaAvailability, SubAgentActivityKind, SystemHelloResult, SystemStatusResult, Thread,
    ThreadCreateResult, ThreadDeleteResult, ThreadEventsResult, ThreadListResult,
    ThreadSendMessageResult, ThreadStatus, ToolCallEvent, ToolCallInput, ToolCallStatus,
    ToolResultEvent, WorkerBatchSummary, WorkerCancelReason, WorkerCancelResult,
    WorkerChangeReport, WorkerDeliveryState, WorkerDispatchResult, WorkerListTargetsResult,
    WorkerResultSummary, WorkerRunOutcome, WorkerRunStatus, WorkerRunSummary, WorkerRunWorkspace,
    WorkerStatusResult, WorkerWakeMode, WorkerWriteAccess, Workspace, WorkspaceCreateResult,
    WorkspaceId, WorkspaceListResult, WorkspaceRemoveResult,
};
use serde::Serialize;

use crate::cli::OutputFormat;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

pub(crate) fn render_json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string_pretty(value).context("failed to format output as json")
}

#[derive(Serialize)]
struct DaemonStatusReport<'a> {
    daemon: &'a DaemonIdentity,
    latest_event_seq: EventSeq,
    status: &'a SystemStatusResult,
}

/// Renders handshake identity and live counters in one report.
///
/// # Errors
///
/// Reports a JSON serialization failure.
pub(crate) fn render_status(
    format: OutputFormat,
    hello: &SystemHelloResult,
    status: &SystemStatusResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(&DaemonStatusReport {
            daemon: &hello.daemon,
            latest_event_seq: hello.latest_event_seq,
            status,
        }),
        OutputFormat::Human => Ok(render_human_status(hello, status)),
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
        OutputFormat::Human => Ok(format!(
            "{} root_workspace={}",
            format_project_line(&res.project),
            res.workspace.id
        )),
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

/// Formats the removed thread and any surviving children.
pub(crate) fn render_thread_deleted(
    format: OutputFormat,
    res: &ThreadDeleteResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            let mut out = format!(
                "thread deleted: {} workspace_id={}",
                res.thread_id, res.workspace_id
            );
            if !res.detached_child_ids.is_empty() {
                let detached: Vec<_> = res
                    .detached_child_ids
                    .iter()
                    .map(|id| id.as_str())
                    .collect();
                let _ = write!(out, " detached_child_ids=[{}]", detached.join(", "));
            }
            Ok(out)
        }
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

pub(crate) fn render_provider_removed(
    format: OutputFormat,
    res: &ProviderRemoveInstanceResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format!("provider removed: {}", res.instance_id)),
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

/// Lists enabled targets and the protection offered for each access mode.
pub(crate) fn render_worker_targets(
    format: OutputFormat,
    res: &WorkerListTargetsResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => {
            if res.targets.is_empty() {
                return Ok("No worker targets enabled.".into());
            }
            let mut out = String::new();
            for target in &res.targets {
                let quota = match target.quota_availability {
                    QuotaAvailability::Available => "available".into(),
                    QuotaAvailability::RateLimited {
                        earliest_reset_at_ms: Some(ms),
                    } => format!("rate_limited(reset={ms})"),
                    QuotaAvailability::RateLimited {
                        earliest_reset_at_ms: None,
                    } => "rate_limited".into(),
                    _ => "unknown".into(),
                };
                let _ = writeln!(
                    out,
                    "{} ({}) driver={} models={} quota={quota}\n  read_only={}\n  read_write={}",
                    target.provider_instance_id,
                    target.label,
                    target.driver_kind,
                    target.models.len(),
                    target.protection.read_only,
                    target.protection.read_write
                );
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

/// Shows the batch returned by a new or replayed dispatch.
pub(crate) fn render_worker_dispatched(
    format: OutputFormat,
    res: &WorkerDispatchResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_worker_batch(&res.batch)),
    }
}

/// Shows each matching batch with its current run states.
pub(crate) fn render_worker_status(
    format: OutputFormat,
    res: &WorkerStatusResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human if res.batches.is_empty() => Ok("No worker batches found.".into()),
        OutputFormat::Human => Ok(res
            .batches
            .iter()
            .map(format_worker_batch)
            .collect::<Vec<_>>()
            .join("\n")),
    }
}

/// Reports the run state observed by the cancellation request.
pub(crate) fn render_worker_cancel(
    format: OutputFormat,
    res: &WorkerCancelResult,
) -> Result<String> {
    match format {
        OutputFormat::Json => render_json(res),
        OutputFormat::Human => Ok(format_worker_run(&res.run)),
    }
}

fn format_worker_batch(batch: &WorkerBatchSummary) -> String {
    let wake = match batch.wake_mode {
        WorkerWakeMode::Manual => "manual",
        WorkerWakeMode::Auto => "auto",
        _ => "unknown",
    };
    let origin = match &batch.origin {
        DispatchOrigin::Explicit => "explicit".into(),
        DispatchOrigin::AgentTurn { source_turn_id } => format!("agent_turn({source_turn_id})"),
        _ => "unknown".into(),
    };
    let mut out = format!(
        "batch {} parent={} wake_mode={wake} origin={origin} runs={}",
        batch.batch_id,
        batch.parent_thread_id,
        batch.runs.len()
    );
    for run in &batch.runs {
        let _ = write!(out, "\n  {}", format_worker_run(run));
    }
    out
}

fn format_worker_run(run: &WorkerRunSummary) -> String {
    let workspace = match &run.workspace {
        WorkerRunWorkspace::Inherit => "inherit".into(),
        WorkerRunWorkspace::Isolated {
            branch_or_change,
            workspace_id,
            ..
        } => {
            let id = workspace_id
                .as_ref()
                .map_or("detached", WorkspaceId::as_str);
            format!("isolated({branch_or_change}, {id})")
        }
        _ => "unknown".into(),
    };
    let access = match run.write_access {
        WorkerWriteAccess::ReadOnly => "read_only",
        WorkerWriteAccess::ReadWrite => "read_write",
        _ => "unknown",
    };
    let thread = run
        .worker_thread_id
        .as_ref()
        .map_or("detached", |id| id.as_str());
    let (status, detail) = match &run.status {
        WorkerRunStatus::Running => ("running".into(), None),
        WorkerRunStatus::Settled {
            outcome, delivery, ..
        } => {
            let delivery = match delivery {
                WorkerDeliveryState::Pending => "pending",
                WorkerDeliveryState::Claimed { .. } => "claimed",
                WorkerDeliveryState::UncertainDelivery { .. } => "uncertain_delivery",
                WorkerDeliveryState::Submitted { .. } => "submitted",
                _ => "unknown",
            };
            let (head, detail) = format_worker_outcome(outcome);
            (format!("{head} delivery={delivery}"), detail)
        }
        _ => ("unknown".into(), None),
    };
    let mut out = format!(
        "run {} status={status} workspace={workspace} write_access={access} provider={}/{} thread={thread}",
        run.run_id, run.provider.label, run.provider.driver_kind
    );
    if let Some(detail) = detail {
        let _ = write!(out, " {detail}");
    }
    out
}

fn inline_text(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn format_worker_outcome(outcome: &WorkerRunOutcome) -> (String, Option<String>) {
    match outcome {
        WorkerRunOutcome::Completed {
            summary, changes, ..
        } => {
            let mut detail = String::new();
            match changes {
                WorkerChangeReport::Summary(diff) => {
                    let _ = write!(
                        detail,
                        "changes={} files (+{}/-{})",
                        diff.total_files, diff.total_additions, diff.total_deletions
                    );
                    if diff.is_truncated {
                        detail.push_str(" truncated");
                    }
                    detail.push(' ');
                }
                WorkerChangeReport::Unavailable { reason } => {
                    let _ = write!(
                        detail,
                        "changes=unavailable({}) ",
                        inline_text(reason.trim())
                    );
                }
                WorkerChangeReport::NotTracked => {}
                _ => detail.push_str("changes=unknown "),
            }
            match summary {
                WorkerResultSummary::Text { text, truncated } => {
                    let _ = write!(detail, "summary={}", inline_text(text));
                    if *truncated {
                        detail.push_str(" [truncated]");
                    }
                }
                WorkerResultSummary::EmptyAfterDenial { denied_tool_count } => {
                    let _ = write!(detail, "summary=empty_after_denial({denied_tool_count})");
                }
                WorkerResultSummary::Empty => detail.push_str("summary=empty"),
                _ => detail.push_str("summary=unknown"),
            }
            ("completed".into(), Some(detail))
        }
        WorkerRunOutcome::Failed { code, message } => {
            let detail = (!message.trim().is_empty())
                .then(|| format!("message={}", inline_text(message.trim())));
            (format!("failed({code})"), detail)
        }
        WorkerRunOutcome::Cancelled { reason } => {
            let reason = match reason {
                WorkerCancelReason::UserStopAll => "user_stop_all",
                WorkerCancelReason::WorkerCancel => "worker_cancel",
                WorkerCancelReason::WorkspaceRemoved => "workspace_removed",
                WorkerCancelReason::ParentRemoved => "parent_removed",
                _ => "unknown",
            };
            (format!("cancelled({reason})"), None)
        }
        _ => ("unknown".into(), None),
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
            let mut out = String::new();
            for event in &res.events {
                let detail = format_event_detail(&event.payload);
                let _ = writeln!(out, "#{} [{}] {}", event.seq, event.kind(), detail);
            }
            if let Some(last) = res.events.last() {
                let _ = writeln!(out, "-- cursor: --after {}", last.seq);
            }
            Ok(out.trim_end().to_owned())
        }
    }
}

pub(crate) fn format_event_detail(payload: &EventPayload) -> String {
    match payload {
        EventPayload::UserMessage(ev) => ev.text.clone(),
        EventPayload::AssistantMessage(ev) => ev.text.clone(),
        EventPayload::Reasoning(ev) => ev.summary_parts.join(" "),
        EventPayload::PlanUpdated(ev) => {
            let mut parts = vec![format!("{} step(s)", ev.steps.len())];
            if let Some(expl) = ev.explanation.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(expl.trim().to_owned());
            }
            parts.join(" — ")
        }
        EventPayload::AgentActivity(ev) => format_agent_activity_detail(&ev.activity),
        EventPayload::ToolCall(ev) => format_tool_call_summary(ev),
        EventPayload::ToolResult(ToolResultEvent {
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
        EventPayload::QuestionAsked(ev) => match ev.message.as_deref().map(str::trim) {
            Some(msg) if !msg.is_empty() => format!(
                "approval_id={} {msg} — {}",
                ev.approval_id,
                format_questions_summary(&ev.questions)
            ),
            _ => format!(
                "approval_id={} {}",
                ev.approval_id,
                format_questions_summary(&ev.questions)
            ),
        },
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
        EventPayload::WorkerDispatched(ev) => {
            format!("{} workers in {}", ev.runs.len(), ev.batch_id)
        }
        EventPayload::WorkerBrief(ev) => ev.brief.clone(),
        EventPayload::WorkerWake(ev) => format!("{} worker results", ev.runs.len()),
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

fn format_constraint_tag(constraint: &QuestionConstraint) -> String {
    let range = |min: Option<String>, max: Option<String>| match (min, max) {
        (Some(lo), Some(hi)) => format!(" {lo}..={hi}"),
        (Some(lo), None) => format!(" >={lo}"),
        (None, Some(hi)) => format!(" <={hi}"),
        (None, None) => String::new(),
    };
    match constraint {
        QuestionConstraint::Text {
            min_length,
            max_length,
        } => match (min_length, max_length) {
            (Some(lo), Some(hi)) => format!("[{lo}..={hi} chars]"),
            (Some(lo), None) => format!("[>={lo} chars]"),
            (None, Some(hi)) => format!("[<={hi} chars]"),
            (None, None) => "[text]".to_owned(),
        },
        QuestionConstraint::Integer { min, max } => format!(
            "[integer{}]",
            range(min.map(|v| v.to_string()), max.map(|v| v.to_string()))
        ),
        QuestionConstraint::Number { min, max } => format!(
            "[number{}]",
            range(min.map(|v| v.to_string()), max.map(|v| v.to_string()))
        ),
        QuestionConstraint::Selection {
            min_items,
            max_items,
        } => match (min_items, max_items) {
            (Some(lo), Some(hi)) => format!("[{lo}..={hi} items]"),
            (Some(lo), None) => format!("[>={lo} items]"),
            (None, Some(hi)) => format!("[<={hi} items]"),
            (None, None) => String::new(),
        },
        _ => String::new(),
    }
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
    match item.required {
        Some(true) => out.push_str(" [required]"),
        Some(false) => out.push_str(" [optional]"),
        None => {}
    }
    if item.allow_multiple {
        out.push_str(" [multiple]");
    }
    if item.is_secret {
        out.push_str(" [secret]");
    }
    if item.allow_other {
        out.push_str(" [free-text]");
    }
    if let Some(constraint) = &item.constraint {
        let tag = format_constraint_tag(constraint);
        if !tag.is_empty() {
            let _ = write!(out, " {tag}");
        }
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

fn render_human_status(hello: &SystemHelloResult, status: &SystemStatusResult) -> String {
    let daemon = &hello.daemon;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "harnd v{} ({}/{})",
        daemon.version, daemon.host_os, daemon.host_arch
    );
    let _ = writeln!(out, "instance_id: {}", daemon.instance_id);
    let _ = writeln!(out, "pid: {}", daemon.pid);
    let _ = writeln!(out, "data_dir: {}", daemon.data_dir);
    let _ = writeln!(out, "socket_path: {}", daemon.socket_path);
    let _ = writeln!(out, "executable_path: {}", daemon.executable_path);
    let _ = writeln!(
        out,
        "ws_listen: {}",
        daemon.ws_listen.as_deref().unwrap_or("Disabled")
    );
    let _ = writeln!(out, "launch_origin: {}", daemon.launch_origin);
    let _ = writeln!(out, "logging: {}", daemon.logging);
    let _ = writeln!(out, "events: seq {}", hello.latest_event_seq);
    let _ = writeln!(
        out,
        "focus: needs_decision={} ready={} error={}",
        status.focus_counts.needs_decision, status.focus_counts.ready, status.focus_counts.error
    );
    let _ = writeln!(out, "active_turns: {}", status.active_turns);
    let _ = writeln!(
        out,
        "memory_rss: {}",
        status
            .memory_rss_bytes
            .map_or_else(|| "Unavailable".to_owned(), format_rss)
    );
    let _ = write!(
        out,
        "cgroup_v2: {}",
        match status.cgroup_available {
            None => "Unsupported",
            Some(true) => "Available",
            Some(false) => "Unavailable",
        }
    );
    out
}

fn format_rss(bytes: u64) -> String {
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
    use harn_protocol::{
        DriverKind, EventSeq, FocusCounts, WorkerDiffSummary, WorkerProtectionNotes,
        WorkerProviderSnapshot, WorkerTarget,
    };

    use super::*;

    #[test]
    fn renders_worker_targets_with_quota_and_protection() {
        let mut res = WorkerListTargetsResult { targets: vec![] };
        assert_eq!(
            render_worker_targets(OutputFormat::Human, &res).unwrap(),
            "No worker targets enabled."
        );
        res.targets.push(WorkerTarget {
            provider_instance_id: "a".parse().unwrap(),
            driver_kind: DriverKind::Codex,
            label: "Account".into(),
            protection: WorkerProtectionNotes {
                read_only: "review".into(),
                read_write: "edit".into(),
            },
            models: vec![],
            quota_availability: QuotaAvailability::Unknown,
        });
        for (quota, expected) in [
            (QuotaAvailability::Unknown, "unknown"),
            (QuotaAvailability::Available, "available"),
            (
                QuotaAvailability::RateLimited {
                    earliest_reset_at_ms: None,
                },
                "rate_limited",
            ),
            (
                QuotaAvailability::RateLimited {
                    earliest_reset_at_ms: Some(123),
                },
                "rate_limited(reset=123)",
            ),
        ] {
            res.targets[0].quota_availability = quota;
            assert_eq!(
                render_worker_targets(OutputFormat::Human, &res).unwrap(),
                format!(
                    "a (Account) driver=codex models=0 quota={expected}\n  read_only=review\n  read_write=edit"
                )
            );
        }
        assert_eq!(
            render_worker_targets(OutputFormat::Json, &res).unwrap(),
            render_json(&res).unwrap()
        );
    }

    fn worker_run(id: &str, status: WorkerRunStatus) -> WorkerRunSummary {
        WorkerRunSummary {
            run_id: id.parse().unwrap(),
            worker_thread_id: None,
            child_turn_id: format!("turn_{id}").parse().unwrap(),
            workspace: WorkerRunWorkspace::Isolated {
                workspace_id: None,
                branch_or_change: "topic".into(),
                base_ref: "base".into(),
            },
            write_access: WorkerWriteAccess::ReadWrite,
            provider: WorkerProviderSnapshot {
                instance_id: None,
                driver_kind: DriverKind::Codex,
                label: "Account".into(),
            },
            brief: "fix".into(),
            status,
            created_at_ms: 1,
        }
    }

    #[test]
    fn renders_worker_batches_and_cancelled_run() {
        let mut status = WorkerStatusResult { batches: vec![] };
        assert_eq!(
            render_worker_status(OutputFormat::Human, &status).unwrap(),
            "No worker batches found."
        );
        let settled = |outcome, delivery| WorkerRunStatus::Settled {
            outcome,
            delivery,
            settled_at_ms: 2,
        };
        let completed = |summary, changes| WorkerRunOutcome::Completed {
            summary,
            changes,
            usage: None,
        };
        let mut active = worker_run("r1", WorkerRunStatus::Running);
        active.workspace = WorkerRunWorkspace::Inherit;
        active.write_access = WorkerWriteAccess::ReadOnly;
        active.worker_thread_id = Some("child".parse().unwrap());
        let done = worker_run(
            "r2",
            settled(
                completed(
                    WorkerResultSummary::Text {
                        text: "first\nsecond".into(),
                        truncated: true,
                    },
                    WorkerChangeReport::Summary(WorkerDiffSummary {
                        total_files: 3,
                        total_additions: 7,
                        total_deletions: 2,
                        is_truncated: true,
                        files: vec![],
                    }),
                ),
                WorkerDeliveryState::Pending,
            ),
        );
        let denied = worker_run(
            "r3",
            settled(
                completed(
                    WorkerResultSummary::EmptyAfterDenial {
                        denied_tool_count: 2,
                    },
                    WorkerChangeReport::Unavailable {
                        reason: "missing\nrepo".into(),
                    },
                ),
                WorkerDeliveryState::Claimed {
                    parent_turn_id: "t".parse().unwrap(),
                },
            ),
        );
        let failed = worker_run(
            "r4",
            settled(
                WorkerRunOutcome::Failed {
                    code: "boom".into(),
                    message: "line1\nline2".into(),
                },
                WorkerDeliveryState::UncertainDelivery {
                    parent_turn_id: "t".parse().unwrap(),
                },
            ),
        );
        let cancel = WorkerCancelResult {
            run: worker_run(
                "r5",
                settled(
                    WorkerRunOutcome::Cancelled {
                        reason: WorkerCancelReason::WorkerCancel,
                    },
                    WorkerDeliveryState::Submitted {
                        parent_turn_id: "t".parse().unwrap(),
                    },
                ),
            ),
        };
        let dispatch = WorkerDispatchResult {
            batch: WorkerBatchSummary {
                batch_id: "b".parse().unwrap(),
                parent_thread_id: "p".parse().unwrap(),
                workspace_id: "ws".parse().unwrap(),
                origin: DispatchOrigin::AgentTurn {
                    source_turn_id: "src".parse().unwrap(),
                },
                wake_mode: WorkerWakeMode::Auto,
                created_at_ms: 1,
                runs: vec![active, done, denied, failed, cancel.run.clone()],
            },
        };
        status.batches.push(dispatch.batch.clone());
        let text = render_worker_status(OutputFormat::Human, &status).unwrap();
        assert_eq!(
            text,
            render_worker_dispatched(OutputFormat::Human, &dispatch).unwrap()
        );
        assert_eq!(text.lines().count(), 6);
        let isolated = "workspace=isolated(topic, detached) write_access=read_write provider=Account/codex thread=detached";
        for line in [
            "batch b parent=p wake_mode=auto origin=agent_turn(src) runs=5".to_owned(),
            "run r1 status=running workspace=inherit write_access=read_only provider=Account/codex thread=child".to_owned(),
            format!(
                "run r2 status=completed delivery=pending {isolated} changes=3 files (+7/-2) truncated summary=first second [truncated]"
            ),
            format!(
                "run r3 status=completed delivery=claimed {isolated} changes=unavailable(missing repo) summary=empty_after_denial(2)"
            ),
            format!("run r4 status=failed(boom) delivery=uncertain_delivery {isolated} message=line1 line2"),
            format!("run r5 status=cancelled(worker_cancel) delivery=submitted {isolated}"),
        ] {
            assert!(text.contains(&line), "{line:?} missing in {text}");
        }
        assert_eq!(
            render_worker_cancel(OutputFormat::Human, &cancel).unwrap(),
            text.lines().last().unwrap().trim()
        );
        assert_eq!(
            render_worker_status(OutputFormat::Json, &status).unwrap(),
            render_json(&status).unwrap()
        );
        assert_eq!(
            render_worker_dispatched(OutputFormat::Json, &dispatch).unwrap(),
            render_json(&dispatch).unwrap()
        );
        assert_eq!(
            render_worker_cancel(OutputFormat::Json, &cancel).unwrap(),
            render_json(&cancel).unwrap()
        );
    }

    #[test]
    fn renders_deleted_thread_with_optional_children() {
        let mut res = ThreadDeleteResult {
            thread_id: harn_protocol::ThreadId::try_new("thr_a").unwrap(),
            workspace_id: WorkspaceId::try_new("ws_a").unwrap(),
            detached_child_ids: vec![],
        };
        assert_eq!(
            render_thread_deleted(OutputFormat::Human, &res).unwrap(),
            "thread deleted: thr_a workspace_id=ws_a"
        );
        res.detached_child_ids
            .push(harn_protocol::ThreadId::try_new("thr_b").unwrap());
        assert_eq!(
            render_thread_deleted(OutputFormat::Human, &res).unwrap(),
            "thread deleted: thr_a workspace_id=ws_a detached_child_ids=[thr_b]"
        );
        assert_eq!(
            serde_json::from_str::<ThreadDeleteResult>(
                &render_thread_deleted(OutputFormat::Json, &res).unwrap()
            )
            .unwrap(),
            res
        );
    }

    fn sample_hello() -> SystemHelloResult {
        SystemHelloResult {
            daemon: harn_protocol::DaemonIdentity {
                instance_id: harn_protocol::DaemonInstanceId::try_new("dmon_test").unwrap(),
                version: "0.1.0".to_owned(),
                host_arch: "x86_64".to_owned(),
                host_os: "linux".to_owned(),
                pid: 123,
                data_dir: "/tmp/harn".into(),
                socket_path: "/tmp/harnd.sock".into(),
                executable_path: "/bin/harnd".into(),
                ws_listen: None,
                launch_origin: harn_protocol::LaunchOrigin::Manual,
                logging: harn_protocol::DaemonLogging::Stderr,
            },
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
            memory_rss_bytes: Some(12 * MIB + 512 * KIB),
            cgroup_available: Some(true),
        }
    }

    #[test]
    fn renders_one_composed_daemon_report() {
        let rendered =
            render_status(OutputFormat::Json, &sample_hello(), &sample_status()).unwrap();

        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"daemon":sample_hello().daemon,"latest_event_seq":42,"status":sample_status()})
        );
    }

    #[test]
    fn renders_human_summary_with_all_fields() {
        let rendered =
            render_status(OutputFormat::Human, &sample_hello(), &sample_status()).unwrap();

        assert!(rendered.contains("harnd v0.1.0 (linux/x86_64)"));
        for field in [
            "socket_path: /tmp/harnd.sock",
            "instance_id: dmon_test",
            "pid: 123",
            "data_dir: /tmp/harn",
            "executable_path: /bin/harnd",
            "ws_listen: Disabled",
            "launch_origin: manual",
            "logging: stderr",
        ] {
            assert!(rendered.contains(field), "{field} missing in {rendered}");
        }
        assert!(rendered.contains("events: seq 42"));
        assert!(rendered.contains("focus: needs_decision=1 ready=2 error=3"));
        assert!(rendered.contains("active_turns: 0"));
        assert!(rendered.contains("memory_rss: 12.5 MiB (13107200 B)"));
        assert!(rendered.contains("cgroup_v2: Available"));
    }

    #[test]
    fn formats_rss_thresholds_cleanly() {
        let mut status = sample_status();
        status.memory_rss_bytes = None;
        status.cgroup_available = None;
        let rendered = render_human_status(&sample_hello(), &status);
        assert!(rendered.contains("memory_rss: Unavailable"));
        assert!(rendered.contains("cgroup_v2: Unsupported"));
        status.cgroup_available = Some(false);
        assert!(render_human_status(&sample_hello(), &status).contains("cgroup_v2: Unavailable"));
        assert_eq!(format_rss(0), "0 B");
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

        let root_ws = sample_workspace(
            "ws_parent",
            None,
            harn_protocol::VcsKind::ProjectFolder,
            "main",
        );
        let list = WorkspaceListResult {
            workspaces: vec![root_ws, child_ws],
        };
        let list_human = render_workspace_list(OutputFormat::Human, &list).unwrap();
        assert!(list_human.contains("VCS"));
        assert!(list_human.contains("BRANCH"));
        assert!(list_human.contains("PARENT"));
        assert!(list_human.contains("project_folder"));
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
                allow_multiple: true,
                is_secret: false,
                required: Some(false),
                constraint: Some(QuestionConstraint::Selection {
                    min_items: Some(1),
                    max_items: Some(2),
                }),
            },
            QuestionItem {
                id: "api_key".to_owned(),
                header: None,
                question: "Enter token".to_owned(),
                options: Vec::new(),
                allow_other: true,
                allow_multiple: false,
                is_secret: true,
                required: Some(true),
                constraint: Some(QuestionConstraint::Text {
                    min_length: Some(2),
                    max_length: Some(8),
                }),
            },
        ];

        assert_eq!(
            format_questions_summary(&questions),
            "env: Target environment? choices=[staging | prod] [optional] [multiple] [1..=2 items]; api_key: Enter token [required] [secret] [free-text] [2..=8 chars]"
        );

        let extra = vec![
            QuestionItem {
                id: "retries".to_owned(),
                header: None,
                question: "Retry count?".to_owned(),
                options: Vec::new(),
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: Some(true),
                constraint: Some(QuestionConstraint::Integer {
                    min: Some(1),
                    max: Some(3),
                }),
            },
            QuestionItem {
                id: "ratio".to_owned(),
                header: None,
                question: "Sample ratio?".to_owned(),
                options: Vec::new(),
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: Some(false),
                constraint: Some(QuestionConstraint::Number {
                    min: harn_protocol::FiniteF64::try_new(0.5),
                    max: None,
                }),
            },
            QuestionItem {
                id: "note".to_owned(),
                header: None,
                question: "Note".to_owned(),
                options: Vec::new(),
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: None,
                constraint: Some(QuestionConstraint::Text {
                    min_length: None,
                    max_length: None,
                }),
            },
            QuestionItem {
                id: "tags".to_owned(),
                header: None,
                question: "Tags".to_owned(),
                options: Vec::new(),
                allow_other: false,
                allow_multiple: true,
                is_secret: false,
                required: None,
                constraint: Some(QuestionConstraint::Selection {
                    min_items: None,
                    max_items: None,
                }),
            },
        ];
        assert_eq!(
            format_questions_summary(&extra),
            "retries: Retry count? [required] [free-text] [integer 1..=3]; ratio: Sample ratio? [optional] [free-text] [number >=0.5]; note: Note [free-text] [text]; tags: Tags [multiple]"
        );

        let thr_id = harn_protocol::ThreadId::try_new("thr_q").unwrap();
        let events = ThreadEventsResult {
            has_more: false,
            events: vec![harn_protocol::ThreadEvent {
                seq: harn_protocol::EventSeq::new(1),
                thread_id: thr_id,
                turn_id: None,
                payload: EventPayload::QuestionAsked(harn_protocol::QuestionAskedEvent {
                    approval_id: harn_protocol::ApprovalId::try_new("apr_q").unwrap(),
                    tool_call_id: None,
                    message: Some("Configure staging".to_owned()),
                    is_blocking: true,
                    questions: extra,
                }),
                created_at_ms: 1_000,
            }],
        };
        let rendered = render_thread_events(OutputFormat::Human, &events).unwrap();
        assert!(
            rendered.contains("approval_id=apr_q Configure staging — retries: Retry count?"),
            "unexpected rendered output: {rendered}"
        );
    }

    #[test]
    fn renders_tool_results_with_and_without_output() {
        use harn_protocol::{ThreadEvent, TurnId};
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
            has_more: false,
            events: vec![
                mk(
                    2,
                    &trn_1,
                    EventPayload::ToolResult(ToolResultEvent {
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
                    EventPayload::ToolResult(ToolResultEvent {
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
                mk(
                    5,
                    &trn_2,
                    EventPayload::ToolResult(ToolResultEvent {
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
        assert!(rendered.contains("#2 [tool_result] tc_1 completed (exit=0): chunk1 done"));
        assert!(rendered.contains("#3 [tool_result] tc_2 failed (exit=1)\n  line 1\n  line 2"));
        assert!(rendered.contains("#5 [tool_result] tc_1 completed (exit=0)"));
    }
}
