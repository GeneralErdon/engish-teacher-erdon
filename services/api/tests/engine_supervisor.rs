//! `vt_api::services::engines::EngineSupervisor` is the Python api's `EngineSupervisor`
//! (`services/api/src/vt_api/services/engines.py`): it starts `llama-server` in router mode and
//! `whisper-server`, waits for their health checks, restarts a crashed engine with backoff, gives
//! up after five failures in ten minutes, and stops everything when the api ends. No engine
//! outlives it.
//!
//! This file covers running, restarting, giving up and closing: what needs neither `ensure` nor
//! `models_changed`, which `engine_requests` covers. The first tests translate those of
//! `tests/unit/test_engine_supervisor.py` and keep their names (without the `test_` prefix, and
//! `close` for `aclose`). The fakes are in `local_support`: a launcher whose processes the test
//! controls and a probe, on tokio's paused clock where Python injected a clock and a sleep.
//!
//! What differs from the Python tests, on purpose:
//! - **Backoffs are read as gaps.** Python listed the sleeps the supervisor asked for; here a
//!   backoff is the time between a failure and the next launch, which is what an engine sees.
//! - **Messages are exact.** The app shows an engine's status and `why_not_running`, so each is
//!   compared word for word, where Python looked for the binary and the log in them.
//! - **Command lines are written out,** not taken from `domain::engines`.
//! - `nothing_starts_after_close` here only calls `start`; its `ensure` and `models_changed`
//!   are in `engine_requests`.
//!
//! The rest are new:
//! - `start` fails with a reason when the models cannot be read, or the preset cannot be written
//!   (Review Focus 6: `an_unwritable_preset_stops_the_start`), and makes the run folder;
//! - a port that cannot be found stops `EngineSupervisor::new`;
//! - `new_router_key` is Python's `secrets.token_urlsafe(32)`;
//! - `why_not_running`'s four sentences;
//! - `abort`, for a dropped api: every process killed at once, nothing started later;
//! - `abort` landing in the middle of a runner's step, as another thread's can: the fakes call it
//!   in the middle of their answer;
//! - recognition's root is compared folder by folder, and may end with a separator;
//! - the failures are logged where the api logs, and the router's key is in no log line.

mod local_support;
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use local_support::{
    ENGINES, EXEC_FORMAT, Harness, Launch, NO_MODEL, Options, Plan, assert_gap, base_en, chat,
    eventually, everything, failed, kokoro, models_dir, only, pass, router_only, serving, small_en,
    status, turns, within,
};
use support::capture;
use tokio::time::Instant;
use vt_api::domain::engines::{GIVE_UP_FAILURES, router_preset};
use vt_api::services::engines::{HEALTH_POLL_S, PRESET_FILE, STOP_GRACE_S, new_router_key};
use vt_contracts::local::EngineName;
use vt_contracts::local::EngineName::{Recognition, Router};
use vt_contracts::local::EngineState::{Running, Starting, Stopped};

/// How much later than its backoff a restart may come: one health poll, with room.
const SLACK_S: f64 = 0.5;

/// Python's `BACKOFF_S`, as far as five failures reach.
const BACKOFFS_S: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

/// The time between each launch of `engine` and the next.
fn gaps(h: &Harness, engine: EngineName) -> Vec<Duration> {
    h.attempts(engine)
        .windows(2)
        .map(|pair| pair[1].at - pair[0].at)
        .collect()
}

/// Each launch after a failed one came after Python's backoff: 1, 2, 4 then 8 s.
#[track_caller]
fn assert_backoffs(h: &Harness, engine: EngineName, expected: &[f64]) {
    let gaps = gaps(h, engine);
    assert_eq!(gaps.len(), expected.len(), "{gaps:?}");
    for (number, (gap, backoff)) in gaps.iter().zip(expected).enumerate() {
        assert_gap(&format!("restart {}", number + 1), *gap, *backoff, SLACK_S);
    }
}

// ---------------------------------------------------------------- starting

#[tokio::test(start_paused = true)]
async fn start_runs_the_router_and_recognition_when_installed() {
    let h = Harness::new();
    h.launcher.default_to(Router, Plan::ready_after(2));
    h.launcher.default_to(Recognition, Plan::ready_after(3));
    assert_eq!(
        h.supervisor.status(),
        [status(Router, Stopped), status(Recognition, Stopped)]
    );

    h.start().await;
    h.running(&ENGINES).await;

    let key = h.supervisor.router_key().to_owned();
    let router = only(&h.attempts(Router));
    assert_eq!(router.argv, h.router_argv());
    assert_eq!(router.env, [("LLAMA_API_KEY".to_owned(), key.clone())]); // the key: never in argv
    assert_eq!(router.log_file, h.log_file(Router));
    assert_eq!(router.cwd, None);
    let preset = router_preset(&everything().router).expect("a preset");
    assert_eq!(router.preset.as_deref(), Some(&*preset)); // written before the router read it
    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.argv, h.whisper_argv(&small_en()));
    assert!(
        recognition
            .env
            .iter()
            .all(|(name, value)| name != "LLAMA_API_KEY" && !value.contains(&key)),
        "{:?}",
        recognition.env
    );
    assert!(
        recognition
            .argv
            .iter()
            .all(|argument| !argument.to_string_lossy().contains(&key))
    );
    assert_eq!(recognition.log_file, h.log_file(Recognition));
    // Each was `starting` while its health check had not answered yet, then `running`. Only
    // the router's check carries the key.
    let checks = [
        (Router, "/health", 2, Some(key)),
        (Recognition, "/v1/health", 3, None),
    ];
    for (engine, path, ready_after, key) in checks {
        let url = format!("{}{path}", h.supervisor.base_url(engine));
        let calls = h.probe.calls_of(engine);
        assert!(calls.len() > ready_after, "{calls:?}");
        for call in &calls {
            assert_eq!((&call.url, &call.key), (&url, &key));
        }
        for call in &calls[..=ready_after] {
            assert_eq!(call.state, Some(Starting));
        }
    }
    assert!(h.probe.calls().iter().all(|call| call.engine.is_some()));
    assert_eq!(
        h.supervisor.status(),
        [status(Router, Running), status(Recognition, Running)]
    );
    assert_eq!(h.supervisor.engine_status(Router), status(Router, Running));
    assert_eq!(
        h.supervisor.engine_status(Recognition),
        status(Recognition, Running)
    );
    assert_eq!(h.preset(), preset);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn no_recognition_model_means_no_whisper() {
    let h = Harness::new();
    h.models.set(router_only());

    h.start().await;
    h.running(&[Router]).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Recognition), []);
    assert_eq!(
        h.supervisor.status(),
        [status(Router, Running), status(Recognition, Stopped)]
    );
    h.finish().await;
}

/// The first run: no Kokoro and no chat model yet, but the router runs, so the downloads only
/// need `models_changed`.
#[tokio::test(start_paused = true)]
async fn the_router_starts_before_any_model_is_installed() {
    let h = Harness::new();
    h.models.set(serving(&[], None));

    h.start().await;
    h.running(&[Router]).await;

    let router = only(&h.attempts(Router));
    assert_eq!(router.preset, Some(router_preset(&[]).expect("a preset")));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn windows_runs_the_exe_files() {
    let h = Harness::with(Options {
        windows: true,
        ..Options::default()
    });

    h.start().await;
    h.running(&ENGINES).await;

    let mut binaries: Vec<PathBuf> = h
        .launcher
        .attempts()
        .iter()
        .map(|attempt| PathBuf::from(&attempt.argv[0]))
        .collect();
    binaries.sort();
    assert_eq!(
        binaries,
        [
            h.engines_dir().join("llama").join("llama-server.exe"),
            h.engines_dir().join("whisper").join("whisper-server.exe"),
        ]
    );
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn start_returns_at_once_while_the_engines_come_up() {
    let h = Harness::new();
    h.launcher.default_to(Router, Plan::never_ready());
    h.launcher.default_to(Recognition, Plan::never_ready());
    let before = Instant::now();

    h.start().await;

    assert!(
        before.elapsed() < Duration::from_secs(1),
        "start waited for the engines"
    );
    eventually("both launched", || h.launches() == (1, 1)).await;
    assert_eq!(h.states(), [Starting, Starting]);
    h.finish().await;
}

/// `run/` is the api's to make: the first start of a new data folder has none.
#[tokio::test(start_paused = true)]
async fn start_makes_the_run_folder() {
    let outside = tempfile::tempdir().expect("a folder");
    let run_dir = outside.path().join("data").join("run");
    let h = Harness::with(Options {
        run_dir: Some(run_dir.clone()),
        ..Options::default()
    });

    h.start().await;
    h.running(&ENGINES).await;

    let preset = router_preset(&everything().router).expect("a preset");
    assert_eq!(
        std::fs::read_to_string(run_dir.join(PRESET_FILE)).expect("the preset"),
        preset
    );
    assert_eq!(only(&h.attempts(Router)).preset, Some(preset));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ports_and_key_are_chosen_once_when_the_supervisor_is_made() {
    let h = Harness::new();

    // Before anything starts: one port per engine, on loopback, with no trailing slash.
    let given = h.ports.given();
    assert_eq!(given.len(), 2);
    assert_eq!(h.keys.given(), [h.supervisor.router_key()]);
    let mut urls = ENGINES.map(|engine| h.supervisor.base_url(engine));
    urls.sort();
    assert_eq!(
        urls.to_vec(),
        given
            .iter()
            .map(|port| format!("http://127.0.0.1:{port}"))
            .collect::<Vec<_>>()
    );

    h.start().await;
    h.running(&ENGINES).await;
    h.crash(Router, 1);
    h.crash(Recognition, 1);
    h.relaunched(Router, 2).await;
    h.relaunched(Recognition, 2).await;

    let mut after = ENGINES.map(|engine| h.supervisor.base_url(engine));
    after.sort();
    assert_eq!(after, urls);
    assert_eq!((h.ports.given().len(), h.keys.given().len()), (2, 1));
    for attempt in h.attempts(Router) {
        assert_eq!(
            (attempt.argv, attempt.env),
            (h.router_argv(), h.router_env())
        );
    }
    for attempt in h.attempts(Recognition) {
        assert_eq!(attempt.argv, h.whisper_argv(&small_en()));
    }
    h.finish().await;
}

/// The ports come from a source that lets each go (`free_port`), so it may answer the same port
/// twice: the router and recognition still get ports of their own, never one between them (the
/// second engine could not listen, and the router's key would reach recognition's requests).
#[tokio::test(start_paused = true)]
async fn the_engines_get_ports_of_their_own_when_the_source_repeats_one() {
    let h = Harness::with(Options {
        same_port_twice: true,
        ..Options::default()
    });

    let ports = ENGINES.map(|engine| h.port(engine));
    assert_ne!(
        ports[0],
        ports[1],
        "the router and recognition share a port (given: {:?})",
        h.ports.given()
    );
    for port in ports {
        assert!(
            h.ports.given().contains(&port),
            "{port} is not the source's"
        );
    }

    h.start().await;
    h.running(&ENGINES).await;
    assert_eq!(
        only(&h.attempts(Router)).value_of("--port").to_str(),
        Some(ports[0].to_string().as_str())
    );
    assert_eq!(
        only(&h.attempts(Recognition)).value_of("--port").to_str(),
        Some(ports[1].to_string().as_str())
    );
    h.finish().await;
}

#[test]
fn a_port_that_cannot_be_found_stops_the_supervisor() {
    let refused = Harness::build(Options {
        no_port: true,
        ..Options::default()
    });

    assert!(refused.is_err(), "a supervisor without its ports");
}

/// Python's `secrets.token_urlsafe(32)`: 32 random bytes in URL-safe base64 without padding.
#[test]
fn the_default_key_is_32_random_bytes_in_url_safe_base64() {
    let keys: Vec<String> = (0..20).map(|_| new_router_key()).collect();

    for key in &keys {
        assert_eq!(key.len(), 43, "{key}");
        assert!(
            key.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{key}"
        );
    }
    let mut distinct = keys.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), keys.len());
}

// ---------------------------------------------------------------- recognition's working folder
//
// The official whisper-server.exe reads its arguments in the ANSI code page, so "José Pérez" in
// a model path reaches it as "Jos? P?rez" and it exits. It runs in the models folder instead,
// and only ever gets paths relative to it (Hugging Face cache names: ASCII).

/// Where a whisper.cpp file sits in the models folder: ASCII, whoever the learner is.
fn snapshot() -> PathBuf {
    Path::new("models--ggerganov--whisper.cpp")
        .join("snapshots")
        .join("5359861c739e955e79d9a303bcbc")
}

#[tokio::test(start_paused = true)]
async fn recognition_runs_in_the_models_folder_on_a_relative_path() {
    let h = Harness::rooted();
    let relative = snapshot().join("ggml-small.en-q8_0.bin");
    h.models.set(serving(
        &[kokoro(), chat()],
        Some(models_dir().join(&relative)),
    ));

    h.start().await;
    h.running(&ENGINES).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.cwd, Some(models_dir()));
    assert_eq!(recognition.argv, h.whisper_argv(&relative)); // OS-native separators
    // Every argument but the binary's own path, which the engine opens by the wide API.
    assert!(
        recognition.argv[1..]
            .iter()
            .all(|argument| argument.to_str().is_some_and(str::is_ascii)),
        "{:?}",
        recognition.argv
    );
    // The router reads every path itself (it handles UTF-8): as before.
    let router = only(&h.attempts(Router));
    assert_eq!(router.cwd, None);
    assert_eq!(router.argv, h.router_argv());
    h.finish().await;
}

/// A file the models folder does not hold (a configured one, elsewhere): it cannot be named
/// relative to the folder, so it is named as before, and whisper runs where the api runs.
#[tokio::test(start_paused = true)]
async fn a_recognition_model_outside_the_folder_keeps_its_absolute_path() {
    let h = Harness::rooted();
    let elsewhere = PathBuf::from("/opt/whisper models/ggml-small.en-q8_0.bin");
    h.models.set(serving(&[kokoro()], Some(elsewhere.clone())));

    h.start().await;
    h.running(&ENGINES).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.cwd, None);
    assert_eq!(recognition.argv, h.whisper_argv(&elsewhere));
    h.finish().await;
}

/// Docker never runs engines; a supervisor built without the root keeps absolute paths.
#[tokio::test(start_paused = true)]
async fn without_a_recognition_root_recognition_runs_as_before() {
    let h = Harness::new();

    h.start().await;
    h.running(&ENGINES).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.cwd, None);
    assert_eq!(recognition.argv, h.whisper_argv(&small_en()));
    h.finish().await;
}

/// The root is compared folder by folder, not letter by letter: `models-old` is not in
/// `models`, though its path starts the same.
#[tokio::test(start_paused = true)]
async fn a_folder_that_only_starts_like_the_models_folder_is_outside_it() {
    let h = Harness::rooted();
    let mut sibling = models_dir().into_os_string();
    sibling.push("-old");
    let elsewhere = PathBuf::from(sibling).join("ggml-small.en-q8_0.bin");
    h.models.set(serving(&[kokoro()], Some(elsewhere.clone())));

    h.start().await;
    h.running(&ENGINES).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.cwd, None);
    assert_eq!(recognition.argv, h.whisper_argv(&elsewhere));
    h.finish().await;
}

/// A root written with a separator at its end is the same folder: the model is still named
/// relative to it.
#[tokio::test(start_paused = true)]
async fn a_models_folder_written_with_a_trailing_separator_is_the_same_folder() {
    let mut root = models_dir().into_os_string();
    root.push(std::path::MAIN_SEPARATOR_STR);
    let h = Harness::with(Options {
        recognition_root: Some(PathBuf::from(root)),
        ..Options::default()
    });
    let relative = snapshot().join("ggml-small.en-q8_0.bin");
    h.models
        .set(serving(&[kokoro()], Some(models_dir().join(&relative))));

    h.start().await;
    h.running(&ENGINES).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.cwd, Some(models_dir()));
    assert_eq!(recognition.argv, h.whisper_argv(&relative));
    h.finish().await;
}

// ---------------------------------------------------------------- crashes and backoff

#[tokio::test(start_paused = true)]
async fn a_crash_restarts_with_backoff() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    // The next two launches die before their health check answers; the third one runs.
    h.launcher.plan(Router, [Plan::exits(1), Plan::exits(1)]);

    let crashed_at = h.crash(Router, 1); // the running router crashes
    h.relaunched(Router, 4).await;

    let attempts = h.attempts(Router);
    assert_gap("restart 1", attempts[1].at - crashed_at, 1.0, SLACK_S);
    assert_gap("restart 2", attempts[2].at - attempts[1].at, 2.0, SLACK_S);
    assert_gap("restart 3", attempts[3].at - attempts[2].at, 4.0, SLACK_S);
    h.finish().await;
}

/// The backoff counts the failures since the last healthy start.
#[tokio::test(start_paused = true)]
async fn the_backoff_starts_over_after_a_healthy_start() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    let first = h.crash(Router, 1);
    h.relaunched(Router, 2).await;
    let second = h.crash(Router, 1);
    h.relaunched(Router, 3).await;

    let attempts = h.attempts(Router);
    assert_gap("restart 1", attempts[1].at - first, 1.0, SLACK_S);
    assert_gap("restart 2", attempts[2].at - second, 1.0, SLACK_S);
    h.finish().await;
}

/// While it waits to restart, the engine is `starting`, with no message: only a given-up engine
/// shows one.
#[tokio::test(start_paused = true)]
async fn a_crashed_engine_is_starting_until_it_runs_again() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    h.crash(Router, 1);
    eventually("the crash seen", || h.state(Router) != Running).await;

    assert_eq!(h.status_of(Router), status(Router, Starting));
    assert_eq!(h.attempts(Router).len(), 1); // not yet: the backoff
    h.relaunched(Router, 2).await;
    assert_eq!(h.status_of(Router), status(Router, Running));
    h.finish().await;
}

/// `five_failures_in_ten_minutes_give_up`, up to the give-up; `engine_requests` has the request
/// that tries again.
#[tokio::test(start_paused = true)]
async fn a_running_engine_that_keeps_crashing_is_given_up_with_its_exit_status() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    for launches in 2..=GIVE_UP_FAILURES {
        h.crash(Router, 1);
        h.relaunched(Router, launches).await;
    }
    h.crash(Router, 3); // the fifth failure, within a minute
    h.failed(Router).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES); // no sixth start
    assert_eq!(h.status_of(Router), failed(Router, h.exited(Router, 3)));
    assert_eq!(h.supervisor.why_not_running(Router), h.exited(Router, 3));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn failures_spread_over_more_than_ten_minutes_keep_restarting() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    for launches in 2..GIVE_UP_FAILURES + 3 {
        pass(Duration::from_secs(200)).await; // it ran quietly for a while
        h.crash(Router, 1);
        h.relaunched(Router, launches).await;
    }

    assert_eq!(h.state(Router), Running);
    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES + 2); // six crashes, 200 s apart
    h.finish().await;
}

/// A binary that starts but cannot run (a missing `libgomp`: the loader exits with 127) ends
/// its start at once, not after `START_TIMEOUT_S`; the engine gives up after the backoff, with
/// a message that has the exit code, the binary and the log file.
#[tokio::test(start_paused = true)]
async fn an_engine_that_dies_before_answering_is_not_waited_for() {
    let h = Harness::new();
    h.launcher.default_to(Recognition, Plan::exits(127));

    h.start().await;
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES);
    assert_backoffs(&h, Recognition, &BACKOFFS_S);
    assert_eq!(
        h.status_of(Recognition),
        failed(Recognition, h.exited_before_answering(Recognition, 127))
    );
    assert_eq!(h.state(Router), Running); // the other engine runs on
    h.finish().await;
}

/// An engine that dies while it starts, later than at once: seen within one health poll.
#[tokio::test(start_paused = true)]
async fn an_engine_that_dies_while_it_starts_is_seen_within_a_poll() {
    let h = Harness::new();
    h.models.set(router_only());
    h.launcher.plan(Router, [Plan::never_ready()]);
    h.start().await;
    eventually("the router asked a few times", || {
        h.probe.count_of(Router) >= 3
    })
    .await;

    let crashed_at = h.crash(Router, -11);
    h.relaunched(Router, 2).await;

    let restart = h.attempts(Router)[1].at - crashed_at;
    assert_gap("the restart", restart, 1.0, HEALTH_POLL_S + 0.05);
    h.finish().await;
}

/// `failed` with a message that names the binary and the log file, after the backoff, never in
/// a tight loop; and `start` still returns, so the api comes up and can report it.
#[tokio::test(start_paused = true)]
async fn binary_that_cannot_start_fails_with_its_path_and_log() {
    let errors = [
        EXEC_FORMAT, // a binary for another system, or a damaged download
        "No such file or directory (os error 2)", // quarantined by an antivirus
        "Permission denied (os error 13)", // a lost exec bit
    ];
    for error in errors {
        let h = Harness::new();
        h.launcher.default_to(Recognition, Launch::fails(error));

        h.start().await;
        h.failed(Recognition).await;
        pass(Duration::from_mins(2)).await;

        assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES, "{error}");
        assert_backoffs(&h, Recognition, &BACKOFFS_S);
        assert_eq!(
            h.status_of(Recognition),
            failed(Recognition, h.could_not_start(Recognition, error))
        );
        assert_eq!(h.launcher.launched(Recognition).len(), 0);
        assert_eq!(h.state(Router), Running);
        h.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_router_that_cannot_start_fails_with_its_path_and_log() {
    let h = Harness::new();
    h.launcher.default_to(Router, Launch::fails(EXEC_FORMAT));

    h.start().await;
    h.failed(Router).await;
    h.running(&[Recognition]).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES);
    assert_eq!(
        h.status_of(Router),
        failed(Router, h.could_not_start(Router, EXEC_FORMAT))
    );
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn health_timeout_counts_as_a_failure() {
    let h = Harness::new();
    h.launcher.plan(Recognition, [Plan::never_ready()]); // never answers; the next one does

    h.start().await;
    h.relaunched(Recognition, 2).await;

    let processes = h.launcher.launched(Recognition);
    let attempts = h.attempts(Recognition);
    assert_eq!((processes.len(), attempts.len()), (2, 2));
    let first = &processes[0];
    let stopped_at = first
        .terminated_at()
        .or(first.killed_at())
        .expect("the process that never answered was stopped");
    // Python's START_TIMEOUT_S, 120 s: then the engine is stopped, which may take its grace.
    assert_gap(
        "the health timeout",
        stopped_at - attempts[0].at,
        120.0,
        STOP_GRACE_S,
    );
    assert!(!first.alive());
    // A failure: the backoff applies.
    assert_gap("the restart", attempts[1].at - stopped_at, 1.0, SLACK_S);
    h.finish().await;
}

/// A binary that runs but never serves (a GPU driver that hangs): five health timeouts give it
/// up, each process stopped before the next, with the binary and the log in the message.
#[tokio::test(start_paused = true)]
async fn an_engine_that_never_answers_gives_up_with_its_binary_and_log() {
    let h = Harness::new();
    h.launcher.default_to(Recognition, Plan::never_ready());

    h.start().await;
    h.failed(Recognition).await;
    pass(Duration::from_mins(5)).await;

    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES);
    let processes = h.launcher.launched(Recognition);
    assert_eq!(processes.len(), GIVE_UP_FAILURES);
    assert!(processes.iter().all(|process| !process.alive()));
    assert_eq!(h.launcher.overlaps(), []);
    assert_eq!(
        h.status_of(Recognition),
        failed(Recognition, h.did_not_answer(Recognition))
    );
    assert_eq!(h.state(Router), Running);
    h.finish().await;
}

// ---------------------------------------------------------------- why an engine does not run

#[tokio::test(start_paused = true)]
async fn why_not_running_says_the_state_of_an_engine_that_has_not_failed() {
    let h = Harness::new();
    h.models.set(router_only());
    h.launcher.plan(Router, [Plan::ready_after(4)]);
    assert_eq!(
        h.supervisor.why_not_running(Router),
        "The tutor's voice is stopped on this computer."
    );

    h.start().await;
    eventually("the router asked", || h.probe.count_of(Router) >= 1).await;

    assert_eq!(
        h.supervisor.why_not_running(Router),
        "The tutor's voice is starting on this computer."
    );
    // No recognition model: nothing to run, whatever its state.
    assert_eq!(h.supervisor.why_not_running(Recognition), NO_MODEL);
    h.running(&[Router]).await;
    assert_eq!(h.supervisor.why_not_running(Recognition), NO_MODEL);

    h.finish().await;
    assert_eq!(
        h.supervisor.why_not_running(Router),
        "The tutor's voice is stopped on this computer."
    );
}

#[tokio::test(start_paused = true)]
async fn why_not_running_says_the_last_failure_while_it_starts_again_then_the_give_up() {
    let h = Harness::new();
    h.launcher.default_to(Recognition, Plan::never_ready());

    h.start().await;
    eventually("recognition asked", || h.probe.count_of(Recognition) >= 1).await;
    assert_eq!(
        h.supervisor.why_not_running(Recognition),
        "Speech recognition is starting on this computer."
    );

    // The first health timeout: it starts again, and says why it had to.
    eventually("the second launch", || h.attempts(Recognition).len() == 2).await;
    assert_eq!(h.status_of(Recognition), status(Recognition, Starting));
    assert_eq!(
        h.supervisor.why_not_running(Recognition),
        format!("{} Starting it again.", h.did_not_answer(Recognition))
    );

    h.failed(Recognition).await;
    assert_eq!(
        h.supervisor.why_not_running(Recognition),
        h.did_not_answer(Recognition)
    );

    h.finish().await;
}

// ---------------------------------------------------------------- close

#[tokio::test(start_paused = true)]
async fn close_terminates_then_kills() {
    let h = Harness::new();
    h.launcher
        .plan(Recognition, [Plan::ready().ignoring_terminate()]);
    h.start().await;
    h.running(&ENGINES).await;
    let (router, recognition) = (h.launcher.latest(Router), h.launcher.latest(Recognition));

    h.finish().await; // nothing left running, nothing pending, nothing later

    assert!(router.terminated_at().is_some());
    assert_eq!(router.killed_at(), None); // it stopped when asked
    assert!(!router.dropped_alive());
    let terminated_at = recognition.terminated_at().expect("asked to stop first");
    let killed_at = recognition.killed_at().expect("then killed");
    assert_gap("the grace", killed_at - terminated_at, 5.0, 1.0);
    assert_eq!(h.launches(), (1, 1)); // no restart
    assert_eq!(h.states(), [Stopped, Stopped]);
}

#[tokio::test(start_paused = true)]
async fn close_does_not_wait_when_every_process_stops() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    let closing_at = Instant::now();

    h.close_now().await;

    assert!(closing_at.elapsed() < Duration::from_secs(1));
    for process in h.launcher.processes() {
        assert!(!process.alive());
        assert_eq!(process.killed_at(), None);
    }
    h.finish().await;
}

/// Both engines ignore `terminate`: they are stopped together, in one grace, not one after the
/// other.
#[tokio::test(start_paused = true)]
async fn close_stops_both_engines_at_the_same_time() {
    let h = Harness::new();
    h.launcher
        .default_to(Router, Plan::ready().ignoring_terminate());
    h.launcher
        .default_to(Recognition, Plan::ready().ignoring_terminate());
    h.start().await;
    h.running(&ENGINES).await;
    let closing_at = Instant::now();

    h.close_now().await;

    assert_gap("both graces", closing_at.elapsed(), 5.0, 1.0);
    for process in h.launcher.processes() {
        assert!(process.killed_at().is_some());
    }
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_cancels_a_pending_restart() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    h.crash(Router, 1);
    eventually("the backoff began", || h.state(Router) == Starting).await;
    let closing_at = Instant::now();
    h.close_now().await;

    assert!(
        closing_at.elapsed() < Duration::from_millis(500),
        "close waited for the backoff"
    );
    pass(Duration::from_mins(2)).await;
    assert_eq!(h.attempts(Router).len(), 1); // no restart afterwards
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_during_a_start_leaves_nothing_running() {
    let h = Harness::new();
    h.launcher.default_to(Recognition, Plan::never_ready()); // it never answers
    h.start().await;
    eventually("recognition probed", || h.probe.count_of(Recognition) >= 3).await;

    h.close_now().await;
    pass(Duration::from_mins(5)).await;

    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await; // nothing left running, nothing pending
}

// ---------------------------------------------------------------- close in every phase
//
// Anti-goal: "A process outlives the app". Whatever the supervisor is doing when the api ends,
// close leaves no process and no task, and nothing is launched after it.

/// The part of Python's test that needs only `start`; `engine_requests` has the rest.
#[tokio::test(start_paused = true)]
async fn nothing_starts_after_close() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    h.close().await;

    // Python's start returned quietly here; an error would be as good. Nothing may start.
    let _ = within("start", h.supervisor.start()).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await; // a second close: nothing to do
}

#[tokio::test(start_paused = true)]
async fn close_before_start_starts_nothing() {
    let h = Harness::new();
    h.close().await;

    let _ = within("start", h.supervisor.start()).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.launcher.attempts(), []);
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_while_start_reads_the_models() {
    let h = Harness::new();
    h.models.gate.close();
    let supervisor = Arc::clone(&h.supervisor);
    let starting = tokio::spawn(async move { supervisor.start().await });
    eventually("start reads the models", || h.models.calls() == 1).await;

    h.close_now().await;
    h.models.gate.open();
    // It returns, quietly or with a reason: the api is closing either way.
    let _ = within("start", starting).await.expect("start ended");
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.launcher.attempts(), []);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_while_the_engines_are_being_launched() {
    let h = Harness::new();
    h.launcher.gate.close();
    h.start().await;
    eventually("both launches begun", || h.launches() == (1, 1)).await;

    h.close_now().await;
    h.launcher.gate.open();
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_right_after_a_crash_restarts_nothing() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    h.crash(Router, 1);
    h.finish().await; // at once: before the supervisor saw the exit

    assert_eq!(h.attempts(Router).len(), 1);
    assert_eq!(h.states(), [Stopped, Stopped]);
}

// ---------------------------------------------------------------- abort: a dropped api

/// `Resources`' `Drop` cannot await: `abort` kills every engine at once, whatever each was
/// doing (running, waiting to restart, starting), and nothing starts afterwards.
#[tokio::test(start_paused = true)]
async fn abort_kills_every_engine_at_once_and_starts_nothing() {
    for phase in ["running", "restarting", "starting", "launching"] {
        let h = Harness::new();
        h.launcher
            .default_to(Router, Plan::ready().ignoring_terminate());
        if phase == "starting" {
            h.launcher.default_to(Recognition, Plan::never_ready());
        }
        if phase == "launching" {
            h.launcher.gate.close();
        }
        h.start().await;
        match phase {
            "starting" => {
                eventually("recognition probed", || h.probe.count_of(Recognition) >= 2).await;
            }
            "launching" => eventually("both launches begun", || h.launches() == (1, 1)).await,
            _ => h.running(&ENGINES).await,
        }
        if phase == "restarting" {
            h.crash(Recognition, 1);
            eventually("the backoff began", || h.state(Recognition) == Starting).await;
        }
        let launched = h.launcher.attempts().len();

        h.supervisor.abort();

        // No time passes: at most the aborted tasks are dropped.
        turns(10).await;
        assert_eq!(
            h.launcher.alive(),
            [0_u32; 0],
            "{phase}: a process survived"
        );
        h.launcher.gate.open();
        pass(Duration::from_mins(5)).await;
        assert_eq!(h.launcher.attempts().len(), launched, "{phase}");
        h.assert_nothing_runs();
        let metrics = tokio::runtime::Handle::current().metrics();
        eventually("every task ended", || metrics.num_alive_tasks() == 0).await;
    }
}

// On several threads `abort` can land in the middle of a runner's step, which then goes on
// until it next waits. One thread cannot be caught there, so the fakes call `abort` themselves
// in the middle of their answer, which is the same moment.

/// What must hold right after an `abort` that landed in a runner's step, with no time passed,
/// and later: every engine stopped, no process, nothing launched again, no task left.
async fn assert_aborted(h: &Harness, began: Instant, what: &str) {
    turns(50).await;
    assert_eq!(Instant::now(), began, "{what}: nothing waits");
    assert_ne!(
        h.launcher.processes().len(),
        0,
        "{what}: an engine was made"
    );
    assert_eq!(h.launcher.alive(), [0_u32; 0], "{what}: a process survived");
    assert_eq!(h.states(), [Stopped, Stopped], "{what}");
    let launched = h.launcher.attempts().len();
    pass(Duration::from_mins(5)).await;
    assert_eq!(h.launcher.attempts().len(), launched, "{what}");
    assert_eq!(h.states(), [Stopped, Stopped], "{what}");
    h.assert_nothing_runs();
    let metrics = tokio::runtime::Handle::current().metrics();
    eventually("every task ended", || metrics.num_alive_tasks() == 0).await;
}

/// `abort` lands while a runner is in the launcher: the engine comes into being after `abort`
/// looked for processes to kill. It is killed too, and at once though it ignores `terminate`:
/// a dropped api waits for no grace, and nobody is left to wait for one.
#[tokio::test(start_paused = true)]
async fn abort_as_an_engine_is_launched_kills_it_too() {
    let h = Harness::new();
    for engine in ENGINES {
        h.launcher
            .default_to(engine, Plan::ready().ignoring_terminate());
    }
    let supervisor = Arc::downgrade(&h.supervisor);
    h.launcher.on_launched(move || {
        if let Some(supervisor) = supervisor.upgrade() {
            supervisor.abort();
        }
    });
    let began = Instant::now();

    h.start().await;

    assert_aborted(&h, began, "launched").await;
}

/// `abort` lands while an engine's health check is on its way back, whatever it answers: the
/// runner's step ends without marking the engine running, starting or failed.
#[tokio::test(start_paused = true)]
async fn abort_as_an_engine_answers_leaves_it_stopped() {
    for answers in [true, false] {
        let h = Harness::new();
        let plan = if answers {
            Plan::ready()
        } else {
            Plan::never_ready()
        };
        for engine in ENGINES {
            h.launcher.default_to(engine, plan.ignoring_terminate());
        }
        let supervisor = Arc::downgrade(&h.supervisor);
        h.probe.on_asked(move || {
            if let Some(supervisor) = supervisor.upgrade() {
                supervisor.abort();
            }
        });
        let began = Instant::now();

        h.start().await;

        assert_aborted(&h, began, if answers { "healthy" } else { "not yet" }).await;
    }
}

// ---------------------------------------------------------------- a start that cannot be

/// Review Focus 6: a preset file that cannot be written (a full disk, a read-only data folder)
/// stops the api's start with the reason, as Python's exception did. Nothing is launched.
#[tokio::test(start_paused = true)]
async fn an_unwritable_preset_stops_the_start() {
    let outside = tempfile::tempdir().expect("a folder");
    let not_a_folder = outside.path().join("data");
    std::fs::write(&not_a_folder, b"a file where the data folder should be").expect("a file");
    let h = Harness::with(Options {
        run_dir: Some(not_a_folder.join("run")),
        ..Options::default()
    });

    let refused = within("start", h.supervisor.start()).await;
    pass(Duration::from_mins(2)).await;

    let reason = refused.expect_err("the start goes on without its preset");
    assert_ne!(reason.trim(), "");
    assert_eq!(h.launcher.attempts(), []);
    assert!(h.states().iter().all(|state| *state != Running));
    h.finish().await;
}

/// The models cannot be read (the settings database fails): the api does not start.
#[tokio::test(start_paused = true)]
async fn models_that_cannot_be_read_stop_the_start() {
    let h = Harness::new();
    h.models.fail_storage();

    let refused = within("start", h.supervisor.start()).await;
    pass(Duration::from_mins(2)).await;

    let reason = refused.expect_err("the start goes on without its models");
    assert_ne!(reason.trim(), "");
    assert_eq!(h.launcher.attempts(), []);
    assert_eq!(h.states(), [Stopped, Stopped]);
    h.finish().await;
}

// ---------------------------------------------------------------- logs

/// The runner's failures are logged where the api logs (a spawned task carries the subscriber),
/// one warning per failure, and the router's key is in none of them.
#[tokio::test(start_paused = true)]
async fn failures_are_logged_as_warnings_without_the_key() {
    let (key, logs) = capture(async {
        let h = Harness::new();
        h.launcher.default_to(Router, Launch::fails(EXEC_FORMAT));
        h.launcher.default_to(Recognition, Plan::exits(127));
        h.start().await;
        h.failed(Router).await;
        h.failed(Recognition).await;
        h.finish().await;
        h.supervisor.router_key().to_owned()
    })
    .await;

    let lines = logs.lines();
    let warnings = lines.iter().filter(|line| line.level == "WARN").count();
    assert!(warnings >= 2 * GIVE_UP_FAILURES, "{lines:#?}");
    assert!(lines.iter().all(|line| !line.text.contains(&key)));
}

/// Another recognition model on disk is no reason to restart on its own: nothing reads the
/// models after `start` until a request or `models_changed` says so.
#[tokio::test(start_paused = true)]
async fn the_models_are_read_once_by_start() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;

    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    h.crash(Recognition, 1);
    h.relaunched(Recognition, 2).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.models.calls(), 1);
    assert_eq!(h.attempts(Recognition)[1].argv, h.whisper_argv(&small_en()));
    h.finish().await;
}
