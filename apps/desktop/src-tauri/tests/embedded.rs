//! The phone app's embedded backend (Android milestone 1, Task 5), run on Linux: the api inside
//! the app (`EmbeddedManager`), with a fake Keystore (`KeyVault`), over real loopback sockets.
//! A stand-in OpenAI-compatible provider (wiremock) answers the conversation.
//!
//! Its speech (milestone 2, Task 6) runs inside the api, with the models the app carries: here an
//! empty folder that counts every read ([`Models`]). No test here has the models themselves
//! (`packages/device-speech/tests/real_models.rs` does): they check that nothing is read at the
//! start, that the api says `device` with both models ready, and that a missing model fails the
//! voice turn readably while typed turns go on.
//!
//! The api's logger is installed once per process by the first start, so no test here reads
//! `api.log`: which test's folder holds it depends on the order they run in.

#![cfg(feature = "embedded-backend")]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message;
use voice_tutor_lib::backend::choice::{self, SavedChoice};
use voice_tutor_lib::backend::state::{Choice, LocalBackend, State};
use voice_tutor_lib::embedded::key::KeyVault;
use voice_tutor_lib::embedded::manager::EmbeddedManager;
use vt_device_speech::hearing::RECOGNIZER_ID;
use vt_device_speech::voice::{KOKORO_ID, VOICES};
use vt_device_speech::{Folder, ModelSource};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The learner's provider key: obviously fake.
const API_KEY: &str = "sk-fake-test";

/// The other server the learner switches to (nothing is asked of it).
const OTHER_SERVER: &str = "http://192.168.0.10:8080";

/// What the learner reads when the Keystore lost the key.
const REPLACED: &str = "This phone's saved settings could not be unlocked, so they were reset: \
                        enter your AI provider's key again. Your notes are kept.";

/// The longest wait for anything the api does here.
const WAIT: Duration = Duration::from_secs(20);

/// The api's correction prompt asks for this (`vt-api`'s tests key on it too).
const CORRECTION_MARKER: &str = "corrections as JSON";

const NOTE: &str = "# Kept\n\nWritten on this phone.\n";

// ---------------------------------------------------------------- fake Keystores

const MARK: &[u8] = b"xor1";

fn xor(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().map(|byte| byte ^ 0x5a).collect()
}

/// Wraps by XOR behind a mark; unwraps only what it wrapped.
struct XorVault;

impl KeyVault for XorVault {
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        Ok([MARK, &xor(key)].concat())
    }

    fn unwrap(&self, wrapped: &[u8]) -> Result<Vec<u8>, String> {
        wrapped
            .strip_prefix(MARK)
            .map(xor)
            .ok_or_else(|| "not wrapped by this vault".to_owned())
    }
}

/// The Keystore lost its key: it wraps, but nothing unwraps.
struct LostVault;

impl KeyVault for LostVault {
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        XorVault.wrap(key)
    }

    fn unwrap(&self, _wrapped: &[u8]) -> Result<Vec<u8>, String> {
        Err("javax.crypto.AEADBadTagException: Tag mismatch".to_owned())
    }
}

/// The Keystore refuses to wrap.
struct BrokenVault;

impl KeyVault for BrokenVault {
    fn wrap(&self, _key: &[u8]) -> Result<Vec<u8>, String> {
        Err("android.security.KeyStoreException: no space".to_owned())
    }

    fn unwrap(&self, _wrapped: &[u8]) -> Result<Vec<u8>, String> {
        Err("no key".to_owned())
    }
}

// ---------------------------------------------------------------- the models the app carries

/// A folder of models (empty unless a test puts files in it), and every name read from it.
struct Models {
    folder: Folder,
    read: Mutex<Vec<String>>,
}

impl Models {
    fn in_folder(folder: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            folder: Folder(folder),
            read: Mutex::default(),
        })
    }

    fn read(&self) -> Vec<String> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ModelSource for Models {
    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.to_owned());
        self.folder.read(name)
    }
}

// ---------------------------------------------------------------- the phone

/// One app's embedded backend in a folder of its own, with every state it announced.
struct Phone {
    _folder: TempDir,
    data_dir: PathBuf,
    choice_file: PathBuf,
    /// The speech models the app carries: none.
    models: Arc<Models>,
    manager: EmbeddedManager,
    emitted: Arc<Mutex<Vec<LocalBackend>>>,
}

impl Phone {
    fn new(vault: Arc<dyn KeyVault>) -> Self {
        Self::with(vault, "data", |_, _| {})
    }

    /// A phone whose data folder is `data` in a folder of its own; `prepare` gets the data folder
    /// and the choice file before the manager reads them.
    fn with(vault: Arc<dyn KeyVault>, data: &str, prepare: impl FnOnce(&Path, &Path)) -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let data_dir = folder.path().join(data);
        let choice_file = folder.path().join("config").join("backend.json");
        prepare(&data_dir, &choice_file);
        let models = Models::in_folder(folder.path().join("models"));
        let (manager, emitted) = manager(&data_dir, &choice_file, vault, &models);
        Self {
            _folder: folder,
            data_dir,
            choice_file,
            models,
            manager,
            emitted,
        }
    }

    fn emitted(&self) -> Vec<LocalBackend> {
        self.emitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The api's URL and token, once it is ready; panics otherwise.
    fn ready(&self) -> (String, String) {
        ready(&self.manager.current())
    }

    /// Stops the api the way the learner does: another server.
    async fn stop(&self) {
        let switched = self
            .manager
            .use_another_server(OTHER_SERVER.to_owned())
            .await
            .expect("the switch to another server");
        assert_eq!(switched.state, State::Off);
    }
}

fn manager(
    data_dir: &Path,
    choice_file: &Path,
    vault: Arc<dyn KeyVault>,
    models: &Arc<Models>,
) -> (EmbeddedManager, Arc<Mutex<Vec<LocalBackend>>>) {
    let emitted = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&emitted);
    let manager = EmbeddedManager::new(
        data_dir.to_owned(),
        choice_file.to_owned(),
        vault,
        Box::new(move |backend: &LocalBackend| {
            record
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(backend.clone());
        }),
        Arc::clone(models) as Arc<dyn ModelSource>,
    );
    (manager, emitted)
}

/// The URL and token of a ready backend.
fn ready(backend: &LocalBackend) -> (String, String) {
    assert_eq!(backend.state, State::Ready, "{backend:?}");
    assert_eq!(backend.choice, Choice::ThisPhone, "{backend:?}");
    let url = backend.url.clone().expect("a ready backend has its URL");
    let token = backend
        .token
        .clone()
        .expect("a ready backend has its token");
    (url, token)
}

/// `127.0.0.1:<port>` of `http://127.0.0.1:<port>`.
fn address_of(url: &str) -> &str {
    url.strip_prefix("http://")
        .filter(|address| address.starts_with("127.0.0.1:"))
        .unwrap_or_else(|| panic!("a loopback URL with the system's port: {url}"))
}

/// Whether anything accepts a connection on `url`'s port.
async fn answers(url: &str) -> bool {
    tokio::net::TcpStream::connect(address_of(url))
        .await
        .is_ok()
}

// ---------------------------------------------------------------- HTTP

/// An answer: its status and its body as JSON (`Null` when it is not JSON).
struct Reply {
    status: u16,
    body: Value,
}

async fn request(method: &str, url: &str, token: Option<&str>, body: Option<&Value>) -> Reply {
    let client = vt_api::adapters::http_client::client(false);
    let mut request = match method {
        "GET" => client.get(url),
        "POST" => client.post(url),
        "PUT" => client.put(url),
        other => panic!("no {other} here"),
    };
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = tokio::time::timeout(WAIT, request.send())
        .await
        .unwrap_or_else(|_| panic!("{method} {url}: no answer in {WAIT:?}"))
        .unwrap_or_else(|error| panic!("{method} {url}: {error}"));
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    Reply {
        status,
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
    }
}

async fn get(url: &str, token: Option<&str>) -> Reply {
    request("GET", url, token, None).await
}

/// Saves a provider at `base_url` with [`API_KEY`]; its id.
async fn save_provider(url: &str, token: &str, name: &str, base_url: &str) -> String {
    let saved = request(
        "POST",
        &format!("{url}/v1/llm/providers"),
        Some(token),
        Some(&json!({
            "name": name,
            "kind": "openai_compatible",
            "base_url": base_url,
            "api_key": API_KEY,
        })),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    saved.body["providers"]
        .as_array()
        .and_then(|providers| providers.iter().find(|provider| provider["name"] == name))
        .and_then(|provider| provider["id"].as_str())
        .unwrap_or_else(|| panic!("no provider {name:?} in {}", saved.body))
        .to_owned()
}

/// The names of the saved providers whose key is set.
async fn providers_with_a_key(url: &str, token: &str) -> BTreeSet<String> {
    let settings = get(&format!("{url}/v1/llm/settings"), Some(token)).await;
    assert_eq!(settings.status, 200, "{}", settings.body);
    settings.body["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|provider| provider["api_key_set"] == true)
        .filter_map(|provider| provider["name"].as_str().map(str::to_owned))
        .collect()
}

async fn write_note(url: &str, token: &str) {
    let written = request(
        "PUT",
        &format!("{url}/v1/library/file"),
        Some(token),
        Some(&json!({"path": "notes/kept.md", "text": NOTE, "version": null})),
    )
    .await;
    assert_eq!(written.status, 200, "{}", written.body);
}

async fn read_note(url: &str, token: &str) -> Reply {
    get(
        &format!("{url}/v1/library/file?path=notes%2Fkept.md"),
        Some(token),
    )
    .await
}

// ---------------------------------------------------------------- the stand-in provider

/// One SSE stream of `texts`, as an OpenAI-compatible server streams a chat completion.
fn sse(texts: &[&str]) -> String {
    let mut body = String::new();
    for text in texts {
        let chunk = json!({
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}],
        });
        let _ = write!(body, "data: {chunk}\n\n");
    }
    body + "data: [DONE]\n\n"
}

fn streamed(texts: &[&str]) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(sse(texts))
}

/// A provider that replies to the tutor and finds nothing to correct.
async fn stand_in() -> MockServer {
    let server = MockServer::start().await;
    let nothing_to_correct = json!({"corrected": "I like tea.", "items": []}).to_string();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_string_contains(CORRECTION_MARKER))
        .respond_with(streamed(&[&nothing_to_correct]))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(streamed(&["Tea is lovely!", " What kind do you like?"]))
        .with_priority(5)
        .mount(&server)
        .await;
    server
}

// ---------------------------------------------------------------- the conversation's socket

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open_session(url: &str, token: &str) -> Socket {
    let ws = format!("ws://{}/ws/session?token={token}", address_of(url));
    let (socket, _) = tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(ws.as_str()))
        .await
        .unwrap_or_else(|_| panic!("{ws}: no handshake in {WAIT:?}"))
        .unwrap_or_else(|error| panic!("{ws}: refused: {error}"));
    socket
}

async fn send(socket: &mut Socket, event: &Value) {
    socket
        .send(Message::text(event.to_string()))
        .await
        .expect("the event is sent");
}

/// The next event's JSON; `None` when the socket closed or ended. Binary frames are kept as
/// `{"type": "binary"}` so a test sees the tutor's voice if it ever comes.
async fn next_event(socket: &mut Socket) -> Option<Value> {
    loop {
        let next = tokio::time::timeout(WAIT, socket.next())
            .await
            .unwrap_or_else(|_| panic!("no frame in {WAIT:?}"));
        match next {
            Some(Ok(Message::Text(text))) => {
                return Some(serde_json::from_str(text.as_str()).expect("an event is JSON"));
            }
            Some(Ok(Message::Binary(_))) => return Some(json!({"type": "binary"})),
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
            Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
        }
    }
}

fn kind(event: &Value) -> &str {
    event["type"].as_str().unwrap_or("?")
}

// ---------------------------------------------------------------- the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_phone_answers_only_with_its_token() {
    let phone = Phone::new(Arc::new(XorVault));

    phone.manager.start().await;

    let current = phone.manager.current();
    let (url, token) = phone.ready();
    assert!(
        url.starts_with("http://127.0.0.1:") && !url.ends_with(":0"),
        "loopback, on the port the system picked: {url}"
    );
    assert_eq!(current.message, None, "a first start has nothing to tell");
    assert_eq!(current.server, None);
    assert_eq!(
        Path::new(&current.log_dir),
        phone.data_dir.join("logs"),
        "the Failed screen points at the api's logs"
    );
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&token)).await.status,
        200
    );
    let refused = get(&format!("{url}/healthz"), None).await;
    assert_eq!(refused.status, 401);
    assert_eq!(refused.body, json!({"detail": "Not authenticated"}));
    assert_eq!(
        get(&format!("{url}/healthz"), Some("not-the-token"))
            .await
            .status,
        401
    );
    // The UI heard of it: the last state announced is the ready one.
    let last = phone
        .emitted()
        .last()
        .cloned()
        .expect("a state was announced");
    assert_eq!(last.state, State::Ready);
    assert_eq!(last.url.as_deref(), Some(url.as_str()));
    assert_eq!(last.token.as_deref(), Some(token.as_str()));
    // Everything the api keeps is in the data folder.
    assert!(phone.data_dir.join("master.key.wrapped").is_file());
    assert!(phone.data_dir.join("voice-tutor.db").is_file());

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_turn_gets_a_reply_and_no_speech_request() {
    let provider = stand_in().await;
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (url, token) = phone.ready();
    let id = save_provider(&url, &token, "Stand-in", &format!("{}/v1", provider.uri())).await;
    for task in ["conversation", "corrections", "notes"] {
        let assigned = request(
            "PUT",
            &format!("{url}/v1/llm/tasks/{task}"),
            Some(&token),
            Some(&json!({"provider_id": id, "model": "m"})),
        )
        .await;
        assert_eq!(assigned.status, 200, "{task}: {}", assigned.body);
    }

    let mut socket = open_session(&url, &token).await;
    send(
        &mut socket,
        &json!({"type": "session.start", "v": 1, "speak": false}),
    )
    .await;
    let ready_event = next_event(&mut socket).await.expect("session.ready");
    assert_eq!(kind(&ready_event), "session.ready", "{ready_event}");
    send(
        &mut socket,
        &json!({"type": "input.text", "v": 1, "text": "I like tea."}),
    )
    .await;
    let mut turn = Vec::new();
    loop {
        let event = next_event(&mut socket)
            .await
            .unwrap_or_else(|| panic!("the socket closed mid-turn after {turn:?}"));
        let done = kind(&event) == "turn.metrics";
        turn.push(event);
        if done {
            break;
        }
    }
    // What comes after the turn (a correction, the end), until the socket closes.
    send(&mut socket, &json!({"type": "session.end", "v": 1})).await;
    let mut after = Vec::new();
    while let Some(event) = next_event(&mut socket).await {
        after.push(event);
    }

    let kinds: Vec<&str> = turn.iter().chain(&after).map(kind).collect();
    let reply: String = turn
        .iter()
        .filter(|event| kind(event) == "assistant.text.delta")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert_eq!(reply, "Tea is lovely! What kind do you like?", "{kinds:?}");
    let first_delta = kinds
        .iter()
        .position(|kind| *kind == "assistant.text.delta");
    let end = kinds.iter().position(|kind| *kind == "turn.metrics");
    assert!(
        first_delta.is_some() && first_delta < end,
        "text deltas, then the turn's end: {kinds:?}"
    );
    assert!(!kinds.contains(&"error"), "no error: {turn:?} {after:?}");
    assert!(
        !kinds
            .iter()
            .any(|kind| kind.starts_with("assistant.audio") || *kind == "binary"),
        "no voice on the phone: {kinds:?}"
    );

    let received = provider
        .received_requests()
        .await
        .expect("wiremock records");
    assert!(!received.is_empty(), "the stand-in was asked");
    for asked in &received {
        assert_eq!(
            (asked.method.as_str(), asked.url.path()),
            ("POST", "/v1/chat/completions"),
            "the stand-in is asked for chat only (no speech, no audio)"
        );
        assert_eq!(
            asked
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer sk-fake-test"),
            "the saved key, unlocked with this phone's key"
        );
    }
    assert!(
        received
            .iter()
            .any(|asked| String::from_utf8_lossy(&asked.body).contains("I like tea.")),
        "the typed turn reached the provider"
    );

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_away_stops_the_api_and_back_keeps_the_data() {
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (old_url, old_token) = phone.ready();
    write_note(&old_url, &old_token).await;
    save_provider(&old_url, &old_token, "Kept", "http://192.168.0.20:11434/v1").await;

    let away = phone
        .manager
        .use_another_server(OTHER_SERVER.to_owned())
        .await
        .expect("the switch");

    assert_eq!(away.choice, Choice::AnotherServer);
    assert_eq!(away.state, State::Off);
    assert_eq!(away.server.as_deref(), Some(OTHER_SERVER));
    assert_eq!(away.url, None);
    assert_eq!(away.token, None, "no api here: no token");
    assert_eq!(phone.manager.current().state, State::Off);
    assert!(
        !answers(&old_url).await,
        "the api stopped: {old_url} refuses"
    );
    assert_eq!(
        choice::load(&phone.choice_file, Choice::ThisPhone),
        SavedChoice {
            choice: Choice::AnotherServer,
            server: Some(OTHER_SERVER.to_owned()),
        },
        "the choice is saved for the next launch"
    );

    let back = phone.manager.use_this_phone().await;

    let (url, token) = ready(&back);
    assert_eq!(phone.manager.current().url.as_deref(), Some(url.as_str()));
    assert_ne!(token, old_token, "each start makes a new token");
    let note = read_note(&url, &token).await;
    assert_eq!(note.status, 200, "{}", note.body);
    assert_eq!(note.body["text"], NOTE, "the note is still there");
    assert!(
        providers_with_a_key(&url, &token).await.contains("Kept"),
        "the saved provider and its key are still there (the same master key)"
    );
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&old_token))
            .await
            .status,
        401,
        "the old token opens nothing"
    );
    assert_eq!(
        choice::load(&phone.choice_file, Choice::AnotherServer).choice,
        Choice::ThisPhone,
        "this phone is saved for the next launch"
    );

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_during_a_start_waits_for_it() {
    let phone = Phone::new(Arc::new(XorVault));

    let ((), switched) = tokio::join!(
        phone.manager.start(),
        phone.manager.use_another_server(OTHER_SERVER.to_owned()),
    );

    let switched = switched.expect("the switch");
    assert_eq!(switched.state, State::Off);
    let current = phone.manager.current();
    assert_eq!(
        (current.choice, current.state),
        (Choice::AnotherServer, State::Off),
        "the switch wins, whichever ran first: {current:?}"
    );
    for backend in phone.emitted() {
        if let Some(url) = &backend.url {
            assert!(!answers(url).await, "{url} still answers after the switch");
        }
    }

    // Two switches back at once: one api serves, the one the UI is told about.
    let (first, second) = tokio::join!(
        phone.manager.use_this_phone(),
        phone.manager.use_this_phone(),
    );
    let (url, _) = ready(&phone.manager.current());
    let mut serving = BTreeSet::new();
    for backend in phone.emitted().iter().chain([&first, &second]) {
        if let Some(other) = &backend.url
            && answers(other).await
        {
            serving.insert(other.clone());
        }
    }
    assert_eq!(serving, BTreeSet::from([url]), "one api at most");

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_other_server_is_kept_and_starts_nothing() {
    let phone = Phone::new(Arc::new(XorVault));
    choice::save(
        &phone.choice_file,
        &SavedChoice {
            choice: Choice::AnotherServer,
            server: Some(OTHER_SERVER.to_owned()),
        },
    )
    .expect("the saved choice");

    phone.manager.start().await;

    let current = phone.manager.current();
    assert_eq!(current.choice, Choice::AnotherServer);
    assert_eq!(current.state, State::Off);
    assert_eq!(current.server.as_deref(), Some(OTHER_SERVER));
    assert_eq!((current.url, current.token), (None, None));
    assert!(
        !phone.data_dir.join("voice-tutor.db").exists(),
        "no api, no database"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_key_is_told_to_the_learner() {
    // A first life with a working Keystore: a note and a provider with its key.
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (url, token) = phone.ready();
    write_note(&url, &token).await;
    save_provider(&url, &token, "Lost", "http://192.168.0.20:11434/v1").await;
    phone.stop().await;

    // The Keystore lost its key (a reinstall): the same data, a fresh choice.
    let fresh_choice = phone.choice_file.with_file_name("fresh.json");
    let (relaunched, _) = manager(
        &phone.data_dir,
        &fresh_choice,
        Arc::new(LostVault),
        &phone.models,
    );
    relaunched.start().await;

    let current = relaunched.current();
    let (url, token) = ready(&current);
    assert_eq!(current.message.as_deref(), Some(REPLACED));
    let note = read_note(&url, &token).await;
    assert_eq!(note.status, 200, "{}", note.body);
    assert_eq!(note.body["text"], NOTE, "the notes are kept");
    assert!(
        providers_with_a_key(&url, &token).await.is_empty(),
        "the settings were reset"
    );
    let moved: Vec<String> = fs::read_dir(&phone.data_dir)
        .expect("lists the data folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("voice-tutor.db.unreadable-"))
        .collect();
    assert!(
        moved.iter().any(|name| {
            name.strip_prefix("voice-tutor.db.unreadable-")
                .is_some_and(|secs| secs.bytes().all(|byte| byte.is_ascii_digit()))
        }),
        "the old database is kept aside: {moved:?}"
    );

    relaunched
        .use_another_server(OTHER_SERVER.to_owned())
        .await
        .expect("the switch");
}

// ---------------------------------------------------------------- the audit's additions

fn save_another_server(choice_file: &Path) {
    choice::save(
        choice_file,
        &SavedChoice {
            choice: Choice::AnotherServer,
            server: Some(OTHER_SERVER.to_owned()),
        },
    )
    .expect("the saved choice");
}

/// The last state the UI was told; it must be the current one.
fn last_emitted(phone: &Phone) -> LocalBackend {
    let last = phone
        .emitted()
        .last()
        .cloned()
        .expect("a state was announced");
    let current = phone.manager.current();
    assert_eq!(
        (
            last.choice,
            last.state,
            &last.url,
            &last.token,
            &last.message
        ),
        (
            current.choice,
            current.state,
            &current.url,
            &current.token,
            &current.message
        ),
        "the UI was told the current state"
    );
    last
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_again_restarts_this_phone_with_a_new_token() {
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (_, old_token) = phone.ready();

    let again = phone.manager.restart().await;

    let (url, token) = ready(&again);
    assert_ne!(token, old_token, "a new start, a new token");
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&token)).await.status,
        200
    );
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&old_token))
            .await
            .status,
        401,
        "the old token opens nothing"
    );
    assert_eq!(last_emitted(&phone).state, State::Ready);
    assert_eq!(phone.manager.log_dir(), phone.data_dir.join("logs"));
    assert_eq!(Path::new(&again.log_dir), phone.manager.log_dir());

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_again_on_another_server_starts_nothing() {
    let phone = Phone::with(Arc::new(XorVault), "data", |_, choice_file| {
        save_another_server(choice_file);
    });
    phone.manager.start().await;

    let again = phone.manager.restart().await;

    assert_eq!(
        (again.choice, again.state, again.server.as_deref()),
        (Choice::AnotherServer, State::Off, Some(OTHER_SERVER))
    );
    assert_eq!((again.url, again.token), (None, None));
    assert!(
        !phone.data_dir.join("voice-tutor.db").exists(),
        "no api ran"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_phone_reads_as_starting_until_it_starts() {
    // A choice file written by the desktop app (copied over, or an older build) is "this phone"
    // on the phone: there is no computer here.
    let phone = Phone::with(Arc::new(XorVault), "data", |_, choice_file| {
        choice::save(
            choice_file,
            &SavedChoice {
                choice: Choice::ThisComputer,
                server: Some("ignored".to_owned()),
            },
        )
        .expect("the saved choice");
    });

    let before = phone.manager.current();
    assert_eq!(
        (before.choice, before.state, before.server),
        (Choice::ThisPhone, State::Starting, None)
    );
    assert_eq!((before.url, before.token), (None, None));

    phone.manager.start().await;

    phone.ready();
    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_folder_that_cannot_be_made_fails_and_try_again_recovers() {
    let phone = Phone::with(Arc::new(XorVault), "data", |data_dir, _| {
        fs::write(data_dir, "a file where the data folder should be").expect("the blocker");
    });

    phone.manager.start().await;

    let failed = phone.manager.current();
    assert_eq!(
        (failed.choice, failed.state),
        (Choice::ThisPhone, State::Failed)
    );
    assert_eq!((&failed.url, &failed.token), (&None, &None));
    let message = failed.message.clone().expect("the Failed screen says why");
    assert!(
        message.starts_with("The app's data folder could not be made"),
        "{message}"
    );
    assert_eq!(last_emitted(&phone).state, State::Failed);

    fs::remove_file(&phone.data_dir).expect("the blocker goes");
    let again = phone.manager.restart().await;

    ready(&again);
    assert_eq!(again.message, None, "the failure is over");
    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_keystore_that_cannot_wrap_fails_with_its_reason() {
    let phone = Phone::new(Arc::new(BrokenVault));

    phone.manager.start().await;

    let failed = phone.manager.current();
    assert_eq!(failed.state, State::Failed);
    assert_eq!((&failed.url, &failed.token), (&None, &None));
    let message = failed.message.expect("the Failed screen says why");
    assert!(
        message.starts_with("This phone's key could not be opened or made")
            && message.contains("no space"),
        "the Keystore's reason: {message}"
    );
    assert!(!phone.data_dir.join("master.key.wrapped").exists());
    assert!(!phone.data_dir.join("voice-tutor.db").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_the_api_cannot_open_fails_the_start() {
    let phone = Phone::with(Arc::new(XorVault), "data", |data_dir, _| {
        // A folder where the database file should be: SQLite cannot open it.
        fs::create_dir_all(data_dir.join("voice-tutor.db").join("inside")).expect("the blocker");
    });

    phone.manager.start().await;

    let failed = phone.manager.current();
    assert_eq!(failed.state, State::Failed, "{failed:?}");
    let message = failed.message.expect("the Failed screen says why");
    assert!(
        message.starts_with("The tutor could not start"),
        "{message}"
    );
    assert_eq!(last_emitted(&phone).state, State::Failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_choice_that_cannot_be_saved_keeps_the_api_as_it_is() {
    // A non-empty folder where the choice file should be: it reads as "this phone" (the default)
    // and no save can replace it.
    let phone = Phone::with(Arc::new(XorVault), "data", |_, choice_file| {
        fs::create_dir_all(choice_file.join("inside")).expect("the blocker");
    });
    phone.manager.start().await;
    let (url, token) = phone.ready();

    let switched = phone
        .manager
        .use_another_server(OTHER_SERVER.to_owned())
        .await;

    assert!(switched.is_err(), "the switch reports the failed save");
    let current = phone.manager.current();
    assert_eq!(
        (
            current.state,
            current.url.as_deref(),
            current.token.as_deref()
        ),
        (State::Ready, Some(url.as_str()), Some(token.as_str())),
        "nothing changed"
    );
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&token)).await.status,
        200,
        "the api still serves"
    );

    // Back to this phone, unsaved: the api runs on (the same one, the same token).
    let back = phone.manager.use_this_phone().await;
    assert_eq!(ready(&back), (url, token));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_phone_starts_even_when_its_choice_cannot_be_saved() {
    // Another server was saved; then the file became something no save can replace.
    let phone = Phone::with(Arc::new(XorVault), "data", |_, choice_file| {
        save_another_server(choice_file);
    });
    phone.manager.start().await;
    assert_eq!(phone.manager.current().state, State::Off);
    fs::remove_file(&phone.choice_file).expect("the saved choice goes");
    fs::create_dir_all(phone.choice_file.join("inside")).expect("the blocker");

    let back = phone.manager.use_this_phone().await;

    let (url, token) = ready(&back);
    assert_eq!(
        get(&format!("{url}/healthz"), Some(&token)).await.status,
        200
    );
    assert!(phone.choice_file.is_dir(), "the blocker is left alone");
    // The api serves to the end of the test: no save can switch it off.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_folder_with_spaces_accents_and_percents_holds_the_database() {
    // The database URL escapes `%` (which the api decodes): the file lands in the folder itself,
    // not in a decoded look-alike.
    let phone = Phone::with(Arc::new(XorVault), "José Pérez 50%off", |_, _| {});

    phone.manager.start().await;

    let (url, token) = phone.ready();
    assert!(phone.data_dir.join("voice-tutor.db").is_file());
    write_note(&url, &token).await;
    assert_eq!(
        // `notes/kept.md` in the learning folder, which is `data_dir/notes` on the phone.
        fs::read_to_string(phone.data_dir.join("notes").join("notes").join("kept.md"))
            .expect("the note is in the data folder's learning folder"),
        NOTE
    );
    phone.stop().await;
}

// ---------------------------------------------------------------- speech on the phone

/// Words no message on the phone says: the desktop's speech servers, how to start them, and what
/// a crash or the system's errors look like.
const NOT_FOR_A_LEARNER: [&str; 9] = [
    "speaches",
    "whisper.cpp",
    "docker",
    "`just",
    "vt_",
    "panicked",
    "joinerror",
    "os {",
    "backtrace",
];

fn assert_readable(message: &str) {
    assert!(!message.trim().is_empty(), "an empty message");
    let lower = message.to_lowercase();
    for word in NOT_FOR_A_LEARNER {
        assert!(!lower.contains(word), "{word:?} in {message:?}");
    }
}

/// Gives the conversation's tasks to `provider`, with [`API_KEY`].
async fn use_stand_in(url: &str, token: &str, provider: &MockServer) {
    let id = save_provider(url, token, "Stand-in", &format!("{}/v1", provider.uri())).await;
    for task in ["conversation", "corrections", "notes"] {
        let assigned = request(
            "PUT",
            &format!("{url}/v1/llm/tasks/{task}"),
            Some(token),
            Some(&json!({"provider_id": id, "model": "m"})),
        )
        .await;
        assert_eq!(assigned.status, 200, "{task}: {}", assigned.body);
    }
}

/// Half a second of a 440 Hz tone at a third of full scale, as 16 kHz PCM16: a voice to the
/// recognizer, which skips silence without loading anything.
fn half_a_second_of_voice() -> Vec<u8> {
    (0..8_000_u16)
        .flat_map(|at| {
            let phase = f64::from(at) * 440.0 * std::f64::consts::TAU / 16_000.0;
            #[allow(clippy::cast_possible_truncation, reason = "within 16 bits")]
            let sample = (phase.sin() * 10_000.0) as i16;
            sample.to_le_bytes()
        })
        .collect()
}

/// The events of one turn, up to its `turn.metrics`, or up to the error that ends it when
/// `until_error` names that error's code.
async fn turn_events(socket: &mut Socket, until_error: Option<&str>) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let event = next_event(socket)
            .await
            .unwrap_or_else(|| panic!("the socket closed mid-turn after {events:?}"));
        let done = kind(&event) == "turn.metrics"
            || (kind(&event) == "error" && event["code"].as_str() == until_error);
        events.push(event);
        if done {
            return events;
        }
    }
}

fn reply_of(events: &[Value]) -> String {
    events
        .iter()
        .filter(|event| kind(event) == "assistant.text.delta")
        .filter_map(|event| event["text"].as_str())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_phone_speaks_and_listens_inside_its_api() {
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (url, token) = phone.ready();

    let models = get(&format!("{url}/v1/speech/models"), Some(&token)).await;
    let status = get(&format!("{url}/v1/speech/status"), Some(&token)).await;
    let voices = get(
        &format!("{url}/v1/speech/voices?model={KOKORO_ID}"),
        Some(&token),
    )
    .await;

    assert_eq!(models.status, 200, "{}", models.body);
    assert_eq!(models.body["mode"], "device", "{}", models.body);
    assert_eq!(models.body["engines"], json!([]));
    assert_eq!(models.body["recognition_manageable"], false);
    assert_eq!(models.body["voice_manageable"], false);
    let listed: Vec<(&str, &str, &str)> = models.body["models"]
        .as_array()
        .expect("the models")
        .iter()
        .map(|model| {
            (
                model["kind"].as_str().unwrap_or_default(),
                model["model_id"].as_str().unwrap_or_default(),
                model["state"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("recognition", RECOGNIZER_ID, "installed"),
            ("voice", KOKORO_ID, "installed"),
        ]
    );
    assert_eq!(status.status, 200, "{}", status.body);
    for (side, model) in [("recognition", RECOGNIZER_ID), ("synthesis", KOKORO_ID)] {
        let ready = &status.body[side];
        assert_eq!(ready["model"], model, "{side}: {ready}");
        assert_eq!(ready["base_url"], "", "{side}: inside the api: {ready}");
        assert_eq!(ready["reachable"], true, "{side}: {ready}");
        assert_eq!(ready["model_ready"], true, "{side}: {ready}");
    }
    assert_eq!(voices.status, 200, "{}", voices.body);
    let ids: Vec<&str> = voices
        .body
        .as_array()
        .expect("the voices")
        .iter()
        .filter_map(|voice| voice["id"].as_str())
        .collect();
    let kokoro: Vec<&str> = VOICES.iter().map(|voice| voice.id.as_str()).collect();
    assert_eq!(ids, kokoro);
    // Listing and asking cost nothing: the models load at the first turn.
    assert!(phone.models.read().is_empty(), "{:?}", phone.models.read());

    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_phone_starts_and_types_without_reading_a_model() {
    let provider = stand_in().await;
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (url, token) = phone.ready();
    use_stand_in(&url, &token, &provider).await;

    let mut socket = open_session(&url, &token).await;
    send(
        &mut socket,
        &json!({"type": "session.start", "v": 1, "speak": false}),
    )
    .await;
    let ready_event = next_event(&mut socket).await.expect("session.ready");
    assert_eq!(kind(&ready_event), "session.ready", "{ready_event}");
    send(
        &mut socket,
        &json!({"type": "input.text", "v": 1, "text": "I like tea."}),
    )
    .await;
    let turn = turn_events(&mut socket, None).await;

    assert_eq!(reply_of(&turn), "Tea is lovely! What kind do you like?");
    assert!(phone.models.read().is_empty(), "{:?}", phone.models.read());
    send(&mut socket, &json!({"type": "session.end", "v": 1})).await;
    while next_event(&mut socket).await.is_some() {}
    phone.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_model_fails_the_voice_turn_readably_and_typed_turns_go_on() {
    let provider = stand_in().await;
    let phone = Phone::new(Arc::new(XorVault));
    phone.manager.start().await;
    let (url, token) = phone.ready();
    use_stand_in(&url, &token, &provider).await;
    let mut socket = open_session(&url, &token).await;
    send(
        &mut socket,
        &json!({"type": "session.start", "v": 1, "speak": false}),
    )
    .await;
    let ready_event = next_event(&mut socket).await.expect("session.ready");
    assert_eq!(kind(&ready_event), "session.ready", "{ready_event}");

    // The learner speaks: the recognizer's files are not there.
    for frame in half_a_second_of_voice().chunks(640) {
        socket
            .send(Message::binary(frame.to_vec()))
            .await
            .expect("the microphone's frame is sent");
    }
    send(&mut socket, &json!({"type": "input.commit", "v": 1})).await;
    let spoken = turn_events(&mut socket, Some("stt_failed")).await;

    let failure = spoken.last().expect("an event");
    assert_eq!(
        (kind(failure), failure["code"].as_str()),
        ("error", Some("stt_failed")),
        "{spoken:?}"
    );
    assert_readable(failure["message"].as_str().unwrap_or_default());
    assert!(
        !spoken.iter().any(|event| kind(event) == "transcript.final"),
        "nothing was heard: {spoken:?}"
    );
    assert!(
        phone
            .models
            .read()
            .iter()
            .any(|name| name.starts_with("moonshine-base/")),
        "the recognizer was looked for: {:?}",
        phone.models.read()
    );

    // A typed turn still gets its reply, and the voice's missing files only cost the voice.
    send(
        &mut socket,
        &json!({"type": "session.update", "v": 1, "speak": true}),
    )
    .await;
    send(
        &mut socket,
        &json!({"type": "input.text", "v": 1, "text": "I like tea."}),
    )
    .await;
    let typed = turn_events(&mut socket, None).await;

    assert_eq!(
        reply_of(&typed),
        "Tea is lovely! What kind do you like?",
        "{typed:?}"
    );
    let voice_failures: Vec<&Value> = typed
        .iter()
        .filter(|event| kind(event) == "error")
        .collect();
    assert_eq!(
        voice_failures.len(),
        1,
        "one failure for the voice: {typed:?}"
    );
    assert_eq!(voice_failures[0]["code"], "tts_failed", "{typed:?}");
    assert_readable(voice_failures[0]["message"].as_str().unwrap_or_default());
    assert!(
        phone
            .models
            .read()
            .iter()
            .any(|name| name.starts_with("kokoro/")),
        "Kokoro was looked for: {:?}",
        phone.models.read()
    );
    send(&mut socket, &json!({"type": "session.end", "v": 1})).await;
    while next_event(&mut socket).await.is_some() {}
    phone.stop().await;
}
