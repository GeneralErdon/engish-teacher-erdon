//! Chat model providers and the AI tasks' assignments.

use std::collections::BTreeMap;

use vt_contracts::llm::{LlmTask, ProviderKind};

use crate::secret::Secret;

/// A provider the user registered (or the environment's): its key is entered once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProvider {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Secret,
    pub from_environment: bool,
}

/// The provider and model of one AI task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAssignment {
    pub provider_id: String,
    pub model: String,
}

/// What the repository stores. Never holds the environment's provider (its key stays in the
/// environment); tasks may point at it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedLlmSettings {
    /// In creation order.
    pub providers: Vec<RegisteredProvider>,
    /// A missing task follows the conversation ("Same as conversation").
    pub tasks: BTreeMap<LlmTask, TaskAssignment>,
}
