//! Speech-to-text on a whisper.cpp server (`vt_api::adapters::whispercpp`), which holds one model
//! at a time, as the Python api spoke to it over a plain `httpx2` client
//! (`services/api/src/vt_api/adapters/whispercpp.py`).
//!
//! The first tests translate `tests/unit/test_whispercpp.py` and keep its names. Python's fake
//! raised httpx2's exceptions; here a raw server does what they stand for:
//! - a refused connection: nothing listens (`ConnectError`);
//! - a connection that waits unanswered until the client's 3 s connect timeout
//!   (`ConnectTimeout`), on the paused clock;
//! - a dropped connection: the server closes it after the request, with no answer
//!   (`RemoteProtocolError`), or in the middle of the answer's body (`ReadError`).
//!
//! Python's `LocalProtocolError` (a request this side could not send) has no counterpart: the
//! adapter builds every request itself. Then the golden's `whispercpp_*` scenarios
//! (`tests/golden/speech_adapters.json`) are replayed: the forms Python sent, the annotations,
//! the texts that are not strings, the error texts, the resend after a dropped connection, and
//! the health check. Last come the timeouts on a paused clock: `/health` gives up after 3 s,
//! `/load` after 120 s, and a transcription after its own timeout, past the 30 s of the other
//! clients.

mod speech_support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use vt_api::adapters::http_client::long_answers;
use vt_api::adapters::whispercpp::{
    CONNECT_TIMEOUT_S, HEALTH_TIMEOUT_S, LOAD_TIMEOUT_S, WhisperCppSpeechToText,
};
use vt_api::domain::speech::SpeechError;
use vt_api::ports::speech::{GpuSpeechToText, SpeechToText};
use vt_contracts::speech::ModelStatus;

use speech_support::{
    Call, Failure, Outcome, Provider, Raw, RawServer, Replay, StillClock, assert_covered,
    assert_replay, assert_replays, connection, engine_unreachable, failure, finished, held,
    limited, pass, raw_answer, refused_base, respond, respond_json, scenario, url,
};

const MODEL_A: &str = "models--g--w/snapshots/r/a.bin";
const MODEL_B: &str = "models--g--w/snapshots/r/b.bin";
const LOAD: &str = "/v1/load";
const TRANSCRIPTION: &str = "/v1/audio/transcriptions";
/// A turn's own timeout: 30 s, and 3 s per second of audio.
const TURN_TIMEOUT: Duration = Duration::from_secs(30);

/// The adapter as production builds it: a client with no read timeout and whisper.cpp's 3 s to
/// connect, with Python's test's models folder.
fn whisper(base: &str) -> WhisperCppSpeechToText {
    WhisperCppSpeechToText::new(
        long_answers(false, Duration::from_secs(CONNECT_TIMEOUT_S)),
        url(base, "/v1"),
        "/models/".to_owned(),
    )
}

fn loaded() -> Raw {
    respond(200, "text/plain", b"Load was successful!")
}

fn heard(text: &str) -> Raw {
    respond_json(200, &json!({"text": text}))
}

fn hello() -> Raw {
    heard(" Hello there.\n")
}

/// The answer arrives 50 ms after the request, so overlapping requests would overlap at the
/// server.
fn slowly(answer: Raw) -> Raw {
    Raw::Delay(Duration::from_millis(50), Box::new(answer))
}

/// The connection closes after the request, with no answer.
fn dropped() -> Raw {
    Raw::Close
}

/// The connection closes in the middle of the answer's body.
fn cut_off() -> Raw {
    Raw::Truncated {
        status: 200,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: br#"{"text": "Hel"#.to_vec(),
        declared: 40,
    }
}

async fn transcribe(stt: &WhisperCppSpeechToText, model: &str) -> Result<String, Failure> {
    limited(stt.transcribe(b"w".to_vec(), model, TURN_TIMEOUT))
        .await
        .map_err(|error| failure(&error))
}

async fn load(stt: &WhisperCppSpeechToText, model: &str) -> Result<(), Failure> {
    limited(stt.load(model))
        .await
        .map_err(|error| failure(&error))
}

/// The model path a `/load` request asked for.
fn loaded_model(server: &RawServer, request: usize) -> String {
    let requests = server.requests();
    let seen = &requests[request];
    assert_eq!(seen.path, LOAD, "request {request} is a load");
    let parts = seen.form();
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert_eq!(parts[0].name.as_deref(), Some("model"));
    parts[0].text()
}

fn paths(server: &RawServer) -> Vec<String> {
    server.paths()
}

fn repeated(path: &str, times: usize) -> Vec<String> {
    vec![path.to_owned(); times]
}

fn base_of(server: &RawServer) -> String {
    format!("{}/v1", server.base())
}

// ---------------------------------------------------------------- test_whispercpp.py

#[tokio::test]
async fn transcribe_posts_the_wav_and_strips_the_text() {
    let gpu = RawServer::start(vec![loaded(), hello()]);
    let stt = whisper(&gpu.base());

    let text = limited(stt.transcribe(b"RIFFdata".to_vec(), MODEL_A, TURN_TIMEOUT)).await;

    assert_eq!(
        text.map_err(|error| failure(&error)),
        Ok("Hello there.".to_owned())
    );
    let requests = gpu.requests();
    let request = requests.last().expect("a request");
    assert_eq!(request.path, TRANSCRIPTION);
    let parts = request.form();
    let part = |name: &str| {
        parts
            .iter()
            .find(|part| part.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("no part {name} in {parts:?}"))
    };
    assert_eq!(part("file").filename.as_deref(), Some("speech.wav"));
    assert_eq!(part("file").content, b"RIFFdata");
    assert_eq!(part("response_format").text(), "json");
    assert_eq!(part("language").text(), "en");
}

#[tokio::test]
async fn annotations_alone_are_not_speech() {
    // For silence or noise, whisper.cpp writes what it heard instead of words: alone, they are
    // nothing the learner said, so the session answers `no_speech`. Beside words, they stay.
    for (said, text) in [
        ("[BLANK_AUDIO]", ""),
        (" [ Silence ]\n", ""),
        ("(music) ♪", ""),
        (" [MUSIC] (applause) ♫ ♬\n", ""),
        ("Hello [laughs]", "Hello [laughs]"),
        ("♪ I like to sing ♪", "♪ I like to sing ♪"),
    ] {
        let gpu = RawServer::start(vec![loaded(), heard(said)]);

        let transcribed = transcribe(&whisper(&gpu.base()), MODEL_A).await;

        assert_eq!(transcribed, Ok(text.to_owned()), "{said:?}");
    }
}

#[tokio::test]
async fn transcribe_loads_a_different_model_first() {
    let gpu = RawServer::start(vec![loaded(), hello(), hello(), loaded(), hello()]);
    let stt = whisper(&gpu.base());

    transcribe(&stt, MODEL_A).await.expect("a text");
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION]);
    assert_eq!(
        loaded_model(&gpu, 0),
        "/models/models--g--w/snapshots/r/a.bin"
    );

    transcribe(&stt, MODEL_A).await.expect("a text");
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION, TRANSCRIPTION]);

    transcribe(&stt, MODEL_B).await.expect("a text");
    assert_eq!(paths(&gpu)[3..], [LOAD, TRANSCRIPTION]);
    assert_eq!(
        loaded_model(&gpu, 3),
        "/models/models--g--w/snapshots/r/b.bin"
    );
}

#[tokio::test]
async fn load_always_asks_the_server() {
    // No route says which model the server holds, and it may have restarted with its startup
    // model since: a conversation start always loads.
    let gpu = RawServer::start(vec![loaded()]);
    let stt = whisper(&gpu.base());

    load(&stt, MODEL_A).await.expect("loaded");
    load(&stt, MODEL_A).await.expect("loaded");

    assert_eq!(paths(&gpu), [LOAD, LOAD]);
    for request in 0..2 {
        assert_eq!(
            loaded_model(&gpu, request),
            "/models/models--g--w/snapshots/r/a.bin"
        );
    }
}

#[tokio::test]
async fn transcribe_right_after_load_does_not_load_again() {
    let gpu = RawServer::start(vec![loaded(), hello()]);
    let stt = whisper(&gpu.base());

    load(&stt, MODEL_A).await.expect("loaded");
    transcribe(&stt, MODEL_A).await.expect("a text");

    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION]);
}

#[tokio::test]
async fn a_load_waits_for_a_transcription_and_its_load() {
    let gpu = RawServer::start(vec![slowly(loaded()), slowly(hello()), slowly(loaded())]);
    let stt = whisper(&gpu.base());

    let (text, done) = limited(async {
        futures::join!(
            stt.transcribe(b"w".to_vec(), MODEL_A, TURN_TIMEOUT),
            stt.load(MODEL_B)
        )
    })
    .await;

    assert!(text.is_ok() && done.is_ok(), "{text:?} {done:?}");
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION, LOAD]);
    assert_eq!(
        loaded_model(&gpu, 0),
        "/models/models--g--w/snapshots/r/a.bin"
    );
    assert_eq!(
        loaded_model(&gpu, 2),
        "/models/models--g--w/snapshots/r/b.bin"
    );
    assert_eq!(gpu.most_active(), 1, "one request at a time");
}

#[tokio::test]
async fn concurrent_loads_are_serialised() {
    let gpu = RawServer::start(vec![slowly(loaded())]);
    let stt = whisper(&gpu.base());

    let (first, second) =
        limited(async { futures::join!(stt.load(MODEL_A), stt.load(MODEL_B)) }).await;

    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    assert_eq!(paths(&gpu), [LOAD, LOAD]);
    assert_eq!(gpu.most_active(), 1, "one request at a time");
}

#[tokio::test]
async fn failed_load_forgets_the_loaded_model() {
    let gpu = RawServer::start(vec![
        loaded(),
        respond_json(400, &json!({"error": "model not found!"})),
        loaded(),
        hello(),
        // The file did not load: the server exited and dropped the connection (the resend too).
        dropped(),
        dropped(),
        loaded(),
        hello(),
    ]);
    let stt = whisper(&gpu.base());
    load(&stt, MODEL_A).await.expect("loaded");

    let refused = load(&stt, MODEL_B).await.expect_err("not loaded");
    assert!(refused.message.contains("model not found!"), "{refused:?}");
    assert!(!refused.unreachable, "{refused:?}");

    transcribe(&stt, MODEL_A).await.expect("a text"); // forgotten: loaded again
    assert_eq!(paths(&gpu), [LOAD, LOAD, LOAD, TRANSCRIPTION]);

    let gone = load(&stt, MODEL_B).await.expect_err("the server is gone");
    assert_eq!(gone, engine_unreachable(&base_of(&gpu)));

    transcribe(&stt, MODEL_A).await.expect("a text"); // forgotten: loaded again
    assert_eq!(paths(&gpu)[4..], [LOAD, LOAD, LOAD, TRANSCRIPTION]);
}

#[tokio::test]
async fn connection_refused_or_dropped_is_engine_unreachable() {
    let refused = refused_base();
    let closing = RawServer::start(vec![dropped()]);
    let cutting = RawServer::start(vec![cut_off()]);

    for base in [refused, closing.base(), cutting.base()] {
        let stt = whisper(&base);

        let on_load = load(&stt, MODEL_A).await.expect_err("unreachable");
        assert_eq!(on_load, engine_unreachable(&format!("{base}/v1")), "{base}");
        assert_eq!(on_load.message, format!("Could not connect to {base}/v1."));

        let on_transcribe = transcribe(&stt, MODEL_A).await.expect_err("unreachable");
        assert_eq!(
            on_transcribe,
            engine_unreachable(&format!("{base}/v1")),
            "{base}"
        );
    }
}

#[tokio::test]
async fn engine_unreachable_carries_the_base_url() {
    // `SpeechError::EngineUnreachable` names the server, without its final slash.
    let base = refused_base();
    let stt = WhisperCppSpeechToText::new(
        long_answers(false, Duration::from_secs(CONNECT_TIMEOUT_S)),
        url(&base, "/v1/"),
        "/models".to_owned(),
    );

    let error = limited(stt.load(MODEL_A)).await.expect_err("unreachable");

    assert_eq!(
        error,
        SpeechError::EngineUnreachable {
            base_url: format!("{base}/v1")
        }
    );
}

#[tokio::test]
async fn a_dropped_connection_is_retried_once() {
    // How a pooled keep-alive connection the server had already closed fails, against a healthy
    // server: as a server that died mid-request does.
    for drop in [dropped(), cut_off()] {
        let gpu = RawServer::start(vec![loaded(), drop.clone(), hello(), hello()]);
        let stt = whisper(&gpu.base());
        load(&stt, MODEL_A).await.expect("loaded");

        assert_eq!(
            transcribe(&stt, MODEL_A).await,
            Ok("Hello there.".to_owned()),
            "{drop:?}"
        );

        assert_eq!(
            paths(&gpu),
            [LOAD, TRANSCRIPTION, TRANSCRIPTION],
            "{drop:?}"
        );
        transcribe(&stt, MODEL_A).await.expect("a text"); // the model is still loaded
        assert_eq!(paths(&gpu)[3..], [TRANSCRIPTION], "{drop:?}");
    }
}

#[tokio::test]
async fn a_load_whose_connection_dropped_is_retried_once() {
    for drop in [dropped(), cut_off()] {
        let gpu = RawServer::start(vec![drop.clone(), loaded(), hello()]);
        let stt = whisper(&gpu.base());

        load(&stt, MODEL_A).await.expect("loaded on the resend");
        transcribe(&stt, MODEL_A).await.expect("a text");

        assert_eq!(paths(&gpu), [LOAD, LOAD, TRANSCRIPTION], "{drop:?}");
    }
}

#[tokio::test]
async fn dropped_twice_is_engine_unreachable() {
    for drop in [dropped(), cut_off()] {
        let gpu = RawServer::start(vec![loaded(), drop.clone()]);
        let stt = whisper(&gpu.base());
        load(&stt, MODEL_A).await.expect("loaded");

        let on_transcribe = transcribe(&stt, MODEL_A).await.expect_err("gone");
        let on_load = load(&stt, MODEL_B).await.expect_err("gone");

        assert_eq!(
            on_transcribe,
            engine_unreachable(&base_of(&gpu)),
            "{drop:?}"
        );
        assert_eq!(on_load, engine_unreachable(&base_of(&gpu)), "{drop:?}");
        let mut expected = repeated(TRANSCRIPTION, 2);
        expected.extend(repeated(LOAD, 2));
        assert_eq!(paths(&gpu)[1..], expected, "{drop:?}");
    }
}

#[tokio::test]
async fn a_refused_connection_is_not_retried() {
    // Nothing answers on the port: the server is not running, and asking again at once would
    // only delay the fallback. A refusal reaches no server to count it, so this checks what it
    // gives; the connect timeout's test below counts.
    let base = refused_base();
    let stt = whisper(&base);

    assert_eq!(
        transcribe(&stt, MODEL_A).await,
        Err(engine_unreachable(&format!("{base}/v1")))
    );
    assert_eq!(
        load(&stt, MODEL_A).await,
        Err(engine_unreachable(&format!("{base}/v1")))
    );
}

/// Linux drops the first packet of a connection to a full listen queue, so the connection waits;
/// Windows refuses it, which `a_refused_connection_is_not_retried` covers.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_connection_that_times_out_is_engine_unreachable_and_not_sent_again() {
    // httpx2's `ConnectTimeout` is a timeout, but nothing answered on the port: unreachable, as
    // a refusal is (Python checked it before timeouts). Sent once: a resend would wait another
    // 3 s, and the call would not have ended.
    let _still = StillClock::hold();
    let nowhere = speech_support::NoRoom::open();
    let stt = Arc::new(whisper(&nowhere.base));

    for call in 0..2 {
        let stt = Arc::clone(&stt);
        let attempt = tokio::spawn(async move {
            if call == 0 {
                stt.transcribe(b"w".to_vec(), MODEL_A, TURN_TIMEOUT).await
            } else {
                stt.load(MODEL_A).await.map(|()| String::new())
            }
        });

        pass(Duration::from_secs(CONNECT_TIMEOUT_S) + Duration::from_millis(500)).await;

        let error = speech_support::within_real_time(speech_support::REAL_LIMIT, attempt)
            .await
            .expect("it gave up after one connect timeout")
            .expect("no panic")
            .expect_err("unreachable");
        assert_eq!(
            failure(&error),
            engine_unreachable(&format!("{}/v1", nowhere.base)),
            "call {call}"
        );
    }
}

#[tokio::test]
async fn a_dropped_retry_that_times_out_is_not_unreachable() {
    // The resend reached a server that answers, if slowly: it is still there.
    let gpu = RawServer::start(vec![
        loaded(),
        dropped(),
        Raw::Delay(Duration::from_secs(1), Box::new(hello())),
    ]);
    let stt = whisper(&gpu.base());
    load(&stt, MODEL_A).await.expect("loaded");

    let slow = limited(stt.transcribe(b"w".to_vec(), MODEL_A, Duration::from_millis(300)))
        .await
        .expect_err("too slow");

    assert_eq!(
        failure(&slow),
        connection(format!("{} did not answer in time.", base_of(&gpu)))
    );
}

#[tokio::test]
async fn unreachable_forgets_the_loaded_model() {
    // Python's fake refused the connection; here the server drops it twice, which is as
    // unreachable.
    let gpu = RawServer::start(vec![loaded(), dropped(), dropped(), loaded(), hello()]);
    let stt = whisper(&gpu.base());
    load(&stt, MODEL_A).await.expect("loaded");
    transcribe(&stt, MODEL_A).await.expect_err("unreachable");

    transcribe(&stt, MODEL_A).await.expect("a text");

    assert_eq!(
        paths(&gpu),
        [LOAD, TRANSCRIPTION, TRANSCRIPTION, LOAD, TRANSCRIPTION]
    );
}

#[tokio::test]
async fn a_transcription_cancelled_while_its_model_loads_loads_it_again() {
    // A conversation stops a transcription when the learner leaves. Python forgot the model
    // before it asked for it, so a load cut short leaves none loaded; and the lock is free.
    let gpu = RawServer::start(vec![held(loaded()), loaded(), hello()]);
    let stt = Arc::new(whisper(&gpu.base()));
    let hearing = Arc::clone(&stt);
    let call = tokio::spawn(async move {
        hearing
            .transcribe(b"w".to_vec(), MODEL_A, TURN_TIMEOUT)
            .await
    });
    gpu.arrival().await;

    call.abort();
    assert!(
        limited(call).await.is_err_and(|error| error.is_cancelled()),
        "cancelled"
    );

    assert_eq!(
        transcribe(&stt, MODEL_A).await,
        Ok("Hello there.".to_owned())
    );
    assert_eq!(paths(&gpu), [LOAD, LOAD, TRANSCRIPTION]);
}

#[tokio::test]
async fn a_transcription_cancelled_while_it_is_heard_keeps_the_model() {
    // Cut short after its load: the model stays loaded (Python's cancellation skipped every
    // `except`), and the lock is free for the next turn.
    let gpu = RawServer::start(vec![loaded(), held(hello()), hello()]);
    let stt = Arc::new(whisper(&gpu.base()));
    load(&stt, MODEL_A).await.expect("loaded");
    let hearing = Arc::clone(&stt);
    let call = tokio::spawn(async move {
        hearing
            .transcribe(b"w".to_vec(), MODEL_A, TURN_TIMEOUT)
            .await
    });
    gpu.arrival().await;
    gpu.arrival().await;

    call.abort();
    assert!(
        limited(call).await.is_err_and(|error| error.is_cancelled()),
        "cancelled"
    );

    assert_eq!(
        transcribe(&stt, MODEL_A).await,
        Ok("Hello there.".to_owned())
    );
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION, TRANSCRIPTION]);
}

#[tokio::test(start_paused = true)]
async fn read_timeout_and_http_errors_are_not_unreachable() {
    let _still = StillClock::hold();
    let gpu = RawServer::start(vec![
        loaded(),
        held(hello()),
        respond_json(500, &json!({"error": "failed to process audio"})),
    ]);
    let stt = Arc::new(whisper(&gpu.base()));
    load(&stt, MODEL_A).await.expect("loaded");

    // A transcription slower than its own timeout (7 s): a timeout, sent once.
    let slow_stt = Arc::clone(&stt);
    let call = tokio::spawn(async move {
        slow_stt
            .transcribe(b"w".to_vec(), MODEL_A, Duration::from_secs(7))
            .await
    });
    gpu.arrival().await;
    gpu.arrival().await;
    pass(Duration::from_secs(6)).await;
    assert!(!call.is_finished(), "it gave up before its 7 s");
    pass(Duration::from_secs(2)).await;
    let slow = finished(call).await.expect_err("too slow");
    assert_eq!(
        failure(&slow),
        connection(format!("{} did not answer in time.", base_of(&gpu)))
    );
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION], "not sent again");

    // An error answer: forgotten, loaded again, failed, and not sent again.
    let failed = stt
        .transcribe(b"w".to_vec(), MODEL_A, TURN_TIMEOUT)
        .await
        .expect_err("an error answer");
    let failed = failure(&failed);
    assert!(
        failed.message.contains("failed to process audio"),
        "{failed:?}"
    );
    assert!(!failed.unreachable, "{failed:?}");
    assert_eq!(failed.reason, "unavailable");
    assert_eq!(paths(&gpu)[2..], [LOAD]);
}

#[tokio::test]
async fn bad_answer_is_a_provider_error() {
    let gpu = RawServer::start(vec![
        loaded(),
        respond(200, "text/plain", b"not json"),
        respond_json(200, &json!({"nope": 1})),
    ]);
    let stt = whisper(&gpu.base());
    load(&stt, MODEL_A).await.expect("loaded");

    for _ in 0..2 {
        let bad = transcribe(&stt, MODEL_A)
            .await
            .expect_err("not whisper.cpp");
        assert!(!bad.unreachable, "{bad:?}");
    }
}

#[tokio::test]
async fn running() {
    let gpu = RawServer::start(vec![
        respond_json(200, &json!({"status": "ok"})),
        respond_json(503, &json!({"status": "loading model"})),
        respond(404, "text/plain", b""),
        dropped(),
    ]);
    let stt = whisper(&gpu.base());

    let mut answers = Vec::new();
    for _ in 0..4 {
        answers.push(limited(stt.running()).await);
    }

    assert_eq!(answers, [true, true, false, false]);
    assert_eq!(
        paths(&gpu),
        repeated("/v1/health", 4),
        "one request each, a dropped one included"
    );
    assert!(!limited(whisper(&refused_base()).running()).await);
}

#[tokio::test]
async fn status() {
    let gpu = RawServer::start(vec![
        respond_json(200, &json!({"status": "ok"})),
        respond_json(503, &json!({"status": "loading model"})),
        respond(404, "text/plain", b""),
    ]);
    let stt = whisper(&gpu.base());

    let ready = limited(stt.status(MODEL_A)).await;
    assert_eq!(
        (ready.base_url.as_str(), ready.model.as_str()),
        (base_of(&gpu).as_str(), MODEL_A)
    );
    assert_eq!((ready.reachable, ready.model_ready), (true, true));

    let loading = limited(stt.status(MODEL_A)).await;
    assert_eq!((loading.reachable, loading.model_ready), (true, false));
    assert_eq!(
        loading.detail.as_deref(),
        Some("whisper.cpp is loading a model.")
    );

    let other = limited(stt.status(MODEL_A)).await;
    assert_eq!((other.reachable, other.model_ready), (false, false));

    let base = refused_base();
    let down = limited(whisper(&base).status(MODEL_A)).await;
    assert_eq!((down.reachable, down.model_ready), (false, false));
    assert_eq!(
        down.detail,
        Some(format!("Could not connect to {base}/v1."))
    );
}

#[tokio::test]
async fn status_explains_other_failures() {
    // A timeout is below, on the paused clock; Python's `LocalProtocolError` has no counterpart.
    let gpu = RawServer::start(vec![dropped()]);

    let gone = limited(whisper(&gpu.base()).status(MODEL_A)).await;

    assert_eq!(
        (gone.reachable, gone.detail),
        (
            false,
            Some(format!("Could not connect to {}.", base_of(&gpu)))
        )
    );
    assert_eq!(gpu.requests().len(), 1, "a status is not sent again");
}

#[tokio::test]
async fn plain_text_error_is_reported() {
    let gpu = RawServer::start(vec![loaded(), respond(500, "text/plain", b"boom")]);
    let stt = whisper(&gpu.base());
    load(&stt, MODEL_A).await.expect("loaded");

    let failed = transcribe(&stt, MODEL_A)
        .await
        .expect_err("an error answer");

    assert!(failed.message.contains("boom"), "{failed:?}");
}

// ---------------------------------------------------------------- the golden

/// The forms Python sent: `/load` with one `model` part (the models folder without its final
/// slashes, `/`, then the model), the transcription with `response_format`, `language` and the
/// `file`; `accept: */*`. A load only when the model differs from the last one loaded.
const SENT: &[&str] = &[
    "whispercpp_transcribes",
    "whispercpp_load_then_transcribe",
    "whispercpp_models_root_slashes",
    "whispercpp_models_root_dot",
    "whispercpp_models_root_slash_only",
    "whispercpp_base_trailing_slash",
];

/// Annotations (`[…]`, `(…)`, ♩♪♫♬) alone are no speech; the text is stripped as Python strips
/// (U+001C to U+001F, U+2028 and U+3000 included), before and after they are taken out. A text
/// that is not a string is Python's `str()` of it (`None`, `5`, and a list, which reads as one
/// annotation). An answer that is no JSON object with a `text` is "did not answer like
/// whisper.cpp", and keeps the loaded model.
///
/// The annotations are Python's regex's: the first closing bracket after an opening one ends
/// it, across lines and over an opening one of the other kind; an opening one never closed is
/// text. Floats print as Python's `repr` (`1.0`, `1e+22`, `-0.0`).
const TEXTS: &[&str] = &[
    "whispercpp_annotations",
    "whispercpp_text_not_a_string",
    "whispercpp_bad_answers",
    "whispercpp_annotations_more",
    "whispercpp_text_not_a_string_more",
];

/// Error answers carry the server's `error` (Python's `str()` of it), else the raw body; every
/// failure forgets the loaded model; a dropped connection is sent again once, at once (a closed
/// one, or a body cut short); twice, or refused, it is unreachable; a timeout is not sent again.
const FAILED: &[&str] = &[
    "whispercpp_load_errors",
    "whispercpp_failed_load_is_forgotten",
    "whispercpp_failed_transcription_is_forgotten",
    "whispercpp_bad_answer_keeps_the_model",
    "whispercpp_dropped_once",
    "whispercpp_load_dropped_once",
    "whispercpp_truncated_once",
    "whispercpp_dropped_twice",
    "whispercpp_refused",
    "whispercpp_times_out",
    "whispercpp_dropped_then_times_out",
    "whispercpp_load_errors_more",
];

/// `/health`: 200 is ready, 503 is loading (still running), anything else is not running, with
/// the error's text in the status; one request each. httpx2 read the whole answer: one cut off
/// in its body, even a 200 or a 503, is a dropped connection, so not running.
const HEALTH: &[&str] = &[
    "whispercpp_running",
    "whispercpp_status",
    "whispercpp_health_cut_off",
];

/// Recorded with Python's `HEALTH_TIMEOUT_S` or `LOAD_TIMEOUT_S` shortened: replayed on the
/// paused clock, with the real constants.
const PATCHED: &[&str] = &[
    "whispercpp_load_times_out",
    "whispercpp_running_times_out",
    "whispercpp_status_times_out",
];

fn whisper_for(scenario: &speech_support::Scenario, base: &str) -> WhisperCppSpeechToText {
    WhisperCppSpeechToText::new(
        long_answers(false, Duration::from_secs(CONNECT_TIMEOUT_S)),
        url(base, &scenario.base),
        scenario.models_root.clone().expect("a models folder"),
    )
}

async fn outcome(stt: &WhisperCppSpeechToText, call: &Call, name: &str) -> Outcome {
    match call {
        Call::Transcribe {
            wav,
            model,
            timeout_s,
        } => {
            let timeout = Duration::from_secs_f64(*timeout_s);
            let text = stt.transcribe(wav.clone(), model, timeout).await;
            Outcome::Text(text.map_err(|error| failure(&error)))
        }
        Call::Load { model } => {
            Outcome::Done(stt.load(model).await.map_err(|error| failure(&error)))
        }
        Call::Status { model } => Outcome::Status(stt.status(model).await),
        Call::Running => Outcome::Value(stt.running().await),
        other => panic!("{name}: whisper.cpp has no {other:?}"),
    }
}

/// Runs a recorded whisper.cpp scenario on the adapter production builds.
async fn replay(name: &'static str) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.adapter, "whispercpp", "{name}");
    assert!(scenario.patched.is_empty(), "{name} needs the paused clock");
    let provider = Provider::serving(scenario).await;
    let base = provider.uri();
    let stt = whisper_for(scenario, &base);
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        outcomes.push(limited(outcome(&stt, call, name)).await);
    }
    Replay {
        base,
        outcomes,
        requests: provider.requests().await,
    }
}

/// Runs a scenario recorded with a shortened timeout, on the paused clock: its delayed answer
/// waits for the test, which moves the clock to one second short of `timeout` (nothing ended),
/// then past it.
async fn replay_paused(name: &'static str, timeout: Duration) -> Replay {
    let scenario = scenario(name);
    assert_eq!(scenario.calls.len(), 1, "{name}: one call");
    let answers: Vec<Raw> = scenario
        .answers
        .iter()
        .map(|answer| match raw_answer(answer) {
            Raw::Delay(_, then) => Raw::Held(then),
            other => other,
        })
        .collect();
    let server = RawServer::start(answers);
    let base = server.base();
    let stt = whisper_for(scenario, &base);
    let call = scenario.calls[0].clone();
    let task = tokio::spawn(async move { outcome(&stt, &call, name).await });
    server.arrival().await;

    let short = timeout
        .checked_sub(Duration::from_secs(1))
        .expect("a timeout of a second or more");
    pass(short).await;
    assert!(!task.is_finished(), "{name}: it gave up before {timeout:?}");
    pass(Duration::from_secs(2)).await;

    let outcomes = vec![finished(task).await];
    Replay {
        base,
        outcomes,
        requests: server.requests(),
    }
}

#[test]
fn every_scenario_is_replayed() {
    assert_covered("whispercpp", &[SENT, TEXTS, FAILED, HEALTH, PATCHED]);
}

#[test]
fn the_timeouts_are_pythons() {
    assert_eq!(
        (CONNECT_TIMEOUT_S, HEALTH_TIMEOUT_S, LOAD_TIMEOUT_S),
        (3, 3, 120)
    );
}

#[tokio::test]
async fn sends_what_python_sent() {
    assert_replays(SENT, replay).await;
}

#[tokio::test]
async fn reads_the_text_as_python_read_it() {
    assert_replays(TEXTS, replay).await;
}

#[tokio::test]
async fn failures_map_as_python_mapped_them() {
    assert_replays(FAILED, replay).await;
}

#[tokio::test]
async fn the_health_check_says_whether_it_runs() {
    assert_replays(HEALTH, replay).await;
}

// ---------------------------------------------------------------- timeouts

#[tokio::test(start_paused = true)]
async fn a_hung_health_check_gives_up_after_3_s() {
    let _still = StillClock::hold();
    let health = Duration::from_secs(HEALTH_TIMEOUT_S);
    for name in [
        "whispercpp_running_times_out",
        "whispercpp_status_times_out",
    ] {
        let replay = replay_paused(name, health).await;

        assert_replay(name, &replay, &[]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_hung_load_gives_up_after_120_s() {
    let _still = StillClock::hold();
    let name = "whispercpp_load_times_out";

    let replay = replay_paused(name, Duration::from_secs(LOAD_TIMEOUT_S)).await;

    assert_replay(name, &replay, &[]);
}

#[tokio::test(start_paused = true)]
async fn a_load_slower_than_30_s_is_waited_for() {
    // A large model loads slowly; a conversation start waits for it, within its 120 s.
    let _still = StillClock::hold();
    let gpu = RawServer::start(vec![held(loaded()), hello()]);
    let stt = Arc::new(whisper(&gpu.base()));
    let loading = Arc::clone(&stt);
    let call = tokio::spawn(async move { loading.load(MODEL_A).await });
    gpu.arrival().await;

    pass(Duration::from_secs(90)).await;
    assert!(!call.is_finished(), "it gave up within its 120 s");
    gpu.release();

    assert_eq!(
        finished(call).await.map_err(|error| failure(&error)),
        Ok(())
    );
    transcribe(&stt, MODEL_A).await.expect("a text");
    assert_eq!(paths(&gpu), [LOAD, TRANSCRIPTION], "the model stays loaded");
}

#[tokio::test(start_paused = true)]
async fn a_load_that_times_out_is_forgotten() {
    let _still = StillClock::hold();
    let gpu = RawServer::start(vec![held(loaded()), loaded(), hello()]);
    let stt = Arc::new(whisper(&gpu.base()));
    let loading = Arc::clone(&stt);
    let call = tokio::spawn(async move { loading.load(MODEL_A).await });
    gpu.arrival().await;

    pass(Duration::from_secs(LOAD_TIMEOUT_S + 1)).await;
    let slow = finished(call).await.expect_err("too slow");
    assert_eq!(
        failure(&slow),
        connection(format!("{} did not answer in time.", base_of(&gpu)))
    );

    transcribe(&stt, MODEL_A).await.expect("a text");
    assert_eq!(paths(&gpu), [LOAD, LOAD, TRANSCRIPTION]);
}

#[tokio::test(start_paused = true)]
async fn a_transcription_slower_than_30_s_is_waited_for() {
    let _still = StillClock::hold();
    let gpu = RawServer::start(vec![loaded(), held(hello())]);
    let stt = Arc::new(whisper(&gpu.base()));
    load(&stt, MODEL_A).await.expect("loaded");
    let hearing = Arc::clone(&stt);
    let call = tokio::spawn(async move {
        hearing
            .transcribe(b"w".to_vec(), MODEL_A, Duration::from_secs(47))
            .await
    });
    gpu.arrival().await;
    gpu.arrival().await;

    pass(Duration::from_secs(40)).await;
    assert!(!call.is_finished(), "it gave up within its 47 s");
    gpu.release();

    assert_eq!(
        finished(call).await.map_err(|error| failure(&error)),
        Ok("Hello there.".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn the_health_check_does_not_wait_for_a_transcription() {
    // Python's `running` and `status` took no lock: while a slow transcription holds it, the
    // health check is asked at once, and still gives up after its own 3 s.
    let _still = StillClock::hold();
    let gpu = RawServer::start(vec![
        loaded(),
        held(hello()),
        held(respond_json(200, &json!({"status": "ok"}))),
    ]);
    let stt = Arc::new(whisper(&gpu.base()));
    load(&stt, MODEL_A).await.expect("loaded");
    let hearing = Arc::clone(&stt);
    let transcription = tokio::spawn(async move {
        hearing
            .transcribe(b"w".to_vec(), MODEL_A, Duration::from_secs(47))
            .await
    });
    gpu.arrival().await;
    gpu.arrival().await;
    let asking = Arc::clone(&stt);
    let status = tokio::spawn(async move { asking.status(MODEL_A).await });
    gpu.arrival().await;

    pass(Duration::from_secs(HEALTH_TIMEOUT_S + 1)).await;

    assert_eq!(
        finished(status).await,
        ModelStatus {
            base_url: base_of(&gpu),
            model: MODEL_A.to_owned(),
            reachable: false,
            model_ready: false,
            detail: Some(format!("{} did not answer in time.", base_of(&gpu))),
        }
    );
    assert!(
        !transcription.is_finished(),
        "the transcription has its 47 s"
    );
    gpu.release();
    gpu.release();
    assert_eq!(
        finished(transcription)
            .await
            .map_err(|error| failure(&error)),
        Ok("Hello there.".to_owned())
    );
}
