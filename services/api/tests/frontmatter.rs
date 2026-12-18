//! The learning folder's YAML front matter, as `vt_api.domain.notebook.frontmatter` reads and
//! writes it in the Python api: `---\n<yaml>---\n<body>`, the body kept byte for byte
//! (`vt_api::domain::notebook::frontmatter`). It also checks `vt_api::pystr::splitlines`, through
//! which the fences and `set_keys`'s cuts are found.
//!
//! The first tests translate `6f457fd:services/api/tests/unit/test_notebook_frontmatter.py`'s
//! examples. The rest compare with `tests/golden/frontmatter.json`, recorded by
//! `tests/golden/record_frontmatter.py`:
//! - `examples`: the Python tests' inputs and more by hand, through `split_front_matter`,
//!   `join_front_matter` and `set_keys`, compared byte for byte;
//! - `line_breaks`: notes and values holding each of Python's line breaks (`\x0b`, `\x0c`,
//!   `\x1c`-`\x1e`, NEL, LS, PS, CR, CRLF) and look-alikes: fences found as `_parts` finds them,
//!   and `set_keys` cut where `_blocks` cuts (`fences_and_cuts_around_every_python_line_break`);
//! - `escapes`: YAML that makes Python raise an exception that is not a `YAMLError`;
//! - `properties`: the hypothesis tests as 600 seeded cases each, with Python's texts as SHA-256
//!   digests (the golden must stay under 1 MB), and the Python tests' own assertions checked here.
//!
//! An error compares as the Python api's callers met it:
//! - a `FrontMatterError` is a [`FrontMatterError`] with its message and line (the YAML error's
//!   line + 2), and `escaped: false`;
//! - any other exception (`ValueError`, `KeyError`, `IndexError`, `AttributeError` from a
//!   constructor, `chr()` in the pure scanner) left `split_front_matter` and `set_keys` as itself,
//!   past every caller that catches only `FrontMatterError`: here it is a [`FrontMatterError`]
//!   whose message is the exception's `str()`, with no line and `escaped: true` (ruling).
//!
//! Its `Display` is `Line {line}: {message}`, or the message alone.
//!
//! The rulings pinned here, not Python's behaviour:
//! - Writing a value `safe_dump` refuses (a value holding itself, a tree past 100,000 nodes) is a
//!   [`FrontMatterError`] "The front matter cannot be written: {the emit error}", with no line and
//!   `escaped: false`. Python recursed on the first and hung on an alias bomb; here `set_keys` on
//!   a note whose uncuttable front matter holds one answers within a second. Binary data, sets
//!   and ordered maps are written back as Python wrote them (the `examples` golden), a set in
//!   file order.
//! - A front matter nested deeper than 1000 levels is refused with "the YAML is nested too
//!   deeply", which Python read.
//! - Rewriting a front matter whose text would run to gigabytes under the node limit (one long
//!   string under aliases) is too large, within a second (the audit's finding).
//! - A front matter whose merges fan out (nine aliases of nine aliases… of a mapping, merged
//!   nine levels deep) is refused with "the YAML's aliases repeat too much text", not expanded
//!   until memory runs out (the fix pass's finding).
//! - A front matter of 40,000 keys splits and joins in linear time, as Python's did (the audit's
//!   finding: keys printing the same were found by a scan of all the keys before). The time is
//!   checked by its growth from 4,000 keys to 40,000, not against a budget, which coverage and
//!   slow runners broke.
//! - A lone surrogate never reaches the corpus: a Python `str` may hold one, a Rust `String`
//!   cannot.

mod scaling_support;

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::{FixedOffset, NaiveDate};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value as Json;
use sha2::{Digest as _, Sha256};
use vt_api::domain::notebook::frontmatter::{
    FENCE, FrontMatterError, Meta, join_front_matter, set_keys, split_front_matter,
};
use vt_api::pydatetime::PyDateTime;
use vt_api::pystr::splitlines;
use vt_api::pyyaml::Value;
use vt_api::pyyaml::emit::{DEFAULT_WIDTH, EmitError, safe_dump};
use vt_contracts::python::float_repr;

const GOLDEN_TEXT: &str = include_str!("golden/frontmatter.json");

/// The bounded-time tests' budget.
const BUDGET: Duration = Duration::from_secs(1);

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 30;

/// What `join_front_matter` and `set_keys` put before an emit error.
const CANNOT_WRITE: &str = "The front matter cannot be written: ";

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    learner_keys: Vec<String>,
    learner_values: Vec<String>,
    splitlines: Vec<SplitlinesCase>,
    examples: Sections,
    line_breaks: Sections,
    escapes: Vec<EscapeCase>,
    properties: Properties,
    // `tests/pyyaml_dump.rs` reads these.
    #[serde(rename = "widths")]
    _widths: IgnoredAny,
    #[serde(rename = "narrow")]
    _narrow: IgnoredAny,
    #[serde(rename = "dump")]
    _dump: IgnoredAny,
    #[serde(rename = "other_widths")]
    _other_widths: IgnoredAny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    python: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitlinesCase {
    text: String,
    /// `text.splitlines(keepends=True)`.
    keepends: Vec<String>,
    /// `text.splitlines()`.
    lines: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sections {
    split: Vec<SplitCase>,
    join: Vec<JoinCase>,
    set_keys: Vec<SetKeysCase>,
}

/// A note, and what `split_front_matter` answered: `meta` and `body`, or `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitCase {
    name: String,
    text: String,
    meta: Option<Vec<(String, Json)>>,
    body: Option<String>,
    error: Option<Raised>,
}

/// What `split_front_matter` answered: `meta` and `body`, or `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    meta: Option<Vec<(String, Json)>>,
    body: Option<String>,
    error: Option<Raised>,
}

/// `join_front_matter(meta, body)`, and in `line_breaks` the `split_front_matter` of it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinCase {
    name: String,
    meta: Vec<(String, Json)>,
    body: String,
    text: String,
    split: Option<Answer>,
}

/// `set_keys(text, updates)`: the `result`, or the `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetKeysCase {
    name: String,
    text: String,
    updates: Vec<(String, Json)>,
    result: Option<String>,
    error: Option<Raised>,
}

/// A note whose YAML Python let an exception escape: through `split_front_matter`, or through
/// `set_keys` when there are `updates`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EscapeCase {
    name: String,
    text: String,
    updates: Option<Vec<(String, Json)>>,
    error: Raised,
}

/// What Python raised: a `FrontMatterError` (`message`, `line`), or another exception (`str`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    message: Option<String>,
    line: Option<u64>,
    #[serde(rename = "str")]
    shown: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Properties {
    join_split: Vec<JoinSplitCase>,
    set_keys_code: Vec<CodeCase>,
    set_keys_learner: Vec<LearnerCase>,
}

/// `join_front_matter(meta, body)` as a digest, and its split when it is not `(meta, body)`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinSplitCase {
    meta: Vec<(String, Json)>,
    body: String,
    sha256: String,
    split: Option<Answer>,
}

/// `set_keys(join_front_matter(meta, body), updates)` as a digest, and its split when it is not
/// `({**meta, **updates}, body)`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeCase {
    meta: Vec<(String, Json)>,
    body: String,
    updates: Vec<(String, Json)>,
    sha256: String,
    split: Option<Answer>,
}

/// The learner's lines (`[key, value, comment]`: indices into the golden's `learner_keys` and
/// `learner_values`, and whether `# mine` follows), the updates, and the digest of `set_keys`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LearnerCase {
    lines: Vec<(usize, usize, bool)>,
    updates: Vec<(String, Json)>,
    sha256: String,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- values

/// The value a golden JSON value stands for: `null`, a bool, a string and a list are themselves;
/// the rest are tagged (`record_frontmatter.py` describes the tags).
fn value_of(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::String(text) => Value::Str(text.clone()),
        Json::Array(items) => Value::Seq(Arc::new(items.iter().map(value_of).collect())),
        Json::Object(object) => {
            let Some((tag, inner)) = object.iter().next().filter(|_| object.len() == 1) else {
                panic!("the golden holds an untagged object: {json}");
            };
            match tag.as_str() {
                "int" => Value::Int(text_in(inner).to_owned()),
                "float" => Value::Float(
                    text_in(inner)
                        .parse()
                        .unwrap_or_else(|_| panic!("the golden's float {inner} parses")),
                ),
                "date" => Value::Date(date_of(inner)),
                "datetime" => Value::DateTime(datetime_of(inner)),
                "map" => Value::Map(Arc::new(
                    entries_in(inner)
                        .iter()
                        .map(|entry| (value_of(&entry[0]), value_of(&entry[1])))
                        .collect(),
                )),
                _ => panic!("the golden holds a value this file does not build: {json}"),
            }
        }
        Json::Number(_) => panic!("the golden holds an untagged number: {json}"),
    }
}

fn text_in(json: &Json) -> &str {
    json.as_str()
        .unwrap_or_else(|| panic!("the golden holds no text: {json}"))
}

fn entries_in(json: &Json) -> &[Json] {
    json.as_array()
        .unwrap_or_else(|| panic!("the golden holds no list: {json}"))
}

/// The `index`th number of a JSON list.
fn number<T: TryFrom<i64>>(list: &Json, index: usize) -> T {
    list.get(index)
        .and_then(Json::as_i64)
        .and_then(|n| T::try_from(n).ok())
        .unwrap_or_else(|| panic!("the golden's {list} has no number at {index}"))
}

fn date_of(list: &Json) -> NaiveDate {
    NaiveDate::from_ymd_opt(number(list, 0), number(list, 1), number(list, 2))
        .unwrap_or_else(|| panic!("the golden's date {list} is a date"))
}

fn datetime_of(json: &Json) -> PyDateTime {
    let fields = &json["naive"];
    let naive = date_of(fields)
        .and_hms_micro_opt(
            number(fields, 3),
            number(fields, 4),
            number(fields, 5),
            number(fields, 6),
        )
        .unwrap_or_else(|| panic!("the golden's datetime {fields} is a time"));
    let offset = json["offset"].as_i64().map(|seconds| {
        i32::try_from(seconds)
            .ok()
            .and_then(FixedOffset::east_opt)
            .unwrap_or_else(|| panic!("the golden's offset {seconds} is an offset"))
    });
    PyDateTime { naive, offset }
}

fn meta_of(pairs: &[(String, Json)]) -> Vec<(String, Value)> {
    pairs
        .iter()
        .map(|(key, value)| (key.clone(), value_of(value)))
        .collect()
}

/// `{**meta, **updates}`: a key already there keeps its place and takes the new value; new keys
/// follow, in their order.
fn merged<T: Clone>(meta: &[(String, T)], updates: &[(String, T)]) -> Vec<(String, T)> {
    let mut merged = meta.to_vec();
    for (key, value) in updates {
        match merged.iter_mut().find(|(known, _)| known == key) {
            Some(slot) => slot.1 = value.clone(),
            None => merged.push((key.clone(), value.clone())),
        }
    }
    merged
}

// ---------------------------------------------------------------- comparing values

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

fn hex(bytes: &[u8]) -> String {
    let mut shown = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(shown, "{byte:02x}");
    }
    shown
}

/// How `actual` differs from the golden's `expected`, if it does: the variant, the digits of an
/// int, the `repr()` of a float, the text of a string, the bytes, the date, the naive time and
/// offset of a datetime, the items of a list or of `!!omap`/`!!pairs`, the entries of a mapping in
/// order, and the items of a set in any order.
fn differs(actual: &Value, expected: &Json) -> Option<String> {
    let same = match (expected, actual) {
        (Json::Null, Value::Null) => true,
        (Json::Bool(flag), Value::Bool(ours)) => flag == ours,
        (Json::String(text), Value::Str(ours)) => text == ours,
        (Json::Array(items), Value::Seq(ours)) => return items_differ(ours, items),
        (Json::Object(object), _) if object.len() == 1 => {
            let Some((tag, inner)) = object.iter().next() else {
                return Some(format!("the golden holds an empty object: {expected}"));
            };
            return tagged_differs(actual, tag, inner);
        }
        _ => false,
    };
    (!same).then(|| {
        format!(
            "{} {} where Python has {expected}",
            variant(actual),
            actual.repr()
        )
    })
}

fn tagged_differs(actual: &Value, tag: &str, inner: &Json) -> Option<String> {
    let same = match (tag, actual) {
        ("int", Value::Int(digits)) => inner.as_str() == Some(digits.as_str()),
        ("float", Value::Float(float)) => inner.as_str() == Some(float_repr(*float).as_str()),
        ("binary", Value::Binary(bytes)) => inner.as_str() == Some(hex(bytes).as_str()),
        ("date", Value::Date(date)) => date_of(inner) == *date,
        ("datetime", Value::DateTime(datetime)) => datetime_of(inner) == *datetime,
        ("map", Value::Map(entries)) | ("pairs", Value::Pairs(entries)) => {
            return entries_differ(entries, entries_in(inner));
        }
        ("set", Value::Set(items)) => return set_differs(items, entries_in(inner)),
        _ => false,
    };
    (!same).then(|| {
        format!(
            "{} {} where Python has {{{tag:?}: {inner}}}",
            variant(actual),
            actual.repr()
        )
    })
}

fn items_differ(items: &[Value], expected: &[Json]) -> Option<String> {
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

fn entries_differ(entries: &[(Value, Value)], expected: &[Json]) -> Option<String> {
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

/// A set's items in any order: Python's order is its hashes'.
fn set_differs(items: &[Value], expected: &[Json]) -> Option<String> {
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

/// How a split's mapping differs from Python's: its keys in order, then each value.
fn meta_differs(actual: &[(String, Value)], expected: &[(String, Json)]) -> Option<String> {
    let keys: Vec<&str> = actual.iter().map(|(key, _)| key.as_str()).collect();
    let theirs: Vec<&str> = expected.iter().map(|(key, _)| key.as_str()).collect();
    if keys != theirs {
        return Some(format!("keys {keys:?} where Python has {theirs:?}"));
    }
    actual
        .iter()
        .zip(expected)
        .find_map(|((key, value), (_, want))| {
            differs(value, want).map(|why| format!("{key:?}: {why}"))
        })
}

// ---------------------------------------------------------------- comparing outcomes

/// The start of a text, for the messages.
fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(100).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

fn described(error: &FrontMatterError) -> String {
    format!(
        "FrontMatterError {{ message: {:?}, line: {:?}, escaped: {} }}",
        error.message, error.line, error.escaped
    )
}

/// What differs between Rust's error and what Python raised, `Display` included.
fn error_differs(error: &FrontMatterError, raised: &Raised) -> Option<String> {
    let expected = if raised.class == "FrontMatterError" {
        FrontMatterError {
            message: raised.message.clone().unwrap_or_default(),
            line: raised.line,
            escaped: false,
        }
    } else {
        FrontMatterError {
            message: raised.shown.clone().unwrap_or_default(),
            line: None,
            escaped: true,
        }
    };
    if *error != expected {
        return Some(format!(
            "{} where Python raised {} ({})",
            described(error),
            raised.class,
            described(&expected)
        ));
    }
    let shown = error.to_string();
    let wanted = match error.line {
        Some(line) => format!("Line {line}: {}", error.message),
        None => error.message.clone(),
    };
    (shown != wanted).then(|| format!("displays {shown:?}, not {wanted:?}"))
}

/// What differs between `split_front_matter`'s outcome and Python's answer.
fn answer_differs(
    outcome: &Result<(Meta, &str), FrontMatterError>,
    meta: Option<&[(String, Json)]>,
    body: Option<&str>,
    error: Option<&Raised>,
) -> Option<String> {
    match (outcome, meta, body, error) {
        (Ok((ours, our_body)), Some(meta), Some(body), None) => {
            meta_differs(ours, meta).or_else(|| {
                (*our_body != body)
                    .then(|| format!("the body {our_body:?} where Python's is {body:?}"))
            })
        }
        (Err(ours), None, None, Some(raised)) => error_differs(ours, raised),
        (Ok((ours, _)), None, None, Some(raised)) => Some(format!(
            "split into {} keys where Python raised {} {:?}",
            ours.len(),
            raised.class,
            raised.message.as_ref().or(raised.shown.as_ref())
        )),
        (Err(ours), Some(_), Some(_), None) => {
            Some(format!("{} where Python split it", described(ours)))
        }
        _ => Some("the golden holds neither an answer nor an error".to_owned()),
    }
}

fn split_differs(text: &str, answer: &Answer) -> Option<String> {
    answer_differs(
        &split_front_matter(text),
        answer.meta.as_deref(),
        answer.body.as_deref(),
        answer.error.as_ref(),
    )
}

fn text_differs(
    what: &str,
    ours: &Result<String, FrontMatterError>,
    theirs: &str,
) -> Option<String> {
    match ours {
        Ok(text) if text == theirs => None,
        Ok(text) => Some(format!(
            "{what} wrote\n    {text:?}\n  where Python wrote\n    {theirs:?}"
        )),
        Err(error) => Some(format!(
            "{what} refused, {}, where Python wrote\n    {theirs:?}",
            described(error)
        )),
    }
}

fn sha256(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// Every failure, listed, with the count: the test fails when there is one.
fn report(wrong: Vec<String>, total: usize, what: &str) {
    assert!(total > 0, "the golden holds no {what}");
    let count = wrong.len();
    let mut shown = wrong;
    let more = count.saturating_sub(SHOWN);
    shown.truncate(SHOWN);
    if more > 0 {
        shown.push(format!("… and {more} more"));
    }
    assert!(
        count == 0,
        "{count} of {total} {what} differ from Python's:\n{}",
        shown.join("\n")
    );
}

fn check_splits(cases: &[SplitCase], wrong: &mut Vec<String>) {
    for case in cases {
        let outcome = split_front_matter(&case.text);
        if let Some(why) = answer_differs(
            &outcome,
            case.meta.as_deref(),
            case.body.as_deref(),
            case.error.as_ref(),
        ) {
            wrong.push(format!(
                "split {:?} ({:?}): {why}",
                case.name,
                short(&case.text)
            ));
        }
    }
}

fn check_joins(cases: &[JoinCase], wrong: &mut Vec<String>) {
    for case in cases {
        let meta = meta_of(&case.meta);
        let joined = join_front_matter(&meta, &case.body);
        let why = text_differs("join_front_matter", &joined, &case.text).or_else(|| {
            case.split
                .as_ref()
                .and_then(|answer| split_differs(&case.text, answer))
                .map(|why| format!("its split: {why}"))
        });
        if let Some(why) = why {
            wrong.push(format!("join {:?}: {why}", case.name));
        }
    }
}

fn check_set_keys(cases: &[SetKeysCase], wrong: &mut Vec<String>) {
    for case in cases {
        let updates = meta_of(&case.updates);
        let outcome = set_keys(&case.text, &updates);
        let why = match (&outcome, &case.result, &case.error) {
            (_, Some(result), None) => text_differs("set_keys", &outcome, result),
            (Err(error), None, Some(raised)) => error_differs(error, raised),
            (Ok(text), None, Some(raised)) => Some(format!(
                "wrote {text:?} where Python raised {} {:?}",
                raised.class,
                raised.message.as_ref().or(raised.shown.as_ref())
            )),
            _ => Some("the golden holds neither a result nor an error".to_owned()),
        };
        if let Some(why) = why {
            wrong.push(format!(
                "set_keys {:?} ({:?}): {why}",
                case.name,
                short(&case.text)
            ));
        }
    }
}

fn check_sections(sections: &Sections, what: &str) {
    let mut wrong = Vec::new();
    check_splits(&sections.split, &mut wrong);
    check_joins(&sections.join, &mut wrong);
    check_set_keys(&sections.set_keys, &mut wrong);
    let total = sections.split.len() + sections.join.len() + sections.set_keys.len();
    assert!(
        !sections.split.is_empty() && !sections.join.is_empty() && !sections.set_keys.is_empty(),
        "the golden's {what} lack a section"
    );
    report(wrong, total, what);
}

// ---------------------------------------------------------------- building notes by hand

const LEARNER_NOTE: &str = "---\n\
    type: session\n\
    started: '2026-12-01T15:30:12-03:00'\n\
    mood: good\n\
    notes: pending\n\
    notes_attempts: 0\n\
    notes_error: null\n\
    ---\n";

const LEARNER_BODY: &str = "\n## Conversation\n\n\
    **You:** Yesterday I goed to an interview.\n\n\
    **Tutor:** That sounds exciting!\n\n\
    My own paragraph, added in Obsidian.  \n\
    ---\n\
    A rule above, and no newline at the end";

const CRLF_NOTE: &str =
    "---\r\ntype: session\r\nmood: good\r\n---\r\n\r\n## Conversation\r\n\r\nMine.\r\n";
const CRLF_BODY: &str = "\r\n## Conversation\r\n\r\nMine.\r\n";

fn text(text: &str) -> Value {
    Value::Str(text.to_owned())
}

fn int(digits: &str) -> Value {
    Value::Int(digits.to_owned())
}

fn seq(items: Vec<Value>) -> Value {
    Value::Seq(Arc::new(items))
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(Arc::new(
        entries
            .into_iter()
            .map(|(key, value)| (text(key), value))
            .collect(),
    ))
}

fn meta(entries: Vec<(&str, Value)>) -> Vec<(String, Value)> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// A mapping as keys and `repr()`s, for exact comparisons (`0` is not `False` here).
fn reprs(meta: &[(String, Value)]) -> Vec<(String, String)> {
    meta.iter()
        .map(|(key, value)| (key.clone(), value.repr()))
        .collect()
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn split_ok(text: &str) -> (Meta, &str) {
    split_front_matter(text)
        .unwrap_or_else(|error| panic!("{:?} is refused: {}", short(text), described(&error)))
}

fn set_keys_ok(text: &str, updates: &[(String, Value)]) -> String {
    set_keys(text, updates).unwrap_or_else(|error| {
        panic!(
            "set_keys on {:?} is refused: {}",
            short(text),
            described(&error)
        )
    })
}

fn join_ok(meta: &[(String, Value)], body: &str) -> String {
    join_front_matter(meta, body)
        .unwrap_or_else(|error| panic!("join_front_matter is refused: {}", described(&error)))
}

fn cannot_write(error: &EmitError) -> FrontMatterError {
    FrontMatterError {
        message: format!("{CANNOT_WRITE}{error}"),
        line: None,
        escaped: false,
    }
}

// ---------------------------------------------------------------- test_notebook_frontmatter.py

#[test]
fn the_fence_is_three_dashes() {
    assert_eq!(FENCE, "---");
}

#[test]
fn split_returns_the_mapping_and_the_body_byte_for_byte() {
    let note = format!("{LEARNER_NOTE}{LEARNER_BODY}");
    let (meta, body) = split_ok(&note);
    assert_eq!(
        reprs(&meta),
        owned(&[
            ("type", "'session'"),
            ("started", "'2026-12-01T15:30:12-03:00'"),
            ("mood", "'good'"),
            ("notes", "'pending'"),
            ("notes_attempts", "0"),
            ("notes_error", "None"),
        ])
    );
    assert_eq!(body, LEARNER_BODY);
}

#[test]
fn split_borrows_the_body_from_the_text() {
    let note = format!("{LEARNER_NOTE}{LEARNER_BODY}");
    let (_, body) = split_ok(&note);
    let tail = &note[note.len() - body.len()..];
    assert!(
        std::ptr::eq(body.as_ptr(), tail.as_ptr()),
        "the body is the text's own tail"
    );
    let plain = "Just a note.\n";
    let (meta, body) = split_ok(plain);
    assert!(meta.is_empty(), "{:?}", reprs(&meta));
    assert!(
        std::ptr::eq(body, plain),
        "text with no front matter is the body itself"
    );
}

#[test]
fn split_without_an_opening_line_keeps_the_text() {
    for note in [
        "",
        "Just a note.\n",
        "# Title\n\n---\na: 1\n---\n",
        "--- not front matter\na: 1\n---\n",
    ] {
        let (meta, body) = split_ok(note);
        assert!(meta.is_empty(), "{note:?}: {:?}", reprs(&meta));
        assert_eq!(body, note);
    }
}

#[test]
fn split_rejects_front_matter_that_is_not_a_mapping() {
    for yaml in ["- a\n- b\n", "just a string\n", "42\n"] {
        let note = format!("---\n{yaml}---\nbody\n");
        let error = split_front_matter(&note).expect_err(yaml);
        assert_eq!(
            error,
            FrontMatterError {
                message: "The front matter must be a list of `key: value` lines.".to_owned(),
                line: Some(2),
                escaped: false,
            },
            "{yaml:?}"
        );
    }
}

#[test]
fn split_front_matter_reports_line() {
    let note = "---\n\
        type: progress\n\
        focus: Irregular past\n\
        advice: [Think of the verb first, Read aloud}\n\
        updated: 2026-12-01\n\
        ---\n\
        \nThis space is yours.\n";
    let error = split_front_matter(note).expect_err("the bracket is never closed");
    assert_eq!(error.line, Some(4));
    assert!(!error.message.is_empty(), "{error:?}");
    assert!(!error.escaped);
}

#[test]
fn join_writes_the_format_with_a_safe_dump() {
    let joined = join_ok(
        &meta(vec![
            ("type", text("guide")),
            ("title", text("Guía de entrevistas")),
        ]),
        "\nBody.\n",
    );
    assert_eq!(
        joined,
        "---\ntype: guide\ntitle: Guía de entrevistas\n---\n\nBody.\n"
    );
}

#[test]
fn join_keeps_the_key_order() {
    let joined = join_ok(
        &meta(vec![
            ("zeta", int("1")),
            ("alpha", int("2")),
            ("mid", int("3")),
        ]),
        "",
    );
    assert_eq!(joined, "---\nzeta: 1\nalpha: 2\nmid: 3\n---\n");
}

#[test]
fn model_text_never_becomes_yaml() {
    let body = "\n## Conversation\n";
    for value in [
        "foo: bar",
        "line one\n---\nevil: true",
        "- a list?",
        "!!python/object:os.system",
        "'quotes' and \"quotes\" and # hashes",
        "",
    ] {
        let given = meta(vec![("type", text("session")), ("title", text(value))]);
        let joined = join_ok(&given, body);
        let (read, read_body) = split_ok(&joined);
        assert_eq!(reprs(&read), reprs(&given), "{value:?}");
        assert_eq!(read_body, body, "{value:?}");
        let fences = splitlines(&joined, false)
            .into_iter()
            .filter(|line| *line == FENCE)
            .count();
        assert_eq!(
            fences, 2,
            "{value:?}: an indented `---` inside a value is not a line"
        );
    }
}

#[test]
fn set_keys_keeps_body_and_other_keys() {
    let note = format!("{LEARNER_NOTE}{LEARNER_BODY}");
    let written = set_keys_ok(
        &note,
        &meta(vec![("notes", text("done")), ("title", text("T"))]),
    );
    let (read, body) = split_ok(&written);
    assert_eq!(
        reprs(&read),
        owned(&[
            ("type", "'session'"),
            ("started", "'2026-12-01T15:30:12-03:00'"),
            ("mood", "'good'"),
            ("notes", "'done'"),
            ("notes_attempts", "0"),
            ("notes_error", "None"),
            ("title", "'T'"),
        ])
    );
    assert_eq!(body, LEARNER_BODY);
    assert!(written.ends_with(&format!("\n---\n{LEARNER_BODY}")));
}

#[test]
fn set_keys_can_write_nested_values_and_null() {
    let mistakes = seq(vec![map(vec![
        ("key", text("past-simple-irregular")),
        ("label", text("Irregular past")),
        ("examples", seq(vec![text("a")])),
    ])]);
    let note = format!("{LEARNER_NOTE}{LEARNER_BODY}");
    let written = set_keys_ok(
        &note,
        &meta(vec![
            ("notes_attempts", int("1")),
            ("notes_error", Value::Null),
            ("mistakes", mistakes.clone()),
        ]),
    );
    let (read, body) = split_ok(&written);
    let find = |key: &str| {
        read.iter()
            .find(|(known, _)| known == key)
            .map(|(_, value)| value.repr())
    };
    assert_eq!(find("notes_attempts").as_deref(), Some("1"));
    assert_eq!(find("notes_error").as_deref(), Some("None"));
    assert_eq!(find("mistakes"), Some(mistakes.repr()));
    assert_eq!(body, LEARNER_BODY);
}

#[test]
fn set_keys_refuses_broken_front_matter() {
    let error = set_keys(
        "---\ntitle: [a, b}\n---\nbody\n",
        &meta(vec![("notes", text("done"))]),
    )
    .expect_err("the front matter is broken");
    assert_eq!(error.line, Some(2));
    assert!(!error.escaped);
}

#[test]
fn split_reads_empty_front_matter_as_no_keys() {
    for note in [
        "---\n---\nbody\n",
        "---\n\n---\nbody\n",
        "---\n# only a comment\n---\nbody\n",
    ] {
        let (read, body) = split_ok(note);
        assert!(read.is_empty(), "{note:?}");
        assert_eq!(body, "body\n", "{note:?}");
    }
}

#[test]
fn set_keys_fills_empty_front_matter() {
    assert_eq!(
        set_keys_ok("---\n---\nbody\n", &meta(vec![("notes", text("done"))])),
        "---\nnotes: done\n---\nbody\n"
    );
}

#[test]
fn split_without_a_closing_line_is_all_body() {
    for note in [
        "---\ntype: session\nnotes: pending\n\nMy note.\n",
        "---\n",
        "---",
    ] {
        let (read, body) = split_ok(note);
        assert!(read.is_empty(), "{note:?}");
        assert_eq!(body, note);
    }
}

#[test]
fn set_keys_without_a_closing_line_keeps_the_whole_text() {
    let unclosed = "---\ntype: session\nmood: good\n\nMy note.\n";
    let written = set_keys_ok(unclosed, &meta(vec![("notes", text("done"))]));
    let (read, body) = split_ok(&written);
    assert_eq!(reprs(&read), owned(&[("notes", "'done'")]));
    assert_eq!(body, unclosed);
    assert!(written.ends_with(unclosed));
}

#[test]
fn split_reads_crlf_line_endings() {
    let (read, body) = split_ok(CRLF_NOTE);
    assert_eq!(
        reprs(&read),
        owned(&[("type", "'session'"), ("mood", "'good'")])
    );
    assert_eq!(body, CRLF_BODY);
}

#[test]
fn set_keys_keeps_a_crlf_body_byte_for_byte() {
    let written = set_keys_ok(CRLF_NOTE, &meta(vec![("notes", text("done"))]));
    let (read, body) = split_ok(&written);
    assert_eq!(
        reprs(&read),
        owned(&[
            ("type", "'session'"),
            ("mood", "'good'"),
            ("notes", "'done'")
        ])
    );
    assert_eq!(body, CRLF_BODY);
    assert!(written.ends_with(&format!("---\n{CRLF_BODY}")));
}

#[test]
fn split_reports_the_file_line_with_crlf() {
    let note = "---\r\ntype: progress\r\nadvice: [a, b}\r\nfocus: x\r\n---\r\nbody\r\n";
    let error = split_front_matter(note).expect_err("the bracket is never closed");
    assert_eq!(error.line, Some(3));
    assert_eq!(error.to_string(), format!("Line 3: {}", error.message));
}

#[test]
fn split_never_runs_yaml_tags() {
    let note = "---\ntitle: !!python/object/apply:os.system ['echo hi']\n---\nbody\n";
    let error = split_front_matter(note).expect_err("the tag is refused");
    assert_eq!(error.line, Some(2));
    assert!(!error.escaped);
}

#[test]
fn the_first_closing_line_ends_the_front_matter() {
    let (read, body) = split_ok("---\na: 1\n---\nb: 2\n---\n");
    assert_eq!(reprs(&read), owned(&[("a", "1")]));
    assert_eq!(body, "b: 2\n---\n");
}

#[test]
fn set_keys_leaves_the_learners_other_lines_as_written() {
    for line in [
        "time: 18:30",
        "reviewed: no",
        "started: 2026-12-01T15:30:12-03:00",
        "# my own reminder",
    ] {
        let note = format!("---\ntype: session\n{line}\nnotes: pending\n---\n\n## Conversation\n");
        let written = set_keys_ok(
            &note,
            &meta(vec![("notes", text("done")), ("title", text("T"))]),
        );
        assert!(
            written.contains(&format!("\n{line}\n")),
            "{line:?}: {written:?}"
        );
        assert_eq!(split_ok(&written).1, "\n## Conversation\n", "{line:?}");
    }
}

#[test]
fn set_keys_replaces_an_agent_list_and_keeps_what_follows() {
    let note = "---\n\
        type: session\n\
        mistakes:\n\
        - key: articles\n  label: Articles\n\
        # a learner's comment after the list\n\
        \n\
        mood: good\n\
        ---\n\
        \nBody.\n";
    let mistakes = seq(vec![map(vec![
        ("key", text("past-simple-irregular")),
        ("label", text("Irregular past")),
        ("examples", seq(Vec::new())),
    ])]);
    assert_eq!(
        set_keys_ok(note, &meta(vec![("mistakes", mistakes)])),
        "---\n\
         type: session\n\
         mistakes:\n\
         - key: past-simple-irregular\n  label: Irregular past\n  examples: []\n\
         # a learner's comment after the list\n\
         \n\
         mood: good\n\
         ---\n\
         \nBody.\n"
    );
}

#[test]
fn set_keys_with_no_updates_keeps_the_text() {
    let note = format!("{LEARNER_NOTE}{LEARNER_BODY}");
    assert_eq!(set_keys_ok(&note, &[]), note);
}

#[test]
fn set_keys_keeps_the_learners_crlf_lines() {
    let written = set_keys_ok(
        CRLF_NOTE,
        &meta(vec![("type", text("session")), ("notes", text("done"))]),
    );
    assert!(written.contains("\nmood: good\r\n"), "{written:?}");
    let (read, body) = split_ok(&written);
    assert_eq!(
        reprs(&read),
        owned(&[
            ("type", "'session'"),
            ("mood", "'good'"),
            ("notes", "'done'")
        ])
    );
    assert_eq!(body, CRLF_BODY);
}

#[test]
fn set_keys_with_cr_only_line_endings() {
    // The last kept line ends in a bare CR, so a newline is added before the new keys.
    let note = "---\rnotes: pending\rmood: good\r---\rBody.\r";
    let written = set_keys_ok(
        note,
        &meta(vec![("notes", text("done")), ("title", text("T"))]),
    );
    assert!(written.contains("mood: good\r"), "{written:?}");
    let (read, body) = split_ok(&written);
    assert_eq!(
        reprs(&read),
        owned(&[("notes", "'done'"), ("mood", "'good'"), ("title", "'T'")])
    );
    assert_eq!(body, "Body.\r");
}

#[test]
fn set_keys_rewrites_a_layout_it_cannot_cut_without_losing_anything() {
    for (name, front_matter) in [
        (
            "flow-mapping-over-lines",
            "type: session\nmeta: {a: 1,\nb: 2}\nmood: '18:30'\nnotes: pending\n",
        ),
        (
            "flow-sequence-over-lines",
            "type: session\ntags: [english,\npractice]\nnotes: pending\n",
        ),
        (
            "complex-key",
            "type: session\n? mood\n: good\nnotes: pending\n",
        ),
        (
            "anchor-and-alias",
            "type: session\nbase: &shared\n  level: B1\nother: *shared\nnotes: pending\n",
        ),
        (
            "json-object",
            "{\"type\": \"session\", \"mood\": \"good\", \"notes\": \"pending\"}\n",
        ),
        (
            "duplicate-key",
            "type: session\nmood: good\nmood: bad\nnotes: pending\n",
        ),
        (
            "indented-mapping",
            "  type: session\n  mood: good\n  notes: pending\n",
        ),
    ] {
        let note = format!("---\n{front_matter}---\n\nMy own paragraph.\n");
        let (before, _) = split_ok(&note);
        let updates = meta(vec![("notes", text("done")), ("title", text("T"))]);
        let written = set_keys_ok(&note, &updates);
        let (read, body) = split_ok(&written);
        assert_eq!(reprs(&read), reprs(&merged(&before, &updates)), "{name}");
        assert_eq!(
            read.last().map(|(key, _)| key.as_str()),
            Some("title"),
            "{name}"
        );
        assert_eq!(body, "\nMy own paragraph.\n", "{name}");
        assert_eq!(
            written.matches("\nnotes:").count(),
            1,
            "{name}: {written:?}"
        );
    }
}

// ---------------------------------------------------------------- the golden

#[test]
fn the_golden_is_pyyaml_6_0_3_on_python_3_14_10() {
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
    assert_eq!(GOLDEN.versions.python, "3.14.10");
}

#[test]
fn splitlines_matches_python_str_splitlines() {
    let cases = &GOLDEN.splitlines;
    let mut wrong = Vec::new();
    for case in cases {
        let kept = splitlines(&case.text, true);
        if kept != case.keepends {
            wrong.push(format!(
                "{:?}.splitlines(keepends=True) is {kept:?}, Python's {:?}",
                case.text, case.keepends
            ));
        }
        let lines = splitlines(&case.text, false);
        if lines != case.lines {
            wrong.push(format!(
                "{:?}.splitlines() is {lines:?}, Python's {:?}",
                case.text, case.lines
            ));
        }
    }
    report(wrong, cases.len(), "splitlines");
}

#[test]
fn notes_split_join_and_set_keys_as_python_does() {
    check_sections(&GOLDEN.examples, "examples");
}

#[test]
fn fences_and_cuts_around_every_python_line_break() {
    check_sections(&GOLDEN.line_breaks, "notes and values with line breaks");
}

#[test]
fn python_exceptions_leave_split_and_set_keys_as_escaped_errors() {
    let cases = &GOLDEN.escapes;
    let mut wrong = Vec::new();
    for case in cases {
        assert_ne!(case.error.class, "FrontMatterError", "{:?}", case.name);
        let outcome = match &case.updates {
            None => split_front_matter(&case.text).map(|_| ()),
            Some(updates) => set_keys(&case.text, &meta_of(updates)).map(|_| ()),
        };
        let why = match outcome {
            Ok(()) => Some(format!("answered where Python raised {}", case.error.class)),
            Err(error) => error_differs(&error, &case.error),
        };
        if let Some(why) = why {
            wrong.push(format!("{:?}: {why}", case.name));
        }
    }
    report(wrong, cases.len(), "escaping exceptions");
}

#[test]
fn join_then_split_round_trips_any_text() {
    let cases = &GOLDEN.properties.join_split;
    assert_eq!(cases.len(), 600);
    let mut wrong = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let given = meta_of(&case.meta);
        let joined = match join_front_matter(&given, &case.body) {
            Ok(joined) => joined,
            Err(error) => {
                wrong.push(format!(
                    "#{index}: join_front_matter refused: {}",
                    described(&error)
                ));
                continue;
            }
        };
        let why = (sha256(&joined) != case.sha256)
            .then(|| format!("join_front_matter wrote {joined:?}, not Python's text"))
            .or_else(|| match &case.split {
                None => answer_differs(
                    &split_front_matter(&joined),
                    Some(&case.meta),
                    Some(&case.body),
                    None,
                ),
                Some(answer) => split_differs(&joined, answer),
            });
        if let Some(why) = why {
            wrong.push(format!(
                "#{index} (meta {:?}, body {:?}): {why}",
                reprs(&given),
                case.body
            ));
        }
    }
    report(wrong, cases.len(), "random notes");
}

#[test]
fn set_keys_on_a_note_the_code_wrote_is_a_fresh_dump_and_changes_only_the_given_keys() {
    let cases = &GOLDEN.properties.set_keys_code;
    assert_eq!(cases.len(), 600);
    let mut wrong = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let given = meta_of(&case.meta);
        let updates = meta_of(&case.updates);
        if let Some(why) = code_case_differs(case, &given, &updates) {
            wrong.push(format!(
                "#{index} (meta {:?}, body {:?}, updates {:?}): {why}",
                reprs(&given),
                case.body,
                reprs(&updates)
            ));
        }
    }
    report(wrong, cases.len(), "random notes the code wrote");
}

fn code_case_differs(
    case: &CodeCase,
    given: &[(String, Value)],
    updates: &[(String, Value)],
) -> Option<String> {
    let note = match join_front_matter(given, &case.body) {
        Ok(note) => note,
        Err(error) => return Some(format!("join_front_matter refused: {}", described(&error))),
    };
    let written = match set_keys(&note, updates) {
        Ok(written) => written,
        Err(error) => return Some(format!("set_keys refused: {}", described(&error))),
    };
    let fresh = match join_front_matter(&merged(given, updates), &case.body) {
        Ok(fresh) => fresh,
        Err(error) => return Some(format!("the fresh dump is refused: {}", described(&error))),
    };
    if written != fresh {
        return Some(format!(
            "set_keys wrote\n    {written:?}\n  where a fresh dump is\n    {fresh:?}"
        ));
    }
    if sha256(&written) != case.sha256 {
        return Some(format!("set_keys wrote {written:?}, not Python's text"));
    }
    match &case.split {
        None => answer_differs(
            &split_front_matter(&written),
            Some(&merged(&case.meta, &case.updates)),
            Some(&case.body),
            None,
        ),
        Some(answer) => split_differs(&written, answer),
    }
}

#[test]
fn set_keys_never_rewrites_a_learner_line() {
    let cases = &GOLDEN.properties.set_keys_learner;
    assert_eq!(cases.len(), 600);
    let mut wrong = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let lines: Vec<String> = case
            .lines
            .iter()
            .map(|&(key, value, comment)| {
                format!(
                    "{}: {}\n{}",
                    GOLDEN.learner_keys[key],
                    GOLDEN.learner_values[value],
                    if comment { "# mine\n" } else { "" }
                )
            })
            .collect();
        let note = format!(
            "---\ntype: session\nnotes: pending\n{}---\n\nBody.\n",
            lines.concat()
        );
        let updates = meta_of(&case.updates);
        if let Some(why) = learner_case_differs(&note, &lines, &updates, &case.sha256) {
            wrong.push(format!(
                "#{index} (note {note:?}, updates {:?}): {why}",
                reprs(&updates)
            ));
        }
    }
    report(wrong, cases.len(), "learner notes");
}

fn learner_case_differs(
    note: &str,
    lines: &[String],
    updates: &[(String, Value)],
    digest: &str,
) -> Option<String> {
    let written = match set_keys(note, updates) {
        Ok(written) => written,
        Err(error) => return Some(format!("set_keys refused: {}", described(&error))),
    };
    if let Some(line) = lines.iter().find(|line| !written.contains(line.as_str())) {
        return Some(format!("the line {line:?} is gone from {written:?}"));
    }
    if sha256(&written) != digest {
        return Some(format!("set_keys wrote {written:?}, not Python's text"));
    }
    let before = match split_front_matter(note) {
        Ok((before, _)) => before,
        Err(error) => return Some(format!("the note is refused: {}", described(&error))),
    };
    match split_front_matter(&written) {
        Ok((read, body)) => {
            let expected = reprs(&merged(&before, updates));
            if reprs(&read) != expected {
                Some(format!(
                    "reads back as {:?}, not {expected:?}",
                    reprs(&read)
                ))
            } else if body != "\nBody.\n" {
                Some(format!("the body is {body:?}"))
            } else {
                None
            }
        }
        Err(error) => Some(format!("{written:?} is refused: {}", described(&error))),
    }
}

// ---------------------------------------------------------------- rulings

#[test]
fn a_front_matter_error_displays_its_line_and_message() {
    let at_line = FrontMatterError {
        message: "found undefined alias 'x'".to_owned(),
        line: Some(4),
        escaped: false,
    };
    assert_eq!(at_line.to_string(), "Line 4: found undefined alias 'x'");
    let no_line = FrontMatterError {
        message: "the YAML could not be read".to_owned(),
        line: None,
        escaped: false,
    };
    assert_eq!(no_line.to_string(), "the YAML could not be read");
    let escaped = FrontMatterError {
        message: "'maybe'".to_owned(),
        line: None,
        escaped: true,
    };
    assert_eq!(escaped.to_string(), "'maybe'");
}

#[test]
fn a_later_key_printing_the_same_replaces_the_earlier_in_its_place() {
    let (read, _) = split_ok("---\n1: a\nx: b\n'1': c\ntrue: d\n---\n");
    // `1` and `true` are one key in Python's dict; `'1'` is another that prints the same.
    assert_eq!(reprs(&read), owned(&[("1", "'c'"), ("x", "'b'")]));
}

#[test]
fn writing_a_value_safe_dump_refuses_is_a_front_matter_error() {
    let expected = cannot_write(&EmitError::Unrepresentable(
        "a value that holds itself".to_owned(),
    ));
    assert_eq!(
        expected.message,
        "The front matter cannot be written: a value that holds itself cannot be written as YAML"
    );
    let given = meta(vec![
        ("type", text("session")),
        ("data", seq(vec![Value::Recursive])),
    ]);
    assert_eq!(
        join_front_matter(&given, "body\n"),
        Err(expected.clone()),
        "join"
    );
    assert_eq!(
        set_keys("---\nnotes: pending\n---\nbody\n", &given),
        Err(expected.clone()),
        "set_keys, an update holding itself"
    );
    assert_eq!(
        set_keys("Just a note.\n", &given),
        Err(expected),
        "set_keys on a note without front matter"
    );
}

#[test]
fn set_keys_rewriting_a_learners_value_that_holds_itself_is_refused() {
    // A repeated key makes the front matter uncuttable, so all of it is written again: Python
    // recursed until its stack ran out.
    let note = "---\ndata: &a [*a]\nmood: good\nmood: bad\n---\nbody\n";
    assert_eq!(
        set_keys(note, &meta(vec![("notes", text("done"))])),
        Err(cannot_write(&EmitError::Unrepresentable(
            "a value that holds itself".to_owned()
        )))
    );
}

#[test]
fn set_keys_keeps_a_learners_tagged_line_it_does_not_touch() {
    for yaml in [
        "data: !!binary aGk=",
        "data: !!set {a, b}",
        "data: !!omap [a: 1]",
        "data: !!pairs [a: 1, a: 2]",
        "data: &a [*a]",
    ] {
        let cuttable = format!("---\n{yaml}\nnotes: pending\n---\nbody\n");
        assert_eq!(
            set_keys(&cuttable, &meta(vec![("notes", text("done"))])),
            Ok(format!("---\n{yaml}\nnotes: done\n---\nbody\n")),
            "{yaml}"
        );
    }
}

#[test]
fn set_keys_rewrites_a_learners_set_in_its_file_order() {
    // Python wrote `!!set {3, 1, 2}` back in its hash order (1, 2, 3), and a set of strings in an
    // order that changes from run to run; the set is written in file order (ruling).
    let note = "---\ndata: !!set {3, 1, 2}\ntags: !!set {b, a}\nmood: good\nmood: bad\n---\n";
    assert_eq!(
        set_keys(note, &meta(vec![("notes", text("done"))])),
        Ok("---\ndata: !!set\n  3: null\n  1: null\n  2: null\ntags: !!set\n  b: null\n  a: null\n\
            mood: bad\nnotes: done\n---\n"
            .to_owned())
    );
}

/// A note whose front matter holds nine anchored lists, each of nine aliases of the one before:
/// 9^9 strings once expanded. No key line loads alone past the first, so it cannot be cut.
fn alias_bomb_note() -> String {
    let names: Vec<char> = ('a'..='i').collect();
    let mut note = format!("---\n{0}: &{0} [{1}]\n", names[0], ["lol"; 9].join(", "));
    for pair in names.windows(2) {
        let (below, name) = (pair[0], pair[1]);
        let aliases = vec![format!("*{below}"); 9].join(", ");
        let _ = writeln!(note, "{name}: &{name} [{aliases}]");
    }
    note.push_str("notes: pending\n---\nbody\n");
    note
}

#[test]
fn set_keys_on_an_uncuttable_alias_bomb_is_too_large_within_a_second() {
    let note = alias_bomb_note();
    let started = Instant::now();
    let outcome = set_keys(&note, &meta(vec![("notes", text("done"))]));
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "set_keys took {elapsed:?}");
    assert_eq!(outcome, Err(cannot_write(&EmitError::TooLarge)));
    assert_eq!(
        cannot_write(&EmitError::TooLarge).message,
        "The front matter cannot be written: the YAML would be too large"
    );

    let started = Instant::now();
    let (read, body) = split_ok(&note);
    assert_eq!(read.len(), 10, "the nine lists and `notes`");
    assert_eq!(body, "body\n");
    assert_eq!(
        join_front_matter(&read, body),
        Err(cannot_write(&EmitError::TooLarge))
    );
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "splitting and joining took {elapsed:?}");
}

#[test]
fn set_keys_keeps_an_alias_bomb_on_a_line_it_does_not_touch() {
    let mut levels = vec![format!("&a [{}]", ["lol"; 9].join(", "))];
    for pair in ('a'..='i').collect::<Vec<_>>().windows(2) {
        let aliases = vec![format!("*{}", pair[0]); 9].join(", ");
        levels.push(format!("&{} [{aliases}]", pair[1]));
    }
    let line = format!("bomb: [{}]\n", levels.join(", "));
    let note = format!("---\ntype: session\n{line}notes: pending\n---\nbody\n");
    let started = Instant::now();
    let outcome = set_keys(&note, &meta(vec![("notes", text("done"))]));
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "set_keys took {elapsed:?}");
    assert_eq!(
        outcome,
        Ok(format!(
            "---\ntype: session\n{line}notes: done\n---\nbody\n"
        ))
    );
}

/// A session note whose front matter fans merges out nine levels deep: each mapping merges nine
/// aliases of the one before, 436 million pairs copied in all, for mappings of nine keys.
fn merge_bomb_note() -> String {
    let keys: Vec<String> = (0..9).map(|key| format!("k{key}: {key}")).collect();
    let mut note = format!("---\ntype: session\na0: &a0 {{{}}}\n", keys.join(", "));
    for at in 1..9 {
        let aliases = vec![format!("*a{}", at - 1); 9].join(", ");
        let _ = writeln!(note, "a{at}: &a{at} {{<<: [{aliases}]}}");
    }
    note.push_str("notes: pending\n---\nbody\n");
    note
}

#[test]
fn a_front_matter_whose_merges_fan_out_is_refused_not_expanded() {
    // Session notes are read at every conversation start: a note like this one must be a
    // front-matter error, which leaves the note out, never memory without end, which ends the
    // api at each start again (ruling: Python would take minutes and gigabytes over it).
    let note = merge_bomb_note();
    let split = split_front_matter(&note).map(|_| ());
    let set = set_keys(&note, &meta(vec![("notes", text("done"))])).map(|_| ());
    for (what, outcome) in [("split_front_matter", split), ("set_keys", set)] {
        assert!(
            matches!(&outcome, Err(error) if error.message == "the YAML's aliases repeat too much text" && !error.escaped),
            "{what}: {outcome:?}"
        );
    }
}

#[test]
fn a_front_matter_nested_too_deeply_is_refused_not_overflowed() {
    // Python read 1001 levels; the YAML reader refuses more than 1000 (ruling).
    let note = format!(
        "---\na: {}{}\n---\nbody\n",
        "[".repeat(1001),
        "]".repeat(1001)
    );
    let expected = FrontMatterError {
        message: "the YAML is nested too deeply".to_owned(),
        line: Some(2),
        escaped: false,
    };
    assert_eq!(split_front_matter(&note).map(|_| ()), Err(expected.clone()));
    assert_eq!(
        set_keys(&note, &meta(vec![("notes", text("done"))])),
        Err(expected)
    );
    let deep = format!(
        "---\na: {}{}\n---\nbody\n",
        "[".repeat(10_000),
        "]".repeat(10_000)
    );
    let started = Instant::now();
    let outcome = split_front_matter(&deep).map(|_| ());
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "10,000 levels took {elapsed:?}");
    assert!(
        matches!(&outcome, Err(error) if error.message == "the YAML is nested too deeply" && !error.escaped),
        "{outcome:?}"
    );
}

#[test]
fn join_writes_at_the_default_width() {
    let long = "word ".repeat(30);
    let given = meta(vec![("title", text(&long))]);
    let joined = join_ok(&given, "");
    let dumped = safe_dump(
        &Value::Map(Arc::new(vec![(text("title"), text(&long))])),
        DEFAULT_WIDTH,
    )
    .expect("a string dumps");
    assert_eq!(joined, format!("---\n{dumped}---\n"));
    assert!(dumped.contains("\n  word"), "folded at 80: {dumped:?}");
}

#[test]
fn join_of_no_keys_writes_two_fences() {
    assert_eq!(join_ok(&[], "body\n"), "---\n---\nbody\n");
    assert_eq!(set_keys_ok("Just text", &[]), "---\n---\nJust text");
}

#[test]
fn set_keys_on_a_long_string_under_aliases_is_too_large_within_a_second() {
    // A note of 10 KB whose rewrite would write the string 11,111 times: 111 MB, in 12,000 nodes.
    let mut note = format!("---\ns: &s {}\n", "x".repeat(10_000));
    let mut below = "s";
    for name in ["a", "b", "c", "d"] {
        let aliases = vec![format!("*{below}"); 10].join(", ");
        let _ = writeln!(note, "{name}: &{name} [{aliases}]");
        below = name;
    }
    note.push_str("---\nbody\n");
    let started = Instant::now();
    let outcome =
        set_keys(&note, &meta(vec![("notes", text("done"))])).map(|written| written.len());
    let elapsed = started.elapsed();
    assert_eq!(outcome, Err(cannot_write(&EmitError::TooLarge)));
    assert!(elapsed < BUDGET, "set_keys took {elapsed:?}");
}

/// A front matter of `keys` keys, `key0: 0` and on, over the body `body\n`.
fn note_of_keys(keys: usize) -> String {
    let mut front_matter = String::new();
    for index in 0..keys {
        let _ = writeln!(front_matter, "key{index}: {index}");
    }
    format!("---\n{front_matter}---\nbody\n")
}

#[test]
fn a_front_matter_of_40_000_keys_splits_and_joins_in_linear_time() {
    // Python took 0.15 s to split 40,000 keys and 0.45 s to join them; a scan of every key
    // before each key took ten seconds. From 4,000 keys to 40,000 a linear split or join takes
    // about ten times as long (twelve to sixteen measured), that scan about a hundred times
    // (eighty measured, beside the YAML's own linear work); the bound sits between.
    const KEYS: usize = 40_000;
    const SIZES: (usize, usize) = (KEYS / 10, KEYS);
    const MAX_RATIO: f64 = 35.0;
    scaling_support::assert_grows_at_most("split", SIZES, MAX_RATIO, |keys| {
        let note = note_of_keys(keys);
        let (took, (read, body)) = scaling_support::timed(|| split_ok(&note));
        assert_eq!((read.len(), body), (keys, "body\n"));
        took
    });
    scaling_support::assert_grows_at_most("join", SIZES, MAX_RATIO, |keys| {
        let note = note_of_keys(keys);
        let (read, body) = split_ok(&note);
        let (took, joined) = scaling_support::timed(|| join_ok(&read, body));
        assert!(joined == note, "the note is written back as it was");
        took
    });
}
