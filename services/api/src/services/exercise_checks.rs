//! Checking the exercises the learner filled in, as `exercise_checks.py` does it for the
//! note-taker's Notes pass, its check jobs and the library's "Check answers": which recorded
//! items hold an answer, which are exact matches the code can grade, and writing verdicts only
//! under the answer that was judged. A verdict is never written twice: an item already followed
//! by a verdict line counts as judged, whoever wrote it.

use std::collections::{HashMap, HashSet};

use vt_contracts::library::Verdict;

use crate::domain::notebook::exercises::{
    ExerciseVerdict, FilledItem, answer_matches, filled_items, write_verdicts,
};
use crate::domain::notebook::paths::RelPath;
use crate::domain::notebook::state::{ExerciseItemRecord, NotebookState};
use crate::ports::notebook::{Expected, FolderError, FolderStore};

/// Each value once, in the order first seen.
fn first_seen<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    values.filter(|value| seen.insert(*value)).collect()
}

/// Recorded, unjudged items the learner filled in: those a model must judge, and those the code
/// matched exactly. With `path`, only that file is read.
///
/// # Errors
/// The store's.
pub async fn filled(
    store: &dyn FolderStore,
    state: &NotebookState,
    path: Option<&RelPath>,
) -> Result<(Vec<FilledItem>, Vec<(FilledItem, ExerciseVerdict)>), FolderError> {
    let mut to_judge = Vec::new();
    let mut matched = Vec::new();
    let paths: Vec<String> = match path {
        Some(path) => vec![path.to_string()],
        None => first_seen(
            state
                .items
                .iter()
                .filter(|item| item.verdict.is_none())
                .map(|item| item.path.as_str()),
        )
        .into_iter()
        .map(str::to_owned)
        .collect(),
    };
    for file in paths {
        let records: Vec<ExerciseItemRecord> = state
            .items
            .iter()
            .filter(|item| item.path == file)
            .cloned()
            .collect();
        if !records.iter().any(|item| item.verdict.is_none()) {
            continue;
        }
        let Some(read) = store.read(&RelPath::new(&file)).await? else {
            continue;
        };
        for item in filled_items(&read.text, &records) {
            if answer_matches(&item.answer, &item.record.answers) {
                let verdict = ExerciseVerdict {
                    item_id: item.record.id.clone(),
                    correct: true,
                    explanation: String::new(),
                };
                matched.push((item, verdict));
            } else {
                to_judge.push(item);
            }
        }
    }
    Ok((to_judge, matched))
}

/// `_guarded`: read, change, write only if nobody wrote in between (once more if someone did);
/// `apply` answering `None` leaves the file alone.
async fn guarded(
    store: &dyn FolderStore,
    path: &RelPath,
    mut apply: impl FnMut(Option<&str>) -> Option<String> + Send,
) -> Result<bool, FolderError> {
    for _ in 0..2 {
        let read = store.read(path).await?;
        let Some(text) = apply(read.as_ref().map(|read| read.text.as_str())) else {
            return Ok(false);
        };
        let expected = read.map_or(Expected::Absent, |read| Expected::Stamp(read.stamp));
        if store.write_if_unchanged(path, &text, expected).await? {
            return Ok(true);
        }
    }
    tracing::warn!("{path} kept changing while its verdicts were written; left alone");
    Ok(false)
}

/// Writes each verdict under its item, only while the item still holds the answer that was
/// judged and has no verdict line yet; the verdicts actually written, by item id.
///
/// # Errors
/// The store's: the files before the failing one keep their verdicts.
pub async fn write_verdicts_guarded(
    store: &dyn FolderStore,
    verdicts: &[(FilledItem, ExerciseVerdict)],
) -> Result<HashMap<String, Verdict>, FolderError> {
    let mut judged = HashMap::new();
    for path in first_seen(verdicts.iter().map(|(item, _)| item.record.path.as_str())) {
        let mine: Vec<&(FilledItem, ExerciseVerdict)> = verdicts
            .iter()
            .filter(|(item, _)| item.record.path == path)
            .collect();
        let mut kept: Vec<(FilledItem, ExerciseVerdict)> = Vec::new();
        let mark = |text: Option<&str>| -> Option<String> {
            kept.clear();
            let text = text?;
            let records: Vec<ExerciseItemRecord> =
                mine.iter().map(|(item, _)| item.record.clone()).collect();
            let now: HashMap<String, String> = filled_items(text, &records)
                .into_iter()
                .map(|item| (item.record.id, item.answer))
                .collect();
            kept.extend(
                mine.iter()
                    .filter(|(item, _)| now.get(&item.record.id) == Some(&item.answer))
                    .map(|pair| (*pair).clone()),
            );
            (!kept.is_empty()).then(|| write_verdicts(text, &kept))
        };
        if guarded(store, &RelPath::new(path), mark).await? {
            for (item, verdict) in &kept {
                let verdict = if verdict.correct {
                    Verdict::Right
                } else {
                    Verdict::Wrong
                };
                judged.insert(item.record.id.clone(), verdict);
            }
        }
    }
    Ok(judged)
}

/// The state with the verdicts written, on the items still waiting for one.
#[must_use]
pub fn with_verdicts<S: std::hash::BuildHasher>(
    mut state: NotebookState,
    judged: &HashMap<String, Verdict, S>,
) -> NotebookState {
    for item in &mut state.items {
        if item.verdict.is_none()
            && let Some(verdict) = judged.get(&item.id)
        {
            item.verdict = Some(*verdict);
        }
    }
    state
}
