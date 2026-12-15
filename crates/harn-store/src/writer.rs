//! Single-writer actor serializing all Turso write statements on one dedicated connection.

mod annotation;
mod catalog;
mod thread;

use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{EnvironmentId, EventSeq};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, trace};
use turso::transaction::TransactionBehavior;
use turso::{BatchStatement, Connection};

use crate::codec::map_turso_error;
use crate::error::StoreError;
use crate::models::EnvironmentKind;

pub(crate) use annotation::AnnotationWrite;
pub(crate) use catalog::CatalogWrite;
pub(crate) use thread::ThreadWrite;

use annotation::dispatch_annotation;
use catalog::dispatch_catalog;
use thread::{dispatch_thread, exec_append_events};

/// Caps each group commit at 32 queued appends to bound time spent ahead of other writes.
const MAX_APPEND_EVENT_BATCH: usize = 32;

/// Embedded DDL for initial schema migration `0001_init`.
const MIGRATION_0001_INIT_SQL: &str = include_str!("../migrations/0001_init.sql");

/// Version number recorded in `schema_migrations` for `0001_init.sql`.
const MIGRATION_0001_VERSION: i64 = 1;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0001_NAME: &str = "0001_init";

/// Default display label for the bootstrapped local execution environment.
const LOCAL_ENVIRONMENT_LABEL: &str = "Local";

/// Write command processed sequentially by the single-writer actor.
pub(crate) enum WriteCommand {
    Migrate {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Catalog(CatalogWrite),
    Thread(ThreadWrite),
    Annotation(AnnotationWrite),
    Shutdown {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
}

/// Runs the single-writer actor loop until `Shutdown` is received or all senders drop.
pub(crate) async fn run_writer_loop(mut conn: Connection, mut rx: mpsc::Receiver<WriteCommand>) {
    let mut pending: Option<WriteCommand> = rx.recv().await;
    let mut events = Vec::new();
    let mut replies = Vec::new();
    while let Some(command) = pending.take() {
        match command {
            WriteCommand::Migrate { reply } => {
                let _ = reply.send(exec_migrate(&mut conn).await);
            }
            WriteCommand::Catalog(write) => dispatch_catalog(&mut conn, write).await,
            WriteCommand::Thread(ThreadWrite::AppendEvent { event, reply }) => {
                events.push(event);
                replies.push(reply);
                while events.len() < MAX_APPEND_EVENT_BATCH {
                    match rx.try_recv() {
                        Ok(WriteCommand::Thread(ThreadWrite::AppendEvent { event, reply })) => {
                            events.push(event);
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
                    for (event, reply) in events.drain(..).zip(replies.drain(..)) {
                        dispatch_thread(&mut conn, ThreadWrite::AppendEvent { event, reply }).await;
                    }
                }
            }
            WriteCommand::Thread(write) => dispatch_thread(&mut conn, write).await,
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
