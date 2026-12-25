//! Bottom floating message composer mirroring Harn Web's `Composer` and `ContextRing`.

use gpui_kit::assets::IconName as LucideIcon;

use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};

use crate::composer::{
    ComposerInputGuard, CompositionState, PreparedPrompt, SubmitDecision, SubmitTrigger,
};
use crate::ui::HarnPalette;
use gpui_kit::component::input::TextareaState;
use gpui_kit::{App, Entity};
use harn_protocol::PromptAttachment;

/// Owns the active input and guard independently of the backing conversation.
pub(crate) struct ComposerView {
    /// Holds the only active editor.
    pub(crate) input: Entity<TextareaState>,
    /// Applies the same keyboard and IME policy to all submission paths.
    pub(crate) guard: ComposerInputGuard,
}

/// Selects the guarded action on the trailing button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmitMode {
    /// Starts a new turn.
    Send,
    /// Allows local edits without writing to the daemon.
    Disabled,
    /// Enqueues against the revision and turn displayed on the button.
    Queue {
        /// Identifies the queue owner.
        thread: harn_protocol::ThreadId,
        /// Pins both enqueue and stop to the running turn.
        turn: harn_protocol::TurnId,
        /// Protects against concurrent edits during a click.
        revision: u64,
        /// Distinguishes adding to a paused queue.
        paused: bool,
    },
    /// Targets the exact generation visible on the button.
    Stop(harn_protocol::ThreadId, harn_protocol::TurnId),
}

/// Selects the controlled popover anchored to the editor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selector {
    /// Changes the new thread account and model.
    Model,
    /// Overrides the reasoning level of the active draft.
    Effort,
    /// Selects a native permission mode before creation.
    Permission,
}

/// Supplies resolved labels and action availability without exposing fixture data.
pub(crate) struct ComposerPresentation<'a> {
    /// Locks immutable thread choices while retaining effort controls.
    pub(crate) editable: bool,
    /// Enables live attachment capture.
    pub(crate) live: bool,
    /// Supplies a known context percentage.
    pub(crate) usage: Option<u64>,
    /// Identifies the displayed model or account.
    pub(crate) model: &'a str,
    /// Displays only advertised effort levels.
    pub(crate) effort: Option<&'a str>,
    /// Displays the configured permission.
    pub(crate) permission: Option<&'a str>,
    /// Selects the current write operation.
    pub(crate) mode: SubmitMode,
    /// Includes current attachments in the submission guard.
    pub(crate) attachments: &'a [PromptAttachment],
    /// Indicates that keyboard input belongs to the composer.
    pub(crate) focused: bool,
}

/// Captures the mode and gesture at activation time.
pub(crate) enum ComposerAction {
    /// Requests guarded submission through the owning controller.
    Submit(SubmitMode, SubmitTrigger),
    /// Toggles the requested selector.
    Select(Selector),
    /// Adds a folded long paste.
    Paste(String),
}

impl ComposerView {
    /// Attaches the shared guard to an editor.
    pub(crate) fn new(input: Entity<TextareaState>) -> Self {
        Self {
            input,
            guard: ComposerInputGuard::new(),
        }
    }

    /// Prepares the exact input that passed the composition and repeat checks.
    #[cfg(any(debug_assertions, test))]
    pub(super) fn accept(
        &self,
        trigger: SubmitTrigger,
        attachments: &[PromptAttachment],
        cx: &App,
    ) -> Option<PreparedPrompt> {
        let prompt = PreparedPrompt::prepare(&self.input.read(cx).value(), attachments)?;
        self.allows(trigger, &prompt, cx).then_some(prompt)
    }

    /// Uses the same IME and repeat policy for local and daemon-bound prompts.
    pub(crate) fn allows(&self, trigger: SubmitTrigger, prompt: &PreparedPrompt, cx: &App) -> bool {
        let input = self.input.read(cx);
        let composition = if input.is_composing() {
            CompositionState::Composing
        } else {
            CompositionState::Inactive
        };
        let decision = self.guard.decide_submit(trigger, composition, prompt);
        tracing::debug!(?trigger, ?composition, ?decision, revision = ?self.guard.revision(), "composer decision");
        decision == SubmitDecision::Submit
    }

    /// Renders the same editor chrome for local and daemon-backed conversations.
    pub(crate) fn render<
        V: 'static,
        F: Fn(&mut V, ComposerAction, &mut gpui_kit::Window, &mut Context<V>) + 'static,
    >(
        &self,
        presentation: ComposerPresentation<'_>,
        palette: HarnPalette,
        on_action: F,
        cx: &mut Context<V>,
    ) -> impl IntoElement + use<V, F> {
        let composer = &self.input;
        let composer_focused = presentation.focused;
        let mode = presentation.mode;
        let revision = self.guard.revision();
        let editor = composer.read(cx);
        // Avoid encoding and cloning all attachment payloads on every paint.
        let stopping = matches!(mode, SubmitMode::Stop(..) | SubmitMode::Queue { .. });
        let stop_mode = match &mode {
            SubmitMode::Queue { thread, turn, .. } => {
                SubmitMode::Stop(thread.clone(), turn.clone())
            }
            _ => mode.clone(),
        };
        let can_queue = !editor.is_composing()
            && (!presentation.attachments.is_empty() || !editor.value().trim().is_empty());
        // A mouse-up must not complete a press begun on a different turn or draft.
        let action_scope = match &mode {
            SubmitMode::Stop(thread, turn) => format!("stop-{thread:?}-{turn:?}"),
            SubmitMode::Queue {
                thread,
                turn,
                revision: queue_rev,
                ..
            } => format!("queue-{thread:?}-{turn:?}-{queue_rev}-{revision:?}"),
            SubmitMode::Send => format!("send-{revision:?}"),
            SubmitMode::Disabled => "send-disabled".to_owned(),
        };
        let can_send = stopping
            || mode == SubmitMode::Send
                && !editor.is_composing()
                && (!presentation.attachments.is_empty() || !editor.value().trim().is_empty());

        let on_action = std::rc::Rc::new(on_action);
        let paste = on_action.clone();
        let owner = cx.weak_entity();
        let input = composer.clone();
        let live = presentation.live;
        let selector = |label: &str, which: Selector, id: &'static str| {
            let enabled = live && (presentation.editable || which == Selector::Effort);
            let action = on_action.clone();
            h_flex()
                .id(id)
                .test_support()
                .aria_label(label.to_string())
                .min_w_0()
                .h(px(28.))
                .px_1()
                .gap_1()
                .text_size(px(12.))
                .text_color(palette.fg_2)
                .rounded(px(6.))
                .when(which == Selector::Effort, |e| {
                    e.child(Icon::new(LucideIcon::Brain).size(px(12.)))
                })
                .child(div().min_w_0().truncate().child(label.to_owned()))
                .when(enabled, |e| {
                    e.cursor_pointer()
                        .hover(move |s| s.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            action(this, ComposerAction::Select(which), w, cx)
                        }))
                        .child(Icon::new(IconName::ChevronDown).size(px(11.)))
                })
        };
        v_flex()
            .flex_shrink_0()
            .w_full()
            .px(px(28.))
            .pt(px(6.))
            .pb(px(18.))
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(8.))
                    .rounded(px(14.))
                    .bg(palette.composer_bg)
                    .border_1()
                    .border_color(if composer_focused {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .shadow_lg()
                    .child(Textarea::new(composer).appearance(false).w_full().on_paste(
                        move |item, w, cx| {
                            if !live
                                || input.read(cx).is_composing()
                                || !item.entries().iter().all(|entry| {
                                    matches!(entry, gpui_kit::ClipboardEntry::String(_))
                                })
                            {
                                return false;
                            }
                            let Some(text) = item
                                .text()
                                .filter(|s| crate::composer::editing::fold_paste(s))
                            else {
                                return false;
                            };
                            owner
                                .update(cx, |this, cx| {
                                    paste(this, ComposerAction::Paste(text), w, cx)
                                })
                                .is_ok()
                        },
                    ))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .child(selector(
                                        presentation.model,
                                        Selector::Model,
                                        "composer-model",
                                    ))
                                    .when_some(presentation.effort, |row, label| {
                                        row.child(selector(
                                            label,
                                            Selector::Effort,
                                            "composer-effort",
                                        ))
                                    })
                                    .when_some(presentation.permission, |row, label| {
                                        row.child(selector(
                                            label,
                                            Selector::Permission,
                                            "composer-permission",
                                        ))
                                    }),
                            )
                            .child(
                                h_flex()
                                    .id(gpui_kit::SharedString::from(action_scope))
                                    .gap(px(8.))
                                    .child(render_context_ring(&palette, presentation.usage))
                                    .when_some(
                                        match &mode {
                                            SubmitMode::Queue { paused, .. } => Some(*paused),
                                            _ => None,
                                        },
                                        |r, paused| {
                                            let submit = on_action.clone();
                                            let label = if paused {
                                                "Add to paused queue"
                                            } else {
                                                "Queue next ↵"
                                            };
                                            r.child(
                                                h_flex()
                                                    .id("composer-queue")
                                                    .test_support()
                                                    .aria_label(label)
                                                    .rounded(px(14.))
                                                    .h(px(28.))
                                                    .px_2()
                                                    .text_size(px(12.))
                                                    .bg(palette.ink_bg)
                                                    .text_color(palette.ink_fg)
                                                    .when(!can_queue, |e| e.opacity(0.4))
                                                    .when(can_queue, |e| {
                                                        e.cursor_pointer().on_click(cx.listener(
                                                            move |this, _, w, cx| {
                                                                submit(
                                                                    this,
                                                                    ComposerAction::Submit(
                                                                        mode.clone(),
                                                                        SubmitTrigger::SendButton(
                                                                            revision,
                                                                        ),
                                                                    ),
                                                                    w,
                                                                    cx,
                                                                )
                                                            },
                                                        ))
                                                    })
                                                    .child(label),
                                            )
                                        },
                                    )
                                    .child(
                                        h_flex()
                                            .id(if stopping {
                                                "composer-stop"
                                            } else {
                                                "composer-send-circle"
                                            })
                                            .test_support()
                                            .aria_label(if stopping { "Stop" } else { "Send" })
                                            .flex_shrink_0()
                                            .size(px(30.))
                                            .justify_center()
                                            .rounded_full()
                                            .bg(palette.ink_bg)
                                            .when(!can_send, |el| el.opacity(0.35))
                                            .when(can_send, |el| {
                                                el.cursor_pointer().hover(|s| s.opacity(0.9))
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if !can_send {
                                                    return;
                                                }
                                                on_action(
                                                    this,
                                                    ComposerAction::Submit(
                                                        stop_mode.clone(),
                                                        SubmitTrigger::SendButton(revision),
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                Icon::new(if stopping {
                                                    IconName::Square
                                                } else {
                                                    IconName::ArrowUp
                                                })
                                                .size(px(15.))
                                                .text_color(palette.ink_fg),
                                            ),
                                    ),
                            ),
                    ),
            )
    }
}
/// Shows a neutral ring until the provider reports both usage counters.
fn render_context_ring(p: &HarnPalette, usage: Option<u64>) -> impl IntoElement {
    h_flex()
        .id("composer-context")
        .test_support()
        .aria_label(usage.map_or_else(
            || "Context usage unknown".into(),
            |v| format!("{v}% context used"),
        ))
        .gap_1()
        .text_size(px(11.))
        .text_color(p.fg_muted)
        .flex_shrink_0()
        .child(
            gpui_kit::component::progress::ProgressCircle::new("usage-ring")
                .color(p.fg_muted)
                .value(usage.unwrap_or_default() as f32),
        )
        .when_some(usage, |el, n| el.child(format!("{n}%")))
}
