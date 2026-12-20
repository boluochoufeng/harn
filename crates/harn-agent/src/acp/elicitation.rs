//! Maps ACP form schemas to blocking questions and validates wire answers.

use std::collections::{BTreeMap, BTreeSet};

use agent_client_protocol::v1::schema::{
    self as acp, ElicitationAction as Action, ElicitationContentValue as Content,
    ElicitationPropertySchema as Property,
};
use harn_protocol::{FiniteF64, QuestionConstraint, QuestionItem, QuestionOption};
use serde_json::Value;

use super::drift::{DriftKind, DriftRecorder};
use super::turn::Turn;
use crate::redaction::SecretRedactor;

/// Names the synthetic question used for property-free confirmation forms.
const CONFIRM: &str = "__elicitation_confirm__";

/// Companion property suffixes used by ACP agents (Agy, OMP, Droid) for write-in `Other` text.
const OTHER_SUFFIXES: [&str; 3] = ["__other", "_other", "_custom"];

/// Case-insensitive sentinel option label/value pairing a choice field with a companion `Other` input.
const OTHER_CHOICE: &str = "other";

/// Links a selectable question to a folded free-text companion property.
struct FoldedOther {
    /// Wire property key receiving custom write-in text (for example, `q1_other`).
    companion_key: String,
    /// Original wire value of a hidden `"other"` sentinel option, when present.
    other_choice_wire: Option<String>,
}

/// Preserves vendor secret hints discarded by the standard schema decoder.
pub(super) struct DecodedElicitation {
    request: acp::CreateElicitationRequest,
    secrets: BTreeSet<String>,
}

/// Normalizes password fields before ACP's strict string-format decoding.
///
/// # Errors
/// Returns the schema error for redaction by the transport.
pub(super) fn decode_request(mut params: Value) -> Result<DecodedElicitation, serde_json::Error> {
    let mut secrets = BTreeSet::new();
    if let Some(props) = params
        .pointer_mut("/requestedSchema/properties")
        .and_then(Value::as_object_mut)
    {
        for (key, prop) in props {
            let password = prop["format"] == "password";
            if password
                || prop["writeOnly"] == true
                || ["secret", "isSecret", "sensitive", "writeOnly"]
                    .iter()
                    .any(|name| prop["_meta"][*name] == true)
            {
                secrets.insert(key.clone());
            }
            if password && let Some(object) = prop.as_object_mut() {
                object.remove("format");
            }
        }
    }
    Ok(DecodedElicitation {
        request: serde_json::from_value(params)?,
        secrets,
    })
}

/// Retains the validation rules and original wire values for one outstanding form.
pub(super) struct PendingElicitation {
    /// Correlates the response with the agent's JSON-RPC request.
    pub(super) request_id: acp::RequestId,
    schema: acp::ElicitationSchema,
    secrets: BTreeSet<String>,
    folded_others: BTreeMap<String, FoldedOther>,
}

impl DecodedElicitation {
    /// Queues a supported question or returns the immediate wire response.
    pub(super) fn present(
        self,
        id: acp::RequestId,
        session: &acp::SessionId,
        turn: &mut Turn,
        drift: &mut DriftRecorder,
    ) -> Option<Action> {
        let tool_call_id = match self.request.scope() {
            acp::ElicitationScope::Session(s) if &s.session_id == session => {
                s.tool_call_id.as_ref().map(ToString::to_string)
            }
            acp::ElicitationScope::Request(r) if r.request_id == turn.request_id => None,
            _ => return Some(Action::Cancel),
        };
        let schema = match self.request.mode {
            acp::ElicitationMode::Form(form) => form.requested_schema,
            other => {
                drift.record(
                    DriftKind::Mode,
                    match &other {
                        acp::ElicitationMode::Url(_) => "url",
                        acp::ElicitationMode::Other(other) => &other.mode,
                        _ => "unknown",
                    },
                );
                return Some(Action::Decline);
            }
        };
        let message = self.request.message;
        let required_keys: BTreeSet<&str> = schema
            .required
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        let mut questions = Vec::new();
        let mut folded_others = BTreeMap::new();
        let event_message = if schema.properties.is_empty() {
            questions.push(QuestionItem {
                id: CONFIRM.into(),
                header: non_empty(schema.title.as_deref()).map(str::to_owned),
                question: message,
                options: labels(["Accept", "Decline"]),
                allow_other: false,
                allow_multiple: false,
                is_secret: false,
                required: Some(true),
                constraint: None,
            });
            None
        } else {
            let (detected_folds, skipped_companions) =
                detect_folded_others(&schema.properties, &required_keys, &self.secrets);
            folded_others = detected_folds;
            for (key, property) in &schema.properties {
                if skipped_companions.contains(key) {
                    continue;
                }
                let folded = folded_others.get(key);
                let sentinel = folded.and_then(|f| f.other_choice_wire.as_deref());
                let (title, description, options, constraint) = match property {
                    Property::Boolean(p) => {
                        (&p.title, &p.description, Some(labels(["Yes", "No"])), None)
                    }
                    Property::Integer(p) => {
                        if p.minimum.zip(p.maximum).is_some_and(|(lo, hi)| lo > hi) {
                            return Some(Action::Decline);
                        }
                        (
                            &p.title,
                            &p.description,
                            None,
                            Some(QuestionConstraint::Integer {
                                min: p.minimum,
                                max: p.maximum,
                            }),
                        )
                    }
                    Property::Number(p) => {
                        let min = p.minimum.and_then(FiniteF64::try_new);
                        let max = p.maximum.and_then(FiniteF64::try_new);
                        if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
                            return Some(Action::Decline);
                        }
                        (
                            &p.title,
                            &p.description,
                            None,
                            Some(QuestionConstraint::Number { min, max }),
                        )
                    }
                    Property::String(p) => {
                        let options = p
                            .one_of
                            .as_deref()
                            .map(|opts| {
                                let filtered = filter_titled(opts, sentinel);
                                titled(&filtered)
                            })
                            .or_else(|| {
                                p.enum_values
                                    .as_ref()
                                    .map(|vals| labels(filter_strings(vals, sentinel)))
                            });
                        if options.as_ref().is_some_and(Vec::is_empty) {
                            return Some(Action::Decline);
                        }
                        if options.is_none()
                            && p.min_length
                                .zip(p.max_length)
                                .is_some_and(|(lo, hi)| lo > hi)
                        {
                            return Some(Action::Decline);
                        }
                        let constraint = if options.is_none()
                            && (p.min_length.is_some() || p.max_length.is_some())
                        {
                            Some(QuestionConstraint::Text {
                                min_length: p.min_length,
                                max_length: p.max_length,
                            })
                        } else {
                            None
                        };
                        (&p.title, &p.description, options, constraint)
                    }
                    Property::Array(p) => {
                        let items = match &p.items {
                            acp::MultiSelectItems::String(items) => {
                                labels(filter_strings(&items.values, sentinel))
                            }
                            acp::MultiSelectItems::Titled(items) => {
                                let filtered = filter_titled(&items.options, sentinel);
                                titled(&filtered)
                            }
                            other => {
                                drift.record(
                                    DriftKind::ArrayItems,
                                    match other {
                                        acp::MultiSelectItems::Other(o) => &o.type_,
                                        _ => "unknown",
                                    },
                                );
                                return Some(Action::Decline);
                            }
                        };
                        if items.is_empty()
                            || p.min_items.zip(p.max_items).is_some_and(|(lo, hi)| lo > hi)
                        {
                            return Some(Action::Decline);
                        }
                        let constraint = if p.min_items.is_some() || p.max_items.is_some() {
                            Some(QuestionConstraint::Selection {
                                min_items: p.min_items,
                                max_items: p.max_items,
                            })
                        } else {
                            None
                        };
                        (&p.title, &p.description, Some(items), constraint)
                    }
                    other => {
                        drift.record(
                            DriftKind::Property,
                            match other {
                                Property::Other(o) => &o.type_,
                                _ => "unknown",
                            },
                        );
                        return Some(Action::Decline);
                    }
                };
                let header = non_empty(title.as_deref()).unwrap_or(key.as_str());
                let desc = non_empty(description.as_deref()).unwrap_or(header);
                questions.push(QuestionItem {
                    id: key.clone(),
                    header: Some(header.to_owned()),
                    question: desc.to_owned(),
                    allow_other: options.is_none() || folded.is_some(),
                    options: options.unwrap_or_default(),
                    allow_multiple: matches!(property, Property::Array(_)),
                    is_secret: self.secrets.contains(key),
                    required: Some(required_keys.contains(key.as_str())),
                    constraint,
                });
            }
            let trimmed_message = message.trim();
            if trimmed_message.is_empty()
                || (questions.len() == 1 && questions[0].question == trimmed_message)
            {
                None
            } else {
                Some(message)
            }
        };
        turn.ask(
            PendingElicitation {
                request_id: id,
                schema,
                secrets: self.secrets,
                folded_others,
            },
            tool_call_id,
            event_message,
            questions,
        );
        None
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn find_sentinel_string(values: &[String]) -> Option<Option<String>> {
    if values.is_empty() {
        return None;
    }
    let mut matches = values
        .iter()
        .filter(|v| v.trim().eq_ignore_ascii_case(OTHER_CHOICE));
    let first = matches.next();
    if matches.next().is_some() {
        return None;
    }
    match first {
        Some(sentinel) if values.len() >= 2 => Some(Some(sentinel.clone())),
        Some(_) => None,
        None => Some(None),
    }
}

fn find_sentinel_titled(options: &[acp::EnumOption]) -> Option<Option<String>> {
    if options.is_empty() {
        return None;
    }
    let mut matches = options.iter().filter(|opt| {
        opt.value.trim().eq_ignore_ascii_case(OTHER_CHOICE)
            || opt.title.trim().eq_ignore_ascii_case(OTHER_CHOICE)
    });
    let first = matches.next();
    if matches.next().is_some() {
        return None;
    }
    match first {
        Some(sentinel) if options.len() >= 2 => Some(Some(sentinel.value.clone())),
        Some(_) => None,
        None => Some(None),
    }
}

fn filter_strings<'a>(values: &'a [String], sentinel: Option<&str>) -> Vec<&'a str> {
    values
        .iter()
        .filter(|v| sentinel.is_none_or(|s| v.as_str() != s))
        .map(String::as_str)
        .collect()
}

fn filter_titled(options: &[acp::EnumOption], sentinel: Option<&str>) -> Vec<acp::EnumOption> {
    options
        .iter()
        .filter(|opt| sentinel.is_none_or(|s| opt.value != s))
        .cloned()
        .collect()
}

fn detect_folded_others(
    properties: &BTreeMap<String, Property>,
    required_keys: &BTreeSet<&str>,
    secrets: &BTreeSet<String>,
) -> (BTreeMap<String, FoldedOther>, BTreeSet<String>) {
    let mut folded = BTreeMap::new();
    let mut skipped = BTreeSet::new();
    for (key, property) in properties {
        if OTHER_SUFFIXES.iter().any(|s| key.ends_with(s))
            || skipped.contains(key)
            || secrets.contains(key)
        {
            continue;
        }
        let (other_choice_wire, has_array_bounds) = match property {
            Property::String(p) => {
                let Some(sentinel) = p
                    .one_of
                    .as_deref()
                    .map(find_sentinel_titled)
                    .or_else(|| p.enum_values.as_deref().map(find_sentinel_string))
                    .flatten()
                else {
                    continue;
                };
                (sentinel, false)
            }
            Property::Array(p) => {
                let sentinel_opt = match &p.items {
                    acp::MultiSelectItems::String(items) => find_sentinel_string(&items.values),
                    acp::MultiSelectItems::Titled(items) => find_sentinel_titled(&items.options),
                    _ => None,
                };
                let Some(sentinel) = sentinel_opt else {
                    continue;
                };
                (sentinel, p.min_items.is_some() || p.max_items.is_some())
            }
            _ => continue,
        };
        if (required_keys.contains(key.as_str()) || has_array_bounds) && other_choice_wire.is_none()
        {
            continue;
        }
        for suffix in OTHER_SUFFIXES {
            let companion_key = format!("{key}{suffix}");
            if skipped.contains(&companion_key)
                || required_keys.contains(companion_key.as_str())
                || secrets.contains(&companion_key)
            {
                continue;
            }
            let Some(Property::String(cp)) = properties.get(&companion_key) else {
                continue;
            };
            if cp.one_of.is_some()
                || cp.enum_values.is_some()
                || cp.min_length.is_some()
                || cp.max_length.is_some()
            {
                continue;
            }
            if other_choice_wire.is_none()
                && suffix != "__other"
                && !non_empty(cp.title.as_deref()).is_some_and(|t| {
                    t.eq_ignore_ascii_case("other") || t.eq_ignore_ascii_case("custom")
                })
            {
                continue;
            }
            skipped.insert(companion_key.clone());
            folded.insert(
                key.clone(),
                FoldedOther {
                    companion_key,
                    other_choice_wire,
                },
            );
            break;
        }
    }
    (folded, skipped)
}

fn labels(values: impl IntoIterator<Item = impl Into<String>>) -> Vec<QuestionOption> {
    values
        .into_iter()
        .map(|label| QuestionOption {
            label: label.into(),
            description: None,
        })
        .collect()
}

fn titled(options: &[acp::EnumOption]) -> Vec<QuestionOption> {
    let mut counts = BTreeMap::new();
    for opt in options {
        *counts.entry(&opt.title).or_insert(0) += 1;
    }
    options
        .iter()
        .map(|opt| QuestionOption {
            label: if counts[&opt.title] > 1 {
                format!("{} ({})", opt.title, opt.value)
            } else {
                opt.title.clone()
            },
            description: opt.description.clone(),
        })
        .collect()
}

fn selection(options: &[acp::EnumOption], value: &str) -> Option<String> {
    let index = titled(options)
        .iter()
        .position(|o| o.label == value)
        .or_else(|| options.iter().position(|o| o.value == value))?;
    Some(options[index].value.clone())
}

impl PendingElicitation {
    fn field_label<'a>(&'a self, key: &'a str) -> &'a str {
        let title = match self.schema.properties.get(key) {
            Some(Property::Boolean(p)) => p.title.as_deref(),
            Some(Property::Integer(p)) => p.title.as_deref(),
            Some(Property::Number(p)) => p.title.as_deref(),
            Some(Property::String(p)) => p.title.as_deref(),
            Some(Property::Array(p)) => p.title.as_deref(),
            _ => None,
        };
        non_empty(title).unwrap_or(key)
    }

    /// Validates all answers before registering any secrets for diagnostic redaction.
    ///
    /// # Errors
    /// Reports a reason naming only schema field titles/keys, never any submitted value.
    pub(super) fn answer(
        &self,
        answers: &BTreeMap<String, Vec<String>>,
        redactor: &mut SecretRedactor,
    ) -> Result<Action, String> {
        let mut content = BTreeMap::new();
        if self.schema.properties.is_empty() {
            match answers.get(CONFIRM).map(Vec::as_slice) {
                Some([value]) if value == "Accept" => {}
                Some([value]) if value == "Decline" => return Ok(Action::Decline),
                _ => return Err("choose Accept or Decline".to_owned()),
            }
        } else {
            if answers.keys().any(|key| {
                !self.schema.properties.contains_key(key)
                    || self.folded_others.values().any(|f| f.companion_key == *key)
            }) {
                return Err("unknown form field".to_owned());
            }
            for key in self.schema.required.iter().flatten() {
                if answers.get(key).is_none_or(|values| {
                    values.is_empty() || values.iter().any(|v| v.trim().is_empty())
                }) {
                    return Err(format!(
                        "missing required field \"{}\"",
                        self.field_label(key)
                    ));
                }
            }
            for (key, values) in answers {
                if values.is_empty()
                    || matches!(values.as_slice(), [value] if value.trim().is_empty())
                {
                    continue;
                }
                if let Some(folded) = self.folded_others.get(key) {
                    let (parent_content, custom_text) =
                        parse_folded(&self.schema.properties[key], values, folded).ok_or_else(
                            || format!("invalid answer for \"{}\"", self.field_label(key)),
                        )?;
                    if let Some(value) = parent_content {
                        content.insert(key.clone(), value);
                    }
                    if let Some(text) = custom_text {
                        content.insert(folded.companion_key.clone(), Content::String(text));
                    }
                    continue;
                }
                let value = parse(
                    &self.schema.properties[key],
                    values,
                    self.secrets.contains(key),
                )
                .ok_or_else(|| format!("invalid answer for \"{}\"", self.field_label(key)))?;
                content.insert(key.clone(), value);
            }
            for key in &self.secrets {
                if let Some(value) = content.get(key) {
                    match value {
                        Content::StringArray(values) => {
                            for v in values {
                                redactor.add_secret(v);
                            }
                        }
                        Content::String(v) => redactor.add_secret(v),
                        other => redactor.add_secret(
                            &serde_json::to_string(other)
                                .expect("validated finite ACP values serialize to JSON"),
                        ),
                    }
                }
            }
        }
        Ok(Action::Accept(
            acp::ElicitationAcceptAction::new().content(content),
        ))
    }
}

fn within<T: PartialOrd>(value: T, min: Option<T>, max: Option<T>) -> bool {
    min.is_none_or(|v| value >= v) && max.is_none_or(|v| value <= v)
}

fn parse_folded(
    property: &Property,
    answers: &[String],
    folded: &FoldedOther,
) -> Option<(Option<Content>, Option<String>)> {
    let sentinel = folded.other_choice_wire.as_deref();
    if let Property::Array(p) = property {
        let mut values = Vec::new();
        let mut seen = BTreeSet::new();
        let mut custom_text = None;
        for answer in answers {
            let trimmed = answer.trim();
            if trimmed.is_empty() {
                return None;
            }
            let matched_preset = match &p.items {
                acp::MultiSelectItems::String(s) => filter_strings(&s.values, sentinel)
                    .into_iter()
                    .find(|v| *v == answer)
                    .map(str::to_owned),
                acp::MultiSelectItems::Titled(t) => {
                    let filtered = filter_titled(&t.options, sentinel);
                    selection(&filtered, answer)
                }
                _ => None,
            };
            if let Some(value) = matched_preset {
                if seen.insert(value.clone()) {
                    values.push(value);
                }
            } else {
                if custom_text.is_some() {
                    return None;
                }
                custom_text = Some(trimmed.to_owned());
            }
        }
        if custom_text.is_some()
            && let Some(sentinel_wire) = &folded.other_choice_wire
            && seen.insert(sentinel_wire.clone())
        {
            values.push(sentinel_wire.clone());
        }
        if values.is_empty() {
            return within(0, p.min_items, p.max_items).then_some((None, custom_text));
        }
        return within(values.len() as u64, p.min_items, p.max_items)
            .then_some((Some(Content::StringArray(values)), custom_text));
    }
    let [answer] = answers else { return None };
    let Property::String(p) = property else {
        return None;
    };
    let matched_preset = if let Some(opts) = &p.one_of {
        let filtered = filter_titled(opts, sentinel);
        selection(&filtered, answer)
    } else if let Some(opts) = &p.enum_values {
        filter_strings(opts, sentinel)
            .into_iter()
            .find(|v| *v == answer)
            .map(str::to_owned)
    } else {
        return None;
    };
    if let Some(wire_val) = matched_preset {
        return Some((Some(Content::String(wire_val)), None));
    }
    let text = answer.trim();
    if text.is_empty() {
        return None;
    }
    Some((
        folded.other_choice_wire.clone().map(Content::String),
        Some(text.to_owned()),
    ))
}

fn parse(property: &Property, answers: &[String], is_secret: bool) -> Option<Content> {
    if let Property::Array(p) = property {
        let mut values = Vec::new();
        let mut seen = BTreeSet::new();
        for answer in answers {
            let value = match &p.items {
                acp::MultiSelectItems::String(s) if s.values.contains(answer) => answer.clone(),
                acp::MultiSelectItems::Titled(t) => selection(&t.options, answer)?,
                _ => return None,
            };
            if seen.insert(value.clone()) {
                values.push(value);
            }
        }
        return within(values.len() as u64, p.min_items, p.max_items)
            .then_some(Content::StringArray(values));
    }
    let [answer] = answers else { return None };
    let text = answer.trim();
    match property {
        Property::String(p) => {
            let value = if let Some(opts) = &p.one_of {
                selection(opts, answer)?
            } else if let Some(opts) = &p.enum_values {
                opts.contains(answer).then(|| answer.clone())?
            } else {
                let candidate = if is_secret { answer.as_str() } else { text };
                within(
                    u32::try_from(candidate.chars().count()).ok()?,
                    p.min_length,
                    p.max_length,
                )
                .then(|| candidate.to_owned())?
            };
            Some(Content::String(value))
        }
        Property::Boolean(_) => match text.to_ascii_lowercase().as_str() {
            "yes" | "true" => Some(Content::Boolean(true)),
            "no" | "false" => Some(Content::Boolean(false)),
            _ => None,
        },
        Property::Integer(p) => {
            let n = text.parse().ok()?;
            within(n, p.minimum, p.maximum).then_some(Content::Integer(n))
        }
        Property::Number(p) => {
            let n = text.parse::<f64>().ok()?;
            (n.is_finite() && within(n, p.minimum, p.maximum)).then_some(Content::Number(n))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use harn_protocol::{DriverKind, TurnId};
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use super::*;
    use crate::acp::config::AcpDialect;
    use crate::event::DriverEvent;

    fn present_form(message: &str, schema: Value) -> (Option<Action>, Vec<DriverEvent>, Turn) {
        let session = acp::SessionId::new("sess_test");
        let req_id = acp::RequestId::Number(1);
        let (tx, _rx) = mpsc::channel(8);
        let mut turn = Turn::new(
            TurnId::try_new("trn_1").unwrap(),
            req_id.clone(),
            AcpDialect {
                usage_ends_model_step: false,
                classify_invoke_subagent: false,
                filter_forwarded_child_tools: false,
                restart_runtime_after_interrupt: false,
            },
            tx,
        );
        // Ignore the initial TurnStarted event queued by Turn::new.
        turn.outbound.clear();
        let mut drift = DriftRecorder::new(DriverKind::Agy);
        let params = json!({
            "mode": "form",
            "sessionId": "sess_test",
            "message": message,
            "requestedSchema": schema,
        });
        let decoded = decode_request(params).unwrap();
        let action = decoded.present(req_id, &session, &mut turn, &mut drift);
        let events = turn.outbound.drain(..).map(Result::unwrap).collect();
        (action, events, turn)
    }

    #[test]
    fn all_optional_form_accepts_empty_content() {
        let (action, _, turn) = present_form(
            "Optional settings",
            json!({
                "type": "object",
                "properties": {
                    "note": { "type": "string", "minLength": 2 },
                    "ratio": { "type": "number", "minimum": 0.5 }
                }
            }),
        );
        assert!(action.is_none());
        let pending = turn.elicitations.values().next().unwrap();
        let mut redactor = SecretRedactor::default();
        let result = pending.answer(&BTreeMap::new(), &mut redactor).unwrap();
        assert_eq!(
            result,
            Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::new()))
        );
    }

    #[test]
    fn single_question_deduplicates_matching_trimmed_message() {
        let (action, events, _) = present_form(
            "  Pick an option  ",
            json!({
                "type": "object",
                "properties": {
                    "env": { "type": "string", "description": "Pick an option" }
                }
            }),
        );
        assert!(action.is_none());
        let [
            DriverEvent::QuestionAsked {
                message, questions, ..
            },
        ] = events.as_slice()
        else {
            panic!("expected single QuestionAsked event, got {events:?}");
        };
        assert_eq!(*message, None);
        assert_eq!(questions[0].question, "Pick an option");
    }

    #[test]
    fn declines_empty_choices_and_inverted_bounds() {
        let cases = [
            json!({ "type": "object", "properties": { "a": { "type": "string", "enum": [] } } }),
            json!({ "type": "object", "properties": { "a": { "type": "string", "oneOf": [] } } }),
            json!({ "type": "object", "properties": { "a": { "type": "array", "items": { "type": "string", "enum": [] } } } }),
            json!({ "type": "object", "properties": { "a": { "type": "integer", "minimum": 5, "maximum": 2 } } }),
            json!({ "type": "object", "properties": { "a": { "type": "number", "minimum": 2.5, "maximum": 1.5 } } }),
            json!({ "type": "object", "properties": { "a": { "type": "string", "minLength": 4, "maxLength": 2 } } }),
            json!({ "type": "object", "properties": { "a": { "type": "array", "items": { "type": "string", "enum": ["x"] }, "minItems": 2, "maxItems": 1 } } }),
        ];
        for schema in cases {
            let (action, events, _) = present_form("Invalid schema", schema);
            assert_eq!(action, Some(Action::Decline));
            assert!(events.is_empty());
        }
    }

    #[test]
    fn blank_title_and_description_fall_back_to_field_key() {
        let (action, events, turn) = present_form(
            "Configure",
            json!({
                "type": "object",
                "required": ["api_key"],
                "properties": {
                    "api_key": { "type": "string", "title": "   ", "description": "" }
                }
            }),
        );
        assert!(action.is_none());
        let [DriverEvent::QuestionAsked { questions, .. }] = events.as_slice() else {
            panic!("expected single QuestionAsked event");
        };
        assert_eq!(questions[0].header.as_deref(), Some("api_key"));
        assert_eq!(questions[0].question, "api_key");

        let pending = turn.elicitations.values().next().unwrap();
        let mut redactor = SecretRedactor::default();
        let err = pending.answer(&BTreeMap::new(), &mut redactor).unwrap_err();
        assert_eq!(err, "missing required field \"api_key\"");
    }

    #[test]
    fn secret_whitespace_skips_blank_optional_and_preserves_padded_value() {
        let (action, _, turn) = present_form(
            "Secrets",
            json!({
                "type": "object",
                "properties": {
                    "opt_secret": { "type": "string", "writeOnly": true, "minLength": 6 },
                    "padded": { "type": "string", "format": "password", "minLength": 6, "maxLength": 6 }
                }
            }),
        );
        assert!(action.is_none());
        let pending = turn.elicitations.values().next().unwrap();
        let mut redactor = SecretRedactor::default();
        let answers = BTreeMap::from([
            ("opt_secret".to_owned(), vec!["   ".to_owned()]),
            ("padded".to_owned(), vec!["  ab  ".to_owned()]),
        ]);
        let result = pending.answer(&answers, &mut redactor).unwrap();
        assert_eq!(
            result,
            Action::Accept(
                acp::ElicitationAcceptAction::new().content(BTreeMap::from([(
                    "padded".to_owned(),
                    Content::String("  ab  ".to_owned()),
                )]))
            )
        );
        assert_eq!(redactor.redact_str("echo   ab  !"), "echo [REDACTED]!");
        assert_eq!(redactor.redact_str("keep   spaces"), "keep   spaces");
    }

    #[test]
    fn folds_agy_style_split_other_fields_and_round_trips_answers() {
        let schema = json!({
            "type": "object",
            "properties": {
                "q1": {
                    "type": "string",
                    "title": "Favorite color?",
                    "oneOf": [
                        { "const": "1", "title": "Red" },
                        { "const": "2", "title": "Blue" },
                        { "const": "3", "title": "Green" }
                    ]
                },
                "q1_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "Optional free-form answer to: Favorite color?"
                },
                "q2": {
                    "type": "array",
                    "title": "Pick tags",
                    "items": {
                        "anyOf": [
                            { "const": "1", "title": "Alpha" },
                            { "const": "2", "title": "Beta" },
                            { "const": "3", "title": "Gamma" }
                        ]
                    }
                },
                "q2_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "Optional free-form answer to: Pick tags"
                }
            }
        });
        let (action, events, turn) = present_form("The agent has 2 questions.", schema);
        assert!(action.is_none());
        let [DriverEvent::QuestionAsked { questions, .. }] = events.as_slice() else {
            panic!("expected QuestionAsked event");
        };
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].id, "q1");
        assert!(questions[0].allow_other);
        assert_eq!(questions[1].id, "q2");
        assert!(questions[1].allow_other && questions[1].allow_multiple);

        let pending = turn.elicitations.values().next().unwrap();
        let mut redactor = SecretRedactor::default();

        // Preset single-select + preset-only multi-select.
        let r1 = pending
            .answer(
                &BTreeMap::from([
                    ("q1".to_owned(), vec!["Blue".to_owned()]),
                    (
                        "q2".to_owned(),
                        vec!["Alpha".to_owned(), "Gamma".to_owned()],
                    ),
                ]),
                &mut redactor,
            )
            .unwrap();
        assert_eq!(
            r1,
            Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::from([
                ("q1".to_owned(), Content::String("2".to_owned())),
                (
                    "q2".to_owned(),
                    Content::StringArray(vec!["1".to_owned(), "3".to_owned()]),
                ),
            ])))
        );

        // Custom single-select + custom-only multi-select (omits q2 rather than sending []).
        let r2 = pending
            .answer(
                &BTreeMap::from([
                    ("q1".to_owned(), vec!["  Purple  ".to_owned()]),
                    ("q2".to_owned(), vec!["Delta".to_owned()]),
                ]),
                &mut redactor,
            )
            .unwrap();
        assert_eq!(
            r2,
            Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::from([
                ("q1_other".to_owned(), Content::String("Purple".to_owned())),
                ("q2_other".to_owned(), Content::String("Delta".to_owned())),
            ])))
        );

        // Combined preset + custom multi-select.
        let r3 = pending
            .answer(
                &BTreeMap::from([(
                    "q2".to_owned(),
                    vec!["Alpha".to_owned(), "Delta".to_owned()],
                )]),
                &mut redactor,
            )
            .unwrap();
        assert_eq!(
            r3,
            Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::from([
                ("q2".to_owned(), Content::StringArray(vec!["1".to_owned()])),
                ("q2_other".to_owned(), Content::String("Delta".to_owned())),
            ])))
        );

        // Rejects multiple custom values on multi-select, multiple values on single-select,
        // and direct submission of folded companion keys.
        assert!(
            pending
                .answer(
                    &BTreeMap::from([("q2".to_owned(), vec!["X".to_owned(), "Y".to_owned()])]),
                    &mut redactor,
                )
                .is_err()
        );
        assert!(
            pending
                .answer(
                    &BTreeMap::from([
                        ("q1".to_owned(), vec!["Red".to_owned(), "Blue".to_owned()],)
                    ]),
                    &mut redactor,
                )
                .is_err()
        );
        assert_eq!(
            pending
                .answer(
                    &BTreeMap::from([("q1_other".to_owned(), vec!["Purple".to_owned()])]),
                    &mut redactor,
                )
                .unwrap_err(),
            "unknown form field"
        );
    }

    #[test]
    fn folds_single_question_agy_form_into_single_item() {
        let (action, events, _) = present_form(
            "Choose color",
            json!({
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Color",
                        "description": "Choose color",
                        "enum": ["Red", "Blue"]
                    },
                    "q1_other": {
                        "type": "string",
                        "title": "Other"
                    }
                }
            }),
        );
        assert!(action.is_none());
        let [
            DriverEvent::QuestionAsked {
                message, questions, ..
            },
        ] = events.as_slice()
        else {
            panic!("expected QuestionAsked event");
        };
        assert_eq!(*message, None);
        assert_eq!(questions.len(), 1);
        assert!(questions[0].allow_other);
    }

    #[test]
    fn folds_sentinel_other_choice_for_required_and_bounded_fields() {
        let schema = json!({
            "type": "object",
            "required": ["color"],
            "properties": {
                "color": {
                    "type": "string",
                    "title": "Color",
                    "enum": ["red", "blue", "other"]
                },
                "color__other": { "type": "string" },
                "tags": {
                    "type": "array",
                    "title": "Tags",
                    "minItems": 1,
                    "maxItems": 2,
                    "items": { "type": "string", "enum": ["a", "b", "other"] }
                },
                "tags_custom": { "type": "string", "title": "Custom" }
            }
        });
        let (action, events, turn) = present_form("Pick options", schema);
        assert!(action.is_none());
        let [DriverEvent::QuestionAsked { questions, .. }] = events.as_slice() else {
            panic!("expected QuestionAsked event");
        };
        assert_eq!(questions.len(), 2);
        assert!(questions[0].allow_other);
        assert_eq!(
            questions[0]
                .options
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>(),
            ["red", "blue"]
        );
        assert!(questions[1].allow_other && questions[1].allow_multiple);
        assert_eq!(
            questions[1]
                .options
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );

        let pending = turn.elicitations.values().next().unwrap();
        let mut redactor = SecretRedactor::default();

        // Custom text (and literal "other") write sentinel + companion key.
        for custom in ["teal", "other"] {
            let res = pending
                .answer(
                    &BTreeMap::from([
                        ("color".to_owned(), vec![custom.to_owned()]),
                        ("tags".to_owned(), vec!["z".to_owned()]),
                    ]),
                    &mut redactor,
                )
                .unwrap();
            assert_eq!(
                res,
                Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::from([
                    ("color".to_owned(), Content::String("other".to_owned())),
                    (
                        "color__other".to_owned(),
                        Content::String(custom.to_owned())
                    ),
                    (
                        "tags".to_owned(),
                        Content::StringArray(vec!["other".to_owned()])
                    ),
                    ("tags_custom".to_owned(), Content::String("z".to_owned())),
                ])))
            );
        }

        // Preset + custom satisfies maxItems: 2.
        let combined = pending
            .answer(
                &BTreeMap::from([
                    ("color".to_owned(), vec!["red".to_owned()]),
                    ("tags".to_owned(), vec!["a".to_owned(), "z".to_owned()]),
                ]),
                &mut redactor,
            )
            .unwrap();
        assert_eq!(
            combined,
            Action::Accept(acp::ElicitationAcceptAction::new().content(BTreeMap::from([
                ("color".to_owned(), Content::String("red".to_owned())),
                (
                    "tags".to_owned(),
                    Content::StringArray(vec!["a".to_owned(), "other".to_owned()]),
                ),
                ("tags_custom".to_owned(), Content::String("z".to_owned())),
            ])))
        );
    }

    #[test]
    fn skips_folding_for_non_matching_or_constrained_companions() {
        let schema = json!({
            "type": "object",
            "required": ["req_parent", "req_comp_other"],
            "properties": {
                "region": { "type": "string", "enum": ["us", "eu"] },
                "region_other": { "type": "string", "title": "Backup region" },
                "req_parent": { "type": "string", "enum": ["a", "b"] },
                "req_parent_other": { "type": "string", "title": "Other" },
                "req_comp": { "type": "string", "enum": ["a", "b"] },
                "req_comp_other": { "type": "string", "title": "Other" },
                "len_comp": { "type": "string", "enum": ["a", "b"] },
                "len_comp_other": { "type": "string", "title": "Other", "minLength": 2 },
                "sec_comp": { "type": "string", "enum": ["a", "b"] },
                "sec_comp_other": { "type": "string", "title": "Other", "writeOnly": true },
                "arr_bounded": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "string", "enum": ["x", "y"] }
                },
                "arr_bounded_other": { "type": "string", "title": "Other" }
            }
        });
        let (action, events, _) = present_form("Guardrails", schema);
        assert!(action.is_none());
        let [DriverEvent::QuestionAsked { questions, .. }] = events.as_slice() else {
            panic!("expected QuestionAsked event");
        };
        assert_eq!(questions.len(), 12);
        assert!(
            questions
                .iter()
                .all(|q| q.options.is_empty() || !q.allow_other)
        );
    }
}
