//! Parses harnd startup options and serves RPC until shutdown.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Parser;
use clap::builder::{PathBufValueParser, TypedValueParser as _};
use clap::error::ErrorKind;
use harn_daemon::{DaemonConfig, DaemonOptions, DaemonServer, LogBridge};
use harn_protocol::{LaunchOrigin, ThreadId};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;

#[derive(Debug, PartialEq, Eq)]
enum ParsedArgs {
    Help(String),
    Version,
    Bridge {
        socket: PathBuf,
        thread_id: ThreadId,
    },
    Run(DaemonOptions),
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Origin {
    Manual,
    Desktop,
    Cli,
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

    /// Writes rolling diagnostics to a private file.
    #[arg(long, value_name = "PATH", value_parser = PathBufValueParser::new().try_map(parse_log_file))]
    log_file: Option<PathBuf>,

    /// Identifies the application launching harnd.
    #[arg(long, value_enum, default_value = "manual")]
    launch_origin: Origin,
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
        ParsedArgs::Run(options) => {
            let config =
                DaemonConfig::resolve(options).context("failed to resolve harnd configuration")?;
            let signals =
                ShutdownSignals::install().context("failed to register SIGINT/SIGTERM handlers")?;
            let bridge = config.log_file().map(|_| LogBridge::default());
            init_tracing(bridge.as_ref()).context("failed to initialize harnd tracing")?;
            let server = match bridge {
                Some(bridge) => DaemonServer::start_with_log_bridge(&config, bridge).await,
                None => DaemonServer::start(&config).await,
            }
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

            Ok(())
        }
    }
}

fn init_tracing(bridge: Option<&LogBridge>) -> Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("harn_daemon=info,harnd=info,warn"));
    tracing_subscriber::fmt()
        .with_ansi(bridge.is_none())
        .with_writer(bridge.map_or_else(|| BoxMakeWriter::new(std::io::stderr), LogBridge::writer))
        .with_env_filter(filter)
        .try_init()
        .map_err(anyhow::Error::from_boxed)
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
        Ok(cli) => Ok(ParsedArgs::Run(DaemonOptions {
            data_dir: cli.data_dir,
            socket: cli.socket,
            ws_listen: cli.ws_listen,
            log_file: cli.log_file,
            launch_origin: match cli.launch_origin {
                Origin::Manual => LaunchOrigin::Manual,
                Origin::Desktop => LaunchOrigin::Desktop,
                Origin::Cli => LaunchOrigin::Cli,
            },
        })),
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp => Ok(ParsedArgs::Help(err.to_string().trim_end().to_owned())),
            ErrorKind::DisplayVersion => Ok(ParsedArgs::Version),
            _ => Err(anyhow::Error::new(err)),
        },
    }
}

fn parse_log_file(raw: PathBuf) -> std::result::Result<PathBuf, &'static str> {
    if raw.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err("log file path must not be blank");
    }
    Ok(raw)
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
            ParsedArgs::Run(DaemonOptions {
                data_dir: None,
                socket: None,
                ws_listen: None,
                launch_origin: LaunchOrigin::Manual,
                log_file: None,
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "--data-dir",
                "/tmp/d",
                "--socket=/tmp/s.sock",
                "--ws-listen",
                "127.0.0.1:4869",
                "--launch-origin=desktop",
                "--log-file",
                "logs/harnd.log",
            ]))
            .unwrap(),
            ParsedArgs::Run(DaemonOptions {
                data_dir: Some(PathBuf::from("/tmp/d")),
                socket: Some(PathBuf::from("/tmp/s.sock")),
                ws_listen: Some("127.0.0.1:4869".to_owned()),
                launch_origin: LaunchOrigin::Desktop,
                log_file: Some("logs/harnd.log".into()),
            })
        );
        assert_eq!(
            parse_args(os_args(&[
                "--ws-listen=[::1]:4869",
                "--launch-origin",
                "cli"
            ]))
            .unwrap(),
            ParsedArgs::Run(DaemonOptions {
                data_dir: None,
                socket: None,
                ws_listen: Some("[::1]:4869".to_owned()),
                launch_origin: LaunchOrigin::Cli,
                log_file: None,
            })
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
        for flag in [
            "--socket",
            "--data-dir",
            "--ws-listen",
            "--log-file",
            "--launch-origin",
        ] {
            assert!(
                parse_args(os_args(&[flag, "manual"]).into_iter().chain(os_args(&args))).is_err()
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
            &["--log-file="][..],
            &["--log-file", "   "][..],
            &["--launch-origin", "unknown"][..],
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
