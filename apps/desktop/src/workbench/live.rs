//! Presents committed local workspaces, thread metadata and read-only connection states.

use super::sidebar::{ThreadRow, WorkspaceRow, WorkspaceThreads};
use super::{PaneId, WorkbenchView};
use crate::conversation::{LiveReader, ReadingAction, Visibility};
use crate::daemon::DaemonConnectionState;
use crate::daemon::{HistoryMode, Operation};
use crate::ui::{HarnPalette, render_spinning_icon};
use gpui_kit::Focusable as _;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::component::{
    WindowExt as _,
    input::{InputEvent, InputState},
};
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, DropdownMenu as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, div, px,
};
use gpui_kit::{AppContext as _, ClipboardItem, Window};
use harn_protocol::{MarkReadMode, ThreadMarkReadParams};

/// Keeps live titles readable without truncating logical tree depth.
const MAX_DEPTH: usize = 4;

impl WorkbenchView {
    pub(super) fn live_rows(&self, palette: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let status = self.daemon.status();
        let Some(c) = &status.catalog else {
            return div().into_any_element();
        };
        let nav = &status.navigation;
        let mut list = v_flex().w_full().gap_1();
        for p in &c.projects {
            let collapsed = nav.collapsed_projects.contains(&p.id);
            let project = p.id.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("project-row-{project}")))
                    .aria_label(p.name.clone())
                    .test_support()
                    .w_full()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let set = &mut this.daemon.navigation_mut().collapsed_projects;
                        if !set.remove(&project) {
                            set.insert(project.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(13.))
                        .text_color(palette.fg_muted),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .font_semibold()
                            .flex_1()
                            .min_w_0()
                            .child(p.name.clone()),
                    )
                    .child(Self::project_menu(&p.id, cx)),
            );
            if collapsed {
                continue;
            }
            for (w, depth) in c.tree(&p.id) {
                let id = w.id.clone();
                let workspace_tabs = c.tabs(&id);
                let ws_collapsed =
                    !workspace_tabs.is_empty() && nav.collapsed_workspaces.contains(&id);
                let threads = if workspace_tabs.is_empty() {
                    WorkspaceThreads::Empty
                } else if ws_collapsed {
                    WorkspaceThreads::Collapsed {
                        count: workspace_tabs.len(),
                        toggle: id.clone(),
                    }
                } else {
                    WorkspaceThreads::Expanded {
                        toggle: Some(id.clone()),
                    }
                };
                let is_active_ws = nav.active_workspace.as_ref() == Some(&id);
                let active_thread = nav.active_thread();
                let visual_depth = depth.min(MAX_DEPTH);
                let row = WorkspaceRow {
                    id: id.as_str(),
                    title: c.title(w),
                    branch: &w.branch_or_change,
                    is_root: c.is_root(w),
                    threads,
                    visual_depth,
                    selected: is_active_ws && (active_thread.is_none() || ws_collapsed),
                    state: c.attention(&id).into(),
                };
                let row_group = SharedString::from(format!("ws-row-group-{id}"));
                let click_ws_id = id.clone();
                list = list.child(
                    self.workspace_row(row, palette, cx)
                        .test_support()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reset_navigation();
                            this.daemon.select_workspace(&click_ws_id, cx);

                            this.layout.set_focused_pane(PaneId::Sidebar);
                            window.focus(&this.sidebar_focus, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_shrink_0()
                                .opacity(0.)
                                .group_hover(row_group, |s| s.opacity(1.))
                                .child(
                                    Button::new(format!("workspace-menu-{}", w.id))
                                        .compact()
                                        .ghost()
                                        .icon(IconName::Ellipsis)
                                        .accessibility_label("Workspace actions")
                                        .dropdown_menu(Self::workspace_menu(&p.id, &w.id, cx)),
                                ),
                        )
                        .context_menu(Self::workspace_menu(&p.id, &w.id, cx)),
                );
                if !ws_collapsed {
                    for (t, nested) in workspace_tabs {
                        let tid = t.id.clone();
                        let ws_id = id.clone();
                        let title = if t.title.trim().is_empty() {
                            "Untitled thread"
                        } else {
                            t.title.as_str()
                        };
                        let thread_group =
                            SharedString::from(format!("sidebar-thread-group-{tid}"));
                        let thread_row = ThreadRow {
                            id: tid.as_str(),
                            title,
                            workspace_depth: visual_depth,
                            nested,
                            selected: is_active_ws && active_thread == Some(&tid),
                            state: crate::catalog::Attention::from(&t.status).into(),
                        };
                        let click_tid = tid.clone();
                        list = list.child(
                            self.sidebar_thread_row(thread_row, palette)
                                .test_support()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.reset_navigation();
                                    this.daemon.select_workspace_thread(&ws_id, &click_tid, cx);
                                    this.focus_active_center(window, cx);
                                }))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .opacity(0.)
                                        .group_hover(thread_group, |s| s.opacity(1.))
                                        .child(
                                            Button::new(format!("sidebar-thread-menu-{tid}"))
                                                .compact()
                                                .ghost()
                                                .icon(IconName::Ellipsis)
                                                .accessibility_label(format!(
                                                    "Thread actions for {title}"
                                                ))
                                                .dropdown_menu(Self::thread_menu(&tid, cx)),
                                        ),
                                )
                                .context_menu(Self::thread_menu(&tid, cx)),
                        );
                    }
                }
            }
        }
        list.into_any_element()
    }

    fn live_row(
        &mut self,
        index: usize,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cards = self.worker_cards(index, palette, cx);
        let approval = self.approval_card(index, palette, cx);
        let super::WorkbenchContent::Live { reader, .. } = &mut self.content else {
            return div().into_any_element();
        };
        let pending = reader.pending_row(index);
        let row = reader.row(
            index,
            &self.daemon.status().timeline,
            approval,
            cards,
            palette,
            cx,
        );
        if pending {
            v_flex()
                .w_full()
                .items_center()
                .gap_2()
                .children(self.pending_prompt(palette))
                .child(row)
                .into_any_element()
        } else {
            row
        }
    }

    pub(super) fn render_live_stage(
        &self,
        focus: &FocusHandle,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.daemon.status();
        let nav = &status.navigation;
        let stage_focus = focus.clone();
        let view = cx.weak_entity();
        // The message scroller consumes wheel events during capture, before bubbling.
        let wheel = gpui_kit::canvas(
            |bounds, w, _| w.insert_hitbox(bounds, Default::default()),
            move |_, hitbox, w, _| {
                w.on_mouse_event(move |_: &gpui_kit::ScrollEvent, phase, w, cx| {
                    if phase == gpui_kit::DispatchPhase::Capture && hitbox.should_handle_scroll(w) {
                        let _ = view.update(cx, |this, cx| {
                            this.cancel_restore();
                            if this.reader_mut().is_some_and(|r| r.has_selection()) {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        let mut stage = v_flex()
            .id("live-stage")
            .test_support()
            .size_full()
            .bg(palette.canvas)
            .track_focus(focus)
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.cancel_restore()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.layout.set_focused_pane(PaneId::Stage);
                    if !window.default_prevented() && !stage_focus.contains_focused(window, cx) {
                        window.focus(&stage_focus, cx);
                    }
                }),
            )
            .child(wheel)
            .child(self.render_stage_header(palette, cx));
        if !status.synced {
            let (message, offline) = match status.connection() {
                DaemonConnectionState::Connecting => (
                    status
                        .retry_label()
                        .unwrap_or_else(|| "Connecting to harnd…".to_owned()),
                    false,
                ),
                DaemonConnectionState::Connected { .. } => {
                    ("Synchronizing workspaces…".to_owned(), false)
                }
                DaemonConnectionState::Error(e) => (status.failure_label(e), true),
                DaemonConnectionState::Disconnected if self.daemon.stopped_by_user(cx) => {
                    ("Stopped by user".to_owned(), true)
                }
                DaemonConnectionState::Disconnected => ("Disconnected".to_owned(), true),
            };
            let message = if status.catalog.is_some() {
                format!(
                    "{message} · {}read-only",
                    if offline { "Offline · " } else { "" }
                )
            } else {
                message
            };
            let banner_button = |id: &'static str, label: &'static str| {
                h_flex()
                    .id(id)
                    .aria_label(label)
                    .test_support()
                    .flex_shrink_0()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .bg(palette.elevated)
                    .text_color(palette.fg)
                    .font_medium()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.hover))
                    .child(label)
            };
            let (banner_bg, banner_bd, banner_fg, banner_icon) = if offline {
                (
                    palette.error_bg,
                    palette.error_bd,
                    palette.error_fg,
                    Icon::new(LucideIcon::TriangleAlert)
                        .size(px(13.))
                        .text_color(palette.error_fg)
                        .into_any_element(),
                )
            } else {
                (
                    palette.decision_bg,
                    palette.decision_bd,
                    palette.decision_fg,
                    render_spinning_icon(LucideIcon::RefreshCw, px(13.), palette.decision_fg),
                )
            };
            stage = stage.child(
                h_flex()
                    .id("live-connection")
                    .aria_label(message.clone())
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .bg(banner_bg)
                    .border_b_1()
                    .border_color(banner_bd)
                    .text_size(px(12.))
                    .text_color(banner_fg)
                    .child(banner_icon)
                    .child(div().flex_1().min_w_0().truncate().child(message))
                    .child(banner_button("live-diagnostics", "Daemon Status").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_settings(super::settings::Tab::Daemon, window, cx)
                        }),
                    ))
                    .when(status.retry_label().is_some(), |el| {
                        el.child(
                            banner_button("live-disconnect", "Disconnect")
                                .on_click(cx.listener(|this, _, _, cx| this.disconnect_daemon(cx))),
                        )
                    })
                    .when(offline && self.daemon.can_quick_refresh(), |el| {
                        if self.daemon.stopped_by_user(cx) {
                            el.child(banner_button("live-start", "Start Local Daemon").on_click(
                                cx.listener(|this, _, _, cx| this.daemon.start_local_daemon(cx)),
                            ))
                        } else {
                            el.child(
                                banner_button("live-reconnect", "Reconnect").on_click(
                                    cx.listener(|this, _, _, cx| this.connect_daemon(cx)),
                                ),
                            )
                        }
                    }),
            );
        }
        let Some(c) = &status.catalog else {
            return stage.into_any_element();
        };
        let mut body = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .text_size(px(13.))
            .text_color(palette.fg_muted);
        if nav
            .active_workspace
            .as_ref()
            .and_then(|id| c.workspace(id))
            .is_some()
        {
            if let Some(t) = nav.active_thread().and_then(|id| c.thread(id)) {
                let super::WorkbenchContent::Live { reader, .. } = &self.content else {
                    unreachable!("live stage owns a reader")
                };
                if self.navigation.unavailable.as_ref() == Some(&t.id) {
                    let message = "Receiving message is no longer available.";
                    body = body.child(
                        h_flex()
                            .id("navigation-turn-error")
                            .test_support()
                            .aria_label(message)
                            .px_6()
                            .py_2()
                            .gap_2()
                            .child(div().flex_1().text_color(palette.error_fg).child(message))
                            .child(
                                super::composing::button(
                                    "navigation-dismiss-error",
                                    "Dismiss",
                                    palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.navigation.unavailable = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                }
                let timeline = status.timeline.get(&t.id);
                if let Some(error) = status.history_error(&t.id) {
                    let id = t.id.clone();
                    let mut notice = h_flex()
                        .px_6()
                        .py_2()
                        .gap_2()
                        .border_b_1()
                        .border_color(palette.border)
                        .id("live-history-error")
                        .aria_label(error.to_owned())
                        .test_support()
                        .child(
                            div()
                                .flex_1()
                                .child(format!("Unable to load history · {error}")),
                        );
                    if status.synced {
                        notice = notice.child(
                            div()
                                .id("live-history-retry")
                                .test_support()
                                .cursor_pointer()
                                .child("Retry")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.daemon.retry_history(&id, cx);
                                    cx.notify();
                                })),
                        );
                    }
                    body = body.child(notice);
                } else if status.is_recovering(&t.id) {
                    body = body.child(
                        div()
                            .id("live-recovery")
                            .test_support()
                            .px_6()
                            .py_2()
                            .border_b_1()
                            .border_color(palette.border)
                            .child("Catching up on history…"),
                    );
                } else if timeline
                    .is_none_or(|t| t.coverage() == crate::timeline::HistoryCoverage::Unloaded)
                {
                    body = body.child(
                        div()
                            .px_6()
                            .py_6()
                            .id("live-history-loading")
                            .test_support()
                            .child(if status.synced {
                                "Loading conversation…"
                            } else {
                                "History is unavailable offline."
                            }),
                    );
                } else if reader.is_empty() {
                    body = body.child(
                        div()
                            .px_6()
                            .py_6()
                            .id("live-empty-thread")
                            .test_support()
                            .child("No messages yet."),
                    );
                }
                body = body.children(reader.find_bar(
                    status.page_mode() == Some(HistoryMode::Search),
                    palette,
                    cx,
                ));
                if !reader.is_empty() {
                    let list = crate::conversation::reading_scroller(
                        reader.scroller(),
                        palette,
                        Self::live_row,
                        reader.layout(),
                        cx,
                    );
                    body = body
                        .child(reader.container(list, palette, cx))
                        .children(reader.dock());
                }
            } else if let Some(prompt) = self.pending_prompt(palette) {
                body = body.child(
                    v_flex()
                        .id("pending-container")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(prompt),
                );
            } else {
                body = body.child(self.new_canvas(palette, cx));
            }
        } else if c.projects.is_empty() && status.synced {
            body = body.child(self.onboarding(&c.provider_instances, palette, cx));
        } else if c.projects.is_empty() {
            body = body.child(div().px_6().py_6().child("No local projects"));
        } else {
            body = body.child(div().px_6().py_6().child("No workspaces available."));
        }
        let super::WorkbenchContent::Live { reader, .. } = &self.content else {
            unreachable!()
        };
        stage
            .child(body)
            .children(self.worker_footer(palette, cx))
            .children(self.queue_band(palette, cx))
            .child(
                self.question_dock(palette, cx)
                    .unwrap_or_else(|| self.live_composer(palette, cx)),
            )
            .children(reader.selection_overlay(palette, cx))
            .into_any_element()
    }
}

impl WorkbenchView {
    pub(super) fn reader_mut(&mut self) -> Option<&mut LiveReader> {
        match &mut self.content {
            super::WorkbenchContent::Live { reader, .. } => Some(reader),
            #[cfg(any(debug_assertions, test))]
            _ => None,
        }
    }

    pub(super) fn mount_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let Some(reader) = self.reader_mut() else {
            return;
        };
        reader.bind(std::rc::Rc::new(move |action, w, cx| {
            let _ = weak.update(cx, |this, cx| this.reading_action(action, w, cx));
        }));
        let list = reader.scroller().clone();
        self._subscriptions
            .push(cx.observe(&list, |_, _, cx| cx.notify()));
        self._subscriptions
            .push(cx.observe_window_activation(window, |this, w, cx| {
                if w.is_window_active() {
                    this.daemon.receipts().retry_failed();
                }
                cx.notify();
            }));
        self._subscriptions
            .push(cx.observe_window_visibility(window, |_, _, _, cx| cx.notify()));
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open()
            || window.has_active_dialog(cx)
            || self.modal.is_some()
            || self.batch_visible()
            || crate::ui::composing(window, cx)
            || self.daemon.status().navigation.active_thread().is_none()
        {
            return;
        }
        self.cancel_navigation();
        let Some(reader) = self.reader_mut() else {
            return;
        };
        if let Some(input) = reader.find_input() {
            window.focus(&input.read(cx).focus_handle(cx), cx);
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
        let sub = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { shift, .. } if !crate::ui::composing(window, cx) => {
                this.reading_action(ReadingAction::FindStep(!*shift), window, cx)
            }
            _ => {}
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        reader.start_find(input, sub, cx);
        cx.notify();
    }

    pub(super) fn reading_action(
        &mut self,
        action: ReadingAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            action,
            ReadingAction::Jump(_)
                | ReadingAction::Earlier
                | ReadingAction::SearchAll
                | ReadingAction::FindStep(_)
        ) {
            self.cancel_navigation();
        }
        let Some(reader) = self.reader_mut() else {
            return;
        };
        match action {
            ReadingAction::Selection(source, report) => reader.selected(source, report, cx),
            ReadingAction::DismissSelection => {
                reader.dismiss_selection();
            }
            ReadingAction::UseSelection(snapshot, command) => {
                if let Some((thread, turn, text)) = reader.take_selected(&snapshot, cx)
                    && self.daemon.status().navigation.active_thread() == Some(&thread)
                {
                    self.use_selection(command, thread, turn, text, w, cx);
                }
            }
            ReadingAction::Toggle(t, k, value) => reader.toggle(t, k, value, cx),
            ReadingAction::Earlier => {
                reader.remember_anchor(cx);
                self.daemon.load_earlier(HistoryMode::Earlier, cx);
            }
            ReadingAction::SearchAll => self.daemon.load_earlier(HistoryMode::Search, cx),
            ReadingAction::StopSearch => self.daemon.cancel_search(),
            ReadingAction::FindStep(forward) => reader.find_step(forward, cx),
            ReadingAction::CloseFind => {
                reader.close_find(cx);
                self.daemon.cancel_search();
                self.focus_active_center(w, cx);
            }
            ReadingAction::Jump(key) => {
                reader.show_rail(false);
                reader.hover_rail(false);
                reader.jump(&key, cx);
            }
            ReadingAction::Rail(show) => reader.show_rail(show),
            ReadingAction::HoverRail(hover) => reader.hover_rail(hover),
            ReadingAction::CopyTurn(id, key) => {
                if let Some(text) = reader.response_markdown(&key) {
                    self.reading_action(ReadingAction::Copy(id, text), w, cx);
                }
                return;
            }
            ReadingAction::Copy(id, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                reader.copied(Some(id));
                self.copy_feedback = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1200))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(reader) = this.reader_mut() {
                            reader.copied(None);
                            cx.notify();
                        }
                    });
                }));
            }
            ReadingAction::OpenTurnReview {
                workspace_id,
                paths,
            } => {
                self.open_turn_review_diff(workspace_id, paths, w, cx);
                return;
            }
            ReadingAction::OpenEditLine(turn, row, target) => {
                /// Keeps the source line visible briefly as focus moves into the inspector.
                const LINE_FEEDBACK: std::time::Duration = std::time::Duration::from_millis(600);
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINE_FEEDBACK).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(reader) = this.reader_mut() {
                            reader.set_edit_feedback(None);
                            cx.notify();
                        }
                    });
                });
                reader.set_edit_feedback(Some((turn, row, task)));
                self.navigate_live_diff_target(target, w, cx);
                return;
            }
            ReadingAction::OpenDiffTarget(target) => {
                self.navigate_live_diff_target(target, w, cx);
                return;
            }
            ReadingAction::Layout(id, key, bounds, prompt, seq) => {
                if self.settings_open()
                    || self.daemon.status().navigation.active_thread() != Some(&id)
                {
                    return;
                }
                let Some(reader) = self.reader_mut() else {
                    return;
                };
                if reader.breadcrumb(&key, bounds, prompt, cx) {
                    cx.notify();
                }
                if let Some(seq) = seq {
                    let intersects = reader.tail_visible(&key, bounds, cx);
                    self.acknowledge(id, seq, intersects, w, cx);
                }
                return;
            }
        }
        cx.notify();
    }

    fn acknowledge(
        &mut self,
        id: harn_protocol::ThreadId,
        seq: harn_protocol::EventSeq,
        intersects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.daemon.status();
        let Some(thread) = model.catalog.as_ref().and_then(|c| c.thread(&id)) else {
            return;
        };
        let Some(timeline) = model.timeline.get(&id) else {
            return;
        };
        let visibility = Visibility {
            live: matches!(self.content, super::WorkbenchContent::Live { .. }),
            active: window.is_window_active(),
            visible: window.is_visible(),
            conversation: !self.settings_open(),
            blocked: window.has_active_dialog(cx)
                || self.modal.is_some()
                || self.batch_visible()
                || self.diff_is_overlay(),
            selected: model.navigation.active_thread(),
            connected: matches!(model.connection(), DaemonConnectionState::Connected { .. }),
            synced: model.synced,
            recovering: model.is_recovering(&id),
            status: &thread.status,
            timeline,
            intersects,
        };
        let session = model.session;
        if !visibility.eligible(&id, seq) || !self.daemon.receipts().begin(&id, seq) {
            return;
        }
        let params = ThreadMarkReadParams {
            thread_id: id.clone(),
            mode: MarkReadMode::VisibleCompletion { completed_seq: seq },
        };
        let Some((_, rx)) = self
            .daemon
            .request(Operation::Write, move |handle| async move {
                handle.thread_mark_read(&params).await
            })
        else {
            self.daemon.receipts().finish(id, seq, None);
            return;
        };
        cx.spawn(async move |this, cx| {
            let outcome = rx
                .await
                .ok()
                .and_then(Result::ok)
                .map(|result| result.outcome);
            let _ = this.update(cx, |this, cx| {
                if this.daemon.status().session != session {
                    return;
                }
                this.daemon.receipts().finish(id, seq, outcome);
                if outcome == Some(harn_protocol::MarkReadOutcome::Superseded) {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl WorkbenchView {
    fn onboarding(
        &self,
        instances: &[harn_protocol::ProviderInstance],
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::{
            accounts::{Detection, card},
            composing::button,
        };
        let project = card(p)
            .id("onboarding-project-card")
            .test_support()
            .p_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .font_semibold()
                            .text_size(px(15.))
                            .child("Add a Project"),
                    )
                    .child(
                        button("onboarding-add-project-btn", "+ Add Project", p)
                            .bg(p.ink_bg)
                            .text_color(p.ink_fg)
                            .on_click(cx.listener(|this, _, w, cx| this.open_add_project(w, cx))),
                    ),
            )
            .child(
                div()
                    .text_color(p.fg_2)
                    .child("Choose a local folder to start working with its files and history."),
            );
        let empty = instances.is_empty();
        let mut providers = card(p)
            .id("onboarding-provider-card")
            .test_support()
            .p_4()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .font_semibold()
                            .text_size(px(15.))
                            .child("Configure an Agent Provider"),
                    )
                    .child(div().flex_1())
                    .when(empty, |el| {
                        el.child(button("onboarding-refresh-btn", "Refresh", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.daemon.load_driver_discovery(true, cx);
                                cx.notify()
                            }),
                        ))
                    })
                    .child(
                        button(
                            "onboarding-manage-btn",
                            if empty {
                                "Open Providers"
                            } else {
                                "Manage Providers"
                            },
                            p,
                        )
                        .bg(p.elevated_2)
                        .on_click(cx.listener(|this, _, w, cx| this.manage_providers(w, cx))),
                    ),
            );
        if empty {
            providers = providers.children(
                harn_protocol::driver_descriptors()
                    .into_iter()
                    .map(|d| self.driver_row(d, Detection::Onboarding, p, cx)),
            );
        } else {
            for inst in instances {
                providers = providers
                    .child(
                        h_flex()
                            .gap_2()
                            .border_t_1()
                            .border_color(p.border)
                            .pt_2()
                            .child(div().flex_1().min_w_0().child(inst.settings.label.clone()))
                            .child(self.attention(inst).badge(p)),
                    )
                    .children(self.account_help(inst, p, cx));
            }
        }
        v_flex()
            .id("live-onboarding")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .flex_shrink_0()
                    .p_5()
                    .gap_3()
                    .text_color(p.fg)
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_semibold()
                            .child("Welcome to Harn"),
                    )
                    .child(
                        div()
                            .text_color(p.fg_muted)
                            .child("Set up your project and agent in either order."),
                    )
                    .child(project)
                    .child(providers),
            )
            .into_any_element()
    }
}
