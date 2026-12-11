//! Lists models and voices on a Speaches server, and unloads models from its memory, as the
//! Python api asked them over a plain `httpx` client: once each, under the server's root (the
//! base URL without its `/v1`).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value};
use url::Url;
use vt_contracts::speech::{Accent, Gender, Voice};

use super::http_client::{into_base, transport_error};
use super::provider_errors::{connection_failed, from_status, python_json_body};
use crate::domain::llm::{ProviderError, ProviderErrorReason};
use crate::domain::speech::SpeechError;
use crate::ports::speech::SpeechModelServer;

pub struct SpeachesServer {
    http: reqwest::Client,
    root: String,
    /// The text-to-speech registry, kept once Speaches answered it.
    registry: Mutex<Option<Arc<Vec<Value>>>>,
}

impl SpeachesServer {
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: Url) -> Self {
        let v1 = into_base(base_url);
        let root = v1.strip_suffix("/v1").unwrap_or(&v1).to_owned();
        Self {
            http,
            root,
            registry: Mutex::new(None),
        }
    }

    fn unexpected(&self) -> ProviderError {
        ProviderError {
            reason: ProviderErrorReason::BadRequest,
            message: format!("{} did not answer like a Speaches server.", self.root),
        }
    }

    /// The answer's status and text; transport failures are errors.
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: Option<(&str, &str)>,
    ) -> Result<(u16, String), ProviderError> {
        let mut url = Url::parse(&format!("{}{path}", self.root))
            .map_err(|_| connection_failed(&self.root))?;
        if let Some((name, value)) = query {
            url.query_pairs_mut().append_pair(name, value);
        }
        let response = self
            .http
            .request(method, url)
            .send()
            .await
            .map_err(|error| transport_error(&error, &self.root))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|error| transport_error(&error, &self.root))?;
        Ok((status, text))
    }

    /// `{"data": [...]}`'s list, from a 2xx answer.
    async fn data(
        &self,
        path: &str,
        query: Option<(&str, &str)>,
    ) -> Result<Vec<Value>, ProviderError> {
        let (status, text) = self.send(Method::GET, path, query).await?;
        if status >= 400 {
            return Err(from_status(status, &text, None));
        }
        match python_json_body(&text) {
            Some(Value::Object(mut body)) => match body.remove("data") {
                Some(Value::Array(data)) => Ok(data),
                _ => Err(self.unexpected()),
            },
            _ => Err(self.unexpected()),
        }
    }

    /// Speaches' text-to-speech models and their voices, fetched once it answers.
    async fn tts_registry(&self) -> Result<Arc<Vec<Value>>, ProviderError> {
        let kept = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(registry) = kept {
            return Ok(registry);
        }
        let registry = Arc::new(
            self.data("/v1/registry", Some(("task", "text-to-speech")))
                .await?,
        );
        *self.registry.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&registry));
        Ok(registry)
    }
}

#[async_trait]
impl SpeechModelServer for SpeachesServer {
    async fn is_speaches(&self) -> bool {
        self.tts_registry().await.is_ok()
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        let data = self.data("/v1/models", None).await?;
        let mut ids = BTreeSet::new();
        for model in &data {
            match model.get("id") {
                Some(Value::String(id)) => {
                    ids.insert(id.clone());
                }
                // Python's set kept other scalars, which no model id ever equals; a missing id
                // or one that is not hashable raised.
                None | Some(Value::Array(_) | Value::Object(_)) => {
                    return Err(self.unexpected().into());
                }
                Some(_) => {}
            }
        }
        Ok(ids)
    }

    /// The English voices of `model_id`. The registry's entries are read only as far as the
    /// model asked for, as Python read them; one that is not Speaches' fails as the other
    /// shapes do (Python let a `KeyError` or `TypeError` escape).
    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        let registry = self.tts_registry().await?;
        for entry in registry.iter() {
            let Value::Object(entry) = entry else {
                return Err(self.unexpected().into());
            };
            let Some(id) = entry.get("id") else {
                return Err(self.unexpected().into());
            };
            if id.as_str() != Some(model_id) {
                continue;
            }
            let voices = match entry.get("voices") {
                Some(Value::Array(voices)) => voices,
                // Python's loop found nothing in these; a non-empty text or object, or `null`,
                // raised.
                None => return Ok(Vec::new()),
                Some(Value::String(text)) if text.is_empty() => return Ok(Vec::new()),
                Some(Value::Object(entries)) if entries.is_empty() => return Ok(Vec::new()),
                Some(_) => return Err(self.unexpected().into()),
            };
            let mut english = Vec::new();
            for raw in voices {
                let Value::Object(raw) = raw else {
                    return Err(self.unexpected().into());
                };
                if let Some(voice) = english_voice(raw).map_err(|()| self.unexpected())? {
                    english.push(voice);
                }
            }
            return Ok(english);
        }
        Ok(Vec::new())
    }

    async fn unload(&self, model_id: &str) -> Result<(), SpeechError> {
        let (status, text) = self
            .send(Method::DELETE, &format!("/api/ps/{model_id}"), None)
            .await?;
        // 404: the model was not loaded.
        if status >= 400 && status != 404 {
            return Err(from_status(status, &text, None).into());
        }
        Ok(())
    }
}

impl From<ProviderError> for SpeechError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

/// A voice as Python's `_english_voice` read it: `None` for another language; `Err` for a voice
/// Python's code could not read (no id, a language that is not text, ...).
fn english_voice(raw: &Map<String, Value>) -> Result<Option<Voice>, ()> {
    let language = match raw.get("language") {
        None | Some(Value::Null) => None,
        Some(Value::String(language)) => Some(language.to_lowercase()),
        Some(_) => return Err(()),
    };
    if language
        .as_deref()
        .is_some_and(|language| !language.starts_with("en"))
    {
        return Ok(None);
    }
    let Some(Value::String(id)) = raw.get("id") else {
        return Err(());
    };
    let name = match raw.get("name") {
        None => id.clone(),
        Some(Value::String(name)) => name.clone(),
        Some(_) => return Err(()),
    };
    let accent = match language.as_deref() {
        Some("en-us") => Some(Accent::American),
        Some("en-gb") => Some(Accent::British),
        _ => None,
    };
    let gender = match raw.get("gender") {
        Some(Value::String(gender)) if gender == "female" => Some(Gender::Female),
        Some(Value::String(gender)) if gender == "male" => Some(Gender::Male),
        // A list or an object is unhashable: Python's lookup raised.
        Some(Value::Array(items)) if !items.is_empty() => return Err(()),
        Some(Value::Object(entries)) if !entries.is_empty() => return Err(()),
        _ => None,
    };
    Ok(Some(Voice {
        id: id.clone(),
        name,
        accent,
        gender,
    }))
}
