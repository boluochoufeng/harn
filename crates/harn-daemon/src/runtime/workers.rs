//! Implements worker access, dispatch, inspection, explicit delivery and cancellation.

pub(super) mod auth;
mod policy;
pub(crate) use auth::BridgeIdentity;
pub(crate) use policy::MAX_WORKERS_PER_BATCH;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::Arc;

pub(super) use policy::{
    MAX_RESULT_SUMMARY_BYTES, bound_wake_items, build_worker_brief_prompt,
    build_worker_wake_prompt, summarize_worker_diff, truncate_utf8, unavailable_change_report,
};

use super::turn::TurnInput;
use super::{ClaimedTurn, DaemonRuntime, map_store_error, thread_to_dto, workspace_to_dto};
use crate::ids::{
    next_thread_id, next_turn_id, next_worker_batch_id, next_worker_run_id, now_unix_ms,
};
use futures_util::future::join_all;
use harn_protocol::{
    AuthStatus, AutoWakeHold, CatalogChangedNotification, DispatchOrigin, DriverKind,
    EventAppendedNotification, ProbeFreshness, ProviderHealthStatus, ProviderSetWorkerAccessParams,
    ProviderSetWorkerAccessResult, RpcErrorKind, RpcErrorObject, ThreadId, ThreadStatus, TurnId,
    WorkerAccess, WorkerBriefEvent, WorkerCancelParams, WorkerCancelReason, WorkerCancelResult,
    WorkerDeliveryState, WorkerDispatchParams, WorkerDispatchResult, WorkerListTargetsResult,
    WorkerRunId, WorkerRunStatus, WorkerRunSummary, WorkerRunWorkspace, WorkerStatusParams,
    WorkerStatusResult, WorkerStopAllParams, WorkerStopAllResult, WorkerTarget, WorkerTaskTarget,
    WorkerWakeMode, WorkerWakeNowParams, WorkerWakeNowResult, WorkerWorkspaceMode,
    WorkerWriteAccess,
};
use harn_store::{
    NewWorkerBatch, NewWorkerRun, ThreadRecord, WakeClaimMode, WorkerDispatch, WorkerThreadTarget,
};

/// Restricts worker lookups by delivery mode.
pub(super) enum WorkerStatusFilter {
    /// Includes manual and automatic dispatches.
    All,
    /// Excludes results awaiting explicit batch selection.
    AutoOnly,
}

impl WorkerStatusFilter {
    fn includes(&self, mode: WorkerWakeMode) -> bool {
        matches!(self, Self::All) || mode == WorkerWakeMode::Auto
    }
}

/// Applies the same dispatch depth limit at launch and reservation.
pub(super) fn can_dispatch_workers(role: harn_protocol::ThreadRole) -> bool {
    role.can_dispatch_workers(policy::MAX_DISPATCH_DEPTH)
}

fn trim_optional(value: &mut Option<String>, field: &str) -> Result<(), RpcErrorObject> {
    if let Some(text) = value {
        *text = text.trim().to_owned();
        if text.is_empty() {
            return Err(RpcErrorObject::invalid_params(format!("blank {field}")));
        }
    }
    Ok(())
}

fn normalize_dispatch(params: &mut WorkerDispatchParams) -> Result<(), RpcErrorObject> {
    if !(1..=MAX_WORKERS_PER_BATCH).contains(&params.tasks.len()) {
        return Err(RpcErrorObject::invalid_params(format!(
            "dispatch requires 1 to {} tasks",
            MAX_WORKERS_PER_BATCH
        )));
    }
    trim_optional(&mut params.idempotency_key, "idempotency key")?;
    let mut children = HashSet::new();
    let mut branches = HashSet::new();
    for task in &mut params.tasks {
        if task.brief.trim().is_empty() || task.brief.len() > policy::MAX_BRIEF_BYTES {
            return Err(RpcErrorObject::invalid_params(
                "empty or oversized worker brief",
            ));
        }
        trim_optional(&mut task.reasoning_effort, "reasoning effort")?;
        if task.paths.len() > policy::MAX_PATHS_PER_TASK {
            return Err(RpcErrorObject::invalid_params("too many worker paths"));
        }
        for path in &mut task.paths {
            *path = path.trim().to_owned();
            if path.is_empty()
                || path.len() > policy::MAX_PATH_BYTES
                || path.contains('\0')
                || Path::new(path)
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return Err(RpcErrorObject::invalid_params(
                    "expected a workspace-relative path",
                ));
            }
        }
        match &mut task.target {
            WorkerTaskTarget::NewThread {
                model_id,
                workspace,
                ..
            } => {
                trim_optional(model_id, "model ID")?;
                if let WorkerWorkspaceMode::NewChild { branch_name } = workspace {
                    trim_optional(branch_name, "branch name")?;
                    if let Some(name) = branch_name
                        && !branches.insert(name.clone())
                    {
                        return Err(RpcErrorObject::invalid_params(
                            "duplicate worker branch name",
                        ));
                    }
                }
            }
            WorkerTaskTarget::ExistingWorker { worker_thread_id }
                if !children.insert(worker_thread_id.clone()) =>
            {
                return Err(RpcErrorObject::invalid_params("duplicate worker thread"));
            }
            _ => {}
        }
    }
    Ok(())
}

fn not_found() -> RpcErrorObject {
    RpcErrorObject::from_kind(
        RpcErrorKind::NotFound,
        "worker assignment not found for parent",
    )
}

impl BridgeIdentity {
    fn bind(&self, parent: &ThreadId) -> Result<(), RpcErrorObject> {
        if &self.parent_thread_id != parent {
            return Err(RpcErrorObject::invalid_params(
                "worker bridge parent mismatch",
            ));
        }
        Ok(())
    }
}

impl DaemonRuntime {
    /// Consumes the one-shot credential for a Unix bridge handshake.
    pub(crate) fn redeem_worker_bridge_token(&self, token: &str) -> Option<BridgeIdentity> {
        self.threads.worker_auth.redeem_bootstrap(token)
    }

    /// Checks read admission even between turns of a cached session.
    pub(crate) async fn check_bridge_parent(
        &self,
        identity: &BridgeIdentity,
    ) -> Result<ThreadRecord, RpcErrorObject> {
        let parent = self.load_thread(&identity.parent_thread_id).await?;
        self.workspaces
            .guards
            .ensure_not_removing(&parent.workspace_id)?;
        if !self.threads.worker_auth.is_active(identity) {
            return Err(RpcErrorObject::invalid_request("inactive worker bridge"));
        }
        Ok(parent)
    }

    async fn bridge_turn(&self, parent: &ThreadRecord) -> Result<TurnId, RpcErrorObject> {
        if let ThreadStatus::Running { turn_id } = &parent.status
            && !self
                .threads
                .cancel_requested(&parent.id, Some(turn_id))
                .await
        {
            return Ok(turn_id.clone());
        }
        Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            "worker bridge requires a running parent turn",
        ))
    }

    /// Hides manually dispatched batches from the agent.
    pub(crate) async fn bridge_status(
        &self,
        params: WorkerStatusParams,
        identity: &BridgeIdentity,
    ) -> Result<WorkerStatusResult, RpcErrorObject> {
        identity.bind(&params.parent_thread_id)?;
        self.check_bridge_parent(identity).await?;
        self.worker_status_filtered(params, WorkerStatusFilter::AutoOnly)
            .await
    }

    /// Sets eligibility for future assignments and publishes the committed catalog change.
    pub(crate) async fn provider_set_worker_access(
        self: &Arc<Self>,
        params: ProviderSetWorkerAccessParams,
    ) -> Result<ProviderSetWorkerAccessResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            let updated_at_ms = now_unix_ms();
            runtime
                .store
                .set_provider_worker_access(
                    &params.provider_instance_id,
                    params.access,
                    updated_at_ms,
                )
                .await
                .map_err(|e| map_store_error(&e))?;
            catalog.publish_catalog_changed(
                CatalogChangedNotification::ProviderWorkerAccessUpdated {
                    instance_id: params.provider_instance_id,
                    allow_as_worker: params.access == WorkerAccess::Enabled,
                    updated_at_ms,
                },
            );
            Ok(ProviderSetWorkerAccessResult { updated_at_ms })
        })
        .await
    }

    /// Probes opted-in accounts concurrently and excludes unavailable or signed-out targets.
    pub(crate) async fn worker_list_targets(
        self: &Arc<Self>,
    ) -> Result<WorkerListTargetsResult, RpcErrorObject> {
        let instances = self
            .store
            .list_provider_instances()
            .await
            .map_err(|e| map_store_error(&e))?;
        let probes = instances
            .into_iter()
            .filter(|p| p.allow_as_worker)
            .map(|p| async move {
                let ProviderHealthStatus::Healthy { auth, models, .. } = self
                    .probe_single_instance(&p, None, ProbeFreshness::CachedOrProbe)
                    .await
                else {
                    return None;
                };
                if matches!(auth, AuthStatus::Unauthenticated { .. }) {
                    return None;
                }
                Some(WorkerTarget {
                    quota_availability: self.quotas.availability(&p.id),
                    provider_instance_id: p.id,
                    driver_kind: p.driver_kind,
                    label: p.label,
                    protection: policy::protection_notes(p.driver_kind),
                    models,
                })
            });
        Ok(WorkerListTargetsResult {
            targets: join_all(probes).await.into_iter().flatten().collect(),
        })
    }

    /// Dispatches an explicit batch in the parent's independent retry namespace.
    pub(crate) async fn worker_dispatch(
        self: &Arc<Self>,
        params: WorkerDispatchParams,
    ) -> Result<WorkerDispatchResult, RpcErrorObject> {
        self.worker_dispatch_with_origin(params, None).await
    }

    async fn replay_dispatch(
        &self,
        params: &WorkerDispatchParams,
        origin: &DispatchOrigin,
        hash: &str,
    ) -> Result<Option<WorkerDispatchResult>, RpcErrorObject> {
        let Some(key) = params.idempotency_key.as_deref() else {
            return Ok(None);
        };
        let batch = self
            .store
            .lookup_worker_dispatch(&params.parent_thread_id, origin, key, hash)
            .await
            .map_err(|e| map_store_error(&e))?;
        Ok(batch.map(|batch| WorkerDispatchResult { batch }))
    }

    /// Prepares provider inputs before serializing reservation with parent and project changes.
    pub(crate) async fn worker_dispatch_with_origin(
        self: &Arc<Self>,
        mut params: WorkerDispatchParams,
        bridge: Option<BridgeIdentity>,
    ) -> Result<WorkerDispatchResult, RpcErrorObject> {
        normalize_dispatch(&mut params)?;
        let (parent, origin) = if let Some(identity) = &bridge {
            identity.bind(&params.parent_thread_id)?;
            if params.wake_mode != WorkerWakeMode::Auto {
                return Err(RpcErrorObject::invalid_params(
                    "worker bridge requires automatic delivery",
                ));
            }
            let parent = self.check_bridge_parent(identity).await?;
            let source_turn_id = self.bridge_turn(&parent).await?;
            (parent, DispatchOrigin::AgentTurn { source_turn_id })
        } else {
            (
                self.load_thread(&params.parent_thread_id).await?,
                DispatchOrigin::Explicit,
            )
        };
        if !can_dispatch_workers(parent.role) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                "worker dispatch depth exceeded",
            ));
        }
        let workspace = self.load_workspace(&parent.workspace_id).await?;
        let request_hash = policy::compute_dispatch_request_hash(params.wake_mode, &params.tasks);
        if let Some(replay) = self
            .replay_dispatch(&params, &origin, &request_hash)
            .await?
        {
            return Ok(replay);
        }
        let mut permissions = Vec::new();
        let mut needs_child = false;
        for task in &params.tasks {
            let WorkerTaskTarget::NewThread {
                provider_instance_id,
                workspace,
                ..
            } = &task.target
            else {
                continue;
            };
            let provider = self.provider_record(provider_instance_id).await?;
            permissions.push(match workspace {
                WorkerWorkspaceMode::Inherit {} => {
                    let modes = if provider.driver_kind == DriverKind::Qwen
                        && let ProviderHealthStatus::Healthy {
                            allowed_permission_modes,
                            ..
                        } = self
                            .probe_single_instance(&provider, None, ProbeFreshness::CachedOrProbe)
                            .await
                    {
                        allowed_permission_modes
                    } else {
                        Vec::new()
                    };
                    policy::review_mode(provider.driver_kind, &modes)
                }
                WorkerWorkspaceMode::NewChild { .. } => {
                    needs_child = true;
                    self.resolve_default_permission_mode(&provider).await?
                }
                _ => {
                    return Err(RpcErrorObject::invalid_params(
                        "unsupported worker workspace",
                    ));
                }
            });
        }
        self.run_owned(move |runtime| async move {
            let project_guard = runtime
                .workspaces
                .guards
                .lock_project(&workspace.project_id)
                .await;
            runtime
                .workspaces
                .guards
                .ensure_not_removing(&workspace.id)?;
            let guard = runtime.threads.lock_thread(&parent.id).await;
            let parent = if let Some(identity) = &bridge {
                let current = runtime.check_bridge_parent(identity).await?;
                let source_turn_id = runtime.bridge_turn(&current).await?;
                if origin != (DispatchOrigin::AgentTurn { source_turn_id }) {
                    return Err(RpcErrorObject::invalid_request(
                        "worker bridge turn changed",
                    ));
                }
                current
            } else {
                runtime.load_thread(&parent.id).await?
            };
            if !can_dispatch_workers(parent.role) {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    "parent no longer eligible for dispatch",
                ));
            }
            if let Some(replay) = runtime
                .replay_dispatch(&params, &origin, &request_hash)
                .await?
            {
                return Ok(replay);
            }
            let mut existing = HashMap::new();
            for task in &params.tasks {
                if let WorkerTaskTarget::ExistingWorker { worker_thread_id } = &task.target {
                    let child = runtime.load_thread(worker_thread_id).await?;
                    runtime
                        .workspaces
                        .guards
                        .ensure_not_removing(&child.workspace_id)?;
                    let placement = runtime
                        .store
                        .latest_worker_run_for_child(&parent.id, worker_thread_id)
                        .await
                        .map_err(|e| map_store_error(&e))?
                        .ok_or_else(not_found)?;
                    existing.insert(child.id, placement);
                }
            }
            let mut worktrees = if needs_child {
                Some(runtime.prepare_worker_worktrees(&workspace).await?)
            } else {
                None
            };
            let reservation = async {
                let batch_id = next_worker_batch_id();
                let mut new_workspaces = Vec::new();
                let mut runs = Vec::new();
                let mut inputs = Vec::new();
                let mut permissions = permissions.into_iter();
                for task in params.tasks {
                    let preview = policy::brief_preview(&task.brief);
                    let (target, placement, write_access) = match task.target {
                        WorkerTaskTarget::ExistingWorker { worker_thread_id } => {
                            let (placement, access) = existing
                                .remove(&worker_thread_id)
                                .expect("each distinct child was resolved under the project lock");
                            (
                                WorkerThreadTarget::ExistingWorker(worker_thread_id),
                                placement,
                                access,
                            )
                        }
                        WorkerTaskTarget::NewThread {
                            provider_instance_id,
                            model_id,
                            workspace: mode,
                        } => {
                            let (workspace_id, placement, access) = match mode {
                                WorkerWorkspaceMode::Inherit {} => (
                                    workspace.id.clone(),
                                    WorkerRunWorkspace::Inherit,
                                    WorkerWriteAccess::ReadOnly,
                                ),
                                WorkerWorkspaceMode::NewChild { branch_name } => {
                                    let new = worktrees
                                        .as_mut()
                                        .expect("a new child requires a pinned batch base")
                                        .create(branch_name)
                                        .await?;
                                    let id = new.id.clone();
                                    let placement = WorkerRunWorkspace::Isolated {
                                        workspace_id: Some(id.clone()),
                                        branch_or_change: new.branch_or_change.clone(),
                                        base_ref: new.base_ref.clone(),
                                    };
                                    new_workspaces.push(new);
                                    (id, placement, WorkerWriteAccess::ReadWrite)
                                }
                                _ => unreachable!(
                                    "permission resolution accepts only supported workspace modes"
                                ),
                            };
                            (
                                WorkerThreadTarget::NewThread {
                                    thread_id: next_thread_id(),
                                    workspace_id,
                                    provider_instance_id,
                                    model_id,
                                    permission_mode: permissions
                                        .next()
                                        .expect("each new thread has a prepared permission mode"),
                                    title: preview.clone(),
                                },
                                placement,
                                access,
                            )
                        }
                        _ => {
                            return Err(RpcErrorObject::invalid_params(
                                "unsupported worker target",
                            ));
                        }
                    };
                    let run_id = next_worker_run_id();
                    runs.push(NewWorkerRun {
                        run_id: run_id.clone(),
                        child_turn_id: next_turn_id(),
                        target,
                        brief: task.brief.clone(),
                        brief_preview: preview,
                        paths: task.paths.clone(),
                        workspace: placement.clone(),
                        write_access,
                    });
                    inputs.push(TurnInput::WorkerBrief {
                        brief: WorkerBriefEvent {
                            batch_id: batch_id.clone(),
                            run_id,
                            parent_thread_id: parent.id.clone(),
                            brief: task.brief,
                            paths: task.paths,
                            workspace: placement,
                            write_access,
                        },
                        wake_mode: params.wake_mode,
                        reasoning_effort: task.reasoning_effort,
                    });
                }
                let publication = runtime.projections.catalog_and_append().await;
                let request = NewWorkerBatch {
                    request_key: params
                        .idempotency_key
                        .unwrap_or_else(|| batch_id.to_string()),
                    batch_id,
                    parent_thread_id: parent.id,
                    origin,
                    wake_mode: params.wake_mode,
                    request_hash,
                    new_workspaces,
                    runs,
                    created_at_ms: now_unix_ms(),
                };
                let turn_permits = runtime
                    .admission
                    .try_enter_turns(inputs.len(), &runtime.shutdown_tx)?;
                let dispatch = runtime
                    .threads
                    .reserve_workers(runtime.store(), request, &inputs)
                    .await
                    .map_err(|e| map_store_error(&e))?;
                Ok((dispatch, turn_permits, inputs, publication))
            }
            .await;
            let Ok((
                WorkerDispatch::Created {
                    batch,
                    created_workspaces,
                    created_threads: created,
                    reused_threads: reused,
                    events,
                },
                turn_permits,
                inputs,
                publication,
            )) = reservation
            else {
                let result = match reservation {
                    Err(error) => Err(error),
                    Ok((WorkerDispatch::Replayed(batch), permits, _, publication)) => {
                        drop(permits);
                        drop(publication);
                        Ok(WorkerDispatchResult { batch })
                    }
                    _ => unreachable!("store returns a reservation or a replay"),
                };
                if let Some(worktrees) = worktrees {
                    worktrees.rollback().await;
                }
                return result;
            };
            for ws in created_workspaces {
                publication.publish_workspace(workspace_to_dto(ws));
            }
            for thread in &created {
                publication.publish_child(thread_to_dto(thread.clone()));
            }
            let mut children = HashMap::new();
            for thread in created.into_iter().chain(reused) {
                publication.publish_status(&thread);
                children.insert(thread.id.clone(), thread);
            }
            publication.publish_focus(runtime.store()).await;
            let mut claims = Vec::new();
            let mut launches = inputs.into_iter().zip(turn_permits);
            for event in events {
                let mut workspace_id = workspace.id.clone();
                if let Some((input, turn_permit)) = launches.next() {
                    let thread = children
                        .remove(&event.thread_id)
                        .expect("each brief reserves one child");
                    workspace_id = thread.workspace_id.clone();
                    claims.push(ClaimedTurn {
                        thread,
                        turn_id: event
                            .turn_id
                            .clone()
                            .expect("each brief starts a child turn"),
                        turn_permit,
                        context: None,
                        input,
                        input_seq: Some(event.seq),
                    });
                }
                publication.publish_event(EventAppendedNotification {
                    seq: event.seq,
                    thread_id: event.thread_id,
                    workspace_id,
                    turn_id: event.turn_id,
                    payload: event.payload,
                    created_at_ms: event.created_at_ms,
                });
            }
            publication.publish_worker_batch(batch.clone());
            drop(publication);
            drop(guard);
            drop(project_guard);
            for claim in claims {
                runtime.spawn_launch(claim);
            }
            Ok(WorkerDispatchResult { batch })
        })
        .await
    }

    /// Lists the parent's complete worker history or one owned batch.
    pub(crate) async fn worker_status(
        &self,
        params: WorkerStatusParams,
    ) -> Result<WorkerStatusResult, RpcErrorObject> {
        self.load_thread(&params.parent_thread_id).await?;
        self.worker_status_filtered(params, WorkerStatusFilter::All)
            .await
    }

    /// Scopes batch inspection to an existing parent and the requested delivery policy.
    pub(super) async fn worker_status_filtered(
        &self,
        params: WorkerStatusParams,
        filter: WorkerStatusFilter,
    ) -> Result<WorkerStatusResult, RpcErrorObject> {
        let batches = if let Some(id) = params.batch_id {
            vec![
                self.store
                    .get_worker_batch(&id)
                    .await
                    .map_err(|e| map_store_error(&e))?
                    .filter(|b| {
                        b.parent_thread_id == params.parent_thread_id
                            && filter.includes(b.wake_mode)
                    })
                    .ok_or_else(not_found)?,
            ]
        } else {
            let mut batches = self
                .store
                .list_worker_batches(Some(&params.parent_thread_id), None)
                .await
                .map_err(|e| map_store_error(&e))?;
            batches.retain(|b| filter.includes(b.wake_mode));
            batches
        };
        Ok(WorkerStatusResult { batches })
    }

    async fn worker_run(
        &self,
        parent: &ThreadId,
        id: &WorkerRunId,
        filter: &WorkerStatusFilter,
    ) -> Result<WorkerRunSummary, RpcErrorObject> {
        self.store
            .list_worker_batches(Some(parent), None)
            .await
            .map_err(|e| map_store_error(&e))?
            .into_iter()
            .filter(|b| filter.includes(b.wake_mode))
            .flat_map(|b| b.runs)
            .find(|run| run.run_id == *id)
            .ok_or_else(not_found)
    }

    async fn cancel_assignment(
        self: &Arc<Self>,
        run: &WorkerRunSummary,
        reason: WorkerCancelReason,
    ) -> Result<(), RpcErrorObject> {
        let Some(child) = &run.worker_thread_id else {
            return Ok(());
        };
        let guard = self.threads.lock_thread(child).await;
        if let Some(thread) = self
            .store
            .get_thread(child)
            .await
            .map_err(|e| map_store_error(&e))?
            && thread.status.active_turn_id() == Some(&run.child_turn_id)
        {
            self.cancel_locked(&thread, &run.child_turn_id, Some(reason), guard)
                .await?;
        }
        Ok(())
    }

    /// Stops the exact child turn without affecting a later assignment in the conversation.
    pub(crate) async fn worker_cancel(
        self: &Arc<Self>,
        params: WorkerCancelParams,
    ) -> Result<WorkerCancelResult, RpcErrorObject> {
        self.worker_cancel_filtered(params, None).await
    }

    /// Restricts bridge cancellation to automatic assignments of the running parent.
    pub(crate) async fn worker_cancel_filtered(
        self: &Arc<Self>,
        params: WorkerCancelParams,
        bridge: Option<BridgeIdentity>,
    ) -> Result<WorkerCancelResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let filter = if let Some(identity) = &bridge {
                identity.bind(&params.parent_thread_id)?;
                let _guard = runtime.threads.lock_thread(&params.parent_thread_id).await;
                let parent = runtime.check_bridge_parent(identity).await?;
                runtime.bridge_turn(&parent).await?;
                WorkerStatusFilter::AutoOnly
            } else {
                WorkerStatusFilter::All
            };
            let mut run = runtime
                .worker_run(&params.parent_thread_id, &params.run_id, &filter)
                .await?;
            if matches!(run.status, WorkerRunStatus::Running) {
                runtime
                    .cancel_assignment(&run, WorkerCancelReason::WorkerCancel)
                    .await?;
                run = runtime
                    .worker_run(&params.parent_thread_id, &params.run_id, &filter)
                    .await?;
            }
            Ok(WorkerCancelResult { run })
        })
        .await
    }

    /// Submits eligible results, requiring an explicit attempt ID for uncertain delivery.
    pub(crate) async fn worker_wake_now(
        self: &Arc<Self>,
        params: WorkerWakeNowParams,
    ) -> Result<WorkerWakeNowResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let parent = &params.parent_thread_id;
            let guard = runtime.threads.lock_thread(parent).await;
            let thread = runtime.load_thread(parent).await?;
            runtime
                .workspaces
                .guards
                .ensure_not_removing(&thread.workspace_id)?;
            if !thread.status.is_launchable() {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    "parent is busy",
                ));
            }
            let filter = if params.batch_id.is_some() {
                WorkerStatusFilter::All
            } else {
                WorkerStatusFilter::AutoOnly
            };
            let batches = runtime
                .worker_status_filtered(
                    WorkerStatusParams {
                        parent_thread_id: parent.clone(),
                        batch_id: params.batch_id,
                    },
                    filter,
                )
                .await?
                .batches;
            let mode = params
                .retry_parent_turn_id
                .map_or(WakeClaimMode::PendingOnly, |attempt_turn_id| {
                    WakeClaimMode::RetryUncertain { attempt_turn_id }
                });
            let claim = runtime.claim_wake_locked(thread, batches, mode).await?;
            drop(guard);
            let sent = runtime.launch_turn(claim).await?;
            Ok(WorkerWakeNowResult {
                parent_turn_id: sent.turn_id,
            })
        })
        .await
    }

    /// Holds automatic delivery and pauses the parent queue before cancelling the group.
    pub(crate) async fn worker_stop_all(
        self: &Arc<Self>,
        params: WorkerStopAllParams,
    ) -> Result<WorkerStopAllResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let id = &params.parent_thread_id;
            let guard = runtime.threads.lock_thread(id).await;
            let thread = runtime.load_thread(id).await?;
            let batches = runtime
                .store
                .list_worker_batches(Some(id), None)
                .await
                .map_err(|e| map_store_error(&e))?;
            if batches
                .iter()
                .filter(|batch| batch.wake_mode == WorkerWakeMode::Auto)
                .flat_map(|batch| &batch.runs)
                .any(|run| {
                    matches!(
                        run.status,
                        WorkerRunStatus::Running
                            | WorkerRunStatus::Settled {
                                delivery: WorkerDeliveryState::Pending
                                    | WorkerDeliveryState::Claimed { .. }
                                    | WorkerDeliveryState::UncertainDelivery { .. },
                                ..
                            }
                    )
                })
            {
                runtime
                    .set_hold_locked(&thread, AutoWakeHold::Hold)
                    .await
                    .map_err(|e| map_store_error(&e))?;
            }
            runtime
                .pause_queue_locked(id, &thread.workspace_id)
                .await
                .map_err(|e| map_store_error(&e))?;
            let running: Vec<_> = batches
                .into_iter()
                .flat_map(|b| b.runs)
                .filter(|r| matches!(r.status, WorkerRunStatus::Running))
                .collect();
            let mut first_error = if let Some(turn) = thread.status.active_turn_id() {
                runtime
                    .cancel_locked(&thread, turn, Some(WorkerCancelReason::UserStopAll), guard)
                    .await
                    .err()
            } else {
                drop(guard);
                None
            };
            let mut run_ids = Vec::new();
            for run in running {
                if let Err(error) = runtime
                    .cancel_assignment(&run, WorkerCancelReason::UserStopAll)
                    .await
                {
                    first_error.get_or_insert(error);
                }
                run_ids.push(run.run_id);
            }
            match first_error {
                Some(error) => Err(error),
                None => Ok(WorkerStopAllResult { run_ids }),
            }
        })
        .await
    }
}
