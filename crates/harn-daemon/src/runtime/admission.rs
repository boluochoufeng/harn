//! Serializes idle shutdown with turn reservations and runtime-owned side effects.

use std::sync::{Arc, Mutex, MutexGuard};

use harn_protocol::{DaemonIdentity, RpcErrorKind, RpcErrorObject, SystemShutdownResult};
use tokio::sync::watch;
use tokio::task::JoinSet;

enum AdmissionState {
    Running { operations: u32, turns: u32 },
    Stopping { operations: u32, turns: u32 },
}

impl AdmissionState {
    fn stop(&mut self) {
        if let Self::Running { operations, turns } = *self {
            *self = Self::Stopping { operations, turns };
        }
    }

    fn turns(&mut self) -> &mut u32 {
        match self {
            Self::Running { turns, .. } | Self::Stopping { turns, .. } => turns,
        }
    }
}

struct AdmissionInner {
    state: AdmissionState,
    owned_tasks: JoinSet<()>,
}

/// Owns the single admission boundary shared by shutdown, operations and turns.
#[derive(Clone)]
pub(super) struct Admission(Arc<Mutex<AdmissionInner>>);

struct OperationPermit(Admission);

impl Drop for OperationPermit {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.0.0.lock() {
            let operations = match &mut inner.state {
                AdmissionState::Running { operations, .. }
                | AdmissionState::Stopping { operations, .. } => operations,
            };
            *operations = operations.saturating_sub(1);
        }
    }
}

/// Keeps a turn counted from before its durable claim through terminal cleanup.
pub(super) struct TurnPermit(Admission);

impl Drop for TurnPermit {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.0.0.lock() {
            let turns = inner.state.turns();
            *turns = turns.saturating_sub(1);
        }
    }
}

/// Defers the stop signal until the response is written or the connection task is dropped.
pub(crate) struct ShutdownCommit(Option<watch::Sender<bool>>);

impl ShutdownCommit {
    fn new(tx: watch::Sender<bool>) -> Self {
        Self(Some(tx))
    }

    /// Signals the accept loop after closing the requesting connection.
    pub(crate) fn trigger(mut self) {
        self.signal();
    }

    fn signal(&mut self) {
        if let Some(tx) = self.0.take() {
            tx.send_replace(true);
        }
    }
}

impl Drop for ShutdownCommit {
    fn drop(&mut self) {
        self.signal();
    }
}

impl Admission {
    /// Starts accepting work with no outstanding permits.
    pub(super) fn new() -> Self {
        Self(Arc::new(Mutex::new(AdmissionInner {
            state: AdmissionState::Running {
                operations: 0,
                turns: 0,
            },
            owned_tasks: JoinSet::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, AdmissionInner> {
        self.0
            .lock()
            .expect("admission counters and task ownership must remain consistent")
    }

    /// Counts reserved, launching, streaming and closing turns.
    pub(super) fn active_turn_count(&self) -> u32 {
        *self.lock().state.turns()
    }

    /// Includes the interval between accepting shutdown and sending its response.
    pub(super) fn is_stopping(&self, shutdown_tx: &watch::Sender<bool>) -> bool {
        matches!(self.lock().state, AdmissionState::Stopping { .. }) || *shutdown_tx.borrow()
    }

    /// Registers a task in the same critical section that admits its side effects.
    ///
    /// # Errors
    ///
    /// Rejects work during shutdown or when the operation count would overflow.
    pub(super) fn spawn_owned(
        &self,
        shutdown_tx: &watch::Sender<bool>,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), RpcErrorObject> {
        let mut inner = self.lock();
        let operations = match &mut inner.state {
            AdmissionState::Running { operations, .. } if !*shutdown_tx.borrow() => operations,
            _ => return Err(RpcErrorObject::internal_error("daemon is shutting down")),
        };
        *operations = operations
            .checked_add(1)
            .ok_or_else(|| RpcErrorObject::internal_error("too many active operations"))?;
        let permit = OperationPermit(self.clone());
        while inner.owned_tasks.try_join_next().is_some() {}
        inner.owned_tasks.spawn(async move {
            let _permit = permit;
            task.await;
        });
        Ok(())
    }

    fn reserve_turns(
        &self,
        count: u32,
        shutdown_tx: &watch::Sender<bool>,
    ) -> Result<(), RpcErrorObject> {
        let mut inner = self.lock();
        let turns = match &mut inner.state {
            AdmissionState::Running { turns, .. } if !*shutdown_tx.borrow() => turns,
            _ => return Err(RpcErrorObject::internal_error("daemon is shutting down")),
        };
        *turns = turns
            .checked_add(count)
            .ok_or_else(|| RpcErrorObject::internal_error("too many active turns"))?;
        Ok(())
    }

    /// Admits one turn before writing its claim.
    ///
    /// # Errors
    ///
    /// Rejects shutdown or counter overflow.
    pub(super) fn try_enter_turn(
        &self,
        shutdown_tx: &watch::Sender<bool>,
    ) -> Result<TurnPermit, RpcErrorObject> {
        self.reserve_turns(1, shutdown_tx)?;
        Ok(TurnPermit(self.clone()))
    }

    /// Admits every child in a worker batch together.
    ///
    /// # Errors
    ///
    /// Rejects shutdown or counter overflow without reserving any children.
    pub(super) fn try_enter_turns(
        &self,
        count: usize,
        shutdown_tx: &watch::Sender<bool>,
    ) -> Result<Vec<TurnPermit>, RpcErrorObject> {
        let count = u32::try_from(count)
            .map_err(|_| RpcErrorObject::internal_error("too many active turns"))?;
        self.reserve_turns(count, shutdown_tx)?;
        Ok((0..count).map(|_| TurnPermit(self.clone())).collect())
    }

    /// Tracks session eviction by an already admitted cancellation, even during forced drain.
    pub(super) fn enter_closing_turn(&self) -> TurnPermit {
        let mut inner = self.lock();
        let turns = inner.state.turns();
        *turns = turns
            .checked_add(1)
            .expect("each closing turn owns a distinct live session");
        TurnPermit(self.clone())
    }

    /// Closes admission atomically with checking both counters and defers the stop signal.
    ///
    /// # Errors
    ///
    /// Reports in-flight work or an already accepted shutdown.
    pub(super) fn request_idle_shutdown(
        &self,
        identity: &DaemonIdentity,
        shutdown_tx: &watch::Sender<bool>,
    ) -> Result<(SystemShutdownResult, ShutdownCommit), RpcErrorObject> {
        let mut inner = self.lock();
        let (operations, turns) = match inner.state {
            AdmissionState::Running { operations, turns } if !*shutdown_tx.borrow() => {
                (operations, turns)
            }
            _ => {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    "daemon is already shutting down",
                ));
            }
        };
        if operations != 0 || turns != 0 {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::DaemonBusy {
                    active_turns: turns,
                    active_operations: operations,
                },
                format!(
                    "cannot shut down harnd while {turns} active turn(s) and {operations} operation(s) are in flight"
                ),
            ));
        }
        inner.state.stop();
        Ok((
            SystemShutdownResult {
                instance_id: identity.instance_id.clone(),
                pid: identity.pid,
            },
            ShutdownCommit::new(shutdown_tx.clone()),
        ))
    }

    /// Prevents new work while existing connections are drained.
    pub(super) fn mark_stopping(&self) {
        self.lock().state.stop();
    }

    /// Closes admission and transfers all registered operations to the shutdown drain.
    pub(super) fn begin_forced_shutdown_and_take_tasks(&self) -> JoinSet<()> {
        let mut inner = self.lock();
        inner.state.stop();
        std::mem::take(&mut inner.owned_tasks)
    }
}

#[cfg(test)]
mod tests {
    //! Exercises permit lifetimes at the admission boundary.

    use super::*;
    use crate::server::test_identity;

    #[test]
    fn permit_drops_tolerate_poisoned_admission() {
        let admission = Admission::new();
        let turn = admission.try_enter_turn(&watch::channel(false).0).unwrap();
        let operation = OperationPermit(admission.clone());
        let failed = std::thread::spawn(move || {
            let _guard = admission.lock();
            panic!("simulate a panic during admission");
        });
        assert!(failed.join().is_err());
        drop((turn, operation));
    }

    #[tokio::test]
    async fn dropping_an_unsent_shutdown_commit_signals_exactly_once() {
        let admission = Admission::new();
        let (tx, mut rx) = watch::channel(false);
        let identity = test_identity();
        let (_, commit) = admission.request_idle_shutdown(&identity, &tx).unwrap();
        assert!(admission.is_stopping(&tx));
        assert!(!*rx.borrow());
        assert!(admission.try_enter_turn(&tx).is_err());
        assert!(admission.try_enter_turns(2, &tx).is_err());
        assert!(admission.spawn_owned(&tx, async {}).is_err());
        assert!(
            matches!(admission.request_idle_shutdown(&identity, &tx), Err(error)
            if error.kind() == Some(&RpcErrorKind::InvalidStateTransition))
        );
        let task = tokio::spawn(async move {
            std::future::pending::<()>().await;
            commit.trigger();
        });
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(*rx.borrow_and_update());
        assert!(!rx.has_changed().unwrap());
    }

    #[tokio::test]
    async fn forced_drain_preserves_counts_and_allows_only_closing_turns() {
        let admission = Admission::new();
        let tx = watch::channel(false).0;
        let permits = admission.try_enter_turns(2, &tx).unwrap();
        assert!(admission.try_enter_turns(u32::MAX as usize, &tx).is_err());
        admission.spawn_owned(&tx, std::future::pending()).unwrap();
        assert!(
            matches!(admission.request_idle_shutdown(&test_identity(), &tx), Err(error)
            if error.kind() == Some(&RpcErrorKind::DaemonBusy {active_turns: 2, active_operations: 1}))
        );
        admission.mark_stopping();
        let closing = admission.enter_closing_turn();
        let mut tasks = admission.begin_forced_shutdown_and_take_tasks();
        assert_eq!(admission.active_turn_count(), 3);
        assert!(admission.try_enter_turn(&tx).is_err());
        drop(permits);
        assert_eq!(admission.active_turn_count(), 1);
        drop(closing);
        tasks.shutdown().await;
        assert!(matches!(
            admission.lock().state,
            AdmissionState::Stopping {
                turns: 0,
                operations: 0
            }
        ));
    }
}
