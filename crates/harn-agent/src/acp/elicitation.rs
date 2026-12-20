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
            for (key, property) in &schema.properties {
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
                            .map(titled)
                            .or_else(|| p.enum_values.as_ref().map(labels));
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
                            acp::MultiSelectItems::String(items) => labels(&items.values),
                            acp::MultiSelectItems::Titled(items) => titled(&items.options),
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
                    allow_other: options.is_none(),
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
            if answers
                .keys()
                .any(|key| !self.schema.properties.contains_key(key))
            {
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
}
