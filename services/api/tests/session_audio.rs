//! The conversation session (`vt_api::realtime::session`) as the learner speaks and the tutor
//! answers aloud: the microphone's buffer and its cut at `max_turn_s`, the transcription, the
//! switch from whisper.cpp (GPU) to Speaches, and the tutor's voice (Python's `_Speaker`), as the
//! Python api's `realtime/session.py`.
//!
//! The tests translate the audio, transcription, voice and GPU cases of
//! `tests/unit/test_session.py` (lines 666-1230, and 2015), keep their names and cite each one's
//! line; a parametrized case runs its parameters in one test. The fakes are `session_support`'s.
//!
//! Where Python reached into the service, these tests go through it:
//! - Python replaced `SpeechService.for_session` with an `AsyncMock` to put a conversation on the
//!   GPU, or to give it a GPU problem. Here the saved settings and the fakes lead the real service
//!   there: whisper.cpp chosen with its model in the folder ([`Fixture::put_on_the_gpu`]), the
//!   server stopped, no models folder, no model, or a model that does not load.
//! - `test_a_long_turn_is_cut_not_lost` spied on `speech.transcribe` for the audio's length; here
//!   the timeout the recognizer is given (`transcription_timeout_s`) says it.
//! - Python's clock ticked 100 ms per read; here the fakes move the paused clock, so the
//!   transcription's time (`stt_ms`) and the voice's first audio are exact.
//!
//! The order of what Python sent while the tutor speaks, is cut, loses its voice, or loses the
//! GPU is recorded in `tests/golden/session_audio.json` (`tests/golden/record_session_audio.py`)
//! and compared per stream: each turn's reply, each turn's voice (its chunks included), the
//! corrections and the errors, each in order, and the turns' milestones (`session.ready`,
//! `transcript.final`, the ends of the text and of the voice, `turn.metrics` and the errors) in
//! their one order. How a reply's chunks interleave with its voice's depends on the scheduler,
//! and is not compared.
//!
//! One divergence from that recording is deliberate (2026-12-18, `grounding_support`): the fake
//! correction quotes "have went", so on a turn whose learner did not write it the correction now
//! comes as "nothing to fix" (the learner's words, no items), in the same place.
//!
//! Python behaviour these tests keep, which no Python test checked:
//! - Review Focus 1: no chunk of the tutor's voice goes out after its reply's
//!   `assistant.text.done` with `interrupted: true`, nor after its `assistant.audio.done`, nor
//!   once the interrupt has returned; Python's order is the text's end, then the voice's.
//! - A voice cut after its reply was all written: the text's end is not interrupted, and neither
//!   is the reply in the record; only `assistant.audio.done` is (`interrupted: true`), and no
//!   `turn.metrics` follows.
//! - A reply that fails (`llm_failed`) once its voice began ends the voice with
//!   `assistant.audio.done` and `interrupted: true`.
//! - Once the voice fails (`tts_failed`), the rest of the reply is not asked of it, even the
//!   sentences written afterwards; the text goes on.
//! - Whether a reply is spoken is settled when it starts: `session.update` applies from the next
//!   reply on.
//! - A sentence with nothing to say (emoji, Markdown) is not asked of the voice, and a reply with
//!   nothing to say sends neither `assistant.audio.started` nor `assistant.audio.done`.
//! - Audio sent before `session.start` is buffered up to the service's default `max_turn_s`
//!   (not the saved one), and stays for the first commit after the start. A buffer already over
//!   the conversation's limit takes nothing more, and the turn is cut, but not shortened.
//! - The cut, like the audio, belongs to one commit: the next turn starts afresh, and a commit
//!   before the start clears both.
//! - A recording of exactly `MIN_SPEECH_S` (0.3 s) is speech.
//! - The GPU's warning comes before a missing model's at the start. The turn that finds the GPU
//!   gone warns before it is transcribed on Speaches (with the same WAV and timeout); when
//!   Speaches fails too, that turn is `stt_failed` and the next one goes straight to Speaches.
//! - A second `session.start` chooses the speech again: it tries the GPU again, and warns again
//!   if it is still gone.
//! - A transcription stopped by the end of the conversation is abandoned: its answer is never
//!   awaited (`FakeStt::answered` stays 0).

mod grounding_support;
mod session_support;
mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Value, json};
use session_support::{
    CORRECTED, Fixture, Frame, GPU_PATH, HALF_A_SECOND, KOKORO_INT8, MEDIUM_Q5, REPLY, STT_MODEL,
    close, commit, corrected_turns, default_voice, done, end, error_event, handled,
    interrupt as interrupt_event, item, not_started, provider_error, ready_on_the_environment, say,
    settle, speak, start, start_speaking, text, update, within,
};
use vt_api::domain::audio::to_wav;
use vt_api::domain::llm::{ChatMessage, ProviderErrorReason};
use vt_api::domain::notebook::session::{NoteCorrection, Turn};
use vt_api::domain::speech::{SpeechError, VoiceChoice, transcription_timeout_s};
use vt_api::realtime::session::ConversationSession;
use vt_contracts::speech::SttEngine;
use vt_contracts::ws::{
    AssistantAudioDone, AssistantAudioStarted, ErrorCode, ErrorEvent, InputSource,
    PROTOCOL_VERSION, ServerEvent, TranscriptFinal, TurnMetrics,
};

const GOLDEN: &str = include_str!("golden/session_audio.json");

/// Bytes in a second of microphone audio: 16 kHz, 16-bit, mono.
const SECOND: usize = 32_000;
/// The WAV header `to_wav` writes before the samples.
const WAV_HEADER: usize = 44;

/// `_commit_audio`'s and `_run_voice`'s messages.
const AUDIO_TOO_SHORT: &str = "Too short: press the mic, speak, then press it again.";
const NO_SPEECH: &str = "I did not catch that. Try again, closer to the mic.";

/// `_GPU_STOPPED`.
const GPU_STOPPED: &str =
    "whisper.cpp (GPU) stopped answering: Speaches transcribes the rest of this conversation.";

/// `_gpu_unavailable`'s four messages.
const GPU_NOT_RUNNING: &str = "whisper.cpp (GPU) is not running: Speaches transcribes this \
                               conversation. Start it with `just voice gpu`, or choose Speaches \
                               in Settings → Voice.";
const GPU_NO_MODELS_DIR: &str = "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models folder \
                                 it shares with the api: Speaches transcribes this conversation \
                                 (see docs/configuration.md).";
const GPU_NO_MODEL: &str = "No whisper.cpp (GPU) model is downloaded: Speaches transcribes this \
                            conversation. Download one in Settings → Voice, or run `just voice \
                            gpu`.";
const GPU_LOAD_FAILED: &str = "whisper.cpp (GPU) could not load Whisper medium (English, 5-bit), \
                               perhaps for lack of GPU memory: Speaches transcribes this \
                               conversation. Choose a smaller GPU model in Settings → Voice.";

/// `_MISSING`'s warning for the voice.
const VOICE_MISSING: &str = "The chosen model for the tutor's voice is not installed: the \
                             default is used meanwhile. Download it, or pick another, in Settings \
                             → Voice.";

const SPEACHES_URL: &str = "http://localhost:8000/v1";
const GPU_URL: &str = "http://localhost:8002/v1";
/// What a speech server that does not answer fails with (the recorder's `STT_FAILURE` and
/// `TTS_FAILURE`).
const CONNECTION_FAILED: &str = "Could not connect to http://localhost:8000/v1.";
/// The recorder's `CHAT_FAILURE`.
const CHAT_FAILURE: &str = "The connection dropped.";

/// What Speaches and whisper.cpp hear (`FakeStt`, `FakeGpu`).
const STT_TEXT: &str = "I have went to the beach";
const GPU_TEXT: &str = "I have gone to the beach";

const fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn silence(bytes: usize) -> Vec<u8> {
    vec![0; bytes]
}

/// A server that answered with an error, or did not answer in time: a `ProviderError`.
fn connection(message: &str) -> SpeechError {
    SpeechError::Provider(provider_error(ProviderErrorReason::Connection, message))
}

/// A GPU server that refused the connection (`EngineUnreachable`).
fn unreachable(base_url: &str) -> SpeechError {
    SpeechError::EngineUnreachable {
        base_url: base_url.to_owned(),
    }
}

/// The time the recognizer is given for `audio_s` of audio.
fn timeout_for(audio_s: f64) -> Duration {
    Duration::from_secs_f64(transcription_timeout_s(audio_s))
}

/// `pcm` as microphone frames, then `input.commit`.
async fn say_this(session: &ConversationSession, pcm: &[u8]) {
    speak(session, pcm);
    handled(session, commit()).await;
}

fn wav_sizes(fx: &Fixture) -> Vec<usize> {
    fx.stt.heard().iter().map(|heard| heard.wav.len()).collect()
}

fn cuts(fx: &Fixture) -> Vec<bool> {
    fx.socket.transcripts().iter().map(|t| t.cut).collect()
}

fn transcribed(fx: &Fixture) -> Vec<String> {
    fx.socket
        .transcripts()
        .into_iter()
        .map(|t| t.text)
        .collect()
}

/// The tutor's voice as the client got it: each chunk is a word (`FakeTts`).
fn spoken(fx: &Fixture) -> Vec<String> {
    fx.socket
        .audio()
        .iter()
        .map(|pcm| String::from_utf8(pcm.to_vec()).expect("a word"))
        .collect()
}

fn nothing() -> Vec<String> {
    Vec::new()
}

fn audio_started(turn_id: &str) -> AssistantAudioStarted {
    AssistantAudioStarted {
        v: PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        sample_rate: 24_000,
    }
}

fn audio_done(turn_id: &str, interrupted: bool) -> AssistantAudioDone {
    AssistantAudioDone {
        v: PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        interrupted,
    }
}

fn tts_failed() -> ErrorEvent {
    error_event(
        ErrorCode::TtsFailed,
        &format!("The tutor's voice failed. {CONNECTION_FAILED}"),
    )
}

fn stt_failed(message: &str) -> ErrorEvent {
    error_event(
        ErrorCode::SttFailed,
        &format!("Speech recognition failed. {message}"),
    )
}

fn gpu_stopped() -> ErrorEvent {
    error_event(ErrorCode::SpeechEngineUnavailable, GPU_STOPPED)
}

/// Where the first event that is `found` was sent.
fn position(frames: &[Frame], what: &str, found: impl Fn(&ServerEvent) -> bool) -> usize {
    frames
        .iter()
        .position(|frame| matches!(frame, Frame::Event(event) if found(event)))
        .unwrap_or_else(|| panic!("no {what} in {frames:#?}"))
}

/// The types of the reply's and the voice's frames, in order (`"audio"` for a chunk of the
/// voice): everything but `session.ready`, transcripts, corrections and errors.
fn reply_and_voice(frames: &[Frame]) -> Vec<&'static str> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            Frame::Audio(_) => Some("audio"),
            Frame::Event(event) => match event.tag() {
                "session.ready" | "transcript.final" | "correction" | "error" => None,
                tag => Some(tag),
            },
        })
        .collect()
}

/// The turn each frame belongs to: an event's `turn_id`, and for a chunk of the voice, the turn
/// whose `assistant.audio.started` came last.
fn owners(frames: &[Frame]) -> Vec<Option<String>> {
    let mut speaking: Option<String> = None;
    frames
        .iter()
        .map(|frame| match frame {
            Frame::Audio(_) => speaking.clone(),
            Frame::Event(event) => {
                if let ServerEvent::AssistantAudioStarted(started) = event {
                    speaking = Some(started.turn_id.clone());
                }
                turn_of(event)
            }
        })
        .collect()
}

fn turn_of(event: &ServerEvent) -> Option<String> {
    let turn_id = match event {
        ServerEvent::TranscriptFinal(e) => &e.turn_id,
        ServerEvent::AssistantTextDelta(e) => &e.turn_id,
        ServerEvent::AssistantTextDone(e) => &e.turn_id,
        ServerEvent::AssistantAudioStarted(e) => &e.turn_id,
        ServerEvent::AssistantAudioDone(e) => &e.turn_id,
        ServerEvent::Correction(e) => &e.turn_id,
        ServerEvent::TurnMetrics(e) => &e.turn_id,
        ServerEvent::SessionReady(_) | ServerEvent::ErrorEvent(_) => return None,
    };
    Some(turn_id.clone())
}

/// Review Focus 1, over everything sent: each chunk of the tutor's voice comes between its
/// turn's `assistant.audio.started` and `assistant.audio.done`, and none after its reply's
/// `assistant.text.done` with `interrupted: true`; one voice at a time. Returns the turn whose
/// voice is still open at the end, if any.
fn assert_no_stray_audio(frames: &[Frame], context: &str) -> Option<String> {
    // The turn speaking, and whether its audio may still flow.
    let mut voice: Option<(String, bool)> = None;
    for (index, frame) in frames.iter().enumerate() {
        match frame {
            Frame::Audio(_) => assert!(
                matches!(voice, Some((_, true))),
                "{context}: audio frame {index} outside a voice, or after its reply was \
                 interrupted: {frames:#?}"
            ),
            Frame::Event(ServerEvent::AssistantAudioStarted(started)) => {
                assert!(
                    voice.is_none(),
                    "{context}: frame {index} starts a voice over another: {frames:#?}"
                );
                voice = Some((started.turn_id.clone(), true));
            }
            Frame::Event(ServerEvent::AssistantTextDone(ended)) if ended.interrupted => {
                if let Some((turn, open)) = &mut voice
                    && *turn == ended.turn_id
                {
                    *open = false;
                }
            }
            Frame::Event(ServerEvent::AssistantAudioDone(ended)) => {
                let (turn, _) = voice.take().unwrap_or_else(|| {
                    panic!("{context}: frame {index} ends a voice that never started: {frames:#?}")
                });
                assert_eq!(turn, ended.turn_id, "{context}: frame {index}: {frames:#?}");
            }
            Frame::Event(_) => {}
        }
    }
    voice.map(|(turn, _)| turn)
}

// ---------------------------------------------------------------- the microphone (666-829)

/// `test_session.py:674`. The transcription's time is the recognizer's (1234 ms on the paused
/// clock, where Python's clock ticked once), and the reply's latencies start from the transcript.
#[tokio::test(start_paused = true)]
async fn a_spoken_turn() {
    let fx = Fixture::new();
    fx.stt.takes(fx.clock, ms(1234));
    fx.chat.time(fx.clock, &[ms(1534), ms(1734)], None);
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(
        fx.socket.transcripts(),
        [TranscriptFinal {
            v: PROTOCOL_VERSION,
            turn_id: "t1".to_owned(),
            text: STT_TEXT.to_owned(),
            source: InputSource::Voice,
            stt_ms: Some(1234),
            cut: false,
        }]
    );
    let [heard] = fx.stt.heard().try_into().expect("one transcription");
    assert!(heard.wav.starts_with(b"RIFF"));
    assert_eq!(heard.wav, to_wav(&silence(HALF_A_SECOND), 16_000));
    assert_eq!(
        (heard.model.as_str(), heard.timeout),
        (STT_MODEL, timeout_for(0.5))
    );
    assert_eq!(fx.socket.corrections().len(), 1);
    assert_eq!(fx.socket.dones(), [done("t1", REPLY, false)]);
    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!((metrics.first_token_ms, metrics.reply_ms), (Some(300), 500));
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:693`
#[tokio::test(start_paused = true)]
async fn each_turn_starts_with_fresh_audio() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    say(&session).await;
    settle().await;

    assert_eq!(wav_sizes(&fx), [WAV_HEADER + HALF_A_SECOND; 2]);
}

/// Each commit takes the audio sent since the one before, and only it.
#[tokio::test(start_paused = true)]
async fn each_commit_takes_only_its_own_audio() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say_this(&session, &silence(HALF_A_SECOND)).await;
    settle().await;
    say_this(&session, &silence(SECOND)).await;
    settle().await;

    assert_eq!(
        wav_sizes(&fx),
        [WAV_HEADER + HALF_A_SECOND, WAV_HEADER + SECOND]
    );
    let timeouts: Vec<Duration> = fx.stt.heard().iter().map(|h| h.timeout).collect();
    assert_eq!(timeouts, [timeout_for(0.5), timeout_for(1.0)]);
}

/// `test_session.py:706`. The warning goes out before the commit's handling returns.
#[tokio::test(start_paused = true)]
async fn a_recording_must_be_speech_length() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say_this(&session, &silence(6_400)).await; // 0.2 s

    assert_eq!(
        fx.socket.errors(),
        [error_event(ErrorCode::AudioTooShort, AUDIO_TOO_SHORT)]
    );
    assert_eq!(fx.socket.transcripts(), []);
    settle().await;
    assert_eq!(fx.stt.heard(), []);
}

/// `MIN_SPEECH_S`: 0.3 s (9600 bytes) is speech; a sample less, or nothing at all, is not.
#[tokio::test(start_paused = true)]
async fn a_recording_of_exactly_the_minimum_is_speech() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say_this(&session, &silence(9_598)).await;
    say_this(&session, &[]).await;
    say_this(&session, &silence(9_600)).await;
    settle().await;

    let too_short = error_event(ErrorCode::AudioTooShort, AUDIO_TOO_SHORT);
    assert_eq!(fx.socket.errors(), [too_short.clone(), too_short]);
    assert_eq!(wav_sizes(&fx), [WAV_HEADER + 9_600]);
    assert_eq!(transcribed(&fx), [STT_TEXT]);
}

/// `test_session.py:717`. Python spied on the audio's length (30.0 s); the recognizer's timeout
/// says it here.
#[tokio::test(start_paused = true)]
async fn a_long_turn_is_cut_not_lost() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    handled(&session, start()).await;
    say_this(&session, &silence(SECOND * 31)).await;
    settle().await;

    let [transcript] = fx.socket.transcripts().try_into().expect("one transcript");
    assert!(transcript.cut);
    assert_eq!(fx.socket.errors(), []);
    let [heard] = fx.stt.heard().try_into().expect("one transcription");
    assert_eq!(
        (heard.model.as_str(), heard.timeout),
        ("whisper", timeout_for(30.0))
    );
    assert_eq!(heard.wav.len(), WAV_HEADER + SECOND * 30); // a WAV header, then exactly 30 s
}

/// `test_session.py:747`
#[tokio::test(start_paused = true)]
async fn a_chunk_across_the_limit_is_trimmed_to_it() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    handled(&session, start()).await;
    session.audio(Bytes::from(silence(SECOND * 29 + 16_000))); // 29.5 s
    session.audio(Bytes::from(silence(SECOND))); // 1 s, of which 0.5 s fits
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 30]);
    assert_eq!(cuts(&fx), [true]);
}

/// `test_session.py:764`
#[tokio::test(start_paused = true)]
async fn a_sample_split_across_chunks_stays_aligned() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    let mut first = silence(16_000);
    first.extend([1, 2, 3]);
    session.audio(Bytes::from(first));
    session.audio(Bytes::from_static(&[4, 5, 6]));
    handled(&session, commit()).await;
    settle().await;

    let [heard] = fx.stt.heard().try_into().expect("one transcription");
    assert!(heard.wav.ends_with(&[1, 2, 3, 4, 5, 6]));
    assert_eq!(heard.wav.len(), WAV_HEADER + 16_006);
    assert_eq!(cuts(&fx), [false]);
}

/// `test_session.py:777`
#[tokio::test(start_paused = true)]
async fn the_cut_lands_on_the_limit_after_a_split_sample() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    handled(&session, start()).await;
    session.audio(Bytes::from(silence(31_999))); // an odd count: the buffer is mid-sample
    session.audio(Bytes::from(silence(SECOND * 30)));
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 30]);
    assert_eq!(cuts(&fx), [true]);
}

/// `test_session.py:790`
#[tokio::test(start_paused = true)]
async fn audio_after_the_cut_is_ignored() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    handled(&session, start()).await;
    session.audio(Bytes::from(silence(SECOND * 29 + 16_000)));
    session.audio(Bytes::from(silence(SECOND))); // cut at 30 s
    session.audio(Bytes::from(silence(640))); // would fit if the buffer had room: it has none
    session.audio(Bytes::from(silence(SECOND * 29)));
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 30]);
    assert_eq!(cuts(&fx), [true]);
}

/// `test_session.py:805`
#[tokio::test(start_paused = true)]
async fn a_turn_within_the_limit_is_not_cut() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(cuts(&fx), [false]);
}

/// `test_session.py:816`. Before the start, the limit is the service's default (120 s).
#[tokio::test(start_paused = true)]
async fn audio_sent_before_start_does_not_leak_into_the_next_turn() {
    let fx = Fixture::new();
    let session = fx.session();
    speak(&session, &silence(SECOND * 121));
    handled(&session, commit()).await; // not started: the audio is dropped
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(fx.socket.errors(), [not_started()]);
    assert_eq!(cuts(&fx), [false]);
    assert_eq!(wav_sizes(&fx), [WAV_HEADER + HALF_A_SECOND]);
}

/// `_commit_audio` clears the cut with the audio: after a cut turn, the next one starts afresh.
#[tokio::test(start_paused = true)]
async fn the_cut_is_reported_for_its_turn_only() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    handled(&session, start()).await;
    say_this(&session, &silence(SECOND * 31)).await;
    settle().await;
    say(&session).await;
    settle().await;

    assert_eq!(cuts(&fx), [true, false]);
    assert_eq!(
        wav_sizes(&fx),
        [WAV_HEADER + SECOND * 30, WAV_HEADER + HALF_A_SECOND]
    );
    assert_eq!(fx.socket.errors(), []);
}

/// `audio()` before the start buffers up to the service's default `max_turn_s` (120 s), not the
/// saved one, and the buffer waits for the first commit after the start.
#[tokio::test(start_paused = true)]
async fn audio_before_start_waits_for_the_first_commit() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    speak(&session, &silence(SECOND * 60));
    handled(&session, start()).await;
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(cuts(&fx), [false]);
    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 60]);
    assert_eq!(fx.stt.heard()[0].timeout, timeout_for(60.0));
    assert_eq!(fx.socket.errors(), []);
}

/// Before the start, the buffer is cut at the service's default `max_turn_s` (120 s), and the
/// cut is reported with the first commit after the start.
#[tokio::test(start_paused = true)]
async fn audio_before_start_is_cut_at_the_default_limit() {
    let fx = Fixture::new();
    let session = fx.session();
    speak(&session, &silence(SECOND * 121));
    handled(&session, start()).await;
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(cuts(&fx), [true]);
    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 120]);
}

/// A buffer already over the conversation's limit (filled before the start) has no room: what
/// comes next is dropped and the turn is cut, but what was buffered is all transcribed (Python's
/// `chunk[: max(room, 0)]`).
#[tokio::test(start_paused = true)]
async fn a_buffer_over_the_limit_takes_no_more() {
    let fx = Fixture::new();
    fx.saved_speech
        .save_with(|settings| settings.max_turn_s = 30);
    let session = fx.session();
    speak(&session, &silence(SECOND * 60));
    handled(&session, start()).await;
    session.audio(Bytes::from(silence(640)));
    handled(&session, commit()).await;
    settle().await;

    assert_eq!(cuts(&fx), [true]);
    assert_eq!(wav_sizes(&fx), [WAV_HEADER + SECOND * 60]);
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:830`
#[tokio::test(start_paused = true)]
async fn session_uses_the_chosen_voice() {
    let fx = Fixture::new();
    fx.saved_speech.save_with(|settings| {
        "bf_emma".clone_into(&mut settings.tts_voice);
        settings.tts_speed = 1.2;
    });
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    let chosen = VoiceChoice {
        model: "kokoro".to_owned(),
        voice: "bf_emma".to_owned(),
        speed: 1.2,
        sample_rate_hz: None,
    };
    assert_ne!(fx.tts.said(), nothing());
    assert_eq!(fx.tts.voices(), vec![chosen; fx.tts.said().len()]);
}

// ---------------------------------------------------------------- transcription (867-909)

/// `test_session.py:867`. Neither failure starts a turn.
#[tokio::test(start_paused = true)]
async fn speech_recognition_failures() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    fx.stt.set_error(Some(connection(CONNECTION_FAILED)));
    say(&session).await;
    settle().await;
    fx.stt.set_error(None);
    fx.stt.set_text("");
    say(&session).await;
    settle().await;

    assert_eq!(
        fx.socket.errors(),
        [
            stt_failed(CONNECTION_FAILED),
            error_event(ErrorCode::NoSpeech, NO_SPEECH)
        ]
    );
    assert_eq!(fx.socket.transcripts(), []);
    assert_eq!(fx.chat.seen(), Vec::<Vec<ChatMessage>>::new());
    close(&session).await;
    assert_eq!(fx.notebook.turns(), []);
}

/// `test_session.py:885`
#[tokio::test(start_paused = true)]
async fn audio_before_start_is_rejected() {
    let fx = Fixture::new();
    let session = fx.session();
    say(&session).await;
    settle().await;

    assert_eq!(fx.socket.events(), [ServerEvent::ErrorEvent(not_started())]);
    assert_eq!(fx.stt.heard(), []);
}

/// `test_session.py:894`. The transcription is abandoned, not awaited: its answer never comes
/// back, and nothing is sent after the end.
#[tokio::test(start_paused = true)]
async fn ending_stops_a_transcription() {
    let fx = Fixture::new();
    let hold = fx.stt.hold();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;
    assert_eq!(fx.stt.heard().len(), 1, "the transcription is under way");

    let sent = fx.socket.sent();
    assert!(!handled(&session, end()).await);
    hold.set();
    settle().await;

    assert_eq!(fx.socket.transcripts(), []);
    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(
        fx.stt.answered.get(),
        0,
        "the transcription was not stopped"
    );
    assert_eq!(fx.chat.seen(), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(fx.notebook.turns(), []);
}

// ---------------------------------------------------------------- the tutor's voice (910-1066)

/// `test_session.py:910`. On the paused clock: the first chunk at 200 ms, each word of the voice
/// 50 ms, the second chunk at 900 ms.
#[tokio::test(start_paused = true)]
async fn the_tutor_speaks_each_sentence_as_it_is_written() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["Nice! ", "What did you do?"]);
    let hold = fx.chat.hold();
    fx.chat.time(fx.clock, &[ms(200), ms(900)], None);
    fx.tts.takes(fx.clock, ms(50));
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    // The first sentence is spoken while the model is still writing the second.
    assert_eq!(
        (fx.tts.said(), spoken(&fx)),
        (vec!["Nice!".to_owned()], vec!["Nice!".to_owned()])
    );
    hold.set();
    settle().await;

    assert_eq!(fx.tts.said(), ["Nice!", "What did you do?"]);
    assert_eq!(fx.tts.voices(), [default_voice(), default_voice()]);
    assert_eq!(spoken(&fx), ["Nice!", "What", "did", "you", "do?"]);
    let frames = fx.socket.frames();
    assert_eq!(
        reply_and_voice(&frames),
        [
            "assistant.text.delta",
            "assistant.audio.started",
            "audio",
            "assistant.text.delta",
            "assistant.text.done",
            "audio",
            "audio",
            "audio",
            "audio",
            "assistant.audio.done",
            "turn.metrics",
        ]
    );
    assert_eq!(fx.socket.audio_started(), [audio_started("t1")]);
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", false)]);
    assert_eq!(
        fx.socket.metrics(),
        [TurnMetrics {
            v: PROTOCOL_VERSION,
            turn_id: "t1".to_owned(),
            first_token_ms: Some(200),
            reply_ms: 900,
            first_audio_ms: Some(250),
        }]
    );
    assert_eq!(assert_no_stray_audio(&frames, "one reply"), None);
}

/// `_Speaker`: one sentence at a time, in order. The whole reply is written while the voice is
/// still on its first sentence, and the next is asked only once it is said.
#[tokio::test(start_paused = true)]
async fn sentences_are_spoken_one_at_a_time_in_order() {
    let fx = Fixture::new();
    fx.chat
        .set_reply(&["Hello there. ", "How are you? ", "Fine."]);
    let hold = fx.tts.hold();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(
        fx.socket.dones(),
        [done("t1", "Hello there. How are you? Fine.", false)]
    );
    assert_eq!(fx.tts.said(), ["Hello there."]);
    assert_eq!(spoken(&fx), ["Hello"]);
    assert_eq!(fx.socket.metrics(), [], "the reply waits for its voice");
    hold.set();
    settle().await;

    assert_eq!(fx.tts.said(), ["Hello there.", "How are you?", "Fine."]);
    assert_eq!(
        spoken(&fx),
        ["Hello", "there.", "How", "are", "you?", "Fine."]
    );
    assert_eq!(fx.socket.audio_started(), [audio_started("t1")]);
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", false)]);
    let frames = fx.socket.frames();
    let voice: Vec<&str> = reply_and_voice(&frames)
        .into_iter()
        .filter(|tag| !matches!(*tag, "assistant.text.delta" | "assistant.text.done"))
        .collect();
    assert_eq!(
        voice,
        [
            "assistant.audio.started",
            "audio",
            "audio",
            "audio",
            "audio",
            "audio",
            "audio",
            "assistant.audio.done",
            "turn.metrics",
        ]
    );
    assert_eq!(assert_no_stray_audio(&frames, "one reply"), None);
}

/// `test_session.py:950`
#[tokio::test(start_paused = true)]
async fn replies_are_silent_unless_the_learner_asks() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!((fx.tts.said(), spoken(&fx)), (nothing(), nothing()));
    assert_eq!(fx.socket.audio_started(), []);
    assert_eq!(fx.socket.audio_done(), []);
    assert_eq!(fx.socket.metrics()[0].first_audio_ms, None);
}

/// `test_session.py:961`, and switched off again.
#[tokio::test(start_paused = true)]
async fn the_voice_can_be_switched_on_during_the_session() {
    let fx = Fixture::new();
    let session = fx.session();
    assert!(handled(&session, update(true)).await); // before start: kept for later
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    handled(&session, update(true)).await;
    handled(&session, text("Hello again")).await;
    settle().await;

    assert_eq!(fx.tts.said(), ["Nice!", "What did you do?"]); // the second reply only
    assert_eq!(fx.socket.audio_started(), [audio_started("t2")]);

    handled(&session, update(false)).await;
    handled(&session, text("Bye")).await;
    settle().await;
    assert_eq!(fx.tts.said().len(), 2);
    assert_eq!(fx.socket.audio_started(), [audio_started("t2")]);
    let first_audio: Vec<bool> = fx
        .socket
        .metrics()
        .iter()
        .map(|m| m.first_audio_ms.is_some())
        .collect();
    assert_eq!(first_audio, [false, true, false]);
}

/// `_run_reply` settles whether it speaks when it starts: `session.update` during a reply applies
/// from the next one on.
#[tokio::test(start_paused = true)]
async fn whether_a_reply_is_spoken_is_settled_when_it_starts() {
    for speaking in [true, false] {
        let fx = Fixture::new();
        let hold = fx.chat.hold();
        let session = fx.session();
        let first = if speaking { start_speaking() } else { start() };
        handled(&session, first).await;
        handled(&session, text("Hello")).await;
        settle().await; // "Nice" is written: nothing to say yet

        handled(&session, update(!speaking)).await;
        hold.set();
        settle().await;
        let said = if speaking {
            vec!["Nice!", "What did you do?"]
        } else {
            Vec::new()
        };
        assert_eq!(fx.tts.said(), said, "speaking: {speaking}");

        handled(&session, text("Again")).await;
        settle().await;
        let first_audio: Vec<bool> = fx
            .socket
            .metrics()
            .iter()
            .map(|m| m.first_audio_ms.is_some())
            .collect();
        assert_eq!(first_audio, [speaking, !speaking], "speaking: {speaking}");
    }
}

/// `test_session.py:975`. The text was all written: its end is not interrupted, and neither is
/// the reply in the record; only the voice is.
#[tokio::test(start_paused = true)]
async fn interrupting_stops_the_voice() {
    let fx = Fixture::new();
    let hold = fx.tts.hold();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    handled(&session, interrupt_event()).await;
    let sent = fx.socket.frames().len();
    hold.set();
    settle().await;

    assert_eq!(spoken(&fx), ["Nice!", "What"]);
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", true)]);
    assert_eq!(fx.socket.metrics(), []);
    assert_eq!(fx.socket.dones(), [done("t1", REPLY, false)]);
    assert!(
        fx.socket.frames()[sent..].is_empty(),
        "nothing once the interrupt returned: {:#?}",
        fx.socket.frames()
    );
    assert_eq!(assert_no_stray_audio(&fx.socket.frames(), "cut"), None);
    close(&session).await;
    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!((turn.tutor.as_str(), turn.interrupted), (REPLY, false));
}

/// `test_session.py:992`. Review Focus 1: the text's end, then the voice's, and nothing of either
/// once the interrupt has returned (but the turn's correction).
#[tokio::test(start_paused = true)]
async fn interrupting_while_writing_stops_the_voice_too() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["Nice! ", "What did you do?"]);
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    handled(&session, interrupt_event()).await;

    assert_eq!(fx.socket.dones(), [done("t1", "Nice! ", true)]);
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", true)]);
    let frames = fx.socket.frames();
    let text_done = position(&frames, "text.done", |e| {
        matches!(e, ServerEvent::AssistantTextDone(_))
    });
    let voice_done = position(&frames, "audio.done", |e| {
        matches!(e, ServerEvent::AssistantAudioDone(_))
    });
    assert!(text_done < voice_done, "{frames:#?}");

    hold.set();
    settle().await;
    let late = &fx.socket.frames()[frames.len()..];
    assert!(
        late.iter()
            .all(|f| matches!(f, Frame::Event(ServerEvent::Correction(_)))),
        "{late:#?}"
    );
    assert_eq!(spoken(&fx), ["Nice!"]);
    assert_eq!(assert_no_stray_audio(&fx.socket.frames(), "cut"), None);
}

/// `test_session.py:1007`, for `fail_after` 0 and 1.
#[tokio::test(start_paused = true)]
async fn a_voice_failure_leaves_the_text_reply() {
    for (fail_after, spoken_any) in [(0, false), (1, true)] {
        let fx = Fixture::new();
        fx.tts.fail(Some(connection(CONNECTION_FAILED)), fail_after);
        fx.chat.set_reply(&["Nice to meet you!"]);
        let session = fx.session();
        handled(&session, start_speaking()).await;
        handled(&session, text("Hello")).await;
        settle().await;

        let context = format!("fail_after: {fail_after}");
        assert_eq!(fx.socket.errors(), [tts_failed()], "{context}");
        assert_eq!(
            fx.socket.dones(),
            [done("t1", "Nice to meet you!", false)],
            "{context}"
        );
        let ends = if spoken_any {
            vec![audio_done("t1", false)]
        } else {
            Vec::new()
        };
        assert_eq!(fx.socket.audio_done(), ends, "{context}");
        assert_eq!(
            fx.socket.metrics()[0].first_audio_ms.is_some(),
            spoken_any,
            "{context}"
        );
        let frames = fx.socket.frames();
        if spoken_any {
            // The failure first, then the voice's end.
            let failed = position(&frames, "tts_failed", |e| {
                matches!(e, ServerEvent::ErrorEvent(_))
            });
            let ended = position(&frames, "audio.done", |e| {
                matches!(e, ServerEvent::AssistantAudioDone(_))
            });
            assert!(failed < ended, "{context}: {frames:#?}");
        }
        assert_eq!(assert_no_stray_audio(&frames, &context), None);
    }
}

/// Once the voice fails, the rest of the reply is not asked of it, even what is written
/// afterwards; the text goes on.
#[tokio::test(start_paused = true)]
async fn a_voice_failure_silences_the_rest_of_the_reply() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["Nice! ", "What did you do?"]);
    let hold = fx.chat.hold();
    fx.tts.fail(Some(connection(CONNECTION_FAILED)), 0);
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    assert_eq!(
        fx.socket.errors(),
        [tts_failed()],
        "while the reply is written"
    );

    hold.set();
    settle().await;
    assert_eq!(fx.tts.said(), ["Nice!"]);
    assert_eq!(
        fx.socket.dones(),
        [done("t1", "Nice! What did you do?", false)]
    );
    assert_eq!(fx.socket.deltas().len(), 2);
    assert_eq!(fx.socket.audio_started(), []);
    assert_eq!(fx.socket.audio_done(), []);
    assert_eq!(fx.socket.errors(), [tts_failed()]);
    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!(metrics.first_audio_ms, None);
}

/// How a reply whose voice already failed goes on to end, in [`a_failed_voice_ends_once`].
#[derive(Debug, Clone, Copy)]
enum ReplyEnd {
    Interrupted,
    NewMessage,
    Failed,
}

/// `_Speaker.stop` on a voice that already ended (it failed, `tts_failed` and
/// `assistant.audio.done` went out) is a no-op in Python (`_cancel` of a finished task): however
/// its reply ends afterwards, interrupted, cut by a new message, or failed, the voice's end is
/// not sent again. Recorded in `tests/golden/session_audio.json`.
#[tokio::test(start_paused = true)]
async fn a_failed_voice_ends_once() {
    for end in [
        ReplyEnd::Interrupted,
        ReplyEnd::NewMessage,
        ReplyEnd::Failed,
    ] {
        let fx = Fixture::new();
        fx.chat.set_reply(&["Hello there. ", "How are you?"]);
        if matches!(end, ReplyEnd::Failed) {
            fx.chat.fail_reply_after(
                2,
                provider_error(ProviderErrorReason::Connection, CHAT_FAILURE),
            );
        }
        let hold = fx.chat.hold();
        fx.tts.fail(Some(connection(CONNECTION_FAILED)), 1);
        let session = fx.session();
        handled(&session, start_speaking()).await;
        handled(&session, text("Hello")).await;
        settle().await;
        // "Hello" is said, "there." fails: the voice ends while the reply is still written.
        assert_eq!(spoken(&fx), ["Hello"], "{end:?}");
        assert_eq!(fx.socket.audio_done(), [audio_done("t1", false)], "{end:?}");

        match end {
            ReplyEnd::Interrupted => {
                handled(&session, interrupt_event()).await;
            }
            ReplyEnd::NewMessage => {
                handled(&session, text("Wait")).await;
            }
            ReplyEnd::Failed => {}
        }
        hold.set();
        settle().await;

        let t1_ends: Vec<AssistantAudioDone> = fx
            .socket
            .audio_done()
            .into_iter()
            .filter(|ended| ended.turn_id == "t1")
            .collect();
        assert_eq!(
            t1_ends,
            [audio_done("t1", false)],
            "{end:?}: the voice ended twice"
        );
        assert_eq!(
            assert_no_stray_audio(&fx.socket.frames(), &format!("{end:?}")),
            None,
            "{end:?}"
        );
    }
}

/// Review Focus 2 for the voice: the client goes away while the tutor speaks. The voice's send
/// fails and the voice ends there; nothing tells a socket that is gone that the voice ended.
/// Python tried only the reply's next frame (a delta, or `turn.metrics`) and the correction.
#[tokio::test(start_paused = true)]
async fn a_client_gone_mid_voice_is_not_told_the_voice_ended() {
    for writing in [true, false] {
        let fx = Fixture::new();
        if writing {
            fx.chat.set_reply(&["Hello there friend. ", "How are you?"]);
        }
        let chat_hold = writing.then(|| fx.chat.hold());
        let tts_hold = fx.tts.hold();
        let session = fx.session();
        handled(&session, start_speaking()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;

        fx.socket.set_gone(true);
        tts_hold.set();
        settle().await;
        if let Some(hold) = &chat_hold {
            hold.set();
        }
        settle().await;

        let refused: Vec<&str> = fx
            .socket
            .refused()
            .iter()
            .map(ServerEvent::tag)
            .filter(|tag| *tag != "correction")
            .collect();
        let expected = if writing {
            ["assistant.text.delta"]
        } else {
            ["turn.metrics"]
        };
        assert_eq!(refused, expected, "writing: {writing}");
        close(&session).await;
        let [turn] = fx.notebook.turns().try_into().expect("one turn");
        assert_eq!(turn.interrupted, writing, "writing: {writing}");
    }
}

/// A transcription that comes back while `close()` is under way (stopping the reply, whose
/// interrupted `assistant.text.done` is still on its way) starts nothing and reports nothing:
/// `_run_voice` checks `_closing`, and `learner_said` returns at once.
#[tokio::test(start_paused = true)]
async fn a_transcription_back_while_closing_is_dropped() {
    for fails in [false, true] {
        let fx = Fixture::new();
        let reply_hold = fx.chat.hold();
        let heard = fx.stt.hold();
        if fails {
            fx.stt.set_error(Some(connection(CONNECTION_FAILED)));
        }
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("Hello")).await;
        settle().await; // the reply is held after its first chunk
        say(&session).await;
        settle().await; // the transcription waits on the recognizer
        fx.socket.hold("assistant.text.done");

        let closing = tokio::spawn({
            let session = std::sync::Arc::clone(&session);
            async move { session.close().await }
        });
        within("the interrupted reply's end", fx.socket.held().wait()).await;
        heard.set();
        settle().await;
        fx.socket.release();
        within("the close", closing).await.expect("the close ends");
        reply_hold.set();
        settle().await;

        let context = format!("fails: {fails}");
        assert_eq!(fx.socket.errors(), [], "{context}");
        let turns: Vec<String> = fx
            .socket
            .transcripts()
            .into_iter()
            .map(|t| t.turn_id)
            .collect();
        assert_eq!(turns, ["t1"], "{context}");
        assert_eq!(fx.notebook.turns().len(), 1, "{context}");
    }
}

/// `test_session.py:1031`
#[tokio::test(start_paused = true)]
async fn a_failed_reply_is_not_spoken() {
    let fx = Fixture::new();
    fx.chat
        .set_reply_error(Some(provider_error(ProviderErrorReason::Auth, "nope")));
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(fx.tts.said(), nothing());
    assert_eq!(spoken(&fx), nothing());
    assert_eq!(fx.socket.audio_started(), []);
    assert_eq!(fx.socket.audio_done(), []);
}

/// `session.py:410-439`: a reply that fails (`llm_failed`) once its voice began stops the voice
/// in its `finally`, which ends it as interrupted. No `assistant.text.done`, no `turn.metrics`.
#[tokio::test(start_paused = true)]
async fn a_reply_failing_once_its_voice_began_ends_the_voice() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["Nice! ", "What did you do?"]);
    fx.chat.fail_reply_after(
        2,
        provider_error(ProviderErrorReason::Connection, CHAT_FAILURE),
    );
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    assert_eq!(spoken(&fx), ["Nice!"]);

    hold.set();
    settle().await;
    assert_eq!(
        fx.socket.errors(),
        [error_event(ErrorCode::LlmFailed, CHAT_FAILURE)]
    );
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", true)]);
    assert_eq!(fx.socket.dones(), []);
    assert_eq!(fx.socket.metrics(), []);
    assert_eq!(fx.tts.said(), ["Nice!"]);
    let frames = fx.socket.frames();
    let failed = position(&frames, "llm_failed", |e| {
        matches!(e, ServerEvent::ErrorEvent(_))
    });
    let ended = position(&frames, "audio.done", |e| {
        matches!(e, ServerEvent::AssistantAudioDone(_))
    });
    assert!(failed < ended, "{frames:#?}");
    assert_eq!(assert_no_stray_audio(&frames, "failed"), None);
}

/// `test_session.py:1042`. The unfinished sentence is never spoken.
#[tokio::test(start_paused = true)]
async fn interrupting_before_the_voice_starts() {
    let fx = Fixture::new();
    let hold = fx.chat.hold(); // after "Nice", before the sentence ends
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    handled(&session, interrupt_event()).await;

    assert_eq!(fx.socket.audio_started(), []);
    assert_eq!(fx.socket.audio_done(), []);
    assert_eq!(fx.socket.dones(), [done("t1", "Nice", true)]);
    hold.set();
    settle().await;
    assert_eq!(fx.tts.said(), nothing());
    assert_eq!(spoken(&fx), nothing());
}

/// `test_session.py:1056`
#[tokio::test(start_paused = true)]
async fn only_words_are_spoken() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["**Nice!** ", "🙂"]);
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(fx.tts.said(), ["Nice!"]);
}

/// A reply with nothing to say (`speakable` leaves nothing) asks nothing of the voice, and sends
/// neither the voice's start nor its end.
#[tokio::test(start_paused = true)]
async fn a_reply_with_nothing_to_say_is_silent() {
    let fx = Fixture::new();
    fx.chat.set_reply(&["🙂 ", "**…**"]);
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(fx.tts.said(), nothing());
    assert_eq!(fx.socket.audio_started(), []);
    assert_eq!(fx.socket.audio_done(), []);
    assert_eq!(fx.socket.dones(), [done("t1", "🙂 **…**", false)]);
    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!(metrics.first_audio_ms, None);
}

/// An interrupt once the voice has ended stops nothing and sends nothing.
#[tokio::test(start_paused = true)]
async fn an_interrupt_after_the_voice_ended_sends_nothing() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let sent = fx.socket.frames().len();

    handled(&session, interrupt_event()).await;
    settle().await;

    assert_eq!(fx.socket.frames().len(), sent);
    assert_eq!(fx.socket.audio_done(), [audio_done("t1", false)]);
    assert_eq!(fx.socket.metrics().len(), 1);
}

/// Review Focus 1: a new message while the tutor speaks. The first reply's voice ends,
/// interrupted, before the new turn is announced; then the new reply speaks, from its start.
#[tokio::test(start_paused = true)]
async fn barge_in_while_the_tutor_speaks() {
    for yields in [false, true] {
        let context = format!("yields: {yields}");
        let fx = Fixture::new();
        fx.socket.set_yields(yields);
        let hold = fx.tts.hold();
        let session = fx.session();
        handled(&session, start_speaking()).await;
        handled(&session, text("Hello")).await;
        settle().await;

        handled(&session, text("Wait, one more thing")).await;
        let frames = fx.socket.frames();
        let ended = position(
            &frames,
            "t1's audio.done",
            |e| matches!(e, ServerEvent::AssistantAudioDone(d) if d.turn_id == "t1"),
        );
        let announced = position(
            &frames,
            "t2's transcript",
            |e| matches!(e, ServerEvent::TranscriptFinal(t) if t.turn_id == "t2"),
        );
        assert!(ended < announced, "{context}: {frames:#?}");
        settle().await;
        hold.set();
        settle().await;

        assert_eq!(
            spoken(&fx),
            ["Nice!", "What", "Nice!", "What", "did", "you", "do?"],
            "{context}"
        );
        assert_eq!(
            fx.socket.audio_done(),
            [audio_done("t1", true), audio_done("t2", false)],
            "{context}"
        );
        assert_eq!(
            fx.socket.dones(),
            [done("t1", REPLY, false), done("t2", REPLY, false)],
            "{context}"
        );
        assert_eq!(
            corrected_turns(&fx.socket.corrections()),
            ["t1", "t2"],
            "{context}"
        );
        let measured: Vec<String> = fx.socket.metrics().into_iter().map(|m| m.turn_id).collect();
        assert_eq!(measured, ["t2"], "{context}");
        assert_eq!(assert_no_stray_audio(&fx.socket.frames(), &context), None);
    }
}

/// One step of [`no_audio_frame_follows_an_interrupted_reply`].
struct Sweep {
    /// The reply is still being written when it is stopped (the model is held after its first
    /// sentence); otherwise it is all written, and only its voice goes on.
    writing: bool,
    /// Stopped by a new message rather than `input.interrupt`.
    barge_in: bool,
    /// Each send lets other tasks run first.
    yields: bool,
    /// Each chunk of the voice takes this many more turns to send than an event.
    audio_delay: usize,
    /// How many times the test yields between the voice going on and the interrupt.
    delay: usize,
}

const LONG_SENTENCE: &str = "One two three four five six seven eight nine ten eleven twelve. ";

async fn sweep(step: &Sweep) {
    let context = format!(
        "writing: {}, barge-in: {}, yields: {}, audio delay: {}, delay: {}",
        step.writing, step.barge_in, step.yields, step.audio_delay, step.delay
    );
    let fx = Fixture::new();
    fx.socket.set_yields(step.yields);
    fx.socket.set_audio_delay(step.audio_delay);
    fx.chat
        .set_reply(&[LONG_SENTENCE, "Thirteen fourteen fifteen."]);
    let chat_hold = step.writing.then(|| fx.chat.hold());
    let tts_hold = fx.tts.hold();
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    assert_eq!(spoken(&fx), ["One"], "{context}");

    tts_hold.set(); // the voice goes on...
    for _ in 0..step.delay {
        tokio::task::yield_now().await;
    }
    let cut_short = if step.barge_in {
        text("Wait")
    } else {
        interrupt_event()
    };
    handled(&session, cut_short).await; // ...and is stopped somewhere along the way
    let stopped = fx.socket.frames().len();
    if let Some(hold) = &chat_hold {
        hold.set();
    }
    settle().await;
    close(&session).await;

    let frames = fx.socket.frames();
    assert_eq!(
        assert_no_stray_audio(&frames, &context),
        None,
        "{context}: a voice left open"
    );
    // Once the interrupt returned, nothing more of the first reply or its voice; its correction
    // may still come.
    let owners = owners(&frames);
    for (index, frame) in frames.iter().enumerate().skip(stopped) {
        let late = owners[index].as_deref() == Some("t1")
            && !matches!(frame, Frame::Event(ServerEvent::Correction(_)));
        assert!(
            !late,
            "{context}: frame {index} after the interrupt: {frames:#?}"
        );
    }
    let t1 = |found: fn(&ServerEvent) -> bool| {
        frames
            .iter()
            .zip(&owners)
            .filter(|(frame, owner)| {
                owner.as_deref() == Some("t1") && matches!(frame, Frame::Event(e) if found(e))
            })
            .count()
    };
    assert_eq!(
        t1(|e| matches!(e, ServerEvent::AssistantTextDone(_))),
        1,
        "{context}"
    );
    assert_eq!(
        t1(|e| matches!(e, ServerEvent::AssistantAudioStarted(_))),
        1,
        "{context}"
    );
    assert_eq!(
        t1(|e| matches!(e, ServerEvent::AssistantAudioDone(_))),
        1,
        "{context}"
    );
}

/// Review Focus 1, swept across the moments a stop can land while the tutor speaks: before the
/// voice's next word, while a chunk is on its way (a socket that yields, and audio slower to
/// send than an event), or after the voice moved on; while the reply is still written or once it
/// is all written; by `input.interrupt` or by a new message. Whatever the moment, no chunk of
/// the voice follows its reply's interrupted `assistant.text.done` or its
/// `assistant.audio.done`, nothing of the reply is sent once the stop returned, and the text and
/// the voice each end once.
#[tokio::test(start_paused = true)]
async fn no_audio_frame_follows_an_interrupted_reply() {
    for writing in [true, false] {
        for barge_in in [false, true] {
            for (yields, audio_delay) in [(false, 0), (true, 0), (false, 3), (true, 3)] {
                for delay in 0..20 {
                    let step = Sweep {
                        writing,
                        barge_in,
                        yields,
                        audio_delay,
                        delay,
                    };
                    Box::pin(sweep(&step)).await;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- the GPU (1067-1230)

#[derive(Debug, Clone, Copy)]
enum GpuProblem {
    Stopped,
    NoModelsDir,
    NoModel,
    LoadFailed,
}

/// whisper.cpp (GPU) is chosen, and `problem` keeps it from transcribing.
fn gpu_with(problem: GpuProblem) -> Fixture {
    let mut fx = Fixture::new();
    match problem {
        GpuProblem::Stopped => {
            fx.put_on_the_gpu();
            fx.gpu.set_up(false);
        }
        GpuProblem::NoModelsDir => {
            fx.put_on_the_gpu();
            fx.rebuild_speech(|deps| deps.files = None);
        }
        GpuProblem::NoModel => {
            fx.saved_speech
                .save_with(|settings| settings.stt_engine = SttEngine::Whispercpp);
        }
        GpuProblem::LoadFailed => {
            fx.saved_speech.save_with(|settings| {
                settings.stt_engine = SttEngine::Whispercpp;
                MEDIUM_Q5.clone_into(&mut settings.stt_gpu_model);
            });
            fx.folder.add(MEDIUM_Q5);
            fx.gpu
                .set_load_error(Some(connection("The model did not load.")));
        }
    }
    fx
}

/// `test_session.py:1079`, for each problem. Review Focus 3 and 4: whisper.cpp is saved, but
/// cannot transcribe this conversation; Speaches does.
#[tokio::test(start_paused = true)]
async fn start_says_why_the_gpu_does_not_transcribe() {
    for (problem, message) in [
        (GpuProblem::Stopped, GPU_NOT_RUNNING),
        (GpuProblem::NoModelsDir, GPU_NO_MODELS_DIR),
        (GpuProblem::NoModel, GPU_NO_MODEL),
        (GpuProblem::LoadFailed, GPU_LOAD_FAILED),
    ] {
        let fx = gpu_with(problem);
        let session = fx.session();

        handled(&session, start()).await;

        let events = fx.socket.events();
        assert_eq!(
            events[0],
            ready_on_the_environment(),
            "{problem:?}: the session still starts"
        );
        assert_eq!(
            fx.socket.errors(),
            [error_event(ErrorCode::SpeechEngineUnavailable, message)],
            "{problem:?}"
        );
        say(&session).await;
        settle().await;
        assert_eq!(fx.gpu.asked(), nothing(), "{problem:?}");
        assert_eq!(transcribed(&fx), [STT_TEXT], "{problem:?}");
        assert_eq!(fx.socket.errors().len(), 1, "{problem:?}");
    }
}

/// `_start` warns of the GPU before a missing model.
#[tokio::test(start_paused = true)]
async fn the_gpu_warning_comes_before_a_missing_model() {
    let fx = Fixture::new();
    fx.saved_speech.save_with(|settings| {
        settings.stt_engine = SttEngine::Whispercpp;
        KOKORO_INT8.clone_into(&mut settings.tts_model);
        "bf_emma".clone_into(&mut settings.tts_voice);
    });
    let session = fx.session();

    handled(&session, start()).await;

    assert_eq!(
        fx.socket.errors(),
        [
            error_event(ErrorCode::SpeechEngineUnavailable, GPU_NO_MODEL),
            error_event(ErrorCode::SpeechModelMissing, VOICE_MISSING),
        ]
    );
}

/// `test_session.py:1125`
#[tokio::test(start_paused = true)]
async fn a_turn_on_the_gpu() {
    let fx = Fixture::new();
    fx.put_on_the_gpu();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(
        fx.gpu.loaded(),
        [GPU_PATH],
        "loaded as the conversation starts"
    );
    assert_eq!(fx.gpu.asked(), [GPU_PATH]);
    assert_eq!(fx.stt.heard(), []);
    assert_eq!(transcribed(&fx), [GPU_TEXT]);
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:1143`. Review Focus 3: the GPU server died after the conversation started.
/// The turn that found it gone warns, then is transcribed on Speaches itself, with its own WAV.
#[tokio::test(start_paused = true)]
async fn gpu_unreachable_mid_conversation_switches_to_speaches_once() {
    let fx = Fixture::new();
    fx.put_on_the_gpu();
    fx.gpu.set_error(Some(unreachable(GPU_URL)));
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;
    say(&session).await;
    settle().await;

    assert_eq!(fx.gpu.asked(), [GPU_PATH]); // the second turn goes straight to Speaches
    let heard = fx.stt.heard();
    let models: Vec<&str> = heard.iter().map(|h| h.model.as_str()).collect();
    assert_eq!(models, ["whisper", "whisper"]);
    assert_eq!(heard[0].wav, to_wav(&silence(HALF_A_SECOND), 16_000));
    assert_eq!(heard[0].timeout, timeout_for(0.5));
    assert_eq!(transcribed(&fx), [STT_TEXT, STT_TEXT]);
    assert_eq!(fx.socket.errors(), [gpu_stopped()]);
    let frames = fx.socket.frames();
    let warned = position(&frames, "the warning", |e| {
        matches!(e, ServerEvent::ErrorEvent(_))
    });
    let announced = position(&frames, "t1's transcript", |e| {
        matches!(e, ServerEvent::TranscriptFinal(_))
    });
    assert!(warned < announced, "{frames:#?}");
}

/// `test_session.py:1167`. With a socket that yields, the second turn runs while the first one
/// warns: only a switch made before that send keeps it from warning too.
#[tokio::test(start_paused = true)]
async fn two_turns_losing_the_gpu_together_warn_once() {
    for yields in [true, false] {
        let fx = Fixture::new();
        fx.put_on_the_gpu();
        fx.gpu.set_error(Some(unreachable(GPU_URL)));
        let hold = fx.gpu.hold();
        fx.socket.set_yields(yields);
        let session = fx.session();
        handled(&session, start()).await;
        say(&session).await;
        say(&session).await;
        settle().await; // both turns wait on the GPU
        assert_eq!(fx.gpu.asked(), [GPU_PATH, GPU_PATH], "yields: {yields}");

        hold.set();
        settle().await;

        assert_eq!(fx.gpu.asked(), [GPU_PATH, GPU_PATH], "yields: {yields}");
        assert_eq!(fx.stt.heard().len(), 2, "yields: {yields}");
        assert_eq!(transcribed(&fx), [STT_TEXT, STT_TEXT], "yields: {yields}");
        assert_eq!(fx.socket.errors(), [gpu_stopped()], "yields: {yields}");
    }
}

/// `test_session.py:1194`. Review Focus 3: a server that is up but slow, or answers with an
/// error, is no reason to leave it.
#[tokio::test(start_paused = true)]
async fn gpu_read_timeout_is_stt_failed() {
    let fx = Fixture::new();
    fx.put_on_the_gpu();
    fx.gpu.set_error(Some(connection(
        "http://localhost:8002/v1 did not answer in time.",
    )));
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;
    fx.gpu.set_error(None);
    say(&session).await;
    settle().await;

    assert_eq!(fx.gpu.asked(), [GPU_PATH, GPU_PATH]);
    assert_eq!(fx.stt.heard(), []);
    assert_eq!(
        fx.socket.errors(),
        [stt_failed(
            "http://localhost:8002/v1 did not answer in time."
        )]
    );
    assert_eq!(transcribed(&fx), [GPU_TEXT]);
}

/// `test_session.py:1220`. Speaches has no fallback: the turn fails, and the next one tries it
/// again.
#[tokio::test(start_paused = true)]
async fn speaches_unreachable_is_stt_failed() {
    let fx = Fixture::new();
    fx.stt.set_error(Some(unreachable(SPEACHES_URL)));
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(
        fx.socket.errors(),
        [stt_failed("Could not connect to http://localhost:8000/v1.")]
    );
    fx.stt.set_error(None);
    say(&session).await;
    settle().await;
    assert_eq!(fx.stt.heard().len(), 2);
    assert_eq!(transcribed(&fx), [STT_TEXT]);
    assert_eq!(fx.socket.errors().len(), 1);
}

/// The GPU is gone and Speaches fails too: the switch is made and said, the turn is
/// `stt_failed`, and the next one goes straight to Speaches.
#[tokio::test(start_paused = true)]
async fn the_fallback_failing_too_is_stt_failed() {
    let fx = Fixture::new();
    fx.put_on_the_gpu();
    fx.gpu.set_error(Some(unreachable(GPU_URL)));
    fx.stt.set_error(Some(connection(CONNECTION_FAILED)));
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(
        fx.socket.errors(),
        [gpu_stopped(), stt_failed(CONNECTION_FAILED)]
    );
    assert_eq!(fx.socket.transcripts(), []);
    fx.stt.set_error(None);
    say(&session).await;
    settle().await;
    assert_eq!(fx.gpu.asked(), [GPU_PATH]);
    assert_eq!(fx.stt.heard().len(), 2);
    assert_eq!(transcribed(&fx), [STT_TEXT]);
    assert_eq!(fx.socket.errors().len(), 2);
}

/// `_start` chooses the speech again on a second `session.start`: the conversation goes back to
/// the GPU, which loads again.
#[tokio::test(start_paused = true)]
async fn a_second_start_tries_the_gpu_again() {
    let fx = Fixture::new();
    fx.put_on_the_gpu();
    fx.gpu.set_error(Some(unreachable(GPU_URL)));
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    fx.gpu.set_error(None);
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    assert_eq!(fx.gpu.loaded(), [GPU_PATH, GPU_PATH]);
    assert_eq!(fx.gpu.asked(), [GPU_PATH, GPU_PATH]);
    assert_eq!(fx.stt.heard().len(), 1);
    assert_eq!(transcribed(&fx), [STT_TEXT, GPU_TEXT]);
    assert_eq!(fx.socket.errors(), [gpu_stopped()]);
}

// ---------------------------------------------------------------- the record (2015)

/// `test_session.py:2015`
#[tokio::test(start_paused = true)]
async fn a_spoken_turn_is_recorded_as_voice() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;

    close(&session).await;

    assert_eq!(
        fx.notebook.turns(),
        [Turn {
            turn_id: "t1".to_owned(),
            source: InputSource::Voice,
            learner: STT_TEXT.to_owned(),
            tutor: REPLY.to_owned(),
            interrupted: false,
            correction: Some(NoteCorrection {
                corrected: CORRECTED.to_owned(),
                items: vec![item()],
            }),
        }]
    );
    assert_eq!(fx.chat.corrections_seen().len(), 1);
}

// ---------------------------------------------------------------- against Python's golden

/// `tests/golden/session_audio.json`.
#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
#[allow(clippy::struct_excessive_bools, reason = "the recorder's switches")]
struct Scenario {
    name: String,
    #[serde(default)]
    chat: ChatConfig,
    #[serde(default)]
    chat_hold: bool,
    #[serde(default)]
    tts_hold: bool,
    tts_fail_after: Option<usize>,
    #[serde(default)]
    gpu_unreachable: bool,
    #[serde(default)]
    on_gpu: bool,
    #[serde(default)]
    send_yields: bool,
    steps: Vec<Value>,
    frames: Vec<Value>,
    refused: Vec<Value>,
    said: Vec<String>,
    heard: Vec<GoldenHeard>,
    gpu_asked: Vec<String>,
    turns: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct ChatConfig {
    reply: Option<Vec<String>>,
    fail_after: Option<usize>,
}

#[derive(Deserialize)]
struct GoldenHeard {
    model: String,
    wav_bytes: usize,
    timeout_s: f64,
}

/// A frame as the recorder writes it: `{"event": ...}` or `{"audio": "<word>"}`.
fn frame_json(frame: &Frame) -> Value {
    match frame {
        Frame::Event(event) => json!({"event": serde_json::to_value(event).expect("JSON")}),
        Frame::Audio(pcm) => json!({"audio": String::from_utf8_lossy(pcm)}),
    }
}

/// An event with what depends on the clock reduced to whether it was measured.
fn normalized(event: &Value) -> Value {
    let mut event = event.clone();
    let kind = event["type"].as_str().expect("a type").to_owned();
    let fields = event.as_object_mut().expect("an object");
    let measured = |value: Option<&Value>| json!(value.is_some_and(|v| !v.is_null()));
    match kind.as_str() {
        "correction" => {
            fields.remove("latency_ms");
        }
        "turn.metrics" => {
            let first_token = measured(fields.get("first_token_ms"));
            let first_audio = measured(fields.get("first_audio_ms"));
            fields.remove("reply_ms");
            fields.insert("first_token_ms".to_owned(), first_token);
            fields.insert("first_audio_ms".to_owned(), first_audio);
        }
        "transcript.final" => {
            let stt = measured(fields.get("stt_ms"));
            fields.insert("stt_ms".to_owned(), stt);
        }
        _ => {}
    }
    event
}

/// The milestones of the conversation, in their one order: the start, the transcripts, the ends
/// of each reply's text and voice, its metrics, and the errors.
fn milestones(frames: &[Value]) -> Vec<Value> {
    frames
        .iter()
        .filter_map(|frame| frame.get("event"))
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some(
                    "session.ready"
                        | "transcript.final"
                        | "assistant.text.done"
                        | "assistant.audio.done"
                        | "turn.metrics"
                        | "error"
                )
            )
        })
        .map(normalized)
        .collect()
}

/// Each turn's reply (its transcript, chunks, end and metrics), its voice (start, chunks, end)
/// and its corrections, each in order; the errors in order; the starts.
fn streams(frames: &[Value]) -> BTreeMap<String, Vec<Value>> {
    let mut streams: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut speaking = String::new();
    for frame in frames {
        if let Some(word) = frame.get("audio") {
            streams
                .entry(format!("{speaking} voice"))
                .or_default()
                .push(json!({ "audio": word }));
            continue;
        }
        let event = frame.get("event").expect("an event or audio");
        let kind = event["type"].as_str().expect("a type");
        let turn = event
            .get("turn_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let key = match kind {
            "error" => "errors".to_owned(),
            "session.ready" => "ready".to_owned(),
            "correction" => format!("{turn} correction"),
            "assistant.audio.started" => {
                turn.clone_into(&mut speaking);
                format!("{turn} voice")
            }
            "assistant.audio.done" => format!("{turn} voice"),
            _ => format!("{turn} reply"),
        };
        streams.entry(key).or_default().push(normalized(event));
    }
    streams
}

fn turn_json(turn: &Turn) -> Value {
    json!({
        "turn_id": turn.turn_id,
        "source": turn.source,
        "learner": turn.learner,
        "tutor": turn.tutor,
        "interrupted": turn.interrupted,
    })
}

/// The scenario's fakes, as the recorder set its own.
fn golden_fixture(scenario: &Scenario) -> Fixture {
    let fx = Fixture::new();
    fx.socket.set_yields(scenario.send_yields);
    if let Some(reply) = &scenario.chat.reply {
        let chunks: Vec<&str> = reply.iter().map(String::as_str).collect();
        fx.chat.set_reply(&chunks);
    }
    if let Some(after) = scenario.chat.fail_after {
        fx.chat.fail_reply_after(
            after,
            provider_error(ProviderErrorReason::Connection, CHAT_FAILURE),
        );
    }
    if let Some(after) = scenario.tts_fail_after {
        fx.tts.fail(Some(connection(CONNECTION_FAILED)), after);
    }
    if scenario.on_gpu {
        fx.put_on_the_gpu();
    }
    if scenario.gpu_unreachable {
        fx.gpu.set_error(Some(unreachable(GPU_URL)));
    }
    fx
}

async fn replay(scenario: &Scenario) {
    let name = &scenario.name;
    let fx = golden_fixture(scenario);
    let chat_hold = scenario.chat_hold.then(|| fx.chat.hold());
    let tts_hold = scenario.tts_hold.then(|| fx.tts.hold());
    let session = fx.session();
    for step in &scenario.steps {
        let step = step.as_array().expect("a step");
        let flag = || step[1].as_bool().expect("a flag");
        match step[0].as_str().expect("a step's name") {
            "start" => {
                let event = if flag() { start_speaking() } else { start() };
                assert!(handled(&session, event).await, "{name}");
            }
            "update" => assert!(handled(&session, update(flag())).await, "{name}"),
            "text" => {
                let said = step[1].as_str().expect("a text");
                assert!(handled(&session, text(said)).await, "{name}");
            }
            "say" => say(&session).await,
            "interrupt" => assert!(handled(&session, interrupt_event()).await, "{name}"),
            "stt" => fx.stt.set_error(match step[1].as_str() {
                Some("fail") => Some(connection(CONNECTION_FAILED)),
                Some("ok") => None,
                other => panic!("{name}: an unknown recognition step {other:?}"),
            }),
            "gone" => fx.socket.set_gone(true),
            "release_chat" => chat_hold.as_ref().expect("a chat hold").set(),
            "release_tts" => tts_hold.as_ref().expect("a voice hold").set(),
            "settle" => settle().await,
            other => panic!("{name}: an unknown step {other:?}"),
        }
    }
    settle().await;
    close(&session).await;

    let frames = fx.socket.frames();
    let open = assert_no_stray_audio(&frames, name);
    // A voice ends unless the client went away first: nothing reaches it then.
    let left = scenario.steps.iter().any(|step| step[0] == "gone");
    if !left {
        assert_eq!(open, None, "{name}: a voice left open");
    }
    let sent: Vec<Value> = frames.iter().map(frame_json).collect();
    let mut expected = scenario.frames.clone();
    grounding_support::ground_corrections(
        expected
            .iter_mut()
            .filter_map(|frame| frame.get_mut("event")),
    );
    assert_eq!(
        milestones(&sent),
        milestones(&expected),
        "{name}: the milestones"
    );
    assert_eq!(streams(&sent), streams(&expected), "{name}: the streams");
    let as_frames = |events: &[Value]| -> Vec<Value> {
        events
            .iter()
            .map(|event| json!({ "event": event }))
            .collect()
    };
    let refused: Vec<Value> = fx
        .socket
        .refused()
        .iter()
        .map(|event| serde_json::to_value(event).expect("JSON"))
        .collect();
    assert_eq!(
        streams(&as_frames(&refused)),
        streams(&as_frames(&scenario.refused)),
        "{name}: what was sent once the client was gone"
    );
    assert_eq!(
        fx.tts.said(),
        scenario.said,
        "{name}: the voice's sentences"
    );
    let heard: Vec<(String, usize, Duration)> = fx
        .stt
        .heard()
        .into_iter()
        .map(|h| (h.model, h.wav.len(), h.timeout))
        .collect();
    let expected: Vec<(String, usize, Duration)> = scenario
        .heard
        .iter()
        .map(|h| {
            (
                h.model.clone(),
                h.wav_bytes,
                Duration::from_secs_f64(h.timeout_s),
            )
        })
        .collect();
    assert_eq!(heard, expected, "{name}: Speaches' transcriptions");
    assert_eq!(fx.gpu.asked(), scenario.gpu_asked, "{name}: the GPU's");
    let turns: Vec<Value> = fx.notebook.turns().iter().map(turn_json).collect();
    assert_eq!(turns, scenario.turns, "{name}: the record");
}

/// The tutor speaking, cut, failing, the client gone, and the GPU lost, as the Python session
/// handled them (see the module's documentation).
#[tokio::test(start_paused = true)]
async fn audio_goes_as_python_recorded_it() {
    let golden: Golden =
        serde_json::from_str(GOLDEN).expect("tests/golden/session_audio.json matches its recorder");
    assert_eq!(golden.scenarios.len(), 25);
    for scenario in &golden.scenarios {
        Box::pin(replay(scenario)).await;
    }
}
