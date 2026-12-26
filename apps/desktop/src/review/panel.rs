//! Right Diff inspector panel with virtualized diff rendering, inline cards, and focus guards.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{ElementExt as _, StyledExt as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffFile, DiffFileStatus,
    DiffHoverHighlight, DiffHunkSeparator, DiffLinePosition, DiffLineRange,
};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Focusable as _, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, WindowControlArea, div, px,
};
use harn_protocol::DiffScope;

use super::cards::{InlineCardAction, InlineCardDispatch, InlineCardSnapshot, render_inline_card};
use super::model::{DiffAnchorSide, DiffDocument, DiffFileKey, DiffFileKind, DiffRevision};
use super::state::ReviewState;
use super::target::format_diff_scope_label;
use crate::ui::{
    HarnPalette, PANE_HEADER_HEIGHT_PX, icon_action_button, spinning_icon_action_button,
};

/// Interactive action emitted from the right Diff inspector panel or its inline review cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewPanelAction {
    /// Opens a non-deleted, unambiguous workspace file in the configured external editor.
    OpenInEditor {
        /// Identifies the rendered document.
        revision: DiffRevision,
        /// Binds the action to a business identity independent of the viewer path.
        file_key: DiffFileKey,
        /// Targets the first selected new-side line when present.
        line: Option<u32>,
    },
    /// Generate or reload the next Diff snapshot.
    Refresh,
    /// Collapse the Diff inspector panel.
    Close,
    /// Toggle the Diff scope selector menu (`Working tree` / `Against <base>`).
    ToggleScopeMenu,
    /// Switch the Diff comparison scope explicitly (clears active target and reloads).
    SelectScope(DiffScope),
    /// Clear the active `Turn files` subset filter.
    ClearTurnFilter,
    /// Dismiss the active precision target banner and its line highlight.
    DismissTargetBanner,
    /// Switch to the target's captured scope from a `ScopeMismatch` degradation banner.
    SwitchTargetScope(DiffScope),
    /// Expand and scroll to the unique fallback file header from an unresolved target banner.
    ViewTargetCurrentFile,
    /// User clicked the native `+` gutter button to add an inline review note.
    AddAnnotation(DiffLineRange),
    /// User interacted with an inline review card or editor.
    InlineCard(InlineCardAction),
}

/// Active turn-file filter summary rendered inside the Diff inspector chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnFilterDisplay<'a> {
    /// Human-readable label (for example `"Turn files"`).
    pub(crate) label: &'a str,
    /// Number of changed workspace files matching this turn's edited paths.
    pub(crate) matched_files: usize,
    /// Total changed files in the unfiltered diff snapshot.
    pub(crate) total_files: usize,
}

/// Visual tone for [`TargetBannerDisplay`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetBannerKind {
    /// Target scope diff is loading before conservative verification can run.
    Awaiting,
    /// Target uniquely resolved to visible lines (`relocated` notes shifted coordinates).
    Resolved {
        /// True when lines shifted relative to the target's original coordinates.
        relocated: bool,
    },
    /// Target could not be reliably confirmed at line granularity.
    Unresolved,
}

/// Render-ready banner state explaining active target resolution or honest degradation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetBannerDisplay {
    /// Visual tone and outcome classification.
    pub(crate) kind: TargetBannerKind,
    /// Concise English headline.
    pub(crate) title: String,
    /// User-facing explanation or resolved line label.
    pub(crate) message: String,
    /// Side of the preserved `target_lines` snapshot (`Old` renders `-` prefixes).
    pub(crate) snippet_side: Option<DiffAnchorSide>,
    /// Preserved read-only target code lines retained when degraded.
    pub(crate) target_lines: Vec<String>,
    /// Preserved historical review note body when degraded.
    pub(crate) historical_note: Option<String>,
    /// Optional action to switch to the target's captured scope on `ScopeMismatch`.
    pub(crate) switch_scope: Option<(DiffScope, String)>,
    /// True when an unambiguous current file header can be scrolled to without line highlight.
    pub(crate) can_view_current_file: bool,
}

/// Mode-specific chrome metadata supplied to [`render_diff_panel`].
#[derive(Debug, Clone)]
pub(crate) struct DiffPanelChrome<'a> {
    /// Enables local editor actions when a live workspace is present.
    pub(crate) can_open_in_editor: bool,
    /// Active comparison scope.
    pub(crate) active_scope: DiffScope,
    /// Base ref label for `AgainstBase` (for example `"main"`).
    pub(crate) base_ref: Option<&'a str>,
    /// True when clicking the scope selector opens the live scope menu.
    pub(crate) scope_interactive: bool,
    /// True when the scope selector menu is currently expanded.
    pub(crate) scope_menu_open: bool,
    /// True when the aggregate workspace diff hit server size or file truncation caps.
    pub(crate) is_truncated: bool,
    /// True while the requested diff snapshot is loading over RPC.
    pub(crate) is_loading: bool,
    /// True when the daemon connection is disconnected or resyncing.
    pub(crate) is_disconnected: bool,
    /// True when no workspace is selected in live mode.
    pub(crate) no_workspace: bool,
    /// Optional RPC or VCS error message for the active diff scope.
    pub(crate) load_error: Option<&'a str>,
    /// Optional empty-state copy when a live diff snapshot contains zero files.
    pub(crate) empty_message: Option<&'a str>,
    /// Optional active `Turn files` subset filter chip.
    pub(crate) turn_filter: Option<TurnFilterDisplay<'a>>,
    /// Optional target resolution / degradation banner.
    pub(crate) target_banner: Option<&'a TargetBannerDisplay>,
    /// Enables native gutter `+` annotation callbacks (disabled in read-only live mode or when
    /// disconnected/unsupported).
    pub(crate) can_add_annotations: bool,
    /// True when the panel is presented as a narrow-window floating overlay drawer.
    pub(crate) is_overlay: bool,
}

#[cfg(any(debug_assertions, test))]
impl DiffPanelChrome<'_> {
    /// Returns default chrome for offline fixture snapshots.
    #[must_use]
    pub(crate) const fn fixture() -> Self {
        Self {
            can_open_in_editor: false,
            active_scope: DiffScope::WorkingTree,
            base_ref: None,
            scope_interactive: false,
            scope_menu_open: false,
            is_truncated: false,
            is_loading: false,
            is_disconnected: false,
            no_workspace: false,
            load_error: None,
            empty_message: None,
            turn_filter: None,
            target_banner: None,
            can_add_annotations: true,
            is_overlay: false,
        }
    }
}

/// Per-file display metadata preserved from [`DiffDocument`] and indexed by [`super::model::ViewerPath`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffFileMeta {
    file_key: DiffFileKey,
    revision: DiffRevision,
    can_open_in_editor: bool,
    /// Real user-facing file path label (`old → new` on renames), free of virtual prefixes.
    pub(super) display_label: SharedString,
    /// Total added lines reported for the file.
    pub(super) additions: usize,
    /// Total deleted lines reported for the file.
    pub(super) deletions: usize,
    /// True when the file's textual hunks were truncated by size limits.
    pub(super) is_truncated: bool,
}

/// Builds an immutable lookup table keyed by each file's unique [`super::model::ViewerPath`].
///
/// Precomputing this map before `Diff::render` guarantees `render_header` never reads `DiffState`
/// during pinned-header passes and never leaks virtual disambiguation prefixes into visible titles.
pub(super) fn build_diff_file_meta(doc: &DiffDocument) -> Rc<HashMap<String, DiffFileMeta>> {
    let mut map = HashMap::with_capacity(doc.files.len());
    for (file, identity) in doc.files.iter().zip(doc.viewer_identities()) {
        map.insert(
            identity.primary_path.as_str().to_owned(),
            DiffFileMeta {
                file_key: identity.file_key.clone(),
                revision: doc.revision,
                can_open_in_editor: !identity.ambiguous_key
                    && file.status != DiffFileKind::Deleted
                    && file.new_path.is_some(),
                display_label: SharedString::from(file.header_label()),
                additions: file.additions,
                deletions: file.deletions,
                is_truncated: file.is_truncated,
            },
        );
    }
    Rc::new(map)
}

/// Supplies live review controls and verified cards independently of fixture state.
pub(crate) struct AnnotationPanel {
    /// Holds the review toolbar and selection notices.
    pub(crate) header: AnyElement,
    /// Holds recovery controls for notes that cannot mount inline.
    pub(crate) footer: AnyElement,
    /// Contains only verified ranges from the current document.
    pub(crate) cards: Vec<InlineCardSnapshot>,
}

/// Renders the right Diff inspector panel from `review` and `chrome`, forwarding panel and
/// inline-card actions via `on_action`.
pub(crate) fn render_diff_panel<V: 'static>(
    review: &ReviewState,
    chrome: &DiffPanelChrome<'_>,
    live: Option<AnnotationPanel>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let header_mono = mono_font.clone();
    let card_mono = mono_font.clone();
    let banner_mono = mono_font.clone();
    let owner = cx.weak_entity();
    let can_open = chrome.can_open_in_editor;
    let selected_line = review.selection().and_then(|selection| {
        let line = selection
            .lines
            .iter()
            .find_map(|l| l.new_line.filter(|n| *n > 0))?;
        Some((selection.revision, selection.file_key.clone(), line))
    });
    let header_meta = Rc::clone(review.file_meta());
    let notice_meta = Rc::clone(review.file_meta());
    let (total_add, total_del) = review.total_stats();
    let diff_state_for_focus = review.diff_state().clone();
    let parse_error = review.parse_error().map(str::to_owned);
    let active_ineligible = review.active_selection_ineligible_reason(cx);
    let selection_notice = if chrome.can_add_annotations {
        active_ineligible
            .or_else(|| review.selection_notice())
            .map(|reason| reason.message())
    } else {
        None
    };
    let allow_add_button =
        chrome.can_add_annotations && !chrome.is_disconnected && active_ineligible.is_none();

    let (header, footer, card_snapshots) = match live {
        Some(panel) => (Some(panel.header), Some(panel.footer), panel.cards),
        #[cfg(any(debug_assertions, test))]
        None => (None, None, review.inline_card_snapshots()),
        #[cfg(not(any(debug_assertions, test)))]
        None => unreachable!("live panels always supply annotation controls"),
    };
    let diff_annotations: Vec<DiffAnnotation> = card_snapshots
        .iter()
        .map(|card| {
            let pos = DiffLinePosition::new(
                card.viewer_path.to_shared(),
                card.side.to_kit(),
                card.end_line as usize,
            );
            DiffAnnotation::line(SharedString::from(card.card_id.clone()), pos)
        })
        .collect();

    // Decoration priority (last wins in `gpui-component`): saved notes -> editing drafts -> active target.
    let mut decorations: Vec<DiffDecoration> = Vec::with_capacity(card_snapshots.len() + 1);
    for card in card_snapshots.iter().filter(|c| c.editor.is_none()) {
        decorations.push(
            DiffDecoration::new(DiffLineRange::new(
                card.viewer_path.to_shared(),
                card.side.to_kit(),
                card.start_line as usize,
                card.end_line as usize,
            ))
            .with_background(palette.running_bg),
        );
    }
    for card in card_snapshots.iter().filter(|c| c.editor.is_some()) {
        decorations.push(
            DiffDecoration::new(DiffLineRange::new(
                card.viewer_path.to_shared(),
                card.side.to_kit(),
                card.start_line as usize,
                card.end_line as usize,
            ))
            .with_background(palette.decision_bg),
        );
    }
    if let Some(target) = review.target_highlight() {
        decorations.push(
            DiffDecoration::new(DiffLineRange::new(
                target.viewer_path.to_shared(),
                target.side.to_kit(),
                target.start_line as usize,
                target.end_line as usize,
            ))
            .with_background(palette.running.opacity(0.22)),
        );
    }

    let card_map: Rc<HashMap<String, InlineCardSnapshot>> = Rc::new(
        card_snapshots
            .into_iter()
            .map(|card| (card.card_id.clone(), card))
            .collect(),
    );

    let weak_for_add = cx.weak_entity();
    let weak_for_cards = cx.weak_entity();
    let card_dispatch: InlineCardDispatch = Rc::new(move |action, window, app| {
        let _ = weak_for_cards.update(app, |this, cx| {
            on_action(this, ReviewPanelAction::InlineCard(action), window, cx);
        });
    });

    let unavailable = chrome.is_disconnected && review.document().meta.is_none();
    let show_stats = !chrome.no_workspace
        && !unavailable
        && (!chrome.is_loading || total_add > 0 || total_del > 0);
    let body: AnyElement = if chrome.no_workspace {
        div()
            .id("diff-no-workspace")
            .track_focus(&diff_state_for_focus.focus_handle(cx))
            .test_support()
            .flex_1()
            .p_4()
            .text_size(px(12.5))
            .text_color(palette.fg_muted)
            .child("Select a workspace to inspect changes.")
            .into_any_element()
    } else if chrome.is_loading && review.document().files.is_empty() {
        div()
            .id("diff-loading")
            .track_focus(&diff_state_for_focus.focus_handle(cx))
            .test_support()
            .flex_1()
            .p_4()
            .text_size(px(12.5))
            .text_color(palette.fg_muted)
            .child("Loading changes…")
            .into_any_element()
    } else if let Some(error) = chrome.load_error {
        v_flex()
            .id("diff-error")
            .track_focus(&diff_state_for_focus.focus_handle(cx))
            .test_support()
            .aria_label(error.to_owned())
            .flex_1()
            .p_4()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(palette.error_fg)
                    .child(error.to_owned()),
            )
            .child(
                h_flex()
                    .id("diff-error-retry")
                    .test_support()
                    .w(px(72.))
                    .h(px(26.))
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .bg(palette.elevated)
                    .text_size(px(12.))
                    .text_color(palette.fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_action(this, ReviewPanelAction::Refresh, window, cx);
                    }))
                    .child("Retry"),
            )
            .into_any_element()
    } else if review.document().files.is_empty()
        && let Some(filter) = &chrome.turn_filter
    {
        let label = format!(
            "No current diff files match {} ({} total changed).",
            filter.label, filter.total_files
        );
        v_flex()
            .id("diff-empty")
            .track_focus(&diff_state_for_focus.focus_handle(cx))
            .test_support()
            .aria_label(label.clone())
            .flex_1()
            .p_4()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(palette.fg_muted)
                    .child(label),
            )
            .child(
                h_flex()
                    .id("diff-turn-filter-empty-clear")
                    .test_support()
                    .w(px(110.))
                    .h(px(26.))
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .bg(palette.elevated)
                    .text_size(px(12.))
                    .text_color(palette.fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_action(this, ReviewPanelAction::ClearTurnFilter, window, cx);
                    }))
                    .child("Show all files"),
            )
            .into_any_element()
    } else if review.document().files.is_empty()
        && let Some(empty) = chrome.empty_message
    {
        div()
            .id("diff-empty")
            .track_focus(&diff_state_for_focus.focus_handle(cx))
            .test_support()
            .aria_label(empty.to_owned())
            .flex_1()
            .p_4()
            .text_size(px(12.5))
            .text_color(palette.fg_muted)
            .child(empty.to_owned())
            .into_any_element()
    } else {
        div()
            .id("diff-inspector-viewport")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                Diff::new(review.diff_state())
                    .size_full()
                    .border_0()
                    .bg(palette.code_bg)
                    .line_number(true)
                    .sticky_header(true)
                    .soft_wrap(false)
                    .hover_highlight(DiffHoverHighlight::Both)
                    .hunk_separator(DiffHunkSeparator::Metadata)
                    .change_indicator(DiffChangeIndicator::Signs)
                    .annotations(diff_annotations)
                    .decorations(decorations)
                    .render_annotation(move |annotation, _window, _cx| {
                        let key = annotation.id().to_string();
                        if let Some(card) = card_map.get(&key) {
                            render_inline_card(
                                card,
                                palette,
                                card_mono.clone(),
                                Rc::clone(&card_dispatch),
                            )
                        } else {
                            div().into_any_element()
                        }
                    })
                    // Suppress native `+` while an ineligible selection is active so mouse-down
                    // capture on a Unified Context row cannot clear an Old-only selection and
                    // silently turn it into a single-line New draft.
                    .when(allow_add_button, |diff| {
                        diff.on_add_annotation(move |range, window, app| {
                            let cloned = range.clone();
                            let _ = weak_for_add.update(app, |this, cx| {
                                on_action(
                                    this,
                                    ReviewPanelAction::AddAnnotation(cloned.clone()),
                                    window,
                                    cx,
                                );
                            });
                        })
                    })
                    .render_header(move |file, _window, _cx| {
                        let meta = header_meta.get(file.path().as_str());
                        let open = meta.filter(|m| can_open && m.can_open_in_editor).map(|m| {
                            let line = selected_line.as_ref().and_then(|(revision, key, line)| {
                                (*revision == m.revision && key == &m.file_key).then_some(*line)
                            });
                            render_open_button(
                                file.path(),
                                m,
                                line,
                                palette,
                                owner.clone(),
                                on_action,
                            )
                        });
                        render_diff_file_header(file, meta, open, palette, header_mono.clone())
                    })
                    .notice(move |file, _window, _cx| {
                        render_diff_file_notice(
                            file,
                            notice_meta.get(file.path().as_str()),
                            palette,
                        )
                    }),
            )
            .contain_text_selection("diff-panel-selection")
            .into_any_element()
    };

    v_flex()
        .id("harn-diff-panel")
        .test_support()
        .track_focus(review.focus_handle())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            // Respect child controls (e.g. `collapse-file` and inline editors calling
            // `stop_propagation` or `prevent_default`) so focus is never stolen away from them.
            if !window.default_prevented() {
                let focus_handle = diff_state_for_focus.focus_handle(cx);
                if !focus_handle.is_focused(window) {
                    window.focus(&focus_handle, cx);
                }
                window.prevent_default();
            }
        })
        .size_full()
        .bg(palette.drawer)
        .when(chrome.is_overlay, |el| {
            el.border_l_1().border_color(palette.border_strong)
        })
        .child(render_diff_header(
            chrome, show_stats, total_add, total_del, palette, mono_font, on_action, cx,
        ))
        .when(chrome.scope_menu_open, |el| {
            el.child(render_scope_menu(chrome, palette, on_action, cx))
        })
        .when(chrome.is_disconnected && !chrome.no_workspace, |el| {
            let message = if unavailable {
                "Offline · reconnect to inspect workspace changes."
            } else {
                "Offline · showing cached diff read-only until reconnected."
            };
            el.child(
                div()
                    .id("diff-disconnected-banner")
                    .test_support()
                    .aria_label(message)
                    .w_full()
                    .px_3()
                    .py(px(6.))
                    .bg(palette.decision_bg)
                    .border_b_1()
                    .border_color(palette.decision_bd)
                    .text_size(px(11.5))
                    .text_color(palette.decision_fg)
                    .child(message),
            )
        })
        .when_some(chrome.turn_filter.as_ref(), |el, filter| {
            el.child(render_turn_filter_bar(filter, palette, on_action, cx))
        })
        .when_some(chrome.target_banner, |el, banner| {
            el.child(render_target_banner(
                banner,
                palette,
                banner_mono,
                on_action,
                cx,
            ))
        })
        .when_some(parse_error, |el, message| {
            el.child(
                div()
                    .id("diff-parse-error")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py(px(8.))
                    .bg(palette.error_bg)
                    .border_b_1()
                    .border_color(palette.border)
                    .text_size(px(12.))
                    .text_color(palette.error_fg)
                    .child(message),
            )
        })
        .when_some(selection_notice, |el, message| {
            el.child(
                div()
                    .id("diff-selection-notice")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py(px(6.))
                    .bg(palette.decision_bg)
                    .border_b_1()
                    .border_color(palette.border)
                    .text_size(px(11.5))
                    .text_color(palette.decision_fg)
                    .child(message),
            )
        })
        .children(header)
        .child(body)
        .children(footer)
}

#[expect(
    clippy::too_many_arguments,
    reason = "private header builder threading immutable chrome and palette values"
)]
fn render_diff_header<V: 'static>(
    chrome: &DiffPanelChrome<'_>,
    show_stats: bool,
    total_add: usize,
    total_del: usize,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let scope_label = format_diff_scope_label(chrome.active_scope, chrome.base_ref);
    let mut scope_pill = h_flex()
        .id("diff-scope-trigger")
        .test_support()
        .aria_label(scope_label.clone())
        .min_w_0()
        .overflow_hidden()
        .h(px(24.))
        .px(px(6.))
        .gap(px(3.))
        .rounded(px(6.))
        .when(chrome.scope_menu_open, |el| el.bg(palette.active))
        .text_size(px(11.5))
        .font_medium()
        .text_color(palette.fg_2)
        .child(div().min_w_0().truncate().child(scope_label))
        .child(
            Icon::new(IconName::ChevronDown)
                .size(px(11.))
                .flex_shrink_0()
                .text_color(palette.fg_muted),
        );
    if chrome.scope_interactive {
        scope_pill = scope_pill
            .cursor_pointer()
            .hover(move |style| style.bg(palette.hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                on_action(this, ReviewPanelAction::ToggleScopeMenu, window, cx);
            }));
    }

    h_flex()
        .h(px(PANE_HEADER_HEIGHT_PX))
        .px_3()
        .justify_between()
        .border_b_1()
        .border_color(palette.border)
        .window_control_area(WindowControlArea::Drag)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(8.))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(13.))
                        .font_semibold()
                        .text_color(palette.fg)
                        .child("Changes"),
                )
                .when(!chrome.no_workspace, |el| el.child(scope_pill))
                .when(show_stats, |el| {
                    el.child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px(4.))
                            .font_family(mono_font)
                            .text_size(px(11.5))
                            .child(
                                div()
                                    .text_color(palette.diff_add_fg)
                                    .child(format!("+{total_add}")),
                            )
                            .child(
                                div()
                                    .text_color(palette.diff_del_fg)
                                    .child(format!("-{total_del}")),
                            )
                            .when(chrome.is_truncated, |stats| {
                                stats.child(
                                    div()
                                        .id("diff-truncated-badge")
                                        .test_support()
                                        .px(px(4.))
                                        .rounded(px(4.))
                                        .bg(palette.decision_bg)
                                        .text_size(px(10.))
                                        .text_color(palette.decision_fg)
                                        .child("Partial"),
                                )
                            }),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap(px(2.))
                .when(!chrome.no_workspace, |el| {
                    let refresh_btn = if chrome.is_loading {
                        spinning_icon_action_button(
                            "diff-refresh-btn",
                            LucideIcon::RefreshCw,
                            palette,
                        )
                    } else {
                        icon_action_button("diff-refresh-btn", LucideIcon::RefreshCw, palette)
                    };
                    el.child(
                        refresh_btn
                            .test_support()
                            // Prevent bubbling into `harn-diff-panel` so refreshing keeps focus in
                            // whichever pane the user was typing in.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_action(this, ReviewPanelAction::Refresh, window, cx);
                            })),
                    )
                })
                .child(
                    icon_action_button("diff-collapse-btn", IconName::PanelRightClose, palette)
                        .test_support()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ReviewPanelAction::Close, window, cx);
                        })),
                ),
        )
}

fn render_scope_menu<V: 'static>(
    chrome: &DiffPanelChrome<'_>,
    palette: HarnPalette,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let against_label = format_diff_scope_label(DiffScope::AgainstBase, chrome.base_ref);
    let options = [
        (
            "diff-scope-working-tree",
            DiffScope::WorkingTree,
            "Working tree".to_owned(),
        ),
        (
            "diff-scope-against-base",
            DiffScope::AgainstBase,
            against_label,
        ),
    ];
    h_flex()
        .id("diff-scope-menu")
        .test_support()
        .w_full()
        .px_3()
        .py(px(6.))
        .gap_2()
        .bg(palette.elevated)
        .border_b_1()
        .border_color(palette.border)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(options.into_iter().map(|(id, scope, label)| {
            let active = chrome.active_scope == scope;
            h_flex()
                .id(id)
                .test_support()
                .aria_label(label.clone())
                .h(px(24.))
                .px_2()
                .rounded(px(5.))
                .border_1()
                .border_color(if active {
                    palette.border_strong
                } else {
                    palette.border
                })
                .when(active, |el| el.bg(palette.active))
                .text_size(px(11.5))
                .font_medium()
                .text_color(if active { palette.fg } else { palette.fg_2 })
                .cursor_pointer()
                .hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_action(this, ReviewPanelAction::SelectScope(scope), window, cx);
                }))
                .child(label)
        }))
        .into_any_element()
}

fn render_turn_filter_bar<V: 'static>(
    filter: &TurnFilterDisplay<'_>,
    palette: HarnPalette,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let summary = format!(
        "{}: showing {} of {} changed files",
        filter.label, filter.matched_files, filter.total_files
    );
    h_flex()
        .id("diff-turn-filter-chip")
        .test_support()
        .aria_label(summary.clone())
        .w_full()
        .px_3()
        .py(px(6.))
        .justify_between()
        .gap_2()
        .bg(palette.elevated)
        .border_b_1()
        .border_color(palette.border)
        .text_size(px(11.5))
        .text_color(palette.fg_2)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(div().min_w_0().flex_1().truncate().child(summary))
        .child(
            div()
                .id("diff-turn-filter-clear")
                .test_support()
                .px(px(6.))
                .py(px(2.))
                .rounded(px(4.))
                .text_size(px(11.))
                .font_medium()
                .text_color(palette.fg)
                .cursor_pointer()
                .hover(move |s| s.bg(palette.hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_action(this, ReviewPanelAction::ClearTurnFilter, window, cx);
                }))
                .child("Show all"),
        )
        .into_any_element()
}

fn render_target_banner<V: 'static>(
    banner: &TargetBannerDisplay,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let (bg, border, title_fg) = match banner.kind {
        TargetBannerKind::Awaiting => (palette.elevated, palette.border, palette.fg_2),
        TargetBannerKind::Resolved { relocated: false } => (
            palette.running_bg,
            palette.border_strong,
            palette.running_fg,
        ),
        TargetBannerKind::Resolved { relocated: true } | TargetBannerKind::Unresolved => (
            palette.decision_bg,
            palette.decision_bd,
            palette.decision_fg,
        ),
    };
    let aria = format!("{} · {}", banner.title, banner.message);
    let mut box_el = v_flex()
        .id("diff-target-banner")
        .test_support()
        .aria_label(aria)
        .w_full()
        .px_3()
        .py(px(8.))
        .gap(px(6.))
        .bg(bg)
        .border_b_1()
        .border_color(border)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_start()
                .gap_2()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(title_fg)
                                .child(banner.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.fg_2)
                                .child(banner.message.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .id("diff-target-dismiss")
                        .test_support()
                        .aria_label("Dismiss target notice")
                        .size(px(20.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ReviewPanelAction::DismissTargetBanner, window, cx);
                        }))
                        .child(
                            Icon::new(LucideIcon::X)
                                .size(px(11.))
                                .text_color(palette.fg_muted),
                        ),
                ),
        );

    if !banner.target_lines.is_empty() {
        let prefix = match banner.snippet_side {
            Some(DiffAnchorSide::Old) => "- ",
            Some(DiffAnchorSide::New) | None => "",
        };
        let snippet_text = banner
            .target_lines
            .iter()
            .map(|line| format!("{prefix}{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        box_el = box_el.child(
            div()
                .id("diff-target-snippet")
                .max_h(px(112.))
                .overflow_y_scroll()
                .test_support()
                .aria_label(snippet_text.clone())
                .w_full()
                .px_2()
                .py(px(5.))
                .rounded(px(5.))
                .bg(palette.code_bg)
                .border_1()
                .border_color(palette.border)
                .font_family(mono_font)
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(palette.fg_2)
                .child(snippet_text),
        );
    }

    if let Some(note) = &banner.historical_note {
        box_el = box_el.child(
            div()
                .id("diff-target-note")
                .max_h(px(96.))
                .overflow_y_scroll()
                .test_support()
                .aria_label(note.clone())
                .w_full()
                .px_2()
                .py(px(5.))
                .rounded(px(5.))
                .bg(palette.canvas)
                .text_size(px(11.5))
                .text_color(palette.fg)
                .child(note.clone()),
        );
    }

    if banner.switch_scope.is_some() || banner.can_view_current_file {
        let mut actions = h_flex().flex_wrap().gap_2();
        if let Some((target_scope, label)) = &banner.switch_scope {
            let scope = *target_scope;
            actions = actions.child(
                h_flex()
                    .id("diff-target-switch-scope")
                    .test_support()
                    .aria_label(label.clone())
                    .h(px(24.))
                    .px_2()
                    .rounded(px(5.))
                    .bg(palette.canvas)
                    .border_1()
                    .border_color(palette.border_strong)
                    .text_size(px(11.5))
                    .font_medium()
                    .text_color(palette.fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_action(
                            this,
                            ReviewPanelAction::SwitchTargetScope(scope),
                            window,
                            cx,
                        );
                    }))
                    .child(label.clone()),
            );
        }
        if banner.can_view_current_file {
            actions = actions.child(
                h_flex()
                    .id("diff-target-view-file")
                    .test_support()
                    .aria_label("View current file")
                    .h(px(24.))
                    .px_2()
                    .rounded(px(5.))
                    .bg(palette.canvas)
                    .border_1()
                    .border_color(palette.border_strong)
                    .text_size(px(11.5))
                    .font_medium()
                    .text_color(palette.fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_action(this, ReviewPanelAction::ViewTargetCurrentFile, window, cx);
                    }))
                    .child("View current file"),
            );
        }
        box_el = box_el.child(actions);
    }

    box_el.into_any_element()
}

fn render_open_button<V: 'static>(
    path: &str,
    meta: &DiffFileMeta,
    line: Option<u32>,
    palette: HarnPalette,
    owner: gpui_kit::WeakEntity<V>,
    on_action: fn(&mut V, ReviewPanelAction, &mut Window, &mut Context<V>),
) -> AnyElement {
    let action = ReviewPanelAction::OpenInEditor {
        revision: meta.revision,
        file_key: meta.file_key.clone(),
        line,
    };

    let (id, label) = match line {
        Some(n) => ("diff-open-selected-line".to_owned(), format!("Open L{n}")),
        None => (format!("diff-open-file-{path}"), "Open".to_owned()),
    };
    h_flex()
        .id(id)
        .aria_label(label.clone())
        .test_support()
        .flex_shrink_0()
        .px_1p5()
        .py(px(2.))
        .rounded_md()
        .cursor_pointer()
        .text_size(px(11.))
        .text_color(palette.fg_2)
        .bg(palette.elevated_2)
        .hover(|s| s.bg(palette.hover).text_color(palette.fg))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = owner.update(cx, |view, cx| on_action(view, action.clone(), window, cx));
        })
        .child(label)
        .into_any_element()
}

fn render_diff_file_header(
    file: &DiffFile,
    meta: Option<&DiffFileMeta>,
    open: Option<AnyElement>,
    palette: HarnPalette,
    mono_font: SharedString,
) -> AnyElement {
    let (label, status_bg, status_fg) = match file.status() {
        DiffFileStatus::Added => ("added", palette.ready_bg, palette.ready_fg),
        DiffFileStatus::Deleted => ("deleted", palette.error_bg, palette.error_fg),
        DiffFileStatus::Renamed => ("renamed", palette.running_bg, palette.running_fg),
        DiffFileStatus::Copied => ("copied", palette.running_bg, palette.running_fg),
        DiffFileStatus::Conflicted => ("conflict", palette.decision_bg, palette.decision_fg),
        _ => ("modified", palette.running_bg, palette.running_fg),
    };
    let display_path: SharedString = match meta {
        Some(m) => m.display_label.clone(),
        None => match (file.original_path(), file.modified_path()) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
            _ => file.path().clone(),
        },
    };
    let (additions, deletions) = meta.map_or((file.additions(), file.deletions()), |m| {
        (m.additions, m.deletions)
    });
    let show_stats = !file.is_binary() && (additions > 0 || deletions > 0);

    h_flex()
        .w_full()
        .min_w_0()
        .h(px(26.))
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(status_bg)
                        .text_size(px(10.))
                        .font_medium()
                        .text_color(status_fg)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font.clone())
                        .text_size(px(12.))
                        .text_color(palette.fg)
                        .child(display_path),
                ),
        )
        .child(h_flex().flex_shrink_0().gap(px(8.)).when(show_stats, |el| {
            el.child(
                h_flex()
                    .id("diff-file-stats")
                    .aria_label(format!("+{additions} -{deletions}"))
                    .test_support()
                    .gap(px(4.))
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .child(
                        div()
                            .text_color(palette.diff_add_fg)
                            .child(format!("+{additions}")),
                    )
                    .child(
                        div()
                            .text_color(palette.diff_del_fg)
                            .child(format!("-{deletions}")),
                    ),
            )
        }))
        .children(open)
        .into_any_element()
}

fn render_diff_file_notice(
    file: &DiffFile,
    meta: Option<&DiffFileMeta>,
    palette: HarnPalette,
) -> Option<AnyElement> {
    let is_truncated = meta.is_some_and(|m| m.is_truncated) || file.is_truncated();
    let message = if file.is_binary() {
        "Binary file diff is not displayed."
    } else if is_truncated {
        "File diff truncated due to size limits."
    } else if file.status() == DiffFileStatus::Renamed {
        "Renamed without textual changes."
    } else if file.status() == DiffFileStatus::Added {
        "Empty file added."
    } else if file.status() == DiffFileStatus::Deleted {
        "Empty file deleted."
    } else if file.status() == DiffFileStatus::Modified {
        "No textual changes."
    } else {
        return None;
    };

    Some(
        div()
            .id("diff-file-notice")
            .aria_label(message)
            .test_support()
            .w_full()
            .px_3()
            .py(px(10.))
            .text_size(px(12.))
            .text_color(palette.fg_muted)
            .child(message)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::model::{DiffDocument, DiffFileData, DiffFileKind, DiffRevision};
    use super::build_diff_file_meta;

    #[test]
    fn build_diff_file_meta_preserves_distinct_entries_for_duplicate_display_paths() {
        let deleted = DiffFileData {
            status: DiffFileKind::Deleted,
            old_path: Some("src/dup.rs".to_owned()),
            new_path: None,
            additions: 0,
            deletions: 12,
            is_binary: false,
            is_truncated: true,
            hunks: Vec::new(),
        };
        let added = DiffFileData {
            status: DiffFileKind::Added,
            old_path: None,
            new_path: Some("src/dup.rs".to_owned()),
            additions: 99,
            deletions: 0,
            is_binary: false,
            is_truncated: false,
            hunks: Vec::new(),
        };
        let doc = DiffDocument::new(DiffRevision::initial(), vec![deleted, added]);
        let meta = build_diff_file_meta(&doc);
        let del_vp = doc
            .viewer_identity(0)
            .expect("deleted id")
            .primary_path
            .as_str();
        let add_vp = doc
            .viewer_identity(1)
            .expect("added id")
            .primary_path
            .as_str();
        assert_ne!(del_vp, add_vp);

        let del_entry = meta.get(del_vp).expect("deleted metadata present");
        assert_eq!(del_entry.display_label.as_ref(), "src/dup.rs");
        assert_eq!(del_entry.deletions, 12);
        assert!(del_entry.is_truncated);

        let add_entry = meta.get(add_vp).expect("added metadata present");
        assert_eq!(add_entry.display_label.as_ref(), "src/dup.rs");
        assert_eq!(add_entry.additions, 99);
        assert!(!add_entry.is_truncated);
    }
}
