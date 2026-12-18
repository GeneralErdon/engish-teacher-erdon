//! The grounding ruling (2026-12-18), a deliberate divergence from the Python api, as the tests
//! that replay Python's recordings apply it to what Python recorded.
//!
//! Small local models invented the mistakes they corrected, so `CORRECTIONS` has three more rules
//! ([`GROUNDING_RULES`], right after [`KEEP_THE_MEANING`]), and an answer with an item whose
//! `original` is not, as whole words and ignoring case and punctuation, in the learner's message
//! is discarded whole: the message itself, no items, as if there was nothing to fix. The goldens
//! stay as Python recorded them; these helpers change their expectations.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::HashMap;

use serde_json::{Value, json};
use vt_api::teacher::corrections::normalise;

/// The `CORRECTIONS` rule the grounding rules follow.
pub const KEEP_THE_MEANING: &str =
    "- Keep the learner's meaning and style; change as little as possible.\n";
/// The rules added to Python's `CORRECTIONS`: small models quoted words the learner never wrote
/// and turned "you help me" into "I help you".
pub const GROUNDING_RULES: &str = concat!(
    "- Copy each \"original\" exactly from the message, word for word; never quote words the ",
    "learner did not write.\n",
    "- Never change who does what: keep the subject, the object and the pronouns the learner ",
    "used.\n",
    "- A correct message stays as it is: return it unchanged, with no items.\n",
);

/// Python's correction prompt, rendered or not, with the grounding rules.
pub fn with_grounding_rules(python: &str) -> String {
    assert_eq!(
        python.matches(KEEP_THE_MEANING).count(),
        1,
        "one rule to follow in {python:?}"
    );
    python.replacen(
        KEEP_THE_MEANING,
        &format!("{KEEP_THE_MEANING}{GROUNDING_RULES}"),
        1,
    )
}

/// Whether `quote` is whole words of `message`, ignoring case and punctuation; ’ and ‘ count as
/// ' (phone keyboards type them).
pub fn grounded(quote: &str, message: &str) -> bool {
    let words = |text: &str| normalise(&text.replace(['\u{2019}', '\u{2018}'], "'"));
    let quote = words(quote);
    !quote.is_empty() && format!(" {} ", words(message)).contains(&format!(" {quote} "))
}

/// Whether every item of a recorded correction (`{"original": …}` objects) quotes `message`.
fn all_grounded(items: &Value, message: &str) -> bool {
    items
        .as_array()
        .expect("a correction's items")
        .iter()
        .all(|item| grounded(item["original"].as_str().expect("an original"), message))
}

/// Recorded events (the protocol's JSON, in the order sent), with each `correction` whose items
/// do not all quote its turn's `transcript.final` turned into "nothing to fix": that text as
/// `corrected`, no items. Its turn, place and latency stay.
pub fn ground_corrections<'a>(events: impl IntoIterator<Item = &'a mut Value>) {
    let mut said: HashMap<String, String> = HashMap::new();
    for event in events {
        let turn = event["turn_id"].as_str().unwrap_or_default().to_owned();
        match event["type"].as_str() {
            Some("transcript.final") => {
                let text = event["text"].as_str().expect("a transcript's text");
                said.insert(turn, text.to_owned());
            }
            Some("correction") => {
                let message = said.get(&turn).expect("the corrected turn's transcript");
                if !all_grounded(&event["items"], message) {
                    event["corrected"] = json!(message);
                    event["items"] = json!([]);
                }
            }
            _ => {}
        }
    }
}

/// Recorded notebook turns (`learner` and `correction`), with each correction whose items do not
/// all quote the learner taken away: a note keeps no "nothing to fix".
pub fn ground_recorded_turns(turns: &mut [Value]) {
    for turn in turns {
        let learner = turn["learner"].as_str().expect("the learner's words");
        let ungrounded = turn["correction"]
            .get("items")
            .is_some_and(|items| !all_grounded(items, learner));
        if ungrounded {
            turn["correction"] = Value::Null;
        }
    }
}
