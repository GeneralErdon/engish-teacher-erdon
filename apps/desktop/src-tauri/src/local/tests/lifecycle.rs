use super::*;
use crate::backend::state::{Choice, LocalBackend, State};
use std::time::{Duration, Instant};

/// The api the tests hand over: its name is enough to tell lives apart.
type Api = &'static str;

fn off(choice: Choice) -> LocalBackend {
    LocalBackend {
        choice,
        state: State::Off,
        url: None,
        server: None,
        message: None,
        log_dir: "/home/learner/.local/share/io.github.generalerdon.voicetutor/logs".to_owned(),
        token: None,
    }
}

fn lifecycle() -> Lifecycle<Api> {
    Lifecycle::new(off(Choice::ThisComputer))
}

fn ready(lifecycle: &mut Lifecycle<Api>, life: u64) {
    lifecycle
        .update(life, |backend| {
            backend.state = State::Ready;
            backend.url = Some("http://127.0.0.1:49152".to_owned());
        })
        .expect("the life is current");
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

// --- the backend the UI sees ---

#[test]
fn a_new_lifecycle_shows_the_backend_it_was_given_and_runs_nothing() {
    let mut given = off(Choice::AnotherServer);
    given.server = Some("http://nas.local:8080".to_owned());

    let lifecycle: Lifecycle<Api> = Lifecycle::new(given);

    assert_eq!(lifecycle.backend().choice, Choice::AnotherServer);
    assert_eq!(lifecycle.backend().state, State::Off);
    assert_eq!(
        lifecycle.backend().server.as_deref(),
        Some("http://nas.local:8080")
    );
    assert!(!lifecycle.has_api());
}

#[test]
fn begin_starts_a_new_life_and_shows_starting() {
    let mut lifecycle = lifecycle();

    let (life, shown) = lifecycle.begin();

    assert!(lifecycle.is_current(life));
    assert_eq!(shown.state, State::Starting);
    assert_eq!(lifecycle.backend().state, State::Starting);
    assert_eq!(shown.choice, Choice::ThisComputer);
}

#[test]
fn begin_clears_the_url_and_the_message_of_the_life_before() {
    let mut lifecycle = lifecycle();
    let (first, _) = lifecycle.begin();
    ready(&mut lifecycle, first);
    lifecycle
        .update(first, |backend| {
            backend.state = State::Failed;
            backend.message = Some("The api stopped again and again.".to_owned());
        })
        .expect("the life is current");

    let (_, shown) = lifecycle.begin();

    assert_eq!(shown.state, State::Starting);
    assert_eq!(shown.url, None);
    assert_eq!(shown.message, None);
}

#[test]
fn every_begin_and_end_supersedes_the_life_before() {
    let mut lifecycle = lifecycle();
    let (first, _) = lifecycle.begin();
    let (second, _) = lifecycle.begin();
    assert!(!lifecycle.is_current(first));
    assert!(lifecycle.is_current(second));

    let (stopped, _) = lifecycle.end();

    assert!(!lifecycle.is_current(second));
    assert!(lifecycle.is_current(stopped));
    assert_ne!(first, second);
    assert_ne!(second, stopped);
}

#[test]
fn update_applies_to_the_current_life_and_returns_what_to_announce() {
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();

    let shown = lifecycle
        .update(life, |backend| {
            backend.state = State::Ready;
            backend.url = Some("http://127.0.0.1:49152".to_owned());
        })
        .expect("the life is current");

    assert_eq!(shown.state, State::Ready);
    assert_eq!(shown.url.as_deref(), Some("http://127.0.0.1:49152"));
    assert_eq!(lifecycle.backend().state, State::Ready);
}

#[test]
fn update_from_an_older_life_changes_nothing() {
    let mut lifecycle = lifecycle();
    let (old, _) = lifecycle.begin();
    let (_, _) = lifecycle.begin();

    let shown = lifecycle.update(old, |backend| backend.state = State::Failed);

    assert!(shown.is_none());
    assert_eq!(lifecycle.backend().state, State::Starting);
}

#[test]
fn choose_is_always_applied_and_leaves_the_life_alone() {
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();
    lifecycle.adopt(life, "api").expect("the life is current");

    let shown = lifecycle.choose(
        Choice::AnotherServer,
        Some("http://nas.local:8080".to_owned()),
    );

    assert_eq!(shown.choice, Choice::AnotherServer);
    assert_eq!(shown.server.as_deref(), Some("http://nas.local:8080"));
    assert_eq!(shown.state, State::Starting);
    assert_eq!(lifecycle.backend().choice, Choice::AnotherServer);
    assert!(lifecycle.is_current(life));
    assert!(lifecycle.has_api());

    let shown = lifecycle.choose(Choice::ThisComputer, None);
    assert_eq!(shown.choice, Choice::ThisComputer);
    assert_eq!(shown.server, None);
}

// --- the api of a life ---

#[test]
fn the_current_life_keeps_its_api() {
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();

    assert_eq!(lifecycle.adopt(life, "api"), Ok(()));

    assert!(lifecycle.has_api());
    assert_eq!(lifecycle.api_mut(life).map(|api| *api), Some("api"));
    assert_eq!(lifecycle.take(life), Some("api"));
    assert!(!lifecycle.has_api());
    assert_eq!(lifecycle.take(life), None);
}

#[test]
fn end_takes_the_api_to_stop() {
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();
    lifecycle.adopt(life, "api").expect("the life is current");

    let (_, api) = lifecycle.end();

    assert_eq!(api, Some("api"));
    assert!(!lifecycle.has_api());
}

#[test]
fn end_with_nothing_running_takes_nothing() {
    let mut lifecycle = lifecycle();

    let (_, api) = lifecycle.end();

    assert_eq!(api, None);
}

/// The watcher was spawning when the app stopped the backend: the api it spawned is not kept,
/// it comes back to be stopped.
#[test]
fn an_api_adopted_after_end_is_handed_back() {
    let mut lifecycle = lifecycle();
    let (watcher, _) = lifecycle.begin();
    let (_, nothing) = lifecycle.end();
    assert_eq!(nothing, None);

    assert_eq!(lifecycle.adopt(watcher, "late api"), Err("late api"));
    assert!(!lifecycle.has_api());
}

#[test]
fn an_api_adopted_after_a_newer_begin_is_handed_back() {
    let mut lifecycle = lifecycle();
    let (old, _) = lifecycle.begin();
    let (new, _) = lifecycle.begin();
    lifecycle
        .adopt(new, "new api")
        .expect("the life is current");

    assert_eq!(lifecycle.adopt(old, "old api"), Err("old api"));
    assert_eq!(lifecycle.take(new), Some("new api"));
}

// --- the races found in the audit ---

/// M1: the learner switches to another server (the api gets up to 15 s to stop), then back to
/// this computer before it has stopped. The stopper's final state ("off") must not overwrite
/// the newer life's.
#[test]
fn a_stopper_does_not_overwrite_a_newer_life() {
    let mut lifecycle = lifecycle();
    let (first, _) = lifecycle.begin();
    lifecycle
        .adopt(first, "api 1")
        .expect("the life is current");
    ready(&mut lifecycle, first);

    let (stopper, api) = lifecycle.end();
    assert_eq!(api, Some("api 1"));
    let (newer, _) = lifecycle.begin();
    lifecycle
        .adopt(newer, "api 2")
        .expect("the life is current");
    ready(&mut lifecycle, newer);

    // api 1 has finally stopped.
    let shown = lifecycle.update(stopper, |backend| {
        backend.state = State::Off;
        backend.url = None;
        backend.message = None;
    });

    assert!(shown.is_none());
    assert_eq!(lifecycle.backend().state, State::Ready);
    assert_eq!(
        lifecycle.backend().url.as_deref(),
        Some("http://127.0.0.1:49152")
    );
    assert!(lifecycle.has_api());
}

#[test]
fn a_stopper_with_no_newer_life_applies_its_final_state() {
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();
    lifecycle.adopt(life, "api").expect("the life is current");
    ready(&mut lifecycle, life);

    let (stopper, _) = lifecycle.end();
    let shown = lifecycle
        .update(stopper, |backend| {
            backend.state = State::Off;
            backend.url = None;
        })
        .expect("nothing newer began");

    assert_eq!(shown.state, State::Off);
    assert_eq!(shown.url, None);
}

/// M2: a watcher of an older life (its health check was in flight while the learner restarted)
/// can neither take, touch nor drop the new life's api.
#[test]
fn a_superseded_watcher_cannot_reach_the_new_api() {
    let mut lifecycle = lifecycle();
    let (old, _) = lifecycle.begin();
    lifecycle.adopt(old, "api 1").expect("the life is current");
    let (stopper, api) = lifecycle.end();
    assert_eq!(api, Some("api 1"));
    let _ = lifecycle.update(stopper, |backend| backend.state = State::Starting);
    let (new, _) = lifecycle.begin();
    lifecycle.adopt(new, "api 2").expect("the life is current");

    assert_eq!(lifecycle.take(old), None);
    assert!(lifecycle.api_mut(old).is_none());
    assert_eq!(lifecycle.on_exit(old, Instant::now()), None);
    assert!(
        lifecycle
            .update(old, |backend| backend.state = State::Failed)
            .is_none()
    );

    assert!(lifecycle.has_api());
    assert_eq!(lifecycle.backend().state, State::Starting);
    assert_eq!(lifecycle.api_mut(new).map(|api| *api), Some("api 2"));
}

/// M3: an api that exits while it is still starting (its port was taken in the meantime) is
/// restarted like one that exits while running: at most 3 times in 2 minutes, then given up.
#[test]
fn exits_while_starting_go_through_the_restart_policy() {
    let start = Instant::now();
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();

    for (attempt, offset) in [0, 2, 4].into_iter().enumerate() {
        lifecycle.adopt(life, "api").expect("the life is current");
        assert_eq!(
            lifecycle.on_exit(life, start + secs(offset)),
            Some(OnExit::Restart),
            "exit {attempt}"
        );
        assert!(!lifecycle.has_api(), "the exited api is dropped");
        assert_eq!(lifecycle.backend().state, State::Starting);
    }
    lifecycle.adopt(life, "api").expect("the life is current");

    assert_eq!(
        lifecycle.on_exit(life, start + secs(6)),
        Some(OnExit::GiveUp)
    );
    assert!(!lifecycle.has_api());
}

#[test]
fn exits_while_running_are_restarted_three_times_in_two_minutes() {
    let start = Instant::now();
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();

    for offset in [0, 30, 60] {
        lifecycle.adopt(life, "api").expect("the life is current");
        ready(&mut lifecycle, life);
        assert_eq!(
            lifecycle.on_exit(life, start + secs(offset)),
            Some(OnExit::Restart)
        );
    }
    lifecycle.adopt(life, "api").expect("the life is current");
    assert_eq!(
        lifecycle.on_exit(life, start + secs(90)),
        Some(OnExit::GiveUp)
    );

    // Two minutes after the first: allowed again.
    lifecycle.adopt(life, "api").expect("the life is current");
    assert_eq!(
        lifecycle.on_exit(life, start + secs(120)),
        Some(OnExit::Restart)
    );
}

#[test]
fn reset_restarts_lets_the_learner_try_again() {
    let now = Instant::now();
    let mut lifecycle = lifecycle();
    let (life, _) = lifecycle.begin();
    for _ in 0..3 {
        assert_eq!(lifecycle.on_exit(life, now), Some(OnExit::Restart));
    }
    assert_eq!(lifecycle.on_exit(life, now), Some(OnExit::GiveUp));

    lifecycle.reset_restarts();

    assert_eq!(lifecycle.on_exit(life, now), Some(OnExit::Restart));
}

/// The full restart the learner asks for: stop (the stopper shows "starting"), then a new life
/// with its new api, and the old watcher left with nothing to act on.
#[test]
fn a_restart_hands_over_from_one_life_to_the_next() {
    let mut lifecycle = lifecycle();
    let (old, _) = lifecycle.begin();
    lifecycle.adopt(old, "api 1").expect("the life is current");
    ready(&mut lifecycle, old);

    let (stopper, api) = lifecycle.end();
    assert_eq!(api, Some("api 1"));
    let shown = lifecycle
        .update(stopper, |backend| {
            backend.state = State::Starting;
            backend.url = None;
        })
        .expect("nothing newer began");
    assert_eq!(shown.url, None);
    lifecycle.reset_restarts();
    let (new, shown) = lifecycle.begin();
    assert_eq!(shown.state, State::Starting);
    lifecycle.adopt(new, "api 2").expect("the life is current");

    assert_eq!(lifecycle.on_exit(old, Instant::now()), None);
    assert!(lifecycle.has_api());
    assert_eq!(lifecycle.take(new), Some("api 2"));
}
