//! Speech-to-text on a whisper.cpp server (`whisper-server --request-path /v1
//! --inference-path /audio/transcriptions`), which holds one model in GPU memory at a time.
//!
//! `POST /load` swaps the model; loads and inference share one mutex on the server, so the
//! adapter serialises them too, and one lock spans a transcription and the load before it. No
//! route says which model the server holds, and a restart brings back its startup model, so
//! `load`, called when a conversation starts, always asks the server; a transcription loads only
//! when its model differs from the last one loaded.
//!
//! A model file that exists but does not load makes the server exit, which drops the connection,
//! so any failure forgets the loaded model. A dropped connection is also how a pooled keep-alive
//! connection fails once the server closed it, against a healthy server: such a request is sent
//! once more, at once, before the GPU counts as gone. A refused one is not: nothing listens.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::multipart::Form;
use reqwest::{Response, StatusCode};
use tokio::sync::Mutex;
use url::Url;
use vt_contracts::python::PyValue;
use vt_contracts::speech::ModelStatus;
use vt_contracts::validate::python_strip;

use super::http_client::{into_base, without_final_slashes};
use super::openai_stt::{LANGUAGE, wav_part};
use super::provider_errors::{connection_failed, from_status, timed_out};
use super::python_json;
use crate::domain::llm::{ProviderError, ProviderErrorReason};
use crate::domain::speech::SpeechError;
use crate::ports::speech::{GpuSpeechToText, SpeechToText};

/// Seconds to connect: nothing answers on the port sooner means the server is not running.
pub const CONNECT_TIMEOUT_S: u64 = 3;
/// Seconds the health check waits.
pub const HEALTH_TIMEOUT_S: u64 = 3;
/// Seconds a model load may take.
pub const LOAD_TIMEOUT_S: u64 = 120;

pub struct WhisperCppSpeechToText {
    http: reqwest::Client,
    base: String,
    models_root: String,
    /// The model last loaded; held for a load and the transcription after it.
    loaded: Mutex<Option<String>>,
}

impl WhisperCppSpeechToText {
    /// `http` should be [`super::http_client::long_answers`] with [`CONNECT_TIMEOUT_S`]: each
    /// request carries its own total timeout. `models_root` is the models folder as the server
    /// sees it; model paths are relative to it.
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: Url, models_root: String) -> Self {
        Self {
            http,
            base: into_base(base_url),
            models_root: without_final_slashes(models_root),
            loaded: Mutex::new(None),
        }
    }

    fn unreachable(&self) -> SpeechError {
        SpeechError::EngineUnreachable {
            base_url: self.base.clone(),
        }
    }

    /// Loads `model`, the lock held: forgotten first, remembered once loaded.
    async fn load_locked(
        &self,
        loaded: &mut Option<String>,
        model: &str,
    ) -> Result<(), SpeechError> {
        *loaded = None;
        let path = format!("{}/{model}", self.models_root);
        self.send(loaded, "/load", Duration::from_secs(LOAD_TIMEOUT_S), || {
            Form::new().text("model", path.clone())
        })
        .await?;
        *loaded = Some(model.to_owned());
        Ok(())
    }

    /// POSTs a form and reads the whole answer, once more when the connection drops; forgets the
    /// loaded model on any failure.
    async fn send(
        &self,
        loaded: &mut Option<String>,
        path: &str,
        timeout: Duration,
        form: impl Fn() -> Form,
    ) -> Result<String, SpeechError> {
        let url = format!("{}{path}", self.base);
        let attempt = || async {
            let response = self
                .http
                .post(&url)
                .multipart(form())
                .timeout(timeout)
                .send()
                .await?;
            let status = response.status();
            Ok::<_, reqwest::Error>((status, response.text().await?))
        };
        let answer = match attempt().await {
            Err(error) if dropped(&error) => attempt().await,
            other => other,
        };
        let failure = match answer {
            Ok((status, text)) if !is_error(status) => return Ok(text),
            Ok((status, text)) => {
                SpeechError::Provider(from_status(status.as_u16(), &error_text(&text), None))
            }
            Err(error) if error.is_connect() || dropped(&error) => self.unreachable(),
            Err(error) if error.is_timeout() => SpeechError::Provider(timed_out(&self.base)),
            Err(_) => SpeechError::Provider(connection_failed(&self.base)),
        };
        *loaded = None;
        Err(failure)
    }

    async fn health(&self) -> Result<Response, reqwest::Error> {
        self.http
            .get(format!("{}/health", self.base))
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_S))
            .send()
            .await
    }
}

/// The connection broke after it was made: closed with no answer, or in the middle of one.
fn dropped(error: &reqwest::Error) -> bool {
    !error.is_connect()
        && !error.is_timeout()
        && (error.is_request() || error.is_body() || error.is_decode())
}

fn is_error(status: StatusCode) -> bool {
    status.is_client_error() || status.is_server_error()
}

/// The server's `{"error": ...}` as Python's `str()` prints it, or the raw body (a 500 may be
/// plain text).
fn error_text(text: &str) -> String {
    match python_json::loads(text)
        .as_ref()
        .and_then(|body| field(body, "error"))
    {
        Some(error) => python_json::str_of(error),
        None => text.to_owned(),
    }
}

/// A key of a parsed object (the last value of a repeated one, as Python's dict keeps).
fn field<'a>(value: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    let PyValue::Dict(entries) = value else {
        return None;
    };
    let key: Vec<u32> = key.chars().map(u32::from).collect();
    entries
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

/// What whisper.cpp writes for silence or noise instead of words, `[BLANK_AUDIO]`,
/// `[ Silence ]`, `(music)`, `♪`, removed: Python's `\[[^\]]*\]|\([^)]*\)|[♩♪♫♬]`.
fn without_annotations(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut kept = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let closing = match chars[at] {
            '[' => Some(']'),
            '(' => Some(')'),
            _ => None,
        };
        if let Some(closing) = closing
            && let Some(length) = chars[at + 1..].iter().position(|&c| c == closing)
        {
            at += length + 2;
            continue;
        }
        if !matches!(chars[at], '♩' | '♪' | '♫' | '♬') {
            kept.push(chars[at]);
        }
        at += 1;
    }
    kept
}

#[async_trait]
impl SpeechToText for WhisperCppSpeechToText {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        let text = {
            let mut loaded = self.loaded.lock().await;
            if loaded.as_deref() != Some(model) {
                self.load_locked(&mut loaded, model).await?;
            }
            self.send(&mut loaded, "/audio/transcriptions", timeout, || {
                Form::new()
                    .text("response_format", "json")
                    .text("language", LANGUAGE)
                    .part("file", wav_part(wav.clone()))
            })
            .await?
        };
        let Some(said) = python_json::loads(&text)
            .as_ref()
            .and_then(|answer| field(answer, "text"))
            .map(python_json::str_of)
        else {
            return Err(SpeechError::Provider(ProviderError {
                reason: ProviderErrorReason::BadRequest,
                message: format!("{} did not answer like whisper.cpp.", self.base),
            }));
        };
        let said = python_strip(&said);
        // Annotations alone are no speech: "", which the session reports as `no_speech`.
        if python_strip(&without_annotations(said)).is_empty() {
            Ok(String::new())
        } else {
            Ok(said.to_owned())
        }
    }

    /// Never fails. whisper.cpp cannot say which model it holds, so `model_ready` only means it
    /// is not busy loading one.
    async fn status(&self, model: &str) -> ModelStatus {
        let status = ModelStatus {
            base_url: self.base.clone(),
            model: model.to_owned(),
            reachable: false,
            model_ready: false,
            detail: None,
        };
        let answer = match self.health().await {
            Ok(response) => {
                let code = response.status();
                response.text().await.map(|text| (code, text))
            }
            Err(error) => Err(error),
        };
        let detail = match answer {
            Ok((code, _)) if code == StatusCode::OK => {
                return ModelStatus {
                    reachable: true,
                    model_ready: true,
                    ..status
                };
            }
            Ok((code, _)) if code == StatusCode::SERVICE_UNAVAILABLE => {
                return ModelStatus {
                    reachable: true,
                    detail: Some("whisper.cpp is loading a model.".to_owned()),
                    ..status
                };
            }
            Ok((code, text)) => from_status(code.as_u16(), &text, None).message,
            Err(error) if error.is_connect() || dropped(&error) => {
                format!("Could not connect to {}.", self.base)
            }
            Err(error) if error.is_timeout() => timed_out(&self.base).message,
            Err(_) => connection_failed(&self.base).message,
        };
        ModelStatus {
            detail: Some(detail),
            ..status
        }
    }
}

#[async_trait]
impl GpuSpeechToText for WhisperCppSpeechToText {
    /// 503 means it is loading a model, which still means it is running. The whole answer is
    /// read, as httpx read it: one cut off is no answer.
    async fn running(&self) -> bool {
        let Ok(response) = self.health().await else {
            return false;
        };
        let status = response.status();
        response.bytes().await.is_ok()
            && matches!(status, StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE)
    }

    /// Always asks the server, even for the model last loaded.
    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        let mut loaded = self.loaded.lock().await;
        self.load_locked(&mut loaded, model).await
    }
}
