//! libyaml 0.2.5's events for a text, as `PyYAML`'s `CParser` gets them from a `str`: the source
//! handed over as UTF-8 bytes, libyaml left to find the encoding (a leading byte order mark is
//! read and not counted).
//!
//! Every event up to the first error is returned, then the error: a reader that pulls one event
//! at a time sees them in the same order.

mod ffi;

/// A position in the source: 0-based, `index` counting characters (a CRLF counts two).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMark {
    pub index: u64,
    pub line: u64,
    pub column: u64,
}

/// What kind of event, as `yaml_event_type_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKind {
    StreamStart,
    StreamEnd,
    DocumentStart,
    DocumentEnd,
    Alias,
    Scalar,
    SequenceStart,
    SequenceEnd,
    MappingStart,
    MappingEnd,
}

/// A scalar's style, as `yaml_scalar_style_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawScalarStyle {
    Any,
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

/// One `yaml_event_t`, its strings decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "libyaml's event flags, as its struct has them"
)]
pub struct RawEvent {
    pub kind: RawKind,
    pub anchor: Option<String>,
    /// The tag's bytes: libyaml checks only the shape of the UTF-8 its `%`-escapes make, and
    /// PyYAML's `CParser` decodes them strictly.
    pub tag: Option<Vec<u8>>,
    /// A scalar's value.
    pub value: String,
    pub plain_implicit: bool,
    pub quoted_implicit: bool,
    /// A collection's tag is optional.
    pub implicit: bool,
    pub scalar_style: RawScalarStyle,
    /// A collection in flow style (`[…]`, `{…}`).
    pub flow: bool,
    /// A document's start or end marker is implicit.
    pub document_implicit: bool,
    /// A document's `%YAML` directive.
    pub version: Option<(i32, i32)>,
    pub start: RawMark,
    pub end: RawMark,
}

/// Why libyaml stopped: the parser's error fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawError {
    /// A reader error (the bytes cannot be read: an encoding error, a control character), as
    /// opposed to a scanner or parser error.
    pub reader: bool,
    pub problem: Option<String>,
    /// For a reader error: the byte offset and the offending value (-1 for none).
    pub problem_offset: u64,
    pub problem_value: i32,
    pub problem_mark: RawMark,
    pub context: Option<String>,
    pub context_mark: RawMark,
}

/// The events libyaml reads from `source`, and the error it stopped at, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Events {
    pub events: Vec<RawEvent>,
    pub error: Option<RawError>,
}

pub use ffi::EventStream;

/// libyaml 0.2.5's events for `source`, one at a time, as `CParser` asks for them: the stream
/// ends after `StreamEnd` or after its first error.
#[must_use]
pub fn stream(source: &str) -> EventStream<'_> {
    EventStream::new(source.as_bytes())
}

/// libyaml's events for `source`, every one up to the stream's end or the first error.
#[must_use]
pub fn events(source: &str) -> Events {
    ffi::parse(source.as_bytes())
}
