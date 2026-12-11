//! PyYAML 6.0.3's `Parser` (`parser.py`): its state machine over the scanner's tokens, ported
//! line for line, with every `ParserError` verbatim.

use vt_contracts::python::{points, string_repr};

use super::super::event::{Event, EventKind, Mark, ScalarStyle};
use super::super::{ErrorKind, YamlError};
use super::scanner::Scanner;
use super::token::{DirectiveValue, Token, TokenKind};

/// `DEFAULT_TAGS`.
const DEFAULT_TAGS: [(&str, &str); 2] = [("!", "!"), ("!!", "tag:yaml.org,2002:")];

/// The parser's states: its methods that `self.state` and `self.states` hold.
#[derive(Debug, Clone, Copy)]
enum State {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentEnd,
    DocumentContent,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
}

/// `ParserError(context, context_mark, problem, problem_mark)`.
fn parser_error(
    context: Option<&str>,
    context_mark: Option<Mark>,
    problem: impl Into<String>,
    problem_mark: Mark,
) -> YamlError {
    YamlError {
        problem: Some(problem.into()),
        problem_mark: Some(problem_mark),
        context: context.map(str::to_owned),
        context_mark,
        kind: ErrorKind::Yaml,
    }
}

/// `%r` of a text.
fn repr(text: &str) -> String {
    string_repr(&points(text))
}

/// What Python raises where it reads a token that is not there, which it never does.
fn no_token() -> YamlError {
    YamlError::escape(
        "'NoneType' object has no attribute 'start_mark'",
        Mark::default(),
    )
}

fn scalar_style(style: Option<char>) -> ScalarStyle {
    match style {
        Some('\'') => ScalarStyle::SingleQuoted,
        Some('"') => ScalarStyle::DoubleQuoted,
        Some('|') => ScalarStyle::Literal,
        Some('>') => ScalarStyle::Folded,
        _ => ScalarStyle::Plain,
    }
}

fn event(kind: EventKind, start: Mark, end: Mark) -> Event {
    Event {
        kind,
        start,
        end,
        undecoded: None,
    }
}

/// `process_empty_scalar(mark)`.
fn empty_scalar(mark: Mark) -> Event {
    event(
        EventKind::Scalar {
            anchor: None,
            tag: None,
            implicit: (true, false),
            value: String::new(),
            style: ScalarStyle::Plain,
        },
        mark,
        mark,
    )
}

/// A `%YAML` number as the event's: past `u32`, the largest (ruling).
fn version_number(digits: &str) -> u32 {
    digits.parse().unwrap_or(u32::MAX)
}

/// A node's anchor and tag, and where it starts and ends so far.
struct Properties {
    anchor: Option<String>,
    tag: Option<String>,
    start: Mark,
    end: Mark,
}

/// `Parser` over its [`Scanner`]: the events, one at a time, as `yaml.parse` yields them.
#[derive(Debug)]
pub struct Parser {
    scanner: Scanner,
    state: Option<State>,
    states: Vec<State>,
    marks: Vec<Mark>,
    /// `tag_handles`, in its insertion order.
    tag_handles: Vec<(String, String)>,
    yaml_version: Option<(String, String)>,
}

type Parse<T> = Result<T, YamlError>;

impl Iterator for Parser {
    type Item = Parse<Event>;

    /// `get_event()`; after the stream's end, or an error, nothing more.
    fn next(&mut self) -> Option<Self::Item> {
        let state = self.state?;
        let event = self.run(state);
        if event.is_err() {
            self.state = None;
        }
        Some(event)
    }
}

impl Parser {
    #[must_use]
    pub fn new(scanner: Scanner) -> Self {
        Self {
            scanner,
            state: Some(State::StreamStart),
            states: Vec::new(),
            marks: Vec::new(),
            tag_handles: Vec::new(),
            yaml_version: None,
        }
    }

    fn run(&mut self, state: State) -> Parse<Event> {
        match state {
            State::StreamStart => self.parse_stream_start(),
            State::ImplicitDocumentStart => self.parse_implicit_document_start(),
            State::DocumentStart => self.parse_document_start(),
            State::DocumentEnd => self.parse_document_end(),
            State::DocumentContent => self.parse_document_content(),
            State::BlockNode => self.parse_node(true, false),
            State::BlockSequenceFirstEntry => {
                let token = self.get_token()?;
                self.marks.push(token.start);
                self.parse_block_sequence_entry()
            }
            State::BlockSequenceEntry => self.parse_block_sequence_entry(),
            State::IndentlessSequenceEntry => self.parse_indentless_sequence_entry(),
            State::BlockMappingFirstKey => {
                let token = self.get_token()?;
                self.marks.push(token.start);
                self.parse_block_mapping_key()
            }
            State::BlockMappingKey => self.parse_block_mapping_key(),
            State::BlockMappingValue => self.parse_block_mapping_value(),
            State::FlowSequenceFirstEntry => {
                let token = self.get_token()?;
                self.marks.push(token.start);
                self.parse_flow_sequence_entry(true)
            }
            State::FlowSequenceEntry => self.parse_flow_sequence_entry(false),
            State::FlowSequenceEntryMappingKey => self.parse_flow_sequence_entry_mapping_key(),
            State::FlowSequenceEntryMappingValue => self.parse_flow_sequence_entry_mapping_value(),
            State::FlowSequenceEntryMappingEnd => {
                self.state = Some(State::FlowSequenceEntry);
                let mark = self.peek_start()?;
                Ok(event(EventKind::MappingEnd, mark, mark))
            }
            State::FlowMappingFirstKey => {
                let token = self.get_token()?;
                self.marks.push(token.start);
                self.parse_flow_mapping_key(true)
            }
            State::FlowMappingKey => self.parse_flow_mapping_key(false),
            State::FlowMappingValue => self.parse_flow_mapping_value(),
            State::FlowMappingEmptyValue => {
                self.state = Some(State::FlowMappingKey);
                Ok(empty_scalar(self.peek_start()?))
            }
        }
    }

    /// Whether the next token is of a kind `test` accepts (`check_token`).
    fn check(&mut self, test: impl FnOnce(&TokenKind) -> bool) -> Parse<bool> {
        Ok(self
            .scanner
            .peek_token()?
            .is_some_and(|token| test(&token.kind)))
    }

    fn peek(&mut self) -> Parse<&Token> {
        self.scanner.peek_token()?.ok_or_else(no_token)
    }

    fn peek_start(&mut self) -> Parse<Mark> {
        Ok(self.peek()?.start)
    }

    fn get_token(&mut self) -> Parse<Token> {
        self.scanner.get_token()?.ok_or_else(no_token)
    }

    /// `self.state = self.states.pop()`.
    fn pop_state(&mut self) {
        self.state = self.states.pop();
    }

    fn parse_stream_start(&mut self) -> Parse<Event> {
        let token = self.get_token()?;
        self.state = Some(State::ImplicitDocumentStart);
        Ok(event(EventKind::StreamStart, token.start, token.end))
    }

    fn parse_implicit_document_start(&mut self) -> Parse<Event> {
        if self.check(|kind| {
            matches!(
                kind,
                TokenKind::Directive { .. } | TokenKind::DocumentStart | TokenKind::StreamEnd
            )
        })? {
            return self.parse_document_start();
        }
        self.tag_handles = default_tags();
        let mark = self.peek_start()?;
        self.states.push(State::DocumentEnd);
        self.state = Some(State::BlockNode);
        Ok(event(
            EventKind::DocumentStart {
                explicit: false,
                version: None,
            },
            mark,
            mark,
        ))
    }

    fn parse_document_start(&mut self) -> Parse<Event> {
        while self.check(|kind| matches!(kind, TokenKind::DocumentEnd))? {
            self.get_token()?;
        }
        if self.check(|kind| matches!(kind, TokenKind::StreamEnd))? {
            let token = self.get_token()?;
            self.state = None;
            return Ok(event(EventKind::StreamEnd, token.start, token.end));
        }
        let start = self.peek_start()?;
        let version = self.process_directives()?;
        if !self.check(|kind| matches!(kind, TokenKind::DocumentStart))? {
            let token = self.peek()?;
            return Err(parser_error(
                None,
                None,
                format!(
                    "expected '<document start>', but found {}",
                    repr(token.kind.id())
                ),
                token.start,
            ));
        }
        let token = self.get_token()?;
        self.states.push(State::DocumentEnd);
        self.state = Some(State::DocumentContent);
        Ok(event(
            EventKind::DocumentStart {
                explicit: true,
                version: version
                    .map(|(major, minor)| (version_number(&major), version_number(&minor))),
            },
            start,
            token.end,
        ))
    }

    fn parse_document_end(&mut self) -> Parse<Event> {
        let start = self.peek_start()?;
        let mut end = start;
        if self.check(|kind| matches!(kind, TokenKind::DocumentEnd))? {
            end = self.get_token()?.end;
        }
        self.state = Some(State::DocumentStart);
        Ok(event(EventKind::DocumentEnd, start, end))
    }

    fn parse_document_content(&mut self) -> Parse<Event> {
        if self.check(|kind| {
            matches!(
                kind,
                TokenKind::Directive { .. }
                    | TokenKind::DocumentStart
                    | TokenKind::DocumentEnd
                    | TokenKind::StreamEnd
            )
        })? {
            let mark = self.peek_start()?;
            self.pop_state();
            return Ok(empty_scalar(mark));
        }
        self.parse_node(true, false)
    }

    /// The document's `%YAML` version; its `%TAG` handles, then the default ones, become the
    /// tag handles.
    fn process_directives(&mut self) -> Parse<Option<(String, String)>> {
        self.yaml_version = None;
        self.tag_handles = Vec::new();
        while self.check(|kind| matches!(kind, TokenKind::Directive { .. }))? {
            let token = self.get_token()?;
            let TokenKind::Directive { name, value } = token.kind else {
                continue;
            };
            match (name.as_str(), value) {
                ("YAML", DirectiveValue::Version(major, minor)) => {
                    if self.yaml_version.is_some() {
                        return Err(parser_error(
                            None,
                            None,
                            "found duplicate YAML directive",
                            token.start,
                        ));
                    }
                    if major != "1" {
                        return Err(parser_error(
                            None,
                            None,
                            "found incompatible YAML document (version 1.* is required)",
                            token.start,
                        ));
                    }
                    self.yaml_version = Some((major, minor));
                }
                ("TAG", DirectiveValue::Tag { handle, prefix }) => {
                    if self.tag_handles.iter().any(|(known, _)| *known == handle) {
                        return Err(parser_error(
                            None,
                            None,
                            format!("duplicate tag handle {}", repr(&handle)),
                            token.start,
                        ));
                    }
                    self.tag_handles.push((handle, prefix));
                }
                _ => {}
            }
        }
        for (handle, prefix) in DEFAULT_TAGS {
            if !self.tag_handles.iter().any(|(known, _)| known == handle) {
                self.tag_handles
                    .push((handle.to_owned(), prefix.to_owned()));
            }
        }
        Ok(self.yaml_version.clone())
    }

    /// `parse_node`'s anchor and tag, either first, the tag's handle resolved; where the node
    /// starts and ends so far, the next token's start when it has neither.
    fn node_properties(&mut self) -> Parse<Properties> {
        let mut anchor = None;
        let mut tag = None;
        let mut marks: Option<(Mark, Mark)> = None;
        let mut tag_mark = None;
        if self.check(|kind| matches!(kind, TokenKind::Anchor(_)))? {
            let token = self.get_token()?;
            let mut end = token.end;
            if let TokenKind::Anchor(value) = token.kind {
                anchor = Some(value);
            }
            if self.check(|kind| matches!(kind, TokenKind::Tag { .. }))? {
                let token = self.get_token()?;
                tag_mark = Some(token.start);
                end = token.end;
                if let TokenKind::Tag { handle, suffix } = token.kind {
                    tag = Some((handle, suffix));
                }
            }
            marks = Some((token.start, end));
        } else if self.check(|kind| matches!(kind, TokenKind::Tag { .. }))? {
            let token = self.get_token()?;
            tag_mark = Some(token.start);
            let mut end = token.end;
            if let TokenKind::Tag { handle, suffix } = token.kind {
                tag = Some((handle, suffix));
            }
            if self.check(|kind| matches!(kind, TokenKind::Anchor(_)))? {
                let token = self.get_token()?;
                end = token.end;
                if let TokenKind::Anchor(value) = token.kind {
                    anchor = Some(value);
                }
            }
            marks = Some((token.start, end));
        }
        let tag = match tag {
            Some((Some(handle), suffix)) => {
                let Some((_, prefix)) = self.tag_handles.iter().find(|(known, _)| *known == handle)
                else {
                    let start = marks.map_or_else(Mark::default, |(start, _)| start);
                    return Err(parser_error(
                        Some("while parsing a node"),
                        Some(start),
                        format!("found undefined tag handle {}", repr(&handle)),
                        tag_mark.unwrap_or(start),
                    ));
                };
                Some(format!("{prefix}{suffix}"))
            }
            Some((None, suffix)) => Some(suffix),
            None => None,
        };
        let (start, end) = if let Some(marks) = marks {
            marks
        } else {
            let mark = self.peek_start()?;
            (mark, mark)
        };
        Ok(Properties {
            anchor,
            tag,
            start,
            end,
        })
    }

    /// `parse_node(block, indentless_sequence)`.
    fn parse_node(&mut self, block: bool, indentless_sequence: bool) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::Alias(_)))? {
            let token = self.get_token()?;
            let TokenKind::Alias(anchor) = token.kind else {
                return Err(no_token());
            };
            self.pop_state();
            return Ok(event(EventKind::Alias { anchor }, token.start, token.end));
        }
        let Properties {
            anchor,
            tag,
            start,
            mut end,
        } = self.node_properties()?;
        let implicit = tag.as_deref().is_none_or(|tag| tag == "!");
        if indentless_sequence && self.check(|kind| matches!(kind, TokenKind::BlockEntry))? {
            end = self.peek()?.end;
            self.state = Some(State::IndentlessSequenceEntry);
            return Ok(event(
                EventKind::SequenceStart {
                    anchor,
                    tag,
                    implicit,
                    flow: false,
                },
                start,
                end,
            ));
        }
        if self.check(|kind| matches!(kind, TokenKind::Scalar { .. }))? {
            return self.scalar_node(anchor, tag, start);
        }
        let collection = |sequence: bool, flow: bool| {
            collection_start(sequence, anchor.clone(), tag.clone(), implicit, flow)
        };
        let next = self.peek()?;
        let (kind, next_state, end) = match next.kind {
            TokenKind::FlowSequenceStart => (
                collection(true, true),
                State::FlowSequenceFirstEntry,
                next.end,
            ),
            TokenKind::FlowMappingStart => (
                collection(false, true),
                State::FlowMappingFirstKey,
                next.end,
            ),
            TokenKind::BlockSequenceStart if block => (
                collection(true, false),
                State::BlockSequenceFirstEntry,
                next.start,
            ),
            TokenKind::BlockMappingStart if block => (
                collection(false, false),
                State::BlockMappingFirstKey,
                next.start,
            ),
            _ if anchor.is_some() || tag.is_some() => {
                self.pop_state();
                return Ok(event(
                    EventKind::Scalar {
                        anchor,
                        tag,
                        implicit: (implicit, false),
                        value: String::new(),
                        style: ScalarStyle::Plain,
                    },
                    start,
                    end,
                ));
            }
            _ => {
                let context = if block {
                    "while parsing a block node"
                } else {
                    "while parsing a flow node"
                };
                return Err(parser_error(
                    Some(context),
                    Some(start),
                    format!(
                        "expected the node content, but found {}",
                        repr(next.kind.id())
                    ),
                    next.start,
                ));
            }
        };
        self.state = Some(next_state);
        Ok(event(kind, start, end))
    }

    /// `parse_node`'s scalar token, as its event.
    fn scalar_node(
        &mut self,
        anchor: Option<String>,
        tag: Option<String>,
        start: Mark,
    ) -> Parse<Event> {
        let token = self.get_token()?;
        let TokenKind::Scalar {
            value,
            plain,
            style,
        } = token.kind
        else {
            return Err(no_token());
        };
        let implicit = if (plain && tag.is_none()) || tag.as_deref() == Some("!") {
            (true, false)
        } else if tag.is_none() {
            (false, true)
        } else {
            (false, false)
        };
        self.pop_state();
        Ok(event(
            EventKind::Scalar {
                anchor,
                tag,
                implicit,
                value,
                style: scalar_style(style),
            },
            start,
            token.end,
        ))
    }

    fn collection_error(&mut self, context: &str, problem: &str) -> YamlError {
        let context_mark = self.marks.last().copied();
        match self.peek() {
            Ok(token) => parser_error(
                Some(context),
                context_mark,
                format!("{problem}{}", repr(token.kind.id())),
                token.start,
            ),
            Err(error) => error,
        }
    }

    /// The end of a block or flow collection: its token, its mark dropped.
    fn collection_end(&mut self, kind: EventKind) -> Parse<Event> {
        let token = self.get_token()?;
        self.pop_state();
        self.marks.pop();
        Ok(event(kind, token.start, token.end))
    }

    fn parse_block_sequence_entry(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::BlockEntry))? {
            let token = self.get_token()?;
            if self.check(|kind| matches!(kind, TokenKind::BlockEntry | TokenKind::BlockEnd))? {
                self.state = Some(State::BlockSequenceEntry);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::BlockSequenceEntry);
            return self.parse_node(true, false);
        }
        if !self.check(|kind| matches!(kind, TokenKind::BlockEnd))? {
            return Err(self.collection_error(
                "while parsing a block collection",
                "expected <block end>, but found ",
            ));
        }
        self.collection_end(EventKind::SequenceEnd)
    }

    fn parse_indentless_sequence_entry(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::BlockEntry))? {
            let token = self.get_token()?;
            if self.check(|kind| {
                matches!(
                    kind,
                    TokenKind::BlockEntry | TokenKind::Key | TokenKind::Value | TokenKind::BlockEnd
                )
            })? {
                self.state = Some(State::IndentlessSequenceEntry);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::IndentlessSequenceEntry);
            return self.parse_node(true, false);
        }
        let mark = self.peek_start()?;
        self.pop_state();
        Ok(event(EventKind::SequenceEnd, mark, mark))
    }

    fn parse_block_mapping_key(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::Key))? {
            let token = self.get_token()?;
            if self.check(|kind| {
                matches!(
                    kind,
                    TokenKind::Key | TokenKind::Value | TokenKind::BlockEnd
                )
            })? {
                self.state = Some(State::BlockMappingValue);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::BlockMappingValue);
            return self.parse_node(true, true);
        }
        if !self.check(|kind| matches!(kind, TokenKind::BlockEnd))? {
            return Err(self.collection_error(
                "while parsing a block mapping",
                "expected <block end>, but found ",
            ));
        }
        self.collection_end(EventKind::MappingEnd)
    }

    fn parse_block_mapping_value(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::Value))? {
            let token = self.get_token()?;
            if self.check(|kind| {
                matches!(
                    kind,
                    TokenKind::Key | TokenKind::Value | TokenKind::BlockEnd
                )
            })? {
                self.state = Some(State::BlockMappingKey);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::BlockMappingKey);
            return self.parse_node(true, true);
        }
        self.state = Some(State::BlockMappingKey);
        Ok(empty_scalar(self.peek_start()?))
    }

    fn parse_flow_sequence_entry(&mut self, first: bool) -> Parse<Event> {
        if !self.check(|kind| matches!(kind, TokenKind::FlowSequenceEnd))? {
            if !first {
                if self.check(|kind| matches!(kind, TokenKind::FlowEntry))? {
                    self.get_token()?;
                } else {
                    return Err(self.collection_error(
                        "while parsing a flow sequence",
                        "expected ',' or ']', but got ",
                    ));
                }
            }
            if self.check(|kind| matches!(kind, TokenKind::Key))? {
                let token = self.peek()?;
                let (start, end) = (token.start, token.end);
                self.state = Some(State::FlowSequenceEntryMappingKey);
                return Ok(event(
                    EventKind::MappingStart {
                        anchor: None,
                        tag: None,
                        implicit: true,
                        flow: true,
                    },
                    start,
                    end,
                ));
            }
            if !self.check(|kind| matches!(kind, TokenKind::FlowSequenceEnd))? {
                self.states.push(State::FlowSequenceEntry);
                return self.parse_node(false, false);
            }
        }
        self.collection_end(EventKind::SequenceEnd)
    }

    fn parse_flow_sequence_entry_mapping_key(&mut self) -> Parse<Event> {
        let token = self.get_token()?;
        if self.check(|kind| {
            matches!(
                kind,
                TokenKind::Value | TokenKind::FlowEntry | TokenKind::FlowSequenceEnd
            )
        })? {
            self.state = Some(State::FlowSequenceEntryMappingValue);
            return Ok(empty_scalar(token.end));
        }
        self.states.push(State::FlowSequenceEntryMappingValue);
        self.parse_node(false, false)
    }

    fn parse_flow_sequence_entry_mapping_value(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::Value))? {
            let token = self.get_token()?;
            if self
                .check(|kind| matches!(kind, TokenKind::FlowEntry | TokenKind::FlowSequenceEnd))?
            {
                self.state = Some(State::FlowSequenceEntryMappingEnd);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::FlowSequenceEntryMappingEnd);
            return self.parse_node(false, false);
        }
        self.state = Some(State::FlowSequenceEntryMappingEnd);
        Ok(empty_scalar(self.peek_start()?))
    }

    fn parse_flow_mapping_key(&mut self, first: bool) -> Parse<Event> {
        if !self.check(|kind| matches!(kind, TokenKind::FlowMappingEnd))? {
            if !first {
                if self.check(|kind| matches!(kind, TokenKind::FlowEntry))? {
                    self.get_token()?;
                } else {
                    return Err(self.collection_error(
                        "while parsing a flow mapping",
                        "expected ',' or '}', but got ",
                    ));
                }
            }
            if self.check(|kind| matches!(kind, TokenKind::Key))? {
                let token = self.get_token()?;
                if self.check(|kind| {
                    matches!(
                        kind,
                        TokenKind::Value | TokenKind::FlowEntry | TokenKind::FlowMappingEnd
                    )
                })? {
                    self.state = Some(State::FlowMappingValue);
                    return Ok(empty_scalar(token.end));
                }
                self.states.push(State::FlowMappingValue);
                return self.parse_node(false, false);
            }
            if !self.check(|kind| matches!(kind, TokenKind::FlowMappingEnd))? {
                self.states.push(State::FlowMappingEmptyValue);
                return self.parse_node(false, false);
            }
        }
        self.collection_end(EventKind::MappingEnd)
    }

    fn parse_flow_mapping_value(&mut self) -> Parse<Event> {
        if self.check(|kind| matches!(kind, TokenKind::Value))? {
            let token = self.get_token()?;
            if self
                .check(|kind| matches!(kind, TokenKind::FlowEntry | TokenKind::FlowMappingEnd))?
            {
                self.state = Some(State::FlowMappingKey);
                return Ok(empty_scalar(token.end));
            }
            self.states.push(State::FlowMappingKey);
            return self.parse_node(false, false);
        }
        self.state = Some(State::FlowMappingKey);
        Ok(empty_scalar(self.peek_start()?))
    }
}

/// A sequence's or a mapping's start.
fn collection_start(
    sequence: bool,
    anchor: Option<String>,
    tag: Option<String>,
    implicit: bool,
    flow: bool,
) -> EventKind {
    if sequence {
        EventKind::SequenceStart {
            anchor,
            tag,
            implicit,
            flow,
        }
    } else {
        EventKind::MappingStart {
            anchor,
            tag,
            implicit,
            flow,
        }
    }
}

/// `DEFAULT_TAGS`, as the tag handles of an implicit document.
fn default_tags() -> Vec<(String, String)> {
    DEFAULT_TAGS
        .iter()
        .map(|(handle, prefix)| ((*handle).to_owned(), (*prefix).to_owned()))
        .collect()
}
