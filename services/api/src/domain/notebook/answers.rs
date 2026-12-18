//! The models' JSON answers, as `answers.py` reads them: parsed leniently (code fences, prose
//! around the object), validated strictly. A failure names its first problem in one short line,
//! which the retry prompt quotes.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use vt_contracts::validate::{Issue, Loc};

use crate::adapters::python_json::{self, Failure};
use crate::pystr::split_whitespace;
use crate::pyyaml::Value;

/// `_FENCE`: Python's `\s` also matches `\x1c` to `\x1f`, Rust's does not.
static FENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)```[a-zA-Z]*[\s\x1C-\x1F]*\n?(.*?)```").expect("a valid fence pattern")
});

/// The longest message, in characters.
const MAX_MESSAGE: usize = 280;

/// `AnswerParseError`: the answer held no object of the expected shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerParseError(pub String);

impl fmt::Display for AnswerParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AnswerParseError {}

/// `_one_line`: white space runs as one space, cut at [`MAX_MESSAGE`] characters.
fn one_line(text: &str) -> String {
    let line = split_whitespace(text).join(" ");
    if line.chars().count() <= MAX_MESSAGE {
        return line;
    }
    let mut cut: String = line.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}

/// `_problem`: the first problem's place and message, and how many more there are.
fn problem(problems: &[Issue]) -> String {
    let Some(first) = problems.first() else {
        return "the answer: the answer is not valid".to_owned();
    };
    let parts: Vec<String> = first
        .loc
        .iter()
        .map(|part| match part {
            Loc::Key(key) => key.clone(),
            Loc::Index(index) => index.to_string(),
        })
        .collect();
    let joined = parts.join(".");
    let place = if joined.is_empty() {
        "the answer"
    } else {
        joined.as_str()
    };
    let more = if problems.len() > 1 {
        format!(" (and {} more problems)", problems.len() - 1)
    } else {
        String::new()
    };
    format!("{place}: {}{more}", first.msg)
}

/// `parse_json_answer(raw, model)`: the first code fence's text (or the whole answer), from its
/// first `{` to its last `}`, read as JSON and then by `model`.
///
/// # Errors
/// [`AnswerParseError`], with Python's message.
pub fn parse_json_answer<T>(
    raw: &str,
    model: impl Fn(&Value) -> Result<T, Vec<Issue>>,
) -> Result<T, AnswerParseError> {
    let text = FENCE
        .captures(raw)
        .and_then(|captures| captures.get(1))
        .map_or(raw, |found| found.as_str());
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return Err(AnswerParseError(
            "The answer has no JSON object.".to_owned(),
        ));
    };
    if end < start {
        return Err(AnswerParseError(
            "The answer has no JSON object.".to_owned(),
        ));
    }
    let data = match python_json::parse(&text[start..=end]) {
        Ok(data) => data,
        Err(Failure::At { msg, .. }) => {
            return Err(AnswerParseError(one_line(&format!(
                "The JSON is not valid: {msg}."
            ))));
        }
        Err(Failure::Other) => {
            return Err(AnswerParseError(
                "The JSON is too large or too deeply nested to read.".to_owned(),
            ));
        }
    };
    model(&Value::from(&data)).map_err(|problems| AnswerParseError(one_line(&problem(&problems))))
}
