//! Captures diff anchors and reconciles them against workspace files and baseline diffs.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use harn_protocol::{
    AnnotationAnchorSnapshot, DiffDetail, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffSide,
    FileDiff, RPC_CODE_INVALID_PARAMS, RpcErrorObject,
};
use harn_store::{AnnotationRecord, WorkspaceRecord};
use harn_vcs::{WorkspaceDiff, WorkspaceVcs, compute_hunk_fingerprint};
use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::workspace::fs::{MAX_WORKSPACE_TEXT_FILE_BYTES, WorkspaceFileContent, WorkspaceFs};

/// Maximum inclusive line span permitted for a single diff annotation so anchor payloads and
/// batch-sent prompts remain bounded.
const MAX_ANNOTATION_LINE_SPAN: u32 = 200;

/// Maximum number of surrounding lines stored before and after an anchored range for disambiguating
/// duplicate code blocks during Exception #6 re-anchoring.
const ANCHOR_CONTEXT_LINES: usize = 2;

/// Minimum trimmed byte length for a single-line target to relocate without at least one matching
/// context line (prevents a deleted lone `"}"` or blank line from jumping to an unrelated brace).
const TRIVIAL_SINGLE_LINE_MIN_BYTES: usize = 8;

/// Schema version tag stored inside `diff_annotations.anchor_json`.
const ANCHOR_SCHEMA_VERSION: u8 = 1;

/// Maximum serialized `anchor_json` byte size permitted for a single annotation.
const MAX_ANCHOR_JSON_BYTES: usize = 64 * 1024;

/// Represents a one-based inclusive span of annotated lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LineRange {
    start: u32,
    end: u32,
}

impl LineRange {
    /// Validates line coordinates supplied by an RPC client.
    ///
    /// # Errors
    ///
    /// Rejects zero-based, reversed, and oversized ranges.
    pub(super) fn new(start_line: u32, end_line: u32) -> Result<Self, RpcErrorObject> {
        if start_line == 0 {
            return Err(RpcErrorObject::invalid_params(
                "start_line must be >= 1 (1-based line numbers)",
            ));
        }
        if end_line < start_line {
            return Err(RpcErrorObject::invalid_params(format!(
                "end_line ({end_line}) must be >= start_line ({start_line})"
            )));
        }
        let span = end_line - start_line + 1;
        if span > MAX_ANNOTATION_LINE_SPAN {
            return Err(RpcErrorObject::invalid_params(format!(
                "annotation line span ({span}) exceeds maximum of {MAX_ANNOTATION_LINE_SPAN} lines"
            )));
        }

        Ok(Self {
            start: start_line,
            end: end_line,
        })
    }

    /// Reads the inclusive coordinates already validated by the store.
    pub(super) fn from_record(record: &AnnotationRecord) -> Self {
        Self {
            start: record.start_line,
            end: record.end_line,
        }
    }

    fn from_start_and_len(start: u32, len: usize) -> Self {
        let offset =
            u32::try_from(len - 1).expect("anchor length is bounded by the JSON size limit");
        Self {
            start,
            end: start.saturating_add(offset),
        }
    }

    /// Returns the first annotated line.
    pub(super) fn start(self) -> u32 {
        self.start
    }

    /// Returns the last annotated line.
    pub(super) fn end(self) -> u32 {
        self.end
    }

    /// Formats the coordinates for a prompt heading or attachment label.
    pub(super) fn format_label(self) -> String {
        if self.start == self.end {
            format!("L{}", self.start)
        } else {
            format!("L{}-L{}", self.start, self.end)
        }
    }
}

/// Holds a normalized repository-relative path supplied by an RPC client.
#[derive(Debug)]
pub(super) struct RepoRelativePath(String);

impl RepoRelativePath {
    /// Parses a POSIX path without traversal aliases or Git internals.
    ///
    /// # Errors
    ///
    /// Rejects empty, absolute, non-normalized, and reserved paths.
    pub(super) fn parse(raw: &str) -> Result<Self, RpcErrorObject> {
        if raw.is_empty() || raw.trim().is_empty() {
            return Err(RpcErrorObject::invalid_params(
                "file_path must not be empty",
            ));
        }
        if raw.contains(['\0', '\n', '\r', '\\']) {
            return Err(RpcErrorObject::invalid_params(
                "file_path must be a POSIX repository-relative path without NUL, newlines, or `\\`",
            ));
        }
        if raw.starts_with('/') || raw.ends_with('/') {
            return Err(RpcErrorObject::invalid_params(
                "file_path must be a normalized POSIX repository-relative path without leading or trailing `/`",
            ));
        }
        for segment in raw.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(RpcErrorObject::invalid_params(format!(
                    "file_path `{raw}` must be a normalized relative path without empty, `.`, or `..` segments"
                )));
            }
            if segment == ".git" {
                return Err(RpcErrorObject::invalid_params(
                    "file_path must not reference `.git` internals",
                ));
            }
        }
        Ok(Self(raw.to_owned()))
    }

    /// Borrows the path for anchor capture.
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    /// Transfers the path into an owned file filter.
    pub(super) fn into_inner(self) -> String {
        self.0
    }
}

/// Structured anchor payload persisted in `diff_annotations.anchor_json` for Exception #6
/// re-anchoring and deterministic code-excerpt rendering on both `new` and `old` diff sides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AnnotationAnchor {
    v: u8,
    /// Stores the exact lines used to render a batch excerpt.
    pub(super) target_lines: Vec<String>,
    before_context: Vec<String>,
    after_context: Vec<String>,
}

impl AnnotationAnchor {
    /// Exposes the captured lines and context in the wire format.
    pub(super) fn into_snapshot(self) -> AnnotationAnchorSnapshot {
        AnnotationAnchorSnapshot {
            target_lines: self.target_lines,
            before_context: self.before_context,
            after_context: self.after_context,
        }
    }
}

/// Groups the validated coordinates and lookup policy for one anchor capture.
pub(super) struct AnchorTarget<'a> {
    /// Identifies the requested file relative to the workspace root.
    pub(super) file_path: &'a str,
    /// Selects live content or baseline deletions.
    pub(super) side: DiffSide,
    /// Selects the diff used to look up baseline lines.
    pub(super) scope: DiffScope,
    /// Bounds the inclusive lines to capture.
    pub(super) range: LineRange,
    /// Supplies the caller's preferred hunk identity.
    pub(super) explicit_fingerprint: Option<&'a str>,
    /// Controls whether a renamed file may match by display path.
    pub(super) old_match_mode: OldPathMatchMode,
}

/// Result of capturing an anchor for a requested `(file_path, side, scope, start_line..=end_line)`.
pub(super) struct CapturedAnchor {
    /// Canonical repository-relative path stored in `diff_annotations.file_path` (for
    /// [`DiffSide::Old`], always the matched baseline `old_path`).
    pub(super) canonical_file_path: String,
    /// Identifies the selected hunk for later reconciliation.
    pub(super) hunk_fingerprint: String,
    /// Encodes the versioned anchor for storage.
    pub(super) anchor_json: String,
}

/// Strategy for matching [`FileDiff`] entries when capturing an [`DiffSide::Old`] anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OldPathMatchMode {
    /// Initial creation may pass either `display_path()` or `old_path` from `workspace.diff`.
    CreateLookup,
    /// Recapture on update matches strictly against the recorded baseline `old_path`.
    BaselineOnly,
}

/// Captures the target lines and surrounding context for a new or edited annotation.
///
/// # Errors
///
/// Returns an RPC error if the target cannot be read, matched, or stored within size limits.
pub(super) async fn capture_annotation_anchor(
    vcs: &dyn WorkspaceVcs,
    workspace: &WorkspaceRecord,
    target: AnchorTarget<'_>,
) -> Result<CapturedAnchor, RpcErrorObject> {
    let (canonical_file_path, anchor, computed_fp) = match target.side {
        DiffSide::New => {
            let (anchor, fp) = capture_new_side_anchor(workspace, &target).await?;
            (target.file_path.to_owned(), anchor, fp)
        }
        DiffSide::Old => capture_old_side_anchor(vcs, workspace, &target).await?,
        _ => return Err(RpcErrorObject::invalid_params("unsupported diff side")),
    };

    let anchor_json = serde_json::to_string(&anchor).map_err(|err| {
        RpcErrorObject::internal_error(format!("failed to serialize annotation anchor: {err}"))
    })?;
    if anchor_json.len() > MAX_ANCHOR_JSON_BYTES {
        return Err(RpcErrorObject::invalid_params(format!(
            "anchored code excerpt exceeds maximum size of {MAX_ANCHOR_JSON_BYTES} bytes"
        )));
    }

    Ok(CapturedAnchor {
        canonical_file_path,
        hunk_fingerprint: computed_fp,
        anchor_json,
    })
}

async fn capture_old_side_anchor(
    vcs: &dyn WorkspaceVcs,
    workspace: &WorkspaceRecord,
    target: &AnchorTarget<'_>,
) -> Result<(String, AnnotationAnchor, String), RpcErrorObject> {
    let file_path = target.file_path;
    let scope = target.scope;
    let diff = WorkspaceFs::diff(vcs, workspace, scope, DiffDetail::Full).await?;
    let matching: Vec<&FileDiff> =
        matching_file_diffs(&diff.files, file_path, target.old_match_mode);
    if matching.is_empty() {
        return Err(RpcErrorObject::invalid_params(format!(
            "file `{file_path}` has no diff entries in scope `{scope}` for old-side annotation"
        )));
    }
    let preferred_fp = target
        .explicit_fingerprint
        .map(str::trim)
        .filter(|fp| !fp.is_empty());
    let mut saw_binary_or_truncated = false;
    let mut fallback: Option<(String, AnnotationAnchor, String)> = None;
    for file_diff in matching {
        if file_diff.is_binary || file_diff.is_truncated {
            saw_binary_or_truncated = true;
            continue;
        }
        if let Some((anchor, hunk_fp)) =
            extract_old_side_anchor(file_diff, target.range, preferred_fp)
        {
            let baseline_path = file_diff
                .old_path
                .clone()
                .unwrap_or_else(|| file_path.to_owned());
            if preferred_fp.is_none_or(|wanted| hunk_fp == wanted) {
                return Ok((baseline_path, anchor, hunk_fp));
            }
            if fallback.is_none() {
                fallback = Some((baseline_path, anchor, hunk_fp));
            }
        }
    }
    if let Some(found) = fallback {
        return Ok(found);
    }
    if saw_binary_or_truncated {
        Err(RpcErrorObject::invalid_params(format!(
            "cannot anchor old-side annotation on binary or truncated diff `{file_path}`"
        )))
    } else {
        Err(RpcErrorObject::invalid_params(format!(
            "deleted old-side line range {}..={} not found in `{file_path}` ({scope} diff)",
            target.range.start(),
            target.range.end()
        )))
    }
}

async fn capture_new_side_anchor(
    workspace: &WorkspaceRecord,
    target: &AnchorTarget<'_>,
) -> Result<(AnnotationAnchor, String), RpcErrorObject> {
    let file_path = target.file_path;
    let start_line = target.range.start();
    let end_line = target.range.end();
    let canonical_root = fs::canonicalize(Path::new(&workspace.path))
        .await
        .map_err(|err| {
            RpcErrorObject::invalid_params(format!(
                "workspace directory `{}` is not accessible: {err}",
                workspace.path
            ))
        })?;
    let lines = match WorkspaceFs::read_text_lines_contained(&canonical_root, file_path).await? {
        WorkspaceFileContent::Text(lines) => lines,
        WorkspaceFileContent::MissingOrBinary => {
            return Err(RpcErrorObject::invalid_params(format!(
                "file `{file_path}` does not exist or is not a readable text file in workspace"
            )));
        }
        WorkspaceFileContent::TooLarge => {
            return Err(RpcErrorObject::invalid_params(format!(
                "file `{file_path}` exceeds maximum readable size ({MAX_WORKSPACE_TEXT_FILE_BYTES} bytes)"
            )));
        }
    };
    let total_lines = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    if end_line > total_lines {
        return Err(RpcErrorObject::invalid_params(format!(
            "line range {start_line}..={end_line} exceeds `{file_path}` length ({total_lines} lines)"
        )));
    }
    let start_idx = usize::try_from(start_line - 1).unwrap_or(0);
    let end_idx = usize::try_from(end_line).unwrap_or(lines.len());
    let target_lines = lines[start_idx..end_idx].to_vec();
    let before_start = start_idx.saturating_sub(ANCHOR_CONTEXT_LINES);
    let before_context = lines[before_start..start_idx].to_vec();
    let after_end = (end_idx + ANCHOR_CONTEXT_LINES).min(lines.len());
    let after_context = lines[end_idx..after_end].to_vec();

    let synthetic: Vec<DiffLine> = target_lines
        .iter()
        .enumerate()
        .map(|(idx, content)| DiffLine {
            kind: DiffLineKind::Context,
            old_line: None,
            new_line: Some(start_line.saturating_add(u32::try_from(idx).unwrap_or(0))),
            content: content.clone(),
        })
        .collect();
    let fp = target
        .explicit_fingerprint
        .map(str::trim)
        .filter(|fp| !fp.is_empty())
        .map_or_else(|| compute_hunk_fingerprint(&synthetic), str::to_owned);
    Ok((
        AnnotationAnchor {
            v: ANCHOR_SCHEMA_VERSION,
            target_lines,
            before_context,
            after_context,
        },
        fp,
    ))
}

/// Reads a supported nonempty anchor from storage.
pub(super) fn parse_anchor(raw: &str) -> Option<AnnotationAnchor> {
    serde_json::from_str::<AnnotationAnchor>(raw)
        .ok()
        .filter(|anchor| anchor.v == ANCHOR_SCHEMA_VERSION && !anchor.target_lines.is_empty())
}

/// Returns matching diff entries for `file_path` according to `match_mode`.
///
/// Under [`OldPathMatchMode::BaselineOnly`], only entries whose baseline `old_path` equals
/// `file_path` are returned so a newly recreated file at an older display path cannot shadow the
/// original baseline entry.
fn matching_file_diffs<'a>(
    files: &'a [FileDiff],
    file_path: &str,
    match_mode: OldPathMatchMode,
) -> Vec<&'a FileDiff> {
    match match_mode {
        OldPathMatchMode::BaselineOnly => files
            .iter()
            .filter(|f| f.old_path.as_deref() == Some(file_path))
            .collect(),
        OldPathMatchMode::CreateLookup => {
            let mut seen_indices = HashSet::new();
            let mut matches = Vec::new();
            for (idx, f) in files.iter().enumerate() {
                if f.display_path() == file_path && seen_indices.insert(idx) {
                    matches.push(f);
                }
            }
            for (idx, f) in files.iter().enumerate() {
                if f.old_path.as_deref() == Some(file_path) && seen_indices.insert(idx) {
                    matches.push(f);
                }
            }
            matches
        }
    }
}

/// Extracts an [`AnnotationAnchor`] and authoritative `hunk_fingerprint` for a contiguous
/// deleted-line range `start_line..=end_line` on the old side of `file_diff`, preferring any hunk
/// matching `preferred_fp` when provided.
fn extract_old_side_anchor(
    file_diff: &FileDiff,
    range: LineRange,
    preferred_fp: Option<&str>,
) -> Option<(AnnotationAnchor, String)> {
    let start_line = range.start();
    let end_line = range.end();
    let expected_len = usize::try_from(end_line - start_line + 1).ok()?;
    let mut fallback = None;

    for hunk in &file_diff.hunks {
        // Collect all lines that belong to the old side (Context + Deleted) in hunk order.
        let old_lines: Vec<&DiffLine> = hunk
            .lines
            .iter()
            .filter(|line| line.old_line.is_some())
            .collect();

        let Some(pos) = old_lines
            .iter()
            .position(|line| line.old_line == Some(start_line))
        else {
            continue;
        };

        let Some(window) = old_lines.get(pos..pos + expected_len) else {
            continue;
        };

        // Every line in an `Old`-side annotation must be a consecutive `Deleted` line.
        let all_deleted_consecutive = window.iter().enumerate().all(|(idx, line)| {
            let expected_no = start_line.saturating_add(u32::try_from(idx).unwrap_or(0));
            line.kind == DiffLineKind::Deleted && line.old_line == Some(expected_no)
        });
        if !all_deleted_consecutive {
            continue;
        }

        let target_lines = window.iter().map(|line| line.content.clone()).collect();
        let before_start = pos.saturating_sub(ANCHOR_CONTEXT_LINES);
        let before_context = old_lines[before_start..pos]
            .iter()
            .map(|line| line.content.clone())
            .collect();
        let after_end = (pos + expected_len + ANCHOR_CONTEXT_LINES).min(old_lines.len());
        let after_context = old_lines[pos + expected_len..after_end]
            .iter()
            .map(|line| line.content.clone())
            .collect();

        let candidate = (
            AnnotationAnchor {
                v: ANCHOR_SCHEMA_VERSION,
                target_lines,
                before_context,
                after_context,
            },
            hunk.hunk_fingerprint.clone(),
        );
        if preferred_fp.is_none_or(|wanted| hunk.hunk_fingerprint == wanted) {
            return Some(candidate);
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }

    fallback
}

/// Outcome of reconciling a single `open` annotation against live workspace state.
pub(super) enum ReconcileOutcome {
    /// The stored anchor still matches in place.
    Unchanged,
    /// A unique match requires an updated range or fingerprint.
    Reanchored {
        /// Identifies the current position of the target lines.
        range: LineRange,
        /// Identifies the matching hunk at the current position.
        hunk_fingerprint: String,
    },
    /// No unambiguous match remains.
    Detached,
    /// Anchor could not be verified because the file exceeded [`MAX_WORKSPACE_TEXT_FILE_BYTES`] or
    /// the diff was truncated; `annotation.list` preserves `Open` status while `send_batch` rejects.
    Unverified,
}

/// Per-request cache preventing redundant disk reads and `git diff` invocations while reconciling
/// multiple annotations in the same workspace.
pub(super) struct ReconcileCache<'a> {
    vcs: &'a dyn WorkspaceVcs,
    workspace: &'a WorkspaceRecord,
    canonical_root: Option<PathBuf>,
    file_lines: HashMap<String, WorkspaceFileContent>,
    diffs: HashMap<DiffScope, WorkspaceDiff>,
}

impl<'a> ReconcileCache<'a> {
    /// Starts a cache scoped to one workspace reconciliation pass.
    pub(super) fn new(vcs: &'a dyn WorkspaceVcs, workspace: &'a WorkspaceRecord) -> Self {
        Self {
            vcs,
            workspace,
            canonical_root: None,
            file_lines: HashMap::new(),
            diffs: HashMap::new(),
        }
    }

    /// Matches an open annotation against the live file or baseline diff.
    ///
    /// # Errors
    ///
    /// Returns an RPC error if reading the workspace or computing the diff fails.
    pub(super) async fn reconcile(
        &mut self,
        record: &AnnotationRecord,
    ) -> Result<ReconcileOutcome, RpcErrorObject> {
        let Some(anchor) = parse_anchor(&record.anchor_json) else {
            return Ok(ReconcileOutcome::Detached);
        };
        Ok(match record.side {
            DiffSide::New => match self.read_file_content(&record.file_path).await? {
                WorkspaceFileContent::Text(lines) => reconcile_new_side(record, &anchor, lines),
                WorkspaceFileContent::MissingOrBinary => ReconcileOutcome::Detached,
                WorkspaceFileContent::TooLarge => ReconcileOutcome::Unverified,
            },
            DiffSide::Old => {
                let diff = self.diff_for_scope(record.scope).await?;
                reconcile_old_side(record, &anchor, diff)
            }
            _ => ReconcileOutcome::Detached,
        })
    }

    async fn read_file_content(
        &mut self,
        rel_path: &str,
    ) -> Result<&WorkspaceFileContent, RpcErrorObject> {
        if !self.file_lines.contains_key(rel_path) {
            let loaded = self.load_file_content_uncached(rel_path).await?;
            self.file_lines.insert(rel_path.to_owned(), loaded);
        }
        Ok(self
            .file_lines
            .get(rel_path)
            .expect("file content entry was inserted for requested path"))
    }

    async fn load_file_content_uncached(
        &mut self,
        rel_path: &str,
    ) -> Result<WorkspaceFileContent, RpcErrorObject> {
        if self.canonical_root.is_none() {
            match fs::canonicalize(Path::new(&self.workspace.path)).await {
                Ok(root) => self.canonical_root = Some(root),
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Ok(WorkspaceFileContent::MissingOrBinary);
                }
                Err(err) => {
                    return Err(RpcErrorObject::internal_error(format!(
                        "failed to resolve workspace directory `{}`: {err}",
                        self.workspace.path
                    )));
                }
            }
        }
        let root = self
            .canonical_root
            .as_ref()
            .expect("canonical root initialized above");
        match WorkspaceFs::read_text_lines_contained(root, rel_path).await {
            Ok(content) => Ok(content),
            // A symlink replaced to escape the workspace root or point into `.git` is no longer a
            // valid annotation target.
            Err(err) if err.code == RPC_CODE_INVALID_PARAMS => {
                Ok(WorkspaceFileContent::MissingOrBinary)
            }
            Err(err) => Err(err),
        }
    }

    async fn diff_for_scope(&mut self, scope: DiffScope) -> Result<&WorkspaceDiff, RpcErrorObject> {
        if !self.diffs.contains_key(&scope) {
            let diff = WorkspaceFs::diff(self.vcs, self.workspace, scope, DiffDetail::Full).await?;
            self.diffs.insert(scope, diff);
        }
        Ok(self
            .diffs
            .get(&scope)
            .expect("diff entry was inserted for requested scope"))
    }
}

fn is_trivial_single_line(target_lines: &[String]) -> bool {
    target_lines.len() == 1 && target_lines[0].trim().len() < TRIVIAL_SINGLE_LINE_MIN_BYTES
}

fn score_context_matches(
    before_actual: &[&str],
    after_actual: &[&str],
    anchor: &AnnotationAnchor,
) -> usize {
    let mut score = 0;
    // Align `before_context` from the line immediately preceding the match backwards.
    for (actual, expected) in before_actual
        .iter()
        .rev()
        .zip(anchor.before_context.iter().rev())
    {
        if *actual == expected.as_str() {
            score += 1;
        }
    }
    for (actual, expected) in after_actual.iter().zip(anchor.after_context.iter()) {
        if *actual == expected.as_str() {
            score += 1;
        }
    }
    score
}

fn score_new_side_context(
    lines: &[String],
    idx: usize,
    span: usize,
    anchor: &AnnotationAnchor,
) -> usize {
    let before_start = idx.saturating_sub(anchor.before_context.len());
    let before_slice: Vec<&str> = lines[before_start..idx]
        .iter()
        .map(String::as_str)
        .collect();
    let after_end = (idx + span + anchor.after_context.len()).min(lines.len());
    let after_slice: Vec<&str> = lines[idx + span..after_end]
        .iter()
        .map(String::as_str)
        .collect();
    score_context_matches(&before_slice, &after_slice, anchor)
}

fn reconcile_new_side(
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    lines: &[String],
) -> ReconcileOutcome {
    let span = anchor.target_lines.len();
    if lines.len() < span {
        return ReconcileOutcome::Detached;
    }

    let max_ctx = anchor.before_context.len() + anchor.after_context.len();
    let trivial_single = is_trivial_single_line(&anchor.target_lines);

    // An exact match in place with full context cannot be improved by scanning.
    let cur_start_idx = usize::try_from(record.start_line.saturating_sub(1)).unwrap_or(usize::MAX);
    if cur_start_idx.saturating_add(span) <= lines.len()
        && lines[cur_start_idx..cur_start_idx + span] == anchor.target_lines[..]
    {
        let expected = LineRange::from_start_and_len(record.start_line, span);
        if expected == LineRange::from_record(record)
            && score_new_side_context(lines, cur_start_idx, span, anchor) == max_ctx
        {
            return ReconcileOutcome::Unchanged;
        }
    }

    let mut best_ctx: Option<usize> = None;
    let mut top_candidates: Vec<u32> = Vec::new();
    for idx in 0..=(lines.len() - span) {
        if lines[idx..idx + span] != anchor.target_lines[..] {
            continue;
        }
        let ctx_score = score_new_side_context(lines, idx, span, anchor);
        let cand_start = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let moved = cand_start != record.start_line;
        // Guard trivial single lines (`"}"`, blank lines) from relocating without matching context
        // (even if the original 1-line file had no context) or sticking in place after a rewrite.
        if trivial_single && ctx_score == 0 && (moved || max_ctx > 0) {
            continue;
        }
        // Never relocate a moved target onto an unrelated region whose entire captured context
        // disagrees; detach so batch send rejects instead of attaching to the wrong function.
        if moved && max_ctx > 0 && ctx_score == 0 {
            continue;
        }

        match best_ctx {
            None => {
                best_ctx = Some(ctx_score);
                top_candidates.push(cand_start);
            }
            Some(cur_best) if ctx_score > cur_best => {
                best_ctx = Some(ctx_score);
                top_candidates.clear();
                top_candidates.push(cand_start);
            }
            Some(cur_best) if ctx_score == cur_best => {
                top_candidates.push(cand_start);
            }
            Some(_) => {}
        }
    }

    // Only relocate when content and context uniquely identify one target; duplicate shifted
    // blocks with tied context detach so batch sends never attach to the wrong copy.
    let new_start = match top_candidates.as_slice() {
        [start] => *start,
        _ => return ReconcileOutcome::Detached,
    };
    let range = LineRange::from_start_and_len(new_start, span);
    if range == LineRange::from_record(record) {
        ReconcileOutcome::Unchanged
    } else {
        ReconcileOutcome::Reanchored {
            range,
            hunk_fingerprint: record.hunk_fingerprint.clone(),
        }
    }
}

/// Candidate match when reconciling an `Old`-side annotation against diff hunks.
#[derive(Debug, Clone, Copy)]
struct OldSideCandidate<'a> {
    fp_match: bool,
    ctx_score: usize,
    distance: u32,
    start_line: u32,
    hunk_fingerprint: &'a str,
}

fn match_old_side_hunk<'a>(
    hunk: &'a DiffHunk,
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    trivial_single: bool,
    top_candidates: &mut Vec<OldSideCandidate<'a>>,
) {
    let span = anchor.target_lines.len();
    let old_lines: Vec<&DiffLine> = hunk
        .lines
        .iter()
        .filter(|line| line.old_line.is_some())
        .collect();
    if old_lines.len() < span {
        return;
    }
    let fp_match = hunk.hunk_fingerprint == record.hunk_fingerprint;

    for idx in 0..=(old_lines.len() - span) {
        let window = &old_lines[idx..idx + span];
        let Some(cand_start) = window[0].old_line else {
            continue;
        };
        let matches_deleted = window.iter().enumerate().all(|(offset, line)| {
            let expected_no = cand_start.saturating_add(u32::try_from(offset).unwrap_or(0));
            line.kind == DiffLineKind::Deleted
                && line.old_line == Some(expected_no)
                && line.content == anchor.target_lines[offset]
        });
        if !matches_deleted {
            continue;
        }

        let before_start = idx.saturating_sub(anchor.before_context.len());
        let before_slice: Vec<&str> = old_lines[before_start..idx]
            .iter()
            .map(|l| l.content.as_str())
            .collect();
        let after_end = (idx + span + anchor.after_context.len()).min(old_lines.len());
        let after_slice: Vec<&str> = old_lines[idx + span..after_end]
            .iter()
            .map(|l| l.content.as_str())
            .collect();
        let ctx_score = score_context_matches(&before_slice, &after_slice, anchor);
        let max_ctx = anchor.before_context.len() + anchor.after_context.len();
        let moved = cand_start != record.start_line;
        if trivial_single && !fp_match && ctx_score == 0 && (moved || max_ctx > 0) {
            continue;
        }
        if moved && !fp_match && max_ctx > 0 && ctx_score == 0 {
            continue;
        }

        let candidate = OldSideCandidate {
            fp_match,
            ctx_score,
            distance: cand_start.abs_diff(record.start_line),
            start_line: cand_start,
            hunk_fingerprint: &hunk.hunk_fingerprint,
        };
        if let Some(best) = top_candidates.first() {
            match (fp_match, ctx_score).cmp(&(best.fp_match, best.ctx_score)) {
                std::cmp::Ordering::Less => continue,
                std::cmp::Ordering::Greater => top_candidates.clear(),
                std::cmp::Ordering::Equal => {}
            }
        }
        top_candidates.push(candidate);
    }
}

fn reconcile_old_side(
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    diff: &WorkspaceDiff,
) -> ReconcileOutcome {
    let matching = matching_file_diffs(
        &diff.files,
        &record.file_path,
        OldPathMatchMode::BaselineOnly,
    );
    if matching.is_empty() {
        return if diff.is_truncated {
            // File may have been omitted by the aggregate diff file/byte cap; cannot verify.
            ReconcileOutcome::Unverified
        } else {
            ReconcileOutcome::Detached
        };
    }

    let span = anchor.target_lines.len();
    let max_ctx = anchor.before_context.len() + anchor.after_context.len();
    let trivial_single = is_trivial_single_line(&anchor.target_lines);
    let mut saw_truncated = false;
    let mut top_candidates: Vec<OldSideCandidate<'_>> = Vec::new();

    for file_diff in matching {
        if file_diff.is_truncated {
            saw_truncated = true;
            continue;
        }
        if file_diff.is_binary {
            continue;
        }
        for hunk in &file_diff.hunks {
            match_old_side_hunk(hunk, record, anchor, trivial_single, &mut top_candidates);
        }
    }

    let winner = match top_candidates.as_slice() {
        [] => None,
        [only] => Some(*only),
        many => {
            // Only keep a tie when a single candidate remains untouched at the exact original line
            // with a matching hunk fingerprint and complete surrounding context.
            let exact: Vec<OldSideCandidate<'_>> = many
                .iter()
                .copied()
                .filter(|candidate| {
                    candidate.fp_match && candidate.ctx_score == max_ctx && candidate.distance == 0
                })
                .collect();
            (exact.len() == 1).then(|| exact[0])
        }
    };

    let Some(winner) = winner else {
        return if saw_truncated {
            ReconcileOutcome::Unverified
        } else {
            ReconcileOutcome::Detached
        };
    };
    let range = LineRange::from_start_and_len(winner.start_line, span);
    if range == LineRange::from_record(record) && winner.hunk_fingerprint == record.hunk_fingerprint
    {
        ReconcileOutcome::Unchanged
    } else {
        ReconcileOutcome::Reanchored {
            range,
            hunk_fingerprint: winner.hunk_fingerprint.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harn_protocol::{AnnotationId, AnnotationStatus};

    fn sample_new_record(start_line: u32, end_line: u32) -> AnnotationRecord {
        AnnotationRecord {
            id: AnnotationId::try_new("ann_1").unwrap(),
            workspace_id: harn_protocol::WorkspaceId::try_new("ws_1").unwrap(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line,
            end_line,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: String::new(),
            body_md: "note".to_owned(),
            status: AnnotationStatus::Open,
            sent_thread_id: None,
            sent_turn_id: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn line_range_validates_inclusive_span_and_formats_labels() {
        assert!(LineRange::new(0, 1).is_err());
        assert!(LineRange::new(2, 1).is_err());
        assert!(LineRange::new(1, MAX_ANNOTATION_LINE_SPAN + 1).is_err());
        let range = LineRange::new(2, MAX_ANNOTATION_LINE_SPAN + 1).unwrap();
        assert_eq!(range, LineRange::from_start_and_len(2, 200));
        assert_eq!(range.format_label(), "L2-L201");
        assert_eq!(LineRange::new(7, 7).unwrap().format_label(), "L7");
    }

    #[test]
    fn legacy_anchor_scope_is_ignored_and_omitted_on_write() {
        let raw = r#"{"v":1,"scope":"against_base","target_lines":["code"],"before_context":[],"after_context":[]}"#;
        let anchor = parse_anchor(raw).unwrap();
        assert_eq!(anchor.target_lines, ["code"]);
        let stored = serde_json::to_value(&anchor).unwrap();
        assert!(stored.get("scope").is_none());
        assert_eq!(parse_anchor(&stored.to_string()), Some(anchor));
    }

    #[test]
    fn repo_relative_path_validation_rejects_traversal_aliases_and_git_internals() {
        assert_eq!(
            RepoRelativePath::parse("src/diff/mod.rs").unwrap().as_str(),
            "src/diff/mod.rs"
        );
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../secret.txt",
            "src/../../secret.txt",
            "./src/lib.rs",
            "src/./lib.rs",
            "src//lib.rs",
            "src/lib.rs/",
            ".git/config",
            "sub/.git/HEAD",
            "dir\\file.rs",
            "bad\nname.rs",
            "bad\0name.rs",
        ] {
            assert!(
                RepoRelativePath::parse(bad).is_err(),
                "expected invalid path for {bad:?}"
            );
        }
    }

    #[test]
    fn new_side_reconcile_guards_trivial_single_line_including_contextless_file() {
        let rec = sample_new_record(3, 3);
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["}".to_owned()],
            before_context: vec!["    return foo();".to_owned()],
            after_context: vec!["fn bar() {".to_owned()],
        };
        // Original `foo` block was deleted; only an unrelated closing brace remains.
        let file_lines = vec![
            "fn unrelated() {".to_owned(),
            "    other();".to_owned(),
            "    still_other();".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, &file_lines),
            ReconcileOutcome::Detached
        ));

        // When the surrounding context also moved together, trivial line re-anchors accurately.
        let shifted_lines = vec![
            "// header".to_owned(),
            "// header 2".to_owned(),
            "fn foo() {".to_owned(),
            "    return foo();".to_owned(),
            "}".to_owned(),
            "fn bar() {".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, &shifted_lines),
            ReconcileOutcome::Reanchored {
                range: LineRange { start: 5, end: 5 },
                ..
            }
        ));

        // Contextless 1-line trivial file must NOT relocate to an unrelated brace later in the file,
        // while staying anchored if untouched at line 1.
        let one_line_rec = sample_new_record(1, 1);
        let contextless = AnnotationAnchor {
            v: 1,
            target_lines: vec!["}".to_owned()],
            before_context: Vec::new(),
            after_context: Vec::new(),
        };
        assert!(matches!(
            reconcile_new_side(&one_line_rec, &contextless, &["}".to_owned()]),
            ReconcileOutcome::Unchanged
        ));
        assert!(matches!(
            reconcile_new_side(
                &one_line_rec,
                &contextless,
                &["fn f() {".to_owned(), "}".to_owned()]
            ),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_prefers_shifted_context_match_over_duplicate_at_old_line() {
        let rec = sample_new_record(2, 2);
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["    return Ok(());".to_owned()],
            before_context: vec!["    finalize_foo();".to_owned()],
            after_context: vec!["}".to_owned()],
        };
        // A new function inserted at the top places a duplicate `return Ok(());` at line 2, while
        // the original `finalize_foo()` block shifted down to line 5.
        let lines = vec![
            "    init_bar();".to_owned(),
            "    return Ok(());".to_owned(),
            "    // separator".to_owned(),
            "    finalize_foo();".to_owned(),
            "    return Ok(());".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, &lines),
            ReconcileOutcome::Reanchored {
                range: LineRange { start: 5, end: 5 },
                ..
            }
        ));
    }

    #[test]
    fn old_side_reconcile_keeps_exact_position_one_line_trivial_deletion_when_replacement_changes()
    {
        let mut rec = sample_new_record(1, 1);
        rec.file_path = "flag.txt".to_owned();
        rec.side = DiffSide::Old;
        rec.hunk_fingerprint = "v1:old_fp".to_owned();
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["true".to_owned()],
            before_context: Vec::new(),
            after_context: Vec::new(),
        };

        // Replacement text changed ("false" -> "maybe"), changing hunk_fingerprint, while deleted
        // line 1 ("true") remains at exact baseline coordinate 1 with zero surrounding context.
        let diff_same_pos = WorkspaceDiff {
            files: vec![FileDiff {
                old_path: Some("flag.txt".to_owned()),
                new_path: Some("flag.txt".to_owned()),
                status: harn_protocol::DiffFileStatus::Modified,
                is_binary: false,
                is_truncated: false,
                additions: 1,
                deletions: 1,
                hunks: vec![DiffHunk {
                    old_start: 1,
                    old_count: 1,
                    new_start: 1,
                    new_count: 1,
                    header: "@@ -1 +1 @@".to_owned(),
                    hunk_fingerprint: "v1:new_fp".to_owned(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Deleted,
                            old_line: Some(1),
                            new_line: None,
                            content: "true".to_owned(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(1),
                            content: "maybe".to_owned(),
                        },
                    ],
                }],
            }],
            total_additions: 1,
            total_deletions: 1,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &diff_same_pos),
            ReconcileOutcome::Reanchored {
                range: LineRange { start: 1, end: 1 },
                ref hunk_fingerprint,
            } if hunk_fingerprint == "v1:new_fp"
        ));

        // If the trivial single line moved to another coordinate with a different fingerprint and
        // no matching context, it MUST still detach instead of jumping blindly.
        let mut diff_moved = diff_same_pos;
        diff_moved.files[0].hunks[0].old_start = 5;
        diff_moved.files[0].hunks[0].lines[0].old_line = Some(5);
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &diff_moved),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_detaches_when_shifted_duplicate_is_ambiguous() {
        let rec = sample_new_record(2, 2);
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["    process_item(value);".to_owned()],
            before_context: vec!["fn handle(value: u32) {".to_owned()],
            after_context: vec!["}".to_owned()],
        };
        // Header inserted above + identical duplicate block means two shifted candidates tie on context.
        let ambiguous_lines = vec![
            "// inserted header".to_owned(),
            "// inserted header 2".to_owned(),
            "fn handle(value: u32) {".to_owned(),
            "    process_item(value);".to_owned(),
            "}".to_owned(),
            "fn handle(value: u32) {".to_owned(),
            "    process_item(value);".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, &ambiguous_lines),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_detaches_rewritten_target_copied_into_unrelated_function() {
        let rec = sample_new_record(3, 3);
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["    return validate_token(req);".to_owned()],
            before_context: vec![
                "fn alpha(req: &Req) -> bool {".to_owned(),
                "    audit_a(req);".to_owned(),
            ],
            after_context: vec!["}".to_owned(), "// end alpha".to_owned()],
        };
        // L3 in alpha is rewritten, while an unrelated function at L8 happens to have the same line
        // with zero matching surrounding context lines.
        let rewritten_lines = vec![
            "fn alpha(req: &Req) -> bool {".to_owned(),
            "    audit_a(req);".to_owned(),
            "    return fast_allow(req);".to_owned(),
            "}".to_owned(),
            "// end alpha".to_owned(),
            "fn beta(req: &Req) -> bool {".to_owned(),
            "    audit_b(req);".to_owned(),
            "    return validate_token(req);".to_owned(),
            "    // beta tail".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, &rewritten_lines),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn old_side_reconcile_detaches_tied_deletions_without_matching_fp_and_full_context() {
        let mut rec = sample_new_record(3, 3);
        rec.file_path = "src.rs".to_owned();
        rec.side = DiffSide::Old;
        rec.hunk_fingerprint = "v1:saved_fp".to_owned();
        let anchor = AnnotationAnchor {
            v: 1,
            target_lines: vec!["    legacy_check();".to_owned()],
            before_context: vec!["fn check() {".to_owned(), "    prep();".to_owned()],
            after_context: vec!["    finish();".to_owned(), "}".to_owned()],
        };

        let make_hunk = |old_start: u32, fp: &str, trailing: &str| DiffHunk {
            header: format!("@@ -{old_start},5 +{old_start},4 @@"),
            old_start,
            old_count: 5,
            new_start: old_start,
            new_count: 4,
            hunk_fingerprint: fp.to_owned(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start),
                    new_line: Some(old_start),
                    content: "fn check() {".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 1),
                    new_line: Some(old_start + 1),
                    content: "    prep();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(old_start + 2),
                    new_line: None,
                    content: "    legacy_check();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 3),
                    new_line: Some(old_start + 2),
                    content: "    finish();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 4),
                    new_line: Some(old_start + 3),
                    content: trailing.to_owned(),
                },
            ],
        };

        // Both deletions at L3 (dist == 0) and L13 match 3/4 context lines and neither matches the
        // saved fingerprint -> tie MUST detach instead of trusting line number alone.
        let tied_diff = WorkspaceDiff {
            files: vec![FileDiff {
                status: harn_protocol::DiffFileStatus::Modified,
                old_path: Some("src.rs".to_owned()),
                new_path: Some("src.rs".to_owned()),
                additions: 0,
                deletions: 2,
                is_binary: false,
                is_truncated: false,
                hunks: vec![
                    make_hunk(1, "v1:other_fp_a", "// altered tail a"),
                    make_hunk(11, "v1:other_fp_b", "// altered tail b"),
                ],
            }],
            total_additions: 0,
            total_deletions: 2,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &tied_diff),
            ReconcileOutcome::Detached
        ));

        // When the exact-position candidate still has a matching fingerprint and complete context,
        // it uniquely wins over a later duplicate deletion.
        let untouched_exact_diff = WorkspaceDiff {
            files: vec![FileDiff {
                status: harn_protocol::DiffFileStatus::Modified,
                old_path: Some("src.rs".to_owned()),
                new_path: Some("src.rs".to_owned()),
                additions: 0,
                deletions: 2,
                is_binary: false,
                is_truncated: false,
                hunks: vec![
                    make_hunk(1, "v1:saved_fp", "}"),
                    make_hunk(11, "v1:saved_fp", "}"),
                ],
            }],
            total_additions: 0,
            total_deletions: 2,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &untouched_exact_diff),
            ReconcileOutcome::Unchanged
        ));
    }
}
