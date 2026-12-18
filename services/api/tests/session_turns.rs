//! The conversation session (`vt_api::realtime::session`): its start, the memory and the provider
//! gate, typed turns, the tutor's replies, barge-in, corrections and the turn's metrics, as the
//! Python api's `realtime/session.py`.
//!
//! The tests translate the start, text-turn, reply, barge-in, model-per-task, record, memory and
//! gate cases of `tests/unit/test_session.py` (lines 525-669, 842-866 and 1249-2378), keep their
//! names and cite each one's line; a parametrized case runs its parameters in one test. The
//! audio, transcription, GPU and voice cases are `session_audio`'s (Task 11), and the closing
//! audit from line 2380 on is `session_close`'s (Task 12). The fakes are in `session_support`.
//! The close's normal path (the grace, the save, the gate) is checked here; a close that is
//! cancelled, or a socket that goes away, is Task 12's.
//!
//! Python patched time; these tests run on tokio's paused clock instead:
//! - the session's clock reads the paused clock, and the fakes move it to set times, so each
//!   latency is exact whatever order the tasks read the clock in (Python ticked 100 ms per read,
//!   and checked latencies loosely);
//! - the session's own waits (the memory's 5 s, the close's 10 s grace) are its real constants,
//!   which pass as soon as nothing else can run, so the tests check them to the millisecond where
//!   Python shortened them with `monkeypatch`.
//!
//! Rulings where Rust cannot follow Python, or Python did not test:
//! - `SessionNotebook::save_session` never fails in the Rust port, so
//!   `test_gate_opened_and_closed_with_conversation_provider`'s `save-raises` case has no
//!   counterpart.
//! - `test_the_failures_cover_every_reason` becomes an exhaustive `match`: a new
//!   `ProviderErrorReason` stops this file compiling until it joins `failures()`.
//! - A start whose settings cannot be read fails with `SessionError::Storage`, before anything is
//!   sent, read from the learning folder or opened (the socket loop then drops the socket, Task
//!   13). Python raised out of `handle` there.
//! - Python's `ProviderCreate(name=...)` stripped the name as it was built; here the body goes
//!   through the contract's validation (`FromJson`), as the route's does.
//! - Python's tests checked latencies loosely; these check `_elapsed_ms` exactly, its rounding
//!   (`round()`: half to even) included, and the last-20-messages history (`HISTORY_LIMIT`),
//!   which no Python test reached.
//! - The Python scheduling of turns that race each other is recorded in
//!   `tests/golden/session_turns.json` (`tests/golden/record_session_turns.py`), and compared
//!   per reply, per correction and per error: the order between a reply's events and another
//!   task's depends on the scheduler, and is not compared. What it shows:
//!   - a reply stopped before it began (two turns landing together) sends nothing at all: no
//!     delta, and no `assistant.text.done`;
//!   - a reply that fails (`llm_failed`), even after some chunks went out, leaves nothing in the
//!     history or the record, and sends no `assistant.text.done` or `turn.metrics`;
//!   - an interrupted reply's partial text is in the history the next reply is written from;
//!   - the model is sent the last 20 messages of the history (`HISTORY_LIMIT`).
//!
//!   Two divergences from that recording are deliberate (2026-12-18, `grounding_support`): the
//!   correction prompt has the grounding rules, and the fake correction quotes "have went", so
//!   on a turn whose learner did not write it the correction comes as "nothing to fix" (the
//!   learner's words, no items) and the record keeps none.
//! - The audit's last section stops a reply at each of its awaits, as Python's cancellation
//!   could land there, and races a turn's announcement against another turn, a restart and the
//!   close; each expectation was checked against the Python session.

mod grounding_support;
mod session_support;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use session_support::{
    CORRECTED, CORRECTION, ENV_MODEL, ENV_PROVIDER, Fixture, HAIKU_CORRECTED, NATIVE_LANGUAGE,
    NOTHING_TO_FIX, REPLY, REPLY_CHUNKS, SESSION_TARGET, ScriptedChat, Signal, assignment,
    assistant, capture_logs, close, corrected_turns, corrections_failed,
    corrections_failed_rejected, done, env_key, error_event, grader_key, handle, handled, item,
    learner_environment, not_started, provider_error, ready, ready_on_the_environment, registered,
    rejected, saved_llm, settle, start, start_on, text, typed, update, user, within, work,
    work_key,
};
use tokio::time::Instant;
use vt_api::adapters::provider_errors::{connection_failed, from_status, timed_out};
use vt_api::domain::llm::{ChatMessage, ProviderError, ProviderErrorReason, Role};
use vt_api::domain::notebook::session::{NoteCorrection, Turn};
use vt_api::ports::notebook::SessionNotebook;
use vt_api::realtime::session::{ConversationSession, SessionError};
use vt_api::teacher::conversation::{correction_messages, reply_messages};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::llm::{
    ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderCreate, ProviderKind, TaskInput,
};
use vt_contracts::validate::FromJson as _;
use vt_contracts::ws::{ErrorCode, InputSource, PROTOCOL_VERSION, ServerEvent, TurnMetrics};

const GOLDEN: &str = include_str!("golden/session_turns.json");

/// `_MISSING`'s two warnings, as `_start` words them.
const RECOGNITION_MISSING: &str = "The chosen model for speech recognition is not installed: the \
                                   default is used meanwhile. Download it, or pick another, in \
                                   Settings → Voice.";
const VOICE_MISSING: &str = "The chosen model for the tutor's voice is not installed: the \
                             default is used meanwhile. Download it, or pick another, in Settings \
                             → Voice.";

/// `_memory`'s warning.
const MEMORY_TOO_SLOW: &str =
    "The learning folder's memory took too long: the tutor starts without";

/// Python's `MEMORY`.
const MEMORY: &str = "What you know about the learner:\n- Goal: use phrasal verbs at work.";

/// `MEMORY_TIMEOUT_S` and `CLOSE_GRACE_S`.
const MEMORY_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_secs(10);

const fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

const fn us(micros: u64) -> Duration {
    Duration::from_micros(micros)
}

/// Two turns, each let run to its end (a pattern of the model-per-task tests).
async fn two_turns(session: &ConversationSession) {
    handled(session, text("I have went to the beach")).await;
    settle().await;
    handled(session, text("I have saw a dolphin")).await;
    settle().await;
}

/// Two `input.text` handled at once, as two turns landing together (Python's `asyncio.gather`):
/// each time both wait, the first one goes on first.
async fn together(
    session: &ConversationSession,
    first: &str,
    second: &str,
) -> (Result<bool, SessionError>, Result<bool, SessionError>) {
    within(
        "two turns together",
        futures::future::join(session.handle(text(first)), session.handle(text(second))),
    )
    .await
}

fn texts_of_dones(fx: &Fixture) -> Vec<String> {
    fx.socket
        .dones()
        .into_iter()
        .map(|done| done.text)
        .collect()
}

/// The turns' learners' texts, from the one note saved.
fn learners(fx: &Fixture) -> Vec<String> {
    fx.notebook
        .turns()
        .into_iter()
        .map(|turn| turn.learner)
        .collect()
}

fn sorted(mut values: Vec<bool>) -> Vec<bool> {
    values.sort_unstable();
    values
}

fn environment_only() -> Vec<String> {
    vec![ENVIRONMENT_PROVIDER_ID.to_owned()]
}

// ---------------------------------------------------------------- text turns (525-669)

/// `test_session.py:525`
#[tokio::test(start_paused = true)]
async fn a_text_turn() {
    let fx = Fixture::new();
    let session = fx.session();

    assert!(handled(&session, start()).await);
    assert!(handled(&session, text("I have went to the beach")).await);
    settle().await;

    // Nothing saved: the environment's registry entry and `VT_LLM_MODEL`.
    let events = fx.socket.events();
    assert_eq!(events[0], ready_on_the_environment());
    assert_eq!(
        events[1],
        ServerEvent::TranscriptFinal(typed("t1", "I have went to the beach"))
    );
    let deltas: Vec<String> = fx.socket.deltas().into_iter().map(|d| d.text).collect();
    assert_eq!(deltas, REPLY_CHUNKS);
    assert_eq!(fx.socket.dones(), [done("t1", REPLY, false)]);
    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!(metrics.turn_id, "t1");
    let first_token_ms = metrics.first_token_ms.expect("a first token");
    assert!(metrics.reply_ms >= first_token_ms);
    assert_eq!(metrics.first_audio_ms, None, "a silent reply");
    let [correction] = fx.socket.corrections().try_into().expect("one correction");
    assert_eq!(correction.turn_id, "t1");
    assert_eq!(correction.corrected, CORRECTED);
    assert_eq!(correction.items, [item()]);
    // The reply's own events, in order.
    let reply: Vec<&str> = fx
        .socket
        .tags()
        .into_iter()
        .filter(|tag| *tag != "correction")
        .collect();
    assert_eq!(
        reply,
        [
            "session.ready",
            "transcript.final",
            "assistant.text.delta",
            "assistant.text.delta",
            "assistant.text.done",
            "turn.metrics",
        ]
    );
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:549`
#[tokio::test(start_paused = true)]
async fn the_tutor_remembers_the_conversation() {
    let fx = Fixture::new();
    let session = fx.session();

    handled(&session, start_on("holidays")).await;
    handled(&session, text("Hello")).await;
    settle().await;
    handled(&session, text("I like the sea")).await;
    settle().await;

    let replies = fx.chat.replies_seen();
    let last = replies.last().expect("a reply prompt");
    assert!(last[0].content.contains("Today's topic: holidays."));
    let history: Vec<ChatMessage> = last[1..].to_vec();
    assert_eq!(
        history,
        [user("Hello"), assistant(REPLY), user("I like the sea")]
    );
    // The whole prompt is the teacher's, for the learner's profile.
    assert_eq!(
        *last,
        reply_messages(&history, &learner_environment(), Some("holidays"), "")
    );
}

/// `test_session.py:567`. Review Focus 1: the interrupted reply's partial text stays in the
/// history, its correction is still delivered, and two replies never stream at once.
#[tokio::test(start_paused = true)]
async fn a_new_message_interrupts_the_reply() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    handled(&session, text("Wait, one more thing")).await;
    hold.set();
    settle().await;

    let dones = fx.socket.dones();
    assert_eq!(dones[0], done("t1", "Nice", true));
    assert_eq!(dones[1].turn_id, "t2");
    assert_eq!(dones.len(), 2);
    // Both messages are still corrected.
    assert_eq!(corrected_turns(&fx.socket.corrections()), ["t1", "t2"]);
    // Nothing of the first reply after its end.
    let events = fx.socket.events();
    let t1_done = events
        .iter()
        .position(|e| matches!(e, ServerEvent::AssistantTextDone(d) if d.turn_id == "t1"))
        .expect("t1's end");
    let late: Vec<&ServerEvent> = events[t1_done + 1..]
        .iter()
        .filter(|e| match e {
            ServerEvent::AssistantTextDelta(d) => d.turn_id == "t1",
            ServerEvent::AssistantTextDone(d) => d.turn_id == "t1",
            ServerEvent::TurnMetrics(m) => m.turn_id == "t1",
            _ => false,
        })
        .collect();
    assert_eq!(late, Vec::<&ServerEvent>::new());
    // The second reply is written knowing what the tutor had said.
    let replies = fx.chat.replies_seen();
    assert_eq!(
        replies[1][1..],
        [
            user("Hello"),
            assistant("Nice"),
            user("Wait, one more thing")
        ]
    );
    assert_eq!(
        fx.chat.most_replies_open(),
        1,
        "two replies streamed at once"
    );
}

/// `test_session.py:586`. `input.interrupt` returns once the reply has stopped.
#[tokio::test(start_paused = true)]
async fn explicit_interrupt() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert!(handled(&session, session_support::interrupt()).await);
    assert_eq!(fx.socket.dones(), [done("t1", "Nice", true)]);
    assert!(handled(&session, session_support::interrupt()).await); // nothing to stop: fine

    hold.set();
    settle().await;
    assert_eq!(fx.socket.dones().len(), 1);
    assert_eq!(
        fx.socket.deltas().len(),
        1,
        "no chunk after the interruption"
    );
    assert_eq!(
        fx.socket.metrics(),
        [],
        "an interrupted reply has no metrics"
    );
    // The correction of the message whose reply was cut still arrives.
    assert_eq!(corrected_turns(&fx.socket.corrections()), ["t1"]);
}

/// `test_session.py:599`
#[tokio::test(start_paused = true)]
async fn messages_before_start_are_rejected() {
    let fx = Fixture::new();
    let session = fx.session();

    assert!(handled(&session, text("Hello")).await);

    assert_eq!(fx.socket.events(), [ServerEvent::ErrorEvent(not_started())]);
    assert!(!not_started().retryable);
    assert_eq!(fx.chat.seen(), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(fx.notebook.calls(), Vec::<String>::new());
}

/// Python's `handle`: an interrupt or an update before `session.start` is no error (there is
/// nothing to stop, and the voice choice is kept for the start).
#[tokio::test(start_paused = true)]
async fn an_interrupt_or_an_update_before_start_sends_nothing() {
    let fx = Fixture::new();
    let session = fx.session();

    assert!(handled(&session, session_support::interrupt()).await);
    assert!(handled(&session, update(true)).await);
    assert!(handled(&session, update(false)).await);

    assert_eq!(fx.socket.events(), []);
}

/// `test_session.py:609`. A failed reply leaves no `assistant.text.done` and no `turn.metrics`
/// (`session.py:410-412`).
#[tokio::test(start_paused = true)]
async fn provider_failures_are_reported() {
    let fx = Fixture::new();
    fx.chat.set_reply_error(Some(provider_error(
        ProviderErrorReason::Auth,
        "The provider rejected the API key (HTTP 401).",
    )));
    fx.chat
        .set_correction_error(Some(provider_error(ProviderErrorReason::Auth, "nope")));
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(
        fx.socket.errors(),
        [error_event(
            ErrorCode::LlmFailed,
            "The provider rejected the API key (HTTP 401)."
        )]
    );
    assert_eq!(fx.socket.corrections(), []);
    assert_eq!(fx.socket.dones(), []);
    assert_eq!(fx.socket.metrics(), []);
}

/// `session.py:410-412`: chunks were sent before the failure, but the reply is not the
/// conversation's: neither the next prompt nor the record holds them.
#[tokio::test(start_paused = true)]
async fn a_reply_that_fails_midway_is_not_kept() {
    let fx = Fixture::new();
    fx.chat.fail_reply_after(
        1,
        provider_error(ProviderErrorReason::Connection, "The connection dropped."),
    );
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    handled(&session, text("Again")).await;
    settle().await;

    let deltas: Vec<(String, String)> = fx
        .socket
        .deltas()
        .into_iter()
        .map(|d| (d.turn_id, d.text))
        .collect();
    assert_eq!(
        deltas,
        [
            ("t1".to_owned(), "Nice".to_owned()),
            ("t2".to_owned(), "Nice".to_owned())
        ]
    );
    let failed = error_event(ErrorCode::LlmFailed, "The connection dropped.");
    assert_eq!(fx.socket.errors(), [failed.clone(), failed]);
    assert_eq!(fx.socket.dones(), []);
    assert_eq!(fx.socket.metrics(), []);
    assert_eq!(corrected_turns(&fx.socket.corrections()), ["t1", "t2"]);
    let replies = fx.chat.replies_seen();
    assert_eq!(replies[1][1..], [user("Hello"), user("Again")]);

    close(&session).await;
    let tutors: Vec<(String, bool)> = fx
        .notebook
        .turns()
        .into_iter()
        .map(|t| (t.tutor, t.interrupted))
        .collect();
    assert_eq!(tutors, [(String::new(), false), (String::new(), false)]);
}

/// `test_session.py:628`
#[tokio::test(start_paused = true)]
async fn unusable_corrections_are_skipped() {
    let fx = Fixture::new();
    fx.chat.set_correction("I think it is fine!");
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(fx.socket.corrections(), []);
    assert_eq!(fx.socket.dones().len(), 1);
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:640`
#[tokio::test(start_paused = true)]
async fn an_empty_reply_has_no_first_token() {
    let fx = Fixture::new();
    fx.chat.set_reply(&[]);
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!(metrics.first_token_ms, None);
    assert_eq!(fx.socket.dones(), [done("t1", "", false)]);
    assert_eq!(fx.socket.deltas(), []);
}

/// `test_session.py:651`
#[tokio::test(start_paused = true)]
async fn ending_stops_everything() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;

    assert!(!handled(&session, session_support::end()).await);
    let sent = fx.socket.sent();
    hold.set();
    settle().await;

    assert_eq!(fx.socket.metrics(), []);
    assert_eq!(fx.socket.corrections(), []);
    assert_eq!(fx.socket.events_from(sent), [], "nothing after the end");
    assert_eq!(fx.notebook.count("save"), 1);
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// `session.py:308-344`: `learner_said` is how a transcription starts its turn: the transcript
/// carries the recognition's time and whether the turn was cut, and the record its source.
#[tokio::test(start_paused = true)]
async fn a_turn_said_aloud_is_announced_with_its_timing() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;

    within(
        "a spoken turn",
        session.learner_said(
            "I have went to the beach".to_owned(),
            InputSource::Voice,
            Some(1234),
            true,
        ),
    )
    .await
    .expect("the transcript is sent");
    settle().await;

    let [transcript] = fx.socket.transcripts().try_into().expect("one transcript");
    assert_eq!(transcript.turn_id, "t1");
    assert_eq!(transcript.text, "I have went to the beach");
    assert_eq!(transcript.source, InputSource::Voice);
    assert_eq!(transcript.stt_ms, Some(1234));
    assert!(transcript.cut);
    assert_eq!(fx.socket.dones(), [done("t1", REPLY, false)]);
    close(&session).await;
    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!(turn.source, InputSource::Voice);
}

// ---------------------------------------------------------------- the prompts and metrics

/// The prompts are the teacher's (`reply_messages`, `correction_messages`) for the learner's
/// profile and native language, and every stream leaves the token limit to the provider.
#[tokio::test(start_paused = true)]
async fn the_reply_and_correction_prompts_are_the_teachers() {
    let fx = Fixture::new();
    let profile = LearnerProfile {
        level: CefrLevel::C1,
        explanations: ExplanationLanguage::Native,
    };
    fx.learner.save(profile.clone()).await.expect("saved");
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    let calls = fx.chat.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        fx.chat.replies_seen(),
        [reply_messages(
            &[user("I have went to the beach")],
            &profile,
            None,
            ""
        )]
    );
    assert_eq!(
        fx.chat.corrections_seen(),
        [correction_messages(
            "I have went to the beach",
            &profile,
            NATIVE_LANGUAGE
        )]
    );
    assert!(
        calls.iter().all(|(_, max_tokens)| max_tokens.is_none()),
        "a token limit was set: {calls:?}"
    );
}

/// `HISTORY_LIMIT`: the model is sent the last 20 messages of the conversation, whatever they
/// start with.
#[tokio::test(start_paused = true)]
async fn the_history_sent_is_the_last_twenty_messages() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    for n in 1..=11 {
        handled(&session, text(&format!("Message {n}"))).await;
        settle().await;
    }

    let replies = fx.chat.replies_seen();
    assert_eq!(
        replies[9].len(),
        1 + 19,
        "the 10th reply: 19 messages, all of them"
    );
    let mut history: Vec<ChatMessage> = Vec::new();
    for n in 1..=10 {
        history.push(user(&format!("Message {n}")));
        history.push(assistant(REPLY));
    }
    history.push(user("Message 11"));
    let last = &replies[10];
    assert_eq!(last.len(), 1 + 20);
    assert_eq!(last[1..], history[1..]);
    assert_eq!(
        last[1].role,
        Role::Assistant,
        "the first message is the first reply"
    );
}

/// `_elapsed_ms`: from the learner's message, read on the session's clock, in milliseconds.
#[tokio::test(start_paused = true)]
async fn latencies_are_measured_from_the_learners_message() {
    let fx = Fixture::new();
    fx.chat.time(fx.clock, &[ms(250), ms(400)], Some(ms(700)));
    let answer = fx.chat.hold_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    assert_eq!(
        fx.socket.metrics(),
        [TurnMetrics {
            v: PROTOCOL_VERSION,
            turn_id: "t1".to_owned(),
            first_token_ms: Some(250),
            reply_ms: 400,
            first_audio_ms: None,
        }]
    );
    answer.set();
    settle().await;
    let [correction] = fx.socket.corrections().try_into().expect("one correction");
    assert_eq!(correction.latency_ms, 700);
}

/// `round()` rounds halves to even: 62.5 ms is 62, 312.5 ms is 312, 562.5 ms is 562.
#[tokio::test(start_paused = true)]
async fn latencies_round_half_to_even() {
    let fx = Fixture::new();
    fx.chat
        .time(fx.clock, &[us(62_500), us(312_500)], Some(us(562_500)));
    let answer = fx.chat.hold_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    answer.set();
    settle().await;

    let [metrics] = fx.socket.metrics().try_into().expect("one turn.metrics");
    assert_eq!((metrics.first_token_ms, metrics.reply_ms), (Some(62), 312));
    let [correction] = fx.socket.corrections().try_into().expect("one correction");
    assert_eq!(correction.latency_ms, 562);
}

// ---------------------------------------------------------------- the start's warnings (842-866)

/// `test_session.py:842`. The saved models are not installed: the defaults stand in, and the
/// session still starts.
#[tokio::test(start_paused = true)]
async fn missing_model_warns_at_start() {
    let fx = Fixture::new();
    fx.save_missing_models();
    let session = fx.session();

    handled(&session, start()).await;

    let events = fx.socket.events();
    assert_eq!(events[0], ready_on_the_environment());
    assert_eq!(
        events[1..],
        [
            ServerEvent::ErrorEvent(error_event(
                ErrorCode::SpeechModelMissing,
                RECOGNITION_MISSING
            )),
            ServerEvent::ErrorEvent(error_event(ErrorCode::SpeechModelMissing, VOICE_MISSING)),
        ]
    );
}

/// `test_session.py:859`
#[tokio::test(start_paused = true)]
async fn nothing_is_missing_by_default() {
    let fx = Fixture::new();
    let session = fx.session();

    handled(&session, start()).await;

    assert_eq!(fx.socket.events(), [ready_on_the_environment()]);
}

/// The start reads the LLM settings, the learner's profile and the speech settings before it
/// sends or opens anything: when one cannot be read, `handle` fails with `Storage` (the socket
/// loop then drops the socket), and the session never started.
#[tokio::test(start_paused = true)]
async fn a_start_whose_settings_cannot_be_read_fails() {
    for broken in ["llm", "learner", "speech"] {
        let mut fx = Fixture::new();
        match broken {
            "llm" => fx.break_llm_store(),
            "learner" => fx.break_learner_store(),
            _ => fx.saved_speech.fail_loads(true),
        }
        let session = fx.session();

        let started = handle(&session, start()).await;

        assert!(
            matches!(started, Err(SessionError::Storage(_))),
            "{broken}: {started:?}"
        );
        assert_eq!(fx.socket.events(), [], "{broken}");
        assert_eq!(fx.notebook.calls(), Vec::<String>::new(), "{broken}");
        assert!(handled(&session, text("Hello")).await);
        assert_eq!(
            fx.socket.events(),
            [ServerEvent::ErrorEvent(not_started())],
            "{broken}"
        );
        close(&session).await;
        assert_eq!(fx.notebook.calls(), Vec::<String>::new(), "{broken}");
    }
}

// ---------------------------------------------------------------- a model per task (1249-1962)

/// `test_session.py:1280`
#[tokio::test(start_paused = true)]
async fn reply_and_correction_use_their_own_models() {
    let fx = Fixture::new();
    let (sonnet, haiku) = fx.sonnet_and_haiku();
    let session = fx.session();

    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    // The reply streamed from "sonnet", the correction from "haiku".
    let deltas: Vec<String> = fx.socket.deltas().into_iter().map(|d| d.text).collect();
    assert_eq!(deltas, ["Sonnet", " replies."]);
    assert_eq!(fx.socket.dones(), [done("t1", "Sonnet replies.", false)]);
    let [correction] = fx.socket.corrections().try_into().expect("one correction");
    assert_eq!(correction.corrected, HAIKU_CORRECTED);
    assert_eq!(sonnet.kinds_seen(), [false]);
    assert_eq!(haiku.kinds_seen(), [true]);
    // Both models were built from the one registered provider, with its one key.
    let built = fx.models.built();
    let mut models: Vec<&str> = built.iter().map(|c| c.model.as_str()).collect();
    models.sort_unstable();
    models.dedup();
    assert_eq!(models, ["haiku", "sonnet"]);
    assert!(
        built.iter().all(|c| (c.kind, c.base_url.as_str())
            == (ProviderKind::Anthropic, "https://api.anthropic.com"))
    );
    assert!(built.iter().all(|c| c.api_key.expose() == work_key()));
}

/// `test_session.py:1308`
#[tokio::test(start_paused = true)]
async fn session_ready_names_the_registered_provider() {
    let fx = Fixture::new();
    fx.sonnet_and_haiku();
    let session = fx.session();

    handled(&session, start()).await;

    // The registered provider's name, and the conversation's model (not the corrections').
    assert_eq!(
        fx.socket.events(),
        [ready(CefrLevel::B1, "Anthropic at work", "sonnet")]
    );
}

/// `test_session.py:1322` (`key-rejected` and `required-key-dropped`). Corrections are on
/// their own provider, `OpenAI`, which fails on every call. The session still starts and
/// replies; the learner is told once, without a key.
#[tokio::test(start_paused = true)]
async fn corrections_failed_once_when_models_differ() {
    for corrections_key in [session_support::corrections_key(), String::new()] {
        let fx = Fixture::new();
        let sonnet = ScriptedChat::new();
        let failing = ScriptedChat::failing(&rejected());
        fx.models.add("sonnet", &sonnet);
        fx.models.add("gpt-5-mini", &failing);
        let grader = registered(
            "grader",
            "OpenAI",
            ProviderKind::Openai,
            "https://api.openai.com/v1",
            &corrections_key,
        );
        fx.saved_llm.put(Some(saved_llm(
            vec![work(), grader],
            &[
                (LlmTask::Conversation, assignment("work", "sonnet")),
                (LlmTask::Corrections, assignment("grader", "gpt-5-mini")),
            ],
        )));
        let (logs, _guard) = capture_logs();
        let session = fx.session();

        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;

        let case = if corrections_key.is_empty() {
            "required-key-dropped"
        } else {
            "key-rejected"
        };
        assert!(
            matches!(fx.socket.events()[0], ServerEvent::SessionReady(_)),
            "{case}: the session still starts"
        );
        // On the first failed correction.
        assert_eq!(
            fx.socket.errors(),
            [corrections_failed_rejected()],
            "{case}"
        );

        handled(&session, text("I have saw a dolphin")).await;
        settle().await;

        assert_eq!(
            fx.socket.errors(),
            [corrections_failed_rejected()],
            "{case}: once"
        );
        assert_eq!(
            fx.socket.dones(),
            [done("t1", REPLY, false), done("t2", REPLY, false)],
            "{case}"
        );
        assert_eq!(fx.socket.corrections(), [], "{case}");
        // Each turn still asked for its correction, and each skipped one is logged.
        assert_eq!(failing.kinds_seen(), [true, true], "{case}");
        let warnings: Vec<String> = logs
            .warnings_from(SESSION_TARGET)
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert_eq!(
            warnings,
            [
                "No correction for turn t1: The provider rejected the API key.",
                "No correction for turn t2: The provider rejected the API key.",
            ],
            "{case}"
        );
        let keys: Vec<String> = [env_key(), work_key(), corrections_key.clone()]
            .into_iter()
            .filter(|key| !key.is_empty())
            .collect();
        let sent: Vec<String> = fx
            .socket
            .events()
            .iter()
            .map(|event| serde_json::to_string(event).expect("JSON"))
            .collect();
        let logged: Vec<String> = logs.lines().into_iter().map(|line| line.text).collect();
        for key in &keys {
            assert!(
                !sent
                    .iter()
                    .chain(&logged)
                    .any(|text| text.contains(key.as_str())),
                "{case}: a key leaked"
            );
        }
    }
}

/// `test_session.py:1381` (`same-as-conversation` and `same-pair-chosen`, each with the reply
/// failing or working). Both tasks resolve to the same provider and model: the conversation's
/// own `llm_failed` reports a failure of that model, and a correction that fails while the reply
/// works is not reported either (the comparison is made at the start).
#[tokio::test(start_paused = true)]
async fn no_corrections_failed_when_same_pair() {
    for same_pair_chosen in [false, true] {
        for reply_fails in [true, false] {
            let fx = Fixture::new();
            if same_pair_chosen {
                fx.saved_llm.put(Some(saved_llm(
                    Vec::new(),
                    &[
                        (
                            LlmTask::Conversation,
                            assignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
                        ),
                        (
                            LlmTask::Corrections,
                            assignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
                        ),
                    ],
                )));
            }
            fx.chat.set_correction_error(Some(rejected()));
            if reply_fails {
                fx.chat.set_reply_error(Some(rejected()));
            }
            let session = fx.session();

            handled(&session, start()).await;
            two_turns(&session).await;

            let case = format!("same pair chosen: {same_pair_chosen}, reply fails: {reply_fails}");
            let expected = if reply_fails {
                vec![ErrorCode::LlmFailed, ErrorCode::LlmFailed]
            } else {
                Vec::new()
            };
            assert_eq!(
                session_support::codes(&fx.socket.errors()),
                expected,
                "{case}"
            );
            assert_eq!(fx.socket.corrections(), [], "{case}");
            assert_eq!(
                fx.socket.dones().len(),
                if reply_fails { 0 } else { 2 },
                "{case}"
            );
        }
    }
}

/// `test_session.py:1427`. Malformed JSON is the model's answer, not a configuration problem: it
/// is skipped with a warning, even when Corrections has a model of its own.
#[tokio::test(start_paused = true)]
async fn malformed_correction_json_stays_silent() {
    let fx = Fixture::new();
    let (_, haiku) = fx.sonnet_and_haiku();
    haiku.set_correction("I think it is fine!");
    let (logs, _guard) = capture_logs();
    let session = fx.session();

    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(fx.socket.errors(), []);
    assert_eq!(fx.socket.corrections(), []);
    assert_eq!(fx.socket.dones(), [done("t1", "Sonnet replies.", false)]);
    let warnings: Vec<String> = logs
        .warnings_from(SESSION_TARGET)
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert_eq!(
        warnings,
        ["No correction for turn t1: no JSON object in the model's answer"]
    );
}

/// Python's `FAILURES`: a failure of each reason, worded as the adapters word it.
fn failures() -> Vec<(&'static str, ProviderError)> {
    vec![
        ("auth", from_status(401, "", None)),
        ("not_found", from_status(404, "", None)),
        ("rate_limited", from_status(429, "", None)),
        (
            "bad_request",
            from_status(400, "max_tokens is too large for this model", None),
        ),
        ("unavailable", from_status(503, "overloaded", None)),
        ("connection", connection_failed("https://api.anthropic.com")),
        ("connection-timeout", timed_out("https://api.anthropic.com")),
    ]
}

/// The place of each reason: exhaustive, so a new reason stops this file compiling.
const fn reason_index(reason: ProviderErrorReason) -> usize {
    match reason {
        ProviderErrorReason::Auth => 0,
        ProviderErrorReason::NotFound => 1,
        ProviderErrorReason::RateLimited => 2,
        ProviderErrorReason::BadRequest => 3,
        ProviderErrorReason::Unavailable => 4,
        ProviderErrorReason::Connection => 5,
    }
}

/// `test_session.py:1527`. A new `ProviderErrorReason` must join the tests below.
#[test]
fn the_failures_cover_every_reason() {
    let mut covered: Vec<usize> = failures()
        .iter()
        .map(|(_, error)| reason_index(error.reason))
        .collect();
    covered.sort_unstable();
    covered.dedup();
    assert_eq!(covered, [0, 1, 2, 3, 4, 5]);
}

/// `test_session.py:1534`. Corrections on another model of the conversation's provider (one key,
/// two models): every kind of provider failure is reported, once, with the adapter's message.
#[tokio::test(start_paused = true)]
async fn any_provider_failure_of_corrections_is_reported_once() {
    for (name, error) in failures() {
        let fx = Fixture::new();
        let (_, haiku) = fx.sonnet_and_haiku();
        haiku.set_correction_error(Some(error.clone()));
        let session = fx.session();

        handled(&session, start()).await;
        two_turns(&session).await;

        assert_eq!(fx.socket.errors(), [corrections_failed(&error)], "{name}");
        assert_eq!(
            texts_of_dones(&fx),
            ["Sonnet replies.", "Sonnet replies."],
            "{name}"
        );
        assert_eq!(fx.socket.corrections(), [], "{name}");
    }
}

/// `test_session.py:1559`. Corrections resolve to the conversation's provider and model: whatever
/// the failure, and even while the replies work, it is never `corrections_failed`.
#[tokio::test(start_paused = true)]
async fn no_provider_failure_is_reported_on_the_conversations_pair() {
    for same_pair_chosen in [false, true] {
        for (name, error) in failures() {
            let fx = Fixture::new();
            let sonnet = ScriptedChat::replying(&["Sonnet", " replies."], CORRECTION);
            sonnet.set_correction_error(Some(error));
            fx.models.add("sonnet", &sonnet);
            let mut tasks = vec![(LlmTask::Conversation, assignment("work", "sonnet"))];
            if same_pair_chosen {
                tasks.push((LlmTask::Corrections, assignment("work", "sonnet")));
            }
            fx.saved_llm.put(Some(saved_llm(vec![work()], &tasks)));
            let session = fx.session();

            handled(&session, start()).await;
            two_turns(&session).await;

            let case = format!("{name}, same pair chosen: {same_pair_chosen}");
            assert_eq!(fx.socket.errors(), [], "{case}");
            assert_eq!(
                texts_of_dones(&fx),
                ["Sonnet replies.", "Sonnet replies."],
                "{case}"
            );
            assert_eq!(
                sorted(sonnet.kinds_seen()),
                [false, false, true, true],
                "{case}"
            );
        }
    }
}

/// `test_session.py:1595`. Corrections name the conversation's model on another registered
/// provider (a proxy): the pair is compared by provider id too, so its failures are reported.
#[tokio::test(start_paused = true)]
async fn the_same_model_on_another_provider_is_another_pair() {
    let fx = Fixture::new();
    let sonnet = ScriptedChat::replying(&["Sonnet", " replies."], CORRECTION);
    sonnet.set_correction_error(Some(rejected()));
    fx.models.add("sonnet", &sonnet);
    let proxy = registered(
        "proxy",
        "Proxy",
        ProviderKind::AnthropicCompatible,
        "http://proxy.lan",
        &grader_key(),
    );
    fx.saved_llm.put(Some(saved_llm(
        vec![work(), proxy],
        &[
            (LlmTask::Conversation, assignment("work", "sonnet")),
            (LlmTask::Corrections, assignment("proxy", "sonnet")),
        ],
    )));
    let session = fx.session();

    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(fx.socket.errors(), [corrections_failed_rejected()]);
    let built: Vec<(String, String)> = fx
        .models
        .built()
        .into_iter()
        .map(|c| (c.base_url, c.model))
        .collect();
    assert_eq!(
        built,
        [
            ("https://api.anthropic.com".to_owned(), "sonnet".to_owned()),
            ("http://proxy.lan".to_owned(), "sonnet".to_owned()),
        ]
    );
}

/// `test_session.py:1628`. Both corrections fail in the same turn of the runtime, and the report's
/// send yields, so the second failure is handled while the first is being reported: only a flag
/// set before that send keeps it from reporting too.
#[tokio::test(start_paused = true)]
async fn two_corrections_failing_together_report_once() {
    let fx = Fixture::new();
    fx.socket.set_yields(true);
    let (_, grader) = fx.failing_corrections();
    let hold = grader.hold();
    let (logs, _guard) = capture_logs();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    handled(&session, text("I have saw a dolphin")).await;
    settle().await; // both corrections wait on the grader

    assert_eq!(grader.kinds_seen(), [true, true]);
    hold.set();
    settle().await;

    assert_eq!(fx.socket.errors(), [corrections_failed_rejected()]);
    // Each skipped correction is still logged.
    assert_eq!(logs.warnings_from(SESSION_TARGET).len(), 2);
}

/// `test_session.py:1655`. The flag belongs to the session: another window open at the same time,
/// and a reconnect after the first one ends, report the failure again (each once).
#[tokio::test(start_paused = true)]
async fn each_session_reports_its_own_corrections_failure() {
    let fx = Fixture::new();
    fx.failing_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    let (other_window, beside, _) = fx.another_session();
    handled(&other_window, start()).await;
    for said in ["I have saw a dolphin", "I have ate fish"] {
        handled(&other_window, text(said)).await;
        settle().await;
    }
    handled(&other_window, session_support::end()).await;
    assert!(!handled(&session, session_support::end()).await);

    let (reconnected, after, _) = fx.another_session();
    handled(&reconnected, start()).await;
    for said in ["I have went home", "I have slept"] {
        handled(&reconnected, text(said)).await;
        settle().await;
    }

    assert_eq!(fx.socket.errors(), [corrections_failed_rejected()]);
    assert_eq!(beside.errors(), [corrections_failed_rejected()]);
    assert_eq!(after.errors(), [corrections_failed_rejected()]);
}

/// `test_session.py:1692`. Registered through the service, as the API does: the name keeps the
/// user's case and inner spaces; only the surrounding spaces go.
#[tokio::test(start_paused = true)]
async fn session_ready_names_the_provider_as_the_user_typed_it() {
    let fx = Fixture::new();
    fx.models.add("sonnet", &ScriptedChat::new());
    // The body as the route validates it.
    let create = ProviderCreate::from_json(&json!({
        "name": "  my CLAUDE  at Work ",
        "kind": "anthropic",
        "base_url": "https://api.anthropic.com",
        "api_key": work_key(),
    }))
    .expect("a valid body");
    let view = fx.llm.add_provider(&create).await.expect("added");
    let [added] = view
        .providers
        .into_iter()
        .filter(|p| !p.from_environment)
        .collect::<Vec<_>>()
        .try_into()
        .expect("one provider added");
    fx.llm
        .assign_task(
            LlmTask::Conversation,
            &TaskInput {
                provider_id: Some(added.id),
                model: Some("sonnet".to_owned()),
                same_as_conversation: false,
            },
        )
        .await
        .expect("assigned");
    let session = fx.session();

    handled(&session, start()).await;

    assert_eq!(
        fx.socket.events(),
        [ready(CefrLevel::B1, "my CLAUDE  at Work", "sonnet")]
    );
}

/// `test_session.py:1717`. The conversation's provider was removed by hand from the database: the
/// task is dropped at load, and the header names the environment's provider and `VT_LLM_MODEL`.
/// Corrections, still on a registered provider, keep their own model.
#[tokio::test(start_paused = true)]
async fn a_dangling_conversation_task_falls_back_to_the_environment() {
    let fx = Fixture::new();
    let (_, haiku) = fx.sonnet_and_haiku();
    fx.saved_llm.put(Some(saved_llm(
        vec![work()],
        &[
            (LlmTask::Conversation, assignment("gone", "sonnet")),
            (LlmTask::Corrections, assignment("work", "haiku")),
        ],
    )));
    let (logs, _guard) = capture_logs();
    let session = fx.session();

    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(fx.socket.events()[0], ready_on_the_environment());
    assert_eq!(texts_of_dones(&fx), [REPLY]);
    let corrected: Vec<String> = fx
        .socket
        .corrections()
        .into_iter()
        .map(|c| c.corrected)
        .collect();
    assert_eq!(corrected, [HAIKU_CORRECTED]);
    assert_eq!(fx.chat.kinds_seen(), [false]);
    assert_eq!(haiku.kinds_seen(), [true]);
    assert!(
        logs.warnings_from("vt_api::services::llm")
            .iter()
            .any(|line| line.text.contains("conversation task")),
        "{:?}",
        logs.lines()
    );
}

/// `test_session.py:1752`. Corrections' provider was removed by hand: the task falls back to "Same
/// as conversation" at load, so the conversation's model corrects too, and its failures are not
/// reported on their own.
#[tokio::test(start_paused = true)]
async fn a_dangling_corrections_task_follows_the_conversation() {
    let fx = Fixture::new();
    let (sonnet, haiku) = fx.sonnet_and_haiku();
    sonnet.set_correction_error(Some(rejected()));
    fx.saved_llm.put(Some(saved_llm(
        vec![work()],
        &[
            (LlmTask::Conversation, assignment("work", "sonnet")),
            (LlmTask::Corrections, assignment("gone", "haiku")),
        ],
    )));
    let session = fx.session();

    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(sorted(sonnet.kinds_seen()), [false, true]);
    assert_eq!(haiku.seen(), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:1780` (`barge-in` and `input.interrupt`). Interrupting the reply on "sonnet"
/// does not cancel the correction on "haiku", which arrives after the interruption.
#[tokio::test(start_paused = true)]
async fn an_interrupted_reply_keeps_its_correction_on_its_own_model() {
    for explicit in [false, true] {
        let fx = Fixture::new();
        let (sonnet, haiku) = fx.sonnet_and_haiku();
        let sonnet_hold = sonnet.hold();
        let haiku_hold = haiku.hold();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;

        if explicit {
            handled(&session, session_support::interrupt()).await;
        } else {
            handled(&session, text("Wait, I have went twice")).await;
        }
        settle().await;
        assert_eq!(
            fx.socket.dones()[0],
            done("t1", "Sonnet", true),
            "explicit: {explicit}"
        );
        // Still waiting on haiku.
        assert_eq!(fx.socket.corrections(), [], "explicit: {explicit}");

        haiku_hold.set();
        sonnet_hold.set();
        settle().await;

        let turns: Vec<&str> = if explicit {
            vec!["t1"]
        } else {
            vec!["t1", "t2"]
        };
        let corrections = fx.socket.corrections();
        assert_eq!(corrected_turns(&corrections), turns, "explicit: {explicit}");
        assert!(corrections.iter().all(|c| c.corrected == HAIKU_CORRECTED));
        assert_eq!(
            haiku.kinds_seen(),
            vec![true; turns.len()],
            "explicit: {explicit}"
        );
        assert!(!sonnet.kinds_seen().contains(&true), "explicit: {explicit}");
    }
}

/// `test_session.py:1818` (a socket whose sends yield, and one whose sends do not). Both replies
/// are interrupted (a new message, then `input.interrupt`) before either correction fails: the
/// failure is still reported, once, after the interruptions.
#[tokio::test(start_paused = true)]
async fn corrections_failed_after_barge_in_is_sent_once() {
    for yields in [false, true] {
        let fx = Fixture::new();
        fx.socket.set_yields(yields);
        let (sonnet, grader) = fx.failing_corrections();
        let _sonnet_hold = sonnet.hold();
        let grader_hold = grader.hold();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;
        handled(&session, text("Wait, I have went twice")).await;
        settle().await;
        handled(&session, session_support::interrupt()).await;
        settle().await;

        grader_hold.set();
        settle().await;

        let dones: Vec<(String, bool)> = fx
            .socket
            .dones()
            .into_iter()
            .map(|d| (d.turn_id, d.interrupted))
            .collect();
        assert_eq!(
            dones,
            [("t1".to_owned(), true), ("t2".to_owned(), true)],
            "yields: {yields}"
        );
        assert_eq!(
            fx.socket.errors(),
            [corrections_failed_rejected()],
            "yields: {yields}"
        );
        let events = fx.socket.events();
        let reported = events
            .iter()
            .position(|e| *e == ServerEvent::ErrorEvent(corrections_failed_rejected()))
            .expect("reported");
        let last_done = events
            .iter()
            .rposition(|e| matches!(e, ServerEvent::AssistantTextDone(_)))
            .expect("a reply's end");
        assert!(reported > last_done, "yields: {yields}");
    }
}

/// `test_session.py:1847`. Ending the session cancels the correction in flight: its failure is
/// never sent.
#[tokio::test(start_paused = true)]
async fn no_corrections_failed_once_the_session_ends() {
    let fx = Fixture::new();
    let (_, grader) = fx.failing_corrections();
    let hold = grader.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert!(!handled(&session, session_support::end()).await);
    hold.set();
    settle().await;

    assert_eq!(fx.socket.errors(), []);
}

/// `test_session.py:1867`. The learner moves both tasks to "opus" in Settings while practising:
/// this conversation keeps "sonnet" and "haiku", and the next one starts on "opus".
#[tokio::test(start_paused = true)]
async fn settings_saved_mid_session_apply_from_the_next_one() {
    let fx = Fixture::new();
    let (_, haiku) = fx.sonnet_and_haiku();
    let opus = ScriptedChat::replying(&["Opus", " replies."], CORRECTION);
    fx.models.add("opus", &opus);
    let session = fx.session();
    handled(&session, start()).await;

    fx.llm
        .assign_task(
            LlmTask::Conversation,
            &TaskInput {
                provider_id: Some("work".to_owned()),
                model: Some("opus".to_owned()),
                same_as_conversation: false,
            },
        )
        .await
        .expect("assigned");
    fx.llm
        .assign_task(
            LlmTask::Corrections,
            &TaskInput {
                provider_id: None,
                model: None,
                same_as_conversation: true,
            },
        )
        .await
        .expect("assigned");
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(texts_of_dones(&fx), ["Sonnet replies."]);
    let corrected: Vec<String> = fx
        .socket
        .corrections()
        .into_iter()
        .map(|c| c.corrected)
        .collect();
    assert_eq!(corrected, [HAIKU_CORRECTED]);
    assert_eq!(haiku.kinds_seen(), [true]);
    assert_eq!(opus.seen(), Vec::<Vec<ChatMessage>>::new());

    let (following, later, _) = fx.another_session();
    handled(&following, start()).await;
    handled(&following, text("I have went to the beach")).await;
    settle().await;

    assert_eq!(
        later.events()[0],
        ready(CefrLevel::B1, "Anthropic at work", "opus")
    );
    let dones: Vec<String> = later.dones().into_iter().map(|d| d.text).collect();
    assert_eq!(dones, ["Opus replies."]);
    let corrected: Vec<String> = later
        .corrections()
        .into_iter()
        .map(|c| c.corrected)
        .collect();
    assert_eq!(corrected, [CORRECTED]);
    assert_eq!(sorted(opus.kinds_seen()), [false, true]);
    assert_eq!(haiku.kinds_seen(), [true], "not asked again");
}

/// `test_session.py:1906` (`moved-to-same-as-conversation` and `moved-to-a-failing-provider`). A
/// Corrections change saved mid-session changes neither the running session's model nor whether
/// its failures are reported.
#[tokio::test(start_paused = true)]
async fn whether_corrections_failures_are_reported_is_settled_at_start() {
    for starts_apart in [true, false] {
        let fx = Fixture::new();
        let grader = if starts_apart {
            fx.failing_corrections().1
        } else {
            // Nothing saved: both tasks on the environment's model.
            let grader = ScriptedChat::failing(&rejected());
            fx.models.add("gpt-5-mini", &grader);
            grader
        };
        let session = fx.session();
        handled(&session, start()).await;

        if starts_apart {
            fx.llm
                .assign_task(
                    LlmTask::Corrections,
                    &TaskInput {
                        provider_id: None,
                        model: None,
                        same_as_conversation: true,
                    },
                )
                .await
                .expect("assigned");
        } else {
            fx.llm
                .add_provider(&ProviderCreate {
                    name: "OpenAI".to_owned(),
                    kind: ProviderKind::Openai,
                    base_url: "https://api.openai.com/v1".to_owned(),
                    api_key: Some(grader_key()),
                })
                .await
                .expect("added");
            let view = fx.llm.view().await.expect("the settings");
            let added = view
                .providers
                .into_iter()
                .find(|p| p.name == "OpenAI")
                .expect("the provider added");
            fx.llm
                .assign_task(
                    LlmTask::Corrections,
                    &TaskInput {
                        provider_id: Some(added.id),
                        model: Some("gpt-5-mini".to_owned()),
                        same_as_conversation: false,
                    },
                )
                .await
                .expect("assigned");
        }
        handled(&session, text("I have went to the beach")).await;
        settle().await;

        if starts_apart {
            assert_eq!(fx.socket.errors(), [corrections_failed_rejected()]);
            assert_eq!(grader.kinds_seen(), [true]);
        } else {
            assert_eq!(fx.socket.errors(), []);
            assert_eq!(grader.seen(), Vec::<Vec<ChatMessage>>::new());
            let corrected: Vec<String> = fx
                .socket
                .corrections()
                .into_iter()
                .map(|c| c.corrected)
                .collect();
            assert_eq!(corrected, [CORRECTED]);
            assert_eq!(sorted(fx.chat.kinds_seen()), [false, true]);
        }
    }
}

// ---------------------------------------------------------------- the record (1963-2120)

fn turn(turn_id: &str, learner: &str, tutor: &str, interrupted: bool) -> Turn {
    Turn {
        turn_id: turn_id.to_owned(),
        source: InputSource::Text,
        learner: learner.to_owned(),
        tutor: tutor.to_owned(),
        interrupted,
        correction: None,
    }
}

/// `CORRECTION`, as a note keeps it.
fn the_correction() -> NoteCorrection {
    NoteCorrection {
        corrected: CORRECTED.to_owned(),
        items: vec![item()],
    }
}

/// `test_session.py:1963`. Two typed turns, both answered; only the first needs a correction. A
/// correction with no items is "nothing to fix", and the turn keeps none.
#[tokio::test(start_paused = true)]
async fn close_saves_turns_replies_and_corrections() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;
    fx.chat.set_correction(NOTHING_TO_FIX);
    handled(&session, text("I like the sea")).await;
    settle().await;

    close(&session).await;

    let record = fx.notebook.record();
    assert_eq!(
        record.turns(),
        [
            Turn {
                correction: Some(the_correction()),
                ..turn("t1", "I have went to the beach", REPLY, false)
            },
            turn("t2", "I like the sea", REPLY, false),
        ]
    );
    assert_eq!(record.started(), session_support::started());
    assert_eq!(record.level, CefrLevel::B1);
    assert_eq!(
        record.conversation_model,
        format!("{ENV_PROVIDER} · {ENV_MODEL}")
    );
    assert_eq!(
        record.conversation_model,
        "Ollama Cloud (environment) · gpt-oss:120b"
    );
}

/// `test_session.py:1994`. The saved level, and the conversation's provider and model (not the
/// corrections').
#[tokio::test(start_paused = true)]
async fn the_record_names_the_level_and_the_conversation_model() {
    let fx = Fixture::new();
    fx.sonnet_and_haiku();
    fx.learner
        .save(LearnerProfile {
            level: CefrLevel::A2,
            explanations: ExplanationLanguage::English,
        })
        .await
        .expect("saved");
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    close(&session).await;

    let record = fx.notebook.record();
    assert_eq!(
        (record.level, record.conversation_model.as_str()),
        (CefrLevel::A2, "Anthropic at work · sonnet")
    );
    assert_eq!(record.turns()[0].tutor, "Sonnet replies.");
}

/// `test_session.py:2030`. A reply cut by the next message, one that finishes, and one cut by the
/// close: each keeps what was written, and whether it was interrupted.
#[tokio::test(start_paused = true)]
async fn interrupted_replies_are_recorded_as_interrupted() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    handled(&session, text("Wait, one more thing")).await; // barge-in
    hold.set();
    settle().await;
    let _second = fx.chat.hold();
    handled(&session, text("And another")).await;
    settle().await;

    close(&session).await; // stops the third reply after "Nice"

    let tutors: Vec<(String, String, bool)> = fx
        .notebook
        .turns()
        .into_iter()
        .map(|t| (t.turn_id, t.tutor, t.interrupted))
        .collect();
    assert_eq!(
        tutors,
        [
            ("t1".to_owned(), "Nice".to_owned(), true),
            ("t2".to_owned(), REPLY.to_owned(), false),
            ("t3".to_owned(), "Nice".to_owned(), true),
        ]
    );
}

/// `test_session.py:2055` (`failed` and `empty`).
#[tokio::test(start_paused = true)]
async fn a_turn_without_a_reply_keeps_no_tutor_text() {
    for failed in [true, false] {
        let fx = Fixture::new();
        if failed {
            fx.chat
                .set_reply_error(Some(provider_error(ProviderErrorReason::Auth, "nope")));
        } else {
            fx.chat.set_reply(&[]);
        }
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;

        close(&session).await;

        let [turn] = fx.notebook.turns().try_into().expect("one turn");
        assert_eq!(
            (turn.learner.as_str(), turn.tutor.as_str(), turn.interrupted),
            ("I have went to the beach", "", false),
            "failed: {failed}"
        );
        assert_eq!(
            turn.correction,
            Some(the_correction()),
            "the correction still ran"
        );
    }
}

/// `test_session.py:2074` (`answers-within-the-grace` and `slower-than-the-grace`). The
/// corrections model answers a while after `close()` is called. Within the grace (10 s), the
/// note has the correction, and closing does not sit out the rest of the grace; past it, the
/// correction is cancelled and the note has none.
#[tokio::test(start_paused = true)]
async fn close_waits_for_correction_in_flight() {
    for (answers_after, kept) in [(ms(9_999), true), (ms(10_001), false)] {
        let fx = Fixture::new();
        let answer = fx.chat.hold_corrections();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;
        assert_eq!(texts_of_dones(&fx), [REPLY]);
        assert_eq!(fx.socket.corrections(), [], "still waiting on the model");

        let answering = tokio::spawn({
            let answer = answer.clone();
            async move {
                tokio::time::sleep(answers_after).await;
                answer.set();
            }
        });
        let began = Instant::now();
        close(&session).await;
        let took = began.elapsed();
        answering.abort();
        settle().await;

        let [turn] = fx.notebook.turns().try_into().expect("one turn");
        assert_eq!(turn.tutor, REPLY);
        if kept {
            assert_eq!(turn.correction, Some(the_correction()));
            assert_eq!(fx.chat.corrections_cancelled(), 0);
            assert_eq!(took, answers_after, "the grace ends with the correction");
        } else {
            assert_eq!(turn.correction, None);
            assert_eq!(fx.chat.corrections_cancelled(), 1, "nothing left running");
            assert_eq!(took, CLOSE_GRACE);
        }
    }
}

/// `test_session.py:2377`. A correction that never answers holds the close exactly
/// `CLOSE_GRACE_S`.
#[tokio::test(start_paused = true)]
async fn the_close_grace_is_ten_seconds() {
    let fx = Fixture::new();
    let _never = fx.chat.hold_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    let began = Instant::now();
    close(&session).await;

    assert_eq!(began.elapsed(), CLOSE_GRACE);
}

/// `session.py:464-472`: the record takes the correction before it is sent, so one stuck on its
/// way to the client when the conversation closes is still in the note.
#[tokio::test(start_paused = true)]
async fn a_correction_is_recorded_before_it_is_sent() {
    let fx = Fixture::new();
    fx.socket.hold("correction");
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;
    assert!(fx.socket.held().is_set(), "the correction is on its way");

    close(&session).await; // the grace passes with the correction still sending
    fx.socket.release();
    settle().await;

    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!(turn.correction, Some(the_correction()));
    assert_eq!(fx.socket.corrections(), [], "the correction was stopped");
}

/// `test_session.py:2119` (`session.end-then-close` and `two-closes-at-once`). Review Focus 1:
/// `handle(SessionEnd)` closes the session, then the socket's loop calls `close()` again. One
/// note, and the gate is released once.
#[tokio::test(start_paused = true)]
async fn close_twice_saves_once() {
    for together in [false, true] {
        let fx = Fixture::new();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("Hello")).await;
        settle().await;

        if together {
            within("two closes", async {
                tokio::join!(session.close(), session.close());
            })
            .await;
        } else {
            assert!(!handled(&session, session_support::end()).await);
            close(&session).await;
        }

        assert_eq!(fx.notebook.count("save"), 1, "together: {together}");
        assert_eq!(
            fx.notebook.closed(),
            environment_only(),
            "together: {together}"
        );
        assert_eq!(learners(&fx), ["Hello"], "together: {together}");
    }
}

// ---------------------------------------------------------------- the memory (2176-2275)

/// `test_session.py:2176`
#[tokio::test(start_paused = true)]
async fn memory_reaches_the_prompt() {
    let fx = Fixture::new();
    fx.notebook.remember("M");
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    let first = &fx.chat.replies_seen()[0];
    assert_eq!(first[0].role, Role::System);
    assert!(first[0].content.ends_with("\n\nM"));
}

/// `test_session.py:2192`. Read once at the start, the system prompt stays fixed for the whole
/// conversation; the corrections prompt does not change.
#[tokio::test(start_paused = true)]
async fn memory_is_read_once_and_stays_out_of_corrections() {
    let fx = Fixture::new();
    fx.notebook.remember(MEMORY);
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    fx.notebook
        .remember("Something the folder learned meanwhile.");
    handled(&session, text("I like the sea")).await;
    settle().await;

    let replies = fx.chat.replies_seen();
    let corrections = fx.chat.corrections_seen();
    let with_memory: Vec<bool> = replies
        .iter()
        .map(|r| r[0].content.ends_with(&format!("\n\n{MEMORY}")))
        .collect();
    assert_eq!(with_memory, [true, true]);
    assert_eq!(corrections.len(), 2);
    assert!(
        !corrections
            .iter()
            .any(|m| m[0].content.contains("phrasal verbs"))
    );
    assert_eq!(fx.notebook.count("memory"), 1);
}

/// `test_session.py:2213`. The memory is read before `session.ready`, and a folder on a drive that
/// hangs never answers. Past `MEMORY_TIMEOUT_S` the read is given up and the tutor starts
/// without memory, well before the UI gives up waiting for `session.ready` (30 s). The rest of
/// the conversation is unchanged: the provider is held, and the note is saved.
#[tokio::test(start_paused = true)]
async fn a_hung_folder_does_not_hold_up_the_start() {
    let fx = Fixture::new();
    fx.notebook.remember(MEMORY);
    let _never = fx.notebook.hold_memory();
    let (logs, _guard) = capture_logs();
    let session = fx.session();

    let began = Instant::now();
    handled(&session, start()).await;
    let took = began.elapsed();
    handled(&session, text("Hello")).await;
    settle().await;
    close(&session).await;

    assert_eq!(fx.socket.events()[0], ready_on_the_environment());
    assert!(took < Duration::from_secs(30));
    assert_eq!(
        fx.notebook.memory_cancelled(),
        1,
        "given up, not left running"
    );
    let [reply] = fx.chat.replies_seen().try_into().expect("one reply");
    assert!(!reply[0].content.contains("phrasal verbs"));
    let warnings: Vec<String> = logs
        .warnings_from(SESSION_TARGET)
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert_eq!(warnings, [MEMORY_TOO_SLOW]);
    assert_eq!(
        (fx.notebook.opened(), fx.notebook.closed()),
        (environment_only(), environment_only())
    );
    assert_eq!(learners(&fx), ["Hello"]);
}

/// `test_session.py:2250`. A folder that answers late, but within `MEMORY_TIMEOUT_S`, still
/// reaches the prompt.
#[tokio::test(start_paused = true)]
async fn a_slow_folder_within_the_timeout_is_waited_for() {
    let fx = Fixture::new();
    fx.notebook.remember(MEMORY);
    let answer = fx.notebook.hold_memory();
    let answering = tokio::spawn(async move {
        tokio::time::sleep(ms(4_999)).await;
        answer.set();
    });
    let session = fx.session();

    let began = Instant::now();
    handled(&session, start()).await;
    assert_eq!(began.elapsed(), ms(4_999));
    handled(&session, text("Hello")).await;
    settle().await;
    answering.await.expect("answered");

    let [reply] = fx.chat.replies_seen().try_into().expect("one reply");
    assert!(reply[0].content.ends_with(&format!("\n\n{MEMORY}")));
    assert_eq!(fx.notebook.memory_cancelled(), 0);
}

/// `test_session.py:2271`. Well under the UI's 30 s wait for `session.ready`: a folder that never
/// answers holds the start exactly 5 s.
#[tokio::test(start_paused = true)]
async fn the_memory_timeout_is_five_seconds() {
    let fx = Fixture::new();
    let _never = fx.notebook.hold_memory();
    let session = fx.session();

    let began = Instant::now();
    handled(&session, start()).await;

    assert_eq!(began.elapsed(), MEMORY_TIMEOUT);
    assert_eq!(fx.socket.events(), [ready_on_the_environment()]);
}

// ---------------------------------------------------------------- the provider gate (2276-2376)

/// `test_session.py:2276` (`saved`; `save-raises` has no counterpart: the port's save never
/// fails). The note-taker gives way while the conversation is open: the gate opens on start and
/// closes on close, after the note is saved.
#[tokio::test(start_paused = true)]
async fn gate_opened_and_closed_with_conversation_provider() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    assert_eq!(
        (fx.notebook.opened(), fx.notebook.closed()),
        (environment_only(), Vec::new())
    );
    assert_eq!(ENVIRONMENT_PROVIDER_ID, "environment");
    handled(&session, text("Hello")).await;
    settle().await;

    close(&session).await;

    assert_eq!(fx.notebook.opened(), environment_only());
    assert_eq!(fx.notebook.closed(), environment_only());
    let calls = fx.notebook.calls();
    let saved = calls.iter().position(|c| c == "save").expect("saved");
    let closed = calls
        .iter()
        .position(|c| c == "closed:environment")
        .expect("closed");
    assert!(closed > saved, "{calls:?}");
}

/// The same with milestone 2's notebook over a real `ProviderGate`: the conversation's provider
/// is busy from the start to the close, and the record is kept.
#[tokio::test(start_paused = true)]
async fn the_gate_only_notebook_holds_the_provider_while_the_conversation_is_open() {
    let fx = Fixture::new();
    let (notebook, gate) = Fixture::gate_only_notebook();
    let session = ConversationSession::new(fx.deps(
        &fx.socket,
        Arc::clone(&notebook) as Arc<dyn SessionNotebook>,
    ));
    assert!(!gate.busy(ENVIRONMENT_PROVIDER_ID));

    handled(&session, start()).await;
    assert!(gate.busy(ENVIRONMENT_PROVIDER_ID));
    handled(&session, text("Hello")).await;
    settle().await;
    close(&session).await;

    assert!(!gate.busy(ENVIRONMENT_PROVIDER_ID));
    let [record] = notebook.saved().try_into().expect("one record");
    let learners: Vec<&str> = record.turns().iter().map(|t| t.learner.as_str()).collect();
    assert_eq!(learners, ["Hello"]);
}

/// `test_session.py:2298` (`corrections-on-their-own-provider` and `both-on-one-provider`).
/// Corrections run alongside every reply, so the note-taker must not take their provider either
/// while a conversation is open. Each provider is opened once and closed once.
#[tokio::test(start_paused = true)]
async fn the_gate_holds_the_conversations_and_the_corrections_providers() {
    for (corrections_on, held) in [("grader", vec!["grader", "work"]), ("work", vec!["work"])] {
        let fx = Fixture::new();
        if corrections_on == "grader" {
            fx.failing_corrections();
        } else {
            fx.sonnet_and_haiku();
        }
        let (gate_notebook, gate) = Fixture::gate_only_notebook();
        let beside = ConversationSession::new(fx.deps(
            &session_support::Socket::new(),
            Arc::clone(&gate_notebook) as Arc<dyn SessionNotebook>,
        ));
        let session = fx.session();
        handled(&session, start()).await;
        handled(&beside, start()).await;
        assert!(
            held.iter().all(|provider| gate.busy(provider)),
            "{corrections_on}"
        );
        handled(&session, text("Hello")).await;
        settle().await;

        close(&session).await;
        close(&beside).await;

        let mut opened = fx.notebook.opened();
        opened.sort();
        let mut closed = fx.notebook.closed();
        closed.sort();
        assert_eq!(opened, held, "{corrections_on}");
        assert_eq!(closed, held, "{corrections_on}");
        assert!(
            !held.iter().any(|provider| gate.busy(provider)),
            "{corrections_on}"
        );
    }
}

/// `test_session.py:2332` (`close` and `session.end`).
#[tokio::test(start_paused = true)]
async fn session_without_start_saves_nothing() {
    for ending in ["close", "session.end"] {
        let fx = Fixture::new();
        let session = fx.session();

        if ending == "session.end" {
            assert!(!handled(&session, session_support::end()).await);
        }
        close(&session).await;

        assert_eq!(fx.notebook.calls(), Vec::<String>::new(), "{ending}");
        assert_eq!(fx.socket.events(), [], "{ending}");
    }
}

/// `test_session.py:2345` (`same-settings` and `moved-to-work`). A second `session.start` opens
/// nothing new: one note holds every turn, and the gate the first start opened is the one
/// closed, even if the conversation's provider changed in Settings in between. The second start
/// announces, and replies with, the models as they are now; the history goes on.
#[tokio::test(start_paused = true)]
async fn a_second_start_keeps_the_first_record_and_gate() {
    for settings_moved in [false, true] {
        let fx = Fixture::new();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("Hello")).await;
        settle().await;
        let sonnet = settings_moved.then(|| fx.sonnet_and_haiku().0);
        handled(&session, start()).await;
        handled(&session, text("I like the sea")).await;
        settle().await;

        close(&session).await;

        let case = format!("settings moved: {settings_moved}");
        assert_eq!(fx.notebook.opened(), environment_only(), "{case}");
        assert_eq!(fx.notebook.closed(), environment_only(), "{case}");
        assert_eq!(fx.notebook.count("memory"), 1, "{case}");
        let record = fx.notebook.record();
        assert_eq!(record.started(), session_support::started(), "{case}");
        assert_eq!(
            record.conversation_model,
            format!("{ENV_PROVIDER} · {ENV_MODEL}"),
            "{case}"
        );
        let turns: Vec<(String, String)> = record
            .turns()
            .iter()
            .map(|t| (t.turn_id.clone(), t.learner.clone()))
            .collect();
        assert_eq!(
            turns,
            [
                ("t1".to_owned(), "Hello".to_owned()),
                ("t2".to_owned(), "I like the sea".to_owned()),
            ],
            "{case}"
        );
        let readies: Vec<ServerEvent> = fx
            .socket
            .events()
            .into_iter()
            .filter(|e| matches!(e, ServerEvent::SessionReady(_)))
            .collect();
        let second = match &sonnet {
            Some(sonnet) => {
                assert_eq!(
                    sonnet.replies_seen()[0][1..],
                    [user("Hello"), assistant(REPLY), user("I like the sea")],
                    "{case}"
                );
                ready(CefrLevel::B1, "Anthropic at work", "sonnet")
            }
            None => ready_on_the_environment(),
        };
        assert_eq!(readies, [ready_on_the_environment(), second], "{case}");
    }
}

// ---------------------------------------------------------------- late failures

/// Review Focus 2's quiet end: a correction whose send fails because the socket went away has
/// no one to tell. Nothing is logged above DEBUG, and the session still closes.
#[tokio::test(start_paused = true)]
async fn background_failures_after_the_socket_left_are_logged_at_debug() {
    let fx = Fixture::new();
    let answer = fx.chat.hold_corrections();
    let (logs, _guard) = capture_logs();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;

    fx.socket.set_gone(true);
    answer.set();
    settle().await;

    assert_eq!(
        session_support::corrections(&fx.socket.refused()).len(),
        1,
        "the correction was tried: {:?}",
        fx.socket.refused()
    );
    assert_eq!(logs.warnings(), [], "logged above DEBUG");
    assert!(
        logs.lines()
            .iter()
            .any(|line| line.level == "DEBUG" && line.target.starts_with("vt_api::realtime")),
        "{:?}",
        logs.lines()
    );
    close(&session).await;
    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!(turn.correction, Some(the_correction()));
}

// ---------------------------------------------------------------- races, against Python's golden

/// `tests/golden/session_turns.json`.
#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    #[serde(default)]
    send_yields: bool,
    #[serde(default)]
    hold: bool,
    #[serde(default)]
    memory: String,
    #[serde(default)]
    chat: ChatConfig,
    steps: Vec<Value>,
    events: Vec<Value>,
    prompts: Vec<Prompt>,
    turns: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct ChatConfig {
    reply: Option<Vec<String>>,
    fail_after: Option<usize>,
}

#[derive(Deserialize)]
struct Prompt {
    correction: bool,
    messages: Vec<(String, String)>,
}

/// The recorder's `FAILURE`.
const FAILURE: &str = "The connection dropped.";

/// What the comparison keeps of a list of events: the session's start, each turn's reply events
/// and its corrections, each in order, and the errors in order. Latencies depend on the clock,
/// so only whether a first token or first audio was measured is kept.
fn streams(events: &[Value]) -> BTreeMap<String, Vec<Value>> {
    let mut streams: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for event in events {
        let mut event = event.clone();
        let kind = event["type"].as_str().expect("a type").to_owned();
        let turn = event
            .get("turn_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let key = match kind.as_str() {
            "error" => "errors".to_owned(),
            "session.ready" => "ready".to_owned(),
            "correction" => format!("{turn} correction"),
            _ => format!("{turn} reply"),
        };
        let fields = event.as_object_mut().expect("an object");
        if kind == "correction" {
            fields.remove("latency_ms");
        }
        if kind == "turn.metrics" {
            let measured = |value: Option<&Value>| value.is_some_and(|v| !v.is_null());
            let first_token = measured(fields.get("first_token_ms"));
            let first_audio = measured(fields.get("first_audio_ms"));
            fields.remove("reply_ms");
            fields.insert("first_token_ms".to_owned(), json!(first_token));
            fields.insert("first_audio_ms".to_owned(), json!(first_audio));
        }
        streams.entry(key).or_default().push(event);
    }
    streams
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

/// The prompts of one kind, in order, as `[role, content]`.
fn prompts_of(
    prompts: &[(bool, Vec<(String, String)>)],
    correction: bool,
) -> Vec<Vec<(String, String)>> {
    prompts
        .iter()
        .filter(|(is_correction, _)| *is_correction == correction)
        .map(|(_, messages)| messages.clone())
        .collect()
}

fn turn_json(turn: &Turn) -> Value {
    json!({
        "turn_id": turn.turn_id,
        "source": turn.source,
        "learner": turn.learner,
        "tutor": turn.tutor,
        "interrupted": turn.interrupted,
        "correction": turn.correction.as_ref().map(|c| json!({
            "corrected": c.corrected,
            "items": c.items,
        })),
    })
}

/// The prompts Python sent, as `(correction, [role, content])`, each correction prompt with the
/// grounding rules (2026-12-18).
fn recorded_prompts(scenario: &Scenario) -> Vec<(bool, Vec<(String, String)>)> {
    scenario
        .prompts
        .iter()
        .map(|p| {
            let messages = p
                .messages
                .iter()
                .map(|(role, content)| match (p.correction, role.as_str()) {
                    (true, "system") => (
                        role.clone(),
                        grounding_support::with_grounding_rules(content),
                    ),
                    _ => (role.clone(), content.clone()),
                })
                .collect();
            (p.correction, messages)
        })
        .collect()
}

async fn replay(scenario: &Scenario) {
    let name = &scenario.name;
    let fx = Fixture::new();
    fx.socket.set_yields(scenario.send_yields);
    fx.notebook.remember(&scenario.memory);
    if let Some(reply) = &scenario.chat.reply {
        let chunks: Vec<&str> = reply.iter().map(String::as_str).collect();
        fx.chat.set_reply(&chunks);
    }
    if let Some(after) = scenario.chat.fail_after {
        fx.chat.fail_reply_after(
            after,
            provider_error(ProviderErrorReason::Connection, FAILURE),
        );
    }
    let hold: Option<Signal> = scenario.hold.then(|| fx.chat.hold());
    let session = fx.session();
    for step in &scenario.steps {
        let step = step.as_array().expect("a step");
        match step[0].as_str().expect("a step's name") {
            "start" => {
                let event = match step[1].as_str() {
                    Some(topic) => start_on(topic),
                    None => start(),
                };
                assert!(handled(&session, event).await, "{name}");
            }
            "text" => {
                let said = step[1].as_str().expect("a text");
                assert!(handled(&session, text(said)).await, "{name}");
            }
            "together" => {
                let [first, second] = [0, 1].map(|n| step[1][n].as_str().expect("a text"));
                let (first, second) = together(&session, first, second).await;
                assert!(
                    first.expect("handled") && second.expect("handled"),
                    "{name}"
                );
            }
            "interrupt" => {
                assert!(
                    handled(&session, session_support::interrupt()).await,
                    "{name}"
                );
            }
            "release" => hold.as_ref().expect("a hold").set(),
            "settle" => settle().await,
            other => panic!("{name}: an unknown step {other:?}"),
        }
    }
    settle().await;
    close(&session).await;

    let sent: Vec<Value> = fx
        .socket
        .events()
        .iter()
        .map(|event| serde_json::to_value(event).expect("JSON"))
        .collect();
    let mut events = scenario.events.clone();
    grounding_support::ground_corrections(&mut events);
    assert_eq!(streams(&sent), streams(&events), "{name}: the events");
    let asked: Vec<(bool, Vec<(String, String)>)> = fx
        .chat
        .seen()
        .iter()
        .map(|messages| {
            (
                session_support::is_correction_prompt(messages),
                messages
                    .iter()
                    .map(|m| (role_name(m.role).to_owned(), m.content.clone()))
                    .collect(),
            )
        })
        .collect();
    let expected = recorded_prompts(scenario);
    for correction in [false, true] {
        assert_eq!(
            prompts_of(&asked, correction),
            prompts_of(&expected, correction),
            "{name}: the {} prompts",
            if correction { "correction" } else { "reply" }
        );
    }
    let turns: Vec<Value> = fx.notebook.turns().iter().map(turn_json).collect();
    let mut recorded = scenario.turns.clone();
    grounding_support::ground_recorded_turns(&mut recorded);
    assert_eq!(turns, recorded, "{name}: the record");
}

/// Turns that race each other, replies that fail or are cut, and the history's length, as the
/// Python session handled them (see the module's documentation).
#[tokio::test(start_paused = true)]
async fn turns_go_as_python_recorded_them() {
    let golden: Golden =
        serde_json::from_str(GOLDEN).expect("tests/golden/session_turns.json matches its recorder");
    assert_eq!(golden.scenarios.len(), 12);
    for scenario in &golden.scenarios {
        replay(scenario).await;
    }
}

/// Two turns land together: the first one's reply is stopped before it began, and sends nothing
/// at all, not even an interrupted `assistant.text.done`. Its correction still runs.
#[tokio::test(start_paused = true)]
async fn a_reply_stopped_before_it_began_sends_nothing() {
    for yields in [false, true] {
        let fx = Fixture::new();
        fx.socket.set_yields(yields);
        let session = fx.session();
        handled(&session, start()).await;

        let (first, second) = together(&session, "First", "Second").await;
        assert!(first.expect("handled") && second.expect("handled"));
        settle().await;

        let transcripts: Vec<String> = fx
            .socket
            .transcripts()
            .into_iter()
            .map(|t| t.turn_id)
            .collect();
        assert_eq!(transcripts, ["t1", "t2"], "yields: {yields}");
        let replied: Vec<String> = fx
            .socket
            .events()
            .iter()
            .filter_map(|e| match e {
                ServerEvent::AssistantTextDelta(d) => Some(d.turn_id.clone()),
                ServerEvent::AssistantTextDone(d) => Some(d.turn_id.clone()),
                ServerEvent::TurnMetrics(m) => Some(m.turn_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(replied, ["t2", "t2", "t2", "t2"], "yields: {yields}");
        assert_eq!(
            fx.socket.dones(),
            [done("t2", REPLY, false)],
            "yields: {yields}"
        );
        assert_eq!(
            corrected_turns(&fx.socket.corrections()),
            ["t1", "t2"],
            "yields: {yields}"
        );
        assert_eq!(
            fx.chat.replies_seen()[..],
            [reply_messages(
                &[user("First"), user("Second")],
                &learner_environment(),
                None,
                ""
            )],
            "yields: {yields}"
        );
        assert_eq!(fx.chat.most_replies_open(), 1, "yields: {yields}");
        close(&session).await;
        let tutors: Vec<(String, bool)> = fx
            .notebook
            .turns()
            .into_iter()
            .map(|t| (t.tutor, t.interrupted))
            .collect();
        assert_eq!(
            tutors,
            [(String::new(), false), (REPLY.to_owned(), false)],
            "yields: {yields}"
        );
    }
}

// ---------------------------------------------------------------- stops and races, audited

/// One event, in a few words, for comparing what the reply side of a conversation sent.
fn brief(event: &ServerEvent) -> String {
    match event {
        ServerEvent::SessionReady(ready) => format!("ready {} {}", ready.provider, ready.model),
        ServerEvent::TranscriptFinal(t) => format!("transcript {} {}", t.turn_id, t.text),
        ServerEvent::AssistantTextDelta(d) => format!("delta {} {}", d.turn_id, d.text),
        ServerEvent::AssistantTextDone(d) if d.interrupted => {
            format!("done {} {} (interrupted)", d.turn_id, d.text)
        }
        ServerEvent::AssistantTextDone(d) => format!("done {} {}", d.turn_id, d.text),
        ServerEvent::TurnMetrics(m) => format!("metrics {}", m.turn_id),
        ServerEvent::ErrorEvent(e) => format!("error {}", e.code),
        ServerEvent::Correction(c) => format!("correction {}", c.turn_id),
        other => other.tag().to_owned(),
    }
}

/// What was sent, corrections and `session.ready` aside, in a few words each.
fn turn_events(fx: &Fixture) -> Vec<String> {
    fx.socket
        .events()
        .iter()
        .filter(|e| !matches!(e, ServerEvent::Correction(_) | ServerEvent::SessionReady(_)))
        .map(brief)
        .collect()
}

/// The turns of the one note saved: id, learner, tutor and whether it was cut.
fn noted(fx: &Fixture) -> Vec<(String, String, String, bool)> {
    fx.notebook
        .turns()
        .into_iter()
        .map(|t| (t.turn_id, t.learner, t.tutor, t.interrupted))
        .collect()
}

fn note(
    turn_id: &str,
    learner: &str,
    tutor: &str,
    interrupted: bool,
) -> (String, String, String, bool) {
    (
        turn_id.to_owned(),
        learner.to_owned(),
        tutor.to_owned(),
        interrupted,
    )
}

/// The second turn's events, after a stop by barge-in: a whole reply.
fn a_whole_second_turn() -> Vec<String> {
    vec![
        "transcript t2 Again".to_owned(),
        "delta t2 Nice".to_owned(),
        "delta t2 ! What did you do?".to_owned(),
        format!("done t2 {REPLY}"),
        "metrics t2".to_owned(),
    ]
}

/// Holds the send of the reply's next event of type `tag`, stops the reply while it is on its
/// way (by `input.interrupt`, or by the next message), then lets the socket go. Returns the
/// fixture once the conversation is closed.
async fn stopped_while_sending(tag: &'static str, barge_in: bool, reply_fails: bool) -> Fixture {
    let fx = Fixture::new();
    if reply_fails {
        fx.chat
            .set_reply_error(Some(provider_error(ProviderErrorReason::Auth, "nope")));
    }
    let session = fx.session();
    handled(&session, start()).await;
    fx.socket.hold(tag);
    handled(&session, text("Hello")).await;
    within("the held send", fx.socket.held().wait()).await;

    if barge_in {
        handled(&session, text("Again")).await;
    } else {
        handled(&session, session_support::interrupt()).await;
    }
    fx.socket.release();
    settle().await;
    close(&session).await;
    fx
}

/// session.py:402-419: a reply stopped while one of its chunks is on its way. The chunk was
/// already part of the reply: the interrupted `assistant.text.done` carries it, and the history
/// and the note keep it, although its delta never went out.
#[tokio::test(start_paused = true)]
async fn a_reply_stopped_while_a_chunk_is_sending_keeps_that_chunk() {
    for barge_in in [false, true] {
        let fx = stopped_while_sending("assistant.text.delta", barge_in, false).await;

        let mut expected = vec![
            "transcript t1 Hello".to_owned(),
            "done t1 Nice (interrupted)".to_owned(),
        ];
        let mut turns = vec![note("t1", "Hello", "Nice", true)];
        if barge_in {
            expected.extend(a_whole_second_turn());
            turns.push(note("t2", "Again", REPLY, false));
            assert_eq!(
                fx.chat.replies_seen()[1][1..],
                [user("Hello"), assistant("Nice"), user("Again")]
            );
        }
        assert_eq!(turn_events(&fx), expected, "barge-in: {barge_in}");
        assert_eq!(noted(&fx), turns, "barge-in: {barge_in}");
    }
}

/// session.py:410-412: a reply stopped while its `llm_failed` is on its way. The stop lands in
/// Python's `except ProviderError` handler, which its `except CancelledError` does not cover:
/// nothing more is sent, no interrupted `assistant.text.done`, and nothing is kept.
#[tokio::test(start_paused = true)]
async fn a_reply_stopped_while_its_failure_is_reported_says_nothing_more() {
    for barge_in in [false, true] {
        let fx = stopped_while_sending("error", barge_in, true).await;

        let mut expected = vec!["transcript t1 Hello".to_owned()];
        let mut turns = vec![note("t1", "Hello", "", false)];
        if barge_in {
            expected.extend([
                "transcript t2 Again".to_owned(),
                "error llm_failed".to_owned(),
            ]);
            turns.push(note("t2", "Again", "", false));
            assert_eq!(
                fx.chat.replies_seen()[1][1..],
                [user("Hello"), user("Again")]
            );
        }
        assert_eq!(turn_events(&fx), expected, "barge-in: {barge_in}");
        assert_eq!(noted(&fx), turns, "barge-in: {barge_in}");
    }
}

/// session.py:425-427: a reply stopped while its (whole) `assistant.text.done` is on its way.
/// The reply was already kept, whole and not interrupted; that frame and the metrics never go
/// out, and no interrupted end follows.
#[tokio::test(start_paused = true)]
async fn a_reply_stopped_while_its_end_is_sending_is_kept_whole() {
    for barge_in in [false, true] {
        let fx = stopped_while_sending("assistant.text.done", barge_in, false).await;

        let mut expected = vec![
            "transcript t1 Hello".to_owned(),
            "delta t1 Nice".to_owned(),
            "delta t1 ! What did you do?".to_owned(),
        ];
        let mut turns = vec![note("t1", "Hello", REPLY, false)];
        if barge_in {
            expected.extend(a_whole_second_turn());
            turns.push(note("t2", "Again", REPLY, false));
            assert_eq!(
                fx.chat.replies_seen()[1][1..],
                [user("Hello"), assistant(REPLY), user("Again")]
            );
        }
        assert_eq!(turn_events(&fx), expected, "barge-in: {barge_in}");
        assert_eq!(noted(&fx), turns, "barge-in: {barge_in}");
    }
}

/// session.py:429-436: a reply stopped while its `turn.metrics` is on its way: the metrics never
/// go out, and nothing else is sent for it.
#[tokio::test(start_paused = true)]
async fn a_reply_stopped_while_its_metrics_are_sending_sends_nothing_more() {
    for barge_in in [false, true] {
        let fx = stopped_while_sending("turn.metrics", barge_in, false).await;

        let mut expected = vec![
            "transcript t1 Hello".to_owned(),
            "delta t1 Nice".to_owned(),
            "delta t1 ! What did you do?".to_owned(),
            format!("done t1 {REPLY}"),
        ];
        let mut turns = vec![note("t1", "Hello", REPLY, false)];
        if barge_in {
            expected.extend(a_whole_second_turn());
            turns.push(note("t2", "Again", REPLY, false));
        }
        assert_eq!(turn_events(&fx), expected, "barge-in: {barge_in}");
        assert_eq!(noted(&fx), turns, "barge-in: {barge_in}");
    }
}

/// The events of one turn, in a few words, in order.
fn events_of(fx: &Fixture, turn_id: &str) -> Vec<String> {
    let mark = format!(" {turn_id} ");
    turn_events(fx)
        .into_iter()
        .filter(|e| e.contains(&mark) || e.ends_with(&format!(" {turn_id}")))
        .collect()
}

/// session.py:331-340: a spoken turn's `transcript.final` is on its way while a typed one is
/// answered. When it lands it swaps the typed turn's reply out (stopped, not awaited), and its
/// own reply starts before that one has kept its partial text: it reads the history without it.
#[tokio::test(start_paused = true)]
async fn a_turn_announced_late_swaps_out_a_reply_that_has_started() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    fx.socket.hold("transcript.final");
    let first = tokio::spawn({
        let session = Arc::clone(&session);
        async move {
            session
                .learner_said("First".to_owned(), InputSource::Voice, Some(100), false)
                .await
        }
    });
    within("t1's transcript on its way", fx.socket.held().wait()).await;
    handled(&session, text("Second")).await;
    settle().await; // t2's reply said "Nice", and waits

    fx.socket.release();
    within("t1's announcement", first)
        .await
        .expect("the turn's task")
        .expect("announced");
    settle().await;
    hold.set();
    settle().await;
    handled(&session, text("Third")).await;
    settle().await;
    close(&session).await;

    assert_eq!(
        events_of(&fx, "t2"),
        [
            "transcript t2 Second",
            "delta t2 Nice",
            "done t2 Nice (interrupted)"
        ]
    );
    assert_eq!(
        events_of(&fx, "t1"),
        [
            "transcript t1 First".to_owned(),
            "delta t1 Nice".to_owned(),
            "delta t1 ! What did you do?".to_owned(),
            format!("done t1 {REPLY}"),
            "metrics t1".to_owned(),
        ]
    );
    let histories: Vec<Vec<ChatMessage>> = fx
        .chat
        .replies_seen()
        .into_iter()
        .map(|prompt| prompt[1..].to_vec())
        .collect();
    assert_eq!(
        histories,
        [
            vec![user("First"), user("Second")],
            vec![user("First"), user("Second")],
            vec![
                user("First"),
                user("Second"),
                assistant("Nice"),
                assistant(REPLY),
                user("Third"),
            ],
        ]
    );
    assert_eq!(
        noted(&fx),
        [
            note("t1", "First", REPLY, false),
            note("t2", "Second", "Nice", true),
            note("t3", "Third", REPLY, false),
        ]
    );
}

/// session.py:167-216: a `session.start` while a reply runs leaves that reply on the models it
/// started with; the next turn is answered on the models (and topic) the new start read.
#[tokio::test(start_paused = true)]
async fn a_session_start_while_a_reply_runs_leaves_it_on_its_models() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let (sonnet, _) = fx.sonnet_and_haiku();
    handled(&session, start_on("work")).await;
    settle().await;
    hold.set();
    settle().await;
    handled(&session, text("Again")).await;
    settle().await;
    close(&session).await;

    assert_eq!(
        fx.socket.dones(),
        [
            done("t1", REPLY, false),
            done("t2", "Sonnet replies.", false)
        ]
    );
    assert_eq!(
        sonnet.replies_seen(),
        [reply_messages(
            &[user("Hello"), assistant(REPLY), user("Again")],
            &learner_environment(),
            Some("work"),
            ""
        )]
    );
    assert_eq!(
        noted(&fx),
        [
            note("t1", "Hello", REPLY, false),
            note("t2", "Again", "Sonnet replies.", false),
        ]
    );
}

/// session.py:335-343: Python reads the session's start again once the turn's
/// `transcript.final` is out, so a turn announced while the session restarts is answered, and
/// corrected, on the models the new start read.
#[tokio::test(start_paused = true)]
async fn a_turn_announced_across_a_restart_is_answered_on_the_new_models() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    fx.socket.hold("transcript.final");
    let said = tokio::spawn({
        let session = Arc::clone(&session);
        async move {
            session
                .learner_said("Hello".to_owned(), InputSource::Voice, Some(100), false)
                .await
        }
    });
    within("the transcript on its way", fx.socket.held().wait()).await;
    let (sonnet, haiku) = fx.sonnet_and_haiku();
    handled(&session, start()).await;
    fx.socket.release();
    within("the announcement", said)
        .await
        .expect("the turn's task")
        .expect("announced");
    settle().await;
    close(&session).await;

    assert_eq!(fx.socket.dones(), [done("t1", "Sonnet replies.", false)]);
    assert_eq!(sonnet.kinds_seen(), [false]);
    assert_eq!(haiku.kinds_seen(), [true]);
    assert_eq!(fx.chat.seen(), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(noted(&fx), [note("t1", "Hello", "Sonnet replies.", false)]);
}

/// session.py:325-329: the turn is in the history and the note before its `transcript.final`
/// goes out. When that send fails (the socket is gone), `handle` fails with `Closed`, and the
/// turn stays in the note with no reply; no model is asked.
#[tokio::test(start_paused = true)]
async fn a_turn_whose_announcement_fails_is_kept_without_a_reply() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    fx.socket.set_gone(true);

    let said = handle(&session, text("Hello")).await;
    settle().await;

    assert!(matches!(said, Err(SessionError::Closed(_))), "{said:?}");
    assert_eq!(fx.chat.seen(), Vec::<Vec<ChatMessage>>::new());
    close(&session).await;
    assert_eq!(noted(&fx), [note("t1", "Hello", "", false)]);
}

/// session.py:331-332: the conversation closes while a typed turn's `transcript.final` is on
/// its way. The turn reached the conversation (it is in the note), its frame still goes out,
/// but nothing starts for it: no reply, no correction.
#[tokio::test(start_paused = true)]
async fn close_while_a_turn_is_announced_starts_nothing_for_it() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let asked = fx.chat.seen().len();
    fx.socket.hold("transcript.final");
    let again = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.handle(text("Again")).await }
    });
    within("t2's transcript on its way", fx.socket.held().wait()).await;

    close(&session).await;
    fx.socket.release();
    let again = within("t2's handling", again)
        .await
        .expect("the turn's task");
    settle().await;

    assert!(matches!(again, Ok(true)), "{again:?}");
    assert_eq!(
        fx.chat.seen().len(),
        asked,
        "a model was asked after the close"
    );
    assert_eq!(events_of(&fx, "t2"), ["transcript t2 Again"]);
    assert_eq!(
        noted(&fx),
        [
            note("t1", "Hello", REPLY, false),
            note("t2", "Again", "", false)
        ]
    );
}
