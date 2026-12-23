//! `models::device_speech`: what the phone's api is given in `Overrides.device_speech`. The two
//! models as the api lists them (ids, kinds, Kokoro's voices, always installed), and the speed
//! check's hold on them (`measure`), all without the models: the source here has none, and
//! counts every read. `real_models.rs` times the real ones.

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use vt_api::domain::speech::{CatalogEntry, SpeechError};
use vt_contracts::audio::{INPUT_SAMPLE_RATE_HZ, OUTPUT_SAMPLE_RATE_HZ};
use vt_contracts::speech::{ModelStatus, SpeechKind, SttEngine};
use vt_device_speech::ModelSource;
use vt_device_speech::hearing::RECOGNIZER_ID;
use vt_device_speech::models::device_speech;
use vt_device_speech::voice::{KOKORO_ID, VOICES};

/// Words the phone never shows: the desktop's speech servers, and how to start them.
const DESKTOP_WORDS: [&str; 5] = ["speaches", "whisper.cpp", "docker", "`just", "vt_"];

/// A source without the models, as an APK built without them: every read is kept, and fails.
#[derive(Default)]
struct NoModels {
    read: Mutex<Vec<String>>,
}

impl NoModels {
    fn read(&self) -> Vec<String> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ModelSource for NoModels {
    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.to_owned());
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{name} is not in the app"),
        ))
    }
}

fn no_models() -> (Arc<NoModels>, Arc<dyn ModelSource>) {
    let models = Arc::new(NoModels::default());
    let source = Arc::clone(&models) as Arc<dyn ModelSource>;
    (models, source)
}

fn assert_shown_on_the_phone(entry: &CatalogEntry) {
    assert!(!entry.label.is_empty(), "{entry:?}");
    assert!(!entry.hint.is_empty(), "{entry:?}");
    for text in [&entry.label, &entry.hint] {
        let lower = text.to_lowercase();
        for word in DESKTOP_WORDS {
            assert!(!lower.contains(word), "{word:?} in {text:?}");
        }
    }
}

fn ready(model: &str) -> ModelStatus {
    ModelStatus {
        base_url: String::new(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

#[test]
fn the_app_names_its_two_models() {
    let (models, source) = no_models();

    let speech = device_speech(&source);

    let recognizer = &speech.recognizer;
    assert_eq!(
        (
            recognizer.key.as_str(),
            recognizer.kind,
            recognizer.model_id.as_str()
        ),
        ("moonshine-base", SpeechKind::Recognition, RECOGNIZER_ID)
    );
    assert_eq!(
        RECOGNIZER_ID, "device/moonshine-base",
        "the maintainer's choice"
    );
    let voice = &speech.voice;
    assert_eq!(
        (voice.key.as_str(), voice.kind, voice.model_id.as_str()),
        ("kokoro", SpeechKind::Voice, KOKORO_ID)
    );
    assert_eq!(KOKORO_ID, "device/kokoro");
    for entry in [recognizer, voice] {
        assert!(entry.english_only, "{entry:?}");
        assert_eq!(entry.engine, SttEngine::Openai, "{entry:?}");
        assert_eq!(entry.sample_rate_hz, None, "{entry:?}");
        assert!(entry.approx_mb > 0, "{entry:?}");
        assert_shown_on_the_phone(entry);
    }
    assert!(models.read().is_empty(), "{:?}", models.read());
}

#[tokio::test]
async fn both_models_are_always_installed_and_kokoro_has_its_voices() {
    let (models, source) = no_models();
    let speech = device_speech(&source);

    let installed = speech.models.installed().await.expect("installed");
    let kokoro = speech.models.voices(KOKORO_ID).await.expect("voices");
    let recognizer = speech.models.voices(RECOGNIZER_ID).await.expect("voices");
    let other = speech
        .models
        .voices("speaches-ai/Kokoro-82M-v1.0-ONNX")
        .await
        .expect("voices");

    assert_eq!(
        installed,
        BTreeSet::from([RECOGNIZER_ID.to_owned(), KOKORO_ID.to_owned()])
    );
    assert_eq!(kokoro, *VOICES);
    assert!(recognizer.is_empty(), "{recognizer:?}");
    assert!(other.is_empty(), "{other:?}");
    assert!(!speech.models.is_speaches().await);
    // Nothing to free: the api never manages the phone's models.
    speech.models.unload(KOKORO_ID).await.expect("fine");
    assert!(models.read().is_empty(), "{:?}", models.read());
}

#[tokio::test]
async fn nothing_is_read_before_the_first_turn() {
    let (models, source) = no_models();

    let speech = device_speech(&source);
    let hearing = speech.stt.status(RECOGNIZER_ID).await;
    let voice = speech.tts.status(KOKORO_ID).await;
    let installed = speech.models.installed().await;

    assert_eq!(hearing, ready(RECOGNIZER_ID));
    assert_eq!(voice, ready(KOKORO_ID));
    assert!(installed.is_ok());
    assert!(models.read().is_empty(), "{:?}", models.read());
}

#[tokio::test]
async fn the_speed_check_without_the_models_fails_with_a_message() {
    let (models, source) = no_models();
    let speech = device_speech(&source);

    speech.measure.unload();
    let failed = speech
        .measure
        .load("af_heart")
        .await
        .expect_err("no models to load");

    let SpeechError::Provider(error) = failed else {
        panic!("not a provider's error: {failed:?}");
    };
    assert!(!error.message.is_empty(), "a message to show");
    let lower = error.message.to_lowercase();
    for crash in ["panicked", "joinerror"] {
        assert!(!lower.contains(crash), "{crash:?} in {:?}", error.message);
    }
    assert!(
        models.read().iter().any(|name| name.starts_with("kokoro/")),
        "Kokoro was looked for: {:?}",
        models.read()
    );
}

#[tokio::test]
async fn a_failed_load_is_tried_again_by_the_next_check() {
    let (models, source) = no_models();
    let speech = device_speech(&source);

    let first = speech.measure.load("af_heart").await;
    let reads = models.read().len();
    let second = speech.measure.load("af_heart").await;

    assert!(first.is_err() && second.is_err());
    assert!(models.read().len() > reads, "{:?}", models.read());
}

/// One second of a 1 kHz tone at half scale, at 24 kHz, as Kokoro's PCM16.
#[allow(clippy::cast_possible_truncation, reason = "within 16 bits")]
#[allow(clippy::cast_precision_loss, reason = "24 000 samples")]
fn one_second_of_voice() -> Vec<u8> {
    (0..OUTPUT_SAMPLE_RATE_HZ)
        .flat_map(|at| {
            let phase = at as f32 * 1_000.0 * std::f32::consts::TAU / 24_000.0;
            ((phase.sin() * 16_384.0) as i16).to_le_bytes()
        })
        .collect()
}

#[allow(clippy::cast_precision_loss, reason = "a second of samples")]
fn rms(pcm: &[u8]) -> f32 {
    let (samples, _) = pcm.as_chunks::<2>();
    let squares: f32 = samples
        .iter()
        .map(|sample| (f32::from(i16::from_le_bytes(*sample)) / 32_768.0).powi(2))
        .sum();
    (squares / samples.len() as f32).sqrt()
}

#[test]
fn the_check_hears_the_voice_at_the_recognizers_rate() {
    let (models, source) = no_models();
    let speech = device_speech(&source);
    let spoken = one_second_of_voice();

    let heard = speech.measure.for_hearing(&spoken);

    let samples = heard.len() / 2;
    assert_eq!(heard.len() % 2, 0, "whole samples");
    assert!(
        samples.abs_diff(INPUT_SAMPLE_RATE_HZ) <= 1,
        "{samples} samples for one second"
    );
    let (before, after) = (rms(&spoken), rms(&heard));
    assert!((after / before - 1.0).abs() < 0.03, "{before} → {after}");
    assert!(
        speech.measure.for_hearing(&[]).is_empty(),
        "nothing said, nothing heard"
    );
    assert!(models.read().is_empty(), "{:?}", models.read());
}
