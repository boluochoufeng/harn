//! Inline diff review cards and bounded-height `Textarea` editors mounted via `DiffAnnotation::line`.

use std::rc::Rc;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, Entity, InteractiveElement as _, IntoElement as _, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
    px,
};

use super::model::{DiffAnchorSide, ViewerPath};
use crate::ui::HarnPalette;
use gpui_kit::prelude::FluentBuilder as _;

/// Stable key identifying a persistent inline `TextareaState` inside `ReviewState`'s editor pool.
///
/// Keys are bound to logical draft or annotation identity—never virtualized row indices or line
/// numbers—so editors survive row recycling, folding, and re-anchoring without text bleed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum InlineEditorKey {
    /// Unsaved new review note draft identified by its monotonic draft id.
    NewDraft(u64),
    /// Active inline edit session on an existing note identified by its stable note id.
    EditNote(String),
}

impl InlineEditorKey {
    /// Returns the deterministic GPUI element id shared with [`gpui_kit::component::diff::DiffAnnotation`].
    #[must_use]
    pub(crate) fn card_id(&self) -> String {
        match self {
            Self::NewDraft(id) => format!("diff-draft-{id}"),
            Self::EditNote(id) => format!("diff-note-{id}"),
        }
    }
}

/// Interactive action dispatched from an inline review card or editor back to the workbench owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InlineCardAction {
    /// Enter inline edit mode for the saved note with the supplied stable note id.
    StartEdit(String),
    /// Mirrors local input before a remote response can replace a card.
    Changed(InlineEditorKey),
    /// Changes the status using the revision displayed on the card.
    Status(String, harn_protocol::AnnotationStatus),
    /// Opens the thread referenced by a delivered note.
    View(harn_protocol::ThreadId, harn_protocol::TurnId),
    /// Save the active inline editor (create draft or update existing note).
    Save(InlineEditorKey),
    /// Cancel and close the active inline editor without modifying the note.
    Cancel(InlineEditorKey),
    /// Delete the saved note with the supplied stable note id.
    Delete(String),
}

/// Immutable snapshot of one inline review card prepared before `Diff::render` runs.
#[derive(Clone)]
pub(crate) struct InlineCardSnapshot {
    /// Stable card id matching `DiffAnnotation::id`.
    pub(crate) card_id: String,
    /// Supplies live actions after checking status and delivery locks.
    pub(crate) actions: Vec<(&'static str, &'static str, InlineCardAction)>,
    /// Enables saving only while the draft has a writable anchor and no outstanding save.
    pub(crate) can_save: bool,
    /// Disambiguated viewer path hosting this card.
    pub(crate) viewer_path: ViewerPath,
    /// Diff side of the anchored range.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based start line of the anchored range.
    pub(crate) start_line: u32,
    /// Inclusive 1-based end line beneath which this card mounts.
    pub(crate) end_line: u32,
    /// Concise header badge (for example `Open`, `Sent`, or `Draft`).
    pub(crate) status_label: SharedString,
    /// Rendered note body when not actively editing.
    pub(crate) body_md: SharedString,
    /// Optional inline validation or staleness notice shown inside the card.
    pub(crate) notice: Option<SharedString>,
    /// Pre-existing editor entity owned by `ReviewState` when this card is in edit mode.
    pub(crate) editor: Option<(InlineEditorKey, Entity<TextareaState>)>,
}

/// Callback type dispatching [`InlineCardAction`] from inline cards back to the workbench view.
pub(crate) type InlineCardDispatch = Rc<dyn Fn(InlineCardAction, &mut Window, &mut gpui_kit::App)>;

/// Renders one inline review card inside `Diff::render_annotation` without creating entities or
/// reading `DiffState`.
///
/// Stops left `mouse_down` propagation so outer `harn-diff-panel` focus recovery never steals focus
/// away from embedded inputs, while leaving `mouse_up` and `Textarea` defaults untouched.
pub(crate) fn render_inline_card(
    card: &InlineCardSnapshot,
    palette: HarnPalette,
    mono_font: SharedString,
    dispatch: InlineCardDispatch,
) -> AnyElement {
    let range_label = format_range_badge(card.side, card.start_line, card.end_line);
    let card_el_id = SharedString::from(card.card_id.clone());

    let mut shell = v_flex()
        .id(card_el_id.clone())
        .test_support()
        .w_full()
        .my(px(4.))
        .p(px(10.))
        .gap(px(8.))
        .rounded(px(8.))
        .bg(palette.elevated_2)
        .border_1()
        .border_color(if card.editor.is_some() {
            palette.running
        } else {
            palette.border_strong
        })
        // Stop left `mouse_down` from bubbling to outer `harn-diff-panel` focus-steal handler
        // without calling `prevent_default()` (which would interfere with `Textarea` focus/drag)
        // and without swallowing `mouse_up` (which gutter drag relies on).
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        });

    let mut header = h_flex()
        .w_full()
        .justify_between()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(palette.active)
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .text_color(palette.fg)
                        .child(range_label),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(palette.fg_muted)
                        .child(card.status_label.clone()),
                ),
        );

    if !card.actions.is_empty() {
        let mut row = h_flex().gap_1().flex_wrap();
        for (suffix, label, action) in &card.actions {
            let dispatch = dispatch.clone();
            let action = action.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("{}-{suffix}", card.card_id)))
                    .test_support()
                    .aria_label(*label)
                    .px_1()
                    .py(px(2.))
                    .rounded_sm()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(if matches!(action, InlineCardAction::Delete(_)) {
                        palette.error_fg
                    } else {
                        palette.fg_2
                    })
                    .hover(move |s| s.bg(palette.hover))
                    .on_click(move |_, w, cx| dispatch(action.clone(), w, cx))
                    .child(*label),
            );
        }
        header = header.child(row);
    }

    shell = shell.child(header);

    if let Some(notice) = &card.notice {
        shell = shell.child(
            div()
                .id(SharedString::from(format!("{}-notice", card.card_id)))
                .test_support()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(5.))
                .bg(palette.decision_bg)
                .text_size(px(11.5))
                .text_color(palette.decision_fg)
                .child(notice.clone()),
        );
    }

    if let Some((editor_key, input)) = &card.editor {
        let save_key = editor_key.clone();
        let cancel_key = editor_key.clone();
        let save_dispatch = Rc::clone(&dispatch);
        let cancel_dispatch = Rc::clone(&dispatch);
        let save_label = match editor_key {
            InlineEditorKey::NewDraft(_) => "Add note",
            InlineEditorKey::EditNote(_) => "Save",
        };
        shell = shell
            .child(
                div()
                    .id(SharedString::from(format!("{}-editor-wrap", card.card_id)))
                    .test_support()
                    .w_full()
                    .max_h(px(160.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Textarea::new(input).w_full()),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.fg_muted)
                            .child("Mod+Enter to save · Esc to cancel"),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(SharedString::from(format!("{}-cancel", card.card_id)))
                                    .test_support()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(palette.fg_2)
                                    .hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, window, cx| {
                                        cancel_dispatch(
                                            InlineCardAction::Cancel(cancel_key.clone()),
                                            window,
                                            cx,
                                        );
                                    })
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("{}-save", card.card_id)))
                                    .test_support()
                                    .px(px(9.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .bg(palette.ink_bg)
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(palette.ink_fg)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .when(!card.can_save, |s| s.opacity(0.45).cursor_default())
                                    .when(card.can_save, |s| {
                                        s.on_click(move |_, window, cx| {
                                            save_dispatch(
                                                InlineCardAction::Save(save_key.clone()),
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .child(save_label),
                            ),
                    ),
            );
    } else {
        shell = shell.child(
            div()
                .id(SharedString::from(format!("{}-body", card.card_id)))
                .test_support()
                .text_size(px(12.5))
                .text_color(palette.fg)
                .child(card.body_md.clone()),
        );
    }

    shell.into_any_element()
}

fn format_range_badge(side: DiffAnchorSide, start_line: u32, end_line: u32) -> String {
    let prefix = match side {
        DiffAnchorSide::Old => "Old",
        DiffAnchorSide::New => "New",
    };
    if start_line == end_line {
        format!("{prefix} L{start_line}")
    } else {
        format!("{prefix} L{start_line}-{end_line}")
    }
}
