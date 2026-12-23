//! `vt_api::services::speech` is the Python api's `SpeechService`
//! (`services/api/src/vt_api/services/speech.py`): the speech settings (`view`, `save`), the
//! speech a conversation uses (`for_session`, `recognition_model`), the status, and transcription
//! and synthesis. `speech_service_models` covers the rest: models, downloads, uninstall, voices,
//! preview and close.
//!
//! The first tests translate those parts of `tests/unit/test_speech_service.py` and keep their
//! names (without the `test_` prefix); a parametrised test checks each of its cases in turn, each
//! on fresh fakes. Where a Python test also looks at `models()`, `download()`, `voices()` or
//! `uninstall()`, that part is left to `speech_service_models`, and the test says so. The fakes
//! are in `speech_service_support`. Python's fixture ran the real SQL repository; here it is in
//! memory, but for the rows saved before the GPU engine, which go through
//! `SqlSpeechSettingsRepository` as in Python.
//!
//! The rest are new:
//! - Python's messages, word for word, and a voice named in them as Python's `repr` writes it;
//! - the settings lock, held across each read-modify-write: two saves at once take turns;
//! - a settings store that fails: `SpeechServiceError::Storage`;
//! - `models_changed` after a save that changes the GPU model, run to its end even when the save
//!   is cancelled (Python's `asyncio.shield`);
//! - the timeout given to the recognizer, `transcription_timeout_s(audio_s)`;
//! - Python branches no test reached: a GPU file gone between `present` and `snapshot_path`, a
//!   half-written saved model, the warning of a model that did not load, and a GPU recognition
//!   handed to the Speaches adapter when the models folder is unset.
//!
//! Last, the golden `tests/golden/speech_service.json`, recorded from the Python service by
//! `tests/golden/record_speech_service.py` over the same fakes: `view`, `status`,
//! `recognition_model`, `for_session` and `transcribe` for every mix of saved settings, Speaches,
//! models folder and GPU server, in both modes, and `save` for many changes on many of them.

mod speech_service_support;
mod support;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use serde::Deserialize;
use serde_json::{Map, Value};
use speech_service_support::{
    ALBA, BASE_EN, BASE_Q8, FakeFiles, FakeServer, Fakes, Folder, GPU_NEEDS_FILES, GPU_STOPPED,
    GPU_TEXT, GPU_URL, KOKORO, KOKORO_INT8, LOCAL_KOKORO, MEDIUM_Q5, MemorySpeechRepository,
    NO_SPEACHES_HERE, SMALL, SMALL_Q8, SMALL_Q8_PATH, SPEACHES_STOPPED, STT_TEXT, STT_URL, TINY,
    TTS_URL, Transcription, WHISPER, emma, eventually, load_failed, local_defaults, on_speaches,
    on_the_gpu, ready, speech_defaults, unreachable, voice_choice, with, within,
};
use support::capture;
use tempfile::TempDir;
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::sql::database::open_database;
use vt_api::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::{
    GpuProblem, Recognition, SessionSpeech, SpeechError, SpeechSettingsError, VoiceChoice,
    transcription_timeout_s,
};
use vt_api::ports::StorageError;
use vt_api::ports::speech::{
    GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository,
};
use vt_api::services::speech::{SpeechDeps, SpeechService, SpeechServiceError};
use vt_contracts::learner::Source;
use vt_contracts::speech::{
    ModelStatus, SpeechKind, SpeechMode, SpeechSettings, SpeechSettingsView, SpeechStatus,
    SttEngine,
};

const GOLDEN: &str = include_str!("golden/speech_service.json");

/// Where the service logs (Python's logger `vt_api.services.speech`).
const SPEECH_LOGS: &str = "vt_api::services::speech";

const RECOGNITION: SpeechKind = SpeechKind::Recognition;

/// A change to the settings, as a parametrised case makes it.
type Change = fn(&mut SpeechSettings);
/// A change to the service's arguments (Python's `build(**changes)`).
type DepsChange = fn(&mut SpeechDeps);
const VOICE: SpeechKind = SpeechKind::Voice;

// ---------------------------------------------------------------- helpers

/// The view of `settings` (Python's `SpeechSettingsView(**settings.model_dump(), ...)`).
fn view_of(
    settings: &SpeechSettings,
    source: Source,
    missing: &[SpeechKind],
    pending: &[String],
) -> SpeechSettingsView {
    SpeechSettingsView {
        stt_model: settings.stt_model.clone(),
        stt_engine: settings.stt_engine,
        stt_gpu_model: settings.stt_gpu_model.clone(),
        tts_model: settings.tts_model.clone(),
        tts_voice: settings.tts_voice.clone(),
        tts_speed: settings.tts_speed,
        max_turn_s: settings.max_turn_s,
        source,
        missing: missing.to_vec(),
        pending: pending.to_vec(),
    }
}

/// The settings of a view, as the UI sends them back.
fn settings_of(view: &SpeechSettingsView) -> SpeechSettings {
    SpeechSettings {
        stt_model: view.stt_model.clone(),
        stt_engine: view.stt_engine,
        stt_gpu_model: view.stt_gpu_model.clone(),
        tts_model: view.tts_model.clone(),
        tts_voice: view.tts_voice.clone(),
        tts_speed: view.tts_speed,
        max_turn_s: view.max_turn_s,
    }
}

fn settings_error(status: u16, message: &str) -> SpeechSettingsError {
    SpeechSettingsError {
        status,
        message: message.to_owned(),
    }
}

/// The refusal `result` must be.
#[track_caller]
fn refusal<T: Debug>(result: Result<T, SpeechServiceError>) -> SpeechSettingsError {
    match result {
        Err(SpeechServiceError::Settings(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// The store's failure `result` must be.
#[track_caller]
fn storage_error<T: Debug>(result: Result<T, SpeechServiceError>) -> StorageError {
    match result {
        Err(SpeechServiceError::Storage(error)) => error,
        other => panic!("expected the store's failure, got {other:?}"),
    }
}

/// A conversation's speech with nothing missing and no GPU problem.
fn session(recognition: Recognition, voice: VoiceChoice, max_turn_s: u32) -> SessionSpeech {
    SessionSpeech {
        recognition,
        voice,
        max_turn_s,
        missing: Vec::new(),
        fallback: None,
        gpu_problem: None,
        gpu_model_label: None,
    }
}

/// The timeout a recognizer is given for `audio_s` seconds of speech.
fn timeout_for(audio_s: f64) -> Duration {
    Duration::from_secs_f64(transcription_timeout_s(audio_s))
}

fn wav() -> Vec<u8> {
    b"wav".to_vec()
}

/// The real settings store in a temporary folder, which lives as long as the store is used.
struct SqlStore {
    _folder: TempDir,
    repository: Arc<SqlSpeechSettingsRepository>,
}

impl SqlStore {
    fn open() -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join("voice-tutor.db");
        let master = MasterKey {
            value: [0x11; 32],
            source: KeySource::Environment,
            location: "VT_SECRET_KEY".to_owned(),
        };
        let database = open_database(&format!("sqlite:///{}", path.display()), &master)
            .unwrap_or_else(|error| panic!("{} does not open: {error}", path.display()));
        Self {
            _folder: folder,
            repository: Arc::new(SqlSpeechSettingsRepository::new(database)),
        }
    }

    fn repository(&self) -> Arc<dyn SpeechSettingsRepository> {
        Arc::clone(&self.repository) as Arc<dyn SpeechSettingsRepository>
    }
}

// ---------------------------------------------------------------- the settings

#[tokio::test]
async fn view_defaults_then_saved() {
    let fakes = Fakes::new();
    let service = fakes.service();

    assert_eq!(
        service.view().await.expect("the view"),
        view_of(&speech_defaults(), Source::Environment, &[], &[])
    );

    fakes.installed.add(SMALL);
    let chosen = with(&speech_defaults(), |s| {
        s.stt_model = SMALL.to_owned();
        s.tts_speed = 1.1;
        s.max_turn_s = 180;
    });

    assert_eq!(
        service.save(chosen.clone()).await.expect("saved"),
        view_of(&chosen, Source::Saved, &[], &[])
    );
    assert_eq!(
        service.view().await.expect("the view"),
        view_of(&chosen, Source::Saved, &[], &[])
    );
    assert_eq!(fakes.repository.saved(), Some(chosen));
}

#[tokio::test]
async fn save_refuses_a_model_that_is_not_installed() {
    let cases: [(&str, Change, &str); 3] = [
        (
            "a recognition model",
            |s| s.stt_model = SMALL.to_owned(),
            "Systran/faster-whisper-small.en is not installed: download it first.",
        ),
        (
            "a voice model",
            |s| {
                s.tts_model = ALBA.to_owned();
                s.tts_voice = "alba".to_owned();
            },
            "speaches-ai/piper-en_GB-alba-medium is not installed: download it first.",
        ),
        (
            "installed, but it speaks: not a recognition model",
            |s| s.stt_model = KOKORO.to_owned(),
            "speaches-ai/Kokoro-82M-v1.0-ONNX is not a speech recognition model.",
        ),
    ];
    for (case, change, message) in cases {
        let fakes = Fakes::new();
        let service = fakes.service();

        let refused = refusal(service.save(with(&speech_defaults(), change)).await);

        assert_eq!(refused, settings_error(422, message), "{case}");
        assert_eq!(
            service.view().await.expect("the view").source,
            Source::Environment,
            "{case}"
        );
        assert_eq!(fakes.repository.saved(), None, "{case}");
    }
}

#[tokio::test]
async fn save_refuses_a_voice_of_another_model() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(ALBA);

    let refused = refusal(
        service
            .save(with(&speech_defaults(), |s| s.tts_model = ALBA.to_owned())) // af_heart
            .await,
    );

    assert_eq!(
        refused,
        settings_error(
            422,
            "speaches-ai/piper-en_GB-alba-medium has no voice 'af_heart'."
        )
    );
}

/// Python names the voice with `{voice!r}`: quoted as `repr` quotes it, with its escapes.
#[tokio::test]
async fn a_voice_the_model_lacks_is_named_as_python_repr_writes_it() {
    let backslash = r"\";
    let zero_width = char::from_u32(0x200B).expect("a character");
    let cases = [
        ("nobody's".to_owned(), "\"nobody's\"".to_owned()),
        ("say \"hi\"".to_owned(), "'say \"hi\"'".to_owned()),
        ("both ' and \"".to_owned(), "'both \\' and \"'".to_owned()),
        ("tab\there".to_owned(), "'tab\\there'".to_owned()),
        (
            format!("zero{zero_width}width"),
            format!("'zero{backslash}u200bwidth'"),
        ),
        ("café".to_owned(), "'café'".to_owned()),
        ("back\\slash".to_owned(), "'back\\\\slash'".to_owned()),
        (String::new(), "''".to_owned()),
    ];
    for (voice, shown) in cases {
        let fakes = Fakes::new();
        let service = fakes.service();

        let refused = refusal(
            service
                .save(with(&speech_defaults(), |s| s.tts_voice.clone_from(&voice)))
                .await,
        );

        assert_eq!(
            refused,
            settings_error(
                422,
                &format!("speaches-ai/Kokoro-82M-v1.0-ONNX has no voice {shown}.")
            ),
            "{voice:?}"
        );
    }
}

/// Only what changed is checked: a saved model wiped by hand, or a saved voice the server no
/// longer lists, does not block the other settings.
#[tokio::test]
async fn speed_saves_while_the_saved_model_is_missing() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    let chosen = with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned());
    service.save(chosen.clone()).await.expect("saved");
    fakes.installed.remove(SMALL);
    fakes.voice_server.set_voices(KOKORO, vec![emma()]);

    let saved = service
        .save(with(&chosen, |s| s.tts_speed = 0.8))
        .await
        .expect("saved");

    assert_eq!(saved.stt_model, SMALL);
    assert!((saved.tts_speed - 0.8).abs() < f64::EPSILON);
    assert_eq!(saved.missing, [RECOGNITION]);
    let view = service.view().await.expect("the view");
    assert!((view.tts_speed - 0.8).abs() < f64::EPSILON);
}

#[tokio::test]
async fn turn_length_saves_while_speaches_is_down() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.installed.add(KOKORO_INT8);
    let chosen = with(&speech_defaults(), |s| {
        s.stt_model = SMALL.to_owned();
        s.tts_model = KOKORO_INT8.to_owned();
    });
    service.save(chosen.clone()).await.expect("saved");
    fakes.recognition.set_error(Some(unreachable()));
    fakes.voice_server.set_error(Some(unreachable()));

    let saved = service
        .save(with(&chosen, |s| s.max_turn_s = 300))
        .await
        .expect("saved");

    assert_eq!(
        (saved.stt_model.as_str(), saved.max_turn_s, saved.missing),
        (SMALL, 300, Vec::new())
    );
    // The defaults are always installed: going back to them needs no check either.
    let saved = service.save(speech_defaults()).await.expect("saved");
    assert_eq!(
        (
            saved.stt_model.as_str(),
            saved.tts_model.as_str(),
            saved.source
        ),
        (WHISPER, KOKORO, Source::Saved)
    );
}

#[tokio::test]
async fn changing_a_model_or_the_voice_still_checks_it() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    let chosen = with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned());
    service.save(chosen.clone()).await.expect("saved");
    fakes.installed.remove(SMALL);

    let changes: [(Change, &str); 2] = [
        (
            |s| s.stt_model = TINY.to_owned(),
            "Systran/faster-whisper-tiny.en is not installed: download it first.",
        ),
        (
            |s| s.tts_voice = "nobody".to_owned(),
            "speaches-ai/Kokoro-82M-v1.0-ONNX has no voice 'nobody'.",
        ),
    ];
    for (change, message) in changes {
        let refused = refusal(service.save(with(&chosen, change)).await);
        assert_eq!(refused, settings_error(422, message));
    }
    assert_eq!(service.view().await.expect("the view").stt_model, SMALL);
}

#[tokio::test]
async fn save_reports_a_server_that_does_not_answer() {
    let errors = [
        unreachable(),
        SpeechError::EngineUnreachable {
            base_url: "http://localhost:8000".to_owned(),
        },
    ];
    for error in errors {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.recognition.set_error(Some(error.clone()));
        fakes.voice_server.set_error(Some(error.clone()));

        let refused = refusal(
            service
                .save(with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned()))
                .await,
        );

        assert_eq!(
            refused,
            settings_error(
                502,
                "Could not check that Systran/faster-whisper-small.en is installed: Could not \
                 connect to http://localhost:8000."
            ),
            "{error:?}"
        );
        // The defaults need no check (they are always installed): the speed and the turn still
        // save.
        let saved = service
            .save(with(&speech_defaults(), |s| s.max_turn_s = 300))
            .await
            .expect("saved");
        assert_eq!((saved.max_turn_s, saved.source), (300, Source::Saved));
    }
}

/// The save half of Python's `test_voices_come_from_the_server_and_are_checked_only_when_listed`;
/// its `voices()` half is in `speech_service_models`.
#[tokio::test]
async fn voices_are_checked_only_when_listed() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(KOKORO_INT8);
    fakes.voice_server.set_voices(KOKORO_INT8, Vec::new());

    let saved = service
        .save(with(&speech_defaults(), |s| {
            s.tts_model = KOKORO_INT8.to_owned();
            s.tts_voice = "my_voice".to_owned();
        }))
        .await
        .expect("saved");

    assert_eq!(saved.tts_voice, "my_voice");
}

/// A voice server that does not answer lists no voices (Python's `voices()` swallows the
/// error), so a new voice of the same model is not checked.
#[tokio::test]
async fn a_new_voice_saves_while_the_voice_server_does_not_answer() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.voice_server.set_error(Some(unreachable()));

    let saved = service
        .save(with(&speech_defaults(), |s| {
            s.tts_voice = "my_voice".to_owned();
        }))
        .await
        .expect("saved");

    assert_eq!(
        (saved.tts_voice.as_str(), saved.source),
        ("my_voice", Source::Saved)
    );
}

/// The save half of Python's `test_a_half_written_model_is_not_installed`: Speaches lists the
/// folder, but the files are not all there. Its models and download half is in
/// `speech_service_models`.
#[tokio::test]
async fn a_half_written_model_is_not_installed() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.files.set_partial(&[SMALL]);

    let refused = refusal(
        service
            .save(with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned()))
            .await,
    );

    assert_eq!(
        refused,
        settings_error(
            422,
            "Systran/faster-whisper-small.en is not installed: download it first."
        )
    );
}

/// The saved model was complete when chosen, and is half-written now (an api killed while
/// downloading it again): a conversation uses the default.
#[tokio::test]
async fn a_half_written_saved_model_gives_way_to_the_default() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    let chosen = with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned());
    service.save(chosen).await.expect("saved");
    fakes.files.set_partial(&[SMALL]);

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.missing),
        (on_speaches(WHISPER), vec![RECOGNITION])
    );
    assert_eq!(
        service.view().await.expect("the view").missing,
        [RECOGNITION]
    );
}

#[tokio::test]
async fn the_default_longest_turn_is_known_before_any_session() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.repository.fail_loads(true); // read from the defaults alone

    assert_eq!(service.default_max_turn_s(), speech_defaults().max_turn_s);
    assert_eq!(fakes.repository.journal(), Vec::<&str>::new());
}

// ---------------------------------------------------------------- engines and GPU models

#[tokio::test]
async fn switching_to_a_stopped_engine_is_refused() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.gpu.set_up(false);

    let refused = refusal(
        service
            .save(with(&speech_defaults(), |s| {
                s.stt_engine = SttEngine::Whispercpp;
            }))
            .await,
    );

    assert_eq!(refused, settings_error(409, GPU_STOPPED));
    assert_eq!(
        service.view().await.expect("the view").source,
        Source::Environment
    );
}

#[tokio::test]
async fn switching_to_an_unusable_gpu_engine_is_refused() {
    let cases: [(&str, DepsChange, &str); 2] = [
        ("files", |deps| deps.files = None, GPU_NEEDS_FILES),
        ("gpu_stt", |deps| deps.gpu_stt = None, GPU_STOPPED),
    ];
    for (missing, change, message) in cases {
        let fakes = Fakes::new();
        let service = fakes.build(change);

        let refused = refusal(
            service
                .save(with(&speech_defaults(), |s| {
                    s.stt_engine = SttEngine::Whispercpp;
                }))
                .await,
        );

        assert_eq!(refused, settings_error(409, message), "without {missing}");
    }
}

#[tokio::test]
async fn switching_back_to_a_stopped_speaches_is_refused() {
    let fakes = Fakes::new();
    let service = fakes.service();
    let gpu_settings = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
    service.save(gpu_settings).await.expect("saved");
    fakes.recognition.set_error(Some(unreachable()));

    let refused = refusal(service.save(speech_defaults()).await);

    assert_eq!(refused, settings_error(409, SPEACHES_STOPPED));
    assert_eq!(
        service.view().await.expect("the view").stt_engine,
        SttEngine::Whispercpp
    );
}

#[tokio::test]
async fn switching_to_a_running_engine_saves() {
    let fakes = Fakes::new();
    let service = fakes.service();

    let saved = service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
        }))
        .await
        .expect("saved");

    assert_eq!(
        (
            saved.stt_engine,
            saved.stt_model.as_str(),
            saved.stt_gpu_model.as_str(),
            saved.source
        ),
        (SttEngine::Whispercpp, WHISPER, SMALL_Q8, Source::Saved)
    );
    assert_eq!(
        service.view().await.expect("the view").stt_engine,
        SttEngine::Whispercpp
    );

    let saved = service.save(speech_defaults()).await.expect("saved"); // back to Speaches
    assert_eq!(
        (saved.stt_engine, saved.source),
        (SttEngine::Openai, Source::Saved)
    );
}

#[tokio::test]
async fn a_gpu_model_must_be_installed() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL); // on Speaches, but not a whisper.cpp file
    let mut refusals = Vec::new();

    for model in [MEDIUM_Q5, SMALL] {
        let refused = refusal(
            service
                .save(with(&speech_defaults(), |s| {
                    s.stt_gpu_model = model.to_owned();
                }))
                .await,
        );
        refusals.push(refused);
    }

    assert_eq!(
        refusals,
        [
            settings_error(
                422,
                "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin is not installed: download it \
                 first."
            ),
            settings_error(
                422,
                "Systran/faster-whisper-small.en is not a speech recognition model for \
                 whisper.cpp."
            ),
        ]
    );
    fakes.installed.add(MEDIUM_Q5);
    let saved = service
        .save(with(&speech_defaults(), |s| {
            s.stt_gpu_model = MEDIUM_Q5.to_owned();
        }))
        .await
        .expect("saved");
    assert_eq!(
        (saved.stt_gpu_model.as_str(), saved.stt_model.as_str()),
        (MEDIUM_Q5, WHISPER)
    );
    // The default is always accepted, as `just voice gpu` downloads it before the server starts.
    let saved = service.save(speech_defaults()).await.expect("saved");
    assert_eq!(saved.stt_gpu_model, SMALL_Q8);
    // Without the models folder, no GPU file can be found.
    let refused = refusal(
        fakes
            .build(|deps| deps.files = None)
            .save(with(&speech_defaults(), |s| {
                s.stt_gpu_model = MEDIUM_Q5.to_owned();
            }))
            .await,
    );
    assert_eq!(refused, settings_error(422, GPU_NEEDS_FILES));
}

/// Review Focus 4: the saved engine stopped, and the learner changes something else. Python's
/// last check, of `models()`, is in `speech_service_models`.
#[tokio::test]
async fn only_a_changed_engine_is_checked() {
    let fakes = Fakes::new();
    let service = fakes.service();
    let chosen = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
    service.save(chosen.clone()).await.expect("saved");
    fakes.gpu.set_up(false);

    let saved = service
        .save(with(&chosen, |s| s.tts_speed = 1.2))
        .await
        .expect("saved");

    assert_eq!(saved.stt_engine, SttEngine::Whispercpp);
    assert!((saved.tts_speed - 1.2).abs() < f64::EPSILON);
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_engine, view.stt_model.as_str(), view.missing),
        (SttEngine::Whispercpp, WHISPER, Vec::new())
    );
}

/// The learner cannot download it either, so say what is missing.
#[tokio::test]
async fn a_gpu_model_cannot_be_chosen_without_the_models_folder() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.files = None);

    let refused = refusal(
        service
            .save(with(&speech_defaults(), |s| {
                s.stt_gpu_model = MEDIUM_Q5.to_owned();
            }))
            .await,
    );

    assert_eq!(refused, settings_error(422, GPU_NEEDS_FILES));
}

/// Migration 0003 leaves a row saved before it with no GPU choice (`""`): wherever the saved
/// settings are read, the configured default (`VT_STT_GPU_MODEL`) stands in. Python's check of
/// the models' selection is in `speech_service_models`.
#[tokio::test]
async fn a_row_saved_before_the_gpu_engine_uses_the_configured_gpu_model() {
    let fakes = Fakes::new();
    let store = SqlStore::open();
    fakes.installed.add(BASE_EN);
    let service = fakes.build(|deps| {
        deps.repository = store.repository();
        deps.defaults = with(&speech_defaults(), |s| s.stt_gpu_model = BASE_EN.to_owned());
    });
    store
        .repository
        .save(&with(&speech_defaults(), |s| {
            s.stt_gpu_model = String::new();
            s.tts_speed = 1.1;
        }))
        .await
        .expect("saved past the service");

    let view = service.view().await.expect("the view");
    assert_eq!(
        (
            view.stt_gpu_model.as_str(),
            view.source,
            view.missing.clone()
        ),
        (BASE_EN, Source::Saved, Vec::new())
    );
    assert!((view.tts_speed - 1.1).abs() < f64::EPSILON);

    let shown = settings_of(&view);
    let saved = service
        .save(with(&shown, |s| s.tts_speed = 1.2)) // as the UI does
        .await
        .expect("saved");

    assert_eq!(saved.stt_gpu_model, BASE_EN);
    assert!((saved.tts_speed - 1.2).abs() < f64::EPSILON);
    let row = store.repository.load().await.expect("the row");
    assert_eq!(row.map(|s| s.stt_gpu_model), Some(BASE_EN.to_owned()));
}

#[tokio::test]
async fn a_conversation_on_a_row_without_a_gpu_choice_uses_the_configured_model() {
    let fakes = Fakes::new();
    let store = SqlStore::open();
    fakes.installed.add(BASE_EN);
    let service = fakes.build(|deps| {
        deps.repository = store.repository();
        deps.defaults = with(&speech_defaults(), |s| s.stt_gpu_model = BASE_EN.to_owned());
    });
    store
        .repository
        .save(&with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_gpu_model = String::new();
        }))
        .await
        .expect("saved past the service");

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(speech.recognition, on_the_gpu(BASE_EN));
    assert_eq!(speech.missing, []); // nothing was chosen, so nothing is missing
}

// ---------------------------------------------------------------- the settings lock

/// Each save reads the settings, checks what changed and writes them, under one lock: a second
/// save waits for the first to write before it reads.
#[tokio::test]
async fn two_saves_at_once_take_turns() {
    let fakes = Fakes::with_repository(MemorySpeechRepository::pausing(Duration::ZERO));
    let service = fakes.service();

    let (first, second) = tokio::join!(
        service.save(with(&speech_defaults(), |s| s.tts_speed = 1.1)),
        service.save(with(&speech_defaults(), |s| s.tts_speed = 1.2)),
    );

    first.expect("the first saved");
    second.expect("the second saved");
    assert_eq!(fakes.repository.journal(), ["load", "save", "load", "save"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_saves_on_two_threads_take_turns() {
    let fakes = Fakes::with_repository(MemorySpeechRepository::pausing(Duration::from_millis(20)));
    let service = fakes.service();
    let saves: Vec<_> = [1.1, 1.2]
        .into_iter()
        .map(|speed| {
            let service = Arc::clone(&service);
            tokio::spawn(async move {
                service
                    .save(with(&speech_defaults(), |s| s.tts_speed = speed))
                    .await
            })
        })
        .collect();

    for save in saves {
        save.await.expect("no panic").expect("saved");
    }
    assert_eq!(fakes.repository.journal(), ["load", "save", "load", "save"]);
}

/// The second save reads what the first wrote: its GPU model has not changed, so the engines
/// hear of the change once.
#[tokio::test]
async fn two_saves_of_a_new_gpu_model_tell_the_engines_once() {
    let fakes = Fakes::with_repository(MemorySpeechRepository::pausing(Duration::ZERO));
    fakes.installed.add(MEDIUM_Q5);
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    let chosen = with(&speech_defaults(), |s| {
        s.stt_gpu_model = MEDIUM_Q5.to_owned();
    });

    let (first, second) = tokio::join!(service.save(chosen.clone()), service.save(chosen.clone()));

    first.expect("the first saved");
    second.expect("the second saved");
    assert_eq!(fakes.models_changed.finished.get(), 1);
    assert_eq!(fakes.repository.saved(), Some(chosen));
}

/// Python's reads take no lock: while a save waits for a slow server, the view, a conversation's
/// speech, the status and the recognition model answer at once, with the settings as they were.
/// A second save waits its turn before it reads anything.
#[tokio::test]
async fn reads_do_not_wait_for_a_save_in_progress() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(KOKORO_INT8);
    fakes.voice_server.hold_voices(KOKORO_INT8);
    let first = with(&speech_defaults(), |s| s.tts_model = KOKORO_INT8.to_owned());
    let second = with(&first, |s| s.tts_speed = 1.2);
    let saving = tokio::spawn({
        let service = Arc::clone(&service);
        let first = first.clone();
        async move { service.save(first).await }
    });
    within(
        "the save asking for the voices",
        fakes.voice_server.held_asked.passed(),
    )
    .await;
    let waiting = tokio::spawn({
        let service = Arc::clone(&service);
        let second = second.clone();
        async move { service.save(second).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(fakes.repository.journal(), ["load"]);
    assert_eq!(
        within("the view", service.view()).await.expect("the view"),
        view_of(&speech_defaults(), Source::Environment, &[], &[])
    );
    let speech = within("the session's speech", service.for_session())
        .await
        .expect("the session's speech");
    assert_eq!(speech.voice.model, KOKORO);
    within("the status", service.status())
        .await
        .expect("the status");
    within("the recognition model", service.recognition_model())
        .await
        .expect("the model");

    fakes.voice_server.answer_held.open();
    within("the first save", saving)
        .await
        .expect("no panic")
        .expect("saved");
    within("the second save", waiting)
        .await
        .expect("no panic")
        .expect("saved");
    assert_eq!(fakes.repository.saved(), Some(second));
}

/// A save that gives up while it waits for the lock has read and written nothing.
#[tokio::test]
async fn a_save_cancelled_while_it_waits_for_the_lock_stores_nothing() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(KOKORO_INT8);
    fakes.voice_server.hold_voices(KOKORO_INT8);
    let first = with(&speech_defaults(), |s| s.tts_model = KOKORO_INT8.to_owned());
    let saving = tokio::spawn({
        let service = Arc::clone(&service);
        let first = first.clone();
        async move { service.save(first).await }
    });
    within(
        "the save asking for the voices",
        fakes.voice_server.held_asked.passed(),
    )
    .await;
    let waiting = tokio::spawn({
        let service = Arc::clone(&service);
        async move {
            service
                .save(with(&speech_defaults(), |s| s.tts_speed = 1.2))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    waiting.abort();
    assert!(
        waiting
            .await
            .as_ref()
            .is_err_and(tokio::task::JoinError::is_cancelled)
    );
    fakes.voice_server.answer_held.open();
    within("the first save", saving)
        .await
        .expect("no panic")
        .expect("saved");

    assert_eq!(fakes.repository.journal(), ["load", "save"]);
    assert_eq!(fakes.repository.saved(), Some(first));
}

/// Python tells the engines once it has let the lock go: another save need not wait for an
/// engine's restart.
#[tokio::test]
async fn a_save_does_not_wait_for_the_engines_to_hear_of_another() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.installed.add(BASE_Q8);
    fakes.models_changed.hold();
    let chosen = with(&local_defaults(), |s| s.stt_gpu_model = BASE_Q8.to_owned());
    let telling = tokio::spawn({
        let service = Arc::clone(&service);
        let chosen = chosen.clone();
        async move { service.save(chosen).await }
    });
    fakes
        .models_changed
        .started
        .reached(1, "models_changed's start")
        .await;

    let saved = within(
        "a second save while the engines restart",
        service.save(with(&chosen, |s| s.tts_speed = 1.2)),
    )
    .await
    .expect("saved");

    assert!((saved.tts_speed - 1.2).abs() < f64::EPSILON);
    assert_eq!(fakes.models_changed.finished.get(), 0);
    fakes.models_changed.release();
    within("the first save", telling)
        .await
        .expect("no panic")
        .expect("saved");
    assert_eq!(fakes.models_changed.finished.get(), 1);
}

/// Python gathers a session's lookups: the GPU loads its model while Speaches is still asked
/// about the saved Speaches model, so a slow Speaches does not hold the load back.
#[tokio::test]
async fn a_conversation_loads_the_gpu_model_while_speaches_is_asked() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.installed.add(SMALL_Q8);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_model = SMALL.to_owned();
        }))
        .await
        .expect("saved");
    fakes.recognition.hold_installed();
    let starting = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.for_session().await }
    });

    eventually("the GPU's load while Speaches has not answered", || {
        !fakes.gpu.loaded().is_empty()
    })
    .await;
    fakes.recognition.answer_installed();
    let speech = within("the session's speech", starting)
        .await
        .expect("no panic")
        .expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.fallback),
        (on_the_gpu(SMALL_Q8), Some(on_speaches(SMALL)))
    );
}

// ---------------------------------------------------------------- a store that fails

#[tokio::test]
async fn a_save_the_store_refuses_is_a_storage_error() {
    let fakes = Fakes::new();
    fakes.installed.add(MEDIUM_Q5);
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.repository.fail_saves(true);

    let error = storage_error(
        service
            .save(with(&speech_defaults(), |s| {
                s.stt_gpu_model = MEDIUM_Q5.to_owned();
            }))
            .await,
    );

    assert!(matches!(error, StorageError::Closed), "{error:?}");
    assert_eq!(fakes.repository.saved(), None);
    assert_eq!(fakes.models_changed.started.get(), 0);
}

#[tokio::test]
async fn a_store_that_cannot_be_read_is_a_storage_error() {
    for mode in [SpeechMode::Services, SpeechMode::Local] {
        let fakes = Fakes::new();
        let (service, defaults) = match mode {
            SpeechMode::Services => (fakes.service(), speech_defaults()),
            SpeechMode::Local => (fakes.local(), local_defaults()),
            SpeechMode::Device => unreachable!("the phone's speech has a suite of its own"),
        };
        fakes.repository.fail_loads(true);

        let failures = [
            ("view", storage_error(service.view().await)),
            ("save", storage_error(service.save(defaults).await)),
            (
                "recognition_model",
                storage_error(service.recognition_model().await),
            ),
            ("for_session", storage_error(service.for_session().await)),
            ("status", storage_error(service.status().await)),
        ];

        for (call, error) in failures {
            assert!(
                matches!(error, StorageError::Closed),
                "{mode}: {call}: {error:?}"
            );
        }
        assert_eq!(fakes.gpu.loaded(), Vec::<String>::new(), "{mode}");
        assert_eq!(fakes.repository.saved(), None, "{mode}");
    }
}

// ---------------------------------------------------------------- models_changed

/// Python's `save` tells the engines (`_tell_engines`) when the GPU model changed, and returns
/// once they have heard. Local mode wires it; services mode runs it too when given one.
#[tokio::test]
async fn a_save_that_changes_the_gpu_model_tells_the_engines() {
    for mode in [SpeechMode::Local, SpeechMode::Services] {
        let fakes = Fakes::new();
        let (service, defaults, other) = match mode {
            SpeechMode::Local => (
                fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook())),
                local_defaults(),
                BASE_Q8,
            ),
            SpeechMode::Services => (
                fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook())),
                speech_defaults(),
                MEDIUM_Q5,
            ),
            SpeechMode::Device => unreachable!("the phone has no whisper.cpp"),
        };
        fakes.installed.add(other);
        let other_model = with(&defaults, |s| s.stt_gpu_model = other.to_owned());
        let told = || fakes.models_changed.finished.get();

        service
            .save(with(&defaults, |s| s.tts_speed = 1.2))
            .await
            .expect("saved");
        assert_eq!(told(), 0, "{mode}: the speed alone");

        service.save(other_model.clone()).await.expect("saved");
        assert_eq!(told(), 1, "{mode}: another GPU model");

        service.save(other_model).await.expect("saved");
        assert_eq!(told(), 1, "{mode}: the same one again");

        refusal(
            service
                .save(with(&defaults, |s| s.stt_gpu_model = TINY.to_owned()))
                .await,
        );
        assert_eq!(told(), 1, "{mode}: a refused one");

        service.save(defaults).await.expect("saved");
        assert_eq!(told(), 2, "{mode}: back to the default");
        assert_eq!(fakes.models_changed.started.get(), 2, "{mode}");
    }
}

/// Python shields `models_changed` (`asyncio.shield`): an engine is never left stopped
/// mid-restart because the request that changed the model went away.
#[tokio::test]
async fn the_engines_hear_of_a_save_whose_caller_went_away() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.installed.add(BASE_Q8);
    fakes.models_changed.hold();
    let chosen = with(&local_defaults(), |s| s.stt_gpu_model = BASE_Q8.to_owned());
    let save = tokio::spawn({
        let service = Arc::clone(&service);
        let chosen = chosen.clone();
        async move { service.save(chosen).await }
    });
    fakes
        .models_changed
        .started
        .reached(1, "models_changed's start")
        .await;

    save.abort();
    let ended = save.await;
    fakes.models_changed.release();

    assert!(
        ended
            .as_ref()
            .is_err_and(tokio::task::JoinError::is_cancelled),
        "{ended:?}"
    );
    fakes
        .models_changed
        .finished
        .reached(1, "models_changed's end, past the cancelled save")
        .await;
    assert_eq!(fakes.repository.saved(), Some(chosen));
}

// ---------------------------------------------------------------- conversations

#[tokio::test]
async fn for_session_falls_back_to_default_when_missing() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.installed.add(ALBA);
    service
        .save(SpeechSettings {
            stt_model: SMALL.to_owned(),
            stt_engine: SttEngine::Openai,
            stt_gpu_model: SMALL_Q8.to_owned(),
            tts_model: ALBA.to_owned(),
            tts_voice: "alba".to_owned(),
            tts_speed: 1.1,
            max_turn_s: 180,
        })
        .await
        .expect("saved");
    assert_eq!(
        service.for_session().await.expect("the session's speech"),
        session(
            on_speaches(SMALL),
            voice_choice(ALBA, "alba", 1.1, Some(24_000)),
            180
        )
    );

    fakes.installed.remove(SMALL); // removed with Speaches' own tools
    fakes.installed.remove(ALBA);

    assert_eq!(
        service.for_session().await.expect("the session's speech"),
        SessionSpeech {
            missing: vec![RECOGNITION, VOICE],
            ..session(
                on_speaches(WHISPER),
                voice_choice(KOKORO, "af_heart", 1.1, None),
                180
            )
        }
    );
    let view = service.view().await.expect("the view");
    assert_eq!(
        (
            view.stt_model.as_str(),
            view.tts_model.as_str(),
            view.missing
        ),
        (SMALL, ALBA, vec![RECOGNITION, VOICE])
    );
}

#[tokio::test]
async fn for_session_keeps_the_choice_when_the_server_does_not_answer() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    service
        .save(with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned()))
        .await
        .expect("saved");
    fakes.recognition.set_error(Some(unreachable()));
    fakes.voice_server.set_error(Some(unreachable()));

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition.model.as_str(), speech.missing),
        (SMALL, Vec::new())
    );
    assert_eq!(service.view().await.expect("the view").missing, []);
}

#[tokio::test]
async fn session_uses_the_gpu_and_loads_its_model() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
        }))
        .await
        .expect("saved");

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(speech.recognition, on_the_gpu(SMALL_Q8));
    assert_eq!(speech.recognition.server_model, SMALL_Q8_PATH);
    assert_eq!(fakes.gpu.loaded(), [SMALL_Q8_PATH]);
    assert_eq!(speech.fallback, Some(on_speaches(WHISPER)));
    assert_eq!(
        (speech.missing, speech.gpu_problem, speech.gpu_model_label),
        (Vec::new(), None, None)
    );
}

#[tokio::test]
async fn a_speaches_session_never_asks_the_gpu() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.fallback, speech.gpu_problem),
        (on_speaches(WHISPER), None, None)
    );
    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
}

/// Loading swaps the model in GPU memory: only a conversation that starts does it.
#[tokio::test]
async fn view_and_status_do_not_load() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);
    let chosen = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);

    service.save(chosen.clone()).await.expect("saved");
    service
        .save(with(&chosen, |s| s.tts_speed = 1.2))
        .await
        .expect("saved");
    service.view().await.expect("the view");
    service.status().await.expect("the status");

    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
}

/// Review Focus 2 and 4: the saved engine (here `VT_STT_BACKEND`) cannot transcribe, so
/// Speaches does, and the conversation says why.
#[tokio::test]
async fn session_says_why_the_gpu_does_not_transcribe() {
    let cases = [
        ("stopped", GpuProblem::Stopped),
        ("no GPU engine", GpuProblem::Stopped), // only tests leave the GPU server out
        ("no models folder", GpuProblem::NoModelsDir),
        ("no model file", GpuProblem::NoModel),
    ];
    for (cause, problem) in cases {
        let fakes = Fakes::new();
        fakes.installed.add(SMALL_Q8);
        match cause {
            "stopped" => fakes.gpu.set_up(false),
            "no model file" => fakes.installed.remove(SMALL_Q8),
            _ => {}
        }
        let service = fakes.build(|deps| {
            deps.defaults = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
            match cause {
                "no models folder" => deps.files = None,
                "no GPU engine" => deps.gpu_stt = None,
                _ => {}
            }
        });

        let speech = service.for_session().await.expect("the session's speech");

        assert_eq!(
            (speech.recognition, speech.fallback),
            (on_speaches(WHISPER), None),
            "{cause}"
        );
        assert_eq!(
            (speech.gpu_problem, speech.gpu_model_label),
            (Some(problem), None),
            "{cause}"
        );
        assert_eq!(speech.missing, [], "{cause}");
        assert_eq!(fakes.gpu.loaded(), Vec::<String>::new(), "{cause}");
        assert_eq!(
            service.view().await.expect("the view").missing,
            [],
            "{cause}"
        );
    }
}

#[tokio::test]
async fn session_says_no_model_when_neither_the_choice_nor_the_default_is_there() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(MEDIUM_Q5);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_gpu_model = MEDIUM_Q5.to_owned();
        }))
        .await
        .expect("saved");
    fakes.installed.remove(MEDIUM_Q5); // removed by hand; the default was never downloaded

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.gpu_problem),
        (on_speaches(WHISPER), Some(GpuProblem::NoModel))
    );
    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
}

/// `present` found the file, but it went before `snapshot_path` looked: no model either.
#[tokio::test]
async fn a_gpu_file_gone_before_its_path_is_read_is_no_model() {
    let fakes = Fakes::new();
    fakes.installed.add(SMALL_Q8);
    fakes.files.set_pathless(&[SMALL_Q8]);
    let service = fakes.build(|deps| {
        deps.defaults = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
    });

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.fallback, speech.gpu_problem),
        (on_speaches(WHISPER), None, Some(GpuProblem::NoModel))
    );
    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
}

/// Review Focus 3: by its catalog label, perhaps too big for the GPU's memory.
#[tokio::test]
async fn session_says_which_gpu_model_did_not_load() {
    let errors = [
        load_failed(), // the file did not load: the server exited and dropped the connection
        SpeechError::Provider(ProviderError {
            reason: ProviderErrorReason::Connection,
            message: "http://localhost:8002/v1 did not answer in time.".to_owned(),
        }),
    ];
    for error in errors {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.installed.add(SMALL_Q8);
        fakes.installed.add(MEDIUM_Q5);
        service
            .save(with(&speech_defaults(), |s| {
                s.stt_engine = SttEngine::Whispercpp;
                s.stt_gpu_model = MEDIUM_Q5.to_owned();
            }))
            .await
            .expect("saved");
        fakes.gpu.set_load_error(Some(error.clone()));

        let speech = service.for_session().await.expect("the session's speech");

        assert_eq!(
            (speech.recognition, speech.fallback),
            (on_speaches(WHISPER), None),
            "{error:?}"
        );
        assert_eq!(
            (speech.gpu_problem, speech.gpu_model_label.as_deref()),
            (
                Some(GpuProblem::LoadFailed),
                Some("Whisper medium (English, 5-bit)")
            ),
            "{error:?}"
        );
        assert_eq!(
            fakes.gpu.loaded(),
            [format!("snapshots/{MEDIUM_Q5}")],
            "{error:?}"
        );
        let again = service.for_session().await.expect("the session's speech");
        assert_eq!(again.gpu_problem, Some(GpuProblem::LoadFailed)); // each start tries again
        assert_eq!(fakes.gpu.loaded().len(), 2, "{error:?}");
    }
}

#[tokio::test]
async fn a_configured_gpu_model_that_did_not_load_is_named_by_its_id() {
    let tiny = "ggerganov/whisper.cpp/ggml-tiny.en.bin"; // `VT_STT_GPU_MODEL`, not in the catalog
    let fakes = Fakes::new();
    fakes.installed.add(tiny);
    fakes.gpu.set_load_error(Some(load_failed()));
    let service = fakes.build(|deps| {
        deps.defaults = with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_gpu_model = tiny.to_owned();
        });
    });

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.gpu_problem, speech.gpu_model_label.as_deref()),
        (Some(GpuProblem::LoadFailed), Some(tiny))
    );
}

/// Python logs each failed load as a warning, with the model and the server's message: a model
/// too big for the GPU fails at each conversation start, and the warning says so.
#[tokio::test]
async fn a_gpu_model_that_does_not_load_is_logged() {
    for mode in [SpeechMode::Services, SpeechMode::Local] {
        let fakes = Fakes::new();
        let service = match mode {
            SpeechMode::Services => fakes.build(|deps| {
                deps.defaults = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
            }),
            SpeechMode::Local => fakes.local(),
            SpeechMode::Device => unreachable!("the phone has no whisper.cpp"),
        };
        fakes.installed.add(SMALL_Q8);
        fakes.gpu.set_load_error(Some(load_failed()));

        let (speech, logs) = capture(service.for_session()).await;

        speech.expect("the session's speech");
        let warnings = logs.warnings_from(SPEECH_LOGS);
        assert_eq!(warnings.len(), 1, "{mode}: {warnings:?}");
        let message = load_failed().provider_error().message;
        assert!(
            warnings[0].text.contains(SMALL_Q8) && warnings[0].text.contains(&message),
            "{mode}: {}",
            warnings[0].text
        );
    }
}

#[tokio::test]
async fn missing_gpu_model_uses_the_gpu_default() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);
    fakes.installed.add(MEDIUM_Q5);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_gpu_model = MEDIUM_Q5.to_owned();
        }))
        .await
        .expect("saved");
    fakes.installed.remove(MEDIUM_Q5); // removed by hand

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        (speech.recognition, speech.missing),
        (on_the_gpu(SMALL_Q8), vec![RECOGNITION])
    );
    assert_eq!(fakes.gpu.loaded(), [SMALL_Q8_PATH]);
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_gpu_model.as_str(), view.missing),
        (MEDIUM_Q5, vec![RECOGNITION])
    );
}

#[tokio::test]
async fn the_chosen_gpu_model_is_used_when_present() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);
    fakes.installed.add(MEDIUM_Q5);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
            s.stt_gpu_model = MEDIUM_Q5.to_owned();
        }))
        .await
        .expect("saved");

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(speech.recognition, on_the_gpu(MEDIUM_Q5));
    assert_eq!(
        (fakes.gpu.loaded(), speech.missing),
        (vec![format!("snapshots/{MEDIUM_Q5}")], Vec::new())
    );
}

// ---------------------------------------------------------------- the recognition model

/// What whisper.cpp starts on (ruling): the model a conversation would use.
#[tokio::test]
async fn recognition_model_is_the_saved_one_when_present_else_the_default() {
    let fakes = Fakes::new();
    let service = fakes.local();
    assert_eq!(
        service.recognition_model().await.expect("the model"),
        SMALL_Q8
    );

    fakes.installed.add(BASE_Q8);
    service
        .save(with(&local_defaults(), |s| {
            s.stt_gpu_model = BASE_Q8.to_owned();
        }))
        .await
        .expect("saved");
    assert_eq!(
        service.recognition_model().await.expect("the model"),
        BASE_Q8
    );

    fakes.installed.remove(BASE_Q8); // removed by hand
    assert_eq!(
        service.recognition_model().await.expect("the model"),
        SMALL_Q8
    );
    assert_eq!(
        service
            .for_session()
            .await
            .expect("the session's speech")
            .recognition,
        on_the_gpu(SMALL_Q8)
    );
}

/// Without the models folder nothing can be found, so the default stands (services mode too).
#[tokio::test]
async fn recognition_model_without_the_models_folder_is_the_default() {
    let fakes = Fakes::new();
    fakes.installed.add(MEDIUM_Q5);
    fakes.repository.put(Some(with(&speech_defaults(), |s| {
        s.stt_gpu_model = MEDIUM_Q5.to_owned();
    })));

    assert_eq!(
        fakes
            .service()
            .recognition_model()
            .await
            .expect("the model"),
        MEDIUM_Q5
    );
    assert_eq!(
        fakes
            .build(|deps| deps.files = None)
            .recognition_model()
            .await
            .expect("the model"),
        SMALL_Q8
    );
}

// ---------------------------------------------------------------- the status

#[tokio::test]
async fn status_is_of_the_models_in_use() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.installed.add(ALBA);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_model = SMALL.to_owned();
            s.tts_model = ALBA.to_owned();
            s.tts_voice = "alba".to_owned();
        }))
        .await
        .expect("saved");

    assert_eq!(
        service.status().await.expect("the status"),
        SpeechStatus {
            recognition: ready(STT_URL, SMALL),
            recognition_engine: SttEngine::Openai,
            synthesis: ready(TTS_URL, ALBA),
        }
    );

    fakes.installed.remove(SMALL); // a voice turn falls back to the default: so does the status
    let status = service.status().await.expect("the status");
    assert_eq!(
        (
            status.recognition.model.as_str(),
            status.synthesis.model.as_str()
        ),
        (WHISPER, ALBA)
    );
}

#[tokio::test]
async fn status_reports_the_engine_in_use() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL_Q8);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_engine = SttEngine::Whispercpp;
        }))
        .await
        .expect("saved");

    let status = service.status().await.expect("the status");
    assert_eq!(
        (status.recognition_engine, status.recognition.model.as_str()),
        (SttEngine::Whispercpp, SMALL_Q8)
    );
    assert_eq!(status.recognition.base_url, GPU_URL); // the GPU server's
    // The GPU server is asked about the model by its id, not by its file's path.
    assert_eq!(fakes.gpu.statuses(), [SMALL_Q8]);

    fakes.gpu.set_up(false); // a conversation would fall back to Speaches: so does the status
    let status = service.status().await.expect("the status");
    assert_eq!(
        (status.recognition_engine, status.recognition.model.as_str()),
        (SttEngine::Openai, WHISPER)
    );
    assert_eq!(status.synthesis.model, KOKORO);
    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
}

// ---------------------------------------------------------------- transcription

#[tokio::test]
async fn transcribe_uses_the_growing_timeout() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.stt.set_text("Hello there");

    assert_eq!(
        service.transcribe(wav(), 90.0, &on_speaches(SMALL)).await,
        Ok("Hello there".to_owned())
    );

    assert_eq!(
        fakes.stt.asked(),
        [Transcription {
            wav: wav(),
            model: SMALL.to_owned(),
            timeout: timeout_for(90.0),
        }]
    );
    assert_eq!(timeout_for(90.0), Duration::from_secs(300));
}

/// The recognizer is given exactly `transcription_timeout_s(audio_s)`, fractions included.
#[tokio::test]
async fn the_recognizer_is_given_transcription_timeout_s() {
    for audio_s in [0.0, 0.3, 1.7, 2.5, 29.95, 300.0] {
        let fakes = Fakes::new();
        let service = fakes.service();

        service
            .transcribe(wav(), audio_s, &on_speaches(WHISPER))
            .await
            .expect("transcribed");
        service
            .transcribe(wav(), audio_s, &on_the_gpu(SMALL_Q8))
            .await
            .expect("transcribed");

        let given: Vec<Duration> = fakes
            .stt
            .asked()
            .into_iter()
            .chain(fakes.gpu.asked())
            .map(|asked| asked.timeout)
            .collect();
        assert_eq!(given, [timeout_for(audio_s); 2], "{audio_s} s");
    }
}

/// Python's `test_transcribe_with_the_gpu_records_its_speed`, but for the speed it records, which
/// `models()` shows (`speech_service_models`).
#[tokio::test]
async fn transcribe_with_the_gpu_records_its_speed() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.clock.set_readings(&[0.0, 0.5]); // 500 ms

    assert_eq!(
        service.transcribe(wav(), 2.0, &on_the_gpu(SMALL_Q8)).await,
        Ok(GPU_TEXT.to_owned())
    );

    assert_eq!(
        fakes.gpu.asked(),
        [Transcription {
            wav: wav(),
            model: SMALL_Q8_PATH.to_owned(),
            timeout: timeout_for(2.0),
        }]
    );
    assert_eq!(fakes.stt.calls(), 0);
    // The transcription is timed: the clock is read as it starts and as it ends.
    assert_eq!(fakes.clock.reads(), 2);
}

/// Python's `test_a_failed_transcription_is_not_measured`, but for the measurement, which
/// `models()` shows (`speech_service_models`): the recognizer's error comes back as it was, so a
/// conversation can tell a GPU server that went away (and fall back) from any other failure.
#[tokio::test]
async fn a_failed_transcription_is_not_measured() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.stt.set_error(Some(unreachable()));
    fakes.gpu.set_error(Some(load_failed()));

    assert_eq!(
        service.transcribe(wav(), 2.0, &on_speaches(WHISPER)).await,
        Err(unreachable())
    );
    assert_eq!(
        service.transcribe(wav(), 2.0, &on_the_gpu(SMALL_Q8)).await,
        Err(load_failed())
    );
}

/// Python's `_recognizer` picks whisper.cpp only when it is usable, which needs the models
/// folder; without it, even a whisper.cpp recognition goes to the Speaches adapter, with its
/// `server_model`.
#[tokio::test]
async fn a_gpu_recognition_without_the_models_folder_goes_to_the_speaches_adapter() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.files = None);

    assert_eq!(
        service.transcribe(wav(), 2.0, &on_the_gpu(SMALL_Q8)).await,
        Ok(STT_TEXT.to_owned())
    );

    assert_eq!(
        fakes.stt.asked(),
        [Transcription {
            wav: wav(),
            model: SMALL_Q8_PATH.to_owned(),
            timeout: timeout_for(2.0),
        }]
    );
    assert_eq!(fakes.gpu.asked(), []);
}

// ---------------------------------------------------------------- synthesis

#[tokio::test]
async fn synthesize_streams_the_tutors_voice() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.tts.set_chunks(vec![
        Ok(Bytes::from_static(b"\x01\x00")),
        Ok(Bytes::from_static(b"\x02\x00")),
    ]);
    let voice = voice_choice(KOKORO, "af_heart", 1.0, None);

    let chunks: Vec<_> = service.synthesize("Hi.", &voice).collect().await;

    assert_eq!(
        chunks,
        [
            Ok(Bytes::from_static(b"\x01\x00")),
            Ok(Bytes::from_static(b"\x02\x00")),
        ]
    );
    assert_eq!(fakes.tts.asked(), [("Hi.".to_owned(), voice)]);
}

#[tokio::test]
async fn synthesize_passes_on_a_voice_server_that_fails() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.tts.set_chunks(vec![
        Ok(Bytes::from_static(b"\x01\x00")),
        Err(unreachable()),
    ]);

    let chunks: Vec<_> = service
        .synthesize("Hi.", &voice_choice(KOKORO, "af_heart", 1.0, None))
        .collect()
        .await;

    assert_eq!(
        chunks,
        [Ok(Bytes::from_static(b"\x01\x00")), Err(unreachable())]
    );
}

// ---------------------------------------------------------------- local mode (the all-in-one app)

/// The status is whisper.cpp's even when it does not answer: no CPU engine stands in.
#[tokio::test]
async fn local_mode_status_asks_no_speaches() {
    let fakes = Fakes::new();
    let service = fakes.local();

    let status = service.status().await.expect("the status");

    assert_eq!(
        (status.recognition_engine, status.recognition.model.as_str()),
        (SttEngine::Whispercpp, SMALL_Q8)
    );
    assert!(status.recognition.reachable);
    assert_eq!(
        fakes.tts.statuses().last().map(String::as_str),
        Some(LOCAL_KOKORO)
    );

    fakes.gpu.set_up(false);
    let status = service.status().await.expect("the status");

    assert_eq!(
        (status.recognition_engine, status.recognition.model.as_str()),
        (SttEngine::Whispercpp, SMALL_Q8)
    );
    assert!(!status.recognition.reachable);
    assert_eq!(fakes.router.asked(), Vec::<String>::new());
    assert_eq!(fakes.stt.calls(), 0);
}

/// A conversation transcribes with whisper.cpp, whatever happens to it: a stopped engine is
/// started again by the next request that needs it, and a model that does not load fails each
/// turn with its own error. There is no Speaches to take over.
#[tokio::test]
async fn local_mode_never_falls_back_to_speaches() {
    for cause in ["running", "stopped", "load failed"] {
        let fakes = Fakes::new();
        fakes.gpu.set_up(cause != "stopped");
        fakes
            .gpu
            .set_load_error((cause == "load failed").then(load_failed));
        let service = fakes.local();

        let speech = service.for_session().await.expect("the session's speech");

        assert_eq!(speech.recognition, on_the_gpu(SMALL_Q8), "{cause}");
        assert_eq!(speech.fallback, None, "{cause}");
        // Nothing for the conversation to warn about in Speaches' or the GPU's words (ruling).
        assert_eq!(
            (speech.gpu_problem, speech.gpu_model_label),
            (None, None),
            "{cause}"
        );
        assert_eq!(
            speech.voice,
            voice_choice(LOCAL_KOKORO, "af_heart", 0.95, None),
            "{cause}"
        );
        assert_eq!(speech.missing, [], "{cause}");
        // Asked to load whatever its state: the request starts a stopped engine.
        assert_eq!(fakes.gpu.loaded(), [SMALL_Q8_PATH], "{cause}");
        assert_eq!(
            service
                .transcribe(b"RIFF".to_vec(), 2.0, &speech.recognition)
                .await,
            Ok(GPU_TEXT.to_owned()),
            "{cause}"
        );
        assert_eq!(
            fakes.gpu.asked(),
            [Transcription {
                wav: b"RIFF".to_vec(),
                model: SMALL_Q8_PATH.to_owned(),
                timeout: timeout_for(2.0),
            }],
            "{cause}"
        );
        assert_eq!(fakes.router.asked(), Vec::<String>::new(), "{cause}");
        assert_eq!(fakes.stt.calls(), 0, "{cause}");
    }
}

/// whisper.cpp is the only recognition engine here: choosing Speaches is refused, without
/// asking anything (the router answers "nothing installed", which is not "running").
#[tokio::test]
async fn local_mode_has_no_speaches_engine_to_switch_to() {
    let fakes = Fakes::new();
    let service = fakes.local();

    let refused = refusal(
        service
            .save(with(&local_defaults(), |s| {
                s.stt_engine = SttEngine::Openai;
            }))
            .await,
    );

    assert_eq!(refused, settings_error(409, NO_SPEACHES_HERE));
    assert_eq!(
        service.view().await.expect("the view").stt_engine,
        SttEngine::Whispercpp
    );
    assert_eq!(fakes.router.asked(), Vec::<String>::new());
}

/// Before the first run's downloads: the conversation still starts on whisper.cpp, with nothing
/// to load (and no path: `""`); a voice turn then says why it cannot transcribe. No Speaches.
#[tokio::test]
async fn local_session_without_any_recognition_model() {
    let fakes = Fakes::new();
    let service = fakes.local();
    fakes.installed.remove(SMALL_Q8);

    let speech = service.for_session().await.expect("the session's speech");

    assert_eq!(
        speech.recognition,
        Recognition {
            engine: SttEngine::Whispercpp,
            model: SMALL_Q8.to_owned(),
            server_model: String::new(),
        }
    );
    assert_eq!((speech.fallback, speech.gpu_problem), (None, None));
    assert_eq!(fakes.gpu.loaded(), Vec::<String>::new());
    assert_eq!(fakes.stt.calls(), 0);
}

/// What a learner of the all-in-one app cannot act on: the GPU as the only place it runs, and
/// the Docker developer's variables and commands.
fn developer_talk(message: &str) -> Vec<&'static str> {
    ["GPU", "VT_", "just voice", "docs/"]
        .into_iter()
        .filter(|word| message.contains(word))
        .collect()
}

/// The save half of Python's `test_local_mode_refusals_speak_to_the_learner`: every refusal of a
/// save that Settings → Voice can meet in local mode, in words for this computer. Its uninstall
/// and download half is in `speech_service_models`.
#[tokio::test]
async fn local_mode_refusals_speak_to_the_learner() {
    let fakes = Fakes::new();
    let service = fakes.local();
    fakes.installed.add(BASE_Q8);
    service
        .save(with(&local_defaults(), |s| {
            s.stt_gpu_model = BASE_Q8.to_owned();
        }))
        .await
        .expect("saved");
    let attempts: [(&str, Change, SpeechSettingsError); 3] = [
        (
            "switch to Speaches",
            |s| s.stt_engine = SttEngine::Openai,
            settings_error(409, NO_SPEACHES_HERE),
        ),
        (
            "a model not downloaded",
            |s| s.stt_gpu_model = MEDIUM_Q5.to_owned(),
            settings_error(
                422,
                "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin is not installed: download it \
                 first.",
            ),
        ),
        (
            "not a recognition model",
            |s| s.stt_gpu_model = "acme/models/voice.gguf".to_owned(),
            settings_error(
                422,
                "acme/models/voice.gguf is not a speech recognition model for whisper.cpp.",
            ),
        ),
    ];

    for (name, change, expected) in attempts {
        let refused = refusal(service.save(with(&local_defaults(), change)).await);
        assert_eq!(refused, expected, "{name}");
        assert_eq!(
            developer_talk(&refused.message),
            Vec::<&str>::new(),
            "{name}"
        );
    }
}

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    aliases: BTreeMap<String, String>,
    settings: BTreeMap<String, SpeechSettings>,
    sessions: Vec<SessionCase>,
    local_sessions: Vec<SessionCase>,
    save_changes: Vec<Map<String, Value>>,
    saves: Vec<SaveCases>,
    local_save_changes: Vec<Map<String, Value>>,
    local_saves: Vec<SaveCases>,
}

/// What a case starts from (see the recorder).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    mode: SpeechMode,
    defaults: String,
    saved: Option<String>,
    speaches: Option<Vec<String>>,
    files: Option<FilesState>,
    gpu: Option<GpuState>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesState {
    present: Vec<String>,
    partial: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GpuState {
    up: bool,
    fails: bool,
}

/// `[base_url, model, reachable, model_ready]`.
type StatusRow = (String, String, bool, bool);
/// `[engine, model, server_model]`.
type RecognitionRow = (SttEngine, String, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionCase {
    state: State,
    view: ViewRecord,
    status: (SttEngine, StatusRow, StatusRow),
    recognition_model: String,
    session: SessionRecord,
    loaded: Vec<String>,
    /// The text `transcribe` returned (`stt` or `gpu`: the adapter asked) and the model named.
    transcribed: (String, String),
    /// Local mode: the questions the router got.
    #[serde(default)]
    asked: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewRecord {
    source: Source,
    missing: Vec<SpeechKind>,
    pending: Vec<String>,
    stt_gpu_model: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionRecord {
    recognition: RecognitionRow,
    voice: (String, String, f64, Option<u32>),
    max_turn_s: u32,
    missing: Vec<SpeechKind>,
    fallback: Option<RecognitionRow>,
    gpu_problem: Option<String>,
    gpu_model_label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveCases {
    state: State,
    /// One per change, in order.
    outcomes: Vec<SaveOutcome>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveOutcome {
    #[serde(default)]
    error: Option<(u16, String)>,
    #[serde(default)]
    missing: Option<Vec<SpeechKind>>,
    #[serde(default)]
    models_changed: Option<usize>,
}

/// The golden, with every alias written back as its model id.
fn golden() -> Golden {
    let mut value: Value = serde_json::from_str(GOLDEN).expect("the golden is JSON");
    let aliases: BTreeMap<String, String> =
        serde_json::from_value(value["aliases"].clone()).expect("the golden's aliases");
    expand(&mut value, &aliases);
    serde_json::from_value(value).expect("the golden's shape")
}

/// `@alias` and `snapshots/@alias` as the model id they stand for.
fn expand(value: &mut Value, aliases: &BTreeMap<String, String>) {
    match value {
        Value::String(text) => {
            let (folder, alias) = text
                .strip_prefix("snapshots/")
                .map_or(("", text.as_str()), |rest| ("snapshots/", rest));
            if alias.starts_with('@') {
                let id = aliases
                    .get(alias)
                    .unwrap_or_else(|| panic!("the golden has no alias {alias}"));
                *text = format!("{folder}{id}");
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| expand(item, aliases)),
        Value::Object(fields) => fields.values_mut().for_each(|item| expand(item, aliases)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn ids(models: &[String]) -> Vec<&str> {
    models.iter().map(String::as_str).collect()
}

/// A service built from a case's state, over fakes set as the recorder's.
struct Replay {
    fakes: Fakes,
    server: Arc<FakeServer>,
    service: Arc<SpeechService>,
    defaults: SpeechSettings,
    saved: Option<SpeechSettings>,
}

impl Replay {
    fn new(golden: &Golden, state: &State) -> Self {
        let fakes = Fakes::new();
        let calls = Arc::clone(&fakes.calls);
        let server = if state.mode == SpeechMode::Local {
            FakeServer::router(Arc::clone(&calls))
        } else {
            let listed = state.speaches.as_deref().unwrap_or_default();
            let server = FakeServer::speaches(Folder::of(&ids(listed)), Arc::clone(&calls));
            if state.speaches.is_none() {
                server.set_error(Some(unreachable()));
            }
            server
        };
        let files = state.files.as_ref().map(|files| {
            let fake = FakeFiles::new(Folder::of(&ids(&files.present)), Arc::clone(&calls));
            fake.set_partial(&ids(&files.partial));
            fake as Arc<dyn ModelFiles>
        });
        if let Some(gpu) = &state.gpu {
            fakes.gpu.set_up(gpu.up);
            fakes.gpu.set_load_error(gpu.fails.then(load_failed));
        }
        fakes.gpu.set_text("gpu");
        fakes.stt.set_text("stt");
        let defaults = golden.settings[&state.defaults].clone();
        let saved = state
            .saved
            .as_ref()
            .map(|name| golden.settings[name].clone());
        fakes.repository.put(saved.clone());
        let service = SpeechService::new(SpeechDeps {
            recognition_server: Arc::clone(&server) as Arc<dyn SpeechModelServer>,
            voice_server: Arc::clone(&server) as Arc<dyn SpeechModelServer>,
            files,
            gpu_stt: state
                .gpu
                .as_ref()
                .map(|_| Arc::clone(&fakes.gpu) as Arc<dyn GpuSpeechToText>),
            defaults: defaults.clone(),
            mode: state.mode,
            models_changed: Some(fakes.models_changed.hook()),
            ..fakes.deps()
        });
        Self {
            fakes,
            server,
            service,
            defaults,
            saved,
        }
    }

    /// The settings the service shows: the saved ones (the configured GPU model for `""`), else
    /// the defaults.
    fn shown(&self) -> SpeechSettings {
        match &self.saved {
            Some(saved) if saved.stt_gpu_model.is_empty() => with(saved, |s| {
                s.stt_gpu_model.clone_from(&self.defaults.stt_gpu_model);
            }),
            Some(saved) => saved.clone(),
            None => self.defaults.clone(),
        }
    }
}

fn recognition_of((engine, model, server_model): &RecognitionRow) -> Recognition {
    Recognition {
        engine: *engine,
        model: model.clone(),
        server_model: server_model.clone(),
    }
}

fn status_of((base_url, model, reachable, model_ready): &StatusRow) -> ModelStatus {
    ModelStatus {
        base_url: base_url.clone(),
        model: model.clone(),
        reachable: *reachable,
        model_ready: *model_ready,
        detail: None,
    }
}

fn gpu_problem_of(name: &str) -> GpuProblem {
    match name {
        "stopped" => GpuProblem::Stopped,
        "no_models_dir" => GpuProblem::NoModelsDir,
        "no_model" => GpuProblem::NoModel,
        "load_failed" => GpuProblem::LoadFailed,
        other => panic!("the golden's GPU problem {other}"),
    }
}

fn session_of(record: &SessionRecord) -> SessionSpeech {
    let (model, voice, speed, rate) = &record.voice;
    SessionSpeech {
        recognition: recognition_of(&record.recognition),
        voice: voice_choice(model, voice, *speed, *rate),
        max_turn_s: record.max_turn_s,
        missing: record.missing.clone(),
        fallback: record.fallback.as_ref().map(recognition_of),
        gpu_problem: record.gpu_problem.as_deref().map(gpu_problem_of),
        gpu_model_label: record.gpu_model_label.clone(),
    }
}

async fn check_sessions(golden: &Golden, cases: &[SessionCase]) {
    assert!(!cases.is_empty(), "the golden has cases");
    for case in cases {
        let label = format!("{:?}", case.state);
        let replay = Replay::new(golden, &case.state);
        let service = &replay.service;

        let view = service.view().await.expect("the view");
        let status = service.status().await.expect("the status");
        let recognition_model = service.recognition_model().await.expect("the model");
        let speech = service.for_session().await.expect("the session's speech");
        let loaded = replay.fakes.gpu.loaded();
        let text = service
            .transcribe(wav(), 2.0, &speech.recognition)
            .await
            .expect("transcribed");

        let shown = with(&replay.shown(), |s| {
            s.stt_gpu_model.clone_from(&case.view.stt_gpu_model);
        });
        assert_eq!(
            view,
            view_of(
                &shown,
                case.view.source,
                &case.view.missing,
                &case.view.pending
            ),
            "view: {label}"
        );
        let (engine, recognition, synthesis) = &case.status;
        assert_eq!(
            status,
            SpeechStatus {
                recognition: status_of(recognition),
                recognition_engine: *engine,
                synthesis: status_of(synthesis),
            },
            "status: {label}"
        );
        assert_eq!(
            recognition_model, case.recognition_model,
            "recognition_model: {label}"
        );
        assert_eq!(speech, session_of(&case.session), "for_session: {label}");
        assert_eq!(loaded, case.loaded, "loaded: {label}");
        let (expected_text, expected_model) = &case.transcribed;
        assert_eq!(&text, expected_text, "transcribed by: {label}");
        let asked = if text == "gpu" {
            replay.fakes.gpu.asked()
        } else {
            replay.fakes.stt.asked()
        };
        let models: Vec<&str> = asked.iter().map(|asked| asked.model.as_str()).collect();
        assert_eq!(models, [expected_model.as_str()], "transcribed: {label}");
        assert_eq!(
            replay.fakes.gpu.asked().len() + replay.fakes.stt.asked().len(),
            1,
            "one transcription: {label}"
        );
        if let Some(expected) = &case.asked {
            let mut asked = replay.server.asked();
            asked.sort();
            asked.dedup();
            assert_eq!(&asked, expected, "the router asked: {label}");
        }
    }
}

/// `settings` with a golden change made, as the UI sends it.
fn changed(settings: &SpeechSettings, change: &Map<String, Value>) -> SpeechSettings {
    let mut value = serde_json::to_value(settings).expect("settings as JSON");
    value
        .as_object_mut()
        .expect("an object")
        .extend(change.clone());
    serde_json::from_value(value).expect("settings from JSON")
}

async fn check_saves(golden: &Golden, changes: &[Map<String, Value>], cases: &[SaveCases]) {
    assert!(!cases.is_empty(), "the golden has cases");
    for case in cases {
        assert_eq!(case.outcomes.len(), changes.len(), "{:?}", case.state);
        for (change, outcome) in changes.iter().zip(&case.outcomes) {
            let label = format!("{:?} + {change:?}", case.state);
            let replay = Replay::new(golden, &case.state);
            let sent = changed(&replay.shown(), change);

            let result = replay.service.save(sent.clone()).await;

            match outcome {
                SaveOutcome {
                    error: Some((status, message)),
                    missing: None,
                    models_changed: None,
                } => {
                    assert_eq!(refusal(result), settings_error(*status, message), "{label}");
                    assert_eq!(
                        replay.fakes.repository.saved(),
                        replay.saved,
                        "the store is as it was: {label}"
                    );
                    assert_eq!(
                        replay.fakes.models_changed.started.get(),
                        0,
                        "models_changed: {label}"
                    );
                }
                SaveOutcome {
                    error: None,
                    missing: Some(missing),
                    models_changed: Some(told),
                } => {
                    let view = result.unwrap_or_else(|error| panic!("{label}: {error:?}"));
                    assert_eq!(view, view_of(&sent, Source::Saved, missing, &[]), "{label}");
                    assert_eq!(
                        replay.fakes.repository.saved(),
                        Some(sent),
                        "stored: {label}"
                    );
                    assert_eq!(
                        replay.fakes.models_changed.finished.get(),
                        *told,
                        "models_changed: {label}"
                    );
                }
                _ => panic!("an outcome the golden does not write: {label}"),
            }
        }
    }
}

#[tokio::test]
async fn sessions_match_python() {
    let golden = golden();
    check_sessions(&golden, &golden.sessions).await;
}

#[tokio::test]
async fn local_sessions_match_python() {
    let golden = golden();
    check_sessions(&golden, &golden.local_sessions).await;
}

#[tokio::test]
async fn saves_match_python() {
    let golden = golden();
    check_saves(&golden, &golden.save_changes, &golden.saves).await;
}

#[tokio::test]
async fn local_saves_match_python() {
    let golden = golden();
    check_saves(&golden, &golden.local_save_changes, &golden.local_saves).await;
}

/// The golden's aliases are the support module's model ids.
#[test]
fn the_golden_names_the_models_of_the_fakes() {
    let golden = golden();
    for (alias, id) in [
        ("@whisper", WHISPER),
        ("@small", SMALL),
        ("@tiny", TINY),
        ("@kokoro", KOKORO),
        ("@kokoro-int8", KOKORO_INT8),
        ("@alba", ALBA),
        ("@small-q8", SMALL_Q8),
        ("@medium-q5", MEDIUM_Q5),
        ("@base-q8", BASE_Q8),
        ("@local-kokoro", LOCAL_KOKORO),
    ] {
        assert_eq!(golden.aliases[alias], id, "{alias}");
    }
    assert_eq!(golden.settings["defaults"], speech_defaults());
    assert_eq!(golden.settings["local-defaults"], local_defaults());
}
