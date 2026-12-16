//! `vt_api::services::speech`'s models, downloads, uninstall, voices, preview and close: the rest
//! of the Python api's `SpeechService` (`services/api/src/vt_api/services/speech.py`), after
//! `speech_service`'s settings, sessions and transcription.
//!
//! The first tests translate the rest of `tests/unit/test_speech_service.py` and keep their names
//! (without the `test_` prefix); a parametrised test checks each case in turn, each on fresh
//! fakes. Then come the parts of Python tests that `speech_service` left here because they read
//! `models()`, `voices()`, `download()` or `uninstall()`. The fakes are in
//! `speech_service_support`.
//!
//! Python waited for the service's download task itself (`files.finish()`, `asyncio.wait`). Here
//! the task is the service's own, so [`finish`] lets the fake's download end and then waits until
//! `models()` no longer shows a download, which Python's `_running()` stops showing only once
//! the task, and what it does after the download (choosing the model, telling the engines), is
//! over. Python's `files.task is None` is "the fake's `download` was never called".
//!
//! The rest are new:
//! - Python's messages, word for word (a model key named as `repr` writes it);
//! - measured speeds rounded as Python's `round(x, 1)` rounds them;
//! - the plan's rules: one download at a time, also on two threads and while another service
//!   holds the folder (`services/downloads.rs`); cancels and `close` that wait for the
//!   download's cleanup, which a second cancel never cuts short; `models_changed` after each
//!   model change, run to its end when the caller goes away;
//! - Python branches no test reached: a Speaches that stops answering once a download is done, a
//!   store that fails as a download ends, a store that cannot be read, and the warnings of a
//!   failed download or unload (logged by the download's own task, so captured on the test's
//!   thread).

mod speech_service_support;
mod support;

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use speech_service_support::{
    ALBA, BASE_EN, BASE_Q8, Fakes, KOKORO, KOKORO_INT8, LOCAL_BASE_Q8_KEY, LOCAL_KOKORO, MEDIUM_Q5,
    SMALL, SMALL_Q8, TINY, TURBO_Q5, WHISPER, alba_voice, emma, eventually, heart, local_defaults,
    on_speaches, on_the_gpu, speech_defaults, unreachable, voice_choice, with, within,
};
use tokio::task::JoinError;
use vt_api::domain::audio::to_wav;
use vt_api::domain::speech::SpeechSettingsError;
use vt_api::ports::StorageError;
use vt_api::ports::speech::{ModelFiles, SpeechModelServer};
use vt_api::services::downloads;
use vt_api::services::speech::{SpeechDeps, SpeechService, SpeechServiceError};
use vt_contracts::learner::Source;
use vt_contracts::speech::{
    DownloadProgress, ModelState, SpeechEngineState, SpeechKind, SpeechMode, SpeechModel,
    SpeechModels, SpeechSettings, SttEngine, Voice, VoicePreview,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Where the service logs (Python's logger `vt_api.services.speech`).
const SPEECH_LOGS: &str = "vt_api::services::speech";

/// What the preview says (`PREVIEW_TEXT`).
const PREVIEW_TEXT: &str = "Hi! I'm your English tutor. Shall we practise together?";

/// What `last_error` says when Speaches does not see a finished download.
const NOT_SEEN_BY_SPEACHES: &str = "Downloaded, but Speaches does not see it: VT_SPEECH_MODELS_DIR \
                                    must be the folder Speaches reads (see docs/configuration.md)";

/// The refusal of a recognition model where Speaches' models cannot be managed.
const SPEACHES_UNMANAGEABLE: &str = "Models for speech recognition can be downloaded and \
                                     uninstalled only on Speaches, with VT_SPEECH_MODELS_DIR set \
                                     (see docs/configuration.md).";

/// The refusal of a GPU model where the GPU's models cannot be managed.
const GPU_UNMANAGEABLE: &str = "Models for whisper.cpp (GPU) can be downloaded and uninstalled \
                                only with VT_SPEECH_MODELS_DIR set (see docs/configuration.md).";

const ANOTHER_DOWNLOADS: &str = "Another model is downloading: wait for it, or cancel it first.";

/// The whisper.cpp catalog, in its order.
const GPU_KEYS: [&str; 6] = [
    "whispercpp-base-en",
    "whispercpp-small-en-q8",
    "whispercpp-medium-en-q5",
    "whispercpp-large-v3-turbo-q5",
    "whispercpp-large-v3-turbo-q8",
    "whispercpp-large-v3-turbo",
];

/// A local chat model, which the setup queue or Local models downloads through the same folder.
const GEMMA_MEDIUM: &str = "ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf";

const RECOGNITION: SpeechKind = SpeechKind::Recognition;
const VOICE: SpeechKind = SpeechKind::Voice;

/// A change to the settings, as a parametrised case makes it.
type Change = fn(&mut SpeechSettings);
/// A change to the service's arguments (Python's `build(**changes)`).
type DepsChange = fn(&mut SpeechDeps);

// ---------------------------------------------------------------- helpers

fn wav() -> Vec<u8> {
    b"wav".to_vec()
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

/// The row of `model_id` (Python's `_row`).
#[track_caller]
fn row<'a>(models: &'a SpeechModels, model_id: &str) -> &'a SpeechModel {
    models
        .models
        .iter()
        .find(|model| model.model_id == model_id)
        .unwrap_or_else(|| panic!("no row for {model_id}"))
}

async fn models(service: &SpeechService) -> SpeechModels {
    service.models().await.expect("the models")
}

/// The ids of the rows `keep` keeps, in order.
fn ids(models: &SpeechModels, keep: impl Fn(&SpeechModel) -> bool) -> Vec<String> {
    models
        .models
        .iter()
        .filter(|model| keep(model))
        .map(|model| model.model_id.clone())
        .collect()
}

/// Returns once `models()` shows no download: the service's download task, and what it does
/// once the files are complete, is over.
async fn settled(service: &SpeechService) {
    within("the end of the service's download", async {
        while models(service)
            .await
            .models
            .iter()
            .any(|model| model.state == ModelState::Downloading)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

/// Lets the running download end and waits until the service has acted on it (Python's
/// `files.finish()`).
async fn finish(fakes: &Fakes, service: &SpeechService) {
    fakes.files.finish().await;
    settled(service).await;
}

/// Whether a spawned call was cancelled.
fn cancelled<T>(ended: &Result<T, JoinError>) -> bool {
    ended.as_ref().is_err_and(JoinError::is_cancelled)
}

fn files_of(fakes: &Fakes) -> Arc<dyn ModelFiles> {
    Arc::clone(&fakes.files) as Arc<dyn ModelFiles>
}

/// What the code under test logs on this thread while it lives, `TRACE` included, as
/// `tracing-subscriber` writes it: one line per event, `LEVEL target: message`. A
/// current-thread runtime polls the service's spawned tasks on this thread too, so their events
/// are here as well.
struct ThreadLogs {
    buffer: Arc<Mutex<Vec<u8>>>,
    _default: tracing::subscriber::DefaultGuard,
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl ThreadLogs {
    fn start() -> Self {
        support::keep_callsites_interested();
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogWriter(Arc::clone(&writer)))
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_target(true)
            .finish();
        Self {
            buffer,
            _default: tracing::subscriber::set_default(subscriber),
        }
    }

    /// The messages of the events at `WARN` or above from `target`.
    fn warnings_from(&self, target: &str) -> Vec<String> {
        self.lines_from(target)
            .into_iter()
            .filter(|(level, _)| level == "WARN" || level == "ERROR")
            .map(|(_, message)| message)
            .collect()
    }

    /// The level and message of each event from `target`.
    fn lines_from(&self, target: &str) -> Vec<(String, String)> {
        let text =
            String::from_utf8_lossy(&self.buffer.lock().unwrap_or_else(PoisonError::into_inner))
                .into_owned();
        text.lines()
            .filter_map(|line| {
                let (level, rest) = line.trim_start().split_once(' ')?;
                let (from, message) = rest.split_once(": ")?;
                (from == target).then(|| (level.to_owned(), message.to_owned()))
            })
            .collect()
    }

    /// The levels of the events from `target` whose message holds `part`.
    fn levels_of(&self, target: &str, part: &str) -> Vec<String> {
        self.lines_from(target)
            .into_iter()
            .filter(|(_, message)| message.contains(part))
            .map(|(level, _)| level)
            .collect()
    }
}

// ---------------------------------------------------------------- models, downloads, uninstall

#[tokio::test]
async fn models_merge_catalog_installed_downloading_and_measured() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    service
        .download("whisper-tiny-en", false)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.stt.set_text("Hello");
    fakes.clock.set_readings(&[0.0, 1.0, 5.0, 8.0]); // 1000 ms, then 3000 ms
    for audio_s in [2.0, 4.0] {
        service
            .transcribe(wav(), audio_s, &on_speaches(WHISPER))
            .await
            .expect("transcribed");
    }

    let models = models(&service).await;

    assert_eq!(
        row(&models, TINY),
        &SpeechModel {
            key: "whisper-tiny-en".to_owned(),
            kind: RECOGNITION,
            engine: SttEngine::Openai,
            model_id: TINY.to_owned(),
            label: "Whisper tiny (English)".to_owned(),
            hint: "Fastest, least accurate".to_owned(),
            approx_mb: 78,
            english_only: true,
            state: ModelState::Downloading,
            download: Some(DownloadProgress {
                done_bytes: 50,
                total_bytes: Some(200),
            }),
            default: false,
            selected: false,
            from_configuration: false,
            ms_per_audio_s: None,
        }
    );
    assert_eq!(
        (row(&models, SMALL).state, &row(&models, SMALL).download),
        (ModelState::Installed, &None)
    );
    assert_eq!(
        row(&models, "Systran/faster-whisper-base.en").state,
        ModelState::Available
    );
    assert_eq!(row(&models, WHISPER).ms_per_audio_s, Some(666.7)); // 4000 ms / 6 s
    let selected: Vec<(SpeechKind, SttEngine, &str)> = models
        .models
        .iter()
        .filter(|model| model.selected)
        .map(|model| (model.kind, model.engine, model.model_id.as_str()))
        .collect();
    assert_eq!(
        selected,
        [
            (RECOGNITION, SttEngine::Openai, WHISPER),
            (RECOGNITION, SttEngine::Whispercpp, SMALL_Q8),
            (VOICE, SttEngine::Openai, KOKORO),
        ]
    );
    assert_eq!(
        ids(&models, |model| model.default),
        [WHISPER, SMALL_Q8, KOKORO]
    );
    assert_eq!(models.models.len(), 20);
    assert!(!models.models.iter().any(|model| model.from_configuration));
    assert_eq!(
        (models.recognition_manageable, models.voice_manageable),
        (true, true)
    );
    assert_eq!(models.last_error, None);
}

#[tokio::test]
async fn download_with_activate_selects_the_model_when_done() {
    let fakes = Fakes::new();
    let service = fakes.service();

    let started = service
        .download("whisper-small-en", true)
        .await
        .expect("started");

    assert_eq!(row(&started, SMALL).state, ModelState::Downloading);
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.pending),
        (WHISPER, vec![SMALL.to_owned()])
    );

    finish(&fakes, &service).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.source, view.pending),
        (SMALL, Source::Saved, Vec::new())
    );
    let models = models(&service).await;
    assert_eq!(
        (row(&models, SMALL).state, row(&models, SMALL).selected),
        (ModelState::Installed, true)
    );
}

/// Review Focus 1: the api downloaded into a folder Speaches does not read. Nothing can use those
/// files, so they go; failing to remove them does not hide why.
#[tokio::test]
async fn download_seen_by_speaches_is_required() {
    for delete_error in [None, Some(settings_error(500, "Permission denied"))] {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.files.set_shared(false);
        fakes.files.set_delete_error(delete_error.clone());
        service
            .download("whisper-small-en", true)
            .await
            .expect("started");

        finish(&fakes, &service).await;

        assert_eq!(
            fakes.calls.entries(),
            [format!("delete {SMALL}")],
            "{delete_error:?}"
        );
        let models = models(&service).await;
        assert_eq!(
            models.last_error.as_deref(),
            Some(NOT_SEEN_BY_SPEACHES),
            "{delete_error:?}"
        );
        assert_eq!(row(&models, SMALL).state, ModelState::Available);
        let view = service.view().await.expect("the view");
        assert_eq!(
            (view.stt_model.as_str(), view.source, view.pending),
            (WHISPER, Source::Environment, Vec::new()),
            "{delete_error:?}"
        );
    }
}

/// Review Focus 3. Kokoro int8 has the current voice (not first), Piper Alba does not.
#[tokio::test]
async fn switching_to_piper_picks_its_voice() {
    let fakes = Fakes::new();
    let service = fakes.service();

    service
        .download("kokoro-int8", true)
        .await
        .expect("started");
    finish(&fakes, &service).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.tts_model.as_str(), view.tts_voice.as_str()),
        (KOKORO_INT8, "af_heart")
    );

    service.download("piper-alba", true).await.expect("started");
    finish(&fakes, &service).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.tts_model.as_str(), view.tts_voice.as_str()),
        (ALBA, "alba")
    );
}

/// Review Focus 5: one download at a time, and clicking Download twice is fine.
#[tokio::test]
async fn second_download_conflicts_same_one_updates_intent() {
    let fakes = Fakes::new();
    let service = fakes.service();

    service
        .download("whisper-small-en", false)
        .await
        .expect("started");
    assert_eq!(
        service.view().await.expect("the view").pending,
        Vec::<String>::new()
    );

    service
        .download("whisper-small-en", true)
        .await
        .expect("the intent");
    assert_eq!(service.view().await.expect("the view").pending, [SMALL]);

    for other in ["whisper-tiny-en", "piper-alba"] {
        let refused = refusal(service.download(other, false).await);
        assert_eq!(
            refused,
            settings_error(
                409,
                "Whisper small (English) is downloading: wait for it, or cancel it first."
            ),
            "{other}"
        );
    }
    assert_eq!(
        row(&models(&service).await, SMALL).state,
        ModelState::Downloading
    );
}

/// Two requests that both found no download running.
#[tokio::test]
async fn two_downloads_at_once_start_only_one() {
    let fakes = Fakes::new();
    let service = fakes.service();

    let (small, tiny) = tokio::join!(
        service.download("whisper-small-en", false),
        service.download("whisper-tiny-en", false),
    );

    small.expect("the first started");
    assert_eq!(refusal(tiny).status, 409);
    fakes.files.started().await;
    let models = models(&service).await;
    assert_eq!(
        ids(&models, |model| model.state == ModelState::Downloading),
        [SMALL]
    );
}

/// The check and the start of the download have no await between them: on two threads too,
/// two requests never both start one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_downloads_on_two_threads_start_only_one() {
    for round in 0..20 {
        let fakes = Fakes::new();
        let service = fakes.service();
        let requests: Vec<_> = ["whisper-small-en", "whisper-tiny-en"]
            .into_iter()
            .map(|key| {
                let service = Arc::clone(&service);
                tokio::spawn(async move { service.download(key, false).await })
            })
            .collect();

        let mut started = 0;
        for request in requests {
            match request.await.expect("no panic") {
                Ok(_) => started += 1,
                refused => assert_eq!(refusal(refused).status, 409, "round {round}"),
            }
        }

        assert_eq!(started, 1, "round {round}");
        fakes.files.started().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(fakes.files.downloads().len(), 1, "round {round}");
        let models = models(&service).await;
        assert_eq!(
            ids(&models, |model| model.state == ModelState::Downloading).len(),
            1,
            "round {round}"
        );
    }
}

#[tokio::test]
async fn cancelling_twice_waits_for_the_one_cancel() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;

    let (first, second) = tokio::join!(
        service.cancel_download("whisper-small-en"),
        service.cancel_download("whisper-small-en"),
    );

    first.expect("cancelled");
    second.expect("cancelled");
    // The download ended without its files (Python: `task.cancelled()`), before the cancels
    // returned.
    assert_eq!(fakes.files.running(), None);
    assert_eq!(
        (fakes.files.downloads(), fakes.files.ended.get()),
        (vec![SMALL.to_owned()], 1)
    );
    assert!(!fakes.installed.contains(SMALL));
    assert_eq!(
        service.view().await.expect("the view").pending,
        Vec::<String>::new()
    );
}

/// Each cancel returns once the download's files are cleaned up, however the service stops it:
/// through `ModelFiles::cancel`, whose cleanup takes its time here, or by dropping the download,
/// whose cleanup is immediate. A second cancel waits for the same end and never cuts a cleanup
/// short (Python checks `task.cancelling()` before it cancels again).
#[tokio::test]
async fn two_cancels_wait_for_the_downloads_cleanup() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.files.hold_cleanup();
    let cancel = || {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.cancel_download("whisper-small-en").await })
    };

    let first = cancel();
    eventually("the download stopping", || {
        fakes.files.cleanups.get() == 1 || fakes.files.running().is_none()
    })
    .await;
    let second = cancel();
    tokio::time::sleep(Duration::from_millis(30)).await;
    if fakes.files.cleanups.get() == 1 {
        assert!(
            !first.is_finished(),
            "the first cancel waits for the cleanup"
        );
        assert!(
            !second.is_finished(),
            "the second cancel waits for the cleanup"
        );
    }
    fakes.files.end_cleanup();

    within("the first cancel", first)
        .await
        .expect("no panic")
        .expect("cancelled");
    within("the second cancel", second)
        .await
        .expect("no panic")
        .expect("cancelled");
    assert_eq!(
        fakes.files.cleaned.get(),
        fakes.files.cleanups.get(),
        "a cleanup was cut short"
    );
    assert_eq!(fakes.files.running(), None);
    assert_eq!(fakes.files.ended.get(), 1);
    let models = models(&service).await;
    assert_eq!(
        (row(&models, SMALL).state, models.last_error),
        (ModelState::Available, None)
    );
    assert_eq!(
        service.view().await.expect("the view").pending,
        Vec::<String>::new()
    );
}

/// Review Focus 5.
#[tokio::test]
async fn uninstall_refuses_default_selected_and_downloading() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    service
        .save(with(&speech_defaults(), |s| s.stt_model = SMALL.to_owned()))
        .await
        .expect("saved");
    service
        .download("whisper-tiny-en", false)
        .await
        .expect("started");

    for (key, message) in [
        (
            "distil-whisper-small-en",
            "Distil-Whisper small (English) is the default and stays installed.",
        ),
        ("kokoro", "Kokoro is the default and stays installed."),
        (
            "whisper-small-en",
            "Whisper small (English) is in use: choose another model first.",
        ),
        (
            "whisper-tiny-en",
            "Whisper tiny (English) is downloading: cancel the download first.",
        ),
    ] {
        let refused = refusal(service.uninstall(key).await);
        assert_eq!(refused, settings_error(409, message), "{key}");
    }
    assert_eq!(fakes.calls.entries(), Vec::<String>::new());
}

#[tokio::test]
async fn uninstall_unloads_then_deletes() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);

    service
        .uninstall("whisper-small-en")
        .await
        .expect("uninstalled");

    assert_eq!(
        fakes.calls.entries(),
        [format!("unload {SMALL}"), format!("delete {SMALL}")]
    );
}

/// Not fatal: the files still go, and Python logs a warning.
#[tokio::test]
async fn uninstall_deletes_even_when_unloading_fails() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.recognition.set_unload_error(Some(unreachable()));
    let logs = ThreadLogs::start();

    service
        .uninstall("whisper-small-en")
        .await
        .expect("uninstalled");

    assert_eq!(
        fakes.calls.entries(),
        [format!("unload {SMALL}"), format!("delete {SMALL}")]
    );
    let warnings = logs.warnings_from(SPEECH_LOGS);
    let message = unreachable().provider_error().message;
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains(SMALL) && warning.contains(&message)),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn unknown_models_are_404() {
    let fakes = Fakes::new();
    let service = fakes.service();
    let unknown = settings_error(404, "There is no speech model 'whisper-huge'.");

    assert_eq!(
        refusal(service.download("whisper-huge", true).await),
        unknown
    );
    assert_eq!(refusal(service.uninstall("whisper-huge").await), unknown);
    assert_eq!(
        refusal(service.cancel_download("whisper-huge").await),
        unknown
    );
    // The key as Python's `repr` writes it.
    assert_eq!(
        refusal(service.download("it's", true).await),
        settings_error(404, "There is no speech model \"it's\".")
    );
    assert_eq!(fakes.files.downloads(), Vec::<String>::new());
}

#[tokio::test]
async fn choosing_another_model_drops_the_pending_activation() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(TINY);
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");

    service
        .save(with(&speech_defaults(), |s| s.tts_speed = 1.2))
        .await
        .expect("saved");
    assert_eq!(service.view().await.expect("the view").pending, [SMALL]); // the model did not change

    service
        .save(with(&speech_defaults(), |s| s.stt_model = TINY.to_owned()))
        .await
        .expect("saved");
    assert_eq!(
        service.view().await.expect("the view").pending,
        Vec::<String>::new()
    );

    finish(&fakes, &service).await;

    assert_eq!(service.view().await.expect("the view").stt_model, TINY); // the latest choice wins
    assert_eq!(
        row(&models(&service).await, SMALL).state,
        ModelState::Installed
    );
}

/// The learner saves while the activation asks Speaches for the new model's voices.
#[tokio::test]
async fn a_save_while_a_download_activates_is_kept() {
    let cases: [(Change, (&str, &str, f64)); 2] = [
        // The activation still applies, on top.
        (|s| s.tts_speed = 1.2, (ALBA, "alba", 1.2)),
        // The latest choice.
        (
            |s| s.tts_model = KOKORO_INT8.to_owned(),
            (KOKORO_INT8, "af_heart", 0.95),
        ),
    ];
    for (change, (model, voice, speed)) in cases {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.installed.add(KOKORO_INT8);
        fakes.voice_server.hold_voices(ALBA);
        service.download("piper-alba", true).await.expect("started");
        fakes.files.started().await;
        fakes.files.release();
        within(
            "the activation asking for the voices",
            fakes.voice_server.held_asked.passed(),
        )
        .await;

        service
            .save(with(&speech_defaults(), change))
            .await
            .expect("saved");
        fakes.voice_server.answer_held.open();
        settled(&service).await;

        let view = service.view().await.expect("the view");
        assert_eq!(
            (view.tts_model.as_str(), view.tts_voice.as_str()),
            (model, voice)
        );
        assert!((view.tts_speed - speed).abs() < f64::EPSILON, "{model}");
    }
}

#[tokio::test]
async fn cancel_drops_the_intent() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;

    service
        .cancel_download("whisper-small-en")
        .await
        .expect("cancelled");

    assert_eq!(fakes.files.running(), None); // the download ended, without its files
    assert!(!fakes.installed.contains(SMALL));
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.pending),
        (WHISPER, Vec::new())
    );
    let models = models(&service).await;
    assert_eq!(
        (row(&models, SMALL).state, models.last_error),
        (ModelState::Available, None)
    );

    service
        .cancel_download("whisper-small-en")
        .await
        .expect("nothing to cancel");
    service
        .download("whisper-tiny-en", false)
        .await
        .expect("the next one may start");
}

/// A stale tab cancels a download that has since ended and been replaced by another.
#[tokio::test]
async fn cancelling_another_model_conflicts() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;

    assert_eq!(
        refusal(service.cancel_download("whisper-tiny-en").await),
        settings_error(
            409,
            "Whisper small (English) is downloading, not Whisper tiny (English)."
        )
    );
    assert_eq!(
        refusal(service.cancel_download("whisper-huge").await).status,
        404
    );

    assert_eq!(fakes.files.running().as_deref(), Some(SMALL));
    assert_eq!(service.view().await.expect("the view").pending, [SMALL]);
}

/// Python builds this service without the GPU adapter.
#[tokio::test]
async fn not_manageable_without_files_or_speaches() {
    for missing in ["files", "speaches"] {
        let fakes = Fakes::new();
        fakes.installed.add(SMALL);
        fakes.recognition.set_speaches(missing != "speaches");
        fakes.voice_server.set_speaches(missing != "speaches");
        let service = fakes.build(|deps| {
            deps.gpu_stt = None;
            if missing == "files" {
                deps.files = None;
            }
        });

        let models = models(&service).await;

        assert_eq!(
            (models.recognition_manageable, models.voice_manageable),
            (false, false),
            "{missing}"
        );
        assert_eq!(
            row(&models, SMALL).state,
            ModelState::Installed,
            "{missing}"
        );
        assert_eq!(
            refusal(service.download("whisper-tiny-en", true).await),
            settings_error(409, SPEACHES_UNMANAGEABLE),
            "{missing}"
        );
        assert_eq!(
            refusal(service.uninstall("whisper-small-en").await),
            settings_error(409, SPEACHES_UNMANAGEABLE),
            "{missing}"
        );
        assert_eq!(fakes.files.downloads(), Vec::<String>::new(), "{missing}");
        assert_eq!(fakes.calls.entries(), Vec::<String>::new(), "{missing}");
    }
}

#[tokio::test]
async fn preview_is_a_wav_of_the_sample() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.tts.set_chunks(vec![
        Ok(Bytes::from_static(b"\x01\x00")),
        Ok(Bytes::from_static(b"\x02\x00")),
    ]);

    let audio = service
        .preview(&VoicePreview {
            model: ALBA.to_owned(),
            voice: "alba".to_owned(),
            speed: 0.8,
        })
        .await
        .expect("the preview");

    assert_eq!(&audio[..4], b"RIFF");
    assert_eq!(audio[24..28], 24_000_u32.to_le_bytes()); // the frame rate
    assert_eq!(audio, to_wav(b"\x01\x00\x02\x00", 24_000));
    assert_eq!(
        fakes.tts.asked(),
        [(
            PREVIEW_TEXT.to_owned(),
            voice_choice(ALBA, "alba", 0.8, Some(24_000))
        )]
    );
}

/// The chunks are joined before the WAV is made, as Python's `b"".join` does: a chunk that ends
/// mid-sample is not a frame on its own.
#[tokio::test]
async fn preview_joins_the_chunks_into_one_wav() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.tts.set_chunks(vec![
        Ok(Bytes::from_static(b"\x01")),
        Ok(Bytes::from_static(b"\x00\x02")),
        Ok(Bytes::from_static(b"\x00\x03")),
    ]);

    let audio = service
        .preview(&VoicePreview {
            model: KOKORO.to_owned(),
            voice: "af_heart".to_owned(),
            speed: 1.0,
        })
        .await
        .expect("the preview");

    assert_eq!(audio, to_wav(b"\x01\x00\x02\x00\x03", 24_000));
}

#[tokio::test]
async fn a_failed_download_is_reported_and_drops_the_intent() {
    let errors = [
        settings_error(507, "Not enough disk space."),
        // Python's `OSError` reaches the service as the adapter's 502 in Rust.
        settings_error(
            502,
            "Downloading Systran/faster-whisper-small.en failed: Read-only file system",
        ),
    ];
    for error in errors {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.files.set_error(Some(error.clone()));
        let logs = ThreadLogs::start();
        service
            .download("whisper-small-en", true)
            .await
            .expect("started");

        finish(&fakes, &service).await;

        let models = models(&service).await;
        assert_eq!(
            (models.last_error.as_deref(), row(&models, SMALL).state),
            (Some(error.message.as_str()), ModelState::Available)
        );
        let view = service.view().await.expect("the view");
        assert_eq!(
            (view.stt_model.as_str(), view.pending),
            (WHISPER, Vec::new())
        );
        let warnings = logs.warnings_from(SPEECH_LOGS);
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains(SMALL) && warning.contains(&error.message)),
            "{warnings:?}"
        );
        // Python's `logger.warning`: a refusal is no crash.
        assert_eq!(logs.levels_of(SPEECH_LOGS, &error.message), ["WARN"]);

        service
            .download("whisper-small-en", false)
            .await
            .expect("started again");
        assert_eq!(models_last_error(&service).await, None); // until the next one starts
    }
}

async fn models_last_error(service: &SpeechService) -> Option<String> {
    models(service).await.last_error
}

/// Python's `_run` asks Speaches whether it sees the finished download: a Speaches that stops
/// answering then is the download's failure, and the model is neither removed nor chosen.
#[tokio::test]
async fn a_speaches_that_stops_answering_after_a_download_is_reported() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.recognition.set_error(Some(unreachable()));

    finish(&fakes, &service).await;

    let message = unreachable().provider_error().message;
    assert_eq!(models_last_error(&service).await, Some(message));
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.pending),
        (WHISPER, Vec::new())
    );
    assert!(fakes.installed.contains(SMALL));
    assert_eq!(fakes.calls.entries(), Vec::<String>::new());
    assert_eq!(fakes.models_changed.started.get(), 0);
}

/// Python's `_run` reports any other failure as `Downloading <id> failed: <error>`, here the
/// store's, as the activation reads the settings, and logs it as an error
/// (`logger.exception`).
#[tokio::test]
async fn a_store_that_fails_as_a_download_ends_is_reported() {
    let fakes = Fakes::new();
    let service = fakes.service();
    let logs = ThreadLogs::start();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.repository.fail_loads(true);
    let loads = fakes.repository.journal().len();
    fakes.files.release();
    eventually("the activation reading the settings", || {
        fakes.repository.journal().len() > loads
    })
    .await;
    fakes.repository.fail_loads(false);
    settled(&service).await;

    let last_error = models_last_error(&service).await.expect("an error");

    assert!(
        last_error.starts_with("Downloading Systran/faster-whisper-small.en failed: "),
        "{last_error}"
    );
    assert_eq!(service.view().await.expect("the view").stt_model, WHISPER);
    assert_eq!(fakes.repository.saved(), None);
    assert_eq!(
        logs.levels_of(
            SPEECH_LOGS,
            "Downloading Systran/faster-whisper-small.en failed"
        ),
        ["ERROR"]
    );
}

#[tokio::test]
async fn models_survive_a_server_that_does_not_answer() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.recognition.set_error(Some(unreachable()));

    let models = models(&service).await;

    let states: BTreeSet<ModelState> = models
        .models
        .iter()
        .filter(|model| model.kind == RECOGNITION && model.engine == SttEngine::Openai)
        .map(|model| model.state)
        .collect();
    assert_eq!(states, BTreeSet::from([ModelState::Available]));
    assert_eq!(
        (
            row(&models, WHISPER).default,
            row(&models, WHISPER).selected
        ),
        (true, true)
    );
    assert_eq!(
        (models.recognition_manageable, models.voice_manageable),
        (false, true)
    );
    assert_eq!(
        models.engines[0],
        SpeechEngineState {
            engine: SttEngine::Openai,
            running: false,
            manageable: false,
        }
    );
    assert_eq!(
        refusal(service.download("whisper-small-en", true).await),
        settings_error(409, SPEACHES_UNMANAGEABLE)
    );
}

/// The UI polls the models every second while a download runs; a registry that fails once is
/// asked again, so the kinds become manageable when it answers. Python's own test filters the
/// recognition rows by kind alone, which takes in the GPU's rows too: those are installed when
/// their files are, whatever Speaches says, so here the Speaches rows alone are checked.
#[tokio::test]
async fn models_ask_the_speaches_registry_once_it_answers() {
    let speaches = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": WHISPER}, {"id": KOKORO}]
        })))
        .mount(&speaches)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/registry"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&speaches)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/registry"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
        .with_priority(2)
        .mount(&speaches)
        .await;
    let server = || {
        let base = url::Url::parse(&format!("{}/v1", speaches.uri())).expect("a URL");
        Arc::new(vt_api::adapters::speaches::SpeachesServer::new(
            vt_api::adapters::http_client::client(false),
            base,
        )) as Arc<dyn SpeechModelServer>
    };
    let fakes = Fakes::new();
    let service = fakes.build(|deps| {
        deps.recognition_server = server();
        deps.voice_server = server();
        deps.gpu_stt = None;
    });

    let mut manageable = Vec::new();
    for _ in 0..3 {
        let models = models(&service).await;
        manageable.push((models.recognition_manageable, models.voice_manageable));
    }

    assert_eq!(manageable, [(false, false), (true, true), (true, true)]);
    let registry = speaches
        .received_requests()
        .await
        .expect("the requests")
        .into_iter()
        .filter(|request| request.url.path() == "/v1/registry")
        .count();
    assert_eq!(registry, 4); // one failed and one good answer per kind's server
}

#[tokio::test]
async fn downloading_an_installed_model_just_selects_it() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(ALBA);
    fakes.installed.add(TINY);

    service
        .download("piper-alba", false)
        .await
        .expect("nothing to do");
    assert_eq!(service.view().await.expect("the view").tts_model, KOKORO);

    service.download("piper-alba", true).await.expect("chosen");
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.tts_model.as_str(), view.tts_voice.as_str()),
        (ALBA, "alba")
    );
    assert_eq!(fakes.files.downloads(), Vec::<String>::new()); // nothing was downloaded

    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    service
        .download("whisper-tiny-en", true)
        .await
        .expect("installed: chosen, not a 409");
    let view = service.view().await.expect("the view");
    assert_eq!((view.stt_model.as_str(), view.pending), (TINY, Vec::new()));
}

#[tokio::test]
async fn preview_reports_a_voice_server_that_fails() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.tts.set_chunks(vec![
        Ok(Bytes::from_static(b"\x01\x00")),
        Err(unreachable()),
    ]);

    let refused = refusal(
        service
            .preview(&VoicePreview {
                model: KOKORO.to_owned(),
                voice: "af_heart".to_owned(),
                speed: 1.0,
            })
            .await,
    );

    assert_eq!(
        refused,
        settings_error(502, &unreachable().provider_error().message)
    );
}

/// Python's `test_aclose_cancels_a_running_download`.
#[tokio::test]
async fn close_cancels_a_running_download() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;

    service.close().await;

    assert_eq!(fakes.files.running(), None);
    assert_eq!(fakes.files.ended.get(), 1);
    assert!(!fakes.installed.contains(SMALL));
}

/// Task 11: the app closing cuts a Settings → Voice download without `files.cancel()`, so the
/// models folder keeps the partial its resume continues at the next launch, as Python's `aclose`
/// only cancelled the task (`HfModelFiles` with `resume` keeps a dropped download's partial:
/// `model_files`' `a_dropped_download_keeps_its_partial_with_resume`). The closed download
/// chooses nothing. The learner's Cancel still goes through `files.cancel()`, which removes even
/// a resumable partial (`cancel_removes_partials_even_with_resume`).
#[tokio::test]
async fn closing_keeps_a_settings_download_partial() {
    let fakes = Fakes::new();
    let service = fakes.local();
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    fakes.files.started().await;

    within("close", service.close()).await;

    assert_eq!(fakes.files.running(), None, "the download still runs");
    assert_eq!(fakes.files.ended.get(), 1);
    assert_eq!(
        (fakes.files.cancels.get(), fakes.files.cleanups.get()),
        (0, 0),
        "closing removed the partial through files.cancel()"
    );
    assert!(!fakes.installed.contains(BASE_Q8));
    assert_eq!(fakes.repository.saved(), None, "the closed download chose");

    let fakes = Fakes::new();
    let service = fakes.local();
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    fakes.files.started().await;

    within("cancel", service.cancel_download(LOCAL_BASE_Q8_KEY))
        .await
        .expect("cancelled");

    assert_eq!(fakes.files.running(), None, "the download still runs");
    assert_eq!(
        (
            fakes.files.cancels.get(),
            fakes.files.cleanups.get(),
            fakes.files.cleaned.get()
        ),
        (1, 1, 1),
        "the learner's cancel kept the partial"
    );
    assert!(!fakes.installed.contains(BASE_Q8));
}

// ---------------------------------------------------------------- Task 11 audit: close and cancel

/// A Settings → Voice download in local mode, inside the models folder.
async fn a_local_download(fakes: &Fakes) -> Arc<SpeechService> {
    let service = fakes.local();
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    fakes.files.started().await;
    service
}

fn closing(service: &Arc<SpeechService>) -> tokio::task::JoinHandle<()> {
    let service = Arc::clone(service);
    tokio::spawn(async move { service.close().await })
}

fn cancelling(
    service: &Arc<SpeechService>,
) -> tokio::task::JoinHandle<Result<(), SpeechServiceError>> {
    let service = Arc::clone(service);
    tokio::spawn(async move { service.cancel_download(LOCAL_BASE_Q8_KEY).await })
}

/// `(cancels, cleanups, cleaned)` of the models folder.
fn removals(fakes: &Fakes) -> (usize, usize, usize) {
    (
        fakes.files.cancels.get(),
        fakes.files.cleanups.get(),
        fakes.files.cleaned.get(),
    )
}

/// The learner's Cancel arriving while the api closes (the close has stopped the download, which
/// has not ended yet) waits for that end and removes nothing: the close came first, and the
/// partial stays for the next launch. Both run in one step of this task, so the stopped download
/// cannot end between them.
#[tokio::test]
async fn a_cancel_during_a_close_keeps_the_partial() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;

    let ((), cancelled) = within(
        "the close and the cancel",
        futures::future::join(service.close(), service.cancel_download(LOCAL_BASE_Q8_KEY)),
    )
    .await;
    cancelled.expect("cancelled");

    assert_eq!(
        removals(&fakes),
        (0, 0, 0),
        "the cancel removed the partial"
    );
    assert_eq!((fakes.files.running(), fakes.files.ended.get()), (None, 1));
    assert_eq!(fakes.repository.saved(), None, "the closed download chose");
}

/// The api closing while the learner's Cancel removes the download's files waits for that
/// removal, and never cuts it short.
#[tokio::test]
async fn a_close_during_a_cancel_waits_for_its_cleanup() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;
    fakes.files.hold_cleanup();

    let cancelled = cancelling(&service);
    eventually("the cancel's cleanup", || fakes.files.cleanups.get() == 1).await;
    let closed = closing(&service);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !closed.is_finished(),
        "the close did not wait for the cleanup"
    );
    assert!(
        !cancelled.is_finished(),
        "the cancel did not wait for its cleanup"
    );
    fakes.files.end_cleanup();

    within("the cancel", cancelled)
        .await
        .expect("no panic")
        .expect("cancelled");
    within("the close", closed).await.expect("no panic");
    assert_eq!(removals(&fakes), (1, 1, 1));
    assert_eq!(fakes.files.running(), None);
}

/// A close, then two Cancels, at once: the close stops the download, the Cancels wait for that,
/// and nothing removes the partial.
#[tokio::test]
async fn a_close_then_two_cancels_stop_the_download_once() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;
    // A cleanup would wait: none may begin.
    fakes.files.hold_cleanup();

    let closed = closing(&service);
    let first = cancelling(&service);
    let second = cancelling(&service);

    within("the close", closed).await.expect("no panic");
    for (name, cancel) in [("first", first), ("second", second)] {
        within(name, cancel)
            .await
            .expect("no panic")
            .expect("cancelled");
    }
    assert_eq!(removals(&fakes), (0, 0, 0), "a cancel removed the partial");
    assert_eq!((fakes.files.running(), fakes.files.ended.get()), (None, 1));
}

/// A Cancel, a close and a Cancel, at once, while the cancelled download cleans up: all three
/// wait for the one end, and the cleanup runs to its end.
#[tokio::test]
async fn a_cancel_a_close_and_a_cancel_wait_for_the_one_cleanup() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;
    fakes.files.hold_cleanup();

    let first = cancelling(&service);
    let closed = closing(&service);
    let second = cancelling(&service);
    eventually("the cancel's cleanup", || fakes.files.cleanups.get() == 1).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !first.is_finished() && !closed.is_finished() && !second.is_finished(),
        "one of them did not wait for the cleanup"
    );
    fakes.files.end_cleanup();

    for (name, cancel) in [("first", first), ("second", second)] {
        within(name, cancel)
            .await
            .expect("no panic")
            .expect("cancelled");
    }
    within("the close", closed).await.expect("no panic");
    assert_eq!(fakes.files.cleaned.get(), fakes.files.cleanups.get());
    assert_eq!(fakes.files.cleanups.get(), 1);
    assert_eq!((fakes.files.running(), fakes.files.ended.get()), (None, 1));
}

/// Two closes at once: both wait for the one end, and nothing removes the partial.
#[tokio::test]
async fn two_closes_at_once_stop_the_download_once() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;

    let (first, second) = (closing(&service), closing(&service));

    within("the first close", first).await.expect("no panic");
    within("the second close", second).await.expect("no panic");
    assert_eq!(removals(&fakes), (0, 0, 0));
    assert_eq!((fakes.files.running(), fakes.files.ended.get()), (None, 1));
}

/// A close in the same step as the download's start, before its task first runs: the task never
/// runs, the models folder is never asked, and nothing is left downloading.
#[tokio::test]
async fn a_close_before_the_download_first_runs_stops_it() {
    let fakes = Fakes::new();
    let service = fakes.local();

    let (downloaded, ()) =
        futures::future::join(service.download(LOCAL_BASE_Q8_KEY, true), service.close()).await;
    downloaded.expect("started");

    assert_eq!(
        fakes.files.arrived.get(),
        0,
        "the download reached the models folder before the close"
    );
    assert_eq!(removals(&fakes), (0, 0, 0));
    let models = models(&service).await;
    assert_eq!(row(&models, BASE_Q8).state, ModelState::Available);
    assert_eq!(fakes.repository.saved(), None, "the closed download chose");
}

/// A close while the download waits for the models folder to take it on: it stops there, and
/// never starts afterwards.
#[tokio::test]
async fn a_close_before_the_folder_takes_the_download_stops_it() {
    let fakes = Fakes::new();
    let service = fakes.local();
    fakes.files.hold_start();
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    eventually("the download at the folder", || {
        fakes.files.arrived.get() == 1
    })
    .await;

    within("the close", service.close()).await;
    fakes.files.let_start();
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert_eq!(fakes.files.downloads(), Vec::<String>::new(), "it started");
    assert_eq!(removals(&fakes), (0, 0, 0));
    let models = models(&service).await;
    assert_eq!(row(&models, BASE_Q8).state, ModelState::Available);
    assert_eq!(fakes.repository.saved(), None, "the closed download chose");
}

/// A close after the download ended (installed, chosen) returns at once and changes nothing.
#[tokio::test]
async fn a_close_after_the_download_ended_changes_nothing() {
    let fakes = Fakes::new();
    let service = a_local_download(&fakes).await;
    fakes.files.finish().await;
    eventually("the model chosen", || {
        fakes
            .repository
            .saved()
            .is_some_and(|saved| saved.stt_gpu_model == BASE_Q8)
    })
    .await;

    within("the close", service.close()).await;

    assert_eq!(removals(&fakes), (0, 0, 0));
    let models = models(&service).await;
    assert_eq!(
        (row(&models, BASE_Q8).state, row(&models, BASE_Q8).selected),
        (ModelState::Installed, true)
    );
}

/// A close while the engines hear of a finished download returns, and the engines still hear
/// it out (`asyncio.shield`), as with a cancel
/// (`a_cancel_while_the_engines_hear_of_a_download_returns_and_they_still_hear`).
#[tokio::test]
async fn a_close_while_the_engines_hear_of_a_download_returns_and_they_still_hear() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.models_changed.hold();
    service
        .download(LOCAL_BASE_Q8_KEY, false)
        .await
        .expect("started");
    fakes.files.finish().await;
    fakes
        .models_changed
        .started
        .reached(1, "models_changed's start")
        .await;

    within("the close, while the engines restart", service.close()).await;
    fakes.models_changed.release();

    fakes
        .models_changed
        .finished
        .reached(1, "models_changed's end")
        .await;
    assert_eq!(removals(&fakes), (0, 0, 0));
    assert_eq!(
        row(&models(&service).await, BASE_Q8).state,
        ModelState::Installed
    );
}

/// `close` returns once the download's files are cleaned up (see
/// `two_cancels_wait_for_the_downloads_cleanup`), and with no download at once.
#[tokio::test]
async fn close_waits_for_the_downloads_cleanup() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service.close().await; // nothing runs
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.files.hold_cleanup();

    let closing = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.close().await }
    });
    eventually("the download stopping", || {
        fakes.files.cleanups.get() == 1 || fakes.files.running().is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    if fakes.files.cleanups.get() == 1 {
        assert!(!closing.is_finished(), "close waits for the cleanup");
    }
    fakes.files.end_cleanup();

    within("close", closing).await.expect("no panic");
    assert_eq!(fakes.files.cleaned.get(), fakes.files.cleanups.get());
    assert_eq!(fakes.files.running(), None);
}

/// Python builds this service without the GPU adapter.
#[tokio::test]
async fn a_configured_default_outside_the_list_is_shown() {
    let custom = "acme/whisper-custom.en";
    let fakes = Fakes::new();
    fakes.installed.add(custom);
    let service = fakes.build(|deps| {
        deps.gpu_stt = None;
        deps.defaults = with(&speech_defaults(), |s| s.stt_model = custom.to_owned());
    });

    let models = models(&service).await;

    let custom_row = row(&models, custom);
    assert_eq!(
        (
            custom_row.key.as_str(),
            custom_row.state,
            custom_row.from_configuration
        ),
        ("configured-whisper-custom-en", ModelState::Installed, true)
    );
    assert_eq!((custom_row.default, custom_row.selected), (true, true));
    assert_eq!(
        refusal(service.uninstall(&custom_row.key).await),
        settings_error(409, "whisper-custom.en is the default and stays installed.")
    );
}

// ---------------------------------------------------------------- engines and GPU models

#[tokio::test]
async fn models_list_the_gpu_models_and_the_engines() {
    for up in [true, false] {
        let fakes = Fakes::new();
        let service = fakes.service();
        fakes.installed.add(SMALL_Q8);
        fakes.installed.add(TURBO_Q5);
        service
            .save(with(&speech_defaults(), |s| {
                s.stt_gpu_model = TURBO_Q5.to_owned();
            }))
            .await
            .expect("saved");
        fakes.gpu.set_up(up);

        let models = models(&service).await;

        let gpu_rows: Vec<&SpeechModel> = models
            .models
            .iter()
            .filter(|model| model.engine == SttEngine::Whispercpp)
            .collect();
        let keys: Vec<&str> = gpu_rows.iter().map(|model| model.key.as_str()).collect();
        assert_eq!(keys, GPU_KEYS, "up: {up}");
        assert!(gpu_rows.iter().all(|model| model.kind == RECOGNITION));
        let gpu_ids = |keep: fn(&SpeechModel) -> bool| -> Vec<&str> {
            gpu_rows
                .iter()
                .filter(|model| keep(model))
                .map(|model| model.model_id.as_str())
                .collect()
        };
        assert_eq!(
            gpu_ids(|model| model.state == ModelState::Installed),
            [SMALL_Q8, TURBO_Q5]
        );
        assert_eq!(gpu_ids(|model| model.selected), [TURBO_Q5]);
        assert_eq!(gpu_ids(|model| model.default), [SMALL_Q8]);
        assert_eq!(
            row(&models, TURBO_Q5),
            &SpeechModel {
                key: GPU_KEYS[3].to_owned(),
                kind: RECOGNITION,
                engine: SttEngine::Whispercpp,
                model_id: TURBO_Q5.to_owned(),
                label: "Whisper large v3 turbo (5-bit)".to_owned(),
                hint: "The accurate choice (multilingual)".to_owned(),
                approx_mb: 574,
                english_only: false,
                state: ModelState::Installed,
                download: None,
                default: false,
                selected: true,
                from_configuration: false,
                ms_per_audio_s: None,
            }
        );
        let other_engines: BTreeSet<SttEngine> = models
            .models
            .iter()
            .filter(|model| !GPU_KEYS.contains(&model.key.as_str()))
            .map(|model| model.engine)
            .collect();
        assert_eq!(other_engines, BTreeSet::from([SttEngine::Openai]));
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
                    running: up,
                    manageable: true,
                },
            ],
            "up: {up}"
        );
    }
}

/// Without the models folder the api cannot find the GPU files, so nothing on it counts as
/// installed. Either way the engine is not usable (only tests leave the GPU server out).
#[tokio::test]
async fn the_gpu_engine_needs_the_models_folder_and_its_server() {
    let cases: [(&str, DepsChange, ModelState); 2] = [
        ("files", |deps| deps.files = None, ModelState::Available),
        ("gpu_stt", |deps| deps.gpu_stt = None, ModelState::Installed),
    ];
    for (missing, change, state) in cases {
        let fakes = Fakes::new();
        fakes.installed.add(TURBO_Q5);
        let service = fakes.build(change);

        let models = models(&service).await;

        assert_eq!(
            models.engines[1],
            SpeechEngineState {
                engine: SttEngine::Whispercpp,
                running: false,
                manageable: false,
            },
            "{missing}"
        );
        assert_eq!(row(&models, TURBO_Q5).state, state, "{missing}");
    }
}

#[tokio::test]
async fn choosing_an_installed_gpu_model_keeps_the_speaches_one() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(MEDIUM_Q5);

    service
        .download("whispercpp-medium-en-q5", true)
        .await
        .expect("chosen");

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_gpu_model.as_str(), view.stt_model.as_str()),
        (MEDIUM_Q5, WHISPER)
    );
}

/// The GPU server never lists its models, so no Speaches check applies to them.
#[tokio::test]
async fn download_a_gpu_model_and_use_it() {
    let fakes = Fakes::new();
    let service = fakes.service();

    let started = service
        .download("whispercpp-medium-en-q5", true)
        .await
        .expect("started");

    assert_eq!(row(&started, MEDIUM_Q5).state, ModelState::Downloading);
    assert_eq!(service.view().await.expect("the view").pending, [MEDIUM_Q5]);
    finish(&fakes, &service).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (
            view.stt_gpu_model.as_str(),
            view.stt_model.as_str(),
            view.pending
        ),
        (MEDIUM_Q5, WHISPER, Vec::new())
    );
    assert_eq!(models_last_error(&service).await, None);
    assert!(fakes.installed.contains(MEDIUM_Q5));
}

#[tokio::test]
async fn gpu_download_without_activate_leaves_the_choice() {
    let fakes = Fakes::new();
    let service = fakes.service();

    service
        .download("whispercpp-medium-en-q5", false)
        .await
        .expect("started");
    finish(&fakes, &service).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_gpu_model.as_str(), view.stt_model.as_str()),
        (SMALL_Q8, WHISPER)
    );
    assert_eq!(
        row(&models(&service).await, MEDIUM_Q5).state,
        ModelState::Installed
    );
}

#[tokio::test]
async fn cancel_a_gpu_download() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whispercpp-medium-en-q5", true)
        .await
        .expect("started");
    fakes.files.started().await;

    service
        .cancel_download("whispercpp-medium-en-q5")
        .await
        .expect("cancelled");

    assert_eq!(
        row(&models(&service).await, MEDIUM_Q5).state,
        ModelState::Available
    );
    assert_eq!(
        service.view().await.expect("the view").stt_gpu_model,
        SMALL_Q8
    );
}

#[tokio::test]
async fn gpu_models_need_the_models_folder() {
    let cases: [(&str, DepsChange); 2] = [
        ("files", |deps| deps.files = None),
        ("gpu_stt", |deps| deps.gpu_stt = None),
    ];
    for (missing, change) in cases {
        let fakes = Fakes::new();
        let service = fakes.build(change);

        let refused = refusal(service.download("whispercpp-medium-en-q5", true).await);

        assert_eq!(refused, settings_error(409, GPU_UNMANAGEABLE), "{missing}");
        assert!(!models(&service).await.engines[1].manageable, "{missing}");
    }
}

#[tokio::test]
async fn gpu_models_are_manageable_while_the_gpu_server_is_stopped() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.gpu.set_up(false);

    let models = models(&service).await;
    service
        .download("whispercpp-medium-en-q5", false)
        .await
        .expect("started");

    assert_eq!(
        models.engines[1],
        SpeechEngineState {
            engine: SttEngine::Whispercpp,
            running: false,
            manageable: true,
        }
    );
    finish(&fakes, &service).await;
}

#[tokio::test]
async fn uninstall_a_gpu_model() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(MEDIUM_Q5);
    fakes.installed.add(TURBO_Q5);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_gpu_model = TURBO_Q5.to_owned();
        }))
        .await
        .expect("saved");
    service
        .download("whispercpp-base-en", false)
        .await
        .expect("started");

    for (key, message) in [
        (
            "whispercpp-small-en-q8",
            "Whisper small (English, 8-bit) is the default and stays installed.",
        ),
        (
            "whispercpp-large-v3-turbo-q5",
            "Whisper large v3 turbo (5-bit) is in use: choose another model first.",
        ),
        (
            "whispercpp-base-en",
            "Whisper base (English) is downloading: cancel the download first.",
        ),
    ] {
        let refused = refusal(service.uninstall(key).await);
        assert_eq!(refused, settings_error(409, message), "{key}");
    }
    assert_eq!(fakes.calls.entries(), Vec::<String>::new());

    service
        .uninstall("whispercpp-medium-en-q5")
        .await
        .expect("uninstalled");

    // No `unload`: Speaches never loaded it.
    assert_eq!(fakes.calls.entries(), [format!("delete {MEDIUM_Q5}")]);
    finish(&fakes, &service).await;
    assert!(fakes.installed.contains(BASE_EN));
}

#[tokio::test]
async fn uninstall_a_gpu_model_without_the_models_folder() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.files = None);

    let refused = refusal(service.uninstall("whispercpp-medium-en-q5").await);

    assert_eq!(refused, settings_error(409, GPU_UNMANAGEABLE));
}

#[tokio::test]
async fn choosing_a_speaches_model_does_not_touch_the_gpu_choice() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.installed.add(MEDIUM_Q5);
    service
        .save(with(&speech_defaults(), |s| {
            s.stt_gpu_model = MEDIUM_Q5.to_owned();
        }))
        .await
        .expect("saved");

    service
        .download("whisper-small-en", true)
        .await
        .expect("chosen");

    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.stt_gpu_model.as_str()),
        (SMALL, MEDIUM_Q5)
    );
}

// ---------------------------------------------------------------- local mode (the all-in-one app)

/// Docker, the client and today's desktop: unchanged, and they say so.
#[tokio::test]
async fn models_report_the_services_mode() {
    let fakes = Fakes::new();

    assert_eq!(models(&fakes.service()).await.mode, SpeechMode::Services);
}

/// One engine, whisper.cpp on this computer; the local recognition list (today's whisper.cpp
/// files and base.en q8) and Kokoro on the router; installed means present in the models folder.
/// Speaches is never asked: there is none.
#[tokio::test]
async fn speech_service_local_mode() {
    for up in [true, false] {
        let fakes = Fakes::new();
        fakes.gpu.set_up(up);
        let service = fakes.local();

        let models = models(&service).await;

        assert_eq!(models.mode, SpeechMode::Local);
        assert_eq!(
            models.engines,
            [SpeechEngineState {
                engine: SttEngine::Whispercpp,
                running: up,
                manageable: true,
            }],
            "up: {up}"
        );
        let recognition: Vec<&SpeechModel> = models
            .models
            .iter()
            .filter(|model| model.kind == RECOGNITION)
            .collect();
        let mut keys: Vec<&str> = recognition.iter().map(|model| model.key.as_str()).collect();
        keys.sort_unstable();
        let mut expected: Vec<&str> = GPU_KEYS
            .iter()
            .copied()
            .chain([LOCAL_BASE_Q8_KEY])
            .collect();
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert!(
            recognition
                .iter()
                .all(|model| model.engine == SttEngine::Whispercpp)
        );
        assert_eq!(
            ids(&models, |model| model.kind == RECOGNITION
                && model.state == ModelState::Installed),
            [SMALL_Q8]
        );
        assert_eq!(
            ids(&models, |model| model.kind == RECOGNITION && model.selected),
            [SMALL_Q8]
        );
        assert_eq!(
            ids(&models, |model| model.kind == RECOGNITION && model.default),
            [SMALL_Q8]
        );
        assert_eq!(row(&models, BASE_Q8).state, ModelState::Available);
        let voices: Vec<&SpeechModel> = models
            .models
            .iter()
            .filter(|model| model.kind == VOICE)
            .collect();
        assert_eq!(
            voices,
            [&SpeechModel {
                key: "kokoro".to_owned(),
                kind: VOICE,
                engine: SttEngine::Openai,
                model_id: LOCAL_KOKORO.to_owned(),
                label: "Kokoro".to_owned(),
                hint: "The tutor's voice, on this computer".to_owned(),
                approx_mb: 258,
                english_only: true,
                state: ModelState::Installed,
                download: None,
                default: true,
                selected: true,
                from_configuration: false, // curated, though not in Docker's catalog
                ms_per_audio_s: None,
            }]
        );
        assert!(!models.models.iter().any(|model| model.from_configuration));
        assert!(models.voice_manageable);
        assert_eq!(service.voices(LOCAL_KOKORO).await, [heart(), emma()]); // from the router
        assert_eq!(fakes.router.asked(), Vec::<String>::new());
        assert_eq!(fakes.stt.calls(), 0);
    }
}

/// Both tracks are managed with the models folder: Kokoro (a whole repository) and the
/// whisper.cpp files. A finished download is installed once its files are there: no Speaches
/// has to see it.
#[tokio::test]
async fn local_mode_downloads_and_uninstalls_through_files() {
    let fakes = Fakes::new();
    let service = fakes.local();
    fakes.installed.remove(LOCAL_KOKORO);

    let started = service.download("kokoro", true).await.expect("started");
    assert_eq!(row(&started, LOCAL_KOKORO).state, ModelState::Downloading);
    finish(&fakes, &service).await;

    let models_now = models(&service).await;
    assert_eq!(row(&models_now, LOCAL_KOKORO).state, ModelState::Installed);
    assert_eq!(models_now.last_error, None);
    let view = service.view().await.expect("the view");
    assert_eq!(
        (
            view.tts_model.as_str(),
            view.tts_voice.as_str(),
            view.missing
        ),
        (LOCAL_KOKORO, "af_heart", Vec::new())
    );

    service
        .download(LOCAL_BASE_Q8_KEY, false)
        .await
        .expect("started");
    finish(&fakes, &service).await;
    assert_eq!(
        row(&models(&service).await, BASE_Q8).state,
        ModelState::Installed
    );

    service
        .uninstall(LOCAL_BASE_Q8_KEY)
        .await
        .expect("uninstalled");

    assert_eq!(fakes.calls.entries(), [format!("delete {BASE_Q8}")]);
    assert_eq!(
        refusal(service.uninstall("kokoro").await), // the default voice stays
        settings_error(409, "Kokoro is the default and stays installed.")
    );
    assert_eq!(fakes.router.asked(), Vec::<String>::new());
}

/// One models folder serves every download (Task 8 ruling): while another service downloads
/// through it, Settings → Voice starts none (409). Choosing an installed model downloads
/// nothing, so it still works; once the other download ends, downloads start again.
#[tokio::test]
async fn download_refused_while_another_service_downloads() {
    let fakes = Fakes::new();
    let service = fakes.local();
    fakes.files.set_elsewhere(Some((
        GEMMA_MEDIUM.to_owned(),
        DownloadProgress {
            done_bytes: 10,
            total_bytes: Some(100),
        },
    )));

    let refused = refusal(service.download(LOCAL_BASE_Q8_KEY, true).await);

    assert_eq!(refused, settings_error(409, ANOTHER_DOWNLOADS));
    assert_eq!(fakes.files.downloads(), Vec::<String>::new()); // nothing started
    assert_eq!(
        row(&models(&service).await, BASE_Q8).state,
        ModelState::Available
    );
    assert_eq!(
        service.view().await.expect("the view").pending,
        Vec::<String>::new()
    );

    fakes.installed.add(BASE_Q8);
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("chosen");
    assert_eq!(
        service.view().await.expect("the view").stt_gpu_model,
        BASE_Q8
    );

    fakes.installed.remove(LOCAL_KOKORO);
    fakes.files.set_elsewhere(None);
    service.download("kokoro", false).await.expect("started");
    finish(&fakes, &service).await;
    assert_eq!(
        row(&models(&service).await, LOCAL_KOKORO).state,
        ModelState::Installed
    );
}

/// The first-run queue reserves the folder between two of its downloads
/// (`services::downloads`): no download starts beside it, and one starts once it lets go.
#[tokio::test]
async fn download_refused_while_the_folder_is_reserved() {
    let fakes = Fakes::new();
    let service = fakes.local();
    let files = files_of(&fakes);
    downloads::reserve(&files, "the first run");

    let refused = refusal(service.download(LOCAL_BASE_Q8_KEY, true).await);

    assert_eq!(refused, settings_error(409, ANOTHER_DOWNLOADS));
    assert_eq!(fakes.files.downloads(), Vec::<String>::new());

    downloads::release(&files, "the first run");
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    finish(&fakes, &service).await;
    assert_eq!(
        service.view().await.expect("the view").stt_gpu_model,
        BASE_Q8
    );
}

/// What a learner of the all-in-one app cannot act on: the GPU as the only place it runs, and
/// the Docker developer's variables and commands.
fn developer_talk(message: &str) -> Vec<&'static str> {
    ["GPU", "VT_", "just voice", "docs/"]
        .into_iter()
        .filter(|word| message.contains(word))
        .collect()
}

/// Spec: "The existing 'GPU' wording becomes 'This computer', because it may run on the CPU."
/// The local lists come from Docker's whisper.cpp catalog, whose hints speak of a GPU ("Fast and
/// accurate on a GPU", "more GPU memory"): on a laptop without one, wrong.
#[tokio::test]
async fn local_mode_lists_models_in_words_for_this_computer() {
    let fakes = Fakes::new();

    let models = models(&fakes.local()).await;

    let talking: Vec<(&str, String)> = models
        .models
        .iter()
        .filter(|model| !developer_talk(&format!("{}{}", model.label, model.hint)).is_empty())
        .map(|model| {
            (
                model.key.as_str(),
                format!("{}: {}", model.label, model.hint),
            )
        })
        .collect();
    assert_eq!(talking, Vec::<(&str, String)>::new());
}

// ---------------------------------------------------------------- what speech_service left here

/// The `voices()` half of Python's
/// `test_voices_come_from_the_server_and_are_checked_only_when_listed`.
#[tokio::test]
async fn voices_come_from_the_server() {
    let fakes = Fakes::new();
    let service = fakes.service();

    assert_eq!(service.voices(KOKORO).await, [heart(), emma()]);
    assert_eq!(service.voices(ALBA).await, [alba_voice()]);
    assert_eq!(service.voices(TINY).await, Vec::<Voice>::new());

    fakes.voice_server.set_error(Some(unreachable()));
    assert_eq!(service.voices(KOKORO).await, Vec::<Voice>::new());
}

/// The measurement half of Python's `test_a_failed_transcription_is_not_measured`.
#[tokio::test]
async fn a_failed_transcription_is_not_measured() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.stt.set_error(Some(unreachable()));

    assert!(
        service
            .transcribe(wav(), 2.0, &on_speaches(WHISPER))
            .await
            .is_err()
    );

    assert_eq!(row(&models(&service).await, WHISPER).ms_per_audio_s, None);
}

/// The measurement half of Python's `test_transcribe_with_the_gpu_records_its_speed`.
#[tokio::test]
async fn transcribe_with_the_gpu_records_its_speed() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.clock.set_readings(&[0.0, 0.5]); // 500 ms

    service
        .transcribe(wav(), 2.0, &on_the_gpu(SMALL_Q8))
        .await
        .expect("transcribed");

    let models = models(&service).await;
    // Keyed by the model id, not the path.
    assert_eq!(row(&models, SMALL_Q8).ms_per_audio_s, Some(250.0));
    assert_eq!(row(&models, WHISPER).ms_per_audio_s, None);
}

/// Python's `round(x, 1)` rounds the decimal the float is, half to even: 0.25 is 0.2, and 0.15
/// (just under, as a float) is 0.1, where rounding `x * 10` half away from zero gives 0.3 and
/// 0.2.
#[tokio::test]
async fn measured_speeds_round_as_python_does() {
    let fakes = Fakes::new();
    let service = fakes.service();
    // 1 ms over 4 s, then 1.5 ms over 10 s.
    fakes.clock.set_readings(&[0.0, 0.001, 0.0, 0.0015]);

    service
        .transcribe(wav(), 4.0, &on_speaches(WHISPER))
        .await
        .expect("transcribed");
    service
        .transcribe(wav(), 10.0, &on_the_gpu(SMALL_Q8))
        .await
        .expect("transcribed");

    let models = models(&service).await;
    assert_eq!(row(&models, WHISPER).ms_per_audio_s, Some(0.2));
    assert_eq!(row(&models, SMALL_Q8).ms_per_audio_s, Some(0.1));
}

/// The last check of Python's `test_only_a_changed_engine_is_checked`.
#[tokio::test]
async fn only_a_changed_engine_is_checked() {
    let fakes = Fakes::new();
    let service = fakes.service();
    let chosen = with(&speech_defaults(), |s| s.stt_engine = SttEngine::Whispercpp);
    service.save(chosen.clone()).await.expect("saved");
    fakes.gpu.set_up(false);
    service
        .save(with(&chosen, |s| s.tts_speed = 1.2))
        .await
        .expect("saved");

    assert!(!models(&service).await.engines[1].running);
}

/// The models half of Python's
/// `test_a_row_saved_before_the_gpu_engine_uses_the_configured_gpu_model`.
#[tokio::test]
async fn a_row_saved_before_the_gpu_engine_uses_the_configured_gpu_model() {
    let fakes = Fakes::new();
    fakes.installed.add(BASE_EN);
    let service = fakes.build(|deps| {
        deps.defaults = with(&speech_defaults(), |s| s.stt_gpu_model = BASE_EN.to_owned());
    });
    fakes.repository.put(Some(with(&speech_defaults(), |s| {
        s.stt_gpu_model = String::new();
        s.tts_speed = 1.1;
    })));

    let models = models(&service).await;

    assert_eq!(
        ids(&models, |model| model.selected),
        [WHISPER, BASE_EN, KOKORO]
    );
}

/// The uninstall and download half of Python's `test_local_mode_refusals_speak_to_the_learner`:
/// every such refusal Settings → Voice can meet in local mode, in words for this computer.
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

    let attempts = [
        (
            "uninstall the default",
            refusal(service.uninstall("whispercpp-small-en-q8").await),
            settings_error(
                409,
                "Whisper small (English, 8-bit) is the default and stays installed.",
            ),
        ),
        (
            "uninstall the chosen one",
            refusal(service.uninstall(LOCAL_BASE_Q8_KEY).await),
            settings_error(
                409,
                "Whisper base (English, q8) is in use: choose another model first.",
            ),
        ),
        (
            "uninstall the voice",
            refusal(service.uninstall("kokoro").await),
            settings_error(409, "Kokoro is the default and stays installed."),
        ),
        (
            "a Docker model",
            refusal(service.download("whisper-small-en", true).await),
            settings_error(404, "There is no speech model 'whisper-small-en'."),
        ),
    ];

    for (name, refused, expected) in attempts {
        assert_eq!(refused, expected, "{name}");
        assert_eq!(
            developer_talk(&refused.message),
            Vec::<&str>::new(),
            "{name}"
        );
    }
}

// ---------------------------------------------------------------- models_changed

/// Python tells the engines (`_tell_engines`) after each change to what they serve: a download
/// that ends with its files (chosen or not), an installed model chosen, an uninstall. Not after
/// a download that fails or is cancelled, nor for an installed model downloaded without
/// choosing it. Each call returns once they have heard.
#[tokio::test]
async fn models_changed_hears_of_each_model_change() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    let told = || fakes.models_changed.finished.get();

    service
        .download(LOCAL_BASE_Q8_KEY, false)
        .await
        .expect("started");
    finish(&fakes, &service).await;
    assert_eq!(told(), 1, "a download that ends, not chosen");

    service
        .download(LOCAL_BASE_Q8_KEY, false)
        .await
        .expect("nothing to do");
    assert_eq!(told(), 1, "an installed model, not chosen");

    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("chosen");
    assert_eq!(told(), 2, "an installed model chosen");

    service.save(local_defaults()).await.expect("saved");
    assert_eq!(told(), 3, "the default chosen again");

    service
        .uninstall(LOCAL_BASE_Q8_KEY)
        .await
        .expect("uninstalled");
    assert_eq!(told(), 4, "an uninstall");
    fakes.installed.remove(BASE_Q8); // the fake's `delete` leaves the folder as it is

    fakes
        .files
        .set_error(Some(settings_error(502, "Downloading failed.")));
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    finish(&fakes, &service).await;
    assert_eq!(told(), 4, "a failed download");

    fakes.files.set_error(None);
    service
        .download(LOCAL_BASE_Q8_KEY, true)
        .await
        .expect("started");
    fakes.files.started().await;
    service
        .cancel_download(LOCAL_BASE_Q8_KEY)
        .await
        .expect("cancelled");
    assert_eq!(told(), 4, "a cancelled download");
    assert_eq!(fakes.models_changed.started.get(), 4);
}

/// Python shields `models_changed` (`asyncio.shield`): an engine is never left stopped
/// mid-restart because the request that changed the models went away.
#[tokio::test]
async fn models_changed_runs_to_its_end_when_the_caller_goes_away() {
    for call in ["uninstall", "download"] {
        let fakes = Fakes::new();
        let service =
            fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
        fakes.installed.add(BASE_Q8);
        fakes.models_changed.hold();
        let request = tokio::spawn({
            let service = Arc::clone(&service);
            async move {
                match call {
                    "uninstall" => service.uninstall(LOCAL_BASE_Q8_KEY).await,
                    _ => service.download(LOCAL_BASE_Q8_KEY, true).await.map(|_| ()),
                }
            }
        });
        fakes
            .models_changed
            .started
            .reached(1, "models_changed's start")
            .await;

        request.abort();
        let ended = request.await;
        fakes.models_changed.release();

        assert!(cancelled(&ended), "{call}: {ended:?}");
        fakes
            .models_changed
            .finished
            .reached(1, "models_changed's end, past the caller")
            .await;
    }
}

/// A cancel that comes while the finished download's task tells the engines: Python cancels the
/// task, which ends at once, and the shielded `models_changed` runs on to its end.
#[tokio::test]
async fn a_cancel_while_the_engines_hear_of_a_download_returns_and_they_still_hear() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.models_changed.hold();
    service
        .download(LOCAL_BASE_Q8_KEY, false)
        .await
        .expect("started");
    fakes.files.finish().await;
    fakes
        .models_changed
        .started
        .reached(1, "models_changed's start")
        .await;

    within(
        "the cancel, while the engines restart",
        service.cancel_download(LOCAL_BASE_Q8_KEY),
    )
    .await
    .expect("cancelled");
    fakes.models_changed.release();

    fakes
        .models_changed
        .finished
        .reached(1, "models_changed's end")
        .await;
    let models = models(&service).await;
    assert_eq!(
        (row(&models, BASE_Q8).state, models.last_error),
        (ModelState::Installed, None)
    );
}

// ---------------------------------------------------------------- the rest of the audit

/// Python gathers the three tracks' lists: while Speaches' recognition list is slow, the voice
/// list and the GPU are asked already.
#[tokio::test]
async fn models_asks_each_track_at_once() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.recognition.hold_installed();
    let listing = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.models().await }
    });

    eventually("the voice list while the recognition list is slow", || {
        fakes.voice_server.asked().contains(&"installed".to_owned())
    })
    .await;
    fakes.recognition.answer_installed();

    within("the models", listing)
        .await
        .expect("no panic")
        .expect("the models");
}

/// `models` and `uninstall` read the settings: a store that fails is `Storage`. A download
/// that needs no settings still starts.
#[tokio::test]
async fn a_store_that_cannot_be_read_fails_models_and_uninstall() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(SMALL);
    fakes.repository.fail_loads(true);

    assert!(matches!(
        storage_error(service.models().await),
        StorageError::Closed
    ));
    assert!(matches!(
        storage_error(service.uninstall("whisper-small-en").await),
        StorageError::Closed
    ));
    assert_eq!(fakes.calls.entries(), Vec::<String>::new());
    // The default is refused before the store is read.
    assert_eq!(
        refusal(service.uninstall("distil-whisper-small-en").await).status,
        409
    );
}

/// Python's `download` reads no settings to start a download: only its answer, `models()`,
/// does. With a store that cannot be read, the download starts and the answer is `Storage`.
/// Cancelling reads no settings either.
#[tokio::test]
async fn a_download_starts_though_the_store_cannot_be_read() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.repository.fail_loads(true);

    let answered = service.download("whisper-small-en", false).await;

    assert!(matches!(storage_error(answered), StorageError::Closed));
    assert_eq!(fakes.files.started().await, SMALL);
    service
        .cancel_download("whisper-small-en")
        .await
        .expect("cancelled");
    assert_eq!(fakes.files.running(), None);
}

// ---------------------------------------------------------------- the audit of Task 6: a cancel at each point

/// A cancel that comes after the task has called `files.download` but before the folder has
/// taken the download on: nothing is fetched, nothing chosen, nothing reported (Python's task,
/// cancelled before it runs, never starts).
#[tokio::test]
async fn a_cancel_before_the_folder_takes_the_download_stops_it() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.files.hold_start();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.arrived.reached(1, "the download's call").await;

    within("the cancel", service.cancel_download("whisper-small-en"))
        .await
        .expect("cancelled");
    fakes.files.let_start();
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert_eq!(fakes.files.downloads(), Vec::<String>::new());
    assert_eq!(fakes.files.running(), None);
    assert!(!fakes.installed.contains(SMALL));
    let models = models(&service).await;
    assert_eq!(
        (row(&models, SMALL).state, models.last_error),
        (ModelState::Available, None)
    );
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.pending),
        (WHISPER, Vec::new())
    );
    assert_eq!(fakes.models_changed.started.get(), 0);
}

/// A cancel while the task asks Speaches whether it sees the files: they stay, nothing is
/// chosen or removed, and the engines hear nothing.
#[tokio::test]
async fn a_cancel_during_the_speaches_check_keeps_the_files_and_chooses_nothing() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    let asked = fakes.recognition.asked().len();
    fakes.recognition.hold_installed();
    fakes.files.release();
    eventually("the task asking Speaches", || {
        fakes.recognition.asked().len() > asked
    })
    .await;

    within("the cancel", service.cancel_download("whisper-small-en"))
        .await
        .expect("cancelled");
    fakes.recognition.answer_installed();

    assert!(fakes.installed.contains(SMALL));
    let models = models(&service).await;
    assert_eq!(
        (row(&models, SMALL).state, models.last_error),
        (ModelState::Installed, None)
    );
    let view = service.view().await.expect("the view");
    assert_eq!(
        (view.stt_model.as_str(), view.pending),
        (WHISPER, Vec::new())
    );
    assert_eq!(fakes.calls.entries(), Vec::<String>::new());
    assert_eq!(fakes.models_changed.started.get(), 0);
}

/// A cancel while the activation asks for the new voice model's voices: nothing is chosen.
#[tokio::test]
async fn a_cancel_while_the_activation_asks_for_voices_chooses_nothing() {
    let fakes = Fakes::new();
    let service = fakes.build(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.voice_server.hold_voices(ALBA);
    service.download("piper-alba", true).await.expect("started");
    fakes.files.started().await;
    fakes.files.release();
    within(
        "the activation asking for the voices",
        fakes.voice_server.held_asked.passed(),
    )
    .await;

    within("the cancel", service.cancel_download("piper-alba"))
        .await
        .expect("cancelled");
    fakes.voice_server.answer_held.open();
    tokio::time::sleep(Duration::from_millis(20)).await;

    let view = service.view().await.expect("the view");
    assert_eq!(
        (
            view.tts_model.as_str(),
            view.tts_voice.as_str(),
            view.pending
        ),
        (KOKORO, "af_heart", Vec::new())
    );
    assert_eq!(fakes.repository.saved(), None);
    assert_eq!(
        row(&models(&service).await, ALBA).state,
        ModelState::Installed
    );
    assert_eq!(fakes.models_changed.started.get(), 0);
}

/// A cancel while the activation waits for the settings lock, which a slow save holds: the save
/// stands, and the download chooses nothing.
#[tokio::test]
async fn a_cancel_while_the_activation_waits_for_the_settings_lock_chooses_nothing() {
    let fakes = Fakes::new();
    let service = fakes.service();
    fakes.installed.add(KOKORO_INT8);
    fakes.voice_server.hold_voices(KOKORO_INT8);
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    let chosen = with(&speech_defaults(), |s| s.tts_model = KOKORO_INT8.to_owned());
    let before = fakes.repository.journal().len(); // `download` read the settings for its answer
    let saving = tokio::spawn({
        let service = Arc::clone(&service);
        let chosen = chosen.clone();
        async move { service.save(chosen).await }
    });
    within(
        "the save asking for the voices",
        fakes.voice_server.held_asked.passed(),
    )
    .await;
    fakes.files.release();
    fakes.files.stopped().await;
    tokio::time::sleep(Duration::from_millis(30)).await; // the task reaches the lock

    within("the cancel", service.cancel_download("whisper-small-en"))
        .await
        .expect("cancelled");
    fakes.voice_server.answer_held.open();
    within("the save", saving)
        .await
        .expect("no panic")
        .expect("saved");
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert_eq!(fakes.repository.saved(), Some(chosen));
    // The save's read and write; the cancelled activation read nothing.
    assert_eq!(fakes.repository.journal()[before..], ["load", "save"]);
    assert_eq!(
        row(&models(&service).await, SMALL).state,
        ModelState::Installed
    );
}

/// Two cancels and a `close` at once, while the cancelled download cleans up: all three wait for
/// the one end, and the cleanup runs to its end.
#[tokio::test]
async fn two_cancels_and_a_close_at_once_wait_for_the_one_cleanup() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    fakes.files.hold_cleanup();
    let cancel = || {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.cancel_download("whisper-small-en").await })
    };
    let first = cancel();
    let second = cancel();
    let closing = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.close().await }
    });

    eventually("the download stopping", || {
        fakes.files.cleanups.get() == 1 || fakes.files.running().is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    if fakes.files.cleanups.get() == 1 {
        assert!(!first.is_finished() && !second.is_finished() && !closing.is_finished());
    }
    fakes.files.end_cleanup();

    for (name, cancel) in [("first", first), ("second", second)] {
        within(name, cancel)
            .await
            .expect("no panic")
            .expect("cancelled");
    }
    within("close", closing).await.expect("no panic");
    assert_eq!(fakes.files.cleaned.get(), fakes.files.cleanups.get());
    assert_eq!((fakes.files.running(), fakes.files.ended.get()), (None, 1));
    assert!(!fakes.installed.contains(SMALL));
    assert_eq!(
        row(&models(&service).await, SMALL).state,
        ModelState::Available
    );
}

/// The task holds the service, as Python's task holds `self`: dropped by its owner while a
/// download runs, the service finishes the download (and chooses the model), then goes.
#[tokio::test]
async fn a_download_outlives_its_dropped_service_and_then_frees_it() {
    let fakes = Fakes::new();
    let service = fakes.service();
    service
        .download("whisper-small-en", true)
        .await
        .expect("started");
    fakes.files.started().await;
    let weak = Arc::downgrade(&service);

    drop(service);

    assert!(weak.upgrade().is_some(), "the download keeps its service");
    fakes.files.release();
    eventually("the service gone once its download ended", || {
        weak.upgrade().is_none()
    })
    .await;
    assert!(fakes.installed.contains(SMALL));
    assert_eq!(
        fakes.repository.saved().map(|s| s.stt_model),
        Some(SMALL.to_owned())
    );
}

/// Python's `uninstall` lets a `SpeechSettingsError` from `files.delete` through (500), and the
/// engines hear nothing.
#[tokio::test]
async fn uninstall_reports_files_that_cannot_be_removed() {
    let fakes = Fakes::new();
    let service = fakes.local_with(|deps| deps.models_changed = Some(fakes.models_changed.hook()));
    fakes.installed.add(BASE_Q8);
    fakes
        .files
        .set_delete_error(Some(settings_error(500, "Permission denied")));

    let refused = refusal(service.uninstall(LOCAL_BASE_Q8_KEY).await);

    assert_eq!(refused, settings_error(500, "Permission denied"));
    assert_eq!(fakes.calls.entries(), [format!("delete {BASE_Q8}")]);
    assert_eq!(fakes.models_changed.started.get(), 0);
}

/// The states of `model` that `models()` shows, polled without pause from another thread while
/// its download (started without `activate`) ends, each change once: from `downloading` until
/// `installed`.
async fn states_as_a_download_ends(
    fakes: &Fakes,
    service: &Arc<SpeechService>,
    key: &str,
    model: &str,
) -> Vec<ModelState> {
    service.download(key, false).await.expect("started");
    fakes.files.started().await;
    let polled = Arc::new(AtomicBool::new(false));
    let polling = tokio::spawn({
        let service = Arc::clone(service);
        let model = model.to_owned();
        let polled = Arc::clone(&polled);
        async move {
            let mut seen: Vec<ModelState> = Vec::new();
            loop {
                let state = row(&service.models().await.expect("the models"), &model).state;
                polled.store(true, Ordering::SeqCst);
                if seen.last() != Some(&state) {
                    seen.push(state);
                }
                if state == ModelState::Installed {
                    break seen;
                }
            }
        }
    });
    eventually("a first poll while the download runs", || {
        polled.load(Ordering::SeqCst)
    })
    .await;
    fakes.files.release();
    within("the model installed", polling)
        .await
        .expect("no panic")
}

/// Python reads the download in progress after its last await in `_installed`, and builds the
/// rows with no await after it on the GPU track and in local mode: a model whose download ends
/// goes from `downloading` to `installed`, never through `available`. Here the task ends on
/// another thread, between the moment `installed()` leaves the model out and the moment its row
/// asks whether it still downloads, unless both read the download once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn models_never_show_a_download_that_ends_as_available() {
    for round in 0..100 {
        let fakes = Fakes::new();
        let service = fakes.service();
        let states =
            states_as_a_download_ends(&fakes, &service, "whispercpp-medium-en-q5", MEDIUM_Q5).await;
        assert_eq!(
            states,
            [ModelState::Downloading, ModelState::Installed],
            "the GPU track, round {round}"
        );

        let fakes = Fakes::new();
        let service = fakes.local();
        let states = states_as_a_download_ends(&fakes, &service, LOCAL_BASE_Q8_KEY, BASE_Q8).await;
        assert_eq!(
            states,
            [ModelState::Downloading, ModelState::Installed],
            "local mode, round {round}"
        );
    }
}
