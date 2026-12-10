//! One real round trip through a real Ollama, as `tests/containers/test_ollama_round_trip.py`
//! makes it: the `ollama` preset, given Ollama's root without `/v1` and no key, lists the models
//! and streams a reply from the smallest model Ollama serves, on the CPU. The image and the model
//! are `tests/containers/conftest.py`'s.
//!
//! Python went through the api's routes (register the provider, list its models, test the
//! connection). The Rust routes come in a later task, so this test drives the chat model factory
//! they will use, with the connection test's prompt and its limit of 60 s for the complete reply.
//!
//! Needs Docker: `cargo test -p vt-api --test containers_ollama -- --include-ignored`.

use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt};
use vt_api::adapters::chat_factory::HttpChatModelFactory;
use vt_api::adapters::http_client::{client, client_with};
use vt_api::domain::llm::{ChatMessage, ProviderConfig, Role};
use vt_api::ports::llm::ChatModelFactory;
use vt_api::secret::Secret;
use vt_contracts::llm::ProviderKind;

const OLLAMA_IMAGE: &str = "ollama/ollama";
const OLLAMA_TAG: &str = "0.40.19";
const OLLAMA_PORT: u16 = 11434;
/// `SmolLM2` 135M Instruct, 4-bit: about 92 MB, among the smallest chat models Ollama serves.
const OLLAMA_MODEL: &str = "smollm2:135m-instruct-q4_0";
const PULL_TIMEOUT: Duration = Duration::from_mins(10);
/// The connection test's own limit for the complete reply, which CPU inference needs.
const REPLY_LIMIT: Duration = Duration::from_mins(1);
/// The connection test's prompt (`vt_api.services.llm.TEST_PROMPT`).
const TEST_PROMPT: &str = "Say hello to an English learner in one short sentence.";

#[tokio::test]
#[ignore = "needs Docker"]
async fn real_ollama_lists_and_streams() {
    let ollama = GenericImage::new(OLLAMA_IMAGE, OLLAMA_TAG)
        .with_exposed_port(OLLAMA_PORT.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Listening on"))
        .with_startup_timeout(Duration::from_mins(2))
        .start()
        .await
        .expect("Docker runs Ollama");
    let host = ollama.get_host().await.expect("Ollama's host");
    let port = ollama
        .get_host_port_ipv4(OLLAMA_PORT)
        .await
        .expect("Ollama's port");
    let root = format!("http://{host}:{port}");
    let pulled = client_with(false, PULL_TIMEOUT)
        .post(format!("{root}/api/pull"))
        .json(&json!({"model": OLLAMA_MODEL, "stream": false}))
        .send()
        .await
        .expect("Ollama answers the pull");
    let status = pulled.status();
    let answer = pulled.text().await.unwrap_or_default();
    assert!(
        status.is_success(),
        "Ollama could not pull {OLLAMA_MODEL}: {answer}"
    );

    // The `ollama` preset takes Ollama's root, without `/v1`, and no key.
    let provider = ProviderConfig {
        kind: ProviderKind::Ollama,
        base_url: root,
        model: OLLAMA_MODEL.to_owned(),
        api_key: Secret::default(),
    };
    let model = HttpChatModelFactory::new(client(false), None).create(&provider);

    let models = model.list_models().await.expect("Ollama lists its models");
    assert!(
        models.iter().any(|listed| listed == OLLAMA_MODEL),
        "{models:?}"
    );

    let prompt = vec![ChatMessage {
        role: Role::User,
        content: TEST_PROMPT.to_owned(),
    }];
    let chunks: Vec<_> = tokio::time::timeout(REPLY_LIMIT, model.stream(prompt, None).collect())
        .await
        .expect("the complete reply within a minute");
    let reply: String = chunks
        .into_iter()
        .collect::<Result<_, _>>()
        .expect("Ollama streams a reply");
    assert!(!reply.trim().is_empty(), "an empty reply: {reply:?}");
}
