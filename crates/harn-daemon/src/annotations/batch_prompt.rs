//! Renders reconciled annotations as a Markdown prompt and replayable diff-note attachments.

use std::fmt::Write as _;

use harn_protocol::{
    DiffNoteAttachmentOrigin, DiffNoteAttachmentRef, DiffSide, PromptAttachment,
    PromptAttachmentKind, PromptContext, RpcErrorObject,
};
use harn_store::AnnotationRecord;

use super::anchor::{AnnotationAnchor, LineRange, parse_anchor};

/// Maximum assembled Markdown prompt byte size for `annotation.send_batch` so the resulting
/// `user_message` event stays comfortably below [`harn_protocol::MAX_FRAME_BYTES`] (16 MiB).
const MAX_BATCH_PROMPT_BYTES: usize = 2 * 1024 * 1024;

/// Computes a Markdown backtick code fence guaranteed not to collide with any backtick sequence
/// inside `code` (minimum length 3).
fn dynamic_backtick_fence(code: &str) -> String {
    let mut max_run: usize = 0;
    let mut cur_run: usize = 0;
    for byte in code.bytes() {
        if byte == b'`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn format_diff_note_chip_label(file_path: &str, side: DiffSide, range_label: &str) -> String {
    let base = file_path.rsplit('/').next().unwrap_or(file_path);
    format!("{base}:{range_label} ({side})")
}

/// Assembles both the canonical plain-text Markdown prompt for the agent driver and the replayable
/// [`PromptContext`] from already-reconciled annotation anchors, enforcing [`MAX_BATCH_PROMPT_BYTES`]
/// incrementally so oversized batches fail before allocating unbounded strings.
///
/// # Errors
///
/// Rejects batches that exceed the prompt size limit.
pub(super) fn assemble_batch_submission(
    records: &[AnnotationRecord],
    extra_note: Option<&str>,
) -> Result<(String, PromptContext), RpcErrorObject> {
    let mut sorted: Vec<&AnnotationRecord> = records.iter().collect();
    sorted.sort_by(|a, b| {
        let side_rank = |side: DiffSide| match side {
            DiffSide::Old => 0u8,
            DiffSide::New | _ => 1u8,
        };
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| side_rank(a.side).cmp(&side_rank(b.side)))
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });

    let trimmed_extra = extra_note.map(str::trim).filter(|note| !note.is_empty());
    let mut prompt = String::from("Please address the following diff review annotations:\n");
    if let Some(note) = trimmed_extra {
        if prompt.len().saturating_add(note.len()) > MAX_BATCH_PROMPT_BYTES {
            return Err(RpcErrorObject::invalid_params(format!(
                "annotation batch extra_note exceeds maximum prompt size of {MAX_BATCH_PROMPT_BYTES} bytes"
            )));
        }
        let _ = write!(prompt, "\nAdditional instructions:\n{note}\n");
    }

    let mut attachments = Vec::with_capacity(sorted.len());
    for (idx, rec) in sorted.iter().enumerate() {
        let range_label = LineRange::from_record(rec).format_label();
        let heading = match rec.side {
            DiffSide::Old => format!(
                "### {}. `{}` (deleted old {range_label})",
                idx + 1,
                rec.file_path
            ),
            DiffSide::New | _ => format!("### {}. `{}` ({range_label})", idx + 1, rec.file_path),
        };
        let _ = write!(prompt, "\n{heading}\n");

        // Use the verified anchor snapshot directly rather than re-reading disk, guaranteeing the
        // rendered excerpt matches the exact code verified during pre-send reconciliation.
        let parsed_anchor = parse_anchor(&rec.anchor_json);
        let excerpt_lines = parsed_anchor
            .as_ref()
            .map_or_default(|a| a.target_lines.as_slice());
        if !excerpt_lines.is_empty() {
            let excerpt_body = match rec.side {
                DiffSide::Old => excerpt_lines
                    .iter()
                    .map(|line| format!("-{line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                DiffSide::New | _ => excerpt_lines.join("\n"),
            };
            let fence = dynamic_backtick_fence(&excerpt_body);
            let lang = if rec.side == DiffSide::Old {
                "diff"
            } else {
                ""
            };
            let _ = write!(prompt, "{fence}{lang}\n{excerpt_body}\n{fence}\n");
        }

        let trimmed_body = rec.body_md.trim();
        let _ = write!(prompt, "\n{trimmed_body}\n");
        if prompt.len() > MAX_BATCH_PROMPT_BYTES {
            return Err(RpcErrorObject::invalid_params(format!(
                "assembled annotation batch prompt exceeds maximum of {MAX_BATCH_PROMPT_BYTES} bytes"
            )));
        }

        attachments.push(PromptAttachment {
            id: format!("ann:{}", rec.id),
            kind: PromptAttachmentKind::DiffNote,
            label: format_diff_note_chip_label(&rec.file_path, rec.side, &range_label),
            payload: trimmed_body.to_owned(),
            file_path: Some(rec.file_path.clone()),
            source_thread_id: None,
            source_turn_id: None,
            diff_note: Some(DiffNoteAttachmentRef {
                annotation_id: rec.id.clone(),
                scope: rec.scope,
                side: rec.side,
                start_line: rec.start_line,
                end_line: rec.end_line,
                hunk_fingerprint: rec.hunk_fingerprint.clone(),
                origin: DiffNoteAttachmentOrigin::Batch,
                anchor: parsed_anchor.map(AnnotationAnchor::into_snapshot),
            }),
        });
    }

    let context = PromptContext {
        body_text: trimmed_extra.unwrap_or_default().to_owned(),
        attachments,
    };

    Ok((prompt, context))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_backtick_fence_scales_beyond_nested_fences() {
        assert_eq!(dynamic_backtick_fence("let x = 1;"), "```");
        assert_eq!(dynamic_backtick_fence("inline `code`"), "```");
        assert_eq!(dynamic_backtick_fence("```rust\nfn f() {}\n```"), "````");
        assert_eq!(dynamic_backtick_fence("````md\n```"), "`````");
    }
}
