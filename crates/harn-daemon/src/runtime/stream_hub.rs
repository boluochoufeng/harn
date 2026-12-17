//! Buffers unfinished turn items and publishes live updates in snapshot order.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use harn_protocol::{
    AssistantMessageEvent, EventPayload, NOTIF_THREAD_STREAM_DELTA, NOTIF_THREAD_STREAM_SNAPSHOT,
    ReasoningEvent, RpcNotification, StreamDelta, StreamSnapshotItem, ThreadId,
    ThreadStreamDeltaNotification, ThreadStreamSnapshotNotification, TurnId, WorkspaceId,
};
use tokio::sync::broadcast;

use crate::ids::now_unix_ms;

/// Absorbs bursts of token and tool output before a slow subscriber needs a snapshot.
pub(crate) const STREAM_BUS_CAPACITY: usize = 2048;
/// Bounds each assistant or reasoning prefix retained for reconnect and interruption.
const MAX_LIVE_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Keeps the latest 64 KiB of a running tool's output for reconnects.
const MAX_LIVE_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Shares one ordered live update among subscribers.
#[derive(Debug, Clone)]
pub(crate) struct StreamEnvelope {
    /// Orders this update relative to snapshot boundaries.
    pub(crate) stream_seq: u64,
    /// Carries the update without copying its text per receiver.
    pub(crate) message: Arc<StreamMessage>,
}

/// Identifies a push that never consumes a durable event sequence.
#[derive(Debug)]
pub(crate) enum StreamMessage {
    /// Extends one buffered item.
    Delta(ThreadStreamDeltaNotification),
    /// Replaces all buffered items in a turn.
    Snapshot(ThreadStreamSnapshotNotification),
}

impl StreamMessage {
    /// Selects updates visible to the subscriber's workspace.
    pub(crate) fn matches_workspace(&self, filter: Option<&WorkspaceId>) -> bool {
        filter.is_none_or(|id| match self {
            Self::Delta(n) => &n.workspace_id == id,
            Self::Snapshot(n) => &n.workspace_id == id,
        })
    }

    /// Encodes the payload under its live JSON-RPC method.
    pub(crate) fn to_notification(&self) -> Result<RpcNotification, serde_json::Error> {
        let (method, params) = match self {
            Self::Delta(n) => (NOTIF_THREAD_STREAM_DELTA, serde_json::to_value(n)?),
            Self::Snapshot(n) => (NOTIF_THREAD_STREAM_SNAPSHOT, serde_json::to_value(n)?),
        };
        Ok(RpcNotification::new(method, Some(params)))
    }
}

#[derive(Default)]
struct InFlightState {
    stream_seq: u64,
    turns: HashMap<(ThreadId, TurnId), InFlightTurn>,
}

struct InFlightTurn {
    workspace_id: WorkspaceId,
    items: Vec<BufferedItem>,
    updated_at_ms: i64,
}

struct BufferedItem {
    snapshot: StreamSnapshotItem,
    // Counts incoming bytes across all sections, including a character split by the cap.
    remaining: usize,
    started_at: Instant,
}

#[derive(PartialEq, Eq)]
enum ItemKey<'a> {
    Assistant(&'a str),
    Reasoning(&'a str),
    Tool(&'a str),
}

impl BufferedItem {
    fn key(&self) -> ItemKey<'_> {
        match &self.snapshot {
            StreamSnapshotItem::AssistantMessage { item_id, .. } => ItemKey::Assistant(item_id),
            StreamSnapshotItem::Reasoning { item_id, .. } => ItemKey::Reasoning(item_id),
            StreamSnapshotItem::ToolOutput { tool_call_id, .. } => ItemKey::Tool(tool_call_id),
            _ => unreachable!("only mapped driver items enter the live buffer"),
        }
    }
}

impl InFlightTurn {
    fn item(&mut self, key: ItemKey<'_>) -> &mut BufferedItem {
        if let Some(index) = self.items.iter().position(|item| item.key() == key) {
            return &mut self.items[index];
        }
        let snapshot = match key {
            ItemKey::Assistant(id) => StreamSnapshotItem::AssistantMessage {
                item_id: id.to_owned(),
                text: String::new(),
                phase: None,
                started_at_ms: self.updated_at_ms,
            },
            ItemKey::Reasoning(id) => StreamSnapshotItem::Reasoning {
                item_id: id.to_owned(),
                summary_parts: Vec::new(),
                started_at_ms: self.updated_at_ms,
            },
            ItemKey::Tool(id) => StreamSnapshotItem::ToolOutput {
                tool_call_id: id.to_owned(),
                output: String::new(),
                updated_at_ms: self.updated_at_ms,
            },
        };
        self.items.push_mut(BufferedItem {
            snapshot,
            remaining: MAX_LIVE_TEXT_BYTES,
            started_at: Instant::now(),
        })
    }
}

/// Orders live broadcasts and snapshots independently of durable publications.
pub(crate) struct StreamHub {
    in_flight_lock: Mutex<InFlightState>,
    stream_bus: broadcast::Sender<StreamEnvelope>,
}

impl StreamHub {
    /// Starts an empty stream ring with its own sequence space.
    pub(crate) fn new() -> Self {
        Self {
            in_flight_lock: Mutex::default(),
            stream_bus: broadcast::channel(STREAM_BUS_CAPACITY).0,
        }
    }

    /// Subscribes before capturing the snapshot cut.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<StreamEnvelope> {
        self.stream_bus.subscribe()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InFlightState> {
        self.in_flight_lock
            .lock()
            .expect("live buffers and stream order must remain consistent")
    }

    fn publish(&self, state: &mut InFlightState, message: StreamMessage) {
        state.stream_seq += 1;
        let _ = self.stream_bus.send(StreamEnvelope {
            stream_seq: state.stream_seq,
            message: Arc::new(message),
        });
    }

    /// Commits a chunk to the buffer and the ring under the same snapshot cut.
    pub(crate) fn push_delta(&self, notif: ThreadStreamDeltaNotification) {
        let mut state = self.lock();
        let turn = state
            .turns
            .entry((notif.thread_id.clone(), notif.turn_id.clone()))
            .or_insert_with(|| InFlightTurn {
                workspace_id: notif.workspace_id.clone(),
                items: Vec::new(),
                updated_at_ms: notif.created_at_ms,
            });
        turn.updated_at_ms = notif.created_at_ms;
        apply_delta(turn, &notif.delta, notif.created_at_ms);
        self.publish(&mut state, StreamMessage::Delta(notif));
    }

    fn clear_item(&self, thread_id: &ThreadId, turn_id: &TurnId, item_key: ItemKey<'_>) {
        let mut state = self.lock();
        let key = (thread_id.clone(), turn_id.clone());
        if let Some(turn) = state.turns.get_mut(&key) {
            turn.items.retain(|item| item.key() != item_key);
            if turn.items.is_empty() {
                state.turns.remove(&key);
            }
        }
    }

    /// Removes the live prefix replaced by a committed assistant message.
    pub(crate) fn clear_assistant_item(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        item_id: &str,
    ) {
        self.clear_item(thread_id, turn_id, ItemKey::Assistant(item_id));
    }

    /// Returns elapsed milliseconds since the first live delta for a reasoning item, if buffered.
    pub(crate) fn reasoning_duration_ms(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        item_id: &str,
    ) -> Option<u64> {
        let state = self.lock();
        let turn = state.turns.get(&(thread_id.clone(), turn_id.clone()))?;
        let item = turn
            .items
            .iter()
            .find(|item| item.key() == ItemKey::Reasoning(item_id))?;
        Some(elapsed_ms(item.started_at))
    }

    /// Removes the sections replaced by a committed reasoning summary.
    pub(crate) fn clear_reasoning_item(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        item_id: &str,
    ) {
        self.clear_item(thread_id, turn_id, ItemKey::Reasoning(item_id));
    }

    /// Removes the output tail replaced by a committed tool result.
    pub(crate) fn clear_tool_output(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        tool_call_id: &str,
    ) {
        self.clear_item(thread_id, turn_id, ItemKey::Tool(tool_call_id));
    }

    /// Snapshots unfinished text in first-seen order until each append commits.
    pub(crate) fn partial_milestones(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Vec<EventPayload> {
        let state = self.lock();
        let Some(turn) = state.turns.get(&(thread_id.clone(), turn_id.clone())) else {
            return Vec::new();
        };
        turn.items
            .iter()
            .filter_map(|item| match &item.snapshot {
                StreamSnapshotItem::AssistantMessage {
                    item_id,
                    text,
                    phase,
                    ..
                } if !text.is_empty() => {
                    Some(EventPayload::AssistantMessage(AssistantMessageEvent {
                        item_id: item_id.clone(),
                        text: text.clone(),
                        phase: *phase,
                        incomplete: true,
                    }))
                }
                StreamSnapshotItem::Reasoning {
                    item_id,
                    summary_parts,
                    ..
                } => {
                    let mut summary_parts = summary_parts.clone();
                    summary_parts.retain(|part| !part.is_empty());
                    (!summary_parts.is_empty()).then(|| {
                        EventPayload::Reasoning(ReasoningEvent {
                            item_id: item_id.clone(),
                            summary_parts,
                            duration_ms: Some(elapsed_ms(item.started_at)),
                        })
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// Clears any live items left over at a terminal boundary on all subscribers.
    pub(crate) fn clear_turn(&self, thread_id: &ThreadId, turn_id: &TurnId) {
        let mut state = self.lock();
        if let Some(turn) = state.turns.remove(&(thread_id.clone(), turn_id.clone())) {
            self.publish(
                &mut state,
                StreamMessage::Snapshot(ThreadStreamSnapshotNotification {
                    thread_id: thread_id.clone(),
                    workspace_id: turn.workspace_id,
                    turn_id: turn_id.clone(),
                    items: Vec::new(),
                    updated_at_ms: now_unix_ms(),
                }),
            );
        }
    }

    /// Discards live turns belonging to a deleted thread under the catalog barrier.
    pub(crate) fn clear_thread(&self, thread_id: &ThreadId) {
        self.lock().turns.retain(|(tid, _), _| tid != thread_id);
    }

    /// Discards live turns whose workspaces were deleted under the catalog barrier.
    pub(crate) fn clear_workspaces(&self, workspace_ids: &[WorkspaceId]) {
        self.lock()
            .turns
            .retain(|_, turn| !workspace_ids.contains(&turn.workspace_id));
    }

    /// Captures active turns and the last live sequence included in their buffers.
    pub(crate) fn snapshot_for_workspace(
        &self,
        filter: Option<&WorkspaceId>,
    ) -> (u64, Vec<ThreadStreamSnapshotNotification>) {
        let state = self.lock();
        let snapshots = state
            .turns
            .iter()
            .filter(|(_, turn)| {
                !turn.items.is_empty() && filter.is_none_or(|id| id == &turn.workspace_id)
            })
            .map(
                |((thread_id, turn_id), turn)| ThreadStreamSnapshotNotification {
                    thread_id: thread_id.clone(),
                    workspace_id: turn.workspace_id.clone(),
                    turn_id: turn_id.clone(),
                    items: turn
                        .items
                        .iter()
                        .map(|item| item.snapshot.clone())
                        .collect(),
                    updated_at_ms: turn.updated_at_ms,
                },
            )
            .collect();
        (state.stream_seq, snapshots)
    }
}

fn elapsed_ms(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn append_prefix(text: &mut String, remaining: &mut usize, delta: &str) {
    text.push_str(&delta[..delta.floor_char_boundary(*remaining)]);
    *remaining = remaining.saturating_sub(delta.len());
}

fn apply_delta(turn: &mut InFlightTurn, delta: &StreamDelta, now: i64) {
    let key = match delta {
        StreamDelta::AssistantMessage { item_id, .. } => ItemKey::Assistant(item_id),
        StreamDelta::Reasoning {
            item_id,
            summary_index,
            ..
        } => {
            // Sparse provider indices must not allocate an unbounded vector of empty sections.
            if *summary_index as usize >= MAX_LIVE_TEXT_BYTES / size_of::<String>() {
                return;
            }
            ItemKey::Reasoning(item_id)
        }
        StreamDelta::ToolOutput { tool_call_id, .. } => ItemKey::Tool(tool_call_id),
        _ => unreachable!("the driver mapper produces only supported live variants"),
    };
    let item = turn.item(key);
    match (&mut item.snapshot, delta) {
        (
            StreamSnapshotItem::AssistantMessage {
                text,
                phase: current_phase,
                ..
            },
            StreamDelta::AssistantMessage { delta, phase, .. },
        ) => {
            *current_phase = phase.or(*current_phase);
            append_prefix(text, &mut item.remaining, delta);
        }
        (
            StreamSnapshotItem::Reasoning { summary_parts, .. },
            StreamDelta::Reasoning {
                summary_index,
                delta,
                ..
            },
        ) => {
            let index = *summary_index as usize;
            if summary_parts.len() <= index {
                summary_parts.resize_with(index + 1, String::new);
            }
            append_prefix(&mut summary_parts[index], &mut item.remaining, delta);
        }
        (
            StreamSnapshotItem::ToolOutput {
                output,
                updated_at_ms,
                ..
            },
            StreamDelta::ToolOutput { delta, .. },
        ) => {
            *updated_at_ms = now;
            let trim = (output.len() + delta.len()).saturating_sub(MAX_LIVE_TOOL_OUTPUT_BYTES);
            output.drain(..output.ceil_char_boundary(trim));
            let start = delta.len().saturating_sub(MAX_LIVE_TOOL_OUTPUT_BYTES);
            output.push_str(&delta[delta.ceil_char_boundary(start)..]);
        }
        _ => unreachable!("item keys match deltas to snapshots of the same kind"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn backdate_reasoning(
        hub: &StreamHub,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        item_id: &str,
        age: Duration,
    ) {
        let mut state = hub.lock();
        let turn = state
            .turns
            .get_mut(&(thread_id.clone(), turn_id.clone()))
            .unwrap();
        let item = turn
            .items
            .iter_mut()
            .find(|item| item.key() == ItemKey::Reasoning(item_id))
            .unwrap();
        item.started_at = item
            .started_at
            .checked_sub(age)
            .expect("test host monotonic clock must exceed backdated reasoning duration");
    }

    fn update(delta: StreamDelta) -> ThreadStreamDeltaNotification {
        ThreadStreamDeltaNotification {
            thread_id: ThreadId::try_new("thr_live").unwrap(),
            workspace_id: WorkspaceId::try_new("ws_live").unwrap(),
            turn_id: TurnId::try_new("trn_live").unwrap(),
            delta,
            created_at_ms: 123,
        }
    }

    #[test]
    fn interrupted_turn_preserves_item_and_section_order_without_tool_output() {
        let hub = StreamHub::new();
        let reasoning = |summary_index, text: &str| {
            update(StreamDelta::Reasoning {
                item_id: "shared".into(),
                summary_index,
                delta: text.into(),
            })
        };
        let first = reasoning(2, "last");
        hub.push_delta(first.clone());
        backdate_reasoning(
            &hub,
            &first.thread_id,
            &first.turn_id,
            "shared",
            Duration::from_millis(1_500),
        );
        hub.push_delta(update(StreamDelta::ToolOutput {
            tool_call_id: "shared".into(),
            delta: "out".into(),
        }));
        hub.push_delta(update(StreamDelta::AssistantMessage {
            item_id: "shared".into(),
            delta: "draft".into(),
            phase: None,
        }));
        hub.push_delta(reasoning(0, "first"));
        hub.push_delta(reasoning(0, "!"));
        let partials = hub.partial_milestones(&first.thread_id, &first.turn_id);
        assert!(matches!(partials.as_slice(),
            [EventPayload::Reasoning(reason), EventPayload::AssistantMessage(message)]
                if reason.summary_parts == ["first!", "last"]
                    && reason.duration_ms.is_some_and(|ms| ms >= 1_500)
                    && message.incomplete
                    && message.text == "draft"
        ));
        assert_eq!(hub.snapshot_for_workspace(None).1[0].items.len(), 3);
    }

    #[test]
    fn utf8_buffers_keep_text_prefix_and_tool_tail_while_deltas_continue() {
        let hub = StreamHub::new();
        let mut rx = hub.subscribe();
        let prefix = "x".repeat(MAX_LIVE_TEXT_BYTES - 1);
        let tail = "y".repeat(MAX_LIVE_TOOL_OUTPUT_BYTES - 1);
        for delta in [format!("{prefix}🌊"), "z".into()] {
            hub.push_delta(update(StreamDelta::AssistantMessage {
                item_id: "msg".into(),
                delta,
                phase: None,
            }));
        }
        for delta in ["🌊".into(), tail.clone()] {
            hub.push_delta(update(StreamDelta::ToolOutput {
                tool_call_id: "tool".into(),
                delta,
            }));
        }
        let (cut, snapshots) = hub.snapshot_for_workspace(None);
        assert_eq!(cut, 4);
        assert!(matches!(snapshots[0].items.as_slice(), [
            StreamSnapshotItem::AssistantMessage {text, ..},
            StreamSnapshotItem::ToolOutput {output, ..},
        ] if text == &prefix && output == &tail));
        assert_eq!(rx.try_recv().unwrap().stream_seq, 1);
        let next = rx.try_recv().unwrap();
        assert!(
            matches!(&*next.message, StreamMessage::Delta(n) if matches!(&n.delta, StreamDelta::AssistantMessage {delta, ..} if delta == "z"))
        );
    }

    #[test]
    fn completed_items_and_removed_workspaces_leave_no_reconnect_state() {
        let hub = StreamHub::new();
        let chunk = update(StreamDelta::AssistantMessage {
            item_id: "a".into(),
            delta: "live".into(),
            phase: None,
        });
        hub.push_delta(chunk.clone());
        hub.clear_assistant_item(&chunk.thread_id, &chunk.turn_id, "a");
        assert!(hub.snapshot_for_workspace(None).1.is_empty());
        hub.push_delta(chunk.clone());
        let mut rx = hub.subscribe();
        hub.clear_turn(&chunk.thread_id, &chunk.turn_id);
        assert!(
            matches!(&*rx.try_recv().unwrap().message, StreamMessage::Snapshot(n) if n.items.is_empty())
        );
        hub.push_delta(chunk.clone());
        hub.clear_workspaces(&[chunk.workspace_id]);
        assert!(hub.snapshot_for_workspace(None).1.is_empty());

        let thought = update(StreamDelta::Reasoning {
            item_id: "r1".into(),
            summary_index: 0,
            delta: "plan".into(),
        });
        assert_eq!(
            hub.reasoning_duration_ms(&thought.thread_id, &thought.turn_id, "r1"),
            None
        );
        hub.push_delta(thought.clone());
        backdate_reasoning(
            &hub,
            &thought.thread_id,
            &thought.turn_id,
            "r1",
            Duration::from_millis(1_500),
        );
        hub.push_delta(update(StreamDelta::Reasoning {
            item_id: "r1".into(),
            summary_index: 0,
            delta: " more".into(),
        }));
        assert!(
            hub.reasoning_duration_ms(&thought.thread_id, &thought.turn_id, "r1")
                .is_some_and(|ms| ms >= 1_500)
        );
        hub.clear_reasoning_item(&thought.thread_id, &thought.turn_id, "r1");
        assert_eq!(
            hub.reasoning_duration_ms(&thought.thread_id, &thought.turn_id, "r1"),
            None
        );
    }
}
