//! YAML read as the Python api's `frontmatter._safe_load` reads it
//! (`vt_api::pyyaml::load::safe_load`): `yaml.load(text, Loader=yaml.CSafeLoader)` first, and
//! where it raises a `YAMLError`, `yaml.safe_load(text)`, PyYAML 6.0.3's pure-Python reader,
//! scanner and parser (`vt_api::pyyaml::pure`), whose value or exception is the answer. An
//! exception that is not a `YAMLError` escapes at once, from either reader.
//!
//! `tests/golden/pyyaml_load.json` is recorded by `tests/golden/record_pyyaml.py` with the real
//! `_safe_load`, over Task 2's corpus (whose texts, and answers where libyaml answers, are
//! `pyyaml_libyaml.json`'s, read from there), Task 3's (`record_pyyaml_scanner.py`'s own, but its
//! texts past 600 characters), and Task 4's: a BOM inside values, `%YAML` and `%TAG` directives,
//! one text for each of the 83 `ParserError`s a search over short texts found, and texts the two
//! readers part on, both ways. Each case records:
//! - which reader answered (`path`), and the value or the exception, compared as
//!   `pyyaml_libyaml.rs` compares them: values by structure, a `YAMLError` as `ErrorKind::Yaml`
//!   with its problem, context and both marks exactly, any other exception as `ErrorKind::Escape`
//!   with its `str()`, at the line of the node that raised it where a node did (an exception
//!   raised while reading has no node, and its line is not pinned);
//! - what `yaml.load(text, Loader=yaml.SafeLoader)` answers, for `pure::load`, where it differs.
//!
//! The audit added `parser_edges` (the parser's look-ahead against the scanner's errors,
//! indentless sequences under keys and in values, empty values everywhere, `!` against `!!` and
//! `!<!>`, anchors on empty nodes, `%TAG` handles across documents, tags that are not UTF-8 or
//! hold a NUL, directives between documents) and `anchor_before_bad_tag`: `CParser` checks a
//! duplicate anchor before it decodes the node's tag, so its `ComposerError` sends `_safe_load`
//! to pure `PyYAML`, whose scanner refuses the tag with a `YAMLError`, not an escape.
//!
//! The golden's `parse` holds `yaml.parse(text, Loader=yaml.SafeLoader)`'s events for Task 4's
//! texts and Task 2's documents: every event before the error, then the error. Events compare as
//! `pyyaml_libyaml.rs` compares libyaml's, with the scalar's style too (PyYAML's `None` is
//! `ScalarStyle::Plain`).
//!
//! Python's behaviours worth knowing, pinned by the golden:
//! - libyaml reads a tag as a C string: `!%00 x` is the non-specific `!`, so `'x'`, and `!a%00b`
//!   is `!a`; PyYAML keeps the NUL. A tag that is not UTF-8 (`!%C0%80 x`) makes the Cython
//!   composer raise `UnicodeDecodeError` ("'utf-8' codec can't decode byte 0xc0 in position 1:
//!   invalid start byte", the position within the whole tag), which escapes.
//! - libyaml skips a BOM at the start of any line, PyYAML at index 0 only; libyaml reads
//!   `%YAML` 1.1 and 1.2 only, PyYAML any 1.x, and PyYAML skips unknown directives.
//! - A lone surrogate PyYAML reads (`"\ud800"`) is U+FFFD (ruling, as in Task 3: a Rust `String`
//!   holds none).
//!
//! Recursion, as Python counts frames under the constructor's model (`CALLER_FRAMES = 11`: the
//! api's frames down to `_safe_load`), measured with `_safe_load` called from exactly that depth:
//! - pure PyYAML's composer recurses, two frames per level: through the pure reader, 480 levels
//!   load and 500, 1000 and 10,000 raise `RecursionError`, which escapes. (The exact limit lies
//!   between 487 and 490 levels, by construct; it is not pinned.)
//! - `yaml.safe_load` is one frame more than `yaml.load`: a chain of merges loads up to 982
//!   links through the pure reader (983 through libyaml), and of `=` keys up to 978 (979).
//! - Nesting deeper than `MAX_DEPTH` that libyaml reads is "the YAML is nested too deeply", with
//!   no fallback to the pure reader (Task 2's ruling): Python loaded it.
//!
//! Aliases of a long text (Task 9's ruling): Python's aliases share one `str`, a `Value` copies
//! it, so a small file of many aliases to a long text would exhaust memory where Python read it
//! in milliseconds. The constructor counts the scalar text the value holds (texts, mapping keys
//! too, integers' digits, binary data; each alias of a text again) and past `MAX_TEXT` (16 MiB)
//! refuses with "the YAML's aliases repeat too much text", a `YAMLError` at the root node's
//! start, from either reader, with no fallback. An alias of a collection shares it, as in
//! Python, and its text counts once.
//!
//! Merges fanned out (the fix pass's ruling): flattening copies the pairs each `<<` merges, so
//! nine aliases of nine aliases… of a mapping merge 9^n pairs from a few hundred bytes, where the
//! mappings built hold nine keys and `MAX_TEXT` never fires. A document merging more than a
//! million pairs is refused with the same "the YAML's aliases repeat too much text", from either
//! reader, with no fallback; six levels (597,861 pairs) still load as Python loads them.

mod scaling_support;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::pydatetime::PyDateTime;
use vt_api::pyyaml::construct::{MAX_TEXT, TOO_LARGE};
use vt_api::pyyaml::event::{Event, EventKind};
use vt_api::pyyaml::load::safe_load;
use vt_api::pyyaml::pure::parser::Parser;
use vt_api::pyyaml::pure::reader::Reader;
use vt_api::pyyaml::pure::scanner::Scanner;
use vt_api::pyyaml::{ErrorKind, Value, YamlError, pure};
use vt_contracts::python::float_repr;

const LOAD_TEXT: &str = include_str!("golden/pyyaml_load.json");
const LIBYAML_TEXT: &str = include_str!("golden/pyyaml_libyaml.json");

/// Each bounded test's budget: the texts of 10,000 levels and the chains of a thousand links
/// take at most a tenth of it under coverage, with the other tests running beside them.
/// libyaml's simple keys and PyYAML's pure scanner are both quadratic in the flow depth
/// (Python's pure path takes 0.6 s on 10,000 `[`); pure PyYAML's escapes are checked by their
/// growth instead (`nesting_read_by_pure_pyyaml_escapes_as_its_recursion_error`).
const BUDGET: Duration = Duration::from_secs(3);

/// Python's `str()` of a `RecursionError`.
const RECURSION: &str = "maximum recursion depth exceeded";

/// The refusal of nesting deeper than `MAX_DEPTH`.
const TOO_DEEP: &str = "the YAML is nested too deeply";

/// A document libyaml refuses and PyYAML reads: what follows is read by the pure reader.
const PURE_ONLY: &str = "%YAML 1.3\n---\n";

// ---------------------------------------------------------------- the goldens

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadGolden {
    versions: Versions,
    safe_load: BTreeMap<String, Vec<LoadCase>>,
    parse: Vec<ParseCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    libyaml: String,
    python: String,
}

/// A text and what `_safe_load` answered.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadCase {
    name: String,
    /// Left out for Task 2's cases: `pyyaml_libyaml.json`'s.
    text: Option<String>,
    /// `libyaml` or `pure`: the reader that answered.
    path: String,
    /// Left out for Task 2's cases libyaml answered: `pyyaml_libyaml.json`'s.
    value: Option<Json>,
    error: Option<Raised>,
    /// `yaml.load(text, Loader=yaml.SafeLoader)`, where it answers otherwise.
    pure: Option<Outcome>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Outcome {
    value: Option<Json>,
    error: Option<Raised>,
}

/// What Python raised.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    /// Whether it is a `YAMLError`.
    yaml_error: bool,
    /// For any other exception, its `str()`.
    problem: Option<String>,
    /// `[index, line, column]`, 0-based.
    problem_mark: Option<[u64; 3]>,
    context: Option<String>,
    context_mark: Option<[u64; 3]>,
    /// For an exception that is not a `YAMLError`, raised while constructing a node: its line.
    node_line: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseCase {
    name: String,
    text: String,
    events: Vec<RecordedEvent>,
    error: Option<Raised>,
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
    implicit: Option<Json>,
    value: Option<String>,
    flow: Option<bool>,
    /// `None` for plain, else `'`, `"`, `|` or `>`.
    style: Option<String>,
}

/// `pyyaml_libyaml.json`, read for Task 2's texts and libyaml's answers.
#[derive(Deserialize)]
struct LibyamlGolden {
    load: BTreeMap<String, Vec<LibyamlCase>>,
}

#[derive(Deserialize)]
struct LibyamlCase {
    name: String,
    text: String,
    value: Option<Json>,
    error: Option<LibyamlRaised>,
}

#[derive(Deserialize)]
struct LibyamlRaised {
    class: String,
    yaml_error: bool,
    #[serde(rename = "str")]
    shown: String,
    node_line: Option<u64>,
}

static LOAD: LazyLock<LoadGolden> =
    LazyLock::new(|| serde_json::from_str(LOAD_TEXT).expect("pyyaml_load.json reads"));

static LIBYAML: LazyLock<LibyamlGolden> =
    LazyLock::new(|| serde_json::from_str(LIBYAML_TEXT).expect("pyyaml_libyaml.json reads"));

/// A case's text and the answers expected of `safe_load` and of `pure::load`.
struct Expected {
    text: String,
    answer: Outcome,
    pure: Outcome,
}

/// The text and the answers of `section`'s case: for Task 2's (`libyaml …`), read from
/// `pyyaml_libyaml.json` where it has them.
fn expected(section: &str, case: &LoadCase) -> Expected {
    let task2 = section.strip_prefix("libyaml ").map(|name| {
        let cases = LIBYAML
            .load
            .get(name)
            .unwrap_or_else(|| panic!("pyyaml_libyaml.json has no section {name:?}"));
        cases
            .iter()
            .find(|found| found.name == case.name)
            .unwrap_or_else(|| panic!("pyyaml_libyaml.json's {name} has no case {:?}", case.name))
    });
    let text = match (&case.text, task2) {
        (Some(text), _) => text.clone(),
        (None, Some(found)) => found.text.clone(),
        (None, None) => panic!("{section} {:?} has no text", case.name),
    };
    let answer = match (&case.value, &case.error, task2) {
        (None, None, Some(found)) => {
            assert_eq!(case.path, "libyaml", "{section} {:?}", case.name);
            Outcome {
                value: found.value.clone(),
                error: found.error.as_ref().map(|error| {
                    assert!(
                        !error.yaml_error,
                        "{section} {:?}: libyaml answered with a YAMLError",
                        case.name
                    );
                    Raised {
                        class: error.class.clone(),
                        yaml_error: false,
                        problem: Some(error.shown.clone()),
                        problem_mark: None,
                        context: None,
                        context_mark: None,
                        node_line: error.node_line,
                    }
                }),
            }
        }
        (value, error, _) => Outcome {
            value: value.clone(),
            error: error.clone(),
        },
    };
    let pure = case.pure.clone().unwrap_or_else(|| answer.clone());
    Expected { text, answer, pure }
}

// ---------------------------------------------------------------- helpers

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

fn marks(mark: Option<&vt_api::pyyaml::Mark>) -> Option<[u64; 3]> {
    mark.map(|mark| [mark.index, mark.line, mark.column])
}

fn described_error(error: &YamlError) -> String {
    format!(
        "{} problem {:?} at {:?}, context {:?} at {:?}",
        kind_name(error),
        error.problem,
        marks(error.problem_mark.as_ref()),
        error.context,
        marks(error.context_mark.as_ref()),
    )
}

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

fn number<T: TryFrom<u64>>(list: &Json, index: usize) -> Option<T> {
    list.get(index)?.as_u64().and_then(|n| T::try_from(n).ok())
}

fn date_of(list: &Json) -> Option<NaiveDate> {
    let year = i32::try_from(list.get(0)?.as_i64()?).ok()?;
    NaiveDate::from_ymd_opt(year, number(list, 1)?, number(list, 2)?)
}

// ---------------------------------------------------------------- comparing

/// How `actual` differs from the tagged `expected` (`record_pyyaml.py` describes the tags).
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
    let offset = actual
        .offset
        .map(|offset| i64::from(offset.local_minus_utc()));
    let same = naive == Some(actual.naive)
        && offset == expected["offset"].as_i64()
        && Some(actual.isoformat('T').as_str()) == expected["iso"].as_str();
    (!same).then(|| {
        format!(
            "datetime {} where Python has {expected}",
            actual.isoformat('T')
        )
    })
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

/// What differs between a Rust refusal and Python's exception.
fn error_differs(error: &YamlError, raised: &Raised) -> Vec<String> {
    let mut wrong = Vec::new();
    if error.problem != raised.problem {
        wrong.push(format!(
            "problem {:?} where Python has {:?}",
            error.problem, raised.problem
        ));
    }
    if raised.yaml_error {
        if !matches!(error.kind, ErrorKind::Yaml) {
            wrong.push(format!(
                "an {} refusal where Python raised the YAMLError {}",
                kind_name(error),
                raised.class
            ));
        }
        if error.context != raised.context {
            wrong.push(format!(
                "context {:?} where Python has {:?}",
                error.context, raised.context
            ));
        }
        let (problem_mark, context_mark) = (
            marks(error.problem_mark.as_ref()),
            marks(error.context_mark.as_ref()),
        );
        if problem_mark != raised.problem_mark {
            wrong.push(format!(
                "problem mark {problem_mark:?} where Python has {:?}",
                raised.problem_mark
            ));
        }
        if context_mark != raised.context_mark {
            wrong.push(format!(
                "context mark {context_mark:?} where Python has {:?}",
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
        if !matches!(error.kind, ErrorKind::Escape) {
            wrong.push(format!(
                "a {} refusal where Python let {} escape",
                kind_name(error),
                raised.class
            ));
        }
        if raised.node_line.is_some() && error.line() != raised.node_line {
            wrong.push(format!(
                "line {:?} where the node is on line {:?}",
                error.line(),
                raised.node_line
            ));
        }
    }
    wrong
}

fn outcome_differs(outcome: Result<Value, YamlError>, expected: &Outcome) -> Option<String> {
    match (outcome, &expected.value, &expected.error) {
        (Ok(value), Some(want), None) => differs(&value, want),
        (Err(error), None, Some(raised)) => {
            let wrong = error_differs(&error, raised);
            (!wrong.is_empty())
                .then(|| format!("{} ({})", wrong.join("; "), described_error(&error)))
        }
        (Ok(value), None, Some(raised)) => Some(format!(
            "loaded {} where Python raised {}: {:?}",
            described(&value),
            raised.class,
            raised.problem
        )),
        (Err(error), Some(_), None) => Some(format!(
            "refused, {}, where Python loaded it",
            described_error(&error)
        )),
        _ => Some("the golden holds neither one value nor one error".to_owned()),
    }
}

/// Checks `read` over the sections named, against `safe_load`'s answers or `pure::load`'s.
fn check_sections(
    sections: &[&str],
    read: fn(&str) -> Result<Value, YamlError>,
    pure_answers: bool,
) {
    let mut checked = 0;
    let mut wrong = Vec::new();
    for &section in sections {
        let cases = LOAD
            .safe_load
            .get(section)
            .unwrap_or_else(|| panic!("the golden has no section {section:?}"));
        assert!(!cases.is_empty(), "{section} is empty");
        for case in cases {
            let expected = expected(section, case);
            let want = if pure_answers {
                &expected.pure
            } else {
                &expected.answer
            };
            checked += 1;
            if let Some(why) = outcome_differs(read(&expected.text), want) {
                wrong.push(format!(
                    "{section} {:?} ({}, {:?}): {why}",
                    case.name,
                    case.path,
                    short(&expected.text)
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} cases differ from Python:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn sections_starting(prefix: &str) -> Vec<&'static str> {
    let names: Vec<&'static str> = LOAD
        .safe_load
        .keys()
        .filter(|name| name.starts_with(prefix))
        .map(String::as_str)
        .collect();
    assert!(!names.is_empty(), "no section starts with {prefix:?}");
    names
}

// ---------------------------------------------------------------- `safe_load`

#[test]
fn the_goldens_are_pyyaml_6_0_3_over_libyaml_0_2_5_on_python_3_14_10() {
    assert_eq!(LOAD.versions.pyyaml, "6.0.3");
    assert_eq!(LOAD.versions.libyaml, "0.2.5");
    assert_eq!(LOAD.versions.python, "3.14.10");
    let task2 = sections_starting("libyaml ");
    assert_eq!(
        task2.len(),
        LIBYAML.load.len(),
        "every section of pyyaml_libyaml.json"
    );
}

#[test]
fn task_2_corpus_reads_as_safe_load_reads_it() {
    check_sections(&sections_starting("libyaml "), safe_load, false);
}

#[test]
fn the_scanner_corpus_reads_as_safe_load_reads_it() {
    check_sections(&sections_starting("scanner "), safe_load, false);
}

#[test]
fn a_bom_inside_values_reads_as_safe_load_reads_it() {
    check_sections(&["bom"], safe_load, false);
}

#[test]
fn yaml_and_tag_directives_read_as_safe_load_reads_them() {
    check_sections(&["directives"], safe_load, false);
}

#[test]
fn every_parser_error_reads_as_safe_load_reads_it() {
    check_sections(&["parser_errors"], safe_load, false);
}

#[test]
fn documents_libyaml_refuses_and_pyyaml_reads_and_the_other_way_round() {
    check_sections(&["both_ways"], safe_load, false);
}

#[test]
fn the_parser_s_edges_read_as_safe_load_reads_them() {
    check_sections(&["parser_edges"], safe_load, false);
}

#[test]
fn an_anchor_already_defined_comes_before_a_tag_that_is_not_utf_8() {
    check_sections(&["anchor_before_bad_tag"], safe_load, false);
}

#[test]
fn pure_load_reads_every_text_as_yaml_load_with_safe_loader() {
    let all: Vec<&str> = LOAD.safe_load.keys().map(String::as_str).collect();
    check_sections(&all, pure::load, true);
}

// ---------------------------------------------------------------- the pure parser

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
            style,
        } => format!(
            "Scalar anchor={anchor:?} tag={tag:?} implicit={implicit:?} value={value:?} style={style:?}"
        ),
        EventKind::SequenceStart {
            anchor,
            tag,
            implicit,
            flow,
        } => format!(
            "SequenceStart anchor={anchor:?} tag={tag:?} implicit={implicit:?} flow={flow:?}"
        ),
        EventKind::SequenceEnd => "SequenceEnd".to_owned(),
        EventKind::MappingStart {
            anchor,
            tag,
            implicit,
            flow,
        } => format!(
            "MappingStart anchor={anchor:?} tag={tag:?} implicit={implicit:?} flow={flow:?}"
        ),
        EventKind::MappingEnd => "MappingEnd".to_owned(),
    };
    let start = [event.start.index, event.start.line, event.start.column];
    let end = [event.end.index, event.end.line, event.end.column];
    format!("{what} {start:?}-{end:?}")
}

/// PyYAML's style as `ScalarStyle`'s `Debug`.
fn style_name(style: Option<&str>) -> &'static str {
    match style {
        None => "Plain",
        Some("'") => "SingleQuoted",
        Some("\"") => "DoubleQuoted",
        Some("|") => "Literal",
        Some(">") => "Folded",
        Some(other) => panic!("a style PyYAML does not have: {other:?}"),
    }
}

fn recorded_line(event: &RecordedEvent) -> String {
    let scalar_implicit = event
        .implicit
        .as_ref()
        .and_then(|implicit| Some((implicit.get(0)?.as_bool()?, implicit.get(1)?.as_bool()?)));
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
            "Scalar anchor={:?} tag={:?} implicit={:?} value={:?} style={}",
            event.anchor,
            event.tag,
            scalar_implicit.unwrap_or_default(),
            event.value.clone().unwrap_or_default(),
            style_name(event.style.as_deref())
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

/// The events of `text`, as the parser yields them, until its first error.
fn parsed_lazily(text: &str) -> (Vec<String>, Option<YamlError>) {
    let reader = match Reader::new(text) {
        Ok(reader) => reader,
        Err(error) => return (Vec::new(), Some(error)),
    };
    let mut events = Vec::new();
    for event in Parser::new(Scanner::new(reader)) {
        match event {
            Ok(event) => events.push(event_line(&event)),
            Err(error) => return (events, Some(error)),
        }
    }
    (events, None)
}

#[test]
fn pure_parse_yields_the_events_of_yaml_parse() {
    let cases = &LOAD.parse;
    assert!(cases.len() > 150, "the golden holds {} cases", cases.len());
    let mut wrong = Vec::new();
    for case in cases {
        let expected: Vec<String> = case.events.iter().map(recorded_line).collect();
        let why = match (pure::parse(&case.text), &case.error) {
            (Ok(events), None) => {
                let found: Vec<String> = events.iter().map(event_line).collect();
                (found != expected)
                    .then(|| format!("events\n{found:#?}\nwhere Python's are\n{expected:#?}"))
            }
            (Err(error), Some(raised)) => {
                let wrong = error_differs(&error, raised);
                (!wrong.is_empty()).then(|| wrong.join("; "))
            }
            (Ok(_), Some(raised)) => Some(format!(
                "parsed where Python raised {}: {:?}",
                raised.class, raised.problem
            )),
            (Err(error), None) => Some(format!(
                "refused, {}, where Python parsed it",
                described_error(&error)
            )),
        };
        if let Some(why) = why {
            wrong.push(format!("{:?} ({:?}): {why}", case.name, short(&case.text)));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_parser_yields_each_event_before_its_error() {
    let mut wrong = Vec::new();
    for case in &LOAD.parse {
        let expected: Vec<String> = case.events.iter().map(recorded_line).collect();
        let (found, error) = parsed_lazily(&case.text);
        if found != expected {
            wrong.push(format!(
                "{:?}: events\n{found:#?}\nwhere Python yielded\n{expected:#?}",
                case.name
            ));
        }
        match (error, &case.error) {
            (None, None) => {}
            (Some(error), Some(raised)) => {
                let differ = error_differs(&error, raised);
                if !differ.is_empty() {
                    wrong.push(format!("{:?}: {}", case.name, differ.join("; ")));
                }
            }
            (Some(error), None) => wrong.push(format!(
                "{:?}: refused, {}, where Python parsed it",
                case.name,
                described_error(&error)
            )),
            (None, Some(raised)) => wrong.push(format!(
                "{:?}: no error where Python raised {}: {:?}",
                case.name, raised.class, raised.problem
            )),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---------------------------------------------------------------- recursion and depth

fn timed(name: &str, text: &str) -> Result<Value, YamlError> {
    let started = Instant::now();
    let outcome = safe_load(text);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "{name}: took {elapsed:?}");
    outcome
}

fn loads(name: &str, text: &str) -> Value {
    match timed(name, text) {
        Ok(value) => value,
        Err(error) => panic!("{name}: refused, {}", described_error(&error)),
    }
}

fn escapes_as_recursion_error(name: &str, text: &str) {
    escaped_as_recursion_error(name, timed(name, text));
}

fn escaped_as_recursion_error(name: &str, outcome: Result<Value, YamlError>) {
    match outcome {
        Ok(value) => {
            // Dropping a value this deep is not what is tested here.
            std::mem::forget(value);
            panic!("{name}: loaded where Python raised RecursionError");
        }
        Err(error) => {
            assert!(
                matches!(error.kind, ErrorKind::Escape),
                "{name}: {} where Python let RecursionError escape",
                described_error(&error)
            );
            assert_eq!(error.problem.as_deref(), Some(RECURSION), "{name}");
        }
    }
}

/// Nested `levels` deep: flow sequences, flow mappings, block sequences.
fn nested(levels: usize) -> [(&'static str, String); 3] {
    [
        (
            "flow sequences",
            format!("{}{}", "[".repeat(levels), "]".repeat(levels)),
        ),
        (
            "flow mappings",
            format!("{}{}", "{a: ".repeat(levels), "}".repeat(levels)),
        ),
        ("block sequences", format!("{}x", "- ".repeat(levels))),
    ]
}

/// The collections nested at the first item of each.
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
fn nesting_read_by_pure_pyyaml_escapes_as_its_recursion_error() {
    for (name, text) in nested(480) {
        let value = match safe_load(&format!("{PURE_ONLY}{text}")) {
            Ok(value) => value,
            Err(error) => panic!("480 {name}: refused, {}", described_error(&error)),
        };
        assert_eq!(depth(&value), 480, "480 {name}");
    }
    for (name, text) in nested(500) {
        escaped_as_recursion_error(
            &format!("500 {name}"),
            safe_load(&format!("{PURE_ONLY}{text}")),
        );
    }
    // The composer escapes at the recursion limit, whatever lies deeper: 10,000 levels take at
    // most a few times as long as 1000 (reading them all again for each level, a hundred times).
    for shape in 0..3 {
        scaling_support::assert_grows_at_most(
            &format!("pure PyYAML's escape from {}", nested(1)[shape].0),
            (1000, 10_000),
            scaling_support::LINEAR_TEN_TIMES,
            |levels| {
                let (name, text) = &nested(levels)[shape];
                let text = format!("{PURE_ONLY}{text}");
                let (took, outcome) = scaling_support::timed(|| safe_load(&text));
                escaped_as_recursion_error(&format!("{levels} {name}"), outcome);
                took
            },
        );
    }
}

/// A list of `links` mappings, each merging the one before, then a mapping merging the last.
fn merge_chain(links: usize) -> String {
    let mut text = String::from("- - &k1 {x: 1}\n");
    for link in 2..=links {
        let _ = writeln!(text, "  - &k{link} {{<<: *k{}}}", link - 1);
    }
    let _ = writeln!(text, "- {{<<: *k{links}}}");
    text
}

/// `links` mappings, each holding the one before under `=`, then `!!str` of the last.
fn value_chain(links: usize) -> String {
    let mut text = String::from("- &v1 {=: x}\n");
    for link in 2..=links {
        let _ = writeln!(text, "- &v{link} {{=: *v{}}}", link - 1);
    }
    let _ = writeln!(text, "- !!str {{=: *v{links}}}");
    text
}

#[test]
fn chains_read_by_pure_pyyaml_take_one_frame_more_than_through_libyaml() {
    let merges = loads("983 merges through libyaml", &merge_chain(983));
    assert!(matches!(merges, Value::Seq(_)), "983 merges");
    escapes_as_recursion_error("984 merges through libyaml", &merge_chain(984));
    let merges = loads(
        "982 merges through pure PyYAML",
        &format!("{PURE_ONLY}{}", merge_chain(982)),
    );
    assert!(matches!(merges, Value::Seq(_)), "982 merges");
    escapes_as_recursion_error(
        "983 merges through pure PyYAML",
        &format!("{PURE_ONLY}{}", merge_chain(983)),
    );

    let values = loads("979 value keys through libyaml", &value_chain(979));
    assert!(matches!(values, Value::Seq(_)), "979 value keys");
    escapes_as_recursion_error("980 value keys through libyaml", &value_chain(980));
    let values = loads(
        "978 value keys through pure PyYAML",
        &format!("{PURE_ONLY}{}", value_chain(978)),
    );
    let Value::Seq(items) = &values else {
        panic!("978 value keys do not load as a list");
    };
    assert_eq!(
        items.last().map(Value::py_str).as_deref(),
        Some("x"),
        "the last item is !!str of the chain"
    );
    escapes_as_recursion_error(
        "979 value keys through pure PyYAML",
        &format!("{PURE_ONLY}{}", value_chain(979)),
    );
}

#[test]
fn nesting_past_max_depth_is_refused_without_reading_it_again() {
    for levels in [1001, 10_000] {
        for (name, text) in nested(levels) {
            match timed(&format!("{levels} {name}"), &text) {
                Ok(value) => {
                    std::mem::forget(value);
                    panic!("{levels} {name}: loaded");
                }
                Err(error) => {
                    assert!(
                        matches!(error.kind, ErrorKind::Yaml),
                        "{levels} {name}: {}",
                        described_error(&error)
                    );
                    assert_eq!(
                        error.problem.as_deref(),
                        Some(TOO_DEEP),
                        "{levels} {name}: {}",
                        described_error(&error)
                    );
                }
            }
        }
    }
    // 1000 levels libyaml reads stay a value.
    let value = loads(
        "1000 levels",
        &format!("{}{}", "[".repeat(1000), "]".repeat(1000)),
    );
    assert_eq!(depth(&value), 1000);
}

// ---------------------------------------------------------------- aliases of a long text (ruling)

const MIB: usize = 1024 * 1024;

/// How much longer a text ten times as long may take to read (or refuse): ten times when it is
/// read once, a hundred when it is read again for each part. Each text is timed at a tenth of a
/// mebibyte and at a mebibyte, its aliases as many times more at the smaller length, so that
/// both lengths copy the same text (past `MAX_TEXT`, or to it).
const TEN_TIMES_THE_TEXT: f64 = scaling_support::LINEAR_TEN_TIMES;
const LENGTHS: (usize, usize) = (MIB / 10, MIB);

/// `s: &s <length letters>` and a list of `aliases` aliases of it: the keys `s` and `x` and
/// `1 + aliases` copies of the text.
fn aliased(length: usize, aliases: usize) -> String {
    format!(
        "s: &s {}\nx: [{}]\n",
        "a".repeat(length),
        vec!["*s"; aliases].join(", ")
    )
}

/// `text_of(length)` at both [`LENGTHS`] is refused as [`TOO_LARGE`], a `YAMLError` at the root
/// node's `[index, line, column]`, in time that grows at most linearly with the length.
fn refused_as_too_large(name: &str, text_of: impl Fn(usize) -> String, root: [u64; 3]) {
    scaling_support::assert_grows_at_most(name, LENGTHS, TEN_TIMES_THE_TEXT, |length| {
        let text = text_of(length);
        let (took, outcome) = scaling_support::timed(|| safe_load(&text));
        match outcome {
            Ok(value) => panic!("{name} at {length}: read, {}", described(&value)),
            Err(error) => assert!(
                error.kind == ErrorKind::Yaml
                    && error.problem.as_deref() == Some(TOO_LARGE)
                    && marks(error.problem_mark.as_ref()) == Some(root)
                    && error.context.is_none()
                    && error.context_mark.is_none(),
                "{name} at {length}: {}, not {TOO_LARGE:?} at {root:?}",
                described_error(&error)
            ),
        }
        took
    });
}

#[test]
fn max_text_is_16_mib_and_its_refusal_says_why() {
    assert_eq!(MAX_TEXT, 16 * MIB);
    assert_eq!(TOO_LARGE, "the YAML's aliases repeat too much text");
}

#[test]
fn a_text_repeated_by_aliases_past_max_text_is_refused() {
    // 31 MiB of copies: refused at the 15th alias of a mebibyte.
    refused_as_too_large(
        "30 aliases of 1 MiB",
        |length| aliased(length, 30 * MIB / length),
        [0, 0, 0],
    );
    // Through pure PyYAML (libyaml refuses `%YAML 1.3`): its root starts after `---`.
    refused_as_too_large(
        "30 aliases of 1 MiB through pure PyYAML",
        |length| format!("{PURE_ONLY}{}", aliased(length, 30 * MIB / length)),
        [14, 2, 0],
    );
    // A document that is a list, the aliases in mappings.
    refused_as_too_large(
        "aliases as mapping values",
        |length| {
            format!(
                "- &s {}\n- {}\n",
                "b".repeat(length),
                vec!["{k: *s}"; 20 * MIB / length].join("\n- ")
            )
        },
        [0, 0, 0],
    );
    // Binary data: 768 KiB of bytes (`aaa` is `YWFh`), 30 times.
    refused_as_too_large(
        "30 aliases of 768 KiB of binary data",
        |length| {
            format!(
                "b: &b !!binary {}\nx: [{}]\n",
                "YWFh".repeat(length / 4),
                vec!["*b"; 30 * MIB / length].join(", ")
            )
        },
        [0, 0, 0],
    );
}

#[test]
fn max_text_itself_is_read_and_one_byte_more_refused() {
    // `s`, `x`, `p` and 15 copies of a mebibyte: 16 MiB less the pad's 3 bytes short. A tenth
    // of it reads in about a tenth of the time.
    scaling_support::assert_grows_at_most(
        "exactly MAX_TEXT",
        LENGTHS,
        TEN_TIMES_THE_TEXT,
        |length| {
            let exactly = format!("{}p: {}\n", aliased(length, 14), "c".repeat(length - 3));
            let (took, outcome) = scaling_support::timed(|| safe_load(&exactly));
            let value = match outcome {
                Ok(value) => value,
                Err(error) => panic!("exactly MAX_TEXT: {}", described_error(&error)),
            };
            let Value::Map(entries) = &value else {
                panic!("exactly MAX_TEXT: {}", described(&value));
            };
            let lengths: Vec<String> = entries
                .iter()
                .map(|(key, item)| match item {
                    Value::Str(text) => format!("{}: {}", key.py_str(), text.len()),
                    Value::Seq(items) => format!("{}: {} items", key.py_str(), items.len()),
                    other => format!("{}: {}", key.py_str(), described(other)),
                })
                .collect();
            assert_eq!(
                lengths,
                [
                    format!("s: {length}"),
                    "x: 14 items".to_owned(),
                    format!("p: {}", length - 3)
                ]
            );
            took
        },
    );
    let one_more = format!("{}p: {}\n", aliased(MIB, 14), "c".repeat(MIB - 2));
    match safe_load(&one_more) {
        Ok(value) => panic!("MAX_TEXT and a byte: read, {}", described(&value)),
        Err(error) => assert!(
            error.kind == ErrorKind::Yaml
                && error.problem.as_deref() == Some(TOO_LARGE)
                && marks(error.problem_mark.as_ref()) == Some([0, 0, 0])
                && error.context.is_none()
                && error.context_mark.is_none(),
            "MAX_TEXT and a byte: {}, not {TOO_LARGE:?} at [0, 0, 0]",
            described_error(&error)
        ),
    }
}

#[test]
fn aliases_of_a_collection_share_its_text_and_are_read() {
    // Python reads it, and the list's mebibyte counts once: 30,000 aliases of a list of a tenth
    // of a mebibyte and of a mebibyte take time that grows with the list's text, not with its
    // copies.
    scaling_support::assert_grows_at_most(
        "30,000 aliases of a list",
        LENGTHS,
        TEN_TIMES_THE_TEXT,
        |length| {
            let text = format!(
                "l: &l [{}]\nx: [{}]\n",
                "a".repeat(length),
                vec!["*l"; 30_000].join(", ")
            );
            let (took, outcome) = scaling_support::timed(|| safe_load(&text));
            let value = match outcome {
                Ok(value) => value,
                Err(error) => panic!("30,000 aliases of a list: {}", described_error(&error)),
            };
            let Value::Map(entries) = &value else {
                panic!("30,000 aliases of a list: {}", described(&value));
            };
            let Some((_, Value::Seq(items))) = entries.get(1) else {
                panic!("30,000 aliases of a list: no x");
            };
            assert_eq!(items.len(), 30_000);
            assert!(
                items
                    .iter()
                    .all(|item| matches!(item, Value::Seq(inner) if inner.len() == 1)),
                "every alias is the list"
            );
            took
        },
    );
}

// ---------------------------------------------------------------- merges fanned out (ruling)

/// A fan-out of merges, `level` mappings in all: `a0` holds nine keys, and each mapping after it
/// merges nine aliases of the one before. Flattening copies the pairs it merges, so the last
/// mapping merges 9^`level` pairs, and the document 9² + … + 9^`level` in all; yet each mapping
/// built holds the same nine keys, and the text is 552 bytes at level 9.
fn merge_fan_out(level: usize) -> String {
    let keys: Vec<String> = (0..9).map(|key| format!("k{key}: {key}")).collect();
    let mut text = format!("a0: &a0 {{{}}}\n", keys.join(", "));
    for at in 1..level {
        let aliases = vec![format!("*a{}", at - 1); 9].join(", ");
        let _ = writeln!(text, "a{at}: &a{at} {{<<: [{aliases}]}}");
    }
    text
}

/// Python's `str()` of [`merge_fan_out`]'s value: `level` mappings of the same nine keys.
fn fanned_out(level: usize) -> String {
    let keys: Vec<String> = (0..9).map(|key| format!("'k{key}': {key}")).collect();
    let mappings: Vec<String> = (0..level)
        .map(|at| format!("'a{at}': {{{}}}", keys.join(", ")))
        .collect();
    format!("{{{}}}", mappings.join(", "))
}

#[test]
fn a_fan_out_of_merges_within_the_limit_loads_as_python() {
    // Level 6: 597,861 pairs merged in all, 531,441 of them by `a5`. Python 3.14's
    // `_safe_load` reads it in 0.4 s, as six mappings of the same nine keys; so does each
    // reader here.
    for (reader, prefix) in [("libyaml", ""), ("pure PyYAML", PURE_ONLY)] {
        match safe_load(&format!("{prefix}{}", merge_fan_out(6))) {
            Ok(value) => assert_eq!(value.py_str(), fanned_out(6), "through {reader}"),
            Err(error) => panic!("level 6 through {reader}: {}", described_error(&error)),
        }
    }
}

#[test]
fn a_fan_out_of_merges_past_the_limit_is_refused_as_too_large() {
    // Ruling: Python reads level 7 (5.4 million pairs merged) in 3.7 s and 94 MB, and takes 9
    // times as long for each level more; here a merged pair costs more, level 7 took 1.4 GB and
    // level 8 needs 13 GB. Session notes are read at every conversation start, so one such note
    // would end the api each time. A document merging more than a million pairs is refused with
    // `TOO_LARGE`, as a text repeated past `MAX_TEXT` is, from either reader and with no
    // fallback: level 9 (436 million pairs) in about the time of level 7, where merging them
    // all takes 81 times as long.
    for (reader, prefix) in [("libyaml", ""), ("pure PyYAML", PURE_ONLY)] {
        scaling_support::assert_grows_at_most(
            &format!("a fan-out of merges through {reader}"),
            (7, 9),
            scaling_support::BOUNDED,
            |level| {
                let text = format!("{prefix}{}", merge_fan_out(level));
                let (took, outcome) = scaling_support::timed(|| safe_load(&text));
                match outcome {
                    Ok(value) => {
                        panic!(
                            "level {level} through {reader}: read, {}",
                            described(&value)
                        )
                    }
                    Err(error) => assert!(
                        error.kind == ErrorKind::Yaml
                            && error.problem.as_deref() == Some(TOO_LARGE),
                        "level {level} through {reader}: {}, not {TOO_LARGE:?}",
                        described_error(&error)
                    ),
                }
                took
            },
        );
    }
}
