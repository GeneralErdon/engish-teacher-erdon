//! The provider gate (spec: "The pipeline", "It gives way to conversations"), as the Python api's
//! (`services/api/src/vt_api/services/provider_gate.py`).
//!
//! While a conversation is open on a provider, the note-taking worker starts no model call on that
//! provider: `wait_free` blocks until the last conversation on it closes. Calls on other providers
//! go ahead at once. Sessions tell the gate when they open and close, and a close that comes twice
//! (`session.end`, then the socket's `finally`) never leaves a provider owing a conversation.
//!
//! The first tests translate `tests/unit/test_provider_gate.py` and keep its names, on a
//! current-thread runtime as asyncio's single loop: a waiter is a spawned task, `done()` is
//! `is_finished()`, `cancel()` is `abort()`. The rest are new: the gate shared across threads,
//! where a close can race a waiter that is about to wait.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use vt_api::services::provider_gate::ProviderGate;

/// Runtime turns given to a waiter, enough for one that is free to finish.
const TURNS: usize = 10;

/// The longest a waiter that should return is given (Python's `asyncio.timeout(1)`).
const RELEASE: Duration = Duration::from_secs(1);

async fn settle() {
    for _ in 0..TURNS {
        tokio::task::yield_now().await;
    }
}

fn gate() -> Arc<ProviderGate> {
    Arc::new(ProviderGate::new())
}

/// `asyncio.create_task(gate.wait_free(provider_id))`.
fn waiter(gate: &Arc<ProviderGate>, provider_id: &str) -> JoinHandle<()> {
    let gate = Arc::clone(gate);
    let provider_id = provider_id.to_owned();
    tokio::spawn(async move { gate.wait_free(&provider_id).await })
}

fn waiters(gate: &Arc<ProviderGate>, provider_id: &str, count: usize) -> Vec<JoinHandle<()>> {
    (0..count).map(|_| waiter(gate, provider_id)).collect()
}

/// `async with asyncio.timeout(1): await gate.wait_free(provider_id)`.
async fn free_at_once(gate: &ProviderGate, provider_id: &str) {
    tokio::time::timeout(RELEASE, gate.wait_free(provider_id))
        .await
        .unwrap_or_else(|_| panic!("{provider_id} is free within {RELEASE:?}"));
}

/// `async with asyncio.timeout(1): await waiter`.
async fn released(waiter: JoinHandle<()>) {
    tokio::time::timeout(RELEASE, waiter)
        .await
        .unwrap_or_else(|_| panic!("the waiter returns within {RELEASE:?}"))
        .expect("the waiter ends normally");
}

/// `async with asyncio.timeout(1): await asyncio.gather(*waiters)`.
async fn all_released(waiters: Vec<JoinHandle<()>>) {
    tokio::time::timeout(RELEASE, futures::future::join_all(waiters))
        .await
        .unwrap_or_else(|_| panic!("every waiter returns within {RELEASE:?}"))
        .into_iter()
        .for_each(|ended| ended.expect("the waiter ends normally"));
}

fn none_done(waiters: &[JoinHandle<()>]) -> bool {
    !waiters.iter().any(JoinHandle::is_finished)
}

// ---------------------------------------------------------------- test_provider_gate.py

#[tokio::test]
async fn gate_waits_and_releases() {
    let gate = gate();
    gate.opened("p");
    let waiter = waiter(&gate, "p");
    settle().await;

    assert!(gate.busy("p"));
    assert!(!waiter.is_finished());

    free_at_once(&gate, "q").await; // another provider: at once
    assert!(!gate.busy("q"));
    assert!(!waiter.is_finished());

    gate.closed("p");
    released(waiter).await;
    assert!(!gate.busy("p"));

    // A second close (the session closed twice) never goes below zero: one open is busy again.
    gate.closed("p");
    assert!(!gate.busy("p"));
    gate.opened("p");
    assert!(gate.busy("p"));
    gate.closed("p");
    assert!(!gate.busy("p"));
}

#[tokio::test]
async fn a_provider_never_opened_is_free() {
    let gate = gate();

    gate.closed("never-opened"); // nothing to close: still free, never negative

    assert!(!gate.busy("never-opened"));
    free_at_once(&gate, "never-opened").await;
    gate.opened("never-opened");
    assert!(gate.busy("never-opened"));
}

#[tokio::test]
async fn two_conversations_on_one_provider_keep_it_busy_until_both_close() {
    let gate = gate();
    gate.opened("p");
    gate.opened("p");
    let waiter = waiter(&gate, "p");

    gate.closed("p");
    settle().await;
    assert!(gate.busy("p"));
    assert!(!waiter.is_finished());

    gate.closed("p");
    released(waiter).await;
    assert!(!gate.busy("p"));
}

#[tokio::test]
async fn closing_one_provider_releases_only_its_waiters() {
    let gate = gate();
    gate.opened("p");
    gate.opened("q");
    let on_p = waiters(&gate, "p", 3);
    let on_q = waiter(&gate, "q");

    gate.closed("q");
    released(on_q).await;
    settle().await;
    assert!(none_done(&on_p));

    gate.closed("p");
    all_released(on_p).await; // every waiter on the provider, not only the first
}

// ---------------------------------------------------------------- audit (Task 6)

/// The worker is stopped (`aclose`) while it waits for a conversation to end: the other waiters
/// keep waiting, and the close still releases them.
#[tokio::test]
async fn a_cancelled_waiter_does_not_hold_up_the_others() {
    let gate = gate();
    gate.opened("p");
    let cancelled = waiter(&gate, "p");
    let others = waiters(&gate, "p", 2);
    settle().await;

    cancelled.abort();
    settle().await;

    assert!(cancelled.is_finished());
    assert!(
        cancelled.await.expect_err("cancelled").is_cancelled(),
        "the waiter was cancelled, not finished"
    );
    assert!(gate.busy("p"));
    assert!(none_done(&others));

    gate.closed("p");
    all_released(others).await;
    assert!(!gate.busy("p"));
}

#[tokio::test]
async fn cancelling_the_only_waiter_leaves_the_gate_usable() {
    let gate = gate();
    gate.opened("p");
    let waiter_task = waiter(&gate, "p");
    settle().await;
    waiter_task.abort();
    settle().await;

    gate.closed("p"); // nobody left to release
    assert!(!gate.busy("p"));
    free_at_once(&gate, "p").await;

    gate.opened("p");
    let again = waiter(&gate, "p");
    settle().await;
    assert!(!again.is_finished()); // a new conversation blocks again

    gate.closed("p");
    released(again).await;
}

/// A conversation closes and the learner opens the next one at once, before the waiting worker
/// got to run: the provider is busy again, so the worker keeps waiting.
#[tokio::test]
async fn a_provider_reopened_before_its_waiters_run_keeps_them_waiting() {
    let gate = gate();
    gate.opened("p");
    let waiting = waiters(&gate, "p", 3);
    settle().await;

    gate.closed("p");
    gate.opened("p"); // same runtime turn: no waiter has run yet
    settle().await;

    assert!(gate.busy("p"));
    assert!(none_done(&waiting));

    gate.closed("p");
    all_released(waiting).await;
}

#[tokio::test]
async fn a_waiter_that_starts_after_the_close_returns_at_once() {
    let gate = gate();
    gate.opened("p");
    gate.closed("p");

    free_at_once(&gate, "p").await;
}

/// `session.end`, then the socket's `finally`, for each of two conversations: four closes for two
/// opens. The provider is free, and the next open makes it busy again (not still owed two
/// closes).
#[tokio::test]
async fn more_closes_than_opens_never_leave_a_debt() {
    let gate = gate();
    gate.opened("p");
    gate.opened("p");
    for _ in 0..4 {
        gate.closed("p");
    }

    assert!(!gate.busy("p"));
    free_at_once(&gate, "p").await;

    gate.opened("p");
    let waiter = waiter(&gate, "p");
    settle().await;
    assert!(gate.busy("p"));
    assert!(!waiter.is_finished());

    gate.closed("p");
    released(waiter).await;
}

/// Interleaved opens and closes on several providers: each provider's waiters are released
/// exactly when its last conversation closes, whatever the others do.
#[tokio::test]
async fn many_waiters_on_many_providers_are_all_released() {
    let gate = gate();
    let providers: Vec<String> = (0..5).map(|n| format!("p{n}")).collect();
    for provider in &providers {
        gate.opened(provider);
        gate.opened(provider);
    }
    let mut waiting: Vec<Vec<JoinHandle<()>>> = providers
        .iter()
        .map(|provider| waiters(&gate, provider, 20))
        .collect();
    settle().await;

    for provider in &providers {
        gate.closed(provider); // one of two: all still busy
    }
    settle().await;
    assert!(waiting.iter().all(|group| none_done(group)));

    for (index, provider) in providers.iter().enumerate() {
        gate.closed(provider);
        all_released(std::mem::take(&mut waiting[index])).await;
        settle().await;
        let released_count = index + 1;
        assert!(
            waiting[released_count..]
                .iter()
                .all(|group| none_done(group))
        );
        let busy: Vec<bool> = providers.iter().map(|other| gate.busy(other)).collect();
        let still: Vec<bool> = (0..providers.len()).map(|n| n >= released_count).collect();
        assert_eq!(busy, still, "after closing {provider}");
    }
}

// ---------------------------------------------------------------- across threads

#[test]
fn the_gate_can_be_shared_across_threads() {
    fn shared<T: Send + Sync + 'static>() {}
    shared::<ProviderGate>();
}

/// A session on another thread closes just as the worker checks the provider and starts to wait:
/// the close must never be lost, or the worker would wait for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_racing_a_new_waiter_never_loses_the_wake_up() {
    for round in 0..500 {
        let gate = gate();
        gate.opened("p");
        let waiter = waiter(&gate, "p");
        let closer = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { gate.closed("p") })
        };
        closer.await.expect("the close");
        tokio::time::timeout(RELEASE, waiter)
            .await
            .unwrap_or_else(|_| panic!("round {round}: the waiter returns within {RELEASE:?}"))
            .expect("the waiter ends normally");
        assert!(!gate.busy("p"), "round {round}");
    }
}

/// Conversations open and close on many threads at once: every waiter is released once all are
/// closed, and the counts end at zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opens_and_closes_from_many_threads_balance() {
    let gate = gate();
    gate.opened("p"); // held until the end, so no waiter can return early
    let waiting = waiters(&gate, "p", 8);
    let sessions: Vec<JoinHandle<()>> = (0..32)
        .map(|_| {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                for _ in 0..50 {
                    gate.opened("p");
                    tokio::task::yield_now().await;
                    gate.closed("p");
                }
            })
        })
        .collect();
    for session in sessions {
        session.await.expect("a session");
    }

    assert!(gate.busy("p"));
    assert!(none_done(&waiting));

    gate.closed("p");
    all_released(waiting).await;
    assert!(!gate.busy("p"));
}

// ---------------------------------------------------------------- audit (Task 7)

/// Python sets the event of the provider closed only; a gate that wakes every waiter on any
/// close (one wake-up for all providers) must send the others back to waiting, however many
/// times, and still release them on their own provider's close.
#[tokio::test]
async fn closes_elsewhere_never_release_a_busy_provider() {
    let gate = gate();
    gate.opened("p");
    let waiting = waiters(&gate, "p", 3);
    settle().await;

    for round in 0..5 {
        gate.closed("never-opened"); // nothing to close
        gate.opened("q");
        gate.closed("q"); // the last on q
        gate.opened("p");
        gate.closed("p"); // one of two on p
        settle().await;
        assert!(gate.busy("p"), "round {round}");
        assert!(none_done(&waiting), "round {round}");
    }

    gate.closed("p");
    all_released(waiting).await;
    assert!(!gate.busy("p"));
}

/// Waiters on two providers, both closing at once on other threads: each waiter returns, and a
/// close of the other provider landing between its check and its wait never makes it miss its
/// own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closes_of_two_providers_at_once_release_both() {
    for round in 0..300 {
        let gate = gate();
        gate.opened("p");
        gate.opened("q");
        let on_p = waiter(&gate, "p");
        let on_q = waiter(&gate, "q");
        let closes: Vec<JoinHandle<()>> = ["q", "p"]
            .into_iter()
            .map(|provider| {
                let gate = Arc::clone(&gate);
                tokio::spawn(async move { gate.closed(provider) })
            })
            .collect();
        for close in closes {
            close.await.expect("a close");
        }
        for (provider, waiter) in [("p", on_p), ("q", on_q)] {
            tokio::time::timeout(RELEASE, waiter)
                .await
                .unwrap_or_else(|_| panic!("round {round}: the waiter on {provider} returns"))
                .expect("the waiter ends normally");
        }
    }
}

/// A waiter on a provider kept busy while others open and close on many threads stays waiting
/// throughout, and returns when its own provider closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traffic_on_other_providers_keeps_a_waiter_waiting() {
    let gate = gate();
    gate.opened("p");
    let waiting = waiters(&gate, "p", 4);
    let sessions: Vec<JoinHandle<()>> = (0..16)
        .map(|n| {
            let gate = Arc::clone(&gate);
            let provider = format!("other-{}", n % 4);
            tokio::spawn(async move {
                for _ in 0..100 {
                    gate.opened(&provider);
                    tokio::task::yield_now().await;
                    gate.closed(&provider);
                }
            })
        })
        .collect();
    for session in sessions {
        session.await.expect("a session");
    }

    assert!(none_done(&waiting));
    for n in 0..4 {
        assert!(!gate.busy(&format!("other-{n}")));
    }

    gate.closed("p");
    all_released(waiting).await;
}
