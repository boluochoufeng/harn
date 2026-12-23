//! Deduplicates conditional receipts within the lifetime of verified history.

use harn_protocol::{EventSeq, MarkReadOutcome, ThreadId};
use std::collections::HashMap;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Receipt {
    #[default]
    Eligible,
    InFlight,
    Confirmed,
    Failed,
    Retired,
}

/// Deduplicates visible completions across scrolling, focus changes and resyncs.
#[derive(Default)]
pub(crate) struct ReceiptBook(HashMap<(ThreadId, EventSeq), Receipt>);
impl ReceiptBook {
    /// Reserves a receipt before the asynchronous request is issued.
    pub(crate) fn begin(&mut self, id: &ThreadId, seq: EventSeq) -> bool {
        let entry = self.0.entry((id.clone(), seq)).or_default();
        if *entry != Receipt::Eligible {
            return false;
        }
        *entry = Receipt::InFlight;
        true
    }
    /// Retires superseded completions even if the catalog is still catching up.
    pub(crate) fn finish(&mut self, id: ThreadId, seq: EventSeq, outcome: Option<MarkReadOutcome>) {
        // A removed thread or an invalidated session may have retired this request.
        let Some(state @ Receipt::InFlight) = self.0.get_mut(&(id, seq)) else {
            return;
        };
        *state = match outcome {
            Some(MarkReadOutcome::MarkedRead | MarkReadOutcome::AlreadyIdle) => Receipt::Confirmed,
            Some(MarkReadOutcome::Superseded) => Receipt::Retired,
            _ => Receipt::Failed,
        };
    }
    /// Drops keys that no longer belong to this history.
    pub(super) fn retain(&mut self, keep: impl Fn(&ThreadId) -> bool) {
        self.0.retain(|(id, _), _| keep(id));
    }
    /// Allows failed delivery again on a later activation.
    pub(crate) fn retry_failed(&mut self) {
        self.0.retain(|_, state| *state != Receipt::Failed);
    }
}
