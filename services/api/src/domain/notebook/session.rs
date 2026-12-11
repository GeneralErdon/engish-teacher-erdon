//! What a conversation said, built turn by turn by the realtime session, as the Python api's
//! `domain/notebook/session.py` kept it. Replies and corrections arrive in any order: each finds
//! its turn by id, and one for a turn not recorded yet is dropped.

use chrono::{DateTime, FixedOffset};
use vt_contracts::learner::CefrLevel;
use vt_contracts::ws::{CorrectionItem, InputSource};

/// A turn's correction: the learner's sentence fixed, and what was fixed in it.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteCorrection {
    pub corrected: String,
    pub items: Vec<CorrectionItem>,
}

/// One turn: what the learner said and how, the tutor's reply, and its correction.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub turn_id: String,
    pub source: InputSource,
    pub learner: String,
    /// The reply; empty until one arrives.
    pub tutor: String,
    /// The learner cut the reply short.
    pub interrupted: bool,
    pub correction: Option<NoteCorrection>,
}

/// The conversation's turns in the order they started, with when it started, at what level and
/// with which model.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    started: DateTime<FixedOffset>,
    pub level: CefrLevel,
    pub conversation_model: String,
    turns: Vec<Turn>,
}

impl SessionRecord {
    #[must_use]
    pub const fn new(
        started: DateTime<FixedOffset>,
        level: CefrLevel,
        conversation_model: String,
    ) -> Self {
        Self {
            started,
            level,
            conversation_model,
            turns: Vec::new(),
        }
    }

    /// When the conversation started, to the microsecond, with its offset.
    #[must_use]
    pub const fn started(&self) -> DateTime<FixedOffset> {
        self.started
    }

    #[must_use]
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    fn turn(&mut self, turn_id: &str) -> Option<&mut Turn> {
        self.turns.iter_mut().find(|turn| turn.turn_id == turn_id)
    }

    /// A fresh turn under `turn_id`. A repeated id replaces the whole turn in its place, as a
    /// Python `dict` keeps a key's first position.
    pub fn learner(&mut self, turn_id: &str, text: &str, source: InputSource) {
        let fresh = Turn {
            turn_id: turn_id.to_owned(),
            source,
            learner: text.to_owned(),
            tutor: String::new(),
            interrupted: false,
            correction: None,
        };
        match self.turn(turn_id) {
            Some(turn) => *turn = fresh,
            None => self.turns.push(fresh),
        }
    }

    /// The turn's reply, and whether it was cut short: every reply overwrites the last.
    pub fn tutor(&mut self, turn_id: &str, text: &str, interrupted: bool) {
        if let Some(turn) = self.turn(turn_id) {
            text.clone_into(&mut turn.tutor);
            turn.interrupted = interrupted;
        }
    }

    /// The turn's correction. No items means nothing to fix: the turn keeps what it had.
    pub fn correction(&mut self, turn_id: &str, corrected: &str, items: &[CorrectionItem]) {
        if items.is_empty() {
            return;
        }
        if let Some(turn) = self.turn(turn_id) {
            turn.correction = Some(NoteCorrection {
                corrected: corrected.to_owned(),
                items: items.to_vec(),
            });
        }
    }
}
