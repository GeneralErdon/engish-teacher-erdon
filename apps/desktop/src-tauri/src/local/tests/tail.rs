use super::*;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// The most `tail_lines` reads from the end of a file.
const WINDOW: usize = 64 * 1024;

/// A fresh folder of its own under the system temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vt-tail-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("creates the scratch folder");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// `api-console.log` in the folder, holding `contents`.
    fn log(&self, contents: impl AsRef<[u8]>) -> PathBuf {
        let file = self.0.join("api-console.log");
        fs::write(&file, contents).expect("writes the log");
        file
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `count` numbered lines of 100 bytes each, newline included.
fn numbered_lines(count: usize) -> String {
    let mut text = String::new();
    for number in 1..=count {
        writeln!(text, "line {number:06}: {}", "x".repeat(86)).expect("writes to a String");
    }
    text
}

#[test]
fn the_last_lines_are_joined_by_newlines() {
    let scratch = Scratch::new("last");
    let log = scratch.log("one\ntwo\nthree\nfour\n");

    assert_eq!(tail_lines(&log, 2), "three\nfour");
}

#[test]
fn a_trailing_newline_is_not_an_empty_last_line() {
    let scratch = Scratch::new("trailing");

    assert_eq!(tail_lines(&scratch.log("one\ntwo\n"), 1), "two");
    assert_eq!(tail_lines(&scratch.log("one\ntwo"), 1), "two");
}

#[test]
fn fewer_lines_than_asked_gives_them_all() {
    let scratch = Scratch::new("fewer");
    let log = scratch.log("Traceback (most recent call last):\nOSError: [Errno 98] in use\n");

    assert_eq!(
        tail_lines(&log, 20),
        "Traceback (most recent call last):\nOSError: [Errno 98] in use"
    );
}

#[test]
fn exactly_as_many_lines_as_asked_gives_them_all() {
    let scratch = Scratch::new("exact");

    assert_eq!(tail_lines(&scratch.log("a\nb\nc\n"), 3), "a\nb\nc");
}

#[test]
fn blank_lines_inside_the_tail_are_kept() {
    let scratch = Scratch::new("blank");

    assert_eq!(tail_lines(&scratch.log("a\n\nb\n"), 2), "\nb");
}

#[test]
fn windows_line_ends_lose_their_carriage_return() {
    let scratch = Scratch::new("crlf");
    let log = scratch.log("one\r\ntwo\r\nthree\r\n");

    assert_eq!(tail_lines(&log, 2), "two\nthree");
}

#[test]
fn bytes_that_are_not_utf8_are_replaced() {
    let scratch = Scratch::new("lossy");
    let log = scratch.log(b"ok\nbad \xff\xfe end\n");

    assert_eq!(tail_lines(&log, 2), "ok\nbad \u{fffd}\u{fffd} end");
}

#[test]
fn accents_survive() {
    let scratch = Scratch::new("accents");
    let log = scratch.log("No such file: C:\\Users\\José Pérez\\notes\n");

    assert_eq!(
        tail_lines(&log, 1),
        "No such file: C:\\Users\\José Pérez\\notes"
    );
}

#[test]
fn zero_lines_is_empty() {
    let scratch = Scratch::new("zero");

    assert_eq!(tail_lines(&scratch.log("one\ntwo\n"), 0), "");
}

#[test]
fn an_empty_file_is_empty() {
    let scratch = Scratch::new("empty");

    assert_eq!(tail_lines(&scratch.log(""), 5), "");
}

#[test]
fn a_missing_file_is_empty() {
    let scratch = Scratch::new("missing");

    assert_eq!(tail_lines(&scratch.path().join("api-console.log"), 5), "");
}

#[test]
fn an_unreadable_file_is_empty() {
    let scratch = Scratch::new("unreadable");
    // A folder where the log should be: it exists, but cannot be read as a file.
    let log = scratch.path().join("api-console.log");
    fs::create_dir(&log).expect("creates the folder");

    assert_eq!(tail_lines(&log, 5), "");
}

#[test]
fn the_end_of_a_large_log_is_found() {
    let scratch = Scratch::new("large");
    let text = numbered_lines(20_000); // 2 MB
    let log = scratch.log(&text);

    let expected: Vec<&str> = text.lines().skip(20_000 - 3).collect();
    assert_eq!(tail_lines(&log, 3), expected.join("\n"));
}

/// Asked for every line of a 2 MB log, it gives only what fits in the last 64 KiB: the end of the
/// file, never more.
#[test]
fn only_the_last_64_kib_of_a_large_log_are_read() {
    let scratch = Scratch::new("window");
    let text = numbered_lines(20_000);
    let log = scratch.log(&text);

    let tail = tail_lines(&log, usize::MAX);

    assert!(tail.len() <= WINDOW, "{} bytes", tail.len());
    // At least the whole lines a 64 KiB window holds, but one (100 bytes each).
    assert!(
        tail.lines().count() >= WINDOW / 100 - 1,
        "{} lines",
        tail.lines().count()
    );
    assert!(text.trim_end().ends_with(&tail), "not the end of the log");
    assert!(tail.ends_with(&format!("line {:06}: {}", 20_000, "x".repeat(86))));
}
