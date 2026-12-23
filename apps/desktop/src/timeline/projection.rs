//! Reduces ordered milestones into stable turn blocks and borrows the current live overlay.

use harn_protocol::{
    ApprovalId, AssistantMessagePhase, ContextCompactionPhase, EventPayload, EventSeq,
    FileChangeEntry, FileChangeKind, PlanStep, PlanStepStatus, ThreadEvent, ThreadStatus,
    ToolCallStatus, TurnId,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::output::ToolOutput;
use super::stream::{LiveContent, LiveItem, LiveThreadStream, StreamItemKey};

/// Identifies real turns and standalone prompts without inventing a provider identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum TurnKey {
    Turn(TurnId),
    Synthetic(EventSeq),
}

/// Anchors live and committed content to the same item identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum BlockKey {
    Item(StreamItemKey),
    Activity(String),
    Event(EventSeq),
}

/// Distinguishes a history cut from a known turn boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnStart {
    PartialStart,
    Complete,
}

/// Records the durable result without interpreting an unfinished tool as successful.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Completed(EventSeq),
    Cancelled,
    Error,
}

/// Summarizes the latest provider plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedPlan {
    /// Identifies the plan update used for this summary.
    pub(crate) seq: EventSeq,
    /// Preserves nonempty provider context.
    pub(crate) explanation: Option<String>,
    /// Lists the steps in provider order.
    pub(crate) steps: Vec<PlanStep>,
    /// Counts explicitly completed steps.
    pub(crate) completed: usize,
    /// Names the first in-progress step, if any.
    pub(crate) current: Option<String>,
}

/// Groups successful snapshots per reported file in chronological order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReportedEdits {
    /// Retains every completed capture under its reported path.
    pub(crate) files: BTreeMap<String, Vec<FileChangeEntry>>,
}

/// Retains both halves even when the result arrived first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Tool {
    /// Keeps the invocation when present in loaded history.
    pub(crate) call: Option<Arc<ThreadEvent>>,
    /// Supplies reported status and terminal metadata.
    pub(crate) result: Option<Arc<ThreadEvent>>,
    /// Contains cleaned, unabridged result text.
    pub(crate) output: Option<String>,
    /// Flags a missing result after the turn ended.
    pub(crate) interrupted: bool,
}

impl Tool {
    /// Indicates whether the invocation is still awaiting a result.
    pub(crate) fn running(&self) -> bool {
        self.result.is_none() && !self.interrupted
    }
}

/// Caches a turn in first-appearance order with direct access to merged tool state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectedTurn {
    /// Anchors the turn independently of the loaded page count.
    pub(crate) key: TurnKey,
    /// Marks a potentially missing trigger at the history boundary.
    pub(crate) start: TurnStart,
    /// Records activity beyond the prompt or worker trigger.
    started: bool,
    /// Retains exact payloads in canonical sequence order.
    pub(crate) events: Vec<Arc<ThreadEvent>>,
    /// Orders stable identities by first appearance.
    pub(crate) blocks: Vec<BlockKey>,
    /// Joins invocations and results by call identifier.
    pub(crate) tools: HashMap<String, Tool>,
    /// Tracks the latest nonempty plan, cleared by an empty update.
    pub(crate) plan: Option<ProjectedPlan>,
    /// Collects confirmed changes independently of tool proposals.
    pub(crate) edits: ReportedEdits,
    /// Records a terminal milestone if one was observed.
    pub(crate) outcome: Option<Outcome>,
    /// Records the turn duration in milliseconds once a terminal milestone arrives.
    pub(crate) duration_ms: Option<u64>,
    /// Accumulates input and output token deltas respectively.
    pub(crate) usage: (u64, u64),
    /// Links unresolved decisions to their request milestones.
    pub(crate) pending: HashMap<ApprovalId, EventSeq>,
    /// Tracks active compaction markers until closure or turn termination.
    pub(crate) compacting: HashSet<String>,
    revisions: HashMap<BlockKey, EventSeq>,
}

impl ProjectedTurn {
    fn new(key: TurnKey) -> Self {
        Self {
            key,
            start: TurnStart::Complete,
            started: false,
            events: vec![],
            blocks: vec![],
            tools: HashMap::new(),
            plan: None,
            edits: ReportedEdits::default(),
            outcome: None,
            duration_ms: None,
            usage: (0, 0),
            pending: HashMap::new(),
            compacting: HashSet::new(),
            revisions: HashMap::new(),
        }
    }

    /// Finds the most recent milestone for a stable block.
    pub(crate) fn block(&self, key: &BlockKey) -> Option<&ThreadEvent> {
        let seq = self.revisions.get(key)?;
        let index = self.events.binary_search_by_key(seq, |e| e.seq).ok()?;
        Some(&self.events[index])
    }

    fn elapsed_from_events(&self, end_ms: i64) -> Option<u64> {
        let start_ms = self.events.first()?.created_at_ms;
        let diff = u64::try_from(end_ms.checked_sub(start_ms)?).ok()?;
        (diff > 0 && diff <= 24 * 60 * 60 * 1000).then_some(diff)
    }

    fn finish(&mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
        self.compacting.clear();
        self.pending.clear();
        for tool in self.tools.values_mut() {
            if tool.running() {
                tool.interrupted = true
            }
        }
    }

    fn push(&mut self, event: Arc<ThreadEvent>) {
        use EventPayload::*;
        self.started |= !trigger(&event);
        let seq = event.seq;
        let mut key = BlockKey::Event(seq);
        match &event.payload {
            AssistantMessage(a) => {
                key = BlockKey::Item(StreamItemKey::Assistant(a.item_id.clone()))
            }
            Reasoning(r) => key = BlockKey::Item(StreamItemKey::Reasoning(r.item_id.clone())),
            ToolCall(call) => {
                key = BlockKey::Item(StreamItemKey::ToolOutput(call.tool_call_id.clone()));
                let tool = self.tools.entry(call.tool_call_id.clone()).or_default();
                tool.call = Some(event.clone());
                tool.interrupted = self.outcome.is_some() && tool.result.is_none();
            }
            ToolResult(result) => {
                key = BlockKey::Item(StreamItemKey::ToolOutput(result.tool_call_id.clone()));
                let tool = self.tools.entry(result.tool_call_id.clone()).or_default();
                tool.result = Some(event.clone());
                tool.interrupted = false;
                tool.output = result.output.as_deref().map(ToolOutput::persisted);
                if result.status == ToolCallStatus::Completed {
                    for change in &result.file_changes {
                        let path = match &change.change {
                            FileChangeKind::Update {
                                move_path: Some(dest),
                            } => dest,
                            _ => &change.path,
                        };
                        self.edits
                            .files
                            .entry(path.clone())
                            .or_default()
                            .push(change.clone());
                    }
                }
            }
            AgentActivity(activity) => {
                key = BlockKey::Activity(activity.activity_id.clone());
                if let harn_protocol::AgentActivity::ContextCompaction { phase } =
                    &activity.activity
                {
                    if *phase == ContextCompactionPhase::Active && self.outcome.is_none() {
                        self.compacting.insert(activity.activity_id.clone());
                    } else {
                        self.compacting.remove(&activity.activity_id);
                    }
                }
            }
            PlanUpdated(plan) => {
                let explanation = plan
                    .explanation
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.plan =
                    (!plan.steps.is_empty() || explanation.is_some()).then(|| ProjectedPlan {
                        seq,
                        explanation,
                        steps: plan.steps.clone(),
                        completed: plan
                            .steps
                            .iter()
                            .filter(|s| s.status == PlanStepStatus::Completed)
                            .count(),
                        current: plan
                            .steps
                            .iter()
                            .find(|s| s.status == PlanStepStatus::InProgress)
                            .map(|s| s.step.clone()),
                    });
            }
            ApprovalRequested(request) if self.outcome.is_none() => {
                self.pending.insert(request.approval_id.clone(), seq);
            }
            ApprovalResolved(resolved) => {
                self.pending.remove(&resolved.approval_id);
            }
            QuestionAsked(question) if question.is_blocking && self.outcome.is_none() => {
                self.pending.insert(question.approval_id.clone(), seq);
            }
            QuestionAnswered(answer) => {
                self.pending.remove(&answer.approval_id);
            }
            UsageReported(report) => {
                self.usage.0 = self.usage.0.saturating_add(report.delta_input_tokens);
                self.usage.1 = self.usage.1.saturating_add(report.delta_output_tokens);
            }
            TurnCompleted(done) => {
                self.duration_ms = done
                    .duration_ms
                    .or_else(|| self.elapsed_from_events(event.created_at_ms));
                self.finish(Outcome::Completed(seq));
            }
            TurnCancelled(cancel) => {
                self.duration_ms = cancel
                    .duration_ms
                    .or_else(|| self.elapsed_from_events(event.created_at_ms));
                self.finish(Outcome::Cancelled);
            }
            Error(err) if !err.transient => self.finish(Outcome::Error),
            _ => {}
        }
        if self.revisions.insert(key.clone(), seq).is_none() {
            self.blocks.push(key)
        }
        self.events.push(event);
    }
}

#[derive(Default)]
pub(super) struct Projection {
    pub(super) preamble: Vec<Arc<ThreadEvent>>,
    order: BTreeMap<EventSeq, TurnKey>,
    turns: HashMap<TurnKey, Arc<ProjectedTurn>>,
}

pub(super) fn trigger(event: &ThreadEvent) -> bool {
    matches!(
        event.payload,
        EventPayload::UserMessage(_)
            | EventPayload::WorkerDispatched(_)
            | EventPayload::WorkerBrief(_)
            | EventPayload::WorkerWake(_)
    )
}

impl Projection {
    pub(super) fn turns(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Arc<ProjectedTurn>> + ExactSizeIterator {
        self.order.values().map(|key| &self.turns[key])
    }

    fn append(&mut self, event: Arc<ThreadEvent>) {
        let key = if let Some(id) = &event.turn_id {
            TurnKey::Turn(id.clone())
        } else if self.order.is_empty() && matches!(event.payload, EventPayload::HandoffIn(_)) {
            self.preamble.push(event);
            return;
        } else if !trigger(&event)
            && let Some((_, key)) = self.order.last_key_value()
        {
            key.clone()
        } else {
            TurnKey::Synthetic(event.seq)
        };
        let turn = self.turns.entry(key.clone()).or_insert_with(|| {
            self.order.insert(event.seq, key.clone());
            Arc::new(ProjectedTurn::new(key))
        });
        Arc::make_mut(turn).push(event);
    }

    pub(super) fn merge(
        &mut self,
        history: &BTreeMap<EventSeq, Arc<ThreadEvent>>,
        new: Vec<Arc<ThreadEvent>>,
        old_bounds: Option<(EventSeq, EventSeq)>,
        earlier: bool,
    ) {
        if let (Some((first, last)), Some(head), Some(tail)) = (old_bounds, new.first(), new.last())
            && head.seq <= last
        {
            if tail.seq < first {
                self.prepend(history, first);
            } else {
                // Recovery can fill an interior gap before an already observed live milestone.
                self.rebuild(history);
            }
        } else {
            for event in new {
                self.append(event)
            }
        }
        if let Some((_, key)) = self.order.first_key_value() {
            let turn = self
                .turns
                .get_mut(key)
                .expect("ordered keys always identify cached turns");
            let start = if earlier && !trigger(&turn.events[0]) {
                TurnStart::PartialStart
            } else {
                TurnStart::Complete
            };
            if turn.start != start {
                Arc::make_mut(turn).start = start
            }
        }
    }

    fn rebuild(&mut self, history: &BTreeMap<EventSeq, Arc<ThreadEvent>>) {
        *self = Self::default();
        for event in history.values() {
            self.append(event.clone())
        }
    }

    fn prepend(&mut self, history: &BTreeMap<EventSeq, Arc<ThreadEvent>>, first: EventSeq) {
        // Unscoped events at the old cut can attach to a newly loaded prompt.
        let mut prefix = Self::default();
        let boundary = self.order.pop_first().map(|(_, key)| {
            self.turns
                .remove(&key)
                .expect("ordered keys always identify cached turns")
        });
        for event in history
            .range(..first)
            .map(|(_, e)| e)
            .chain(&self.preamble)
            .chain(boundary.iter().flat_map(|turn| &turn.events))
        {
            prefix.append(event.clone());
        }
        if prefix.turns.keys().any(|k| self.turns.contains_key(k)) {
            // A provider interleaved identifiers across the boundary.
            self.rebuild(history);
            return;
        }
        self.preamble = prefix.preamble;
        self.order.extend(prefix.order);
        self.turns.extend(prefix.turns);
    }

    pub(super) fn active<'a>(
        &'a self,
        status: &'a ThreadStatus,
        live: Option<&'a LiveThreadStream>,
    ) -> Option<ActiveTurnLiveState<'a>> {
        let id = status.active_turn_id()?;
        let turn = self.turns.get(&TurnKey::Turn(id.clone())).map(Arc::as_ref);
        if turn.is_some_and(|t| t.outcome.is_some()) {
            return None;
        }
        let stream = live.filter(|s| &s.turn_id == id);
        let items = stream.map_or(&[][..], LiveThreadStream::items);
        let mut running = turn.map_or(0, |t| {
            t.tools.values().filter(|tool| tool.running()).count()
        });
        for item in items {
            if let StreamItemKey::ToolOutput(key) = &item.key
                && !turn.is_some_and(|t| t.tools.contains_key(key))
            {
                running += 1
            }
        }
        let activity = if let ThreadStatus::NeedsDecision { approval_id, .. } = status {
            Activity::NeedsDecision(approval_id)
        } else if running > 0 {
            Activity::RunningTools(running)
        } else if turn.is_some_and(|t| !t.compacting.is_empty()) {
            Activity::Compacting
        } else if let Some(phase) = items.iter().rev().find_map(|item| match item.content {
            LiveContent::Assistant { phase, .. } => Some(phase),
            _ => None,
        }) {
            if phase == Some(AssistantMessagePhase::Commentary) {
                Activity::Updating
            } else {
                Activity::Writing
            }
        } else if items.iter().any(|item| {
            matches!(&item.content, LiveContent::Reasoning(parts)
                if parts.values().any(|s| !s.trim().is_empty()))
        }) {
            Activity::Thinking
        } else if turn.is_none_or(|t| !t.started) {
            Activity::Starting
        } else {
            Activity::Waiting
        };
        let started_at_ms = turn
            .map(|t| t.events[0].created_at_ms)
            .or_else(|| items.first().map(|i| i.started_at_ms));
        let last_activity_at_ms = items
            .iter()
            .map(|i| i.updated_at_ms)
            .chain(turn.and_then(|t| t.events.last()).map(|e| e.created_at_ms))
            .max();
        Some(ActiveTurnLiveState {
            turn_id: id,
            turn,
            stream,
            activity,
            started_at_ms,
            last_activity_at_ms,
        })
    }
}

/// Describes the strongest evidence for the current activity.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Activity<'a> {
    Starting,
    Waiting,
    NeedsDecision(&'a ApprovalId),
    RunningTools(usize),
    Compacting,
    Updating,
    Writing,
    Thinking,
}

/// Overlays live items by key without cloning settled history or stream buffers.
#[derive(Debug)]
pub(crate) struct ActiveTurnLiveState<'a> {
    /// Identifies the active turn even before the first milestone.
    pub(crate) turn_id: &'a TurnId,
    /// Borrows the durable portion when history has reached this turn.
    pub(crate) turn: Option<&'a ProjectedTurn>,
    /// Borrows only live items scoped to this turn.
    pub(crate) stream: Option<&'a LiveThreadStream>,
    /// Prioritizes decisions and concurrent tools over streaming text.
    pub(crate) activity: Activity<'a>,
    /// Uses the first available milestone or live start time.
    pub(crate) started_at_ms: Option<i64>,
    /// Tracks the most recent observed activity timestamp.
    pub(crate) last_activity_at_ms: Option<i64>,
}

/// Pairs a durable block with its matching output or identifies a still-uncommitted item.
#[derive(Debug)]
pub(crate) enum ActiveBlock<'a> {
    Committed(&'a BlockKey, Option<&'a LiveItem>),
    Streaming(&'a LiveItem),
}

impl ActiveTurnLiveState<'_> {
    /// Iterates each logical block once, attaching live output to its existing tool call.
    pub(crate) fn blocks(&self) -> impl Iterator<Item = ActiveBlock<'_>> {
        let committed = self
            .turn
            .into_iter()
            .flat_map(|turn| &turn.blocks)
            .map(|key| {
                let live = match key {
                    BlockKey::Item(item) => self.stream.and_then(|stream| stream.item(item)),
                    _ => None,
                };
                ActiveBlock::Committed(key, live)
            });
        let streaming = self
            .stream
            .into_iter()
            .flat_map(|stream| stream.items())
            .filter(|item| {
                !self.turn.is_some_and(|turn| {
                    turn.revisions
                        .contains_key(&BlockKey::Item(item.key.clone()))
                })
            })
            .map(ActiveBlock::Streaming);
        committed.chain(streaming)
    }
}
