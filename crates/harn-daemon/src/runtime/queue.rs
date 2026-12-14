//! Serializes queue edits and automatic dispatch with the owning thread's turn transitions.

use std::sync::Arc;

use harn_protocol::{
    PromptContext, QueueAction, QueuedMessage, RpcErrorKind, RpcErrorObject, ThreadId, ThreadQueue,
    ThreadQueueChangedNotification, ThreadQueueParams, ThreadStatus, WorkspaceId,
};
use harn_store::{Store, StoreError, ThreadRecord};

use super::{BroadcastMessage, ClaimedTurn, DaemonRuntime, map_store_error};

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
            if let Some(ref note) = att.diff_note
                && (note.start_line == 0 || note.end_line < note.start_line)
            {
                return Err(RpcErrorObject::invalid_params(format!(
                    "diff_note attachment `{}` has invalid line range {}..={}",
                    att.id, note.start_line, note.end_line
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

impl DaemonRuntime {
    pub(crate) async fn thread_queue(
        self: &Arc<Self>,
        params: ThreadQueueParams,
    ) -> Result<ThreadQueue, RpcErrorObject> {
        if matches!(params.action, QueueAction::Get) {
            let _guard = self.lock_thread(&params.thread_id).await;
            let thread = self.load_thread(&params.thread_id).await?;
            return self
                .load_queue(&thread.id)
                .await
                .map_err(|err| map_store_error(&err));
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
        let guard = self.lock_thread(&params.thread_id).await;
        let thread = self.load_thread(&params.thread_id).await?;
        let mut queue = self
            .load_queue(&thread.id)
            .await
            .map_err(|err| map_store_error(&err))?;
        if queue.revision != params.revision {
            return Err(conflict(
                "Queue changed. Review the latest messages and try again.",
            ));
        }
        let items = &mut queue.items;
        let stopping = self
            .active_turns
            .lock()
            .await
            .get(&thread.id)
            .is_some_and(|s| s.cancel_requested);
        queue.revision += 1;
        match params.action {
            QueueAction::Enqueue { turn_id, message } => {
                if stopping || thread.status != (ThreadStatus::Running { turn_id }) {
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
                items[index] =
                    validated_message(text, context, items[index].reasoning_effort.take())?;
            }
            QueueAction::Remove { index } if index < items.len() => {
                items.remove(index);
                if items.is_empty() {
                    queue.paused = false;
                }
            }
            QueueAction::Move { index, to } if index < items.len() && to < items.len() => {
                let item = items.remove(index);
                items.insert(to, item);
            }
            QueueAction::Pause if !items.is_empty() => queue.paused = true,
            QueueAction::Resume if queue.paused && !stopping && !items.is_empty() => {
                queue.paused = false;
                if matches!(
                    thread.status,
                    ThreadStatus::Idle | ThreadStatus::Ready | ThreadStatus::Error { .. }
                ) {
                    let claim = self.claim_queue_head_locked(thread, &mut queue).await?;
                    drop(guard);
                    self.launch_turn(claim).await?;
                    return Ok(queue);
                }
            }
            _ => {
                return Err(RpcErrorObject::invalid_params(
                    "invalid queue action or position",
                ));
            }
        }
        if serde_json::to_vec(&queue)
            .map_err(|err| RpcErrorObject::internal_error(err.to_string()))?
            .len()
            > MAX_QUEUE_BYTES
        {
            return Err(RpcErrorObject::invalid_params(
                "Queue exceeds 12 MiB. Shorten or remove a message.",
            ));
        }
        self.save_queue_locked(&thread.id, &thread.workspace_id, queue.clone())
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(queue)
    }

    async fn load_queue(&self, id: &ThreadId) -> Result<ThreadQueue, StoreError> {
        Ok(self
            .store
            .thread_queues(Some(id))
            .await?
            .remove(id)
            .unwrap_or_default())
    }

    async fn claim_queue_head_locked(
        &self,
        thread: ThreadRecord,
        queue: &mut ThreadQueue,
    ) -> Result<ClaimedTurn, RpcErrorObject> {
        let message = queue.items.remove(0);
        self.claim_thread_for_launch_locked(thread, message, Some(queue.clone()))
            .await
    }

    pub(super) async fn claim_after_success_locked(
        &self,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
    ) -> Option<ClaimedTurn> {
        let result = async {
            let mut queue = self
                .load_queue(id)
                .await
                .map_err(|err| map_store_error(&err))?;
            if queue.paused || queue.items.is_empty() {
                return Ok(None);
            }
            let thread = self.load_thread(id).await?;
            if thread.status != ThreadStatus::Ready {
                return Ok(None);
            }
            queue.revision += 1;
            self.claim_queue_head_locked(thread, &mut queue)
                .await
                .map(Some)
        }
        .await;
        match result {
            Ok(claim) => claim,
            Err(err) => {
                tracing::warn!(%id, error = ?err, "could not claim queue head");
                if let Err(err) = self.pause_queue_locked(id, workspace_id).await {
                    tracing::error!(%id, error = %err, "could not pause queue");
                }
                None
            }
        }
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
            self.save_queue_locked(id, workspace_id, queue).await?;
        }
        Ok(())
    }

    async fn save_queue_locked(
        &self,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
        queue: ThreadQueue,
    ) -> Result<(), StoreError> {
        let _barrier = self.projection_barrier.read().await;
        self.store.save_thread_queue(id, queue.clone()).await?;
        self.publish_queue(id, workspace_id, queue);
        Ok(())
    }

    pub(super) fn publish_queue(
        &self,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
        queue: ThreadQueue,
    ) {
        self.event_bus.publish(BroadcastMessage::ThreadQueueChanged(
            ThreadQueueChangedNotification {
                thread_id: id.clone(),
                workspace_id: workspace_id.clone(),
                queue,
            },
        ));
    }
}
