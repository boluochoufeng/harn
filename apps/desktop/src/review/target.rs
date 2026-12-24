//! Conservative visible-Diff target resolution, shift relocation, and staleness degradation.

use harn_protocol::{
    AnnotationId, DiffAnnotation, DiffNoteAttachmentRef, DiffScope, ExpectedAnchor, WorkspaceId,
};

use super::model::{
    DiffAnchorSide, DiffDocument, DiffFileData, DiffFileKey, DiffLineData, DiffLineKind, ViewerPath,
};

/// Minimum trimmed UTF-8 byte length for a single-line target to relocate without matching context,
/// mirroring `TRIVIAL_SINGLE_LINE_MIN_BYTES` in `crates/harn-daemon/src/annotations/anchor.rs`.
const TRIVIAL_SINGLE_LINE_MIN_BYTES: usize = 8;

/// Precision target request to locate inside the live Diff inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLineTarget {
    /// Owning workspace identifier.
    pub(crate) workspace_id: WorkspaceId,
    /// Required diff scope (`WorkingTree` or `AgainstBase`).
    pub(crate) scope: DiffScope,
    /// Canonical repository-relative path for `side` (`old_path` on Old, `new_path` on New).
    pub(crate) file_path: String,
    /// Optional alternate path on renames used strictly for unique fallback file viewing.
    pub(crate) alternate_file_path: Option<String>,
    /// Target diff side.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based starting line number on `side`.
    pub(crate) start_line: u32,
    /// Inclusive 1-based ending line number on `side`.
    pub(crate) end_line: u32,
    /// Optional hunk fingerprint hint captured at origin.
    pub(crate) hunk_fingerprint: Option<String>,
    /// Optional content + context evidence captured at origin; absent evidence degrades to file view.
    pub(crate) evidence: Option<ExpectedAnchor>,
    /// Optional originating annotation identifier (navigation never mutates annotation status).
    pub(crate) annotation_id: Option<AnnotationId>,
    /// Human-readable origin label preserved when exact lines cannot be confirmed.
    pub(crate) source_label: Option<String>,
    /// Optional historical review comment preserved when target cannot be highlighted.
    pub(crate) historical_note: Option<String>,
}

/// Unified read-only Diff navigation request originating from conversation turns, attachments, or
/// review cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DiffJumpTarget {
    /// Open and scroll to a single file header without highlighting lines.
    File {
        /// Owning workspace identifier.
        workspace_id: WorkspaceId,
        /// Target diff comparison scope.
        scope: DiffScope,
        /// Primary repository-relative POSIX path to locate.
        file_path: String,
        /// Optional rename counterpart path for fallback matching.
        alternate_file_path: Option<String>,
        /// Concise origin label shown when the file cannot be located uniquely.
        source_label: Option<String>,
    },
    /// Open and conservatively verify/highlight a line or hunk span.
    Line(DiffLineTarget),
}

impl DiffJumpTarget {
    /// Returns the workspace targeted by this jump.
    #[must_use]
    pub(crate) const fn workspace_id(&self) -> &WorkspaceId {
        match self {
            Self::File { workspace_id, .. } => workspace_id,
            Self::Line(target) => &target.workspace_id,
        }
    }

    /// Returns the diff scope targeted by this jump.
    #[must_use]
    pub(crate) const fn scope(&self) -> DiffScope {
        match self {
            Self::File { scope, .. } => *scope,
            Self::Line(target) => target.scope,
        }
    }
}

impl DiffLineTarget {
    /// Builds a precision [`DiffLineTarget`] from a persisted [`DiffNoteAttachmentRef`] snapshot.
    #[must_use]
    pub(crate) fn from_diff_note_attachment(
        workspace_id: WorkspaceId,
        file_path: String,
        historical_note: String,
        diff_note: &DiffNoteAttachmentRef,
    ) -> Self {
        let evidence = diff_note.anchor.as_ref().map(|snap| ExpectedAnchor {
            target_lines: snap.target_lines.clone(),
            before_context: snap.before_context.clone(),
            after_context: snap.after_context.clone(),
        });
        Self {
            workspace_id,
            scope: diff_note.scope,
            file_path,
            alternate_file_path: None,
            side: DiffAnchorSide::from(diff_note.side),
            start_line: diff_note.start_line,
            end_line: diff_note.end_line,
            hunk_fingerprint: (!diff_note.hunk_fingerprint.is_empty())
                .then(|| diff_note.hunk_fingerprint.clone()),
            evidence,
            annotation_id: Some(diff_note.annotation_id.clone()),
            source_label: Some("Review note attachment".to_owned()),
            historical_note: (!historical_note.trim().is_empty()).then_some(historical_note),
        }
    }
}

/// Typed explanation when a [`DiffLineTarget`] cannot be highlighted at line granularity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnresolvedReason {
    /// Daemon connection is disconnected or resyncing; cached diff snapshots are never highlighted.
    Disconnected,
    /// Fetching the target diff failed with an RPC or transport error.
    FetchFailed {
        /// Human-readable failure summary.
        message: String,
    },
    /// Active diff scope differs from `target.scope`.
    ScopeMismatch {
        /// Scope required by the target.
        target_scope: DiffScope,
        /// Scope currently displayed in the inspector.
        active_scope: DiffScope,
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Target file is absent from the current diff snapshot.
    FileMissing {
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Target file exists in the diff without textual hunks, or aggregate diff truncation hid it.
    NotInDiff {
        /// True when the aggregate workspace diff hit size or file limits.
        global_truncated: bool,
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Target file is binary and carries no textual hunks.
    Binary {
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Target file or aggregate workspace diff was truncated so line verification is impossible.
    Truncated {
        /// True when truncation occurred at the aggregate workspace diff level.
        global_truncated: bool,
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Original target lines were rewritten or removed from visible diff hunks.
    ContentChanged {
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Multiple tied candidates matched in visible diff hunks; refusing to guess.
    Ambiguous {
        /// Number of tied top-scoring candidates.
        candidate_count: usize,
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
    /// Historical target carries no content snapshot evidence; line highlighting is refused.
    NoContentEvidence {
        /// Unique fallback file key in the current diff, if unambiguous.
        fallback_file_key: Option<DiffFileKey>,
    },
}

impl UnresolvedReason {
    /// Returns the unique fallback file key for `View current file` when available.
    #[must_use]
    pub(crate) fn fallback_file_key(&self) -> Option<&DiffFileKey> {
        match self {
            Self::Disconnected | Self::FetchFailed { .. } => None,
            Self::ScopeMismatch {
                fallback_file_key, ..
            }
            | Self::FileMissing { fallback_file_key }
            | Self::NotInDiff {
                fallback_file_key, ..
            }
            | Self::Binary { fallback_file_key }
            | Self::Truncated {
                fallback_file_key, ..
            }
            | Self::ContentChanged { fallback_file_key }
            | Self::Ambiguous {
                fallback_file_key, ..
            }
            | Self::NoContentEvidence { fallback_file_key } => fallback_file_key.as_ref(),
        }
    }
}

/// Outcome of resolving a [`DiffLineTarget`] against the current visible [`DiffDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetResolution {
    /// Target scope diff is currently loading before resolution can run.
    Awaiting,
    /// Target uniquely matched visible source lines inside `doc`.
    Resolved {
        /// Stable business key of the matched file entry.
        file_key: DiffFileKey,
        /// Disambiguated viewer path used by `DiffState`, `DiffAnnotation`, and `DiffDecoration`.
        viewer_path: ViewerPath,
        /// Canonical repository-relative anchor path for `side`.
        anchor_path: String,
        /// Resolved diff side.
        side: DiffAnchorSide,
        /// Inclusive 1-based starting line number in the current diff.
        start_line: u32,
        /// Inclusive 1-based ending line number in the current diff.
        end_line: u32,
        /// True when resolved coordinates shifted away from `target.start_line..=target.end_line`.
        relocated: bool,
        /// Zero-based hunk index containing the start of the matched span.
        hunk_index: usize,
    },
    /// Target could not be reliably confirmed at line granularity.
    Unresolved {
        /// Typed degradation reason carrying optional unique fallback file identity.
        reason: UnresolvedReason,
        /// Concise user-facing explanation in English.
        message: String,
    },
}

/// Formats a concise scope label matching `Working tree` or `Against <base_ref>`.
#[must_use]
pub(crate) fn format_diff_scope_label(scope: DiffScope, base_ref: Option<&str>) -> String {
    match scope {
        DiffScope::WorkingTree => "Working tree".to_owned(),
        DiffScope::AgainstBase => match base_ref.filter(|r| !r.is_empty()) {
            Some(base) => format!("Against {base}"),
            None => "Against base".to_owned(),
        },
        _ => "Diff".to_owned(),
    }
}

/// Formats a concise side + line range label (for example `Old L11-12` or `New L42`).
#[must_use]
pub(crate) fn format_diff_line_range(
    side: DiffAnchorSide,
    start_line: u32,
    end_line: u32,
) -> String {
    let side_label = match side {
        DiffAnchorSide::Old => "Old",
        DiffAnchorSide::New => "New",
    };
    if end_line != start_line {
        format!("{side_label} L{start_line}-{end_line}")
    } else {
        format!("{side_label} L{start_line}")
    }
}

/// Resolves any persisted [`DiffAnnotation`] (regardless of status) conservatively against `doc`
/// before mounting it inline via `DiffAnnotation::line`.
#[must_use]
pub(crate) fn resolve_annotation_in_document(
    doc: &DiffDocument,
    annotation: &DiffAnnotation,
) -> TargetResolution {
    let evidence = annotation.anchor.as_ref().map(|snap| ExpectedAnchor {
        target_lines: snap.target_lines.clone(),
        before_context: snap.before_context.clone(),
        after_context: snap.after_context.clone(),
    });
    let target = DiffLineTarget {
        workspace_id: annotation.workspace_id.clone(),
        scope: annotation.scope,
        file_path: annotation.file_path.clone(),
        alternate_file_path: None,
        side: DiffAnchorSide::from(annotation.side),
        start_line: annotation.start_line,
        end_line: annotation.end_line,
        hunk_fingerprint: (!annotation.hunk_fingerprint.is_empty())
            .then(|| annotation.hunk_fingerprint.clone()),
        evidence,
        annotation_id: Some(annotation.id.clone()),
        source_label: None,
        historical_note: Some(annotation.body_md.clone()),
    };
    resolve_diff_target(doc, &target)
}

/// Resolves a precision [`DiffLineTarget`] conservatively against the visible hunks of `doc`.
///
/// Guarantees:
/// - Never highlights across mismatched scopes, missing content evidence, binary/truncated diffs,
///   rewrites, or tied ambiguous duplicates.
/// - Never lets missing hunk-boundary context outrank an explicit mismatch.
/// - Preserves unique in-place matches whose complete expected context is confirmed even if a
///   duplicate block exists elsewhere in the file.
#[must_use]
pub(crate) fn resolve_diff_target(doc: &DiffDocument, target: &DiffLineTarget) -> TargetResolution {
    let range_desc = format_diff_line_range(target.side, target.start_line, target.end_line);
    if let Some(meta) = &doc.meta
        && meta.workspace_id != target.workspace_id
    {
        return TargetResolution::Unresolved {
            reason: UnresolvedReason::FileMissing {
                fallback_file_key: None,
            },
            message: format!(
                "Target ({} {range_desc}) belongs to another workspace.",
                target.file_path
            ),
        };
    }
    let active_scope = doc
        .meta
        .as_ref()
        .map_or(DiffScope::WorkingTree, |meta| meta.scope);
    let base_ref = doc.meta.as_ref().map(|meta| meta.base_ref.as_str());
    let global_truncated = doc.is_truncated();

    if active_scope != target.scope {
        return TargetResolution::Unresolved {
            reason: UnresolvedReason::ScopeMismatch {
                target_scope: target.scope,
                active_scope,
                fallback_file_key: find_unique_fallback_file_key(doc, target),
            },
            message: format!(
                "Target ({} {range_desc}) was captured in {}, while Diff is showing {}.",
                target.file_path,
                format_diff_scope_label(target.scope, base_ref),
                format_diff_scope_label(active_scope, base_ref),
            ),
        };
    }

    let matched_indices: Vec<usize> = doc
        .files
        .iter()
        .enumerate()
        .filter_map(|(idx, file)| {
            let matches = match target.side {
                DiffAnchorSide::Old => file.old_path.as_deref() == Some(target.file_path.as_str()),
                DiffAnchorSide::New => file.new_path.as_deref() == Some(target.file_path.as_str()),
            };
            matches.then_some(idx)
        })
        .collect();

    if matched_indices.is_empty() {
        let fallback_file_key = find_unique_fallback_file_key(doc, target);
        if global_truncated {
            return TargetResolution::Unresolved {
                reason: UnresolvedReason::NotInDiff {
                    global_truncated: true,
                    fallback_file_key,
                },
                message: format!(
                    "Workspace diff is truncated; {} ({range_desc}) could not be verified.",
                    target.file_path
                ),
            };
        }
        return TargetResolution::Unresolved {
            reason: UnresolvedReason::FileMissing { fallback_file_key },
            message: format!(
                "{} ({range_desc}) is no longer present in the current {} diff.",
                target.file_path,
                format_diff_scope_label(active_scope, base_ref),
            ),
        };
    }

    let fallback_file_key = unique_key_from_indices(doc, &matched_indices)
        .or_else(|| find_unique_fallback_file_key(doc, target));

    // Without captured code evidence, refuse line-level highlighting rather than guessing by line
    // number alone; keep unique file fallback so callers can inspect the file honestly.
    let Some(evidence) = target
        .evidence
        .as_ref()
        .filter(|ev| !ev.target_lines.is_empty())
    else {
        return TargetResolution::Unresolved {
            reason: UnresolvedReason::NoContentEvidence { fallback_file_key },
            message: format!(
                "No code snapshot evidence is available to confirm {} ({range_desc}).",
                target.file_path
            ),
        };
    };

    let mut saw_binary = false;
    let mut saw_truncated = false;
    let mut saw_any_hunk = false;
    let mut candidates: Vec<MatchCandidate> = Vec::new();

    for &idx in &matched_indices {
        let file = &doc.files[idx];
        let Some(identity) = doc.viewer_identity(idx) else {
            continue;
        };
        if file.is_binary {
            saw_binary = true;
            continue;
        }
        if file.is_truncated {
            saw_truncated = true;
            continue;
        }
        if file.hunks.is_empty() {
            continue;
        }
        saw_any_hunk = true;
        match target.side {
            DiffAnchorSide::Old => {
                collect_old_side_candidates(
                    file,
                    &identity.file_key,
                    &identity.primary_path,
                    target,
                    evidence,
                    &mut candidates,
                );
            }
            DiffAnchorSide::New => {
                collect_new_side_candidates(
                    file,
                    &identity.file_key,
                    &identity.primary_path,
                    target,
                    evidence,
                    &mut candidates,
                );
            }
        }
    }

    if candidates.is_empty() {
        if saw_binary && !saw_any_hunk {
            return TargetResolution::Unresolved {
                reason: UnresolvedReason::Binary { fallback_file_key },
                message: format!(
                    "{} is a binary file; line-level navigation ({range_desc}) is unavailable.",
                    target.file_path
                ),
            };
        }
        if saw_truncated {
            return TargetResolution::Unresolved {
                reason: UnresolvedReason::Truncated {
                    global_truncated: false,
                    fallback_file_key,
                },
                message: format!(
                    "Diff for {} is truncated due to size limits; {range_desc} could not be verified.",
                    target.file_path
                ),
            };
        }
        if !saw_any_hunk {
            return TargetResolution::Unresolved {
                reason: UnresolvedReason::NotInDiff {
                    global_truncated,
                    fallback_file_key,
                },
                message: format!(
                    "{} has no textual hunks in the current diff for {range_desc}.",
                    target.file_path
                ),
            };
        }
        return TargetResolution::Unresolved {
            reason: UnresolvedReason::ContentChanged { fallback_file_key },
            message: format!(
                "Original lines at {} ({range_desc}) were modified or removed from the current diff.",
                target.file_path
            ),
        };
    }

    let max_ctx = evidence.before_context.len() + evidence.after_context.len();
    let winner = select_winner(target.side, max_ctx, &candidates);

    match winner {
        WinnerOutcome::Unique(chosen) => TargetResolution::Resolved {
            file_key: chosen.file_key,
            viewer_path: chosen.viewer_path,
            anchor_path: chosen.anchor_path,
            side: target.side,
            start_line: chosen.start_line,
            end_line: chosen.end_line,
            relocated: !chosen.exact_position,
            hunk_index: chosen.hunk_index,
        },
        WinnerOutcome::Ambiguous { candidate_count } => TargetResolution::Unresolved {
            reason: UnresolvedReason::Ambiguous {
                candidate_count,
                fallback_file_key,
            },
            message: format!(
                "Multiple matching snippets found in {}; cannot uniquely confirm {range_desc}.",
                target.file_path
            ),
        },
    }
}

#[derive(Debug, Clone)]
struct MatchCandidate {
    file_key: DiffFileKey,
    viewer_path: ViewerPath,
    anchor_path: String,
    hunk_index: usize,
    start_line: u32,
    end_line: u32,
    exact_position: bool,
    fp_match: bool,
    ctx_matches: usize,
    full_context_observed: bool,
}

enum WinnerOutcome {
    Unique(MatchCandidate),
    Ambiguous { candidate_count: usize },
}

fn select_winner(
    side: DiffAnchorSide,
    max_ctx: usize,
    candidates: &[MatchCandidate],
) -> WinnerOutcome {
    match side {
        DiffAnchorSide::New => {
            // Exact in-place match with complete verified surrounding context resolves immediately
            // (matching daemon `reconcile_new_side`), even if a duplicate block exists elsewhere.
            let exact_full: Vec<&MatchCandidate> = candidates
                .iter()
                .filter(|c| c.exact_position && c.full_context_observed && c.ctx_matches == max_ctx)
                .collect();
            if exact_full.len() == 1 {
                return WinnerOutcome::Unique(exact_full[0].clone());
            }

            // Rank purely by `ctx_matches` DESC (never rewarding missing hunk-edge context via a
            // mismatch tiebreaker).
            let best_ctx = candidates.iter().map(|c| c.ctx_matches).max().unwrap_or(0);
            let top: Vec<&MatchCandidate> = candidates
                .iter()
                .filter(|c| c.ctx_matches == best_ctx)
                .collect();
            if top.len() == 1 {
                WinnerOutcome::Unique(top[0].clone())
            } else {
                WinnerOutcome::Ambiguous {
                    candidate_count: top.len(),
                }
            }
        }
        DiffAnchorSide::Old => {
            // Rank strictly by `(fp_match, ctx_matches)` DESC (exact parity with daemon
            // `reconcile_old_side`), without rewarding missing context via mismatch count.
            let best_rank = candidates
                .iter()
                .map(|c| (c.fp_match, c.ctx_matches))
                .max()
                .unwrap_or((false, 0));
            let top: Vec<&MatchCandidate> = candidates
                .iter()
                .filter(|c| (c.fp_match, c.ctx_matches) == best_rank)
                .collect();
            if top.len() == 1 {
                return WinnerOutcome::Unique(top[0].clone());
            }
            // Tie-break only when a single untouched original-position candidate matches both
            // hunk fingerprint and complete observed context.
            let exact_full: Vec<&MatchCandidate> = top
                .iter()
                .copied()
                .filter(|c| {
                    c.exact_position
                        && c.fp_match
                        && c.full_context_observed
                        && c.ctx_matches == max_ctx
                })
                .collect();
            if exact_full.len() == 1 {
                WinnerOutcome::Unique(exact_full[0].clone())
            } else {
                WinnerOutcome::Ambiguous {
                    candidate_count: top.len(),
                }
            }
        }
    }
}

fn is_trivial_single_line(lines: &[String]) -> bool {
    lines.len() == 1 && lines[0].trim().len() < TRIVIAL_SINGLE_LINE_MIN_BYTES
}

/// Counts matching surrounding context lines and reports whether all expected context lines were
/// actually visible in the diff slice.
fn score_context_matches(
    before_actual: &[&str],
    after_actual: &[&str],
    evidence: &ExpectedAnchor,
) -> (usize, bool) {
    let mut matches = 0usize;

    let before_cmp = before_actual.len().min(evidence.before_context.len());
    for offset in 1..=before_cmp {
        let actual = before_actual[before_actual.len() - offset];
        let expected = evidence.before_context[evidence.before_context.len() - offset].as_str();
        if actual == expected {
            matches += 1;
        }
    }

    let after_cmp = after_actual.len().min(evidence.after_context.len());
    for idx in 0..after_cmp {
        if after_actual[idx] == evidence.after_context[idx].as_str() {
            matches += 1;
        }
    }

    let full_observed = before_actual.len() >= evidence.before_context.len()
        && after_actual.len() >= evidence.after_context.len();
    (matches, full_observed)
}

fn collect_old_side_candidates(
    file: &DiffFileData,
    file_key: &DiffFileKey,
    viewer_path: &ViewerPath,
    target: &DiffLineTarget,
    evidence: &ExpectedAnchor,
    out: &mut Vec<MatchCandidate>,
) {
    let span = evidence.target_lines.len();
    let max_ctx = evidence.before_context.len() + evidence.after_context.len();
    let trivial_single = is_trivial_single_line(&evidence.target_lines);

    for (hunk_index, hunk) in file.hunks.iter().enumerate() {
        let old_lines: Vec<&DiffLineData> = hunk
            .lines
            .iter()
            .filter(|line| line.old_line.is_some())
            .collect();
        if old_lines.len() < span {
            continue;
        }

        let fp_match = target
            .hunk_fingerprint
            .as_deref()
            .is_some_and(|fp| !fp.is_empty() && fp == hunk.hunk_fingerprint);

        for idx in 0..=(old_lines.len() - span) {
            let window = &old_lines[idx..idx + span];
            let Some(cand_start) = window[0].old_line else {
                continue;
            };
            let matches_deleted = window.iter().enumerate().all(|(offset, line)| {
                let expected_no = cand_start.saturating_add(u32::try_from(offset).unwrap_or(0));
                line.kind == DiffLineKind::Deleted
                    && line.old_line == Some(expected_no)
                    && line.content == evidence.target_lines[offset]
            });
            if !matches_deleted {
                continue;
            }
            let cand_end = cand_start.saturating_add(u32::try_from(span - 1).unwrap_or(0));
            let exact_position = cand_start == target.start_line && cand_end == target.end_line;
            let moved = !exact_position;

            let before_start = idx.saturating_sub(evidence.before_context.len());
            let before_actual: Vec<&str> = old_lines[before_start..idx]
                .iter()
                .map(|l| l.content.as_str())
                .collect();
            let after_end = (idx + span + evidence.after_context.len()).min(old_lines.len());
            let after_actual: Vec<&str> = old_lines[idx + span..after_end]
                .iter()
                .map(|l| l.content.as_str())
                .collect();

            let (ctx_matches, full_context_observed) =
                score_context_matches(&before_actual, &after_actual, evidence);

            if trivial_single && !fp_match && ctx_matches == 0 && (moved || max_ctx > 0) {
                continue;
            }
            if moved && !fp_match && max_ctx > 0 && ctx_matches == 0 {
                continue;
            }

            out.push(MatchCandidate {
                file_key: file_key.clone(),
                viewer_path: viewer_path.clone(),
                anchor_path: file.anchor_path(DiffAnchorSide::Old).to_owned(),
                hunk_index,
                start_line: cand_start,
                end_line: cand_end,
                exact_position,
                fp_match,
                ctx_matches,
                full_context_observed,
            });
        }
    }
}

struct IndexedNewLine<'a> {
    line: &'a DiffLineData,
    line_no: u32,
    hunk_index: usize,
    hunk_fingerprint: &'a str,
}

fn collect_new_side_candidates(
    file: &DiffFileData,
    file_key: &DiffFileKey,
    viewer_path: &ViewerPath,
    target: &DiffLineTarget,
    evidence: &ExpectedAnchor,
    out: &mut Vec<MatchCandidate>,
) {
    let span = evidence.target_lines.len();
    let max_ctx = evidence.before_context.len() + evidence.after_context.len();
    let trivial_single = is_trivial_single_line(&evidence.target_lines);

    // Group visible New-side lines into contiguous `new_line` runs so cross-hunk gaps never merge.
    let mut runs: Vec<Vec<IndexedNewLine<'_>>> = Vec::new();
    let mut current: Vec<IndexedNewLine<'_>> = Vec::new();
    for (hunk_index, hunk) in file.hunks.iter().enumerate() {
        for line in &hunk.lines {
            if line.kind == DiffLineKind::Deleted {
                continue;
            }
            let Some(line_no) = line.new_line else {
                continue;
            };
            if let Some(prev) = current.last()
                && prev.line_no.saturating_add(1) != line_no
            {
                runs.push(std::mem::take(&mut current));
            }
            current.push(IndexedNewLine {
                line,
                line_no,
                hunk_index,
                hunk_fingerprint: hunk.hunk_fingerprint.as_str(),
            });
        }
    }
    if !current.is_empty() {
        runs.push(current);
    }

    for run in runs {
        if run.len() < span {
            continue;
        }
        for idx in 0..=(run.len() - span) {
            let window = &run[idx..idx + span];
            let content_matches = window
                .iter()
                .enumerate()
                .all(|(offset, entry)| entry.line.content == evidence.target_lines[offset]);
            if !content_matches {
                continue;
            }
            let cand_start = window[0].line_no;
            let cand_end = cand_start.saturating_add(u32::try_from(span - 1).unwrap_or(0));
            let exact_position = cand_start == target.start_line && cand_end == target.end_line;
            let moved = !exact_position;

            let before_start = idx.saturating_sub(evidence.before_context.len());
            let before_actual: Vec<&str> = run[before_start..idx]
                .iter()
                .map(|entry| entry.line.content.as_str())
                .collect();
            let after_end = (idx + span + evidence.after_context.len()).min(run.len());
            let after_actual: Vec<&str> = run[idx + span..after_end]
                .iter()
                .map(|entry| entry.line.content.as_str())
                .collect();

            let (ctx_matches, full_context_observed) =
                score_context_matches(&before_actual, &after_actual, evidence);

            if trivial_single && ctx_matches == 0 && (moved || max_ctx > 0) {
                continue;
            }
            if moved && max_ctx > 0 && ctx_matches == 0 {
                continue;
            }

            let fp_match = target.hunk_fingerprint.as_deref().is_some_and(|fp| {
                !fp.is_empty() && window.iter().any(|entry| entry.hunk_fingerprint == fp)
            });

            out.push(MatchCandidate {
                file_key: file_key.clone(),
                viewer_path: viewer_path.clone(),
                anchor_path: file.anchor_path(DiffAnchorSide::New).to_owned(),
                hunk_index: window[0].hunk_index,
                start_line: cand_start,
                end_line: cand_end,
                exact_position,
                fp_match,
                ctx_matches,
                full_context_observed,
            });
        }
    }
}

fn unique_key_from_indices(doc: &DiffDocument, indices: &[usize]) -> Option<DiffFileKey> {
    if indices.len() != 1 {
        return None;
    }
    let identity = doc.viewer_identity(indices[0])?;
    (!identity.ambiguous_key).then(|| identity.file_key.clone())
}

/// Finds a fallback file key ONLY when a single unambiguous entry matches the target or alternate
/// path (never blindly taking `.find()` first match when multiple entries share the path).
fn find_unique_fallback_file_key(
    doc: &DiffDocument,
    target: &DiffLineTarget,
) -> Option<DiffFileKey> {
    for candidate_path in
        std::iter::once(target.file_path.as_str()).chain(target.alternate_file_path.as_deref())
    {
        let matches: Vec<usize> = doc
            .files
            .iter()
            .enumerate()
            .filter_map(|(idx, file)| {
                let matched = file.new_path.as_deref() == Some(candidate_path)
                    || file.old_path.as_deref() == Some(candidate_path);
                matched.then_some(idx)
            })
            .collect();
        if matches.len() == 1 {
            return unique_key_from_indices(doc, &matches);
        }
        if matches.len() > 1 {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use harn_protocol::{DiffScope, ExpectedAnchor, WorkspaceId};

    use super::{
        DiffAnchorSide, DiffLineTarget, TargetResolution, UnresolvedReason, resolve_diff_target,
    };
    use crate::review::model::{
        DiffDocument, DiffDocumentMeta, DiffFileData, DiffFileKind, DiffHunkData, DiffLineKind,
        DiffRevision,
    };

    fn ws_id() -> WorkspaceId {
        WorkspaceId::try_new("ws_test").expect("valid workspace id")
    }

    fn doc_with_meta(
        scope: DiffScope,
        is_truncated: bool,
        files: Vec<DiffFileData>,
    ) -> DiffDocument {
        DiffDocument::with_meta(
            DiffRevision::initial(),
            Some(DiffDocumentMeta {
                workspace_id: ws_id(),
                scope,
                base_ref: "main".to_owned(),
                total_additions: 10,
                total_deletions: 5,
                is_truncated,
            }),
            files,
        )
    }

    #[test]
    fn unique_shift_relocates_while_untouched_inplace_duplicate_stays_pinned_and_shifted_duplicates_reject()
     {
        // Case 1: Unique relocation after inserting unrelated lines above.
        let shifted_file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/app.rs".to_owned()),
            Some("src/app.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                10,
                20,
                "fn process()",
                vec![
                    (DiffLineKind::Context, "let guard = acquire();".to_owned()),
                    (DiffLineKind::Added, "validate_input(req)?;".to_owned()),
                    (DiffLineKind::Context, "commit_state(guard);".to_owned()),
                ],
            )],
        );
        let doc = doc_with_meta(DiffScope::WorkingTree, false, vec![shifted_file]);
        let target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/app.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::New,
            start_line: 11,
            end_line: 11,
            hunk_fingerprint: None,
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["validate_input(req)?;".to_owned()],
                before_context: vec!["let guard = acquire();".to_owned()],
                after_context: vec!["commit_state(guard);".to_owned()],
            }),
            annotation_id: None,
            source_label: None,
            historical_note: Some("Check error handling".to_owned()),
        };
        assert!(matches!(
            resolve_diff_target(&doc, &target),
            TargetResolution::Resolved {
                start_line: 21,
                end_line: 21,
                relocated: true,
                ..
            }
        ));

        // Case 2a: Original position untouched with complete context + duplicated block elsewhere
        // stays legitimately pinned in place.
        let dup_with_inplace = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/app.rs".to_owned()),
            Some("src/app.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    10,
                    10,
                    "",
                    vec![
                        (DiffLineKind::Context, "let guard = acquire();".to_owned()),
                        (DiffLineKind::Added, "validate_input(req)?;".to_owned()),
                        (DiffLineKind::Context, "commit_state(guard);".to_owned()),
                    ],
                ),
                DiffHunkData::from_entries(
                    50,
                    50,
                    "",
                    vec![
                        (DiffLineKind::Context, "let guard = acquire();".to_owned()),
                        (DiffLineKind::Added, "validate_input(req)?;".to_owned()),
                        (DiffLineKind::Context, "commit_state(guard);".to_owned()),
                    ],
                ),
            ],
        );
        let doc_inplace = doc_with_meta(DiffScope::WorkingTree, false, vec![dup_with_inplace]);
        assert!(matches!(
            resolve_diff_target(&doc_inplace, &target),
            TargetResolution::Resolved {
                start_line: 11,
                end_line: 11,
                relocated: false,
                ..
            }
        ));

        // Case 2b: Both identical blocks shifted away from original L11 -> Ambiguous.
        let shifted_dups = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/app.rs".to_owned()),
            Some("src/app.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    20,
                    20,
                    "",
                    vec![
                        (DiffLineKind::Context, "let guard = acquire();".to_owned()),
                        (DiffLineKind::Added, "validate_input(req)?;".to_owned()),
                        (DiffLineKind::Context, "commit_state(guard);".to_owned()),
                    ],
                ),
                DiffHunkData::from_entries(
                    60,
                    60,
                    "",
                    vec![
                        (DiffLineKind::Context, "let guard = acquire();".to_owned()),
                        (DiffLineKind::Added, "validate_input(req)?;".to_owned()),
                        (DiffLineKind::Context, "commit_state(guard);".to_owned()),
                    ],
                ),
            ],
        );
        let doc_shifted_dups = doc_with_meta(DiffScope::WorkingTree, false, vec![shifted_dups]);
        assert!(matches!(
            resolve_diff_target(&doc_shifted_dups, &target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::Ambiguous {
                    candidate_count: 2,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn missing_hunk_edge_context_never_beats_explicit_mismatch_on_equal_match_count() {
        // Candidate 1 matches `before` (1 match) and disagrees on `after`.
        // Candidate 2 sits at hunk end: matches `before` (1 match) with NO `after` visible.
        // Both have ctx_matches == 1 -> must remain Ambiguous (missing context is not stronger evidence).
        let file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/edge.rs".to_owned()),
            Some("src/edge.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    20,
                    20,
                    "",
                    vec![
                        (DiffLineKind::Context, "same_before();".to_owned()),
                        (DiffLineKind::Added, "target_call(arg);".to_owned()),
                        (DiffLineKind::Context, "changed_after();".to_owned()),
                    ],
                ),
                DiffHunkData::from_entries(
                    60,
                    60,
                    "",
                    vec![
                        (DiffLineKind::Context, "same_before();".to_owned()),
                        (DiffLineKind::Added, "target_call(arg);".to_owned()),
                    ],
                ),
            ],
        );
        let doc = doc_with_meta(DiffScope::WorkingTree, false, vec![file]);
        let target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/edge.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::New,
            start_line: 5,
            end_line: 5,
            hunk_fingerprint: None,
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["target_call(arg);".to_owned()],
                before_context: vec!["same_before();".to_owned()],
                after_context: vec!["orig_after();".to_owned()],
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        assert!(matches!(
            resolve_diff_target(&doc, &target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::Ambiguous {
                    candidate_count: 2,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn old_side_ranks_by_fingerprint_then_context_and_rejects_ambiguous_fallback() {
        let file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/old.rs".to_owned()),
            Some("src/old.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    10,
                    10,
                    "",
                    vec![
                        (DiffLineKind::Context, "ctx_a".to_owned()),
                        (DiffLineKind::Deleted, "legacy_cleanup();".to_owned()),
                    ],
                )
                .with_fingerprint("fp_wrong"),
                DiffHunkData::from_entries(
                    40,
                    40,
                    "",
                    vec![(DiffLineKind::Deleted, "legacy_cleanup();".to_owned())],
                )
                .with_fingerprint("fp_right"),
            ],
        );
        let doc = doc_with_meta(DiffScope::WorkingTree, false, vec![file]);
        let target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/old.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::Old,
            start_line: 35,
            end_line: 35,
            hunk_fingerprint: Some("fp_right".to_owned()),
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["legacy_cleanup();".to_owned()],
                before_context: vec!["ctx_a".to_owned()],
                after_context: Vec::new(),
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        // Old-side ranks `(fp_match, ctx_matches)` so `fp_right` at L40 wins over `fp_wrong` at L11.
        assert!(matches!(
            resolve_diff_target(&doc, &target),
            TargetResolution::Resolved {
                start_line: 40,
                end_line: 40,
                relocated: true,
                ..
            }
        ));

        // Evidence-less historical target degrades honestly to NoContentEvidence.
        let no_ev_target = DiffLineTarget {
            evidence: None,
            ..target
        };
        assert!(matches!(
            resolve_diff_target(&doc, &no_ev_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::NoContentEvidence {
                    fallback_file_key: Some(_),
                },
                ..
            }
        ));

        // Ambiguous duplicate paths (Deleted + Added of same path) yield fallback_file_key = None.
        let del = DiffFileData::new_from_hunks(
            DiffFileKind::Deleted,
            Some("src/dup.rs".to_owned()),
            None,
            Vec::new(),
        );
        let add = DiffFileData::new_from_hunks(
            DiffFileKind::Added,
            None,
            Some("src/dup.rs".to_owned()),
            Vec::new(),
        );
        let dup_doc = doc_with_meta(DiffScope::WorkingTree, false, vec![del, add]);
        let missing_target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/other.rs".to_owned(),
            alternate_file_path: Some("src/dup.rs".to_owned()),
            side: DiffAnchorSide::New,
            start_line: 1,
            end_line: 1,
            hunk_fingerprint: None,
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["x".to_owned()],
                before_context: Vec::new(),
                after_context: Vec::new(),
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        assert!(matches!(
            resolve_diff_target(&dup_doc, &missing_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::FileMissing {
                    fallback_file_key: None,
                },
                ..
            }
        ));
    }

    #[test]
    fn trivial_short_line_and_scope_mismatch_and_truncation_degrade_honestly() {
        let file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/short.rs".to_owned()),
            Some("src/short.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                20,
                20,
                "",
                vec![
                    (DiffLineKind::Context, "different_before();".to_owned()),
                    (DiffLineKind::Added, "}".to_owned()),
                    (DiffLineKind::Context, "different_after();".to_owned()),
                ],
            )],
        );
        let doc = doc_with_meta(DiffScope::WorkingTree, false, vec![file]);
        let short_target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/short.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::New,
            start_line: 5,
            end_line: 5,
            hunk_fingerprint: None,
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["}".to_owned()],
                before_context: vec!["orig_before();".to_owned()],
                after_context: vec!["orig_after();".to_owned()],
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        assert!(matches!(
            resolve_diff_target(&doc, &short_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::ContentChanged { .. },
                ..
            }
        ));

        let wrong_scope = DiffLineTarget {
            scope: DiffScope::AgainstBase,
            ..short_target
        };
        assert!(matches!(
            resolve_diff_target(&doc, &wrong_scope),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::ScopeMismatch {
                    target_scope: DiffScope::AgainstBase,
                    active_scope: DiffScope::WorkingTree,
                    ..
                },
                ..
            }
        ));

        // Verify non-matching unresolved variants carry zero false fallback keys.
        assert!(UnresolvedReason::Disconnected.fallback_file_key().is_none());
        assert!(
            UnresolvedReason::FetchFailed {
                message: "timeout".to_owned(),
            }
            .fallback_file_key()
            .is_none()
        );
        assert_eq!(TargetResolution::Awaiting, TargetResolution::Awaiting);

        // Verify persisted Sent annotation resolves conservatively through `resolve_annotation_in_document`.
        let sent_ann = harn_protocol::DiffAnnotation {
            id: harn_protocol::AnnotationId::try_new("ann_sent").expect("valid id"),
            workspace_id: ws_id(),
            file_path: "src/short.rs".to_owned(),
            side: harn_protocol::DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 21,
            end_line: 21,
            hunk_fingerprint: String::new(),
            body_md: "Sent note".to_owned(),
            status: harn_protocol::AnnotationStatus::Sent,
            revision: 2,
            sent_thread_id: None,
            sent_turn_id: None,
            anchor: Some(harn_protocol::AnnotationAnchorSnapshot {
                target_lines: vec!["}".to_owned()],
                before_context: vec!["different_before();".to_owned()],
                after_context: vec!["different_after();".to_owned()],
            }),
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        assert!(matches!(
            super::resolve_annotation_in_document(&doc, &sent_ann),
            TargetResolution::Resolved {
                start_line: 21,
                end_line: 21,
                relocated: false,
                ..
            }
        ));

        // Cross-workspace target never resolves against a different workspace's document.
        let other_ws_target = DiffLineTarget {
            workspace_id: WorkspaceId::try_new("ws_other").expect("valid ws id"),
            ..wrong_scope.clone()
        };
        assert!(matches!(
            resolve_diff_target(&doc, &other_ws_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::FileMissing {
                    fallback_file_key: None,
                },
                ..
            }
        ));

        // Actual per-file truncation and aggregate truncation produce Truncated / NotInDiff.
        let trunc_file = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("src/big.rs".to_owned()),
            new_path: Some("src/big.rs".to_owned()),
            additions: 500,
            deletions: 100,
            is_binary: false,
            is_truncated: true,
            hunks: Vec::new(),
        };
        let trunc_doc = doc_with_meta(DiffScope::WorkingTree, true, vec![trunc_file]);
        let trunc_target = DiffLineTarget {
            file_path: "src/big.rs".to_owned(),
            scope: DiffScope::WorkingTree,
            ..wrong_scope.clone()
        };
        assert!(matches!(
            resolve_diff_target(&trunc_doc, &trunc_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::Truncated {
                    global_truncated: false,
                    fallback_file_key: Some(_),
                },
                ..
            }
        ));
        let omitted_target = DiffLineTarget {
            file_path: "src/omitted.rs".to_owned(),
            scope: DiffScope::WorkingTree,
            ..wrong_scope
        };
        assert!(matches!(
            resolve_diff_target(&trunc_doc, &omitted_target),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::NotInDiff {
                    global_truncated: true,
                    fallback_file_key: None,
                },
                ..
            }
        ));
    }

    #[test]
    fn old_equal_rank_tie_and_inplace_partial_context_follow_conservative_rules() {
        // Old-side equal-rank tie: untouched in-place exact match with full context resolves,
        // while two shifted equal-rank candidates remain Ambiguous.
        let old_tie_file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/old_tie.rs".to_owned()),
            Some("src/old_tie.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    10,
                    10,
                    "",
                    vec![
                        (DiffLineKind::Context, "before_ctx();".to_owned()),
                        (DiffLineKind::Deleted, "remove_me_now();".to_owned()),
                        (DiffLineKind::Context, "after_ctx();".to_owned()),
                        (DiffLineKind::Context, "before_ctx();".to_owned()),
                        (DiffLineKind::Deleted, "remove_me_now();".to_owned()),
                        (DiffLineKind::Context, "after_ctx();".to_owned()),
                    ],
                )
                .with_fingerprint("fp_same"),
            ],
        );
        let old_doc = doc_with_meta(DiffScope::WorkingTree, false, vec![old_tie_file]);
        let inplace_old = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/old_tie.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::Old,
            start_line: 11,
            end_line: 11,
            hunk_fingerprint: Some("fp_same".to_owned()),
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["remove_me_now();".to_owned()],
                before_context: vec!["before_ctx();".to_owned()],
                after_context: vec!["after_ctx();".to_owned()],
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        assert!(matches!(
            resolve_diff_target(&old_doc, &inplace_old),
            TargetResolution::Resolved {
                start_line: 11,
                end_line: 11,
                relocated: false,
                ..
            }
        ));
        let shifted_old = DiffLineTarget {
            start_line: 3,
            end_line: 3,
            ..inplace_old
        };
        assert!(matches!(
            resolve_diff_target(&old_doc, &shifted_old),
            TargetResolution::Unresolved {
                reason: UnresolvedReason::Ambiguous {
                    candidate_count: 2,
                    ..
                },
                ..
            }
        ));

        // New-side in-place candidate with missing hunk-edge context (only 1 of 2 expected context
        // lines visible) must NOT short-circuit over a candidate with complete 2/2 context.
        let partial_file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/partial.rs".to_owned()),
            Some("src/partial.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    10,
                    10,
                    "",
                    vec![
                        (DiffLineKind::Context, "ctx_before();".to_owned()),
                        (DiffLineKind::Added, "shared_statement();".to_owned()),
                    ],
                ),
                DiffHunkData::from_entries(
                    40,
                    40,
                    "",
                    vec![
                        (DiffLineKind::Context, "ctx_before();".to_owned()),
                        (DiffLineKind::Added, "shared_statement();".to_owned()),
                        (DiffLineKind::Context, "ctx_after();".to_owned()),
                    ],
                ),
            ],
        );
        let partial_doc = doc_with_meta(DiffScope::WorkingTree, false, vec![partial_file]);
        let target = DiffLineTarget {
            workspace_id: ws_id(),
            scope: DiffScope::WorkingTree,
            file_path: "src/partial.rs".to_owned(),
            alternate_file_path: None,
            side: DiffAnchorSide::New,
            start_line: 11,
            end_line: 11,
            hunk_fingerprint: None,
            evidence: Some(ExpectedAnchor {
                target_lines: vec!["shared_statement();".to_owned()],
                before_context: vec!["ctx_before();".to_owned()],
                after_context: vec!["ctx_after();".to_owned()],
            }),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        assert!(matches!(
            resolve_diff_target(&partial_doc, &target),
            TargetResolution::Resolved {
                start_line: 41,
                end_line: 41,
                relocated: true,
                ..
            }
        ));
    }
}
