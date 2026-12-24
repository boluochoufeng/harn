//! Renders live daemon diagnostics and local lifecycle controls inside Settings.

use super::WorkbenchView;
use crate::daemon::{
    ConnectedSyncState, DaemonConnectionState, DaemonErrorReport, format_memory_rss,
};
use crate::env::LaunchEnvSource;
use crate::ui::HarnPalette;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{LaunchOrigin, PROTOCOL_VERSION};

impl WorkbenchView {
    /// Binds diagnostics and lifecycle controls to the current subscription.
    pub(super) fn daemon_settings(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let daemon = &self.daemon;
        let mono_font = self.fonts.mono.clone();
        let status = daemon.status();
        let connection = status.connection();
        let can_connect = daemon.can_connect();
        let can_refresh = daemon.can_refresh();
        let can_disconnect = daemon.can_disconnect();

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

        let badge_label = match connection {
            DaemonConnectionState::Error(report) => status.failure_label(report),
            _ => status
                .retry_label()
                .unwrap_or_else(|| badge_label.to_owned()),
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
            .map(|snap| snap.hello.daemon.socket_path.clone())
            .or_else(|| {
                status
                    .target_socket()
                    .map(|path| path.display().to_string())
            })
            .unwrap_or_else(|| "Unresolved".to_owned());

        let transport_display = format!("Unix socket · Desktop · protocol v{PROTOCOL_VERSION}");
        let version_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| format!("harnd v{}", snap.hello.daemon.version),
        );
        let host_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| {
                format!(
                    "{} / {}",
                    snap.hello.daemon.host_os, snap.hello.daemon.host_arch
                )
            },
        );
        let event_seq_display = snapshot.map_or_else(
            || "—".to_owned(),
            |snap| {
                format!(
                    "seq {}",
                    status.event_cursor().unwrap_or(snap.hello.latest_event_seq)
                )
            },
        );
        let counters = snapshot.and_then(|s| s.status.as_ref());
        let active_turns_display =
            counters.map_or_else(|| "—".to_owned(), |snap| snap.active_turns.to_string());
        let memory_rss_display = counters.map_or_else(
            || "—".to_owned(),
            |snap| format_memory_rss(snap.memory_rss_bytes),
        );
        let cgroup_display = counters.map_or("—", |snap| match snap.cgroup_available {
            Some(true) => "Available",
            Some(false) => "Unavailable",
            None => "Unsupported",
        });

        let identity_rows = snapshot.into_iter().flat_map(|snap| {
            let daemon = &snap.hello.daemon;
            [
                (
                    "daemon-row-instance",
                    "Instance ID",
                    daemon.instance_id.to_string(),
                ),
                ("daemon-row-pid", "Process ID", daemon.pid.to_string()),
                (
                    "daemon-row-data-dir",
                    "Data directory",
                    daemon.data_dir.clone(),
                ),
                (
                    "daemon-row-executable",
                    "Executable",
                    daemon.executable_path.clone(),
                ),
                (
                    "daemon-row-ws",
                    "WebSocket",
                    daemon
                        .ws_listen
                        .clone()
                        .unwrap_or_else(|| "Disabled".into()),
                ),
                (
                    "daemon-row-origin",
                    "Launch origin",
                    daemon.launch_origin.to_string(),
                ),
                ("daemon-row-logging", "Logging", daemon.logging.to_string()),
            ]
        });

        let focus_counts = status
            .catalog
            .as_ref()
            .filter(|_| status.synced)
            .map(|catalog| catalog.focus_counts())
            .or_else(|| counters.map(|snap| snap.focus_counts));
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
            DaemonConnectionState::Error(report) => Some(render_daemon_error_banner(
                report,
                mono_font.clone(),
                palette,
            )),
            DaemonConnectionState::Disconnected | DaemonConnectionState::Connecting => None,
            DaemonConnectionState::Connected { .. } => status
                .status_error
                .as_ref()
                .map(|report| render_daemon_error_banner(report, mono_font.clone(), palette)),
        };

        let source = match &status.launch_source {
            Some(LaunchEnvSource::Inherited) => "Inherited".into(),
            Some(LaunchEnvSource::LoginShell { shell }) => {
                format!("Login shell · {}", shell.display())
            }
            Some(LaunchEnvSource::Fallback { reason }) => format!("Fallback · {reason}"),
            None => "—".into(),
        };
        let local = daemon.local();
        let stopping = daemon.stopping();
        let stopped = daemon.stopped_by_user(cx);
        let badge_label = if stopping {
            "Stopping…".into()
        } else if stopped {
            "Stopped by user".into()
        } else {
            badge_label
        };
        let mut buttons = h_flex().w_full().flex_wrap().gap_2();
        let confirming = snapshot
            .is_some_and(|s| self.settings.confirm.as_ref() == Some(&s.hello.daemon.instance_id));
        if local && snapshot.is_some() {
            buttons = buttons
                .child(
                    action_button("daemon-stop-btn", "Stop Local Daemon", can_refresh, palette)
                        .when(can_refresh, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| {
                                this.settings.confirm = None;
                                this.daemon.stop_local_daemon();
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    action_button(
                        "daemon-restart-btn",
                        "Restart Local Daemon",
                        can_refresh,
                        palette,
                    )
                    .when(can_refresh, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            if let DaemonConnectionState::Connected { snapshot, .. } =
                                this.daemon.status().connection()
                            {
                                if snapshot.hello.daemon.launch_origin == LaunchOrigin::Manual {
                                    this.settings.confirm =
                                        Some(snapshot.hello.daemon.instance_id.clone());
                                } else {
                                    this.daemon.restart_local_daemon();
                                }
                                cx.notify();
                            }
                        }))
                    }),
                );
        } else if local && !status.is_busy() {
            buttons = buttons.child(
                action_button(
                    "daemon-start-btn",
                    "Start Local Daemon",
                    can_connect,
                    palette,
                )
                .when(can_connect, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.daemon.start_local_daemon(cx)))
                }),
            );
        }
        buttons = buttons
            .child(
                action_button("daemon-connect-btn", connect_label, can_connect, palette).when(
                    can_connect,
                    |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            this.settings.confirm = None;
                            this.connect_daemon(cx);
                        }))
                    },
                ),
            )
            .child(
                action_button("daemon-refresh-btn", "Refresh", can_refresh, palette)
                    .when(can_refresh, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.refresh_daemon_status(cx)))
                    }),
            )
            .when(can_disconnect, |el| {
                el.child(
                    action_button("daemon-disconnect-btn", "Disconnect", true, palette).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.settings.confirm = None;
                            this.disconnect_daemon(cx);
                        }),
                    ),
                )
            });
        let mut rows = v_flex()
            .w_full()
            .rounded_lg()
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.border);
        for (id, label, value) in [
            ("daemon-row-socket", "Socket", socket_display),
            ("daemon-row-transport", "Transport", transport_display),
            ("daemon-row-version", "Daemon version", version_display),
            ("daemon-row-host", "Host platform", host_display),
        ]
        .into_iter()
        .chain(identity_rows)
        .chain([
            ("daemon-row-environment", "Launch environment", source),
            ("daemon-row-event-seq", "Event cursor", event_seq_display),
            (
                "daemon-row-active-turns",
                "Active turns",
                active_turns_display,
            ),
            ("daemon-row-memory-rss", "Memory (RSS)", memory_rss_display),
            (
                "daemon-row-cgroup",
                "Linux cgroups v2",
                cgroup_display.into(),
            ),
        ]) {
            let copy = match id {
                "daemon-row-socket" if status.target_socket().is_some() => Some(value.clone()),
                "daemon-row-data-dir" | "daemon-row-executable" => Some(value.clone()),
                "daemon-row-logging" => snapshot.and_then(|s| match &s.hello.daemon.logging {
                    harn_protocol::DaemonLogging::RollingFile { path, .. } => Some(path.clone()),
                    _ => None,
                }),
                _ => None,
            };
            rows = rows.child(
                row_shell(label, id == "daemon-row-socket", palette)
                    .child(
                        div()
                            .id(id)
                            .aria_label(value.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font.clone())
                            .text_size(px(12.))
                            .child(value),
                    )
                    .when_some(copy, |el, text| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("{id}-copy")))
                                .test_support()
                                .aria_label(format!("Copy {label}"))
                                .flex_shrink_0()
                                .rounded_md()
                                .px_2()
                                .py_1()
                                .bg(palette.elevated_2)
                                .text_size(px(11.))
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.hover))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                                })
                                .child("Copy"),
                        )
                    }),
            );
        }
        rows = rows.child(render_focus_counts_row(
            focus_counts,
            focus_aria,
            mono_font,
            palette,
        ));
        let badge = h_flex()
            .id("daemon-status-badge")
            .test_support()
            .aria_label(badge_label.clone())
            .px_2()
            .py_1()
            .gap_2()
            .rounded_full()
            .bg(badge_bg)
            .text_color(badge_fg)
            .text_size(px(12.))
            .child(div().size(px(6.)).rounded_full().bg(badge_dot))
            .child(badge_label);

        v_flex()
            .gap_3()
            .w_full()
            .child(h_flex().gap_2().flex_wrap().child(badge).when(
                !local && status.target_socket().is_some(),
                |row| {
                    let note = "External socket · managed outside Harn Desktop";
                    row.child(
                        div()
                            .id("daemon-external-socket")
                            .test_support()
                            .aria_label(note)
                            .text_size(px(12.))
                            .text_color(palette.fg_muted)
                            .child(note),
                    )
                },
            ))
            .children(error_banner)
            .child(buttons)
            .when(confirming, |el| {
                el.child(self.restart_confirmation(palette, cx))
            })
            .child(rows)
            .into_any_element()
    }

    fn restart_confirmation(&self, palette: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let cancel = action_button("daemon-restart-cancel-btn", "Cancel", true, palette).on_click(
            cx.listener(|this, _, _, cx| {
                this.settings.confirm = None;
                cx.notify();
            }),
        );
        let ready = self.daemon.can_refresh();
        let confirm = action_button(
            "daemon-restart-confirm-btn",
            "Replace and Restart",
            ready,
            palette,
        )
        .when(ready, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                if let Some(expected) = this.settings.confirm.take()
                    && let DaemonConnectionState::Connected { snapshot, .. } =
                        this.daemon.status().connection()
                    && snapshot.hello.daemon.instance_id == expected
                {
                    this.daemon.restart_local_daemon();
                }
                cx.notify();
            }))
        });
        v_flex()
            .id("daemon-restart-confirm")
            .test_support()
            .gap_2().p_3().rounded_lg()
            .bg(palette.decision_bg)
            .text_color(palette.decision_fg)
            .child("Restarting will replace the manually started daemon with one managed by Harn Desktop.")
            .child(h_flex().gap_2().child(cancel).child(confirm))
            .into_any_element()
    }
}

fn render_daemon_error_banner(
    report: &DaemonErrorReport,
    mono_font: SharedString,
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
                            .font_family(mono_font.clone())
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
                            .font_family(mono_font.clone())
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
                .font_family(mono_font)
                .text_size(px(11.5))
                .text_color(palette.error_fg)
                .child(report.detail.clone()),
        )
        .into_any_element()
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
                .w(px(116.))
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
) -> impl gpui_kit::StatefulInteractiveElement + IntoElement {
    h_flex()
        .id(id)
        .aria_label(label)
        .test_support()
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
