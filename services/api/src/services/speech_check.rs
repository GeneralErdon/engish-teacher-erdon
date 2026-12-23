//! The phone's speed check: how long its own voice and recognizer take, on the phone itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use vt_contracts::audio::{INPUT_SAMPLE_RATE_HZ, OUTPUT_SAMPLE_RATE_HZ, SAMPLE_WIDTH_BYTES};
use vt_contracts::speech::{HeardSpeech, SpeechCheck};

use crate::domain::audio::to_wav;
use crate::domain::speech::{SpeechError, SpeechSettingsError, VoiceChoice};
use crate::ports::speech::{SpeechMeasure, SpeechToText, TextToSpeech};
use crate::services::speech::{SpeechService, SpeechServiceError};

/// About five seconds of speech, in the two sentences of a usual reply.
const CHECK_TEXT: &str =
    "That sounds like a lovely weekend. What did you enjoy the most about the trip?";

const RECOGNITION_TIMEOUT: Duration = Duration::from_secs(60);

pub struct SpeechCheckService {
    stt: Arc<dyn SpeechToText>,
    tts: Arc<dyn TextToSpeech>,
    measure: Arc<dyn SpeechMeasure>,
    /// Knows the voice the learner chose.
    speech: Arc<SpeechService>,
    recognizer: String,
    /// Held by the check that runs.
    running: tokio::sync::Mutex<()>,
}

impl SpeechCheckService {
    #[must_use]
    pub fn new(
        stt: Arc<dyn SpeechToText>,
        tts: Arc<dyn TextToSpeech>,
        measure: Arc<dyn SpeechMeasure>,
        speech: Arc<SpeechService>,
        recognizer: String,
    ) -> Self {
        Self {
            stt,
            tts,
            measure,
            speech,
            recognizer,
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// Loads both models again, says a fixed text in the learner's voice and recognizes it.
    ///
    /// # Errors
    /// `Settings` 409 while another check runs, 502 when a model fails; the settings' store.
    pub async fn check(&self) -> Result<SpeechCheck, SpeechServiceError> {
        let _running = self.start()?;
        let settings = self.speech.view().await?;
        let voice = VoiceChoice {
            model: settings.tts_model,
            voice: settings.tts_voice,
            speed: 1.0,
            sample_rate_hz: None,
        };
        self.measure.unload();
        let loaded = self
            .measure
            .load(&voice.voice)
            .await
            .map_err(|error| failed(&error))?;

        let started = Instant::now();
        let mut first = None;
        let mut spoken = Vec::new();
        let mut chunks = self.tts.synthesize(CHECK_TEXT, &voice);
        while let Some(chunk) = chunks.next().await {
            first.get_or_insert_with(|| started.elapsed());
            spoken.extend_from_slice(&chunk.map_err(|error| failed(&error))?);
        }
        let speaking = started.elapsed();
        let clip_s = seconds(spoken.len(), OUTPUT_SAMPLE_RATE_HZ);

        let clip = self.measure.for_hearing(&spoken);
        let started = Instant::now();
        let heard = self.recognize(&clip).await?;
        let recognition = started.elapsed();
        Ok(SpeechCheck {
            voice_load_ms: millis(loaded.voice),
            first_audio_ms: millis(first.unwrap_or(speaking)),
            voice_real_time_factor: if clip_s > 0.0 {
                speaking.as_secs_f64() / clip_s
            } else {
                0.0
            },
            recognition_load_ms: millis(loaded.recognition),
            recognition_ms: millis(recognition),
            clip_s,
            heard,
            resident_mb: resident_mb(),
        })
    }

    /// What the recognizer hears in `pcm`, sent as a conversation sends the microphone: PCM16
    /// mono at 16 kHz.
    ///
    /// # Errors
    /// `Settings` 409 while a check runs, 502 when the recognizer fails.
    pub async fn heard(&self, pcm: &[u8]) -> Result<HeardSpeech, SpeechServiceError> {
        let _running = self.start()?;
        let text = self.recognize(pcm).await?;
        Ok(HeardSpeech { text })
    }

    /// One at a time: two at once would slow each other down.
    fn start(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, SpeechSettingsError> {
        self.running.try_lock().map_err(|_| SpeechSettingsError {
            status: 409,
            message: "The speed check is already running.".to_owned(),
        })
    }

    async fn recognize(&self, pcm: &[u8]) -> Result<String, SpeechServiceError> {
        #[allow(clippy::cast_possible_truncation, reason = "16 000 Hz")]
        let wav = to_wav(pcm, INPUT_SAMPLE_RATE_HZ as u32);
        self.stt
            .transcribe(wav, &self.recognizer, RECOGNITION_TIMEOUT)
            .await
            .map_err(|error| failed(&error))
    }
}

fn failed(error: &SpeechError) -> SpeechServiceError {
    SpeechSettingsError {
        status: 502,
        message: error.provider_error().message,
    }
    .into()
}

#[allow(clippy::cast_precision_loss, reason = "a few seconds of audio")]
fn seconds(bytes: usize, sample_rate_hz: usize) -> f64 {
    bytes as f64 / (sample_rate_hz * SAMPLE_WIDTH_BYTES) as f64
}

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// This process's memory, as Linux and Android tell it.
fn resident_mb() -> Option<i64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let resident = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kilobytes: i64 = resident.split_whitespace().next()?.parse().ok()?;
    Some(kilobytes / 1024)
}
