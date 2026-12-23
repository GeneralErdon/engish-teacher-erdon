//! The contract: the committed `OpenAPI` document the UI's types come from, served as it is.

/// `apps/desktop/openapi.json`, as committed.
pub const DOCUMENT: &str = include_str!("../../../../apps/desktop/openapi.json");

/// The paths only local mode serves (`http/local.py`): left out of the document elsewhere.
pub const LOCAL_PATHS: [&str; 5] = [
    "/v1/system",
    "/v1/setup",
    "/v1/llm/local-models",
    "/v1/llm/local-models/{key}",
    "/v1/llm/local-models/{key}/download",
];

/// Every documented operation this build serves: (method, path template). The router is built
/// from the same handlers, and a test keeps the two in step.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/healthz"),
    ("GET", "/v1/learner"),
    ("PUT", "/v1/learner"),
    ("GET", "/v1/library/tree"),
    ("GET", "/v1/library/file"),
    ("PUT", "/v1/library/file"),
    ("POST", "/v1/library/folders"),
    ("POST", "/v1/library/move"),
    ("DELETE", "/v1/library/entries"),
    ("GET", "/v1/library/search"),
    ("GET", "/v1/library/dashboard"),
    ("POST", "/v1/library/check"),
    ("GET", "/v1/notebook"),
    ("PUT", "/v1/notebook"),
    ("POST", "/v1/notebook/requests"),
    ("DELETE", "/v1/notebook/requests/{request_id}"),
    ("GET", "/v1/notebook/folders"),
    ("GET", "/v1/llm/presets"),
    ("GET", "/v1/llm/settings"),
    ("DELETE", "/v1/llm/settings"),
    ("POST", "/v1/llm/providers"),
    ("PUT", "/v1/llm/providers/{provider_id}"),
    ("DELETE", "/v1/llm/providers/{provider_id}"),
    ("GET", "/v1/llm/providers/{provider_id}/models"),
    ("POST", "/v1/llm/models"),
    ("PUT", "/v1/llm/tasks/{task}"),
    ("POST", "/v1/llm/test"),
    ("GET", "/v1/speech/settings"),
    ("PUT", "/v1/speech/settings"),
    ("GET", "/v1/speech/models"),
    ("POST", "/v1/speech/models/{key}/download"),
    ("DELETE", "/v1/speech/models/{key}/download"),
    ("DELETE", "/v1/speech/models/{key}"),
    ("GET", "/v1/speech/voices"),
    ("POST", "/v1/speech/preview"),
    ("GET", "/v1/speech/status"),
    ("POST", "/v1/speech/check"),
    ("POST", "/v1/speech/heard"),
];

/// The documented operations only local mode serves (`local_routes`), in `local.py`'s order.
pub const LOCAL_ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/system"),
    ("GET", "/v1/setup"),
    ("POST", "/v1/setup"),
    ("DELETE", "/v1/setup"),
    ("GET", "/v1/llm/local-models"),
    ("POST", "/v1/llm/local-models/{key}/download"),
    ("DELETE", "/v1/llm/local-models/{key}/download"),
    ("DELETE", "/v1/llm/local-models/{key}"),
];

/// The document `GET /openapi.json` answers: the committed one, without [`LOCAL_PATHS`] unless
/// the local routes are served.
///
/// # Panics
/// Never: [`DOCUMENT`] is JSON (a test checks it).
#[must_use]
pub fn document(local_routes: bool) -> serde_json::Value {
    let mut document: serde_json::Value =
        serde_json::from_str(DOCUMENT).expect("the committed OpenAPI document is JSON");
    if !local_routes && let Some(paths) = document["paths"].as_object_mut() {
        for path in LOCAL_PATHS {
            paths.shift_remove(path);
        }
    }
    document
}
