//! Single-writer actor serializing all Turso write statements on one dedicated connection.

mod annotation;
mod batch_receipt;
mod catalog;
mod request;
mod thread;
mod worker;

use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{EnvironmentId, EventSeq};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, trace};
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{BatchStatement, Connection};

use super::codec::map_turso_error;
use crate::error::StoreError;
use crate::models::EnvironmentKind;

pub(super) use annotation::AnnotationWrite;
pub(super) use batch_receipt::{BatchWrite, pending_batches};
pub(super) use catalog::CatalogWrite;
pub(super) use thread::ThreadWrite;
pub(super) use worker::{DeliveryUpdate, WorkerWrite};

use annotation::dispatch_annotation;
use catalog::dispatch_catalog;
use thread::{dispatch_thread, exec_append_events};

/// Caps each group commit at 32 queued appends to bound time spent ahead of other writes.
const MAX_APPEND_EVENT_BATCH: usize = 32;

/// Embedded DDL for initial schema migration `0001_init`.
const MIGRATION_0001_INIT_SQL: &str = include_str!("../../migrations/0001_init.sql");

/// Version number recorded in `schema_migrations` for `0001_init.sql`.
const MIGRATION_0001_VERSION: i64 = 1;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0001_NAME: &str = "0001_init";

/// Default display label for the bootstrapped local execution environment.
const LOCAL_ENVIRONMENT_LABEL: &str = "Local";

/// Write command processed sequentially by the single-writer actor.
pub(super) enum WriteCommand {
    Migrate {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Catalog(CatalogWrite),
    Thread(ThreadWrite),
    Worker(WorkerWrite),
    Annotation(AnnotationWrite),
    Batch(BatchWrite),
    Shutdown {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
}

/// Runs the single-writer actor loop until `Shutdown` is received or all senders drop.
pub(super) async fn run_writer_loop(mut conn: Connection, mut rx: mpsc::Receiver<WriteCommand>) {
    let mut pending: Option<WriteCommand> = rx.recv().await;
    let mut events = Vec::new();
    let mut replies = Vec::new();
    while let Some(command) = pending.take() {
        match command {
            WriteCommand::Migrate { reply } => {
                let _ = reply.send(exec_migrate(&mut conn).await);
            }
            WriteCommand::Catalog(write) => dispatch_catalog(&mut conn, write).await,
            WriteCommand::Thread(ThreadWrite::AppendEvent {
                event,
                receipt,
                reply,
            }) => {
                events.push((event, receipt));
                replies.push(reply);
                while events.len() < MAX_APPEND_EVENT_BATCH {
                    match rx.try_recv() {
                        Ok(WriteCommand::Thread(ThreadWrite::AppendEvent {
                            event,
                            receipt,
                            reply,
                        })) => {
                            events.push((event, receipt));
                            replies.push(reply);
                        }
                        Ok(other) => {
                            pending = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }

                if events.len() > 1
                    && let Ok(first) = exec_append_events(&mut conn, &events).await
                {
                    events.clear();
                    for (offset, reply) in (0..).zip(replies.drain(..)) {
                        let _ = reply.send(Ok(EventSeq::new(first.as_i64() + offset)));
                    }
                } else {
                    // Replay failed batches in order so each caller gets its own result.
                    for ((event, receipt), reply) in events.drain(..).zip(replies.drain(..)) {
                        dispatch_thread(
                            &mut conn,
                            ThreadWrite::AppendEvent {
                                event,
                                receipt,
                                reply,
                            },
                        )
                        .await;
                    }
                }
            }
            WriteCommand::Worker(write) => worker::dispatch_worker(&mut conn, write).await,
            WriteCommand::Thread(write) => dispatch_thread(&mut conn, write).await,
            WriteCommand::Batch(write) => batch_receipt::dispatch(&mut conn, write).await,
            WriteCommand::Annotation(write) => dispatch_annotation(&mut conn, write).await,
            WriteCommand::Shutdown { reply } => {
                debug!("flushing turso writer connection before shutdown");
                let _ = reply.send(conn.cacheflush().map_err(map_turso_error));
                break;
            }
        }
        if pending.is_none() {
            pending = rx.recv().await;
        }
    }
    trace!("turso single-writer actor exited");
}

fn now_unix_ms() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
}

async fn exec_migrate(conn: &mut Connection) -> Result<(), StoreError> {
    conn.execute_batch(MIGRATION_0001_INIT_SQL)
        .await
        .map_err(map_turso_error)?;

    let now = now_unix_ms();
    let local_env_id = EnvironmentId::local();
    let statements = [
        BatchStatement::new(
            "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at_ms) \
             VALUES (?1, ?2, ?3)",
            (MIGRATION_0001_VERSION, MIGRATION_0001_NAME, now),
        )
        .map_err(map_turso_error)?,
        BatchStatement::new(
            "INSERT OR IGNORE INTO environments (id, kind, label, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                local_env_id.as_str(),
                EnvironmentKind::Local.as_str(),
                LOCAL_ENVIRONMENT_LABEL,
                now,
                now,
            ),
        )
        .map_err(map_turso_error)?,
        BatchStatement::new(
            "INSERT OR IGNORE INTO event_seq_state (id, last_seq) VALUES (1, 0)",
            (),
        )
        .map_err(map_turso_error)?,
    ];

    conn.transactional_batch(statements, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    Ok(())
}

/// Runs a serialized write, preserving the original error on rollback.
pub(super) async fn immediate<T>(
    conn: &mut Connection,
    operation: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    match operation(&tx).await {
        Ok(result) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(result)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    //! Exercises the actor with a full command sequence queued before its first receive.

    use harn_protocol::{EventPayload, ThreadId, ThreadStatus, TurnId, UserMessageEvent};

    use super::*;
    use crate::models::{NewEvent, ThreadTransitionCommit};

    async fn seeded_connection() -> Connection {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let mut conn = db.connect().unwrap();
        conn.pragma_update("foreign_keys", "ON").await.unwrap();
        exec_migrate(&mut conn).await.unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, environment_id, name, root_path, default_base_ref,
                                   created_at_ms, updated_at_ms)
             VALUES ('prj_1', 'local', 'test', '/repo', 'main', 0, 0);
             INSERT INTO workspaces (id, project_id, name, vcs_kind, path, branch_or_change,
                                     base_ref, sort_order, created_at_ms, updated_at_ms)
             VALUES ('ws_1', 'prj_1', 'main', 'project_folder', '/repo', 'main', 'main', 0, 0, 0);
             INSERT INTO provider_instances (id, driver_kind, label, isolation,worker_access,revision,created_at_ms, updated_at_ms)
             VALUES ('prv_1', 'codex', 'test','managed','enabled',1, 0, 0);
             INSERT INTO threads (id, workspace_id, provider_instance_id, title, status,
                                  created_at_ms, updated_at_ms)
             VALUES ('thr_1', 'ws_1', 'prv_1', 'test', 'idle', 0, 0);
             CREATE TABLE writes (last_seq INTEGER);
             CREATE TRIGGER observe_writes AFTER UPDATE ON event_seq_state BEGIN
                 INSERT INTO writes VALUES (NEW.last_seq);
             END;",
        )
        .await
        .unwrap();
        conn
    }

    fn event(created_at_ms: i64) -> NewEvent {
        NewEvent {
            thread_id: ThreadId::try_new("thr_1").unwrap(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: format!("message {created_at_ms}"),
                context: None,
            }),
            created_at_ms,
        }
    }

    fn enqueue_append(
        tx: &mpsc::Sender<WriteCommand>,
        event: NewEvent,
    ) -> oneshot::Receiver<Result<EventSeq, StoreError>> {
        let (reply, rx) = oneshot::channel();
        tx.try_send(WriteCommand::Thread(ThreadWrite::AppendEvent {
            receipt: None,
            event,
            reply,
        }))
        .unwrap();
        rx
    }

    async fn assert_appends(conn: &Connection, boundaries: &[i64], timestamps: &[i64]) {
        let mut writes = conn
            .query("SELECT last_seq FROM writes ORDER BY rowid", ())
            .await
            .unwrap();
        for &expected in boundaries {
            let row = writes.next().await.unwrap().unwrap();
            assert_eq!(row.get::<i64>(0).unwrap(), expected);
        }
        assert!(writes.next().await.unwrap().is_none());
        drop(writes);

        let mut events = conn
            .query("SELECT seq, created_at_ms FROM events ORDER BY seq", ())
            .await
            .unwrap();
        for (seq, &timestamp) in (1..).zip(timestamps) {
            let row = events.next().await.unwrap().unwrap();
            assert_eq!(row.get::<i64>(0).unwrap(), seq);
            assert_eq!(row.get::<i64>(1).unwrap(), timestamp);
        }
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn receipt_checks_and_boot_validation_reject_inconsistent_rows() {
        let mut conn = seeded_connection().await;
        exec_migrate(&mut conn).await.unwrap();
        for invalid in [
            "'create','created',NULL,NULL,NULL,NULL",
            "'enqueue','not_committed',NULL,NULL,NULL,NULL",
            "'send_message','persisted',NULL,'turn',NULL,NULL",
            "'send_message','enqueued',NULL,NULL,NULL,1",
            "'send_message','not_committed',NULL,'turn',NULL,NULL",
        ] {
            let sql = format!(
                "INSERT INTO client_requests (client_request_id,target_id,kind,state,created_thread_id,turn_id,event_seq,queue_revision) VALUES ('req','thr_1',{invalid})"
            );
            assert!(conn.execute(&sql, ()).await.is_err(), "{invalid}");
        }
        conn.execute("INSERT INTO client_requests (client_request_id,target_id,kind,state,turn_id) VALUES ('req','thr_1','send_message','launching','orphan')",()).await.unwrap();
        assert!(matches!(
            immediate(&mut conn, async |tx| request::recover(tx).await).await,
            Err(StoreError::CorruptedData { .. })
        ));
    }

    #[tokio::test]
    async fn failed_event_batch_rolls_back_receipt_and_reuses_the_correct_sequence() {
        use harn_protocol::{
            ThreadReconcileRequestParams, ThreadReconcileRequestResult as Receipt,
            ThreadRequestTarget,
        };
        let mut conn = seeded_connection().await;
        let mut user = event(1);
        let query = ThreadReconcileRequestParams {
            client_request_id: "req".parse().unwrap(),
            target: ThreadRequestTarget::SendMessage {
                thread_id: user.thread_id.clone(),
            },
        };
        let turn_id: TurnId = "turn".parse().unwrap();
        user.turn_id = Some(turn_id.clone());
        if let EventPayload::UserMessage(message) = &mut user.payload {
            message.client_request_id = Some(query.client_request_id.clone());
        }
        let (reply, rx) = oneshot::channel();
        dispatch_thread(
            &mut conn,
            ThreadWrite::TransitionThreadStatus {
                request: Some(crate::LaunchReceipt::Direct(
                    query.client_request_id.clone(),
                )),
                thread_id: user.thread_id.clone(),
                expected: ThreadStatus::Idle,
                next: ThreadStatus::Running {
                    turn_id: turn_id.clone(),
                },
                reply,
            },
        )
        .await;
        rx.await.unwrap().unwrap();
        let missing = NewEvent {
            thread_id: "missing".parse().unwrap(),
            ..event(2)
        };
        assert!(
            exec_append_events(
                &mut conn,
                &[
                    (
                        user.clone(),
                        Some(Box::new(crate::LaunchReceipt::Direct(
                            query.client_request_id.clone()
                        )))
                    ),
                    (missing, None)
                ]
            )
            .await
            .is_err()
        );
        assert_eq!(
            immediate(&mut conn, async |tx| request::reconcile(tx, query.clone())
                .await)
            .await
            .unwrap(),
            Receipt::Launching {
                turn_id: turn_id.clone()
            }
        );
        let event_seq = exec_append_events(
            &mut conn,
            &[(
                user,
                Some(Box::new(crate::LaunchReceipt::Direct(
                    query.client_request_id.clone(),
                ))),
            )],
        )
        .await
        .unwrap();
        assert_eq!(event_seq, EventSeq(1));
        assert_eq!(
            immediate(&mut conn, async |tx| request::reconcile(tx, query).await)
                .await
                .unwrap(),
            Receipt::Persisted { turn_id, event_seq }
        );
    }

    #[tokio::test]
    async fn contiguous_appends_split_after_32_events() {
        let conn = seeded_connection().await;
        let (tx, rx) = mpsc::channel(33);
        let replies: Vec<_> = (1..=33).map(|i| enqueue_append(&tx, event(i))).collect();
        drop(tx);
        run_writer_loop(conn.clone(), rx).await;

        for (expected, reply) in (1..).zip(replies) {
            assert_eq!(reply.await.unwrap().unwrap(), EventSeq::new(expected));
        }
        assert_appends(&conn, &[32, 33], &(1..=33).collect::<Vec<_>>()).await;
    }

    #[tokio::test]
    async fn failed_batch_rolls_back_before_replaying_individual_appends() {
        let conn = seeded_connection().await;
        let (tx, rx) = mpsc::channel(3);
        let first = enqueue_append(&tx, event(1));
        let missing = enqueue_append(
            &tx,
            NewEvent {
                thread_id: ThreadId::try_new("thr_missing").unwrap(),
                ..event(2)
            },
        );
        let last = enqueue_append(&tx, event(3));
        drop(tx);
        run_writer_loop(conn.clone(), rx).await;

        assert_eq!(first.await.unwrap().unwrap(), EventSeq::new(1));
        assert!(matches!(
            missing.await.unwrap(),
            Err(StoreError::ConstraintViolation { .. })
        ));
        assert_eq!(last.await.unwrap().unwrap(), EventSeq::new(2));
        assert_appends(&conn, &[1, 2], &[1, 3]).await;
    }

    #[tokio::test]
    async fn transition_and_shutdown_preserve_fifo_with_dropped_replies() {
        let conn = seeded_connection().await;
        let (tx, rx) = mpsc::channel(7);
        let first = enqueue_append(&tx, event(1));
        let second = enqueue_append(&tx, event(2));
        let (reply, transition) = oneshot::channel();
        let commit = ThreadTransitionCommit {
            worker_effect: None,
            thread_id: ThreadId::try_new("thr_1").unwrap(),
            expected: ThreadStatus::Idle,
            next: ThreadStatus::Running {
                turn_id: TurnId::try_new("trn_fifo").unwrap(),
            },
            event: event(3),
            queue: None,
        };
        tx.try_send(WriteCommand::Thread(
            ThreadWrite::TransitionThreadStatusWithEvent {
                commit: Box::new(commit),
                reply,
            },
        ))
        .unwrap();
        let after = enqueue_append(&tx, event(4));
        drop(enqueue_append(&tx, event(5)));
        drop(enqueue_append(&tx, event(6)));
        let (reply, shutdown) = oneshot::channel();
        tx.try_send(WriteCommand::Shutdown { reply }).unwrap();
        drop(tx);
        run_writer_loop(conn.clone(), rx).await;

        for (expected, reply) in (1..).zip([first, second, transition, after]) {
            assert_eq!(reply.await.unwrap().unwrap(), EventSeq::new(expected));
        }
        shutdown.await.unwrap().unwrap();
        assert_appends(&conn, &[2, 3, 6], &[1, 2, 3, 4, 5, 6]).await;
    }
}
