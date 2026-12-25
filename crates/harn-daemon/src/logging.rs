//! Owns private rolling diagnostics for the lifetime of the daemon's locks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use harn_protocol::DaemonLogging;
use tracing_subscriber::fmt::writer::{BoxMakeWriter, EitherWriter};

use crate::config::{DaemonConfig, prepare_parent};
use crate::error::DaemonError;

/// Limits each daemon log to 5 MiB before rotation.
const DEFAULT_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Keeps the active log and two generations for a total budget of 15 MiB.
const DEFAULT_LOG_RETAINED_FILES: u32 = 3;
/// Caps a single formatted tracing event at 64 KiB to prevent oversized diagnostics.
const MAX_EVENT_BYTES: usize = 64 * 1024;

/// Connects a preinstalled tracing subscriber to one daemon boot without owning the log file.
#[derive(Debug, Default)]
pub struct LogBridge {
    file: Arc<OnceLock<Weak<Mutex<RollingFile>>>>,
}

impl LogBridge {
    /// Routes diagnostics to stderr until the daemon attaches its private file.
    #[must_use]
    pub fn writer(&self) -> BoxMakeWriter {
        let file = Arc::clone(&self.file);
        BoxMakeWriter::new(move || match file.get() {
            Some(weak) => EitherWriter::A(EventWriter(weak.clone())),
            None => EitherWriter::B(io::stderr()),
        })
    }

    /// Consumes the sole attachment handle after the daemon has acquired both locks.
    pub(crate) fn attach(self, sink: &LogSink) {
        if let Some(file) = &sink.file {
            self.file.get_or_init(|| Arc::downgrade(file));
        }
    }
}

/// Holds the only long-lived reference to the daemon's active log.
pub(crate) struct LogSink {
    file: Option<Arc<Mutex<RollingFile>>>,
}

impl LogSink {
    /// Opens the configured destination after both daemon locks are held.
    ///
    /// # Errors
    ///
    /// Reports parent directory, file creation, or rotation failures.
    pub(crate) fn open(config: &DaemonConfig) -> Result<Self, DaemonError> {
        let file = if let Some(path) = config.log_file() {
            prepare_parent(path, config.data_dir())?;
            let log = RollingFile::open(path, DEFAULT_LOG_MAX_BYTES)
                .map_err(|err| DaemonError::io("open daemon log", Some(path.to_owned()), err))?;
            Some(Arc::new(Mutex::new(log)))
        } else {
            None
        };
        Ok(Self { file })
    }

    /// Records a fatal error directly when tracing cannot deliver it to the file.
    pub(crate) fn write_startup_failure(&self, err: &DaemonError) {
        if let Some(file) = &self.file {
            let line = format!("ERROR harnd startup failed: {err}\n");
            let _ = EventWriter(Arc::downgrade(file)).write_all(line.as_bytes());
        }
    }

    /// Flushes buffered diagnostics before releasing ownership.
    ///
    /// # Errors
    ///
    /// Reports a failed write to the active log.
    pub(crate) fn flush(&self) -> Result<(), DaemonError> {
        if let Some(file) = &self.file {
            let mut log = file.lock().map_err(|_| {
                DaemonError::io(
                    "lock daemon log",
                    None,
                    io::Error::other("log writer poisoned"),
                )
            })?;
            log.file
                .flush()
                .map_err(|err| DaemonError::io("flush daemon log", Some(log.path.clone()), err))?;
        }
        Ok(())
    }
}

/// Describes the configured destination with the same bounds used by the writer.
pub(crate) fn destination(config: &DaemonConfig) -> DaemonLogging {
    match config.log_file() {
        None => DaemonLogging::Stderr,
        Some(path) => DaemonLogging::RollingFile {
            path: path.display().to_string(),
            max_bytes: DEFAULT_LOG_MAX_BYTES,
            retained_files: DEFAULT_LOG_RETAINED_FILES,
        },
    }
}

struct EventWriter(Weak<Mutex<RollingFile>>);

impl Write for EventWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let file = self
            .0
            .upgrade()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "daemon log closed"))?;
        let mut log = file
            .lock()
            .map_err(|_| io::Error::other("log writer poisoned"))?;
        log.append(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.0.upgrade() {
            file.lock()
                .map_err(|_| io::Error::other("log writer poisoned"))?
                .file
                .flush()?;
        }
        Ok(())
    }
}

struct RollingFile {
    path: PathBuf,
    file: File,
    size: u64,
    max_bytes: u64,
}

impl RollingFile {
    fn open(path: &Path, max_bytes: u64) -> io::Result<Self> {
        if max_bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log file size must be positive",
            ));
        }
        let file = open_private(path)?;
        let size = file.metadata()?.len();
        let mut log = Self {
            path: path.into(),
            file,
            size,
            max_bytes,
        };
        if size >= max_bytes {
            log.rotate()?;
        }
        Ok(log)
    }

    fn append(&mut self, buf: &[u8]) -> io::Result<()> {
        let cap = MAX_EVENT_BYTES.min(usize::try_from(self.max_bytes).unwrap_or(usize::MAX));
        let truncated = buf.len() > cap;
        let prefix = if truncated {
            // Tracing formats UTF-8. Reserve one byte for the newline and omit any partial scalar.
            let mut end = cap - 1;
            while end > 0 && buf[end] & 0xc0 == 0x80 {
                end -= 1;
            }
            &buf[..end]
        } else {
            buf
        };
        let len = prefix.len() + usize::from(truncated);
        if self.size.saturating_add(len as u64) > self.max_bytes {
            self.rotate()?;
        }
        self.file.write_all(prefix)?;
        if truncated {
            self.file.write_all(b"\n")?;
        }
        self.size += len as u64;
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        for generation in (1..DEFAULT_LOG_RETAINED_FILES).rev() {
            let src = generation_path(&self.path, generation - 1);
            let dest = generation_path(&self.path, generation);
            match fs::rename(src, dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        self.file = open_private(&self.path)?;
        self.size = 0;
        Ok(())
    }
}

fn generation_path(path: &Path, index: u32) -> PathBuf {
    if index == 0 {
        return path.to_owned();
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{index}"));
    name.into()
}

fn open_private(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    //! Exercises file ownership, byte budgets, and rotation on disk.

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            // Keep the default socket under the macOS pathname limit.
            let path = Path::new("/tmp").join(uuid::Uuid::new_v4().simple().to_string());
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_zero_size_before_creating_a_file() {
        let dir = TempDir::new();
        let path = dir.0.join("harnd.log");
        assert!(
            matches!(RollingFile::open(&path, 0), Err(err) if err.kind() == io::ErrorKind::InvalidInput)
        );
        assert!(!path.exists());
    }

    #[test]
    fn truncation_preserves_utf8_and_counts_only_written_bytes() {
        let dir = TempDir::new();
        let path = dir.0.join("harnd.log");
        let mut log = RollingFile::open(&path, 6).unwrap();
        log.append("日志内容".as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "日\n");
        assert_eq!(log.size, 4);
        log.append(b"x\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "日\nx\n");
        let mut tiny = RollingFile::open(&dir.0.join("tiny.log"), 1).unwrap();
        tiny.append("日志".as_bytes()).unwrap();
        assert_eq!(fs::read(&tiny.path).unwrap(), b"\n");
    }

    #[test]
    fn rotation_recreates_an_externally_unlinked_log() {
        let dir = TempDir::new();
        let path = dir.0.join("harnd.log");
        let mut log = RollingFile::open(&path, 4).unwrap();
        log.append(b"old!").unwrap();
        fs::remove_file(&path).unwrap();
        log.append(b"new!").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new!");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        log.append(b"next").unwrap();
        assert_eq!(fs::read(dir.0.join("harnd.log.1")).unwrap(), b"new!");
    }

    #[test]
    fn writer_caps_each_event_and_cannot_reopen_after_shutdown() {
        use tracing_subscriber::fmt::MakeWriter as _;

        let dir = TempDir::new();
        let config = DaemonConfig::from_data_dir(&dir.0).unwrap();
        let path = config.home().log_file_path();
        let config = config.with_log_file(&path).unwrap();
        let bridge = LogBridge::default();
        let factory = bridge.writer();
        let sink = LogSink::open(&config).unwrap();
        bridge.attach(&sink);
        factory.make_writer().write_all(b"prefix\n").unwrap();
        factory
            .make_writer()
            .write_all(&vec![b'x'; MAX_EVENT_BYTES * 2])
            .unwrap();
        sink.flush().unwrap();
        let contents = fs::read(&path).unwrap();
        assert!(contents.starts_with(b"prefix\n"));
        assert_eq!(contents.len(), MAX_EVENT_BYTES + 7);
        assert!(contents.ends_with(b"\n"));
        drop(sink);
        assert!(factory.make_writer().write_all(b"late").is_err());
        assert_eq!(fs::read(&path).unwrap(), contents);
    }

    #[test]
    fn rotation_retains_two_private_generations_and_caps_large_events() {
        let temp = TempDir::new();
        let dir = &temp.0;
        let path = dir.join("harnd.log");
        fs::write(&path, b"old!").unwrap();
        let mut log = RollingFile::open(&path, 4).unwrap();
        assert_eq!(fs::read(dir.join("harnd.log.1")).unwrap(), b"old!");
        for event in [b"one!".as_slice(), b"two!", b"three!"] {
            log.append(event).unwrap();
        }
        let sink = LogSink {
            file: Some(Arc::new(Mutex::new(log))),
        };
        sink.flush().unwrap();
        for (name, bytes) in [
            ("harnd.log", b"thr\n"),
            ("harnd.log.1", b"two!"),
            ("harnd.log.2", b"one!"),
        ] {
            let path = dir.join(name);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }
}
