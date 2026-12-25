//! Owns stable account inputs and revision-checked creation and editing.

use super::*;
use gpui_kit::{
    AppContext as _, Entity, Subscription,
    component::input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use harn_protocol::{
    HomeIsolation, ProviderAddInstanceParams, ProviderSettings, SystemPromptSupport,
};

struct Fields {
    label: Entity<InputState>,
    prompt: Entity<TextareaState>,
    worker_access: WorkerAccess,
    saving: Option<DaemonOpId>,
    error: Option<String>,
    _subscriptions: [Subscription; 2],
}

/// Retains the selected driver and customized settings across tab changes.
pub(in crate::workbench::settings) struct AddProviderDraft {
    kind: DriverKind,
    isolation: HomeIsolation,
    label_edited: bool,
    fields: Fields,
}

/// Keeps a stable baseline until the user explicitly resolves a conflict.
pub(in crate::workbench::settings) struct ProviderEditor {
    baseline: ProviderInstance,
    fields: Fields,
    conflict: Option<ProviderInstance>,
}

impl Fields {
    fn new(settings: &ProviderSettings, w: &mut Window, cx: &mut Context<WorkbenchView>) -> Self {
        let label = cx.new(|cx| InputState::new(w, cx).default_value(settings.label.clone()));
        let prompt = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(4)
                .default_value(settings.system_prompt.clone().unwrap_or_default())
        });
        let subscriptions = [
            cx.subscribe(&label, |view, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    if let ProvidersView::Add(add) = &mut view.settings.providers {
                        add.label_edited = true;
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&prompt, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        Self {
            label,
            prompt,
            worker_access: settings.worker_access,
            saving: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn settings(&self, kind: DriverKind, cx: &App) -> ProviderSettings {
        let prompt = self.prompt.read(cx).value();
        let prompt = prompt.trim();
        ProviderSettings {
            label: self.label.read(cx).value().trim().into(),
            system_prompt: (!prompt.is_empty()
                && driver_descriptor(kind).system_prompt != SystemPromptSupport::Unsupported)
                .then(|| prompt.to_owned()),
            worker_access: self.worker_access,
        }
    }
}

impl ProvidersView {
    fn fields_mut(&mut self) -> Option<&mut Fields> {
        match self {
            Self::List => None,
            Self::Add(a) => Some(&mut a.fields),
            Self::Edit(e) => Some(&mut e.fields),
        }
    }
}

fn host_taken(instances: &[ProviderInstance], kind: DriverKind) -> bool {
    instances
        .iter()
        .any(|i| i.driver_kind == kind && matches!(i.isolation, ProviderIsolation::HostDefault))
}

fn defaults(instances: &[ProviderInstance], kind: DriverKind) -> (String, HomeIsolation) {
    let name = driver_descriptor(kind).display_name;
    let mut label = name.clone();
    let mut n = 1;
    while instances
        .iter()
        .any(|i| i.driver_kind == kind && i.settings.label.eq_ignore_ascii_case(&label))
    {
        n += 1;
        label = format!("{name} #{n}");
    }
    (
        label,
        if host_taken(instances, kind) {
            HomeIsolation::Managed
        } else {
            HomeIsolation::HostDefault
        },
    )
}

impl WorkbenchView {
    /// Opens creation directly from setup, account management or a blocked composer.
    pub(in crate::workbench) fn open_add_provider(
        &mut self,
        kind: Option<DriverKind>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daemon.status().synced {
            return;
        }
        self.manage_providers(w, cx);
        if self.settings.tab != Some(Tab::Providers) {
            return;
        }
        let Some(c) = self.daemon.status().catalog.as_ref() else {
            return;
        };
        let kind = kind.unwrap_or_else(|| driver_descriptors()[0].kind);
        let (label, isolation) = defaults(&c.provider_instances, kind);
        let settings = ProviderSettings {
            label,
            system_prompt: None,
            worker_access: WorkerAccess::default(),
        };
        self.settings.providers = ProvidersView::Add(AddProviderDraft {
            kind,
            isolation,
            label_edited: false,
            fields: Fields::new(&settings, w, cx),
        });
        self.settings.remove_review = None;
        cx.notify();
    }

    /// Preserves a customized label when selecting a different runtime.
    pub(in crate::workbench) fn select_driver(
        &mut self,
        kind: DriverKind,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ProvidersView::Add(a) = &mut self.settings.providers else {
            return;
        };
        if a.fields.saving.is_some() || kind == a.kind {
            return;
        }
        let Some(c) = self.daemon.status().catalog.as_ref() else {
            return;
        };
        let (label, isolation) = defaults(&c.provider_instances, kind);
        a.kind = kind;
        a.isolation = isolation;
        a.fields.error = None;
        if !a.label_edited {
            a.fields.label.update(cx, |s, cx| s.set_value(label, w, cx));
        }
        cx.notify();
    }

    /// Begins editing the precise revision displayed on the selected card.
    pub(super) fn edit_provider(
        &mut self,
        baseline: ProviderInstance,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.providers = ProvidersView::Edit(Box::new(ProviderEditor {
            fields: Fields::new(&baseline.settings, w, cx),
            baseline,
            conflict: None,
        }));
        self.settings.remove_review = None;
        cx.notify();
    }

    fn reload_provider(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let ProvidersView::Edit(e) = &mut self.settings.providers else {
            return;
        };
        if e.fields.saving.is_some() {
            return;
        }
        let Some(current) = e.conflict.take() else {
            return;
        };
        e.fields.label.update(cx, |s, cx| {
            s.set_value(current.settings.label.clone(), w, cx)
        });
        e.fields.prompt.update(cx, |s, cx| {
            s.set_value(
                current.settings.system_prompt.clone().unwrap_or_default(),
                w,
                cx,
            )
        });
        e.fields.worker_access = current.settings.worker_access;
        e.fields.error = None;
        e.baseline = current;
        cx.notify();
    }

    fn save_provider(&mut self, cx: &mut Context<Self>) {
        if self
            .settings
            .providers
            .fields_mut()
            .is_none_or(|f| f.saving.is_some())
        {
            return;
        }
        let add = matches!(self.settings.providers, ProvidersView::Add(_));
        let request = match &self.settings.providers {
            ProvidersView::List => return,
            ProvidersView::Add(a) => {
                let params = ProviderAddInstanceParams {
                    driver_kind: a.kind,
                    isolation: a.isolation.clone(),
                    settings: a.fields.settings(a.kind, cx),
                };
                self.daemon.request(Operation::Write, move |h| async move {
                    h.provider_add_instance(&params).await
                })
            }
            ProvidersView::Edit(e) => {
                let target = e.conflict.as_ref().unwrap_or(&e.baseline);
                let params = ProviderUpdateInstanceParams {
                    instance_id: target.id.clone(),
                    expected_revision: target.revision,
                    settings: e.fields.settings(target.driver_kind, cx),
                };
                self.daemon.request(Operation::Write, move |h| async move {
                    h.provider_update_instance(&params).await
                })
            }
        };
        let Some((ticket, rx)) = request else { return };
        let Some(f) = self.settings.providers.fields_mut() else {
            return;
        };
        f.saving = Some(ticket);
        f.error = None;
        let scope = self.daemon.scope();
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                let current = scope == v.daemon.scope() && v.daemon.status().synced;
                if current && let Ok(Ok(instance)) = &result {
                    if add {
                        v.daemon.provider_added(instance.clone(), cx);
                    } else {
                        v.daemon.accept_provider(instance.clone());
                    }
                }
                cx.notify();
                let Some(f) = v
                    .settings
                    .providers
                    .fields_mut()
                    .filter(|f| f.saving == Some(ticket))
                else {
                    return;
                };
                f.saving = None;
                if !current {
                    f.error = Some("Connection changed. Check the account before retrying.".into());
                    return;
                }
                match result {
                    Ok(Ok(inst)) => {
                        v.settings.highlight = Some(inst.id);
                        v.settings.providers = ProvidersView::List;
                    }
                    Ok(Err(err)) => {
                        if let Some(latest) = conflict(&err)
                            && let ProvidersView::Edit(e) = &mut v.settings.providers
                        {
                            e.conflict = Some(latest.clone());
                            v.daemon.accept_provider(latest.clone());
                        } else if let Some(f) = v.settings.providers.fields_mut() {
                            f.error = Some(err.to_string())
                        }
                    }
                    Err(_) => {
                        f.error =
                            Some("Save interrupted. Check the account before retrying.".into())
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Keeps submit and cancel actions outside the scrollable fields.
    pub(super) fn provider_form(
        &self,
        instances: &[ProviderInstance],
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (kind, fields, add, edit) = match &self.settings.providers {
            ProvidersView::List => unreachable!("the list renders account cards"),
            ProvidersView::Add(a) => (a.kind, &a.fields, Some(a), None),
            ProvidersView::Edit(e) => (e.baseline.driver_kind, &e.fields, None, Some(e.as_ref())),
        };
        let d = driver_descriptor(kind);
        let settings = fields.settings(kind, cx);
        let busy = fields.saving.is_some();
        let taken = host_taken(instances, kind);
        let conflict = edit.and_then(|e| e.conflict.as_ref());
        let live = edit.and_then(|e| instances.iter().find(|i| i.id == e.baseline.id));
        let invalid = if settings.label.is_empty() {
            Some("Enter an account label.")
        } else if instances.iter().any(|i| {
            i.driver_kind == kind
                && edit.is_none_or(|e| i.id != e.baseline.id)
                && i.settings.label.eq_ignore_ascii_case(&settings.label)
        }) {
            Some("This driver already has an account with that label.")
        } else if taken && add.is_some_and(|a| a.isolation == HomeIsolation::HostDefault) {
            Some("Host default is already in use. Choose a separate account.")
        } else if edit.is_some() && live.is_none() {
            Some("This account was removed. Your unsaved changes are still shown.")
        } else if !self.daemon.status().synced {
            Some("Connect to harnd to save changes.")
        } else {
            None
        };
        let can_save = !busy && invalid.is_none();
        let dirty = edit.is_none_or(|e| e.baseline.settings != settings);
        let save = can_save && dirty && conflict.is_none();
        let prefix = if add.is_some() {
            "provider-add"
        } else {
            "provider-edit"
        };
        let mut form = v_flex().gap_3().p_5().w_full().child(
            h_flex()
                .gap_2()
                .child(
                    button(format!("{prefix}-back-btn"), "Back", p)
                        .on_click(cx.listener(|this, _, w, cx| this.dismiss_settings(w, cx))),
                )
                .child(div().flex_1().font_semibold().child(if add.is_some() {
                    format!("Add {} account", d.display_name)
                } else {
                    format!("Edit {} account", d.display_name)
                }))
                .when(add.is_some(), |el| {
                    el.child(
                        button("provider-refresh-detection", "Refresh Detection", p)
                            .bg(p.elevated_2)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.daemon.load_driver_discovery(true, cx);
                                cx.notify()
                            })),
                    )
                }),
        );
        if let Some(latest) = conflict {
            let text = format!(
                "This account changed elsewhere to “{}” · rev {}. Your draft is still here.",
                latest.settings.label, latest.revision
            );
            form = form.child(
                card(p)
                    .id("provider-edit-conflict")
                    .aria_label(text.clone())
                    .test_support()
                    .bg(p.decision_bg)
                    .text_color(p.decision_fg)
                    .child(text)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                button("provider-edit-reload-btn", "Reload latest", p)
                                    .bg(p.elevated)
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.reload_provider(w, cx)),
                                    ),
                            )
                            .child(
                                button("provider-edit-overwrite-btn", "Overwrite latest", p)
                                    .bg(p.elevated)
                                    .when(can_save, |el| {
                                        el.on_click(
                                            cx.listener(|this, _, _, cx| this.save_provider(cx)),
                                        )
                                    })
                                    .a11y_disabled(!can_save),
                            ),
                    ),
            );
        }
        if add.is_some() {
            form = form.child(
                v_flex()
                    .rounded_lg()
                    .bg(p.elevated)
                    .border_1()
                    .border_color(p.border)
                    .children(
                        driver_descriptors()
                            .into_iter()
                            .map(|driver| self.driver_row(driver, Detection::Picker(kind), p, cx)),
                    ),
            );
        }
        form = form.child(
            v_flex().gap_1().child("Account label").child(
                div()
                    .id(format!("{prefix}-label"))
                    .aria_label(fields.label.read(cx).value())
                    .test_support()
                    .child(
                        Input::new(&fields.label)
                            .aria_label("Account label")
                            .disabled(busy),
                    ),
            ),
        );
        if let Some(a) = add {
            let mut choices = h_flex().gap_2().flex_wrap();
            for (id, label, mode) in [
                (
                    "provider-add-host",
                    "Host default",
                    HomeIsolation::HostDefault,
                ),
                (
                    "provider-add-managed",
                    "Separate isolated account",
                    HomeIsolation::Managed,
                ),
            ] {
                let disabled = busy || (taken && mode == HomeIsolation::HostDefault);
                let selected = mode == a.isolation;
                choices = choices.child(
                    h_flex()
                        .id(id)
                        .test_support()
                        .aria_label(label)
                        .aria_selected(selected)
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected { p.fg } else { p.border })
                        .bg(if selected { p.active } else { p.elevated })
                        .when(disabled, |el| el.opacity(0.5))
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let ProvidersView::Add(a) = &mut this.settings.providers {
                                        a.isolation = mode.clone();
                                        cx.notify()
                                    }
                                }))
                        })
                        .child(label)
                        .a11y_disabled(disabled),
                );
            }
            form = form.child(v_flex().gap_1().child("Isolation").child(choices).when(
                taken,
                |el| {
                    el.child(
                        div()
                            .text_color(p.fg_muted)
                            .text_size(px(12.))
                            .child("Another account already uses the host login."),
                    )
                },
            ));
        }
        if d.system_prompt != SystemPromptSupport::Unsupported {
            let prompt = fields.prompt.clone();
            form =
                form.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .child("Additional system instructions")
                                .child(
                                    button(format!("{prefix}-clear"), "Clear instructions", p)
                                        .when(!busy, |el| {
                                            el.on_click(cx.listener(move |_, _, w, cx| {
                                                prompt.update(cx, |s, cx| s.set_value("", w, cx));
                                                cx.notify()
                                            }))
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id(format!("{prefix}-prompt"))
                                .test_support()
                                .aria_label(fields.prompt.read(cx).value())
                                .child(Textarea::new(&fields.prompt).w_full().disabled(busy)),
                        )
                        .child(
                            div()
                                .text_color(p.fg_muted)
                                .text_size(px(12.))
                                .child("Changes apply on the next turn."),
                        ),
                );
            if let Some(e) = edit
                && let ProbeState::Ready(h) = self.daemon.account_probe(live.unwrap_or(&e.baseline))
                && matches!(
                    h.health,
                    ProviderHealthStatus::Healthy {
                        supports_system_prompt_append: Some(false),
                        ..
                    }
                )
            {
                form = form.child(
                    div()
                        .id("provider-edit-prompt-unsupported")
                        .test_support()
                        .text_color(p.decision_fg)
                        .child("The installed CLI does not support additional instructions."),
                );
            }
        }
        form = form.child(
            h_flex().gap_2().child("Allow as worker").child(
                worker_toggle(
                    format!("{prefix}-worker-toggle"),
                    fields.worker_access,
                    busy,
                    p,
                )
                .when(!busy, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        if let Some(f) = this.settings.providers.fields_mut() {
                            f.worker_access = toggled(f.worker_access);
                            cx.notify()
                        }
                    }))
                })
                .a11y_disabled(busy),
            ),
        );
        let (id, label) = if add.is_some() {
            ("provider-add-submit-btn", "Add Account")
        } else {
            ("provider-edit-save-btn", "Save Changes")
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id(prefix)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(form),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(p.border)
                    .px_5()
                    .py_3()
                    .gap_2()
                    .when_some(invalid.or(fields.error.as_deref()), |el, msg| {
                        el.child(
                            div()
                                .id("provider-form-error")
                                .test_support()
                                .aria_label(msg.to_owned())
                                .max_h(px(68.))
                                .overflow_y_scroll()
                                .text_color(p.error_fg)
                                .child(msg.to_owned()),
                        )
                    })
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                button(format!("{prefix}-cancel-btn"), "Cancel", p).on_click(
                                    cx.listener(|this, _, w, cx| this.dismiss_settings(w, cx)),
                                ),
                            )
                            .child(
                                button(id, if busy { "Saving…" } else { label }, p)
                                    .bg(p.ink_bg)
                                    .text_color(p.ink_fg)
                                    .when(!save, |el| el.opacity(0.45))
                                    .when(save, |el| {
                                        el.on_click(
                                            cx.listener(|this, _, _, cx| this.save_provider(cx)),
                                        )
                                    })
                                    .a11y_disabled(!save),
                            ),
                    ),
            )
            .into_any_element()
    }
}
