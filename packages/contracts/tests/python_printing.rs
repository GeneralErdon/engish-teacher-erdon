//! Values are printed as Python prints them (`vt_contracts::python`): the `repr()` that
//! pydantic shows as an `input_value` in a `bad_event` message, and that the api quotes in a
//! provider's error.
//!
//! The expected values are the `python` part of `tests/golden/speech_ws.json`, recorded by
//! `tests/golden/record_speech_ws.py`:
//!
//! - `non_printable`: the code points `str.isprintable()` refuses, which `repr()` escapes as
//!   `\xNN`, `\uNNNN` or `\UNNNNNNNN`. Control, format, separator (but the space), surrogate,
//!   private-use and non-character code points.
//! - `unassigned`: code points Python's Unicode tables do not assign. They are left out, as
//!   milestone 1 ruled: Python escapes them, the printer shows them as they are, because telling
//!   them apart needs Unicode's tables.
//! - `floats`: `repr()` of a spread of floats: specials, both notations and the edges between
//!   them, every power of ten, integers around 2^53, and fixed pseudo-random bit patterns.

use serde_json::Value;
use vt_contracts::python::{float_repr, string_repr};

const GOLDEN: &str = include_str!("golden/speech_ws.json");

/// One past the largest code point.
const CODE_POINTS: u32 = 0x11_0000;

fn python_part() -> Value {
    let golden: Value =
        serde_json::from_str(GOLDEN).expect("tests/golden/speech_ws.json is a JSON object");
    golden["python"].clone()
}

/// The code points the golden's `[first, last]` ranges cover, as one flag per code point.
fn covered(ranges: &Value) -> Vec<bool> {
    let mut flags = vec![false; CODE_POINTS as usize];
    for range in ranges.as_array().expect("a list of ranges") {
        let bound = |index: usize| {
            usize::try_from(range[index].as_u64().expect("a code point")).expect("fits")
        };
        for flag in &mut flags[bound(0)..=bound(1)] {
            *flag = true;
        }
    }
    flags
}

/// Python's `repr()` of a one-character string, given whether `str.isprintable()` accepts it.
fn expected_repr(point: u32, printable: bool) -> String {
    match char::from_u32(point) {
        Some('\'') => "\"'\"".to_owned(),
        Some('\\') => "'\\\\'".to_owned(),
        Some('\n') => "'\\n'".to_owned(),
        Some('\r') => "'\\r'".to_owned(),
        Some('\t') => "'\\t'".to_owned(),
        Some(c) if printable => format!("'{c}'"),
        _ => match point {
            0..=0xff => format!("'\\x{point:02x}'"),
            0x100..=0xffff => format!("'\\u{point:04x}'"),
            _ => format!("'\\U{point:08x}'"),
        },
    }
}

#[test]
fn every_character_is_escaped_as_python_escapes_it() {
    let python = python_part();
    let non_printable = covered(&python["non_printable"]);
    let unassigned = covered(&python["unassigned"]);
    let mut failures = Vec::new();
    let mut compared = 0;
    for point in 0..CODE_POINTS {
        let index = point as usize;
        if unassigned[index] {
            continue;
        }
        compared += 1;
        let expected = expected_repr(point, !non_printable[index]);
        let actual = string_repr(&[point]);
        if actual != expected {
            failures.push(format!(
                "U+{point:04X}: expected {expected}, printed {actual}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {compared} characters are printed otherwise than Python prints them, \
         for example:\n{}",
        failures.len(),
        failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// A string with both quotes keeps single quotes and escapes its own; one with only a single
/// quote is shown in double quotes, unescaped.
#[test]
fn a_string_is_quoted_as_python_quotes_it() {
    let points = |text: &str| text.chars().map(u32::from).collect::<Vec<_>>();

    assert_eq!(string_repr(&points("it's")), "\"it's\"");
    assert_eq!(string_repr(&points("say \"hi\"")), "'say \"hi\"'");
    assert_eq!(string_repr(&points("both ' and \"")), "'both \\' and \"'");
    assert_eq!(string_repr(&[]), "''");
    assert_eq!(string_repr(&[0xd800, 0xdfff]), "'\\ud800\\udfff'");
}

#[test]
fn floats_are_printed_as_python_prints_them() {
    let python = python_part();
    let floats = python["floats"].as_array().expect("a list of floats");
    let mut failures = Vec::new();
    for shown in floats {
        let shown = shown.as_str().expect("a float's repr");
        let float: f64 = shown
            .parse()
            .unwrap_or_else(|error| panic!("{shown} does not read as a float: {error}"));
        let printed = float_repr(float);
        if printed != shown {
            failures.push(format!("expected {shown}, printed {printed}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} floats are printed otherwise than Python prints them, for example:\n{}",
        failures.len(),
        floats.len(),
        failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
