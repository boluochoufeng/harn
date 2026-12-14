//! Gate 2b `workspace.diff` and `annotation.*` handlers, Exception #6 re-anchoring (`Old`/`New`),
//! and `annotation.send_batch` Markdown prompt assembly.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use harn_protocol::{
    AnnotationAnchorSnapshot, AnnotationCreateParams, AnnotationCreateResult,
    AnnotationDeleteParams, AnnotationDeleteResult, AnnotationId, AnnotationListParams,
    AnnotationListResult, AnnotationReconcileMode, AnnotationSendBatchParams,
    AnnotationSendBatchResult, AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult,
    DiffAnnotation, DiffDetail, DiffHunk, DiffLine, DiffLineKind, DiffNoteAttachmentOrigin,
    DiffNoteAttachmentRef, DiffScope, DiffSide, FileDiff, PromptAttachment, PromptAttachmentKind,
    PromptContext, RPC_CODE_INVALID_PARAMS, RpcErrorKind, RpcErrorObject, ThreadSendMessageParams,
    ThreadStatus, WorkspaceDiffParams, WorkspaceDiffResult,
};
use harn_store::{AnnotationPatch, AnnotationRecord, NewAnnotation, Store, WorkspaceRecord};
use harn_vcs::{BINARY_SNIFF_BYTES, VcsDiffScope, WorkspaceDiff, compute_hunk_fingerprint};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncReadExt as _;

use crate::ids::{next_annotation_id, now_unix_ms};
use crate::runtime::{DaemonRuntime, map_create_error, map_store_error};
use crate::workspace_lifecycle::map_vcs_error;

/// Maximum inclusive line span permitted for a single diff annotation so anchor payloads and
/// batch-sent prompts remain bounded.
const MAX_ANNOTATION_LINE_SPAN: u32 = 200;

/// Maximum working-tree file byte size read into memory when anchoring or reconciling `new`-side
/// annotations (avoids loading multi-hundred-megabyte artifacts during `annotation.list`).
const MAX_ANNOTATION_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum UTF-8 byte length permitted for a single annotation Markdown review comment.
const MAX_ANNOTATION_BODY_BYTES: usize = 64 * 1024;

/// Maximum number of annotations allowed in a single `annotation.send_batch` request.
const MAX_BATCH_ANNOTATIONS: usize = 200;

/// Maximum number of surrounding lines stored before and after an anchored range for disambiguating
/// duplicate code blocks during Exception #6 re-anchoring.
const ANCHOR_CONTEXT_LINES: usize = 2;

/// Minimum trimmed byte length for a single-line target to relocate without at least one matching
/// context line (prevents a deleted lone `"}"` or blank line from jumping to an unrelated brace).
const TRIVIAL_SINGLE_LINE_MIN_BYTES: usize = 8;

/// Schema version tag stored inside `diff_annotations.anchor_json`.
const ANCHOR_SCHEMA_VERSION: u8 = 1;

/// Maximum serialized `anchor_json` byte size permitted for a single annotation.
const MAX_ANCHOR_JSON_BYTES: usize = 64 * 1024;

/// Maximum assembled Markdown prompt byte size for `annotation.send_batch` so the resulting
/// `user_message` event stays comfortably below [`harn_protocol::MAX_FRAME_BYTES`] (16 MiB).
const MAX_BATCH_PROMPT_BYTES: usize = 2 * 1024 * 1024;

/// Structured anchor payload persisted in `diff_annotations.anchor_json` for Exception #6
/// re-anchoring and deterministic code-excerpt rendering on both `new` and `old` diff sides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AnnotationAnchor {
    v: u8,
    scope: DiffScope,
    target_lines: Vec<String>,
    before_context: Vec<String>,
    after_context: Vec<String>,
}

/// Result of capturing an anchor for a requested `(file_path, side, scope, start_line..=end_line)`.
struct CapturedAnchor {
    /// Canonical repository-relative path stored in `diff_annotations.file_path` (for
    /// [`DiffSide::Old`], always the matched baseline `old_path`).
    canonical_file_path: String,
    hunk_fingerprint: String,
    anchor_json: String,
}

/// Strategy for matching [`FileDiff`] entries when capturing an [`DiffSide::Old`] anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OldPathMatchMode {
    /// Initial creation may pass either `display_path()` or `old_path` from `workspace.diff`.
    CreateLookup,
    /// Recapture on update matches strictly against the recorded baseline `old_path`.
    BaselineOnly,
}

/// Result of reading a workspace-contained file for `new`-side anchoring or reconciliation.
enum WorkspaceFileContent {
    Text(Vec<String>),
    MissingOrBinary,
    TooLarge,
}

/// Outcome of reconciling a single `open` annotation against live workspace state.
enum ReconcileOutcome {
    Unchanged,
    Reanchored {
        start_line: u32,
        end_line: u32,
        hunk_fingerprint: String,
    },
    Detached,
    /// Anchor could not be verified because the file exceeded [`MAX_ANNOTATION_FILE_BYTES`] or
    /// the diff was truncated; `annotation.list` preserves `Open` status while `send_batch` rejects.
    Unverified,
}

/// Per-request cache preventing redundant disk reads and `git diff` invocations while reconciling
/// multiple annotations in the same workspace.
struct ReconcileCache<'a> {
    runtime: &'a DaemonRuntime,
    workspace: &'a WorkspaceRecord,
    canonical_root: Option<PathBuf>,
    file_lines: HashMap<String, WorkspaceFileContent>,
    diffs: HashMap<DiffScope, WorkspaceDiff>,
}

impl<'a> ReconcileCache<'a> {
    fn new(runtime: &'a DaemonRuntime, workspace: &'a WorkspaceRecord) -> Self {
        Self {
            runtime,
            workspace,
            canonical_root: None,
            file_lines: HashMap::new(),
            diffs: HashMap::new(),
        }
    }

    async fn read_file_content(
        &mut self,
        rel_path: &str,
    ) -> Result<&WorkspaceFileContent, RpcErrorObject> {
        if !self.file_lines.contains_key(rel_path) {
            let loaded = self.load_file_content_uncached(rel_path).await?;
            self.file_lines.insert(rel_path.to_owned(), loaded);
        }
        Ok(self
            .file_lines
            .get(rel_path)
            .expect("file content entry was inserted for requested path"))
    }

    async fn load_file_content_uncached(
        &mut self,
        rel_path: &str,
    ) -> Result<WorkspaceFileContent, RpcErrorObject> {
        if self.canonical_root.is_none() {
            match fs::canonicalize(Path::new(&self.workspace.path)).await {
                Ok(root) => self.canonical_root = Some(root),
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Ok(WorkspaceFileContent::MissingOrBinary);
                }
                Err(err) => {
                    return Err(RpcErrorObject::internal_error(format!(
                        "failed to resolve workspace directory `{}`: {err}",
                        self.workspace.path
                    )));
                }
            }
        }
        let root = self
            .canonical_root
            .as_ref()
            .expect("canonical root initialized above");
        match read_workspace_text_lines_contained(root, rel_path).await {
            Ok(content) => Ok(content),
            // A symlink replaced to escape the workspace root or point into `.git` is no longer a
            // valid annotation target.
            Err(err) if err.code == RPC_CODE_INVALID_PARAMS => {
                Ok(WorkspaceFileContent::MissingOrBinary)
            }
            Err(err) => Err(err),
        }
    }

    async fn diff_for_scope(&mut self, scope: DiffScope) -> Result<&WorkspaceDiff, RpcErrorObject> {
        if !self.diffs.contains_key(&scope) {
            let ws_path = Path::new(&self.workspace.path);
            ensure_workspace_is_git_root(ws_path).await?;
            let vcs_scope = vcs_diff_scope(self.workspace, scope);
            let diff = self
                .runtime
                .vcs
                .diff(ws_path, vcs_scope, DiffDetail::Full)
                .await
                .map_err(|err| map_vcs_error(&err))?;
            self.diffs.insert(scope, diff);
        }
        Ok(self
            .diffs
            .get(&scope)
            .expect("diff entry was inserted for requested scope"))
    }
}

impl DaemonRuntime {
    // -------------------------------------------------------------------------
    // workspace.diff handler
    // -------------------------------------------------------------------------

    pub(crate) async fn workspace_diff(
        &self,
        params: WorkspaceDiffParams,
    ) -> Result<WorkspaceDiffResult, RpcErrorObject> {
        let workspace = self.load_workspace(&params.workspace_id).await?;
        let ws_path = Path::new(&workspace.path);
        ensure_workspace_is_git_root(ws_path).await?;
        let vcs_scope = vcs_diff_scope(&workspace, params.scope);
        let diff = self
            .vcs
            .diff(ws_path, vcs_scope, params.detail)
            .await
            .map_err(|err| map_vcs_error(&err))?;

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

    // -------------------------------------------------------------------------
    // annotation.* handlers
    // -------------------------------------------------------------------------

    pub(crate) async fn annotation_list(
        self: &Arc<Self>,
        params: AnnotationListParams,
    ) -> Result<AnnotationListResult, RpcErrorObject> {
        let file_filter = match params.file_path.as_deref() {
            Some(raw) => Some(validate_repo_relative_path(raw)?),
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
        let _ann_guard = self.lock_workspace_annotations(&params.workspace_id).await;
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
        let file_path = validate_repo_relative_path(&params.file_path)?;
        validate_line_range(params.start_line, params.end_line)?;
        validate_annotation_body(&params.body_md)?;

        let _ann_guard = self.lock_workspace_annotations(&params.workspace_id).await;
        if self.is_workspace_removing(&params.workspace_id) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!("workspace {} is being removed", params.workspace_id),
            ));
        }

        let workspace = self.load_workspace(&params.workspace_id).await?;
        let captured = self
            .capture_annotation_anchor(
                &workspace,
                &file_path,
                params.side,
                params.scope,
                params.start_line,
                params.end_line,
                params.hunk_fingerprint.as_deref(),
                OldPathMatchMode::CreateLookup,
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
                start_line: params.start_line,
                end_line: params.end_line,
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
        let _ann_guard = self.lock_workspace_annotations(&initial.workspace_id).await;
        // Reload under the workspace annotation lock so concurrent sends/deletes cannot interleave.
        let existing = self.load_annotation(&params.annotation_id).await?;

        let range_changed = params.start_line.is_some() || params.end_line.is_some();
        let content_or_anchor_changed =
            params.body_md.is_some() || range_changed || params.hunk_fingerprint.is_some();
        if existing.status == AnnotationStatus::Sent && content_or_anchor_changed {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "annotation `{}` has already been sent and its content or range cannot be edited",
                    existing.id
                ),
            ));
        }

        if let Some(next_status) = params.status {
            validate_annotation_status_update(existing.status, next_status, range_changed)?;
        }

        let (start_line, end_line, hunk_fingerprint, anchor_json) = if range_changed {
            let workspace = self.load_workspace(&existing.workspace_id).await?;
            let new_start = params.start_line.unwrap_or(existing.start_line);
            let new_end = params.end_line.unwrap_or(existing.end_line);
            validate_line_range(new_start, new_end)?;

            let captured = self
                .capture_annotation_anchor(
                    &workspace,
                    &existing.file_path,
                    existing.side,
                    existing.scope,
                    new_start,
                    new_end,
                    params.hunk_fingerprint.as_deref(),
                    OldPathMatchMode::BaselineOnly,
                )
                .await?;
            (
                Some(new_start),
                Some(new_end),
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
            .lock_workspace_annotations(&existing.workspace_id)
            .await;
        self.store
            .delete_annotation(&params.annotation_id)
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(AnnotationDeleteResult { ok: true })
    }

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

        let _ann_guard = self.lock_workspace_annotations(&params.workspace_id).await;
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
        if self.is_workspace_removing(&params.workspace_id) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!("workspace {} is being removed", params.workspace_id),
            ));
        }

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

    // -------------------------------------------------------------------------
    // Internal anchor capture & Exception #6 re-anchoring helpers
    // -------------------------------------------------------------------------

    async fn load_workspace(
        &self,
        workspace_id: &harn_protocol::WorkspaceId,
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

    #[expect(
        clippy::too_many_arguments,
        reason = "Captures an annotation anchor from the exact validated RPC creation fields"
    )]
    async fn capture_annotation_anchor(
        &self,
        workspace: &WorkspaceRecord,
        file_path: &str,
        side: DiffSide,
        scope: DiffScope,
        start_line: u32,
        end_line: u32,
        explicit_fingerprint: Option<&str>,
        old_match_mode: OldPathMatchMode,
    ) -> Result<CapturedAnchor, RpcErrorObject> {
        let (canonical_file_path, anchor, computed_fp) = match side {
            DiffSide::New => {
                let (anchor, fp) = capture_new_side_anchor(
                    workspace,
                    file_path,
                    scope,
                    start_line,
                    end_line,
                    explicit_fingerprint,
                )
                .await?;
                (file_path.to_owned(), anchor, fp)
            }
            DiffSide::Old => {
                self.capture_old_side_anchor(
                    workspace,
                    file_path,
                    scope,
                    start_line,
                    end_line,
                    explicit_fingerprint,
                    old_match_mode,
                )
                .await?
            }
            _ => {
                return Err(RpcErrorObject::invalid_params("unsupported diff side"));
            }
        };

        let anchor_json = serde_json::to_string(&anchor).map_err(|err| {
            RpcErrorObject::internal_error(format!("failed to serialize annotation anchor: {err}"))
        })?;
        if anchor_json.len() > MAX_ANCHOR_JSON_BYTES {
            return Err(RpcErrorObject::invalid_params(format!(
                "anchored code excerpt exceeds maximum size of {MAX_ANCHOR_JSON_BYTES} bytes"
            )));
        }

        Ok(CapturedAnchor {
            canonical_file_path,
            hunk_fingerprint: computed_fp,
            anchor_json,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Captures an old-side anchor directly from validated RPC parameters"
    )]
    async fn capture_old_side_anchor(
        &self,
        workspace: &WorkspaceRecord,
        file_path: &str,
        scope: DiffScope,
        start_line: u32,
        end_line: u32,
        explicit_fingerprint: Option<&str>,
        match_mode: OldPathMatchMode,
    ) -> Result<(String, AnnotationAnchor, String), RpcErrorObject> {
        let ws_path = Path::new(&workspace.path);
        ensure_workspace_is_git_root(ws_path).await?;
        let diff = self
            .vcs
            .diff(ws_path, vcs_diff_scope(workspace, scope), DiffDetail::Full)
            .await
            .map_err(|err| map_vcs_error(&err))?;
        let matching: Vec<&FileDiff> = matching_file_diffs(&diff.files, file_path, match_mode);
        if matching.is_empty() {
            return Err(RpcErrorObject::invalid_params(format!(
                "file `{file_path}` has no diff entries in scope `{scope}` for old-side annotation"
            )));
        }
        let preferred_fp = explicit_fingerprint
            .map(str::trim)
            .filter(|fp| !fp.is_empty());
        let mut saw_binary_or_truncated = false;
        let mut fallback: Option<(String, AnnotationAnchor, String)> = None;
        for file_diff in matching {
            if file_diff.is_binary || file_diff.is_truncated {
                saw_binary_or_truncated = true;
                continue;
            }
            if let Some((anchor, hunk_fp)) =
                extract_old_side_anchor(file_diff, scope, start_line, end_line, preferred_fp)
            {
                let baseline_path = file_diff
                    .old_path
                    .clone()
                    .unwrap_or_else(|| file_path.to_owned());
                if preferred_fp.is_none_or(|wanted| hunk_fp == wanted) {
                    return Ok((baseline_path, anchor, hunk_fp));
                }
                if fallback.is_none() {
                    fallback = Some((baseline_path, anchor, hunk_fp));
                }
            }
        }
        if let Some(found) = fallback {
            return Ok(found);
        }
        if saw_binary_or_truncated {
            Err(RpcErrorObject::invalid_params(format!(
                "cannot anchor old-side annotation on binary or truncated diff `{file_path}`"
            )))
        } else {
            Err(RpcErrorObject::invalid_params(format!(
                "deleted old-side line range {start_line}..={end_line} not found in `{file_path}` ({scope} diff)"
            )))
        }
    }

    /// Reconciles every [`AnnotationStatus::Open`] record in `records` against live workspace files
    /// (for [`DiffSide::New`]) or the recorded scope diff (for [`DiffSide::Old`]), persisting any
    /// shifted coordinates or [`AnnotationStatus::Detached`] transitions in Turso.
    ///
    /// Returns the identifiers of any `Open` annotations that could not be verified because their
    /// target file exceeded [`MAX_ANNOTATION_FILE_BYTES`] or their diff was truncated.
    async fn reconcile_open_annotations(
        &self,
        workspace: &WorkspaceRecord,
        records: &mut [AnnotationRecord],
    ) -> Result<Vec<AnnotationId>, RpcErrorObject> {
        let mut cache = ReconcileCache::new(self, workspace);
        let now = now_unix_ms();
        let mut unverified_ids = Vec::new();

        for record in records.iter_mut() {
            if record.status != AnnotationStatus::Open {
                continue;
            }
            let Some(anchor) = parse_anchor(&record.anchor_json) else {
                let updated = self.persist_detached_annotation(&record.id, now).await?;
                *record = updated;
                continue;
            };

            let outcome = match record.side {
                DiffSide::New => match cache.read_file_content(&record.file_path).await? {
                    WorkspaceFileContent::Text(lines) => {
                        reconcile_new_side(record, &anchor, Some(lines.as_slice()))
                    }
                    WorkspaceFileContent::MissingOrBinary => ReconcileOutcome::Detached,
                    WorkspaceFileContent::TooLarge => ReconcileOutcome::Unverified,
                },
                DiffSide::Old => {
                    let diff = cache.diff_for_scope(record.scope).await?;
                    reconcile_old_side(record, &anchor, diff)
                }
                _ => ReconcileOutcome::Detached,
            };

            match outcome {
                ReconcileOutcome::Unchanged => {}
                ReconcileOutcome::Unverified => {
                    unverified_ids.push(record.id.clone());
                }
                ReconcileOutcome::Reanchored {
                    start_line,
                    end_line,
                    hunk_fingerprint,
                } => {
                    let updated = self
                        .store
                        .update_annotation(
                            &record.id,
                            AnnotationPatch {
                                start_line: Some(start_line),
                                end_line: Some(end_line),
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

// -----------------------------------------------------------------------------
// Pure validation, anchoring, reconciliation, and prompt formatting helpers
// -----------------------------------------------------------------------------

async fn ensure_workspace_is_git_root(workspace_path: &Path) -> Result<(), RpcErrorObject> {
    let git_marker = workspace_path.join(".git");
    match fs::metadata(&git_marker).await {
        Ok(meta) if meta.is_dir() || meta.is_file() => Ok(()),
        Ok(_) => Err(RpcErrorObject::invalid_params(format!(
            "workspace `{}` is not a Git repository or worktree root",
            workspace_path.display()
        ))),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Err(RpcErrorObject::invalid_params(format!(
                "workspace `{}` is not a Git repository or worktree root",
                workspace_path.display()
            )))
        }
        Err(err) => Err(RpcErrorObject::internal_error(format!(
            "failed to inspect `{}`: {err}",
            git_marker.display()
        ))),
    }
}

async fn capture_new_side_anchor(
    workspace: &WorkspaceRecord,
    file_path: &str,
    scope: DiffScope,
    start_line: u32,
    end_line: u32,
    explicit_fingerprint: Option<&str>,
) -> Result<(AnnotationAnchor, String), RpcErrorObject> {
    let canonical_root = fs::canonicalize(Path::new(&workspace.path))
        .await
        .map_err(|err| {
            RpcErrorObject::invalid_params(format!(
                "workspace directory `{}` is not accessible: {err}",
                workspace.path
            ))
        })?;
    let lines = match read_workspace_text_lines_contained(&canonical_root, file_path).await? {
        WorkspaceFileContent::Text(lines) => lines,
        WorkspaceFileContent::MissingOrBinary => {
            return Err(RpcErrorObject::invalid_params(format!(
                "file `{file_path}` does not exist or is not a readable text file in workspace"
            )));
        }
        WorkspaceFileContent::TooLarge => {
            return Err(RpcErrorObject::invalid_params(format!(
                "file `{file_path}` exceeds maximum readable size ({MAX_ANNOTATION_FILE_BYTES} bytes)"
            )));
        }
    };
    let total_lines = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    if end_line > total_lines {
        return Err(RpcErrorObject::invalid_params(format!(
            "line range {start_line}..={end_line} exceeds `{file_path}` length ({total_lines} lines)"
        )));
    }
    let start_idx = usize::try_from(start_line - 1).unwrap_or(0);
    let end_idx = usize::try_from(end_line).unwrap_or(lines.len());
    let target_lines = lines[start_idx..end_idx].to_vec();
    let before_start = start_idx.saturating_sub(ANCHOR_CONTEXT_LINES);
    let before_context = lines[before_start..start_idx].to_vec();
    let after_end = (end_idx + ANCHOR_CONTEXT_LINES).min(lines.len());
    let after_context = lines[end_idx..after_end].to_vec();

    let synthetic: Vec<DiffLine> = target_lines
        .iter()
        .enumerate()
        .map(|(idx, content)| DiffLine {
            kind: DiffLineKind::Context,
            old_line: None,
            new_line: Some(start_line.saturating_add(u32::try_from(idx).unwrap_or(0))),
            content: content.clone(),
        })
        .collect();
    let fp = explicit_fingerprint
        .map(str::trim)
        .filter(|fp| !fp.is_empty())
        .map_or_else(|| compute_hunk_fingerprint(&synthetic), str::to_owned);
    Ok((
        AnnotationAnchor {
            v: ANCHOR_SCHEMA_VERSION,
            scope,
            target_lines,
            before_context,
            after_context,
        },
        fp,
    ))
}

fn anchor_snapshot_from_json(raw: &str) -> Option<AnnotationAnchorSnapshot> {
    let anchor = parse_anchor(raw)?;
    Some(AnnotationAnchorSnapshot {
        target_lines: anchor.target_lines,
        before_context: anchor.before_context,
        after_context: anchor.after_context,
    })
}

fn annotation_to_dto(record: AnnotationRecord) -> DiffAnnotation {
    let anchor = anchor_snapshot_from_json(&record.anchor_json);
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

fn vcs_diff_scope(workspace: &WorkspaceRecord, scope: DiffScope) -> VcsDiffScope {
    match scope {
        DiffScope::WorkingTree => VcsDiffScope::WorkingTree,
        DiffScope::AgainstBase | _ => VcsDiffScope::AgainstBase {
            base_ref: workspace.base_ref.clone(),
        },
    }
}

fn validate_line_range(start_line: u32, end_line: u32) -> Result<(), RpcErrorObject> {
    if start_line == 0 {
        return Err(RpcErrorObject::invalid_params(
            "start_line must be >= 1 (1-based line numbers)",
        ));
    }
    if end_line < start_line {
        return Err(RpcErrorObject::invalid_params(format!(
            "end_line ({end_line}) must be >= start_line ({start_line})"
        )));
    }
    let span = end_line - start_line + 1;
    if span > MAX_ANNOTATION_LINE_SPAN {
        return Err(RpcErrorObject::invalid_params(format!(
            "annotation line span ({span}) exceeds maximum of {MAX_ANNOTATION_LINE_SPAN} lines"
        )));
    }
    Ok(())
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

fn validate_repo_relative_path(raw: &str) -> Result<String, RpcErrorObject> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(RpcErrorObject::invalid_params(
            "file_path must not be empty",
        ));
    }
    if raw.contains(['\0', '\n', '\r', '\\']) {
        return Err(RpcErrorObject::invalid_params(
            "file_path must be a POSIX repository-relative path without NUL, newlines, or `\\`",
        ));
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(RpcErrorObject::invalid_params(
            "file_path must be a normalized POSIX repository-relative path without leading or trailing `/`",
        ));
    }
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(RpcErrorObject::invalid_params(format!(
                "file_path `{raw}` must be a normalized relative path without empty, `.`, or `..` segments"
            )));
        }
        if segment == ".git" {
            return Err(RpcErrorObject::invalid_params(
                "file_path must not reference `.git` internals",
            ));
        }
    }
    Ok(raw.to_owned())
}

fn validate_annotation_status_update(
    current: AnnotationStatus,
    next: AnnotationStatus,
    range_changed: bool,
) -> Result<(), RpcErrorObject> {
    if matches!(next, AnnotationStatus::Sent | AnnotationStatus::Detached) && next != current {
        return Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            format!(
                "annotation status `{next}` is managed by the daemon and cannot be set via update"
            ),
        ));
    }

    match (current, next) {
        (a, b) if a == b => Ok(()),
        (
            AnnotationStatus::Open | AnnotationStatus::Sent | AnnotationStatus::Detached,
            AnnotationStatus::Resolved,
        )
        | (AnnotationStatus::Resolved, AnnotationStatus::Open) => Ok(()),
        (AnnotationStatus::Detached, AnnotationStatus::Open) if range_changed => Ok(()),
        _ => Err(RpcErrorObject::from_kind(
            RpcErrorKind::InvalidStateTransition,
            format!("annotation status transition `{current}` -> `{next}` is not permitted"),
        )),
    }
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

async fn read_workspace_text_lines_contained(
    canonical_root: &Path,
    rel_path: &str,
) -> Result<WorkspaceFileContent, RpcErrorObject> {
    let candidate = canonical_root.join(rel_path);
    let canonical_file = match fs::canonicalize(&candidate).await {
        Ok(path) => path,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }
        Err(err) => {
            return Err(RpcErrorObject::internal_error(format!(
                "failed to resolve `{rel_path}`: {err}"
            )));
        }
    };

    if !canonical_file.starts_with(canonical_root) || canonical_file == canonical_root {
        return Err(RpcErrorObject::invalid_params(format!(
            "file_path `{rel_path}` escapes the workspace root"
        )));
    }
    let rel_canonical = canonical_file
        .strip_prefix(canonical_root)
        .expect("canonical_file confirmed to start with canonical_root");
    if rel_canonical
        .components()
        .any(|c| matches!(c, Component::Normal(seg) if seg == ".git"))
    {
        return Err(RpcErrorObject::invalid_params(format!(
            "file_path `{rel_path}` resolves into `.git` internals"
        )));
    }

    // Reject non-regular files (such as FIFOs or directories) BEFORE calling `File::open`, because
    // opening a FIFO without `O_NONBLOCK` can block indefinitely while holding the workspace lock.
    let pre_meta = match fs::metadata(&canonical_file).await {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }
        Err(err) => {
            return Err(RpcErrorObject::internal_error(format!(
                "failed to stat `{rel_path}`: {err}"
            )));
        }
    };
    if !pre_meta.is_file() {
        return Ok(WorkspaceFileContent::MissingOrBinary);
    }
    if pre_meta.len() > MAX_ANNOTATION_FILE_BYTES {
        return Ok(WorkspaceFileContent::TooLarge);
    }

    let file = match fs::File::open(&canonical_file).await {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }
        Err(err) => {
            return Err(RpcErrorObject::internal_error(format!(
                "failed to open `{rel_path}`: {err}"
            )));
        }
    };
    let meta = file.metadata().await.map_err(|err| {
        RpcErrorObject::internal_error(format!("failed to stat `{rel_path}`: {err}"))
    })?;
    if !meta.is_file() {
        return Ok(WorkspaceFileContent::MissingOrBinary);
    }
    if meta.len() > MAX_ANNOTATION_FILE_BYTES {
        return Ok(WorkspaceFileContent::TooLarge);
    }

    // Read strictly bounded via `take(limit + 1)` so concurrent file growth after `metadata()`
    // cannot trigger an unbounded allocation.
    let mut bytes = Vec::new();
    file.take(MAX_ANNOTATION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|err| {
            RpcErrorObject::internal_error(format!("failed to read `{rel_path}`: {err}"))
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ANNOTATION_FILE_BYTES {
        return Ok(WorkspaceFileContent::TooLarge);
    }

    let sniff_len = bytes.len().min(BINARY_SNIFF_BYTES);
    if bytes[..sniff_len].contains(&0) {
        return Ok(WorkspaceFileContent::MissingOrBinary);
    }

    Ok(WorkspaceFileContent::Text(split_text_lines(&bytes)))
}

/// Splits raw file bytes into UTF-8-lossy lines using the exact same newline convention as
/// `harn-vcs` (stripping trailing `\n` and optional `\r`).
fn split_text_lines(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed
        .split(|&byte| byte == b'\n')
        .map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            String::from_utf8_lossy(line).into_owned()
        })
        .collect()
}

fn parse_anchor(raw: &str) -> Option<AnnotationAnchor> {
    serde_json::from_str::<AnnotationAnchor>(raw)
        .ok()
        .filter(|anchor| anchor.v == ANCHOR_SCHEMA_VERSION && !anchor.target_lines.is_empty())
}

/// Returns matching diff entries for `file_path` according to `match_mode`.
///
/// Under [`OldPathMatchMode::BaselineOnly`], only entries whose baseline `old_path` equals
/// `file_path` are returned so a newly recreated file at an older display path cannot shadow the
/// original baseline entry.
fn matching_file_diffs<'a>(
    files: &'a [FileDiff],
    file_path: &str,
    match_mode: OldPathMatchMode,
) -> Vec<&'a FileDiff> {
    match match_mode {
        OldPathMatchMode::BaselineOnly => files
            .iter()
            .filter(|f| f.old_path.as_deref() == Some(file_path))
            .collect(),
        OldPathMatchMode::CreateLookup => {
            let mut seen_indices = HashSet::new();
            let mut matches = Vec::new();
            for (idx, f) in files.iter().enumerate() {
                if f.display_path() == file_path && seen_indices.insert(idx) {
                    matches.push(f);
                }
            }
            for (idx, f) in files.iter().enumerate() {
                if f.old_path.as_deref() == Some(file_path) && seen_indices.insert(idx) {
                    matches.push(f);
                }
            }
            matches
        }
    }
}

/// Extracts an [`AnnotationAnchor`] and authoritative `hunk_fingerprint` for a contiguous
/// deleted-line range `start_line..=end_line` on the old side of `file_diff`, preferring any hunk
/// matching `preferred_fp` when provided.
fn extract_old_side_anchor(
    file_diff: &FileDiff,
    scope: DiffScope,
    start_line: u32,
    end_line: u32,
    preferred_fp: Option<&str>,
) -> Option<(AnnotationAnchor, String)> {
    let expected_len = usize::try_from(end_line - start_line + 1).ok()?;
    let mut fallback = None;

    for hunk in &file_diff.hunks {
        // Collect all lines that belong to the old side (Context + Deleted) in hunk order.
        let old_lines: Vec<&DiffLine> = hunk
            .lines
            .iter()
            .filter(|line| line.old_line.is_some())
            .collect();

        let Some(pos) = old_lines
            .iter()
            .position(|line| line.old_line == Some(start_line))
        else {
            continue;
        };

        let Some(window) = old_lines.get(pos..pos + expected_len) else {
            continue;
        };

        // Every line in an `Old`-side annotation must be a consecutive `Deleted` line.
        let all_deleted_consecutive = window.iter().enumerate().all(|(idx, line)| {
            let expected_no = start_line.saturating_add(u32::try_from(idx).unwrap_or(0));
            line.kind == DiffLineKind::Deleted && line.old_line == Some(expected_no)
        });
        if !all_deleted_consecutive {
            continue;
        }

        let target_lines = window.iter().map(|line| line.content.clone()).collect();
        let before_start = pos.saturating_sub(ANCHOR_CONTEXT_LINES);
        let before_context = old_lines[before_start..pos]
            .iter()
            .map(|line| line.content.clone())
            .collect();
        let after_end = (pos + expected_len + ANCHOR_CONTEXT_LINES).min(old_lines.len());
        let after_context = old_lines[pos + expected_len..after_end]
            .iter()
            .map(|line| line.content.clone())
            .collect();

        let candidate = (
            AnnotationAnchor {
                v: ANCHOR_SCHEMA_VERSION,
                scope,
                target_lines,
                before_context,
                after_context,
            },
            hunk.hunk_fingerprint.clone(),
        );
        if preferred_fp.is_none_or(|wanted| hunk.hunk_fingerprint == wanted) {
            return Some(candidate);
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }

    fallback
}

fn is_trivial_single_line(target_lines: &[String]) -> bool {
    target_lines.len() == 1 && target_lines[0].trim().len() < TRIVIAL_SINGLE_LINE_MIN_BYTES
}

fn score_context_matches(
    before_actual: &[&str],
    after_actual: &[&str],
    anchor: &AnnotationAnchor,
) -> usize {
    let mut score = 0;
    // Align `before_context` from the line immediately preceding the match backwards.
    for (actual, expected) in before_actual
        .iter()
        .rev()
        .zip(anchor.before_context.iter().rev())
    {
        if *actual == expected.as_str() {
            score += 1;
        }
    }
    for (actual, expected) in after_actual.iter().zip(anchor.after_context.iter()) {
        if *actual == expected.as_str() {
            score += 1;
        }
    }
    score
}

fn score_new_side_context(
    lines: &[String],
    idx: usize,
    span: usize,
    anchor: &AnnotationAnchor,
) -> usize {
    let before_start = idx.saturating_sub(anchor.before_context.len());
    let before_slice: Vec<&str> = lines[before_start..idx]
        .iter()
        .map(String::as_str)
        .collect();
    let after_end = (idx + span + anchor.after_context.len()).min(lines.len());
    let after_slice: Vec<&str> = lines[idx + span..after_end]
        .iter()
        .map(String::as_str)
        .collect();
    score_context_matches(&before_slice, &after_slice, anchor)
}

fn reconcile_new_side(
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    file_lines: Option<&[String]>,
) -> ReconcileOutcome {
    let Some(lines) = file_lines else {
        return ReconcileOutcome::Detached;
    };
    let span = anchor.target_lines.len();
    if span == 0 || lines.len() < span {
        return ReconcileOutcome::Detached;
    }

    let max_ctx = anchor.before_context.len() + anchor.after_context.len();
    let trivial_single = is_trivial_single_line(&anchor.target_lines);

    // Fast path: shortcut ONLY when the recorded range matches verbatim AND achieves the maximum
    // possible context score at distance 0 (mathematically unbeatable by any other scan candidate).
    let cur_start_idx = usize::try_from(record.start_line.saturating_sub(1)).unwrap_or(usize::MAX);
    if cur_start_idx.saturating_add(span) <= lines.len()
        && lines[cur_start_idx..cur_start_idx + span] == anchor.target_lines[..]
    {
        let expected_end = record
            .start_line
            .saturating_add(u32::try_from(span - 1).unwrap_or(0));
        if expected_end == record.end_line
            && score_new_side_context(lines, cur_start_idx, span, anchor) == max_ctx
        {
            return ReconcileOutcome::Unchanged;
        }
    }

    let mut best_ctx: Option<usize> = None;
    let mut top_candidates: Vec<(u32, u32)> = Vec::new(); // (distance, 1-based start)
    for idx in 0..=(lines.len() - span) {
        if lines[idx..idx + span] != anchor.target_lines[..] {
            continue;
        }
        let ctx_score = score_new_side_context(lines, idx, span, anchor);
        let cand_start = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let moved = cand_start != record.start_line;
        // Guard trivial single lines (`"}"`, blank lines) from relocating without matching context
        // (even if the original 1-line file had no context) or sticking in place after a rewrite.
        if trivial_single && ctx_score == 0 && (moved || max_ctx > 0) {
            continue;
        }
        // Never relocate a moved target onto an unrelated region whose entire captured context
        // disagrees; detach so batch send rejects instead of attaching to the wrong function.
        if moved && max_ctx > 0 && ctx_score == 0 {
            continue;
        }

        let distance = cand_start.abs_diff(record.start_line);
        match best_ctx {
            None => {
                best_ctx = Some(ctx_score);
                top_candidates.push((distance, cand_start));
            }
            Some(cur_best) if ctx_score > cur_best => {
                best_ctx = Some(ctx_score);
                top_candidates.clear();
                top_candidates.push((distance, cand_start));
            }
            Some(cur_best) if ctx_score == cur_best => {
                top_candidates.push((distance, cand_start));
            }
            Some(_) => {}
        }
    }

    // Only relocate when content and context uniquely identify one target; duplicate shifted
    // blocks with tied context detach so batch sends never attach to the wrong copy.
    let new_start = match top_candidates.as_slice() {
        [] => return ReconcileOutcome::Detached,
        [(_, start)] => *start,
        _ => return ReconcileOutcome::Detached,
    };
    let new_end = new_start.saturating_add(u32::try_from(span - 1).unwrap_or(0));
    if new_start == record.start_line && new_end == record.end_line {
        ReconcileOutcome::Unchanged
    } else {
        ReconcileOutcome::Reanchored {
            start_line: new_start,
            end_line: new_end,
            hunk_fingerprint: record.hunk_fingerprint.clone(),
        }
    }
}

/// Candidate match when reconciling an `Old`-side annotation against diff hunks.
type OldSideCandidate<'a> = (bool, usize, u32, u32, &'a str);

fn match_old_side_hunk<'a>(
    hunk: &'a DiffHunk,
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    trivial_single: bool,
    top_candidates: &mut Vec<OldSideCandidate<'a>>,
) {
    let span = anchor.target_lines.len();
    let old_lines: Vec<&DiffLine> = hunk
        .lines
        .iter()
        .filter(|line| line.old_line.is_some())
        .collect();
    if old_lines.len() < span {
        return;
    }
    let fp_match = hunk.hunk_fingerprint == record.hunk_fingerprint;

    for idx in 0..=(old_lines.len() - span) {
        let window = &old_lines[idx..idx + span];
        let Some(cand_start) = window[0].old_line else {
            continue;
        };
        let matches_deleted = window.iter().enumerate().all(|(offset, line)| {
            let expected_no = cand_start.saturating_add(u32::try_from(offset).unwrap_or(0));
            line.kind == DiffLineKind::Deleted
                && line.old_line == Some(expected_no)
                && line.content == anchor.target_lines[offset]
        });
        if !matches_deleted {
            continue;
        }

        let before_start = idx.saturating_sub(anchor.before_context.len());
        let before_slice: Vec<&str> = old_lines[before_start..idx]
            .iter()
            .map(|l| l.content.as_str())
            .collect();
        let after_end = (idx + span + anchor.after_context.len()).min(old_lines.len());
        let after_slice: Vec<&str> = old_lines[idx + span..after_end]
            .iter()
            .map(|l| l.content.as_str())
            .collect();
        let ctx_score = score_context_matches(&before_slice, &after_slice, anchor);
        let max_ctx = anchor.before_context.len() + anchor.after_context.len();
        let moved = cand_start != record.start_line;
        if trivial_single && !fp_match && ctx_score == 0 && (moved || max_ctx > 0) {
            continue;
        }
        if moved && !fp_match && max_ctx > 0 && ctx_score == 0 {
            continue;
        }

        let distance = cand_start.abs_diff(record.start_line);
        let candidate = (
            fp_match,
            ctx_score,
            distance,
            cand_start,
            hunk.hunk_fingerprint.as_str(),
        );
        match top_candidates.first().copied() {
            None => top_candidates.push(candidate),
            Some((best_fp, best_ctx, _, _, _)) => {
                if (fp_match && !best_fp) || (fp_match == best_fp && ctx_score > best_ctx) {
                    top_candidates.clear();
                    top_candidates.push(candidate);
                } else if fp_match == best_fp && ctx_score == best_ctx {
                    top_candidates.push(candidate);
                }
            }
        }
    }
}

fn reconcile_old_side(
    record: &AnnotationRecord,
    anchor: &AnnotationAnchor,
    diff: &WorkspaceDiff,
) -> ReconcileOutcome {
    let matching = matching_file_diffs(
        &diff.files,
        &record.file_path,
        OldPathMatchMode::BaselineOnly,
    );
    if matching.is_empty() {
        return if diff.is_truncated {
            // File may have been omitted by the aggregate diff file/byte cap; cannot verify.
            ReconcileOutcome::Unverified
        } else {
            ReconcileOutcome::Detached
        };
    }

    let span = anchor.target_lines.len();
    if span == 0 {
        return ReconcileOutcome::Detached;
    }

    let max_ctx = anchor.before_context.len() + anchor.after_context.len();
    let trivial_single = is_trivial_single_line(&anchor.target_lines);
    let mut saw_truncated = false;
    let mut top_candidates: Vec<OldSideCandidate<'_>> = Vec::new();

    for file_diff in matching {
        if file_diff.is_truncated {
            saw_truncated = true;
            continue;
        }
        if file_diff.is_binary {
            continue;
        }
        for hunk in &file_diff.hunks {
            match_old_side_hunk(hunk, record, anchor, trivial_single, &mut top_candidates);
        }
    }

    let winner = match top_candidates.as_slice() {
        [] => None,
        [only] => Some(*only),
        many => {
            // Only keep a tie when a single candidate remains untouched at the exact original line
            // with a matching hunk fingerprint and complete surrounding context.
            let exact: Vec<OldSideCandidate<'_>> = many
                .iter()
                .copied()
                .filter(|(fp_match, ctx_score, dist, _, _)| {
                    *fp_match && *ctx_score == max_ctx && *dist == 0
                })
                .collect();
            (exact.len() == 1).then(|| exact[0])
        }
    };

    let Some((_, _, _, new_start, new_fp)) = winner else {
        return if saw_truncated {
            ReconcileOutcome::Unverified
        } else {
            ReconcileOutcome::Detached
        };
    };
    let new_end = new_start.saturating_add(u32::try_from(span - 1).unwrap_or(0));
    if new_start == record.start_line
        && new_end == record.end_line
        && new_fp == record.hunk_fingerprint
    {
        ReconcileOutcome::Unchanged
    } else {
        ReconcileOutcome::Reanchored {
            start_line: new_start,
            end_line: new_end,
            hunk_fingerprint: new_fp.to_owned(),
        }
    }
}

/// Computes a Markdown backtick code fence guaranteed not to collide with any backtick sequence
/// inside `code` (minimum length 3).
fn dynamic_backtick_fence(code: &str) -> String {
    let mut max_run: usize = 0;
    let mut cur_run: usize = 0;
    for byte in code.bytes() {
        if byte == b'`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn format_line_range_label(start_line: u32, end_line: u32) -> String {
    if start_line == end_line {
        format!("L{start_line}")
    } else {
        format!("L{start_line}-L{end_line}")
    }
}

fn format_diff_note_chip_label(
    file_path: &str,
    side: DiffSide,
    start_line: u32,
    end_line: u32,
) -> String {
    let base = file_path.rsplit('/').next().unwrap_or(file_path);
    let range_label = format_line_range_label(start_line, end_line);
    format!("{base}:{range_label} ({side})")
}

/// Assembles both the canonical plain-text Markdown prompt for the agent driver and the replayable
/// [`PromptContext`] from already-reconciled annotation anchors, enforcing [`MAX_BATCH_PROMPT_BYTES`]
/// incrementally so oversized batches fail before allocating unbounded strings.
fn assemble_batch_submission(
    records: &[AnnotationRecord],
    extra_note: Option<&str>,
) -> Result<(String, PromptContext), RpcErrorObject> {
    let mut sorted: Vec<&AnnotationRecord> = records.iter().collect();
    sorted.sort_by(|a, b| {
        let side_rank = |side: DiffSide| match side {
            DiffSide::Old => 0u8,
            DiffSide::New | _ => 1u8,
        };
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| side_rank(a.side).cmp(&side_rank(b.side)))
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });

    let trimmed_extra = extra_note.map(str::trim).filter(|note| !note.is_empty());
    let mut prompt = String::from("Please address the following diff review annotations:\n");
    if let Some(note) = trimmed_extra {
        if prompt.len().saturating_add(note.len()) > MAX_BATCH_PROMPT_BYTES {
            return Err(RpcErrorObject::invalid_params(format!(
                "annotation batch extra_note exceeds maximum prompt size of {MAX_BATCH_PROMPT_BYTES} bytes"
            )));
        }
        let _ = write!(prompt, "\nAdditional instructions:\n{note}\n");
    }

    let mut attachments = Vec::with_capacity(sorted.len());
    for (idx, rec) in sorted.iter().enumerate() {
        let range_label = format_line_range_label(rec.start_line, rec.end_line);
        let heading = match rec.side {
            DiffSide::Old => format!(
                "### {}. `{}` (deleted old {range_label})",
                idx + 1,
                rec.file_path
            ),
            DiffSide::New | _ => format!("### {}. `{}` ({range_label})", idx + 1, rec.file_path),
        };
        let _ = write!(prompt, "\n{heading}\n");

        // Use the verified anchor snapshot directly rather than re-reading disk, guaranteeing the
        // rendered excerpt matches the exact code verified during pre-send reconciliation.
        let parsed_anchor = parse_anchor(&rec.anchor_json);
        let excerpt_lines = parsed_anchor
            .as_ref()
            .map(|a| a.target_lines.as_slice())
            .unwrap_or_default();
        if !excerpt_lines.is_empty() {
            let excerpt_body = match rec.side {
                DiffSide::Old => excerpt_lines
                    .iter()
                    .map(|line| format!("-{line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                DiffSide::New | _ => excerpt_lines.join("\n"),
            };
            let fence = dynamic_backtick_fence(&excerpt_body);
            let lang = if rec.side == DiffSide::Old {
                "diff"
            } else {
                ""
            };
            let _ = write!(prompt, "{fence}{lang}\n{excerpt_body}\n{fence}\n");
        }

        let trimmed_body = rec.body_md.trim();
        let _ = write!(prompt, "\n{trimmed_body}\n");
        if prompt.len() > MAX_BATCH_PROMPT_BYTES {
            return Err(RpcErrorObject::invalid_params(format!(
                "assembled annotation batch prompt exceeds maximum of {MAX_BATCH_PROMPT_BYTES} bytes"
            )));
        }

        attachments.push(PromptAttachment {
            id: format!("ann:{}", rec.id),
            kind: PromptAttachmentKind::DiffNote,
            label: format_diff_note_chip_label(
                &rec.file_path,
                rec.side,
                rec.start_line,
                rec.end_line,
            ),
            payload: trimmed_body.to_owned(),
            file_path: Some(rec.file_path.clone()),
            source_thread_id: None,
            source_turn_id: None,
            diff_note: Some(DiffNoteAttachmentRef {
                annotation_id: rec.id.clone(),
                scope: rec.scope,
                side: rec.side,
                start_line: rec.start_line,
                end_line: rec.end_line,
                hunk_fingerprint: rec.hunk_fingerprint.clone(),
                origin: DiffNoteAttachmentOrigin::Batch,
                anchor: parsed_anchor.map(|a| AnnotationAnchorSnapshot {
                    target_lines: a.target_lines,
                    before_context: a.before_context,
                    after_context: a.after_context,
                }),
            }),
        });
    }

    let context = PromptContext {
        body_text: trimmed_extra.unwrap_or_default().to_owned(),
        attachments,
    };

    Ok((prompt, context))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_new_record(start_line: u32, end_line: u32) -> AnnotationRecord {
        AnnotationRecord {
            id: AnnotationId::try_new("ann_1").unwrap(),
            workspace_id: harn_protocol::WorkspaceId::try_new("ws_1").unwrap(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line,
            end_line,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: String::new(),
            body_md: "note".to_owned(),
            status: AnnotationStatus::Open,
            sent_thread_id: None,
            sent_turn_id: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn dynamic_backtick_fence_scales_beyond_nested_fences() {
        assert_eq!(dynamic_backtick_fence("let x = 1;"), "```");
        assert_eq!(dynamic_backtick_fence("inline `code`"), "```");
        assert_eq!(dynamic_backtick_fence("```rust\nfn f() {}\n```"), "````");
        assert_eq!(dynamic_backtick_fence("````md\n```"), "`````");
    }

    #[test]
    fn repo_relative_path_validation_rejects_traversal_aliases_and_git_internals() {
        assert_eq!(
            validate_repo_relative_path("src/diff/mod.rs").unwrap(),
            "src/diff/mod.rs"
        );
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../secret.txt",
            "src/../../secret.txt",
            "./src/lib.rs",
            "src/./lib.rs",
            "src//lib.rs",
            "src/lib.rs/",
            ".git/config",
            "sub/.git/HEAD",
            "dir\\file.rs",
            "bad\nname.rs",
            "bad\0name.rs",
        ] {
            assert!(
                validate_repo_relative_path(bad).is_err(),
                "expected invalid path for {bad:?}"
            );
        }
    }

    #[test]
    fn new_side_reconcile_guards_trivial_single_line_including_contextless_file() {
        let rec = sample_new_record(3, 3);
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["}".to_owned()],
            before_context: vec!["    return foo();".to_owned()],
            after_context: vec!["fn bar() {".to_owned()],
        };
        // Original `foo` block was deleted; only an unrelated closing brace remains.
        let file_lines = vec![
            "fn unrelated() {".to_owned(),
            "    other();".to_owned(),
            "    still_other();".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, Some(&file_lines)),
            ReconcileOutcome::Detached
        ));

        // When the surrounding context also moved together, trivial line re-anchors accurately.
        let shifted_lines = vec![
            "// header".to_owned(),
            "// header 2".to_owned(),
            "fn foo() {".to_owned(),
            "    return foo();".to_owned(),
            "}".to_owned(),
            "fn bar() {".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, Some(&shifted_lines)),
            ReconcileOutcome::Reanchored {
                start_line: 5,
                end_line: 5,
                ..
            }
        ));

        // Contextless 1-line trivial file must NOT relocate to an unrelated brace later in the file,
        // while staying anchored if untouched at line 1.
        let one_line_rec = sample_new_record(1, 1);
        let contextless = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["}".to_owned()],
            before_context: Vec::new(),
            after_context: Vec::new(),
        };
        assert!(matches!(
            reconcile_new_side(&one_line_rec, &contextless, Some(&["}".to_owned()])),
            ReconcileOutcome::Unchanged
        ));
        assert!(matches!(
            reconcile_new_side(
                &one_line_rec,
                &contextless,
                Some(&["fn f() {".to_owned(), "}".to_owned()])
            ),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_prefers_shifted_context_match_over_duplicate_at_old_line() {
        let rec = sample_new_record(2, 2);
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["    return Ok(());".to_owned()],
            before_context: vec!["    finalize_foo();".to_owned()],
            after_context: vec!["}".to_owned()],
        };
        // A new function inserted at the top places a duplicate `return Ok(());` at line 2, while
        // the original `finalize_foo()` block shifted down to line 5.
        let lines = vec![
            "    init_bar();".to_owned(),
            "    return Ok(());".to_owned(),
            "    // separator".to_owned(),
            "    finalize_foo();".to_owned(),
            "    return Ok(());".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, Some(&lines)),
            ReconcileOutcome::Reanchored {
                start_line: 5,
                end_line: 5,
                ..
            }
        ));
    }

    #[test]
    fn old_side_reconcile_keeps_exact_position_one_line_trivial_deletion_when_replacement_changes()
    {
        let mut rec = sample_new_record(1, 1);
        rec.file_path = "flag.txt".to_owned();
        rec.side = DiffSide::Old;
        rec.hunk_fingerprint = "v1:old_fp".to_owned();
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["true".to_owned()],
            before_context: Vec::new(),
            after_context: Vec::new(),
        };

        // Replacement text changed ("false" -> "maybe"), changing hunk_fingerprint, while deleted
        // line 1 ("true") remains at exact baseline coordinate 1 with zero surrounding context.
        let diff_same_pos = WorkspaceDiff {
            files: vec![FileDiff {
                old_path: Some("flag.txt".to_owned()),
                new_path: Some("flag.txt".to_owned()),
                status: harn_protocol::DiffFileStatus::Modified,
                is_binary: false,
                is_truncated: false,
                additions: 1,
                deletions: 1,
                hunks: vec![DiffHunk {
                    old_start: 1,
                    old_count: 1,
                    new_start: 1,
                    new_count: 1,
                    header: "@@ -1 +1 @@".to_owned(),
                    hunk_fingerprint: "v1:new_fp".to_owned(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Deleted,
                            old_line: Some(1),
                            new_line: None,
                            content: "true".to_owned(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(1),
                            content: "maybe".to_owned(),
                        },
                    ],
                }],
            }],
            total_additions: 1,
            total_deletions: 1,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &diff_same_pos),
            ReconcileOutcome::Reanchored {
                start_line: 1,
                end_line: 1,
                ref hunk_fingerprint,
            } if hunk_fingerprint == "v1:new_fp"
        ));

        // If the trivial single line moved to another coordinate with a different fingerprint and
        // no matching context, it MUST still detach instead of jumping blindly.
        let mut diff_moved = diff_same_pos;
        diff_moved.files[0].hunks[0].old_start = 5;
        diff_moved.files[0].hunks[0].lines[0].old_line = Some(5);
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &diff_moved),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_detaches_when_shifted_duplicate_is_ambiguous() {
        let rec = sample_new_record(2, 2);
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["    process_item(value);".to_owned()],
            before_context: vec!["fn handle(value: u32) {".to_owned()],
            after_context: vec!["}".to_owned()],
        };
        // Header inserted above + identical duplicate block means two shifted candidates tie on context.
        let ambiguous_lines = vec![
            "// inserted header".to_owned(),
            "// inserted header 2".to_owned(),
            "fn handle(value: u32) {".to_owned(),
            "    process_item(value);".to_owned(),
            "}".to_owned(),
            "fn handle(value: u32) {".to_owned(),
            "    process_item(value);".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, Some(&ambiguous_lines)),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn new_side_reconcile_detaches_rewritten_target_copied_into_unrelated_function() {
        let rec = sample_new_record(3, 3);
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["    return validate_token(req);".to_owned()],
            before_context: vec![
                "fn alpha(req: &Req) -> bool {".to_owned(),
                "    audit_a(req);".to_owned(),
            ],
            after_context: vec!["}".to_owned(), "// end alpha".to_owned()],
        };
        // L3 in alpha is rewritten, while an unrelated function at L8 happens to have the same line
        // with zero matching surrounding context lines.
        let rewritten_lines = vec![
            "fn alpha(req: &Req) -> bool {".to_owned(),
            "    audit_a(req);".to_owned(),
            "    return fast_allow(req);".to_owned(),
            "}".to_owned(),
            "// end alpha".to_owned(),
            "fn beta(req: &Req) -> bool {".to_owned(),
            "    audit_b(req);".to_owned(),
            "    return validate_token(req);".to_owned(),
            "    // beta tail".to_owned(),
            "}".to_owned(),
        ];
        assert!(matches!(
            reconcile_new_side(&rec, &anchor, Some(&rewritten_lines)),
            ReconcileOutcome::Detached
        ));
    }

    #[test]
    fn old_side_reconcile_detaches_tied_deletions_without_matching_fp_and_full_context() {
        let mut rec = sample_new_record(3, 3);
        rec.file_path = "src.rs".to_owned();
        rec.side = DiffSide::Old;
        rec.hunk_fingerprint = "v1:saved_fp".to_owned();
        let anchor = AnnotationAnchor {
            v: 1,
            scope: DiffScope::WorkingTree,
            target_lines: vec!["    legacy_check();".to_owned()],
            before_context: vec!["fn check() {".to_owned(), "    prep();".to_owned()],
            after_context: vec!["    finish();".to_owned(), "}".to_owned()],
        };

        let make_hunk = |old_start: u32, fp: &str, trailing: &str| DiffHunk {
            header: format!("@@ -{old_start},5 +{old_start},4 @@"),
            old_start,
            old_count: 5,
            new_start: old_start,
            new_count: 4,
            hunk_fingerprint: fp.to_owned(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start),
                    new_line: Some(old_start),
                    content: "fn check() {".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 1),
                    new_line: Some(old_start + 1),
                    content: "    prep();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(old_start + 2),
                    new_line: None,
                    content: "    legacy_check();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 3),
                    new_line: Some(old_start + 2),
                    content: "    finish();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_start + 4),
                    new_line: Some(old_start + 3),
                    content: trailing.to_owned(),
                },
            ],
        };

        // Both deletions at L3 (dist == 0) and L13 match 3/4 context lines and neither matches the
        // saved fingerprint -> tie MUST detach instead of trusting line number alone.
        let tied_diff = WorkspaceDiff {
            files: vec![FileDiff {
                status: harn_protocol::DiffFileStatus::Modified,
                old_path: Some("src.rs".to_owned()),
                new_path: Some("src.rs".to_owned()),
                additions: 0,
                deletions: 2,
                is_binary: false,
                is_truncated: false,
                hunks: vec![
                    make_hunk(1, "v1:other_fp_a", "// altered tail a"),
                    make_hunk(11, "v1:other_fp_b", "// altered tail b"),
                ],
            }],
            total_additions: 0,
            total_deletions: 2,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &tied_diff),
            ReconcileOutcome::Detached
        ));

        // When the exact-position candidate still has a matching fingerprint and complete context,
        // it uniquely wins over a later duplicate deletion.
        let untouched_exact_diff = WorkspaceDiff {
            files: vec![FileDiff {
                status: harn_protocol::DiffFileStatus::Modified,
                old_path: Some("src.rs".to_owned()),
                new_path: Some("src.rs".to_owned()),
                additions: 0,
                deletions: 2,
                is_binary: false,
                is_truncated: false,
                hunks: vec![
                    make_hunk(1, "v1:saved_fp", "}"),
                    make_hunk(11, "v1:saved_fp", "}"),
                ],
            }],
            total_additions: 0,
            total_deletions: 2,
            is_truncated: false,
        };
        assert!(matches!(
            reconcile_old_side(&rec, &anchor, &untouched_exact_diff),
            ReconcileOutcome::Unchanged
        ));
    }
}
