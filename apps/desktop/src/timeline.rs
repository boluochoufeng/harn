//! Owns per-thread history coverage, persistent turn projections and the sole live stream.

mod output;
mod projection;
mod receipt;
mod stream;

use harn_protocol::{
    EventAppendedNotification, EventSeq, ThreadEvent, ThreadEventCursor, ThreadEventsResult,
    ThreadId, ThreadStatus, ThreadStreamDeltaNotification, ThreadStreamSnapshotNotification,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub(crate) use output::TOOL_BYTES;
use projection::Projection;
pub(crate) use projection::{ActiveBlock, Activity, BlockKey, Outcome, TurnKey};
pub(crate) use projection::{ActiveTurnLiveState, ProjectedTurn, TurnStart};
pub(crate) use receipt::ReceiptBook;
use stream::Completions;
pub(crate) use stream::{
    LiveContent, LiveItem, LiveThreadStream, MAX_SECTIONS, StreamItemKey, TEXT_BYTES,
};

/// Carries one ordered run of fragments with its original time range.
#[derive(Debug)]
pub(crate) struct StreamChunk {
    /// Contains the merged text and most recent timestamp.
    pub(crate) notification: ThreadStreamDeltaNotification,
    /// Records the first fragment before coalescing.
    pub(crate) started_at_ms: i64,
    /// Records clipping by the transport buffer.
    pub(crate) clipped: bool,
}

impl From<ThreadStreamDeltaNotification> for StreamChunk {
    fn from(notification: ThreadStreamDeltaNotification) -> Self {
        Self {
            started_at_ms: notification.created_at_ms,
            notification,
            clipped: false,
        }
    }
}

/// Bounds automatic tail expansion while leaving manual pagination available.
const AUTO_PAGES: usize = 5;

/// Tracks authoritative page coverage independently of live observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum HistoryCoverage {
    #[default]
    Unloaded,
    Loaded {
        /// Identifies the first event in the verified range, absent for empty history.
        oldest: Option<EventSeq>,
        /// Records the global watermark covered by successful history requests.
        confirmed_through: EventSeq,
        /// Allows backward pagination from the verified range.
        has_earlier: bool,
    },
}

/// Identifies inconsistent history without partially applying a page.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HistoryError {
    WrongThread,
    Conflict(EventSeq),
    InvalidPage,
}

/// Owns the history and temporary items for one catalog entry.
#[derive(Default)]
pub(crate) struct ThreadTimeline {
    coverage: HistoryCoverage,
    events: BTreeMap<EventSeq, Arc<ThreadEvent>>,
    projection: Projection,
    completions: Completions,
    stream: Option<LiveThreadStream>,
    revision: u64,
    context: Option<(EventSeq, u64)>,
    persisted_revision: u64,
    replacement_revision: u64,
    auto_pages: usize,
}

impl ThreadTimeline {
    /// Distinguishes structural changes from live-only updates for virtualized layout.
    pub(crate) fn revisions(&self) -> (u64, u64) {
        (self.persisted_revision, self.revision)
    }

    /// Distinguishes replacement text from incremental growth across batched updates.
    pub(crate) fn replacement_revision(&self) -> u64 {
        self.replacement_revision
    }

    /// Reports how far history requests have verified this thread.
    pub(crate) fn coverage(&self) -> HistoryCoverage {
        self.coverage
    }

    /// Returns the latest known window occupancy independently of output token totals.
    pub(crate) fn context_percent(&self) -> Option<u64> {
        self.context.map(|(_, pct)| pct)
    }

    /// Visits durable messages, tool calls and usage in reverse chronological order.
    pub(crate) fn recent(&self) -> impl Iterator<Item = &ThreadEvent> {
        self.events.values().rev().map(AsRef::as_ref)
    }

    /// Iterates immutable turns in display order.
    pub(crate) fn turns(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Arc<ProjectedTurn>> + ExactSizeIterator {
        self.projection.turns()
    }

    /// Returns handoffs preceding the first conversation turn.
    pub(crate) fn preamble(&self) -> &[Arc<ThreadEvent>] {
        &self.projection.preamble
    }

    /// Derives activity only for the catalog's current unfinished turn.
    pub(crate) fn active<'a>(
        &'a self,
        status: &'a ThreadStatus,
    ) -> Option<ActiveTurnLiveState<'a>> {
        if self.completions.terminal(status.active_turn_id()?) {
            return None;
        }
        self.projection.active(status, self.stream.as_ref())
    }

    /// Finds the newest completion unless the tail already belongs to another turn.
    pub(crate) fn latest_completed_seq(&self) -> Option<EventSeq> {
        use harn_protocol::EventPayload;
        let mut tail_turn = None;
        for event in self.events.values().rev() {
            if projection::trigger(event) || matches!(event.payload, EventPayload::TurnStarted(_)) {
                return None;
            }
            if let Some(id) = &event.turn_id {
                if tail_turn.is_some_and(|tail| tail != id) {
                    return None;
                }
                tail_turn = Some(id);
            }
            if let EventPayload::TurnCompleted(done) = &event.payload {
                return tail_turn
                    .is_none_or(|id| id == &done.turn_id)
                    .then_some(event.seq);
            }
        }
        None
    }

    /// Selects the next manual page at the verified upper-history boundary.
    pub(crate) fn earlier(&self) -> Option<ThreadEventCursor> {
        match self.coverage {
            HistoryCoverage::Loaded {
                oldest: Some(seq),
                has_earlier: true,
                ..
            } => Some(ThreadEventCursor::Before { seq }),
            _ => None,
        }
    }

    /// Continues initial reading until the newest turn's trigger or the automatic cap.
    pub(crate) fn expand_tail(&self) -> Option<ThreadEventCursor> {
        if self.auto_pages < AUTO_PAGES
            && self.turns().next_back()?.start == TurnStart::PartialStart
        {
            self.earlier()
        } else {
            None
        }
    }

    fn merge(
        &mut self,
        events: Vec<ThreadEvent>,
        coverage: HistoryCoverage,
    ) -> Result<(), HistoryError> {
        let mut fresh = BTreeMap::new();
        for event in events {
            if let Some(existing) = self
                .events
                .get(&event.seq)
                .or_else(|| fresh.get(&event.seq))
            {
                if **existing != event {
                    return Err(HistoryError::Conflict(event.seq));
                }
            } else {
                fresh.insert(event.seq, Arc::new(event));
            }
        }
        let bounds = self
            .events
            .first_key_value()
            .zip(self.events.last_key_value())
            .map(|((&a, _), (&b, _))| (a, b));
        let mut added = Vec::with_capacity(fresh.len());
        for (seq, event) in fresh {
            if let harn_protocol::EventPayload::UsageReported(report) = &event.payload
                && self.context.is_none_or(|(last, _)| seq > last)
                && let (Some(used), Some(window)) = (
                    report.usage.context_used_tokens,
                    report.usage.context_window_tokens,
                )
                && window != 0
            {
                let pct = (u128::from(used) * 100 + u128::from(window) / 2) / u128::from(window);
                self.context = Some((seq, pct.min(100) as u64));
            }
            self.completions.record(&event, &mut self.stream);
            self.events.insert(seq, event.clone());
            added.push(event);
        }
        if !added.is_empty() || self.coverage != coverage {
            self.persisted_revision += 1;
        }
        self.coverage = coverage;
        let earlier = matches!(
            coverage,
            HistoryCoverage::Loaded {
                has_earlier: true,
                ..
            }
        );
        self.projection.merge(&self.events, added, bounds, earlier);
        Ok(())
    }

    fn snapshot(&mut self, snapshot: ThreadStreamSnapshotNotification) {
        self.revision += 1;
        self.replacement_revision = self.revision;
        self.stream = LiveThreadStream::snapshot(snapshot, &self.completions, self.revision);
    }
}

/// Routes history and realtime notifications to their owning thread.
#[derive(Default)]
pub(crate) struct ThreadTimelineStore {
    threads: HashMap<ThreadId, ThreadTimeline>,
    /// Shares the catalog and session lifetime of the cached histories.
    pub(crate) receipts: ReceiptBook,
}

impl ThreadTimelineStore {
    /// Returns cached data without causing a history request.
    pub(crate) fn get(&self, id: &ThreadId) -> Option<&ThreadTimeline> {
        self.threads.get(id)
    }

    /// Starts catch-up at a fixed hello watermark, discarding a regressed database.
    pub(crate) fn recover(&mut self, id: &ThreadId, target: EventSeq) -> Option<ThreadEventCursor> {
        let thread = self.threads.get_mut(id)?;
        let HistoryCoverage::Loaded {
            confirmed_through, ..
        } = thread.coverage
        else {
            return None;
        };
        if target < confirmed_through {
            *thread = ThreadTimeline {
                persisted_revision: thread.persisted_revision + 1,
                ..ThreadTimeline::default()
            };
            self.receipts.retain(|thread| thread != id);
            Some(ThreadEventCursor::Latest)
        } else if target > confirmed_through {
            Some(ThreadEventCursor::After {
                seq: confirmed_through,
            })
        } else {
            None
        }
    }

    /// Commits one page and returns the next forward cursor until the fixed target is covered.
    ///
    /// # Errors
    ///
    /// Rejects a mismatched thread, stale boundary, non-progressing page or conflicting sequence.
    pub(crate) fn page(
        &mut self,
        id: &ThreadId,
        cursor: ThreadEventCursor,
        target: EventSeq,
        page: ThreadEventsResult,
    ) -> Result<Option<ThreadEventCursor>, HistoryError> {
        use ThreadEventCursor::*;
        let ThreadEventsResult { events, has_more } = page;
        if events.iter().any(|event| &event.thread_id != id) {
            return Err(HistoryError::WrongThread);
        }
        let first = events.iter().map(|e| e.seq).min();
        let last = events.iter().map(|e| e.seq).max();
        if has_more && first.is_none() {
            return Err(HistoryError::InvalidPage);
        }
        let thread = self.threads.entry(id.clone()).or_default();
        let mut next = None;
        let coverage = match (cursor, thread.coverage) {
            (Latest, HistoryCoverage::Unloaded) => HistoryCoverage::Loaded {
                oldest: first,
                confirmed_through: last.unwrap_or_default().max(target),
                has_earlier: has_more,
            },
            (
                Before { seq },
                HistoryCoverage::Loaded {
                    oldest: Some(oldest),
                    confirmed_through,
                    has_earlier: true,
                },
            ) if seq == oldest && last.is_none_or(|s| s < seq) => HistoryCoverage::Loaded {
                oldest: first.or(Some(oldest)),
                confirmed_through,
                has_earlier: has_more,
            },
            (After { seq }, previous) if first.is_none_or(|s| s > seq) => {
                let (oldest, has_earlier) = match previous {
                    HistoryCoverage::Unloaded if seq == EventSeq::ZERO => (first, false),
                    HistoryCoverage::Loaded {
                        oldest,
                        confirmed_through,
                        has_earlier,
                    } if confirmed_through == seq => (oldest.or(first), has_earlier),
                    _ => return Err(HistoryError::InvalidPage),
                };
                let end = last.unwrap_or(seq);
                let confirmed_through = if has_more && end < target {
                    next = Some(After { seq: end });
                    end
                } else {
                    target.max(end)
                };
                HistoryCoverage::Loaded {
                    oldest,
                    confirmed_through,
                    has_earlier,
                }
            }
            _ => return Err(HistoryError::InvalidPage),
        };
        thread.merge(events, coverage)?;
        if matches!(cursor, Before { .. }) {
            thread.auto_pages += 1
        }
        Ok(next)
    }

    /// Commits a durable notification without advancing the confirmed history cursor.
    ///
    /// # Errors
    ///
    /// Rejects a different payload for a sequence already in the cache.
    pub(crate) fn appended(
        &mut self,
        event: EventAppendedNotification,
    ) -> Result<(), HistoryError> {
        let thread = self.threads.entry(event.thread_id.clone()).or_default();
        thread.merge(
            vec![ThreadEvent {
                seq: event.seq,
                thread_id: event.thread_id,
                turn_id: event.turn_id,
                payload: event.payload,
                created_at_ms: event.created_at_ms,
            }],
            thread.coverage,
        )
    }

    /// Retains only threads present in the committed catalog.
    pub(crate) fn prune_threads(&mut self, keep: impl Fn(&ThreadId) -> bool) {
        self.threads.retain(|id, _| keep(id));
        self.receipts.retain(keep);
    }

    /// Retires live overlays and receipts while keeping verified offline history.
    pub(crate) fn end_session(&mut self) {
        self.receipts = ReceiptBook::default();
        for thread in self.threads.values_mut() {
            if thread.stream.take().is_some() {
                thread.revision += 1;
            }
        }
    }

    /// Validates each delta against its own catalog entry and returns changed threads.
    pub(crate) fn deltas<'a>(
        &mut self,
        status_for: impl Fn(&ThreadId) -> Option<&'a ThreadStatus>,
        batch: impl IntoIterator<Item = impl Into<StreamChunk>>,
    ) -> HashSet<ThreadId> {
        let mut changed = HashSet::new();
        for chunk in batch {
            let StreamChunk {
                notification,
                started_at_ms,
                clipped,
            } = chunk.into();
            let ThreadStreamDeltaNotification {
                thread_id,
                turn_id,
                delta,
                created_at_ms,
                ..
            } = notification;
            if status_for(&thread_id).and_then(ThreadStatus::active_turn_id) != Some(&turn_id) {
                continue;
            }
            let thread = self.threads.entry(thread_id.clone()).or_default();
            let revision = thread.revision + 1;
            if let Some(live) = &mut thread.stream
                && live.turn_id == turn_id
            {
                if !live.push(
                    delta,
                    started_at_ms..=created_at_ms,
                    clipped,
                    &thread.completions,
                    revision,
                ) {
                    continue;
                }
            } else {
                let mut live = LiveThreadStream::new(turn_id);
                if !live.push(
                    delta,
                    started_at_ms..=created_at_ms,
                    clipped,
                    &thread.completions,
                    revision,
                ) {
                    continue;
                }
                thread.stream = Some(live);
            }
            thread.revision = revision;
            changed.insert(thread_id);
        }
        changed
    }

    /// Replaces a single turn after stream lag and ignores obsolete turns.
    pub(crate) fn snapshot(
        &mut self,
        status: &ThreadStatus,
        snapshot: ThreadStreamSnapshotNotification,
    ) {
        if status.active_turn_id() == Some(&snapshot.turn_id) {
            self.threads
                .entry(snapshot.thread_id.clone())
                .or_default()
                .snapshot(snapshot);
        }
    }

    /// Retires stale live buffers when a catalog transition precedes its terminal event.
    pub(crate) fn status_changed(&mut self, id: &ThreadId, status: &ThreadStatus) {
        if let Some(thread) = self.threads.get_mut(id)
            && thread
                .stream
                .as_ref()
                .is_some_and(|s| status.active_turn_id() != Some(&s.turn_id))
        {
            thread.stream = None;
            thread.revision += 1;
        }
    }

    /// Replaces all live content and prunes deleted threads at a complete snapshot boundary.
    pub(crate) fn replace_streams(
        &mut self,
        catalog: &HashMap<ThreadId, ThreadStatus>,
        snapshots: Vec<ThreadStreamSnapshotNotification>,
    ) {
        self.receipts.retain(|id| catalog.contains_key(id));
        self.threads.retain(|id, thread| {
            if thread.stream.take().is_some() {
                thread.revision += 1;
            }
            catalog.contains_key(id)
        });
        for snapshot in snapshots {
            if let Some(status) = catalog.get(&snapshot.thread_id) {
                self.snapshot(status, snapshot)
            }
        }
    }
}

#[cfg(test)]
mod tests;
