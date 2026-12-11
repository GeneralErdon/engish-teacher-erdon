//! JSON as Python's `json.loads` reads it, and printed as Python's `str()` prints the result: what
//! the providers' SDKs put in their error messages. Unlike `serde_json`, integers of any size and
//! `-0` stay integers, `NaN`, `Infinity` and `-Infinity` are numbers, and a lone surrogate
//! (`"\ud800"`) is a character.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;

/// The deepest nesting read: deeper bodies are not JSON here (Python stopped with a
/// `RecursionError`, and the SDKs quoted the text). Keeps the reader and the printer within a
/// worker thread's stack.
const MAX_DEPTH: usize = 1000;

/// Python's `int()` refuses longer numbers (`sys.get_int_max_str_digits()`).
const MAX_INT_DIGITS: usize = 4300;

/// A parsed value, as Python holds it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PyValue {
    None,
    Bool(bool),
    /// The digits, with a `-` for a negative number (`-0` is `0`).
    Int(String),
    Float(f64),
    /// Code points; lone surrogates included.
    Str(Vec<u32>),
    List(Vec<PyValue>),
    /// In first-seen order; a repeated key keeps its place and takes the last value.
    Dict(Vec<(Vec<u32>, PyValue)>),
}

/// Why `json.loads` raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A `JSONDecodeError` at this character offset.
    At(usize),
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
        // "Extra data".
        Err(Failure::At(parser.at))
    }
}

/// Python's `str()` of a parsed value: a string as it is, anything else as its `repr()`.
pub(crate) fn str_of(value: &PyValue) -> String {
    match value {
        PyValue::Str(points) => text_of(points),
        other => repr(other),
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

pub(crate) fn text_of(points: &[u32]) -> String {
    points
        .iter()
        .map(|&point| char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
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
            None => Err(Failure::At(start)),
            Some('"') => self.string().map(PyValue::Str),
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('n') if self.literal("null") => Ok(PyValue::None),
            Some('t') if self.literal("true") => Ok(PyValue::Bool(true)),
            Some('f') if self.literal("false") => Ok(PyValue::Bool(false)),
            Some('N') if self.literal("NaN") => Ok(PyValue::Float(f64::NAN)),
            Some('I') if self.literal("Infinity") => Ok(PyValue::Float(f64::INFINITY)),
            Some('-') if self.literal("-Infinity") => Ok(PyValue::Float(f64::NEG_INFINITY)),
            Some(_) => self.number().ok_or(Failure::At(start))?,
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
                // "Unterminated string starting at".
                return Err(Failure::At(begin));
            };
            match c {
                '"' => {
                    self.at += 1;
                    return Ok(points);
                }
                '\\' => {
                    let backslash = self.at;
                    let Some(escape) = self.chars.get(backslash + 1).copied() else {
                        return Err(Failure::At(begin));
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
                            // "Invalid \escape", at the backslash.
                            _ => return Err(Failure::At(backslash)),
                        };
                        points.push(point);
                        self.at = backslash + 2;
                        continue;
                    }
                    // "Invalid \uXXXX escape", at the `u`; it needs one more character after.
                    let u = backslash + 1;
                    let end = u + 5;
                    if end >= length {
                        return Err(Failure::At(u));
                    }
                    let Some(mut point) = self.hex4(u + 1) else {
                        return Err(Failure::At(u));
                    };
                    let mut after = end;
                    if (0xd800..=0xdbff).contains(&point)
                        && end + 6 < length
                        && self.chars[end] == '\\'
                        && self.chars[end + 1] == 'u'
                    {
                        let Some(low) = self.hex4(end + 2) else {
                            return Err(Failure::At(end + 1));
                        };
                        if (0xdc00..=0xdfff).contains(&low) {
                            point = 0x10000 + ((point - 0xd800) << 10) + (low - 0xdc00);
                            after = end + 6;
                        }
                    }
                    points.push(point);
                    self.at = after;
                }
                // "Invalid control character at".
                _ if u32::from(c) <= 0x1f => return Err(Failure::At(self.at)),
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
            // "Expecting property name enclosed in double quotes".
            if self.peek() != Some('"') {
                return Err(Failure::At(self.at));
            }
            let key = self.string()?;
            self.whitespace();
            // "Expecting ':' delimiter".
            if self.peek() != Some(':') {
                return Err(Failure::At(self.at));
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
                // "Expecting ',' delimiter".
                _ => return Err(Failure::At(self.at)),
            }
            let comma = self.at;
            self.at += 1;
            self.whitespace();
            // "Illegal trailing comma before end of object".
            if self.peek() == Some('}') {
                return Err(Failure::At(comma));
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
                // "Expecting ',' delimiter".
                _ => return Err(Failure::At(self.at)),
            }
            let comma = self.at;
            self.at += 1;
            self.whitespace();
            // "Illegal trailing comma before end of array".
            if self.peek() == Some(']') {
                return Err(Failure::At(comma));
            }
        }
    }
}

/// Python's `repr()`.
fn repr(value: &PyValue) -> String {
    match value {
        PyValue::None => "None".to_owned(),
        PyValue::Bool(true) => "True".to_owned(),
        PyValue::Bool(false) => "False".to_owned(),
        PyValue::Int(digits) => digits.clone(),
        PyValue::Float(float) => float_repr(*float),
        PyValue::Str(points) => string_repr(points),
        PyValue::List(items) => {
            let items: Vec<String> = items.iter().map(repr).collect();
            format!("[{}]", items.join(", "))
        }
        PyValue::Dict(entries) => {
            let entries: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{}: {}", string_repr(key), repr(value)))
                .collect();
            format!("{{{}}}", entries.join(", "))
        }
    }
}

/// Python's `repr()` of a float: the shortest digits that read back, in scientific notation
/// below 1e-4 and from 1e16.
fn float_repr(float: f64) -> String {
    if float.is_nan() {
        return "nan".to_owned();
    }
    if float.is_infinite() {
        return if float > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    // `{:e}` gives the shortest digits that read back: `-1.5e-5`.
    let scientific = format!("{float:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .unwrap_or((scientific.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if !(-4..16).contains(&exponent) {
        let (first, rest) = digits.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        return format!(
            "{sign}{first}{fraction}e{exponent_sign}{:02}",
            exponent.unsigned_abs()
        );
    }
    let point = exponent + 1;
    let (whole, fraction) = if point <= 0 {
        let zeros = "0".repeat(usize::try_from(-point).unwrap_or(0));
        ("0".to_owned(), format!("{zeros}{digits}"))
    } else {
        let point = usize::try_from(point).unwrap_or(0);
        if digits.len() <= point {
            (
                format!("{digits}{}", "0".repeat(point - digits.len())),
                String::new(),
            )
        } else {
            (digits[..point].to_owned(), digits[point..].to_owned())
        }
    };
    let fraction = if fraction.is_empty() {
        "0".to_owned()
    } else {
        fraction
    };
    format!("{sign}{whole}.{fraction}")
}

/// Python's `repr()` of a string: single quotes unless it holds `'` and no `"`, with Python's
/// escapes for the quote, backslash, line ends and characters that do not print.
fn string_repr(points: &[u32]) -> String {
    let single = u32::from('\'');
    let double = u32::from('"');
    let quote = if points.contains(&single) && !points.contains(&double) {
        double
    } else {
        single
    };
    let mut shown = String::with_capacity(points.len() + 2);
    let quote_char = char::from_u32(quote).unwrap_or('\'');
    shown.push(quote_char);
    for &point in points {
        match char::from_u32(point) {
            Some('\\') => shown.push_str("\\\\"),
            Some('\n') => shown.push_str("\\n"),
            Some('\r') => shown.push_str("\\r"),
            Some('\t') => shown.push_str("\\t"),
            Some(c) if point == quote => {
                shown.push('\\');
                shown.push(c);
            }
            Some(c) if printable(c) => shown.push(c),
            _ => {
                let _ = match point {
                    0..=0xff => write!(shown, "\\x{point:02x}"),
                    0x100..=0xffff => write!(shown, "\\u{point:04x}"),
                    _ => write!(shown, "\\U{point:08x}"),
                };
            }
        }
    }
    shown.push(quote_char);
    shown
}

/// Python's `str.isprintable()` for one character: not a control, format, separator (but the
/// space), private-use or non-character code point. Other unassigned code points are taken as
/// printable (Python escapes them; that needs Unicode's tables).
fn printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    let code = u32::from(c);
    let not_printable = c.is_control()
        // Separators: Zs, Zl, Zp.
        || matches!(code, 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
        // Format characters: Cf.
        || matches!(
            code,
            0xad | 0x600..=0x605
                | 0x61c
                | 0x6dd
                | 0x70f
                | 0x890..=0x891
                | 0x8e2
                | 0x180e
                | 0x200b..=0x200f
                | 0x202a..=0x202e
                | 0x2060..=0x2064
                | 0x2066..=0x206f
                | 0xfeff
                | 0xfff9..=0xfffb
                | 0x110bd
                | 0x110cd
                | 0x13430..=0x1343f
                | 0x1bca0..=0x1bca3
                | 0x1d173..=0x1d17a
                | 0xe0001
                | 0xe0020..=0xe007f
        )
        // Private use: Co.
        || matches!(code, 0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x10_0000..=0x10_fffd)
        // Non-characters (Cn): U+FDD0–U+FDEF and the last two of every plane.
        || matches!(code, 0xfdd0..=0xfdef)
        || code & 0xfffe == 0xfffe;
    !not_printable
}
