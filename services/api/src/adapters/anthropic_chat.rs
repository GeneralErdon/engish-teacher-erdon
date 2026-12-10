//! The Messages protocol: Anthropic and Anthropic-compatible servers, spoken as the official
//! `anthropic` SDK spoke it.

use async_trait::async_trait;
use futures::FutureExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::http_client::{Refusal, successful, transport_error};
use super::provider_errors::{from_status, sdk_status_message};
use super::python_json;
use super::sse::{Step, Then, text_stream};
use crate::domain::llm::{ChatMessage, ProviderError, Role};
use crate::ports::llm::ChatModel;

/// The Messages API requires a limit. Thinking counts towards it, so keep some headroom.
pub const DEFAULT_MAX_TOKENS: u32 = 1024;

/// The `anthropic-version` header the SDK sent.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicChatModel {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
}

impl AnthropicChatModel {
    /// `base_url` without `/v1` (it is added); `api_key` as sent (`none` without one).
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: &str, api_key: &str, model: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            model: model.to_owned(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("accept", "application/json")
    }

    fn refused(&self, refusal: Refusal) -> ProviderError {
        match refusal {
            Refusal::Transport(error) => error,
            Refusal::Status(status, text) => from_status(
                status,
                &sdk_status_message(status, &text),
                Some(&self.api_key),
            ),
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

#[async_trait]
impl ChatModel for AnthropicChatModel {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        // System prompts are a request parameter here, not a message.
        let system: Vec<&str> = messages
            .iter()
            .filter(|message| message.role == Role::System)
            .map(|message| message.content.as_str())
            .collect();
        let turns: Vec<Value> = messages
            .iter()
            .filter(|message| message.role != Role::System)
            .map(|message| json!({"role": role(message.role), "content": message.content}))
            .collect();
        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens.filter(|limit| *limit > 0).unwrap_or(DEFAULT_MAX_TOKENS),
            "messages": turns,
            "stream": true,
        });
        if !system.is_empty() && !system.join("\n\n").is_empty() {
            body["system"] = json!(system.join("\n\n"));
        }
        let model = Self {
            http: self.http.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            model: self.model.clone(),
        };
        let key = self.api_key.clone();
        let start = async move {
            successful(
                || {
                    model
                        .request(reqwest::Method::POST, "/v1/messages")
                        .json(&body)
                },
                &model.base_url,
            )
            .await
            .map_err(|refusal| model.refused(refusal))
        }
        .boxed();
        text_stream(start, self.base_url.clone(), move |event| {
            match event.event.as_deref() {
                Some("content_block_delta") => {
                    let data: Value = serde_json::from_str(&event.data).unwrap_or(Value::Null);
                    match (
                        data["delta"]["type"].as_str(),
                        data["delta"]["text"].as_str(),
                    ) {
                        (Some("text_delta"), Some(text)) => Step::texts(vec![text.to_owned()]),
                        _ => Step::skip(),
                    }
                }
                Some("error") => {
                    let message = match python_json::loads(&event.data) {
                        Some(data) => python_json::str_of(&data),
                        None if event.data.is_empty() => "Error code: 200".to_owned(),
                        None => event.data.clone(),
                    };
                    Step {
                        texts: Vec::new(),
                        then: Then::Fail(from_status(200, &message, Some(&key))),
                    }
                }
                _ => Step::skip(),
            }
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let mut ids = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = successful(
                || {
                    let path = match &after {
                        Some(id) => format!(
                            "/v1/models?{}",
                            url::form_urlencoded::Serializer::new(String::new())
                                .append_pair("after_id", id)
                                .finish()
                        ),
                        None => "/v1/models".to_owned(),
                    };
                    self.request(reqwest::Method::GET, &path)
                },
                &self.base_url,
            )
            .await
            .map_err(|refusal| self.refused(refusal))?;
            let page: Value = page
                .json()
                .await
                .map_err(|error| transport_error(&error, &self.base_url))?;
            if let Some(models) = page["data"].as_array() {
                ids.extend(
                    models
                        .iter()
                        .filter_map(|model| model["id"].as_str().map(str::to_owned)),
                );
            }
            match (page["has_more"].as_bool(), page["last_id"].as_str()) {
                (Some(true), Some(last)) => after = Some(last.to_owned()),
                _ => break,
            }
        }
        ids.sort();
        Ok(ids)
    }
}
