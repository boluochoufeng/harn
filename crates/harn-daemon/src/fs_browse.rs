//! Read-only host filesystem directory browsing handler for `fs.list_dir`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use harn_protocol::{FsDirEntry, FsListDirParams, FsListDirResult, RpcErrorObject};

use crate::runtime::{DaemonRuntime, path_to_utf8, validate_existing_directory};

/// Maximum number of subdirectory entries returned in a single `fs.list_dir` response.
const MAX_FS_LIST_DIR_ENTRIES: usize = 500;

/// Upper bound on raw `read_dir` entries inspected per `fs.list_dir` request to bound latency on
/// huge directories (for example, `/nix/store` or `node_modules`).
const MAX_FS_SCAN_ENTRIES: usize = 10_000;

impl DaemonRuntime {
    pub(crate) async fn fs_list_dir(
        &self,
        params: FsListDirParams,
    ) -> Result<FsListDirResult, RpcErrorObject> {
        tokio::task::spawn_blocking(move || list_dir_blocking(&params))
            .await
            .map_err(|err| {
                RpcErrorObject::internal_error(format!("directory listing task failed: {err}"))
            })?
    }
}

fn list_dir_blocking(params: &FsListDirParams) -> Result<FsListDirResult, RpcErrorObject> {
    let canonical_dir = resolve_target_dir(params.path.as_deref(), |key| std::env::var_os(key))?;
    let current_path = path_to_utf8(&canonical_dir, "current_path")?;
    let parent_path = canonical_dir
        .parent()
        .map(|parent| path_to_utf8(parent, "parent_path"))
        .transpose()?;
    let current_is_git = is_git_repo_dir(&canonical_dir);

    let read_dir = fs::read_dir(&canonical_dir).map_err(|err| {
        RpcErrorObject::invalid_params(format!(
            "cannot list directory `{}`: {err}",
            canonical_dir.display()
        ))
    })?;

    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    let mut truncated = false;
    let mut scanned = 0usize;

    for entry_res in read_dir {
        scanned += 1;
        if scanned > MAX_FS_SCAN_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            // Skip non-UTF-8 entries because Harn project/workspace paths require valid UTF-8.
            continue;
        };
        if !params.show_hidden && name.starts_with('.') {
            continue;
        }
        let entry_path = canonical_dir.join(&name);
        // Follow symlinks so symlinked workspace directories remain browsable.
        let Ok(meta) = fs::metadata(&entry_path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        dirs.push((name, entry_path));
    }

    dirs.sort_by(|(a, _), (b, _)| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });

    if dirs.len() > MAX_FS_LIST_DIR_ENTRIES {
        dirs.truncate(MAX_FS_LIST_DIR_ENTRIES);
        truncated = true;
    }

    let entries = dirs
        .into_iter()
        .filter_map(|(name, entry_path)| {
            let path = entry_path.to_str()?.to_owned();
            let is_git_repo = is_git_repo_dir(&entry_path);
            Some(FsDirEntry {
                name,
                path,
                is_git_repo,
            })
        })
        .collect();

    Ok(FsListDirResult {
        current_path,
        parent_path,
        is_git_repo: current_is_git,
        entries,
        truncated,
    })
}

fn resolve_target_dir(
    raw_path: Option<&str>,
    get_env: impl FnOnce(&str) -> Option<OsString>,
) -> Result<PathBuf, RpcErrorObject> {
    let trimmed = raw_path.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        None => resolve_default_browse_dir(get_env),
        Some("~") => {
            let home = home_dir_from_env(get_env).ok_or_else(|| {
                RpcErrorObject::invalid_params("cannot expand `~`: HOME is not set")
            })?;
            let home_utf8 = path_to_utf8(&home, "path")?;
            validate_existing_directory(&home_utf8, "path")
        }
        Some(path) if path.starts_with("~/") => {
            let home = home_dir_from_env(get_env).ok_or_else(|| {
                RpcErrorObject::invalid_params("cannot expand `~`: HOME is not set")
            })?;
            let suffix = path
                .strip_prefix("~/")
                .unwrap_or_default()
                .trim_start_matches('/');
            let expanded = if suffix.is_empty() {
                home
            } else {
                home.join(suffix)
            };
            let expanded_utf8 = path_to_utf8(&expanded, "path")?;
            validate_existing_directory(&expanded_utf8, "path")
        }
        Some(path) => validate_existing_directory(path, "path"),
    }
}

fn resolve_default_browse_dir(
    get_env: impl FnOnce(&str) -> Option<OsString>,
) -> Result<PathBuf, RpcErrorObject> {
    if let Some(home) = home_dir_from_env(get_env)
        && let Ok(canon) = fs::canonicalize(&home)
        && canon.is_dir()
    {
        return Ok(canon);
    }
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(canon) = fs::canonicalize(&cwd)
        && canon.is_dir()
    {
        return Ok(canon);
    }
    fs::canonicalize(Path::new("/")).map_err(|err| {
        RpcErrorObject::internal_error(format!("failed to resolve default directory: {err}"))
    })
}

fn home_dir_from_env(get_env: impl FnOnce(&str) -> Option<OsString>) -> Option<PathBuf> {
    get_env("HOME")
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

fn is_git_repo_dir(dir: &Path) -> bool {
    dir.join(".git").try_exists().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("harn-fs-browse-{tag}-{pid}-{seq}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_sorted_directories_detects_git_repos_and_filters_hidden() {
        let root = make_temp_dir("list");
        fs::create_dir_all(root.join("zeta")).unwrap();
        fs::create_dir_all(root.join("Alpha/.git")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::create_dir_all(root.join("worktree-repo")).unwrap();
        fs::write(root.join("worktree-repo/.git"), "gitdir: /tmp/somewhere\n").unwrap();
        fs::write(root.join("README.md"), "not a directory").unwrap();

        let root_str = root.to_str().unwrap().to_owned();
        let res = list_dir_blocking(&FsListDirParams {
            path: Some(root_str.clone()),
            show_hidden: false,
        })
        .unwrap();

        assert!(!res.is_git_repo);
        assert!(!res.truncated);
        assert!(res.parent_path.is_some());
        let names_and_git: Vec<(&str, bool)> = res
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.is_git_repo))
            .collect();
        assert_eq!(
            names_and_git,
            vec![("Alpha", true), ("worktree-repo", true), ("zeta", false)]
        );

        let with_hidden = list_dir_blocking(&FsListDirParams {
            path: Some(root_str),
            show_hidden: true,
        })
        .unwrap();
        assert!(with_hidden.entries.iter().any(|e| e.name == ".hidden"));

        let alpha = list_dir_blocking(&FsListDirParams {
            path: Some(root.join("Alpha").to_str().unwrap().to_owned()),
            show_hidden: false,
        })
        .unwrap();
        assert!(alpha.is_git_repo);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expands_tilde_and_handles_filesystem_root() {
        let fake_home = make_temp_dir("home");
        fs::create_dir_all(fake_home.join("Code")).unwrap();
        let canon_home = fs::canonicalize(&fake_home).unwrap();
        let canon_code = fs::canonicalize(fake_home.join("Code")).unwrap();

        let home_os = fake_home.as_os_str().to_owned();
        assert_eq!(
            resolve_target_dir(None, |_| Some(home_os.clone())).unwrap(),
            canon_home
        );
        assert_eq!(
            resolve_target_dir(Some("~"), |_| Some(home_os.clone())).unwrap(),
            canon_home
        );
        assert_eq!(
            resolve_target_dir(Some("~/Code"), |_| Some(home_os.clone())).unwrap(),
            canon_code
        );
        assert!(resolve_target_dir(Some("relative/path"), |_| Some(home_os)).is_err());

        let fs_root = list_dir_blocking(&FsListDirParams {
            path: Some("/".to_owned()),
            show_hidden: false,
        })
        .unwrap();
        assert_eq!(fs_root.current_path, "/");
        assert_eq!(fs_root.parent_path, None);

        let _ = fs::remove_dir_all(&fake_home);
    }
}
