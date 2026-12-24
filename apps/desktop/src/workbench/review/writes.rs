//! Serializes annotation mutations per workspace while keeping snapshot reads independent.

use super::{LiveReview, WorkbenchView};
use crate::daemon::Operation;
use crate::review::{EditVersion, InlineEditorKey, SubmitGen, plan_detached_recovery};
use gpui_kit::Context;
use harn_client::{ClientError, ClientHandle};
use harn_protocol::{
    AnnotationCreateParams, AnnotationDeleteParams, AnnotationListParams, AnnotationListResult,
    AnnotationReconcileMode as Mode, AnnotationSendBatchParams, AnnotationSettleBatchParams,
    AnnotationUpdateParams, DiffAnnotation, RPC_CODE_ANCHOR_MISMATCH, RPC_CODE_ANNOTATION_CONFLICT,
    RPC_CODE_ANNOTATION_DETACHED, RpcErrorData, RpcErrorKind, WorkspaceId,
};
use std::collections::{HashMap, HashSet, VecDeque};

/// Keeps the active RPC at the head of each workspace queue until its receiver completes.
#[derive(Default)]
pub(super) struct Writes {
    queues: HashMap<WorkspaceId, VecDeque<Write>>,
    interrupted: HashSet<WorkspaceId>,
}

/// Retains the frozen request and the draft identity needed to apply its result.
#[derive(Clone)]
pub(super) enum Write {
    Live,
    Create(AnnotationCreateParams, InlineEditorKey),
    Update(AnnotationUpdateParams, Option<EditVersion>),
    Delete(AnnotationDeleteParams),
    Send(AnnotationSendBatchParams, SubmitGen),
    Settle(AnnotationSettleBatchParams),
}

enum Commit {
    Snapshot(AnnotationListResult),
    Changed(Vec<DiffAnnotation>),
    Sent(
        AnnotationSendBatchParams,
        SubmitGen,
        harn_protocol::AnnotationSendBatchResult,
    ),
    Settled(
        AnnotationSettleBatchParams,
        harn_protocol::AnnotationSettleBatchResult,
    ),
}

fn list(ws: WorkspaceId, reconcile: Mode) -> AnnotationListParams {
    AnnotationListParams {
        workspace_id: ws,
        status: None,
        file_path: None,
        reconcile,
    }
}

impl Write {
    async fn run(self, ws: WorkspaceId, h: ClientHandle) -> Result<Commit, ClientError> {
        Ok(Commit::Changed(match self {
            Self::Live => {
                return h
                    .annotation_list(&list(ws, Mode::Live))
                    .await
                    .map(Commit::Snapshot);
            }
            Self::Create(p, _) => vec![h.annotation_create(&p).await?.annotation],
            Self::Update(p, _) => vec![h.annotation_update(&p).await?.annotation],
            Self::Delete(p) => {
                h.annotation_delete(&p).await?;
                Vec::new()
            }
            Self::Send(p, g) => {
                let result = h.annotation_send_batch(&p).await?;
                return Ok(Commit::Sent(p, g, result));
            }
            Self::Settle(p) => {
                let result = h.annotation_settle_batch(&p).await?;
                return Ok(Commit::Settled(p, result));
            }
        }))
    }
}

impl LiveReview {
    /// Reports whether a submission must wait for an earlier mutation.
    pub(super) fn writing(&self, ws: &WorkspaceId) -> bool {
        self.writes.queues.contains_key(ws)
    }

    /// Drops queued work on resync and preserves any active same-session write.
    pub(super) fn interrupt_writes(&mut self, session: super::SessionGen) {
        for (ws, mut queue) in std::mem::take(&mut self.writes.queues) {
            let Some(active) = queue.pop_front() else {
                continue;
            };
            // Same-socket resync leaves the dispatched write alive. Keep its place
            // until the receiver completes so a later write cannot overtake it.
            let interrupted = "Write interrupted. Check the latest notes before saving.";
            if session == self.last_daemon_scope.0 {
                self.writes
                    .queues
                    .insert(ws.clone(), VecDeque::from([active]));
            } else {
                self.store.finish_annotation_write_failed(&ws);
                self.writes.interrupted.insert(ws.clone());
                self.fail_draft(&ws, &active, interrupted.into(), None);
            }
            for write in queue {
                if let Write::Send(p, g) = write {
                    let message =
                        "Send interrupted before dispatch. Review the notes before sending again.";
                    self.reject_batch(&p, g, message.into(), Vec::new(), None);
                    self.notice.insert(ws.clone(), message.into());
                } else {
                    self.fail_draft(&ws, &write, interrupted.into(), None);
                }
            }
        }
    }

    fn refreshed(&mut self, ws: &WorkspaceId) {
        if self.active_workspace.as_ref() == Some(ws) {
            self.project_notes();
        }
        self.refresh_batch(ws);
    }
}

impl WorkbenchView {
    /// Recovers interrupted writes after the daemon projection is synchronized.
    pub(super) fn resume_annotation_recovery(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        let workspaces = std::mem::take(&mut r.writes.interrupted);
        for ws in workspaces {
            self.list_annotations(ws, Mode::Skip, cx);
        }
        self.resume_deliveries(cx);
    }

    /// Routes live reconciliation through the queue and reads snapshots independently.
    pub(super) fn list_annotations(&mut self, ws: WorkspaceId, mode: Mode, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        if mode == Mode::Live {
            self.enqueue_write(ws, Write::Live, cx);
            return;
        }
        let token = r.store.context_token();
        // A visible review may already request this snapshot during reconnect.
        r.writes.interrupted.remove(&ws);
        let seq = r.store.allocate_request_seq();
        let params = list(ws.clone(), Mode::Skip);
        let Some((_, rx)) = self.daemon.request(Operation::Query, move |h| async move {
            h.annotation_list(&params).await
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or(Err(ClientError::Closed));
            let _ = this.update(cx, |v, cx| {
                let Some(r) = v
                    .live_review_mut()
                    .filter(|r| r.enabled() && r.store.context_token() == token)
                else {
                    return;
                };
                match result {
                    Ok(result) => {
                        if r.store.apply_annotation_list_skip(
                            token,
                            &ws,
                            seq,
                            result.annotations,
                            result.pending_batches,
                        ) {
                            r.refreshed(&ws);
                        }
                    }
                    Err(e) => {
                        if r.store.annotation_cache(&ws).is_none_or(|c| {
                            c.in_flight_writes == 0
                                && seq >= c.latest_fetch_seq
                                && seq >= c.latest_mut_commit_seq
                        }) {
                            r.notice.insert(ws, e.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a mutation immediately only when its workspace has no earlier request.
    pub(super) fn enqueue_write(&mut self, ws: WorkspaceId, write: Write, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        let queue = r.writes.queues.entry(ws.clone()).or_default();
        queue.push_back(write);
        if queue.len() == 1 {
            self.start_write(ws, cx);
        }
        cx.notify();
    }

    fn start_write(&mut self, ws: WorkspaceId, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        let Some(write) = r.writes.queues.get(&ws).and_then(|q| q.front()).cloned() else {
            return;
        };
        let token = r.store.context_token();
        let session = r.last_daemon_scope.0;
        r.store.begin_annotation_write(&ws);
        let owner = ws.clone();
        let request = self
            .daemon
            .request(Operation::Write, move |h| write.run(owner, h));
        cx.spawn(async move |this, cx| {
            let result = match request {
                Some((_, rx)) => rx.await.unwrap_or(Err(ClientError::Closed)),
                None => Err(ClientError::Closed),
            };
            let _ = this.update(cx, |v, cx| {
                let Some(r) = v
                    .live_review_mut()
                    .filter(|r| r.last_daemon_scope.0 == session)
                else {
                    return;
                };
                let Some(queue) = r.writes.queues.get_mut(&ws) else {
                    return;
                };
                let Some(write) = queue.pop_front() else {
                    return;
                };
                if queue.is_empty() {
                    r.writes.queues.remove(&ws);
                }
                // An independent receipt can settle the send before its original RPC returns.
                let retired =
                    matches!(&write, Write::Send(p, _) if !r.delivery.tracks(&p.client_request_id));
                if retired || !r.enabled() || r.store.context_token() != token {
                    r.store.finish_annotation_write_failed(&ws);
                    if !matches!(write, Write::Send(..)) {
                        let message =
                            "Write interrupted. Review the latest notes before saving.".to_owned();
                        r.fail_draft(&ws, &write, message.clone(), None);
                        r.notice.insert(ws.clone(), message);
                    }
                    if r.enabled() {
                        if !retired && let Write::Send(p, _) = write {
                            v.check_delivery(
                                ws.clone(),
                                p.client_request_id,
                                p.target_thread_id,
                                cx,
                            );
                        }
                        v.list_annotations(ws.clone(), Mode::Skip, cx);
                        v.start_write(ws, cx);
                    } else {
                        r.writes.interrupted.insert(ws);
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Commit::Snapshot(s)) => {
                        r.store.commit_live_reconciliation(
                            token,
                            &ws,
                            s.annotations,
                            s.pending_batches,
                        );
                        r.refreshed(&ws);
                    }
                    Ok(Commit::Changed(updated)) => {
                        match &write {
                            Write::Delete(p) => r.store.commit_delete(&ws, &p.annotation_id),
                            _ => {
                                r.complete_draft(&ws, &write, updated.first());
                                r.store.commit_authoritative_annotations(&ws, updated);
                            }
                        }
                        r.refreshed(&ws);
                        v.list_annotations(ws.clone(), Mode::Skip, cx);
                    }
                    Ok(Commit::Sent(p, g, result)) => {
                        r.store
                            .commit_authoritative_annotations(&ws, result.annotations);
                        r.refreshed(&ws);
                        v.sent_batch(&p, g, result.turn_id, result.event_seq, cx);
                        v.list_annotations(ws.clone(), Mode::Skip, cx);
                    }
                    Ok(Commit::Settled(p, result)) => {
                        r.store
                            .commit_authoritative_annotations(&ws, result.annotations);
                        r.refreshed(&ws);
                        v.settled_batch(&p, result.receipt, cx);
                        v.list_annotations(ws.clone(), Mode::Skip, cx);
                    }
                    Err(e) => v.write_failed(&ws, write, e, cx),
                }
                v.start_write(ws, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn write_failed(
        &mut self,
        ws: &WorkspaceId,
        write: Write,
        e: ClientError,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        r.store.finish_annotation_write_failed(ws);
        let rpc = e.rpc_error();
        if rpc.is_none()
            && let Write::Send(p, _) = write
        {
            self.check_delivery(ws.clone(), p.client_request_id, p.target_thread_id, cx);
            self.list_annotations(ws.clone(), Mode::Skip, cx);
            return;
        }
        let code = rpc.map(|e| e.code);
        let message = match code {
            Some(RPC_CODE_ANCHOR_MISMATCH) => {
                "The selected lines changed. Review the refreshed diff and select a new range."
                    .to_owned()
            }
            Some(RPC_CODE_ANNOTATION_CONFLICT) => {
                "These notes changed elsewhere. Review the latest text before confirming again."
                    .to_owned()
            }
            Some(RPC_CODE_ANNOTATION_DETACHED) => {
                "Some notes detached. Re-anchor, resolve or delete them before sending.".to_owned()
            }
            _ => rpc.map_or_else(|| e.to_string(), |e| e.message.clone()),
        };
        r.notice.insert(ws.clone(), message.clone());
        r.fail_draft(ws, &write, message.clone(), code);
        let plan = plan_detached_recovery();
        let refresh = r.active_workspace.as_ref() == Some(ws)
            && matches!(
                code,
                Some(RPC_CODE_ANNOTATION_DETACHED | RPC_CODE_ANCHOR_MISMATCH)
            );
        if let Write::Send(p, g) = write {
            let ids = match rpc.and_then(|e| e.data.as_ref()) {
                Some(RpcErrorData::Structured(RpcErrorKind::AnnotationDetached {
                    annotation_ids,
                })) => annotation_ids.clone(),
                _ => vec![],
            };
            r.reject_batch(&p, g, message, ids, code);
        }
        if refresh && let Some(detail) = plan.diff {
            self.request_workspace_diff(detail, cx);
        }
        if let Some(mode) = plan.annotations {
            self.list_annotations(ws.clone(), mode, cx);
        }
    }
}
