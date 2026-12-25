//! Binds inline deletion confirmation to a checked revision and lists all referencing threads.

use super::*;
use harn_protocol::{
    ProviderRemovalImpact, ProviderRemovalImpactParams, ProviderRemoveInstanceParams,
};

enum Impact {
    Loading,
    Ready(ProviderRemovalImpact),
    Error(String),
}

/// Keeps one review bound to its account and latest request.
pub(in crate::workbench::settings) struct RemoveProviderReview {
    /// Identifies the card hosting the review.
    pub(in crate::workbench::settings) instance_id: ProviderInstanceId,
    state: Impact,
    ticket: DaemonOpId,
    removing: bool,
    error: Option<String>,
}

impl WorkbenchView {
    /// Checks references across all projects before offering deletion.
    pub(super) fn review_removal(&mut self, id: ProviderInstanceId, cx: &mut Context<Self>) {
        let params = ProviderRemovalImpactParams {
            instance_id: id.clone(),
        };
        let Some((ticket, rx)) = self.daemon.request(Operation::Query, move |h| async move {
            h.provider_removal_impact(&params).await
        }) else {
            return;
        };
        let scope = self.daemon.scope();
        self.settings.remove_review = Some(RemoveProviderReview {
            instance_id: id.clone(),
            state: Impact::Loading,
            ticket,
            removing: false,
            error: None,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                let Some(r) = v
                    .settings
                    .remove_review
                    .as_mut()
                    .filter(|r| r.ticket == ticket)
                else {
                    return;
                };
                r.state = match result {
                    Ok(Ok(impact)) if v.daemon.scope() == scope && impact.instance_id == id => {
                        Impact::Ready(impact)
                    }
                    Ok(Err(e)) => Impact::Error(e.to_string()),
                    _ => Impact::Error("Review interrupted. Check account usage again.".into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_account(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.settings.remove_review.as_mut() else {
            return;
        };
        let Impact::Ready(impact) = &r.state else {
            return;
        };
        if r.removing || !impact.referencing_threads.is_empty() || r.error.is_some() {
            return;
        }
        let params = ProviderRemoveInstanceParams {
            instance_id: r.instance_id.clone(),
            expected_revision: impact.revision,
        };
        let Some((ticket, rx)) = self.daemon.request(Operation::Write, move |h| async move {
            h.provider_remove_instance(&params).await
        }) else {
            return;
        };
        r.ticket = ticket;
        r.removing = true;
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                let Some(r) = v
                    .settings
                    .remove_review
                    .as_mut()
                    .filter(|r| r.ticket == ticket)
                else {
                    return;
                };
                r.removing = false;
                match result {
                    Ok(Ok(_)) => v.settings.remove_review = None,
                    Ok(Err(e)) if conflict(&e).is_some() => r.error = Some(
                        "Account changed elsewhere. Re-check removal impact before removing it."
                            .into(),
                    ),
                    Ok(Err(e)) => r.error = Some(e.to_string()),
                    Err(_) => r.error = Some("Removal interrupted. Re-check account usage.".into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Offers direct navigation for blockers and keeps credentials out of the delete operation.
    pub(super) fn removal_panel(
        &self,
        r: &RemoveProviderReview,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut panel = v_flex()
            .id("provider-removal-review")
            .test_support()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(p.decision_bg)
            .text_color(p.decision_fg);
        let mut actions = h_flex().gap_2().justify_end().child(
            button("provider-remove-cancel-btn", "Cancel", p)
                .on_click(cx.listener(|this, _, w, cx| this.dismiss_settings(w, cx))),
        );
        match &r.state {
            Impact::Loading => panel = panel.child("Checking account usage…"),
            Impact::Error(e) => panel = panel.child(e.clone()),
            Impact::Ready(impact) if !impact.referencing_threads.is_empty() => {
                panel = panel.child("Remove these threads before deleting the account.");
                for t in &impact.referencing_threads {
                    let id = t.thread_id.clone();
                    let label = format!(
                        "{} / {} / {} · {}",
                        t.project_name,
                        t.workspace_name,
                        t.title,
                        t.status.as_str()
                    );
                    panel = panel.child(
                        div()
                            .id(format!("provider-remove-thread-{id}"))
                            .aria_label(label.clone())
                            .test_support()
                            .cursor_pointer()
                            .text_color(p.running_fg)
                            .hover(|s| s.underline())
                            .child(label)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.close_settings(w, cx);
                                this.jump_thread(&id, None, cx);
                                cx.notify()
                            })),
                    );
                }
            }
            Impact::Ready(impact) => {
                let text = impact.retained_home.as_ref().map_or_else(
                    || {
                        "Remove this account? Host CLI login files will remain untouched."
                            .to_owned()
                    },
                    |home| {
                        format!("Remove this account? Credentials will remain on disk at {home}.")
                    },
                );
                panel = panel.aria_label(text.clone()).child(text);
                if r.error.is_none() {
                    actions = actions.child(
                        button(
                            "provider-remove-confirm-btn",
                            if r.removing {
                                "Removing…"
                            } else {
                                "Remove Account"
                            },
                            p,
                        )
                        .bg(p.error_bg)
                        .text_color(p.error_fg)
                        .on_click(cx.listener(|this, _, _, cx| this.remove_account(cx))),
                    );
                }
            }
        }
        if let Some(e) = &r.error {
            panel = panel.child(
                div()
                    .id("provider-remove-error")
                    .test_support()
                    .aria_label(e.clone())
                    .text_color(p.error_fg)
                    .child(e.clone()),
            );
        }
        if r.error.is_some() || matches!(r.state, Impact::Error(_)) {
            let id = r.instance_id.clone();
            actions = actions.child(
                button("provider-remove-recheck-btn", "Re-check impact", p).on_click(
                    cx.listener(move |this, _, _, cx| this.review_removal(id.clone(), cx)),
                ),
            );
        }
        panel.child(actions).into_any_element()
    }
}
