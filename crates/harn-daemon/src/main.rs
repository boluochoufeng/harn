//! `harnd` binary entrypoint: parses flags, initializes tracing, and serves Unix socket RPC until
//! `SIGINT` or `SIGTERM`.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Parser;
use clap::error::ErrorKind;
use harn_daemon::{DaemonConfig, DaemonServer};
use harn_protocol::ThreadId;
use tracing_subscriber::EnvFilter;

#[derive(Debug, PartialEq, Eq)]
enum ParsedArgs {
    Help(String),
    Version,
    Bridge {
        socket: PathBuf,
        thread_id: ThreadId,
    },
    Run {
        data_dir: Option<PathBuf>,
        socket: Option<PathBuf>,
        ws_listen: Option<String>,
    },
}

#[derive(Debug, Parser)]
#[command(
    name = "harnd",
    args_conflicts_with_subcommands = true,
    version,
    about = "Harn authoritative daemon serving Unix socket and loopback WebSocket RPC"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(
        long,
        value_name = "DIR",
        help = "Override Harn data directory (default: $HARN_HOME or ~/.harn)"
    )]
    data_dir: Option<PathBuf>,

    #[arg(
        long,
        value_name = "PATH",
        help = "Override Unix socket path (should reside in a private 0700 directory)"
    )]
    socket: Option<PathBuf>,

    #[arg(
        long,
        value_name = "ADDR",
        value_parser = parse_non_blank,
        help = "Enable loopback-only WebSocket JSON-RPC bridge (env: HARN_WS_LISTEN)"
    )]
    ws_listen: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Serves worker tools over stdio for a single parent agent.
    McpWorkerBridge {
        #[arg(long, value_name = "PATH")]
        socket: PathBuf,
        #[arg(long)]
        thread_id: ThreadId,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match parse_args(std::env::args_os().skip(1))? {
        ParsedArgs::Bridge { socket, thread_id } => {
            harn_daemon::run_worker_bridge(&socket, thread_id)
                .await
                .context("worker bridge failed")
        }
        ParsedArgs::Help(usage) => {
            println!("{usage}");
            Ok(())
        }
        ParsedArgs::Version => {
            println!("harnd {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ParsedArgs::Run {
            data_dir,
            socket,
            ws_listen,
        } => {
            init_tracing();

            let config = DaemonConfig::resolve(data_dir, socket, ws_listen)
                .context("failed to resolve harnd configuration")?;
            let signals =
                ShutdownSignals::install().context("failed to register SIGINT/SIGTERM handlers")?;
            let server = DaemonServer::start(&config)
                .await
                .context("failed to start harnd")?;

            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                socket = %server.socket_path().display(),
                ws_listen = server.ws_local_addr().map(tracing::field::display),
                db = %config.db_path().display(),
                cgroup_available = server.cgroup_available(),
                "harnd listening"
            );

            server
                .run_until(signals.wait())
                .await
                .context("harnd exited with error")?;

            tracing::info!("harnd shut down cleanly");
            Ok(())
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("harn_daemon=info,harnd=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

struct ShutdownSignals {
    #[cfg(unix)]
    sigint: tokio::signal::unix::Signal,
    #[cfg(unix)]
    sigterm: tokio::signal::unix::Signal,
}

impl ShutdownSignals {
    fn install() -> Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};

            let sigint = signal(SignalKind::interrupt()).context("failed to register SIGINT")?;
            let sigterm = signal(SignalKind::terminate()).context("failed to register SIGTERM")?;
            Ok(Self { sigint, sigterm })
        }

        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    async fn wait(mut self) {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.sigint.recv() => {
                    tracing::info!("received SIGINT, shutting down");
                }
                _ = self.sigterm.recv() => {
                    tracing::info!("received SIGTERM, shutting down");
                }
            }
        }

        #[cfg(not(unix))]
        {
            match tokio::signal::ctrl_c().await {
                Ok(()) => tracing::info!("received shutdown signal"),
                Err(err) => {
                    tracing::warn!(error = %err, "shutdown signal listener failed, shutting down");
                }
            }
        }
    }
}

fn parse_args<I>(args: I) -> Result<ParsedArgs>
where
    I: IntoIterator<Item = OsString>,
{
    match Cli::try_parse_from(std::iter::once(OsString::from("harnd")).chain(args)) {
        Ok(Cli {
            command: Some(Command::McpWorkerBridge { socket, thread_id }),
            ..
        }) => Ok(ParsedArgs::Bridge { socket, thread_id }),
        Ok(cli) => Ok(ParsedArgs::Run {
            data_dir: cli.data_dir,
            socket: cli.socket,
            ws_listen: cli.ws_listen,
        }),
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp => Ok(ParsedArgs::Help(err.to_string().trim_end().to_owned())),
            ErrorKind::DisplayVersion => Ok(ParsedArgs::Version),
            _ => Err(anyhow::Error::new(err)),
        },
    }
}

fn parse_non_blank(raw: &str) -> std::result::Result<String, &'static str> {
    if raw.trim().is_empty() {
        return Err("value must not be empty");
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn clap_command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_run_flags_in_both_forms() {
        assert_eq!(
            parse_args(os_args(&[])).unwrap(),
            ParsedArgs::Run {
                data_dir: None,
                socket: None,
                ws_listen: None,
            }
        );
        assert_eq!(
            parse_args(os_args(&[
                "--data-dir",
                "/tmp/d",
                "--socket=/tmp/s.sock",
                "--ws-listen",
                "127.0.0.1:4869",
            ]))
            .unwrap(),
            ParsedArgs::Run {
                data_dir: Some(PathBuf::from("/tmp/d")),
                socket: Some(PathBuf::from("/tmp/s.sock")),
                ws_listen: Some("127.0.0.1:4869".to_owned()),
            }
        );
        assert_eq!(
            parse_args(os_args(&["--ws-listen=[::1]:4869"])).unwrap(),
            ParsedArgs::Run {
                data_dir: None,
                socket: None,
                ws_listen: Some("[::1]:4869".to_owned()),
            }
        );
        let ParsedArgs::Help(usage) = parse_args(os_args(&["--help"])).unwrap() else {
            panic!("expected help output");
        };
        assert!(usage.contains("Usage: harnd"));
        assert_eq!(parse_args(os_args(&["-V"])).unwrap(), ParsedArgs::Version);
    }

    #[test]
    fn bridge_requires_a_socket_and_thread_without_daemon_options() {
        let args = [
            "mcp-worker-bridge",
            "--socket",
            "/tmp/test.sock",
            "--thread-id",
            "thr_1",
        ];
        assert_eq!(
            parse_args(os_args(&args)).unwrap(),
            ParsedArgs::Bridge {
                socket: "/tmp/test.sock".into(),
                thread_id: ThreadId::try_new("thr_1").unwrap()
            }
        );
        for flag in ["--socket", "--data-dir", "--ws-listen"] {
            assert!(
                parse_args(os_args(&[flag, "other"]).into_iter().chain(os_args(&args))).is_err()
            );
        }
        for invalid in [
            &args[..3],
            &["mcp-worker-bridge", "--thread-id", "thr_1"],
            &["mcp-worker-bridge", "--socket=", "--thread-id", "thr_1"],
            &["mcp-worker-bridge", "--socket", "s", "--thread-id", " "],
            &[
                "mcp-worker-bridge",
                "--socket",
                "s",
                "--thread-id",
                "thr_1",
                "--data-dir",
                "d",
            ],
        ] {
            assert!(parse_args(os_args(invalid)).is_err());
        }
    }

    #[test]
    fn rejects_unknown_or_missing_values() {
        for invalid in [
            &["--bogus"][..],
            &["unexpected-positional"][..],
            &["--data-dir"][..],
            &["--data-dir="][..],
            &["--data-dir", ""][..],
            &["--data-dir", "--socket"][..],
            &["--socket"][..],
            &["--socket="][..],
            &["--socket", "--ws-listen"][..],
            &["--ws-listen"][..],
            &["--ws-listen="][..],
            &["--ws-listen", "   "][..],
        ] {
            assert!(
                parse_args(os_args(invalid)).is_err(),
                "expected invalid args to fail: {invalid:?}"
            );
        }
    }
}
