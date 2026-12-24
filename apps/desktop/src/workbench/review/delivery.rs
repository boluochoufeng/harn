//! Tracks single-use submissions and reconciles delivery independently of the write queue.

use super::{HarnPalette, LiveReview, Operation, WorkbenchView, writes::Write};
use crate::review::SubmitGen;
use crate::workbench::composing::button;
use crate::workbench::navigation::MessageSource;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use harn_protocol::{
    AnnotationBatchReceipt as Receipt, AnnotationId, AnnotationReconcileBatchParams as Query,
    AnnotationReconcileMode, AnnotationSendBatchParams as Send,
    AnnotationSettleBatchParams as Settle, BatchSettlement, ClientRequestId, PendingBatchState,
    ThreadId, WorkspaceId,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Limits foreground receipt checks after a lost reply, leaving further checks to the user.
const CHECK_BUDGET: usize = 5;
/// Spaces queries to give the daemon time to finish the provider launch.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Retains single-use send identities until the daemon reports a terminal outcome.
#[derive(Default)]
pub(super) struct Delivery {
    local: HashMap<ClientRequestId, (Send, SubmitGen)>,
    checking: HashSet<ClientRequestId>,
    confirmation: Option<Settle>,
}

impl Delivery {
    /// Locks exactly the submitted note identities before dispatch.
    pub(super) fn remember(&mut self, p: Send, g: SubmitGen) {
        self.local.insert(p.client_request_id.clone(), (p, g));
    }
    /// Reports whether the original send can still affect the delivery outcome.
    pub(super) fn tracks(&self, id: &ClientRequestId) -> bool {
        self.local.contains_key(id)
    }
    /// Retires a terminal request and cancels its remaining foreground checks.
    pub(super) fn forget(&mut self, id: &ClientRequestId) -> Option<(Send, SubmitGen)> {
        self.checking.remove(id);
        self.local.remove(id)
    }
    /// Invalidates session-specific queries and settlement confirmations.
    pub(super) fn reset_checks(&mut self) {
        self.checking.clear();
        self.confirmation = None;
    }
    /// Dismisses the pending settlement choice before handling lower priority shortcuts.
    pub(super) fn cancel_confirmation(&mut self) -> bool {
        self.confirmation.take().is_some()
    }
}

impl LiveReview {
    /// Checks local sends and the latest server snapshot for a delivery lock.
    pub(super) fn occupied(&self, ws: &WorkspaceId, id: &AnnotationId) -> bool {
        self.store.annotation_cache(ws).is_some_and(|c| {
            c.pending_batches
                .iter()
                .any(|p| p.annotation_ids.contains(id))
        }) || self
            .delivery
            .local
            .values()
            .any(|(p, _)| p.workspace_id == *ws && p.items.iter().any(|i| &i.id == id))
    }

    fn progress(
        &self,
        control: String,
        query: Query,
        count: usize,
        p: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> AnyElement {
        let active = self.delivery.checking.contains(&query.client_request_id);
        let label = format!("Still processing · {count} notes");
        h_flex()
            .flex_wrap()
            .child(label)
            .child(
                button(
                    control,
                    if active {
                        "Checking…"
                    } else {
                        "Check status"
                    },
                    p,
                )
                .when(!active && self.enabled(), |s| {
                    s.on_click(cx.listener(move |v, _, _, cx| {
                        v.check_delivery(
                            query.workspace_id.clone(),
                            query.client_request_id.clone(),
                            query.target_thread_id.clone(),
                            cx,
                        );
                    }))
                }),
            )
            .into_any_element()
    }

    /// Exposes receipt checks for the submission belonging to the current confirmation.
    pub(super) fn batch_progress(
        &self,
        id: &ClientRequestId,
        p: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> Option<AnyElement> {
        let (send, _) = self.delivery.local.get(id)?;
        let ws = &send.workspace_id;
        Some(self.progress(
            "batch-check-status".into(),
            Query {
                client_request_id: send.client_request_id.clone(),
                workspace_id: ws.clone(),
                target_thread_id: send.target_thread_id.clone(),
            },
            send.items.len(),
            p,
            cx,
        ))
    }

    /// Offers settlement only for batches explicitly reported as uncertain by the daemon.
    pub(super) fn pending_cards(
        &self,
        ws: &WorkspaceId,
        p: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> Option<AnyElement> {
        let pending = self
            .store
            .annotation_cache(ws)
            .map_or(&[][..], |c| c.pending_batches.as_slice());
        let mut cards = Vec::new();
        let mut labels = vec!["Pending delivery".to_owned()];
        for batch in pending {
            let id = &batch.client_request_id;
            let count = batch.annotation_ids.len();
            let target = batch.target_thread_id.clone();
            if batch.state != PendingBatchState::Uncertain {
                labels.push(format!("Still processing · {count} notes"));
                cards.push(self.progress(
                    format!("batch-check-{id}"),
                    Query {
                        client_request_id: id.clone(),
                        workspace_id: ws.clone(),
                        target_thread_id: target,
                    },
                    count,
                    p,
                    cx,
                ));
                continue;
            }
            let label = format!("Delivery outcome uncertain · {count} notes");
            labels.push(label.clone());
            let turn = batch.turn_id.clone();
            let seq = batch.event_seq;
            let mut row = h_flex().flex_wrap().child(
                button(format!("batch-inspect-{id}"), "Inspect Turn", p).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.inspect_thread(&target, turn.clone(), MessageSource::Inspect(seq), cx)
                    },
                )),
            );
            if self.enabled() {
                for (suffix, title, resolution) in [
                    ("mark-sent", "Mark as sent", BatchSettlement::MarkSent),
                    (
                        "release",
                        "Release for a new send",
                        BatchSettlement::ReleaseToOpen,
                    ),
                ] {
                    let settle = Settle {
                        client_request_id: id.clone(),
                        workspace_id: ws.clone(),
                        resolution,
                    };
                    row = row.child(button(format!("batch-{suffix}-{id}"), title, p).on_click(
                        cx.listener(move |v, _, _, cx| {
                            if let Some(r) = v.live_review_mut() {
                                r.delivery.confirmation = Some(settle.clone());
                            }
                            v.disarm_composer_stop();
                            cx.notify();
                        }),
                    ));
                }
            }
            let mut card = v_flex().gap_1().child(label).child(row);
            if let Some(settle) = self
                .delivery
                .confirmation
                .as_ref()
                .filter(|s| s.client_request_id == *id && s.workspace_id == *ws)
            {
                let title = if settle.resolution == BatchSettlement::MarkSent {
                    "Confirm mark as sent"
                } else {
                    "Confirm release · Sending again could duplicate delivery"
                };
                card = card.child(
                    h_flex()
                        .flex_wrap()
                        .child(
                            button(format!("batch-confirm-{id}"), title, p)
                                .bg(p.active)
                                .on_click(cx.listener(|v, _, _, cx| v.settle_delivery(cx))),
                        )
                        .child(button("batch-cancel-settlement", "Cancel", p).on_click(
                            cx.listener(|v, _, _, cx| {
                                if let Some(r) = v.live_review_mut() {
                                    r.delivery.cancel_confirmation();
                                }
                                cx.notify();
                            }),
                        )),
                );
            }
            cards.push(card.into_any_element());
        }
        for (s, _) in self.delivery.local.values().filter(|(s, _)| {
            s.workspace_id == *ws
                && !pending
                    .iter()
                    .any(|b| b.client_request_id == s.client_request_id)
        }) {
            labels.push(format!("Still processing · {} notes", s.items.len()));
            cards.push(self.progress(
                format!("batch-check-{}", s.client_request_id),
                Query {
                    workspace_id: ws.clone(),
                    client_request_id: s.client_request_id.clone(),
                    target_thread_id: s.target_thread_id.clone(),
                },
                s.items.len(),
                p,
                cx,
            ));
        }
        (!cards.is_empty()).then(|| {
            v_flex()
                .id("diff-pending-batches")
                .test_support()
                .aria_label(labels.join(" · "))
                .p_2()
                .gap_1()
                .bg(p.decision_bg)
                .child("Pending delivery")
                .children(cards)
                .into_any_element()
        })
    }
}

impl WorkbenchView {
    /// Checks retained request identities after reconnect without replaying sends.
    pub(super) fn resume_deliveries(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.live_review() else { return };
        let local = r
            .delivery
            .local
            .values()
            .map(|(p, _)| {
                (
                    p.workspace_id.clone(),
                    p.client_request_id.clone(),
                    p.target_thread_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        for (ws, id, target) in local {
            self.check_delivery(ws, id, target, cx);
        }
    }

    /// Runs bounded foreground receipt queries independently of workspace writes.
    pub(super) fn check_delivery(
        &mut self,
        ws: WorkspaceId,
        id: ClientRequestId,
        target: ThreadId,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        if !r.delivery.checking.insert(id.clone()) {
            return;
        }
        let token = r.store.context_token();
        let query = Query {
            workspace_id: ws.clone(),
            client_request_id: id.clone(),
            target_thread_id: target,
        };
        cx.spawn(async move |this, cx| {
            for attempt in 0..CHECK_BUDGET {
                if attempt > 0 {
                    cx.background_executor().timer(CHECK_INTERVAL).await;
                }
                let params = query.clone();
                let Ok(Some((_, rx))) = this.update(cx, |v, _| {
                    let foreground = v.layout.diff().is_visible();
                    let r = v.live_review_mut()?;
                    if attempt > 0 && (!foreground || r.active_workspace.as_ref() != Some(&ws)) {
                        r.delivery.checking.remove(&id);
                        return None;
                    }
                    if !r.enabled()
                        || r.store.context_token() != token
                        || !r.delivery.checking.contains(&id)
                    {
                        return None;
                    }
                    v.daemon.request(Operation::Query, move |h| async move {
                        h.annotation_reconcile_batch(&params).await
                    })
                }) else {
                    return;
                };
                let result = rx.await.unwrap_or(Err(harn_client::ClientError::Closed));
                let again = this.update(cx, |v, cx| {
                    let visible = v.layout.diff().is_visible();
                    let Some(r) = v.live_review_mut().filter(|r| {
                        r.enabled()
                            && r.store.context_token() == token
                            && r.delivery.checking.contains(&id)
                    }) else {
                        return false;
                    };
                    cx.notify();
                    if matches!(
                        result,
                        Ok(Receipt::Launching { .. } | Receipt::Persisted { .. })
                    ) && attempt + 1 < CHECK_BUDGET
                        && r.active_workspace.as_ref() == Some(&ws)
                        && visible
                    {
                        return true;
                    }
                    r.delivery.checking.remove(&id);
                    match result {
                        Ok(Receipt::Launching { .. } | Receipt::Persisted { .. }) => {
                            r.notice.insert(
                                ws.clone(),
                                "Still processing. Check status again later.".into(),
                            );
                        }
                        Ok(Receipt::NotCommitted) => {
                            r.delivery.forget(&id);
                            r.notice.insert(
                                ws.clone(),
                                "Nothing was dispatched. Review the notes before sending again."
                                    .into(),
                            );
                        }
                        Ok(Receipt::Sent {
                            turn_id, event_seq, ..
                        }) => {
                            r.notice.remove(&ws);
                            if let Some((send, g)) = r.delivery.forget(&id) {
                                v.sent_batch(&send, g, turn_id, event_seq, cx);
                            }
                        }
                        Ok(Receipt::Released { .. }) => {
                            r.delivery.forget(&id);
                            r.notice
                                .insert(ws.clone(), "Notes released for a new send.".into());
                        }
                        Ok(Receipt::Uncertain { .. }) => {
                            r.notice.insert(
                                ws.clone(),
                                "Delivery outcome uncertain. Inspect the turn before settling."
                                    .into(),
                            );
                            if r.active_workspace.as_ref() == Some(&ws) {
                                r.batches.visible = false;
                            }
                        }
                        Err(e) => {
                            r.notice.insert(ws.clone(), e.to_string());
                        }
                        _ => {}
                    }
                    v.list_annotations(ws.clone(), AnnotationReconcileMode::Skip, cx);
                    false
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn settle_delivery(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut().filter(|r| r.enabled()) else {
            return;
        };
        let Some(p) = r.delivery.confirmation.take() else {
            return;
        };
        if r.active_workspace.as_ref() != Some(&p.workspace_id)
            || !r.store.annotation_cache(&p.workspace_id).is_some_and(|c| {
                c.pending_batches.iter().any(|b| {
                    b.client_request_id == p.client_request_id
                        && b.state == PendingBatchState::Uncertain
                })
            })
        {
            return;
        }
        self.enqueue_write(p.workspace_id.clone(), Write::Settle(p), cx);
    }

    /// Retires any local send matching a completed settlement.
    pub(super) fn settled_batch(&mut self, p: &Settle, receipt: Receipt, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        r.notice.remove(&p.workspace_id);
        if let Some((send, g)) = r.delivery.forget(&p.client_request_id)
            && p.resolution == BatchSettlement::MarkSent
            && let Receipt::Sent {
                turn_id, event_seq, ..
            } = receipt
        {
            self.sent_batch(&send, g, turn_id, event_seq, cx);
        }
    }
}
