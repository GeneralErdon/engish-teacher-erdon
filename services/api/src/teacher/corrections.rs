//! Turns the model's correction JSON into validated `CorrectionItem`s.
//!
//! Models do not always follow the format: code fences, text around the JSON, unknown kinds or
//! "corrections" that change nothing. Parse leniently, validate strictly, and fail loudly
//! (`CorrectionParseError`) when nothing usable is left.
//!
//! Small models also invent mistakes: an item whose `original` quotes words the learner never
//! wrote. Such an answer is not trusted at all (not Python's: added 2026-12-18).

use vt_contracts::python::{PyValue, text_of};
use vt_contracts::validate::Literal as _;
use vt_contracts::ws::{CorrectionItem, CorrectionKind};

use crate::adapters::python_json;
use crate::pystr::{is_word, split_whitespace, strip};

/// The model's answer held no usable correction JSON.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CorrectionParseError(&'static str);

const NO_OBJECT: CorrectionParseError =
    CorrectionParseError("no JSON object in the model's answer");
const INVALID: CorrectionParseError =
    CorrectionParseError("the model's correction JSON is invalid");

/// Lower case, words only: capitalisation and punctuation are not mistakes here. Python's
/// `" ".join(re.sub(r"[^\w']+", " ", text.lower()).split())`.
#[must_use]
pub fn normalise(text: &str) -> String {
    let words: String = text
        .to_lowercase()
        .chars()
        .map(|c| if is_word(c) || c == '\'' { c } else { ' ' })
        .collect();
    split_whitespace(&words).join(" ")
}

/// From the first `{` to the last `}`.
fn json_object(raw: &str) -> Result<&str, CorrectionParseError> {
    match (raw.find('{'), raw.rfind('}')) {
        (Some(start), Some(end)) if end >= start => Ok(&raw[start..=end]),
        _ => Err(NO_OBJECT),
    }
}

/// A key of a parsed object.
fn field<'a>(entries: &'a [(Vec<u32>, PyValue)], key: &str) -> Option<&'a PyValue> {
    let key: Vec<u32> = key.chars().map(u32::from).collect();
    entries
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

/// A `str` field as pydantic reads it: a string only; a lone surrogate becomes U+FFFD.
fn text(
    entries: &[(Vec<u32>, PyValue)],
    key: &str,
    default: Option<&str>,
) -> Result<String, CorrectionParseError> {
    match field(entries, key) {
        Some(PyValue::Str(points)) => Ok(text_of(points)),
        Some(_) => Err(INVALID),
        None => default.map(str::to_owned).ok_or(INVALID),
    }
}

/// One `_RawItem`: `original` and `suggestion` required, `kind` `grammar` and `explanation` empty
/// by default.
struct RawItem {
    original: String,
    suggestion: String,
    kind: String,
    explanation: String,
}

fn raw_item(value: &PyValue) -> Result<RawItem, CorrectionParseError> {
    let PyValue::Dict(entries) = value else {
        return Err(INVALID);
    };
    Ok(RawItem {
        original: text(entries, "original", None)?,
        suggestion: text(entries, "suggestion", None)?,
        kind: text(entries, "kind", Some("grammar"))?,
        explanation: text(entries, "explanation", Some(""))?,
    })
}

/// [`normalise`], with the curly apostrophes `‘` and `’` read as `'`: phone keyboards type them,
/// models quote with `'`. For the grounding check only; [`normalise`] stays Python's.
fn grounding_words(text: &str) -> String {
    normalise(&text.replace(['\u{2018}', '\u{2019}'], "'"))
}

/// Whether `quote` is whole words of the message, ignoring case, punctuation and the kind of
/// apostrophe. `message` is the message's [`grounding_words`] with a space on each side.
fn is_grounded(quote: &str, message: &str) -> bool {
    let quote = grounding_words(quote);
    !quote.is_empty() && message.contains(&format!(" {quote} "))
}

/// `(corrected, items)` for `original`. No items means nothing to fix.
///
/// Items that change nothing are dropped. If any item left quotes words that are not in
/// `original` (whole words, ignoring case, punctuation and curly or straight apostrophes), the
/// whole answer is discarded: `original`, no items.
///
/// # Errors
/// [`CorrectionParseError`]: no JSON object, or one that is not a correction.
pub fn parse_correction(
    raw: &str,
    original: &str,
) -> Result<(String, Vec<CorrectionItem>), CorrectionParseError> {
    let parsed = python_json::parse(json_object(raw)?).map_err(|_| INVALID)?;
    let PyValue::Dict(entries) = &parsed else {
        return Err(INVALID);
    };
    let corrected = text(entries, "corrected", None)?;
    let raw_items = match field(entries, "items") {
        None => Vec::new(),
        Some(PyValue::List(items)) => items.iter().map(raw_item).collect::<Result<_, _>>()?,
        Some(_) => return Err(INVALID),
    };
    let items: Vec<CorrectionItem> = raw_items
        .into_iter()
        .filter(|item| normalise(&item.original) != normalise(&item.suggestion))
        .map(|item| CorrectionItem {
            original: strip(&item.original).to_owned(),
            suggestion: strip(&item.suggestion).to_owned(),
            kind: CorrectionKind::parse(&item.kind).unwrap_or(CorrectionKind::Grammar),
            explanation: strip(&item.explanation).to_owned(),
        })
        .collect();
    let message = format!(" {} ", grounding_words(original));
    if !items
        .iter()
        .all(|item| is_grounded(&item.original, &message))
    {
        tracing::warn!("Discarded a correction quoting words not in the message");
        return Ok((original.to_owned(), Vec::new()));
    }
    let corrected = strip(&corrected);
    if items.is_empty() || normalise(corrected) == normalise(original) {
        return Ok((original.to_owned(), Vec::new()));
    }
    Ok((corrected.to_owned(), items))
}
