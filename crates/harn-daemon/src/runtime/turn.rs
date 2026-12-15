//! Turn execution coordination and shared status-transition and convergence primitives.

mod decisions;
mod launch;
mod stream;

use harn_protocol::{
    DriverKind, ErrorEvent, EventAppendedNotification, EventPayload, EventSeq, ProviderInstanceId,
    RpcErrorObject, ThreadId, ThreadQueue, ThreadStatus, TurnCancelledEvent, TurnId, WorkspaceId,
};
use harn_store::{NewEvent, Store, StoreError, ThreadTransitionCommit};

use super::DaemonRuntime;
use super::mapping::map_store_error;
use crate::ids::now_unix_ms;

pub(super) use launch::ClaimedTurn;
pub(super) use stream::TurnStream;

pub(super) enum QueueMutation {
    Unchanged,
    Replace(ThreadQueue),
    Pause,
}

pub(super) struct TurnTransition<'a> {
    pub(super) expected: &'a ThreadStatus,
    pub(super) next: ThreadStatus,
    pub(super) turn_id: TurnId,
    pub(super) payload: EventPayload,
    pub(super) queue: QueueMutation,
}

struct TurnEventContext<'a> {
    thread_id: &'a ThreadId,
    workspace_id: &'a WorkspaceId,
    instance_id: &'a ProviderInstanceId,
    driver_kind: DriverKind,
    model_id: Option<&'a str>,
    provider_session_id: Option<&'a str>,
    turn_id: &'a TurnId,
}

impl DaemonRuntime {
    async fn converge_turn_cancelled_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        duration_ms: Option<u64>,
    ) -> Result<(), RpcErrorObject> {
        let Some(current) = self
            .store
            .get_thread(thread_id)
            .await
            .map_err(|err| map_store_error(&err))?
        else {
            return Ok(());
        };
        if current.status.active_turn_id() != Some(turn_id) {
            return Ok(());
        }

        // Atomically commit `-> Idle` + `TurnCancelled` in one SQLite transaction, then broadcast.
        if let Err(err) = self
            .transition_status_with_event_and_broadcast(
                thread_id,
                workspace_id,
                TurnTransition {
                    expected: &current.status,
                    next: ThreadStatus::Idle,
                    turn_id: turn_id.clone(),
                    payload: EventPayload::TurnCancelled(TurnCancelledEvent {
                        turn_id: turn_id.clone(),
                        duration_ms,
                    }),
                    queue: QueueMutation::Pause,
                },
            )
            .await
            && !matches!(err, StoreError::InvalidStateTransition { .. })
        {
            return Err(map_store_error(&err));
        }
        self.threads.cleanup_active_turn(thread_id, turn_id).await;
        Ok(())
    }

    async fn converge_turn_error_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        code: &str,
        message: &str,
        additional_details: Option<&str>,
        reset_at_ms: Option<i64>,
    ) {
        let (thread_id, workspace_id, turn_id) = (ctx.thread_id, ctx.workspace_id, ctx.turn_id);
        let Ok(Some(current)) = self.store.get_thread(thread_id).await else {
            return;
        };
        if current.status.active_turn_id() != Some(turn_id) {
            return;
        }

        let _ = self
            .transition_status_with_event_and_broadcast(
                thread_id,
                workspace_id,
                TurnTransition {
                    expected: &current.status,
                    next: ThreadStatus::Error {
                        code: code.to_owned(),
                        message: message.to_owned(),
                    },
                    turn_id: turn_id.clone(),
                    payload: EventPayload::Error(ErrorEvent {
                        code: code.to_owned(),
                        message: message.to_owned(),
                        transient: false,
                        additional_details: additional_details.map(str::to_owned),
                        reset_at_ms,
                        limit_mb: None,
                        install_hint: None,
                    }),
                    queue: QueueMutation::Pause,
                },
            )
            .await;
        self.threads.cleanup_active_turn(thread_id, turn_id).await;
    }

    async fn transition_to_error_and_broadcast(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        expected: &ThreadStatus,
        code: &str,
        message: &str,
    ) -> Result<(), StoreError> {
        let next = ThreadStatus::Error {
            code: code.to_owned(),
            message: message.to_owned(),
        };
        self.pause_queue_locked(thread_id, workspace_id).await?;
        let publication = self.projections.mutation().await;
        self.store
            .transition_thread_status(thread_id, expected, next.clone())
            .await?;
        publication
            .publish_status_and_focus(self.store(), thread_id, workspace_id, next)
            .await;
        Ok(())
    }

    /// Atomically transitions thread status and appends its canonical event within a single SQLite
    /// transaction under `projection_barrier.read()` + `event_append_lock`, then publishes status,
    /// focus counts, and the appended event.
    pub(super) async fn transition_status_with_event_and_broadcast(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        transition: TurnTransition<'_>,
    ) -> Result<EventSeq, StoreError> {
        let TurnTransition {
            expected,
            next,
            turn_id,
            payload,
            queue,
        } = transition;
        let queue = match queue {
            QueueMutation::Unchanged => None,
            QueueMutation::Replace(queue) => Some(queue),
            QueueMutation::Pause => self.queue_to_pause(thread_id).await?,
        };
        let turn_id = Some(turn_id);
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            payload: payload.clone(),
            created_at_ms,
        };

        let publication = self.projections.append().await;
        let seq = self
            .store
            .transition_thread_status_with_event(ThreadTransitionCommit {
                thread_id: thread_id.clone(),
                expected: expected.clone(),
                next: next.clone(),
                event: new_event,
                queue: queue.clone(),
            })
            .await?;
        if let Some(queue) = queue {
            publication.publish_queue(thread_id, workspace_id, queue);
        }
        publication
            .publish_status_and_focus(self.store(), thread_id, workspace_id, next)
            .await;
        publication.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id,
            payload,
            created_at_ms,
        });
        Ok(seq)
    }

    async fn append_and_broadcast_event(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: Option<TurnId>,
        payload: EventPayload,
    ) -> Result<EventSeq, StoreError> {
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            payload: payload.clone(),
            created_at_ms,
        };

        // Hold `event_append_lock` across DB commit + broadcast send so `EventAppended` frames
        // always enter the broadcast ring in strictly ascending global `EventSeq` order.
        let publication = self.projections.append().await;
        let seq = self.store.append_event(new_event).await?;
        publication.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id,
            payload,
            created_at_ms,
        });
        Ok(seq)
    }
}
