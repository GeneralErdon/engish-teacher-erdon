//! `realtime::session::notes_written`, which the api's exit awaits (`server.rs`) before its
//! runtime shuts down: it must not return while a conversation's note is still being written.
//!
//! A close saves the note on a task of the runtime and awaits it. When the shutdown deadline
//! drops that close during the await, the save goes on, and only `notes_written` stands
//! between it and the runtime's shutdown, which would drop it half-written (milestone 3's notes
//! take time to write). Python's `asyncio.run` ran the shielded save to its end.
//!
//! This binary holds this one test: `notes_written` watches every note being written in the
//! process, so another test's save running at the same moment could make it wait by chance.

mod session_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use session_support::{Fixture, handled, settle, start, text, within};
use tokio::time::Instant;
use vt_api::realtime::session::notes_written;

/// How long the learning folder takes to write the note.
const SAVE_TAKES: Duration = Duration::from_secs(2);

/// What the exit gives the notes being written.
const NOTES_GRACE: Duration = Duration::from_secs(5);

/// A close is dropped (the shutdown deadline) while it awaits its note's save, which takes 2 s.
/// `notes_written` returns only once that save has finished, within its 5 s, and the note is
/// saved exactly once.
#[tokio::test(start_paused = true)]
async fn a_note_whose_save_outlives_its_dropped_close_is_waited_for() {
    let fx = Fixture::new();
    let written = fx.notebook.hold_saves();
    let session = fx.session();
    handled(&session, start()).await;
    handled(&session, text("Hello")).await;
    settle().await;
    let closing = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.close().await }
    });
    settle().await;
    assert_eq!(
        fx.notebook.calls().last().map(String::as_str),
        Some("save"),
        "the close awaits its note's save"
    );
    let writing = tokio::spawn(async move {
        tokio::time::sleep(SAVE_TAKES).await;
        written.set();
    });

    closing.abort();
    let dropped = within("the dropped close", closing).await;
    assert!(
        dropped
            .as_ref()
            .is_err_and(tokio::task::JoinError::is_cancelled),
        "the close was not dropped: {dropped:?}"
    );
    let began = Instant::now();
    notes_written(NOTES_GRACE).await;
    let waited = began.elapsed();

    assert_eq!(
        fx.notebook.written.get(),
        1,
        "notes_written returned after {waited:?}, before the note was written"
    );
    assert!(
        waited >= SAVE_TAKES && waited < NOTES_GRACE,
        "waited {waited:?}"
    );
    within("the folder's write", writing)
        .await
        .expect("the write's task");
    settle().await;
    assert_eq!(fx.notebook.count("save"), 1, "the note was saved twice");
    let [record] = fx.notebook.saved().try_into().expect("one note");
    let learners: Vec<&str> = record.turns().iter().map(|t| t.learner.as_str()).collect();
    assert_eq!(learners, ["Hello"]);
}
