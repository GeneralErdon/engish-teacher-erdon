//! The calls into unsafe-libyaml, whose API is C's: `unsafe fn`s over raw structs. Every block
//! says why it is sound. The parser and each event are freed on every path, by guards.
#![allow(unsafe_code)]

use std::ffi::CStr;
use std::marker::PhantomData;
use std::mem::MaybeUninit;

use unsafe_libyaml::{
    YAML_ALIAS_EVENT, YAML_DOCUMENT_END_EVENT, YAML_DOCUMENT_START_EVENT,
    YAML_DOUBLE_QUOTED_SCALAR_STYLE, YAML_FLOW_MAPPING_STYLE, YAML_FLOW_SEQUENCE_STYLE,
    YAML_FOLDED_SCALAR_STYLE, YAML_LITERAL_SCALAR_STYLE, YAML_MAPPING_END_EVENT,
    YAML_MAPPING_START_EVENT, YAML_PLAIN_SCALAR_STYLE, YAML_READER_ERROR, YAML_SCALAR_EVENT,
    YAML_SEQUENCE_END_EVENT, YAML_SEQUENCE_START_EVENT, YAML_SINGLE_QUOTED_SCALAR_STYLE,
    YAML_STREAM_END_EVENT, YAML_STREAM_START_EVENT, yaml_event_delete, yaml_event_t, yaml_mark_t,
    yaml_parser_delete, yaml_parser_initialize, yaml_parser_parse, yaml_parser_set_input_string,
    yaml_parser_t,
};

use crate::{Events, RawError, RawEvent, RawKind, RawMark, RawScalarStyle};

/// An initialised parser, deleted when dropped.
struct Parser(Box<MaybeUninit<yaml_parser_t>>);

impl Parser {
    fn new() -> Option<Self> {
        let mut parser = Box::new(MaybeUninit::<yaml_parser_t>::uninit());
        // SAFETY: `yaml_parser_initialize` fills the struct it is given (it zeroes it first);
        // the box is a valid, writable `yaml_parser_t`-sized allocation.
        let initialised = unsafe { yaml_parser_initialize(parser.as_mut_ptr()) };
        initialised.ok.then_some(Self(parser))
    }

    fn as_mut_ptr(&mut self) -> *mut yaml_parser_t {
        self.0.as_mut_ptr()
    }

    fn get(&self) -> &yaml_parser_t {
        // SAFETY: the parser was initialised in `new`, and is only deleted on drop.
        unsafe { self.0.assume_init_ref() }
    }
}

impl Drop for Parser {
    fn drop(&mut self) {
        // SAFETY: the parser was initialised in `new` and is deleted once, here.
        unsafe { yaml_parser_delete(self.0.as_mut_ptr()) };
    }
}

/// An event `yaml_parser_parse` filled, deleted when dropped.
struct Event(MaybeUninit<yaml_event_t>);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: an `Event` exists only after `yaml_parser_parse` succeeded and filled it; it is
        // deleted once, here.
        unsafe { yaml_event_delete(self.0.as_mut_ptr()) };
    }
}

fn mark(mark: yaml_mark_t) -> RawMark {
    RawMark {
        index: mark.index,
        line: mark.line,
        column: mark.column,
    }
}

/// A NUL-terminated string libyaml owns, copied; `None` for a null pointer.
///
/// # Safety
/// `text` is null or points to a NUL-terminated string that outlives the call.
unsafe fn text(text: *const u8) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a NUL-terminated string.
    let text = unsafe { CStr::from_ptr(text.cast()) };
    Some(String::from_utf8_lossy(text.to_bytes()).into_owned())
}

/// A NUL-terminated byte string libyaml owns, copied as bytes; `None` for a null pointer.
///
/// # Safety
/// `bytes` is null or points to a NUL-terminated string that outlives the call.
unsafe fn bytes(bytes: *const u8) -> Option<Vec<u8>> {
    if bytes.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(bytes.cast()) };
    Some(bytes.to_bytes().to_vec())
}

/// libyaml's events for `source`, read one at a time: the parser stops where its reader stops.
pub struct EventStream<'a> {
    /// `None` once the stream ended or failed.
    parser: Option<Parser>,
    /// The parser reads `source` through a pointer: the stream borrows it for as long.
    source: PhantomData<&'a [u8]>,
    /// The parser could not be made: one memory error, then nothing.
    unmade: bool,
}

impl<'a> EventStream<'a> {
    pub(crate) fn new(source: &'a [u8]) -> Self {
        let Some(mut parser) = Parser::new() else {
            return Self {
                parser: None,
                source: PhantomData,
                unmade: true,
            };
        };
        // SAFETY: the parser is initialised, and `source` outlives it: the stream borrows it for
        // `'a`, and the parser is dropped (deleted) with the stream or before. The parser stays
        // in its box, whose address libyaml keeps as its reader's data.
        unsafe {
            yaml_parser_set_input_string(parser.as_mut_ptr(), source.as_ptr(), source.len() as u64);
        }
        Self {
            parser: Some(parser),
            source: PhantomData,
            unmade: false,
        }
    }
}

impl Iterator for EventStream<'_> {
    type Item = Result<RawEvent, RawError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.unmade {
            self.unmade = false;
            return Some(Err(memory_error()));
        }
        let parser = self.parser.as_mut()?;
        let mut event = MaybeUninit::<yaml_event_t>::uninit();
        // SAFETY: the parser is initialised and its input set; `event` is writable memory of the
        // right size, which `yaml_parser_parse` fills (zeroing it first).
        let parsed = unsafe { yaml_parser_parse(parser.as_mut_ptr(), event.as_mut_ptr()) };
        if !parsed.ok {
            let failure = error(parser.get());
            self.parser = None;
            return Some(Err(failure));
        }
        let event = Event(event);
        // SAFETY: `yaml_parser_parse` succeeded, so the event is filled.
        let raw = unsafe { raw_event(event.0.assume_init_ref()) };
        drop(event);
        if raw
            .as_ref()
            .is_none_or(|raw| raw.kind == RawKind::StreamEnd)
        {
            self.parser = None;
        }
        raw.map(Ok)
    }
}

/// libyaml's events for `source`, up to its end or its first error.
pub(crate) fn parse(source: &[u8]) -> Events {
    let mut events = Vec::new();
    for item in EventStream::new(source) {
        match item {
            Ok(event) => events.push(event),
            Err(error) => {
                return Events {
                    events,
                    error: Some(error),
                };
            }
        }
    }
    Events {
        events,
        error: None,
    }
}

/// The event's fields; `None` for libyaml's empty event.
///
/// # Safety
/// `event` was filled by `yaml_parser_parse`: its union holds the variant its type names.
unsafe fn raw_event(event: &yaml_event_t) -> Option<RawEvent> {
    let mut raw = RawEvent {
        kind: RawKind::StreamStart,
        anchor: None,
        tag: None,
        value: String::new(),
        plain_implicit: false,
        quoted_implicit: false,
        implicit: false,
        scalar_style: RawScalarStyle::Any,
        flow: false,
        document_implicit: false,
        version: None,
        start: mark(event.start_mark),
        end: mark(event.end_mark),
    };
    // SAFETY (each arm): the union is read only through the variant the event's type names, and
    // its pointers are null or point into the event, which outlives this call.
    match event.type_ {
        YAML_STREAM_START_EVENT => raw.kind = RawKind::StreamStart,
        YAML_STREAM_END_EVENT => raw.kind = RawKind::StreamEnd,
        YAML_DOCUMENT_START_EVENT => {
            raw.kind = RawKind::DocumentStart;
            let start = unsafe { event.data.document_start };
            raw.document_implicit = start.implicit;
            if !start.version_directive.is_null() {
                let version = unsafe { *start.version_directive };
                raw.version = Some((version.major, version.minor));
            }
        }
        YAML_DOCUMENT_END_EVENT => {
            raw.kind = RawKind::DocumentEnd;
            raw.document_implicit = unsafe { event.data.document_end.implicit };
        }
        YAML_ALIAS_EVENT => {
            raw.kind = RawKind::Alias;
            raw.anchor = unsafe { text(event.data.alias.anchor) };
        }
        YAML_SCALAR_EVENT => {
            raw.kind = RawKind::Scalar;
            let scalar = unsafe { event.data.scalar };
            raw.anchor = unsafe { text(scalar.anchor) };
            raw.tag = unsafe { bytes(scalar.tag) };
            if !scalar.value.is_null() {
                let length = usize::try_from(scalar.length).unwrap_or(0);
                let bytes = unsafe { std::slice::from_raw_parts(scalar.value, length) };
                raw.value = String::from_utf8_lossy(bytes).into_owned();
            }
            raw.plain_implicit = scalar.plain_implicit;
            raw.quoted_implicit = scalar.quoted_implicit;
            raw.scalar_style = match scalar.style {
                YAML_PLAIN_SCALAR_STYLE => RawScalarStyle::Plain,
                YAML_SINGLE_QUOTED_SCALAR_STYLE => RawScalarStyle::SingleQuoted,
                YAML_DOUBLE_QUOTED_SCALAR_STYLE => RawScalarStyle::DoubleQuoted,
                YAML_LITERAL_SCALAR_STYLE => RawScalarStyle::Literal,
                YAML_FOLDED_SCALAR_STYLE => RawScalarStyle::Folded,
                _ => RawScalarStyle::Any,
            };
        }
        YAML_SEQUENCE_START_EVENT => {
            raw.kind = RawKind::SequenceStart;
            let start = unsafe { event.data.sequence_start };
            raw.anchor = unsafe { text(start.anchor) };
            raw.tag = unsafe { bytes(start.tag) };
            raw.implicit = start.implicit;
            raw.flow = start.style == YAML_FLOW_SEQUENCE_STYLE;
        }
        YAML_SEQUENCE_END_EVENT => raw.kind = RawKind::SequenceEnd,
        YAML_MAPPING_START_EVENT => {
            raw.kind = RawKind::MappingStart;
            let start = unsafe { event.data.mapping_start };
            raw.anchor = unsafe { text(start.anchor) };
            raw.tag = unsafe { bytes(start.tag) };
            raw.implicit = start.implicit;
            raw.flow = start.style == YAML_FLOW_MAPPING_STYLE;
        }
        YAML_MAPPING_END_EVENT => raw.kind = RawKind::MappingEnd,
        // libyaml's empty event, or (the enum is non-exhaustive) one libyaml 0.2.5 does not have.
        _ => return None,
    }
    Some(raw)
}

/// The parser's error fields, read through the public prefix of `yaml_parser_t`.
fn error(parser: &yaml_parser_t) -> RawError {
    // SAFETY: `problem` and `context` are null or point to static C strings libyaml sets.
    let problem = unsafe { text(parser.problem.cast()) };
    let context = unsafe { text(parser.context.cast()) };
    RawError {
        reader: parser.error == YAML_READER_ERROR,
        problem,
        problem_offset: parser.problem_offset,
        problem_value: parser.problem_value,
        problem_mark: mark(parser.problem_mark),
        context,
        context_mark: mark(parser.context_mark),
    }
}

fn memory_error() -> RawError {
    let nowhere = RawMark {
        index: 0,
        line: 0,
        column: 0,
    };
    RawError {
        reader: false,
        problem: Some("memory error".to_owned()),
        problem_offset: 0,
        problem_value: -1,
        problem_mark: nowhere,
        context: None,
        context_mark: nowhere,
    }
}
