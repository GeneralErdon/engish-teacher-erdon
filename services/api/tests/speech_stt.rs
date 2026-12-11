//! Speech-to-text over the OpenAI-compatible `/audio/transcriptions` API
//! (`vt_api::adapters::openai_stt`), the model list it shares with text-to-speech
//! (`vt_api::adapters::openai_models`), and the client with no read timeout that transcriptions
//! use (`http_client::long_answers`), as the Python api spoke them through the official `openai`
//! SDK (`services/api/src/vt_api/adapters/{openai_stt,openai_models}.py`).
//!
//! The first tests translate `tests/unit/test_openai_stt.py` and keep its names; wiremock stands
//! in for Speaches. Then the golden's `stt_*` scenarios (`tests/golden/speech_adapters.json`) are
//! replayed: the request the SDK sent, and how each answer maps to a text, a status or an error.
//! No request is sent twice: Python built the speech clients with `max_retries=0`. Last come the
//! timeouts, on a paused clock that only the test moves: a transcription waits as long as its own
//! timeout says, past the 30 s the other clients wait between reads.

mod speech_support;

use std::time::Duration;

use serde_json::json;
use vt_api::adapters::http_client::{TIMEOUT, client, client_with, long_answers};
use vt_api::adapters::openai_models::model_status;
use vt_api::adapters::openai_stt::OpenAiSpeechToText;
use vt_api::ports::speech::SpeechToText;
use vt_contracts::speech::ModelStatus;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use speech_support::{
    Call, Outcome, PATIENT, Provider, RawServer, Replay, StillClock, assert_covered, assert_replay,
    assert_replays, connection, failure, finished, held, limited, pass, refused_base, respond_json,
    scenario, seen, url,
};

const MODEL: &str = "Systran/faster-distil-whisper-small.en";
const WAV: &[u8] = b"RIFF....";
/// A turn of about 5.7 s: `30 + 3 * audio_s`.
const TURN_TIMEOUT: Duration = Duration::from_secs(47);

/// The adapter as production builds it: a client with no read timeout, 30 s to connect.
fn stt(base: &str) -> OpenAiSpeechToText {
    OpenAiSpeechToText::new(long_answers(false, TIMEOUT), url(base, "/v1"))
}

fn models(ids: &[&str]) -> ResponseTemplate {
    let data: Vec<_> = ids
        .iter()
        .map(|id| json!({"id": id, "object": "model", "created": 0, "owned_by": "speaches"}))
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": data}))
}

async fn speaches_answering(answer: ResponseTemplate) -> MockServer {
    let speaches = MockServer::start().await;
    Mock::given(any())
        .respond_with(answer)
        .mount(&speaches)
        .await;
    speaches
}

// ---------------------------------------------------------------- test_openai_stt.py

#[tokio::test]
async fn transcribes_english_wav() {
    let speaches = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": " I went home. "})))
        .mount(&speaches)
        .await;

    let text = limited(stt(&speaches.uri()).transcribe(WAV.to_vec(), MODEL, PATIENT)).await;

    assert_eq!(
        text.map_err(|error| failure(&error)),
        Ok("I went home.".to_owned())
    );
    let requests = seen(&speaches).await;
    let [request] = &requests[..] else {
        panic!("one request, not {requests:?}");
    };
    assert_eq!(request.path, "/v1/audio/transcriptions");
    let parts = request.form();
    let part = |name: &str| {
        parts
            .iter()
            .find(|part| part.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("no part {name} in {parts:?}"))
    };
    assert_eq!(part("model").text(), MODEL);
    assert_eq!(part("language").text(), "en");
    assert_eq!(part("file").filename.as_deref(), Some("speech.wav"));
    assert_eq!(part("file").content, WAV);
}

#[tokio::test(start_paused = true)]
async fn sends_the_per_call_timeout() {
    // Python's SDK replaced the client's 30 s with the call's timeout; here the call's is a
    // total timeout, on a client with none between reads.
    let _still = StillClock::hold();
    let speaches = RawServer::start(vec![held(respond_json(200, &json!({"text": "Hi."})))]);
    let stt = stt(&speaches.base());
    let call = tokio::spawn(async move { stt.transcribe(WAV.to_vec(), MODEL, TURN_TIMEOUT).await });
    speaches.arrival().await;

    pass(Duration::from_secs(46)).await;
    assert!(!call.is_finished(), "it gave up before its 47 s");
    pass(Duration::from_secs(2)).await;

    let error = finished(call).await.expect_err("it timed out");
    let expected = connection(format!("{}/v1 did not answer in time.", speaches.base()));
    assert_eq!(failure(&error), expected);
    assert_eq!(speaches.requests().len(), 1, "it is not sent again");
}

#[tokio::test]
async fn failures_become_provider_errors() {
    let speaches = speaches_answering(
        ResponseTemplate::new(404).set_body_json(json!({"detail": "Model not found"})),
    )
    .await;
    let refused = refused_base();

    for (base, reason) in [(speaches.uri(), "not_found"), (refused, "connection")] {
        let error = limited(stt(&base).transcribe(WAV.to_vec(), MODEL, PATIENT))
            .await
            .expect_err("it fails");

        assert_eq!(failure(&error).reason, reason, "{base}");
    }
}

#[tokio::test]
async fn ready() {
    let speaches = speaches_answering(models(&["other", MODEL])).await;

    let status = limited(stt(&speaches.uri()).status(MODEL)).await;

    assert_eq!(
        (status.reachable, status.model_ready, status.detail),
        (true, true, None)
    );
    assert_eq!(status.base_url, format!("{}/v1", speaches.uri()));
}

#[tokio::test]
async fn model_not_downloaded() {
    let speaches = speaches_answering(models(&["other"])).await;

    let status = limited(stt(&speaches.uri()).status(MODEL)).await;

    assert_eq!((status.reachable, status.model_ready), (true, false));
    assert_eq!(
        status.detail.as_deref(),
        Some(format!("The model {MODEL} is not downloaded.").as_str())
    );
}

#[tokio::test]
async fn server_down() {
    let base = refused_base();

    let status = limited(stt(&base).status(MODEL)).await;

    assert_eq!((status.reachable, status.model_ready), (false, false));
    assert_eq!(
        status.detail,
        Some(format!("Could not connect to {base}/v1."))
    );
}

// ---------------------------------------------------------------- the golden

/// Each answer's text, and the request the SDK sent: the form's `model`, `language` and
/// `response_format` before `file`, `accept: application/json`, `authorization: Bearer none`.
/// The text is stripped as Python strips (U+001C to U+001F, U+0085 and U+3000 included), the
/// base URL may end in a slash or have no path, and a JSON answer is read whatever its content
/// type says, as the SDK read it.
const TRANSCRIBED: &[&str] = &[
    "stt_transcribes",
    "stt_strips_as_python_does",
    "stt_base_with_trailing_slash",
    "stt_base_without_path",
    "stt_json_as_plain_text",
];

/// Error answers map as milestone 1's `provider_errors` maps the SDK's errors (the SDK's
/// `Error code: …` text in the detail); a connection that closes or breaks off, or is refused,
/// is a connection error, and an answer later than the call's timeout is a timeout. Each request
/// is sent once.
const FAILED: &[&str] = &[
    "stt_400_json",
    "stt_401",
    "stt_404",
    "stt_429",
    "stt_500_text",
    "stt_500_empty",
    "stt_503_json",
    "stt_closed",
    "stt_truncated",
    "stt_refused",
    "stt_times_out",
];

/// The model list: listed, not listed, an empty or missing list, an item without an id, an
/// error answer and no server; `GET {base}/models` with the SDK's headers.
const STATUSES: &[&str] = &[
    "stt_status_ready",
    "stt_status_not_downloaded",
    "stt_status_empty_list",
    "stt_status_500",
    "stt_status_401",
    "stt_status_refused",
    "stt_status_base_without_path",
    "stt_status_without_data",
    "stt_status_item_without_id",
    "stt_status_json_as_plain_text",
];

/// Where Python let another exception escape: tests of their own rule on them.
const RULED: &[&str] = &[
    "stt_text_null",
    "stt_no_text",
    "stt_not_json",
    "stt_status_not_json",
    "stt_status_times_out",
    "stt_status_data_an_object",
    "stt_status_items_not_objects",
];

/// Runs a recorded speech-to-text scenario on the adapter production builds.
async fn replay(name: &'static str) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.adapter, "stt", "{name}");
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let stt = OpenAiSpeechToText::new(long_answers(false, TIMEOUT), url(&base, &scenario.base));
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        outcomes.push(match call {
            Call::Transcribe {
                wav,
                model,
                timeout_s,
            } => {
                let timeout = Duration::from_secs_f64(*timeout_s);
                let text = limited(stt.transcribe(wav.clone(), model, timeout)).await;
                Outcome::Text(text.map_err(|error| failure(&error)))
            }
            Call::Status { model } => Outcome::Status(limited(stt.status(model)).await),
            other => panic!("{name}: speech-to-text has no {other:?}"),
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
    assert_covered("stt", &[TRANSCRIBED, FAILED, STATUSES, RULED]);
}

#[tokio::test]
async fn transcribes_as_the_sdk_did() {
    assert_replays(TRANSCRIBED, replay).await;
}

#[tokio::test]
async fn failures_map_as_the_sdk_mapped_them_and_are_not_sent_again() {
    assert_replays(FAILED, replay).await;
}

#[tokio::test]
async fn the_model_list_says_what_is_ready() {
    assert_replays(STATUSES, replay).await;
}

#[tokio::test]
async fn an_answer_without_a_text_is_a_connection_error() {
    // Python crashed on each (`AttributeError`): the SDK built its `Transcription` without
    // checking it. As milestone 1 ruled for a model list that is no JSON, the Rust adapter gives
    // the error of an answer that never came.
    for name in ["stt_text_null", "stt_no_text", "stt_not_json"] {
        let replay = replay(name).await;

        let expected = Outcome::Text(Err(connection(format!(
            "Could not connect to {}/v1.",
            replay.base
        ))));
        assert_replay(name, &replay, &[(0, "AttributeError", expected)]);
    }
}

#[tokio::test]
async fn a_model_list_that_is_no_json_is_a_connection_error() {
    // Python crashed (`AttributeError`), though `model_status` never raises; milestone 1 ruled a
    // model list that is no JSON a connection error.
    let name = "stt_status_not_json";
    let replay = replay(name).await;

    let expected = Outcome::Status(ModelStatus {
        base_url: format!("{}/v1", replay.base),
        model: MODEL.to_owned(),
        reachable: false,
        model_ready: false,
        detail: Some(format!("Could not connect to {}/v1.", replay.base)),
    });
    assert_replay(name, &replay, &[(0, "AttributeError", expected)]);
}

#[tokio::test]
async fn a_model_list_whose_models_are_not_objects_lists_none() {
    // Python crashed (`AttributeError`) on a `data` that is an object, or on items that are
    // not objects, even one that is the model's id; as milestone 1's chat model lists ruled,
    // they list nothing, and the server answered.
    for name in ["stt_status_data_an_object", "stt_status_items_not_objects"] {
        let replay = replay(name).await;

        let expected = Outcome::Status(ModelStatus {
            base_url: format!("{}/v1", replay.base),
            model: MODEL.to_owned(),
            reachable: true,
            model_ready: false,
            detail: Some(format!("The model {MODEL} is not downloaded.")),
        });
        assert_replay(name, &replay, &[(0, "AttributeError", expected)]);
    }
}

#[tokio::test]
async fn model_status_times_out_as_its_client_says() {
    // Recorded on a client of 0.3 s; `model_status` takes the client it is given.
    let name = "stt_status_times_out";
    let scenario = scenario(name);
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let Call::Status { model } = &scenario.calls[0] else {
        panic!("{name} asks for a status");
    };

    let status = limited(model_status(
        &client_with(false, scenario.client_timeout()),
        &url(&base, &scenario.base),
        "none",
        model,
    ))
    .await;

    let replay = Replay {
        base,
        outcomes: vec![Outcome::Status(status)],
        requests: provider.requests().await,
    };
    assert_replay(name, &replay, &[]);
}

#[tokio::test]
async fn model_status_sends_the_key_it_is_given() {
    // Local mode lists the router's models with the router's key.
    let speaches = speaches_answering(models(&[MODEL])).await;
    let key = "router".repeat(3) + "2468";

    let status = limited(model_status(
        &client_with(false, PATIENT),
        &url(&speaches.uri(), "/v1/"),
        &key,
        MODEL,
    ))
    .await;

    assert!(status.model_ready, "{status:?}");
    assert_eq!(status.base_url, format!("{}/v1", speaches.uri()));
    let requests = seen(&speaches).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/models");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {key}").as_str())
    );
}

// ---------------------------------------------------------------- timeouts

#[tokio::test(start_paused = true)]
async fn a_transcription_slower_than_30_s_is_waited_for() {
    // A slow CPU takes `30 + 3 * audio_s`: past the 30 s a client waits between reads.
    let _still = StillClock::hold();
    let speaches = RawServer::start(vec![held(respond_json(
        200,
        &json!({"text": " Slow but sure. "}),
    ))]);
    let stt = stt(&speaches.base());
    let call = tokio::spawn(async move { stt.transcribe(WAV.to_vec(), MODEL, TURN_TIMEOUT).await });
    speaches.arrival().await;

    pass(Duration::from_secs(40)).await;
    assert!(!call.is_finished(), "it gave up within its 47 s");
    speaches.release();

    let text = finished(call).await;
    assert_eq!(
        text.map_err(|error| failure(&error)),
        Ok("Slow but sure.".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_with_a_read_timeout_would_have_given_up() {
    // What the paused clock sees: milestone 1's client gives up after 30 s without a byte,
    // whatever the call's timeout, which is why transcriptions use `long_answers`.
    let _still = StillClock::hold();
    let speaches = RawServer::start(vec![held(respond_json(200, &json!({"text": "Hi."})))]);
    let stt = OpenAiSpeechToText::new(client(false), url(&speaches.base(), "/v1"));
    let call = tokio::spawn(async move { stt.transcribe(WAV.to_vec(), MODEL, TURN_TIMEOUT).await });
    speaches.arrival().await;

    pass(Duration::from_secs(31)).await;

    assert!(
        call.is_finished(),
        "a 30 s read timeout fires on the paused clock"
    );
    let error = finished(call).await.expect_err("it timed out");
    assert_eq!(
        failure(&error),
        connection(format!("{}/v1 did not answer in time.", speaches.base()))
    );
}

#[tokio::test(start_paused = true)]
async fn the_model_list_still_gives_up_after_30_s() {
    // Python's client waited 30 s for the model list; the adapter's client now has no read
    // timeout, so the list keeps its 30 s on its own.
    let _still = StillClock::hold();
    let speaches = RawServer::start(vec![held(respond_json(
        200,
        &json!({"object": "list", "data": []}),
    ))]);
    let stt = stt(&speaches.base());
    let call = tokio::spawn(async move { stt.status(MODEL).await });
    speaches.arrival().await;

    pass(Duration::from_secs(29)).await;
    assert!(!call.is_finished(), "it gave up before 30 s");
    pass(Duration::from_secs(2)).await;

    let status = finished(call).await;
    assert_eq!(
        status,
        ModelStatus {
            base_url: format!("{}/v1", speaches.base()),
            model: MODEL.to_owned(),
            reachable: false,
            model_ready: false,
            detail: Some(format!("{}/v1 did not answer in time.", speaches.base())),
        }
    );
}

// ---------------------------------------------------------------- long_answers

#[tokio::test]
async fn long_answers_waits_past_its_connect_timeout() {
    // The connect timeout is all it has: an answer 0.6 s after the request, on a client that
    // connects within 0.2 s, still arrives.
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("late")
                .set_delay(Duration::from_millis(600)),
        )
        .mount(&server)
        .await;
    let http = long_answers(false, Duration::from_millis(200));

    let answer = limited(http.get(server.uri()).send())
        .await
        .expect("an answer");

    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(limited(answer.text()).await.expect("a body"), "late");
}

/// Linux drops the first packet of a connection to a full listen queue, so the connection waits;
/// Windows refuses it.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn long_answers_gives_up_connecting_after_its_connect_timeout() {
    let _still = StillClock::hold();
    let nowhere = speech_support::NoRoom::open();
    let http = long_answers(false, Duration::from_secs(3));
    let base = nowhere.base.clone();
    let call = tokio::spawn(async move { http.get(base).send().await });

    pass(Duration::from_secs(4)).await;

    let error = speech_support::within_real_time(speech_support::REAL_LIMIT, call)
        .await
        .expect("it gave up connecting after 3 s")
        .expect("no panic")
        .expect_err("no connection");
    assert!(error.is_connect(), "{error:?}");
}

#[tokio::test]
async fn long_answers_sends_the_api_user_agent() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    limited(long_answers(false, PATIENT).get(server.uri()).send())
        .await
        .expect("an answer");

    let requests = seen(&server).await;
    assert_eq!(
        requests[0].header("user-agent"),
        Some(speech_support::user_agent().as_str())
    );
}
