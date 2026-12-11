//! Speech-to-text over the OpenAI-compatible `/audio/transcriptions` API: Speaches, or any
//! compatible server, asked as the `openai` SDK asked it, and never twice.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use url::Url;
use vt_contracts::speech::ModelStatus;
use vt_contracts::validate::python_strip;

use super::http_client::{successful_once, transport_error, trimmed};
use super::openai_models::model_status;
use super::provider_errors::{connection_failed, python_json_body, sdk_error};
use crate::domain::speech::SpeechError;
use crate::ports::speech::SpeechToText;

/// The learner practises English: telling Whisper skips language detection.
pub const LANGUAGE: &str = "en";

/// Local Speaches needs no key; the SDK sent this one.
const NO_KEY: &str = "none";

pub struct OpenAiSpeechToText {
    http: reqwest::Client,
    base_url: Url,
}

impl OpenAiSpeechToText {
    /// `http` should be [`super::http_client::long_answers`]: a transcription waits as long as
    /// its own timeout says.
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: Url) -> Self {
        Self { http, base_url }
    }
}

/// The WAV part every transcription sends.
pub(crate) fn wav_part(wav: Vec<u8>) -> Part {
    Part::bytes(wav)
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .expect("audio/wav is a valid media type")
}

#[async_trait]
impl SpeechToText for OpenAiSpeechToText {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        let base = trimmed(&self.base_url);
        let form = Form::new()
            .text("model", model.to_owned())
            .text("language", LANGUAGE)
            .text("response_format", "json")
            .part("file", wav_part(wav));
        let request = self
            .http
            .post(format!("{base}/audio/transcriptions"))
            .bearer_auth(NO_KEY)
            .header("accept", "application/json")
            .multipart(form)
            .timeout(timeout);
        let response = successful_once(request, &base)
            .await
            .map_err(|refusal| SpeechError::Provider(sdk_error(refusal, Some(NO_KEY))))?;
        let text = response
            .text()
            .await
            .map_err(|error| SpeechError::Provider(transport_error(&error, &base)))?;
        // Python crashed on an answer without a text (the SDK built its result unchecked); as
        // milestone 1 ruled for a model list that is no JSON, it reads as no answer.
        match python_json_body(&text) {
            Some(Value::Object(answer)) => match answer.get("text") {
                Some(Value::String(text)) => Ok(python_strip(text).to_owned()),
                _ => Err(SpeechError::Provider(connection_failed(&base))),
            },
            _ => Err(SpeechError::Provider(connection_failed(&base))),
        }
    }

    async fn status(&self, model: &str) -> ModelStatus {
        model_status(&self.http, &self.base_url, NO_KEY, model).await
    }
}
