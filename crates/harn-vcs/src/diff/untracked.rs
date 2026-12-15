//! Async untracked-file reading, binary sniffing, line counting, and added-file diff synthesis.

use std::io::ErrorKind;
use std::path::Path;

use harn_protocol::{DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, FileDiff};
use tokio::fs;
use tokio::io::AsyncReadExt as _;

use super::{
    BINARY_SNIFF_BYTES, DiffBudget, ESTIMATED_JSON_BYTES_PER_HUNK, ESTIMATED_JSON_BYTES_PER_LINE,
    MAX_FILE_DIFF_BYTES, SynthesizedUntracked, UntrackedFilePayload, compute_hunk_fingerprint,
    estimated_json_str_bytes, iter_raw_lines, strip_trailing_cr,
};
use crate::error::VcsError;
use crate::porcelain::bytes_to_pathbuf;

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

pub(super) fn build_added_text_file_diff(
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
