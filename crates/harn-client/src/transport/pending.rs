//! Serializes dispatch, subscription transitions, and first-wins connection termination.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use harn_protocol::{RequestId, RpcResponse, SystemSubscribeEventsResult};
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::time::Instant;

use super::Outbound;
use super::notifications::Queue;
use crate::{ClientError, ConnectionError, TimeoutStage};

/// Matches the daemon's per-connection limit, including abandoned requests awaiting a response.
const MAX_IN_FLIGHT_REQUESTS: usize = 64;

/// Couples the request permit to the first matching response or connection teardown.
pub(super) struct Pending {
    /// Identifies the method in per-call diagnostics.
    pub(super) method: &'static str,
    /// Routes the result to its typed waiter.
    pub(super) reply: Reply,
    /// Keeps the admission slot occupied across caller cancellation.
    pub(super) _slot: OwnedSemaphorePermit,
}

/// Distinguishes acknowledgments that must commit subscription state before waking the caller.
pub(super) enum Reply {
    /// Delivers a payload for decoding in the caller.
    Call(oneshot::Sender<Result<Value, ClientError>>),
    /// Delivers a validated acknowledgment for this attempt.
    Subscribe(
        Arc<()>,
        oneshot::Sender<Result<SystemSubscribeEventsResult, ClientError>>,
    ),
}

impl Reply {
    fn closed(&self) -> bool {
        match self {
            Self::Call(tx) => tx.is_closed(),
            Self::Subscribe(_, tx) => tx.is_closed(),
        }
    }

    /// Rejects a request that never reached the socket.
    pub(super) fn reject(self, shared: &Shared, error: ClientError) {
        match self {
            Self::Call(tx) => {
                let _ = tx.send(Err(error));
            }
            Self::Subscribe(id, tx) => {
                shared.abandon(&id);
                let _ = tx.send(Err(error));
            }
        }
    }
}

// Pointer identity distinguishes a cancelled attempt still in the queue from its replacement.
enum Subscription {
    Untaken,
    Ready,
    Queued(Arc<()>),
    Dispatched(Arc<()>),
    Active,
    Uncertain,
    Dropped,
}

/// Rolls back only the matching attempt when its caller stops waiting.
pub(super) struct Attempt<'a> {
    shared: &'a Shared,
    /// Identifies the attempt until both writer and caller release it.
    pub(super) id: Arc<()>,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.shared.abandon(&self.id);
    }
}

enum Terminal {
    Closed,
    Failed(Arc<ConnectionError>),
}

impl Terminal {
    fn error(&self) -> ClientError {
        match self {
            Self::Closed => ClientError::Closed,
            Self::Failed(cause) => ClientError::Connection(cause.clone()),
        }
    }
}

struct State {
    terminal: Option<Terminal>,
    pending: HashMap<RequestId, Pending>,
    subscription: Subscription,
    notifications: Option<Arc<Queue>>,
}

/// Shares a single synchronization point for registration, routing, and teardown.
pub(super) struct Shared {
    state: Mutex<State>,
    slots: Arc<Semaphore>,
    stop: watch::Sender<bool>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl Shared {
    /// Creates the connection state before any inbound frames are read.
    pub(super) fn new(queue: Queue) -> Self {
        Self {
            state: Mutex::new(State {
                terminal: None,
                pending: HashMap::new(),
                subscription: Subscription::Untaken,
                notifications: Some(Arc::new(queue)),
            }),
            slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS)),
            stop: watch::Sender::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("shared transport state lock poisoned")
    }

    /// Returns the winning terminal cause, if shutdown has started.
    pub(super) fn error(&self) -> Option<ClientError> {
        self.lock().terminal.as_ref().map(Terminal::error)
    }

    /// Maps channel loss to the shared cause even during unexpected worker teardown.
    pub(super) fn disconnected(&self) -> ClientError {
        if let Some(error) = self.error() {
            return error;
        }
        self.fail(ConnectionError::TaskTerminated);
        self.error()
            .expect("a terminal cause is permanent once published")
    }

    /// Reports whether the owner initiated shutdown.
    pub(super) fn closed_locally(&self) -> bool {
        matches!(self.lock().terminal, Some(Terminal::Closed))
    }

    /// Observes termination even when the connection stopped before the first poll.
    pub(super) async fn stopped(&self) {
        self.stop
            .subscribe()
            .wait_for(|stopped| *stopped)
            .await
            .expect("the borrowed transport owns the shutdown sender");
    }

    /// Reserves a slot until the first response or shutdown.
    pub(super) async fn admit(&self) -> Result<OwnedSemaphorePermit, ClientError> {
        self.slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| self.disconnected())
    }

    /// Records a local shutdown if the connection is still live.
    pub(super) fn close(&self) {
        self.finish(self.lock(), Terminal::Closed);
    }

    /// Publishes a fatal error to all current and future callers.
    pub(super) fn fail(&self, cause: ConnectionError) {
        self.finish(self.lock(), Terminal::Failed(Arc::new(cause)));
    }

    fn finish(&self, mut state: MutexGuard<'_, State>, terminal: Terminal) {
        if state.terminal.is_some() {
            return;
        }
        state.terminal = Some(terminal);
        let pending = std::mem::take(&mut state.pending);
        let notifications = state.notifications.take();
        drop(state);
        self.slots.close();
        self.stop.send_replace(true);
        drop(notifications);
        // Closed reply channels resolve to the same immutable terminal cause.
        drop(pending);
    }

    /// Enables subscription once the owner has handed out the sole receiver.
    pub(super) fn take_receiver(&self) {
        self.lock().subscription = Subscription::Ready;
    }

    /// Terminates only when the lost receiver could have a live subscription.
    pub(super) fn drop_receiver(&self) {
        let mut state = self.lock();
        match state.subscription {
            Subscription::Untaken | Subscription::Ready | Subscription::Dropped => {
                state.subscription = Subscription::Dropped;
                state.notifications = None;
            }
            _ => self.finish(
                state,
                Terminal::Failed(Arc::new(ConnectionError::NotificationReceiverDropped)),
            ),
        }
    }

    /// Enqueues a decoded notification without waiting for consumption.
    pub(super) fn notify(
        &self,
        notification: super::ServerNotification,
        bytes: usize,
    ) -> Result<(), ConnectionError> {
        let bytes =
            u32::try_from(bytes).expect("the protocol frame limit fits in a semaphore request");
        // Sending can wake the receiver, so release the state lock before enqueueing.
        let queue = self.lock().notifications.clone();
        if let Some(queue) = queue {
            queue.push(notification, bytes)?;
        }
        Ok(())
    }

    /// Reserves the connection's sole subscription before waiting for admission.
    pub(super) fn subscribe(&self) -> Result<Attempt<'_>, ClientError> {
        let mut state = self.lock();
        if let Some(terminal) = &state.terminal {
            return Err(terminal.error());
        }
        match state.subscription {
            Subscription::Untaken => Err(ClientError::NotificationsNotTaken),
            Subscription::Dropped => Err(ClientError::NotificationsUnavailable),
            Subscription::Queued(_) | Subscription::Dispatched(_) => {
                Err(ClientError::SubscriptionPending)
            }
            Subscription::Active => Err(ClientError::AlreadySubscribed),
            Subscription::Uncertain => Err(ClientError::SubscriptionUncertain),
            Subscription::Ready => {
                let id = Arc::new(());
                state.subscription = Subscription::Queued(id.clone());
                Ok(Attempt { shared: self, id })
            }
        }
    }

    fn abandon(&self, attempt: &Arc<()>) {
        let mut state = self.lock();
        match &state.subscription {
            Subscription::Queued(id) if Arc::ptr_eq(id, attempt) => {
                state.subscription = Subscription::Ready;
            }
            Subscription::Dispatched(id) if Arc::ptr_eq(id, attempt) => {
                state.subscription = Subscription::Uncertain;
            }
            _ => {}
        }
    }

    /// Commits a whole frame to the writer only if its caller still wants it.
    pub(super) fn register(&self, id: RequestId, request: Outbound) -> bool {
        let mut state = self.lock();
        if state.terminal.is_some() {
            return false;
        }
        if request.abandoned() {
            drop(state);
            request.expire(self);
            return false;
        }
        if let Reply::Subscribe(attempt, _) = &request.pending.reply {
            if !matches!(&state.subscription, Subscription::Queued(current) if Arc::ptr_eq(current,attempt))
            {
                return false;
            }
            state.subscription = Subscription::Dispatched(attempt.clone());
        }
        state.pending.insert(id, request.pending);
        true
    }

    /// Retires exactly one request and commits any subscription outcome before notification.
    pub(super) fn respond(&self, response: RpcResponse) -> Result<(), ConnectionError> {
        let (id, result) = split_response(response)?;
        let Some(pending) = self.lock().pending.remove(&id) else {
            return Err(ConnectionError::UnexpectedResponseId { actual: id });
        };
        if pending.reply.closed() {
            tracing::debug!(%id, method = pending.method, "discarding late RPC response");
            return Ok(());
        }
        let method = pending.method;
        let result = result.map_err(|error| ClientError::Rpc {
            method,
            error: Box::new(error),
        });
        match pending.reply {
            Reply::Call(tx) => {
                let _ = tx.send(result);
            }
            Reply::Subscribe(attempt, tx) => {
                let result = result.and_then(|value| {
                    let ack: SystemSubscribeEventsResult = serde_json::from_value(value)
                        .map_err(|source| ClientError::InvalidPayload { method, source })?;
                    if !ack.subscribed {
                        return Err(ClientError::InvalidPayload {
                            method,
                            source: serde::de::Error::custom("expected subscribed=true"),
                        });
                    }
                    Ok(ack)
                });
                if self.commit_subscription(&attempt, &result) {
                    let _ = tx.send(result);
                }
            }
        }
        Ok(())
    }

    fn commit_subscription(
        &self,
        attempt: &Arc<()>,
        result: &Result<SystemSubscribeEventsResult, ClientError>,
    ) -> bool {
        let mut state = self.lock();
        // Shutdown or cancellation may have won while the acknowledgment was decoded.
        if state.terminal.is_some()
            || !matches!(&state.subscription, Subscription::Dispatched(current) if Arc::ptr_eq(current, attempt))
        {
            return false;
        }
        state.subscription = match result {
            Ok(_) => Subscription::Active,
            Err(ClientError::Rpc { .. }) => Subscription::Ready,
            Err(_) => Subscription::Uncertain,
        };
        true
    }
}

impl Outbound {
    /// Checks for caller cancellation or deadline expiry before dispatch.
    pub(super) fn abandoned(&self) -> bool {
        self.pending.reply.closed() || self.deadline.is_some_and(|at| Instant::now() >= at)
    }

    /// Completes a skipped request if its caller is still waiting.
    pub(super) fn expire(self, shared: &Shared) {
        self.pending.reply.reject(
            shared,
            ClientError::Timeout {
                stage: TimeoutStage::Rpc {
                    method: self.pending.method,
                },
                timeout: self.timeout,
            },
        );
    }
}

/// Rejects null IDs before routing either handshake or multiplexed responses.
pub(super) fn split_response(
    response: RpcResponse,
) -> Result<(RequestId, Result<Value, harn_protocol::RpcErrorObject>), ConnectionError> {
    match response {
        RpcResponse::Ok { id, result } => Ok((id, Ok(result))),
        RpcResponse::Err {
            id: Some(id),
            error,
        } => Ok((id, Err(error))),
        RpcResponse::Err { id: None, error } => Err(ConnectionError::UncorrelatedRpcError {
            error: Box::new(error),
        }),
    }
}

#[cfg(test)]
mod tests {
    //! Exercises shutdown observation and subscription commit boundaries.

    use std::time::Duration;

    use tokio::time;

    use super::*;
    use crate::transport::notifications;

    #[tokio::test(start_paused = true)]
    async fn shutdown_reaches_current_and_future_waiters() {
        let (shared, _rx) = notifications::channel();
        time::timeout(Duration::from_secs(1), async {
            tokio::join!(biased; shared.stopped(), shared.stopped(), async { shared.close() });
            shared.stopped().await;

            let (failed, _rx) = notifications::channel();
            failed.fail(ConnectionError::UnexpectedEof);
            failed.stopped().await;
        })
        .await
        .unwrap();
    }

    #[test]
    fn shutdown_during_subscription_decode_prevents_commit() {
        let (shared, _rx) = notifications::channel();
        shared.take_receiver();
        let attempt = shared.subscribe().unwrap();
        shared.lock().subscription = Subscription::Dispatched(attempt.id.clone());
        let result = Ok(SystemSubscribeEventsResult {
            subscribed: true,
            latest_event_seq: harn_protocol::EventSeq::new(42),
        });
        shared.close();
        assert!(!shared.commit_subscription(&attempt.id, &result));
        assert!(matches!(shared.error(), Some(ClientError::Closed)));
    }
}
