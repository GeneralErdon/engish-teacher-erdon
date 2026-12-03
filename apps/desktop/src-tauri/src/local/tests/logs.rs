use super::*;
use std::fs;
use std::path::{Path, PathBuf};

/// A fresh folder of its own under the system temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir()
            .join(format!("vt-logs-{}-{test}", std::process::id()))
            .join("José Pérez")
            .join("logs");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("creates the scratch folder");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn log(&self) -> PathBuf {
        self.0.join("api-console.log")
    }

    fn backup(&self) -> PathBuf {
        self.0.join("api-console.log.1")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The process's own folder, above `José Pérez/logs`.
        if let Some(root) = self.0.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(root);
        }
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("reads the file")
}

/// The names in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("lists the folder")
        .map(|entry| {
            entry
                .expect("reads an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn the_marker_is_the_agreed_line() {
    assert_eq!(MARKER, "--- voice-tutor starts the api ---");
}

// --- rotate ---

#[test]
fn a_log_over_the_limit_moves_to_dot_1() {
    let scratch = Scratch::new("rotate");
    fs::write(scratch.log(), "0123456789+").expect("writes the log");

    rotate(&scratch.log(), 10).expect("rotates");

    assert!(!scratch.log().exists());
    assert_eq!(read(&scratch.backup()), "0123456789+");
}

#[test]
fn a_log_at_or_under_the_limit_stays() {
    let scratch = Scratch::new("under");
    fs::write(scratch.log(), "0123456789").expect("writes the log");

    rotate(&scratch.log(), 10).expect("rotates");

    assert_eq!(read(&scratch.log()), "0123456789");
    assert_eq!(entries(scratch.path()), ["api-console.log"]);
}

#[test]
fn an_older_backup_is_replaced() {
    let scratch = Scratch::new("replace");
    fs::write(scratch.backup(), "the session before last").expect("writes the backup");
    fs::write(scratch.log(), "the last session, long enough").expect("writes the log");

    rotate(&scratch.log(), 10).expect("rotates");

    assert_eq!(read(&scratch.backup()), "the last session, long enough");
    assert_eq!(entries(scratch.path()), ["api-console.log.1"]);
}

#[test]
fn a_missing_log_is_left_missing() {
    let scratch = Scratch::new("missing");

    rotate(&scratch.log(), 10).expect("nothing to rotate");

    assert_eq!(entries(scratch.path()), Vec::<String>::new());
}

#[test]
fn a_rotation_that_cannot_move_the_log_reports_it_and_keeps_the_log() {
    let scratch = Scratch::new("blocked");
    fs::write(scratch.log(), "0123456789+").expect("writes the log");
    // A folder, with something in it, where the backup should go.
    fs::create_dir(scratch.backup()).expect("creates the folder");
    fs::write(scratch.backup().join("keep"), "").expect("fills the folder");

    assert!(rotate(&scratch.log(), 10).is_err());
    assert_eq!(read(&scratch.log()), "0123456789+");
}

// --- mark ---

#[test]
fn mark_creates_the_log_with_the_marker_line() {
    let scratch = Scratch::new("mark-new");

    mark(&scratch.log()).expect("marks");

    assert_eq!(read(&scratch.log()), format!("\n{MARKER}\n"));
}

#[test]
fn mark_appends_after_what_is_there() {
    let scratch = Scratch::new("mark-append");
    fs::write(scratch.log(), "INFO: Application startup complete.\n").expect("writes the log");

    mark(&scratch.log()).expect("marks");
    mark(&scratch.log()).expect("marks again");

    assert_eq!(
        read(&scratch.log()),
        format!("INFO: Application startup complete.\n\n{MARKER}\n\n{MARKER}\n")
    );
}

// --- after_last_marker ---

#[test]
fn without_a_marker_the_whole_text_counts() {
    let text = "INFO: Started server process\nERROR: boom\n";

    assert_eq!(after_last_marker(text), text);
}

#[test]
fn only_the_text_after_the_last_marker_line_counts() {
    let text = format!(
        "old session\n\n{MARKER}\nsession before\n\n{MARKER}\nINFO: Started server process\nERROR: boom\n"
    );

    assert_eq!(
        after_last_marker(&text),
        "INFO: Started server process\nERROR: boom\n"
    );
}

#[test]
fn a_marker_that_ends_the_text_leaves_nothing() {
    assert_eq!(after_last_marker(&format!("old session\n\n{MARKER}\n")), "");
    assert_eq!(after_last_marker(&format!("old session\n{MARKER}")), "");
}

#[test]
fn an_empty_text_is_empty() {
    assert_eq!(after_last_marker(""), "");
}

/// L5: the message of a failed start quotes this start's output, never an earlier session's.
#[test]
fn a_marked_log_gives_only_this_starts_lines() {
    let scratch = Scratch::new("flow");
    fs::write(
        scratch.log(),
        "INFO: Uvicorn running on http://127.0.0.1:41234\nINFO: Shutting down\n",
    )
    .expect("writes the log");

    mark(&scratch.log()).expect("marks");
    let mut log = read(&scratch.log());
    log.push_str(
        "Traceback (most recent call last):\nOSError: [Errno 98] address already in use\n",
    );
    fs::write(scratch.log(), &log).expect("appends the api's output");

    assert_eq!(
        after_last_marker(&read(&scratch.log())),
        "Traceback (most recent call last):\nOSError: [Errno 98] address already in use\n"
    );
}

// --- failure_message ---

#[test]
fn a_failure_with_a_log_quotes_it_after_a_blank_line() {
    let log = "\n\nTraceback (most recent call last):\n  File \"vt_api\"\nOSError: boom\n\n";

    assert_eq!(
        failure_message("The api stopped while it was starting.", log),
        "The api stopped while it was starting.\n\nTraceback (most recent call last):\n  File \"vt_api\"\nOSError: boom"
    );
}

#[test]
fn a_failure_without_a_log_is_just_what_happened() {
    assert_eq!(
        failure_message("The api did not answer in time.", ""),
        "The api did not answer in time."
    );
    assert_eq!(
        failure_message("The api did not answer in time.", "\n \n\t\n"),
        "The api did not answer in time."
    );
}
