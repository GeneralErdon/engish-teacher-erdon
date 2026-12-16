//! The api as a process in local mode, translated from `tests/integration/test_lifeline_process.py`
//! (anti-goals: "A process outlives the app", "A conversation's note is lost on exit", "Anything on
//! the computer other than the app can use the local api"). The real binary runs with a pipe on
//! its stdin, as the desktop app gives it.
//!
//! What changed:
//! - Python ran its entry point on a stand-in app (`local_api.py`) with a WebSocket conversation
//!   that wrote a "note" after its client left, and a lifespan that recorded its steps. Here, in
//!   `closing_stdin_shuts_the_api_down_gracefully`, the open work a graceful shutdown must let
//!   finish is a `POST /v1/llm/test` waiting on a provider, and the container's close shows as the
//!   database's write-ahead log, which SQLite deletes when the last connection closes; the
//!   conversation is the real one, below.
//! - `a_shutdown_that_hangs_is_forced_out`: Python's stand-in hung its lifespan forever and
//!   shortened the forced exit to 1 s. The binary cannot be patched, and nothing after the
//!   graceful shutdown can be made to hang from outside. A request that never finishes hangs the
//!   graceful shutdown instead: the api must give up on it after 12 s and still end within the
//!   app's 15 s. The 20 s forced exit itself is checked in `lifeline.rs`.
//! - The forced exit's arming (`forced exit armed: 20 s`) cannot be seen from outside.
//! - `closing_stdin_with_a_conversation_open_closes_it_with_1012_and_saves_it` (milestone 2,
//!   Task 13) is Python's conversation of `test_closing_stdin_shuts_the_api_down_gracefully`
//!   (lines 123-148) on the real `/ws/session`; since milestone 3 its note is a file in
//!   `VT_NOTES_DIR`.
//!
//! Milestone 3 (Task 20) adds the learning folder at shutdown, through the binary:
//! - `closing_stdin_saves_the_conversation_in_the_saved_folder`: a folder saved in Settings, a
//!   Notes call held at the provider, a conversation open when the app closes. The note is
//!   written in the saved folder (the database still answers), `notes: pending`, and the api
//!   exits 0 within the graceful shutdown's 12 s.
//! - `a_restart_takes_up_the_note_left_in_the_saved_folder`: the next start queues it, and its
//!   Notes call reaches the provider.
//! - `the_worst_shutdown_still_ends_before_the_forced_exit`: a correction held past its grace, a
//!   Notes pass whose writes are held (`progress.md` turned into a FIFO while the model thinks: its
//!   read waits for a writer that never comes) and a speech download running, then `docker
//!   stop`: the api ends on its own within the 20 s the forced exit allows.
//! - `every_delay_of_the_worst_shutdown_at_once_still_ends_before_the_forced_exit` (the fix
//!   pass): the same, with the learning folder's drive hung until the api has no blocking thread
//!   left, so that requests hang past the deadline, the conversation's close is aborted while its
//!   note's save waits, and that save hangs on: every grace the shutdown gives is spent, and
//!   their sum must still end before the forced exit.
//!
//! Milestone 4 (Task 12) runs local mode as the desktop app does: a models folder
//! (`VT_SPEECH_MODELS_DIR`, without which local mode refuses to start) and engines, the router
//! running as `vt-fake-engine` serving in its place (`ApiSetup::new(_, true)`). The environment's
//! provider is then "This computer", the router: a fake provider of these tests is saved as a
//! provider of the learner's (`save_provider`), and a conversation's tasks are given to it
//! (`assign_tasks`). It adds:
//! - `closing_stdin_with_an_engine_running_stops_it`: the router is asked to stop (SIGTERM), is
//!   gone, and the api exits 0 within the forced exit's 20 s;
//! - `a_deaf_router_and_a_conversation_held_still_end_before_the_forced_exit`: a conversation
//!   that spends its whole close grace, then a router that ignores SIGTERM and is killed after
//!   `STOP_GRACE_S`: the api still ends by itself, gracefully, before the forced exit.

mod http_support;
mod learning_support;
mod process_support;
mod support;
mod ws_support;

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use learning_support::FakeLlm;
use process_support::fake_engine::{DIE_WITHIN, Engine, gone_within};
use process_support::{
    APP_EXIT, ApiSetup, CONVERSATION_TASKS, FakeProvider, GRACEFUL_TIMEOUT, KillOnDrop,
    SHUTTING_DOWN, STARTUP, assign_tasks, child_role, finished, free_port, record, request, rerun,
    save_provider, steps, test_a_provider_in_the_background, wait_for, wal_of,
};
use tempfile::TempDir;
use vt_api::lifeline::{FORCE_EXIT_AFTER, watch_stdin};
use vt_api::realtime::session::CLOSE_GRACE;
use vt_api::server::GRACEFUL_SHUTDOWN;
use ws_support::Frame;

#[test]
fn closing_stdin_shuts_the_api_down_gracefully() {
    let folder = TempDir::new().expect("a temporary folder");
    let provider = FakeProvider::start();
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let saved = save_provider(api.address, "Elsewhere", &provider.base_url);
    let open = test_a_provider_in_the_background(api.address, &saved);
    assert!(
        provider.wait_for_requests(1, Duration::from_secs(10)),
        "{}",
        api.report()
    );

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();

    // Shutting down: no new connection is taken, the open request still runs.
    assert!(
        wait_for(Duration::from_secs(5), || api
            .api_log()
            .contains(SHUTTING_DOWN)),
        "{}",
        api.report()
    );
    assert!(
        request(
            api.address,
            "GET",
            "/healthz",
            &[],
            None,
            Duration::from_secs(2)
        )
        .is_err(),
        "a new request was answered during the shutdown"
    );
    thread::sleep(Duration::from_millis(500));
    provider.release();
    let (answer, _) = open.recv_timeout(APP_EXIT).expect("the open request ended");
    let reply = answer.expect("the open request got its answer");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["ok"], true, "{}", reply.text());
    assert_eq!(reply.json()["reply"], FakeProvider::REPLY);
    let Some(status) = api.wait_exit(APP_EXIT.saturating_sub(closed.elapsed())) else {
        panic!(
            "the api still runs {APP_EXIT:?} after its stdin closed:\n{}",
            api.report()
        );
    };

    assert!(status.success(), "{status}:\n{}", api.report());
    // The container closed (its database too), and the process ended by itself.
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
    let written = api.api_log();
    assert!(written.contains(&finished(api.pid())), "{}", api.report());
    assert!(!written.contains(GRACEFUL_TIMEOUT), "{}", api.report());
}

/// The app's part in `a_crash_of_the_app_stops_the_api`: start the api with a pipe on its stdin
/// (its environment is this process's), record its pid, and hold the pipe until killed.
#[cfg(unix)]
fn play_the_app() -> ! {
    let stderr = std::env::var_os("LIFELINE_TEST_API_STDERR").expect("the api's stderr file");
    let mut api = std::process::Command::new(process_support::BINARY)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(fs::File::create(stderr).expect("the api's stderr"))
        .spawn()
        .expect("the api starts");
    record(&format!("api {}", api.id()));
    // Held until this process dies: `Child::wait` would close the pipe first.
    let _lifeline = api.stdin.take();
    let _ = api.wait();
    std::process::exit(0)
}

/// A process this test did not start itself, killed when dropped if it still runs.
#[cfg(unix)]
struct Stray(u32);

#[cfg(unix)]
impl Stray {
    fn alive(&self) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &self.0.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

#[cfg(unix)]
impl Drop for Stray {
    fn drop(&mut self) {
        if self.alive() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .status();
        }
    }
}

#[cfg(unix)]
#[test]
fn a_crash_of_the_app_stops_the_api() {
    // The app is killed: nothing closes the pipe but the system. The api still stops, and
    // gracefully.
    if child_role().is_some() {
        play_the_app();
    }
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let record_file = folder.path().join("record.txt");
    let api_stderr = folder.path().join("api-stderr.txt");
    let mut command = rerun("a_crash_of_the_app_stops_the_api", "app", &record_file);
    process_support::clean_environment(&mut command);
    command
        .envs(setup.env())
        .env("LIFELINE_TEST_API_STDERR", &api_stderr)
        .current_dir(&setup.cwd)
        .stdin(Stdio::null());
    let mut app = KillOnDrop(command.spawn().expect("the app starts"));
    let mut pid = None;
    assert!(
        wait_for(Duration::from_secs(10), || {
            pid = steps(&record_file)
                .iter()
                .find_map(|step| step.strip_prefix("api ")?.parse().ok());
            pid.is_some()
        }),
        "the app never started the api"
    );
    let api = Stray(pid.expect("the api's pid"));
    // The app waits on the api: the app gone means the api is too.
    let mut app_gone = false;
    let up = wait_for(STARTUP, || {
        app_gone = !matches!(app.0.try_wait(), Ok(None));
        app_gone
            || request(
                setup.address(),
                "GET",
                "/healthz",
                &[],
                None,
                Duration::from_secs(1),
            )
            .is_ok_and(|reply| reply.status == 200)
    });
    assert!(
        up && !app_gone,
        "the api did not answer:\n{}",
        fs::read_to_string(&api_stderr).unwrap_or_default()
    );

    app.0.kill().expect("the app is killed");
    let _ = app.0.wait();

    assert!(
        wait_for(APP_EXIT, || setup.api_log().contains(&finished(api.0))),
        "the api did not stop gracefully:\n{}\n{}",
        fs::read_to_string(&api_stderr).unwrap_or_default(),
        setup.api_log()
    );
    assert!(
        wait_for(Duration::from_secs(5), || !api.alive()),
        "the api outlived the app"
    );
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
}

#[test]
fn a_shutdown_that_hangs_is_forced_out() {
    // The app is gone, its 15 s kill with it, and the graceful shutdown hangs on a request that
    // never finishes. The api waits for it for the graceful shutdown's 12 s, not less, then gives
    // up on it, closes the container and exits, within the app's 15 s.
    let folder = TempDir::new().expect("a temporary folder");
    let provider = FakeProvider::start(); // never released
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let saved = save_provider(api.address, "Elsewhere", &provider.base_url);
    let open = test_a_provider_in_the_background(api.address, &saved);
    assert!(
        provider.wait_for_requests(1, Duration::from_secs(10)),
        "{}",
        api.report()
    );

    api.close_stdin(); // the app is gone
    let closed = Instant::now();
    let Some(status) = api.wait_exit(APP_EXIT) else {
        panic!(
            "the api still runs {APP_EXIT:?} after its stdin closed:\n{}",
            api.report()
        );
    };
    let took = closed.elapsed();

    let not_before = GRACEFUL_SHUTDOWN.saturating_sub(Duration::from_millis(500));
    assert!(took >= not_before, "it gave up after {took:?}");
    assert!(status.success(), "{status}:\n{}", api.report());
    let (answer, ended) = open
        .recv_timeout(Duration::from_secs(5))
        .expect("the open request ended with the api");
    // Cancelled, it is answered as uvicorn answered a cancelled task: a bare 500, logged.
    let reply = answer.expect("the cancelled request is answered");
    assert_eq!(reply.status, 500, "{}", reply.text());
    assert!(
        api.api_log().contains(&format!(
            "{} - \"POST /v1/llm/test HTTP/1.1\" 500",
            reply.client
        )),
        "{}",
        api.report()
    );
    assert!(
        ended.duration_since(closed) >= not_before,
        "the open request was cut before the graceful shutdown's end"
    );
    let written = api.api_log();
    assert!(
        written
            .lines()
            .any(|line| line.contains(" ERROR ") && line.contains(GRACEFUL_TIMEOUT)),
        "{}",
        api.report()
    );
    assert!(written.contains(&finished(api.pid())), "{}", api.report());
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
}

#[test]
fn a_stdin_closed_during_startup_still_shuts_down_gracefully() {
    // The app closed (or crashed) while the api was starting: the api does not run on, and what
    // it opened is still closed.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::null());

    let status = api.exits_within(STARTUP);

    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(setup.database().exists(), "the api started");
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

#[cfg(unix)]
#[test]
fn docker_mode_runs_on_without_a_stdin() {
    // In Docker the api's stdin is `/dev/null` (no `-i`): it must keep serving.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), false);
    let mut api = setup.spawn(Stdio::null());
    api.wait_until_up();

    thread::sleep(Duration::from_secs(1));

    assert!(api.running(), "{}", api.report());
    let other_name = request(
        api.address,
        "GET",
        "/healthz",
        &[("Host", "voice-tutor.lan")],
        None,
        Duration::from_secs(5),
    )
    .expect("an answer");
    assert_eq!(other_name.status, 200);
    api.signal("TERM"); // `docker stop`
    let status = api.exits_within(APP_EXIT);
    // Gracefully: the shutdown's lines, the database closed.
    assert!(status.success(), "{status}:\n{}", api.report());
    let written = api.api_log();
    assert!(written.contains(SHUTTING_DOWN), "{}", api.report());
    assert!(written.contains(&finished(api.pid())), "{}", api.report());
    assert!(
        !wal_of(&setup.database()).exists(),
        "the database was closed"
    );
}

// ---------------------------------------------------------------- a conversation open at shutdown

/// In the corrections task's system prompt, never in the reply's.
const CORRECTION_MARKER: &str = "corrections as JSON";

/// An OpenAI-compatible chat server that streams a reply at once ("Nice! What did you do?") and
/// holds every correction (a request whose prompt asks for corrections as JSON) until the api
/// lets go of it.
struct CorrectionsHeld {
    /// `http://127.0.0.1:<port>/v1`.
    base_url: String,
    held: Arc<(Mutex<usize>, Condvar)>,
}

impl CorrectionsHeld {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the fake provider");
        let address = listener.local_addr().expect("the fake provider's address");
        let held = Arc::new((Mutex::new(0), Condvar::new()));
        let counted = Arc::clone(&held);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let counted = Arc::clone(&counted);
                thread::spawn(move || answer_or_hold(stream, &counted));
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            held,
        }
    }

    /// Whether `count` corrections are held within `within`.
    fn holds(&self, count: usize, within: Duration) -> bool {
        let (held, changed) = &*self.held;
        let guard = held.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = changed
            .wait_timeout_while(guard, within, |seen| *seen < count)
            .unwrap_or_else(PoisonError::into_inner);
        *guard >= count
    }
}

fn answer_or_hold(stream: TcpStream, held: &(Mutex<usize>, Condvar)) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    if String::from_utf8_lossy(&body).contains(CORRECTION_MARKER) {
        {
            let (count, changed) = held;
            *count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            changed.notify_all();
        }
        // Held until the api drops the request.
        let mut rest = [0_u8; 64];
        while matches!(reader.read(&mut rest), Ok(read) if read > 0) {}
        return;
    }
    let chunk = |text: &str| {
        let delta = serde_json::json!({"choices": [{"index": 0, "delta": {"content": text}}]});
        format!("data: {delta}\n\n")
    };
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}{}data: [DONE]\n\n",
        chunk("Nice"),
        chunk("! What did you do?"),
    );
    let _ = writer.write_all(reply.as_bytes());
    let _ = writer.flush();
}

#[test]
fn closing_stdin_with_a_conversation_open_closes_it_with_1012_and_saves_it() {
    // Review Focus 5 through the binary (test_lifeline_process.py:123-148 with the real socket):
    // a conversation is open, its correction held at the provider, when the desktop app closes.
    // The socket is closed at once with 1012, as uvicorn's shutdown closed it; the conversation's
    // close still gives the correction its grace, then saves the record, before the container
    // closes; and the process exits 0 within the graceful shutdown's 12 s.
    let folder = TempDir::new().expect("a temporary folder");
    let provider = CorrectionsHeld::start();
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.set("VT_LOG_LEVEL", "DEBUG");
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let saved = save_provider(api.address, "Elsewhere", &provider.base_url);
    assign_tasks(api.address, &saved, &CONVERSATION_TASKS);
    let client = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the client's runtime");
    let url = format!("ws://{}/ws/session", api.address);
    let mut socket = client.block_on(async {
        let mut socket = ws_support::open(&url, &[]).await;
        let ready = socket.start().await;
        assert_eq!(ready.tag(), "session.ready", "{ready:?}");
        socket.text_turn("I have went to the beach").await;
        socket
    });
    assert!(
        provider.holds(1, Duration::from_secs(10)),
        "the correction never reached the provider:\n{}",
        api.report()
    );

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();
    let close = client.block_on(socket.closing());
    let close_came = closed.elapsed();
    // The client answers the close, as the app's would.
    let _ = client.block_on(socket.try_next(Duration::from_millis(200)));
    let status = api.wait_exit(GRACEFUL_SHUTDOWN.saturating_sub(closed.elapsed()));
    let took = closed.elapsed();

    assert_eq!(
        close,
        Frame::Close(Some(1012), String::new()),
        "{}",
        api.report()
    );
    assert!(
        close_came < Duration::from_secs(5),
        "the 1012 came after {close_came:?}"
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {GRACEFUL_SHUTDOWN:?} after its stdin closed:\n{}",
            api.report()
        );
    };
    assert!(status.success(), "{status}:\n{}", api.report());
    assert!(
        took >= CLOSE_GRACE.saturating_sub(Duration::from_millis(500)),
        "the correction did not get its grace: the api exited after {took:?}"
    );
    let written = api.api_log();
    let notes = learning_support::notes(&folder.path().join("notes"));
    let [(meta, body)] = &notes[..] else {
        panic!("one note in VT_NOTES_DIR:\n{}", api.report());
    };
    assert_eq!(meta["notes"], "pending", "{}", api.report());
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    assert!(written.contains(SHUTTING_DOWN), "{}", api.report());
    assert!(written.contains(&finished(api.pid())), "{}", api.report());
    assert!(!written.contains(GRACEFUL_TIMEOUT), "{}", api.report());
}

#[test]
fn local_mode_refuses_other_hosts_over_the_network() {
    // Through the real server: a page whose name was rebound to 127.0.0.1 reaches the api's port,
    // but sends its own name.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let rebound = format!("evil.example:{}", setup.port);
    let ask = |path: &str, headers: &[(&str, &str)]| {
        request(
            api.address,
            "GET",
            path,
            headers,
            None,
            Duration::from_secs(5),
        )
        .expect("an answer")
    };

    let refused = ask("/healthz", &[("Host", &rebound)]);
    assert_eq!(refused.status, 400);
    assert_eq!(refused.text(), "Invalid host header");
    assert_eq!(ask("/healthz", &[]).status, 200);
    // A WebSocket handshake is refused the same way, before any route.
    let handshake = ask(
        "/test/conversation",
        &[
            ("Host", &rebound),
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "AAAAAAAAAAAAAAAAAAAAAA=="),
            ("Sec-WebSocket-Version", "13"),
        ],
    );
    assert_eq!(handshake.status, 400);

    api.close_stdin();
    let status = api.exits_within(APP_EXIT);
    assert!(status.success(), "{status}:\n{}", api.report());
}

// ---------------------------------------------------------------- the engines at shutdown

#[test]
fn closing_stdin_with_an_engine_running_stops_it() {
    // Anti-goal "A process outlives the app": the desktop app closes while the router runs. The
    // api asks it to stop (SIGTERM, where there is one), and does not merely leave it to the
    // kill its own end brings; the router is gone, and the api exits 0 within the forced exit's
    // 20 s.
    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let Some(router) = setup.engines().running_pid(Engine::Router) else {
        panic!("the router never ran:\n{}", api.report());
    };

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();
    let status = api.wait_exit(FORCE_EXIT_AFTER);
    let took = closed.elapsed();

    let Some(status) = status else {
        panic!(
            "the api still runs {FORCE_EXIT_AFTER:?} after its stdin closed:\n{}",
            api.report()
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        api.report()
    );
    assert!(
        gone_within(router, DIE_WITHIN),
        "the router outlived the api"
    );
    #[cfg(unix)]
    assert_eq!(
        setup.engines().terminations(Engine::Router).len(),
        1,
        "the router was never asked to stop (no SIGTERM): it was only killed\n{}",
        api.report()
    );
    assert!(
        api.api_log().contains("Application shutdown complete."),
        "{}",
        api.report()
    );
}

#[cfg(unix)]
#[test]
fn a_deaf_router_and_a_conversation_held_still_end_before_the_forced_exit() {
    // The worst the engines add to a shutdown: a conversation whose correction is held for its
    // whole close grace, then a router that ignores SIGTERM. The engines run while the
    // conversation closes; then the router is terminated, and reaped once killed. Task 12 killed
    // it after `STOP_GRACE_S` (10 + 5 s, past the desktop's 15 s); since milestone 5 (Task 2) the
    // lifeline's shutdown has one deadline, 13 s after stdin's close (`LIFELINE_SHUTDOWN` less
    // the runtime's close), and the router is killed at it, its grace cut short. The api ends by
    // itself, gracefully, within the desktop app's 15 s, before its kill (and the forced exit).
    use vt_api::lifeline::LIFELINE_SHUTDOWN;
    use vt_api::server::RUNTIME_CLOSE;
    use vt_api::services::engines::STOP_GRACE_S;

    let folder = TempDir::new().expect("a temporary folder");
    let provider = CorrectionsHeld::start();
    let setup = ApiSetup::new(folder.path(), true);
    setup
        .engines()
        .configure(Engine::Router, &serde_json::json!({"deaf": true}));
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let Some(router) = setup.engines().running_pid(Engine::Router) else {
        panic!("the router never ran:\n{}", api.report());
    };
    let saved = save_provider(api.address, "Elsewhere", &provider.base_url);
    assign_tasks(api.address, &saved, &CONVERSATION_TASKS);
    let (client, mut socket) = open_conversation(api.address);
    assert!(
        provider.holds(1, Duration::from_secs(10)),
        "the correction never reached the provider:\n{}",
        api.report()
    );

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();
    let close = client.block_on(socket.closing());
    let _ = client.block_on(socket.try_next(Duration::from_millis(200)));
    let status = api.wait_exit(APP_EXIT.saturating_sub(closed.elapsed()));
    let took = closed.elapsed();

    assert_eq!(
        close.close_code(),
        Some(1012),
        "{close:?}\n{}",
        api.report()
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {APP_EXIT:?} after its stdin closed (the desktop app kills it \
             then):\n{}",
            api.report()
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        api.report()
    );
    assert!(
        api.api_log().contains("Application shutdown complete."),
        "{}",
        api.report()
    );
    assert!(
        gone_within(router, DIE_WITHIN),
        "the router outlived the api"
    );
    let terminations = setup.engines().terminations(Engine::Router);
    assert_eq!(
        terminations.len(),
        1,
        "the router was never asked to stop (no SIGTERM): it was only killed\n{}",
        api.report()
    );
    // The router's grace was cut at the deadline: the api exits within the lifeline's budget,
    // not 10 + 5 s on (at the desktop app's kill).
    let grace = Duration::from_secs_f64(STOP_GRACE_S);
    let deadline = LIFELINE_SHUTDOWN.saturating_sub(RUNTIME_CLOSE);
    assert!(CLOSE_GRACE + grace > deadline);
    assert!(
        took <= LIFELINE_SHUTDOWN + Duration::from_millis(500),
        "the api exited after {took:?}, its budget {LIFELINE_SHUTDOWN:?}: the router got its whole \
         grace ({grace:?}) past the deadline ({deadline:?})\n{}",
        api.report()
    );
    // Not vacuous: the conversation spent its grace, then the router got until the deadline.
    assert!(
        took >= deadline.saturating_sub(Duration::from_millis(500)),
        "the api exited after {took:?}: the router was not given until the deadline ({deadline:?})"
    );
    let notes = learning_support::notes(&folder.path().join("notes"));
    assert_eq!(notes.len(), 1, "the conversation's note:\n{}", api.report());
}

// ---------------------------------------------------------------- an exit with stdin still open

/// The status the child below exits with. Not 3: on Windows an abort exits with 3.
const OWN_STATUS: i32 = 5;

/// The lifeline armed as the api arms it, over the stdin the test holds open. Once its watcher
/// waits in its read, the process exits by itself, as the api does when its start fails. It never
/// asks its watcher to stop.
fn exit_while_the_watcher_waits() -> ! {
    let _watcher = watch_stdin(None, || record("ended"));
    thread::sleep(Duration::from_millis(300));
    record("waiting");
    std::process::exit(OWN_STATUS)
}

#[test]
fn exiting_while_the_lifeline_waits_is_a_clean_exit() {
    // The maintainer's AppImage: the api exits for a reason of its own while the app still holds
    // its stdin. Its watcher, waiting in its read, must not turn that exit into an abort or a hang.
    if child_role().is_some() {
        exit_while_the_watcher_waits();
    }
    let folder = TempDir::new().expect("a temporary folder");
    let record_file = folder.path().join("record.txt");
    let mut child = KillOnDrop(
        rerun(
            "exiting_while_the_lifeline_waits_is_a_clean_exit",
            "exit",
            &record_file,
        )
        .stdin(Stdio::piped()) // held open until the child is gone
        .spawn()
        .expect("the child starts"),
    );

    let mut status = None;
    let exited = wait_for(APP_EXIT, || {
        status = child.0.try_wait().expect("the child's status");
        status.is_some()
    });

    assert!(exited, "the child still runs {APP_EXIT:?} on");
    // Its own status, never a signal; it exited while the watcher waited, and an open stdin was
    // never taken for its end.
    assert_eq!(status.and_then(|status| status.code()), Some(OWN_STATUS));
    assert_eq!(steps(&record_file), ["waiting"]);
}

#[test]
fn a_failed_startup_exits_by_itself_while_the_app_holds_stdin() {
    // The real binary in local mode, as the maintainer's AppImage ran it: the start fails (here,
    // a broken key file) while the app still holds the api's stdin, waiting for it to answer. The
    // api exits by itself, with a status the app can read, and no abort.
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.unset("VT_LOG_DIR"); // the console, as the app's console log has it
    fs::write(setup.key_file(), "not a key\n").expect("a broken key file");
    let mut api = setup.spawn(Stdio::piped()); // held open until the api is gone

    let status = api.exits_within(STARTUP);

    let errors = api.stderr();
    assert_eq!(status.code(), Some(1), "{status}:\n{errors}"); // never a signal
    assert!(
        errors.contains(&setup.key_file().display().to_string())
            && errors.contains("must be 32 random bytes in base64"),
        "the failure meant:\n{errors}"
    );
    assert!(!errors.contains("panicked"), "{errors}");
}

// ---------------------------------------------------------------- the learning folder at shutdown

/// A fake provider for the conversation's tasks: the reply streams at once, the correction is
/// answered (or held, with `hold_corrections`), and the Notes pass is `notes`.
fn learning_provider(notes: learning_support::Reply, hold_corrections: bool) -> FakeLlm {
    FakeLlm::start(move |system| {
        if system.starts_with(learning_support::notes_prompt()) {
            notes.clone()
        } else if system.contains(CORRECTION_MARKER) {
            if hold_corrections {
                learning_support::Reply::Hold
            } else {
                learning_support::Reply::Texts(vec![
                    serde_json::json!({
                        "corrected": "I went to the beach",
                        "items": [{
                            "original": "have went",
                            "suggestion": "went",
                            "kind": "grammar",
                            "explanation": "Pasado simple.",
                        }],
                    })
                    .to_string(),
                ])
            }
        } else {
            learning_support::Reply::Texts(vec!["Nice".to_owned(), "! What did you do?".to_owned()])
        }
    })
}

/// The api's setup with `provider` for every chat task and the speech servers where nothing
/// listens. In local mode both are the engines': there `provider` is saved and given the tasks
/// once the api runs (`save_provider`, `assign_tasks`).
fn learning_setup(dir: &std::path::Path, local: bool, provider: &FakeLlm) -> ApiSetup {
    let refused = format!("http://127.0.0.1:{}/v1", free_port());
    let mut setup = ApiSetup::new(dir, local);
    setup
        .set("VT_LLM_BASE_URL", provider.url.clone())
        .set("VT_STT_BASE_URL", refused.clone())
        .set("VT_TTS_BASE_URL", refused.clone())
        .set("VT_STT_GPU_BASE_URL", refused);
    setup
}

/// A conversation of one typed turn, open: the client's runtime and its socket.
fn open_conversation(
    address: std::net::SocketAddr,
) -> (tokio::runtime::Runtime, ws_support::Socket) {
    let client = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the client's runtime");
    let url = format!("ws://{address}/ws/session");
    let socket = client.block_on(async {
        let mut socket = ws_support::open(&url, &[]).await;
        let ready = socket.start().await;
        assert_eq!(ready.tag(), "session.ready", "{ready:?}");
        socket.text_turn("I have went to the beach").await;
        socket
    });
    (client, socket)
}

/// A folder saved in Settings (`PUT /v1/notebook`), a Notes call held at the provider, a
/// conversation of one turn open when the app closes: its socket is closed with 1012, its note is
/// written in the saved folder, `notes: pending`, `VT_NOTES_DIR` gets nothing, and the api exits
/// 0 within the graceful shutdown's 12 s. Returns the setup, the saved folder and the provider.
fn conversation_in_a_saved_folder(
    dir: &std::path::Path,
) -> (ApiSetup, std::path::PathBuf, FakeLlm) {
    let provider = learning_provider(learning_support::Reply::Hold, false);
    let setup = learning_setup(dir, true, &provider);
    let saved_folder = dir.join("learning");
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    // Local mode: the provider is the learner's (kept for the restart, in the database).
    let provider_id = save_provider(api.address, "Elsewhere", &provider.url);
    assign_tasks(api.address, &provider_id, &CONVERSATION_TASKS);
    let saved = process_support::send_json(
        api.address,
        "PUT",
        "/v1/notebook",
        &serde_json::json!({"folder": saved_folder.display().to_string()}),
    );
    assert_eq!(saved.status, 200, "{}\n{}", saved.text(), api.report());
    let (client, mut socket) = open_conversation(api.address);

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();
    let close = client.block_on(socket.closing());
    let _ = client.block_on(socket.try_next(Duration::from_millis(200)));
    let status = api.wait_exit(GRACEFUL_SHUTDOWN.saturating_sub(closed.elapsed()));

    assert_eq!(
        close.close_code(),
        Some(1012),
        "{close:?}\n{}",
        api.report()
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {GRACEFUL_SHUTDOWN:?} after its stdin closed:\n{}",
            api.report()
        );
    };
    assert!(status.success(), "{status}:\n{}", api.report());
    let notes = learning_support::notes(&saved_folder);
    let [(meta, body)] = &notes[..] else {
        panic!("one note in the saved folder:\n{}", api.report());
    };
    assert_eq!(meta["notes"], "pending", "{}", api.report());
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    assert_eq!(
        learning_support::note_paths(&dir.join("notes")),
        Vec::<std::path::PathBuf>::new(),
        "VT_NOTES_DIR got the note"
    );
    (setup, saved_folder, provider)
}

#[test]
fn closing_stdin_saves_the_conversation_in_the_saved_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    conversation_in_a_saved_folder(folder.path());
}

#[test]
fn a_restart_takes_up_the_note_left_in_the_saved_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let (setup, _saved_folder, provider) = conversation_in_a_saved_folder(folder.path());
    let notes_before = provider.notes_calls();

    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let asked = wait_for(Duration::from_secs(10), || {
        provider.notes_calls() > notes_before
    });
    api.close_stdin();
    let status = api.wait_exit(APP_EXIT);

    assert!(
        asked,
        "the note left pending was never taken up:\n{}",
        api.report()
    );
    assert!(
        status.is_some_and(|status| status.success()),
        "{status:?}:\n{}",
        api.report()
    );
}

/// Python made a relative `VT_NOTES_DIR` absolute with `Path.absolute()`, which reads the
/// working folder: an api whose working folder is gone (deleted under it) did not start
/// (`FileNotFoundError`, "Application startup failed"). It must not start with a learning folder
/// that is still relative, where no note can be written.
#[cfg(unix)]
#[test]
fn a_relative_vt_notes_dir_without_a_working_folder_stops_the_start() {
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), false);
    setup.set("VT_NOTES_DIR", "notes");
    // The shell removes its working folder, then becomes the api, which inherits it.
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg("rmdir \"$PWD\" && exec \"$0\"")
        .arg(process_support::BINARY)
        .current_dir(&setup.cwd);
    process_support::clean_environment(&mut command);
    command.envs(setup.env());

    let mut api = setup.spawn_command(command, Stdio::null());
    let status = api.wait_exit(STARTUP);

    assert!(!setup.cwd.exists(), "the working folder is still there");
    let Some(status) = status else {
        panic!(
            "the api started without a working folder:\n{}",
            api.report()
        );
    };
    assert!(!status.success(), "{status}:\n{}", api.report());
}

/// `mkfifo path`: a file whose open waits for the other end, as a drive that stopped answering.
#[cfg(unix)]
fn fifo(path: &std::path::Path) {
    let made = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "mkfifo {}", path.display());
}

/// The worst shutdown the plan allows (`docker stop`): a conversation whose correction is held
/// past its grace (the sessions' close takes up to the graceful 12 s), a Notes pass whose writes
/// are held (the notebook's close gives them `WRITES_GRACE`), and a speech download that runs
/// until it is stopped (the speech service's close, at the same time). The api ends on its own,
/// before the 20 s the desktop app's forced exit allows.
#[cfg(unix)]
#[test]
fn the_worst_shutdown_still_ends_before_the_forced_exit() {
    use vt_api::lifeline::FORCE_EXIT_AFTER;

    let folder = TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    let provider = learning_provider(
        learning_support::Reply::Later(vec![learning_support::notes_answer()]),
        true,
    );
    let hub = http_support::FakeHub::start();
    let mut setup = learning_setup(dir, false, &provider);
    setup
        .set(
            "VT_SPEECH_MODELS_DIR",
            dir.join("models").display().to_string(),
        )
        .set("HF_ENDPOINT", hub.url.clone());
    let note = learning_support::pending_note(&dir.join("notes"));
    let mut api = setup.spawn(Stdio::null());
    api.wait_until_up();
    // The pending note's Notes pass is with the model.
    assert!(
        provider.holds(1, Duration::from_secs(10)),
        "the Notes pass never asked:\n{}",
        api.report()
    );
    // A conversation, its correction held.
    let (client, mut socket) = open_conversation(api.address);
    assert!(
        provider.holds(2, Duration::from_secs(10)),
        "the correction never reached the provider:\n{}",
        api.report()
    );
    // The model answers; the pass's writes then wait on progress.md.
    fifo(&dir.join("notes").join("progress.md"));
    provider.release();
    assert!(
        wait_for(Duration::from_secs(10), || {
            learning_support::front_matter(&note)["notes"] == "done"
        }),
        "the Notes pass never wrote its note:\n{}",
        api.report()
    );
    // A download that runs until it is stopped.
    let download = process_support::send_json(
        api.address,
        "POST",
        "/v1/speech/models/whispercpp-base-en/download",
        &serde_json::json!({}),
    );
    assert_eq!(
        download.status,
        202,
        "{}\n{}",
        download.text(),
        api.report()
    );

    api.signal("TERM"); // docker stop
    let stopped = Instant::now();
    let close = client.block_on(socket.closing());
    let status = api.wait_exit(FORCE_EXIT_AFTER.saturating_sub(stopped.elapsed()));
    let took = stopped.elapsed();
    let _ = fs::remove_file(dir.join("notes").join("progress.md"));

    assert_eq!(
        close.close_code(),
        Some(1012),
        "{close:?}\n{}",
        api.report()
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {FORCE_EXIT_AFTER:?} after docker stop:\n{}",
            api.report()
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        api.report()
    );
    assert!(took < FORCE_EXIT_AFTER, "{took:?}");
    // Not vacuous: the pass's writes were held to the end (its `state.json` update, with the
    // request the conversation made, never came).
    let state =
        fs::read_to_string(dir.join("notes").join(".tutor").join("state.json")).unwrap_or_default();
    assert!(
        !state.contains(learning_support::REQUESTED),
        "the Notes pass's writes were not held: {state}"
    );
}

/// The note that stands for a drive that stopped answering: a FIFO, whose open waits for a
/// writer that never comes.
#[cfg(unix)]
const HUNG_NOTE: &str = "/v1/library/file?path=hung.md";

/// A `GET` of `target` on a connection of its own, its answer never read: the connection stays
/// open until dropped.
#[cfg(unix)]
fn send_unread(address: std::net::SocketAddr, target: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).expect("a connection to the api");
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .expect("the request is sent");
    stream
}

/// Every disk access of the api waits on the hung drive: reads of [`HUNG_NOTE`], each holding
/// one of the runtime's blocking threads for good, until a request that needs one
/// (`GET /v1/learner`, the database) gets none within 2 s. Then as many again, queued: a thread
/// set free later takes one of them. Returns their connections, kept open: their requests hang
/// until the shutdown cancels them.
#[cfg(unix)]
fn take_every_blocking_thread(address: std::net::SocketAddr) -> Vec<TcpStream> {
    const BATCH: usize = 64;
    const MOST: usize = 4096;
    let mut held = Vec::new();
    while held.len() < MOST {
        held.extend((0..BATCH).map(|_| send_unread(address, HUNG_NOTE)));
        let probe = request(
            address,
            "GET",
            "/v1/learner",
            &[],
            None,
            Duration::from_secs(2),
        );
        if probe.is_err() {
            held.extend((0..BATCH).map(|_| send_unread(address, HUNG_NOTE)));
            return held;
        }
    }
    panic!("{MOST} reads of a hung note left the api a blocking thread");
}

/// The api's report without the hung reads' access lines, hundreds of them.
#[cfg(unix)]
fn report(api: &process_support::ApiProcess) -> String {
    api.report()
        .lines()
        .filter(|line| !line.contains(HUNG_NOTE))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every delay the shutdown allows, at once (the fix pass's finding: after the 12 s, the
/// cancelled requests' close, the aborted conversations' close, the notes' grace and the
/// note-taker's and speech service's close each waited in turn, 23 s at worst, past the 20 s
/// forced exit). The learning folder's drive stops answering: each of its reads holds a blocking
/// thread for good, until the api has none left (as the requests read a note that is a FIFO).
/// Then `docker stop`:
/// - requests hang past the deadline (the hung reads, and the database's, queued);
/// - a conversation's correction is held for its 10 s grace, then its note's save waits for the
///   database, queued: the close is still running at 12 s, so it is aborted, and its save goes on
///   hanging, for the notes' grace (a FIFO under `sessions/` cannot hang it: the note is written
///   to a new file of its own, then renamed);
/// - the note-taker's writes are held (a pass whose model answered, `progress.md` a FIFO);
/// - a speech download cannot write, nor clean up when stopped.
///
/// The api still ends on its own, status 0, its shutdown complete, before the 20 s the desktop
/// app's forced exit allows.
#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines, reason = "one scenario, step by step")]
fn every_delay_of_the_worst_shutdown_at_once_still_ends_before_the_forced_exit() {
    use vt_api::lifeline::FORCE_EXIT_AFTER;

    let folder = TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    let notes_dir = dir.join("notes");
    let provider = learning_provider(
        learning_support::Reply::Later(vec![learning_support::notes_answer()]),
        true,
    );
    let hub = http_support::FakeHub::start();
    let mut setup = learning_setup(dir, false, &provider);
    setup
        .set(
            "VT_SPEECH_MODELS_DIR",
            dir.join("models").display().to_string(),
        )
        .set("HF_ENDPOINT", hub.url.clone());
    let pending = learning_support::pending_note(&notes_dir);
    let mut api = setup.spawn(Stdio::null());
    api.wait_until_up();
    assert!(
        provider.holds(1, Duration::from_secs(10)),
        "the Notes pass never asked:\n{}",
        report(&api)
    );
    // A conversation, its correction held.
    let (client, mut socket) = open_conversation(api.address);
    assert!(
        provider.holds(2, Duration::from_secs(10)),
        "the correction never reached the provider:\n{}",
        report(&api)
    );
    // The model answers; the pass's writes then wait on progress.md.
    fifo(&notes_dir.join("progress.md"));
    provider.release();
    assert!(
        wait_for(Duration::from_secs(10), || {
            learning_support::front_matter(&pending)["notes"] == "done"
        }),
        "the Notes pass never wrote its note:\n{}",
        report(&api)
    );
    let download = process_support::send_json(
        api.address,
        "POST",
        "/v1/speech/models/whispercpp-base-en/download",
        &serde_json::json!({}),
    );
    assert_eq!(
        download.status,
        202,
        "{}\n{}",
        download.text(),
        report(&api)
    );
    // The drive stops answering.
    fifo(&notes_dir.join("hung.md"));
    let hung = take_every_blocking_thread(api.address);

    api.signal("TERM"); // docker stop
    let stopped = Instant::now();
    let close = client.block_on(socket.closing());
    let status = api.wait_exit(FORCE_EXIT_AFTER.saturating_sub(stopped.elapsed()));
    let took = stopped.elapsed();
    drop(hung);
    for name in ["progress.md", "hung.md"] {
        let _ = fs::remove_file(notes_dir.join(name));
    }

    assert_eq!(
        close.close_code(),
        Some(1012),
        "{close:?}\n{}",
        report(&api)
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {FORCE_EXIT_AFTER:?} after docker stop:\n{}",
            report(&api)
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        report(&api)
    );
    assert!(took < FORCE_EXIT_AFTER, "{took:?}");
    let written = api.api_log();
    assert!(
        written.contains("Application shutdown complete."),
        "{}",
        report(&api)
    );
    assert!(written.contains(&finished(api.pid())), "{}", report(&api));
    // Not vacuous: requests hung past the deadline, the conversation's note never got written
    // (its save hung to the end), and neither did the Notes pass's `state.json`.
    assert!(
        written
            .lines()
            .any(|line| line.contains(" ERROR ") && line.contains(GRACEFUL_TIMEOUT)),
        "{}",
        report(&api)
    );
    assert_eq!(
        learning_support::note_paths(&notes_dir),
        vec![pending],
        "the conversation's note was saved: its save did not hang"
    );
    let state = fs::read_to_string(notes_dir.join(".tutor").join("state.json")).unwrap_or_default();
    assert!(
        !state.contains(learning_support::REQUESTED),
        "the Notes pass's writes were not held: {state}"
    );
}

// ---------------------------------------------------------------- one deadline per shutdown
//
// Milestone 5 (Task 2): the shutdown ends by one deadline, everything included. The lifeline's:
// stdin's close + `LIFELINE_SHUTDOWN` (14 s), inside the desktop app's 15 s `STOP_GRACE`, after
// which it kills the api's group or job; a signal's: + `SIGNAL_SHUTDOWN` (19 s), inside Docker's
// 20 s `stop_grace_period`, after which Docker kills it. Both include the runtime's own close
// (`RUNTIME_CLOSE`, 1 s) after `shutdown_by` returns.
//
// The slow folder is the hung drive of the tests above: reads of a FIFO hold every blocking
// thread of the api, so that whatever needs one (the database, the folder) waits for the drive,
// until the test opens the FIFO's other end and puts a plain file in its place ([`answer_again`]).

/// Docker's `stop_grace_period` (and `docker stop`'s default): SIGKILL after it.
#[cfg(unix)]
const DOCKER_STOP_GRACE: Duration = Duration::from_secs(20);

/// How long the slow folder holds the conversation's note, from the end of its correction's
/// grace (when its save begins).
#[cfg(unix)]
const NOTE_HELD: Duration = Duration::from_secs(2);

/// A request of `method` with a JSON `body` on a connection of its own, its answer never read.
#[cfg(unix)]
fn send_unread_json(
    address: std::net::SocketAddr,
    method: &str,
    target: &str,
    body: &serde_json::Value,
) -> TcpStream {
    let body = body.to_string();
    let mut stream = TcpStream::connect(address).expect("a connection to the api");
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: \
         application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("the request is sent");
    stream
}

/// The hung drive answers again: the reads waiting to open the FIFO `hung` get it, empty, and
/// the path is a plain note from now on (no read that comes later hangs).
#[cfg(unix)]
fn answer_again(hung: &std::path::Path) {
    let path = hung.to_owned();
    let (opened, writer) = std::sync::mpsc::channel();
    // Its open waits for a reader: the hung reads are there.
    thread::spawn(move || {
        let _ = opened.send(fs::OpenOptions::new().write(true).open(&path));
    });
    let writer = writer
        .recv_timeout(Duration::from_secs(5))
        .expect("a read waits on the hung note")
        .expect("the hung note opens for writing");
    fs::remove_file(hung).expect("the hung note goes");
    fs::write(hung, b"# Answered again\n").expect("a plain note in its place");
    drop(writer);
}

/// Sleeps until `when`, if it is still to come.
#[cfg(unix)]
fn sleep_until(when: Instant) {
    thread::sleep(when.saturating_duration_since(Instant::now()));
}

/// A slow folder when the app closes (Review Focus 6 of milestone 5): a conversation is open, its
/// correction held past its grace, when the desktop app closes the api's stdin. Its note's save
/// begins at the end of the grace (10 s), and the learning folder's drive answers only 2 s later
/// (12 s, the conversations' end): the note is written then, in the tail, before the deadline
/// (13 s). The router ignores SIGTERM: it is killed at the deadline, not after its own grace
/// (which would end past the desktop's 15 s). The note is on disk, and the api exits 0 within the
/// desktop app's 15 s.
#[cfg(unix)]
#[test]
fn stdin_closed_with_a_slow_note_writes_it_and_exits_within_15_s() {
    let folder = TempDir::new().expect("a temporary folder");
    let notes_dir = folder.path().join("notes");
    fs::create_dir_all(&notes_dir).expect("the learning folder");
    let provider = CorrectionsHeld::start();
    let setup = ApiSetup::new(folder.path(), true);
    setup
        .engines()
        .configure(Engine::Router, &serde_json::json!({"deaf": true}));
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let Some(router) = setup.engines().running_pid(Engine::Router) else {
        panic!("the router never ran:\n{}", report(&api));
    };
    let saved = save_provider(api.address, "Elsewhere", &provider.base_url);
    assign_tasks(api.address, &saved, &CONVERSATION_TASKS);
    let (client, mut socket) = open_conversation(api.address);
    assert!(
        provider.holds(1, Duration::from_secs(10)),
        "the correction never reached the provider:\n{}",
        report(&api)
    );
    // The drive stops answering.
    let hung = notes_dir.join("hung.md");
    fifo(&hung);
    let held = take_every_blocking_thread(api.address);

    api.close_stdin(); // the desktop app is closing
    let closed = Instant::now();
    let close = client.block_on(socket.closing());
    sleep_until(closed + CLOSE_GRACE + NOTE_HELD);
    let answered_again = std::time::SystemTime::now();
    answer_again(&hung);
    let status = api.wait_exit(APP_EXIT.saturating_sub(closed.elapsed()));
    let took = closed.elapsed();
    drop(held);
    let _ = fs::remove_file(&hung);

    assert_eq!(
        close.close_code(),
        Some(1012),
        "{close:?}\n{}",
        report(&api)
    );
    let Some(status) = status else {
        panic!(
            "the api still runs {APP_EXIT:?} after its stdin closed (the desktop app kills it \
             then):\n{}",
            report(&api)
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        report(&api)
    );
    let written = api.api_log();
    assert!(
        written.contains("Application shutdown complete."),
        "{}",
        report(&api)
    );
    let notes = learning_support::notes(&notes_dir);
    let [(_, body)] = &notes[..] else {
        panic!(
            "one note in the learning folder, {} found:\n{}",
            notes.len(),
            report(&api)
        );
    };
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    // Not vacuous: the note waited for the drive, and the router was killed, not let go.
    let note = &learning_support::note_paths(&notes_dir)[0];
    let modified = fs::metadata(note)
        .and_then(|metadata| metadata.modified())
        .expect("the note's time");
    assert!(
        modified + Duration::from_millis(500) >= answered_again,
        "the note was written before the drive answered again: it did not wait"
    );
    assert!(
        gone_within(router, DIE_WITHIN),
        "the router outlived the api"
    );
    assert_eq!(
        setup.engines().terminations(Engine::Router).len(),
        1,
        "the router was never asked to stop (no SIGTERM)\n{}",
        report(&api)
    );
}

/// `docker stop` (SIGTERM) on the worst the signal's shutdown meets, in local mode (the lifeline
/// held open, so that only the signal stops the api):
/// - the drive hung (every blocking thread waits on it) until 16 s in, so that requests hang past
///   the conversations' 12 s;
/// - a router deaf to SIGTERM, killed after its 5 s grace (12 + 5 s);
/// - another program holding the settings database's write lock, and a save of the learner's
///   profile queued behind the hung drive: it runs once the drive answers (16 s), and waits on
///   the lock with the api's one connection for SQLite's 5 s busy timeout, as the database is
///   closed (Task 12 waited it out: 21 s);
/// - reads that never end (a second FIFO), so that the runtime's own close waits its whole 1 s.
///
/// The api still exits 0 within Docker's 20 s: its shutdown ends by 18 s
/// (`SIGNAL_SHUTDOWN` less `RUNTIME_CLOSE`), and the runtime's close fits in the last second.
#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines, reason = "one scenario, step by step")]
fn sigterm_keeps_its_19_s_with_the_runtime_close_inside() {
    use vt_api::server::{RUNTIME_CLOSE, SIGNAL_SHUTDOWN};

    /// When the drive answers again, after the signal.
    const DRIVE_BACK: Duration = Duration::from_secs(16);

    let folder = TempDir::new().expect("a temporary folder");
    let notes_dir = folder.path().join("notes");
    fs::create_dir_all(&notes_dir).expect("the learning folder");
    let setup = ApiSetup::new(folder.path(), true);
    setup
        .engines()
        .configure(Engine::Router, &serde_json::json!({"deaf": true}));
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let Some(router) = setup.engines().running_pid(Engine::Router) else {
        panic!("the router never ran:\n{}", report(&api));
    };
    // Reads that never end: their threads outlive the shutdown.
    let forever = notes_dir.join("forever.md");
    fifo(&forever);
    let endless: Vec<TcpStream> = (0..4)
        .map(|_| send_unread(api.address, "/v1/library/file?path=forever.md"))
        .collect();
    thread::sleep(Duration::from_millis(300));
    // The drive stops answering.
    let hung = notes_dir.join("hung.md");
    fifo(&hung);
    let held = take_every_blocking_thread(api.address);
    // Another program holds the database's write lock; a save waits, queued.
    let holder = rusqlite::Connection::open(setup.database()).expect("another connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the database's write lock");
    let save = send_unread_json(
        api.address,
        "PUT",
        "/v1/learner",
        &serde_json::json!({"level": "B2", "explanations": "english"}),
    );
    thread::sleep(Duration::from_millis(300));

    api.signal("TERM"); // docker stop
    let signalled = Instant::now();
    sleep_until(signalled + DRIVE_BACK);
    answer_again(&hung);
    let status = api.wait_exit(DOCKER_STOP_GRACE.saturating_sub(signalled.elapsed()));
    let took = signalled.elapsed();
    drop((held, endless, save, holder));
    for path in [&hung, &forever] {
        let _ = fs::remove_file(path);
    }

    let Some(status) = status else {
        panic!(
            "the api still runs {DOCKER_STOP_GRACE:?} after SIGTERM (Docker kills it then):\n{}",
            report(&api)
        );
    };
    assert!(
        status.success(),
        "{status} after {took:?}:\n{}",
        report(&api)
    );
    let written = api.api_log();
    assert!(
        written.contains("Application shutdown complete."),
        "{}",
        report(&api)
    );
    assert!(written.contains(&finished(api.pid())), "{}", report(&api));
    // Not vacuous: requests hung past the conversations' 12 s, the router got its grace, and the
    // runtime's close its second.
    assert!(
        written
            .lines()
            .any(|line| line.contains(" ERROR ") && line.contains(GRACEFUL_TIMEOUT)),
        "{}",
        report(&api)
    );
    let least = GRACEFUL_SHUTDOWN
        + Duration::from_secs_f64(vt_api::services::engines::STOP_GRACE_S)
        + RUNTIME_CLOSE;
    assert!(least <= SIGNAL_SHUTDOWN);
    assert!(
        took >= least.saturating_sub(Duration::from_millis(500)),
        "the api exited after {took:?}: the router's grace and the runtime's close were not both \
         given"
    );
    assert!(
        gone_within(router, DIE_WITHIN),
        "the router outlived the api"
    );
}

/// Task 2's audit: a second Ctrl-C quits at once (`main.rs`' forced quit "drops the shutdown
/// where it waits: what the container opened is closed then, and the runtime's end cancels the
/// rest"), even while a save waits on another program's lock of the settings database. The
/// database's close in `Resources`' drop must not wait out SQLite's 5 s busy timeout: the brief
/// has that drop end by the deadline, and `SIGNAL_SHUTDOWN` counts everything from the first
/// Ctrl-C (a second one pressed late would otherwise end past it).
#[cfg(unix)]
#[test]
fn a_second_ctrl_c_quits_at_once_while_a_save_waits_on_the_database() {
    use vt_api::server::RUNTIME_CLOSE;

    let folder = TempDir::new().expect("a temporary folder");
    let setup = ApiSetup::new(folder.path(), true);
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    // Another program holds the database's write lock; a save waits on it.
    let holder = rusqlite::Connection::open(setup.database()).expect("another connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the database's write lock");
    let save = send_unread_json(
        api.address,
        "PUT",
        "/v1/learner",
        &serde_json::json!({"level": "B2", "explanations": "english"}),
    );
    let saving = Instant::now();
    thread::sleep(Duration::from_millis(300));
    api.signal("INT");
    assert!(
        wait_for(Duration::from_secs(5), || api
            .api_log()
            .contains(SHUTTING_DOWN)),
        "{}",
        api.report()
    );

    api.signal("INT"); // the second: quit now
    let again = Instant::now();
    let exited = api.wait_exit(Duration::from_secs(10));
    let (took, since_the_save) = (again.elapsed(), saving.elapsed());
    drop((save, holder));

    assert!(
        exited.is_some(),
        "the api still runs {took:?} after a second Ctrl-C:\n{}",
        api.report()
    );
    let most = RUNTIME_CLOSE + Duration::from_secs(1);
    assert!(
        took <= most,
        "the api exited {took:?} after the second Ctrl-C, {since_the_save:?} after the save began \
         waiting on the database's lock: the forced quit's database close waited for it (SQLite's \
         5 s busy timeout), not {most:?} at most\n{}",
        api.report()
    );
    assert!(
        api.api_log().contains(&finished(api.pid())),
        "{}",
        api.report()
    );
}
