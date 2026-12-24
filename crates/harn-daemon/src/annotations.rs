//! Coordinates annotation RPCs, workspace locking, persistence, and batch dispatch.

mod anchor;
mod batch_prompt;

use std::collections::HashSet;
use std::sync::Arc;

use harn_protocol::{
    AnnotationAnchorChange, AnnotationBatchItem, AnnotationBatchReceipt, AnnotationCreateParams,
    AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult, AnnotationId,
    AnnotationListParams, AnnotationListResult, AnnotationReconcileBatchParams,
    AnnotationReconcileMode, AnnotationSendBatchParams, AnnotationSendBatchResult,
    AnnotationSettleBatchParams, AnnotationSettleBatchResult, AnnotationStatus,
    AnnotationTransitionActor, AnnotationTransitionError, AnnotationUpdateParams,
    AnnotationUpdateResult, DiffAnnotation, QueuedMessage, RpcErrorKind, RpcErrorObject,
    ThreadStatus,
};
use harn_store::{
    AnnotationBatchClaim, AnnotationPatch, AnnotationRecord, AnnotationSnapshot, LaunchReceipt,
    NewAnnotation, WorkspaceRecord,
};

use crate::ids::{next_annotation_id, now_unix_ms};
use crate::runtime::{DaemonRuntime, map_create_error, map_store_error};
use anchor::{
    AnchorTarget, LineRange, ReconcileCache, ReconcileOutcome, RepoRelativePath,
    capture_annotation_anchor,
};
use batch_prompt::assemble_batch_submission;

/// Maximum UTF-8 byte length permitted for a single annotation Markdown review comment.
const MAX_ANNOTATION_BODY_BYTES: usize = 64 * 1024;

/// Maximum number of annotations allowed in a single `annotation.send_batch` request.
const MAX_BATCH_ANNOTATIONS: usize = 200;

impl DaemonRuntime {
    /// Lists annotations after optional reconciliation against the live workspace.
    ///
    /// # Errors
    ///
    /// Returns an RPC error for invalid filters, failed reads, or reconciliation failures.
    pub(crate) async fn annotation_list(
        self: &Arc<Self>,
        params: AnnotationListParams,
    ) -> Result<AnnotationListResult, RpcErrorObject> {
        let file_filter = match params.file_path.as_deref() {
            Some(raw) => Some(RepoRelativePath::parse(raw)?.into_inner()),
            None => None,
        };

        if matches!(params.reconcile, AnnotationReconcileMode::Skip) {
            let workspace = self.load_workspace(&params.workspace_id).await?;
            let records = self
                .store
                .list_annotations(&workspace.id, params.status, file_filter.as_deref())
                .await
                .map_err(|err| map_store_error(&err))?;
            return Ok(AnnotationListResult {
                pending_batches: records.pending_batches,
                annotations: records
                    .annotations
                    .into_iter()
                    .map(annotation_to_dto)
                    .collect(),
            });
        }

        self.run_owned(move |runtime| async move {
            runtime
                .annotation_list_live_inner(params, file_filter)
                .await
        })
        .await
    }

    async fn annotation_list_live_inner(
        &self,
        params: AnnotationListParams,
        file_filter: Option<String>,
    ) -> Result<AnnotationListResult, RpcErrorObject> {
        let _ann_guard = self
            .workspaces
            .guards
            .lock_annotations_if_active(&params.workspace_id)
            .await?;
        let workspace = self.load_workspace(&params.workspace_id).await?;

        // Reconcile `open` annotations first whenever the caller might observe `open` or newly
        // `detached` annotations (`status` is `None`, `Open`, or `Detached`).
        let needs_reconcile = matches!(
            params.status,
            None | Some(AnnotationStatus::Open | AnnotationStatus::Detached)
        );
        if needs_reconcile {
            let mut open_records = self
                .store
                .list_annotations(
                    &workspace.id,
                    Some(AnnotationStatus::Open),
                    file_filter.as_deref(),
                )
                .await
                .map_err(|err| map_store_error(&err))?;
            let occupied: HashSet<_> = open_records
                .pending_batches
                .into_iter()
                .flat_map(|b| b.annotation_ids)
                .collect();
            open_records
                .annotations
                .retain(|r| !occupied.contains(&r.id));
            let _unverified = self
                .reconcile_open_annotations(&workspace, &mut open_records.annotations)
                .await?;
        }

        let records = self
            .store
            .list_annotations(&workspace.id, params.status, file_filter.as_deref())
            .await
            .map_err(|err| map_store_error(&err))?;

        Ok(AnnotationListResult {
            pending_batches: records.pending_batches,
            annotations: records
                .annotations
                .into_iter()
                .map(annotation_to_dto)
                .collect(),
        })
    }

    /// Captures a diff anchor and stores a new open annotation.
    ///
    /// # Errors
    ///
    /// Returns an RPC error if validation, anchor capture, or persistence fails.
    pub(crate) async fn annotation_create(
        self: &Arc<Self>,
        params: AnnotationCreateParams,
    ) -> Result<AnnotationCreateResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.annotation_create_inner(params).await })
            .await
    }

    async fn annotation_create_inner(
        &self,
        params: AnnotationCreateParams,
    ) -> Result<AnnotationCreateResult, RpcErrorObject> {
        let file_path = RepoRelativePath::parse(&params.file_path)?;
        let range = LineRange::new(params.start_line, params.end_line)?;
        validate_annotation_body(&params.body_md)?;

        let _ann_guard = self
            .workspaces
            .guards
            .lock_annotations_if_active(&params.workspace_id)
            .await?;

        let workspace = self.load_workspace(&params.workspace_id).await?;
        let captured = capture_annotation_anchor(
            self.vcs.as_ref(),
            &workspace,
            AnchorTarget {
                file_path: file_path.as_str(),
                side: params.side,
                scope: params.scope,
                range,
                explicit_fingerprint: params.hunk_fingerprint.as_deref(),
                expected: &params.expected_anchor,
            },
        )
        .await?;

        let record = self
            .store
            .create_annotation(NewAnnotation {
                id: next_annotation_id(),
                workspace_id: workspace.id,
                file_path: captured.canonical_file_path,
                side: params.side,
                scope: params.scope,
                start_line: range.start(),
                end_line: range.end(),
                hunk_fingerprint: captured.hunk_fingerprint,
                anchor_json: captured.anchor_json,
                body_md: params.body_md,
                created_at_ms: now_unix_ms(),
            })
            .await
            .map_err(|err| map_create_error(&err, "annotation"))?;

        Ok(AnnotationCreateResult {
            annotation: annotation_to_dto(record),
        })
    }

    /// Applies user edits under the workspace annotation lock.
    ///
    /// # Errors
    ///
    /// Returns an RPC error if validation, anchor recapture, or persistence fails.
    pub(crate) async fn annotation_update(
        self: &Arc<Self>,
        params: AnnotationUpdateParams,
    ) -> Result<AnnotationUpdateResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.annotation_update_inner(params).await })
            .await
    }

    async fn annotation_update_inner(
        &self,
        params: AnnotationUpdateParams,
    ) -> Result<AnnotationUpdateResult, RpcErrorObject> {
        if let Some(ref body_md) = params.body_md {
            validate_annotation_body(body_md)?;
        }

        let initial = self.load_annotation(&params.annotation_id).await?;
        let _ann_guard = self
            .workspaces
            .guards
            .lock_annotations_if_active(&initial.workspace_id)
            .await?;
        // Reload under the workspace annotation lock so concurrent sends/deletes cannot interleave.
        let existing = self.load_annotation(&params.annotation_id).await?;

        let range_changed = params.reanchor.is_some();
        let content_or_anchor_changed = params.body_md.is_some() || range_changed;
        if !content_or_anchor_changed && params.status.is_none() {
            return Err(RpcErrorObject::invalid_params("empty annotation update"));
        }
        if range_changed {
            let snapshot = self.annotation_snapshot(&existing.workspace_id).await?;
            check_occupied(&snapshot, &existing.id)?;
        }
        if existing.revision != params.expected_revision {
            return Err(conflict(vec![existing.id]));
        }
        let invalid_transition = |err: AnnotationTransitionError| {
            RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, err.to_string())
        };
        if existing.status == AnnotationStatus::Sent && content_or_anchor_changed {
            return Err(invalid_transition(AnnotationTransitionError::SentImmutable));
        }
        if let Some(next_status) = params.status {
            let anchor_change = if range_changed {
                AnnotationAnchorChange::Reanchored
            } else {
                AnnotationAnchorChange::Unchanged
            };
            existing
                .status
                .validate_transition(
                    next_status,
                    AnnotationTransitionActor::UserUpdate,
                    anchor_change,
                )
                .map_err(invalid_transition)?;
        }

        let (start_line, end_line, hunk_fingerprint, anchor_json) =
            if let Some(reanchor) = params.reanchor {
                let range = LineRange::new(reanchor.start_line, reanchor.end_line)?;
                let workspace = self.load_workspace(&existing.workspace_id).await?;
                let captured = capture_annotation_anchor(
                    self.vcs.as_ref(),
                    &workspace,
                    AnchorTarget {
                        file_path: &existing.file_path,
                        side: existing.side,
                        scope: existing.scope,
                        range,
                        explicit_fingerprint: reanchor.hunk_fingerprint.as_deref(),
                        expected: &reanchor.expected_anchor,
                    },
                )
                .await?;
                (
                    Some(range.start()),
                    Some(range.end()),
                    Some(captured.hunk_fingerprint),
                    Some(captured.anchor_json),
                )
            } else {
                (None, None, None, None)
            };

        let updated = self
            .store
            .update_annotation(
                &existing.id,
                AnnotationPatch {
                    expected_revision: params.expected_revision,
                    actor: AnnotationTransitionActor::UserUpdate,
                    start_line,
                    end_line,
                    hunk_fingerprint,
                    anchor_json,
                    body_md: params.body_md,
                    status: params.status,
                    updated_at_ms: now_unix_ms(),
                },
            )
            .await
            .map_err(|err| map_store_error(&err))?;

        Ok(AnnotationUpdateResult {
            annotation: annotation_to_dto(updated),
        })
    }

    /// Deletes a review note under its workspace annotation lock.
    ///
    /// # Errors
    ///
    /// Returns an RPC error if the annotation cannot be loaded or deleted.
    pub(crate) async fn annotation_delete(
        self: &Arc<Self>,
        params: AnnotationDeleteParams,
    ) -> Result<AnnotationDeleteResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.annotation_delete_inner(params).await })
            .await
    }

    async fn annotation_delete_inner(
        &self,
        params: AnnotationDeleteParams,
    ) -> Result<AnnotationDeleteResult, RpcErrorObject> {
        let existing = self.load_annotation(&params.annotation_id).await?;
        let _ann_guard = self
            .workspaces
            .guards
            .lock_annotations_if_active(&existing.workspace_id)
            .await?;
        self.store
            .delete_annotation(&params.annotation_id, params.expected_revision)
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(AnnotationDeleteResult { ok: true })
    }

    /// Reconciles and dispatches open review notes to a thread.
    ///
    /// # Errors
    ///
    /// Returns an RPC error if validation, dispatch, or recording delivery fails.
    pub(crate) async fn annotation_send_batch(
        self: &Arc<Self>,
        params: AnnotationSendBatchParams,
    ) -> Result<AnnotationSendBatchResult, RpcErrorObject> {
        self.run_owned(
            move |runtime| async move { runtime.annotation_send_batch_inner(params).await },
        )
        .await
    }

    async fn annotation_send_batch_inner(
        self: &Arc<Self>,
        params: AnnotationSendBatchParams,
    ) -> Result<AnnotationSendBatchResult, RpcErrorObject> {
        validate_batch_items(&params.items)?;

        let _ann_guard = self
            .workspaces
            .guards
            .lock_annotations_if_active(&params.workspace_id)
            .await?;
        let (workspace, mut records) = self.load_and_validate_batch_targets(&params).await?;

        // Reconcile every `open` annotation in the batch BEFORE rendering excerpts or starting a turn.
        let unverified_ids = self
            .reconcile_open_annotations(&workspace, &mut records)
            .await?;

        ensure_batch_annotations_ready(&records, &unverified_ids)?;

        let (prompt, context) = assemble_batch_submission(&records, params.extra_note.as_deref())?;

        let query = AnnotationReconcileBatchParams {
            client_request_id: params.client_request_id.clone(),
            workspace_id: workspace.id.clone(),
            target_thread_id: params.target_thread_id.clone(),
        };
        let claim = AnnotationBatchClaim {
            request_fingerprint: request_fingerprint(&params)?,
            client_request_id: params.client_request_id.clone(),
            workspace_id: workspace.id,
            items: params.items,
        };
        let send_res = self
            .send_message_inner(
                params.target_thread_id,
                QueuedMessage {
                    text: prompt,
                    context: Some(context),
                    reasoning_effort: None,
                },
                Some(LaunchReceipt::AnnotationBatch(claim)),
            )
            .await?;
        let updated = match self
            .store
            .complete_annotation_batch_sent(params.client_request_id)
            .await
        {
            Ok(records) => records,
            Err(error) => {
                self.resolve_failed_batch(query).await;
                return Err(map_store_error(&error));
            }
        };
        let sent_count = u32::try_from(updated.len()).unwrap_or(u32::MAX);
        Ok(AnnotationSendBatchResult {
            turn_id: send_res.turn_id,
            event_seq: send_res.event_seq,
            sent_count,
            annotations: updated.into_iter().map(annotation_to_dto).collect(),
        })
    }

    async fn load_and_validate_batch_targets(
        &self,
        params: &AnnotationSendBatchParams,
    ) -> Result<(WorkspaceRecord, Vec<AnnotationRecord>), RpcErrorObject> {
        let workspace = self.load_workspace(&params.workspace_id).await?;
        let target_thread = self
            .store
            .get_thread(&params.target_thread_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("thread not found: {}", params.target_thread_id),
                )
            })?;

        if target_thread.workspace_id != workspace.id {
            return Err(RpcErrorObject::invalid_params(format!(
                "target thread `{}` belongs to workspace `{}`, expected `{}`",
                target_thread.id, target_thread.workspace_id, workspace.id
            )));
        }
        if !matches!(
            target_thread.status,
            ThreadStatus::Idle | ThreadStatus::Ready | ThreadStatus::Error { .. }
        ) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "cannot send annotations while thread {} is in state {:?}",
                    target_thread.id, target_thread.status
                ),
            ));
        }

        let snapshot = self.annotation_snapshot(&workspace.id).await?;
        let mut records = Vec::with_capacity(params.items.len());
        let mut stale = Vec::new();
        for item in &params.items {
            check_occupied(&snapshot, &item.id)?;
            let record = snapshot
                .annotations
                .iter()
                .find(|r| r.id == item.id)
                .ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::NotFound,
                        format!("annotation not found: {}", item.id),
                    )
                })?;
            if record.revision != item.expected_revision {
                stale.push(item.id.clone());
            }
            records.push(record.clone());
        }
        if !stale.is_empty() {
            return Err(conflict(stale));
        }
        Ok((workspace, records))
    }

    async fn annotation_snapshot(
        &self,
        workspace: &harn_protocol::WorkspaceId,
    ) -> Result<AnnotationSnapshot, RpcErrorObject> {
        self.store
            .list_annotations(workspace, None, None)
            .await
            .map_err(|err| map_store_error(&err))
    }

    /// Seals unseen requests without waiting behind an in-flight provider launch.
    pub(crate) async fn annotation_reconcile_batch(
        self: &Arc<Self>,
        params: AnnotationReconcileBatchParams,
    ) -> Result<AnnotationBatchReceipt, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            runtime
                .store
                .reconcile_annotation_batch(params)
                .await
                .map_err(|err| map_store_error(&err))
        })
        .await
    }

    /// Serializes a manual settlement with workspace annotation mutations.
    pub(crate) async fn annotation_settle_batch(
        self: &Arc<Self>,
        params: AnnotationSettleBatchParams,
    ) -> Result<AnnotationSettleBatchResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _ann_guard = runtime
                .workspaces
                .guards
                .lock_annotations_if_active(&params.workspace_id)
                .await?;
            let settled = runtime
                .store
                .settle_annotation_batch(params)
                .await
                .map_err(|err| map_store_error(&err))?;
            Ok(AnnotationSettleBatchResult {
                receipt: settled.receipt,
                annotations: settled
                    .annotations
                    .into_iter()
                    .map(annotation_to_dto)
                    .collect(),
            })
        })
        .await
    }

    /// Resolves a failed claimed launch at the durable message boundary.
    pub(crate) async fn resolve_failed_batch(&self, query: AnnotationReconcileBatchParams) {
        let id = query.client_request_id.clone();
        let result = match self.store.reconcile_annotation_batch(query).await {
            Ok(AnnotationBatchReceipt::Launching { .. }) => {
                self.store.abort_annotation_batch_launch(id).await
            }
            Ok(AnnotationBatchReceipt::Persisted { .. }) => {
                self.store.mark_annotation_batch_uncertain(id).await
            }
            // A lost commit acknowledgement can leave a completed receipt.
            Ok(_) => return,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.shutdown_on_store_error(error);
        }
    }

    async fn load_annotation(
        &self,
        annotation_id: &AnnotationId,
    ) -> Result<AnnotationRecord, RpcErrorObject> {
        self.store
            .get_annotation(annotation_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("annotation not found: {annotation_id}"),
                )
            })
    }

    /// Reconciles every [`AnnotationStatus::Open`] record in `records` against live workspace files
    /// (for [`harn_protocol::DiffSide::New`]) or the recorded scope diff (for [`harn_protocol::DiffSide::Old`]), persisting any
    /// shifted coordinates or [`AnnotationStatus::Detached`] transitions in Turso.
    ///
    /// Returns the identifiers of any `Open` annotations that could not be verified because their
    /// target file exceeded the workspace text size limit or their diff was truncated.
    async fn reconcile_open_annotations(
        &self,
        workspace: &WorkspaceRecord,
        records: &mut [AnnotationRecord],
    ) -> Result<Vec<AnnotationId>, RpcErrorObject> {
        let mut cache = ReconcileCache::new(self.vcs.as_ref(), workspace);
        let now = now_unix_ms();
        let mut unverified_ids = Vec::new();

        for record in records.iter_mut() {
            if record.status != AnnotationStatus::Open {
                continue;
            }
            match cache.reconcile(record).await? {
                ReconcileOutcome::Unchanged => {}
                ReconcileOutcome::Unverified => {
                    unverified_ids.push(record.id.clone());
                }
                ReconcileOutcome::Reanchored {
                    range,
                    hunk_fingerprint,
                } => {
                    let updated = self
                        .store
                        .update_annotation(
                            &record.id,
                            AnnotationPatch {
                                expected_revision: record.revision,
                                actor: AnnotationTransitionActor::Reconcile,
                                start_line: Some(range.start()),
                                end_line: Some(range.end()),
                                hunk_fingerprint: Some(hunk_fingerprint),
                                anchor_json: None,
                                body_md: None,
                                status: None,
                                updated_at_ms: now,
                            },
                        )
                        .await
                        .map_err(|err| map_store_error(&err))?;
                    *record = updated;
                }
                ReconcileOutcome::Detached => {
                    let updated = self.persist_detached_annotation(record, now).await?;
                    *record = updated;
                }
            }
        }

        Ok(unverified_ids)
    }

    async fn persist_detached_annotation(
        &self,
        record: &AnnotationRecord,
        now: i64,
    ) -> Result<AnnotationRecord, RpcErrorObject> {
        self.store
            .update_annotation(
                &record.id,
                AnnotationPatch {
                    expected_revision: record.revision,
                    actor: AnnotationTransitionActor::Reconcile,
                    start_line: None,
                    end_line: None,
                    hunk_fingerprint: None,
                    anchor_json: None,
                    body_md: None,
                    status: Some(AnnotationStatus::Detached),
                    updated_at_ms: now,
                },
            )
            .await
            .map_err(|err| map_store_error(&err))
    }
}

fn annotation_to_dto(record: AnnotationRecord) -> DiffAnnotation {
    let anchor =
        anchor::parse_anchor(&record.anchor_json).map(anchor::AnnotationAnchor::into_snapshot);
    DiffAnnotation {
        revision: record.revision,
        id: record.id,
        workspace_id: record.workspace_id,
        file_path: record.file_path,
        side: record.side,
        scope: record.scope,
        start_line: record.start_line,
        end_line: record.end_line,
        hunk_fingerprint: record.hunk_fingerprint,
        body_md: record.body_md,
        status: record.status,
        sent_thread_id: record.sent_thread_id,
        sent_turn_id: record.sent_turn_id,
        anchor,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

fn validate_annotation_body(body_md: &str) -> Result<(), RpcErrorObject> {
    if body_md.trim().is_empty() {
        return Err(RpcErrorObject::invalid_params(
            "annotation body_md must not be empty",
        ));
    }
    if body_md.len() > MAX_ANNOTATION_BODY_BYTES {
        return Err(RpcErrorObject::invalid_params(format!(
            "annotation body_md ({} bytes) exceeds maximum of {MAX_ANNOTATION_BODY_BYTES} bytes",
            body_md.len()
        )));
    }
    Ok(())
}

fn request_fingerprint(params: &AnnotationSendBatchParams) -> Result<String, RpcErrorObject> {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    hash.write(
        &serde_json::to_vec(params)
            .map_err(|err| RpcErrorObject::internal_error(err.to_string()))?,
    );
    Ok(format!("{:016x}", hash.finish()))
}

fn conflict(annotation_ids: Vec<AnnotationId>) -> RpcErrorObject {
    RpcErrorObject::from_kind(
        RpcErrorKind::AnnotationConflict { annotation_ids },
        "annotation revisions changed",
    )
}

fn check_occupied(snapshot: &AnnotationSnapshot, id: &AnnotationId) -> Result<(), RpcErrorObject> {
    if snapshot
        .pending_batches
        .iter()
        .any(|b| b.annotation_ids.contains(id))
    {
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            "annotation has a pending delivery",
        ));
    }
    Ok(())
}

fn validate_batch_items(ids: &[AnnotationBatchItem]) -> Result<(), RpcErrorObject> {
    if ids.is_empty() {
        return Err(RpcErrorObject::invalid_params("items must not be empty"));
    }
    if ids.len() > MAX_BATCH_ANNOTATIONS {
        return Err(RpcErrorObject::invalid_params(format!(
            "items length ({}) exceeds maximum batch size of {MAX_BATCH_ANNOTATIONS}",
            ids.len()
        )));
    }
    let mut seen_ids = HashSet::with_capacity(ids.len());
    for item in ids {
        let id = &item.id;
        if !seen_ids.insert(id) {
            return Err(RpcErrorObject::invalid_params(format!(
                "duplicate annotation id in batch: {id}"
            )));
        }
    }
    Ok(())
}

fn ensure_batch_annotations_ready(
    records: &[AnnotationRecord],
    unverified_ids: &[AnnotationId],
) -> Result<(), RpcErrorObject> {
    let detached_ids: Vec<AnnotationId> = records
        .iter()
        .filter(|rec| rec.status == AnnotationStatus::Detached)
        .map(|rec| rec.id.clone())
        .collect();
    if !detached_ids.is_empty() {
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::AnnotationDetached {
                annotation_ids: detached_ids.clone(),
            },
            format!(
                "cannot send batch: {} annotation(s) are detached because their target code changed or disappeared",
                detached_ids.len()
            ),
        ));
    }

    let non_open: Vec<&AnnotationRecord> = records
        .iter()
        .filter(|rec| rec.status != AnnotationStatus::Open)
        .collect();
    if !non_open.is_empty() {
        let summary = non_open
            .iter()
            .map(|rec| format!("{} ({})", rec.id, rec.status))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            format!("only open annotations can be sent; ineligible: {summary}"),
        ));
    }

    if !unverified_ids.is_empty() {
        let summary = unverified_ids
            .iter()
            .map(AnnotationId::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            format!(
                "cannot send batch: anchor(s) could not be verified because the target file or diff exceeded size/truncation limits: {summary}"
            ),
        ));
    }

    Ok(())
}
