//! Keeps the note-taker off a provider while a conversation is using it: a local server (one
//! GPU) answering the tutor must not also be writing notes. Conversations on other providers, or
//! none at all, leave the way free.

use std::collections::HashMap;
use std::pin::pin;
use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;

/// How many open conversations use each provider, and a wake-up for those waiting.
#[derive(Debug, Default)]
pub struct ProviderGate {
    open: Mutex<HashMap<String, usize>>,
    released: Notify,
}

impl ProviderGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn counts(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A conversation started on `provider_id`.
    pub fn opened(&self, provider_id: &str) {
        *self.counts().entry(provider_id.to_owned()).or_insert(0) += 1;
    }

    /// A conversation on `provider_id` ended; the last one wakes those waiting.
    pub fn closed(&self, provider_id: &str) {
        let mut counts = self.counts();
        if let Some(count) = counts.get_mut(provider_id)
            && *count > 1
        {
            *count -= 1;
            return;
        }
        counts.remove(provider_id);
        drop(counts);
        self.released.notify_waiters();
    }

    /// An open conversation uses `provider_id`.
    #[must_use]
    pub fn busy(&self, provider_id: &str) -> bool {
        self.counts()
            .get(provider_id)
            .is_some_and(|count| *count > 0)
    }

    /// Returns once no open conversation uses `provider_id` (at once if none does).
    pub async fn wait_free(&self, provider_id: &str) {
        loop {
            // Registered before the check, so a close in between is not missed.
            let mut released = pin!(self.released.notified());
            released.as_mut().enable();
            if !self.busy(provider_id) {
                return;
            }
            released.await;
        }
    }
}

#[async_trait::async_trait]
impl crate::ports::notebook::ProviderWait for ProviderGate {
    fn busy(&self, provider_id: &str) -> bool {
        Self::busy(self, provider_id)
    }

    async fn wait_free(&self, provider_id: &str) {
        Self::wait_free(self, provider_id).await;
    }
}
