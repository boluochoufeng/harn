//! Presents application settings above the complete workbench and owns modal focus.

mod daemon;

use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, WindowExt as _, h_flex, scroll::ScrollableElement as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    div, px,
};

use super::WorkbenchView;
use crate::daemon::DaemonConnectionState;
use crate::ui::{HarnAppearance, HarnPalette};

/// Selects the only mounted settings section.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Providers,
    Workers,
    General,
    Daemon,
}

/// Keeps modal focus independent of the active pane and binds confirmation to one process.
pub(super) struct Settings {
    /// Tracks keyboard ownership while the overlay is mounted.
    pub(super) focus: FocusHandle,
    /// Holds the visible section or closes the overlay.
    pub(super) tab: Option<Tab>,
    previous: Option<FocusHandle>,
    confirm: Option<harn_protocol::DaemonInstanceId>,
}

impl Settings {
    /// Allocates one stable focus handle for all sections.
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle(),
            tab: None,
            previous: None,
            confirm: None,
        }
    }
}

impl WorkbenchView {
    /// Blocks underlying workbench actions while settings owns keyboard focus.
    pub(super) fn settings_open(&self) -> bool {
        self.settings.tab.is_some()
    }

    /// Toggles the settings shell from a shortcut, menu or gear.
    pub(super) fn toggle_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if crate::ui::composing(w, cx) {
            return;
        }
        if self.settings_open() {
            self.close_settings(w, cx);
        } else {
            let tab = match self.daemon.status().connection() {
                DaemonConnectionState::Connected { .. } => Tab::Providers,
                _ => Tab::Daemon,
            };
            self.open_settings(tab, w, cx);
        }
    }

    /// Changes sections without overwriting the original focus target.
    pub(super) fn open_settings(&mut self, tab: Tab, w: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some()
            || self.batch_visible()
            || w.has_active_dialog(cx)
            || crate::ui::composing(w, cx)
        {
            return;
        }
        if !self.settings_open() {
            self.cancel_navigation();
            self.disarm_composer_stop();
            self.settings.previous = w.focused(cx);
        }
        self.settings.tab = Some(tab);
        self.settings.confirm = None;
        w.focus(&self.settings.focus, cx);
        cx.notify();
    }

    /// Consumes one Escape layer, starting with manual daemon replacement.
    pub(super) fn dismiss_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settings.confirm.take().is_some() {
            cx.notify();
        } else {
            self.close_settings(w, cx);
        }
    }

    fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.tab = None;
        self.settings.confirm = None;
        if let Some(previous) = self
            .settings
            .previous
            .take()
            .filter(|p| self.root_focus.contains(p, w))
        {
            w.focus(&previous, cx);
        } else {
            self.focus_active_center(w, cx);
        }
        cx.notify();
    }

    /// Renders a centered frame with fixed navigation and independently scrolling content.
    pub(super) fn render_settings(
        &self,
        width: f32,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tab = self.settings.tab?;
        let compact = width < 880.;
        let status = self.daemon.status();
        let providers = status
            .catalog
            .as_ref()
            .map_or(&[][..], |c| c.provider_instances.as_slice());
        let workers = providers
            .iter()
            .filter(|i| i.settings.worker_access == harn_protocol::WorkerAccess::Enabled)
            .count();
        let (version, dot) = match status.connection() {
            DaemonConnectionState::Connected { snapshot, .. } => {
                (format!("harnd v{}", snapshot.hello.daemon.version), p.ready)
            }
            DaemonConnectionState::Connecting => ("Connecting…".into(), p.running),
            DaemonConnectionState::Error(_) => ("harnd offline".into(), p.error),
            DaemonConnectionState::Disconnected => ("harnd offline".into(), p.idle),
        };
        let items = [
            (
                Tab::Providers,
                "settings-tab-providers",
                "Providers",
                IconName::Cpu,
                Some(providers.len()),
            ),
            (
                Tab::Workers,
                "settings-tab-workers",
                "Workers",
                IconName::Bot,
                Some(workers),
            ),
            (
                Tab::General,
                "settings-tab-general",
                "General",
                IconName::SlidersHorizontal,
                None,
            ),
            (
                Tab::Daemon,
                "settings-tab-daemon",
                "Daemon",
                IconName::Activity,
                None,
            ),
        ];
        let mut rail = v_flex()
            .id("settings-rail")
            .test_support()
            .w(px(if compact { 152. } else { 184. }))
            .flex_shrink_0()
            .h_full()
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.border)
            .px_2()
            .gap_1()
            .child(
                div()
                    .h(px(60.))
                    .flex()
                    .items_center()
                    .px_3()
                    .text_size(px(16.))
                    .font_semibold()
                    .child("Settings"),
            );
        let mut title = "";
        for (section, id, label, icon, count) in items {
            if tab == section {
                title = label;
            }
            rail = rail.child(
                h_flex()
                    .id(id)
                    .aria_label(label)
                    .test_support()
                    .h(px(36.))
                    .px_2()
                    .gap_2()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(tab == section, |el| el.bg(p.active).font_medium())
                    .when(tab != section, |el| {
                        el.text_color(p.fg_2).hover(|s| s.bg(p.hover))
                    })
                    .on_click(cx.listener(move |this, _, w, cx| this.open_settings(section, w, cx)))
                    .child(Icon::new(icon).size(px(15.)))
                    .child(div().flex_1().child(label))
                    .when_some(count, |el, n| {
                        el.child(
                            div()
                                .px(px(6.))
                                .rounded_full()
                                .bg(p.elevated_2)
                                .text_size(px(11.))
                                .text_color(p.fg_muted)
                                .child(n.to_string()),
                        )
                    })
                    .when(section == Tab::Daemon, |el| {
                        el.child(div().size(px(7.)).mr_1().rounded_full().bg(dot))
                    }),
            );
        }
        rail = rail.child(div().flex_1()).child(
            div()
                .px_2()
                .pb_4()
                .truncate()
                .font_family(self.fonts.mono.clone())
                .text_size(px(11.))
                .text_color(p.fg_muted)
                .child(version),
        );
        let body = match tab {
            Tab::General => self.general_settings(p, cx),
            Tab::Daemon => self.daemon_settings(p, cx),
            Tab::Workers | Tab::Providers => {
                let worker = tab == Tab::Workers;
                let count = if worker { workers } else { providers.len() };
                let caption = if worker {
                    format!("{count} accounts enabled for worker dispatch")
                } else {
                    format!("{count} configured provider accounts")
                };
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(div().text_color(p.fg_muted).child(caption))
                    .children(
                        providers
                            .iter()
                            .filter(|i| {
                                !worker
                                    || i.settings.worker_access
                                        == harn_protocol::WorkerAccess::Enabled
                            })
                            .map(|i| {
                                let isolation = if matches!(
                                    i.isolation,
                                    harn_protocol::ProviderIsolation::Managed { .. }
                                ) {
                                    "Isolated home"
                                } else {
                                    "Host default"
                                };
                                h_flex()
                                    .w_full()
                                    .gap_3()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(p.elevated)
                                    .border_1()
                                    .border_color(p.border)
                                    .child(
                                        Icon::new(IconName::Cpu)
                                            .size(px(16.))
                                            .text_color(p.fg_muted),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .font_medium()
                                            .child(i.settings.label.clone()),
                                    )
                                    .child(
                                        div().font_family(self.fonts.mono.clone()).child(
                                            harn_protocol::driver_descriptor(i.driver_kind)
                                                .display_name,
                                        ),
                                    )
                                    .child(div().text_color(p.fg_muted).child(isolation))
                            }),
                    )
                    .when(count == 0, |el| {
                        el.child(
                            div()
                                .rounded_lg()
                                .border_1()
                                .border_color(p.border)
                                .p_4()
                                .text_color(p.fg_2)
                                .child(if !status.synced {
                                    "Connect to harnd to view provider accounts."
                                } else if worker {
                                    "No providers accept worker assignments."
                                } else {
                                    "Add an account with harn provider add to start a thread."
                                }),
                        )
                    })
                    .into_any_element()
            }
        };
        let panel = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                h_flex()
                    .w_full()
                    .h(px(60.))
                    .flex_shrink_0()
                    .px_5()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(div().text_size(px(16.)).font_semibold().child(title))
                    .child(
                        h_flex()
                            .id("settings-close-btn")
                            .aria_label("Close Settings")
                            .test_support()
                            .size(px(28.))
                            .justify_center()
                            .cursor_pointer()
                            .rounded_md()
                            .hover(|s| s.bg(p.hover))
                            .on_click(cx.listener(|this, _, w, cx| this.close_settings(w, cx)))
                            .child(Icon::new(IconName::X).size(px(16.))),
                    ),
            )
            .child(
                div()
                    .id(("settings-content", tab as usize))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(div().p_5().w_full().child(body)),
            );
        Some(
            div()
                .id("settings-overlay")
                .track_focus(&self.settings.focus)
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.))
                .bg(p.canvas.opacity(0.55))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, w, cx| {
                        cx.stop_propagation();
                        this.close_settings(w, cx);
                    }),
                )
                .child(
                    h_flex()
                        .id("settings-modal")
                        .aria_label("Settings")
                        .test_support()
                        .occlude()
                        .size_full()
                        .max_w(px(900.))
                        .max_h(px(680.))
                        .rounded(px(14.))
                        .overflow_hidden()
                        .shadow_lg()
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.canvas)
                        .text_size(px(13.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(rail)
                        .child(panel),
                )
                .into_any_element(),
        )
    }

    fn general_settings(&self, p: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let mut cards = h_flex().w_full().gap_3();
        for (appearance, id, label, desc, icon) in [
            (
                HarnAppearance::Dark,
                "settings-theme-dark",
                "Dark",
                "Obsidian and graphite",
                IconName::Moon,
            ),
            (
                HarnAppearance::Light,
                "settings-theme-light",
                "Light",
                "Stone and paper white",
                IconName::Sun,
            ),
        ] {
            let selected = self.appearance == appearance;
            cards = cards.child(
                h_flex()
                    .id(id)
                    .test_support()
                    .aria_label(label)
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if selected { p.fg } else { p.border })
                    .bg(if selected { p.elevated_2 } else { p.elevated })
                    .hover(|s| s.bg(p.hover))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_appearance(appearance, cx)),
                    )
                    .child(Icon::new(icon).size(px(16.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().font_medium().child(label))
                            .child(div().text_size(px(12.)).text_color(p.fg_muted).child(desc)),
                    )
                    .when(selected, |el| {
                        el.child(Icon::new(IconName::Check).size(px(14.)))
                    }),
            );
        }
        let primary = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let shortcuts = [
            ("K", "Command palette"),
            (",", "Toggle Settings"),
            ("F", "Find in thread"),
            ("N", "New thread"),
            ("Shift+N", "New workspace"),
            ("1–9", "Switch thread tabs"),
            ("J", "Next thread needing attention"),
            ("[", "Jump back"),
            ("B", "Toggle sidebar"),
            ("Shift+D", "Toggle Diff panel"),
            ("L", "Focus composer"),
            ("Shift+T", "Toggle theme"),
            ("W", "Close window"),
            ("Q", "Quit Harn"),
            ("Esc × 2", "Interrupt active turn"),
        ];
        v_flex()
            .gap_3()
            .child(div().font_semibold().child("Appearance"))
            .child(cards)
            .child(div().mt_3().font_semibold().child("Keyboard shortcuts"))
            .child(
                v_flex()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.border)
                    .px_3()
                    .children(shortcuts.into_iter().enumerate().map(|(i, (key, label))| {
                        let keys = if key.starts_with("Esc") {
                            key.to_owned()
                        } else {
                            format!("{primary}+{key}")
                        };
                        h_flex()
                            .w_full()
                            .justify_between()
                            .py_2()
                            .when(i > 0, |el| el.border_t_1().border_color(p.border_subtle))
                            .child(div().text_color(p.fg_2).child(label))
                            .child(
                                div()
                                    .rounded_md()
                                    .bg(p.elevated_2)
                                    .px_2()
                                    .py(px(2.))
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.5))
                                    .child(keys),
                            )
                    })),
            )
            .into_any_element()
    }
}
