//! Unified-diff and numstat parsers, deterministic hunk fingerprinting, and untracked file synthesis.

mod fingerprint;
mod numstat;
mod unified;
mod untracked;

use std::collections::HashSet;

use harn_protocol::FileDiff;

pub use fingerprint::compute_hunk_fingerprint;
pub(crate) use numstat::{
    RawNumstatOutcome, format_diff_stat, parse_numstat_z, parse_raw_numstat_z,
};
pub(crate) use unified::parse_unified_diff;
pub(crate) use untracked::{
    count_untracked_file_lines, load_untracked_file, summarize_untracked_payload,
    synthesize_untracked_payload,
};

/// Prefix byte count inspected for NUL bytes when classifying untracked files as binary
/// (matches Git's 8 KiB `FIRST_FEW_BYTES` heuristic).
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;

/// Maximum diff text bytes retained for a single file before omitting its hunks and setting
/// [`FileDiff::is_truncated`] (keeps giant generated or lock files from starving real source diffs).
pub const MAX_FILE_DIFF_BYTES: usize = 512 * 1024;

/// Aggregate diff text byte budget across all files in one [`crate::WorkspaceDiff`] response
/// (leaves generous headroom below [`harn_protocol::MAX_FRAME_BYTES`] after JSON encoding).
pub const MAX_TOTAL_DIFF_BYTES: usize = 8 * 1024 * 1024;

/// Hard upper bound on [`FileDiff`] entries returned by a single diff call so huge untracked
/// directory trees cannot exhaust memory or frame limits.
pub const MAX_DIFF_FILES: usize = 1_000;

/// Conservative JSON wire-overhead estimate per serialized [`DiffLine`] object (field keys,
/// line-number digits, kind tag, quotes, and comma) so blank-line floods cannot bypass byte budgets.
const ESTIMATED_JSON_BYTES_PER_LINE: usize = 64;

/// Conservative JSON wire-overhead estimate per serialized [`DiffHunk`] wrapper (field keys,
/// range numbers, `v1:<32-hex>` fingerprint, and delimiters).
const ESTIMATED_JSON_BYTES_PER_HUNK: usize = 160;

/// Configurable byte and file-count budgets controlling diff truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiffBudget {
    pub(crate) file_bytes: usize,
    pub(crate) total_bytes: usize,
    pub(crate) files: usize,
}

impl Default for DiffBudget {
    fn default() -> Self {
        Self {
            file_bytes: MAX_FILE_DIFF_BYTES,
            total_bytes: MAX_TOTAL_DIFF_BYTES,
            files: MAX_DIFF_FILES,
        }
    }
}

/// Output produced by parsing a single `git diff` patch stream.
#[derive(Debug)]
pub(crate) struct ParsedGitDiff {
    pub(crate) files: Vec<FileDiff>,
    /// Raw destination paths present on the new side so untracked synthesis never duplicates
    /// an existing new-side entry while still preserving a deleted-then-recreated untracked file.
    pub(crate) seen_new_raw_paths: HashSet<Vec<u8>>,
    pub(crate) total_additions: u32,
    pub(crate) total_deletions: u32,
    pub(crate) total_hunk_bytes: usize,
    pub(crate) is_truncated: bool,
}

/// Raw filesystem payload loaded for a single untracked path prior to diff budgeting.
#[derive(Debug)]
pub(crate) enum UntrackedFilePayload {
    /// Regular file or symlink target whose bytes fit within `budget.file_bytes`.
    Bytes {
        display_path: String,
        bytes: Vec<u8>,
    },
    /// Regular file exceeding `budget.file_bytes`; only binary sniffing was performed.
    Oversized {
        display_path: String,
        is_binary: bool,
    },
}

/// Output produced by synthesizing a single untracked file diff.
#[derive(Debug)]
pub(crate) struct SynthesizedUntracked {
    pub(crate) file: FileDiff,
    pub(crate) hunk_bytes: usize,
}

/// Parsed record from `git diff --numstat -z -M`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NumstatEntry {
    pub(crate) additions: u32,
    pub(crate) deletions: u32,
    pub(crate) is_binary: bool,
    pub(crate) raw_path: Vec<u8>,
    pub(crate) display_path: String,
}

/// Iterates `\n`-terminated raw byte lines without emitting a phantom empty trailing line when
/// `raw` ends with `\n`.
fn iter_raw_lines(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    let is_empty = raw.is_empty();
    trimmed
        .split(|&byte| byte == b'\n')
        .filter(move |_| !is_empty)
}

fn strip_trailing_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Estimates the serialized JSON byte length of `text` (accounting for JSON string escaping).
fn estimated_json_str_bytes(text: &str) -> usize {
    let mut total = text.len();
    for &byte in text.as_bytes() {
        match byte {
            b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => {
                total = total.saturating_add(1);
            }
            0x00..=0x1f => {
                total = total.saturating_add(5);
            }
            _ => {}
        }
    }
    total
}
