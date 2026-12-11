//! `yaml.load(text, Loader=yaml.CSafeLoader)`: libyaml 0.2.5's events, PyYAML's composer and
//! its `SafeConstructor`.

use vt_libyaml_events::{RawError, RawEvent, RawKind, RawMark, RawScalarStyle};

use super::compose::compose;
use super::construct::construct;
use super::event::{Event, EventKind, Mark, ScalarStyle};
use super::{ErrorKind, Value, YamlError};

fn mark(mark: RawMark) -> Mark {
    Mark {
        index: mark.index,
        line: mark.line,
        column: mark.column,
    }
}

/// A libyaml event as `CParser` turns it into PyYAML's.
fn event(raw: RawEvent) -> Event {
    let kind = match raw.kind {
        RawKind::StreamStart => EventKind::StreamStart,
        RawKind::StreamEnd => EventKind::StreamEnd,
        RawKind::DocumentStart => EventKind::DocumentStart {
            explicit: !raw.document_implicit,
            version: raw.version.map(|(major, minor)| {
                (
                    u32::try_from(major).unwrap_or(0),
                    u32::try_from(minor).unwrap_or(0),
                )
            }),
        },
        RawKind::DocumentEnd => EventKind::DocumentEnd,
        RawKind::Alias => EventKind::Alias {
            anchor: raw.anchor.unwrap_or_default(),
        },
        RawKind::Scalar => EventKind::Scalar {
            anchor: raw.anchor,
            tag: raw.tag,
            implicit: (raw.plain_implicit, raw.quoted_implicit),
            value: raw.value,
            style: match raw.scalar_style {
                RawScalarStyle::Plain => ScalarStyle::Plain,
                RawScalarStyle::SingleQuoted => ScalarStyle::SingleQuoted,
                RawScalarStyle::DoubleQuoted => ScalarStyle::DoubleQuoted,
                RawScalarStyle::Literal => ScalarStyle::Literal,
                RawScalarStyle::Folded => ScalarStyle::Folded,
                RawScalarStyle::Any => ScalarStyle::Unset,
            },
        },
        RawKind::SequenceStart => EventKind::SequenceStart {
            anchor: raw.anchor,
            tag: raw.tag,
            implicit: raw.implicit,
            flow: raw.flow,
        },
        RawKind::SequenceEnd => EventKind::SequenceEnd,
        RawKind::MappingStart => EventKind::MappingStart {
            anchor: raw.anchor,
            tag: raw.tag,
            implicit: raw.implicit,
            flow: raw.flow,
        },
        RawKind::MappingEnd => EventKind::MappingEnd,
    };
    Event {
        kind,
        start: mark(raw.start),
        end: mark(raw.end),
    }
}

/// libyaml's refusal as `CParser` raises it: a scanner or parser error with its problem and
/// context and their marks; a reader error (an encoding error, a control character) with
/// neither, as it is no `MarkedYAMLError`.
fn error(raw: RawError) -> YamlError {
    if raw.reader {
        return YamlError {
            problem: None,
            problem_mark: None,
            context: None,
            context_mark: None,
            kind: ErrorKind::Yaml,
        };
    }
    let context_mark = raw.context.is_some().then(|| mark(raw.context_mark));
    let problem_mark = raw.problem.is_some().then(|| mark(raw.problem_mark));
    YamlError {
        problem: raw.problem,
        problem_mark,
        context: raw.context,
        context_mark,
        kind: ErrorKind::Yaml,
    }
}

/// The events libyaml reads, one at a time, ending with its error if it stops at one.
fn stream(source: &str) -> impl Iterator<Item = Result<Event, YamlError>> {
    let raw = vt_libyaml_events::events(source);
    raw.events
        .into_iter()
        .map(|raw| Ok(event(raw)))
        .chain(raw.error.map(|raw| Err(error(raw))))
}

/// libyaml's events for `source`, as PyYAML's.
///
/// # Errors
/// libyaml's refusal.
pub fn events(source: &str) -> Result<Vec<Event>, YamlError> {
    stream(source).collect()
}

/// `yaml.load(source, Loader=yaml.CSafeLoader)`: `None` for an empty stream.
///
/// # Errors
/// A `YAMLError` (`ErrorKind::Yaml`): libyaml's, the composer's or the constructor's; or an
/// exception Python let escape (`ErrorKind::Escape`).
pub fn load(source: &str) -> Result<Value, YamlError> {
    let mut events = stream(source);
    match compose(&mut events)? {
        Some(document) => construct(&document),
        None => Ok(Value::Null),
    }
}
