//! Exercise files (`vt_api::domain::notebook::exercises`), as the Python api's
//! `domain/notebook/exercises.py` writes and reads them, and the worker's `_SET_HEADING`
//! (`set_numbers`).
//!
//! The first tests translate `tests/unit/test_notebook_exercises.py` and keep its names (without
//! `test_`). Python built `ExerciseItem`s directly; here a set is read from its JSON by
//! `ExerciseSet::from_value`, as the worker reads the model's answer, and an item is checked
//! inside a set. Python's `Verdict` dataclass is `ExerciseVerdict`.
//!
//! The rest compare with `tests/golden/teacher_notebook.json`, recorded by
//! `tests/golden/record_teacher_notebook.py`: `ExerciseSet`'s lax outcomes (the value, or every
//! problem's `loc`, `type` and `msg`), `append_set`, `filled_items` and `write_verdicts` over
//! hand-edited files (CRLF, CR, NEL, LS and PS line ends, renumbered and renamed sets, answers
//! typed around the blank, verdicts already there), `answer_matches`, and the worker's
//! `_SET_HEADING.findall`.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - A prompt is made one line (`" ".join(prompt.split())`, Python's white space) and every run
//!   of three underscores or more becomes `____`; anything but one blank is refused.
//! - Lines are Python's `splitlines`: NEL, LS, PS, `\x0b`, `\x0c` and `\x1c`–`\x1e` end a line,
//!   and only `\r` and `\n` are stripped from a heading, so a heading ending in NEL names no set.
//! - `answer_matches` compares `casefold()`ed answers, white space collapsed, final `.!? `
//!   stripped.
//! - `_SET_HEADING` is `^## Set (\d+)\b` with `re.MULTILINE`: a line starts after `\n` only.
//!
//! The rulings pinned here, not Python's behaviour:
//! - `set_numbers` skips a heading whose number is not ASCII digits (Python's `\d` and `int()`
//!   read `٣` and `５`), or does not fit an `i64`.
//! - A record `.tutor/state.json` holds by hand, which `ExerciseItemRecord` accepts, is read
//!   leniently: a prompt without `____` makes its item one that is never filled (Python's
//!   `_answer` raised `ValueError: not enough values to unpack (expected 2, got 1)`), and a
//!   record without answers gets `   ✓` or `   ✗ : <why>` (Python's `write_verdicts` raised
//!   `IndexError: list index out of range`, right or wrong). In Python every Notes pass and check
//!   job then failed until the record was fixed.

use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use vt_api::domain::notebook::exercises::{
    BLANK, ExerciseSet, ExerciseVerdict, FilledItem, VERDICT_RIGHT, VERDICT_WRONG, answer_matches,
    append_set, filled_items, set_numbers, write_verdicts,
};
use vt_api::domain::notebook::frontmatter::split_front_matter;
use vt_api::domain::notebook::state::ExerciseItemRecord;
use vt_api::pyyaml::Value;
use vt_contracts::library::Verdict;
use vt_contracts::validate::{Issue, Loc};

const GOLDEN_TEXT: &str = include_str!("golden/teacher_notebook.json");

const KEY: &str = "past-simple-irregular";
const PATH: &str = "exercises/past-simple-irregular.md";

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 20;

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
struct Golden {
    versions: Versions,
    answers: Answers,
    append_set: Vec<AppendCase>,
    filled_items: Vec<FilledCase>,
    write_verdicts: Vec<VerdictsCase>,
    answer_matches: Vec<MatchCase>,
    set_headings: Vec<HeadingCase>,
}

#[derive(Deserialize)]
struct Versions {
    python: String,
    pydantic: String,
}

#[derive(Deserialize)]
#[allow(non_snake_case)] // the models' names
struct Answers {
    ExerciseSet: Vec<AnswerCase>,
}

/// A JSON input and `model_validate`'s outcome.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerCase {
    input: String,
    /// `model_dump(mode="json")`.
    value: Option<Json>,
    /// `[loc, type, msg]` per problem.
    errors: Option<Vec<(Vec<Json>, String, String)>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendCase {
    name: String,
    key: String,
    text: Option<String>,
    set: Json,
    set_number: i64,
    today: [i32; 3],
    result: String,
    records: Vec<Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilledCase {
    name: String,
    text: String,
    records: Vec<Json>,
    /// `[record id, answer]`.
    filled: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerdictsCase {
    name: String,
    text: String,
    /// `[record, answer, item id, correct, explanation]`.
    verdicts: Vec<(Json, String, String, bool, String)>,
    result: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchCase {
    answer: String,
    accepted: Vec<String>,
    matches: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadingCase {
    text: String,
    /// What `_SET_HEADING.findall` matched: the digits.
    found: Vec<String>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- helpers

/// A JSON value as the answers' `Value`, as `json.loads` makes it.
fn value_of(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) if number.is_i64() || number.is_u64() => {
            Value::Int(number.to_string())
        }
        Json::Number(number) => Value::Float(number.as_f64().unwrap_or(f64::NAN)),
        Json::String(text) => Value::Str(text.clone()),
        Json::Array(items) => Value::Seq(Arc::new(items.iter().map(value_of).collect())),
        Json::Object(entries) => Value::Map(Arc::new(
            entries
                .iter()
                .map(|(key, item)| (Value::Str(key.clone()), value_of(item)))
                .collect(),
        )),
    }
}

/// A set the model answered, which must be valid.
fn exercise_set(json: &Json) -> ExerciseSet {
    ExerciseSet::from_value(&value_of(json))
        .unwrap_or_else(|issues| panic!("{json} is refused: {issues:?}"))
}

fn issues_of(issues: &[Issue]) -> Vec<(Vec<Json>, String, String)> {
    issues
        .iter()
        .map(|issue| {
            let loc = issue
                .loc
                .iter()
                .map(|part| match part {
                    Loc::Key(key) => json!(key),
                    Loc::Index(index) => json!(index),
                })
                .collect();
            (loc, issue.kind.clone(), issue.msg.clone())
        })
        .collect()
}

fn set_json(set: &ExerciseSet) -> Json {
    json!({
        "title": set.title,
        "items": set
            .items
            .iter()
            .map(|item| json!({"prompt": item.prompt, "answers": item.answers, "hint": item.hint}))
            .collect::<Vec<_>>(),
    })
}

fn record_of(json: &Json) -> ExerciseItemRecord {
    let text = |key: &str| json[key].as_str().unwrap_or_default().to_owned();
    ExerciseItemRecord {
        id: text("id"),
        path: text("path"),
        set: json["set"].as_i64().unwrap_or_default(),
        number: json["number"].as_i64().unwrap_or_default(),
        prompt: text("prompt"),
        answers: json["answers"]
            .as_array()
            .map(|answers| {
                answers
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        verdict: match json["verdict"].as_str() {
            Some("right") => Some(Verdict::Right),
            Some("wrong") => Some(Verdict::Wrong),
            _ => None,
        },
    }
}

fn record_json(record: &ExerciseItemRecord) -> Json {
    json!({
        "id": record.id,
        "path": record.path,
        "set": record.set,
        "number": record.number,
        "prompt": record.prompt,
        "answers": record.answers,
        "verdict": record.verdict.map(Verdict::as_str),
    })
}

fn date(fields: [i32; 3]) -> NaiveDate {
    NaiveDate::from_ymd_opt(
        fields[0],
        fields[1].unsigned_abs(),
        fields[2].unsigned_abs(),
    )
    .expect("a date")
}

fn today() -> NaiveDate {
    date([2026, 12, 1])
}

fn later() -> NaiveDate {
    date([2026, 12, 3])
}

fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(60).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

fn report(what: &str, total: usize, mut wrong: Vec<String>) {
    let count = wrong.len();
    let more = count.saturating_sub(SHOWN);
    wrong.truncate(SHOWN);
    if more > 0 {
        wrong.push(format!("… and {more} more"));
    }
    assert!(
        count == 0,
        "{count} of {total} {what} differ from Python:\n{}",
        wrong.join("\n")
    );
}

/// `(record id, answer)` of each filled item, to compare.
fn pairs(filled: &[FilledItem]) -> Vec<(String, String)> {
    filled
        .iter()
        .map(|item| (item.record.id.clone(), item.answer.clone()))
        .collect()
}

fn expected(items: &[(&ExerciseItemRecord, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(record, answer)| (record.id.clone(), (*answer).to_owned()))
        .collect()
}

fn verdict(record: &ExerciseItemRecord, correct: bool, explanation: &str) -> ExerciseVerdict {
    ExerciseVerdict {
        item_id: record.id.clone(),
        correct,
        explanation: explanation.to_owned(),
    }
}

/// The filled item and its verdict, for `write_verdicts`.
fn judged(item: &FilledItem, correct: bool, explanation: &str) -> (FilledItem, ExerciseVerdict) {
    let filled = FilledItem {
        record: item.record.clone(),
        answer: item.answer.clone(),
    };
    (filled, verdict(&item.record, correct, explanation))
}

fn items() -> Json {
    json!([
        {"prompt": "Yesterday I ____ (go) to the office.", "answers": ["went"]},
        {"prompt": "Last summer we ____ (go) to the beach.", "answers": ["went"]},
        {"prompt": "She ____ (buy) a new phone last week.", "answers": ["bought"]},
        {"prompt": "They ____ (see) the film twice.", "answers": ["saw"]},
        {"prompt": "I ____ (not / sleep) well last night.", "answers": ["didn't sleep", "did not sleep"]},
    ])
}

fn set() -> ExerciseSet {
    exercise_set(&json!({"title": "Past simple: irregular verbs", "items": items()}))
}

const ITEM_LINES: &str = "1. Yesterday I ____ (go) to the office.\n   > [!success]- Solution\n   > went\n\
    2. Last summer we ____ (go) to the beach.\n   > [!success]- Solution\n   > went\n\
    3. She ____ (buy) a new phone last week.\n   > [!success]- Solution\n   > bought\n\
    4. They ____ (see) the film twice.\n   > [!success]- Solution\n   > saw\n\
    5. I ____ (not / sleep) well last night.\n   > [!success]- Solution\n   > didn't sleep / did not sleep\n";

fn set_1() -> String {
    format!("\n## Set 1 · 2026-12-01\n\n{ITEM_LINES}")
}

fn set_2() -> String {
    format!("\n## Set 2 · 2026-12-03\n\n{ITEM_LINES}")
}

const ITEM_1: &str = "1. Yesterday I ____ (go) to the office.\n";
const ITEM_1_WENT: &str = "1. Yesterday I went (go) to the office.\n";
const ITEM_2: &str = "2. Last summer we ____ (go) to the beach.\n";
const ITEM_2_GOED: &str = "2. Last summer we goed (go) to the beach.\n";
const ITEM_3: &str = "3. She ____ (buy) a new phone last week.\n";
const ITEM_3_REWRITTEN: &str = "3. She bought a new phone.\n";
const LAST_ITEM: &str = "5. I ____ (not / sleep) well last night.\n   > [!success]- Solution\n   > didn't sleep / did not sleep\n";

/// `_record(set, number)`: item `number` of `items()` in set `set`.
fn record(set: i64, number: i64) -> ExerciseItemRecord {
    let item = &items()[usize::try_from(number - 1).unwrap_or(0)];
    ExerciseItemRecord {
        id: format!("{KEY}/{set}/{number}"),
        path: PATH.to_owned(),
        set,
        number,
        prompt: item["prompt"].as_str().unwrap_or_default().to_owned(),
        answers: item["answers"]
            .as_array()
            .map(|answers| {
                answers
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        verdict: None,
    }
}

fn first_set() -> (String, Vec<ExerciseItemRecord>) {
    append_set(None, KEY, &set(), 1, today())
}

/// The learner answered item 1 (right) and item 2 (wrong), and rewrote item 3.
fn filled_in(text: &str) -> String {
    text.replacen(ITEM_1, ITEM_1_WENT, 1)
        .replacen(ITEM_2, ITEM_2_GOED, 1)
        .replacen(ITEM_3, ITEM_3_REWRITTEN, 1)
}

fn split(text: &str) -> (Vec<(String, Value)>, String) {
    match split_front_matter(text) {
        Ok((meta, body)) => (meta, body.to_owned()),
        Err(error) => panic!("{:?}: {error}", short(text)),
    }
}

fn get<'a>(meta: &'a [(String, Value)], key: &str) -> &'a Value {
    meta.iter()
        .find(|(name, _)| name == key)
        .map_or_else(|| panic!("no key {key}"), |(_, value)| value)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|&item| item.to_owned()).collect()
}

// ---------------------------------------------------------------- the set the model returns

#[test]
fn blank_is_four_underscores() {
    assert_eq!(BLANK, "____");
    assert_eq!(VERDICT_RIGHT, "✓");
    assert_eq!(VERDICT_WRONG, "✗");
}

fn with_fifth(prompt: &Json, answers: &Json) -> Json {
    let mut all = items().as_array().cloned().unwrap_or_default();
    all.truncate(4);
    all.push(json!({"prompt": prompt, "answers": answers}));
    json!({"title": "Past simple", "items": all})
}

#[test]
fn exercise_set_requires_one_blank() {
    for prompt in [
        "Yesterday I went to the office.",
        "Yesterday I ____ to the ____.",
    ] {
        let refused =
            ExerciseSet::from_value(&value_of(&with_fifth(&json!(prompt), &json!(["went"]))));
        let issues = refused
            .err()
            .unwrap_or_else(|| panic!("{prompt:?} is read"));
        assert_eq!(
            issues_of(&issues),
            [(
                vec![json!("items"), json!(4), json!("prompt")],
                "value_error".to_owned(),
                "Value error, the prompt must contain exactly one blank (____)".to_owned()
            )],
            "{prompt:?}"
        );
    }
}

fn numbered(count: usize) -> Json {
    let all: Vec<Json> = (0..count)
        .map(|i| json!({"prompt": format!("Item {i}: I ____ (go)."), "answers": ["went"]}))
        .collect();
    json!({"title": "Past simple", "items": all})
}

#[test]
fn exercise_set_has_5_to_10_items() {
    for count in [4, 11] {
        assert!(
            ExerciseSet::from_value(&value_of(&numbered(count))).is_err(),
            "{count}"
        );
    }
}

#[test]
fn exercise_set_of_5_or_10_items_is_valid() {
    for count in [5, 10] {
        assert_eq!(exercise_set(&numbered(count)).items.len(), count);
    }
}

#[test]
fn exercise_item_needs_an_answer() {
    let refused = ExerciseSet::from_value(&value_of(&with_fifth(
        &json!("Yesterday I ____ (go) to the office."),
        &json!([]),
    )));
    assert!(refused.is_err());
    let mut all = items().as_array().cloned().unwrap_or_default();
    all[0]["hint"] = json!("go → went");
    let hinted = exercise_set(&json!({"title": "T", "items": all}));
    assert_eq!(hinted.items[0].hint.as_deref(), Some("go → went"));
}

// ---------------------------------------------------------------- writing a set

#[test]
fn append_set_and_records() {
    let (text, records) = first_set();
    let (meta, body) = split(&text);
    let keys: Vec<&str> = meta.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["type", "key", "title", "created"]);
    assert_eq!(get(&meta, "type").py_str(), "exercises");
    assert_eq!(get(&meta, "key").py_str(), KEY);
    assert_eq!(get(&meta, "title").py_str(), "Past simple: irregular verbs");
    assert_eq!(get(&meta, "created").py_str(), "2026-12-01");
    assert!(
        body.trim_start_matches('\n')
            .starts_with("# Past simple: irregular verbs\n")
    );
    assert!(body.ends_with(&set_1()));
    assert_eq!(body.matches("## Set ").count(), 1);
    assert_eq!(body.matches("   > [!success]- Solution\n").count(), 5);
    let ids: Vec<&str> = records.iter().map(|record| record.id.as_str()).collect();
    assert_eq!(
        ids,
        (1..=5).map(|i| format!("{KEY}/1/{i}")).collect::<Vec<_>>()
    );
    assert_eq!(
        records,
        (1..=5).map(|number| record(1, number)).collect::<Vec<_>>()
    );

    let (second, more) = append_set(Some(&text), KEY, &set(), 2, later());
    assert_eq!(second, format!("{text}{}", set_2()));
    assert_eq!(
        more,
        (1..=5).map(|number| record(2, number)).collect::<Vec<_>>()
    );
}

#[test]
fn append_set_records_are_unanswered() {
    let (_, records) = first_set();
    assert!(records.iter().all(|record| record.verdict.is_none()));
    assert!(records.iter().all(|record| record.path == PATH));
    assert_eq!(records[4].answers, ["didn't sleep", "did not sleep"]);
}

#[test]
fn append_set_appends_to_a_learners_file() {
    let learners = "---\ntype: exercises\nmine: true\n---\n\n# My verbs\n\nNotes of my own.\n";
    let (text, _) = append_set(Some(learners), KEY, &set(), 3, today());
    assert_eq!(
        text,
        format!("{learners}\n## Set 3 · 2026-12-01\n\n{ITEM_LINES}")
    );
}

#[test]
fn append_set_keeps_model_text_out_of_the_yaml() {
    let hostile =
        exercise_set(&json!({"title": "Verbs\n---\ntype: guide\nevil: true", "items": items()}));
    let (text, _) = append_set(None, KEY, &hostile, 1, today());
    let (meta, _) = split(&text);
    assert_eq!(get(&meta, "type").py_str(), "exercises");
    assert_eq!(
        get(&meta, "title").py_str(),
        "Verbs\n---\ntype: guide\nevil: true"
    );
    assert!(!meta.iter().any(|(key, _)| key == "evil"));
}

// ---------------------------------------------------------------- checking answers

#[test]
fn answer_matches_normalises() {
    for (answer, accepted) in [
        (" Went. ", vec!["went"]),
        ("went", vec!["Went."]),
        ("WENT!", vec!["went"]),
        ("went?", vec!["went"]),
        ("went . ", vec!["went"]),
        ("  didn't   sleep ", vec!["didn't sleep", "did not sleep"]),
        ("Did not\tsleep", vec!["didn't sleep", "did not sleep"]),
        ("STRASSE", vec!["straße"]),
    ] {
        assert!(answer_matches(answer, &strings(&accepted)), "{answer:?}");
    }
}

#[test]
fn answer_matches_rejects_other_answers() {
    for answer in ["go", "goed", "wen t", "went home"] {
        assert!(!answer_matches(answer, &strings(&["went"])), "{answer:?}");
    }
}

#[test]
fn filled_items_and_verdicts() {
    let (text, records) = first_set();
    let filled_text = filled_in(&text);
    let filled = filled_items(&filled_text, &records);
    assert_eq!(
        pairs(&filled),
        expected(&[(&records[0], "went"), (&records[1], "goed")])
    );

    let written = write_verdicts(
        &filled_text,
        &[
            judged(&filled[0], true, "Irregular past of go."),
            judged(&filled[1], false, "irregular past of go"),
        ],
    );
    assert_eq!(
        written,
        filled_text
            .replacen(ITEM_1_WENT, &format!("{ITEM_1_WENT}   ✓\n"), 1)
            .replacen(
                ITEM_2_GOED,
                &format!("{ITEM_2_GOED}   ✗ went: irregular past of go\n"),
                1
            )
    );
    assert!(
        written
            .contains("1. Yesterday I went (go) to the office.\n   ✓\n   > [!success]- Solution\n")
    );
}

#[test]
fn filled_items_of_an_untouched_set_is_empty() {
    let (text, records) = first_set();
    assert_eq!(filled_items(&text, &records).len(), 0);
}

#[test]
fn filled_items_skips_items_with_a_verdict() {
    let (text, records) = first_set();
    let mut checked = records.clone();
    checked[0].verdict = Some(Verdict::Right);
    assert_eq!(
        pairs(&filled_items(&filled_in(&text), &checked)),
        expected(&[(&records[1], "goed")])
    );
}

#[test]
fn filled_items_finds_the_item_in_its_own_set() {
    let (first, records_1) = first_set();
    let (both, records_2) = append_set(Some(&first), KEY, &set(), 2, later());
    let at = both.find("## Set 2").expect("set 2");
    let filled_text = format!(
        "{}{}",
        &both[..at],
        both[at..].replacen(ITEM_1, ITEM_1_WENT, 1)
    );
    let all = [records_1, records_2.clone()].concat();
    let filled = filled_items(&filled_text, &all);
    assert_eq!(pairs(&filled), expected(&[(&records_2[0], "went")]));
    let written = write_verdicts(&filled_text, &[judged(&filled[0], true, "")]);
    assert_eq!(
        written,
        format!(
            "{}{}",
            &both[..at],
            both[at..].replacen(ITEM_1, &format!("{ITEM_1_WENT}   ✓\n"), 1)
        )
    );
}

#[test]
fn filled_items_skips_an_item_whose_set_is_gone() {
    let (text, records) = first_set();
    let no_heading = filled_in(&text).replacen("## Set 1 · 2026-12-01\n", "", 1);
    assert_eq!(filled_items(&no_heading, &records).len(), 0);
}

// ---------------------------------------------------------------- audit: what the model returns

#[test]
fn append_set_does_not_write_hints_yet() {
    let mut all = items().as_array().cloned().unwrap_or_default();
    all[0]["hint"] = json!("go → went");
    let hinted = exercise_set(&json!({"title": "Past simple: irregular verbs", "items": all}));
    let (text, records) = append_set(None, KEY, &hinted, 1, today());
    assert!(!text.contains("go → went"));
    assert!(text.ends_with(&set_1()));
    assert_eq!(records[0].prompt, "Yesterday I ____ (go) to the office.");
}

/// `re.sub(r"_{4,}", "went", text, count=1)`.
fn fill_first_blank(text: &str) -> String {
    let start = text.find("____").expect("a blank");
    let end = start + text[start..].bytes().take_while(|&b| b == b'_').count();
    format!("{}went{}", &text[..start], &text[end..])
}

#[test]
fn every_item_a_set_accepts_can_be_checked() {
    for prompt in [
        "Yesterday I _____ (go) to the office.",
        "Yesterday I ______ (go) to the office.",
        "A: Where did you go yesterday?\nB: I ____ (go) to the office.",
        "Yesterday I ____ (go)\u{2028}to the office.",
    ] {
        let mut all = items().as_array().cloned().unwrap_or_default();
        all[0] = json!({"prompt": prompt, "answers": ["went"]});
        let Ok(exercises) =
            ExerciseSet::from_value(&value_of(&json!({"title": "Past simple", "items": all})))
        else {
            continue;
        };
        let (text, records) = append_set(None, KEY, &exercises, 1, today());
        let filled = filled_items(&fill_first_blank(&text), &records);
        let found: Vec<(i64, &str)> = filled
            .iter()
            .map(|item| (item.record.number, item.answer.as_str()))
            .collect();
        assert_eq!(found, [(1, "went")], "{prompt:?}");
    }
}

// ---------------------------------------------------------------- audit: the learner's file

#[test]
fn filled_items_skips_a_line_with_another_beginning_or_end() {
    let (text, records) = first_set();
    let edited = text
        .replacen(ITEM_1, "1. Today we really went (go) to the office.\n", 1)
        .replacen(
            ITEM_2,
            "2. Last summer we went (go) to the beach with friends.\n",
            1,
        );
    assert_eq!(filled_items(&edited, &records).len(), 0);
}

#[test]
fn filled_items_skips_an_item_whose_hint_the_learner_removed() {
    let (text, records) = first_set();
    let edited = text.replacen(ITEM_1, "1. Yesterday I went to the office.\n", 1);
    assert_eq!(filled_items(&edited, &records).len(), 0);
}

#[test]
fn filled_items_tolerates_blank_lines_and_spacing() {
    let (text, records) = first_set();
    let edited = text.replacen(
        ITEM_1,
        "\n\n1.  Yesterday I   went   (go) to the office.  \n\n",
        1,
    );
    let filled = filled_items(&edited, &records);
    assert_eq!(pairs(&filled), expected(&[(&records[0], "went")]));
    let written = write_verdicts(&edited, &[judged(&filled[0], true, "")]);
    assert!(written.contains("1.  Yesterday I   went   (go) to the office.  \n   ✓\n\n"));
}

#[test]
fn filled_items_and_verdicts_on_a_crlf_file() {
    let (text, records) = first_set();
    let crlf = filled_in(&text).replace('\n', "\r\n");
    let filled = filled_items(&crlf, &records);
    assert_eq!(
        pairs(&filled),
        expected(&[(&records[0], "went"), (&records[1], "goed")])
    );
    let written = write_verdicts(
        &crlf,
        &[
            judged(&filled[0], true, ""),
            judged(&filled[1], false, "irregular past of go"),
        ],
    );
    let lines: Vec<&str> = written.lines().collect();
    let one = lines
        .iter()
        .position(|line| *line == ITEM_1_WENT.trim_end())
        .expect("item 1");
    let two = lines
        .iter()
        .position(|line| *line == ITEM_2_GOED.trim_end())
        .expect("item 2");
    assert_eq!(
        lines[one + 1..one + 3],
        ["   ✓", "   > [!success]- Solution"]
    );
    assert_eq!(
        lines[two + 1..two + 3],
        [
            "   ✗ went: irregular past of go",
            "   > [!success]- Solution"
        ]
    );
    assert_eq!(lines.len(), crlf.lines().count() + 2);
}

#[test]
fn filled_items_follows_a_renamed_set_heading() {
    let (text, records) = first_set();
    let renamed = filled_in(&text).replace("## Set 1 · 2026-12-01", "## Set 1 — past tense, done!");
    assert_eq!(
        pairs(&filled_items(&renamed, &records)),
        expected(&[(&records[0], "went"), (&records[1], "goed")])
    );
}

#[test]
fn set_1_is_not_set_10() {
    let (first, records_1) = first_set();
    let (both, records_10) = append_set(Some(&first), KEY, &set(), 10, later());
    let at = both.find("## Set 10").expect("set 10");
    let filled_text = format!(
        "{}{}",
        &both[..at],
        both[at..].replacen(ITEM_1, ITEM_1_WENT, 1)
    );
    let all = [records_1, records_10.clone()].concat();
    let filled = filled_items(&filled_text, &all);
    assert_eq!(pairs(&filled), expected(&[(&records_10[0], "went")]));
    let written = write_verdicts(&filled_text, &[judged(&filled[0], true, "")]);
    assert_eq!(
        written,
        format!(
            "{}{}",
            &both[..at],
            both[at..].replacen(ITEM_1, &format!("{ITEM_1_WENT}   ✓\n"), 1)
        )
    );
}

#[test]
fn verdicts_land_in_their_own_set_even_when_the_learner_moved_the_sets() {
    let (first, records_1) = first_set();
    let (both, records_2) = append_set(Some(&first), KEY, &set(), 2, later());
    let one = both.find("\n## Set 1").expect("set 1");
    let two = both.find("\n## Set 2").expect("set 2");
    let (head, set_1, set_2) = (&both[..one], &both[one..two], &both[two..]);
    let goed = "1. Yesterday I goed (go) to the office.\n";
    let moved = format!(
        "{head}{}{}",
        set_2.replacen(ITEM_1, goed, 1),
        set_1.replacen(ITEM_1, ITEM_1_WENT, 1)
    );
    let all = [records_1.clone(), records_2.clone()].concat();
    let filled = filled_items(&moved, &all);
    assert_eq!(
        pairs(&filled),
        expected(&[(&records_1[0], "went"), (&records_2[0], "goed")])
    );
    let written = write_verdicts(
        &moved,
        &[
            judged(&filled[0], true, ""),
            judged(&filled[1], false, "irregular past of go"),
        ],
    );
    assert_eq!(
        written,
        format!(
            "{head}{}{}",
            set_2.replacen(
                ITEM_1,
                &format!("{goed}   ✗ went: irregular past of go\n"),
                1
            ),
            set_1.replacen(ITEM_1, &format!("{ITEM_1_WENT}   ✓\n"), 1)
        )
    );
}

#[test]
fn two_lines_with_the_same_number_use_the_first() {
    let (text, records) = first_set();
    let answered_first = text.replacen(ITEM_1, &format!("{ITEM_1_WENT}{ITEM_1}"), 1);
    let filled = filled_items(&answered_first, &records);
    assert_eq!(pairs(&filled), expected(&[(&records[0], "went")]));
    let written = write_verdicts(&answered_first, &[judged(&filled[0], true, "")]);
    assert!(written.contains(&format!("{ITEM_1_WENT}   ✓\n{ITEM_1}")));

    let answered_copy = text.replacen(ITEM_1, &format!("{ITEM_1}{ITEM_1_WENT}"), 1);
    assert_eq!(filled_items(&answered_copy, &records).len(), 0);
}

#[test]
fn write_verdicts_skips_an_item_it_cannot_find() {
    let (text, records) = first_set();
    let filled = filled_items(&filled_in(&text), &records);
    let no_heading = filled_in(&text).replacen("## Set 1 · 2026-12-01\n", "", 1);
    assert_eq!(
        write_verdicts(&no_heading, &[judged(&filled[0], true, "")]),
        no_heading
    );
}

fn without_last_item(text: &str) -> String {
    text.strip_suffix(LAST_ITEM)
        .expect("the last item")
        .to_owned()
}

#[test]
fn write_verdicts_on_a_last_line_without_a_newline() {
    let (text, records) = first_set();
    let last = format!(
        "{}5. I didn't sleep (not / sleep) well last night.",
        without_last_item(&text)
    );
    let filled = filled_items(&last, &records);
    assert_eq!(pairs(&filled), expected(&[(&records[4], "didn't sleep")]));
    assert_eq!(
        write_verdicts(&last, &[judged(&filled[0], true, "")]),
        format!("{last}\n   ✓\n")
    );
}

#[test]
fn write_verdicts_keeps_a_multi_line_explanation_on_one_line() {
    let (text, records) = first_set();
    let answered = text.replacen(ITEM_1, "1. Yesterday I goed (go) to the office.\n", 1);
    let filled = filled_items(&answered, &records);
    let written = write_verdicts(
        &answered,
        &[judged(
            &filled[0],
            false,
            "Go is irregular.\n2. Its past is went.",
        )],
    );
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), answered.lines().count() + 1);
    let at = lines
        .iter()
        .position(|line| *line == "1. Yesterday I goed (go) to the office.")
        .expect("item 1");
    assert!(lines[at + 1].starts_with("   ✗ went: Go is irregular."));
    assert_eq!(lines[at + 2], "   > [!success]- Solution");
    let later_text = written.replacen(ITEM_2, ITEM_2_GOED, 1);
    assert_eq!(
        pairs(&filled_items(&later_text, &records[1..])),
        expected(&[(&records[1], "goed")])
    );
}

#[test]
fn filled_items_and_verdicts_with_spanish_answers() {
    let spanish = exercise_set(&json!({
        "title": "Pretérito indefinido: verbos irregulares",
        "items": [
            {"prompt": "Ayer yo ____ (ir) al cine.", "answers": ["fui"]},
            {"prompt": "Él ____ (tener) razón.", "answers": ["tuvo"]},
            {"prompt": "¿Dónde ____ (estar) vosotros?", "answers": ["estuvisteis"]},
            {"prompt": "Nosotros ____ (ser) amigos.", "answers": ["fuimos"]},
            {"prompt": "Tú ____ (hacer) eso.", "answers": ["hiciste"]},
        ],
    }));
    let (text, records) = append_set(None, "preterito", &spanish, 1, today());
    let edited = text
        .replacen("Ayer yo ____", "Ayer yo fuí", 1)
        .replacen("Él ____", "Él  TUVO ", 1)
        .replacen("¿Dónde ____", "¿Dónde estuvisteis", 1);
    let filled = filled_items(&edited, &records);
    let found: Vec<(i64, &str)> = filled
        .iter()
        .map(|item| (item.record.number, item.answer.as_str()))
        .collect();
    assert_eq!(found, [(1, "fuí"), (2, "TUVO"), (3, "estuvisteis")]);
    assert!(!answer_matches("fuí", &records[0].answers));
    assert!(answer_matches("TUVO", &records[1].answers));
    let written = write_verdicts(
        &edited,
        &[judged(&filled[0], false, "«fui» no lleva tilde.")],
    );
    assert!(written.contains(
        "1. Ayer yo fuí (ir) al cine.\n   ✗ fui: «fui» no lleva tilde.\n   > [!success]"
    ));
}

#[test]
fn answer_matches_unicode() {
    for (answer, accepted) in [
        ("FUÍ", "fuí"),
        ("\u{a0}went\u{a0}", "went"),
        ("did\u{a0}not sleep!", "did not sleep"),
    ] {
        assert!(answer_matches(answer, &strings(&[accepted])), "{answer:?}");
    }
}

// ---------------------------------------------------------------- the library: never judged twice

#[test]
fn an_item_followed_by_a_verdict_is_not_filled_again() {
    let (text, records) = first_set();
    let filled_text = filled_in(&text);
    let filled = filled_items(&filled_text, &records);
    let written = write_verdicts(
        &filled_text,
        &[
            judged(&filled[0], true, ""),
            judged(&filled[1], false, "irregular past"),
        ],
    );
    assert!(records.iter().all(|record| record.verdict.is_none()));
    assert_eq!(filled_items(&written, &records).len(), 0);
    assert_eq!(
        filled_items(&written.replace('\n', "\r\n"), &records).len(),
        0
    );
}

#[test]
fn only_the_judged_item_is_skipped() {
    let (text, records) = first_set();
    let answered = text.replacen(ITEM_1, ITEM_1_WENT, 1);
    let first = filled_items(&answered, &records);
    assert_eq!(first.len(), 1);
    let judged_text = write_verdicts(&answered, &[judged(&first[0], true, "")]);
    let later_text = judged_text.replacen(ITEM_2, ITEM_2_GOED, 1);
    assert_eq!(
        pairs(&filled_items(&later_text, &records)),
        expected(&[(&records[1], "goed")])
    );
}

#[test]
fn a_verdict_written_by_hand_counts_as_judged() {
    let (text, records) = first_set();
    for verdict_line in [
        "✓",
        "   ✓",
        "\t✓ ",
        "      ✗ went: irregular past",
        "✗",
        "   ✓ right!",
    ] {
        let edited = text.replacen(ITEM_1, &format!("{ITEM_1_WENT}{verdict_line}\n"), 1);
        assert_eq!(filled_items(&edited, &records).len(), 0, "{verdict_line:?}");
    }
}

#[test]
fn a_verdict_further_down_does_not_count() {
    let (text, records) = first_set();
    let answered =
        text.replacen(ITEM_1, ITEM_1_WENT, 1)
            .replacen(ITEM_2, &format!("{ITEM_2}   ✓\n"), 1);
    assert_eq!(
        pairs(&filled_items(&answered, &records)),
        expected(&[(&records[0], "went")])
    );
}

#[test]
fn a_verdict_on_the_last_line_without_a_newline_counts() {
    let (text, records) = first_set();
    for verdict_line in ["   ✓", "   ✗ didn't sleep: irregular past"] {
        let last = format!(
            "{}5. I didn't sleep (not / sleep) well last night.\n{verdict_line}",
            without_last_item(&text)
        );
        assert_eq!(filled_items(&last, &records).len(), 0, "{verdict_line:?}");
        assert_eq!(
            filled_items(&last.replace('\n', "\r\n"), &records).len(),
            0,
            "{verdict_line:?}"
        );
    }
}

#[test]
fn a_judged_item_is_not_filled_again_in_a_later_set() {
    let (first, records) = first_set();
    let (text, more) = append_set(Some(&first), KEY, &set(), 2, later());
    let set_1_judged = text.replacen(ITEM_1, &format!("{ITEM_1_WENT}   ✓\n"), 1);
    let both = set_1_judged.replacen(ITEM_1, ITEM_1_WENT, 1);
    let all = [records, more.clone()].concat();
    assert_eq!(
        pairs(&filled_items(&both, &all)),
        expected(&[(&more[0], "went")])
    );
}

// ---------------------------------------------------------------- the golden

#[test]
fn the_golden_is_python_3_14_10_with_pydantic_2_14_1() {
    assert_eq!(GOLDEN.versions.python, "3.14.10");
    assert_eq!(GOLDEN.versions.pydantic, "2.14.1");
}

#[test]
fn exercise_sets_validate_as_pydantic_does() {
    let cases = &GOLDEN.answers.ExerciseSet;
    let mut wrong = Vec::new();
    for case in cases {
        let input: Json = serde_json::from_str(&case.input).expect("the input reads");
        let ours = ExerciseSet::from_value(&value_of(&input))
            .map(|set| set_json(&set))
            .map_err(|issues| issues_of(&issues));
        let theirs = match (&case.value, &case.errors) {
            (Some(value), _) => Ok(value.clone()),
            (None, errors) => Err(errors.clone().unwrap_or_default()),
        };
        if ours != theirs {
            wrong.push(format!(
                "{}: {ours:?}\n  Python's {theirs:?}",
                short(&case.input)
            ));
        }
    }
    report("sets", cases.len(), wrong);
}

#[test]
fn append_set_is_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.append_set {
        let (text, records) = append_set(
            case.text.as_deref(),
            &case.key,
            &exercise_set(&case.set),
            case.set_number,
            date(case.today),
        );
        let records: Vec<Json> = records.iter().map(record_json).collect();
        if text != case.result || records != case.records {
            wrong.push(format!(
                "{:?}: {text:?} {records:?}\n  Python's {:?} {:?}",
                case.name, case.result, case.records
            ));
        }
    }
    report("appended sets", GOLDEN.append_set.len(), wrong);
}

fn check_filled(cases: &[&FilledCase]) -> Vec<String> {
    cases
        .iter()
        .filter_map(|case| {
            let records: Vec<ExerciseItemRecord> = case.records.iter().map(record_of).collect();
            let ours = pairs(&filled_items(&case.text, &records));
            (ours != case.filled)
                .then(|| format!("{:?}: {ours:?}, Python's {:?}", case.name, case.filled))
        })
        .collect()
}

fn check_verdicts(cases: &[&VerdictsCase]) -> Vec<String> {
    cases
        .iter()
        .filter_map(|case| {
            let verdicts: Vec<(FilledItem, ExerciseVerdict)> = case
                .verdicts
                .iter()
                .map(|(record, answer, item_id, correct, explanation)| {
                    (
                        FilledItem {
                            record: record_of(record),
                            answer: answer.clone(),
                        },
                        ExerciseVerdict {
                            item_id: item_id.clone(),
                            correct: *correct,
                            explanation: explanation.clone(),
                        },
                    )
                })
                .collect();
            let ours = write_verdicts(&case.text, &verdicts);
            (ours != case.result)
                .then(|| format!("{:?}: {ours:?}\n  Python's {:?}", case.name, case.result))
        })
        .collect()
}

#[test]
fn filled_items_are_python_s() {
    let cases: Vec<&FilledCase> = GOLDEN.filled_items.iter().collect();
    report("files", cases.len(), check_filled(&cases));
}

#[test]
fn write_verdicts_is_python_s() {
    let cases: Vec<&VerdictsCase> = GOLDEN.write_verdicts.iter().collect();
    report("files", cases.len(), check_verdicts(&cases));
}

/// Review Focus 5: exercise files whose lines end in NEL, LS or PS (or CR alone) are read and
/// written on the lines Python's `splitlines` sees.
#[test]
fn exercise_lines_ending_in_nel_or_ls() {
    let named = |name: &str| {
        ["nel", " ls", " ps", "cr only", "vertical tab"]
            .iter()
            .any(|kind| name.contains(kind))
    };
    let filled: Vec<&FilledCase> = GOLDEN
        .filled_items
        .iter()
        .filter(|case| named(&case.name))
        .collect();
    let verdicts: Vec<&VerdictsCase> = GOLDEN
        .write_verdicts
        .iter()
        .filter(|case| named(&case.name))
        .collect();
    assert!(
        filled.len() >= 9 && verdicts.len() >= 9,
        "{} and {} cases",
        filled.len(),
        verdicts.len()
    );
    let mut wrong = check_filled(&filled);
    wrong.extend(check_verdicts(&verdicts));
    report("files", filled.len() + verdicts.len(), wrong);
}

#[test]
fn answer_matches_is_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.answer_matches {
        let ours = answer_matches(&case.answer, &case.accepted);
        if ours != case.matches {
            wrong.push(format!(
                "answer_matches({:?}, {:?}) is {ours}",
                case.answer, case.accepted
            ));
        }
    }
    report("answers", GOLDEN.answer_matches.len(), wrong);
}

#[test]
fn set_numbers_read_the_worker_s_set_headings() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.set_headings {
        // Python's numbers, less those of other digits or past `i64` (ruling).
        let theirs: Vec<i64> = case
            .found
            .iter()
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|digits| digits.parse().ok())
            .collect();
        let ours = set_numbers(&case.text);
        if ours != theirs {
            wrong.push(format!(
                "set_numbers({:?}) is {ours:?}, Python's {theirs:?} (from {:?})",
                case.text, case.found
            ));
        }
    }
    report("texts", GOLDEN.set_headings.len(), wrong);
}

// ---------------------------------------------------------------- the rulings: hand-edited records

/// Python raised `ValueError: not enough values to unpack (expected 2, got 1)` and every job
/// failed until the record was fixed; ruling: lenient, the item is never filled and the others
/// still are.
#[test]
fn a_record_whose_prompt_has_no_blank_is_never_filled() {
    let (text, records) = first_set();
    let filled_text = filled_in(&text);
    for prompt in ["Yesterday I went (go) to the office.", "", "Yesterday I"] {
        let mut edited = records.clone();
        edited[0].prompt = prompt.to_owned();
        assert_eq!(
            pairs(&filled_items(&filled_text, &edited)),
            expected(&[(&records[1], "goed")]),
            "prompt {prompt:?}"
        );
    }
}

/// Python raised `IndexError: list index out of range` for a right verdict and a wrong one alike,
/// and every job failed until the record was fixed; ruling: lenient, the verdict is written with
/// an empty expected answer.
#[test]
fn a_record_without_answers_gets_its_verdict_written() {
    let (text, records) = first_set();
    let filled_text = filled_in(&text);
    let mut edited = records.clone();
    edited[0].answers.clear();
    edited[1].answers.clear();
    let filled = filled_items(&filled_text, &edited);
    assert_eq!(
        pairs(&filled),
        expected(&[(&records[0], "went"), (&records[1], "goed")]),
        "a record without answers is still filled"
    );
    assert!(
        filled[0].record.answers.is_empty(),
        "the record is the one given"
    );
    let written = write_verdicts(
        &filled_text,
        &[
            judged(&filled[0], true, "Irregular past of go."),
            judged(&filled[1], false, "irregular past\nof go"),
        ],
    );
    assert_eq!(
        written,
        filled_text
            .replacen(ITEM_1_WENT, &format!("{ITEM_1_WENT}   ✓\n"), 1)
            .replacen(
                ITEM_2_GOED,
                &format!("{ITEM_2_GOED}   ✗ : irregular past of go\n"),
                1
            )
    );
}
