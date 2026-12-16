//! Coordinates project and workspace lifecycle operations, checkout diffs, and catalog changes.

pub(crate) mod fs;
mod guards;
mod paths;
mod removal;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use harn_protocol::{
    AutoWakeHold, CatalogChangedNotification, EnvironmentId, ProjectAddParams, ProjectAddResult,
    ProjectId, ProjectListParams, ProjectListResult, ProjectRemoveParams, ProjectRemoveResult,
    RemoveMode, RpcErrorKind, RpcErrorObject, ThreadId, VcsKind, WorkerCancelReason, Workspace,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceDiffParams,
    WorkspaceDiffResult, WorkspaceId, WorkspaceListParams, WorkspaceListResult,
    WorkspaceRegisterLocalParams, WorkspaceRegisterLocalResult, WorkspaceRemoveParams,
    WorkspaceRemoveResult,
};
use harn_store::{NewProject, NewWorkspace, ProjectRecord, WorkspaceRecord};
use harn_vcs::{
    ChildWorktreeSpec, CreatedWorkspace, VcsError, WorkspaceCreateSpec, WorktreeBranch,
    WorktreeInfo,
};

use crate::ids::{next_project_id, next_workspace_id, now_unix_ms};
use crate::runtime::{
    DaemonRuntime, map_create_error, map_store_error, path_to_utf8, project_to_dto,
    resolve_optional_label, validate_existing_directory, workspace_to_dto,
};
use fs::WorkspaceFs;
use guards::{ProjectLockGuard, WorkspaceGuards};
use paths::WorktreePaths;
use removal::WorkspaceRemovalPlan;

enum RemovalScope {
    Project,
    Workspaces,
}

/// Groups workspace paths and lifecycle synchronization for one daemon.
pub(crate) struct Workspaces {
    paths: WorktreePaths,
    /// Serializes annotation changes and tracks workspace teardown.
    pub(crate) guards: WorkspaceGuards,
}

impl Workspaces {
    /// Initializes lifecycle state for the configured worktree root.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            paths: WorktreePaths::new(root),
            guards: WorkspaceGuards::default(),
        }
    }
}

/// Describes a child checkout relative to an existing workspace.
pub(crate) struct ChildWorktreeProvisionRequest {
    /// Identifies the workspace from which to derive the checkout.
    pub(crate) parent_workspace_id: WorkspaceId,
    /// Names the new branch.
    pub(crate) branch_name: String,
    /// Overrides the branch name used as the display label.
    pub(crate) name: Option<String>,
    /// Pins the child to a specific revision instead of the parent's current head.
    pub(crate) base_ref_override: Option<String>,
}

/// Fallback default base reference used when a project directory is not a Git repository or is an
/// unborn repository without a symbolic branch or commit.
const FALLBACK_DEFAULT_BASE_REF: &str = "main";

/// Labels a Git checkout whose HEAD points directly to a commit.
const DETACHED_HEAD_LABEL: &str = "detached HEAD";

/// Labels a registered directory outside a Git working tree.
const LOCAL_DIRECTORY_LABEL: &str = "local";

fn default_dir_name(path: &Path, fallback: &'static str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

impl DaemonRuntime {
    /// Returns the registered checkout's diff and summary.
    ///
    /// # Errors
    ///
    /// Returns a lookup or VCS error if the checkout cannot be diffed.
    pub(crate) async fn workspace_diff(
        &self,
        params: WorkspaceDiffParams,
    ) -> Result<WorkspaceDiffResult, RpcErrorObject> {
        let workspace = self.load_workspace(&params.workspace_id).await?;
        let diff =
            WorkspaceFs::diff(self.vcs.as_ref(), &workspace, params.scope, params.detail).await?;

        Ok(WorkspaceDiffResult {
            workspace_id: workspace.id,
            scope: params.scope,
            detail: params.detail,
            base_ref: workspace.base_ref,
            files: diff.files,
            total_additions: diff.total_additions,
            total_deletions: diff.total_deletions,
            is_truncated: diff.is_truncated,
        })
    }

    /// Loads a workspace or reports its missing catalog entry.
    ///
    /// # Errors
    ///
    /// Returns a store error or [`RpcErrorKind::NotFound`] for an unknown workspace.
    pub(crate) async fn load_workspace(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<WorkspaceRecord, RpcErrorObject> {
        self.store
            .get_workspace(workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("workspace not found: {workspace_id}"),
                )
            })
    }

    /// Lists projects in the requested environment.
    ///
    /// # Errors
    ///
    /// Returns a store error if the project catalog cannot be read.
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

    /// Registers a local project and publishes its catalog entry.
    ///
    /// # Errors
    ///
    /// Reports invalid paths, VCS failures, or catalog conflicts.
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
            let catalog = runtime.lock_catalog_mutation().await;
            let record = runtime
                .store
                .create_project(new)
                .await
                .map_err(|err| map_create_error(&err, "project"))?;

            let project = project_to_dto(record);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProjectUpserted {
                project: project.clone(),
            });
            Ok(ProjectAddResult { project })
        })
        .await
    }

    /// Removes the project and its managed checkouts after session teardown.
    ///
    /// # Errors
    ///
    /// Reports a failed safety check, checkout removal, or catalog change.
    pub(crate) async fn project_remove(
        self: &Arc<Self>,
        params: ProjectRemoveParams,
    ) -> Result<ProjectRemoveResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.project_remove_inner(params).await })
            .await
    }

    async fn project_remove_inner(
        self: &Arc<Self>,
        params: ProjectRemoveParams,
    ) -> Result<ProjectRemoveResult, RpcErrorObject> {
        let project_guard = self
            .workspaces
            .guards
            .lock_project(&params.project_id)
            .await;

        let project = self.load_project(&params.project_id).await?;

        let workspaces = self
            .store
            .list_workspaces(Some(&project.id))
            .await
            .map_err(|err| map_store_error(&err))?;

        let plan = WorkspaceRemovalPlan::for_project(workspaces);

        // Atomic preflight: check every linked worktree before closing sessions or mutating disk.
        if params.remove_mode == RemoveMode::Safe {
            let mut total_dirty: u32 = 0;
            let mut dirty_workspace_ids = Vec::new();
            for ws in plan.managed_worktrees_leaf_first() {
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

        let removed_workspace_ids = plan.removed_workspace_ids().to_vec();
        self.teardown_workspaces(
            &project,
            &plan,
            params.remove_mode,
            project_guard,
            RemovalScope::Project,
        )
        .await?;

        Ok(ProjectRemoveResult {
            project_id: project.id,
            removed_workspace_ids,
        })
    }

    /// Lists workspaces in catalog order, optionally scoped to a project.
    ///
    /// # Errors
    ///
    /// Returns a store error if the workspace catalog cannot be read.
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

    /// Registers an existing directory without taking ownership of its contents.
    ///
    /// # Errors
    ///
    /// Reports an unknown project, invalid directory, branch lookup failure, or catalog conflict.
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
        let _project_guard = self
            .workspaces
            .guards
            .lock_project(&params.project_id)
            .await;

        let project = self.load_project(&params.project_id).await?;

        let canonical_path = validate_existing_directory(&params.path, "path")?;
        let path_str = path_to_utf8(&canonical_path, "path")?;
        let name = resolve_optional_label(params.name.as_deref())
            .unwrap_or_else(|| default_dir_name(&canonical_path, "workspace"));
        let branch_or_change = match resolve_optional_label(params.branch_or_change.as_deref()) {
            Some(label) => label,
            None => match self.vcs.current_branch(&canonical_path).await {
                Ok(Some(branch)) => branch,
                Ok(None) => DETACHED_HEAD_LABEL.to_owned(),
                Err(VcsError::NotARepository { .. } | VcsError::BareRepository { .. }) => {
                    LOCAL_DIRECTORY_LABEL.to_owned()
                }
                Err(err) => return Err(map_vcs_error(&err)),
            },
        };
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

    /// Creates a linked worktree or registers an existing branch in place.
    ///
    /// # Errors
    ///
    /// Reports invalid parameters, VCS failures, or catalog conflicts.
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
        let guard = self
            .workspaces
            .guards
            .lock_project(&params.project_id)
            .await;
        let project = self.load_project(&params.project_id).await?;
        let workspace = match params.mode {
            WorkspaceCreateMode::NewWorktree {
                branch_name,
                base_ref,
                parent_workspace_id: Some(parent_workspace_id),
            } => {
                self.provision_child_worktree_locked(
                    &guard,
                    &project,
                    ChildWorktreeProvisionRequest {
                        parent_workspace_id,
                        branch_name,
                        name: params.name,
                        base_ref_override: non_empty_optional_ref(base_ref),
                    },
                )
                .await?
            }
            WorkspaceCreateMode::NewWorktree {
                branch_name,
                base_ref,
                parent_workspace_id: None,
            } => {
                self.create_worktree(
                    &project,
                    None,
                    branch_name,
                    params.name,
                    non_empty_optional_ref(base_ref),
                )
                .await?
            }
            WorkspaceCreateMode::ExistingBranch {
                branch_name,
                base_ref,
            } => {
                let existing = self
                    .store
                    .list_workspaces(Some(&project.id))
                    .await
                    .map_err(|err| map_store_error(&err))?;
                // Switching branches must not mutate a checkout that is already registered.
                self.preflight_in_place_branch_registration(&project, &existing)
                    .await?;
                let created = self
                    .vcs
                    .create_workspace(
                        Path::new(&project.root_path),
                        WorkspaceCreateSpec::ExistingBranch {
                            branch_name,
                            base_ref: non_empty_optional_ref(base_ref)
                                .or_else(|| Some(project.default_base_ref.clone())),
                        },
                    )
                    .await
                    .map_err(|err| map_vcs_error(&err))?;
                self.persist_created_workspace(
                    &project,
                    next_workspace_id(),
                    None,
                    params.name,
                    next_workspace_sort_order(&existing),
                    created,
                )
                .await?
            }
            _ => {
                return Err(RpcErrorObject::invalid_params(
                    "unsupported workspace create mode",
                ));
            }
        };
        Ok(WorkspaceCreateResult { workspace })
    }

    /// Provisions and publishes a child checkout within the caller's runtime-owned operation.
    ///
    /// # Cancel safety
    ///
    /// Dropping this future during checkout creation or persistence can leave a partial checkout.
    ///
    /// # Errors
    ///
    /// Returns a lookup, VCS, or persistence error if provisioning fails.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Worker Dispatch will call this entry point without an existing project lock"
        )
    )]
    pub(crate) async fn provision_child_worktree(
        &self,
        req: ChildWorktreeProvisionRequest,
    ) -> Result<Workspace, RpcErrorObject> {
        let parent = self.load_workspace(&req.parent_workspace_id).await?;
        let guard = self
            .workspaces
            .guards
            .lock_project(&parent.project_id)
            .await;
        let project = self.load_project(&parent.project_id).await?;
        self.provision_child_worktree_locked(&guard, &project, req)
            .await
    }

    async fn provision_child_worktree_locked(
        &self,
        _guard: &ProjectLockGuard,
        project: &ProjectRecord,
        req: ChildWorktreeProvisionRequest,
    ) -> Result<Workspace, RpcErrorObject> {
        let parent = self.load_workspace(&req.parent_workspace_id).await?;
        if parent.project_id != project.id {
            return Err(RpcErrorObject::invalid_params(format!(
                "parent workspace `{}` belongs to project `{}`, expected `{}`",
                parent.id, parent.project_id, project.id
            )));
        }
        self.create_worktree(
            project,
            Some(parent),
            req.branch_name,
            req.name,
            req.base_ref_override,
        )
        .await
    }

    async fn create_worktree(
        &self,
        project: &ProjectRecord,
        parent: Option<WorkspaceRecord>,
        branch_name: String,
        name: Option<String>,
        base_ref: Option<String>,
    ) -> Result<Workspace, RpcErrorObject> {
        let existing = self
            .store
            .list_workspaces(Some(&project.id))
            .await
            .map_err(|err| map_store_error(&err))?;
        let sort_order = next_workspace_sort_order(&existing);
        let workspace_id = next_workspace_id();
        let repo_root = Path::new(&project.root_path);
        let paths = &self.workspaces.paths;
        let result = async {
            let target_dir = paths.prepare_target_dir(&project.id, &workspace_id, &branch_name)?;
            let created = if let Some(parent) = &parent {
                self.vcs
                    .create_child_workspace(
                        repo_root,
                        ChildWorktreeSpec {
                            parent_workspace_path: PathBuf::from(&parent.path),
                            branch_name,
                            target_dir,
                            base_ref_override: base_ref,
                        },
                    )
                    .await
            } else {
                self.vcs
                    .create_workspace(
                        repo_root,
                        WorkspaceCreateSpec::NewWorktree {
                            target_dir,
                            branch: WorktreeBranch::NewBranch {
                                branch_name,
                                base_ref: base_ref
                                    .unwrap_or_else(|| project.default_base_ref.clone()),
                            },
                        },
                    )
                    .await
            }
            .map_err(|err| map_vcs_error(&err))?;
            self.persist_created_workspace(
                project,
                workspace_id,
                parent.map(|ws| ws.id),
                name,
                sort_order,
                created,
            )
            .await
        }
        .await;
        if result.is_err() {
            paths.remove_project_dir_if_empty(&project.id).await;
        }
        result
    }

    async fn persist_created_workspace(
        &self,
        project: &ProjectRecord,
        id: WorkspaceId,
        parent_workspace_id: Option<WorkspaceId>,
        name: Option<String>,
        sort_order: i64,
        created: CreatedWorkspace,
    ) -> Result<Workspace, RpcErrorObject> {
        let result = async {
            let path = path_to_utf8(&created.path, "workspace.path")?;
            let name = resolve_optional_label(name.as_deref())
                .unwrap_or_else(|| created.branch_or_change.clone());
            self.insert_workspace(NewWorkspace {
                id,
                project_id: project.id.clone(),
                parent_workspace_id,
                name,
                vcs_kind: created.vcs_kind,
                path,
                branch_or_change: created.branch_or_change,
                base_ref: created.base_ref,
                preview_port: None,
                memory_limit_mb: None,
                sort_order,
                created_at_ms: now_unix_ms(),
            })
            .await
        }
        .await;
        if result.is_err() && created.vcs_kind.is_managed_worktree() {
            self.rollback_created_worktree(Path::new(&project.root_path), &created.path)
                .await;
        }
        result
    }

    /// Removes a workspace and applies the requested policy to its children.
    ///
    /// # Errors
    ///
    /// Reports a failed safety check, checkout removal, or catalog change.
    pub(crate) async fn workspace_remove(
        self: &Arc<Self>,
        params: WorkspaceRemoveParams,
    ) -> Result<WorkspaceRemoveResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.workspace_remove_inner(params).await })
            .await
    }

    async fn workspace_remove_inner(
        self: &Arc<Self>,
        params: WorkspaceRemoveParams,
    ) -> Result<WorkspaceRemoveResult, RpcErrorObject> {
        let initial = self.load_workspace(&params.workspace_id).await?;
        let project_guard = self
            .workspaces
            .guards
            .lock_project(&initial.project_id)
            .await;

        // A concurrent removal may have completed while waiting for the project lock.
        let target = self.load_workspace(&params.workspace_id).await?;
        let project = self.load_project(&target.project_id).await?;

        let descendants = self
            .store
            .list_descendant_workspaces(&target.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        let target_name = target.name.clone();
        let plan = WorkspaceRemovalPlan::for_workspace(target, descendants, params.child_policy)?;

        if params.remove_mode == RemoveMode::Safe {
            let mut total_dirty: u32 = 0;
            for ws in plan.managed_worktrees_leaf_first() {
                let dirty_files = self
                    .inspect_linked_worktree_dirty(Path::new(&ws.path))
                    .await?;
                total_dirty = total_dirty.saturating_add(dirty_files);
            }
            let descendant_ids = plan.descendant_ids();
            if total_dirty > 0 || !descendant_ids.is_empty() {
                let child_count = descendant_ids.len();
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::DirtyWorkspace {
                        dirty_files: total_dirty,
                        child_workspaces: descendant_ids.to_vec(),
                    },
                    format_dirty_workspace_message(&target_name, total_dirty, child_count),
                ));
            }
        }

        let detached_child_ids = plan.detached_child_ids().to_vec();
        let removed_workspace_ids = plan.removed_workspace_ids().to_vec();
        self.teardown_workspaces(
            &project,
            &plan,
            params.remove_mode,
            project_guard,
            RemovalScope::Workspaces,
        )
        .await?;

        Ok(WorkspaceRemoveResult {
            removed_workspace_ids,
            detached_child_ids,
        })
    }

    async fn load_project(&self, id: &ProjectId) -> Result<ProjectRecord, RpcErrorObject> {
        self.store
            .get_project(id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("project not found: {id}"),
                )
            })
    }

    async fn teardown_workspaces(
        self: &Arc<Self>,
        project: &ProjectRecord,
        plan: &WorkspaceRemovalPlan,
        mode: RemoveMode,
        project_guard: ProjectLockGuard,
        scope: RemovalScope,
    ) -> Result<(), RpcErrorObject> {
        let removed_workspace_ids = plan.removed_workspace_ids();
        let removing_guard = self
            .workspaces
            .guards
            .guard_removing(&project_guard, removed_workspace_ids.to_vec());
        let thread_ids = self
            .collect_threads_for_workspaces(removed_workspace_ids)
            .await?;
        self.threads
            .teardown_sessions_for_threads(&thread_ids)
            .await;
        let settled_batches = self
            .store
            .settle_worker_runs_for_threads(
                &thread_ids,
                WorkerCancelReason::WorkspaceRemoved,
                now_unix_ms(),
            )
            .await
            .map_err(|e| map_store_error(&e))?;

        // A disk or catalog failure must still deliver settled results to surviving parents.
        let result = async {
            for ws in plan.managed_worktrees_leaf_first() {
                self.remove_linked_worktree_on_disk(project, ws, mode)
                    .await?;
            }
            self.workspaces
                .paths
                .remove_project_dir_if_empty(&project.id)
                .await;
            let catalog = self.lock_catalog_mutation().await;
            let change = match scope {
                RemovalScope::Project => {
                    self.store
                        .delete_project(&project.id)
                        .await
                        .map_err(|e| map_store_error(&e))?;
                    CatalogChangedNotification::ProjectRemoved {
                        project_id: project.id.clone(),
                        removed_workspace_ids: removed_workspace_ids.to_vec(),
                    }
                }
                RemovalScope::Workspaces => {
                    let delete_ids: Vec<_> = plan
                        .removal_order()
                        .iter()
                        .map(|ws| ws.id.clone())
                        .collect();
                    self.store
                        .delete_workspaces(&delete_ids)
                        .await
                        .map_err(|e| map_store_error(&e))?;
                    CatalogChangedNotification::WorkspacesRemoved {
                        removed_workspace_ids: removed_workspace_ids.to_vec(),
                        detached_child_ids: plan.detached_child_ids().to_vec(),
                    }
                }
            };
            self.streams.clear_workspaces(removed_workspace_ids);
            catalog.publish_catalog_changed(change);
            catalog.publish_focus(self.store()).await;
            drop(catalog);
            self.threads.prune_thread_locks(&thread_ids).await;
            self.workspaces
                .guards
                .prune_annotation_locks(removed_workspace_ids)
                .await;
            Ok(())
        }
        .await;
        if result.is_err() {
            // Keep the removal fence up until subscribers see the surviving local parents.
            let catalog = self.lock_catalog_mutation().await;
            let mut published = HashSet::new();
            for batch in &settled_batches {
                let parent = &batch.parent_thread_id;
                if !thread_ids.contains(parent) {
                    continue;
                }
                if published.insert(parent) {
                    match self.store.get_thread(parent).await {
                        Ok(Some(thread)) if thread.hold_auto_wake => {
                            catalog.publish_hold(&thread, AutoWakeHold::Hold, thread.updated_at_ms)
                        }
                        Ok(_) => {}
                        Err(error) => {
                            tracing::error!(
                                %parent,
                                %error,
                                "failed to reload worker hold after removal failure"
                            )
                        }
                    }
                }
                catalog.publish_worker_batch(batch.clone());
            }
        }
        drop(removing_guard);
        if matches!(scope, RemovalScope::Project) && result.is_ok() {
            self.workspaces
                .guards
                .prune_project_lock(project_guard)
                .await;
        } else {
            drop(project_guard)
        }
        for batch in settled_batches {
            if !thread_ids.contains(&batch.parent_thread_id) {
                self.worker_settled(&batch.parent_thread_id, &batch.batch_id)
                    .await;
            }
        }
        result
    }

    async fn insert_workspace(&self, new: NewWorkspace) -> Result<Workspace, RpcErrorObject> {
        let catalog = self.lock_catalog_mutation().await;
        let record = self
            .store
            .create_workspace(new)
            .await
            .map_err(|err| map_create_error(&err, "workspace"))?;
        let workspace = workspace_to_dto(record);
        catalog.publish_catalog_changed(CatalogChangedNotification::WorkspaceUpserted {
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

    #[tokio::test]
    async fn provision_child_uses_pinned_commit_and_publishes_persisted_workspace() {
        use crate::drivers::DriverRegistry;
        use crate::runtime::BroadcastMessage;
        use harn_ledger::AccountHomes;
        use harn_store::{Store, TursoStore};
        use harn_vcs::GitVcs;

        let root = std::env::temp_dir().join(format!("harn-child-{}", next_project_id()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .args(["-c", "user.name=Harn", "-c", "user.email=harn@test.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-m", "base"]);
        let pinned = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "--allow-empty", "-m", "advance"]);

        let store = Arc::new(TursoStore::open(root.join("store.db")).await.unwrap());
        store.migrate().await.unwrap();

        let runtime = DaemonRuntime::initialize(
            store.clone(),
            DriverRegistry::empty(),
            Arc::new(GitVcs::new()),
            AccountHomes::new(root.join("accounts")),
            root.join("worktrees"),
            tokio::sync::watch::channel(false).0,
            false,
            None,
        )
        .await
        .unwrap();
        let path = repo.to_str().unwrap().to_owned();
        let project = runtime
            .project_add(ProjectAddParams {
                root_path: path.clone(),
                name: None,
                default_base_ref: None,
            })
            .await
            .unwrap()
            .project;
        let parent = runtime
            .workspace_register_local(WorkspaceRegisterLocalParams {
                project_id: project.id.clone(),
                name: None,
                path,
                branch_or_change: None,
                base_ref: None,
            })
            .await
            .unwrap()
            .workspace;
        let mut events = runtime.subscribe_broadcast();
        let request = |base: &str| ChildWorktreeProvisionRequest {
            parent_workspace_id: parent.id.clone(),
            branch_name: "child".to_owned(),
            name: Some("Pinned child".to_owned()),
            base_ref_override: Some(base.to_owned()),
        };
        assert!(
            runtime
                .provision_child_worktree(request("missing-base"))
                .await
                .is_err()
        );
        assert!(!root.join("worktrees").join(project.id.as_str()).exists());
        let child = runtime
            .provision_child_worktree(request(&pinned))
            .await
            .unwrap();
        assert_eq!(child.parent_workspace_id, Some(parent.id));
        assert_eq!(child.name, "Pinned child");
        assert_eq!(child.base_ref, pinned);
        assert_eq!(git(Path::new(&child.path), &["rev-parse", "HEAD"]), pinned);
        assert_eq!(
            workspace_to_dto(runtime.load_workspace(&child.id).await.unwrap()),
            child
        );
        assert!(matches!(events.try_recv().unwrap().message.as_ref(),
            BroadcastMessage::CatalogChanged(CatalogChangedNotification::WorkspaceUpserted { workspace }) if workspace == &child));

        runtime.shutdown().await.unwrap();
        drop(runtime);
        Arc::try_unwrap(store).unwrap().close().await.unwrap();
        std::fs::remove_dir_all(root).unwrap();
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
