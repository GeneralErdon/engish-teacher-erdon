//! Where everything lives in the learning folder, as `paths.py` builds it. Every path the api
//! writes is built here, from fixed folder names and slugs, so model text never becomes a path
//! as it is.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;

use chrono::{DateTime, FixedOffset};

use crate::pystr::without_marks_nfkd;

/// A path as Python's `PurePosixPath` holds it: a root (`/`, or `//` exactly; three slashes or
/// more are `/`), then its parts, without empty or `.` ones; `..` stays. The empty path is `.`.
#[derive(Debug, Clone)]
pub struct RelPath {
    root: &'static str,
    parts: Vec<String>,
    text: String,
}

impl RelPath {
    /// `PurePosixPath(text)`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let root = if text.starts_with("//") && !text.starts_with("///") {
            "//"
        } else if text.starts_with('/') {
            "/"
        } else {
            ""
        };
        let parts = text
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_owned)
            .collect();
        Self::from_parts(root, parts)
    }

    fn from_parts(root: &'static str, parts: Vec<String>) -> Self {
        let mut text = root.to_owned();
        text.push_str(&parts.join("/"));
        if text.is_empty() {
            text.push('.');
        }
        Self { root, parts, text }
    }

    /// `/`, `//`, or `""` for a relative path.
    #[must_use]
    pub fn root(&self) -> &str {
        self.root
    }

    #[must_use]
    pub fn is_absolute(&self) -> bool {
        !self.root.is_empty()
    }

    /// `self / other`: `other` itself when it is absolute.
    #[must_use]
    pub fn join(&self, other: &str) -> Self {
        let other = Self::new(other);
        if other.is_absolute() {
            return other;
        }
        let mut parts = self.parts.clone();
        parts.extend(other.parts);
        Self::from_parts(self.root, parts)
    }

    /// `parent`: the path without its last part; `.` and a root are their own parent.
    #[must_use]
    pub fn parent(&self) -> Self {
        let mut parts = self.parts.clone();
        parts.pop();
        Self::from_parts(self.root, parts)
    }

    /// `name`: the last part, `""` for none.
    #[must_use]
    pub fn name(&self) -> &str {
        self.parts.last().map_or("", String::as_str)
    }

    /// `stem` (3.14): the name without its suffix, unless that leaves only dots.
    #[must_use]
    pub fn stem(&self) -> &str {
        let name = self.name();
        match name.rfind('.') {
            Some(at) if !name[..at].trim_start_matches('.').is_empty() => &name[..at],
            _ => name,
        }
    }

    /// `suffix` (3.14): from the last dot of the name without its leading dots.
    #[must_use]
    pub fn suffix(&self) -> &str {
        let name = self.name().trim_start_matches('.');
        name.rfind('.').map_or("", |at| &name[at..])
    }

    /// `with_name(name)`.
    ///
    /// # Errors
    /// Python's `ValueError` text: this path has no name, or `name` is not one part.
    pub fn with_name(&self, name: &str) -> Result<Self, String> {
        if name.is_empty() || name == "." || name.contains('/') {
            return Err(format!(
                "Invalid name {}",
                vt_contracts::python::string_repr(&vt_contracts::python::points(name))
            ));
        }
        if self.name().is_empty() {
            return Err(format!("{} has an empty name", self.repr()));
        }
        let mut parts = self.parts.clone();
        parts.pop();
        parts.push(name.to_owned());
        Ok(Self::from_parts(self.root, parts))
    }

    /// `parts`: the root first, when there is one.
    #[must_use]
    pub fn parts(&self) -> Vec<&str> {
        let mut parts = Vec::with_capacity(self.parts.len() + 1);
        if !self.root.is_empty() {
            parts.push(self.root);
        }
        parts.extend(self.parts.iter().map(String::as_str));
        parts
    }

    /// `other in self.parents`: `other` is a strict ancestor of this path.
    #[must_use]
    pub fn is_within(&self, other: &Self) -> bool {
        self.root == other.root
            && other.parts.len() < self.parts.len()
            && self.parts.starts_with(&other.parts)
    }

    /// `relative_to(other)`.
    ///
    /// # Errors
    /// Python's `ValueError` text, when this path is not `other` or under it.
    pub fn relative_to(&self, other: &Self) -> Result<Self, String> {
        if self.root == other.root && self.parts.starts_with(&other.parts) {
            return Ok(Self::from_parts(
                "",
                self.parts[other.parts.len()..].to_vec(),
            ));
        }
        Err(format!(
            "{} is not in the subpath of {}",
            vt_contracts::python::string_repr(&vt_contracts::python::points(&self.text)),
            vt_contracts::python::string_repr(&vt_contracts::python::points(&other.text))
        ))
    }

    /// `str(path)`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    fn repr(&self) -> String {
        format!(
            "PurePosixPath({})",
            vt_contracts::python::string_repr(&vt_contracts::python::points(&self.text))
        )
    }

    /// Python's sort key: `str(path).split('/')`.
    fn key(&self) -> std::str::Split<'_, char> {
        self.text.split('/')
    }
}

impl PartialEq for RelPath {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for RelPath {}

impl std::hash::Hash for RelPath {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.text.hash(state);
    }
}

impl PartialOrd for RelPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RelPath {
    /// Part by part, the root first, as Python sorts paths: `a/b < a b < a-b`.
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(other.key())
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

pub const SESSIONS_DIR: &str = "sessions";
pub const EXERCISES_DIR: &str = "exercises";
pub const GUIDES_DIR: &str = "guides";
pub const PROGRESS_FILE: &str = "progress.md";
pub const STATE_FILE: &str = ".tutor/state.json";
pub const SLUG_MAX: usize = 60;

/// `_slug`: accents folded off, lower case, every run of other characters a dash, at most
/// [`SLUG_MAX`] characters, no dash at either end.
fn slug(text: &str) -> String {
    let lower = without_marks_nfkd(text).to_lowercase();
    let mut dashed = String::with_capacity(lower.len());
    let mut in_run = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            dashed.push(c);
            in_run = false;
        } else if !in_run {
            dashed.push('-');
            in_run = true;
        }
    }
    let trimmed: String = dashed.trim_matches('-').chars().take(SLUG_MAX).collect();
    trimmed.trim_matches('-').to_owned()
}

/// `slugify(text, fallback=…)`: `[a-z0-9-]`, at most [`SLUG_MAX`] characters, never empty.
#[must_use]
pub fn slugify(text: &str, fallback: &str) -> String {
    let own = slug(text);
    if !own.is_empty() {
        return own;
    }
    let fallen = slug(fallback);
    if fallen.is_empty() {
        "untitled".to_owned()
    } else {
        fallen
    }
}

/// `session_path`: `sessions/YYYY-MM-DD-HHMM.md` in the start's own offset; `-2`, `-3`… while
/// `taken` (paths as `str()` gives them) holds it.
#[must_use]
pub fn session_path<S: std::hash::BuildHasher>(
    started: DateTime<FixedOffset>,
    taken: &HashSet<String, S>,
) -> RelPath {
    let stem = started.format("%Y-%m-%d-%H%M").to_string();
    let mut path = RelPath::new(SESSIONS_DIR).join(&format!("{stem}.md"));
    let mut number = 2_u64;
    while taken.contains(path.as_str()) {
        path = RelPath::new(SESSIONS_DIR).join(&format!("{stem}-{number}.md"));
        number += 1;
    }
    path
}

/// `exercises_path(key)`.
#[must_use]
pub fn exercises_path(key: &str) -> RelPath {
    RelPath::new(EXERCISES_DIR).join(&format!("{}.md", slugify(key, "untitled")))
}

/// `guide_path(category, slug)`.
#[must_use]
pub fn guide_path(category: &str, slug: &str) -> RelPath {
    RelPath::new(GUIDES_DIR)
        .join(&slugify(category, "untitled"))
        .join(&format!("{}.md", slugify(slug, "untitled")))
}
