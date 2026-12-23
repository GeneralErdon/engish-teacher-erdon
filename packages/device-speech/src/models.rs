//! The two models as `vt-api` lists them, always there with nothing to download, and as its speed
//! check times them.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vt_api::container::DeviceSpeech;
use vt_api::domain::speech::{CatalogEntry, SpeechError};
use vt_api::ports::speech::{LoadTimes, SpeechMeasure, SpeechModelServer};
use vt_contracts::speech::{SpeechKind, SttEngine, Voice};

use crate::hearing::{DeviceHearing, RECOGNIZER_ID, floats};
use crate::resample::to_16_khz;
use crate::voice::{DeviceVoice, KOKORO_ID, VOICES, pcm16};
use crate::{EngineError, ModelSource};

/// The phone's speech for `vt_api::container::Overrides`, with the models in `source`. Nothing is
/// read until the first turn.
#[must_use]
pub fn device_speech(source: &Arc<dyn ModelSource>) -> DeviceSpeech {
    let hearing = Arc::new(DeviceHearing::new(Arc::clone(source)));
    let voice = Arc::new(DeviceVoice::new(Arc::clone(source)));
    DeviceSpeech {
        stt: Arc::clone(&hearing) as _,
        tts: Arc::clone(&voice) as _,
        models: Arc::new(DeviceModels),
        measure: Arc::new(DeviceMeasure { hearing, voice }),
        recognizer: entry(
            "moonshine-base",
            SpeechKind::Recognition,
            RECOGNIZER_ID,
            "Moonshine base (English)",
            "Your voice never leaves this phone",
            63,
        ),
        voice: entry(
            "kokoro",
            SpeechKind::Voice,
            KOKORO_ID,
            "Kokoro",
            "Natural; American and British voices, on this phone",
            86,
        ),
    }
}

fn entry(
    key: &str,
    kind: SpeechKind,
    model_id: &str,
    label: &str,
    hint: &str,
    approx_mb: u32,
) -> CatalogEntry {
    CatalogEntry {
        key: key.to_owned(),
        kind,
        model_id: model_id.to_owned(),
        label: label.to_owned(),
        hint: hint.to_owned(),
        approx_mb,
        english_only: true,
        sample_rate_hz: None,
        engine: SttEngine::Openai,
    }
}

struct DeviceMeasure {
    hearing: Arc<DeviceHearing>,
    voice: Arc<DeviceVoice>,
}

#[async_trait]
impl SpeechMeasure for DeviceMeasure {
    fn unload(&self) {
        self.hearing.unload();
        self.voice.unload();
    }

    async fn load(&self, voice: &str) -> Result<LoadTimes, SpeechError> {
        let (hearing, engine) = (Arc::clone(&self.hearing), Arc::clone(&self.voice));
        let voice = voice.to_owned();
        tokio::task::spawn_blocking(move || {
            Ok(LoadTimes {
                voice: timed(|| engine.load(&voice))?,
                recognition: timed(|| hearing.load())?,
            })
        })
        .await
        .unwrap_or_else(|panic| Err(EngineError::Crashed(panic)))
        .map_err(SpeechError::from)
    }

    fn for_hearing(&self, spoken: &[u8]) -> Vec<u8> {
        pcm16(&to_16_khz(&floats(spoken))).into()
    }
}

fn timed(load: impl FnOnce() -> Result<(), EngineError>) -> Result<Duration, EngineError> {
    let started = Instant::now();
    load()?;
    Ok(started.elapsed())
}

struct DeviceModels;

#[async_trait]
impl SpeechModelServer for DeviceModels {
    async fn is_speaches(&self) -> bool {
        false
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        Ok([RECOGNIZER_ID, KOKORO_ID].map(str::to_owned).into())
    }

    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        Ok(if model_id == KOKORO_ID {
            VOICES.clone()
        } else {
            Vec::new()
        })
    }

    async fn unload(&self, _model_id: &str) -> Result<(), SpeechError> {
        Ok(())
    }
}
