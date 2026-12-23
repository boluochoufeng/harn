//! Serializes queue edits and automatic dispatch with the owning thread's turn transitions.

use std::sync::Arc;

use harn_protocol::{
    PromptAttachment, PromptContext, QueueAction, QueuedMessage, RpcErrorKind, RpcErrorObject,
    ThreadId, ThreadQueue, ThreadQueueParams, ThreadStatus, WorkspaceId,
};
use harn_store::{StoreError, ThreadRecord};

use super::{ClaimedTurn, DaemonRuntime, map_store_error};

/// Leaves room for the envelope in a 16 MiB notification or RPC response.
const MAX_QUEUE_BYTES: usize = 12 * 1024 * 1024;

pub(super) fn validated_message(
    text: String,
    context: Option<PromptContext>,
    reasoning_effort: Option<String>,
) -> Result<QueuedMessage, RpcErrorObject> {
    if text.trim().is_empty() {
        return Err(RpcErrorObject::invalid_params(
            "message text must not be empty",
        ));
    }
    let reasoning_effort = reasoning_effort.map(|value| value.trim().to_owned());
    if reasoning_effort.as_ref().is_some_and(String::is_empty) {
        return Err(RpcErrorObject::invalid_params(
            "reasoning_effort must not be blank",
        ));
    }
    if let Some(ref ctx) = context {
        for att in &ctx.attachments {
            if let PromptAttachment::DiffNote {
                id,
                diff_note: note,
                ..
            } = att
                && (note.start_line == 0 || note.end_line < note.start_line)
            {
                return Err(RpcErrorObject::invalid_params(format!(
                    "diff_note attachment `{id}` has invalid line range {}..={}",
                    note.start_line, note.end_line
                )));
            }
        }
    }
    Ok(QueuedMessage {
        text,
        context,
        reasoning_effort,
    })
}

fn conflict(message: &str) -> RpcErrorObject {
    RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, message)
}

#[derive(Debug, PartialEq, Eq)]
enum QueueMutationOutcome {
    NoOp(ThreadQueue),
    Save(ThreadQueue),
    ResumeAndClaim(ThreadQueue),
}

fn apply_queue_action(
    mut queue: ThreadQueue,
    action: QueueAction,
    expected_revision: u64,
    thread_status: &ThreadStatus,
    stopping: bool,
) -> Result<QueueMutationOutcome, RpcErrorObject> {
    if matches!(action, QueueAction::Get) {
        return Ok(QueueMutationOutcome::NoOp(queue));
    }
    if queue.revision != expected_revision {
        return Err(conflict(
            "Queue changed. Review the latest messages and try again.",
        ));
    }
    let items = &mut queue.items;
    let claim = matches!(action, QueueAction::Resume) && thread_status.is_launchable();
    match action {
        QueueAction::Enqueue {
            turn_id, message, ..
        } => {
            if stopping || *thread_status != (ThreadStatus::Running { turn_id }) {
                return Err(conflict(
                    "This turn is no longer running. Your draft was kept.",
                ));
            }
            items.push(validated_message(
                message.text,
                message.context,
                message.reasoning_effort,
            )?);
        }
        QueueAction::Edit {
            index,
            text,
            context,
        } if index < items.len() => {
            let replacement = validated_message(text, context, None)?;
            items[index].text = replacement.text;
            items[index].context = replacement.context;
        }
        QueueAction::Remove { index } if index < items.len() => {
            items.remove(index);
            if items.is_empty() {
                queue.paused = false;
            }
        }
        QueueAction::Move { index, to } if index < items.len() && to < items.len() => {
            if index == to {
                return Ok(QueueMutationOutcome::NoOp(queue));
            }
            let item = items.remove(index);
            items.insert(to, item);
        }
        QueueAction::Pause => {
            if items.is_empty() {
                return Err(conflict("Cannot pause an empty queue."));
            }
            if queue.paused {
                return Ok(QueueMutationOutcome::NoOp(queue));
            }
            queue.paused = true;
        }
        QueueAction::Resume => {
            if !queue.paused || stopping || items.is_empty() {
                return Err(conflict("Cannot resume the queue in its current state."));
            }
            queue.paused = false;
        }
        _ => {
            return Err(RpcErrorObject::invalid_params(
                "invalid queue action or position",
            ));
        }
    }
    queue.revision += 1;
    if serde_json::to_vec(&queue)
        .map_err(|err| RpcErrorObject::internal_error(err.to_string()))?
        .len()
        > MAX_QUEUE_BYTES
    {
        return Err(RpcErrorObject::invalid_params(
            "Queue exceeds 12 MiB. Shorten or remove a message.",
        ));
    }
    Ok(if claim {
        QueueMutationOutcome::ResumeAndClaim(queue)
    } else {
        QueueMutationOutcome::Save(queue)
    })
}

impl DaemonRuntime {
    pub(crate) async fn thread_queue(
        self: &Arc<Self>,
        params: ThreadQueueParams,
    ) -> Result<ThreadQueue, RpcErrorObject> {
        if matches!(params.action, QueueAction::Get) {
            return self.thread_queue_mutate_inner(params).await;
        }

        self.run_owned(
            move |runtime| async move { runtime.thread_queue_mutate_inner(params).await },
        )
        .await
    }

    async fn thread_queue_mutate_inner(
        self: &Arc<Self>,
        params: ThreadQueueParams,
    ) -> Result<ThreadQueue, RpcErrorObject> {
        let guard = self.threads.lock_thread(&params.thread_id).await;
        let thread = self.load_thread(&params.thread_id).await?;
        let queue = self
            .load_queue(&thread.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        let stopping = matches!(
            params.action,
            QueueAction::Enqueue { .. } | QueueAction::Resume
        ) && self.threads.cancel_requested(&thread.id, None).await;
        let request = match &params.action {
            QueueAction::Enqueue {
                client_request_id: Some(id),
                turn_id,
                ..
            } => Some((id.clone(), turn_id.clone())),
            _ => None,
        };
        match apply_queue_action(
            queue,
            params.action,
            params.revision,
            &thread.status,
            stopping,
        )? {
            QueueMutationOutcome::NoOp(queue) => Ok(queue),
            QueueMutationOutcome::Save(queue) => {
                self.save_queue_locked(request, &thread.id, &thread.workspace_id, queue.clone())
                    .await
                    .map_err(|err| map_store_error(&err))?;
                Ok(queue)
            }
            QueueMutationOutcome::ResumeAndClaim(mut queue) => {
                let active = self
                    .store
                    .has_active_auto_workers(&thread.id)
                    .await
                    .map_err(|e| map_store_error(&e))?;
                // Explicit resume can run held or errored queues once active workers finish.
                if active
                    || (!thread.hold_auto_wake
                        && matches!(thread.status, ThreadStatus::Idle | ThreadStatus::Ready)
                        && !self
                            .store
                            .list_ready_auto_worker_batches(&thread.id)
                            .await
                            .map_err(|e| map_store_error(&e))?
                            .is_empty())
                {
                    self.save_queue_locked(None, &thread.id, &thread.workspace_id, queue.clone())
                        .await
                        .map_err(|e| map_store_error(&e))?;
                    if let Some(claim) = self.schedule_next_turn_locked(&thread.id).await {
                        drop(guard);
                        self.launch_turn(claim).await?;
                    }
                    return Ok(queue);
                }
                let claim = self.claim_queue_head_locked(thread, &mut queue).await?;
                drop(guard);
                self.launch_turn(claim).await?;
                Ok(queue)
            }
        }
    }

    /// Loads the current queue revision or the initial empty queue.
    pub(super) async fn load_queue(&self, id: &ThreadId) -> Result<ThreadQueue, StoreError> {
        Ok(self
            .store
            .thread_queues(Some(id))
            .await?
            .remove(id)
            .unwrap_or_default())
    }

    /// Reserves the oldest queued input and commits the remaining items.
    pub(super) async fn claim_queue_head_locked(
        &self,
        thread: ThreadRecord,
        queue: &mut ThreadQueue,
    ) -> Result<ClaimedTurn, RpcErrorObject> {
        let message = queue.items.remove(0);
        self.claim_thread_for_launch_locked(
            thread,
            message,
            super::turn::UserTurnSource::Dequeued(queue.clone()),
        )
        .await
    }

    pub(super) async fn queue_to_pause(
        &self,
        id: &ThreadId,
    ) -> Result<Option<ThreadQueue>, StoreError> {
        let mut queue = self.load_queue(id).await?;
        if queue.items.is_empty() || queue.paused {
            return Ok(None);
        }
        queue.paused = true;
        queue.revision += 1;
        Ok(Some(queue))
    }

    pub(super) async fn pause_queue_locked(
        &self,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
    ) -> Result<(), StoreError> {
        if let Some(queue) = self.queue_to_pause(id).await? {
            self.save_queue_locked(None, id, workspace_id, queue)
                .await?;
        }
        Ok(())
    }

    async fn save_queue_locked(
        &self,
        request: Option<(harn_protocol::ClientRequestId, harn_protocol::TurnId)>,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
        queue: ThreadQueue,
    ) -> Result<(), StoreError> {
        let publication = self.projections.mutation().await;
        self.store
            .save_thread_queue(request, id, queue.clone())
            .await?;
        publication.publish_queue(id, workspace_id, queue);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harn_protocol::{RPC_CODE_INVALID_PARAMS, TurnId};

    fn queue() -> ThreadQueue {
        ThreadQueue {
            revision: 4,
            paused: false,
            items: vec![validated_message("first".into(), None, Some("high".into())).unwrap()],
        }
    }

    fn running() -> ThreadStatus {
        ThreadStatus::Running {
            turn_id: TurnId::try_new("active").unwrap(),
        }
    }

    #[test]
    fn get_ignores_revision_but_even_idempotent_mutations_reject_stale_snapshots() {
        let snapshot = queue();
        assert_eq!(
            apply_queue_action(
                snapshot.clone(),
                QueueAction::Get,
                0,
                &ThreadStatus::Ready,
                false
            )
            .unwrap(),
            QueueMutationOutcome::NoOp(snapshot.clone())
        );
        let err = apply_queue_action(
            snapshot,
            QueueAction::Move { index: 0, to: 0 },
            3,
            &running(),
            false,
        )
        .unwrap_err();
        assert_eq!(err.kind(), Some(&RpcErrorKind::InvalidStateTransition));
    }

    #[test]
    fn enqueue_requires_the_matching_running_turn_and_normalizes_effort() {
        let action = QueueAction::Enqueue {
            client_request_id: None,
            turn_id: TurnId::try_new("active").unwrap(),
            message: QueuedMessage {
                text: "next".into(),
                context: None,
                reasoning_effort: Some(" low ".into()),
            },
        };
        for (status, stopping) in [
            (ThreadStatus::Ready, false),
            (running(), true),
            (
                ThreadStatus::Running {
                    turn_id: TurnId::try_new("other").unwrap(),
                },
                false,
            ),
        ] {
            let err =
                apply_queue_action(queue(), action.clone(), 4, &status, stopping).unwrap_err();
            assert_eq!(err.kind(), Some(&RpcErrorKind::InvalidStateTransition));
        }
        let QueueMutationOutcome::Save(saved) =
            apply_queue_action(queue(), action, 4, &running(), false).unwrap()
        else {
            panic!("enqueue must save the queue")
        };
        assert_eq!(saved.revision, 5);
        assert_eq!(saved.items[1].reasoning_effort.as_deref(), Some("low"));
        let mut reordered = saved.clone();
        reordered.items.swap(0, 1);
        reordered.revision += 1;
        assert_eq!(
            apply_queue_action(
                saved,
                QueueAction::Move { index: 1, to: 0 },
                5,
                &running(),
                false
            )
            .unwrap(),
            QueueMutationOutcome::Save(reordered)
        );
    }

    #[test]
    fn edit_validates_before_replacing_the_prompt_and_keeps_effort() {
        let snapshot = queue();
        let edit = |text: String| QueueAction::Edit {
            index: 0,
            text,
            context: Some(PromptContext {
                body_text: "edited".into(),
                attachments: vec![],
            }),
        };
        for text in [" ".into(), "x".repeat(MAX_QUEUE_BYTES)] {
            let err =
                apply_queue_action(snapshot.clone(), edit(text), 4, &running(), false).unwrap_err();
            assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
        }
        let QueueMutationOutcome::Save(saved) =
            apply_queue_action(snapshot, edit("edited".into()), 4, &running(), false).unwrap()
        else {
            panic!("valid edit must save the queue")
        };
        assert_eq!(saved.revision, 5);
        assert_eq!(saved.items[0].text, "edited");
        assert_eq!(saved.items[0].context.as_ref().unwrap().body_text, "edited");
        assert_eq!(saved.items[0].reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn invalid_positions_are_parameter_errors_even_for_same_index_moves() {
        for action in [
            QueueAction::Edit {
                index: 1,
                text: "edit".into(),
                context: None,
            },
            QueueAction::Remove { index: 1 },
            QueueAction::Move { index: 1, to: 1 },
            QueueAction::Move { index: 0, to: 1 },
        ] {
            assert_eq!(
                apply_queue_action(queue(), action, 4, &running(), false)
                    .unwrap_err()
                    .code,
                RPC_CODE_INVALID_PARAMS
            );
        }
    }

    #[test]
    fn pause_and_move_are_idempotent_and_removing_the_last_item_unpauses() {
        let paused = ThreadQueue {
            revision: 5,
            paused: true,
            ..queue()
        };
        assert_eq!(
            apply_queue_action(queue(), QueueAction::Pause, 4, &running(), false).unwrap(),
            QueueMutationOutcome::Save(paused.clone())
        );
        for action in [QueueAction::Pause, QueueAction::Move { index: 0, to: 0 }] {
            assert_eq!(
                apply_queue_action(paused.clone(), action, 5, &running(), false).unwrap(),
                QueueMutationOutcome::NoOp(paused.clone())
            );
        }
        assert_eq!(
            apply_queue_action(
                paused,
                QueueAction::Remove { index: 0 },
                5,
                &running(),
                false
            )
            .unwrap(),
            QueueMutationOutcome::Save(ThreadQueue {
                revision: 6,
                ..ThreadQueue::default()
            })
        );
    }

    #[test]
    fn resume_claims_only_when_launchable() {
        let paused = ThreadQueue {
            paused: true,
            ..queue()
        };
        let resumed = ThreadQueue {
            revision: 5,
            ..queue()
        };
        assert_eq!(
            apply_queue_action(paused.clone(), QueueAction::Resume, 4, &running(), false).unwrap(),
            QueueMutationOutcome::Save(resumed.clone())
        );
        assert_eq!(
            apply_queue_action(paused, QueueAction::Resume, 4, &ThreadStatus::Ready, false)
                .unwrap(),
            QueueMutationOutcome::ResumeAndClaim(resumed)
        );
    }

    #[test]
    fn invalid_pause_and_resume_states_are_conflicts() {
        for (snapshot, action, stopping) in [
            (ThreadQueue::default(), QueueAction::Pause, false),
            (
                ThreadQueue {
                    paused: true,
                    ..ThreadQueue::default()
                },
                QueueAction::Resume,
                false,
            ),
            (queue(), QueueAction::Resume, false),
            (
                ThreadQueue {
                    paused: true,
                    ..queue()
                },
                QueueAction::Resume,
                true,
            ),
        ] {
            let revision = snapshot.revision;
            let err =
                apply_queue_action(snapshot, action, revision, &running(), stopping).unwrap_err();
            assert_eq!(err.kind(), Some(&RpcErrorKind::InvalidStateTransition));
        }
    }
}
