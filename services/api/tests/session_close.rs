//! Closing a conversation (`ConversationSession::close`), as the Python api's
//! `realtime/session.py` closed it: the reply and any transcription stopped, the corrections in
//! flight given `CLOSE_GRACE` (10 s), then the note saved and the provider gate released, once.
//!
//! The tests translate `tests/unit/test_session.py:2380-2878` (the 16 tests from 2440 to 2851)
//! and `test_no_reply_after_close` (2140), keep their names and cite each one's line; a
//! parametrized case runs its parameters in one test. The fakes are `session_support`'s; where
//! Python built a session over its `FakeSocket` (`on_socket`), these use the fixture's
//! [`Socket`], which can be gone or hold a frame.
//!
//! A close has two phases. The first (stop the reply and await it, abort the transcriptions,
//! wait up to the grace for the corrections) may be cut short: Python's `close()` could be
//! cancelled at any of its awaits (uvicorn's graceful timeout, a second Ctrl+C), and Rust's can
//! be dropped. The second always runs: every task stopped, the note saved, the gate released.
//! Rulings where Rust differs from Python, or Python did not test:
//! - Python's `finally` awaited the shielded save before re-raising the cancellation. A dropped
//!   Rust future cannot await: its guard spawns the save and releases the gate at once. So after
//!   a close is cancelled, the gate is released at once, and the note is written once the
//!   runtime gets to it (these tests let it run before looking); on that path the gate is
//!   released before the save runs. On the normal path the close awaits the save, then releases
//!   the gate, as Python did.
//! - Once a close is cancelled, nothing at all is sent. Python's speaker still sent the voice's
//!   interrupted `assistant.audio.done` when its socket freed up
//!   (`a_close_cancelled_while_the_voice_is_cut_sends_nothing_more`): the speaker's task was
//!   not one of those `close()` cancelled.
//! - A close that runs while `session.start` is still under way must leave nothing open once
//!   the start ends. Python could not get there (the socket loop awaited `handle(start)` before
//!   its `finally` closed the session); there, a start that read its memory after the close
//!   held the provider for good and announced `session.ready` to a closed conversation.
//! - Review Focus 2 (the client goes away mid-turn) and the close cancelled again are checked
//!   as whole scenarios, beyond Python's single cases.
//! - The note of a cancelled close is written even where the runtime cannot run it: a close
//!   dropped outside any runtime, or dropped as its runtime shuts down. Python's
//!   `asyncio.run` ran the shielded save to its end while it cancelled the loop's tasks. These
//!   tests wait for that save wherever it runs (`until`, `eventually`).
//! - When the voice's own last report (its end, or `tts_failed`) is cut, Python said nothing
//!   more; the Rust session ends the voice once, interrupted (`session_audio`'s ruling).

mod session_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use session_support::{
    CORRECTED, Fixture, REPLY, Socket, close, handle, handled, item, provider_error, say, settle,
    start, start_speaking, text, within,
};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vt_api::domain::llm::{ChatMessage, ProviderErrorReason, Role};
use vt_api::domain::notebook::session::NoteCorrection;
use vt_api::domain::speech::SpeechError;
use vt_api::ports::notebook::SessionNotebook;
use vt_api::realtime::session::{ConversationSession, SessionError};
use vt_contracts::llm::ENVIRONMENT_PROVIDER_ID;
use vt_contracts::ws::{AssistantAudioDone, InputSource, PROTOCOL_VERSION, ServerEvent};

/// What `FakeStt` hears.
const STT_TEXT: &str = "I have went to the beach";

const fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn environment_only() -> Vec<String> {
    vec![ENVIRONMENT_PROVIDER_ID.to_owned()]
}

fn the_correction() -> NoteCorrection {
    NoteCorrection {
        corrected: CORRECTED.to_owned(),
        items: vec![item()],
    }
}

/// A speech server restarting (Python's `ProviderError("unavailable", ...)`).
fn restarting() -> SpeechError {
    SpeechError::Provider(provider_error(
        ProviderErrorReason::Unavailable,
        "The speech server is restarting.",
    ))
}

/// `session.close()` on its own task, as Python's `asyncio.create_task(session.close())`.
fn closing(session: &Arc<ConversationSession>) -> JoinHandle<()> {
    let session = Arc::clone(session);
    tokio::spawn(async move { session.close().await })
}

/// Cancels a close under way (Python's `closing.cancel()`) and returns once its future is gone.
async fn cancel(closing: JoinHandle<()>) {
    closing.abort();
    let ended = within("the cancelled close's end", closing).await;
    assert!(
        ended
            .as_ref()
            .is_err_and(tokio::task::JoinError::is_cancelled),
        "the close was not cancelled: it had ended ({ended:?})"
    );
}

/// Lets the runtime run, then waits on the real clock until `done` holds. The guard of a
/// cancelled close starts the note's save detached: on a task of the runtime, or on a thread of
/// its own where no runtime can run it.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..300 {
        settle().await;
        if done() {
            settle().await;
            return;
        }
        std::thread::sleep(ms(10));
    }
    panic!("{what} did not happen within 3 s");
}

/// The one note's turns: id, source, learner, tutor and whether the reply was cut.
fn noted(fx: &Fixture) -> Vec<(String, InputSource, String, String, bool)> {
    fx.notebook
        .turns()
        .into_iter()
        .map(|t| (t.turn_id, t.source, t.learner, t.tutor, t.interrupted))
        .collect()
}

fn note(
    turn_id: &str,
    source: InputSource,
    learner: &str,
    tutor: &str,
    interrupted: bool,
) -> (String, InputSource, String, String, bool) {
    (
        turn_id.to_owned(),
        source,
        learner.to_owned(),
        tutor.to_owned(),
        interrupted,
    )
}

fn learners(fx: &Fixture) -> Vec<String> {
    fx.notebook
        .turns()
        .into_iter()
        .map(|turn| turn.learner)
        .collect()
}

// ---------------------------------------------------------------- a turn under way (2140)

/// `test_session.py:2140`. Review Focus 2: a spoken turn is still being transcribed when the
/// socket closes, and the transcription would finish during the grace. No reply or correction
/// starts, nothing is sent, nothing panics, and the note does not hold the turn: it never
/// reached the conversation. The transcription is dropped, never awaited.
#[tokio::test(start_paused = true)]
async fn no_reply_after_close() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let heard = fx.stt.hold();
    say(&session).await;
    settle().await; // the transcription waits on the server
    let (sent, asked) = (fx.socket.sent(), fx.chat.seen().len());

    let began = Instant::now();
    let close_task = closing(&session);
    settle().await;
    heard.set(); // transcribed during the grace
    within("the close", close_task)
        .await
        .expect("the close ends");
    let took = began.elapsed();
    settle().await;

    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(fx.chat.seen().len(), asked);
    assert_eq!(learners(&fx), ["Hello"]);
    assert_eq!(fx.notebook.closed(), environment_only());
    assert!(
        took < ms(5_000),
        "the grace did not end with the transcription: {took:?}"
    );
    assert_eq!(fx.stt.answered.get(), 0, "the transcription was awaited");
}

// ------------------------------------------------------------- a close cut short (2440-2495)

/// `test_session.py:2440`. Anti-goal: a conversation that ended is lost. The close is cancelled
/// while it waits for a correction. The note is still saved with what the conversation has, the
/// provider is released, the correction stops, and the cancellation still goes through; a
/// later close (the socket loop's) changes nothing.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_during_the_grace_still_saves_the_note() {
    let fx = Fixture::new();
    let answer = fx.chat.hold_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;
    let close_task = closing(&session);
    settle().await;
    assert_eq!(
        fx.notebook.count("save"),
        0,
        "the close is waiting for the correction"
    );

    cancel(close_task).await;

    assert_eq!(
        fx.notebook.closed(),
        environment_only(),
        "the provider is held"
    );
    until("the note's write", || fx.notebook.written.get() >= 1).await;
    assert_eq!(fx.notebook.count("save"), 1, "the conversation was lost");
    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!(
        (turn.learner.as_str(), turn.tutor.as_str(), turn.correction),
        ("I have went to the beach", REPLY, None)
    );
    assert_eq!(
        fx.chat.corrections_cancelled(),
        1,
        "something is left running"
    );
    answer.set();
    settle().await;
    assert_eq!(
        fx.socket.corrections(),
        [],
        "the stopped correction was sent"
    );

    close(&session).await; // the socket loop's own close, when it still runs
    settle().await;
    assert_eq!(fx.notebook.count("save"), 1);
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// `test_session.py:2474`. The same cancellation while the note is being written (a slow
/// folder, or another conversation saving first): the write finishes on its own, once, and the
/// provider is released.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_while_saving_still_writes_the_note() {
    let fx = Fixture::new();
    let written = fx.notebook.hold_saves();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let close_task = closing(&session);
    settle().await;
    assert_eq!(
        fx.notebook.calls().last().map(String::as_str),
        Some("save"),
        "writing"
    );

    cancel(close_task).await;
    written.set();
    until("the note's write", || fx.notebook.written.get() >= 1).await;

    assert_eq!(
        fx.notebook.written.get(),
        1,
        "the note's write was cancelled half-way"
    );
    assert_eq!(fx.notebook.count("save"), 1, "the note was written twice");
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// On the normal path the close writes the note, then releases the provider, and returns once
/// both are done (Python awaited its shielded save).
#[tokio::test(start_paused = true)]
async fn a_close_returns_once_its_note_is_written() {
    let fx = Fixture::new();
    let written = fx.notebook.hold_saves();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;

    let close_task = closing(&session);
    settle().await;
    assert!(
        !close_task.is_finished(),
        "the close did not wait for its note"
    );
    assert_eq!(
        fx.notebook.closed(),
        Vec::<String>::new(),
        "released before the save"
    );
    written.set();
    within("the close", close_task)
        .await
        .expect("the close ends");

    assert_eq!(fx.notebook.written.get(), 1);
    assert_eq!(
        fx.notebook.calls(),
        ["memory", "opened:environment", "save", "closed:environment"]
    );
}

// ------------------------------------------------------------- turns meeting the close (2497-2627)

/// `test_session.py:2497`. Review Focus 2, one step later: the transcription has finished and
/// the turn's `transcript.final` is on its way when the conversation closes. The transcription
/// is stopped there, so that frame never goes out; no reply or correction starts, and the note
/// holds the turn as it reached the conversation.
#[tokio::test(start_paused = true)]
async fn a_turn_already_starting_when_the_session_closes_gets_no_reply() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    fx.socket.hold("transcript.final");
    say(&session).await;
    within("t2's transcript on its way", fx.socket.held().wait()).await;
    let asked = fx.chat.seen().len();

    let close_task = closing(&session);
    settle().await;
    let sent = fx.socket.sent();
    fx.socket.release();
    within("the close", close_task)
        .await
        .expect("the close ends");
    settle().await;

    assert_eq!(
        fx.chat.seen().len(),
        asked,
        "the model was asked for a reply or a correction"
    );
    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(
        noted(&fx),
        [
            note("t1", InputSource::Text, "Hello", REPLY, false),
            note("t2", InputSource::Voice, STT_TEXT, "", false),
        ]
    );
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// `test_session.py:2532` (`nothing` and `an-error`). Review Focus 2's other endings: a
/// transcription that hears nothing, or fails, while the conversation closes (a correction still
/// running) has no one to tell. It was stopped before the grace began, so its answer is never
/// awaited.
#[tokio::test(start_paused = true)]
async fn a_transcription_ending_in_the_grace_sends_nothing() {
    for fails in [false, true] {
        let fx = Fixture::new();
        let answer = fx.chat.hold_corrections();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;
        let heard = fx.stt.hold();
        if fails {
            fx.stt.set_error(Some(restarting()));
        } else {
            fx.stt.set_text("");
        }
        say(&session).await;
        settle().await;
        let sent = fx.socket.sent();

        let close_task = closing(&session);
        settle().await;
        heard.set(); // during the grace
        settle().await;
        answer.set();
        within("the close", close_task)
            .await
            .expect("the close ends");

        assert_eq!(
            session_support::errors(&fx.socket.events_from(sent)),
            [],
            "fails: {fails}"
        );
        assert_eq!(fx.socket.refused(), [], "fails: {fails}");
        assert_eq!(
            fx.stt.answered.get(),
            0,
            "fails: {fails}: the transcription was not stopped before the grace"
        );
    }
}

/// `test_session.py:2568`. The grace is for corrections. A transcription still running when the
/// conversation closes is dropped whatever it hears, so waiting for it would only delay the
/// note, the provider's release and a shutdown.
#[tokio::test(start_paused = true)]
async fn close_does_not_wait_for_a_transcription_it_would_drop() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let heard = fx.stt.hold(); // the speech server does not answer
    say(&session).await;
    settle().await;
    let sent = fx.socket.sent();

    let began = Instant::now();
    close(&session).await;
    let took = began.elapsed();
    heard.set();
    settle().await;

    assert!(
        took < ms(500),
        "the close waited for the transcription: {took:?}"
    );
    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(learners(&fx), ["Hello"]);
}

/// `test_session.py:2600`. The learner closed the window: the correction still running is
/// recorded although sending it fails, and closing does not fail.
#[tokio::test(start_paused = true)]
async fn a_correction_landing_in_the_grace_is_kept_when_the_socket_is_gone() {
    let fx = Fixture::new();
    let answer = fx.chat.hold_corrections();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("I have went to the beach")).await;
    settle().await;
    fx.socket.set_gone(true);

    let close_task = closing(&session);
    settle().await;
    answer.set();
    within("the close", close_task)
        .await
        .expect("the close ends");

    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!(turn.correction, Some(the_correction()));
    assert_eq!(fx.socket.corrections(), []);
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// `test_session.py:2628`. The learner closes the window while the tutor answers, and the
/// reply's next frame fails to send before `close()` runs. What the tutor wrote so far, the
/// chunk that failed included, is in the note, marked as interrupted.
#[tokio::test(start_paused = true)]
async fn a_reply_cut_by_the_socket_going_away_keeps_what_was_written() {
    let fx = Fixture::new();
    let hold = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await; // "Nice" was sent; the rest is still being written
    fx.socket.set_gone(true);
    hold.set();
    settle().await;

    close(&session).await;

    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert!(
        turn.tutor.starts_with("Nice"),
        "the tutor's last reply was lost"
    );
    assert_eq!((turn.tutor.as_str(), turn.interrupted), (REPLY, true));
}

// ------------------------------------------------------------- the gate and the note (2650-2718)

/// `test_session.py:2650`. `session.ready` fails to send: the start fails out of `handle`, the
/// socket loop's close follows, and the provider opened for the conversation is released (its
/// empty note is saved, as Python saved it).
#[tokio::test(start_paused = true)]
async fn the_gate_is_released_when_the_socket_dies_as_the_session_starts() {
    let fx = Fixture::new();
    let session = fx.session();
    fx.socket.set_gone(true);

    let started = handle(&session, start()).await;
    close(&session).await;

    assert!(
        matches!(started, Err(SessionError::Closed(_))),
        "{started:?}"
    );
    assert_eq!(
        (fx.notebook.opened(), fx.notebook.closed()),
        (environment_only(), environment_only())
    );
    assert_eq!(
        fx.notebook.calls(),
        ["memory", "opened:environment", "save", "closed:environment"]
    );
}

/// `test_session.py:2664`
#[tokio::test(start_paused = true)]
async fn a_conversation_with_no_turns_releases_the_gate() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;

    close(&session).await;

    assert_eq!(
        (fx.notebook.opened(), fx.notebook.closed()),
        (environment_only(), environment_only())
    );
    assert!(
        fx.notebook
            .saved()
            .iter()
            .all(|record| record.turns().is_empty())
    );
}

/// `test_session.py:2675`. A spoken turn still being transcribed when the learner types: the
/// typed one is t1 and the spoken one t2, and the note follows that order, as the history and
/// the turn ids do.
#[tokio::test(start_paused = true)]
async fn turns_are_recorded_in_the_order_they_reach_the_conversation() {
    let fx = Fixture::new();
    let heard = fx.stt.hold();
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    settle().await;
    handled(&session, text("I like the sea")).await;
    settle().await;
    heard.set();
    settle().await;

    close(&session).await;

    assert_eq!(
        noted(&fx),
        [
            note("t1", InputSource::Text, "I like the sea", REPLY, false),
            note("t2", InputSource::Voice, STT_TEXT, REPLY, false),
        ]
    );
}

/// `test_session.py:2697`. The reply's text is complete when the learner speaks over its voice:
/// the note and the history hold it once, whole and not interrupted.
#[tokio::test(start_paused = true)]
async fn a_reply_whose_voice_is_cut_is_recorded_once_and_whole() {
    let fx = Fixture::new();
    let _voice = fx.tts.hold(); // each reply's voice stalls on its second sentence's second word
    let session = fx.session();
    handled(&session, start_speaking()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    handled(&session, text("Again")).await;
    settle().await;

    close(&session).await;

    assert_eq!(
        noted(&fx),
        [
            note("t1", InputSource::Text, "Hello", REPLY, false),
            note("t2", InputSource::Text, "Again", REPLY, false),
        ]
    );
    let replies = fx.chat.replies_seen();
    let last: Vec<(Role, String)> = replies.last().expect("a reply")[1..]
        .iter()
        .map(|m: &ChatMessage| (m.role, m.content.clone()))
        .collect();
    assert_eq!(
        last,
        [
            (Role::User, "Hello".to_owned()),
            (Role::Assistant, REPLY.to_owned()),
            (Role::User, "Again".to_owned()),
        ]
    );
}

/// `test_session.py:2719`. Two spoken turns whose transcriptions finish together, on a socket
/// that lets other tasks run while it sends. The second turn stops the first one's reply, so
/// when the conversation closes no reply is left running: nothing is sent after `close()`.
#[tokio::test(start_paused = true)]
async fn two_turns_landing_together_leave_no_reply_running_after_close() {
    let fx = Fixture::new();
    let hold = fx.chat.hold(); // replies (and corrections) wait after their first chunk
    let heard = fx.stt.hold();
    fx.socket.set_yields(true);
    let session = fx.session();
    handled(&session, start()).await;
    say(&session).await;
    say(&session).await;
    settle().await;
    heard.set(); // both transcriptions finish together
    settle().await;
    // Which one lands first is the runtime's choice (Python's loop woke them in order).
    let mut turns: Vec<String> = fx
        .socket
        .transcripts()
        .into_iter()
        .map(|t| t.turn_id)
        .collect();
    turns.sort();
    assert_eq!(turns, ["t1", "t2"]);

    close(&session).await;
    let sent = fx.socket.sent();
    hold.set();
    settle().await;

    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(fx.chat.replies_open(), 0, "a reply is still running");
    assert_eq!(fx.notebook.saved().len(), 1);
}

// ---------------------------------------------------------------- closing: audit (2754-2878)

/// `test_session.py:2754` (`a-turn`, `nothing` and `an-error`). Review Focus 2, while the tutor
/// is still answering: the learner speaks over the reply and leaves at once. The transcription
/// comes back while `close()` waits for the reply to stop, so it is not cancelled: whatever it
/// heard is dropped. No frame is sent for it, no reply or correction starts, and the note keeps
/// only the turn that reached the conversation.
#[tokio::test(start_paused = true)]
async fn a_transcription_back_while_close_stops_the_reply_is_dropped() {
    for heard_what in ["a-turn", "nothing", "an-error"] {
        let fx = Fixture::new();
        let _reply = fx.chat.hold(); // the reply stops after "Nice"; its correction waits too
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("Hello")).await;
        settle().await;
        let heard = fx.stt.hold();
        match heard_what {
            "nothing" => fx.stt.set_text(""),
            "an-error" => fx.stt.set_error(Some(restarting())),
            _ => {}
        }
        say(&session).await;
        settle().await; // being transcribed
        let (sent, asked) = (fx.socket.sent(), fx.chat.seen().len());

        heard.set(); // the transcription answers...
        close(&session).await; // ...while close() stops the reply
        settle().await;

        assert_eq!(
            fx.stt.answered.get(),
            1,
            "{heard_what}: the transcription was cancelled, not dropped"
        );
        // The interrupted reply's own end, nothing for the transcription.
        assert_eq!(
            fx.socket.events_from(sent),
            [ServerEvent::AssistantTextDone(session_support::done(
                "t1", "Nice", true
            ))],
            "{heard_what}"
        );
        assert_eq!(fx.chat.seen().len(), asked, "{heard_what}");
        assert_eq!(
            noted(&fx),
            [note("t1", InputSource::Text, "Hello", "Nice", true)],
            "{heard_what}"
        );
        assert_eq!(fx.notebook.closed(), environment_only(), "{heard_what}");
    }
}

/// `test_session.py:2796`. Once closed, the conversation is over: a late message sends
/// nothing, asks no model, and is not added to the note already saved.
#[tokio::test(start_paused = true)]
async fn a_message_after_close_is_ignored() {
    let fx = Fixture::new();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    close(&session).await;
    let (sent, asked) = (fx.socket.sent(), fx.chat.seen().len());

    assert!(handled(&session, text("One more thing")).await);
    within(
        "a late spoken turn",
        session.learner_said(
            "And a spoken one".to_owned(),
            InputSource::Voice,
            Some(100),
            false,
        ),
    )
    .await
    .expect("nothing to send");
    settle().await;

    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(fx.chat.seen().len(), asked);
    let [record] = fx.notebook.saved().try_into().expect("one note");
    let learners: Vec<&str> = record.turns().iter().map(|t| t.learner.as_str()).collect();
    assert_eq!(learners, ["Hello"]);
}

/// `test_session.py:2820`. Review Focus 2, one step later: a spoken turn's `transcript.final`
/// is on its way while the learner types another message, whose reply starts; then they leave.
/// The spoken turn's frame goes out while `close()` stops the typed turn's reply, so the spoken
/// turn reached the conversation (it is in the note), but nothing starts for it.
#[tokio::test(start_paused = true)]
async fn a_turn_announced_while_close_stops_another_reply_gets_none() {
    let fx = Fixture::new();
    let _reply = fx.chat.hold(); // replies stop after "Nice"; corrections wait
    let session = fx.session();
    handled(&session, start()).await;
    fx.socket.hold("transcript.final");
    say(&session).await;
    within("t1's transcript on its way", fx.socket.held().wait()).await;
    handled(&session, text("I like the sea")).await; // t2: its reply starts
    settle().await;
    let asked = fx.chat.seen().len(); // t2's reply and correction

    fx.socket.release(); // t1's frame goes out...
    close(&session).await; // ...while close() stops t2's reply
    settle().await;

    assert_eq!(
        fx.chat.seen().len(),
        asked,
        "t1 got a reply or a correction after close"
    );
    let announced: Vec<String> = fx
        .socket
        .transcripts()
        .into_iter()
        .map(|t| t.turn_id)
        .collect();
    assert_eq!(announced, ["t2", "t1"]);
    let replied: Vec<String> = fx.socket.deltas().into_iter().map(|d| d.turn_id).collect();
    assert!(replied.iter().all(|turn| turn == "t2"), "{replied:?}");
    assert_eq!(
        noted(&fx),
        [
            note("t1", InputSource::Voice, STT_TEXT, "", false),
            note("t2", InputSource::Text, "I like the sea", "Nice", true),
        ]
    );
    assert_eq!(fx.notebook.closed(), environment_only());
}

/// `test_session.py:2851`. At shutdown the close can be cancelled while it waits for the reply
/// to stop, and the reply is stuck sending its last frame (`assistant.text.done`, interrupted)
/// on a congested socket. That reply is stopped too, so nothing is sent once the conversation
/// is over; the note keeps what the tutor wrote, the provider is released, and the cancellation
/// goes through.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_while_the_reply_reports_its_cut_stops_that_reply() {
    let fx = Fixture::new();
    let _reply = fx.chat.hold();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await; // "Nice" was sent; the rest is still being written
    fx.socket.hold("assistant.text.done");
    let close_task = closing(&session);
    within("the reply's last frame stuck", fx.socket.held().wait()).await;

    cancel(close_task).await;
    assert_eq!(fx.notebook.closed(), environment_only());
    fx.socket.release(); // the socket frees up
    until("the note's write", || fx.notebook.written.get() >= 1).await;

    assert_eq!(fx.socket.dones(), [], "the reply sent a frame after close");
    let [turn] = fx.notebook.turns().try_into().expect("one turn");
    assert_eq!((turn.tutor.as_str(), turn.interrupted), ("Nice", true));
    assert_eq!(fx.notebook.count("save"), 1);
}

// ---------------------------------------------------------------- the close cut short, audited

/// A close cancelled while the tutor's voice is cut, and the cut's report is stuck on the
/// socket: the reply's interrupted `assistant.text.done` while the voice is mid-sentence, or
/// the voice's own interrupted `assistant.audio.done` once the text was all written. The reply
/// and its voice are stopped for good: once the close is cancelled, not one more event or audio
/// frame goes out, even when the voice and the socket free up. (Python's speaker still sent its
/// `assistant.audio.done`: see the module's rulings.)
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_while_the_voice_is_cut_sends_nothing_more() {
    for stuck in ["assistant.text.done", "assistant.audio.done"] {
        let fx = Fixture::new();
        let writing = (stuck == "assistant.text.done").then(|| {
            fx.chat.set_reply(&["Nice to meet you! ", "How are you?"]);
            fx.chat.hold() // the reply waits after its first sentence
        });
        let voice = fx.tts.hold(); // each sentence's voice waits after its first word
        let session = fx.session();
        handled(&session, start_speaking()).await;
        handled(&session, text("Hello")).await;
        settle().await;
        let spoken = fx.socket.audio();
        assert_eq!(
            spoken.len(),
            if writing.is_some() { 1 } else { 2 },
            "{stuck}: speaking"
        );

        fx.socket.hold(stuck);
        let close_task = closing(&session);
        within("the cut's report stuck", fx.socket.held().wait()).await;
        cancel(close_task).await;
        let (sent, frames) = (fx.socket.sent(), fx.socket.frames().len());
        voice.set();
        if let Some(writing) = &writing {
            writing.set();
        }
        fx.socket.release();
        until("the note's write", || fx.notebook.written.get() >= 1).await;

        assert_eq!(
            fx.socket.events_from(sent),
            [],
            "{stuck}: an event after the close"
        );
        assert_eq!(
            fx.socket.frames().len(),
            frames,
            "{stuck}: a frame after the close"
        );
        assert_eq!(fx.socket.audio(), spoken, "{stuck}: the voice went on");
        assert_eq!(fx.notebook.closed(), environment_only(), "{stuck}");
        let [turn] = fx.notebook.turns().try_into().expect("one turn");
        let expected = if writing.is_some() {
            ("Nice to meet you! ", true)
        } else {
            (REPLY, false)
        };
        assert_eq!((turn.tutor.as_str(), turn.interrupted), expected, "{stuck}");
    }
}

/// A close cancelled (while the reply reports its cut, during the grace, or during the save)
/// and then called again, at once and later: one note, the provider released once, and the
/// second close returns without waiting for anything.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_and_called_again_saves_once() {
    for cut in ["reply", "grace", "save"] {
        let fx = Fixture::new();
        let _reply = (cut == "reply").then(|| fx.chat.hold());
        let _answer = (cut == "grace").then(|| fx.chat.hold_corrections());
        let written = (cut == "save").then(|| fx.notebook.hold_saves());
        if cut == "reply" {
            fx.socket.hold("assistant.text.done");
        }
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("Hello")).await;
        settle().await;
        let close_task = closing(&session);
        if cut == "reply" {
            within("the reply's last frame stuck", fx.socket.held().wait()).await;
        } else {
            settle().await;
        }

        cancel(close_task).await;
        let began = Instant::now();
        close(&session).await;
        assert_eq!(
            began.elapsed(),
            Duration::ZERO,
            "{cut}: the second close waited"
        );
        if let Some(written) = &written {
            written.set();
        }
        fx.socket.release();
        until("the note's write", || fx.notebook.written.get() >= 1).await;
        close(&session).await;
        settle().await;

        assert_eq!(fx.notebook.count("save"), 1, "{cut}");
        assert_eq!(fx.notebook.written.get(), 1, "{cut}");
        assert_eq!(fx.notebook.closed(), environment_only(), "{cut}");
    }
}

/// Review Focus 2: the client goes away while a reply streams, a transcription runs and a
/// correction is in flight. Nothing fails, no error is sent to the dead socket, the reply and
/// the transcription stop, the correction gets its grace (it answers 4 s in, and is kept), and
/// the note is saved once with the partial reply marked interrupted. The same with the close
/// cancelled 2 s into the grace: the note is saved once without the correction, and the gate
/// is released.
#[tokio::test(start_paused = true)]
async fn the_client_going_away_mid_turn_ends_quietly() {
    for cancelled in [false, true] {
        let fx = Fixture::new();
        let hold = fx.chat.hold(); // the reply stops after "Nice", its correction waits
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;
        let heard = fx.stt.hold();
        fx.stt.set_error(Some(restarting()));
        say(&session).await;
        settle().await; // being transcribed
        fx.socket.set_gone(true);

        let answering = tokio::spawn({
            let hold = hold.clone();
            async move {
                tokio::time::sleep(ms(4_000)).await;
                hold.set();
            }
        });
        let began = Instant::now();
        let close_task = closing(&session);
        if cancelled {
            tokio::time::sleep(ms(2_000)).await;
            cancel(close_task).await;
        } else {
            within("the close", close_task)
                .await
                .expect("the close ends");
        }
        let took = began.elapsed();
        heard.set();
        within("the correction's answer", answering)
            .await
            .expect("answered");
        until("the note's write", || fx.notebook.written.get() >= 1).await;

        let context = format!("cancelled: {cancelled}");
        let refused_errors = session_support::errors(&fx.socket.refused());
        assert_eq!(
            refused_errors,
            [],
            "{context}: an error sent to a dead socket"
        );
        assert_eq!(
            fx.stt.answered.get(),
            0,
            "{context}: the transcription went on"
        );
        assert_eq!(fx.notebook.count("save"), 1, "{context}");
        assert_eq!(fx.notebook.closed(), environment_only(), "{context}");
        let [turn] = fx.notebook.turns().try_into().expect("one turn");
        assert_eq!(
            (turn.tutor.as_str(), turn.interrupted),
            ("Nice", true),
            "{context}"
        );
        if cancelled {
            assert_eq!(took, ms(2_000), "{context}");
            assert_eq!(turn.correction, None, "{context}");
        } else {
            assert_eq!(
                took,
                ms(4_000),
                "{context}: the grace did not end with the correction"
            );
            assert_eq!(turn.correction, Some(the_correction()), "{context}");
        }
    }
}

/// A close that runs while `session.start` is still reading the learning folder's memory: the
/// close has nothing to save yet, and the start, when its read gives up, must not open the
/// provider for a conversation that is over, nor announce it.
#[tokio::test(start_paused = true)]
async fn a_start_still_running_when_the_session_closes_leaves_nothing_open() {
    let fx = Fixture::new();
    let _never = fx.notebook.hold_memory();
    let session = fx.session();
    let starting = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.handle(start()).await }
    });
    settle().await; // the start waits for the memory

    close(&session).await;
    let sent = fx.socket.sent();
    let started = within("the start", starting)
        .await
        .expect("the start's task");
    settle().await;
    close(&session).await;

    let opened = fx.notebook.opened();
    let closed = fx.notebook.closed();
    assert_eq!(
        opened.len(),
        closed.len(),
        "a provider is held: {started:?}"
    );
    assert_eq!(
        fx.socket.events_from(sent),
        [],
        "the closed conversation was announced"
    );
}

/// A close cancelled while it writes the note of a conversation whose `session.start` is still
/// sending `session.ready`: the note is written once, and the provider opened once and released
/// once, whenever the start ends.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_while_the_session_starts_saves_once() {
    let fx = Fixture::new();
    let written = fx.notebook.hold_saves();
    let session = fx.session();
    fx.socket.hold("session.ready");
    let starting = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.handle(start()).await }
    });
    within("session.ready on its way", fx.socket.held().wait()).await;
    let close_task = closing(&session);
    settle().await;

    cancel(close_task).await;
    fx.socket.release();
    let started = within("the start", starting)
        .await
        .expect("the start's task");
    written.set();
    until("the note's write", || fx.notebook.written.get() >= 1).await;
    close(&session).await;
    settle().await;

    assert_eq!(fx.notebook.count("save"), 1, "{started:?}");
    assert_eq!(fx.notebook.written.get(), 1);
    assert_eq!(
        (fx.notebook.opened(), fx.notebook.closed()),
        (environment_only(), environment_only())
    );
}

/// The gate as milestone 2's notebook holds it (`GateOnlyNotebook` over a real `ProviderGate`):
/// after a close cancelled during the grace, the provider is free at once, and one record is
/// kept.
#[tokio::test(start_paused = true)]
async fn a_cancelled_close_frees_the_provider_on_the_real_gate() {
    let fx = Fixture::new();
    let _answer = fx.chat.hold_corrections();
    let (notebook, gate) = Fixture::gate_only_notebook();
    let socket = Socket::new();
    let session = ConversationSession::new(
        fx.deps(&socket, Arc::clone(&notebook) as Arc<dyn SessionNotebook>),
    );
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    assert!(gate.busy(ENVIRONMENT_PROVIDER_ID));

    let close_task = closing(&session);
    settle().await;
    cancel(close_task).await;

    assert!(
        !gate.busy(ENVIRONMENT_PROVIDER_ID),
        "the provider is still held"
    );
    until("the note's save", || !notebook.saved().is_empty()).await;
    assert_eq!(notebook.saved().len(), 1);
}

// ---------------------------------------------------------------- the close cut short, adversarial

/// A close cancelled at its first await, while the reply reports its cut, with a transcription
/// and a correction still running: the guard stops them all (Python's `finally` cancelled every
/// background task), so neither answers nor sends anything once they could.
#[tokio::test(start_paused = true)]
async fn a_close_cancelled_before_its_grace_stops_every_task() {
    let fx = Fixture::new();
    let hold = fx.chat.hold(); // the reply stops after "Nice", its correction waits
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let heard = fx.stt.hold();
    say(&session).await;
    settle().await; // being transcribed
    fx.socket.hold("assistant.text.done");
    let close_task = closing(&session);
    within("the reply's last frame stuck", fx.socket.held().wait()).await;

    cancel(close_task).await;
    let sent = fx.socket.sent();
    hold.set();
    heard.set();
    fx.socket.release();
    until("the note's write", || fx.notebook.written.get() >= 1).await;

    assert_eq!(fx.socket.events_from(sent), []);
    assert_eq!(fx.stt.answered.get(), 0, "the transcription went on");
    assert_eq!(fx.notebook.count("save"), 1);
    assert_eq!(fx.notebook.closed(), environment_only());
    assert_eq!(
        noted(&fx),
        [note("t1", InputSource::Text, "Hello", "Nice", true)]
    );
}

/// Python's `_Speaker._run` sent the voice's own end (`assistant.audio.done`, not
/// interrupted), and a `tts_failed`, outside the `try` whose `except CancelledError` reported a
/// cut: a stop (`input.interrupt`, or the close) landing while either was on its way ended the
/// voice with nothing more said. The Rust session ends the voice once, always (the ruling of
/// `session_audio`'s `no_audio_frame_follows_an_interrupted_reply`): the cut report never goes
/// out, one interrupted `assistant.audio.done` follows, and no `turn.metrics`; the reply, all
/// written, is kept whole.
#[tokio::test(start_paused = true)]
async fn a_voice_whose_last_report_is_cut_ends_once_as_interrupted() {
    for (stuck, voice_fails) in [("assistant.audio.done", false), ("error", true)] {
        for by_close in [false, true] {
            let context = format!("{stuck}, by close: {by_close}");
            let fx = Fixture::new();
            if voice_fails {
                fx.tts.fail(
                    Some(SpeechError::Provider(provider_error(
                        ProviderErrorReason::Connection,
                        "Could not connect to http://localhost:8000/v1.",
                    ))),
                    1,
                );
            }
            let session = fx.session();
            handled(&session, start_speaking()).await;
            fx.socket.hold(stuck);
            handled(&session, text("Hello")).await;
            within(
                "the voice's last report on its way",
                fx.socket.held().wait(),
            )
            .await;
            let (sent, spoken) = (fx.socket.sent(), fx.socket.audio());

            if by_close {
                let close_task = closing(&session);
                settle().await;
                fx.socket.release();
                within("the close", close_task)
                    .await
                    .expect("the close ends");
            } else {
                handled(&session, session_support::interrupt()).await;
                fx.socket.release();
                settle().await;
            }

            assert_eq!(
                fx.socket.events_from(sent),
                [ServerEvent::AssistantAudioDone(AssistantAudioDone {
                    v: PROTOCOL_VERSION,
                    turn_id: "t1".to_owned(),
                    interrupted: true,
                })],
                "{context}"
            );
            assert_eq!(fx.socket.audio(), spoken, "{context}");
            close(&session).await;
            let [turn] = fx.notebook.turns().try_into().expect("one turn");
            assert_eq!(
                (turn.tutor.as_str(), turn.interrupted),
                (REPLY, false),
                "{context}"
            );
        }
    }
}

/// Waits, on the real clock, until `done` holds (for work on a thread of its own).
fn eventually(what: &str, done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        std::thread::sleep(ms(50));
    }
    panic!("{what} did not happen within 5 s");
}

/// A paused runtime of its own, for tests that drop a close outside it.
fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("a runtime")
}

/// A conversation with one turn whose correction never answers, on `runtime`.
fn waiting_for_a_correction(
    runtime: &tokio::runtime::Runtime,
) -> (Fixture, Arc<ConversationSession>, session_support::Signal) {
    runtime.block_on(async {
        let fx = Fixture::new();
        let answer = fx.chat.hold_corrections();
        let session = fx.session();
        handled(&session, start()).await;
        handled(&session, text("I have went to the beach")).await;
        settle().await;
        (fx, session, answer)
    })
}

/// A close dropped where no runtime runs (its future polled into the grace on a runtime, then
/// dropped outside it): there is no runtime to spawn the save on, and the note must still be
/// written, wherever it can be, and the provider released.
#[test]
fn a_close_dropped_where_no_runtime_runs_still_saves_the_note() {
    let runtime = paused_runtime();
    let (fx, session, _answer) = waiting_for_a_correction(&runtime);
    let mut close_future = Box::pin(session.close());
    runtime.block_on(async {
        assert!(
            futures::poll!(close_future.as_mut()).is_pending(),
            "the close waits for the correction"
        );
    });

    drop(close_future);

    assert_eq!(fx.notebook.closed(), environment_only());
    runtime.block_on(settle());
    eventually("the note's save", || fx.notebook.written.get() == 1);
    assert_eq!(fx.notebook.count("save"), 1);
}

/// A close still in its grace when its runtime shuts down (the process exiting): the runtime
/// drops the close with every other task, and spawns nothing more. The note must still be
/// written, and the provider released.
#[test]
fn a_close_dropped_as_its_runtime_shuts_down_still_saves_the_note() {
    let runtime = paused_runtime();
    let (fx, session, _answer) = waiting_for_a_correction(&runtime);
    runtime.block_on(async {
        let _closing = closing(&session);
        settle().await; // the close waits for the correction
        assert_eq!(fx.notebook.count("save"), 0);
    });
    drop(session);

    drop(runtime);

    assert_eq!(fx.notebook.closed(), environment_only());
    eventually("the note's save", || fx.notebook.written.get() == 1);
    assert_eq!(fx.notebook.count("save"), 1);
}

/// A start and a close racing on a multi-threaded runtime, many times over: whichever wins, no
/// provider is left held, and a conversation that opened one is saved once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_racing_a_close_on_threads_leaves_nothing_open() {
    for round in 0..300 {
        let fx = Fixture::new();
        let session = fx.session();
        let starting = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.handle(start()).await }
        });
        let close_task = closing(&session);
        let started = within("the start", starting)
            .await
            .expect("the start's task");
        within("the close", close_task)
            .await
            .expect("the close's task");
        close(&session).await;

        let opened = fx.notebook.opened();
        assert_eq!(opened, fx.notebook.closed(), "round {round}: {started:?}");
        assert_eq!(fx.notebook.count("save"), opened.len(), "round {round}");
        let announced = fx
            .socket
            .events()
            .iter()
            .any(|e| matches!(e, ServerEvent::SessionReady(_)));
        assert_eq!(announced, !opened.is_empty(), "round {round}");
    }
}
