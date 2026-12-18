//! YAML front matter: `---\n<yaml>---\n<body>`, as `frontmatter.py` reads and writes it. The
//! body is everything after the closing line, kept byte for byte. YAML is only read with
//! `_safe_load` and written with `_dump`, so model text is always a value, never YAML of its own.

use std::fmt;
use std::sync::Arc;

use crate::pystr::{splitlines, strip};
use crate::pyyaml::emit::{DEFAULT_WIDTH, EmitError, safe_dump};
use crate::pyyaml::load::safe_load;
use crate::pyyaml::{ErrorKind, Value, YamlError};

/// The line that opens and closes the front matter.
pub const FENCE: &str = "---";

/// The front matter's keys and values, in order, each key once.
pub type Meta = Vec<(String, Value)>;

/// `FrontMatterError`: the front matter is not a YAML mapping, or cannot be written. `line` is
/// the file's line (1-based), if known.
///
/// `escaped` marks an exception Python let past `_load` instead (ruling): not a
/// `FrontMatterError` there, so the api's callers, which catch only that, let it go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatterError {
    pub message: String,
    pub line: Option<u64>,
    pub escaped: bool,
}

impl FrontMatterError {
    fn new(message: impl Into<String>, line: Option<u64>) -> Self {
        Self {
            message: message.into(),
            line,
            escaped: false,
        }
    }

    fn unwritable(error: &EmitError) -> Self {
        Self::new(format!("The front matter cannot be written: {error}"), None)
    }
}

impl fmt::Display for FrontMatterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(formatter, "Line {line}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for FrontMatterError {}

/// `_load`'s reading of a refusal: a `YAMLError` as its problem and line, the line counted in
/// the file (after the opening fence); anything else as it escaped.
fn refused(error: YamlError) -> FrontMatterError {
    match error.kind {
        ErrorKind::Yaml => {
            let line = error.line().map(|line| line + 2);
            let message = error
                .problem
                .filter(|problem| !problem.is_empty())
                .unwrap_or_else(|| "the YAML could not be read".to_owned());
            FrontMatterError::new(message, line)
        }
        ErrorKind::Escape => FrontMatterError {
            message: error.problem.unwrap_or_default(),
            line: None,
            escaped: true,
        },
    }
}

/// `_parts`: the YAML and the body, or `None` when the text has no front matter.
fn parts(text: &str) -> Option<(&str, &str)> {
    let lines = splitlines(text, true);
    let first = lines.first()?;
    if first.trim_end_matches(['\r', '\n']) != FENCE {
        return None;
    }
    let mut offset = first.len();
    for line in lines.iter().skip(1) {
        let end = offset + line.len();
        if line.trim_end_matches(['\r', '\n']) == FENCE {
            return Some((&text[first.len()..offset], &text[end..]));
        }
        offset = end;
    }
    None
}

/// A loaded mapping's entries with `str()` keys: a later key printing the same replaces the
/// earlier one's value in its place.
fn meta_of(entries: &[(Value, Value)]) -> Meta {
    let mut meta = Dict::default();
    for (key, value) in entries {
        meta.set(key.py_str(), value.clone());
    }
    meta.entries
}

/// `_load`.
fn load(source: &str) -> Result<Meta, FrontMatterError> {
    match &safe_load(source).map_err(refused)? {
        Value::Null => Ok(Vec::new()),
        Value::Map(entries) => Ok(meta_of(entries)),
        _ => Err(FrontMatterError::new(
            "The front matter must be a list of `key: value` lines.",
            Some(2),
        )),
    }
}

/// `_dump`: nothing for no keys.
fn dump(meta: &[(String, Value)]) -> Result<String, FrontMatterError> {
    if meta.is_empty() {
        return Ok(String::new());
    }
    let mapping = Value::Map(Arc::new(
        meta.iter()
            .map(|(key, value)| (Value::Str(key.clone()), value.clone()))
            .collect(),
    ));
    safe_dump(&mapping, DEFAULT_WIDTH).map_err(|error| FrontMatterError::unwritable(&error))
}

/// A Python `dict` of strings: insertion order, each key once, found in constant time.
#[derive(Default)]
struct Dict {
    entries: Meta,
    places: std::collections::HashMap<String, usize>,
}

impl Dict {
    /// `dict[key] = value`: a known key keeps its place and takes the value.
    fn set(&mut self, key: String, value: Value) {
        if let Some(&place) = self.places.get(&key) {
            self.entries[place].1 = value;
        } else {
            self.places.insert(key.clone(), self.entries.len());
            self.entries.push((key, value));
        }
    }
}

/// `dict(pairs)`: each key once, in its first place, with its last value.
fn dict(pairs: &[(String, Value)]) -> Meta {
    let mut meta = Dict::default();
    for (key, value) in pairs {
        meta.set(key.clone(), value.clone());
    }
    meta.entries
}

/// `split_front_matter`: the mapping and the body. Text with no front matter is all body.
///
/// # Errors
/// [`FrontMatterError`], when the front matter is not a YAML mapping.
pub fn split_front_matter(text: &str) -> Result<(Meta, &str), FrontMatterError> {
    match parts(text) {
        None => Ok((Vec::new(), text)),
        Some((source, body)) => Ok((load(source)?, body)),
    }
}

/// `join_front_matter`.
///
/// # Errors
/// [`FrontMatterError`], when a value cannot be written.
pub fn join_front_matter(meta: &[(String, Value)], body: &str) -> Result<String, FrontMatterError> {
    Ok(format!("{FENCE}\n{}{FENCE}\n{body}", dump(&dict(meta))?))
}

/// `_is_key_line`: a top-level `key:` line. Indented lines, comments, blank lines and `- ` items
/// (which PyYAML writes at the key's own indentation) continue the key above.
fn is_key_line(line: &str) -> bool {
    !strip(line).is_empty() && !line.starts_with([' ', '\t', '#', '-'])
}

/// One of `_blocks`' cuts: its key (none for what comes before any key), its lines, and its
/// trailing comments and blank lines.
type Block = (Option<String>, String, String);

/// `_blocks`: `source` cut into blocks, the first being what comes before any key; `None` when
/// the cut cannot be trusted.
fn blocks(source: &str) -> Result<Option<Vec<Block>>, FrontMatterError> {
    let mut lines_of: Vec<Vec<&str>> = vec![Vec::new()];
    for line in splitlines(source, true) {
        if is_key_line(line) {
            lines_of.push(Vec::new());
        }
        if let Some(block) = lines_of.last_mut() {
            block.push(line);
        }
    }
    let mut cut: Vec<Block> = vec![(
        None,
        lines_of
            .first()
            .map(|lines| lines.concat())
            .unwrap_or_default(),
        String::new(),
    )];
    for lines in lines_of.iter().skip(1) {
        let mut tail = lines.len();
        while tail > 1
            && lines
                .get(tail - 1)
                .is_some_and(|line| strip(line).is_empty() || line.starts_with('#'))
        {
            tail -= 1;
        }
        let core = lines[..tail].concat();
        let loaded = match safe_load(&core) {
            Ok(loaded) => loaded,
            Err(error) if error.kind == ErrorKind::Yaml => return Ok(None),
            Err(error) => return Err(refused(error)),
        };
        let Value::Map(entries) = &loaded else {
            return Ok(None);
        };
        let [(key, _)] = entries.as_slice() else {
            return Ok(None);
        };
        cut.push((Some(key.py_str()), core, lines[tail..].concat()));
    }
    Ok(Some(cut))
}

/// `set_keys`: `text` with only these keys changed (new ones at the end). Every other line,
/// comments included, stays exactly as written, so the learner's own keys are never rewritten;
/// a layout the cut does not understand is rewritten whole.
///
/// # Errors
/// [`FrontMatterError`], when the front matter is broken or a value cannot be written.
pub fn set_keys(text: &str, updates: &[(String, Value)]) -> Result<String, FrontMatterError> {
    let updates = dict(updates);
    let Some((source, body)) = parts(text) else {
        return join_front_matter(&updates, text);
    };
    let meta = load(source)?;
    let blocks = blocks(source)?;
    let mut keys: Vec<&String> = blocks
        .iter()
        .flatten()
        .filter_map(|(key, _, _)| key.as_ref())
        .collect();
    let mut known: Vec<&String> = meta.iter().map(|(key, _)| key).collect();
    keys.sort();
    known.sort();
    let trusted = keys == known && keys.windows(2).all(|pair| pair[0] != pair[1]);
    let Some(blocks) = blocks.filter(|_| trusted) else {
        let mut merged = meta;
        merged.extend(updates);
        return join_front_matter(&merged, body);
    };
    let mut written = String::new();
    for (key, core, tail) in &blocks {
        let update = key
            .as_ref()
            .and_then(|key| updates.iter().find(|(name, _)| name == key));
        match update {
            Some(entry) => written.push_str(&dump(std::slice::from_ref(entry))?),
            None => written.push_str(core),
        }
        written.push_str(tail);
    }
    let added: Meta = updates
        .iter()
        .filter(|(key, _)| !meta.iter().any(|(known, _)| known == key))
        .cloned()
        .collect();
    if !written.is_empty() && !written.ends_with('\n') {
        written.push('\n');
    }
    Ok(format!(
        "{FENCE}\n{written}{}{FENCE}\n{body}",
        dump(&added)?
    ))
}
