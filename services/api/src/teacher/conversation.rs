//! The tutor's side of the conversation: prompts for replies and for corrections.

use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};

use super::prompts::{CONVERSATION, CORRECTIONS, NATURALNESS, TOPIC, substitute};
use crate::domain::llm::{ChatMessage, Role};

/// The levels whose corrections flag unnatural phrasing too.
pub const ADVANCED_LEVELS: [CefrLevel; 3] = [CefrLevel::B2, CefrLevel::C1, CefrLevel::C2];

/// The language explanations (and the learning folder's notes) are written in.
#[must_use]
pub fn explanation_language(profile: &LearnerProfile, native_language: &str) -> String {
    match profile.explanations {
        ExplanationLanguage::English => "English".to_owned(),
        ExplanationLanguage::Native => {
            format!("the learner's native language (ISO 639 code `{native_language}`)")
        }
    }
}

fn message(role: Role, content: String) -> ChatMessage {
    ChatMessage { role, content }
}

/// The system prompt for `profile` (with what the learning folder remembers, read once when the
/// conversation starts, so the prompt never changes during it), then the conversation. An empty
/// topic is no topic.
#[must_use]
pub fn reply_messages(
    history: &[ChatMessage],
    profile: &LearnerProfile,
    topic: Option<&str>,
    memory: &str,
) -> Vec<ChatMessage> {
    let topic = topic
        .filter(|topic| !topic.is_empty())
        .map(|topic| substitute(TOPIC, &[("topic", topic)]))
        .unwrap_or_default();
    let memory = if memory.is_empty() {
        String::new()
    } else {
        format!("\n\n{memory}")
    };
    let system = substitute(
        CONVERSATION,
        &[
            ("level", profile.level.as_str()),
            ("topic", &topic),
            ("memory", &memory),
        ],
    );
    std::iter::once(message(Role::System, system))
        .chain(history.iter().cloned())
        .collect()
}

/// Ask for corrections of one learner message, explained in the chosen language.
#[must_use]
pub fn correction_messages(
    text: &str,
    profile: &LearnerProfile,
    native_language: &str,
) -> Vec<ChatMessage> {
    let language = explanation_language(profile, native_language);
    let naturalness = if ADVANCED_LEVELS.contains(&profile.level) {
        NATURALNESS
    } else {
        ""
    };
    let system = substitute(
        CORRECTIONS,
        &[
            ("level", profile.level.as_str()),
            ("language", &language),
            ("naturalness", naturalness),
        ],
    );
    vec![
        message(Role::System, system),
        message(Role::User, text.to_owned()),
    ]
}
