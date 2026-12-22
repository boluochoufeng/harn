//! Pure, headless-testable Composer submission guard, repeat latch, and IME composition shortcut
//! arbitration.

/// Host platform family used to determine primary modifier shortcuts (`Cmd` vs `Ctrl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ShortcutPlatform {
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
    pub(crate) const fn current() -> Self {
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
pub(crate) struct ShortcutModifiers {
    /// Command on macOS or Super/Windows key elsewhere.
    pub(crate) platform: bool,
    /// Control key.
    pub(crate) control: bool,
    /// Shift key.
    pub(crate) shift: bool,
    /// Option/Alt key.
    pub(crate) alt: bool,
}

impl ShortcutModifiers {
    /// Returns `true` when the platform's primary shortcut modifier (`Cmd` on macOS, `Ctrl`
    /// elsewhere) is held.
    #[must_use]
    pub(crate) const fn has_primary(self, platform: ShortcutPlatform) -> bool {
        match platform {
            ShortcutPlatform::MacOs => self.platform,
            ShortcutPlatform::Other => self.control,
        }
    }
}

/// Whether the active input handler currently has an uncommitted IME composition (marked text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CompositionState {
    /// No active IME preedit or marked text range.
    Inactive,
    /// An IME composition session is in progress.
    Composing,
}

impl CompositionState {
    /// Returns `true` when an IME composition is active.
    #[must_use]
    pub(crate) const fn is_composing(self) -> bool {
        matches!(self, Self::Composing)
    }
}

/// Gesture attempting to submit the Composer draft or insert a newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SubmitTrigger {
    /// Plain `Enter` key press.
    Enter,
    /// Secondary `Enter` shortcut (`Cmd+Enter` on macOS, `Ctrl+Enter` elsewhere).
    SecondaryEnter,
    /// `Shift+Enter` key press requesting a newline.
    ShiftEnter,
    /// Explicit click on the circular Send button.
    SendButton,
}

/// Outcome produced by [`ComposerInputGuard::decide_submit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SubmitDecision {
    /// Submit the trimmed draft as a new turn.
    Submit,
    /// Keep editing and insert a newline instead of submitting.
    InsertNewline,
    /// Ignore because an IME composition is still active.
    IgnoreComposing,
    /// Ignore because a previous keyboard submission is still latched until key release, edit, or
    /// blur.
    IgnoreRepeat,
    /// Ignore because the draft is empty or whitespace-only.
    IgnoreEmpty,
}

/// Whether a keystroke should pass through or be suppressed while the Composer is composing via IME.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CompositionShortcutAction {
    /// Let the keystroke continue through normal dispatch.
    Allow,
    /// Consume the keystroke to avoid premature submit, layout teardown, or marked-text desync.
    Suppress,
}

/// Lightweight text statistics captured for structured debug logging on each local submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SubmissionStats {
    /// Count of Unicode scalar values (`str::chars`).
    pub(crate) chars: usize,
    /// Count of `\n`-delimited lines (`0` when empty).
    pub(crate) lines: usize,
    /// UTF-8 byte length.
    pub(crate) bytes: usize,
}

impl SubmissionStats {
    /// Computes character, line, and byte metrics for `text`.
    #[must_use]
    pub(crate) fn from_text(text: &str) -> Self {
        let lines = if text.is_empty() {
            0
        } else {
            text.split('\n').count()
        };
        Self {
            chars: text.chars().count(),
            lines,
            bytes: text.len(),
        }
    }
}

/// Headless state machine protecting Composer submission against IME confirms, held-Enter repeats,
/// and blank sends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ComposerInputGuard {
    sent_count: usize,
    enter_submit_latched: bool,
    #[cfg(test)]
    last_submission: Option<SubmissionStats>,
}

impl ComposerInputGuard {
    /// Creates an idle guard with zero recorded submissions and an unlocked Enter latch.
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            sent_count: 0,
            enter_submit_latched: false,
            #[cfg(test)]
            last_submission: None,
        }
    }

    /// Returns the total number of accepted local submissions.
    #[must_use]
    pub(crate) const fn sent_count(&self) -> usize {
        self.sent_count
    }

    /// Returns `true` when keyboard Enter repeat submissions are currently latched off.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_enter_latched(&self) -> bool {
        self.enter_submit_latched
    }

    /// Returns statistics for the most recent accepted submission, if any.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn last_submission(&self) -> Option<SubmissionStats> {
        self.last_submission
    }

    /// Decides whether `trigger` should submit, insert a newline, or be ignored.
    #[must_use]
    pub(crate) fn decide_submit(
        &self,
        trigger: SubmitTrigger,
        composition: CompositionState,
        draft: &str,
    ) -> SubmitDecision {
        if composition == CompositionState::Composing {
            return SubmitDecision::IgnoreComposing;
        }
        if trigger == SubmitTrigger::ShiftEnter {
            return SubmitDecision::InsertNewline;
        }
        if matches!(
            trigger,
            SubmitTrigger::Enter | SubmitTrigger::SecondaryEnter
        ) && self.enter_submit_latched
        {
            return SubmitDecision::IgnoreRepeat;
        }
        if draft.trim().is_empty() {
            return SubmitDecision::IgnoreEmpty;
        }
        SubmitDecision::Submit
    }

    /// Records an accepted submission and latches keyboard Enter triggers until release, edit, or
    /// blur.
    pub(crate) fn record_submission(
        &mut self,
        trigger: SubmitTrigger,
        submitted_text: &str,
    ) -> SubmissionStats {
        self.sent_count += 1;
        if matches!(
            trigger,
            SubmitTrigger::Enter | SubmitTrigger::SecondaryEnter
        ) {
            self.enter_submit_latched = true;
        }
        let stats = SubmissionStats::from_text(submitted_text);
        #[cfg(test)]
        {
            self.last_submission = Some(stats);
        }
        stats
    }

    /// Unlocks the Enter repeat latch when the Enter key is released.
    pub(crate) fn on_enter_key_up(&mut self) {
        self.enter_submit_latched = false;
    }

    /// Unlocks the Enter repeat latch when the draft is edited by the user.
    pub(crate) fn on_draft_changed(&mut self) {
        self.enter_submit_latched = false;
    }

    /// Unlocks the Enter repeat latch when the Composer loses focus.
    pub(crate) fn on_blur(&mut self) {
        self.enter_submit_latched = false;
    }
}

/// Classifies a keystroke reaching GPUI while the focused Composer has an active IME composition.
///
/// Only window-level quit/close shortcuts and bare `Escape` (with optional `Shift`) remain allowed
/// so the user can always exit the app or cancel composition via `unmark_text` if the IME did not
/// consume `Escape`. Every other keystroke that escapes the platform IME while marked text is
/// active is suppressed to avoid premature submit, layout teardown, or caret/buffer edits that
/// desync Rust `ime_marked_range` from native `NSTextInputContext`.
#[must_use]
pub(crate) fn classify_shortcut_during_composition(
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
    use super::{
        ComposerInputGuard, CompositionShortcutAction, CompositionState, ShortcutModifiers,
        ShortcutPlatform, SubmissionStats, SubmitDecision, SubmitTrigger,
        classify_shortcut_during_composition,
    };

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
    fn composing_blocks_all_submit_triggers() {
        let guard = ComposerInputGuard::new();
        for trigger in [
            SubmitTrigger::Enter,
            SubmitTrigger::SecondaryEnter,
            SubmitTrigger::ShiftEnter,
            SubmitTrigger::SendButton,
        ] {
            assert_eq!(
                guard.decide_submit(trigger, CompositionState::Composing, "nihao"),
                SubmitDecision::IgnoreComposing,
                "trigger {trigger:?}"
            );
        }
    }

    #[test]
    fn shift_enter_and_empty_draft_never_submit() {
        let guard = ComposerInputGuard::new();
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::ShiftEnter,
                CompositionState::Inactive,
                "hello"
            ),
            SubmitDecision::InsertNewline
        );
        for blank in ["", "   ", "\n\t  \n"] {
            assert_eq!(
                guard.decide_submit(SubmitTrigger::Enter, CompositionState::Inactive, blank),
                SubmitDecision::IgnoreEmpty,
                "blank {blank:?}"
            );
            assert_eq!(
                guard.decide_submit(SubmitTrigger::SendButton, CompositionState::Inactive, blank),
                SubmitDecision::IgnoreEmpty,
                "blank button {blank:?}"
            );
        }
    }

    #[test]
    fn keyboard_submission_latches_repeat_and_resets_on_key_up_edit_or_blur() {
        let mut guard = ComposerInputGuard::new();
        assert_eq!(
            guard.decide_submit(SubmitTrigger::Enter, CompositionState::Inactive, "你好"),
            SubmitDecision::Submit
        );
        let stats = guard.record_submission(SubmitTrigger::Enter, "你好");
        assert_eq!(guard.sent_count(), 1);
        assert!(guard.is_enter_latched());
        assert_eq!(guard.last_submission(), Some(stats));

        assert_eq!(
            guard.decide_submit(SubmitTrigger::Enter, CompositionState::Inactive, "again"),
            SubmitDecision::IgnoreRepeat
        );
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::SecondaryEnter,
                CompositionState::Inactive,
                "again"
            ),
            SubmitDecision::IgnoreRepeat
        );
        // Explicit button click is not suppressed by the keyboard Enter latch.
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::SendButton,
                CompositionState::Inactive,
                "again"
            ),
            SubmitDecision::Submit
        );

        guard.on_enter_key_up();
        assert!(!guard.is_enter_latched());
        assert_eq!(
            guard.decide_submit(SubmitTrigger::Enter, CompositionState::Inactive, "again"),
            SubmitDecision::Submit
        );

        let _ = guard.record_submission(SubmitTrigger::SecondaryEnter, "second");
        assert!(guard.is_enter_latched());
        guard.on_draft_changed();
        assert!(!guard.is_enter_latched());

        let _ = guard.record_submission(SubmitTrigger::Enter, "third");
        assert!(guard.is_enter_latched());
        guard.on_blur();
        assert!(!guard.is_enter_latched());

        let _ = guard.record_submission(SubmitTrigger::SendButton, "button");
        assert!(!guard.is_enter_latched());
        assert_eq!(guard.sent_count(), 4);
    }

    #[test]
    fn submission_stats_handle_empty_multiline_and_cjk_emoji() {
        assert_eq!(
            SubmissionStats::from_text(""),
            SubmissionStats {
                chars: 0,
                lines: 0,
                bytes: 0,
            }
        );
        let sample = "你好\n🚀!";
        assert_eq!(
            SubmissionStats::from_text(sample),
            SubmissionStats {
                chars: 5,
                lines: 2,
                bytes: sample.len(),
            }
        );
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
