//! The phone's speech inside the api (Android milestone 2, Task 5): `SpeechMode::Device`, as
//! `server::start_with` runs it with `Overrides.device_speech`. The phone's adapters are fakes
//! here ([`FakeHearing`], [`FakeVoice`], [`FakeModels`]); `packages/device-speech` tests the real
//! ones. A stand-in OpenAI-compatible provider (wiremock) answers the conversation, and every
//! speech server's URL (Speaches, OpenAI-compatible speech, whisper.cpp) names one wiremock that
//! records what reaches it: nothing may.
//!
//! What they pin, from the plan's Task 5 and the spec's "Speech on the phone":
//! - a spoken turn is heard by the phone's recognizer, answered by the provider and spoken by the
//!   phone's voice, with the models that come with the app;
//! - `GET /v1/speech/models` lists exactly those two models, installed and in use, with no
//!   engines and nothing manageable, in `device` mode;
//! - settings saved by `android-m1` (Speaches' models, a voice Kokoro may lack) still work: the
//!   app's models stand in without a "missing" notice, a voice Kokoro lacks gives way to the
//!   default one, and the speed and turn length are kept;
//! - the voice, speed and turn length save as usual;
//! - choosing whisper.cpp, or any download, cancel or uninstall, is a 409 "This phone's speech
//!   models come with the app.";
//! - nothing leaves for a speech server, and no message mentions Speaches, whisper.cpp, Docker,
//!   `just` or `VT_`.

mod device_support;
mod ws_support;

use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use device_support::{
    Adapters, HEARD, KOKORO, KOKORO_KEY, RECOGNITION_LOAD, RECOGNIZER, RECOGNIZER_KEY, SPOKEN,
    VOICE_LOAD, VOICES, lock,
};
use serde_json::{Value, json};
use std::fmt::Write as _;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use url::Url;
use vt_api::adapters::http_client;
use vt_api::config::Settings;
use vt_api::container::Overrides;
use vt_api::server::{self, RunningApi};
use vt_contracts::learner::Source;
use vt_contracts::speech::{
    ModelState, SpeechKind, SpeechMode, SpeechModels, SpeechSettingsView, SpeechStatus, SttEngine,
    Voice,
};
use vt_contracts::ws::ServerEvent;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use ws_support::{Frame, Received, Socket, open};

/// Every refusal to change the phone's models says this.
const COMES_WITH_THE_APP: &str = "This phone's speech models come with the app.";

/// The stand-in provider's reply, as it streams it.
const REPLY: [&str; 2] = ["Tea is lovely!", " What kind do you like?"];

/// The api's correction prompt asks for this (`vt-api`'s tests key on it too).
const CORRECTION_MARKER: &str = "corrections as JSON";

/// The learner's provider key: obviously fake.
const API_KEY: &str = "sk-fake-test";

/// Half a second of the learner's voice: 16 kHz PCM16.
const HALF_A_SECOND: usize = 16_000;

/// Words no message on the phone says: the desktop's speech servers, and how to start them.
const DESKTOP_WORDS: [&str; 6] = [
    "speaches",
    "whisper.cpp",
    "docker",
    "`just",
    "just voice",
    "vt_",
];

// ---------------------------------------------------------------- the phone's api

/// A URL on which nothing listens: a port the system gave, then closed.
fn nobody() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("its address");
    drop(listener);
    Url::parse(&format!("http://{address}/v1")).expect("a URL")
}

/// The api's settings with everything it writes in `dir`, its speech servers at `speech`.
fn settings_in(dir: &Path, speech: &Url) -> Settings {
    Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: format!("sqlite:///{}", dir.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: dir.join("secret.key"),
        keyring: false,
        notes_dir: dir.join("notes"),
        stt_base_url: speech.clone(),
        stt_gpu_base_url: speech.join("gpu/v1").expect("a URL"),
        tts_base_url: speech.clone(),
        speech_models_dir: None,
        local_engines_dir: None,
        log_dir: None,
        api_token: None,
        ..Settings::defaults()
    }
}

/// One phone: its folder, its speech servers' recorder, and its api once started.
struct Phone {
    folder: TempDir,
    /// Where the speech servers' URLs lead: nothing may reach it.
    speech_servers: MockServer,
    adapters: Adapters,
    /// Every message the api showed, to check its words ([`Phone::assert_no_desktop_words`]).
    messages: Mutex<Vec<String>>,
}

impl Phone {
    async fn new() -> Self {
        Self {
            folder: TempDir::new().expect("a temporary folder"),
            speech_servers: MockServer::start().await,
            adapters: Adapters::default(),
            messages: Mutex::default(),
        }
    }

    fn settings(&self) -> Settings {
        settings_in(
            self.folder.path(),
            &Url::parse(&self.speech_servers.uri()).expect("a URL"),
        )
    }

    /// The api as the phone starts it: with its own speech.
    async fn start(&self) -> Api<'_> {
        let overrides = Overrides {
            device_speech: Some(self.adapters.device_speech()),
            ..Overrides::default()
        };
        let running = server::start_with(self.settings(), overrides)
            .await
            .expect("the phone's api starts");
        Api {
            base_url: format!("http://{}", running.local_addr()),
            running,
            phone: self,
        }
    }

    /// The api as `android-m1` ran it on this phone's folder: services mode, with speech
    /// servers nobody runs.
    async fn start_as_m1(&self) -> Api<'_> {
        let settings = settings_in(self.folder.path(), &nobody());
        let running = server::start(settings)
            .await
            .expect("the android-m1 api starts");
        Api {
            base_url: format!("http://{}", running.local_addr()),
            running,
            phone: self,
        }
    }

    async fn assert_no_speech_server_was_asked(&self) {
        let asked = self
            .speech_servers
            .received_requests()
            .await
            .expect("wiremock records");
        let asked: Vec<String> = asked
            .iter()
            .map(|request| format!("{} {}", request.method, request.url))
            .collect();
        assert!(asked.is_empty(), "speech servers asked: {asked:?}");
        let unloaded = lock(&self.adapters.models.unloaded).clone();
        assert!(
            unloaded.is_empty(),
            "the phone's models unloaded: {unloaded:?}"
        );
    }

    /// Only the speed check takes the models away and loads them again: a call does neither.
    fn assert_the_speed_check_was_not_run(&self) {
        let measured = self.adapters.measure.asked();
        assert!(
            measured.is_empty(),
            "the speed check's models asked: {measured:?}"
        );
    }

    fn assert_no_desktop_words(&self) {
        let messages = lock(&self.messages);
        assert!(!messages.is_empty(), "no message was seen");
        for message in messages.iter() {
            let lower = message.to_lowercase();
            for word in DESKTOP_WORDS {
                assert!(!lower.contains(word), "{word:?} in {message:?}");
            }
        }
    }
}

/// The words a JSON answer shows the learner: its messages, labels and hints.
fn messages_in(value: &Value, into: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match field {
                    Value::String(text)
                        if matches!(
                            name.as_str(),
                            "detail" | "message" | "label" | "hint" | "last_error" | "name"
                        ) =>
                    {
                        into.push(text.clone());
                    }
                    other => messages_in(other, into),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                messages_in(item, into);
            }
        }
        _ => {}
    }
}

/// An answer: its status and its body as JSON (`Null` when it is not JSON).
struct Reply {
    status: u16,
    body: Value,
}

/// A running api of a [`Phone`].
struct Api<'a> {
    base_url: String,
    running: RunningApi,
    phone: &'a Phone,
}

impl Api<'_> {
    async fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Reply {
        let client = http_client::client(false);
        let url = format!("{}{path}", self.base_url);
        let mut request = match method {
            "GET" => client.get(&url),
            "POST" => client.post(&url),
            "PUT" => client.put(&url),
            "DELETE" => client.delete(&url),
            other => panic!("no {other} here"),
        };
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = tokio::time::timeout(ws_support::TIMEOUT, request.send())
            .await
            .unwrap_or_else(|_| panic!("{method} {path}: no answer"))
            .unwrap_or_else(|error| panic!("{method} {path}: {error}"));
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        messages_in(&body, &mut lock(&self.phone.messages));
        Reply { status, body }
    }

    /// `POST` of `bytes` as `application/octet-stream`.
    async fn post_bytes(&self, path: &str, bytes: Vec<u8>) -> Reply {
        let response = http_client::client(false)
            .post(format!("{}{path}", self.base_url))
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .send();
        let response = tokio::time::timeout(ws_support::TIMEOUT, response)
            .await
            .unwrap_or_else(|_| panic!("POST {path}: no answer"))
            .unwrap_or_else(|error| panic!("POST {path}: {error}"));
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        messages_in(&body, &mut lock(&self.phone.messages));
        Reply { status, body }
    }

    async fn check(&self) -> Reply {
        self.request("POST", "/v1/speech/check", None).await
    }

    async fn get(&self, path: &str) -> Reply {
        self.request("GET", path, None).await
    }

    async fn ok<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let reply = self.get(path).await;
        assert_eq!(reply.status, 200, "GET {path}: {}", reply.body);
        serde_json::from_value(reply.body).unwrap_or_else(|error| panic!("GET {path}: {error}"))
    }

    async fn settings(&self) -> SpeechSettingsView {
        self.ok("/v1/speech/settings").await
    }

    async fn models(&self) -> SpeechModels {
        self.ok("/v1/speech/models").await
    }

    /// `PUT /v1/speech/settings` with the current settings, changed.
    async fn save(&self, change: impl FnOnce(&mut Value)) -> Reply {
        let mut settings = serde_json::to_value(self.settings().await).expect("JSON");
        let fields = settings.as_object_mut().expect("an object");
        for view_only in ["source", "missing", "pending"] {
            fields.remove(view_only);
        }
        change(&mut settings);
        self.request("PUT", "/v1/speech/settings", Some(&settings))
            .await
    }

    /// A provider at `base_url` with [`API_KEY`], given the conversation's tasks.
    async fn use_provider(&self, base_url: &str) {
        let saved = self
            .request(
                "POST",
                "/v1/llm/providers",
                Some(&json!({
                    "name": "Stand-in",
                    "kind": "openai_compatible",
                    "base_url": base_url,
                    "api_key": API_KEY,
                })),
            )
            .await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        let id = saved.body["providers"]
            .as_array()
            .and_then(|providers| providers.iter().find(|p| p["name"] == "Stand-in"))
            .and_then(|provider| provider["id"].as_str())
            .unwrap_or_else(|| panic!("no provider in {}", saved.body))
            .to_owned();
        for task in ["conversation", "corrections", "notes"] {
            let assigned = self
                .request(
                    "PUT",
                    &format!("/v1/llm/tasks/{task}"),
                    Some(&json!({"provider_id": id, "model": "m"})),
                )
                .await;
            assert_eq!(assigned.status, 200, "{task}: {}", assigned.body);
        }
    }

    async fn socket(&self) -> Socket {
        let address = self.base_url.trim_start_matches("http://");
        open(&format!("ws://{address}/ws/session"), &[]).await
    }

    async fn stop(self) {
        self.running.shutdown().await.expect("a clean shutdown");
    }
}

// ---------------------------------------------------------------- the stand-in provider

/// One SSE stream of `texts`, as an OpenAI-compatible server streams a chat completion.
fn streamed(texts: &[&str]) -> ResponseTemplate {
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
    body.push_str("data: [DONE]\n\n");
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// A provider that replies with [`REPLY`] and finds nothing to correct.
async fn stand_in() -> MockServer {
    let server = MockServer::start().await;
    let nothing_to_correct = json!({"corrected": HEARD, "items": []}).to_string();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_string_contains(CORRECTION_MARKER))
        .respond_with(streamed(&[&nothing_to_correct]))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(streamed(&REPLY))
        .with_priority(5)
        .mount(&server)
        .await;
    server
}

// ---------------------------------------------------------------- a call

/// What one spoken turn brought back, from `transcript.final` to `turn.metrics`.
struct SpokenTurn {
    received: Vec<Received>,
}

impl SpokenTurn {
    fn events(&self) -> impl Iterator<Item = &ServerEvent> {
        self.received.iter().filter_map(|received| match received {
            Received::Event(event) => Some(event),
            Received::Audio(_) => None,
        })
    }

    fn kinds(&self) -> Vec<&'static str> {
        self.received.iter().map(Received::kind).collect()
    }

    fn heard(&self) -> Vec<String> {
        self.events()
            .filter_map(|event| match event {
                ServerEvent::TranscriptFinal(heard) => Some(heard.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn reply(&self) -> String {
        self.events()
            .filter_map(|event| match event {
                ServerEvent::AssistantTextDelta(delta) => Some(delta.text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn voice(&self) -> Vec<u8> {
        self.received
            .iter()
            .filter_map(|received| match received {
                Received::Audio(pcm) => Some(pcm.as_slice()),
                Received::Event(_) => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    fn errors(&self) -> Vec<String> {
        self.events()
            .filter_map(|event| match event {
                ServerEvent::ErrorEvent(error) => Some(error.message.clone()),
                _ => None,
            })
            .collect()
    }
}

/// A call with the tutor speaking: one spoken turn, then the end. Every message the session
/// sent is kept with the phone's.
async fn call(api: &Api<'_>) -> SpokenTurn {
    let mut socket = api.socket().await;
    socket
        .send_json(&json!({"type": "session.start", "v": 1, "speak": true}))
        .await;
    let ready = socket.event().await;
    assert!(
        matches!(ready, ServerEvent::SessionReady(_)),
        "session.ready expected: {ready:?}; then {:?}",
        socket.kinds()
    );
    for frame in [3_u8; HALF_A_SECOND].chunks(640) {
        socket.send_binary(frame).await;
    }
    socket
        .send_json(&json!({"type": "input.commit", "v": 1}))
        .await;
    let received = socket.until("turn.metrics").await;
    let ended = socket.end().await;
    assert!(
        matches!(ended, Frame::Close(..) | Frame::Dropped(_)),
        "{ended:?}"
    );
    let mut messages = lock(&api.phone.messages);
    for text in &socket.texts {
        messages_in(&serde_json::from_str(text).expect("JSON"), &mut messages);
    }
    SpokenTurn { received }
}

// ---------------------------------------------------------------- the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spoken_turn_is_heard_answered_and_spoken_on_the_phone() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;

    let turn = call(&api).await;

    assert_eq!(turn.heard(), [HEARD], "{:?}", turn.kinds());
    assert_eq!(turn.reply(), REPLY.concat(), "{:?}", turn.kinds());
    assert!(turn.errors().is_empty(), "{:?}", turn.errors());
    let kinds = turn.kinds();
    for kind in ["assistant.audio.started", "audio", "assistant.audio.done"] {
        assert!(kinds.contains(&kind), "{kind} missing: {kinds:?}");
    }
    // Each sentence the voice said, as it said it.
    let voice = turn.voice();
    assert!(!voice.is_empty(), "no voice: {kinds:?}");
    assert_eq!(voice.len() % SPOKEN.len(), 0, "whole sentences");
    assert!(
        voice.iter().all(|byte| *byte == SPOKEN[0]),
        "the voice's own samples"
    );
    // The recognizer got the turn as a 16 kHz WAV, and was asked for the app's model.
    let turns = lock(&phone.adapters.hearing.turns).clone();
    assert_eq!(turns.len(), 1, "one turn heard");
    let (wav, model) = &turns[0];
    assert_eq!(model, RECOGNIZER);
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
        16_000
    );
    assert_eq!(wav.len(), 44 + HALF_A_SECOND, "the whole turn");
    // The voice: the app's Kokoro, the default voice and speed.
    let choices = phone.adapters.voice.choices();
    assert!(!choices.is_empty(), "the reply was not spoken");
    let defaults = Settings::defaults();
    for choice in &choices {
        assert_eq!(choice.model, KOKORO);
        assert_eq!(choice.voice, defaults.tts_voice);
        assert!(
            (choice.speed - defaults.tts_speed).abs() < 1e-9,
            "{choice:?}"
        );
    }
    phone.assert_the_speed_check_was_not_run();
    let said: String = lock(&phone.adapters.voice.said)
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(said.contains("Tea is lovely!"), "{said:?}");
    assert!(said.contains("What kind do you like?"), "{said:?}");

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_lists_its_two_models_installed_and_nothing_to_manage() {
    let phone = Phone::new().await;
    let api = phone.start().await;

    let models = api.models().await;

    assert_eq!(models.mode, SpeechMode::Device);
    assert!(
        !models.recognition_manageable && !models.voice_manageable,
        "{models:?}"
    );
    assert!(models.engines.is_empty(), "{:?}", models.engines);
    assert_eq!(models.last_error, None);
    let listed: Vec<(&str, SpeechKind, &str)> = models
        .models
        .iter()
        .map(|model| (model.key.as_str(), model.kind, model.model_id.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            (RECOGNIZER_KEY, SpeechKind::Recognition, RECOGNIZER),
            (KOKORO_KEY, SpeechKind::Voice, KOKORO),
        ]
    );
    for model in &models.models {
        assert_eq!(model.state, ModelState::Installed, "{model:?}");
        assert!(model.selected && model.default, "{model:?}");
        assert!(!model.from_configuration, "{model:?}");
        assert_eq!(model.download, None, "{model:?}");
        assert_eq!(model.engine, SttEngine::Openai, "{model:?}");
    }
    // The settings name them, and nothing is missing or on its way.
    let settings = api.settings().await;
    assert_eq!(
        (settings.stt_model.as_str(), settings.tts_model.as_str()),
        (RECOGNIZER, KOKORO)
    );
    assert_eq!(settings.stt_engine, SttEngine::Openai);
    assert!(settings.missing.is_empty(), "{:?}", settings.missing);
    assert!(settings.pending.is_empty(), "{:?}", settings.pending);
    // Both ready, at no address: they are inside the api.
    let status: SpeechStatus = api.ok("/v1/speech/status").await;
    assert_eq!(status.recognition.model, RECOGNIZER);
    assert_eq!(status.synthesis.model, KOKORO);
    assert_eq!(status.recognition_engine, SttEngine::Openai);
    for model in [&status.recognition, &status.synthesis] {
        assert_eq!(model.base_url, "", "{model:?}");
        assert!(model.reachable && model.model_ready, "{model:?}");
    }
    // Kokoro's voices are the phone's.
    let voices: Vec<Voice> = api.ok(&format!("/v1/speech/voices?model={KOKORO}")).await;
    let ids: Vec<&str> = voices.iter().map(|voice| voice.id.as_str()).collect();
    assert_eq!(ids, VOICES);

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_downloaded_cancelled_or_uninstalled_on_the_phone() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let before = api.models().await;

    // The app's own models, one the desktop offers, and one nobody knows.
    for key in [RECOGNIZER_KEY, KOKORO_KEY, "small.en", "nobody-knows"] {
        let attempts = [
            (
                "POST",
                format!("/v1/speech/models/{key}/download"),
                Some(json!({})),
            ),
            (
                "POST",
                format!("/v1/speech/models/{key}/download"),
                Some(json!({"activate": true})),
            ),
            ("DELETE", format!("/v1/speech/models/{key}/download"), None),
            ("DELETE", format!("/v1/speech/models/{key}"), None),
        ];
        for (verb, path, body) in attempts {
            let refused = api.request(verb, &path, body.as_ref()).await;
            assert_eq!(
                (refused.status, &refused.body),
                (409, &json!({"detail": COMES_WITH_THE_APP})),
                "{verb} {path}"
            );
        }
    }

    assert_eq!(api.models().await, before, "nothing changed");
    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whisper_cpp_cannot_be_chosen_on_the_phone() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let before = api.settings().await;

    let refused = api
        .save(|settings| settings["stt_engine"] = json!("whispercpp"))
        .await;

    assert_eq!(
        (refused.status, &refused.body),
        (409, &json!({"detail": COMES_WITH_THE_APP}))
    );
    assert_eq!(api.settings().await, before, "nothing saved");
    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_model_cannot_be_chosen_on_the_phone() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let before = api.settings().await;
    let desktop = Settings::defaults();

    for (field, model) in [
        ("stt_model", desktop.stt_model.as_str()),
        ("tts_model", desktop.tts_model.as_str()),
        ("stt_model", KOKORO),
        ("tts_model", RECOGNIZER),
    ] {
        let refused = api.save(|settings| settings[field] = json!(model)).await;

        assert!(
            (400..500).contains(&refused.status) && refused.status != 404,
            "{field} = {model}: {} {}",
            refused.status,
            refused.body
        );
        // The message may repeat the id it was sent; nothing else of the desktop.
        let detail = refused.body["detail"].as_str().expect("a message");
        let shown = detail.replace(model, "").to_lowercase();
        for word in DESKTOP_WORDS {
            assert!(!shown.contains(word), "{word:?} in {detail:?}");
        }
    }

    assert_eq!(api.settings().await, before, "nothing saved");
    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_voice_speed_and_turn_length_save_as_usual() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;

    let saved = api
        .save(|settings| {
            settings["tts_voice"] = json!("bm_george");
            settings["tts_speed"] = json!(1.2);
            settings["max_turn_s"] = json!(60);
        })
        .await;

    assert_eq!(saved.status, 200, "{}", saved.body);
    let view = api.settings().await;
    assert_eq!(view.source, Source::Saved);
    assert_eq!(
        (
            view.stt_model.as_str(),
            view.tts_model.as_str(),
            view.tts_voice.as_str(),
            view.max_turn_s
        ),
        (RECOGNIZER, KOKORO, "bm_george", 60)
    );
    assert!((view.tts_speed - 1.2).abs() < 1e-9, "{view:?}");
    assert!(view.missing.is_empty(), "{:?}", view.missing);
    // A voice Kokoro does not have is refused, as on the desktop.
    let refused = api
        .save(|settings| settings["tts_voice"] = json!("en_US-amy-medium"))
        .await;
    assert_eq!(refused.status, 422, "{}", refused.body);
    // The preview and the next call speak with what was saved.
    let preview = api
        .request(
            "POST",
            "/v1/speech/preview",
            Some(&json!({"model": KOKORO, "voice": "bf_emma", "speed": 1.0})),
        )
        .await;
    assert_eq!(preview.status, 200);
    let turn = call(&api).await;
    assert!(turn.errors().is_empty(), "{:?}", turn.errors());
    let choices = phone.adapters.voice.choices();
    let (preview_choice, call_choices) = choices.split_first().expect("the preview was said");
    assert_eq!(
        (preview_choice.model.as_str(), preview_choice.voice.as_str()),
        (KOKORO, "bf_emma")
    );
    assert!(!call_choices.is_empty(), "the call's reply was not spoken");
    for choice in call_choices {
        assert_eq!(
            (choice.model.as_str(), choice.voice.as_str()),
            (KOKORO, "bm_george")
        );
        assert!((choice.speed - 1.2).abs() < 1e-9, "{choice:?}");
    }

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

/// Saves `voice`, a speed of 1.1 and turns of 90 s on the `android-m1` api of `phone`, which
/// keeps Speaches' models: what that version could leave in the database.
async fn saved_by_m1(phone: &Phone, voice: &str) {
    let m1 = phone.start_as_m1().await;
    let saved = m1
        .save(|settings| {
            settings["tts_voice"] = json!(voice);
            settings["tts_speed"] = json!(1.1);
            settings["max_turn_s"] = json!(90);
        })
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    let view = m1.settings().await;
    let desktop = Settings::defaults();
    assert_eq!(
        (view.stt_model.as_str(), view.tts_model.as_str()),
        (desktop.stt_model.as_str(), desktop.tts_model.as_str()),
        "android-m1 saved Speaches' models"
    );
    m1.stop().await;
    lock(&phone.messages).clear();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_saved_by_android_m1_still_work() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    saved_by_m1(&phone, "bf_emma").await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;

    let view = api.settings().await;

    // The app's models, with no "missing" notice: the learner never chose the others.
    assert_eq!(
        (view.stt_model.as_str(), view.tts_model.as_str()),
        (RECOGNIZER, KOKORO)
    );
    assert_eq!(view.stt_engine, SttEngine::Openai);
    assert!(view.missing.is_empty(), "{:?}", view.missing);
    // The rest as it was saved.
    assert_eq!((view.tts_voice.as_str(), view.max_turn_s), ("bf_emma", 90));
    assert!((view.tts_speed - 1.1).abs() < 1e-9, "{view:?}");
    let models = api.models().await;
    assert!(
        models.models.iter().all(|model| model.selected),
        "{models:?}"
    );
    // A call hears and speaks with the app's models, and the saved voice and speed.
    let turn = call(&api).await;
    assert!(turn.errors().is_empty(), "{:?}", turn.errors());
    assert_eq!(turn.heard(), [HEARD]);
    assert_eq!(phone.adapters.hearing.models(), [RECOGNIZER]);
    let choices = phone.adapters.voice.choices();
    assert!(!choices.is_empty(), "the reply was not spoken");
    for choice in &choices {
        assert_eq!(
            (choice.model.as_str(), choice.voice.as_str()),
            (KOKORO, "bf_emma")
        );
        assert!((choice.speed - 1.1).abs() < 1e-9, "{choice:?}");
    }
    // And the speed still saves, with the old models given way.
    let saved = api
        .save(|settings| settings["tts_speed"] = json!(0.9))
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_voice_kokoro_lacks_gives_way_to_the_default_one() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    saved_by_m1(&phone, "en_US-amy-medium").await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;

    let view = api.settings().await;

    let default_voice = Settings::defaults().tts_voice;
    assert_eq!(view.tts_voice, default_voice);
    assert!(view.missing.is_empty(), "{:?}", view.missing);
    assert!((view.tts_speed - 1.1).abs() < 1e-9, "{view:?}");
    let turn = call(&api).await;
    assert!(turn.errors().is_empty(), "{:?}", turn.errors());
    let choices = phone.adapters.voice.choices();
    assert!(!choices.is_empty(), "the reply was not spoken");
    assert!(
        choices.iter().all(|choice| choice.voice == default_voice),
        "{choices:?}"
    );

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
}

// ---------------------------------------------------------------- the speed check (Task 8)

/// One check's numbers, as the api answers them.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Checked {
    voice_load_ms: i64,
    first_audio_ms: i64,
    voice_real_time_factor: f64,
    recognition_load_ms: i64,
    recognition_ms: i64,
    clip_s: f64,
    heard: String,
    resident_mb: Option<i64>,
}

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).expect("a short time")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_speed_check_times_the_phones_own_models_after_a_call() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;
    let saved = api
        .save(|settings| settings["tts_voice"] = json!("bm_george"))
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    call(&api).await;
    let turns_before = phone.adapters.hearing.pcm().len();
    let said_before = phone.adapters.voice.choices().len();
    // Three pieces, 40 ms apart: 0.3 s of voice in at least 120 ms. Hearing takes 50 ms.
    phone.adapters.voice.more_pieces.store(2, Ordering::Relaxed);
    *lock(&phone.adapters.voice.pause) = Duration::from_millis(40);
    *lock(&phone.adapters.hearing.pause) = Duration::from_millis(50);

    let reply = api.check().await;

    assert_eq!(reply.status, 200, "{}", reply.body);
    let checked: Checked = serde_json::from_value(reply.body).expect("a speed check");
    // The models were taken away after the call, so the load timed is a real one.
    assert_eq!(
        phone.adapters.measure.asked(),
        ["unload", "load", "for_hearing"]
    );
    assert_eq!(*lock(&phone.adapters.measure.voices), ["bm_george"]);
    assert_eq!(checked.voice_load_ms, millis(VOICE_LOAD));
    assert_eq!(checked.recognition_load_ms, millis(RECOGNITION_LOAD));
    // The voice: the learner's, on Kokoro, timed to its first piece and to its end.
    let choices = phone.adapters.voice.choices();
    assert_eq!(
        choices.len(),
        said_before + 1,
        "one text said for the check"
    );
    let check_voice = choices.last().expect("the check's voice");
    assert_eq!(
        (check_voice.model.as_str(), check_voice.voice.as_str()),
        (KOKORO, "bm_george")
    );
    assert!((checked.clip_s - 0.3).abs() < 1e-9, "{checked:?}");
    assert!((40..1_000).contains(&checked.first_audio_ms), "{checked:?}");
    // At least 120 ms for 0.3 s of voice.
    assert!(
        (0.39..5.0).contains(&checked.voice_real_time_factor),
        "{checked:?}"
    );
    // The recognizer heard that voice at 16 kHz, and what it heard is shown.
    let heard = phone.adapters.hearing.pcm();
    assert_eq!(
        heard.len(),
        turns_before + 1,
        "one clip heard for the check"
    );
    assert_eq!(
        heard.last().expect("the clip").len(),
        3 * SPOKEN.len() * 2 / 3
    );
    assert_eq!(
        phone.adapters.hearing.models().last().map(String::as_str),
        Some(RECOGNIZER)
    );
    assert!((50..1_000).contains(&checked.recognition_ms), "{checked:?}");
    assert_eq!(checked.heard, HEARD);
    if cfg!(target_os = "linux") {
        assert!(checked.resident_mb.is_some_and(|mb| mb > 0), "{checked:?}");
    }

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_speed_check_during_a_conversation() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let mut socket = api.socket().await;
    let ready = socket.start().await;
    assert!(matches!(ready, ServerEvent::SessionReady(_)), "{ready:?}");

    let refused = api.check().await;

    assert_eq!(refused.status, 409, "{}", refused.body);
    assert!(refused.body["detail"].is_string(), "{}", refused.body);
    phone.assert_the_speed_check_was_not_run();
    // Once the conversation is over, the check runs.
    let ended = socket.end().await;
    assert!(
        matches!(ended, Frame::Close(..) | Frame::Dropped(_)),
        "{ended:?}"
    );
    socket.leave().await;
    let mut checked = api.check().await;
    for _ in 0..50 {
        if checked.status != 409 {
            break;
        }
        // The api may still be closing the conversation.
        tokio::time::sleep(Duration::from_millis(100)).await;
        checked = api.check().await;
    }
    assert_eq!(checked.status, 200, "{}", checked.body);

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_second_speed_check_while_one_runs() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let held = phone.adapters.measure.held.lock().await;

    let first = api.check();
    let second = async {
        // Once the first check is loading the models.
        for _ in 0..100 {
            if phone.adapters.measure.asked().contains(&"load") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            phone.adapters.measure.asked().contains(&"load"),
            "the first check never loaded"
        );
        let second = api.check().await;
        drop(held);
        second
    };
    let (first, second) = tokio::join!(first, second);

    assert_eq!(second.status, 409, "{}", second.body);
    assert!(second.body["detail"].is_string(), "{}", second.body);
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(
        phone.adapters.measure.asked(),
        ["unload", "load", "for_hearing"],
        "the second check took nothing away"
    );
    // And the next one runs.
    assert_eq!(api.check().await.status, 200);

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_that_fails_fails_the_speed_check_with_502() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let adapters = &phone.adapters;
    let failures: [(&str, &AtomicBool); 3] = [
        ("loading", &adapters.measure.fail),
        ("the voice", &adapters.voice.fail),
        ("the recognizer", &adapters.hearing.fail),
    ];

    for (what, fail) in failures {
        fail.store(true, Ordering::Relaxed);
        let failed = api.check().await;
        fail.store(false, Ordering::Relaxed);

        assert_eq!(failed.status, 502, "{what}: {}", failed.body);
        let detail = failed.body["detail"].as_str().unwrap_or_default();
        assert!(!detail.is_empty(), "{what}: {}", failed.body);
        // The next check is not blocked by the one that failed.
        let next = api.check().await;
        assert_eq!(next.status, 200, "after {what}: {}", next.body);
    }

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_hears_raw_pcm_for_the_five_sentences() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let pcm: Vec<u8> = (0..=u8::MAX).cycle().take(HALF_A_SECOND).collect();

    let heard = api.post_bytes("/v1/speech/heard", pcm.clone()).await;

    assert_eq!(heard.status, 200, "{}", heard.body);
    assert_eq!(heard.body, json!({"text": HEARD}));
    assert_eq!(
        phone.adapters.hearing.pcm(),
        [pcm],
        "the recording, as it was sent"
    );
    assert_eq!(phone.adapters.hearing.models(), [RECOGNIZER]);
    phone.assert_the_speed_check_was_not_run();

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_refuses_a_recording_it_cannot_hear() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let thirty_seconds = 30 * 2 * HALF_A_SECOND;

    let empty = api.post_bytes("/v1/speech/heard", Vec::new()).await;
    let odd = api.post_bytes("/v1/speech/heard", vec![1; 3]).await;
    let too_long = api
        .post_bytes("/v1/speech/heard", vec![1; thirty_seconds + 2])
        .await;
    let longest = api
        .post_bytes("/v1/speech/heard", vec![1; thirty_seconds])
        .await;
    phone.adapters.hearing.fail.store(true, Ordering::Relaxed);
    let failed = api.post_bytes("/v1/speech/heard", vec![1; 640]).await;

    assert_eq!(empty.status, 400, "{}", empty.body);
    assert_eq!(odd.status, 400, "{}", odd.body);
    assert_eq!(too_long.status, 413, "{}", too_long.body);
    assert_eq!(longest.status, 200, "{}", longest.body);
    assert_eq!(failed.status, 502, "{}", failed.body);
    for refused in [&empty, &odd, &too_long, &failed] {
        assert!(refused.body["detail"].is_string(), "{}", refused.body);
    }
    // Only the 30 s recording and the failed one reached the recognizer.
    let lengths: Vec<usize> = phone.adapters.hearing.pcm().iter().map(Vec::len).collect();
    assert_eq!(lengths, [thirty_seconds, 640]);

    api.stop().await;
    phone.assert_no_speech_server_was_asked().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_speed_check_is_only_on_the_phone() {
    let phone = Phone::new().await;
    let desktop = phone.start_as_m1().await;

    let check = desktop.check().await;
    let heard = desktop.post_bytes("/v1/speech/heard", vec![1; 640]).await;

    assert_eq!(check.status, 404, "{}", check.body);
    assert_eq!(heard.status, 404, "{}", heard.body);
    desktop.stop().await;
    phone.assert_the_speed_check_was_not_run();
    assert!(
        phone.adapters.hearing.pcm().is_empty(),
        "nothing reached the phone's recognizer"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_speed_check_right_after_a_call_does_not_wait_for_its_note() {
    let provider = stand_in().await;
    let phone = Phone::new().await;
    let api = phone.start().await;
    api.use_provider(&format!("{}/v1", provider.uri())).await;
    let mut socket = api.socket().await;
    let ready = socket.start().await;
    assert!(matches!(ready, ServerEvent::SessionReady(_)), "{ready:?}");
    socket.text_turn("I like tea.").await;
    // From now on the provider takes 3 s: the conversation's note, written as it closes.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(streamed(&["A note."]).set_delay(Duration::from_secs(3)))
        .with_priority(2)
        .mount(&provider)
        .await;

    // The learner hangs up, and checks the speed.
    socket
        .send_json(&json!({"type": "session.end", "v": 1}))
        .await;
    let ended = socket.closing().await;
    assert!(
        matches!(ended, Frame::Close(..) | Frame::Dropped(_)),
        "{ended:?}"
    );
    socket.leave().await;
    let checked = api.check().await;

    assert_eq!(
        checked.status, 200,
        "the call is over: its note does not hold the speed check: {}",
        checked.body
    );
    api.stop().await;
}

/// Sends `head` and `body` as they are on a connection of its own, then closes its sending side
/// (the body may break off there): the answer's status and body as the api wrote them.
async fn raw_post(api: &Api<'_>, head: &str, body: &[u8]) -> (u16, Value) {
    let address = api.base_url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("a connection");
    stream.write_all(head.as_bytes()).await.expect("the head");
    stream.write_all(body).await.expect("the body");
    stream.shutdown().await.expect("the sending side closed");
    let mut answer = Vec::new();
    tokio::time::timeout(ws_support::TIMEOUT, stream.read_to_end(&mut answer))
        .await
        .expect("an answer in time")
        .expect("the answer read");
    let answer = String::from_utf8_lossy(&answer);
    let status = answer
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status in {answer:?}"));
    let body = answer
        .split_once("\r\n\r\n")
        .map_or(Value::Null, |(_, body)| {
            serde_json::from_str(body).unwrap_or(Value::Null)
        });
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_that_breaks_off_or_runs_over_is_refused() {
    let phone = Phone::new().await;
    let api = phone.start().await;

    // 32 000 bytes announced, 1 000 sent, then the connection closes.
    let broken = raw_post(
        &api,
        "POST /v1/speech/heard HTTP/1.1\r\nhost: 127.0.0.1\r\n\
         content-type: application/octet-stream\r\ncontent-length: 32000\r\n\r\n",
        &[1; 1_000],
    )
    .await;
    // Chunked, with no length announced: 30 s and one chunk more.
    let mut chunked = Vec::new();
    let one_second = vec![1; 32_000];
    for _ in 0..30 {
        write_chunk(&mut chunked, &one_second);
    }
    write_chunk(&mut chunked, &[1; 640]);
    chunked.extend_from_slice(b"0\r\n\r\n");
    let over = raw_post(
        &api,
        "POST /v1/speech/heard HTTP/1.1\r\nhost: 127.0.0.1\r\n\
         content-type: application/octet-stream\r\ntransfer-encoding: chunked\r\n\
         connection: close\r\n\r\n",
        &chunked,
    )
    .await;

    assert_eq!(broken.0, 400, "{}", broken.1);
    assert!(broken.1["detail"].is_string(), "{}", broken.1);
    assert_eq!(over.0, 413, "{}", over.1);
    assert!(over.1["detail"].is_string(), "{}", over.1);
    assert!(
        phone.adapters.hearing.pcm().is_empty(),
        "nothing reached the recognizer"
    );

    api.stop().await;
}

fn write_chunk(into: &mut Vec<u8>, chunk: &[u8]) {
    into.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
    into.extend_from_slice(chunk);
    into.extend_from_slice(b"\r\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_hears_no_recording_during_a_conversation() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let mut socket = api.socket().await;
    let ready = socket.start().await;
    assert!(matches!(ready, ServerEvent::SessionReady(_)), "{ready:?}");

    let refused = api.post_bytes("/v1/speech/heard", vec![1; 640]).await;

    assert_eq!(refused.status, 409, "{}", refused.body);
    assert!(refused.body["detail"].is_string(), "{}", refused.body);
    assert!(
        phone.adapters.hearing.pcm().is_empty(),
        "the call's recognizer was left to the call"
    );
    let ended = socket.end().await;
    assert!(
        matches!(ended, Frame::Close(..) | Frame::Dropped(_)),
        "{ended:?}"
    );
    socket.leave().await;
    let heard = api.post_bytes("/v1/speech/heard", vec![1; 640]).await;
    assert_eq!(heard.status, 200, "{}", heard.body);

    api.stop().await;
    phone.assert_no_desktop_words();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_hears_no_recording_while_a_check_runs() {
    let phone = Phone::new().await;
    let api = phone.start().await;
    let held = phone.adapters.measure.held.lock().await;

    let check = api.check();
    let heard = async {
        for _ in 0..100 {
            if phone.adapters.measure.asked().contains(&"load") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            phone.adapters.measure.asked().contains(&"load"),
            "the check never loaded"
        );
        let heard = api.post_bytes("/v1/speech/heard", vec![1; 640]).await;
        drop(held);
        heard
    };
    let (check, heard) = tokio::join!(check, heard);

    assert_eq!(heard.status, 409, "{}", heard.body);
    assert!(heard.body["detail"].is_string(), "{}", heard.body);
    assert_eq!(check.status, 200, "{}", check.body);
    // Only the check's clip was heard; once it is over, a recording is.
    assert_eq!(phone.adapters.hearing.pcm().len(), 1);
    let after = api.post_bytes("/v1/speech/heard", vec![1; 640]).await;
    assert_eq!(after.status, 200, "{}", after.body);

    api.stop().await;
    phone.assert_no_desktop_words();
}
