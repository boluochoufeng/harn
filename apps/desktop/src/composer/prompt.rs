//! Serializes ordered context blocks while preserving structured replay data.

use harn_protocol::{DiffSide, PromptAttachment as Attachment, PromptContext};

/// Keeps driver input and its presentation together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedPrompt {
    /// Contains the complete driver prompt.
    pub(crate) text: String,
    /// Preserves literal context markers and original attachment metadata.
    pub(crate) context: Option<PromptContext>,
}

impl PreparedPrompt {
    /// Encodes only supported attachments, refusing to silently omit unknown content.
    pub(crate) fn prepare(body: &str, attachments: &[Attachment]) -> Option<Self> {
        let body = body.trim();
        let mut blocks = attachments.iter().map(block).collect::<Option<Vec<_>>>()?;
        if !body.is_empty() {
            blocks.push(body.to_owned());
        }
        let context =
            (!attachments.is_empty() || body.starts_with("[Context: ")).then(|| PromptContext {
                body_text: body.to_owned(),
                attachments: attachments.to_vec(),
            });
        Some(Self {
            text: blocks.join("\n\n"),
            context,
        })
    }
}

fn fenced(header: String, body: &str) -> String {
    let longest = body
        .split(|ch| ch != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(3.max(longest + 1));
    format!("{header}\n{fence}\n{body}\n{fence}")
}

fn block(attachment: &Attachment) -> Option<String> {
    let (kind, label, payload) = match attachment {
        Attachment::File { label, payload, .. } => ("File", label, payload),
        Attachment::Paste { label, payload, .. } => ("Paste", label, payload),
        Attachment::Quote { label, payload, .. } => ("Quote", label, payload),
        Attachment::Dom { label, payload, .. } => ("DOM", label, payload),
        Attachment::DiffNote {
            file_path,
            payload,
            diff_note: note,
            ..
        } => {
            let mut range = format!("L{}", note.start_line);
            if note.end_line != note.start_line {
                range.push_str(&format!("-L{}", note.end_line));
            }
            let old = note.side == DiffSide::Old;
            let side = if old { "deleted old " } else { "" };
            let header = format!("[Context: Diff · {file_path} ({side}{range})]");
            let excerpt = note
                .anchor
                .as_ref()
                .map(|anchor| {
                    anchor
                        .target_lines
                        .iter()
                        .map(|line| {
                            if old {
                                format!("-{line}")
                            } else {
                                line.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            return Some(if excerpt.is_empty() {
                fenced(header, payload)
            } else {
                fenced(header, &format!("{excerpt}\n\n{payload}"))
            });
        }
        _ => return None,
    };
    let prefix = format!("{kind} · ");
    let header = format!(
        "[Context: {prefix}{}]",
        label.strip_prefix(&prefix).unwrap_or(label)
    );
    if let Attachment::File { file_path, .. } = attachment
        && (payload.is_empty() || payload == label || payload == file_path)
    {
        return Some(header);
    }
    Some(fenced(header, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::{ComposerInputGuard, CompositionState, SubmitDecision, SubmitTrigger};
    #[test]
    fn attachment_only_prompts_preserve_order_and_cannot_close_the_fence() {
        let attachments = [
            Attachment::File {
                id: "1".into(),
                label: "a.rs".into(),
                file_path: "a.rs".into(),
                payload: "a.rs".into(),
            },
            Attachment::Paste {
                id: "2".into(),
                label: "Paste · 5 lines".into(),
                payload: "a\n````\nb".into(),
            },
        ];
        let p = PreparedPrompt::prepare(" ", &attachments).unwrap();
        assert_eq!(
            p.text,
            "[Context: File · a.rs]\n\n[Context: Paste · 5 lines]\n`````\na\n````\nb\n`````"
        );
        assert_eq!(
            ComposerInputGuard::new().decide_submit(
                SubmitTrigger::Enter,
                CompositionState::Inactive,
                &p
            ),
            SubmitDecision::Submit
        );
        assert_eq!(p.context.unwrap().attachments, attachments);
    }
    #[test]
    fn literal_headers_are_not_reparsed_as_chips() {
        let p = PreparedPrompt::prepare(" [Context: literal] ", &[]).unwrap();
        assert_eq!(p.context.unwrap().body_text, "[Context: literal]");
        assert!(
            PreparedPrompt::prepare(" hello ", &[])
                .unwrap()
                .context
                .is_none()
        );
    }
}
