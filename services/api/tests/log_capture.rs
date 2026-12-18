//! The tests' log capture (`support::capture`) against `tracing`'s callsite cache.
//!
//! `tracing` asks once, when a callsite is first reached, whether any subscriber wants it, and
//! caches the answer. While a single dispatcher has been made in the process, `tracing-core`
//! (0.1.36, `Rebuilder::JustOne`) asks only the default of the thread that reached the callsite.
//! A test with no subscriber, on another thread, then caches `never`, and a capture running at
//! that moment misses every event from that callsite. This is how
//! `session_record::save_session_logs_at_debug_that_the_learning_folder_arrives_in_milestone_3`
//! failed in a full run, while another test saved a record at the same time.
//!
//! This binary holds one test, so that order is certain rather than a race: the capture's
//! dispatcher is the only one made, and a thread with no subscriber reaches the callsite first.

mod support;

use support::capture;

/// One callsite, reached from both threads.
fn emit(text: &str) {
    tracing::debug!(target: "vt_api_tests::probe", "{text}");
}

#[tokio::test]
async fn an_event_first_reached_where_nothing_listens_is_still_captured() {
    let ((), logs) = capture(async {
        std::thread::spawn(|| emit("from a thread with no subscriber"))
            .join()
            .expect("the other thread");
        emit("captured");
    })
    .await;

    let texts: Vec<String> = logs.lines().into_iter().map(|line| line.text).collect();
    assert_eq!(texts, ["captured"]);
}
