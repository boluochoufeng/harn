//! Schedules selection-bound reads and generation-bound catch-up pages.

use super::*;
use harn_protocol::ThreadStatus;

/// Keeps two background reads available independently of the selected conversation.
const MAX_BACKGROUND_RECOVERY: usize = 2;

impl DaemonStatusModel {
    /// Includes milestones replayed before a same-socket catalog boundary.
    pub(super) fn observe_seq(&mut self, seq: EventSeq) {
        self.observed = Some(self.observed.unwrap_or_default().max(seq));
    }

    /// Pins the first target to hello and later targets to the observed replay watermark.
    pub(super) fn plan_recovery(
        &mut self,
        statuses: &HashMap<ThreadId, ThreadStatus>,
        events: &[EventAppendedNotification],
    ) {
        let DaemonConnectionState::Connected { snapshot, .. } = &self.connection else {
            return;
        };
        let hello = snapshot.hello.latest_event_seq;
        let staged = events.iter().map(|e| e.seq).max().unwrap_or_default();
        self.target = match self.observed {
            None => hello,
            Some(observed) => hello.max(observed).max(staged),
        };
        self.observe_seq(self.target.max(staged));
        self.recovery.clear();
        for id in statuses.keys() {
            if let Some(cursor) = self.timeline.recover(id, self.target) {
                self.recovery.insert(id.clone(), cursor);
            }
        }
    }

    /// Extends verified coverage when a receipt raced past the reconnect snapshot.
    pub(in crate::daemon) fn align_receipt(&mut self, id: &ThreadId, seq: EventSeq) {
        if !self.synced
            || self.pending.contains_key(id)
            || self.catalog.as_ref().is_none_or(|c| c.thread(id).is_none())
        {
            return;
        }
        let cursor = match self.timeline.get(id).map(|t| t.coverage()) {
            Some(HistoryCoverage::Loaded {
                confirmed_through, ..
            }) if confirmed_through < seq => ThreadEventCursor::After {
                seq: confirmed_through,
            },
            Some(HistoryCoverage::Loaded { .. }) => return,
            _ => ThreadEventCursor::Latest,
        };
        self.target = self.target.max(seq);
        self.recovery.insert(id.clone(), cursor);
    }

    /// Remains true across page boundaries and failed reads until the gap is verified.
    pub(crate) fn is_recovering(&self, id: &ThreadId) -> bool {
        self.recovery.contains_key(id)
    }

    fn priority(&self, thread: &harn_protocol::Thread) -> bool {
        self.navigation.jump_thread() == Some(&thread.id)
            || !matches!(thread.status, ThreadStatus::Idle)
    }

    /// Keeps independent reads alive across navigation within the background limit.
    pub(super) fn cancel_stale(&mut self) {
        let selected = self.navigation.active_thread();
        self.pending.retain(|id, tag| {
            self.synced && (Some(id) == selected || tag.mode == HistoryMode::Recovery)
        });
        // Switching to a queued thread can demote a third in-flight read.
        if self
            .pending
            .keys()
            .filter(|id| Some(*id) != selected)
            .count()
            > MAX_BACKGROUND_RECOVERY
            && let Some(id) = self
                .pending
                .keys()
                .filter(|id| Some(*id) != selected)
                .max_by_key(|id| {
                    let important = self
                        .catalog
                        .as_ref()
                        .and_then(|c| c.thread(id))
                        .is_some_and(|t| self.priority(t));
                    (!important, *id)
                })
                .cloned()
        {
            self.pending.remove(&id);
        }
    }

    #[cfg(test)]
    pub(in crate::daemon) fn loading(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Checks the full request identity before retaining a receiver.
    pub(in crate::daemon) fn owns_page(&self, tag: &HistoryRequest) -> bool {
        self.pending.get(&tag.thread) == Some(tag)
    }

    /// Promotes queued recovery before starting ordinary selected-thread pagination.
    pub(in crate::daemon) fn begin_history(&mut self) -> Option<HistoryRequest> {
        self.reserve_page(HistoryMode::Automatic)
    }

    /// Identifies the selected conversation's own request.
    pub(crate) fn page_mode(&self) -> Option<HistoryMode> {
        self.pending
            .get(self.navigation.active_thread()?)
            .map(|tag| tag.mode)
    }

    /// Cancels only the selected search.
    pub(in crate::daemon) fn stop_search(&mut self) {
        if self.page_mode() == Some(HistoryMode::Search)
            && let Some(id) = self.navigation.active_thread()
        {
            self.pending.remove(id);
        }
    }

    fn reserve(
        &mut self,
        thread: ThreadId,
        mode: HistoryMode,
        cursor: ThreadEventCursor,
    ) -> HistoryRequest {
        self.request.0 += 1;
        let tag = HistoryRequest {
            session: self.session,
            projection: self.projection,
            request: self.request,
            thread: thread.clone(),
            mode,
            cursor,
            target: self.target,
        };
        self.pending.insert(thread, tag.clone());
        tag
    }

    /// Issues at most one read per thread, preserving recovery across selection changes.
    pub(in crate::daemon) fn reserve_page(&mut self, mode: HistoryMode) -> Option<HistoryRequest> {
        self.cancel_stale();
        let id = self.navigation.active_thread()?.clone();
        if !self.synced || self.pending.contains_key(&id) || self.errors.contains_key(&id) {
            return None;
        }
        if let Some(&cursor) = self.recovery.get(&id) {
            return (mode == HistoryMode::Automatic)
                .then(|| self.reserve(id, HistoryMode::Recovery, cursor));
        }
        let cursor = match self.timeline.get(&id) {
            Some(t) if mode != HistoryMode::Automatic => t.earlier()?,
            Some(t) if t.coverage() != HistoryCoverage::Unloaded => t.expand_tail()?,
            _ if mode == HistoryMode::Automatic => ThreadEventCursor::Latest,
            _ => return None,
        };
        Some(self.reserve(id, mode, cursor))
    }

    /// Fills free background slots in attention and stable identifier order.
    pub(in crate::daemon) fn background_pages(&mut self) -> Vec<HistoryRequest> {
        let active = self.navigation.active_thread();
        let busy = self.pending.keys().filter(|id| Some(*id) != active).count();
        if !self.synced
            || busy >= MAX_BACKGROUND_RECOVERY
            || self.recovery.keys().all(|id| {
                Some(id) == active || self.errors.contains_key(id) || self.pending.contains_key(id)
            })
        {
            return vec![];
        }
        let mut candidates: Vec<_> = self
            .catalog
            .iter()
            .flat_map(|c| c.threads.iter())
            .filter(|t| {
                Some(&t.id) != active
                    && self.recovery.contains_key(&t.id)
                    && !self.errors.contains_key(&t.id)
                    && !self.pending.contains_key(&t.id)
            })
            .map(|t| (!self.priority(t), t.id.clone()))
            .collect();
        candidates.sort_unstable();
        candidates
            .into_iter()
            .take(MAX_BACKGROUND_RECOVERY - busy)
            .map(|(_, id)| {
                let cursor = self.recovery[&id];
                self.reserve(id, HistoryMode::Recovery, cursor)
            })
            .collect()
    }

    /// Keeps a recovery cursor until the original snapshot watermark is confirmed.
    pub(in crate::daemon) fn finish_history(
        &mut self,
        tag: HistoryRequest,
        result: Result<ThreadEventsResult, String>,
    ) -> bool {
        if !self.synced
            || !self.owns_page(&tag)
            || tag.session != self.session
            || tag.projection != self.projection
            || (tag.mode != HistoryMode::Recovery
                && self.navigation.active_thread() != Some(&tag.thread))
        {
            return false;
        }
        self.pending.remove(&tag.thread);
        let last = result
            .as_ref()
            .ok()
            .and_then(|page| page.events.last())
            .map(|e| e.seq);
        match result.and_then(|page| {
            self.timeline
                .page(&tag.thread, tag.cursor, tag.target, page)
                .map_err(|e| format!("Invalid history page: {e:?}"))
        }) {
            Ok(next) => {
                if let Some(seq) = last {
                    self.observe_seq(seq)
                }
                if let Some(cursor) = next {
                    self.recovery.insert(tag.thread, cursor);
                } else {
                    self.recovery.remove(&tag.thread);
                }
            }
            Err(error) => {
                self.errors.insert(tag.thread, error);
            }
        }
        true
    }
}
