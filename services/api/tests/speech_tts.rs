//! Text-to-speech over the OpenAI-compatible `/audio/speech` API
//! (`vt_api::adapters::openai_tts`), as the Python api spoke it through the official `openai`
//! SDK (`services/api/src/vt_api/adapters/openai_tts.py`): Kokoro or Piper on Speaches in
//! services mode, Kokoro on the llama.cpp router in local mode.
//!
//! The first tests translate `tests/unit/test_openai_tts.py` and keep its names. Python's fake
//! chose how the audio was cut into chunks; here a raw server sends each chunk only once the test
//! has read the one before, so the chunks the adapter yields are as certain. Then the golden's
//! `tts_*` scenarios (`tests/golden/speech_adapters.json`) are replayed: the JSON body the SDK
//! sent (the speed times the factor, `extra_body` merged over it, Piper's `sample_rate` over
//! that), the audio, and the errors, each request sent once.

mod speech_support;

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use vt_api::adapters::http_client::{client, client_with};
use vt_api::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use vt_api::domain::speech::{KOKORO_ALIAS, LOCAL_VOICE, SpeechError, VoiceChoice};
use vt_api::ports::speech::TextToSpeech;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

use speech_support::{
    Call, Failure, Outcome, PATIENT, Provider, REAL_LIMIT, Raw, RawServer, Replay, Seen,
    StillClock, assert_covered, assert_replay, assert_replays, audio_outcome, bearer, connection,
    drain, failure, limited, pass, refused_base, request_problems, scenario, seen, url,
    within_real_time,
};

const MODEL: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";
const PIPER_MODEL: &str = "speaches-ai/piper-en_US-lessac-medium";
/// The router's key in Python's test.
const ROUTER_KEY: &str = "router-key";

fn kokoro() -> VoiceChoice {
    VoiceChoice {
        model: MODEL.to_owned(),
        voice: "af_heart".to_owned(),
        speed: 0.95,
        sample_rate_hz: None,
    }
}

fn piper() -> VoiceChoice {
    VoiceChoice {
        model: PIPER_MODEL.to_owned(),
        voice: "lessac".to_owned(),
        speed: 1.0,
        sample_rate_hz: Some(24_000),
    }
}

/// Kokoro on the router: the catalog's id is a repository, the router's name is `kokoro`.
fn local_kokoro(speed: f64) -> VoiceChoice {
    VoiceChoice {
        model: LOCAL_VOICE.model_id.clone(),
        voice: "af_heart".to_owned(),
        speed,
        sample_rate_hz: None,
    }
}

/// Services mode: Speaches, no key.
fn tts(base: &str) -> OpenAiTextToSpeech {
    OpenAiTextToSpeech::new(
        client_with(false, PATIENT),
        url(base, "/v1"),
        "none".to_owned(),
        TtsOptions::default(),
    )
}

/// As local mode wires it in Python's test: streamed audio, the speed scaled by 1.1, the alias.
fn local(base: &str) -> OpenAiTextToSpeech {
    let mut extra_body = serde_json::Map::new();
    extra_body.insert("stream_format".to_owned(), json!("audio"));
    OpenAiTextToSpeech::new(
        client_with(false, PATIENT),
        url(base, "/v1"),
        ROUTER_KEY.to_owned(),
        TtsOptions {
            extra_body,
            speed_factor: 1.1,
            model_aliases: BTreeMap::from([(
                LOCAL_VOICE.model_id.clone(),
                KOKORO_ALIAS.to_owned(),
            )]),
        },
    )
}

async fn answering(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    server
}

fn pcm(data: &[u8]) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "audio/pcm")
        .set_body_bytes(data.to_vec())
}

async fn speak(tts: &OpenAiTextToSpeech, voice: &VoiceChoice) -> Result<Vec<Bytes>, Failure> {
    match drain(tts.synthesize("Nice!", voice)).await {
        (chunks, None) => Ok(chunks),
        (_, Some(error)) => Err(failure(&error)),
    }
}

/// The next chunk of a stream that streams on real sockets.
async fn next_chunk(
    stream: &mut BoxStream<'static, Result<Bytes, SpeechError>>,
) -> Option<Vec<u8>> {
    limited(stream.next())
        .await
        .map(|chunk| chunk.expect("a chunk").to_vec())
}

fn bodies(requests: &[Seen]) -> Vec<Value> {
    requests.iter().map(Seen::json).collect()
}

// ---------------------------------------------------------------- test_openai_tts.py

#[tokio::test]
async fn streams_raw_pcm_from_kokoro() {
    let speaches = RawServer::start(vec![Raw::Paced(vec![
        b"\x01\x00\x02\x00".to_vec(),
        b"\x03\x00".to_vec(),
    ])]);
    let tts = tts(&speaches.base());
    let mut stream = tts.synthesize("Nice!", &kokoro());

    assert_eq!(
        next_chunk(&mut stream).await,
        Some(b"\x01\x00\x02\x00".to_vec())
    );
    speaches.release();
    assert_eq!(next_chunk(&mut stream).await, Some(b"\x03\x00".to_vec()));
    assert_eq!(next_chunk(&mut stream).await, None);

    let requests = speaches.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/audio/speech");
    assert_eq!(
        requests[0].json(),
        json!({
            "model": MODEL,
            "voice": "af_heart",
            "input": "Nice!",
            "response_format": "pcm",
            "speed": 0.95,
        })
    );
}

#[tokio::test]
async fn piper_asks_for_24k() {
    let speaches = answering(pcm(b"\x01\x00")).await;
    let tts = tts(&speaches.uri());

    speak(&tts, &piper()).await.expect("audio");
    speak(&tts, &kokoro()).await.expect("audio");

    let bodies = bodies(&seen(&speaches).await);
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["sample_rate"], json!(24_000));
    assert!(bodies[1].get("sample_rate").is_none(), "{}", bodies[1]);
}

#[tokio::test]
async fn a_sample_split_at_every_byte_comes_whole() {
    // The server sends one byte at a time, each once the test has read what it could: every
    // second byte completes a sample, and the last, odd one is dropped.
    let audio = b"\x01\x02\x03\x04\x05\x06\x07";
    let speaches = RawServer::start(vec![Raw::Paced(
        audio.iter().map(|byte| vec![*byte]).collect(),
    )]);
    let tts = tts(&speaches.base());
    let mut stream = tts.synthesize("Nice!", &kokoro());

    for (index, byte) in audio.iter().enumerate() {
        let last = index + 1 == audio.len();
        if index % 2 == 1 {
            let sample = vec![audio[index - 1], *byte];
            assert_eq!(next_chunk(&mut stream).await, Some(sample), "byte {index}");
        } else if !last {
            let early = tokio::time::timeout(Duration::from_millis(100), stream.next()).await;
            assert!(
                early.is_err(),
                "byte {index}: a chunk of half a sample: {early:?}"
            );
        }
        if !last {
            speaches.release();
        }
    }
    assert_eq!(
        next_chunk(&mut stream).await,
        None,
        "the last odd byte is dropped"
    );
}

#[tokio::test]
async fn never_splits_a_sample() {
    let speaches = RawServer::start(vec![Raw::Paced(vec![
        b"\x01".to_vec(),
        b"\x00\x02".to_vec(),
        b"\x00\x03\x00".to_vec(),
    ])]);
    let tts = tts(&speaches.base());
    let mut stream = tts.synthesize("Nice!", &kokoro());

    // One byte is half a sample: nothing to yield yet.
    let early = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
    assert!(early.is_err(), "a chunk before a whole sample: {early:?}");
    speaches.release();
    assert_eq!(next_chunk(&mut stream).await, Some(b"\x01\x00".to_vec()));
    speaches.release();
    assert_eq!(
        next_chunk(&mut stream).await,
        Some(b"\x02\x00\x03\x00".to_vec())
    );
    assert_eq!(next_chunk(&mut stream).await, None);
}

#[tokio::test]
async fn failures_become_provider_errors() {
    let speaches =
        answering(ResponseTemplate::new(404).set_body_json(json!({"detail": "Model not found"})))
            .await;
    let refused = refused_base();

    for (base, reason) in [(speaches.uri(), "not_found"), (refused, "connection")] {
        let error = speak(&tts(&base), &kokoro()).await.expect_err("it fails");

        assert_eq!(error.reason, reason, "{base}");
    }
}

#[tokio::test]
async fn status() {
    let model = json!({"id": MODEL, "object": "model", "created": 0, "owned_by": "speaches"});
    let speaches = answering(
        ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": [model]})),
    )
    .await;

    let status = limited(tts(&speaches.uri()).status(MODEL)).await;

    assert_eq!((status.model.as_str(), status.model_ready), (MODEL, true));
}

#[tokio::test]
async fn tts_sends_stream_format_and_scaled_speed() {
    // The learner's speed keeps its meaning: the router's Kokoro gets it scaled. The model is
    // the router's name for the catalog's Kokoro.
    let router = RawServer::start(vec![Raw::Paced(vec![
        b"\x01\x00\x02\x00".to_vec(),
        b"\x03\x00".to_vec(),
    ])]);
    let tts = local(&router.base());
    let mut stream = tts.synthesize("Nice!", &local_kokoro(0.95));

    assert_eq!(
        next_chunk(&mut stream).await,
        Some(b"\x01\x00\x02\x00".to_vec())
    );
    router.release();
    assert_eq!(next_chunk(&mut stream).await, Some(b"\x03\x00".to_vec()));
    assert_eq!(next_chunk(&mut stream).await, None);

    let requests = router.requests();
    assert_eq!(requests[0].path, "/v1/audio/speech");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {ROUTER_KEY}").as_str())
    );
    assert_eq!(
        requests[0].json(),
        json!({
            "model": KOKORO_ALIAS,
            "voice": "af_heart",
            "input": "Nice!",
            "response_format": "pcm",
            "stream_format": "audio",
            // The product itself, as Python computed it (1.045 to the last bit).
            "speed": 0.95 * 1.1,
        })
    );
}

#[tokio::test]
async fn tts_merges_its_extra_body_with_pipers_sample_rate() {
    // Both apply to a Piper voice; neither leaks into the next request; a model the aliases do
    // not name is sent as it is.
    let router = answering(pcm(b"\x01\x00")).await;
    let tts = local(&router.uri());

    speak(&tts, &piper()).await.expect("audio");
    speak(&tts, &local_kokoro(1.0)).await.expect("audio");
    speak(&tts, &piper()).await.expect("audio");

    let bodies = bodies(&seen(&router).await);
    let [piper_body, kokoro_body, piper_again] = &bodies[..] else {
        panic!("three requests, not {bodies:?}");
    };
    assert_eq!(piper_body["model"], json!(PIPER_MODEL));
    assert_eq!(piper_body["sample_rate"], json!(24_000));
    assert_eq!(piper_body["stream_format"], json!("audio"));
    // 1.0 times 1.1 is 1.1 exactly.
    assert_eq!(piper_body["speed"], json!(1.1));
    assert!(kokoro_body.get("sample_rate").is_none(), "{kokoro_body}");
    assert_eq!(kokoro_body["stream_format"], json!("audio"));
    assert_eq!(piper_again, piper_body);
}

#[tokio::test]
async fn tts_default_options_send_neither_stream_format_nor_scaled_speed() {
    // Docker's wiring passes none of the options: requests stay as they were.
    let speaches = answering(pcm(b"\x01\x00")).await;

    speak(&tts(&speaches.uri()), &local_kokoro(0.95))
        .await
        .expect("audio");

    let requests = seen(&speaches).await;
    let body = &bodies(&requests)[0];
    assert_eq!(body["model"], json!(LOCAL_VOICE.model_id));
    assert_eq!(body["speed"], json!(0.95));
    assert!(body.get("stream_format").is_none(), "{body}");
}

#[tokio::test]
async fn tts_status_asks_for_the_routers_name() {
    // The router lists its models by alias: Kokoro is ready when `kokoro` is listed.
    let listed: Vec<Value> = [KOKORO_ALIAS, "gemma-3-4b-it"]
        .iter()
        .map(|name| json!({"id": name, "object": "model", "created": 0, "owned_by": "llamacpp"}))
        .collect();
    let router = answering(
        ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": listed})),
    )
    .await;

    let status = limited(local(&router.uri()).status(&LOCAL_VOICE.model_id)).await;

    assert_eq!((status.reachable, status.model_ready), (true, true));
    let requests = seen(&router).await;
    assert_eq!(requests.last().expect("a request").path, "/v1/models");
}

// ---------------------------------------------------------------- the golden

/// The request the SDK sent (`accept: application/octet-stream`, the key, the JSON body) and the
/// audio streamed back: whole samples, the last odd byte dropped, none at all, chunks of any
/// size. The body's speed is the voice's times the factor, to the last bit; `sample_rate` only
/// for a voice that has one (not 0); `extra_body` over the body, and Piper's rate over that.
const SPOKEN: &[&str] = &[
    "tts_kokoro",
    "tts_chunked",
    "tts_odd_length_drops_the_last_byte",
    "tts_empty_audio",
    "tts_piper_asks_for_24k",
    "tts_zero_rate_is_not_sent",
    "tts_speeds",
    "tts_base_without_path",
    "tts_local_kokoro",
    "tts_local_piper_and_kokoro",
    "tts_extra_body_overrides_the_body",
    "tts_unaliased_model_is_sent_as_it_is",
];

/// Error answers map as milestone 1's `provider_errors` maps the SDK's errors; a closed or
/// refused connection is a connection error, an answer slower than the client's read timeout a
/// timeout. Each request is sent once.
const FAILED: &[&str] = &[
    "tts_404",
    "tts_400_json",
    "tts_401",
    "tts_500_text",
    "tts_500_empty",
    "tts_refused",
    "tts_closed",
    "tts_times_out",
    "tts_local_401",
];

/// The model list, by the router's name in local mode.
const STATUSES: &[&str] = &[
    "tts_status_ready",
    "tts_status_not_downloaded",
    "tts_status_404",
    "tts_status_refused",
    "tts_local_status_uses_the_alias",
];

/// Python let an exception escape, or put the router's key in its message: tests of their own.
const RULED: &[&str] = &[
    "tts_dropped_after_first_chunk",
    "tts_stalls_after_first_chunk",
    "tts_local_error_echoes_the_key",
    "tts_local_status_echoes_the_key",
];

/// Runs a recorded text-to-speech scenario, on milestone 1's client with the recorded timeout.
async fn replay(name: &'static str) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.adapter, "tts", "{name}");
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let key = if scenario.local {
        bearer()
    } else {
        "none".to_owned()
    };
    let options = TtsOptions {
        extra_body: scenario.extra_body.clone().unwrap_or_default(),
        speed_factor: scenario.speed_factor.expect("a speed factor"),
        model_aliases: scenario.aliases.clone().unwrap_or_default(),
    };
    let tts = OpenAiTextToSpeech::new(
        client_with(false, scenario.client_timeout()),
        url(&base, &scenario.base),
        key,
        options,
    );
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        outcomes.push(match call {
            Call::Synthesize { text, voice } => {
                audio_outcome(tts.synthesize(text, &voice.choice())).await
            }
            Call::Status { model } => Outcome::Status(limited(tts.status(model)).await),
            other => panic!("{name}: text-to-speech has no {other:?}"),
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
    assert_covered("tts", &[SPOKEN, FAILED, STATUSES, RULED]);
}

#[test]
fn the_default_options_are_services_modes() {
    let options = TtsOptions::default();

    assert!(options.extra_body.is_empty());
    assert!(options.model_aliases.is_empty());
    assert_eq!(json!(options.speed_factor), json!(1.0));
}

#[tokio::test]
async fn speaks_as_the_sdk_did() {
    assert_replays(SPOKEN, replay).await;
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
async fn a_voice_that_breaks_off_is_a_connection_error_after_its_audio() {
    // Python let httpx2's `RemoteProtocolError` escape mid-stream (the golden says so), and the
    // conversation's speaker crashed; as milestone 1 ruled for a chat stream, it is the
    // connection error of the other paths, after the audio that came.
    let name = "tts_dropped_after_first_chunk";
    let replay = replay(name).await;

    let expected = Outcome::Audio {
        audio: b"\x01\x00\x02\x00".to_vec(),
        error: Some(connection(format!(
            "Could not connect to {}/v1.",
            replay.base
        ))),
    };
    assert_replay(name, &replay, &[(0, "RemoteProtocolError", expected)]);
}

#[tokio::test]
async fn a_voice_that_stalls_times_out_after_its_audio() {
    // Python let httpx2's `ReadTimeout` escape; here it is the timeout of the other paths.
    let name = "tts_stalls_after_first_chunk";
    let replay = replay(name).await;

    let expected = Outcome::Audio {
        audio: b"\x01\x00\x02\x00".to_vec(),
        error: Some(connection(format!(
            "{}/v1 did not answer in time.",
            replay.base
        ))),
    };
    assert_replay(name, &replay, &[(0, "ReadTimeout", expected)]);
}

#[tokio::test]
async fn the_routers_key_never_reaches_a_message() {
    // Python passed no key to `provider_error` here, so a router that repeated its key had it
    // in the message (the golden says so). Secrets never appear in errors (Global Constraints):
    // the key is redacted as milestone 1's chat adapters redact it.
    let name = "tts_local_error_echoes_the_key";
    let replay = replay(name).await;
    let recorded = scenario(name).outcomes[0]["error"]["message"]
        .as_str()
        .expect("a message");
    assert!(
        recorded.contains(&bearer()),
        "Python's message held the key"
    );

    let expected = Outcome::Audio {
        audio: Vec::new(),
        error: Some(Failure {
            reason: "bad_request".to_owned(),
            message: recorded.replace(&bearer(), "[API key]"),
            unreachable: false,
        }),
    };
    assert_eq!(replay.outcomes, vec![expected]);
    let problems = request_problems(name, &replay);
    assert!(problems.is_empty(), "{problems:?}");
}

#[tokio::test]
async fn the_routers_key_never_reaches_a_status() {
    // The model list kept the key out of its detail neither (Python passed none); it is
    // redacted there too.
    let name = "tts_local_status_echoes_the_key";
    let replay = replay(name).await;
    let recorded = scenario(name).outcomes[0]["status"]["detail"]
        .as_str()
        .expect("a detail");
    assert!(recorded.contains(&bearer()), "Python's detail held the key");

    let Outcome::Status(status) = &replay.outcomes[0] else {
        panic!("a status, not {:?}", replay.outcomes);
    };
    assert_eq!(
        status.detail.as_deref(),
        Some(recorded.replace(&bearer(), "[API key]").as_str())
    );
    assert_eq!(
        (status.reachable, status.model_ready, status.model.as_str()),
        (false, false, KOKORO_ALIAS)
    );
    let problems = request_problems(name, &replay);
    assert!(problems.is_empty(), "{problems:?}");
}

// ---------------------------------------------------------------- timeouts

#[tokio::test(start_paused = true)]
async fn a_reply_spoken_for_longer_than_30_s_is_not_cut() {
    // Milestone 1's client waits 30 s between reads and has no total timeout: a long reply
    // that keeps coming is heard to its end.
    let _still = StillClock::hold();
    let speaches = RawServer::start(vec![Raw::Paced(vec![
        b"\x01\x00".to_vec(),
        b"\x02\x00".to_vec(),
        b"\x03\x00".to_vec(),
    ])]);
    let tts = OpenAiTextToSpeech::new(
        client(false),
        url(&speaches.base(), "/v1"),
        "none".to_owned(),
        TtsOptions::default(),
    );
    let mut stream = tts.synthesize("Nice!", &kokoro());
    let mut heard = Vec::new();

    for _ in 0..2 {
        let chunk = within_real_time(REAL_LIMIT, stream.next())
            .await
            .expect("a chunk comes")
            .expect("the stream goes on")
            .expect("audio");
        heard.extend_from_slice(&chunk);
        pass(Duration::from_secs(20)).await;
        speaches.release();
    }
    let rest = within_real_time(REAL_LIMIT, drain(stream))
        .await
        .expect("the stream ends");

    assert!(rest.1.is_none(), "{:?}", rest.1);
    heard.extend(rest.0.iter().flat_map(|chunk| chunk.to_vec()));
    assert_eq!(heard, b"\x01\x00\x02\x00\x03\x00");
}
