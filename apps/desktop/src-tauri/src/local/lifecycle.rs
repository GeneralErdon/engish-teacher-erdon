//! The local backend's lives: each start begins a life, each stop ends it, and only the current
//! life may touch the running api or the state the UI sees. A watcher or a stopper of an older
//! life can neither stop the new api nor overwrite what the UI shows.

use std::time::Instant;

use crate::backend::state::{Choice, LocalBackend, State};
use crate::local::restart::RestartPolicy;

/// What an api that exited on its own gets.
#[derive(Debug, PartialEq, Eq)]
pub enum OnExit {
    /// Start it again, on a new port.
    Restart,
    /// It stopped again and again: report it failed.
    GiveUp,
}

pub struct Lifecycle<A> {
    life: u64,
    api: Option<A>,
    backend: LocalBackend,
    restarts: RestartPolicy,
}

impl<A> Lifecycle<A> {
    #[must_use]
    pub fn new(backend: LocalBackend) -> Self {
        Self {
            life: 0,
            api: None,
            backend,
            restarts: RestartPolicy::new(),
        }
    }

    #[must_use]
    pub fn backend(&self) -> &LocalBackend {
        &self.backend
    }

    #[must_use]
    pub fn is_current(&self, life: u64) -> bool {
        self.life == life
    }

    #[must_use]
    pub fn has_api(&self) -> bool {
        self.api.is_some()
    }

    /// A new life: `Starting`. Returns it and the backend to announce.
    pub fn begin(&mut self) -> (u64, LocalBackend) {
        self.life += 1;
        self.backend.state = State::Starting;
        self.backend.url = None;
        self.backend.message = None;
        (self.life, self.backend.clone())
    }

    /// Ends the current life: returns the new life (no watcher) and the api to stop. The
    /// stopper applies its final state with `update`, unless a newer life began meanwhile.
    pub fn end(&mut self) -> (u64, Option<A>) {
        self.life += 1;
        (self.life, self.api.take())
    }

    /// Keeps the api of the current life; an api of an older life is handed back, to stop.
    ///
    /// # Errors
    ///
    /// The api itself, when `life` is no longer current.
    pub fn adopt(&mut self, life: u64, api: A) -> Result<(), A> {
        if self.is_current(life) {
            self.api = Some(api);
            Ok(())
        } else {
            Err(api)
        }
    }

    pub fn take(&mut self, life: u64) -> Option<A> {
        if self.is_current(life) {
            self.api.take()
        } else {
            None
        }
    }

    pub fn api_mut(&mut self, life: u64) -> Option<&mut A> {
        if self.is_current(life) {
            self.api.as_mut()
        } else {
            None
        }
    }

    /// Changes what the UI sees, while `life` is current; returns the backend to announce.
    pub fn update(
        &mut self,
        life: u64,
        change: impl FnOnce(&mut LocalBackend),
    ) -> Option<LocalBackend> {
        if !self.is_current(life) {
            return None;
        }
        change(&mut self.backend);
        Some(self.backend.clone())
    }

    /// The api of `life` exited on its own (while starting or running): it is dropped, and
    /// the restart policy decides. `None` when `life` is not current.
    pub fn on_exit(&mut self, life: u64, now: Instant) -> Option<OnExit> {
        if !self.is_current(life) {
            return None;
        }
        self.api = None;
        Some(if self.restarts.allow(now) {
            OnExit::Restart
        } else {
            OnExit::GiveUp
        })
    }

    /// A start the learner asked for: earlier restarts no longer count.
    pub fn reset_restarts(&mut self) {
        self.restarts.reset();
    }

    /// The saved choice, always applied.
    pub fn choose(&mut self, choice: Choice, server: Option<String>) -> LocalBackend {
        self.backend.choice = choice;
        self.backend.server = server;
        self.backend.clone()
    }
}

#[cfg(test)]
#[path = "tests/lifecycle.rs"]
mod tests;
