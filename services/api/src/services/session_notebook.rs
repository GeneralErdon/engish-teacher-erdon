//! Milestone 2's notebook: the learning folder arrives in milestone 3. Until then a conversation
//! starts with no memory and its record is kept in memory only (for the tests), while the
//! provider gate is held and released as the real notebook does.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;

use crate::domain::notebook::session::SessionRecord;
use crate::ports::notebook::SessionNotebook;
use crate::services::provider_gate::ProviderGate;

pub struct GateOnlyNotebook {
    gate: Arc<ProviderGate>,
    saved: Mutex<Vec<SessionRecord>>,
}

impl GateOnlyNotebook {
    #[must_use]
    pub fn new(gate: Arc<ProviderGate>) -> Self {
        Self {
            gate,
            saved: Mutex::new(Vec::new()),
        }
    }

    /// Every record saved, in the order saved.
    #[must_use]
    pub fn saved(&self) -> Vec<SessionRecord> {
        self.saved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl SessionNotebook for GateOnlyNotebook {
    async fn memory(&self) -> String {
        String::new()
    }

    async fn save_session(&self, record: SessionRecord) {
        tracing::debug!(
            "The conversation's note is not written: the learning folder arrives in milestone 3"
        );
        self.saved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record);
    }

    fn conversation_opened(&self, provider_id: &str) {
        self.gate.opened(provider_id);
    }

    fn conversation_closed(&self, provider_id: &str) {
        self.gate.closed(provider_id);
    }
}
