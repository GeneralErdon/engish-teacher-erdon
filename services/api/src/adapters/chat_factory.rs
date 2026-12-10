//! Builds the `ChatModel` adapter for a provider's wire protocol.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use vt_contracts::llm::WireProtocol;

use super::anthropic_chat::AnthropicChatModel;
use super::openai_chat::{OllamaChatModel, OpenAiChatModel};
use crate::domain::llm::{ChatMessage, ProviderConfig, ProviderError};
use crate::ports::llm::{ChatModel, ChatModelFactory};

/// Sent when a provider needs no key. Never send nothing: the SDKs fell back to
/// `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` from the environment and sent it to this server; this
/// api never reads those variables.
pub const NO_KEY: &str = "none";

/// Owns the HTTP connection pools.
pub struct HttpChatModelFactory {
    http: reqwest::Client,
    /// The local router's base URL (without a trailing slash) and its no-proxy client.
    local: Option<(String, reqwest::Client)>,
}

impl HttpChatModelFactory {
    /// `local`: the local router of the all-in-one app (its base URL, whose model errors come
    /// with [`super::openai_chat::MEMORY_HINT`]) and a client that never goes through a proxy,
    /// so the router's key stays on this computer.
    #[must_use]
    pub fn new(http: reqwest::Client, local: Option<(String, reqwest::Client)>) -> Self {
        Self {
            http,
            local: local.map(|(url, client)| (url.trim_end_matches('/').to_owned(), client)),
        }
    }
}

impl ChatModelFactory for HttpChatModelFactory {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        let api_key = if provider.api_key.is_empty() {
            NO_KEY
        } else {
            provider.api_key.expose()
        };
        let base_url = provider.base_url.trim_end_matches('/');
        match provider.protocol() {
            WireProtocol::Anthropic => Arc::new(AnthropicChatModel::new(
                self.http.clone(),
                base_url,
                api_key,
                &provider.model,
            )),
            WireProtocol::Ollama => {
                // Ollama's root is documented without /v1; accept it either way.
                let root = base_url.strip_suffix("/v1").unwrap_or(base_url);
                Arc::new(OllamaChatModel::new(
                    self.http.clone(),
                    root,
                    api_key,
                    &provider.model,
                ))
            }
            WireProtocol::Openai => {
                let local = self.local.as_ref().filter(|(url, _)| url == base_url);
                let http = local.map_or_else(|| self.http.clone(), |(_, client)| client.clone());
                Arc::new(OpenAiChatModel::new(
                    http,
                    base_url,
                    api_key,
                    &provider.model,
                    local.is_some(),
                ))
            }
        }
    }
}

/// The local router serves the voice too: its model list for chat leaves `hidden` out. Every
/// other provider, and every chat, passes through.
pub struct HidingChatModelFactory {
    inner: Arc<dyn ChatModelFactory>,
    base_url: String,
    hidden: Arc<HashSet<String>>,
}

impl HidingChatModelFactory {
    #[must_use]
    pub fn new(inner: Arc<dyn ChatModelFactory>, base_url: &str, hidden: HashSet<String>) -> Self {
        Self {
            inner,
            base_url: base_url.trim_end_matches('/').to_owned(),
            hidden: Arc::new(hidden),
        }
    }
}

impl ChatModelFactory for HidingChatModelFactory {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        let model = self.inner.create(provider);
        if provider.base_url.trim_end_matches('/') != self.base_url {
            return model;
        }
        Arc::new(Hiding {
            inner: model,
            hidden: Arc::clone(&self.hidden),
        })
    }
}

struct Hiding {
    inner: Arc<dyn ChatModel>,
    hidden: Arc<HashSet<String>>,
}

#[async_trait]
impl ChatModel for Hiding {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        self.inner.stream(messages, max_tokens)
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let models = self.inner.list_models().await?;
        Ok(models
            .into_iter()
            .filter(|model| !self.hidden.contains(model))
            .collect())
    }
}
