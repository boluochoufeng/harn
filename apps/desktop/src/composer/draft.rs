//! Retains independent thread and new-workspace drafts across navigation.

use super::PreparedPrompt;
use harn_protocol::{PromptAttachment, ThreadId, WorkspaceId};
use std::collections::HashMap;

/// Selects one independent composer buffer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DraftKey {
    /// Targets an existing thread.
    Thread(ThreadId),
    /// Targets an uncreated thread.
    New(WorkspaceId),
}

/// Identifies one edit including changes to chips and effort.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DraftRevision(u64);

impl DraftRevision {
    /// Advances on edits, including replacements with identical text.
    pub(crate) fn advance(&mut self) {
        self.0 += 1;
    }
}

/// Holds the exact editable content before prompt encoding.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Draft {
    /// Preserves whitespace during navigation.
    pub(crate) text: String,
    /// Preserves chip order and origin.
    pub(crate) attachments: Vec<PromptAttachment>,
    /// Records a user-selected effort override.
    pub(crate) effort: Option<String>,
}

/// Captures a versioned submission for later recovery.
#[derive(Debug, Clone)]
pub(crate) struct FrozenDraft {
    /// Identifies the edit that produced the prompt.
    pub(crate) revision: DraftRevision,
    /// Contains the original untrimmed draft.
    pub(crate) draft: Draft,
    /// Supplies the canonical message and structured context.
    pub(crate) prompt: PreparedPrompt,
}

/// Stores ordinary composer drafts only in process memory.
#[derive(Default)]
pub(crate) struct DraftBook {
    revision: DraftRevision,
    entries: HashMap<DraftKey, (DraftRevision, Draft)>,
}

impl DraftBook {
    /// Replaces the selected draft and records its generation.
    pub(crate) fn edit(&mut self, key: DraftKey, draft: Draft) -> DraftRevision {
        self.revision.advance();
        self.entries.insert(key, (self.revision, draft));
        self.revision
    }

    /// Mutates only the edited field without copying unrelated large pastes.
    pub(crate) fn update(&mut self, key: DraftKey, change: impl FnOnce(&mut Draft)) {
        self.revision.advance();
        let entry = self.entries.entry(key).or_default();
        entry.0 = self.revision;
        change(&mut entry.1);
    }

    /// Returns the current version and content.
    pub(crate) fn get(&self, key: &DraftKey) -> Option<&(DraftRevision, Draft)> {
        self.entries.get(key)
    }

    /// Removes only a nonempty draft observed at the submitted revision.
    pub(crate) fn freeze(
        &mut self,
        key: &DraftKey,
        expected: DraftRevision,
        accept: impl FnOnce(&PreparedPrompt) -> bool,
    ) -> Option<FrozenDraft> {
        let (rev, draft) = self.entries.get(key)?;
        if *rev != expected {
            return None;
        }
        let prompt = PreparedPrompt::prepare(&draft.text, &draft.attachments)?;
        if prompt.text.is_empty() || !accept(&prompt) {
            return None;
        }
        let (revision, draft) = self.entries.remove(key)?;
        Some(FrozenDraft {
            revision,
            draft,
            prompt,
        })
    }

    /// Returns the unsent content separately when the user has already edited the destination.
    pub(crate) fn restore(&mut self, key: DraftKey, frozen: FrozenDraft) -> Option<Draft> {
        if let Some((_, current)) = self.entries.get(&key)
            && (!current.text.is_empty()
                || !current.attachments.is_empty()
                || current.effort != frozen.draft.effort && current.effort.is_some())
        {
            return Some(frozen.draft);
        }
        self.edit(key, frozen.draft);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_submissions_and_recovery_do_not_replace_new_input() {
        let mut book = DraftBook::default();
        let new = DraftKey::New("ws".parse().unwrap());
        let thread = DraftKey::Thread("thread".parse().unwrap());
        let old = Draft {
            text: " first ".into(),
            effort: Some("high".into()),
            ..Default::default()
        };
        let stale = book.edit(new.clone(), old.clone());
        let current = book.edit(new.clone(), old.clone());
        assert!(book.freeze(&new, stale, |_| true).is_none());
        let frozen = book.freeze(&new, current, |_| true).unwrap();
        assert_eq!(frozen.revision, current);
        assert_eq!(frozen.prompt.text, "first");
        book.edit(
            new.clone(),
            Draft {
                text: "later".into(),
                ..Default::default()
            },
        );
        assert_eq!(book.restore(new.clone(), frozen.clone()), Some(old.clone()));
        assert!(book.restore(thread.clone(), frozen).is_none());
        assert_eq!(book.get(&thread).unwrap().1, old);
        assert_eq!(book.get(&new).unwrap().1.text, "later");
    }
}
