//! YAML as the Python api read and wrote it: `frontmatter._safe_load` and `safe_dump`. Values are
//! the Python objects PyYAML 6.0.3's `SafeConstructor` builds ([`Value`]); texts are read through
//! libyaml 0.2.5's events ([`libyaml`]), composed and constructed as PyYAML does, with pure
//! PyYAML's messages.

pub mod compose;
pub mod construct;
pub mod emit;
pub mod event;
pub mod libyaml;
pub mod load;
pub(crate) mod numbers;
pub mod pure;
pub mod resolve;
pub mod value;

pub use event::Mark;
pub use value::Value;

/// The tags `SafeConstructor` knows.
/// `str()` of Python's `RecursionError`.
pub(crate) const RECURSION: &str = "maximum recursion depth exceeded";

pub mod tags {
    pub const NULL: &str = "tag:yaml.org,2002:null";
    pub const BOOL: &str = "tag:yaml.org,2002:bool";
    pub const INT: &str = "tag:yaml.org,2002:int";
    pub const FLOAT: &str = "tag:yaml.org,2002:float";
    pub const BINARY: &str = "tag:yaml.org,2002:binary";
    pub const TIMESTAMP: &str = "tag:yaml.org,2002:timestamp";
    pub const OMAP: &str = "tag:yaml.org,2002:omap";
    pub const PAIRS: &str = "tag:yaml.org,2002:pairs";
    pub const SET: &str = "tag:yaml.org,2002:set";
    pub const STR: &str = "tag:yaml.org,2002:str";
    pub const SEQ: &str = "tag:yaml.org,2002:seq";
    pub const MAP: &str = "tag:yaml.org,2002:map";
    pub const MERGE: &str = "tag:yaml.org,2002:merge";
    pub const VALUE: &str = "tag:yaml.org,2002:value";
    pub const YAML: &str = "tag:yaml.org,2002:yaml";
}

/// Whether a refusal is a `YAMLError` or an exception Python let escape `_load`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// A `YAMLError`: libyaml refused the text, or the composer or constructor did. `safe_load`
    /// then reads the text again with pure PyYAML.
    Yaml,
    /// Python's `ValueError`, `KeyError`, `IndexError`, `AttributeError` or `TypeError` from a
    /// constructor, at the node's line: `problem` is its `str()`. It skips the fallback, as in
    /// Python, where it was a 500 (ruling).
    Escape,
}

/// A refusal, with PyYAML's `MarkedYAMLError` parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    pub problem: Option<String>,
    pub problem_mark: Option<Mark>,
    pub context: Option<String>,
    pub context_mark: Option<Mark>,
    pub kind: ErrorKind,
}

impl YamlError {
    /// A `YAMLError` with a problem at a mark and an optional context.
    #[must_use]
    pub fn marked(
        context: Option<(String, Mark)>,
        problem: impl Into<String>,
        problem_mark: Mark,
    ) -> Self {
        let (context, context_mark) = match context {
            Some((context, mark)) => (Some(context), Some(mark)),
            None => (None, None),
        };
        Self {
            problem: Some(problem.into()),
            problem_mark: Some(problem_mark),
            context,
            context_mark,
            kind: ErrorKind::Yaml,
        }
    }

    /// An exception Python let escape, at the node's mark.
    #[must_use]
    pub fn escape(text: impl Into<String>, mark: Mark) -> Self {
        Self {
            problem: Some(text.into()),
            problem_mark: Some(mark),
            context: None,
            context_mark: None,
            kind: ErrorKind::Escape,
        }
    }

    /// The 0-based line it names: the problem's mark, else the context's.
    #[must_use]
    pub fn line(&self) -> Option<u64> {
        self.problem_mark
            .or(self.context_mark)
            .map(|mark| mark.line)
    }
}

/// `bytes.decode('utf-8')`'s `UnicodeDecodeError` text, which CPython and Rust agree on: the
/// first invalid sequence, as its longest valid prefix.
pub(crate) fn utf8_error(bytes: &[u8], error: std::str::Utf8Error) -> String {
    let start = error.valid_up_to();
    let first = bytes.get(start).copied().unwrap_or(0);
    let (end, reason) = match error.error_len() {
        None => (bytes.len(), "unexpected end of data"),
        Some(length) if (0xc2..=0xf4).contains(&first) => {
            (start + length, "invalid continuation byte")
        }
        Some(length) => (start + length, "invalid start byte"),
    };
    if end.saturating_sub(start) <= 1 {
        format!("'utf-8' codec can't decode byte 0x{first:02x} in position {start}: {reason}")
    } else {
        format!(
            "'utf-8' codec can't decode bytes in position {start}-{}: {reason}",
            end - 1
        )
    }
}
