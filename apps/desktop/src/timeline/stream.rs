//! Merges unfinished provider items and retires them against durable milestones.

use harn_protocol::{
    AssistantMessagePhase, EventPayload, StreamDelta, StreamSnapshotItem, ThreadEvent,
    ThreadStreamSnapshotNotification, TurnId,
};
use std::collections::{BTreeMap, HashMap, HashSet};

use super::output::ToolOutput;

/// Matches the daemon's shared prefix budget for one assistant or reasoning item.
pub(crate) const TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Matches the daemon's index ceiling even when sections arrive sparsely.
pub(crate) const MAX_SECTIONS: usize = TEXT_BYTES / size_of::<String>();

/// Scopes provider identifiers by stream kind.
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub(crate) enum StreamItemKey {
    Assistant(String),
    Reasoning(String),
    ToolOutput(String),
}

/// Stores bounded text or sparse reasoning sections.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LiveContent {
    Assistant {
        text: String,
        phase: Option<AssistantMessagePhase>,
    },
    Reasoning(BTreeMap<u32, String>),
    Tool(ToolOutput),
}

/// Tracks one unfinished item across ordered notifications.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LiveItem {
    /// Links this buffer to its eventual persistent block.
    pub(crate) key: StreamItemKey,
    /// Holds only the locally retained display content.
    pub(crate) content: LiveContent,
    /// Records the first known fragment time.
    pub(crate) started_at_ms: i64,
    /// Tracks the last observed update for this item.
    pub(crate) updated_at_ms: i64,
    /// Changes on replacement as well as append.
    pub(crate) revision: u64,
    /// Reports observed local clipping, independent of server-side limits.
    pub(crate) truncated: bool,
    remaining: usize,
}

/// Indexes the unfinished items of a single active turn.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LiveThreadStream {
    /// Scopes provider item identifiers to the current turn.
    pub(crate) turn_id: TurnId,
    items: Vec<LiveItem>,
    positions: HashMap<StreamItemKey, usize>,
}

/// Retires persisted items and entire terminal turns.
#[derive(Default)]
pub(super) struct Completions {
    terminal: HashSet<TurnId>,
    items: HashMap<TurnId, HashSet<StreamItemKey>>,
}

impl Completions {
    pub(super) fn terminal(&self, id: &TurnId) -> bool {
        self.terminal.contains(id)
    }

    fn contains(&self, id: &TurnId, key: &StreamItemKey) -> bool {
        self.terminal(id) || self.items.get(id).is_some_and(|set| set.contains(key))
    }

    pub(super) fn record(&mut self, event: &ThreadEvent, stream: &mut Option<LiveThreadStream>) {
        use EventPayload::*;
        let Some(id) = event.turn_id.as_ref() else {
            return;
        };
        if self.terminal(id) {
            return;
        }
        let current = stream.as_ref().is_some_and(|s| &s.turn_id == id);
        let key = match &event.payload {
            AssistantMessage(a) => StreamItemKey::Assistant(a.item_id.clone()),
            Reasoning(r) => StreamItemKey::Reasoning(r.item_id.clone()),
            ToolResult(t) => StreamItemKey::ToolOutput(t.tool_call_id.clone()),
            TurnCompleted(_)
            | TurnCancelled(_)
            | Error(harn_protocol::ErrorEvent {
                transient: false, ..
            }) => {
                self.terminal.insert(id.clone());
                self.items.remove(id);
                if current {
                    *stream = None
                }
                return;
            }
            _ => return,
        };
        if current
            && let Some(live) = stream
            && let Some(index) = live.positions.remove(&key)
        {
            live.items.remove(index);
            for pos in live.positions.values_mut() {
                if *pos > index {
                    *pos -= 1
                }
            }
            if live.items.is_empty() {
                *stream = None
            }
        }
        self.items.entry(id.clone()).or_default().insert(key);
    }
}

impl LiveThreadStream {
    pub(super) fn new(turn_id: TurnId) -> Self {
        Self {
            turn_id,
            items: Vec::new(),
            positions: HashMap::new(),
        }
    }
    /// Visits unfinished items in first-appearance order.
    pub(crate) fn items(&self) -> &[LiveItem] {
        &self.items
    }
    /// Finds a matching overlay without scanning other live items.
    pub(crate) fn item(&self, key: &StreamItemKey) -> Option<&LiveItem> {
        self.positions.get(key).map(|&pos| &self.items[pos])
    }

    /// Reports whether the fragment was accepted into the live buffer.
    pub(super) fn push(
        &mut self,
        delta: StreamDelta,
        times: std::ops::RangeInclusive<i64>,
        clipped: bool,
        done: &Completions,
        revision: u64,
    ) -> bool {
        let (key, text, phase, index) = match delta {
            StreamDelta::AssistantMessage {
                item_id,
                delta,
                phase,
            } => (StreamItemKey::Assistant(item_id), delta, phase, 0),
            StreamDelta::Reasoning {
                item_id,
                summary_index,
                delta,
            } if (summary_index as usize) < MAX_SECTIONS => (
                StreamItemKey::Reasoning(item_id),
                delta,
                None,
                summary_index,
            ),
            StreamDelta::ToolOutput {
                tool_call_id,
                delta,
            } => (StreamItemKey::ToolOutput(tool_call_id), delta, None, 0),
            _ => return false,
        };
        if done.contains(&self.turn_id, &key) {
            return false;
        }
        let pos = *self.positions.entry(key.clone()).or_insert_with(|| {
            let content = match key {
                StreamItemKey::Assistant(_) => LiveContent::Assistant {
                    text: String::new(),
                    phase: None,
                },
                StreamItemKey::Reasoning(_) => LiveContent::Reasoning(BTreeMap::new()),
                StreamItemKey::ToolOutput(_) => LiveContent::Tool(ToolOutput::default()),
            };
            self.items.push(LiveItem {
                key,
                content,
                started_at_ms: *times.start(),
                updated_at_ms: *times.end(),
                revision,
                truncated: false,
                remaining: TEXT_BYTES,
            });
            self.items.len() - 1
        });
        let item = &mut self.items[pos];
        item.updated_at_ms = *times.end();
        item.truncated |= clipped;
        item.revision = revision;
        let target = match &mut item.content {
            LiveContent::Tool(output) => {
                if clipped {
                    // Missing bytes break both the output prefix and any pending escape sequence.
                    *output = ToolOutput::default();
                }
                output.append(&text);
                item.truncated |= output.truncated();
                return true;
            }
            LiveContent::Assistant {
                text,
                phase: current,
            } => {
                *current = phase.or(*current);
                text
            }
            LiveContent::Reasoning(parts) => parts.entry(index).or_default(),
        };
        // Charge the entire fragment in arrival order, including a split UTF-8 scalar.
        item.truncated |= text.len() > item.remaining;
        target.push_str(&text[..text.floor_char_boundary(item.remaining)]);
        item.remaining = if clipped {
            0
        } else {
            item.remaining.saturating_sub(text.len())
        };
        true
    }

    pub(super) fn snapshot(
        snapshot: ThreadStreamSnapshotNotification,
        done: &Completions,
        revision: u64,
    ) -> Option<Self> {
        let mut stream = Self::new(snapshot.turn_id);
        for entry in snapshot.items {
            match entry {
                StreamSnapshotItem::AssistantMessage {
                    item_id,
                    text,
                    phase,
                    started_at_ms,
                } => {
                    stream.push(
                        StreamDelta::AssistantMessage {
                            item_id,
                            delta: text,
                            phase,
                        },
                        started_at_ms..=started_at_ms,
                        false,
                        done,
                        revision,
                    );
                }
                StreamSnapshotItem::Reasoning {
                    item_id,
                    summary_parts,
                    started_at_ms,
                } => {
                    for (index, delta) in summary_parts.into_iter().take(MAX_SECTIONS).enumerate() {
                        if !delta.is_empty() {
                            stream.push(
                                StreamDelta::Reasoning {
                                    item_id: item_id.clone(),
                                    summary_index: u32::try_from(index)
                                        .expect("MAX_SECTIONS fits in u32"),
                                    delta,
                                },
                                started_at_ms..=started_at_ms,
                                false,
                                done,
                                revision,
                            );
                        }
                    }
                }
                StreamSnapshotItem::ToolOutput {
                    tool_call_id,
                    output,
                    updated_at_ms,
                } => {
                    stream.push(
                        StreamDelta::ToolOutput {
                            tool_call_id,
                            delta: output,
                        },
                        updated_at_ms..=updated_at_ms,
                        false,
                        done,
                        revision,
                    );
                }
                _ => {}
            }
        }
        for item in &mut stream.items {
            if !matches!(item.content, LiveContent::Tool(_)) {
                item.updated_at_ms = snapshot.updated_at_ms
            }
        }
        (!stream.items.is_empty()).then_some(stream)
    }
}
