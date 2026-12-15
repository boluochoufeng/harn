//! Parsers for NUL-delimited `git diff --raw --numstat -z` summaries and shortstat formatting.

use std::collections::HashSet;
use std::fmt::Write as _;

use harn_protocol::{DiffFileStatus, FileDiff};

use super::unified::parse_u32_ascii;
use super::{DiffBudget, NumstatEntry, ParsedGitDiff};
use crate::error::VcsError;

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
        } else if !raw_rec.can_be_omitted_by_numstat {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{MAX_FILE_DIFF_BYTES, MAX_TOTAL_DIFF_BYTES};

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
