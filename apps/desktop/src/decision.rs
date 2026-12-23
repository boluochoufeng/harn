//! Identifies a live decision by its complete owner and unresolved request milestone.

mod approval;
mod question;

pub(crate) use approval::{Audit, audit, choice, primary};
pub(crate) use question::{QuestionDraftBook, Session, ViewMode, build_answer_payload, validate};

use crate::timeline::{ThreadTimeline, TurnKey};
use harn_protocol::{ApprovalId, EventPayload, ThreadEvent, ThreadId, ThreadStatus, TurnId};
use std::sync::Arc;

/// Prevents a late response from touching a successor request.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    /// Identifies the conversation owning the decision.
    pub(crate) thread: ThreadId,
    /// Pins cancellation and row invalidation to the originating turn.
    pub(crate) turn: TurnId,
    /// Distinguishes consecutive decisions within a turn.
    pub(crate) approval: ApprovalId,
}

/// Joins the active status to an outstanding canonical event of the same kind.
pub(crate) fn pending(
    id: &ThreadId,
    status: &ThreadStatus,
    timeline: &ThreadTimeline,
) -> Option<(Key, Arc<ThreadEvent>)> {
    let ThreadStatus::NeedsDecision {
        turn_id,
        approval_id,
    } = status
    else {
        return None;
    };
    let turn = timeline
        .turns()
        .rev()
        .find(|t| matches!(&t.key,TurnKey::Turn(t) if t==turn_id))?;
    let seq = turn.pending.get(approval_id)?;
    let event = turn
        .events
        .iter()
        .find(|e| e.seq == *seq && e.thread_id == *id && e.turn_id.as_ref() == Some(turn_id))?;
    match &event.payload {
        EventPayload::ApprovalRequested(a) if a.approval_id == *approval_id => {}
        EventPayload::QuestionAsked(q) if q.approval_id == *approval_id && q.is_blocking => {}
        _ => return None,
    }
    Some((
        Key {
            thread: id.clone(),
            turn: turn_id.clone(),
            approval: approval_id.clone(),
        },
        event.clone(),
    ))
}
