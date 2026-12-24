//! Owns a handshaken connection and supervises its independent read and write tasks.

mod handshake;
mod methods;
mod notifications;
mod pending;
mod reader;
mod writer;

use std::future::{Future, poll_fn};
use std::io;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use harn_protocol::{ClientKind, SystemHelloResult};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{self, Instant};

use crate::{ClientConfig, ClientError, ConnectionError, IoOperation, TimeoutStage};

pub use notifications::{NotificationReceiver, ServerNotification};
use pending::{Pending, Shared};

/// Reserves the first request on every socket for the mandatory hello exchange.
const HELLO_ID: i64 = 1;
/// Limits buffered request payloads when the daemon stops reading.
const OUTBOUND_QUEUE_CAPACITY: usize = 8;

/// Owns the Unix socket session and aborts both tasks on drop.
#[derive(Debug)]
pub struct DaemonClient {
    config: ClientConfig,
    hello: SystemHelloResult,
    handle: ClientHandle,
    notifications: Option<NotificationReceiver>,
    workers: JoinSet<io::Result<()>>,
}

/// Issues concurrent RPCs while the owning [`DaemonClient`] remains alive.
///
/// Calls share one bounded admission queue per connection. A timeout or cancellation
/// after dispatch leaves the request outstanding until the daemon responds. The
/// client never automatically retries a call.
#[derive(Debug, Clone)]
pub struct ClientHandle {
    shared: Arc<Shared>,
    outbound: mpsc::Sender<Outbound>,
    standard: Duration,
    extended: Duration,
}

struct Outbound {
    params: Option<serde_json::Value>,
    pending: Pending,
    deadline: Option<Instant>,
    timeout: Duration,
}

impl DaemonClient {
    /// Connects and completes `system.hello` within one shared timeout on the current Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns the socket, deadline, protocol or server error that prevented the handshake.
    ///
    /// # Cancel safety
    ///
    /// Cancellation drops the socket before any workers are spawned.
    pub async fn connect(config: &ClientConfig) -> Result<Self, ClientError> {
        let (shared, notifications) = notifications::channel();
        let (hello, reader, mut writer) = handshake::connect(config, &shared).await?;
        let (outbound, mut queue) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
        let mut workers = JoinSet::new();

        let read = Worker(shared.clone());
        workers.spawn(async move {
            read.run(reader::run(reader, &read.0)).await;
            Ok(())
        });
        let write = Worker(shared.clone());
        workers.spawn(async move {
            write
                .run(writer::run(&mut writer, &mut queue, &write.0))
                .await;
            if write.0.closed_locally() {
                writer::shutdown(&mut writer).await?;
            }
            Ok(())
        });
        Ok(Self {
            config: config.clone(),
            handle: ClientHandle {
                shared,
                outbound,
                standard: config.rpc_timeout(),
                extended: config.extended_rpc_timeout(),
            },
            hello,
            notifications: Some(notifications),
            workers,
        })
    }

    /// Returns a shareable handle for issuing typed requests on this session.
    #[must_use]
    pub fn handle(&self) -> ClientHandle {
        self.handle.clone()
    }

    /// Transfers the sole ordered stream, including any already buffered notifications.
    #[must_use]
    pub fn take_notifications(&mut self) -> Option<NotificationReceiver> {
        let receiver = self.notifications.take()?;
        self.handle.shared.take_receiver();
        Some(receiver)
    }

    /// Returns the socket path used to establish this connection.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.config.socket_path()
    }

    /// Returns the identity announced during the handshake.
    #[must_use]
    pub const fn client_kind(&self) -> ClientKind {
        self.config.client_kind()
    }

    /// Returns the per-request budget for standard control-plane calls.
    #[must_use]
    pub const fn rpc_timeout(&self) -> Duration {
        self.config.rpc_timeout()
    }

    /// Returns the budget for extended operations including subscription setup.
    #[must_use]
    pub const fn extended_rpc_timeout(&self) -> Duration {
        self.config.extended_rpc_timeout()
    }

    /// Returns the server metadata received during the handshake.
    #[must_use]
    pub const fn hello(&self) -> &SystemHelloResult {
        &self.hello
    }

    /// Reports whether the connection still admits new requests.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.handle.is_open()
    }

    /// Stops admission, wakes callers, shuts down the writer and joins both workers.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Io`] for unexpected socket shutdown failures. Otherwise
    /// reports [`ConnectionError::TaskTerminated`] if either worker panicked.
    ///
    /// # Cancel safety
    ///
    /// Cancellation aborts any workers that have yet to finish.
    pub async fn close(mut self) -> Result<(), ClientError> {
        self.close_session().await
    }

    /// Joins both halves after accepted shutdown or explicit client close.
    ///
    /// # Errors
    ///
    /// Reports writer shutdown errors and worker task failures.
    pub(crate) async fn close_session(&mut self) -> Result<(), ClientError> {
        self.handle.shared.close();
        join_workers(&mut self.workers).await
    }
}

async fn join_workers(workers: &mut JoinSet<io::Result<()>>) -> Result<(), ClientError> {
    let mut result = Ok(());
    while let Some(exit) = workers.join_next().await {
        match exit {
            Ok(Err(source)) => {
                result = Err(ClientError::Io {
                    operation: IoOperation::Close,
                    source,
                });
            }
            Err(error) if error.is_panic() && result.is_ok() => {
                result = Err(ConnectionError::TaskTerminated.into());
            }
            _ => {}
        }
    }
    result
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.handle.shared.close();
    }
}

impl ClientHandle {
    /// Reports whether the connection still admits new requests.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.shared.error().is_none()
    }
}

// Constructed before spawn so even a task dropped before its first poll terminates its peer.
struct Worker(Arc<Shared>);

impl Worker {
    async fn run(&self, operation: impl Future<Output = Result<(), ConnectionError>>) {
        let mut stopped = pin!(self.0.stopped());
        let mut operation = pin!(operation);
        let result = poll_fn(|cx| {
            if stopped.as_mut().poll(cx).is_ready() {
                Poll::Ready(Ok(()))
            } else {
                operation.as_mut().poll(cx)
            }
        })
        .await;
        if let Err(error) = result {
            self.0.fail(error);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.error().is_none() {
            self.0.fail(ConnectionError::TaskTerminated);
        }
    }
}

async fn before_deadline<T>(
    deadline: Option<Instant>,
    timeout: Duration,
    stage: TimeoutStage,
    operation: impl Future<Output = Result<T, ClientError>>,
) -> Result<T, ClientError> {
    match deadline {
        Some(at) => time::timeout_at(at, operation)
            .await
            .map_err(|_| ClientError::Timeout { stage, timeout })?,
        None => operation.await,
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync + 'static>() {}
    const fn assert_clone<T: Clone>() {}
    assert_send_sync::<ClientConfig>();
    assert_send_sync::<DaemonClient>();
    assert_send_sync::<ClientHandle>();
    assert_clone::<ClientHandle>();
    assert_send_sync::<NotificationReceiver>();
    assert_send_sync::<ServerNotification>();
};

#[cfg(test)]
mod tests {
    //! Checks worker shutdown independently of races between the two socket halves.

    use harn_protocol::LineReadError;
    use tokio::net::UnixStream;

    use super::*;

    #[test]
    fn client_futures_are_send() {
        fn check_send<T: Send>(_: T) {}
        fn check(
            cfg: &ClientConfig,
            owner: DaemonClient,
            h: ClientHandle,
            rx: &mut NotificationReceiver,
        ) {
            check_send(DaemonClient::connect(cfg));
            check_send(owner.close());
            check_send(rx.recv());
            check_send(h.subscribe_events(&Default::default()));
            check_send(async move { h.status().await });
        }
        let _ = check;
    }

    #[tokio::test]
    async fn worker_failures_wake_all_callers_with_the_same_cause() {
        for operation in [IoOperation::Write, IoOperation::Read] {
            let (shared, mut rx) = notifications::channel();
            let (outbound, mut queue) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
            let handle = ClientHandle {
                shared: shared.clone(),
                outbound,
                standard: Duration::MAX,
                extended: Duration::MAX,
            };
            let (socket, peer) = UnixStream::pair().unwrap();
            let (_, mut write) = socket.into_split();
            drop(peer);
            let worker = Worker(shared);
            let (first, second, ()) = tokio::join!(biased; handle.status(), handle.status(), async {
                match operation {
                    IoOperation::Write => worker.run(writer::run(&mut write, &mut queue, &worker.0)).await,
                    IoOperation::Read => worker.run(async {
                        Err(LineReadError::Io(io::ErrorKind::ConnectionReset.into()).into())
                    }).await,
                    IoOperation::Close => unreachable!(),
                }
            });
            let ClientError::Connection(cause) = rx.recv().await.unwrap_err() else {
                panic!("expected a fatal socket failure")
            };
            assert!(
                matches!(*cause,ConnectionError::Io {operation: actual,..} if actual == operation)
            );
            for result in [first, second] {
                assert!(
                    matches!(result, Err(ClientError::Connection(ref other)) if Arc::ptr_eq(other, &cause))
                );
            }
        }
    }

    #[tokio::test]
    async fn worker_panic_is_reported_after_joining_the_remaining_worker() {
        let mut workers = JoinSet::new();
        workers.spawn(async { panic!("simulated worker panic") });
        workers.spawn(async {
            tokio::task::yield_now().await;
            Ok(())
        });

        let error = join_workers(&mut workers).await.unwrap_err();
        assert!(matches!(
            error.connection_error(),
            Some(ConnectionError::TaskTerminated)
        ));
        assert!(workers.is_empty());
    }

    #[tokio::test]
    async fn shutdown_io_error_takes_priority_over_worker_panic() {
        let mut workers = JoinSet::new();
        workers.spawn(async { Err(io::Error::other("shutdown failed")) });
        workers.spawn(async { panic!("simulated worker panic") });
        assert!(matches!(
            join_workers(&mut workers).await,
            Err(ClientError::Io {
                operation: IoOperation::Close,
                ..
            })
        ));
        assert!(workers.is_empty());
    }

    #[tokio::test]
    async fn unexpected_worker_drop_finishes_the_stream() {
        let (shared, mut rx) = notifications::channel();
        drop(Worker(shared));
        assert!(matches!(
            rx.recv().await.unwrap_err().connection_error(),
            Some(ConnectionError::TaskTerminated)
        ));
        assert!(rx.recv().await.unwrap().is_none());
    }
}
