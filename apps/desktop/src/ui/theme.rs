//! Harn Warm-Neutral Obsidian / Paper Light palette, runtime font resolution, and GPUI Kit
//! theme bridge.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, Hsla, SharedString, px, rgb, rgba};

/// Canonical GPUI macOS system UI font identifier (San Francisco + native PingFang SC fallback).
const SYSTEM_UI_FONT: &str = ".SystemUIFont";

/// Reliable macOS built-in monospace fallback when JetBrains Mono is not installed.
#[cfg(target_os = "macos")]
const FALLBACK_MONO_FONT: &str = "Menlo";

/// Reliable cross-platform monospace fallback outside macOS.
#[cfg(not(target_os = "macos"))]
const FALLBACK_MONO_FONT: &str = "DejaVu Sans Mono";

/// Ordered UI sans-serif candidates matching `apps/web/src/styles/tokens.css`.
const UI_FONT_CANDIDATES: &[&str] = &["Inter Variable", "Inter"];

/// Ordered monospace candidates matching `apps/web/src/styles/tokens.css`.
const MONO_FONT_CANDIDATES: &[&str] = &[
    "JetBrains Mono Variable",
    "JetBrains Mono",
    "JetBrainsMono Nerd Font",
    "SF Mono",
    "Menlo",
    "Monaco",
];

/// Root `rem` size (16px) so GPUI Kit `rem`-scaled padding and gaps match Web Tailwind pixels 1:1.
const ROOT_REM_SIZE_PX: f32 = 16.0;

/// Resolved UI and monospace font families available on the current host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HarnFonts {
    /// Active UI sans-serif font family (`Inter` if installed, else GPUI `.SystemUIFont`).
    pub(crate) ui: SharedString,
    /// Active monospace font family (`JetBrains Mono` if installed, else `Menlo` / platform mono).
    pub(crate) mono: SharedString,
}

impl Global for HarnFonts {}

impl HarnFonts {
    /// Picks the best available UI and monospace fonts from the host's installed family list.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn resolve_from_installed<S: AsRef<str>>(installed: &[S]) -> Self {
        let ui = pick_first_installed(installed, UI_FONT_CANDIDATES).unwrap_or(SYSTEM_UI_FONT);
        let mono =
            pick_first_installed(installed, MONO_FONT_CANDIDATES).unwrap_or(FALLBACK_MONO_FONT);
        Self {
            ui: SharedString::from(ui),
            mono: SharedString::from(mono),
        }
    }

    /// Queries GPUI's text system for installed font families and resolves [`HarnFonts`].
    #[must_use]
    pub(crate) fn detect(cx: &App) -> Self {
        let installed = cx.text_system().all_font_names();
        let ui = pick_first_installed(&installed, UI_FONT_CANDIDATES).unwrap_or(SYSTEM_UI_FONT);
        let mono =
            pick_first_installed(&installed, MONO_FONT_CANDIDATES).unwrap_or(FALLBACK_MONO_FONT);
        Self {
            ui: SharedString::from(ui),
            mono: SharedString::from(mono),
        }
    }

    /// Returns the currently registered [`HarnFonts`] from GPUI global state, falling back to
    /// platform defaults if not yet initialized.
    #[must_use]
    pub(crate) fn global(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_else(|| Self {
            ui: SharedString::from(SYSTEM_UI_FONT),
            mono: SharedString::from(FALLBACK_MONO_FONT),
        })
    }
}

fn pick_first_installed<S: AsRef<str>>(
    installed: &[S],
    candidates: &[&'static str],
) -> Option<&'static str> {
    candidates.iter().copied().find(|candidate| {
        installed
            .iter()
            .any(|name| name.as_ref().eq_ignore_ascii_case(candidate))
    })
}

/// Supported desktop window appearance modes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HarnAppearance {
    /// Warm-Neutral Obsidian dark workbench theme (default).
    #[default]
    Dark,
    /// Paper Light crisp stone & white workbench theme.
    Light,
}

impl HarnAppearance {
    /// Returns the opposite appearance mode.
    #[must_use]
    pub(crate) const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    /// Maps to the corresponding GPUI Kit [`ThemeMode`].
    #[must_use]
    pub(crate) const fn gpui_mode(self) -> ThemeMode {
        match self {
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

/// Strict 5-state semantic badge model shared across sidebar rows and thread tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ThreadBadgeState {
    /// Idle thread awaiting user input.
    Idle,
    /// Active agent turn in progress.
    Running,
    /// Blocked on human approval or clarification.
    NeedsDecision,
    /// Turn completed with unread results ready for review.
    Ready,
    /// Driver, quota, or runtime failure requiring attention.
    Error,
}

/// Color tokens aligned with `apps/web/src/styles/tokens.css`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HarnPalette {
    /// Appearance mode that produced this palette.
    pub(crate) appearance: HarnAppearance,
    /// Spatial sidebar background surface.
    pub(crate) sidebar: Hsla,
    /// Main reading stage canvas background.
    pub(crate) canvas: Hsla,
    /// Right inspector / drawer background surface.
    pub(crate) drawer: Hsla,
    /// Elevated card and user prompt surface.
    pub(crate) elevated: Hsla,
    /// Secondary elevated control surface.
    pub(crate) elevated_2: Hsla,
    /// Bottom composer container background.
    pub(crate) composer_bg: Hsla,
    /// Monospace code block and diff body background.
    pub(crate) code_bg: Hsla,
    /// Subtle hover fill.
    pub(crate) hover: Hsla,
    /// Active row / tab fill.
    pub(crate) active: Hsla,
    /// Standard 1px hairline border.
    pub(crate) border: Hsla,
    /// Subtle internal divider border.
    pub(crate) border_subtle: Hsla,
    /// Emphasized border for focused controls.
    pub(crate) border_strong: Hsla,
    /// Primary text foreground.
    pub(crate) fg: Hsla,
    /// Secondary text foreground.
    pub(crate) fg_2: Hsla,
    /// Muted metadata foreground.
    pub(crate) fg_muted: Hsla,
    /// High-contrast solid primary action fill.
    pub(crate) ink_bg: Hsla,
    /// Foreground text on `ink_bg`.
    pub(crate) ink_fg: Hsla,
    /// Idle semantic badge color.
    pub(crate) idle: Hsla,
    /// Running semantic badge color.
    pub(crate) running: Hsla,
    /// Running semantic text color.
    pub(crate) running_fg: Hsla,
    /// Running semantic pill fill.
    pub(crate) running_bg: Hsla,
    /// Running semantic border accent.
    #[expect(
        dead_code,
        reason = "semantic border token synced with tokens.css for upcoming active card borders"
    )]
    pub(crate) running_bd: Hsla,
    /// Needs-decision semantic badge color.
    pub(crate) decision: Hsla,
    /// Needs-decision semantic text color.
    pub(crate) decision_fg: Hsla,
    /// Needs-decision semantic pill fill.
    pub(crate) decision_bg: Hsla,
    /// Needs-decision semantic border accent.
    pub(crate) decision_bd: Hsla,
    /// Ready semantic badge color.
    pub(crate) ready: Hsla,
    /// Ready semantic text color.
    pub(crate) ready_fg: Hsla,
    /// Ready semantic pill fill.
    pub(crate) ready_bg: Hsla,
    /// Ready semantic border accent.
    #[expect(
        dead_code,
        reason = "semantic border token synced with tokens.css for upcoming ready card borders"
    )]
    pub(crate) ready_bd: Hsla,
    /// Error semantic badge color.
    pub(crate) error: Hsla,
    /// Error semantic text color.
    pub(crate) error_fg: Hsla,
    /// Error semantic pill fill.
    pub(crate) error_bg: Hsla,
    /// Error semantic border accent.
    pub(crate) error_bd: Hsla,
    /// Diff added line background tint.
    pub(crate) diff_add_bg: Hsla,
    /// Diff added line foreground accent.
    pub(crate) diff_add_fg: Hsla,
    /// Diff deleted line background tint.
    pub(crate) diff_del_bg: Hsla,
    /// Diff deleted line foreground accent.
    pub(crate) diff_del_fg: Hsla,
    /// Muted syntax keyword color (scoped to code surfaces).
    pub(crate) syn_kw: Hsla,
    /// Muted syntax type color (scoped to code surfaces).
    pub(crate) syn_type: Hsla,
    /// Muted syntax function/number color (scoped to code surfaces).
    pub(crate) syn_fn: Hsla,
    /// Muted syntax string color (scoped to code surfaces).
    pub(crate) syn_str: Hsla,
    /// Muted syntax comment color (scoped to code surfaces).
    pub(crate) syn_comment: Hsla,
    /// Soft selection highlight background.
    pub(crate) selection: Hsla,
    /// Subtle scrollbar thumb color.
    pub(crate) scrollbar_thumb: Hsla,
    /// Subtle scrollbar thumb hover color.
    pub(crate) scrollbar_thumb_hover: Hsla,
}

impl HarnPalette {
    /// Returns the Harn palette for the requested appearance mode.
    #[must_use]
    pub(crate) fn for_appearance(appearance: HarnAppearance) -> Self {
        match appearance {
            HarnAppearance::Dark => Self::dark(),
            HarnAppearance::Light => Self::light(),
        }
    }

    /// Warm-Neutral Obsidian dark palette matching `tokens.css` `[data-theme="dark"]`.
    #[must_use]
    pub(crate) fn dark() -> Self {
        Self {
            appearance: HarnAppearance::Dark,
            sidebar: rgb(0x111215).into(),
            canvas: rgb(0x16171b).into(),
            drawer: rgb(0x131418).into(),
            elevated: rgb(0x1c1e23).into(),
            elevated_2: rgb(0x24272f).into(),
            composer_bg: rgb(0x1b1d22).into(),
            code_bg: rgb(0x0f1013).into(),
            hover: rgba(0xffff_ff0e).into(),
            active: rgba(0xffff_ff17).into(),
            border: rgba(0xffff_ff13).into(),
            border_subtle: rgba(0xffff_ff0d).into(),
            border_strong: rgba(0xffff_ff24).into(),
            fg: rgb(0xf0f2f5).into(),
            fg_2: rgb(0xa9b1bc).into(),
            fg_muted: rgb(0x828b98).into(),
            ink_bg: rgb(0xf3f4f6).into(),
            ink_fg: rgb(0x111215).into(),
            idle: rgb(0x767f8c).into(),
            running: rgb(0x4c9aff).into(),
            running_fg: rgb(0x8cc2ff).into(),
            running_bg: rgba(0x4c9a_ff24).into(),
            running_bd: rgba(0x4c9a_ff57).into(),
            decision: rgb(0xf2a93b).into(),
            decision_fg: rgb(0xffd285).into(),
            decision_bg: rgba(0xf2a9_3b1f).into(),
            decision_bd: rgba(0xf2a9_3b61).into(),
            ready: rgb(0x34c77b).into(),
            ready_fg: rgb(0x84e6b2).into(),
            ready_bg: rgba(0x34c7_7b1f).into(),
            ready_bd: rgba(0x34c7_7b57).into(),
            error: rgb(0xf15b5b).into(),
            error_fg: rgb(0xff9c9c).into(),
            error_bg: rgba(0xf15b_5b1f).into(),
            error_bd: rgba(0xf15b_5b61).into(),
            diff_add_bg: rgba(0x34c7_7b1c).into(),
            diff_add_fg: rgb(0x76e3a8).into(),
            diff_del_bg: rgba(0xf15b_5b1c).into(),
            diff_del_fg: rgb(0xfa9494).into(),
            syn_kw: rgb(0xc1b2e7).into(),
            syn_type: rgb(0xa4c6df).into(),
            syn_fn: rgb(0xe3c496).into(),
            syn_str: rgb(0xaacba9).into(),
            syn_comment: rgb(0x828b98).into(),
            selection: rgba(0x4c9a_ff38).into(),
            scrollbar_thumb: rgba(0xffff_ff20).into(),
            scrollbar_thumb_hover: rgba(0xffff_ff38).into(),
        }
    }

    /// Paper Light palette matching `tokens.css` `[data-theme="light"]`.
    #[must_use]
    pub(crate) fn light() -> Self {
        Self {
            appearance: HarnAppearance::Light,
            sidebar: rgb(0xf5f6f8).into(),
            canvas: rgb(0xffffff).into(),
            drawer: rgb(0xfafbfc).into(),
            elevated: rgb(0xf3f4f6).into(),
            elevated_2: rgb(0xe9ecf0).into(),
            composer_bg: rgb(0xffffff).into(),
            code_bg: rgb(0xf6f7f9).into(),
            hover: rgba(0x0f17_2a0b).into(),
            active: rgba(0x0f17_2a14).into(),
            border: rgba(0x0f17_2a16).into(),
            border_subtle: rgba(0x0f17_2a0e).into(),
            border_strong: rgba(0x0f17_2a26).into(),
            fg: rgb(0x14171c).into(),
            fg_2: rgb(0x4c5563).into(),
            fg_muted: rgb(0x626d7d).into(),
            ink_bg: rgb(0x16191f).into(),
            ink_fg: rgb(0xffffff).into(),
            idle: rgb(0x7b8494).into(),
            running: rgb(0x1c6ee6).into(),
            running_fg: rgb(0x1659bd).into(),
            running_bg: rgba(0x1c6e_e61a).into(),
            running_bd: rgba(0x1c6e_e64d).into(),
            decision: rgb(0xc27600).into(),
            decision_fg: rgb(0x945800).into(),
            decision_bg: rgba(0xd986_001a).into(),
            decision_bd: rgba(0xc276_0061).into(),
            ready: rgb(0x15804d).into(),
            ready_fg: rgb(0x11663d).into(),
            ready_bg: rgba(0x1580_4d1a).into(),
            ready_bd: rgba(0x1580_4d52).into(),
            error: rgb(0xcc2b2b).into(),
            error_fg: rgb(0xa11f1f).into(),
            error_bg: rgba(0xcc2b_2b14).into(),
            error_bd: rgba(0xcc2b_2b5c).into(),
            diff_add_bg: rgba(0x1580_4d17).into(),
            diff_add_fg: rgb(0x126b40).into(),
            diff_del_bg: rgba(0xcc2b_2b14).into(),
            diff_del_fg: rgb(0xb82323).into(),
            syn_kw: rgb(0x705496).into(),
            syn_type: rgb(0x365e83).into(),
            syn_fn: rgb(0x805419).into(),
            syn_str: rgb(0x416747).into(),
            syn_comment: rgb(0x5e6776).into(),
            selection: rgba(0x1c6e_e62e).into(),
            scrollbar_thumb: rgba(0x0f17_2a22).into(),
            scrollbar_thumb_hover: rgba(0x0f17_2a3a).into(),
        }
    }

    /// Returns the dot, foreground text, and pill background colors for a [`ThreadBadgeState`].
    #[cfg(test)]
    #[must_use]
    pub(crate) fn state_colors(self, state: ThreadBadgeState) -> (Hsla, Hsla, Hsla) {
        match state {
            ThreadBadgeState::Idle => (self.idle, self.fg_muted, self.elevated),
            ThreadBadgeState::Running => (self.running, self.running_fg, self.running_bg),
            ThreadBadgeState::NeedsDecision => (self.decision, self.decision_fg, self.decision_bg),
            ThreadBadgeState::Ready => (self.ready, self.ready_fg, self.ready_bg),
            ThreadBadgeState::Error => (self.error, self.error_fg, self.error_bg),
        }
    }
}

/// Applies the Harn palette and resolved host fonts onto GPUI Kit's global [`Theme`].
pub(crate) fn apply_harn_theme(appearance: HarnAppearance, cx: &mut App) {
    let palette = HarnPalette::for_appearance(appearance);
    let fonts = cx
        .try_global::<HarnFonts>()
        .cloned()
        .unwrap_or_else(|| HarnFonts::detect(cx));
    cx.set_global(fonts.clone());

    Theme::change(appearance.gpui_mode(), None, cx);
    Theme::update(cx, |theme| {
        theme.mode = appearance.gpui_mode();
        theme.font_family = fonts.ui.clone();
        theme.mono_font_family = fonts.mono.clone();
        // Keep root rem = 16px so GPUI Kit's rem spacing matches Web Tailwind pixels 1:1.
        theme.font_size = px(ROOT_REM_SIZE_PX);
        theme.mono_font_size = px(12.5);
        theme.radius = px(7.);
        theme.radius_lg = px(10.);

        theme.colors.background = palette.canvas;
        theme.colors.foreground = palette.fg;
        theme.colors.muted = palette.code_bg;
        theme.colors.muted_foreground = palette.fg_muted;
        theme.colors.border = palette.border;
        theme.colors.drag_border = palette.border_strong;
        theme.colors.input = palette.border_strong;
        theme.colors.ring = palette.border_strong;
        theme.colors.caret = palette.fg;
        theme.colors.selection = palette.selection;
        theme.colors.success = palette.ready;
        theme.colors.overlay = rgba(0x00000066).into();
        theme.colors.danger = palette.error;
        theme.colors.danger_foreground = palette.canvas;
        theme.colors.button_danger = rgb(0xb42318).into();
        theme.colors.button_danger_hover = rgb(0x992015).into();
        theme.colors.button_danger_active = rgb(0x811b13).into();
        theme.colors.button_danger_foreground = rgb(0xffffff).into();
        theme.colors.primary_hover = palette.ink_bg.opacity(0.90);
        theme.colors.primary_active = palette.ink_bg.opacity(0.82);
        theme.colors.warning = palette.decision;
        theme.colors.list_hover = palette.hover;
        theme.colors.link = palette.running_fg;
        theme.colors.link_hover = palette.running;
        theme.colors.primary = palette.ink_bg;
        theme.colors.primary_foreground = palette.ink_fg;
        theme.colors.button = palette.elevated;
        theme.colors.button_hover = palette.elevated_2;
        theme.colors.button_active = palette.active;
        theme.colors.button_foreground = palette.fg;
        theme.colors.button_primary = palette.ink_bg;
        theme.colors.button_primary_foreground = palette.ink_fg;
        theme.colors.button_primary_hover = theme.colors.primary_hover;
        theme.colors.button_primary_active = theme.colors.primary_active;
        theme.colors.list_active = palette.active;
        theme.colors.list_active_border = palette.border_strong;
        theme.colors.secondary = palette.elevated;
        theme.colors.secondary_hover = palette.elevated_2;
        theme.colors.secondary_foreground = palette.fg;
        theme.colors.accent = palette.hover;
        theme.colors.accent_foreground = palette.fg;
        theme.colors.popover = palette.canvas;
        theme.colors.popover_foreground = palette.fg;
        theme.colors.sidebar = palette.sidebar;
        theme.colors.sidebar_foreground = palette.fg;
        theme.colors.sidebar_border = palette.border;
        theme.colors.sidebar_accent = palette.active;
        theme.colors.sidebar_accent_foreground = palette.fg;
        theme.colors.title_bar = palette.sidebar;
        theme.colors.title_bar_border = palette.border;
        theme.colors.table = palette.canvas;
        theme.colors.table_even = palette.elevated;
        theme.colors.table_head = palette.elevated;
        theme.colors.table_head_foreground = palette.fg_2;
        theme.colors.table_row_border = palette.border_subtle;
        theme.colors.scrollbar = palette.canvas.opacity(0.0);
        theme.colors.scrollbar_thumb = palette.scrollbar_thumb;
        theme.colors.scrollbar_thumb_hover = palette.scrollbar_thumb_hover;
    });

    // Install after `Theme::update` because GPUI Kit resets `TextViewDefaults` during theme
    // changes; keeping a single shared highlighter `Arc` avoids per-frame reflow/re-highlighting.
    gpui_kit::base::TextViewDefaults::new()
        .with_style(super::markdown::harn_text_view_style(&palette))
        .with_inherit_text_color(true)
        .with_code_block_highlighter(move |block| {
            let lang = block.lang();
            let code = block.code();
            super::markdown::highlight_code_4hue(lang.as_deref(), code.as_ref(), &palette)
        })
        .install(cx);
}

#[cfg(test)]
mod tests {
    use super::{
        FALLBACK_MONO_FONT, HarnAppearance, HarnFonts, HarnPalette, SYSTEM_UI_FONT,
        ThreadBadgeState,
    };

    #[gpui_kit::test]
    fn dialog_controls_have_readable_text_in_both_themes(cx: &mut gpui_kit::TestAppContext) {
        fn luminance(color: gpui_kit::Rgba) -> f32 {
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            for appearance in [HarnAppearance::Dark, HarnAppearance::Light] {
                super::apply_harn_theme(appearance, cx);
                let c = &super::Theme::global(cx).colors;
                for (foreground, background) in [
                    (c.foreground, c.list_hover),
                    (c.button_foreground, c.button),
                    (c.button_primary_foreground, c.button_primary),
                    (c.button_primary_foreground, c.button_primary_active),
                    (c.button_danger_foreground, c.button_danger),
                    (c.button_danger_foreground, c.button_danger_hover),
                    (c.button_danger_foreground, c.button_danger_active),
                    (c.danger_foreground, c.danger),
                ] {
                    let a = luminance(foreground.to_rgb());
                    let b = luminance(c.background.to_rgb().blend(background.to_rgb()));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(
                        ratio >= 4.5,
                        "{appearance:?} {foreground:?} on {background:?} has contrast {ratio}"
                    );
                }
            }
        });
    }

    #[test]
    fn appearance_toggle_round_trips() {
        assert_eq!(HarnAppearance::Dark.toggled(), HarnAppearance::Light);
        assert_eq!(HarnAppearance::Light.toggled(), HarnAppearance::Dark);
    }

    #[test]
    fn palettes_distinguish_dark_and_light_surfaces() {
        let dark = HarnPalette::for_appearance(HarnAppearance::Dark);
        let light = HarnPalette::for_appearance(HarnAppearance::Light);
        assert_ne!(dark.canvas, light.canvas);
        assert_ne!(dark.sidebar, light.sidebar);
        assert_ne!(dark.fg, light.fg);
    }

    #[test]
    fn all_five_semantic_states_have_distinct_badge_colors() {
        let palette = HarnPalette::dark();
        let dots = [
            ThreadBadgeState::Idle,
            ThreadBadgeState::Running,
            ThreadBadgeState::NeedsDecision,
            ThreadBadgeState::Ready,
            ThreadBadgeState::Error,
        ]
        .map(|state| palette.state_colors(state).0);

        for (i, left) in dots.iter().enumerate() {
            for right in &dots[(i + 1)..] {
                assert_ne!(left, right);
            }
        }
    }

    #[test]
    fn font_resolution_prefers_inter_and_jetbrains_mono_with_safe_fallbacks() {
        let preferred = HarnFonts::resolve_from_installed(&["Menlo", "Inter", "JetBrains Mono"]);
        assert_eq!(preferred.ui.as_ref(), "Inter");
        assert_eq!(preferred.mono.as_ref(), "JetBrains Mono");

        let fallback = HarnFonts::resolve_from_installed(&["Helvetica", "Arial"]);
        assert_eq!(fallback.ui.as_ref(), SYSTEM_UI_FONT);
        assert_eq!(fallback.mono.as_ref(), FALLBACK_MONO_FONT);
    }
}
