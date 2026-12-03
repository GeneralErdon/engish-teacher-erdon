use super::*;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(120);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A policy that has just allowed restarts at `start`, `start + 10 s` and `start + 20 s`.
fn after_three_restarts(start: Instant) -> RestartPolicy {
    let mut policy = RestartPolicy::new();
    for offset in [0, 10, 20] {
        assert!(policy.allow(start + secs(offset)), "restart at +{offset} s");
    }
    policy
}

#[test]
fn three_restarts_in_two_minutes_are_allowed_and_the_fourth_is_not() {
    let start = Instant::now();
    let mut policy = after_three_restarts(start);

    assert!(!policy.allow(start + secs(30)));
}

#[test]
fn three_restarts_at_the_same_instant_fill_the_window() {
    let now = Instant::now();
    let mut policy = RestartPolicy::new();

    assert!(policy.allow(now));
    assert!(policy.allow(now));
    assert!(policy.allow(now));
    assert!(!policy.allow(now));
}

#[test]
fn a_restart_is_allowed_again_120_s_after_the_oldest() {
    let start = Instant::now();
    let mut policy = after_three_restarts(start);

    assert!(!policy.allow(start + WINDOW.saturating_sub(Duration::from_millis(1))));
    assert!(policy.allow(start + WINDOW));
}

#[test]
fn the_window_slides_with_each_restart() {
    let start = Instant::now();
    let mut policy = after_three_restarts(start);

    // +0 has left the window; +10, +20 and +120 are in it.
    assert!(policy.allow(start + secs(120)));
    assert!(!policy.allow(start + secs(121)));
    // +10 has left; +20, +120 and +130 are in it.
    assert!(policy.allow(start + secs(130)));
    assert!(!policy.allow(start + secs(131)));
    // +20 has left.
    assert!(policy.allow(start + secs(140)));
}

#[test]
fn a_denied_attempt_does_not_count_as_a_restart() {
    let start = Instant::now();
    let mut policy = after_three_restarts(start);

    assert!(!policy.allow(start + secs(100)));
    assert!(!policy.allow(start + secs(119)));
    // Had the denials counted, +100 and +119 would still fill the window here.
    assert!(policy.allow(start + secs(120)));
}

#[test]
fn restarts_a_minute_apart_are_always_allowed() {
    let start = Instant::now();
    let mut policy = RestartPolicy::new();

    for minute in 0..10 {
        assert!(policy.allow(start + secs(60 * minute)), "minute {minute}");
    }
}

#[test]
fn reset_forgets_past_restarts() {
    let start = Instant::now();
    let mut policy = after_three_restarts(start);
    assert!(!policy.allow(start + secs(30)));

    policy.reset();

    for offset in [30, 31, 32] {
        assert!(policy.allow(start + secs(offset)), "restart at +{offset} s");
    }
    assert!(!policy.allow(start + secs(33)));
}
