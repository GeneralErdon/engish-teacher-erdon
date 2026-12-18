//! Values as Python holds them, printed as Python prints them: `repr()` and `str()`, and the
//! cut pydantic makes of an `input_value` in its error messages. The api's JSON readers (its
//! `json.loads` and the WebSocket frames' pydantic-core parser) both turn what they read into a
//! [`PyValue`] to print it.

use std::fmt::Write as _;

/// A value as Python holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum PyValue {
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

/// Takes the lists and dicts apart in a loop: the default drop would recurse once per level, and
/// a body nested 1000 deep would take that much of a worker thread's stack.
impl Drop for PyValue {
    fn drop(&mut self) {
        fn take_children(value: &mut PyValue, into: &mut Vec<PyValue>) {
            match value {
                PyValue::List(items) => into.append(items),
                PyValue::Dict(entries) => into.extend(entries.drain(..).map(|(_, value)| value)),
                _ => {}
            }
        }
        let mut nested = Vec::new();
        take_children(self, &mut nested);
        while let Some(mut value) = nested.pop() {
            take_children(&mut value, &mut nested);
        }
    }
}

impl PyValue {
    /// A string's code points.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::Str(points(text))
    }

    /// Python's `type(value).__name__`.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
        }
    }
}

/// The code points of `text`.
#[must_use]
pub fn points(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).collect()
}

/// Code points as a Rust string, a lone surrogate as U+FFFD.
#[must_use]
pub fn text_of(points: &[u32]) -> String {
    points
        .iter()
        .map(|&point| char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Python's `str()`: a string as it is, anything else as its `repr()`.
#[must_use]
pub fn str_of(value: &PyValue) -> String {
    match value {
        PyValue::Str(points) => text_of(points),
        other => repr(other),
    }
}

/// Python's `repr()`.
#[must_use]
pub fn repr(value: &PyValue) -> String {
    let mut shown = String::new();
    write_repr(&mut shown, value);
    shown
}

/// In a loop over what is left to print, not by recursion: a value nested 1000 deep takes no
/// more of the thread's stack than a flat one.
fn write_repr(shown: &mut String, value: &PyValue) {
    enum Step<'a> {
        Value(&'a PyValue),
        Key(&'a [u32]),
        Text(&'static str),
    }
    let mut steps = vec![Step::Value(value)];
    while let Some(step) = steps.pop() {
        let value = match step {
            Step::Value(value) => value,
            Step::Key(key) => {
                write_string_repr(shown, key);
                continue;
            }
            Step::Text(text) => {
                shown.push_str(text);
                continue;
            }
        };
        match value {
            PyValue::None => shown.push_str("None"),
            PyValue::Bool(true) => shown.push_str("True"),
            PyValue::Bool(false) => shown.push_str("False"),
            PyValue::Int(digits) => shown.push_str(digits),
            PyValue::Float(float) => shown.push_str(&float_repr(*float)),
            PyValue::Str(points) => write_string_repr(shown, points),
            // Pushed last to first, so that they are printed first to last.
            PyValue::List(items) => {
                shown.push('[');
                steps.push(Step::Text("]"));
                for (index, item) in items.iter().enumerate().rev() {
                    steps.push(Step::Value(item));
                    if index > 0 {
                        steps.push(Step::Text(", "));
                    }
                }
            }
            PyValue::Dict(entries) => {
                shown.push('{');
                steps.push(Step::Text("}"));
                for (index, (key, item)) in entries.iter().enumerate().rev() {
                    steps.push(Step::Value(item));
                    steps.push(Step::Text(": "));
                    steps.push(Step::Key(key));
                    if index > 0 {
                        steps.push(Step::Text(", "));
                    }
                }
            }
        }
    }
}

/// Python's `repr()` of a float: the shortest digits that read back, in scientific notation
/// below 1e-4 and from 1e16.
#[must_use]
pub fn float_repr(float: f64) -> String {
    if float.is_nan() {
        return "nan".to_owned();
    }
    if float.is_infinite() {
        return if float > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    // `{:e}` gives the shortest digits that read back: `-1.5e-5`. When two such strings are
    // equally near, it takes the one above, where Python takes the even one; Rust's exact
    // formatting rounds halves to even, so the same number of digits from it is Python's when it
    // reads back too.
    let mut scientific = format!("{float:e}");
    let length = scientific.split('e').next().map_or(1, |mantissa| {
        mantissa.chars().filter(char::is_ascii_digit).count()
    });
    let nearest = format!("{float:.*e}", length.saturating_sub(1));
    if nearest != scientific
        && nearest
            .parse::<f64>()
            .is_ok_and(|read| read.to_bits() == float.to_bits())
    {
        scientific = nearest;
    }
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
#[must_use]
pub fn string_repr(points: &[u32]) -> String {
    let mut shown = String::with_capacity(points.len() + 2);
    write_string_repr(&mut shown, points);
    shown
}

fn write_string_repr(shown: &mut String, points: &[u32]) {
    let single = u32::from('\'');
    let double = u32::from('"');
    let quote = if points.contains(&single) && !points.contains(&double) {
        double
    } else {
        single
    };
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
}

/// Python's `str.isprintable()` for one character: the space, or anything but a control,
/// format, surrogate, private-use, unassigned or separator character, by the Unicode 16 tables
/// Python 3.14 uses.
fn printable(c: char) -> bool {
    use unicode_general_category::GeneralCategory::{
        Control, Format, LineSeparator, ParagraphSeparator, PrivateUse, SpaceSeparator, Surrogate,
        Unassigned,
    };
    if c.is_ascii() {
        return !c.is_ascii_control();
    }
    !matches!(
        unicode_general_category::get_general_category(c),
        Control
            | Format
            | Surrogate
            | PrivateUse
            | Unassigned
            | LineSeparator
            | ParagraphSeparator
            | SpaceSeparator
    )
}

/// How pydantic shows an `input_value` in its error messages: the `repr()`, and past 50 bytes
/// its first 25 and last 24 bytes around `...`, each end kept to whole characters.
#[must_use]
pub fn cut(shown: String) -> String {
    const LONGEST: usize = 50;
    const HEAD: usize = 25;
    const TAIL: usize = 24;
    if shown.len() <= LONGEST {
        return shown;
    }
    let mut head = HEAD;
    while !shown.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = shown.len() - TAIL;
    while !shown.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}...{}", &shown[..head], &shown[tail..])
}
