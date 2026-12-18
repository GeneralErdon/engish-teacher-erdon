//! Local mode's shutdown with the engines running, and the engines' traffic (milestone 4,
//! Task 12). The api is `server::start`'s, in this process, or the binary
//! (`router_traffic_never_goes_through_a_proxy`); the engines are `vt-fake-engine` serving as
//! `llama-server` and `whisper-server` (`FakeEngines`), real processes the api's launcher starts.
//!
//! From `tests/unit/test_local_wiring.py`:
//! - `test_engines_stop_after_the_notebook` (984) becomes
//!   `the_engines_stop_after_the_conversations_notes`. Python stopped the engines after the
//!   notebook; Task 12 stops them beside the notebook's close (ruling), after the conversations'
//!   close, whose held corrections may still need a local model.
//! - `test_router_traffic_never_goes_through_a_proxy` (1278-1339), through the binary: the proxy
//!   variables are the process's, and the router a program of its own whose key the test never
//!   holds (it is compared through its fingerprint, `FakeEngines::holds_the_router_key`).
//!   `test_the_router_key_goes_to_the_router_only` (1342) is `local_wiring.rs`' (Task 11).
//!
//! The shutdown's order (Task 12's "Produces"), as far as it shows from outside:
//! 1. the conversations close within `GRACEFUL_SHUTDOWN` while the engines run: a correction
//!    held at the router ends, and the conversation's note is written, before the router gets
//!    SIGTERM (`the_engines_stop_after_the_conversations_notes`);
//! 2. `engines.close()` terminates the engines and runs to its end: a router deaf to SIGTERM is
//!    killed after `STOP_GRACE_S`, and `shutdown` waits for it
//!    (`a_router_deaf_to_terminate_is_killed_after_its_grace`);
//! 3. a `RunningApi` dropped without `shutdown` leaves no engine (`a_dropped_api_leaves_no_engine`);
//! 4. a local chat model's download running when stdin closes ends with the api, its partial kept,
//!    and the next launch resumes it (`closing_stdin_mid_download_keeps_the_partial_for_the_next_launch`).
//!
//! `local_wiring.rs` pins the rest through `Resources::close()` itself: it stops the first run's
//! queue and a local model's download before it returns, the engines stopping beside them and
//! outside their grace (a router whose stop outlasts `WRITES_GRACE` is still killed and reaped by
//! the close), and what a dropped api leaves running.

mod http_support;
mod learning_support;
mod process_support;
mod support;
mod ws_support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use process_support::fake_engine::{
    DIE_WITHIN, Engine, FakeEngines, WAIT, eventually_async, gone_within_async, running,
};
use process_support::{APP_EXIT, ApiSetup, Reply, get, save_provider, send_json, settings_in};
use serde_json::{Value, json};
use tempfile::TempDir;
use vt_api::config::Settings;
use vt_api::domain::local_models::local_chat_entry;
use vt_api::domain::speech::{DEFAULT_GPU_MODEL, LOCAL_VOICE, split_model_id};
use vt_api::server::{self, RunningApi};

/// How long the router holds a correction: the conversation is still waiting for it when the
/// shutdown begins, and has it well within its close grace.
#[cfg(unix)]
const CORRECTION_HELD: Duration = Duration::from_secs(4);

/// The snapshot a laid-out model sits in.
const COMMIT: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

/// The medium tier's alias: "This computer"'s model.
fn medium() -> &'static str {
    local_chat_entry("chat-medium")
        .expect("the medium tier")
        .alias
}

/// Local mode as the desktop app starts it, in `dir`: the models folder `dir/data/models`, the
/// engines `engines`, the logs `dir/logs`.
fn local_settings(dir: &Path, engines: &FakeEngines) -> Settings {
    let models = dir.join("data").join("models");
    fs::create_dir_all(&models).expect("the models folder");
    Settings {
        local_engines_dir: Some(engines.path().to_owned()),
        speech_models_dir: Some(models),
        log_dir: Some(dir.join("logs")),
        ..settings_in(dir)
    }
}

/// A finished download of the single-file `model_id` in the models folder of `settings`, in the
/// Hugging Face cache layout (`refs/main` names the snapshot that holds the file).
fn lay_out(settings: &Settings, model_id: &str) {
    let models = settings
        .speech_models_dir
        .as_ref()
        .expect("a models folder");
    let (repo, file) = split_model_id(model_id).expect("a model id");
    let file = file.expect("a single-file model");
    let folder = models.join(format!("models--{}", repo.replace('/', "--")));
    fs::create_dir_all(folder.join("refs")).expect("refs/");
    fs::write(folder.join("refs").join("main"), COMMIT).expect("refs/main");
    let snapshot = folder.join("snapshots").join(COMMIT);
    fs::create_dir_all(&snapshot).expect("the snapshot");
    fs::write(snapshot.join(file), b"GGML").expect("the model's file");
}

async fn start(settings: Settings) -> RunningApi {
    server::start(settings)
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"))
}

/// `engine`'s pid once it listens, or a panic naming what it was asked.
async fn running_pid(engines: &FakeEngines, engine: Engine) -> u32 {
    let mut pid = None;
    eventually_async(WAIT, || {
        pid = engines
            .pids(engine)
            .last()
            .copied()
            .filter(|pid| running(*pid));
        pid.is_some()
    })
    .await;
    pid.unwrap_or_else(|| {
        panic!(
            "the {engine:?} engine never listened; pids {:?}",
            engines.pids(engine)
        )
    })
}

/// The routes the router was asked, in order.
#[cfg(unix)]
fn routes(engines: &FakeEngines) -> Vec<String> {
    engines
        .requests(Engine::Router)
        .iter()
        .map(|request| request["route"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engines_stop_after_the_conversations_notes() {
    // Anti-goal "a note lost on exit": a conversation is open, its correction held at the local
    // model, when the api stops. The conversation closes while the engines still run, so the
    // correction reaches it and is in the note; the note is written before the router is asked
    // to stop (SIGTERM, whose moment the fake router records with the notes it sees).
    use vt_api::server::GRACEFUL_SHUTDOWN;

    let folder = TempDir::new().expect("a temporary folder");
    let notes = folder.path().join("notes");
    let engines = FakeEngines::new(Some(&json!({
        "notes": notes.join("sessions"),
        "hold_corrections_s": CORRECTION_HELD.as_secs_f64(),
        "correction": learning_support::interview_correction(),
    })));
    let api = start(local_settings(folder.path(), &engines)).await;
    let address = api.local_addr();
    let router = running_pid(&engines, Engine::Router).await;
    let mut ws = ws_support::open(&format!("ws://{address}/ws/session"), &[]).await;
    let ready = ws.start().await;
    assert_eq!(ready.tag(), "session.ready", "{ready:?}");
    ws.text_turn("Yesterday I goed to an interview.").await;
    let held = eventually_async(WAIT, || {
        engines
            .requests(Engine::Router)
            .iter()
            .any(|request| request["corrections"] == true)
    })
    .await;
    assert!(
        held,
        "the correction never reached the router; it was asked {:?}",
        routes(&engines)
    );

    let shutting_down = tokio::spawn(api.shutdown());
    let closed = tokio::time::timeout(GRACEFUL_SHUTDOWN, ws.closing())
        .await
        .expect("the socket closes");
    let _ = ws.try_next(Duration::from_millis(200)).await;
    let shut_down = tokio::time::timeout(GRACEFUL_SHUTDOWN * 2, shutting_down)
        .await
        .expect("the shutdown ends")
        .expect("the shutdown ran");

    assert!(shut_down.is_ok(), "{shut_down:?}");
    assert_eq!(closed.close_code(), Some(1012), "{closed:?}");
    let saved = learning_support::note_paths(&notes);
    let [note] = &saved[..] else {
        panic!("one note in {}: {saved:?}", notes.display());
    };
    let (_, body) = learning_support::read_note(note);
    assert!(
        body.contains("Yesterday I went to an interview."),
        "the correction held at the router is not in the note: the engines stopped first\n{body}"
    );
    let terminations = engines.terminations(Engine::Router);
    let [termination] = &terminations[..] else {
        panic!(
            "the router was asked to stop {} time(s) (SIGTERM), once expected: it was only killed",
            terminations.len()
        );
    };
    assert_eq!(
        termination["notes"],
        json!([note.to_string_lossy()]),
        "the router was asked to stop before the conversation's note was written"
    );
    assert!(
        gone_within_async(router, DIE_WITHIN).await,
        "the router outlived the shutdown"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_router_deaf_to_terminate_is_killed_after_its_grace() {
    // `engines.close()` terminates the engines, kills one still running after `STOP_GRACE_S`,
    // and reaps it: it ends by itself, and the shutdown waits for it rather than leave the
    // engine to the resources' drop (no timeout cuts it short of its kill).
    use std::time::Instant;
    use vt_api::server::GRACEFUL_SHUTDOWN;
    use vt_api::services::engines::STOP_GRACE_S;

    let folder = TempDir::new().expect("a temporary folder");
    let engines = FakeEngines::new(Some(&json!({"deaf": true})));
    let api = start(local_settings(folder.path(), &engines)).await;
    let router = running_pid(&engines, Engine::Router).await;
    let grace = Duration::from_secs_f64(STOP_GRACE_S);

    let started = Instant::now();
    let shut_down = tokio::time::timeout(grace + GRACEFUL_SHUTDOWN, api.shutdown()).await;
    let took = started.elapsed();

    assert!(
        matches!(shut_down, Ok(Ok(()))),
        "{shut_down:?} after {took:?}"
    );
    assert_eq!(
        engines.terminations(Engine::Router).len(),
        1,
        "the router was never asked to stop (no SIGTERM): it was only killed"
    );
    assert!(
        took >= grace.saturating_sub(Duration::from_millis(300)),
        "the shutdown ended after {took:?}: the router did not get its {grace:?} to stop"
    );
    assert!(
        took < grace + Duration::from_secs(3),
        "the shutdown took {took:?}, with nothing to wait for but the router's {grace:?}"
    );
    assert!(
        gone_within_async(router, Duration::from_millis(500)).await,
        "the router still runs after the shutdown"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_api_leaves_no_engine() {
    // Review Focus 5: an embedding app drops the api without `shutdown()` while both engines
    // run (a recognition model is installed). `Resources`' drop kills every engine at once.
    let folder = TempDir::new().expect("a temporary folder");
    let engines = FakeEngines::new(Some(&json!({})));
    let settings = local_settings(folder.path(), &engines);
    lay_out(&settings, DEFAULT_GPU_MODEL);
    let api = start(settings).await;
    let router = running_pid(&engines, Engine::Router).await;
    let recognition = running_pid(&engines, Engine::Recognition).await;

    drop(api);

    assert!(
        gone_within_async(router, DIE_WITHIN).await,
        "the router outlived the dropped api"
    );
    assert!(
        gone_within_async(recognition, DIE_WITHIN).await,
        "recognition outlived the dropped api"
    );
}

// ---------------------------------------------------------------- the proxy

/// Every variable a proxy is read from (`HTTP_PROXY` and the rest, in both cases).
const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[derive(Default)]
struct Calls {
    connections: usize,
    /// The head of each request that reached it.
    received: Vec<u8>,
}

/// A port that counts connections, keeps each request's head and hangs up: a proxy nothing on
/// loopback should use (Python's `_nobody_home`).
struct CountingProxy {
    /// `http://127.0.0.1:<port>`.
    root: String,
    calls: Arc<Mutex<Calls>>,
}

impl CountingProxy {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the proxy");
        let address = listener.local_addr().expect("the proxy's address");
        let calls = Arc::new(Mutex::new(Calls::default()));
        let counted = Arc::clone(&calls);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counted
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .connections += 1;
                let counted = Arc::clone(&counted);
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut head = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => head.extend_from_slice(&chunk[..read]),
                        }
                    }
                    counted
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .received
                        .extend_from_slice(&head);
                });
            }
        });
        Self {
            root: format!("http://{address}"),
            calls,
        }
    }

    fn connections(&self) -> usize {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
    }

    fn received(&self) -> Vec<u8> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .received
            .clone()
    }
}

/// `"ok"` when `answered` holds, else what came back.
fn outcome(reply: &Reply, answered: impl FnOnce(&Reply) -> bool) -> String {
    if answered(reply) {
        "ok".to_owned()
    } else {
        format!("{}: {}", reply.status, reply.text())
    }
}

#[test]
fn router_traffic_never_goes_through_a_proxy() {
    // Anti-goal: nothing but the app uses the engines. With a proxy configured (the variables
    // here; Windows' system proxy reaches reqwest the same way), the calls to the loopback router
    // (the voice, the voices, a reply, the local model list) go straight to it: through the proxy
    // they would fail, and carry the router's key out. A provider on the internet still goes
    // through the proxy, as the learner's network needs.
    let proxy = CountingProxy::start();
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true); // no NO_PROXY: none is inherited
    for name in PROXY_VARIABLES {
        setup.set(name, proxy.root.clone());
    }
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();

    let mut outcomes = BTreeMap::new();
    // The voice first: it starts the router if it does not run yet.
    let voice = send_json(
        api.address,
        "POST",
        "/v1/speech/preview",
        &json!({"model": LOCAL_VOICE.model_id, "voice": "af_heart", "speed": 0.95}),
    );
    outcomes.insert(
        "the voice",
        outcome(&voice, |reply| {
            reply.status == 200 && reply.body.starts_with(b"RIFF")
        }),
    );
    let voices = get(
        api.address,
        &format!("/v1/speech/voices?model={}", LOCAL_VOICE.model_id),
    );
    outcomes.insert(
        "the voices",
        outcome(&voices, |reply| {
            reply.status == 200
                && serde_json::from_slice::<Value>(&reply.body).is_ok_and(|listed| {
                    listed.as_array().is_some_and(|listed| {
                        listed.iter().map(|voice| &voice["id"]).collect::<Vec<_>>()
                            == [&json!("af_heart"), &json!("bm_george")]
                    })
                })
        }),
    );
    let reply = send_json(
        api.address,
        "POST",
        "/v1/llm/test",
        &json!({"provider_id": "environment", "model": medium()}),
    );
    outcomes.insert(
        "a reply",
        outcome(&reply, |reply| {
            reply.status == 200
                && serde_json::from_slice::<Value>(&reply.body)
                    .is_ok_and(|tested| tested["ok"] == true && tested["reply"] == "Hello!")
        }),
    );
    let models = get(api.address, "/v1/llm/providers/environment/models");
    outcomes.insert(
        "the local models",
        outcome(&models, |reply| {
            reply.status == 200
                && serde_json::from_slice::<Value>(&reply.body)
                    .is_ok_and(|listed| listed["models"] == json!([medium()]))
        }),
    );
    let through_the_proxy = proxy.connections();

    let elsewhere = save_provider(api.address, "Elsewhere", "http://models.example.test/v1");
    let listed = get(
        api.address,
        &format!("/v1/llm/providers/{elsewhere}/models"),
    );
    api.close_stdin();
    let status = api.exits_within(APP_EXIT);

    let expected: BTreeMap<&str, String> = outcomes
        .keys()
        .map(|name| (*name, "ok".to_owned()))
        .collect();
    assert_eq!(outcomes, expected, "{}", api.report());
    assert_eq!(
        through_the_proxy, 0,
        "the router's traffic went through the proxy"
    );
    let engines = setup.engines();
    assert!(engines.router_key_known(), "the router never ran");
    assert!(
        !engines.holds_the_router_key(&proxy.received()),
        "the router's key reached the proxy"
    );
    assert!(listed.status >= 400, "{}: {}", listed.status, listed.text());
    assert!(
        proxy.connections() > through_the_proxy,
        "the internet provider skipped the proxy ({}: {})",
        listed.status,
        listed.text()
    );
    let asked = engines.requests(Engine::Router);
    let saw = |route: &str| {
        asked
            .iter()
            .any(|request| request["route"] == route && request["authorized"] == true)
    };
    assert!(saw("POST /v1/audio/speech"), "no speech: {asked:?}");
    assert!(saw("POST /v1/chat/completions"), "no chat: {asked:?}");
    assert!(status.success(), "{status}:\n{}", api.report());
}

/// A local chat model's download (Settings → Language model) runs when the desktop app closes
/// the api's stdin: the api still ends on its own, gracefully, without saying the downloads
/// overran; the partial file stays; and the next launch, over the same folder, resumes it (the
/// Hub is asked for the rest, so the same partial grows on).
#[test]
fn closing_stdin_mid_download_keeps_the_partial_for_the_next_launch() {
    use vt_api::lifeline::FORCE_EXIT_AFTER;

    let medium = local_chat_entry("chat-medium").expect("the medium tier");
    let hub = http_support::FakeHub::start();
    let folder = TempDir::new().expect("a temporary folder");
    let mut setup = ApiSetup::new(folder.path(), true);
    setup.set("HF_ENDPOINT", hub.url.clone());
    let models = setup.models_dir();
    let sent = http_support::HUB_SENT as u64;
    let partial_of = |size: u64| {
        let mut found = None;
        process_support::wait_for(WAIT, || {
            found = http_support::partial_files(&models, medium.model_id)
                .into_iter()
                .find(|(_, written)| *written >= size);
            found.is_some()
        });
        found
    };
    let download = format!("/v1/llm/local-models/{}/download", medium.key);

    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let started = send_json(api.address, "POST", &download, &json!({}));
    assert!(started.status < 300, "{}\n{}", started.text(), api.report());
    let Some((partial, written)) = partial_of(sent) else {
        panic!("no partial file:\n{}", api.report());
    };
    api.close_stdin();
    let status = api.wait_exit(FORCE_EXIT_AFTER);

    let Some(status) = status else {
        panic!("the api still runs {FORCE_EXIT_AFTER:?} after stdin closed");
    };
    assert!(status.success(), "{status}:\n{}", api.report());
    let log = api.api_log();
    assert!(
        log.contains("Application shutdown complete."),
        "{}",
        api.report()
    );
    assert!(
        !log.contains("did not stop in time"),
        "the download overran its grace:\n{}",
        api.report()
    );
    let kept = fs::metadata(&partial).map(|metadata| metadata.len());
    assert_eq!(kept.ok(), Some(written), "the partial is gone");

    // The next launch.
    let mut api = setup.spawn(Stdio::piped());
    api.wait_until_up();
    let started = send_json(api.address, "POST", &download, &json!({}));
    assert!(started.status < 300, "{}\n{}", started.text(), api.report());
    let resumed = partial_of(written + sent);
    api.close_stdin();
    let status = api.wait_exit(FORCE_EXIT_AFTER);

    let Some((resumed, _)) = resumed else {
        panic!(
            "the next launch did not resume the partial:\n{}",
            api.report()
        );
    };
    assert_eq!(resumed, partial, "not the same partial");
    assert!(
        status.is_some_and(|status| status.success()),
        "{status:?}:\n{}",
        api.report()
    );
}
