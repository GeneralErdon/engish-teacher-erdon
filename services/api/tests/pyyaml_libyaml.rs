//! YAML read as `frontmatter._safe_load` first reads it in the Python api: `yaml.load(text,
//! Loader=yaml.CSafeLoader)`, which is libyaml 0.2.5's events, `PyYAML` 6.0.3's composer and its
//! pure-Python `SafeConstructor` (`vt_api::pyyaml::libyaml::load`, over `vt-libyaml-events`).
//!
//! Most tests compare with `tests/golden/pyyaml_libyaml.json`, recorded by
//! `tests/golden/record_pyyaml.py` with `CSafeLoader` alone (never through the fallback to the pure
//! `safe_load`), one test per section of its corpus:
//! - Where Python loaded a text, the value is the same, compared by structure: the variant, the
//!   digits of an int, the `repr()` of a float, the code points of a string, the bytes, the date,
//!   the naive time and offset of a datetime (with `isoformat('T')` and `py_str`), the items of a
//!   list, of a set (in any order) and of `!!omap`/`!!pairs`, and the entries of a mapping in
//!   order. `py_str` is Python's `str()` of the value, and `repr()` is checked as `py_str` of a
//!   one-item list holding it.
//! - Where Python raised a `YAMLError`, the load is refused with `ErrorKind::Yaml`, with the
//!   `problem`, `context` and their marks (index, line and column, 0-based) as libyaml gave them
//!   through `PyYAML`, and `line()` is the problem's line, else the context's. A control character
//!   is a `ReaderError`, which has neither: no problem and no line.
//! - The composer's messages are the pure composer's, at libyaml's marks: the Cython composer says
//!   "found undefined alias" and "found duplicate anchor; first occurrence", the pure one names the
//!   anchor, and the golden records both.
//! - Where Python let another exception escape (`ValueError`, `KeyError`, `IndexError`,
//!   `AttributeError`, `TypeError`), the load is refused with `ErrorKind::Escape`, whose problem is
//!   Python's `str()` of the exception, at the line of the node whose construction raised it.
//! - `SafeConstructor` builds the root, then the collections round by round, so the error Python
//!   meets first is the shallowest, not the first in the file (`order`).
//!
//! The golden also holds `resolve_scalar` against `Resolver.resolve`, `py_eq` against `==` over
//! every pair of a list of values, and `libyaml::events` against `yaml.parse`'s events.
//!
//! The audit's sections: simple keys of 1024 and 1025 characters of 2 and 4 bytes (libyaml counts
//! characters), every kind of error after line breaks and characters past ASCII, `!!binary`
//! against Python 3.14's `binascii` (which no longer stops at padding), timestamps, digits of
//! other scripts in `!!int` and `!!float`, and 300 random flow documents. Two more of Python's
//! behaviours pinned there: `int()`'s message cuts the literal's repr to 200 characters
//! (`%.200R`), `float()`'s does not; and a float halfway between two shortest reprs prints the
//! even one (`805138848010533.25` is `805138848010533.2`). `tests/pyyaml_recursion.rs` holds the
//! documents that recurse in Python.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - `.nan` is one shared object (`SafeConstructor.nan_value`): two `.nan` keys are one key, two
//!   `.nan` in a set are one item, and `[.nan] == [.nan]` (Python compares items by identity
//!   first), while `!!float nan` makes a new NaN each time and `.nan == .nan` is false.
//! - A repeated key keeps its first place and its first key object (`{1: a, 1.0: b}` is
//!   `{1: 'b'}`); merged entries come first, a merge list's mappings in reverse order.
//! - `!!int`, `!!float` and `!!bool` go through Python's `int()`, `float()` and `str.lower()`:
//!   spaces around, `0o`/`0x`/`0b` prefixes inside, two signs, and the 4300-digit limit.
//! - The parser's errors come before any construction error; a composer error comes before a
//!   parser error later in the stream, so events are pulled one at a time.
//!
//! The rulings pinned here, not Python's behaviour:
//! - Nesting deeper than [`MAX_DEPTH`] (1000) is refused with "the YAML is nested too deeply":
//!   Python's constructor is iterative and loads 10,000 levels.
//! - A set prints in file order (Python prints in hash order, which for strings changes from run to
//!   run).
//! - An alias of a node still being built is [`Value::Recursive`]; how it prints is not pinned
//!   (Python prints `[...]` or `{...}`), only that printing ends.
//!
//! Left out: a value holding a node that holds itself through an alias met later
//! (`[&a [&b [*a]], *b]`), whose shape depends on the order the Rust constructor builds in; two
//! distinct values holding themselves compared with `==`, which recurses until Python's stack
//! ends; and `str()` of an int past 4300 digits, which Python refuses.

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::pydatetime::PyDateTime;
use vt_api::pyyaml::compose::MAX_DEPTH;
use vt_api::pyyaml::event::{Event, EventKind};
use vt_api::pyyaml::libyaml::{events, load};
use vt_api::pyyaml::resolve::resolve_scalar;
use vt_api::pyyaml::{ErrorKind, Value, YamlError};
use vt_contracts::python::{PyValue, float_repr, points};

const GOLDEN_TEXT: &str = include_str!("golden/pyyaml_libyaml.json");

/// Each bounded-time test's budget.
const BUDGET: Duration = Duration::from_secs(1);

/// The refusal of nesting deeper than [`MAX_DEPTH`].
const TOO_DEEP: &str = "the YAML is nested too deeply";

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    load: Sections,
    resolve: Vec<ResolveCase>,
    equality: Vec<EqualityCase>,
    events: Vec<EventsCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    libyaml: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sections {
    implicit: Vec<LoadCase>,
    styles: Vec<LoadCase>,
    anchors: Vec<LoadCase>,
    keys: Vec<LoadCase>,
    line_ends: Vec<LoadCase>,
    tags: Vec<LoadCase>,
    escapes: Vec<LoadCase>,
    conversions: Vec<LoadCase>,
    control: Vec<LoadCase>,
    line_breaks: Vec<LoadCase>,
    documents: Vec<LoadCase>,
    printed: Vec<LoadCase>,
    order: Vec<LoadCase>,
    simple_keys: Vec<LoadCase>,
    marks: Vec<LoadCase>,
    binary: Vec<LoadCase>,
    timestamps: Vec<LoadCase>,
    fuzz: Vec<LoadCase>,
}

/// A text, and either the value Python loaded or what it raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadCase {
    name: String,
    text: String,
    /// The value, tagged (`record_pyyaml.py` describes the tags).
    value: Option<Json>,
    /// Python's `str()` of the value, where the Rust side prints the same.
    #[serde(rename = "str")]
    shown: Option<String>,
    /// Python's `repr()` of the value, likewise.
    repr: Option<String>,
    error: Option<Raised>,
}

/// What Python raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    /// Whether it is a `YAMLError`.
    yaml_error: bool,
    #[serde(rename = "str")]
    shown: String,
    problem: Option<String>,
    /// `[index, line, column]`, 0-based.
    problem_mark: Option<[u64; 3]>,
    context: Option<String>,
    context_mark: Option<[u64; 3]>,
    /// For a `ComposerError`: the pure composer's messages, which the Rust composer keeps.
    pure: Option<PureMessages>,
    /// For an exception that is not a `YAMLError`: the line of the node that raised it.
    node_line: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PureMessages {
    problem: Option<String>,
    context: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveCase {
    value: String,
    implicit: (bool, bool),
    tag: String,
}

/// A text loading to a list, and Python's `items[i] == items[j]` for every pair.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EqualityCase {
    text: String,
    /// Each item's YAML, for the messages.
    items: Vec<String>,
    equal: Vec<Vec<bool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsCase {
    text: String,
    events: Vec<RecordedEvent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedEvent {
    kind: String,
    start: [u64; 3],
    end: [u64; 3],
    explicit: Option<bool>,
    version: Option<(u32, u32)>,
    anchor: Option<String>,
    tag: Option<String>,
    /// `[plain, quoted]` for a scalar, a bool for a collection.
    implicit: Option<Json>,
    value: Option<String>,
    flow: Option<bool>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- helpers

/// The value of `text`, which must load.
fn loaded(text: &str) -> Value {
    match load(text) {
        Ok(value) => value,
        Err(error) => panic!("{text:?} is refused: {}", described_error(&error)),
    }
}

/// The start of a text, for the messages.
fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(60).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

const fn kind_name(error: &YamlError) -> &'static str {
    match error.kind {
        ErrorKind::Yaml => "Yaml",
        ErrorKind::Escape => "Escape",
    }
}

fn described_error(error: &YamlError) -> String {
    let mark = |mark: Option<[u64; 3]>| mark.map_or_else(|| "-".to_owned(), |m| format!("{m:?}"));
    format!(
        "{} problem {:?} at {}, context {:?} at {}",
        kind_name(error),
        error.problem,
        mark(problem_mark(error)),
        error.context,
        mark(context_mark(error)),
    )
}

fn problem_mark(error: &YamlError) -> Option<[u64; 3]> {
    error
        .problem_mark
        .as_ref()
        .map(|mark| [mark.index, mark.line, mark.column])
}

fn context_mark(error: &YamlError) -> Option<[u64; 3]> {
    error
        .context_mark
        .as_ref()
        .map(|mark| [mark.index, mark.line, mark.column])
}

/// The variant's name. Every variant is named, so a new one is seen here.
const fn variant(value: &Value) -> &'static str {
    match value {
        Value::Null => "Null",
        Value::Bool(_) => "Bool",
        Value::Int(_) => "Int",
        Value::Float(_) => "Float",
        Value::Str(_) => "Str",
        Value::Binary(_) => "Binary",
        Value::Date(_) => "Date",
        Value::DateTime(_) => "DateTime",
        Value::Seq(_) => "Seq",
        Value::Map(_) => "Map",
        Value::Set(_) => "Set",
        Value::Pairs(_) => "Pairs",
        Value::Recursive => "Recursive",
    }
}

/// A value for the messages: its variant, and its `py_str` when it holds no collection.
fn described(value: &Value) -> String {
    match value {
        Value::Seq(items) | Value::Set(items) => format!("{} of {}", variant(value), items.len()),
        Value::Map(entries) | Value::Pairs(entries) => {
            format!("{} of {}", variant(value), entries.len())
        }
        Value::Recursive => "Recursive".to_owned(),
        scalar => format!("{} {}", variant(scalar), scalar.py_str()),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut shown = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(shown, "{byte:02x}");
    }
    shown
}

/// The `index`th number of a JSON list.
fn number<T: TryFrom<u64>>(list: &Json, index: usize) -> Option<T> {
    list.get(index)?.as_u64().and_then(|n| T::try_from(n).ok())
}

fn date_of(list: &Json) -> Option<NaiveDate> {
    let year = i32::try_from(list.get(0)?.as_i64()?).ok()?;
    NaiveDate::from_ymd_opt(year, number(list, 1)?, number(list, 2)?)
}

// ---------------------------------------------------------------- comparing values

/// How `actual` differs from the tagged `expected`, if it does.
fn differs(actual: &Value, expected: &Json) -> Option<String> {
    let Some((tag, inner)) = expected.as_object().and_then(|object| object.iter().next()) else {
        return Some(format!("the golden holds no tagged value: {expected}"));
    };
    let same = match (tag.as_str(), actual) {
        ("null", Value::Null) | ("recursive", Value::Recursive) => true,
        ("bool", Value::Bool(flag)) => inner.as_bool() == Some(*flag),
        ("int", Value::Int(digits)) => inner.as_str() == Some(digits.as_str()),
        ("float", Value::Float(float)) => inner.as_str() == Some(float_repr(*float).as_str()),
        ("str", Value::Str(text)) => inner.as_str() == Some(text.as_str()),
        ("binary", Value::Binary(bytes)) => inner.as_str() == Some(hex(bytes).as_str()),
        ("date", Value::Date(date)) => date_of(inner) == Some(*date),
        ("datetime", Value::DateTime(datetime)) => return datetime_differs(datetime, inner),
        ("seq", Value::Seq(items)) => return items_differ(&items[..], inner),
        ("set", Value::Set(items)) => return set_differs(&items[..], inner),
        ("map", Value::Map(entries)) | ("pairs", Value::Pairs(entries)) => {
            return entries_differ(&entries[..], inner);
        }
        _ => false,
    };
    (!same).then(|| format!("expected {expected}, found {}", described(actual)))
}

fn datetime_differs(actual: &PyDateTime, expected: &Json) -> Option<String> {
    let fields = &expected["naive"];
    let naive = date_of(fields).and_then(|date| {
        date.and_hms_micro_opt(
            number(fields, 3)?,
            number(fields, 4)?,
            number(fields, 5)?,
            number(fields, 6)?,
        )
    });
    let mut wrong = Vec::new();
    if naive != Some(actual.naive) {
        wrong.push(format!("naive {} where Python has {fields}", actual.naive));
    }
    let offset = actual
        .offset
        .map(|offset| i64::from(offset.local_minus_utc()));
    if offset != expected["offset"].as_i64() {
        wrong.push(format!(
            "offset {offset:?} where Python has {}",
            expected["offset"]
        ));
    }
    let iso = actual.isoformat('T');
    if Some(iso.as_str()) != expected["iso"].as_str() {
        wrong.push(format!(
            "isoformat {iso:?} where Python has {}",
            expected["iso"]
        ));
    }
    let shown = actual.py_str();
    if Some(shown.as_str()) != expected["str"].as_str() {
        wrong.push(format!(
            "py_str {shown:?} where Python has {}",
            expected["str"]
        ));
    }
    (!wrong.is_empty()).then(|| wrong.join("; "))
}

fn items_differ(items: &[Value], expected: &Json) -> Option<String> {
    let Some(expected) = expected.as_array() else {
        return Some(format!("the golden holds no list: {expected}"));
    };
    if items.len() != expected.len() {
        return Some(format!(
            "{} items where Python has {}",
            items.len(),
            expected.len()
        ));
    }
    items
        .iter()
        .zip(expected)
        .enumerate()
        .find_map(|(index, (item, want))| {
            differs(item, want).map(|why| format!("[{index}]: {why}"))
        })
}

/// A set's items in any order: Python's order is its hashes'.
fn set_differs(items: &[Value], expected: &Json) -> Option<String> {
    let Some(expected) = expected.as_array() else {
        return Some(format!("the golden holds no list: {expected}"));
    };
    if items.len() != expected.len() {
        return Some(format!(
            "{} items where Python's set has {}",
            items.len(),
            expected.len()
        ));
    }
    let mut unmatched: Vec<&Value> = items.iter().collect();
    for want in expected {
        match unmatched
            .iter()
            .position(|item| differs(item, want).is_none())
        {
            Some(index) => {
                unmatched.swap_remove(index);
            }
            None => return Some(format!("the set lacks {want}")),
        }
    }
    None
}

fn entries_differ(entries: &[(Value, Value)], expected: &Json) -> Option<String> {
    let Some(expected) = expected.as_array() else {
        return Some(format!("the golden holds no list: {expected}"));
    };
    if entries.len() != expected.len() {
        return Some(format!(
            "{} entries where Python has {}",
            entries.len(),
            expected.len()
        ));
    }
    entries
        .iter()
        .zip(expected)
        .enumerate()
        .find_map(|(index, ((key, value), want))| {
            differs(key, &want[0])
                .map(|why| format!("key {index}: {why}"))
                .or_else(|| differs(value, &want[1]).map(|why| format!("value {index}: {why}")))
        })
}

// ---------------------------------------------------------------- comparing loads

/// What differs between Rust's refusal and Python's exception.
fn error_differs(error: &YamlError, raised: &Raised) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut compare = |what: &str, ours: Option<&str>, theirs: Option<&str>| {
        if ours != theirs {
            wrong.push(format!("{what} {ours:?} where Python has {theirs:?}"));
        }
    };
    if raised.yaml_error {
        let (problem, context) = match &raised.pure {
            Some(pure) => (pure.problem.as_deref(), pure.context.as_deref()),
            None => (raised.problem.as_deref(), raised.context.as_deref()),
        };
        compare("problem", error.problem.as_deref(), problem);
        compare("context", error.context.as_deref(), context);
        if !matches!(error.kind, ErrorKind::Yaml) {
            wrong.push(format!(
                "an {} refusal where Python raised the YAMLError {}",
                kind_name(error),
                raised.class
            ));
        }
        if problem_mark(error) != raised.problem_mark {
            wrong.push(format!(
                "problem mark {:?} where Python has {:?}",
                problem_mark(error),
                raised.problem_mark
            ));
        }
        if context_mark(error) != raised.context_mark {
            wrong.push(format!(
                "context mark {:?} where Python has {:?}",
                context_mark(error),
                raised.context_mark
            ));
        }
        let line = raised
            .problem_mark
            .or(raised.context_mark)
            .map(|mark| mark[1]);
        if error.line() != line {
            wrong.push(format!(
                "line {:?} where Python's is {line:?}",
                error.line()
            ));
        }
    } else {
        compare("problem", error.problem.as_deref(), Some(&raised.shown));
        if !matches!(error.kind, ErrorKind::Escape) {
            wrong.push(format!(
                "a {} refusal where Python let {} escape",
                kind_name(error),
                raised.class
            ));
        }
        if error.line() != raised.node_line {
            wrong.push(format!(
                "line {:?} where the node is on line {:?}",
                error.line(),
                raised.node_line
            ));
        }
    }
    wrong
}

fn check_value(value: Value, case: &LoadCase) -> Result<(), String> {
    let Some(expected) = &case.value else {
        return Err("the golden holds neither value nor error".to_owned());
    };
    if let Some(why) = differs(&value, expected) {
        return Err(why);
    }
    if let Some(shown) = &case.shown {
        let ours = value.py_str();
        if ours != *shown {
            return Err(format!("py_str {ours:?} where str() is {shown:?}"));
        }
    }
    if let Some(repr) = &case.repr {
        let ours = Value::Seq(Arc::new(vec![value])).py_str();
        let theirs = format!("[{repr}]");
        if ours != theirs {
            return Err(format!(
                "py_str of a list holding it is {ours:?} where Python's is {theirs:?}"
            ));
        }
    }
    Ok(())
}

fn check_case(case: &LoadCase) -> Result<(), String> {
    match (load(&case.text), &case.error) {
        (Ok(value), None) => check_value(value, case),
        (Err(error), Some(raised)) => {
            let wrong = error_differs(&error, raised);
            if wrong.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "{} ({})",
                    wrong.join("; "),
                    described_error(&error)
                ))
            }
        }
        (Ok(value), Some(raised)) => Err(format!(
            "loaded {} where Python raised {}: {:?}",
            described(&value),
            raised.class,
            raised.shown
        )),
        (Err(error), None) => Err(format!(
            "refused, {}, where Python loaded it",
            described_error(&error)
        )),
    }
}

fn check_section(cases: &[LoadCase]) {
    assert!(!cases.is_empty(), "the golden holds no case");
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            check_case(case)
                .err()
                .map(|why| format!("{:?} ({:?}): {why}", case.name, short(&case.text)))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ from CSafeLoader:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

// ---------------------------------------------------------------- the golden's sections

#[test]
fn the_golden_is_pyyaml_6_0_3_over_libyaml_0_2_5() {
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
    assert_eq!(GOLDEN.versions.libyaml, "0.2.5");
}

#[test]
fn implicit_forms_load_as_csafeloader() {
    check_section(&GOLDEN.load.implicit);
}

#[test]
fn quoted_block_and_flow_styles_load_as_csafeloader() {
    check_section(&GOLDEN.load.styles);
}

#[test]
fn anchors_aliases_and_merges_load_as_csafeloader() {
    check_section(&GOLDEN.load.anchors);
}

#[test]
fn duplicate_and_complex_keys_load_as_csafeloader() {
    check_section(&GOLDEN.load.keys);
}

#[test]
fn crlf_cr_tabs_and_byte_order_marks_load_as_csafeloader() {
    check_section(&GOLDEN.load.line_ends);
}

#[test]
fn tags_binary_sets_and_ordered_maps_load_as_csafeloader() {
    check_section(&GOLDEN.load.tags);
}

#[test]
fn python_exceptions_escape_with_their_text_at_the_node_line() {
    check_section(&GOLDEN.load.escapes);
}

#[test]
fn explicit_ints_and_floats_convert_as_python_does() {
    check_section(&GOLDEN.load.conversions);
}

#[test]
fn control_characters_are_refused_with_no_problem_and_no_line() {
    check_section(&GOLDEN.load.control);
}

#[test]
fn python_line_breaks_inside_values_load_as_csafeloader() {
    check_section(&GOLDEN.load.line_breaks);
}

#[test]
fn documents_and_directives_load_as_csafeloader() {
    check_section(&GOLDEN.load.documents);
}

#[test]
fn values_print_as_python_str_and_repr() {
    check_section(&GOLDEN.load.printed);
}

#[test]
fn construction_errors_come_in_python_order() {
    check_section(&GOLDEN.load.order);
}

#[test]
fn simple_keys_end_at_1024_characters_as_libyaml_counts_them() {
    check_section(&GOLDEN.load.simple_keys);
}

#[test]
fn marks_count_characters_after_line_breaks_and_astral_characters() {
    check_section(&GOLDEN.load.marks);
}

#[test]
fn binary_decodes_as_python_3_14_binascii() {
    check_section(&GOLDEN.load.binary);
}

#[test]
fn timestamps_offsets_fractions_and_impossible_days_load_as_csafeloader() {
    check_section(&GOLDEN.load.timestamps);
}

#[test]
fn random_flow_documents_load_as_csafeloader() {
    check_section(&GOLDEN.load.fuzz);
}

#[test]
fn resolve_scalar_matches_pyyaml_resolver() {
    let cases = &GOLDEN.resolve;
    assert!(cases.len() > 100, "the golden holds {} cases", cases.len());
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let tag = resolve_scalar(&case.value, case.implicit);
            (tag != case.tag).then(|| {
                format!(
                    "{:?} {:?}: {tag} where Python resolved {}",
                    short(&case.value),
                    case.implicit,
                    case.tag
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

#[test]
fn py_eq_matches_python_equality() {
    for case in &GOLDEN.equality {
        let value = loaded(&case.text);
        let Value::Seq(items) = &value else {
            panic!("the list loads as {}", described(&value));
        };
        assert_eq!(items.len(), case.items.len());
        let mut wrong = Vec::new();
        for (left, row) in case.equal.iter().enumerate() {
            for (right, &equal) in row.iter().enumerate() {
                if items[left].py_eq(&items[right]) != equal {
                    wrong.push(format!(
                        "({}) == ({}) is {equal} in Python",
                        short(&case.items[left]),
                        short(&case.items[right])
                    ));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} pairs differ:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}

/// An event as one line, for both sides: Rust's `Debug` of each field.
fn event_line(event: &Event) -> String {
    let what = match &event.kind {
        EventKind::StreamStart => "StreamStart".to_owned(),
        EventKind::StreamEnd => "StreamEnd".to_owned(),
        EventKind::DocumentStart {
            explicit, version, ..
        } => format!("DocumentStart explicit={explicit:?} version={version:?}"),
        EventKind::DocumentEnd => "DocumentEnd".to_owned(),
        EventKind::Alias { anchor, .. } => format!("Alias anchor={anchor:?}"),
        EventKind::Scalar {
            anchor,
            tag,
            implicit,
            value,
            ..
        } => format!("Scalar anchor={anchor:?} tag={tag:?} implicit={implicit:?} value={value:?}"),
        EventKind::SequenceStart {
            anchor,
            tag,
            implicit,
            flow,
            ..
        } => format!(
            "SequenceStart anchor={anchor:?} tag={tag:?} implicit={implicit:?} flow={flow:?}"
        ),
        EventKind::SequenceEnd => "SequenceEnd".to_owned(),
        EventKind::MappingStart {
            anchor,
            tag,
            implicit,
            flow,
            ..
        } => format!(
            "MappingStart anchor={anchor:?} tag={tag:?} implicit={implicit:?} flow={flow:?}"
        ),
        EventKind::MappingEnd => "MappingEnd".to_owned(),
    };
    let start = [event.start.index, event.start.line, event.start.column];
    let end = [event.end.index, event.end.line, event.end.column];
    format!("{what} {start:?}-{end:?}")
}

fn recorded_line(event: &RecordedEvent) -> String {
    let scalar_implicit = || {
        event
            .implicit
            .as_ref()
            .and_then(|implicit| Some((implicit.get(0)?.as_bool()?, implicit.get(1)?.as_bool()?)))
    };
    let collection_implicit = event.implicit.as_ref().and_then(Json::as_bool);
    let what = match event.kind.as_str() {
        "DocumentStart" => format!(
            "DocumentStart explicit={:?} version={:?}",
            event.explicit.unwrap_or_default(),
            event.version
        ),
        "Alias" => format!(
            "Alias anchor={:?}",
            event.anchor.clone().unwrap_or_default()
        ),
        "Scalar" => format!(
            "Scalar anchor={:?} tag={:?} implicit={:?} value={:?}",
            event.anchor,
            event.tag,
            scalar_implicit().unwrap_or_default(),
            event.value.clone().unwrap_or_default()
        ),
        "SequenceStart" | "MappingStart" => format!(
            "{} anchor={:?} tag={:?} implicit={:?} flow={:?}",
            event.kind,
            event.anchor,
            event.tag,
            collection_implicit.unwrap_or_default(),
            event.flow.unwrap_or_default()
        ),
        other => other.to_owned(),
    };
    format!("{what} {:?}-{:?}", event.start, event.end)
}

#[test]
fn events_are_the_cparser_events() {
    for case in &GOLDEN.events {
        let found: Vec<String> = match events(&case.text) {
            Ok(found) => found.iter().map(event_line).collect(),
            Err(error) => panic!("{:?} is refused: {}", case.text, described_error(&error)),
        };
        let expected: Vec<String> = case.events.iter().map(recorded_line).collect();
        assert_eq!(found, expected, "the events of {:?}", case.text);
    }
}

// ---------------------------------------------------------------- equality and printing

#[test]
fn one_one_point_zero_and_true_are_equal() {
    let value = loaded("[1, 1.0, true, 0x1, '1', 2]");
    let Value::Seq(items) = &value else {
        panic!("the list loads as {}", described(&value));
    };
    for left in &items[..4] {
        for right in &items[..4] {
            assert!(left.py_eq(right), "{} == {}", left.py_str(), right.py_str());
        }
        assert!(!left.py_eq(&items[4]), "{} != '1'", left.py_str());
        assert!(!left.py_eq(&items[5]), "{} != 2", left.py_str());
    }
}

#[test]
fn nan_differs_from_itself_but_not_inside_one_shared_list() {
    let value = loaded("[!!float nan, &n [!!float nan], *n, [!!float nan]]");
    let Value::Seq(items) = &value else {
        panic!("the list loads as {}", described(&value));
    };
    assert!(!items[0].py_eq(&items[0]), "nan == nan is false");
    assert!(
        items[1].py_eq(&items[2]),
        "one list holding nan equals itself"
    );
    assert!(
        items[1].py_eq(&items[1]),
        "one list holding nan equals itself"
    );
    assert!(
        !items[1].py_eq(&items[3]),
        "two lists holding a nan each differ"
    );
}

#[test]
fn a_set_prints_in_file_order() {
    let value = loaded("!!set {b, a, 3, 1, b}");
    assert_eq!(value.py_str(), "{'b', 'a', 3, 1}");
    let Value::Set(items) = &value else {
        panic!("the set loads as {}", described(&value));
    };
    let shown: Vec<String> = items.iter().map(Value::py_str).collect();
    assert_eq!(shown, ["b", "a", "3", "1"]);
    assert_eq!(
        loaded("{s: !!set {z, y}, t: [!!set {}]}").py_str(),
        "{'s': {'z', 'y'}, 't': [set()]}"
    );
    assert_eq!(loaded("!!set {}").py_str(), "set()");
}

#[test]
fn a_py_value_becomes_the_same_value() {
    let given = PyValue::Dict(vec![
        (
            points("a"),
            PyValue::List(vec![
                PyValue::Int("1".to_owned()),
                PyValue::Float(1.5),
                PyValue::None,
                PyValue::Bool(true),
                PyValue::text("x"),
            ]),
        ),
        (
            points("big"),
            PyValue::Int("-123456789012345678901234567890".to_owned()),
        ),
        (points("it's"), PyValue::Dict(Vec::new())),
    ]);
    let value = Value::from(&given);
    assert_eq!(
        value.py_str(),
        "{'a': [1, 1.5, None, True, 'x'], 'big': -123456789012345678901234567890, \"it's\": {}}"
    );
    let read =
        loaded("{a: [1, 1.5, ~, true, x], big: -123456789012345678901234567890, \"it's\": {}}");
    assert!(
        value.py_eq(&read),
        "the PyValue equals the YAML it reads as"
    );
    assert!(matches!(Value::from(&PyValue::None), Value::Null));
    assert!(matches!(
        Value::from(&PyValue::Bool(false)),
        Value::Bool(false)
    ));
    assert!(
        matches!(&Value::from(&PyValue::Int("-7".to_owned())), Value::Int(digits) if digits == "-7")
    );
    assert!(
        matches!(Value::from(&PyValue::Float(f64::INFINITY)), Value::Float(float) if float.is_infinite() && float.is_sign_positive())
    );
    assert!(matches!(&Value::from(&PyValue::text("é")), Value::Str(text) if text == "é"));
    assert!(
        matches!(&Value::from(&PyValue::List(Vec::new())), Value::Seq(items) if items.is_empty())
    );
}

// ---------------------------------------------------------------- bounded time and depth

/// `levels` anchored lists, each of nine aliases of the one before: 9^levels strings once
/// expanded.
fn alias_bomb(levels: usize) -> String {
    let names: Vec<char> = ('a'..='z').take(levels).collect();
    let mut text = format!(
        "{0}: &{0} [lol, lol, lol, lol, lol, lol, lol, lol, lol]\n",
        names[0]
    );
    for pair in names.windows(2) {
        let (below, name) = (pair[0], pair[1]);
        let aliases = vec![format!("*{below}"); 9].join(", ");
        let _ = writeln!(text, "{name}: &{name} [{aliases}]");
    }
    text
}

#[test]
fn a_nine_level_alias_bomb_loads_within_a_second() {
    let text = alias_bomb(9);
    let started = Instant::now();
    let value = loaded(&text);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "the bomb took {elapsed:?}");

    let Value::Map(entries) = &value else {
        panic!("the bomb loads as {}", described(&value));
    };
    assert_eq!(entries.len(), 9);
    let (Value::Seq(below), Value::Seq(top)) = (&entries[7].1, &entries[8].1) else {
        panic!("the last two values are not lists");
    };
    assert_eq!(top.len(), 9);
    for item in top.iter() {
        let Value::Seq(alias) = item else {
            panic!("an alias loads as {}", described(item));
        };
        assert!(
            Arc::ptr_eq(alias, below),
            "every alias shares the anchored list"
        );
    }

    let started = Instant::now();
    assert!(value.py_eq(&value), "a value equals itself");
    assert!(top[0].py_eq(&top[8]), "two aliases of one list are equal");
    drop(value);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "comparing and dropping took {elapsed:?}");
}

fn refused_as_too_deep(name: &str, text: &str) {
    let started = Instant::now();
    let outcome = load(text);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "{name}: took {elapsed:?}");
    match outcome {
        Ok(value) => {
            // Dropping it could overflow the stack; the test fails either way.
            std::mem::forget(value);
            panic!("{name}: loaded");
        }
        Err(error) => {
            assert!(
                matches!(error.kind, ErrorKind::Yaml),
                "{name}: {}",
                described_error(&error)
            );
            assert_eq!(
                error.problem.as_deref(),
                Some(TOO_DEEP),
                "{name}: {}",
                described_error(&error)
            );
        }
    }
}

#[test]
fn ten_thousand_levels_of_nesting_give_the_depth_error_within_a_second() {
    const LEVELS: usize = 10_000;
    refused_as_too_deep(
        "flow sequences",
        &format!("{}{}", "[".repeat(LEVELS), "]".repeat(LEVELS)),
    );
    refused_as_too_deep(
        "flow mappings",
        &format!("{}{}", "{a: ".repeat(LEVELS), "}".repeat(LEVELS)),
    );
    refused_as_too_deep("block sequences", &format!("{}x", "- ".repeat(LEVELS)));
    refused_as_too_deep(
        "sequences of mappings",
        &format!("{}{}", "[{a: ".repeat(LEVELS / 2), "}]".repeat(LEVELS / 2)),
    );
}

/// The collections nested at the first item of each: `[[[]]]` is 3.
fn depth(value: &Value) -> usize {
    let mut levels = 0;
    let mut current = Some(value);
    while let Some(node) = current {
        current = match node {
            Value::Seq(items) => {
                levels += 1;
                items.first()
            }
            Value::Map(entries) => {
                levels += 1;
                entries.first().map(|(_, inner)| inner)
            }
            _ => None,
        };
    }
    levels
}

#[test]
fn max_depth_levels_load_and_one_more_is_refused() {
    const LEVELS: usize = 1000;
    assert_eq!(MAX_DEPTH, 1000);
    let sequences = loaded(&format!("{}{}", "[".repeat(LEVELS), "]".repeat(LEVELS)));
    assert_eq!(depth(&sequences), LEVELS);
    let mappings = loaded(&format!(
        "{}{{}}{}",
        "{a: ".repeat(LEVELS - 1),
        "}".repeat(LEVELS - 1)
    ));
    assert_eq!(depth(&mappings), LEVELS);
    refused_as_too_deep(
        "one more sequence",
        &format!("{}{}", "[".repeat(LEVELS + 1), "]".repeat(LEVELS + 1)),
    );
    refused_as_too_deep(
        "one more mapping",
        &format!("{}{{}}{}", "{a: ".repeat(LEVELS), "}".repeat(LEVELS)),
    );
}

#[test]
fn a_sequence_holding_itself_holds_recursive() {
    let started = Instant::now();
    let value = loaded("&a [*a]");
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "the load took {elapsed:?}");
    let Value::Seq(items) = &value else {
        panic!("it loads as {}", described(&value));
    };
    assert_eq!(items.len(), 1);
    assert!(
        matches!(items[0], Value::Recursive),
        "it holds {}",
        variant(&items[0])
    );

    let started = Instant::now();
    assert!(value.py_eq(&value), "it equals itself");
    let _ = value.py_str();
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "comparing and printing took {elapsed:?}");
}

#[test]
fn values_1000_levels_deep_compare_print_and_drop() {
    values_1000_levels_deep();
}

/// Set in a child: its `child_*` test runs.
const CHILD: &str = "VT_PYYAML_LIBYAML_CHILD";

/// The stacks of [`child_values_1000_levels_deep`]'s threads, as `RUST_MIN_STACK` sets them:
/// smaller than the 2 MiB of libtest's threads and tokio's workers. Windows' debug legs (measured
/// by `llvm-cov`) take more stack per call than Linux's; comparing and printing values 1000 levels
/// deep took between 512 KiB and 1 MiB here on Linux. Off Windows, a quarter of a mebibyte; on
/// Windows, whose debug frames are bigger, half the default.
const SMALL_STACK: &str = if cfg!(windows) { "1048576" } else { "262144" };

#[test]
fn values_1000_levels_deep_fit_in_a_small_stack() {
    // In a child process: a stack that overflows aborts the process.
    let test = "child_values_1000_levels_deep";
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([test, "--exact", "--ignored", "--test-threads=1"])
        .env(CHILD, "1")
        .env("RUST_MIN_STACK", SMALL_STACK)
        .output()
        .expect("the test binary runs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{test} failed in a child process:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "{test} did not run in the child process:\n{stdout}"
    );
}

#[test]
#[ignore = "run by values_1000_levels_deep_fit_in_a_small_stack, in a child process"]
fn child_values_1000_levels_deep() {
    // Loading, `py_eq`, `py_str` and dropping, shared values included, must not take the stack
    // per level.
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    values_1000_levels_deep();
    a_value_shared_by_aliases_outlives_the_one_dropped();
}

#[test]
fn nested_py_values_convert_in_order() {
    // The conversion keeps its open lists and dicts on a stack of its own: items and entries keep
    // their order, keys their text, however they nest. The text is Python 3.14's `repr()`.
    let dict = |entries: Vec<(&str, PyValue)>| {
        PyValue::Dict(
            entries
                .into_iter()
                .map(|(key, value)| (points(key), value))
                .collect(),
        )
    };
    let int = |digits: &str| PyValue::Int(digits.to_owned());
    let given = dict(vec![
        (
            "a",
            PyValue::List(vec![
                dict(vec![
                    ("x", int("1")),
                    (
                        "y",
                        PyValue::List(vec![int("2"), dict(vec![("z", PyValue::None)])]),
                    ),
                ]),
                PyValue::List(Vec::new()),
                PyValue::List(vec![PyValue::List(vec![int("3")])]),
            ]),
        ),
        (
            "b",
            dict(vec![
                ("c", dict(vec![("d", PyValue::text("e"))])),
                (
                    "f",
                    PyValue::List(vec![PyValue::Bool(true), PyValue::Float(1.5)]),
                ),
            ]),
        ),
        ("g", PyValue::text("h")),
    ]);

    let value = Value::from(&given);

    assert_eq!(
        value.py_str(),
        concat!(
            "{'a': [{'x': 1, 'y': [2, {'z': None}]}, [], [[3]]], ",
            "'b': {'c': {'d': 'e'}, 'f': [True, 1.5]}, 'g': 'h'}"
        )
    );
    let Value::Map(entries) = &value else {
        panic!("a map: {}", value.py_str());
    };
    assert!(
        entries.iter().all(|(key, _)| matches!(key, Value::Str(_))),
        "every key is a str"
    );
}

/// How many sequences hold one another from `value` down, each the only item of the one before,
/// walked in a loop.
fn sequence_depth(value: &Value) -> usize {
    let mut depth = 0;
    let mut here = value;
    while let Value::Seq(items) = here {
        depth += 1;
        match items.as_slice() {
            [inner] => here = inner,
            _ => break,
        }
    }
    depth
}

#[test]
fn a_value_shared_by_aliases_outlives_the_one_dropped() {
    // The anchor's sequence, 998 levels deep, is shared by its alias (one `Arc`). Dropping the
    // document leaves the copy that still holds it whole; dropping that copy takes it apart.
    let text = format!(
        "- &deep {}{}\n- *deep\n- *deep\n",
        "[".repeat(998),
        "]".repeat(998)
    );
    let document = loaded(&text);
    let Value::Seq(items) = &document else {
        panic!("a sequence");
    };
    assert_eq!(items.len(), 3);
    let kept = items[1].clone();
    let (Value::Seq(first), Value::Seq(kept_items)) = (&items[0], &kept) else {
        panic!("sequences");
    };
    assert!(
        Arc::ptr_eq(first, kept_items),
        "the alias shares the anchor's sequence"
    );

    drop(document);

    assert_eq!(sequence_depth(&kept), 998);
    drop(kept);

    let recursive = loaded("&a [*a, [*a]]");
    drop(recursive);
}

/// Values 1000 levels deep (`MAX_DEPTH`) load, compare, print and drop.
fn values_1000_levels_deep() {
    let sequences = format!("{}{}", "[".repeat(1000), "]".repeat(1000));
    let mappings = format!("{}{{}}{}", "{a: ".repeat(999), "}".repeat(999));
    let mixed = format!("{}{}", "[{a: ".repeat(500), "}]".repeat(500));
    let printed = [
        sequences.clone(),
        format!("{}{{}}{}", "{'a': ".repeat(999), "}".repeat(999)),
        format!(
            "{}[{{'a': None}}]{}",
            "[{'a': ".repeat(499),
            "}]".repeat(499)
        ),
    ];
    for (text, shown) in [sequences, mappings, mixed].iter().zip(printed) {
        // Two loads: no `Arc` is shared, so `py_eq` walks every level.
        let (left, right) = (loaded(text), loaded(text));
        assert!(left.py_eq(&right), "{}: equal", short(text));
        assert_eq!(left.py_str(), shown, "{}: printed", short(text));
        drop(left);
        drop(right);
    }
    let one = loaded(&format!("{}1{}", "[".repeat(999), "]".repeat(999)));
    let two = loaded(&format!("{}2{}", "[".repeat(999), "]".repeat(999)));
    let one_point_zero = loaded(&format!("{}1.0{}", "[".repeat(999), "]".repeat(999)));
    assert!(!one.py_eq(&two), "they differ at the bottom");
    assert!(one.py_eq(&one_point_zero), "1 == 1.0 at the bottom");
}
