//! The local llama.cpp router (`llama-server` in router mode): the voices of Kokoro, and loading
//! or unloading a model by its alias. Every call carries the router's per-launch key, which never
//! reaches a message.
//!
//! As the voice's `SpeechModelServer` in local mode it lists nothing installed: the models folder
//! says what is installed there.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Value, json};
use url::Url;
use vt_contracts::speech::{Accent, Gender, Voice};

use super::http_client::{into_base, transport_error};
use super::provider_errors::{from_status, python_json_body};
use crate::domain::llm::{ProviderError, ProviderErrorReason};
use crate::domain::speech::{KOKORO_ALIAS, LOCAL_VOICE, SpeechError};
use crate::ports::speech::SpeechModelServer;

/// The router's 400 answers to loading a loaded model and unloading an unloaded one.
const FINE: [&str; 2] = ["model is already running", "model is not running"];

pub struct LlamaRouter {
    http: reqwest::Client,
    base: String,
    key: String,
    aliases: BTreeMap<String, String>,
}

impl LlamaRouter {
    /// The router with local mode's alias: Kokoro's catalog id to `kokoro`.
    #[must_use]
    pub fn new(http: reqwest::Client, base_url: Url, key: String) -> Self {
        let aliases = BTreeMap::from([(LOCAL_VOICE.model_id.clone(), KOKORO_ALIAS.to_owned())]);
        Self::with_aliases(http, base_url, key, aliases)
    }

    #[must_use]
    pub fn with_aliases(
        http: reqwest::Client,
        base_url: Url,
        key: String,
        aliases: BTreeMap<String, String>,
    ) -> Self {
        Self {
            http,
            base: into_base(base_url),
            key,
            aliases,
        }
    }

    /// Ask the router to load `alias` now (it answers at once and loads in the background).
    ///
    /// # Errors
    /// The router failed or refused.
    pub async fn load(&self, alias: &str) -> Result<(), SpeechError> {
        self.send(
            Method::POST,
            "/models/load",
            None,
            Some(json!({"model": alias})),
        )
        .await?;
        Ok(())
    }

    fn unexpected(&self) -> ProviderError {
        ProviderError {
            reason: ProviderErrorReason::BadRequest,
            message: format!("{} did not answer like the llama.cpp router.", self.base),
        }
    }

    /// The answer's text; an error answer is an error, but the two "fine" 400s.
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: Option<(&str, &str)>,
        body: Option<Value>,
    ) -> Result<String, ProviderError> {
        let mut url = Url::parse(&format!("{}{path}", self.base))
            .map_err(|_| super::provider_errors::connection_failed(&self.base))?;
        if let Some((name, value)) = query {
            url.query_pairs_mut().append_pair(name, value);
        }
        let mut request = self.http.request(method, url).bearer_auth(&self.key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| transport_error(&error, &self.base))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|error| transport_error(&error, &self.base))?;
        let fine = status == 400 && FINE.iter().any(|fine| text.contains(fine));
        if status >= 400 && !fine {
            return Err(from_status(status, &text, Some(&self.key)));
        }
        Ok(text)
    }
}

#[async_trait]
impl SpeechModelServer for LlamaRouter {
    async fn is_speaches(&self) -> bool {
        false
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        Ok(BTreeSet::new())
    }

    /// Kokoro's English voices: `a*` American and `b*` British, `?f*` female and `?m*` male.
    /// Any model the router does not serve as a voice has none.
    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        let Some(alias) = self.aliases.get(model_id) else {
            return Ok(Vec::new());
        };
        let text = self
            .send(Method::GET, "/props", Some(("model", alias)), None)
            .await?;
        let Some(Value::Object(props)) = python_json_body(&text) else {
            return Err(self.unexpected().into());
        };
        let names: Vec<&str> = match props.get("voices") {
            // Python iterated a string's characters, never a voice.
            None | Some(Value::String(_)) => Vec::new(),
            Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
            // ... and an object's keys.
            Some(Value::Object(names)) => names.keys().map(String::as_str).collect(),
            // Python's iteration raised.
            Some(_) => return Err(self.unexpected().into()),
        };
        Ok(names.into_iter().filter_map(english).collect())
    }

    async fn unload(&self, model_id: &str) -> Result<(), SpeechError> {
        let model = self.aliases.get(model_id).map_or(model_id, String::as_str);
        self.send(
            Method::POST,
            "/models/unload",
            None,
            Some(json!({"model": model})),
        )
        .await?;
        Ok(())
    }
}

/// A Kokoro voice name: its accent letter, its gender letter, then `_`.
fn english(name: &str) -> Option<Voice> {
    let mut letters = name.chars();
    let accent = match letters.next()? {
        'a' => Accent::American,
        'b' => Accent::British,
        _ => return None,
    };
    let gender = match letters.next()? {
        'f' => Gender::Female,
        'm' => Gender::Male,
        _ => return None,
    };
    (letters.next()? == '_').then(|| Voice {
        id: name.to_owned(),
        name: name.to_owned(),
        accent: Some(accent),
        gender: Some(gender),
    })
}
