//! Applies text-only paste, mention and history policies at UTF-8 cursor boundaries.

use super::draft::Draft;
use harn_protocol::UserMessageEvent;
use std::ops::Range;

/// Limits inline paste size in UTF-8 bytes.
const FOLD_BYTES: usize = 4096;
/// Counts logical lines independently of the clipboard's newline convention.
const FOLD_LINES: usize = 50;
/// Bounds keyboard navigation to a short list of likely paths.
const MAX_CANDIDATES: usize = 8;

/// Folds large text before it reaches the undo buffer.
pub(crate) fn fold_paste(text: &str) -> bool {
    text.len() >= FOLD_BYTES
        || text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .take(FOLD_LINES)
            .count()
            == FOLD_LINES
}

/// Returns the mention ending at the caret, excluding embedded email addresses.
pub(crate) fn mention(text: &str, cursor: usize) -> Option<Range<usize>> {
    let left = text.get(..cursor)?;
    let token = left.rsplit(char::is_whitespace).next()?;
    token
        .starts_with('@')
        .then_some(cursor - token.len()..cursor)
}

/// Prefers changed paths to the most recent tool observations.
pub(crate) fn candidates<'a>(paths: impl Iterator<Item = &'a str>, query: &str) -> Vec<String> {
    let query = query.to_lowercase();
    let mut result = Vec::new();
    for path in paths.filter(|p| !p.is_empty() && p.to_lowercase().contains(&query)) {
        if !result.iter().any(|p| p == path) {
            result.push(path.to_owned());
        }
        if result.len() == MAX_CANDIDATES {
            break;
        }
    }
    result
}

/// Reconstructs an editable prompt without duplicating encoded context headers.
pub(crate) fn recall(event: &UserMessageEvent) -> Draft {
    let mut draft = Draft::default();
    if let Some(context) = &event.context {
        draft.text = context.body_text.clone();
        draft.attachments = context.attachments.clone();
    } else {
        draft.text = event.text.clone();
    }
    draft
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paste_and_utf8_mention_boundaries() {
        for sep in ["\n", "\r\n", "\r"] {
            assert!(!fold_paste(&["a"; 49].join(sep)));
            assert!(fold_paste(&["a"; 50].join(sep)));
        }
        assert!(!fold_paste(&"a".repeat(4095)));
        assert!(fold_paste(&format!("{}字", "a".repeat(4093))));
        assert_eq!(mention("请看 @目录", 14), Some(7..14));
        assert_eq!(mention("请看 @目录", 13), None);
        assert_eq!(mention("user@a", 6), None);
        assert_eq!(
            candidates(["foo", "FOO2", "foo", "other"].into_iter(), "fo"),
            ["foo", "FOO2"]
        );
    }
}
