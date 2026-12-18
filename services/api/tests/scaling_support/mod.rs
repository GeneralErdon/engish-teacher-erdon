//! Growth checks, in place of absolute time budgets, for the tests that guard against an
//! algorithm that grows too fast: a quadratic scan, a bomb expanded, a text read again. The time
//! of an operation at a `small` size is compared with its time at a `large` size, on the same
//! machine and in the same run:
//! - an operation linear in its input takes about `large / small` times as long at the larger
//!   size, a quadratic one about the square of that;
//! - an operation bounded by a limit (a node limit, a depth limit, a text limit) takes about as
//!   long past the limit however far past it is, where expanding or reading everything grows
//!   with the input.
//!
//! The ratio does not depend on how fast the machine is. Coverage instrumentation, a debug build
//! or a loaded 2-core runner slow both sizes alike, where they made an absolute budget fail.
//!
//! The smaller size is run once untimed, so that neither size pays for what is set up once. The
//! sizes are then timed in turn, small then large, so that both meet the same load:
//! - each size's time is the mean of as many runs as fill [`SPAN`]: on a machine running more
//!   threads than it has cores, a run shorter than the scheduler's slices escapes the
//!   preemption a longer run meets, and the ratio would grow with the load;
//! - the fastest such time of each size counts: a time slowed by the tests beside it says
//!   nothing about the algorithm;
//! - a ratio over the bound is timed again, up to [`ROUNDS`] times; one over twice the bound is
//!   not (no load explains it);
//! - the smaller size's time counts as at least [`FLOOR`], so a few microseconds of noise cannot
//!   make a ratio.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::future::Future;
use std::time::{Duration, Instant};

/// How many times the two sizes are timed in turn at most.
const ROUNDS: usize = 5;

/// How long the runs of one size last at least, and how many runs that may take at most.
const SPAN: Duration = Duration::from_millis(50);
const MAX_RUNS: u32 = 200;

/// The least time the smaller size counts for: below it, a preemption or a page fault is the
/// time, not the algorithm.
const FLOOR: Duration = Duration::from_millis(1);

/// The bound for ten times the input of a linear operation: about ten times as long (up to 19
/// measured under coverage, as caches and turbo favour the smaller input, and 27 on a machine
/// running two and a half times as many threads as it has cores), where a quadratic one takes
/// about a hundred times as long.
pub const LINEAR_TEN_TIMES: f64 = 35.0;

/// The bound for an operation stopped by a limit, given 81 to 100 times more past it (a bomb of
/// two levels more, a hundred times the aliases): about as long (up to four times measured on an
/// overloaded machine), where expanding or copying everything takes 81 to 100 times as long.
pub const BOUNDED: f64 = 9.0;

/// `run`'s time and result.
pub fn timed<T>(run: impl FnOnce() -> T) -> (Duration, T) {
    let started = Instant::now();
    let value = run();
    (started.elapsed(), value)
}

/// The mean of `measure`'s times over as many runs as fill [`SPAN`].
fn mean_time(mut measure: impl FnMut() -> Duration) -> Duration {
    let (mut total, mut runs) = (Duration::ZERO, 0);
    while total < SPAN && runs < MAX_RUNS {
        total += measure();
        runs += 1;
    }
    total / runs
}

/// [`mean_time`] for an operation that is awaited.
async fn mean_time_async<F: Future<Output = Duration>>(mut measure: impl FnMut() -> F) -> Duration {
    let (mut total, mut runs) = (Duration::ZERO, 0);
    while total < SPAN && runs < MAX_RUNS {
        total += measure().await;
        runs += 1;
    }
    total / runs
}

/// Where a growth check stands: the fastest time at each size so far.
struct Growth<'a> {
    what: &'a str,
    sizes: (usize, usize),
    max_ratio: f64,
    small: Duration,
    large: Duration,
}

impl<'a> Growth<'a> {
    fn new(what: &'a str, sizes: (usize, usize), max_ratio: f64) -> Self {
        Self {
            what,
            sizes,
            max_ratio,
            small: Duration::MAX,
            large: Duration::MAX,
        }
    }

    fn ratio(&self) -> f64 {
        self.large.as_secs_f64() / self.small.max(FLOOR).as_secs_f64()
    }

    /// Whether both sizes are timed again: the ratio is over the bound, but not so far over
    /// (twice the bound) that load cannot explain it.
    fn again(&self) -> bool {
        let ratio = self.ratio();
        ratio > self.max_ratio && ratio <= 2.0 * self.max_ratio
    }

    fn check(&self) {
        let ratio = self.ratio();
        let (small, large) = self.sizes;
        assert!(
            ratio <= self.max_ratio,
            "{}: at {large} it took {:?}, {ratio:.1} times its {:?} at {small} (at most {} \
             allowed)",
            self.what,
            self.large,
            self.small,
            self.max_ratio
        );
    }
}

/// Panics unless the time of `measure(size)` grows at most `max_ratio` times from the `small`
/// size to the `large` one. `measure` builds its input of that size, times only the operation
/// (with [`timed`]) and returns that time; it may check the outcome too.
///
/// An operation within its bound costs one untimed run at the smaller size, then a round: runs
/// of each size for [`SPAN`] (one run of a size that takes longer).
pub fn assert_grows_at_most(
    what: &str,
    (small, large): (usize, usize),
    max_ratio: f64,
    mut measure: impl FnMut(usize) -> Duration,
) {
    let mut growth = Growth::new(what, (small, large), max_ratio);
    // Untimed: a first run pays for what is set up once (lazy tables, the allocator's pages).
    measure(small);
    for _ in 0..ROUNDS {
        growth.small = growth.small.min(mean_time(|| measure(small)));
        growth.large = growth.large.min(mean_time(|| measure(large)));
        if !growth.again() {
            break;
        }
    }
    growth.check();
}

/// [`assert_grows_at_most`] for an operation that is awaited.
pub async fn assert_grows_at_most_async<F: Future<Output = Duration>>(
    what: &str,
    (small, large): (usize, usize),
    max_ratio: f64,
    mut measure: impl FnMut(usize) -> F,
) {
    let mut growth = Growth::new(what, (small, large), max_ratio);
    // Untimed: a first run pays for what is set up once (lazy tables, the allocator's pages).
    measure(small).await;
    for _ in 0..ROUNDS {
        growth.small = growth.small.min(mean_time_async(|| measure(small)).await);
        growth.large = growth.large.min(mean_time_async(|| measure(large)).await);
        if !growth.again() {
            break;
        }
    }
    growth.check();
}
