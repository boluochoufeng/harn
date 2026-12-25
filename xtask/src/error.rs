//! Reports failed task commands, filesystem operations and validation checks.

use std::error::Error;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::ExitStatus;

/// Preserves the operation that failed and its diagnostics.
#[derive(Debug)]
pub(crate) enum TaskError {
    /// Identifies the file or program involved in an I/O failure.
    Io(String, io::Error),
    /// Includes captured stderr when the command did not stream its output.
    Command {
        command: String,
        status: ExitStatus,
        stderr: String,
    },
    /// Describes the rejected input or failed release invariant.
    Validation(String),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(context, source) => write!(f, "{context}: {source}"),
            Self::Command {
                command,
                status,
                stderr,
            } => {
                write!(f, "{command} failed ({status})")?;
                if !stderr.is_empty() {
                    write!(f, "\n{stderr}")?;
                }
                Ok(())
            }
            Self::Validation(message) => f.write_str(message),
        }
    }
}

impl Error for TaskError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(_, source) => Some(source),
            _ => None,
        }
    }
}

/// Attaches the affected path to filesystem errors.
pub(crate) trait PathContext<T> {
    /// Reports the path alongside the original I/O error.
    fn at(self, path: &Path) -> Result<T, TaskError>;
}

impl<T> PathContext<T> for io::Result<T> {
    fn at(self, path: &Path) -> Result<T, TaskError> {
        self.map_err(|err| TaskError::Io(path.display().to_string(), err))
    }
}
