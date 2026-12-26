//! Attaches filesystem paths to task diagnostics.

use std::io;
use std::path::Path;

use anyhow::{Context, Result};

/// Attaches the affected path to filesystem errors.
pub(crate) trait PathContext<T> {
    /// Reports the path alongside the original I/O error.
    fn at(self, path: &Path) -> Result<T>;
}

impl<T> PathContext<T> for io::Result<T> {
    fn at(self, path: &Path) -> Result<T> {
        self.with_context(|| path.display().to_string())
    }
}
