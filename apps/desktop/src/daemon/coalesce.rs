//! Bounds transient stream runs between UI ticks and causal barriers.

use crate::timeline::{MAX_SECTIONS, StreamChunk, StreamItemKey, TEXT_BYTES, TOOL_BYTES};
use harn_protocol::{StreamDelta, ThreadId, ThreadStreamDeltaNotification, TurnId};
use std::collections::HashMap;

/// Makes a busy buffer eligible for delivery before the next clock tick.
const SOFT_BYTES: usize = 256 * 1024;
/// Bounds retained payloads and run metadata while a UI tick is outstanding.
const HARD_BYTES: usize = 4 * 1024 * 1024;

type Key = (ThreadId, TurnId, StreamItemKey);

/// Accumulates bounded item runs in first-appearance order.
#[derive(Default)]
pub(super) struct Buffer {
    items: Vec<Item>,
    positions: HashMap<Key, usize>,
    bytes: usize,
}

struct Item {
    runs: Vec<StreamChunk>,
    remaining: usize,
    bytes: usize,
}

impl Buffer {
    /// Allows delivery without waiting for the next periodic tick.
    pub(super) fn urgent(&self) -> bool {
        self.bytes >= SOFT_BYTES
    }

    /// Reports whether any fragments await delivery.
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Adds one wire fragment or reports loss of projection on hard overflow.
    pub(super) fn push(
        &mut self,
        mut n: ThreadStreamDeltaNotification,
    ) -> Result<(), &'static str> {
        use StreamDelta::*;
        let (key, id_len) = match &n.delta {
            AssistantMessage { item_id, .. } => {
                (StreamItemKey::Assistant(item_id.clone()), item_id.len())
            }
            Reasoning {
                item_id,
                summary_index,
                ..
            } if (*summary_index as usize) < MAX_SECTIONS => {
                (StreamItemKey::Reasoning(item_id.clone()), item_id.len())
            }
            ToolOutput { tool_call_id, .. } => (
                StreamItemKey::ToolOutput(tool_call_id.clone()),
                tool_call_id.len(),
            ),
            _ => return Ok(()),
        };
        let ids = n.thread_id.as_str().len() + n.turn_id.as_str().len() + id_len;
        let before = self.bytes;
        let index = *self
            .positions
            .entry((n.thread_id.clone(), n.turn_id.clone(), key))
            .or_insert_with(|| {
                self.bytes += size_of::<Item>() + size_of::<Key>() + ids;
                self.items.push(Item {
                    runs: Vec::new(),
                    remaining: TEXT_BYTES,
                    bytes: 0,
                });
                self.items.len() - 1
            });
        let item = &mut self.items[index];
        let mut clipped = false;
        if item.remaining == 0
            && let Reasoning { delta, .. } = &n.delta
            && let Some(last) = item.runs.last_mut()
        {
            last.notification.created_at_ms = n.created_at_ms;
            last.clipped |= !delta.is_empty();
            return Ok(());
        }
        let text = match &mut n.delta {
            AssistantMessage { delta, .. } | Reasoning { delta, .. } => {
                let len = delta.len();
                clipped = len > item.remaining;
                delta.truncate(delta.floor_char_boundary(item.remaining));
                item.remaining = item.remaining.saturating_sub(len);
                delta
            }
            ToolOutput { delta, .. } => delta,
            _ => return Ok(()),
        };
        let len = text.len();
        self.bytes += len;
        let mut joined = false;
        if let Some(last) = item.runs.last_mut() {
            joined = match (&mut last.notification.delta, &n.delta) {
                (
                    AssistantMessage { delta, phase, .. },
                    AssistantMessage {
                        delta: next,
                        phase: p,
                        ..
                    },
                ) => {
                    delta.push_str(next);
                    *phase = p.or(*phase);
                    true
                }
                (
                    Reasoning {
                        delta,
                        summary_index,
                        ..
                    },
                    Reasoning {
                        delta: next,
                        summary_index: i,
                        ..
                    },
                ) if i == summary_index => {
                    delta.push_str(next);
                    true
                }
                (ToolOutput { delta, .. }, ToolOutput { delta: next, .. }) => {
                    let trim = delta
                        .ceil_char_boundary((delta.len() + next.len()).saturating_sub(TOOL_BYTES));
                    let start = next.ceil_char_boundary(next.len().saturating_sub(TOOL_BYTES));
                    self.bytes -= trim + start;
                    clipped = trim + start > 0;
                    delta.drain(..trim);
                    delta.push_str(&next[start..]);
                    true
                }
                _ => false,
            };
            if joined {
                last.notification.created_at_ms = n.created_at_ms;
                last.clipped |= clipped;
            }
        }
        if !joined {
            if let ToolOutput { delta, .. } = &mut n.delta
                && delta.len() > TOOL_BYTES
            {
                let trim = delta.ceil_char_boundary(delta.len() - TOOL_BYTES);
                delta.drain(..trim);
                self.bytes -= trim;
                clipped = true;
            }
            if clipped {
                match &mut n.delta {
                    AssistantMessage { delta, .. }
                    | Reasoning { delta, .. }
                    | ToolOutput { delta, .. } => delta.shrink_to_fit(),
                    _ => {}
                }
            }
            self.bytes += size_of::<StreamChunk>() + ids + n.workspace_id.as_str().len();
            item.runs.push(StreamChunk {
                started_at_ms: n.created_at_ms,
                notification: n,
                clipped,
            });
        }
        item.bytes = item.bytes + self.bytes - before;
        if self.bytes > HARD_BYTES {
            *self = Self::default();
            return Err("Live stream buffer exceeded its memory limit");
        }
        Ok(())
    }

    /// Reclaims runs superseded by a staged stream replacement.
    pub(super) fn discard_turn(&mut self, thread: &ThreadId, turn: &TurnId) {
        if self.is_empty() {
            return;
        }
        let mut indices = Vec::with_capacity(self.items.len());
        let mut next = 0;
        self.items.retain(|item| {
            indices.push(next);
            let n = &item.runs[0].notification;
            if thread == &n.thread_id && turn == &n.turn_id {
                self.bytes -= item.bytes;
                false
            } else {
                next += 1;
                true
            }
        });
        self.positions.retain(|(t, r, _), index| {
            if thread == t && turn == r {
                return false;
            }
            *index = indices[*index];
            true
        });
    }

    /// Drains the ordered runs and resets all accounting.
    pub(super) fn take(&mut self) -> Vec<StreamChunk> {
        std::mem::take(self)
            .items
            .into_iter()
            .flat_map(|item| item.runs)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use StreamDelta::*;
    use harn_protocol::AssistantMessagePhase::{Commentary, FinalAnswer};

    fn fragment(at: i64, delta: StreamDelta) -> ThreadStreamDeltaNotification {
        ThreadStreamDeltaNotification {
            thread_id: "a".parse().unwrap(),
            workspace_id: "w".parse().unwrap(),
            turn_id: "t".parse().unwrap(),
            created_at_ms: at,
            delta,
        }
    }

    fn reasoning(summary_index: u32, delta: &str) -> StreamDelta {
        Reasoning {
            item_id: "r".into(),
            summary_index,
            delta: delta.into(),
        }
    }

    #[test]
    fn preserves_item_order_timestamps_phase_and_reasoning_runs() {
        let mut b = Buffer::default();
        let message = |s: &str, phase| AssistantMessage {
            item_id: "m".into(),
            delta: s.into(),
            phase,
        };
        for (time, delta) in [
            (1, message("one", Some(Commentary))),
            (2, reasoning(0, "a")),
            (3, message("two", Some(FinalAnswer))),
            (4, reasoning(0, "b")),
            (5, reasoning(1, "c")),
            (6, message("three", None)),
            (7, reasoning(0, "d")),
        ] {
            b.push(fragment(time, delta)).unwrap();
        }
        let chunks = b.take();
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].started_at_ms, 1);
        assert_eq!(
            chunks[0].notification,
            fragment(6, message("onetwothree", Some(FinalAnswer)))
        );
        assert_eq!(chunks[1].notification.delta, reasoning(0, "ab"));
        assert_eq!(chunks[2].notification.delta, reasoning(1, "c"));
        assert_eq!(chunks[3].notification.delta, reasoning(0, "d"));
        assert!(b.is_empty() && !b.urgent());
    }

    #[test]
    fn snapshot_reclaims_only_the_replaced_turn_budget() {
        let mut b = Buffer::default();
        let first = fragment(1, reasoning(0, &"a".repeat(SOFT_BYTES)));
        let mut other = fragment(2, reasoning(0, "x"));
        other.thread_id = "b".parse().unwrap();
        b.push(first.clone()).unwrap();
        b.push(other.clone()).unwrap();
        assert!(b.urgent());
        b.discard_turn(&first.thread_id, &first.turn_id);
        assert!(!b.urgent());
        b.push(other).unwrap();
        let chunks = b.take();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].notification.delta, reasoning(0, "xx"));
    }

    #[test]
    fn caps_shared_prefix_and_utf8_tail_and_bounds_pending_memory() {
        let mut b = Buffer::default();
        b.push(fragment(1, reasoning(0, &"x".repeat(TEXT_BYTES - 2))))
            .unwrap();
        assert!(b.urgent());
        b.push(fragment(2, reasoning(1, "abc"))).unwrap();
        b.push(fragment(3, reasoning(0, "z"))).unwrap();
        let chunks = b.take();
        assert_eq!(chunks[1].notification.delta, reasoning(1, "ab"));
        assert!(chunks[1].clipped);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1].notification.created_at_ms, 3);
        let tool = |s: String| ToolOutput {
            tool_call_id: "tool".into(),
            delta: s,
        };
        b.push(fragment(1, tool("界".into()))).unwrap();
        b.push(fragment(2, tool("x".repeat(TOOL_BYTES - 1))))
            .unwrap();
        let chunks = b.take();
        assert_eq!(
            chunks[0].notification,
            fragment(2, tool("x".repeat(TOOL_BYTES - 1)))
        );
        assert!(chunks[0].clipped);
        let msg = |id: &str| AssistantMessage {
            item_id: id.into(),
            delta: "a".repeat(TEXT_BYTES + 1),
            phase: None,
        };
        b.push(fragment(1, msg("a"))).unwrap();
        assert!(b.items[0].runs[0].clipped);
        assert!(b.push(fragment(2, msg("b"))).is_err());
    }
}
