//! The phone's speech adapters, faked for `vt-api`'s tests (`device_speech`, `contract`): what
//! `vt_device_speech::models::device_speech` gives the api, without the models. Each fake keeps
//! what the api asked of it; a test can make it slow or failing.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use vt_api::container::DeviceSpeech;
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::{CatalogEntry, SpeechError, VoiceChoice};
use vt_api::ports::speech::{
    LoadTimes, SpeechMeasure, SpeechModelServer, SpeechToText, TextToSpeech,
};
use vt_contracts::speech::{Accent, Gender, ModelStatus, SpeechKind, SttEngine, Voice};

/// The models that come with the app, as `vt_device_speech::models::device_speech` names them.
pub const RECOGNIZER: &str = "device/moonshine-base";
pub const RECOGNIZER_KEY: &str = "moonshine-base";
pub const KOKORO: &str = "device/kokoro";
pub const KOKORO_KEY: &str = "kokoro";

/// Kokoro's voices on the phone, as [`FakeModels`] lists them.
pub const VOICES: [&str; 3] = ["af_heart", "bf_emma", "bm_george"];

/// What the phone's recognizer hears in every turn.
pub const HEARD: &str = "I like tea.";

/// What each sentence of the tutor's voice sounds like here: 0.1 s at 24 kHz.
pub const SPOKEN: [u8; 4_800] = [7; 4_800];

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The phone's adapters answer for themselves: always there, nothing to reach.
pub fn ready(model: &str) -> ModelStatus {
    ModelStatus {
        base_url: String::new(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

// ---------------------------------------------------------------- the phone's adapters, faked

/// Hears [`HEARD`] in every turn, and keeps each turn's WAV and the model it was asked for. It
/// takes [`FakeHearing::pause`] to hear, and fails while [`FakeHearing::fail`] is set.
#[derive(Default)]
pub struct FakeHearing {
    pub turns: Mutex<Vec<(Vec<u8>, String)>>,
    pub pause: Mutex<Duration>,
    pub fail: AtomicBool,
}

impl FakeHearing {
    pub fn models(&self) -> Vec<String> {
        lock(&self.turns)
            .iter()
            .map(|(_, model)| model.clone())
            .collect()
    }

    /// The PCM of each turn it heard, behind a 16 kHz mono PCM16 header.
    pub fn pcm(&self) -> Vec<Vec<u8>> {
        lock(&self.turns)
            .iter()
            .map(|(wav, _)| {
                assert_eq!(&wav[..4], b"RIFF", "a WAV");
                let rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
                assert_eq!(rate, 16_000, "16 kHz");
                assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
                assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "16 bits");
                wav[44..].to_vec()
            })
            .collect()
    }
}

#[async_trait]
impl SpeechToText for FakeHearing {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        _timeout: Duration,
    ) -> Result<String, SpeechError> {
        lock(&self.turns).push((wav, model.to_owned()));
        let pause = *lock(&self.pause);
        tokio::time::sleep(pause).await;
        if self.fail.load(Ordering::Relaxed) {
            return Err(engine_failed("the recognizer could not be read"));
        }
        Ok(HEARD.to_owned())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        ready(model)
    }
}

/// A failure of the phone's own engine, as `vt-device-speech` reports one.
pub fn engine_failed(message: &str) -> SpeechError {
    SpeechError::Provider(ProviderError {
        reason: ProviderErrorReason::Unavailable,
        message: message.to_owned(),
    })
}

/// Says each text as [`FakeVoice::pieces`] chunks of [`SPOKEN`] (one by default), each after
/// [`FakeVoice::pause`], and keeps what it was asked to say and how. Fails while
/// [`FakeVoice::fail`] is set.
#[derive(Default)]
pub struct FakeVoice {
    pub said: Mutex<Vec<(String, VoiceChoice)>>,
    /// Chunks past the first.
    pub more_pieces: AtomicUsize,
    pub pause: Mutex<Duration>,
    pub fail: AtomicBool,
}

impl FakeVoice {
    pub fn choices(&self) -> Vec<VoiceChoice> {
        lock(&self.said)
            .iter()
            .map(|(_, choice)| choice.clone())
            .collect()
    }
}

#[async_trait]
impl TextToSpeech for FakeVoice {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        lock(&self.said).push((text.to_owned(), voice.clone()));
        if self.fail.load(Ordering::Relaxed) {
            return stream::iter([Err(engine_failed("Kokoro could not be read"))]).boxed();
        }
        let pieces = 1 + self.more_pieces.load(Ordering::Relaxed);
        let pause = *lock(&self.pause);
        stream::iter(0..pieces)
            .then(move |_| async move {
                tokio::time::sleep(pause).await;
                Ok(Bytes::from_static(&SPOKEN))
            })
            .boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        ready(model)
    }
}

/// Both models always installed; Kokoro's [`VOICES`]. Nothing may be unloaded: the api does not
/// manage the phone's models.
#[derive(Default)]
pub struct FakeModels {
    pub unloaded: Mutex<Vec<String>>,
}

#[async_trait]
impl SpeechModelServer for FakeModels {
    async fn is_speaches(&self) -> bool {
        false
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        Ok([RECOGNIZER, KOKORO].map(str::to_owned).into())
    }

    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        if model_id != KOKORO {
            return Ok(Vec::new());
        }
        Ok(VOICES
            .iter()
            .map(|id| Voice {
                id: (*id).to_owned(),
                name: id[3..].to_owned(),
                accent: Some(if id.starts_with('a') {
                    Accent::American
                } else {
                    Accent::British
                }),
                gender: Some(if id.as_bytes()[1] == b'f' {
                    Gender::Female
                } else {
                    Gender::Male
                }),
            })
            .collect())
    }

    async fn unload(&self, model_id: &str) -> Result<(), SpeechError> {
        lock(&self.unloaded).push(model_id.to_owned());
        Ok(())
    }
}

/// How long the fake models take to load.
pub const VOICE_LOAD: Duration = Duration::from_millis(1_234);
pub const RECOGNITION_LOAD: Duration = Duration::from_millis(567);

/// The speed check's hold on the models: records what it is asked, in order, and the voice it
/// loads. A load waits while a test holds [`FakeMeasure::held`], and fails while
/// [`FakeMeasure::fail`] is set. For the recognizer it keeps two samples of every three (24 kHz
/// to 16 kHz).
#[derive(Default)]
pub struct FakeMeasure {
    pub asked: Mutex<Vec<&'static str>>,
    pub voices: Mutex<Vec<String>>,
    pub held: tokio::sync::Mutex<()>,
    pub fail: AtomicBool,
}

impl FakeMeasure {
    pub fn asked(&self) -> Vec<&'static str> {
        lock(&self.asked).clone()
    }
}

#[async_trait]
impl SpeechMeasure for FakeMeasure {
    fn unload(&self) {
        lock(&self.asked).push("unload");
    }

    async fn load(&self, voice: &str) -> Result<LoadTimes, SpeechError> {
        lock(&self.asked).push("load");
        lock(&self.voices).push(voice.to_owned());
        let _held = self.held.lock().await;
        if self.fail.load(Ordering::Relaxed) {
            return Err(engine_failed(
                "moonshine-base/encoder.onnx is not in the app",
            ));
        }
        Ok(LoadTimes {
            voice: VOICE_LOAD,
            recognition: RECOGNITION_LOAD,
        })
    }

    fn for_hearing(&self, spoken: &[u8]) -> Vec<u8> {
        lock(&self.asked).push("for_hearing");
        spoken
            .chunks(6)
            .flat_map(|three| three.iter().take(4))
            .copied()
            .collect()
    }
}

pub fn entry(key: &str, kind: SpeechKind, model_id: &str, label: &str) -> CatalogEntry {
    CatalogEntry {
        key: key.to_owned(),
        kind,
        model_id: model_id.to_owned(),
        label: label.to_owned(),
        hint: "On this phone".to_owned(),
        approx_mb: 80,
        english_only: true,
        sample_rate_hz: None,
        engine: SttEngine::Openai,
    }
}

/// The phone's adapters, kept by the test to see what the api asked of them.
#[derive(Clone, Default)]
pub struct Adapters {
    pub hearing: Arc<FakeHearing>,
    pub voice: Arc<FakeVoice>,
    pub models: Arc<FakeModels>,
    pub measure: Arc<FakeMeasure>,
}

impl Adapters {
    pub fn device_speech(&self) -> DeviceSpeech {
        DeviceSpeech {
            stt: Arc::clone(&self.hearing) as Arc<dyn SpeechToText>,
            tts: Arc::clone(&self.voice) as Arc<dyn TextToSpeech>,
            models: Arc::clone(&self.models) as Arc<dyn SpeechModelServer>,
            measure: Arc::clone(&self.measure) as Arc<dyn SpeechMeasure>,
            recognizer: entry(
                RECOGNIZER_KEY,
                SpeechKind::Recognition,
                RECOGNIZER,
                "Moonshine base (English)",
            ),
            voice: entry(KOKORO_KEY, SpeechKind::Voice, KOKORO, "Kokoro"),
        }
    }
}
