//! The phone's own voice and hearing, behind `vt-api`'s speech ports: Kokoro speaks and a small
//! recognizer listens, both on the phone's processor through `RTen`, with nothing sent anywhere.
//!
//! Only the phone app and the measurement (`examples/measure/`) link this crate.

pub mod chunks;
pub mod hearing;
pub mod kokoro;
mod lazy;
pub mod models;
pub mod moonshine;
pub mod pauses;
pub mod phonemes;
pub mod resample;
pub mod seq2seq;
mod source;
pub mod tokens;
pub mod voice;
pub mod wer;

use std::io;
use std::sync::atomic::AtomicBool;

use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::SpeechError;
use vt_contracts::speech::ModelStatus;

pub use source::{Folder, ModelSource};

/// Why an engine could not load or run.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// A model's file could not be read.
    #[error("A speech model could not be read: {0}")]
    Read(#[from] io::Error),
    /// A file is not what the engine expects, or the model failed on this input.
    #[error("The speech model failed: {0}")]
    Model(String),
    /// A panic, whose text says nothing to a learner.
    #[error("The speech model crashed")]
    Crashed(#[source] tokio::task::JoinError),
    #[error("The speech model took too long")]
    TimedOut,
    /// Its caller gave up on it.
    #[error("The speech model was stopped")]
    Stopped,
}

/// A voice engine.
pub trait Speaker: Send + Sync {
    /// `phonemes` (misaki's, within Kokoro's context) said by `voice`: samples at 24 kHz.
    ///
    /// # Errors
    /// The voice is unknown, or the model failed.
    fn speak(&self, phonemes: &str, voice: &str, speed: f32) -> Result<Vec<f32>, EngineError>;
}

/// A speech recognition engine.
pub trait Recognizer: Send + Sync {
    /// The English said in `samples` (16 kHz mono, within the model's window). It looks at `stop`
    /// before each token.
    ///
    /// # Errors
    /// `stop` was set, or the model failed.
    fn transcribe(&self, samples: &[f32], stop: &AtomicBool) -> Result<String, EngineError>;
}

/// The call shows the message and goes on. Never `EngineUnreachable`: that one moves a
/// conversation to another engine, and the phone has no other.
impl From<EngineError> for SpeechError {
    fn from(error: EngineError) -> Self {
        Self::Provider(ProviderError {
            reason: ProviderErrorReason::Unavailable,
            message: error.to_string(),
        })
    }
}

/// The models are part of the app, so they are always there, loaded or not.
fn ready(model: &str) -> ModelStatus {
    ModelStatus {
        base_url: String::new(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

/// What went wrong in the model or its files, as an [`EngineError`].
pub fn model_error(error: impl std::fmt::Display) -> EngineError {
    EngineError::Model(error.to_string())
}
