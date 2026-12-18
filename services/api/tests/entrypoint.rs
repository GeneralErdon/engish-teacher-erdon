//! The entry point: the `vt-api` binary (`src/main.rs`) and the server it runs (`vt_api::server`),
//! translated from `tests/unit/test_entrypoint.py` and `tests/unit/test_openapi.py`.
//!
//! Python replaced uvicorn with a fake and read the config it was given; here the real binary runs
//! with the settings in its environment, and what it does is checked from outside: where it serves,
//! where it logs, when it stops. `test_local_mode_forces_the_exit_if_the_graceful_one_hangs` is
//! `lifeline_process::a_shutdown_that_hangs_is_forced_out`.
//!
//! The server's own tests (`start_and_shutdown_in_process` and after) are the entry point an
//! embedding app calls in-process, with no binary.

mod process_support;

use std::fs;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use process_support::fake_engine::Engine;
use process_support::{
    APP_EXIT, ApiSetup, FakeProvider, Reply, SHUTTING_DOWN, STARTUP, finished, get, read_reply,
    request, send_json, settings_in, wait_for, wal_of,
};
use serde_json::json;
use tempfile::TempDir;
use url::Url;
use vt_api::config::Settings;
use vt_api::container::StartError;
use vt_api::http::openapi::DOCUMENT;
use vt_api::lifeline::FORCE_EXIT_AFTER;
use vt_api::server::{self, GRACEFUL_SHUTDOWN, RunningApi};

/// How long a conversation open when the app closes gives its corrections, before it writes its
/// note (Python's `CLOSE_GRACE_S`; the realtime session is not in Rust yet).
const SESSION_CLOSE: Duration = Duration::from_secs(10);
/// Room, after the session's close grace, to write the note before the server gives up.
const NOTE_SAVE: Duration = Duration::from_secs(1);
/// The container's close after the connections: the engines (terminated) and the database.
const CONTAINER_CLOSE: Duration = Duration::from_secs(2);

/// Every `api.log` under `folder`.
fn api_logs_under(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(folder) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(api_logs_under(&path));
        } else if path.file_name().is_some_and(|name| name == "api.log") {
            found.push(path.display().to_string());
        }
    }
    found
}

#[test]
fn serves_with_the_settings() {
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.set("VT_LOG_LEVEL", "DEBUG").unset("VT_LOG_DIR");
    let mut api = setup.spawn(Stdio::piped());

    api.wait_until_up(); // on VT_HOST:VT_PORT

    let reply = api.get("/healthz");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("server"), None, "no server header");
    assert!(reply.header("date").is_some(), "uvicorn's date header");
    api.close_stdin();
    let status = api.exits_within(APP_EXIT);
    assert!(status.success(), "{status}:\n{}", api.report());
    // Without a log folder, the console only.
    assert_eq!(api_logs_under(folder.path()), Vec::<String>::new());
    assert!(
        api.stderr().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
}

#[test]
fn the_graceful_shutdown_outlasts_the_session_close_within_the_app_wait() {
    // A conversation open when the app closes gives its corrections up to the session's close
    // grace, then writes its note. The server gives up on what still runs after
    // `GRACEFUL_SHUTDOWN` and closes the container: giving up first, it would leave the note's
    // save racing the database's close. After that, the close must end before the app's 15 s.
    assert_eq!(GRACEFUL_SHUTDOWN, Duration::from_secs(12));
    assert!(GRACEFUL_SHUTDOWN >= SESSION_CLOSE + NOTE_SAVE);
    assert!(GRACEFUL_SHUTDOWN + CONTAINER_CLOSE <= APP_EXIT);
}

#[test]
fn the_forced_exit_comes_after_the_graceful_shutdown() {
    // Forcing the exit before the graceful shutdown and the container's close could end would
    // lose the open conversation's note, and leave the engines to their death signal.
    assert!(FORCE_EXIT_AFTER >= GRACEFUL_SHUTDOWN + CONTAINER_CLOSE);
}

#[test]
fn main_logs_to_the_log_dir() {
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.set("VT_LOG_LEVEL", "WARNING"); // VT_LOG_DIR: `logs`, missing until the api makes it
    assert!(!setup.log_dir.exists());
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    api.get("/healthz");
    api.close_stdin();
    let status = api.exits_within(APP_EXIT);

    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(setup.api_log_path().exists(), "{}", api.report());
    // WARNING: neither the INFO lines (startup, access) nor the DEBUG ones, in the file or on
    // the console.
    let written = setup.api_log();
    for line in written.lines() {
        assert!(
            !line.contains(" INFO ") && !line.contains(" DEBUG "),
            "{line}"
        );
    }
    for line in api.stderr().lines() {
        assert!(
            !line.starts_with("INFO:") && !line.starts_with("DEBUG:"),
            "{line}"
        );
    }
}

#[test]
fn main_wires_the_lifeline_only_in_local_mode() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();

    // Whatever the app writes is not an end.
    api.write_stdin(b"anything\n");
    thread::sleep(Duration::from_millis(300));
    assert!(api.running(), "{}", api.report());
    assert_eq!(api.get("/healthz").status, 200);

    api.close_stdin(); // a graceful exit, as Ctrl-C asks for one
    let status = api.exits_within(APP_EXIT);

    assert!(status.success(), "{status}:\n{}", api.report());
    let written = api.api_log();
    assert!(written.contains(SHUTTING_DOWN), "{}", api.report());
    assert!(written.contains(&finished(api.pid())), "{}", api.report());
}

#[cfg(unix)]
#[test]
fn docker_mode_starts_no_lifeline() {
    // Docker runs the api with no stdin to speak of (closed or `/dev/null`): it must not stop.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();

    api.close_stdin();
    thread::sleep(Duration::from_secs(1));

    assert!(api.running(), "{}", api.report());
    assert_eq!(api.get("/healthz").status, 200);
    api.signal("TERM"); // `docker stop`
    let status = api.exits_within(APP_EXIT);
    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(
        api.api_log().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_the_api_gracefully() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);
    let mut api = setup.spawn(Stdio::null());
    api.wait_until_up();

    api.signal("INT");
    let status = api.exits_within(APP_EXIT);

    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(
        api.api_log().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
}

#[test]
fn main_fails_before_serving_on_a_bad_setting() {
    // A broken install (no engines folder) stops the api at once, with the setting named: nothing
    // opened, nothing written.
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    let missing = folder.path().join("missing");
    setup.set("VT_LOCAL_ENGINES_DIR", missing.display().to_string());

    let run = setup.run(&[]);

    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(
        run.stderr
            .lines()
            .any(|line| line == "VT_LOCAL_ENGINES_DIR: Path does not point to a directory"),
        "{}",
        run.stderr
    );
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    assert!(!setup.database().exists());
    assert!(!setup.key_file().exists());
    assert!(!setup.log_dir.exists());
}

#[test]
fn local_mode_without_a_models_folder_refuses_to_start() {
    // `container.py`'s `_local`: local mode keeps its models, its `run/` and its logs in the
    // app's data folder, `VT_SPEECH_MODELS_DIR`'s parent. Without it the api does not start,
    // and says why; it opens nothing first.
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.unset("VT_SPEECH_MODELS_DIR");
    let mut api = setup.spawn(Stdio::piped()); // the app holds the lifeline meanwhile

    let status = api.exits_within(STARTUP);

    let errors = api.stderr();
    assert_eq!(status.code(), Some(1), "{status}:\n{}", api.report());
    assert!(
        errors.contains(
            "Local mode (VT_LOCAL_ENGINES_DIR) needs VT_SPEECH_MODELS_DIR, the app's models folder."
        ),
        "{}",
        api.report()
    );
    assert!(!errors.contains("panicked"), "{errors}");
    assert!(!setup.database().exists(), "the database was opened");
    assert!(!setup.key_file().exists(), "the key file was written");
    assert!(
        setup.engines().pids(Engine::Router).is_empty(),
        "an engine was started"
    );
}

#[test]
fn main_names_every_bad_setting() {
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), false);
    setup.set("VT_PORT", "abc").set("VT_LOG_LEVEL", "LOUD");
    let Err(expected) = Settings::from_sources(setup.env(), None) else {
        panic!("the settings are bad");
    };
    assert_eq!(expected.problems.len(), 2);

    let run = setup.run(&[]);

    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    for problem in &expected.problems {
        let line = format!("{}: {}", problem.variable, problem.message);
        assert!(
            run.stderr.lines().any(|printed| printed == line),
            "no {line:?} in:\n{}",
            run.stderr
        );
    }
    assert!(!setup.database().exists());
}

#[test]
fn a_port_taken_stops_the_start() {
    let folder = TempDir::new().expect("a temporary folder");
    let taken = TcpListener::bind("127.0.0.1:0").expect("a port to take");
    let port = taken.local_addr().expect("its address").port();
    let mut setup = ApiSetup::new(folder.path(), false);
    setup.set("VT_PORT", port.to_string());

    let run = setup.run(&[]);

    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(
        run.stderr
            .contains(&format!("cannot serve on 127.0.0.1:{port}")),
        "{}",
        run.stderr
    );
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    // The database it opened first was closed again.
    assert!(!wal_of(&setup.database()).exists());
    drop(taken);
}

// ---------------------------------------------------------------- `vt-api openapi`, `generate-key`

#[test]
fn writes_to_stdout() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);

    let run = setup.run(&["openapi"]);

    assert!(run.status.success(), "{}", run.stderr);
    assert!(
        run.stdout == DOCUMENT.as_bytes(),
        "not apps/desktop/openapi.json byte for byte"
    );
}

#[test]
fn writes_to_a_file() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);
    let path = folder.path().join("openapi.json");

    let run = setup.run(&["openapi", &path.display().to_string()]);

    assert!(run.status.success(), "{}", run.stderr);
    let written = fs::read(&path).expect("the document was written");
    assert!(
        written == DOCUMENT.as_bytes(),
        "not apps/desktop/openapi.json byte for byte"
    );
    assert_eq!(run.stdout, b"", "nothing on stdout");
    // A document, not a server: nothing opened.
    assert!(!setup.database().exists());
    assert!(!setup.key_file().exists());
}

#[test]
fn generate_key_prints_a_new_key() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);

    let first = setup.run(&["generate-key"]);
    let second = setup.run(&["generate-key"]);

    assert!(first.status.success(), "{}", first.stderr);
    assert!(second.status.success(), "{}", second.stderr);
    assert_ne!(first.stdout, second.stdout, "a new key each time");
    let printed = String::from_utf8(first.stdout).expect("text");
    assert_eq!(printed.len(), 45, "{printed:?}"); // 44 characters and a newline
    let key = printed.strip_suffix('\n').expect("a line");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(key)
        .expect("standard base64");
    assert_eq!(bytes.len(), 32);
    assert!(!setup.key_file().exists(), "printed, not stored");
}

// ---------------------------------------------------------------- the server in-process

async fn start_api(settings: Settings) -> RunningApi {
    match server::start(settings).await {
        Ok(api) => api,
        Err(error) => panic!("the api does not start: {error}"),
    }
}

async fn get_async(address: SocketAddr, path: &str) -> Reply {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("the request's thread")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_and_shutdown_in_process() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path()); // port 0: the system picks one
    let wal = wal_of(&folder.path().join("voice-tutor.db"));

    let api = start_api(settings.clone()).await;
    let address = api.local_addr();

    assert_eq!(address.ip(), IpAddr::from([127, 0, 0, 1]));
    assert_ne!(address.port(), 0);
    assert_eq!(get_async(address, "/healthz").await.status, 200);
    assert!(wal.exists(), "the database is open while serving");

    api.shutdown().await.expect("a clean shutdown");

    assert!(!wal.exists(), "the database was closed");
    assert!(
        TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err(),
        "still serving after the shutdown"
    );
    // The same file opens again.
    let again = start_api(settings).await;
    assert_eq!(get_async(again.local_addr(), "/healthz").await.status, 200);
    again.shutdown().await.expect("a clean shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_refuses_a_taken_port() {
    let folder = TempDir::new().expect("a temporary folder");
    let taken = TcpListener::bind("127.0.0.1:0").expect("a port to take");
    let port = taken.local_addr().expect("its address").port();
    let settings = Settings {
        port,
        ..settings_in(folder.path())
    };

    match server::start(settings).await {
        Ok(api) => {
            let _ = api.shutdown().await;
            panic!("it served on a taken port");
        }
        Err(StartError::Bind { address, error }) => {
            assert_eq!(address, format!("127.0.0.1:{port}"));
            assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        }
        Err(other) => panic!("not a bind error: {other}"),
    }
    assert!(
        !wal_of(&folder.path().join("voice-tutor.db")).exists(),
        "what it opened is closed again"
    );
    drop(taken);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_fails_on_a_bad_key_file() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    fs::write(&settings.secret_key_file, "not a key\n").expect("a broken key file");

    match server::start(settings.clone()).await {
        Ok(api) => {
            let _ = api.shutdown().await;
            panic!("it started with a broken key file");
        }
        Err(error @ StartError::Key(_)) => {
            let message = error.to_string();
            assert!(
                message.contains(&settings.secret_key_file.display().to_string()),
                "{message}"
            );
        }
        Err(other) => panic!("not a key error: {other}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_lets_the_open_requests_finish() {
    // A request open when the shutdown begins gets its whole answer; a new connection is not
    // taken meanwhile.
    let folder = TempDir::new().expect("a temporary folder");
    let provider = Arc::new(FakeProvider::start());
    let settings = Settings {
        llm_base_url: Url::parse(&provider.base_url).expect("the fake provider's URL"),
        ..settings_in(folder.path())
    };
    let api = start_api(settings).await;
    let address = api.local_addr();
    let open = tokio::task::spawn_blocking(move || {
        send_json(
            address,
            "POST",
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": "m"}),
        )
    });
    let waiting = Arc::clone(&provider);
    let arrived =
        tokio::task::spawn_blocking(move || waiting.wait_for_requests(1, Duration::from_secs(10)))
            .await
            .expect("the provider's thread");
    assert!(arrived, "the request never reached the provider");

    let shutting_down = tokio::spawn(api.shutdown());
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        !shutting_down.is_finished(),
        "the shutdown did not wait for the open request"
    );
    let refused = tokio::task::spawn_blocking(move || {
        request(
            address,
            "GET",
            "/healthz",
            &[],
            None,
            Duration::from_secs(2),
        )
    })
    .await
    .expect("the new request's thread");
    assert!(
        refused.is_err(),
        "a new request was answered during the shutdown"
    );
    provider.release();
    let reply = open.await.expect("the open request's thread");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["ok"], true, "{}", reply.text());
    assert_eq!(reply.json()["reply"], FakeProvider::REPLY);
    shutting_down
        .await
        .expect("the shutdown's task")
        .expect("a clean shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_does_not_return_while_serving() {
    let folder = TempDir::new().expect("a temporary folder");
    let api = start_api(settings_in(folder.path())).await;

    let waited = tokio::time::timeout(Duration::from_millis(500), api.wait()).await;

    assert!(waited.is_err(), "wait returned while the api served");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_running_api_stops_it_at_once() {
    // An embedding app that drops the api without `shutdown()`: no graceful wait, but it stops
    // serving and closes the database, rather than serve on with nothing behind it.
    let folder = TempDir::new().expect("a temporary folder");
    let wal = wal_of(&folder.path().join("voice-tutor.db"));
    let api = start_api(settings_in(folder.path())).await;
    let address = api.local_addr();
    assert_eq!(get_async(address, "/healthz").await.status, 200);
    assert!(wal.exists(), "the database is open while serving");

    drop(api);

    let stopped = tokio::task::spawn_blocking(move || {
        wait_for(Duration::from_secs(1), || {
            TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err()
                && !wal.exists()
        })
    })
    .await
    .expect("the check's thread");
    assert!(
        stopped,
        "still taking connections, or the database still open, 1 s after the drop"
    );
}

// ---------------------------------------------------------------- more of `main`

#[test]
fn bad_arguments_print_the_usage_and_exit_2() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);

    for arguments in [
        &["nonsense"][..],
        &["openapi", "a.json", "b.json"],
        &["generate-key", "extra"],
    ] {
        let run = setup.run(arguments);

        assert_eq!(run.status.code(), Some(2), "{arguments:?}: {}", run.stderr);
        assert!(
            run.stderr.starts_with("usage: vt-api"),
            "{arguments:?}: {}",
            run.stderr
        );
        assert_eq!(run.stdout, b"", "{arguments:?}");
    }
    assert!(!setup.database().exists(), "nothing served");
}

#[test]
fn openapi_to_a_path_it_cannot_write_exits_1() {
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);
    let path = folder.path().join("missing").join("openapi.json");

    let run = setup.run(&["openapi", &path.display().to_string()]);

    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(run.stderr.starts_with("vt-api: "), "{}", run.stderr);
    assert!(!path.exists());
}

#[test]
fn main_fails_when_it_cannot_log() {
    // `VT_LOG_DIR` names a file: no log folder can be made there. The api stops before it opens
    // anything (Python's `mkdir` raised at the same point).
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), false);
    let not_a_folder = folder.path().join("a-file");
    fs::write(&not_a_folder, "").expect("a file");
    setup.set("VT_LOG_DIR", not_a_folder.display().to_string());

    let run = setup.run(&[]);

    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(run.stderr.contains("cannot log"), "{}", run.stderr);
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    assert!(!setup.database().exists());
}

#[test]
fn main_reads_the_env_file_in_its_working_folder() {
    // `vt-api` is configured by the variables and `./.env`, as `Settings()` was.
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.unset("VT_PORT");
    fs::write(setup.cwd.join(".env"), format!("VT_PORT={}\n", setup.port)).expect("a .env");
    let mut api = setup.spawn(Stdio::piped());

    api.wait_until_up(); // on the port the file names

    api.close_stdin();
    let status = api.exits_within(APP_EXIT);
    assert!(status.success(), "{status}:\n{}", api.report());
}

#[cfg(unix)]
#[test]
fn local_mode_also_stops_on_sigterm() {
    // uvicorn's signal handlers worked in every mode: a SIGTERM while the app still holds the
    // lifeline is a graceful shutdown too.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped()); // held open throughout
    api.wait_until_up();

    api.signal("TERM");
    let status = api.exits_within(APP_EXIT);

    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(
        api.api_log().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
}

#[cfg(unix)]
#[test]
fn a_second_ctrl_c_stops_waiting_for_the_open_requests() {
    // uvicorn's "(CTRL+C to force quit)": during the graceful wait, a second Ctrl-C ends the wait
    // at once, for the developer who will not wait 12 s for a request that hangs.
    let folder = TempDir::new().expect("a temporary folder");
    let provider = FakeProvider::start(); // never answers
    let mut setup = ApiSetup::new(folder.path(), false);
    setup.set("VT_LLM_BASE_URL", provider.base_url.clone());
    let mut api = setup.spawn(Stdio::null());
    api.wait_until_up();
    let _open = process_support::test_the_provider_in_the_background(api.address);
    assert!(
        provider.wait_for_requests(1, Duration::from_secs(10)),
        "{}",
        api.report()
    );
    api.signal("INT");
    assert!(
        wait_for(Duration::from_secs(5), || api
            .api_log()
            .contains(SHUTTING_DOWN)),
        "{}",
        api.report()
    );

    api.signal("INT");
    let again = Instant::now();
    let exited = api.wait_exit(Duration::from_secs(3));

    let Some(status) = exited else {
        panic!(
            "the api still waits {:?} after a second Ctrl-C:\n{}",
            again.elapsed(),
            api.report()
        );
    };
    // Not a clean exit, but what the container opened is still closed, and the end is logged.
    assert_eq!(status.code(), Some(1), "{status}:\n{}", api.report());
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
    assert!(
        api.api_log().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_connections_do_not_hold_the_shutdown() {
    // The desktop app's web view keeps its connections open between requests, and may open one
    // it never uses: neither holds the shutdown (uvicorn closed idle connections at once).
    let folder = TempDir::new().expect("a temporary folder");
    let api = start_api(settings_in(folder.path())).await;
    let address = api.local_addr();
    let held = tokio::task::spawn_blocking(move || {
        let unused = TcpStream::connect(address).expect("a connection");
        let mut kept = TcpStream::connect(address).expect("a connection");
        kept.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("a read timeout");
        kept.write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("a request, the connection kept alive");
        let client = kept.local_addr().expect("the client's address");
        let reply =
            read_reply(kept.try_clone().expect("the stream"), client, false).expect("an answer");
        assert_eq!(reply.status, 200);
        (unused, kept)
    })
    .await
    .expect("the client's thread");
    let started = Instant::now();

    let shutdown = tokio::time::timeout(Duration::from_secs(3), api.shutdown()).await;

    assert!(
        matches!(shutdown, Ok(Ok(()))),
        "the shutdown waited on idle connections ({:?})",
        started.elapsed()
    );
    drop(held);
}
