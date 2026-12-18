//! Search by name and by content, ignoring case and accents, as `search.py` does it. The text is
//! folded character by character, keeping where each folded character came from, so a match
//! found in the folded text is shown with the note's own characters around it (a letter such as
//! `ß` folds to two).

use std::collections::HashMap;

use crate::domain::notebook::paths::RelPath;
use crate::pystr::{casefold, strip, without_marks_nfkd};

/// Folded characters a query needs before anything is searched.
pub const MIN_QUERY: usize = 2;

const LIMIT: usize = 50;
const PER_NOTE: usize = 2;
const WIDTH: usize = 120;

/// A note found: `snippets` are `(before, match, after)`, each as the note wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub title: String,
    pub name_match: bool,
    pub snippets: Vec<(String, String, String)>,
}

fn fold_char(c: char) -> String {
    if c.is_ascii() {
        // NFKD leaves ASCII alone and marks none of it; its case folds to lower case.
        return c.to_ascii_lowercase().to_string();
    }
    let mut buffer = [0; 4];
    casefold(&without_marks_nfkd(c.encode_utf8(&mut buffer)))
}

/// `fold`: `text` without case or accents: `Guía` → `guia`, `Straße` → `strasse`.
#[must_use]
pub fn fold(text: &str) -> String {
    casefold(&without_marks_nfkd(text))
}

/// The folded text, with the byte where each of its characters starts (and its length at the
/// end), so a character index finds its byte and back.
struct Folded {
    text: String,
    starts: Vec<usize>,
}

impl Folded {
    /// `folded.find(query, from)`, `from` and the answer in characters; linear, as Python's.
    fn find(&self, query: &str, from: usize) -> Option<usize> {
        let start = *self.starts.get(from)?;
        let at = self.text[start..].find(query)? + start;
        self.starts.binary_search(&at).ok()
    }
}

fn text_of(chars: &[char]) -> String {
    chars.iter().collect()
}

/// `_snippets`: up to [`PER_NOTE`] matches, each with about [`WIDTH`] characters around it.
fn snippets(query: &str, text: &str) -> Vec<(String, String, String)> {
    let text: Vec<char> = text.chars().collect();
    let mut folded = Folded {
        text: String::with_capacity(text.len()),
        starts: Vec::with_capacity(text.len() + 1),
    };
    let mut origins: Vec<usize> = Vec::with_capacity(text.len());
    for (index, &c) in text.iter().enumerate() {
        for piece in fold_char(c).chars() {
            folded.starts.push(folded.text.len());
            folded.text.push(piece);
            origins.push(index);
        }
    }
    folded.starts.push(folded.text.len());
    let length = query.chars().count();
    let side = WIDTH / 2;
    let mut found = Vec::new();
    let mut start = folded.find(query, 0);
    while let Some(at) = start {
        if found.len() >= PER_NOTE {
            break;
        }
        let first = origins[at];
        let mut last = origins[at + length - 1] + 1;
        while last < text.len() && fold_char(text[last]).is_empty() {
            last += 1;
        }
        let before = &text[first.saturating_sub(side)..first];
        let after = &text[last..(last + side).min(text.len())];
        found.push((text_of(before), text_of(&text[first..last]), text_of(after)));
        // `bisect_left(origins, last + side)`.
        let next = origins.partition_point(|&origin| origin < last + side);
        start = folded.find(query, next);
    }
    found
}

/// `search`: notes (`(path, title, text)`) whose title or file name holds `query` come first,
/// then those whose text does; at most 50, each with up to 2 snippets of about 120 characters.
/// `folded` holds the notes' texts already folded, by path: a note whose folded text lacks the
/// query is passed over without the per-character work.
#[must_use]
#[allow(
    clippy::implicit_hasher,
    reason = "callers pass `None` most of the time, which a generic hasher cannot infer"
)]
pub fn search(
    query: &str,
    notes: &[(String, String, String)],
    folded: Option<&HashMap<String, String>>,
) -> Vec<Hit> {
    let wanted = fold(strip(query));
    if wanted.chars().count() < MIN_QUERY {
        return Vec::new();
    }
    let mut by_name = Vec::new();
    let mut by_text = Vec::new();
    for (path, title, text) in notes {
        let name_match =
            fold(title).contains(&wanted) || fold(RelPath::new(path).stem()).contains(&wanted);
        let found = match folded.and_then(|folded| folded.get(path)) {
            Some(haystack) => haystack.contains(&wanted),
            None => fold(text).contains(&wanted),
        };
        let snippets = if found {
            snippets(&wanted, text)
        } else {
            Vec::new()
        };
        if name_match {
            by_name.push(Hit {
                path: path.clone(),
                title: title.clone(),
                name_match: true,
                snippets,
            });
        } else if !snippets.is_empty() {
            by_text.push(Hit {
                path: path.clone(),
                title: title.clone(),
                name_match: false,
                snippets,
            });
        }
    }
    by_name.extend(by_text);
    by_name.truncate(LIMIT);
    by_name
}
