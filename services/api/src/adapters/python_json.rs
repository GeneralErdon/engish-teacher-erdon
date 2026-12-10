//! JSON as Python's `json.loads` reads it, and printed as Python's `str()` prints the result: what
//! the providers' SDKs put in their error messages. Unlike `serde_json`, integers of any size and
//! `-0` stay integers, `NaN`, `Infinity` and `-Infinity` are numbers, and a lone surrogate
//! (`"\ud800"`) is a character.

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

/// `json.loads(text)`, or `None` where it raises.
pub(crate) fn loads(text: &str) -> Option<PyValue> {
    let chars: Vec<char> = text.chars().collect();
    let mut parser = Parser {
        chars: &chars,
        at: 0,
        depth: 0,
    };
    parser.whitespace();
    let value = parser.value()?;
    parser.whitespace();
    (parser.at == chars.len()).then_some(value)
}

/// Python's `str()` of a parsed value: a string as it is, anything else as its `repr()`.
pub(crate) fn str_of(value: &PyValue) -> String {
    match value {
        PyValue::Str(points) => points
            .iter()
            .map(|&point| char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
        other => repr(other),
    }
}

struct Parser<'a> {
    chars: &'a [char],
    at: usize,
    /// How many lists and dicts are open.
    depth: usize,
}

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

    fn value(&mut self) -> Option<PyValue> {
        match self.peek()? {
            '"' => self.string().map(PyValue::Str),
            '{' => self.object(),
            '[' => self.array(),
            'n' if self.literal("null") => Some(PyValue::None),
            't' if self.literal("true") => Some(PyValue::Bool(true)),
            'f' if self.literal("false") => Some(PyValue::Bool(false)),
            'N' if self.literal("NaN") => Some(PyValue::Float(f64::NAN)),
            'I' if self.literal("Infinity") => Some(PyValue::Float(f64::INFINITY)),
            '-' if self.literal("-Infinity") => Some(PyValue::Float(f64::NEG_INFINITY)),
            '-' | '0'..='9' => self.number(),
            _ => None,
        }
    }

    /// `-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`: an int without a fraction or an exponent.
    fn number(&mut self) -> Option<PyValue> {
        let start = self.at;
        if self.peek() == Some('-') {
            self.at += 1;
        }
        match self.peek()? {
            '0' => self.at += 1,
            '1'..='9' => self.digits(),
            _ => return None,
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
            return text.parse().ok().map(PyValue::Float);
        }
        let integer: String = self.chars[start..integer_end].iter().collect();
        if integer.trim_start_matches('-').len() > MAX_INT_DIGITS {
            return None;
        }
        Some(PyValue::Int(if integer == "-0" {
            "0".to_owned()
        } else {
            integer
        }))
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let hex: String = self.chars.get(self.at..self.at + 4)?.iter().collect();
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        self.at += 4;
        u32::from_str_radix(&hex, 16).ok()
    }

    /// A string in strict mode: no raw control characters; `😀` pairs joined, lone
    /// surrogates kept.
    fn string(&mut self) -> Option<Vec<u32>> {
        self.at += 1;
        let mut points = Vec::new();
        loop {
            let c = self.peek()?;
            self.at += 1;
            match c {
                '"' => return Some(points),
                '\\' => {
                    let escape = self.peek()?;
                    self.at += 1;
                    let point = match escape {
                        '"' => u32::from('"'),
                        '\\' => u32::from('\\'),
                        '/' => u32::from('/'),
                        'b' => 0x08,
                        'f' => 0x0c,
                        'n' => 0x0a,
                        'r' => 0x0d,
                        't' => 0x09,
                        'u' => {
                            let high = self.hex4()?;
                            if (0xd800..=0xdbff).contains(&high)
                                && self.chars[self.at..].starts_with(&['\\', 'u'])
                            {
                                let mark = self.at;
                                self.at += 2;
                                match self.hex4() {
                                    Some(low) if (0xdc00..=0xdfff).contains(&low) => {
                                        0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00)
                                    }
                                    _ => {
                                        self.at = mark;
                                        high
                                    }
                                }
                            } else {
                                high
                            }
                        }
                        _ => return None,
                    };
                    points.push(point);
                }
                _ if u32::from(c) < 0x20 => return None,
                _ => points.push(u32::from(c)),
            }
        }
    }

    fn object(&mut self) -> Option<PyValue> {
        self.nested()?;
        let value = self.object_entries();
        self.depth -= 1;
        value
    }

    fn array(&mut self) -> Option<PyValue> {
        self.nested()?;
        let value = self.array_items();
        self.depth -= 1;
        value
    }

    /// One more list or dict open, if within [`MAX_DEPTH`].
    fn nested(&mut self) -> Option<()> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        Some(())
    }

    fn object_entries(&mut self) -> Option<PyValue> {
        self.at += 1;
        let mut entries: Vec<(Vec<u32>, PyValue)> = Vec::new();
        self.whitespace();
        if self.peek() == Some('}') {
            self.at += 1;
            return Some(PyValue::Dict(entries));
        }
        loop {
            self.whitespace();
            if self.peek() != Some('"') {
                return None;
            }
            let key = self.string()?;
            self.whitespace();
            if self.peek() != Some(':') {
                return None;
            }
            self.at += 1;
            self.whitespace();
            let value = self.value()?;
            match entries.iter_mut().find(|(known, _)| *known == key) {
                Some((_, slot)) => *slot = value,
                None => entries.push((key, value)),
            }
            self.whitespace();
            match self.peek()? {
                ',' => self.at += 1,
                '}' => {
                    self.at += 1;
                    return Some(PyValue::Dict(entries));
                }
                _ => return None,
            }
        }
    }

    fn array_items(&mut self) -> Option<PyValue> {
        self.at += 1;
        let mut items = Vec::new();
        self.whitespace();
        if self.peek() == Some(']') {
            self.at += 1;
            return Some(PyValue::List(items));
        }
        loop {
            self.whitespace();
            items.push(self.value()?);
            self.whitespace();
            match self.peek()? {
                ',' => self.at += 1,
                ']' => {
                    self.at += 1;
                    return Some(PyValue::List(items));
                }
                _ => return None,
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
