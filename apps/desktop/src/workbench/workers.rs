//! Joins visible dispatches to current catalog data and follows exact assignment links.

mod actions;
mod cards;

use super::{StageView, WorkbenchContent, WorkbenchView, composing::button};
use crate::{
    catalog::{CatalogState, DaemonOpId},
    conversation::{DisclosureKey, LiveReader},
    daemon::{HistoryMode, Operation, ProjectionGen, SessionGen},
    timeline::{HistoryCoverage, TurnKey},
    ui::HarnPalette,
    worker::{self, StopAllScope, TurnDestination},
};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div, px,
};
use harn_protocol::{
    EventPayload as Event, EventSeq, Thread, ThreadId, ThreadStatus, TurnId, WorkerBatchId,
    WorkerBatchSummary, WorkerRunId, WorkerRunStatus as Status, WorkerStatusParams, WorkerWakeMode,
};
use std::collections::HashMap;

type Scope = (SessionGen, ProjectionGen);
type BatchKey = (ThreadId, WorkerBatchId);

enum Lookup {
    Loading(DaemonOpId, u64),
    Failed(u64),
}
impl Lookup {
    fn generation(&self) -> u64 {
        match self {
            Self::Loading(_, generation) | Self::Failed(generation) => *generation,
        }
    }
}

/// Tracks only inputs actually used by a materialized row.
#[derive(Default)]
struct Dependencies {
    batches: Vec<(WorkerBatchId, u64)>,
    links: Vec<(ThreadId, Option<(String, ThreadStatus)>)>,
}

impl Dependencies {
    fn link<'a>(&mut self, c: &'a CatalogState, id: &ThreadId) -> Option<&'a Thread> {
        let child = c.thread(id);
        self.links.push((
            id.clone(),
            child.map(|t| (t.title.clone(), t.status.clone())),
        ));
        child
    }
    fn changed(&self, c: &CatalogState, parent: &ThreadId) -> bool {
        self.batches
            .iter()
            .any(|(id, g)| c.batch_gen(parent, id) != *g)
            || self.links.iter().any(|(id, old)| {
                c.thread(id).map(|t| (&t.title, &t.status))
                    != old.as_ref().map(|(title, status)| (title, status))
            })
    }
}

/// Scopes on-demand reads and outstanding commands to their owning connection.
#[derive(Default)]
pub(super) struct Workers {
    scope: Scope,
    lookups: HashMap<BatchKey, Lookup>,
    writes: HashMap<ThreadId, DaemonOpId>,
    errors: HashMap<ThreadId, &'static str>,
    active: Option<ThreadId>,
    rows: HashMap<TurnKey, Dependencies>,
    parent: Option<(ThreadStatus, bool, bool)>,
    /// Retains a pending exact jump until its page arrives or navigation changes.
    pub(super) destination: Option<TurnDestination>,
    unavailable: Option<ThreadId>,
}

impl WorkbenchView {
    /// Updates external row dependencies even when the parent timeline has not advanced.
    pub(super) fn sync_workers(&mut self, cx: &mut Context<Self>) {
        let WorkbenchContent::Live { reader, .. } = &self.content else {
            return;
        };
        let s = self.daemon.status();
        let state = &mut self.workers;
        let active = s.navigation.active_thread();
        if active != state.active.as_ref() {
            state.active = active.cloned();
            state.rows.clear();
            state.parent = None;
            state.unavailable = None;
        }
        let replaced = state.scope != self.daemon.scope();
        if replaced {
            state.scope = self.daemon.scope();
            state.lookups.clear();
            state.errors.clear();
        }
        if !s.synced {
            state.lookups.clear();
        }
        if self.stage_view != StageView::Conversation
            || state.destination.as_ref().is_some_and(|d| {
                Some(&d.thread_id) != active
                    || Some(&d.workspace_id) != s.navigation.active_workspace.as_ref()
            })
        {
            state.destination = None;
        }
        let Some(c) = s.catalog.as_deref() else {
            return;
        };
        state.lookups.retain(|(parent, batch), lookup| {
            c.thread(parent).is_some() && lookup.generation() == c.batch_gen(parent, batch)
        });
        state.errors.retain(|id, _| c.thread(id).is_some());
        let Some(parent) = active.and_then(|id| c.thread(id)) else {
            return;
        };
        let stamp = (parent.status.clone(), parent.hold_auto_wake, s.synced);
        let changed = state.parent.as_ref() != Some(&stamp);
        state.parent = Some(stamp);
        state.rows.retain(|key, dep| {
            if reader.row_for(key).is_none() {
                return false;
            }
            if replaced || (changed && !dep.batches.is_empty()) || dep.changed(c, &parent.id) {
                reader.invalidate(key, cx);
                return false;
            }
            true
        });
        let Some(dest) = &state.destination else {
            return;
        };
        let key = TurnKey::Turn(dest.turn_id.clone());
        if reader
            .row_for(&key)
            .and_then(|index| reader.projected_row(index))
            .is_some()
        {
            reader.jump(&key, cx);
            state.destination = None;
        } else if s.synced
            && s.page_mode().is_none()
            && !s.is_recovering(&dest.thread_id)
            && s.history_error(&dest.thread_id).is_none()
            && let Some(t) = s.timeline.get(&dest.thread_id)
            && t.coverage() != HistoryCoverage::Unloaded
        {
            if t.earlier().is_some() {
                self.daemon.load_earlier(HistoryMode::Earlier, cx);
            } else {
                state.unavailable = Some(dest.thread_id.clone());
                state.destination = None;
            }
        }
    }

    fn open_worker(
        &mut self,
        owner: &ThreadId,
        id: &ThreadId,
        turn: Option<TurnId>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = self.daemon.status();
        if s.navigation.active_thread() != Some(owner)
            || crate::ui::composing(w, cx)
            || w.has_active_dialog(cx)
        {
            return;
        }
        let Some(t) = s.catalog.as_ref().and_then(|c| c.thread(id)) else {
            return;
        };
        self.workers.destination = turn.map(|turn_id| TurnDestination {
            thread_id: t.id.clone(),
            workspace_id: t.workspace_id.clone(),
            turn_id,
        });
        self.workers.unavailable = None;
        self.daemon.navigate(
            |c, n| {
                if let Some(thread) = c.thread(id) {
                    n.jump(thread);
                }
            },
            cx,
        );
        self.show_conversation_stage(w, cx);
    }

    fn invalidate_workers(
        &self,
        parent: &ThreadId,
        batch: Option<&WorkerBatchId>,
        cx: &mut Context<Self>,
    ) {
        if self.workers.active.as_ref() == Some(parent)
            && let WorkbenchContent::Live { reader, .. } = &self.content
        {
            for (key, row) in &self.workers.rows {
                if row
                    .batches
                    .iter()
                    .any(|(id, _)| batch.is_none_or(|b| id == b))
                {
                    reader.invalidate(key, cx);
                }
            }
        }
    }

    fn lookup_batch(&mut self, key: BatchKey, cx: &mut Context<Self>) {
        let s = self.daemon.status();
        let Some(c) = s.catalog.as_ref() else { return };
        if !s.synced
            || c.thread(&key.0).is_none()
            || matches!(self.workers.lookups.get(&key), Some(Lookup::Loading(..)))
        {
            return;
        }
        let scope = self.daemon.scope();
        let expected = c.batch_gen(&key.0, &key.1);
        let params = WorkerStatusParams {
            parent_thread_id: key.0.clone(),
            batch_id: Some(key.1.clone()),
        };
        let Some((op, rx)) = self.daemon.request(Operation::Query, move |h| async move {
            h.worker_status(&params).await
        }) else {
            return;
        };
        self.workers
            .lookups
            .insert(key.clone(), Lookup::Loading(op, expected));
        cx.spawn(async move |this, cx| {
            let batch = rx
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|result| result.batches.into_iter().find(|b| b.batch_id == key.1));
            let _ = this.update(cx, |v, cx| {
                let active = v.workers.lookups.get(&key);
                if !matches!(active, Some(Lookup::Loading(id, _)) if *id == op) {
                    return;
                }
                v.workers.lookups.remove(&key);
                let s = v.daemon.status();
                let Some(c) = s.catalog.as_ref() else { return };
                if v.daemon.scope() != scope
                    || !s.synced
                    || c.thread(&key.0).is_none()
                    || c.batch_gen(&key.0, &key.1) != expected
                {
                    return;
                }
                let merged =
                    batch.is_some_and(|b| v.daemon.merge_worker_batch(&key.0, b, expected));
                if !merged {
                    v.workers
                        .lookups
                        .insert(key.clone(), Lookup::Failed(expected));
                    v.invalidate_workers(&key.0, Some(&key.1), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Materializes only the worker events belonging to this virtual row.
    pub(super) fn worker_cards(
        &mut self,
        index: usize,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> HashMap<EventSeq, AnyElement> {
        let mut cards = HashMap::new();
        let WorkbenchContent::Live { reader, .. } = &self.content else {
            return cards;
        };
        let Some(row) = reader.projected_row(index) else {
            return cards;
        };
        let s = self.daemon.status();
        let Some(c) = s.catalog.as_deref() else {
            return cards;
        };
        let Some(parent) = s.navigation.active_thread().and_then(|id| c.thread(id)) else {
            return cards;
        };
        let mut missing = Vec::new();
        let mut deps = Dependencies::default();
        for event in &row.events {
            if event.thread_id != parent.id {
                continue;
            }
            let mut view = cards::Card {
                owner: parent,
                catalog: c,
                p,
                reader,
                turn: &row.key,
                dependencies: &mut deps,
            };
            let card = match &event.payload {
                Event::WorkerDispatched(dispatch) => {
                    let id = &dispatch.batch_id;
                    let key = (parent.id.clone(), id.clone());
                    let batch = c.worker_batch(&parent.id, id);
                    view.dependencies
                        .batches
                        .push((id.clone(), c.batch_gen(&parent.id, id)));
                    if batch.is_none() && s.synced && !self.workers.lookups.contains_key(&key) {
                        missing.push(key);
                    }
                    view.batch(dispatch, batch, self, cx)
                }
                Event::WorkerBrief(brief) => view.brief(brief, cx),
                Event::WorkerWake(wake) => view.wake(wake, event.seq, cx),
                _ => continue,
            };
            cards.insert(
                event.seq,
                div()
                    .id(SharedString::from(format!("worker-event-{}", event.seq.0)))
                    .w_full()
                    .child(card)
                    .into_any_element(),
            );
        }
        if !cards.is_empty() {
            self.workers.rows.insert(row.key.clone(), deps);
        }
        for key in missing {
            self.lookup_batch(key, cx);
        }
        cards
    }
}
