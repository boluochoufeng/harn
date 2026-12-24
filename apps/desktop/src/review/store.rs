//! Pure-Rust review state machine for scoped diff caches, watermarks, drafts, and request plans.

use std::collections::{HashMap, HashSet};

use harn_protocol::{
    AnnotationId, AnnotationReconcileMode, AnnotationStatus, DiffAnnotation, DiffDetail, DiffScope,
    PendingAnnotationBatch, WorkspaceDiffResult, WorkspaceId,
};

use super::model::{
    DiffDocument, DiffFileKey, DiffRevision, ResolvedAnnotationAnchor, is_writable_anchor_valid,
};
use super::target::{DiffLineTarget, TargetResolution, resolve_diff_target};

/// Opaque connection/session token supplied by the workbench RPC coordinator so `review` stays
/// decoupled from `daemon` connection types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct ReviewContextToken(u64);

impl ReviewContextToken {
    /// Returns the next monotonic context token after a reconnect or resync boundary.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Monotonic sequence number assigned to each diff or annotation RPC request and invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct RequestSeq(u64);

impl RequestSeq {
    /// Advances the request sequence monotonically.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Monotonic identifier for a user-initiated navigation or open intent, guarding `A -> B -> A`
/// stale-response resurrection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct NavIntentId(u64);

impl NavIntentId {
    /// Advances the navigation intent identifier monotonically.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Stable identifier assigned to each inline new-note draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DraftId(u64);

impl DraftId {
    /// Returns the raw numeric identifier for stable GPUI card keys.
    #[must_use]
    pub(crate) const fn value(self) -> u64 {
        self.0
    }
}

/// Monotonic version bumped on every user keystroke in an edit draft so late save responses only
/// clear the exact version that was submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct EditVersion(u64);

impl EditVersion {
    /// Advances the edit draft version monotonically.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Monotonic generation assigned to each confirmed batch submission so late responses only clear
/// the matching `extra_note`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct SubmitGen(u64);

impl SubmitGen {
    /// Advances the submission generation monotonically.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Explicit reason for opening or refreshing the Diff inspector, enforcing the read-only
/// navigation contract (zero `annotation.list` side effects on historical jumps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenIntent {
    /// User explicitly entered annotation review or clicked Refresh / Reconcile.
    Review,
    /// User jumped from historical edits, a `DiffNote` attachment, `Locate`, or target scope switch.
    ReadOnlyNavigate,
}

/// Whether the workspace has already run an explicit `Live` reconciliation in this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiveReconcileState {
    /// Workspace has not yet executed an explicit `Live` pass.
    Pending,
    /// Workspace already ran an explicit `Live` pass in the active session.
    Reconciled,
}

/// Whether the Diff inspector panel is currently visible to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelExposure {
    /// Inspector panel is open and showing file hunks.
    Visible,
    /// Inspector panel is closed; summary-only updates suffice.
    Hidden,
}

/// Synchronization state reported by the daemon projection layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncState {
    /// Connection is synchronized and safe for targeting and writes.
    Synced,
    /// Connection is disconnected or resyncing; cached snapshots must never be targeted.
    Unsynced,
}

/// Desired collapse transition for a file entry inside a `(WorkspaceId, DiffScope)` context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollapseAction {
    /// Mark the file collapsed to its header.
    Collapse,
    /// Mark the file expanded to show its hunks.
    Expand,
}

/// Planned RPC calls produced by the single review request planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RequestPlan {
    /// Diff detail to fetch, if any.
    pub(crate) diff: Option<DiffDetail>,
    /// Annotation reconciliation mode to fetch, if any.
    pub(crate) annotations: Option<AnnotationReconcileMode>,
}

/// Computes the exact RPC plan for opening the Diff panel under `intent`.
#[must_use]
pub(crate) const fn plan_open(
    intent: OpenIntent,
    reconcile_state: LiveReconcileState,
) -> RequestPlan {
    let annotations = match (intent, reconcile_state) {
        (OpenIntent::ReadOnlyNavigate, _) => None,
        (OpenIntent::Review, LiveReconcileState::Pending) => Some(AnnotationReconcileMode::Live),
        (OpenIntent::Review, LiveReconcileState::Reconciled) => Some(AnnotationReconcileMode::Skip),
    };
    RequestPlan {
        diff: Some(DiffDetail::Full),
        annotations,
    }
}

/// Computes the exact RPC plan for background refreshes (turn completion, sibling edits, window
/// activation). Background refreshes never auto-upgrade to `Live`.
#[must_use]
pub(crate) const fn plan_background_refresh(exposure: PanelExposure) -> RequestPlan {
    let diff = Some(match exposure {
        PanelExposure::Visible => DiffDetail::Full,
        PanelExposure::Hidden => DiffDetail::Summary,
    });
    RequestPlan {
        diff,
        annotations: Some(AnnotationReconcileMode::Skip),
    }
}

/// Computes the exact RPC plan for recovering after `-32012 AnnotationDetached`: always `Full + Skip`
/// so unselected `Open` notes are not mutatively reconciled as a side effect.
#[must_use]
pub(crate) const fn plan_detached_recovery() -> RequestPlan {
    plan_background_refresh(PanelExposure::Visible)
}

/// Cached diff snapshot for one `(WorkspaceId, DiffScope)` pair.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScopedDiffCache {
    /// Loaded structured document, if present.
    pub(crate) document: Option<DiffDocument>,
    /// Detail level of `document` (`Summary` never overwrites `Full`).
    pub(crate) detail: Option<DiffDetail>,
    /// Sequence number of the latest accepted diff response.
    pub(crate) latest_fetch_seq: RequestSeq,
    /// Latest fetch error message, if any.
    pub(crate) error: Option<String>,
    /// Sequence watermark at which this scope was invalidated; cleared only by a response `>=` it.
    pub(crate) dirty_since_seq: Option<RequestSeq>,
}

impl ScopedDiffCache {
    /// Returns `true` while an invalidation watermark still awaits a newer diff response.
    #[must_use]
    #[cfg(test)]
    pub(crate) const fn is_dirty(&self) -> bool {
        self.dirty_since_seq.is_some()
    }
}

/// Per-`(WorkspaceId, DiffScope)` inline new-note draft that survives scope switches and panel hides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewNoteDraft {
    /// Stable draft identifier used to key the GPUI editor pool.
    pub(crate) id: DraftId,
    /// Scope in which this draft was anchored.
    pub(crate) scope: DiffScope,
    /// Captured anchor snapshot at creation time.
    pub(crate) anchor: ResolvedAnnotationAnchor,
    /// Current unsaved Markdown comment body.
    pub(crate) body_md: String,
    /// True when the latest diff refresh invalidated the captured anchor while keeping draft text.
    pub(crate) stale: bool,
    /// Latest save failure message, if any.
    pub(crate) error: Option<String>,
    /// True while `annotation.create` is in flight for this draft.
    pub(crate) submitting: bool,
}

/// Lifecycle state of an in-progress edit draft on an existing `Open` annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditDraftState {
    /// User is actively editing the note body.
    Editing,
    /// `annotation.update` is in flight for `submitted_version`.
    Saving {
        /// Draft version sent to the server.
        submitted_version: EditVersion,
    },
    /// Remote state changed to non-`Open` or was deleted while local unsaved text existed.
    ConflictRecovery {
        /// Authoritative remote status (`None` if deleted remotely).
        remote_status: Option<AnnotationStatus>,
        /// Latest remote body text for comparison, if the note still exists.
        remote_body: Option<String>,
    },
}

/// Per-`(WorkspaceId, AnnotationId)` edit draft preserving unsaved text across refreshes and remote
/// concurrent status transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EditNoteDraft {
    /// Retains the anchor for recovery even if a remote delete removes the note.
    pub(crate) original: DiffAnnotation,
    /// Target annotation identifier.
    pub(crate) annotation_id: AnnotationId,
    /// Business revision observed when editing started (sent as `expected_revision`).
    pub(crate) original_revision: u64,
    /// Local unsaved Markdown text.
    pub(crate) body_md: String,
    /// Monotonic local edit version.
    pub(crate) edit_version: EditVersion,
    /// Current draft lifecycle state.
    pub(crate) state: EditDraftState,
    /// Latest save error message, if any.
    pub(crate) error: Option<String>,
}

/// Per-workspace annotation store with strict fetch/mutation watermarks and write-queue tracking.
#[derive(Debug, Clone, Default)]
pub(crate) struct WorkspaceAnnotationCache {
    /// Authoritative workspace annotations across all scopes and statuses.
    pub(crate) annotations: Vec<DiffAnnotation>,
    /// Authoritative pending/uncertain batch deliveries from the same read snapshot.
    pub(crate) pending_batches: Vec<PendingAnnotationBatch>,
    /// Sequence of the latest accepted `annotation.list` response.
    pub(crate) latest_fetch_seq: RequestSeq,
    /// Watermark bumped on every committed mutation or completed side-effecting write/`Live`.
    pub(crate) latest_mut_commit_seq: RequestSeq,
    /// Number of serialized workspace writes (including `Live` and `send_batch`) currently active.
    pub(crate) in_flight_writes: usize,
    /// True when an interrupted or failed write/`Live` requires a compensating `Skip` read.
    pub(crate) needs_compensating_skip: bool,
    /// Whether this workspace has already run an explicit `Live` reconciliation in the current session.
    pub(crate) live_reconciled: bool,
    /// Latest annotation error message, if any.
    pub(crate) error: Option<String>,
}

/// Pure review domain store coordinating diff caches, annotation watermarks, dual-scope drafts,
/// edit conflict recovery, and per-scope collapse sets.
#[derive(Debug, Default)]
pub(crate) struct ReviewStore {
    context_token: ReviewContextToken,
    synced: bool,
    next_seq: RequestSeq,
    next_nav_intent: NavIntentId,
    next_draft_id: u64,
    next_doc_revision: DiffRevision,
    diffs: HashMap<(WorkspaceId, DiffScope), ScopedDiffCache>,
    annotations: HashMap<WorkspaceId, WorkspaceAnnotationCache>,
    collapsed_keys: HashMap<(WorkspaceId, DiffScope), HashSet<DiffFileKey>>,
    new_drafts: HashMap<(WorkspaceId, DiffScope), NewNoteDraft>,
    edit_drafts: HashMap<(WorkspaceId, AnnotationId), EditNoteDraft>,
}

impl ReviewStore {
    /// Creates an empty pure review store in the disconnected state until `set_synced` commits.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            next_doc_revision: DiffRevision::initial(),
            ..Self::default()
        }
    }

    /// Returns the current connection/session context token.
    #[must_use]
    pub(crate) const fn context_token(&self) -> ReviewContextToken {
        self.context_token
    }

    /// Returns whether the store currently treats the daemon connection as synchronized.
    #[must_use]
    pub(crate) const fn is_synced(&self) -> bool {
        self.synced
    }

    /// Allocates the next monotonic RPC request sequence number.
    pub(crate) fn allocate_request_seq(&mut self) -> RequestSeq {
        self.next_seq = self.next_seq.next();
        self.next_seq
    }

    /// Allocates the next monotonic navigation intent identifier.
    pub(crate) fn allocate_nav_intent(&mut self) -> NavIntentId {
        self.next_nav_intent = self.next_nav_intent.next();
        self.next_nav_intent
    }

    /// Transitions synchronization state (covering disconnect and same-connection `Resyncing`).
    ///
    /// Entering `Unsynced` advances the context token so all in-flight RPC responses are dropped.
    /// Entering `Synced` clears cached diff documents so stale lines can never flash on reconnect.
    pub(crate) fn set_synced(&mut self, state: SyncState) {
        let next_synced = matches!(state, SyncState::Synced);
        if self.synced == next_synced {
            return;
        }
        self.synced = next_synced;
        self.context_token = self.context_token.next();
        if next_synced {
            let dirty_seq = self.allocate_request_seq();
            for cache in self.diffs.values_mut() {
                cache.document = None;
                cache.detail = None;
                cache.error = None;
                cache.dirty_since_seq = Some(dirty_seq);
            }
            for ann in self.annotations.values_mut() {
                ann.live_reconciled = false;
                // A projection reset does not cancel a session-scoped write.
                ann.needs_compensating_skip = false;
            }
        }
    }

    /// Resets transient caches and advances the context token when a new committed projection
    /// replaces the catalog without an intervening disconnected frame.
    pub(crate) fn reset_for_projection(&mut self) {
        self.context_token = self.context_token.next();
        let dirty_seq = self.allocate_request_seq();
        for cache in self.diffs.values_mut() {
            cache.document = None;
            cache.detail = None;
            cache.error = None;
            cache.dirty_since_seq = Some(dirty_seq);
        }
        for ann in self.annotations.values_mut() {
            ann.live_reconciled = false;
            ann.needs_compensating_skip = false;
        }
    }

    /// Returns the number of cached `Open` review annotations for `workspace_id`.
    #[must_use]
    pub(crate) fn open_annotation_count(&self, workspace_id: &WorkspaceId) -> usize {
        self.annotations.get(workspace_id).map_or(0, |cache| {
            cache
                .annotations
                .iter()
                .filter(|ann| ann.status == AnnotationStatus::Open)
                .count()
        })
    }

    /// Marks every cached scope of `workspace_id` dirty with a fresh invalidation watermark so any
    /// in-flight diff response initiated earlier cannot erase the refresh requirement.
    pub(crate) fn mark_workspace_dirty(&mut self, workspace_id: &WorkspaceId) -> RequestSeq {
        let dirty_seq = self.allocate_request_seq();
        for scope in [DiffScope::WorkingTree, DiffScope::AgainstBase] {
            self.diffs
                .entry((workspace_id.clone(), scope))
                .or_default()
                .dirty_since_seq = Some(dirty_seq);
        }
        dirty_seq
    }

    /// Returns the authoritative Working-tree diff cache used for `@` mentions, `StageHeader`, and
    /// `NewThreadCanvas`, completely isolated from `AgainstBase` inspector loads.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn working_tree_diff(&self, workspace_id: &WorkspaceId) -> Option<&ScopedDiffCache> {
        self.diffs
            .get(&(workspace_id.clone(), DiffScope::WorkingTree))
    }

    /// Returns the cached diff entry for `(workspace_id, scope)`.
    #[must_use]
    pub(crate) fn diff_cache(
        &self,
        workspace_id: &WorkspaceId,
        scope: DiffScope,
    ) -> Option<&ScopedDiffCache> {
        self.diffs.get(&(workspace_id.clone(), scope))
    }

    /// Applies a `workspace.diff` response if its context token and sequence are still fresh.
    ///
    /// Guarantees:
    /// - `Summary` responses never downgrade an already-loaded `Full` document (even when dirty).
    /// - Responses issued before `dirty_since_seq` never clear the outstanding dirty watermark.
    /// - `AgainstBase` responses never overwrite `WorkingTree` discovery state.
    /// - Revalidates any open [`NewNoteDraft`] against full writable-anchor rules.
    pub(crate) fn apply_diff_response(
        &mut self,
        token: ReviewContextToken,
        seq: RequestSeq,
        detail: DiffDetail,
        result: &WorkspaceDiffResult,
    ) -> bool {
        if token != self.context_token || !self.synced {
            return false;
        }
        let key = (result.workspace_id.clone(), result.scope);
        let entry = self.diffs.entry(key.clone()).or_default();
        if seq < entry.latest_fetch_seq {
            return false;
        }
        // Never downgrade a loaded `Full` diff to `Summary` (even if `dirty`), preventing empty
        // hunks from replacing rendered file content while a fresh `Full` is pending.
        if detail == DiffDetail::Summary && entry.detail == Some(DiffDetail::Full) {
            return false;
        }

        self.next_doc_revision = self.next_doc_revision.next();
        let doc = DiffDocument::from_workspace_diff(self.next_doc_revision, result);
        entry.latest_fetch_seq = seq;
        entry.detail = Some(detail);
        entry.error = None;
        // Preserve `dirty_since_seq` if this response predates a newer invalidation.
        if entry.dirty_since_seq.is_some_and(|dirty| seq >= dirty) {
            entry.dirty_since_seq = None;
        }
        entry.document = Some(doc);

        if detail == DiffDetail::Full {
            self.recheck_new_draft_staleness(&key.0, key.1);
        }
        true
    }

    /// Records the start of a serialized workspace annotation write (CRUD, `send_batch`, or `Live`).
    pub(crate) fn begin_annotation_write(&mut self, workspace_id: &WorkspaceId) {
        self.annotations
            .entry(workspace_id.clone())
            .or_default()
            .in_flight_writes += 1;
    }

    /// Completes a failed or aborted serialized write/`Live` that may have partially persisted
    /// changes, advancing the mutation watermark and requesting a compensating `Skip` read.
    pub(crate) fn finish_annotation_write_failed(
        &mut self,
        workspace_id: &WorkspaceId,
    ) -> RequestSeq {
        let watermark = self.allocate_request_seq();
        let entry = self.annotations.entry(workspace_id.clone()).or_default();
        entry.in_flight_writes = entry.in_flight_writes.saturating_sub(1);
        entry.latest_mut_commit_seq = entry.latest_mut_commit_seq.max(watermark);
        entry.needs_compensating_skip = true;
        watermark
    }

    /// Applies an authoritative `annotation.list(Live)` completion, advancing both fetch and
    /// mutation watermarks so overlapping lockless `Skip` reads can never suppress it.
    pub(crate) fn commit_live_reconciliation(
        &mut self,
        token: ReviewContextToken,
        workspace_id: &WorkspaceId,
        annotations: Vec<DiffAnnotation>,
        pending_batches: Vec<PendingAnnotationBatch>,
    ) -> bool {
        if token != self.context_token || !self.synced {
            return false;
        }
        let watermark = self.allocate_request_seq();
        let entry = self.annotations.entry(workspace_id.clone()).or_default();
        entry.in_flight_writes = entry.in_flight_writes.saturating_sub(1);
        entry.latest_mut_commit_seq = entry.latest_mut_commit_seq.max(watermark);
        entry.latest_fetch_seq = entry.latest_fetch_seq.max(watermark);
        entry.annotations = annotations;
        entry.pending_batches = pending_batches;
        entry.error = None;
        entry.live_reconciled = true;
        if entry.in_flight_writes == 0 {
            entry.needs_compensating_skip = false;
        }
        self.reconcile_edit_drafts_against_authoritative(workspace_id);
        true
    }

    /// Applies a lockless `annotation.list(Skip)` response if no write/`Live` is in flight and its
    /// sequence is newer than both `latest_fetch_seq` and `latest_mut_commit_seq`.
    pub(crate) fn apply_annotation_list_skip(
        &mut self,
        token: ReviewContextToken,
        workspace_id: &WorkspaceId,
        seq: RequestSeq,
        annotations: Vec<DiffAnnotation>,
        pending_batches: Vec<PendingAnnotationBatch>,
    ) -> bool {
        if token != self.context_token || !self.synced {
            return false;
        }
        let entry = self.annotations.entry(workspace_id.clone()).or_default();
        // Discard `Skip` responses overlapping an active write or `Live` reconciliation because
        // `Skip` bypasses the daemon's workspace annotation lock and can observe pre-commit state.
        if entry.in_flight_writes > 0 {
            return false;
        }
        if seq < entry.latest_fetch_seq || seq < entry.latest_mut_commit_seq {
            return false;
        }
        entry.latest_fetch_seq = seq;
        entry.annotations = annotations;
        entry.pending_batches = pending_batches;
        entry.error = None;
        entry.needs_compensating_skip = false;
        self.reconcile_edit_drafts_against_authoritative(workspace_id);
        true
    }

    /// Completes a successful annotation write (`create`, `update`, `send_batch`, `settle_batch`),
    /// merging authoritative returned records and advancing the mutation watermark.
    pub(crate) fn commit_authoritative_annotations(
        &mut self,
        workspace_id: &WorkspaceId,
        updated: Vec<DiffAnnotation>,
    ) -> RequestSeq {
        let watermark = self.allocate_request_seq();
        let entry = self.annotations.entry(workspace_id.clone()).or_default();
        entry.in_flight_writes = entry.in_flight_writes.saturating_sub(1);
        entry.latest_mut_commit_seq = entry.latest_mut_commit_seq.max(watermark);
        for ann in updated {
            if let Some(slot) = entry.annotations.iter_mut().find(|a| a.id == ann.id) {
                *slot = ann;
            } else {
                entry.annotations.push(ann);
            }
        }
        self.reconcile_edit_drafts_against_authoritative(workspace_id);
        watermark
    }

    /// Returns the workspace annotation cache, if initialized.
    #[must_use]
    pub(crate) fn annotation_cache(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Option<&WorkspaceAnnotationCache> {
        self.annotations.get(workspace_id)
    }

    /// Opens or replaces the inline new-note draft scoped to `(workspace_id, scope)`.
    pub(crate) fn start_new_draft(
        &mut self,
        workspace_id: WorkspaceId,
        scope: DiffScope,
        anchor: ResolvedAnnotationAnchor,
    ) -> &NewNoteDraft {
        self.next_draft_id = self.next_draft_id.saturating_add(1);
        let draft = NewNoteDraft {
            id: DraftId(self.next_draft_id),
            scope,
            anchor,
            body_md: String::new(),
            stale: false,
            error: None,
            submitting: false,
        };
        let key = (workspace_id, scope);
        self.new_drafts.insert(key.clone(), draft);
        self.new_drafts
            .get(&key)
            .expect("inserted new-note draft must exist")
    }

    /// Updates the unsaved text body of the new-note draft for `(workspace_id, scope)`.
    pub(crate) fn update_new_draft_body(
        &mut self,
        workspace_id: &WorkspaceId,
        scope: DiffScope,
        body_md: String,
    ) -> bool {
        let Some(draft) = self.new_drafts.get_mut(&(workspace_id.clone(), scope)) else {
            return false;
        };
        draft.body_md = body_md;
        true
    }

    /// Returns the inline new-note draft for `(workspace_id, scope)`, if any.
    #[must_use]
    pub(crate) fn new_draft(
        &self,
        workspace_id: &WorkspaceId,
        scope: DiffScope,
    ) -> Option<&NewNoteDraft> {
        self.new_drafts.get(&(workspace_id.clone(), scope))
    }

    /// Starts an edit draft pinned to `annotation.revision` for optimistic concurrency.
    pub(crate) fn start_edit_draft(&mut self, annotation: &DiffAnnotation) -> &EditNoteDraft {
        let key = (annotation.workspace_id.clone(), annotation.id.clone());
        let draft = EditNoteDraft {
            original: annotation.clone(),
            annotation_id: annotation.id.clone(),
            original_revision: annotation.revision,
            body_md: annotation.body_md.clone(),
            edit_version: EditVersion::default().next(),
            state: EditDraftState::Editing,
            error: None,
        };
        self.edit_drafts.insert(key.clone(), draft);
        self.edit_drafts
            .get(&key)
            .expect("inserted edit draft must exist")
    }

    /// Updates the local unsaved body of an active edit draft and bumps its [`EditVersion`].
    pub(crate) fn update_edit_draft_body(
        &mut self,
        workspace_id: &WorkspaceId,
        annotation_id: &AnnotationId,
        body_md: String,
    ) -> Option<EditVersion> {
        let draft = self
            .edit_drafts
            .get_mut(&(workspace_id.clone(), annotation_id.clone()))?;
        draft.body_md = body_md;
        draft.edit_version = draft.edit_version.next();
        Some(draft.edit_version)
    }

    /// Marks an active edit draft as currently submitting `submitted_version`.
    pub(crate) fn mark_edit_draft_saving(
        &mut self,
        workspace_id: &WorkspaceId,
        annotation_id: &AnnotationId,
        submitted_version: EditVersion,
    ) {
        if let Some(draft) = self
            .edit_drafts
            .get_mut(&(workspace_id.clone(), annotation_id.clone()))
        {
            draft.state = EditDraftState::Saving { submitted_version };
        }
    }

    /// Completes a committed edit save only if the draft is currently submitting
    /// `submitted_version`. Removes the edit draft when no newer local keystrokes arrived after
    /// `submitted_version`; otherwise updates `original_revision` and returns to editing.
    pub(crate) fn complete_edit_draft_save(
        &mut self,
        workspace_id: &WorkspaceId,
        annotation_id: &AnnotationId,
        submitted_version: EditVersion,
        new_revision: u64,
    ) -> bool {
        let key = (workspace_id.clone(), annotation_id.clone());
        let Some(draft) = self.edit_drafts.get_mut(&key) else {
            return false;
        };
        if !matches!(
            draft.state,
            EditDraftState::Saving {
                submitted_version: pending,
            } if pending == submitted_version
        ) {
            return false;
        }
        if draft.edit_version == submitted_version {
            self.edit_drafts.remove(&key);
            true
        } else {
            draft.original_revision = new_revision;
            draft.state = EditDraftState::Editing;
            draft.error = None;
            false
        }
    }

    /// Returns the edit draft for `(workspace_id, annotation_id)`, if any.
    #[must_use]
    pub(crate) fn edit_draft(
        &self,
        workspace_id: &WorkspaceId,
        annotation_id: &AnnotationId,
    ) -> Option<&EditNoteDraft> {
        self.edit_drafts
            .get(&(workspace_id.clone(), annotation_id.clone()))
    }

    /// Returns the active draft for submission or recovery.
    pub(crate) fn new_draft_mut(
        &mut self,
        ws: &WorkspaceId,
        scope: DiffScope,
    ) -> Option<&mut NewNoteDraft> {
        self.new_drafts.get_mut(&(ws.clone(), scope))
    }

    /// Discards the draft only in its owning scope.
    pub(crate) fn discard_new(&mut self, ws: &WorkspaceId, scope: DiffScope) {
        self.new_drafts.remove(&(ws.clone(), scope));
    }

    /// Lists local edits including those whose remote note has disappeared.
    pub(crate) fn edits<'a>(
        &'a self,
        ws: &'a WorkspaceId,
    ) -> impl Iterator<Item = &'a EditNoteDraft> {
        self.edit_drafts
            .iter()
            .filter_map(move |((owner, _), d)| (owner == ws).then_some(d))
    }

    /// Removes an edit after explicit discard or successful recovery.
    pub(crate) fn discard_edit(&mut self, ws: &WorkspaceId, id: &AnnotationId) {
        self.edit_drafts.remove(&(ws.clone(), id.clone()));
    }

    /// Restores an editable or recoverable state after an interrupted save.
    pub(crate) fn fail_edit(
        &mut self,
        ws: &WorkspaceId,
        id: &AnnotationId,
        error: String,
        conflict: Option<EditDraftState>,
    ) {
        if let Some(d) = self.edit_drafts.get_mut(&(ws.clone(), id.clone())) {
            d.state = conflict.unwrap_or(EditDraftState::Editing);
            d.error = Some(error);
        }
    }

    /// Removes a committed deletion before reconciling any outstanding local edits.
    pub(crate) fn commit_delete(&mut self, ws: &WorkspaceId, id: &AnnotationId) {
        if let Some(cache) = self.annotations.get_mut(ws) {
            cache.annotations.retain(|a| &a.id != id);
        }
        self.commit_authoritative_annotations(ws, Vec::new());
    }

    /// Returns the persisted collapsed business keys for `(workspace_id, scope)`.
    #[must_use]
    pub(crate) fn collapsed_keys(
        &self,
        workspace_id: &WorkspaceId,
        scope: DiffScope,
    ) -> Option<&HashSet<DiffFileKey>> {
        self.collapsed_keys.get(&(workspace_id.clone(), scope))
    }

    /// Updates collapsed business-key preference for `(workspace_id, scope)`.
    pub(crate) fn set_file_collapsed(
        &mut self,
        workspace_id: &WorkspaceId,
        scope: DiffScope,
        file_key: DiffFileKey,
        action: CollapseAction,
    ) {
        let set = self
            .collapsed_keys
            .entry((workspace_id.clone(), scope))
            .or_default();
        match action {
            CollapseAction::Collapse => {
                set.insert(file_key);
            }
            CollapseAction::Expand => {
                set.remove(&file_key);
            }
        }
    }

    /// Revalidates an open new-note draft against full writable-anchor eligibility and server
    /// write evidence compatibility without silently replacing the user's original evidence.
    fn recheck_new_draft_staleness(&mut self, workspace_id: &WorkspaceId, scope: DiffScope) {
        let Some(doc) = self
            .diffs
            .get(&(workspace_id.clone(), scope))
            .and_then(|cache| cache.document.as_ref())
        else {
            return;
        };
        let Some(draft) = self.new_drafts.get_mut(&(workspace_id.clone(), scope)) else {
            return;
        };
        let target = DiffLineTarget {
            workspace_id: workspace_id.clone(),
            scope,
            file_path: draft.anchor.anchor_path.clone(),
            alternate_file_path: None,
            side: draft.anchor.side,
            start_line: draft.anchor.start_line,
            end_line: draft.anchor.end_line,
            hunk_fingerprint: draft.anchor.hunk_fingerprint.clone(),
            evidence: Some(draft.anchor.expected_anchor.clone()),
            annotation_id: None,
            source_label: None,
            historical_note: None,
        };
        let TargetResolution::Resolved {
            file_key,
            viewer_path,
            start_line,
            end_line,
            ..
        } = resolve_diff_target(doc, &target)
        else {
            draft.stale = true;
            return;
        };

        // Re-verify through the pure domain writable-anchor validator (unambiguous key, eligible
        // range, intact original expected evidence, and matching Old-side hunk fingerprint).
        if is_writable_anchor_valid(
            doc,
            &file_key,
            &viewer_path,
            draft.anchor.side,
            start_line,
            end_line,
            draft.anchor.hunk_fingerprint.as_deref(),
            &draft.anchor.expected_anchor,
        ) {
            draft.stale = draft.error.is_some();
            draft.anchor.file_key = file_key;
            draft.anchor.viewer_path = viewer_path;
            draft.anchor.start_line = start_line;
            draft.anchor.end_line = end_line;
            draft.anchor.revision = doc.revision;
        } else {
            draft.stale = true;
        }
    }

    fn reconcile_edit_drafts_against_authoritative(&mut self, workspace_id: &WorkspaceId) {
        let Some(cache) = self.annotations.get(workspace_id) else {
            return;
        };
        let by_id: HashMap<&AnnotationId, &DiffAnnotation> =
            cache.annotations.iter().map(|a| (&a.id, a)).collect();

        for ((ws, ann_id), draft) in &mut self.edit_drafts {
            if ws != workspace_id {
                continue;
            }
            match by_id.get(ann_id) {
                Some(remote)
                    if remote.status == AnnotationStatus::Open
                        && remote.revision == draft.original_revision
                        && !matches!(draft.state, EditDraftState::ConflictRecovery { .. }) => {}
                Some(remote) => {
                    draft.state = EditDraftState::ConflictRecovery {
                        remote_status: Some(remote.status),
                        remote_body: Some(remote.body_md.clone()),
                    };
                }
                None => {
                    draft.state = EditDraftState::ConflictRecovery {
                        remote_status: None,
                        remote_body: None,
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use harn_protocol::{
        AnnotationId, AnnotationReconcileMode, AnnotationStatus, DiffAnnotation, DiffDetail,
        DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffSide, ExpectedAnchor,
        FileDiff, WorkspaceDiffResult, WorkspaceId,
    };

    use super::{
        CollapseAction, DiffFileKey, DiffRevision, EditDraftState, LiveReconcileState, OpenIntent,
        PanelExposure, RequestPlan, ResolvedAnnotationAnchor, ReviewStore, SubmitGen, SyncState,
        plan_background_refresh, plan_detached_recovery, plan_open,
    };
    use crate::review::model::{DiffAnchorSide, DiffFileKind, ViewerPath};

    fn ws(name: &str) -> WorkspaceId {
        WorkspaceId::try_new(name).expect("valid ws id")
    }

    fn ann_id(name: &str) -> AnnotationId {
        AnnotationId::try_new(name).expect("valid annotation id")
    }

    fn sample_anchor(
        path: &str,
        side: DiffAnchorSide,
        line: u32,
        text: &str,
        fp: Option<&str>,
        before: Vec<&str>,
    ) -> ResolvedAnnotationAnchor {
        ResolvedAnnotationAnchor {
            revision: DiffRevision::initial(),
            file_key: DiffFileKey {
                status: DiffFileKind::Modified,
                old_path: Some(path.to_owned()),
                new_path: Some(path.to_owned()),
            },
            viewer_path: ViewerPath::new(path),
            anchor_path: path.to_owned(),
            side,
            start_line: line,
            end_line: line,
            hunk_fingerprint: fp.map(str::to_owned),
            expected_anchor: ExpectedAnchor {
                target_lines: vec![text.to_owned()],
                before_context: before.into_iter().map(str::to_owned).collect(),
                after_context: Vec::new(),
            },
        }
    }

    fn sample_diff_result(
        ws_id: &WorkspaceId,
        scope: DiffScope,
        additions: u32,
        content: &str,
    ) -> WorkspaceDiffResult {
        WorkspaceDiffResult {
            workspace_id: ws_id.clone(),
            scope,
            detail: DiffDetail::Full,
            base_ref: "main".to_owned(),
            total_additions: additions,
            total_deletions: 0,
            is_truncated: false,
            files: vec![FileDiff {
                status: DiffFileStatus::Modified,
                old_path: Some("src/lib.rs".to_owned()),
                new_path: Some("src/lib.rs".to_owned()),
                additions,
                deletions: 0,
                is_binary: false,
                is_truncated: false,
                hunks: vec![DiffHunk {
                    header: "@@ -1,1 +1,1 @@".to_owned(),
                    old_start: 1,
                    old_count: 1,
                    new_start: 1,
                    new_count: 1,
                    hunk_fingerprint: "fp1".to_owned(),
                    lines: vec![DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(1),
                        content: content.to_owned(),
                    }],
                }],
            }],
        }
    }

    fn sample_annotation(
        ws_id: &WorkspaceId,
        id: &str,
        status: AnnotationStatus,
        body: &str,
        revision: u64,
        line: u32,
    ) -> DiffAnnotation {
        DiffAnnotation {
            id: ann_id(id),
            workspace_id: ws_id.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: line,
            end_line: line,
            hunk_fingerprint: "fp1".to_owned(),
            body_md: body.to_owned(),
            status,
            revision,
            sent_thread_id: None,
            sent_turn_id: None,
            anchor: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn read_only_navigation_plans_zero_annotation_requests_and_detached_uses_skip() {
        assert_eq!(
            plan_open(OpenIntent::ReadOnlyNavigate, LiveReconcileState::Pending),
            RequestPlan {
                diff: Some(DiffDetail::Full),
                annotations: None,
            }
        );
        assert_eq!(
            plan_open(OpenIntent::Review, LiveReconcileState::Reconciled),
            RequestPlan {
                diff: Some(DiffDetail::Full),
                annotations: Some(AnnotationReconcileMode::Skip),
            }
        );
        assert_eq!(
            plan_open(OpenIntent::Review, LiveReconcileState::Pending),
            RequestPlan {
                diff: Some(DiffDetail::Full),
                annotations: Some(AnnotationReconcileMode::Live),
            }
        );
        assert_eq!(
            plan_background_refresh(PanelExposure::Hidden),
            RequestPlan {
                diff: Some(DiffDetail::Summary),
                annotations: Some(AnnotationReconcileMode::Skip),
            }
        );
        assert_eq!(
            plan_background_refresh(PanelExposure::Visible),
            RequestPlan {
                diff: Some(DiffDetail::Full),
                annotations: Some(AnnotationReconcileMode::Skip),
            }
        );
        assert_eq!(
            plan_detached_recovery(),
            RequestPlan {
                diff: Some(DiffDetail::Full),
                annotations: Some(AnnotationReconcileMode::Skip),
            }
        );
    }

    #[test]
    fn skip_overlapping_live_is_discarded_and_failed_write_requests_compensating_skip() {
        let mut store = ReviewStore::new();
        store.set_synced(SyncState::Synced);
        assert!(store.is_synced());
        assert!(store.allocate_nav_intent() < store.allocate_nav_intent());
        let token = store.context_token();
        let workspace = ws("ws_1");

        // Crossing order: Live(1) starts -> Skip(2) completes before Live -> Live(1) commits.
        store.begin_annotation_write(&workspace);
        let skip_during_live = store.allocate_request_seq();
        assert!(!store.apply_annotation_list_skip(
            token,
            &workspace,
            skip_during_live,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Open,
                "stale",
                1,
                37
            )],
            Vec::new(),
        ));
        assert!(store.commit_live_reconciliation(
            token,
            &workspace,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Open,
                "stale",
                1,
                47
            )],
            Vec::new(),
        ));
        // Same-revision coordinate shift (L37 -> L47) installed authoritatively.
        assert_eq!(
            store
                .annotation_cache(&workspace)
                .expect("cache")
                .annotations[0]
                .start_line,
            47
        );

        // Failed write marks compensating Skip needed; only a fresh Skip clears it.
        let stale_skip_before_fail = store.allocate_request_seq();
        store.begin_annotation_write(&workspace);
        let _wm = store.finish_annotation_write_failed(&workspace);
        assert!(
            store
                .annotation_cache(&workspace)
                .expect("cache")
                .needs_compensating_skip
        );
        assert!(!store.apply_annotation_list_skip(
            token,
            &workspace,
            stale_skip_before_fail,
            Vec::new(),
            Vec::new(),
        ));
        let fresh_skip = store.allocate_request_seq();
        assert!(store.apply_annotation_list_skip(
            token,
            &workspace,
            fresh_skip,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Detached,
                "stale",
                2,
                47
            )],
            Vec::new(),
        ));
        assert!(
            !store
                .annotation_cache(&workspace)
                .expect("cache")
                .needs_compensating_skip
        );

        // Reordered Skip(1) after Skip(2) is discarded.
        let skip1 = store.allocate_request_seq();
        let skip2 = store.allocate_request_seq();
        assert!(store.apply_annotation_list_skip(
            token,
            &workspace,
            skip2,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Open,
                "v2",
                3,
                47
            )],
            Vec::new(),
        ));
        assert!(!store.apply_annotation_list_skip(
            token,
            &workspace,
            skip1,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Open,
                "v1",
                2,
                47
            )],
            Vec::new(),
        ));
        assert_eq!(
            store
                .annotation_cache(&workspace)
                .expect("cache")
                .annotations[0]
                .body_md,
            "v2"
        );
    }

    #[test]
    fn dirty_full_rejects_summary_and_pre_invalidation_full_preserves_dirty_watermark() {
        let mut store = ReviewStore::new();
        store.set_synced(SyncState::Synced);
        let token = store.context_token();
        let workspace = ws("ws_1");

        let full_1 = store.allocate_request_seq();
        assert!(store.apply_diff_response(
            token,
            full_1,
            DiffDetail::Full,
            &sample_diff_result(&workspace, DiffScope::WorkingTree, 3, "wt_line"),
        ));

        // Start in-flight Summary and in-flight Full BEFORE sibling edit invalidates workspace.
        let pending_summary = store.allocate_request_seq();
        let pending_full_before_dirty = store.allocate_request_seq();
        let _dirty_seq = store.mark_workspace_dirty(&workspace);
        assert!(
            store
                .diff_cache(&workspace, DiffScope::WorkingTree)
                .expect("cache")
                .is_dirty()
        );

        // Pending Summary arriving on a dirty Full MUST be rejected without losing hunks.
        assert!(!store.apply_diff_response(
            token,
            pending_summary,
            DiffDetail::Summary,
            &sample_diff_result(&workspace, DiffScope::WorkingTree, 3, ""),
        ));
        assert_eq!(
            store.working_tree_diff(&workspace).expect("wt").detail,
            Some(DiffDetail::Full)
        );
        assert!(store.working_tree_diff(&workspace).expect("wt").is_dirty());

        // Pre-invalidation Full arriving after `mark_workspace_dirty` MUST preserve dirty state.
        assert!(store.apply_diff_response(
            token,
            pending_full_before_dirty,
            DiffDetail::Full,
            &sample_diff_result(&workspace, DiffScope::WorkingTree, 4, "mid_line"),
        ));
        assert!(store.working_tree_diff(&workspace).expect("wt").is_dirty());

        // Post-invalidation Full clears dirty watermark cleanly.
        let fresh_full = store.allocate_request_seq();
        assert!(store.apply_diff_response(
            token,
            fresh_full,
            DiffDetail::Full,
            &sample_diff_result(&workspace, DiffScope::WorkingTree, 5, "fresh_line"),
        ));
        assert!(!store.working_tree_diff(&workspace).expect("wt").is_dirty());

        // AgainstBase Full stays isolated from WorkingTree discovery.
        let base_seq = store.allocate_request_seq();
        assert!(store.apply_diff_response(
            token,
            base_seq,
            DiffDetail::Full,
            &sample_diff_result(&workspace, DiffScope::AgainstBase, 99, "base_line"),
        ));
        assert_eq!(
            store
                .working_tree_diff(&workspace)
                .and_then(|c| c.document.as_ref())
                .expect("wt doc")
                .total_stats(),
            (5, 0)
        );

        // Collapse state tracks business keys cleanly.
        let file_key = DiffFileKey {
            status: DiffFileKind::Modified,
            old_path: Some("src/lib.rs".to_owned()),
            new_path: Some("src/lib.rs".to_owned()),
        };
        store.set_file_collapsed(
            &workspace,
            DiffScope::WorkingTree,
            file_key.clone(),
            CollapseAction::Collapse,
        );
        assert!(
            store
                .collapsed_keys(&workspace, DiffScope::WorkingTree)
                .is_some_and(|keys| keys.contains(&file_key))
        );
        store.set_file_collapsed(
            &workspace,
            DiffScope::WorkingTree,
            file_key.clone(),
            CollapseAction::Expand,
        );
        assert!(
            store
                .collapsed_keys(&workspace, DiffScope::WorkingTree)
                .is_none_or(|keys| !keys.contains(&file_key))
        );
    }

    #[test]
    fn draft_revalidation_marks_changed_old_fingerprint_and_ambiguous_keys_stale() {
        let mut store = ReviewStore::new();
        store.set_synced(SyncState::Synced);
        let token = store.context_token();
        let workspace = ws("ws_1");

        // Case A: Old-side deleted line survives, but replacement edits changed hunk_fingerprint.
        store.start_new_draft(
            workspace.clone(),
            DiffScope::WorkingTree,
            sample_anchor(
                "src/old.rs",
                DiffAnchorSide::Old,
                2,
                "legacy_call();",
                Some("fp_orig"),
                vec!["ctx_before();"],
            ),
        );
        store.update_new_draft_body(
            &workspace,
            DiffScope::WorkingTree,
            "Keep note text".to_owned(),
        );

        let seq1 = store.allocate_request_seq();
        let changed_fp_diff = WorkspaceDiffResult {
            workspace_id: workspace.clone(),
            scope: DiffScope::WorkingTree,
            detail: DiffDetail::Full,
            base_ref: "main".to_owned(),
            total_additions: 1,
            total_deletions: 1,
            is_truncated: false,
            files: vec![FileDiff {
                status: DiffFileStatus::Modified,
                old_path: Some("src/old.rs".to_owned()),
                new_path: Some("src/old.rs".to_owned()),
                additions: 1,
                deletions: 1,
                is_binary: false,
                is_truncated: false,
                hunks: vec![DiffHunk {
                    header: "@@ -1,2 +1,2 @@".to_owned(),
                    old_start: 1,
                    old_count: 2,
                    new_start: 1,
                    new_count: 2,
                    hunk_fingerprint: "fp_changed".to_owned(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(1),
                            new_line: Some(1),
                            content: "ctx_before();".to_owned(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Deleted,
                            old_line: Some(2),
                            new_line: None,
                            content: "legacy_call();".to_owned(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(2),
                            content: "different_replacement();".to_owned(),
                        },
                    ],
                }],
            }],
        };
        assert!(store.apply_diff_response(token, seq1, DiffDetail::Full, &changed_fp_diff));
        let old_draft = store
            .new_draft(&workspace, DiffScope::WorkingTree)
            .expect("draft preserved");
        assert!(
            old_draft.stale,
            "changed Old-side hunk_fingerprint must mark draft stale"
        );
        assert_eq!(old_draft.body_md, "Keep note text");
        assert_eq!(
            old_draft.anchor.hunk_fingerprint.as_deref(),
            Some("fp_orig")
        );

        // Case B: Duplicate identical business key on refresh makes anchor ambiguous -> stale.
        store.start_new_draft(
            workspace.clone(),
            DiffScope::AgainstBase,
            sample_anchor(
                "src/dup.rs",
                DiffAnchorSide::New,
                1,
                "target_line();",
                None,
                Vec::new(),
            ),
        );
        store.update_new_draft_body(&workspace, DiffScope::AgainstBase, "Base draft".to_owned());

        let seq2 = store.allocate_request_seq();
        let ambiguous_diff = WorkspaceDiffResult {
            workspace_id: workspace.clone(),
            scope: DiffScope::AgainstBase,
            detail: DiffDetail::Full,
            base_ref: "main".to_owned(),
            total_additions: 2,
            total_deletions: 0,
            is_truncated: false,
            files: vec![
                FileDiff {
                    status: DiffFileStatus::Modified,
                    old_path: Some("src/dup.rs".to_owned()),
                    new_path: Some("src/dup.rs".to_owned()),
                    additions: 1,
                    deletions: 0,
                    is_binary: false,
                    is_truncated: false,
                    hunks: vec![DiffHunk {
                        header: "@@ -1,1 +1,1 @@".to_owned(),
                        old_start: 1,
                        old_count: 1,
                        new_start: 1,
                        new_count: 1,
                        hunk_fingerprint: "fp_a".to_owned(),
                        lines: vec![DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(1),
                            content: "target_line();".to_owned(),
                        }],
                    }],
                },
                FileDiff {
                    status: DiffFileStatus::Modified,
                    old_path: Some("src/dup.rs".to_owned()),
                    new_path: Some("src/dup.rs".to_owned()),
                    additions: 1,
                    deletions: 0,
                    is_binary: false,
                    is_truncated: false,
                    hunks: vec![DiffHunk {
                        header: "@@ -1,1 +1,1 @@".to_owned(),
                        old_start: 1,
                        old_count: 1,
                        new_start: 1,
                        new_count: 1,
                        hunk_fingerprint: "fp_b".to_owned(),
                        lines: vec![DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(1),
                            content: "other_line();".to_owned(),
                        }],
                    }],
                },
            ],
        };
        assert!(store.apply_diff_response(token, seq2, DiffDetail::Full, &ambiguous_diff));
        let base_draft = store
            .new_draft(&workspace, DiffScope::AgainstBase)
            .expect("base draft preserved");
        assert!(
            base_draft.stale,
            "ambiguous duplicate business key must mark draft stale"
        );
        assert_eq!(base_draft.body_md, "Base draft");
    }

    #[test]
    fn dual_scope_drafts_preserve_distinct_bodies_and_edit_save_checks_version_and_conflict() {
        let mut store = ReviewStore::new();
        store.set_synced(SyncState::Synced);
        let workspace = ws("ws_1");
        assert_ne!(SubmitGen::default().next(), SubmitGen::default());

        let wt_id = store
            .start_new_draft(
                workspace.clone(),
                DiffScope::WorkingTree,
                sample_anchor("src/lib.rs", DiffAnchorSide::New, 1, "a", None, Vec::new()),
            )
            .id;
        assert!(store.update_new_draft_body(
            &workspace,
            DiffScope::WorkingTree,
            "Working tree comment".to_owned()
        ));
        let base_id = store
            .start_new_draft(
                workspace.clone(),
                DiffScope::AgainstBase,
                sample_anchor("src/lib.rs", DiffAnchorSide::New, 2, "b", None, Vec::new()),
            )
            .id;
        assert!(store.update_new_draft_body(
            &workspace,
            DiffScope::AgainstBase,
            "Against base comment".to_owned()
        ));
        assert_ne!(wt_id.value(), base_id.value());
        assert_eq!(
            store
                .new_draft(&workspace, DiffScope::WorkingTree)
                .expect("wt")
                .body_md,
            "Working tree comment"
        );
        assert_eq!(
            store
                .new_draft(&workspace, DiffScope::AgainstBase)
                .expect("base")
                .body_md,
            "Against base comment"
        );

        let open_note =
            sample_annotation(&workspace, "ann_1", AnnotationStatus::Open, "orig", 1, 1);
        store.start_edit_draft(&open_note);
        let v1 = store
            .update_edit_draft_body(&workspace, &ann_id("ann_1"), "first edit".to_owned())
            .expect("v1");
        store.mark_edit_draft_saving(&workspace, &ann_id("ann_1"), v1);
        // User types again while v1 save is in flight -> v1 completion must NOT discard v2 text.
        let v2 = store
            .update_edit_draft_body(&workspace, &ann_id("ann_1"), "newer local edit".to_owned())
            .expect("v2");
        assert!(!store.complete_edit_draft_save(&workspace, &ann_id("ann_1"), v1, 2));
        let still_editing = store
            .edit_draft(&workspace, &ann_id("ann_1"))
            .expect("newer edit must survive stale save completion");
        assert_eq!(still_editing.body_md, "newer local edit");
        assert_eq!(still_editing.original_revision, 2);
        assert_eq!(still_editing.state, EditDraftState::Editing);
        assert_eq!(still_editing.edit_version, v2);

        // Sync bounce + remote resolution moves unsaved text to ConflictRecovery.
        store.set_synced(SyncState::Unsynced);
        assert!(!store.is_synced());
        store.set_synced(SyncState::Synced);
        let token = store.context_token();
        let seq = store.allocate_request_seq();
        assert!(store.apply_annotation_list_skip(
            token,
            &workspace,
            seq,
            vec![sample_annotation(
                &workspace,
                "ann_1",
                AnnotationStatus::Resolved,
                "remote resolved",
                3,
                1
            )],
            Vec::new(),
        ));
        let recovered = store
            .edit_draft(&workspace, &ann_id("ann_1"))
            .expect("unsaved text preserved");
        assert_eq!(recovered.body_md, "newer local edit");
        assert_eq!(
            recovered.state,
            EditDraftState::ConflictRecovery {
                remote_status: Some(AnnotationStatus::Resolved),
                remote_body: Some("remote resolved".to_owned()),
            }
        );

        // Unsubmitted or stale completions must NEVER delete or overwrite a ConflictRecovery draft.
        assert!(!store.complete_edit_draft_save(&workspace, &ann_id("ann_1"), v2, 4));
        assert!(!store.complete_edit_draft_save(&workspace, &ann_id("ann_1"), v1, 4));
        let still_recovered = store
            .edit_draft(&workspace, &ann_id("ann_1"))
            .expect("conflict-recovery draft must survive mismatched save completion");
        assert_eq!(still_recovered.body_md, "newer local edit");
        assert_eq!(
            still_recovered.state,
            EditDraftState::ConflictRecovery {
                remote_status: Some(AnnotationStatus::Resolved),
                remote_body: Some("remote resolved".to_owned()),
            }
        );

        // Genuine saving completion on an open annotation clears the draft when version matches.
        let second_note =
            sample_annotation(&workspace, "ann_2", AnnotationStatus::Open, "fresh", 1, 1);
        store.begin_annotation_write(&workspace);
        let _wm = store.commit_authoritative_annotations(&workspace, vec![second_note.clone()]);
        store.start_edit_draft(&second_note);
        let v_save = store
            .update_edit_draft_body(&workspace, &ann_id("ann_2"), "confirmed edit".to_owned())
            .expect("v_save");
        store.mark_edit_draft_saving(&workspace, &ann_id("ann_2"), v_save);
        assert!(store.complete_edit_draft_save(&workspace, &ann_id("ann_2"), v_save, 2));
        assert!(store.edit_draft(&workspace, &ann_id("ann_2")).is_none());
    }
}
