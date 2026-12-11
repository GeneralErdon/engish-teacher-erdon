//! Exercise files, as `exercises.py` writes and reads them: fill-in-the-blank sets appended over
//! time, one file per mistake key or topic, with the solutions folded in a callout. The learner
//! fills in the blanks in the file itself; the next pass finds what they wrote and puts a verdict
//! under each item.

use std::fmt::Write as _;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use unicode_general_category::{GeneralCategory, get_general_category};
use vt_contracts::validate::{Issue, Loc, value_error};

use super::frontmatter::join_front_matter;
use super::paths::exercises_path;
use super::state::ExerciseItemRecord;
use crate::pydantic_lax::{Extra, Read, list_of, model, nullable, string};
use crate::pydatetime::date_isoformat;
use crate::pystr::{casefold, is_word, split_whitespace, splitlines, strip};
use crate::pyyaml::Value;

pub const BLANK: &str = "____";
pub const VERDICT_RIGHT: &str = "✓";
pub const VERDICT_WRONG: &str = "✗";

/// `_BLANKS`.
static BLANKS: LazyLock<Regex> = LazyLock::new(|| Regex::new("_{3,}").expect("a valid pattern"));

/// One exercise: a prompt with one blank, its accepted answers, and a hint (accepted from the
/// model; not written into the file yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExerciseItem {
    pub prompt: String,
    pub answers: Vec<String>,
    pub hint: Option<String>,
}

/// A set of 5 to 10 exercises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExerciseSet {
    pub title: String,
    pub items: Vec<ExerciseItem>,
}

/// An item the learner filled in, with what they wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilledItem {
    pub record: ExerciseItemRecord,
    pub answer: String,
}

/// The check's verdict on an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExerciseVerdict {
    pub item_id: String,
    pub correct: bool,
    pub explanation: String,
}

fn one_line(text: &str) -> String {
    split_whitespace(text).join(" ")
}

/// `_one_blank`: the prompt on one line, each run of three underscores or more a blank; exactly
/// one blank.
fn prompt(value: &Value, loc: Vec<Loc>) -> Read<String> {
    let text = string(value, loc.clone())?;
    let prompt = BLANKS.replace_all(&one_line(&text), BLANK).into_owned();
    if prompt.matches(BLANK).count() != 1 {
        return Err(vec![value_error(
            loc,
            &format!("the prompt must contain exactly one blank ({BLANK})"),
        )]);
    }
    Ok(prompt)
}

fn exercise_item(value: &Value, loc: Vec<Loc>) -> Read<Option<ExerciseItem>> {
    let mut fields = model(
        value,
        loc,
        "ExerciseItem",
        &["prompt", "answers", "hint"],
        Extra::Ignore,
    )?;
    let prompt = fields.required("prompt", prompt);
    let answers = fields.required("answers", list_of(1, None, string));
    let hint = fields.optional("hint", None, nullable(string));
    fields.finish()?;
    Ok((|| {
        Some(ExerciseItem {
            prompt: prompt?,
            answers: answers?,
            hint: hint?,
        })
    })())
}

impl ExerciseSet {
    /// `ExerciseSet.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        let mut fields = model(
            value,
            Vec::new(),
            "ExerciseSet",
            &["title", "items"],
            Extra::Ignore,
        )?;
        let title = fields.required("title", string);
        let items = fields.required("items", list_of(5, Some(10), exercise_item));
        fields.finish()?;
        Ok(Self {
            title: title.unwrap_or_default(),
            items: items.unwrap_or_default().into_iter().flatten().collect(),
        })
    }
}

/// `append_set`: the file with one more set at its end (a new file gets front matter and a
/// heading), and a record per item.
#[must_use]
pub fn append_set(
    text: Option<&str>,
    key: &str,
    exercises: &ExerciseSet,
    set_number: i64,
    today: NaiveDate,
) -> (String, Vec<ExerciseItemRecord>) {
    let day = date_isoformat(today);
    let mut written = if let Some(text) = text {
        text.to_owned()
    } else {
        let meta = vec![
            ("type".to_owned(), Value::Str("exercises".to_owned())),
            ("key".to_owned(), Value::Str(key.to_owned())),
            ("title".to_owned(), Value::Str(exercises.title.clone())),
            ("created".to_owned(), Value::Str(day.clone())),
        ];
        // Strings only, which `_dump` always writes.
        join_front_matter(&meta, &format!("\n# {}\n", one_line(&exercises.title)))
            .unwrap_or_default()
    };
    let _ = write!(written, "\n## Set {set_number} · {day}\n\n");
    let path = exercises_path(key).to_string();
    let mut records = Vec::with_capacity(exercises.items.len());
    for (number, item) in (1_i64..).zip(&exercises.items) {
        let answers: Vec<String> = item.answers.iter().map(|answer| one_line(answer)).collect();
        let _ = write!(
            written,
            "{number}. {}
   > [!success]- Solution
   > {}
",
            item.prompt,
            answers.join(" / ")
        );
        records.push(ExerciseItemRecord {
            id: format!("{key}/{set_number}/{number}"),
            path: path.clone(),
            set: set_number,
            number,
            prompt: item.prompt.clone(),
            answers: item.answers.clone(),
            verdict: None,
        });
    }
    (written, records)
}

/// `_normal`: case folded, white space as single spaces, final punctuation off.
fn normal(text: &str) -> String {
    one_line(&casefold(text))
        .trim_end_matches(['.', '!', '?', ' '])
        .to_owned()
}

/// `answer_matches`: equal to an accepted answer, ignoring case, spacing and final punctuation.
#[must_use]
pub fn answer_matches(answer: &str, accepted: &[String]) -> bool {
    let given = normal(answer);
    accepted.iter().any(|candidate| given == normal(candidate))
}

/// `_item_line`: the index of item `number`'s line inside `## Set <set_number>`.
fn item_line(lines: &[&str], set_number: i64, number: i64) -> Option<usize> {
    let mut in_set = false;
    let exact = format!("## Set {set_number}");
    let spaced = format!("## Set {set_number} ");
    let item = format!("{number}. ");
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with("## ") {
            let heading = line.trim_end_matches(['\r', '\n']);
            in_set = heading == exact || heading.starts_with(&spaced);
            continue;
        }
        if in_set && line.starts_with(&item) {
            return Some(index);
        }
    }
    None
}

/// `_answer`: what the learner wrote in place of the blank, if the rest of the line is the
/// prompt's.
fn answer(line: &str, number: i64, prompt: &str) -> Option<String> {
    let lead = format!("{number}. ").chars().count();
    let content: String = line
        .trim_end_matches(['\r', '\n'])
        .chars()
        .skip(lead)
        .collect();
    if content.contains(BLANK) {
        return None;
    }
    let (before, after) = prompt.split_once(BLANK)?;
    let (before, after) = (strip(before), strip(after));
    let written = strip(&content);
    let length = written.chars().count();
    let (before_length, after_length) = (before.chars().count(), after.chars().count());
    if length < before_length + after_length {
        return None;
    }
    if !(written.starts_with(before) && written.ends_with(after)) {
        return None;
    }
    let middle: String = written
        .chars()
        .skip(before_length)
        .take(length - before_length - after_length)
        .collect();
    let answer = strip(&middle);
    (!answer.is_empty()).then(|| answer.to_owned())
}

/// `_judged`: whether the item on line `index` is already followed by a verdict line, whoever
/// wrote it: a verdict is never written twice.
fn judged(lines: &[&str], index: usize) -> bool {
    let following = lines.get(index + 1).map_or("", |line| strip(line));
    following.starts_with(VERDICT_RIGHT) || following.starts_with(VERDICT_WRONG)
}

/// `filled_items`: items without a verdict whose blank the learner replaced, with what they
/// wrote. An item rewritten beyond recognition, or already followed by a verdict line, is
/// skipped.
#[must_use]
pub fn filled_items(text: &str, records: &[ExerciseItemRecord]) -> Vec<FilledItem> {
    let lines = splitlines(text, true);
    let mut filled = Vec::new();
    for record in records {
        if record.verdict.is_some() {
            continue;
        }
        let Some(index) = item_line(&lines, record.set, record.number) else {
            continue;
        };
        if judged(&lines, index) {
            continue;
        }
        if let Some(answer) = lines
            .get(index)
            .and_then(|line| answer(line, record.number, &record.prompt))
        {
            filled.push(FilledItem {
                record: record.clone(),
                answer,
            });
        }
    }
    filled
}

/// `write_verdicts`: one line under each item, before its callout: `✓`, or
/// `✗ <answer>: <why>`.
#[must_use]
pub fn write_verdicts(text: &str, verdicts: &[(FilledItem, ExerciseVerdict)]) -> String {
    let mut lines: Vec<String> = splitlines(text, true)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut inserts: Vec<(usize, String)> = Vec::new();
    {
        let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
        for (item, verdict) in verdicts {
            let Some(index) = item_line(&borrowed, item.record.set, item.record.number) else {
                continue;
            };
            let expected = item
                .record
                .answers
                .first()
                .map(|answer| one_line(answer))
                .unwrap_or_default();
            let why = one_line(&verdict.explanation);
            let mark = if verdict.correct {
                format!("   {VERDICT_RIGHT}")
            } else {
                format!("   {VERDICT_WRONG} {expected}: {why}")
            };
            inserts.push((index, mark));
        }
    }
    // `sorted(…, reverse=True)` is stable: equal indexes keep their order.
    inserts.sort_by_key(|(index, _)| std::cmp::Reverse(*index));
    for (index, mark) in inserts {
        if let Some(line) = lines.get_mut(index)
            && !line.ends_with('\n')
        {
            line.push('\n');
        }
        lines.insert((index + 1).min(lines.len()), format!("{mark}\n"));
    }
    lines.concat()
}

fn is_decimal(c: char) -> bool {
    get_general_category(c) == GeneralCategory::DecimalNumber
}

/// The worker's `_SET_HEADING` (`^## Set (\d+)\b`, multiline): the set numbers of the file's
/// headings, at a line start (after `\n`). A number with digits other than ASCII, or past `i64`,
/// is skipped (ruling).
#[must_use]
pub fn set_numbers(text: &str) -> Vec<i64> {
    let mut numbers = Vec::new();
    let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1));
    for start in starts {
        let Some(rest) = text
            .get(start..)
            .and_then(|rest| rest.strip_prefix("## Set "))
        else {
            continue;
        };
        let length = rest.find(|c: char| !is_decimal(c)).unwrap_or(rest.len());
        if length == 0 {
            continue;
        }
        let (digits, after) = rest.split_at(length);
        if after.chars().next().is_some_and(is_word) {
            continue;
        }
        if digits.chars().all(|c| c.is_ascii_digit())
            && let Ok(number) = digits.parse()
        {
            numbers.push(number);
        }
    }
    numbers
}
