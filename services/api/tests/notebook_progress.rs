//! `progress.md` and the tutor's memory, as the Python api has them
//! (`services/api/src/vt_api/domain/notebook/{progress,memory}.py`):
//! `vt_api::domain::notebook::progress` and `vt_api::domain::notebook::memory`.
//!
//! The first tests translate `tests/unit/test_notebook_progress.py` and
//! `tests/unit/test_notebook_memory.py` and keep their names. Pytest's parametrized cases become
//! loops, and the hypothesis property runs over a seeded generator. Pydantic's own checks
//! (`Goal(title=...)`, `ProgressOps(...)`) are made through `read_progress` and
//! `ProgressOps::from_value`, the ways the api's values reach them.
//!
//! The rest compare with `tests/golden/progress.json`, recorded with PyYAML 6.0.3 and pydantic
//! 2.14.1 by `tests/golden/record_progress.py`:
//! - `files`: `progress.md` texts (fences and Python's line breaks, the `type`, front matters that
//!   are not mappings or not YAML, goals as strings, ints and lists and Obsidian's empty
//!   properties, dates and datetimes as YAML values and as strings, extras of every YAML type,
//!   the learner's edits to focus and advice), each read by `read_progress` and passed through
//!   `apply_progress` four times (`scenarios`): the data read, the text written byte for byte and
//!   the `AgentWrote` returned, or the error;
//! - `apply`: more passes (model text, titles cut and stripped as Python cuts and strips them,
//!   casefolded duplicates, closes, ownership, clocks with odd offsets);
//! - `ops`: `ProgressOps::from_value`: the operations, or every problem's `loc`, `type` and `msg`;
//! - `memory`: `memory_block`, byte for byte (lengths in characters, Python's white space).
//!
//! An error compares as the Python api's callers met it:
//! - a `BrokenProgressError` is a [`BrokenProgressError`] with its message and line, and
//!   `escaped: false`;
//! - any other exception Python let out of `read_progress` and `apply_progress` (`ValueError`,
//!   `KeyError` from a YAML constructor: `since: 2026-02-30`, `!!bool maybe`, 4301 digits) is a
//!   [`BrokenProgressError`] whose message is the exception's `str()`, with no line and
//!   `escaped: true`, as the [`FrontMatterError`] it comes from. Python's callers catch only
//!   `BrokenProgressError`, so it went on: the memory became `""`, the dashboard answered a 500,
//!   the Notes pass failed. (This field is not in the plan's interface: `parts` is the one place
//!   that reads it.)
//!
//! Its `Display` is `Line {line}: {message}`, or the message alone.
//!
//! Whether a pass changed the goals is Python's `goals_yaml != [_goal_yaml(goal) ...]`. A goal's
//! extras are the same objects on both sides (`model_dump` keeps them, or copies containers of
//! them), and Python's `==` takes the same object as equal before comparing it. So an unchanged
//! goal keeps its lines even when an extra is unequal to itself: a NaN of its own
//! (`!!float nan`, not `.nan`), or the goal's own mapping (`&g {..., me: *g}`).
//!
//! The rulings pinned here, not Python's behaviour:
//! - Writing a value that holds itself (a goal's extra `&a [*a]` when the goals are written
//!   again, or any such value in a layout `set_keys` rewrites whole) is a [`BrokenProgressError`]
//!   "The front matter cannot be written: a value that holds itself cannot be written as YAML",
//!   with no line and `escaped: false`, where Python raised `RecursionError`.
//! - An alias bomb in a goal's extras: Python's `model_dump` expanded it, even only to compare
//!   the goals, and never finished. Here `apply_progress` answers in bounded time (a bomb of two
//!   levels more takes about as long, where expanding it takes 81 times as long): the bomb's
//!   lines are kept when no goal changes, and "The front matter cannot be written: the YAML
//!   would be too large" when the goals are written again.
//! - A front matter nested past 1000 levels is broken: "the YAML is nested too deeply".
//! - A lone surrogate never reaches the corpus: a Python `str` may hold one, a Rust `String`
//!   cannot.

mod scaling_support;

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone as _, Timelike as _};
use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::domain::notebook::frontmatter::{
    FrontMatterError, join_front_matter, split_front_matter,
};
use vt_api::domain::notebook::memory::{MEMORY_MAX_CHARS, memory_block};
use vt_api::domain::notebook::mistakes::KeyCount;
use vt_api::domain::notebook::progress::{
    AgentWrote, BrokenProgressError, GOAL_TITLE_MAX, Goal, GoalClose, GoalStatus, PROGRESS_BODY,
    ProgressData, ProgressOps, apply_progress, goal_yaml, read_progress,
};
use vt_api::pydatetime::PyDateTime;
use vt_api::pystr::{casefold, splitlines, strip};
use vt_api::pyyaml::Value;
use vt_api::pyyaml::emit::EmitError;
use vt_api::pyyaml::load::safe_load;
use vt_contracts::python::float_repr;
use vt_contracts::validate::{Issue, Loc};

const GOLDEN_TEXT: &str = include_str!("golden/progress.json");

/// The bounded-time tests' budget.
const BUDGET: Duration = Duration::from_secs(1);

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 30;

/// `MEMORY_MAX_CHARS`, as a count of characters.
const CAP: usize = 1500;

// ---------------------------------------------------------------- fixtures

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real day")
}

/// `TODAY`.
fn today() -> NaiveDate {
    day(2026, 12, 1)
}

fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("an offset")
}

/// `NOW`: 2026-12-01 15:53:10 at `-03:00`.
fn now() -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 12, 1, 15, 53, 10)
        .single()
        .expect("a time")
}

/// `NOW` as `read_progress` reads it back from `updated`.
fn now_read() -> PyDateTime {
    PyDateTime {
        naive: now().naive_local(),
        offset: Some(buenos_aires()),
    }
}

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn wrote(focus: Option<&str>, advice: Option<&[&str]>) -> AgentWrote {
    AgentWrote {
        focus: focus.map(str::to_owned),
        advice: advice.map(texts),
    }
}

/// `NOBODY`: the agent has written no focus and no advice yet.
fn nobody() -> AgentWrote {
    wrote(None, None)
}

/// `ProgressOps()`.
fn no_ops() -> ProgressOps {
    ProgressOps {
        add_goals: Vec::new(),
        close_goals: Vec::new(),
        focus: None,
        advice: None,
    }
}

fn adding(titles: &[&str]) -> ProgressOps {
    ProgressOps {
        add_goals: texts(titles),
        ..no_ops()
    }
}

fn with_focus(focus: &str) -> ProgressOps {
    ProgressOps {
        focus: Some(focus.to_owned()),
        ..no_ops()
    }
}

fn with_advice(advice: &[&str]) -> ProgressOps {
    ProgressOps {
        advice: Some(texts(advice)),
        ..no_ops()
    }
}

fn status_of(name: &str) -> GoalStatus {
    match name {
        "active" => GoalStatus::Active,
        "done" => GoalStatus::Done,
        "dropped" => GoalStatus::Dropped,
        other => panic!("no status {other:?}"),
    }
}

fn closing(id: &str, status: &str) -> GoalClose {
    GoalClose {
        id: id.to_owned(),
        status: status_of(status),
    }
}

fn goal_status(goal: &Goal) -> &'static str {
    match goal.status {
        GoalStatus::Active => "active",
        GoalStatus::Done => "done",
        GoalStatus::Dropped => "dropped",
    }
}

fn close_status(close: &GoalClose) -> &'static str {
    match close.status {
        GoalStatus::Active => "active",
        GoalStatus::Done => "done",
        GoalStatus::Dropped => "dropped",
    }
}

/// `_file`: a `progress.md` with this YAML (each line ending in a newline) and the api's body.
fn file(front: &str) -> String {
    file_with(front, PROGRESS_BODY)
}

fn file_with(front: &str, body: &str) -> String {
    format!("---\n{front}---\n{body}")
}

const LEARNER_BODY: &str = concat!(
    "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n\n",
    "## My own notes\n\n",
    "- [ ] watch one interview video a week  \n",
    "---\n",
    "A rule above, and no newline at the end",
);

/// An error's message, line, and whether it stands for an exception Python let out.
fn parts(error: &BrokenProgressError) -> (String, Option<u64>, bool) {
    (error.message.clone(), error.line, error.escaped)
}

fn described(error: &BrokenProgressError) -> String {
    let (message, line, escaped) = parts(error);
    format!("BrokenProgressError {{ message: {message:?}, line: {line:?}, escaped: {escaped} }}")
}

/// `_apply`, at `TODAY` and `NOW`.
fn applied(text: Option<&str>, ops: &ProgressOps, wrote: &AgentWrote) -> (String, AgentWrote) {
    match apply_progress(text, ops, wrote, today(), now()) {
        Ok(answer) => answer,
        Err(error) => panic!("apply_progress refused {text:?}: {}", described(&error)),
    }
}

fn apply_refused(text: Option<&str>, ops: &ProgressOps, wrote: &AgentWrote) -> BrokenProgressError {
    match apply_progress(text, ops, wrote, today(), now()) {
        Ok((written, _)) => panic!("apply_progress wrote {written:?} for {text:?}"),
        Err(error) => error,
    }
}

fn read(text: &str) -> ProgressData {
    match read_progress(Some(text)) {
        Ok(data) => data,
        Err(error) => panic!("read_progress refused {text:?}: {}", described(&error)),
    }
}

fn broken(text: &str) -> BrokenProgressError {
    match read_progress(Some(text)) {
        Ok(data) => panic!("{text:?} reads, with {} goals", data.goals.len()),
        Err(error) => error,
    }
}

type GoalRow = (Option<String>, String, &'static str, Option<NaiveDate>);

fn row(id: &str, title: &str, status: &'static str, since: NaiveDate) -> GoalRow {
    (Some(id.to_owned()), title.to_owned(), status, Some(since))
}

/// `_goals`: each goal as `(id, title, status, since)`.
fn goals(text: &str) -> Vec<GoalRow> {
    read(text)
        .goals
        .iter()
        .map(|goal| {
            (
                goal.id.clone(),
                goal.title.clone(),
                goal_status(goal),
                goal.since,
            )
        })
        .collect()
}

fn titles(text: &str) -> Vec<String> {
    read(text)
        .goals
        .iter()
        .map(|goal| goal.title.clone())
        .collect()
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn entry<'a>(meta: &'a [(String, Value)], key: &str) -> &'a Value {
    meta.iter()
        .find(|(name, _)| name == key)
        .map_or_else(|| panic!("no key {key:?}"), |(_, value)| value)
}

/// A mapping's value at a string key.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(entries) = value else {
        panic!("{} is not a mapping", value.repr());
    };
    entries
        .iter()
        .find(|(name, _)| matches!(name, Value::Str(name) if name == key))
        .map_or_else(
            || panic!("no key {key:?} in {}", value.repr()),
            |(_, value)| value,
        )
}

/// The front matter of a text the api wrote: `written.split("---\n")[1]`.
fn front_of(written: &str) -> &str {
    written.split("---\n").nth(1).expect("a front matter")
}

fn cannot_write(error: &EmitError) -> String {
    format!("The front matter cannot be written: {error}")
}

fn cannot_write_itself() -> String {
    cannot_write(&EmitError::Unrepresentable(
        "a value that holds itself".to_owned(),
    ))
}

// ---------------------------------------------------------------- test_notebook_progress.py

#[test]
fn test_constants() {
    fn is_an_error<E: std::error::Error>() {}

    assert_eq!(
        PROGRESS_BODY,
        "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n"
    );
    assert_eq!(GOAL_TITLE_MAX, 200);
    is_an_error::<BrokenProgressError>();
}

// ---------------------------------------------------------------- reading

#[test]
fn test_read_progress_of_no_file_is_empty() {
    let data = match read_progress(None) {
        Ok(data) => data,
        Err(error) => panic!("no file is refused: {}", described(&error)),
    };
    assert!(data.goals.is_empty(), "{} goals", data.goals.len());
    assert_eq!(data.focus, None);
    assert_eq!(data.advice, Vec::<String>::new());
    assert_eq!(data.updated, None);
    assert_eq!(data.extra, Vec::<(String, Value)>::new());
}

const SPEC_FRONT: &str = concat!(
    "type: progress\n",
    "goals:\n",
    "  - id: g1\n",
    "    title: Hold a 15-minute job interview in English\n",
    "    status: active        # active | done | dropped\n",
    "    since: 2026-12-01\n",
    "focus: Irregular past forms when telling stories.\n",
    "advice:\n",
    "  - Before each answer, think of the verb's past form first.\n",
    "updated: 2026-12-01T15:53:10-03:00\n",
);

#[test]
fn test_read_progress_reads_the_spec_example() {
    let text = file(SPEC_FRONT);

    let data = read(&text);

    assert_eq!(
        goals(&text),
        [row(
            "g1",
            "Hold a 15-minute job interview in English",
            "active",
            today()
        )]
    );
    assert_eq!(
        data.focus.as_deref(),
        Some("Irregular past forms when telling stories.")
    );
    assert_eq!(
        data.advice,
        ["Before each answer, think of the verb's past form first."]
    );
    assert_eq!(data.updated, Some(now_read()));
    assert!(data.extra.is_empty(), "`type` is a field, not an extra");
}

#[test]
fn test_progress_plain_string_goal_is_active() {
    let text = file("type: progress\ngoals: [\"Learn phrasal verbs\"]\n");

    let data = read(&text);

    assert_eq!(data.goals.len(), 1);
    let goal = &data.goals[0];
    assert_eq!(goal.title, "Learn phrasal verbs");
    assert_eq!(goal_status(goal), "active");
    assert_eq!(goal.id, None);
    assert_eq!(goal.since, None);
    assert_eq!(goal.extra, Vec::<(String, Value)>::new());

    let (written, _) = applied(Some(&text), &no_ops(), &nobody());

    assert_eq!(
        goals(&written),
        [row("g1", "Learn phrasal verbs", "active", today())]
    );
}

#[test]
fn test_a_plain_string_validates_as_a_goal() {
    let text = file("goals: [\"Learn phrasal verbs\", {title: \"Order food\"}]\n");
    let data = read(&text);
    let read: Vec<(&str, &str)> = data
        .goals
        .iter()
        .map(|goal| (goal.title.as_str(), goal_status(goal)))
        .collect();
    assert_eq!(
        read,
        [("Learn phrasal verbs", "active"), ("Order food", "active")]
    );
}

#[test]
fn test_goal_title_has_1_to_200_characters() {
    for title in [String::new(), "x".repeat(201)] {
        broken(&file(&format!("goals:\n  - title: '{title}'\n")));
    }
}

#[test]
fn test_goal_title_of_200_characters_is_valid() {
    let title = "x".repeat(200);
    assert_eq!(
        titles(&file(&format!("goals:\n  - title: {title}\n"))),
        [title]
    );
}

// ---------------------------------------------------------------- what counts as broken

#[test]
fn test_progress_broken_yaml_raises_with_line() {
    let error = broken(&file("type: progress\ngoals: [\n"));

    // PyYAML notices the unclosed list on `goals: [` (line 3) or where the YAML ends, on the
    // closing `---` (line 4): either way the line is in the front matter and is known.
    assert!(matches!(error.line, Some(3 | 4)), "{}", described(&error));
    assert_ne!(error.message, "");

    broken(&file("type: progress\ngoals: 3\n"));
}

#[test]
fn test_progress_wrong_types_are_broken() {
    let fronts = [
        "type: progress\ngoals: 3\n",
        "type: progress\ngoals: Learn phrasal verbs\n",
        "type: progress\ngoals:\n  goal: Learn phrasal verbs\n",
        "type: progress\ngoals: [3]\n",
        "type: progress\ngoals:\n  - [Learn, phrasal verbs]\n",
        "- type\n- progress\n",
    ];
    for front in fronts {
        broken(&file(front));
    }
}

#[test]
fn test_apply_progress_refuses_a_broken_file() {
    // The agent does not write `progress.md` until the learner fixes it.
    apply_refused(
        Some(&file("type: progress\ngoals: [\n")),
        &adding(&["Order food"]),
        &nobody(),
    );
}

// ---------------------------------------------------------------- goals

/// The learner closed `g1` (`done`) and renamed `g2`, which the agent had added as "Talk about my
/// weekend".
const TWO_GOALS_FRONT: &str = concat!(
    "type: progress\n",
    "goals:\n",
    "  - id: g1\n",
    "    title: Hold a 15-minute job interview in English\n",
    "    status: done\n",
    "    since: 2026-11-20\n",
    "  - id: g2\n",
    "    title: Tell stories about my weekend\n",
    "    status: active\n",
    "    since: 2026-11-25\n",
    "focus: Irregular past forms when telling stories.\n",
    "updated: 2026-11-25T10:00:00-03:00\n",
);

#[test]
fn test_progress_agent_never_reopens_or_retitles() {
    let ops = ProgressOps {
        add_goals: texts(&["Talk about my weekend"]),
        close_goals: vec![closing("g2", "done"), closing("g1", "dropped")],
        ..no_ops()
    };

    let (written, _) = applied(Some(&file(TWO_GOALS_FRONT)), &ops, &nobody());

    assert_eq!(
        goals(&written),
        [
            row(
                "g1",
                "Hold a 15-minute job interview in English",
                "done",
                day(2026, 11, 20)
            ),
            row(
                "g2",
                "Tell stories about my weekend",
                "done",
                day(2026, 11, 25)
            ),
            row("g3", "Talk about my weekend", "active", today()),
        ]
    );
    assert_eq!(read(&written).updated, Some(now_read()));
}

#[test]
fn test_progress_drops_operations_on_unknown_goals() {
    let ops = ProgressOps {
        close_goals: vec![closing("g9", "done")],
        ..no_ops()
    };
    let text = file(TWO_GOALS_FRONT);

    let (written, _) = applied(Some(&text), &ops, &nobody());

    assert_eq!(goals(&written), goals(&text));
}

#[test]
fn test_progress_skips_a_goal_already_there_under_casefold() {
    let text = file("type: progress\ngoals:\n  - id: g1\n    title: Learn phrasal verbs\n");
    let ops = adding(&["LEARN PHRASAL VERBS", "Order food in a restaurant"]);

    let (written, _) = applied(Some(&text), &ops, &nobody());

    let ids_and_titles: Vec<(Option<String>, String)> = goals(&written)
        .into_iter()
        .map(|(id, title, _, _)| (id, title))
        .collect();
    assert_eq!(
        ids_and_titles,
        [
            (Some("g1".to_owned()), "Learn phrasal verbs".to_owned()),
            (
                Some("g2".to_owned()),
                "Order food in a restaurant".to_owned()
            ),
        ]
    );
}

#[test]
fn test_progress_fills_in_missing_ids_with_the_first_free_one() {
    let text = file(concat!(
        "type: progress\n",
        "goals:\n",
        "  - id: g2\n",
        "    title: Hold a job interview\n",
        "  - Learn phrasal verbs\n",
        "  - title: Order food in a restaurant\n",
        "    status: done\n",
    ));

    let (written, _) = applied(Some(&text), &no_ops(), &nobody());

    assert_eq!(
        goals(&written),
        [
            row("g2", "Hold a job interview", "active", today()),
            row("g1", "Learn phrasal verbs", "active", today()),
            row("g3", "Order food in a restaurant", "done", today()),
        ]
    );
}

#[test]
fn test_progress_keeps_the_learners_own_keys() {
    // `extra="allow"`: keys the learner added, at the top or in a goal, survive a write.
    let learners = file(concat!(
        "type: progress\n",
        "mood: motivated\n",
        "goals:\n",
        "  - id: g1\n",
        "    title: Hold a job interview\n",
        "    why: for my new job\n",
    ));

    let (written, _) = applied(
        Some(&learners),
        &adding(&["Order food in a restaurant"]),
        &nobody(),
    );

    let (meta, _) = split_front_matter(&written).expect("the file splits");
    assert_eq!(entry(&meta, "mood"), &text("motivated"));
    let Value::Seq(written_goals) = entry(&meta, "goals") else {
        panic!("goals is not a list: {}", entry(&meta, "goals").repr());
    };
    assert_eq!(field(&written_goals[0], "why"), &text("for my new job"));
    let written_titles: Vec<&Value> = written_goals
        .iter()
        .map(|goal| field(goal, "title"))
        .collect();
    assert_eq!(
        written_titles,
        [
            &text("Hold a job interview"),
            &text("Order food in a restaurant")
        ]
    );
}

// ---------------------------------------------------------------- focus and advice

#[test]
fn test_progress_focus_owned_by_learner() {
    let agent_wrote_a = wrote(Some("A"), None);
    let ops = with_focus("C");

    let (learners, owned) = applied(
        Some(&file("type: progress\nfocus: \"B\"\n")),
        &ops,
        &agent_wrote_a,
    );

    assert_eq!(read(&learners).focus.as_deref(), Some("B"));
    assert_eq!(owned.focus.as_deref(), Some("A"));

    let (emptied, owned) = applied(
        Some(&file("type: progress\nfocus: \"\"\n")),
        &ops,
        &agent_wrote_a,
    );

    assert_eq!(read(&emptied).focus.as_deref(), Some("C"));
    assert_eq!(owned.focus.as_deref(), Some("C"));
}

#[test]
fn test_progress_agent_sets_a_focus_it_owns() {
    let fronts = [
        "type: progress\nfocus: \"A\"\n", // still what the agent wrote
        "type: progress\nfocus: null\n",
        "type: progress\n", // no focus key at all
    ];
    for front in fronts {
        let (written, owned) = applied(
            Some(&file(front)),
            &with_focus("C"),
            &wrote(Some("A"), None),
        );

        assert_eq!(read(&written).focus.as_deref(), Some("C"), "{front:?}");
        assert_eq!(owned.focus.as_deref(), Some("C"), "{front:?}");
    }
}

#[test]
fn test_progress_without_a_focus_operation_keeps_the_focus() {
    let (written, owned) = applied(
        Some(&file("type: progress\nfocus: \"A\"\n")),
        &no_ops(),
        &wrote(Some("A"), None),
    );

    assert_eq!(read(&written).focus.as_deref(), Some("A"));
    assert_eq!(owned.focus.as_deref(), Some("A"));
}

#[test]
fn test_progress_a_learners_focus_is_theirs_even_before_the_agent_wrote_one() {
    let (written, owned) = applied(
        Some(&file("type: progress\nfocus: \"B\"\n")),
        &with_focus("C"),
        &nobody(),
    );

    assert_eq!(read(&written).focus.as_deref(), Some("B"));
    assert_eq!(owned.focus, None);
}

#[test]
fn test_progress_advice_owned_by_learner() {
    let agent_wrote = wrote(None, Some(&["Old tip"]));
    let ops = with_advice(&["New tip", "Second tip"]);

    let (learners, owned) = applied(
        Some(&file("type: progress\nadvice:\n  - My own tip\n")),
        &ops,
        &agent_wrote,
    );

    assert_eq!(read(&learners).advice, ["My own tip"]);
    assert_eq!(owned.advice, Some(texts(&["Old tip"])));

    let (agents, owned) = applied(
        Some(&file("type: progress\nadvice:\n  - Old tip\n")),
        &ops,
        &agent_wrote,
    );

    assert_eq!(read(&agents).advice, ["New tip", "Second tip"]);
    assert_eq!(owned.advice, Some(texts(&["New tip", "Second tip"])));

    let (emptied, owned) = applied(
        Some(&file("type: progress\nadvice: []\n")),
        &ops,
        &agent_wrote,
    );

    assert_eq!(read(&emptied).advice, ["New tip", "Second tip"]);
    assert_eq!(owned.advice, Some(texts(&["New tip", "Second tip"])));
}

fn ops_from(yaml: &str) -> Result<ProgressOps, Vec<Issue>> {
    ProgressOps::from_value(&safe_load(yaml).expect("the YAML reads"))
}

#[test]
fn test_progress_ops_limits() {
    assert!(ops_from("add_goals: [a, b]\nadvice: ['1', '2', '3', '4', '5']\n").is_ok());

    assert!(ops_from("add_goals: [a, b, c]\n").is_err());
    assert!(ops_from("advice: ['1', '2', '3', '4', '5', '6']\n").is_err());
}

// ---------------------------------------------------------------- the file

#[test]
fn test_progress_new_file_body() {
    let (written, _) = applied(None, &no_ops(), &nobody());

    assert!(written.starts_with("---\n"), "{written:?}");
    assert!(written.ends_with(PROGRESS_BODY), "{written:?}");
    let (meta, body) = split_front_matter(&written).expect("the file splits");
    assert_eq!(body, PROGRESS_BODY);
    assert_eq!(entry(&meta, "type"), &text("progress"));
    let data = read(&written);
    assert!(data.goals.is_empty(), "{} goals", data.goals.len());
    assert_eq!(data.updated, Some(now_read()));

    let learners = file_with("type: progress\ngoals: []\n", LEARNER_BODY);

    let ops = ProgressOps {
        add_goals: texts(&["Order food"]),
        focus: Some("Articles.".to_owned()),
        ..no_ops()
    };
    let (rewritten, _) = applied(Some(&learners), &ops, &nobody());

    assert_eq!(
        split_front_matter(&rewritten).expect("the file splits").1,
        LEARNER_BODY
    );
    assert!(rewritten.ends_with(LEARNER_BODY));
}

#[test]
fn test_progress_updated_is_written_to_the_second() {
    // `updated` is written without a fraction of a second, as in the spec's example, whatever
    // the clock gives: in a new file and in one rewritten.
    let clock = now().with_nanosecond(23_178_000).expect("a time");
    let learners = file_with("type: progress\ngoals: []\n", LEARNER_BODY);

    for given in [None, Some(learners.as_str())] {
        let written =
            match apply_progress(given, &with_focus("Articles."), &nobody(), today(), clock) {
                Ok((written, _)) => written,
                Err(error) => panic!("{given:?}: {}", described(&error)),
            };

        let lines: Vec<&str> = splitlines(&written, false)
            .into_iter()
            .filter(|line| line.starts_with("updated:"))
            .collect();
        let [line] = lines.as_slice() else {
            panic!("updated lines {lines:?} in {written:?}");
        };
        assert!(line.contains("2026-12-01T15:53:10-03:00"), "{line:?}");
        assert!(!line.contains('.'), "{line:?}");
        assert_eq!(read(&written).updated, Some(now_read()));
    }
}

#[test]
fn test_progress_new_file_takes_the_agents_operations() {
    let ops = ProgressOps {
        add_goals: texts(&["Hold a 15-minute job interview in English"]),
        focus: Some("Irregular past forms when telling stories.".to_owned()),
        advice: Some(texts(&[
            "Before each answer, think of the verb's past form first.",
        ])),
        ..no_ops()
    };

    let (written, owned) = applied(None, &ops, &nobody());

    let data = read(&written);
    assert_eq!(
        goals(&written),
        [row(
            "g1",
            "Hold a 15-minute job interview in English",
            "active",
            today()
        )]
    );
    assert_eq!(
        data.focus.as_deref(),
        Some("Irregular past forms when telling stories.")
    );
    assert_eq!(
        data.advice,
        ["Before each answer, think of the verb's past form first."]
    );
    assert_eq!(data.updated, Some(now_read()));
    assert_eq!(
        owned,
        wrote(
            Some("Irregular past forms when telling stories."),
            Some(&["Before each answer, think of the verb's past form first."])
        )
    );
}

#[test]
fn test_progress_model_text_stays_a_value() {
    let ops = ProgressOps {
        add_goals: texts(&["Talk about: my job"]),
        focus: Some("Tenses.\n---\nevil: true\n".to_owned()),
        ..no_ops()
    };

    let (written, _) = applied(None, &ops, &nobody());

    let (meta, body) = split_front_matter(&written).expect("the file splits");
    assert_eq!(entry(&meta, "type"), &text("progress"));
    assert!(meta.iter().all(|(key, _)| key != "evil"), "{meta:?}");
    assert_eq!(body, PROGRESS_BODY);
    let data = read(&written);
    assert_eq!(data.goals[0].title, "Talk about: my job");
    assert_eq!(data.focus.as_deref(), Some("Tenses.\n---\nevil: true\n"));
}

// ---------------------------------------------------------------- audit: rulings

#[test]
fn test_progress_learner_goal_title_out_of_range_is_broken_with_its_field() {
    // Ruling: the plan pins Goal to 1 to 200 characters, so a learner's title outside it makes the
    // file broken, and the error names the field so the learner can find it.
    let too_long = format!("  - title: {}\n", "x".repeat(201));
    for goal in ["  - \"\"\n", "  - title: ''\n", too_long.as_str()] {
        let text = file(&format!("type: progress\ngoals:\n{goal}"));

        let error = broken(&text);

        assert!(error.message.contains("goals"), "{}", described(&error));
        assert!(error.message.contains("title"), "{}", described(&error));
        apply_refused(Some(&text), &adding(&["Order food"]), &nobody());
    }
}

#[test]
fn test_progress_model_goal_titles_are_trimmed_to_200_and_empty_ones_skipped() {
    let long = format!("  {}  ", "x".repeat(250));
    let (written, _) = applied(None, &adding(&["   ", &long]), &nobody());

    assert_eq!(
        goals(&written),
        [row("g1", &"x".repeat(200), "active", today())]
    );

    let (written, _) = applied(
        None,
        &adding(&["  Order food in a restaurant \n"]),
        &nobody(),
    );

    assert_eq!(
        goals(&written),
        [row("g1", "Order food in a restaurant", "active", today())]
    );
}

#[test]
fn test_progress_empty_properties_read_as_empty() {
    let fronts = [
        "type: progress\ngoals:\nfocus:\nadvice:\n", // Obsidian's empty properties: YAML null
        "type: progress\ngoals: null\nadvice: ~\n",
    ];
    for front in fronts {
        let data = read(&file(front));

        assert!(data.goals.is_empty(), "{front:?}");
        assert!(data.advice.is_empty(), "{front:?}");
        assert_eq!(data.focus, None, "{front:?}");

        let ops = ProgressOps {
            add_goals: texts(&["Order food"]),
            focus: Some("Articles.".to_owned()),
            ..no_ops()
        };
        let (written, owned) = applied(Some(&file(front)), &ops, &nobody());

        assert_eq!(
            goals(&written),
            [row("g1", "Order food", "active", today())]
        );
        assert_eq!(read(&written).focus.as_deref(), Some("Articles."));
        assert_eq!(owned.focus.as_deref(), Some("Articles."));
    }
}

#[test]
fn test_progress_add_goals_skip_closed_goals_and_each_other() {
    // Ruling: a title equal (under casefold) to any goal, closed ones included, or to an
    // earlier title in the same list, is not added again.
    let text = file(concat!(
        "type: progress\ngoals:\n",
        "  - id: g1\n    title: Learn phrasal verbs\n    status: done\n    since: 2026-11-20\n",
        "  - id: g2\n    title: Read a novel\n    status: dropped\n    since: 2026-11-21\n",
    ));

    let (written, _) = applied(
        Some(&text),
        &adding(&["LEARN PHRASAL VERBS", "read a NOVEL"]),
        &nobody(),
    );

    assert_eq!(goals(&written), goals(&text));

    let (written, _) = applied(
        Some(&text),
        &adding(&["Order food", "ORDER FOOD"]),
        &nobody(),
    );

    assert_eq!(
        goals(&written)[2..],
        [row("g3", "Order food", "active", today())]
    );
}

// ---------------------------------------------------------------- audit: the learner's edits

/// `_without_the_first_goal`: `text` after the learner deletes the first goal's lines in a text
/// editor.
fn without_the_first_goal(text: &str) -> String {
    let lines = splitlines(text, true);
    let goals_at = lines
        .iter()
        .position(|line| line.starts_with("goals:"))
        .expect("a goals line");
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(index, line)| *index > goals_at && line.trim_start_matches(' ').starts_with("- "))
        .map(|(index, _)| index)
        .collect();
    let mut kept = lines[..starts[0]].to_vec();
    kept.extend_from_slice(&lines[starts[1]..]); // goals 1 and 2 start these lines
    kept.concat()
}

#[test]
fn test_progress_goals_of_the_same_day_are_plain_yaml() {
    // Bug hunt: two goals given `since=today` share one `date` object, and `safe_dump` writes a
    // shared object as a YAML anchor and alias (`&id001` / `*id001`). Deleting the first goal,
    // which the spec lets the learner do, would then leave an undefined alias: a broken file.
    let plain = file("type: progress\ngoals: [\"Learn phrasal verbs\", \"Order food\"]\n");
    let cases = [
        (None, adding(&["Hold a job interview", "Order food"])),
        (Some(plain.as_str()), no_ops()),
    ];
    for (given, ops) in cases {
        let (written, _) = applied(given, &ops, &nobody());

        let front = front_of(&written);
        assert!(!front.contains("&id"), "{front:?}");
        assert!(!front.contains("*id"), "{front:?}");

        let edited = without_the_first_goal(&written);

        assert_eq!(titles(&edited), ["Order food"]);
        let (rewritten, _) = applied(Some(&edited), &adding(&["Read a novel"]), &nobody());
        assert_eq!(titles(&rewritten), ["Order food", "Read a novel"]);
    }
}

#[test]
fn test_progress_without_its_closing_line_is_broken() {
    // Bug hunt: the learner deleted the closing `---` by mistake. Read as "no front matter",
    // the agent would put a fresh goal list on top, and the goal the learner marked as done
    // would come back as an active one (anti-goal). The file is broken until they fix it.
    let text = format!(
        "---\ntype: progress\ngoals:\n  - id: g1\n    title: Hold a job interview\n    status: done\n    since: 2026-11-20\n{PROGRESS_BODY}"
    );

    broken(&text);
    apply_refused(Some(&text), &adding(&["Hold a job interview"]), &nobody());
}

/// Front matter as a learner might leave it in Obsidian: comments, a flow list, extra keys,
/// values PyYAML would rewrite (`18:30`, `no`), and a focus and advice of their own.
const OBSIDIAN_FRONT: &str = concat!(
    "# Edited in Obsidian\n",
    "type: progress\n",
    "tags: [english, learning]\n",
    "aliases:\n",
    "  - My progress\n",
    "goals: [\"Learn phrasal verbs\"]\n",
    "\n",
    "# my own words, mine to change\n",
    "focus: Articles before vowels   # mine\n",
    "advice:\n",
    "  - Read aloud every day\n",
    "mood: 18:30\n",
    "reviewed: no\n",
    "updated: 2026-11-30T10:00:00-03:00\n",
);

#[test]
fn test_progress_keeps_an_obsidian_front_matter_as_written() {
    let text = file_with(OBSIDIAN_FRONT, LEARNER_BODY);
    let ops = ProgressOps {
        add_goals: texts(&["Order food"]),
        focus: Some("Past forms.".to_owned()),
        advice: Some(texts(&["New tip"])),
        ..no_ops()
    };

    let (written, owned) = applied(Some(&text), &ops, &nobody());

    let meta_lines = splitlines(front_of(&written), true);
    let mut kept: Vec<&str> = splitlines(OBSIDIAN_FRONT, true)
        .into_iter()
        .filter(|line| !line.contains("goals"))
        .collect();
    kept.retain(|line| *line != "updated: 2026-11-30T10:00:00-03:00\n");
    let seen: Vec<&str> = meta_lines
        .into_iter()
        .filter(|line| kept.contains(line))
        .collect();
    assert_eq!(seen, kept); // same lines, same order
    assert_eq!(
        split_front_matter(&written).expect("the file splits").1,
        LEARNER_BODY
    );
    assert_eq!(
        goals(&written),
        [
            row("g1", "Learn phrasal verbs", "active", today()),
            row("g2", "Order food", "active", today()),
        ]
    );
    let data = read(&written);
    assert_eq!(data.focus.as_deref(), Some("Articles before vowels"));
    assert_eq!(data.advice, ["Read aloud every day"]);
    assert_eq!(data.updated, Some(now_read()));
    // Both fields are the learner's: the agent owns nothing new.
    assert_eq!(owned, nobody());
}

#[test]
fn test_progress_a_pass_that_changes_no_goal_keeps_the_goals_lines() {
    // Bug hunt (formatting): the agent rewrites `goals` on every pass, even when no goal
    // changes, so the learner's comments and layout inside the list are lost each time.
    let goals_lines = concat!(
        "goals:\n",
        "  # the one that matters\n",
        "  - id: g1\n",
        "    title: Hold a job interview\n",
        "    status: active   # until I get the job\n",
        "    since: 2026-11-20\n",
    );
    let text = file(&format!("type: progress\n{goals_lines}focus: Articles.\n"));

    let (written, _) = applied(
        Some(&text),
        &with_focus("Past forms."),
        &wrote(Some("Articles."), None),
    );

    assert!(written.contains(goals_lines), "{written:?}");
    assert_eq!(read(&written).focus.as_deref(), Some("Past forms."));
}

#[test]
fn test_progress_crlf_file_reads_after_a_pass() {
    let body = "\r\nMy notes, written on Windows.\r\n";
    let text = format!(
        "---\r\ntype: progress\r\ngoals:\r\n  - Learn phrasal verbs\r\nfocus: Mine\r\n---\r\n{body}"
    );
    let ops = ProgressOps {
        add_goals: texts(&["Order food"]),
        focus: Some("Agent's.".to_owned()),
        ..no_ops()
    };

    let (written, _) = applied(Some(&text), &ops, &nobody());

    assert_eq!(
        split_front_matter(&written).expect("the file splits").1,
        body
    );
    assert_eq!(
        goals(&written),
        [
            row("g1", "Learn phrasal verbs", "active", today()),
            row("g2", "Order food", "active", today()),
        ]
    );
    assert_eq!(read(&written).focus.as_deref(), Some("Mine"));
}

#[test]
fn test_progress_ownership_across_passes() {
    // The agent writes, the learner takes the focus over, then hands it back by emptying it.
    let ops = ProgressOps {
        focus: Some("Articles.".to_owned()),
        advice: Some(texts(&["Tip one"])),
        ..no_ops()
    };
    let (first, owned) = applied(None, &ops, &nobody());
    assert_eq!(owned, wrote(Some("Articles."), Some(&["Tip one"])));

    let learners = first.replace("focus: Articles.\n", "focus: My own focus\n");
    let ops = ProgressOps {
        focus: Some("Past forms.".to_owned()),
        advice: Some(texts(&["Tip two"])),
        ..no_ops()
    };
    let (second, owned) = applied(Some(&learners), &ops, &owned);

    assert_eq!(read(&second).focus.as_deref(), Some("My own focus"));
    assert_eq!(read(&second).advice, ["Tip two"]);
    assert_eq!(owned, wrote(Some("Articles."), Some(&["Tip two"])));

    let emptied = second.replace("focus: My own focus\n", "focus:\n");
    let (third, owned) = applied(Some(&emptied), &with_focus("Word order."), &owned);

    assert_eq!(read(&third).focus.as_deref(), Some("Word order."));
    assert_eq!(read(&third).advice, ["Tip two"]);
    assert_eq!(owned, wrote(Some("Word order."), Some(&["Tip two"])));
}

#[test]
fn test_progress_never_closes_a_goal_given_its_id_in_this_pass() {
    // Bug hunt: ids are assigned after the model answered, so a close operation can only mean a
    // goal the model saw with that id. Here the model saw `g1` and asked to close it; by the
    // time the code re-reads the file, the learner has deleted `g1` and typed a new goal with no
    // id, which now gets `g1`. Closing it would mark the learner's brand-new goal as done.
    let learners_now = file("type: progress\ngoals: [\"Learn phrasal verbs\"]\n");
    let stale = ProgressOps {
        close_goals: vec![closing("g1", "done")],
        ..no_ops()
    };

    let (written, _) = applied(Some(&learners_now), &stale, &nobody());

    assert_eq!(
        goals(&written),
        [row("g1", "Learn phrasal verbs", "active", today())]
    );

    // The same for a goal the pass adds itself: it is never closed in the pass that adds it.
    let added = ProgressOps {
        add_goals: texts(&["Order food"]),
        close_goals: vec![closing("g1", "done")],
        ..no_ops()
    };

    let (written, _) = applied(None, &added, &nobody());

    assert_eq!(
        goals(&written),
        [row("g1", "Order food", "active", today())]
    );
}

// ---------------------------------------------------------------- audit: any pass

/// A seeded xorshift generator, for the hypothesis property.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let bound = u64::try_from(bound).expect("a bound");
        usize::try_from(self.0 % bound).expect("an index")
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const PROPERTY_TITLES: [&str; 4] = [
    "Learn phrasal verbs",
    "Order food",
    "Hold a job interview",
    "Read a novel",
];
const PROPERTY_ADDS: [&str; 6] = [
    "Learn phrasal verbs",
    "Order food",
    "Hold a job interview",
    "Read a novel",
    "talk about MY weekend",
    "  ",
];
const PROPERTY_IDS: [Option<&str>; 5] = [None, Some("g1"), Some("g2"), Some("g3"), Some("mine")];
const PROPERTY_CLOSE_IDS: [&str; 6] = ["g1", "g2", "g3", "g4", "g6", "mine"];
const STATUSES: [&str; 3] = ["active", "done", "dropped"];

type LearnerGoal = (&'static str, &'static str, Option<&'static str>);

/// The learner's file of these goals, as `join_front_matter` writes it.
fn learner_file(learner_goals: &[LearnerGoal]) -> String {
    let goals_value: Vec<Value> = learner_goals
        .iter()
        .map(|(title, status, id)| {
            let mut entries = vec![(text("title"), text(title)), (text("status"), text(status))];
            if let Some(id) = id {
                entries.push((text("id"), text(id)));
            }
            Value::Map(Arc::new(entries))
        })
        .collect();
    let front = vec![
        ("type".to_owned(), text("progress")),
        ("goals".to_owned(), Value::Seq(Arc::new(goals_value))),
    ];
    join_front_matter(&front, LEARNER_BODY).expect("the goals are written")
}

/// A goal, for the property's messages.
fn shown_goal(goal: &Goal) -> String {
    format!(
        "({:?}, {:?}, {}, {:?})",
        goal.id,
        goal.title,
        goal_status(goal),
        goal.since
    )
}

/// The property's checks on one pass; what failed, if anything.
fn any_pass_differs(
    learner_goals: &[LearnerGoal],
    close: &[(&str, &str)],
    written: &str,
) -> Option<String> {
    let body = split_front_matter(written).map(|(_, body)| body);
    if body != Ok(LEARNER_BODY) {
        return Some(format!("the learner's body is now {body:?}"));
    }
    let after = match read_progress(Some(written)) {
        Ok(data) => data.goals,
        Err(error) => return Some(format!("unreadable: {}", described(&error))),
    };
    if after.len() < learner_goals.len() {
        return Some(format!("{} goals left", after.len()));
    }
    let closed: Vec<&str> = close.iter().map(|(id, _)| *id).collect();
    for ((title, status, id), goal) in learner_goals.iter().zip(&after) {
        let Some(given_id) = goal.id.as_deref() else {
            return Some(format!("{} has no id", shown_goal(goal)));
        };
        if goal.title != *title || id.is_some_and(|id| id != given_id) {
            return Some(format!("{} was {title:?} {id:?}", shown_goal(goal)));
        }
        if goal_status(goal) != *status && (*status != "active" || !closed.contains(&given_id)) {
            return Some(format!("{} was {status}", shown_goal(goal)));
        }
    }
    let before: Vec<String> = learner_goals
        .iter()
        .map(|(title, ..)| casefold(title))
        .collect();
    let mut added: Vec<String> = Vec::new();
    for goal in &after[learner_goals.len()..] {
        let folded = casefold(&goal.title);
        let fresh =
            goal.since == Some(today()) && !before.contains(&folded) && !added.contains(&folded);
        if !fresh || goal.title != strip(&goal.title) {
            return Some(format!("{} added", shown_goal(goal)));
        }
        added.push(folded);
    }
    None
}

#[test]
fn test_any_pass_keeps_every_goal_the_learner_wrote() {
    // The anti-goal as a property: whatever the model asks, no goal is removed, retitled or
    // reopened, a closed goal stays closed, and the learner's body is untouched.
    let mut rng = Rng(0x5eed_0f00_d1ce_b00c);
    let mut wrong = Vec::new();
    for case in 0..300 {
        let learner_goals: Vec<LearnerGoal> = (0..rng.below(6))
            .map(|_| {
                (
                    *rng.pick(&PROPERTY_TITLES),
                    *rng.pick(&STATUSES),
                    *rng.pick(&PROPERTY_IDS),
                )
            })
            .collect();
        let add: Vec<&str> = (0..rng.below(3))
            .map(|_| *rng.pick(&PROPERTY_ADDS))
            .collect();
        let close: Vec<(&str, &str)> = (0..rng.below(4))
            .map(|_| (*rng.pick(&PROPERTY_CLOSE_IDS), *rng.pick(&STATUSES[1..])))
            .collect();
        let ops = ProgressOps {
            add_goals: texts(&add),
            close_goals: close
                .iter()
                .map(|(id, status)| closing(id, status))
                .collect(),
            ..no_ops()
        };
        let (written, _) = applied(Some(&learner_file(&learner_goals)), &ops, &nobody());
        if let Some(why) = any_pass_differs(&learner_goals, &close, &written) {
            wrong.push(format!(
                "#{case} ({learner_goals:?}, add {add:?}, close {close:?}): {why}"
            ));
        }
    }
    report(&wrong, 300, "passes");
}

// ---------------------------------------------------------------- test_notebook_memory.py

const HEADER: &str = "What you know about this learner from their learning folder:";
const INTERVIEW: &str = "Hold a 15-minute job interview in English";
const RESTAURANT: &str = "Order food in a restaurant";
const FOCUS: &str = "Irregular past forms when telling stories.";
const SUMMARY: &str = "Hablaste de una entrevista de trabajo y contaste tu experiencia en ventas.";
const LAST: &str = "- Last session: ";

fn goal(id: &str, title: &str, status: GoalStatus) -> Goal {
    Goal {
        id: Some(id.to_owned()),
        title: title.to_owned(),
        status,
        since: None,
        extra: Vec::new(),
    }
}

/// `ProgressData(goals=..., focus=...)`.
fn progress(goals: Vec<Goal>, focus: Option<&str>) -> ProgressData {
    ProgressData {
        goals,
        focus: focus.map(str::to_owned),
        advice: Vec::new(),
        updated: None,
        extra: Vec::new(),
    }
}

/// The tests' `PROGRESS`.
fn learner_progress() -> ProgressData {
    let mut interview = goal("g1", INTERVIEW, GoalStatus::Active);
    interview.since = Some(today());
    let mut data = progress(
        vec![
            interview,
            goal("g2", "Learn phrasal verbs", GoalStatus::Done),
            goal("g3", "Read a novel in English", GoalStatus::Dropped),
            goal("g4", RESTAURANT, GoalStatus::Active),
        ],
        Some(FOCUS),
    );
    data.advice = texts(&["Before each answer, think of the verb's past form first."]);
    data
}

fn count(key: &str, label: &str, sessions: i64, examples: &[&str]) -> KeyCount {
    KeyCount {
        key: key.to_owned(),
        label: label.to_owned(),
        sessions,
        examples: texts(examples),
    }
}

/// The tests' `COUNTS`.
fn counts() -> Vec<KeyCount> {
    vec![
        count(
            "past-simple-irregular",
            "Irregular past simple",
            4,
            &["I goed \u{2192} I went"],
        ),
        count("articles", "Articles", 3, &[]),
    ]
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

#[test]
fn test_memory_max_chars() {
    assert_eq!(MEMORY_MAX_CHARS, 1500);
}

#[test]
fn test_memory_block_empty_and_capped() {
    assert_eq!(memory_block(None, &[], None), "");
    assert_eq!(
        memory_block(Some(&progress(Vec::new(), None)), &[], None),
        ""
    );
    assert_eq!(
        memory_block(Some(&progress(Vec::new(), Some(""))), &[], Some("")),
        ""
    );

    let summary: String = format!("{SUMMARY} ")
        .repeat(40)
        .chars()
        .take(3000)
        .collect();
    assert_eq!(chars(&summary), 3000);

    let block = memory_block(Some(&learner_progress()), &counts(), Some(&summary));

    assert!(chars(&block) <= CAP, "{} characters", chars(&block));
    let lines = splitlines(&block, false);
    assert_eq!(lines[0], HEADER);
    assert!(lines.contains(&format!("- Goals: {INTERVIEW}; {RESTAURANT}").as_str()));
    assert!(lines.contains(&format!("- Focus: {FOCUS}").as_str()));
    assert!(lines.contains(
        &"- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)"
    ));
    // The summary is shortened first: its line is still there, with the summary's start.
    let start: String = summary.chars().take(200).collect();
    assert!(lines[lines.len() - 1].starts_with(&format!("{LAST}{start}")));
}

#[test]
fn test_memory_block_lines() {
    let block = memory_block(Some(&learner_progress()), &counts(), Some(SUMMARY));

    assert_eq!(
        splitlines(&block, false),
        [
            HEADER.to_owned(),
            format!("- Goals: {INTERVIEW}; {RESTAURANT}"),
            format!("- Focus: {FOCUS}"),
            "- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)"
                .to_owned(),
            format!("- Last session: {SUMMARY}"),
        ]
    );
}

#[test]
fn test_memory_block_omits_the_empty_lines() {
    assert_eq!(
        splitlines(&memory_block(None, &[], Some(SUMMARY)), false),
        [HEADER.to_owned(), format!("- Last session: {SUMMARY}")]
    );
    assert_eq!(
        splitlines(
            &memory_block(Some(&progress(Vec::new(), Some(FOCUS))), &[], None),
            false
        ),
        [HEADER.to_owned(), format!("- Focus: {FOCUS}")]
    );
    assert_eq!(
        splitlines(&memory_block(None, &counts(), None), false),
        [
            HEADER,
            "- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)"
        ]
    );
    let goals_only = progress(vec![goal("g1", INTERVIEW, GoalStatus::Active)], None);
    assert_eq!(
        splitlines(&memory_block(Some(&goals_only), &[], None), false),
        [HEADER.to_owned(), format!("- Goals: {INTERVIEW}")]
    );
}

#[test]
fn test_memory_block_keeps_up_to_five_goals_and_mistakes() {
    let seven = (1..8)
        .map(|n| goal(&format!("g{n}"), &format!("Goal {n}"), GoalStatus::Active))
        .collect();
    let six: Vec<KeyCount> = (1..7)
        .map(|n| count(&format!("key-{n}"), &format!("Mistake {n}"), 10 - n, &[]))
        .collect();

    let block = memory_block(Some(&progress(seven, None)), &six, None);

    assert_eq!(
        splitlines(&block, false),
        [
            HEADER,
            "- Goals: Goal 1; Goal 2; Goal 3; Goal 4; Goal 5",
            "- Recurring mistakes: Mistake 1 (9 sessions); Mistake 2 (8 sessions); Mistake 3 (7 sessions); Mistake 4 (6 sessions); Mistake 5 (5 sessions)",
        ]
    );
}

#[test]
fn test_memory_block_skips_closed_goals() {
    let data = progress(
        vec![
            goal("g1", "Learn phrasal verbs", GoalStatus::Done),
            goal("g2", INTERVIEW, GoalStatus::Active),
        ],
        Some(FOCUS),
    );

    let block = memory_block(Some(&data), &[], None);

    assert_eq!(
        splitlines(&block, false),
        [
            HEADER.to_owned(),
            format!("- Goals: {INTERVIEW}"),
            format!("- Focus: {FOCUS}")
        ]
    );
}

// ---------------------------------------------------------------- audit: rulings and the cap

#[test]
fn test_memory_block_lists_one_off_mistakes_in_the_singular() {
    // Ruling: the 5 most frequent keys whatever their count, "1 session" in the singular.
    let two = [
        count("articles", "Articles", 2, &[]),
        count("word-order", "Word order", 1, &[]),
    ];

    assert_eq!(
        splitlines(&memory_block(None, &two, None), false),
        [
            HEADER,
            "- Recurring mistakes: Articles (2 sessions); Word order (1 session)"
        ]
    );
}

#[test]
fn test_memory_block_of_closed_goals_only_is_empty() {
    let mut data = progress(
        vec![
            goal("g1", "Learn phrasal verbs", GoalStatus::Done),
            goal("g2", INTERVIEW, GoalStatus::Dropped),
        ],
        None,
    );
    data.advice = texts(&["Read aloud."]); // advice is not part of the memory

    assert_eq!(memory_block(Some(&data), &[], None), "");
    assert_eq!(memory_block(Some(&data), &[], Some("   \n ")), "");
}

#[test]
fn test_memory_block_shortened_summary_ends_with_an_ellipsis() {
    let summary = "x".repeat(3000);

    let block = memory_block(Some(&learner_progress()), &counts(), Some(&summary));

    assert_eq!(chars(&block), CAP);
    let lines = splitlines(&block, false);
    let last = lines[lines.len() - 1];
    assert!(last.starts_with(LAST), "{last:?}");
    assert!(last.ends_with('\u{2026}'), "{last:?}");
    let kept = last
        .strip_prefix(LAST)
        .and_then(|rest| rest.strip_suffix('\u{2026}'))
        .expect("the summary's line");
    assert!(summary.starts_with(kept));
    let without = memory_block(Some(&learner_progress()), &counts(), None);
    assert!(block.starts_with(&format!("{without}\n")));
}

/// `_focus_leaving`: a focus long enough that `room` characters are left for the summary.
fn focus_leaving(room: usize) -> ProgressData {
    let used = chars(&memory_block(
        Some(&progress(Vec::new(), Some("x"))),
        &[],
        None,
    )) - 1;
    let focus = "x".repeat(CAP - used - 1 - chars(LAST) - room);
    progress(Vec::new(), Some(&focus))
}

#[test]
fn test_memory_block_drops_the_summary_when_nothing_of_it_fits() {
    for room in [0, 1] {
        let data = focus_leaving(room);
        let without = memory_block(Some(&data), &[], None);

        let block = memory_block(Some(&data), &[], Some("Hablaste de tu trabajo."));

        assert_eq!(block, without, "room {room}");
        assert!(!block.contains(LAST), "room {room}");
        assert!(chars(&block) <= CAP, "room {room}");
    }
}

#[test]
fn test_memory_block_with_room_for_one_character_of_summary() {
    let block = memory_block(
        Some(&focus_leaving(2)),
        &[],
        Some("Hablaste de tu trabajo."),
    );

    assert_eq!(chars(&block), CAP);
    assert!(block.ends_with(&format!("\n{LAST}H\u{2026}")), "{block:?}");
}

#[test]
fn test_memory_block_over_the_cap_without_a_summary_keeps_the_goals_line() {
    // A learner's very long focus: the block is still cut to the cap, goals first.
    let five: Vec<Goal> = (1..6)
        .map(|n| {
            goal(
                &format!("g{n}"),
                &n.to_string().repeat(200),
                GoalStatus::Active,
            )
        })
        .collect();
    let goals_line = format!(
        "- Goals: {}",
        five.iter()
            .map(|goal| goal.title.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    );
    let data = progress(five, Some(&"f".repeat(2000)));

    let block = memory_block(Some(&data), &counts(), Some(SUMMARY));

    assert!(chars(&block) <= CAP);
    let lines = splitlines(&block, false);
    assert_eq!(lines[0], HEADER);
    assert_eq!(lines[1], goals_line);
}

// ---------------------------------------------------------------- the rulings and the API

#[test]
fn broken_progress_error_displays_its_line_first() {
    let error = broken(&file("type: progress\ngoals: [\n"));
    let line = error.line.expect("the line is known");
    assert!(!error.escaped);
    assert_eq!(error.to_string(), format!("Line {line}: {}", error.message));

    let typed = broken(&file("type: progress\ngoals: 3\n"));
    assert_eq!(
        parts(&typed),
        (
            "goals: Input should be a valid list".to_owned(),
            None,
            false
        )
    );
    assert_eq!(typed.to_string(), "goals: Input should be a valid list");

    let unclosed = broken("---\ntype: progress\n");
    assert_eq!(
        parts(&unclosed),
        (
            "The front matter has no closing `---` line.".to_owned(),
            Some(1),
            false
        )
    );
    assert_eq!(
        unclosed.to_string(),
        "Line 1: The front matter has no closing `---` line."
    );
}

#[test]
fn an_impossible_date_escapes_as_python_s_value_error() {
    // Python's `ValueError` from `datetime.date`, which no caller caught.
    let text = file("type: progress\ngoals:\n  - title: T\n    since: 2026-02-30\n");
    let message = "day 30 must be in range 1..28 for month 2 in year 2026".to_owned();

    let error = broken(&text);

    assert_eq!(parts(&error), (message.clone(), None, true));
    assert_eq!(error.to_string(), message);
    let refused = apply_refused(Some(&text), &adding(&["Order food"]), &nobody());
    assert_eq!(parts(&refused), (message, None, true));
    let FrontMatterError { escaped, .. } = split_front_matter(&text).expect_err("it escapes");
    assert!(escaped, "the front matter's own error escaped too");
}

#[test]
fn writing_a_value_that_holds_itself_is_broken_not_a_recursion() {
    // Python raised `RecursionError` writing the goals again (ruling).
    let text = file("type: progress\ngoals:\n  - title: T\n    mine: &a [1, *a]\n");
    let data = read(&text);
    let [(key, Value::Seq(items))] = data.goals[0].extra.as_slice() else {
        panic!("the extra is {:?}", data.goals[0].extra);
    };
    assert_eq!(key, "mine");
    assert_eq!(
        items.as_slice(),
        [Value::Int("1".to_owned()), Value::Recursive]
    );

    let error = apply_refused(Some(&text), &no_ops(), &nobody());

    assert_eq!(parts(&error), (cannot_write_itself(), None, false));

    // A goal the pass does not change keeps its lines, as Python wrote them.
    let goal_lines = "  - id: g1\n    title: T\n    status: active\n    since: 2026-11-20\n    mine: &a {k: *a}\n";
    let kept = file(&format!("type: progress\ngoals:\n{goal_lines}"));

    let (written, _) = applied(Some(&kept), &no_ops(), &nobody());

    assert_eq!(
        written,
        file(&format!(
            "type: progress\ngoals:\n{goal_lines}updated: '2026-12-01T15:53:10-03:00'\n"
        ))
    );
    let error = apply_refused(Some(&kept), &adding(&["Order food"]), &nobody());
    assert_eq!(parts(&error), (cannot_write_itself(), None, false));
}

#[test]
fn a_fresh_nan_in_a_goal_the_pass_does_not_change_keeps_its_lines() {
    // Audit: `!!float nan` is a NaN of its own, unequal to itself. Python compares the goal's dump
    // with the goal's own extras, the same objects, so the goals are unchanged and their lines
    // (the learner's comment, the flow list, the tag) stay as written.
    for value in [
        "!!float nan",
        "[1, !!float NaN]",
        "{k: !!float nan}",
        "!!set {!!float nan}",
    ] {
        let goal_lines = format!(
            "  - id: g1\n    title: T   # mine\n    status: active\n    since: 2026-11-20\n    mine: {value}\n"
        );
        let text = file(&format!("type: progress\ngoals:\n{goal_lines}"));

        let (written, _) = applied(Some(&text), &with_focus("Articles."), &nobody());

        assert_eq!(
            written,
            file(&format!(
                "type: progress\ngoals:\n{goal_lines}focus: Articles.\nupdated: '2026-12-01T15:53:10-03:00'\n"
            )),
            "{value}"
        );
    }
}

#[test]
fn a_goal_holding_itself_that_the_pass_does_not_change_keeps_its_line() {
    // Audit: the goal's dump holds the goal's own mapping (or the goals list holding it), the
    // same object, so Python found the goals unchanged and wrote the file; only a pass that
    // writes the goals again recursed (ruling: "cannot be written").
    let goals_lines = [
        "goals:\n  - &g {id: g1, title: T, status: active, since: 2026-11-20, me: *g}   # mine\n",
        "goals: &l [{id: g1, title: T, status: active, since: 2026-11-20, up: *l}]   # mine\n",
    ];
    for lines in goals_lines {
        let text = file(&format!("type: progress\n{lines}focus: Mine\n"));

        let (written, owned) = applied(Some(&text), &with_focus("Articles."), &nobody());

        assert_eq!(
            written,
            file(&format!(
                "type: progress\n{lines}focus: Mine\nupdated: '2026-12-01T15:53:10-03:00'\n"
            )),
            "{lines:?}"
        );
        assert_eq!(owned, wrote(None, Some(&[])), "{lines:?}");
        let error = apply_refused(Some(&text), &adding(&["Order food"]), &nobody());
        assert_eq!(
            parts(&error),
            (cannot_write_itself(), None, false),
            "{lines:?}"
        );
    }
}

/// `levels` anchored lists (at most 26), each of nine aliases of the one before: 9^levels
/// strings once expanded.
fn alias_bomb_of(levels: u8) -> String {
    let names: Vec<char> = (b'a'..b'a' + levels).map(char::from).collect();
    let mut lists = vec![format!("&a [{}]", ["lol"; 9].join(", "))];
    for pair in names.windows(2) {
        let aliases = vec![format!("*{}", pair[0]); 9].join(", ");
        lists.push(format!("&{} [{aliases}]", pair[1]));
    }
    format!("[{}]", lists.join(", "))
}

/// Nine anchored lists, each of nine aliases of the one before: 9^9 strings once expanded.
fn alias_bomb() -> String {
    alias_bomb_of(9)
}

#[test]
fn apply_progress_on_an_alias_bomb_answers_in_bounded_time() {
    // Python read it at once, then `model_dump` expanded it and never finished (ruling).
    let bomb_of = |levels: usize| alias_bomb_of(u8::try_from(levels).expect("a few levels"));
    let progress_of = |levels: usize| {
        let bomb = bomb_of(levels);
        file(&format!(
            "type: progress\ngoals:\n  - title: Learn\n    bomb: {bomb}\nfocus: Mine\n"
        ))
    };
    let text = progress_of(9);

    let started = Instant::now();
    let data = read(&text);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "read_progress took {elapsed:?}");
    assert_eq!(data.goals[0].title, "Learn");
    let keys: Vec<&str> = data.goals[0]
        .extra
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(keys, ["bomb"]);

    // The goal gets an id and a day: its lines are written again.
    scaling_support::assert_grows_at_most(
        "apply_progress, the goal's lines written again",
        (7, 9),
        scaling_support::BOUNDED,
        |levels| {
            let text = progress_of(levels);
            let (took, error) =
                scaling_support::timed(|| apply_refused(Some(&text), &no_ops(), &nobody()));
            assert_eq!(
                parts(&error),
                (cannot_write(&EmitError::TooLarge), None, false)
            );
            assert_eq!(
                error.message,
                "The front matter cannot be written: the YAML would be too large"
            );
            took
        },
    );

    scaling_support::assert_grows_at_most(
        "apply_progress, a goal added",
        (7, 9),
        scaling_support::BOUNDED,
        |levels| {
            let bomb = bomb_of(levels);
            let with_id = file(&format!(
                "type: progress\ngoals:\n  - id: g1\n    title: Learn\n    since: 2026-11-20\n    bomb: {bomb}\nfocus: Mine\n"
            ));
            let (took, error) = scaling_support::timed(|| {
                apply_refused(Some(&with_id), &adding(&["Order food"]), &nobody())
            });
            assert_eq!(
                parts(&error),
                (cannot_write(&EmitError::TooLarge), None, false)
            );
            took
        },
    );
}

#[test]
fn apply_progress_keeps_an_alias_bomb_in_goals_it_does_not_change() {
    // Python's `model_dump` expanded the bomb only to compare the goals, and never finished; the
    // goals are unchanged, so as Python meant it, their lines stay as written (ruling).
    let bomb = alias_bomb();
    let goal_lines =
        format!("  - id: g1\n    title: Learn\n    since: 2026-11-20\n    bomb: {bomb}\n");
    let text = file(&format!(
        "type: progress\ngoals:\n{goal_lines}focus: Mine\n"
    ));

    let started = Instant::now();
    let (written, owned) = applied(Some(&text), &no_ops(), &nobody());
    let elapsed = started.elapsed();

    assert!(elapsed < BUDGET, "apply_progress took {elapsed:?}");
    assert_eq!(
        written,
        file(&format!(
            "type: progress\ngoals:\n{goal_lines}focus: Mine\nupdated: '2026-12-01T15:53:10-03:00'\n"
        ))
    );
    assert_eq!(owned, wrote(None, Some(&[])));
}

#[test]
fn a_front_matter_nested_too_deeply_is_broken() {
    // Python read 1001 levels; the YAML reader refuses more than 1000 (ruling).
    let text = file(&format!(
        "mine: {}{}\ntype: progress\n",
        "[".repeat(1001),
        "]".repeat(1001)
    ));
    let expected = ("the YAML is nested too deeply".to_owned(), Some(2), false);

    assert_eq!(parts(&broken(&text)), expected);
    assert_eq!(
        parts(&apply_refused(Some(&text), &no_ops(), &nobody())),
        expected
    );
}

#[test]
fn goal_yaml_is_model_dump() {
    // The fields in their order, then the extras in theirs: `model_dump()`.
    let data = read(&file(
        "goals:\n  - why: for my job\n    title: T\n    since: 2026-11-20\n    n: 3\n  - id: g2\n    title: U\n    status: done\n",
    ));

    let first = Value::Map(Arc::new(vec![
        (text("id"), Value::Null),
        (text("title"), text("T")),
        (text("status"), text("active")),
        (text("since"), Value::Date(day(2026, 11, 20))),
        (text("why"), text("for my job")),
        (text("n"), Value::Int("3".to_owned())),
    ]));
    let second = Value::Map(Arc::new(vec![
        (text("id"), text("g2")),
        (text("title"), text("U")),
        (text("status"), text("done")),
        (text("since"), Value::Null),
    ]));
    assert_eq!(goal_yaml(&data.goals[0]), first);
    assert_eq!(goal_yaml(&data.goals[1]), second);
    assert!(goal_yaml(&data.goals[0]).py_eq(&first));
}

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    constants: Constants,
    scenarios: Vec<Scenario>,
    files: Vec<FileCase>,
    apply: Vec<ApplyCase>,
    ops: Vec<OpsCase>,
    memory: Vec<MemoryCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    pydantic: String,
    python: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Constants {
    progress_body: String,
    goal_title_max: u64,
    memory_max_chars: u64,
}

type DateJson = (i32, u32, u32);

/// A datetime: its naive fields (to the microsecond), and its offset in seconds east of UTC.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DateTimeJson {
    naive: (i32, u32, u32, u32, u32, u32, u32),
    offset: Option<i32>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct OpsJson {
    add_goals: Vec<String>,
    close_goals: Vec<(String, String)>,
    focus: Option<String>,
    advice: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WroteJson {
    focus: Option<String>,
    advice: Option<Vec<String>>,
}

/// The passes every file goes through.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    name: String,
    ops: OpsJson,
    wrote: WroteJson,
    today: DateJson,
    now: DateTimeJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCase {
    name: String,
    text: String,
    read: ReadAnswer,
    /// One per scenario, in order.
    passes: Vec<PassAnswer>,
}

/// What `read_progress` answered: `data`, or `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadAnswer {
    data: Option<DataJson>,
    error: Option<Raised>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DataJson {
    goals: Vec<GoalJson>,
    focus: Option<String>,
    advice: Vec<String>,
    updated: Option<DateTimeJson>,
    extra: Vec<(String, Json)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalJson {
    id: Option<String>,
    title: String,
    status: String,
    since: Option<DateJson>,
    extra: Vec<(String, Json)>,
}

/// What Python raised: a `BrokenProgressError` (`message`, `line`), or another exception (`str`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    message: Option<String>,
    line: Option<u64>,
    #[serde(rename = "str")]
    shown: Option<String>,
}

/// What `apply_progress` answered: the `written` text and what the agent `owned`, or `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PassAnswer {
    written: Option<String>,
    owned: Option<WroteJson>,
    error: Option<Raised>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyCase {
    name: String,
    text: Option<String>,
    ops: OpsJson,
    wrote: WroteJson,
    today: DateJson,
    now: DateTimeJson,
    written: Option<String>,
    owned: Option<WroteJson>,
    error: Option<Raised>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpsCase {
    name: String,
    text: String,
    ops: Option<OpsJson>,
    /// Every problem, in pydantic's order.
    errors: Option<Vec<IssueJson>>,
}

/// A text as `[text, times]` pieces, joined.
type Pieces = Vec<(String, usize)>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCase {
    name: String,
    progress: Option<MemoryProgress>,
    counts: Vec<(String, String, i64)>,
    summary: Option<Pieces>,
    block: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryProgress {
    /// `[title, status]`.
    goals: Vec<(String, String)>,
    focus: Option<Pieces>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- building the arguments

fn date_of((year, month, of_month): DateJson) -> NaiveDate {
    day(year, month, of_month)
}

fn naive_of(json: &DateTimeJson) -> NaiveDateTime {
    let (year, month, of_month, hour, minute, second, micro) = json.naive;
    day(year, month, of_month)
        .and_hms_micro_opt(hour, minute, second, micro)
        .unwrap_or_else(|| panic!("the golden's time {:?} is a time", json.naive))
}

fn offset_of(seconds: i32) -> FixedOffset {
    FixedOffset::east_opt(seconds).unwrap_or_else(|| panic!("{seconds} is an offset"))
}

fn py_datetime_of(json: &DateTimeJson) -> PyDateTime {
    PyDateTime {
        naive: naive_of(json),
        offset: json.offset.map(offset_of),
    }
}

fn now_of(json: &DateTimeJson) -> DateTime<FixedOffset> {
    let offset = offset_of(json.offset.expect("the clock has an offset"));
    offset
        .from_local_datetime(&naive_of(json))
        .single()
        .expect("a time")
}

fn ops_of(json: &OpsJson) -> ProgressOps {
    ProgressOps {
        add_goals: json.add_goals.clone(),
        close_goals: json
            .close_goals
            .iter()
            .map(|(id, status)| closing(id, status))
            .collect(),
        focus: json.focus.clone(),
        advice: json.advice.clone(),
    }
}

fn wrote_of(json: &WroteJson) -> AgentWrote {
    AgentWrote {
        focus: json.focus.clone(),
        advice: json.advice.clone(),
    }
}

/// `apply_progress`'s arguments, built.
struct Args {
    ops: ProgressOps,
    wrote: AgentWrote,
    today: NaiveDate,
    now: DateTime<FixedOffset>,
}

fn args_of(ops: &OpsJson, wrote: &WroteJson, today: DateJson, now: &DateTimeJson) -> Args {
    Args {
        ops: ops_of(ops),
        wrote: wrote_of(wrote),
        today: date_of(today),
        now: now_of(now),
    }
}

// ---------------------------------------------------------------- comparing values

fn hex(bytes: &[u8]) -> String {
    let mut shown = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(shown, "{byte:02x}");
    }
    shown
}

/// How `actual` differs from the golden's `expected`, if it does (`record_progress.py` describes
/// the tags). An empty `!!omap` or `!!pairs` is Python's empty list, `[]` in the golden: the
/// loader keeps it as an empty `Pairs` (Task 2's golden), which `py_eq` and the emitter treat as
/// `[]`.
fn differs(actual: &Value, expected: &Json) -> Option<String> {
    let same = match (expected, actual) {
        (Json::Null, Value::Null) => true,
        (Json::Bool(flag), Value::Bool(ours)) => flag == ours,
        (Json::String(text), Value::Str(ours)) => text == ours,
        (Json::Array(items), Value::Seq(ours)) => return items_differ(ours, items),
        (Json::Array(items), Value::Pairs(pairs)) => items.is_empty() && pairs.is_empty(),
        (Json::Object(object), _) if object.len() == 1 => {
            let (tag, inner) = object.iter().next()?;
            return tagged_differs(actual, tag, inner);
        }
        _ => false,
    };
    (!same).then(|| format!("{} where Python has {expected}", actual.repr()))
}

fn tagged_differs(actual: &Value, tag: &str, inner: &Json) -> Option<String> {
    let same = match (tag, actual) {
        ("int", Value::Int(digits)) => inner.as_str() == Some(digits.as_str()),
        ("float", Value::Float(float)) => inner.as_str() == Some(float_repr(*float).as_str()),
        ("binary", Value::Binary(bytes)) => inner.as_str() == Some(hex(bytes).as_str()),
        ("date", Value::Date(date)) => serde_json::from_value::<DateJson>(inner.clone())
            .is_ok_and(|want| date_of(want) == *date),
        ("datetime", Value::DateTime(datetime)) => {
            serde_json::from_value::<DateTimeJson>(inner.clone())
                .is_ok_and(|want| py_datetime_of(&want) == *datetime)
        }
        ("map", Value::Map(entries)) | ("pairs", Value::Pairs(entries)) => {
            return entries_differ(entries, inner);
        }
        ("set", Value::Set(items)) => return set_differs(items, inner),
        ("recursive", Value::Recursive) => true,
        _ => false,
    };
    (!same).then(|| format!("{} where Python has {{{tag:?}: {inner}}}", actual.repr()))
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

fn entries_differ(entries: &[(Value, Value)], expected: &Json) -> Option<String> {
    let Some(expected) = expected.as_array() else {
        return Some(format!("the golden's entries {expected} are no list"));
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

/// A set's items in any order: Python's order is its hashes'.
fn set_differs(items: &[Value], expected: &Json) -> Option<String> {
    let Some(expected) = expected.as_array() else {
        return Some(format!("the golden's set {expected} is no list"));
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
        let Some(index) = unmatched
            .iter()
            .position(|item| differs(item, want).is_none())
        else {
            return Some(format!("the set lacks {want}"));
        };
        unmatched.swap_remove(index);
    }
    None
}

/// How extras differ from Python's: their keys in order, then each value.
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

fn goal_differs(goal: &Goal, want: &GoalJson) -> Option<String> {
    let ours = (
        goal.id.as_deref(),
        goal.title.as_str(),
        goal_status(goal),
        goal.since,
    );
    let theirs = (
        want.id.as_deref(),
        want.title.as_str(),
        want.status.as_str(),
        want.since.map(date_of),
    );
    if ours != theirs {
        return Some(format!("{ours:?} where Python has {theirs:?}"));
    }
    meta_differs(&goal.extra, &want.extra).map(|why| format!("extra {why}"))
}

fn data_differs(data: &ProgressData, want: &DataJson) -> Option<String> {
    if data.goals.len() != want.goals.len() {
        return Some(format!(
            "{} goals where Python has {}",
            data.goals.len(),
            want.goals.len()
        ));
    }
    let goal_why =
        data.goals
            .iter()
            .zip(&want.goals)
            .enumerate()
            .find_map(|(index, (goal, want))| {
                goal_differs(goal, want).map(|why| format!("goals[{index}]: {why}"))
            });
    if goal_why.is_some() {
        return goal_why;
    }
    if data.focus != want.focus || data.advice != want.advice {
        return Some(format!(
            "focus {:?} and advice {:?} where Python has {:?} and {:?}",
            data.focus, data.advice, want.focus, want.advice
        ));
    }
    let updated = want.updated.as_ref().map(py_datetime_of);
    if data.updated != updated {
        return Some(format!(
            "updated {:?} where Python has {updated:?}",
            data.updated
        ));
    }
    meta_differs(&data.extra, &want.extra).map(|why| format!("extra {why}"))
}

// ---------------------------------------------------------------- comparing outcomes

/// What Python raised, as the error says it: a `BrokenProgressError` as itself; the
/// `RecursionError` of writing a value that holds itself as the emitter's refusal (ruling); any
/// other exception as escaped.
fn expected_parts(raised: &Raised) -> (String, Option<u64>, bool) {
    match raised.class.as_str() {
        "BrokenProgressError" => (
            raised.message.clone().unwrap_or_default(),
            raised.line,
            false,
        ),
        "RecursionError" => (cannot_write_itself(), None, false),
        _ => (raised.shown.clone().unwrap_or_default(), None, true),
    }
}

fn error_differs(error: &BrokenProgressError, raised: &Raised) -> Option<String> {
    let expected = expected_parts(raised);
    if parts(error) != expected {
        return Some(format!(
            "{} where Python raised {} ({expected:?})",
            described(error),
            raised.class
        ));
    }
    let shown = error.to_string();
    let wanted = match error.line {
        Some(line) => format!("Line {line}: {}", error.message),
        None => error.message.clone(),
    };
    (shown != wanted).then(|| format!("displays {shown:?}, not {wanted:?}"))
}

fn raised_text(raised: &Raised) -> String {
    format!(
        "{} {:?}",
        raised.class,
        raised.message.as_ref().or(raised.shown.as_ref())
    )
}

fn read_differs(text: &str, answer: &ReadAnswer) -> Option<String> {
    match (read_progress(Some(text)), &answer.data, &answer.error) {
        (Ok(data), Some(want), None) => data_differs(&data, want),
        (Err(error), None, Some(raised)) => error_differs(&error, raised),
        (Ok(data), None, Some(raised)) => Some(format!(
            "read, {} goals, where Python raised {}",
            data.goals.len(),
            raised_text(raised)
        )),
        (Err(error), Some(_), None) => Some(format!("{} where Python read it", described(&error))),
        _ => Some("the golden holds neither data nor an error".to_owned()),
    }
}

/// What differs between `apply_progress`'s outcome and Python's.
fn pass_differs(
    given: Option<&str>,
    args: &Args,
    written: Option<&str>,
    owned: Option<&WroteJson>,
    error: Option<&Raised>,
) -> Option<String> {
    let outcome = apply_progress(given, &args.ops, &args.wrote, args.today, args.now);
    match (outcome, written, owned, error) {
        (Ok((ours, our_owned)), Some(theirs), Some(owned), None) => {
            if ours != theirs {
                return Some(format!("wrote\n{ours:?}\nwhere Python wrote\n{theirs:?}"));
            }
            let expected = wrote_of(owned);
            (our_owned != expected)
                .then(|| format!("owns {our_owned:?} where Python owns {expected:?}"))
        }
        (Err(ours), None, None, Some(raised)) => error_differs(&ours, raised),
        (Ok((ours, _)), None, None, Some(raised)) => Some(format!(
            "wrote {:?} where Python raised {}",
            short(&ours),
            raised_text(raised)
        )),
        (Err(ours), Some(_), Some(_), None) => {
            Some(format!("{} where Python wrote the file", described(&ours)))
        }
        _ => Some("the golden holds neither a text nor an error".to_owned()),
    }
}

/// The start of a text, for the messages.
fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(100).collect();
    if shown.len() < text.len() {
        shown.push('\u{2026}');
    }
    shown
}

fn report(wrong: &[String], total: usize, what: &str) {
    let mut shown = wrong
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if wrong.len() > SHOWN {
        let _ = write!(shown, "\n... and {} more", wrong.len() - SHOWN);
    }
    assert!(
        wrong.is_empty(),
        "{} of {total} {what} differ from Python:\n{shown}",
        wrong.len()
    );
}

// ---------------------------------------------------------------- the golden's tests

#[test]
fn the_golden_is_pyyaml_6_0_3_and_pydantic_2_14_1_on_python_3_14_10() {
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
    assert_eq!(GOLDEN.versions.pydantic, "2.14.1");
    assert_eq!(GOLDEN.versions.python, "3.14.10");
}

#[test]
fn the_constants_are_python_s() {
    assert_eq!(PROGRESS_BODY, GOLDEN.constants.progress_body);
    assert_eq!(GOLDEN.constants.goal_title_max, 200);
    assert_eq!(GOAL_TITLE_MAX, 200);
    assert_eq!(GOLDEN.constants.memory_max_chars, 1500);
    assert_eq!(MEMORY_MAX_CHARS, 1500);
}

#[test]
fn read_progress_reads_every_file_as_python_does() {
    let cases = &GOLDEN.files;
    assert_eq!(cases.len(), 303);
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            read_differs(&case.text, &case.read)
                .map(|why| format!("{:?} ({:?}): {why}", case.name, short(&case.text)))
        })
        .collect();
    report(&wrong, cases.len(), "files");
}

#[test]
fn apply_progress_writes_every_file_as_python_does() {
    let scenarios: Vec<(&str, Args)> = GOLDEN
        .scenarios
        .iter()
        .map(|scenario| {
            let args = args_of(
                &scenario.ops,
                &scenario.wrote,
                scenario.today,
                &scenario.now,
            );
            (scenario.name.as_str(), args)
        })
        .collect();
    assert_eq!(scenarios.len(), 4);
    let mut wrong = Vec::new();
    let mut total = 0;
    for case in &GOLDEN.files {
        assert_eq!(case.passes.len(), scenarios.len(), "{:?}", case.name);
        for ((scenario, args), answer) in scenarios.iter().zip(&case.passes) {
            total += 1;
            let why = pass_differs(
                Some(&case.text),
                args,
                answer.written.as_deref(),
                answer.owned.as_ref(),
                answer.error.as_ref(),
            );
            if let Some(why) = why {
                wrong.push(format!("{:?}, {scenario}: {why}", case.name));
            }
        }
    }
    report(&wrong, total, "passes over the files");
}

#[test]
fn apply_progress_passes_as_python_does() {
    let cases = &GOLDEN.apply;
    assert_eq!(cases.len(), 58);
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let args = args_of(&case.ops, &case.wrote, case.today, &case.now);
            pass_differs(
                case.text.as_deref(),
                &args,
                case.written.as_deref(),
                case.owned.as_ref(),
                case.error.as_ref(),
            )
            .map(|why| format!("{:?}: {why}", case.name))
        })
        .collect();
    report(&wrong, cases.len(), "passes");
}

#[test]
fn python_exceptions_leave_read_and_apply_progress_as_escaped_errors() {
    let escapes: Vec<&FileCase> = GOLDEN
        .files
        .iter()
        .filter(|case| {
            case.read
                .error
                .as_ref()
                .is_some_and(|raised| raised.class != "BrokenProgressError")
        })
        .collect();
    assert_eq!(escapes.len(), 6, "the golden's escapes");
    let mut wrong = Vec::new();
    for case in &escapes {
        let raised = case.read.error.as_ref().expect("an error");
        assert!(expected_parts(raised).2, "{:?} escaped", case.name);
        match read_progress(Some(&case.text)) {
            Ok(_) => wrong.push(format!(
                "{:?}: read where Python raised {}",
                case.name, raised.class
            )),
            Err(error) => wrong
                .extend(error_differs(&error, raised).map(|why| format!("{:?}: {why}", case.name))),
        }
        match apply_progress(
            Some(&case.text),
            &adding(&["Order food"]),
            &nobody(),
            today(),
            now(),
        ) {
            Ok(_) => wrong.push(format!(
                "{:?}: written where Python raised {}",
                case.name, raised.class
            )),
            Err(error) => wrong.extend(
                error_differs(&error, raised).map(|why| format!("{:?}, applied: {why}", case.name)),
            ),
        }
    }
    report(&wrong, escapes.len(), "escapes");
}

#[test]
fn writing_what_python_recursed_on_is_the_emitter_s_refusal() {
    // Every `RecursionError` of the golden is a pass that wrote a value holding itself.
    let mut found = 0;
    for case in &GOLDEN.files {
        for answer in &case.passes {
            if answer
                .error
                .as_ref()
                .is_some_and(|raised| raised.class == "RecursionError")
            {
                found += 1;
                assert!(case.name.contains("holds itself"), "{:?}", case.name);
            }
        }
    }
    assert_eq!(found, 10, "the golden's recursions");
}

/// A problem as the golden holds it: `[loc, type, msg]`.
type IssueJson = (Vec<Json>, String, String);

fn ops_differ(text: &str, ops: Option<&OpsJson>, errors: Option<&[IssueJson]>) -> Option<String> {
    let value = match safe_load(text) {
        Ok(value) => value,
        Err(error) => return Some(format!("the YAML is refused: {:?}", error.problem)),
    };
    match (ProgressOps::from_value(&value), ops, errors) {
        (Ok(ours), Some(want), None) => {
            let ours = OpsJson {
                add_goals: ours.add_goals.clone(),
                close_goals: ours
                    .close_goals
                    .iter()
                    .map(|close| (close.id.clone(), close_status(close).to_owned()))
                    .collect(),
                focus: ours.focus.clone(),
                advice: ours.advice.clone(),
            };
            (ours != *want).then(|| format!("reads as {ours:?} where Python's is {want:?}"))
        }
        (Err(issues), None, Some(want)) => {
            let ours = issues_of(&issues);
            let theirs: Vec<(Vec<Loc>, String, String)> = want
                .iter()
                .map(|(loc, kind, msg)| (loc_of(loc), kind.clone(), msg.clone()))
                .collect();
            (ours != theirs).then(|| format!("problems\n{ours:?}\nwhere Python's are\n{theirs:?}"))
        }
        (Ok(ours), None, Some(want)) => Some(format!(
            "reads, {} goals to add, where Python refused it: {want:?}",
            ours.add_goals.len()
        )),
        (Err(issues), Some(want), None) => Some(format!(
            "refused, {:?}, where Python reads {want:?}",
            issues_of(&issues)
        )),
        _ => Some("the golden holds neither operations nor errors".to_owned()),
    }
}

fn issues_of(issues: &[Issue]) -> Vec<(Vec<Loc>, String, String)> {
    issues
        .iter()
        .map(|issue| (issue.loc.clone(), issue.kind.clone(), issue.msg.clone()))
        .collect()
}

fn loc_of(parts: &[Json]) -> Vec<Loc> {
    parts
        .iter()
        .map(|part| match part {
            Json::String(key) => Loc::Key(key.clone()),
            Json::Number(index) => Loc::Index(
                index
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .expect("an index"),
            ),
            other => panic!("a loc part {other}"),
        })
        .collect()
}

#[test]
fn progress_ops_validate_as_pydantic_validates_them() {
    let cases = &GOLDEN.ops;
    assert_eq!(cases.len(), 37);
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            ops_differ(&case.text, case.ops.as_ref(), case.errors.as_deref())
                .map(|why| format!("{:?} ({:?}): {why}", case.name, case.text))
        })
        .collect();
    report(&wrong, cases.len(), "operations");
}

fn joined(pieces: &[(String, usize)]) -> String {
    pieces
        .iter()
        .map(|(piece, times)| piece.repeat(*times))
        .collect()
}

#[test]
fn memory_blocks_as_python_builds_them() {
    let cases = &GOLDEN.memory;
    assert_eq!(cases.len(), 39);
    let mut wrong = Vec::new();
    for case in cases {
        let data = case.progress.as_ref().map(|given| {
            let goals = given
                .goals
                .iter()
                .map(|(title, status)| Goal {
                    id: None,
                    title: title.clone(),
                    status: status_of(status),
                    since: None,
                    extra: Vec::new(),
                })
                .collect();
            progress(goals, given.focus.as_deref().map(joined).as_deref())
        });
        let key_counts: Vec<KeyCount> = case
            .counts
            .iter()
            .map(|(key, label, sessions)| count(key, label, *sessions, &[]))
            .collect();
        let summary = case.summary.as_deref().map(joined);
        let block = memory_block(data.as_ref(), &key_counts, summary.as_deref());
        if block != case.block {
            wrong.push(format!(
                "{:?}: built\n{block:?}\nwhere Python built\n{:?}",
                case.name, case.block
            ));
        }
    }
    report(&wrong, cases.len(), "memory blocks");
}
