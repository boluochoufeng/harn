//! Pure parsers for Git NUL-delimited porcelain outputs (`worktree list --porcelain -z` and `status --porcelain=v1 -z`).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::error::VcsError;
use crate::vcs::{WorkspaceDirtyStatus, WorktreeHead, WorktreeInfo, WorktreeLock};

/// Prefix used by Git porcelain output for local branch references.
const LOCAL_BRANCH_REF_PREFIX: &str = "refs/heads/";

/// Accumulator for a single `git worktree list --porcelain` stanza before converting into
/// [`WorktreeInfo`].
struct RawWorktreeStanza {
    path: PathBuf,
    head_commit: Option<String>,
    branch: Option<String>,
    is_bare: bool,
    lock: WorktreeLock,
    is_prunable: bool,
}

impl RawWorktreeStanza {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            head_commit: None,
            branch: None,
            is_bare: false,
            lock: WorktreeLock::Unlocked,
            is_prunable: false,
        }
    }

    fn into_info(self) -> WorktreeInfo {
        let head = if self.is_bare {
            WorktreeHead::Bare
        } else if let Some(branch) = self.branch {
            WorktreeHead::Branch {
                branch,
                head_commit: self.head_commit,
            }
        } else {
            WorktreeHead::Detached {
                head_commit: self.head_commit,
            }
        };
        WorktreeInfo {
            path: self.path,
            head,
            lock: self.lock,
            is_prunable: self.is_prunable,
        }
    }
}

/// Converts raw Git path bytes into a [`PathBuf`] without losing arbitrary Unix bytes.
pub(crate) fn bytes_to_pathbuf(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}

/// Parses `git worktree list --porcelain -z` NUL-delimited stdout into [`WorktreeInfo`] records.
///
/// Preserves arbitrary Unix path bytes including literal LF, CR, spaces, and non-UTF-8 bytes.
///
/// # Errors
///
/// Returns [`VcsError::ParseOutput`] if a stanza is missing a leading `worktree <path>` header or
/// contains invalid UTF-8 in ref/OID metadata.
pub(crate) fn parse_worktree_list_porcelain_z(raw: &[u8]) -> Result<Vec<WorktreeInfo>, VcsError> {
    parse_worktree_records(raw.split(|&byte| byte == 0), "worktree list --porcelain -z")
}

fn parse_worktree_records<'a, I>(
    records: I,
    command: &'static str,
) -> Result<Vec<WorktreeInfo>, VcsError>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut worktrees = Vec::new();
    let mut current: Option<RawWorktreeStanza> = None;

    for record in records {
        if record.is_empty() {
            if let Some(entry) = current.take() {
                worktrees.push(entry.into_info());
            }
            continue;
        }

        if let Some(raw_path) = record.strip_prefix(b"worktree ") {
            if let Some(entry) = current.take() {
                worktrees.push(entry.into_info());
            }
            if raw_path.is_empty() {
                return Err(VcsError::ParseOutput {
                    command,
                    reason: "encountered empty `worktree` path line".to_owned(),
                });
            }
            let path = bytes_to_pathbuf(raw_path);
            current = Some(RawWorktreeStanza::new(path));
            continue;
        }

        let Some(entry) = current.as_mut() else {
            return Err(VcsError::ParseOutput {
                command,
                reason: format!(
                    "unexpected attribute line before `worktree` header: {:?}",
                    String::from_utf8_lossy(record)
                ),
            });
        };

        if let Some(oid_bytes) = record.strip_prefix(b"HEAD ") {
            let oid = std::str::from_utf8(oid_bytes).map_err(|err| VcsError::ParseOutput {
                command,
                reason: format!("HEAD OID is not valid utf-8: {err}"),
            })?;
            // Git emits an all-zero sentinel OID for unborn branches with no commits yet.
            if !oid.is_empty() && !oid.bytes().all(|b| b == b'0') {
                entry.head_commit = Some(oid.to_owned());
            }
        } else if let Some(ref_bytes) = record.strip_prefix(b"branch ") {
            let raw_ref = std::str::from_utf8(ref_bytes).map_err(|err| VcsError::ParseOutput {
                command,
                reason: format!("branch ref is not valid utf-8: {err}"),
            })?;
            let short = raw_ref
                .strip_prefix(LOCAL_BRANCH_REF_PREFIX)
                .unwrap_or(raw_ref);
            entry.branch = Some(short.to_owned());
        } else if record == b"bare" {
            entry.is_bare = true;
        } else if record == b"locked" {
            entry.lock = WorktreeLock::Locked { reason: None };
        } else if let Some(reason_bytes) = record.strip_prefix(b"locked ") {
            entry.lock = WorktreeLock::Locked {
                reason: Some(String::from_utf8_lossy(reason_bytes).into_owned()),
            };
        } else if record == b"prunable" || record.starts_with(b"prunable ") {
            entry.is_prunable = true;
        }
    }

    if let Some(entry) = current.take() {
        worktrees.push(entry.into_info());
    }

    Ok(worktrees)
}

/// Parses `git status --porcelain=v1 --untracked-files=all --ignore-submodules=none -z` stdout
/// into [`WorkspaceDirtyStatus`].
///
/// Handles NUL-delimited rename/copy records (`R`/`C`), which emit an extra trailing `orig_path`
/// field that must be consumed so a single rename is not double-counted. Deduplicates distinct
/// destination paths on raw bytes before lossy UTF-8 display conversion so a staged deletion plus
/// untracked recreation of the same path counts once without collapsing distinct non-UTF-8 paths.
///
/// # Errors
///
/// Returns [`VcsError::ParseOutput`] if a record violates the `XY <path>\0` format or a rename/copy
/// entry is missing its paired source path.
pub(crate) fn parse_status_porcelain_v1_z(raw: &[u8]) -> Result<WorkspaceDirtyStatus, VcsError> {
    if raw.is_empty() {
        return Ok(WorkspaceDirtyStatus::default());
    }

    let mut records = raw.split(|&byte| byte == 0);
    let mut seen_paths: HashSet<&[u8]> = HashSet::new();
    let mut dirty_files: u32 = 0;
    let mut paths = Vec::new();

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(VcsError::ParseOutput {
                command: "status --porcelain=v1 -z",
                reason: format!(
                    "malformed status entry: {:?}",
                    String::from_utf8_lossy(record)
                ),
            });
        }

        let x = record[0];
        let y = record[1];

        // Rename and copy records in `-z` format carry a second NUL-terminated `orig_path` field.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let Some(orig_path) = records.next() else {
                return Err(VcsError::ParseOutput {
                    command: "status --porcelain=v1 -z",
                    reason: "rename/copy status entry missing paired original path".to_owned(),
                });
            };
            if orig_path.is_empty() {
                return Err(VcsError::ParseOutput {
                    command: "status --porcelain=v1 -z",
                    reason: "rename/copy status entry had empty original path".to_owned(),
                });
            }
        }

        if x == b'!' && y == b'!' {
            continue;
        }

        let path_bytes = &record[3..];
        if seen_paths.insert(path_bytes) {
            dirty_files = dirty_files.saturating_add(1);
            paths.push(String::from_utf8_lossy(path_bytes).into_owned());
        }
    }

    Ok(WorkspaceDirtyStatus { dirty_files, paths })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_worktree_porcelain_z_preserving_lf_cr_unborn_and_attributes() {
        let mut sample = Vec::new();
        sample.extend_from_slice(b"worktree /repo/unborn\0HEAD 0000000000000000000000000000000000000000\0branch refs/heads/main\0\0");
        sample.extend_from_slice(b"worktree /repo/wt\nwith\rcr/feat-auth\0HEAD 2222222222222222222222222222222222222222\0branch refs/heads/feat/auth\0locked active rebase\0\0");
        sample.extend_from_slice(b"worktree /repo/wt/detached\0HEAD 3333333333333333333333333333333333333333\0detached\0prunable gitdir file points to non-existent location\0\0");
        sample.extend_from_slice(b"worktree /repo/bare.git\0bare\0\0");

        let entries = parse_worktree_list_porcelain_z(&sample).unwrap();
        assert_eq!(entries.len(), 4);

        assert_eq!(entries[0].path, PathBuf::from("/repo/unborn"));
        assert_eq!(entries[0].branch(), Some("main"));
        assert_eq!(entries[0].head_commit(), None);

        assert_eq!(
            entries[1].path,
            PathBuf::from("/repo/wt\nwith\rcr/feat-auth")
        );
        assert_eq!(entries[1].branch(), Some("feat/auth"));
        assert_eq!(
            entries[1].lock,
            WorktreeLock::Locked {
                reason: Some("active rebase".to_owned())
            }
        );

        assert_eq!(entries[2].path, PathBuf::from("/repo/wt/detached"));
        assert!(entries[2].is_detached());
        assert!(entries[2].is_prunable);

        assert_eq!(entries[3].path, PathBuf::from("/repo/bare.git"));
        assert!(entries[3].is_bare());
        assert_eq!(entries[3].head_commit(), None);
    }

    #[cfg(unix)]
    #[test]
    fn parses_worktree_porcelain_z_with_non_utf8_path_losslessly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;

        let mut sample = Vec::new();
        sample.extend_from_slice(b"worktree /repo/wt-\xff\xfe\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0");

        let entries = parse_worktree_list_porcelain_z(&sample).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].path,
            PathBuf::from(OsStr::from_bytes(b"/repo/wt-\xff\xfe"))
        );
    }

    #[test]
    fn rejects_worktree_attribute_before_header() {
        let err = parse_worktree_list_porcelain_z(b"HEAD deadbeef\0").unwrap_err();
        assert!(matches!(err, VcsError::ParseOutput { .. }));
    }

    #[test]
    fn parses_status_z_deduplicating_raw_paths_and_counting_renames_and_copies_once() {
        let mut raw = Vec::new();
        // Staged delete + recreated untracked file at the same path -> counted once.
        raw.extend_from_slice(b"D  same.txt\0?? same.txt\0");
        // Rename and copy records each consume their paired original path.
        raw.extend_from_slice(b"R  new name.rs\0old name.rs\0");
        raw.extend_from_slice(b"C  copy.rs\0src.rs\0");
        // Two distinct non-UTF-8 raw paths that lossily decode to the same replacement string.
        raw.extend_from_slice(b"?? bad-\xfe.txt\0?? bad-\xff.txt\0");
        // Ignored entries are skipped.
        raw.extend_from_slice(b"!! target/debug\0");

        let status = parse_status_porcelain_v1_z(&raw).unwrap();
        assert_eq!(status.dirty_files, 5);
        assert_eq!(
            status.paths,
            vec![
                "same.txt",
                "new name.rs",
                "copy.rs",
                "bad-\u{fffd}.txt",
                "bad-\u{fffd}.txt",
            ]
        );
    }

    #[test]
    fn rejects_truncated_rename_entry_in_status_z() {
        let err = parse_status_porcelain_v1_z(b"R  new.rs\0").unwrap_err();
        assert!(matches!(err, VcsError::ParseOutput { .. }));
    }
}
