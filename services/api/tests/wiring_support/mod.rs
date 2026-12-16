//! The fakes of `local_wiring`: local mode built by `build_container_with`, with nothing real
//! but the database, the models folder and loopback HTTP.
//!
//! They stand in for those of Python's `tests/unit/test_local_wiring.py` (244-509 and 673-745):
//! - [`FakeLauncher`] "runs" `llama-server` as an HTTP server of this process on the port of its
//!   argv, with the key of its environment, answering as the pinned router (b12556) does
//!   ([`RouterState`]); with a [`WhisperState`] it serves `whisper-server` the same way. Without
//!   them an engine runs, and answers nothing, until it is stopped;
//! - [`FakeProbe`] says every engine is healthy: the fake servers listen before their launch
//!   returns;
//! - [`FakeSystem`] is this computer's hardware, for the system report;
//! - [`NobodyHome`] counts connections and hangs up: Docker's servers in local mode, which
//!   nothing may call, or a provider that is not there;
//! - [`LayingOut`] is local mode's models folder whose downloads lay their model out at once
//!   (Python patched `HfModelFiles.download`).
//!
//! The router's key is the container's own, new for each start: nothing here prints it, and
//! [`Started`] does not derive `Debug`.

#![allow(dead_code, reason = "each test uses part of the fakes")]

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};
use url::Url;
use vt_api::adapters::hf_download::Hub;
use vt_api::adapters::model_files::HfModelFiles;
use vt_api::config::Settings;
use vt_api::container::{Container, Overrides, Resources, build_container_with};
use vt_api::domain::engines::RouterModel;
use vt_api::domain::local_models::{LocalChatEntry, chat_single_file_repos, local_chat_entry};
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, KOKORO_ALIAS, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE,
    SpeechSettingsError, single_file_repos, split_model_id,
};
use vt_api::ports::engines::{EngineProcess, HealthProbe, LaunchError, ProcessLauncher};
use vt_api::ports::notebook::Homes;
use vt_api::ports::speech::{DownloadFailure, ModelFiles};
use vt_api::ports::system::SystemProbe;
use vt_contracts::local::{EngineName, GpuInfo};
use vt_contracts::speech::DownloadProgress;

/// A guard against a hang only.
pub const REAL_TIMEOUT: Duration = Duration::from_secs(20);

/// What a model error of the local router ends with (`openai_chat::MEMORY_HINT`).
pub const HINT: &str = "Try a smaller local model in Settings → Language model.";

/// The snapshot every laid-out model sits in.
pub const COMMIT: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

/// The chat models and the voice the router keeps loaded at once (`--models-max`).
pub const MODELS_MAX: u32 = 2;

/// The memory and disk [`FakeSystem`] reports, in MiB.
pub const RAM_TOTAL_MB: i64 = 16_384;
pub const RAM_AVAILABLE_MB: i64 = 12_288;
pub const DISK_FREE_MB: i64 = 50_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

/// The medium tier: "This computer"'s model, and the one the fake router serves.
#[must_use]
pub fn medium() -> &'static LocalChatEntry {
    local_chat_entry("chat-medium").expect("the medium tier")
}

// ---------------------------------------------------------------- waiting

/// `future`, or a panic naming `what` after [`REAL_TIMEOUT`].
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(REAL_TIMEOUT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} took longer than {REAL_TIMEOUT:?}"))
}

/// Whether `condition` holds within `limit` (real time), looking every 20 ms.
pub async fn holds_within(limit: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while !condition() {
        if tokio::time::Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// The only item of `items`; it says how many there were otherwise, never what they hold.
#[track_caller]
pub fn the_one<T>(items: Vec<T>, what: &str) -> T {
    let count = items.len();
    let mut items = items.into_iter();
    match (items.next(), items.next()) {
        (Some(item), None) => item,
        _ => panic!("expected one {what}, found {count}"),
    }
}

// ---------------------------------------------------------------- the models folder

#[must_use]
pub fn repo_folder(repo: &str) -> String {
    format!("models--{}", repo.replace('/', "--"))
}

/// Review Focus 1: a user name with a space and accents (`C:\Users\José Pérez\…`).
#[must_use]
pub fn models_dir(tmp: &Path) -> PathBuf {
    tmp.join("José Pérez").join("voice tutor").join("models")
}

/// The app's data folder (Tauri's `app_data_dir`): `models/`, and the api's `run/` and `logs/`
/// beside it.
#[must_use]
pub fn data_dir(tmp: &Path) -> PathBuf {
    tmp.join("José Pérez").join("voice tutor")
}

/// A single-file model's file in its snapshot.
#[must_use]
pub fn file_of(models_dir: &Path, model_id: &str) -> PathBuf {
    let (repo, file) = split_model_id(model_id).expect("a model id");
    let file = file.expect("a single-file model");
    snapshot_of(models_dir, &repo).join(file)
}

fn snapshot_of(models_dir: &Path, repo: &str) -> PathBuf {
    models_dir
        .join(repo_folder(repo))
        .join("snapshots")
        .join(COMMIT)
}

/// A finished download, in the Hugging Face cache layout `HfModelFiles` reads: `refs/main` names
/// a snapshot that holds the file (or Kokoro's two files).
pub fn lay_out(models_dir: &Path, model_id: &str) {
    let (repo, file) = split_model_id(model_id).expect("a model id");
    let folder = models_dir.join(repo_folder(&repo));
    std::fs::create_dir_all(folder.join("refs")).expect("refs/");
    std::fs::write(folder.join("refs").join("main"), COMMIT).expect("refs/main");
    let snapshot = snapshot_of(models_dir, &repo);
    std::fs::create_dir_all(&snapshot).expect("the snapshot");
    let names = match file {
        Some(file) => vec![file],
        None => vec![KOKORO_MODEL_FILE.to_owned(), KOKORO_MMPROJ_FILE.to_owned()],
    };
    for name in names {
        std::fs::write(snapshot.join(name), b"GGUF").expect("a model file");
    }
}

/// Kokoro as the router serves it from the models folder: its model and its `mmproj`.
#[must_use]
pub fn kokoro(models_dir: &Path) -> RouterModel {
    let snapshot = snapshot_of(models_dir, &LOCAL_VOICE.model_id);
    RouterModel {
        alias: KOKORO_ALIAS.to_owned(),
        model: snapshot.join(KOKORO_MODEL_FILE),
        mmproj: Some(snapshot.join(KOKORO_MMPROJ_FILE)),
        ctx_size: None,
    }
}

/// A local chat model as the router serves it from the models folder.
#[must_use]
pub fn chat(models_dir: &Path, entry: &LocalChatEntry) -> RouterModel {
    RouterModel {
        alias: entry.alias.to_owned(),
        model: file_of(models_dir, entry.model_id),
        mmproj: None,
        ctx_size: None,
    }
}

/// The repositories local mode's models folder fetches one file of at a time: the whisper.cpp
/// catalog's, with `DEFAULT_GPU_MODEL`, and the local chat tiers'.
#[must_use]
pub fn local_single_file_repos() -> BTreeSet<String> {
    let mut repos = single_file_repos(DEFAULT_GPU_MODEL);
    repos.extend(chat_single_file_repos());
    repos
}

/// Local mode's models folder, whose downloads lay their model out at once instead of fetching
/// it. Everything else is `HfModelFiles`', over the same folder.
pub struct LayingOut {
    files: HfModelFiles,
    models_dir: PathBuf,
}

impl LayingOut {
    #[must_use]
    pub fn new(models_dir: &Path) -> Self {
        let nowhere = Hub {
            endpoint: Url::parse("http://127.0.0.1:9").expect("a URL"),
            token: None,
        };
        Self {
            files: HfModelFiles::new(
                models_dir.to_owned(),
                local_single_file_repos(),
                nowhere,
                true,
            ),
            models_dir: models_dir.to_owned(),
        }
    }
}

#[async_trait]
impl ModelFiles for LayingOut {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        self.files.progress()
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        tokio::task::yield_now().await;
        lay_out(&self.models_dir, model_id);
        Ok(())
    }

    async fn cancel(&self) {
        self.files.cancel().await;
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        self.files.delete(model_id).await
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        self.files.incomplete().await
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        self.files.present(model_ids).await
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        self.files.snapshot_path(model_id).await
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        self.files.snapshot_dir(model_id).await
    }

    fn cleanup(&self) {
        self.files.cleanup();
    }
}

/// The session notes written under `folder`, at any depth, sorted.
#[must_use]
pub fn notes_under(folder: &Path) -> Vec<PathBuf> {
    fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.is_dir() {
                walk(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, &mut found);
    found.sort();
    found
}

// ---------------------------------------------------------------- settings and the container

/// Docker's servers, where a test needs no listener: nothing may call them.
#[must_use]
pub fn nobody() -> Url {
    Url::parse("http://127.0.0.1:9/v1").expect("a URL")
}

/// Local mode as the desktop app starts the api. Docker's servers are `elsewhere`.
#[must_use]
pub fn local_settings(tmp: &Path, elsewhere: &Url) -> Settings {
    let engines_dir = tmp.join("engines");
    std::fs::create_dir_all(&engines_dir).expect("the engines' folder");
    let models_dir = models_dir(tmp);
    std::fs::create_dir_all(&models_dir).expect("the models folder");
    Settings {
        database_url: format!("sqlite:///{}", tmp.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: tmp.join("secret.key"),
        keyring: false,
        notes_dir: tmp.join("notes"),
        local_engines_dir: Some(engines_dir),
        speech_models_dir: Some(models_dir),
        stt_base_url: elsewhere.clone(),
        tts_base_url: elsewhere.clone(),
        stt_gpu_base_url: elsewhere.clone(),
        llm_base_url: elsewhere.clone(),
        ..Settings::defaults()
    }
}

/// Docker, the client's backend and development: no `VT_LOCAL_ENGINES_DIR`.
#[must_use]
pub fn docker_settings(tmp: &Path, speaches: &Url) -> Settings {
    Settings {
        database_url: format!("sqlite:///{}", tmp.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: tmp.join("secret.key"),
        keyring: false,
        notes_dir: tmp.join("notes"),
        stt_base_url: speaches.clone(),
        tts_base_url: speaches.clone(),
        stt_gpu_base_url: speaches.clone(),
        llm_base_url: nobody(),
        ..Settings::defaults()
    }
}

/// Python's `build_container(launcher=, probe=)`, and this computer's hardware.
#[must_use]
pub fn overrides(launcher: &Arc<FakeLauncher>, system: &Arc<FakeSystem>) -> Overrides {
    Overrides {
        launcher: Some(Arc::clone(launcher) as Arc<dyn ProcessLauncher>),
        probe: Some(Arc::new(FakeProbe)),
        system: Some(Arc::clone(system) as Arc<dyn SystemProbe>),
        ..Overrides::default()
    }
}

/// `build_container_with(settings, overrides)` on the test's runtime, or a panic with the reason
/// the api does not start.
pub async fn start(settings: &Settings, overrides: Overrides) -> (Arc<Container>, Resources) {
    within("the api's start", build_container_with(settings, overrides))
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"))
}

/// The container's end, as the server's shutdown ends it: the notebook, the downloads and the
/// resources closed together, the engines stopped beside them, then the resources dropped.
pub async fn close(container: &Container, resources: Resources) {
    let engines = async {
        if let Some(engines) = &container.engines {
            engines.close().await;
        }
    };
    let setup = async {
        if let Some(setup) = &container.setup {
            setup.close().await;
        }
    };
    let local_models = async {
        if let Some(local_models) = &container.local_models {
            local_models.close().await;
        }
    };
    within("the container's close", async {
        tokio::join!(
            container.notebook.close(),
            resources.close(),
            setup,
            local_models,
            engines
        );
    })
    .await;
    drop(resources);
}

/// Whether the database was left open: its write-ahead log goes with its last connection.
#[must_use]
pub fn database_left_open(tmp: &Path) -> bool {
    tmp.join("voice-tutor.db-wal").exists()
}

// ---------------------------------------------------------------- nobody home

#[derive(Default)]
struct Calls {
    connections: usize,
    /// The head of each request that reached it.
    received: Vec<u8>,
}

/// A port that counts connections, keeps each request's head and hangs up.
pub struct NobodyHome {
    /// `http://127.0.0.1:<port>`.
    pub root: String,
    /// `<root>/v1`, as an OpenAI-compatible server's base URL.
    pub url: Url,
    calls: Arc<Mutex<Calls>>,
    task: JoinHandle<()>,
}

impl NobodyHome {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let port = listener.local_addr().expect("its address").port();
        let calls = Arc::new(Mutex::new(Calls::default()));
        let counted = Arc::clone(&calls);
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                lock(&counted).connections += 1;
                let counted = Arc::clone(&counted);
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    let read = async {
                        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(count) => head.extend_from_slice(&chunk[..count]),
                            }
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(2), read).await;
                    lock(&counted).received.extend_from_slice(&head);
                });
            }
        });
        let root = format!("http://127.0.0.1:{port}");
        Self {
            url: Url::parse(&format!("{root}/v1")).expect("a URL"),
            root,
            calls,
            task,
        }
    }

    #[must_use]
    pub fn connections(&self) -> usize {
        lock(&self.calls).connections
    }

    /// Whether the heads received hold `bytes`.
    #[must_use]
    pub fn received_holds(&self, bytes: &[u8]) -> bool {
        !bytes.is_empty()
            && lock(&self.calls)
                .received
                .windows(bytes.len())
                .any(|window| window == bytes)
    }
}

impl Drop for NobodyHome {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------- the fake router

/// The body of a llama.cpp error.
#[must_use]
pub fn llama_body(status: u16, message: &str) -> Value {
    llama_error_body(status, message, "server_error")
}

fn llama_error_body(status: u16, message: &str, kind: &str) -> Value {
    json!({"error": {"code": status, "message": message, "type": kind}})
}

fn llama_error(status: StatusCode, message: &str, kind: &str) -> Response {
    let body = llama_error_body(status.as_u16(), message, kind);
    (status, Json(body)).into_response()
}

fn answer(status: u16, body: &Value) -> Response {
    let status = StatusCode::from_u16(status).expect("a status");
    (status, Json(body.clone())).into_response()
}

struct RouterBook {
    models: Vec<String>,
    voices: Vec<String>,
    /// b12556 says success at once, and loads in the background.
    load_answer: (u16, Value),
    /// `None`: a reply.
    chat_answer: Option<(u16, Value)>,
    loads: Vec<String>,
    chats: Vec<String>,
    speech: Vec<Value>,
    /// Requests without the router's key.
    refused: Vec<String>,
    /// Its error answers repeat the key the request carried, as a careless server might.
    echo_key: bool,
}

/// What the fake router serves, and what it was asked. Its answers are b12556's.
pub struct RouterState(Mutex<RouterBook>);

impl Default for RouterState {
    fn default() -> Self {
        Self(Mutex::new(RouterBook {
            models: vec![KOKORO_ALIAS.to_owned(), medium().alias.to_owned()],
            voices: ["af_heart", "bm_george", "jf_alpha", "zf_xiaobei"]
                .map(str::to_owned)
                .to_vec(),
            load_answer: (200, json!({"success": true})),
            chat_answer: None,
            loads: Vec::new(),
            chats: Vec::new(),
            speech: Vec::new(),
            refused: Vec::new(),
            echo_key: false,
        }))
    }
}

impl RouterState {
    /// Its error answers (a load's, a chat's) repeat the key the request carried, in their
    /// message.
    pub fn echo_the_key(&self) {
        lock(&self.0).echo_key = true;
    }

    /// Every chat answered with `status` and `body` instead of a reply.
    #[must_use]
    pub fn answering_chats(status: u16, body: Value) -> Self {
        let state = Self::default();
        lock(&state.0).chat_answer = Some((status, body));
        state
    }

    /// Every load answered with `status` and `body`.
    pub fn answer_loads(&self, status: u16, body: Value) {
        lock(&self.0).load_answer = (status, body);
    }

    /// The models asked to load, in order.
    #[must_use]
    pub fn loads(&self) -> Vec<String> {
        lock(&self.0).loads.clone()
    }

    /// The model of each chat, in order.
    #[must_use]
    pub fn chats(&self) -> Vec<String> {
        lock(&self.0).chats.clone()
    }

    /// The body of each `/v1/audio/speech`.
    #[must_use]
    pub fn speech(&self) -> Vec<Value> {
        lock(&self.0).speech.clone()
    }

    /// `<method> <path>` of each request without the router's key.
    #[must_use]
    pub fn refused(&self) -> Vec<String> {
        lock(&self.0).refused.clone()
    }

    fn book(&self) -> MutexGuard<'_, RouterBook> {
        lock(&self.0)
    }
}

#[derive(Clone)]
struct RouterApp {
    state: Arc<RouterState>,
    key: Arc<str>,
}

impl RouterApp {
    /// `body`, its error's message followed by the router's key when it echoes it.
    fn echoed(&self, book: &RouterBook, status: u16, body: &Value) -> Value {
        let mut body = body.clone();
        if book.echo_key
            && status >= 400
            && let Some(message) = body.pointer_mut("/error/message")
        {
            let said = message.as_str().unwrap_or_default();
            *message = Value::from(format!("{said} (Authorization: Bearer {})", self.key));
        }
        body
    }

    /// b12556's 401 for a request without the router's key, which it records; `None` with it.
    fn refusal(&self, headers: &HeaderMap, request: &str) -> Option<Response> {
        let expected = format!("Bearer {}", self.key);
        let sent = headers.get(header::AUTHORIZATION);
        if sent.is_some_and(|sent| sent.as_bytes() == expected.as_bytes()) {
            return None;
        }
        self.state.book().refused.push(request.to_owned());
        Some(llama_error(
            StatusCode::UNAUTHORIZED,
            "Invalid API Key",
            "authentication_error",
        ))
    }
}

fn json_of(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

/// `str(body.get("model"))`.
fn model_of(body: &Value) -> String {
    body.get("model")
        .and_then(Value::as_str)
        .unwrap_or("None")
        .to_owned()
}

/// One streamed chunk with `text`, then `[DONE]`.
fn sse_reply(text: &str) -> String {
    let chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "m",
        "choices": [
            {"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}
        ],
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// `llama-server` in router mode, as far as the api uses it.
fn router_app(state: Arc<RouterState>, key: &str) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/props", get(props))
        .route("/v1/models", get(models))
        .route("/models/load", post(load))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/audio/speech", post(speech))
        .with_state(RouterApp {
            state,
            key: Arc::from(key),
        })
}

async fn props(
    State(app): State<RouterApp>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(refused) = app.refusal(&headers, "GET /props") {
        return refused;
    }
    let model = query.get("model").map_or("", String::as_str);
    let book = app.state.book();
    if !book.models.iter().any(|served| served == model) {
        return llama_error(
            StatusCode::BAD_REQUEST,
            &format!("model '{model}' not found"),
            "invalid_request_error",
        );
    }
    let voices = if model == KOKORO_ALIAS {
        book.voices.clone()
    } else {
        Vec::new()
    };
    Json(json!({"model_alias": model, "voices": voices})).into_response()
}

async fn models(State(app): State<RouterApp>, headers: HeaderMap) -> Response {
    if let Some(refused) = app.refusal(&headers, "GET /v1/models") {
        return refused;
    }
    let listed: Vec<Value> = app
        .state
        .book()
        .models
        .iter()
        .map(|model| json!({"id": model, "object": "model", "created": 0, "owned_by": "llamacpp"}))
        .collect();
    Json(json!({"object": "list", "data": listed})).into_response()
}

async fn load(State(app): State<RouterApp>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(refused) = app.refusal(&headers, "POST /models/load") {
        return refused;
    }
    let mut book = app.state.book();
    book.loads.push(model_of(&json_of(&body)));
    let (status, body) = &book.load_answer;
    answer(*status, &app.echoed(&book, *status, body))
}

async fn chat_completions(
    State(app): State<RouterApp>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(refused) = app.refusal(&headers, "POST /v1/chat/completions") {
        return refused;
    }
    let mut book = app.state.book();
    book.chats.push(model_of(&json_of(&body)));
    match &book.chat_answer {
        Some((status, body)) => answer(*status, &app.echoed(&book, *status, body)),
        None => (
            [(header::CONTENT_TYPE, "text/event-stream")],
            sse_reply("Hello!"),
        )
            .into_response(),
    }
}

async fn speech(State(app): State<RouterApp>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(refused) = app.refusal(&headers, "POST /v1/audio/speech") {
        return refused;
    }
    app.state.book().speech.push(json_of(&body));
    ([(header::CONTENT_TYPE, "audio/pcm")], [1_u8, 0].repeat(240)).into_response()
}

// ---------------------------------------------------------------- the fake whisper-server

/// What the fake whisper-server was asked.
#[derive(Default)]
pub struct WhisperState {
    /// The body of each `POST /v1/load` (multipart: the model's path in field `model`).
    loads: Mutex<Vec<Vec<u8>>>,
    transcriptions: AtomicUsize,
}

impl WhisperState {
    #[must_use]
    pub fn loads(&self) -> Vec<Vec<u8>> {
        lock(&self.loads).clone()
    }

    #[must_use]
    pub fn transcriptions(&self) -> usize {
        self.transcriptions.load(Ordering::SeqCst)
    }
}

/// `whisper-server --request-path /v1 --inference-path /audio/transcriptions`, as far as the
/// recognition adapter uses it (no key: whisper-server has none).
fn whisper_app(state: Arc<WhisperState>) -> Router {
    Router::new()
        .route(
            "/v1/health",
            get(|| async { Json(json!({"status": "ok"})) }),
        )
        .route("/v1/load", post(whisper_load))
        .route("/v1/audio/transcriptions", post(transcriptions))
        .with_state(state)
}

async fn whisper_load(State(state): State<Arc<WhisperState>>, body: Bytes) -> Json<Value> {
    lock(&state.loads).push(body.to_vec());
    Json(json!({"status": "ok"}))
}

async fn transcriptions(State(state): State<Arc<WhisperState>>, _body: Bytes) -> Json<Value> {
    state.transcriptions.fetch_add(1, Ordering::SeqCst);
    Json(json!({"text": " Hello there."}))
}

// ---------------------------------------------------------------- serving on the engine's port

/// Tells the waiters the server has stopped, however its task ended.
struct Finished(watch::Sender<bool>);

impl Drop for Finished {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// An app served on its engine's port until it is stopped.
struct Serving {
    stop: watch::Sender<bool>,
    task: AbortHandle,
    /// `true` once it has stopped: its port is free.
    done: watch::Receiver<bool>,
}

/// `app` on `127.0.0.1:port`, listening when this returns.
async fn serve(app: Router, port: u16) -> io::Result<Serving> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let (stop, mut stopping) = watch::channel(false);
    let (finished, done) = watch::channel(false);
    let task = tokio::spawn(async move {
        let _finished = Finished(finished);
        let stopped = async move {
            let _ = stopping.wait_for(|stop| *stop).await;
        };
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(stopped)
            .await;
    });
    Ok(Serving {
        stop,
        task: task.abort_handle(),
        done,
    })
}

// ---------------------------------------------------------------- the processes

/// One call to `ProcessLauncher::start`. Not `Debug`: the router's environment holds its key.
#[derive(Clone)]
pub struct Started {
    pub engine: EngineName,
    pub argv: Vec<OsString>,
    pub env: Vec<(String, String)>,
    pub log_file: PathBuf,
    /// Its working folder; `None`: the api's.
    pub cwd: Option<PathBuf>,
}

impl Started {
    /// The argument after `flag`.
    #[must_use]
    pub fn value_of(&self, flag: &str) -> &OsString {
        let at = self
            .argv
            .iter()
            .position(|argument| argument == flag)
            .unwrap_or_else(|| panic!("no {flag} in {:?}", self.argv));
        &self.argv[at + 1]
    }
}

/// An engine that runs until it is stopped; the router's (or whisper's) serves HTTP meanwhile.
pub struct FakeProcess {
    pub engine: EngineName,
    pub pid: u32,
    code: watch::Sender<Option<i64>>,
    serving: Option<Serving>,
}

impl FakeProcess {
    #[must_use]
    pub fn alive(&self) -> bool {
        self.code.borrow().is_none()
    }

    fn end(&self, code: i64) {
        let ended = self.code.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(code);
            }
            first
        });
        if ended && let Some(serving) = &self.serving {
            serving.stop.send_replace(true);
        }
    }

    /// Its code once it has exited, and its server has let its port go.
    async fn exited(&self) -> i64 {
        let mut code = self.code.subscribe();
        let code = code
            .wait_for(Option::is_some)
            .await
            .map(|code| code.unwrap_or_default())
            .expect("the process keeps its own sender");
        if let Some(serving) = &self.serving {
            let mut done = serving.done.clone();
            let _ = done.wait_for(|done| *done).await;
        }
        code
    }
}

/// What the supervisor holds; dropping the last one kills the process, as a real engine's does.
struct Handle(Arc<FakeProcess>);

#[async_trait]
impl EngineProcess for Handle {
    fn pid(&self) -> u32 {
        self.0.pid
    }

    async fn wait(&self) -> i64 {
        self.0.exited().await
    }

    fn terminate(&self) {
        self.0.end(-15);
    }

    fn kill(&self) {
        self.0.end(-9);
        if let Some(serving) = &self.0.serving {
            serving.task.abort();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0.alive() {
            self.kill();
        }
    }
}

fn engine_of(argv: &[OsString]) -> EngineName {
    let name = Path::new(&argv[0])
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name.starts_with("llama-server") {
        EngineName::Router
    } else {
        EngineName::Recognition
    }
}

fn port_of(argv: &[OsString]) -> u16 {
    let at = argv
        .iter()
        .position(|argument| argument == "--port")
        .unwrap_or_else(|| panic!("no --port in {argv:?}"));
    argv[at + 1]
        .to_str()
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port number in {argv:?}"))
}

fn key_of(env: &[(String, String)]) -> &str {
    env.iter()
        .find(|(name, _)| name == "LLAMA_API_KEY")
        .map_or("", |(_, key)| key.as_str())
}

/// Records each launch. With a [`RouterState`], `llama-server` serves it on its argv's port, with
/// its environment's key; with a [`WhisperState`], `whisper-server` serves it.
#[derive(Default)]
pub struct FakeLauncher {
    router: Option<Arc<RouterState>>,
    whisper: Option<Arc<WhisperState>>,
    /// Every launch fails with this.
    refusal: Option<String>,
    started: Mutex<Vec<Started>>,
    processes: Mutex<Vec<Arc<FakeProcess>>>,
    pids: AtomicU32,
}

impl FakeLauncher {
    #[must_use]
    pub fn with_router(mut self, state: &Arc<RouterState>) -> Self {
        self.router = Some(Arc::clone(state));
        self
    }

    #[must_use]
    pub fn with_whisper(mut self, state: &Arc<WhisperState>) -> Self {
        self.whisper = Some(Arc::clone(state));
        self
    }

    /// Every launch is recorded, then fails with `refusal` (a binary that is not there).
    #[must_use]
    pub fn refusing(refusal: &str) -> Self {
        Self {
            refusal: Some(refusal.to_owned()),
            ..Self::default()
        }
    }

    /// Every launch, in order.
    #[must_use]
    pub fn started(&self) -> Vec<Started> {
        lock(&self.started).clone()
    }

    #[must_use]
    pub fn started_of(&self, engine: EngineName) -> Vec<Started> {
        lock(&self.started)
            .iter()
            .filter(|started| started.engine == engine)
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn processes(&self) -> Vec<Arc<FakeProcess>> {
        lock(&self.processes).clone()
    }

    /// How many processes still run.
    #[must_use]
    pub fn alive(&self) -> usize {
        lock(&self.processes)
            .iter()
            .filter(|process| process.alive())
            .count()
    }
}

#[async_trait]
impl ProcessLauncher for FakeLauncher {
    async fn start(
        &self,
        argv: &[OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError> {
        tokio::task::yield_now().await; // a real start awaits the OS
        let engine = engine_of(argv);
        lock(&self.started).push(Started {
            engine,
            argv: argv.to_vec(),
            env: env.to_vec(),
            log_file: log_file.to_owned(),
            cwd: cwd.map(Path::to_owned),
        });
        if let Some(refusal) = &self.refusal {
            return Err(LaunchError(refusal.clone()));
        }
        let app = match engine {
            EngineName::Router => self
                .router
                .as_ref()
                .map(|state| router_app(Arc::clone(state), key_of(env))),
            EngineName::Recognition => self
                .whisper
                .as_ref()
                .map(|state| whisper_app(Arc::clone(state))),
        };
        let serving = match app {
            Some(app) => {
                let port = port_of(argv);
                let serving = serve(app, port).await.map_err(|error| {
                    LaunchError(format!(
                        "the fake {engine} did not listen on {port}: {error}"
                    ))
                })?;
                Some(serving)
            }
            None => None,
        };
        let process = Arc::new(FakeProcess {
            engine,
            pid: 4_100 + self.pids.fetch_add(1, Ordering::SeqCst),
            code: watch::Sender::new(None),
            serving,
        });
        lock(&self.processes).push(Arc::clone(&process));
        Ok(Arc::new(Handle(process)))
    }
}

// ---------------------------------------------------------------- the probe and the hardware

/// Every engine is healthy: the fake servers listen before their launch returns.
pub struct FakeProbe;

#[async_trait]
impl HealthProbe for FakeProbe {
    async fn healthy(&self, _url: &str, _key: Option<&str>) -> bool {
        tokio::task::yield_now().await; // a real probe awaits the network
        true
    }
}

/// This computer: no GPU, [`RAM_TOTAL_MB`] of memory and [`DISK_FREE_MB`] free wherever asked.
#[derive(Default)]
pub struct FakeSystem {
    disks: Mutex<Vec<PathBuf>>,
}

impl FakeSystem {
    /// The folders whose free space was asked for.
    #[must_use]
    pub fn disks(&self) -> Vec<PathBuf> {
        lock(&self.disks).clone()
    }
}

#[async_trait]
impl SystemProbe for FakeSystem {
    async fn gpus(&self) -> Vec<GpuInfo> {
        Vec::new()
    }

    fn ram_mb(&self) -> (i64, i64) {
        (RAM_TOTAL_MB, RAM_AVAILABLE_MB)
    }

    fn disk_free_mb(&self, path: &Path) -> io::Result<i64> {
        lock(&self.disks).push(path.to_owned());
        Ok(DISK_FREE_MB)
    }
}

// ---------------------------------------------------------------- homes and logs

/// A system on which no home can be found: `VT_NOTES_DIR=~/notes` cannot be made absolute.
pub struct Homeless;

impl Homes for Homeless {
    fn home(&self) -> Option<PathBuf> {
        None
    }

    fn user_home(&self, _name: &str) -> Option<PathBuf> {
        None
    }
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Everything logged on this thread up to `DEBUG`, every target, while its guard lives: what the
/// api's own logs can hold (`vt_api::logs` never writes `TRACE`). On a current-thread runtime,
/// every task's events: the engines' runners and the fake servers included.
pub struct ThreadLogs {
    buffer: LogBuffer,
    _guard: tracing::subscriber::DefaultGuard,
}

impl ThreadLogs {
    #[must_use]
    pub fn start() -> Self {
        crate::support::keep_callsites_interested();
        let buffer = LogBuffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_target(true)
            .finish();
        Self {
            buffer,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    /// Whether anything logged so far holds `text`.
    #[must_use]
    pub fn hold(&self, text: &str) -> bool {
        String::from_utf8_lossy(&lock(&self.buffer.0)).contains(text)
    }

    /// How many lines were logged so far.
    #[must_use]
    pub fn lines(&self) -> usize {
        String::from_utf8_lossy(&lock(&self.buffer.0))
            .lines()
            .count()
    }
}
