//! `.env` files read as python-dotenv reads them, the reader pydantic-settings used.
//!
//! `NAME=value` lines, an optional `export`, single or double quotes (which may span lines and
//! take backslash escapes), `#` comments, and `${NAME}` or `${NAME:-default}` taken from an
//! earlier line or else from the environment. A `$` without braces is kept. A line it cannot
//! read is skipped, as python-dotenv skips it.

use std::collections::BTreeMap;

/// Every assignment of `text`, in order, with its variables resolved. A name without `=` has no
/// value.
pub(super) fn assignments(
    text: &str,
    environment: &BTreeMap<String, String>,
) -> Vec<(String, Option<String>)> {
    // Python reads the file with universal newlines and drops a byte order mark.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let chars: Vec<char> = text.chars().collect();
    let mut reader = Reader {
        chars: &chars,
        at: 0,
    };
    let mut found = Vec::new();
    while reader.at < chars.len() {
        if let Some(assignment) = reader.binding() {
            found.push(assignment);
        }
    }
    resolve(found, environment)
}

/// Python's `str.isspace`, which its regular expressions' `\s` follows.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn is_inline_space(c: char) -> bool {
    is_space(c) && c != '\n'
}

/// python-dotenv gives up on the line.
struct Unreadable;

struct Reader<'a> {
    chars: &'a [char],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    /// Moves past the characters that `keep` accepts; how many there were.
    fn skip(&mut self, keep: impl Fn(char) -> bool) -> usize {
        let start = self.at;
        while self.peek().is_some_and(&keep) {
            self.at += 1;
        }
        self.at - start
    }

    fn text(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }

    /// The next binding: an assignment, or `None` for blank lines, a comment or a line that
    /// cannot be read (skipped up to its end).
    fn binding(&mut self) -> Option<(String, Option<String>)> {
        self.skip(is_space);
        self.peek()?;
        if let Ok(binding) = self.assignment() {
            binding
        } else {
            self.skip(|c| c != '\n');
            if self.peek() == Some('\n') {
                self.at += 1;
            }
            None
        }
    }

    fn assignment(&mut self) -> Result<Option<(String, Option<String>)>, Unreadable> {
        self.export();
        let key = self.key()?;
        self.skip(is_inline_space);
        let value = if self.peek() == Some('=') {
            self.at += 1;
            let spaced = self.skip(is_inline_space) > 0;
            // `KEY= # comment` is empty; `KEY=#x` is `#x`.
            if spaced && self.peek() == Some('#') {
                Some(String::new())
            } else {
                Some(self.value()?)
            }
        } else {
            None
        };
        self.comment();
        self.end_of_line()?;
        Ok(key.map(|key| (key, value)))
    }

    /// `export` followed by spaces, if there.
    fn export(&mut self) {
        const EXPORT: [char; 6] = ['e', 'x', 'p', 'o', 'r', 't'];
        let after = self.at + EXPORT.len();
        if self.chars[self.at..].starts_with(&EXPORT)
            && self.chars.get(after).copied().is_some_and(is_inline_space)
        {
            self.at = after;
            self.skip(is_inline_space);
        }
    }

    /// `None` for a comment line.
    fn key(&mut self) -> Result<Option<String>, Unreadable> {
        match self.peek() {
            Some('#') => Ok(None),
            Some('\'') => {
                let start = self.at + 1;
                let mut end = start;
                while self.chars.get(end).is_some_and(|&c| c != '\'') {
                    end += 1;
                }
                if end == start || end == self.chars.len() {
                    return Err(Unreadable);
                }
                self.at = end + 1;
                Ok(Some(self.text(start, end)))
            }
            _ => {
                let start = self.at;
                if self.skip(|c| c != '=' && c != '#' && !is_space(c)) == 0 {
                    return Err(Unreadable);
                }
                Ok(Some(self.text(start, self.at)))
            }
        }
    }

    fn value(&mut self) -> Result<String, Unreadable> {
        match self.peek() {
            Some(quote @ ('\'' | '"')) => {
                let start = self.at + 1;
                let mut end = start;
                loop {
                    match self.chars.get(end) {
                        Some('\\') if end + 1 < self.chars.len() => end += 2,
                        Some(&c) if c == quote => break,
                        Some('\\') | None => return Err(Unreadable),
                        Some(_) => end += 1,
                    }
                }
                self.at = end + 1;
                Ok(unescape(&self.chars[start..end], quote))
            }
            None | Some('\n') => Ok(String::new()),
            Some(_) => {
                let start = self.at;
                self.skip(|c| c != '\n');
                Ok(unquoted(&self.chars[start..self.at]))
            }
        }
    }

    /// Spaces and a `#` comment up to the end of the line, if there.
    fn comment(&mut self) {
        let start = self.at;
        self.skip(is_inline_space);
        if self.peek() == Some('#') {
            self.skip(|c| c != '\n');
        } else {
            self.at = start;
        }
    }

    fn end_of_line(&mut self) -> Result<(), Unreadable> {
        self.skip(is_inline_space);
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.at += 1;
                Ok(())
            }
            Some(_) => Err(Unreadable),
        }
    }
}

/// A quoted value's escapes: `\\` and `\'` inside single quotes; those, `\"` and
/// `\a \b \f \n \r \t \v` inside double quotes. Any other backslash stays.
fn unescape(raw: &[char], quote: char) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        let escaped = match raw.get(index + 1) {
            Some(&next) if raw[index] == '\\' => match (quote, next) {
                (_, '\\') => Some('\\'),
                (_, '\'') => Some('\''),
                ('"', '"') => Some('"'),
                ('"', 'a') => Some('\u{7}'),
                ('"', 'b') => Some('\u{8}'),
                ('"', 'f') => Some('\u{c}'),
                ('"', 'n') => Some('\n'),
                ('"', 'r') => Some('\r'),
                ('"', 't') => Some('\t'),
                ('"', 'v') => Some('\u{b}'),
                _ => None,
            },
            _ => None,
        };
        if let Some(escaped) = escaped {
            text.push(escaped);
            index += 2;
        } else {
            text.push(raw[index]);
            index += 1;
        }
    }
    text
}

/// An unquoted value: up to a `#` that follows a space, without the trailing spaces.
fn unquoted(part: &[char]) -> String {
    let comment = (1..part.len()).find(|&index| part[index] == '#' && is_space(part[index - 1]));
    let mut end = comment.unwrap_or(part.len());
    while end > 0 && is_space(part[end - 1]) {
        end -= 1;
    }
    part[..end].iter().collect()
}

/// `${NAME}` and `${NAME:-default}` in every value: an earlier line's value first, then the
/// environment's, then the default, else nothing.
fn resolve(
    found: Vec<(String, Option<String>)>,
    environment: &BTreeMap<String, String>,
) -> Vec<(String, Option<String>)> {
    let mut earlier: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut resolved = Vec::with_capacity(found.len());
    for (name, value) in found {
        let value = value.map(|value| interpolate(&value, &earlier, environment));
        earlier.insert(name.clone(), value.clone());
        resolved.push((name, value));
    }
    resolved
}

fn interpolate(
    value: &str,
    earlier: &BTreeMap<String, Option<String>>,
    environment: &BTreeMap<String, String>,
) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut text = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        if let Some((name, default, end)) = variable(&chars, index) {
            let found = match earlier.get(&name) {
                Some(value) => value.clone().unwrap_or_default(),
                None => environment
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| default.unwrap_or_default()),
            };
            text.push_str(&found);
            index = end;
        } else {
            text.push(chars[index]);
            index += 1;
        }
    }
    text
}

/// `${NAME}` or `${NAME:-default}` starting at `start`: the name, the default and where it ends.
fn variable(chars: &[char], start: usize) -> Option<(String, Option<String>, usize)> {
    if chars.get(start) != Some(&'$') || chars.get(start + 1) != Some(&'{') {
        return None;
    }
    let name_start = start + 2;
    let mut index = name_start;
    while chars.get(index).is_some_and(|&c| c != '}' && c != ':') {
        index += 1;
    }
    let name: String = chars[name_start..index].iter().collect();
    match chars.get(index) {
        Some('}') => Some((name, None, index + 1)),
        Some(':') if chars.get(index + 1) == Some(&'-') => {
            let default_start = index + 2;
            let mut end = default_start;
            while chars.get(end).is_some_and(|&c| c != '}') {
                end += 1;
            }
            (end < chars.len()).then(|| {
                let default = chars[default_start..end].iter().collect();
                (name, Some(default), end + 1)
            })
        }
        _ => None,
    }
}
