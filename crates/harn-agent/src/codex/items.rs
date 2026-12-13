//! Lenient decoders and formatters for Codex Tier-1 `ThreadItem` tool and lifecycle variants.

use std::collections::BTreeMap;

use harn_protocol::{AgentActivity, SubAgentActivityKind};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::DriverError;
use crate::event::{ToolCallInput, ToolCallKind, ToolCallStatus};

/// Normalized representation of a decoded Tier-1 Codex tool `ThreadItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodedToolItem {
    pub(crate) id: String,
    pub(crate) kind: ToolCallKind,
    pub(crate) title: String,
    pub(crate) arguments: Option<Value>,
    pub(crate) status: ToolCallStatus,
    pub(crate) output: Option<String>,
    pub(crate) duration_ms: Option<u64>,
}

impl DecodedToolItem {
    /// Builds the [`ToolCallInput::Generic`] payload for [`crate::DriverEvent::ToolCallStarted`]
    /// or [`crate::ToolCallResult::final_input`].
    pub(crate) fn to_generic_input(&self) -> ToolCallInput {
        ToolCallInput::Generic {
            title: self.title.clone(),
            arguments: self.arguments.clone(),
        }
    }
}

/// Maps a Codex tool status string and optional subprocess exit code to [`ToolCallStatus`].
pub(crate) fn map_tool_status(status: Option<&str>, exit_code: Option<i32>) -> ToolCallStatus {
    match status {
        Some("completed") => ToolCallStatus::Completed,
        Some("declined") => ToolCallStatus::Declined,
        Some("failed") => ToolCallStatus::Failed,
        Some("interrupted" | "cancelled") => ToolCallStatus::Cancelled,
        _ => match exit_code {
            Some(code) if code != 0 => ToolCallStatus::Failed,
            _ => ToolCallStatus::Completed,
        },
    }
}

/// Tier-1 Codex `ThreadItem` variants translated into normalized tool call events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier1ToolItemKind {
    WebSearch,
    McpToolCall,
    DynamicToolCall,
    CollabAgentToolCall,
    ImageView,
    ImageGeneration,
}

impl Tier1ToolItemKind {
    /// Classifies a Codex `ThreadItem.type` tag if it belongs to the Tier-1 tool set.
    pub(crate) fn from_wire_type(item_type: &str) -> Option<Self> {
        match item_type {
            "webSearch" => Some(Self::WebSearch),
            "mcpToolCall" => Some(Self::McpToolCall),
            "dynamicToolCall" => Some(Self::DynamicToolCall),
            "collabAgentToolCall" => Some(Self::CollabAgentToolCall),
            "imageView" => Some(Self::ImageView),
            "imageGeneration" => Some(Self::ImageGeneration),
            _ => None,
        }
    }
}

/// Decodes a Codex Tier-1 tool `ThreadItem` payload.
pub(crate) fn decode_tier1_tool_item(
    kind: Tier1ToolItemKind,
    raw_item: Value,
) -> Result<DecodedToolItem, DriverError> {
    match kind {
        Tier1ToolItemKind::WebSearch => decode_web_search(raw_item),
        Tier1ToolItemKind::McpToolCall => decode_mcp_tool_call(raw_item),
        Tier1ToolItemKind::DynamicToolCall => decode_dynamic_tool_call(raw_item),
        Tier1ToolItemKind::CollabAgentToolCall => decode_collab_agent_tool_call(raw_item),
        Tier1ToolItemKind::ImageView => decode_image_view(raw_item),
        Tier1ToolItemKind::ImageGeneration => decode_image_generation(raw_item),
    }
}

/// Decodes a `contextCompaction` `ThreadItem` and returns its item identifier.
pub(crate) fn decode_context_compaction_id(raw_item: Value) -> Result<String, DriverError> {
    #[derive(Debug, Deserialize)]
    struct RawContextCompactionItem {
        id: String,
    }
    let item: RawContextCompactionItem = serde_json::from_value(raw_item).map_err(|err| {
        DriverError::protocol_json("failed to decode contextCompaction item", err)
    })?;
    Ok(item.id)
}

/// Decodes a `subAgentActivity` `ThreadItem` into a neutral [`AgentActivity::SubAgent`] event.
///
/// Returns `Ok(None)` when `kind` is an unrecognized future activity tag.
pub(crate) fn decode_sub_agent_activity(
    raw_item: Value,
) -> Result<Option<(String, AgentActivity)>, DriverError> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawSubAgentActivityItem {
        id: String,
        #[serde(default)]
        agent_path: String,
        #[serde(default)]
        agent_thread_id: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        reasoning_effort: Option<String>,
    }

    let item: RawSubAgentActivityItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode subAgentActivity item", err))?;

    let activity = match item.kind.trim() {
        "started" => SubAgentActivityKind::Started,
        "interacted" => SubAgentActivityKind::Interacted,
        "interrupted" => SubAgentActivityKind::Interrupted,
        "completed" => SubAgentActivityKind::Completed,
        other => {
            tracing::debug!(
                sub_agent_kind = other,
                "ignoring unrecognized Codex subAgentActivity kind"
            );
            return Ok(None);
        }
    };

    let agent_path = non_empty_trimmed(&item.agent_path)
        .unwrap_or("sub-agent")
        .to_owned();
    let agent_thread_id = non_empty_trimmed(&item.agent_thread_id).map(str::to_owned);
    let model = non_empty_trimmed_opt(item.model.as_deref()).map(str::to_owned);
    let reasoning_effort =
        non_empty_trimmed_opt(item.reasoning_effort.as_deref()).map(str::to_owned);

    Ok(Some((
        item.id,
        AgentActivity::SubAgent {
            agent_path,
            agent_thread_id,
            activity,
            model,
            reasoning_effort,
        },
    )))
}

pub(crate) fn non_empty_trimmed(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(crate) fn non_empty_trimmed_opt(raw: Option<&str>) -> Option<&str> {
    raw.and_then(non_empty_trimmed)
}

fn non_negative_duration_ms(raw: Option<i64>) -> Option<u64> {
    raw.and_then(|ms| u64::try_from(ms).ok())
}

fn format_media_url(label: &str, url: &str) -> String {
    if url
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        // Suppress inline data URIs so multi-MiB base64 payloads never enter Turso or WS frames.
        let mime = url[5..]
            .split([';', ','])
            .next()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        return match mime {
            Some(mime) => format!("[{label}: {mime}]"),
            None => format!("[{label}: inline data]"),
        };
    }
    format!("[{label}: {url}]")
}

// ---------------------------------------------------------------------------
// webSearch
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RawWebSearchAction {
    Search {
        #[serde(default)]
        query: Option<String>,
        #[serde(default)]
        queries: Option<Vec<String>>,
    },
    OpenPage {
        #[serde(default)]
        url: Option<String>,
    },
    FindInPage {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        pattern: Option<String>,
    },
    Other,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWebSearchItem {
    id: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    action: Option<RawWebSearchAction>,
    #[serde(default)]
    results: Option<Vec<Value>>,
}

fn decode_web_search(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    let item: RawWebSearchItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode webSearch item", err))?;
    let top_query = non_empty_trimmed(&item.query);

    let (kind, title, arguments) = match item.action {
        Some(RawWebSearchAction::OpenPage { url }) => {
            let url = non_empty_trimmed_opt(url.as_deref());
            let mut args = Map::new();
            args.insert("action".to_owned(), Value::String("openPage".to_owned()));
            if let Some(u) = url {
                args.insert("url".to_owned(), Value::String(u.to_owned()));
            }
            if let Some(q) = top_query {
                args.insert("query".to_owned(), Value::String(q.to_owned()));
            }
            (
                ToolCallKind::Fetch,
                url.or(top_query).unwrap_or("web page").to_owned(),
                Some(Value::Object(args)),
            )
        }
        Some(RawWebSearchAction::FindInPage { url, pattern }) => {
            let url = non_empty_trimmed_opt(url.as_deref());
            let pattern = non_empty_trimmed_opt(pattern.as_deref());
            let title = match (pattern, url) {
                (Some(p), Some(u)) => format!("{p} in {u}"),
                (Some(p), None) => p.to_owned(),
                (None, Some(u)) => u.to_owned(),
                (None, None) => top_query.unwrap_or("page").to_owned(),
            };
            let mut args = Map::new();
            args.insert("action".to_owned(), Value::String("findInPage".to_owned()));
            if let Some(p) = pattern {
                args.insert("pattern".to_owned(), Value::String(p.to_owned()));
            }
            if let Some(u) = url {
                args.insert("url".to_owned(), Value::String(u.to_owned()));
            }
            (ToolCallKind::Search, title, Some(Value::Object(args)))
        }
        Some(RawWebSearchAction::Search { query, queries }) => {
            let action_query = non_empty_trimmed_opt(query.as_deref());
            let queries_list: Vec<&str> = queries
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter_map(|q| non_empty_trimmed(q))
                .collect();
            let title = if let Some(q) = action_query {
                q.to_owned()
            } else if !queries_list.is_empty() {
                queries_list.join(", ")
            } else {
                top_query.unwrap_or("web").to_owned()
            };
            let mut args = Map::new();
            args.insert("action".to_owned(), Value::String("search".to_owned()));
            if let Some(q) = action_query.or(top_query) {
                args.insert("query".to_owned(), Value::String(q.to_owned()));
            }
            if !queries_list.is_empty() {
                args.insert(
                    "queries".to_owned(),
                    Value::Array(
                        queries_list
                            .into_iter()
                            .map(|q| Value::String(q.to_owned()))
                            .collect(),
                    ),
                );
            }
            (ToolCallKind::Search, title, Some(Value::Object(args)))
        }
        None | Some(RawWebSearchAction::Other | RawWebSearchAction::Unknown) => (
            ToolCallKind::Search,
            top_query.unwrap_or("web").to_owned(),
            top_query.map(|q| json!({ "query": q })),
        ),
    };

    let output = item.results.as_deref().and_then(format_web_search_results);

    Ok(DecodedToolItem {
        id: item.id,
        kind,
        title,
        arguments,
        status: ToolCallStatus::Completed,
        output,
        duration_ms: None,
    })
}

fn first_non_empty_field<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
        .and_then(non_empty_trimmed)
}

fn format_web_search_results(results: &[Value]) -> Option<String> {
    let lines: Vec<String> = results
        .iter()
        .filter_map(|entry| match entry {
            Value::Null => None,
            Value::String(s) => non_empty_trimmed(s).map(|t| format!("- {t}")),
            Value::Object(map) => {
                let title = first_non_empty_field(map, &["title", "name"]);
                let url = first_non_empty_field(map, &["url", "link"]);
                let snippet = first_non_empty_field(
                    map,
                    &["snippet", "description", "summary", "text", "content"],
                );
                let header = match (title, url) {
                    (Some(t), Some(u)) => Some(format!("- {t} ({u})")),
                    (Some(t), None) => Some(format!("- {t}")),
                    (None, Some(u)) => Some(format!("- {u}")),
                    (None, None) => None,
                };
                match (header, snippet) {
                    (Some(h), Some(s)) => Some(format!("{h}\n  {s}")),
                    (Some(h), None) => Some(h),
                    (None, Some(s)) => Some(format!("- {s}")),
                    (None, None) => Some(entry.to_string()),
                }
            }
            other => Some(other.to_string()),
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

// ---------------------------------------------------------------------------
// mcpToolCall
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpToolCallResult {
    #[serde(default)]
    content: Vec<Value>,
    #[serde(default)]
    structured_content: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RawMcpToolCallError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpToolCallItem {
    id: String,
    #[serde(default)]
    server: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    result: Option<RawMcpToolCallResult>,
    #[serde(default)]
    error: Option<RawMcpToolCallError>,
    #[serde(default)]
    duration_ms: Option<i64>,
}

fn decode_mcp_tool_call(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    let item: RawMcpToolCallItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode mcpToolCall item", err))?;

    let server = non_empty_trimmed(&item.server);
    let tool = non_empty_trimmed(&item.tool);
    let title = match (server, tool) {
        (Some(s), Some(t)) => format!("{s}/{t}"),
        (None, Some(t)) => t.to_owned(),
        (Some(s), None) => s.to_owned(),
        (None, None) => "MCP tool".to_owned(),
    };

    let status = if item.status.is_none() && item.error.is_some() {
        ToolCallStatus::Failed
    } else {
        map_tool_status(item.status.as_deref(), None)
    };
    let output = format_mcp_tool_output(item.result.as_ref(), item.error.as_ref());

    Ok(DecodedToolItem {
        id: item.id,
        kind: ToolCallKind::Generic,
        title,
        arguments: (!item.arguments.is_null()).then_some(item.arguments),
        status,
        output,
        duration_ms: non_negative_duration_ms(item.duration_ms),
    })
}

fn format_mcp_content_block(block: &Value) -> Option<String> {
    match block {
        Value::Null => None,
        Value::String(s) => non_empty_trimmed(s).map(str::to_owned),
        Value::Object(map) => {
            let block_type = map.get("type").and_then(Value::as_str);
            match block_type {
                Some("text") => map
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                Some("image") => Some(
                    map.get("mimeType")
                        .and_then(Value::as_str)
                        .and_then(non_empty_trimmed)
                        .map_or_else(|| "[image]".to_owned(), |mime| format!("[image: {mime}]")),
                ),
                Some("audio") => Some(
                    map.get("mimeType")
                        .and_then(Value::as_str)
                        .and_then(non_empty_trimmed)
                        .map_or_else(|| "[audio]".to_owned(), |mime| format!("[audio: {mime}]")),
                ),
                Some("resource_link") => {
                    let uri = first_non_empty_field(map, &["uri"]);
                    let name = first_non_empty_field(map, &["name"]);
                    match (name, uri) {
                        (Some(n), Some(u)) => Some(format!("[resource: {n} ({u})]")),
                        (None, Some(u)) => Some(format!("[resource: {u}]")),
                        (Some(n), None) => Some(format!("[resource: {n}]")),
                        (None, None) => Some(block.to_string()),
                    }
                }
                Some("resource") => {
                    if let Some(res) = map.get("resource").and_then(Value::as_object) {
                        if let Some(text) = res
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            return Some(text.to_owned());
                        }
                        if let Some(uri) = first_non_empty_field(res, &["uri"]) {
                            return Some(format!("[resource: {uri}]"));
                        }
                    }
                    Some(block.to_string())
                }
                _ => map
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some(block.to_string())),
            }
        }
        other => Some(other.to_string()),
    }
}

fn format_mcp_tool_output(
    result: Option<&RawMcpToolCallResult>,
    error: Option<&RawMcpToolCallError>,
) -> Option<String> {
    let result_text = result.and_then(|res| {
        let parts: Vec<String> = res
            .content
            .iter()
            .filter_map(format_mcp_content_block)
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
        res.structured_content
            .as_ref()
            .filter(|val| !val.is_null())
            .and_then(|val| serde_json::to_string_pretty(val).ok())
    });

    let err_text = error
        .map(|err| err.message.as_str())
        .and_then(non_empty_trimmed);

    match (err_text, result_text) {
        (Some(err), Some(res)) if res.trim() != err => Some(format!("{err}\n{res}")),
        (Some(err), _) => Some(err.to_owned()),
        (None, Some(res)) => Some(res),
        (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// dynamicToolCall
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDynamicToolCallItem {
    id: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    content_items: Option<Vec<Value>>,
    #[serde(default)]
    duration_ms: Option<i64>,
}

fn decode_dynamic_tool_call(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    let item: RawDynamicToolCallItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode dynamicToolCall item", err))?;

    let namespace = non_empty_trimmed_opt(item.namespace.as_deref());
    let tool = non_empty_trimmed(&item.tool);
    let title = match (namespace, tool) {
        (Some(ns), Some(t)) => format!("{ns}/{t}"),
        (None, Some(t)) => t.to_owned(),
        (Some(ns), None) => ns.to_owned(),
        (None, None) => "Dynamic tool".to_owned(),
    };

    let status = match item.status.as_deref() {
        Some("failed") => ToolCallStatus::Failed,
        Some("declined") => ToolCallStatus::Declined,
        Some("interrupted" | "cancelled") => ToolCallStatus::Cancelled,
        _ if item.success == Some(false) => ToolCallStatus::Failed,
        _ => ToolCallStatus::Completed,
    };

    let output = item
        .content_items
        .as_deref()
        .and_then(format_dynamic_content_items);

    Ok(DecodedToolItem {
        id: item.id,
        kind: ToolCallKind::Generic,
        title,
        arguments: (!item.arguments.is_null()).then_some(item.arguments),
        status,
        output,
        duration_ms: non_negative_duration_ms(item.duration_ms),
    })
}

fn format_dynamic_content_items(items: &[Value]) -> Option<String> {
    let parts: Vec<String> = items
        .iter()
        .filter_map(|entry| match entry {
            Value::Null => None,
            Value::String(s) => non_empty_trimmed(s).map(str::to_owned),
            Value::Object(map) => match map.get("type").and_then(Value::as_str) {
                Some("inputText") => map
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                Some("inputImage") => map
                    .get("imageUrl")
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed)
                    .map(|url| format_media_url("image", url)),
                Some("inputAudio") => map
                    .get("audioUrl")
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed)
                    .map(|url| format_media_url("audio", url)),
                _ => map
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some(entry.to_string())),
            },
            other => Some(other.to_string()),
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

// ---------------------------------------------------------------------------
// collabAgentToolCall
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCollabAgentState {
    status: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCollabAgentToolCallItem {
    id: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    sender_thread_id: Option<String>,
    #[serde(default)]
    receiver_thread_ids: Vec<String>,
    #[serde(default)]
    agents_states: BTreeMap<String, RawCollabAgentState>,
}

fn humanize_collab_tool(raw: &str) -> &str {
    match raw {
        "spawnAgent" => "spawn agent",
        "sendInput" => "send input",
        "resumeAgent" => "resume agent",
        "wait" => "wait",
        "closeAgent" => "close agent",
        "sendMessage" => "send message",
        "followupTask" => "follow-up task",
        "interruptAgent" => "interrupt agent",
        "listAgents" => "list agents",
        other => other,
    }
}

fn decode_collab_agent_tool_call(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    let item: RawCollabAgentToolCallItem = serde_json::from_value(raw_item).map_err(|err| {
        DriverError::protocol_json("failed to decode collabAgentToolCall item", err)
    })?;

    let tool = non_empty_trimmed(&item.tool);
    let title = tool
        .map(humanize_collab_tool)
        .unwrap_or("delegate")
        .to_owned();

    let mut args = Map::new();
    if let Some(t) = tool {
        args.insert("tool".to_owned(), Value::String(t.to_owned()));
    }
    if let Some(prompt) = non_empty_trimmed_opt(item.prompt.as_deref()) {
        args.insert("prompt".to_owned(), Value::String(prompt.to_owned()));
    }
    if let Some(model) = non_empty_trimmed_opt(item.model.as_deref()) {
        args.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(effort) = non_empty_trimmed_opt(item.reasoning_effort.as_deref()) {
        args.insert(
            "reasoningEffort".to_owned(),
            Value::String(effort.to_owned()),
        );
    }
    if let Some(sender) = non_empty_trimmed_opt(item.sender_thread_id.as_deref()) {
        args.insert(
            "senderThreadId".to_owned(),
            Value::String(sender.to_owned()),
        );
    }
    if !item.receiver_thread_ids.is_empty() {
        args.insert(
            "receiverThreadIds".to_owned(),
            Value::Array(
                item.receiver_thread_ids
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }

    let state_lines: Vec<String> = item
        .agents_states
        .into_iter()
        .map(|(agent_id, state)| {
            if let Some(msg) = non_empty_trimmed_opt(state.message.as_deref()) {
                format!("{agent_id}: {} — {msg}", state.status)
            } else {
                format!("{agent_id}: {}", state.status)
            }
        })
        .collect();

    Ok(DecodedToolItem {
        id: item.id,
        kind: ToolCallKind::SubAgent,
        title,
        arguments: (!args.is_empty()).then_some(Value::Object(args)),
        status: map_tool_status(item.status.as_deref(), None),
        output: (!state_lines.is_empty()).then(|| state_lines.join("\n")),
        duration_ms: None,
    })
}

// ---------------------------------------------------------------------------
// imageView & imageGeneration
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RawImageViewItem {
    id: String,
    #[serde(default)]
    path: String,
}

fn decode_image_view(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    let item: RawImageViewItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode imageView item", err))?;

    let path = non_empty_trimmed(&item.path);
    Ok(DecodedToolItem {
        id: item.id,
        kind: ToolCallKind::Read,
        title: path.unwrap_or("image").to_owned(),
        arguments: path.map(|p| json!({ "path": p })),
        status: ToolCallStatus::Completed,
        output: None,
        duration_ms: None,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawImageGenerationItem {
    id: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    revised_prompt: Option<String>,
    #[serde(default)]
    saved_path: Option<String>,
    #[serde(default)]
    failure: Option<Value>,
    #[serde(default)]
    generation_id: Option<String>,
    #[serde(default)]
    transparent_background: Option<bool>,
}

fn decode_image_generation(raw_item: Value) -> Result<DecodedToolItem, DriverError> {
    // Deliberately omits inline base64 `result` payloads so multi-MiB blobs never enter the event log.
    let item: RawImageGenerationItem = serde_json::from_value(raw_item)
        .map_err(|err| DriverError::protocol_json("failed to decode imageGeneration item", err))?;

    let mut args = Map::new();
    if let Some(gen_id) = non_empty_trimmed_opt(item.generation_id.as_deref()) {
        args.insert("generationId".to_owned(), Value::String(gen_id.to_owned()));
    }
    if let Some(transparent) = item.transparent_background {
        args.insert("transparentBackground".to_owned(), Value::Bool(transparent));
    }

    let status = if item.failure.is_some() {
        ToolCallStatus::Failed
    } else {
        map_tool_status(item.status.as_deref(), None)
    };

    let mut lines = Vec::new();
    if let Some(failure) = item.failure.as_ref().filter(|v| !v.is_null()) {
        lines.push(format_image_generation_failure(failure));
    }
    if let Some(path) = non_empty_trimmed_opt(item.saved_path.as_deref()) {
        lines.push(format!("Saved to: {path}"));
    }
    if let Some(prompt) = non_empty_trimmed_opt(item.revised_prompt.as_deref()) {
        lines.push(format!("Prompt: {prompt}"));
    }

    Ok(DecodedToolItem {
        id: item.id,
        kind: ToolCallKind::ImageGeneration,
        title: non_empty_trimmed_opt(item.saved_path.as_deref())
            .unwrap_or("")
            .to_owned(),
        arguments: (!args.is_empty()).then_some(Value::Object(args)),
        status,
        output: (!lines.is_empty()).then(|| lines.join("\n")),
        duration_ms: None,
    })
}

fn format_image_generation_failure(failure: &Value) -> String {
    if let Some(map) = failure.as_object()
        && map.get("type").and_then(Value::as_str) == Some("usageLimitExceeded")
    {
        if let Some(limit_id) = first_non_empty_field(map, &["limitId"]) {
            return format!("Failed: usage limit exceeded ({limit_id})");
        }
        return "Failed: usage limit exceeded".to_owned();
    }
    format!("Failed: {failure}")
}
