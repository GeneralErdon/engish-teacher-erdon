//! What a note is and how it is called, as `notes.py` has it: its version, its kind and its
//! title.

use vt_contracts::library::NoteKind;

use crate::domain::notebook::frontmatter::Meta;
use crate::domain::notebook::paths::{EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE, RelPath};
use crate::pystr::{splitlines, strip};
use crate::pyyaml::Value;

/// `version_of`: a file's version, from its stamp: any write changes it.
#[must_use]
pub fn version_of(mtime_ns: i128, size: u64) -> String {
    format!("{mtime_ns}-{size}")
}

/// `properties.get(key) if properties else None`: an empty front matter has nothing.
fn property<'a>(properties: Option<&'a Meta>, key: &str) -> Option<&'a Value> {
    properties?
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

/// `note_kind`: `progress` for the folder's own `progress.md`; else the front matter's `type`
/// (session, exercises, guide); else the agent's folder it sits in; else a plain note.
#[must_use]
pub fn note_kind(path: &RelPath, properties: Option<&Meta>) -> NoteKind {
    if *path == RelPath::new(PROGRESS_FILE) {
        return NoteKind::Progress;
    }
    if let Some(Value::Str(declared)) = property(properties, "type") {
        match declared.as_str() {
            "session" => return NoteKind::Session,
            "exercises" => return NoteKind::Exercises,
            "guide" => return NoteKind::Guide,
            _ => {}
        }
    }
    match path.parts().first() {
        Some(&first) if first == EXERCISES_DIR => NoteKind::Exercises,
        Some(&first) if first == GUIDES_DIR => NoteKind::Guide,
        _ => NoteKind::Note,
    }
}

/// `note_title`: the front matter's `title`, else the body's first `# ` heading, else the file
/// name.
#[must_use]
pub fn note_title(path: &RelPath, properties: Option<&Meta>, body: &str) -> String {
    if let Some(Value::Str(title)) = property(properties, "title") {
        let title = strip(title);
        if !title.is_empty() {
            return title.to_owned();
        }
    }
    for line in splitlines(body, false) {
        if let Some(rest) = line.strip_prefix("# ") {
            let heading = strip(rest);
            if !heading.is_empty() {
                return heading.to_owned();
            }
        }
    }
    path.stem().to_owned()
}
