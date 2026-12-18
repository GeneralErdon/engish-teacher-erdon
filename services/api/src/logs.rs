//! Logs: the console always, and in local mode `api.log` in `VT_LOG_DIR`, rotated by size, with
//! the Python api's line format:
//! `2026-12-10 14:24:00,123 INFO vt_api::services::llm: <message>` (local time; levels `DEBUG`,
//! `INFO`, `WARNING`, `ERROR`). Each request writes one access line at INFO, target
//! `vt_api::access`: `<client ip:port> - "<METHOD> <path?query> HTTP/1.1" <status>`.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

use crate::config::LogLevel;

/// `api.log` is rotated past this size.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Rotated files kept: `api.log.1` (the newest) … `api.log.3`.
pub const BACKUPS: usize = 3;

/// Keeps the log file open; flushes it when dropped.
pub struct LogGuard {
    file: Option<Arc<Mutex<RotatingFile>>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.lock().unwrap_or_else(PoisonError::into_inner).flush();
        }
    }
}

/// A file rotated by size as Python's `RotatingFileHandler` rotates it: before a line that would
/// take it to `max_bytes` or past, `<file>.N` becomes `<file>.N+1` (the last one dropped), the
/// file becomes `<file>.1`, and a new file starts. An empty file is never rotated: a line longer
/// than `max_bytes` goes in whole. Each write is one line, written through at once.
pub struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    backups: usize,
    /// `None` after a rotation that could not reopen the file: the next write tries again.
    file: Option<File>,
    /// The file's size, as `tell()` gave it to Python.
    size: u64,
    /// A regular file (not a device or a pipe): only those are rotated.
    regular: bool,
}

impl RotatingFile {
    /// Opens (appending to) `path`, creating its folder.
    ///
    /// # Errors
    /// The folder or the file cannot be made or opened.
    pub fn open(path: &Path, max_bytes: u64, backups: usize) -> io::Result<Self> {
        if let Some(folder) = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
        {
            fs::create_dir_all(folder)?;
        }
        let mut rotating = Self {
            path: path.to_owned(),
            max_bytes,
            backups,
            file: None,
            size: 0,
            regular: true,
        };
        rotating.reopen()?;
        Ok(rotating)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let metadata = file.metadata()?;
        self.size = metadata.len();
        self.regular = metadata.is_file();
        self.file = Some(file);
        Ok(())
    }

    fn numbered(&self, number: usize) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{number}"));
        PathBuf::from(name)
    }

    /// Python's `doRollover`. The file is closed first (Windows renames no open file); a rename
    /// that fails leaves the files as they are, and writing goes on.
    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        if self.backups > 0 {
            for number in (1..self.backups).rev() {
                let (from, to) = (self.numbered(number), self.numbered(number + 1));
                if from.exists() {
                    let _ = fs::remove_file(&to);
                    let _ = fs::rename(&from, &to);
                }
            }
            let first = self.numbered(1);
            let _ = fs::remove_file(&first);
            let _ = fs::rename(&self.path, &first);
        }
        self.reopen()
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let length = buffer.len() as u64;
        if self.file.is_none() {
            self.reopen()?;
        }
        if self.max_bytes > 0
            && self.regular
            && self.size > 0
            && self.size + length >= self.max_bytes
        {
            self.rotate()?;
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("the log file is not open"))?;
        file.write_all(buffer)?;
        self.size += length;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), File::flush)
    }
}

/// tracing's levels by Python's names. tracing has no CRITICAL, Python no TRACE.
fn python_name(level: Level) -> &'static str {
    match level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARNING",
        Level::INFO => "INFO",
        Level::DEBUG | Level::TRACE => "DEBUG",
    }
}

fn filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Debug => LevelFilter::DEBUG,
        LogLevel::Info => LevelFilter::INFO,
        LogLevel::Warning => LevelFilter::WARN,
        LogLevel::Error | LogLevel::Critical => LevelFilter::ERROR,
    }
}

/// An event's message, then its other fields as ` name=value`.
#[derive(Default)]
struct Message {
    text: String,
    fields: String,
}

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.text.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.text, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

/// Writes every event at `level` and above to the console and, when given, the file.
struct Lines {
    level: LevelFilter,
    file: Option<Arc<Mutex<RotatingFile>>>,
}

impl<S: Subscriber> Layer<S> for Lines {
    fn enabled(&self, metadata: &Metadata<'_>, _context: Context<'_, S>) -> bool {
        *metadata.level() <= self.level && *metadata.level() != Level::TRACE
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.level.min(LevelFilter::DEBUG))
    }

    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut message = Message::default();
        event.record(&mut message);
        let level = python_name(*event.metadata().level());
        let text = format!("{}{}", message.text, message.fields);
        // uvicorn's console formatter: `LEVEL:` padded to 9, then the message; no colours.
        let console = format!("{:<9} {text}\n", format!("{level}:"));
        let _ = io::stderr().lock().write_all(console.as_bytes());
        if let Some(file) = &self.file {
            let line = format!(
                "{} {level} {}: {text}\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f"),
                event.metadata().target()
            );
            let _ = file
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write_all(line.as_bytes());
        }
    }
}

/// The logging setup, not installed: events at `level` and above to the console (`stderr`, as
/// uvicorn's `LEVEL:     message`) and, with `log_dir`, to `<log_dir>/api.log` in the file format.
///
/// # Errors
/// The log folder or file cannot be made.
pub fn build(log_dir: Option<&Path>, level: LogLevel) -> io::Result<(tracing::Dispatch, LogGuard)> {
    let file = log_dir
        .map(|folder| RotatingFile::open(&folder.join("api.log"), MAX_BYTES, BACKUPS))
        .transpose()?
        .map(|file| Arc::new(Mutex::new(file)));
    let lines = Lines {
        level: filter(level),
        file: file.clone(),
    };
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(lines));
    Ok((dispatch, LogGuard { file }))
}

/// [`build`], installed for the whole process.
///
/// # Errors
/// The log folder or file cannot be made, or logging was installed already.
pub fn init(log_dir: Option<&Path>, level: LogLevel) -> io::Result<LogGuard> {
    let (dispatch, guard) = build(log_dir, level)?;
    tracing::dispatcher::set_global_default(dispatch).map_err(io::Error::other)?;
    Ok(guard)
}
