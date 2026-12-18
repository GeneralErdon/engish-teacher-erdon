//! JSON as Python's `json.loads` reads it, and printed as Python's `str()` prints the result: what
//! the providers' SDKs put in their error messages. Unlike `serde_json`, integers of any size and
//! `-0` stay integers, `NaN`, `Infinity` and `-Infinity` are numbers, and a lone surrogate
//! (`"\ud800"`) is a character.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

pub(crate) use vt_contracts::python::{PyValue, str_of, text_of};

/// The deepest nesting read: deeper bodies are not JSON here (Python stopped with a
/// `RecursionError`, and the SDKs quoted the text). Keeps the reader and the printer within a
/// worker thread's stack.
const MAX_DEPTH: usize = 1000;

/// Python's `int()` refuses longer numbers (`sys.get_int_max_str_digits()`).
const MAX_INT_DIGITS: usize = 4300;

/// Why `json.loads` raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A `JSONDecodeError` at this character offset, with its `msg`.
    At { at: usize, msg: &'static str },
    /// Nested deeper than [`MAX_DEPTH`] (Python's `RecursionError`), or an integer longer than
    /// Python's `int()` takes (a `ValueError`): not a decode error.
    Other,
}

/// `json.loads(text)`, or `None` where it raises.
pub(crate) fn loads(text: &str) -> Option<PyValue> {
    parse(text).ok()
}

/// `json.loads(text)` with the error it raises: the offsets are those of `CPython`'s C scanner.
pub(crate) fn parse(text: &str) -> Result<PyValue, Failure> {
    if text.starts_with('\u{feff}') {
        return Err(Failure::At {
            at: 0,
            msg: "Unexpected UTF-8 BOM (decode using utf-8-sig)",
        });
    }
    let chars: Vec<char> = text.chars().collect();
    let mut parser = Parser {
        chars: &chars,
        at: 0,
    };
    parser.whitespace();
    let value = parser.value()?;
    parser.whitespace();
    if parser.at == chars.len() {
        Ok(value)
    } else {
        Err(Failure::At {
            at: parser.at,
            msg: "Extra data",
        })
    }
}

/// The value as `serde_json` holds it, for the request validators: an integer too large for 64
/// bits becomes a float, a non-finite float `null`, a lone surrogate U+FFFD.
pub(crate) fn to_serde(value: &PyValue) -> serde_json::Value {
    to_serde_with(value, |points, _| {
        serde_json::Value::String(text_of(points))
    })
}

/// Drops `value` in a loop: `serde_json`'s own drop recurses once per level, and a body nested
/// 1000 deep would take that much of a worker thread's stack.
pub(crate) fn drop_flat(value: serde_json::Value) {
    use serde_json::Value;
    let mut nested = vec![value];
    while let Some(value) = nested.pop() {
        match value {
            Value::Array(items) => nested.extend(items),
            Value::Object(entries) => nested.extend(entries.into_iter().map(|(_, item)| item)),
            _ => {}
        }
    }
}

/// Where a value sits below the top: a list's index or a dict's key.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Index(usize),
    Key(String),
}

/// [`to_serde`], each string made by `string` from its code points and where it sits (nowhere
/// at the top). In a loop, not by recursion: a value nested 1000 deep takes no more of the
/// thread's stack than a flat one.
pub(crate) fn to_serde_with(
    value: &PyValue,
    mut string: impl FnMut(&[u32], &[Step]) -> serde_json::Value,
) -> serde_json::Value {
    use serde_json::{Map, Number, Value};

    /// A list or dict being converted, with its items or entries still to go.
    enum Open<'a> {
        List(std::slice::Iter<'a, PyValue>, Vec<Value>),
        Dict(
            std::slice::Iter<'a, (Vec<u32>, PyValue)>,
            Map<String, Value>,
        ),
    }

    let mut open: Vec<Open<'_>> = Vec::new();
    // Where `next` sits: one step per open list or dict.
    let mut path: Vec<Step> = Vec::new();
    let mut next = value;
    loop {
        let mut done = match next {
            PyValue::None => Some(Value::Null),
            PyValue::Bool(flag) => Some(Value::Bool(*flag)),
            PyValue::Int(digits) => Some(
                digits
                    .parse::<i64>()
                    .map(Number::from)
                    .or_else(|_| digits.parse::<u64>().map(Number::from))
                    .ok()
                    .or_else(|| digits.parse::<f64>().ok().and_then(Number::from_f64))
                    .map_or(Value::Null, Value::Number),
            ),
            PyValue::Float(float) => {
                Some(Number::from_f64(*float).map_or(Value::Null, Value::Number))
            }
            PyValue::Str(points) => Some(string(points, &path)),
            PyValue::List(items) => {
                open.push(Open::List(items.iter(), Vec::with_capacity(items.len())));
                None
            }
            PyValue::Dict(entries) => {
                open.push(Open::Dict(entries.iter(), Map::new()));
                None
            }
        };
        // `done` goes into the innermost open list or dict, which then gives its next value, or
        // closes and is done in turn.
        loop {
            let Some(innermost) = open.last_mut() else {
                return done.unwrap_or(Value::Null);
            };
            if let Some(value) = done.take() {
                match (innermost, path.pop()) {
                    (Open::List(_, items), _) => items.push(value),
                    (Open::Dict(_, entries), Some(Step::Key(key))) => {
                        entries.insert(key, value);
                    }
                    (Open::Dict(..), _) => unreachable!("a dict's value sits at its key"),
                }
            }
            let following = match open.last_mut() {
                Some(Open::List(items, built)) => {
                    items.next().map(|item| (Step::Index(built.len()), item))
                }
                Some(Open::Dict(entries, _)) => entries
                    .next()
                    .map(|(key, item)| (Step::Key(text_of(key)), item)),
                None => unreachable!("the innermost open value was just filled"),
            };
            if let Some((step, item)) = following {
                path.push(step);
                next = item;
                break;
            }
            done = open.pop().map(|closed| match closed {
                Open::List(_, items) => Value::Array(items),
                Open::Dict(_, entries) => Value::Object(entries),
            });
        }
    }
}

/// "Expecting value", at `at`.
const fn expecting_value(at: usize) -> Failure {
    Failure::At {
        at,
        msg: "Expecting value",
    }
}

/// "Invalid \\uXXXX escape", at `at`.
const fn invalid_u_escape(at: usize) -> Failure {
    Failure::At {
        at,
        msg: "Invalid \\uXXXX escape",
    }
}

struct Parser<'a> {
    chars: &'a [char],
    at: usize,
}

type Parsed<T> = Result<T, Failure>;

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &str) -> bool {
        let word: Vec<char> = word.chars().collect();
        if self.chars[self.at..].starts_with(&word) {
            self.at += word.len();
            true
        } else {
            false
        }
    }

    /// `scan_once`: a value starting here, or `StopIteration` at its start ("Expecting value").
    /// The lists and dicts it holds are read in a loop, not by recursion.
    fn value(&mut self) -> Parsed<PyValue> {
        let mut open: Vec<Open> = Vec::new();
        loop {
            let Some(mut done) = self.start(&mut open)? else {
                continue;
            };
            // `done` goes into the innermost open list or dict, which may close in turn.
            loop {
                match open.last_mut() {
                    None => return Ok(done),
                    Some(Open::List(items)) => {
                        items.push(done);
                        if self.next_or_close(']')?.is_none() {
                            break;
                        }
                    }
                    Some(Open::Dict {
                        entries,
                        places,
                        key,
                    }) => {
                        match places.entry(std::mem::take(key)) {
                            Entry::Occupied(place) => entries[*place.get()].1 = done,
                            Entry::Vacant(place) => {
                                entries.push((place.key().clone(), done));
                                place.insert(entries.len() - 1);
                            }
                        }
                        if self.next_or_close('}')?.is_none() {
                            *key = self.key()?;
                            break;
                        }
                    }
                }
                done = match open.pop() {
                    Some(Open::List(items)) => PyValue::List(items),
                    Some(Open::Dict { entries, .. }) => PyValue::Dict(entries),
                    None => unreachable!("the innermost open value was just read"),
                };
            }
        }
    }

    /// A value starting here: a scalar or an empty list or dict (`Some`), or a list or dict
    /// opened on `open` (`None`).
    fn start(&mut self, open: &mut Vec<Open>) -> Parsed<Option<PyValue>> {
        let start = self.at;
        match self.peek() {
            None => Err(expecting_value(start)),
            Some('"') => self.string().map(|points| Some(PyValue::Str(points))),
            Some('{') => self.open(open, '}'),
            Some('[') => self.open(open, ']'),
            _ => self.scalar().map(Some),
        }
    }

    /// `null`, `true`, `false`, the non-finite floats or a number, starting here.
    fn scalar(&mut self) -> Parsed<PyValue> {
        let start = self.at;
        match self.peek() {
            None => Err(expecting_value(start)),
            Some('n') if self.literal("null") => Ok(PyValue::None),
            Some('t') if self.literal("true") => Ok(PyValue::Bool(true)),
            Some('f') if self.literal("false") => Ok(PyValue::Bool(false)),
            Some('N') if self.literal("NaN") => Ok(PyValue::Float(f64::NAN)),
            Some('I') if self.literal("Infinity") => Ok(PyValue::Float(f64::INFINITY)),
            Some('-') if self.literal("-Infinity") => Ok(PyValue::Float(f64::NEG_INFINITY)),
            Some(_) => self.number().ok_or(expecting_value(start))?,
        }
    }

    /// `-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`: an int without a fraction or an exponent.
    /// `None` when there is no number here; `Some(Err)` for an int `int()` refuses.
    fn number(&mut self) -> Option<Parsed<PyValue>> {
        let start = self.at;
        if self.peek() == Some('-') {
            self.at += 1;
        }
        match self.peek() {
            Some('0') => self.at += 1,
            Some('1'..='9') => self.digits(),
            _ => {
                self.at = start;
                return None;
            }
        }
        let integer_end = self.at;
        let mut float = false;
        if self.peek() == Some('.')
            && self
                .chars
                .get(self.at + 1)
                .is_some_and(char::is_ascii_digit)
        {
            self.at += 1;
            self.digits();
            float = true;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let mark = self.at;
            self.at += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.at += 1;
            }
            if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.digits();
                float = true;
            } else {
                self.at = mark;
            }
        }
        let text: String = self.chars[start..self.at].iter().collect();
        if float {
            return Some(Ok(PyValue::Float(text.parse().unwrap_or(f64::NAN))));
        }
        let integer: String = self.chars[start..integer_end].iter().collect();
        if integer.trim_start_matches('-').len() > MAX_INT_DIGITS {
            return Some(Err(Failure::Other));
        }
        Some(Ok(PyValue::Int(if integer == "-0" {
            "0".to_owned()
        } else {
            integer
        })))
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
    }

    /// Four hex digits from `from`, if they are there.
    fn hex4(&self, from: usize) -> Option<u32> {
        let hex: String = self.chars.get(from..from + 4)?.iter().collect();
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(&hex, 16).ok()
    }

    /// `scanstring` in strict mode, from the opening quote: no raw control characters,
    /// `😀` pairs joined, lone surrogates kept. Errors at the C scanner's offsets.
    fn string(&mut self) -> Parsed<Vec<u32>> {
        let begin = self.at;
        let length = self.chars.len();
        self.at += 1;
        let mut points = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(Failure::At {
                    at: begin,
                    msg: "Unterminated string starting at",
                });
            };
            match c {
                '"' => {
                    self.at += 1;
                    return Ok(points);
                }
                '\\' => {
                    let backslash = self.at;
                    let Some(escape) = self.chars.get(backslash + 1).copied() else {
                        return Err(Failure::At {
                            at: begin,
                            msg: "Unterminated string starting at",
                        });
                    };
                    if escape != 'u' {
                        let point = match escape {
                            '"' => u32::from('"'),
                            '\\' => u32::from('\\'),
                            '/' => u32::from('/'),
                            'b' => 0x08,
                            'f' => 0x0c,
                            'n' => 0x0a,
                            'r' => 0x0d,
                            't' => 0x09,
                            _ => {
                                return Err(Failure::At {
                                    at: backslash,
                                    msg: "Invalid \\escape",
                                });
                            }
                        };
                        points.push(point);
                        self.at = backslash + 2;
                        continue;
                    }
                    // "Invalid \uXXXX escape", at the `u`; it needs one more character after.
                    let u = backslash + 1;
                    let end = u + 5;
                    if end >= length {
                        return Err(invalid_u_escape(u));
                    }
                    let Some(mut point) = self.hex4(u + 1) else {
                        return Err(invalid_u_escape(u));
                    };
                    let mut after = end;
                    if (0xd800..=0xdbff).contains(&point)
                        && end + 6 < length
                        && self.chars[end] == '\\'
                        && self.chars[end + 1] == 'u'
                    {
                        let Some(low) = self.hex4(end + 2) else {
                            return Err(invalid_u_escape(end + 1));
                        };
                        if (0xdc00..=0xdfff).contains(&low) {
                            point = 0x10000 + ((point - 0xd800) << 10) + (low - 0xdc00);
                            after = end + 6;
                        }
                    }
                    points.push(point);
                    self.at = after;
                }
                _ if u32::from(c) <= 0x1f => {
                    return Err(Failure::At {
                        at: self.at,
                        msg: "Invalid control character at",
                    });
                }
                _ => {
                    points.push(u32::from(c));
                    self.at += 1;
                }
            }
        }
    }

    /// A list or dict opening here, if within [`MAX_DEPTH`]: an empty one is a value at once,
    /// any other is pushed on `open`, to be filled by the values that follow.
    fn open(&mut self, open: &mut Vec<Open>, closing: char) -> Parsed<Option<PyValue>> {
        if open.len() >= MAX_DEPTH {
            return Err(Failure::Other);
        }
        self.at += 1;
        self.whitespace();
        if self.peek() == Some(closing) {
            self.at += 1;
            return Ok(Some(if closing == ']' {
                PyValue::List(Vec::new())
            } else {
                PyValue::Dict(Vec::new())
            }));
        }
        open.push(if closing == ']' {
            Open::List(Vec::new())
        } else {
            Open::Dict {
                entries: Vec::new(),
                places: HashMap::new(),
                key: self.key()?,
            }
        });
        Ok(None)
    }

    /// A dict's key and its `:`, up to the start of its value.
    fn key(&mut self) -> Parsed<Vec<u32>> {
        if self.peek() != Some('"') {
            return Err(Failure::At {
                at: self.at,
                msg: "Expecting property name enclosed in double quotes",
            });
        }
        let key = self.string()?;
        self.whitespace();
        if self.peek() != Some(':') {
            return Err(Failure::At {
                at: self.at,
                msg: "Expecting ':' delimiter",
            });
        }
        self.at += 1;
        self.whitespace();
        Ok(key)
    }

    /// After a list's item or a dict's value: `,` and the start of the next one (`None`), or
    /// the closing bracket (`Some(())`).
    fn next_or_close(&mut self, closing: char) -> Parsed<Option<()>> {
        self.whitespace();
        match self.peek() {
            Some(c) if c == closing => {
                self.at += 1;
                return Ok(Some(()));
            }
            Some(',') => {}
            _ => {
                return Err(Failure::At {
                    at: self.at,
                    msg: "Expecting ',' delimiter",
                });
            }
        }
        let comma = self.at;
        self.at += 1;
        self.whitespace();
        if self.peek() == Some(closing) {
            return Err(Failure::At {
                at: comma,
                msg: if closing == ']' {
                    "Illegal trailing comma before end of array"
                } else {
                    "Illegal trailing comma before end of object"
                },
            });
        }
        Ok(None)
    }
}

/// A list or dict being read, outermost first: the reader keeps them here rather than on the
/// call stack, so that 1000 levels take no more of a thread's stack than one.
enum Open {
    List(Vec<PyValue>),
    Dict {
        entries: Vec<(Vec<u32>, PyValue)>,
        /// Where each key sits in `entries`: a repeated key keeps its first place and takes
        /// the last value (a dict's order), found in constant time.
        places: HashMap<Vec<u32>, usize>,
        /// The key whose value is being read.
        key: Vec<u32>,
    },
}
