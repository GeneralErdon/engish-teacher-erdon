//! How often the app restarts an api that exits on its own: at most 3 times in 2 minutes.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_RESTARTS: usize = 3;
const WINDOW: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct RestartPolicy {
    restarts: VecDeque<Instant>,
}

impl RestartPolicy {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a restart at `now` is allowed; an allowed one is counted.
    pub fn allow(&mut self, now: Instant) -> bool {
        while self
            .restarts
            .front()
            .is_some_and(|&first| now.saturating_duration_since(first) >= WINDOW)
        {
            self.restarts.pop_front();
        }
        if self.restarts.len() >= MAX_RESTARTS {
            return false;
        }
        self.restarts.push_back(now);
        true
    }

    /// A start asked for by the learner: earlier restarts no longer count.
    pub fn reset(&mut self) {
        self.restarts.clear();
    }
}

#[cfg(test)]
#[path = "tests/restart.rs"]
mod tests;
