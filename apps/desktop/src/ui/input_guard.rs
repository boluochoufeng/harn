//! Protects focused text inputs from shortcuts during IME composition.

use gpui_kit::component::{WindowExt as _, input::AnyInputState};
use gpui_kit::{App, EntityInputHandler as _, Subscription, Window};

fn marked_input(window: &mut Window, cx: &mut App) -> Option<AnyInputState> {
    window.focused_input(cx).filter(|input| match input {
        AnyInputState::Input(e) => e.read(cx).is_composing(),
        AnyInputState::Textarea(e) => e.read(cx).is_composing(),
        AnyInputState::Editor(e) => e.read(cx).is_composing(),
        AnyInputState::Otp(_) => false,
    })
}

/// Guards actions dispatched directly from menus as well as the keyboard.
pub(crate) fn composing(window: &mut Window, cx: &mut App) -> bool {
    marked_input(window, cx).is_some()
}

/// Intercepts Escape before the input can unmark and propagate to an enclosing dialog.
pub(crate) fn guard_input(window: &Window, cx: &mut App) -> Subscription {
    let id = window.window_handle().window_id();
    cx.intercept_keystrokes(move |event, window, cx| {
        if window.window_handle().window_id() != id {
            return;
        }
        let Some(input) = marked_input(window, cx) else {
            return;
        };
        let key = &event.keystroke.key;
        let mods = event.keystroke.modifiers;
        let modifiers = ShortcutModifiers {
            platform: mods.platform,
            control: mods.control,
            shift: mods.shift,
            alt: mods.alt,
        };
        if classify_shortcut_during_composition(key, modifiers, ShortcutPlatform::current())
            == CompositionShortcutAction::Allow
        {
            if !key.eq_ignore_ascii_case("escape") {
                return;
            }
            match input {
                AnyInputState::Input(e) => e.update(cx, |input, cx| input.unmark_text(window, cx)),
                AnyInputState::Textarea(e) => {
                    e.update(cx, |input, cx| input.unmark_text(window, cx))
                }
                AnyInputState::Editor(e) => e.update(cx, |input, cx| input.unmark_text(window, cx)),
                AnyInputState::Otp(_) => return,
            }
        }
        cx.stop_propagation();
    })
}

/// Host platform family used to determine primary modifier shortcuts (`Cmd` vs `Ctrl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ShortcutPlatform {
    /// macOS hosts where `platform` (`Cmd`) is the primary shortcut modifier.
    #[cfg_attr(
        all(not(test), not(target_os = "macos")),
        expect(
            dead_code,
            reason = "constructed on macOS targets and in cross-platform unit tests"
        )
    )]
    MacOs,
    /// Non-macOS hosts where `control` (`Ctrl`) is the primary shortcut modifier.
    #[cfg_attr(
        all(not(test), target_os = "macos"),
        expect(
            dead_code,
            reason = "constructed on non-macOS targets and in cross-platform unit tests"
        )
    )]
    Other,
}

impl ShortcutPlatform {
    /// Returns the shortcut platform corresponding to the current compilation target.
    #[must_use]
    const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::Other
        }
    }
}

/// Normalized keyboard modifier state for shortcut classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct ShortcutModifiers {
    /// Command on macOS or Super/Windows key elsewhere.
    platform: bool,
    /// Control key.
    control: bool,
    /// Shift key.
    shift: bool,
    /// Option/Alt key.
    alt: bool,
}

impl ShortcutModifiers {
    /// Returns `true` when the platform's primary shortcut modifier (`Cmd` on macOS, `Ctrl`
    /// elsewhere) is held.
    #[must_use]
    const fn has_primary(self, platform: ShortcutPlatform) -> bool {
        match platform {
            ShortcutPlatform::MacOs => self.platform,
            ShortcutPlatform::Other => self.control,
        }
    }
}

/// Whether a keystroke should pass through or be suppressed while an input is composing via IME.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CompositionShortcutAction {
    /// Let the keystroke continue through normal dispatch.
    Allow,
    /// Consume the keystroke to avoid premature submit, layout teardown, or marked-text desync.
    Suppress,
}

/// Classifies a keystroke reaching GPUI while the focused input has an active IME composition.
///
/// Only window-level quit/close shortcuts and bare `Escape` (with optional `Shift`) remain allowed
/// so the user can always exit the app or cancel composition via `unmark_text` if the IME did not
/// consume `Escape`. Every other keystroke that escapes the platform IME while marked text is
/// active is suppressed to avoid premature submit, layout teardown, or caret/buffer edits that
/// desync Rust `ime_marked_range` from native `NSTextInputContext`.
#[must_use]
fn classify_shortcut_during_composition(
    key: &str,
    modifiers: ShortcutModifiers,
    platform: ShortcutPlatform,
) -> CompositionShortcutAction {
    let key_lower = key.to_ascii_lowercase();
    let primary = modifiers.has_primary(platform);

    if primary && !modifiers.alt && !modifiers.shift && matches!(key_lower.as_str(), "q" | "w") {
        return CompositionShortcutAction::Allow;
    }
    if !modifiers.platform && !modifiers.control && !modifiers.alt && key_lower == "escape" {
        return CompositionShortcutAction::Allow;
    }

    CompositionShortcutAction::Suppress
}

#[cfg(test)]
mod tests {
    use super::*;
    fn primary_mods(platform: ShortcutPlatform, shift: bool) -> ShortcutModifiers {
        match platform {
            ShortcutPlatform::MacOs => ShortcutModifiers {
                platform: true,
                shift,
                ..Default::default()
            },
            ShortcutPlatform::Other => ShortcutModifiers {
                control: true,
                shift,
                ..Default::default()
            },
        }
    }

    #[test]
    fn classifies_composition_shortcuts_on_macos_and_other_platforms() {
        for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Other] {
            // Allowed window/cancel controls.
            for key in ["q", "Q", "w", "W"] {
                assert_eq!(
                    classify_shortcut_during_composition(
                        key,
                        primary_mods(platform, false),
                        platform
                    ),
                    CompositionShortcutAction::Allow,
                    "{platform:?} {key}"
                );
            }
            assert_eq!(
                classify_shortcut_during_composition(
                    "escape",
                    ShortcutModifiers::default(),
                    platform
                ),
                CompositionShortcutAction::Allow
            );
            assert_eq!(
                classify_shortcut_during_composition(
                    "Escape",
                    ShortcutModifiers {
                        shift: true,
                        ..Default::default()
                    },
                    platform
                ),
                CompositionShortcutAction::Allow
            );

            // Suppressed Enter variants.
            for mods in [
                ShortcutModifiers::default(),
                ShortcutModifiers {
                    shift: true,
                    ..Default::default()
                },
                primary_mods(platform, false),
                primary_mods(platform, true),
            ] {
                assert_eq!(
                    classify_shortcut_during_composition("Enter", mods, platform),
                    CompositionShortcutAction::Suppress,
                    "{platform:?} enter {mods:?}"
                );
            }

            // Suppressed workbench shortcuts.
            for (key, shift) in [
                ("b", false),
                ("l", false),
                ("d", true),
                ("t", true),
                (",", false),
            ] {
                assert_eq!(
                    classify_shortcut_during_composition(
                        key,
                        primary_mods(platform, shift),
                        platform
                    ),
                    CompositionShortcutAction::Suppress,
                    "{platform:?} workbench {key} shift={shift}"
                );
            }

            // Suppressed edit shortcuts that can desync marked text.
            for (key, shift) in [
                ("z", false),
                ("z", true),
                ("y", false),
                ("v", false),
                ("x", false),
                ("a", false),
                ("c", false),
            ] {
                assert_eq!(
                    classify_shortcut_during_composition(
                        key,
                        primary_mods(platform, shift),
                        platform
                    ),
                    CompositionShortcutAction::Suppress,
                    "{platform:?} edit {key} shift={shift}"
                );
            }

            // Suppressed macOS Emacs / line-editing / indentation chords leaking past IME.
            for (key, mods) in [
                (
                    "h",
                    ShortcutModifiers {
                        control: true,
                        ..Default::default()
                    },
                ),
                (
                    "k",
                    ShortcutModifiers {
                        control: true,
                        ..Default::default()
                    },
                ),
                (
                    "a",
                    ShortcutModifiers {
                        control: true,
                        ..Default::default()
                    },
                ),
                (
                    "e",
                    ShortcutModifiers {
                        control: true,
                        ..Default::default()
                    },
                ),
                ("backspace", primary_mods(platform, false)),
                (
                    "backspace",
                    ShortcutModifiers {
                        alt: true,
                        ..Default::default()
                    },
                ),
                ("left", primary_mods(platform, false)),
                ("tab", ShortcutModifiers::default()),
                (
                    "tab",
                    ShortcutModifiers {
                        shift: true,
                        ..Default::default()
                    },
                ),
                ("space", ShortcutModifiers::default()),
                ("b", non_primary_mods(platform)),
                (
                    "z",
                    ShortcutModifiers {
                        alt: true,
                        ..primary_mods(platform, false)
                    },
                ),
                ("q", primary_mods(platform, true)),
                ("escape", primary_mods(platform, false)),
            ] {
                assert_eq!(
                    classify_shortcut_during_composition(key, mods, platform),
                    CompositionShortcutAction::Suppress,
                    "{platform:?} leaked {key} {mods:?}"
                );
            }
        }
    }

    fn non_primary_mods(platform: ShortcutPlatform) -> ShortcutModifiers {
        match platform {
            ShortcutPlatform::MacOs => ShortcutModifiers {
                control: true,
                ..Default::default()
            },
            ShortcutPlatform::Other => ShortcutModifiers {
                platform: true,
                ..Default::default()
            },
        }
    }
}
