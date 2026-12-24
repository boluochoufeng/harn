//! Owns the CLI command's daemon session and presents shared client errors.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use harn_client::{
    ClientConfig, ClientError, ConnectionError, ConnectionPolicy, DaemonClient,
    NotificationReceiver, TimeoutStage,
};
use harn_protocol::{
    ClientKind, METHOD_PROJECT_REMOVE, METHOD_SYSTEM_HELLO, METHOD_WORKSPACE_REMOVE, RpcErrorKind,
    RpcErrorObject, SystemShutdownResult, WorkspaceId,
};

/// Bounds the CLI wait for the accepted daemon to release its endpoint.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Defers connection until the command has validated its local inputs.
pub(super) struct Session {
    socket: Option<PathBuf>,
    policy: ConnectionPolicy,
    client: Option<DaemonClient>,
    notifications: Option<NotificationReceiver>,
}

impl Session {
    /// Records the optional socket override without resolving it.
    pub(super) fn new(socket: Option<PathBuf>, policy: ConnectionPolicy) -> Self {
        Self {
            socket,
            policy,
            client: None,
            notifications: None,
        }
    }

    /// Opens the command's single connection on first use.
    ///
    /// # Errors
    ///
    /// Reports endpoint resolution, launch or handshake failures.
    ///
    /// # Cancel safety
    ///
    /// A daemon started before cancellation continues independently.
    pub(super) async fn client(&mut self) -> Result<&DaemonClient> {
        if let Some(ref client) = self.client {
            return Ok(client);
        }
        let config = ClientConfig::resolve(self.socket.as_deref(), ClientKind::Cli)?;
        let client = DaemonClient::connect_with_policy(&config, &self.policy)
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
        self.client().await?;
        Ok(self
            .client
            .take()
            .expect("client initialized the command session")
            .shutdown_and_wait(STOP_TIMEOUT)
            .await?)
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
        ClientError::DaemonExecutable(error) => format!("cannot locate harnd: {error}"),
        ClientError::DaemonLaunch { .. } | ClientError::ShutdownTimeout { .. } => {
            client.to_string()
        }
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

/// Formats a daemon rejection with recovery details for the current command.
pub(crate) fn format_rpc_error(method: Option<&str>, error: &RpcErrorObject) -> String {
    let mut out = format!("harnd returned error ({}): {}", error.code, error.message);
    match error.kind() {
        Some(RpcErrorKind::ProviderConflict { current }) => {
            let _ = write!(
                out,
                "\n  {} is now at revision {}. Review `harn provider ls` before retrying.",
                current.settings.label, current.revision
            );
        }
        Some(RpcErrorKind::AuthenticationRequired { guidance }) => {
            let _ = write!(out, "\n  {}", crate::format::format_guidance(guidance));
        }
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
