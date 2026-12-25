//! Edits account eligibility without replacing unrelated provider settings.

use super::*;

impl WorkbenchView {
    fn toggle_worker(&mut self, id: &ProviderInstanceId, cx: &mut Context<Self>) {
        if matches!(
            self.settings.worker_updates.get(id),
            Some(WorkerUpdate::Saving(_))
        ) {
            return;
        }
        let Some(inst) = self
            .daemon
            .status()
            .catalog
            .as_ref()
            .and_then(|c| c.provider(id))
        else {
            return;
        };
        let mut settings = inst.settings.clone();
        settings.worker_access = toggled(settings.worker_access);
        let params = ProviderUpdateInstanceParams {
            instance_id: id.clone(),
            expected_revision: inst.revision,
            settings,
        };
        let Some((op, rx)) = self.daemon.request(Operation::Write, move |h| async move {
            h.provider_update_instance(&params).await
        }) else {
            return;
        };
        let scope = self.daemon.scope();
        self.settings
            .worker_updates
            .insert(id.clone(), WorkerUpdate::Saving(op));
        let id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                let updates = &mut v.settings.worker_updates;
                if !matches!(updates.get(&id), Some(WorkerUpdate::Saving(ticket)) if *ticket == op)
                {
                    return;
                }
                updates.remove(&id);
                let error = match result {
                    _ if scope != v.daemon.scope() => {
                        Some("Connection changed. Check the setting before retrying.".into())
                    }
                    Ok(Ok(instance)) => {
                        v.daemon.accept_provider(instance);
                        None
                    }
                    Ok(Err(e)) => Some(if let Some(current) = conflict(&e) {
                        v.daemon.accept_provider(current.clone());
                        "Account changed elsewhere. Check the setting and toggle again.".into()
                    } else {
                        e.to_string()
                    }),
                    Err(_) => Some("Worker update interrupted".into()),
                };
                if let Some(error) = error {
                    updates.insert(id, WorkerUpdate::Failed(error));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows protection policies for every configured driver, including disabled accounts.
    pub(super) fn worker_settings(
        &self,
        instances: &[ProviderInstance],
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if instances.is_empty() {
            return card(p)
                .child("Add a provider to assign work to agents.")
                .child(
                    button("workers-open-providers-btn", "Open Providers", p)
                        .on_click(cx.listener(|this, _, w, cx| this.manage_providers(w, cx))),
                )
                .into_any_element();
        }
        let mut list = v_flex().w_full().gap_3();
        for d in driver_descriptors() {
            let accounts = group(instances, d.kind);
            if accounts.is_empty() {
                continue;
            }
            let count = accounts
                .iter()
                .filter(|i| i.settings.worker_access == WorkerAccess::Enabled)
                .count();
            let notes = d.worker_protection;
            let mut panel = card(p)
                .id(format!("worker-group-{}", d.kind))
                .test_support()
                .aria_label(format!(
                    "{} · {} · {}",
                    d.display_name, notes.read_only, notes.read_write
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .child(div().font_semibold().child(d.display_name))
                        .child(pill(format!("{count} of {} enabled", accounts.len()), p)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.fg_2)
                        .child(format!("Read-only · {}", notes.read_only)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.fg_2)
                        .child(format!("Read-write · {}", notes.read_write)),
                );
            for inst in accounts {
                let state = self.settings.worker_updates.get(&inst.id);
                let busy =
                    !self.daemon.status().synced || matches!(state, Some(WorkerUpdate::Saving(_)));
                let id = inst.id.clone();
                panel = panel.child(
                    h_flex()
                        .gap_2()
                        .border_t_1()
                        .border_color(p.border)
                        .pt_2()
                        .child(div().min_w_0().flex_1().child(inst.settings.label.clone()))
                        .child(pill(isolation(inst), p))
                        .child(
                            worker_toggle(
                                format!("worker-access-toggle-{id}"),
                                inst.settings.worker_access,
                                busy,
                                p,
                            )
                            .when(!busy, |el| {
                                el.on_click(
                                    cx.listener(move |this, _, _, cx| this.toggle_worker(&id, cx)),
                                )
                            })
                            .a11y_disabled(busy),
                        ),
                );
                if let Some(WorkerUpdate::Failed(message)) = state {
                    panel = panel.child(
                        div()
                            .id(format!("worker-error-{}", inst.id))
                            .test_support()
                            .aria_label(message.clone())
                            .text_color(p.error_fg)
                            .child(message.clone()),
                    );
                }
            }
            list = list.child(panel);
        }
        list.into_any_element()
    }
}
