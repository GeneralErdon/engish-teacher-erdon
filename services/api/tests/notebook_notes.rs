//! The learning folder's paths, the session note, mistake keys and guides, as the Python api's
//! `domain/notebook/{paths,session,mistakes,guides}.py` make them, with the Python semantics they
//! stand on: `PurePosixPath` (`RelPath`), `datetime.fromisoformat`, `astimezone()` (`LocalZone`),
//! NFKD without marks and `str.casefold()`.
//!
//! The first tests translate `tests/unit/test_notebook_paths.py`, the rendering and reading cases
//! of `test_notebook_session.py` (milestone 2 translated `SessionRecord`'s, in
//! `session_record.rs`), `test_notebook_mistakes.py` and `test_notebook_guides.py`, and keep their
//! names. Hypothesis's properties run over a seeded generator. Python's `set_keys` built some of
//! their notes: those notes are taken from the golden, which holds Python's text.
//!
//! The rest compare with `tests/golden/notebook_notes.json`, recorded by
//! `tests/golden/record_notebook_notes.py` under `TZ=Europe/Paris`.
//!
//! The local time zone is a seam, `LocalZone`. The tests build theirs with `local_zone`, which
//! applies CPython's C `astimezone()` rule to a zone's offset at each UTC instant: `minus_3`,
//! Python's tests' `ART3`, and `paris`, Europe/Paris where the golden looks (the EU's rules from
//! 1996, Paris Mean Time before 1911). `local_zone_reads_naive_times_as_python_s_astimezone`
//! checks the rule against the golden, recorded under `TZ=Europe/Paris`:
//! - an overlap takes the earlier instant (2026-10-25 02:30 is `+02:00`);
//! - a gap reads the time with the offset before it and shows it in the offset after it
//!   (2026-03-29 02:30 is `03:30+02:00`);
//! - `local_to_seconds` looks a day either side, so 0001-01-01 and 9999-12-31 have no local
//!   time, west of UTC as well as east.
//!
//! Two POSIX zones whose summer time is 30 minutes ahead check the rule's arithmetic further:
//! `half_west`, west of UTC, and `lord_howe`, south of the equator, where summer spans the new
//! year.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - The api runs the C `datetime.fromisoformat`, which reads UTF-8 bytes: it takes one byte of
//!   anything before an offset (`T15:30:12x+05:00`), and refuses a date followed by a lone
//!   separator (`2026-12-01T`). `_pydatetime`'s grammar differs there; the golden is the C one's.
//! - `slugify` lowers after NFKD without marks, so `œ`, `ß`, CJK and emoji are dropped, and a
//!   ligature or a full-width letter folds to ASCII.
//! - `PurePosixPath` keeps `//` as a root but not `///`, keeps `..`, sorts by `str.split('/')`, and
//!   in 3.14 gives `a.` the suffix `.`.
//! - `key_counts` sorts the notes by `started` (the instant), stably.
//!
//! - A note whose YAML raises an exception Python lets past `_load` (`started: 2026-02-30`,
//!   `!!bool maybe`, `!!int x`) is no `FrontMatterError` there, and neither `read_session_meta`
//!   nor `transcript_for_model` catches it: it escapes both, as an `escaped` `FrontMatterError`
//!   holding Python's `str()` of it. A `FrontMatterError` Python catches is `Ok(None)`, or the
//!   whole text.
//!
//! The rulings pinned here, not Python's behaviour:
//! - `notes_attempts` past `i64` reads as 0.
//! - An offset with a fraction of a second (`+01:00:00.5`, which `fromisoformat` reads) is cut to
//!   whole seconds toward zero: chrono's `FixedOffset` holds seconds.
//!
//! Left out: `test_a_session_meta_has_no_end_unless_given` (a Rust struct has no defaults: every
//! field is given).

mod scaling_support;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::hash::BuildHasher as _;
use std::sync::LazyLock;

use chrono::{
    DateTime, Datelike as _, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, NaiveTime,
    TimeDelta, TimeZone, Timelike as _,
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use vt_api::domain::notebook::frontmatter::{FrontMatterError, split_front_matter};
use vt_api::domain::notebook::guides::{GUIDE_MAX_CHARS, render_guide};
use vt_api::domain::notebook::mistakes::{
    KeyCount, RECURRING_SESSIONS, key_counts, normalise_key, recurring,
};
use vt_api::domain::notebook::paths::{
    EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE, RelPath, SESSIONS_DIR, SLUG_MAX, STATE_FILE,
    exercises_path, guide_path, session_path, slugify,
};
use vt_api::domain::notebook::session::{
    AGENT_KEYS, NoteMistake, NoteStatus, SessionMeta, SessionRecord, read_session_meta,
    render_session_note, transcript_for_model,
};
use vt_api::pydatetime::{
    LocalZone, PyDateTime, from_isoformat, local_aware, local_zone, system_zone,
};
use vt_api::pystr::{casefold, without_marks_nfkd};
use vt_api::pyyaml::Value;
use vt_contracts::learner::CefrLevel;
use vt_contracts::ws::{CorrectionItem, CorrectionKind, InputSource};

const GOLDEN_TEXT: &str = include_str!("golden/notebook_notes.json");

const MODEL: &str = "Anthropic · claude-sonnet-4-5";
const PATH: &str = "sessions/2026-12-01-1530.md";
const PAST: &str = "past-simple-irregular";

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 30;

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    slugs: Vec<SlugCase>,
    normalise_keys: Vec<NormaliseCase>,
    marks: Vec<TextCase>,
    casefolds: Vec<TextCase>,
    paths: PathsGolden,
    session_paths: Vec<SessionPathCase>,
    exercises_paths: Vec<ExercisesCase>,
    guide_paths: Vec<GuidePathCase>,
    isoformats: Vec<IsoCase>,
    local_times: Vec<LocalCase>,
    notes: Vec<NoteCase>,
    metas: Vec<MetaCase>,
    transcripts: Vec<TranscriptCase>,
    key_counts: Vec<KeyCountCase>,
    guides: Vec<GuideCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    python: String,
    unicode: String,
    pyyaml: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlugCase {
    text: String,
    fallback: String,
    slug: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormaliseCase {
    raw: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextCase {
    text: String,
    result: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathsGolden {
    items: Vec<PathItem>,
    joins: Vec<JoinCase>,
    relations: Vec<RelationCase>,
    sorted: Vec<String>,
    /// Texts whose paths are `==`.
    groups: Vec<Vec<String>>,
}

/// `PurePosixPath(text)` as Python sees it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathItem {
    text: String,
    #[serde(rename = "str")]
    shown: String,
    root: String,
    is_absolute: bool,
    parts: Vec<String>,
    name: String,
    stem: String,
    suffix: String,
    parent: String,
    /// `(name, with_name(name), its ValueError's text)`.
    with_name: Vec<(String, Option<String>, Option<String>)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinCase {
    left: String,
    right: String,
    joined: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationCase {
    path: String,
    base: String,
    relative: Option<String>,
    /// `relative_to`'s `ValueError`'s text.
    error: Option<String>,
    /// `PurePosixPath(base) in PurePosixPath(path).parents`.
    within: bool,
}

/// A time: `[y, m, d, H, M, S, us, offset seconds]`.
type Fields = [i64; 8];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionPathCase {
    started: Fields,
    taken: Vec<String>,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExercisesCase {
    key: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuidePathCase {
    category: String,
    slug: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IsoCase {
    text: String,
    value: Option<IsoValue>,
    /// Whether `_pydatetime`'s `fromisoformat` agrees with the C one the api runs.
    pure_agrees: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IsoValue {
    naive: [i64; 7],
    /// Whole seconds, toward zero (`int(offset.total_seconds())`).
    offset: Option<i64>,
    offset_us: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalCase {
    zone: String,
    naive: [i64; 7],
    aware: Option<Fields>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteCase {
    name: String,
    started: Fields,
    level: String,
    model: String,
    /// `["learner", id, text, source]`, `["tutor", id, text, interrupted]`, or
    /// `["correction", id, corrected, [[original, suggestion, kind, explanation]]]`.
    ops: Vec<Json>,
    ended: Fields,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaCase {
    name: String,
    zone: String,
    path: String,
    text: String,
    meta: Option<Json>,
    raised: Option<Raised>,
}

/// An exception Python let past `_load`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    #[serde(rename = "str")]
    shown: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TranscriptCase {
    name: String,
    text: String,
    budget: usize,
    result: Option<String>,
    raised: Option<Raised>,
}

/// A note: its start and its mistakes as `(key, label, examples)`.
type MetaSpec = (Fields, Vec<(String, String, Vec<String>)>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyCountCase {
    name: String,
    metas: Vec<MetaSpec>,
    /// `(key, label, sessions, examples)`.
    counts: Vec<(String, String, i64, Vec<String>)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuideCase {
    name: String,
    title: String,
    category: String,
    body: String,
    request: Option<String>,
    created: [i32; 3],
    text: String,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- times and zones

fn int<T: TryFrom<i64>>(value: i64) -> T {
    T::try_from(value).unwrap_or_else(|_| panic!("{value} is out of range"))
}

fn naive_of(fields: &[i64]) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(int(fields[0]), int(fields[1]), int(fields[2]))
        .and_then(|date| {
            date.and_hms_micro_opt(
                int(fields[3]),
                int(fields[4]),
                int(fields[5]),
                int(fields[6]),
            )
        })
        .unwrap_or_else(|| panic!("{fields:?} is no time"))
}

fn offset_of(seconds: i64) -> FixedOffset {
    FixedOffset::east_opt(int(seconds)).unwrap_or_else(|| panic!("{seconds} is no offset"))
}

/// `[y, m, d, H, M, S, us, offset]` as an aware time.
fn time(fields: &Fields) -> DateTime<FixedOffset> {
    offset_of(fields[7])
        .from_local_datetime(&naive_of(fields))
        .single()
        .unwrap_or_else(|| panic!("{fields:?} is no time"))
}

fn naive_fields(naive: NaiveDateTime) -> [i64; 7] {
    [
        i64::from(naive.year()),
        i64::from(naive.month()),
        i64::from(naive.day()),
        i64::from(naive.hour()),
        i64::from(naive.minute()),
        i64::from(naive.second()),
        i64::from(naive.nanosecond() / 1000),
    ]
}

/// An aware time's wall clock and offset: two times are the same only with the same offset.
fn fields_of(time: DateTime<FixedOffset>) -> Fields {
    let [year, month, day, hour, minute, second, micro] = naive_fields(time.naive_local());
    let offset = i64::from(time.offset().local_minus_utc());
    [year, month, day, hour, minute, second, micro, offset]
}

/// An RFC 3339 time, for the hand-written expectations.
fn at(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

/// Python's `datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)`.
fn started() -> DateTime<FixedOffset> {
    at("2026-12-01T15:30:12-03:00")
}

fn ended() -> DateTime<FixedOffset> {
    at("2026-12-01T15:52:40-03:00")
}

/// Python's tests' `ART3`: three hours west of UTC, all year.
fn minus_3() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

/// The last Sunday of a month.
fn last_sunday(year: i32, month: u32) -> NaiveDate {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let last = next
        .and_then(|first| first.pred_opt())
        .expect("a month's last day");
    last - TimeDelta::days(last.weekday().num_days_from_sunday().into())
}

/// Europe/Paris's offset at a UTC instant, where the golden looks: Paris Mean Time (`+00:09:21`)
/// before 1911-03-11 00:01 PMT, and the EU's rules (since 1996) after: `+02:00` from the last
/// Sunday of March to the last Sunday of October, at 01:00 UTC, else `+01:00`.
fn paris_offset(utc: NaiveDateTime) -> Option<FixedOffset> {
    let mean_time_ends = NaiveDate::from_ymd_opt(1911, 3, 10)?.and_hms_opt(23, 51, 39)?;
    if utc < mean_time_ends {
        return FixedOffset::east_opt(561);
    }
    let year = utc.year();
    let summer =
        last_sunday(year, 3).and_hms_opt(1, 0, 0)?..last_sunday(year, 10).and_hms_opt(1, 0, 0)?;
    FixedOffset::east_opt(if summer.contains(&utc) { 7200 } else { 3600 })
}

/// Europe/Paris through `local_zone`, CPython's `astimezone()` rule.
fn paris() -> LocalZone {
    local_zone(paris_offset)
}

/// A POSIX rule's day: the `week`th Sunday of the month, 5 for the last.
fn rule_day(year: i32, month: u32, week: u32) -> NaiveDate {
    if week == 5 {
        return last_sunday(year, month);
    }
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("a month's first day");
    let to_sunday = (7 - first.weekday().num_days_from_sunday()) % 7;
    first + TimeDelta::days(i64::from(to_sunday) + 7 * i64::from(week - 1))
}

/// A POSIX TZ rule through `local_zone`: standard and summer offsets (seconds east), and when
/// summer time starts and ends, as `(month, week, local hour)`: the start read in standard time,
/// the end in summer time, as glibc reads them.
fn posix_zone(
    standard: i32,
    summer: i32,
    start: (u32, u32, u32),
    end: (u32, u32, u32),
) -> LocalZone {
    local_zone(move |utc: NaiveDateTime| {
        let at = |(month, week, hour): (u32, u32, u32), offset: i32| {
            rule_day(utc.year(), month, week)
                .and_hms_opt(hour, 0, 0)
                .map(|local| local - TimeDelta::seconds(offset.into()))
        };
        let (on, off) = (at(start, standard)?, at(end, summer)?);
        let in_summer = if on < off {
            on <= utc && utc < off
        } else {
            utc >= on || utc < off
        };
        FixedOffset::east_opt(if in_summer { summer } else { standard })
    })
}

fn zone_named(name: &str) -> LocalZone {
    match name {
        "paris" => paris(),
        "minus_3" => minus_3(),
        // `AAA3BBB2:30,M3.5.0,M10.5.0/3`: summer time 30 minutes ahead, west of UTC.
        "half_west" => posix_zone(-10_800, -9_000, (3, 5, 2), (10, 5, 3)),
        // `LHST-10:30LHDT-11,M10.1.0,M4.1.0`: summer time 30 minutes ahead, in the south.
        "lord_howe" => posix_zone(37_800, 39_600, (10, 1, 2), (4, 1, 2)),
        other => panic!("no zone {other}"),
    }
}

// ---------------------------------------------------------------- helpers

/// The start of a text, for the messages.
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

/// A golden note's text, by its name (Python's `set_keys` built several).
fn note_text(name: &str) -> &'static str {
    GOLDEN
        .metas
        .iter()
        .find(|case| case.name == name)
        .map_or_else(
            || panic!("the golden has no note {name:?}"),
            |case| case.text.as_str(),
        )
}

/// `read_session_meta`, where Python let nothing escape.
fn meta_at_path(path: &str, text: &str, zone: &LocalZone) -> Option<SessionMeta> {
    read_session_meta(&RelPath::new(path), text, zone)
        .unwrap_or_else(|error| panic!("{:?} escapes: {error:?}", short(text)))
}

fn read(text: &str, zone: &LocalZone) -> Option<SessionMeta> {
    meta_at_path(PATH, text, zone)
}

/// `transcript_for_model`, where Python let nothing escape.
fn transcript(text: &str, budget: usize) -> String {
    transcript_for_model(text, budget)
        .unwrap_or_else(|error| panic!("{:?} escapes: {error:?}", short(text)))
}

/// What Python let past `_load`: its `str()`, no line, `escaped`.
fn escaped(message: &str) -> FrontMatterError {
    FrontMatterError {
        message: message.to_owned(),
        line: None,
        escaped: true,
    }
}

fn read_named(name: &str) -> Option<SessionMeta> {
    read(note_text(name), &minus_3())
}

fn readable(text: &str, zone: &LocalZone) -> SessionMeta {
    read(text, zone).unwrap_or_else(|| panic!("{:?} reads as None", short(text)))
}

#[allow(clippy::trivially_copy_pass_by_ref)] // `NoteStatus` need not be `Copy`
const fn status(notes: &NoteStatus) -> &'static str {
    match notes {
        NoteStatus::Pending => "pending",
        NoteStatus::Done => "done",
    }
}

/// A meta as the golden writes it.
fn meta_json(meta: &SessionMeta) -> Json {
    json!({
        "path": meta.path.to_string(),
        "started": fields_of(meta.started),
        "notes": status(&meta.notes),
        "attempts": meta.attempts.to_string(),
        "title": meta.title,
        "summary": meta.summary,
        "mistakes": meta
            .mistakes
            .iter()
            .map(|mistake| json!([mistake.key, mistake.label, mistake.examples]))
            .collect::<Vec<_>>(),
        "requests": meta.requests,
        "ended": meta.ended.map(fields_of),
    })
}

/// Python's meta with the rulings applied: `notes_attempts` past `i64` is 0.
fn ruled(expected: &Json) -> Json {
    let mut expected = expected.clone();
    if let Some(attempts) = expected.get_mut("attempts") {
        let digits = attempts.as_str().unwrap_or_default();
        if digits.parse::<i64>().is_err() {
            *attempts = json!("0");
        }
    }
    expected
}

fn source_of(name: &str) -> InputSource {
    serde_json::from_value(json!(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn level_of(name: &str) -> CefrLevel {
    serde_json::from_value(json!(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn item(original: &str, suggestion: &str, kind: &str, explanation: &str) -> CorrectionItem {
    CorrectionItem {
        original: original.to_owned(),
        suggestion: suggestion.to_owned(),
        kind: serde_json::from_value::<CorrectionKind>(json!(kind))
            .unwrap_or_else(|error| panic!("{kind}: {error}")),
        explanation: explanation.to_owned(),
    }
}

fn goed() -> CorrectionItem {
    item("goed", "went", "grammar", "Irregular past: go → went.")
}

fn a_interview() -> CorrectionItem {
    item(
        "a interview",
        "an interview",
        "grammar",
        "*an* before a vowel sound.",
    )
}

/// `test_notebook_session.py`'s `_record()`.
fn record() -> SessionRecord {
    let mut record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "Yesterday I goed to a interview.", InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    record.correction(
        "t1",
        "Yesterday I went to an interview.",
        &[goed(), a_interview()],
    );
    record.learner(
        "t2",
        "It go very well, they ask me about",
        InputSource::Voice,
    );
    record.tutor("t2", "Tell me more about", true);
    record.learner("t3", "Sorry, I have to go", InputSource::Text);
    record
}

const EXPECTED_BODY: &str = "\n## Conversation\n\n\
    **You:** Yesterday I goed to a interview.\n\n\
    > **Correction:** Yesterday I went to an interview.\n\
    > - ~~goed~~ → **went**: Irregular past: go → went.\n\
    > - ~~a interview~~ → **an interview**: *an* before a vowel sound.\n\n\
    **Tutor:** That sounds exciting! How did it go?\n\n\
    **You (voice):** It go very well, they ask me about\n\n\
    **Tutor:** Tell me more about *(interrupted)*\n\n\
    **You:** Sorry, I have to go\n\n";

/// A note's body, and its front matter's keys and values.
fn split(text: &str) -> (Vec<(String, Value)>, String) {
    match split_front_matter(text) {
        Ok((meta, body)) => (meta, body.to_owned()),
        Err(error) => panic!("{:?}: {error}", short(text)),
    }
}

fn body_of(text: &str) -> String {
    split(text).1
}

fn get<'a>(meta: &'a [(String, Value)], key: &str) -> &'a Value {
    meta.iter()
        .find(|(name, _)| name == key)
        .map_or_else(|| panic!("no key {key}"), |(_, value)| value)
}

fn record_of(case: &NoteCase) -> SessionRecord {
    let mut record = SessionRecord::new(
        time(&case.started),
        level_of(&case.level),
        case.model.clone(),
    );
    for op in &case.ops {
        let text = |index: usize| op[index].as_str().unwrap_or_default().to_owned();
        match op[0].as_str() {
            Some("learner") => record.learner(&text(1), &text(2), source_of(&text(3))),
            Some("tutor") => record.tutor(&text(1), &text(2), op[3].as_bool().unwrap_or(false)),
            Some("correction") => {
                let items: Vec<CorrectionItem> = op[3]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|fields| {
                                let field = |index: usize| fields[index].as_str().unwrap_or("");
                                item(field(0), field(1), field(2), field(3))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                record.correction(&text(1), &text(2), &items);
            }
            other => panic!("{}: no op {other:?}", case.name),
        }
    }
    record
}

/// `[a-z0-9]+(-[a-z0-9]+)*`.
fn is_slug(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Python's `_inside`: relative, no `..`, and under `folder`.
fn inside(path: &RelPath, folder: &str) -> bool {
    let parts: Vec<String> = path.parts().iter().map(ToString::to_string).collect();
    !path.is_absolute()
        && !parts.iter().any(|part| part == "..")
        && parts.first().map(String::as_str) == Some(folder)
}

fn parts_of(path: &RelPath) -> Vec<String> {
    path.parts().iter().map(ToString::to_string).collect()
}

/// A seeded generator, for Hypothesis's properties.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).unwrap_or(1)).unwrap_or(0)
    }

    /// Text from every corner of Unicode, as `st.text()` draws it.
    fn text(&mut self) -> String {
        const POOL: &[char] = &[
            'a',
            'Z',
            '0',
            '9',
            ' ',
            '-',
            '_',
            '.',
            '/',
            '\\',
            ':',
            '\0',
            '\t',
            '\n',
            'é',
            'ñ',
            'ß',
            'œ',
            'ﬁ',
            '²',
            'Ⅻ',
            '①',
            'Ａ',
            '\u{3000}',
            '\u{301}',
            '\u{345}',
            '中',
            '😀',
            '\u{200b}',
            '\u{2025}',
            '\u{ff0e}',
            'İ',
            'ı',
            'Ω',
            'ς',
            '\u{1d400}',
            '\u{fffd}',
            '\u{10ffff}',
            '\u{e000}',
            '\u{2028}',
        ];
        let length = self.below(40);
        (0..length)
            .map(|_| {
                if self.below(4) == 0 {
                    char::from_u32(u32::try_from(self.next() % 0x11_0000).unwrap_or(0))
                        .unwrap_or('x')
                } else {
                    POOL[self.below(POOL.len())]
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------- test_notebook_paths.py

#[test]
fn folder_and_file_names_are_fixed() {
    assert_eq!(SESSIONS_DIR.to_string(), "sessions");
    assert_eq!(EXERCISES_DIR.to_string(), "exercises");
    assert_eq!(GUIDES_DIR.to_string(), "guides");
    assert_eq!(PROGRESS_FILE.to_string(), "progress.md");
    assert_eq!(STATE_FILE.to_string(), ".tutor/state.json");
    assert_eq!(SLUG_MAX, 60);
}

#[test]
fn slugify_folds_and_bounds() {
    for (text, slug) in [
        ("Guía de entrevistas", "guia-de-entrevistas".to_owned()),
        (
            "Pasado simple (irregular)",
            "pasado-simple-irregular".to_owned(),
        ),
        ("../../etc", "etc".to_owned()),
        ("!!!", "untitled".to_owned()),
        (&"a".repeat(80), "a".repeat(60)),
    ] {
        let result = slugify(text, "untitled");
        assert_eq!(result, slug, "{text:?}");
        assert!(result.chars().count() <= 60);
        assert!(!result.contains('/'));
        assert!(result != "." && result != "..");
    }
}

#[test]
fn slugify_folds_accents_case_and_compatibility_forms() {
    assert_eq!(slugify("Ñandú ÉPICO", "untitled"), "nandu-epico");
    assert_eq!(
        slugify(
            "\u{ff21}\u{ff22}\u{ff23}\u{3000}\u{ff11}\u{ff12}\u{ff13}",
            "untitled"
        ),
        "abc-123"
    );
    assert_eq!(
        slugify("  --Hello,   World!--  ", "untitled"),
        "hello-world"
    );
}

#[test]
fn slugify_strips_a_dash_left_by_the_cut() {
    assert_eq!(
        slugify(&format!("{} bcd", "a".repeat(59)), "untitled"),
        "a".repeat(59)
    );
}

#[test]
fn slugify_falls_back() {
    assert_eq!(slugify("", "Notes"), "notes");
    assert_eq!(slugify("!!!", "Mis notas"), "mis-notas");
    assert_eq!(slugify("", ""), "untitled");
    assert_eq!(slugify("¿?", "..."), "untitled");
}

#[test]
fn any_text_gives_a_safe_slug() {
    let mut seeded = Seeded(0x5eed_0001);
    for _ in 0..3000 {
        let (text, fallback) = (seeded.text(), seeded.text());
        let result = slugify(&text, &fallback);
        assert!(is_slug(&result), "{text:?} {fallback:?}: {result:?}");
        assert!(result.len() <= SLUG_MAX);
    }
}

#[test]
fn session_path_avoids_collisions() {
    let first = session_path(started(), &HashSet::new());
    assert_eq!(first.to_string(), "sessions/2026-12-01-1530.md");
    let second = session_path(started(), &HashSet::from([first.to_string()]));
    assert_eq!(second.to_string(), "sessions/2026-12-01-1530-2.md");
    let third = session_path(
        started(),
        &HashSet::from([first.to_string(), second.to_string()]),
    );
    assert_eq!(third.to_string(), "sessions/2026-12-01-1530-3.md");
}

#[test]
fn session_path_uses_the_local_wall_clock_and_ignores_seconds() {
    let path = session_path(at("2026-12-01T15:30:59-03:00"), &HashSet::new());
    assert_eq!(path.to_string(), "sessions/2026-12-01-1530.md");
}

#[test]
fn session_path_takes_the_free_base_name_first() {
    let taken: HashSet<String> = [
        "sessions/2026-12-01-1530-2.md",
        "sessions/2026-12-01-1529.md",
        "progress.md",
    ]
    .map(str::to_owned)
    .into();
    assert_eq!(
        session_path(started(), &taken).to_string(),
        "sessions/2026-12-01-1530.md"
    );
}

#[test]
fn exercises_path_slugifies_the_key() {
    for (key, path) in [
        (
            "past-simple-irregular",
            "exercises/past-simple-irregular.md",
        ),
        (
            "Pasado simple (irregular)",
            "exercises/pasado-simple-irregular.md",
        ),
        ("../../etc", "exercises/etc.md"),
        ("!!!", "exercises/untitled.md"),
    ] {
        assert_eq!(exercises_path(key).to_string(), path, "{key:?}");
    }
}

#[test]
fn guide_path_slugifies_category_and_name() {
    assert_eq!(
        guide_path("Guía de entrevistas", "Talking about experience").to_string(),
        "guides/guia-de-entrevistas/talking-about-experience.md"
    );
    assert_eq!(
        guide_path("../../etc", "../passwd").to_string(),
        "guides/etc/passwd.md"
    );
}

fn check_material_paths(text: &str) {
    let exercises = exercises_path(text);
    let guide = guide_path(text, text);
    assert!(inside(&exercises, "exercises"), "{text:?}: {exercises}");
    assert_eq!(parts_of(&exercises).len(), 2, "{text:?}");
    assert!(inside(&guide, "guides"), "{text:?}: {guide}");
    assert_eq!(parts_of(&guide).len(), 3, "{text:?}");
    for part in parts_of(&exercises)[1..]
        .iter()
        .chain(&parts_of(&guide)[1..])
    {
        assert!(
            !["", ".", "..", ".md"].contains(&part.as_str()),
            "{text:?}: {part:?}"
        );
    }
}

#[test]
fn material_paths_never_escape_their_folder() {
    for text in [
        "Guía de entrevistas",
        "Pasado simple (irregular)",
        "../../etc",
        "..",
        ".",
        "/",
        "",
    ] {
        check_material_paths(text);
    }
}

#[test]
fn spanish_titles_slugify() {
    for (text, slug) in [
        ("¿Qué tal?", "que-tal"),
        ("Año nuevo", "ano-nuevo"),
        ("Pingüino", "pinguino"),
        ("Corrección de errores", "correccion-de-errores"),
        ("Verbos «modales»", "verbos-modales"),
        ("PHRASAL VERBS 101", "phrasal-verbs-101"),
    ] {
        assert_eq!(slugify(text, "untitled"), slug, "{text:?}");
    }
}

#[test]
fn path_tricks_give_a_plain_slug() {
    for text in [
        "..\\..\\etc",
        "/etc/passwd",
        "~/.ssh/id_rsa",
        "C:\\Windows\\System32",
        "a\0b",
        "\u{2025}",
        "\u{ff0e}\u{ff0e}\u{ff0f}etc",
        "%2e%2e%2fetc",
        ".hidden",
        ".tutor",
    ] {
        assert!(is_slug(&slugify(text, "untitled")), "{text:?}");
        assert!(inside(&exercises_path(text), "exercises"), "{text:?}");
        assert!(inside(&guide_path(text, text), "guides"), "{text:?}");
    }
}

#[test]
fn any_model_text_stays_inside_its_folder() {
    let mut seeded = Seeded(0x5eed_0002);
    for _ in 0..2000 {
        let (category, name) = (seeded.text(), seeded.text());
        let exercises = exercises_path(&name);
        let guide = guide_path(&category, &name);
        assert!(inside(&exercises, "exercises"), "{name:?}");
        assert_eq!(parts_of(&exercises).len(), 2);
        assert!(is_slug(exercises.stem()), "{name:?}");
        assert_eq!(exercises.suffix().to_string(), ".md");
        assert!(inside(&guide, "guides"), "{category:?} {name:?}");
        assert_eq!(parts_of(&guide).len(), 3);
        assert!(is_slug(&parts_of(&guide)[1]));
        assert!(is_slug(guide.stem()));
        assert_eq!(guide.suffix().to_string(), ".md");
    }
}

#[test]
fn fixed_paths_are_relative_and_normal() {
    for path in [
        SESSIONS_DIR.to_string(),
        EXERCISES_DIR.to_string(),
        GUIDES_DIR.to_string(),
        PROGRESS_FILE.to_string(),
        STATE_FILE.to_string(),
    ] {
        let parsed = RelPath::new(&path);
        assert!(!parsed.is_absolute(), "{path}");
        assert!(!parts_of(&parsed).iter().any(|part| part == ".."), "{path}");
        assert_eq!(parsed.to_string(), path);
    }
}

#[test]
fn session_paths_stay_in_sessions() {
    let mut seeded = Seeded(0x5eed_0003);
    let first = NaiveDate::from_ymd_opt(2000, 1, 1)
        .expect("2000")
        .and_time(NaiveTime::MIN);
    for _ in 0..500 {
        let seconds = i64::try_from(seeded.next() % (100 * 366 * 86_400)).unwrap_or(0);
        let offset = offset_of(if seeded.below(2) == 0 { -10_800 } else { 0 });
        let started = offset.from_utc_datetime(&(first + TimeDelta::seconds(seconds)));
        let base = session_path(started, &HashSet::new()).to_string();
        let count = seeded.below(6);
        let mut taken = HashSet::from([base.clone()]);
        let stem = base.trim_end_matches(".md");
        taken.extend((2..count + 2).map(|n| format!("{stem}-{n}.md")));
        let path = session_path(started, &taken);
        assert!(inside(&path, "sessions"), "{path}");
        assert_eq!(parts_of(&path).len(), 2);
        let name = path.name().to_string();
        let (stamp, rest) = name.split_at(15.min(name.len()));
        assert!(
            stamp.len() == 15
                && stamp
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| if [4, 7, 10].contains(&i) {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }),
            "{name}"
        );
        assert!(
            rest == ".md"
                || rest
                    .strip_prefix('-')
                    .and_then(|rest| rest.strip_suffix(".md"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
            "{name}"
        );
        assert!(!taken.contains(&path.to_string()));
    }
}

// ---------------------------------------------------------------- test_notebook_session.py: rendering

#[test]
fn agent_keys_are_exactly_the_notes_pass_keys() {
    assert_eq!(
        AGENT_KEYS.to_vec(),
        vec![
            "notes",
            "notes_attempts",
            "notes_error",
            "title",
            "summary",
            "topic",
            "mistakes",
            "vocabulary",
            "requests",
        ]
    );
}

#[test]
fn render_session_note_shape() {
    let text = render_session_note(&record(), ended());
    let (meta, body) = split(&text);
    let keys: Vec<&str> = meta.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "type",
            "started",
            "ended",
            "level",
            "conversation_model",
            "notes",
            "notes_attempts",
            "notes_error",
        ]
    );
    assert_eq!(get(&meta, "type").py_str(), "session");
    assert_eq!(get(&meta, "level").py_str(), "B1");
    assert_eq!(get(&meta, "conversation_model").py_str(), MODEL);
    assert_eq!(get(&meta, "notes").py_str(), "pending");
    assert!(matches!(get(&meta, "notes_attempts"), Value::Int(digits) if digits == "0"));
    assert!(matches!(get(&meta, "notes_error"), Value::Null));
    assert_eq!(body, EXPECTED_BODY);
    assert!(text.starts_with("---\ntype: session\n"));
    assert!(text.ends_with(&format!("\nnotes_error: null\n---\n{EXPECTED_BODY}")));
}

#[test]
fn render_writes_dates_in_iso_8601_with_their_offset() {
    let text = render_session_note(&record(), ended());
    let lines: Vec<&str> = text.lines().collect();
    for (key, value) in [
        ("started", "2026-12-01T15:30:12-03:00"),
        ("ended", "2026-12-01T15:52:40-03:00"),
    ] {
        assert!(
            lines.contains(&format!("{key}: '{value}'").as_str())
                || lines.contains(&format!("{key}: {value}").as_str()),
            "{key} in {text}"
        );
    }
    let meta = readable(&text, &paris());
    assert_eq!(fields_of(meta.started), fields_of(started()));
    assert_eq!(meta.ended.map(fields_of), Some(fields_of(ended())));
}

#[test]
fn render_without_a_reply_or_correction_has_only_the_learner_line() {
    let mut record = SessionRecord::new(started(), CefrLevel::C1, MODEL.to_owned());
    record.learner("t1", "Hello", InputSource::Voice);
    assert_eq!(
        body_of(&render_session_note(&record, ended())),
        "\n## Conversation\n\n**You (voice):** Hello\n\n"
    );
}

#[test]
fn render_keeps_model_and_learner_text_out_of_the_yaml() {
    let mut record = SessionRecord::new(
        started(),
        CefrLevel::B2,
        "evil: true\n---\ntype: guide".to_owned(),
    );
    record.learner("t1", "---\ntype: guide\n---", InputSource::Text);
    let (meta, body) = split(&render_session_note(&record, ended()));
    assert_eq!(get(&meta, "type").py_str(), "session");
    assert_eq!(
        get(&meta, "conversation_model").py_str(),
        "evil: true\n---\ntype: guide"
    );
    assert!(!meta.iter().any(|(key, _)| key == "evil"));
    assert!(body.starts_with("\n## Conversation\n\n**You:** ---\ntype: guide\n---"));
}

#[test]
fn replies_and_corrections_for_an_unknown_turn_are_dropped() {
    let mut record = record();
    let before = render_session_note(&record, ended());
    record.tutor("t9", "A reply to nothing", false);
    record.correction("t9", "A correction of nothing", &[goed()]);
    assert_eq!(render_session_note(&record, ended()), before);
}

#[test]
fn a_correction_that_arrives_before_the_reply_renders_before_it() {
    let mut record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "I goed home.", InputSource::Text);
    record.correction("t1", "I went home.", &[goed()]);
    record.tutor("t1", "Nice!", false);
    assert_eq!(
        body_of(&render_session_note(&record, ended())),
        "\n## Conversation\n\n**You:** I goed home.\n\n> **Correction:** I went home.\n\
         > - ~~goed~~ → **went**: Irregular past: go → went.\n\n**Tutor:** Nice!\n\n"
    );
}

#[test]
fn a_correction_with_nothing_to_fix_has_no_quote_block() {
    let mut record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "I went home.", InputSource::Text);
    record.tutor("t1", "Nice!", false);
    record.correction("t1", "I went home.", &[]);
    assert_eq!(
        body_of(&render_session_note(&record, ended())),
        "\n## Conversation\n\n**You:** I went home.\n\n**Tutor:** Nice!\n\n"
    );
}

#[test]
fn an_interrupted_reply_with_no_text_has_no_tutor_line() {
    let mut record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "Hello", InputSource::Voice);
    record.tutor("t1", "", true);
    assert_eq!(
        body_of(&render_session_note(&record, ended())),
        "\n## Conversation\n\n**You (voice):** Hello\n\n"
    );
}

#[test]
fn a_record_with_no_turns_renders_only_the_heading() {
    let record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    assert_eq!(
        body_of(&render_session_note(&record, ended())),
        "\n## Conversation\n\n"
    );
}

#[test]
fn render_drops_microseconds_from_both_times() {
    let micro = |time: DateTime<FixedOffset>, us: u32| {
        time.with_nanosecond(us * 1000)
            .unwrap_or_else(|| panic!("{us}"))
    };
    let mut record = SessionRecord::new(micro(started(), 345_678), CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "Hello", InputSource::Text);
    let text = render_session_note(&record, micro(ended(), 999_999));
    let lines: Vec<&str> = text.lines().collect();
    for line in [
        "started: '2026-12-01T15:30:12-03:00'",
        "ended: '2026-12-01T15:52:40-03:00'",
    ] {
        assert!(
            lines.contains(&line) || lines.contains(&line.replace('\'', "").as_str()),
            "{line} in {text}"
        );
    }
    let meta = readable(&text, &minus_3());
    assert_eq!(fields_of(meta.started), fields_of(started()));
}

// ---------------------------------------------------------------- test_notebook_session.py: reading

fn fresh_note() -> String {
    render_session_note(&record(), ended())
}

#[test]
fn read_session_meta_of_a_fresh_note() {
    let meta = readable(&fresh_note(), &minus_3());
    assert_eq!(meta.path.to_string(), PATH);
    assert_eq!(fields_of(meta.started), fields_of(started()));
    assert!(matches!(meta.notes, NoteStatus::Pending));
    assert_eq!(meta.attempts, 0);
    assert_eq!(meta.title, None);
    assert_eq!(meta.summary, None);
    assert_eq!(meta.mistakes.len(), 0);
    assert_eq!(meta.requests.len(), 0);
    assert_eq!(meta.ended.map(fields_of), Some(fields_of(ended())));
}

#[test]
fn read_session_meta_reads_agent_keys() {
    let meta = read_named("the agent's keys").expect("it reads");
    assert_eq!(meta.path.to_string(), PATH);
    assert_eq!(fields_of(meta.started), fields_of(started()));
    assert!(matches!(meta.notes, NoteStatus::Done));
    assert_eq!(meta.attempts, 1);
    assert_eq!(meta.title.as_deref(), Some("Practising a job interview"));
    assert_eq!(
        meta.summary.as_deref(),
        Some("Hablaste de una entrevista de trabajo.")
    );
    let mistakes: Vec<(String, String, Vec<String>)> = meta
        .mistakes
        .iter()
        .map(|m| (m.key.clone(), m.label.clone(), m.examples.clone()))
        .collect();
    assert_eq!(
        mistakes,
        [
            (
                PAST.to_owned(),
                "Irregular past simple".to_owned(),
                vec![
                    "I goed → I went".to_owned(),
                    "they ask → they asked".to_owned()
                ]
            ),
            (
                "articles".to_owned(),
                "Articles".to_owned(),
                vec!["a interview → an".to_owned()]
            ),
        ]
    );
    assert_eq!(meta.requests, ["ejercicios de phrasal verbs"]);
}

#[test]
fn read_session_meta_is_none_for_other_files() {
    let guide = note_text("a guide");
    assert!(meta_at_path("guides/a/interviews.md", guide, &minus_3()).is_none());
    assert!(read("No front matter at all.\n", &minus_3()).is_none());
}

#[test]
fn read_session_meta_is_none_when_the_front_matter_is_broken() {
    assert!(
        read(
            "---\ntype: session\nstarted: [2026-12-01}\n---\n\n## Conversation\n",
            &minus_3()
        )
        .is_none()
    );
}

#[test]
fn read_session_meta_reads_unquoted_dates() {
    let text = "---\ntype: session\nstarted: 2026-12-01T15:30:12-03:00\n\
                ended: 2026-12-01T15:52:40-03:00\nnotes: pending\nnotes_attempts: 0\n---\n";
    assert_eq!(
        fields_of(readable(text, &paris()).started),
        fields_of(started())
    );
}

#[test]
fn read_session_meta_reads_badly_typed_keys_as_empty() {
    for name in [
        "badly typed title and summary",
        "text mistakes and mapped requests",
        "numbers for lists",
        "attempts as text",
        "an unknown agent key",
    ] {
        let meta = read_named(name).unwrap_or_else(|| panic!("{name}: None"));
        assert_eq!(meta.title, None, "{name}");
        assert_eq!(meta.summary, None, "{name}");
        assert!(meta.mistakes.is_empty(), "{name}");
        assert!(meta.requests.is_empty(), "{name}");
        assert_eq!(meta.attempts, 0, "{name}");
    }
}

#[test]
fn read_session_meta_skips_requests_that_are_not_strings() {
    let meta = read_named("requests that are not strings").expect("it reads");
    assert_eq!(meta.requests, ["phrasal verbs", "a poem"]);
}

#[test]
fn read_session_meta_keeps_what_it_can_of_each_mistake() {
    let meta = read_named("what can be kept of each mistake").expect("it reads");
    let mistakes: Vec<(&str, &str, Vec<&str>)> = meta
        .mistakes
        .iter()
        .map(|m| {
            (
                m.key.as_str(),
                m.label.as_str(),
                m.examples.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        mistakes,
        [
            ("articles", "Articles", vec!["a → an"]),
            (PAST, PAST, vec![]),
            ("prepositions", "prepositions", vec![]),
        ]
    );
}

#[test]
fn read_session_meta_reads_notes_and_attempts_strictly() {
    for (name, notes, attempts) in [
        ("notes Done", "pending", 0),
        ("notes true", "pending", 0),
        ("notes null", "pending", 0),
        ("attempts true", "pending", 0),
        ("attempts 2.5", "pending", 0),
        ("done and 3 attempts", "done", 3),
    ] {
        let meta = read_named(name).unwrap_or_else(|| panic!("{name}: None"));
        assert_eq!(status(&meta.notes), notes, "{name}");
        assert_eq!(meta.attempts, attempts, "{name}");
    }
}

#[test]
fn read_session_meta_is_none_without_a_type_and_a_start() {
    for front_matter in [
        "",
        "type: session\n",
        "type: session\nstarted: yesterday\n",
        "type: session\nstarted: 42\n",
        "type: Session\nstarted: '2026-12-01T15:30:12-03:00'\n",
        "- type: session\n",
    ] {
        let text = format!("---\n{front_matter}---\n\n## Conversation\n");
        assert!(read(&text, &minus_3()).is_none(), "{front_matter:?}");
    }
}

#[test]
fn read_session_meta_reads_a_note_saved_with_crlf() {
    let meta = readable(&fresh_note().replace('\n', "\r\n"), &minus_3());
    assert_eq!(fields_of(meta.started), fields_of(started()));
    assert!(matches!(meta.notes, NoteStatus::Pending));
}

fn note_started(value: &str) -> String {
    format!("---\ntype: session\nstarted: {value}\nnotes: pending\n---\n\n## Conversation\n")
}

fn note_ended(line: &str) -> String {
    format!(
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\n{line}notes: pending\n---\n\n\
         ## Conversation\n"
    )
}

#[test]
fn read_session_meta_reads_a_start_without_an_offset_as_local_time() {
    for (value, expected) in [
        ("2026-12-01T15:30:12", "2026-12-01T15:30:12-03:00"),
        ("'2026-12-01T15:30:12'", "2026-12-01T15:30:12-03:00"),
        ("2026-12-01 15:30:12", "2026-12-01T15:30:12-03:00"),
        ("'2026-12-01T15:30'", "2026-12-01T15:30:00-03:00"),
        ("2026-12-01", "2026-12-01T00:00:00-03:00"),
        ("'2026-12-01'", "2026-12-01T00:00:00-03:00"),
    ] {
        let meta = readable(&note_started(value), &minus_3());
        assert_eq!(fields_of(meta.started), fields_of(at(expected)), "{value}");
    }
}

#[test]
fn start_times_with_and_without_an_offset_sort_together() {
    let zone = minus_3();
    let by_hand = readable(&note_started("'2026-12-01T15:30'"), &zone);
    let written = readable(&note_started("'2026-12-01T16:00:00+00:00'"), &zone);
    let fresh = readable(&fresh_note(), &zone);
    let mut metas = [&fresh, &by_hand, &written];
    metas.sort_by_key(|meta| meta.started);
    let order: Vec<Fields> = metas.iter().map(|meta| fields_of(meta.started)).collect();
    assert_eq!(
        order,
        [
            fields_of(written.started),
            fields_of(by_hand.started),
            fields_of(fresh.started)
        ]
    );
}

#[test]
fn read_session_meta_is_none_for_a_start_out_of_range() {
    for value in [
        "0001-01-01",
        "9999-12-31",
        "'0001-01-01T00:00:00'",
        "'9999-12-31T23:59'",
    ] {
        assert!(read(&note_started(value), &minus_3()).is_none(), "{value}");
    }
}

#[test]
fn read_session_meta_reads_when_it_ended() {
    let meta = readable(&fresh_note(), &paris());
    let ended_at = meta.ended.expect("an end");
    assert_eq!(fields_of(ended_at), fields_of(ended()));
}

#[test]
fn read_session_meta_reads_an_end_written_either_way() {
    for line in [
        "ended: 2026-12-01T15:52:40-03:00\n",
        "ended: '2026-12-01T15:52:40-03:00'\n",
    ] {
        let meta = readable(&note_ended(line), &paris());
        assert_eq!(
            meta.ended.map(fields_of),
            Some(fields_of(ended())),
            "{line}"
        );
    }
}

#[test]
fn read_session_meta_without_an_end() {
    let meta = readable(&note_ended(""), &paris());
    assert_eq!(fields_of(meta.started), fields_of(started()));
    assert_eq!(meta.ended, None);
}

#[test]
fn an_unreadable_end_is_none_and_the_note_still_reads() {
    for line in [
        "ended: soon\n",
        "ended: 42\n",
        "ended: [2026-12-01]\n",
        "ended: null\n",
        "ended: ''\n",
        "ended: {at: '2026-12-01T15:52:40-03:00'}\n",
    ] {
        let meta = readable(&note_ended(line), &paris());
        assert_eq!(fields_of(meta.started), fields_of(started()), "{line}");
        assert_eq!(meta.ended, None, "{line}");
    }
}

#[test]
fn an_end_without_an_offset_is_local_time() {
    for (line, expected) in [
        ("ended: 2026-12-01T15:52:40\n", "2026-12-01T15:52:40-03:00"),
        (
            "ended: '2026-12-01T15:52:40'\n",
            "2026-12-01T15:52:40-03:00",
        ),
        ("ended: 2026-12-01\n", "2026-12-01T00:00:00-03:00"),
    ] {
        let meta = readable(&note_ended(line), &minus_3());
        let ended_at = meta.ended.unwrap_or_else(|| panic!("{line}: no end"));
        assert_eq!(fields_of(ended_at), fields_of(at(expected)), "{line}");
        assert_eq!(ended_at - meta.started, at(expected) - started(), "{line}");
    }
}

#[test]
fn an_end_out_of_range_is_none_and_the_note_still_reads() {
    for value in ["0001-01-01", "'9999-12-31T23:59'"] {
        let meta = readable(&note_ended(&format!("ended: {value}\n")), &minus_3());
        assert_eq!(fields_of(meta.started), fields_of(started()), "{value}");
        assert_eq!(meta.ended, None, "{value}");
    }
}

// ---------------------------------------------------------------- test_notebook_session.py: the transcript

fn long_body(size: usize) -> String {
    let mut body = String::new();
    for i in 0..size {
        let _ = write!(body, "**You:** line {i}\n\n");
    }
    body.chars().take(size).collect()
}

fn with_front_matter(keys: &str, body: &str) -> String {
    format!("---\n{keys}---\n{body}")
}

#[test]
fn transcript_is_the_body_only() {
    assert_eq!(transcript(&fresh_note(), 10_000), EXPECTED_BODY);
}

#[test]
fn transcript_at_the_budget_is_whole() {
    let body = long_body(1_000);
    assert_eq!(
        transcript(&with_front_matter("type: session\n", &body), 1_000),
        body
    );
}

#[test]
fn transcript_budget_keeps_both_ends() {
    let body = long_body(10_000);
    let text = with_front_matter("type: session\nnotes: pending\n", &body);
    for (budget, half) in [(1_000, 500), (999, 499)] {
        let head: String = body.chars().take(half).collect();
        let tail: String = body.chars().skip(10_000 - half).collect();
        assert_eq!(
            transcript(&text, budget),
            format!("{head}\n\n[…]\n\n{tail}"),
            "{budget}"
        );
    }
}

#[test]
fn transcript_of_a_note_with_broken_front_matter_is_the_whole_text() {
    let broken = "---\ntitle: [a}\n---\n\n## Conversation\n\n**You:** Hi\n\n";
    assert_eq!(transcript(broken, 10_000), broken);
}

#[test]
fn transcript_of_a_text_without_front_matter_is_the_whole_text() {
    assert_eq!(transcript("**You:** Hi\n", 10_000), "**You:** Hi\n");
}

#[test]
fn transcript_with_a_budget_under_two_keeps_no_characters() {
    let text = with_front_matter("type: session\n", &long_body(100));
    assert_eq!(transcript(&text, 1), "\n\n[…]\n\n");
}

// ---------------------------------------------------------------- test_notebook_mistakes.py

fn meta_at(day: u32, mistakes: Vec<NoteMistake>) -> SessionMeta {
    SessionMeta {
        path: RelPath::new(&format!("sessions/2026-12-{day:02}-1530.md")),
        started: at(&format!("2026-12-{day:02}T15:30:00-03:00")),
        notes: NoteStatus::Done,
        attempts: 1,
        title: None,
        summary: None,
        mistakes,
        requests: Vec::new(),
        ended: None,
    }
}

fn mistake(key: &str, label: &str, examples: &[&str]) -> NoteMistake {
    NoteMistake {
        key: key.to_owned(),
        label: label.to_owned(),
        examples: examples.iter().map(|&example| example.to_owned()).collect(),
    }
}

fn first() -> SessionMeta {
    meta_at(
        1,
        vec![
            mistake(PAST, "Past simple (irregular)", &["I goed → I went"]),
            mistake("articles", "Articles", &["a interview → an interview"]),
            mistake(PAST, "Past simple (irregular)", &["I seed → I saw"]),
        ],
    )
}

fn second() -> SessionMeta {
    meta_at(
        2,
        vec![mistake(PAST, "Irregular past", &["I buyed → I bought"])],
    )
}

fn third() -> SessionMeta {
    meta_at(
        3,
        vec![mistake(
            PAST,
            "Irregular past simple",
            &["I thinked → I thought"],
        )],
    )
}

fn sessions_of(counts: &[KeyCount]) -> Vec<(String, String)> {
    counts
        .iter()
        .map(|count| (count.key.clone(), count.sessions.to_string()))
        .collect()
}

fn pairs(items: &[(&str, u32)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(key, sessions)| ((*key).to_owned(), sessions.to_string()))
        .collect()
}

#[test]
fn recurring_sessions_is_three() {
    assert_eq!(RECURRING_SESSIONS, 3);
}

#[test]
fn key_counts_distinct_sessions() {
    let two = key_counts(&[first(), second()]);
    assert_eq!(sessions_of(&two), pairs(&[(PAST, 2), ("articles", 1)]));
    assert_eq!(recurring(&two).len(), 0);
    let three = key_counts(&[first(), second(), third()]);
    let recurrent = recurring(&three);
    assert_eq!(sessions_of(&recurrent), pairs(&[(PAST, 3)]));
}

#[test]
fn key_counts_takes_the_label_from_the_most_recent_session() {
    assert_eq!(key_counts(&[first(), second()])[0].label, "Irregular past");
    assert_eq!(
        key_counts(&[third(), first(), second()])[0].label,
        "Irregular past simple"
    );
    assert_eq!(
        key_counts(&[second(), third(), first()])[0].label,
        "Irregular past simple"
    );
}

#[test]
fn key_counts_collects_up_to_three_examples() {
    let past = &key_counts(&[first(), second(), third()])[0];
    assert_eq!(past.examples.len(), 3);
    let known = [
        "I goed → I went",
        "I seed → I saw",
        "I buyed → I bought",
        "I thinked → I thought",
    ];
    assert!(
        past.examples
            .iter()
            .all(|example| known.contains(&example.as_str()))
    );
}

#[test]
fn key_counts_of_one_note() {
    let note = meta_at(
        1,
        vec![mistake(
            "articles",
            "Articles",
            &["a interview → an interview"],
        )],
    );
    let counts = key_counts(&[note]);
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].key, "articles");
    assert_eq!(counts[0].label, "Articles");
    assert_eq!(counts[0].sessions.to_string(), "1");
    assert_eq!(counts[0].examples, ["a interview → an interview"]);
}

#[test]
fn key_counts_sorts_by_sessions_then_key() {
    let plain = |key: &str| mistake(key, key, &[]);
    let notes = [
        meta_at(
            1,
            vec![plain("prepositions"), plain("articles"), plain(PAST)],
        ),
        meta_at(
            2,
            vec![plain("prepositions"), plain(PAST), plain("articles")],
        ),
        meta_at(3, vec![plain("word-order"), plain(PAST)]),
    ];
    assert_eq!(
        sessions_of(&key_counts(&notes)),
        pairs(&[
            (PAST, 3),
            ("articles", 2),
            ("prepositions", 2),
            ("word-order", 1)
        ])
    );
}

#[test]
fn key_counts_of_nothing() {
    assert_eq!(key_counts(&[]).len(), 0);
    assert_eq!(
        key_counts(&[meta_at(1, Vec::new()), meta_at(2, Vec::new())]).len(),
        0
    );
}

#[test]
fn recurring_keeps_three_or_more_sessions_in_order() {
    let count = |key: &str, sessions| KeyCount {
        key: key.to_owned(),
        label: key.to_uppercase(),
        sessions,
        examples: Vec::new(),
    };
    let counts = [count("a", 5), count("b", 3), count("c", 2), count("d", 1)];
    let keys: Vec<String> = recurring(&counts)
        .into_iter()
        .map(|count| count.key)
        .collect();
    assert_eq!(keys, ["a", "b"]);
    assert_eq!(recurring(&[]).len(), 0);
}

#[test]
fn normalise_key_slugifies() {
    let none: Vec<String> = Vec::new();
    let past = vec![PAST.to_owned()];
    let articles = vec!["articles".to_owned()];
    for (raw, known, expected) in [
        ("Past simple (irregular)", &none, PAST),
        ("Past Simple Irregular", &past, PAST),
        (PAST, &past, PAST),
        ("Artículos", &none, "articulos"),
        ("Artículos", &articles, "articulos"),
        ("../../etc", &none, "etc"),
    ] {
        assert_eq!(normalise_key(raw, known), expected, "{raw:?}");
    }
}

#[test]
fn normalise_key_is_never_empty() {
    for raw in ["", "   ", "…", "../.."] {
        assert!(is_slug(&normalise_key(raw, &[])), "{raw:?}");
    }
}

#[test]
fn key_counts_reads_any_iterable_once() {
    let counts = key_counts(&[first(), second(), third()]);
    assert_eq!(sessions_of(&counts), pairs(&[(PAST, 3), ("articles", 1)]));
}

#[test]
fn key_counts_examples_are_distinct() {
    let again = meta_at(
        4,
        vec![mistake(PAST, "Irregular past simple", &["I goed → I went"])],
    );
    let same = meta_at(
        5,
        vec![mistake(PAST, "Irregular past simple", &["I goed → I went"])],
    );
    let past = &key_counts(&[again, same])[0];
    assert_eq!(past.sessions.to_string(), "2");
    assert_eq!(past.examples, ["I goed → I went"]);
}

#[test]
fn key_counts_keeps_spanish_labels_and_examples() {
    let note = meta_at(
        1,
        vec![
            mistake("ser-estar", "Ser / estar", &["Soy cansado → Estoy cansado"]),
            mistake(
                "ser-estar",
                "Ser y estar",
                &["Es en Madrid → Está en Madrid"],
            ),
        ],
    );
    let counts = key_counts(&[note]);
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].label, "Ser y estar");
    assert_eq!(counts[0].sessions.to_string(), "1");
    assert_eq!(
        counts[0].examples,
        [
            "Soy cansado → Estoy cansado",
            "Es en Madrid → Está en Madrid"
        ]
    );
}

#[test]
fn normalise_key_returns_every_known_slug_unchanged() {
    for known in [
        vec![PAST.to_owned()],
        vec![PAST.to_owned(), "articles".to_owned()],
    ] {
        for key in &known {
            assert_eq!(normalise_key(key, &known), *key);
        }
        assert_eq!(normalise_key("  PAST simple -- IRREGULAR  ", &known), PAST);
    }
}

// ---------------------------------------------------------------- test_notebook_guides.py

const TITLE: &str = "Talking about your experience";
const CATEGORY: &str = "job-interviews";
const REQUEST: &str = "una guía para hablar de mi experiencia en entrevistas";
const MARKER: &str = "\n\n*(shortened)*";
const PARAGRAPH: &str =
    "Use the past simple for finished actions: *I worked there for two years.*\n";

fn created() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).expect("2026-12-01")
}

fn guide(body: &str, request: Option<&str>, title: &str) -> (Vec<(String, Value)>, String) {
    split(&render_guide(title, CATEGORY, body, request, created()))
}

fn guide_body(size: usize) -> String {
    let body = format!(
        "# {TITLE}\n\n{}",
        PARAGRAPH.repeat(size / PARAGRAPH.len() + 1)
    );
    body.chars().take(size).collect()
}

fn keys_of(meta: &[(String, Value)]) -> Vec<&str> {
    meta.iter().map(|(key, _)| key.as_str()).collect()
}

#[test]
fn guide_max_chars() {
    assert_eq!(GUIDE_MAX_CHARS, 20_000);
}

#[test]
fn render_guide_strips_model_front_matter_and_truncates() {
    let model_body = format!("---\ntitle: x\n---\n# {TITLE}\n\n{PARAGRAPH}");
    let text = render_guide(TITLE, CATEGORY, &model_body, Some(REQUEST), created());
    let (meta, body) = split(&text);
    assert!(!text.contains("title: x"));
    assert_eq!(get(&meta, "title").py_str(), TITLE);
    assert_eq!(body.matches(&format!("# {TITLE}")).count(), 1);
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("# {TITLE}\n"))
    );
    assert!(body.contains(PARAGRAPH));

    let long = guide_body(25_000);
    let (_, body) = guide(&long, Some(REQUEST), TITLE);
    let kept: String = long.chars().take(20_000).collect();
    assert!(
        body.trim_end_matches('\n')
            .ends_with(&format!("{kept}{MARKER}"))
    );
    let one_more: String = long.chars().take(20_001).collect();
    assert!(!body.contains(&one_more));
    assert_eq!(body.matches("*(shortened)*").count(), 1);
    assert_eq!(body.trim().chars().count(), 20_000 + MARKER.chars().count());
}

#[test]
fn render_guide_front_matter() {
    let (meta, _) = guide(&format!("# {TITLE}\n\n{PARAGRAPH}"), Some(REQUEST), TITLE);
    assert_eq!(
        keys_of(&meta),
        ["type", "title", "category", "created", "request"]
    );
    assert_eq!(get(&meta, "type").py_str(), "guide");
    assert_eq!(get(&meta, "title").py_str(), TITLE);
    assert_eq!(get(&meta, "category").py_str(), CATEGORY);
    assert_eq!(get(&meta, "created").py_str(), "2026-12-01");
    assert_eq!(get(&meta, "request").py_str(), REQUEST);
}

#[test]
fn render_guide_without_a_request_has_no_request_key() {
    let (meta, _) = guide(&format!("# {TITLE}\n\n{PARAGRAPH}"), None, TITLE);
    assert_eq!(keys_of(&meta), ["type", "title", "category", "created"]);
}

#[test]
fn render_guide_adds_the_heading_when_the_body_has_none() {
    let (_, body) = guide(PARAGRAPH, Some(REQUEST), TITLE);
    let heading = format!("# {TITLE}");
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("{heading}\n"))
    );
    assert_eq!(body.matches(&heading).count(), 1);
    assert!(body.find(&heading) < body.find(PARAGRAPH));
}

#[test]
fn render_guide_at_the_limit_is_not_shortened() {
    let exact = guide_body(20_000);
    let (_, body) = guide(&exact, Some(REQUEST), TITLE);
    assert!(!body.contains("*(shortened)*"));
    assert_eq!(body.trim(), exact.trim());
}

#[test]
fn render_guide_measures_the_body_after_stripping_the_model_front_matter() {
    let exact = guide_body(20_000);
    let (_, body) = guide(
        &format!("---\ntitle: x\ntags: [a, b]\n---\n{exact}"),
        Some(REQUEST),
        TITLE,
    );
    assert!(!body.contains("*(shortened)*"));
    assert_eq!(body.trim(), exact.trim());
}

#[test]
fn render_guide_strips_only_one_front_matter_block() {
    let model_body = format!("---\ntitle: x\n---\n# {TITLE}\n\n---\nkeep: me\n---\n{PARAGRAPH}");
    let (_, body) = guide(&model_body, Some(REQUEST), TITLE);
    assert!(!body.contains("title: x"));
    assert!(body.contains("---\nkeep: me\n---\n"));
}

#[test]
fn render_guide_keeps_model_text_out_of_the_yaml() {
    let hostile = "Interviews\n---\ntype: session\nevil: true";
    let (meta, _) = guide(PARAGRAPH, Some("ejercicios\n---\nevil: true"), hostile);
    assert_eq!(get(&meta, "type").py_str(), "guide");
    assert_eq!(get(&meta, "title").py_str(), hostile);
    assert_eq!(
        get(&meta, "request").py_str(),
        "ejercicios\n---\nevil: true"
    );
    assert!(!meta.iter().any(|(key, _)| key == "evil"));
}

#[test]
fn render_guide_strips_model_front_matter_after_leading_blank_lines() {
    let model_body = format!("\n\n---\ntitle: x\ntags: [a, b]\n---\n# {TITLE}\n\n{PARAGRAPH}");
    let (_, body) = guide(&model_body, Some(REQUEST), TITLE);
    assert!(!body.contains("title: x"));
    assert!(!body.contains("tags:"));
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("# {TITLE}\n"))
    );
    assert_eq!(body.matches(&format!("# {TITLE}")).count(), 1);
    assert!(body.contains(PARAGRAPH));
}

#[test]
fn render_guide_keeps_a_rule_that_never_closes() {
    let (_, body) = guide(
        "---\nA rule, then the guide.\n\nUse the past simple.\n",
        Some(REQUEST),
        TITLE,
    );
    assert!(body.contains("A rule, then the guide."));
    assert!(body.contains("Use the past simple."));
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("# {TITLE}\n"))
    );
}

#[test]
fn render_guide_strips_crlf_model_front_matter() {
    let (_, body) = guide(
        &format!("---\r\ntitle: x\r\n---\r\n# {TITLE}\r\n\r\nText.\r\n"),
        Some(REQUEST),
        TITLE,
    );
    assert!(!body.contains("title: x"));
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("# {TITLE}\r\n"))
    );
}

#[test]
fn render_guide_of_an_empty_body_is_its_heading() {
    let (meta, body) = guide("", Some(REQUEST), TITLE);
    assert_eq!(get(&meta, "title").py_str(), TITLE);
    assert_eq!(body.trim(), format!("# {TITLE}"));
    assert!(body.ends_with('\n'));
}

#[test]
fn render_guide_keeps_spanish_text_readable() {
    let title = "Guía de entrevistas: cómo hablar de tu experiencia";
    let text = render_guide(
        title,
        "entrevistas",
        "¿Qué dices? Ñandú.\n",
        Some(REQUEST),
        created(),
    );
    assert!(
        text.contains(&format!("title: '{title}'")) || text.contains(&format!("title: {title}"))
    );
    assert!(!text.contains("\\u"));
    let (meta, body) = split(&text);
    assert_eq!(get(&meta, "title").py_str(), title);
    assert_eq!(get(&meta, "request").py_str(), REQUEST);
    assert!(
        body.trim_start_matches('\n')
            .starts_with(&format!("# {title}\n"))
    );
    assert!(body.contains("¿Qué dices? Ñandú.\n"));
}

// ---------------------------------------------------------------- the golden: text and paths

#[test]
fn the_golden_is_python_3_14_10_with_unicode_16_and_pyyaml_6_0_3() {
    assert_eq!(GOLDEN.versions.python, "3.14.10");
    assert_eq!(GOLDEN.versions.unicode, "16.0.0");
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
}

#[test]
fn slugs_and_mistake_keys_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.slugs {
        let ours = slugify(&case.text, &case.fallback);
        if ours != case.slug {
            wrong.push(format!(
                "slugify({:?}, {:?}) is {ours:?}, Python's {:?}",
                case.text, case.fallback, case.slug
            ));
        }
    }
    let known = [PAST.to_owned(), "articles".to_owned()];
    for case in &GOLDEN.normalise_keys {
        let ours = normalise_key(&case.raw, &known);
        if ours != case.key {
            wrong.push(format!(
                "normalise_key({:?}) is {ours:?}, Python's {:?}",
                case.raw, case.key
            ));
        }
    }
    report(
        "slugs",
        GOLDEN.slugs.len() + GOLDEN.normalise_keys.len(),
        wrong,
    );
}

#[test]
fn nfkd_without_marks_and_casefold_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.marks {
        let ours = without_marks_nfkd(&case.text);
        if ours != case.result {
            wrong.push(format!(
                "without_marks_nfkd({:?}) is {ours:?}, Python's {:?}",
                case.text, case.result
            ));
        }
    }
    for case in &GOLDEN.casefolds {
        let ours = casefold(&case.text);
        if ours != case.result {
            wrong.push(format!(
                "casefold({:?}) is {ours:?}, Python's {:?}",
                case.text, case.result
            ));
        }
    }
    report("texts", GOLDEN.marks.len() + GOLDEN.casefolds.len(), wrong);
}

fn path_differs(item: &PathItem) -> Vec<String> {
    let path = RelPath::new(&item.text);
    let mut wrong = Vec::new();
    let mut compare = |what: &str, ours: String, theirs: &str| {
        if ours != theirs {
            wrong.push(format!("{what} {ours:?}, Python's {theirs:?}"));
        }
    };
    compare("str", path.to_string(), &item.shown);
    compare("as_str", path.as_str().to_owned(), &item.shown);
    compare("root", path.root().to_string(), &item.root);
    compare("name", path.name().to_string(), &item.name);
    compare("stem", path.stem().to_string(), &item.stem);
    compare("suffix", path.suffix().to_string(), &item.suffix);
    compare("parent", path.parent().to_string(), &item.parent);
    compare(
        "parts",
        format!("{:?}", parts_of(&path)),
        &format!("{:?}", item.parts),
    );
    compare(
        "is_absolute",
        path.is_absolute().to_string(),
        &item.is_absolute.to_string(),
    );
    for (name, expected, error) in &item.with_name {
        let ours = path.with_name(name).map(|path| path.to_string());
        let theirs = match (expected, error) {
            (Some(path), _) => Ok(path.clone()),
            (None, error) => Err(error.clone().unwrap_or_default()),
        };
        compare(
            &format!("with_name({name:?})"),
            format!("{ours:?}"),
            &format!("{theirs:?}"),
        );
    }
    wrong
}

#[test]
fn rel_path_is_pure_posix_path() {
    let paths = &GOLDEN.paths;
    let mut wrong = Vec::new();
    for item in &paths.items {
        let differs = path_differs(item);
        if !differs.is_empty() {
            wrong.push(format!(
                "PurePosixPath({:?}): {}",
                item.text,
                differs.join("; ")
            ));
        }
    }
    for case in &paths.joins {
        let ours = RelPath::new(&case.left).join(&case.right).to_string();
        if ours != case.joined {
            wrong.push(format!(
                "{:?} / {:?} is {ours:?}, Python's {:?}",
                case.left, case.right, case.joined
            ));
        }
    }
    for case in &paths.relations {
        let (path, base) = (RelPath::new(&case.path), RelPath::new(&case.base));
        let relative = path.relative_to(&base).map(|path| path.to_string());
        let expected = match (&case.relative, &case.error) {
            (Some(path), _) => Ok(path.clone()),
            (None, error) => Err(error.clone().unwrap_or_default()),
        };
        if relative != expected {
            wrong.push(format!(
                "{:?}.relative_to({:?}) is {relative:?}, Python's {expected:?}",
                case.path, case.base
            ));
        }
        if path.is_within(&base) != case.within {
            wrong.push(format!(
                "{:?}.is_within({:?}) is {}, Python's {}",
                case.path, case.base, !case.within, case.within
            ));
        }
    }
    report(
        "path cases",
        paths.items.len() + paths.joins.len() + paths.relations.len(),
        wrong,
    );
}

#[test]
fn rel_paths_sort_and_compare_as_python_s() {
    let paths = &GOLDEN.paths;
    let mut sorted: Vec<RelPath> = paths
        .items
        .iter()
        .map(|item| RelPath::new(&item.text))
        .collect();
    sorted.sort();
    let shown: Vec<String> = sorted.iter().map(ToString::to_string).collect();
    assert_eq!(shown, paths.sorted);
    let hasher = std::hash::RandomState::new();
    for group in &paths.groups {
        let first = RelPath::new(&group[0]);
        for text in &group[1..] {
            let other = RelPath::new(text);
            assert_eq!(first, other, "{:?} == {text:?}", group[0]);
            assert_eq!(
                hasher.hash_one(&first),
                hasher.hash_one(&other),
                "{:?} hashes as {text:?}",
                group[0]
            );
        }
    }
    for (index, left) in paths.items.iter().enumerate() {
        for right in &paths.items[index + 1..] {
            let same = left.shown == right.shown;
            assert_eq!(
                RelPath::new(&left.text) == RelPath::new(&right.text),
                same,
                "{:?} == {:?}",
                left.text,
                right.text
            );
        }
    }
}

#[test]
fn session_exercise_and_guide_paths_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.session_paths {
        let taken: HashSet<String> = case.taken.iter().cloned().collect();
        let ours = session_path(time(&case.started), &taken).to_string();
        if ours != case.path {
            wrong.push(format!(
                "session_path({:?}, {:?}) is {ours:?}, Python's {:?}",
                case.started, case.taken, case.path
            ));
        }
    }
    for case in &GOLDEN.exercises_paths {
        let ours = exercises_path(&case.key).to_string();
        if ours != case.path {
            wrong.push(format!(
                "exercises_path({:?}) is {ours:?}, Python's {:?}",
                case.key, case.path
            ));
        }
    }
    for case in &GOLDEN.guide_paths {
        let ours = guide_path(&case.category, &case.slug).to_string();
        if ours != case.path {
            wrong.push(format!(
                "guide_path({:?}, {:?}) is {ours:?}, Python's {:?}",
                case.category, case.slug, case.path
            ));
        }
    }
    let total =
        GOLDEN.session_paths.len() + GOLDEN.exercises_paths.len() + GOLDEN.guide_paths.len();
    report("paths", total, wrong);
}

// ---------------------------------------------------------------- the golden: times

/// Python's value with the ruling applied: a fraction of a second in the offset is cut.
fn iso_expected(value: &IsoValue) -> (NaiveDateTime, Option<i64>) {
    (naive_of(&value.naive), value.offset)
}

#[test]
fn from_isoformat_is_the_c_fromisoformat() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.isoformats {
        let ours = from_isoformat(&case.text).map(|value| {
            (
                value.naive,
                value
                    .offset
                    .map(|offset| i64::from(offset.local_minus_utc())),
            )
        });
        let theirs = case.value.as_ref().map(iso_expected);
        if ours != theirs {
            let pure = if case.pure_agrees {
                ""
            } else {
                " (where _pydatetime's differs)"
            };
            wrong.push(format!(
                "fromisoformat({:?}) is {ours:?}, Python's {theirs:?}{pure}",
                case.text
            ));
        }
    }
    let accepted = GOLDEN
        .isoformats
        .iter()
        .filter(|case| case.value.is_some())
        .count();
    assert!(accepted > 40 && GOLDEN.isoformats.len() - accepted > 40);
    report("strings", GOLDEN.isoformats.len(), wrong);
}

/// C's `datetime_fromisoformat` makes hour 24 the next day's midnight only within months 1 to 12
/// (a day 0 or a year 0's 31 December roll over too); month 0 is refused, as `datetime()`
/// refuses it.
#[test]
fn hour_24_is_the_next_day_within_months_1_to_12() {
    let read = |text: &str| from_isoformat(text).map(|value| naive_fields(value.naive));
    assert_eq!(read("2026-12-31T24:00"), Some([2027, 1, 1, 0, 0, 0, 0]));
    assert_eq!(read("2026-12-00T24:00"), Some([2026, 12, 1, 0, 0, 0, 0]));
    assert_eq!(read("0000-12-31T24:00"), Some([1, 1, 1, 0, 0, 0, 0]));
    for refused in [
        "2026-00-00T24:00",
        "20260000T24:00:00+0530",
        "2026-00-15T24:00",
        "2026-13-00T24:00",
        "2026-01-00T24:00:01",
        "2026-02-29T24:00",
    ] {
        assert_eq!(read(refused), None, "{refused:?}");
    }
}

#[test]
fn an_offset_with_a_fraction_of_a_second_is_cut_to_whole_seconds() {
    let cut = |text: &str| {
        from_isoformat(text)
            .and_then(|value| value.offset)
            .map(|offset| offset.local_minus_utc())
    };
    assert_eq!(cut("2026-12-01T15:30:12+01:00:00.5"), Some(3600));
    assert_eq!(cut("2026-12-01T15:30:12-01:00:00.000001"), Some(-3600));
    let fractions = GOLDEN
        .isoformats
        .iter()
        .filter(|case| {
            case.value
                .as_ref()
                .and_then(|value| value.offset_us)
                .is_some_and(|us| us % 1_000_000 != 0)
        })
        .count();
    assert_eq!(fractions, 2, "the golden's offsets with a fraction");
}

#[test]
fn local_zone_reads_naive_times_as_python_s_astimezone() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.local_times {
        let zone = zone_named(&case.zone);
        let ours = zone(naive_of(&case.naive)).map(fields_of);
        if ours != case.aware {
            wrong.push(format!(
                "{} {:?} is {ours:?}, Python's {:?}",
                case.zone, case.naive, case.aware
            ));
        }
    }
    report("local times", GOLDEN.local_times.len(), wrong);
}

#[test]
fn local_aware_keeps_an_aware_time_and_reads_a_naive_one_through_the_zone() {
    let zone = paris();
    let aware = PyDateTime {
        naive: naive_of(&[2026, 3, 29, 2, 30, 0, 0]),
        offset: Some(offset_of(-10_800)),
    };
    assert_eq!(
        local_aware(&aware, &zone).map(fields_of),
        Some([2026, 3, 29, 2, 30, 0, 0, -10_800])
    );
    for case in &GOLDEN.local_times {
        let zone = zone_named(&case.zone);
        let naive = PyDateTime {
            naive: naive_of(&case.naive),
            offset: None,
        };
        assert_eq!(
            local_aware(&naive, &zone).map(fields_of),
            case.aware,
            "{} {:?}",
            case.zone,
            case.naive
        );
    }
}

#[test]
fn the_system_zone_is_chrono_s_local_zone_with_python_s_ends() {
    let zone = system_zone();
    for month in 1..=12 {
        let naive = naive_of(&[2026, month, 15, 12, 0, 0, 0]);
        if let LocalResult::Single(local) = chrono::Local.from_local_datetime(&naive) {
            assert_eq!(
                zone(naive).map(fields_of),
                Some(fields_of(local.fixed_offset())),
                "{naive}"
            );
        }
    }
    for fields in [
        [1, 1, 1, 0, 0, 0, 0],
        [1, 1, 1, 23, 59, 59, 0],
        [9999, 12, 31, 0, 0, 0, 0],
        [9999, 12, 31, 23, 59, 0, 0],
    ] {
        assert_eq!(zone(naive_of(&fields)), None, "{fields:?}");
    }
}

// ---------------------------------------------------------------- the golden: the note

#[test]
fn rendered_notes_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.notes {
        let ours = render_session_note(&record_of(case), time(&case.ended));
        if ours != case.text {
            wrong.push(format!(
                "{:?}: {ours:?}\n  Python's {:?}",
                case.name, case.text
            ));
        }
    }
    report("notes", GOLDEN.notes.len(), wrong);
}

#[test]
fn metas_read_from_notes_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.metas {
        let zone = zone_named(&case.zone);
        let ours = read_session_meta(&RelPath::new(&case.path), &case.text, &zone)
            .map(|meta| meta.as_ref().map(meta_json));
        // Where Python raised, the exception escapes `read_session_meta`.
        let theirs = match &case.raised {
            Some(raised) => Err(escaped(&raised.shown)),
            None => Ok(case.meta.as_ref().map(ruled)),
        };
        if ours != theirs {
            wrong.push(format!(
                "{} {:?} ({:?}): {ours:?}\n  Python's {theirs:?}",
                case.zone,
                case.name,
                short(&case.text)
            ));
        }
    }
    report("metas", GOLDEN.metas.len(), wrong);
}

/// An exception Python lets past `_load` (`ValueError`, `KeyError`) is not a `FrontMatterError`
/// there, and `read_session_meta` does not catch it: it reaches the note worker (the job's error)
/// and the library (a 500). It escapes here too, with Python's text.
#[test]
fn a_note_whose_yaml_python_let_escape_escapes_with_python_s_text() {
    let cases: Vec<&MetaCase> = GOLDEN
        .metas
        .iter()
        .filter(|case| case.raised.is_some())
        .collect();
    assert_eq!(cases.len(), 6, "three notes under two zones");
    for case in cases {
        let Some(raised) = &case.raised else { continue };
        let zone = zone_named(&case.zone);
        let outcome = read_session_meta(&RelPath::new(&case.path), &case.text, &zone)
            .map(|meta| meta.is_some());
        assert_eq!(
            outcome,
            Err(escaped(&raised.shown)),
            "{:?}, where Python raised {}",
            case.name,
            raised.class
        );
    }
    for (value, message) in [
        (
            "2026-02-30",
            "day 30 must be in range 1..28 for month 2 in year 2026",
        ),
        ("2026-13-01", "month must be in 1..12, not 13"),
    ] {
        let outcome = read_session_meta(&RelPath::new(PATH), &note_started(value), &paris())
            .map(|meta| meta.is_some());
        assert_eq!(outcome, Err(escaped(message)), "{value}");
    }
    let outcome = transcript_for_model(&note_started("2026-02-30"), 100);
    assert_eq!(
        outcome,
        Err(escaped(
            "day 30 must be in range 1..28 for month 2 in year 2026"
        ))
    );
}

#[test]
fn attempts_past_64_bits_read_as_zero() {
    for (name, attempts) in [
        ("attempts past 64 bits", "0"),
        ("attempts at the 64-bit edge", "9223372036854775807"),
        ("attempts past the 64-bit edge", "0"),
        ("negative attempts", "-4"),
        ("attempts in hex", "16"),
    ] {
        let meta = read_named(name).unwrap_or_else(|| panic!("{name}: None"));
        assert_eq!(meta.attempts.to_string(), attempts, "{name}");
    }
}

#[test]
fn transcripts_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.transcripts {
        let ours = transcript_for_model(&case.text, case.budget);
        // Where Python raised, the exception escapes.
        let theirs = match (&case.result, &case.raised) {
            (Some(result), _) => Ok(result.clone()),
            (None, raised) => Err(escaped(
                raised.as_ref().map_or("", |raised| raised.shown.as_str()),
            )),
        };
        if ours != theirs {
            wrong.push(format!(
                "{:?} at {}: {ours:?}\n  Python's {theirs:?}",
                case.name, case.budget
            ));
        }
    }
    assert_eq!(
        GOLDEN
            .transcripts
            .iter()
            .filter(|case| case.raised.is_some())
            .count(),
        1
    );
    report("transcripts", GOLDEN.transcripts.len(), wrong);
}

fn metas_of(specs: &[MetaSpec]) -> Vec<SessionMeta> {
    specs
        .iter()
        .enumerate()
        .map(|(index, (started_at, mistakes))| SessionMeta {
            path: RelPath::new(&format!("sessions/{index}.md")),
            started: time(started_at),
            notes: NoteStatus::Done,
            attempts: 1,
            title: None,
            summary: None,
            mistakes: mistakes
                .iter()
                .map(|(key, label, examples)| NoteMistake {
                    key: key.clone(),
                    label: label.clone(),
                    examples: examples.clone(),
                })
                .collect(),
            requests: Vec::new(),
            ended: None,
        })
        .collect()
}

#[test]
fn key_counts_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.key_counts {
        let ours: Vec<(String, String, String, Vec<String>)> = key_counts(&metas_of(&case.metas))
            .into_iter()
            .map(|count| {
                (
                    count.key,
                    count.label,
                    count.sessions.to_string(),
                    count.examples,
                )
            })
            .collect();
        let theirs: Vec<(String, String, String, Vec<String>)> = case
            .counts
            .iter()
            .map(|(key, label, sessions, examples)| {
                (
                    key.clone(),
                    label.clone(),
                    sessions.to_string(),
                    examples.clone(),
                )
            })
            .collect();
        if ours != theirs {
            wrong.push(format!("{:?}: {ours:?}\n  Python's {theirs:?}", case.name));
        }
    }
    report("key counts", GOLDEN.key_counts.len(), wrong);
}

#[test]
fn rendered_guides_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.guides {
        let created = NaiveDate::from_ymd_opt(
            case.created[0],
            int(case.created[1].into()),
            int(case.created[2].into()),
        )
        .expect("a date");
        let ours = render_guide(
            &case.title,
            &case.category,
            &case.body,
            case.request.as_deref(),
            created,
        );
        if ours != case.text {
            wrong.push(format!(
                "{:?}: {:?}\n  Python's {:?}",
                case.name,
                short(&ours),
                short(&case.text)
            ));
        }
    }
    report("guides", GOLDEN.guides.len(), wrong);
}

// ---------------------------------------------------------------- size

/// Python counts with `dict`s: 5,000 notes of 25,000 distinct keys take it 31 ms. The panel
/// counts every note's keys (Review Focus 2: 5,000 notes answer within 2 s warm). From 500
/// notes to 5,000 (and ten times the keys) the count takes about ten times as long; a scan of
/// the keys counted so far for each key, a hundred times.
#[test]
fn key_counts_of_5000_notes_with_25000_keys_in_linear_time() {
    const NOTES: usize = 5000;
    // Each note's five keys among `keys_per_note` keys a note: each key in `sessions` notes.
    for (keys_per_note, sessions) in [(5, 1), (1, 5)] {
        scaling_support::assert_grows_at_most(
            &format!("counting the keys of notes, each key in {sessions}"),
            (NOTES / 10, NOTES),
            scaling_support::LINEAR_TEN_TIMES,
            |notes| {
                let keys = notes * keys_per_note;
                let metas: Vec<SessionMeta> = (0..notes)
                    .map(|note| {
                        let mut meta = meta_at(1, Vec::new());
                        meta.path = RelPath::new(&format!("sessions/{note}.md"));
                        meta.started += TimeDelta::minutes(i64::try_from(note).unwrap_or(0));
                        meta.mistakes = (0..5)
                            .map(|index| {
                                let key = format!("key-{}", (note * 5 + index) % keys);
                                mistake(&key, "Label", &["an example", "another"])
                            })
                            .collect();
                        meta
                    })
                    .collect();
                let (took, counts) = scaling_support::timed(|| key_counts(&metas));
                assert_eq!(counts.len(), keys);
                assert!(counts.iter().all(|count| count.sessions == sessions));
                let first: Vec<&str> = counts
                    .iter()
                    .take(3)
                    .map(|count| count.key.as_str())
                    .collect();
                assert_eq!(first, ["key-0", "key-1", "key-10"]);
                took
            },
        );
    }
}

// ---------------------------------------------------------------- Review Focus 3: time zones

/// A note is named by its own `started` day, in its own offset, whatever the api's zone.
#[test]
fn a_note_started_23_30_minus_03_is_named_by_its_own_day() {
    let late = at("2026-12-01T23:30:00-03:00");
    assert_eq!(
        session_path(late, &HashSet::new()).to_string(),
        "sessions/2026-12-01-2330.md"
    );
    let mut record = SessionRecord::new(late, CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", "Good night", InputSource::Voice);
    let text = render_session_note(&record, at("2026-12-01T23:59:00-03:00"));
    for zone in [paris(), minus_3()] {
        let meta = readable(&text, &zone);
        assert_eq!(
            fields_of(meta.started),
            [2026, 12, 1, 23, 30, 0, 0, -10_800]
        );
        assert_eq!(
            meta.started.date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 1).expect("1 Dec")
        );
        assert_eq!(
            session_path(meta.started, &HashSet::new()).to_string(),
            "sessions/2026-12-01-2330.md"
        );
    }
    // Written by hand without an offset, it is the api's local time: here, three hours west.
    let by_hand = readable(&note_started("'2026-12-01T23:30'"), &minus_3());
    assert_eq!(
        fields_of(by_hand.started),
        [2026, 12, 1, 23, 30, 0, 0, -10_800]
    );
    assert_eq!(
        session_path(by_hand.started, &HashSet::new()).to_string(),
        "sessions/2026-12-01-2330.md"
    );
}

/// Naive times in Paris's spring gap and autumn overlap read as Python's `astimezone()` reads
/// them, through the zone.
#[test]
fn naive_times_in_a_dst_gap_and_overlap_read_as_python() {
    let zone = paris();
    let gap = readable(&note_started("2026-03-29T02:30:00"), &zone);
    assert_eq!(fields_of(gap.started), [2026, 3, 29, 3, 30, 0, 0, 7200]);
    let overlap = readable(&note_started("'2026-10-25T02:30'"), &zone);
    assert_eq!(
        fields_of(overlap.started),
        [2026, 10, 25, 2, 30, 0, 0, 7200]
    );
    let after = readable(&note_started("'2026-10-25T03:00'"), &zone);
    assert_eq!(fields_of(after.started), [2026, 10, 25, 3, 0, 0, 0, 3600]);
    let cases: Vec<&MetaCase> = GOLDEN
        .metas
        .iter()
        .filter(|case| {
            case.zone == "paris"
                && (case.name.contains("gap")
                    || case.name.contains("overlap")
                    || case.name.contains("day"))
        })
        .collect();
    assert!(cases.len() >= 9, "{} Paris cases", cases.len());
    for case in cases {
        let ours = meta_at_path(&case.path, &case.text, &zone).map(|meta| meta_json(&meta));
        assert_eq!(ours, case.meta.as_ref().map(ruled), "{:?}", case.name);
    }
}
