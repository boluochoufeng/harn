//! Streaming Codex item lifecycle, text/output deltas, MCP progress, and compaction handlers.

use harn_protocol::{AgentActivity, ContextCompactionPhase, FileChangeEntry};
use serde_json::Value;

use crate::codex::items::{
    Tier1ToolItemKind, decode_context_compaction_id, decode_sub_agent_activity,
    decode_tier1_tool_item, map_tool_status,
};
use crate::codex::protocol::{RawFileChangeEntry, parse_message_phase};
use crate::error::DriverError;
use crate::event::{DriverEvent, ToolCallInput, ToolCallKind, ToolCallResult};

use super::CodexTranslator;
use super::auto_review::DirectAutoReviewScope;
use super::wire::{
    RawAgentMessageItem, RawCommandAction, RawCommandExecutionItem, RawFileChangeItem,
    RawItemDeltaParams, RawItemNotificationParams, RawMcpToolCallProgressParams,
    RawReasoningDeltaParams, RawReasoningItem, RawThreadCompactedParams,
};

impl CodexTranslator {
    pub(super) fn handle_item_started(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemNotificationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/started params", err)
        })?;
        let item_type = parsed
            .item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match item_type {
            "userMessage" | "reasoning" => Ok(Vec::new()),
            "agentMessage" => {
                let item: RawAgentMessageItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode started agentMessage item",
                            err,
                        )
                    })?;
                if let Some(phase) = parse_message_phase(item.phase.as_deref()) {
                    self.turn.in_flight_agent_phases.insert(item.id, phase);
                }
                Ok(Vec::new())
            }
            "commandExecution" => {
                let item: RawCommandExecutionItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode started commandExecution item",
                            err,
                        )
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let actions = item
                    .command_actions
                    .into_iter()
                    .filter_map(RawCommandAction::into_command_action)
                    .collect();
                Ok(vec![DriverEvent::ToolCallStarted {
                    turn_id,
                    tool_call_id: item.id,
                    kind: ToolCallKind::CommandExecution,
                    input: ToolCallInput::Command {
                        command: item.command,
                        cwd: item.cwd,
                        description: None,
                        actions,
                    },
                }])
            }
            "fileChange" => {
                let item: RawFileChangeItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json("failed to decode started fileChange item", err)
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let changes: Vec<FileChangeEntry> = item
                    .changes
                    .into_iter()
                    .map(RawFileChangeEntry::into_entry)
                    .collect();
                self.turn
                    .in_flight_file_changes
                    .insert(item.id.clone(), changes.clone());
                Ok(vec![DriverEvent::ToolCallStarted {
                    turn_id,
                    tool_call_id: item.id,
                    kind: ToolCallKind::FileChange,
                    input: ToolCallInput::FileChange { changes },
                }])
            }
            "contextCompaction" => {
                let id = decode_context_compaction_id(parsed.item)?;
                self.turn
                    .context_compaction_item_turns
                    .insert(parsed.turn_id.clone());
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                if !self
                    .turn
                    .in_flight_compaction_items
                    .iter()
                    .any(|(existing, _)| existing == &id)
                {
                    self.turn
                        .in_flight_compaction_items
                        .push((id.clone(), turn_id.clone()));
                }
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity: AgentActivity::ContextCompaction {
                        phase: ContextCompactionPhase::Active,
                    },
                }])
            }
            "subAgentActivity" => {
                let Some((id, activity)) = decode_sub_agent_activity(parsed.item)? else {
                    return Ok(Vec::new());
                };
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                self.turn
                    .emitted_sub_agent_activities
                    .insert(id.clone(), activity.clone());
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity,
                }])
            }
            other => {
                if let Some(tier1_kind) = Tier1ToolItemKind::from_wire_type(other) {
                    let decoded = decode_tier1_tool_item(tier1_kind, parsed.item)?;
                    let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                    let input = decoded.to_generic_input();
                    self.turn.in_flight_tool_items.insert(
                        decoded.id.clone(),
                        (decoded.kind, decoded.title, decoded.arguments),
                    );
                    return Ok(vec![DriverEvent::ToolCallStarted {
                        turn_id,
                        tool_call_id: decoded.id,
                        kind: decoded.kind,
                        input,
                    }]);
                }
                tracing::debug!(
                    item_type = other,
                    "ignoring unrecognized started Codex item"
                );
                Ok(Vec::new())
            }
        }
    }

    pub(super) fn handle_agent_message_delta(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/agentMessage/delta params", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let phase = self
            .turn
            .in_flight_agent_phases
            .get(&parsed.item_id)
            .copied();
        Ok(vec![DriverEvent::AssistantMessageDelta {
            turn_id,
            item_id: parsed.item_id,
            delta: parsed.delta,
            phase,
        }])
    }

    pub(super) fn handle_reasoning_delta(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawReasoningDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/reasoning/summaryTextDelta params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        Ok(vec![DriverEvent::ReasoningDelta {
            turn_id,
            item_id: parsed.item_id,
            summary_index: parsed.summary_index,
            delta: parsed.delta,
        }])
    }

    pub(super) fn handle_command_output_delta(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemDeltaParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json(
                "failed to decode item/commandExecution/outputDelta params",
                err,
            )
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        Ok(vec![DriverEvent::ToolCallOutputDelta {
            turn_id,
            tool_call_id: parsed.item_id,
            delta: parsed.delta,
        }])
    }

    pub(super) fn handle_item_completed(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawItemNotificationParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode item/completed params", err)
        })?;
        let item_type = parsed
            .item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match item_type {
            "userMessage" => Ok(Vec::new()),
            "agentMessage" => {
                let item: RawAgentMessageItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode completed agentMessage item",
                            err,
                        )
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                let cached_phase = self.turn.in_flight_agent_phases.remove(&item.id);
                let phase = parse_message_phase(item.phase.as_deref()).or(cached_phase);
                Ok(vec![DriverEvent::AssistantMessageCompleted {
                    turn_id,
                    item_id: item.id,
                    text: item.text,
                    phase,
                }])
            }
            "reasoning" => {
                let item: RawReasoningItem =
                    serde_json::from_value(parsed.item).map_err(|err| {
                        DriverError::protocol_json("failed to decode completed reasoning item", err)
                    })?;
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::ReasoningCompleted {
                    turn_id,
                    item_id: item.id,
                    summary_parts: item.summary,
                }])
            }
            "commandExecution" => self.complete_command_item(&parsed.turn_id, parsed.item),
            "fileChange" => self.complete_file_change_item(&parsed.turn_id, parsed.item),
            "contextCompaction" => {
                let id = decode_context_compaction_id(parsed.item)?;
                self.turn
                    .context_compaction_item_turns
                    .insert(parsed.turn_id.clone());
                self.turn
                    .in_flight_compaction_items
                    .retain(|(existing_id, _)| existing_id != &id);
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity: AgentActivity::ContextCompaction {
                        phase: ContextCompactionPhase::Completed,
                    },
                }])
            }
            "subAgentActivity" => {
                let Some((id, activity)) = decode_sub_agent_activity(parsed.item)? else {
                    return Ok(Vec::new());
                };
                if self.turn.emitted_sub_agent_activities.remove(&id).as_ref() == Some(&activity) {
                    return Ok(Vec::new());
                }
                let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                Ok(vec![DriverEvent::AgentActivity {
                    turn_id,
                    activity_id: id,
                    activity,
                }])
            }
            other => {
                if let Some(tier1_kind) = Tier1ToolItemKind::from_wire_type(other) {
                    let mut decoded = decode_tier1_tool_item(tier1_kind, parsed.item)?;
                    let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
                    let previous = self.turn.in_flight_tool_items.remove(&decoded.id);
                    let auto_review = if tier1_kind == Tier1ToolItemKind::McpToolCall {
                        self.take_auto_review(DirectAutoReviewScope::McpToolCall, &decoded.id)
                    } else {
                        None
                    };
                    let needs_final_input = match previous {
                        None => true,
                        Some((prev_kind, prev_title, prev_args)) => {
                            // Retain start-time fields omitted from sparser completion payloads.
                            decoded.arguments =
                                merge_retained_arguments(prev_args.as_ref(), decoded.arguments);
                            prev_kind != decoded.kind
                                || prev_title != decoded.title
                                || prev_args != decoded.arguments
                        }
                    };
                    let final_input = needs_final_input.then(|| decoded.to_generic_input());
                    return Ok(vec![DriverEvent::ToolCallCompleted {
                        turn_id,
                        tool_call_id: decoded.id,
                        kind: decoded.kind,
                        result: ToolCallResult {
                            auto_review,
                            final_input,
                            status: decoded.status,
                            output: decoded.output,
                            exit_code: None,
                            duration_ms: decoded.duration_ms,
                            file_changes: Vec::new(),
                        },
                    }]);
                }
                tracing::debug!(
                    item_type = other,
                    "ignoring unrecognized completed Codex item"
                );
                Ok(Vec::new())
            }
        }
    }

    fn complete_command_item(
        &mut self,
        provider_turn_id: &str,
        raw_item: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let item: RawCommandExecutionItem = serde_json::from_value(raw_item).map_err(|err| {
            DriverError::protocol_json("failed to decode completed commandExecution item", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(provider_turn_id)?;
        let status = map_tool_status(item.status.as_deref(), item.exit_code);
        let auto_review = self.take_auto_review(DirectAutoReviewScope::Command, &item.id);
        Ok(vec![DriverEvent::ToolCallCompleted {
            turn_id,
            tool_call_id: item.id,
            kind: ToolCallKind::CommandExecution,
            result: ToolCallResult {
                auto_review,
                final_input: None,
                status,
                output: item.aggregated_output,
                exit_code: item.exit_code,
                duration_ms: item.duration_ms,
                file_changes: Vec::new(),
            },
        }])
    }

    fn complete_file_change_item(
        &mut self,
        provider_turn_id: &str,
        raw_item: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let item: RawFileChangeItem = serde_json::from_value(raw_item).map_err(|err| {
            DriverError::protocol_json("failed to decode completed fileChange item", err)
        })?;
        let turn_id = self.resolve_or_fallback_turn_id(provider_turn_id)?;
        let cached = self.turn.in_flight_file_changes.remove(&item.id);
        let file_changes = if item.changes.is_empty() {
            cached.unwrap_or_default()
        } else {
            item.changes
                .into_iter()
                .map(RawFileChangeEntry::into_entry)
                .collect()
        };
        let status = map_tool_status(item.status.as_deref(), None);
        let auto_review = self.take_auto_review(DirectAutoReviewScope::ApplyPatch, &item.id);
        Ok(vec![DriverEvent::ToolCallCompleted {
            turn_id,
            tool_call_id: item.id,
            kind: ToolCallKind::FileChange,
            result: ToolCallResult {
                auto_review,
                final_input: None,
                status,
                output: None,
                exit_code: None,
                duration_ms: None,
                file_changes,
            },
        }])
    }

    pub(super) fn handle_mcp_tool_call_progress(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawMcpToolCallProgressParams =
            serde_json::from_value(params).map_err(|err| {
                DriverError::protocol_json("failed to decode item/mcpToolCall/progress params", err)
            })?;
        if parsed.message.is_empty() {
            return Ok(Vec::new());
        }
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        let delta = if parsed.message.ends_with('\n') {
            parsed.message
        } else {
            format!("{}\n", parsed.message)
        };
        Ok(vec![DriverEvent::ToolCallOutputDelta {
            turn_id,
            tool_call_id: parsed.item_id,
            delta,
        }])
    }

    pub(super) fn handle_thread_compacted(
        &mut self,
        params: Value,
    ) -> Result<Vec<DriverEvent>, DriverError> {
        let parsed: RawThreadCompactedParams = serde_json::from_value(params).map_err(|err| {
            DriverError::protocol_json("failed to decode thread/compacted params", err)
        })?;
        if self
            .turn
            .context_compaction_item_turns
            .contains(&parsed.turn_id)
        {
            return Ok(Vec::new());
        }
        let turn_id = self.resolve_or_fallback_turn_id(&parsed.turn_id)?;
        self.synthetic_compaction_seq += 1;
        let activity_id = format!(
            "compaction:{}:{}",
            parsed.turn_id, self.synthetic_compaction_seq
        );
        Ok(vec![DriverEvent::AgentActivity {
            turn_id,
            activity_id,
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
        }])
    }
}

fn merge_retained_arguments(prev: Option<&Value>, next: Option<Value>) -> Option<Value> {
    match (prev, next) {
        (Some(Value::Object(prev_map)), Some(Value::Object(mut next_map))) => {
            for (key, value) in prev_map {
                next_map.entry(key.clone()).or_insert_with(|| value.clone());
            }
            Some(Value::Object(next_map))
        }
        (Some(prev_val), None) => Some(prev_val.clone()),
        (_, next_val) => next_val,
    }
}
