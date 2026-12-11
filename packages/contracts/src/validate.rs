//! Request validation that reports problems as pydantic does: the same `loc`, `type` and `msg`
//! for the constraints the contracts use, because the UI shows `msg` (it joins them with `. `).
//!
//! Locations are relative to the body; the HTTP layer puts `"body"` in front.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use jiter::{JsonErrorType, NumberInt};

use crate::python::float_repr;

/// One step of a location: a field name or a list index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Loc {
    Key(String),
    Index(usize),
}

impl From<&str> for Loc {
    fn from(key: &str) -> Self {
        Self::Key(key.to_owned())
    }
}

/// One problem with a request: where, what (`type`) and why, in pydantic's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub loc: Vec<Loc>,
    pub msg: String,
    #[serde(rename = "type")]
    pub kind: String,
}

impl Issue {
    #[must_use]
    pub fn new(loc: Vec<Loc>, kind: &str, msg: impl Into<String>) -> Self {
        Self {
            loc,
            msg: msg.into(),
            kind: kind.to_owned(),
        }
    }
}

/// A request body read from JSON, or every problem with it.
pub trait FromJson: Sized {
    /// # Errors
    /// Every problem found, in the order pydantic reports them.
    fn from_json(value: &Value) -> Result<Self, Vec<Issue>>;
}

/// A pydantic `Literal[...]`.
pub trait Literal: Sized {
    /// The accepted values, in declaration order.
    const VALUES: &'static [&'static str];

    fn parse(text: &str) -> Option<Self>;
}

/// pydantic's `literal_error` for `values` at `loc`.
#[must_use]
pub fn literal_issue(values: &[&str], loc: Vec<Loc>) -> Issue {
    let quoted: Vec<String> = values.iter().map(|value| format!("'{value}'")).collect();
    let expected = match quoted.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    };
    Issue::new(loc, "literal_error", format!("Input should be {expected}"))
}

// ---------------------------------------------------------------- reading an object

/// The fields of a body being read: collects the problems of every field, then the extra keys.
pub struct Fields<'a> {
    map: &'a serde_json::Map<String, Value>,
    known: &'static [&'static str],
    issues: Vec<Issue>,
}

impl<'a> Fields<'a> {
    /// `value` must be a JSON object. `FastAPI` validates bodies with `from_attributes`, so
    /// anything else is pydantic's `model_attributes_type`.
    ///
    /// # Errors
    /// The one problem, when `value` is not an object.
    pub fn of(value: &'a Value, known: &'static [&'static str]) -> Result<Self, Vec<Issue>> {
        match value {
            Value::Object(map) => Ok(Self {
                map,
                known,
                issues: Vec::new(),
            }),
            _ => Err(vec![Issue::new(
                Vec::new(),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            )]),
        }
    }

    /// A field that must be present: `missing` if it is not.
    pub fn required<T>(
        &mut self,
        key: &str,
        read: impl FnOnce(&Value, Vec<Loc>) -> Result<T, Issue>,
    ) -> Option<T> {
        let loc = vec![Loc::from(key)];
        match self.map.get(key) {
            None => {
                self.issues
                    .push(Issue::new(loc, "missing", "Field required"));
                None
            }
            Some(value) => self.record(read(value, loc)),
        }
    }

    /// A field with a default.
    pub fn optional<T>(
        &mut self,
        key: &str,
        default: T,
        read: impl FnOnce(&Value, Vec<Loc>) -> Result<T, Issue>,
    ) -> Option<T> {
        match self.map.get(key) {
            None => Some(default),
            Some(value) => self.record(read(value, vec![Loc::from(key)])),
        }
    }

    fn record<T>(&mut self, result: Result<T, Issue>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(issue) => {
                self.issues.push(issue);
                None
            }
        }
    }

    /// The problems so far, plus one `extra_forbidden` per unknown key, in input order.
    ///
    /// # Errors
    /// Every problem, when there is one.
    pub fn finish(mut self) -> Result<(), Vec<Issue>> {
        for key in self.map.keys() {
            if !self.known.contains(&key.as_str()) {
                self.issues.push(Issue::new(
                    vec![Loc::Key(key.clone())],
                    "extra_forbidden",
                    "Extra inputs are not permitted",
                ));
            }
        }
        if self.issues.is_empty() {
            Ok(())
        } else {
            Err(self.issues)
        }
    }
}

// ---------------------------------------------------------------- readers

/// A JSON string.
///
/// # Errors
/// `string_type` for anything else.
pub fn string(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
    match value {
        Value::String(text) => Ok(text.clone()),
        _ => Err(Issue::new(
            loc,
            "string_type",
            "Input should be a valid string",
        )),
    }
}

/// `T | None`: `null` is `None`, anything else goes through `read`.
///
/// # Errors
/// Whatever `read` reports.
pub fn nullable<T>(
    read: impl FnOnce(&Value, Vec<Loc>) -> Result<T, Issue>,
) -> impl FnOnce(&Value, Vec<Loc>) -> Result<Option<T>, Issue> {
    move |value, loc| match value {
        Value::Null => Ok(None),
        _ => read(value, loc).map(Some),
    }
}

/// One of a [`Literal`]'s values.
///
/// # Errors
/// `literal_error` for any other value, a non-string included.
pub fn literal<T: Literal>(value: &Value, loc: Vec<Loc>) -> Result<T, Issue> {
    value
        .as_str()
        .and_then(T::parse)
        .ok_or_else(|| literal_issue(T::VALUES, loc))
}

/// A boolean as pydantic reads one in lax mode (`FastAPI` validates bodies that way): `true` and
/// `false`, the integers and floats 0 and 1, and the strings `0 off f false n no` and
/// `1 on t true y yes` in any case.
///
/// # Errors
/// `bool_parsing` for any other string or integer, `bool_type` for anything else.
pub fn boolean(value: &Value, loc: Vec<Loc>) -> Result<bool, Issue> {
    let parsing = |loc| {
        Issue::new(
            loc,
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        )
    };
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(parsing(loc)),
        },
        // pydantic reads a whole float inside the i64 range as that integer; an integer past it,
        // or any other float, is not a boolean at all.
        Value::Number(number) if number.is_f64() => match number.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            Some(float) if is_i64(float) => Err(parsing(loc)),
            _ => Err(Issue::new(
                loc,
                "bool_type",
                "Input should be a valid boolean",
            )),
        },
        Value::Number(number) => match number.as_i64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            Some(_) => Err(parsing(loc)),
            None => Err(Issue::new(
                loc,
                "bool_type",
                "Input should be a valid boolean",
            )),
        },
        _ => Err(Issue::new(
            loc,
            "bool_type",
            "Input should be a valid boolean",
        )),
    }
}

/// A whole number that fits an i64, as pydantic checks a float it may read as an integer.
#[allow(
    clippy::float_cmp,
    reason = "an exact check that the float has no fraction"
)]
fn is_i64(float: f64) -> bool {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
    float.fract() == 0.0 && (-LIMIT..LIMIT).contains(&float)
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `StringConstraints(min_length=…)`, counted in characters.
///
/// # Errors
/// `string_too_short`.
pub fn min_length(text: String, min: usize, loc: Vec<Loc>) -> Result<String, Issue> {
    if text.chars().count() < min {
        return Err(Issue::new(
            loc,
            "string_too_short",
            format!("String should have at least {min} character{}", plural(min)),
        ));
    }
    Ok(text)
}

/// `StringConstraints(max_length=…)`, counted in characters.
///
/// # Errors
/// `string_too_long`.
pub fn max_length(text: String, max: usize, loc: Vec<Loc>) -> Result<String, Issue> {
    if text.chars().count() > max {
        return Err(Issue::new(
            loc,
            "string_too_long",
            format!("String should have at most {max} character{}", plural(max)),
        ));
    }
    Ok(text)
}

/// A pattern check: `matches` decides, `pattern` is what the message quotes.
///
/// # Errors
/// `string_pattern_mismatch`.
pub fn pattern(
    text: String,
    pattern: &str,
    matches: impl Fn(&str) -> bool,
    loc: Vec<Loc>,
) -> Result<String, Issue> {
    if matches(&text) {
        Ok(text)
    } else {
        Err(Issue::new(
            loc,
            "string_pattern_mismatch",
            format!("String should match pattern '{pattern}'"),
        ))
    }
}

/// A custom validator's `ValueError`.
#[must_use]
pub fn value_error(loc: Vec<Loc>, message: &str) -> Issue {
    Issue::new(loc, "value_error", format!("Value error, {message}"))
}

/// What pydantic-core's `strip_whitespace` removes: Unicode white space at both ends.
#[must_use]
pub fn pydantic_strip(text: &str) -> &str {
    text.trim()
}

/// What Python's `str.strip()` removes: Unicode white space and the separators U+001C to U+001F.
#[must_use]
pub fn python_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// An http(s) URL as pydantic's `AnyHttpUrl` reads it (pydantic-core uses the same `url` crate),
/// written back without trailing slashes, as the contracts' `BaseUrl` stores it.
///
/// # Errors
/// `url_parsing` (with the parser's reason) or `url_scheme`.
pub fn http_url(text: &str, loc: Vec<Loc>) -> Result<String, Issue> {
    let parsing = |loc, reason: &str| {
        Issue::new(
            loc,
            "url_parsing",
            format!("Input should be a valid URL, {reason}"),
        )
    };
    if text.is_empty() {
        return Err(parsing(loc, "input is empty"));
    }
    let url = url::Url::parse(text).map_err(|error| parsing(loc.clone(), &error.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Issue::new(
            loc,
            "url_scheme",
            "URL scheme should be 'http' or 'https'",
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

// ---------------------------------------------------------------- numbers

/// `Field(ge=…, le=…)` on a float, read as pydantic reads a `float` in lax mode: a boolean, any
/// number, or a string `float()` would read once trimmed (single underscores between characters
/// allowed, as in `"1_0"`). `le` is checked first, so NaN fails it.
///
/// # Errors
/// `float_type`, `float_parsing`, `less_than_equal` or `greater_than_equal`.
pub fn float_between(value: &Value, loc: Vec<Loc>, ge: f64, le: f64) -> Result<f64, Issue> {
    let number = match value {
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => match text_as_float(text) {
            Some(number) => number,
            None => {
                return Err(Issue::new(
                    loc,
                    "float_parsing",
                    "Input should be a valid number, unable to parse string as a number",
                ));
            }
        },
        _ => {
            return Err(Issue::new(
                loc,
                "float_type",
                "Input should be a valid number",
            ));
        }
    };
    if !matches!(
        number.partial_cmp(&le),
        Some(Ordering::Less | Ordering::Equal)
    ) {
        return Err(less_than_equal(loc, &float_repr(le)));
    }
    if !matches!(
        number.partial_cmp(&ge),
        Some(Ordering::Greater | Ordering::Equal)
    ) {
        return Err(greater_than_equal(loc, &float_repr(ge)));
    }
    Ok(number)
}

/// `Field(ge=…, le=…)` on an int, read as pydantic reads an `int` in lax mode: a boolean, an
/// integer, a float with no fraction, or a string of digits once trimmed (`"+0030"`, `"3_0"`,
/// `"30.00"`). Integers of any size compare with the bounds.
///
/// # Errors
/// `int_type`, `int_parsing`, `int_parsing_size`, `int_from_float`, `less_than_equal` or
/// `greater_than_equal`.
pub fn int_between(value: &Value, loc: Vec<Loc>, ge: i64, le: i64) -> Result<i64, Issue> {
    let parsing_size = |loc| {
        Issue::new(
            loc,
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        )
    };
    let whole = match value {
        Value::Bool(flag) => Whole::Fits(i64::from(*flag)),
        Value::Number(number) => match (number.as_i64(), number.as_u64(), number.as_f64()) {
            (Some(int), _, _) => Whole::Fits(int),
            (None, Some(_), _) => Whole::Above,
            (None, None, Some(float)) => {
                if float.fract() != 0.0 {
                    return Err(Issue::new(
                        loc,
                        "int_from_float",
                        "Input should be a valid integer, got a number with a fractional part",
                    ));
                }
                if !within_i64(float) {
                    return Err(parsing_size(loc));
                }
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "a whole float strictly inside the i64 range"
                )]
                Whole::Fits(float as i64)
            }
            (None, None, None) => return Err(parsing_size(loc)),
        },
        Value::String(text) => match text_as_int(text) {
            Ok(whole) => whole,
            Err(TooLong) => return Err(parsing_size(loc)),
            Err(NotAnInt) => {
                return Err(Issue::new(
                    loc,
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                ));
            }
        },
        _ => {
            return Err(Issue::new(
                loc,
                "int_type",
                "Input should be a valid integer",
            ));
        }
    };
    match whole {
        Whole::Above => Err(less_than_equal(loc, &le.to_string())),
        Whole::Below => Err(greater_than_equal(loc, &ge.to_string())),
        Whole::Fits(int) if int > le => Err(less_than_equal(loc, &le.to_string())),
        Whole::Fits(int) if int < ge => Err(greater_than_equal(loc, &ge.to_string())),
        Whole::Fits(int) => Ok(int),
    }
}

fn less_than_equal(loc: Vec<Loc>, bound: &str) -> Issue {
    Issue::new(
        loc,
        "less_than_equal",
        format!("Input should be less than or equal to {bound}"),
    )
}

fn greater_than_equal(loc: Vec<Loc>, bound: &str) -> Issue {
    Issue::new(
        loc,
        "greater_than_equal",
        format!("Input should be greater than or equal to {bound}"),
    )
}

/// A whole float pydantic takes as an i64: strictly between -2^63 and 2^63.
fn within_i64(float: f64) -> bool {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
    float > -LIMIT && float < LIMIT
}

/// An integer read from text: an i64, or one jiter reads as a big integer (19 digits or more),
/// which is past any bound the contracts use.
enum Whole {
    Fits(i64),
    Above,
    Below,
}

/// Why a string is not an integer.
enum NotInt {
    /// More than 4300 characters, Python's limit (`int_parsing_size`).
    TooLong,
    NotAnInt,
}
use NotInt::{NotAnInt, TooLong};

/// pydantic-core's `str_as_float`: the trimmed text as Rust reads a float (`inf`, `nan`, `1.`,
/// `.5` included), else the untrimmed text without its underscores.
fn text_as_float(text: &str) -> Option<f64> {
    text.trim()
        .parse()
        .ok()
        .or_else(|| without_underscores(text)?.parse().ok())
}

/// pydantic-core's `str_as_int`: the text as jiter reads an integer (which refuses one of more than
/// 4300 characters, sign included), else the text [`cleaned_int`] as jiter reads it.
fn text_as_int(text: &str) -> Result<Whole, NotInt> {
    match NumberInt::try_from(text.as_bytes()) {
        Ok(int) => return Ok(whole(&int, text)),
        Err(error) if error.error_type == JsonErrorType::NumberOutOfRange => return Err(TooLong),
        Err(_) => {}
    }
    let cleaned = cleaned_int(text).ok_or(NotAnInt)?;
    NumberInt::try_from(cleaned.as_bytes())
        .map(|int| whole(&int, &cleaned))
        .map_err(|_| NotAnInt)
}

fn whole(int: &NumberInt, text: &str) -> Whole {
    match int {
        NumberInt::Int(int) => Whole::Fits(*int),
        NumberInt::BigInt(_) if text.starts_with('-') => Whole::Below,
        NumberInt::BigInt(_) => Whole::Above,
    }
}

/// pydantic-core's `clean_int_str`: trimmed, without a `+`, leading zeros, a fraction of zeros
/// (`30.00`) or underscores between digits; `None` when nothing was taken away or the text cannot
/// be an integer.
fn cleaned_int(text: &str) -> Option<String> {
    let length_before = text.len();
    let mut text = text.trim();
    if let Some(rest) = text.strip_prefix('+') {
        if rest.starts_with('-') {
            return None;
        }
        text = rest;
    }
    let mut negative = false;
    if let Some(rest) = text.strip_prefix('-') {
        if rest.starts_with('-') || rest.starts_with('+') {
            return None;
        }
        negative = true;
        text = rest;
    }
    text = without_leading_zeros(text)?;
    if let Some(point) = text.find('.') {
        let fraction = &text[point + 1..];
        if !fraction.is_empty() && fraction.bytes().all(|byte| byte == b'0') {
            text = &text[..point];
        }
    }
    let sign = if negative { "-" } else { "" };
    if let Some(stripped) = without_underscores(text) {
        return Some(format!("{sign}{stripped}"));
    }
    if length_before == text.len() {
        return None;
    }
    Some(format!("{sign}{text}"))
}

/// pydantic-core's `strip_leading_zeros`: `000` is `0`, `00.0` is `0.0`, and underscores among
/// the leading zeros go too (`0_030` is `30`). Its quirk is kept: a `-` after the zeros starts
/// the number (`0-30` is `-30`).
fn without_leading_zeros(text: &str) -> Option<&str> {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, '0')) => {}
        Some((_, c)) if c.is_ascii_digit() || c == '-' => return Some(text),
        _ => return None,
    }
    for (at, c) in chars {
        match c {
            '0' | '_' => {}
            '1'..='9' | '-' => return Some(&text[at..]),
            '.' => return Some(&text[at - 1..]),
            _ => return None,
        }
    }
    Some(&text[text.len() - 1..])
}

/// pydantic-core's `strip_underscores`: the text without its underscores, if it has some and
/// each sits between two other characters.
fn without_underscores(text: &str) -> Option<String> {
    if text.starts_with('_') || text.ends_with('_') || !text.contains('_') || text.contains("__") {
        return None;
    }
    Some(text.replace('_', ""))
}
