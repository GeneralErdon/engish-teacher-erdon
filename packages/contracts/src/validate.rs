//! Request validation that reports problems as pydantic does: the same `loc`, `type` and `msg`
//! for the constraints the contracts use, because the UI shows `msg` (it joins them with `. `).
//!
//! Locations are relative to the body; the HTTP layer puts `"body"` in front.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
