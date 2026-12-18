use super::*;
use std::fs;
use std::io;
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

// --- spawn_failure ---

/// Where the installed api would be, in a folder of a user with spaces and accents.
fn installed_api() -> PathBuf {
    std::env::temp_dir()
        .join(format!("vt-logs-{}-spawn", std::process::id()))
        .join("José Pérez")
        .join("voice tutor")
        .join("backend")
        .join(if cfg!(windows) {
            "vt-api.exe"
        } else {
            "vt-api"
        })
}

fn names_the_antivirus(program: &Path) -> String {
    format!(
        "The api is missing or was blocked ({}). An antivirus may have quarantined it: restore it \
         from the antivirus's quarantine, or reinstall voice-tutor.",
        program.display()
    )
}

/// An antivirus that quarantines the unsigned `vt-api` leaves nothing where it was: starting it
/// fails as a missing file, which is what the real start gives here too.
#[test]
fn a_missing_api_names_the_antivirus() {
    let program = installed_api();
    let started = std::process::Command::new(&program)
        .spawn()
        .expect_err("nothing is there to start");

    for error in [io::Error::from(io::ErrorKind::NotFound), started] {
        assert_eq!(
            spawn_failure(&program, &error),
            names_the_antivirus(&program),
            "{error:?}"
        );
    }
}

/// Windows refuses to start a file its antivirus flagged: `ERROR_VIRUS_INFECTED` (225) and
/// `ERROR_VIRUS_DELETED` (226), which `std` files under no `ErrorKind` of their own.
#[cfg(windows)]
#[test]
fn a_blocked_api_on_windows_names_the_antivirus() {
    let program = installed_api();

    for code in [225, 226] {
        let error = io::Error::from_raw_os_error(code);

        assert_eq!(
            spawn_failure(&program, &error),
            names_the_antivirus(&program),
            "{error:?}"
        );
    }
}

/// Antivirus and application-control products other than Defender block the start with other
/// codes: `ERROR_ACCESS_DENIED` (5), `ERROR_BAD_EXE_FORMAT` (193, a file emptied or replaced in
/// quarantine), `ERROR_ACCESS_DISABLED_BY_POLICY` (1260) and 4551 (an application control policy
/// blocked the file). Each names the antivirus too.
#[cfg(windows)]
#[test]
fn an_api_blocked_by_other_antivirus_codes_on_windows_names_the_antivirus() {
    let program = installed_api();

    for code in [5, 193, 1260, 4551] {
        let error = io::Error::from_raw_os_error(code);

        assert_eq!(
            spawn_failure(&program, &error),
            names_the_antivirus(&program),
            "{code}: {error:?}"
        );
    }
}

/// Off Windows, those raw codes are other errors (5 is Linux's `EIO`) and keep their own text.
#[cfg(not(windows))]
#[test]
fn raw_errors_5_193_1260_and_4551_name_no_antivirus_off_windows() {
    let program = installed_api();

    for code in [5, 193, 1260, 4551] {
        let error = io::Error::from_raw_os_error(code);

        assert_eq!(
            spawn_failure(&program, &error),
            format!("The api could not start ({}): {error}.", program.display()),
            "{code}"
        );
    }
}

/// 225 and 226 name the antivirus only where they mean it: elsewhere they are no error the
/// system knows, and keep their own text.
#[cfg(not(windows))]
#[test]
fn raw_errors_225_and_226_name_no_antivirus_off_windows() {
    let program = installed_api();

    for code in [225, 226] {
        let error = io::Error::from_raw_os_error(code);

        assert_eq!(
            spawn_failure(&program, &error),
            format!("The api could not start ({}): {error}.", program.display())
        );
    }
}

#[test]
fn other_start_failures_keep_their_text() {
    let program = installed_api();
    let shown = program.display();

    for (error, expected) in [
        (
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Permission denied (os error 13)",
            ),
            format!("The api could not start ({shown}): Permission denied (os error 13)."),
        ),
        (
            io::Error::other("Exec format error (os error 8)"),
            format!("The api could not start ({shown}): Exec format error (os error 8)."),
        ),
    ] {
        assert_eq!(spawn_failure(&program, &error), expected);
    }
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
