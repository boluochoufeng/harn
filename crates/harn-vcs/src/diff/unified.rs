//! Pure unified-diff (`git diff`) byte-stream parser with per-file and aggregate budgets.

use std::collections::HashSet;

use harn_protocol::{DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, FileDiff};

use super::{
    DiffBudget, ESTIMATED_JSON_BYTES_PER_HUNK, ESTIMATED_JSON_BYTES_PER_LINE, ParsedGitDiff,
    compute_hunk_fingerprint, estimated_json_str_bytes, iter_raw_lines, strip_trailing_cr,
};
use crate::error::VcsError;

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

pub(super) fn parse_u32_ascii(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(bytes).ok()?;
    text.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::diff::MAX_TOTAL_DIFF_BYTES;
    use crate::diff::untracked::build_added_text_file_diff;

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
}
