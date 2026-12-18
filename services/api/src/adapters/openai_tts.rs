//! Text-to-speech over the OpenAI-compatible `/audio/speech` API: Kokoro in Speaches, the
//! llama.cpp router in local mode, or any compatible server that streams raw PCM, asked as the
//! `openai` SDK's streaming response asked it, and never twice.

use std::collections::BTreeMap;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{self, BoxStream, Stream, StreamExt as _};
use serde_json::{Map, Value, json};
use url::Url;
use vt_contracts::audio::SAMPLE_WIDTH_BYTES;
use vt_contracts::speech::ModelStatus;

use super::http_client::{successful_once, transport_error, trimmed};
use super::openai_models::model_status;
use super::provider_errors::sdk_error;
use crate::domain::speech::{SpeechError, VoiceChoice};
use crate::ports::speech::TextToSpeech;

/// Local mode's options (the llama.cpp router): `extra_body` asks for streamed audio,
/// `speed_factor` keeps the learner's speed at Speaches' pace, and `model_aliases` maps a
/// catalog id to the router's model name. The default is services mode's: none of them.
#[derive(Debug, Clone)]
pub struct TtsOptions {
    pub extra_body: Map<String, Value>,
    pub speed_factor: f64,
    pub model_aliases: BTreeMap<String, String>,
}

impl Default for TtsOptions {
    fn default() -> Self {
        Self {
            extra_body: Map::new(),
            speed_factor: 1.0,
            model_aliases: BTreeMap::new(),
        }
    }
}

pub struct OpenAiTextToSpeech {
    http: reqwest::Client,
    base_url: Url,
    api_key: String,
    options: TtsOptions,
}

impl OpenAiTextToSpeech {
    /// `api_key` is `none` for Speaches and the router's key in local mode; it never reaches a
    /// message (Python's did, when the router echoed it).
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: Url, api_key: String, options: TtsOptions) -> Self {
        Self {
            http,
            base_url,
            api_key,
            options,
        }
    }

    fn server_model<'a>(&'a self, model: &'a str) -> &'a str {
        self.options
            .model_aliases
            .get(model)
            .map_or(model, String::as_str)
    }

    /// The SDK's body: `extra_body` over it, Piper's `sample_rate` over that.
    fn body(&self, text: &str, voice: &VoiceChoice) -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("model".to_owned(), json!(self.server_model(&voice.model)));
        body.insert("input".to_owned(), json!(text));
        body.insert("voice".to_owned(), json!(voice.voice));
        body.insert("response_format".to_owned(), json!("pcm"));
        body.insert(
            "speed".to_owned(),
            json!(voice.speed * self.options.speed_factor),
        );
        let mut extra = self.options.extra_body.clone();
        if let Some(rate) = voice.sample_rate_hz.filter(|rate| *rate != 0) {
            extra.insert("sample_rate".to_owned(), json!(rate));
        }
        body.extend(extra);
        body
    }
}

#[async_trait]
impl TextToSpeech for OpenAiTextToSpeech {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        let base = trimmed(&self.base_url);
        let key = self.api_key.clone();
        let request = self
            .http
            .post(format!("{base}/audio/speech"))
            .bearer_auth(&self.api_key)
            .header("accept", "application/octet-stream")
            .json(&self.body(text, voice));
        let answer = async move {
            successful_once(request, &base)
                .await
                .map(|response| whole_samples(response.bytes_stream(), base))
                .map_err(|refusal| SpeechError::Provider(sdk_error(refusal, Some(&key))))
        };
        stream::once(answer)
            .flat_map(|answer| match answer {
                Ok(samples) => samples.boxed(),
                Err(error) => stream::once(async { Err(error) }).boxed(),
            })
            .boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        model_status(
            &self.http,
            &self.base_url,
            &self.api_key,
            self.server_model(model),
        )
        .await
    }
}

/// The audio in chunks of whole samples: HTTP chunks can split a sample, so an odd byte waits
/// for the next chunk (and a last one is dropped). A connection that breaks off ends the
/// stream with its error, after the audio so far.
fn whole_samples(
    chunks: impl Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
    base: String,
) -> impl Stream<Item = Result<Bytes, SpeechError>> + Send + 'static {
    let state = (Box::pin(chunks), Vec::new(), false);
    stream::unfold(state, move |(mut chunks, mut pending, done)| {
        let base = base.clone();
        async move {
            if done {
                return None;
            }
            loop {
                match chunks.next().await {
                    None => return None,
                    Some(Err(error)) => {
                        let error = SpeechError::Provider(transport_error(&error, &base));
                        return Some((Err(error), (chunks, pending, true)));
                    }
                    Some(Ok(chunk)) => {
                        pending.extend_from_slice(&chunk);
                        let whole = pending.len() - pending.len() % SAMPLE_WIDTH_BYTES;
                        if whole > 0 {
                            let rest = pending.split_off(whole);
                            let samples = Bytes::from(std::mem::replace(&mut pending, rest));
                            return Some((Ok(samples), (chunks, pending, false)));
                        }
                    }
                }
            }
        }
    })
}
