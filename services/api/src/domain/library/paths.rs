//! Paths the library may reach, new names, the note-taker's protected places and trash names,
//! as `paths.py` has them. A library path is relative and POSIX, with no empty segment, no `..`,
//! no NUL or backslash and no segment starting with a dot: `.tutor/`, `.trash/`, `.obsidian/`
//! and the like are never reached through the library.

use std::collections::HashSet;
use std::fmt;

use vt_contracts::library::EntryKind;
use vt_contracts::python::{points, string_repr};

use crate::domain::notebook::paths::{
    EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE, RelPath, SESSIONS_DIR,
};
use crate::pystr::strip;

pub const PROTECTED_REASON: &str = "The note-taker keeps this here.";
pub const NAME_MAX: usize = 120;
pub const PATH_MAX: usize = 1024;
pub const TRASH_DIR: &str = ".trash";
pub const NOTE_SUFFIX: &str = ".md";

/// A path or name the library refuses; the message is the `422`'s detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPathError(pub String);

impl fmt::Display for LibraryPathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LibraryPathError {}

fn refused(message: String) -> LibraryPathError {
    LibraryPathError(message)
}

/// `%r` of a text.
fn repr(text: &str) -> String {
    string_repr(&points(text))
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| u32::from(c) < 0x20 || c == '\u{7f}')
}

fn check_segment(segment: &str, shown: &str) -> Result<(), LibraryPathError> {
    if segment.trim_matches(' ').is_empty() {
        return Err(refused(format!("{} has an empty part.", repr(shown))));
    }
    if segment == ".." {
        return Err(refused(format!(
            "{} leads out of the learning folder.",
            repr(shown)
        )));
    }
    if segment.starts_with('.') {
        return Err(refused(format!(
            "{} names a hidden entry; names cannot start with a dot.",
            repr(shown)
        )));
    }
    Ok(())
}

/// `library_path(raw, note=…)`: `raw` as a path inside the learning folder, refused when it would
/// leave the folder or reach a hidden entry; `note` also requires a Markdown file name.
///
/// # Errors
/// [`LibraryPathError`], with Python's message.
pub fn library_path(raw: &str, note: bool) -> Result<RelPath, LibraryPathError> {
    if raw.is_empty() {
        return Err(refused("The path is empty.".to_owned()));
    }
    if raw.chars().count() > PATH_MAX {
        return Err(refused(format!(
            "The path is longer than {PATH_MAX} characters."
        )));
    }
    if raw.contains('\\') || has_control(raw) {
        return Err(refused(format!(
            "{} holds a character a path cannot have.",
            repr(raw)
        )));
    }
    if raw.starts_with('/') {
        return Err(refused(format!(
            "{} must be relative to the learning folder.",
            repr(raw)
        )));
    }
    for segment in raw.split('/') {
        check_segment(segment, raw)?;
    }
    let path = RelPath::new(raw);
    if note && path.suffix() != NOTE_SUFFIX {
        return Err(refused(format!(
            "{} is not a Markdown note (.md).",
            repr(raw)
        )));
    }
    Ok(path)
}

/// `note_name`: a new note's file name: trimmed, `.md` added when missing, one name of at most
/// [`NAME_MAX`] characters.
///
/// # Errors
/// [`LibraryPathError`], with Python's message.
pub fn note_name(name: &str) -> Result<String, LibraryPathError> {
    let mut trimmed = strip(name).to_owned();
    if trimmed.is_empty() {
        return Err(refused("The name is empty.".to_owned()));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || has_control(&trimmed) {
        return Err(refused(
            "A name cannot hold a slash, a backslash or a control character.".to_owned(),
        ));
    }
    if trimmed.starts_with('.') {
        return Err(refused("A name cannot start with a dot.".to_owned()));
    }
    if !trimmed.ends_with(NOTE_SUFFIX) {
        trimmed.push_str(NOTE_SUFFIX);
    }
    if trimmed.chars().count() > NAME_MAX {
        return Err(refused(format!(
            "The name is longer than {NAME_MAX} characters."
        )));
    }
    Ok(trimmed)
}

/// `protection`: why renaming and deleting `path` are refused (`None`: allowed). The note-taker
/// finds its material by fixed paths: its folders, `progress.md`, and exercise files named by
/// key.
#[must_use]
pub fn protection(path: &RelPath, kind: EntryKind) -> (Option<&'static str>, Option<&'static str>) {
    let fixed = [SESSIONS_DIR, EXERCISES_DIR, GUIDES_DIR]
        .iter()
        .any(|folder| *path == RelPath::new(folder));
    if (kind == EntryKind::Folder && fixed)
        || (kind == EntryKind::File && *path == RelPath::new(PROGRESS_FILE))
    {
        return (Some(PROTECTED_REASON), Some(PROTECTED_REASON));
    }
    if kind == EntryKind::File && path.parent() == RelPath::new(EXERCISES_DIR) {
        return (Some(PROTECTED_REASON), None);
    }
    (None, None)
}

/// `trash_target`: where a deleted entry goes: `.trash/<its path>`, numbered ` 2`, ` 3`… (before a
/// file's extension, at the end of a folder's name) while that is `taken`.
#[must_use]
pub fn trash_target<S: std::hash::BuildHasher>(
    path: &RelPath,
    kind: EntryKind,
    taken: &HashSet<String, S>,
) -> RelPath {
    let target = RelPath::new(TRASH_DIR).join(path.as_str());
    if !taken.contains(target.as_str()) {
        return target;
    }
    let (stem, suffix) = if kind == EntryKind::File {
        (target.stem().to_owned(), target.suffix().to_owned())
    } else {
        (target.name().to_owned(), String::new())
    };
    let mut number = 2_u64;
    loop {
        // Only a path with no name fails here (Python's `ValueError`); `library_path` refuses
        // those.
        let Ok(candidate) = target.with_name(&format!("{stem} {number}{suffix}")) else {
            return target;
        };
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
        number += 1;
    }
}
