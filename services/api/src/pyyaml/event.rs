//! PyYAML's events (`events.py`), as the composer reads them.

use super::YamlError;

/// A position in the text: 0-based, `index` counting characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mark {
    pub index: u64,
    pub line: u64,
    pub column: u64,
}

/// A scalar's style: PyYAML's `style`, `''` for plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
    /// None given (libyaml's `ANY`).
    Unset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    StreamStart,
    StreamEnd,
    DocumentStart {
        explicit: bool,
        version: Option<(u32, u32)>,
    },
    DocumentEnd,
    Alias {
        anchor: String,
    },
    Scalar {
        anchor: Option<String>,
        tag: Option<String>,
        /// Whether the tag may be left out: for the plain style, and for the others.
        implicit: (bool, bool),
        value: String,
        style: ScalarStyle,
    },
    SequenceStart {
        anchor: Option<String>,
        tag: Option<String>,
        implicit: bool,
        flow: bool,
    },
    SequenceEnd,
    MappingStart {
        anchor: Option<String>,
        tag: Option<String>,
        implicit: bool,
        flow: bool,
    },
    MappingEnd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    pub start: Mark,
    pub end: Mark,
    /// A node's tag `CParser` could not decode: its `UnicodeDecodeError`, which it raises as it
    /// composes the node, after its duplicate-anchor check. The tag itself is then `None`.
    pub undecoded: Option<YamlError>,
}
