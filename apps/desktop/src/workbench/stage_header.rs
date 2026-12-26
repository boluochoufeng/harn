//! Renders a shared tab strip and panel controls from lightweight thread metadata.

#[cfg(any(debug_assertions, test))]
use super::review::DiffHeaderStats;
use super::{WorkbenchContent, WorkbenchView};
use crate::catalog::Attention;
use crate::ui::{
    HarnPalette, PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, ThreadBadgeState,
    icon_action_button, render_status_glyph,
};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex};
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, DropdownMenu as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    WindowControlArea, div, px,
};
use harn_protocol::ThreadId;

/// Upper width bound for the collapsed-sidebar workspace breadcrumb so long branch names cannot
/// crowd out thread tabs and action controls.
const MAX_BREADCRUMB_WIDTH_PX: f32 = 180.0;

impl From<Attention> for ThreadBadgeState {
    fn from(a: Attention) -> Self {
        match a {
            Attention::Idle => Self::Idle,
            Attention::Running => Self::Running,
            Attention::Ready => Self::Ready,
            Attention::Error => Self::Error,
            Attention::NeedsDecision => Self::NeedsDecision,
        }
    }
}

enum TabId {
    Live(ThreadId),
    #[cfg(any(debug_assertions, test))]
    Fixture(String),
}
struct Tab {
    id: TabId,
    title: String,
    badge: ThreadBadgeState,
    nested: bool,
    selected: bool,
    provider: String,
}

impl WorkbenchView {
    pub(super) fn render_stage_header(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut tabs = Vec::new();
        let mut breadcrumb = None;
        let is_fixture;
        let diff_stats;
        match &self.content {
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(f) => {
                is_fixture = true;
                let (additions, deletions) = f.review.total_stats();
                diff_stats = Some(DiffHeaderStats {
                    additions,
                    deletions,
                    is_truncated: f.review.document().is_truncated(),
                    open_notes: 0,
                });
                if let Some(w) = f.catalog.workspace(&f.active_workspace_id) {
                    breadcrumb = Some(format!("{} / {}", f.catalog.project_name, w.branch));
                }
                for t in f.catalog.threads_for_workspace(&f.active_workspace_id) {
                    tabs.push(Tab {
                        id: TabId::Fixture(t.id.clone()),
                        title: t.title.clone(),
                        badge: t.state,
                        nested: false,
                        selected: f.active_thread_id == t.id,
                        provider: t.driver_label.clone(),
                    });
                }
            }
            WorkbenchContent::Live { .. } => {
                is_fixture = false;
                let status = self.daemon.status();
                let nav = &status.navigation;
                diff_stats = nav
                    .active_workspace
                    .as_ref()
                    .and_then(|ws| self.live_working_tree_header_stats(ws));
                if let Some(c) = &status.catalog
                    && let Some(id) = &nav.active_workspace
                {
                    if let Some(w) = c.workspace(id)
                        && let Some(project) = c.projects.iter().find(|p| p.id == w.project_id)
                    {
                        breadcrumb = Some(format!("{} / {}", project.name, w.branch_or_change));
                    }
                    let workspace_tabs = c.tabs(id);
                    let mixed_providers = workspace_tabs.windows(2).any(|pair| {
                        pair[0].0.provider_instance_id != pair[1].0.provider_instance_id
                    });
                    for (t, nested) in workspace_tabs {
                        tabs.push(Tab {
                            id: TabId::Live(t.id.clone()),
                            title: if t.title.trim().is_empty() {
                                "Untitled thread".to_owned()
                            } else {
                                t.title.clone()
                            },
                            badge: Attention::from(&t.status).into(),
                            nested,
                            selected: nav.active_thread() == Some(&t.id),
                            provider: if mixed_providers {
                                c.provider(&t.provider_instance_id)
                                    .map(|p| p.settings.label.clone())
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            },
                        });
                    }
                }
            }
        }
        let has_tabs = !tabs.is_empty();
        let multiple = tabs.len() > 1;
        let collapsed = !self.layout.sidebar().is_visible();
        let visible = self.layout.diff().is_visible();
        let active_workspace = self.daemon.status().navigation.active_workspace.is_some();
        let active_thread = self.daemon.status().navigation.active_thread();
        let composing_new = !is_fixture && active_workspace && active_thread.is_none();
        // Size to the tabs' intrinsic width while shrinking cleanly to scroll when tabs overflow.
        let strip = h_flex()
            .id("thread-tabs")
            .min_w_0()
            .gap(px(6.))
            .overflow_x_scroll()
            .children(tabs.into_iter().enumerate().map(|(idx, tab)| {
                let id = match &tab.id {
                    TabId::Live(id) => id.as_str(),
                    #[cfg(any(debug_assertions, test))]
                    TabId::Fixture(id) => id,
                };
                let label = format!(
                    "{} · {:?}{}",
                    tab.title,
                    tab.badge,
                    if tab.nested { " · Worker" } else { "" }
                );
                let menu = match &tab.id {
                    TabId::Live(id) => Some(Self::thread_menu(id, cx)),
                    #[cfg(any(debug_assertions, test))]
                    _ => None,
                };
                let row = h_flex()
                    .id(SharedString::from(format!("tab-{id}")))
                    .aria_label(label)
                    .test_support()
                    .h(px(28.))
                    .min_w(px(64.))
                    .max_w(px(240.))
                    .flex_shrink_0()
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(tab.selected, |el| el.bg(palette.active))
                    .hover(|s| s.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, window, cx| match &tab.id {
                        TabId::Live(id) => {
                            this.reset_navigation();
                            this.daemon.select_thread(id, cx);
                            this.focus_active_center(window, cx);
                        }
                        #[cfg(any(debug_assertions, test))]
                        TabId::Fixture(id) => {
                            window.focus(this.fixture().conversation.stage_focus(), cx);
                            this.select_thread(id, window, cx);
                        }
                    }))
                    .when(tab.nested, |el| {
                        el.pl(px(14.)).child(
                            Icon::new(LucideIcon::CornerDownRight)
                                .size(px(13.))
                                .text_color(palette.fg_muted),
                        )
                    })
                    .child(render_status_glyph(tab.badge, palette))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(if tab.selected {
                                palette.fg
                            } else {
                                palette.fg_muted
                            })
                            .child(tab.title),
                    )
                    .when(multiple && !tab.provider.is_empty(), |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("tab-provider-{idx}")))
                                .aria_label(tab.provider.clone())
                                .test_support()
                                .text_size(px(11.))
                                .truncate()
                                .text_color(palette.fg_muted)
                                .child(tab.provider),
                        )
                    })
                    .when(multiple && idx < 9, |el| {
                        let hint = (idx + 1).to_string();
                        el.child(
                            div()
                                .id(SharedString::from(format!("tab-shortcut-{idx}")))
                                .aria_label(hint.clone())
                                .test_support()
                                .text_size(px(11.))
                                .text_color(palette.fg_muted)
                                .child(hint),
                        )
                    });
                match menu {
                    Some(menu) => row.context_menu(menu).into_any_element(),
                    None => row.into_any_element(),
                }
            }));

        let mut left = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .when(collapsed, |el| {
                el.child(
                    icon_action_button("stage-open-sidebar", IconName::PanelLeftOpen, palette)
                        .test_support()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
                        ),
                )
                .when_some(breadcrumb, |el, text| {
                    el.child(
                        div()
                            .id("stage-breadcrumb")
                            .aria_label(text.clone())
                            .test_support()
                            .flex_shrink_0()
                            .max_w(px(MAX_BREADCRUMB_WIDTH_PX))
                            .text_size(px(12.))
                            .truncate()
                            .child(text),
                    )
                })
            })
            .when_some(self.return_label(), |el, label| {
                el.child(
                    icon_action_button("jump-back", LucideIcon::ArrowLeft, palette)
                        .aria_label(label)
                        .test_support()
                        .on_click(cx.listener(|this, _, window, cx| this.jump_back(window, cx))),
                )
            })
            .when(has_tabs, |el| el.child(strip));

        if !is_fixture && active_workspace {
            left =
                left.child(
                    h_flex()
                        .id("stage-new-tab")
                        .test_support()
                        .aria_label("New thread")
                        .size(px(28.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(composing_new, |el| el.bg(palette.active))
                        .hover(move |style| style.bg(palette.hover))
                        .on_click(cx.listener(|this, _, w, cx| this.new_thread(w, cx)))
                        .child(Icon::new(IconName::Plus).size(px(14.)).text_color(
                            if composing_new {
                                palette.fg
                            } else {
                                palette.fg_2
                            },
                        )),
                );
            // Kept outside the scrollable tab strip so its dropdown popup is never clipped.
            if let Some(id) = active_thread {
                left = left.child(
                    Button::new("thread-menu")
                        .compact()
                        .ghost()
                        .flex_shrink_0()
                        .icon(IconName::Ellipsis)
                        .accessibility_label("Thread actions")
                        .dropdown_menu(Self::thread_menu(id, cx)),
                );
            }
        }
        #[cfg(any(debug_assertions, test))]
        if is_fixture {
            left = left
                .child(icon_action_button("stage-new-tab", IconName::Plus, palette).rounded(px(7.)))
                .child(icon_action_button(
                    "stage-thread-actions",
                    IconName::Ellipsis,
                    palette,
                ));
        }

        let right = h_flex().flex_shrink_0().items_center().gap(px(6.)).child(
            h_flex()
                .id("stage-toggle-diff")
                .test_support()
                .flex_shrink_0()
                .h(px(28.))
                .px_2()
                .gap(px(6.))
                .rounded(px(7.))
                .border_1()
                .border_color(palette.border_strong)
                .when(visible, |el| el.bg(palette.active))
                .cursor_pointer()
                .hover(|s| s.bg(palette.hover))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_diff(window, cx)))
                .child(Icon::new(LucideIcon::FileDiff).size(px(13.)))
                .child(div().text_size(px(12.)).font_medium().child("Diff"))
                .when_some(diff_stats, |el, stats| {
                    el.when(
                        is_fixture || stats.additions > 0 || stats.deletions > 0,
                        |row| {
                            row.child(
                                h_flex()
                                    .gap_1()
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.5))
                                    .child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{}", stats.additions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("-{}", stats.deletions)),
                                    ),
                            )
                        },
                    )
                    .when(stats.is_truncated, |row| {
                        row.child(
                            div()
                                .id("stage-diff-truncated")
                                .test_support()
                                .px(px(4.))
                                .rounded(px(4.))
                                .bg(palette.decision_bg)
                                .text_size(px(10.))
                                .text_color(palette.decision_fg)
                                .child("Partial"),
                        )
                    })
                    .when(stats.open_notes > 0, |row| {
                        row.child(
                            div()
                                .id("stage-diff-notes")
                                .test_support()
                                .px(px(5.))
                                .rounded(px(4.))
                                .bg(palette.running_bg)
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(10.5))
                                .text_color(palette.running_fg)
                                .child(stats.open_notes.to_string()),
                        )
                    })
                }),
        );
        #[cfg(any(debug_assertions, test))]
        let right = right.when(is_fixture, |el| {
            el.child(
                icon_action_button("stage-add-side-pane", IconName::Plus, palette)
                    .test_support()
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_click(cx.listener(|this, _, window, cx| this.open_diff_panel(window, cx))),
            )
        });

        h_flex()
            .w_full()
            .h(px(PANE_HEADER_HEIGHT_PX))
            .flex_shrink_0()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .pl(px(if collapsed {
                TRAFFIC_LIGHT_INSET_PX
            } else {
                14.
            }))
            .pr(px(14.))
            .window_control_area(WindowControlArea::Drag)
            .child(left)
            .child(right)
            .into_any_element()
    }
}
