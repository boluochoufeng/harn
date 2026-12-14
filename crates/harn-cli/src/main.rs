//! `harn` CLI entrypoint.

mod cli;
mod client;
mod format;

use std::path::Path;

use anyhow::{Context as _, Result};
use harn_protocol::{
    AssistantMessageEvent, EventAppendedNotification, EventPayload, EventSeq, HomeIsolation,
    NOTIF_EVENT_APPENDED, ProbeFreshness, ProjectAddParams, ProjectListParams, ProjectRemoveParams,
    ProviderAddInstanceParams, ProviderProbeHealthParams, ProviderRefreshQuotaParams,
    ThreadAnswerQuestionParams, ThreadCancelTurnParams, ThreadCreateParams, ThreadEventsParams,
    ThreadId, ThreadListParams, ThreadMarkReadParams, ThreadResolveApprovalParams,
    ThreadSendMessageParams, TurnId, WorkspaceCreateParams, WorkspaceListParams,
    WorkspaceRegisterLocalParams, WorkspaceRemoveParams,
};

use crate::cli::{Command, FollowMode, OutputFormat, parse_args, resolve_socket_path};
use crate::client::DaemonClient;
use crate::format::{
    format_agent_activity_detail, format_approval_action_summary, format_questions_summary,
    format_tool_call_summary, render_json, render_project_added, render_project_list,
    render_project_removed, render_provider_added, render_provider_list, render_provider_probe,
    render_provider_quota, render_send_result, render_status, render_thread_created,
    render_thread_events, render_thread_list, render_workspace_created, render_workspace_list,
    render_workspace_registered, render_workspace_removed,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    match parse_args(std::env::args_os().skip(1))? {
        Command::Help(usage) => {
            println!("{usage}");
            Ok(())
        }
        Command::Version => {
            println!("harn {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Status { format, socket } => {
            let socket_path = resolve_socket_path(socket)?;
            let (mut client, hello) = DaemonClient::connect(&socket_path).await?;
            let status = client.status().await?;
            println!("{}", render_status(format, &socket_path, &hello, &status)?);
            Ok(())
        }
        cmd @ (Command::ProjectList { .. }
        | Command::ProjectAdd { .. }
        | Command::ProjectRemove { .. }) => run_project(cmd).await,
        cmd @ (Command::WorkspaceList { .. }
        | Command::WorkspaceCreate { .. }
        | Command::WorkspaceRemove { .. }
        | Command::WorkspaceRegister { .. }) => run_workspace(cmd).await,
        cmd @ (Command::ProviderList { .. }
        | Command::ProviderAdd { .. }
        | Command::ProviderProbe { .. }
        | Command::ProviderQuota { .. }) => run_provider(cmd).await,
        cmd => run_thread(cmd).await,
    }
}

async fn connect_for_socket(socket: Option<std::path::PathBuf>) -> Result<DaemonClient> {
    let socket_path = resolve_socket_path(socket)?;
    let (client, _) = DaemonClient::connect(&socket_path).await?;
    Ok(client)
}

fn resolve_local_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("path must not be empty");
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Ok(trimmed.to_owned());
    }
    let cwd = std::env::current_dir().context("failed to determine current working directory")?;
    let joined = cwd.join(path);
    joined
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("resolved path is not valid utf-8: {}", joined.display()))
}

async fn run_project(command: Command) -> Result<()> {
    match command {
        Command::ProjectList { format, socket } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client.project_list(&ProjectListParams::default()).await?;
            println!("{}", render_project_list(format, &res)?);
        }
        Command::ProjectAdd {
            root_path,
            name,
            default_base_ref,
            format,
            socket,
        } => {
            let root_path = resolve_local_path(&root_path)?;
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .project_add(&ProjectAddParams {
                    root_path,
                    name,
                    default_base_ref,
                })
                .await?;
            println!("{}", render_project_added(format, &res)?);
        }
        Command::ProjectRemove {
            project_id,
            remove_mode,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .project_remove(&ProjectRemoveParams {
                    project_id,
                    remove_mode,
                })
                .await?;
            println!("{}", render_project_removed(format, &res)?);
        }
        _ => unreachable!("dispatched only for project commands"),
    }
    Ok(())
}

async fn run_workspace(command: Command) -> Result<()> {
    match command {
        Command::WorkspaceList {
            project_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .workspace_list(&WorkspaceListParams { project_id })
                .await?;
            println!("{}", render_workspace_list(format, &res)?);
        }
        Command::WorkspaceCreate {
            project_id,
            name,
            mode,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .workspace_create(&WorkspaceCreateParams {
                    project_id,
                    name,
                    mode,
                })
                .await?;
            println!("{}", render_workspace_created(format, &res)?);
        }
        Command::WorkspaceRemove {
            workspace_id,
            remove_mode,
            child_policy,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .workspace_remove(&WorkspaceRemoveParams {
                    workspace_id,
                    remove_mode,
                    child_policy,
                })
                .await?;
            println!("{}", render_workspace_removed(format, &res)?);
        }
        Command::WorkspaceRegister {
            project_id,
            path,
            name,
            branch_or_change,
            base_ref,
            format,
            socket,
        } => {
            let path = resolve_local_path(&path)?;
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .workspace_register_local(&WorkspaceRegisterLocalParams {
                    project_id,
                    path,
                    name,
                    branch_or_change,
                    base_ref,
                })
                .await?;
            println!("{}", render_workspace_registered(format, &res)?);
        }
        _ => unreachable!("dispatched only for workspace commands"),
    }
    Ok(())
}

async fn run_provider(command: Command) -> Result<()> {
    match command {
        Command::ProviderList { format, socket } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client.provider_list_instances().await?;
            println!("{}", render_provider_list(format, &res)?);
        }
        Command::ProviderAdd {
            driver_kind,
            label,
            acp_registry_id,
            isolation,
            format,
            socket,
        } => {
            let isolation = match isolation {
                HomeIsolation::Custom { path } => HomeIsolation::Custom {
                    path: resolve_local_path(&path)?,
                },
                other => other,
            };
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .provider_add_instance(&ProviderAddInstanceParams {
                    driver_kind,
                    label,
                    acp_registry_id,
                    isolation,
                })
                .await?;
            println!("{}", render_provider_added(format, &res)?);
        }
        Command::ProviderProbe {
            instance_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .provider_probe_health(&ProviderProbeHealthParams {
                    instance_id,
                    model_id: None,
                    freshness: ProbeFreshness::ForceRefresh,
                })
                .await?;
            println!("{}", render_provider_probe(format, &res)?);
        }
        Command::ProviderQuota {
            instance_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .provider_refresh_quota(&ProviderRefreshQuotaParams { instance_id })
                .await?;
            println!("{}", render_provider_quota(format, &res)?);
        }
        _ => unreachable!("dispatched only for provider commands"),
    }
    Ok(())
}

async fn run_thread(command: Command) -> Result<()> {
    match command {
        Command::ThreadList {
            workspace_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_list(&ThreadListParams { workspace_id })
                .await?;
            println!("{}", render_thread_list(format, &res)?);
        }
        Command::ThreadNew {
            workspace_id,
            provider_instance_id,
            model_id,
            permission_mode,
            title,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_create(&ThreadCreateParams {
                    workspace_id,
                    provider_instance_id,
                    model_id,
                    permission_mode,
                    title,
                })
                .await?;
            println!("{}", render_thread_created(format, &res)?);
        }
        Command::ThreadSend {
            thread_id,
            message,
            follow,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_send_message(&ThreadSendMessageParams {
                    thread_id: thread_id.clone(),
                    text: message,
                    context: None,
                    reasoning_effort: None,
                })
                .await?;
            match follow {
                FollowMode::Immediate => println!("{}", render_send_result(format, &res)?),
                FollowMode::Follow => {
                    follow_turn(&mut client, &thread_id, &res.turn_id, res.event_seq, format)
                        .await?;
                }
            }
        }
        Command::ThreadRead {
            thread_id,
            after_seq,
            limit,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_events(&ThreadEventsParams {
                    thread_id,
                    after_seq,
                    limit,
                })
                .await?;
            println!("{}", render_thread_events(format, &res)?);
        }
        cmd => run_thread_mutation(cmd).await?,
    }
    Ok(())
}

async fn run_thread_mutation(command: Command) -> Result<()> {
    match command {
        Command::ThreadApprove {
            thread_id,
            approval_id,
            decision,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_resolve_approval(&ThreadResolveApprovalParams {
                    thread_id,
                    approval_id,
                    decision,
                })
                .await?;
            print_ok_or_json(format, &res, "approval resolved")?;
        }
        Command::ThreadAnswer {
            thread_id,
            approval_id,
            answers,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_answer_question(&ThreadAnswerQuestionParams {
                    thread_id,
                    approval_id,
                    answers,
                })
                .await?;
            print_ok_or_json(format, &res, "question answered")?;
        }
        Command::ThreadCancel {
            thread_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_cancel_turn(&ThreadCancelTurnParams { thread_id })
                .await?;
            print_ok_or_json(format, &res, "turn cancel requested")?;
        }
        Command::ThreadMarkRead {
            thread_id,
            format,
            socket,
        } => {
            let mut client = connect_for_socket(socket).await?;
            let res = client
                .thread_mark_read(&ThreadMarkReadParams { thread_id })
                .await?;
            print_ok_or_json(format, &res, "thread marked read")?;
        }
        _ => unreachable!("dispatched only for thread mutation commands"),
    }
    Ok(())
}

fn print_ok_or_json<T: serde::Serialize>(
    format: OutputFormat,
    value: &T,
    human_msg: &str,
) -> Result<()> {
    match format {
        OutputFormat::Json => println!("{}", render_json(value)?),
        OutputFormat::Human => println!("{human_msg}"),
    }
    Ok(())
}

async fn follow_turn(
    client: &mut DaemonClient,
    thread_id: &ThreadId,
    turn_id: &TurnId,
    user_event_seq: EventSeq,
    format: OutputFormat,
) -> Result<()> {
    let replay_after = EventSeq::new(user_event_seq.as_i64().saturating_sub(1));
    let _ = client.subscribe_events(replay_after, None).await?;

    let mut streamed_assistant_delta = false;
    let mut stdout = std::io::stdout();

    loop {
        let notif = tokio::select! {
            res = client.next_notification() => res?,
            _ = tokio::signal::ctrl_c() => break,
        };
        let Some(notif) = notif else {
            anyhow::bail!("harnd closed event stream before turn {turn_id} finished");
        };
        if notif.method != NOTIF_EVENT_APPENDED {
            continue;
        }
        let Some(params) = notif.params else {
            continue;
        };
        let event: EventAppendedNotification =
            serde_json::from_value(params).context("failed to decode event.appended payload")?;
        if &event.thread_id != thread_id || event.turn_id.as_ref() != Some(turn_id) {
            continue;
        }

        match format {
            OutputFormat::Json => {
                println!(
                    "{}",
                    serde_json::to_string(&event).context("failed to encode event json line")?
                );
            }
            OutputFormat::Human => {
                render_human_follow_event(&mut stdout, &event, &mut streamed_assistant_delta)?;
            }
        }

        match follow_stop_outcome(&event) {
            FollowStop::Continue => {}
            FollowStop::Done => break,
            FollowStop::Failed { code, message } => {
                anyhow::bail!("turn {turn_id} failed ({code}): {message}");
            }
        }
    }

    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum FollowStop {
    Continue,
    Done,
    Failed { code: String, message: String },
}

fn render_human_follow_event<W: std::io::Write>(
    stdout: &mut W,
    event: &EventAppendedNotification,
    streamed_assistant_delta: &mut bool,
) -> Result<()> {
    let flush_delta_newline = |out: &mut W, streamed: &mut bool| -> std::io::Result<()> {
        if *streamed {
            writeln!(out)?;
            *streamed = false;
        }
        Ok(())
    };

    match &event.payload {
        EventPayload::AssistantMessage(AssistantMessageEvent::Delta { delta, .. }) => {
            write!(stdout, "{delta}")?;
            stdout.flush()?;
            *streamed_assistant_delta = true;
        }
        EventPayload::AssistantMessage(AssistantMessageEvent::Completed { text, .. }) => {
            if *streamed_assistant_delta {
                writeln!(stdout)?;
                *streamed_assistant_delta = false;
            } else {
                writeln!(stdout, "{text}")?;
            }
        }
        EventPayload::ToolCall(tc) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            writeln!(stdout, "[tool] {}", format_tool_call_summary(tc))?;
        }
        EventPayload::AgentActivity(act) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            writeln!(
                stdout,
                "[activity] {}",
                format_agent_activity_detail(&act.activity)
            )?;
        }
        EventPayload::ApprovalRequested(req) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            writeln!(
                stdout,
                "[needs_decision] approval_id={} {}",
                req.approval_id,
                format_approval_action_summary(&req.action)
            )?;
        }
        EventPayload::QuestionAsked(q) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            let label = if q.is_blocking {
                "[needs_decision] question"
            } else {
                "[question]"
            };
            writeln!(
                stdout,
                "{label} approval_id={} {}",
                q.approval_id,
                format_questions_summary(&q.questions)
            )?;
        }
        EventPayload::Error(err) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            writeln!(stdout, "[error] {}: {}", err.code, err.message)?;
        }
        EventPayload::TurnCompleted(_) => flush_delta_newline(stdout, streamed_assistant_delta)?,
        EventPayload::TurnCancelled(_) => {
            flush_delta_newline(stdout, streamed_assistant_delta)?;
            writeln!(stdout, "[turn cancelled]")?;
        }
        _ => {}
    }
    Ok(())
}

fn follow_stop_outcome(event: &EventAppendedNotification) -> FollowStop {
    match &event.payload {
        EventPayload::Error(err) if !err.transient => FollowStop::Failed {
            code: err.code.clone(),
            message: err.message.clone(),
        },
        EventPayload::ApprovalRequested(_)
        | EventPayload::TurnCompleted(_)
        | EventPayload::TurnCancelled(_) => FollowStop::Done,
        EventPayload::QuestionAsked(q) if q.is_blocking => FollowStop::Done,
        _ => FollowStop::Continue,
    }
}

#[cfg(test)]
mod tests {
    use harn_protocol::{
        AgentActivity, AgentActivityEvent, ApprovalAction, ApprovalId, ApprovalRequestedEvent,
        ContextCompactionPhase, ErrorEvent, QuestionAskedEvent, QuestionItem, ToolCallEvent,
        ToolCallInput, ToolCallKind, TurnCancelledEvent, TurnCompletedEvent, WorkspaceId,
    };

    use super::*;

    fn sample_notif(payload: EventPayload) -> EventAppendedNotification {
        EventAppendedNotification {
            seq: EventSeq::new(1),
            thread_id: ThreadId::try_new("thr_1").unwrap(),
            workspace_id: WorkspaceId::try_new("ws_1").unwrap(),
            turn_id: Some(TurnId::try_new("trn_1").unwrap()),
            payload,
            created_at_ms: 1_000,
        }
    }

    #[test]
    fn follow_stop_outcome_distinguishes_blocking_questions_and_error_cases() {
        let blocking_q = sample_notif(EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: ApprovalId::try_new("apr_q1").unwrap(),
            tool_call_id: None,
            is_blocking: true,
            questions: vec![QuestionItem {
                id: "q1".to_owned(),
                header: None,
                question: "Proceed?".to_owned(),
                options: vec![],
                allow_other: false,
                is_secret: false,
            }],
        }));
        assert_eq!(follow_stop_outcome(&blocking_q), FollowStop::Done);

        let non_blocking_q = sample_notif(EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: ApprovalId::try_new("apr_q2").unwrap(),
            tool_call_id: None,
            is_blocking: false,
            questions: vec![],
        }));
        assert_eq!(follow_stop_outcome(&non_blocking_q), FollowStop::Continue);

        // Transient error continues streaming; all 3 terminal error shapes fail the follow command.
        let transient_err = sample_notif(EventPayload::Error(ErrorEvent {
            code: "transient_error".to_owned(),
            message: "reconnecting".to_owned(),
            transient: true,
            additional_details: Some("attempt 1".to_owned()),
            reset_at_ms: None,
            limit_mb: None,
            install_hint: None,
        }));
        assert_eq!(follow_stop_outcome(&transient_err), FollowStop::Continue);

        for (code, message, details, reset_at_ms, install_hint) in [
            (
                "driver_unavailable",
                "codex missing",
                None,
                None,
                Some("npm i -g @openai/codex".to_owned()),
            ),
            (
                "rate_limited",
                "quota reached",
                Some("try again later".to_owned()),
                Some(1_764_800_000_000),
                None,
            ),
            (
                "daemon_restarted",
                "daemon restarted mid-turn",
                None,
                None,
                None,
            ),
        ] {
            let terminal_err = sample_notif(EventPayload::Error(ErrorEvent {
                code: code.to_owned(),
                message: message.to_owned(),
                transient: false,
                additional_details: details,
                reset_at_ms,
                limit_mb: None,
                install_hint,
            }));
            assert_eq!(
                follow_stop_outcome(&terminal_err),
                FollowStop::Failed {
                    code: code.to_owned(),
                    message: message.to_owned(),
                }
            );
        }

        let approval = sample_notif(EventPayload::ApprovalRequested(ApprovalRequestedEvent {
            approval_id: ApprovalId::try_new("apr_1").unwrap(),
            tool_call_id: None,
            action: ApprovalAction::CommandExecution {
                command: "cargo test".to_owned(),
                cwd: None,
                reason: None,
            },
            options: vec![],
            auto_review: None,
        }));
        assert_eq!(follow_stop_outcome(&approval), FollowStop::Done);

        let completed = sample_notif(EventPayload::TurnCompleted(TurnCompletedEvent {
            turn_id: TurnId::try_new("trn_1").unwrap(),
            duration_ms: Some(120),
        }));
        assert_eq!(follow_stop_outcome(&completed), FollowStop::Done);

        let cancelled = sample_notif(EventPayload::TurnCancelled(TurnCancelledEvent {
            turn_id: TurnId::try_new("trn_1").unwrap(),
            duration_ms: None,
        }));
        assert_eq!(follow_stop_outcome(&cancelled), FollowStop::Done);

        let delta = sample_notif(EventPayload::AssistantMessage(
            AssistantMessageEvent::Delta {
                item_id: "msg_1".to_owned(),
                delta: "hi".to_owned(),
                phase: None,
            },
        ));
        assert_eq!(follow_stop_outcome(&delta), FollowStop::Continue);
    }

    #[test]
    fn render_human_follow_event_formats_typed_events_without_raw_json() {
        let mut buf = Vec::new();
        let mut streamed = false;

        let tool_ev = sample_notif(EventPayload::ToolCall(ToolCallEvent {
            tool_call_id: "tc_1".to_owned(),
            kind: ToolCallKind::CommandExecution,
            input: ToolCallInput::Command {
                command: "cargo test".to_owned(),
                cwd: None,
                description: None,
                actions: vec![],
            },
        }));
        render_human_follow_event(&mut buf, &tool_ev, &mut streamed).unwrap();

        let act_ev = sample_notif(EventPayload::AgentActivity(AgentActivityEvent {
            activity_id: "act_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Active,
            },
        }));
        render_human_follow_event(&mut buf, &act_ev, &mut streamed).unwrap();

        let apr_ev = sample_notif(EventPayload::ApprovalRequested(ApprovalRequestedEvent {
            approval_id: ApprovalId::try_new("apr_1").unwrap(),
            tool_call_id: None,
            action: ApprovalAction::Permissions {
                cwd: Some("/repo".to_owned()),
                requested: serde_json::json!({ "network": { "enabled": true } }),
                reason: Some("allow npm registry".to_owned()),
            },
            options: vec![],
            auto_review: None,
        }));
        render_human_follow_event(&mut buf, &apr_ev, &mut streamed).unwrap();

        let q_ev = sample_notif(EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: ApprovalId::try_new("apr_q").unwrap(),
            tool_call_id: None,
            is_blocking: true,
            questions: vec![QuestionItem {
                id: "env".to_owned(),
                header: None,
                question: "Target environment?".to_owned(),
                options: vec![
                    harn_protocol::QuestionOption {
                        label: "staging".to_owned(),
                        description: None,
                    },
                    harn_protocol::QuestionOption {
                        label: "prod".to_owned(),
                        description: None,
                    },
                ],
                allow_other: false,
                is_secret: false,
            }],
        }));
        render_human_follow_event(&mut buf, &q_ev, &mut streamed).unwrap();

        let out = String::from_utf8(buf).unwrap();
        assert_eq!(
            out,
            "[tool] $ cargo test\n\
             [activity] context_compaction (active)\n\
             [needs_decision] approval_id=apr_1 permissions: allow npm registry (cwd=/repo) requested={\"network\":{\"enabled\":true}}\n\
             [needs_decision] question approval_id=apr_q env: Target environment? choices=[staging | prod]\n"
        );
    }
}
