import {
  METHOD_ANNOTATION_CREATE,
  METHOD_ANNOTATION_DELETE,
  METHOD_ANNOTATION_LIST,
  METHOD_ANNOTATION_SEND_BATCH,
  METHOD_ANNOTATION_UPDATE,
  METHOD_WORKSPACE_DIFF,
  RPC_CODE_ANNOTATION_DETACHED,
  type AnnotationId,
  type AnnotationReconcileMode,
  type AnnotationSendBatchResult,
  type DiffAnnotation,
  type DiffDetail,
  type DiffScope,
  type Thread,
  type ThreadId,
  type WorkspaceDiffResult,
  type WorkspaceId,
} from "@/generated/protocol";
import { HarnRpcError, type RpcTransport } from "@/rpc";
import type {
  ConnectionState,
  CreateDiffAnnotationInput,
  DiffReviewOrigin,
  DiffReviewState,
  OpenDiffReviewRequest,
  PendingScrollRestore,
  PendingTurnJump,
  SendAnnotationsBatchInput,
  UpdateDiffAnnotationInput,
} from "./types";

function sortAnnotations(list: readonly DiffAnnotation[]): DiffAnnotation[] {
  return [...list].sort(
    (a, b) =>
      a.file_path.localeCompare(b.file_path) ||
      a.start_line - b.start_line ||
      a.created_at_ms - b.created_at_ms ||
      a.id.localeCompare(b.id),
  );
}

export interface DiffAnnotationsSnapshot {
  diffScope: DiffScope;
  activeDiffResult: WorkspaceDiffResult | null;
  diffLoading: boolean;
  diffRefreshing: boolean;
  diffError: string | null;
  activeAnnotations: DiffAnnotation[];
  annotationsError: string | null;
  diffReview: DiffReviewState | null;
  diffReviewOrigin: DiffReviewOrigin | null;
  pendingTurnJump: PendingTurnJump | null;
  pendingScrollRestore: PendingScrollRestore | null;
}

export interface DiffStoreHost {
  getTransport: () => RpcTransport;
  isBooted: () => boolean;
  getConnectionState: () => ConnectionState;
  getActiveWorkspaceId: () => WorkspaceId | null;
  getActiveThreadId: () => ThreadId | null;
  isComposingNewThread: () => boolean;
  findThread: (threadId: ThreadId) => Thread | undefined;
  getThreadScrollTop: (threadId: ThreadId) => number | undefined;
  selectThreadAfterBatch: (workspaceId: WorkspaceId, threadId: ThreadId) => void;
  openDiffPane: () => void;
  notify: (message: string) => void;
  onStateChange: () => void;
}

/**
 * Pure TypeScript store owning workspace diff loading, lazy `summary`/`skip` -> `full`/`live`
 * upgrades, precision Diff navigation/return guards, and annotation CRUD + batch-send watermarks.
 */
export class DiffAnnotationsStore {
  private state: DiffAnnotationsSnapshot = {
    diffScope: "working_tree",
    activeDiffResult: null,
    diffLoading: false,
    diffRefreshing: false,
    diffError: null,
    activeAnnotations: [],
    annotationsError: null,
    diffReview: null,
    diffReviewOrigin: null,
    pendingTurnJump: null,
    pendingScrollRestore: null,
  };

  private isDiffPaneVisible = false;
  private diffReviewNonce = 0;
  private turnJumpNonce = 0;
  private scrollRestoreNonce = 0;
  private navScopeSwitchOnly: DiffScope | null = null;
  private navDiffOpenOnly = false;
  private readonly inFlightBatchSendByWs = new Set<WorkspaceId>();
  private diffFetchSeq = 0;
  private annReqSeq = 0;
  private latestAnnFetchSeq = 0;
  private latestAnnMutCommitSeq = 0;
  private annLoadedWs: WorkspaceId | null = null;
  private annLiveReconciledWs: WorkspaceId | null = null;
  private diffDetailRequested: DiffDetail | null = null;
  private lastDiffContext: {
    workspaceId: WorkspaceId | null;
    scope: DiffScope;
    wasDiffVisible: boolean;
  } = {
    workspaceId: null,
    scope: "working_tree",
    wasDiffVisible: false,
  };

  private readonly host: DiffStoreHost;

  constructor(host: DiffStoreHost) {
    this.host = host;
  }

  getState(): DiffAnnotationsSnapshot {
    return this.state;
  }

  setDiffPaneVisible(visible: boolean): void {
    if (this.isDiffPaneVisible === visible) return;
    this.isDiffPaneVisible = visible;
    this.syncDiffContext();
  }

  clearCachedDiffSilently(): void {
    if (this.state.activeDiffResult !== null) {
      this.patchState({ activeDiffResult: null });
    }
  }

  onSelectionChanged(wsChanged: boolean): void {
    const patch: Partial<DiffAnnotationsSnapshot> = {};
    if (this.state.diffReview !== null) patch.diffReview = null;
    if (wsChanged) {
      if (this.state.diffReviewOrigin !== null) patch.diffReviewOrigin = null;
      if (this.state.pendingTurnJump !== null) patch.pendingTurnJump = null;
    }
    if (Object.keys(patch).length > 0) {
      this.patchState(patch);
    }
  }

  onBeforeSelectThread(
    opts: { preservePendingTurnJump?: boolean; preserveDiffReviewOrigin?: boolean } | undefined,
    prevThreadId: ThreadId | null,
    nextThreadId: ThreadId,
  ): void {
    const patch: Partial<DiffAnnotationsSnapshot> = {};
    if (!opts?.preservePendingTurnJump && this.state.pendingTurnJump !== null) {
      patch.pendingTurnJump = null;
    }
    if (
      !opts?.preserveDiffReviewOrigin &&
      prevThreadId !== nextThreadId &&
      this.state.diffReviewOrigin !== null
    ) {
      patch.diffReviewOrigin = null;
    }
    if (Object.keys(patch).length > 0) {
      this.patchState(patch);
    }
  }

  clearForNewThreadDraft(): void {
    this.patchState({
      pendingTurnJump: null,
      diffReview: null,
      diffReviewOrigin: null,
    });
  }

  clearPendingTurnJump(nonce?: number): void {
    const prev = this.state.pendingTurnJump;
    if (!prev) return;
    if (nonce !== undefined && prev.nonce !== nonce) return;
    this.patchState({ pendingTurnJump: null });
  }

  clearPendingScrollRestore(nonce?: number): void {
    const prev = this.state.pendingScrollRestore;
    if (!prev) return;
    if (nonce !== undefined && prev.nonce !== nonce) return;
    this.patchState({ pendingScrollRestore: null });
  }

  scheduleScrollRestore(entry: Omit<PendingScrollRestore, "nonce">): void {
    this.patchState({
      pendingScrollRestore: { ...entry, nonce: ++this.scrollRestoreNonce },
    });
  }

  setDiffReview(review: DiffReviewState | null): void {
    this.patchState({ diffReview: review });
  }

  setDiffReviewOrigin(origin: DiffReviewOrigin | null): void {
    this.patchState({ diffReviewOrigin: origin });
  }

  consumeDiffReviewOrigin(): DiffReviewOrigin | null {
    const origin = this.state.diffReviewOrigin;
    if (!origin) return null;
    this.patchState({ diffReviewOrigin: null, pendingTurnJump: null });
    return origin;
  }

  schedulePendingTurnJump(entry: Omit<PendingTurnJump, "nonce">): void {
    this.patchState({
      pendingTurnJump: { ...entry, nonce: ++this.turnJumpNonce },
    });
  }

  setDiffScope(nextScope: DiffScope): void {
    // Manual scope change cancels any pending or active precision jump so coordinates from
    // the previous diff scope are never applied onto the newly selected scope.
    let nextReview = this.state.diffReview;
    if (nextReview && (nextReview.awaitingScope || nextReview.lineTarget || nextReview.target)) {
      nextReview = nextReview.paths
        ? {
            nonce: ++this.diffReviewNonce,
            workspaceId: nextReview.workspaceId,
            paths: nextReview.paths,
          }
        : null;
    }
    this.navScopeSwitchOnly = null;
    this.navDiffOpenOnly = false;
    this.patchState({ diffScope: nextScope, diffReview: nextReview });
    this.syncDiffContext();
  }

  openDiffReview(req: OpenDiffReviewRequest): void {
    const wsId = req.lineTarget?.workspaceId ?? this.host.getActiveWorkspaceId();
    if (!wsId) return;
    const nonce = ++this.diffReviewNonce;
    const currentScope = this.state.diffScope;
    const needsScopeSwitch = Boolean(
      req.switchScope && req.lineTarget && req.lineTarget.scope !== currentScope,
    );

    const patch: Partial<DiffAnnotationsSnapshot> = {
      diffReview: {
        nonce,
        workspaceId: wsId,
        paths: req.paths,
        target: req.target,
        lineTarget: req.lineTarget,
        awaitingScope: needsScopeSwitch ? req.lineTarget!.scope : undefined,
      },
    };

    if (req.origin !== undefined) {
      // Keep an outstanding cross-thread origin (e.g. Thread A -> send/view Thread B -> Open Diff
      // from B's attachment) so the user can still return directly to A.
      const existing = this.state.diffReviewOrigin;
      const preserveCrossThreadOrigin = Boolean(
        req.origin &&
          existing &&
          existing.workspaceId === req.origin.workspaceId &&
          existing.threadId !== req.origin.threadId,
      );
      if (!preserveCrossThreadOrigin) {
        patch.diffReviewOrigin = req.origin;
      }
    }

    if (needsScopeSwitch && req.lineTarget) {
      this.navScopeSwitchOnly = req.lineTarget.scope;
      this.navDiffOpenOnly = !this.isDiffPaneVisible;
      patch.diffScope = req.lineTarget.scope;
      this.patchState(patch);
      this.syncDiffContext();
    } else {
      this.patchState(patch);
      if (
        req.lineTarget &&
        req.lineTarget.scope === currentScope &&
        this.host.isBooted() &&
        this.host.getConnectionState() === "connected"
      ) {
        this.navDiffOpenOnly = !this.isDiffPaneVisible;
        void this.fetchDiffOnlySilent(wsId, currentScope, this.host.getTransport());
      }
    }

    this.host.openDiffPane();
  }

  syncDiffContext(): void {
    const booted = this.host.isBooted();
    const connectionState = this.host.getConnectionState();
    const activeWorkspaceId = this.host.getActiveWorkspaceId();
    const diffScope = this.state.diffScope;
    const visible = this.isDiffPaneVisible;

    if (!booted || connectionState !== "connected" || !activeWorkspaceId) {
      this.diffFetchSeq += 1;
      this.navScopeSwitchOnly = null;
      this.navDiffOpenOnly = false;
      const cancelSeq = ++this.annReqSeq;
      this.latestAnnFetchSeq = cancelSeq;
      this.latestAnnMutCommitSeq = 0;
      this.annLoadedWs = null;
      this.annLiveReconciledWs = null;
      this.diffDetailRequested = null;
      this.lastDiffContext = {
        workspaceId: null,
        scope: diffScope,
        wasDiffVisible: visible,
      };
      const patch: Partial<DiffAnnotationsSnapshot> = {
        diffLoading: false,
        diffRefreshing: false,
      };
      if (!activeWorkspaceId) {
        patch.activeDiffResult = null;
        patch.diffError = null;
        patch.activeAnnotations = [];
        patch.annotationsError = null;
      }
      this.patchState(patch);
      return;
    }

    const transport = this.host.getTransport();
    const prev = this.lastDiffContext;
    const workspaceChanged = prev.workspaceId !== activeWorkspaceId;
    const scopeChanged = prev.scope !== diffScope;
    const diffPaneOpened = !prev.wasDiffVisible && visible;
    this.lastDiffContext = {
      workspaceId: activeWorkspaceId,
      scope: diffScope,
      wasDiffVisible: visible,
    };

    if (workspaceChanged || scopeChanged) {
      // Navigation-driven scope switches (`Open Diff` / `Switch to ...`) must stay read-only so
      // navigation never calls `annotation.list` and triggers daemon reconciliation/detachment.
      const isNavOnlyScopeSwitch =
        !workspaceChanged && scopeChanged && this.navScopeSwitchOnly === diffScope;
      this.navScopeSwitchOnly = null;
      // Only consume `navDiffOpenOnly` once the Diff pane is already visible; when a precision
      // scope switch also opens a closed Diff pane, keep the guard until `setDiffPaneVisible(true)`.
      if (!isNavOnlyScopeSwitch || visible) {
        this.navDiffOpenOnly = false;
      }

      if (isNavOnlyScopeSwitch) {
        this.patchState({ activeDiffResult: null, diffError: null });
        void this.fetchDiffOnlySilent(activeWorkspaceId, diffScope, transport);
      } else {
        const detail: DiffDetail = visible ? "full" : "summary";
        const reconcile: AnnotationReconcileMode = visible ? "live" : "skip";
        void this.fetchDiffAndAnnotations(activeWorkspaceId, diffScope, transport, {
          clearDiff: workspaceChanged || scopeChanged,
          clearAnnotations: workspaceChanged,
          detail,
          reconcile,
        });
      }
      return;
    }

    if (diffPaneOpened) {
      const isNavDiffOpenOnly = this.navDiffOpenOnly;
      this.navDiffOpenOnly = false;
      if (isNavDiffOpenOnly) {
        // Precision jump from a closed Diff panel already launched `fetchDiffOnlySilent(..., "full")`.
        return;
      }
      const needsFullDiff = this.diffDetailRequested !== "full";
      const needsLiveReconcile = this.annLiveReconciledWs !== activeWorkspaceId;
      if (needsFullDiff) {
        void this.fetchDiffAndAnnotations(activeWorkspaceId, diffScope, transport, {
          detail: "full",
          reconcile: "live",
        });
      } else if (needsLiveReconcile) {
        void this.refreshAnnotationsSilent(activeWorkspaceId, transport, "live");
      }
    }
  }

  async refreshDiff(): Promise<void> {
    const targetWsId = this.host.getActiveWorkspaceId();
    if (!targetWsId || !this.host.isBooted() || this.host.getConnectionState() !== "connected") {
      return;
    }
    await this.fetchDiffAndAnnotations(targetWsId, this.state.diffScope, this.host.getTransport());
  }

  async fetchDiffAndAnnotations(
    targetWsId: WorkspaceId,
    targetScope: DiffScope,
    fetchTransport: RpcTransport,
    opts?: {
      silent?: boolean;
      clearDiff?: boolean;
      clearAnnotations?: boolean;
      detail?: DiffDetail;
      reconcile?: AnnotationReconcileMode;
    },
  ): Promise<void> {
    const targetDetail: DiffDetail = opts?.detail ?? (this.isDiffPaneVisible ? "full" : "summary");
    const targetReconcile: AnnotationReconcileMode =
      opts?.reconcile ?? (this.isDiffPaneVisible ? "live" : "skip");
    const diffSeq = ++this.diffFetchSeq;
    const annSeq = ++this.annReqSeq;
    this.latestAnnFetchSeq = annSeq;
    this.diffDetailRequested = targetDetail;
    this.annLiveReconciledWs = targetReconcile === "live" ? targetWsId : null;

    const startPatch: Partial<DiffAnnotationsSnapshot> = { diffRefreshing: true };
    if (opts?.clearDiff) {
      startPatch.activeDiffResult = null;
      startPatch.diffError = null;
    }
    if (opts?.clearAnnotations) {
      this.annLoadedWs = null;
      this.latestAnnMutCommitSeq = 0;
      startPatch.activeAnnotations = [];
      startPatch.annotationsError = null;
    }
    if (!opts?.silent) {
      startPatch.diffLoading = true;
    }
    this.patchState(startPatch);

    const [diffRes, annRes] = await Promise.allSettled([
      fetchTransport.call(METHOD_WORKSPACE_DIFF, {
        workspace_id: targetWsId,
        scope: targetScope,
        detail: targetDetail,
      }),
      fetchTransport.call(METHOD_ANNOTATION_LIST, {
        workspace_id: targetWsId,
        reconcile: targetReconcile,
      }),
    ]);

    if (
      this.host.getTransport() !== fetchTransport ||
      this.host.getActiveWorkspaceId() !== targetWsId
    ) {
      return;
    }

    const endPatch: Partial<DiffAnnotationsSnapshot> = {};

    if (diffSeq === this.diffFetchSeq && this.state.diffScope === targetScope) {
      if (diffRes.status === "fulfilled") {
        endPatch.activeDiffResult = diffRes.value;
        endPatch.diffError = null;
      } else {
        this.diffDetailRequested = null;
        endPatch.activeDiffResult = null;
        endPatch.diffError =
          diffRes.reason instanceof Error
            ? diffRes.reason.message
            : "Failed to load workspace diff";
      }
      endPatch.diffLoading = false;
      endPatch.diffRefreshing = false;
    }

    let triggerSilentFollowup = false;
    if (annSeq === this.latestAnnFetchSeq) {
      if (annSeq < this.latestAnnMutCommitSeq) {
        if (this.annLoadedWs !== targetWsId || targetReconcile === "live") {
          triggerSilentFollowup = true;
        }
      } else if (annRes.status === "fulfilled") {
        this.annLoadedWs = targetWsId;
        endPatch.activeAnnotations = annRes.value.annotations;
        endPatch.annotationsError = null;
      } else {
        if (targetReconcile === "live" && this.annLiveReconciledWs === targetWsId) {
          this.annLiveReconciledWs = null;
        }
        endPatch.annotationsError =
          annRes.reason instanceof Error
            ? annRes.reason.message
            : "Failed to load diff annotations";
      }
    }

    if (Object.keys(endPatch).length > 0) {
      this.patchState(endPatch);
    }
    if (triggerSilentFollowup) {
      void this.refreshAnnotationsSilent(
        targetWsId,
        fetchTransport,
        this.isDiffPaneVisible ? "live" : targetReconcile,
      );
    }
  }

  async createDiffAnnotation(input: CreateDiffAnnotationInput): Promise<DiffAnnotation> {
    const targetWsId = input.workspaceId ?? this.host.getActiveWorkspaceId();
    if (!targetWsId) {
      throw new Error("Select a workspace before creating a review note");
    }
    const callTransport = this.host.getTransport();
    const res = await callTransport.call(METHOD_ANNOTATION_CREATE, {
      workspace_id: targetWsId,
      file_path: input.filePath,
      side: input.side,
      scope: input.scope,
      start_line: input.startLine,
      end_line: input.endLine,
      hunk_fingerprint: input.hunkFingerprint ?? null,
      body_md: input.bodyMd,
    });

    this.applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) => {
      const withoutDup = prev.filter((item) => item.id !== res.annotation.id);
      return sortAnnotations([...withoutDup, res.annotation]);
    });
    const rangeLabel =
      res.annotation.end_line !== res.annotation.start_line
        ? `${res.annotation.start_line}-${res.annotation.end_line}`
        : `${res.annotation.start_line}`;
    this.host.notify(`Anchored note on ${res.annotation.file_path}:${rangeLabel}`);
    return res.annotation;
  }

  async updateDiffAnnotation(input: UpdateDiffAnnotationInput): Promise<DiffAnnotation> {
    const callTransport = this.host.getTransport();
    const res = await callTransport.call(METHOD_ANNOTATION_UPDATE, {
      annotation_id: input.annotationId,
      body_md: input.bodyMd ?? null,
      status: input.status ?? null,
      start_line: input.startLine ?? null,
      end_line: input.endLine ?? null,
      hunk_fingerprint: input.hunkFingerprint ?? null,
    });
    this.applyCommittedAnnotationMutation(res.annotation.workspace_id, callTransport, (prev) =>
      sortAnnotations(
        prev.map((item) => (item.id === res.annotation.id ? res.annotation : item)),
      ),
    );
    this.host.notify(
      input.status === "resolved"
        ? "Marked note resolved"
        : input.status === "open"
          ? "Reopened review note"
          : "Updated review note",
    );
    return res.annotation;
  }

  async deleteDiffAnnotation(annotationId: AnnotationId): Promise<void> {
    const targetWsId = this.host.getActiveWorkspaceId();
    const callTransport = this.host.getTransport();
    await callTransport.call(METHOD_ANNOTATION_DELETE, { annotation_id: annotationId });
    if (targetWsId) {
      this.applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) =>
        prev.filter((item) => item.id !== annotationId),
      );
    }
    this.host.notify("Deleted review note");
  }

  async sendAnnotationsBatch(input: SendAnnotationsBatchInput): Promise<AnnotationSendBatchResult> {
    const targetWsId = input.workspaceId ?? this.host.getActiveWorkspaceId();
    if (!targetWsId) {
      throw new Error("Select a workspace before sending review notes");
    }
    if (this.inFlightBatchSendByWs.has(targetWsId)) {
      throw new Error("Sending review notes is already in progress for this workspace.");
    }
    this.inFlightBatchSendByWs.add(targetWsId);
    const callTransport = this.host.getTransport();
    const startThreadId = this.host.getActiveThreadId();
    try {
      const res = await callTransport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id: targetWsId,
        annotation_ids: input.annotationIds,
        target_thread_id: input.targetThreadId,
        extra_note: input.extraNote?.trim() ? input.extraNote.trim() : null,
      });

      // Batch is committed and turn dispatched; advance commit watermark so older in-flight
      // reads cannot regress state, and silently reconcile with the visible pane policy.
      const wasLoaded = this.annLoadedWs === targetWsId;
      const updatedById = new Map(res.annotations.map((ann) => [ann.id, ann]));
      this.applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) =>
        sortAnnotations(prev.map((ann) => updatedById.get(ann.id) ?? ann)),
      );
      if (
        wasLoaded &&
        this.host.getTransport() === callTransport &&
        this.host.getActiveWorkspaceId() === targetWsId
      ) {
        void this.refreshAnnotationsSilent(
          targetWsId,
          callTransport,
          this.isDiffPaneVisible ? "live" : "skip",
        );
      }
      // Do not hijack navigation if the user switched workspaces, switched threads, or opened
      // a new-thread draft while `annotation.send_batch` was in flight.
      if (
        this.host.getTransport() === callTransport &&
        this.host.getActiveWorkspaceId() === targetWsId &&
        !this.host.isComposingNewThread() &&
        this.host.getActiveThreadId() === startThreadId
      ) {
        if (startThreadId && input.targetThreadId !== startThreadId && !this.state.diffReviewOrigin) {
          const startThread = this.host.findThread(startThreadId);
          this.patchState({
            diffReviewOrigin: {
              workspaceId: targetWsId,
              threadId: startThreadId,
              threadTitle: startThread?.title,
              composingNewThread: false,
              scrollTop: this.host.getThreadScrollTop(startThreadId),
            },
          });
        }
        this.host.selectThreadAfterBatch(targetWsId, input.targetThreadId);
      }
      this.host.notify(
        `Sent ${res.sent_count} review ${res.sent_count === 1 ? "note" : "notes"} to thread`,
      );
      return res;
    } catch (err) {
      if (
        err instanceof HarnRpcError &&
        (err.code === RPC_CODE_ANNOTATION_DETACHED ||
          err.structuredKind?.kind === "annotation_detached") &&
        this.host.getTransport() === callTransport &&
        this.host.getActiveWorkspaceId() === targetWsId
      ) {
        await this.fetchDiffAndAnnotations(targetWsId, this.state.diffScope, callTransport, {
          silent: true,
        });
      }
      throw err;
    } finally {
      this.inFlightBatchSendByWs.delete(targetWsId);
    }
  }

  pruneRemoved(
    removedWorkspaceIds: ReadonlySet<WorkspaceId>,
    removedThreadIds: ReadonlySet<ThreadId>,
  ): void {
    const patch: Partial<DiffAnnotationsSnapshot> = {};
    if (this.state.diffReview && removedWorkspaceIds.has(this.state.diffReview.workspaceId)) {
      patch.diffReview = null;
    }
    if (
      this.state.diffReviewOrigin &&
      (removedWorkspaceIds.has(this.state.diffReviewOrigin.workspaceId) ||
        (this.state.diffReviewOrigin.threadId !== null &&
          removedThreadIds.has(this.state.diffReviewOrigin.threadId)))
    ) {
      patch.diffReviewOrigin = null;
    }
    if (
      this.state.pendingTurnJump &&
      (removedWorkspaceIds.has(this.state.pendingTurnJump.workspaceId) ||
        removedThreadIds.has(this.state.pendingTurnJump.threadId))
    ) {
      patch.pendingTurnJump = null;
    }
    if (Object.keys(patch).length > 0) {
      this.patchState(patch);
    }
  }

  private patchState(patch: Partial<DiffAnnotationsSnapshot>): void {
    this.state = { ...this.state, ...patch };
    this.host.onStateChange();
  }

  private async refreshAnnotationsSilent(
    targetWsId: WorkspaceId,
    fetchTransport: RpcTransport,
    reconcile: AnnotationReconcileMode = "live",
  ): Promise<void> {
    const annSeq = ++this.annReqSeq;
    this.latestAnnFetchSeq = annSeq;
    if (reconcile === "live") {
      this.annLiveReconciledWs = targetWsId;
    }
    try {
      const listRes = await fetchTransport.call(METHOD_ANNOTATION_LIST, {
        workspace_id: targetWsId,
        reconcile,
      });
      if (
        this.host.getTransport() !== fetchTransport ||
        this.host.getActiveWorkspaceId() !== targetWsId ||
        annSeq !== this.latestAnnFetchSeq ||
        annSeq < this.latestAnnMutCommitSeq
      ) {
        return;
      }
      this.annLoadedWs = targetWsId;
      this.patchState({
        activeAnnotations: listRes.annotations,
        annotationsError: null,
      });
    } catch {
      if (reconcile === "live" && this.annLiveReconciledWs === targetWsId) {
        this.annLiveReconciledWs = null;
      }
      // Silent follow-up refresh never masks a committed mutation.
    }
  }

  private applyCommittedAnnotationMutation(
    targetWsId: WorkspaceId,
    callTransport: RpcTransport,
    patchFn: (prev: readonly DiffAnnotation[]) => DiffAnnotation[],
  ): void {
    if (
      this.host.getTransport() !== callTransport ||
      this.host.getActiveWorkspaceId() !== targetWsId
    ) {
      return;
    }
    // Advance the commit watermark at commit time so any concurrently started read (including
    // lock-free `reconcile: "skip"` fetches that observed pre-commit rows) is discarded rather
    // than overwriting this committed mutation.
    const commitSeq = ++this.annReqSeq;
    this.latestAnnMutCommitSeq = commitSeq;
    if (this.annLoadedWs === targetWsId) {
      this.patchState({
        activeAnnotations: patchFn(this.state.activeAnnotations),
        annotationsError: null,
      });
    } else {
      void this.refreshAnnotationsSilent(
        targetWsId,
        callTransport,
        this.isDiffPaneVisible ? "live" : "skip",
      );
    }
  }

  // Read-only `workspace.diff` refresh for precision navigation: never calls `annotation.list`
  // so navigating never triggers daemon reconciliation or mutates open annotations.
  private async fetchDiffOnlySilent(
    targetWsId: WorkspaceId,
    targetScope: DiffScope,
    fetchTransport: RpcTransport,
  ): Promise<void> {
    const diffSeq = ++this.diffFetchSeq;
    this.diffDetailRequested = "full";
    this.patchState({ diffRefreshing: true });
    try {
      const diffRes = await fetchTransport.call(METHOD_WORKSPACE_DIFF, {
        workspace_id: targetWsId,
        scope: targetScope,
        detail: "full",
      });
      if (
        this.host.getTransport() !== fetchTransport ||
        this.host.getActiveWorkspaceId() !== targetWsId
      ) {
        return;
      }
      if (diffSeq === this.diffFetchSeq && this.state.diffScope === targetScope) {
        this.patchState({
          activeDiffResult: diffRes,
          diffError: null,
          diffLoading: false,
          diffRefreshing: false,
        });
      }
    } catch (err) {
      if (
        this.host.getTransport() !== fetchTransport ||
        this.host.getActiveWorkspaceId() !== targetWsId
      ) {
        return;
      }
      if (diffSeq === this.diffFetchSeq && this.state.diffScope === targetScope) {
        this.diffDetailRequested = null;
        this.patchState({
          activeDiffResult: null,
          diffError: err instanceof Error ? err.message : "Failed to load workspace diff",
          diffLoading: false,
          diffRefreshing: false,
        });
      }
    }
  }
}
