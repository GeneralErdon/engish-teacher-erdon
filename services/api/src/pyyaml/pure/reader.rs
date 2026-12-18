//! PyYAML 6.0.3's `Reader` for a `str`: the text as code points, ending with `'\0'`, and the
//! position in it.

use super::super::event::Mark;
use super::super::{ErrorKind, YamlError};

/// `Reader`, its buffer the whole text and a final `'\0'`.
#[derive(Debug, Clone)]
pub struct Reader {
    buffer: Vec<char>,
    pointer: usize,
    index: u64,
    line: u64,
    column: u64,
}

impl Reader {
    /// `Reader(text)`: `check_printable` over the whole text first.
    ///
    /// # Errors
    /// A `ReaderError`, for a character outside `NON_PRINTABLE`'s allowed set. `_load` finds no
    /// problem and no mark on it, so it has none.
    pub fn new(text: &str) -> Result<Self, YamlError> {
        if text.chars().any(|c| !printable(c)) {
            return Err(YamlError {
                problem: None,
                problem_mark: None,
                context: None,
                context_mark: None,
                kind: ErrorKind::Yaml,
            });
        }
        let mut buffer: Vec<char> = text.chars().collect();
        buffer.push('\0');
        Ok(Self {
            buffer,
            pointer: 0,
            index: 0,
            line: 0,
            column: 0,
        })
    }

    /// The character `index` places ahead; `'\0'` past the end (ruling: Python's raises
    /// `IndexError` there, which the scanner never reaches).
    #[must_use]
    pub fn peek(&self, index: usize) -> char {
        self.buffer
            .get(self.pointer.saturating_add(index))
            .copied()
            .unwrap_or('\0')
    }

    /// The next `length` characters, fewer at the end.
    #[must_use]
    pub fn prefix(&self, length: usize) -> String {
        let end = self.pointer.saturating_add(length).min(self.buffer.len());
        self.buffer
            .get(self.pointer..end)
            .map(|chars| chars.iter().collect())
            .unwrap_or_default()
    }

    /// Moves `length` characters on. `\n`, NEL, LS, PS and a `\r` not followed by `\n` start a
    /// line; a BOM counts in the index but not in the column.
    pub fn forward(&mut self, length: usize) {
        for _ in 0..length {
            let Some(&ch) = self.buffer.get(self.pointer) else {
                return;
            };
            self.pointer += 1;
            self.index += 1;
            if matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
                || (ch == '\r' && self.peek(0) != '\n')
            {
                self.line += 1;
                self.column = 0;
            } else if ch != '\u{feff}' {
                self.column += 1;
            }
        }
    }

    /// `get_mark()`: where the reader is.
    #[must_use]
    pub fn get_mark(&self) -> Mark {
        Mark {
            index: self.index,
            line: self.line,
            column: self.column,
        }
    }

    /// Code points read so far.
    #[must_use]
    pub fn index(&self) -> u64 {
        self.index
    }

    /// The line, 0-based.
    #[must_use]
    pub fn line(&self) -> u64 {
        self.line
    }

    /// The column, 0-based.
    #[must_use]
    pub fn column(&self) -> u64 {
        self.column
    }
}

/// `NON_PRINTABLE`'s allowed set: tab, line feed, carriage return, printable ASCII, NEL, and
/// the rest of Unicode but the C1 controls, surrogates, U+FFFE and U+FFFF.
fn printable(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\r'
            | ' '..='~'
            | '\u{85}'
            | '\u{a0}'..='\u{d7ff}'
            | '\u{e000}'..='\u{fffd}'
            | '\u{10000}'..='\u{10ffff}'
    )
}
