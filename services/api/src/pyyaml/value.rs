//! The Python objects PyYAML's `SafeConstructor` builds, printed and compared as Python does.

use std::fmt::Write as _;
use std::sync::Arc;

use chrono::NaiveDate;
use vt_contracts::python::{PyValue, float_repr, points, string_repr, text_of};

use crate::pydatetime::{PyDateTime, date_isoformat, date_repr};

/// The bits of `SafeConstructor.nan_value`: the one NaN every `.nan` is. A distinguished NaN, so
/// that it is the same object wherever it appears, as in Python (ruling).
pub const SHARED_NAN: u64 = 0x7FF8_0000_0000_0D0D;

/// Whether `float` is `SafeConstructor.nan_value`.
#[must_use]
pub fn is_shared_nan(float: f64) -> bool {
    float.to_bits() == SHARED_NAN
}

/// A value as Python holds it. Collections share their items through `Arc`, as an alias shares
/// its object; a collection that holds itself holds [`Value::Recursive`] where it does.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// The decimal digits, with a `-` for a negative number; any size.
    Int(String),
    Float(f64),
    Str(String),
    Binary(Vec<u8>),
    Date(NaiveDate),
    DateTime(PyDateTime),
    Seq(Arc<Vec<Value>>),
    /// In insertion order; a repeated key keeps its first place and takes the last value.
    Map(Arc<Vec<(Value, Value)>>),
    /// In file order (ruling: Python's is its hash order).
    Set(Arc<Vec<Value>>),
    /// `!!omap` and `!!pairs`: a list of tuples.
    Pairs(Arc<Vec<(Value, Value)>>),
    /// An alias of a collection still being built: the collection itself, in Python.
    Recursive,
}

impl Value {
    /// Python's `str()`.
    #[must_use]
    pub fn py_str(&self) -> String {
        match self {
            Self::Str(text) => text.clone(),
            Self::Date(date) => date_isoformat(*date),
            Self::DateTime(datetime) => datetime.py_str(),
            other => other.repr(),
        }
    }

    /// Python's `repr()`.
    #[must_use]
    pub fn repr(&self) -> String {
        let mut text = String::new();
        self.write_repr(&mut text);
        text
    }

    fn write_repr(&self, text: &mut String) {
        match self {
            Self::Null => text.push_str("None"),
            Self::Bool(true) => text.push_str("True"),
            Self::Bool(false) => text.push_str("False"),
            Self::Int(digits) => text.push_str(digits),
            Self::Float(float) => text.push_str(&float_repr(*float)),
            Self::Str(string) => text.push_str(&string_repr(&points(string))),
            Self::Binary(bytes) => text.push_str(&bytes_repr(bytes)),
            Self::Date(date) => text.push_str(&date_repr(*date)),
            Self::DateTime(datetime) => text.push_str(&datetime.repr()),
            Self::Seq(items) => {
                text.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    item.write_repr(text);
                }
                text.push(']');
            }
            Self::Map(entries) => {
                text.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    key.write_repr(text);
                    text.push_str(": ");
                    value.write_repr(text);
                }
                text.push('}');
            }
            Self::Set(items) if items.is_empty() => text.push_str("set()"),
            Self::Set(items) => {
                text.push('{');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    item.write_repr(text);
                }
                text.push('}');
            }
            Self::Pairs(pairs) => {
                text.push('[');
                for (index, (key, value)) in pairs.iter().enumerate() {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    text.push('(');
                    key.write_repr(text);
                    text.push_str(", ");
                    value.write_repr(text);
                    text.push(')');
                }
                text.push(']');
            }
            Self::Recursive => text.push_str("[...]"),
        }
    }

    /// Python's `==`: `1 == 1.0 == True`, NaN differs from itself, and items inside collections
    /// are compared by identity first (the same `Arc`, or `.nan` itself).
    #[must_use]
    pub fn py_eq(&self, other: &Self) -> bool {
        if let (Some(left), Some(right)) = (self.number(), other.number()) {
            return left.equals(&right);
        }
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Binary(left), Self::Binary(right)) => left == right,
            (Self::Date(left), Self::Date(right)) => left == right,
            (Self::DateTime(left), Self::DateTime(right)) => datetime_eq(left, right),
            (Self::Seq(left), Self::Seq(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.len() == right.len()
                        && left.iter().zip(right.iter()).all(|(a, b)| a.item_eq(b)))
            }
            // `!!omap` and `!!pairs` are lists of tuples: equal to a list only when both are empty.
            (Self::Seq(list), Self::Pairs(pairs)) | (Self::Pairs(pairs), Self::Seq(list)) => {
                list.is_empty() && pairs.is_empty()
            }
            (Self::Pairs(left), Self::Pairs(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.len() == right.len()
                        && left
                            .iter()
                            .zip(right.iter())
                            .all(|((a, x), (b, y))| a.item_eq(b) && x.item_eq(y)))
            }
            (Self::Map(left), Self::Map(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.len() == right.len()
                        && left.iter().all(|(key, value)| {
                            right
                                .iter()
                                .find(|(other, _)| key.item_eq(other))
                                .is_some_and(|(_, other)| value.item_eq(other))
                        }))
            }
            (Self::Set(left), Self::Set(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.len() == right.len()
                        && left
                            .iter()
                            .all(|item| right.iter().any(|other| item.item_eq(other))))
            }
            _ => false,
        }
    }

    /// `==` as a collection compares its items: the same object is equal to itself.
    pub(crate) fn item_eq(&self, other: &Self) -> bool {
        let same = match (self, other) {
            (Self::Float(left), Self::Float(right)) => {
                is_shared_nan(*left) && is_shared_nan(*right)
            }
            (Self::Seq(left), Self::Seq(right)) | (Self::Set(left), Self::Set(right)) => {
                Arc::ptr_eq(left, right)
            }
            (Self::Map(left), Self::Map(right)) | (Self::Pairs(left), Self::Pairs(right)) => {
                Arc::ptr_eq(left, right)
            }
            _ => false,
        };
        same || self.py_eq(other)
    }

    fn number(&self) -> Option<Number<'_>> {
        match self {
            Self::Bool(value) => Some(Number::Int(if *value { "1" } else { "0" })),
            Self::Int(digits) => Some(Number::Int(digits)),
            Self::Float(float) => Some(Number::Float(*float)),
            _ => None,
        }
    }
}

/// A number, as Python compares numbers: exactly, ints with floats too.
enum Number<'a> {
    Int(&'a str),
    Float(f64),
}

impl Number<'_> {
    #[allow(clippy::float_cmp, reason = "Python compares floats exactly")]
    fn equals(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left == right,
            (Self::Int(int), Self::Float(float)) | (Self::Float(float), Self::Int(int)) => {
                exact_integer(*float).is_some_and(|digits| digits == *int)
            }
        }
    }
}

/// A float's exact value as decimal digits, when it is a whole number (`-0.0` is `0`).
#[must_use]
pub fn exact_integer(float: f64) -> Option<String> {
    if !float.is_finite() || float.fract() != 0.0 {
        return None;
    }
    if float == 0.0 {
        return Some("0".to_owned());
    }
    Some(format!("{float:.0}"))
}

/// Datetimes as Python compares them: naive with naive by their fields, aware with aware by
/// their instants, and never naive with aware.
fn datetime_eq(left: &PyDateTime, right: &PyDateTime) -> bool {
    match (left.offset.is_some(), right.offset.is_some()) {
        (false, false) => left.naive == right.naive,
        (true, true) => left.utc() == right.utc(),
        _ => false,
    }
}

/// `bytes.__repr__`: `b'…'`, in double quotes when it holds `'` and no `"`.
#[must_use]
pub fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut text = String::from("b");
    text.push(char::from(quote));
    for &byte in bytes {
        match byte {
            b'\\' => text.push_str("\\\\"),
            b'\t' => text.push_str("\\t"),
            b'\n' => text.push_str("\\n"),
            b'\r' => text.push_str("\\r"),
            _ if byte == quote => {
                text.push('\\');
                text.push(char::from(byte));
            }
            0x20..=0x7e => text.push(char::from(byte)),
            _ => {
                let _ = write!(text, "\\x{byte:02x}");
            }
        }
    }
    text.push(char::from(quote));
    text
}

impl From<&PyValue> for Value {
    fn from(value: &PyValue) -> Self {
        match value {
            PyValue::None => Self::Null,
            PyValue::Bool(value) => Self::Bool(*value),
            PyValue::Int(digits) => Self::Int(digits.clone()),
            PyValue::Float(float) => Self::Float(*float),
            PyValue::Str(points) => Self::Str(text_of(points)),
            PyValue::List(items) => Self::Seq(Arc::new(items.iter().map(Self::from).collect())),
            PyValue::Dict(entries) => Self::Map(Arc::new(
                entries
                    .iter()
                    .map(|(key, value)| (Self::Str(text_of(key)), Self::from(value)))
                    .collect(),
            )),
        }
    }
}
