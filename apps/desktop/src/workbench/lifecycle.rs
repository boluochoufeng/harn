//! Coordinates window-owned dialogs, typed daemon requests and guarded navigation.

mod commands;
mod create;
mod project;
mod remove;

use super::{WorkbenchContent, WorkbenchView};
use crate::catalog::RemovalTarget;
use crate::daemon::{Operation, SessionGen};
use crate::ui::HarnPalette;
use commands::{Palette, PaletteCommand};
use create::Create;
use gpui_kit::component::{
    Disableable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogEntrance,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, WeakEntity, Window, div, px,
};
use harn_client::{ClientError, ClientHandle};
use harn_protocol::{ProjectId, WorkspaceId};
use project::ProjectForm;
use remove::Removal;
use std::cell::Cell;
use tokio::sync::oneshot;

enum Form {
    Palette(Palette),
    Add(ProjectForm),
    Create(Create),
    Remove(Removal),
}

/// Owns input and request state across dialog layer rebuilds.
pub(super) struct Modal {
    owner: WeakEntity<WorkbenchView>,
    session: SessionGen,
    form: Form,
    cancel: FocusHandle,
    confirm: FocusHandle,
    error: Option<String>,
    task: Option<Task<()>>,
    submitting: bool,
    destination: Option<WorkspaceId>,
    subscriptions: Vec<Subscription>,
}

impl WorkbenchView {
    /// Excludes modal and composition interactions from navigation.
    pub(super) fn can_navigate(&self, window: &mut Window, cx: &mut App) -> bool {
        self.modal.is_none()
            && !self.batch_visible()
            && matches!(self.content, WorkbenchContent::Live { .. })
            && !crate::ui::composing(window, cx)
    }

    fn restore_dialog_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // If the opener was a transient menu, focus can still point into the closing dialog.
        if !window.has_active_dialog(cx) && !self.root_focus.contains_focused(window, cx) {
            self.focus_active_center(window, cx);
        }
    }

    fn present(
        &mut self,
        form: Form,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity();
        let alert = matches!(form, Form::Remove(_));
        let session = self.daemon.status().session;
        let modal = cx.new(|cx| {
            let sub = cx.observe_in(&owner, window, |this: &mut Modal, owner, window, cx| {
                this.refresh(&owner, window, cx)
            });
            let mut modal = Modal {
                owner: owner.downgrade(),
                session,
                form,
                cancel: cx.focus_handle().tab_stop(true),
                confirm: cx.focus_handle().tab_stop(true),
                error: None,
                task: None,
                submitting: false,
                destination: None,
                subscriptions: vec![sub],
            };
            modal.watch_inputs(window, cx);
            modal
        });
        let first = Cell::new(true);
        let content = modal.clone();
        let init = move |window: &mut Window, cx: &mut App| {
            if first.replace(false) {
                let modal = content.read(cx);
                match &modal.form {
                    Form::Palette(p) => p.state.focus_handle(cx),
                    Form::Add(p) => p.path.focus_handle(cx),
                    Form::Create(c) => c.name.focus_handle(cx),
                    Form::Remove(_) => modal.cancel.clone(),
                }
                .focus(window, cx);
            }
            content.clone()
        };
        let identity = modal.entity_id();
        let weak = cx.weak_entity();
        let close = move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |view, cx| {
                if view
                    .modal
                    .as_ref()
                    .is_some_and(|(_, m)| m.entity_id() == identity)
                {
                    view.modal = None;
                    view.restore_dialog_focus(window, cx);
                    cx.notify();
                }
            });
        };
        let id = if alert {
            let footer = FormFooter::new(&modal, cx);
            window.open_alert_dialog(cx, move |dialog, window, cx| {
                dialog
                    .title(title)
                    .width(px(530.))
                    .centered()
                    .entrance(DialogEntrance::None)
                    .on_ok(|_, _, _| false)
                    .on_close(close.clone())
                    .child(init(window, cx))
                    .footer(footer.clone())
            })
        } else {
            let footer = (!matches!(modal.read(cx).form, Form::Palette(_)))
                .then(|| FormFooter::new(&modal, cx));
            window.open_dialog(cx, move |dialog, window, cx| {
                let content = init(window, cx);
                let width = match &content.read(cx).form {
                    Form::Add(p) => p.dialog_width(),
                    _ => px(560.),
                };
                dialog
                    .title(title)
                    .width(width)
                    .centered()
                    .entrance(DialogEntrance::None)
                    .on_ok(|_, _, _| false)
                    .on_close(close.clone())
                    .child(content)
                    .when_some(footer.clone(), |dialog, footer| dialog.footer(footer))
            })
        };
        self.modal = Some((id, modal.clone()));
        if matches!(modal.read(cx).form, Form::Create(_)) {
            window.defer(cx, move |window, cx| {
                modal.update(cx, |this, cx| this.preflight(window, cx))
            });
        }
        cx.notify();
    }
}

fn field(placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

fn input(id: &'static str, state: &Entity<InputState>, busy: bool) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .w_full()
        .child(Input::new(state).disabled(busy))
}

fn optional(value: &Entity<InputState>, cx: &App) -> Option<String> {
    let text = value.read(cx).value();
    (!text.trim().is_empty()).then(|| text.trim().to_owned())
}

impl Modal {
    fn watch_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = match &self.form {
            Form::Add(p) => vec![
                p.path.clone(),
                p.filter.clone(),
                p.name.clone(),
                p.base_ref.clone(),
            ],
            Form::Create(c) => vec![c.name.clone(), c.branch.clone(), c.base.clone()],
            _ => return,
        };
        for input in inputs {
            self.subscriptions
                .push(cx.subscribe_in(&input, window, Self::handle_input));
        }
    }

    fn handle_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.submitting {
            return;
        }
        match event {
            InputEvent::Change => {
                self.error = None;
                match &mut self.form {
                    Form::Create(c) => {
                        c.conflict = None;
                        if *input == c.base {
                            self.schedule_preflight(window, cx);
                        }
                    }
                    Form::Add(p) if *input == p.path => {
                        self.task = None;
                        p.close_picker();
                    }
                    Form::Add(p) if *input == p.filter => p.prune_selection_for_filter(cx),
                    _ => {}
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } if !matches!(&self.form, Form::Add(p) if *input == p.filter) => {
                self.submit(window, cx)
            }
            _ => {}
        }
    }

    fn current(&self, cx: &Context<Self>) -> bool {
        self.owner.upgrade().is_some_and(|owner| {
            let view = owner.read(cx);
            view.modal
                .as_ref()
                .is_some_and(|(_, m)| m.entity_id() == cx.entity_id())
                && (matches!(self.form, Form::Palette(_))
                    || view.daemon.status().session == self.session)
        })
    }

    fn finish(&self, next: Option<PaletteCommand>, window: &mut Window, cx: &mut Context<Self>) {
        let identity = cx.entity_id();
        let _ = self.owner.update(cx, |view, cx| {
            if view
                .modal
                .as_ref()
                .is_some_and(|(_, m)| m.entity_id() == identity)
                && let Some((id, _)) = view.modal.take()
            {
                window.close_dialog_by_id(id, cx);
                if let Some(cmd) = next {
                    view.execute(cmd, window, cx);
                } else {
                    view.restore_dialog_focus(window, cx);
                }
                cx.notify();
            }
        });
    }

    fn refresh(
        &mut self,
        owner: &Entity<WorkbenchView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let status = owner.read(cx).daemon.status();
        if !self.current(cx) {
            self.finish(None, window, cx);
            return;
        }
        if let Some(id) = &self.destination
            && status.synced
        {
            self.finish(Some(PaletteCommand::Workspace(id.clone())), window, cx);
            return;
        }
        match &mut self.form {
            Form::Remove(r) => {
                if !r.refresh(status) {
                    self.finish(None, window, cx);
                    return;
                }
                if self.confirm.is_focused(window) && (self.submitting || !r.enabled(status)) {
                    self.cancel.focus(window, cx);
                }
            }
            Form::Create(c) if !c.valid(status) => self.finish(None, window, cx),
            _ => {}
        }
        cx.notify();
    }

    fn request<T: Send + 'static, F: Future<Output = Result<T, ClientError>> + Send + 'static>(
        &self,
        op: Operation,
        call: impl FnOnce(ClientHandle) -> F + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<Result<T, ClientError>>> {
        if !self.current(cx) {
            return None;
        }
        self.owner
            .update(cx, |view, cx| {
                let (_, rx) = view.daemon.request(op, call)?;
                cx.notify();
                Some(rx)
            })
            .ok()?
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting || !self.current(cx) || crate::ui::composing(window, cx) {
            return;
        }
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let status = owner.read(cx).daemon.status();
        if !status.synced {
            return;
        }
        let rx = match &self.form {
            Form::Add(p) => p.submit(self, cx),
            Form::Create(c) => c.submit(self, cx),
            Form::Remove(r) if r.enabled(status) => r.submit(self, cx),
            _ => None,
        };
        let Some(rx) = rx else { return };
        self.error = None;
        self.submitting = true;
        match &mut self.form {
            Form::Add(p) => p.close_picker(),
            Form::Remove(r) => r.submitted(),
            _ => {}
        }
        self.cancel.focus(window, cx);
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.current(cx) {
                    return;
                }
                let Some(owner) = this.owner.upgrade() else {
                    return;
                };
                let status = owner.read(cx).daemon.status();
                match result {
                    Ok(Some(id)) => {
                        this.destination = Some(id);
                        this.refresh(&owner, window, cx);
                    }
                    Ok(None) => this.finish(None, window, cx),
                    Err(err) => {
                        this.submitting = false;
                        this.error = Some(err.to_string());
                        if let Some(kind) = err.rpc_error().and_then(|e| e.kind()) {
                            match &mut this.form {
                                Form::Remove(r) => match r.failure(kind, status) {
                                    remove::Outcome::Dismiss => this.finish(None, window, cx),
                                    remove::Outcome::Reviewed => this.error = None,
                                    remove::Outcome::Other => {}
                                },
                                Form::Create(c) => {
                                    if c.failure(kind) {
                                        this.error = None;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

type Submission = Option<oneshot::Receiver<Result<Option<WorkspaceId>, ClientError>>>;

impl Render for Modal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let view = owner.read(cx);
        let status = view.daemon.status();
        let palette = HarnPalette::for_appearance(view.appearance);
        let body = match &mut self.form {
            Form::Palette(p) => return p.render(&owner, palette, window, cx),
            Form::Add(p) => p.render(self.submitting || !status.synced, palette, cx),
            Form::Create(c) => c.render(status, self.submitting, palette, cx),
            Form::Remove(r) => r.render(status, self.submitting, palette, cx),
        };
        v_flex()
            .id("lifecycle-form")
            .on_action(|_: &super::bindings::CloseWindow, window, _| window.remove_window())
            .test_support()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .text_sm()
            .child(body)
            .when(!status.synced, |el| {
                el.child("Synchronizing… Changes are paused.")
            })
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .id("form-error")
                        .aria_label(error.clone())
                        .test_support()
                        .text_color(palette.error_fg)
                        .child(error),
                )
            })
            .into_any_element()
    }
}

/// Keeps the actions outside the scrollable body while following the same review state.
struct FormFooter {
    modal: Entity<Modal>,
    _subscription: Subscription,
}

impl FormFooter {
    fn new(modal: &Entity<Modal>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            modal: modal.clone(),
            _subscription: cx.observe(modal, |_, _, cx| cx.notify()),
        })
    }
}

impl Render for FormFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let modal = self.modal.read(cx);
        let Some(owner) = modal.owner.upgrade() else {
            return div().into_any_element();
        };
        let status = owner.read(cx).daemon.status();
        let (label, enabled, revision) = match &modal.form {
            Form::Add(p) => ("Add project", p.ready(cx), None),
            Form::Create(c) => ("Create workspace", c.ready(cx), None),
            Form::Remove(r) => (r.label(), r.enabled(status), Some(r.revision())),
            Form::Palette(_) => unreachable!("the command palette owns its actions"),
        };
        h_flex()
            .on_action(|_: &super::bindings::CloseWindow, window, _| window.remove_window())
            .w_full()
            .justify_end()
            .gap_2()
            .child(
                Button::new("form-cancel")
                    .label("Cancel")
                    .track_focus(&modal.cancel)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.modal
                            .update(cx, |modal, cx| modal.finish(None, window, cx));
                    })),
            )
            .child(
                Button::new("form-confirm")
                    .label(if modal.submitting {
                        "Working…"
                    } else {
                        label
                    })
                    .track_focus(&modal.confirm)
                    .when(revision.is_some(), |b| b.danger())
                    .when(revision.is_none(), |b| b.primary())
                    .disabled(!enabled || modal.submitting || !status.synced)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.modal.update(cx, |modal, cx| {
                            if let Form::Remove(r) = &modal.form
                                && revision != Some(r.revision())
                            {
                                return;
                            }
                            modal.submit(window, cx);
                        });
                    })),
            )
            .into_any_element()
    }
}
