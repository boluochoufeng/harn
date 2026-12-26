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
    RemoveMode, RpcErrorKind, RpcErrorObject, ThreadId, WorkerCancelReason, Workspace,
    WorkspaceChildPolicy, WorkspaceCreateMode, WorkspaceCreateParams,
    WorkspaceCreatePreflightParams, WorkspaceCreatePreflightResult, WorkspaceCreateResult,
    WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceId, WorkspaceListParams,
    WorkspaceListResult, WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use harn_store::{
    NewProject, NewRootWorkspace, NewWorkspace, ProjectRecord, RootWorkspaceKind, WorkspaceRecord,
};
use harn_vcs::{
    ChildWorktreeSpec, CreatedWorkspace, NewWorktreeSpec, VcsError, WorktreeBranch, WorktreeLock,
    WorktreePreflightTarget,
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

/// Prefix for daemon-generated worktree branch names when the caller omits `branch_name`.
const AUTO_BRANCH_PREFIX: &str = "harn-";

/// Trailing hex characters sliced from `next_workspace_id()` (`salt(4) + seq(6)`) to keep
/// generated branch names short and collision-resistant.
const AUTO_BRANCH_ID_SUFFIX_LEN: usize = 10;

/// Maximum collision retries when an auto-generated branch name already exists or is in use.
const MAX_AUTO_BRANCH_RETRIES: usize = 8;

enum NewBranchName {
    Auto,
    Explicit(String),
}

fn auto_branch_name(workspace_id: &WorkspaceId) -> String {
    let raw = workspace_id.as_str();
    let start = raw.len().saturating_sub(AUTO_BRANCH_ID_SUFFIX_LEN);
    // `next_workspace_id` always yields strictly lowercase ASCII (`ws_<22hex>`).
    format!("{AUTO_BRANCH_PREFIX}{}", &raw[start..])
}

enum WorktreeSource<'a> {
    New {
        parent: Option<&'a WorkspaceRecord>,
        branch: NewBranchName,
    },
    Existing(String),
}

impl From<Option<String>> for NewBranchName {
    fn from(value: Option<String>) -> Self {
        value.map_or(Self::Auto, Self::Explicit)
    }
}

/// Holds the pinned base and rollback list until the batch reservation commits.
pub(crate) struct WorkerWorktrees<'a> {
    runtime: &'a DaemonRuntime,
    parent: &'a WorkspaceRecord,
    project: ProjectRecord,
    base_oid: String,
    sort_order: i64,
    created_on_disk: Vec<(PathBuf, String)>,
}

impl WorkerWorktrees<'_> {
    /// Stages a checkout for registration in the batch transaction.
    pub(crate) async fn create(
        &mut self,
        branch: Option<String>,
    ) -> Result<NewWorkspace, RpcErrorObject> {
        let (id, created) = self
            .runtime
            .create_worktree_on_disk(
                &self.project,
                WorktreeSource::New {
                    parent: Some(self.parent),
                    branch: branch.into(),
                },
                Some(self.base_oid.clone()),
            )
            .await?;
        self.created_on_disk
            .push((created.path.clone(), created.branch_or_change.clone()));
        let record = worktree_record(
            &self.project,
            id,
            Some(self.parent.id.clone()),
            None,
            self.sort_order,
            &created,
        )?;
        self.sort_order = self.sort_order.saturating_add(1);
        Ok(record)
    }

    /// Removes uncommitted checkouts and only branches still pointing at the pinned base.
    pub(crate) async fn rollback(self) {
        let repo = Path::new(&self.project.root_path);
        for (path, branch) in self.created_on_disk.into_iter().rev() {
            if self.runtime.rollback_created_worktree(repo, &path).await
                && let Err(error) = self
                    .runtime
                    .vcs
                    .delete_local_branch_at_oid(repo, &branch, &self.base_oid)
                    .await
            {
                tracing::warn!(%error, %branch, "failed to roll back worker branch");
            }
        }
        self.runtime
            .workspaces
            .paths
            .remove_project_dir_if_empty(&self.project.id)
            .await;
    }
}

fn worktree_record(
    project: &ProjectRecord,
    id: WorkspaceId,
    parent_workspace_id: Option<WorkspaceId>,
    name: Option<String>,
    sort_order: i64,
    created: &CreatedWorkspace,
) -> Result<NewWorkspace, RpcErrorObject> {
    let path = path_to_utf8(&created.path, "workspace.path")?;
    let name =
        resolve_optional_label(name.as_deref()).unwrap_or_else(|| created.branch_or_change.clone());
    Ok(NewWorkspace {
        id,
        project_id: project.id.clone(),
        parent_workspace_id,
        name,
        vcs_kind: created.vcs_kind,
        path,
        branch_or_change: created.branch_or_change.clone(),
        base_ref: created.base_ref.clone(),
        preview_port: None,
        memory_limit_mb: None,
        sort_order,
        created_at_ms: now_unix_ms(),
    })
}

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

    /// Atomically registers a project and its root, publishing both catalog entries.
    ///
    /// # Errors
    ///
    /// Reports invalid paths, VCS failures, or catalog conflicts.
    pub(crate) async fn project_add(
        self: &Arc<Self>,
        params: ProjectAddParams,
    ) -> Result<ProjectAddResult, RpcErrorObject> {
        let canonical_root = validate_existing_directory(&params.root_path, "root_path")?;
        if self.workspaces.paths.contains_path(&canonical_root) {
            return Err(RpcErrorObject::invalid_params(
                "cannot add a project inside the daemon worktrees directory",
            ));
        }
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

        let (root_kind, branch_or_change) = match self.vcs.current_branch(&canonical_root).await {
            Ok(Some(branch)) => (RootWorkspaceKind::GitRepository, branch),
            Ok(None) => (
                RootWorkspaceKind::GitRepository,
                DETACHED_HEAD_LABEL.to_owned(),
            ),
            Err(VcsError::NotARepository { .. } | VcsError::BareRepository { .. }) => (
                RootWorkspaceKind::PlainDirectory,
                LOCAL_DIRECTORY_LABEL.to_owned(),
            ),
            Err(err) => return Err(map_vcs_error(&err)),
        };
        let root = NewRootWorkspace {
            id: next_workspace_id(),
            kind: root_kind,
            branch_or_change,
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
            let (record, root) = runtime
                .store
                .create_project_with_root_workspace(new, root)
                .await
                .map_err(|err| map_create_error(&err, "project"))?;

            let project = project_to_dto(record);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProjectUpserted {
                project: project.clone(),
            });
            let workspace = workspace_to_dto(root);
            catalog.publish_catalog_changed(CatalogChangedNotification::WorkspaceUpserted {
                workspace: workspace.clone(),
            });
            Ok(ProjectAddResult { project, workspace })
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

        ensure_expected_workspace_set(
            &params.expected_workspace_ids,
            &workspaces,
            format!(
                "workspaces of project `{}` changed; review the updated list and try again",
                project.name
            ),
        )?;
        let plan = WorkspaceRemovalPlan::for_project(workspaces);
        if params.remove_mode == RemoveMode::Safe {
            self.ensure_no_locked_managed_worktrees(&project, &plan)
                .await?;
            self.ensure_no_dirty_managed_worktrees(&plan, &project.name)
                .await?;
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

    /// Checks worktree creation without taking a mutation lock.
    ///
    /// # Errors
    ///
    /// Reports unknown or mismatched catalog entries and unexpected Git failures.
    ///
    /// # Cancel safety
    ///
    /// Safe to cancel because catalog and Git operations are read-only.
    pub(crate) async fn workspace_preflight_create(
        &self,
        params: WorkspaceCreatePreflightParams,
    ) -> Result<WorkspaceCreatePreflightResult, RpcErrorObject> {
        let project = self.load_project(&params.project_id).await?;
        let target = if let Some(id) = params.parent_workspace_id {
            let parent = self.load_workspace(&id).await?;
            if parent.project_id != project.id {
                return Err(RpcErrorObject::invalid_params(
                    "parent workspace belongs to another project",
                ));
            }
            WorktreePreflightTarget::Child {
                parent_workspace_path: parent.path.into(),
                base_ref_override: params.base_ref,
            }
        } else {
            WorktreePreflightTarget::TopLevel {
                base_ref: params.base_ref.unwrap_or(project.default_base_ref),
            }
        };
        self.vcs
            .preflight_worktree_create(Path::new(&project.root_path), target)
            .await
            .map_err(|err| map_vcs_error(&err))
    }

    /// Creates a linked worktree.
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
        let _guard = self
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
                let parent = self.load_workspace(&parent_workspace_id).await?;
                if parent.project_id != project.id {
                    return Err(RpcErrorObject::invalid_params(format!(
                        "parent workspace `{}` belongs to project `{}`, expected `{}`",
                        parent.id, parent.project_id, project.id
                    )));
                }
                self.create_worktree(
                    &project,
                    WorktreeSource::New {
                        parent: Some(&parent),
                        branch: branch_name.into(),
                    },
                    params.name,
                    base_ref,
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
                    WorktreeSource::New {
                        parent: None,
                        branch: branch_name.into(),
                    },
                    params.name,
                    base_ref,
                )
                .await?
            }
            WorkspaceCreateMode::ExistingBranchWorktree {
                branch_name,
                base_ref,
            } => {
                self.create_worktree(
                    &project,
                    WorktreeSource::Existing(branch_name),
                    params.name,
                    base_ref,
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

    async fn create_worktree(
        &self,
        project: &ProjectRecord,
        source: WorktreeSource<'_>,
        name: Option<String>,
        base_ref: Option<String>,
    ) -> Result<Workspace, RpcErrorObject> {
        let existing = self
            .store
            .list_workspaces(Some(&project.id))
            .await
            .map_err(|err| map_store_error(&err))?;
        let sort_order = next_workspace_sort_order(&existing);
        let parent_id = match &source {
            WorktreeSource::New { parent, .. } => parent.map(|ws| ws.id.clone()),
            WorktreeSource::Existing(_) => None,
        };
        let result = async {
            let (workspace_id, created) = self
                .create_worktree_on_disk(project, source, base_ref)
                .await?;
            self.persist_created_workspace(
                project,
                workspace_id,
                parent_id,
                name,
                sort_order,
                created,
            )
            .await
        }
        .await;
        if result.is_err() {
            self.workspaces
                .paths
                .remove_project_dir_if_empty(&project.id)
                .await;
        }
        result
    }

    /// Pins the parent commit and first sort position once per isolated batch.
    pub(crate) async fn prepare_worker_worktrees<'a>(
        &'a self,
        parent: &'a WorkspaceRecord,
    ) -> Result<WorkerWorktrees<'a>, RpcErrorObject> {
        let project = self.load_project(&parent.project_id).await?;
        let check = self
            .vcs
            .preflight_worktree_create(
                Path::new(&project.root_path),
                WorktreePreflightTarget::Child {
                    parent_workspace_path: parent.path.clone().into(),
                    base_ref_override: Some("HEAD".into()),
                },
            )
            .await
            .map_err(|e| map_vcs_error(&e))?;
        let WorkspaceCreatePreflightResult::Ready { resolved_base_ref } = check else {
            return Err(RpcErrorObject::invalid_params(format!(
                "isolated workers require a committed parent HEAD ({check:?})"
            )));
        };
        let existing = self
            .store
            .list_workspaces(Some(&project.id))
            .await
            .map_err(|e| map_store_error(&e))?;
        Ok(WorkerWorktrees {
            runtime: self,
            parent,
            project,
            base_oid: resolved_base_ref,
            sort_order: next_workspace_sort_order(&existing),
            created_on_disk: Vec::new(),
        })
    }

    async fn create_worktree_on_disk(
        &self,
        project: &ProjectRecord,
        source: WorktreeSource<'_>,
        base_ref: Option<String>,
    ) -> Result<(WorkspaceId, CreatedWorkspace), RpcErrorObject> {
        let repo_root = Path::new(&project.root_path);
        let paths = &self.workspaces.paths;
        let mut retries = 0;
        loop {
            let id = next_workspace_id();
            let (branch_name, parent) = match &source {
                WorktreeSource::New { parent, branch } => (
                    match branch {
                        NewBranchName::Auto => auto_branch_name(&id),
                        NewBranchName::Explicit(name) => name.clone(),
                    },
                    *parent,
                ),
                WorktreeSource::Existing(name) => (name.clone(), None),
            };
            let target_dir = paths.prepare_target_dir(&project.id, &id, &branch_name)?;
            let created = if let Some(parent) = parent {
                self.vcs
                    .create_child_workspace(
                        repo_root,
                        ChildWorktreeSpec {
                            parent_workspace_path: PathBuf::from(&parent.path),
                            target_dir,
                            branch_name,
                            base_ref_override: base_ref.clone(),
                        },
                    )
                    .await
            } else {
                let base_ref = base_ref
                    .clone()
                    .unwrap_or_else(|| project.default_base_ref.clone());
                let branch = match &source {
                    WorktreeSource::New { .. } => WorktreeBranch::NewBranch {
                        branch_name,
                        base_ref,
                    },
                    WorktreeSource::Existing(_) => WorktreeBranch::ExistingBranch {
                        branch_name,
                        base_ref,
                    },
                };
                self.vcs
                    .create_workspace(repo_root, NewWorktreeSpec { target_dir, branch })
                    .await
            };
            match created {
                Ok(created) => return Ok((id, created)),
                Err(VcsError::BranchInUse { .. } | VcsError::BranchAlreadyExists { .. })
                    if matches!(
                        source,
                        WorktreeSource::New {
                            branch: NewBranchName::Auto,
                            ..
                        }
                    ) && retries < MAX_AUTO_BRANCH_RETRIES =>
                {
                    retries += 1;
                    tracing::debug!(%id, retries, "retrying generated branch after collision");
                }
                Err(err) => return Err(map_vcs_error(&err)),
            }
        }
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
            self.insert_workspace(worktree_record(
                project,
                id,
                parent_workspace_id,
                name,
                sort_order,
                &created,
            )?)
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

        if target.vcs_kind.is_project_folder() {
            return Err(RpcErrorObject::invalid_params(format!(
                "cannot remove project root workspace `{}`; remove project `{}` instead",
                target.id, project.id
            )));
        }
        let descendants = self
            .store
            .list_descendant_workspaces(&target.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        if let WorkspaceChildPolicy::RemoveChildren {
            expected_descendant_ids,
        } = &params.child_policy
        {
            ensure_expected_workspace_set(
                expected_descendant_ids,
                &descendants,
                format!(
                    "child workspaces of `{}` changed; review the updated list and try again",
                    target.name
                ),
            )?;
        }
        let target_name = target.name.clone();
        let plan = WorkspaceRemovalPlan::for_workspace(target, descendants, params.child_policy)?;

        if params.remove_mode == RemoveMode::Safe {
            self.ensure_no_locked_managed_worktrees(&project, &plan)
                .await?;
            self.ensure_no_dirty_managed_worktrees(&plan, &target_name)
                .await?;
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
        if self
            .store
            .count_running_workers_outside(removed_workspace_ids)
            .await
            .map_err(|e| map_store_error(&e))?
            > 0
        {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                "stop running workers in surviving workspaces before removing their parent",
            ));
        }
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
            let mut affected = Vec::new();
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
                    affected = self
                        .store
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
            for batch in affected {
                catalog.publish_worker_batch(batch);
            }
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

    async fn ensure_no_locked_managed_worktrees(
        &self,
        project: &ProjectRecord,
        plan: &WorkspaceRemovalPlan,
    ) -> Result<(), RpcErrorObject> {
        if plan.managed_worktrees_leaf_first().next().is_none() {
            return Ok(());
        }
        let worktrees = self
            .vcs
            .list_worktrees(Path::new(&project.root_path))
            .await
            .map_err(|err| map_vcs_error(&err))?;
        let mut paths = HashSet::new();
        for ws in plan.managed_worktrees_leaf_first() {
            paths.insert(normalized_path(Path::new(&ws.path)).await);
        }
        for wt in worktrees {
            if let WorktreeLock::Locked { reason } = wt.lock
                && paths.contains(&normalized_path(&wt.path).await)
            {
                let reason = reason.map_or_else(String::new, |reason| format!(" ({reason})"));
                return Err(RpcErrorObject::invalid_params(format!(
                    "worktree `{}` is locked{reason}; use git worktree unlock or retry with --force",
                    wt.path.display()
                )));
            }
        }
        Ok(())
    }

    async fn ensure_no_dirty_managed_worktrees(
        &self,
        plan: &WorkspaceRemovalPlan,
        name: &str,
    ) -> Result<(), RpcErrorObject> {
        let mut total_dirty = 0_u32;
        let mut dirty_workspace_ids = Vec::new();
        for ws in plan.managed_worktrees_leaf_first() {
            let count = self
                .inspect_linked_worktree_dirty(Path::new(&ws.path))
                .await?;
            if count > 0 {
                total_dirty = total_dirty.saturating_add(count);
                dirty_workspace_ids.push(ws.id.clone());
            }
        }
        if total_dirty > 0 {
            let message =
                format_dirty_workspace_message(name, total_dirty, dirty_workspace_ids.len());
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::DirtyWorkspace {
                    dirty_files: total_dirty,
                    dirty_workspace_ids,
                },
                message,
            ));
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
            Err(VcsError::DirtyWorkspace { dirty_files, .. }) => Err(RpcErrorObject::from_kind(
                RpcErrorKind::DirtyWorkspace {
                    dirty_files,
                    dirty_workspace_ids: vec![ws.id.clone()],
                },
                format_dirty_workspace_message(&ws.name, dirty_files, 1),
            )),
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

    async fn rollback_created_worktree(&self, repo_root: &Path, worktree_path: &Path) -> bool {
        if let Err(rollback_err) = self
            .vcs
            .remove_workspace(repo_root, worktree_path, RemoveMode::Force)
            .await
        {
            tracing::warn!(
                path = %worktree_path.display(),
                error = %rollback_err,
                "failed to roll back newly created linked worktree after creation failure"
            );
            false
        } else {
            true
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
                dirty_workspace_ids: Vec::new(),
            },
            err.to_string(),
        ),
        VcsError::BranchAlreadyExists { .. }
        | VcsError::UnbornRepository { .. }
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

async fn normalized_path(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_owned())
}

fn ensure_expected_workspace_set(
    expected: &[WorkspaceId],
    actual: &[WorkspaceRecord],
    message: String,
) -> Result<(), RpcErrorObject> {
    if expected.iter().collect::<HashSet<_>>() != actual.iter().map(|ws| &ws.id).collect() {
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: actual.iter().map(|ws| ws.id.clone()).collect(),
            },
            message,
        ));
    }
    Ok(())
}

fn format_dirty_workspace_message(
    name: &str,
    dirty_files: u32,
    dirty_workspace_count: usize,
) -> String {
    format!(
        "`{name}` has {dirty_files} uncommitted or untracked file(s) across {dirty_workspace_count} managed worktree(s)"
    )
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
    async fn workspace_create_child_uses_pinned_commit_and_publishes_persisted_workspace() {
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
            crate::server::test_identity(),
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
            .unwrap();
        let parent = project.workspace;
        let project = project.project;
        let mut events = runtime.subscribe_broadcast();
        let request = |base: &str| WorkspaceCreateParams {
            project_id: project.id.clone(),
            name: Some("Pinned child".to_owned()),
            mode: WorkspaceCreateMode::NewWorktree {
                parent_workspace_id: Some(parent.id.clone()),
                branch_name: Some("child".to_owned()),
                base_ref: Some(base.to_owned()),
            },
        };
        assert!(
            runtime
                .workspace_create(request("missing-base"))
                .await
                .is_err()
        );
        assert!(!root.join("worktrees").join(project.id.as_str()).exists());
        let child = runtime
            .workspace_create(request(&pinned))
            .await
            .unwrap()
            .workspace;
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
                dirty_workspace_ids: Vec::new(),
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
