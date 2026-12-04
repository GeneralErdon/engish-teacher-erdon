//! The last lines of a log, for the message of a backend that failed.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The most read from the end of a file.
const MAX_BYTES: u64 = 64 * 1024;

/// The last `n` lines of the file at `path`: "" when it cannot be read. Only its last 64 KiB
/// are read; invalid UTF-8 is replaced; a trailing newline ends the last line.
#[must_use]
pub fn tail_lines(path: &Path, n: usize) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    let start = length.saturating_sub(MAX_BYTES);
    let mut bytes = Vec::new();
    let read = file
        .seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut bytes));
    if read.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if start > 0 && lines.len() > 1 {
        lines.remove(0); // a line cut by the 64 KiB start
    }
    let from = lines.len().saturating_sub(n);
    lines[from..].join("\n")
}

#[cfg(test)]
#[path = "tests/tail.rs"]
mod tests;
