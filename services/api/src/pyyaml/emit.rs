//! YAML written as `frontmatter._dump` writes it: PyYAML 6.0.3's `SafeRepresenter`, its
//! `Serializer` with every alias ignored (`_PlainDumper`), and its `Emitter`, with
//! `allow_unicode`, no key sorting, block style, an indent of 2, `\n` and no document markers.

use std::fmt;
use std::fmt::Write as _;

use vt_contracts::python::float_repr;

use super::Value;
use super::resolve::resolve_scalar;
use super::tags;
use crate::pydatetime::date_isoformat;

/// `Emitter.best_width`'s default.
pub const DEFAULT_WIDTH: usize = 80;

/// The most nodes a dump writes, aliases expanded (ruling: Python hung on an alias bomb).
pub const MAX_EMIT_NODES: usize = 100_000;

/// The most scalar text a dump writes, aliases expanded: 16 MiB (ruling: a long string under
/// aliases is written once per alias, which the node count alone does not bound).
pub const MAX_EMIT_TEXT: usize = 16 * 1024 * 1024;

/// Why a value is not written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmitError {
    /// A value that holds itself (ruling: Python recursed until it raised), or, in the Notes
    /// pass's JSON-mode dump, bytes that are not UTF-8.
    Unrepresentable(String),
    /// More than [`MAX_EMIT_NODES`] nodes, or more than [`MAX_EMIT_TEXT`] bytes of scalar text,
    /// aliases expanded (ruling: Python hung).
    TooLarge,
}

impl fmt::Display for EmitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unrepresentable(what) => write!(formatter, "{what} cannot be written as YAML"),
            Self::TooLarge => formatter.write_str("the YAML would be too large"),
        }
    }
}

impl std::error::Error for EmitError {}

/// `yaml.dump(value, Dumper=_PlainDumper, sort_keys=False, allow_unicode=True, width=width)`.
///
/// # Errors
/// [`EmitError`], for a value `_dump` is not given, or one too large.
pub fn safe_dump(value: &Value, width: usize) -> Result<String, EmitError> {
    let events = serialize(value)?;
    let mut emitter = Emitter::new(width);
    for (at, _) in events.iter().enumerate() {
        emitter.handle(&events, at);
    }
    Ok(emitter.out)
}

/// The events the serializer emits; none has an anchor, and no collection is flow. A scalar's
/// style is chosen by the emitter, but binary data asks for a literal block.
#[derive(Debug, Clone)]
enum Event {
    StreamStart,
    StreamEnd,
    DocumentStart,
    DocumentEnd,
    Scalar {
        tag: &'static str,
        implicit: (bool, bool),
        value: String,
        literal: bool,
    },
    SequenceStart {
        tag: &'static str,
    },
    SequenceEnd,
    /// A set's mapping is the only one whose tag is not implicit.
    MappingStart {
        tag: &'static str,
        implicit: bool,
    },
    MappingEnd,
}

/// `represent_float`.
fn represent_float(float: f64) -> String {
    if float.is_nan() {
        ".nan".to_owned()
    } else if float == f64::INFINITY {
        ".inf".to_owned()
    } else if float == f64::NEG_INFINITY {
        "-.inf".to_owned()
    } else {
        let value = float_repr(float).to_lowercase();
        if !value.contains('.') && value.contains('e') {
            value.replacen('e', ".0e", 1)
        } else {
            value
        }
    }
}

/// `base64.encodebytes`: lines of 76 characters (57 bytes), each ending in a line feed.
fn encodebytes(bytes: &[u8]) -> String {
    use base64::Engine as _;
    let mut text = String::with_capacity(bytes.len() / 57 * 77 + 77);
    for chunk in bytes.chunks(57) {
        text.push_str(&base64::engine::general_purpose::STANDARD.encode(chunk));
        text.push('\n');
    }
    text
}

/// A scalar's tag and text, as `SafeRepresenter` represents it.
fn represent_scalar(value: &Value) -> Result<Option<(&'static str, String)>, EmitError> {
    Ok(Some(match value {
        Value::Null => (tags::NULL, "null".to_owned()),
        Value::Bool(truth) => (tags::BOOL, if *truth { "true" } else { "false" }.to_owned()),
        Value::Int(digits) => (tags::INT, digits.clone()),
        Value::Float(float) => (tags::FLOAT, represent_float(*float)),
        Value::Str(text) => (tags::STR, text.clone()),
        Value::Date(date) => (tags::TIMESTAMP, date_isoformat(*date)),
        Value::DateTime(datetime) => (tags::TIMESTAMP, datetime.isoformat(' ')),
        Value::Binary(bytes) => (tags::BINARY, encodebytes(bytes)),
        Value::Recursive => {
            return Err(EmitError::Unrepresentable(
                "a value that holds itself".to_owned(),
            ));
        }
        Value::Seq(_) | Value::Map(_) | Value::Set(_) | Value::Pairs(_) => return Ok(None),
    }))
}

/// The representer and the serializer: the value's events, depth first, on a stack of their
/// own.
fn serialize(root: &Value) -> Result<Vec<Event>, EmitError> {
    enum Work<'a> {
        Node(&'a Value),
        /// A pair of `!!omap` or `!!pairs`: a tuple, which `SafeRepresenter` writes as a list.
        Pair(&'a Value, &'a Value),
        /// A set's member's value: `None`.
        Null,
        End(Event),
    }
    let null = Value::Null;
    let mut events = vec![Event::StreamStart, Event::DocumentStart];
    let mut work = vec![Work::Node(root)];
    let mut nodes = 0_usize;
    let mut text_bytes = 0_usize;
    while let Some(item) = work.pop() {
        nodes += usize::from(!matches!(item, Work::End(_)));
        if nodes > MAX_EMIT_NODES {
            return Err(EmitError::TooLarge);
        }
        let value = match item {
            Work::End(event) => {
                events.push(event);
                continue;
            }
            Work::Pair(key, value) => {
                events.push(Event::SequenceStart { tag: tags::SEQ });
                work.push(Work::End(Event::SequenceEnd));
                work.push(Work::Node(value));
                work.push(Work::Node(key));
                continue;
            }
            Work::Null => &null,
            Work::Node(value) => value,
        };
        if let Some((tag, text)) = represent_scalar(value)? {
            text_bytes = text_bytes.saturating_add(text.len());
            if text_bytes > MAX_EMIT_TEXT {
                return Err(EmitError::TooLarge);
            }
            let implicit = (
                resolve_scalar(&text, (true, false)) == tag,
                resolve_scalar(&text, (false, true)) == tag,
            );
            events.push(Event::Scalar {
                tag,
                implicit,
                value: text,
                literal: tag == tags::BINARY,
            });
            continue;
        }
        match value {
            Value::Seq(items) => {
                events.push(Event::SequenceStart { tag: tags::SEQ });
                work.push(Work::End(Event::SequenceEnd));
                work.extend(items.iter().rev().map(Work::Node));
            }
            Value::Map(entries) => {
                events.push(Event::MappingStart {
                    tag: tags::MAP,
                    implicit: true,
                });
                work.push(Work::End(Event::MappingEnd));
                for (key, value) in entries.iter().rev() {
                    work.push(Work::Node(value));
                    work.push(Work::Node(key));
                }
            }
            // `represent_set`: a mapping of each member to `None`, tagged `!!set`.
            Value::Set(members) => {
                events.push(Event::MappingStart {
                    tag: tags::SET,
                    implicit: false,
                });
                work.push(Work::End(Event::MappingEnd));
                for member in members.iter().rev() {
                    work.push(Work::Null);
                    work.push(Work::Node(member));
                }
            }
            Value::Pairs(pairs) => {
                events.push(Event::SequenceStart { tag: tags::SEQ });
                work.push(Work::End(Event::SequenceEnd));
                work.extend(
                    pairs
                        .iter()
                        .rev()
                        .map(|(key, value)| Work::Pair(key, value)),
                );
            }
            _ => {}
        }
    }
    events.push(Event::DocumentEnd);
    events.push(Event::StreamEnd);
    Ok(events)
}

/// `ScalarAnalysis`.
#[derive(Debug, Clone)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "PyYAML's ScalarAnalysis, flag for flag"
)]
struct Analysis {
    scalar: Vec<char>,
    empty: bool,
    multiline: bool,
    allow_flow_plain: bool,
    allow_block_plain: bool,
    allow_single_quoted: bool,
    allow_block: bool,
}

/// A scalar's style: plain, single-quoted or double-quoted (the only ones `_dump` reaches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Single,
    Double,
    /// Binary data's `|`.
    Literal,
}

/// The emitter's states.
#[derive(Debug, Clone, Copy)]
enum State {
    StreamStart,
    FirstDocumentStart,
    DocumentStart,
    DocumentEnd,
    DocumentRoot,
    Nothing,
    FirstFlowSequenceItem,
    FlowSequenceItem,
    FirstFlowMappingKey,
    FlowMappingKey,
    FlowMappingSimpleValue,
    FlowMappingValue,
    FirstBlockSequenceItem,
    BlockSequenceItem,
    FirstBlockMappingKey,
    BlockMappingKey,
    BlockMappingSimpleValue,
    BlockMappingValue,
}

/// `'\n\x85  '`.
fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\0 \t\r\n\x85  '`.
fn is_blank_breakz(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\t' | '\r') || is_break(ch)
}

/// `Emitter.ESCAPE_REPLACEMENTS`.
fn escape_replacement(ch: char) -> Option<char> {
    Some(match ch {
        '\0' => '0',
        '\u{7}' => 'a',
        '\u{8}' => 'b',
        '\t' => 't',
        '\n' => 'n',
        '\u{b}' => 'v',
        '\u{c}' => 'f',
        '\r' => 'r',
        '\u{1b}' => 'e',
        '"' => '"',
        '\\' => '\\',
        '\u{85}' => 'N',
        '\u{a0}' => '_',
        '\u{2028}' => 'L',
        '\u{2029}' => 'P',
        _ => return None,
    })
}

/// `analyze_scalar`, with `allow_unicode`.
#[allow(
    clippy::too_many_lines,
    reason = "PyYAML's analyze_scalar, line for line"
)]
fn analyze_scalar(text: &str) -> Analysis {
    let scalar: Vec<char> = text.chars().collect();
    if scalar.is_empty() {
        return Analysis {
            scalar,
            empty: true,
            multiline: false,
            allow_flow_plain: false,
            allow_block_plain: true,
            allow_single_quoted: true,
            allow_block: false,
        };
    }
    let mut block_indicators = false;
    let mut flow_indicators = false;
    let mut line_breaks = false;
    let mut special_characters = false;
    let mut leading_space = false;
    let mut leading_break = false;
    let mut trailing_space = false;
    let mut trailing_break = false;
    let mut break_space = false;
    let mut space_break = false;
    if text.starts_with("---") || text.starts_with("...") {
        block_indicators = true;
        flow_indicators = true;
    }
    let mut preceded_by_whitespace = true;
    let mut followed_by_whitespace =
        scalar.len() == 1 || scalar.get(1).is_some_and(|&c| is_blank_breakz(c));
    let mut previous_space = false;
    let mut previous_break = false;
    let last = scalar.len() - 1;
    for (index, &ch) in scalar.iter().enumerate() {
        if index == 0 {
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                flow_indicators = true;
                block_indicators = true;
            }
            if matches!(ch, '?' | ':') {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '-' && followed_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        } else {
            if ",?[]{}".contains(ch) {
                flow_indicators = true;
            }
            if ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '#' && preceded_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        }
        if is_break(ch) {
            line_breaks = true;
        }
        if !(ch == '\n' || (' '..='~').contains(&ch)) {
            let unicode = (ch == '\u{85}'
                || ('\u{a0}'..='\u{d7ff}').contains(&ch)
                || ('\u{e000}'..='\u{fffd}').contains(&ch)
                || ('\u{10000}'..'\u{10ffff}').contains(&ch))
                && ch != '\u{feff}';
            if !unicode {
                special_characters = true;
            }
        }
        if ch == ' ' {
            if index == 0 {
                leading_space = true;
            }
            if index == last {
                trailing_space = true;
            }
            if previous_break {
                break_space = true;
            }
            previous_space = true;
            previous_break = false;
        } else if is_break(ch) {
            if index == 0 {
                leading_break = true;
            }
            if index == last {
                trailing_break = true;
            }
            if previous_space {
                space_break = true;
            }
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        preceded_by_whitespace = is_blank_breakz(ch);
        followed_by_whitespace =
            index + 2 >= scalar.len() || scalar.get(index + 2).is_some_and(|&c| is_blank_breakz(c));
    }
    let mut allow_flow_plain = true;
    let mut allow_block_plain = true;
    let mut allow_single_quoted = true;
    let mut allow_block = true;
    if leading_space || leading_break || trailing_space || trailing_break {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if trailing_space {
        allow_block = false;
    }
    if break_space {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if space_break || special_characters {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
        allow_block = false;
    }
    if line_breaks {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if flow_indicators {
        allow_flow_plain = false;
    }
    if block_indicators {
        allow_block_plain = false;
    }
    Analysis {
        scalar,
        empty: false,
        multiline: line_breaks,
        allow_flow_plain,
        allow_block_plain,
        allow_single_quoted,
        allow_block,
    }
}

/// `prepare_tag`, with `DEFAULT_TAG_PREFIXES`.
fn prepare_tag(tag: &str) -> String {
    if tag == "!" {
        return tag.to_owned();
    }
    // `sorted(self.tag_prefixes.keys())`: "!" then "tag:yaml.org,2002:"; the last that fits wins.
    let mut handle = None;
    let mut suffix = tag;
    for (prefix, prefix_handle) in [("!", "!"), ("tag:yaml.org,2002:", "!!")] {
        if tag.starts_with(prefix)
            && (prefix == "!" || prefix.chars().count() < tag.chars().count())
        {
            handle = Some(prefix_handle);
            suffix = &tag[prefix.len()..];
        }
    }
    let mut text = String::new();
    for ch in suffix.chars() {
        if ch.is_ascii_alphanumeric()
            || "-;/?:@&=+$,_.~*'()[]".contains(ch)
            || (ch == '!' && handle != Some("!"))
        {
            text.push(ch);
        } else {
            let mut bytes = [0; 4];
            for byte in ch.encode_utf8(&mut bytes).bytes() {
                let _ = write!(text, "%{byte:02X}");
            }
        }
    }
    match handle {
        Some(handle) => format!("{handle}{text}"),
        None => format!("!<{text}>"),
    }
}

/// `Emitter`, writing into a string.
#[allow(
    clippy::struct_excessive_bools,
    reason = "PyYAML's Emitter, flag for flag"
)]
struct Emitter {
    out: String,
    states: Vec<State>,
    state: State,
    indents: Vec<Option<usize>>,
    indent: Option<usize>,
    flow_level: usize,
    root_context: bool,
    simple_key_context: bool,
    column: usize,
    whitespace: bool,
    indention: bool,
    open_ended: bool,
    best_indent: usize,
    best_width: usize,
    prepared_tag: Option<String>,
    analysis: Option<Analysis>,
    style: Option<Style>,
}

impl Emitter {
    fn new(width: usize) -> Self {
        let best_indent = 2;
        Self {
            out: String::new(),
            states: Vec::new(),
            state: State::StreamStart,
            indents: Vec::new(),
            indent: None,
            flow_level: 0,
            root_context: false,
            simple_key_context: false,
            column: 0,
            whitespace: true,
            indention: true,
            open_ended: false,
            best_indent,
            best_width: if width > best_indent * 2 {
                width
            } else {
                DEFAULT_WIDTH
            },
            prepared_tag: None,
            analysis: None,
            style: None,
        }
    }

    /// The emitter's state, on `events[at]`, with the events after it to look ahead to.
    #[allow(
        clippy::too_many_lines,
        reason = "PyYAML's emitter states, side by side"
    )]
    fn handle(&mut self, events: &[Event], at: usize) {
        let event = &events[at];
        let next = events.get(at + 1);
        match self.state {
            State::StreamStart => self.state = State::FirstDocumentStart,
            State::FirstDocumentStart | State::DocumentStart => {
                if matches!(event, Event::StreamEnd) {
                    if self.open_ended {
                        self.write_indicator("...", true, false, false);
                        self.write_indent();
                    }
                    self.state = State::Nothing;
                } else {
                    // No version, no tags, not explicit: an implicit start, and the
                    // serializer's scalars all have a tag, so no document is "empty".
                    self.state = State::DocumentRoot;
                }
            }
            State::DocumentEnd => {
                self.write_indent();
                self.state = State::DocumentStart;
            }
            State::DocumentRoot => {
                self.states.push(State::DocumentEnd);
                self.expect_node(event, next, true, false);
            }
            State::Nothing => {}
            State::FirstFlowSequenceItem | State::FlowSequenceItem => {
                let first = matches!(self.state, State::FirstFlowSequenceItem);
                if matches!(event, Event::SequenceEnd) {
                    self.indent = self.indents.pop().flatten();
                    self.flow_level -= 1;
                    self.write_indicator("]", false, false, false);
                    self.pop_state();
                } else {
                    if !first {
                        self.write_indicator(",", false, false, false);
                    }
                    if self.column > self.best_width {
                        self.write_indent();
                    }
                    self.states.push(State::FlowSequenceItem);
                    self.expect_node(event, next, false, false);
                }
            }
            State::FirstFlowMappingKey | State::FlowMappingKey => {
                let first = matches!(self.state, State::FirstFlowMappingKey);
                if matches!(event, Event::MappingEnd) {
                    self.indent = self.indents.pop().flatten();
                    self.flow_level -= 1;
                    self.write_indicator("}", false, false, false);
                    self.pop_state();
                } else {
                    if !first {
                        self.write_indicator(",", false, false, false);
                    }
                    if self.column > self.best_width {
                        self.write_indent();
                    }
                    if self.check_simple_key(event, next) {
                        self.states.push(State::FlowMappingSimpleValue);
                        self.expect_node(event, next, true, true);
                    } else {
                        self.write_indicator("?", true, false, false);
                        self.states.push(State::FlowMappingValue);
                        self.expect_node(event, next, true, false);
                    }
                }
            }
            State::FlowMappingSimpleValue => {
                self.write_indicator(":", false, false, false);
                self.states.push(State::FlowMappingKey);
                self.expect_node(event, next, true, false);
            }
            State::FlowMappingValue => {
                if self.column > self.best_width {
                    self.write_indent();
                }
                self.write_indicator(":", true, false, false);
                self.states.push(State::FlowMappingKey);
                self.expect_node(event, next, true, false);
            }
            State::FirstBlockSequenceItem | State::BlockSequenceItem => {
                let first = matches!(self.state, State::FirstBlockSequenceItem);
                if !first && matches!(event, Event::SequenceEnd) {
                    self.indent = self.indents.pop().flatten();
                    self.pop_state();
                } else {
                    self.write_indent();
                    self.write_indicator("-", true, false, true);
                    self.states.push(State::BlockSequenceItem);
                    self.expect_node(event, next, false, false);
                }
            }
            State::FirstBlockMappingKey | State::BlockMappingKey => {
                let first = matches!(self.state, State::FirstBlockMappingKey);
                if !first && matches!(event, Event::MappingEnd) {
                    self.indent = self.indents.pop().flatten();
                    self.pop_state();
                } else {
                    self.write_indent();
                    if self.check_simple_key(event, next) {
                        self.states.push(State::BlockMappingSimpleValue);
                        self.expect_node(event, next, true, true);
                    } else {
                        self.write_indicator("?", true, false, true);
                        self.states.push(State::BlockMappingValue);
                        self.expect_node(event, next, true, false);
                    }
                }
            }
            State::BlockMappingSimpleValue => {
                self.write_indicator(":", false, false, false);
                self.states.push(State::BlockMappingKey);
                self.expect_node(event, next, true, false);
            }
            State::BlockMappingValue => {
                self.write_indent();
                self.write_indicator(":", true, false, true);
                self.states.push(State::BlockMappingKey);
                self.expect_node(event, next, true, false);
            }
        }
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop().unwrap_or(State::Nothing);
    }

    fn increase_indent(&mut self, flow: bool, indentless: bool) {
        self.indents.push(self.indent);
        match self.indent {
            None => self.indent = Some(if flow { self.best_indent } else { 0 }),
            Some(indent) if !indentless => self.indent = Some(indent + self.best_indent),
            Some(_) => {}
        }
    }

    /// `expect_node`; `mapping` sets `mapping_context`, which only a block sequence reads.
    fn expect_node(
        &mut self,
        event: &Event,
        next: Option<&Event>,
        mapping: bool,
        simple_key: bool,
    ) {
        let root = matches!(self.state, State::DocumentRoot);
        self.root_context = root;
        self.simple_key_context = simple_key;
        match event {
            Event::Scalar { .. } => {
                self.process_tag(event);
                self.increase_indent(true, false);
                self.process_scalar(event);
                self.indent = self.indents.pop().flatten();
                self.pop_state();
            }
            Event::SequenceStart { .. } => {
                // `process_tag`: a collection's tag is always implicit.
                self.prepared_tag = None;
                if self.flow_level > 0 || matches!(next, Some(Event::SequenceEnd)) {
                    self.write_indicator("[", true, true, false);
                    self.flow_level += 1;
                    self.increase_indent(true, false);
                    self.state = State::FirstFlowSequenceItem;
                } else {
                    let indentless = mapping && !self.indention;
                    self.increase_indent(false, indentless);
                    self.state = State::FirstBlockSequenceItem;
                }
            }
            Event::MappingStart { tag, implicit } => {
                // `process_tag`: only a set's tag is not implicit.
                let prepared = self.prepared_tag.take();
                if !implicit {
                    let prepared = prepared.unwrap_or_else(|| prepare_tag(tag));
                    if !prepared.is_empty() {
                        self.write_indicator(&prepared, true, false, false);
                    }
                }
                if self.flow_level > 0 || matches!(next, Some(Event::MappingEnd)) {
                    self.write_indicator("{", true, true, false);
                    self.flow_level += 1;
                    self.increase_indent(true, false);
                    self.state = State::FirstFlowMappingKey;
                } else {
                    self.increase_indent(false, false);
                    self.state = State::FirstBlockMappingKey;
                }
            }
            _ => {}
        }
    }

    /// `check_simple_key`: under 128 characters, its tag's included, and on one line.
    fn check_simple_key(&mut self, event: &Event, next: Option<&Event>) -> bool {
        let tag = match event {
            Event::Scalar { tag, .. }
            | Event::SequenceStart { tag }
            | Event::MappingStart { tag, .. } => *tag,
            _ => return false,
        };
        let prepared = self.prepared_tag.get_or_insert_with(|| prepare_tag(tag));
        let mut length = prepared.chars().count();
        if let Event::Scalar { value, .. } = event {
            let analysis = self.analysis.get_or_insert_with(|| analyze_scalar(value));
            length += analysis.scalar.len();
            return length < 128 && !analysis.empty && !analysis.multiline;
        }
        length < 128
            && match event {
                Event::SequenceStart { .. } => matches!(next, Some(Event::SequenceEnd)),
                Event::MappingStart { .. } => matches!(next, Some(Event::MappingEnd)),
                _ => false,
            }
    }

    /// `process_tag` for a scalar.
    fn process_tag(&mut self, event: &Event) {
        let Event::Scalar { tag, implicit, .. } = event else {
            return;
        };
        let style = self.choose_scalar_style(event);
        self.style = Some(style);
        if (style == Style::Plain && implicit.0) || (style != Style::Plain && implicit.1) {
            self.prepared_tag = None;
            return;
        }
        let prepared = self.prepared_tag.take().unwrap_or_else(|| prepare_tag(tag));
        if !prepared.is_empty() {
            self.write_indicator(&prepared, true, false, false);
        }
    }

    fn choose_scalar_style(&mut self, event: &Event) -> Style {
        let Event::Scalar {
            implicit,
            value,
            literal,
            ..
        } = event
        else {
            return Style::Double;
        };
        let simple_key_context = self.simple_key_context;
        let flow_level = self.flow_level;
        let analysis = self.analysis.get_or_insert_with(|| analyze_scalar(value));
        if !literal
            && implicit.0
            && !(simple_key_context && (analysis.empty || analysis.multiline))
            && ((flow_level > 0 && analysis.allow_flow_plain)
                || (flow_level == 0 && analysis.allow_block_plain))
        {
            return Style::Plain;
        }
        if *literal {
            // A style asked for: a literal block where one fits, else double quotes.
            if flow_level == 0 && !simple_key_context && analysis.allow_block {
                return Style::Literal;
            }
            return Style::Double;
        }
        if analysis.allow_single_quoted && !(simple_key_context && analysis.multiline) {
            return Style::Single;
        }
        Style::Double
    }

    fn process_scalar(&mut self, event: &Event) {
        let Event::Scalar { value, .. } = event else {
            return;
        };
        let style = if let Some(style) = self.style.take() {
            style
        } else {
            self.choose_scalar_style(event)
        };
        let analysis = self
            .analysis
            .take()
            .unwrap_or_else(|| analyze_scalar(value));
        let split = !self.simple_key_context;
        match style {
            Style::Double => self.write_double_quoted(&analysis.scalar, split),
            Style::Single => self.write_single_quoted(&analysis.scalar, split),
            Style::Plain => self.write_plain(&analysis.scalar, split),
            Style::Literal => self.write_literal(&analysis.scalar),
        }
    }

    /// `determine_block_hints`.
    fn block_hints(&self, text: &[char]) -> String {
        let mut hints = String::new();
        if let (Some(&first), Some(&last)) = (text.first(), text.last()) {
            if first == ' ' || is_break(first) {
                hints.push_str(&self.best_indent.to_string());
            }
            if !is_break(last) {
                hints.push('-');
            } else if text.len() == 1 || text.get(text.len() - 2).is_some_and(|&c| is_break(c)) {
                hints.push('+');
            }
        }
        hints
    }

    /// `write_literal`. As PyYAML's, it does not count the text it writes in the column.
    fn write_literal(&mut self, text: &[char]) {
        let hints = self.block_hints(text);
        self.write_indicator(&format!("|{hints}"), true, false, false);
        if hints.ends_with('+') {
            self.open_ended = true;
        }
        self.write_line_break(None);
        let mut breaks = true;
        let mut start = 0;
        let mut end = 0;
        while end <= text.len() {
            let ch = text.get(end).copied();
            if breaks {
                if ch.is_none_or(|ch| !is_break(ch)) {
                    for &br in &text[start..end] {
                        self.write_line_break(if br == '\n' { None } else { Some(br) });
                    }
                    if ch.is_some() {
                        self.write_indent();
                    }
                    start = end;
                }
            } else if ch.is_none_or(is_break) {
                let data: String = text[start..end].iter().collect();
                self.write(&data);
                if ch.is_none() {
                    self.write_line_break(None);
                }
                start = end;
            }
            if let Some(ch) = ch {
                breaks = is_break(ch);
            }
            end += 1;
        }
    }

    fn write(&mut self, data: &str) {
        self.out.push_str(data);
    }

    fn write_chars(&mut self, data: &[char]) {
        self.column += data.len();
        self.out.extend(data.iter());
    }

    fn write_indicator(
        &mut self,
        indicator: &str,
        need_whitespace: bool,
        whitespace: bool,
        indention: bool,
    ) {
        let data = if self.whitespace || !need_whitespace {
            indicator.to_owned()
        } else {
            format!(" {indicator}")
        };
        self.whitespace = whitespace;
        self.indention = self.indention && indention;
        self.column += data.chars().count();
        self.open_ended = false;
        self.write(&data);
    }

    fn write_indent(&mut self) {
        let indent = self.indent.unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.write_line_break(None);
        }
        if self.column < indent {
            self.whitespace = true;
            let data = " ".repeat(indent - self.column);
            self.column = indent;
            self.write(&data);
        }
    }

    fn write_line_break(&mut self, data: Option<char>) {
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
        self.out.push(data.unwrap_or('\n'));
    }

    fn write_single_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("'", true, false, false);
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        let mut end = 0;
        while end <= text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end
                        && self.column > self.best_width
                        && split
                        && start != 0
                        && end != text.len()
                    {
                        self.write_indent();
                    } else {
                        self.write_chars(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if ch.is_none_or(|ch| !is_break(ch)) {
                    if text[start] == '\n' {
                        self.write_line_break(None);
                    }
                    for &br in &text[start..end] {
                        self.write_line_break(if br == '\n' { None } else { Some(br) });
                    }
                    self.write_indent();
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || is_break(ch) || ch == '\'') && start < end {
                self.write_chars(&text[start..end]);
                start = end;
            }
            if ch == Some('\'') {
                self.column += 2;
                self.write("''");
                start = end + 1;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
            end += 1;
        }
        self.write_indicator("'", false, false, false);
    }

    fn write_double_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("\"", true, false, false);
        let mut start = 0;
        let mut end = 0;
        while end <= text.len() {
            let ch = text.get(end).copied();
            let escaped = ch.is_none_or(|ch| {
                "\"\\\u{85}\u{2028}\u{2029}\u{feff}".contains(ch)
                    || !((' '..='~').contains(&ch)
                        || ('\u{a0}'..='\u{d7ff}').contains(&ch)
                        || ('\u{e000}'..='\u{fffd}').contains(&ch))
            });
            if escaped {
                if start < end {
                    self.write_chars(&text[start..end]);
                    start = end;
                }
                if let Some(ch) = ch {
                    let data = match escape_replacement(ch) {
                        Some(code) => format!("\\{code}"),
                        None if ch <= '\u{ff}' => format!("\\x{:02X}", u32::from(ch)),
                        None if ch <= '\u{ffff}' => format!("\\u{:04X}", u32::from(ch)),
                        None => format!("\\U{:08X}", u32::from(ch)),
                    };
                    self.column += data.chars().count();
                    self.write(&data);
                    start = end + 1;
                }
            }
            // Python's `self.column + (end - start)`, which an escape just written makes one
            // less than the column.
            let reach = (self.column + end).checked_sub(start);
            if 0 < end
                && end + 1 < text.len()
                && (ch == Some(' ') || start >= end)
                && reach.is_some_and(|reach| reach > self.best_width)
                && split
            {
                let mut data: String = text[start.min(end)..end].iter().collect();
                data.push('\\');
                if start < end {
                    start = end;
                }
                self.column += data.chars().count();
                self.write(&data);
                self.write_indent();
                self.whitespace = false;
                self.indention = false;
                if text.get(start) == Some(&' ') {
                    self.column += 1;
                    self.write("\\");
                }
            }
            end += 1;
        }
        self.write_indicator("\"", false, false, false);
    }

    fn write_plain(&mut self, text: &[char], split: bool) {
        if self.root_context {
            self.open_ended = true;
        }
        if text.is_empty() {
            return;
        }
        if !self.whitespace {
            self.column += 1;
            self.write(" ");
        }
        self.whitespace = false;
        self.indention = false;
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        let mut end = 0;
        while end <= text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end && self.column > self.best_width && split {
                        self.write_indent();
                        self.whitespace = false;
                        self.indention = false;
                    } else {
                        self.write_chars(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if ch.is_none_or(|ch| !is_break(ch)) {
                    if text[start] == '\n' {
                        self.write_line_break(None);
                    }
                    for &br in &text[start..end] {
                        self.write_line_break(if br == '\n' { None } else { Some(br) });
                    }
                    self.write_indent();
                    self.whitespace = false;
                    self.indention = false;
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || is_break(ch)) {
                self.write_chars(&text[start..end]);
                start = end;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
            end += 1;
        }
    }
}
