//! Hosts blocking questions with short-lived masked inputs and cancellable step navigation.

use super::*;
use crate::decision::{Session, ViewMode};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::input::InputContentType;
use harn_protocol::{QuestionAskedEvent, QuestionItem};
use std::{cell::Cell, rc::Rc, time::Duration};

/// Gives feedback on a single selection before revealing the next question.
const ADVANCE_DELAY: Duration = Duration::from_millis(150);
/// Explains why a paste was rejected before native single-line normalization.
const SINGLE_LINE: &str = "Secret answers support single-line input only";

fn constraint_hint(c: &harn_protocol::QuestionConstraint) -> String {
    use harn_protocol::QuestionConstraint::*;
    fn range<T: std::fmt::Display + PartialEq>(
        name: &str,
        min: &Option<T>,
        max: &Option<T>,
    ) -> String {
        match (min, max) {
            (Some(a), Some(b)) if a == b => format!("{name} · Exactly {a}"),
            (Some(a), Some(b)) => format!("{name} · {a}–{b}"),
            (Some(a), None) => format!("{name} · At least {a}"),
            (None, Some(b)) => format!("{name} · Up to {b}"),
            _ => name.to_owned(),
        }
    }
    match c {
        Text {
            min_length,
            max_length,
        } => range("Characters", min_length, max_length),
        Integer { min, max } => range("Whole number", min, max),
        Number { min, max } => range("Number", min, max),
        Selection {
            min_items,
            max_items,
        } => range("Selections", min_items, max_items),
        _ => "Unsupported constraint".to_owned(),
    }
}

struct Field {
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// Retains only the active questionnaire's input entities.
pub(super) struct Dock {
    session: Session,
    fields: Vec<Option<Field>>,
    moved: bool,
    cursor: usize,
    attempted: bool,
    rejected: Option<usize>,
    advance: Option<Task<()>>,
    blocked_press: Rc<Cell<bool>>,
}

impl Dock {
    /// Restores plain fields while creating fresh secret inputs.
    pub(super) fn new(
        session: Session,
        q: &QuestionAskedEvent,
        w: &mut Window,
        cx: &mut Context<WorkbenchView>,
    ) -> Self {
        let mut dock = Self {
            session,
            fields: Vec::new(),
            moved: false,
            cursor: 0,
            attempted: false,
            rejected: None,
            advance: None,
            blocked_press: Rc::default(),
        };
        dock.fields.resize_with(q.questions.len(), || None);
        dock.mount(q, w, cx);
        dock
    }

    /// Recreates discarded secret controls only after a failed submission.
    pub(super) fn mount(
        &mut self,
        q: &QuestionAskedEvent,
        w: &mut Window,
        cx: &mut Context<WorkbenchView>,
    ) {
        for (i, item) in q.questions.iter().enumerate() {
            if self.fields[i].is_some() || (!item.options.is_empty() && !item.allow_other) {
                continue;
            }
            let input = cx.new(|cx| {
                let mut state =
                    InputState::new(w, cx)
                        .masked(item.is_secret)
                        .placeholder(if item.is_secret {
                            "Secret answer"
                        } else {
                            "Your answer"
                        });
                state.set_clean_on_escape(false);
                state
            });
            if !item.is_secret {
                let text = std::mem::take(&mut self.session.answers[i].text);
                input.update(cx, |s, cx| s.set_value(text, w, cx));
            }
            let sub = cx.subscribe(&input, move |v, entity, event, cx| {
                if let Some(d) = v.dock_mut()
                    && d.fields
                        .get(i)
                        .and_then(Option::as_ref)
                        .is_some_and(|field| field.input == entity)
                    && matches!(event, InputEvent::Change | InputEvent::Focus)
                {
                    d.session.active_index = i;
                    d.advance = None;
                    if matches!(event, InputEvent::Change) {
                        d.rejected = None;
                    }
                    cx.notify();
                }
            });
            self.fields[i] = Some(Field {
                input,
                _subscription: sub,
            });
        }
    }

    /// Moves only non-secret answers into the draft book.
    pub(super) fn leave(mut self, q: &QuestionAskedEvent, cx: &App) -> Session {
        for (i, item) in q.questions.iter().enumerate() {
            if !item.is_secret
                && let Some(field) = &self.fields[i]
            {
                self.session.answers[i].text = field.input.read(cx).value().to_string();
            }
        }
        self.session
    }

    /// Clears masked values and undo history before releasing their input entities.
    pub(super) fn release_secrets(&mut self, items: &[QuestionItem], w: &mut Window, cx: &mut App) {
        // The window retains an unmounted input until its next focus lookup.
        let _ = w.focused_input(cx);
        self.advance = None;
        self.rejected = None;
        for (i, item) in items.iter().enumerate() {
            if item.is_secret {
                if let Some(field) = self.fields[i].take() {
                    field.input.update(cx, |s, cx| s.set_value("", w, cx));
                }
                self.session.answers[i] = Default::default();
            }
        }
    }

    fn values(&self, cx: &App) -> Vec<SharedString> {
        self.fields
            .iter()
            .map(|field| {
                field
                    .as_ref()
                    .map(|f| f.input.read(cx).value())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn show(&mut self, index: usize) {
        self.advance = None;
        self.moved = false;
        self.cursor = 0;
        self.session.active_index = index;
    }

    pub(super) fn focused(&self, w: &Window, cx: &App) -> bool {
        self.fields
            .iter()
            .flatten()
            .any(|f| f.input.focus_handle(cx).is_focused(w))
    }
}

#[derive(Clone, Copy)]
enum Action {
    Show(usize),
    Layout,
    Collapse,
    Select(usize, usize),
    Submit,
}

impl WorkbenchView {
    fn dock_mut(&mut self) -> Option<&mut Dock> {
        match &mut self.mounted_mut()?.surface {
            Surface::Question(dock) => Some(dock),
            _ => None,
        }
    }

    fn dock(&self) -> Option<(&Mounted, &Dock, &QuestionAskedEvent)> {
        let m = self.mounted()?;
        let (Surface::Question(dock), EventPayload::QuestionAsked(q)) =
            (&m.surface, &m.event.payload)
        else {
            return None;
        };
        Some((m, dock, q))
    }

    /// Withdraws text focus before collapsing the form or arming cancellation.
    pub(in crate::workbench) fn escape_question(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((m, dock, _)) = self.dock() else {
            return false;
        };
        if dock.focused(w, cx) {
            self.focus_active_center(w, cx);
        } else if !dock.session.collapsed {
            self.question_action(&m.key.clone(), Action::Collapse, w, cx);
        } else {
            return false;
        }
        true
    }

    /// Handles question keys only inside their own scope and outside composition.
    pub(in crate::workbench) fn question_key(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((m, dock, q)) = self.dock() else {
            return false;
        };
        if self.review_owns_keys()
            || self.settings_open()
            || self.modal.is_some()
            || w.has_active_dialog(cx)
            || self.editing_queue()
            || crate::ui::composing(w, cx)
            || dock.session.collapsed
            || self.submitting(&m.key)
            || self.sidebar_focus.contains_focused(w, cx)
            || (w.focused(cx).is_some() && !self.root_focus.contains_focused(w, cx))
            || (w.has_focused_input(cx) && !dock.focused(w, cx))
        {
            return false;
        }
        let id = m.key.clone();
        let i = dock.session.active_index;
        let Some(item) = q.questions.get(i) else {
            return false;
        };
        let count = item.options.len() + usize::from(item.allow_other && !item.options.is_empty());
        let action = match key {
            "submit" => Action::Submit,
            "enter" if count > 0 && !dock.focused(w, cx) && dock.cursor < count && dock.moved => {
                Action::Select(i, dock.cursor)
            }
            "enter" if dock.session.view_mode == ViewMode::Step && i + 1 < q.questions.len() => {
                Action::Show(i + 1)
            }
            "enter" => return true,
            _ if dock.focused(w, cx) => return false,
            "left" if i > 0 => Action::Show(i - 1),
            "right" if i + 1 < q.questions.len() => Action::Show(i + 1),
            "up" | "down" if count > 0 => {
                let cursor = if key == "up" {
                    (dock.cursor + count - 1) % count
                } else {
                    (dock.cursor + 1) % count
                };
                if let Some(d) = self.dock_mut() {
                    d.moved = true;
                    d.cursor = cursor;
                    d.advance = None;
                }
                cx.notify();
                return true;
            }
            _ => {
                let Some(index) = key
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .filter(|n| *n < count)
                else {
                    return false;
                };
                Action::Select(i, index)
            }
        };
        self.question_action(&id, action, w, cx);
        true
    }

    fn question_action(
        &mut self,
        key: &Key,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.submitting(key)
            || crate::ui::composing(w, cx)
            || !selected(self.daemon.status()).is_some_and(|(current, _)| current == *key)
        {
            return;
        }
        let Some(m) = self.mounted_mut().filter(|m| m.key == *key) else {
            return;
        };
        let (Surface::Question(d), EventPayload::QuestionAsked(q)) =
            (&mut m.surface, &m.event.payload)
        else {
            return;
        };
        let items = &q.questions;
        d.advance = None;
        match action {
            Action::Show(i) => {
                if i >= items.len() {
                    return;
                }
                d.show(i);
                self.focus_active_center(w, cx);
            }
            Action::Layout => {
                d.session.view_mode = match d.session.view_mode {
                    ViewMode::All => ViewMode::Step,
                    ViewMode::Step => ViewMode::All,
                };
                self.focus_active_center(w, cx);
            }
            Action::Collapse => {
                d.session.collapsed = !d.session.collapsed;
                self.focus_active_center(w, cx);
            }
            Action::Select(i, option) => {
                let Some(item) = items.get(i) else { return };
                d.show(i);
                d.cursor = option;
                d.session.answers[i].choose(item, option);
                if option == item.options.len()
                    && d.session.answers[i].other
                    && let Some(field) = &d.fields[i]
                {
                    w.focus(&field.input.focus_handle(cx), cx);
                } else {
                    if !item.allow_multiple
                        && d.session.view_mode == ViewMode::Step
                        && i + 1 < items.len()
                        && option < item.options.len()
                    {
                        let key = key.clone();
                        d.advance = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(ADVANCE_DELAY).await;
                            let _ = this.update(cx, |v, cx| {
                                if selected(v.daemon.status()).is_some_and(|(k, _)| k == key)
                                    && let Some(d) = v.dock_mut()
                                    && d.session.active_index == i
                                    && !d.session.collapsed
                                    && d.session.view_mode == ViewMode::Step
                                {
                                    d.show(i + 1);
                                    cx.notify();
                                }
                            });
                        }));
                    }
                    self.focus_active_center(w, cx);
                }
            }
            Action::Submit => {
                let text = d.values(cx);
                let report = decision::validate(items, &d.session, |i| text[i].as_ref());
                if !report.valid() {
                    d.attempted = true;
                    if let Some(i) = report.errors.iter().position(Option::is_some) {
                        d.show(i);
                        d.session.view_mode = ViewMode::Step;
                    }
                    self.focus_active_center(w, cx);
                } else {
                    let answers =
                        decision::build_answer_payload(items, &d.session, |i| text[i].as_ref());
                    self.focus_active_center(w, cx);
                    self.respond(
                        key.clone(),
                        Response::Question(ThreadAnswerQuestionParams {
                            thread_id: key.thread.clone(),
                            approval_id: key.approval.clone(),
                            answers,
                        }),
                        w,
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    /// Presents a bounded form in place of the shared composer.
    pub(in crate::workbench) fn question_dock(
        &self,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (m, d, q) = self.dock()?;
        let WorkbenchContent::Live { editor, .. } = &self.content else {
            return None;
        };
        let items = &q.questions;
        let text = d.values(cx);
        let report = decision::validate(items, &d.session, |i| text[i].as_ref());
        let count = report.answered.iter().filter(|v| **v).count();
        let s = &d.session;
        let busy = self.submitting(&m.key);
        let running = !editor.stopping(&m.key.thread, &m.key.turn);
        let control = |id: String, label: String, action: Action| {
            let key = m.key.clone();
            button(id, label, p)
                .when(busy, |el| el.opacity(0.5))
                .when(!busy, |el| {
                    el.on_click(
                        cx.listener(move |v, _, w, cx| v.question_action(&key, action, w, cx)),
                    )
                })
        };
        let key = m.key.clone();
        let mut top = h_flex().w_full().gap_1().h(px(30.)).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_semibold()
                .text_color(p.decision_fg)
                .child(format!("Questions · {count}/{}", items.len())),
        );
        if editor.armed() {
            top = top.child(
                div()
                    .id("stop-confirm")
                    .test_support()
                    .child("Press Esc again to stop this turn"),
            );
        }
        if items.len() > 1 && !s.collapsed {
            top = top.child(control(
                "question-mode".into(),
                if s.view_mode == ViewMode::All {
                    "Step"
                } else {
                    "All"
                }
                .into(),
                Action::Layout,
            ));
        }
        top = top
            .child(control(
                "question-toggle".into(),
                if s.collapsed { "Expand" } else { "Collapse" }.into(),
                Action::Collapse,
            ))
            .child(
                h_flex()
                    .id("question-stop")
                    .test_support()
                    .aria_label("Stop")
                    .size(px(30.))
                    .rounded_full()
                    .justify_center()
                    .bg(p.ink_bg)
                    .text_color(p.ink_fg)
                    .when(!running, |el| el.opacity(0.4))
                    .when(running, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.cancel_exact(key.thread.clone(), key.turn.clone(), cx)
                            }))
                    })
                    .child(
                        gpui_kit::component::Icon::new(gpui_kit::component::IconName::Square)
                            .size(px(15.)),
                    ),
            );
        let mut panel = v_flex()
            .id("question-dock")
            .test_support()
            .aria_label(format!("{count}/{} answered", items.len()))
            .max_w(px(760.))
            .w_full()
            .min_h_0()
            .rounded(px(12.))
            .bg(p.elevated)
            .border_1()
            .border_color(p.decision_bd)
            .px_3()
            .py_1()
            .gap_1()
            .text_size(px(12.))
            .text_color(p.fg_2)
            .child(top);
        if !s.collapsed {
            if items.len() > 1 {
                let mut tabs = h_flex()
                    .id("question-tabs")
                    .w_full()
                    .overflow_x_scroll()
                    .gap_1();
                for (i, item) in items.iter().enumerate() {
                    let mut label = item.header.clone().unwrap_or_else(|| format!("{}", i + 1));
                    if item.required == Some(true) {
                        label.push_str(" *");
                    }
                    let error = report.errors[i].is_some() && (d.attempted || report.answered[i]);
                    if error {
                        label.push_str(" •");
                    } else if report.answered[i] {
                        label.push_str(" ✓");
                    }
                    tabs = tabs.child(
                        control(format!("question-tab-{i}"), label, Action::Show(i))
                            .flex_shrink_0()
                            .when(i == s.active_index, |el| el.bg(p.active))
                            .when(error, |el| el.text_color(p.error_fg)),
                    );
                }
                panel = panel.child(tabs);
            }
            let mut list = v_flex()
                .id(SharedString::from(format!(
                    "questions-{}-{}",
                    m.key.approval,
                    if s.view_mode == ViewMode::Step {
                        s.active_index + 1
                    } else {
                        0
                    }
                )))
                .w_full()
                .max_h(px(194.))
                .min_h_0()
                .overflow_y_scroll()
                .gap_2();
            if let Some(message) = &q.message {
                list = list.child(div().text_color(p.fg_muted).child(message.clone()));
            }
            if items.is_empty() {
                list = list.child("No questions provided by driver.");
            }
            for (i, item) in items.iter().enumerate() {
                if s.view_mode == ViewMode::Step && i != s.active_index {
                    continue;
                }
                let a = &s.answers[i];
                let mut field = v_flex()
                    .id(SharedString::from(format!("question-{i}")))
                    .test_support()
                    .aria_label(item.question.clone())
                    .w_full()
                    .flex_shrink_0()
                    .gap_1()
                    .child(div().text_color(p.fg).font_medium().child(format!(
                        "{}{}",
                        item.question,
                        if item.required == Some(true) {
                            " *"
                        } else {
                            ""
                        }
                    )));
                let other = item.allow_other && !item.options.is_empty();
                if let Some(c) = &item.constraint {
                    field = field.child(
                        div()
                            .text_size(px(11.))
                            .text_color(p.fg_muted)
                            .child(constraint_hint(c)),
                    );
                }
                for n in 0..item.options.len() + usize::from(other) {
                    let (label, selected) = if let Some(o) = item.options.get(n) {
                        let description = o
                            .description
                            .as_ref()
                            .map(|s| format!(" · {s}"))
                            .unwrap_or_default();
                        (
                            format!("{}{description}", o.label),
                            a.selected.contains(&o.label),
                        )
                    } else {
                        ("Other".into(), a.other)
                    };
                    let label = format!(
                        "{}  {label}",
                        if selected {
                            "✓".into()
                        } else {
                            (n + 1).to_string()
                        }
                    );
                    field = field.child(
                        control(
                            format!("question-choice-{i}-{n}"),
                            label,
                            Action::Select(i, n),
                        )
                        .w_full()
                        .border_1()
                        .border_color(if s.active_index == i && d.cursor == n {
                            p.border_strong
                        } else {
                            p.border
                        })
                        .when(selected, |el| el.bg(p.active)),
                    );
                }
                if (item.options.is_empty() || a.other)
                    && let Some(input) = &d.fields[i]
                {
                    let mut widget = Input::new(&input.input).disabled(busy);
                    if item.is_secret {
                        let weak = cx.weak_entity();
                        let key = m.key.clone();
                        widget = widget.content_type(InputContentType::Password).on_paste(
                            move |item, _, cx| {
                                if !item.text().is_some_and(|t| t.contains(['\r', '\n', '\t'])) {
                                    return false;
                                }
                                let _ = weak.update(cx, |v, cx| {
                                    if v.mounted().is_some_and(|m| m.key == key)
                                        && let Some(d) = v.dock_mut()
                                    {
                                        d.rejected = Some(i);
                                        cx.notify();
                                    }
                                });
                                true
                            },
                        );
                    }
                    field = field.child(
                        div()
                            .id(SharedString::from(format!("answer-{i}")))
                            .test_support()
                            .w_full()
                            .child(widget),
                    );
                }
                let error = if d.rejected == Some(i) {
                    Some(SINGLE_LINE)
                } else if d.attempted || report.answered[i] {
                    report.errors[i]
                } else {
                    None
                };
                if let Some(msg) = error {
                    field = field.child(
                        div()
                            .id(SharedString::from(format!("question-error-{i}")))
                            .test_support()
                            .aria_label(msg)
                            .text_color(p.error_fg)
                            .child(msg),
                    );
                }
                list = list.child(field);
            }
            panel = panel.child(list);
            if m.failed {
                panel = panel.child(
                    div()
                        .text_color(p.error_fg)
                        .child("Submission failed. Review your answers and retry."),
                );
            }
            let mut footer = h_flex().w_full().gap_2().justify_end().py_1();
            if s.view_mode == ViewMode::Step && s.active_index > 0 {
                footer = footer.child(control(
                    "question-back".into(),
                    "Back".into(),
                    Action::Show(s.active_index - 1),
                ));
            }
            if s.view_mode == ViewMode::Step && s.active_index + 1 < items.len() {
                footer = footer.child(control(
                    "question-next".into(),
                    "Next".into(),
                    Action::Show(s.active_index + 1),
                ));
            }
            let press = d.blocked_press.clone();
            let blocked = press.clone();
            let target = m.key.clone();
            footer = footer.child(
                h_flex()
                    .id("question-submit")
                    .test_support()
                    .aria_label("Submit answers")
                    .rounded(px(7.))
                    .px_3()
                    .h(px(30.))
                    .bg(p.ink_bg)
                    .text_color(p.ink_fg)
                    .child(if busy {
                        "Submitting…"
                    } else {
                        "Submit answers"
                    })
                    .when(busy || items.is_empty(), |el| el.opacity(0.5))
                    .when(!busy && !items.is_empty(), |el| {
                        el.cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                press.set(crate::ui::composing(w, cx));
                                w.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if !blocked.replace(false) {
                                    v.question_action(&target, Action::Submit, w, cx);
                                }
                            }))
                    }),
            );
            panel = panel.child(footer);
        }
        Some(
            v_flex()
                .id(SharedString::from(format!(
                    "form-{}-{}-{}",
                    m.key.thread, m.key.turn, m.key.approval
                )))
                .w_full()
                .min_h_0()
                .px(px(28.))
                .pb_2()
                .items_center()
                .child(panel)
                .into_any_element(),
        )
    }
}
