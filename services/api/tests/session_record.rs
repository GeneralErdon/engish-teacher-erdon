//! The conversation's record (`vt_api::domain::notebook::session`) and the notebook as a
//! conversation sees it (`vt_api::ports::notebook::SessionNotebook`), as the Python api's
//! (`services/api/src/vt_api/domain/notebook/session.py`, `services/notebook.py:260-264`).
//!
//! The first tests translate the `SessionRecord` cases of `tests/unit/test_notebook_session.py`
//! and keep their names. Rendering a note and reading it back are milestone 3, so a case that
//! Python checked through `render_session_note` checks the turns it would render instead, and
//! takes a name that says so. The merge rules below were checked against the Python class; they
//! are simple enough to translate by hand, with no golden:
//! - `learner` puts a fresh turn under its id. A repeated id replaces the whole turn (its reply,
//!   whether it was interrupted, its correction) and keeps the turn's place, as a Python `dict`
//!   keeps a key's first position.
//! - `tutor` and `correction` find their turn by id. One for an id not recorded yet is dropped,
//!   and the turn recorded afterwards has neither.
//! - `tutor` overwrites the reply and whether it was interrupted, every time: an empty reply
//!   included.
//! - `correction` with no items changes nothing; one with items replaces the turn's correction.
//!
//! Then milestone 2's stand-in for the notebook (`vt_api::services::session_notebook`). The
//! learning folder arrives in milestone 3, so the stand-in has no memory and writes no note: it
//! keeps every record it is given (an empty one too, where Python's notebook skipped it) for the
//! tests, through `saved()`. It opens and closes the shared provider gate as Python's
//! `NotebookService` did; `conversations_open_and_close_the_gate` translates
//! `tests/unit/test_notebook_service.py`'s test. The gate methods are synchronous, so a drop
//! guard can call them.

mod http_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeZone as _, Timelike as _};
use http_support::settings_in;
use support::capture;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use vt_api::container::build_container;
use vt_api::domain::notebook::session::{NoteCorrection, SessionRecord, Turn};
use vt_api::ports::notebook::SessionNotebook;
use vt_api::services::provider_gate::ProviderGate;
use vt_api::services::session_notebook::GateOnlyNotebook;
use vt_contracts::learner::CefrLevel;
use vt_contracts::llm::ENVIRONMENT_PROVIDER_ID;
use vt_contracts::ws::{CorrectionItem, CorrectionKind, InputSource};

const MODEL: &str = "Anthropic · claude-sonnet-4-5";

/// Where the stand-in logs.
const NOTEBOOK_TARGET: &str = "vt_api::services::session_notebook";

/// Runtime turns given to a waiter, enough for one that is free to finish.
const TURNS: usize = 10;

/// The longest a waiter that should return is given (Python's `asyncio.timeout(1)`).
const RELEASE: Duration = Duration::from_secs(1);

/// Python's `BUENOS_AIRES`.
fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("UTC-3")
}

/// Python's `STARTED`: 2026-12-01 15:30:12 at UTC-3.
fn started() -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 12, 1, 15, 30, 12)
        .single()
        .expect("a time that exists")
}

/// Python's `GOED`.
fn goed() -> CorrectionItem {
    CorrectionItem {
        original: "goed".to_owned(),
        suggestion: "went".to_owned(),
        kind: CorrectionKind::Grammar,
        explanation: "Irregular past: go → went.".to_owned(),
    }
}

/// Python's `A_INTERVIEW`.
fn a_interview() -> CorrectionItem {
    CorrectionItem {
        original: "a interview".to_owned(),
        suggestion: "an interview".to_owned(),
        kind: CorrectionKind::Grammar,
        explanation: "*an* before a vowel sound.".to_owned(),
    }
}

fn new_record(level: CefrLevel) -> SessionRecord {
    SessionRecord::new(started(), level, MODEL.to_owned())
}

/// Python's `_record()`: a text turn with a correction (which arrives after the reply, as
/// corrections run in parallel), a voice turn whose reply was interrupted, and a last turn with
/// no reply.
fn record() -> SessionRecord {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "Yesterday I goed to a interview.", InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    record.correction(
        "t1",
        "Yesterday I went to an interview.",
        &[goed(), a_interview()],
    );
    record.learner(
        "t2",
        "It go very well, they ask me about",
        InputSource::Voice,
    );
    record.tutor("t2", "Tell me more about", true);
    record.learner("t3", "Sorry, I have to go", InputSource::Text);
    record
}

/// Python's `Turn(turn_id=..., source=..., learner=...)`: no reply, no correction.
fn turn(turn_id: &str, source: InputSource, learner: &str) -> Turn {
    Turn {
        turn_id: turn_id.to_owned(),
        source,
        learner: learner.to_owned(),
        tutor: String::new(),
        interrupted: false,
        correction: None,
    }
}

/// `turn` with the tutor's reply.
fn replied(turn: Turn, tutor: &str, interrupted: bool) -> Turn {
    Turn {
        tutor: tutor.to_owned(),
        interrupted,
        ..turn
    }
}

/// `turn` with a correction.
fn corrected(turn: Turn, corrected: &str, items: &[CorrectionItem]) -> Turn {
    Turn {
        correction: Some(NoteCorrection {
            corrected: corrected.to_owned(),
            items: items.to_vec(),
        }),
        ..turn
    }
}

fn gate() -> Arc<ProviderGate> {
    Arc::new(ProviderGate::new())
}

async fn settle() {
    for _ in 0..TURNS {
        tokio::task::yield_now().await;
    }
}

/// The note-taker: `asyncio.create_task(gate.wait_free(provider_id))`.
fn note_taker(gate: &Arc<ProviderGate>, provider_id: &'static str) -> JoinHandle<()> {
    let gate = Arc::clone(gate);
    tokio::spawn(async move { gate.wait_free(provider_id).await })
}

// ---------------------------------------------------------------- the record

#[test]
fn record_keeps_turns_in_order_with_their_correction() {
    let record = record();

    assert_eq!(record.started(), started());
    assert_eq!(
        record.turns(),
        [
            Turn {
                turn_id: "t1".to_owned(),
                source: InputSource::Text,
                learner: "Yesterday I goed to a interview.".to_owned(),
                tutor: "That sounds exciting! How did it go?".to_owned(),
                interrupted: false,
                correction: Some(NoteCorrection {
                    corrected: "Yesterday I went to an interview.".to_owned(),
                    items: vec![goed(), a_interview()],
                }),
            },
            Turn {
                turn_id: "t2".to_owned(),
                source: InputSource::Voice,
                learner: "It go very well, they ask me about".to_owned(),
                tutor: "Tell me more about".to_owned(),
                interrupted: true,
                correction: None,
            },
            turn("t3", InputSource::Text, "Sorry, I have to go"),
        ]
    );
}

#[test]
fn a_new_record_has_no_turns() {
    let record = new_record(CefrLevel::A2);

    assert!(record.turns().is_empty(), "{:?}", record.turns());
}

/// Python's `test_render_keeps_model_and_learner_text_out_of_the_yaml`, before rendering: the
/// level, the model and what was said are kept as they came, for the note to escape.
#[test]
fn the_record_keeps_the_level_the_model_and_the_text_as_they_came() {
    let mut record = SessionRecord::new(
        started(),
        CefrLevel::B2,
        "evil: true\n---\ntype: guide".to_owned(),
    );
    record.learner("t1", "---\ntype: guide\n---", InputSource::Text);
    record.tutor("t1", "  Spaces and a newline stay.\n", false);

    assert_eq!(record.level, CefrLevel::B2);
    assert_eq!(record.conversation_model, "evil: true\n---\ntype: guide");
    assert_eq!(
        record.turns(),
        [replied(
            turn("t1", InputSource::Text, "---\ntype: guide\n---"),
            "  Spaces and a newline stay.\n",
            false
        )]
    );
}

/// Python's `test_render_drops_microseconds_from_both_times`, before rendering: the record keeps
/// the start as given (the note drops the microseconds), and its offset, which the note writes.
#[test]
fn the_record_keeps_its_start_to_the_microsecond_with_its_offset() {
    let with_micros = started()
        .with_nanosecond(345_678_000)
        .expect("a valid nanosecond");

    let record = SessionRecord::new(with_micros, CefrLevel::B1, MODEL.to_owned());

    assert_eq!(record.started(), with_micros);
    assert_eq!(
        record.started().to_rfc3339(),
        "2026-12-01T15:30:12.345678-03:00"
    );
}

/// Python's `test_render_without_a_reply_or_correction_has_only_the_learner_line`.
#[test]
fn a_turn_without_a_reply_or_correction_has_only_the_learners_text() {
    let mut record = new_record(CefrLevel::C1);
    record.learner("t1", "Hello", InputSource::Voice);

    assert_eq!(record.turns(), [turn("t1", InputSource::Voice, "Hello")]);
}

#[test]
fn replies_and_corrections_for_an_unknown_turn_are_dropped() {
    let mut record = record();
    let before = record.clone();

    record.tutor("t9", "A reply to nothing", false);
    record.correction("t9", "A correction of nothing", &[goed()]);

    let ids: Vec<&str> = record
        .turns()
        .iter()
        .map(|turn| turn.turn_id.as_str())
        .collect();
    assert_eq!(ids, ["t1", "t2", "t3"]);
    assert_eq!(record, before);
}

/// Python's `test_a_correction_that_arrives_before_the_reply_renders_before_it`: the turn has
/// both, whichever came first.
#[test]
fn a_correction_that_arrives_before_the_reply_is_kept_with_it() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "I goed home.", InputSource::Text);
    record.correction("t1", "I went home.", &[goed()]);
    record.tutor("t1", "Nice!", false);

    assert_eq!(
        record.turns(),
        [corrected(
            replied(
                turn("t1", InputSource::Text, "I goed home."),
                "Nice!",
                false
            ),
            "I went home.",
            &[goed()]
        )]
    );
}

/// Python's `test_a_correction_with_nothing_to_fix_has_no_quote_block`. `vt_contracts::ws`'s
/// `Correction`: "`corrected == text` and no items: nothing to fix", and the session sends one
/// for every correct message. The turn keeps no correction.
#[test]
fn a_correction_with_nothing_to_fix_leaves_no_correction() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "I went home.", InputSource::Text);
    record.tutor("t1", "Nice!", false);
    record.correction("t1", "I went home.", &[]);

    assert_eq!(
        record.turns(),
        [replied(
            turn("t1", InputSource::Text, "I went home."),
            "Nice!",
            false
        )]
    );
}

/// Python's `test_an_interrupted_reply_with_no_text_has_no_tutor_line`: the note leaves the line
/// out, but the record keeps the empty reply and that it was interrupted.
#[test]
fn an_interrupted_reply_with_no_text_is_kept_as_interrupted() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "Hello", InputSource::Voice);
    record.tutor("t1", "", true);

    assert_eq!(
        record.turns(),
        [replied(turn("t1", InputSource::Voice, "Hello"), "", true)]
    );
}

#[test]
fn a_correction_with_no_items_is_not_kept() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "I went home.", InputSource::Text);

    record.correction("t1", "I went home.", &[]);

    assert!(
        record.turns()[0].correction.is_none(),
        "{:?}",
        record.turns()[0]
    );
}

#[test]
fn an_empty_correction_does_not_erase_a_real_one() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "I goed home.", InputSource::Text);
    record.correction("t1", "I went home.", &[goed()]);

    record.correction("t1", "I goed home.", &[]);

    assert_eq!(
        record.turns()[0].correction,
        Some(NoteCorrection {
            corrected: "I went home.".to_owned(),
            items: vec![goed()],
        })
    );
}

// ---------------------------------------------------------------- audit: the merge rules

/// Python's `self._turns[turn_id] = Turn(...)`: the turn is new, its place is the first one.
#[test]
fn a_repeated_turn_id_replaces_the_turn_in_its_place() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "First words", InputSource::Text);
    record.tutor("t1", "A reply", true);
    record.correction("t1", "First word", &[goed()]);
    record.learner("t2", "Second", InputSource::Voice);

    record.learner("t1", "Said again", InputSource::Voice);

    assert_eq!(
        record.turns(),
        [
            turn("t1", InputSource::Voice, "Said again"),
            turn("t2", InputSource::Voice, "Second"),
        ]
    );
}

/// Nothing waits for its turn: a reply or a correction that comes before the learner's words is
/// lost, and the turn recorded afterwards has neither.
#[test]
fn a_reply_or_correction_before_its_turn_is_dropped() {
    let mut record = new_record(CefrLevel::B1);

    record.tutor("t1", "Too early", false);
    record.correction("t1", "Too early.", &[goed()]);
    record.learner("t1", "I goed home.", InputSource::Text);

    assert_eq!(
        record.turns(),
        [turn("t1", InputSource::Text, "I goed home.")]
    );
}

/// Replies and corrections land in any order (corrections run in parallel, a reply is cut by the
/// next turn): each goes to its own turn, and no turn moves.
#[test]
fn replies_and_corrections_in_any_order_never_move_a_turn() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "One", InputSource::Text);
    record.learner("t2", "Two", InputSource::Voice);
    record.learner("t3", "Three", InputSource::Text);

    record.tutor("t3", "Reply three", false);
    record.correction("t2", "Two.", &[goed()]);
    record.tutor("t1", "Reply one, cut", true);
    record.correction("t3", "Three.", &[a_interview()]);
    record.tutor("t2", "Reply two", false);
    record.correction("t1", "One.", &[goed(), a_interview()]);

    assert_eq!(
        record.turns(),
        [
            corrected(
                replied(turn("t1", InputSource::Text, "One"), "Reply one, cut", true),
                "One.",
                &[goed(), a_interview()]
            ),
            corrected(
                replied(turn("t2", InputSource::Voice, "Two"), "Reply two", false),
                "Two.",
                &[goed()]
            ),
            corrected(
                replied(turn("t3", InputSource::Text, "Three"), "Reply three", false),
                "Three.",
                &[a_interview()]
            ),
        ]
    );
}

/// `turn.tutor = text; turn.interrupted = interrupted`, each time: the last reply is the one kept,
/// an empty one included.
#[test]
fn a_second_reply_overwrites_the_first_and_whether_it_was_interrupted() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "Hello", InputSource::Text);
    record.tutor("t1", "Hel", true);

    record.tutor("t1", "Hello! How are you?", false);

    assert_eq!(
        record.turns(),
        [replied(
            turn("t1", InputSource::Text, "Hello"),
            "Hello! How are you?",
            false
        )]
    );

    record.tutor("t1", "", true);

    assert_eq!(
        record.turns(),
        [replied(turn("t1", InputSource::Text, "Hello"), "", true)]
    );
}

/// A correction with items replaces the one before; its items are kept as given, in order,
/// repeats included.
#[test]
fn a_second_correction_replaces_the_first() {
    let mut record = new_record(CefrLevel::B1);
    record.learner("t1", "I goed to a interview.", InputSource::Text);
    record.correction("t1", "I went to a interview.", &[goed()]);

    record.correction(
        "t1",
        "I went to an interview.",
        &[a_interview(), goed(), a_interview()],
    );

    assert_eq!(
        record.turns()[0].correction,
        Some(NoteCorrection {
            corrected: "I went to an interview.".to_owned(),
            items: vec![a_interview(), goed(), a_interview()],
        })
    );
}

// ---------------------------------------------------------------- milestone 2's notebook

#[tokio::test]
async fn memory_is_empty() {
    let notebook = GateOnlyNotebook::new(gate());

    assert_eq!(notebook.memory().await, "");
}

#[tokio::test]
async fn save_session_keeps_each_record_in_order() {
    let gate = gate();
    let notebook = GateOnlyNotebook::new(Arc::clone(&gate));
    notebook.conversation_opened(ENVIRONMENT_PROVIDER_ID);
    let first = record();
    let mut second = SessionRecord::new(
        started(),
        CefrLevel::A2,
        "Anthropic at work · sonnet".to_owned(),
    );
    second.learner("t1", "Hello", InputSource::Voice);

    notebook.save_session(first.clone()).await;
    notebook.save_session(second.clone()).await;

    assert_eq!(notebook.saved(), [first.clone(), second.clone()]);
    assert_eq!(notebook.saved(), [first, second], "reading them keeps them");
    assert!(
        gate.busy(ENVIRONMENT_PROVIDER_ID),
        "saving leaves the gate to the conversation's close"
    );
}

/// Python's notebook skipped a conversation with no turns. The stand-in keeps every record, so a
/// test sees each call: a session that started and closed with nothing said saved once
/// (`test_session.py:2672`).
#[tokio::test]
async fn a_record_with_no_turns_is_kept_too() {
    let notebook = GateOnlyNotebook::new(gate());
    let empty = new_record(CefrLevel::B1);

    notebook.save_session(empty.clone()).await;

    assert_eq!(notebook.saved(), [empty]);
}

/// The stand-in's one line, at DEBUG (Task 13's process test looks for it), without the
/// conversation's words.
#[tokio::test]
async fn save_session_logs_at_debug_that_the_learning_folder_arrives_in_milestone_3() {
    let notebook = GateOnlyNotebook::new(gate());

    let ((), logs) = capture(notebook.save_session(record())).await;

    let lines = logs.lines();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let line = &lines[0];
    assert_eq!(
        (line.level.as_str(), line.target.as_str()),
        ("DEBUG", NOTEBOOK_TARGET)
    );
    let text = line.text.to_lowercase();
    assert!(
        text.contains("learning folder") && text.contains("milestone 3"),
        "{}",
        line.text
    );
    for said in ["goed", "interview", "Tell me more", "Sorry"] {
        assert!(!line.text.contains(said), "{}", line.text);
    }
}

/// `test_notebook_service.py`'s test. A plain test, with no runtime: the gate methods are
/// synchronous, and their effect is there as soon as they return.
#[test]
fn conversations_open_and_close_the_gate() {
    let gate = gate();
    let notebook = GateOnlyNotebook::new(Arc::clone(&gate));

    notebook.conversation_opened("environment");

    assert!(gate.busy("environment"));
    assert!(!gate.busy("p1"));

    notebook.conversation_closed("environment");

    assert!(!gate.busy("environment"));
}

/// `test_ws_api.py`'s
/// `test_two_conversations_on_one_provider_keep_the_note_taker_off_it_until_both_close`, through
/// the notebook alone (the sockets are Task 13): the note-taker waits until the second
/// conversation ends, not the first.
#[tokio::test]
async fn two_conversations_hold_the_gate_until_both_end() {
    let gate = gate();
    let notebook = GateOnlyNotebook::new(Arc::clone(&gate));
    notebook.conversation_opened(ENVIRONMENT_PROVIDER_ID);
    notebook.conversation_opened(ENVIRONMENT_PROVIDER_ID);
    let waiting = note_taker(&gate, ENVIRONMENT_PROVIDER_ID);
    settle().await;

    notebook.conversation_closed(ENVIRONMENT_PROVIDER_ID);
    settle().await;

    assert!(gate.busy(ENVIRONMENT_PROVIDER_ID));
    assert!(
        !waiting.is_finished(),
        "the note-taker waits for the second conversation"
    );

    notebook.conversation_closed(ENVIRONMENT_PROVIDER_ID);

    tokio::time::timeout(RELEASE, waiting)
        .await
        .unwrap_or_else(|_| panic!("the note-taker goes on within {RELEASE:?}"))
        .expect("the note-taker ends normally");
    assert!(!gate.busy(ENVIRONMENT_PROVIDER_ID));
}

/// The notebook counts nothing of its own: a close with nothing open, or one too many, leaves the
/// gate owing nothing, and the next conversation holds it again.
#[test]
fn closes_without_opens_never_leave_a_debt() {
    let gate = gate();
    let notebook = GateOnlyNotebook::new(Arc::clone(&gate));

    notebook.conversation_closed("p1");
    assert!(!gate.busy("p1"));

    notebook.conversation_opened("p1");
    assert!(gate.busy("p1"));
    notebook.conversation_closed("p1");
    notebook.conversation_closed("p1");
    assert!(!gate.busy("p1"));

    notebook.conversation_opened("p1");
    assert!(gate.busy("p1"));
}

/// The port is object-safe and shared: the container holds an `Arc<dyn SessionNotebook>`, and
/// conversations on many threads read the memory, save, and open and close the gate through it
/// (a closing session saves from a detached task).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_notebook_is_shared_between_conversations_as_a_trait_object() {
    fn shared<T: ?Sized + Send + Sync + 'static>() {}
    shared::<dyn SessionNotebook>();

    let gate = gate();
    let stand_in = Arc::new(GateOnlyNotebook::new(Arc::clone(&gate)));
    let notebook: Arc<dyn SessionNotebook> = stand_in.clone();
    let conversations: Vec<JoinHandle<String>> = (0..16)
        .map(|n| {
            let notebook = Arc::clone(&notebook);
            tokio::spawn(async move {
                let provider = format!("p{}", n % 4);
                notebook.conversation_opened(&provider);
                let memory = notebook.memory().await;
                let mut record =
                    SessionRecord::new(started(), CefrLevel::B1, format!("model {n:02}"));
                record.learner("t1", &format!("Conversation {n}"), InputSource::Text);
                notebook.save_session(record).await;
                notebook.conversation_closed(&provider);
                memory
            })
        })
        .collect();
    for conversation in conversations {
        assert_eq!(conversation.await.expect("a conversation"), "");
    }

    let mut models: Vec<String> = stand_in
        .saved()
        .into_iter()
        .map(|record| record.conversation_model)
        .collect();
    models.sort();
    let expected: Vec<String> = (0..16).map(|n| format!("model {n:02}")).collect();
    assert_eq!(models, expected);
    for n in 0..4 {
        assert!(!gate.busy(&format!("p{n}")), "p{n}");
    }
}

/// The production wiring (`build_container`): the notebook opens and closes the container's own
/// gate, the one milestone 3's note-taker waits on, and has no memory yet.
#[tokio::test]
async fn the_containers_notebook_opens_and_closes_the_containers_gate() {
    let folder = TempDir::new().expect("a temporary folder");
    let (container, _resources) = build_container(&settings_in(folder.path()))
        .await
        .expect("the container");

    assert_eq!(container.notebook.memory().await, "");

    container
        .notebook
        .conversation_opened(ENVIRONMENT_PROVIDER_ID);

    assert!(container.gate.busy(ENVIRONMENT_PROVIDER_ID));

    container
        .notebook
        .conversation_closed(ENVIRONMENT_PROVIDER_ID);

    assert!(!container.gate.busy(ENVIRONMENT_PROVIDER_ID));
}
