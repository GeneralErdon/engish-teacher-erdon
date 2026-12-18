//! The Speaches model server (`vt_api::adapters::speaches`): the models it has downloaded, the
//! voices of its text-to-speech models, and unloading a model, as the Python api asked them over
//! a plain `httpx2` client (`services/api/src/vt_api/adapters/speaches.py`).
//!
//! The first tests translate `tests/unit/test_speaches.py` and keep its names; wiremock stands in
//! for Speaches. Then the golden's `speaches_*` scenarios (`tests/golden/speech_adapters.json`)
//! are replayed: the paths under the server's root (the base URL without its `/v1`), the
//! registry's query, the English-voice filter, the answers that are not Speaches', and the error
//! answers, whose raw text is the detail. No request is sent twice.

mod speech_support;

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};
use vt_api::adapters::http_client::client_with;
use vt_api::adapters::speaches::SpeachesServer;
use vt_api::ports::speech::SpeechModelServer;
use vt_contracts::speech::{Accent, Gender, Voice};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

use speech_support::{
    Call, Failure, Outcome, PATIENT, Provider, Replay, assert_covered, assert_replay,
    assert_replays, bad_request, failure, limited, refused_base, request_problems, scenario, seen,
    url,
};

const KOKORO: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";
const PIPER: &str = "speaches-ai/piper-en_US-lessac-medium";
/// A client that gives up before a delayed answer comes.
const IMPATIENT: Duration = Duration::from_millis(300);

fn registry() -> Value {
    json!({
        "data": [
            {
                "id": KOKORO,
                "voices": [
                    {"name": "af_heart", "language": "en-us", "gender": "female", "id": "af_heart"},
                    {"name": "bm_george", "language": "en-gb", "gender": "male", "id": "bm_george"},
                    {"name": "jf_alpha", "language": "ja", "gender": "female", "id": "jf_alpha"},
                ],
            },
            {"id": PIPER, "voices": [{"name": "lessac", "id": "lessac"}]},
        ]
    })
}

fn server(base: &str) -> SpeachesServer {
    SpeachesServer::new(client_with(false, PATIENT), url(base, "/v1"))
}

fn json_answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(body)
}

/// Speaches answering every request with `answers` in turn, the last one repeated.
async fn fake(answers: Vec<ResponseTemplate>) -> MockServer {
    let fake = MockServer::start().await;
    let last = answers.len() - 1;
    for (turn, answer) in answers.into_iter().enumerate() {
        let mock = Mock::given(any()).respond_with(answer);
        if turn < last {
            mock.up_to_n_times(1).mount(&fake).await;
        } else {
            mock.mount(&fake).await;
        }
    }
    fake
}

fn voice(id: &str, accent: Option<Accent>, gender: Option<Gender>) -> Voice {
    Voice {
        id: id.to_owned(),
        name: id.to_owned(),
        accent,
        gender,
    }
}

fn error(result: Result<impl std::fmt::Debug, vt_api::domain::speech::SpeechError>) -> Failure {
    failure(&result.expect_err("a provider error"))
}

// ---------------------------------------------------------------- test_speaches.py

#[tokio::test]
async fn installed_lists_local_model_ids() {
    let fake = fake(vec![json_answer(
        200,
        &json!({"data": [{"id": "a/one", "task": "x"}, {"id": "b/two"}]}),
    )])
    .await;

    let installed = limited(server(&fake.uri()).installed())
        .await
        .expect("models");

    assert_eq!(
        installed,
        BTreeSet::from(["a/one".to_owned(), "b/two".to_owned()])
    );
    assert_eq!(seen(&fake).await[0].path, "/v1/models");
}

#[tokio::test]
async fn unreachable_server_raises_provider_error() {
    let base = refused_base();

    let caught = error(limited(server(&base).installed()).await);

    assert_eq!(caught.reason, "connection");
    assert!(caught.message.contains(&base), "{caught:?}");
}

#[tokio::test]
async fn timeout_raises_provider_error() {
    let fake = fake(vec![
        json_answer(200, &json!({"data": []})).set_delay(Duration::from_secs(1)),
    ])
    .await;
    let impatient = SpeachesServer::new(client_with(false, IMPATIENT), url(&fake.uri(), "/v1"));

    let caught = error(limited(impatient.installed()).await);

    assert_eq!(caught.reason, "connection");
    assert!(caught.message.contains("in time"), "{caught:?}");
}

#[tokio::test]
async fn server_error_raises_provider_error() {
    let fake = fake(vec![ResponseTemplate::new(503).set_body_string("busy")]).await;

    let caught = error(limited(server(&fake.uri()).installed()).await);

    assert_eq!(caught.reason, "unavailable");
}

#[tokio::test]
async fn voices_are_english_with_accent_and_gender() {
    let fake = fake(vec![json_answer(200, &registry())]).await;

    let voices = limited(server(&fake.uri()).voices(KOKORO)).await;

    assert_eq!(
        voices.expect("voices"),
        vec![
            voice("af_heart", Some(Accent::American), Some(Gender::Female)),
            voice("bm_george", Some(Accent::British), Some(Gender::Male)),
        ]
    );
    assert_eq!(seen(&fake).await[0].query, "task=text-to-speech");
}

#[tokio::test]
async fn voices_without_language_or_gender_are_kept() {
    let fake = fake(vec![json_answer(200, &registry())]).await;

    let voices = limited(server(&fake.uri()).voices(PIPER)).await;

    assert_eq!(voices.expect("voices"), vec![voice("lessac", None, None)]);
}

#[tokio::test]
async fn voices_of_unknown_model_are_empty() {
    let fake = fake(vec![json_answer(200, &registry())]).await;

    let voices = limited(server(&fake.uri()).voices("nobody/home")).await;

    assert_eq!(voices.expect("no voices"), Vec::<Voice>::new());
}

#[tokio::test]
async fn registry_is_fetched_once() {
    let fake = fake(vec![json_answer(200, &registry())]).await;
    let server = server(&fake.uri());

    limited(server.voices(KOKORO)).await.expect("voices");
    limited(server.voices(PIPER)).await.expect("voices");

    assert_eq!(seen(&fake).await.len(), 1);
}

#[tokio::test]
async fn failed_registry_is_not_cached() {
    let fake = fake(vec![
        ResponseTemplate::new(500),
        json_answer(200, &registry()),
    ])
    .await;
    let server = server(&fake.uri());

    error(limited(server.voices(KOKORO)).await);

    assert_eq!(
        limited(server.voices(KOKORO)).await.expect("voices").len(),
        2
    );
}

#[tokio::test]
async fn is_speaches_true_when_registry_answers() {
    let fake = fake(vec![json_answer(200, &registry())]).await;

    assert!(limited(server(&fake.uri()).is_speaches()).await);
    let requests = seen(&fake).await;
    assert_eq!(
        (requests[0].path.as_str(), requests[0].query.as_str()),
        ("/v1/registry", "task=text-to-speech")
    );
}

#[tokio::test]
async fn is_speaches_asks_once_and_shares_the_voices_registry() {
    // The service asks on every models() call, which the UI polls each second.
    let fake = fake(vec![json_answer(200, &registry())]).await;
    let server = server(&fake.uri());

    assert!(limited(server.is_speaches()).await);
    assert!(limited(server.is_speaches()).await);
    assert_eq!(
        limited(server.voices(KOKORO)).await.expect("voices").len(),
        2
    );

    assert_eq!(seen(&fake).await.len(), 1);
}

#[tokio::test]
async fn is_speaches_asks_again_after_a_failure() {
    let fake = fake(vec![
        ResponseTemplate::new(503),
        json_answer(200, &registry()),
    ])
    .await;
    let server = server(&fake.uri());

    assert!(!limited(server.is_speaches()).await);
    assert!(limited(server.is_speaches()).await);
    assert!(limited(server.is_speaches()).await);
    assert_eq!(seen(&fake).await.len(), 2);
}

#[tokio::test]
async fn is_speaches_false_for_other_servers() {
    let fake = fake(vec![ResponseTemplate::new(404)]).await;

    assert!(!limited(server(&fake.uri()).is_speaches()).await);
}

#[tokio::test]
async fn is_speaches_false_for_non_speaches_json() {
    let fake = fake(vec![json_answer(200, &json!({"hello": 1}))]).await;

    assert!(!limited(server(&fake.uri()).is_speaches()).await);
}

#[tokio::test]
async fn is_speaches_false_when_unreachable() {
    assert!(!limited(server(&refused_base()).is_speaches()).await);
}

#[tokio::test]
async fn unload_deletes_the_loaded_model() {
    let fake = fake(vec![ResponseTemplate::new(200)]).await;

    limited(server(&fake.uri()).unload(KOKORO))
        .await
        .expect("unloaded");

    let requests = seen(&fake).await;
    assert_eq!(requests[0].method, "DELETE");
    assert_eq!(requests[0].path, "/api/ps/speaches-ai/Kokoro-82M-v1.0-ONNX");
}

#[tokio::test]
async fn unload_ignores_not_loaded() {
    let fake = fake(vec![ResponseTemplate::new(404)]).await;

    limited(server(&fake.uri()).unload(KOKORO))
        .await
        .expect("a model that was not loaded is fine");
}

#[tokio::test]
async fn unload_failure_raises_provider_error() {
    let fake = fake(vec![ResponseTemplate::new(500).set_body_string("boom")]).await;

    error(limited(server(&fake.uri()).unload(KOKORO)).await);
}

#[tokio::test]
async fn non_json_answer_raises_provider_error() {
    let fake = fake(vec![
        ResponseTemplate::new(200).set_body_string("<html>hi</html>"),
    ])
    .await;

    error(limited(server(&fake.uri()).installed()).await);
}

#[tokio::test]
async fn is_speaches_false_for_non_json_answer() {
    let fake = fake(vec![
        ResponseTemplate::new(200).set_body_string("<html>hi</html>"),
    ])
    .await;

    assert!(!limited(server(&fake.uri()).is_speaches()).await);
}

#[tokio::test]
async fn unexpected_models_shape_raises_provider_error() {
    for body in [
        json!({"hello": 1}),
        json!({"data": [{"name": "no id"}]}),
        json!({"data": [1]}),
    ] {
        let fake = fake(vec![json_answer(200, &body)]).await;

        let result = limited(server(&fake.uri()).installed()).await;

        assert!(result.is_err(), "{body}: {result:?}");
    }
}

#[tokio::test]
async fn unexpected_registry_shape_raises_provider_error() {
    let fake = fake(vec![json_answer(200, &json!([1, 2]))]).await;

    error(limited(server(&fake.uri()).voices(KOKORO)).await);
}

// ---------------------------------------------------------------- the golden

/// The model list, under the root: the base URL without a final `/v1` (`/v1/`, none, a prefix,
/// a `/v1` that is not last). `accept: */*` and nothing else of note.
const INSTALLED: &[&str] = &[
    "speaches_installed",
    "speaches_installed_trailing_slash",
    "speaches_installed_without_v1",
    "speaches_installed_under_a_prefix",
    "speaches_installed_v1_not_at_the_end",
];

/// Error answers carry their raw text (no SDK formatting); a refused, closed or slow server is a
/// connection error or a timeout naming the root; an answer that is not `{"data": [{"id": …}]}`
/// is "did not answer like a Speaches server". Each request is sent once.
const FAILED: &[&str] = &[
    "speaches_refused",
    "speaches_times_out",
    "speaches_closed",
    "speaches_503",
    "speaches_500_json",
    "speaches_404",
    "speaches_401",
    "speaches_400",
    "speaches_not_json",
    "speaches_empty_body",
    "speaches_no_data",
    "speaches_data_not_a_list",
    "speaches_model_without_id",
    "speaches_model_not_an_object",
    "speaches_list_not_an_object",
    "speaches_installed_id_a_list",
    "speaches_installed_id_an_object",
];

/// English voices only (a language starting with `en` once lower-cased, or none; an empty one
/// is not English), with the accent of `en-us` and `en-gb` (any case) and the gender of exactly
/// `female` or `male`, any other gender none; the name, else the id. An entry whose id is not
/// text is another model. An empty object or text for `voices` is no voices, as Python's loop
/// over it found none. A failed registry is asked for again; a good one is kept.
const VOICES: &[&str] = &[
    "speaches_voices",
    "speaches_odd_voices",
    "speaches_registry_failure_is_not_kept",
    "speaches_registry_shape",
    "speaches_registry_without_data",
    "speaches_more_languages",
    "speaches_more_genders",
    "speaches_entry_id_not_a_string",
    "speaches_voices_empty_object",
    "speaches_voices_empty_string",
];

/// `is_speaches` asks for the registry `voices` reads, keeps a good answer, and asks again
/// after a failure.
const IS_SPEACHES: &[&str] = &[
    "speaches_is_speaches",
    "speaches_is_speaches_asks_again_after_a_failure",
    "speaches_is_speaches_other_server",
    "speaches_is_speaches_other_json",
    "speaches_is_speaches_not_json",
    "speaches_is_speaches_refused",
];

/// `DELETE {root}/api/ps/{model_id}`, the id as it is: a space or a letter beyond ASCII
/// percent-encoded, a `?` starting the query and a `#` a fragment that is not sent, as httpx2
/// read the URL. A 404 is fine.
const UNLOADED: &[&str] = &[
    "speaches_unload",
    "speaches_unload_odd_id",
    "speaches_unload_not_loaded",
    "speaches_unload_500",
    "speaches_unload_refused",
    "speaches_unload_query_and_fragment",
];

/// Where Python let another exception escape: a test of their own.
const RULED: &[&str] = &[
    "speaches_registry_entry_without_id",
    "speaches_registry_entry_not_an_object",
    "speaches_voice_without_id",
    "speaches_voice_not_an_object",
    "speaches_voices_null",
    "speaches_malformed_entry_after_the_match",
    "speaches_gender_a_list",
    "speaches_gender_an_object",
    "speaches_voice_id_not_a_string",
    "speaches_voice_name_null",
    "speaches_voice_language_a_number",
    "speaches_voices_an_object",
    "speaches_voices_a_string",
    "speaches_installed_ids_not_strings",
];

/// Runs a recorded Speaches scenario, on milestone 1's client with the recorded timeout.
async fn replay(name: &'static str) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.adapter, "speaches", "{name}");
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let server = SpeachesServer::new(
        client_with(false, scenario.client_timeout()),
        url(&base, &scenario.base),
    );
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        outcomes.push(match call {
            Call::Installed => Outcome::Models(
                limited(server.installed())
                    .await
                    .map(|models| models.into_iter().collect())
                    .map_err(|error| failure(&error)),
            ),
            Call::Voices { model } => Outcome::Voices(
                limited(server.voices(model))
                    .await
                    .map_err(|error| failure(&error)),
            ),
            Call::Unload { model } => Outcome::Done(
                limited(server.unload(model))
                    .await
                    .map_err(|error| failure(&error)),
            ),
            Call::IsSpeaches => Outcome::Value(limited(server.is_speaches()).await),
            other => panic!("{name}: Speaches has no {other:?}"),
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
        "speaches",
        &[INSTALLED, FAILED, VOICES, IS_SPEACHES, UNLOADED, RULED],
    );
}

#[tokio::test]
async fn lists_the_models_under_the_servers_root() {
    assert_replays(INSTALLED, replay).await;
}

#[tokio::test]
async fn failures_map_as_python_mapped_them_and_are_not_sent_again() {
    assert_replays(FAILED, replay).await;
}

#[tokio::test]
async fn keeps_the_english_voices() {
    assert_replays(VOICES, replay).await;
}

#[tokio::test]
async fn is_speaches_shares_the_registry() {
    assert_replays(IS_SPEACHES, replay).await;
}

#[tokio::test]
async fn unloads_by_the_models_id() {
    assert_replays(UNLOADED, replay).await;
}

#[tokio::test]
async fn a_registry_that_is_not_speaches_fails_as_the_other_shapes_do() {
    // Python let an exception escape (the golden names each) for:
    // - a registry entry that is not an object with an id;
    // - a voice that is not an object, has no id, an id or a name that is not text
    //   (pydantic's `ValidationError`), a language that is not text, or a gender that is a
    //   non-empty list or object (unhashable);
    // - voices that are null, or a non-empty object or text (each item is text, not an object).
    // The Rust adapter gives the error of every other answer that is not Speaches'.
    for (name, escaped) in [
        ("speaches_registry_entry_without_id", "KeyError"),
        ("speaches_registry_entry_not_an_object", "TypeError"),
        ("speaches_voice_without_id", "KeyError"),
        ("speaches_voice_not_an_object", "AttributeError"),
        ("speaches_voices_null", "TypeError"),
        ("speaches_gender_a_list", "TypeError"),
        ("speaches_gender_an_object", "TypeError"),
        ("speaches_voice_id_not_a_string", "ValidationError"),
        ("speaches_voice_name_null", "ValidationError"),
        ("speaches_voice_language_a_number", "AttributeError"),
        ("speaches_voices_an_object", "AttributeError"),
        ("speaches_voices_a_string", "AttributeError"),
    ] {
        let replay = replay(name).await;

        let expected = Outcome::Voices(Err(bad_request(format!(
            "{} did not answer like a Speaches server.",
            replay.base
        ))));
        assert_replay(name, &replay, &[(0, escaped, expected)]);
    }
}

#[tokio::test]
async fn the_registry_is_read_only_as_far_as_the_model_asked_for() {
    // Python checked the registry's shape (`{"data": [...]}`) when it fetched it, and its
    // entries only while looking for a model: an entry without an id after the one asked for
    // spoils neither `is_speaches` nor that model's voices, and is kept. A model past it fails
    // (Python's `KeyError`, ruled as above).
    let name = "speaches_malformed_entry_after_the_match";
    let replay = replay(name).await;

    let expected = Outcome::Voices(Err(bad_request(format!(
        "{} did not answer like a Speaches server.",
        replay.base
    ))));
    assert_replay(name, &replay, &[(2, "KeyError", expected)]);
}

#[tokio::test]
async fn model_ids_that_are_not_text_are_skipped() {
    // Python's set kept them (`5`, `None`, `True`, `1.5`) beside the others, and the speech
    // service only ever asked whether a catalog id was among them: they never matched. The Rust
    // set holds text, so they are left out, and the list still answers. A list or an object as
    // an id stays "not Speaches'" (Python caught its `TypeError`).
    let name = "speaches_installed_ids_not_strings";
    let replay = replay(name).await;

    assert_eq!(
        scenario(name).outcomes[0]["not_strings"],
        json!(["1.5", "5", "None", "True"]),
        "what Python kept"
    );
    assert_eq!(
        replay.outcomes,
        vec![Outcome::Models(Ok(vec!["a/one".to_owned()]))]
    );
    let problems = request_problems(name, &replay);
    assert!(problems.is_empty(), "{problems:?}");
}
