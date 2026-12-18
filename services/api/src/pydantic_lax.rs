//! pydantic 2.14's lax validation in Python mode (`Model.model_validate(obj)`), over the values
//! the api reads from JSON and YAML (`pyyaml::Value`): each reader gives pydantic's error `type`,
//! `msg` and `loc`, and a model's problems come in pydantic's order.

use std::sync::Arc;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use speedate::{
    Date as SpeedDate, DateTime as SpeedDateTime, DateTimeConfig,
    MicrosecondsPrecisionOverflowBehavior, TimeConfig,
};
use strum::EnumMessage as _;
use vt_contracts::validate::{Issue, Loc, literal_issue, max_length, min_length, pydantic_strip};

use crate::pydatetime::{PyDateTime, timezone};
use crate::pyyaml::Value;
use crate::pyyaml::value::exact_integer;

/// A reader's answer: the value, or every problem with it.
pub type Read<T> = Result<T, Vec<Issue>>;

fn issue(loc: Vec<Loc>, kind: &str, msg: impl Into<String>) -> Vec<Issue> {
    vec![Issue::new(loc, kind, msg)]
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `str`: a string, or bytes that are UTF-8.
///
/// # Errors
/// `string_type`, `string_unicode`.
pub fn string(value: &Value, loc: Vec<Loc>) -> Read<String> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        Value::Binary(bytes) => String::from_utf8(bytes.clone()).map_err(|_| {
            issue(
                loc,
                "string_unicode",
                "Input should be a valid string, unable to parse raw data as a unicode string",
            )
        }),
        _ => Err(issue(loc, "string_type", "Input should be a valid string")),
    }
}

/// `Annotated[str, StringConstraints(min_length, max_length, strip_whitespace)]`: stripped first,
/// then measured in characters.
pub fn constrained_string(
    min: usize,
    max: Option<usize>,
    strip: bool,
) -> impl Fn(&Value, Vec<Loc>) -> Read<String> {
    move |value, loc| {
        let mut text = string(value, loc.clone())?;
        if strip {
            let stripped = pydantic_strip(&text).to_owned();
            text = stripped;
        }
        let text = min_length(text, min, loc.clone()).map_err(|issue| vec![issue])?;
        match max {
            Some(max) => max_length(text, max, loc).map_err(|issue| vec![issue]),
            None => Ok(text),
        }
    }
}

/// `bool`: a bool; 0 or 1; a whole float 0 or 1; or one of pydantic's words, in any case.
///
/// # Errors
/// `bool_parsing`, `bool_type`.
pub fn boolean(value: &Value, loc: Vec<Loc>) -> Read<bool> {
    let parsing = |loc| {
        issue(
            loc,
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        )
    };
    let words = |text: &str, loc| match text.to_lowercase().as_str() {
        "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
        "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
        _ => Err(parsing(loc)),
    };
    let number = |number: Option<i64>, loc| match number {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        Some(_) => Err(parsing(loc)),
        None => Err(issue(loc, "bool_type", "Input should be a valid boolean")),
    };
    match value {
        Value::Bool(truth) => Ok(*truth),
        Value::Str(text) => words(text, loc),
        Value::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => words(text, loc),
            Err(_) => Err(parsing(loc)),
        },
        Value::Int(digits) => number(digits.parse().ok(), loc),
        Value::Float(float) => number(whole_i64(*float), loc),
        _ => Err(issue(loc, "bool_type", "Input should be a valid boolean")),
    }
}

/// A float that is a whole number within `i64`.
fn whole_i64(float: f64) -> Option<i64> {
    // -2**63 <= float < 2**63, both exact as floats.
    #[allow(
        clippy::cast_precision_loss,
        reason = "2**63 and -2**63 are exact floats"
    )]
    let (low, high) = (i64::MIN as f64, -(i64::MIN as f64));
    if float.is_finite() && float.fract() == 0.0 && float >= low && float < high {
        exact_integer(float)?.parse().ok()
    } else {
        None
    }
}

/// An int's digits as `i64`; past it, pydantic's size problem (ruling: the api's fields are
/// `i64`, where Python's ints have no bound).
fn int_of(digits: &str, loc: Vec<Loc>) -> Read<i64> {
    digits.parse().map_err(|_| {
        issue(
            loc,
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        )
    })
}

/// The digits of a Python int literal (a sign, then digits with single underscores between
/// them), without the underscores; `None` for anything else.
fn python_digits(text: &str) -> Option<String> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let grouped = !unsigned.is_empty()
        && unsigned
            .split('_')
            .all(|group| !group.is_empty() && group.chars().all(|c| c.is_ascii_digit()));
    grouped.then(|| text.replace('_', ""))
}

/// pydantic-core's `_parse_str`: Rust's `i64` reading, then Python's underscores.
fn parse_int(text: &str) -> Option<i64> {
    if let Ok(number) = text.parse() {
        return Some(number);
    }
    python_digits(text)?.parse().ok()
}

/// pydantic-core's `str_as_int`: white space trimmed, then the text, then the text without
/// a fraction of zeros (`12.000`; `12.` is not one); a whole number past `i64` is the size
/// problem (ruling), as pydantic parses before it applies its own limit.
fn str_as_int(text: &str, loc: Vec<Loc>) -> Read<i64> {
    let trimmed = text.trim();
    let stripped = trimmed.find('.').and_then(|at| {
        let fraction = &trimmed[at + 1..];
        (!fraction.is_empty() && fraction.chars().all(|c| c == '0')).then(|| &trimmed[..at])
    });
    if let Some(number) = parse_int(trimmed).or_else(|| stripped.and_then(parse_int)) {
        return Ok(number);
    }
    if python_digits(stripped.unwrap_or(trimmed)).is_some() {
        return Err(issue(
            loc,
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        ));
    }
    Err(issue(
        loc,
        "int_parsing",
        "Input should be a valid integer, unable to parse string as an integer",
    ))
}

/// pydantic-core's `float_as_int`.
fn float_as_int(float: f64, loc: Vec<Loc>) -> Read<i64> {
    if !float.is_finite() {
        return Err(issue(
            loc,
            "finite_number",
            "Input should be a finite number",
        ));
    }
    match exact_integer(float) {
        Some(digits) => int_of(&digits, loc),
        None => Err(issue(
            loc,
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
        )),
    }
}

/// `int`: an int; a bool; a whole float; or a string of one, white space and `.000` allowed.
///
/// # Errors
/// `int_type`, `int_parsing`, `int_from_float`, `finite_number`.
pub fn integer(value: &Value, loc: Vec<Loc>) -> Read<i64> {
    match value {
        Value::Int(digits) => int_of(digits, loc),
        Value::Bool(truth) => Ok(i64::from(*truth)),
        Value::Float(float) => float_as_int(*float, loc),
        Value::Str(text) => str_as_int(text, loc),
        Value::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => str_as_int(text, loc),
            Err(_) => Err(issue(
                loc,
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            )),
        },
        _ => Err(issue(loc, "int_type", "Input should be a valid integer")),
    }
}

/// The datetime config pydantic-core reads with: timestamps in UTC, extra microsecond digits cut.
fn datetime_config() -> DateTimeConfig {
    DateTimeConfig {
        time_config: TimeConfig {
            microseconds_precision_overflow_behavior:
                MicrosecondsPrecisionOverflowBehavior::Truncate,
            unix_timestamp_offset: Some(0),
        },
        ..DateTimeConfig::default()
    }
}

/// speedate's datetime as Python's.
fn py_datetime(datetime: &SpeedDateTime) -> Option<PyDateTime> {
    let date = NaiveDate::from_ymd_opt(
        i32::from(datetime.date.year),
        u32::from(datetime.date.month),
        u32::from(datetime.date.day),
    )?;
    let time = NaiveTime::from_hms_micro_opt(
        u32::from(datetime.time.hour),
        u32::from(datetime.time.minute),
        u32::from(datetime.time.second),
        datetime.time.microsecond,
    )?;
    let offset = match datetime.time.tz_offset {
        Some(seconds) => Some(timezone(i64::from(seconds)).ok()?),
        None => None,
    };
    Some(PyDateTime {
        naive: NaiveDateTime::new(date, time),
        offset,
    })
}

/// A datetime read, or why not: a parse error (its documentation), or the wrong type.
enum DateTimeRead {
    Read(PyDateTime),
    Parsing(&'static str),
    Type,
}

/// pydantic-core's `validate_datetime` in lax Python mode.
fn read_datetime(value: &Value) -> DateTimeRead {
    let parsed = |result: Result<SpeedDateTime, speedate::ParseError>| match result {
        Ok(datetime) => py_datetime(&datetime).map_or(
            DateTimeRead::Parsing("value is outside expected range"),
            DateTimeRead::Read,
        ),
        Err(error) => DateTimeRead::Parsing(error.get_documentation().unwrap_or_default()),
    };
    match value {
        Value::DateTime(datetime) => DateTimeRead::Read(*datetime),
        Value::Str(text) => parsed(SpeedDateTime::parse_bytes_with_config(
            text.as_bytes(),
            &datetime_config(),
        )),
        Value::Binary(bytes) => parsed(SpeedDateTime::parse_bytes_with_config(
            bytes,
            &datetime_config(),
        )),
        Value::Int(digits) => match digits.parse::<i64>() {
            Ok(seconds) => parsed(SpeedDateTime::from_timestamp_with_config(
                seconds,
                0,
                &datetime_config(),
            )),
            // Past `i64`, Python's int is read as a float.
            Err(_) => digits
                .parse::<f64>()
                .map_or(DateTimeRead::Type, |float| float_datetime(float, &parsed)),
        },
        Value::Float(float) => float_datetime(*float, &parsed),
        Value::Date(date) => DateTimeRead::Read(PyDateTime {
            naive: date.and_time(NaiveTime::MIN),
            offset: None,
        }),
        _ => DateTimeRead::Type,
    }
}

/// pydantic-core's `float_as_datetime`: NaN refused, else whole seconds and rounded
/// microseconds.
fn float_datetime(
    float: f64,
    parsed: &dyn Fn(Result<SpeedDateTime, speedate::ParseError>) -> DateTimeRead,
) -> DateTimeRead {
    if float.is_nan() {
        return DateTimeRead::Parsing("NaN values not permitted");
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pydantic-core's `as` casts"
    )]
    let (seconds, micro) = (
        float.floor() as i64,
        (float.fract().abs() * 1_000_000.0).round() as u32,
    );
    parsed(SpeedDateTime::from_timestamp_with_config(
        seconds,
        micro,
        &datetime_config(),
    ))
}

/// A date read, or why not.
enum DateRead {
    Read(NaiveDate),
    Parsing(&'static str),
    Type,
}

/// pydantic-core's `validate_date` in lax Python mode: a date, or a string or bytes of one.
fn read_date(value: &Value) -> DateRead {
    let parsed = |result: Result<SpeedDate, speedate::ParseError>| match result {
        Ok(date) => NaiveDate::from_ymd_opt(
            i32::from(date.year),
            u32::from(date.month),
            u32::from(date.day),
        )
        .map_or(
            DateRead::Parsing("day value is outside expected range"),
            DateRead::Read,
        ),
        Err(error) => DateRead::Parsing(error.get_documentation().unwrap_or_default()),
    };
    match value {
        Value::Date(date) => DateRead::Read(*date),
        Value::Str(text) => parsed(SpeedDate::parse_bytes(text.as_bytes())),
        Value::Binary(bytes) => parsed(SpeedDate::parse_bytes(bytes)),
        _ => DateRead::Type,
    }
}

/// `date`: a date; else, as pydantic does in lax mode, a datetime at midnight (a string, an
/// int or a float timestamp, a datetime).
///
/// # Errors
/// `date_type`, `date_from_datetime_parsing`, `date_from_datetime_inexact`.
pub fn date(value: &Value, loc: Vec<Loc>) -> Read<NaiveDate> {
    let date_error = match read_date(value) {
        DateRead::Read(date) => return Ok(date),
        DateRead::Parsing(error) => issue(
            loc.clone(),
            "date_parsing",
            format!("Input should be a valid date in the format YYYY-MM-DD, {error}"),
        ),
        DateRead::Type => issue(loc.clone(), "date_type", "Input should be a valid date"),
    };
    match read_datetime(value) {
        DateTimeRead::Read(datetime) => {
            if datetime.naive.time() == NaiveTime::MIN {
                Ok(datetime.naive.date())
            } else {
                Err(issue(
                    loc,
                    "date_from_datetime_inexact",
                    "Datetimes provided to dates should have zero time - e.g. be exact dates",
                ))
            }
        }
        DateTimeRead::Parsing(error) => Err(issue(
            loc,
            "date_from_datetime_parsing",
            format!("Input should be a valid date or datetime, {error}"),
        )),
        DateTimeRead::Type => Err(date_error),
    }
}

/// `datetime`: a datetime; else, as pydantic does in lax mode, a date read from a string or
/// bytes, at midnight with no time zone.
///
/// # Errors
/// `datetime_type`, `datetime_from_date_parsing`.
pub fn datetime(value: &Value, loc: Vec<Loc>) -> Read<PyDateTime> {
    let datetime_error = match read_datetime(value) {
        DateTimeRead::Read(datetime) => return Ok(datetime),
        DateTimeRead::Parsing(error) => issue(
            loc.clone(),
            "datetime_parsing",
            format!("Input should be a valid datetime, {error}"),
        ),
        DateTimeRead::Type => issue(
            loc.clone(),
            "datetime_type",
            "Input should be a valid datetime",
        ),
    };
    match read_date(value) {
        DateRead::Read(date) => Ok(PyDateTime {
            naive: date.and_time(NaiveTime::MIN),
            offset: None,
        }),
        DateRead::Parsing(error) => Err(issue(
            loc,
            "datetime_from_date_parsing",
            format!("Input should be a valid datetime or date, {error}"),
        )),
        DateRead::Type => Err(datetime_error),
    }
}

/// The items a lax `list` takes: a list, a set, or an ordered map's pairs (as 2-item lists).
fn items_of(value: &Value) -> Option<Vec<Value>> {
    match value {
        Value::Seq(items) | Value::Set(items) => Some(items.to_vec()),
        Value::Pairs(pairs) => Some(
            pairs
                .iter()
                .map(|(key, value)| Value::Seq(Arc::new(vec![key.clone(), value.clone()])))
                .collect(),
        ),
        _ => None,
    }
}

/// `Annotated[list[T], Field(min_length, max_length)]`: past `max`, `too_long` alone; else the
/// items' problems; else under `min`, `too_short`.
pub fn list_of<T>(
    min: usize,
    max: Option<usize>,
    item: impl Fn(&Value, Vec<Loc>) -> Read<T>,
) -> impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>> {
    move |value, loc| {
        let Some(items) = items_of(value) else {
            return Err(issue(loc, "list_type", "Input should be a valid list"));
        };
        if let Some(max) = max
            && items.len() > max
        {
            return Err(issue(
                loc,
                "too_long",
                format!(
                    "List should have at most {max} item{} after validation, not {}",
                    plural(max),
                    items.len()
                ),
            ));
        }
        let mut values = Vec::with_capacity(items.len());
        let mut problems = Vec::new();
        for (index, value) in items.iter().enumerate() {
            let mut at = loc.clone();
            at.push(Loc::Index(index));
            match item(value, at) {
                Ok(value) => values.push(value),
                Err(found) => problems.extend(found),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        if values.len() < min {
            return Err(issue(
                loc,
                "too_short",
                format!(
                    "List should have at least {min} item{} after validation, not {}",
                    plural(min),
                    values.len()
                ),
            ));
        }
        Ok(values)
    }
}

/// `Literal["a", "b"]` over strings.
pub fn literal(values: &'static [&'static str]) -> impl Fn(&Value, Vec<Loc>) -> Read<&'static str> {
    move |value, loc| match value {
        Value::Str(text) => values
            .iter()
            .find(|known| **known == text.as_str())
            .copied()
            .ok_or_else(|| vec![literal_issue(values, loc)]),
        _ => Err(vec![literal_issue(values, loc)]),
    }
}

/// `T | None`.
pub fn nullable<T>(
    read: impl Fn(&Value, Vec<Loc>) -> Read<T>,
) -> impl Fn(&Value, Vec<Loc>) -> Read<Option<T>> {
    move |value, loc| match value {
        Value::Null => Ok(None),
        other => read(other, loc).map(Some),
    }
}

/// A `mode="before"` validator turning `None` into an empty list.
pub fn null_as_empty<T>(
    read: impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>>,
) -> impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>> {
    move |value, loc| match value {
        Value::Null => Ok(Vec::new()),
        other => read(other, loc),
    }
}

/// A model's `extra`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extra {
    Forbid,
    Ignore,
    Allow,
}

/// A model being read: its fields in declaration order, the problems so far.
pub struct Model<'a> {
    entries: &'a [(Value, Value)],
    loc: Vec<Loc>,
    fields: &'a [&'a str],
    extra: Extra,
    problems: Vec<Issue>,
}

/// `Model.model_validate(value)`'s start: `value` must be a dict.
///
/// # Errors
/// `model_type`, naming the model.
pub fn model<'a>(
    value: &'a Value,
    loc: Vec<Loc>,
    name: &str,
    fields: &'a [&'a str],
    extra: Extra,
) -> Read<Model<'a>> {
    let Value::Map(entries) = value else {
        return Err(issue(
            loc,
            "model_type",
            format!("Input should be a valid dictionary or instance of {name}"),
        ));
    };
    Ok(Model {
        entries,
        loc,
        fields,
        extra,
        problems: Vec::new(),
    })
}

/// A dict key as pydantic's `loc` holds it: a string, an int, else its `repr()`.
fn key_loc(key: &Value) -> Loc {
    match key {
        Value::Str(text) => Loc::Key(text.clone()),
        Value::Bool(truth) => Loc::Index(usize::from(*truth)),
        Value::Int(digits) => digits
            .parse::<usize>()
            .map_or_else(|_| Loc::Key(digits.clone()), Loc::Index),
        other => Loc::Key(other.repr()),
    }
}

impl Model<'_> {
    fn entry(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(name, _)| matches!(name, Value::Str(name) if name == key))
            .map(|(_, value)| value)
    }

    fn at(&self, key: &str) -> Vec<Loc> {
        let mut loc = self.loc.clone();
        loc.push(Loc::Key(key.to_owned()));
        loc
    }

    /// A field with no default: `missing` when absent.
    pub fn required<T>(
        &mut self,
        key: &str,
        read: impl Fn(&Value, Vec<Loc>) -> Read<T>,
    ) -> Option<T> {
        let Some(value) = self.entry(key) else {
            self.problems
                .push(Issue::new(self.at(key), "missing", "Field required"));
            return None;
        };
        match read(value, self.at(key)) {
            Ok(value) => Some(value),
            Err(found) => {
                self.problems.extend(found);
                None
            }
        }
    }

    /// A field with a default.
    pub fn optional<T>(
        &mut self,
        key: &str,
        default: T,
        read: impl Fn(&Value, Vec<Loc>) -> Read<T>,
    ) -> Option<T> {
        let Some(value) = self.entry(key) else {
            return Some(default);
        };
        match read(value, self.at(key)) {
            Ok(value) => Some(value),
            Err(found) => {
                self.problems.extend(found);
                None
            }
        }
    }

    /// The model's end: its keys' problems (`invalid_key`, `extra_forbidden`) after its fields',
    /// and the extra entries `Extra::Allow` keeps.
    ///
    /// # Errors
    /// Every problem, in pydantic's order.
    pub fn finish(mut self) -> Read<Vec<(String, Value)>> {
        let mut kept = Vec::new();
        if self.extra != Extra::Ignore {
            for (key, value) in self.entries {
                let mut loc = self.loc.clone();
                let Value::Str(name) = key else {
                    loc.push(key_loc(key));
                    self.problems
                        .push(Issue::new(loc, "invalid_key", "Keys should be strings"));
                    continue;
                };
                if self.fields.contains(&name.as_str()) {
                    continue;
                }
                if self.extra == Extra::Forbid {
                    loc.push(Loc::Key(name.clone()));
                    self.problems.push(Issue::new(
                        loc,
                        "extra_forbidden",
                        "Extra inputs are not permitted",
                    ));
                } else {
                    kept.push((name.clone(), value.clone()));
                }
            }
        }
        if self.problems.is_empty() {
            Ok(kept)
        } else {
            Err(self.problems)
        }
    }
}
