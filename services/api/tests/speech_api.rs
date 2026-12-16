//! `/v1/speech` over HTTP, as `tests/integration/test_speech_api.py` has it (each test cites its
//! line). Python's fixture ran the real `SpeechService` over the settings database with its ports
//! faked in memory; here the ports are the real adapters, against fake servers
//! (`http_support::speech_app`):
//! - Speaches on wiremock, for the learner's voice and the tutor's, holding what Python's
//!   `installed` held (`FakeSpeaches`); whisper.cpp is stopped (nothing listens);
//! - the models folder, a temporary Hugging Face cache holding whisper.cpp's default, whose
//!   downloads come from a fake Hub and run until they are stopped (`FakeHub`), as Python's
//!   `FakeFiles.download` did.
//!
//! Every JSON answer the committed `OpenAPI` document describes is checked against it when the
//! app is dropped (`http_support::TestApp`). The document is `FastAPI`'s, which lists no
//! `HTTPException` answer: the speech service's refusals (404, 409, 502, and its own 422
//! `{"detail": "<message>"}`, which the documented 422, a list of issues, does not describe) are
//! sent unrecorded, and checked as Python answered them.
//!
//! The rest is the Rust api's own, its expectations checked against `FastAPI`:
//! - the `model` query read as Starlette reads it, the bodies refused as pydantic refuses them,
//!   and the routes' order (a 405 names the first route of the path, a trailing slash is a 307);
//! - a settings store that fails is a bare 500, as milestone 1's routes answer it;
//! - `build_container` wires services mode as `container.py`'s `_services` does, and local mode
//!   its own speech service over the models folder, resumed (`local_wiring` has the rest);
//! - a running download stops and its partial files go with `RunningApi::shutdown`, or when the
//!   api is dropped; a bad `HF_ENDPOINT` stops the start. These run the api in a child process of
//!   this test binary, whose `HF_ENDPOINT` names the fake Hub: `Hub::from_env` reads it there, and
//!   a test may not set a variable in its own process.

mod http_support;
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::response::IntoResponse as _;
use futures::StreamExt as _;
use http_support::{
    FakeHub, FakeSpeaches, HUB_FILE_SIZE, HUB_REVISION, HUB_SENT, KOKORO, OPENAPI, SMALL, SMALL_Q8,
    SPACED_VOICES, SPEACHES_INSTALLED, TINY, TestApp, WHISPER, broken_container, container_of,
    fake_container, install_in_cache, kokoro_voices, partial_files, pcm, refused_base, repo_folder,
    services_speech, settings_in, spawn_app, speech_app, speech_defaults,
};
use serde_json::{Value, json};
use support::MemorySpeechRepository;
use tempfile::TempDir;
use vt_api::adapters::http_client;
use vt_api::adapters::model_files::DOWNLOADING_MARKER;
use vt_api::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use vt_api::config::Settings;
use vt_api::container::{StartError, build_container};
use vt_api::domain::audio::to_wav;
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::{DEFAULT_GPU_MODEL, SpeechSettingsError, VoiceChoice};
use vt_api::http::errors::ApiError;
use vt_api::ports::speech::TextToSpeech as _;
use vt_api::server::{GRACEFUL_SHUTDOWN, RunningApi, start};
use vt_api::services::speech::SpeechServiceError;
use vt_contracts::audio::OUTPUT_SAMPLE_RATE_HZ;
use vt_contracts::learner::Source;
use vt_contracts::speech::{
    DownloadProgress, ModelState, ModelStatus, SpeechEngineState, SpeechKind, SpeechMode,
    SpeechModels, SpeechSettings, SpeechSettingsView, SpeechStatus, SttEngine,
};

/// How long a test waits for what the api should do at once before calling it hung.
const LIMIT: Duration = Duration::from_secs(10);

/// What the preview says (`services/speech.py`'s `PREVIEW_TEXT`).
const PREVIEW_TEXT: &str = "Hi! I'm your English tutor. Shall we practise together?";

const NOT_RUNNING_GPU: &str = "whisper.cpp (GPU) is not running: start it with `just voice gpu` \
                               (Linux, AMD or Intel GPU).";

// ---------------------------------------------------------------- helpers

/// Python's `_settings(defaults, **changes)`: the defaults, changed, as JSON.
fn settings_with(change: impl FnOnce(&mut SpeechSettings)) -> Value {
    let mut settings = speech_defaults();
    change(&mut settings);
    serde_json::to_value(settings).expect("the settings as JSON")
}

async fn view(app: &TestApp) -> SpeechSettingsView {
    let response = app.get("/v1/speech/settings").await;
    assert_eq!(response.status, 200, "{}", response.text());
    response.parse()
}

async fn models(app: &TestApp) -> SpeechModels {
    let response = app.get("/v1/speech/models").await;
    assert_eq!(response.status, 200, "{}", response.text());
    response.parse()
}

/// Each model's state, by key.
fn states(models: &SpeechModels) -> BTreeMap<String, ModelState> {
    models
        .models
        .iter()
        .map(|model| (model.key.clone(), model.state))
        .collect()
}

fn state_of(models: &SpeechModels, key: &str) -> ModelState {
    states(models)
        .get(key)
        .copied()
        .unwrap_or_else(|| panic!("no model {key} in {models:?}"))
}

async fn start_download(app: &TestApp, key: &str) -> SpeechModels {
    let started = app
        .post(&format!("/v1/speech/models/{key}/download"), &json!({}))
        .await;
    assert_eq!(started.status, 202, "{}", started.text());
    started.parse()
}

/// Returns once the download of `key` reports `bytes` done, or panics after [`LIMIT`].
async fn wait_for_progress(app: &TestApp, key: &str, bytes: usize) -> DownloadProgress {
    let deadline = Instant::now() + LIMIT;
    loop {
        let models = models(app).await;
        let progress = models
            .models
            .iter()
            .find(|model| model.key == key)
            .and_then(|model| model.download.clone());
        if let Some(progress) = progress
            .clone()
            .filter(|progress| progress.done_bytes == as_i64(bytes))
        {
            return progress;
        }
        assert!(
            Instant::now() < deadline,
            "{key}: no {bytes} bytes within {LIMIT:?}: {progress:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn as_i64(value: usize) -> i64 {
    i64::try_from(value).expect("a small number")
}

/// The frames of a WAV (PCM16 mono): its `data` chunk's size over the frame size its `fmt `
/// chunk gives. Python's `wave.open(...).getnframes()`.
fn wav_frames(wav: &[u8]) -> usize {
    assert_eq!(&wav[..4], b"RIFF", "not a RIFF file");
    assert_eq!(&wav[8..12], b"WAVE", "not a WAVE file");
    let mut at = 12;
    let mut frame_size = None;
    while at + 8 <= wav.len() {
        let id = &wav[at..at + 4];
        let size = u32::from_le_bytes(wav[at + 4..at + 8].try_into().expect("4 bytes"));
        let size = usize::try_from(size).expect("a chunk size");
        let body = &wav[at + 8..];
        if id == b"fmt " {
            let channels = u16::from_le_bytes([body[2], body[3]]);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            frame_size = Some(usize::from(channels * bits / 8));
        }
        if id == b"data" {
            return size / frame_size.expect("a fmt chunk before the data");
        }
        at += 8 + size;
    }
    panic!("no data chunk")
}

// ---------------------------------------------------------------- test_speech_api.py

#[tokio::test]
async fn settings_round_trip() {
    // test_speech_api.py:163
    let speech = speech_app().await;
    let first = view(&speech.app).await;
    assert_eq!(
        (first.source, first.stt_model.as_str()),
        (Source::Environment, WHISPER)
    );

    let body = settings_with(|settings| {
        settings.stt_model = SMALL.to_owned();
        settings.tts_speed = 1.1;
        settings.max_turn_s = 180;
    });
    let saved = speech.app.put("/v1/speech/settings", &body).await;

    assert_eq!(saved.status, 200, "{}", saved.text());
    // The answer is the saved view itself, as Python's route returns it.
    let answered: SpeechSettingsView = saved.parse();
    assert_eq!(
        (answered.source, answered.stt_model.as_str()),
        (Source::Saved, SMALL)
    );
    let view = view(&speech.app).await;
    assert_eq!(
        (
            view.source,
            view.stt_model.as_str(),
            view.tts_speed,
            view.max_turn_s
        ),
        (Source::Saved, SMALL, 1.1, 180)
    );
}

#[tokio::test]
async fn a_turn_shorter_than_30_seconds_is_rejected() {
    // test_speech_api.py:184; pydantic's words at the field (FastAPI's answer, checked).
    let speech = speech_app().await;

    let response = speech
        .app
        .put(
            "/v1/speech/settings",
            &settings_with(|settings| settings.max_turn_s = 10),
        )
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            422,
            json!({"detail": [{
                "loc": ["body", "max_turn_s"],
                "msg": "Input should be greater than or equal to 30",
                "type": "greater_than_equal",
            }]})
        )
    );
    assert_eq!(view(&speech.app).await.source, Source::Environment);
}

#[tokio::test]
async fn a_model_that_is_not_installed_is_refused_with_its_message() {
    // test_speech_api.py:194
    let speech = speech_app().await;
    let body = settings_with(|settings| settings.stt_model = TINY.to_owned());

    let response = speech
        .app
        .request_unrecorded("PUT", "/v1/speech/settings", Some(&body))
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            422,
            json!({"detail": "Systran/faster-whisper-tiny.en is not installed: download it first."})
        )
    );
    assert_eq!(view(&speech.app).await.source, Source::Environment);
}

#[tokio::test]
async fn a_download_starts_with_202_and_a_second_model_waits_with_409() {
    // test_speech_api.py:205
    let speech = speech_app().await;

    let first = start_download(&speech.app, "whisper-tiny-en").await;

    assert_eq!(state_of(&first, "whisper-tiny-en"), ModelState::Downloading);

    let second = speech
        .app
        .request_unrecorded(
            "POST",
            "/v1/speech/models/piper-alba/download",
            Some(&json!({})),
        )
        .await;

    assert_eq!(
        second.status_and_json(),
        (
            409,
            json!({"detail":
                "Whisper tiny (English) is downloading: wait for it, or cancel it first."})
        )
    );
}

#[tokio::test]
async fn an_unknown_model_is_a_404() {
    // test_speech_api.py:220; the key as Python's `repr` writes it.
    let speech = speech_app().await;

    let nope = speech
        .app
        .request_unrecorded("POST", "/v1/speech/models/nope/download", Some(&json!({})))
        .await;
    let quoted = speech
        .app
        .request_unrecorded("POST", "/v1/speech/models/it's/download", Some(&json!({})))
        .await;

    assert_eq!(
        nope.status_and_json(),
        (404, json!({"detail": "There is no speech model 'nope'."}))
    );
    assert_eq!(
        quoted.status_and_json(),
        (404, json!({"detail": "There is no speech model \"it's\"."}))
    );
}

#[tokio::test]
async fn cancelling_a_download_answers_204() {
    // test_speech_api.py:226; and, with the real models folder, the download had written its
    // first bytes (its progress shows them) and its partial files are gone.
    let speech = speech_app().await;
    start_download(&speech.app, "whisper-tiny-en").await;
    let progress = wait_for_progress(&speech.app, "whisper-tiny-en", HUB_SENT).await;
    assert_eq!(
        progress,
        DownloadProgress {
            done_bytes: as_i64(HUB_SENT),
            total_bytes: Some(as_i64(HUB_FILE_SIZE)),
        }
    );
    assert!(repo_folder(&speech.cache, TINY).exists());

    let response = speech
        .app
        .delete("/v1/speech/models/whisper-tiny-en/download")
        .await;

    assert_eq!((response.status, response.bytes.len()), (204, 0));
    let models = models(&speech.app).await;
    assert_eq!(state_of(&models, "whisper-tiny-en"), ModelState::Available);
    assert!(
        !repo_folder(&speech.cache, TINY).exists(),
        "the cancelled download left {:?}",
        partial_files(&speech.cache, TINY)
    );
}

#[tokio::test]
async fn cancelling_another_model_answers_409() {
    // test_speech_api.py:236
    let speech = speech_app().await;
    start_download(&speech.app, "whisper-tiny-en").await;

    let response = speech
        .app
        .request_unrecorded("DELETE", "/v1/speech/models/piper-alba/download", None)
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            409,
            json!({"detail": "Whisper tiny (English) is downloading, not Piper Alba (British)."})
        )
    );
    let models = models(&speech.app).await;
    assert_eq!(
        state_of(&models, "whisper-tiny-en"),
        ModelState::Downloading
    );
}

#[tokio::test]
async fn the_default_model_cannot_be_uninstalled() {
    // test_speech_api.py:246
    let speech = speech_app().await;
    let models = models(&speech.app).await;
    let default = models
        .models
        .iter()
        .find(|model| model.default && model.kind == SpeechKind::Recognition)
        .expect("a default recognition model");

    let response = speech
        .app
        .request_unrecorded(
            "DELETE",
            &format!("/v1/speech/models/{}", default.key),
            None,
        )
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            409,
            json!({"detail": "Distil-Whisper small (English) is the default and stays installed."})
        )
    );
}

#[tokio::test]
async fn an_installed_model_is_uninstalled_with_204() {
    // test_speech_api.py:255; and, with the real adapters, Speaches is asked to unload it and its
    // files go from the models folder.
    let speech = speech_app().await;
    let repo = install_in_cache(&speech.cache, SMALL);

    let response = speech
        .app
        .delete("/v1/speech/models/whisper-small-en")
        .await;

    assert_eq!((response.status, response.bytes.len()), (204, 0));
    let unload = format!("DELETE /api/ps/{SMALL}");
    let requests = speech.speaches.requests().await;
    assert!(requests.contains(&unload), "{requests:?}");
    assert!(!repo.exists(), "{} is still there", repo.display());
}

#[tokio::test]
async fn voices_are_those_of_the_model() {
    // test_speech_api.py:261; the English voices only, whole.
    let speech = speech_app().await;

    let kokoro = speech
        .app
        .get(&format!("/v1/speech/voices?model={KOKORO}"))
        .await;
    let other = speech.app.get("/v1/speech/voices?model=unknown").await;

    assert_eq!(kokoro.status_and_json(), (200, kokoro_voices()));
    assert_eq!(other.status_and_json(), (200, json!([])));
}

#[tokio::test]
async fn a_preview_is_a_wav() {
    // test_speech_api.py:269; the WAV is `to_wav` of what the voice server said, which was asked
    // for `PREVIEW_TEXT` in the chosen voice.
    let speech = speech_app().await;

    let response = speech
        .app
        .post(
            "/v1/speech/preview",
            &json!({"model": KOKORO, "voice": "af_heart", "speed": 1.0}),
        )
        .await;

    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(response.content_type(), "audio/wav");
    assert_eq!(wav_frames(&response.bytes), 100);
    let rate = u32::try_from(OUTPUT_SAMPLE_RATE_HZ).expect("a sample rate");
    assert!(
        response.bytes == to_wav(&pcm(), rate),
        "not the WAV of the voice's samples"
    );
    assert_eq!(
        speech.speaches.speech_asked().await,
        vec![json!({
            "model": KOKORO,
            "input": PREVIEW_TEXT,
            "voice": "af_heart",
            "response_format": "pcm",
            "speed": 1.0,
        })]
    );
}

#[tokio::test]
async fn the_status_reports_the_selected_models() {
    // test_speech_api.py:280; with the real clients, each server lists its model.
    let speech = speech_app().await;
    let saved = speech
        .app
        .put(
            "/v1/speech/settings",
            &settings_with(|settings| settings.stt_model = SMALL.to_owned()),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.text());

    let response = speech.app.get("/v1/speech/status").await;

    assert_eq!(response.status, 200, "{}", response.text());
    let status: SpeechStatus = response.parse();
    assert_eq!(
        (status.recognition_engine, status.recognition.model.as_str()),
        (SttEngine::Openai, SMALL)
    );
    assert_eq!(status.synthesis.model, KOKORO);
    let ready = |model: &str| ModelStatus {
        base_url: speech.speaches.status_url(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    };
    assert_eq!(
        (status.recognition, status.synthesis),
        (ready(SMALL), ready(KOKORO))
    );
}

#[tokio::test]
async fn the_models_list_the_engines_and_the_gpu_models() {
    // test_speech_api.py:291
    let speech = speech_app().await;

    let models = models(&speech.app).await;

    let engines: Vec<(SttEngine, bool, bool)> = models
        .engines
        .iter()
        .map(|engine| (engine.engine, engine.running, engine.manageable))
        .collect();
    assert_eq!(
        engines,
        [
            (SttEngine::Openai, true, true),
            (SttEngine::Whispercpp, false, true)
        ]
    );
    let gpu: BTreeMap<&str, ModelState> = models
        .models
        .iter()
        .filter(|model| model.engine == SttEngine::Whispercpp)
        .map(|model| (model.key.as_str(), model.state))
        .collect();
    assert_eq!(gpu.len(), 6, "{gpu:?}");
    assert_eq!(gpu["whispercpp-small-en-q8"], ModelState::Installed);
    assert_eq!(gpu["whispercpp-base-en"], ModelState::Available);
}

#[tokio::test]
async fn switching_to_a_stopped_engine_is_a_409() {
    // test_speech_api.py:304
    let speech = speech_app().await;
    let body = settings_with(|settings| settings.stt_engine = SttEngine::Whispercpp);

    let response = speech
        .app
        .request_unrecorded("PUT", "/v1/speech/settings", Some(&body))
        .await;

    assert_eq!(
        response.status_and_json(),
        (409, json!({"detail": NOT_RUNNING_GPU}))
    );
    let view = view(&speech.app).await;
    assert_eq!(
        (view.stt_engine, view.source),
        (SttEngine::Openai, Source::Environment)
    );
}

#[tokio::test]
async fn the_preview_is_declared_as_binary_in_openapi() {
    // test_speech_api.py:317: in the committed document, and in the one served.
    let app = spawn_app(&Settings::defaults(), fake_container().container);

    let served = app.get("/openapi.json").await.json();

    for document in [&*OPENAPI, &served] {
        let ok = &document["paths"]["/v1/speech/preview"]["post"]["responses"]["200"];
        assert!(ok["content"].get("audio/wav").is_some(), "{ok}");
    }
}

#[tokio::test]
async fn a_gpu_model_downloads_with_202_and_the_selected_one_stays() {
    // test_speech_api.py:325
    let speech = speech_app().await;

    let started = start_download(&speech.app, "whispercpp-base-en").await;

    assert_eq!(
        state_of(&started, "whispercpp-base-en"),
        ModelState::Downloading
    );
    let selected = speech
        .app
        .request_unrecorded("DELETE", "/v1/speech/models/whispercpp-small-en-q8", None)
        .await;
    assert_eq!(
        selected.status_and_json(),
        (
            409,
            json!({"detail": "Whisper small (English, 8-bit) is the default and stays installed."})
        )
    );
    // The installed file stays complete beside the one downloading.
    let models = models(&speech.app).await;
    assert_eq!(
        state_of(&models, "whispercpp-small-en-q8"),
        ModelState::Installed
    );
}

// ---------------------------------------------------------------- what FastAPI read

#[tokio::test]
async fn the_model_query_is_read_as_starlette_reads_it() {
    // FastAPI (checked): `%XX` and `+` decoded; of a name given twice, the last value; a name
    // without a value, or an empty one, is ""; a name in another case is not the name. Missing,
    // it is a 422 at `["query", "model"]`.
    let speech = speech_app().await;
    let heart = json!([kokoro_voices()[0].clone()]);
    let cases = [
        ("model=speaches-ai%2FKokoro-82M-v1.0-ONNX", kokoro_voices()),
        ("model=voices/with+space", heart.clone()),
        ("model=voices%2Fwith%20space", heart),
        (
            "model=unknown&model=speaches-ai/Kokoro-82M-v1.0-ONNX",
            kokoro_voices(),
        ),
        (
            "model=speaches-ai/Kokoro-82M-v1.0-ONNX&model=unknown",
            json!([]),
        ),
        ("model=", json!([])),
        ("model", json!([])),
    ];
    assert_eq!(SPACED_VOICES, "voices/with space");

    for (query, voices) in cases {
        let response = speech.app.get(&format!("/v1/speech/voices?{query}")).await;

        assert_eq!(response.status_and_json(), (200, voices), "?{query}");
    }
    let missing = json!({"detail": [{
        "loc": ["query", "model"],
        "msg": "Field required",
        "type": "missing",
    }]});
    for path in ["/v1/speech/voices", "/v1/speech/voices?MODEL=x"] {
        let response = speech.app.get(path).await;

        assert_eq!(response.status_and_json(), (422, missing.clone()), "{path}");
    }
}

#[tokio::test]
async fn request_bodies_are_refused_as_pydantic_refuses_them() {
    // FastAPI (checked): a download needs a body, whose `activate` is a boolean; a preview's
    // speed is between 0.7 and 1.3, and required. Nothing starts.
    let speech = speech_app().await;
    let download = "/v1/speech/models/whisper-tiny-en/download";
    let cases: [(&str, Option<Value>, Value); 4] = [
        (
            download,
            None,
            json!({"loc": ["body"], "msg": "Field required", "type": "missing"}),
        ),
        (
            download,
            Some(json!({"activate": "maybe"})),
            json!({"loc": ["body", "activate"],
                   "msg": "Input should be a valid boolean, unable to interpret input",
                   "type": "bool_parsing"}),
        ),
        (
            "/v1/speech/preview",
            Some(json!({"model": KOKORO, "voice": "af_heart", "speed": 2.0})),
            json!({"loc": ["body", "speed"], "msg": "Input should be less than or equal to 1.3",
                   "type": "less_than_equal"}),
        ),
        (
            "/v1/speech/preview",
            Some(json!({"model": KOKORO, "voice": "af_heart"})),
            json!({"loc": ["body", "speed"], "msg": "Field required", "type": "missing"}),
        ),
    ];

    for (path, body, issue) in cases {
        let response = speech.app.request("POST", path, body.as_ref()).await;

        assert_eq!(
            response.status_and_json(),
            (422, json!({"detail": [issue]})),
            "{path} {body:?}"
        );
    }
    let models = models(&speech.app).await;
    assert_eq!(state_of(&models, "whisper-tiny-en"), ModelState::Available);
    assert_eq!(speech.speaches.speech_asked().await, Vec::<Value>::new());
}

#[tokio::test]
async fn other_methods_and_trailing_slashes_answer_as_starlette() {
    // FastAPI (checked): the routes in `speech.py`'s order; a 405 names the method of the first
    // route of the path, and a path that matches only without its final slash is a 307 to it.
    let app = spawn_app(&Settings::defaults(), fake_container().container);
    let cases = [
        ("PATCH", "/v1/speech/settings", "GET"),
        ("PUT", "/v1/speech/models/whisper-tiny-en/download", "POST"),
        ("GET", "/v1/speech/models/whisper-tiny-en", "DELETE"),
        ("POST", "/v1/speech/voices", "GET"),
    ];

    for (method, path, allowed) in cases {
        let response = app.request_unrecorded(method, path, None).await;

        assert_eq!(
            response.status_and_json(),
            (405, json!({"detail": "Method Not Allowed"})),
            "{method} {path}"
        );
        assert_eq!(
            response.header("allow").as_deref(),
            Some(allowed),
            "{method} {path}"
        );
    }
    let slashed = app
        .request_unrecorded("GET", "/v1/speech/settings/", None)
        .await;
    assert_eq!(slashed.status, 307);
    assert_eq!(
        slashed.header("location"),
        Some(app.url("/v1/speech/settings"))
    );
}

#[tokio::test]
async fn the_model_query_is_decoded_as_parse_qsl_decodes_it() {
    // FastAPI over uvicorn (checked): `%2B` is a `+` and `+` a space; `;` and a second `=` are
    // part of the value; a `%` that starts no escape stays; `%XX` is UTF-8, its bad bytes U+FFFD
    // each as Python's decoder replaces them (`%ed%a0%80` three, `%e2%82` one); `%00` a NUL; and
    // the name is decoded too.
    let speech = speech_app().await;
    let heart = json!([kokoro_voices()[0].clone()]);
    let named = [
        "model=voices/a%2Bb",
        "model=voices/a;b",
        "%6Dodel=voices/a;b",
        "model=voices/a=b",
        "model=voices/100%",
        "model=voices/100%25",
        "model=voices/%C3%A9",
        "model=voices/a%00b",
        "model=voices/%ed%a0%80",
        "model=voices/%FF%FE%FD",
        "model=voices/%e2%82a",
    ];
    // Read another way, they would name these, which the registry does not have.
    let unnamed = [
        "model=voices/a+b",
        "model=voices/a&b",
        "model=voices/%e2%82%61%62",
    ];

    for query in named {
        let response = speech.app.get(&format!("/v1/speech/voices?{query}")).await;

        assert_eq!(response.status_and_json(), (200, heart.clone()), "?{query}");
    }
    for query in unnamed {
        let response = speech.app.get(&format!("/v1/speech/voices?{query}")).await;

        assert_eq!(response.status_and_json(), (200, json!([])), "?{query}");
    }
}

#[tokio::test]
async fn a_bad_body_is_refused_before_the_key_is_looked_up() {
    // FastAPI validates the path, the query and the body before the route runs: a key no model
    // has is a 404 only once the body is good.
    let speech = speech_app().await;
    let path = "/v1/speech/models/nope/download";

    let unread = speech
        .app
        .request("POST", path, Some(&json!({"activate": "maybe"})))
        .await;
    let missing = speech.app.request("POST", path, None).await;
    let good = speech
        .app
        .request_unrecorded("POST", path, Some(&json!({"activate": true})))
        .await;

    assert_eq!(
        unread.status_and_json(),
        (
            422,
            json!({"detail": [{
                "loc": ["body", "activate"],
                "msg": "Input should be a valid boolean, unable to interpret input",
                "type": "bool_parsing",
            }]})
        )
    );
    assert_eq!(
        missing.status_and_json(),
        (
            422,
            json!({"detail": [{"loc": ["body"], "msg": "Field required", "type": "missing"}]})
        )
    );
    assert_eq!(
        good.status_and_json(),
        (404, json!({"detail": "There is no speech model 'nope'."}))
    );
}

#[tokio::test]
async fn two_downloads_asked_at_once_start_one() {
    // `download`'s check and the start of its task have no await between them: of two models
    // asked for together, one downloads and the other waits with a 409.
    let speech = speech_app().await;
    let body = json!({});

    let (tiny, alba) = tokio::join!(
        speech.app.request_unrecorded(
            "POST",
            "/v1/speech/models/whisper-tiny-en/download",
            Some(&body)
        ),
        speech
            .app
            .request_unrecorded("POST", "/v1/speech/models/piper-alba/download", Some(&body)),
    );

    let mut statuses = [tiny.status, alba.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409], "{} {}", tiny.text(), alba.text());
    let models = models(&speech.app).await;
    let downloading: Vec<&str> = models
        .models
        .iter()
        .filter(|model| model.state == ModelState::Downloading)
        .map(|model| model.key.as_str())
        .collect();
    assert_eq!(downloading.len(), 1, "{downloading:?}");
}

#[tokio::test]
async fn a_voice_server_that_fails_is_a_502_with_its_message() {
    // `preview`: the voice server's `ProviderError` becomes `SpeechSettingsError(502,
    // error.message)`, the adapter's own words: a server that answers 503, and one that is not
    // running.
    let failing = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(
            wiremock::ResponseTemplate::new(503)
                .set_body_json(json!({"error": {"message": "the model is loading"}})),
        )
        .mount(&failing)
        .await;
    let voice = VoiceChoice {
        model: KOKORO.to_owned(),
        voice: "af_heart".to_owned(),
        speed: 1.0,
        sample_rate_hz: None,
    };

    for base in [v1(&failing), refused_base()] {
        let adapter = OpenAiTextToSpeech::new(
            http_client::client(false),
            base.clone(),
            "none".to_owned(),
            TtsOptions::default(),
        );
        let said = adapter
            .synthesize(PREVIEW_TEXT, &voice)
            .next()
            .await
            .expect("an answer");
        let expected = said.expect_err("a failure").provider_error().message;
        let fake = fake_container();
        let speech = services_speech(
            MemorySpeechRepository::new(),
            &refused_base(),
            &base,
            &refused_base(),
            None,
        );
        let container = container_of(
            Arc::clone(&fake.container.llm),
            Arc::clone(&fake.container.learner),
            speech,
        );
        let app = spawn_app(&Settings::defaults(), Arc::new(container));

        let response = app
            .request_unrecorded(
                "POST",
                "/v1/speech/preview",
                Some(&json!({"model": KOKORO, "voice": "af_heart", "speed": 1.0})),
            )
            .await;

        assert_eq!(
            response.status_and_json(),
            (502, json!({"detail": expected})),
            "{base}"
        );
    }
}

#[tokio::test]
async fn a_204_answers_with_fastapis_headers() {
    // FastAPI over uvicorn (checked): no body and no `Content-Length`, but `Content-Type:
    // application/json` (the route's JSON response class), with CORS's `Vary: Origin`, and the
    // origin allowed when the desktop app sends one.
    let speech = speech_app().await;
    let paths = [
        "/v1/speech/models/whisper-tiny-en/download",
        "/v1/speech/models/whisper-small-en",
    ];

    for origin in [None, Some("tauri://localhost")] {
        for path in paths {
            let mut request = speech.app.client.delete(speech.app.url(path));
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }

            let reply = speech.app.send(request).await;

            assert_eq!((reply.status, reply.bytes.len()), (204, 0), "{path}");
            let watched: Vec<(&str, Option<String>)> = [
                "content-type",
                "content-length",
                "vary",
                "access-control-allow-origin",
                "access-control-allow-credentials",
            ]
            .into_iter()
            .map(|name| (name, reply.header(name)))
            .collect();
            assert_eq!(
                watched,
                [
                    ("content-type", Some("application/json".to_owned())),
                    ("content-length", None),
                    ("vary", Some("Origin".to_owned())),
                    ("access-control-allow-origin", origin.map(str::to_owned)),
                    ("access-control-allow-credentials", None),
                ],
                "{path} from {origin:?}"
            );
        }
    }
}

// ---------------------------------------------------------------- a store that fails

#[tokio::test]
async fn a_store_that_fails_is_a_bare_500() {
    // As milestone 1's routes answer a failed store (`http_app.rs`): 500 `Internal Server Error`,
    // the cause logged, never sent. Every route that reads the saved settings.
    let app = spawn_app(&Settings::defaults(), broken_container());
    let defaults = serde_json::to_value(speech_defaults()).expect("the settings as JSON");
    let calls = [
        ("GET", "/v1/speech/settings", None),
        ("PUT", "/v1/speech/settings", Some(defaults)),
        ("GET", "/v1/speech/models", None),
        ("GET", "/v1/speech/status", None),
    ];

    for (method, path, body) in calls {
        let response = app.request(method, path, body.as_ref()).await;

        assert_eq!(
            (response.status, response.text()),
            (500, "Internal Server Error".to_owned()),
            "{method} {path}"
        );
    }
    let logs = app.logs();
    assert!(
        logs.warnings()
            .iter()
            .any(|line| line.text.to_lowercase().contains("closed")),
        "{:?}",
        logs.lines()
    );
}

/// An answer's status, `Content-Type` and body.
async fn read(response: axum::response::Response) -> (u16, String, String) {
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the whole body");
    (
        status,
        content_type,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

#[tokio::test]
async fn the_speech_services_errors_answer_as_fastapi_did() {
    // `_SpeechRoute` made a `SpeechSettingsError` an `HTTPException` (JSON, whatever its status:
    // a 500 included); any other exception reached Starlette's outermost middleware, a bare 500.
    // No Python speech route let a `ProviderError` escape, so `Provider` answers as that would.
    let refusal = |status: u16| {
        SpeechServiceError::Settings(SpeechSettingsError {
            status,
            message: format!("refused with {status}"),
        })
    };
    let provider = SpeechServiceError::Provider(ProviderError {
        reason: ProviderErrorReason::Connection,
        message: "Could not connect to http://stt:8000/v1.".to_owned(),
    });

    let answers = [
        read(ApiError::from(refusal(500)).into_response()).await,
        read(ApiError::from(refusal(507)).into_response()).await,
        read(ApiError::from(provider).into_response()).await,
    ];

    let json = "application/json".to_owned();
    assert_eq!(
        answers,
        [
            (
                500,
                json.clone(),
                r#"{"detail":"refused with 500"}"#.to_owned()
            ),
            (507, json, r#"{"detail":"refused with 507"}"#.to_owned()),
            (
                500,
                "text/plain; charset=utf-8".to_owned(),
                "Internal Server Error".to_owned()
            ),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn files_that_cannot_be_removed_are_a_500_with_their_message() {
    // `HfModelFiles.delete`'s `SpeechSettingsError(500, f"Could not delete {model_id}:
    // {error.strerror}")`: JSON, not the bare 500. The snapshot's folder is made read-only.
    use std::os::unix::fs::PermissionsExt as _;
    let speech = speech_app().await;
    let repo = install_in_cache(&speech.cache, SMALL);
    let snapshot = repo.join("snapshots").join(HUB_REVISION);
    let set_mode = |mode: u32| {
        fs::set_permissions(&snapshot, fs::Permissions::from_mode(mode)).expect("permissions");
    };
    set_mode(0o555);
    if fs::write(snapshot.join("probe"), b"").is_ok() {
        // Permissions do not hold for this user (root): nothing can fail to be removed.
        set_mode(0o755);
        return;
    }

    let response = speech
        .app
        .request_unrecorded("DELETE", "/v1/speech/models/whisper-small-en", None)
        .await;

    set_mode(0o755);
    assert_eq!(
        response.status_and_json(),
        (
            500,
            json!({"detail": "Could not delete Systran/faster-whisper-small.en: Permission denied"})
        )
    );
    assert_eq!(response.content_type(), "application/json");
}

// ---------------------------------------------------------------- build_container's wiring

/// whisper.cpp on wiremock, answering its health check: running.
async fn running_whisper_cpp() -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/v1/health"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(&server)
        .await;
    server
}

fn v1(server: &wiremock::MockServer) -> url::Url {
    url::Url::parse(&format!("{}/v1", server.uri())).expect("a URL")
}

/// A model that an api killed mid-download left in `cache`, quiet for an hour: its folder,
/// marked, with a partial blob.
fn stale_partial(cache: &Path, model_id: &str) -> PathBuf {
    let repo = repo_folder(cache, model_id);
    fs::create_dir_all(repo.join("blobs")).expect("the blobs' folder");
    let marker = repo.join(DOWNLOADING_MARKER);
    let blob = repo.join("blobs").join("0123.incomplete");
    fs::write(&marker, "").expect("the marker");
    fs::write(&blob, [0x5a; 10]).expect("the partial blob");
    let an_hour_ago = SystemTime::now() - Duration::from_hours(1);
    for file in [marker, blob] {
        fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|opened| opened.set_modified(an_hour_ago))
            .expect("an old modification time");
    }
    repo
}

#[tokio::test]
async fn services_mode_wires_the_speech_servers_of_the_settings() {
    // container.py's `_services`: the speech clients at VT_STT_BASE_URL and VT_TTS_BASE_URL,
    // Speaches at each (what is installed for recognition at the first, the voices at the
    // second), whisper.cpp at VT_STT_GPU_BASE_URL, and the defaults from VT_STT_*, VT_TTS_* and
    // VT_MAX_TURN_S. Without VT_SPEECH_MODELS_DIR nothing is manageable, and whisper.cpp, which
    // needs the models folder, is not usable.
    let folder = TempDir::new().expect("a temporary folder");
    let stt = FakeSpeaches::start(&[WHISPER, SMALL]).await;
    let tts = FakeSpeaches::start(&[KOKORO]).await;
    let gpu = running_whisper_cpp().await;
    let settings = Settings {
        stt_base_url: stt.base_url(),
        tts_base_url: tts.base_url(),
        stt_gpu_base_url: v1(&gpu),
        stt_model: SMALL.to_owned(),
        tts_voice: "bf_emma".to_owned(),
        tts_speed: 1.1,
        max_turn_s: 90,
        ..settings_in(folder.path())
    };
    let (container, _resources) = build_container(&settings).await.expect("the api starts");
    let app = spawn_app(&settings, container);

    let view = view(&app).await;
    let status = app.get("/v1/speech/status").await;
    let voices = app.get(&format!("/v1/speech/voices?model={KOKORO}")).await;
    let models = models(&app).await;

    assert_eq!(
        view,
        SpeechSettingsView {
            stt_model: SMALL.to_owned(),
            stt_engine: SttEngine::Openai,
            stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
            tts_model: KOKORO.to_owned(),
            tts_voice: "bf_emma".to_owned(),
            tts_speed: 1.1,
            max_turn_s: 90,
            source: Source::Environment,
            missing: Vec::new(),
            pending: Vec::new(),
        }
    );
    assert_eq!(status.status, 200, "{}", status.text());
    let status: SpeechStatus = status.parse();
    assert_eq!(
        (
            status.recognition.base_url.as_str(),
            status.recognition.model_ready,
            status.synthesis.base_url.as_str(),
            status.synthesis.model_ready,
        ),
        (
            stt.status_url().as_str(),
            true,
            tts.status_url().as_str(),
            true
        )
    );
    assert_eq!(voices.status_and_json(), (200, kokoro_voices()));
    let registry = "GET /v1/registry".to_owned();
    assert!(tts.requests().await.contains(&registry));
    assert!(!stt.requests().await.contains(&registry));
    assert_eq!(
        (models.recognition_manageable, models.voice_manageable),
        (false, false)
    );
    assert_eq!(
        models.engines,
        [
            SpeechEngineState {
                engine: SttEngine::Openai,
                running: true,
                manageable: false,
            },
            SpeechEngineState {
                engine: SttEngine::Whispercpp,
                running: false,
                manageable: false,
            },
        ]
    );
    assert_eq!(
        (
            state_of(&models, "whisper-small-en"),
            state_of(&models, "kokoro")
        ),
        (ModelState::Installed, ModelState::Installed)
    );
}

#[tokio::test]
async fn the_models_folder_makes_the_speech_models_manageable() {
    // VT_SPEECH_MODELS_DIR: `HfModelFiles` there (`resume = false`), which removes at startup a
    // model an api killed mid-download left once it has been quiet for 10 minutes (`cleanup()`),
    // and whisper.cpp at VT_STT_GPU_BASE_URL, usable now, with the folder's files.
    let folder = TempDir::new().expect("a temporary folder");
    let cache = folder.path().join("models");
    install_in_cache(&cache, SMALL_Q8);
    let stale = stale_partial(&cache, TINY);
    let speaches = FakeSpeaches::start(&SPEACHES_INSTALLED).await;
    let gpu = running_whisper_cpp().await;
    let settings = Settings {
        stt_base_url: speaches.base_url(),
        tts_base_url: speaches.base_url(),
        stt_gpu_base_url: v1(&gpu),
        speech_models_dir: Some(cache.clone()),
        ..settings_in(folder.path())
    };

    let (container, _resources) = build_container(&settings).await.expect("the api starts");

    assert!(!stale.exists(), "{} was not cleaned up", stale.display());
    let app = spawn_app(&settings, container);
    let models = models(&app).await;
    assert_eq!(
        (models.recognition_manageable, models.voice_manageable),
        (true, true)
    );
    assert_eq!(
        models.engines,
        [
            SpeechEngineState {
                engine: SttEngine::Openai,
                running: true,
                manageable: true,
            },
            SpeechEngineState {
                engine: SttEngine::Whispercpp,
                running: true,
                manageable: true,
            },
        ]
    );
    assert_eq!(
        state_of(&models, "whispercpp-small-en-q8"),
        ModelState::Installed
    );
}

/// Milestone 4 ends milestone 2's interim ruling (local mode on services mode's speech service,
/// without the models folder): local mode wires its own speech service (`SpeechMode::Local`,
/// both tracks downloadable from Settings → Voice) over the app's models folder, resumed
/// (`local_files_spec`): what an interrupted download left stays, however long ago, for the next
/// one to continue, where services mode's folder removes it after 10 quiet minutes. The engines'
/// folder is empty here, and the api still starts: the engines start in the background, and fail
/// there. `local_wiring` tests the rest of local mode's wiring, with fake engines.
#[tokio::test]
async fn local_mode_wires_its_own_speech_and_keeps_the_partial() {
    let folder = TempDir::new().expect("a temporary folder");
    let cache = folder.path().join("models");
    let kept = stale_partial(&cache, DEFAULT_GPU_MODEL);
    let settings = Settings {
        local_engines_dir: Some(folder.path().join("engines")),
        speech_models_dir: Some(cache.clone()),
        stt_base_url: refused_base(),
        tts_base_url: refused_base(),
        stt_gpu_base_url: refused_base(),
        ..settings_in(folder.path())
    };

    let (container, _resources) = build_container(&settings).await.expect("the api starts");

    assert!(
        kept.join(DOWNLOADING_MARKER).exists(),
        "the partial is gone"
    );
    assert!(container.engines.is_some(), "local mode runs no engines");
    let app = spawn_app(&settings, container);
    let models = models(&app).await;
    assert_eq!(
        (
            models.mode,
            models.recognition_manageable,
            models.voice_manageable
        ),
        (SpeechMode::Local, true, true)
    );
    // A partial is not a model.
    assert_eq!(
        state_of(&models, "whispercpp-small-en-q8"),
        ModelState::Available
    );
}

// ---------------------------------------------------------------- shutdown, in a child process

/// The variable that marks this test binary run again by one of its tests.
const CHILD: &str = "VT_SPEECH_API_CHILD";
const HUB_VARIABLES: [&str; 5] = [
    "HF_ENDPOINT",
    "HF_TOKEN",
    "HUGGING_FACE_HUB_TOKEN",
    "HF_HUB_OFFLINE",
    "HF_HUB_DISABLE_IMPLICIT_TOKEN",
];
const PROXY_VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Runs the ignored test `test` of this binary in a child process with `variables` set, and no
/// Hugging Face or proxy variables but these. It must run and pass.
fn in_child(test: &str, variables: &[(&str, String)]) {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([test, "--exact", "--ignored", "--test-threads=1"]);
    command.env_remove("RUST_MIN_STACK");
    for name in HUB_VARIABLES.iter().chain(&PROXY_VARIABLES) {
        command.env_remove(name);
    }
    command.env(CHILD, "1").envs(
        variables
            .iter()
            .map(|(name, value)| (*name, value.as_str())),
    );

    let output = command.output().expect("the test binary runs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{test} failed in a child process:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "{test} did not run in the child process:\n{stdout}"
    );
}

/// In the child: the api as the binary starts it (`vt_api::server::start`) in services mode,
/// with Speaches holding [`SPEACHES_INSTALLED`], whisper.cpp stopped, and the models folder
/// `cache`, downloading from `HF_ENDPOINT`.
struct ChildApi {
    cache: PathBuf,
    _speaches: FakeSpeaches,
    _folder: TempDir,
}

impl ChildApi {
    async fn start() -> (RunningApi, Self) {
        Self::start_with_voice(None).await
    }

    /// With the tutor's voice at `voice` (`VT_TTS_BASE_URL`) instead of the fake Speaches.
    async fn start_with_voice(voice: impl Into<Option<url::Url>>) -> (RunningApi, Self) {
        let folder = TempDir::new().expect("a temporary folder");
        let speaches = FakeSpeaches::start(&SPEACHES_INSTALLED).await;
        let cache = folder.path().join("models");
        let settings = Settings {
            host: "127.0.0.1".to_owned(),
            port: 0,
            stt_base_url: speaches.base_url(),
            tts_base_url: voice.into().unwrap_or_else(|| speaches.base_url()),
            stt_gpu_base_url: refused_base(),
            speech_models_dir: Some(cache.clone()),
            ..settings_in(folder.path())
        };
        let api = start(settings).await.expect("the api starts");
        let child = Self {
            cache,
            _speaches: speaches,
            _folder: folder,
        };
        (api, child)
    }

    /// Starts the download of `whisper-tiny-en`, and returns once its partial file holds the
    /// first bytes the Hub sent.
    async fn download_until_partial(&self, api: &RunningApi) {
        let http = http_client::client(false);
        let url = format!(
            "http://{}/v1/speech/models/whisper-tiny-en/download",
            api.local_addr()
        );
        let started = http
            .post(url)
            .json(&json!({}))
            .send()
            .await
            .expect("an answer");
        assert_eq!(started.status().as_u16(), 202);
        drop(http);
        let deadline = Instant::now() + LIMIT;
        while !partial_files(&self.cache, TINY)
            .iter()
            .any(|(_, size)| *size == u64::try_from(HUB_SENT).expect("a small size"))
        {
            assert!(
                Instant::now() < deadline,
                "no partial file within {LIMIT:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn repo(&self) -> PathBuf {
        repo_folder(&self.cache, TINY)
    }
}

/// The resolve of `whisper-tiny-en`'s one file on the Hub.
fn tiny_resolve() -> String {
    format!("GET /{TINY}/resolve/{HUB_REVISION}/model.bin")
}

#[test]
fn shutdown_stops_a_running_download_and_removes_its_partial_files() {
    // `RunningApi::shutdown` closes the speech service (Python's `stack.push_async_callback(
    // speech.aclose)`) once the server has stopped: the download stops, and its partial files
    // are gone when the shutdown returns.
    let hub = FakeHub::start();

    in_child(
        "child_shuts_down_during_a_download",
        &[("HF_ENDPOINT", hub.url.clone())],
    );

    // The download reached the Hub `HF_ENDPOINT` names.
    assert!(
        hub.requests().contains(&tiny_resolve()),
        "{:?}",
        hub.requests()
    );
}

// One thread: nothing else runs between the end of `shutdown` and the check, so files that only
// a task aborted on the way out removes later are still there.
#[tokio::test(flavor = "current_thread")]
#[ignore = "run by shutdown_stops_a_running_download_and_removes_its_partial_files, in a child"]
async fn child_shuts_down_during_a_download() {
    if !is_child() {
        return;
    }
    let (api, child) = ChildApi::start().await;
    child.download_until_partial(&api).await;

    api.shutdown().await.expect("a clean shutdown");

    assert!(
        !child.repo().exists(),
        "the shutdown left {:?}",
        partial_files(&child.cache, TINY)
    );
}

#[test]
fn an_api_dropped_without_shutdown_removes_the_partial_files() {
    // A `RunningApi` dropped without `shutdown` aborts the download, and the download's own drop
    // guard removes its partial files.
    let hub = FakeHub::start();

    in_child(
        "child_drops_the_api_during_a_download",
        &[("HF_ENDPOINT", hub.url.clone())],
    );

    assert!(
        hub.requests().contains(&tiny_resolve()),
        "{:?}",
        hub.requests()
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "run by an_api_dropped_without_shutdown_removes_the_partial_files, in a child"]
async fn child_drops_the_api_during_a_download() {
    if !is_child() {
        return;
    }
    let (api, child) = ChildApi::start().await;
    child.download_until_partial(&api).await;

    drop(api);

    // Well before the Hub's silence (10 s) would end the download another way.
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.repo().exists() {
        assert!(
            Instant::now() < deadline,
            "the dropped api left {:?}",
            partial_files(&child.cache, TINY)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn a_shutdown_past_its_graceful_window_still_removes_the_partial_files() {
    // uvicorn's order: once the graceful window is over, the requests still running are
    // cancelled, then the lifespan's shutdown closes the speech service. A preview the voice
    // server never answers keeps a request open past the window.
    let hub = FakeHub::start();

    in_child(
        "child_shuts_down_past_the_graceful_window",
        &[("HF_ENDPOINT", hub.url.clone())],
    );

    assert!(
        hub.requests().contains(&tiny_resolve()),
        "{:?}",
        hub.requests()
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "run by a_shutdown_past_its_graceful_window_still_removes_the_partial_files, in a child"]
async fn child_shuts_down_past_the_graceful_window() {
    if !is_child() {
        return;
    }
    let voice = FakeSpeaches::slow_to_speak(&SPEACHES_INSTALLED, Duration::from_mins(2)).await;
    let (api, child) = ChildApi::start_with_voice(voice.base_url()).await;
    child.download_until_partial(&api).await;
    let preview = format!("http://{}/v1/speech/preview", api.local_addr());
    let open = tokio::spawn(async move {
        http_client::client(false)
            .post(preview)
            .json(&json!({"model": KOKORO, "voice": "af_heart", "speed": 1.0}))
            .send()
            .await
    });
    let deadline = Instant::now() + LIMIT;
    while voice.speech_asked().await.is_empty() {
        assert!(
            Instant::now() < deadline,
            "the preview did not reach the voice server"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = Instant::now();

    api.shutdown().await.expect("a clean shutdown");

    assert!(
        started.elapsed() >= GRACEFUL_SHUTDOWN,
        "the shutdown did not wait out its window: {:?}",
        started.elapsed()
    );
    assert!(
        !child.repo().exists(),
        "the shutdown left {:?}",
        partial_files(&child.cache, TINY)
    );
    open.abort();
}

#[test]
fn a_bad_hf_endpoint_stops_the_start() {
    // `Hub::from_env` refuses an `HF_ENDPOINT` that is not an http(s) URL with a host: the api
    // does not start (`StartError::Hub`), rather than send the downloads to huggingface.co.
    // Python started, and failed each download.
    in_child(
        "child_starts_with_a_bad_hf_endpoint",
        &[("HF_ENDPOINT", "ftp://mirror.example".to_owned())],
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by a_bad_hf_endpoint_stops_the_start, in a child process"]
async fn child_starts_with_a_bad_hf_endpoint() {
    if !is_child() {
        return;
    }
    let folder = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        stt_base_url: refused_base(),
        tts_base_url: refused_base(),
        stt_gpu_base_url: refused_base(),
        speech_models_dir: Some(folder.path().join("models")),
        ..settings_in(folder.path())
    };
    let expected = "HF_ENDPOINT must be an http:// or https:// URL: 'ftp://mirror.example'.";

    match build_container(&settings).await {
        Err(StartError::Hub(message)) => {
            assert_eq!(message, expected);
            // What the binary logs before it exits 1: the message alone.
            assert_eq!(StartError::Hub(message).to_string(), expected);
        }
        Err(other) => panic!("not the Hub's error: {other}"),
        Ok(_) => panic!("the api started with HF_ENDPOINT=ftp://mirror.example"),
    }
}
