//! The learner's voice recognized on the phone. Nothing of it leaves the device.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use vt_api::domain::speech::SpeechError;
use vt_api::ports::speech::SpeechToText;
use vt_contracts::audio::INPUT_SAMPLE_RATE_HZ;
use vt_contracts::speech::ModelStatus;

use crate::lazy::Lazy;
use crate::moonshine::Moonshine;
use crate::pauses::cut_at_pauses;
use crate::{EngineError, ModelSource, Recognizer, ready};

/// The model's id in the api's speech settings.
pub const RECOGNIZER_ID: &str = "device/moonshine-base";

/// 30 ms: the stretch whose loudness tells a voice from silence.
const LOUDNESS_FRAME: usize = INPUT_SAMPLE_RATE_HZ * 30 / 1000;
/// How far apart those stretches start.
const LOUDNESS_STEP: usize = LOUDNESS_FRAME / 3;

/// -55 dBFS as a mean square. A recognizer makes words up from anything quieter.
const SILENCE: f32 = 3.162_277_7e-6;

/// The learner's voice to text, for `vt-api`. Cheap until the first turn, which loads the model.
pub struct DeviceHearing {
    recognizer: Arc<Lazy<dyn Recognizer>>,
    max_s: f32,
}

impl DeviceHearing {
    /// The app's recognizer, from `source`.
    #[must_use]
    pub fn new(source: Arc<dyn ModelSource>) -> Self {
        Self::with_engine(Moonshine::MAX_S, move || {
            Ok(Arc::new(Moonshine::load(&*source, "moonshine-base")?))
        })
    }

    /// The recognizer `load` gives, asked for at the first turn, and again after a failure. It
    /// hears at most `max_s` seconds at once.
    pub fn with_engine<F>(max_s: f32, load: F) -> Self
    where
        F: Fn() -> Result<Arc<dyn Recognizer>, EngineError> + Send + Sync + 'static,
    {
        Self {
            recognizer: Arc::new(Lazy::new(load)),
            max_s,
        }
    }
}

impl DeviceHearing {
    /// Loads the model. It blocks.
    ///
    /// # Errors
    /// A file could not be read, or is not a model.
    pub fn load(&self) -> Result<(), EngineError> {
        self.recognizer.get().map(drop)
    }

    /// Frees the model; the next turn loads it again.
    pub fn unload(&self) {
        self.recognizer.unload();
    }
}

/// Tells the recognizer to stop when the turn's future ends, however it ends.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[async_trait]
impl SpeechToText for DeviceHearing {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        _model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        let stop = StopOnDrop(Arc::default());
        let stopped = Arc::clone(&stop.0);
        let recognizer = Arc::clone(&self.recognizer);
        let max_s = self.max_s;
        let work = tokio::task::spawn_blocking(move || hear(&wav, &recognizer, max_s, &stopped));
        let heard = match tokio::time::timeout(timeout, work).await {
            Ok(Ok(heard)) => heard,
            Ok(Err(panic)) => Err(EngineError::Crashed(panic)),
            Err(_) => Err(EngineError::TimedOut),
        };
        heard.map_err(|error| {
            tracing::warn!(%error, "the phone's speech recognition failed");
            error.into()
        })
    }

    async fn status(&self, _model: &str) -> ModelStatus {
        ready(RECOGNIZER_ID)
    }
}

fn hear(
    wav: &[u8],
    recognizer: &Lazy<dyn Recognizer>,
    max_s: f32,
    stop: &AtomicBool,
) -> Result<String, EngineError> {
    let samples = samples(wav)?;
    let mut text = String::new();
    // A turn may hold long silences: each part is judged on its own.
    for part in cut_at_pauses(&samples, max_s) {
        let part = &samples[part];
        if is_silent(part) {
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            return Err(EngineError::Stopped);
        }
        let said = recognizer.get()?.transcribe(part, stop)?;
        let said = said.trim();
        if !text.is_empty() && !said.is_empty() {
            text.push(' ');
        }
        text.push_str(said);
    }
    Ok(text)
}

fn is_silent(samples: &[f32]) -> bool {
    (0..samples.len()).step_by(LOUDNESS_STEP).all(|start| {
        let end = samples.len().min(start + LOUDNESS_FRAME);
        let frame = &samples[start..end];
        #[allow(clippy::cast_precision_loss, reason = "480 samples")]
        let length = frame.len() as f32;
        frame.iter().map(|sample| sample * sample).sum::<f32>() / length < SILENCE
    })
}

/// The samples of a turn, from the one WAV the api writes: 16 kHz mono PCM16 behind a 44-byte
/// header (`vt_api::domain::audio::to_wav`).
fn samples(wav: &[u8]) -> Result<Vec<f32>, EngineError> {
    pcm(wav)
        .ok_or_else(|| EngineError::Model("the turn is not 16 kHz mono PCM16 WAV".to_owned()))
        .map(floats)
}

/// PCM16 little-endian as samples from -1 to 1.
pub(crate) fn floats(pcm: &[u8]) -> Vec<f32> {
    pcm.as_chunks()
        .0
        .iter()
        .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32_768.0)
        .collect()
}

fn pcm(wav: &[u8]) -> Option<&[u8]> {
    let (header, rest) = wav.split_at_checked(44)?;
    let u16_at = |at| u16::from_le_bytes([header[at], header[at + 1]]);
    let u32_at =
        |at| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let expected = header.starts_with(b"RIFF")
        && &header[8..16] == b"WAVEfmt "
        && u32_at(16) == 16
        && u16_at(20) == 1
        && u16_at(22) == 1
        && usize::try_from(u32_at(24)) == Ok(INPUT_SAMPLE_RATE_HZ)
        && u16_at(34) == 16
        && &header[36..40] == b"data";
    let size = usize::try_from(u32_at(40)).ok()?;
    if expected { rest.get(..size) } else { None }
}
