import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent,
  type RefObject,
} from "react";
import { ArrowUp, ArrowUpRight, Brain, Check, ChevronDown, FileCode2, Square } from "lucide-react";
import type {
  ModelInfo,
  PermissionModeOption,
  ProviderInstance,
  ReasoningEffortOption,
  Thread,
} from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { useWorkbench } from "@/state/workbenchStore";
import { ContextRing } from "./ContextRing";
import { summarizeAutoWorkers } from "@/lib/workerThreads";
import { QueueBand } from "./QueueBand";
import { PromptAttachments } from "./PromptAttachments";
import type { StageDiffJumpInput } from "./ReportedEdits";

type ComposerMenuKind = null | "model" | "effort" | "mode";

/** Thresholds for automatically folding large clipboard pastes into editable chips (spec §5.3). */
const PASTE_FOLD_MIN_LINES = 50;
const PASTE_FOLD_MIN_BYTES = 4096;

function formatReasoningEffortLabel(effort: string): string {
  const key = effort.trim().toLowerCase();
  if (key === "xhigh") return "Extra High";
  if (!key) return "Effort";
  return key.charAt(0).toUpperCase() + key.slice(1);
}

/** Auto-grow height bounds: 2 lines min (42px) up to 8 lines max (168px, capped at 30% viewport). */
const COMPOSER_MIN_HEIGHT_PX = 42;
const COMPOSER_MAX_HEIGHT_PX = 168;

export interface MentionableFile {
  path: string;
  source: "changed" | "recent";
}

interface MentionQuery {
  start: number;
  end: number;
  query: string;
}

function findActiveMention(text: string, caret: number): MentionQuery | null {
  const before = text.slice(0, caret);
  const match = /(?:^|\s)@([^\s@]*)$/.exec(before);
  if (!match) return null;
  const query = match[1] ?? "";
  const atIndex = before.lastIndexOf("@");
  if (atIndex < 0) return null;
  return { start: atIndex, end: caret, query };
}

function utf8ByteLength(text: string): number {
  if (typeof TextEncoder !== "undefined") {
    return new TextEncoder().encode(text).length;
  }
  return text.length;
}

export const Composer = memo(function Composer({
  textareaRef,
  draft,
  setDraft,
  activeThread,
  effectiveProvider,
  effectiveProviderId,
  effectiveModelId,
  effectiveModelInfo,
  effectiveModeId,
  effectiveModeObj,
  nativeModes,
  probingEfforts,
  effortError,
  retryEfforts,
  reasoningEfforts,
  selectedEffort,
  setSelectedEffort,
  configLocked,
  isEnvReadOnly,
  isRunning,
  isBlocked,
  canSend,
  ctxUsed,
  ctxWin,
  mentionableFiles = [],
  userPromptHistory = [],
  onSend,
  onPickModel,
  onPickMode,
  onJumpToDiff,
  onNewDraftFromSelection,
}: {
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  draft: string;
  setDraft: (value: string) => void;
  activeThread: Thread | null;
  effectiveProvider?: ProviderInstance;
  effectiveProviderId: string;
  effectiveModelId: string;
  effectiveModelInfo?: ModelInfo;
  effectiveModeId: string;
  effectiveModeObj?: PermissionModeOption;
  nativeModes: PermissionModeOption[];
  probingEfforts: boolean;
  effortError: string | null;
  retryEfforts: () => void;
  reasoningEfforts: ReasoningEffortOption[];
  selectedEffort: string;
  setSelectedEffort: (effort: string) => void;
  configLocked: boolean;
  isEnvReadOnly: boolean;
  isRunning: boolean;
  isBlocked: boolean;
  canSend: boolean;
  ctxUsed: number | null;
  ctxWin: number | null;
  mentionableFiles?: readonly MentionableFile[];
  userPromptHistory?: readonly string[];
  onSend: () => Promise<void>;
  onPickModel: (providerId: string, modelId: string) => void;
  onPickMode: (modeId: string) => void;
  onJumpToDiff?: (req: StageDiffJumpInput) => void;
  onNewDraftFromSelection?: () => void;
}) {
  const stopTurn = activeThread && "turn_id" in activeThread.status ? activeThread.status.turn_id : null;
  const wb = useWorkbench();
  const selectedEffortLabel =
    reasoningEfforts.find((option) => option.id === selectedEffort)?.label ??
    formatReasoningEffortLabel(selectedEffort);
  const [openMenu, setOpenMenu] = useState<ComposerMenuKind>(null);
  const [caretPos, setCaretPos] = useState(0);
  const [mentionIdx, setMentionIdx] = useState(0);
  const [mentionDismissedAt, setMentionDismissedAt] = useState<number | null>(null);
  const [historyIdx, setHistoryIdx] = useState<number | null>(null);
  const menuHostRef = useRef<HTMLDivElement | null>(null);
  const isComposingRef = useRef(false);

  const closeMenu = useCallback(() => setOpenMenu(null), []);
  const effectiveOpenMenu: ComposerMenuKind =
    configLocked && (openMenu === "model" || openMenu === "mode") ? null : openMenu;
  useClickOutside(menuHostRef, effectiveOpenMenu !== null, closeMenu);
  useEscapeLayer(effectiveOpenMenu !== null, ESCAPE_LAYER_POPOVER, closeMenu);

  // Reset recall, mention & popover state when switching threads or draft keys.
  useEffect(() => {
    setOpenMenu(null);
    setHistoryIdx(null);
    setMentionDismissedAt(null);
    setMentionIdx(0);
  }, [wb.activeDraftKey]);

  useEffect(() => {
    if (configLocked) {
      setOpenMenu((current) => (current === "model" || current === "mode" ? null : current));
    }
  }, [configLocked]);

  // Auto-grow textarea between 2 and 8 lines (capped at 30% of viewport height).
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const viewportCap =
      typeof window !== "undefined" && window.innerHeight > 0
        ? Math.max(COMPOSER_MIN_HEIGHT_PX, Math.round(window.innerHeight * 0.3))
        : COMPOSER_MAX_HEIGHT_PX;
    const maxPx = Math.min(COMPOSER_MAX_HEIGHT_PX, viewportCap);
    el.style.height = "auto";
    const nextHeight = Math.max(COMPOSER_MIN_HEIGHT_PX, Math.min(maxPx, el.scrollHeight || COMPOSER_MIN_HEIGHT_PX));
    el.style.height = `${nextHeight}px`;
  }, [draft, textareaRef]);

  const activeMention = useMemo(() => {
    if (isEnvReadOnly || isBlocked || !wb.activeWorkspaceId) return null;
    const found = findActiveMention(draft, caretPos);
    if (!found || mentionDismissedAt === found.start) return null;
    return found;
  }, [draft, caretPos, isEnvReadOnly, isBlocked, wb.activeWorkspaceId, mentionDismissedAt]);

  const filteredMentions = useMemo(() => {
    if (!activeMention) return [];
    const q = activeMention.query.toLowerCase();
    return mentionableFiles
      .filter((f) => !q || f.path.toLowerCase().includes(q))
      .slice(0, 8);
  }, [activeMention, mentionableFiles]);

  const showMentionPicker = Boolean(activeMention && filteredMentions.length > 0);

  useEffect(() => {
    setMentionIdx(0);
  }, [activeMention?.query, filteredMentions.length]);

  const trimmedDraft = draft.trim();
  const handoffCommandMatch = /^\/handoff(?:\s+([\s\S]*))?$/i.exec(trimmedDraft);
  const isBareHandoffPrefix =
    trimmedDraft.startsWith("/") &&
    !/\s/.test(trimmedDraft) &&
    "/handoff".startsWith(trimmedDraft.toLowerCase());
  const showHandoffSlashHint =
    !showMentionPicker &&
    !wb.composingNewThread &&
    Boolean(activeThread) &&
    !isEnvReadOnly &&
    (handoffCommandMatch !== null || isBareHandoffPrefix);

  const selectMention = useCallback(
    (file: MentionableFile) => {
      if (!activeMention) return;
      const before = draft.slice(0, activeMention.start);
      const after = draft.slice(activeMention.end);
      const nextDraft = `${before}${after.startsWith(" ") ? after.slice(1) : after}`;
      setDraft(nextDraft);
      setCaretPos(before.length);
      setMentionDismissedAt(null);
      wb.addComposerChip({
        kind: "file",
        label: file.path,
        payload: file.path,
        file_path: file.path,
      });
      requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(before.length, before.length);
        }
      });
    },
    [activeMention, draft, setDraft, wb, textareaRef],
  );

  const handlePaste = useCallback(
    (e: ClipboardEvent<HTMLTextAreaElement>) => {
      const pasted = e.clipboardData?.getData("text/plain");
      if (!pasted) return;
      const lineCount = pasted.split(/\r\n|\r|\n/).length;
      const byteCount = utf8ByteLength(pasted);
      if (lineCount >= PASTE_FOLD_MIN_LINES || byteCount >= PASTE_FOLD_MIN_BYTES) {
        e.preventDefault();
        wb.addComposerChip({
          kind: "paste",
          label: `Pasted ${lineCount} lines`,
          payload: pasted,
        });
        wb.notify(`Folded ${lineCount}-line paste into editable chip`);
      }
    },
    [wb],
  );

  const handleKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>) => {
      // Strictly guard CJK / dead-key IME composition (spec §5.3).
      const nativeKeyCode = (e.nativeEvent as unknown as { keyCode?: number }).keyCode;
      if (e.nativeEvent.isComposing || nativeKeyCode === 229 || isComposingRef.current) {
        return;
      }

      // Scoped `@` mention picker keyboard navigation.
      if (showMentionPicker && activeMention) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          setMentionIdx((i) => (i + 1) % filteredMentions.length);
          return;
        }
        if (e.key === "ArrowUp") {
          e.preventDefault();
          setMentionIdx((i) => (i - 1 + filteredMentions.length) % filteredMentions.length);
          return;
        }
        if (e.key === "Enter" || e.key === "Tab") {
          e.preventDefault();
          const chosen = filteredMentions[mentionIdx] ?? filteredMentions[0];
          if (chosen) selectMention(chosen);
          return;
        }
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          setMentionDismissedAt(activeMention.start);
          return;
        }
      }

      // Empty-editor `↑` recall of prior prompts in this thread (spec §5.3).
      if (
        e.key === "ArrowUp" &&
        !e.shiftKey &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        userPromptHistory.length > 0
      ) {
        const el = e.currentTarget;
        const atStart = el.selectionStart === 0 && el.selectionEnd === 0;
        if (draft === "" || (historyIdx !== null && atStart)) {
          e.preventDefault();
          const nextIdx =
            historyIdx === null
              ? userPromptHistory.length - 1
              : Math.max(0, historyIdx - 1);
          const recalled = userPromptHistory[nextIdx];
          if (recalled !== undefined) {
            setHistoryIdx(nextIdx);
            setDraft(recalled);
          }
          return;
        }
      }

      if (
        e.key === "ArrowDown" &&
        historyIdx !== null &&
        !e.shiftKey &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey
      ) {
        const el = e.currentTarget;
        if (el.selectionStart === draft.length && el.selectionEnd === draft.length) {
          e.preventDefault();
          if (historyIdx >= userPromptHistory.length - 1) {
            setHistoryIdx(null);
            setDraft("");
          } else {
            const nextIdx = historyIdx + 1;
            setHistoryIdx(nextIdx);
            setDraft(userPromptHistory[nextIdx] ?? "");
          }
          return;
        }
      }

      // Block held-key auto-repeat from double-sending.
      if (e.key === "Enter" && e.repeat) {
        if (!e.shiftKey) e.preventDefault();
        return;
      }

      // Cmd/Ctrl+Enter alternate send shortcut.
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        e.preventDefault();
        if (canSend) {
          void onSend();
        }
        return;
      }

      // Default: Enter sends / Shift+Enter inserts newline (spec §5.3).
      if (e.key === "Enter" && !e.shiftKey && !e.altKey) {
        if (showHandoffSlashHint && handoffCommandMatch && activeThread) {
          e.preventDefault();
          setDraft("");
          wb.setActiveModal({
            kind: "hand_off",
            threadId: activeThread.id,
            prefillInstruction: handoffCommandMatch[1]?.trim() || undefined,
          });
          return;
        }
        if (isRunning && activeThread?.status.state !== "running") return;
        e.preventDefault();
        if (canSend) {
          void onSend();
        }
      }
    },
    [
      showMentionPicker,
      activeMention,
      filteredMentions,
      mentionIdx,
      selectMention,
      userPromptHistory,
      draft,
      historyIdx,
      setDraft,
      isRunning,
      canSend,
      onSend,
      showHandoffSlashHint,
      handoffCommandMatch,
      activeThread,
      wb,
    ],
  );

  return (
    <div className="harn-stage-gutter shrink-0 pb-4 pt-1">
      {showMentionPicker && (
        <div
          role="listbox"
          aria-label="Mention workspace file"
          className="harn-stage-col mb-1.5 flex flex-col gap-0.5 rounded-[10px] p-1.5 text-[12.5px]"
          style={{
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <div
            className="flex items-center justify-between px-2 py-1 text-[11px]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <span>Workspace files</span>
            <span className="harn-mono">Path only</span>
          </div>
          {filteredMentions.map((file, idx) => {
            const active = idx === mentionIdx;
            return (
              <button
                key={file.path}
                type="button"
                role="option"
                aria-selected={active}
                onMouseDown={(e) => {
                  e.preventDefault();
                  selectMention(file);
                }}
                className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-[6px] px-2 py-1.5 text-left hover:bg-[var(--harn-hover)]"
                style={{
                  background: active ? "var(--harn-active)" : "transparent",
                  color: "var(--harn-fg)",
                }}
              >
                <span className="harn-mono inline-flex min-w-0 items-center gap-1.5 truncate text-[12px]">
                  <FileCode2 size={12} className="shrink-0" style={{ color: "var(--harn-fg-muted)" }} />
                  <span className="truncate">{file.path}</span>
                </span>
                <span className="harn-mono shrink-0 text-[10.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                  {file.source === "changed" ? "changed" : "recent"}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {showHandoffSlashHint && activeThread && (
        <div
          className="harn-stage-col mb-1.5 flex items-center justify-between rounded-[10px] px-3 py-1.5 text-[12.5px]"
          style={{
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <button
            type="button"
            onClick={() => {
              const match = /^\/handoff(?:\s+([\s\S]*))?$/i.exec(draft.trim());
              setDraft("");
              wb.setActiveModal({
                kind: "hand_off",
                threadId: activeThread.id,
                prefillInstruction: match?.[1]?.trim() || undefined,
              });
            }}
            className="flex w-full cursor-pointer items-center justify-between text-left"
          >
            <span className="inline-flex items-center gap-2">
              <code
                className="harn-mono rounded-[4px] px-1.5 py-0.5 text-[11.5px]"
                style={{ background: "var(--harn-elevated-2)", color: "var(--harn-fg)" }}
              >
                /handoff
              </code>
              <span style={{ color: "var(--harn-fg-2)" }}>
                Export snapshot and continue this thread in another agent
              </span>
            </span>
            <span className="harn-mono text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
              {handoffCommandMatch ? "Enter ↵" : "Click"}
            </span>
          </button>
        </div>
      )}

      <div
        className="harn-stage-col flex flex-col gap-2 rounded-[14px] px-3.5 py-2.5"
        style={{
          background: "var(--harn-composer-bg)",
          border: "1px solid var(--harn-border-strong)",
          boxShadow: "var(--harn-composer-shadow)",
        }}
      >
        {activeThread && wb.activeQueue && wb.activeQueue.items.length > 0 && (
          <QueueBand
            key={activeThread.id}
            threadId={activeThread.id}
            queue={wb.activeQueue}
            readOnly={isEnvReadOnly}
            waitingForWorkers={summarizeAutoWorkers(wb.workerBatches[activeThread.id]).hasWaitingAutoWorkers}
          />
        )}
        {wb.composerChips.length > 0 && (
          <PromptAttachments
            items={wb.composerChips}
            maxVisible={4}
            editable
            onRemove={wb.removeComposerChip}
            onUpdatePayload={wb.updateComposerChipPayload}
            onJumpToDiff={onJumpToDiff}
          />
        )}

        <textarea
          ref={textareaRef}
          rows={2}
          value={draft}
          disabled={isEnvReadOnly || isBlocked || !wb.activeWorkspaceId}
          onCompositionStart={() => {
            isComposingRef.current = true;
          }}
          onCompositionEnd={() => {
            isComposingRef.current = false;
          }}
          onChange={(e) => {
            setHistoryIdx(null);
            setMentionDismissedAt(null);
            setDraft(e.target.value);
            setCaretPos(e.target.selectionStart ?? e.target.value.length);
          }}
          onSelect={(e) => {
            setCaretPos(e.currentTarget.selectionStart ?? 0);
          }}
          onPaste={handlePaste}
          onKeyDown={handleKeyDown}
          placeholder={
            wb.connectionState !== "connected"
              ? "Waiting for local harnd connection..."
              : !wb.activeWorkspaceId
                ? "Add a local project & workspace to begin..."
                : !effectiveProvider && !activeThread
                  ? "Add a provider account to send a prompt..."
                  : isEnvReadOnly
                    ? "Environment disconnected (read-only)..."
                    : isBlocked
                      ? "Resolve the pending decision above to continue..."
                      : activeThread?.status.state === "running"
                        ? "Add another instruction…"
                        : isRunning
                          ? "Draft your next message while agent runs..."
                          : `Ask ${effectiveProvider?.settings.label ?? "agent"} in ${wb.activeWorkspace?.branch_or_change ?? "workspace"}...`
          }
          className="harn-scroll min-h-[42px] w-full resize-none overflow-y-auto bg-transparent text-[14px] leading-[21px] outline-none disabled:opacity-55"
          style={{ color: "var(--harn-fg)" }}
        />

        <div className="flex items-center justify-between gap-2">
          <div ref={menuHostRef} className="relative flex flex-wrap items-center gap-1">
            {/* 1. Model & Account Pill */}
            <div className="relative">
              <button
                type="button"
                disabled={configLocked}
                onClick={() => !configLocked && setOpenMenu(effectiveOpenMenu === "model" ? null : "model")}
                aria-expanded={effectiveOpenMenu === "model"}
                title={
                  configLocked
                    ? "Persisted thread model & account are fixed in Gate 1 (start a new thread to change)"
                    : "Select provider and model"
                }
                className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[12.5px] font-medium transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)] disabled:cursor-default disabled:opacity-75 disabled:hover:bg-transparent"
                style={{
                  background: effectiveOpenMenu === "model" ? "var(--harn-hover)" : "transparent",
                  color: "var(--harn-fg-2)",
                }}
              >
                <span>
                  {effectiveModelInfo?.display_name ??
                    (effectiveModelId ||
                      (configLocked ? "Default model" : effectiveProvider?.settings.label) ||
                      "Model")}
                </span>
                {!configLocked && <ChevronDown size={12} style={{ opacity: 0.7 }} />}
              </button>

              {effectiveOpenMenu === "model" && (
                <div
                  role="menu"
                  aria-label="Select provider and model"
                  className="harn-scroll absolute bottom-9 left-0 z-40 flex max-h-[280px] w-[260px] flex-col gap-1 overflow-y-auto rounded-[10px] p-1.5"
                  style={{
                    background: "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-strong)",
                    boxShadow: "var(--harn-popover-shadow)",
                  }}
                >
                  {wb.providerInstances.length === 0 && (
                    <div
                      className="flex flex-col gap-1.5 p-2 text-[12px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      <span>No provider accounts configured.</span>
                      <button
                        type="button"
                        onClick={() => {
                          setOpenMenu(null);
                          wb.setActiveModal({
                            kind: "settings",
                            tab: "providers",
                            addingProvider: true,
                          });
                        }}
                        className="h-7 w-full cursor-pointer rounded-[6px] px-2.5 text-[12px] font-medium"
                        style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                      >
                        + Add provider account
                      </button>
                    </div>
                  )}

                  {wb.providerInstances.map((inst) => {
                    const h = wb.providerHealthById[inst.id]?.health;
                    const models = h?.state === "healthy" ? h.models : [];
                    const unavailable = h?.state === "unavailable";
                    const unauth =
                      h?.state === "healthy" && h.auth.state === "unauthenticated";
                    const isCrossDriverHandoff =
                      !wb.composingNewThread &&
                      Boolean(activeThread) &&
                      Boolean(effectiveProvider) &&
                      inst.driver_kind !== effectiveProvider?.driver_kind &&
                      !unauth;
                    return (
                      <div key={inst.id} className="flex flex-col gap-0.5">
                        <div
                          className="flex items-center justify-between px-2 py-1 text-[11px] font-medium"
                          style={{ color: "var(--harn-fg-muted)" }}
                        >
                          <span>{inst.settings.label}</span>
                          {unavailable ? (
                            <span style={{ color: "var(--harn-error-fg)" }}>Unavailable</span>
                          ) : unauth ? (
                            <span style={{ color: "var(--harn-decision-fg)" }}>Login needed</span>
                          ) : isCrossDriverHandoff ? (
                            <span className="inline-flex items-center gap-0.5">
                              Hand off
                              <ArrowUpRight size={10} />
                            </span>
                          ) : null}
                        </div>
                        {models.length > 0 ? (
                          models.map((m) => {
                            const selected =
                              inst.id === effectiveProviderId && m.id === effectiveModelId;
                            return (
                              <button
                                key={`${inst.id}_${m.id}`}
                                type="button"
                                onClick={() => {
                                  onPickModel(inst.id, m.id);
                                  setOpenMenu(null);
                                }}
                                className="flex cursor-pointer items-center justify-between rounded-[6px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                                style={{
                                  background: selected ? "var(--harn-active)" : "transparent",
                                  color: "var(--harn-fg)",
                                  opacity: unauth ? 0.65 : 1,
                                }}
                              >
                                <span>{m.display_name}</span>
                                {selected && <Check size={12} />}
                              </button>
                            );
                          })
                        ) : (
                          <button
                            type="button"
                            onClick={() => {
                              onPickModel(inst.id, "");
                              setOpenMenu(null);
                            }}
                            className="flex cursor-pointer items-center justify-between rounded-[6px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                            style={{
                              background:
                                inst.id === effectiveProviderId
                                  ? "var(--harn-active)"
                                  : "transparent",
                              color: "var(--harn-fg)",
                              opacity: unavailable || unauth ? 0.65 : 1,
                            }}
                          >
                            <span>{unavailable ? "Driver unavailable" : "Default model"}</span>
                            {inst.id === effectiveProviderId && <Check size={12} />}
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>

            {/* 2. Reasoning Effort Pill (per-turn override when advertised by active model) */}
            {probingEfforts && (effortError ? (
              <button type="button" onClick={retryEfforts} title={effortError}
                className="cursor-pointer px-2 text-xs text-[var(--harn-fg-2)]">
                Effort unavailable · Retry
              </button>
            ) : (
              <span role="status" className="px-2 text-xs text-[var(--harn-fg-3)]">Loading effort…</span>
            ))}
            {reasoningEfforts.length > 0 && (
              <div className="relative">
                <button
                  type="button"
                  onClick={() => setOpenMenu(effectiveOpenMenu === "effort" ? null : "effort")}
                  aria-expanded={effectiveOpenMenu === "effort"}
                  aria-label={`Reasoning effort: ${selectedEffortLabel}`}
                  title="Reasoning effort (applies to next turn)"
                  className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[12.5px] font-medium transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
                  style={{
                    background: effectiveOpenMenu === "effort" ? "var(--harn-hover)" : "transparent",
                    color: "var(--harn-fg-2)",
                  }}
                >
                  <Brain size={12} style={{ opacity: 0.75 }} />
                  <span>{selectedEffortLabel}</span>
                  <ChevronDown size={12} style={{ opacity: 0.7 }} />
                </button>

                {effectiveOpenMenu === "effort" && (
                  <div
                    role="menu"
                    aria-label="Reasoning effort"
                    className="harn-scroll absolute bottom-9 left-0 z-40 flex max-h-[260px] w-[156px] flex-col gap-0.5 overflow-y-auto rounded-[10px] p-1"
                    style={{
                      background: "var(--harn-canvas)",
                      border: "1px solid var(--harn-border-strong)",
                      boxShadow: "var(--harn-popover-shadow)",
                    }}
                  >
                    {reasoningEfforts.map((option) => (
                      <button
                        key={option.id}
                        type="button"
                        onClick={() => {
                          setSelectedEffort(option.id);
                          setOpenMenu(null);
                        }}
                        className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                        style={{ color: "var(--harn-fg)" }}
                      >
                        <span>{option.label ?? formatReasoningEffortLabel(option.id)}</span>
                        {selectedEffort === option.id && <Check size={12} />}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}

            {/* 3. Permission Mode Pill */}
            <div className="relative">
              <button
                type="button"
                disabled={configLocked}
                onClick={() => !configLocked && setOpenMenu(effectiveOpenMenu === "mode" ? null : "mode")}
                aria-expanded={effectiveOpenMenu === "mode"}
                title={
                  configLocked
                    ? "Persisted thread permission mode is fixed in Gate 1 (start a new thread to change)"
                    : "Driver-native permission modes"
                }
                className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[12.5px] font-medium transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)] disabled:cursor-default disabled:opacity-75 disabled:hover:bg-transparent"
                style={{
                  background: effectiveOpenMenu === "mode" ? "var(--harn-hover)" : "transparent",
                  color: "var(--harn-fg-2)",
                }}
              >
                <span>{effectiveModeObj?.label ?? (effectiveModeId || "Default")}</span>
                {!configLocked && <ChevronDown size={12} style={{ opacity: 0.7 }} />}
              </button>

              {effectiveOpenMenu === "mode" && (
                <div
                  role="menu"
                  aria-label="Permission mode"
                  className="absolute bottom-9 left-0 z-40 flex w-[256px] flex-col gap-0.5 rounded-[10px] p-1.5"
                  style={{
                    background: "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-strong)",
                    boxShadow: "var(--harn-popover-shadow)",
                  }}
                >
                  {nativeModes.map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      onClick={() => {
                        onPickMode(m.id);
                        setOpenMenu(null);
                      }}
                      className="flex cursor-pointer flex-col gap-0.5 rounded-[6px] px-2.5 py-1.5 text-left hover:bg-[var(--harn-hover)]"
                      style={{
                        background: m.id === effectiveModeId ? "var(--harn-active)" : "transparent",
                      }}
                    >
                      <div className="flex items-center justify-between text-[12.5px] font-medium">
                        <span>{m.label}</span>
                        {m.id === effectiveModeId && <Check size={12} />}
                      </div>
                      {m.description && (
                        <div className="text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                          {m.description}
                        </div>
                      )}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2">
            {activeThread && (
              <ContextRing
                thread={activeThread}
                ctxUsed={ctxUsed}
                ctxWin={ctxWin}
                onNewDraftFromSelection={onNewDraftFromSelection}
              />
            )}

            {isRunning ? (
              <div className="flex items-center gap-1.5">
                {activeThread?.status.state === "running" ? (
                  <button
                    type="button"
                    disabled={!canSend}
                    onClick={() => void onSend()}
                    aria-label="Queue next"
                    title={wb.activeQueue?.paused ? "Add to paused queue" : "Run after this turn succeeds"}
                    className="inline-flex h-[30px] cursor-pointer items-center gap-1.5 whitespace-nowrap rounded-[8px] bg-[var(--harn-ink-bg)] px-2.5 text-[12px] font-medium text-[var(--harn-ink-fg)] hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
                  >
                    Queue next <span aria-hidden="true">↵</span>
                  </button>
                ) : (
                  <span className="harn-mono text-[11px] text-[var(--harn-fg-muted)]">Draft</span>
                )}
                {activeThread && (
                  <button
                    type="button"
                    disabled={!stopTurn}
                    onClick={() => { if (stopTurn) void wb.cancelTurn(activeThread.id, stopTurn); }}
                    title="Stop running turn (Esc twice)"
                    aria-label="Stop"
                    className="inline-flex h-[30px] w-[30px] cursor-pointer items-center justify-center rounded-[8px] transition-[background-color,transform] duration-100 active:scale-95 hover:bg-[var(--harn-hover)]"
                    style={{
                      background: "var(--harn-elevated-2)",
                      border: "1px solid var(--harn-border-strong)",
                      color: "var(--harn-fg)",
                    }}
                  >
                    <Square size={10} fill="currentColor" />
                  </button>
                )}
              </div>
            ) : (
              <button
                type="button"
                disabled={!canSend}
                onClick={() => void onSend()}
                title="Send message (Enter · Shift+Enter for newline)"
                aria-label="Send message"
                className="inline-flex h-[30px] w-[30px] cursor-pointer items-center justify-center rounded-full transition-[opacity,transform] duration-100 hover:opacity-90 active:scale-95 disabled:cursor-not-allowed disabled:opacity-35"
                style={{
                  background: "var(--harn-ink-bg)",
                  color: "var(--harn-ink-fg)",
                }}
              >
                <ArrowUp size={15} strokeWidth={2.2} />
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
});
