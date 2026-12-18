//! Mistake keys, as `mistakes.py` counts them: each mistake the Notes pass finds gets a short
//! stable key, reused across sessions, so the same mistake adds up instead of being counted as
//! new. Counts come from the session notes on disk, never from a store: deleting a note lowers
//! them.

use std::collections::{HashMap, HashSet};

use super::paths::slugify;
use super::session::SessionMeta;

/// In how many sessions a key recurs before it counts as recurring.
pub const RECURRING_SESSIONS: i64 = 3;

/// The examples a count keeps: the latest.
const EXAMPLES: usize = 3;

/// A key's count: in how many sessions, its latest label and a few examples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCount {
    pub key: String,
    pub label: String,
    pub sessions: i64,
    pub examples: Vec<String>,
}

/// `key_counts`: distinct sessions per key, the label from the latest session, a few examples;
/// the most frequent first, then by key.
#[must_use]
pub fn key_counts(metas: &[SessionMeta]) -> Vec<KeyCount> {
    let mut ordered: Vec<&SessionMeta> = metas.iter().collect();
    ordered.sort_by_key(|meta| meta.started);
    // Python's dicts: each key's count, latest label and examples, by its place in `keys`.
    let mut places: HashMap<&str, usize> = HashMap::new();
    let mut keys: Vec<&str> = Vec::new();
    let mut counts: Vec<i64> = Vec::new();
    let mut labels: Vec<&str> = Vec::new();
    let mut examples: Vec<Vec<&str>> = Vec::new();
    for meta in ordered {
        let mut seen: HashSet<&str> = HashSet::new();
        for mistake in &meta.mistakes {
            let place = *places.entry(mistake.key.as_str()).or_insert_with(|| {
                keys.push(&mistake.key);
                counts.push(0);
                labels.push(&mistake.label);
                examples.push(Vec::new());
                keys.len() - 1
            });
            if seen.insert(&mistake.key) {
                counts[place] += 1;
            }
            labels[place] = &mistake.label;
            let known = &mut examples[place];
            for example in &mistake.examples {
                if !known.contains(&example.as_str()) {
                    known.push(example);
                }
            }
        }
    }
    let mut result: Vec<KeyCount> = keys
        .iter()
        .enumerate()
        .map(|(place, key)| {
            let kept = &examples[place];
            KeyCount {
                key: (*key).to_owned(),
                label: labels[place].to_owned(),
                sessions: counts[place],
                examples: kept[kept.len().saturating_sub(EXAMPLES)..]
                    .iter()
                    .map(|example| (*example).to_owned())
                    .collect(),
            }
        })
        .collect();
    result.sort_by(|a, b| b.sessions.cmp(&a.sessions).then_with(|| a.key.cmp(&b.key)));
    result
}

/// `recurring`: the counts of keys seen in [`RECURRING_SESSIONS`] sessions or more.
#[must_use]
pub fn recurring(counts: &[KeyCount]) -> Vec<KeyCount> {
    counts
        .iter()
        .filter(|count| count.sessions >= RECURRING_SESSIONS)
        .cloned()
        .collect()
}

/// `normalise_key`: a model's key as a slug. Known keys are slugs already, so one the model
/// reused comes back unchanged and keeps adding up; `known` is what the prompt showed it.
#[must_use]
pub fn normalise_key(raw: &str, _known: &[String]) -> String {
    slugify(raw, "mistake")
}
