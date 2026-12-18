//! `/ws/session` end to end, translated from `tests/integration/test_ws_api.py`, through a real
//! WebSocket client (`tokio-tungstenite`, `ws_support`) against the api on a port of its own:
//! the real session, services and adapters, the settings in a real database; the providers are
//! faked at their HTTP API (Python faked them at the transport), and the conversations are saved
//! in a learning folder of their own by the real notebook (`learning_support::Learning`, as
//! `container.rs` wires it), whose note-taker runs only where a test starts it.
//!
//! Every test of that file is here, with its name and lines, but one. What changes:
//! - **The providers** are one fake server ([`Providers`]), which Python's mock transport was:
//!   each provider's base URL is `<fake>/<host>/v1`, the first path segment standing for the host
//!   Python told them apart by (`llm`, `grader`, `stt`, `tts`); whisper.cpp's port refuses every
//!   connection, as `_refused` did. An error answer carries `x-should-retry: false`: Python's
//!   clients had `max_retries=0`, and the Rust adapters retry a 5xx once otherwise. Speaches'
//!   model servers are the real adapters on the same fake (Python's were autospec mocks): the
//!   defaults they serve are never checked.
//! - **The learning folder** (milestone 3, Task 20): `test_ws_api.py:450-633` in full. The
//!   status Python read with `GET /v1/notebook` is the notebook's own `view()` (the route is
//!   `notebook_api.rs`'). In the hung-folder test the memory's timeout is the api's own 5 s
//!   (`MEMORY_TIMEOUT`; Python patched it to 0.2 s): `session.ready` comes within it. Task 20's
//!   `one_conversation_counts_once_on_the_gate` is new.
//! - **The test client** (Starlette's) answered a close before accept as a close with 1008; under
//!   uvicorn it was an HTTP 403, which the api answers.
//! - **Logs:** the api's own threads (`TestApp::logs`), every level.
//!
//! What uvicorn and Starlette did around the socket was recorded from the Python api under uvicorn
//! (`golden/ws_api.json`, `golden/record_ws_api.py`), and is checked here byte for byte: a plain
//! request, an upgrade elsewhere, the origins, the limits (16 MiB, invalid UTF-8), the keepalive
//! (on a paused clock), the access lines and the shutdown's 1012. The audit of the implementation
//! adds, from the same recording: handshakes websockets refused before the app ran, origins past
//! ASCII, every `bad_event` frame as Python wrote it, frames that break the protocol, and the
//! shutdown's 1012 ending the connection at once; and, from `ws.py` and uvicorn's code, a client
//! gone before its answer, a ping during a long event, a close mid-reply, barge-in through the
//! socket, and the read pause while an event is handled.
//!
//! Rulings recorded here:
//! - An `Origin` that Python's `urlsplit` could not split (`http://[::1`) crashed the handshake
//!   (500); its netloc, the text after `//` (Task 13's rule), is not the `Host`: refused, 403.
//! - uvicorn negotiated `permessage-deflate` when offered; the api does not (Task 13).
//! - The close reasons of 1009 and 1007 are not compared (Python's were websockets' and uvicorn's
//!   own words); the keepalive's is (`keepalive ping timeout`, Task 13).

mod http_support;
mod learning_support;
mod notebook_support;
mod support;
mod ws_support;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use futures::{FutureExt as _, StreamExt as _};
use http::StatusCode;
use http::header::CONTENT_TYPE;
use http_support::{
    NATIVE_LANGUAGE, TestApp, broken_container, fake_container, learner_environment, refused_base,
    serve, spawn_app, test_master_key,
};
use learning_support::{Learning, local_folders, notes_within};
use serde_json::{Value, json};
use support::{Logs, capture_into, sequential_ids};
use tempfile::TempDir;
use tokio::sync::watch;
use url::Url;
use vt_api::adapters::chat_factory::HttpChatModelFactory;
use vt_api::adapters::hf_download::Hub;
use vt_api::adapters::http_client;
use vt_api::adapters::model_files::HfModelFiles;
use vt_api::adapters::openai_stt::OpenAiSpeechToText;
use vt_api::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use vt_api::adapters::speaches::SpeachesServer;
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::adapters::sql::llm_config::SqlLlmConfigRepository;
use vt_api::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use vt_api::adapters::whispercpp::{CONNECT_TIMEOUT_S, WhisperCppSpeechToText};
use vt_api::app::router;
use vt_api::config::Settings;
use vt_api::container::StartError;
use vt_api::domain::llm::{
    RegisteredProvider, SavedLlmSettings, TaskAssignment, environment_config,
};
use vt_api::domain::speech::single_file_repos;
use vt_api::ports::llm::LlmConfigRepository as _;
use vt_api::ports::notebook::FolderStoreFactory;
use vt_api::ports::speech::ModelFiles;
use vt_api::realtime::session::MEMORY_TIMEOUT;
use vt_api::secret::Secret;
use vt_api::server::{GRACEFUL_SHUTDOWN, RunningApi};
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::speech::{SpeechDeps, SpeechService};
use vt_contracts::learner::CefrLevel;
use vt_contracts::llm::{ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderKind};
use vt_contracts::speech::{SpeechMode, SpeechSettings, SttEngine};
use vt_contracts::ws::{
    ErrorCode, ErrorEvent, InputSource, PROTOCOL_VERSION, ServerEvent, SessionReady,
    TranscriptFinal,
};
use ws_support::{
    ACCEPT, BINARY, CLOSE, CONTINUATION, Frame, PING, PONG, Polled, RawSocket, Received, Socket,
    TEXT, TIMEOUT, code_name, connect, open, parse_event, upgrade_request,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What uvicorn and Starlette answered (`golden/record_ws_api.py`).
static GOLDEN: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("golden/ws_api.json")).expect("ws_api.json is JSON")
});

/// What the fake recognition hears.
const HEARD: &str = "I have went to the beach";
/// The tutor's reply, in the two chunks the fake streams.
const REPLY_CHUNKS: [&str; 2] = ["Nice", "! What did you do?"];
const REPLY: &str = "Nice! What did you do?";
/// In the corrections task's system prompt, never in the reply's.
const CORRECTION_MARKER: &str = "corrections as JSON";
const CORRECTED: &str = "I went to the beach";
/// The environment's provider as the Practice header names it.
const ENV_PROVIDER: &str = "OpenAI-compatible (environment)";
/// whisper.cpp's model in Python's `_wiring`.
const GPU_MODEL: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
const SIXTEEN_MIB: usize = 16 * 1024 * 1024;
/// uvicorn's `ws_ping_interval` and `ws_ping_timeout`.
const PING_INTERVAL: Duration = Duration::from_secs(20);
const PING_TIMEOUT: Duration = Duration::from_secs(20);
/// The adapters' HTTP client in these tests.
const PATIENT: Duration = Duration::from_secs(30);
/// What the Notes model answers for any conversation (Python's `NOTES_ANSWER`).
fn notes_answer() -> Value {
    json!({
        "title": "A day at the beach",
        "summary": "Habló de un día en la playa y practicó el pasado simple.",
        "topic": "Beach day",
        "mistakes": [{
            "key": "past-simple-irregular",
            "label": "Pasado simple irregular",
            "examples": ["I have went → I went"],
        }],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": [],
    })
}

/// 0.1 s of PCM16 at 24 kHz: what the fake voice says for any sentence.
fn voice() -> Vec<u8> {
    [1_u8, 0].repeat(2_400)
}

/// Half a second of PCM16 at 16 kHz.
fn half_a_second() -> Vec<u8> {
    vec![0; 16_000]
}

/// The correction the fake grader answers.
fn correction() -> Value {
    json!({
        "corrected": CORRECTED,
        "items": [{
            "original": "have went",
            "suggestion": "went",
            "kind": "grammar",
            "explanation": "Pasado simple.",
        }],
    })
}

fn key_like(suffix: &str) -> String {
    format!("{}{suffix}", "fake".repeat(3)) // built, not a literal, as in Python
}

// ---------------------------------------------------------------- the fake providers

/// What the fake providers do (Python's `_provider`, `_failing_grader` and the handlers built
/// on them).
struct Fake {
    /// The host and model of each chat request, in order.
    served: Mutex<Vec<(String, String)>>,
    /// Chat requests to `grader` fail with this status, the error body repeating this key.
    failing: Mutex<Option<(u16, String)>>,
    /// Replies asked for so far, while `failing`.
    replies: AtomicUsize,
    /// Corrections the grader refused so far.
    refused: watch::Sender<usize>,
    /// A reply sends its first chunk, then nothing until the api goes.
    hold_replies: AtomicBool,
    /// How long a correction takes.
    correction_delay: Mutex<Duration>,
    /// The host of each Notes call, in order.
    notes_calls: Mutex<Vec<String>>,
}

/// The providers' servers on one fake: `<base>/<host>/v1`.
struct Providers {
    server: TestApp,
    fake: Arc<Fake>,
}

impl Providers {
    fn start() -> Self {
        let fake = Arc::new(Fake {
            served: Mutex::new(Vec::new()),
            failing: Mutex::new(None),
            replies: AtomicUsize::new(0),
            refused: watch::Sender::new(0),
            hold_replies: AtomicBool::new(false),
            correction_delay: Mutex::new(Duration::ZERO),
            notes_calls: Mutex::new(Vec::new()),
        });
        let app = axum::Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&fake));
        Self {
            server: serve(app),
            fake,
        }
    }

    /// The base URL of `host`'s server.
    fn url(&self, host: &str) -> String {
        format!("{}/{host}/v1", self.server.base_url)
    }

    fn served(&self) -> Vec<(String, String)> {
        lock(&self.fake.served).clone()
    }

    fn clear_served(&self) {
        lock(&self.fake.served).clear();
    }

    /// Python's `_failing_grader(key, status)`: chat requests to `grader` fail with `status`,
    /// the error repeating `key`; a reply waits until its turn's correction was refused, and a
    /// little longer, so the error sent for that correction comes before the reply's last event.
    fn fail_grader(&self, key: &str, status: u16) {
        *lock(&self.fake.failing) = Some((status, key.to_owned()));
    }

    fn hold_replies(&self) {
        self.fake.hold_replies.store(true, Ordering::SeqCst);
    }

    fn delay_corrections(&self, delay: Duration) {
        *lock(&self.fake.correction_delay) = delay;
    }

    /// The host of each Notes call so far, in order.
    fn notes_calls(&self) -> Vec<String> {
        lock(&self.fake.notes_calls).clone()
    }
}

fn json_answer(status: u16, body: &Value) -> Response {
    let status = StatusCode::from_u16(status).expect("a status");
    (status, axum::Json(body.clone())).into_response()
}

fn sse_chunk(text: &str) -> String {
    let chunk = json!({
        "id": "c",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "m",
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}],
    });
    format!("data: {chunk}\n\n")
}

/// A Chat Completions stream of `texts` (Python's `_sse`).
fn sse(texts: &[&str]) -> Response {
    let body: String =
        texts.iter().map(|text| sse_chunk(text)).collect::<String>() + "data: [DONE]\n\n";
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// `first`, then a stream that never goes on.
fn held_sse(first: &str) -> Response {
    let chunk = Bytes::from(sse_chunk(first));
    let stream = futures::stream::once(async move { Ok::<Bytes, std::io::Error>(chunk) })
        .chain(futures::stream::pending());
    Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .expect("a streamed answer")
}

async fn answer(State(fake): State<Arc<Fake>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let (host, rest) = path
        .trim_start_matches('/')
        .split_once('/')
        .unwrap_or((path.as_str(), ""));
    let (host, rest) = (host.to_owned(), format!("/{rest}"));
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    if rest.ends_with("/audio/transcriptions") {
        return json_answer(200, &json!({"text": HEARD}));
    }
    if rest.ends_with("/audio/speech") {
        return ([(CONTENT_TYPE, "audio/pcm")], voice()).into_response();
    }
    if rest.ends_with("/models") {
        let model =
            json!({"id": "whisper", "object": "model", "created": 0, "owned_by": "speaches"});
        return json_answer(200, &json!({"object": "list", "data": [model]}));
    }
    if rest.ends_with("/chat/completions") {
        return fake.chat(&host, &body).await;
    }
    json_answer(404, &json!({"detail": "Not Found"}))
}

impl Fake {
    async fn chat(&self, host: &str, body: &[u8]) -> Response {
        let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let model = request["model"].as_str().unwrap_or_default().to_owned();
        let system = request["messages"][0]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        lock(&self.served).push((host.to_owned(), model));
        if system.starts_with(learning_support::notes_prompt()) {
            lock(&self.notes_calls).push(host.to_owned());
            return sse(&[&notes_answer().to_string()]);
        }
        let correcting = system.contains(CORRECTION_MARKER);
        let failing = lock(&self.failing).clone();
        if let Some((status, key)) = failing {
            if !correcting {
                let turn = self.replies.fetch_add(1, Ordering::SeqCst) + 1;
                let mut refused = self.refused.subscribe();
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    refused.wait_for(|count| *count >= turn),
                )
                .await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if host == "grader" {
                if correcting {
                    self.refused.send_modify(|count| *count += 1);
                }
                let error = json!({
                    "message": format!("Incorrect API key provided: {key}"),
                    "type": "invalid_request_error",
                    "code": "invalid_api_key",
                });
                let mut refusal = json_answer(status, &json!({"error": error}));
                refusal
                    .headers_mut()
                    .insert("x-should-retry", http::HeaderValue::from_static("false"));
                return refusal;
            }
        }
        if correcting {
            let delay = *lock(&self.correction_delay);
            tokio::time::sleep(delay).await;
            return sse(&[&correction().to_string()]);
        }
        if self.hold_replies.load(Ordering::SeqCst) {
            return held_sse(REPLY_CHUNKS[0]);
        }
        sse(&REPLY_CHUNKS)
    }
}

// ---------------------------------------------------------------- the wiring

/// What a [`Wiring`] differs in (Python's `_wiring` arguments).
struct Options {
    stt_engine: SttEngine,
    /// A models folder (`VT_SPEECH_MODELS_DIR`), empty.
    models_folder: bool,
    /// The LLM settings saved before the api starts.
    saved: Option<SavedLlmSettings>,
    /// The learning folder's stores (the local folder when `None`).
    folders: Option<FolderStoreFactory>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            stt_engine: SttEngine::Openai,
            models_folder: false,
            saved: None,
            folders: None,
        }
    }
}

/// The api on the real services (Python's `_wiring`): every provider answers from
/// [`Providers`]; the environment's provider is `<fake>/llm/v1` with the model `m` and no key;
/// the settings live in a database of their own; conversations are saved in `notes/` of the
/// wiring's folder (`VT_NOTES_DIR`); the note-taker is not running until a test starts it.
struct Wiring {
    app: TestApp,
    providers: Providers,
    learning: Learning,
    _database: Arc<Database>,
    _folder: TempDir,
}

/// Seconds since it was made (Python's `time.perf_counter`).
fn perf_counter() -> Arc<dyn Fn() -> f64 + Send + Sync> {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

fn url_of(text: &str) -> Url {
    Url::parse(text).unwrap_or_else(|error| panic!("{text}: not a URL: {error}"))
}

impl Wiring {
    async fn start() -> Self {
        Self::with(Providers::start(), Options::default()).await
    }

    async fn with(providers: Providers, options: Options) -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let url = format!(
            "sqlite:///{}",
            folder.path().join("voice-tutor.db").display()
        );
        let database = open_database(&url, &test_master_key()).expect("a fresh database");
        let repository = SqlLlmConfigRepository::new(Arc::clone(&database));
        if let Some(saved) = &options.saved {
            repository
                .save(saved)
                .await
                .expect("the settings are saved");
        }
        let llm = LlmService::new(LlmDeps {
            repository: Arc::new(repository),
            chat_models: Arc::new(HttpChatModelFactory::new(
                http_client::client_with(false, PATIENT),
                None,
            )),
            environment: environment_config(
                ProviderKind::OpenaiCompatible,
                &providers.url("llm"),
                "m",
                Secret::default(),
                None,
            ),
            new_id: sequential_ids(),
            warm_up: None,
        });
        let learner = LearnerService::new(
            Arc::new(SqlLearnerProfileRepository::new(Arc::clone(&database))),
            learner_environment(),
            NATIVE_LANGUAGE.to_owned(),
        );
        let files: Option<Arc<dyn ModelFiles>> = options.models_folder.then(|| {
            let hub = Hub {
                endpoint: url_of(refused_base().as_str().trim_end_matches("/v1")),
                token: None,
            };
            Arc::new(HfModelFiles::new(
                folder.path().join("models"),
                single_file_repos(GPU_MODEL),
                hub,
                false,
            )) as Arc<dyn ModelFiles>
        });
        let speech = speech_service(&database, &providers, options.stt_engine, files);
        let (llm, learner) = (Arc::new(llm), Arc::new(learner));
        let learning = learning_support::learning(
            &database,
            Arc::clone(&llm),
            Arc::clone(&learner),
            &folder.path().join("notes"),
            options.folders.unwrap_or_else(local_folders),
        );
        let container = learning_support::container(llm, learner, speech, &learning);
        Self {
            app: spawn_app(&Settings::defaults(), Arc::new(container)),
            providers,
            learning,
            _database: database,
            _folder: folder,
        }
    }

    fn url(&self) -> String {
        format!("ws://{}/ws/session", self.app.address)
    }

    async fn open(&self) -> Socket {
        open(&self.url(), &[]).await
    }

    /// `VT_NOTES_DIR`: where conversations are saved.
    fn notes_dir(&self) -> &std::path::Path {
        &self.learning.notes_dir
    }

    /// The notes saved, once there are `count` (panics after [`TIMEOUT`]): their front matter
    /// and body, oldest first.
    async fn saved(&self, count: usize) -> Vec<(Value, String)> {
        notes_within(self.notes_dir(), count, TIMEOUT).await
    }

    /// The notes saved so far (Python's `_notes`).
    fn notes(&self) -> Vec<(Value, String)> {
        learning_support::notes(self.notes_dir())
    }

    fn environment_busy(&self) -> bool {
        self.learning.gate.busy(ENVIRONMENT_PROVIDER_ID)
    }

    /// Waits until every note saved so far is `notes: done` (the note-taker drained), or panics
    /// after [`TIMEOUT`].
    async fn notes_taken(&self, count: usize) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let notes = self.notes();
            if notes.len() >= count && notes.iter().all(|(meta, _)| meta["notes"] == "done") {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "notes not taken within {TIMEOUT:?}: {:?}",
                notes
                    .iter()
                    .map(|(meta, _)| meta["notes"].clone())
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A whole session of one typed turn: its raw frames, `session.ready` first (Python's
    /// `_one_turn`).
    async fn one_turn(&self, text: &str) -> Vec<String> {
        let mut ws = self.open().await;
        ws.send_json(&start()).await;
        let mut frames = vec![text_of(ws.next().await)];
        frames.extend(ws.text_turn(text).await);
        ws.end().await;
        frames
    }
}

/// The speech service of Python's `_wiring`: Speaches' clients at `stt` and `tts`, whisper.cpp
/// where nothing listens, and its defaults.
fn speech_service(
    database: &Arc<Database>,
    providers: &Providers,
    stt_engine: SttEngine,
    files: Option<Arc<dyn ModelFiles>>,
) -> Arc<SpeechService> {
    let stt = url_of(&providers.url("stt"));
    let tts = url_of(&providers.url("tts"));
    let http = http_client::client(false);
    SpeechService::new(SpeechDeps {
        repository: Arc::new(SqlSpeechSettingsRepository::new(Arc::clone(database))),
        stt: Arc::new(OpenAiSpeechToText::new(
            http_client::long_answers(false, http_client::TIMEOUT),
            stt.clone(),
        )),
        tts: Arc::new(OpenAiTextToSpeech::new(
            http.clone(),
            tts.clone(),
            "none".to_owned(),
            TtsOptions::default(),
        )),
        recognition_server: Arc::new(SpeachesServer::new(http.clone(), stt)),
        voice_server: Arc::new(SpeachesServer::new(http, tts)),
        files,
        defaults: SpeechSettings {
            stt_model: "whisper".to_owned(),
            stt_engine,
            stt_gpu_model: GPU_MODEL.to_owned(),
            tts_model: "kokoro".to_owned(),
            tts_voice: "af_heart".to_owned(),
            tts_speed: 1.0,
            max_turn_s: 120,
        },
        gpu_stt: Some(Arc::new(WhisperCppSpeechToText::new(
            http_client::long_answers(false, Duration::from_secs(CONNECT_TIMEOUT_S)),
            refused_base(),
            "/models".to_owned(),
        ))),
        clock: perf_counter(),
        mode: SpeechMode::Services,
        models_changed: None,
    })
}

fn start() -> Value {
    json!({"type": "session.start", "v": 1})
}

fn text_of(frame: Frame) -> String {
    match frame {
        Frame::Text(text) => text,
        other => panic!("a text frame expected, {other:?} came"),
    }
}

/// Python's `_speak`: `pcm` in 20 ms frames, then `input.commit`.
async fn speak(ws: &mut Socket, pcm: &[u8]) {
    for frame in pcm.chunks(640) {
        ws.send_binary(frame).await;
    }
    ws.send_json(&json!({"type": "input.commit", "v": 1})).await;
}

fn ready_on(provider: &str, model: &str) -> ServerEvent {
    ServerEvent::SessionReady(SessionReady {
        v: PROTOCOL_VERSION,
        level: CefrLevel::B1,
        provider: provider.to_owned(),
        model: model.to_owned(),
    })
}

fn error_codes(frames: &[String]) -> Vec<ErrorCode> {
    frames
        .iter()
        .filter_map(|frame| match parse_event(frame) {
            ServerEvent::ErrorEvent(error) => Some(error.code),
            _ => None,
        })
        .collect()
}

/// Registers "Grader" (`<fake>/grader/v1`) with `key`, for Corrections with the model "small",
/// or for the conversation too (Corrections then follow it) (Python's `_save_grader`).
fn grader_settings(providers: &Providers, key: &str, conversation: bool) -> SavedLlmSettings {
    let grader = RegisteredProvider {
        id: "grader".to_owned(),
        name: "Grader".to_owned(),
        kind: ProviderKind::OpenaiCompatible,
        base_url: providers.url("grader"),
        api_key: Secret::new(key.to_owned()),
        from_environment: false,
    };
    let assign = |provider: &str, model: &str| TaskAssignment {
        provider_id: provider.to_owned(),
        model: model.to_owned(),
    };
    let tasks = if conversation {
        [(LlmTask::Conversation, assign("grader", "small"))].into()
    } else {
        [
            (LlmTask::Conversation, assign(ENVIRONMENT_PROVIDER_ID, "m")),
            (LlmTask::Corrections, assign("grader", "small")),
        ]
        .into()
    };
    SavedLlmSettings {
        providers: vec![grader],
        tasks,
    }
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(host, model)| ((*host).to_owned(), (*model).to_owned()))
        .collect()
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort();
    items
}

// ---------------------------------------------------------------- test_ws_api.py

#[tokio::test]
async fn a_conversation_over_the_socket() {
    // test_ws_api.py:348-364
    let wiring = Wiring::start().await;
    let mut ws = open(&wiring.url(), &[("Origin", "tauri://localhost")]).await;
    ws.send_json(&start()).await;
    let ready = ws.event().await;
    ws.send_json(&json!({"type": "input.text", "v": 1, "text": "I have went to the beach"}))
        .await;
    // transcript, 2 deltas, done, metrics, correction: order between the last ones varies.
    let events = ws.events(6).await;
    ws.end().await;

    assert_eq!(ready.tag(), "session.ready");
    let kinds: Vec<&str> = events.iter().map(ServerEvent::tag).collect();
    assert_eq!(kinds[0], "transcript.final");
    assert_eq!(
        sorted(kinds[1..].to_vec()),
        sorted(vec![
            "assistant.text.delta",
            "assistant.text.delta",
            "assistant.text.done",
            "turn.metrics",
            "correction",
        ])
    );
    let corrected: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::Correction(correction) => Some(correction.corrected.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(corrected, [CORRECTED]);
}

#[tokio::test]
async fn a_spoken_turn() {
    // test_ws_api.py:367-383
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.send_json(&start()).await;
    ws.events(1).await;
    speak(&mut ws, &half_a_second()).await;
    let transcript = ws.event().await;
    ws.end().await;

    let ServerEvent::TranscriptFinal(transcript) = transcript else {
        panic!("a transcript expected: {transcript:?}");
    };
    assert!(transcript.stt_ms.is_some(), "{transcript:?}");
    assert_eq!(
        TranscriptFinal {
            stt_ms: Some(0),
            ..transcript
        },
        TranscriptFinal {
            v: PROTOCOL_VERSION,
            turn_id: "t1".to_owned(),
            text: HEARD.to_owned(),
            source: InputSource::Voice,
            stt_ms: Some(0),
            cut: false,
        }
    );
}

#[tokio::test]
async fn a_session_on_a_stopped_gpu_engine_warns_and_uses_speaches() {
    // test_ws_api.py:386-413. Review Focus 3: whisper.cpp is the chosen engine
    // (`VT_STT_BACKEND`), but nothing answers on its port.
    let options = Options {
        stt_engine: SttEngine::Whispercpp,
        models_folder: true,
        ..Options::default()
    };
    let wiring = Wiring::with(Providers::start(), options).await;
    let mut ws = wiring.open().await;
    ws.send_json(&start()).await;
    let [ready, warning] = <[ServerEvent; 2]>::try_from(ws.events(2).await).expect("two events");
    speak(&mut ws, &half_a_second()).await;
    let transcript = ws.event().await;
    ws.end().await;

    assert_eq!(ready.tag(), "session.ready");
    assert_eq!(
        warning,
        ServerEvent::ErrorEvent(ErrorEvent {
            v: PROTOCOL_VERSION,
            code: ErrorCode::SpeechEngineUnavailable,
            message: "whisper.cpp (GPU) is not running: Speaches transcribes this conversation. \
                      Start it with `just voice gpu`, or choose Speaches in Settings → Voice."
                .to_owned(),
            retryable: true,
        })
    );
    let ServerEvent::TranscriptFinal(transcript) = transcript else {
        panic!("a transcript expected: {transcript:?}");
    };
    assert_eq!(transcript.text, HEARD); // Speaches answered
}

#[tokio::test]
async fn the_tutor_speaks() {
    // test_ws_api.py:416-433
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.send_json(&json!({"type": "session.start", "v": 1, "speak": true}))
        .await;
    ws.events(1).await;
    ws.send_json(&json!({"type": "input.text", "v": 1, "text": "Hello"}))
        .await;
    let frames = ws.until("turn.metrics").await;
    ws.end().await;

    let kinds: Vec<&str> = frames.iter().map(Received::kind).collect();
    let started = kinds
        .iter()
        .position(|kind| *kind == "assistant.audio.started")
        .unwrap_or_else(|| panic!("no assistant.audio.started in {kinds:?}"));
    let done = kinds
        .iter()
        .position(|kind| *kind == "assistant.audio.done")
        .unwrap_or_else(|| panic!("no assistant.audio.done in {kinds:?}"));
    let between = &frames[started + 1..done];
    // Two sentences, "Nice!" and "What did you do?": two clips, only audio between the brackets.
    let audio: Vec<u8> = between
        .iter()
        .filter_map(|frame| match frame {
            Received::Audio(pcm) => Some(pcm.clone()),
            Received::Event(_) => None,
        })
        .flatten()
        .collect();
    assert_eq!(audio, voice().repeat(2));
    // Of the reply's own events, only its text comes between them; the turn's correction runs
    // alongside, and may land there (Python's fake answered it first, by its timing alone).
    assert!(
        between
            .iter()
            .all(|frame| matches!(frame, Received::Audio(_))
                || frame.kind().starts_with("assistant.text")
                || frame.kind() == "correction"),
        "{kinds:?}"
    );
    let Some(Received::Event(ServerEvent::TurnMetrics(metrics))) = frames.last() else {
        panic!("the turn's metrics last: {kinds:?}");
    };
    assert!(metrics.first_audio_ms.is_some(), "{metrics:?}");
}

#[tokio::test]
async fn ws_conversation_writes_a_note() {
    // test_ws_api.py:450-493 (spec "The pipeline"): two typed turns, then the socket goes away
    // (no `session.end`). The conversation's note is saved in `VT_NOTES_DIR` with both turns and
    // handed to the real note-taker, which works on the conversation's own provider (so only once
    // it closed) and completes the note.
    let wiring = Wiring::start().await;
    wiring.learning.start().await;
    let mut ws = wiring.open().await;
    let ready = ws.start().await;
    ws.text_turn("I have went to the beach").await;
    ws.text_turn("I have saw a dolphin").await;
    ws.leave().await;
    wiring.saved(1).await; // the note was queued once saved
    wiring.notes_taken(1).await;
    let status = wiring.learning.notebook.view().await.expect("the status");
    wiring.learning.stop().await;

    assert_eq!(ready.tag(), "session.ready");
    let [(meta, body)] = &wiring.notes()[..] else {
        panic!("one note: {:?}", wiring.notes());
    };
    assert_eq!(meta["notes"], "done");
    assert_eq!(
        (meta["type"].clone(), meta["level"].clone()),
        (json!("session"), json!("B1"))
    );
    assert_eq!(meta["conversation_model"], format!("{ENV_PROVIDER} · m"));
    assert_eq!(meta["title"], notes_answer()["title"]);
    let keys: Vec<Value> = meta["mistakes"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|mistake| mistake["key"].clone())
        .collect();
    assert_eq!(keys, [json!("past-simple-irregular")]);
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    assert!(body.contains("**You:** I have saw a dolphin"), "{body}");
    assert!(
        body.find("I have went to the beach") < body.find("I have saw a dolphin"),
        "{body}"
    );
    assert_eq!(
        body.matches(&format!("**Tutor:** {REPLY}")).count(),
        2,
        "{body}"
    );
    assert_eq!(
        (
            status.folder.as_str(),
            status.pending_notes,
            status.last_error.as_deref()
        ),
        (wiring.notes_dir().display().to_string().as_str(), 0, None)
    );
}

#[tokio::test]
async fn session_end_saves_the_note_before_the_socket_closes() {
    // test_ws_api.py:513-539 (Review Focus 1 over the socket): the client sends `session.end`
    // and waits. The api writes the conversation's note (turn, reply and correction) and only
    // then closes the socket, with 1000; the route's second `close()` writes nothing more.
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.start().await;
    let mut frames = ws.text_turn("I have went to the beach").await;
    if !frames.iter().any(|frame| frame.contains("\"correction\"")) {
        frames.push(text_of(ws.next().await)); // the correction, if still on its way
    }
    let closed = ws.end_cleanly().await;
    let on_disk = learning_support::note_paths(wiring.notes_dir()); // there when it closed
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = wiring.learning.notebook.view().await.expect("the status");

    assert_eq!(closed, Frame::Close(Some(1000), String::new()));
    let [note] = &on_disk[..] else {
        panic!("one note when the socket closed: {on_disk:?}");
    };
    let (meta, body) = learning_support::read_note(note);
    assert_eq!(
        (meta["notes"].clone(), meta["notes_attempts"].clone()),
        (json!("pending"), json!(0))
    ); // the note-taker is off
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    assert!(body.contains(&format!("**Tutor:** {REPLY}")), "{body}");
    assert!(body.contains(CORRECTED), "{body}"); // the correction
    assert_eq!(learning_support::note_paths(wiring.notes_dir()), on_disk);
    assert_eq!(status.pending_notes, 1);
}

#[tokio::test]
async fn two_conversations_on_one_provider_keep_the_note_taker_off_it_until_both_close() {
    // test_ws_api.py:542-592 (spec "It gives way to conversations"): two windows, two
    // conversations on the same provider. The first one ends: its note is saved at once, but the
    // note-taker makes no call to the provider while the second is still open. Once the second
    // ends, both notes are taken.
    let wiring = Wiring::start().await;
    wiring.learning.start().await;
    let mut first = wiring.open().await;
    let mut second = wiring.open().await;
    first.start().await;
    second.start().await;
    first.text_turn("I have went to the beach").await;
    second.text_turn("I have saw a dolphin").await;

    let first_closed = first.end_cleanly().await;
    tokio::time::timeout(TIMEOUT, wiring.learning.held_back.wait())
        .await
        .expect("the note-taker never waited");
    let held = wiring.notes();
    let calls_while_open = wiring.providers.notes_calls();
    let busy = wiring.environment_busy();
    let second_closed = second.end_cleanly().await;
    wiring.notes_taken(2).await;
    let status = wiring.learning.notebook.view().await.expect("the status");
    wiring.learning.stop().await;

    assert_eq!(first_closed.close_code(), Some(1000));
    assert_eq!(second_closed.close_code(), Some(1000));
    let held: Vec<Value> = held.iter().map(|(meta, _)| meta["notes"].clone()).collect();
    assert_eq!(held, [json!("pending")]); // saved, waiting for the provider
    assert!(busy);
    assert_eq!(calls_while_open, Vec::<String>::new());
    let done: Vec<Value> = wiring
        .notes()
        .iter()
        .map(|(meta, _)| meta["notes"].clone())
        .collect();
    assert_eq!(done, [json!("done"), json!("done")]);
    assert_eq!(wiring.providers.notes_calls(), ["llm", "llm"]);
    assert!(!wiring.environment_busy());
    assert_eq!((status.pending_notes, status.last_error), (0, None));
}

#[tokio::test]
async fn a_hung_learning_folder_does_not_hold_up_session_ready() {
    // test_ws_api.py:595-632: the memory read at the start is bounded by the memory's timeout,
    // through the real folder adapter, whose reads run on blocking threads: a drive that stops
    // answering (a network share gone to sleep) does not keep `session.ready` from coming, and
    // the conversation goes on without memory. Python patched the timeout to 0.2 s; the api's
    // own is `MEMORY_TIMEOUT`, 5 s.
    // Every read of the learning folder waits until the drive wakes (`release`).
    let hung: Arc<OnceLock<Arc<notebook_support::HungStore>>> = Arc::default();
    let reads_hang: FolderStoreFactory = {
        let hung = Arc::clone(&hung);
        Arc::new(
            move |root: &std::path::Path| -> Arc<dyn vt_api::ports::notebook::FolderStore> {
                let store = hung.get_or_init(|| {
                    Arc::new(notebook_support::HungStore::when(root, |call| {
                        matches!(call, notebook_support::Call::Read(_))
                    }))
                });
                Arc::clone(store) as Arc<dyn vt_api::ports::notebook::FolderStore>
            },
        )
    };
    let wiring = Wiring::with(
        Providers::start(),
        Options {
            folders: Some(reads_hang),
            ..Options::default()
        },
    )
    .await;
    let mut ws = wiring.open().await;
    let began = Instant::now();
    let ready = ws.start().await;
    let took = began.elapsed();
    let held = hung.get().map_or(0, |store| store.held());
    if let Some(store) = hung.get() {
        store.release();
    }
    let frames = ws.text_turn("I have went to the beach").await;
    let closed = ws.end_cleanly().await;

    assert_eq!(ready.tag(), "session.ready");
    assert!(
        took < MEMORY_TIMEOUT + Duration::from_secs(2),
        "session.ready took {took:?}"
    );
    assert!(held > 0, "nothing read the folder: the test proved nothing");
    assert_eq!(
        parse_event(frames.last().expect("frames")).tag(),
        "turn.metrics"
    );
    assert_eq!(closed.close_code(), Some(1000));
    let [(_, body)] = &wiring.notes()[..] else {
        panic!("one note: {:?}", wiring.notes());
    };
    assert!(body.contains("I have went to the beach"), "{body}");
}

#[tokio::test]
async fn one_conversation_counts_once_on_the_gate() {
    // Task 20: the handler opens and closes the gate only through the notebook
    // (`SessionNotebook`), never through the container's gate as well. While the conversation
    // runs its provider is busy; one close (the test's own) frees it, so it was counted once;
    // after the conversation ends the provider is free.
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.start().await;
    ws.text_turn("I have went to the beach").await;

    let busy = wiring.environment_busy();
    wiring.learning.gate.closed(ENVIRONMENT_PROVIDER_ID);
    let counted_twice = wiring.environment_busy();
    wiring.learning.gate.opened(ENVIRONMENT_PROVIDER_ID); // as it was
    let closed = ws.end_cleanly().await;

    assert!(busy, "the conversation's provider is not held");
    assert!(
        !counted_twice,
        "the conversation is counted twice on the gate"
    );
    assert_eq!(closed.close_code(), Some(1000));
    assert!(!wiring.environment_busy(), "the provider is still held");
}

#[tokio::test]
async fn ws_reports_corrections_failed_once() {
    // test_ws_api.py:635-717 (Review Focus 5 through the real adapters): Corrections is on its
    // own registered provider, which answers 401 and echoes the key back, as some servers do.
    // The conversation replies on every turn, the learner is told once, and no frame or log
    // line carries the key.
    let key = key_like("4010");
    let providers = Providers::start();
    let saved = grader_settings(&providers, &key, false);
    providers.fail_grader(&key, 401);
    let options = Options {
        saved: Some(saved),
        ..Options::default()
    };
    let wiring = Wiring::with(providers, options).await;
    let mut ws = wiring.open().await;
    ws.send_json(&start()).await;
    let mut frames = vec![text_of(ws.next().await)];
    frames.extend(ws.text_turn("I have went to the beach").await);
    let first_turn = frames.len();
    frames.extend(ws.text_turn("I have saw a dolphin").await);
    ws.end().await;

    let events: Vec<ServerEvent> = frames.iter().map(|frame| parse_event(frame)).collect();
    // The Practice header names the conversation's provider and model.
    assert_eq!(events[0], ready_on(ENV_PROVIDER, "m"));
    let reported = ServerEvent::ErrorEvent(ErrorEvent {
        v: PROTOCOL_VERSION,
        code: ErrorCode::CorrectionsFailed,
        message: "Corrections are unavailable: The provider rejected the API key (HTTP 401). \
                  Check the Corrections task in Settings → Language model."
            .to_owned(),
        retryable: true,
    });
    // Once, over everything the session sent.
    let errors: Vec<ServerEvent> = ws
        .received_events()
        .into_iter()
        .filter(|event| matches!(event, ServerEvent::ErrorEvent(_)))
        .collect();
    assert_eq!(errors, std::slice::from_ref(&reported));
    assert!(events[..first_turn].contains(&reported)); // on the first refused correction
    let dones: Vec<(String, String)> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::AssistantTextDone(done) => Some((done.turn_id.clone(), done.text.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(dones, pairs(&[("t1", REPLY), ("t2", REPLY)]));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Correction(_)))
    );
    // Each task reached its own provider with its own model, on every turn.
    assert_eq!(
        sorted(wiring.providers.served()),
        pairs(&[
            ("grader", "small"),
            ("grader", "small"),
            ("llm", "m"),
            ("llm", "m")
        ])
    );
    let leaked_frames = ws.texts.iter().any(|frame| frame.contains(&key));
    let leaked_logs = wiring
        .app
        .logs()
        .lines()
        .iter()
        .any(|line| line.text.contains(&key));
    assert!(!leaked_frames && !leaked_logs, "the key leaked");
}

#[tokio::test]
async fn ws_no_key_when_the_provider_repeats_it_in_an_error() {
    // test_ws_api.py:792-827, each parameter: the provider answers a 4xx (not 401/403/404/429)
    // or a 5xx whose body repeats the key. The adapters keep that body as the error's detail,
    // and the session sends the detail on: no frame and no log line may carry the key, neither
    // `corrections_failed` nor the conversation's `llm_failed`.
    let key = key_like("echo");
    for status in [400, 422, 500, 503] {
        for (conversation, reported) in [
            (false, ErrorCode::CorrectionsFailed),
            (true, ErrorCode::LlmFailed),
        ] {
            let case = format!("{status}, conversation {conversation}");
            let providers = Providers::start();
            let saved = grader_settings(&providers, &key, conversation);
            providers.fail_grader(&key, status);
            let options = Options {
                saved: Some(saved),
                ..Options::default()
            };
            let wiring = Wiring::with(providers, options).await;

            let frames = wiring.one_turn("I have went to the beach").await;

            assert_eq!(error_codes(&frames), [reported], "{case}");
            assert!(
                wiring
                    .providers
                    .served()
                    .contains(&("grader".to_owned(), "small".to_owned())),
                "{case}"
            );
            // Where the key leaked, without printing it.
            let mut leaks: Vec<String> = frames
                .iter()
                .enumerate()
                .filter(|(_, frame)| frame.contains(&key))
                .map(|(number, _)| format!("frame {number}"))
                .collect();
            leaks.extend(
                wiring
                    .app
                    .logs()
                    .lines()
                    .iter()
                    .filter(|line| line.text.contains(&key))
                    .map(|line| format!("log {}", line.target)),
            );
            assert_eq!(leaks, Vec::<String>::new(), "{case}");
        }
    }
}

#[tokio::test]
async fn ws_a_reconnect_reports_corrections_failed_again() {
    // test_ws_api.py:830-844: the once-per-session flag lives with the socket: the app
    // reconnects with a new one, so a failure that goes on is reported again, once per
    // connection.
    let key = key_like("4011");
    let providers = Providers::start();
    let saved = grader_settings(&providers, &key, false);
    providers.fail_grader(&key, 401);
    let options = Options {
        saved: Some(saved),
        ..Options::default()
    };
    let wiring = Wiring::with(providers, options).await;

    let first = wiring.one_turn("I have went to the beach").await;
    let second = wiring.one_turn("I have saw a dolphin").await;

    assert_eq!(error_codes(&first), [ErrorCode::CorrectionsFailed]);
    assert_eq!(error_codes(&second), [ErrorCode::CorrectionsFailed]);
    assert_eq!(
        sorted(wiring.providers.served()),
        pairs(&[
            ("grader", "small"),
            ("grader", "small"),
            ("llm", "m"),
            ("llm", "m")
        ])
    );
}

#[tokio::test]
async fn ws_settings_changed_mid_session_apply_from_the_next_one() {
    // test_ws_api.py:847-894: while a conversation runs on the environment's provider, the
    // learner registers "Grader at Home" in Settings (the name typed with stray spaces) and
    // moves the conversation to it. The running conversation keeps its model; the next one
    // starts on the new one, and its header names the provider as registered.
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    let first_ready = ws.start().await;
    let added = wiring
        .app
        .post(
            "/v1/llm/providers",
            &json!({
                "name": "  Grader at Home ",
                "kind": "openai_compatible",
                "base_url": wiring.providers.url("grader"),
                "api_key": key_like("home"),
            }),
        )
        .await;
    assert_eq!(added.status, 200, "{}", added.text());
    let added = added.json();
    let graders: Vec<&Value> = added["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .filter(|provider| provider["from_environment"] == false)
        .collect();
    let [grader] = graders[..] else {
        panic!("one registered provider: {added}");
    };
    let moved = wiring
        .app
        .put(
            "/v1/llm/tasks/conversation",
            &json!({"provider_id": grader["id"], "model": "big"}),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text());
    ws.text_turn("I have went to the beach").await;
    ws.end().await;
    let during: BTreeSet<(String, String)> = wiring.providers.served().into_iter().collect();
    wiring.providers.clear_served();

    let second = wiring.one_turn("I have saw a dolphin").await;

    assert_eq!(first_ready, ready_on(ENV_PROVIDER, "m"));
    assert_eq!(during, pairs(&[("llm", "m")]).into_iter().collect());
    assert_eq!(parse_event(&second[0]), ready_on("Grader at Home", "big"));
    let after: BTreeSet<(String, String)> = wiring.providers.served().into_iter().collect();
    assert_eq!(after, pairs(&[("grader", "big")]).into_iter().collect());
}

#[tokio::test]
async fn invalid_events_get_an_error_and_the_session_goes_on() {
    // test_ws_api.py:897-905
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.send_text(r#"{"type": "dance", "v": 1}"#).await;
    let error = ws.event().await;
    ws.send_json(&json!({"type": "input.text", "v": 1, "text": "Hi"}))
        .await;
    let not_started = ws.event().await;
    ws.end().await;

    let ServerEvent::ErrorEvent(error) = error else {
        panic!("an error expected: {error:?}");
    };
    assert_eq!(error.code, ErrorCode::BadEvent);
    assert!(!error.retryable);
    let ServerEvent::ErrorEvent(not_started) = not_started else {
        panic!("an error expected: {not_started:?}");
    };
    assert_eq!(not_started.code, ErrorCode::NotStarted);
}

#[tokio::test]
async fn other_websites_cannot_connect() {
    // test_ws_api.py:908-916, each origin. Starlette's test client reported the close before
    // accept as a 1008; uvicorn answered the handshake with a 403 (golden `refused`).
    let wiring = Wiring::start().await;
    for origin in ["https://evil.example", "http://localhost:9999"] {
        let Err(refused) = connect(&wiring.url(), &[("Origin", origin)]).await else {
            panic!("{origin} was let in");
        };
        assert_eq!(refused.status, 403, "{origin}");
        assert_eq!(refused.body, b"", "{origin}");
    }
}

#[tokio::test]
async fn the_page_the_api_serves_may_connect() {
    // test_ws_api.py:919-925. The client's Host header names the api's own address.
    let wiring = Wiring::start().await;
    let origin = format!("http://{}", wiring.app.address);
    let mut ws = open(&wiring.url(), &[("Origin", &origin)]).await;
    let ready = ws.start().await;
    ws.end().await;

    assert_eq!(ready.tag(), "session.ready");
}

#[tokio::test]
async fn the_schema_describes_the_socket_events() {
    // test_ws_api.py:928-941
    let wiring = Wiring::start().await;
    let schema = wiring.app.get("/openapi.json").await.json();

    let events = &schema["components"]["schemas"];
    let mapping: BTreeSet<&str> = events["ClientEvent"]["discriminator"]["mapping"]
        .as_object()
        .expect("the client events' mapping")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        mapping,
        BTreeSet::from([
            "session.start",
            "session.update",
            "input.text",
            "input.commit",
            "input.interrupt",
            "session.end",
        ])
    );
    assert!(
        events["ServerEvent"]["discriminator"]["mapping"]
            .get("correction")
            .is_some()
    );
    assert_eq!(wiring.app.get("/openapi.json").await.json(), schema); // built once, then kept
}

#[tokio::test]
async fn speech_status() {
    // test_ws_api.py:944-962
    let wiring = Wiring::start().await;
    let status = wiring.app.get("/v1/speech/status").await.json();

    assert_eq!(status["recognition_engine"], "openai");
    assert_eq!(
        status["recognition"],
        json!({
            "base_url": wiring.providers.url("stt"),
            "model": "whisper",
            "reachable": true,
            "model_ready": true,
            "detail": null,
        })
    );
    // The fake server lists only "whisper".
    assert_eq!(
        status["synthesis"],
        json!({
            "base_url": wiring.providers.url("tts"),
            "model": "kokoro",
            "reachable": true,
            "model_ready": false,
            "detail": "The model kokoro is not downloaded.",
        })
    );
}

// ---------------------------------------------------------------- the client goes away

#[tokio::test]
async fn a_client_gone_mid_reply_leaves_the_partial_reply_saved_and_the_provider_free() {
    // Review Focus 2 over the socket: the reply has sent its first words, and the rest never
    // comes. The client goes away: the conversation is saved once, the partial reply marked
    // interrupted, and its provider is let go.
    let providers = Providers::start();
    providers.hold_replies();
    let wiring = Wiring::with(providers, Options::default()).await;
    let mut ws = wiring.open().await;
    ws.start().await;
    ws.send_json(&json!({"type": "input.text", "v": 1, "text": "I have went to the beach"}))
        .await;
    let mut seen = Vec::new();
    while !seen.contains(&"assistant.text.delta") {
        seen.push(ws.event().await.tag());
    }

    ws.leave().await;
    wiring.saved(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let [(_, body)] = &wiring.notes()[..] else {
        panic!("one note, saved once: {:?}", wiring.notes());
    };
    assert!(
        body.contains(&format!("**Tutor:** {} *(interrupted)*", REPLY_CHUNKS[0])),
        "{body}"
    );
    assert!(!wiring.environment_busy());
}

// ---------------------------------------------------------------- uvicorn and Starlette

/// A raw request without an upgrade, `Connection: close`.
fn plain_request(method: &str, path: &str, address: SocketAddr) -> Vec<u8> {
    format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").into_bytes()
}

fn golden_headers(value: &Value) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = value
        .as_object()
        .expect("headers")
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                value.as_str().expect("a header value").to_owned(),
            )
        })
        .collect();
    headers.sort();
    headers
}

/// The headers of `headers` among `names`.
fn among(headers: &[(String, String)], names: &[&str]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| names.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// The headers a plain answer is compared on, as `http_app.rs` compares them.
const PLAIN_HEADERS: [&str; 4] = ["content-type", "vary", "allow", "location"];

async fn check_plain(app: &TestApp, cases: &Value, what: &str) {
    for case in cases.as_array().expect("cases") {
        let method = case["method"].as_str().expect("a method");
        let path = case["path"].as_str().expect("a path");
        let (_, head) =
            RawSocket::exchange(app.address, &plain_request(method, path, app.address)).await;
        let at = format!("{what}: {method} {path}");
        assert_eq!(u64::from(head.status), case["status"], "{at}");
        assert_eq!(
            String::from_utf8_lossy(&head.body),
            case["body"].as_str().expect("a body"),
            "{at}"
        );
        assert_eq!(
            among(&head.headers_but_date(), &PLAIN_HEADERS),
            among(&golden_headers(&case["headers"]), &PLAIN_HEADERS),
            "{at}"
        );
    }
}

/// A UI folder as the recorder's: `index.html` alone.
fn ui_folder() -> TempDir {
    let folder = TempDir::new().expect("a temporary folder");
    std::fs::write(folder.path().join("index.html"), "<h1>voice-tutor</h1>").expect("index.html");
    folder
}

#[tokio::test]
async fn a_plain_request_to_the_socket_answers_as_starlette_did() {
    // Starlette's WebSocket route matches no HTTP request: `/ws/session` answers as an unknown
    // path does (404, never a 405 or a 307), and with the UI mounted, as a missing file does.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    check_plain(&app, &GOLDEN["plain"], "no UI").await;

    let ui = ui_folder();
    let settings = Settings {
        ui_dir: Some(ui.path().to_owned()),
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);
    check_plain(&app, &GOLDEN["plain_with_ui"], "the UI mounted").await;
}

/// `head` is the answer recorded in `golden`: status, every header but `date`, and the body.
fn assert_answer(head: &ws_support::Head, golden: &Value, at: &str) {
    assert_eq!(u64::from(head.status), golden["status"], "{at}");
    assert_eq!(
        head.headers_but_date(),
        golden_headers(&golden["headers"]),
        "{at}"
    );
    assert_eq!(
        String::from_utf8_lossy(&head.body),
        golden["body"].as_str().expect("a body"),
        "{at}"
    );
}

#[tokio::test]
async fn an_upgrade_anywhere_else_is_refused_with_403() {
    // Starlette closed a WebSocket on a path no route takes before accepting it, and uvicorn
    // answered that close with a 403, with the UI mounted too (its `StaticFiles` closes a
    // WebSocket the same way).
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    for case in GOLDEN["elsewhere"].as_array().expect("cases") {
        let path = case["path"].as_str().expect("a path");
        let (_, head) = RawSocket::handshake(app.address, path, &[]).await;
        assert_answer(&head, case, &format!("no UI: {path}"));
    }

    let ui = ui_folder();
    let settings = Settings {
        ui_dir: Some(ui.path().to_owned()),
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);
    for case in GOLDEN["elsewhere_with_ui"].as_array().expect("cases") {
        let path = case["path"].as_str().expect("a path");
        let (_, head) = RawSocket::handshake(app.address, path, &[]).await;
        assert_answer(&head, case, &format!("the UI mounted: {path}"));
    }
}

#[tokio::test]
async fn origins_are_let_in_as_python_let_them() {
    // `origin_allowed` (ws.py:22-29): no `Origin`, one of `VT_CORS_ORIGINS` as written, or an
    // origin whose netloc (after `//`, up to `/`, `?` or `#`, tabs removed as `urlsplit` removed
    // them) is the `Host` as sent. Each with `Host: voice-tutor.lan:8080`.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let host = GOLDEN["host"].as_str().expect("the host");
    for case in GOLDEN["origins"].as_array().expect("cases") {
        let origin = case["origin"].as_str();
        let headers: Vec<(&str, &str)> = origin
            .map(|origin| ("Origin", origin))
            .into_iter()
            .collect();
        let (_, head) =
            RawSocket::exchange(app.address, &upgrade_request("/ws/session", host, &headers)).await;
        // `urlsplit` raised on `http://[::1` (a 500); its netloc is not the Host: refused.
        let expected = match case["status"].as_u64() {
            Some(500) => 403,
            Some(status) => status,
            None => panic!("a status: {case}"),
        };
        assert_eq!(u64::from(head.status), expected, "Origin {origin:?}");
    }
}

#[tokio::test]
async fn a_refused_origin_gets_the_answer_uvicorn_gave() {
    // The route closed before accepting (ws.py:35-37), and uvicorn answered the handshake with
    // its 403: no body, `Connection: close`, nothing of CORS.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let (mut socket, head) = RawSocket::handshake(
        app.address,
        "/ws/session",
        &[("Origin", "https://evil.example")],
    )
    .await;

    assert_answer(&head, &GOLDEN["refused"], "a refused origin");
    assert_eq!(
        socket.frame(TIMEOUT).await,
        None,
        "the connection is closed"
    );
}

#[tokio::test]
async fn the_handshake_negotiates_no_compression() {
    // uvicorn accepted with `permessage-deflate` when the client offered it (golden
    // `accepted.deflate_offered`); the api does not negotiate it (Task 13).
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let offer = (
        "Sec-WebSocket-Extensions",
        "permessage-deflate; client_max_window_bits",
    );
    for headers in [vec![], vec![offer]] {
        let (_, head) = RawSocket::handshake(app.address, "/ws/session", &headers).await;

        assert_eq!(head.status, 101, "{headers:?}");
        assert_eq!(
            head.header("upgrade")
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("websocket")
        );
        assert_eq!(
            head.header("connection")
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("upgrade")
        );
        assert_eq!(head.header("sec-websocket-accept"), Some(ACCEPT));
        assert_eq!(head.header("sec-websocket-extensions"), None, "{headers:?}");
    }
    assert_eq!(
        GOLDEN["accepted"]["plain"]["sec-websocket-accept"], ACCEPT,
        "the key's answer, as uvicorn gave it"
    );
}

/// Each frame's close code and reason (`None` for a frame that is not a close).
fn close_of(frames: &[ws_support::RawFrame]) -> Vec<Option<(u16, String)>> {
    frames.iter().map(ws_support::RawFrame::close).collect()
}

/// The error code of a text frame.
fn code_of_frame(frame: &ws_support::RawFrame) -> String {
    assert_eq!(frame.opcode, TEXT, "{frame:?}");
    match parse_event(&String::from_utf8_lossy(&frame.payload)) {
        ServerEvent::ErrorEvent(error) => code_name(error.code),
        other => panic!("an error expected: {other:?}"),
    }
}

#[tokio::test]
async fn a_message_of_16_mib_is_taken() {
    // uvicorn's `ws_max_size`: a message of 16 MiB is read, and the session goes on (golden
    // `closes.binary_of_16_mib_then_a_bad_event`, `closes.text_of_16_mib`).
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let dance = br#"{"type": "dance", "v": 1}"#;

    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    socket.send(BINARY, true, &vec![0; SIXTEEN_MIB]).await;
    socket.send(TEXT, true, dance).await;
    let answer = socket.frame(TIMEOUT).await.expect("an answer");
    assert_eq!(code_of_frame(&answer), "bad_event");

    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    let mut array = vec![b' '; SIXTEEN_MIB];
    array[0] = b'[';
    array[SIXTEEN_MIB - 1] = b']';
    socket.send(TEXT, true, &array).await;
    let answer = socket.frame(TIMEOUT).await.expect("an answer");
    assert_eq!(code_of_frame(&answer), "bad_event");
}

#[tokio::test]
async fn a_message_over_16_mib_closes_with_1009() {
    // Golden `closes.binary_over_16_mib`, `text_over_16_mib` and `fragments_over_16_mib`: a close
    // frame with 1009 ("frame with 16777217 bytes exceeds limit of 16777216 bytes", websockets'
    // words, not compared), then the connection ends.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let half = SIXTEEN_MIB / 2;
    let cases: [(&str, Vec<u8>); 3] = [
        (
            "binary",
            ws_support::client_frame(BINARY, true, &vec![0; SIXTEEN_MIB + 1]),
        ),
        (
            "text",
            ws_support::client_frame(TEXT, true, &vec![b'a'; SIXTEEN_MIB + 1]),
        ),
        (
            "fragments",
            [
                ws_support::client_frame(BINARY, false, &vec![0; half]),
                ws_support::client_frame(CONTINUATION, true, &vec![0; half + 1]),
            ]
            .concat(),
        ),
    ];
    for (what, bytes) in cases {
        let mut socket = RawSocket::open(app.address, "/ws/session").await;
        let sending = socket.send_in_background(bytes);
        let frames = socket.frames_to_the_end(TIMEOUT).await;
        sending.abort();

        let closes = close_of(&frames);
        assert_eq!(closes.len(), 1, "{what}: {frames:?}");
        assert_eq!(
            closes[0].as_ref().map(|(code, _)| *code),
            Some(1009),
            "{what}"
        );
    }
    assert_eq!(GOLDEN["closes"]["binary_over_16_mib"][0][1][0], 1009);
}

#[tokio::test]
async fn invalid_utf8_closes_with_1007() {
    // Golden `closes.invalid_utf8`: uvicorn could not decode the text frame and closed with
    // 1007, then ended the connection.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    socket.send(TEXT, true, b"\xff\xfe").await;
    let frames = socket.frames_to_the_end(TIMEOUT).await;

    let codes: Vec<Option<u16>> = close_of(&frames)
        .into_iter()
        .map(|close| close.map(|(code, _)| code))
        .collect();
    assert_eq!(codes, [Some(1007)], "{frames:?}");
    assert_eq!(GOLDEN["closes"]["invalid_utf8"][0][1][0], 1007);
}

#[tokio::test]
async fn a_ping_and_a_close_from_the_client_are_answered() {
    // Golden `closes.client_ping` (a pong with the ping's payload, the socket still open) and
    // `closes.client_close` (the close echoed, then the end).
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    socket.send(PING, true, b"hi").await;
    let pong = socket.frame(TIMEOUT).await.expect("a pong");
    assert_eq!(
        (pong.opcode, pong.payload.as_slice()),
        (PONG, b"hi".as_slice())
    );
    socket
        .send(TEXT, true, br#"{"type": "dance", "v": 1}"#)
        .await;
    let answer = socket.frame(TIMEOUT).await.expect("still open");
    assert_eq!(code_of_frame(&answer), "bad_event");

    socket.send(CLOSE, true, &1000_u16.to_be_bytes()).await;
    let frames = socket.frames_to_the_end(TIMEOUT).await;
    assert_eq!(close_of(&frames), [Some((1000, String::new()))]);
}

#[tokio::test]
async fn session_end_closes_with_1000() {
    // Golden `closes.session_end`: `handle` answered false, and the route closed the socket
    // normally: 1000, no reason.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    socket
        .send(TEXT, true, br#"{"type": "session.end", "v": 1}"#)
        .await;
    let close = socket.frame(TIMEOUT).await.expect("a close");

    assert_eq!(close.close(), Some((1000, String::new())));
    assert_eq!(GOLDEN["closes"]["session_end"][0], json!([8, [1000, ""]]));
}

#[tokio::test]
async fn a_store_that_fails_at_the_start_drops_the_socket() {
    // Golden `closes.store_failure` (Task 10's `Err`): the settings store fails while the
    // conversation starts; the error left the route, and uvicorn dropped the connection without
    // a close frame.
    let app = spawn_app(&Settings::defaults(), broken_container());
    let mut socket = RawSocket::open(app.address, "/ws/session").await;
    socket
        .send(TEXT, true, br#"{"type": "session.start", "v": 1}"#)
        .await;
    let frames = socket.frames_to_the_end(TIMEOUT).await;

    assert_eq!(frames, [], "nothing before the end");
    assert_eq!(GOLDEN["closes"]["store_failure"], json!(["eof"]));
}

// ---------------------------------------------------------------- the keepalive, on a paused clock

/// Keeps the runtime busy, so a paused clock moves only when the test advances it: the runtime
/// never parks, and polls the sockets on each of its yields.
struct Spinner(tokio::task::JoinHandle<()>);

impl Spinner {
    fn start() -> Self {
        Self(tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        }))
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The api's router served on this runtime (and its clock), on a port of its own.
async fn serve_here() -> SocketAddr {
    let app = router(&Settings::defaults(), fake_container().container, None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("the app serves");
    });
    address
}

async fn advance(by: Duration) {
    tokio::time::advance(by).await;
}

/// Moves the paused clock to `at_ms` milliseconds after `since`.
async fn advance_to(since: tokio::time::Instant, at_ms: u64) {
    let at = since + Duration::from_millis(at_ms);
    advance(at.saturating_duration_since(tokio::time::Instant::now())).await;
}

fn expect_frame(polled: Polled, what: &str) -> ws_support::RawFrame {
    match polled {
        Polled::Frame(frame) => frame,
        other => panic!("{what} expected, {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_never_answers_a_ping_is_closed_with_1011() {
    // Golden `keepalive.never_answers`: a ping 20 s after the accept, and no pong within 20 s
    // closes with 1011 "keepalive ping timeout" (uvicorn's `ws_ping_interval` and
    // `ws_ping_timeout`), then the connection ends.
    let _spinner = Spinner::start();
    let address = serve_here().await;
    let mut socket = RawSocket::open(address, "/ws/session").await;

    advance(PING_INTERVAL.saturating_sub(Duration::from_millis(100))).await;
    assert_eq!(
        socket.after_settling().await,
        Polled::Nothing,
        "a ping before 20 s"
    );
    advance(Duration::from_millis(200)).await;
    let ping = expect_frame(socket.arrived().await, "a ping at 20 s");
    assert_eq!(ping.opcode, PING, "{ping:?}");
    advance(PING_TIMEOUT.saturating_sub(Duration::from_millis(200))).await;
    assert_eq!(
        socket.after_settling().await,
        Polled::Nothing,
        "closed before the pong's 20 s"
    );
    advance(Duration::from_millis(200)).await;
    let close = expect_frame(socket.arrived().await, "the close at 40 s");

    assert_eq!(
        close.close(),
        Some((1011, "keepalive ping timeout".to_owned()))
    );
    assert_eq!(socket.arrived().await, Polled::Ended);
    assert_eq!(
        GOLDEN["keepalive"]["never_answers"],
        json!([
            [9, 20, 4],
            [8, 40, [1011, "keepalive ping timeout"]],
            ["eof", 40]
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_that_answers_pings_stays_connected() {
    // Golden `keepalive.answers`: each pong keeps the socket, and the next ping comes about 20 s
    // on (uvicorn timed it from the pong, less the round trip).
    let _spinner = Spinner::start();
    let address = serve_here().await;
    let mut socket = RawSocket::open(address, "/ws/session").await;
    let accepted = tokio::time::Instant::now();

    // (quiet until, the ping by), in milliseconds from the accept.
    for (quiet, by) in [(19_800, 20_100), (39_800, 40_300), (59_800, 60_500)] {
        advance_to(accepted, quiet).await;
        assert_eq!(
            socket.after_settling().await,
            Polled::Nothing,
            "a frame before {quiet} ms"
        );
        advance_to(accepted, by).await;
        let ping = expect_frame(socket.arrived().await, &format!("a ping by {by} ms"));
        assert_eq!(ping.opcode, PING, "by {by} ms: {ping:?}");
        socket.send(PONG, true, &ping.payload).await;
    }

    assert_eq!(socket.after_settling().await, Polled::Nothing, "still open");
    assert_eq!(
        GOLDEN["keepalive"]["answers"],
        json!([[9, 20, 4], [9, 40, 4]])
    );
}

#[tokio::test(start_paused = true)]
async fn a_pong_that_does_not_echo_the_ping_does_not_count() {
    // uvicorn ignored a pong whose payload was not the ping's in flight (an unsolicited or stale
    // one): the socket is closed at 40 s as if none had come.
    let _spinner = Spinner::start();
    let address = serve_here().await;
    let mut socket = RawSocket::open(address, "/ws/session").await;

    advance(PING_INTERVAL + Duration::from_millis(100)).await;
    let ping = expect_frame(socket.arrived().await, "a ping at 20 s");
    let mut other = ping.payload.clone();
    other.push(b'!');
    socket.send(PONG, true, &other).await;
    advance(PING_TIMEOUT).await;
    let close = expect_frame(socket.arrived().await, "the close at 40 s");

    assert_eq!(
        close.close(),
        Some((1011, "keepalive ping timeout".to_owned()))
    );
}

// ---------------------------------------------------------------- the server: access lines, shutdown

/// The api as the binary serves it (`server::start`), on a runtime of its own whose every thread
/// logs into [`ServedApi::logs`].
struct ServedApi {
    runtime: Option<tokio::runtime::Runtime>,
    api: Option<RunningApi>,
    address: SocketAddr,
    logs: Logs,
    _folder: TempDir,
}

/// The production wiring's settings with everything it writes in `folder`, on `127.0.0.1`, a
/// port the system picks, and the speech servers where nothing listens.
fn served_settings(folder: &TempDir) -> Settings {
    let dir = folder.path();
    Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: format!("sqlite:///{}", dir.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: dir.join("secret.key"),
        keyring: false,
        notes_dir: dir.join("notes"),
        stt_base_url: refused_base(),
        tts_base_url: refused_base(),
        stt_gpu_base_url: refused_base(),
        ..Settings::defaults()
    }
}

impl ServedApi {
    async fn start(settings: Settings, folder: TempDir) -> Self {
        let logs = Logs::default();
        let dispatch = capture_into(&logs, async {
            tracing::dispatcher::get_default(tracing::Dispatch::clone)
        })
        .now_or_never()
        .expect("a future that is ready at once");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(tracing::dispatcher::set_default(&dispatch));
            })
            .build()
            .expect("the api's runtime");
        let api = runtime
            .spawn(vt_api::server::start(settings))
            .await
            .expect("the start ran")
            .unwrap_or_else(|error| panic!("the api does not start: {error}"));
        Self {
            address: api.local_addr(),
            runtime: Some(runtime),
            api: Some(api),
            logs,
            _folder: folder,
        }
    }

    /// `RunningApi::shutdown`, on the api's runtime.
    fn shutdown(&mut self) -> tokio::task::JoinHandle<Result<(), StartError>> {
        let api = self.api.take().expect("the api is running");
        self.runtime
            .as_ref()
            .expect("the api's runtime")
            .spawn(api.shutdown())
    }

    /// The messages logged at INFO that begin with `client`'s address.
    fn lines_of(&self, client: SocketAddr) -> Vec<String> {
        let prefix = format!("{client} - ");
        self.logs
            .lines()
            .into_iter()
            .filter(|line| line.text.starts_with(&prefix))
            .map(|line| format!("{} {}", line.level, line.text))
            .collect()
    }

    /// [`ServedApi::lines_of`], once there is one (or after a second), and a moment later: a
    /// second line would have come by then.
    async fn logged_for(&self, client: SocketAddr) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.lines_of(client).is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.lines_of(client)
    }
}

impl Drop for ServedApi {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            let entered = runtime.enter();
            drop(self.api.take());
            drop(entered);
            runtime.shutdown_background();
        }
    }
}

/// uvicorn's line for `case` of the golden's `access_lines`, at INFO, `{client}` filled in.
fn golden_line(case: &str, client: SocketAddr) -> Vec<String> {
    GOLDEN["access_lines"][case]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| {
            let message = line[1].as_str().expect("a message");
            format!("INFO {}", message.replace("{client}", &client.to_string()))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_access_lines_are_uvicorns() {
    // uvicorn's three lines for a WebSocket (it logged them as `uvicorn.error`): `[accepted]`,
    // a 403 for a close before accept, and an HTTP answer's status (the trusted hosts' 400, in
    // local mode); no HTTP access line for an upgrade. A plain GET keeps its HTTP line.
    let folder = TempDir::new().expect("a temporary folder");
    let api = ServedApi::start(served_settings(&folder), folder).await;

    let (accepted, head) = RawSocket::handshake(api.address, "/ws/session?x=1", &[]).await;
    assert_eq!(head.status, 101);
    assert_eq!(
        api.logged_for(accepted.client).await,
        golden_line("accepted", accepted.client)
    );
    drop(accepted);

    let (refused, head) = RawSocket::handshake(
        api.address,
        "/ws/session",
        &[("Origin", "https://evil.example")],
    )
    .await;
    assert_eq!(head.status, 403);
    assert_eq!(
        api.logged_for(refused.client).await,
        golden_line("refused_origin", refused.client)
    );

    let (elsewhere, head) = RawSocket::handshake(api.address, "/other", &[]).await;
    assert_eq!(head.status, 403);
    assert_eq!(
        api.logged_for(elsewhere.client).await,
        golden_line("elsewhere", elsewhere.client)
    );

    let (plain, head) = RawSocket::exchange(
        api.address,
        &plain_request("GET", "/ws/session", api.address),
    )
    .await;
    assert_eq!(head.status, 404);
    assert_eq!(
        api.logged_for(plain.client).await,
        golden_line("plain_get", plain.client)
    );

    // Local mode: another `Host` is refused before any route, with uvicorn's answer.
    let folder = TempDir::new().expect("a temporary folder");
    let engines = folder.path().join("engines");
    std::fs::create_dir_all(&engines).expect("the engines folder");
    // Local mode needs its models folder (Task 11). The engines folder is empty: the router's
    // start fails and is retried in the background, which no line asserted here is about.
    let models = folder.path().join("data").join("models");
    std::fs::create_dir_all(&models).expect("the models folder");
    let settings = Settings {
        local_engines_dir: Some(engines),
        speech_models_dir: Some(models),
        ..served_settings(&folder)
    };
    let local = ServedApi::start(settings, folder).await;
    let request = upgrade_request("/ws/session", "evil.example", &[]);
    let (rebound, head) = RawSocket::exchange(local.address, &request).await;
    assert_answer(
        &head,
        &GOLDEN["trusted_hosts"],
        "another host in local mode",
    );
    assert_eq!(
        local.logged_for(rebound.client).await,
        golden_line("trusted_hosts", rebound.client)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_open_conversations_with_1012_and_waits_for_them() {
    // Review Focus 5 in-process (golden `closes.shutdown`): a conversation is open, its
    // correction still on its way, when the api shuts down. The socket is closed at once with
    // 1012 (Service Restart), as uvicorn's shutdown closed it; the shutdown then waits for the
    // conversation's close (the correction's grace, then the record saved) before the
    // container's.
    let providers = Providers::start();
    let correction_takes = Duration::from_secs(2);
    providers.delay_corrections(correction_takes);
    let folder = TempDir::new().expect("a temporary folder");
    let notes_dir = folder.path().join("notes");
    let settings = Settings {
        llm_provider: ProviderKind::OpenaiCompatible,
        llm_base_url: url_of(&providers.url("llm")),
        llm_model: "m".to_owned(),
        ..served_settings(&folder)
    };
    let mut api = ServedApi::start(settings, folder).await;
    let mut ws = open(&format!("ws://{}/ws/session", api.address), &[]).await;
    ws.start().await;
    ws.send_json(&json!({"type": "input.text", "v": 1, "text": "I have went to the beach"}))
        .await;
    ws.until("turn.metrics").await;
    let deadline = Instant::now() + TIMEOUT;
    while providers.served().len() < 2 {
        assert!(Instant::now() < deadline, "the correction was never asked");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let began = Instant::now();
    let shutting_down = api.shutdown();
    let closed = ws.closing().await;
    let closed_after = began.elapsed();
    let _ = ws.try_next(Duration::from_millis(200)).await; // the client's close goes back
    let shut_down = tokio::time::timeout(GRACEFUL_SHUTDOWN + Duration::from_secs(3), shutting_down)
        .await
        .expect("the shutdown ends")
        .expect("the shutdown ran");
    let took = began.elapsed();

    assert_eq!(closed, Frame::Close(Some(1012), String::new()));
    assert!(
        closed_after < correction_takes,
        "the 1012 waited {closed_after:?}"
    );
    assert!(shut_down.is_ok(), "{shut_down:?}");
    assert!(
        took >= correction_takes.saturating_sub(Duration::from_millis(300)),
        "the shutdown did not wait for the correction: {took:?}"
    );
    assert!(took < GRACEFUL_SHUTDOWN, "{took:?}");
    let [(meta, body)] = &learning_support::notes(&notes_dir)[..] else {
        panic!(
            "one note in {}:\n{}",
            notes_dir.display(),
            api.logs
                .lines()
                .into_iter()
                .map(|line| line.text)
                .collect::<Vec<_>>()
                .join("\n")
        );
    };
    assert_eq!(meta["type"], "session");
    assert!(body.contains("**You:** I have went to the beach"), "{body}");
    assert_eq!(
        GOLDEN["closes"]["shutdown"],
        json!([[8, [1012, ""]], "eof"])
    );
}

// ---------------------------------------------------------------- the audit of Task 13

/// `text` as latin-1 bytes, as uvicorn read a header (every char below U+0100).
fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).expect("a latin-1 character"))
        .collect()
}

/// The golden's request, its `Host` naming `address`.
fn golden_request(case: &Value, address: SocketAddr) -> Vec<u8> {
    let request = case["request"].as_str().expect("a request");
    let lines: Vec<String> = request
        .split("\r\n")
        .map(|line| {
            if line.starts_with("Host: ") {
                format!("Host: {address}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    latin1(&lines.join("\r\n"))
}

/// The malformed handshakes whose whole answer is compared; the others by status (websockets
/// chained `binascii`'s own words onto a key that is not base64).
const MALFORMED_COMPARED: [&str; 6] = [
    "no_key",
    "version_8",
    "no_version",
    "post",
    "no_key_elsewhere",
    "no_key_refused_origin",
];

#[tokio::test]
async fn malformed_handshakes_get_the_answers_websockets_gave() {
    // Golden `malformed`: websockets judged the handshake before the app ran, so a handshake
    // without a key, with another version, or a POST got websockets' own answer, on any path and
    // from any origin (the path and the origin are the app's checks, after it); `Connection` is a
    // token list, and `Upgrade` any case.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    for case in GOLDEN["malformed"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("a name");
        let (_, head) = RawSocket::exchange(app.address, &golden_request(case, app.address)).await;
        if MALFORMED_COMPARED.contains(&name) {
            assert_answer(&head, case, name);
        } else {
            assert_eq!(u64::from(head.status), case["status"], "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_handshakes_write_no_access_line() {
    // Golden `malformed[].access_lines`: uvicorn logged a WebSocket line only once the app ran;
    // a handshake websockets refused first left none.
    let folder = TempDir::new().expect("a temporary folder");
    let api = ServedApi::start(served_settings(&folder), folder).await;
    for case in GOLDEN["malformed"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("a name");
        let (socket, _) =
            RawSocket::exchange(api.address, &golden_request(case, api.address)).await;
        let expected: Vec<String> = case["access_lines"]
            .as_array()
            .expect("lines")
            .iter()
            .map(|line| {
                let message = line[1].as_str().expect("a message");
                format!(
                    "INFO {}",
                    message.replace("{client}", &socket.client.to_string())
                )
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(api.lines_of(socket.client), expected, "{name}");
    }
}

#[tokio::test]
async fn origins_past_ascii_are_refused() {
    // Golden `latin1_origins`: uvicorn read the `Origin` as latin-1, and such an origin is
    // neither an allowed one nor the `Host`'s: 403. Unreadable as text, it is still an origin,
    // never a missing one.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let host = GOLDEN["host"].as_str().expect("the host");
    for case in GOLDEN["latin1_origins"].as_array().expect("cases") {
        let origin = case["origin"].as_str().expect("an origin");
        let mut request = upgrade_request("/ws/session", host, &[]);
        request.truncate(request.len() - 2); // the blank line comes after the origin
        request.extend(b"Origin: ");
        request.extend(latin1(origin));
        request.extend(b"\r\n\r\n");
        let (_, head) = RawSocket::exchange(app.address, &request).await;

        assert_eq!(u64::from(head.status), case["status"], "Origin {origin:?}");
    }
}

#[tokio::test]
async fn bad_events_are_answered_as_python_wrote_them() {
    // Golden `bad_events`: each text frame that is not a client event gets its `bad_event`, the
    // frame as Python's `model_dump_json` wrote it (pydantic's message within), and the session
    // goes on.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    for case in GOLDEN["bad_events"].as_array().expect("cases") {
        let text = case["text"].as_str().expect("a text");
        let expected = case["frame"].as_str().expect("a frame");
        let mut socket = RawSocket::open(app.address, "/ws/session").await;
        socket.send(TEXT, true, text.as_bytes()).await;
        let frame = socket.frame(TIMEOUT).await.expect("an answer");

        assert_eq!(frame.opcode, TEXT, "{text:?}: {frame:?}");
        assert_eq!(
            String::from_utf8_lossy(&frame.payload),
            expected,
            "{text:?}"
        );
    }
}

/// The learning folder's first look takes `delay` (a drive spinning up): the memory a
/// conversation's start reads is slow to come.
struct SlowFirst {
    delay: Duration,
    slept: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl notebook_support::Behaviour for SlowFirst {
    async fn before(
        &self,
        _call: &notebook_support::Call,
    ) -> Result<(), vt_api::ports::notebook::FolderError> {
        if !self.slept.swap(true, Ordering::SeqCst) {
            tokio::time::sleep(self.delay).await;
        }
        Ok(())
    }
}

/// The wiring with a learning folder whose first look takes `delay`.
async fn slow_memory_app(delay: Duration) -> Wiring {
    let slept = Arc::new(AtomicBool::new(false));
    let folders: FolderStoreFactory = Arc::new(
        move |root: &std::path::Path| -> Arc<dyn vt_api::ports::notebook::FolderStore> {
            Arc::new(notebook_support::Double::over(
                Arc::new(vt_api::adapters::local_folder::LocalFolderStore::new(
                    root.to_path_buf(),
                )),
                SlowFirst {
                    delay,
                    slept: Arc::clone(&slept),
                },
            ))
        },
    );
    Wiring::with(
        Providers::start(),
        Options {
            folders: Some(folders),
            ..Options::default()
        },
    )
    .await
}

#[tokio::test]
async fn a_client_gone_before_its_answer_is_not_an_exception() {
    // ws.py:61-66: the client leaves while `session.start` reads the learning folder. Sending
    // `session.ready` then fails; Starlette raised that as `WebSocketDisconnect`, which the route
    // suppressed: no "Exception in ASGI application" (that was for a real failure, as a settings
    // store's), and the conversation is closed all the same. It had no turn: the notebook keeps
    // no note of it (`save_session` skips an empty record, as Python's did).
    let wiring = slow_memory_app(Duration::from_millis(300)).await;
    let mut ws = open(&format!("ws://{}/ws/session", wiring.app.address), &[]).await;
    ws.send_json(&start()).await;
    ws.leave().await;
    tokio::time::sleep(Duration::from_millis(800)).await; // the memory's 0.3 s, then the close

    let errors: Vec<String> = wiring
        .app
        .logs()
        .lines()
        .into_iter()
        .filter(|line| line.level == "ERROR")
        .map(|line| format!("{}: {}", line.target, line.text))
        .collect();
    assert_eq!(errors, Vec::<String>::new());
    assert!(!wiring.environment_busy());
    assert_eq!(wiring.notes(), Vec::<(Value, String)>::new());
}

#[tokio::test]
async fn a_ping_while_an_event_is_handled_is_answered() {
    // uvicorn read the socket again as soon as the route took an event: a ping that comes while
    // `session.start` reads the learning folder is answered at once, before `session.ready`.
    let wiring = slow_memory_app(Duration::from_secs(2)).await;
    let mut socket = RawSocket::open(wiring.app.address, "/ws/session").await;
    socket
        .send(TEXT, true, br#"{"type": "session.start", "v": 1}"#)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    socket.send(PING, true, b"busy?").await;
    let first = socket.frame(TIMEOUT).await.expect("a frame");

    assert_eq!(
        (first.opcode, first.payload.as_slice()),
        (PONG, b"busy?".as_slice())
    );
    let ready = socket.frame(TIMEOUT).await.expect("session.ready");
    assert_eq!(ready.opcode, TEXT);
    assert_eq!(
        parse_event(&String::from_utf8_lossy(&ready.payload)).tag(),
        "session.ready"
    );
}

#[tokio::test]
async fn a_close_from_the_client_mid_reply_is_echoed_and_ends_the_conversation() {
    // uvicorn answered the client's close at once (the echo, then the end of the connection),
    // whatever the session was doing; the conversation then closed: its partial reply kept as
    // interrupted, saved once, its provider let go.
    let providers = Providers::start();
    providers.hold_replies();
    let wiring = Wiring::with(providers, Options::default()).await;
    let mut socket = RawSocket::open(wiring.app.address, "/ws/session").await;
    socket
        .send(TEXT, true, br#"{"type": "session.start", "v": 1}"#)
        .await;
    socket
        .send(
            TEXT,
            true,
            br#"{"type": "input.text", "v": 1, "text": "I have went to the beach"}"#,
        )
        .await;
    let mut kinds = Vec::new();
    while !kinds.contains(&"assistant.text.delta") {
        let frame = socket.frame(TIMEOUT).await.expect("an event");
        kinds.push(parse_event(&String::from_utf8_lossy(&frame.payload)).tag());
    }

    socket.send(CLOSE, true, &1000_u16.to_be_bytes()).await;
    let frames = socket.frames_to_the_end(TIMEOUT).await;
    wiring.saved(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (last, before) = frames.split_last().expect("the close's echo");
    assert_eq!(last.close(), Some((1000, String::new())), "{frames:?}");
    assert!(
        before.iter().all(|frame| frame.opcode == TEXT),
        "{frames:?}"
    );
    let [(_, body)] = &wiring.notes()[..] else {
        panic!("one note, saved once: {:?}", wiring.notes());
    };
    assert!(
        body.contains(&format!("**Tutor:** {} *(interrupted)*", REPLY_CHUNKS[0])),
        "{body}"
    );
    assert!(!wiring.environment_busy());
}

#[tokio::test]
async fn barge_in_over_the_socket_leaves_no_audio_of_an_interrupted_reply() {
    // Review Focus 1 through the socket, its sends cut short as they race for it: ten turns
    // typed at once while the tutor speaks. Every binary frame comes between its reply's
    // `assistant.audio.started` and the end of that reply's voice (`assistant.audio.done`, or
    // `assistant.text.done` interrupted); the last turn is answered whole.
    let wiring = Wiring::start().await;
    let mut ws = wiring.open().await;
    ws.send_json(&json!({"type": "session.start", "v": 1, "speak": true}))
        .await;
    ws.events(1).await;
    for turn in 1..=10 {
        ws.send_json(&json!({"type": "input.text", "v": 1, "text": format!("Turn {turn}")}))
            .await;
    }
    let mut frames = Vec::new();
    loop {
        let received = ws.until("turn.metrics").await;
        let last = received.last().cloned();
        frames.extend(received);
        if let Some(Received::Event(ServerEvent::TurnMetrics(metrics))) = last
            && metrics.turn_id == "t10"
        {
            break;
        }
    }
    ws.end().await;

    let mut speaking: Option<String> = None;
    for (index, frame) in frames.iter().enumerate() {
        match frame {
            Received::Audio(_) => assert!(
                speaking.is_some(),
                "audio out of any reply's voice at frame {index}: {:?}",
                frames.iter().map(Received::kind).collect::<Vec<_>>()
            ),
            Received::Event(ServerEvent::AssistantAudioStarted(started)) => {
                speaking = Some(started.turn_id.clone());
            }
            Received::Event(ServerEvent::AssistantAudioDone(done))
                if speaking.as_deref() == Some(done.turn_id.as_str()) =>
            {
                speaking = None;
            }
            Received::Event(ServerEvent::AssistantTextDone(done))
                if done.interrupted && speaking.as_deref() == Some(done.turn_id.as_str()) =>
            {
                speaking = None;
            }
            Received::Event(_) => {}
        }
    }
    let last_done = frames.iter().rev().find_map(|frame| match frame {
        Received::Event(ServerEvent::AssistantTextDone(done)) => Some(done.clone()),
        _ => None,
    });
    let last_done = last_done.expect("the last reply");
    assert_eq!(
        (
            last_done.turn_id.as_str(),
            last_done.text.as_str(),
            last_done.interrupted
        ),
        ("t10", REPLY, false)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shutdown_ends_the_connection_right_after_its_1012() {
    // Golden `closes.shutdown`, read by a client that never answers a close: uvicorn's shutdown
    // wrote the 1012 and closed the transport at once (`WebSocketsSansIOProtocol.shutdown`); it
    // did not wait for the client's answer (only a close the app sent did, for 10 s).
    let folder = TempDir::new().expect("a temporary folder");
    let mut api = ServedApi::start(served_settings(&folder), folder).await;
    let mut socket = RawSocket::open(api.address, "/ws/session").await;

    let began = Instant::now();
    let shutting_down = api.shutdown();
    let close = socket.frame(TIMEOUT).await.expect("the 1012");
    let ended = tokio::time::timeout(Duration::from_secs(1), socket.frame(TIMEOUT)).await;
    let shut_down = tokio::time::timeout(GRACEFUL_SHUTDOWN, shutting_down)
        .await
        .expect("the shutdown ends")
        .expect("the shutdown ran");
    let took = began.elapsed();

    assert_eq!(close.close(), Some((1012, String::new())));
    assert_eq!(
        ended.ok(),
        Some(None),
        "the connection did not end within 1 s of the 1012"
    );
    assert!(shut_down.is_ok(), "{shut_down:?}");
    assert!(took < Duration::from_secs(3), "the shutdown took {took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_cannot_queue_frames_while_an_event_is_handled() {
    // uvicorn read no more of the socket once a message waited for the route
    // (`pause_reading`, until the route took it): a client that streams audio while
    // `session.start` is handled is held back by TCP (its buffers, some tens of MiB here), not
    // queued without end in the api.
    let wiring = slow_memory_app(Duration::from_secs(3)).await;
    let socket = RawSocket::open(wiring.app.address, "/ws/session").await;
    socket
        .send(TEXT, true, br#"{"type": "session.start", "v": 1}"#)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sent = Arc::new(AtomicUsize::new(0));
    let one_mib = ws_support::client_frame(BINARY, true, &vec![0; 1 << 20]);
    let writing = socket.repeat_in_background(one_mib, 160, Arc::clone(&sent));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let taken = sent.load(Ordering::SeqCst);
    writing.abort();

    assert!(
        taken <= 64,
        "{taken} MiB taken while the session was busy with session.start"
    );
}

/// The frames of the golden's `protocol_errors`, by name (`record_ws_api.py`'s
/// `PROTOCOL_ERRORS`).
fn protocol_error(name: &str) -> Vec<u8> {
    let frame = ws_support::client_frame;
    match name {
        "unmasked" => {
            let payload = br#"{"type": "dance", "v": 1}"#;
            let mut bytes = vec![0x80 | TEXT, u8::try_from(payload.len()).expect("short")];
            bytes.extend_from_slice(payload);
            bytes
        }
        "reserved_bits" => {
            let mut bytes = frame(TEXT, true, b"hi");
            bytes[0] |= 0x40;
            bytes
        }
        "unknown_opcode" => frame(0x3, true, b"hi"),
        "long_ping" => frame(PING, true, &[b'p'; 126]),
        "fragmented_ping" => frame(PING, false, b"hi"),
        "lone_continuation" => frame(CONTINUATION, true, b"hi"),
        "text_inside_fragments" => [frame(BINARY, false, b"ab"), frame(TEXT, true, b"hi")].concat(),
        "close_code_999" => frame(CLOSE, true, &999_u16.to_be_bytes()),
        "close_of_one_byte" => frame(CLOSE, true, &[0x03]),
        "close_reason_not_utf8" => frame(CLOSE, true, &[0x03, 0xE8, 0xFF]),
        other => panic!("no frames for {other}"),
    }
}

#[tokio::test]
async fn frames_that_break_the_protocol_close_as_websockets_closed() {
    // Golden `protocol_errors`: websockets failed the connection with a close frame, 1002 for a
    // protocol error (1007 for a close reason that is not UTF-8), then ended it. The reasons
    // (websockets' words) are not compared, as for 1009 and 1007.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    for (name, recorded) in GOLDEN["protocol_errors"].as_object().expect("cases") {
        let expected: Vec<Option<u64>> = recorded
            .as_array()
            .expect("frames")
            .iter()
            .filter(|frame| frame.is_array())
            .map(|frame| frame[1][0].as_u64())
            .collect();
        let mut socket = RawSocket::open(app.address, "/ws/session").await;
        socket.send_bytes(&protocol_error(name)).await;
        let frames = socket.frames_to_the_end(TIMEOUT).await;
        let codes: Vec<Option<u64>> = close_of(&frames)
            .into_iter()
            .map(|close| close.map(|(code, _)| u64::from(code)))
            .collect();

        assert_eq!(codes, expected, "{name}: {frames:?}");
    }
}
