//! Tracks workspace summaries and supersedes outstanding requests with full diffs.

use super::{DaemonController, Operation};
use crate::catalog::DaemonOpId;
use gpui_kit::Context;
use harn_protocol::{DiffDetail, DiffScope, WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceId};
use std::collections::HashMap;

/// Describes the most recent summary request without assuming a clean tree.
pub(crate) enum Brief {
    /// Awaits the summary.
    Loading,
    /// Contains partial or complete file statistics.
    Ready(WorkspaceDiffResult),
    /// Retains the transport or driver error.
    Error(String),
}

/// Holds summaries for the committed subscription.
#[derive(Default)]
pub(super) struct WorkspaceBrief {
    briefs: HashMap<WorkspaceId, Brief>,
    in_flight_briefs: HashMap<WorkspaceId, DaemonOpId>,
}

impl<V: 'static> DaemonController<V> {
    /// Returns a summary for the current workspace, when requested.
    pub(crate) fn brief(&self, id: &WorkspaceId) -> Option<&Brief> {
        self.workspace_brief.briefs.get(id)
    }

    /// Reopens a failed summary for manual retry.
    pub(crate) fn retry_brief(&mut self, id: &WorkspaceId) {
        self.workspace_brief.briefs.remove(id);
        self.workspace_brief.in_flight_briefs.remove(id);
    }

    /// Synchronizes the unified Working-tree `Brief` from an authoritative `WorkingTree` diff
    /// response so `NewThreadCanvas`, `@` mentions, and `StageHeader` share one source of truth.
    ///
    /// Ignores `AgainstBase` responses to preserve strict scope isolation.
    pub(crate) fn sync_brief_from_working_tree(&mut self, result: WorkspaceDiffResult) {
        self.sync_discovery();
        if result.scope != DiffScope::WorkingTree {
            return;
        }
        self.workspace_brief
            .in_flight_briefs
            .remove(&result.workspace_id);
        self.workspace_brief
            .briefs
            .insert(result.workspace_id.clone(), Brief::Ready(result));
    }

    /// Refreshes an already-loaded `WorkingTree` summary in the background without flashing a
    /// loading placeholder over existing discovery data.
    pub(crate) fn refresh_brief_in_background(&mut self, id: WorkspaceId, cx: &mut Context<V>) {
        self.sync_discovery();
        if self.brief(&id).is_some() {
            self.request_brief(id, cx);
        }
    }

    /// Requests only file metadata, never hunks.
    pub(crate) fn load_brief(&mut self, id: WorkspaceId, cx: &mut Context<V>) {
        self.sync_discovery();
        if self.brief(&id).is_none() {
            self.request_brief(id, cx);
        }
    }

    fn request_brief(&mut self, id: WorkspaceId, cx: &mut Context<V>) {
        let params = WorkspaceDiffParams {
            workspace_id: id.clone(),
            scope: DiffScope::WorkingTree,
            detail: DiffDetail::Summary,
        };
        let Some((ticket, rx)) = self.request(Operation::Query, move |h| async move {
            h.workspace_diff(&params).await
        }) else {
            return;
        };
        self.workspace_brief
            .in_flight_briefs
            .insert(id.clone(), ticket);
        self.workspace_brief
            .briefs
            .entry(id.clone())
            .or_insert(Brief::Loading);
        let scope = self.scope();
        let project = self.project;
        cx.spawn(async move |this, cx| {
            let brief = match rx.await {
                Ok(Ok(r))
                    if r.workspace_id == id
                        && r.detail == DiffDetail::Summary
                        && r.scope == DiffScope::WorkingTree =>
                {
                    Brief::Ready(r)
                }
                Ok(Ok(_)) => Brief::Error("Unexpected workspace summary".into()),
                Ok(Err(e)) => Brief::Error(e.to_string()),
                Err(_) => Brief::Error("Summary interrupted".into()),
            };
            let _ = this.update(cx, |v, cx| {
                let c = project(v);
                // A Full response retires outstanding summaries. Only a new invalidation
                // can subsequently refresh discovery without replacing the viewer document.
                if c.scope() != scope
                    || !c.status.synced
                    || c.workspace_brief.in_flight_briefs.get(&id) != Some(&ticket)
                {
                    return;
                }
                c.workspace_brief.in_flight_briefs.remove(&id);
                c.workspace_brief.briefs.insert(id, brief);
                cx.notify();
            });
        })
        .detach();
    }
}
