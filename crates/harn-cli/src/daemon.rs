//! Owns the CLI command's daemon session and presents shared client errors.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use harn_client::{
    ClientConfig, ClientError, ConnectionError, DaemonClient, NotificationReceiver, TimeoutStage,
};
use harn_protocol::{
    ClientKind, METHOD_PROJECT_REMOVE, METHOD_SYSTEM_HELLO, METHOD_WORKSPACE_REMOVE, RpcErrorKind,
    RpcErrorObject, SystemShutdownResult, WorkspaceId,
};
use tokio::net::UnixStream;
use tokio::time;

/// Bounds the CLI wait for the accepted daemon to release its endpoint.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Limits filesystem checks while harnd drains connections and closes storage.
const STOP_POLL: Duration = Duration::from_millis(25);
/// Allows normal socket removal before probing for a stale listener.
const STOP_CONNECT_GRACE: Duration = Duration::from_millis(100);
/// Keeps fallback probes below the listener backlog while harnd drains without accepting.
const STOP_CONNECT_PROBE_INTERVAL: Duration = Duration::from_millis(250);

/// Defers connection until the command has validated its local inputs.
pub(super) struct Session {
    socket: Option<PathBuf>,
    client: Option<DaemonClient>,
    notifications: Option<NotificationReceiver>,
}

impl Session {
    /// Records the optional socket override without resolving it.
    pub(super) fn new(socket: Option<PathBuf>) -> Self {
        Self {
            socket,
            client: None,
            notifications: None,
        }
    }

    /// Opens the command's single connection on first use.
    pub(super) async fn client(&mut self) -> Result<&DaemonClient> {
        if let Some(ref client) = self.client {
            return Ok(client);
        }
        let config = ClientConfig::resolve(self.socket.as_deref(), ClientKind::Cli)?;
        let client = DaemonClient::connect(&config)
            .await
            .map_err(|error| connect_error(config.socket_path(), error))?;
        Ok(self.client.insert(client))
    }

    /// Borrows the sole notification stream for the command's subscription.
    pub(super) fn notifications(&mut self) -> Result<&mut NotificationReceiver> {
        let receiver = self
            .client
            .as_mut()
            .and_then(DaemonClient::take_notifications)
            .context("expected an open harnd connection with an unused notification stream")?;
        Ok(self.notifications.insert(receiver))
    }

    /// Requests idle shutdown and waits for the original endpoint to be released.
    ///
    /// # Errors
    ///
    /// Reports connection, admission, socket inspection and teardown failures.
    ///
    /// # Cancel safety
    ///
    /// Cancelling the wait cannot revoke an accepted shutdown.
    pub(super) async fn stop(&mut self) -> Result<SystemShutdownResult> {
        let client = self.client().await?;
        let path = client.socket_path().to_owned();
        let inode =
            endpoint_id(&path).with_context(|| format!("failed to inspect {}", path.display()))?;
        let result = client.handle().shutdown().await?;
        self.disconnect().await;
        time::timeout(STOP_TIMEOUT, wait_for_release(&path, inode))
            .await
            .with_context(|| {
                format!(
                    "harnd accepted shutdown but {} is still listening after {STOP_TIMEOUT:?}",
                    path.display()
                )
            })?
            .with_context(|| format!("failed to check harnd endpoint {}", path.display()))?;
        Ok(result)
    }

    /// Reports shutdown failures without changing the command's result.
    pub(super) async fn disconnect(&mut self) {
        if let Some(client) = self.client.take()
            && let Err(error) = client.close().await
        {
            eprintln!("warning: failed to close harnd connection: {error}");
        }
        // Dropping a pending or active subscription before local close is fatal.
        drop(self.notifications.take());
    }
}

fn endpoint_id(path: &Path) -> std::io::Result<(u64, u64)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

async fn wait_for_release(path: &Path, inode: (u64, u64)) -> std::io::Result<()> {
    let mut next_probe = time::Instant::now() + STOP_CONNECT_GRACE;
    loop {
        match endpoint_id(path) {
            Ok(current) if current != inode => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
            Ok(_) => {}
        }
        if time::Instant::now() >= next_probe {
            match UnixStream::connect(path).await {
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::NotFound | ErrorKind::ConnectionRefused
                    ) =>
                {
                    return Ok(());
                }
                Err(err)
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(err) => return Err(err),
                Ok(_) => {}
            }
            next_probe = time::Instant::now() + STOP_CONNECT_PROBE_INTERVAL;
        }
        time::sleep(STOP_POLL).await;
    }
}

fn connect_error(path: &Path, error: ClientError) -> anyhow::Error {
    match error {
        ClientError::Timeout {
            stage: TimeoutStage::Connect,
            timeout,
        } => {
            anyhow::anyhow!(
                "timed out connecting to harnd at {} after {timeout:?}",
                path.display()
            )
        }
        _ => error.into(),
    }
}

/// Preserves local error chains and adds CLI guidance to daemon failures.
pub(super) fn diagnostic(error: anyhow::Error) -> anyhow::Error {
    let Some(client) = error.downcast_ref::<ClientError>() else {
        return error;
    };
    let message = match client {
        ClientError::SocketNotFound { path, source }
        | ClientError::ConnectionRefused { path, source } => {
            format!(
                "failed to connect to harnd at {} (is harnd running?): {source}",
                path.display()
            )
        }
        ClientError::Connect { path, source } => {
            format!("failed to connect to harnd at {}: {source}", path.display())
        }
        ClientError::Timeout {
            stage: TimeoutStage::Rpc {
                method: METHOD_SYSTEM_HELLO,
            },
            ..
        } => {
            format!("harnd handshake failed: {client}")
        }
        ClientError::Rpc { method, error } => format_rpc_error(Some(method), error),
        ClientError::Connection(cause) => match cause.as_ref() {
            ConnectionError::UnexpectedEof => "harnd closed connection unexpectedly".to_owned(),
            ConnectionError::UncorrelatedRpcError { error } => {
                format!("no matching request ID: {}", format_rpc_error(None, error))
            }
            ConnectionError::NotificationOverflow { .. } => {
                format!("incomplete harnd event stream: {cause}")
            }
            _ => cause.to_string(),
        },
        _ => client.to_string(),
    };
    anyhow::Error::msg(message)
}

fn format_rpc_error(method: Option<&str>, error: &RpcErrorObject) -> String {
    let mut out = format!("harnd returned error ({}): {}", error.code, error.message);
    match error.kind() {
        Some(RpcErrorKind::DaemonBusy {
            active_turns,
            active_operations,
        }) => {
            let _ = write!(
                out,
                "\n  active_turns: {active_turns}\n  active_operations: {active_operations}\n  hint: wait for work to finish and retry `harn daemon stop`"
            );
        }
        Some(RpcErrorKind::DirtyWorkspace {
            dirty_files,
            dirty_workspace_ids,
        }) => {
            if *dirty_files > 0 {
                let _ = write!(out, "\n  dirty_files: {dirty_files}");
            }
            if !dirty_workspace_ids.is_empty() {
                let ids: Vec<&str> = dirty_workspace_ids
                    .iter()
                    .map(WorkspaceId::as_str)
                    .collect();
                let _ = write!(out, "\n  dirty_workspaces: {}", ids.join(", "));
            }
            if method.is_some() {
                out.push_str("\n  hint: retry with `--force` to discard changes and override locked worktrees and initialized submodules");
            }
        }
        Some(RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids,
        }) => {
            let ids = actual_workspace_ids
                .iter()
                .map(WorkspaceId::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let _ = write!(
                out,
                "\n  actual_workspaces: {}\n  hint: review `harn ws ls`",
                if ids.is_empty() { "(none)" } else { &ids }
            );
            match method {
                Some(METHOD_PROJECT_REMOVE) => out.push_str(" and retry `harn project rm`"),
                Some(METHOD_WORKSPACE_REMOVE) => {
                    out.push_str(" and retry `harn ws rm --remove-children`")
                }
                _ => {}
            }
        }
        Some(RpcErrorKind::BranchInUse { conflict_path }) => {
            let _ = write!(out, "\n  conflict_path: {conflict_path}");
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    //! Checks the command-line diagnostics for transport and daemon failures.

    use std::io;
    use std::time::Duration;

    use harn_protocol::{METHOD_THREAD_DELETE, METHOD_WORKSPACE_CREATE};

    use super::*;

    fn rpc_message(method: &'static str, error: RpcErrorObject) -> String {
        diagnostic(
            ClientError::Rpc {
                method,
                error: Box::new(error),
            }
            .into(),
        )
        .to_string()
    }

    struct SocketDir(PathBuf);

    impl Drop for SocketDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn endpoint_wait_distinguishes_a_live_listener_a_replacement_and_a_stale_socket() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = PathBuf::from(format!("/tmp/harn-stop-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = SocketDir(root);
        let path = dir.0.join("daemon.sock");
        let link = dir.0.join("alias.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let original = endpoint_id(&path).unwrap();
        assert_eq!(endpoint_id(&link).unwrap(), original);
        assert!(
            time::timeout(
                STOP_CONNECT_GRACE + STOP_POLL * 2,
                wait_for_release(&path, original)
            )
            .await
            .is_err()
        );
        fs::rename(&path, dir.0.join("original.sock")).unwrap();
        time::timeout(STOP_POLL, wait_for_release(&link, original))
            .await
            .unwrap()
            .unwrap();
        let replacement = tokio::net::UnixListener::bind(&path).unwrap();
        time::timeout(STOP_CONNECT_GRACE, wait_for_release(&path, original))
            .await
            .unwrap()
            .unwrap();
        let current = endpoint_id(&path).unwrap();
        drop((listener, replacement));
        time::timeout(Duration::from_secs(2), wait_for_release(&path, current))
            .await
            .unwrap()
            .unwrap();
        fs::remove_file(&path).unwrap();
        wait_for_release(&path, current).await.unwrap();
    }

    #[test]
    fn busy_shutdown_includes_counts_and_retry_hint() {
        let message = rpc_message(
            harn_protocol::METHOD_SYSTEM_SHUTDOWN,
            RpcErrorObject::from_kind(
                RpcErrorKind::DaemonBusy {
                    active_turns: 2,
                    active_operations: 4,
                },
                "busy",
            ),
        );
        for detail in [
            "-32003",
            "active_turns: 2",
            "active_operations: 4",
            "retry `harn daemon stop`",
        ] {
            assert!(message.contains(detail), "{message}");
        }
    }

    #[test]
    fn changed_workspaces_show_snapshot_and_retry_command() {
        for (method, hint) in [
            (METHOD_PROJECT_REMOVE, "harn project rm"),
            (METHOD_WORKSPACE_REMOVE, "--remove-children"),
        ] {
            for ids in [vec![], vec![WorkspaceId::try_new("ws_new").unwrap()]] {
                let expected = if ids.is_empty() { "(none)" } else { "ws_new" };
                let err = RpcErrorObject::from_kind(
                    RpcErrorKind::WorkspacesChanged {
                        actual_workspace_ids: ids,
                    },
                    "changed",
                );
                let msg = rpc_message(method, err);
                assert!(msg.contains("(-32013)"));
                assert!(msg.contains(&format!("actual_workspaces: {expected}")));
                assert!(msg.contains(hint) && msg.contains("harn ws ls"));
            }
        }
    }

    #[test]
    fn thread_delete_errors_preserve_reasons() {
        for (kind, code) in [
            (RpcErrorKind::NotFound, "-32001"),
            (RpcErrorKind::InvalidStateTransition, "-32002"),
        ] {
            let message = rpc_message(
                METHOD_THREAD_DELETE,
                RpcErrorObject::from_kind(kind, "thread deletion rejected"),
            );
            assert!(
                message.contains(code)
                    && message.contains("thread deletion rejected")
                    && !message.contains("--force")
            );
        }
    }

    #[test]
    fn formats_structured_workspace_rpc_errors_with_details_and_hints() {
        let dirty_ws = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 3,
                dirty_workspace_ids: vec![
                    WorkspaceId::try_new("ws_child_1").unwrap(),
                    WorkspaceId::try_new("ws_child_2").unwrap(),
                ],
            },
            "workspace `parent` has 3 uncommitted or untracked file(s) across 2 managed worktrees",
        );
        let ws_msg = rpc_message(METHOD_WORKSPACE_REMOVE, dirty_ws);
        assert!(ws_msg.contains("harnd returned error (-32010):"));
        assert!(ws_msg.contains("dirty_files: 3"));
        assert!(ws_msg.contains("dirty_workspaces: ws_child_1, ws_child_2"));
        assert!(ws_msg.contains("--force"));
        assert!(ws_msg.contains("locked worktrees"));

        let dirty_only_ws = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 2,
                dirty_workspace_ids: Vec::new(),
            },
            "workspace `leaf` has 2 uncommitted or untracked file(s)",
        );
        let leaf_msg = rpc_message(METHOD_WORKSPACE_REMOVE, dirty_only_ws);
        assert!(leaf_msg.contains("dirty_files: 2"));
        assert!(!leaf_msg.contains("dirty_workspaces:"));
        assert!(leaf_msg.contains("--force"));
        assert!(!leaf_msg.contains("--remove-children"));

        let dirty_project = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 1,
                dirty_workspace_ids: vec![WorkspaceId::try_new("ws_dirty").unwrap()],
            },
            "project `demo` has 1 uncommitted or untracked file(s) across managed worktrees",
        );
        let proj_msg = rpc_message(METHOD_PROJECT_REMOVE, dirty_project);
        assert!(proj_msg.contains("dirty_files: 1"));
        assert!(proj_msg.contains("dirty_workspaces: ws_dirty"));
        assert!(proj_msg.contains("--force"));
        assert!(!proj_msg.contains("--remove-children"));

        let branch_in_use = RpcErrorObject::from_kind(
            RpcErrorKind::BranchInUse {
                conflict_path: "/tmp/wt/feat-auth".to_owned(),
            },
            "branch `feat/auth` is already checked out",
        );
        let conflict_msg = rpc_message(METHOD_WORKSPACE_CREATE, branch_in_use);
        assert!(conflict_msg.contains("harnd returned error (-32011):"));
        assert!(conflict_msg.contains("conflict_path: /tmp/wt/feat-auth"));

        let plain = RpcErrorObject::invalid_params("bad field");
        assert_eq!(
            rpc_message(METHOD_WORKSPACE_CREATE, plain),
            "harnd returned error (-32602): bad field"
        );
    }

    #[test]
    fn socket_errors_include_os_reason_and_only_suggest_startup_when_relevant() {
        let path = PathBuf::from("/tmp/test.sock");
        for (error, hint) in [
            (
                ClientError::SocketNotFound {
                    path: path.clone(),
                    source: io::Error::from(io::ErrorKind::NotFound),
                },
                true,
            ),
            (
                ClientError::ConnectionRefused {
                    path: path.clone(),
                    source: io::Error::from(io::ErrorKind::ConnectionRefused),
                },
                true,
            ),
            (
                ClientError::Connect {
                    path,
                    source: io::Error::from(io::ErrorKind::PermissionDenied),
                },
                false,
            ),
        ] {
            let reason = std::error::Error::source(&error).unwrap().to_string();
            let message = diagnostic(error.into()).to_string();
            assert!(message.contains("harnd at /tmp/test.sock") && message.contains(&reason));
            assert_eq!(message.contains("is harnd running?"), hint);
        }
    }

    #[test]
    fn uncorrelated_error_never_guesses_a_removal_command() {
        let error = RpcErrorObject::from_kind(
            RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: vec![WorkspaceId::try_new("ws_new").unwrap()],
            },
            "changed",
        );
        let cause = ConnectionError::UncorrelatedRpcError {
            error: Box::new(error),
        };
        let message = diagnostic(ClientError::from(cause).into()).to_string();
        assert!(message.contains("request ID") && message.contains("(-32013): changed"));
        assert!(message.contains("actual_workspaces: ws_new") && message.contains("harn ws ls"));
        assert!(!message.contains("retry") && !message.contains(" rm"));

        let dirty = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 1,
                dirty_workspace_ids: vec![],
            },
            "dirty",
        );
        let message = format_rpc_error(None, &dirty);
        assert!(message.contains("dirty_files: 1") && !message.contains("--force"));
    }

    #[test]
    fn timeouts_identify_the_socket_or_rpc_and_budget() {
        let timeout = Duration::from_secs(7);
        let error = ClientError::Timeout {
            stage: TimeoutStage::Connect,
            timeout,
        };
        let message = diagnostic(connect_error(Path::new("/tmp/test.sock"), error)).to_string();
        assert!(message.contains("harnd at /tmp/test.sock") && message.contains("7s"));
        for method in [METHOD_SYSTEM_HELLO, METHOD_THREAD_DELETE] {
            let error = ClientError::Timeout {
                stage: TimeoutStage::Rpc { method },
                timeout,
            };
            let message = diagnostic(error.into()).to_string();
            assert!(message.contains(method) && message.contains("7s"));
            assert_eq!(message.contains("handshake"), method == METHOD_SYSTEM_HELLO);
        }
    }

    #[test]
    fn version_and_overflow_diagnostics_preserve_parameters() {
        let error = ClientError::ProtocolVersionMismatch {
            client_version: 1,
            server_version: 2,
            message: "upgrade required".into(),
        };
        let message = diagnostic(error.into()).to_string();
        assert!(message.contains("client 1, server 2") && message.contains("upgrade required"));

        let cause = ConnectionError::NotificationOverflow {
            max_frames: 123,
            max_bytes: 456,
        };
        let message = diagnostic(ClientError::from(cause).into()).to_string();
        assert!(message.contains("incomplete") && message.contains("123 frames or 456 bytes"));
    }

    #[test]
    fn local_error_keeps_its_context_and_source() {
        let error = anyhow::anyhow!("missing file").context("failed to read worker tasks");
        assert_eq!(
            format!("{:#}", diagnostic(error)),
            "failed to read worker tasks: missing file"
        );
    }
}
