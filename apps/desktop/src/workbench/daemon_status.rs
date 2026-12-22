//! Center Daemon Status diagnostics view presenting `system.hello` and `system.status` data.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    WindowControlArea, div, px,
};
use harn_protocol::PROTOCOL_VERSION;

use super::WorkbenchView;
use super::chrome::{PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, icon_action_button};
use crate::daemon::{
    ConnectedSyncState, DaemonConnectionState, DaemonErrorReport, format_memory_rss,
};
use crate::layout::MIN_STAGE_WIDTH_PX;
use crate::theme::HarnPalette;

impl WorkbenchView {
    pub(super) fn render_daemon_status_page(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sidebar_collapsed = !self.layout.sidebar().is_visible();
        let header_pl = if sidebar_collapsed {
            px(TRAFFIC_LIGHT_INSET_PX)
        } else {
            px(14.)
        };

        let connection = self.daemon_state.connection();
        let can_connect = self.daemon_target.is_some() && self.daemon_bridge.is_some();
        let can_refresh = can_connect
            && matches!(
                connection,
                DaemonConnectionState::Connected {
                    sync: ConnectedSyncState::Idle,
                    ..
                }
            );
        let can_disconnect = self.daemon_bridge.is_some()
            && matches!(
                connection,
                DaemonConnectionState::Connected { .. } | DaemonConnectionState::Connecting
            );

        let (badge_label, badge_dot, badge_bg, badge_fg) = match connection {
            DaemonConnectionState::Connected {
                sync: ConnectedSyncState::Idle,
                ..
            } => (
                "Connected",
                palette.ready,
                palette.ready_bg,
                palette.ready_fg,
            ),
            DaemonConnectionState::Connected {
                sync: ConnectedSyncState::Refreshing,
                ..
            } => (
                "Refreshing",
                palette.running,
                palette.running_bg,
                palette.running_fg,
            ),
            DaemonConnectionState::Connecting => (
                "Connecting",
                palette.running,
                palette.running_bg,
                palette.running_fg,
            ),
            DaemonConnectionState::Error(_) => {
                ("Error", palette.error, palette.error_bg, palette.error_fg)
            }
            DaemonConnectionState::Disconnected => (
                "Disconnected",
                palette.idle,
                palette.elevated,
                palette.fg_muted,
            ),
        };

        let connect_label = match connection {
            DaemonConnectionState::Disconnected => "Connect",
            DaemonConnectionState::Connecting
            | DaemonConnectionState::Connected { .. }
            | DaemonConnectionState::Error(_) => "Reconnect",
        };

        let snapshot = match connection {
            DaemonConnectionState::Connected { snapshot, .. } => Some(snapshot),
            DaemonConnectionState::Disconnected
            | DaemonConnectionState::Connecting
            | DaemonConnectionState::Error(_) => None,
        };

        let socket_display = snapshot
            .map(|snap| snap.socket_path.display().to_string())
            .or_else(|| {
                self.daemon_state
                    .target_socket()
                    .map(|path| path.display().to_string())
            })
            .unwrap_or_else(|| "Unresolved".to_owned());

        let transport_display = format!("Unix socket · Desktop · protocol v{PROTOCOL_VERSION}");
        let version_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| format!("harnd v{}", snap.hello.harnd_version),
        );
        let host_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| format!("{} / {}", snap.hello.host_os, snap.hello.host_arch),
        );
        let event_seq_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| format!("seq {}", snap.hello.latest_event_seq),
        );
        let active_turns_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| snap.status.active_turns.to_string(),
        );
        let memory_rss_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| format_memory_rss(snap.status.memory_rss_bytes),
        );
        let cgroup_display = snapshot.map_or("—", |snap| {
            if snap.status.cgroup_available {
                "Available"
            } else {
                "Unavailable"
            }
        });

        let focus_counts = snapshot.map(|snap| snap.status.focus_counts);
        let focus_aria = focus_counts.map_or_else(
            || "—".to_owned(),
            |fc| {
                format!(
                    "needs_decision={} ready={} error={}",
                    fc.needs_decision, fc.ready, fc.error
                )
            },
        );

        let error_banner = match connection {
            DaemonConnectionState::Error(report) => {
                Some(self.render_daemon_error_banner(report, palette))
            }
            DaemonConnectionState::Disconnected
            | DaemonConnectionState::Connecting
            | DaemonConnectionState::Connected { .. } => None,
        };

        v_flex()
            .id("harn-daemon-status-page")
            .track_focus(&self.daemon_status_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.daemon_status_focus, cx);
                }),
            )
            .size_full()
            .min_w(px(MIN_STAGE_WIDTH_PX))
            .bg(palette.canvas)
            .child(
                h_flex()
                    .h(px(PANE_HEADER_HEIGHT_PX))
                    .w_full()
                    .pl(header_pl)
                    .pr(px(14.))
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .border_color(palette.border)
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .min_w_0()
                            .when(sidebar_collapsed, |el| {
                                el.child(
                                    icon_action_button(
                                        "daemon-open-sidebar",
                                        IconName::PanelLeftOpen,
                                        palette,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_sidebar(window, cx);
                                    })),
                                )
                            })
                            .child(
                                Icon::new(LucideIcon::Server)
                                    .size(px(14.))
                                    .text_color(palette.fg_2),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(palette.fg)
                                    .child("Daemon"),
                            )
                            .child(
                                h_flex()
                                    .id("daemon-status-badge")
                                    .aria_label(badge_label)
                                    .test_support()
                                    .h(px(22.))
                                    .px(px(8.))
                                    .gap(px(6.))
                                    .rounded_full()
                                    .bg(badge_bg)
                                    .child(div().size(px(6.)).rounded_full().bg(badge_dot))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_medium()
                                            .text_color(badge_fg)
                                            .child(badge_label),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("daemon-back-btn")
                            .aria_label("Back to conversation")
                            .test_support()
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(7.))
                            .border_1()
                            .border_color(palette.border_strong)
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_conversation_stage(window, cx);
                            }))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.fg)
                                    .child("Back"),
                            ),
                    ),
            )
            .child(
                div()
                    .id("daemon-status-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex().w_full().items_center().px(px(28.)).py(px(28.)).child(
                            v_flex()
                                .w_full()
                                .max_w(px(720.))
                                .gap(px(20.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .flex_wrap()
                                        .justify_between()
                                        .items_start()
                                        .gap(px(16.))
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w(px(220.))
                                                .gap(px(4.))
                                                .child(
                                                    div()
                                                        .text_size(px(18.))
                                                        .font_semibold()
                                                        .text_color(palette.fg)
                                                        .child("Local Daemon"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.fg_muted)
                                                        .child(
                                                            "Local harnd process health and Unix socket RPC diagnostics.",
                                                        ),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap(px(8.))
                                                .child(
                                                    action_button(
                                                        "daemon-connect-btn",
                                                        connect_label,
                                                        can_connect,
                                                        palette,
                                                    )
                                                    .when(can_connect, |el| {
                                                        el.on_click(cx.listener(|this, _, _, cx| {
                                                            this.connect_daemon(cx);
                                                        }))
                                                    })
                                                    .test_support(),
                                                )
                                                .child(
                                                    action_button_with_icon(
                                                        "daemon-refresh-btn",
                                                        "Refresh daemon status",
                                                        "Refresh",
                                                        LucideIcon::RefreshCw,
                                                        can_refresh,
                                                        palette,
                                                    )
                                                    .when(can_refresh, |el| {
                                                        el.on_click(cx.listener(|this, _, _, cx| {
                                                            this.refresh_daemon_status(cx);
                                                        }))
                                                    })
                                                    .test_support(),
                                                )
                                                .when(can_disconnect, |el| {
                                                    el.child(
                                                        action_button(
                                                            "daemon-disconnect-btn",
                                                            "Disconnect",
                                                            true,
                                                            palette,
                                                        )
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.disconnect_daemon(cx);
                                                        }))
                                                        .test_support(),
                                                    )
                                                }),
                                        ),
                                )
                                .when_some(error_banner, |el, banner| el.child(banner))
                                .child(
                                    v_flex()
                                        .w_full()
                                        .rounded(px(10.))
                                        .bg(palette.elevated)
                                        .border_1()
                                        .border_color(palette.border)
                                        .overflow_hidden()
                                        .child(self.render_mono_row(
                                            "daemon-row-socket",
                                            "Socket",
                                            socket_display,
                                            true,
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-transport",
                                            "Transport",
                                            transport_display,
                                            false,
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-version",
                                            "Daemon version",
                                            version_display,
                                            false,
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-host",
                                            "Host platform",
                                            host_display,
                                            false,
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-event-seq",
                                            "Event cursor",
                                            event_seq_display,
                                            false,
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-active-turns",
                                            "Active turns",
                                            active_turns_display,
                                            false,
                                            palette,
                                        ))
                                        .child(render_focus_counts_row(
                                            focus_counts,
                                            focus_aria,
                                            self.fonts.mono.clone(),
                                            palette,
                                        ))
                                        .child(self.render_mono_row(
                                            "daemon-row-memory-rss",
                                            "Memory (RSS)",
                                            memory_rss_display,
                                            false,
                                            palette,
                                        ))
                                        .child(self.render_text_row(
                                            "daemon-row-cgroup",
                                            "Linux cgroups v2",
                                            cgroup_display,
                                            palette,
                                        )),
                                ),
                        ),
                    ),
            )
    }

    fn render_daemon_error_banner(
        &self,
        report: &DaemonErrorReport,
        palette: HarnPalette,
    ) -> AnyElement {
        let category_label = DaemonErrorReport::category_label(report.category);

        v_flex()
            .id("daemon-error-banner")
            .test_support()
            .w_full()
            .px(px(14.))
            .py(px(12.))
            .gap(px(8.))
            .rounded(px(9.))
            .bg(palette.error_bg)
            .border_1()
            .border_color(palette.error.opacity(0.45))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        Icon::new(LucideIcon::CircleAlert)
                            .size(px(14.))
                            .text_color(palette.error),
                    )
                    .child(
                        div()
                            .id("daemon-error-category")
                            .aria_label(category_label)
                            .test_support()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(palette.canvas.opacity(0.45))
                            .border_1()
                            .border_color(palette.error.opacity(0.35))
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(palette.error_fg)
                            .child(category_label),
                    )
                    .child(
                        div()
                            .id("daemon-error-headline")
                            .aria_label(report.headline.clone())
                            .test_support()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(palette.error_fg)
                            .child(report.headline.clone()),
                    )
                    .when_some(report.version_mismatch, |el, mismatch| {
                        let text = format!(
                            "Client v{} · Server v{}",
                            mismatch.client_version, mismatch.server_version
                        );
                        el.child(
                            div()
                                .id("daemon-version-mismatch")
                                .aria_label(text.clone())
                                .test_support()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(palette.canvas.opacity(0.45))
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(11.))
                                .text_color(palette.error_fg)
                                .child(text),
                        )
                    })
                    .when_some(report.rpc_code, |el, code| {
                        let text = format!("RPC code {code}");
                        el.child(
                            div()
                                .id("daemon-rpc-code")
                                .aria_label(text.clone())
                                .test_support()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(palette.canvas.opacity(0.45))
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(11.))
                                .text_color(palette.error_fg)
                                .child(text),
                        )
                    }),
            )
            .child(
                div()
                    .id("daemon-error-detail")
                    .aria_label(report.detail.clone())
                    .test_support()
                    .w_full()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.5))
                    .text_color(palette.error_fg)
                    .child(report.detail.clone()),
            )
            .into_any_element()
    }

    fn render_mono_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: String,
        is_first: bool,
        palette: HarnPalette,
    ) -> AnyElement {
        row_shell(label, is_first, palette)
            .child(
                div()
                    .id(id)
                    .aria_label(value.clone())
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(12.))
                    .text_color(palette.fg)
                    .child(value),
            )
            .into_any_element()
    }

    fn render_text_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: &'static str,
        palette: HarnPalette,
    ) -> AnyElement {
        row_shell(label, false, palette)
            .child(
                div()
                    .id(id)
                    .aria_label(value)
                    .test_support()
                    .text_size(px(12.5))
                    .text_color(palette.fg)
                    .child(value),
            )
            .into_any_element()
    }
}

fn row_shell(label: &'static str, is_first: bool, palette: HarnPalette) -> gpui_kit::Div {
    h_flex()
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .gap(px(16.))
        .justify_between()
        .when(!is_first, |el| {
            el.border_t_1().border_color(palette.border_subtle)
        })
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.5))
                .text_color(palette.fg_muted)
                .child(label),
        )
}

fn render_focus_counts_row(
    counts: Option<harn_protocol::FocusCounts>,
    aria_label: String,
    mono_font: SharedString,
    palette: HarnPalette,
) -> AnyElement {
    let body = match counts {
        Some(fc) => h_flex()
            .id("daemon-row-focus-counts")
            .aria_label(aria_label)
            .test_support()
            .gap(px(6.))
            .flex_wrap()
            .justify_end()
            .child(focus_pill(
                "Needs decision",
                fc.needs_decision,
                palette.decision_bg,
                palette.decision_fg,
                mono_font.clone(),
            ))
            .child(focus_pill(
                "Ready",
                fc.ready,
                palette.ready_bg,
                palette.ready_fg,
                mono_font.clone(),
            ))
            .child(focus_pill(
                "Error",
                fc.error,
                palette.error_bg,
                palette.error_fg,
                mono_font,
            ))
            .into_any_element(),
        None => div()
            .id("daemon-row-focus-counts")
            .aria_label(aria_label)
            .test_support()
            .font_family(mono_font)
            .text_size(px(12.))
            .text_color(palette.fg)
            .child("—")
            .into_any_element(),
    };

    row_shell("Focus counts", false, palette)
        .child(body)
        .into_any_element()
}

fn focus_pill(
    label: &'static str,
    count: u32,
    bg: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
    mono_font: SharedString,
) -> impl IntoElement {
    h_flex()
        .px(px(7.))
        .py(px(2.))
        .gap(px(4.))
        .rounded_full()
        .bg(bg)
        .text_size(px(11.))
        .text_color(fg)
        .child(label)
        .child(
            div()
                .font_family(mono_font)
                .font_semibold()
                .child(count.to_string()),
        )
}

fn action_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    palette: HarnPalette,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .aria_label(label)
        .h(px(30.))
        .px(px(11.))
        .rounded(px(7.))
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.elevated)
        .when(enabled, |el| {
            el.cursor_pointer().hover(|style| style.bg(palette.hover))
        })
        .when(!enabled, |el| el.opacity(0.45))
        .child(
            div()
                .text_size(px(12.))
                .font_medium()
                .text_color(palette.fg)
                .child(label),
        )
}

fn action_button_with_icon(
    id: &'static str,
    aria_label: &'static str,
    label: &'static str,
    icon: LucideIcon,
    enabled: bool,
    palette: HarnPalette,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .aria_label(aria_label)
        .h(px(30.))
        .px(px(11.))
        .gap(px(6.))
        .rounded(px(7.))
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.elevated)
        .when(enabled, |el| {
            el.cursor_pointer().hover(|style| style.bg(palette.hover))
        })
        .when(!enabled, |el| el.opacity(0.45))
        .child(Icon::new(icon).size(px(12.5)).text_color(palette.fg_2))
        .child(
            div()
                .text_size(px(12.))
                .font_medium()
                .text_color(palette.fg)
                .child(label),
        )
}
