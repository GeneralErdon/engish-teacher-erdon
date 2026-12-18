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

    /// Depth first, on a stack of its own: a deep value needs no deep call stack.
    fn write_repr(&self, text: &mut String) {
        let mut steps = vec![Repr::Value(self)];
        while let Some(step) = steps.pop() {
            let value = match step {
                Repr::Text(piece) => {
                    text.push_str(piece);
                    continue;
                }
                Repr::Value(value) => value,
            };
            // Each collection pushes its closing text, then its items last to first.
            match value {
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
                    steps.push(Repr::Text("]"));
                    push_items(&mut steps, items);
                }
                Self::Set(items) if items.is_empty() => text.push_str("set()"),
                Self::Set(items) => {
                    text.push('{');
                    steps.push(Repr::Text("}"));
                    push_items(&mut steps, items);
                }
                Self::Map(entries) => {
                    text.push('{');
                    steps.push(Repr::Text("}"));
                    for (index, (key, value)) in entries.iter().enumerate().rev() {
                        steps.extend([Repr::Value(value), Repr::Text(": "), Repr::Value(key)]);
                        if index > 0 {
                            steps.push(Repr::Text(", "));
                        }
                    }
                }
                Self::Pairs(pairs) => {
                    text.push('[');
                    steps.push(Repr::Text("]"));
                    for (index, (key, value)) in pairs.iter().enumerate().rev() {
                        steps.extend([
                            Repr::Text(")"),
                            Repr::Value(value),
                            Repr::Text(", "),
                            Repr::Value(key),
                            Repr::Text("("),
                        ]);
                        if index > 0 {
                            steps.push(Repr::Text(", "));
                        }
                    }
                }
                Self::Recursive => text.push_str("[...]"),
            }
        }
    }

    /// Python's `==`: `1 == 1.0 == True`, NaN differs from itself, and items inside collections
    /// are compared by identity first (the same `Arc`, or `.nan` itself). On a stack of its own:
    /// a deep value needs no deep call stack.
    #[must_use]
    pub fn py_eq(&self, other: &Self) -> bool {
        // Pairs still to compare, each `true` when compared as items (identity first).
        let mut pending = vec![(self, other, false)];
        while let Some((left, right, as_items)) = pending.pop() {
            if as_items && left.same(right) {
                continue;
            }
            if !left.shallow_eq(right, &mut pending) {
                return false;
            }
        }
        true
    }

    /// `==` of two values, their items left in `pending` to compare.
    fn shallow_eq<'a>(
        &'a self,
        other: &'a Self,
        pending: &mut Vec<(&'a Self, &'a Self, bool)>,
    ) -> bool {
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
                if Arc::ptr_eq(left, right) {
                    return true;
                }
                if left.len() != right.len() {
                    return false;
                }
                pending.extend(left.iter().zip(right.iter()).map(|(a, b)| (a, b, true)));
                true
            }
            // `!!omap` and `!!pairs` are lists of tuples: equal to a list only when both are empty.
            (Self::Seq(list), Self::Pairs(pairs)) | (Self::Pairs(pairs), Self::Seq(list)) => {
                list.is_empty() && pairs.is_empty()
            }
            (Self::Pairs(left), Self::Pairs(right)) => {
                if Arc::ptr_eq(left, right) {
                    return true;
                }
                if left.len() != right.len() {
                    return false;
                }
                for ((a, x), (b, y)) in left.iter().zip(right.iter()) {
                    pending.extend([(a, b, true), (x, y, true)]);
                }
                true
            }
            (Self::Map(left), Self::Map(right)) => {
                if Arc::ptr_eq(left, right) {
                    return true;
                }
                if left.len() != right.len() {
                    return false;
                }
                // Keys are hashable, so never collections: finding one takes no deep stack.
                for (key, value) in left.iter() {
                    let Some((_, other)) = right.iter().find(|(other, _)| key.item_eq(other))
                    else {
                        return false;
                    };
                    pending.push((value, other, true));
                }
                true
            }
            // A set's items are hashable too.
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
        self.same(other) || self.py_eq(other)
    }

    /// Whether two items are the same object: the same collection, or `.nan` itself.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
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
        }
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

/// What [`Value::write_repr`] writes next: a value, or a piece of a collection's text.
enum Repr<'a> {
    Value(&'a Value),
    Text(&'static str),
}

/// A list's or a set's items, comma separated, pushed last to first.
fn push_items<'a>(steps: &mut Vec<Repr<'a>>, items: &'a [Value]) {
    for (index, item) in items.iter().enumerate().rev() {
        steps.push(Repr::Value(item));
        if index > 0 {
            steps.push(Repr::Text(", "));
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

/// In a loop, not by recursion: a value nested 1000 deep (a model's answer) takes no more of a
/// worker thread's stack than a flat one.
impl From<&PyValue> for Value {
    fn from(value: &PyValue) -> Self {
        /// A list or dict being converted, with its items or entries still to go.
        enum Open<'a> {
            List(std::slice::Iter<'a, PyValue>, Vec<Value>),
            /// With the key whose value is being converted.
            Dict(
                std::slice::Iter<'a, (Vec<u32>, PyValue)>,
                Vec<(Value, Value)>,
                Option<Value>,
            ),
        }

        let mut open: Vec<Open<'_>> = Vec::new();
        let mut next = value;
        loop {
            let mut done = match next {
                PyValue::None => Some(Self::Null),
                PyValue::Bool(value) => Some(Self::Bool(*value)),
                PyValue::Int(digits) => Some(Self::Int(digits.clone())),
                PyValue::Float(float) => Some(Self::Float(*float)),
                PyValue::Str(points) => Some(Self::Str(text_of(points))),
                PyValue::List(items) => {
                    open.push(Open::List(items.iter(), Vec::with_capacity(items.len())));
                    None
                }
                PyValue::Dict(entries) => {
                    let built = Vec::with_capacity(entries.len());
                    open.push(Open::Dict(entries.iter(), built, None));
                    None
                }
            };
            // `done` goes into the innermost open list or dict, which then gives its next value,
            // or closes and is done in turn.
            loop {
                let Some(innermost) = open.last_mut() else {
                    return done.unwrap_or(Self::Null);
                };
                if let Some(value) = done.take() {
                    match &mut *innermost {
                        Open::List(_, items) => items.push(value),
                        Open::Dict(_, entries, key) => {
                            entries.push((key.take().unwrap_or(Self::Null), value));
                        }
                    }
                }
                let following = match innermost {
                    Open::List(items, _) => items.next(),
                    Open::Dict(entries, _, key) => entries.next().map(|(name, item)| {
                        *key = Some(Self::Str(text_of(name)));
                        item
                    }),
                };
                if let Some(item) = following {
                    next = item;
                    break;
                }
                done = open.pop().map(|closed| match closed {
                    Open::List(_, items) => Self::Seq(Arc::new(items)),
                    Open::Dict(_, entries, _) => Self::Map(Arc::new(entries)),
                });
            }
        }
    }
}

/// Takes the collections apart in a loop: the default drop would recurse once per level. A
/// collection shared with another value is only let go of; the last value holding it takes it
/// apart.
impl Drop for Value {
    fn drop(&mut self) {
        fn take_items(value: &mut Value, into: &mut Vec<Value>) {
            match value {
                Value::Seq(items) | Value::Set(items) => {
                    if let Some(items) = Arc::get_mut(items) {
                        into.append(items);
                    }
                }
                Value::Map(entries) | Value::Pairs(entries) => {
                    if let Some(entries) = Arc::get_mut(entries) {
                        for (key, item) in entries.drain(..) {
                            into.push(key);
                            into.push(item);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut nested = Vec::new();
        take_items(self, &mut nested);
        while let Some(mut value) = nested.pop() {
            take_items(&mut value, &mut nested);
        }
    }
}
