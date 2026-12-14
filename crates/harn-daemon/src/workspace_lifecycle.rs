//! Project and workspace VCS lifecycle handlers, sibling worktree path allocation, and
//! structured [`VcsError`] to JSON-RPC error mapping.

use std::collections::HashSet;
use std::fs::DirBuilder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use harn_protocol::{
    CatalogChangedNotification, EnvironmentId, ProjectAddParams, ProjectAddResult, ProjectId,
    ProjectListParams, ProjectListResult, ProjectRemoveParams, ProjectRemoveResult, RemoveMode,
    RpcErrorKind, RpcErrorObject, ThreadId, VcsKind, Workspace, WorkspaceChildPolicy,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceId,
    WorkspaceListParams, WorkspaceListResult, WorkspaceRegisterLocalParams,
    WorkspaceRegisterLocalResult, WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use harn_store::{NewProject, NewWorkspace, ProjectRecord, Store, WorkspaceRecord};
use harn_vcs::{ChildWorktreeSpec, VcsError, WorkspaceCreateSpec, WorktreeBranch, WorktreeInfo};

use crate::ids::{next_project_id, next_workspace_id, now_unix_ms};
use crate::runtime::{
    DaemonRuntime, default_dir_name, map_create_error, map_store_error, path_to_utf8,
    project_to_dto, resolve_optional_label, validate_existing_directory, workspace_to_dto,
};

/// Fallback default base reference used when a project directory is not a Git repository or is an
/// unborn repository without a symbolic branch or commit.
const FALLBACK_DEFAULT_BASE_REF: &str = "main";

/// Maximum ASCII byte length of the sanitized branch slug prefix in managed worktree directories.
const MAX_BRANCH_SLUG_BYTES: usize = 48;

impl DaemonRuntime {
    // -------------------------------------------------------------------------
    // project.* handlers
    // -------------------------------------------------------------------------

    pub(crate) async fn project_list(
        &self,
        params: ProjectListParams,
    ) -> Result<ProjectListResult, RpcErrorObject> {
        let records = self
            .store
            .list_projects(params.environment_id.as_ref())
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(ProjectListResult {
            projects: records.into_iter().map(project_to_dto).collect(),
        })
    }

    pub(crate) async fn project_add(
        self: &Arc<Self>,
        params: ProjectAddParams,
    ) -> Result<ProjectAddResult, RpcErrorObject> {
        let canonical_root = validate_existing_directory(&params.root_path, "root_path")?;
        let root_path = path_to_utf8(&canonical_root, "root_path")?;
        let name = resolve_optional_label(params.name.as_deref())
            .unwrap_or_else(|| default_dir_name(&canonical_root, "project"));
        let default_base_ref = match resolve_optional_label(params.default_base_ref.as_deref()) {
            Some(explicit) => explicit,
            None => {
                self.detect_project_default_base_ref(&canonical_root)
                    .await?
            }
        };

        let new = NewProject {
            id: next_project_id(),
            environment_id: EnvironmentId::local(),
            name,
            root_path,
            default_base_ref,
            shared_config_json: "{}".to_owned(),
            created_at_ms: now_unix_ms(),
        };
        self.run_owned(move |runtime| async move {
            let _catalog = runtime.lock_catalog_mutation().await;
            let record = runtime
                .store
                .create_project(new)
                .await
                .map_err(|err| map_create_error(&err, "project"))?;

            let project = project_to_dto(record);
            runtime.event_bus.publish_catalog_changed(
                CatalogChangedNotification::ProjectUpserted {
                    project: project.clone(),
                },
            );
            Ok(ProjectAddResult { project })
        })
        .await
    }

    pub(crate) async fn project_remove(
        self: &Arc<Self>,
        params: ProjectRemoveParams,
    ) -> Result<ProjectRemoveResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.project_remove_inner(params).await })
            .await
    }

    async fn project_remove_inner(
        &self,
        params: ProjectRemoveParams,
    ) -> Result<ProjectRemoveResult, RpcErrorObject> {
        let project_guard = self.lock_project(&params.project_id).await;

        let project = self
            .store
            .get_project(&params.project_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("project not found: {}", params.project_id),
                )
            })?;

        let workspaces = self
            .store
            .list_workspaces(Some(&project.id))
            .await
            .map_err(|err| map_store_error(&err))?;

        // Atomic preflight: check every linked worktree before closing sessions or mutating disk.
        if params.remove_mode == RemoveMode::Safe {
            let mut total_dirty: u32 = 0;
            let mut dirty_workspace_ids = Vec::new();
            for ws in &workspaces {
                if ws.vcs_kind != VcsKind::GitWorktree {
                    continue;
                }
                let dirty_files = self
                    .inspect_linked_worktree_dirty(Path::new(&ws.path))
                    .await?;
                if dirty_files > 0 {
                    total_dirty = total_dirty.saturating_add(dirty_files);
                    dirty_workspace_ids.push(ws.id.clone());
                }
            }
            if total_dirty > 0 {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::DirtyWorkspace {
                        dirty_files: total_dirty,
                        child_workspaces: dirty_workspace_ids,
                    },
                    format!(
                        "project `{}` has {total_dirty} uncommitted or untracked file(s) across managed worktrees",
                        project.name
                    ),
                ));
            }
        }

        let removed_workspace_ids: Vec<WorkspaceId> =
            workspaces.iter().map(|ws| ws.id.clone()).collect();
        let _removing_guard = self.guard_removing_workspaces(removed_workspace_ids.clone());

        let thread_ids = self
            .collect_threads_for_workspaces(&removed_workspace_ids)
            .await?;
        self.teardown_sessions_for_threads(&thread_ids).await;

        // Remove linked worktrees on disk; never delete primary `GitBranch` checkouts or `root_path`.
        for ws in &workspaces {
            if ws.vcs_kind == VcsKind::GitWorktree {
                self.remove_linked_worktree_on_disk(&project, ws, params.remove_mode)
                    .await?;
            }
        }

        // Best-effort cleanup of `<harn_home>/worktrees/<project_id>` once empty.
        if let Ok(project_wt_dir) = self.project_worktrees_dir(&project.id) {
            let _ = tokio::fs::remove_dir(project_wt_dir).await;
        }

        let catalog = self.lock_catalog_mutation().await;
        self.store
            .delete_project(&project.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        self.event_bus
            .publish_catalog_changed(CatalogChangedNotification::ProjectRemoved {
                project_id: project.id.clone(),
                removed_workspace_ids: removed_workspace_ids.clone(),
            });
        self.publish_focus_counts_now().await;
        drop(catalog);

        self.prune_thread_locks(&thread_ids).await;
        self.prune_annotation_locks(&removed_workspace_ids).await;
        self.prune_project_lock(&project.id, project_guard).await;

        Ok(ProjectRemoveResult {
            project_id: project.id,
            removed_workspace_ids,
        })
    }

    // -------------------------------------------------------------------------
    // workspace.* handlers
    // -------------------------------------------------------------------------

    pub(crate) async fn workspace_list(
        &self,
        params: WorkspaceListParams,
    ) -> Result<WorkspaceListResult, RpcErrorObject> {
        let records = self
            .store
            .list_workspaces(params.project_id.as_ref())
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(WorkspaceListResult {
            workspaces: records.into_iter().map(workspace_to_dto).collect(),
        })
    }

    pub(crate) async fn workspace_register_local(
        self: &Arc<Self>,
        params: WorkspaceRegisterLocalParams,
    ) -> Result<WorkspaceRegisterLocalResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            runtime.workspace_register_local_inner(params).await
        })
        .await
    }

    async fn workspace_register_local_inner(
        &self,
        params: WorkspaceRegisterLocalParams,
    ) -> Result<WorkspaceRegisterLocalResult, RpcErrorObject> {
        let _project_guard = self.lock_project(&params.project_id).await;

        let project = self
            .store
            .get_project(&params.project_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("project not found: {}", params.project_id),
                )
            })?;

        let canonical_path = validate_existing_directory(&params.path, "path")?;
        let path_str = path_to_utf8(&canonical_path, "path")?;
        let name = resolve_optional_label(params.name.as_deref())
            .unwrap_or_else(|| default_dir_name(&canonical_path, "workspace"));
        let branch_or_change = resolve_optional_label(params.branch_or_change.as_deref())
            .unwrap_or_else(|| "local".to_owned());
        let base_ref =
            resolve_optional_label(params.base_ref.as_deref()).unwrap_or(project.default_base_ref);

        let existing = self
            .store
            .list_workspaces(Some(&params.project_id))
            .await
            .map_err(|err| map_store_error(&err))?;
        let sort_order = next_workspace_sort_order(&existing);

        let workspace = self
            .insert_workspace(NewWorkspace {
                id: next_workspace_id(),
                project_id: params.project_id,
                parent_workspace_id: None,
                name,
                vcs_kind: VcsKind::GitBranch,
                path: path_str,
                branch_or_change,
                base_ref,
                preview_port: None,
                memory_limit_mb: None,
                sort_order,
                created_at_ms: now_unix_ms(),
            })
            .await?;

        Ok(WorkspaceRegisterLocalResult { workspace })
    }

    pub(crate) async fn workspace_create(
        self: &Arc<Self>,
        params: WorkspaceCreateParams,
    ) -> Result<WorkspaceCreateResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.workspace_create_inner(params).await })
            .await
    }

    async fn workspace_create_inner(
        &self,
        params: WorkspaceCreateParams,
    ) -> Result<WorkspaceCreateResult, RpcErrorObject> {
        let _project_guard = self.lock_project(&params.project_id).await;

        let project = self
            .store
            .get_project(&params.project_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("project not found: {}", params.project_id),
                )
            })?;

        let existing_workspaces = self
            .store
            .list_workspaces(Some(&params.project_id))
            .await
            .map_err(|err| map_store_error(&err))?;
        let sort_order = next_workspace_sort_order(&existing_workspaces);
        let workspace_id = next_workspace_id();
        let repo_root = Path::new(&project.root_path);

        let (created, parent_workspace_id) = match params.mode {
            WorkspaceCreateMode::NewWorktree {
                branch_name,
                base_ref,
                parent_workspace_id,
            } => {
                let explicit_base = non_empty_optional_ref(base_ref);
                let parent = if let Some(parent_id) = parent_workspace_id.as_ref() {
                    let parent = self
                        .store
                        .get_workspace(parent_id)
                        .await
                        .map_err(|err| map_store_error(&err))?
                        .ok_or_else(|| {
                            RpcErrorObject::from_kind(
                                RpcErrorKind::NotFound,
                                format!("parent workspace not found: {parent_id}"),
                            )
                        })?;
                    if parent.project_id != project.id {
                        return Err(RpcErrorObject::invalid_params(format!(
                            "parent workspace `{parent_id}` belongs to project `{}`, expected `{}`",
                            parent.project_id, project.id
                        )));
                    }
                    Some(parent)
                } else {
                    None
                };

                let target_dir =
                    self.prepare_worktree_target_dir(&project.id, &workspace_id, &branch_name)?;

                let created = if let Some(parent) = parent {
                    self.vcs
                        .create_child_workspace(
                            repo_root,
                            ChildWorktreeSpec {
                                parent_workspace_path: PathBuf::from(&parent.path),
                                branch_name,
                                target_dir,
                                base_ref_override: explicit_base,
                            },
                        )
                        .await
                        .map_err(|err| map_vcs_error(&err))?
                } else {
                    let effective_base_ref =
                        explicit_base.unwrap_or_else(|| project.default_base_ref.clone());
                    self.vcs
                        .create_workspace(
                            repo_root,
                            WorkspaceCreateSpec::NewWorktree {
                                target_dir,
                                branch: WorktreeBranch::NewBranch {
                                    branch_name,
                                    base_ref: effective_base_ref,
                                },
                            },
                        )
                        .await
                        .map_err(|err| map_vcs_error(&err))?
                };

                (created, parent_workspace_id)
            }
            WorkspaceCreateMode::ExistingBranch {
                branch_name,
                base_ref,
            } => {
                // Preflight `UNIQUE(project_id, path)` BEFORE invoking `ExistingBranch` so a
                // duplicate registration never runs `git switch` on an already-registered checkout.
                self.preflight_in_place_branch_registration(&project, &existing_workspaces)
                    .await?;

                let effective_base_ref = non_empty_optional_ref(base_ref)
                    .or_else(|| Some(project.default_base_ref.clone()));
                let created = self
                    .vcs
                    .create_workspace(
                        repo_root,
                        WorkspaceCreateSpec::ExistingBranch {
                            branch_name,
                            base_ref: effective_base_ref,
                        },
                    )
                    .await
                    .map_err(|err| map_vcs_error(&err))?;

                (created, None)
            }
            _ => {
                return Err(RpcErrorObject::invalid_params(
                    "unsupported workspace create mode",
                ));
            }
        };

        let created_path = match path_to_utf8(&created.path, "workspace.path") {
            Ok(path) => path,
            Err(err) => {
                if created.vcs_kind == VcsKind::GitWorktree {
                    self.rollback_created_worktree(repo_root, &created.path)
                        .await;
                }
                return Err(err);
            }
        };
        let name = resolve_optional_label(params.name.as_deref())
            .unwrap_or_else(|| created.branch_or_change.clone());

        let workspace = match self
            .insert_workspace(NewWorkspace {
                id: workspace_id,
                project_id: project.id,
                parent_workspace_id,
                name,
                vcs_kind: created.vcs_kind,
                path: created_path,
                branch_or_change: created.branch_or_change,
                base_ref: created.base_ref,
                preview_port: None,
                memory_limit_mb: None,
                sort_order,
                created_at_ms: now_unix_ms(),
            })
            .await
        {
            Ok(workspace) => workspace,
            Err(err) => {
                if created.vcs_kind == VcsKind::GitWorktree {
                    self.rollback_created_worktree(repo_root, &created.path)
                        .await;
                }
                return Err(err);
            }
        };

        Ok(WorkspaceCreateResult { workspace })
    }

    pub(crate) async fn workspace_remove(
        self: &Arc<Self>,
        params: WorkspaceRemoveParams,
    ) -> Result<WorkspaceRemoveResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.workspace_remove_inner(params).await })
            .await
    }

    async fn workspace_remove_inner(
        &self,
        params: WorkspaceRemoveParams,
    ) -> Result<WorkspaceRemoveResult, RpcErrorObject> {
        let initial = self
            .store
            .get_workspace(&params.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("workspace not found: {}", params.workspace_id),
                )
            })?;

        let _project_guard = self.lock_project(&initial.project_id).await;

        // Re-read under the project lifecycle lock in case a concurrent removal already succeeded.
        let target = self
            .store
            .get_workspace(&params.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("workspace not found: {}", params.workspace_id),
                )
            })?;

        let project = self
            .store
            .get_project(&target.project_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("project not found: {}", target.project_id),
                )
            })?;

        let descendants = self
            .store
            .list_descendant_workspaces(&target.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        let descendant_ids: Vec<WorkspaceId> = descendants.iter().map(|ws| ws.id.clone()).collect();
        let direct_child_ids: Vec<WorkspaceId> = descendants
            .iter()
            .filter(|ws| ws.parent_workspace_id.as_ref() == Some(&target.id))
            .map(|ws| ws.id.clone())
            .collect();

        let target_id = target.id.clone();
        let target_name = target.name.clone();
        let (to_remove_leaves_first, removed_workspace_ids, detached_child_ids) =
            match params.child_policy {
                WorkspaceChildPolicy::KeepChildren => {
                    (vec![target], vec![target_id.clone()], direct_child_ids)
                }
                WorkspaceChildPolicy::RemoveChildren => {
                    let mut result_ids = Vec::with_capacity(1 + descendant_ids.len());
                    result_ids.push(target_id.clone());
                    result_ids.extend(descendant_ids.iter().cloned());

                    // Order leaves before parents so child checkouts and DB rows tear down bottom-up.
                    let mut leaves_first = descendants;
                    leaves_first.reverse();
                    leaves_first.push(target);
                    (leaves_first, result_ids, Vec::new())
                }
                _ => {
                    return Err(RpcErrorObject::invalid_params(
                        "unsupported workspace child policy",
                    ));
                }
            };

        // Atomic preflight BEFORE closing sessions or mutating directories on disk.
        if params.remove_mode == RemoveMode::Safe {
            let mut total_dirty: u32 = 0;
            for ws in &to_remove_leaves_first {
                if ws.vcs_kind != VcsKind::GitWorktree {
                    continue;
                }
                let dirty_files = self
                    .inspect_linked_worktree_dirty(Path::new(&ws.path))
                    .await?;
                total_dirty = total_dirty.saturating_add(dirty_files);
            }
            if total_dirty > 0 || !descendant_ids.is_empty() {
                let child_count = descendant_ids.len();
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::DirtyWorkspace {
                        dirty_files: total_dirty,
                        child_workspaces: descendant_ids,
                    },
                    format_dirty_workspace_message(&target_name, total_dirty, child_count),
                ));
            }
        }

        let _removing_guard = self.guard_removing_workspaces(removed_workspace_ids.clone());

        let thread_ids = self
            .collect_threads_for_workspaces(&removed_workspace_ids)
            .await?;
        self.teardown_sessions_for_threads(&thread_ids).await;

        for ws in &to_remove_leaves_first {
            if ws.vcs_kind == VcsKind::GitWorktree {
                self.remove_linked_worktree_on_disk(&project, ws, params.remove_mode)
                    .await?;
            }
        }

        let catalog = self.lock_catalog_mutation().await;
        match params.child_policy {
            WorkspaceChildPolicy::KeepChildren => {
                self.store
                    .delete_workspace(&target_id)
                    .await
                    .map_err(|err| map_store_error(&err))?;
            }
            WorkspaceChildPolicy::RemoveChildren => {
                let delete_ids: Vec<WorkspaceId> = to_remove_leaves_first
                    .iter()
                    .map(|ws| ws.id.clone())
                    .collect();
                self.store
                    .delete_workspaces(&delete_ids)
                    .await
                    .map_err(|err| map_store_error(&err))?;
            }
            _ => {}
        }

        self.event_bus
            .publish_catalog_changed(CatalogChangedNotification::WorkspacesRemoved {
                removed_workspace_ids: removed_workspace_ids.clone(),
                detached_child_ids: detached_child_ids.clone(),
            });
        self.publish_focus_counts_now().await;
        drop(catalog);

        self.prune_thread_locks(&thread_ids).await;
        self.prune_annotation_locks(&removed_workspace_ids).await;

        Ok(WorkspaceRemoveResult {
            removed_workspace_ids,
            detached_child_ids,
        })
    }

    // -------------------------------------------------------------------------
    // Internal lifecycle helpers
    // -------------------------------------------------------------------------

    async fn insert_workspace(&self, new: NewWorkspace) -> Result<Workspace, RpcErrorObject> {
        let _catalog = self.lock_catalog_mutation().await;
        let record = self
            .store
            .create_workspace(new)
            .await
            .map_err(|err| map_create_error(&err, "workspace"))?;
        let workspace = workspace_to_dto(record);
        self.event_bus
            .publish_catalog_changed(CatalogChangedNotification::WorkspaceUpserted {
                workspace: workspace.clone(),
            });
        Ok(workspace)
    }

    async fn detect_project_default_base_ref(
        &self,
        canonical_root: &Path,
    ) -> Result<String, RpcErrorObject> {
        match self.vcs.detect_default_base_ref(canonical_root).await {
            Ok(detected) => Ok(detected),
            Err(VcsError::NotARepository { .. }) => {
                tracing::debug!(
                    path = %canonical_root.display(),
                    "project root is not a git repository; falling back to default base ref"
                );
                Ok(FALLBACK_DEFAULT_BASE_REF.to_owned())
            }
            Err(VcsError::RefNotFound { .. }) => {
                tracing::debug!(
                    path = %canonical_root.display(),
                    "unborn git repository has no resolvable default branch or commit; falling back to default base ref"
                );
                Ok(FALLBACK_DEFAULT_BASE_REF.to_owned())
            }
            Err(err) => Err(map_vcs_error(&err)),
        }
    }

    async fn preflight_in_place_branch_registration(
        &self,
        project: &ProjectRecord,
        existing_workspaces: &[WorkspaceRecord],
    ) -> Result<(), RpcErrorObject> {
        let repo_root = Path::new(&project.root_path);
        let worktrees = self
            .vcs
            .list_worktrees(repo_root)
            .await
            .map_err(|err| map_vcs_error(&err))?;

        let target_checkout = resolve_in_place_checkout_path(repo_root, &worktrees);
        if let Some(existing) = existing_workspaces
            .iter()
            .find(|ws| Path::new(&ws.path) == target_checkout || ws.path == project.root_path)
        {
            return Err(RpcErrorObject::invalid_params(format!(
                "project `{}` already has workspace `{}` registered at `{}`; remove it or create a linked worktree instead",
                project.id, existing.id, existing.path
            )));
        }
        Ok(())
    }

    async fn inspect_linked_worktree_dirty(&self, ws_path: &Path) -> Result<u32, RpcErrorObject> {
        let exists = tokio::fs::try_exists(ws_path).await.map_err(|err| {
            RpcErrorObject::internal_error(format!(
                "failed to inspect workspace directory `{}`: {err}",
                ws_path.display()
            ))
        })?;
        if !exists {
            return Ok(0);
        }

        let status = self
            .vcs
            .inspect_dirty(ws_path)
            .await
            .map_err(|err| map_vcs_error(&err))?;
        Ok(status.dirty_files)
    }

    async fn remove_linked_worktree_on_disk(
        &self,
        project: &ProjectRecord,
        ws: &WorkspaceRecord,
        mode: RemoveMode,
    ) -> Result<(), RpcErrorObject> {
        let repo_root = Path::new(&project.root_path);
        let ws_path = Path::new(&ws.path);
        match self.vcs.remove_workspace(repo_root, ws_path, mode).await {
            Ok(()) => Ok(()),
            Err(VcsError::NotARepository { .. }) if mode == RemoveMode::Force => {
                // Under Force removal, allow deregistering stale DB records whose repository root
                // and worktree directory have both already been deleted externally.
                let repo_exists = tokio::fs::try_exists(repo_root).await.unwrap_or(true);
                let ws_exists = tokio::fs::try_exists(ws_path).await.unwrap_or(true);
                if !repo_exists && !ws_exists {
                    tracing::warn!(
                        workspace_id = %ws.id,
                        path = %ws.path,
                        "repository root and worktree directory are already absent; continuing force deregistration"
                    );
                    Ok(())
                } else {
                    Err(map_vcs_error(&VcsError::NotARepository {
                        path: repo_root.to_path_buf(),
                    }))
                }
            }
            Err(err) => Err(map_vcs_error(&err)),
        }
    }

    async fn rollback_created_worktree(&self, repo_root: &Path, worktree_path: &Path) {
        if let Err(rollback_err) = self
            .vcs
            .remove_workspace(repo_root, worktree_path, RemoveMode::Force)
            .await
        {
            tracing::warn!(
                path = %worktree_path.display(),
                error = %rollback_err,
                "failed to roll back newly created linked worktree after store failure"
            );
        }
    }

    async fn collect_threads_for_workspaces(
        &self,
        workspace_ids: &[WorkspaceId],
    ) -> Result<Vec<ThreadId>, RpcErrorObject> {
        let mut seen = HashSet::new();
        let mut thread_ids = Vec::new();
        for workspace_id in workspace_ids {
            let threads = self
                .store
                .list_threads(Some(workspace_id))
                .await
                .map_err(|err| map_store_error(&err))?;
            for thread in threads {
                if seen.insert(thread.id.clone()) {
                    thread_ids.push(thread.id);
                }
            }
        }
        Ok(thread_ids)
    }

    fn project_worktrees_dir(&self, project_id: &ProjectId) -> Result<PathBuf, RpcErrorObject> {
        validate_safe_path_segment(project_id.as_str(), "project_id")?;
        Ok(self.worktrees_dir.join(project_id.as_str()))
    }

    fn prepare_worktree_target_dir(
        &self,
        project_id: &ProjectId,
        workspace_id: &WorkspaceId,
        branch_name: &str,
    ) -> Result<PathBuf, RpcErrorObject> {
        let project_dir = self.project_worktrees_dir(project_id)?;
        validate_safe_path_segment(workspace_id.as_str(), "workspace_id")?;
        create_private_dir_recursive(&project_dir)?;
        let slug = sanitize_branch_slug(branch_name);
        Ok(project_dir.join(format!("{slug}-{workspace_id}")))
    }
}

/// Maps a [`VcsError`] into a §4.4 structured JSON-RPC error object without parsing stderr text.
#[must_use]
pub fn map_vcs_error(err: &VcsError) -> RpcErrorObject {
    match err {
        VcsError::BranchInUse { conflict_path, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::BranchInUse {
                conflict_path: conflict_path.to_string_lossy().into_owned(),
            },
            err.to_string(),
        ),
        VcsError::DirtyWorkspace { dirty_files, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: *dirty_files,
                child_workspaces: Vec::new(),
            },
            err.to_string(),
        ),
        VcsError::BranchAlreadyExists { .. }
        | VcsError::BranchNotFound { .. }
        | VcsError::RefNotFound { .. }
        | VcsError::NotARepository { .. }
        | VcsError::BareRepository { .. }
        | VcsError::TargetDirExists { .. }
        | VcsError::CannotRemoveMainWorktree { .. }
        | VcsError::NotAWorktree { .. }
        | VcsError::InvalidInput { .. } => RpcErrorObject::invalid_params(err.to_string()),
        _ => RpcErrorObject::internal_error(err.to_string()),
    }
}

fn next_workspace_sort_order(existing: &[WorkspaceRecord]) -> i64 {
    existing
        .iter()
        .map(|ws| ws.sort_order)
        .max()
        .map_or(0, |max| max.saturating_add(1))
}

/// Treats `None` and `Some("")` as omitted while preserving non-empty strings verbatim so VCS
/// validation rejects malformed whitespace or leading flags.
fn non_empty_optional_ref(raw: Option<String>) -> Option<String> {
    raw.filter(|value| !value.is_empty())
}

/// Resolves the canonical working-tree root that `ExistingBranch` will bind to for `repo_root`,
/// choosing the deepest non-bare worktree entry whose path is an ancestor of `repo_root`.
fn resolve_in_place_checkout_path(repo_root: &Path, worktrees: &[WorktreeInfo]) -> PathBuf {
    worktrees
        .iter()
        .filter(|wt| !wt.is_bare() && repo_root.starts_with(&wt.path))
        .max_by_key(|wt| wt.path.components().count())
        .map_or_else(|| repo_root.to_path_buf(), |wt| wt.path.clone())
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

fn create_private_dir_recursive(path: &Path) -> Result<(), RpcErrorObject> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|err| {
        RpcErrorObject::internal_error(format!(
            "failed to create managed worktrees directory `{}`: {err}",
            path.display()
        ))
    })
}

fn format_dirty_workspace_message(name: &str, dirty_files: u32, child_count: usize) -> String {
    match (dirty_files > 0, child_count > 0) {
        (true, true) => format!(
            "workspace `{name}` has {dirty_files} uncommitted or untracked file(s) and {child_count} child workspace(s)"
        ),
        (true, false) => {
            format!("workspace `{name}` has {dirty_files} uncommitted or untracked file(s)")
        }
        (false, true) => format!("workspace `{name}` has {child_count} child workspace(s)"),
        (false, false) => format!("workspace `{name}` cannot be safely removed"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use harn_protocol::{
        RPC_CODE_BRANCH_IN_USE, RPC_CODE_DIRTY_WORKSPACE, RPC_CODE_INTERNAL_ERROR,
        RPC_CODE_INVALID_PARAMS,
    };

    use super::*;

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
    fn map_vcs_error_maps_structured_and_standard_rpc_codes() {
        let branch_in_use = map_vcs_error(&VcsError::BranchInUse {
            branch: "feat/auth".to_owned(),
            conflict_path: PathBuf::from("/tmp/wt-auth"),
        });
        assert_eq!(branch_in_use.code, RPC_CODE_BRANCH_IN_USE);
        assert_eq!(
            branch_in_use.kind(),
            Some(&RpcErrorKind::BranchInUse {
                conflict_path: "/tmp/wt-auth".to_owned(),
            })
        );

        let dirty = map_vcs_error(&VcsError::DirtyWorkspace {
            path: PathBuf::from("/tmp/wt-dirty"),
            dirty_files: 4,
        });
        assert_eq!(dirty.code, RPC_CODE_DIRTY_WORKSPACE);
        assert_eq!(
            dirty.kind(),
            Some(&RpcErrorKind::DirtyWorkspace {
                dirty_files: 4,
                child_workspaces: Vec::new(),
            })
        );

        for param_err in [
            VcsError::BranchAlreadyExists {
                branch: "dup".to_owned(),
            },
            VcsError::BranchNotFound {
                branch: "missing".to_owned(),
            },
            VcsError::RefNotFound {
                reference: "badref".to_owned(),
            },
            VcsError::NotARepository {
                path: PathBuf::from("/tmp/plain"),
            },
            VcsError::BareRepository {
                path: PathBuf::from("/tmp/bare.git"),
            },
            VcsError::TargetDirExists {
                path: PathBuf::from("/tmp/occupied"),
            },
            VcsError::CannotRemoveMainWorktree {
                path: PathBuf::from("/tmp/repo"),
            },
            VcsError::NotAWorktree {
                path: PathBuf::from("/tmp/other"),
            },
            VcsError::InvalidInput {
                field: "branch_name",
                reason: "empty".to_owned(),
            },
        ] {
            let mapped = map_vcs_error(&param_err);
            assert_eq!(
                mapped.code, RPC_CODE_INVALID_PARAMS,
                "expected invalid_params for {param_err:?}"
            );
        }

        for internal_err in [
            VcsError::CommandFailed {
                program: "git".to_owned(),
                args: "worktree remove".to_owned(),
                exit_code: Some(128),
                stderr: "fatal: worktree is locked".to_owned(),
            },
            VcsError::CommandTimedOut {
                program: "git".to_owned(),
                args: "status".to_owned(),
                timeout_secs: 30,
            },
            VcsError::ProcessIo {
                program: "git".to_owned(),
                source: io::Error::new(io::ErrorKind::NotFound, "missing"),
            },
            VcsError::ParseOutput {
                command: "worktree list",
                reason: "bad porcelain".to_owned(),
            },
        ] {
            let mapped = map_vcs_error(&internal_err);
            assert_eq!(
                mapped.code, RPC_CODE_INTERNAL_ERROR,
                "expected internal_error for {internal_err:?}"
            );
        }
    }
}
