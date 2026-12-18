//! The api's console log (`api-console.log`): rotated before each start, and marked, so a
//! failure message quotes only this start's lines.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub const MARKER: &str = "--- voice-tutor starts the api ---";

/// Over `max_bytes`, the log becomes `<log>.1` (replacing an older one). No log: nothing.
///
/// # Errors
///
/// When the log cannot be renamed.
pub fn rotate(path: &Path, max_bytes: u64) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.len() > max_bytes => {
            let mut backup = path.as_os_str().to_owned();
            backup.push(".1");
            fs::rename(path, backup)
        }
        _ => Ok(()),
    }
}

/// Appends the marker line (creating the log and its folder).
///
/// # Errors
///
/// When the log cannot be written.
pub fn mark(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut log = OpenOptions::new().create(true).append(true).open(path)?;
    write!(log, "\n{MARKER}\n")
}

/// The text after the last marker line; all of it when there is none.
#[must_use]
pub fn after_last_marker(text: &str) -> &str {
    match text.rfind(MARKER) {
        Some(at) => text[at + MARKER.len()..]
            .strip_prefix('\n')
            .unwrap_or(&text[at + MARKER.len()..]),
        None => text,
    }
}

/// Why the api could not start. A missing program, or on Windows one the system refused as
/// infected (`ERROR_VIRUS_INFECTED`, `ERROR_VIRUS_DELETED`), denied (`ERROR_ACCESS_DENIED`),
/// swapped for something that is not a program (`ERROR_BAD_EXE_FORMAT`) or blocked by a policy
/// (`ERROR_ACCESS_DISABLED_BY_POLICY`, an application control block), is most often an
/// antivirus that quarantined or blocked the unsigned `vt-api`: the message says what to do.
#[must_use]
pub fn spawn_failure(program: &Path, error: &io::Error) -> String {
    let program = program.display();
    let blocked = cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(5 | 193 | 225 | 226 | 1260 | 4551)
        );
    if error.kind() == io::ErrorKind::NotFound || blocked {
        format!(
            "The api is missing or was blocked ({program}). An antivirus may have quarantined \
             it: restore it from the antivirus's quarantine, or reinstall voice-tutor."
        )
    } else {
        format!("The api could not start ({program}): {error}.")
    }
}

/// `what`, then the log's lines when there are any.
#[must_use]
pub fn failure_message(what: &str, log: &str) -> String {
    let log = log.trim();
    if log.is_empty() {
        what.to_owned()
    } else {
        format!("{what}\n\n{log}")
    }
}

#[cfg(test)]
#[path = "tests/logs.rs"]
mod tests;
