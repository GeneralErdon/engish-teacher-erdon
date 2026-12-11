//! The note-taker's records after the learner renames something it made, as `records.py` keeps
//! them.

use crate::domain::notebook::paths::RelPath;
use crate::domain::notebook::state::NotebookState;

/// `_moved_path`: `path` after `source` became `target`, or `None` when the move does not touch
/// it.
fn moved_path(path: &str, source: &RelPath, target: &RelPath) -> Option<String> {
    let current = RelPath::new(path);
    if current == *source {
        return Some(target.to_string());
    }
    if current.is_within(source) {
        let rest = current.relative_to(source).ok()?;
        return Some(target.join(rest.as_str()).to_string());
    }
    None
}

/// `moved`: the state with the files it created, and their exercise items, at their new paths:
/// the file `source` itself, or everything under the folder `source`; `None` when nothing
/// changes.
#[must_use]
pub fn moved(state: &NotebookState, source: &RelPath, target: &RelPath) -> Option<NotebookState> {
    let mut next = state.clone();
    for record in &mut next.created {
        if let Some(path) = moved_path(&record.path, source, target) {
            record.path = path;
        }
    }
    for item in &mut next.items {
        if let Some(path) = moved_path(&item.path, source, target) {
            item.path = path;
        }
    }
    (next.created != state.created || next.items != state.items).then_some(next)
}
