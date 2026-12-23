//! Thread catalog CRUD, event history pagination, and project MCP configuration loading.

use std::sync::Arc;

use harn_protocol::{
    AuthStatus, CatalogChangedNotification, MarkReadMode, MarkReadOutcome, McpServerSpec,
    ProbeFreshness, ProviderHealthStatus, RpcErrorKind, RpcErrorObject, ThreadCreateParams,
    ThreadCreateResult, ThreadDeleteParams, ThreadDeleteResult, ThreadEventCursor,
    ThreadEventsParams, ThreadEventsResult, ThreadId, ThreadListParams, ThreadListResult,
    ThreadMarkReadParams, ThreadMarkReadResult, ThreadStatus,
};
use harn_store::{NewThread, ProviderInstanceRecord, ThreadRecord};
use serde::Deserialize;

use super::DaemonRuntime;
use super::mapping::{
    cap_thread_events_by_budget, map_create_error, map_store_error, resolve_optional_label,
    thread_to_dto,
};
use crate::ids::{next_thread_id, now_unix_ms};

/// Default maximum event count returned by `thread.events` when `limit` is omitted.
const DEFAULT_THREAD_EVENTS_LIMIT: usize = 100;

/// Hard upper bound on event count returned by a single `thread.events` request.
const MAX_THREAD_EVENTS_LIMIT: usize = 1_000;

/// Maximum serialized payload byte budget for a single `thread.events` response so the encoded
/// JSON-RPC envelope stays comfortably below [`harn_protocol::MAX_FRAME_BYTES`] (16 MiB).
const MAX_THREAD_EVENTS_RESPONSE_BYTES: usize = 12 * 1024 * 1024;

impl DaemonRuntime {
    pub(crate) async fn thread_list(
        &self,
        params: ThreadListParams,
    ) -> Result<ThreadListResult, RpcErrorObject> {
        let records = self
            .store
            .list_threads(params.workspace_id.as_ref())
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(ThreadListResult {
            threads: records.into_iter().map(thread_to_dto).collect(),
        })
    }

    pub(crate) async fn thread_reconcile_request(
        self: &Arc<Self>,
        params: harn_protocol::ThreadReconcileRequestParams,
    ) -> Result<harn_protocol::ThreadReconcileRequestResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            runtime
                .store
                .reconcile_request(params)
                .await
                .map_err(|err| map_store_error(&err))
        })
        .await
    }

    pub(crate) async fn thread_create(
        self: &Arc<Self>,
        params: ThreadCreateParams,
    ) -> Result<ThreadCreateResult, RpcErrorObject> {
        self.workspaces
            .guards
            .ensure_not_removing(&params.workspace_id)?;
        if self
            .store
            .get_workspace(&params.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .is_none()
        {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::NotFound,
                format!("workspace not found: {}", params.workspace_id),
            ));
        }

        let provider = self
            .store
            .get_provider_instance(&params.provider_instance_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!(
                        "provider_instance not found: {}",
                        params.provider_instance_id
                    ),
                )
            })?;

        let model_id = resolve_optional_label(params.model_id.as_deref());
        let permission_mode = match resolve_optional_label(params.permission_mode.as_deref()) {
            Some(explicit) => Some(explicit),
            None => self.resolve_default_permission_mode(&provider).await?,
        };
        let title = resolve_optional_label(params.title.as_deref())
            .unwrap_or_else(|| "New thread".to_owned());

        let new = NewThread {
            role: harn_protocol::ThreadRole::User,
            id: next_thread_id(),
            workspace_id: params.workspace_id,
            parent_thread_id: None,
            provider_instance_id: params.provider_instance_id,
            model_id,
            permission_mode,
            provider_session_id: None,
            title,
            created_at_ms: now_unix_ms(),
        };
        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            let record = runtime
                .store
                .create_thread(params.client_request_id, new)
                .await
                .map_err(|err| map_create_error(&err, "thread"))?;

            let thread = thread_to_dto(record);
            catalog.publish_catalog_changed(CatalogChangedNotification::ThreadUpserted {
                thread: thread.clone(),
            });
            Ok(ThreadCreateResult { thread })
        })
        .await
    }

    /// Selects initial edit permissions from the driver profile or advertised modes.
    pub(super) async fn resolve_default_permission_mode(
        self: &Arc<Self>,
        provider: &ProviderInstanceRecord,
    ) -> Result<Option<String>, RpcErrorObject> {
        if let Some(mode) = self
            .instance_profile(provider)?
            .static_default_permission_mode
        {
            return Ok(Some(mode.to_owned()));
        }
        let health = self
            .probe_single_instance(provider, None, ProbeFreshness::CachedOrProbe)
            .await;
        match health {
            ProviderHealthStatus::Healthy {
                auth: AuthStatus::Unauthenticated { login_hint },
                ..
            } => Err(RpcErrorObject::from_kind(
                RpcErrorKind::DriverUnavailable {
                    install_hint: login_hint,
                },
                format!(
                    "provider `{}` requires authentication before creating a thread without an explicit permission_mode",
                    provider.label
                ),
            )),
            ProviderHealthStatus::Healthy {
                allowed_permission_modes,
                default_permission_mode,
                ..
            } => {
                if allowed_permission_modes.is_empty() {
                    Ok(None)
                } else if let Some(default_mode) = default_permission_mode {
                    Ok(Some(default_mode))
                } else {
                    let choices: Vec<&str> = allowed_permission_modes
                        .iter()
                        .map(|mode| mode.id.as_str())
                        .collect();
                    Err(RpcErrorObject::invalid_params(format!(
                        "provider `{}` has no safe default permission mode; specify permission_mode explicitly (available: {})",
                        provider.label,
                        choices.join(", ")
                    )))
                }
            }
            ProviderHealthStatus::Unavailable { error } => Err(error),
            _ => Err(RpcErrorObject::internal_error(
                "unexpected provider health status variant",
            )),
        }
    }

    /// Deletes an idle thread and publishes its committed side effects even on disconnect.
    pub(crate) async fn thread_delete(
        self: &Arc<Self>,
        params: ThreadDeleteParams,
    ) -> Result<ThreadDeleteResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let thread_id = params.thread_id;
            let initial = runtime.load_thread(&thread_id).await?;
            let workspace = runtime.load_workspace(&initial.workspace_id).await?;
            runtime
                .workspaces
                .guards
                .ensure_not_removing(&workspace.id)?;
            // Keep worktree removal behind session shutdown even after the thread disappears.
            let _project_guard = runtime
                .workspaces
                .guards
                .lock_project(&workspace.project_id)
                .await;
            let current = runtime.load_thread(&thread_id).await?;
            runtime
                .workspaces
                .guards
                .ensure_not_removing(&current.workspace_id)?;
            let thread_guard = runtime.threads.lock_thread(&thread_id).await;
            let catalog = runtime.lock_catalog_mutation().await;
            if runtime.threads.has_active_turn(&thread_id).await {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    "cannot delete thread while a turn is active; cancel it first",
                ));
            }
            let deleted = runtime
                .store
                .delete_idle_thread(&thread_id)
                .await
                .map_err(|err| map_store_error(&err))?;
            let evicted_slot = runtime.threads.evict_idle_thread(&thread_id).await;
            runtime.streams.clear_thread(&thread_id);
            runtime
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned")
                .remove_thread(&thread_id);
            catalog.publish_catalog_changed(CatalogChangedNotification::ThreadRemoved {
                thread_id: thread_id.clone(),
                workspace_id: deleted.workspace_id.clone(),
                detached_child_ids: deleted.detached_child_ids.clone(),
            });
            for batch in deleted.affected_worker_batches {
                catalog.publish_worker_batch(batch);
            }
            catalog.publish_focus(runtime.store()).await;
            drop(catalog);
            if let Some(slot) = evicted_slot {
                runtime
                    .threads
                    .close_evicted_session(&thread_id, slot)
                    .await;
            }
            drop(thread_guard);
            runtime.threads.remove_thread_lock(&thread_id).await;
            Ok(ThreadDeleteResult {
                thread_id,
                workspace_id: deleted.workspace_id,
                detached_child_ids: deleted.detached_child_ids,
            })
        })
        .await
    }

    pub(crate) async fn thread_mark_read(
        self: &Arc<Self>,
        params: ThreadMarkReadParams,
    ) -> Result<ThreadMarkReadResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let thread = runtime.load_thread(&params.thread_id).await?;
            if thread.status == ThreadStatus::Idle {
                return Ok(ThreadMarkReadResult {
                    outcome: MarkReadOutcome::AlreadyIdle,
                });
            }
            match params.mode {
                MarkReadMode::Explicit => {}
                MarkReadMode::VisibleCompletion { completed_seq } => {
                    if thread.status != ThreadStatus::Ready
                        || runtime
                            .store
                            .latest_turn_completed_seq(&thread.id)
                            .await
                            .map_err(|err| map_store_error(&err))?
                            != Some(completed_seq)
                    {
                        return Ok(ThreadMarkReadResult {
                            outcome: MarkReadOutcome::Superseded,
                        });
                    }
                }
                _ => return Err(RpcErrorObject::invalid_params("unsupported read mode")),
            }
            match thread.status {
                ThreadStatus::Ready | ThreadStatus::Error { .. } => {
                    let publication = runtime.projections.mutation().await;
                    runtime
                        .store
                        .transition_thread_status(
                            None,
                            &thread.id,
                            &thread.status,
                            ThreadStatus::Idle,
                        )
                        .await
                        .map_err(|err| map_store_error(&err))?;
                    publication
                        .publish_status_and_focus(
                            runtime.store(),
                            &thread.id,
                            &thread.workspace_id,
                            ThreadStatus::Idle,
                        )
                        .await;
                    Ok(ThreadMarkReadResult {
                        outcome: MarkReadOutcome::MarkedRead,
                    })
                }
                ThreadStatus::Running { .. } | ThreadStatus::NeedsDecision { .. } => {
                    Err(RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!(
                            "cannot mark thread {} read while active (status={:?})",
                            thread.id, thread.status
                        ),
                    ))
                }
                _ => Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    format!("unsupported status on thread {}", thread.id),
                )),
            }
        })
        .await
    }

    pub(crate) async fn thread_events(
        &self,
        params: ThreadEventsParams,
    ) -> Result<ThreadEventsResult, RpcErrorObject> {
        if params.limit == Some(0) {
            return Err(RpcErrorObject::invalid_params("limit must be positive"));
        }
        let _ = self.load_thread(&params.thread_id).await?;
        let limit = params
            .limit
            .map_or(DEFAULT_THREAD_EVENTS_LIMIT, |n| {
                usize::try_from(n).unwrap_or(MAX_THREAD_EVENTS_LIMIT)
            })
            .min(MAX_THREAD_EVENTS_LIMIT);

        let id = &params.thread_id;
        let mut rows = match params.cursor {
            ThreadEventCursor::After { seq } => {
                self.store.list_thread_events(id, Some(seq), limit + 1)
            }
            ThreadEventCursor::Before { seq } => {
                self.store
                    .list_thread_events_before(id, Some(seq), limit + 1)
            }
            ThreadEventCursor::Latest => self.store.list_thread_events_before(id, None, limit + 1),
            _ => return Err(RpcErrorObject::invalid_params("unsupported event cursor")),
        }
        .await
        .map_err(|err| map_store_error(&err))?;

        let fetched = rows.len();
        rows.truncate(limit);
        // Keep the prefix nearest the requested boundary even when the byte budget binds.
        let mut events = cap_thread_events_by_budget(rows, MAX_THREAD_EVENTS_RESPONSE_BYTES)?;
        let has_more = events.len() < fetched;
        if !matches!(params.cursor, ThreadEventCursor::After { .. }) {
            events.reverse();
        }
        Ok(ThreadEventsResult { events, has_more })
    }

    pub(super) async fn load_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadRecord, RpcErrorObject> {
        self.store
            .get_thread(thread_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("thread not found: {thread_id}"),
                )
            })
    }

    pub(super) async fn load_project_mcp_servers(
        &self,
        project_id: &harn_protocol::ProjectId,
    ) -> Vec<McpServerSpec> {
        #[derive(Deserialize)]
        struct SharedConfig {
            #[serde(default)]
            mcp_servers: Vec<McpServerSpec>,
        }

        let project = match self.store.get_project(project_id).await {
            Ok(Some(project)) => project,
            Ok(None) => return Vec::new(),
            Err(error) => {
                tracing::warn!(%project_id, %error, "failed to load project MCP configuration");
                return Vec::new();
            }
        };
        match serde_json::from_str::<SharedConfig>(&project.shared_config_json) {
            Ok(config) => config.mcp_servers,
            Err(error) => {
                // Serde's display text can include the offending secret value.
                tracing::warn!(%project_id, error = ?error.classify(), line = error.line(), column = error.column(), "invalid shared project configuration");
                Vec::new()
            }
        }
    }
}
