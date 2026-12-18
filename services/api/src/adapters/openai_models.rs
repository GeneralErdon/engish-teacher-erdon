//! Readiness of an OpenAI-compatible model server (Speaches, Kokoro-FastAPI, llama.cpp's
//! router): it answers `/models` and lists the model needed.

use serde_json::Value;
use url::Url;
use vt_contracts::speech::ModelStatus;

use super::http_client::{TIMEOUT, successful_once, transport_error, trimmed};
use super::provider_errors::{connection_failed, python_json_body, sdk_error};

/// Whether the server at `base_url` answers and lists `model`; never fails: a failure is a
/// status with the reason in `detail`. The list gets 30 s of its own, whatever the client's
/// timeouts (a transcription client has none between reads).
pub async fn model_status(
    http: &reqwest::Client,
    base_url: &Url,
    api_key: &str,
    model: &str,
) -> ModelStatus {
    let base = trimmed(base_url);
    let status = ModelStatus {
        base_url: base.clone(),
        model: model.to_owned(),
        reachable: false,
        model_ready: false,
        detail: None,
    };
    let request = http
        .get(format!("{base}/models"))
        .bearer_auth(api_key)
        .header("accept", "application/json")
        .timeout(TIMEOUT);
    let listed = match successful_once(request, &base).await {
        Err(refusal) => Err(sdk_error(refusal, Some(api_key))),
        Ok(response) => match response.text().await {
            Err(error) => Err(transport_error(&error, &base)),
            // An answer that is no JSON object reads as no answer (milestone 1's ruling).
            Ok(text) => listed_ids(&text).ok_or_else(|| connection_failed(&base)),
        },
    };
    match listed {
        Err(error) => ModelStatus {
            detail: Some(error.message),
            ..status
        },
        Ok(ids) if !ids.iter().any(|id| id == model) => ModelStatus {
            reachable: true,
            detail: Some(format!("The model {model} is not downloaded.")),
            ..status
        },
        Ok(_) => ModelStatus {
            reachable: true,
            model_ready: true,
            ..status
        },
    }
}

/// The ids of a `{"data": [...]}` page, as the SDK's page read it: no list is an empty one, and
/// an item without an id lists nothing.
fn listed_ids(text: &str) -> Option<Vec<String>> {
    let Value::Object(page) = python_json_body(text)? else {
        return None;
    };
    let Some(Value::Array(items)) = page.get("data") else {
        return Some(Vec::new());
    };
    Some(
        items
            .iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect(),
    )
}
