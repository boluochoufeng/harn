//! Captures revision-bound queue edits and derives scheduler-aware display state.

use crate::composer::PreparedPrompt;
use harn_protocol::{
    QueueAction, QueuedMessage, ThreadId, ThreadQueue, WorkerBatchSummary, WorkerDeliveryState,
    WorkerRunStatus, WorkerWakeMode,
};

/// Captures the index and message before a concurrent reorder can invalidate them.
pub(crate) struct QueueEditDraft {
    /// Identifies the only permitted target.
    pub(crate) thread_id: ThreadId,
    /// Pins all operations to the initially observed revision.
    pub(crate) base_revision: u64,
    /// Refers to the original position only.
    pub(crate) index: usize,
    original: QueuedMessage,
    /// Keeps the user's latest text available even on conflict.
    pub(crate) edited_body: String,
    conflict: bool,
}

/// Tracks independent expansion and edit state for each conversation.
#[derive(Default)]
pub(crate) struct Band {
    /// Shows all messages when expanded.
    pub(crate) expanded: bool,
    /// Retains conflicted edits until explicitly closed.
    pub(crate) edit: Option<QueueEditDraft>,
}

/// Reads the editable body without serialized attachment headers.
pub(crate) fn body(message: &QueuedMessage) -> &str {
    message
        .context
        .as_ref()
        .map_or(&message.text, |c| &c.body_text)
}

impl QueueEditDraft {
    /// Captures the queue together with the original attachment metadata.
    pub(crate) fn begin(thread_id: ThreadId, q: &ThreadQueue, index: usize) -> Option<Self> {
        let original = q.items.get(index)?.clone();
        Some(Self {
            thread_id,
            base_revision: q.revision,
            index,
            edited_body: body(&original).into(),
            original,
            conflict: false,
        })
    }
    /// Permanently latches a mismatch, including a rejected save before refresh.
    pub(crate) fn observe(&mut self, revision: Option<u64>) {
        self.conflict |= revision != Some(self.base_revision);
    }
    /// Keeps Save disabled even if an older projection reappears.
    pub(crate) fn conflicted(&self) -> bool {
        self.conflict
    }
    /// Rejects empty edits unless a structured attachment still supplies content.
    pub(crate) fn saveable(&self) -> bool {
        !self.conflict
            && (!self.edited_body.trim().is_empty()
                || self
                    .original
                    .context
                    .as_ref()
                    .is_some_and(|c| !c.attachments.is_empty()))
    }

    /// Rebuilds the canonical prompt while the daemon preserves the original effort in place.
    pub(crate) fn action(&self) -> Option<QueueAction> {
        if !self.saveable() {
            return None;
        }
        let attachments = self
            .original
            .context
            .as_ref()
            .map_or(&[][..], |ctx| &ctx.attachments);
        let prompt = PreparedPrompt::prepare(&self.edited_body, attachments)?;
        Some(QueueAction::Edit {
            index: self.index,
            text: prompt.text,
            context: prompt.context,
        })
    }
}

/// Gives paused queues priority over automatic worker delivery in the heading.
pub(crate) fn title(queue: &ThreadQueue, batches: &[WorkerBatchSummary]) -> String {
    let waiting = batches.iter().any(|b| {
        b.wake_mode == WorkerWakeMode::Auto
            && b.runs.iter().any(|r| {
                matches!(
                    r.status,
                    WorkerRunStatus::Running
                        | WorkerRunStatus::Settled {
                            delivery: WorkerDeliveryState::Pending
                                | WorkerDeliveryState::UncertainDelivery { .. },
                            ..
                        }
                )
            })
    });
    let label = if queue.paused {
        "Queue paused"
    } else if waiting {
        "After workers"
    } else {
        "Next after this turn"
    };
    format!("{label} · {}", queue.items.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn revisions_invalidate_even_an_identical_message_and_never_rebase() {
        let mut q:ThreadQueue=serde_json::from_value(json!({"revision":1,"paused":false,"items":[{"text":"old","reasoning_effort":"high","context":{"body_text":"plain","attachments":[{"kind":"paste","id":"a","label":"Paste","payload":"body"}]}}]})).unwrap();
        let mut edit = QueueEditDraft::begin("thread".parse().unwrap(), &q, 0).unwrap();
        assert_eq!(edit.edited_body, "plain");
        edit.edited_body = "updated".into();
        let Some(QueueAction::Edit {
            index,
            text,
            context,
        }) = edit.action()
        else {
            panic!("valid edit")
        };
        assert!(text.contains("body") && text.ends_with("updated"));
        assert_eq!(
            context.as_ref().unwrap().attachments,
            q.items[index].context.as_ref().unwrap().attachments
        );
        q.items[index].context = context;
        q.items[index].text = text;
        assert_eq!(q.items[index].reasoning_effort.as_deref(), Some("high"));
        edit.observe(Some(2));
        edit.observe(Some(1));
        assert!(edit.action().is_none() && edit.conflicted());
        assert_eq!(edit.edited_body, "updated");
    }

    #[test]
    fn paused_and_auto_worker_delivery_have_distinct_priority() {
        let mut q: ThreadQueue =
            serde_json::from_value(json!({"revision":3,"paused":false,"items":[{"text":"next"}]}))
                .unwrap();
        let batch = |mode: &str, status: serde_json::Value| {
            serde_json::from_value(json!({
            "batch_id":"b","workspace_id":"w","parent_thread_id":"p","created_at_ms":1,"origin":{"kind":"explicit"},"wake_mode":mode,
            "runs":[{"run_id":"run","worker_thread_id":"worker","child_turn_id":"t","workspace":{"mode":"inherit"},"write_access":"read_only",
            "provider":{"driver_kind":"codex","label":"Provider"},"brief":"task","status":status,"created_at_ms":1}]
        })).unwrap()
        };
        let running = json!({"state":"running"});
        assert_eq!(
            title(&q, &[batch("manual", running.clone())]),
            "Next after this turn · 1"
        );
        let auto = batch("auto", running);
        assert_eq!(title(&q, std::slice::from_ref(&auto)), "After workers · 1");
        q.paused = true;
        assert_eq!(title(&q, &[auto]), "Queue paused · 1");
    }
}
