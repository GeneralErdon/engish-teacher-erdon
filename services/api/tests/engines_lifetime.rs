//! No engine outlives the api, with the pinned router (spec: "The process tree"; anti-goal: "A
//! process outlives the app ... This includes the api, an engine, or a router's child"): a port
//! of the Python suite's `engines/test_engine_lifetime.py`, and of the lifetime tests of
//! `engines/test_local_api_with_engines.py` (the Windows job runs this target, as it ran those
//! with `-k lifetime`).
//!
//! The router runs each model in an instance of its own: a child `llama-server`. On Linux the
//! api's death signal reaches the router only, and a router killed by SIGKILL cannot stop its instances:
//! each instance must end by itself when its router dies. The first two tests start the router as
//! the api does, with the domain's preset, argv and environment, through `SubprocessLauncher` in
//! `vt-fake-engine` standing in for the api (Python's `unit/lifetime_child.py`), under a user
//! folder with spaces and accents (Review Focus 1). They load Kokoro and the chat model, then
//! kill:
//! - the router, with SIGKILL, as the death signal does;
//! - the stand-in api, so that the whole chain runs: api, death signal, router, instances.
//!
//! Those two are Linux only: the instances are found in /proc. The others run the `vt-api`
//! binary in local mode, on Linux and Windows (where every descendant of the api is in a
//! kill-on-close job).

mod engines_support;

#[cfg(target_os = "linux")]
#[path = "fake_engine/mod.rs"]
mod fake_engine;

use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use engines_support::Strays;
use engines_support::{
    LocalApi, LocalApps, POLL, REQUEST_TIMEOUT, alive, descendants, kill_process, left_after,
    serial, small_chat,
};
use serde_json::json;
use vt_api::domain::speech::LOCAL_VOICE;

/// Every engine ends within this after the api is killed (plan, Task 9).
const ENGINES_GONE: Duration = Duration::from_secs(5);
/// A crashed router runs again within this (its first backoff is 1 s, then its start).
const RESTART: Duration = Duration::from_secs(30);
/// A router's instances end within this after their router.
const INSTANCES_GONE: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- the router, as the api starts it

#[cfg(target_os = "linux")]
mod stand_in {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use serde_json::json;
    use vt_api::domain::engines::{RouterModel, llama_argv, llama_env, router_preset};

    use super::engines_support::{
        LOG_TAIL_LINES, Scratch, chat_file, free_port, http, kokoro_files, link, tail,
    };

    pub const KOKORO: &str = "kokoro";
    pub const CHAT: &str = "chat";
    pub const START_TIMEOUT: Duration = Duration::from_secs(120);

    /// What the api would start: the router's command line, its environment and its log.
    pub struct Router {
        pub argv: Vec<OsString>,
        pub env: Vec<(String, String)>,
        key: String,
        pub base_url: String,
        pub log_file: PathBuf,
        // Last: removed after the router is gone.
        _scratch: Scratch,
    }

    impl Router {
        pub fn auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
            request.bearer_auth(&self.key)
        }

        pub fn log_tail(&self) -> String {
            tail(&self.log_file, LOG_TAIL_LINES)
        }
    }

    fn linked(file: &Path, folder: &Path, name: &str) -> PathBuf {
        let placed = folder.join(name);
        link(file, &placed);
        placed
    }

    /// The router of a data folder under "José Pérez", with the domain's preset, argv and
    /// environment (`--models-max 2`, the api's).
    pub fn router(llama_server: &Path) -> Router {
        let scratch = Scratch::new("vt-lifetime-");
        let data = scratch.path().join("José Pérez").join("voice-tutor");
        let models = data.join("models");
        std::fs::create_dir_all(&models).expect("the models folder");
        let (kokoro, mmproj) = kokoro_files();
        let preset = data.join("run dir").join("models.ini");
        std::fs::create_dir_all(preset.parent().expect("run dir")).expect("run dir");
        let text = router_preset(&[
            RouterModel {
                alias: KOKORO.to_owned(),
                model: linked(&kokoro, &models, "Kokoro F32 (voz).gguf"),
                mmproj: Some(linked(&mmproj, &models, "Kokoro mmproj F16.gguf")),
                ctx_size: None,
            },
            RouterModel {
                alias: CHAT.to_owned(),
                model: linked(&chat_file(), &models, "modelo de chat.gguf"),
                mmproj: None,
                ctx_size: None,
            },
        ])
        .expect("a preset the router can read");
        std::fs::write(&preset, text).expect("the preset");
        let key = vt_api::services::engines::new_router_key();
        let port = free_port();
        Router {
            argv: llama_argv(llama_server, port, &preset, 2),
            env: llama_env(&key),
            key,
            base_url: format!("http://127.0.0.1:{port}"),
            log_file: data.join("logs").join("router.log"),
            _scratch: scratch,
        }
    }

    /// The stand-in api's arguments: the log file, the router's argv and its environment, as
    /// JSON (Python's `lifetime_child.py` took them so).
    pub fn stand_in_arguments(router: &Router) -> Vec<OsString> {
        let argv: Vec<String> = router
            .argv
            .iter()
            .map(|arg| arg.to_str().expect("a UTF-8 argument").to_owned())
            .collect();
        let env: serde_json::Map<String, serde_json::Value> = router
            .env
            .iter()
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect();
        vec![
            router.log_file.clone().into(),
            json!(argv).to_string().into(),
            serde_json::Value::Object(env).to_string().into(),
        ]
    }

    pub async fn wait_until_healthy(router: &Router, pid: u32) {
        let client = http();
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            assert!(
                super::alive(pid),
                "the router exited before it was healthy:\n{}",
                router.log_tail()
            );
            let answer = router
                .auth(client.get(format!("{}/health", router.base_url)))
                .timeout(Duration::from_secs(2))
                .send()
                .await;
            if answer.is_ok_and(|answer| answer.status().is_success()) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the router was not healthy in {START_TIMEOUT:?}:\n{}",
                router.log_tail()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Kokoro and the chat model, each in its own instance.
    pub async fn load_both(router: &Router) {
        let client = http();
        let chat = router
            .auth(client.post(format!("{}/v1/chat/completions", router.base_url)))
            .json(&json!({
                "model": CHAT,
                "messages": [{"role": "user", "content": "Say hello."}],
                "max_tokens": 16,
                "temperature": 0,
            }))
            .send()
            .await
            .expect("the chat request");
        let status = chat.status();
        let text = chat.text().await.unwrap_or_default();
        assert_eq!(status, 200, "{text}\n{}", router.log_tail());
        let speech = router
            .auth(client.post(format!("{}/v1/audio/speech", router.base_url)))
            .json(&json!({
                "model": KOKORO,
                "voice": "af_heart",
                "input": "Hi.",
                "response_format": "pcm",
            }))
            .send()
            .await
            .expect("the speech request");
        let status = speech.status();
        let _ = speech.bytes().await;
        assert_eq!(status, 200, "{}", router.log_tail());
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Killed {
    TheRouter,
    TheApi,
}

#[cfg(target_os = "linux")]
async fn instances_end_with(killed: Killed) {
    const ROUTER_GONE: Duration = Duration::from_secs(3);
    let _serial = serial().await;
    let Some(llama) = engines_support::llama_server() else {
        return;
    };
    let router = stand_in::router(&llama);
    let mut strays = Strays::default();
    let mut api = fake_engine::StandIn::start("api", &stand_in::stand_in_arguments(&router), &[]);
    let router_pid = api.engine_pid();
    strays.0.push(router_pid);
    stand_in::wait_until_healthy(&router, router_pid).await;
    stand_in::load_both(&router).await;
    let instances: Vec<u32> = descendants(router_pid)
        .into_iter()
        .map(|process| process.pid)
        .collect();
    strays.0.extend(&instances);
    assert!(
        instances.len() >= 2,
        "Kokoro's and the chat model's instances: {instances:?}"
    );
    assert!(instances.iter().all(|pid| alive(*pid)), "{instances:?}");

    match killed {
        // What the api's death signal does.
        Killed::TheRouter => kill_process(router_pid),
        // The api crashes; the kernel SIGKILLs the router.
        Killed::TheApi => api.kill(),
    }

    assert!(
        left_after([router_pid], ROUTER_GONE).is_empty(),
        "the router outlived {killed:?}"
    );
    let left = left_after(instances.iter().copied(), INSTANCES_GONE);
    assert!(
        left.is_empty(),
        "instances {left:?} of {instances:?} outlived their router by {INSTANCES_GONE:?}:\n{}",
        router.log_tail()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_instances_end_with_a_killed_router() {
    instances_end_with(Killed::TheRouter).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_and_its_instances_end_with_a_killed_api() {
    instances_end_with(Killed::TheApi).await;
}

// ---------------------------------------------------------------- the api in local mode

/// The router and its two models loaded, through the api: a chat reply and the voice preview.
async fn load_both_through(api: &LocalApi) {
    let (status, chat, text) = LocalApi::json_of(
        api.post(
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": small_chat().alias}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 200, "{text}");
    // The chat model's instance runs.
    assert_eq!(chat["ok"], true, "{chat}\n{}", api.log_text());
    // And Kokoro's.
    let preview = api
        .post(
            "/v1/speech/preview",
            &json!({"model": LOCAL_VOICE.model_id, "voice": "af_heart", "speed": 1.0}),
        )
        .await;
    let status = preview.status();
    let _ = preview.bytes().await;
    assert_eq!(status, 200, "{}", api.log_text());
}

/// The api crashes (SIGKILL on Linux, `TerminateProcess` on Windows) with both engines running
/// and both of the router's models loaded: no engine outlives it, the router's model instances
/// included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_killed_api_leaves_no_engine() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    load_both_through(&api).await;
    let engines = api.engines();
    let count = |name: &str| {
        engines
            .iter()
            .filter(|process| process.name == name)
            .count()
    };
    assert_eq!(count("whisper-server"), 1, "{engines:?}");
    assert!(
        count("llama-server") >= 3,
        "the router and its two instances: {engines:?}"
    );

    api.kill();

    assert!(
        api.ended(ENGINES_GONE).is_some(),
        "the killed api still runs"
    );
    let left = left_after(engines.iter().map(|process| process.pid), ENGINES_GONE);
    assert!(
        left.is_empty(),
        "{left:?} of {engines:?} still running {ENGINES_GONE:?} after the api died"
    );
}

/// Review Focus 2: the router crashes while both its model instances are loaded (on Windows they
/// live on in its job). The supervisor sees its exit at once and starts it again, without
/// waiting for the instances; the new router answers, and the old instances end. It runs on
/// every platform; Windows is the case that matters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_crashed_router_with_loaded_instances_restarts_on_windows() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    load_both_through(&api).await;
    let router = api.engine_pid("llama-server").expect("the router runs");
    let instances: Vec<u32> = descendants(router)
        .into_iter()
        .map(|process| process.pid)
        .collect();
    assert!(
        instances.len() >= 2,
        "Kokoro's and the chat model's instances: {instances:?}"
    );

    kill_process(router);

    let deadline = Instant::now() + RESTART;
    let restarted = loop {
        let pid = api.engine_pid("llama-server");
        let state = api.engine_states().await["router"].clone();
        if let Some(pid) = pid.filter(|pid| *pid != router)
            && state["state"] == "running"
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the router is not running anew {RESTART:?} after its crash: {state}, pid {pid:?} \
             (was {router})\n{}",
            api.log_text()
        );
        tokio::time::sleep(POLL).await;
    };
    assert!(!alive(router), "the killed router {router} still runs");
    let (status, chat, text) = LocalApi::json_of(
        api.post(
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": small_chat().alias}),
        )
        .await,
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        chat["ok"],
        true,
        "the new router {restarted} does not answer: {chat}\n{}",
        api.log_text()
    );
    let left = left_after(instances.iter().copied(), INSTANCES_GONE);
    assert!(
        left.is_empty(),
        "the crashed router's instances {left:?} of {instances:?} still run {INSTANCES_GONE:?} \
         after it"
    );
}

/// The app closes mid-turn: it closes the api's stdin right after the learner's message is
/// acknowledged. The tutor is still replying, and the turn's correction has only just started
/// (no answer to it can have come yet), so the conversation waits for it, up to its close grace,
/// before it writes the note.
///
/// The api writes the note, stops its engines and exits with 0 within the app's 15 s; and the
/// server never had to cancel the conversation (its graceful timeout outlasts the session's
/// grace), so the note's save never raced the container's close.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_closed_stdin_exits_cleanly_and_writes_the_note() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let typed = "Yesterday I goed to the park with my friends and we eated three sandwich.";

    let mut talk = api.conversation(false).await;
    talk.send("input.text", json!({"text": typed})).await;
    talk.wait_for("transcript.final", REQUEST_TIMEOUT).await;
    let answered: Vec<_> = talk
        .events
        .iter()
        .filter(|event| event["type"] == "correction" || event["code"] == "corrections_failed")
        .collect();
    assert!(
        answered.is_empty(),
        "the correction ended before stdin closed: nothing to wait for"
    );
    let engines = api.engines();
    let started = Instant::now();
    let status = api.close();
    let took = started.elapsed();
    drop(talk);

    let Some(status) = status else {
        panic!(
            "the api still runs 15 s after its stdin closed:\n{}",
            api.log_text()
        );
    };
    assert!(
        status.success(),
        "exit status {status} after {took:?}:\n{}",
        api.log_text()
    );
    let sessions = api.data.notes().join("sessions");
    let notes: Vec<_> = std::fs::read_dir(&sessions)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(notes.len(), 1, "{notes:?} in {}", sessions.display());
    let note = std::fs::read_to_string(&notes[0]).expect("the note");
    assert!(note.contains(typed), "{note}");
    let left = left_after(engines.iter().map(|process| process.pid), ENGINES_GONE);
    assert!(left.is_empty(), "{left:?} of {engines:?}");
    let log = std::fs::read_to_string(api.data.logs().join("api.log")).unwrap_or_default();
    assert!(
        !log.contains("timeout graceful shutdown exceeded"),
        "{}",
        api.log_text()
    );
}
