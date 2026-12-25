//! Protects local composer submissions against repeats and active IME composition.

use super::PreparedPrompt;
use super::draft::DraftRevision;

/// Whether the active input handler currently has an uncommitted IME composition (marked text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CompositionState {
    /// No active IME preedit or marked text range.
    Inactive,
    /// An IME composition session is in progress.
    Composing,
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
    /// Captures the draft displayed when the Send button was drawn.
    SendButton(DraftRevision),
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
    /// Ignores clicks targeting a replaced draft.
    IgnoreStale,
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
    revision: DraftRevision,
    sent_count: usize,
    enter_submit_latched: bool,
    #[cfg(test)]
    last_submission: Option<SubmissionStats>,
}

impl ComposerInputGuard {
    /// Creates an idle guard with zero recorded submissions and an unlocked Enter latch.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            revision: DraftRevision::default(),
            sent_count: 0,
            enter_submit_latched: false,
            #[cfg(test)]
            last_submission: None,
        }
    }

    /// Returns the total number of accepted local submissions.
    #[must_use]
    #[cfg(any(debug_assertions, test))]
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

    /// Identifies the edit currently guarded by this input.
    pub(crate) fn revision(&self) -> DraftRevision {
        self.revision
    }

    /// Decides whether `trigger` should submit, insert a newline, or be ignored.
    #[must_use]
    pub(crate) fn decide_submit(
        &self,
        trigger: SubmitTrigger,
        composition: CompositionState,
        draft: &PreparedPrompt,
    ) -> SubmitDecision {
        if composition == CompositionState::Composing {
            return SubmitDecision::IgnoreComposing;
        }
        if let SubmitTrigger::SendButton(observed) = trigger
            && observed != self.revision
        {
            return SubmitDecision::IgnoreStale;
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
        if draft.text.is_empty() {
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
        self.revision.advance();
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
        self.revision.advance();
        self.enter_submit_latched = false;
    }

    /// Unlocks the Enter repeat latch when the Composer loses focus.
    pub(crate) fn on_blur(&mut self) {
        self.enter_submit_latched = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rendered_button_cannot_submit_a_replaced_or_consumed_draft() {
        let mut guard = ComposerInputGuard::new();
        let prompt = PreparedPrompt::prepare("same text", &[]).unwrap();
        let old = SubmitTrigger::SendButton(guard.revision());
        guard.on_draft_changed();
        assert_eq!(
            guard.decide_submit(old, CompositionState::Inactive, &prompt),
            SubmitDecision::IgnoreStale
        );
        let current = SubmitTrigger::SendButton(guard.revision());
        assert_eq!(
            guard.decide_submit(current, CompositionState::Inactive, &prompt),
            SubmitDecision::Submit
        );
        guard.record_submission(current, &prompt.text);
        assert_eq!(
            guard.decide_submit(current, CompositionState::Inactive, &prompt),
            SubmitDecision::IgnoreStale
        );
    }

    #[test]
    fn composing_blocks_all_submit_triggers() {
        let guard = ComposerInputGuard::new();
        for trigger in [
            SubmitTrigger::Enter,
            SubmitTrigger::SecondaryEnter,
            SubmitTrigger::ShiftEnter,
            SubmitTrigger::SendButton(guard.revision()),
        ] {
            assert_eq!(
                guard.decide_submit(
                    trigger,
                    CompositionState::Composing,
                    &PreparedPrompt::prepare("nihao", &[]).unwrap()
                ),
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
                &PreparedPrompt::prepare("hello", &[]).unwrap()
            ),
            SubmitDecision::InsertNewline
        );
        for blank in ["", "   ", "\n\t  \n"] {
            assert_eq!(
                guard.decide_submit(
                    SubmitTrigger::Enter,
                    CompositionState::Inactive,
                    &PreparedPrompt::prepare(blank, &[]).unwrap()
                ),
                SubmitDecision::IgnoreEmpty,
                "blank {blank:?}"
            );
            assert_eq!(
                guard.decide_submit(
                    SubmitTrigger::SendButton(guard.revision()),
                    CompositionState::Inactive,
                    &PreparedPrompt::prepare(blank, &[]).unwrap()
                ),
                SubmitDecision::IgnoreEmpty,
                "blank button {blank:?}"
            );
        }
    }

    #[test]
    fn keyboard_submission_latches_repeat_and_resets_on_key_up_edit_or_blur() {
        let mut guard = ComposerInputGuard::new();
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::Enter,
                CompositionState::Inactive,
                &PreparedPrompt::prepare("你好", &[]).unwrap()
            ),
            SubmitDecision::Submit
        );
        let stats = guard.record_submission(SubmitTrigger::Enter, "你好");
        assert_eq!(guard.sent_count(), 1);
        assert!(guard.is_enter_latched());
        assert_eq!(guard.last_submission(), Some(stats));

        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::Enter,
                CompositionState::Inactive,
                &PreparedPrompt::prepare("again", &[]).unwrap()
            ),
            SubmitDecision::IgnoreRepeat
        );
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::SecondaryEnter,
                CompositionState::Inactive,
                &PreparedPrompt::prepare("again", &[]).unwrap()
            ),
            SubmitDecision::IgnoreRepeat
        );
        // Explicit button click is not suppressed by the keyboard Enter latch.
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::SendButton(guard.revision()),
                CompositionState::Inactive,
                &PreparedPrompt::prepare("again", &[]).unwrap()
            ),
            SubmitDecision::Submit
        );

        guard.on_enter_key_up();
        assert!(!guard.is_enter_latched());
        assert_eq!(
            guard.decide_submit(
                SubmitTrigger::Enter,
                CompositionState::Inactive,
                &PreparedPrompt::prepare("again", &[]).unwrap()
            ),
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

        let _ = guard.record_submission(SubmitTrigger::SendButton(guard.revision()), "button");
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
}
