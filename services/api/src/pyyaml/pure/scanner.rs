//! PyYAML 6.0.3's `Scanner` (`scanner.py`), ported line for line: the text into tokens, with
//! every `ScannerError` verbatim and Python's look-ahead, so that a parser on top meets errors
//! in Python's order.

use std::collections::VecDeque;

use vt_contracts::python::string_repr;

use super::super::event::Mark;
use super::super::{ErrorKind, YamlError};
use super::reader::Reader;
use super::token::{DirectiveValue, Token, TokenKind};

/// Python's limit on the digits `int()` converts.
const MAX_STR_DIGITS: usize = 4300;

/// `'\0\r\n\x85  '`.
fn is_breakz(ch: char) -> bool {
    matches!(ch, '\0' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\r\n\x85  '`.
fn is_break(ch: char) -> bool {
    ch != '\0' && is_breakz(ch)
}

/// `'\0 \r\n\x85  '`.
fn is_space_breakz(ch: char) -> bool {
    ch == ' ' || is_breakz(ch)
}

/// `'\0 \t\r\n\x85  '`.
fn is_blank_breakz(ch: char) -> bool {
    ch == '\t' || is_space_breakz(ch)
}

/// An anchor's, a directive's or a tag handle's character: ASCII letters and digits, `-`, `_`.
fn is_word(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

/// `%r` of one character.
fn repr(ch: char) -> String {
    string_repr(&[u32::from(ch)])
}

/// `ScannerError(context, context_mark, problem, problem_mark)`.
fn scanner_error(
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

/// `ESCAPE_REPLACEMENTS`.
fn escape_replacement(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '\0',
        'a' => '\u{7}',
        'b' => '\u{8}',
        't' | '\t' => '\t',
        'n' => '\n',
        'v' => '\u{b}',
        'f' => '\u{c}',
        'r' => '\r',
        'e' => '\u{1b}',
        ' ' => ' ',
        '"' => '"',
        '\\' => '\\',
        '/' => '/',
        'N' => '\u{85}',
        '_' => '\u{a0}',
        'L' => '\u{2028}',
        'P' => '\u{2029}',
        _ => return None,
    })
}

/// `ESCAPE_CODES`: how many hexadecimal digits follow.
fn escape_code(ch: char) -> Option<usize> {
    match ch {
        'x' => Some(2),
        'u' => Some(4),
        'U' => Some(8),
        _ => None,
    }
}

/// `bytes.decode('utf-8')`'s `UnicodeDecodeError` text, which CPython and Rust agree on: the
/// first invalid sequence, as its longest valid prefix.
fn utf8_error(bytes: &[u8], error: std::str::Utf8Error) -> String {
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

/// `SimpleKey`: where a key may start, and the token it would come before.
#[derive(Debug, Clone, Copy)]
struct SimpleKey {
    token_number: usize,
    required: bool,
    index: u64,
    line: u64,
    column: u64,
    mark: Mark,
}

/// `Scanner`, reading from its [`Reader`].
#[derive(Debug)]
pub struct Scanner {
    reader: Reader,
    done: bool,
    /// Python lets it go below 0 (a `]` or `}` outside a flow collection), and so does this.
    flow_level: i64,
    tokens: VecDeque<Token>,
    tokens_taken: usize,
    indent: i64,
    indents: Vec<i64>,
    allow_simple_key: bool,
    /// `possible_simple_keys`, a dict by flow level, in its insertion order.
    possible_simple_keys: Vec<(i64, SimpleKey)>,
}

type Scan<T> = Result<T, YamlError>;

impl Scanner {
    /// `Scanner.__init__`: the stream-start token waits.
    #[must_use]
    pub fn new(reader: Reader) -> Self {
        let mut scanner = Self {
            reader,
            done: false,
            flow_level: 0,
            tokens: VecDeque::new(),
            tokens_taken: 0,
            indent: -1,
            indents: Vec::new(),
            allow_simple_key: true,
            possible_simple_keys: Vec::new(),
        };
        scanner.fetch_stream_start();
        scanner
    }

    /// `check_token(*choices)`: whether a token is next and, given choices, one of them.
    ///
    /// # Errors
    /// The scanner's refusal, or an exception Python lets escape.
    pub fn check_token(&mut self, choices: &[fn(&TokenKind) -> bool]) -> Scan<bool> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        Ok(self.tokens.front().is_some_and(|token| {
            choices.is_empty() || choices.iter().any(|choice| choice(&token.kind))
        }))
    }

    /// `peek_token()`: the next token, left in place.
    ///
    /// # Errors
    /// The scanner's refusal, or an exception Python lets escape.
    pub fn peek_token(&mut self) -> Scan<Option<&Token>> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        Ok(self.tokens.front())
    }

    /// `get_token()`: the next token, taken.
    ///
    /// # Errors
    /// The scanner's refusal, or an exception Python lets escape.
    pub fn get_token(&mut self) -> Scan<Option<Token>> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        let token = self.tokens.pop_front();
        if token.is_some() {
            self.tokens_taken += 1;
        }
        Ok(token)
    }

    fn peek(&self, index: usize) -> char {
        self.reader.peek(index)
    }

    fn prefix(&self, length: usize) -> String {
        self.reader.prefix(length)
    }

    fn forward(&mut self, length: usize) {
        self.reader.forward(length);
    }

    fn mark(&self) -> Mark {
        self.reader.get_mark()
    }

    fn column(&self) -> i64 {
        i64::try_from(self.reader.column()).unwrap_or(i64::MAX)
    }

    fn push(&mut self, kind: TokenKind, start: Mark, end: Mark) {
        self.tokens.push_back(Token { kind, start, end });
    }

    fn need_more_tokens(&mut self) -> Scan<bool> {
        if self.done {
            return Ok(false);
        }
        if self.tokens.is_empty() {
            return Ok(true);
        }
        self.stale_possible_simple_keys()?;
        Ok(self.next_possible_simple_key() == Some(self.tokens_taken))
    }

    fn fetch_more_tokens(&mut self) -> Scan<()> {
        self.scan_to_next_token();
        self.stale_possible_simple_keys()?;
        self.unwind_indent(self.column());
        let ch = self.peek(0);
        match ch {
            '\0' => return self.fetch_stream_end(),
            '%' if self.check_directive() => return self.fetch_directive(),
            '-' if self.check_document_start() => {
                return self.fetch_document_indicator(TokenKind::DocumentStart);
            }
            '.' if self.check_document_end() => {
                return self.fetch_document_indicator(TokenKind::DocumentEnd);
            }
            '[' => return self.fetch_flow_collection_start(TokenKind::FlowSequenceStart),
            '{' => return self.fetch_flow_collection_start(TokenKind::FlowMappingStart),
            ']' => return self.fetch_flow_collection_end(TokenKind::FlowSequenceEnd),
            '}' => return self.fetch_flow_collection_end(TokenKind::FlowMappingEnd),
            ',' => return self.fetch_flow_entry(),
            '-' if self.check_block_entry() => return self.fetch_block_entry(),
            '?' if self.check_key() => return self.fetch_key(),
            ':' if self.check_value() => return self.fetch_value(),
            '*' => return self.fetch_anchor(true),
            '&' => return self.fetch_anchor(false),
            '!' => return self.fetch_tag(),
            '|' | '>' if self.flow_level == 0 => return self.fetch_block_scalar(ch),
            '\'' | '"' => return self.fetch_flow_scalar(ch),
            _ => {}
        }
        if self.check_plain() {
            return self.fetch_plain();
        }
        Err(scanner_error(
            Some("while scanning for the next token"),
            None,
            format!("found character {} that cannot start any token", repr(ch)),
            self.mark(),
        ))
    }

    fn next_possible_simple_key(&self) -> Option<usize> {
        self.possible_simple_keys
            .iter()
            .map(|(_, key)| key.token_number)
            .min()
    }

    fn stale_possible_simple_keys(&mut self) -> Scan<()> {
        let mut at = 0;
        while let Some(&(_, key)) = self.possible_simple_keys.get(at) {
            if key.line != self.reader.line()
                || self.reader.index().saturating_sub(key.index) > 1024
            {
                if key.required {
                    return Err(scanner_error(
                        Some("while scanning a simple key"),
                        Some(key.mark),
                        "could not find expected ':'",
                        self.mark(),
                    ));
                }
                self.possible_simple_keys.remove(at);
            } else {
                at += 1;
            }
        }
        Ok(())
    }

    fn save_possible_simple_key(&mut self) -> Scan<()> {
        let required = self.flow_level == 0 && self.indent == self.column();
        if self.allow_simple_key {
            self.remove_possible_simple_key()?;
            let key = SimpleKey {
                token_number: self.tokens_taken + self.tokens.len(),
                required,
                index: self.reader.index(),
                line: self.reader.line(),
                column: self.reader.column(),
                mark: self.mark(),
            };
            self.possible_simple_keys.push((self.flow_level, key));
        }
        Ok(())
    }

    fn remove_possible_simple_key(&mut self) -> Scan<()> {
        if let Some(at) = self
            .possible_simple_keys
            .iter()
            .position(|(level, _)| *level == self.flow_level)
        {
            let key = self.possible_simple_keys[at].1;
            if key.required {
                return Err(scanner_error(
                    Some("while scanning a simple key"),
                    Some(key.mark),
                    "could not find expected ':'",
                    self.mark(),
                ));
            }
            self.possible_simple_keys.remove(at);
        }
        Ok(())
    }

    fn unwind_indent(&mut self, column: i64) {
        if self.flow_level != 0 {
            return;
        }
        while self.indent > column {
            let mark = self.mark();
            self.indent = self.indents.pop().unwrap_or(-1);
            self.push(TokenKind::BlockEnd, mark, mark);
        }
    }

    fn add_indent(&mut self, column: i64) -> bool {
        if self.indent < column {
            self.indents.push(self.indent);
            self.indent = column;
            return true;
        }
        false
    }

    fn fetch_stream_start(&mut self) {
        let mark = self.mark();
        self.push(TokenKind::StreamStart, mark, mark);
    }

    fn fetch_stream_end(&mut self) -> Scan<()> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        self.possible_simple_keys.clear();
        let mark = self.mark();
        self.push(TokenKind::StreamEnd, mark, mark);
        self.done = true;
        Ok(())
    }

    fn fetch_directive(&mut self) -> Scan<()> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_directive()?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_document_indicator(&mut self, kind: TokenKind) -> Scan<()> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        let start = self.mark();
        self.forward(3);
        let end = self.mark();
        self.push(kind, start, end);
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, kind: TokenKind) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.flow_level += 1;
        self.allow_simple_key = true;
        self.fetch_indicator(kind);
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, kind: TokenKind) -> Scan<()> {
        self.remove_possible_simple_key()?;
        self.flow_level -= 1;
        self.allow_simple_key = false;
        self.fetch_indicator(kind);
        Ok(())
    }

    /// A one-character token.
    fn fetch_indicator(&mut self, kind: TokenKind) {
        let start = self.mark();
        self.forward(1);
        let end = self.mark();
        self.push(kind, start, end);
    }

    fn fetch_flow_entry(&mut self) -> Scan<()> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        self.fetch_indicator(TokenKind::FlowEntry);
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> Scan<()> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(scanner_error(
                    None,
                    None,
                    "sequence entries are not allowed here",
                    self.mark(),
                ));
            }
            if self.add_indent(self.column()) {
                let mark = self.mark();
                self.push(TokenKind::BlockSequenceStart, mark, mark);
            }
        }
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        self.fetch_indicator(TokenKind::BlockEntry);
        Ok(())
    }

    fn fetch_key(&mut self) -> Scan<()> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(scanner_error(
                    None,
                    None,
                    "mapping keys are not allowed here",
                    self.mark(),
                ));
            }
            if self.add_indent(self.column()) {
                let mark = self.mark();
                self.push(TokenKind::BlockMappingStart, mark, mark);
            }
        }
        self.allow_simple_key = self.flow_level == 0;
        self.remove_possible_simple_key()?;
        self.fetch_indicator(TokenKind::Key);
        Ok(())
    }

    fn fetch_value(&mut self) -> Scan<()> {
        if let Some(at) = self
            .possible_simple_keys
            .iter()
            .position(|(level, _)| *level == self.flow_level)
        {
            let key = self.possible_simple_keys.remove(at).1;
            let place = key
                .token_number
                .saturating_sub(self.tokens_taken)
                .min(self.tokens.len());
            self.tokens.insert(
                place,
                Token {
                    kind: TokenKind::Key,
                    start: key.mark,
                    end: key.mark,
                },
            );
            if self.flow_level == 0
                && self.add_indent(i64::try_from(key.column).unwrap_or(i64::MAX))
            {
                self.tokens.insert(
                    place,
                    Token {
                        kind: TokenKind::BlockMappingStart,
                        start: key.mark,
                        end: key.mark,
                    },
                );
            }
            self.allow_simple_key = false;
        } else {
            if self.flow_level == 0 && !self.allow_simple_key {
                return Err(scanner_error(
                    None,
                    None,
                    "mapping values are not allowed here",
                    self.mark(),
                ));
            }
            if self.flow_level == 0 && self.add_indent(self.column()) {
                let mark = self.mark();
                self.push(TokenKind::BlockMappingStart, mark, mark);
            }
            self.allow_simple_key = self.flow_level == 0;
            self.remove_possible_simple_key()?;
        }
        self.fetch_indicator(TokenKind::Value);
        Ok(())
    }

    fn fetch_anchor(&mut self, alias: bool) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_anchor(alias)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_tag(&mut self) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_tag()?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, style: char) -> Scan<()> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        let token = self.scan_block_scalar(style)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, style: char) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_flow_scalar(style)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_plain(&mut self) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_plain();
        self.tokens.push_back(token);
        Ok(())
    }

    fn check_directive(&self) -> bool {
        self.reader.column() == 0
    }

    fn check_document_start(&self) -> bool {
        self.reader.column() == 0 && self.prefix(3) == "---" && is_blank_breakz(self.peek(3))
    }

    fn check_document_end(&self) -> bool {
        self.reader.column() == 0 && self.prefix(3) == "..." && is_blank_breakz(self.peek(3))
    }

    fn check_block_entry(&self) -> bool {
        is_blank_breakz(self.peek(1))
    }

    fn check_key(&self) -> bool {
        self.flow_level != 0 || is_blank_breakz(self.peek(1))
    }

    fn check_value(&self) -> bool {
        self.flow_level != 0 || is_blank_breakz(self.peek(1))
    }

    fn check_plain(&self) -> bool {
        let ch = self.peek(0);
        (!is_blank_breakz(ch) && !"-?:,[]{}#&*!|>'\"%@`".contains(ch))
            || (!is_blank_breakz(self.peek(1))
                && (ch == '-' || (self.flow_level == 0 && matches!(ch, '?' | ':'))))
    }

    fn scan_to_next_token(&mut self) {
        if self.reader.index() == 0 && self.peek(0) == '\u{feff}' {
            self.forward(1);
        }
        loop {
            while self.peek(0) == ' ' {
                self.forward(1);
            }
            if self.peek(0) == '#' {
                while !is_breakz(self.peek(0)) {
                    self.forward(1);
                }
            }
            if self.scan_line_break().is_empty() {
                break;
            }
            if self.flow_level == 0 {
                self.allow_simple_key = true;
            }
        }
    }

    fn scan_directive(&mut self) -> Scan<Token> {
        let start = self.mark();
        self.forward(1);
        let name = self.scan_directive_name(start)?;
        let (value, end) = match name.as_str() {
            "YAML" => {
                let value = self.scan_yaml_directive_value(start)?;
                (value, self.mark())
            }
            "TAG" => {
                let value = self.scan_tag_directive_value(start)?;
                (value, self.mark())
            }
            _ => {
                let end = self.mark();
                while !is_breakz(self.peek(0)) {
                    self.forward(1);
                }
                (DirectiveValue::None, end)
            }
        };
        self.scan_directive_ignored_line(start)?;
        Ok(Token {
            kind: TokenKind::Directive { name, value },
            start,
            end,
        })
    }

    fn directive_error(&self, start: Mark, problem: String) -> YamlError {
        scanner_error(
            Some("while scanning a directive"),
            Some(start),
            problem,
            self.mark(),
        )
    }

    fn scan_directive_name(&mut self, start: Mark) -> Scan<String> {
        let mut length = 0;
        let mut ch = self.peek(length);
        while is_word(ch) {
            length += 1;
            ch = self.peek(length);
        }
        if length == 0 {
            return Err(self.directive_error(
                start,
                format!(
                    "expected alphabetic or numeric character, but found {}",
                    repr(ch)
                ),
            ));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if !is_space_breakz(ch) {
            return Err(self.directive_error(
                start,
                format!(
                    "expected alphabetic or numeric character, but found {}",
                    repr(ch)
                ),
            ));
        }
        Ok(value)
    }

    fn scan_yaml_directive_value(&mut self, start: Mark) -> Scan<DirectiveValue> {
        while self.peek(0) == ' ' {
            self.forward(1);
        }
        let major = self.scan_yaml_directive_number(start)?;
        if self.peek(0) != '.' {
            return Err(self.directive_error(
                start,
                format!("expected a digit or '.', but found {}", repr(self.peek(0))),
            ));
        }
        self.forward(1);
        let minor = self.scan_yaml_directive_number(start)?;
        if !is_space_breakz(self.peek(0)) {
            return Err(self.directive_error(
                start,
                format!("expected a digit or ' ', but found {}", repr(self.peek(0))),
            ));
        }
        Ok(DirectiveValue::Version(major, minor))
    }

    /// A `%YAML` number as `str(int(digits))`; past 4300 digits, `int()`'s `ValueError` escapes.
    fn scan_yaml_directive_number(&mut self, start: Mark) -> Scan<String> {
        let ch = self.peek(0);
        if !ch.is_ascii_digit() {
            return Err(
                self.directive_error(start, format!("expected a digit, but found {}", repr(ch)))
            );
        }
        let mut length = 0;
        while self.peek(length).is_ascii_digit() {
            length += 1;
        }
        if length > MAX_STR_DIGITS {
            return Err(YamlError::escape(
                format!(
                    "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion: \
                     value has {length} digits; use sys.set_int_max_str_digits() to increase the \
                     limit"
                ),
                self.mark(),
            ));
        }
        let digits = self.prefix(length);
        let trimmed = digits.trim_start_matches('0');
        let value = if trimmed.is_empty() { "0" } else { trimmed }.to_owned();
        self.forward(length);
        Ok(value)
    }

    fn scan_tag_directive_value(&mut self, start: Mark) -> Scan<DirectiveValue> {
        while self.peek(0) == ' ' {
            self.forward(1);
        }
        let handle = self.scan_tag_handle("directive", start)?;
        if self.peek(0) != ' ' {
            return Err(self.directive_error(
                start,
                format!("expected ' ', but found {}", repr(self.peek(0))),
            ));
        }
        while self.peek(0) == ' ' {
            self.forward(1);
        }
        let prefix = self.scan_tag_uri("directive", start)?;
        if !is_space_breakz(self.peek(0)) {
            return Err(self.directive_error(
                start,
                format!("expected ' ', but found {}", repr(self.peek(0))),
            ));
        }
        Ok(DirectiveValue::Tag { handle, prefix })
    }

    fn scan_directive_ignored_line(&mut self, start: Mark) -> Scan<()> {
        while self.peek(0) == ' ' {
            self.forward(1);
        }
        if self.peek(0) == '#' {
            while !is_breakz(self.peek(0)) {
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        if !is_breakz(ch) {
            return Err(self.directive_error(
                start,
                format!("expected a comment or a line break, but found {}", repr(ch)),
            ));
        }
        self.scan_line_break();
        Ok(())
    }

    fn scan_anchor(&mut self, alias: bool) -> Scan<Token> {
        let start = self.mark();
        let context = if self.peek(0) == '*' {
            "while scanning an alias"
        } else {
            "while scanning an anchor"
        };
        self.forward(1);
        let mut length = 0;
        let mut ch = self.peek(length);
        while is_word(ch) {
            length += 1;
            ch = self.peek(length);
        }
        if length == 0 {
            return Err(scanner_error(
                Some(context),
                Some(start),
                format!(
                    "expected alphabetic or numeric character, but found {}",
                    repr(ch)
                ),
                self.mark(),
            ));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if !is_blank_breakz(ch) && !"?:,]}%@`".contains(ch) {
            return Err(scanner_error(
                Some(context),
                Some(start),
                format!(
                    "expected alphabetic or numeric character, but found {}",
                    repr(ch)
                ),
                self.mark(),
            ));
        }
        let end = self.mark();
        let kind = if alias {
            TokenKind::Alias(value)
        } else {
            TokenKind::Anchor(value)
        };
        Ok(Token { kind, start, end })
    }

    fn scan_tag(&mut self) -> Scan<Token> {
        let start = self.mark();
        let mut ch = self.peek(1);
        let (handle, suffix) = if ch == '<' {
            self.forward(2);
            let suffix = self.scan_tag_uri("tag", start)?;
            if self.peek(0) != '>' {
                return Err(scanner_error(
                    Some("while parsing a tag"),
                    Some(start),
                    format!("expected '>', but found {}", repr(self.peek(0))),
                    self.mark(),
                ));
            }
            self.forward(1);
            (None, suffix)
        } else if is_blank_breakz(ch) {
            self.forward(1);
            (None, "!".to_owned())
        } else {
            let mut length = 1;
            let mut use_handle = false;
            while !is_space_breakz(ch) {
                if ch == '!' {
                    use_handle = true;
                    break;
                }
                length += 1;
                ch = self.peek(length);
            }
            let handle = if use_handle {
                self.scan_tag_handle("tag", start)?
            } else {
                self.forward(1);
                "!".to_owned()
            };
            let suffix = self.scan_tag_uri("tag", start)?;
            (Some(handle), suffix)
        };
        let ch = self.peek(0);
        if !is_space_breakz(ch) {
            return Err(scanner_error(
                Some("while scanning a tag"),
                Some(start),
                format!("expected ' ', but found {}", repr(ch)),
                self.mark(),
            ));
        }
        let end = self.mark();
        Ok(Token {
            kind: TokenKind::Tag { handle, suffix },
            start,
            end,
        })
    }

    fn scan_block_scalar(&mut self, style: char) -> Scan<Token> {
        let folded = style == '>';
        let mut chunks = String::new();
        let start = self.mark();
        self.forward(1);
        let (chomping, increment) = self.scan_block_scalar_indicators(start)?;
        self.scan_block_scalar_ignored_line(start)?;
        let min_indent = (self.indent + 1).max(1);
        let (mut breaks, mut end, indent) = match increment {
            None => {
                let (breaks, max_indent, end) = self.scan_block_scalar_indentation();
                (breaks, end, min_indent.max(max_indent))
            }
            Some(increment) => {
                let indent = min_indent + increment - 1;
                let (breaks, end) = self.scan_block_scalar_breaks(indent);
                (breaks, end, indent)
            }
        };
        let mut line_break = String::new();
        while self.column() == indent && self.peek(0) != '\0' {
            chunks.extend(breaks.iter().map(String::as_str));
            let leading_non_space = !matches!(self.peek(0), ' ' | '\t');
            let mut length = 0;
            while !is_breakz(self.peek(length)) {
                length += 1;
            }
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            line_break = self.scan_line_break();
            (breaks, end) = self.scan_block_scalar_breaks(indent);
            if self.column() == indent && self.peek(0) != '\0' {
                if folded
                    && line_break == "\n"
                    && leading_non_space
                    && !matches!(self.peek(0), ' ' | '\t')
                {
                    if breaks.is_empty() {
                        chunks.push(' ');
                    }
                } else {
                    chunks.push_str(&line_break);
                }
            } else {
                break;
            }
        }
        if chomping != Some(false) {
            chunks.push_str(&line_break);
        }
        if chomping == Some(true) {
            chunks.extend(breaks.iter().map(String::as_str));
        }
        Ok(Token {
            kind: TokenKind::Scalar {
                value: chunks,
                plain: false,
                style: Some(style),
            },
            start,
            end,
        })
    }

    fn block_scalar_error(&self, start: Mark, problem: String) -> YamlError {
        scanner_error(
            Some("while scanning a block scalar"),
            Some(start),
            problem,
            self.mark(),
        )
    }

    /// The chomping (`+` is `Some(true)`, `-` `Some(false)`) and the indentation indicator.
    fn scan_block_scalar_indicators(&mut self, start: Mark) -> Scan<(Option<bool>, Option<i64>)> {
        let zero = "expected indentation indicator in the range 1-9, but found 0";
        let mut chomping = None;
        let mut increment = None;
        let mut ch = self.peek(0);
        if matches!(ch, '+' | '-') {
            chomping = Some(ch == '+');
            self.forward(1);
            ch = self.peek(0);
            if let Some(digit) = ch.to_digit(10) {
                if digit == 0 {
                    return Err(self.block_scalar_error(start, zero.to_owned()));
                }
                increment = Some(i64::from(digit));
                self.forward(1);
            }
        } else if let Some(digit) = ch.to_digit(10) {
            if digit == 0 {
                return Err(self.block_scalar_error(start, zero.to_owned()));
            }
            increment = Some(i64::from(digit));
            self.forward(1);
            ch = self.peek(0);
            if matches!(ch, '+' | '-') {
                chomping = Some(ch == '+');
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        if !is_space_breakz(ch) {
            return Err(self.block_scalar_error(
                start,
                format!(
                    "expected chomping or indentation indicators, but found {}",
                    repr(ch)
                ),
            ));
        }
        Ok((chomping, increment))
    }

    fn scan_block_scalar_ignored_line(&mut self, start: Mark) -> Scan<()> {
        while self.peek(0) == ' ' {
            self.forward(1);
        }
        if self.peek(0) == '#' {
            while !is_breakz(self.peek(0)) {
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        if !is_breakz(ch) {
            return Err(self.block_scalar_error(
                start,
                format!("expected a comment or a line break, but found {}", repr(ch)),
            ));
        }
        self.scan_line_break();
        Ok(())
    }

    fn scan_block_scalar_indentation(&mut self) -> (Vec<String>, i64, Mark) {
        let mut chunks = Vec::new();
        let mut max_indent = 0;
        let mut end = self.mark();
        while self.peek(0) == ' ' || is_break(self.peek(0)) {
            if self.peek(0) == ' ' {
                self.forward(1);
                max_indent = max_indent.max(self.column());
            } else {
                chunks.push(self.scan_line_break());
                end = self.mark();
            }
        }
        (chunks, max_indent, end)
    }

    fn scan_block_scalar_breaks(&mut self, indent: i64) -> (Vec<String>, Mark) {
        let mut chunks = Vec::new();
        let mut end = self.mark();
        while self.column() < indent && self.peek(0) == ' ' {
            self.forward(1);
        }
        while is_break(self.peek(0)) {
            chunks.push(self.scan_line_break());
            end = self.mark();
            while self.column() < indent && self.peek(0) == ' ' {
                self.forward(1);
            }
        }
        (chunks, end)
    }

    fn scan_flow_scalar(&mut self, style: char) -> Scan<Token> {
        let double = style == '"';
        let start = self.mark();
        let quote = self.peek(0);
        self.forward(1);
        let mut chunks = self.scan_flow_scalar_non_spaces(double, start)?;
        while self.peek(0) != quote {
            chunks.push_str(&self.scan_flow_scalar_spaces(start)?);
            chunks.push_str(&self.scan_flow_scalar_non_spaces(double, start)?);
        }
        self.forward(1);
        let end = self.mark();
        Ok(Token {
            kind: TokenKind::Scalar {
                value: chunks,
                plain: false,
                style: Some(style),
            },
            start,
            end,
        })
    }

    fn scan_flow_scalar_non_spaces(&mut self, double: bool, start: Mark) -> Scan<String> {
        let mut chunks = String::new();
        loop {
            let mut length = 0;
            while !matches!(self.peek(length), '\'' | '"' | '\\' | ' ' | '\t')
                && !is_breakz(self.peek(length))
            {
                length += 1;
            }
            if length > 0 {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
            }
            let ch = self.peek(0);
            if !double && ch == '\'' && self.peek(1) == '\'' {
                chunks.push('\'');
                self.forward(2);
            } else if (double && ch == '\'') || (!double && matches!(ch, '"' | '\\')) {
                chunks.push(ch);
                self.forward(1);
            } else if double && ch == '\\' {
                self.forward(1);
                let ch = self.peek(0);
                if let Some(replacement) = escape_replacement(ch) {
                    chunks.push(replacement);
                    self.forward(1);
                } else if let Some(length) = escape_code(ch) {
                    self.forward(1);
                    chunks.push(self.scan_escape_code(length, start)?);
                    self.forward(length);
                } else if is_break(ch) {
                    self.scan_line_break();
                    chunks.extend(self.scan_flow_scalar_breaks(start)?);
                } else {
                    return Err(scanner_error(
                        Some("while scanning a double-quoted scalar"),
                        Some(start),
                        format!("found unknown escape character {}", repr(ch)),
                        self.mark(),
                    ));
                }
            } else {
                return Ok(chunks);
            }
        }
    }

    /// `chr(int(prefix(length), 16))`: past U+10FFFF, `chr()`'s `ValueError` escapes; a lone
    /// surrogate is U+FFFD (ruling: a Rust `String` holds none).
    fn scan_escape_code(&self, length: usize, start: Mark) -> Scan<char> {
        for k in 0..length {
            if !self.peek(k).is_ascii_hexdigit() {
                return Err(scanner_error(
                    Some("while scanning a double-quoted scalar"),
                    Some(start),
                    format!(
                        "expected escape sequence of {length} hexadecimal numbers, but found {}",
                        repr(self.peek(k))
                    ),
                    self.mark(),
                ));
            }
        }
        let code = u32::from_str_radix(&self.prefix(length), 16).unwrap_or(0);
        if code > 0x0010_ffff {
            return Err(YamlError::escape(
                "chr() arg not in range(0x110000)",
                self.mark(),
            ));
        }
        Ok(char::from_u32(code).unwrap_or('\u{fffd}'))
    }

    fn scan_flow_scalar_spaces(&mut self, start: Mark) -> Scan<String> {
        let mut chunks = String::new();
        let mut length = 0;
        while matches!(self.peek(length), ' ' | '\t') {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if ch == '\0' {
            return Err(scanner_error(
                Some("while scanning a quoted scalar"),
                Some(start),
                "found unexpected end of stream",
                self.mark(),
            ));
        }
        if is_break(ch) {
            let line_break = self.scan_line_break();
            let breaks = self.scan_flow_scalar_breaks(start)?;
            if line_break != "\n" {
                chunks.push_str(&line_break);
            } else if breaks.is_empty() {
                chunks.push(' ');
            }
            chunks.extend(breaks.iter().map(String::as_str));
        } else {
            chunks.push_str(&whitespaces);
        }
        Ok(chunks)
    }

    fn scan_flow_scalar_breaks(&mut self, start: Mark) -> Scan<Vec<String>> {
        let mut chunks = Vec::new();
        loop {
            if self.at_document_separator() {
                return Err(scanner_error(
                    Some("while scanning a quoted scalar"),
                    Some(start),
                    "found unexpected document separator",
                    self.mark(),
                ));
            }
            while matches!(self.peek(0), ' ' | '\t') {
                self.forward(1);
            }
            if is_break(self.peek(0)) {
                chunks.push(self.scan_line_break());
            } else {
                return Ok(chunks);
            }
        }
    }

    /// `---` or `...` followed by a blank or the end, wherever the reader is.
    fn at_document_separator(&self) -> bool {
        let prefix = self.prefix(3);
        (prefix == "---" || prefix == "...") && is_blank_breakz(self.peek(3))
    }

    fn scan_plain(&mut self) -> Token {
        let mut chunks = String::new();
        let start = self.mark();
        let mut end = start;
        let indent = self.indent + 1;
        let mut spaces: Vec<String> = Vec::new();
        loop {
            if self.peek(0) == '#' {
                break;
            }
            let mut length = 0;
            loop {
                let ch = self.peek(length);
                if is_blank_breakz(ch)
                    || (ch == ':' && {
                        let next = self.peek(length + 1);
                        is_blank_breakz(next) || (self.flow_level != 0 && ",[]{}".contains(next))
                    })
                    || (self.flow_level != 0 && ",?[]{}".contains(ch))
                {
                    break;
                }
                length += 1;
            }
            if length == 0 {
                break;
            }
            self.allow_simple_key = false;
            chunks.extend(spaces.iter().map(String::as_str));
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            end = self.mark();
            spaces = self.scan_plain_spaces();
            if spaces.is_empty()
                || self.peek(0) == '#'
                || (self.flow_level == 0 && self.column() < indent)
            {
                break;
            }
        }
        Token {
            kind: TokenKind::Scalar {
                value: chunks,
                plain: true,
                style: None,
            },
            start,
            end,
        }
    }

    /// The spaces and breaks between a plain scalar's words; none (Python's `None`) at a
    /// document separator.
    fn scan_plain_spaces(&mut self) -> Vec<String> {
        let mut chunks = Vec::new();
        let mut length = 0;
        while self.peek(length) == ' ' {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if is_break(ch) {
            let line_break = self.scan_line_break();
            self.allow_simple_key = true;
            if self.at_document_separator() {
                return Vec::new();
            }
            let mut breaks = Vec::new();
            while self.peek(0) == ' ' || is_break(self.peek(0)) {
                if self.peek(0) == ' ' {
                    self.forward(1);
                } else {
                    breaks.push(self.scan_line_break());
                    if self.at_document_separator() {
                        return Vec::new();
                    }
                }
            }
            if line_break != "\n" {
                chunks.push(line_break);
            } else if breaks.is_empty() {
                chunks.push(" ".to_owned());
            }
            chunks.extend(breaks);
        } else if !whitespaces.is_empty() {
            chunks.push(whitespaces);
        }
        chunks
    }

    fn scan_tag_handle(&mut self, name: &str, start: Mark) -> Scan<String> {
        let context = format!("while scanning a {name}");
        let ch = self.peek(0);
        if ch != '!' {
            return Err(scanner_error(
                Some(&context),
                Some(start),
                format!("expected '!', but found {}", repr(ch)),
                self.mark(),
            ));
        }
        let mut length = 1;
        let mut ch = self.peek(length);
        if ch != ' ' {
            while is_word(ch) {
                length += 1;
                ch = self.peek(length);
            }
            if ch != '!' {
                self.forward(length);
                return Err(scanner_error(
                    Some(&context),
                    Some(start),
                    format!("expected '!', but found {}", repr(ch)),
                    self.mark(),
                ));
            }
            length += 1;
        }
        let value = self.prefix(length);
        self.forward(length);
        Ok(value)
    }

    fn scan_tag_uri(&mut self, name: &str, start: Mark) -> Scan<String> {
        let mut chunks = String::new();
        let mut length = 0;
        let mut ch = self.peek(length);
        while ch.is_ascii_alphanumeric() || "-;/?:@&=+$,_.!~*'()[]%".contains(ch) {
            if ch == '%' {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
                length = 0;
                chunks.push_str(&self.scan_uri_escapes(name, start)?);
            } else {
                length += 1;
            }
            ch = self.peek(length);
        }
        if length > 0 {
            chunks.push_str(&self.prefix(length));
            self.forward(length);
        }
        if chunks.is_empty() {
            return Err(scanner_error(
                Some(&format!("while parsing a {name}")),
                Some(start),
                format!("expected URI, but found {}", repr(ch)),
                self.mark(),
            ));
        }
        Ok(chunks)
    }

    fn scan_uri_escapes(&mut self, name: &str, start: Mark) -> Scan<String> {
        let context = format!("while scanning a {name}");
        let mut codes = Vec::new();
        let mark = self.mark();
        while self.peek(0) == '%' {
            self.forward(1);
            for k in 0..2 {
                if !self.peek(k).is_ascii_hexdigit() {
                    return Err(scanner_error(
                        Some(&context),
                        Some(start),
                        format!(
                            "expected URI escape sequence of 2 hexadecimal numbers, but found {}",
                            repr(self.peek(k))
                        ),
                        self.mark(),
                    ));
                }
            }
            codes.push(u8::from_str_radix(&self.prefix(2), 16).unwrap_or(0));
            self.forward(2);
        }
        String::from_utf8(codes).map_err(|error| {
            let message = utf8_error(error.as_bytes(), error.utf8_error());
            scanner_error(Some(&context), Some(start), message, mark)
        })
    }

    /// A line break, `\r\n`, `\r` and NEL read as `\n`; LS and PS kept; `""` for none.
    fn scan_line_break(&mut self) -> String {
        let ch = self.peek(0);
        if matches!(ch, '\r' | '\n' | '\u{85}') {
            if self.prefix(2) == "\r\n" {
                self.forward(2);
            } else {
                self.forward(1);
            }
            "\n".to_owned()
        } else if matches!(ch, '\u{2028}' | '\u{2029}') {
            self.forward(1);
            ch.to_string()
        } else {
            String::new()
        }
    }
}
