//! `thread.*` RPC method constants and DTOs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::annotation::AnnotationAnchorSnapshot;
use crate::diff::{DiffScope, DiffSide};
use crate::domain::{ApprovalDecision, EventKind, ThreadStatus};
use crate::event::EventPayload;
use crate::ids::{
    AnnotationId, ApprovalId, ClientRequestId, EventSeq, ProviderInstanceId, ThreadId, TurnId,
    WorkspaceId,
};

/// JSON-RPC method name for listing conversation threads.
pub const METHOD_THREAD_LIST: &str = "thread.list";

/// JSON-RPC method name for creating a new conversation thread.
pub const METHOD_THREAD_CREATE: &str = "thread.create";

/// JSON-RPC method name for submitting a user message and starting a turn.
pub const METHOD_THREAD_SEND_MESSAGE: &str = "thread.send_message";

/// JSON-RPC method name for cancelling an active or approval-blocked turn.
pub const METHOD_THREAD_CANCEL_TURN: &str = "thread.cancel_turn";

/// RPC method name for deleting an idle thread and its persisted event stream.
pub const METHOD_THREAD_DELETE: &str = "thread.delete";

/// JSON-RPC method name for marking a completed or errored thread as read (`Idle`).
pub const METHOD_THREAD_MARK_READ: &str = "thread.mark_read";

/// JSON-RPC method name for resolving a pending human approval prompt.
pub const METHOD_THREAD_RESOLVE_APPROVAL: &str = "thread.resolve_approval";

/// JSON-RPC method name for answering a pending structured user-input question prompt.
pub const METHOD_THREAD_ANSWER_QUESTION: &str = "thread.answer_question";

/// JSON-RPC method name for reading paginated canonical events for a thread.
pub const METHOD_THREAD_EVENTS: &str = "thread.events";

/// Conversation thread state returned over RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Thread {
    /// Distinguishes worker lineage from hand-offs.
    pub role: crate::ThreadRole,
    /// Suspends automatic delivery of worker results.
    pub hold_auto_wake: bool,
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Optional parent thread identifier (for example, hand-off lineage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<ThreadId>,
    /// Provider account instance backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Selected model identifier, omitted to inherit the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Driver-native permission mode, omitted when the driver exposes no modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Optional provider-native session or thread identifier for cross-restart resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    /// Thread display title.
    pub title: String,
    /// Deterministic lifecycle state.
    pub status: ThreadStatus,
    /// Cumulative input token count reported across turns.
    pub total_input_tokens: u64,
    /// Cumulative output token count reported across turns.
    pub total_output_tokens: u64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Parameters for `thread.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadListParams {
    /// Optional workspace filter (`None` lists threads across all workspaces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
}

/// Result returned by `thread.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadListResult {
    /// Matching threads in deterministic creation order.
    pub threads: Vec<Thread>,
}

/// Parameters for `thread.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadCreateParams {
    /// Enables durable reconciliation of this single-use write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub client_request_id: Option<ClientRequestId>,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Provider account instance identifier backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Optional target model identifier (`None` inherits the provider's configured default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional driver-native permission mode (defaults to `"auto"` for Codex or the probed guarded-auto default for ACP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Optional thread display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Result returned by `thread.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadCreateResult {
    /// Newly created thread initialized in [`ThreadStatus::Idle`].
    pub thread: Thread,
}

/// How a diff-review note attachment entered a user prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffNoteAttachmentOrigin {
    /// Manually attached as an editable composer chip without marking the annotation sent.
    #[default]
    Manual,
    /// Delivered by `annotation.send_batch`, which marks the annotation sent to the target turn.
    Batch,
}

/// Snapshot anchor stored on a [`PromptAttachment::DiffNote`] entry for exact diff
/// navigation and staleness checks independent of subsequent annotation or file edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DiffNoteAttachmentRef {
    /// Stable identifier of the originating [`crate::DiffAnnotation`].
    pub annotation_id: AnnotationId,
    /// Diff comparison scope recorded when this snapshot was captured.
    pub scope: DiffScope,
    /// Diff side targeted by the note (`old` deleted lines or `new` current lines).
    pub side: DiffSide,
    /// 1-based inclusive starting line number at capture time.
    pub start_line: u32,
    /// 1-based inclusive ending line number at capture time (`>= start_line`).
    pub end_line: u32,
    /// Hunk fingerprint recorded at capture time.
    pub hunk_fingerprint: String,
    /// Distinguishes formal `annotation.send_batch` deliveries from manual composer references.
    #[serde(default)]
    pub origin: DiffNoteAttachmentOrigin,
    /// Captured anchored code lines and surrounding context at capture time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub anchor: Option<AnnotationAnchorSnapshot>,
}

/// Original composer attachment retained for history and replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PromptAttachment {
    /// Captures a browser element selection.
    Dom {
        /// Identifies the attachment within the prompt.
        id: String,
        /// Preserves the original chip label.
        label: String,
        /// Contains the text included in the prompt.
        payload: String,
        /// Locates the source in the workspace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        file_path: Option<String>,
    },
    /// Preserves a review note on a changed file.
    DiffNote {
        /// Identifies the attachment within the prompt.
        id: String,
        /// Preserves the original chip label.
        label: String,
        /// Contains the text included in the prompt.
        payload: String,
        /// Locates the source in the workspace.
        file_path: String,
        /// Records the anchor for navigation and staleness checks.
        diff_note: DiffNoteAttachmentRef,
    },
    /// References a workspace file.
    File {
        /// Identifies the attachment within the prompt.
        id: String,
        /// Preserves the original chip label.
        label: String,
        /// Contains the text included in the prompt.
        payload: String,
        /// Locates the source in the workspace.
        file_path: String,
    },
    /// Quotes conversation text.
    Quote {
        /// Identifies the attachment within the prompt.
        id: String,
        /// Preserves the original chip label.
        label: String,
        /// Contains the text included in the prompt.
        payload: String,
        /// Identifies the conversation that supplied the quote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        source_thread_id: Option<ThreadId>,
        /// Identifies the turn that supplied the quote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        source_turn_id: Option<TurnId>,
    },
    /// Preserves folded clipboard text.
    Paste {
        /// Identifies the attachment within the prompt.
        id: String,
        /// Preserves the original chip label.
        label: String,
        /// Contains the text included in the prompt.
        payload: String,
    },
}

/// Structured parts of a user message before text serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PromptContext {
    /// User-authored text excluding attachment blocks.
    pub body_text: String,
    /// Ordered attachments shown alongside the body.
    pub attachments: Vec<PromptAttachment>,
}

/// Parameters for `thread.send_message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadSendMessageParams {
    /// Enables durable reconciliation of this single-use write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub client_request_id: Option<ClientRequestId>,
    /// Target thread identifier.
    pub thread_id: ThreadId,
    /// Non-empty user prompt text.
    pub text: String,
    /// Original composer content for display, separate from the serialized agent prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub context: Option<PromptContext>,
    /// Optional per-turn reasoning effort override (for example, `"low"`, `"medium"`, `"high"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
}

/// Result returned by `thread.send_message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadSendMessageResult {
    /// Canonical identifier allocated for the started turn.
    pub turn_id: TurnId,
    /// Global canonical event sequence assigned to the persisted `user_message` event.
    pub event_seq: EventSeq,
}

/// Resolves a write or permanently fences a request that has not committed.
pub const METHOD_THREAD_RECONCILE_REQUEST: &str = "thread.reconcile_request";

/// Identifies the operation and owner of a single-use request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadRequestTarget {
    /// Creates a conversation in the specified workspace.
    Create {
        /// Identifies the destination workspace.
        workspace_id: WorkspaceId,
    },
    /// Starts a direct user turn.
    SendMessage {
        /// Identifies the destination thread.
        thread_id: ThreadId,
    },
    /// Appends a follow-up to the observed turn.
    Enqueue {
        /// Identifies the queue owner.
        thread_id: ThreadId,
        /// Guards against a change of active turn.
        turn_id: TurnId,
    },
}

/// Resolves a request against its original target without replaying it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadReconcileRequestParams {
    /// Identifies the original write independently of its transport.
    pub client_request_id: ClientRequestId,
    /// Binds the request to its operation and destination.
    pub target: ThreadRequestTarget,
}

/// Reports the durable outcome at reconciliation time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadReconcileRequestResult {
    /// Guarantees the write did not commit and can no longer do so.
    NotCommitted,
    /// Identifies the thread created by this request.
    Created {
        /// Identifies the original thread even after deletion.
        thread_id: ThreadId,
    },
    /// Reserves a turn before the user message is durable.
    Launching {
        /// Identifies the starting turn.
        turn_id: TurnId,
    },
    /// Confirms durable user input regardless of subsequent provider failure.
    Persisted {
        /// Identifies the turn that accepted the input.
        turn_id: TurnId,
        /// Locates the canonical user message.
        event_seq: EventSeq,
    },
    /// Confirms the original enqueue even if the item has since left the queue.
    Enqueued {
        /// Records the revision immediately after insertion.
        revision: u64,
    },
}

/// Selects either the current turn at lock acquisition or a specific observed turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CancelTarget {
    /// Cancels the turn active when the server takes the thread lock.
    ActiveTurn,
    /// Cancels only the turn observed by the caller.
    Turn {
        /// Identifies the observed turn.
        turn_id: TurnId,
    },
}

/// Parameters for `thread.cancel_turn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadCancelTurnParams {
    /// Selects the generation to cancel under the thread lock.
    pub target: CancelTarget,
    /// Target thread identifier.
    pub thread_id: ThreadId,
}

/// Result returned by `thread.cancel_turn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadCancelTurnResult {
    /// Confirms the cancellation request was accepted.
    pub ok: bool,
}

/// Parameters for `thread.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadDeleteParams {
    /// Target idle thread identifier.
    pub thread_id: ThreadId,
}

/// Result returned by `thread.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadDeleteResult {
    /// Identifier of the deleted thread.
    pub thread_id: ThreadId,
    /// Workspace that owned the deleted thread.
    pub workspace_id: WorkspaceId,
    /// Surviving child threads whose `parent_thread_id` was cleared, ordered deterministically.
    pub detached_child_ids: Vec<ThreadId>,
}

/// Identifies the intent behind a read receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MarkReadMode {
    /// Acknowledges the current ready or error state at the user's request.
    Explicit,
    /// Acknowledges only the observed ready result.
    VisibleCompletion {
        /// Identifies the persisted completion that was visible.
        completed_seq: EventSeq,
    },
}

/// Reports whether a receipt changed thread state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MarkReadOutcome {
    /// Records a transition to idle.
    MarkedRead,
    /// Indicates the thread was already idle.
    AlreadyIdle,
    /// Leaves a different or newer state untouched.
    Superseded,
}

/// Parameters for `thread.mark_read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadMarkReadParams {
    /// Selects explicit acknowledgement or a conditional receipt.
    pub mode: MarkReadMode,
    /// Target thread identifier.
    pub thread_id: ThreadId,
}

/// Result returned by `thread.mark_read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadMarkReadResult {
    /// Reports the disposition of the receipt.
    pub outcome: MarkReadOutcome,
}

/// Parameters for `thread.resolve_approval`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadResolveApprovalParams {
    /// Target thread identifier.
    pub thread_id: ThreadId,
    /// Pending approval identifier from [`ThreadStatus::NeedsDecision`].
    pub approval_id: ApprovalId,
    /// User decision sent back to the agent driver.
    pub decision: ApprovalDecision,
}

/// Result returned by `thread.resolve_approval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadResolveApprovalResult {
    /// Confirms the approval decision was delivered and applied.
    pub ok: bool,
}

/// Parameters for `thread.answer_question`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadAnswerQuestionParams {
    /// Target thread identifier.
    pub thread_id: ThreadId,
    /// Pending question prompt identifier from [`ThreadStatus::NeedsDecision`].
    pub approval_id: ApprovalId,
    /// Map of `QuestionItem.id` to one or more selected or entered answer strings.
    pub answers: BTreeMap<String, Vec<String>>,
}

/// Result returned by `thread.answer_question`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadAnswerQuestionResult {
    /// Confirms the answers were delivered and applied.
    pub ok: bool,
}

/// Selects a page relative to an exclusive event boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadEventCursor {
    /// Reads backward from the end of the thread.
    Latest,
    /// Reads toward earlier events.
    Before {
        /// Excludes this event and all newer events.
        seq: EventSeq,
    },
    /// Reads toward later events.
    After {
        /// Excludes this event and all older events.
        seq: EventSeq,
    },
}

/// Parameters for `thread.events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadEventsParams {
    /// Target thread identifier.
    pub thread_id: ThreadId,
    /// Selects the direction and starting point of the query.
    pub cursor: ThreadEventCursor,
    /// Limits the page to a positive number of events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Single persisted canonical thread event returned by `thread.events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadEvent {
    /// Strictly monotonic global canonical event sequence cursor.
    pub seq: EventSeq,
    /// Owning thread identifier.
    pub thread_id: ThreadId,
    /// Optional turn identifier associated with this event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// Strongly-typed canonical event discriminator (`kind`) and payload (`payload`).
    #[serde(flatten)]
    pub payload: EventPayload,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

impl ThreadEvent {
    /// Returns the canonical [`EventKind`] discriminator for this event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        self.payload.kind()
    }
}

/// Result returned by `thread.events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadEventsResult {
    /// Canonical events ordered by ascending `seq`.
    pub events: Vec<ThreadEvent>,
    /// Indicates additional events in the requested direction, including byte-limited pages.
    pub has_more: bool,
}

/// JSON-RPC method for reading or changing a thread's pending follow-ups.
pub const METHOD_THREAD_QUEUE: &str = "thread.queue";

/// Prompt and model settings captured when the user queues a follow-up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QueuedMessage {
    /// Complete agent prompt including serialized attachments.
    pub text: String,
    /// Original composer content for display, separate from the serialized agent prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub context: Option<PromptContext>,
    /// Per-turn override independent of later composer changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
}

/// Durable FIFO snapshot returned by `thread.queue`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadQueue {
    /// Advances on every mutation, including automatic dispatch.
    pub revision: u64,
    /// Prevents dispatch until explicitly resumed.
    pub paused: bool,
    /// Pending prompts in execution order.
    pub items: Vec<QueuedMessage>,
}

/// Operation on a versioned thread queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QueueAction {
    /// Reads the latest snapshot without modifying it.
    Get,
    /// Appends a follow-up while the specified turn is still running.
    Enqueue {
        /// Enables durable reconciliation of this single-use write.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        client_request_id: Option<ClientRequestId>,
        /// Guards against late submissions after a turn boundary.
        turn_id: TurnId,
        /// Captures the user prompt and its reasoning effort.
        message: QueuedMessage,
    },
    /// Replaces prompt text without changing its model settings.
    Edit {
        /// Zero-based position in the supplied revision.
        index: usize,
        /// Complete replacement prompt.
        text: String,
        /// Updated display content matching the replacement prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        context: Option<PromptContext>,
    },
    /// Removes a pending follow-up.
    Remove {
        /// Zero-based position in the supplied revision.
        index: usize,
    },
    /// Moves a follow-up to a new position in the FIFO.
    Move {
        /// Zero-based source position.
        index: usize,
        /// Zero-based final position.
        to: usize,
    },
    /// Suspends dispatch without interrupting the current turn.
    Pause,
    /// Starts the first follow-up immediately if the thread is inactive.
    Resume,
}

/// Parameters for `thread.queue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadQueueParams {
    /// Identifies the owning conversation.
    pub thread_id: ThreadId,
    /// Identifies the snapshot being modified. Ignored for reads.
    pub revision: u64,
    /// Describes the requested operation.
    pub action: QueueAction,
}
