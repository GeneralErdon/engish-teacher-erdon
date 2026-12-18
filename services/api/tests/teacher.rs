//! The tutor's prompts and the parsing of its corrections (`vt_api::teacher`), the cutting of its
//! replies into sentences (`vt_api::realtime::sentences`), and Python's character classes they rest
//! on (`vt_api::pystr`) are the Python api's (`services/api/src/vt_api/teacher/{prompts,
//! conversation,corrections}.py` and `realtime/sentences.py`).
//!
//! The first tests translate `tests/unit/test_teacher.py` and `tests/unit/test_sentences.py` and
//! keep their names, except `test_speakable`, which would shadow the function it tests. Pytest's
//! parametrized cases become loops, and Python's default arguments (`topic=None`, `memory=""`) are
//! spelled out.
//!
//! The rest compare with `tests/golden/teacher.json`, recorded from the Python api by
//! `tests/golden/record_teacher.py`:
//! - `is_alnum`, `is_word` and `is_space` against `str.isalnum()`, `re`'s `\w` and `str.isspace()`
//!   for every character, and `split_whitespace` and `strip` against `str.split()` and
//!   `str.strip()`. Python's Unicode is 16.0, as `unicode-general-category` 1.1.0's is.
//! - The prompt templates word for word, `Template.substitute`, and the full message lists of
//!   `reply_messages` and `correction_messages` for every level and explanation choice, with
//!   topics, memories, native languages and messages holding `$`, `$$` and `${x}`.
//! - `parse_correction` over code fences, chatter, nested braces, unknown kinds, missing and
//!   non-string fields, no-op items, broken JSON, `NaN` and Unicode; the error's text where Python
//!   raised `CorrectionParseError`; and `normalise` over the same strings.
//! - The splitter fed whole, and in chunks of 1, 2, 3 and 7 characters: which sentences each
//!   `feed` returns, then `flush`; and `speakable` over every sentence.
//! - Replies of about 4000 characters fed one character at a time, whose time grows at most
//!   [`LONG_REPLY_GROWTH`] times from their first eighth to the whole (Python takes about 3 s
//!   for the slowest; an absolute budget failed under coverage and on slow runners).
//!
//! Five rulings are pinned here, not Python's behaviour:
//! - Corrections are grounded in the learner's words (2026-12-18, for small local models that
//!   invent the mistakes they correct): `CORRECTIONS` has three more rules, right after "Keep the
//!   learner's meaning and style", and an answer with an item whose `original` is not, as whole
//!   words, in the message is discarded whole, as if there was nothing to fix (for that check
//!   only, ’ and ‘ count as '). The golden stays as Python recorded it; the tests change its
//!   expectation (`grounding_support`).
//! - Where `Template.substitute` raises (a name with no value, a `$` that starts no placeholder),
//!   `substitute` keeps the text as `Template.safe_substitute` does. The prompts hold neither.
//! - A JSON escape that leaves a lone surrogate (`"\ud800"`) gives U+FFFD in its place, as
//!   milestone 1's `vt_contracts::python::text_of` does: a Rust `String` cannot hold a surrogate.
//!   Python keeps it, then fails to send the correction (pydantic will not serialize it).
//! - Where Python lets another exception than `CorrectionParseError` out of `parse_correction`
//!   (`ValueError` for an integer of more than 4300 digits, `RecursionError` for nesting deeper
//!   than its stack), Rust returns an error, whose text is not pinned: in both, the learner gets
//!   no correction.
//! - Nesting deeper than milestone 1's 1000 levels but within Python's stack is left out: Python
//!   3.14 parses it (its limit is the stack left, not a count), milestone 1's reader does not.

mod grounding_support;
mod scaling_support;

use std::collections::HashMap;

use grounding_support::{GROUNDING_RULES, KEEP_THE_MEANING, grounded, with_grounding_rules};
use serde::Deserialize;
use serde_json::{Value, json};
use vt_api::domain::llm::{ChatMessage, Role};
use vt_api::pystr::{is_alnum, is_space, is_word, split_whitespace, strip};
use vt_api::realtime::sentences::{SentenceSplitter, speakable};
use vt_api::teacher::conversation::{
    ADVANCED_LEVELS, correction_messages, explanation_language, reply_messages,
};
use vt_api::teacher::corrections::{CorrectionParseError, normalise, parse_correction};
use vt_api::teacher::prompts::{CONVERSATION, CORRECTIONS, NATURALNESS, TOPIC, substitute};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::ws::{CorrectionItem, CorrectionKind};

const GOLDEN: &str = include_str!("golden/teacher.json");

const B1_NATIVE: LearnerProfile = LearnerProfile {
    level: CefrLevel::B1,
    explanations: ExplanationLanguage::Native,
};
const C1_ENGLISH: LearnerProfile = LearnerProfile {
    level: CefrLevel::C1,
    explanations: ExplanationLanguage::English,
};
const ORIGINAL: &str = "yesterday I have went to the beach";
/// No sentence.
const NOTHING: [&str; 0] = [];

const LEVELS: [CefrLevel; 6] = [
    CefrLevel::A1,
    CefrLevel::A2,
    CefrLevel::B1,
    CefrLevel::B2,
    CefrLevel::C1,
    CefrLevel::C2,
];

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    /// Python's `unicodedata.unidata_version`.
    unicode_version: String,
    pystr: PyStr,
    constants: Constants,
    substitute: Vec<SubstituteCase>,
    substitute_refused: Vec<RefusedCase>,
    explanation_language: Vec<LanguageCase>,
    /// The histories `reply_messages` is given, by name.
    histories: HashMap<String, Vec<WireMessage>>,
    reply_messages: Vec<ReplyCase>,
    correction_messages: Vec<CorrectionMessagesCase>,
    parse_correction: Vec<ParseCase>,
    lone_surrogates: Vec<LoneSurrogateCase>,
    nesting: Generated,
    long_integers: Generated,
    normalise: Vec<NormaliseCase>,
    splitter: Vec<SplitterCase>,
    speakable: Vec<SpeakableCase>,
    long_replies: Vec<LongReply>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PyStr {
    /// Inclusive, in order: where `str.isalnum()` is true.
    alnum_ranges: Vec<(u32, u32)>,
    /// In order: where `str.isspace()` is true.
    space: Vec<u32>,
    split_strip: Vec<SplitStripCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitStripCase {
    text: String,
    split: Vec<String>,
    strip: String,
}

/// By their Python names.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "SCREAMING_SNAKE_CASE")]
struct Constants {
    conversation: String,
    topic: String,
    corrections: String,
    naturalness: String,
    advanced_levels: Vec<CefrLevel>,
    /// The splitter's `_ABBREVIATIONS`, sorted.
    abbreviations: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubstituteCase {
    template: String,
    values: Vec<(String, String)>,
    result: String,
}

/// A template `Template.substitute` refuses: `safe` is what `Template.safe_substitute` returns.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusedCase {
    template: String,
    values: Vec<(String, String)>,
    /// `KeyError` or `ValueError`.
    python_raises: String,
    safe: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LanguageCase {
    profile: LearnerProfile,
    native: String,
    language: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WireRole {
    System,
    User,
    Assistant,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireMessage {
    role: WireRole,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyCase {
    profile: LearnerProfile,
    topic: Option<String>,
    memory: String,
    /// A key of [`Golden::histories`].
    history: String,
    messages: Vec<WireMessage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CorrectionMessagesCase {
    profile: LearnerProfile,
    native: String,
    text: String,
    messages: Vec<WireMessage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    corrected: String,
    items: Vec<CorrectionItem>,
}

/// Either `result`, or `error`: the text of the `CorrectionParseError` Python raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseCase {
    raw: String,
    original: String,
    result: Option<Outcome>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoneSurrogateCase {
    raw: String,
    original: String,
    /// Python's, with U+FFFD for each lone surrogate.
    result: Outcome,
}

/// Answers built as `prefix + generated + suffix`, for `original`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generated {
    prefix: String,
    suffix: String,
    original: String,
    cases: Vec<GeneratedCase>,
}

/// Either `result`, or `python_raises`: the class of the exception Python let out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GeneratedCase {
    size: usize,
    result: Option<Outcome>,
    python_raises: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormaliseCase {
    text: String,
    normalised: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitterCase {
    text: String,
    chunkings: Vec<Chunking>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunking {
    /// Characters per `feed`; `None` feeds the text whole.
    chunk: Option<usize>,
    /// How many times `feed` was called.
    feeds: usize,
    /// `(index of the feed that returned it, sentence)`, in order.
    emitted: Vec<(usize, String)>,
    flush: Vec<String>,
}

/// About 4000 characters, fed one at a time.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LongReply {
    name: String,
    text: String,
    chunkings: Vec<Chunking>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpeakableCase {
    sentence: String,
    spoken: Option<String>,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("tests/golden/teacher.json matches its recorder")
}

// ---------------------------------------------------------------- helpers

fn message(role: Role, content: &str) -> ChatMessage {
    ChatMessage {
        role,
        content: content.to_owned(),
    }
}

fn messages_of(wire: &[WireMessage]) -> Vec<ChatMessage> {
    wire.iter()
        .map(|message| ChatMessage {
            role: match message.role {
                WireRole::System => Role::System,
                WireRole::User => Role::User,
                WireRole::Assistant => Role::Assistant,
            },
            content: message.content.clone(),
        })
        .collect()
}

/// The system prompt `reply_messages` starts with, for a B1 learner.
fn reply_prompt(history: &[ChatMessage], topic: Option<&str>, memory: &str) -> String {
    let messages = reply_messages(history, &B1_NATIVE, topic, memory);
    assert_eq!(messages[0].role, Role::System);
    messages[0].content.clone()
}

/// Python's `_item`: a correction item, with some fields replaced.
fn item(overrides: &[(&str, &str)]) -> Value {
    let mut item = json!({
        "original": "have went",
        "suggestion": "went",
        "kind": "grammar",
        "explanation": "Pasado simple.",
    });
    for &(field, value) in overrides {
        item[field] = Value::from(value);
    }
    item
}

/// Python's `_answer`: the model's correction JSON.
fn answer(corrected: &str, items: &[Value]) -> String {
    json!({"corrected": corrected, "items": items}).to_string()
}

/// `parse_correction`'s result, its error as its text.
fn parsed(raw: &str, original: &str) -> Result<(String, Vec<CorrectionItem>), String> {
    parse_correction(raw, original).map_err(|error| error.to_string())
}

/// Python's `_split`: every sentence `chunks` give, then what `flush` gives.
fn split(chunks: &[&str]) -> Vec<String> {
    let mut splitter = SentenceSplitter::new();
    let mut sentences: Vec<String> = chunks
        .iter()
        .flat_map(|chunk| splitter.feed(chunk))
        .collect();
    sentences.extend(splitter.flush());
    sentences
}

/// `text` cut into pieces of `chunk` characters, as the recorder cut it; whole for `None`.
fn chunks_of(text: &str, chunk: Option<usize>) -> Vec<String> {
    let Some(size) = chunk else {
        return vec![text.to_owned()];
    };
    let characters: Vec<char> = text.chars().collect();
    characters
        .chunks(size)
        .map(|piece| piece.iter().collect())
        .collect()
}

/// The values as `substitute` takes them.
fn pairs(values: &[(String, String)]) -> Vec<(&str, &str)> {
    values
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

/// `text` fed as `chunking` says: `(feed index, sentence)` for each sentence `feed` returned,
/// then what `flush` returned.
fn replay(text: &str, chunking: &Chunking) -> (Vec<(usize, String)>, Vec<String>) {
    let pieces = chunks_of(text, chunking.chunk);
    assert_eq!(pieces.len(), chunking.feeds, "{text:?}");
    let mut splitter = SentenceSplitter::new();
    let mut emitted = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        emitted.extend(
            splitter
                .feed(piece)
                .into_iter()
                .map(|sentence| (index, sentence)),
        );
    }
    (emitted, splitter.flush())
}

/// What the recorder put between a generated answer's prefix and suffix, for a size.
type Part = fn(usize) -> String;

/// The recorder's nesting: `size` lists, each in the one before.
fn nested(size: usize) -> String {
    format!("{}{}", "[".repeat(size), "]".repeat(size))
}

/// The recorder's long integer: `size` nines.
fn nines(size: usize) -> String {
    "9".repeat(size)
}

/// Every character, in order.
fn characters() -> impl Iterator<Item = char> {
    (0..=0x0010_FFFF_u32).filter_map(char::from_u32)
}

// ---------------------------------------------------------------- test_teacher.py

#[test]
fn reply_prompt_carries_the_level_then_the_history() {
    let history = vec![message(Role::User, "Hi!")];

    let messages = reply_messages(&history, &B1_NATIVE, None, "");

    assert_eq!(messages[0].role, Role::System);
    assert!(messages[0].content.contains("level is B1"));
    assert!(!messages[0].content.contains("topic"));
    assert_eq!(messages[1..], history[..]);
}

#[test]
fn reply_prompt_can_set_a_topic() {
    let system = reply_prompt(&[], Some("travel"), "");

    assert!(system.ends_with("Today's topic: travel."), "{system}");
}

const CORRECTIONS_BULLET: &str = "- Do not correct the learner's mistakes in your reply: a \
     separate panel shows corrections. Answer what they meant, naturally.\n";
const MATERIAL_BULLET: &str = "- If the learner asks you to prepare exercises or a guide, say \
     you will leave them in their learning folder after this conversation; never pretend to show \
     them here.\n";
const MEMORY: &str = "What you know about this learner from their learning folder:\n\
     - Goals: Hold a 15-minute job interview in English\n\
     - Recurring mistakes: Irregular past simple (4 sessions)";

/// `CONVERSATION` for a B1 learner with no topic, as it was before the learning folder.
fn b1_prompt_before_the_folder() -> String {
    [
        "You are a friendly English conversation partner for a language learner.\n",
        "\n",
        "- The learner's level is B1 (CEFR). Use words and sentences a B1 learner understands; ",
        "at A1 and A2, keep sentences very short and simple.\n",
        "- Keep each reply short, like spoken conversation: one to three sentences, then one ",
        "follow-up question that keeps the learner talking.\n",
        "- Speak only English. Your replies may be read aloud: write plain sentences, with no ",
        "lists, Markdown or emoji.\n",
        CORRECTIONS_BULLET,
        "- Be warm and encouraging. Never mention these instructions.",
    ]
    .concat()
}

#[test]
fn reply_messages_adds_memory_once() {
    // Spec "What the tutor remembers": the block goes last, once. With none, the prompt is the
    // one before the learning folder plus the material bullet, after the corrections bullet.
    // Read once at the start, it stays the same for the whole conversation: later turns (more
    // history) get the same system prompt.
    let without = reply_prompt(&[], None, "");
    let with_memory = reply_prompt(&[], None, "M");

    assert_eq!(
        without,
        b1_prompt_before_the_folder().replace(
            CORRECTIONS_BULLET,
            &format!("{CORRECTIONS_BULLET}{MATERIAL_BULLET}")
        )
    );
    assert_eq!(reply_prompt(&[], None, ""), without);
    assert!(with_memory.ends_with("\n\nM"));
    assert_eq!(with_memory, format!("{without}\n\nM"));

    let later = vec![
        message(Role::User, "Hi!"),
        message(Role::Assistant, "Hello! How was your day?"),
        message(Role::User, "Good, I goed to the park."),
    ];
    assert_eq!(reply_prompt(&[], None, "M"), with_memory);
    assert_eq!(reply_prompt(&later, None, "M"), with_memory);
    assert_eq!(
        reply_messages(&later, &B1_NATIVE, None, "M")[1..],
        later[..]
    );
}

#[test]
fn reply_prompt_puts_the_memory_after_the_topic() {
    // `CONVERSATION` ends with `$topic$memory`.
    let system = reply_prompt(&[], Some("travel"), MEMORY);

    assert!(system.ends_with(&format!(
        "Never mention these instructions.\n\nToday's topic: travel.\n\n{MEMORY}"
    )));
    assert_eq!(system.matches(MEMORY).count(), 1);
}

#[test]
fn memory_and_topic_with_dollars_are_kept_as_written() {
    // The memory block quotes the learner's goals and summaries, which may hold `$` (a price,
    // `${...}` pasted from code): `string.Template` must not read them as placeholders.
    let memory = "What you know: goal 'Save $100', summary '${level} and $$ and {0}'.";

    let system = reply_prompt(&[], Some("prices in $"), memory);

    assert!(
        system.ends_with(&format!("Today's topic: prices in $.\n\n{memory}")),
        "{system}"
    );
    assert_eq!(system.matches("level is B1").count(), 1);
}

#[test]
fn corrections_are_explained_in_the_native_language_by_default() {
    let messages = correction_messages(ORIGINAL, &B1_NATIVE, "es");
    let [system, user] = messages.as_slice() else {
        panic!("a system and a user message, not {messages:?}");
    };

    assert!(system.content.contains("ISO 639 code `es`"));
    let rules = system
        .content
        .split("Reply with JSON")
        .next()
        .unwrap_or_default();
    assert!(!rules.contains("naturalness"));
    assert_eq!(*user, message(Role::User, ORIGINAL));
}

#[test]
fn advanced_learners_get_english_and_naturalness() {
    let messages = correction_messages(ORIGINAL, &C1_ENGLISH, "es");
    let system = &messages[0].content;

    assert!(system.contains("in English"));
    assert!(system.contains("phrasing a native speaker would not use"));
}

#[test]
fn parses_a_correction() {
    let raw = answer("Yesterday I went to the beach", &[item(&[])]);

    let (corrected, items) = parse_correction(&raw, ORIGINAL).expect("a correction");

    assert_eq!(corrected, "Yesterday I went to the beach");
    assert_eq!(
        items,
        vec![CorrectionItem {
            original: "have went".to_owned(),
            suggestion: "went".to_owned(),
            kind: CorrectionKind::Grammar,
            explanation: "Pasado simple.".to_owned(),
        }]
    );
}

#[test]
fn tolerates_fences_and_chatter_around_the_json() {
    let raw = format!(
        "Sure! Here you go:\n```json\n{}\n```",
        answer("Yesterday I went", &[item(&[])])
    );

    let (corrected, items) = parse_correction(&raw, ORIGINAL).expect("a correction");

    assert_eq!(corrected, "Yesterday I went");
    assert_eq!(items.len(), 1);
}

#[test]
fn unknown_kinds_become_grammar_and_no_op_items_are_dropped() {
    let raw = answer(
        "Yesterday I went to the beach",
        &[
            item(&[("kind", "tense")]),
            item(&[("original", "Beach."), ("suggestion", "beach")]),
        ],
    );

    let (_, items) = parse_correction(&raw, ORIGINAL).expect("a correction");

    let kinds: Vec<CorrectionKind> = items.iter().map(|correction| correction.kind).collect();
    assert_eq!(kinds, [CorrectionKind::Grammar]);
}

#[test]
fn nothing_to_fix_keeps_the_original() {
    let answers = [
        answer("Yesterday, I have went to the beach.", &[]), // only punctuation changed
        answer("Yesterday I went to the beach", &[]),        // changed but no items
        answer(ORIGINAL, &[item(&[])]),                      // items but nothing changed
    ];

    for raw in answers {
        assert_eq!(
            parse_correction(&raw, ORIGINAL).expect("a correction"),
            (ORIGINAL.to_owned(), Vec::new()),
            "{raw}"
        );
    }
}

#[test]
fn unusable_answers_raise() {
    for raw in [
        "no json here",
        "{not: json}",
        r#"{"items": []}"#,
        "} backwards {",
    ] {
        let _: CorrectionParseError = parse_correction(raw, ORIGINAL).expect_err(raw);
    }
}

#[test]
fn normalise_ignores_case_and_punctuation() {
    assert_eq!(normalise("  I'm FINE, thanks!! "), "i'm fine thanks");
}

// ---------------------------------------------------------------- grounding (not Python's)

#[test]
fn a_correction_quoting_words_the_learner_never_wrote_is_discarded() {
    // Gemma 3 "corrected" a correct message and quoted a mistake that is not in it.
    let said = "yes I would like you to help me in english, how can you help me?";
    let raw = answer(
        "Yes, I would like to help you in English, how can you help me?",
        &[json!({
            "original": "yes I would like you in english",
            "suggestion": "Yes, I would like to help you in English",
            "kind": "grammar",
            "explanation": "The word 'in' is unnecessary here to connect the helping.",
        })],
    );

    assert_eq!(parsed(&raw, said), Ok((said.to_owned(), Vec::new())));
}

#[test]
fn one_invented_quote_discards_the_whole_answer() {
    let raw = answer(
        "Yesterday I went to the park",
        &[
            item(&[]),
            item(&[
                ("original", "to the park"),
                ("suggestion", "to the beach"),
                ("kind", "vocabulary"),
            ]),
        ],
    );

    assert_eq!(
        parsed(&raw, ORIGINAL),
        Ok((ORIGINAL.to_owned(), Vec::new()))
    );
}

#[test]
fn a_quote_differing_only_in_case_and_punctuation_is_grounded() {
    let raw = answer(
        "I went to the store.",
        &[item(&[("original", " Goed, "), ("suggestion", "went")])],
    );

    assert_eq!(
        parsed(&raw, "I goed to the store."),
        Ok((
            "I went to the store.".to_owned(),
            vec![CorrectionItem {
                original: "Goed,".to_owned(),
                suggestion: "went".to_owned(),
                kind: CorrectionKind::Grammar,
                explanation: "Pasado simple.".to_owned(),
            }]
        ))
    );
}

#[test]
fn a_quote_must_match_whole_words() {
    // "go" is inside "goed", but the learner never wrote the word "go".
    let raw = answer(
        "I went home",
        &[item(&[("original", "go"), ("suggestion", "went")])],
    );

    assert_eq!(
        parsed(&raw, "I goed home"),
        Ok(("I goed home".to_owned(), Vec::new()))
    );
}

#[test]
fn a_quote_of_no_words_is_discarded() {
    let raw = answer(
        "Yesterday I went to the beach",
        &[
            item(&[]),
            item(&[("original", "..."), ("suggestion", "the")]),
        ],
    );

    assert_eq!(
        parsed(&raw, ORIGINAL),
        Ok((ORIGINAL.to_owned(), Vec::new()))
    );
}

#[test]
fn a_quote_of_several_words_may_differ_in_punctuation_between_them() {
    let raw = answer(
        "Yesterday I went to the beach",
        &[item(&[("original", "goed, to"), ("suggestion", "went to")])],
    );

    let (corrected, items) =
        parse_correction(&raw, "Yesterday I goed to the beach").expect("a correction");

    assert_eq!(corrected, "Yesterday I went to the beach");
    let quoted: Vec<&str> = items.iter().map(|item| item.original.as_str()).collect();
    assert_eq!(quoted, ["goed, to"]);
}

#[test]
fn an_apostrophe_keeps_a_word_whole() {
    let said = "I don't likes the sea";
    let fixed = answer(
        "I don't like the sea",
        &[item(&[
            ("original", "don't likes"),
            ("suggestion", "don't like"),
        ])],
    );
    // "don" is not a word the learner wrote: "don't" is.
    let half = answer(
        "I do not like the sea",
        &[item(&[("original", "don"), ("suggestion", "do not")])],
    );

    let (_, items) = parse_correction(&fixed, said).expect("a correction");
    assert_eq!(items.len(), 1);
    assert_eq!(parsed(&half, said), Ok((said.to_owned(), Vec::new())));
}

/// The items `parse_correction` keeps of a model quoting `quote` (to be `don't like`) in `said`.
fn kept_quotes(said: &str, quote: &str) -> Vec<String> {
    let raw = answer(
        "I don't like it",
        &[item(&[("original", quote), ("suggestion", "don't like")])],
    );
    let (_, items) = parse_correction(&raw, said).expect("a correction");
    items.into_iter().map(|item| item.original).collect()
}

#[test]
fn a_learner_s_curly_apostrophe_grounds_a_straight_quote() {
    // Phone keyboards type ’ by default; models usually quote with '.
    assert_eq!(
        kept_quotes("I don\u{2019}t likes it", "don't likes"),
        ["don't likes"]
    );
}

#[test]
fn a_curly_apostrophe_in_the_quote_grounds_it_in_a_straight_message() {
    assert_eq!(
        kept_quotes("I don't likes it", "don\u{2019}t likes"),
        ["don\u{2019}t likes"]
    );
}

#[test]
fn a_left_single_quote_counts_as_an_apostrophe_too() {
    assert_eq!(
        kept_quotes("I don\u{2018}t likes it", "don't likes"),
        ["don't likes"]
    );
}

#[test]
fn no_op_items_are_dropped_before_the_grounding_check() {
    // "The sea." is not in the message, but it changes nothing: dropped, not ungrounded.
    let raw = answer(
        "Yesterday I went to the beach",
        &[
            item(&[("original", "The sea."), ("suggestion", "the sea")]),
            item(&[]),
        ],
    );

    let (corrected, items) = parse_correction(&raw, ORIGINAL).expect("a correction");

    assert_eq!(corrected, "Yesterday I went to the beach");
    let quoted: Vec<&str> = items.iter().map(|item| item.original.as_str()).collect();
    assert_eq!(quoted, ["have went"]);
}

#[test]
fn the_correction_prompt_grounds_items_in_the_message() {
    // Right after keeping the meaning, before the explanations' language.
    let rules = format!(
        "{KEEP_THE_MEANING}{GROUNDING_RULES}- Write each explanation in $language, in one short \
         sentence a $level learner understands.\n"
    );

    assert!(
        CORRECTIONS.contains(&rules),
        "{rules:?} in the prompt:\n{CORRECTIONS}"
    );
}

// ---------------------------------------------------------------- test_sentences.py

#[test]
fn sentences_come_out_as_soon_as_they_end() {
    let mut splitter = SentenceSplitter::new();

    assert_eq!(splitter.feed("Nice"), NOTHING);
    assert_eq!(splitter.feed("! What did"), ["Nice!"]);
    assert_eq!(splitter.feed(" you do?"), NOTHING); // could still be "?!" or a closing quote
    assert_eq!(splitter.feed(" Tell me."), ["What did you do?"]);
    assert_eq!(splitter.flush(), ["Tell me."]);
    assert_eq!(splitter.flush(), NOTHING);
}

#[test]
fn where_sentences_end() {
    let cases: [(&[&str], &[&str]); 9] = [
        (&["Really?! Wow. "], &["Really?!", "Wow."]),
        (
            &["He said \"hi.\" Then ", "he left."],
            &["He said \"hi.\"", "Then he left."],
        ),
        (
            &["It costs 3.", "5 euros. OK"],
            &["It costs 3.5 euros.", "OK"],
        ),
        (
            &["Ask Mr. Brown, e.g. ", "today. Yes"],
            &["Ask Mr. Brown, e.g. today.", "Yes"],
        ),
        (&["Well...", " maybe"], &["Well...", "maybe"]),
        (
            &["First line\n\nSecond line"],
            &["First line", "Second line"],
        ),
        (&["\nHello. "], &["Hello."]),
        (&["**Great!** Now ", "you."], &["**Great!**", "Now you."]),
        (&["   "], &[]),
    ];

    for (chunks, sentences) in cases {
        assert_eq!(split(chunks), sentences, "{chunks:?}");
    }
}

#[test]
fn speakable_drops_markdown_and_symbols() {
    // Python's `test_speakable`.
    let cases = [
        ("**Great** job!", Some("Great job!")),
        ("# Tips:  `be`  and _do_", Some("Tips: be and do")),
        ("Well done \u{1F44F} Ana!", Some("Well done Ana!")),
        ("...", None),
        ("\u{1F642}", None),
    ];

    for (sentence, spoken) in cases {
        assert_eq!(
            speakable(sentence),
            spoken.map(str::to_owned),
            "{sentence:?}"
        );
    }
}

// ---------------------------------------------------------------- pystr

#[test]
fn is_alnum_is_python_s_isalnum_for_every_character() {
    let golden = golden();
    assert_eq!(
        golden.unicode_version, "16.0.0",
        "Python's Unicode changed: check unicode-general-category's"
    );
    let ranges = golden.pystr.alnum_ranges;

    for character in characters() {
        let point = u32::from(character);
        let at = ranges.partition_point(|&(_, last)| last < point);
        let expected = ranges.get(at).is_some_and(|&(first, _)| first <= point);

        assert_eq!(is_alnum(character), expected, "U+{point:04X}");
    }
}

#[test]
fn is_word_is_alnum_or_the_underscore_for_every_character() {
    // Python's `\w`: no combining marks, no connector punctuation but `_`.
    for character in characters() {
        assert_eq!(
            is_word(character),
            is_alnum(character) || character == '_',
            "U+{:04X}",
            u32::from(character)
        );
    }
    assert!(is_word('_'));
    assert!(!is_word('\u{203F}'));
    assert!(!is_word('\u{301}'));
}

#[test]
fn is_space_is_python_s_isspace_for_every_character() {
    // White_Space and U+001C-U+001F, which Python counts and Rust's `char::is_whitespace` does
    // not.
    let space = golden().pystr.space;

    for character in characters() {
        let point = u32::from(character);

        assert_eq!(
            is_space(character),
            space.binary_search(&point).is_ok(),
            "U+{point:04X}"
        );
    }
    assert!(('\u{1C}'..='\u{1F}').all(is_space));
}

#[test]
fn split_whitespace_and_strip_follow_python() {
    let cases = golden().pystr.split_strip;
    assert!(!cases.is_empty());

    for case in cases {
        let mut words: Vec<&str> = Vec::new();
        words.extend(split_whitespace(&case.text));

        assert_eq!(words, case.split, "split {:?}", case.text);
        assert_eq!(strip(&case.text), case.strip, "strip {:?}", case.text);
    }
}

// ---------------------------------------------------------------- prompts and conversation

#[test]
fn prompts_are_python_s_word_for_word() {
    let constants = golden().constants;

    assert_eq!(CONVERSATION, constants.conversation);
    assert_eq!(TOPIC, constants.topic);
    assert_eq!(CORRECTIONS, with_grounding_rules(&constants.corrections));
    assert_eq!(NATURALNESS, constants.naturalness);
}

#[test]
fn advanced_levels_are_b2_and_up() {
    let advanced = golden().constants.advanced_levels;

    assert_eq!(ADVANCED_LEVELS.len(), advanced.len());
    for level in LEVELS {
        assert_eq!(
            ADVANCED_LEVELS.contains(&level),
            advanced.contains(&level),
            "{level}"
        );
    }
}

#[test]
fn substitute_follows_string_template() {
    let cases = golden().substitute;
    assert!(!cases.is_empty());

    for case in cases {
        let values = pairs(&case.values);

        assert_eq!(
            substitute(&case.template, &values),
            case.result,
            "{:?} with {:?}",
            case.template,
            case.values
        );
    }
}

#[test]
fn substitute_leaves_what_python_refuses_as_written() {
    // The ruling: where `Template.substitute` raises (a name with no value, a `$` that starts no
    // placeholder), Rust has no error to return and keeps the text as `Template.safe_substitute`
    // does. The prompts hold neither.
    let cases = golden().substitute_refused;
    assert!(!cases.is_empty());

    for case in cases {
        let values = pairs(&case.values);

        assert_eq!(
            substitute(&case.template, &values),
            case.safe,
            "{:?} with {:?}, where Python raised {}",
            case.template,
            case.values,
            case.python_raises
        );
    }
}

#[test]
fn substitute_keeps_a_dollar_inside_a_value() {
    // One pass, as `Template.substitute`: a value is never read for placeholders, nor for a
    // replacement string's `$0` or `${name}`.
    let value = "$y ${x} $$ $0 \\1";

    assert_eq!(
        substitute("${x} and $x, $$x", &[("x", value)]),
        format!("{value} and {value}, $x")
    );
}

#[test]
fn explanation_language_follows_python() {
    let cases = golden().explanation_language;
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(
            explanation_language(&case.profile, &case.native),
            case.language,
            "{:?} with {:?}",
            case.profile,
            case.native
        );
    }
}

#[test]
fn reply_messages_follow_python() {
    let golden = golden();
    assert!(!golden.reply_messages.is_empty());

    for case in &golden.reply_messages {
        let history = messages_of(&golden.histories[&case.history]);

        let messages = reply_messages(&history, &case.profile, case.topic.as_deref(), &case.memory);

        assert_eq!(
            messages,
            messages_of(&case.messages),
            "{:?}, topic {:?}, memory {:?}, {} history",
            case.profile,
            case.topic,
            case.memory,
            case.history
        );
    }
}

#[test]
fn an_empty_topic_means_no_topic() {
    let without = reply_prompt(&[], None, "");

    assert_eq!(reply_prompt(&[], Some(""), ""), without);
    assert_eq!(reply_prompt(&[], Some(""), "M"), format!("{without}\n\nM"));
    // White space is a topic: Python tests the string's truth, not its content.
    assert!(reply_prompt(&[], Some(" "), "").ends_with("Today's topic:  ."));
}

#[test]
fn correction_messages_follow_python() {
    let cases = golden().correction_messages;
    assert!(!cases.is_empty());

    for case in cases {
        let messages = correction_messages(&case.text, &case.profile, &case.native);
        // Python's system prompt, with the grounding rules (2026-12-18).
        let expected: Vec<ChatMessage> = messages_of(&case.messages)
            .into_iter()
            .map(|message| match message.role {
                Role::System => ChatMessage {
                    content: with_grounding_rules(&message.content),
                    ..message
                },
                _ => message,
            })
            .collect();

        assert_eq!(
            messages, expected,
            "{:?}, native {:?}, text {:?}",
            case.profile, case.native, case.text
        );
    }
}

// ---------------------------------------------------------------- corrections

#[test]
fn parse_correction_follows_python() {
    let cases = golden().parse_correction;
    assert!(!cases.is_empty());

    for case in cases {
        let expected = match (case.result, case.error) {
            // The grounding ruling (2026-12-18): Python kept items quoting words the learner
            // never wrote; one of them now discards the whole answer.
            (Some(outcome), None)
                if !outcome
                    .items
                    .iter()
                    .all(|item| grounded(&item.original, &case.original)) =>
            {
                Ok((case.original.clone(), Vec::new()))
            }
            (Some(outcome), None) => Ok((outcome.corrected, outcome.items)),
            (None, Some(error)) => Err(error),
            _ => panic!("{:?}: a result or an error", case.raw),
        };

        assert_eq!(
            parsed(&case.raw, &case.original),
            expected,
            "{:?} for {:?}",
            case.raw,
            case.original
        );
    }
}

#[test]
fn lone_surrogates_become_replacement_characters() {
    // The ruling: U+FFFD where Python keeps the surrogate. Like a surrogate, U+FFFD is not a word
    // character, so an item is a no-op exactly where it was in Python.
    let cases = golden().lone_surrogates;
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(
            parsed(&case.raw, &case.original),
            Ok((case.result.corrected, case.result.items)),
            "{:?} for {:?}",
            case.raw,
            case.original
        );
    }
}

#[test]
fn deep_nesting_and_long_integers_fail_where_python_raises() {
    let golden = golden();
    let sections: [(Generated, &str, Part); 2] = [
        (golden.nesting, "nesting", nested),
        (golden.long_integers, "long integers", nines),
    ];

    for (generated, section, part) in sections {
        assert!(!generated.cases.is_empty());
        for case in generated.cases {
            let raw = format!(
                "{}{}{}",
                generated.prefix,
                part(case.size),
                generated.suffix
            );

            let actual = parsed(&raw, &generated.original);

            match (case.result, case.python_raises) {
                (Some(outcome), None) => assert_eq!(
                    actual,
                    Ok((outcome.corrected, outcome.items)),
                    "{section} of {}",
                    case.size
                ),
                (None, Some(raised)) => assert!(
                    actual.is_err(),
                    "{section} of {}: Python raised {raised}, not {actual:?}",
                    case.size
                ),
                _ => panic!("{section} of {}: a result or an exception", case.size),
            }
        }
    }
}

#[test]
fn normalise_follows_python() {
    let cases = golden().normalise;
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(normalise(&case.text), case.normalised, "{:?}", case.text);
    }
}

#[test]
fn normalise_uses_python_s_word_characters() {
    // `[^\w']+` with Python's `\w`: letters and numbers of every script, and `_`.
    assert_eq!(normalise("cafe\u{301}"), "cafe"); // a combining mark (Mn) is not one
    assert_eq!(normalise("caf\u{E9}"), "caf\u{E9}");
    assert_eq!(normalise("\u{915}\u{903}"), "\u{915}"); // nor a spacing mark (Mc)
    assert_eq!(normalise("a\u{203F}b"), "a b"); // nor connector punctuation but `_`
    assert_eq!(normalise("a_b"), "a_b");
    assert_eq!(normalise("x\u{B2}"), "x\u{B2}"); // `No` is
    assert_eq!(normalise("\u{661}\u{662}"), "\u{661}\u{662}");
    assert_eq!(normalise("a\u{1C}b\u{85}c"), "a b c");
    assert_eq!(normalise("\u{130}stanbul"), "i stanbul"); // lower() adds U+0307, a mark
}

#[test]
fn normalise_lowercases_with_python_s_final_sigma() {
    // `str.lower()`: a capital sigma is final after a cased letter and before none, looking past
    // case-ignorable characters such as `'`, `.` and marks.
    assert_eq!(normalise("\u{391}\u{3A3}'"), "\u{3B1}\u{3C2}'");
    assert_eq!(
        normalise("\u{391}\u{3A3}'\u{392}"),
        "\u{3B1}\u{3C3}'\u{3B2}"
    );
    assert_eq!(normalise("\u{391}.\u{3A3}"), "\u{3B1} \u{3C2}");
    assert_eq!(normalise("\u{391}\u{3A3}\u{301}"), "\u{3B1}\u{3C2}");
    assert_eq!(normalise("1\u{3A3}"), "1\u{3C3}");
    assert_eq!(normalise("\u{3A3}\u{3A3}"), "\u{3C3}\u{3C2}");
}

// ---------------------------------------------------------------- the splitter

#[test]
fn the_splitter_follows_python_whatever_the_chunks() {
    let cases = golden().splitter;
    assert!(!cases.is_empty());

    for case in cases {
        for chunking in case.chunkings {
            let (emitted, flushed) = replay(&case.text, &chunking);

            assert_eq!(
                emitted, chunking.emitted,
                "{:?} in chunks of {:?}",
                case.text, chunking.chunk
            );
            assert_eq!(
                flushed, chunking.flush,
                "{:?} in chunks of {:?}, flushed",
                case.text, chunking.chunk
            );
        }
    }
}

#[test]
fn abbreviations_do_not_end_a_sentence() {
    let abbreviations = golden().constants.abbreviations;
    assert_eq!(abbreviations.len(), 8);

    for abbreviation in abbreviations {
        for spelled in [abbreviation.to_uppercase(), abbreviation] {
            assert_eq!(
                split(&[format!("Ask {spelled} Brown. Then go").as_str()]),
                [format!("Ask {spelled} Brown."), "Then go".to_owned()],
                "{spelled}"
            );
        }
    }
    // Not one of them.
    assert_eq!(
        split(&["The U.S. team won. Yes"]),
        ["The U.S.", "team won.", "Yes"]
    );
}

#[test]
fn abbreviations_are_whole_words_lowercased() {
    // The last word as `str.split()` cuts it, lowercased as `str.lower()` does.
    assert_eq!(
        split(&["Ask DR.\u{1C}Brown. Then go"]),
        ["Ask DR.\u{1C}Brown.", "Then go"]
    );
    // `\u{130}` lowercases to `i` and U+0307: not `i.e.`.
    assert_eq!(
        split(&["Ask \u{130}.E. Brown. Then go"]),
        ["Ask \u{130}.E.", "Brown.", "Then go"]
    );
    assert_eq!(
        split(&["(Mr.) Brown left. Yes"]),
        ["(Mr.)", "Brown left.", "Yes"]
    );
    assert_eq!(
        split(&["Ask Mr.. Brown. Then go"]),
        ["Ask Mr..", "Brown.", "Then go"]
    );
    assert_eq!(
        split(&["Ask Mr.\" Brown. Then go"]),
        ["Ask Mr.\"", "Brown.", "Then go"]
    );
}

#[test]
fn a_sentence_ends_at_python_s_white_space() {
    // `\s` is `str.isspace()`: the separators U+001C to U+001F count, as do U+0085 and U+2029;
    // U+180E is no longer white space, and U+200B never was.
    assert_eq!(
        split(&["One.\u{1C}Two.\u{1F}Three"]),
        ["One.", "Two.", "Three"]
    );
    assert_eq!(split(&["One.\u{85}Two"]), ["One.", "Two"]);
    assert_eq!(split(&["One.\u{2029}Two"]), ["One.", "Two"]);
    assert_eq!(
        split(&["Hi.\u{180E}Next. Yes"]),
        ["Hi.\u{180E}Next.", "Yes"]
    );
    assert_eq!(
        split(&["Hi.\u{200B}Next. Yes"]),
        ["Hi.\u{200B}Next.", "Yes"]
    );
}

/// How many times longer a whole long reply may take than its first eighth, fed the same way.
/// Each `feed` rescans what is pending, as Python's does, so a sentence that never ends costs
/// the square of its length: eight times the text, up to 64 times the time (CJK text measures
/// 4 times per doubling; up to 144 measured on an overloaded machine). A scan worse than
/// Python's (rescanning the pending text for each of its characters) takes 512 times as long.
/// Python takes about 3 s for the slowest reply.
const LONG_REPLY_GROWTH: f64 = 200.0;

#[test]
fn long_replies_fed_a_character_at_a_time_stay_quick() {
    // Each `feed` rescans what is pending, as Python's does: a sentence that does not end (CJK
    // text, words without an end mark, abbreviations every few words) is scanned again for every
    // character streamed. The whole reply is checked against Python's sentences; its time
    // against its first eighth's.
    let cases = golden().long_replies;
    assert_eq!(cases.len(), 4);

    for case in cases {
        let length = case.text.chars().count();
        assert!(length >= 4000, "{}", case.name);
        for chunking in &case.chunkings {
            scaling_support::assert_grows_at_most(
                &case.name,
                (length / 8, length),
                LONG_REPLY_GROWTH,
                |characters| {
                    if characters < length {
                        let start: String = case.text.chars().take(characters).collect();
                        let (took, sentences) = scaling_support::timed(|| {
                            let mut splitter = SentenceSplitter::new();
                            let mut sentences = 0;
                            for piece in chunks_of(&start, chunking.chunk) {
                                sentences += splitter.feed(&piece).len();
                            }
                            sentences + splitter.flush().len()
                        });
                        assert!(sentences > 0 || start.is_empty(), "{}", case.name);
                        return took;
                    }
                    let (took, (emitted, flushed)) =
                        scaling_support::timed(|| replay(&case.text, chunking));
                    assert_eq!(emitted, chunking.emitted, "{}", case.name);
                    assert_eq!(flushed, chunking.flush, "{}, flushed", case.name);
                    took
                },
            );
        }
    }
}

#[test]
fn flush_empties_the_splitter() {
    let mut splitter = SentenceSplitter::new();

    assert_eq!(splitter.feed("Ask Mr. "), NOTHING);
    assert_eq!(splitter.flush(), ["Ask Mr."]);
    assert_eq!(splitter.flush(), NOTHING);
    assert_eq!(splitter.feed("Hi. "), ["Hi."]);
    assert_eq!(splitter.flush(), NOTHING);
}

#[test]
fn speakable_follows_python() {
    let cases = golden().speakable;
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(
            speakable(&case.sentence),
            case.spoken,
            "{:?}",
            case.sentence
        );
    }
}
