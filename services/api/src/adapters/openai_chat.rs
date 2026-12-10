//! The Chat Completions protocol: `OpenAI`, Gemini, Ollama, llama.cpp, LM Studio and any other
//! OpenAI-compatible server, spoken as the official `openai` SDK spoke it.

use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::FutureExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::http_client::{Refusal, successful, transport_error};
use super::provider_errors::{connection_failed, from_status, sdk_status_message};
use super::sse::{Step, Then, text_stream};
use crate::domain::llm::{ChatMessage, ProviderError, Role};
use crate::ports::llm::ChatModel;

/// Added to a local router's error that says a model did not fit.
pub const MEMORY_HINT: &str = "Try a smaller local model in Settings → Language model.";

/// What the local router says when a model is too big: llama.cpp's own errors, and "model
/// name=… failed to load" when the model's instance died while it loaded.
const OUT_OF_MEMORY: [&str; 3] = ["memory", "alloc", "failed to load"];

/// Gemini's model list says `models/gemini-...`; chat requests take the bare id.
const GEMINI_MODEL_PREFIX: &str = "models/";

#[derive(Clone)]
pub struct OpenAiChatModel {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    memory_hint: bool,
}

impl OpenAiChatModel {
    /// `api_key` as sent (`none` without one). `memory_hint`: this is the local router, where a
    /// model that failed to load is the learner's to change.
    #[must_use]
    pub fn new(
        http: reqwest::Client,
        base_url: &str,
        api_key: &str,
        model: &str,
        memory_hint: bool,
    ) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            model: model.to_owned(),
            memory_hint,
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base_url))
            .bearer_auth(&self.api_key)
            .header("accept", "application/json")
    }

    fn refused(&self, refusal: Refusal) -> ProviderError {
        match refusal {
            Refusal::Transport(error) => error,
            Refusal::Status(status, text) => {
                let message = sdk_status_message(status, &text);
                let mut problem = from_status(status, &message, Some(&self.api_key));
                if self.memory_hint && status >= 500 {
                    // The whole body, not the message's first characters, is searched.
                    let said = format!("{message} {text}").to_lowercase();
                    if OUT_OF_MEMORY.iter().any(|sign| said.contains(sign)) {
                        problem.message = format!("{} {MEMORY_HINT}", problem.message);
                    }
                }
                problem
            }
        }
    }
}

fn role(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

/// Python's truth of a JSON value: `null`, `false`, `0`, `""`, `[]` and `{}` are false.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

#[async_trait]
impl ChatModel for OpenAiChatModel {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        let messages: Vec<Value> = messages
            .iter()
            .map(|message| json!({"role": role(message.role), "content": message.content}))
            .collect();
        let mut body = json!({"model": self.model, "messages": messages, "stream": true});
        if let Some(limit) = max_tokens {
            body["max_tokens"] = json!(limit);
        }
        let model = self.clone();
        let start = async move {
            successful(
                || {
                    model
                        .request(reqwest::Method::POST, "/chat/completions")
                        .json(&body)
                },
                &model.base_url,
            )
            .await
            .map_err(|refusal| model.refused(refusal))
        }
        .boxed();
        let base_url = self.base_url.clone();
        text_stream(start, self.base_url.clone(), move |event| {
            if event.data.starts_with("[DONE]") {
                return Step {
                    texts: Vec::new(),
                    then: Then::Done,
                };
            }
            let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
                return Step::skip();
            };
            // An error in the stream: the SDK raised a bare `APIError`, which the Python api
            // reported as a connection failure.
            if data.is_object() && truthy(&data["error"]) {
                return Step {
                    texts: Vec::new(),
                    then: Then::Fail(connection_failed(&base_url)),
                };
            }
            let texts = data["choices"]
                .as_array()
                .map(|choices| {
                    choices
                        .iter()
                        .filter_map(|choice| choice["delta"]["content"].as_str())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            Step::texts(texts)
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let answer = successful(
            || self.request(reqwest::Method::GET, "/models"),
            &self.base_url,
        )
        .await
        .map_err(|refusal| self.refused(refusal))?;
        let page: Value = answer
            .json()
            .await
            .map_err(|error| transport_error(&error, &self.base_url))?;
        let ids: BTreeSet<String> = page["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| model["id"].as_str())
            .map(|id| {
                id.strip_prefix(GEMINI_MODEL_PREFIX)
                    .unwrap_or(id)
                    .to_owned()
            })
            .collect();
        Ok(ids.into_iter().collect())
    }
}

/// Chats over Ollama's `/v1` Chat Completions; lists models with `/api/tags`, which works on
/// both a local Ollama and ollama.com (whose `/v1/models` does not list the cloud models).
pub struct OllamaChatModel {
    chat: OpenAiChatModel,
    http: reqwest::Client,
    root: String,
    api_key: String,
}

impl OllamaChatModel {
    /// `root`: the base URL without `/v1`.
    #[must_use]
    pub fn new(http: reqwest::Client, root: &str, api_key: &str, model: &str) -> Self {
        let root = root.trim_end_matches('/');
        Self {
            chat: OpenAiChatModel::new(http.clone(), &format!("{root}/v1"), api_key, model, false),
            http,
            root: root.to_owned(),
            api_key: api_key.to_owned(),
        }
    }
}

#[async_trait]
impl ChatModel for OllamaChatModel {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        self.chat.stream(messages, max_tokens)
    }

    /// One request, as the Python adapter made it with plain httpx (no retry).
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let answer = self
            .http
            .get(format!("{}/api/tags", self.root))
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|error| transport_error(&error, &self.root))?;
        let status = answer.status().as_u16();
        let text = answer
            .text()
            .await
            .map_err(|error| transport_error(&error, &self.root))?;
        if !(200..300).contains(&status) {
            return Err(from_status(status, &text, Some(&self.api_key)));
        }
        let tags: Value = serde_json::from_str(&text).map_err(|_| connection_failed(&self.root))?;
        let names: BTreeSet<String> = tags["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| model["name"].as_str().map(str::to_owned))
            .collect();
        Ok(names.into_iter().collect())
    }
}
