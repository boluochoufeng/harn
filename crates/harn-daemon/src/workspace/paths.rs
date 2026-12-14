//! Allocates and reclaims daemon-owned worktree directories.

use std::path::PathBuf;

use harn_protocol::{ProjectId, RpcErrorObject, WorkspaceId};

use crate::config;

/// Maximum ASCII byte length of the sanitized branch slug prefix in managed worktree directories.
const MAX_BRANCH_SLUG_BYTES: usize = 48;

/// Resolves managed checkout paths below the configured worktree root.
pub(super) struct WorktreePaths {
    root: PathBuf,
}

impl WorktreePaths {
    /// Uses the daemon's worktrees directory as the allocation root.
    pub(super) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn project_dir(&self, project_id: &ProjectId) -> Result<PathBuf, RpcErrorObject> {
        validate_safe_path_segment(project_id.as_str(), "project_id")?;
        Ok(self.root.join(project_id.as_str()))
    }

    /// Prepares a private project directory and returns the checkout target path.
    ///
    /// # Errors
    ///
    /// Rejects unsafe IDs and reports directory creation or permission errors.
    pub(super) fn prepare_target_dir(
        &self,
        project_id: &ProjectId,
        workspace_id: &WorkspaceId,
        branch_name: &str,
    ) -> Result<PathBuf, RpcErrorObject> {
        let project_dir = self.project_dir(project_id)?;
        validate_safe_path_segment(workspace_id.as_str(), "workspace_id")?;
        config::create_private_dir(&project_dir)
            .map_err(|err| RpcErrorObject::internal_error(err.to_string()))?;
        #[cfg(unix)]
        config::harden_dir_permissions(&project_dir)
            .map_err(|err| RpcErrorObject::internal_error(err.to_string()))?;
        let slug = sanitize_branch_slug(branch_name);
        Ok(project_dir.join(format!("{slug}-{workspace_id}")))
    }

    /// Reclaims the project directory only if no checkout or other entry remains.
    pub(super) async fn remove_project_dir_if_empty(&self, project_id: &ProjectId) {
        if let Ok(dir) = self.project_dir(project_id) {
            let _ = tokio::fs::remove_dir(dir).await;
        }
    }
}

fn sanitize_branch_slug(branch_name: &str) -> String {
    let mut slug = String::with_capacity(branch_name.len().min(MAX_BRANCH_SLUG_BYTES));
    let mut prev_dash = false;
    for ch in branch_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= MAX_BRANCH_SLUG_BYTES {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "wt".to_owned()
    } else {
        slug
    }
}

fn validate_safe_path_segment(segment: &str, field: &'static str) -> Result<(), RpcErrorObject> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains(['/', '\\', '\0'])
    {
        return Err(RpcErrorObject::internal_error(format!(
            "{field} `{segment}` is not a safe directory segment"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{next_project_id, next_workspace_id};

    #[test]
    fn sanitize_branch_slug_normalizes_slashes_unicode_and_length() {
        assert_eq!(sanitize_branch_slug("feat/auth-flow"), "feat-auth-flow");
        assert_eq!(
            sanitize_branch_slug("Fix/Token__Refresh!!"),
            "fix-token-refresh"
        );
        assert_eq!(sanitize_branch_slug("///..."), "wt");
        assert_eq!(sanitize_branch_slug("分支"), "wt");
        let long = "a".repeat(80);
        assert_eq!(sanitize_branch_slug(&long).len(), MAX_BRANCH_SLUG_BYTES);
    }

    #[test]
    fn rejects_unsafe_path_segments() {
        for segment in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(validate_safe_path_segment(segment, "id").is_err());
        }
    }

    #[tokio::test]
    async fn prepares_private_project_directory_and_reclaims_only_when_empty() {
        let project = next_project_id();
        let workspace = next_workspace_id();
        let root = std::env::temp_dir().join(format!("harn-paths-{project}"));
        let paths = WorktreePaths::new(root.clone());
        let dir = root.join(project.as_str());
        let target = paths
            .prepare_target_dir(&project, &workspace, "Feat/test")
            .unwrap();
        assert_eq!(target, dir.join(format!("feat-test-{workspace}")));
        assert!(dir.is_dir());
        assert!(!target.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            paths
                .prepare_target_dir(&project, &workspace, "Feat/test")
                .unwrap();
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
        std::fs::create_dir(&target).unwrap();
        paths.remove_project_dir_if_empty(&project).await;
        assert!(target.is_dir());
        std::fs::remove_dir(target).unwrap();
        paths.remove_project_dir_if_empty(&project).await;
        assert!(!dir.exists());
        paths.remove_project_dir_if_empty(&project).await;
        std::fs::remove_dir(root).unwrap();
    }
}
