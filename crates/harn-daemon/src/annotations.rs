//! Coordinates annotation RPCs, workspace locking, persistence, and batch dispatch.

mod anchor;
mod batch_prompt;

use std::collections::HashSet;
use std::sync::Arc;

use harn_protocol::{
    AnnotationAnchorChange, AnnotationCreateParams, AnnotationCreateResult, AnnotationDeleteParams,
    AnnotationDeleteResult, AnnotationId, AnnotationListParams, AnnotationListResult,
    AnnotationReconcileMode, AnnotationSendBatchParams, AnnotationSendBatchResult,
    AnnotationStatus, AnnotationTransitionActor, AnnotationTransitionError, AnnotationUpdateParams,
    AnnotationUpdateResult, DiffAnnotation, DiffSide, RpcErrorKind, RpcErrorObject,
    ThreadSendMessageParams, ThreadStatus,
};
use harn_store::{AnnotationPatch, AnnotationRecord, NewAnnotation, WorkspaceRecord};

use crate::ids::{next_annotation_id, now_unix_ms};
use crate::runtime::{DaemonRuntime, map_create_error, map_store_error};
use anchor::{
    AnchorTarget, LineRange, OldPathMatchMode, ReconcileCache, ReconcileOutcome, RepoRelativePath,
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
                annotations: records.into_iter().map(annotation_to_dto).collect(),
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
            let _unverified = self
                .reconcile_open_annotations(&workspace, &mut open_records)
                .await?;
        }

        let records = self
            .store
            .list_annotations(&workspace.id, params.status, file_filter.as_deref())
            .await
            .map_err(|err| map_store_error(&err))?;

        Ok(AnnotationListResult {
            annotations: records.into_iter().map(annotation_to_dto).collect(),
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
                old_match_mode: OldPathMatchMode::CreateLookup,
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

        let range_changed = params.start_line.is_some() || params.end_line.is_some();
        let content_or_anchor_changed =
            params.body_md.is_some() || range_changed || params.hunk_fingerprint.is_some();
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

        let (start_line, end_line, hunk_fingerprint, anchor_json) = if range_changed {
            let range = LineRange::new(
                params.start_line.unwrap_or(existing.start_line),
                params.end_line.unwrap_or(existing.end_line),
            )?;
            let workspace = self.load_workspace(&existing.workspace_id).await?;
            let captured = capture_annotation_anchor(
                self.vcs.as_ref(),
                &workspace,
                AnchorTarget {
                    file_path: &existing.file_path,
                    side: existing.side,
                    scope: existing.scope,
                    range,
                    explicit_fingerprint: params.hunk_fingerprint.as_deref(),
                    old_match_mode: OldPathMatchMode::BaselineOnly,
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
            let next_fp = if existing.side == DiffSide::Old {
                None
            } else {
                params.hunk_fingerprint.filter(|fp| !fp.trim().is_empty())
            };
            (None, None, next_fp, None)
        };

        let updated = self
            .store
            .update_annotation(
                &existing.id,
                AnnotationPatch {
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
            .delete_annotation(&params.annotation_id)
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
        validate_batch_id_list(&params.annotation_ids)?;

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

        // Dispatch through the canonical thread turn path FIRST so annotations are never marked
        // `sent` if the target thread rejects or fails to launch the turn. Calls
        // `send_message_inner` directly so we do not nest `run_owned` admission.
        let send_res = self
            .send_message_inner(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: params.target_thread_id.clone(),
                text: prompt,
                context: Some(context),
                reasoning_effort: None,
            })
            .await?;

        let updated = self
            .store
            .mark_annotations_sent(
                &workspace.id,
                &params.annotation_ids,
                &params.target_thread_id,
                &send_res.turn_id,
                now_unix_ms(),
            )
            .await
            .map_err(|err| {
                let mut rpc_err = map_store_error(&err);
                rpc_err.message = format!(
                    "turn {} was dispatched to thread {}, but failed to persist sent annotation status: {}",
                    send_res.turn_id, params.target_thread_id, rpc_err.message
                );
                rpc_err
            })?;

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

        let mut records = Vec::with_capacity(params.annotation_ids.len());
        for ann_id in &params.annotation_ids {
            let record = self.load_annotation(ann_id).await?;
            if record.workspace_id != workspace.id {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!(
                        "annotation `{}` does not belong to workspace `{}`",
                        record.id, workspace.id
                    ),
                ));
            }
            records.push(record);
        }

        Ok((workspace, records))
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
    /// (for [`DiffSide::New`]) or the recorded scope diff (for [`DiffSide::Old`]), persisting any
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
                    let updated = self.persist_detached_annotation(&record.id, now).await?;
                    *record = updated;
                }
            }
        }

        Ok(unverified_ids)
    }

    async fn persist_detached_annotation(
        &self,
        annotation_id: &AnnotationId,
        now: i64,
    ) -> Result<AnnotationRecord, RpcErrorObject> {
        self.store
            .update_annotation(
                annotation_id,
                AnnotationPatch {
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

fn validate_batch_id_list(ids: &[AnnotationId]) -> Result<(), RpcErrorObject> {
    if ids.is_empty() {
        return Err(RpcErrorObject::invalid_params(
            "annotation_ids must not be empty",
        ));
    }
    if ids.len() > MAX_BATCH_ANNOTATIONS {
        return Err(RpcErrorObject::invalid_params(format!(
            "annotation_ids length ({}) exceeds maximum batch size of {MAX_BATCH_ANNOTATIONS}",
            ids.len()
        )));
    }
    let mut seen_ids = HashSet::with_capacity(ids.len());
    for id in ids {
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
