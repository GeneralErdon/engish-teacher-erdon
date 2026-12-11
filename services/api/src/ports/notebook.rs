//! The learning folder as a conversation sees it: the memory it starts from, the record it
//! leaves, and the provider it holds while it runs (`services/notebook.py`).

use async_trait::async_trait;

use crate::domain::notebook::session::SessionRecord;

#[async_trait]
pub trait SessionNotebook: Send + Sync {
    /// What the tutor should know at the start of a conversation; `""` on any problem.
    async fn memory(&self) -> String;

    /// Keeps the conversation's record. It never fails: a problem is logged.
    async fn save_session(&self, record: SessionRecord);

    /// A conversation started on `provider_id`: the note-taker keeps off it. Synchronous, so a
    /// drop guard can call it.
    fn conversation_opened(&self, provider_id: &str);

    /// A conversation on `provider_id` ended.
    fn conversation_closed(&self, provider_id: &str);
}
