//! The local llama.cpp router (`vt_api::adapters::llama_router`): Kokoro's voices, and loading or
//! unloading a model by its alias, every call with the router's per-launch key, as the Python api
//! asked them over a plain `httpx2` client (`services/api/src/vt_api/adapters/llama_router.py`).
//!
//! The first tests translate `tests/unit/test_llama_router.py` and keep its names. Its fake
//! answers as the pinned b12556 does (checked by hand against the real router); here wiremock
//! answers the same way:
//! - `GET /props?model=kokoro` lists Kokoro's voices by name, in `voices`; an unknown model is a
//!   400 `model 'x' not found`;
//! - `POST /models/load` and `/models/unload` answer `{"success": true}`;
//! - anything else is a 404, and every route needs the key (401 `Invalid API Key`).
//!
//! Then the golden's `router_*` scenarios (`tests/golden/speech_adapters.json`) are replayed: the
//! English-voice filter, the answers that are not the router's, the two 400s that count as
//! success, the error texts with the key taken out, and timeouts. No request is sent twice.

mod speech_support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{Value, json};
use vt_api::adapters::http_client::client_with;
use vt_api::adapters::llama_router::LlamaRouter;
use vt_api::domain::speech::{KOKORO_ALIAS, LOCAL_VOICE, SpeechError};
use vt_api::ports::speech::SpeechModelServer;
use vt_contracts::speech::{Accent, Gender, Voice};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use speech_support::{
    Call, Failure, Outcome, PATIENT, Provider, Replay, assert_covered, assert_replay,
    assert_replays, bad_request, bearer, failure, limited, refused_base, scenario, seen, url,
};

/// A local chat model's router alias.
const GEMMA: &str = "gemma-3-4b-it";
/// A client that gives up before a delayed answer comes.
const IMPATIENT: Duration = Duration::from_millis(300);

/// Some of Kokoro's voices, one per language and gender, in the router's order.
const VOICES: [&str; 21] = [
    "af_heart",
    "af_bella",
    "am_adam",
    "am_michael",
    "bf_emma",
    "bf_isabella",
    "bm_george",
    "bm_lewis",
    "ef_dora",
    "em_alex",
    "ff_siwis",
    "hf_alpha",
    "hm_omega",
    "if_sara",
    "im_nicola",
    "jf_alpha",
    "jm_kumo",
    "pf_dora",
    "pm_alex",
    "zf_xiaobei",
    "zm_yunjian",
];

/// The router's key: built in Python's test, read from the golden here (the same text).
fn key() -> String {
    bearer()
}

/// An error as llama.cpp's server writes it.
fn llama_error(status: u16, message: &str, kind: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(json!({"error": {"code": status, "message": message, "type": kind}}))
}

/// `/props` of a model instance: its settings, and Kokoro's voices.
fn props(model: &str) -> Value {
    json!({
        "default_generation_settings": {"params": {"temperature": 0.8}, "n_ctx": 4096},
        "total_slots": 1,
        "model_alias": model,
        "model_path": format!("/models/{model}.gguf"),
        "voices": VOICES,
    })
}

/// The router's answers when every model loads.
struct FakeRouter;

impl Respond for FakeRouter {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let authorized = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            == Some(format!("Bearer {}", key()).as_str());
        if !authorized {
            return llama_error(401, "Invalid API Key", "authentication_error");
        }
        match (request.method.as_str(), request.url.path()) {
            ("GET", "/props") => {
                let model = request
                    .url
                    .query_pairs()
                    .find(|(name, _)| name == "model")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default();
                if model == KOKORO_ALIAS {
                    ResponseTemplate::new(200).set_body_json(props(&model))
                } else {
                    llama_error(
                        400,
                        &format!("model '{model}' not found"),
                        "invalid_request_error",
                    )
                }
            }
            ("POST", "/models/load" | "/models/unload") => {
                ResponseTemplate::new(200).set_body_json(json!({"success": true}))
            }
            _ => llama_error(404, "File Not Found", "not_found_error"),
        }
    }
}

async fn router_answering<R: Respond + 'static>(answer: R) -> MockServer {
    let router = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&router).await;
    router
}

/// The router's root, as `EngineSupervisor.base_url("router")` gives it: no path.
fn adapter(base: &str) -> LlamaRouter {
    LlamaRouter::new(client_with(false, PATIENT), url(base, ""), key())
}

fn voice(name: &str, accent: Accent, gender: Gender) -> Voice {
    Voice {
        id: name.to_owned(),
        name: name.to_owned(),
        accent: Some(accent),
        gender: Some(gender),
    }
}

/// The failures Python's parametrized tests raise from the fake, as servers: a refusal, an
/// answer later than the client waits, or a canned answer.
enum Failing {
    Refused,
    Slow,
    Answer(ResponseTemplate),
}

/// A router that fails as `failing` says, and the adapter that talks to it (kept alive).
async fn failing_router(failing: Failing) -> (Option<MockServer>, LlamaRouter) {
    match failing {
        Failing::Refused => (None, adapter(&refused_base())),
        Failing::Slow => {
            let router = router_answering(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"success": true}))
                    .set_delay(Duration::from_secs(1)),
            )
            .await;
            let adapter =
                LlamaRouter::new(client_with(false, IMPATIENT), url(&router.uri(), ""), key());
            (Some(router), adapter)
        }
        Failing::Answer(answer) => {
            let router = router_answering(answer).await;
            let adapter = adapter(&router.uri());
            (Some(router), adapter)
        }
    }
}

fn error(result: Result<impl std::fmt::Debug, SpeechError>) -> Failure {
    failure(&result.expect_err("a provider error"))
}

// ---------------------------------------------------------------- voices

#[tokio::test]
async fn router_voices_keeps_english_with_accent_and_gender() {
    // English only: `a*` American and `b*` British; the second letter is the gender. The ids
    // are the names, as Speaches' voices are.
    let router = router_answering(FakeRouter).await;

    let voices = limited(adapter(&router.uri()).voices(&LOCAL_VOICE.model_id)).await;

    assert_eq!(
        voices.expect("voices"),
        vec![
            voice("af_heart", Accent::American, Gender::Female),
            voice("af_bella", Accent::American, Gender::Female),
            voice("am_adam", Accent::American, Gender::Male),
            voice("am_michael", Accent::American, Gender::Male),
            voice("bf_emma", Accent::British, Gender::Female),
            voice("bf_isabella", Accent::British, Gender::Female),
            voice("bm_george", Accent::British, Gender::Male),
            voice("bm_lewis", Accent::British, Gender::Male),
        ]
    );
    let requests = seen(&router).await;
    let [request] = &requests[..] else {
        panic!("one request, not {requests:?}");
    };
    assert_eq!(request.method, "GET");
    assert_eq!(
        (request.path.as_str(), request.query.as_str()),
        ("/props", "model=kokoro")
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {}", key()).as_str())
    );
}

#[tokio::test]
async fn router_voices_of_another_model_are_empty() {
    // Speaches' Kokoro, or any id the router does not serve as a voice.
    let router = router_answering(FakeRouter).await;
    let adapter = adapter(&router.uri());

    for model in ["speaches-ai/Kokoro-82M-v1.0-ONNX", GEMMA] {
        assert_eq!(
            limited(adapter.voices(model)).await.expect("no voices"),
            Vec::<Voice>::new(),
            "{model}"
        );
    }
    assert!(seen(&router).await.is_empty(), "nothing is asked");
}

#[tokio::test]
async fn router_voices_use_the_aliases_given() {
    let router = router_answering(FakeRouter).await;
    let adapter = LlamaRouter::with_aliases(
        client_with(false, PATIENT),
        url(&router.uri(), ""),
        key(),
        BTreeMap::from([("acme/Voice-GGUF".to_owned(), KOKORO_ALIAS.to_owned())]),
    );

    let voices = limited(adapter.voices("acme/Voice-GGUF"))
        .await
        .expect("voices");

    assert_eq!(voices[0].id, "af_heart");
    assert_eq!(
        seen(&router).await.last().expect("a request").query,
        "model=kokoro"
    );
    // The default aliases are replaced.
    assert_eq!(
        limited(adapter.voices(&LOCAL_VOICE.model_id))
            .await
            .expect("no voices"),
        Vec::<Voice>::new()
    );
}

#[tokio::test]
async fn router_voices_failures_are_provider_errors() {
    for (failing, reason) in [
        (Failing::Refused, "connection"),
        (Failing::Slow, "connection"),
        (
            Failing::Answer(llama_error(401, "Invalid API Key", "authentication_error")),
            "auth",
        ),
        (
            Failing::Answer(llama_error(503, "Loading model", "unavailable_error")),
            "unavailable",
        ),
    ] {
        let (_router, adapter) = failing_router(failing).await;

        let caught = error(limited(adapter.voices(&LOCAL_VOICE.model_id)).await);

        assert_eq!(caught.reason, reason, "{caught:?}");
        assert!(!caught.message.contains(&key()), "{caught:?}");
    }
}

#[tokio::test]
async fn router_voices_that_are_not_json_are_a_provider_error() {
    // Never a panic: the speech service turns only a provider error into no voices.
    let router =
        router_answering(ResponseTemplate::new(200).set_body_string("<html>not the router</html>"))
            .await;

    error(limited(adapter(&router.uri()).voices(&LOCAL_VOICE.model_id)).await);
}

// ---------------------------------------------------------------- the SpeechModelServer role

#[tokio::test]
async fn router_is_not_speaches_and_reports_nothing_installed() {
    // Local mode reads the models folder instead: nothing is asked of the router.
    let router = router_answering(FakeRouter).await;
    let adapter = adapter(&router.uri());

    assert!(!limited(adapter.is_speaches()).await);
    assert_eq!(
        limited(adapter.installed()).await.expect("nothing"),
        BTreeSet::new()
    );
    assert!(seen(&router).await.is_empty());
}

#[tokio::test]
async fn router_unload_posts_the_alias() {
    let router = router_answering(FakeRouter).await;

    limited(adapter(&router.uri()).unload(&LOCAL_VOICE.model_id))
        .await
        .expect("unloaded");

    let requests = seen(&router).await;
    let [request] = &requests[..] else {
        panic!("one request, not {requests:?}");
    };
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/models/unload")
    );
    assert_eq!(request.json(), json!({"model": KOKORO_ALIAS}));
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {}", key()).as_str())
    );
}

#[tokio::test]
async fn router_unload_of_a_model_that_is_not_running_is_fine() {
    let router = router_answering(llama_error(
        400,
        "model is not running",
        "invalid_request_error",
    ))
    .await;

    limited(adapter(&router.uri()).unload(&LOCAL_VOICE.model_id))
        .await
        .expect("fine");

    assert_eq!(seen(&router).await.len(), 1);
}

#[tokio::test]
async fn router_unload_failure_is_a_provider_error() {
    for (failing, reason) in [
        (Failing::Refused, "connection"),
        (
            Failing::Answer(llama_error(500, "boom", "server_error")),
            "unavailable",
        ),
    ] {
        let (_router, adapter) = failing_router(failing).await;

        let caught = error(limited(adapter.unload(&LOCAL_VOICE.model_id)).await);

        assert_eq!(caught.reason, reason, "{caught:?}");
    }
}

// ---------------------------------------------------------------- loading a chat model

#[tokio::test]
async fn router_load_sends_the_key() {
    let router = router_answering(FakeRouter).await;

    limited(adapter(&router.uri()).load(GEMMA))
        .await
        .expect("loading");

    let requests = seen(&router).await;
    let [request] = &requests[..] else {
        panic!("one request, not {requests:?}");
    };
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/models/load")
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {}", key()).as_str())
    );
    assert_eq!(request.json(), json!({"model": GEMMA}));
}

#[tokio::test]
async fn router_load_of_a_running_model_is_fine() {
    // The second conversation on the same model warms it up again: b12556 answers 400.
    let router = router_answering(llama_error(
        400,
        "model is already running",
        "invalid_request_error",
    ))
    .await;

    limited(adapter(&router.uri()).load(GEMMA))
        .await
        .expect("fine");

    assert_eq!(seen(&router).await.len(), 1);
}

#[tokio::test]
async fn router_load_error_is_provider_error() {
    let echoed = format!("bad request with key {}", key());
    for (failing, reason) in [
        (
            Failing::Answer(llama_error(404, "File Not Found", "not_found_error")),
            "not_found",
        ),
        (
            Failing::Answer(llama_error(401, "Invalid API Key", "authentication_error")),
            "auth",
        ),
        (
            Failing::Answer(llama_error(
                500,
                "model name=gemma-3-4b-it failed to load",
                "server_error",
            )),
            "unavailable",
        ),
        (
            Failing::Answer(llama_error(400, &echoed, "invalid_request_error")),
            "bad_request",
        ),
        (Failing::Refused, "connection"),
        (Failing::Slow, "connection"),
    ] {
        let (_router, adapter) = failing_router(failing).await;

        let caught = error(limited(adapter.load(GEMMA)).await);

        assert_eq!(caught.reason, reason, "{caught:?}");
        assert!(!caught.message.contains(&key()), "{caught:?}");
    }
}

// ---------------------------------------------------------------- the golden

/// `GET {base}/props?model={alias}` with the key and `accept: */*`. Only names of three or more
/// characters, `a` or `b`, then `f` or `m`, then `_`, are voices (strings only, the rest
/// skipped); `voices` missing or text is none (Python looped over its characters), and an
/// object's keys are its names; an answer that is not a JSON object is "did not answer like
/// the llama.cpp router"; a model with no alias asks nothing.
const VOICE_SCENARIOS: &[&str] = &[
    "router_voices",
    "router_voices_of_other_models",
    "router_voices_with_aliases",
    "router_voices_none_listed",
    "router_voices_a_string",
    "router_voices_not_json",
    "router_voices_a_list",
    "router_voices_400",
    "router_voices_400_not_running",
    "router_voices_401",
    "router_voices_503",
    "router_voices_refused",
    "router_voices_times_out",
    "router_voices_closed",
    "router_voices_an_object",
    "router_voices_body_null",
];

/// Python let a `TypeError` escape: a test of its own rules on them.
const RULED: &[&str] = &[
    "router_voices_null",
    "router_voices_a_number",
    "router_voices_true",
];

/// As the voices' server: not Speaches, nothing installed, nothing asked; unload posts the
/// alias, or the id as it is.
const SERVER_SCENARIOS: &[&str] = &[
    "router_installed_asks_nothing",
    "router_unload",
    "router_unload_not_running",
    "router_unload_500",
    "router_unload_refused",
];

/// A 400 whose text holds "model is already running" or "model is not running" anywhere is
/// success, any other status is not; error answers carry their raw text, the key taken out.
const LOAD_SCENARIOS: &[&str] = &[
    "router_load",
    "router_load_already_running",
    "router_load_fine_inside_other_text",
    "router_load_fine_but_not_400",
    "router_load_404",
    "router_load_401",
    "router_load_failed_to_load",
    "router_load_echoes_the_key",
    "router_load_refused",
    "router_load_times_out",
];

/// Runs a recorded router scenario, on milestone 1's client with the recorded timeout.
async fn replay(name: &'static str) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.adapter, "router", "{name}");
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let http = client_with(false, scenario.client_timeout());
    let base_url = url(&base, &scenario.base);
    let router = match &scenario.aliases {
        None => LlamaRouter::new(http, base_url, bearer()),
        Some(aliases) => LlamaRouter::with_aliases(http, base_url, bearer(), aliases.clone()),
    };
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        let done = |result: Result<(), SpeechError>| {
            Outcome::Done(result.map_err(|error| failure(&error)))
        };
        outcomes.push(match call {
            Call::Voices { model } => Outcome::Voices(
                limited(router.voices(model))
                    .await
                    .map_err(|error| failure(&error)),
            ),
            Call::Installed => Outcome::Models(
                limited(router.installed())
                    .await
                    .map(|models| models.into_iter().collect())
                    .map_err(|error| failure(&error)),
            ),
            Call::IsSpeaches => Outcome::Value(limited(router.is_speaches()).await),
            Call::Unload { model } => done(limited(router.unload(model)).await),
            Call::Load { model } => done(limited(router.load(model)).await),
            other => panic!("{name}: the router has no {other:?}"),
        });
    }
    Replay {
        base,
        outcomes,
        requests: provider.requests().await,
    }
}

#[test]
fn every_scenario_is_replayed() {
    assert_covered(
        "router",
        &[VOICE_SCENARIOS, SERVER_SCENARIOS, LOAD_SCENARIOS, RULED],
    );
}

#[tokio::test]
async fn keeps_kokoros_english_voices() {
    assert_replays(VOICE_SCENARIOS, replay).await;
}

#[tokio::test]
async fn serves_the_voice_in_local_mode() {
    assert_replays(SERVER_SCENARIOS, replay).await;
}

#[tokio::test]
async fn loads_by_alias_and_takes_running_models_as_loaded() {
    assert_replays(LOAD_SCENARIOS, replay).await;
}

#[tokio::test]
async fn voices_that_are_neither_a_list_text_nor_an_object_are_not_the_routers() {
    // Python's loop over `null`, a number or a boolean raised a `TypeError` that escaped (the
    // golden says so); the Rust adapter gives the error of an answer that is not the router's.
    for name in RULED {
        let replay = replay(name).await;

        let expected = Outcome::Voices(Err(bad_request(format!(
            "{} did not answer like the llama.cpp router.",
            replay.base
        ))));
        assert_replay(name, &replay, &[(0, "TypeError", expected)]);
    }
}
