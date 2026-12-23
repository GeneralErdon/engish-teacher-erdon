//! The tutor's voice on the phone: Kokoro, one chunk of the reply at a time, so the first words
//! are heard while the rest is computed.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use loqui_g2p::{Dialect, G2p, OovFallback};
use tokio::sync::mpsc;
use vt_api::domain::speech::{SpeechError, VoiceChoice};
use vt_api::ports::speech::TextToSpeech;
use vt_contracts::speech::{Accent, Gender, ModelStatus, Voice};

use crate::chunks::{chunks, within_limit};
use crate::kokoro::Kokoro;
use crate::lazy::Lazy;
use crate::phonemes::has_sound;
use crate::{EngineError, ModelSource, Speaker, model_error, ready};

/// The model's id in the api's speech settings.
pub const KOKORO_ID: &str = "device/kokoro";

/// Kokoro's English voices. Each one's style file is in the app, `kokoro/voices/<id>.bin`.
pub static VOICES: LazyLock<Vec<Voice>> = LazyLock::new(|| {
    [
        "af_heart",
        "af_alloy",
        "af_aoede",
        "af_bella",
        "af_jessica",
        "af_kore",
        "af_nicole",
        "af_nova",
        "af_river",
        "af_sarah",
        "af_sky",
        "am_adam",
        "am_echo",
        "am_eric",
        "am_fenrir",
        "am_liam",
        "am_michael",
        "am_onyx",
        "am_puck",
        "am_santa",
        "bf_alice",
        "bf_emma",
        "bf_isabella",
        "bf_lily",
        "bm_daniel",
        "bm_fable",
        "bm_george",
        "bm_lewis",
    ]
    .into_iter()
    .map(|id| Voice {
        id: id.to_owned(),
        name: name(id),
        accent: Some(match dialect(id) {
            Dialect::American => Accent::American,
            Dialect::British => Accent::British,
        }),
        gender: Some(if id[1..].starts_with('f') {
            Gender::Female
        } else {
            Gender::Male
        }),
    })
    .collect()
});

/// "Heart" for `af_heart`.
fn name(id: &str) -> String {
    let mut name = id[3..].to_owned();
    name[..1].make_ascii_uppercase();
    name
}

fn dialect(voice: &str) -> Dialect {
    Dialect::for_kokoro_voice(voice).unwrap_or(Dialect::American)
}

/// The tutor's voice, for `vt-api`. Cheap until the first reply, which loads the model.
pub struct DeviceVoice {
    engine: Arc<Engine>,
}

struct Engine {
    speaker: Lazy<dyn Speaker>,
    american: Lazy<G2p>,
    british: Lazy<G2p>,
    /// Held for one chunk at a time: two at once would each take twice as long, and the memory of
    /// both.
    computing: Mutex<()>,
}

impl DeviceVoice {
    /// Kokoro from `source`.
    #[must_use]
    pub fn new(source: Arc<dyn ModelSource>) -> Self {
        Self::with_engine(move || Ok(Arc::new(Kokoro::load(&source)?)))
    }

    /// The voice `load` gives, asked for at the first reply, and again after a failure.
    pub fn with_engine<F>(load: F) -> Self
    where
        F: Fn() -> Result<Arc<dyn Speaker>, EngineError> + Send + Sync + 'static,
    {
        Self {
            engine: Arc::new(Engine {
                speaker: Lazy::new(load),
                american: Lazy::new(|| phonemizer(Dialect::American)),
                british: Lazy::new(|| phonemizer(Dialect::British)),
                computing: Mutex::new(()),
            }),
        }
    }
}

impl DeviceVoice {
    /// Loads the model and what `voice` needs to speak. It blocks.
    ///
    /// # Errors
    /// A file could not be read, or is not a model.
    pub fn load(&self, voice: &str) -> Result<(), EngineError> {
        self.engine.speaker.get()?;
        self.engine.phonemizer(voice)?;
        Ok(())
    }

    /// Frees the model; the next reply loads it again.
    pub fn unload(&self) {
        self.engine.speaker.unload();
        self.engine.american.unload();
        self.engine.british.unload();
    }
}

fn phonemizer(dialect: Dialect) -> Result<Arc<G2p>, EngineError> {
    G2p::new(dialect, OovFallback::Neural)
        .map(Arc::new)
        .map_err(model_error)
}

type Audio = Result<Bytes, SpeechError>;

impl Engine {
    fn phonemizer(&self, voice: &str) -> Result<Arc<G2p>, EngineError> {
        match dialect(voice) {
            Dialect::American => self.american.get(),
            Dialect::British => self.british.get(),
        }
    }

    /// Says `text` into `audio`, until it ends or nobody listens.
    fn say(
        &self,
        text: &str,
        voice: &VoiceChoice,
        audio: &mpsc::Sender<Audio>,
    ) -> Result<(), EngineError> {
        let speaker = self.speaker.get()?;
        let g2p = self.phonemizer(&voice.voice)?;
        #[allow(clippy::cast_possible_truncation, reason = "a speed around 1")]
        let speed = voice.speed as f32;
        for chunk in chunks(text) {
            let phonemes = phonemes(&g2p, chunk);
            for part in within_limit(&phonemes) {
                if !has_sound(part) {
                    continue;
                }
                let samples = {
                    let _one = self
                        .computing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if audio.is_closed() {
                        return Ok(());
                    }
                    speaker.speak(part, &voice.voice, speed)?
                };
                if audio.blocking_send(Ok(pcm16(&samples))).is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// `text` as Kokoro's own pipeline phonemizes it: a word nothing can pronounce is silent.
fn phonemes(g2p: &G2p, text: &str) -> String {
    let mut phonemes = String::new();
    for token in g2p.tokens(text) {
        phonemes.push_str(&token.phonemes);
        if token.whitespace {
            phonemes.push(' ');
        }
    }
    phonemes
}

pub(crate) fn pcm16(samples: &[f32]) -> Bytes {
    samples
        .iter()
        .flat_map(|sample| {
            #[allow(clippy::cast_possible_truncation, reason = "clamped to 16 bits")]
            let sample = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            sample.to_le_bytes()
        })
        .collect()
}

#[async_trait]
impl TextToSpeech for DeviceVoice {
    fn synthesize(&self, text: &str, voice: &VoiceChoice) -> BoxStream<'static, Audio> {
        // One chunk waits while the next is computed.
        let (audio, heard) = mpsc::channel(1);
        let engine = Arc::clone(&self.engine);
        let (text, voice) = (text.to_owned(), voice.clone());
        let worker = tokio::task::spawn_blocking(move || {
            if let Err(error) = engine.say(&text, &voice, &audio) {
                tracing::warn!(%error, "the phone's voice failed");
                // Nobody left to tell when it fails.
                let _ = audio.blocking_send(Err(error.into()));
            }
        });
        // The worker's end closes the channel; then its panic, if it had one, ends the reply.
        let chunks = stream::unfold(heard, |mut heard| async move {
            Some((heard.recv().await?, heard))
        });
        let failure = stream::once(worker).filter_map(|ended| async move {
            ended
                .err()
                .map(|panic| Err(EngineError::Crashed(panic).into()))
        });
        chunks.chain(failure).boxed()
    }

    async fn status(&self, _model: &str) -> ModelStatus {
        ready(KOKORO_ID)
    }
}
