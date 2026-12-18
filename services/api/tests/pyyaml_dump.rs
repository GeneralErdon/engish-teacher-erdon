//! YAML written as the Python api wrote it: `yaml.dump(value, Dumper=_PlainDumper,
//! sort_keys=False, allow_unicode=True, width=width)`, which is `PyYAML` 6.0.3's
//! `SafeRepresenter`, its `Serializer` with `ignore_aliases`, and its pure-Python `Emitter`, with
//! `frontmatter._dump`'s settings: block style, indent 2, `\n` line breaks and no document
//! markers (`vt_api::pyyaml::emit::safe_dump`).
//!
//! Most tests compare with `tests/golden/frontmatter.json`, recorded by
//! `tests/golden/record_frontmatter.py`: each case's value, built here from the golden's JSON, is
//! dumped at widths 80 and 1000 and compared byte for byte with Python's text. The topics: every
//! type the api writes (at the root, where a plain scalar ends the document with `...`, as a value
//! and as an item); awkward strings (long text, several lines, leading and trailing spaces, `#`,
//! `: `, `- `, both quotes, every escape class, characters past the BMP, U+FEFF, U+2028); keys
//! around the simple-key limit; nested and empty collections; random values of the Python test's
//! `_VALUES`; binary data, sets and `!!omap`/`!!pairs`; and a few strings at narrow widths.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - `check_simple_key` counts the key's text and its prepared tag (`!!str`, `!!int`,
//!   `!!timestamp`) against 128, so a str key of 122 characters is a simple key and one of 123 is a
//!   `? ` key;
//! - widths and columns count code points;
//! - a width of 4 or less is 80 (`width > best_indent * 2`);
//! - a datetime whose offset has seconds does not read back as a timestamp, so it is written
//!   quoted with `!!timestamp`;
//! - U+10FFFF, U+FEFF, U+FFFE and U+FFFF force double quotes; a character past the BMP is plain
//!   unless something else forces double quotes, where it is escaped as `\U0001F600`;
//! - binary data is a `!!binary` literal block of `base64.encodebytes` lines (57 bytes each), but
//!   empty it is `!!binary ""`, as a literal block cannot be empty; a set is a `!!set` mapping of
//!   each member to null (`!!set {}` empty); `!!omap` and `!!pairs` are lists of two-item lists.
//!
//! The rulings pinned here, not Python's behaviour:
//! - A set is written in the order it holds its members (file order, Task 2's ruling); Python
//!   wrote its hash order, which for strings changes from run to run.
//! - `Recursive` is [`EmitError::Unrepresentable`] ("a value that holds itself cannot be written
//!   as YAML"), wherever it is: Python recursed until its stack ran out.
//! - A tree of more than [`MAX_EMIT_NODES`] nodes, aliases expanded, is [`EmitError::TooLarge`]
//!   ("the YAML would be too large"), in time bounded by the limit (a bomb of two levels more
//!   takes about as long): Python hung on an alias bomb. A node is one
//!   the representer makes: the root, every item, every key and value of a mapping, a set's
//!   member and its null, and a pair's list, key and value.
//! - So is a tree under that many nodes whose text would run to gigabytes: one long string under
//!   aliases is written once for each (the audit's finding; the limit on the text written is for
//!   the coordinator to rule, these tests only ask that 100 MB be refused and 1 MB written).
//!
//! Left out: a mapping whose key is a collection (no Python dict holds one), and ints past 4300
//! digits (Python's `str()` refuses them).

mod scaling_support;

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::{FixedOffset, NaiveDate};
use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::pydatetime::PyDateTime;
use vt_api::pyyaml::Value;
use vt_api::pyyaml::emit::{DEFAULT_WIDTH, EmitError, MAX_EMIT_NODES, safe_dump};
use vt_api::pyyaml::value::SHARED_NAN;

const GOLDEN_TEXT: &str = include_str!("golden/frontmatter.json");

/// The bounded-time tests' budget.
const BUDGET: Duration = Duration::from_secs(1);

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 30;

// ---------------------------------------------------------------- the golden

/// The parts of the golden this file reads; `tests/frontmatter.rs` reads the rest.
#[derive(Deserialize)]
struct Golden {
    versions: Versions,
    widths: [usize; 2],
    narrow: Vec<usize>,
    dump: DumpSections,
    other_widths: Vec<NarrowCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    python: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DumpSections {
    types: Vec<DumpCase>,
    strings: Vec<DumpCase>,
    keys: Vec<DumpCase>,
    collections: Vec<DumpCase>,
    tagged: Vec<DumpCase>,
    fuzz: Vec<DumpCase>,
}

/// A value, and Python's text at width 80, then at 1000 (`None` when the same).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DumpCase {
    name: String,
    value: Json,
    dumped: (String, Option<String>),
}

/// A value, and Python's text at each of the golden's `narrow` widths.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NarrowCase {
    name: String,
    value: Json,
    dumped: Vec<String>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- values from the golden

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
            tagged_value(tag, inner)
        }
        Json::Number(_) => panic!("the golden holds an untagged number: {json}"),
    }
}

fn tagged_value(tag: &str, inner: &Json) -> Value {
    match tag {
        "int" => Value::Int(text_in(inner).to_owned()),
        "float" => {
            let repr = text_in(inner);
            Value::Float(
                repr.parse()
                    .unwrap_or_else(|_| panic!("the golden's float {repr:?} parses")),
            )
        }
        "date" => Value::Date(date_of(inner)),
        "datetime" => Value::DateTime(datetime_of(inner)),
        "map" => Value::Map(Arc::new(pairs_of(inner))),
        "pairs" => Value::Pairs(Arc::new(pairs_of(inner))),
        "set" => Value::Set(Arc::new(items_of(inner))),
        "binary" => Value::Binary(bytes_of(text_in(inner))),
        _ => panic!("the golden holds a value this file does not build: {tag} {inner}"),
    }
}

fn text_in(json: &Json) -> &str {
    json.as_str()
        .unwrap_or_else(|| panic!("the golden holds no text: {json}"))
}

fn items_of(json: &Json) -> Vec<Value> {
    let Some(items) = json.as_array() else {
        panic!("the golden holds no items: {json}");
    };
    items.iter().map(value_of).collect()
}

/// The bytes of a hex text.
fn bytes_of(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| {
            hex.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .unwrap_or_else(|| panic!("the golden's hex {hex:?} is bytes"))
        })
        .collect()
}

fn pairs_of(json: &Json) -> Vec<(Value, Value)> {
    let Some(entries) = json.as_array() else {
        panic!("the golden holds no entries: {json}");
    };
    entries
        .iter()
        .map(|entry| (value_of(&entry[0]), value_of(&entry[1])))
        .collect()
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

// ---------------------------------------------------------------- helpers

/// The start of a text, for the messages.
fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(80).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

fn dumped(value: &Value, width: usize) -> Result<String, EmitError> {
    safe_dump(value, width)
}

/// What differs between Rust's dump at `width` and Python's text.
fn dump_differs(value: &Value, width: usize, expected: &str) -> Option<String> {
    match dumped(value, width) {
        Ok(text) if text == expected => None,
        Ok(text) => Some(format!(
            "at width {width}, wrote\n    {text:?}\n  where Python wrote\n    {expected:?}"
        )),
        Err(error) => Some(format!(
            "at width {width}, refused ({error:?}) where Python wrote\n    {expected:?}"
        )),
    }
}

/// Every failure, listed, with the count: the test fails when there is one.
fn report(wrong: Vec<String>, total: usize, what: &str) {
    let count = wrong.len();
    let mut shown = wrong;
    let more = count.saturating_sub(SHOWN);
    shown.truncate(SHOWN);
    if more > 0 {
        shown.push(format!("… and {more} more"));
    }
    assert!(
        count == 0,
        "{count} of {total} {what} differ from PyYAML's safe_dump:\n{}",
        shown.join("\n")
    );
}

fn check_dumps(cases: &[DumpCase], what: &str) {
    assert!(!cases.is_empty(), "the golden holds no {what}");
    let [narrow, wide] = GOLDEN.widths;
    let mut wrong = Vec::new();
    for case in cases {
        let value = value_of(&case.value);
        let (at_narrow, at_wide) = &case.dumped;
        let at_wide = at_wide.as_ref().unwrap_or(at_narrow);
        for (width, expected) in [(narrow, at_narrow), (wide, at_wide)] {
            if let Some(why) = dump_differs(&value, width, expected) {
                wrong.push(format!(
                    "{:?} (the value {}): {why}",
                    case.name,
                    short(&value.repr())
                ));
            }
        }
    }
    report(wrong, cases.len(), what);
}

fn seq(items: Vec<Value>) -> Value {
    Value::Seq(Arc::new(items))
}

fn map(entries: Vec<(Value, Value)>) -> Value {
    Value::Map(Arc::new(entries))
}

fn text(text: &str) -> Value {
    Value::Str(text.to_owned())
}

fn int(digits: &str) -> Value {
    Value::Int(digits.to_owned())
}

// ---------------------------------------------------------------- the golden's sections

#[test]
fn the_golden_is_pyyaml_6_0_3_on_python_3_14_10() {
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
    assert_eq!(GOLDEN.versions.python, "3.14.10");
}

#[test]
fn the_default_width_is_80_and_the_node_limit_100_000() {
    assert_eq!(DEFAULT_WIDTH, 80);
    assert_eq!(MAX_EMIT_NODES, 100_000);
    assert_eq!(GOLDEN.widths, [DEFAULT_WIDTH, 1000]);
}

#[test]
fn every_type_the_api_writes_dumps_as_safe_dump() {
    check_dumps(&GOLDEN.dump.types, "values of every type");
}

#[test]
fn awkward_strings_dump_as_safe_dump() {
    check_dumps(&GOLDEN.dump.strings, "awkward strings");
}

#[test]
fn keys_stop_being_simple_where_pyyaml_counts_128_with_the_tag() {
    check_dumps(&GOLDEN.dump.keys, "keys");
}

#[test]
fn nested_empty_and_long_collections_dump_as_safe_dump() {
    check_dumps(&GOLDEN.dump.collections, "collections");
}

#[test]
fn binary_data_sets_and_pairs_dump_as_safe_dump() {
    check_dumps(&GOLDEN.dump.tagged, "binary data, sets and pairs");
}

#[test]
fn random_values_dump_as_safe_dump() {
    check_dumps(&GOLDEN.dump.fuzz, "random values");
}

#[test]
fn narrow_widths_fold_as_pyyaml_and_four_or_less_keep_80() {
    let cases = &GOLDEN.other_widths;
    assert!(!cases.is_empty(), "the golden holds no narrow widths");
    let mut wrong = Vec::new();
    for case in cases {
        assert_eq!(case.dumped.len(), GOLDEN.narrow.len(), "{:?}", case.name);
        let value = value_of(&case.value);
        for (&width, expected) in GOLDEN.narrow.iter().zip(&case.dumped) {
            if let Some(why) = dump_differs(&value, width, expected) {
                wrong.push(format!("{:?}: {why}", case.name));
            }
        }
    }
    report(wrong, cases.len(), "values at narrow widths");
}

// ---------------------------------------------------------------- aliases are ignored

/// The golden's case of that name.
fn collection_case(name: &str) -> &'static DumpCase {
    GOLDEN
        .dump
        .collections
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("the golden holds no collection named {name:?}"))
}

#[test]
fn a_value_shared_through_one_arc_is_written_in_full_each_time() {
    // `{"a": shared, "b": shared, "c": [shared, shared]}`, one Python list under four names:
    // `ignore_aliases` writes it four times, never `&id001` and `*id001`.
    let shared = seq(vec![
        int("1"),
        text("two"),
        map(vec![(text("three"), int("3"))]),
    ]);
    let value = map(vec![
        (text("a"), shared.clone()),
        (text("b"), shared.clone()),
        (text("c"), seq(vec![shared.clone(), shared])),
    ]);
    let case = collection_case("one list written twice");
    assert!(
        case.dumped.0.contains("- three: 3") && !case.dumped.0.contains('&'),
        "the golden's case is the list written in full"
    );
    assert_eq!(
        dumped(&value, DEFAULT_WIDTH),
        Ok(case.dumped.0.clone()),
        "the shared value is written as Python wrote it"
    );
}

#[test]
fn the_shared_nan_dumps_as_any_nan() {
    let shared = Value::Float(f64::from_bits(SHARED_NAN));
    assert_eq!(dumped(&shared, DEFAULT_WIDTH), Ok(".nan\n...\n".to_owned()));
    assert_eq!(
        dumped(&seq(vec![shared, Value::Float(f64::NAN)]), DEFAULT_WIDTH),
        Ok("- .nan\n- .nan\n".to_owned())
    );
}

// ---------------------------------------------------------------- rulings

#[test]
fn a_set_is_written_in_the_order_it_holds_its_members() {
    // Python wrote `{3, 1, 2}` in its hash order, 1, 2, 3; a set read from `!!set {3, 1, 2}`
    // holds its members in file order, and is written so (ruling).
    let members = Value::Set(Arc::new(vec![int("3"), int("1"), int("2")]));
    assert_eq!(
        dumped(&members, DEFAULT_WIDTH),
        Ok("!!set\n3: null\n1: null\n2: null\n".to_owned())
    );
    let words = Value::Set(Arc::new(vec![text("b"), text("a")]));
    assert_eq!(
        dumped(&map(vec![(text("k"), words)]), DEFAULT_WIDTH),
        Ok("k: !!set\n  b: null\n  a: null\n".to_owned())
    );
}

/// `value` at the root, as a mapping's value and key, as an item, three levels down, as a set's
/// member and in a pair.
fn placed(value: &Value) -> Vec<(&'static str, Value)> {
    vec![
        ("at the root", value.clone()),
        ("as a value", map(vec![(text("k"), value.clone())])),
        ("as a key", map(vec![(value.clone(), text("v"))])),
        ("as an item", seq(vec![int("1"), value.clone()])),
        (
            "three levels down",
            map(vec![
                (text("a"), int("1")),
                (
                    text("b"),
                    seq(vec![map(vec![(text("c"), seq(vec![value.clone()]))])]),
                ),
            ]),
        ),
        (
            "in a set",
            Value::Set(Arc::new(vec![int("1"), value.clone()])),
        ),
        (
            "in a pair",
            Value::Pairs(Arc::new(vec![(text("k"), value.clone())])),
        ),
    ]
}

#[test]
fn a_value_holding_itself_is_unrepresentable_wherever_it_is() {
    let refused = Err(EmitError::Unrepresentable(
        "a value that holds itself".to_owned(),
    ));
    for (name, value) in [
        ("[...]", Value::Recursive),
        ("[[...]]", seq(vec![Value::Recursive])),
    ] {
        for (place, value) in placed(&value) {
            for width in [DEFAULT_WIDTH, 1000] {
                assert_eq!(
                    dumped(&value, width),
                    refused,
                    "{name} {place}, at width {width}"
                );
            }
        }
    }
}

#[test]
fn emit_errors_display_as_ruled() {
    assert_eq!(
        EmitError::Unrepresentable("a value that holds itself".to_owned()).to_string(),
        "a value that holds itself cannot be written as YAML"
    );
    assert_eq!(
        EmitError::TooLarge.to_string(),
        "the YAML would be too large"
    );
}

// ---------------------------------------------------------------- rulings: the node limit

#[test]
fn a_tree_of_100_000_nodes_dumps_and_one_more_is_too_large() {
    // The root and 99,999 items: 100,000 nodes, written in linear time. From 10,000 nodes to
    // 100,000 a linear dump takes about ten times as long, a quadratic one (a scan of the nodes
    // written for each node) a hundred times.
    scaling_support::assert_grows_at_most(
        "dumping a list",
        (MAX_EMIT_NODES / 10, MAX_EMIT_NODES),
        scaling_support::LINEAR_TEN_TIMES,
        |nodes| {
            let tree = seq(vec![Value::Null; nodes - 1]);
            let (took, written) = scaling_support::timed(|| dumped(&tree, DEFAULT_WIDTH));
            assert_eq!(
                written,
                Ok("- null\n".repeat(nodes - 1)),
                "{nodes} nodes are written"
            );
            took
        },
    );
    let past_limit = seq(vec![Value::Null; MAX_EMIT_NODES]);
    assert_eq!(
        dumped(&past_limit, DEFAULT_WIDTH),
        Err(EmitError::TooLarge),
        "100,001 nodes are too many"
    );
}

#[test]
fn a_mapping_counts_its_keys_and_values_as_nodes() {
    let entries = |count: usize| -> Vec<(Value, Value)> {
        (0..count)
            .map(|index| (text(&format!("k{index}")), Value::Null))
            .collect()
    };
    // The root and 49,999 keys and values: 99,999 nodes.
    let under = map(entries(49_999));
    let expected = (0..49_999).fold(String::new(), |mut expected, index| {
        let _ = writeln!(expected, "k{index}: null");
        expected
    });
    assert_eq!(dumped(&under, DEFAULT_WIDTH), Ok(expected));
    // The root and 50,000 keys and values: 100,001 nodes.
    assert_eq!(
        dumped(&map(entries(50_000)), DEFAULT_WIDTH),
        Err(EmitError::TooLarge)
    );
}

#[test]
fn a_set_counts_each_member_and_its_null_as_nodes() {
    let members = |count: usize| -> Value {
        Value::Set(Arc::new(
            (0..count).map(|index| int(&index.to_string())).collect(),
        ))
    };
    // The set and 49,999 members with their nulls: 99,999 nodes.
    let expected = (0..49_999).fold(String::from("!!set\n"), |mut expected, index| {
        let _ = writeln!(expected, "{index}: null");
        expected
    });
    assert_eq!(dumped(&members(49_999), DEFAULT_WIDTH), Ok(expected));
    // 1 + 2 * 50,000 = 100,001 nodes.
    assert_eq!(
        dumped(&members(50_000), DEFAULT_WIDTH),
        Err(EmitError::TooLarge)
    );
}

#[test]
fn a_pair_counts_its_list_key_and_value_as_nodes() {
    let pairs =
        |count: usize| -> Value { Value::Pairs(Arc::new(vec![(text("k"), Value::Null); count])) };
    // The list and 33,333 pairs of three: 100,000 nodes.
    assert_eq!(
        dumped(&pairs(33_333), DEFAULT_WIDTH),
        Ok("- - k\n  - null\n".repeat(33_333))
    );
    // 1 + 3 * 33,334 = 100,003 nodes.
    assert_eq!(
        dumped(&pairs(33_334), DEFAULT_WIDTH),
        Err(EmitError::TooLarge)
    );
}

#[test]
fn shared_values_count_once_per_place_they_are_written() {
    // 50,001 distinct nodes, but the list is written twice: 1 + 2 * 50,001 nodes.
    let half = seq(vec![Value::Null; 50_000]);
    assert_eq!(
        dumped(&seq(vec![half.clone(), half]), DEFAULT_WIDTH),
        Err(EmitError::TooLarge)
    );
}

/// `levels` lists, each of nine of the one below, sharing it as an alias does: 9^levels
/// strings once expanded.
fn alias_bomb(levels: usize) -> Value {
    let mut value = seq(vec![text("lol"); 9]);
    for _ in 1..levels {
        value = seq(vec![value; 9]);
    }
    value
}

#[test]
fn an_alias_bomb_is_too_large_in_bounded_time() {
    // Python hung on it. Seven levels and nine are both past the node limit: refusing either
    // takes about as long, where expanding nine takes 81 times as long as seven.
    for place in ["at the root", "as a value", "after other keys"] {
        scaling_support::assert_grows_at_most(
            &format!("the bomb {place}"),
            (7, 9),
            scaling_support::BOUNDED,
            |levels| {
                let bomb = alias_bomb(levels);
                let value = match place {
                    "at the root" => bomb,
                    "as a value" => map(vec![(text("bomb"), bomb)]),
                    _ => map(vec![(text("type"), text("session")), (text("bomb"), bomb)]),
                };
                let (took, outcome) = scaling_support::timed(|| dumped(&value, DEFAULT_WIDTH));
                assert_eq!(outcome, Err(EmitError::TooLarge), "the bomb {place}");
                took
            },
        );
    }
}

/// Ten thousand aliases of one string of 10,000 characters, in four levels of ten: 11,111
/// nodes, but 100 MB of YAML once written.
fn long_string_under_aliases() -> Value {
    let mut value = seq(vec![text(&"x".repeat(10_000)); 10]);
    for _ in 1..4 {
        value = seq(vec![value; 10]);
    }
    value
}

#[test]
fn a_long_string_written_ten_thousand_times_is_too_large_within_a_second() {
    let value = long_string_under_aliases();
    for (place, value) in [
        ("at the root", value.clone()),
        ("as a value", map(vec![(text("d"), value)])),
    ] {
        let started = Instant::now();
        let outcome = dumped(&value, DEFAULT_WIDTH).map(|written| written.len());
        let elapsed = started.elapsed();
        assert_eq!(
            outcome,
            Err(EmitError::TooLarge),
            "{place}: 100 MB of YAML is too large"
        );
        assert!(elapsed < BUDGET, "{place}: took {elapsed:?}");
    }
}

#[test]
fn a_value_of_a_million_characters_is_still_written() {
    // The most text a note can hold (`FileWrite.text`), as one value: Python wrote it.
    let value = map(vec![(text("k"), text(&"word ".repeat(200_000)))]);
    let written = dumped(&value, DEFAULT_WIDTH).expect("a million characters are written");
    assert!(written.len() > 1_000_000, "{} bytes", written.len());
    assert!(written.starts_with("k: 'word word"), "{}", short(&written));
}
