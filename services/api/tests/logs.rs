//! Logs (`vt_api::logs`), translated from `tests/unit/test_logs.py`: with `VT_LOG_DIR`, the api
//! writes `api.log` there, rotated, besides the console output uvicorn gave.
//!
//! The Python tests checked a `logging` dict config; these check what it produced: the file and
//! its lines, `YYYY-MM-DD HH:MM:SS,mmm LEVEL target: message` in local time with Python's level
//! names, rotation as `RotatingFileHandler` rotates (5 MiB, three backups), the console as
//! uvicorn's formatter wrote it (`INFO:     message`), and one access line per request. Every
//! level, target and message is the api's own: the dict-config details (a copy of uvicorn's
//! config, handlers per logger, `disabled` loggers) have no Rust counterpart.
//!
//! uvicorn's console access line ended with the status phrase (`200 OK`), its file line without
//! (`200`): one event cannot say both, and the console line is only checked to begin as the file
//! line's message does.

mod process_support;

use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{Local, NaiveDateTime, TimeDelta, Utc};
use process_support::{
    APP_EXIT, ApiSetup, FakeProvider, KillOnDrop, child_role, free_port, get, raw_exchange,
    request, rerun, running_on, send_json, send_raw_json, settings_in, wait_child,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use vt_api::config::LogLevel;
use vt_api::logs::{self, BACKUPS, MAX_BYTES, RotatingFile};
use vt_api::server;

/// The plan's "5 MB", in its own units (it counts 1.5 GB as 1536 MiB).
const FIVE_MB: u64 = 5 * 1024 * 1024;

/// One line of `api.log`.
#[derive(Debug, Clone)]
struct FileLine {
    time: NaiveDateTime,
    level: String,
    target: String,
    message: String,
}

/// `YYYY-MM-DD HH:MM:SS,mmm LEVEL target: message`, every field at its width; `None` otherwise.
fn parse_line(line: &str) -> Option<FileLine> {
    let stamp = line.get(..23)?;
    let shape = stamp.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        10 => byte == b' ',
        13 | 16 => byte == b':',
        19 => byte == b',',
        _ => byte.is_ascii_digit(),
    });
    if !shape {
        return None;
    }
    let time =
        NaiveDateTime::parse_from_str(&stamp.replace(',', "."), "%Y-%m-%d %H:%M:%S%.3f").ok()?;
    let rest = line.get(23..)?.strip_prefix(' ')?;
    let (level, rest) = rest.split_once(' ')?;
    let (target, message) = rest.split_once(": ")?;
    Some(FileLine {
        time,
        level: level.to_owned(),
        target: target.to_owned(),
        message: message.to_owned(),
    })
}

/// Every line of `text`, each in the file format (panics on one that is not).
fn file_lines(text: &str) -> Vec<FileLine> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse_line(line).unwrap_or_else(|| panic!("not an api.log line: {line:?}\n{text}"))
        })
        .collect()
}

fn read_log(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    String::from_utf8(bytes).expect("api.log is UTF-8")
}

/// Builds the logging for `log_dir` at `level`, runs `emit` with it as this thread's default,
/// then drops it, which flushes the file.
fn log_with(log_dir: Option<&Path>, level: LogLevel, emit: impl FnOnce()) {
    let (dispatch, _guard) = logs::build(log_dir, level).expect("the logging is built");
    tracing::dispatcher::with_default(&dispatch, emit);
} // the guard goes last: the file is flushed

/// A runtime whose every thread (workers and blocking ones) logs to `dispatch`.
fn runtime_logging_to(dispatch: &tracing::Dispatch) -> tokio::runtime::Runtime {
    let on_start = dispatch.clone();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // For the thread's whole life: a guard dropped would restore the previous default.
            std::mem::forget(tracing::dispatcher::set_default(&on_start));
        })
        .build()
        .expect("a runtime")
}

#[test]
fn log_config_writes_api_log() {
    let folder = TempDir::new().expect("a temporary folder");
    let log_dir = folder.path().join("logs"); // missing: created

    log_with(Some(&log_dir), LogLevel::Info, || {
        tracing::info!(target: "vt_api::server", "running on http://127.0.0.1:8080 (Press CTRL+C to quit)");
        tracing::info!(target: "vt_api::access", "127.0.0.1:50000 - \"GET /healthz HTTP/1.1\" 200");
        tracing::info!(target: "vt_api::container", "Settings database ready");
        tracing::debug!(target: "vt_api::container", "below the level");
        // Python's root logger took every library's records: so does the file.
        tracing::warn!(target: "hyper", "from another crate");
    });

    let written = read_log(&log_dir.join("api.log"));
    for message in [
        "running on http://127.0.0.1:8080 (Press CTRL+C to quit)",
        "\"GET /healthz HTTP/1.1\" 200",
        "Settings database ready",
        "from another crate",
    ] {
        assert_eq!(written.matches(message).count(), 1, "{message}:\n{written}"); // once
    }
    assert!(!written.contains("below the level"), "{written}");
}

#[test]
fn log_config_rotates_api_log() {
    assert_eq!((MAX_BYTES, BACKUPS), (FIVE_MB, 3));
    let folder = TempDir::new().expect("a temporary folder");
    let padding = "x".repeat(1000);
    let count = 5400; // about 5.4 MiB of lines

    log_with(Some(folder.path()), LogLevel::Info, || {
        for number in 0..count {
            tracing::info!(target: "vt_api::bulk", "{number:05} {padding}");
        }
    });

    let rotated = folder.path().join("api.log.1");
    let size = fs::metadata(&rotated).expect("api.log.1 after 5 MiB").len();
    assert!(size < MAX_BYTES, "api.log.1 holds {size} bytes");
    assert!(size > MAX_BYTES - 2000, "api.log.1 holds {size} bytes");
    assert!(!folder.path().join("api.log.2").exists());
    // Whole lines on each side, and every line once, in order.
    let older = read_log(&rotated);
    let newer = read_log(&folder.path().join("api.log"));
    assert!(older.ends_with('\n'));
    let numbers: Vec<usize> = file_lines(&older)
        .into_iter()
        .chain(file_lines(&newer))
        .map(|line| line.message[..5].parse().expect("a numbered line"))
        .collect();
    assert_eq!(numbers, (0..count).collect::<Vec<_>>());
}

#[test]
fn log_config_none_without_dir() {
    // No folder: the console only, no file anywhere (the working folder included).
    let here = Path::new("api.log");
    let there_before = here.exists();

    log_with(None, LogLevel::Info, || {
        tracing::info!(target: "vt_api::container", "to the console only");
    });

    if !there_before {
        assert!(!here.exists(), "api.log written in the working folder");
    }
}

#[test]
fn log_config_in_a_folder_with_spaces_and_accents() {
    // The log folder is under the user's (`C:\Users\José Pérez\…`), and lines carry such paths.
    // Missing parents are created; the file is UTF-8 and each line names its level and target
    // (what a "failed" report points the learner to).
    let folder = TempDir::new().expect("a temporary folder");
    let log_dir = folder
        .path()
        .join("José Pérez")
        .join("App Data")
        .join("voice-tutor")
        .join("logs");

    log_with(Some(&log_dir), LogLevel::Info, || {
        tracing::info!(target: "vt_api::engines", "whisper-server failed in {} ✗", log_dir.display());
    });

    let written = read_log(&log_dir.join("api.log"));
    let lines: Vec<FileLine> = file_lines(&written)
        .into_iter()
        .filter(|line| line.message.contains("whisper-server failed"))
        .collect();
    assert_eq!(lines.len(), 1, "{written}");
    assert!(
        lines[0]
            .message
            .contains(&format!("{} ✗", log_dir.display()))
    );
    assert_eq!(lines[0].level, "INFO");
    assert_eq!(lines[0].target, "vt_api::engines");
}

/// A call site met before any logging is set up, as module code runs before `main` sets it up.
fn early(message: &str) {
    tracing::info!(target: "vt_api::audit::created_at_import", "{message}");
}

#[test]
fn log_config_keeps_the_loggers_created_before() {
    // tracing caches whether a call site is wanted: one first met with no logging must still be
    // heard once the logging is there.
    early("before any logging");
    let folder = TempDir::new().expect("a temporary folder");

    log_with(Some(folder.path()), LogLevel::Info, || early("still heard"));

    let written = read_log(&folder.path().join("api.log"));
    assert!(written.contains("still heard"), "{written}");
    assert!(!written.contains("before any logging"), "{written}");
}

#[test]
fn the_file_line_is_time_level_target_message() {
    let folder = TempDir::new().expect("a temporary folder");
    let before = Local::now().naive_local();

    log_with(Some(folder.path()), LogLevel::Info, || {
        tracing::info!(target: "vt_api::services::llm", "Settings database ready; its key comes from the key file");
    });

    let after = Local::now().naive_local();
    let written = read_log(&folder.path().join("api.log"));
    assert!(!written.contains('\u{1b}'), "no colours in the file");
    let line = written
        .lines()
        .find(|line| line.contains("Settings database ready"))
        .unwrap_or_else(|| panic!("no line:\n{written}"));
    let parsed = parse_line(line).unwrap_or_else(|| panic!("not the file format: {line:?}"));
    assert_eq!(parsed.level, "INFO");
    assert_eq!(parsed.target, "vt_api::services::llm");
    assert_eq!(
        parsed.message,
        "Settings database ready; its key comes from the key file"
    );
    // Local time, as Python's `asctime`.
    let slack = TimeDelta::seconds(1);
    assert!(
        parsed.time >= before - slack && parsed.time <= after + slack,
        "{} is not the local time ({before} to {after})",
        parsed.time
    );
}

/// The levels of the lines whose message is one of `messages`, by message.
fn levels_written(level: LogLevel) -> Vec<(String, String)> {
    let folder = TempDir::new().expect("a temporary folder");
    log_with(Some(folder.path()), level, || {
        tracing::trace!(target: "vt_api::levels", "a trace");
        tracing::debug!(target: "vt_api::levels", "a debug");
        tracing::info!(target: "vt_api::levels", "an info");
        tracing::warn!(target: "vt_api::levels", "a warning");
        tracing::error!(target: "vt_api::levels", "an error");
    });
    let path = folder.path().join("api.log");
    let written = if path.exists() {
        read_log(&path)
    } else {
        String::new()
    };
    file_lines(&written)
        .into_iter()
        .filter(|line| line.target == "vt_api::levels")
        .map(|line| (line.message, line.level))
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(message, level)| ((*message).to_owned(), (*level).to_owned()))
        .collect()
}

#[test]
fn levels_are_written_with_pythons_names() {
    // DEBUG shows all Python showed; tracing's TRACE has no Python level and is never written.
    assert_eq!(
        levels_written(LogLevel::Debug),
        pairs(&[
            ("a debug", "DEBUG"),
            ("an info", "INFO"),
            ("a warning", "WARNING"),
            ("an error", "ERROR"),
        ])
    );
}

#[test]
fn the_level_filters_the_file() {
    assert_eq!(
        levels_written(LogLevel::Info),
        pairs(&[
            ("an info", "INFO"),
            ("a warning", "WARNING"),
            ("an error", "ERROR")
        ])
    );
    assert_eq!(
        levels_written(LogLevel::Warning),
        pairs(&[("a warning", "WARNING"), ("an error", "ERROR")])
    );
    assert_eq!(
        levels_written(LogLevel::Error),
        pairs(&[("an error", "ERROR")])
    );
    // tracing has no CRITICAL: the errors still show.
    assert_eq!(
        levels_written(LogLevel::Critical),
        pairs(&[("an error", "ERROR")])
    );
}

// ---------------------------------------------------------------- rotation, as Python's

fn write_lines(file: &mut RotatingFile, lines: &[&str]) {
    for line in lines {
        file.write_all(line.as_bytes()).expect("a line is written");
    }
    file.flush().expect("the file flushes");
}

fn text_of(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

#[test]
fn rotating_file_keeps_three_backups_and_drops_the_oldest() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("api.log");
    let records: Vec<String> = (1..=5)
        .map(|number| format!("record {number} {}\n", "-".repeat(30)))
        .collect();
    let mut file = RotatingFile::open(&path, 64, 3).expect("the file opens");

    // Two records never fit in 64 bytes: each one after the first starts a new file.
    write_lines(
        &mut file,
        &records.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    drop(file);

    let at = |suffix: &str| text_of(&folder.path().join(format!("api.log{suffix}")));
    assert_eq!(at("").as_deref(), Some(records[4].as_str()));
    assert_eq!(at(".1").as_deref(), Some(records[3].as_str()));
    assert_eq!(at(".2").as_deref(), Some(records[2].as_str()));
    assert_eq!(at(".3").as_deref(), Some(records[1].as_str()));
    assert_eq!(at(".4"), None, "the oldest is dropped");
}

#[test]
fn a_line_that_would_fill_the_file_to_max_bytes_starts_a_new_one() {
    // Python's `shouldRollover`: `position + len(line) >= maxBytes`, so a file never reaches
    // `maxBytes` itself.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("api.log");
    let mut file = RotatingFile::open(&path, 20, 3).expect("the file opens");

    write_lines(&mut file, &["0123456789\n", "0123456\n"]); // 19 bytes: one file
    assert!(!folder.path().join("api.log.1").exists());
    write_lines(&mut file, &["\n"]); // would make it 20
    drop(file);

    assert_eq!(
        text_of(&folder.path().join("api.log.1")).as_deref(),
        Some("0123456789\n0123456\n")
    );
    assert_eq!(text_of(&path).as_deref(), Some("\n"));
}

#[test]
fn a_line_longer_than_max_bytes_is_written_whole() {
    // An empty file is never rotated (Python's gh-116263): the long line goes in whole; the next
    // line starts a new file.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("api.log");
    let long = format!("{}\n", "x".repeat(25));
    let mut file = RotatingFile::open(&path, 10, 3).expect("the file opens");

    write_lines(&mut file, &[&long]);
    assert_eq!(text_of(&path).as_deref(), Some(long.as_str()));
    assert!(!folder.path().join("api.log.1").exists());
    write_lines(&mut file, &["y\n"]);
    drop(file);

    assert_eq!(
        text_of(&folder.path().join("api.log.1")).as_deref(),
        Some(long.as_str())
    );
    assert_eq!(text_of(&path).as_deref(), Some("y\n"));
}

#[test]
fn rotating_file_appends_and_counts_what_was_there() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("api.log");
    fs::write(&path, "old line\n").expect("a log from before");

    let mut file = RotatingFile::open(&path, 64, 3).expect("the file opens");
    write_lines(&mut file, &["new line\n"]);
    drop(file);
    assert_eq!(text_of(&path).as_deref(), Some("old line\nnew line\n"));

    // 18 bytes there: the next line would make 27.
    let mut file = RotatingFile::open(&path, 27, 3).expect("the file opens");
    write_lines(&mut file, &["3rd line\n"]);
    drop(file);
    assert_eq!(
        text_of(&folder.path().join("api.log.1")).as_deref(),
        Some("old line\nnew line\n")
    );
    assert_eq!(text_of(&path).as_deref(), Some("3rd line\n"));
}

#[test]
fn rotating_file_creates_its_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join("a").join("b").join("api.log");

    let mut file = RotatingFile::open(&path, 64, 3).expect("the file opens");
    write_lines(&mut file, &["first\n"]);
    drop(file);

    assert_eq!(text_of(&path).as_deref(), Some("first\n"));
}

// ---------------------------------------------------------------- the access line

/// Serves the api in-process (`server::start`, everything in `folder`) with the logging of
/// `folder/logs` at INFO on every thread, runs `client` against it on a blocking thread, shuts it
/// down, and gives back what `client` returned and the access lines' messages.
fn serve_logged<T: Send + 'static>(
    folder: &Path,
    client: impl FnOnce(SocketAddr) -> T + Send + 'static,
) -> (T, Vec<FileLine>) {
    let log_dir = folder.join("logs");
    let settings = settings_in(folder);
    let output = {
        let (dispatch, _guard) = logs::build(Some(&log_dir), LogLevel::Info).expect("the logging");
        let runtime = runtime_logging_to(&dispatch);
        tracing::dispatcher::with_default(&dispatch, || {
            runtime.block_on(async move {
                let api = match server::start(settings).await {
                    Ok(api) => api,
                    Err(error) => panic!("the api does not start: {error}"),
                };
                let address = api.local_addr();
                let output = tokio::task::spawn_blocking(move || client(address))
                    .await
                    .expect("the client");
                api.shutdown().await.expect("a clean shutdown");
                output
            })
        })
    }; // the runtime ends first (every thread done logging), then the guard flushes the file
    let written = read_log(&log_dir.join("api.log"));
    let access = file_lines(&written)
        .into_iter()
        .filter(|line| line.target == "vt_api::access")
        .collect();
    (output, access)
}

/// Whether a console line is the one looked for.
type LinePredicate<'a> = dyn Fn(&str) -> bool + 'a;

fn messages(lines: &[FileLine]) -> Vec<&str> {
    lines.iter().map(|line| line.message.as_str()).collect()
}

#[test]
fn each_request_writes_one_access_line() {
    // uvicorn's: `<client ip:port> - "<METHOD> <path?query> HTTP/1.1" <status>`, at INFO.
    let folder = TempDir::new().expect("a temporary folder");

    let (replies, access) = serve_logged(folder.path(), |address| {
        vec![
            get(address, "/healthz?probe=1"),
            get(address, "/nowhere"),
            send_raw_json(address, "POST", "/v1/llm/providers", b"{}"),
        ]
    });

    let statuses: Vec<u16> = replies.iter().map(|reply| reply.status).collect();
    assert_eq!(statuses, [200, 404, 422]);
    let expected = [
        format!(
            "{} - \"GET /healthz?probe=1 HTTP/1.1\" 200",
            replies[0].client
        ),
        format!("{} - \"GET /nowhere HTTP/1.1\" 404", replies[1].client),
        format!(
            "{} - \"POST /v1/llm/providers HTTP/1.1\" 422",
            replies[2].client
        ),
    ];
    assert_eq!(messages(&access), expected);
    assert!(access.iter().all(|line| line.level == "INFO"));
}

#[test]
fn the_access_line_names_the_http_version_and_the_target_as_sent() {
    // uvicorn wrote the request's own version (`HTTP/1.0`). The target is the one the client
    // sent, escapes and query as they came (uvicorn quoted the decoded path again: a choice).
    let folder = TempDir::new().expect("a temporary folder");

    let ((old, odd), access) = serve_logged(folder.path(), |address| {
        let old = raw_exchange(address, b"GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n");
        let odd = request(
            address,
            "GET",
            "/caf%c3%a9?x=%20&y",
            &[],
            None,
            Duration::from_secs(10),
        )
        .expect("an answer");
        (old, odd)
    });

    let (old_client, old_answer) = old;
    let status_line = String::from_utf8_lossy(&old_answer)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        status_line.split_whitespace().nth(1),
        Some("200"),
        "{status_line}"
    );
    assert_eq!(odd.status, 404);
    assert_eq!(
        messages(&access),
        [
            format!("{old_client} - \"GET /healthz HTTP/1.0\" 200"),
            format!("{} - \"GET /caf%c3%a9?x=%20&y HTTP/1.1\" 404", odd.client),
        ]
    );
}

// ---------------------------------------------------------------- through the binary

/// The api in local mode, logging to `dir/logs`, with `TZ` five hours and three quarters east of
/// UTC: its local time can never pass for UTC.
fn local_api(folder: &TempDir) -> ApiSetup {
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.set("TZ", "XST-05:45");
    setup
}

#[test]
fn log_config_keeps_the_console_output() {
    // The file is added, not swapped in: the console still shows what uvicorn's formatter wrote
    // (`INFO:     message`), for the developer running the api by hand and the app's log.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = local_api(&folder);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();

    let probe = api.get("/healthz?probe=1");
    api.close_stdin();
    let status = api.exits_within(APP_EXIT);

    assert!(status.success(), "{status}:\n{}", api.report());
    let console = api.stderr();
    assert!(!console.contains('\u{1b}'), "no colours off a terminal");
    let access = format!(
        "INFO:     {} - \"GET /healthz?probe=1 HTTP/1.1\" 200",
        probe.client
    );
    assert!(
        console.lines().any(|line| line.starts_with(&access)),
        "no {access:?} on the console:\n{console}"
    );
    let running = running_on(setup.address());
    assert!(
        console
            .lines()
            .any(|line| line.starts_with("INFO:     ") && line.ends_with(&running)),
        "no {running:?} on the console:\n{console}"
    );
    assert!(
        console
            .lines()
            .any(|line| line.starts_with("INFO:     Settings database ready")),
        "{console}"
    );

    let written = api.api_log();
    let lines = file_lines(&written);
    assert!(
        lines.iter().any(|line| line.target == "vt_api::access"
            && line.level == "INFO"
            && line.message == format!("{} - \"GET /healthz?probe=1 HTTP/1.1\" 200", probe.client)),
        "{written}"
    );
    assert!(
        lines.iter().any(|line| line.message.ends_with(&running)),
        "{written}"
    );
    assert_eq!(
        written.matches("Settings database ready").count(),
        1,
        "{written}"
    );
    // uvicorn's lines of a clean run, in their order.
    let pid = api.pid();
    let started = format!("INFO:     Started server process [{pid}]");
    let finished = format!("INFO:     Finished server process [{pid}]");
    let sequence: [(&str, &LinePredicate<'_>); 6] = [
        ("started", &|line| line == started),
        ("running", &|line| {
            line.starts_with("INFO:     ") && line.ends_with(&running)
        }),
        ("shutting down", &|line| line == "INFO:     Shutting down"),
        ("waiting", &|line| {
            line == "INFO:     Waiting for application shutdown."
        }),
        ("complete", &|line| {
            line == "INFO:     Application shutdown complete."
        }),
        ("finished", &|line| line == finished),
    ];
    let lines: Vec<&str> = console.lines().collect();
    let mut after = 0;
    for (name, wanted) in sequence {
        let Some(at) = lines[after..].iter().position(|line| wanted(line)) else {
            panic!("no {name} line after line {after}:\n{console}");
        };
        after += at + 1;
    }
}

#[test]
fn api_log_is_in_local_time() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = local_api(&folder);
    let started = Utc::now().naive_utc();
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    api.close_stdin();
    api.exits_within(APP_EXIT);
    let ended = Utc::now().naive_utc();

    let written = api.api_log();
    let lines = file_lines(&written);
    assert!(!lines.is_empty(), "{}", api.report());
    let east = TimeDelta::minutes(5 * 60 + 45);
    let slack = TimeDelta::seconds(2);
    for line in lines {
        let utc = line.time - east;
        assert!(
            utc >= started - slack && utc <= ended + slack,
            "{} is not UTC+05:45 between {started} and {ended} UTC",
            line.time
        );
    }
}

/// Keys that must never reach a log line (low entropy on purpose: they are not secrets).
const ENVIRONMENT_KEY: &str = "envkey-aaaa-aaaa-aaaa";
const SAVED_KEY: &str = "savedkey-bbbb-bbbb-bbbb";
const LISTING_KEY: &str = "listkey-cccc-cccc-cccc";
const REPLACED_KEY: &str = "newkey-dddd-dddd-dddd";
const BROKEN_BODY_KEY: &str = "rawkey-eeee-eeee-eeee";

/// The id of the provider named `name` in a settings view.
fn provider_id(view: &Value, name: &str) -> String {
    view["providers"]
        .as_array()
        .and_then(|providers| providers.iter().find(|provider| provider["name"] == name))
        .and_then(|provider| provider["id"].as_str())
        .unwrap_or_else(|| panic!("no provider {name:?} in {view}"))
        .to_owned()
}

#[test]
fn no_api_key_ever_reaches_the_logs() {
    // Every way a key comes in (the environment, a body refused, saved, replaced, used to list
    // models and to test), at DEBUG: neither the console nor api.log ever shows it.
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    let unreachable = format!("http://127.0.0.1:{}/v1", free_port());
    let provider = FakeProvider::start();
    provider.release();
    setup
        .set("VT_LOG_LEVEL", "DEBUG")
        .set("VT_LLM_API_KEY", ENVIRONMENT_KEY)
        .set("VT_LLM_BASE_URL", provider.base_url.clone());
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let address = api.address;

    let refused = api.post_json(
        "/v1/llm/providers",
        &json!({"name": "Mine", "kind": "nope", "base_url": unreachable, "api_key": SAVED_KEY}),
    );
    assert_eq!(refused.status, 422, "{}", refused.text());
    let saved = api.post_json(
        "/v1/llm/providers",
        &json!({"name": "Mine", "kind": "openai_compatible", "base_url": unreachable, "api_key": SAVED_KEY}),
    );
    assert_eq!(saved.status, 200, "{}", saved.text());
    let id = provider_id(&saved.json(), "Mine");
    let tested = api.post_json("/v1/llm/test", &json!({"provider_id": id, "model": "m"}));
    assert_eq!(tested.status, 200, "{}", tested.text());
    let environment = api.post_json(
        "/v1/llm/test",
        &json!({"provider_id": "environment", "model": "m"}),
    );
    assert_eq!(environment.status, 200, "{}", environment.text());
    let listed = api.post_json(
        "/v1/llm/models",
        &json!({"kind": "openai_compatible", "base_url": unreachable, "api_key": LISTING_KEY}),
    );
    assert!(listed.status >= 400, "{}", listed.text());
    let replaced = send_json(
        address,
        "PUT",
        &format!("/v1/llm/providers/{id}"),
        &json!({"name": "Mine", "base_url": unreachable, "api_key": REPLACED_KEY}),
    );
    assert_eq!(replaced.status, 200, "{}", replaced.text());
    let broken = send_raw_json(
        address,
        "POST",
        "/v1/llm/providers",
        format!("{{\"api_key\": \"{BROKEN_BODY_KEY}\"").as_bytes(),
    );
    assert_eq!(broken.status, 422, "{}", broken.text());
    api.close_stdin();
    api.exits_within(APP_EXIT);

    let (console, written) = (api.stderr(), api.api_log());
    assert!(
        written.contains("\"POST /v1/llm/providers HTTP/1.1\" 422"),
        "the requests were logged:\n{written}"
    );
    for key in [
        ENVIRONMENT_KEY,
        SAVED_KEY,
        LISTING_KEY,
        REPLACED_KEY,
        BROKEN_BODY_KEY,
    ] {
        for (name, text) in [("the console", &console), ("api.log", &written)] {
            let lines: Vec<&str> = text.lines().filter(|line| line.contains(key)).collect();
            assert!(lines.is_empty(), "{name} shows a key: {lines:#?}");
        }
    }
    // Local mode: the environment's provider is the router, whose key (new for each start, used
    // by the environment's test above) never shows either. Compared through its fingerprint:
    // nothing here holds or prints it.
    let engines = setup.engines();
    assert!(engines.router_key_known(), "the router never ran");
    for (name, text) in [("the console", &console), ("api.log", &written)] {
        assert!(
            !engines.holds_the_router_key(text.as_bytes()),
            "{name} shows the router's key"
        );
    }
}

// ---------------------------------------------------------------- more of the console and the file

/// The child's part in `the_console_line_is_uvicorns_for_every_level`: one event per level, to
/// the console only.
fn log_every_level_to_the_console() -> ! {
    let (dispatch, guard) = logs::build(None, LogLevel::Debug).expect("the logging is built");
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::trace!(target: "vt_api::levels", "a trace");
        tracing::debug!(target: "vt_api::levels", "a debug");
        tracing::info!(target: "vt_api::levels", "an info");
        tracing::warn!(target: "vt_api::levels", "a warning");
        tracing::error!(target: "vt_api::levels", "an error");
    });
    drop(guard);
    std::process::exit(0)
}

#[test]
fn the_console_line_is_uvicorns_for_every_level() {
    // uvicorn's default formatter: `LEVEL:` padded to 9 characters, a space, the message.
    if child_role().is_some() {
        log_every_level_to_the_console();
    }
    let folder = TempDir::new().expect("a temporary folder");
    let console = folder.path().join("console.txt");
    let mut command = rerun(
        "the_console_line_is_uvicorns_for_every_level",
        "console",
        &folder.path().join("record.txt"),
    );
    command.stderr(fs::File::create(&console).expect("the console file"));
    let mut child = KillOnDrop(command.spawn().expect("the child starts"));

    let status = wait_child(&mut child.0, Duration::from_secs(10));

    assert_eq!(status.and_then(|status| status.code()), Some(0));
    let printed = read_log(&console);
    let lines: Vec<&str> = printed
        .lines()
        .filter(|line| {
            ["a trace", "a debug", "an info", "a warning", "an error"]
                .iter()
                .any(|message| line.ends_with(message))
        })
        .collect();
    assert_eq!(
        lines,
        [
            "DEBUG:    a debug",
            "INFO:     an info",
            "WARNING:  a warning",
            "ERROR:    an error",
        ],
        "{printed}"
    );
}

/// Gives a folder its permissions back when dropped (the temporary folder must be removable).
#[cfg(unix)]
struct Writable(std::path::PathBuf);

#[cfg(unix)]
impl Drop for Writable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[cfg(unix)]
#[test]
fn a_rotation_that_cannot_rename_keeps_writing() {
    // A log folder that became read-only: the files cannot be renamed. Python lost every record
    // from then on (each one tried the rotation and failed); here the lines go on into the file,
    // and the rotation happens once the folder can be written again.
    use std::os::unix::fs::PermissionsExt as _;
    let folder = TempDir::new().expect("a temporary folder");
    let log_dir = folder.path().join("logs");
    let path = log_dir.join("api.log");
    let mut file = RotatingFile::open(&path, 20, 3).expect("the file opens");
    write_lines(&mut file, &["0123456789\n"]);
    let restore = Writable(log_dir.clone());
    fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o555)).expect("read-only");
    if fs::write(log_dir.join("probe"), "").is_ok() {
        eprintln!("skipped: the folder stays writable (running as root?)");
        return;
    }

    write_lines(&mut file, &["abcdefghij\n", "klmnopqrst\n"]);

    assert_eq!(
        text_of(&path).as_deref(),
        Some("0123456789\nabcdefghij\nklmnopqrst\n")
    );
    assert!(!log_dir.join("api.log.1").exists());
    drop(restore);
    write_lines(&mut file, &["uvwxyz\n"]);
    drop(file);
    assert_eq!(
        text_of(&log_dir.join("api.log.1")).as_deref(),
        Some("0123456789\nabcdefghij\nklmnopqrst\n")
    );
    assert_eq!(text_of(&path).as_deref(), Some("uvwxyz\n"));
}
