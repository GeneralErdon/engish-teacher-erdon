//! `EngineSupervisor::ensure` and `models_changed`, `local_engine_models` and the ensured speech
//! adapters (`vt_api::services::engines`): engines started on demand and on model changes, as the
//! Python api's `services/api/src/vt_api/services/engines.py` does. `engine_supervisor` covers
//! running, restarting, giving up and closing.
//!
//! The first tests translate those of `tests/unit/test_engine_supervisor.py` that call `ensure`
//! or `models_changed`, then the sections "the models folder" and "the ensured adapters" of
//! `tests/unit/test_local_wiring.py` and its two health-question tests. They keep Python's names
//! (without the `test_` prefix, and `close` for `aclose`). The fakes are in `local_support`, on
//! tokio's paused clock.
//!
//! What differs from the Python tests, on purpose:
//! - **Messages are exact:** the app shows a request's error, an engine's status and
//!   `why_not_running`.
//! - **`EngineUnavailable` is a `ProviderError`** whose reason is `Unavailable`: Rust has one
//!   error type where Python had a subclass.
//! - **A cancelled request is a dropped future.** Python cancelled a task; here `ensure` is also
//!   dropped by a timeout, and dropped where no runtime is.
//! - **The contract's names.** Python compared the domain's literals with the contract's; here
//!   the domain uses the contract's enums, so the test pins their wire names and order.
//!
//! The rest are new:
//! - Review Focus 6: `an_unwritable_preset_keeps_the_running_router`;
//! - Review Focus 5: `close_racing_ensure_models_changed_and_restarts`, on four threads and the
//!   real clock, and `requests_at_the_give_up_all_end`: on several threads a request can land
//!   between an engine's last attempt and its give-up, and must still end;
//! - a dropped `ensure`: its process stopped before the next request starts another, a `close`
//!   that waits for that stop, and a drop where no runtime is;
//! - `models_changed` when the models cannot be read (`ModelsError::Closing` and `Storage`);
//! - `models_changed` returns once each engine it restarted has made its first attempt;
//! - the `Engines` port, which the local-mode services take;
//! - the refusals of `ensure`, word for word;
//! - `abort` in every phase of a request or a model change, and racing them on four threads;
//! - on four threads: requests racing a model change all get the new engine, and requests
//!   dropped at any moment leave one engine;
//! - overlapping model changes serve what was read last;
//! - Python's rule that a request's one more try does not empty the ten minutes.

mod local_support;
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use local_support::{
    COMMIT, ENGINES, EXEC_FORMAT, Events, FolderFiles, Harness, InnerStt, InnerTts, Launch,
    NO_MODEL, Plan, assert_gap, base_en, chat, eventually, everything, failed, kokoro, models_dir,
    only, pass, ready, repo_folder, router_only, serving, small_en, status, turns, unwritable_chat,
    within,
};
use support::capture;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vt_api::domain::engines::{GIVE_UP_FAILURES, RouterModel, router_preset};
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::local_models::LOCAL_CHAT;
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, KOKORO_ALIAS, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE,
    SpeechError, VoiceChoice, split_model_id,
};
use vt_api::ports::engines::Engines;
use vt_api::ports::speech::{GpuSpeechToText as _, SpeechToText as _, TextToSpeech as _};
use vt_api::services::engines::{
    EngineModels, EnsuredGpuSpeechToText, EnsuredTextToSpeech, local_engine_models,
};
use vt_contracts::local::EngineName::{Recognition, Router};
use vt_contracts::local::EngineState::{Failed, Running, Starting, Stopped};
use vt_contracts::local::{EngineName, EngineState};
use vt_contracts::speech::ModelStatus;

/// How much later than its backoff a restart may come: one health poll, with room.
const SLACK_S: f64 = 0.5;

fn unavailable(message: impl Into<String>) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Unavailable,
        message: message.into(),
    }
}

fn closing(engine: EngineName) -> ProviderError {
    unavailable(format!(
        "The {engine} engine is stopped: the api is closing."
    ))
}

fn preset(models: &[RouterModel]) -> String {
    router_preset(models).expect("a preset")
}

/// How a call caught by `close` ended.
type End = Result<(), ProviderError>;

async fn ensure(h: &Harness, engine: EngineName) -> End {
    within("ensure", h.supervisor.ensure(engine)).await
}

async fn models_changed(h: &Harness) {
    within("models_changed", h.supervisor.models_changed()).await;
}

/// A request for `engine`, on its own task.
fn ensuring(h: &Harness, engine: EngineName) -> JoinHandle<End> {
    let supervisor = Arc::clone(&h.supervisor);
    tokio::spawn(async move { supervisor.ensure(engine).await })
}

/// A model change, on its own task.
fn changing(h: &Harness) -> JoinHandle<End> {
    let supervisor = Arc::clone(&h.supervisor);
    tokio::spawn(async move {
        supervisor.models_changed().await;
        Ok(())
    })
}

async fn ended(call: JoinHandle<End>) -> End {
    within("the call in progress", call)
        .await
        .expect("it neither panicked nor was aborted")
}

/// `engine`'s binary cannot start until it is given up, then its launches follow `then`.
async fn given_up(h: &Harness, engine: EngineName, then: impl Into<Launch>) {
    let mut launches = vec![Launch::fails(EXEC_FORMAT); GIVE_UP_FAILURES];
    launches.push(then.into());
    h.launcher.plan(engine, launches);
    h.start().await;
    h.failed(engine).await;
    pass(Duration::from_mins(2)).await;
    assert_eq!(h.attempts(engine).len(), GIVE_UP_FAILURES);
}

fn alive(h: &Harness, engine: EngineName) -> usize {
    h.launcher
        .launched(engine)
        .iter()
        .filter(|process| process.alive())
        .count()
}

// ---------------------------------------------------------------- restarts, with requests

/// After a crash, after `models_changed` (another model), and after a given-up engine's
/// `ensure`: the same working folder, a relative path each time.
#[tokio::test(start_paused = true)]
async fn recognition_keeps_its_working_folder_across_restarts() {
    let h = Harness::rooted();
    let snapshot = Path::new("models--ggerganov--whisper.cpp")
        .join("snapshots")
        .join("5359861c739e955e79d9a303bcbc");
    let (small, base) = (
        snapshot.join("ggml-small.en-q8_0.bin"),
        snapshot.join("ggml-base.en-q8_0.bin"),
    );
    h.models.set(serving(
        &[kokoro(), chat()],
        Some(models_dir().join(&small)),
    ));
    h.start().await;
    h.running(&ENGINES).await;

    h.crash(Recognition, 1);
    h.relaunched(Recognition, 2).await;
    h.models
        .set(serving(&[kokoro(), chat()], Some(models_dir().join(&base))));
    models_changed(&h).await;
    h.relaunched(Recognition, 3).await;
    for launches in 4..GIVE_UP_FAILURES + 4 {
        h.crash(Recognition, 1);
        if launches < GIVE_UP_FAILURES + 3 {
            h.relaunched(Recognition, launches).await;
        }
    }
    h.failed(Recognition).await;
    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    let attempts = h.attempts(Recognition);
    assert_eq!(attempts.len(), GIVE_UP_FAILURES + 3);
    for (number, attempt) in attempts.iter().enumerate() {
        assert_eq!(attempt.cwd, Some(models_dir()));
        assert!(
            attempt.argv[1..]
                .iter()
                .all(|argument| argument.to_str().is_some_and(str::is_ascii))
        );
        let model = if number < 2 { &small } else { &base };
        assert_eq!(attempt.argv, h.whisper_argv(model), "launch {}", number + 1);
    }
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ports_and_key_are_fixed_for_the_api_life() {
    let h = Harness::new();
    // Chosen once, when the supervisor is made, before anything starts: one port per engine.
    assert_eq!(h.ports.given().len(), 2);
    assert_eq!(h.keys.given(), [h.supervisor.router_key()]);
    let urls = ENGINES.map(|engine| h.supervisor.base_url(engine));
    let mut sorted = urls.to_vec();
    sorted.sort();
    assert_eq!(
        sorted,
        h.ports
            .given()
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
    h.models.set(serving(&[kokoro()], Some(small_en())));
    models_changed(&h).await;
    h.relaunched(Router, 3).await;

    assert_eq!(ENGINES.map(|engine| h.supervisor.base_url(engine)), urls);
    assert_eq!(h.supervisor.router_key(), h.keys.given()[0]);
    assert_eq!((h.ports.given().len(), h.keys.given().len()), (2, 1));
    let router = h.attempts(Router);
    assert_eq!(router.len(), 3);
    for attempt in router {
        assert_eq!(
            (attempt.argv, attempt.env),
            (h.router_argv(), h.router_env())
        );
    }
    let recognition = h.attempts(Recognition);
    assert_eq!(recognition.len(), 2);
    for attempt in recognition {
        assert_eq!(attempt.argv, h.whisper_argv(&small_en()));
    }
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn five_failures_in_ten_minutes_give_up() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    for launches in 2..=GIVE_UP_FAILURES {
        h.crash(Router, 1);
        h.relaunched(Router, launches).await;
    }
    h.crash(Router, 1); // the fifth failure, within a minute
    h.failed(Router).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES); // no sixth start
    assert_eq!(h.status_of(Router), failed(Router, h.exited(Router, 1)));

    // The next request that needs it tries again.
    assert_eq!(ensure(&h, Router).await, Ok(()));

    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(h.status_of(Router), status(Router, Running));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_binary_that_cannot_start_is_retried_after_1_2_4_and_8_seconds() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.models.set(serving(&[kokoro()], Some(small_en())));

    models_changed(&h).await; // recognition was downloaded
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;

    let attempts = h.attempts(Recognition);
    assert_eq!(attempts.len(), GIVE_UP_FAILURES);
    for (pair, backoff) in attempts.windows(2).zip([1.0, 2.0, 4.0, 8.0]) {
        assert_gap("a restart", pair[1].at - pair[0].at, backoff, SLACK_S);
    }
    assert_eq!(
        h.status_of(Recognition),
        failed(Recognition, h.could_not_start(Recognition, EXEC_FORMAT))
    );
    h.finish().await;
}

/// The preset cannot quote a `;`: the router is `failed` with the preset's own message, without
/// a launch and without retrying; the api still starts.
#[tokio::test(start_paused = true)]
async fn a_model_path_the_preset_cannot_hold_fails_the_router() {
    let h = Harness::new();
    let refused = router_preset(&[kokoro(), unwritable_chat()])
        .expect_err("the preset holds a `;`")
        .to_string();
    h.models
        .set(serving(&[kokoro(), unwritable_chat()], Some(small_en())));

    h.start().await;
    h.failed(Router).await;
    h.running(&[Recognition]).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Router), []);
    assert_eq!(h.status_of(Router), failed(Router, refused.clone()));
    assert_eq!(h.supervisor.why_not_running(Router), refused);
    assert!(h.models.calls() <= 2); // not read again and again
    assert_eq!(ensure(&h, Router).await, Err(unavailable(refused)));
    assert_eq!(h.attempts(Router), []);

    h.models.set(everything()); // the learner moved the data folder
    models_changed(&h).await;
    h.running(&[Router]).await;

    let router = only(&h.attempts(Router));
    assert_eq!(router.preset, Some(preset(&everything().router)));
    assert_eq!(h.launches(), (1, 1)); // recognition untouched
    h.finish().await;
}

/// After the give-up, each request that needs the engine costs one start, and gets the message
/// that names the binary and the log.
#[tokio::test(start_paused = true)]
async fn every_request_for_a_broken_engine_tries_once_never_in_a_loop() {
    let h = Harness::new();
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.start().await;
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;
    let message = h.could_not_start(Recognition, EXEC_FORMAT);

    for request in 1..=3 {
        assert_eq!(
            ensure(&h, Recognition).await,
            Err(unavailable(message.clone()))
        );
        assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + request);
    }
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 3);
    assert_eq!(h.status_of(Recognition), failed(Recognition, message));
    h.finish().await;
}

// ---------------------------------------------------------------- models change

#[tokio::test(start_paused = true)]
async fn models_changed_rewrites_the_preset_and_restarts_the_router_only_when_it_changed() {
    let h = Harness::new();
    h.models.set(serving(&[kokoro()], Some(small_en())));
    h.start().await;
    h.running(&ENGINES).await;
    let (router, recognition) = (h.launcher.latest(Router), h.launcher.latest(Recognition));
    let calls = h.models.calls();

    models_changed(&h).await; // nothing new
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.models.calls(), calls + 1); // it read them again
    assert_eq!(h.preset(), preset(&[kokoro()]));
    assert_eq!(h.launches(), (1, 1));
    assert_eq!(
        (router.terminated_at(), recognition.terminated_at()),
        (None, None)
    );

    h.models.set(serving(&[kokoro(), chat()], Some(small_en()))); // a chat model
    models_changed(&h).await;
    h.relaunched(Router, 2).await;

    assert_eq!(h.preset(), preset(&[kokoro(), chat()]));
    let attempts = h.attempts(Router);
    // Rewritten before the new router read it.
    assert_eq!(attempts[1].preset, Some(preset(&[kokoro(), chat()])));
    assert_eq!(
        (&attempts[1].argv, &attempts[1].env),
        (&attempts[0].argv, &attempts[0].env)
    );
    assert!(router.terminated_at().is_some());
    assert!(!router.alive());
    assert_eq!(h.attempts(Recognition).len(), 1); // recognition untouched
    assert!(recognition.alive());
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn models_changed_starts_recognition_after_a_download() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    h.models.set(serving(&[kokoro()], Some(small_en())));
    models_changed(&h).await;
    h.running(&[Recognition]).await;

    let recognition = only(&h.attempts(Recognition));
    assert_eq!(recognition.argv, h.whisper_argv(&small_en()));
    assert_eq!(recognition.log_file, h.log_file(Recognition));
    assert_eq!(h.attempts(Router).len(), 1); // the same preset: the router keeps running
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn models_changed_restarts_recognition_on_another_model() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    let old = h.launcher.latest(Recognition);

    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    models_changed(&h).await;
    h.relaunched(Recognition, 2).await;

    assert_eq!(h.attempts(Recognition)[1].argv, h.whisper_argv(&base_en()));
    assert!(old.terminated_at().is_some());
    assert!(!old.alive());
    assert_eq!(h.attempts(Router).len(), 1);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn models_changed_stops_recognition_when_its_model_is_removed() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    let old = h.launcher.latest(Recognition);

    h.models.set(serving(&[kokoro(), chat()], None));
    models_changed(&h).await;
    eventually("recognition stopped", || h.state(Recognition) == Stopped).await;
    pass(Duration::from_mins(2)).await;

    assert!(!old.alive());
    assert_eq!(h.attempts(Recognition).len(), 1); // a stop is not a crash: no restart
    assert_eq!(h.status_of(Recognition), status(Recognition, Stopped));
    assert_eq!(h.supervisor.why_not_running(Recognition), NO_MODEL);
    assert_eq!(ensure(&h, Recognition).await, Err(unavailable(NO_MODEL)));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn restarts_for_new_models_are_not_failures() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    for launches in 2..GIVE_UP_FAILURES + 3 {
        // Six model changes in a minute.
        let models = if launches % 2 == 0 {
            vec![kokoro(), chat()]
        } else {
            vec![kokoro()]
        };
        h.models.set(serving(&models, None));
        models_changed(&h).await;
        h.relaunched(Router, launches).await;
    }

    pass(Duration::from_mins(2)).await;
    assert_eq!(h.attempts(Router).len(), GIVE_UP_FAILURES + 2);
    assert_eq!(h.status_of(Router), status(Router, Running));
    h.finish().await;
}

/// A restart for new models forgets the failures before it: four crashes, a model change, then
/// four more crashes are not five failures.
#[tokio::test(start_paused = true)]
async fn a_restart_for_new_models_forgets_the_failures_before_it() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    for launches in 2..=GIVE_UP_FAILURES {
        h.crash(Router, 1);
        h.relaunched(Router, launches).await;
    }

    h.models.set(serving(&[kokoro(), chat()], None));
    models_changed(&h).await;
    h.relaunched(Router, GIVE_UP_FAILURES + 1).await;
    for launches in GIVE_UP_FAILURES + 2..=2 * GIVE_UP_FAILURES {
        h.crash(Router, 1);
        h.relaunched(Router, launches).await;
    }

    assert_eq!(h.status_of(Router), status(Router, Running));
    h.finish().await;
}

/// Never two routers on one port: the old one is gone before the new one launches.
#[tokio::test(start_paused = true)]
async fn a_router_restart_kills_an_old_router_that_ignores_terminate() {
    let h = Harness::new();
    h.models.set(router_only());
    h.launcher
        .plan(Router, [Plan::ready().ignoring_terminate()]);
    h.start().await;
    h.running(&[Router]).await;
    let old = h.launcher.latest(Router);

    h.models.set(serving(&[kokoro(), chat()], None));
    models_changed(&h).await;
    h.relaunched(Router, 2).await;

    let terminated_at = old.terminated_at().expect("asked to stop first");
    let killed_at = old.killed_at().expect("then killed");
    assert_gap("the grace", killed_at - terminated_at, 5.0, 1.0);
    assert!(killed_at <= h.attempts(Router)[1].at);
    assert!(!old.alive());
    assert_eq!(h.launcher.overlaps(), []);
    h.finish().await;
}

/// What was downloaded is served once `models_changed` returns: it waits for the first attempt
/// of each engine it restarted.
#[tokio::test(start_paused = true)]
async fn models_changed_returns_once_the_new_engines_have_made_their_first_attempt() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher.default_to(Router, Plan::ready_after(5));
    h.launcher.default_to(Recognition, Plan::ready_after(3));

    h.models.set(everything());
    models_changed(&h).await;

    // No waiting here: both answered their health checks before it returned.
    assert_eq!(h.states(), [Running, Running]);
    assert_eq!(h.launches(), (2, 1));
    h.finish().await;
}

/// A first attempt that fails ends the wait: `models_changed` does not wait for the give-up.
#[tokio::test(start_paused = true)]
async fn models_changed_does_not_wait_for_an_engine_that_cannot_start() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    let before = Instant::now();

    h.models.set(serving(&[kokoro()], Some(small_en())));
    models_changed(&h).await;

    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(h.attempts(Recognition).len(), 1);
    assert_eq!(h.status_of(Recognition), status(Recognition, Starting));
    let why = format!(
        "{} Starting it again.",
        h.could_not_start(Recognition, EXEC_FORMAT)
    );
    turns(10).await;
    assert_eq!(h.supervisor.why_not_running(Recognition), why);
    assert_eq!(h.attempts(Recognition).len(), 1); // the backoff: no second launch yet
    h.finish().await;
}

/// A model change restarts recognition only when its model changed, or when it is stopped: a
/// given-up engine on the same model is left to the next request that needs it.
#[tokio::test(start_paused = true)]
async fn models_changed_leaves_a_given_up_engine_whose_model_is_the_same() {
    let h = Harness::new();
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.start().await;
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;

    models_changed(&h).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES);
    assert_eq!(h.state(Recognition), Failed);
    h.finish().await;
}

// ---------------------------------------------------------------- ensure

#[tokio::test(start_paused = true)]
async fn ensure_retries_a_given_up_engine_once() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready_after(2)).await;

    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    // It returns once the engine answers its health check, and the failure is forgotten.
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(h.status_of(Recognition), status(Recognition, Running));
    h.finish().await;
}

/// The engine a request started is watched like any other: a crash restarts it.
#[tokio::test(start_paused = true)]
async fn an_engine_started_by_a_request_is_restarted_when_it_crashes() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready()).await;
    assert_eq!(ensure(&h, Recognition).await, Ok(()));
    pass(Duration::from_mins(11)).await; // the failures before are out of the window

    let crashed_at = h.crash(Recognition, 1);
    h.relaunched(Recognition, GIVE_UP_FAILURES + 2).await;

    let restart = h.attempts(Recognition)[GIVE_UP_FAILURES + 1].at - crashed_at;
    assert_gap("the restart", restart, 1.0, SLACK_S);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ensure_gives_a_given_up_engine_only_one_more_try() {
    let h = Harness::new();
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.start().await;
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;

    let refused = ensure(&h, Recognition).await;
    pass(Duration::from_mins(2)).await;

    let message = h.could_not_start(Recognition, EXEC_FORMAT);
    assert_eq!(refused, Err(unavailable(message.clone())));
    // Not a new round of backoff.
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(h.status_of(Recognition), failed(Recognition, message));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ensure_raises_engine_unavailable() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;

    // No recognition model installed.
    assert_eq!(ensure(&h, Recognition).await, Err(unavailable(NO_MODEL)));
    assert_eq!(h.attempts(Recognition), []);
    assert_eq!(ensure(&h, Router).await, Ok(())); // a running engine is simply there
    assert_eq!(h.attempts(Router).len(), 1);
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ensure_waits_for_an_engine_that_is_starting() {
    let h = Harness::new();
    h.launcher.default_to(Recognition, Plan::ready_after(20));
    h.start().await;
    eventually("recognition probed", || h.probe.count_of(Recognition) >= 3).await;

    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    assert_eq!(h.state(Recognition), Running);
    assert_eq!(h.attempts(Recognition).len(), 1); // the start in progress, not a second one
    h.finish().await;
}

/// A request for an engine whose first start fails gets that attempt's error, not a wait for
/// the give-up.
#[tokio::test(start_paused = true)]
async fn ensure_raises_the_error_of_the_start_it_waited_for() {
    let h = Harness::new();
    h.launcher
        .plan(Recognition, [Launch::from(Plan::never_ready())]);
    h.start().await;
    eventually("recognition probed", || h.probe.count_of(Recognition) >= 3).await;

    let refused = ensure(&h, Recognition).await;

    assert_eq!(refused, Err(unavailable(h.did_not_answer(Recognition))));
    assert_eq!(h.attempts(Recognition).len(), 1);
    h.relaunched(Recognition, 2).await; // the engine's own restart goes on
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn concurrent_ensures_start_a_given_up_engine_once() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready_after(3)).await;

    let third = ensuring(&h, Recognition);
    let (first, second) = tokio::join!(ensure(&h, Recognition), ensure(&h, Recognition));

    assert_eq!(
        (first, second, ended(third).await),
        (Ok(()), Ok(()), Ok(()))
    );
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(h.state(Recognition), Running);
    h.finish().await;
}

/// `EngineUnavailable` in Python: a `ProviderError` whose reason is `unavailable`, and whose
/// text is its message.
#[tokio::test(start_paused = true)]
async fn engine_unavailable_is_a_provider_error() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;

    let error = ensure(&h, Recognition)
        .await
        .expect_err("no recognition model");

    assert_eq!(error.reason, ProviderErrorReason::Unavailable);
    assert_eq!(error.message, NO_MODEL);
    assert_eq!(error.to_string(), error.message);
    h.finish().await;
}

#[test]
fn the_contract_names_the_engines_and_states_of_the_domain() {
    assert_eq!(ENGINES.map(EngineName::as_str), ["router", "recognition"]);
    assert_eq!(
        [Stopped, Starting, Running, Failed].map(EngineState::as_str),
        ["stopped", "starting", "running", "failed"]
    );
}

#[tokio::test(start_paused = true)]
async fn status_lists_the_router_then_recognition() {
    let h = Harness::new();

    let engines: Vec<EngineName> = h.supervisor.status().iter().map(|s| s.engine).collect();

    assert_eq!(engines, ENGINES);
    h.finish().await;
}

// ---------------------------------------------------------------- audit: ensure

#[tokio::test(start_paused = true)]
async fn ensure_cuts_a_backoff_short() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    let crashed_at = h.crash(Router, 1);
    eventually("the backoff began", || h.state(Router) == Starting).await;

    assert_eq!(ensure(&h, Router).await, Ok(()));

    assert_eq!(h.status_of(Router), status(Router, Running));
    let attempts = h.attempts(Router);
    assert_eq!(attempts.len(), 2);
    assert!(
        attempts[1].at - crashed_at < Duration::from_millis(100),
        "the request waited for the backoff"
    );
    pass(Duration::from_mins(2)).await;
    assert_eq!(h.attempts(Router).len(), 2); // the backoff it cut launches nothing later
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn ensure_during_a_backoff_raises_the_error_of_the_attempt_it_woke() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher.plan(Router, [Launch::fails(EXEC_FORMAT)]); // the attempt ensure wakes
    h.crash(Router, 1);
    eventually("the backoff began", || h.state(Router) == Starting).await;

    let refused = ensure(&h, Router).await;

    assert_eq!(
        refused,
        Err(unavailable(h.could_not_start(Router, EXEC_FORMAT)))
    );
    assert_eq!(h.attempts(Router).len(), 2); // the attempt it woke, only
    h.relaunched(Router, 3).await; // the backoff goes on, and the next launch runs
    let attempts = h.attempts(Router);
    assert_gap(
        "the next backoff",
        attempts[2].at - attempts[1].at,
        2.0,
        SLACK_S,
    );
    h.finish().await;
}

/// The request that asked for the engine goes away (the learner closed the conversation) while
/// the one more try waits for health. The engine must not be left half-started: no process
/// nobody watches, no second one on the same port when the next request asks.
#[tokio::test(start_paused = true)]
async fn a_cancelled_ensure_leaves_no_engine_behind() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready_after(50)).await;
    let before = h.status_of(Recognition);
    let probed = h.probe.count_of(Recognition);
    let request = ensuring(&h, Recognition);
    eventually("the try waits", || {
        h.probe.count_of(Recognition) >= probed + 2
    })
    .await;

    request.abort();
    assert!(request.await.expect_err("aborted").is_cancelled());
    eventually("its process stopped", || alive(&h, Recognition) == 0).await;
    eventually("the state as it was", || h.status_of(Recognition) == before).await;
    pass(Duration::from_mins(2)).await;
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(h.status_of(Recognition), before);

    assert_eq!(ensure(&h, Recognition).await, Ok(())); // the next request

    assert_eq!(h.state(Recognition), Running);
    assert_eq!(alive(&h, Recognition), 1);
    assert_eq!(h.launcher.overlaps(), []);
    h.finish().await;
}

/// The same, for a request dropped where it waits (a timeout around it, a `select!`): no task
/// is aborted, the future just goes.
#[tokio::test(start_paused = true)]
async fn a_dropped_ensure_stops_its_process() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready()).await;
    let before = h.status_of(Recognition);

    let gone = tokio::time::timeout(Duration::from_secs(2), h.supervisor.ensure(Recognition)).await;

    assert!(gone.is_err(), "the engine never answers");
    eventually("its process stopped", || alive(&h, Recognition) == 0).await;
    eventually("the state as it was", || h.status_of(Recognition) == before).await;
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    h.launcher.default_to(Recognition, Plan::ready());
    assert_eq!(ensure(&h, Recognition).await, Ok(()));
    assert_eq!(alive(&h, Recognition), 1);
    assert_eq!(h.launcher.overlaps(), []);
    h.finish().await;
}

/// The next request does not start the engine while the dropped one's process is still on its
/// way out (it ignores `terminate`): never two on one port.
#[tokio::test(start_paused = true)]
async fn a_request_right_after_a_dropped_one_waits_for_its_process_to_go() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;
    h.launcher.default_to(Recognition, Plan::ready());

    let gone = tokio::time::timeout(Duration::from_secs(2), h.supervisor.ensure(Recognition)).await;
    assert!(gone.is_err(), "the engine never answers");
    let old = h.launcher.latest(Recognition);
    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    assert_eq!(h.launcher.overlaps(), []);
    assert!(!old.alive());
    let killed_at = old.killed_at().expect("killed after its grace");
    assert_gap(
        "the grace",
        killed_at - old.terminated_at().expect("asked to stop first"),
        5.0,
        1.0,
    );
    let attempts = h.attempts(Recognition);
    assert_eq!(attempts.len(), GIVE_UP_FAILURES + 2);
    assert!(killed_at <= attempts[GIVE_UP_FAILURES + 1].at);
    assert_eq!(alive(&h, Recognition), 1);
    assert_eq!(h.state(Recognition), Running);
    h.finish().await;
}

/// The stop of a dropped request's process may take its grace (the engine ignores `terminate`).
/// A `close` right after the drop waits for it: no process is left when it returns.
#[tokio::test(start_paused = true)]
async fn close_waits_for_the_stop_of_a_dropped_ensure() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;

    let gone = tokio::time::timeout(Duration::from_secs(2), h.supervisor.ensure(Recognition)).await;
    assert!(gone.is_err(), "the engine never answers");
    h.close_now().await;

    assert_eq!(h.launcher.launched(Recognition).len(), 1);
    h.finish().await;
}

/// A request dropped where no runtime is (the api's last moments): its process is killed on the
/// spot, and nothing panics.
#[test]
fn an_ensure_dropped_outside_a_runtime_kills_its_process() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("a runtime");
    let h = runtime.block_on(async {
        let h = Harness::new();
        given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;
        h
    });
    let supervisor = Arc::clone(&h.supervisor);
    let mut request = Box::pin(supervisor.ensure(Recognition));
    runtime.block_on(async {
        let probed = h.probe.count_of(Recognition);
        while h.probe.count_of(Recognition) < probed + 2 {
            assert!(futures::poll!(request.as_mut()).is_pending());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let process = h.launcher.latest(Recognition);
    assert!(process.alive());

    drop(request);

    assert!(!process.alive(), "the dropped request left its process");
    runtime.block_on(async {
        h.launcher.default_to(Recognition, Plan::ready());
        assert_eq!(ensure(&h, Recognition).await, Ok(()));
        assert_eq!(alive(&h, Recognition), 1);
        h.finish().await;
    });
}

/// While a new recognition model replaces the old one, the engine is not `running`: a request
/// then waits for the new process instead of using the one on its way out.
#[tokio::test(start_paused = true)]
async fn ensure_during_a_model_change_waits_for_the_new_engine() {
    let h = Harness::new();
    h.launcher
        .plan(Recognition, [Plan::ready().ignoring_terminate()]); // its stop takes 5 s
    h.start().await;
    h.running(&ENGINES).await;
    let old = h.launcher.latest(Recognition);
    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    let change = changing(&h);
    eventually("the old recognition asked to stop", || {
        old.terminated_at().is_some()
    })
    .await;

    assert_ne!(h.state(Recognition), Running);
    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    let new = h.launcher.latest(Recognition);
    assert_ne!(new.pid, old.pid);
    assert!(new.alive());
    assert!(!old.alive());
    assert_eq!(h.state(Recognition), Running);
    assert_eq!(ended(change).await, Ok(()));
    h.finish().await;
}

/// A request waits for recognition to start; meanwhile the learner picks another model. The
/// request gets the new engine, not an error.
#[tokio::test(start_paused = true)]
async fn an_ensure_waiting_for_a_start_survives_a_model_change() {
    let h = Harness::new();
    h.launcher.plan(Recognition, [Plan::never_ready()]); // the first one never answers
    h.start().await;
    eventually("recognition starting", || {
        h.probe.count_of(Recognition) >= 2
    })
    .await;
    let request = ensuring(&h, Recognition);
    eventually("the request waits", || h.probe.count_of(Recognition) >= 4).await;

    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    models_changed(&h).await;

    assert_eq!(ended(request).await, Ok(()));
    assert_eq!(h.state(Recognition), Running);
    let attempts = h.attempts(Recognition);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1].argv, h.whisper_argv(&base_en()));
    h.finish().await;
}

// ---------------------------------------------------------------- audit: models change

#[tokio::test(start_paused = true)]
async fn a_running_router_stops_when_a_new_model_path_cannot_be_written() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    let old = h.launcher.latest(Router);
    let refused = router_preset(&[kokoro(), unwritable_chat()])
        .expect_err("the preset holds a `;`")
        .to_string();
    h.models.set(serving(&[kokoro(), unwritable_chat()], None));

    models_changed(&h).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.status_of(Router), failed(Router, refused.clone()));
    assert!(!old.alive());
    assert_eq!(h.attempts(Router).len(), 1);
    assert_eq!(ensure(&h, Router).await, Err(unavailable(refused)));
    assert_eq!(h.attempts(Router).len(), 1);

    h.models.set(router_only()); // the model is removed: the preset the router had before
    models_changed(&h).await;
    h.relaunched(Router, 2).await;

    assert_eq!(h.attempts(Router)[1].preset, Some(preset(&[kokoro()])));
    h.finish().await;
}

/// Review Focus 6: a preset file that cannot be written on a model change (a full disk, a
/// read-only data folder). The running router is kept, with a warning, and the change is tried
/// again at the next one.
#[tokio::test(start_paused = true)]
async fn an_unwritable_preset_keeps_the_running_router() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    let old = h.launcher.latest(Router);
    // A folder where the file was: neither writing it nor renaming another over it works.
    std::fs::remove_file(h.preset_file()).expect("the preset removed");
    std::fs::create_dir(h.preset_file()).expect("a folder in its place");
    h.models.set(serving(&[kokoro(), chat()], None));

    let ((), logs) = capture(async {
        models_changed(&h).await;
        pass(Duration::from_mins(2)).await;
    })
    .await;

    assert!(old.alive());
    assert_eq!(old.terminated_at(), None);
    assert_eq!(h.attempts(Router).len(), 1);
    assert_eq!(h.status_of(Router), status(Router, Running));
    assert_eq!(ensure(&h, Router).await, Ok(()));
    let lines = logs.lines();
    assert!(lines.iter().any(|line| line.level == "WARN"), "{lines:#?}");

    // The next change, with the same models: it writes the preset it could not write before.
    std::fs::remove_dir(h.preset_file()).expect("the folder removed");
    models_changed(&h).await;
    h.relaunched(Router, 2).await;

    assert_eq!(h.preset(), preset(&[kokoro(), chat()]));
    assert_eq!(
        h.attempts(Router)[1].preset,
        Some(preset(&[kokoro(), chat()]))
    );
    assert!(!old.alive());
    h.finish().await;
}

/// A preset write that fails on a model change leaves no file the supervisor can trust (a full
/// disk truncates it before the write fails), so the next change writes its preset even when it
/// is the one the router had before the failure (the change undone: the model removed again);
/// otherwise the kept router, restarted, reads a broken preset. Here the failed write leaves no
/// file at all: the folder that stood in its place, which no write gets past, is removed.
#[tokio::test(start_paused = true)]
async fn a_change_back_after_a_failed_preset_write_rewrites_the_preset() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    std::fs::remove_file(h.preset_file()).expect("the preset removed");
    std::fs::create_dir(h.preset_file()).expect("a folder in its place");
    h.models.set(serving(&[kokoro(), chat()], None));
    models_changed(&h).await;
    pass(Duration::from_mins(2)).await;
    assert_eq!(
        h.attempts(Router).len(),
        1,
        "the running router was not kept"
    );
    std::fs::remove_dir(h.preset_file()).expect("the folder removed");

    h.models.set(router_only()); // back to the models the router serves
    models_changed(&h).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(
        std::fs::read_to_string(h.preset_file()).ok(),
        Some(preset(&[kokoro()])),
        "the change back did not rewrite the preset the failed write broke"
    );
    // The router crashes: its restart reads that preset.
    h.running(&[Router]).await;
    let launches = h.attempts(Router).len();
    h.crash(Router, 1);
    h.relaunched(Router, launches + 1).await;
    assert_eq!(
        h.attempts(Router)
            .last()
            .and_then(|attempt| attempt.preset.clone()),
        Some(preset(&[kokoro()]))
    );
    h.finish().await;
}

/// A preset write that fails midway, as on a full disk: `/dev/full` stands where the file is, so
/// opening and truncating it work and the write fails with `ENOSPC`. Whatever the change then
/// does (the new preset written beside and moved over the file, or the change refused), the file
/// the router reads at its next start is a whole preset, the old or the new one, never what a
/// write through the file in place left (on a real disk: an empty or partial file). The router,
/// crashed, restarts on it.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_preset_write_that_fails_midway_leaves_the_router_a_whole_preset() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    std::fs::remove_file(h.preset_file()).expect("the preset removed");
    std::os::unix::fs::symlink("/dev/full", h.preset_file()).expect("a full disk in its place");
    h.models.set(serving(&[kokoro(), chat()], None));

    models_changed(&h).await;
    pass(Duration::from_mins(2)).await;

    let file = std::fs::symlink_metadata(h.preset_file()).expect("the preset's entry");
    // Checked before it is read: reading `/dev/full` never ends.
    assert!(
        !file.file_type().is_symlink(),
        "the preset was written in place, through the file: a write that fails midway (a full \
         disk) leaves the router's preset truncated"
    );
    let wholes = [preset(&[kokoro()]), preset(&[kokoro(), chat()])];
    let written = h.preset();
    assert!(wholes.contains(&written), "a broken preset: {written:?}");
    h.running(&[Router]).await;
    let launches = h.attempts(Router).len();
    h.crash(Router, 1);
    h.relaunched(Router, launches + 1).await;
    let read = h
        .attempts(Router)
        .last()
        .and_then(|attempt| attempt.preset.clone());
    assert_eq!(read, Some(written));
    h.finish().await;
}

/// The speech service is already gone (the api is closing): `models_changed` returns at once and
/// touches nothing.
#[tokio::test(start_paused = true)]
async fn models_changed_returns_at_once_when_the_models_are_closing() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    h.models.fail_closing();
    let before = Instant::now();

    models_changed(&h).await;

    assert!(before.elapsed() < Duration::from_millis(100));
    pass(Duration::from_mins(2)).await;
    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Running, Running]);
    assert_eq!(h.preset(), preset(&everything().router));
    h.finish().await;
}

/// The models cannot be read (the settings database fails): the engines keep their models, and
/// a warning says so.
#[tokio::test(start_paused = true)]
async fn models_that_cannot_be_read_keep_the_engines_as_they_are() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    h.models.fail_storage();

    let ((), logs) = capture(async {
        models_changed(&h).await;
        pass(Duration::from_mins(2)).await;
    })
    .await;

    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Running, Running]);
    assert!(h.launcher.processes().iter().all(|process| process.alive()));
    assert_eq!(h.preset(), preset(&everything().router));
    let lines = logs.lines();
    assert!(lines.iter().any(|line| line.level == "WARN"), "{lines:#?}");

    // The next change that can be read is applied.
    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    models_changed(&h).await;
    h.relaunched(Recognition, 2).await;
    h.finish().await;
}

/// The local-mode services take the supervisor as `Engines`.
#[tokio::test(start_paused = true)]
async fn the_engines_port_is_the_supervisor() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    let engines: Arc<dyn Engines> = Arc::clone(&h.supervisor) as Arc<dyn Engines>;
    assert_eq!(engines.status(), h.supervisor.status());

    h.models.set(serving(&[kokoro()], Some(small_en())));
    within("models_changed", engines.models_changed()).await;
    h.running(&[Recognition]).await;

    assert_eq!(h.launches(), (1, 1));
    assert_eq!(
        engines.status(),
        [status(Router, Running), status(Recognition, Running)]
    );
    drop(engines);
    h.finish().await;
}

// ---------------------------------------------------------------- audit: close in every phase
//
// Anti-goal: "A process outlives the app". Whatever the supervisor is doing when the api ends,
// close leaves no process and no task, and nothing is launched after it.

/// `close` while `calls` are half-way, then `then()`, then the calls end. Returns how each ended
/// after checking that close left nothing behind.
async fn close_meanwhile(
    h: &Harness,
    calls: Vec<JoinHandle<End>>,
    then: impl FnOnce(),
) -> Vec<End> {
    let begun = h.launcher.attempts().len();
    h.close_now().await;
    then();
    let mut ends = Vec::new();
    for call in calls {
        ends.push(ended(call).await);
    }
    pass(Duration::from_mins(5)).await;
    assert_eq!(
        h.launcher.attempts().len(),
        begun,
        "an engine was launched after close"
    );
    h.finish().await; // nothing left running, nothing pending
    ends
}

#[track_caller]
fn assert_unavailable(end: &End) {
    let error = end
        .as_ref()
        .expect_err("the engine cannot run: the api is closing");
    assert_eq!(error.reason, ProviderErrorReason::Unavailable, "{error}");
    assert_ne!(error.message, "");
}

/// The rest of Python's `test_nothing_starts_after_aclose`.
#[tokio::test(start_paused = true)]
async fn nothing_is_ensured_or_changed_after_close() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    h.close().await;
    let read = h.models.calls();

    h.models.set(serving(&[kokoro()], Some(base_en())));
    models_changed(&h).await;
    let router = ensure(&h, Router).await;
    let recognition = ensure(&h, Recognition).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(router, Err(closing(Router)));
    assert_eq!(recognition, Err(closing(Recognition)));
    assert_eq!(h.launches(), (1, 1));
    assert_eq!(h.states(), [Stopped, Stopped]);
    assert_eq!(h.models.calls(), read); // the models are not even read
    assert_eq!(h.preset(), preset(&everything().router));
    h.finish().await;
}

#[tokio::test(start_paused = true)]
async fn close_while_ensure_launches_an_engine() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready()).await;
    h.launcher.gate.close(); // the one more try's process is slow to appear
    let request = ensuring(&h, Recognition);
    eventually("the one more try began", || {
        h.attempts(Recognition).len() == GIVE_UP_FAILURES + 1
    })
    .await;

    let ends = close_meanwhile(&h, vec![request], || h.launcher.gate.open()).await;

    assert_unavailable(&ends[0]);
}

#[tokio::test(start_paused = true)]
async fn close_while_ensure_waits_for_health() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready()).await;
    let probed = h.probe.count_of(Recognition);
    let request = ensuring(&h, Recognition);
    eventually("the try waits", || {
        h.probe.count_of(Recognition) >= probed + 2
    })
    .await;

    let ends = close_meanwhile(&h, vec![request], || ()).await;

    assert_unavailable(&ends[0]);
}

#[tokio::test(start_paused = true)]
async fn close_while_ensure_waits_for_a_restart() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher.plan(Router, [Plan::never_ready()]); // the restart never answers
    h.crash(Router, 1);
    eventually("the restart began", || h.attempts(Router).len() == 2).await;
    let probed = h.probe.count_of(Router);
    let request = ensuring(&h, Router);
    eventually("the request waits", || {
        h.probe.count_of(Router) >= probed + 2
    })
    .await;

    let ends = close_meanwhile(&h, vec![request], || ()).await;

    assert_unavailable(&ends[0]);
}

#[tokio::test(start_paused = true)]
async fn close_while_ensure_waits_for_a_backoff_to_end() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher.gate.close(); // the restart the request wakes is slow to appear
    h.crash(Router, 1);
    eventually("the backoff began", || h.state(Router) == Starting).await;
    let request = ensuring(&h, Router);
    eventually("the restart began", || h.attempts(Router).len() == 2).await;

    let ends = close_meanwhile(&h, vec![request], || h.launcher.gate.open()).await;

    assert_unavailable(&ends[0]);
}

#[tokio::test(start_paused = true)]
async fn close_while_models_changed_restarts_the_router() {
    let h = Harness::new();
    h.models.set(router_only());
    h.launcher
        .plan(Router, [Plan::ready().ignoring_terminate()]); // its stop takes the 5 s grace
    h.start().await;
    h.running(&[Router]).await;
    let old = h.launcher.latest(Router);
    h.models.set(serving(&[kokoro(), chat()], None));
    let change = changing(&h);
    eventually("the old router asked to stop", || {
        old.terminated_at().is_some()
    })
    .await;

    let ends = close_meanwhile(&h, vec![change], || ()).await;

    assert_eq!(ends, [Ok(())]);
    assert_eq!(h.attempts(Router).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn close_while_models_changed_restarts_recognition() {
    let h = Harness::new();
    h.launcher
        .plan(Recognition, [Plan::ready().ignoring_terminate()]);
    h.start().await;
    h.running(&ENGINES).await;
    let old = h.launcher.latest(Recognition);
    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    let change = changing(&h);
    eventually("the old recognition asked to stop", || {
        old.terminated_at().is_some()
    })
    .await;

    let ends = close_meanwhile(&h, vec![change], || ()).await;

    assert_eq!(ends, [Ok(())]);
    assert_eq!(h.attempts(Recognition).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn close_while_models_changed_reads_the_models() {
    let h = Harness::new();
    h.start().await;
    h.running(&ENGINES).await;
    let read = h.models.calls();
    h.models.gate.close();
    h.models.set(serving(&[kokoro()], Some(base_en())));
    let change = changing(&h);
    eventually("the change reads the models", || {
        h.models.calls() == read + 1
    })
    .await;

    let ends = close_meanwhile(&h, vec![change], || h.models.gate.open()).await;

    assert_eq!(ends, [Ok(())]);
    assert_eq!(h.launches(), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn close_while_models_changed_waits_for_the_new_engine() {
    let h = Harness::new();
    h.models.set(router_only());
    h.start().await;
    h.running(&[Router]).await;
    h.launcher.default_to(Recognition, Plan::never_ready());
    h.models.set(serving(&[kokoro()], Some(small_en())));
    let change = changing(&h);
    eventually("the new engine is asked", || {
        h.probe.count_of(Recognition) >= 2
    })
    .await;

    let ends = close_meanwhile(&h, vec![change], || ()).await;

    assert_eq!(ends, [Ok(())]);
    assert_eq!(h.attempts(Recognition).len(), 1);
}

/// Recognition given up, then a request's one more try that never answers its health check: the
/// request holds the engine while it waits.
async fn a_request_waits_for_health(h: &Harness) -> JoinHandle<End> {
    given_up(h, Recognition, Plan::never_ready()).await;
    let probed = h.probe.count_of(Recognition);
    let request = ensuring(h, Recognition);
    eventually("the try waits", || {
        h.probe.count_of(Recognition) >= probed + 2
    })
    .await;
    request
}

#[tokio::test(start_paused = true)]
async fn close_while_models_changed_waits_for_a_request() {
    let h = Harness::new();
    let request = a_request_waits_for_health(&h).await;
    h.models.set(serving(&[kokoro(), chat()], Some(base_en())));
    let change = changing(&h);
    pass(Duration::from_secs(1)).await; // it waits for the request to let go of recognition

    let ends = close_meanwhile(&h, vec![request, change], || ()).await;

    assert_unavailable(&ends[0]);
    assert_eq!(ends[1], Ok(()));
}

#[tokio::test(start_paused = true)]
async fn close_while_requests_queue_for_an_engine() {
    let h = Harness::new();
    let request = a_request_waits_for_health(&h).await;
    let queued = ensuring(&h, Recognition);
    pass(Duration::from_secs(1)).await; // the second request waits behind the first

    let ends = close_meanwhile(&h, vec![request, queued], || ()).await;

    assert_unavailable(&ends[0]);
    assert_unavailable(&ends[1]);
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
}

// ---------------------------------------------------------------- audit: abort in every phase
//
// `abort` is what a dropped api can still do: it cannot wait. Whatever a request or a model
// change is doing, every process is killed at once, the calls end, and nothing starts later.

fn abort_from_a_fake(h: &Harness) -> impl Fn() + Send + Sync + 'static {
    let supervisor = Arc::downgrade(&h.supervisor);
    move || {
        if let Some(supervisor) = supervisor.upgrade() {
            supervisor.abort();
        }
    }
}

/// What must hold right after `abort`, with no time passed since `began`, then once `calls`
/// have ended, and later. Returns how each call ended.
async fn aborted(h: &Harness, began: Instant, calls: Vec<JoinHandle<End>>) -> Vec<End> {
    turns(50).await;
    assert_eq!(Instant::now(), began, "nothing waits");
    assert_eq!(h.launcher.alive(), [0_u32; 0], "a process survived");
    let launched = h.launcher.attempts().len();
    let mut ends = Vec::new();
    for call in calls {
        ends.push(ended(call).await);
    }
    pass(Duration::from_mins(5)).await;
    assert_eq!(
        h.launcher.attempts().len(),
        launched,
        "an engine was launched after abort"
    );
    assert!(h.states().iter().all(|state| *state != Running));
    h.assert_nothing_runs();
    let metrics = tokio::runtime::Handle::current().metrics();
    eventually("every task ended", || metrics.num_alive_tasks() == 0).await;
    ends
}

/// On several threads `abort` can land while a request's own launch is in the launcher: the
/// engine comes into being after `abort` looked for processes to kill. The fake launcher calls
/// `abort` in the middle of its answer, which is that moment. The engine is killed too, at
/// once though it ignores `terminate`: a dropped api waits for no grace.
#[tokio::test(start_paused = true)]
async fn abort_as_a_request_launches_an_engine_kills_it_too() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready().ignoring_terminate()).await;
    h.launcher.on_launched(abort_from_a_fake(&h));
    let began = Instant::now();

    let request = ensuring(&h, Recognition);

    let ends = aborted(&h, began, vec![request]).await;
    assert_unavailable(&ends[0]);
    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
}

#[tokio::test(start_paused = true)]
async fn abort_while_a_request_waits_for_health() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;
    let probed = h.probe.count_of(Recognition);
    let request = ensuring(&h, Recognition);
    eventually("the try waits", || {
        h.probe.count_of(Recognition) >= probed + 2
    })
    .await;
    let began = Instant::now();

    h.supervisor.abort();

    let ends = aborted(&h, began, vec![request]).await;
    assert_unavailable(&ends[0]);
}

/// The health check answers as `abort` lands: the request does not take the engine for running.
#[tokio::test(start_paused = true)]
async fn abort_as_a_requests_engine_answers() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready().ignoring_terminate()).await;
    h.probe.on_asked(abort_from_a_fake(&h));
    let began = Instant::now();

    let request = ensuring(&h, Recognition);

    let ends = aborted(&h, began, vec![request]).await;
    assert_unavailable(&ends[0]);
}

/// The process of a request that went away is still in its grace: `abort` does not wait for it.
#[tokio::test(start_paused = true)]
async fn abort_while_a_dropped_requests_engine_is_being_stopped() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;
    let gone = tokio::time::timeout(Duration::from_secs(2), h.supervisor.ensure(Recognition)).await;
    assert!(gone.is_err(), "the engine never answers");
    turns(10).await;
    let old = h.launcher.latest(Recognition);
    assert!(old.alive() && old.terminated_at().is_some());
    let began = Instant::now();

    h.supervisor.abort();

    aborted(&h, began, Vec::new()).await;
}

/// A model change is waiting for the old router to go (it ignores `terminate`): `abort` kills
/// it, the change ends, and the new router is never launched.
#[tokio::test(start_paused = true)]
async fn abort_while_a_model_change_stops_an_engine() {
    let h = Harness::new();
    h.launcher
        .default_to(Router, Plan::ready().ignoring_terminate());
    h.start().await;
    h.running(&ENGINES).await;
    let old = h.launcher.latest(Router);
    h.models.set(serving(&[kokoro()], Some(small_en())));
    let change = changing(&h);
    eventually("the old router asked to stop", || {
        old.terminated_at().is_some()
    })
    .await;
    let began = Instant::now();

    h.supervisor.abort();

    let ends = aborted(&h, began, vec![change]).await;
    assert_eq!(ends[0], Ok(()));
    assert_eq!(h.attempts(Router).len(), 1);
}

/// The runtime goes first (the api's last moments), with a request half-way: its future is
/// dropped where nothing can be spawned any more. `abort`, called where no runtime is, still
/// kills what that request launched, and the engines that ran.
#[test]
fn abort_after_the_runtime_is_gone_kills_what_its_requests_left() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("a runtime");
    let h = runtime.block_on(async {
        let h = Harness::new();
        given_up(&h, Recognition, Plan::never_ready().ignoring_terminate()).await;
        let probed = h.probe.count_of(Recognition);
        drop(ensuring(&h, Recognition)); // the task goes on, until the runtime goes
        eventually("the try waits", || {
            h.probe.count_of(Recognition) >= probed + 2
        })
        .await;
        h
    });
    assert_eq!(h.launcher.alive().len(), 2, "the router and the try");

    drop(runtime);
    h.supervisor.abort();

    assert_eq!(h.launcher.alive(), [0_u32; 0]);
    assert!(h.states().iter().all(|state| *state != Running));
}

// ---------------------------------------------------------------- audit: what Python left open

/// Python's rule, which the app shows: a request's one more try does not empty the ten
/// minutes. An engine it brought up that crashes again within them is given up at once, with
/// its exit status, until the next request.
#[tokio::test(start_paused = true)]
async fn an_engine_a_request_brought_up_is_given_up_again_when_it_crashes_within_ten_minutes() {
    let h = Harness::new();
    given_up(&h, Recognition, Plan::ready()).await;
    assert_eq!(ensure(&h, Recognition).await, Ok(()));

    h.crash(Recognition, 1);
    h.failed(Recognition).await;
    pass(Duration::from_mins(2)).await;

    assert_eq!(h.attempts(Recognition).len(), GIVE_UP_FAILURES + 1);
    assert_eq!(
        h.status_of(Recognition),
        failed(Recognition, h.exited(Recognition, 1))
    );
    h.launcher.default_to(Recognition, Plan::ready());
    assert_eq!(ensure(&h, Recognition).await, Ok(()));
    h.finish().await;
}

/// Two changes overlap, and the first one's read of the models is the slower: it saw the folder
/// before the chat model arrived, and answers after the second change, which saw it, has
/// restarted the router. What the router serves in the end is what the folder holds, not what
/// the older read saw. (The local models service, the first-run queue and the speech settings
/// each call `models_changed` on a task of their own.)
#[tokio::test(start_paused = true)]
async fn overlapping_model_changes_serve_what_was_read_last() {
    let h = Harness::new();
    let before = serving(&[kokoro()], Some(small_en()));
    h.models.set(before.clone());
    h.start().await;
    h.running(&ENGINES).await;
    let slow = h.models.slow_read(before);
    let first = changing(&h);
    eventually("the first change reads the models", || {
        h.models.calls() == 2
    })
    .await;

    h.models.set(everything()); // the chat model is there now
    let second = changing(&h);
    pass(Duration::from_secs(30)).await;
    slow.open();
    assert_eq!(ended(first).await, Ok(()));
    assert_eq!(ended(second).await, Ok(()));
    h.running(&ENGINES).await;

    let served = preset(&[kokoro(), chat()]);
    assert_eq!(h.preset(), served);
    let router = h.attempts(Router).pop().expect("the router was launched");
    assert_eq!(router.preset, Some(served));
    h.finish().await;
}

// ---------------------------------------------------------------- Review Focus 5: the race
//
// `close()` against `ensure`, `models_changed` and a crash restart, on four threads and the
// real clock: after each round no fake process runs, and none starts later.

/// How long a step of the race may take on the real clock before it is called hung. No step
/// waits this long: on a busy machine a round takes longer, and no test here has a time budget.
const REAL_LIMIT: Duration = Duration::from_mins(1);

/// Waits on the real clock: it looks again as soon as the other tasks have run, and sleeps
/// only now and then, so a busy machine does not stretch each look into a timer's wake-up.
async fn really(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + REAL_LIMIT;
    let mut looks = 0_u32;
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}"
        );
        looks += 1;
        if looks.is_multiple_of(500) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        } else {
            tokio::task::yield_now().await;
        }
    }
}

async fn really_within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(REAL_LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not end"))
}

/// Recognition crashes, its binary no longer starts, and three tasks ask for it until it is
/// given up. Each request cuts a backoff short and gets the attempt it woke, so the give-up
/// comes at once; a request arrives at every moment of it, and each must end.
async fn given_up_by_requests(h: &Harness) {
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.crash(Recognition, 1);
    really("the crash seen", || h.state(Recognition) != Running).await;
    let asking: Vec<JoinHandle<()>> = (0..3)
        .map(|_| {
            let supervisor = Arc::clone(&h.supervisor);
            tokio::spawn(async move {
                while supervisor.engine_status(Recognition).state != Failed {
                    let refused = really_within(
                        "a request for an engine about to be given up",
                        supervisor.ensure(Recognition),
                    )
                    .await;
                    assert!(refused.is_err(), "its binary cannot start");
                    tokio::task::yield_now().await;
                }
            })
        })
        .collect();
    for task in asking {
        really_within("the requests", task).await.expect("no panic");
    }
    assert_eq!(h.state(Recognition), Failed);
}

/// One round: engines running, then requests, a model change and crashes, each on its own
/// task, against `close()`. `round` picks the mix, and how late `close` comes.
async fn race(round: usize, abort: bool) -> (Harness, usize) {
    let h = Harness::new();
    really_within("start", h.supervisor.start())
        .await
        .expect("the engines start");
    really("both running", || h.states() == [Running, Running]).await;

    let mut calls: Vec<JoinHandle<End>> = Vec::new();
    match round % 4 {
        0 => {
            // A crash, and a request that cuts its backoff short: a restart against close.
            h.crash(Router, 1);
            really("the crash seen", || h.state(Router) != Running).await;
            calls.push(ensuring(&h, Router));
            calls.push(ensuring(&h, Recognition));
        }
        1 => {
            // Both engines restart for new models.
            h.models.set(serving(&[kokoro()], Some(base_en())));
            calls.push(changing(&h));
            calls.push(ensuring(&h, Recognition));
        }
        2 => {
            // Everything at once.
            h.crash(Recognition, 1);
            h.crash(Router, 1);
            h.models.set(serving(&[kokoro()], Some(base_en())));
            calls.push(ensuring(&h, Recognition));
            calls.push(changing(&h));
            calls.push(ensuring(&h, Router));
        }
        _ => {
            // A given-up engine, which a request starts itself: each request before cut a
            // backoff short and got the failed attempt.
            given_up_by_requests(&h).await;
            h.launcher.default_to(Recognition, Plan::ready());
            calls.push(ensuring(&h, Recognition));
            calls.push(ensuring(&h, Recognition));
            h.models.set(serving(&[kokoro()], Some(small_en())));
            calls.push(changing(&h));
        }
    }
    for _ in 0..round % 7 {
        tokio::task::yield_now().await;
    }
    let supervisor = Arc::clone(&h.supervisor);
    let closing = tokio::spawn(async move {
        if abort {
            supervisor.abort();
        } else {
            supervisor.close().await;
        }
    });

    for call in calls {
        // Each ends: it ran, or was told that the engine is unavailable.
        if let Err(error) = really_within("a call", call).await.expect("no panic") {
            assert_eq!(error.reason, ProviderErrorReason::Unavailable, "{error}");
        }
    }
    really_within("close", closing).await.expect("no panic");
    if abort {
        // `abort` waits for nothing: a runner it caught in the middle of a step, on another
        // thread, ends that step, and what was being launched just then is killed.
        let metrics = tokio::runtime::Handle::current().metrics();
        really("every task ended", || metrics.num_alive_tasks() == 0).await;
        really("no process left", || h.launcher.alive().is_empty()).await;
    }
    assert_eq!(
        h.launcher.alive(),
        [0_u32; 0],
        "round {round}: a process outlived close"
    );
    assert_eq!(h.launcher.overlaps(), [], "round {round}");
    let launched = h.launcher.attempts().len();
    (h, launched)
}

/// A request that arrives while an engine is being given up (after its last attempt, before or
/// after the give-up is recorded) ends: it is told why, and never waits for an attempt that will
/// not come. Python could not be caught there: nothing ran between the two.
#[test]
fn requests_at_the_give_up_all_end() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        for round in 0..100 {
            let h = Harness::new();
            really_within("start", h.supervisor.start())
                .await
                .expect("the engines start");
            really("both running", || h.states() == [Running, Running]).await;

            given_up_by_requests(&h).await;

            assert_eq!(
                h.status_of(Recognition),
                failed(Recognition, h.could_not_start(Recognition, EXEC_FORMAT)),
                "round {round}"
            );
            really_within("close", h.supervisor.close()).await;
            assert_eq!(h.launcher.alive(), [0_u32; 0], "round {round}");
        }
    });
}

#[test]
fn close_racing_ensure_models_changed_and_restarts() {
    racing(false);
}

/// The same race against `abort`, which a dropped api calls in place of `close`.
#[test]
fn abort_racing_ensure_models_changed_and_restarts() {
    racing(true);
}

fn racing(abort: bool) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        let mut rounds = Vec::new();
        for round in 0..200 {
            rounds.push(race(round, abort).await);
        }
        // Longer than the first backoff: a restart that close left pending would fire now.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        for (round, (h, launched)) in rounds.iter().enumerate() {
            assert_eq!(
                h.launcher.attempts().len(),
                *launched,
                "round {round}: an engine was launched after close"
            );
            assert_eq!(h.launcher.alive(), [0_u32; 0], "round {round}");
            assert!(
                h.states().iter().all(|state| *state != Running),
                "round {round}"
            );
        }
        let metrics = tokio::runtime::Handle::current().metrics();
        really("every task ended", || metrics.num_alive_tasks() == 0).await;
    });
}

/// On several threads a model change can stop an engine between the two looks of a request
/// that follows its start: the request first sees the engine starting, then sees it stopped
/// with no start in progress. It still gets the new engine, as any request does that arrives
/// during a model change (`an_ensure_waiting_for_a_start_survives_a_model_change`), not an
/// error: nothing failed. Python could not be caught there: nothing ran between the two looks.
#[test]
fn requests_racing_a_model_change_get_the_new_engine() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        for round in 0..300 {
            let h = Harness::new();
            h.launcher.plan(Recognition, [Plan::never_ready()]);
            really_within("start", h.supervisor.start())
                .await
                .expect("the engines start");
            really("recognition starting", || {
                h.probe.count_of(Recognition) >= 1
            })
            .await;
            h.models.set(serving(&[kokoro(), chat()], Some(base_en())));

            let mut calls = Vec::new();
            for request in 0..8 {
                let supervisor = Arc::clone(&h.supervisor);
                calls.push(tokio::spawn(async move {
                    for _ in 0..(request + round) % 4 {
                        tokio::task::yield_now().await;
                    }
                    supervisor.ensure(Recognition).await
                }));
                if request == round % 8 {
                    calls.push(changing(&h));
                }
            }

            for call in calls {
                let end = really_within("a call", call).await.expect("no panic");
                assert_eq!(end, Ok(()), "round {round}");
            }
            assert_eq!(h.state(Recognition), Running, "round {round}");
            assert_eq!(h.launcher.overlaps(), [], "round {round}");
            really_within("close", h.supervisor.close()).await;
            assert_eq!(h.launcher.alive(), [0_u32; 0], "round {round}");
        }
    });
}

/// Requests that go away at any moment of their own try, on several threads: each leaves its
/// process stopped before the next one starts another, and the request that stays gets one
/// engine, alone on its port.
#[test]
fn requests_dropped_at_any_moment_leave_one_engine() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        for round in 0..100 {
            let h = Harness::new();
            really_within("start", h.supervisor.start())
                .await
                .expect("the engines start");
            really("both running", || h.states() == [Running, Running]).await;
            given_up_by_requests(&h).await;
            h.launcher.default_to(Recognition, Plan::ready());

            let impatient: Vec<JoinHandle<()>> = (0..6)
                .map(|request| {
                    let supervisor = Arc::clone(&h.supervisor);
                    tokio::spawn(async move {
                        let mut asking = Box::pin(supervisor.ensure(Recognition));
                        for _ in 0..(request + round) % 7 {
                            if futures::poll!(asking.as_mut()).is_ready() {
                                break;
                            }
                            tokio::task::yield_now().await;
                        }
                    })
                })
                .collect();
            for request in impatient {
                really_within("an impatient request", request)
                    .await
                    .expect("no panic");
            }
            let stays = really_within("the request that stays", h.supervisor.ensure(Recognition));

            assert_eq!(stays.await, Ok(()), "round {round}");
            assert_eq!(h.state(Recognition), Running, "round {round}");
            assert_eq!(alive(&h, Recognition), 1, "round {round}");
            assert_eq!(h.launcher.overlaps(), [], "round {round}");
            really_within("close", h.supervisor.close()).await;
            assert_eq!(h.launcher.alive(), [0_u32; 0], "round {round}");
        }
        let metrics = tokio::runtime::Handle::current().metrics();
        really("every task ended", || metrics.num_alive_tasks() == 0).await;
    });
}

// ---------------------------------------------------------------- the models folder

const SMALL_Q8: &str = DEFAULT_GPU_MODEL;
const BASE_Q8: &str = "ggerganov/whisper.cpp/ggml-base.en-q8_0.bin";

/// Review Focus 1 of the Python plan: a user name with a space and accents.
fn folder(root: &Path) -> PathBuf {
    root.join("José Pérez").join("voice tutor").join("models")
}

/// Where a single-file model sits in the folder.
fn file_of(models_dir: &Path, model_id: &str) -> PathBuf {
    let (repo, file) = split_model_id(model_id).expect("a model id");
    models_dir
        .join(repo_folder(&repo))
        .join("snapshots")
        .join(COMMIT)
        .join(file.expect("a single file"))
}

fn kokoro_in(models_dir: &Path) -> RouterModel {
    let snapshot = models_dir
        .join(repo_folder(&LOCAL_VOICE.model_id))
        .join("snapshots")
        .join(COMMIT);
    RouterModel {
        alias: KOKORO_ALIAS.to_owned(),
        model: snapshot.join(KOKORO_MODEL_FILE),
        mmproj: Some(snapshot.join(KOKORO_MMPROJ_FILE)),
        ctx_size: None,
    }
}

/// The router model of a key: `kokoro`, or a tier of `LOCAL_CHAT`.
fn router_model(models_dir: &Path, key: &str) -> RouterModel {
    if key == "kokoro" {
        return kokoro_in(models_dir);
    }
    let entry = LOCAL_CHAT
        .iter()
        .find(|entry| entry.key == key)
        .expect("a tier");
    RouterModel {
        alias: entry.alias.to_owned(),
        model: file_of(models_dir, entry.model_id),
        mmproj: None,
        ctx_size: None,
    }
}

fn model_id(key: &str) -> String {
    if key == "kokoro" {
        return LOCAL_VOICE.model_id.clone();
    }
    LOCAL_CHAT
        .iter()
        .find(|entry| entry.key == key)
        .expect("a tier")
        .model_id
        .to_owned()
}

/// The router serves Kokoro first, then each installed local chat model in `LOCAL_CHAT` order;
/// recognition serves the selected whisper.cpp file. Every path is the models folder's, spaces
/// and accents included, and the preset can hold them.
#[tokio::test]
async fn local_engine_models_serve_what_the_folder_holds() {
    let cases: [(&str, &[&str], &[&str]); 5] = [
        ("nothing", &[], &[]),
        ("the voice", &["kokoro"], &["kokoro"]),
        (
            "the voice first, then the tiers in order",
            &["chat-large", "kokoro", "chat-small"],
            &["kokoro", "chat-small", "chat-large"],
        ),
        (
            "a chat model without the voice",
            &["chat-medium"],
            &["chat-medium"],
        ),
        (
            "everything",
            &["chat-large", "chat-medium", "chat-small", "kokoro"],
            &["kokoro", "chat-small", "chat-medium", "chat-large"],
        ),
    ];
    let root = tempfile::tempdir().expect("a folder");
    let models_dir = folder(root.path());
    for (name, installed, served) in cases {
        let ids: Vec<String> = installed.iter().map(|key| model_id(key)).collect();
        let files = FolderFiles::holding(ids.iter().map(String::as_str).chain([SMALL_Q8]));

        let models = local_engine_models(&files, &models_dir, SMALL_Q8).await;

        let expected = EngineModels {
            router: served
                .iter()
                .map(|key| router_model(&models_dir, key))
                .collect(),
            recognition: Some(file_of(&models_dir, SMALL_Q8)),
        };
        assert_eq!(models, expected, "{name}");
        let text = preset(&models.router);
        for model in &models.router {
            assert!(text.contains(&model.model.display().to_string()), "{name}");
        }
    }
}

/// The selected file, read anew each time (a new choice restarts recognition on it), and nothing
/// while it is not in the folder.
#[tokio::test]
async fn local_engine_models_serve_the_selected_recognition_file() {
    let root = tempfile::tempdir().expect("a folder");
    let models_dir = folder(root.path());
    let files = FolderFiles::holding([SMALL_Q8, LOCAL_VOICE.model_id.as_str()]);

    let on_small = local_engine_models(&files, &models_dir, SMALL_Q8).await;
    let on_base_missing = local_engine_models(&files, &models_dir, BASE_Q8).await;
    files.add(BASE_Q8);
    let on_base = local_engine_models(&files, &models_dir, BASE_Q8).await;

    assert_eq!(on_small.recognition, Some(file_of(&models_dir, SMALL_Q8)));
    assert_eq!(on_base_missing.recognition, None);
    assert_eq!(on_base.recognition, Some(file_of(&models_dir, BASE_Q8)));
    for models in [on_small, on_base_missing, on_base] {
        assert_eq!(models.router, [kokoro_in(&models_dir)]);
    }
}

// ---------------------------------------------------------------- the ensured adapters

fn voice() -> VoiceChoice {
    VoiceChoice {
        model: LOCAL_VOICE.model_id.clone(),
        voice: "af_heart".to_owned(),
        speed: 0.95,
        sample_rate_hz: None,
    }
}

fn adapters(h: &Harness, events: &Events) -> (EnsuredGpuSpeechToText, EnsuredTextToSpeech) {
    (
        EnsuredGpuSpeechToText::new(
            Arc::new(InnerStt(events.clone())),
            Arc::clone(&h.supervisor),
        ),
        EnsuredTextToSpeech::new(
            Arc::new(InnerTts(events.clone())),
            Arc::clone(&h.supervisor),
        ),
    )
}

/// What an engine that does not run answers a status question.
fn not_running(h: &Harness, engine: EngineName, model: &str, detail: &str) -> ModelStatus {
    ModelStatus {
        base_url: format!("{}/v1", h.supervisor.base_url(engine)),
        model: model.to_owned(),
        reachable: false,
        model_ready: false,
        detail: Some(detail.to_owned()),
    }
}

/// No call reached an engine.
const NOTHING: [&str; 0] = [];

/// The engines' own events, without the launcher's.
fn reached(events: &Events) -> Vec<String> {
    events
        .all()
        .into_iter()
        .filter(|event| !event.starts_with("launch"))
        .collect()
}

/// A request that needs an engine waits until it runs: recognition before loading or
/// transcribing, the router before speaking. Nothing reaches an engine that is not up.
#[tokio::test(start_paused = true)]
async fn ensured_adapters_start_the_engine_first() {
    let h = Harness::new();
    let events = h.launcher.events.clone();
    h.probe.set_down(true); // both engines are still starting
    h.models.set(serving(&[], Some(small_en())));
    let (stt, tts) = adapters(&h, &events);
    let (stt, tts) = (Arc::new(stt), Arc::new(tts));
    h.start().await;

    let loading = tokio::spawn({
        let stt = Arc::clone(&stt);
        async move { stt.load("small.bin").await }
    });
    let speaking = tokio::spawn({
        let tts = Arc::clone(&tts);
        async move { tts.synthesize("Hi", &voice()).collect::<Vec<_>>().await }
    });
    pass(Duration::from_secs(5)).await;

    assert!(!loading.is_finished());
    assert!(!speaking.is_finished());
    assert_eq!(reached(&events), NOTHING);

    h.probe.set_down(false);
    assert_eq!(within("load", loading).await.expect("no panic"), Ok(()));
    assert_eq!(
        within("speech", speaking).await.expect("no panic"),
        [Ok(Bytes::from_static(b"\x01\x00"))]
    );
    let heard = within(
        "transcribe",
        stt.transcribe(b"RIFF".to_vec(), "small.bin", Duration::from_secs(30)),
    )
    .await;
    assert_eq!(heard, Ok("hello".to_owned()));
    assert!(stt.running().await);
    assert_eq!(
        stt.status("small.bin").await,
        ready("http://127.0.0.1:47002/v1", "small.bin")
    );
    assert_eq!(
        tts.status(&LOCAL_VOICE.model_id).await,
        ready("http://127.0.0.1:47001/v1", &LOCAL_VOICE.model_id)
    );

    assert!(events.index("launch recognition") < events.index("load small.bin"));
    assert!(events.index("launch router") < events.index("synthesize Hi"));
    assert!(events.contains("transcribe small.bin"));
    assert_eq!(h.launches(), (1, 1));
    h.finish().await;
}

/// No recognition model, and a router binary that cannot start: the requests fail with a
/// provider error (`unavailable`) without reaching the engines, and the status and health
/// questions answer instead of failing.
#[tokio::test(start_paused = true)]
async fn ensured_adapters_report_an_engine_that_cannot_run() {
    let h = Harness::new();
    let events = h.launcher.events.clone();
    h.launcher.default_to(Router, Launch::fails(EXEC_FORMAT));
    h.models.set(serving(&[], None));
    let (stt, tts) = adapters(&h, &events);
    h.start().await;
    h.failed(Router).await;
    let no_router = h.could_not_start(Router, EXEC_FORMAT);
    let kokoro_id = LOCAL_VOICE.model_id.as_str();

    let load = within("load", stt.load("small.bin")).await;
    let transcribe = within(
        "transcribe",
        stt.transcribe(b"RIFF".to_vec(), "small.bin", Duration::from_secs(30)),
    )
    .await;
    let running = stt.running().await;
    let recognition = stt.status("small.bin").await;
    let spoken: Vec<_> = within("speech", tts.synthesize("Hi", &voice()).collect()).await;
    let voice_status = tts.status(kokoro_id).await;

    let no_model = SpeechError::Provider(unavailable(NO_MODEL));
    assert_eq!(load, Err(no_model.clone()));
    assert_eq!(transcribe, Err(no_model));
    assert!(!running);
    assert_eq!(
        recognition,
        not_running(&h, Recognition, "small.bin", NO_MODEL)
    );
    assert_eq!(
        spoken,
        [Err(SpeechError::Provider(unavailable(no_router.clone())))]
    );
    assert_eq!(voice_status, not_running(&h, Router, kokoro_id, &no_router));
    assert_eq!(reached(&events), NOTHING);
    h.finish().await;
}

/// An engine that cannot start ends `failed` after the backoff, never in a tight loop.
/// Settings → Voice polls the speech models every second while a download runs, and reads the
/// readiness on each visit: asking whether recognition runs, or how it is, must not launch the
/// given-up binary again. Only a request that needs the engine tries again.
#[tokio::test(start_paused = true)]
async fn health_questions_do_not_restart_a_given_up_engine() {
    let h = Harness::new();
    let events = h.launcher.events.clone();
    h.launcher.default_to(Router, Launch::fails(EXEC_FORMAT));
    h.launcher
        .default_to(Recognition, Launch::fails(EXEC_FORMAT));
    h.models.set(serving(&[], Some(models_dir().join("x.bin"))));
    let (stt, _tts) = adapters(&h, &events);
    h.start().await;
    h.failed(Recognition).await;
    let message = h.could_not_start(Recognition, EXEC_FORMAT);

    let given_up = events.count("launch recognition");
    let mut answers = Vec::new();
    let mut statuses = Vec::new();
    for _ in 0..5 {
        answers.push(stt.running().await);
        statuses.push(stt.status("x.bin").await);
        pass(Duration::from_secs(1)).await;
    }
    let after_questions = events.count("launch recognition");
    let request = within(
        "transcribe",
        stt.transcribe(b"RIFF".to_vec(), "x.bin", Duration::from_secs(30)),
    )
    .await;
    let after_a_request = events.count("launch recognition");

    assert_eq!(given_up, GIVE_UP_FAILURES);
    assert_eq!(answers, [false; 5]);
    for status in statuses {
        assert_eq!(status, not_running(&h, Recognition, "x.bin", &message));
    }
    assert_eq!(
        after_questions, given_up,
        "each health question launched the binary again"
    );
    assert_eq!(request, Err(SpeechError::Provider(unavailable(message))));
    assert_eq!(after_a_request, given_up + 1);
    assert_eq!(reached(&events), NOTHING);
    h.finish().await;
}

/// whisper.cpp may take a while to load its model (`START_TIMEOUT_S` allows 120 s), and the
/// router to come up. Meanwhile the speech models (polled every second during a download) and
/// the readiness must answer at once that the engine does not run yet, not wait for it.
#[tokio::test(start_paused = true)]
async fn health_questions_answer_while_the_engine_starts() {
    let h = Harness::new();
    let events = h.launcher.events.clone();
    h.probe.set_down(true); // both engines are still starting
    h.models.set(serving(&[], Some(models_dir().join("x.bin"))));
    let (stt, tts) = adapters(&h, &events);
    h.start().await;
    eventually("both asked", || {
        h.probe.count_of(Router) >= 1 && h.probe.count_of(Recognition) >= 1
    })
    .await;
    let kokoro_id = LOCAL_VOICE.model_id.as_str();
    let before = Instant::now();

    let answers = tokio::time::timeout(Duration::from_secs(1), async {
        (
            stt.running().await,
            stt.status("x.bin").await,
            tts.status(kokoro_id).await,
        )
    })
    .await;

    let (running, recognition, voice_status) =
        answers.expect("a health question waited for the engine to finish starting");
    assert!(before.elapsed() < Duration::from_millis(100));
    assert!(!running);
    assert_eq!(
        recognition,
        not_running(
            &h,
            Recognition,
            "x.bin",
            "Speech recognition is starting on this computer."
        )
    );
    assert_eq!(
        voice_status,
        not_running(
            &h,
            Router,
            kokoro_id,
            "The tutor's voice is starting on this computer."
        )
    );
    assert_eq!(reached(&events), NOTHING);
    turns(10).await;
    h.finish().await;
}
