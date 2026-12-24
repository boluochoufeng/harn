//! `harn` CLI entrypoint.

mod cli;
mod daemon;
mod format;

use std::collections::HashSet;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use harn_client::{ClientHandle, ConnectionError, NotificationReceiver, ServerNotification};
use harn_protocol::{
    EventAppendedNotification, EventPayload, EventSeq, ProjectAddParams, ProjectListParams,
    ProjectRemoveParams, ProviderAddInstanceParams, ProviderProbeHealthParams,
    ProviderRefreshQuotaParams, ProviderRemoveInstanceParams, StreamDelta, StreamSnapshotItem,
    SystemSubscribeEventsParams, ThreadAnswerQuestionParams, ThreadCancelTurnParams,
    ThreadCreateParams, ThreadDeleteParams, ThreadEventsParams, ThreadId, ThreadListParams,
    ThreadMarkReadParams, ThreadResolveApprovalParams, ThreadSendMessageParams, TurnId,
    WorkerCancelParams, WorkerDispatchParams, WorkerStatusParams, WorkerTaskSpec, Workspace,
    WorkspaceChildPolicy, WorkspaceCreateParams, WorkspaceId, WorkspaceListParams,
    WorkspaceRemoveParams,
};

use crate::cli::{
    Action, CliChildPolicy, Command, FollowMode, OutputFormat, ProjectCommand, ProviderCommand,
    RunCommand, ThreadCommand, WorkerCommand, WorkerTasksSource, WorkspaceCommand, parse_args,
};
use crate::daemon::Session;
use crate::format::{
    format_agent_activity_detail, format_approval_action_summary, format_questions_summary,
    format_tool_call_summary, render_json, render_project_added, render_project_list,
    render_project_removed, render_provider_added, render_provider_list, render_provider_probe,
    render_provider_quota, render_provider_removed, render_send_result, render_status,
    render_thread_created, render_thread_deleted, render_thread_events, render_thread_list,
    render_worker_cancel, render_worker_dispatched, render_worker_status, render_worker_targets,
    render_workspace_created, render_workspace_list, render_workspace_removed,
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
        Command::Run(RunCommand {
            action,
            format,
            socket,
        }) => {
            use harn_client::{ConnectionPolicy, LaunchOptions};
            let policy = match action {
                Action::DaemonStop | Action::Status => ConnectionPolicy::ConnectOnly,
                _ => ConnectionPolicy::EnsureRunning(LaunchOptions::new(
                    harn_protocol::LaunchOrigin::Cli,
                )),
            };
            let mut session = Session::new(socket, policy);
            let result = run(action, format, &mut session).await;
            session.disconnect().await;
            result.map_err(daemon::diagnostic)
        }
    }
}

async fn run(action: Action, format: OutputFormat, session: &mut Session) -> Result<()> {
    match action {
        Action::DaemonStop => {
            let result = session.stop().await?;
            print_ok_or_json(
                format,
                &result,
                &format!(
                    "harnd stopped (instance_id={}, pid={})",
                    result.instance_id, result.pid
                ),
            )
        }
        Action::Status => {
            let client = session.client().await?;
            let status = client.handle().status().await?;
            print_line(&render_status(format, client.hello(), &status)?)?;
            Ok(())
        }
        Action::Project(cmd) => run_project(cmd, format, session).await,
        Action::Workspace(cmd) => {
            run_workspace(cmd, format, &session.client().await?.handle()).await
        }
        Action::Provider(cmd) => run_provider(cmd, format, &session.client().await?.handle()).await,
        Action::Worker(cmd) => run_worker(cmd, format, session).await,
        Action::Thread(cmd) => run_thread(cmd, format, session).await,
    }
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

async fn run_project(
    command: ProjectCommand,
    format: OutputFormat,
    session: &mut Session,
) -> Result<()> {
    match command {
        ProjectCommand::List => {
            let client = session.client().await?.handle();
            let res = client.project_list(&ProjectListParams::default()).await?;
            print_line(&render_project_list(format, &res)?)?;
        }
        ProjectCommand::Add {
            root_path,
            name,
            default_base_ref,
        } => {
            let root_path = resolve_local_path(&root_path)?;
            let client = session.client().await?.handle();
            let res = client
                .project_add(&ProjectAddParams {
                    root_path,
                    name,
                    default_base_ref,
                })
                .await?;
            print_line(&render_project_added(format, &res)?)?;
        }
        ProjectCommand::Remove {
            project_id,
            remove_mode,
        } => {
            let client = session.client().await?.handle();
            let listed = client
                .workspace_list(&WorkspaceListParams {
                    project_id: Some(project_id.clone()),
                })
                .await?;
            let res = client
                .project_remove(&ProjectRemoveParams {
                    expected_workspace_ids: listed.workspaces.into_iter().map(|ws| ws.id).collect(),
                    project_id,
                    remove_mode,
                })
                .await?;
            print_line(&render_project_removed(format, &res)?)?;
        }
    }
    Ok(())
}

fn collect_descendant_ids(root: &WorkspaceId, workspaces: &[Workspace]) -> Vec<WorkspaceId> {
    use std::collections::{HashMap, VecDeque};
    let mut children = HashMap::<_, Vec<_>>::new();
    if !workspaces.iter().any(|ws| &ws.id == root) {
        return Vec::new();
    }
    for ws in workspaces {
        if let Some(parent) = &ws.parent_workspace_id {
            children.entry(parent).or_default().push(&ws.id);
        }
    }
    let mut visited = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut result = Vec::new();
    while let Some(parent) = queue.pop_front() {
        for child in children.remove(parent).unwrap_or_default() {
            if visited.insert(child) {
                queue.push_back(child);
                result.push(child.clone());
            }
        }
    }
    result
}

async fn run_workspace(
    command: WorkspaceCommand,
    format: OutputFormat,
    client: &ClientHandle,
) -> Result<()> {
    match command {
        WorkspaceCommand::List { project_id } => {
            let res = client
                .workspace_list(&WorkspaceListParams { project_id })
                .await?;
            print_line(&render_workspace_list(format, &res)?)?;
        }
        WorkspaceCommand::Create {
            project_id,
            name,
            mode,
        } => {
            let res = client
                .workspace_create(&WorkspaceCreateParams {
                    project_id,
                    name,
                    mode,
                })
                .await?;
            print_line(&render_workspace_created(format, &res)?)?;
        }
        WorkspaceCommand::Remove {
            workspace_id,
            remove_mode,
            child_policy,
        } => {
            let child_policy = match child_policy {
                CliChildPolicy::KeepChildren => WorkspaceChildPolicy::KeepChildren,
                CliChildPolicy::RemoveChildren => {
                    let listed = client
                        .workspace_list(&WorkspaceListParams::default())
                        .await?;
                    WorkspaceChildPolicy::RemoveChildren {
                        expected_descendant_ids: collect_descendant_ids(
                            &workspace_id,
                            &listed.workspaces,
                        ),
                    }
                }
            };
            let res = client
                .workspace_remove(&WorkspaceRemoveParams {
                    workspace_id,
                    remove_mode,
                    child_policy,
                })
                .await?;
            print_line(&render_workspace_removed(format, &res)?)?;
        }
    }
    Ok(())
}

async fn run_provider(
    command: ProviderCommand,
    format: OutputFormat,
    client: &ClientHandle,
) -> Result<()> {
    match command {
        ProviderCommand::List => {
            let res = client.provider_list_instances().await?;
            print_line(&render_provider_list(format, &res)?)?;
        }
        ProviderCommand::Discover => {
            let rows = client.provider_discover_drivers().await?;
            match format {
                OutputFormat::Json => print_line(&render_json(&rows)?)?,
                OutputFormat::Human => {
                    for row in rows {
                        let driver = harn_protocol::driver_descriptor(row.driver_kind);
                        let status = match row.availability {
                            harn_protocol::DriverAvailability::Available {
                                executable_path,
                                version,
                            } => format!("{executable_path} {}", version.unwrap_or_default()),
                            harn_protocol::DriverAvailability::NotInstalled => format!(
                                "not installed. {} {}",
                                driver.install.summary,
                                driver.install.command.unwrap_or_default()
                            ),
                            harn_protocol::DriverAvailability::Error { message } => message,
                            _ => "unknown".into(),
                        };
                        print_line(&format!("{}  {}", driver.display_name, status.trim_end()))?;
                    }
                }
            }
        }
        ProviderCommand::Add {
            driver_kind,
            label,
            isolation,
            system_prompt,
            worker_access,
        } => {
            let res = client
                .provider_add_instance(&ProviderAddInstanceParams {
                    driver_kind,
                    isolation,
                    settings: harn_protocol::ProviderSettings {
                        label,
                        system_prompt,
                        worker_access,
                    },
                })
                .await?;
            print_line(&render_provider_added(format, &res)?)?;
        }
        ProviderCommand::Update {
            instance_id,
            revision,
            label,
            system_prompt,
            worker_access,
        } => {
            let current = client
                .provider_list_instances()
                .await?
                .into_iter()
                .find(|p| p.id == instance_id)
                .with_context(|| format!("provider account {instance_id} not found"))?;
            let mut settings = current.settings;
            if let Some(v) = label {
                settings.label = v
            }
            if let Some(v) = system_prompt {
                settings.system_prompt = v
            }
            if let Some(v) = worker_access {
                settings.worker_access = v
            }
            let res = client
                .provider_update_instance(&harn_protocol::ProviderUpdateInstanceParams {
                    instance_id,
                    expected_revision: revision.unwrap_or(current.revision),
                    settings,
                })
                .await?;
            print_line(&render_provider_added(format, &res)?)?;
        }
        ProviderCommand::Remove {
            instance_id,
            revision,
        } => {
            let expected_revision = match revision {
                Some(r) => r,
                None => {
                    client
                        .provider_removal_impact(&harn_protocol::ProviderRemovalImpactParams {
                            instance_id: instance_id.clone(),
                        })
                        .await?
                        .revision
                }
            };
            let res = client
                .provider_remove_instance(&ProviderRemoveInstanceParams {
                    instance_id,
                    expected_revision,
                })
                .await?;
            print_line(&render_provider_removed(format, &res)?)?;
        }
        ProviderCommand::Probe {
            instance_id,
            model,
            freshness,
        } => {
            let mut rows = vec![];
            for id in provider_ids(client, instance_id.as_ref()).await? {
                rows.push(
                    client
                        .provider_probe_health(&ProviderProbeHealthParams {
                            instance_id: id,
                            model_id: model.clone(),
                            freshness,
                        })
                        .await?,
                );
            }
            if instance_id.is_some() && format == OutputFormat::Json {
                print_line(&render_json(&rows[0])?)?
            } else {
                print_line(&render_provider_probe(format, &rows)?)?
            }
        }
        ProviderCommand::Quota { instance_id } => {
            let mut rows = vec![];
            for id in provider_ids(client, instance_id.as_ref()).await? {
                rows.push(
                    client
                        .provider_refresh_quota(&ProviderRefreshQuotaParams { instance_id: id })
                        .await?,
                );
            }
            if instance_id.is_some() && format == OutputFormat::Json {
                print_line(&render_json(&rows[0])?)?
            } else {
                print_line(&render_provider_quota(format, &rows)?)?
            }
        }
    }
    Ok(())
}

async fn provider_ids(
    client: &ClientHandle,
    id: Option<&harn_protocol::ProviderInstanceId>,
) -> Result<Vec<harn_protocol::ProviderInstanceId>> {
    match id {
        Some(id) => Ok(vec![id.clone()]),
        None => Ok(client
            .provider_list_instances()
            .await?
            .into_iter()
            .map(|p| p.id)
            .collect()),
    }
}

fn load_worker_tasks(source: WorkerTasksSource) -> Result<Vec<WorkerTaskSpec>> {
    match source {
        WorkerTasksSource::Inline(task) => Ok(vec![*task]),
        WorkerTasksSource::File(path) => {
            let data = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read worker tasks from {}", path.display()))?;
            serde_json::from_str(&data)
                .with_context(|| format!("invalid WorkerTaskSpec JSON array in {}", path.display()))
        }
        WorkerTasksSource::Stdin => {
            let data = std::io::read_to_string(std::io::stdin())
                .context("failed to read worker tasks from stdin")?;
            serde_json::from_str(&data).context("invalid WorkerTaskSpec JSON array on stdin")
        }
    }
}

async fn run_worker(
    command: WorkerCommand,
    format: OutputFormat,
    session: &mut Session,
) -> Result<()> {
    let output = match command {
        WorkerCommand::List => {
            let client = session.client().await?.handle();
            render_worker_targets(format, &client.worker_list_targets().await?)?
        }
        WorkerCommand::Dispatch {
            parent_thread_id,
            tasks,
            wake_mode,
            idempotency_key,
        } => {
            let params = WorkerDispatchParams {
                parent_thread_id,
                tasks: load_worker_tasks(tasks)?,
                wake_mode,
                idempotency_key,
            };
            let client = session.client().await?.handle();
            render_worker_dispatched(format, &client.worker_dispatch(&params).await?)?
        }
        WorkerCommand::Status {
            parent_thread_id,
            batch_id,
        } => {
            let client = session.client().await?.handle();
            let res = client
                .worker_status(&WorkerStatusParams {
                    parent_thread_id,
                    batch_id,
                })
                .await?;
            render_worker_status(format, &res)?
        }
        WorkerCommand::Cancel {
            parent_thread_id,
            run_id,
        } => {
            let client = session.client().await?.handle();
            let res = client
                .worker_cancel(&WorkerCancelParams {
                    parent_thread_id,
                    run_id,
                })
                .await?;
            render_worker_cancel(format, &res)?
        }
    };
    print_line(&output)?;
    Ok(())
}

async fn run_thread(
    command: ThreadCommand,
    format: OutputFormat,
    session: &mut Session,
) -> Result<()> {
    let client = session.client().await?.handle();
    match command {
        ThreadCommand::List { workspace_id } => {
            let res = client
                .thread_list(&ThreadListParams { workspace_id })
                .await?;
            print_line(&render_thread_list(format, &res)?)?;
        }
        ThreadCommand::New {
            workspace_id,
            provider_instance_id,
            model_id,
            permission_mode,
            title,
        } => {
            let res = client
                .thread_create(&ThreadCreateParams {
                    client_request_id: None,
                    workspace_id,
                    provider_instance_id,
                    model_id,
                    permission_mode,
                    title,
                })
                .await?;
            print_line(&render_thread_created(format, &res)?)?;
        }
        ThreadCommand::Send {
            thread_id,
            message,
            follow,
        } => {
            let res = client
                .thread_send_message(&ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: thread_id.clone(),
                    text: message,
                    context: None,
                    reasoning_effort: None,
                })
                .await?;
            match follow {
                FollowMode::Immediate => print_line(&render_send_result(format, &res)?)?,
                FollowMode::Follow => {
                    follow_turn(
                        &client,
                        session.notifications()?,
                        &thread_id,
                        &res.turn_id,
                        res.event_seq,
                        format,
                    )
                    .await?;
                }
            }
        }
        ThreadCommand::Read {
            thread_id,
            after_seq,
            limit,
        } => {
            let res = client
                .thread_events(&ThreadEventsParams {
                    thread_id,
                    cursor: harn_protocol::ThreadEventCursor::After {
                        seq: after_seq.unwrap_or(harn_protocol::EventSeq::ZERO),
                    },
                    limit,
                })
                .await?;
            print_line(&render_thread_events(format, &res)?)?;
        }
        ThreadCommand::Approve {
            thread_id,
            approval_id,
            decision,
        } => {
            let res = client
                .thread_resolve_approval(&ThreadResolveApprovalParams {
                    thread_id,
                    approval_id,
                    decision,
                })
                .await?;
            print_ok_or_json(format, &res, "approval resolved")?;
        }
        ThreadCommand::Answer {
            thread_id,
            approval_id,
            answers,
        } => {
            let res = client
                .thread_answer_question(&ThreadAnswerQuestionParams {
                    thread_id,
                    approval_id,
                    answers,
                })
                .await?;
            print_ok_or_json(format, &res, "question answered")?;
        }
        ThreadCommand::Cancel { thread_id, target } => {
            let res = client
                .thread_cancel_turn(&ThreadCancelTurnParams { thread_id, target })
                .await?;
            print_ok_or_json(format, &res, "turn cancel requested")?;
        }
        ThreadCommand::Delete { thread_id } => {
            let res = client
                .thread_delete(&ThreadDeleteParams { thread_id })
                .await?;
            print_line(&render_thread_deleted(format, &res)?)?;
        }
        ThreadCommand::MarkRead { thread_id } => {
            let res = client
                .thread_mark_read(&ThreadMarkReadParams {
                    thread_id,
                    mode: harn_protocol::MarkReadMode::Explicit,
                })
                .await?;
            print_ok_or_json(format, &res, "thread marked read")?;
        }
    }
    Ok(())
}

fn print_line(line: &str) -> Result<()> {
    writeln!(std::io::stdout(), "{line}").context("failed to write stdout")
}

fn print_ok_or_json<T: serde::Serialize>(
    format: OutputFormat,
    value: &T,
    human_msg: &str,
) -> Result<()> {
    match format {
        OutputFormat::Json => print_line(&render_json(value)?)?,
        OutputFormat::Human => print_line(human_msg)?,
    }
    Ok(())
}

async fn follow_turn(
    client: &ClientHandle,
    notifications: &mut NotificationReceiver,
    thread_id: &ThreadId,
    turn_id: &TurnId,
    user_event_seq: EventSeq,
    format: OutputFormat,
) -> Result<()> {
    let params = SystemSubscribeEventsParams {
        after_seq: EventSeq::new(user_event_seq.as_i64().saturating_sub(1)),
        workspace_id: None,
    };
    let subscribe = client.subscribe_events(&params);
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(subscribe, interrupt);

    let mut acknowledged = false;
    let mut outcome = FollowStop::Continue;
    let mut output = HumanFollow::default();
    let mut stdout = std::io::stdout();

    while !acknowledged || outcome == FollowStop::Continue {
        let received = tokio::select! {
            biased;
            signal = &mut interrupt => {
                signal.context("failed to listen for Ctrl-C")?;
                return Ok(());
            }
            result = &mut subscribe, if !acknowledged => match result {
                Ok(_) => {
                    acknowledged = true;
                    continue;
                }
                Err(error) => Err(error),
            },
            result = notifications.recv() => result,
        };
        let notification = match received {
            Ok(Some(notification)) => notification,
            Err(error)
                if !matches!(
                    error.connection_error(),
                    Some(ConnectionError::UnexpectedEof)
                ) =>
            {
                return Err(error.into());
            }
            _ => anyhow::bail!("harnd closed event stream before turn {turn_id} finished"),
        };
        // Replay precedes the reply. Keep draining the bounded queue after the first stop.
        if outcome != FollowStop::Continue {
            continue;
        }
        match notification {
            ServerNotification::EventAppended(event)
                if &event.thread_id == thread_id && event.turn_id.as_ref() == Some(turn_id) =>
            {
                match format {
                    OutputFormat::Json => print_line(
                        &serde_json::to_string(&event)
                            .context("failed to encode event json line")?,
                    )?,
                    OutputFormat::Human => output.render_event(&mut stdout, &event)?,
                }
                outcome = follow_stop_outcome(&event);
            }
            ServerNotification::ThreadStreamDelta(update)
                if format == OutputFormat::Human
                    && &update.thread_id == thread_id
                    && &update.turn_id == turn_id =>
            {
                if let StreamDelta::AssistantMessage { item_id, delta, .. } = update.delta {
                    output.stream(&mut stdout, item_id, &delta)?;
                }
            }
            ServerNotification::ThreadStreamSnapshot(snapshot)
                if format == OutputFormat::Human
                    && &snapshot.thread_id == thread_id
                    && &snapshot.turn_id == turn_id =>
            {
                for item in snapshot.items {
                    if let StreamSnapshotItem::AssistantMessage { item_id, text, .. } = item
                        && !output.streamed_items.contains(&item_id)
                    {
                        output.stream(&mut stdout, item_id, &text)?;
                    }
                }
            }
            _ => {}
        }
    }

    if let FollowStop::Failed { code, message } = outcome {
        anyhow::bail!("turn {turn_id} failed ({code}): {message}");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum FollowStop {
    Continue,
    Done,
    Failed { code: String, message: String },
}

#[derive(Default)]
struct HumanFollow {
    streamed_items: HashSet<String>,
    completed_items: HashSet<String>,
    line_open: bool,
}

impl HumanFollow {
    fn stream(
        &mut self,
        stdout: &mut impl std::io::Write,
        item_id: String,
        text: &str,
    ) -> std::io::Result<()> {
        if !text.is_empty() && !self.completed_items.contains(&item_id) {
            self.streamed_items.insert(item_id);
            write!(stdout, "{text}")?;
            stdout.flush()?;
            self.line_open = true;
        }
        Ok(())
    }

    fn finish_line(&mut self, stdout: &mut impl std::io::Write) -> std::io::Result<()> {
        if self.line_open {
            writeln!(stdout)?;
            self.line_open = false;
        }
        Ok(())
    }

    fn render_event(
        &mut self,
        stdout: &mut impl std::io::Write,
        event: &EventAppendedNotification,
    ) -> Result<()> {
        match &event.payload {
            EventPayload::AssistantMessage(message) => {
                if self.completed_items.insert(message.item_id.clone()) {
                    self.finish_line(stdout)?;
                    if !self.streamed_items.remove(&message.item_id) {
                        writeln!(stdout, "{}", message.text)?;
                    }
                }
            }
            EventPayload::ToolCall(tc) => {
                self.finish_line(stdout)?;
                writeln!(stdout, "[tool] {}", format_tool_call_summary(tc))?;
            }
            EventPayload::AgentActivity(act) => {
                self.finish_line(stdout)?;
                writeln!(
                    stdout,
                    "[activity] {}",
                    format_agent_activity_detail(&act.activity)
                )?;
            }
            EventPayload::ApprovalRequested(req) => {
                self.finish_line(stdout)?;
                writeln!(
                    stdout,
                    "[needs_decision] approval_id={} {}",
                    req.approval_id,
                    format_approval_action_summary(&req.action)
                )?;
            }
            EventPayload::QuestionAsked(q) => {
                self.finish_line(stdout)?;
                let label = if q.is_blocking {
                    "[needs_decision] question"
                } else {
                    "[question]"
                };
                match q.message.as_deref().map(str::trim) {
                    Some(msg) if !msg.is_empty() => writeln!(
                        stdout,
                        "{label} approval_id={} {msg} — {}",
                        q.approval_id,
                        format_questions_summary(&q.questions)
                    )?,
                    _ => writeln!(
                        stdout,
                        "{label} approval_id={} {}",
                        q.approval_id,
                        format_questions_summary(&q.questions)
                    )?,
                }
            }
            EventPayload::Error(err) => {
                self.finish_line(stdout)?;
                writeln!(stdout, "[error] {}: {}", err.code, err.message)?;
            }
            EventPayload::TurnCompleted(_) => self.finish_line(stdout)?,
            EventPayload::TurnCancelled(_) => {
                self.finish_line(stdout)?;
                writeln!(stdout, "[turn cancelled]")?;
            }
            _ => {}
        }
        Ok(())
    }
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
            message: None,
            is_blocking: true,
            questions: vec![QuestionItem {
                id: "q1".to_owned(),
                header: None,
                question: "Proceed?".to_owned(),
                options: vec![],
                allow_other: false,
                allow_multiple: false,
                is_secret: false,
                required: None,
                constraint: None,
            }],
        }));
        assert_eq!(follow_stop_outcome(&blocking_q), FollowStop::Done);

        let non_blocking_q = sample_notif(EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: ApprovalId::try_new("apr_q2").unwrap(),
            tool_call_id: None,
            message: None,
            is_blocking: false,
            questions: vec![],
        }));
        assert_eq!(follow_stop_outcome(&non_blocking_q), FollowStop::Continue);

        // Transient error continues streaming; all 3 terminal error shapes fail the follow command.
        let transient_err = sample_notif(EventPayload::Error(ErrorEvent {
            auth_guidance: None,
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
                auth_guidance: None,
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
    }

    #[test]
    fn follow_tracks_completed_and_streamed_messages_separately() {
        let mut output = HumanFollow::default();
        let mut buf = Vec::new();
        let completed = |id: &str, text: &str| {
            sample_notif(EventPayload::AssistantMessage(
                harn_protocol::AssistantMessageEvent {
                    item_id: id.into(),
                    text: text.into(),
                    phase: None,
                    incomplete: false,
                },
            ))
        };
        output.stream(&mut buf, "a".into(), "hi").unwrap();
        output.stream(&mut buf, "a".into(), "!").unwrap();
        output
            .render_event(&mut buf, &completed("a", "hi!"))
            .unwrap();
        output.stream(&mut buf, "a".into(), "late").unwrap();
        output
            .render_event(&mut buf, &completed("b", "second"))
            .unwrap();
        output.stream(&mut buf, "b".into(), "late").unwrap();
        assert_eq!(buf, b"hi!\nsecond\n");
    }

    #[test]
    fn render_human_follow_event_formats_typed_events_without_raw_json() {
        let mut buf = Vec::new();
        let mut output = HumanFollow::default();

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
        output.render_event(&mut buf, &tool_ev).unwrap();

        let act_ev = sample_notif(EventPayload::AgentActivity(AgentActivityEvent {
            activity_id: "act_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Active,
            },
        }));
        output.render_event(&mut buf, &act_ev).unwrap();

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
        output.render_event(&mut buf, &apr_ev).unwrap();

        let q_ev = sample_notif(EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: ApprovalId::try_new("apr_q").unwrap(),
            tool_call_id: None,
            message: None,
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
                allow_multiple: false,
                is_secret: false,
                required: None,
                constraint: None,
            }],
        }));
        output.render_event(&mut buf, &q_ev).unwrap();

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
