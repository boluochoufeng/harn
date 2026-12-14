//! Pure unified-diff and numstat parsers, deterministic hunk fingerprinting, and untracked file synthesis.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::Path;

use harn_protocol::{DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, FileDiff};
use tokio::fs;
use tokio::io::AsyncReadExt as _;

use crate::error::VcsError;
use crate::porcelain::bytes_to_pathbuf;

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

/// Version prefix for [`DiffHunk::hunk_fingerprint`] digests so future normalization changes stay distinguishable.
const HUNK_FINGERPRINT_PREFIX: &str = "v1:";

/// Number of leading SHA-256 digest bytes (128 bits -> 32 lowercase hex chars) encoded in each
/// [`DiffHunk::hunk_fingerprint`].
const HUNK_FINGERPRINT_BYTES: usize = 16;

/// SHA-256 round constants defined in FIPS 180-4 §4.2.2.
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// SHA-256 initial hash values defined in FIPS 180-4 §5.3.3.
const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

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

/// Computes a deterministic, line-shift-invariant content fingerprint (`v1:<32-hex>`) for a hunk.
///
/// The digest hashes each line's [`DiffLineKind`] tag and length-delimited content while
/// intentionally omitting line numbers and `@@ ... @@` headers so pure line shifts preserve the
/// exact same fingerprint.
#[must_use]
pub fn compute_hunk_fingerprint(lines: &[DiffLine]) -> String {
    let mut hasher = Sha256::new();
    for line in lines {
        let kind_tag: u8 = match line.kind {
            DiffLineKind::Context => b' ',
            DiffLineKind::Added => b'+',
            DiffLineKind::Deleted => b'-',
            _ => b'?',
        };
        hasher.update(&[kind_tag]);
        let len_u64 = u64::try_from(line.content.len()).unwrap_or(u64::MAX);
        hasher.update(&len_u64.to_be_bytes());
        hasher.update(line.content.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(HUNK_FINGERPRINT_PREFIX.len() + HUNK_FINGERPRINT_BYTES * 2);
    out.push_str(HUNK_FINGERPRINT_PREFIX);
    for byte in &digest[..HUNK_FINGERPRINT_BYTES] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parses `git -c core.quotePath=false diff --no-ext-diff --no-color --src-prefix=a/ --dst-prefix=b/ -M -U3`
/// stdout into structured [`FileDiff`] entries within `budget`.
///
/// Operates on raw bytes so non-UTF-8 file paths and content lines are converted lossily without
/// panicking or failing the parse.
///
/// # Errors
///
/// Returns [`VcsError::ParseOutput`] if a `diff --git` or `@@` hunk header violates Git's unified
/// diff format.
pub(crate) fn parse_unified_diff(
    raw: &[u8],
    budget: DiffBudget,
) -> Result<ParsedGitDiff, VcsError> {
    if raw.is_empty() {
        return Ok(ParsedGitDiff {
            files: Vec::new(),
            seen_new_raw_paths: HashSet::new(),
            total_additions: 0,
            total_deletions: 0,
            total_hunk_bytes: 0,
            is_truncated: false,
        });
    }

    let mut out = ParsedGitDiff {
        files: Vec::new(),
        seen_new_raw_paths: HashSet::new(),
        total_additions: 0,
        total_deletions: 0,
        total_hunk_bytes: 0,
        is_truncated: false,
    };

    let mut current: Option<FileBuilder> = None;

    for raw_line in iter_raw_lines(raw) {
        let in_active_hunk = current
            .as_ref()
            .is_some_and(FileBuilder::has_incomplete_hunk);

        if in_active_hunk {
            let file = current
                .as_mut()
                .expect("checked current file has an incomplete hunk");
            file.consume_hunk_line(raw_line, &mut out.total_hunk_bytes, budget);
            continue;
        }

        // Trailing `\ No newline at end of file` can appear immediately after the final line of a
        // completed hunk before the next `@@` or `diff --git` header.
        if raw_line.starts_with(b"\\ ") && current.as_ref().is_some_and(|file| file.saw_any_hunk) {
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix(b"diff --git ") {
            if let Some(finished) = current.take() {
                finish_file_builder(finished, &mut out, budget);
            }
            let (old_raw, new_raw) = parse_diff_git_header(strip_trailing_cr(rest))?;
            let mut builder = FileBuilder::new(old_raw, new_raw);
            if out.files.len() >= budget.files {
                // Skip storing hunk lines for overflow files while still tallying line counts.
                builder.is_truncated = true;
            }
            current = Some(builder);
            continue;
        }

        let Some(file) = current.as_mut() else {
            // Ignore any leading preamble before the first `diff --git` header.
            continue;
        };

        if raw_line.starts_with(b"@@ ") {
            let hunk = parse_hunk_header(strip_trailing_cr(raw_line))?;
            file.start_hunk(hunk, &mut out.total_hunk_bytes, budget);
            continue;
        }

        file.consume_metadata_line(strip_trailing_cr(raw_line));
    }

    if let Some(finished) = current.take() {
        finish_file_builder(finished, &mut out, budget);
    }

    Ok(out)
}

/// Outcome of parsing `git diff --raw --numstat -z -M` for summary diffs.
#[derive(Debug)]
pub(crate) enum RawNumstatOutcome {
    /// Summary diff parsed cleanly without file-type changes.
    Summary(ParsedGitDiff),
    /// Output contains a `T` typechange (for example, a tracked binary replaced by a symlink)
    /// whose `--numstat` totals/splitting differ from `-U3`; caller should parse `-U3` and strip
    /// hunks for exact parity.
    NeedsFullFallback,
}

struct RawDiffRecord {
    status: DiffFileStatus,
    old_raw: Option<Vec<u8>>,
    new_raw: Option<Vec<u8>>,
    /// True when `--raw` emitted a same-mode unstaged `M` entry (`dst_oid` all zeros), which Git
    /// can emit for mtime-only touched tracked files under `diff.autoRefreshIndex=false` while
    /// omitting text files from `--numstat` (or emitting a phantom `-\t-` for touched binaries).
    can_be_omitted_by_numstat: bool,
    /// True when a binary `-\t-` numstat entry is ambiguous against `-U3` (unstaged working-tree
    /// `M` that might be mtime-only, mode-only chmod, rename, or copy without binary diff marker).
    ambiguous_if_binary: bool,
}

/// Parses `git diff --raw --numstat -z -M` stdout into summary-only [`FileDiff`] entries
/// (omitting hunk payloads while preserving exact statuses, paths, binary flags, and line counts).
///
/// # Errors
///
/// Returns [`VcsError::ParseOutput`] if any `--raw` or `--numstat` record is malformed or if the
/// two sections disagree outside stat-only working-tree `M` entries.
pub(crate) fn parse_raw_numstat_z(
    raw: &[u8],
    budget: DiffBudget,
) -> Result<RawNumstatOutcome, VcsError> {
    if raw.is_empty() {
        return Ok(RawNumstatOutcome::Summary(ParsedGitDiff {
            files: Vec::new(),
            seen_new_raw_paths: HashSet::new(),
            total_additions: 0,
            total_deletions: 0,
            total_hunk_bytes: 0,
            is_truncated: false,
        }));
    }

    let mut records = raw.split(|&byte| byte == 0).peekable();
    let mut raw_records = Vec::new();

    // Git emits every `--raw` record (prefixed with `:`) before any `--numstat` record
    // (prefixed with `-` or ASCII digits); paths are consumed immediately after their header so
    // filenames beginning with `:` never confuse section boundaries.
    while records
        .peek()
        .is_some_and(|record| record.starts_with(b":"))
    {
        let header = records
            .next()
            .expect("peeked non-empty raw diff header record");
        let mut fields = header.split(|&byte| byte == b' ');
        let src_mode = fields
            .next()
            .and_then(|token| token.strip_prefix(b":"))
            .filter(|token| !token.is_empty())
            .ok_or_else(|| raw_numstat_parse_error("missing src mode in --raw header"))?;
        let dst_mode = fields
            .next()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| raw_numstat_parse_error("missing dst mode in --raw header"))?;
        let _src_oid = fields
            .next()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| raw_numstat_parse_error("missing src oid in --raw header"))?;
        let dst_oid = fields
            .next()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| raw_numstat_parse_error("missing dst oid in --raw header"))?;
        let status_token = fields
            .next()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| raw_numstat_parse_error("missing status field in --raw header"))?;

        if status_token[0] == b'T' {
            return Ok(RawNumstatOutcome::NeedsFullFallback);
        }

        let (status, old_raw, new_raw) = match status_token[0] {
            b'R' | b'C' => {
                let old_path = records
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        raw_numstat_parse_error("rename/copy record missing old path")
                    })?;
                let new_path = records
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        raw_numstat_parse_error("rename/copy record missing new path")
                    })?;
                if status_token[0] == b'R' {
                    (
                        DiffFileStatus::Renamed,
                        Some(old_path.to_vec()),
                        Some(new_path.to_vec()),
                    )
                } else {
                    (DiffFileStatus::Added, None, Some(new_path.to_vec()))
                }
            }
            b'A' => {
                let path = records
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| raw_numstat_parse_error("added record missing path"))?;
                (DiffFileStatus::Added, None, Some(path.to_vec()))
            }
            b'D' => {
                let path = records
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| raw_numstat_parse_error("deleted record missing path"))?;
                (DiffFileStatus::Deleted, Some(path.to_vec()), None)
            }
            b'M' | b'U' | b'X' | b'B' => {
                let path = records
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| raw_numstat_parse_error("modified record missing path"))?;
                (
                    DiffFileStatus::Modified,
                    Some(path.to_vec()),
                    Some(path.to_vec()),
                )
            }
            _ => {
                return Err(raw_numstat_parse_error(&format!(
                    "unrecognized --raw status {:?}",
                    String::from_utf8_lossy(status_token)
                )));
            }
        };

        let is_zero_dst_oid = dst_oid.iter().all(|&byte| byte == b'0');
        let mode_changed = src_mode != dst_mode;
        raw_records.push(RawDiffRecord {
            status,
            old_raw,
            new_raw,
            can_be_omitted_by_numstat: status_token[0] == b'M' && !mode_changed && is_zero_dst_oid,
            ambiguous_if_binary: (status_token[0] == b'M' && (is_zero_dst_oid || mode_changed))
                || matches!(status_token[0], b'R' | b'C'),
        });
    }

    let numstat_entries = parse_numstat_records(&mut records, "diff --raw --numstat -z -M")?;
    let mut stats = numstat_entries.into_iter().peekable();

    let mut out = ParsedGitDiff {
        files: Vec::with_capacity(raw_records.len().min(budget.files)),
        seen_new_raw_paths: HashSet::with_capacity(raw_records.len()),
        total_additions: 0,
        total_deletions: 0,
        total_hunk_bytes: 0,
        is_truncated: false,
    };

    for raw_rec in raw_records {
        let expected_path = raw_rec
            .new_raw
            .as_deref()
            .or(raw_rec.old_raw.as_deref())
            .expect("every raw diff record carries at least one path");

        if stats
            .peek()
            .is_some_and(|stat| stat.raw_path.as_slice() == expected_path)
        {
            let stat = stats.next().expect("peeked matching numstat entry");
            if stat.is_binary && raw_rec.ambiguous_if_binary {
                return Ok(RawNumstatOutcome::NeedsFullFallback);
            }
            if let Some(ref raw_path) = raw_rec.new_raw {
                out.seen_new_raw_paths.insert(raw_path.clone());
            }
            out.total_additions = out.total_additions.saturating_add(stat.additions);
            out.total_deletions = out.total_deletions.saturating_add(stat.deletions);

            if out.files.len() < budget.files {
                out.files.push(FileDiff {
                    status: raw_rec.status,
                    old_path: raw_rec
                        .old_raw
                        .as_deref()
                        .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
                    new_path: raw_rec
                        .new_raw
                        .as_deref()
                        .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
                    additions: stat.additions,
                    deletions: stat.deletions,
                    is_binary: stat.is_binary,
                    is_truncated: false,
                    hunks: Vec::new(),
                });
            } else {
                out.is_truncated = true;
            }
        } else if raw_rec.can_be_omitted_by_numstat {
            continue;
        } else {
            return Err(raw_numstat_parse_error(&format!(
                "unmatched --raw {:?} record for `{}`",
                raw_rec.status,
                String::from_utf8_lossy(expected_path)
            )));
        }
    }

    if let Some(extra) = stats.next() {
        return Err(raw_numstat_parse_error(&format!(
            "unexpected trailing --numstat entry for `{}`",
            extra.display_path
        )));
    }

    Ok(RawNumstatOutcome::Summary(out))
}

/// Loads raw filesystem data for a single untracked repository path without touching `.git/index`
/// or `.git/objects`, enabling concurrent I/O prior to sequential diff-budget accounting.
///
/// Returns `Ok(None)` if the path disappeared concurrently or resolves to a directory.
///
/// # Errors
///
/// Returns [`VcsError::ProcessIo`] if reading filesystem metadata, symlink targets, or file bytes fails.
pub(crate) async fn load_untracked_file(
    abs_ws: &Path,
    raw_rel_path: &[u8],
    max_file_bytes: usize,
) -> Result<Option<UntrackedFilePayload>, VcsError> {
    let rel_path = bytes_to_pathbuf(raw_rel_path);
    let full_path = abs_ws.join(&rel_path);
    let display_path = String::from_utf8_lossy(raw_rel_path).into_owned();

    let meta = match fs::symlink_metadata(&full_path).await {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(VcsError::ProcessIo {
                program: "fs::symlink_metadata".to_owned(),
                source,
            });
        }
    };

    if meta.file_type().is_symlink() {
        let target = match fs::read_link(&full_path).await {
            Ok(target) => target,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(VcsError::ProcessIo {
                    program: "fs::read_link".to_owned(),
                    source,
                });
            }
        };
        return Ok(Some(UntrackedFilePayload::Bytes {
            display_path,
            bytes: path_as_bytes(&target),
        }));
    }

    if !meta.is_file() {
        return Ok(None);
    }

    let max_file_u64 = u64::try_from(max_file_bytes).unwrap_or(u64::MAX);
    if meta.len() > max_file_u64 {
        let is_binary = sniff_file_is_binary(&full_path).await?;
        return Ok(Some(UntrackedFilePayload::Oversized {
            display_path,
            is_binary,
        }));
    }

    let bytes = match fs::read(&full_path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(VcsError::ProcessIo {
                program: "fs::read".to_owned(),
                source,
            });
        }
    };

    Ok(Some(UntrackedFilePayload::Bytes {
        display_path,
        bytes,
    }))
}

/// Converts a preloaded [`UntrackedFilePayload`] into a full [`SynthesizedUntracked`] diff entry
/// within `remaining_total_bytes` and `budget`.
pub(crate) fn synthesize_untracked_payload(
    payload: UntrackedFilePayload,
    remaining_total_bytes: usize,
    budget: DiffBudget,
) -> SynthesizedUntracked {
    match payload {
        UntrackedFilePayload::Oversized {
            display_path,
            is_binary,
        } => SynthesizedUntracked {
            file: FileDiff {
                status: DiffFileStatus::Added,
                old_path: None,
                new_path: Some(display_path),
                additions: 0,
                deletions: 0,
                is_binary,
                is_truncated: !is_binary,
                hunks: Vec::new(),
            },
            hunk_bytes: 0,
        },
        UntrackedFilePayload::Bytes {
            display_path,
            bytes,
        } => {
            let is_binary = is_binary_bytes(&bytes);
            if is_binary || bytes.is_empty() {
                return SynthesizedUntracked {
                    file: FileDiff {
                        status: DiffFileStatus::Added,
                        old_path: None,
                        new_path: Some(display_path),
                        additions: 0,
                        deletions: 0,
                        is_binary,
                        is_truncated: false,
                        hunks: Vec::new(),
                    },
                    hunk_bytes: 0,
                };
            }
            build_added_text_file_diff(display_path, &bytes, remaining_total_bytes, budget)
        }
    }
}

/// Summarizes a preloaded [`UntrackedFilePayload`] into a hunk-free [`FileDiff`] without
/// allocating per-line strings or computing hunk fingerprints.
pub(crate) fn summarize_untracked_payload(payload: UntrackedFilePayload) -> FileDiff {
    match payload {
        UntrackedFilePayload::Oversized {
            display_path,
            is_binary,
        } => FileDiff {
            status: DiffFileStatus::Added,
            old_path: None,
            new_path: Some(display_path),
            additions: 0,
            deletions: 0,
            is_binary,
            is_truncated: !is_binary,
            hunks: Vec::new(),
        },
        UntrackedFilePayload::Bytes {
            display_path,
            bytes,
        } => {
            let is_binary = is_binary_bytes(&bytes);
            let additions = if is_binary || bytes.is_empty() {
                0
            } else {
                u32::try_from(iter_raw_lines(&bytes).count()).unwrap_or(u32::MAX)
            };
            FileDiff {
                status: DiffFileStatus::Added,
                old_path: None,
                new_path: Some(display_path),
                additions,
                deletions: 0,
                is_binary,
                is_truncated: false,
                hunks: Vec::new(),
            }
        }
    }
}

fn build_added_text_file_diff(
    display_path: String,
    bytes: &[u8],
    remaining_total_bytes: usize,
    budget: DiffBudget,
) -> SynthesizedUntracked {
    let mut lines = Vec::new();
    let mut additions: u32 = 0;
    let mut file_bytes: usize = ESTIMATED_JSON_BYTES_PER_HUNK;
    let mut truncated = file_bytes > budget.file_bytes || file_bytes > remaining_total_bytes;

    for raw_line in iter_raw_lines(bytes) {
        additions = additions.saturating_add(1);
        let stripped = strip_trailing_cr(raw_line);
        if truncated {
            continue;
        }
        let content = String::from_utf8_lossy(stripped).into_owned();
        let line_cost =
            ESTIMATED_JSON_BYTES_PER_LINE.saturating_add(estimated_json_str_bytes(&content));
        file_bytes = file_bytes.saturating_add(line_cost);
        if file_bytes > budget.file_bytes || file_bytes > remaining_total_bytes {
            truncated = true;
            lines.clear();
            continue;
        }
        lines.push(DiffLine {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(additions),
            content,
        });
    }

    if truncated {
        return SynthesizedUntracked {
            file: FileDiff {
                status: DiffFileStatus::Added,
                old_path: None,
                new_path: Some(display_path),
                additions,
                deletions: 0,
                is_binary: false,
                is_truncated: true,
                hunks: Vec::new(),
            },
            hunk_bytes: 0,
        };
    }

    let header = if additions == 1 {
        "@@ -0,0 +1 @@".to_owned()
    } else {
        format!("@@ -0,0 +1,{additions} @@")
    };
    let hunk_fingerprint = compute_hunk_fingerprint(&lines);

    SynthesizedUntracked {
        file: FileDiff {
            status: DiffFileStatus::Added,
            old_path: None,
            new_path: Some(display_path),
            additions,
            deletions: 0,
            is_binary: false,
            is_truncated: false,
            hunks: vec![DiffHunk {
                header,
                old_start: 0,
                old_count: 0,
                new_start: 1,
                new_count: additions,
                hunk_fingerprint,
                lines,
            }],
        },
        hunk_bytes: file_bytes,
    }
}

/// Counts text lines (or detects binary) for an untracked file without retaining line content,
/// used by [`crate::WorkspaceVcs::snapshot_facts`].
pub(crate) async fn count_untracked_file_lines(
    abs_ws: &Path,
    raw_rel_path: &[u8],
) -> Result<Option<u32>, VcsError> {
    let rel_path = bytes_to_pathbuf(raw_rel_path);
    let full_path = abs_ws.join(&rel_path);
    let meta = match fs::symlink_metadata(&full_path).await {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(VcsError::ProcessIo {
                program: "fs::symlink_metadata".to_owned(),
                source,
            });
        }
    };

    if meta.file_type().is_symlink() {
        let target = match fs::read_link(&full_path).await {
            Ok(target) => target,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(VcsError::ProcessIo {
                    program: "fs::read_link".to_owned(),
                    source,
                });
            }
        };
        let target_bytes = path_as_bytes(&target);
        let count = iter_raw_lines(&target_bytes).count();
        return Ok(Some(u32::try_from(count).unwrap_or(u32::MAX)));
    }
    if !meta.is_file() {
        return Ok(None);
    }

    let max_u64 = u64::try_from(MAX_FILE_DIFF_BYTES).unwrap_or(u64::MAX);
    if meta.len() > max_u64 {
        // Skip full-file scan for huge untracked files to keep snapshot_facts bounded.
        return Ok(Some(0));
    }

    let bytes = match fs::read(&full_path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(VcsError::ProcessIo {
                program: "fs::read".to_owned(),
                source,
            });
        }
    };

    if bytes.is_empty() || is_binary_bytes(&bytes) {
        return Ok(Some(0));
    }
    let count = iter_raw_lines(&bytes).count();
    Ok(Some(u32::try_from(count).unwrap_or(u32::MAX)))
}

/// Parses `git diff --numstat -z -M` output into per-file line count records.
///
/// # Errors
///
/// Returns [`VcsError::ParseOutput`] if any record violates Git's `<add>\t<del>\t<path>\0` or
/// rename `<add>\t<del>\t\0<old>\0<new>\0` contract.
pub(crate) fn parse_numstat_z(raw: &[u8]) -> Result<Vec<NumstatEntry>, VcsError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    let mut records = raw.split(|&byte| byte == 0);
    parse_numstat_records(&mut records, "diff --numstat -z -M")
}

fn parse_numstat_records<'a>(
    records: &mut impl Iterator<Item = &'a [u8]>,
    command: &'static str,
) -> Result<Vec<NumstatEntry>, VcsError> {
    let parse_err = |reason: &str| VcsError::ParseOutput {
        command,
        reason: reason.to_owned(),
    };
    let mut entries = Vec::new();

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(3, |&byte| byte == b'\t');
        let Some(add_raw) = fields.next() else {
            return Err(parse_err("missing additions column"));
        };
        let Some(del_raw) = fields.next() else {
            return Err(parse_err("missing deletions column"));
        };
        let Some(path_raw) = fields.next() else {
            return Err(parse_err("missing path column"));
        };

        let (additions, deletions, is_binary) = if add_raw == b"-" && del_raw == b"-" {
            (0, 0, true)
        } else {
            let add =
                parse_u32_ascii(add_raw).ok_or_else(|| parse_err("invalid additions integer"))?;
            let del =
                parse_u32_ascii(del_raw).ok_or_else(|| parse_err("invalid deletions integer"))?;
            (add, del, false)
        };

        // Under `-z -M`, rename/copy records leave the third tab field empty and emit two
        // subsequent NUL-terminated paths: `old_path` followed by `new_path`.
        let effective_path = if path_raw.is_empty() {
            let Some(old_path) = records.next() else {
                return Err(parse_err("rename record missing old path"));
            };
            let Some(new_path) = records.next() else {
                return Err(parse_err("rename record missing new path"));
            };
            if old_path.is_empty() || new_path.is_empty() {
                return Err(parse_err("rename record had empty path"));
            }
            new_path
        } else {
            path_raw
        };

        entries.push(NumstatEntry {
            additions,
            deletions,
            is_binary,
            raw_path: effective_path.to_vec(),
            display_path: String::from_utf8_lossy(effective_path).into_owned(),
        });
    }

    Ok(entries)
}

/// Formats a concise Git-style diff stat summary string.
#[must_use]
pub(crate) fn format_diff_stat(files_changed: usize, additions: u32, deletions: u32) -> String {
    if files_changed == 0 {
        return "0 files changed".to_owned();
    }

    let file_word = if files_changed == 1 { "file" } else { "files" };
    let mut out = format!("{files_changed} {file_word} changed");
    if additions > 0 {
        let word = if additions == 1 {
            "insertion(+)"
        } else {
            "insertions(+)"
        };
        let _ = write!(out, ", {additions} {word}");
    }
    if deletions > 0 {
        let word = if deletions == 1 {
            "deletion(-)"
        } else {
            "deletions(-)"
        };
        let _ = write!(out, ", {deletions} {word}");
    }
    out
}

fn raw_numstat_parse_error(reason: &str) -> VcsError {
    VcsError::ParseOutput {
        command: "diff --raw --numstat -z -M",
        reason: reason.to_owned(),
    }
}

async fn sniff_file_is_binary(path: &Path) -> Result<bool, VcsError> {
    let mut file = match fs::File::open(path).await {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(VcsError::ProcessIo {
                program: "fs::File::open".to_owned(),
                source,
            });
        }
    };
    let mut buf = vec![0u8; BINARY_SNIFF_BYTES];
    let n = file
        .read(&mut buf)
        .await
        .map_err(|source| VcsError::ProcessIo {
            program: "fs::File::read".to_owned(),
            source,
        })?;
    Ok(buf[..n].contains(&0))
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    let prefix_len = bytes.len().min(BINARY_SNIFF_BYTES);
    bytes[..prefix_len].contains(&0)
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

fn path_as_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

struct FileBuilder {
    header_old_raw: Vec<u8>,
    header_new_raw: Vec<u8>,
    old_path_raw: Option<Vec<u8>>,
    new_path_raw: Option<Vec<u8>>,
    status: DiffFileStatus,
    is_binary: bool,
    is_truncated: bool,
    saw_any_hunk: bool,
    additions: u32,
    deletions: u32,
    file_hunk_bytes: usize,
    hunks: Vec<DiffHunk>,
    current_hunk: Option<HunkBuilder>,
}

struct HunkBuilder {
    header: String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    next_old_line: u32,
    next_new_line: u32,
    old_remaining: u32,
    new_remaining: u32,
    lines: Vec<DiffLine>,
}

impl HunkBuilder {
    fn is_incomplete(&self) -> bool {
        self.old_remaining > 0 || self.new_remaining > 0
    }

    fn into_diff_hunk(self) -> DiffHunk {
        let hunk_fingerprint = compute_hunk_fingerprint(&self.lines);
        DiffHunk {
            header: self.header,
            old_start: self.old_start,
            old_count: self.old_count,
            new_start: self.new_start,
            new_count: self.new_count,
            hunk_fingerprint,
            lines: self.lines,
        }
    }
}

impl FileBuilder {
    fn new(header_old_raw: Vec<u8>, header_new_raw: Vec<u8>) -> Self {
        Self {
            header_old_raw,
            header_new_raw,
            old_path_raw: None,
            new_path_raw: None,
            status: DiffFileStatus::Modified,
            is_binary: false,
            is_truncated: false,
            saw_any_hunk: false,
            additions: 0,
            deletions: 0,
            file_hunk_bytes: 0,
            hunks: Vec::new(),
            current_hunk: None,
        }
    }

    fn set_non_rename_status(&mut self, next: DiffFileStatus) {
        if self.status != DiffFileStatus::Renamed {
            self.status = next;
        }
    }

    fn has_incomplete_hunk(&self) -> bool {
        self.current_hunk
            .as_ref()
            .is_some_and(HunkBuilder::is_incomplete)
    }

    fn flush_current_hunk(&mut self) {
        if let Some(hunk) = self.current_hunk.take()
            && !self.is_truncated
        {
            self.hunks.push(hunk.into_diff_hunk());
        }
    }

    fn mark_truncated(&mut self, total_hunk_bytes: &mut usize) {
        if !self.is_truncated {
            // Refund bytes cleared from this file so a single huge generated file does not starve
            // subsequent small source files in the same diff.
            *total_hunk_bytes = total_hunk_bytes.saturating_sub(self.file_hunk_bytes);
            self.file_hunk_bytes = 0;
            self.hunks.clear();
            if let Some(hunk) = self.current_hunk.as_mut() {
                hunk.lines.clear();
            }
            self.is_truncated = true;
        }
    }

    fn start_hunk(&mut self, hunk: HunkBuilder, total_hunk_bytes: &mut usize, budget: DiffBudget) {
        self.flush_current_hunk();
        self.saw_any_hunk = true;
        if !self.is_truncated {
            let header_cost = ESTIMATED_JSON_BYTES_PER_HUNK
                .saturating_add(estimated_json_str_bytes(&hunk.header));
            if self.file_hunk_bytes.saturating_add(header_cost) > budget.file_bytes
                || total_hunk_bytes.saturating_add(header_cost) > budget.total_bytes
            {
                self.mark_truncated(total_hunk_bytes);
            } else {
                self.file_hunk_bytes = self.file_hunk_bytes.saturating_add(header_cost);
                *total_hunk_bytes = total_hunk_bytes.saturating_add(header_cost);
            }
        }
        self.current_hunk = Some(hunk);
    }

    fn consume_hunk_line(
        &mut self,
        raw_line: &[u8],
        total_hunk_bytes: &mut usize,
        budget: DiffBudget,
    ) {
        if raw_line.starts_with(b"\\ ") {
            return;
        }

        let Some(hunk) = self.current_hunk.as_mut() else {
            return;
        };

        let (kind, payload) = match raw_line.first().copied() {
            Some(b' ') => (DiffLineKind::Context, &raw_line[1..]),
            Some(b'+') => (DiffLineKind::Added, &raw_line[1..]),
            Some(b'-') => (DiffLineKind::Deleted, &raw_line[1..]),
            None | Some(_) => (DiffLineKind::Context, raw_line),
        };

        let (old_line, new_line) = match kind {
            DiffLineKind::Context => {
                let old_no = hunk.next_old_line;
                let new_no = hunk.next_new_line;
                hunk.next_old_line = hunk.next_old_line.saturating_add(1);
                hunk.next_new_line = hunk.next_new_line.saturating_add(1);
                hunk.old_remaining = hunk.old_remaining.saturating_sub(1);
                hunk.new_remaining = hunk.new_remaining.saturating_sub(1);
                (Some(old_no), Some(new_no))
            }
            DiffLineKind::Added => {
                self.additions = self.additions.saturating_add(1);
                let new_no = hunk.next_new_line;
                hunk.next_new_line = hunk.next_new_line.saturating_add(1);
                hunk.new_remaining = hunk.new_remaining.saturating_sub(1);
                (None, Some(new_no))
            }
            DiffLineKind::Deleted => {
                self.deletions = self.deletions.saturating_add(1);
                let old_no = hunk.next_old_line;
                hunk.next_old_line = hunk.next_old_line.saturating_add(1);
                hunk.old_remaining = hunk.old_remaining.saturating_sub(1);
                (Some(old_no), None)
            }
            _ => (None, None),
        };

        if !self.is_truncated {
            let content = String::from_utf8_lossy(strip_trailing_cr(payload)).into_owned();
            let line_cost =
                ESTIMATED_JSON_BYTES_PER_LINE.saturating_add(estimated_json_str_bytes(&content));
            if self.file_hunk_bytes.saturating_add(line_cost) > budget.file_bytes
                || total_hunk_bytes.saturating_add(line_cost) > budget.total_bytes
            {
                self.mark_truncated(total_hunk_bytes);
            } else {
                self.file_hunk_bytes = self.file_hunk_bytes.saturating_add(line_cost);
                *total_hunk_bytes = total_hunk_bytes.saturating_add(line_cost);
                if let Some(hunk) = self.current_hunk.as_mut() {
                    hunk.lines.push(DiffLine {
                        kind,
                        old_line,
                        new_line,
                        content,
                    });
                }
            }
        }

        if self
            .current_hunk
            .as_ref()
            .is_some_and(|h| !h.is_incomplete())
        {
            self.flush_current_hunk();
        }
    }

    fn consume_metadata_line(&mut self, line: &[u8]) {
        if line.starts_with(b"new file mode ") {
            self.set_non_rename_status(DiffFileStatus::Added);
        } else if line.starts_with(b"deleted file mode ") {
            self.set_non_rename_status(DiffFileStatus::Deleted);
        } else if let Some(rest) = line.strip_prefix(b"rename from ") {
            self.status = DiffFileStatus::Renamed;
            self.old_path_raw = Some(unquote_git_path(rest));
        } else if let Some(rest) = line.strip_prefix(b"rename to ") {
            self.status = DiffFileStatus::Renamed;
            self.new_path_raw = Some(unquote_git_path(rest));
        } else if let Some(rest) = line.strip_prefix(b"--- ") {
            // Git appends a trailing `\t` after `---`/`+++` paths containing spaces.
            let cleaned = rest.strip_suffix(b"\t").unwrap_or(rest);
            if cleaned == b"/dev/null" {
                self.set_non_rename_status(DiffFileStatus::Added);
                self.old_path_raw = None;
            } else {
                let unquoted = unquote_git_path(cleaned);
                self.old_path_raw = Some(strip_path_prefix(&unquoted, b"a/"));
            }
        } else if let Some(rest) = line.strip_prefix(b"+++ ") {
            let cleaned = rest.strip_suffix(b"\t").unwrap_or(rest);
            if cleaned == b"/dev/null" {
                self.set_non_rename_status(DiffFileStatus::Deleted);
                self.new_path_raw = None;
            } else {
                let unquoted = unquote_git_path(cleaned);
                self.new_path_raw = Some(strip_path_prefix(&unquoted, b"b/"));
            }
        } else if line.starts_with(b"Binary files ") || line == b"GIT binary patch" {
            self.is_binary = true;
        }
    }

    fn into_file_diff(mut self) -> (FileDiff, Option<Vec<u8>>) {
        self.flush_current_hunk();

        let status = self.status;

        let old_raw = match status {
            DiffFileStatus::Added => None,
            _ => Some(self.old_path_raw.unwrap_or(self.header_old_raw)),
        };
        let new_raw = match status {
            DiffFileStatus::Deleted => None,
            _ => Some(self.new_path_raw.unwrap_or(self.header_new_raw)),
        };

        let old_path = old_raw
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned());
        let new_path = new_raw
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned());

        let hunks = if self.is_binary || self.is_truncated {
            Vec::new()
        } else {
            self.hunks
        };

        (
            FileDiff {
                status,
                old_path,
                new_path,
                additions: self.additions,
                deletions: self.deletions,
                is_binary: self.is_binary,
                is_truncated: self.is_truncated,
                hunks,
            },
            new_raw,
        )
    }
}

fn finish_file_builder(builder: FileBuilder, out: &mut ParsedGitDiff, budget: DiffBudget) {
    let (file, new_raw) = builder.into_file_diff();
    if let Some(raw_path) = new_raw {
        out.seen_new_raw_paths.insert(raw_path);
    }
    out.total_additions = out.total_additions.saturating_add(file.additions);
    out.total_deletions = out.total_deletions.saturating_add(file.deletions);
    if file.is_truncated {
        out.is_truncated = true;
    }
    if out.files.len() < budget.files {
        out.files.push(file);
    } else {
        out.is_truncated = true;
    }
}

/// Parses the `<a_path> <b_path>` suffix of a `diff --git ` header line.
fn parse_diff_git_header(rest: &[u8]) -> Result<(Vec<u8>, Vec<u8>), VcsError> {
    if rest.is_empty() {
        return Err(VcsError::ParseOutput {
            command: "diff",
            reason: "empty `diff --git` header".to_owned(),
        });
    }

    // Quoted first token: `"a/..." <second>`.
    if rest.starts_with(b"\"") {
        let end = find_closing_quote(rest).ok_or_else(|| VcsError::ParseOutput {
            command: "diff",
            reason: "unterminated quoted path in `diff --git` header".to_owned(),
        })?;
        let first = unquote_git_path(&rest[..=end]);
        let after = rest
            .get(end + 1..)
            .and_then(|s| s.strip_prefix(b" "))
            .ok_or_else(|| VcsError::ParseOutput {
                command: "diff",
                reason: "missing destination path in `diff --git` header".to_owned(),
            })?;
        let second = unquote_git_path(after);
        return Ok((
            strip_path_prefix(&first, b"a/"),
            strip_path_prefix(&second, b"b/"),
        ));
    }

    // Exact-match fast path handles unquoted non-renamed paths with arbitrary spaces or even
    // embedded `" b/"` substrings (`"a/" + p + " b/" + p`).
    if rest.len() >= 5 && (rest.len() - 5).is_multiple_of(2) {
        let p_len = (rest.len() - 5) / 2;
        if rest.starts_with(b"a/")
            && &rest[2 + p_len..2 + p_len + 3] == b" b/"
            && rest[2..2 + p_len] == rest[5 + p_len..]
        {
            let path = rest[2..2 + p_len].to_vec();
            return Ok((path.clone(), path));
        }
    }

    // Unquoted first token followed by quoted second token (`a/... "b/..."`).
    if let Some(pos) = find_subslice(rest, b" \"b/") {
        let second = unquote_git_path(&rest[pos + 1..]);
        return Ok((
            strip_path_prefix(&rest[..pos], b"a/"),
            strip_path_prefix(&second, b"b/"),
        ));
    }

    // Fallback for unquoted renamed files (subsequent `rename from` / `rename to` lines also
    // supply the exact authoritative paths).
    if let Some(pos) = find_subslice(rest, b" b/") {
        return Ok((
            strip_path_prefix(&rest[..pos], b"a/"),
            strip_path_prefix(&rest[pos + 1..], b"b/"),
        ));
    }

    Err(VcsError::ParseOutput {
        command: "diff",
        reason: format!(
            "malformed `diff --git` header: {:?}",
            String::from_utf8_lossy(rest)
        ),
    })
}

fn strip_path_prefix(path: &[u8], prefix: &[u8]) -> Vec<u8> {
    path.strip_prefix(prefix).unwrap_or(path).to_vec()
}

fn find_closing_quote(bytes: &[u8]) -> Option<usize> {
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Decodes a Git C-quoted path (when surrounded by `"`...`"`) back into raw path bytes.
fn unquote_git_path(raw: &[u8]) -> Vec<u8> {
    let Some(inner) = raw.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")) else {
        return raw.to_vec();
    };

    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&esc) = inner.get(i) else {
            out.push(b'\\');
            break;
        };
        match esc {
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'f' => {
                out.push(0x0c);
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'v' => {
                out.push(0x0b);
                i += 1;
            }
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'0'..=b'7' => {
                let mut val: u16 = u16::from(esc - b'0');
                let mut consumed = 1;
                while consumed < 3 {
                    if let Some(&next) = inner.get(i + consumed)
                        && (b'0'..=b'7').contains(&next)
                    {
                        val = val * 8 + u16::from(next - b'0');
                        consumed += 1;
                    } else {
                        break;
                    }
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "Git octal escapes encode single raw bytes (0..=255) modulo 256"
                )]
                out.push(val as u8);
                i += consumed;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

/// Parses a unified diff hunk header (`@@ -old_start[,old_count] +new_start[,new_count] @@...`).
fn parse_hunk_header(line: &[u8]) -> Result<HunkBuilder, VcsError> {
    let header = String::from_utf8_lossy(line).into_owned();
    let Some(after_open) = line.strip_prefix(b"@@ ") else {
        return Err(VcsError::ParseOutput {
            command: "diff",
            reason: format!("malformed hunk header: {header:?}"),
        });
    };
    let Some(close_pos) = find_subslice(after_open, b" @@") else {
        return Err(VcsError::ParseOutput {
            command: "diff",
            reason: format!("missing closing `@@` in hunk header: {header:?}"),
        });
    };
    let range_part = &after_open[..close_pos];
    let mut parts = range_part.split(|&b| b == b' ');
    let Some(old_spec) = parts.next().and_then(|s| s.strip_prefix(b"-")) else {
        return Err(VcsError::ParseOutput {
            command: "diff",
            reason: format!("missing old range in hunk header: {header:?}"),
        });
    };
    let Some(new_spec) = parts.next().and_then(|s| s.strip_prefix(b"+")) else {
        return Err(VcsError::ParseOutput {
            command: "diff",
            reason: format!("missing new range in hunk header: {header:?}"),
        });
    };

    let (old_start, old_count) = parse_range_spec(old_spec, &header)?;
    let (new_start, new_count) = parse_range_spec(new_spec, &header)?;

    Ok(HunkBuilder {
        header,
        old_start,
        old_count,
        new_start,
        new_count,
        next_old_line: old_start,
        next_new_line: new_start,
        old_remaining: old_count,
        new_remaining: new_count,
        lines: Vec::new(),
    })
}

fn parse_range_spec(spec: &[u8], header: &str) -> Result<(u32, u32), VcsError> {
    if let Some(comma) = spec.iter().position(|&b| b == b',') {
        let start = parse_u32_ascii(&spec[..comma]).ok_or_else(|| VcsError::ParseOutput {
            command: "diff",
            reason: format!("invalid hunk start line in {header:?}"),
        })?;
        let count = parse_u32_ascii(&spec[comma + 1..]).ok_or_else(|| VcsError::ParseOutput {
            command: "diff",
            reason: format!("invalid hunk line count in {header:?}"),
        })?;
        Ok((start, count))
    } else {
        let start = parse_u32_ascii(spec).ok_or_else(|| VcsError::ParseOutput {
            command: "diff",
            reason: format!("invalid hunk single-line range in {header:?}"),
        })?;
        // Per unified diff specification, omitting `,count` implies a count of 1.
        Ok((start, 1))
    }
}

fn parse_u32_ascii(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(bytes).ok()?;
    text.parse::<u32>().ok()
}

/// Pure safe-Rust FIPS 180-4 SHA-256 incremental hasher (avoids adding an external crypto crate
/// solely for deterministic content fingerprinting).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len_bytes: u64,
}

impl Sha256 {
    const fn new() -> Self {
        Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len_bytes: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_len_bytes = self
            .total_len_bytes
            .wrapping_add(u64::try_from(input.len()).unwrap_or(u64::MAX));

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }

        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }

        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut digest = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    #[expect(
        clippy::many_single_char_names,
        reason = "Matches FIPS 180-4 SHA-256 working variables a..=h"
    )]
    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            schedule[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = schedule[i - 15].rotate_right(7)
                ^ schedule[i - 15].rotate_right(18)
                ^ (schedule[i - 15] >> 3);
            let s1 = schedule[i - 2].rotate_right(17)
                ^ schedule[i - 2].rotate_right(19)
                ^ (schedule[i - 2] >> 10);
            schedule[i] = schedule[i - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(schedule[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(input: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(input);
        let digest = h.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            let _ = write!(hex, "{b:02x}");
        }
        hex
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Verify incremental multi-chunk update matches single-shot update.
        let payload = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        let mut inc = Sha256::new();
        for chunk in payload.chunks(7) {
            inc.update(chunk);
        }
        let mut hex = String::with_capacity(64);
        for b in inc.finalize() {
            let _ = write!(hex, "{b:02x}");
        }
        assert_eq!(
            hex,
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
    }

    #[test]
    fn hunk_fingerprint_is_invariant_to_line_shifts_and_sensitive_to_edits() {
        let base_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(10),
                new_line: Some(10),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(11),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(11),
                content: "    new();".to_owned(),
            },
        ];
        let shifted_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(110),
                new_line: Some(115),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(111),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(116),
                content: "    new();".to_owned(),
            },
        ];
        let modified_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(10),
                new_line: Some(10),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(11),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(11),
                content: "    newer();".to_owned(),
            },
        ];

        let fp1 = compute_hunk_fingerprint(&base_lines);
        let fp2 = compute_hunk_fingerprint(&shifted_lines);
        let fp3 = compute_hunk_fingerprint(&modified_lines);

        assert!(fp1.starts_with("v1:"));
        assert_eq!(fp1.len(), 3 + 32);
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp3);
    }

    #[test]
    fn parses_modified_added_deleted_renamed_binary_and_no_newline_diffs() {
        let patch = concat!(
            "diff --git a/with space.txt b/with space.txt\n",
            "index 7898192..c1827f0 100644\n",
            "--- a/with space.txt\t\n",
            "+++ b/with space.txt\t\n",
            "@@ -1 +1,2 @@\n",
            "-old line\n",
            "\\ No newline at end of file\n",
            "+new line\n",
            "+diff --git a/fake b/fake\n",
            "diff --git a/old name.rs b/new name.rs\n",
            "similarity index 100%\n",
            "rename from old name.rs\n",
            "rename to new name.rs\n",
            "diff --git a/empty.txt b/empty.txt\n",
            "new file mode 100644\n",
            "index 0000000..e69de29\n",
            "diff --git a/removed.rs b/removed.rs\n",
            "deleted file mode 100644\n",
            "index 1111111..0000000\n",
            "--- a/removed.rs\n",
            "+++ /dev/null\n",
            "@@ -1,2 +0,0 @@\n",
            "-bye1\n",
            "-bye2\n",
            "diff --git a/logo.png b/logo.png\n",
            "new file mode 100644\n",
            "index 0000000..2222222\n",
            "Binary files /dev/null and b/logo.png differ\n",
        );

        let parsed = parse_unified_diff(patch.as_bytes(), DiffBudget::default()).unwrap();
        assert!(!parsed.is_truncated);
        assert_eq!(parsed.files.len(), 5);
        assert_eq!(parsed.total_additions, 2);
        assert_eq!(parsed.total_deletions, 3);

        // 1. Modified file with spaces and literal `diff --git` inside hunk content.
        let f0 = &parsed.files[0];
        assert_eq!(f0.status, DiffFileStatus::Modified);
        assert_eq!(f0.old_path.as_deref(), Some("with space.txt"));
        assert_eq!(f0.new_path.as_deref(), Some("with space.txt"));
        assert_eq!(f0.additions, 2);
        assert_eq!(f0.deletions, 1);
        assert_eq!(f0.hunks.len(), 1);
        assert_eq!(f0.hunks[0].old_start, 1);
        assert_eq!(f0.hunks[0].old_count, 1);
        assert_eq!(f0.hunks[0].new_start, 1);
        assert_eq!(f0.hunks[0].new_count, 2);
        assert_eq!(f0.hunks[0].lines.len(), 3);
        assert_eq!(f0.hunks[0].lines[2].content, "diff --git a/fake b/fake");
        assert_eq!(f0.hunks[0].lines[2].new_line, Some(2));

        // 2. Pure 100% rename.
        let f1 = &parsed.files[1];
        assert_eq!(f1.status, DiffFileStatus::Renamed);
        assert_eq!(f1.old_path.as_deref(), Some("old name.rs"));
        assert_eq!(f1.new_path.as_deref(), Some("new name.rs"));
        assert!(f1.hunks.is_empty());

        // 3. Empty newly added file.
        let f2 = &parsed.files[2];
        assert_eq!(f2.status, DiffFileStatus::Added);
        assert_eq!(f2.old_path, None);
        assert_eq!(f2.new_path.as_deref(), Some("empty.txt"));
        assert!(f2.hunks.is_empty());

        // 4. Deleted file.
        let f3 = &parsed.files[3];
        assert_eq!(f3.status, DiffFileStatus::Deleted);
        assert_eq!(f3.old_path.as_deref(), Some("removed.rs"));
        assert_eq!(f3.new_path, None);
        assert_eq!(f3.deletions, 2);

        // 5. Binary added file.
        let f4 = &parsed.files[4];
        assert_eq!(f4.status, DiffFileStatus::Added);
        assert_eq!(f4.new_path.as_deref(), Some("logo.png"));
        assert!(f4.is_binary);
        assert!(f4.hunks.is_empty());
    }

    #[test]
    fn handles_non_utf8_and_c_quoted_paths_and_content_lossily() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"diff --git \"a/dir/tab\\tquote\\\".txt\" \"b/dir/tab\\tquote\\\".txt\"\n",
        );
        raw.extend_from_slice(b"--- \"a/dir/tab\\tquote\\\".txt\"\n");
        raw.extend_from_slice(b"+++ \"b/dir/tab\\tquote\\\".txt\"\n");
        raw.extend_from_slice(b"@@ -1 +1 @@\n");
        raw.extend_from_slice(b"-latin1 \xff\n");
        raw.extend_from_slice(b"+latin1 \xfe\n");

        let parsed = parse_unified_diff(&raw, DiffBudget::default()).unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(
            parsed.files[0].new_path.as_deref(),
            Some("dir/tab\tquote\".txt")
        );
        assert_eq!(parsed.files[0].hunks[0].lines[0].content, "latin1 \u{fffd}");
        assert_eq!(parsed.files[0].hunks[0].lines[1].content, "latin1 \u{fffd}");
    }

    #[test]
    fn per_file_truncation_preserves_counts_and_does_not_starve_later_files() {
        let huge_line = "x".repeat(80);
        let patch = format!(
            "diff --git a/big.lock b/big.lock\n\
             --- a/big.lock\n\
             +++ b/big.lock\n\
             @@ -0,0 +1,3 @@\n\
             +{huge_line}\n\
             +{huge_line}\n\
             +{huge_line}\n\
             diff --git a/small.rs b/small.rs\n\
             --- a/small.rs\n\
             +++ b/small.rs\n\
             @@ -1 +1 @@\n\
             -a\n\
             +b\n"
        );
        let budget = DiffBudget {
            file_bytes: 500,
            total_bytes: 900,
            files: 10,
        };
        let parsed = parse_unified_diff(patch.as_bytes(), budget).unwrap();
        assert!(parsed.is_truncated);
        assert_eq!(parsed.files.len(), 2);

        // Big file is truncated with exact addition count preserved.
        assert!(parsed.files[0].is_truncated);
        assert!(parsed.files[0].hunks.is_empty());
        assert_eq!(parsed.files[0].additions, 3);

        // Subsequent small file still renders completely because big.lock's cleared bytes were refunded.
        assert!(!parsed.files[1].is_truncated);
        assert_eq!(parsed.files[1].hunks.len(), 1);
        assert_eq!(parsed.files[1].additions, 1);
        assert_eq!(parsed.files[1].deletions, 1);
    }

    #[test]
    fn blank_line_flood_and_aggregate_budget_truncate_well_below_frame_limit() {
        // 400,000 blank lines (400 KB raw) previously charged 0 bytes and exploded to >19 MB JSON.
        let blanks = vec![b'\n'; 400_000];
        let synth = build_added_text_file_diff(
            "blanks.txt".to_owned(),
            &blanks,
            MAX_TOTAL_DIFF_BYTES,
            DiffBudget::default(),
        );
        assert!(synth.file.is_truncated);
        assert!(synth.file.hunks.is_empty());
        assert_eq!(synth.file.additions, 400_000);
        assert_eq!(synth.hunk_bytes, 0);

        // Also test short-line unified diff hitting aggregate budget across multiple files.
        let mut patch = String::new();
        for idx in 0..4 {
            let _ = write!(
                patch,
                "diff --git a/f{idx}.txt b/f{idx}.txt\n\
                 --- /dev/null\n\
                 +++ b/f{idx}.txt\n\
                 @@ -0,0 +1,5 @@\n\
                 +\n+\n+\n+\n+\n"
            );
        }
        // Each file costs ~160 + 5*64 = 480 estimated bytes; total budget 1000 fits 2 files,
        // truncates the remaining 2 files.
        let budget = DiffBudget {
            file_bytes: 1_000,
            total_bytes: 1_000,
            files: 10,
        };
        let parsed = parse_unified_diff(patch.as_bytes(), budget).unwrap();
        assert!(parsed.is_truncated);
        assert_eq!(parsed.files.len(), 4);
        assert!(!parsed.files[0].is_truncated);
        assert!(!parsed.files[1].is_truncated);
        assert!(parsed.files[2].is_truncated);
        assert!(parsed.files[3].is_truncated);
        assert_eq!(parsed.total_additions, 20);
    }

    #[test]
    fn parses_numstat_z_including_renames_and_binaries() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"12\t3\tsrc/lib.rs\0");
        raw.extend_from_slice(b"-\t-\tassets/logo.png\0");
        raw.extend_from_slice(b"1\t0\t\0old name.rs\0new name.rs\0");

        let entries = parse_numstat_z(&raw).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].additions, 12);
        assert_eq!(entries[0].deletions, 3);
        assert!(!entries[0].is_binary);
        assert_eq!(entries[0].display_path, "src/lib.rs");

        assert!(entries[1].is_binary);
        assert_eq!(entries[1].display_path, "assets/logo.png");

        assert_eq!(entries[2].additions, 1);
        assert_eq!(entries[2].deletions, 0);
        assert_eq!(entries[2].display_path, "new name.rs");

        assert_eq!(format_diff_stat(0, 0, 0), "0 files changed");
        assert_eq!(format_diff_stat(1, 1, 0), "1 file changed, 1 insertion(+)");
        assert_eq!(
            format_diff_stat(3, 13, 3),
            "3 files changed, 13 insertions(+), 3 deletions(-)"
        );
    }

    #[test]
    fn parses_raw_numstat_z_statuses_renames_binaries_colons_and_file_budget() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b":100644 100644 7898192 0000000 M\0:colon.txt\0");
        raw.extend_from_slice(b":000000 100644 0000000 ce01362 A\0added.txt\0");
        raw.extend_from_slice(b":100644 000000 587be6b 0000000 D\0deleted.txt\0");
        raw.extend_from_slice(b":100644 100644 0e08fd4 0e08fd4 R100\0old name.rs\0new name.rs\0");
        raw.extend_from_slice(b":100644 100644 8352675 a1b2c3d M\0bin.dat\0");
        raw.extend_from_slice(b"2\t1\t:colon.txt\0");
        raw.extend_from_slice(b"5\t0\tadded.txt\0");
        raw.extend_from_slice(b"0\t3\tdeleted.txt\0");
        raw.extend_from_slice(b"1\t1\t\0old name.rs\0new name.rs\0");
        raw.extend_from_slice(b"-\t-\tbin.dat\0");

        let RawNumstatOutcome::Summary(parsed) =
            parse_raw_numstat_z(&raw, DiffBudget::default()).unwrap()
        else {
            panic!("expected summary without typechange fallback");
        };
        assert!(!parsed.is_truncated);
        assert_eq!(parsed.files.len(), 5);
        assert_eq!(parsed.total_additions, 8);
        assert_eq!(parsed.total_deletions, 5);
        assert!(parsed.files.iter().all(|f| f.hunks.is_empty()));

        assert_eq!(parsed.files[0].status, DiffFileStatus::Modified);
        assert_eq!(parsed.files[0].new_path.as_deref(), Some(":colon.txt"));
        assert!(parsed.seen_new_raw_paths.contains(b":colon.txt".as_slice()));

        assert_eq!(parsed.files[1].status, DiffFileStatus::Added);
        assert_eq!(parsed.files[1].old_path, None);
        assert_eq!(parsed.files[1].new_path.as_deref(), Some("added.txt"));

        assert_eq!(parsed.files[2].status, DiffFileStatus::Deleted);
        assert_eq!(parsed.files[2].old_path.as_deref(), Some("deleted.txt"));
        assert_eq!(parsed.files[2].new_path, None);
        assert!(
            !parsed
                .seen_new_raw_paths
                .contains(b"deleted.txt".as_slice())
        );

        assert_eq!(parsed.files[3].status, DiffFileStatus::Renamed);
        assert_eq!(parsed.files[3].old_path.as_deref(), Some("old name.rs"));
        assert_eq!(parsed.files[3].new_path.as_deref(), Some("new name.rs"));
        assert!(
            parsed
                .seen_new_raw_paths
                .contains(b"new name.rs".as_slice())
        );

        assert!(parsed.files[4].is_binary);
        assert_eq!(parsed.files[4].additions, 0);
        assert_eq!(parsed.files[4].deletions, 0);

        // File budget cap truncates files list while preserving aggregate line counts.
        let RawNumstatOutcome::Summary(capped) = parse_raw_numstat_z(
            &raw,
            DiffBudget {
                file_bytes: MAX_FILE_DIFF_BYTES,
                total_bytes: MAX_TOTAL_DIFF_BYTES,
                files: 2,
            },
        )
        .unwrap() else {
            panic!("expected summary without typechange fallback");
        };
        assert!(capped.is_truncated);
        assert_eq!(capped.files.len(), 2);
        assert_eq!(capped.total_additions, 8);
        assert_eq!(capped.total_deletions, 5);

        // Unstaged same-mode `M` with zero dst_oid (mtime-only touch under autoRefreshIndex=false)
        // is skipped cleanly while preserving surrounding edits and mode-only chmod changes.
        let mut with_stat_only = Vec::new();
        with_stat_only.extend_from_slice(b":100644 100644 ce01362 0000000 M\0touched.txt\0");
        with_stat_only.extend_from_slice(b":100644 100755 ce01362 0000000 M\0chmod.sh\0");
        with_stat_only.extend_from_slice(b":100644 100644 7898192 0000000 M\0edited.txt\0");
        with_stat_only.extend_from_slice(b"0\t0\tchmod.sh\0");
        with_stat_only.extend_from_slice(b"3\t1\tedited.txt\0");
        let RawNumstatOutcome::Summary(skipped) =
            parse_raw_numstat_z(&with_stat_only, DiffBudget::default()).unwrap()
        else {
            panic!("expected summary without typechange fallback");
        };
        assert_eq!(skipped.files.len(), 2);
        assert_eq!(skipped.files[0].new_path.as_deref(), Some("chmod.sh"));
        assert_eq!(skipped.files[0].additions, 0);
        assert_eq!(skipped.files[1].new_path.as_deref(), Some("edited.txt"));
        assert_eq!(skipped.files[1].additions, 3);
        assert_eq!(skipped.files[1].deletions, 1);

        // Typechange `T` triggers full-diff fallback for exact binary/symlink parity.
        let typechange = b":100644 120000 ce01362 0000000 T\0icon.png\0-\t-\ticon.png\0";
        assert!(matches!(
            parse_raw_numstat_z(typechange, DiffBudget::default()).unwrap(),
            RawNumstatOutcome::NeedsFullFallback
        ));

        // Unstaged binary `M` (which Git also emits for mtime-only touched unchanged binaries
        // under `diff.autoRefreshIndex=false`) triggers full-diff fallback.
        let touched_binary = b":100644 100644 d0463d4 0000000 M\0icon.png\0-\t-\ticon.png\0";
        assert!(matches!(
            parse_raw_numstat_z(touched_binary, DiffBudget::default()).unwrap(),
            RawNumstatOutcome::NeedsFullFallback
        ));

        // Mismatched non-stat-only raw vs numstat entry fails loudly.
        let mismatch = b":100644 100644 111 222 M\0a.txt\0";
        assert!(matches!(
            parse_raw_numstat_z(mismatch, DiffBudget::default()),
            Err(VcsError::ParseOutput { .. })
        ));
    }
}
