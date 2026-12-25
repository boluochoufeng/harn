//! Validates structured answers and bounds non-sensitive drafts by decision identity.

use super::Key;
use harn_protocol::{QuestionConstraint as Constraint, QuestionItem};
use std::collections::{BTreeMap, VecDeque};

/// Bounds inactive forms per window to match the workbench retention policy.
const MAX_SESSIONS: usize = 32;

/// Selects one question at a time or a scrollable form.
#[derive(Default, PartialEq, Eq, Clone, Copy)]
pub(crate) enum ViewMode {
    /// Presents only the active item.
    #[default]
    Step,
    /// Presents all items in order.
    All,
}

/// Keeps presets independent from free text when switching to Other and back.
#[derive(Default)]
pub(crate) struct Answer {
    /// Retains the order of selection.
    pub(crate) selected: Vec<String>,
    /// Includes free text alongside the current presets.
    pub(crate) other: bool,
    /// Holds only non-sensitive text outside the mounted form.
    pub(crate) text: String,
}

impl Answer {
    /// Selects or toggles a preset, with the final index reserved for Other.
    pub(crate) fn choose(&mut self, q: &QuestionItem, index: usize) {
        if let Some(option) = q.options.get(index) {
            if !q.allow_multiple {
                self.selected.clear();
                self.other = false;
            }
            if let Some(i) = self.selected.iter().position(|s| s == &option.label) {
                self.selected.remove(i);
            } else {
                self.selected.push(option.label.clone());
            }
        } else if q.allow_other && index == q.options.len() {
            if !q.allow_multiple {
                self.selected.clear();
            }
            self.other = !q.allow_multiple || !self.other;
        }
    }

    fn values<'a>(&'a self, q: &QuestionItem, text: &'a str) -> Vec<&'a str> {
        let mut values: Vec<_> = self.selected.iter().map(String::as_str).collect();
        if (q.options.is_empty() || self.other) && !text.trim().is_empty() {
            let value = if q.is_secret { text } else { text.trim() };
            if !values.contains(&value) {
                values.push(value);
            }
        }
        values
    }
}

/// Holds navigation and choices independently of native input entities.
#[derive(Default)]
pub(crate) struct Session {
    /// Tracks one draft for each question in request order.
    pub(crate) answers: Vec<Answer>,
    /// Selects the current question even in the expanded view.
    pub(crate) active_index: usize,
    /// Preserves the chosen form layout.
    pub(crate) view_mode: ViewMode,
    /// Keeps a minimized form out of the reading area.
    pub(crate) collapsed: bool,
}

/// Retains only inactive forms, evicting the least recently left one first.
#[derive(Default)]
pub(crate) struct QuestionDraftBook(VecDeque<(Key, Session)>);

impl QuestionDraftBook {
    /// Moves a draft into the active form without retaining a second copy.
    pub(crate) fn take(&mut self, key: &Key, items: &[QuestionItem]) -> Session {
        let mut session = self
            .0
            .iter()
            .position(|(k, _)| k == key)
            .and_then(|i| self.0.remove(i))
            .map(|(_, s)| s)
            .unwrap_or_default();
        session.answers.resize_with(items.len(), Answer::default);
        session.active_index = session.active_index.min(items.len().saturating_sub(1));
        session
    }

    /// Drops all secret choices and text before inserting an inactive form.
    pub(crate) fn save(&mut self, key: Key, items: &[QuestionItem], mut session: Session) {
        session.answers.truncate(items.len());
        for (answer, item) in session.answers.iter_mut().zip(items) {
            if item.is_secret {
                *answer = Answer::default();
            }
        }
        self.0.retain(|(k, _)| k != &key);
        if self.0.len() >= MAX_SESSIONS {
            self.0.pop_front();
        }
        self.0.push_back((key, session));
    }

    /// Removes settled requests even if the user is reading a different thread.
    pub(crate) fn retain(&mut self, mut pending: impl FnMut(&Key) -> bool) {
        self.0.retain(|(key, _)| pending(key));
    }
}

/// Carries only presentation-safe validation data, never field values.
pub(crate) struct Validation {
    /// Indicates which items have a nonblank answer.
    pub(crate) answered: Vec<bool>,
    /// Associates a safe diagnostic with each invalid field.
    pub(crate) errors: Vec<Option<&'static str>>,
}

impl Validation {
    /// Rejects empty questionnaires as well as invalid or missing answers.
    pub(crate) fn valid(&self) -> bool {
        !self.errors.is_empty() && self.errors.iter().all(Option::is_none)
    }
}

fn within<T: PartialOrd>(v: T, min: Option<T>, max: Option<T>) -> bool {
    min.is_none_or(|lo| v >= lo) && max.is_none_or(|hi| v <= hi)
}

fn error(q: &QuestionItem, answer: &Answer, raw: &str, n: usize) -> Option<&'static str> {
    if n == 0 {
        return (q.required == Some(true)).then_some("This field is required.");
    }
    let constraint = q.constraint.as_ref()?;
    if !q.options.is_empty() && !answer.other && !matches!(constraint, Constraint::Selection { .. })
    {
        return None;
    }
    let text = raw.trim();
    match *constraint {
        Constraint::Text {
            min_length,
            max_length,
        } => {
            let length = if q.is_secret { raw } else { text }.chars().count();
            (!within(
                length,
                min_length.map(|v| v as usize),
                max_length.map(|v| v as usize),
            ))
            .then_some("Check the character count.")
        }
        Constraint::Integer { min, max } => {
            (!text.parse::<i64>().is_ok_and(|n| within(n, min, max)))
                .then_some("Enter a whole number within the allowed range.")
        }
        Constraint::Number { min, max } => (!text
            .parse::<f64>()
            .is_ok_and(|v| v.is_finite() && within(v, min.map(f64::from), max.map(f64::from))))
        .then_some("Enter a finite number within the allowed range."),
        Constraint::Selection {
            min_items,
            max_items,
        } => (!within(n as u64, min_items, max_items))
            .then_some("Check the number of selected options."),
        _ => Some("Unsupported constraint."),
    }
}

/// Borrows typed input just for validation, including whitespace in nonblank secrets.
pub(crate) fn validate<'a>(
    items: &[QuestionItem],
    session: &Session,
    text: impl Fn(usize) -> &'a str,
) -> Validation {
    let mut answered = Vec::new();
    let mut errors = Vec::new();
    for (i, q) in items.iter().enumerate() {
        let a = &session.answers[i];
        let raw = text(i);
        let values = a.values(q, raw);
        answered.push(!values.is_empty());
        errors.push(error(q, a, raw, values.len()));
    }
    if items.iter().any(|q| q.required.is_none())
        && !items.iter().any(|q| q.required == Some(true))
        && !answered.contains(&true)
    {
        errors[0] = Some("Answer at least one question.");
    }
    Validation { answered, errors }
}

/// Copies only submitted nonblank fields into the transient RPC payload.
pub(crate) fn build_answer_payload<'a>(
    items: &[QuestionItem],
    session: &Session,
    text: impl Fn(usize) -> &'a str,
) -> BTreeMap<String, Vec<String>> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, q)| {
            let values = session.answers[i].values(q, text(i));
            (!values.is_empty()).then(|| {
                (
                    q.id.clone(),
                    values.into_iter().map(str::to_owned).collect(),
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(index: usize) -> Key {
        Key {
            thread: format!("thread-{index}").parse().unwrap(),
            turn: "turn".parse().unwrap(),
            approval: "approval".parse().unwrap(),
        }
    }

    fn form(items: &[QuestionItem]) -> Session {
        QuestionDraftBook::default().take(&key(0), items)
    }
    fn item(required: Option<bool>) -> QuestionItem {
        serde_json::from_value(json!({"id":"field","question":"Answer","allow_other":false,"allow_multiple":false,"is_secret":false,"required":required}))
            .unwrap()
    }

    #[test]
    fn explicit_required_optional_and_unspecified_fields_have_distinct_rules() {
        let check = |flags: &[Option<bool>], answers: &[&str]| {
            let items = flags.iter().copied().map(item).collect::<Vec<_>>();
            validate(&items, &form(&items), |i| answers[i]).valid()
        };
        assert!(!check(&[], &[]));
        assert!(check(&[Some(false), Some(false)], &["", ""]));
        assert!(!check(&[None, Some(false)], &["", " "]));
        assert!(check(&[None, Some(false)], &["", "one"]));
        assert!(!check(&[Some(true), None], &["", "one"]));
        assert!(check(&[Some(true), None], &["one", ""]));
        assert!(!check(&[Some(true), Some(true)], &["one", ""]));
    }

    #[test]
    fn numeric_bounds_reject_overflow_non_decimal_and_non_finite_answers() {
        let mut q = item(Some(false));
        let valid = |q: &QuestionItem, text: &str| {
            let items = std::slice::from_ref(q);
            validate(items, &form(items), |_| text).valid()
        };
        q.constraint = Some(Constraint::Integer {
            min: None,
            max: None,
        });
        for v in [i64::MIN, i64::MAX] {
            assert!(valid(&q, &v.to_string()));
        }
        for v in [
            "9223372036854775808",
            "-9223372036854775809",
            "1.0",
            "1e3",
            "0x1",
        ] {
            assert!(!valid(&q, v));
        }
        q.constraint = Some(Constraint::Integer {
            min: Some(-1),
            max: Some(2),
        });
        assert!(valid(&q, " +2 ") && !valid(&q, "-2") && !valid(&q, "3"));
        q.constraint = Some(Constraint::Number {
            min: Some((-0.5).try_into().unwrap()),
            max: Some(12.0.try_into().unwrap()),
        });
        for v in ["-0.5", ".2", "1.2e1", "12."] {
            assert!(valid(&q, v));
        }
        for v in ["0x10", "NaN", "inf", "Infinity", "1e309", "-0.501", "12.1"] {
            assert!(!valid(&q, v));
        }
    }

    #[test]
    fn text_length_counts_scalars_and_keeps_nonblank_secret_whitespace() {
        let mut q = item(Some(true));
        q.constraint = Some(Constraint::Text {
            min_length: Some(7),
            max_length: Some(7),
        });
        q.is_secret = true;
        let mut items = [q];
        let s = form(&items);
        for text in ["  abc  ", "  a字🙂  "] {
            assert!(validate(&items, &s, |_| text).valid());
            assert_eq!(build_answer_payload(&items, &s, |_| text)["field"], [text]);
        }
        for text in ["abcdef", "abcdefgh", "       "] {
            assert!(!validate(&items, &s, |_| text).valid());
        }
        items[0].is_secret = false;
        assert!(!validate(&items, &s, |_| "  abc  ").valid());
        assert_eq!(
            build_answer_payload(&items, &s, |_| "  abc  ")["field"],
            ["abc"]
        );
    }

    #[test]
    fn other_text_is_independent_of_preset_and_selection_count() {
        let mut q:QuestionItem=serde_json::from_value(json!({"id":"f","question":"Pick","options":[{"label":"A"},{"label":"B"}],"allow_other":true,"allow_multiple":false,"is_secret":false,"required":true})).unwrap();
        let mut s = form(std::slice::from_ref(&q));
        s.answers[0].choose(&q, 2);
        s.answers[0].choose(&q, 0);
        let payload = |s: &Session, q: &QuestionItem| {
            build_answer_payload(std::slice::from_ref(q), s, |_| " custom ")
        };
        assert_eq!(payload(&s, &q)["f"], ["A"]);
        s.answers[0].choose(&q, 2);
        assert_eq!(payload(&s, &q)["f"], ["custom"]);
        q.allow_multiple = true;
        q.constraint = Some(Constraint::Selection {
            min_items: Some(2),
            max_items: Some(2),
        });
        let valid = |s: &Session| validate(std::slice::from_ref(&q), s, |_| " custom ").valid();
        assert!(!valid(&s));
        s.answers[0].choose(&q, 0);
        assert!(valid(&s));
        s.answers[0].choose(&q, 1);
        assert!(!valid(&s));
        s.answers[0].choose(&q, 2);
        assert!(valid(&s));
    }

    #[test]
    fn draft_retention_evicts_oldest_and_drops_all_sensitive_choices() {
        let mut secret = item(Some(true));
        secret.is_secret = true;
        let items = [item(None), secret];
        let mut book = QuestionDraftBook::default();
        for i in 0..=MAX_SESSIONS {
            let mut s = book.take(&key(i), &items);
            s.active_index = 1;
            s.collapsed = true;
            s.view_mode = ViewMode::All;
            s.answers[0].text = "retained".into();
            s.answers[1].text = "private".into();
            s.answers[1].selected.push("sensitive".into());
            s.answers[1].other = true;
            book.save(key(i), &items, s);
        }
        assert_eq!(book.0.len(), MAX_SESSIONS);
        assert!(book.take(&key(0), &items).answers[0].text.is_empty());
        let restored = book.take(&key(1), &items);
        assert!(
            restored.collapsed && restored.active_index == 1 && restored.view_mode == ViewMode::All
        );
        assert_eq!(restored.answers[0].text, "retained");
        let a = &restored.answers[1];
        assert!(a.text.is_empty() && a.selected.is_empty() && !a.other);
    }
}
