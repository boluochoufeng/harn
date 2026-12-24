import { useCallback, useEffect, useState } from "react";
import type { ModelInfo, PermissionModeOption, ProbeFreshness, ReasoningEffortOption } from "@/generated/protocol";
import { driverDescriptor, driverDisplayName, isRateLimited, usesSessionScopedEffort } from "@/lib/driver";
import type { WorkbenchContextValue } from "@/state/types";

const EMPTY_MODES: PermissionModeOption[] = [];
const EMPTY_MODELS: ModelInfo[] = [];
const EMPTY_EFFORTS: ReasoningEffortOption[] = [];

export function useStageComposerConfig(wb: WorkbenchContextValue) {
  const { probeModel, updateThreadLocalConfig, notify, setActiveModal } = wb;
  const isComposingNew =
    wb.composingNewThread || (Boolean(wb.activeWorkspaceId) && !wb.activeThread);
  const activeThread = isComposingNew ? null : wb.activeThread;
  const activeThreadId = activeThread?.id ?? null;
  const [effortChoice, setEffortChoice] = useState<{ value: string } | null>(null);
  const { draftAccount, selectDraftAccount: setNewDraftProviderId } = wb;
  const newDraftProviderId = draftAccount.kind === "selected" ? draftAccount.id : "";
  const [modelChoice, setModelChoice] = useState<{ providerId: string; modelId: string } | null>(null);
  const newDraftModelId = modelChoice?.providerId === newDraftProviderId ? modelChoice.modelId : "";
  const [draftModeOverride, setDraftModeOverride] = useState<{
    providerId: string;
    modeId: string;
  } | null>(null);

  useEffect(() => {
    if (!isComposingNew || draftAccount.kind === "removed") return;
    const first = wb.providerInstances[0];
    if (draftAccount.kind === "unselected" && first) setNewDraftProviderId(first.id);
  }, [isComposingNew, draftAccount, setNewDraftProviderId, wb.providerInstances]);

  const effectiveProviderId = isComposingNew
    ? newDraftProviderId
    : activeThread?.provider_instance_id ?? "";
  const effectiveProvider = wb.providerInstances.find((p) => p.id === effectiveProviderId);
  const effectiveHealth = effectiveProvider
    ? wb.providerHealthById[effectiveProvider.id]?.health
    : undefined;
  const nativeModes =
    effectiveHealth?.state === "healthy" ? effectiveHealth.allowed_permission_modes : EMPTY_MODES;
  const nativeModels = effectiveHealth?.state === "healthy" ? effectiveHealth.models : EMPTY_MODELS;
  const defaultModel = nativeModels.find((m) => m.is_default) ?? nativeModels[0];
  const effectiveModelId = isComposingNew
    ? newDraftModelId || defaultModel?.id || ""
    : activeThread?.model_id ?? defaultModel?.id ?? "";
  const catalogModel =
    nativeModels.find((m) => m.id === effectiveModelId) ??
    (isComposingNew || !activeThread?.model_id ? defaultModel : undefined);
  const sessionModel = activeThreadId ? wb.sessionModels[activeThreadId] : null;
  const effectiveModelInfo = sessionModel ?? catalogModel;
  const needsProbe =
    effectiveProvider != null &&
    driverDescriptor(effectiveProvider.driver_kind).model_probe === "per_model" &&
    !sessionModel &&
    catalogModel?.reasoning_efforts.state === "requires_model_probe";
  const [probeFailure, setProbeFailure] = useState<{ model: ModelInfo; message: string } | null>(null);
  const [retryProbeModel, setRetryProbeModel] = useState<ModelInfo | null>(null);
  const probeError = needsProbe && probeFailure?.model === catalogModel ? probeFailure.message : null;
  const retryEfforts = useCallback(() => {
    setProbeFailure(null);
    setRetryProbeModel(catalogModel ?? null);
  }, [catalogModel]);
  useEffect(() => {
    if (!needsProbe || !catalogModel || probeError) return;
    let cancelled = false;
    const freshness: ProbeFreshness =
      retryProbeModel === catalogModel ? "force_refresh" : "cached_or_probe";
    void probeModel(effectiveProviderId, catalogModel, { freshness })
      .then(() => {
        if (!cancelled) {
          setRetryProbeModel((current) => (current === catalogModel ? null : current));
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setProbeFailure({
            model: catalogModel,
            message: err instanceof Error ? err.message : "Failed to load reasoning levels",
          });
        }
      });
    return () => { cancelled = true; };
  }, [probeModel, needsProbe, effectiveProviderId, catalogModel, probeError, retryProbeModel]);

  const catalog = effectiveModelInfo?.reasoning_efforts;
  const reasoningEfforts = catalog?.state === "supported" ? catalog.options : EMPTY_EFFORTS;
  const defaultEffort = catalog?.state === "supported" ? catalog.default : undefined;
  const sessionScopedEffort = Boolean(
    effectiveProvider && usesSessionScopedEffort(effectiveProvider.driver_kind),
  );
  useEffect(() => {
    if (effortChoice && !reasoningEfforts.some((option) => option.id === effortChoice.value)) setEffortChoice(null);
  }, [reasoningEfforts, effortChoice]);
  useEffect(() => {
    if (sessionScopedEffort) setEffortChoice(null);
  }, [activeThreadId, effectiveProviderId, effectiveModelId, sessionScopedEffort]);
  // A new thread can appear while its first message is still in flight.
  const selectedEffort = effortChoice?.value ?? (sessionScopedEffort ? wb.pendingSend?.reasoningEffort : undefined) ?? "";
  const effectiveEffort =
    reasoningEfforts.find((option) => option.id === selectedEffort)?.id ??
    reasoningEfforts.find((option) => option.id === defaultEffort)?.id ??
    reasoningEfforts[0]?.id;
  const queueForTurn = activeThread?.status.state === "running" ? activeThread.status.turn_id : undefined;
  // Queued turns keep the displayed choice. Direct turns can inherit effort from the live session.
  const effortOverride =
    sessionScopedEffort && !effortChoice && !queueForTurn
      ? undefined
      : effectiveEffort;
  const explicitDraftMode =
    draftModeOverride && draftModeOverride.providerId === effectiveProviderId
      ? draftModeOverride.modeId
      : undefined;
  const resolvedDefaultMode =
    effectiveHealth?.state === "healthy" ? effectiveHealth.default_permission_mode ?? undefined : undefined;
  const effectiveModeId = isComposingNew
    ? explicitDraftMode ?? resolvedDefaultMode ?? ""
    : activeThread?.permission_mode ?? resolvedDefaultMode ?? "";
  const effectiveModeObj = nativeModes.find((m) => m.id === effectiveModeId);

  const driverDisplayLabel = effectiveProvider ? driverDisplayName(effectiveProvider.driver_kind) : "agent";

  const isSelectedUnauth =
    effectiveHealth?.state === "healthy" && effectiveHealth.auth.state === "unauthenticated";
  const isRunning = Boolean(queueForTurn || wb.pendingSend);
  const isBlocked = activeThread?.status.state === "needs_decision";

  const alternateSameDriver = wb.providerInstances.find(
    (inst) =>
      effectiveProvider &&
      inst.driver_kind === effectiveProvider.driver_kind &&
      inst.id !== effectiveProvider.id &&
      !isRateLimited(wb.quotasById[inst.id]?.state),
  );

  const configLocked = !wb.hasExtensions && !isComposingNew && Boolean(activeThread);

  const handlePickModel = useCallback(
    (providerId: string, modelId: string) => {
      const prov = wb.providerInstances.find((p) => p.id === providerId);

      if (isComposingNew) {
        setNewDraftProviderId(providerId);
        setModelChoice({ providerId, modelId });
        setDraftModeOverride((current) =>
          current && current.providerId === providerId ? current : null,
        );
      } else if (activeThread) {
        if (!wb.hasExtensions) {
          notify(
            "Existing thread model and account are fixed in Gate 1; start a new thread to switch",
          );
          return;
        }
        if (prov && effectiveProvider && prov.driver_kind !== effectiveProvider.driver_kind) {
          setActiveModal({
            kind: "hand_off",
            threadId: activeThread.id,
            prefillProviderId: providerId,
          });
          return;
        }
        updateThreadLocalConfig(activeThread.id, {
          provider_instance_id: providerId,
          model_id: modelId,
        });
      }
    },
    [
      wb.providerInstances,
      wb.hasExtensions,
      isComposingNew,
      activeThread,
      effectiveProvider,
      notify,
      setActiveModal,
      updateThreadLocalConfig,
    ],
  );

  const handlePickMode = useCallback(
    (modeId: string) => {
      if (isComposingNew) {
        if (effectiveProviderId) {
          setDraftModeOverride({ providerId: effectiveProviderId, modeId });
        }
      } else if (activeThread) {
        if (!wb.hasExtensions) {
          notify(
            "Existing thread permission mode is fixed in Gate 1; start a new thread to change it",
          );
          return;
        }
        updateThreadLocalConfig(activeThread.id, { permission_mode: modeId });
      }
    },
    [
      isComposingNew,
      effectiveProviderId,
      activeThread,
      wb.hasExtensions,
      notify,
      updateThreadLocalConfig,
    ],
  );

  const setSelectedEffort = useCallback((value: string) => setEffortChoice({ value }), []);
  const clearSentEffort = useCallback(() => {
    if (sessionScopedEffort && effortChoice) {
      // A later pick, even of the same level, belongs to the next message.
      setEffortChoice((current) => current === effortChoice ? null : current);
    }
  }, [sessionScopedEffort, effortChoice]);

  return {
    activeThread,
    isComposingNew,
    driverDisplayLabel,
    alternateSameDriver,
    effectiveHealth,
    isSelectedUnauth,
    queueForTurn,
    effortOverride,
    clearSentEffort,
    composerConfig: {
      effectiveProvider,
      effectiveProviderId,
      effectiveModelId,
      effectiveModelInfo,
      effectiveModeId,
      effectiveModeObj,
      nativeModes,
      probingEfforts: needsProbe,
      effortError: probeError,
      retryEfforts,
      reasoningEfforts,
      selectedEffort: effectiveEffort ?? "",
      setSelectedEffort,
      configLocked,
      isRunning,
      isBlocked,
      onPickModel: handlePickModel,
      onPickMode: handlePickMode,
    },
  };
}
