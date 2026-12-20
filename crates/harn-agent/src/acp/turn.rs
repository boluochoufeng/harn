//! ACP turn state and translation to normalized driver events.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use agent_client_protocol::v1::schema as acp;
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    FileChangeEntry, FileChangeKind, PlanStep, PlanStepStatus, ToolAutoReview, TurnId, UsageReport,
    UsageScope,
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::{
    DriverError, DriverEvent, ToolCallInput, ToolCallKind, ToolCallResult, ToolCallStatus,
    TurnFailure, TurnFailureKind,
};

use super::agy::{self, auto_review};
use super::config::AcpDialect;
use super::drift::{DriftKind, DriftRecorder};
use super::elicitation::PendingElicitation;
use super::transport::{ACP_ERR_AUTH_REQUIRED, PromptOutcome};

pub(super) struct PendingPermission {
    pub request_id: acp::RequestId,
    pub tool_id: String,
    pub options: Vec<ApprovalOption>,
}

impl PendingPermission {
    pub fn decision(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> Result<(acp::RequestPermissionOutcome, Option<ToolCallStatus>), DriverError> {
        let by_kind = |kind| self.options.iter().find(|option| option.kind == kind);
        let option = match decision {
            ApprovalDecision::SelectOption { option_id } => self
                .options
                .iter()
                .find(|option| option.option_id == option_id),
            ApprovalDecision::AllowOnce => by_kind(ApprovalOptionKind::AllowOnce),
            ApprovalDecision::AllowSession => by_kind(ApprovalOptionKind::AllowSession)
                .or_else(|| by_kind(ApprovalOptionKind::AllowOnce)),
            ApprovalDecision::Deny { .. } => {
                let rejected = by_kind(ApprovalOptionKind::DenyOnce)
                    .or_else(|| by_kind(ApprovalOptionKind::DenyAlways));
                if rejected.is_none() {
                    return Ok((
                        acp::RequestPermissionOutcome::Cancelled,
                        Some(ToolCallStatus::Declined),
                    ));
                }
                rejected
            }
            _ => None,
        }
        .ok_or_else(|| DriverError::InvalidApproval {
            approval_id: approval_id.to_string(),
            reason: "the requested decision is not among the agent's permission options".to_owned(),
        })?;
        let declined = matches!(
            option.kind,
            ApprovalOptionKind::DenyOnce | ApprovalOptionKind::DenyAlways
        )
        .then_some(ToolCallStatus::Declined);
        Ok((
            acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
                option.option_id.clone(),
            )),
            declined,
        ))
    }
}

#[derive(PartialEq, Eq)]
enum TextKind {
    Message,
    Reasoning,
}

struct TextItem {
    id: String,
    kind: TextKind,
    message_id: Option<acp::MessageId>,
    text: String,
}

struct Tool {
    started_subagent: Option<String>,
    call: acp::ToolCall,
    output: String,
    permission_status: Option<ToolCallStatus>,
    auto_review: Option<ToolAutoReview>,
}

impl Tool {
    fn record_review(&mut self, meta: Option<&acp::Meta>) {
        // Agy sends review metadata on a pending update and omits it on completion.
        if let Some(review) = auto_review(meta) {
            self.auto_review = Some(review);
        }
    }
}

pub(super) struct Turn {
    dialect: AcpDialect,
    /// Tracks interactive forms until their replies have reached the provider.
    pub(super) elicitations: BTreeMap<ApprovalId, PendingElicitation>,
    pub id: TurnId,
    pub request_id: acp::RequestId,
    /// Keeps control commands responsive while the receiver is stalled.
    pub(super) outbound: VecDeque<Result<DriverEvent, DriverError>>,
    /// Remains available until the consumer disconnects or the session closes.
    pub(super) event_tx: Option<mpsc::Sender<Result<DriverEvent, DriverError>>>,
    /// Distinguishes a draining turn from one still awaiting its prompt response.
    pub(super) terminal_queued: bool,
    text: Option<TextItem>,
    visible_plan: Option<acp::PlanId>,
    cursor_todos: Vec<(String, PlanStep)>,
    item_sequence: u64,
    approval_sequence: u64,
    // Opaque toolCallIds can contain newlines (Cursor), so preserve them verbatim.
    tools: BTreeMap<String, Tool>,
    completed: BTreeSet<String>,
    pub permissions: BTreeMap<ApprovalId, PendingPermission>,
    pub cancelled: bool,
}

impl Turn {
    /// Starts a turn for a submitted prompt.
    pub(super) fn new(
        id: TurnId,
        request_id: acp::RequestId,
        dialect: AcpDialect,
        events: mpsc::Sender<Result<DriverEvent, DriverError>>,
    ) -> Self {
        let mut turn = Self {
            dialect,
            elicitations: BTreeMap::new(),
            id,
            request_id,
            event_tx: Some(events),
            outbound: VecDeque::new(),
            terminal_queued: false,
            text: None,
            visible_plan: None,
            cursor_todos: Vec::new(),
            item_sequence: 0,
            approval_sequence: 0,
            tools: BTreeMap::new(),
            completed: BTreeSet::new(),
            permissions: BTreeMap::new(),
            cancelled: false,
        };
        turn.emit(DriverEvent::TurnStarted {
            turn_id: turn.id.clone(),
            provider_turn_id: None,
        });
        turn
    }

    fn emit(&mut self, event: DriverEvent) {
        if self.event_tx.is_some() {
            self.outbound.push_back(Ok(event));
        }
    }

    /// Discards pending output while the actor drains the prompt response.
    pub(super) fn discard_events(&mut self) {
        self.event_tx = None;
        self.outbound.clear();
    }

    /// Releases the turn only after both the prompt and event delivery have ended.
    pub(super) fn is_finished(&self) -> bool {
        self.terminal_queued && self.outbound.is_empty()
    }

    /// Translates one session notification in wire order.
    pub(super) fn update(&mut self, drift: &mut DriftRecorder, update: acp::SessionUpdate) {
        match update {
            acp::SessionUpdate::AgentMessageChunk(chunk) => {
                self.text_chunk(TextKind::Message, chunk.content, chunk.message_id);
            }
            acp::SessionUpdate::AgentThoughtChunk(chunk) => {
                self.text_chunk(TextKind::Reasoning, chunk.content, chunk.message_id);
            }
            acp::SessionUpdate::ToolCall(call) => {
                if self.should_ignore_tool(&call.tool_call_id) {
                    return;
                }
                self.flush_text();
                let id = call.tool_call_id.to_string();
                if self.completed.contains(&id) {
                    return;
                }
                let is_new = !self.tools.contains_key(&id);
                let tool = self.tools.entry(id.clone()).or_insert_with(|| Tool {
                    started_subagent: None,
                    call: call.clone(),
                    output: String::new(),
                    permission_status: None,
                    auto_review: None,
                });
                tool.record_review(call.meta.as_ref());
                tool.call = call;
                if is_new {
                    self.start_tool(&id);
                }
                self.update_tool(&id, true);
            }
            acp::SessionUpdate::ToolCallUpdate(update) => {
                if self.should_ignore_tool(&update.tool_call_id) {
                    return;
                }
                self.flush_text();
                self.merge_tool(update);
            }
            acp::SessionUpdate::Plan(plan) => self.plan(None, plan.entries),
            acp::SessionUpdate::PlanUpdate(update) => match update.plan {
                acp::PlanUpdateContent::Items(items) => {
                    self.plan(Some(items.plan_id), items.entries);
                }
                acp::PlanUpdateContent::Markdown(markdown) => {
                    self.visible_plan = Some(markdown.plan_id);
                    self.emit(DriverEvent::PlanUpdated {
                        turn_id: self.id.clone(),
                        steps: Vec::new(),
                        explanation: Some(markdown.content),
                    });
                }
                _ => drift.record(DriftKind::Plan, "unknown"),
            },
            acp::SessionUpdate::PlanRemoved(removed)
                if self.visible_plan.as_ref() == Some(&removed.plan_id) =>
            {
                self.plan(None, Vec::new());
            }
            acp::SessionUpdate::UsageUpdate(usage) => {
                if self.dialect.usage_ends_model_step && usage.used > 0 {
                    self.flush_text();
                }
                self.usage(UsageReport {
                    scope: UsageScope::Cumulative,
                    context_used_tokens: Some(usage.used),
                    context_window_tokens: Some(usage.size),
                    ..Default::default()
                });
            }
            acp::SessionUpdate::PlanRemoved(_)
            | acp::SessionUpdate::ConfigOptionUpdate(_)
            | acp::SessionUpdate::CurrentModeUpdate(_) => {}
            other => {
                use acp::SessionUpdate::*;
                let tag = match other {
                    UserMessageChunk(_) => "user_message_chunk",
                    AvailableCommandsUpdate(_) => "available_commands_update",
                    SessionInfoUpdate(_) => "session_info_update",
                    Notice(_) => "notice",
                    CompactionUpdate(_) => "compaction_update",
                    CompactionSummaryChunk(_) => "compaction_summary_chunk",
                    SubagentUpdate(_) => "subagent_update",
                    SessionMessage(_) => "session_message",
                    SessionMessageChunk(_) => "session_message_chunk",
                    _ => "unknown",
                };
                drift.record(DriftKind::SessionUpdate, tag);
            }
        }
    }

    fn plan(&mut self, id: Option<acp::PlanId>, entries: Vec<acp::PlanEntry>) {
        self.visible_plan = id;
        let steps = entries
            .into_iter()
            .filter_map(|entry| {
                let status = match entry.status {
                    acp::PlanEntryStatus::Pending => PlanStepStatus::Pending,
                    acp::PlanEntryStatus::InProgress => PlanStepStatus::InProgress,
                    acp::PlanEntryStatus::Completed => PlanStepStatus::Completed,
                    _ => return None,
                };
                Some(PlanStep {
                    step: entry.content,
                    status,
                })
            })
            .collect();
        self.emit(DriverEvent::PlanUpdated {
            turn_id: self.id.clone(),
            steps,
            explanation: None,
        });
    }

    fn usage(&mut self, usage: UsageReport) {
        self.emit(DriverEvent::UsageReported {
            turn_id: Some(self.id.clone()),
            usage,
        });
    }

    fn text_chunk(
        &mut self,
        kind: TextKind,
        block: acp::ContentBlock,
        message_id: Option<acp::MessageId>,
    ) {
        let acp::ContentBlock::Text(chunk) = block else {
            return;
        };
        if self.text.as_ref().is_none_or(|item| {
            item.kind != kind
                || matches!((&item.message_id, &message_id), (Some(a), Some(b)) if a != b)
        }) {
            self.flush_text();
            self.item_sequence += 1;
            self.text = Some(TextItem {
                id: format!("{}:{}", self.id, self.item_sequence),
                kind,
                message_id: None,
                text: String::new(),
            });
        }
        let item = self
            .text
            .as_mut()
            .expect("text item established for ACP chunk");
        if item.message_id.is_none() {
            item.message_id = message_id;
        }
        item.text.push_str(&chunk.text);
        let event = match item.kind {
            TextKind::Message => DriverEvent::AssistantMessageDelta {
                turn_id: self.id.clone(),
                item_id: item.id.clone(),
                delta: chunk.text,
                phase: None,
            },
            TextKind::Reasoning => DriverEvent::ReasoningDelta {
                turn_id: self.id.clone(),
                item_id: item.id.clone(),
                summary_index: 0,
                delta: chunk.text,
            },
        };
        self.emit(event);
    }

    fn flush_text(&mut self) {
        if let Some(item) = self.text.take() {
            self.emit(match item.kind {
                TextKind::Message => DriverEvent::AssistantMessageCompleted {
                    turn_id: self.id.clone(),
                    item_id: item.id,
                    text: item.text,
                    phase: None,
                },
                TextKind::Reasoning => DriverEvent::ReasoningCompleted {
                    turn_id: self.id.clone(),
                    item_id: item.id,
                    summary_parts: vec![item.text],
                },
            });
        }
    }

    fn should_ignore_tool(&self, id: &acp::ToolCallId) -> bool {
        // A permission request promotes a forwarded child into the visible tools until completion.
        self.dialect.filter_forwarded_child_tools
            && agy::forwarded_child(id)
            && !self.tools.contains_key(id.0.as_ref())
    }

    fn merge_tool(&mut self, update: acp::ToolCallUpdate) {
        let id = update.tool_call_id.to_string();
        if self.completed.contains(&id) {
            return;
        }
        let is_new = !self.tools.contains_key(&id);
        let fields = update.fields;
        let output_changed = fields.content.is_some() || fields.raw_output.is_some();
        let tool = self.tools.entry(id.clone()).or_insert_with(|| Tool {
            started_subagent: None,
            call: acp::ToolCall::new(
                update.tool_call_id,
                fields.title.clone().unwrap_or_default(),
            ),
            output: String::new(),
            permission_status: None,
            auto_review: None,
        });
        tool.record_review(update.meta.as_ref());
        let call = &mut tool.call;
        if let Some(kind) = fields.kind {
            call.kind = kind;
        }
        if let Some(status) = fields.status {
            call.status = status;
        }
        if let Some(title) = fields.title {
            call.title = title;
        }
        if let Some(content) = fields.content {
            call.content = content;
        }
        if fields.raw_input.is_some() {
            call.raw_input = fields.raw_input;
        }
        if fields.raw_output.is_some() {
            call.raw_output = fields.raw_output;
        }
        if let Some(locations) = fields.locations {
            call.locations = locations;
        }
        if is_new {
            self.start_tool(&id);
        }
        self.update_tool(&id, output_changed);
    }

    fn tool_kind<'a>(&self, call: &'a acp::ToolCall) -> (ToolCallKind, Option<&'a str>) {
        if self.dialect.classify_invoke_subagent
            && let Some(title) = agy::subagent_title(call)
        {
            return (ToolCallKind::SubAgent, Some(title));
        }
        (tool_kind(call.kind), None)
    }

    fn start_tool(&mut self, id: &str) {
        let call = &self.tools[id].call;
        let (kind, title) = self.tool_kind(call);
        let input = if let Some(title) = title {
            let input = ToolCallInput::Generic {
                title: title.to_owned(),
                arguments: call.raw_input.clone(),
            };
            self.tools
                .get_mut(id)
                .expect("a started tool is active")
                .started_subagent = Some(title.to_owned());
            input
        } else {
            tool_input(call)
        };
        self.emit(DriverEvent::ToolCallStarted {
            turn_id: self.id.clone(),
            tool_call_id: id.to_owned(),
            kind,
            input,
        });
    }

    fn update_tool(&mut self, id: &str, output_changed: bool) {
        let tool = self
            .tools
            .get_mut(id)
            .expect("ACP tool update has an established call");
        let output = if output_changed {
            tool_output(&tool.call)
        } else {
            None
        };
        let delta = output.as_ref().and_then(|output| {
            let delta = output.strip_prefix(&tool.output).unwrap_or(output);
            (!delta.is_empty()).then(|| delta.to_owned())
        });
        if let Some(output) = output {
            tool.output = output;
        }
        // Agents can report denied calls as failed or completed, so preserve the user's Declined decision.
        let terminal = match tool.call.status {
            acp::ToolCallStatus::Completed => {
                Some(tool.permission_status.unwrap_or(ToolCallStatus::Completed))
            }
            acp::ToolCallStatus::Failed => {
                Some(tool.permission_status.unwrap_or(if self.cancelled {
                    ToolCallStatus::Cancelled
                } else {
                    ToolCallStatus::Failed
                }))
            }
            _ => None,
        };
        if let Some(delta) = delta {
            self.emit(DriverEvent::ToolCallOutputDelta {
                turn_id: self.id.clone(),
                tool_call_id: id.to_owned(),
                delta,
            });
        }
        if let Some(status) = terminal {
            self.complete_tool(id, status);
        }
    }

    fn complete_tool(&mut self, id: &str, status: ToolCallStatus) {
        let tool = self
            .tools
            .remove(id)
            .expect("only active ACP tool calls can complete");
        let raw = tool.call.raw_output.as_ref();
        // Cursor and agy use different casing for the raw exit code.
        let exit_code = raw
            .and_then(|raw| raw.get("exitCode").or_else(|| raw.get("exit_code")))
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok());
        let (kind, title) = self.tool_kind(&tool.call);
        let final_input = title
            .filter(|title| Some(*title) != tool.started_subagent.as_deref())
            .map(|title| ToolCallInput::Generic {
                title: title.to_owned(),
                arguments: tool.call.raw_input.clone(),
            });
        self.completed.insert(id.to_owned());
        self.emit(DriverEvent::ToolCallCompleted {
            turn_id: self.id.clone(),
            tool_call_id: id.to_owned(),
            kind,
            result: ToolCallResult {
                auto_review: tool.auto_review,
                final_input,
                status,
                output: (!tool.output.is_empty()).then_some(tool.output),
                exit_code,
                duration_ms: None,
                file_changes: file_changes(&tool.call),
            },
        });
        if status == ToolCallStatus::Completed
            && let Some(input) = tool.call.raw_input.as_ref()
            && input["_toolName"] == "updateTodos"
            && let Some(todos) = input["todos"].as_array()
        {
            self.merge_cursor_todos(todos);
        }
    }

    fn merge_cursor_todos(&mut self, todos: &[Value]) {
        // Cursor streams partial arguments, then commits only the changed IDs on success.
        let mut changed = false;
        for todo in todos {
            let (Some(id), Some(content)) = (todo["id"].as_str(), todo["content"].as_str()) else {
                continue;
            };
            let status = match todo["status"].as_str() {
                Some("TODO_STATUS_PENDING") => PlanStepStatus::Pending,
                Some("TODO_STATUS_IN_PROGRESS") => PlanStepStatus::InProgress,
                Some("TODO_STATUS_COMPLETED") => PlanStepStatus::Completed,
                _ => continue,
            };
            let step = PlanStep {
                step: content.to_owned(),
                status,
            };
            if let Some((_, previous)) = self.cursor_todos.iter_mut().find(|(key, _)| key == id) {
                changed |= *previous != step;
                *previous = step;
            } else {
                self.cursor_todos.push((id.to_owned(), step));
                changed = true;
            }
        }
        if changed {
            self.visible_plan = None;
            self.emit(DriverEvent::PlanUpdated {
                turn_id: self.id.clone(),
                steps: self
                    .cursor_todos
                    .iter()
                    .map(|(_, step)| step.clone())
                    .collect(),
                explanation: None,
            });
        }
    }

    fn next_approval(&mut self) -> ApprovalId {
        self.approval_sequence += 1;
        ApprovalId::try_new(format!("{}:acp:{}", self.id, self.approval_sequence))
            .expect("ACP approval ID combines validated turn ID and sequence")
    }

    /// Presents a supported form after closing the current output item.
    pub(super) fn ask(
        &mut self,
        pending: PendingElicitation,
        tool_call_id: Option<String>,
        message: Option<String>,
        questions: Vec<harn_protocol::QuestionItem>,
    ) {
        self.flush_text();
        let approval_id = self.next_approval();
        self.elicitations.insert(approval_id.clone(), pending);
        self.emit(DriverEvent::QuestionAsked {
            turn_id: self.id.clone(),
            approval_id,
            tool_call_id,
            message,
            is_blocking: true,
            questions,
        });
    }

    /// Clears the pending decision after answering or cancellation.
    pub(super) fn resolve_question(&mut self, approval_id: ApprovalId) {
        self.elicitations.remove(&approval_id);
        self.emit(DriverEvent::ApprovalResolved {
            turn_id: Some(self.id.clone()),
            approval_id,
        });
    }

    pub fn request_permission(
        &mut self,
        request_id: acp::RequestId,
        request: acp::RequestPermissionRequest,
    ) -> Result<(), DriverError> {
        self.flush_text();
        let id = request.tool_call.tool_call_id.to_string();
        self.merge_tool(request.tool_call);
        let tool = self.tools.get_mut(&id).ok_or_else(|| {
            DriverError::protocol("ACP permission requested for a completed tool")
        })?;
        tool.record_review(request.meta.as_ref());
        let review = tool.auto_review.clone();
        let call = &tool.call;
        let action = match tool_input(call) {
            ToolCallInput::Command { command, cwd, .. } => ApprovalAction::CommandExecution {
                command,
                cwd,
                reason: None,
            },
            ToolCallInput::FileChange { changes } => ApprovalAction::FileChange {
                changes,
                grant_root: None,
                reason: None,
            },
            _ => ApprovalAction::ToolCall {
                tool_call_id: id.clone(),
                title: call.title.clone(),
                raw_input: call.raw_input.clone(),
            },
        };
        let options: Vec<_> = request
            .options
            .into_iter()
            .filter_map(|option| {
                let kind = match option.kind {
                    acp::PermissionOptionKind::AllowOnce => ApprovalOptionKind::AllowOnce,
                    acp::PermissionOptionKind::AllowAlways => ApprovalOptionKind::AllowAlways,
                    acp::PermissionOptionKind::RejectOnce => ApprovalOptionKind::DenyOnce,
                    acp::PermissionOptionKind::RejectAlways => ApprovalOptionKind::DenyAlways,
                    _ => return None,
                };
                Some(ApprovalOption {
                    option_id: option.option_id.to_string(),
                    label: option.name,
                    kind,
                })
            })
            .collect();
        let approval_id = self.next_approval();
        self.permissions.insert(
            approval_id.clone(),
            PendingPermission {
                request_id,
                tool_id: id.clone(),
                options: options.clone(),
            },
        );
        self.emit(DriverEvent::ApprovalRequested {
            auto_review: review,
            turn_id: self.id.clone(),
            approval_id,
            tool_call_id: Some(id),
            action,
            options,
        });
        Ok(())
    }

    pub fn resolve_permission(&mut self, approval_id: &ApprovalId, status: Option<ToolCallStatus>) {
        if let Some(permission) = self.permissions.remove(approval_id) {
            if let Some(tool) = self.tools.get_mut(&permission.tool_id) {
                tool.permission_status = status;
            }
            self.emit(DriverEvent::ApprovalResolved {
                turn_id: Some(self.id.clone()),
                approval_id: approval_id.clone(),
            });
        }
    }

    /// Converges a cancelled prompt whose agent missed the acknowledgement deadline.
    pub(super) fn finish_cancelled(&mut self) {
        self.finish(Ok(&PromptOutcome {
            stop_reason: acp::StopReason::Cancelled,
            usage: None,
        }));
    }

    pub fn finish(&mut self, response: Result<&PromptOutcome, &DriverError>) {
        self.flush_text();
        self.cancelled |=
            response.is_ok_and(|outcome| outcome.stop_reason == acp::StopReason::Cancelled);
        while let Some(id) = self.elicitations.keys().next().cloned() {
            self.resolve_question(id);
        }
        for approval_id in self.permissions.keys().cloned().collect::<Vec<_>>() {
            self.resolve_permission(&approval_id, Some(ToolCallStatus::Cancelled));
        }
        let unfinished_status = if response.is_err() {
            ToolCallStatus::Failed
        } else {
            ToolCallStatus::Cancelled
        };
        for id in self.tools.keys().cloned().collect::<Vec<_>>() {
            let status = self.tools[&id]
                .permission_status
                .unwrap_or(unfinished_status);
            self.complete_tool(&id, status);
        }
        if let Ok(response) = &response
            && let Some(usage) = &response.usage
        {
            self.usage(usage.clone());
        }
        self.emit(match response {
            Ok(response) if response.stop_reason == acp::StopReason::Cancelled => {
                DriverEvent::TurnInterrupted {
                    turn_id: self.id.clone(),
                    duration_ms: None,
                }
            }
            Ok(_) => DriverEvent::TurnCompleted {
                turn_id: self.id.clone(),
                duration_ms: None,
            },
            Err(error) => DriverEvent::TurnFailed {
                turn_id: self.id.clone(),
                failure: turn_failure(error),
                duration_ms: None,
            },
        });
        self.terminal_queued = true;
    }
}

fn turn_failure(error: &DriverError) -> TurnFailure {
    let (kind, message) = match error {
        DriverError::ProviderRpc {
            code: ACP_ERR_AUTH_REQUIRED,
            message,
        }
        | DriverError::Unauthenticated {
            detail: message, ..
        } => (
            TurnFailureKind::Unauthorized {
                http_status_code: None,
            },
            message.clone(),
        ),
        DriverError::ProviderRpc { code, message } => (
            TurnFailureKind::Other {
                raw_code: Some(code.to_string()),
            },
            message.clone(),
        ),
        DriverError::RateLimited {
            message,
            reset_at_ms,
        } => (
            TurnFailureKind::RateLimited {
                reset_at_ms: *reset_at_ms,
            },
            message.clone(),
        ),
        DriverError::ContextWindowExceeded { message } => {
            (TurnFailureKind::ContextWindowExceeded, message.clone())
        }
        other => (TurnFailureKind::Other { raw_code: None }, other.to_string()),
    };
    TurnFailure {
        kind,
        message,
        additional_details: None,
    }
}

fn tool_kind(kind: acp::ToolKind) -> ToolCallKind {
    match kind {
        acp::ToolKind::Execute => ToolCallKind::CommandExecution,
        acp::ToolKind::Edit | acp::ToolKind::Delete | acp::ToolKind::Move => {
            ToolCallKind::FileChange
        }
        acp::ToolKind::Read => ToolCallKind::Read,
        acp::ToolKind::Search => ToolCallKind::Search,
        acp::ToolKind::Fetch => ToolCallKind::Fetch,
        acp::ToolKind::Think => ToolCallKind::Think,
        _ => ToolCallKind::Generic,
    }
}

fn tool_input(call: &acp::ToolCall) -> ToolCallInput {
    match tool_kind(call.kind) {
        ToolCallKind::CommandExecution => {
            // Agents use different raw input keys for the same command and working directory.
            let field = |keys: &[&str]| {
                call.raw_input
                    .as_ref()
                    .and_then(|raw| {
                        keys.iter()
                            .find_map(|key| raw.get(key).and_then(Value::as_str))
                    })
                    .map(str::to_owned)
            };
            ToolCallInput::Command {
                command: field(&["command", "CommandLine", "commandLine"])
                    .unwrap_or_else(|| call.title.clone()),
                cwd: field(&["cwd", "workdir", "workingDirectory"]),
                description: field(&["description", "toolSummary"]),
                actions: Vec::new(),
            }
        }
        ToolCallKind::FileChange => ToolCallInput::FileChange {
            changes: file_changes(call),
        },
        _ => ToolCallInput::Generic {
            title: call.title.clone(),
            arguments: call.raw_input.clone(),
        },
    }
}

fn tool_output(call: &acp::ToolCall) -> Option<String> {
    // Cursor reports stdout/stderr while agy reports output, so accept both payload shapes.
    if let Some(raw) = &call.raw_output {
        if let Some(text) = raw.as_str() {
            return Some(text.to_owned());
        }
        if let Some(stdout) = raw.get("stdout").and_then(Value::as_str) {
            let stderr = raw
                .get("stderr")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Some(format!("{stdout}{stderr}"));
        }
        for key in ["output", "content"] {
            if let Some(text) = raw.get(key).and_then(Value::as_str) {
                return Some(text.to_owned());
            }
        }
    }
    // Pending content can describe the proposed action, so wait for execution before using it as output.
    if call.status == acp::ToolCallStatus::Pending {
        return None;
    }
    let parts: Vec<_> = call
        .content
        .iter()
        .filter_map(|content| match content {
            acp::ToolCallContent::Content(content) => match &content.content {
                acp::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        call.raw_output.as_ref().map(Value::to_string)
    } else {
        Some(parts.join("\n"))
    }
}

fn file_changes(call: &acp::ToolCall) -> Vec<FileChangeEntry> {
    let mut changes: Vec<_> = call
        .content
        .iter()
        .filter_map(|content| {
            let acp::ToolCallContent::Diff(diff) = content else {
                return None;
            };
            let path = diff.path.to_string_lossy().into_owned();
            let old = diff.old_text.as_deref().unwrap_or_default();
            let new = &diff.new_text;
            let mut unified_diff = format!(
                "--- {path}\n+++ {path}\n@@ -1,{} +1,{} @@\n",
                old.lines().count(),
                new.lines().count(),
            );
            for line in old.lines() {
                let _ = writeln!(unified_diff, "-{line}");
            }
            for line in new.lines() {
                let _ = writeln!(unified_diff, "+{line}");
            }
            Some(FileChangeEntry {
                path,
                change: if call.kind == acp::ToolKind::Delete {
                    FileChangeKind::Delete
                } else if diff.old_text.is_none() {
                    FileChangeKind::Create
                } else {
                    FileChangeKind::Update { move_path: None }
                },
                diff: Some(unified_diff),
            })
        })
        .collect();
    if changes.is_empty() && tool_kind(call.kind) == ToolCallKind::FileChange {
        changes.extend(call.locations.iter().map(|location| FileChangeEntry {
            path: location.path.to_string_lossy().into_owned(),
            change: if call.kind == acp::ToolKind::Delete {
                FileChangeKind::Delete
            } else {
                FileChangeKind::Update { move_path: None }
            },
            diff: None,
        }));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::super::{AcpAgent, config::AcpVendorPreset};
    use super::*;
    use serde_json::json;

    fn test_turn(agent: AcpAgent) -> (Turn, DriftRecorder) {
        let (tx, _rx) = mpsc::channel(1);
        let mut turn = Turn::new(
            TurnId::try_new("turn").unwrap(),
            acp::RequestId::Number(1),
            AcpVendorPreset::for_agent(agent).dialect,
            tx,
        );
        turn.outbound.clear();
        (turn, DriftRecorder::new(agent.driver_kind()))
    }

    #[test]
    fn splits_only_on_changed_known_message_ids() {
        let (mut turn, mut drift) = test_turn(AcpAgent::Qwen);
        for id in [None, Some("a"), None, Some("a"), Some("b")] {
            let chunk = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"},"messageId":id});
            turn.update(&mut drift, serde_json::from_value(chunk).unwrap());
        }
        turn.flush_text();
        let messages = turn
            .outbound
            .into_iter()
            .filter_map(|event| match event.unwrap() {
                DriverEvent::AssistantMessageCompleted { text, .. } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(messages, ["xxxx", "x"]);
    }

    #[test]
    fn only_agy_flushes_on_nonempty_usage_and_hides_forwarded_tools() {
        let child = "00000000-0000-4000-8000-000000000002:call_1";
        for agent in [AcpAgent::Agy, AcpAgent::Cursor, AcpAgent::Qwen] {
            let (mut turn, mut drift) = test_turn(agent);
            let chunk =
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}});
            turn.update(&mut drift, serde_json::from_value(chunk.clone()).unwrap());
            for used in [0, 10] {
                turn.update(
                    &mut drift,
                    serde_json::from_value(
                        json!({"sessionUpdate":"usage_update","used":used,"size":100}),
                    )
                    .unwrap(),
                );
                assert_eq!(turn.text.is_none(), agent == AcpAgent::Agy && used > 0);
            }
            turn.update(&mut drift, serde_json::from_value(chunk.clone()).unwrap());
            turn.outbound.clear();
            for frame in [
                json!({"sessionUpdate":"tool_call","toolCallId":child,"title":"Read"}),
                json!({"sessionUpdate":"tool_call_update","toolCallId":child,"status":"completed"}),
            ] {
                turn.update(&mut drift, serde_json::from_value(frame).unwrap());
            }
            if agent == AcpAgent::Agy {
                assert!(turn.outbound.is_empty() && turn.text.is_some());
                let request = json!({"sessionId":"s","toolCall":{"toolCallId":child,"title":"Read"},"options":[{"optionId":"ok","name":"Allow","kind":"allow_once"}]});
                turn.request_permission(
                    acp::RequestId::Number(2),
                    serde_json::from_value(request).unwrap(),
                )
                .unwrap();
                let (id, pending) = turn.permissions.first_key_value().unwrap();
                let (_, status) = pending.decision(id, ApprovalDecision::AllowOnce).unwrap();
                let id = id.clone();
                assert!(matches!(
                    turn.outbound.back(),
                    Some(Ok(DriverEvent::ApprovalRequested { .. }))
                ));
                turn.resolve_permission(&id, status);
                let completed = json!({"sessionUpdate":"tool_call_update","toolCallId":child,"status":"completed"});
                turn.update(
                    &mut drift,
                    serde_json::from_value(completed.clone()).unwrap(),
                );
                assert!(matches!(
                    turn.outbound.back(),
                    Some(Ok(DriverEvent::ToolCallCompleted { tool_call_id, result, .. }))
                        if tool_call_id == child && result.status == ToolCallStatus::Completed
                ));
                assert!(!turn.tools.contains_key(child));

                turn.update(&mut drift, serde_json::from_value(chunk).unwrap());
                turn.outbound.clear();
                let other = "00000000-0000-4000-8000-000000000002:call_2";
                for frame in [
                    completed,
                    json!({"sessionUpdate":"tool_call","toolCallId":other,"title":"Read"}),
                ] {
                    turn.update(&mut drift, serde_json::from_value(frame).unwrap());
                }
                assert!(turn.outbound.is_empty() && turn.text.is_some());
            } else {
                assert!(turn.text.is_none());
                assert!(matches!(
                    &turn.outbound[1],
                    Ok(DriverEvent::ToolCallStarted {
                        kind: ToolCallKind::Generic,
                        ..
                    })
                ));
                assert!(matches!(
                    &turn.outbound[2],
                    Ok(DriverEvent::ToolCallCompleted { .. })
                ));
            }
        }
    }

    #[test]
    fn resolves_late_subagent_titles_only_for_agy() {
        for agent in [AcpAgent::Agy, AcpAgent::Cursor, AcpAgent::Qwen] {
            let (mut turn, mut drift) = test_turn(agent);
            for frame in [
                json!({"sessionUpdate":"tool_call","toolCallId":"id","title":"invoke_subagent"}),
                json!({"sessionUpdate":"tool_call_update","toolCallId":"id","status":"completed","rawInput":{"Role":" ","TypeName":" research "}}),
            ] {
                turn.update(&mut drift, serde_json::from_value(frame).unwrap());
            }
            let expected = if agent == AcpAgent::Agy {
                ToolCallKind::SubAgent
            } else {
                ToolCallKind::Generic
            };
            assert!(
                matches!(&turn.outbound[0], Ok(DriverEvent::ToolCallStarted { kind, .. }) if *kind == expected)
            );
            let Ok(DriverEvent::ToolCallCompleted { kind, result, .. }) = &turn.outbound[1] else {
                panic!("tool should complete")
            };
            assert_eq!(*kind, expected);
            assert_eq!(
                matches!(&result.final_input, Some(ToolCallInput::Generic { title, .. }) if title == "research"),
                agent == AcpAgent::Agy
            );
        }
    }

    #[test]
    fn cursor_todos_merge_by_id_only_after_success() {
        let (mut turn, mut drift) = test_turn(AcpAgent::Cursor);
        let read =
            serde_json::json!({"id":"b","content":"Read","status":"TODO_STATUS_IN_PROGRESS"});
        let count = serde_json::json!({"id":"a","content":"Count","status":"TODO_STATUS_PENDING"});
        let done = serde_json::json!({"id":"b","content":"Read","status":"TODO_STATUS_COMPLETED"});
        for (id, todos, status) in [
            ("first", vec![read, count], "completed"),
            (
                "failed",
                vec![
                    serde_json::json!({"id":"a","content":"Count","status":"TODO_STATUS_IN_PROGRESS"}),
                ],
                "failed",
            ),
            ("last", vec![done], "completed"),
        ] {
            for update in [
                serde_json::json!({"sessionUpdate":"tool_call","toolCallId":id,"title":"Update TODOs","rawInput":{"_toolName":"updateTodos"}}),
                serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":id,"rawInput":{"_toolName":"updateTodos","todos":todos}}),
                serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status}),
            ] {
                turn.update(&mut drift, serde_json::from_value(update).unwrap());
            }
        }
        let mut plans = Vec::new();
        for event in turn.outbound {
            if let DriverEvent::PlanUpdated { steps, .. } = event.unwrap() {
                plans.push(steps);
            }
        }
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0][0].status, PlanStepStatus::InProgress);
        assert_eq!(plans[1][0].step, "Read");
        assert_eq!(plans[1][0].status, PlanStepStatus::Completed);
        assert_eq!(plans[1][1], plans[0][1]);
    }

    #[test]
    fn replaces_legacy_and_named_plans_and_honors_removal_id() {
        let (mut turn, mut drift) = test_turn(AcpAgent::Cursor);
        let entry = acp::PlanEntry::new(
            "Review",
            acp::PlanEntryPriority::High,
            acp::PlanEntryStatus::InProgress,
        );
        turn.update(
            &mut drift,
            acp::SessionUpdate::Plan(acp::Plan::new(vec![entry.clone()])),
        );
        assert!(
            matches!(turn.outbound.pop_front().unwrap().unwrap(), DriverEvent::PlanUpdated {steps, ..}
            if steps.len() == 1 && steps[0].status == PlanStepStatus::InProgress)
        );
        turn.update(
            &mut drift,
            acp::SessionUpdate::PlanUpdate(acp::PlanUpdate::new(acp::PlanUpdateContent::items(
                "current",
                vec![entry],
            ))),
        );
        assert!(
            matches!(turn.outbound.pop_front().unwrap().unwrap(), DriverEvent::PlanUpdated {steps, ..} if steps[0].step == "Review")
        );
        turn.update(
            &mut drift,
            acp::SessionUpdate::PlanRemoved(acp::PlanRemoved::new("other")),
        );
        assert!(turn.outbound.is_empty());
        turn.update(
            &mut drift,
            acp::SessionUpdate::PlanRemoved(acp::PlanRemoved::new("current")),
        );
        assert!(
            matches!(turn.outbound.pop_front().unwrap().unwrap(), DriverEvent::PlanUpdated { steps, explanation: None, .. } if steps.is_empty())
        );
    }

    #[test]
    fn permission_shortcuts_use_only_agent_advertised_options() {
        let id = ApprovalId::try_new("approval").expect("static approval ID is valid");
        let mut pending = PendingPermission {
            request_id: acp::RequestId::Number(1),
            tool_id: "opaque".to_owned(),
            options: vec![
                ApprovalOption {
                    option_id: "persistent".to_owned(),
                    label: "Always allow".to_owned(),
                    kind: ApprovalOptionKind::AllowAlways,
                },
                ApprovalOption {
                    option_id: "temporary".to_owned(),
                    label: "Allow once".to_owned(),
                    kind: ApprovalOptionKind::AllowOnce,
                },
            ],
        };
        let (outcome, status) = pending
            .decision(&id, ApprovalDecision::AllowSession)
            .unwrap();
        assert_eq!(
            outcome,
            acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
                "temporary"
            ))
        );
        assert_eq!(status, None);
        let (outcome, status) = pending
            .decision(&id, ApprovalDecision::Deny { reason: None })
            .unwrap();
        assert_eq!(outcome, acp::RequestPermissionOutcome::Cancelled);
        assert_eq!(status, Some(ToolCallStatus::Declined));

        pending.options.pop();
        assert!(matches!(
            pending.decision(&id, ApprovalDecision::AllowSession),
            Err(DriverError::InvalidApproval { .. })
        ));

        pending.options = vec![ApprovalOption {
            option_id: "never".to_owned(),
            label: "Always reject".to_owned(),
            kind: ApprovalOptionKind::DenyAlways,
        }];
        let (outcome, status) = pending
            .decision(&id, ApprovalDecision::Deny { reason: None })
            .unwrap();
        assert_eq!(
            outcome,
            acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new("never"))
        );
        assert_eq!(status, Some(ToolCallStatus::Declined));
        assert!(matches!(
            pending.decision(&id, ApprovalDecision::AllowOnce),
            Err(DriverError::InvalidApproval { .. })
        ));
        assert!(matches!(
            pending.decision(&id, ApprovalDecision::AllowSession),
            Err(DriverError::InvalidApproval { .. })
        ));
    }
}
