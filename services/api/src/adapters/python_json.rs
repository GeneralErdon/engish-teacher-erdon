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
        depth: 0,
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
    use serde_json::{Number, Value};
    match value {
        PyValue::None => Value::Null,
        PyValue::Bool(flag) => Value::Bool(*flag),
        PyValue::Int(digits) => digits
            .parse::<i64>()
            .map(Number::from)
            .or_else(|_| digits.parse::<u64>().map(Number::from))
            .ok()
            .or_else(|| digits.parse::<f64>().ok().and_then(Number::from_f64))
            .map_or(Value::Null, Value::Number),
        PyValue::Float(float) => Number::from_f64(*float).map_or(Value::Null, Value::Number),
        PyValue::Str(points) => Value::String(text_of(points)),
        PyValue::List(items) => Value::Array(items.iter().map(to_serde).collect()),
        PyValue::Dict(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| (text_of(key), to_serde(value)))
                .collect(),
        ),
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
    /// How many lists and dicts are open.
    depth: usize,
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
    fn value(&mut self) -> Parsed<PyValue> {
        let start = self.at;
        match self.peek() {
            None => Err(expecting_value(start)),
            Some('"') => self.string().map(PyValue::Str),
            Some('{') => self.object(),
            Some('[') => self.array(),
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

    /// One more list or dict open, if within [`MAX_DEPTH`].
    fn nested(&mut self) -> Parsed<()> {
        if self.depth >= MAX_DEPTH {
            return Err(Failure::Other);
        }
        self.depth += 1;
        Ok(())
    }

    fn object(&mut self) -> Parsed<PyValue> {
        self.nested()?;
        let value = self.object_entries();
        self.depth -= 1;
        value
    }

    fn array(&mut self) -> Parsed<PyValue> {
        self.nested()?;
        let value = self.array_items();
        self.depth -= 1;
        value
    }

    fn object_entries(&mut self) -> Parsed<PyValue> {
        self.at += 1;
        let mut entries: Vec<(Vec<u32>, PyValue)> = Vec::new();
        // Where each key sits in `entries`: a repeated key keeps its first place and takes the
        // last value (a dict's order), found in constant time.
        let mut places: HashMap<Vec<u32>, usize> = HashMap::new();
        self.whitespace();
        if self.peek() == Some('}') {
            self.at += 1;
            return Ok(PyValue::Dict(entries));
        }
        loop {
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
            let value = self.value()?;
            match places.entry(key) {
                Entry::Occupied(place) => entries[*place.get()].1 = value,
                Entry::Vacant(place) => {
                    entries.push((place.key().clone(), value));
                    place.insert(entries.len() - 1);
                }
            }
            self.whitespace();
            match self.peek() {
                Some('}') => {
                    self.at += 1;
                    return Ok(PyValue::Dict(entries));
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
            if self.peek() == Some('}') {
                return Err(Failure::At {
                    at: comma,
                    msg: "Illegal trailing comma before end of object",
                });
            }
        }
    }

    fn array_items(&mut self) -> Parsed<PyValue> {
        self.at += 1;
        let mut items = Vec::new();
        self.whitespace();
        if self.peek() == Some(']') {
            self.at += 1;
            return Ok(PyValue::List(items));
        }
        loop {
            items.push(self.value()?);
            self.whitespace();
            match self.peek() {
                Some(']') => {
                    self.at += 1;
                    return Ok(PyValue::List(items));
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
            if self.peek() == Some(']') {
                return Err(Failure::At {
                    at: comma,
                    msg: "Illegal trailing comma before end of array",
                });
            }
        }
    }
}
