//! The realtime protocol on `/ws/session` (docs/architecture.md, "Realtime protocol").
//!
//! Text frames carry these JSON events; binary frames carry audio: the learner's microphone from
//! the client, the tutor's voice from the server (formats in [`crate::audio`]). Every event has a
//! `type` (the discriminator, on [`ClientEvent`] and [`ServerEvent`]) and a protocol version `v`.

use serde::{Deserialize, Serialize};

use crate::learner::CefrLevel;

pub const PROTOCOL_VERSION: u8 = 1;

fn protocol_version() -> u8 {
    PROTOCOL_VERSION
}

literal_enum! {
    pub enum CorrectionKind {
        Grammar = "grammar",
        Vocabulary = "vocabulary",
        Spelling = "spelling",
        Naturalness = "naturalness",
    }
}

literal_enum! {
    pub enum ErrorCode {
        BadEvent = "bad_event",
        NotStarted = "not_started",
        LlmFailed = "llm_failed",
        SttFailed = "stt_failed",
        TtsFailed = "tts_failed",
        NoSpeech = "no_speech",
        AudioTooShort = "audio_too_short",
        SpeechModelMissing = "speech_model_missing",
        SpeechEngineUnavailable = "speech_engine_unavailable",
        CorrectionsFailed = "corrections_failed",
    }
}

literal_enum! {
    pub enum InputSource { Text = "text", Voice = "voice" }
}

// ---------------------------------------------------------------- client -> server

/// Begin a conversation. Level and explanation language come from the learner profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStart {
    #[serde(default = "protocol_version")]
    pub v: u8,
    #[serde(default)]
    pub topic: Option<String>,
    /// The tutor reads its replies aloud.
    #[serde(default)]
    pub speak: bool,
}

/// Change session options. Applies from the next reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionUpdate {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub speak: bool,
}

/// A typed message from the learner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputText {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub text: String,
}

/// The learner finished speaking: transcribe the audio sent so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputCommit {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

/// Stop the tutor's current reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputInterrupt {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEnd {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientEvent {
    #[serde(rename = "session.start")]
    SessionStart(SessionStart),
    #[serde(rename = "session.update")]
    SessionUpdate(SessionUpdate),
    #[serde(rename = "input.text")]
    InputText(InputText),
    #[serde(rename = "input.commit")]
    InputCommit(InputCommit),
    #[serde(rename = "input.interrupt")]
    InputInterrupt(InputInterrupt),
    #[serde(rename = "session.end")]
    SessionEnd(SessionEnd),
}

// ---------------------------------------------------------------- server -> client

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionReady {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub level: CefrLevel,
    /// Label of the active chat model provider, e.g. "Ollama Cloud".
    pub provider: String,
    pub model: String,
}

/// What the learner said (or typed) in this turn, as the server will use it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptFinal {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub text: String,
    pub source: InputSource,
    /// Speech-to-text time, from the end of speech to this event (voice turns only).
    #[serde(default)]
    pub stt_ms: Option<i64>,
    /// The turn went over the longest-turn setting and was transcribed up to it.
    #[serde(default)]
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantTextDelta {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantTextDone {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    /// The whole reply (what was sent so far, if interrupted).
    pub text: String,
    #[serde(default)]
    pub interrupted: bool,
}

/// The tutor's voice for this reply follows as binary frames: PCM16 little-endian, mono, at
/// `sample_rate`, sentence by sentence as the reply is generated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantAudioStarted {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub sample_rate: i64,
}

/// No more audio for this reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantAudioDone {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionItem {
    pub original: String,
    pub suggestion: String,
    pub kind: CorrectionKind,
    pub explanation: String,
}

/// Feedback on the learner's message. `corrected == text` and no items: nothing to fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub corrected: String,
    pub items: Vec<CorrectionItem>,
    /// From the learner's message to this event.
    pub latency_ms: i64,
}

/// Latency of the tutor's reply, in milliseconds, from the learner's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnMetrics {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    /// Until the tutor's first word; `None` if the reply was empty.
    pub first_token_ms: Option<i64>,
    /// Until the whole reply.
    pub reply_ms: i64,
    /// Until the tutor's voice starts; `None` if the reply was not spoken.
    #[serde(default)]
    pub first_audio_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorEvent {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerEvent {
    #[serde(rename = "session.ready")]
    SessionReady(SessionReady),
    #[serde(rename = "transcript.final")]
    TranscriptFinal(TranscriptFinal),
    #[serde(rename = "assistant.text.delta")]
    AssistantTextDelta(AssistantTextDelta),
    #[serde(rename = "assistant.text.done")]
    AssistantTextDone(AssistantTextDone),
    #[serde(rename = "assistant.audio.started")]
    AssistantAudioStarted(AssistantAudioStarted),
    #[serde(rename = "assistant.audio.done")]
    AssistantAudioDone(AssistantAudioDone),
    #[serde(rename = "correction")]
    Correction(Correction),
    #[serde(rename = "turn.metrics")]
    TurnMetrics(TurnMetrics),
    #[serde(rename = "error")]
    ErrorEvent(ErrorEvent),
}
