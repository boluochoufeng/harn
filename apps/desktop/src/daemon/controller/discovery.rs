//! Scopes provider capabilities and workspace summaries to a committed subscription.

use super::{DaemonController, Operation};
use crate::daemon::state::{ProjectionGen, SessionGen};
use crate::provider::{ProbeKey, ProbeState, Probes};
use gpui_kit::Context;
use harn_protocol::{
    DiffDetail, DiffScope, ProbeFreshness, ProviderProbeHealthParams, WorkspaceDiffParams,
    WorkspaceDiffResult, WorkspaceId,
};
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

/// Keeps model capabilities and workspace summaries local to one subscription.
#[derive(Default)]
pub(super) struct Discovery {
    scope: (SessionGen, ProjectionGen),
    probes: Probes,
    briefs: HashMap<WorkspaceId, Brief>,
}

impl<V: 'static> DaemonController<V> {
    /// Pins dependent requests to a single committed projection.
    pub(crate) fn scope(&self) -> (SessionGen, ProjectionGen) {
        (self.status.session, self.status.projection)
    }

    /// Invalidates cached queries before resolving settings for a new projection.
    pub(crate) fn sync_discovery(&mut self) {
        if self.discovery.scope != self.scope() {
            self.discovery.scope = self.scope();
            self.discovery.probes.reset();
            self.discovery.briefs.clear();
        }
    }

    /// Reads provider capabilities for the selected projection.
    pub(crate) fn probe_state(&self, key: &ProbeKey) -> &ProbeState {
        self.discovery.probes.state(key)
    }

    /// Dispatches an account or model probe once, unless explicitly retried.
    pub(crate) fn probe(&mut self, key: ProbeKey, freshness: ProbeFreshness, cx: &mut Context<V>) {
        self.sync_discovery();
        if !self.status.synced
            || (freshness == ProbeFreshness::CachedOrProbe
                && !matches!(self.probe_state(&key), ProbeState::Unknown))
        {
            return;
        }
        let Some(ticket) = self.discovery.probes.begin(key.clone(), freshness) else {
            return;
        };
        let params = ProviderProbeHealthParams {
            instance_id: Some(key.provider.clone()),
            model_id: key.model.clone(),
            freshness,
        };
        let scope = self.scope();
        let project = self.project;
        let Some((_, rx)) = self.request(Operation::Query, move |h| async move {
            h.provider_probe_health(&params).await
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(Ok(res)) => res
                    .instances
                    .into_iter()
                    .find(|i| i.instance_id == key.provider)
                    .ok_or_else(|| "Account missing from health response".to_owned()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("Probe interrupted".into()),
            };
            let _ = this.update(cx, |v, cx| {
                let c = project(v);
                if c.scope() == scope
                    && c.status.synced
                    && c.discovery.probes.finish(&key, ticket, result)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns a summary for the current workspace, when requested.
    pub(crate) fn brief(&self, id: &WorkspaceId) -> Option<&Brief> {
        self.discovery.briefs.get(id)
    }

    /// Reopens a failed summary for manual retry.
    pub(crate) fn retry_brief(&mut self, id: &WorkspaceId) {
        self.discovery.briefs.remove(id);
    }

    /// Requests only file metadata, never hunks.
    pub(crate) fn load_brief(&mut self, id: WorkspaceId, cx: &mut Context<V>) {
        self.sync_discovery();
        if !self.status.synced || self.brief(&id).is_some() {
            return;
        }
        let params = WorkspaceDiffParams {
            workspace_id: id.clone(),
            scope: DiffScope::WorkingTree,
            detail: DiffDetail::Summary,
        };
        let Some((_, rx)) = self.request(Operation::Query, move |h| async move {
            h.workspace_diff(&params).await
        }) else {
            return;
        };
        self.discovery.briefs.insert(id.clone(), Brief::Loading);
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
                if c.scope() == scope && c.status.synced {
                    c.discovery.briefs.insert(id, brief);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
