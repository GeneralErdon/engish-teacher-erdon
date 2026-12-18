//! The local chat models of the all-in-one app: three tiers of one family (Gemma 3, instruct,
//! `Q4_K_M` from ggml-org), each one GGUF file served by the local router under its alias.

use std::collections::BTreeSet;

use vt_contracts::local::LocalTier;

use crate::domain::speech::split_model_id;

/// Memory a model needs beyond its file: the context, the voice, and room for the desktop.
pub const MARGIN_MB: i64 = 1536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalChatEntry {
    pub key: &'static str,
    pub tier: LocalTier,
    /// `org/name/file.gguf`: one file of a repository.
    pub model_id: &'static str,
    /// The router's name for it, and the model id of the "This computer" provider.
    pub alias: &'static str,
    pub label: &'static str,
    pub approx_mb: i64,
}

pub const LOCAL_CHAT: [LocalChatEntry; 3] = [
    LocalChatEntry {
        key: "chat-small",
        tier: LocalTier::Small,
        model_id: "ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf",
        alias: "gemma-3-1b-it",
        label: "Gemma 3 1B (small)",
        approx_mb: 769,
    },
    LocalChatEntry {
        key: "chat-medium",
        tier: LocalTier::Medium,
        model_id: "ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf",
        alias: "gemma-3-4b-it",
        label: "Gemma 3 4B (medium)",
        approx_mb: 2374,
    },
    LocalChatEntry {
        key: "chat-large",
        tier: LocalTier::Large,
        model_id: "ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf",
        alias: "gemma-3-12b-it",
        label: "Gemma 3 12B (large)",
        approx_mb: 6962,
    },
];

#[must_use]
pub fn local_chat_entry(key: &str) -> Option<&'static LocalChatEntry> {
    LOCAL_CHAT.iter().find(|entry| entry.key == key)
}

/// The repositories of the tiers: `HfModelFiles` fetches and removes their files one by one.
#[must_use]
pub fn chat_single_file_repos() -> BTreeSet<String> {
    LOCAL_CHAT
        .iter()
        .filter_map(|entry| split_model_id(entry.model_id).ok())
        .map(|(repo, _file)| repo)
        .collect()
}
