//! Defines cross-agent worker dispatch, result delivery and the associated RPC contract.

use std::num::NonZeroU8;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    DriverKind, ModelInfo, ProviderInstanceId, QuotaAvailability, ThreadId, TurnId, WorkerBatchId,
    WorkerRunId, WorkspaceId,
};

/// Distinguishes worker lineage from ordinary hand-offs even after the parent is deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadRole {
    /// Starts a dispatch tree.
    #[default]
    User,
    /// Preserves the depth assigned at dispatch.
    Worker {
        /// Counts worker edges from the root.
        dispatch_depth: NonZeroU8,
    },
}

impl ThreadRole {
    /// Counts worker edges from the root, excluding hand-offs.
    #[must_use]
    pub const fn dispatch_depth(self) -> u8 {
        match self {
            Self::User => 0,
            Self::Worker { dispatch_depth } => dispatch_depth.get(),
        }
    }

    /// Identifies threads created by dispatch.
    #[must_use]
    pub const fn is_worker(self) -> bool {
        matches!(self, Self::Worker { .. })
    }

    /// Checks whether a child would fit within the configured depth limit.
    #[must_use]
    pub const fn can_dispatch_workers(self, max_depth: u8) -> bool {
        self.dispatch_depth() < max_depth
    }
}

/// Describes one assignment in caller order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerTaskSpec {
    /// Selects the provider or conversation.
    pub target: WorkerTaskTarget,
    /// Supplies the instructions for this turn.
    pub brief: String,
    /// Lists workspace-relative paths relevant to the assignment.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Overrides the model's default reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
}

/// Selects exactly one way to start a worker turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "target", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerTaskTarget {
    /// Opens a conversation on the selected account.
    NewThread {
        /// Identifies the account to launch.
        provider_instance_id: ProviderInstanceId,
        /// Overrides the account's default model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        model_id: Option<String>,
    },
    /// Continues a previous assignment in its original conversation.
    ExistingWorker {
        /// Identifies the child to reuse.
        worker_thread_id: ThreadId,
    },
}

/// Scopes idempotency to the initiating turn or to explicit requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DispatchOrigin {
    /// Records the parent turn that issued the tool call.
    AgentTurn {
        /// Identifies the initiating turn.
        source_turn_id: TurnId,
    },
    /// Records a direct request outside a turn.
    Explicit,
}

/// Keeps the account's display information after deletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerProviderSnapshot {
    /// Links to the account while it exists.
    pub instance_id: Option<ProviderInstanceId>,
    /// Identifies the driver at dispatch.
    pub driver_kind: DriverKind,
    /// Preserves the original display name.
    pub label: String,
}

/// Tracks settlement and subsequent delivery independently of thread status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerRunStatus {
    /// Reserves a child turn until it settles.
    Running,
    /// Retains a result through delivery attempts.
    Settled {
        /// Records the child's terminal result.
        outcome: WorkerRunOutcome,
        /// Records settlement in Unix milliseconds.
        settled_at_ms: i64,
        /// Tracks consumption by the parent.
        delivery: WorkerDeliveryState,
    },
}

/// Records the immutable result of one worker turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerRunOutcome {
    /// Reports a successful turn, including turns without text.
    Completed {
        /// Preserves the bounded answer or the reason it is absent.
        summary: WorkerResultSummary,
        /// Aggregates committed usage deltas when available.
        usage: Option<WorkerTurnUsage>,
    },
    /// Reports a launch or execution failure.
    Failed {
        /// Identifies the error category.
        code: String,
        /// Explains the failure to the caller.
        message: String,
    },
    /// Records who stopped the assignment.
    Cancelled {
        /// Identifies the cancellation path.
        reason: WorkerCancelReason,
    },
}

/// Distinguishes missing output following denial from ordinary empty output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerResultSummary {
    /// Contains the final answer within the result budget.
    Text {
        /// Carries the retained answer.
        text: String,
        /// Indicates that the answer exceeded the budget.
        truncated: bool,
    },
    /// Records a turn that produced no answer after tool denial.
    EmptyAfterDenial {
        /// Counts denied tool calls in this turn.
        denied_tool_count: u32,
    },
    /// Records a turn without an answer or denial.
    Empty,
}

/// Tracks the delivery attempt that owns a settled result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerDeliveryState {
    /// Awaits a wake turn.
    Pending,
    /// Reserves the result before submission.
    Claimed {
        /// Identifies the turn preparing to send.
        parent_turn_id: TurnId,
    },
    /// Requires explicit confirmation before replay.
    UncertainDelivery {
        /// Identifies the attempt whose submission could not be confirmed.
        parent_turn_id: TurnId,
    },
    /// Confirms provider acceptance of the wake prompt.
    Submitted {
        /// Identifies the consuming turn.
        parent_turn_id: TurnId,
    },
}

/// Controls when the parent receives results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerWakeMode {
    /// Wakes the parent after the batch settles.
    Auto,
    /// Waits for an explicit wake request.
    Manual,
}

/// Controls whether an account accepts dispatches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerAccess {
    /// Allows new assignments.
    Enabled,
    /// Rejects new assignments.
    Disabled,
}

/// Controls automatic delivery for a parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutoWakeHold {
    /// Suspends automatic delivery.
    Hold,
    /// Allows scheduling to resume.
    Clear,
}

/// Identifies the operation that cancelled a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerCancelReason {
    /// Stops the entire group.
    UserStopAll,
    /// Stops an individual assignment.
    WorkerCancel,
    /// Tears down a workspace.
    WorkspaceRemoved,
    /// Removes the dispatching thread.
    ParentRemoved,
}

/// Classifies a result in a wake event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerOutcomeKind {
    /// Reports success.
    Completed,
    /// Reports failure.
    Failed,
    /// Reports cancellation.
    Cancelled,
}

/// Names the `provider.set_worker_access` RPC.
pub const METHOD_PROVIDER_SET_WORKER_ACCESS: &str = "provider.set_worker_access";

/// Names the `worker.list_targets` RPC.
pub const METHOD_WORKER_LIST_TARGETS: &str = "worker.list_targets";

/// Names the `worker.dispatch` RPC.
pub const METHOD_WORKER_DISPATCH: &str = "worker.dispatch";

/// Names the `worker.status` RPC.
pub const METHOD_WORKER_STATUS: &str = "worker.status";

/// Names the `worker.cancel` RPC.
pub const METHOD_WORKER_CANCEL: &str = "worker.cancel";

/// Names the `worker.wake_now` RPC.
pub const METHOD_WORKER_WAKE_NOW: &str = "worker.wake_now";

/// Names the `worker.stop_all` RPC.
pub const METHOD_WORKER_STOP_ALL: &str = "worker.stop_all";

/// Aggregates committed token deltas for one child turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerTurnUsage {
    /// Counts input tokens across requests.
    pub input_tokens: u64,
    /// Counts generated tokens across requests.
    pub output_tokens: u64,
}

/// Projects one assignment independently of later turns on the same child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerRunSummary {
    /// Identifies this assignment.
    pub run_id: WorkerRunId,
    /// Links to the child while it exists.
    pub worker_thread_id: Option<ThreadId>,
    /// Retains the original turn even after settlement.
    pub child_turn_id: TurnId,
    /// Preserves the account at dispatch.
    pub provider: WorkerProviderSnapshot,
    /// Contains the assignment instructions.
    pub brief: String,
    /// Reports progress and delivery.
    pub status: WorkerRunStatus,
    /// Records dispatch in Unix milliseconds.
    pub created_at_ms: i64,
}

/// Groups assignments in their original order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerBatchSummary {
    /// Identifies the dispatch.
    pub batch_id: WorkerBatchId,
    /// Identifies the conversation receiving the results.
    pub parent_thread_id: ThreadId,
    /// Routes the batch by the parent's workspace.
    pub workspace_id: WorkspaceId,
    /// Records the initiating turn when present.
    pub origin: DispatchOrigin,
    /// Controls delivery to the parent.
    pub wake_mode: WorkerWakeMode,
    /// Lists assignments in ordinal order.
    pub runs: Vec<WorkerRunSummary>,
    /// Records dispatch in Unix milliseconds.
    pub created_at_ms: i64,
}

/// Links a parent event to the original assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerDispatchedRun {
    /// Identifies the assignment.
    pub run_id: WorkerRunId,
    /// Identifies the reserved child thread.
    pub worker_thread_id: ThreadId,
    /// Identifies the reserved child turn.
    pub child_turn_id: TurnId,
    /// Identifies the child's workspace.
    pub workspace_id: WorkspaceId,
    /// Captures the selected account.
    pub provider: WorkerProviderSnapshot,
    /// Shows a bounded preview of the assignment.
    pub brief_preview: String,
}

/// Records the parent's committed dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerDispatchedEvent {
    /// Links to the batch projection.
    pub batch_id: WorkerBatchId,
    /// Controls delivery of settled results.
    pub wake_mode: WorkerWakeMode,
    /// Lists the reserved turns.
    pub runs: Vec<WorkerDispatchedRun>,
}

/// Starts a child turn with its original instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerBriefEvent {
    /// Identifies the containing batch.
    pub batch_id: WorkerBatchId,
    /// Identifies this assignment.
    pub run_id: WorkerRunId,
    /// Identifies the dispatching conversation.
    pub parent_thread_id: ThreadId,
    /// Supplies the task instructions.
    pub brief: String,
    /// Lists relevant workspace paths.
    pub paths: Vec<String>,
    /// Indicates a best-effort read-only request.
    pub readonly_hint: bool,
}

/// Summarizes a settled assignment included in a parent wake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerWakeItem {
    /// Identifies the containing batch.
    pub batch_id: WorkerBatchId,
    /// Identifies the delivered result.
    pub run_id: WorkerRunId,
    /// Links to the child while it exists.
    pub worker_thread_id: Option<ThreadId>,
    /// Identifies the original turn.
    pub child_turn_id: TurnId,
    /// Classifies the child's result.
    pub outcome_kind: WorkerOutcomeKind,
    /// Preserves the result text supplied to the parent.
    pub summary: String,
}

/// Starts a parent turn with selected results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerWakeEvent {
    /// Lists results included in the wake prompt.
    pub runs: Vec<WorkerWakeItem>,
}

/// Changes an account's dispatch eligibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderSetWorkerAccessParams {
    /// Identifies the account.
    pub provider_instance_id: ProviderInstanceId,
    /// Selects the new policy.
    pub access: WorkerAccess,
}

/// Reports the committed access change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderSetWorkerAccessResult {
    /// Records the change in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// Requests eligible accounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerListTargetsParams {}

/// Describes an eligible account and its current capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerTarget {
    /// Identifies the account.
    pub provider_instance_id: ProviderInstanceId,
    /// Identifies the agent runtime.
    pub driver_kind: DriverKind,
    /// Displays the account name.
    pub label: String,
    /// Explains the driver's actual permission guarantees.
    pub protection_note: String,
    /// Lists available models and reasoning efforts.
    pub models: Vec<ModelInfo>,
    /// Reports current quota availability.
    pub quota_availability: QuotaAvailability,
}

/// Lists dispatch destinations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerListTargetsResult {
    /// Supplies eligible accounts.
    pub targets: Vec<WorkerTarget>,
}

/// Requests a batch on behalf of one parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerDispatchParams {
    /// Identifies the dispatching conversation.
    pub parent_thread_id: ThreadId,
    /// Orders the assignments in the batch.
    pub tasks: Vec<WorkerTaskSpec>,
    /// Controls result delivery.
    pub wake_mode: WorkerWakeMode,
    /// Deduplicates retries within the dispatch origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub idempotency_key: Option<String>,
}

/// Returns the committed dispatch or its replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerDispatchResult {
    /// Reports the reserved assignments.
    pub batch: WorkerBatchSummary,
}

/// Queries one parent's batches without consuming results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerStatusParams {
    /// Identifies the dispatching conversation.
    pub parent_thread_id: ThreadId,
    /// Restricts the query to one historical batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub batch_id: Option<WorkerBatchId>,
}

/// Reports matching batches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerStatusResult {
    /// Lists the requested projections.
    pub batches: Vec<WorkerBatchSummary>,
}

/// Stops a single assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerCancelParams {
    /// Identifies the dispatching conversation.
    pub parent_thread_id: ThreadId,
    /// Selects the exact assignment to stop.
    pub run_id: WorkerRunId,
}

/// Reports the assignment after cancellation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerCancelResult {
    /// Supplies the latest result.
    pub run: WorkerRunSummary,
}

/// Requests explicit delivery of settled results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerWakeNowParams {
    /// Identifies the receiving conversation.
    pub parent_thread_id: ThreadId,
    /// Restricts delivery to a single batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub batch_id: Option<WorkerBatchId>,
    /// Confirms replay of one uncertain attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retry_parent_turn_id: Option<TurnId>,
}

/// Identifies the resulting wake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerWakeNowResult {
    /// Identifies the turn consuming the results.
    pub parent_turn_id: TurnId,
}

/// Suspends the parent and stops active assignments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerStopAllParams {
    /// Identifies the group to stop.
    pub parent_thread_id: ThreadId,
}

/// Reports the assignments selected for cancellation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerStopAllResult {
    /// Identifies the affected runs.
    pub run_ids: Vec<WorkerRunId>,
}
