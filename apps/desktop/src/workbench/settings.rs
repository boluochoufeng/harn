//! Presents application settings above the complete workbench and owns modal focus.

mod daemon;
mod providers;
mod workers;

use super::accounts::{card, pill};
use super::composing::button;
use crate::{catalog::DaemonOpId, daemon::Operation};
use harn_protocol::{
    DriverKind, ProviderInstance, ProviderInstanceId, ProviderIsolation,
    ProviderUpdateInstanceParams, RpcErrorData, RpcErrorKind, WorkerAccess, driver_descriptors,
};
use providers::{ProvidersView, RemoveProviderReview};
use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::A11yDisabledExt;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, WindowExt as _, h_flex, scroll::ScrollableElement as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    px,
};

use super::WorkbenchView;
use crate::daemon::DaemonConnectionState;
use crate::prefs::{EditorPreset, ExternalEditorPreference};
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
    custom_editor: Option<(Entity<InputState>, Subscription)>,
    confirm: Option<harn_protocol::DaemonInstanceId>,
    providers: ProvidersView,
    remove_review: Option<RemoveProviderReview>,
    highlight: Option<ProviderInstanceId>,
    worker_updates: HashMap<ProviderInstanceId, WorkerUpdate>,
}

impl Settings {
    /// Allocates one stable focus handle for all sections.
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle(),
            tab: None,
            previous: None,
            custom_editor: None,
            confirm: None,
            providers: ProvidersView::List,
            remove_review: None,
            highlight: None,
            worker_updates: HashMap::new(),
        }
    }
}

impl WorkbenchView {
    /// Retires transient row actions when their account disappears.
    pub(super) fn reconcile_provider_settings(&mut self) {
        if let Some(c) = self.daemon.status().catalog.as_ref() {
            self.settings
                .worker_updates
                .retain(|id, _| c.provider(id).is_some());
            if self
                .settings
                .remove_review
                .as_ref()
                .is_some_and(|r| c.provider(&r.instance_id).is_none())
            {
                self.settings.remove_review = None;
            }
        }
    }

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
        self.quota_popover_open = false;
        self.close_composer_selector();
        if !self.settings_open() {
            self.cancel_navigation();
            self.settings.previous = w.focused(cx);
        }
        if tab == Tab::General
            && matches!(
                self.external_editor,
                ExternalEditorPreference::Custom { .. }
            )
        {
            self.ensure_custom_editor(w, cx);
        }
        self.settings.tab = Some(tab);
        self.settings.confirm = None;
        w.focus(&self.settings.focus, cx);
        cx.notify();
    }

    /// Dismisses the active settings editor or confirmation before closing the modal.
    pub(super) fn dismiss_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settings.tab == Some(Tab::General)
            && let Some((input, _)) = &self.settings.custom_editor
            && (input.focus_handle(cx).is_focused(w) || self.custom_editor_changed(input, cx))
        {
            self.settings.custom_editor = None;
            if matches!(
                self.external_editor,
                ExternalEditorPreference::Custom { .. }
            ) {
                self.ensure_custom_editor(w, cx);
            }
            w.focus(&self.settings.focus, cx);
            cx.notify();
        } else if self.settings.confirm.take().is_some()
            || (self.settings.tab == Some(Tab::Providers)
                && self.settings.remove_review.take().is_some())
        {
            w.focus(&self.settings.focus, cx);
            cx.notify();
        } else if self.settings.tab == Some(Tab::Providers)
            && !matches!(self.settings.providers, ProvidersView::List)
        {
            self.settings.providers = ProvidersView::List;
            w.focus(&self.settings.focus, cx);
            cx.notify();
        } else {
            self.close_settings(w, cx);
        }
    }

    fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.tab = None;
        self.settings.custom_editor = None;
        self.settings.providers = ProvidersView::List;
        self.settings.remove_review = None;
        self.settings.highlight = None;
        self.settings.worker_updates.clear();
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
        &mut self,
        width: f32,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tab = self.settings.tab?;
        if tab == Tab::Providers && matches!(self.settings.providers, ProvidersView::Add(_)) {
            self.daemon.load_driver_discovery(false, cx);
        }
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
                    .child(Icon::new(icon).size(px(15.)).flex_shrink_0())
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when_some(count, |el, n| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .rounded_full()
                                .bg(p.elevated_2)
                                .text_size(px(11.))
                                .text_color(p.fg_muted)
                                .child(n.to_string()),
                        )
                    })
                    .when(section == Tab::Providers, |el| {
                        el.when_some(self.global_attention(p), |el, color| {
                            el.child(
                                div()
                                    .id("settings-provider-attention")
                                    .test_support()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(color),
                            )
                        })
                    })
                    .when(section == Tab::Daemon, |el| {
                        el.child(
                            div()
                                .size(px(7.))
                                .flex_shrink_0()
                                .mr_1()
                                .rounded_full()
                                .bg(dot),
                        )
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
            Tab::Workers => self.worker_settings(providers, p, cx),
            Tab::Providers => self.provider_settings(providers, p, cx),
        };
        let body =
            if tab == Tab::Providers && !matches!(self.settings.providers, ProvidersView::List) {
                body
            } else {
                div()
                    .id(("settings-content", tab as usize))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(div().p_5().w_full().child(body))
                    .into_any_element()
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
            .child(body);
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

    fn custom_editor_changed(&self, input: &Entity<InputState>, cx: &App) -> bool {
        match &self.external_editor {
            ExternalEditorPreference::Custom { command } => {
                input.read(cx).value().as_str() != command
            }
            _ => true,
        }
    }

    fn ensure_custom_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.custom_editor.get_or_insert_with(|| {
            let command = match &self.external_editor {
                ExternalEditorPreference::Custom { command } => command.clone(),
                _ => String::new(),
            };
            let input = cx.new(|cx| {
                InputState::new(w, cx)
                    .default_value(command)
                    .placeholder("code --goto {path}:{line}")
            });
            let sub = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
            (input, sub)
        });
    }

    fn set_editor(
        &mut self,
        preference: ExternalEditorPreference,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::ui::composing(w, cx) {
            return;
        }
        if !matches!(preference, ExternalEditorPreference::Custom { .. }) {
            self.settings.custom_editor = None;
        }
        w.focus(&self.settings.focus, cx);
        cx.global_mut::<crate::DesktopLifecycle>()
            .prefs
            .external_editor = preference.clone();
        self.external_editor = preference;
        self.save_preferences(cx);
        cx.notify();
    }

    fn editor_settings(&self, p: HarnPalette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use ExternalEditorPreference::{Automatic, Custom, Preset};
        let custom = self.settings.custom_editor.as_ref();
        let mut choices = h_flex().w_full().gap_2().flex_wrap();
        for (id, label, pref) in [
            ("settings-editor-automatic", "Automatic", Some(Automatic)),
            (
                "settings-editor-vscode",
                "VS Code",
                Some(Preset {
                    preset: EditorPreset::VsCode,
                }),
            ),
            (
                "settings-editor-cursor",
                "Cursor",
                Some(Preset {
                    preset: EditorPreset::Cursor,
                }),
            ),
            (
                "settings-editor-zed",
                "Zed",
                Some(Preset {
                    preset: EditorPreset::Zed,
                }),
            ),
            ("settings-editor-custom", "Custom", None),
        ] {
            let selected = if custom.is_some() {
                pref.is_none()
            } else {
                pref.as_ref() == Some(&self.external_editor)
            };
            choices = choices.child(
                button(id, label, p)
                    .border_1()
                    .border_color(if selected { p.fg } else { p.border })
                    .bg(if selected { p.elevated_2 } else { p.elevated })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if crate::ui::composing(w, cx) {
                            return;
                        }
                        if let Some(pref) = pref.clone() {
                            this.set_editor(pref, w, cx);
                        } else {
                            this.ensure_custom_editor(w, cx);
                            if let Some((input, _)) = &this.settings.custom_editor {
                                input.focus_handle(cx).focus(w, cx);
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        let mut section = v_flex()
            .mt_3()
            .gap_2()
            .child(div().font_semibold().child("External editor"))
            .child(choices);
        let caption =
            |text: &'static str| div().text_size(px(12.)).text_color(p.fg_muted).child(text);
        if let Some((input, _)) = custom {
            let value = input.read(cx).value();
            let error = crate::editor::validate_custom_command(&value).err();
            let pref = Custom {
                command: value.to_string(),
            };
            let enabled = error.is_none() && self.custom_editor_changed(input, cx);
            section = section
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .id("settings-editor-custom-input")
                                .test_support()
                                .aria_label(value)
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(input).aria_label("Custom editor command")),
                        )
                        .child(
                            button("settings-editor-custom-save", "Save", p)
                                .bg(p.elevated_2)
                                .when(!enabled, |el| el.opacity(0.45))
                                .when(enabled, |el| {
                                    el.on_click(cx.listener(move |this, _, w, cx| {
                                        this.set_editor(pref.clone(), w, cx)
                                    }))
                                })
                                .a11y_disabled(!enabled),
                        ),
                )
                .child(caption(
                    "Parsed directly without a shell. Optional placeholders: {path}, {line}.",
                ))
                .when_some(error, |el, error| {
                    el.child(
                        div()
                            .id("settings-editor-custom-error")
                            .test_support()
                            .text_size(px(12.))
                            .text_color(p.error)
                            .child(error),
                    )
                });
        } else if self.external_editor == Automatic {
            section = section.child(caption(
                "Uses $VISUAL, $EDITOR, or the system default application.",
            ));
        }
        section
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
            ("Shift+O", "Open workspace in editor"),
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
            .child(self.editor_settings(p, cx))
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

enum WorkerUpdate {
    Saving(DaemonOpId),
    Failed(String),
}

fn group(instances: &[ProviderInstance], kind: DriverKind) -> Vec<&ProviderInstance> {
    let mut accounts = instances
        .iter()
        .filter(|i| i.driver_kind == kind)
        .collect::<Vec<_>>();
    accounts.sort_by_key(|i| !matches!(i.isolation, ProviderIsolation::HostDefault));
    accounts
}

fn isolation(instance: &ProviderInstance) -> &'static str {
    if matches!(instance.isolation, ProviderIsolation::HostDefault) {
        "Host default"
    } else {
        "Isolated"
    }
}

fn toggled(access: WorkerAccess) -> WorkerAccess {
    if access == WorkerAccess::Enabled {
        WorkerAccess::Disabled
    } else {
        WorkerAccess::Enabled
    }
}

fn worker_toggle(
    id: String,
    access: WorkerAccess,
    busy: bool,
    p: HarnPalette,
) -> impl gpui_kit::StatefulInteractiveElement + IntoElement + A11yDisabledExt {
    let enabled = access == WorkerAccess::Enabled;
    h_flex()
        .id(id)
        .test_support()
        .aria_label(if enabled {
            "Worker enabled"
        } else {
            "Worker disabled"
        })
        .aria_selected(enabled)
        .w(px(34.))
        .h(px(20.))
        .rounded_full()
        .px(px(3.))
        .flex_shrink_0()
        .bg(if enabled { p.ready } else { p.border_strong })
        .when(enabled, |el| el.justify_end())
        .when(!busy, |el| el.cursor_pointer())
        .when(busy, |el| el.opacity(0.5))
        .child(div().rounded_full().size(px(14.)).bg(p.canvas))
}

fn conflict(error: &harn_client::ClientError) -> Option<&ProviderInstance> {
    match &error.rpc_error()?.data {
        Some(RpcErrorData::Structured(RpcErrorKind::ProviderConflict { current })) => Some(current),
        _ => None,
    }
}
