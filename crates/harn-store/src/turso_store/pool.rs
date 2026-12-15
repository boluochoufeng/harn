//! Read connection pool, SQLite PRAGMA setup, and Unix database file permission hardening.

use std::path::Path;
use std::sync::Mutex;

use turso::{Connection, Database};

use super::{BUSY_TIMEOUT_MS, MAX_POOLED_READ_CONNECTIONS};
use crate::codec::map_turso_error;
use crate::error::StoreError;

/// Lightweight pool of PRAGMA-initialized read connections isolated from the single writer.
pub(super) struct ReadPool {
    db: Database,
    idle: Mutex<Vec<Connection>>,
}

impl ReadPool {
    pub(super) fn new(db: Database) -> Self {
        Self {
            db,
            idle: Mutex::new(Vec::with_capacity(MAX_POOLED_READ_CONNECTIONS)),
        }
    }

    pub(super) async fn acquire(&self) -> Result<PooledReadConn<'_>, StoreError> {
        // Turso futures are runtime-agnostic and complete synchronously on cache hits;
        // participate in Tokio's cooperative budget so tight read loops yield to other tasks.
        tokio::task::coop::consume_budget().await;

        let cached = {
            let mut guard = self.idle.lock().expect("read pool mutex poisoned");
            guard.pop()
        };

        let conn = if let Some(conn) = cached {
            conn
        } else {
            let conn = self.db.connect().map_err(map_turso_error)?;
            configure_connection(&conn).await?;
            conn
        };

        Ok(PooledReadConn { pool: self, conn })
    }

    fn return_conn(&self, conn: Connection) {
        let mut guard = self.idle.lock().expect("read pool mutex poisoned");
        if guard.len() < MAX_POOLED_READ_CONNECTIONS {
            guard.push(conn);
        }
    }

    pub(super) fn clear(&self) {
        let mut guard = self.idle.lock().expect("read pool mutex poisoned");
        guard.clear();
    }
}

/// Checked-out read connection that is only returned to the pool after a clean query completion.
pub(super) struct PooledReadConn<'a> {
    pool: &'a ReadPool,
    conn: Connection,
}

impl PooledReadConn<'_> {
    pub(super) fn connection(&self) -> &Connection {
        &self.conn
    }

    pub(super) fn recycle(self) {
        self.pool.return_conn(self.conn);
    }
}

pub(super) async fn configure_connection(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update("foreign_keys", "ON")
        .await
        .map_err(map_turso_error)?;
    conn.pragma_update("busy_timeout", BUSY_TIMEOUT_MS)
        .await
        .map_err(map_turso_error)?;
    conn.pragma_update("temp_store", "MEMORY")
        .await
        .map_err(map_turso_error)?;
    Ok(())
}

pub(super) fn prepare_database_path(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        #[cfg(unix)]
        let parent_existed = parent.exists();
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(parent)?;
        #[cfg(unix)]
        if !parent_existed {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

pub(super) fn harden_database_file_permissions(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, mode.clone())?;
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar_path = std::path::PathBuf::from(sidecar);
            if sidecar_path.exists() {
                std::fs::set_permissions(&sidecar_path, mode.clone())?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;

    Ok(())
}
