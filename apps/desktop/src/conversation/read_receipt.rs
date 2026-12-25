//! Requires a visible, current completion before acknowledging a conversation.

use crate::timeline::{HistoryCoverage, ThreadTimeline};
use harn_protocol::{EventSeq, ThreadId, ThreadStatus};

/// Captures visibility and selection again at the dispatch boundary.
pub(crate) struct Visibility<'a> {
    /// Identifies the live data source.
    pub(crate) live: bool,
    /// Requires the foreground window.
    pub(crate) active: bool,
    /// Excludes hidden and minimized windows.
    pub(crate) visible: bool,
    /// Excludes alternate stage pages.
    pub(crate) conversation: bool,
    /// Reports a covering dialog or palette.
    pub(crate) blocked: bool,
    /// Identifies the visible conversation.
    pub(crate) selected: Option<&'a ThreadId>,
    /// Requires an open daemon session.
    pub(crate) connected: bool,
    /// Requires its committed projection.
    pub(crate) synced: bool,
    /// Blocks a partial recovery even when a completion is already visible.
    pub(crate) recovering: bool,
    /// Supplies the committed catalog status.
    pub(crate) status: &'a ThreadStatus,
    /// Supplies the verified history and newest event.
    pub(crate) timeline: &'a ThreadTimeline,
    /// Reports intersection of the outcome tail with the viewport.
    pub(crate) intersects: bool,
}
impl Visibility<'_> {
    /// Validates the exact completion at the end of verified history.
    pub(crate) fn eligible(&self, id: &ThreadId, seq: EventSeq) -> bool {
        self.live
            && self.active
            && self.visible
            && self.conversation
            && !self.blocked
            && self.selected == Some(id)
            && self.connected
            && self.synced
            && !self.recovering
            && matches!(self.status, ThreadStatus::Ready)
            && matches!(self.timeline.coverage(), HistoryCoverage::Loaded { .. })
            && self.timeline.latest_completed_seq() == Some(seq)
            && self.intersects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::{ReceiptBook, ThreadTimelineStore};
    use harn_protocol::MarkReadOutcome;
    use harn_protocol::{ThreadEventCursor, ThreadEventsResult};
    use serde_json::json;

    #[test]
    fn every_visibility_condition_is_required_for_the_latest_outcome() {
        let id = ThreadId::try_new("a").unwrap();
        let seq = EventSeq::new(1);
        let mut store = ThreadTimelineStore::default();
        let completion = json!({"seq":1,"thread_id":"a","turn_id":"first","created_at_ms":1,"kind":"turn_completed","payload":{"turn_id":"first"}});
        store
            .page(
                &id,
                ThreadEventCursor::Latest,
                seq,
                ThreadEventsResult {
                    events: vec![serde_json::from_value(completion).unwrap()],
                    has_more: false,
                },
            )
            .unwrap();
        fn eligible<'a>(id: &'a ThreadId, timeline: &'a ThreadTimeline) -> Visibility<'a> {
            Visibility {
                live: true,
                active: true,
                visible: true,
                conversation: true,
                blocked: false,
                selected: Some(id),
                connected: true,
                synced: true,
                recovering: false,
                status: &ThreadStatus::Ready,
                timeline,
                intersects: true,
            }
        }
        let base = eligible(&id, store.get(&id).unwrap());
        assert!(base.eligible(&id, seq));
        assert!(!base.eligible(&id, EventSeq::new(2)));
        let unloaded = ThreadTimeline::default();
        let other = ThreadId::try_new("b").unwrap();
        for gate in [
            Visibility {
                recovering: true,
                ..base
            },
            Visibility {
                live: false,
                ..base
            },
            Visibility {
                active: false,
                ..base
            },
            Visibility {
                visible: false,
                ..base
            },
            Visibility {
                conversation: false,
                ..base
            },
            Visibility {
                blocked: true,
                ..base
            },
            Visibility {
                selected: Some(&other),
                ..base
            },
            Visibility {
                connected: false,
                ..base
            },
            Visibility {
                synced: false,
                ..base
            },
            Visibility {
                timeline: &unloaded,
                ..base
            },
            Visibility {
                status: &ThreadStatus::Idle,
                ..base
            },
            Visibility {
                intersects: false,
                ..base
            },
        ] {
            assert!(!gate.eligible(&id, seq));
        }
        store.appended(serde_json::from_value(json!({
            "seq":2,"thread_id":"a","workspace_id":"main","turn_id":"first","created_at_ms":2,
            "kind":"usage_reported","payload":{"usage":{"scope":"incremental"},"delta_input_tokens":2,"delta_output_tokens":3}
        })).unwrap()).unwrap();
        assert!(eligible(&id, store.get(&id).unwrap()).eligible(&id, seq));
        store.appended(serde_json::from_value(json!({"seq":3,"thread_id":"a","workspace_id":"main","turn_id":"next","created_at_ms":2,"kind":"user_message","payload":{"text":"next"}})).unwrap()).unwrap();
        assert!(!eligible(&id, store.get(&id).unwrap()).eligible(&id, seq));
    }

    #[test]
    fn only_transport_failure_can_be_retried_on_activation() {
        let id = ThreadId::try_new("a").unwrap();
        let seq = EventSeq::new(2);
        for result in [
            Some(MarkReadOutcome::Superseded),
            Some(MarkReadOutcome::MarkedRead),
            Some(MarkReadOutcome::AlreadyIdle),
            None,
        ] {
            let mut book = ReceiptBook::default();
            assert!(book.begin(&id, seq));
            assert!(!book.begin(&id, seq));
            book.finish(id.clone(), seq, result);
            assert!(!book.begin(&id, seq));
            book.retry_failed();
            assert_eq!(book.begin(&id, seq), result.is_none());
            assert!(book.begin(&id, EventSeq::new(3)));
        }
    }
}
