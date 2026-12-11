//! `PyYAML` 6.0.3's pure-Python reader and scanner (`reader.py`, `scanner.py`, `tokens.py`), as
//! `frontmatter._safe_load` reads a text again when libyaml refuses it: `vt_api::pyyaml::pure`.
//!
//! Most tests compare with `tests/golden/pyyaml_scanner.json`, recorded by
//! `tests/golden/record_pyyaml_scanner.py` from `yaml.scan(text, Loader=yaml.SafeLoader)` over
//! `record_pyyaml.py`'s corpus (`libyaml_corpus`, without its texts past 600 characters) and the
//! scanner's own (`scanner_corpus`, one test per section). Each case is checked twice:
//! - [`scan`] gives every token, or the error;
//! - the [`Scanner`] driven as `yaml.scan` drives it (`while check_token(): get_token()`) gives the
//!   tokens Python yielded before the error, then the same error. The scanner looks ahead only as
//!   far as Python's does, so a parser on top of it meets errors in Python's order.
//!
//! A token compares by its kind, its `id` (`tokens.py`'s), its fields, and both marks (index,
//! line and column, 0-based, counting code points). An error compares as `frontmatter._load`
//! reads it:
//! - a `ScannerError` is [`ErrorKind::Yaml`] with its `problem`, `context` and both marks
//!   verbatim, found characters printed with Python's `%r`;
//! - a `ReaderError` (a character outside `NON_PRINTABLE`'s allowed set) is [`ErrorKind::Yaml`]
//!   with no problem, no context and no mark, as `getattr` finds none, and [`Reader::new`] gives it;
//! - an exception Python lets escape `_load` (`chr()` past U+10FFFF in `"\U00110000"`, `int()`
//!   of a `%YAML` number past 4300 digits) is [`ErrorKind::Escape`] with its `str()` as the
//!   problem, no context, and the reader's line when it was raised as its line.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - lines count `\n`, `\r` not followed by `\n`, NEL, LS and PS; a BOM counts in the index but
//!   not in the column, and is skipped only at index 0;
//! - NEL folds as `\n`, LS and PS are kept; `\x0b`, `\x0c` and `\x1c`–`\x1e` are not breaks;
//! - a simple key ends when the index moves more than 1024 code points past it, or the line
//!   changes; a required one is then "could not find expected ':'";
//! - `%YAML` numbers are Python ints: leading zeros go, and 4301 digits escape;
//! - [`Reader::prefix`] is Python's slice of the text and the `'\0'` the reader appends to it;
//! - [`TokenKind::id`] is `tokens.py`'s `id` itself (`{`, `<scalar>`), which the parser prints
//!   with `%r`.
//!
//! An escaping exception has no mark in Python: only its line is compared.
//!
//! The rulings pinned here, not Python's behaviour:
//! - A lone surrogate from an escape (`"\ud800"`) is U+FFFD in the token's value: Python's `str`
//!   holds it, a Rust `String` cannot (as `vt_contracts::python::text_of` reads one).
//! - [`Reader::peek`] past the end is `'\0'`; Python's raises `IndexError`, which the scanner
//!   never reaches.

mod scaling_support;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::pyyaml::pure::reader::Reader;
use vt_api::pyyaml::pure::scan;
use vt_api::pyyaml::pure::scanner::Scanner;
use vt_api::pyyaml::pure::token::{DirectiveValue, Token, TokenKind};
use vt_api::pyyaml::{ErrorKind, Mark, YamlError};

const GOLDEN_TEXT: &str = include_str!("golden/pyyaml_scanner.json");

/// The bound on how much longer the scanner may take on ten times the text: about ten times
/// as long when it is linear, a hundred times with a quadratic `peek` or `prefix`.
const TEN_TIMES: f64 = scaling_support::LINEAR_TEN_TIMES;

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 40;

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    /// Each token kind's `id` in `tokens.py`.
    ids: BTreeMap<String, String>,
    /// `record_pyyaml.py`'s corpus, by its lists' names.
    libyaml_corpus: BTreeMap<String, Vec<ScanCase>>,
    scanner_corpus: ScannerCorpus,
    reader: Vec<ReaderCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pyyaml: String,
    python: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScannerCorpus {
    simple_keys: Vec<ScanCase>,
    tabs: Vec<ScanCase>,
    block_scalars: Vec<ScanCase>,
    quoted: Vec<ScanCase>,
    tags_and_uris: Vec<ScanCase>,
    directives: Vec<ScanCase>,
    byte_order_marks: Vec<ScanCase>,
    line_breaks: Vec<ScanCase>,
    found_characters: Vec<ScanCase>,
    plain_scalars: Vec<ScanCase>,
    structure: Vec<ScanCase>,
    stray_flow_ends: Vec<ScanCase>,
    look_ahead: Vec<ScanCase>,
    reader_errors: Vec<ScanCase>,
    escapes: Vec<ScanCase>,
}

impl ScannerCorpus {
    fn sections(&self) -> [(&'static str, &[ScanCase]); 15] {
        [
            ("simple_keys", &self.simple_keys),
            ("tabs", &self.tabs),
            ("block_scalars", &self.block_scalars),
            ("quoted", &self.quoted),
            ("tags_and_uris", &self.tags_and_uris),
            ("directives", &self.directives),
            ("byte_order_marks", &self.byte_order_marks),
            ("line_breaks", &self.line_breaks),
            ("found_characters", &self.found_characters),
            ("plain_scalars", &self.plain_scalars),
            ("structure", &self.structure),
            ("stray_flow_ends", &self.stray_flow_ends),
            ("look_ahead", &self.look_ahead),
            ("reader_errors", &self.reader_errors),
            ("escapes", &self.escapes),
        ]
    }
}

/// A text, and the tokens Python yielded: all of them, or those before what it raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanCase {
    name: String,
    text: String,
    /// `[id, start index, line, column, end index, line, column, fields...]`.
    tokens: Vec<Vec<Json>>,
    error: Option<Raised>,
    /// Whether a scalar held a lone surrogate, recorded as U+FFFD (ruling).
    lone_surrogates: bool,
}

/// What Python raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raised {
    class: String,
    /// Whether it is a `YAMLError`.
    yaml_error: bool,
    /// The `str()` of an exception that is not a `YAMLError`.
    #[serde(rename = "str")]
    shown: Option<String>,
    problem: Option<String>,
    /// `[index, line, column]`, 0-based.
    problem_mark: Option<[u64; 3]>,
    context: Option<String>,
    context_mark: Option<[u64; 3]>,
    /// For an exception that is not a `YAMLError`: the reader's line when it was raised.
    line: Option<u64>,
}

/// A text walked by `Reader.forward()` one character at a time.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReaderCase {
    text: String,
    /// The mark before each step, and after the last.
    marks: Vec<[u64; 3]>,
    /// `prefix(n)` at the start, for `n` from 0 to the length plus 2.
    prefixes: Vec<String>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

/// The kind named by each `id`.
static KINDS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    GOLDEN
        .ids
        .iter()
        .map(|(kind, id)| (id.clone(), kind.clone()))
        .collect()
});

// ---------------------------------------------------------------- helpers

/// The start of a text, for the messages.
fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(60).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

/// A line of a message, cut to a readable length.
fn cut(line: Option<&String>) -> String {
    match line {
        None => "nothing".to_owned(),
        Some(line) if line.chars().count() > 240 => {
            format!("{}…", line.chars().take(240).collect::<String>())
        }
        Some(line) => line.clone(),
    }
}

const fn mark_of(mark: Mark) -> [u64; 3] {
    [mark.index, mark.line, mark.column]
}

fn problem_mark(error: &YamlError) -> Option<[u64; 3]> {
    error.problem_mark.map(mark_of)
}

fn context_mark(error: &YamlError) -> Option<[u64; 3]> {
    error.context_mark.map(mark_of)
}

const fn kind_name(error: &YamlError) -> &'static str {
    match error.kind {
        ErrorKind::Yaml => "Yaml",
        ErrorKind::Escape => "Escape",
    }
}

fn described_error(error: &YamlError) -> String {
    let mark = |mark: Option<[u64; 3]>| mark.map_or_else(|| "-".to_owned(), |m| format!("{m:?}"));
    format!(
        "{} problem {:?} at {}, context {:?} at {}",
        kind_name(error),
        error.problem,
        mark(problem_mark(error)),
        error.context,
        mark(context_mark(error)),
    )
}

/// A token's kind and fields. Every kind is named, so a new one is seen here.
fn kind_line(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Directive { name, value } => {
            let value = match value {
                DirectiveValue::None => "None".to_owned(),
                DirectiveValue::Version(major, minor) => format!("Version({major:?}, {minor:?})"),
                DirectiveValue::Tag { handle, prefix } => {
                    format!("Tag(handle={handle:?}, prefix={prefix:?})")
                }
            };
            format!("Directive name={name:?} value={value}")
        }
        TokenKind::DocumentStart => "DocumentStart".to_owned(),
        TokenKind::DocumentEnd => "DocumentEnd".to_owned(),
        TokenKind::StreamStart => "StreamStart".to_owned(),
        TokenKind::StreamEnd => "StreamEnd".to_owned(),
        TokenKind::BlockSequenceStart => "BlockSequenceStart".to_owned(),
        TokenKind::BlockMappingStart => "BlockMappingStart".to_owned(),
        TokenKind::BlockEnd => "BlockEnd".to_owned(),
        TokenKind::FlowSequenceStart => "FlowSequenceStart".to_owned(),
        TokenKind::FlowMappingStart => "FlowMappingStart".to_owned(),
        TokenKind::FlowSequenceEnd => "FlowSequenceEnd".to_owned(),
        TokenKind::FlowMappingEnd => "FlowMappingEnd".to_owned(),
        TokenKind::Key => "Key".to_owned(),
        TokenKind::Value => "Value".to_owned(),
        TokenKind::BlockEntry => "BlockEntry".to_owned(),
        TokenKind::FlowEntry => "FlowEntry".to_owned(),
        TokenKind::Alias(value) => format!("Alias {value:?}"),
        TokenKind::Anchor(value) => format!("Anchor {value:?}"),
        TokenKind::Tag { handle, suffix } => format!("Tag handle={handle:?} suffix={suffix:?}"),
        TokenKind::Scalar {
            value,
            plain,
            style,
        } => format!("Scalar {value:?} plain={plain} style={style:?}"),
    }
}

/// A token as one line, for both sides: Rust's `Debug` of each field.
fn token_line(token: &Token) -> String {
    format!(
        "{} id={:?} {:?}-{:?}",
        kind_line(&token.kind),
        token.kind.id(),
        mark_of(token.start),
        mark_of(token.end)
    )
}

fn token_lines(tokens: &[Token]) -> Vec<String> {
    tokens.iter().map(token_line).collect()
}

/// A recorded token as [`token_line`] writes it.
fn recorded_line(token: &[Json]) -> String {
    let id = token.first().and_then(Json::as_str).unwrap_or("<no id>");
    let kind = KINDS.get(id).map_or("<unknown id>", String::as_str);
    let number = |index: usize| token.get(index).and_then(Json::as_u64).unwrap_or(u64::MAX);
    let start = [number(1), number(2), number(3)];
    let end = [number(4), number(5), number(6)];
    let text = |index: usize| token.get(index).and_then(Json::as_str).map(str::to_owned);
    let what = match kind {
        "Directive" => {
            let value = match token.get(8) {
                None | Some(Json::Null) => "None".to_owned(),
                Some(value) => {
                    let pair = |key: &str| {
                        let pair = value.get(key)?;
                        Some((pair.get(0)?.as_str()?, pair.get(1)?.as_str()?))
                    };
                    if let Some((major, minor)) = pair("version") {
                        format!("Version({major:?}, {minor:?})")
                    } else if let Some((handle, prefix)) = pair("tag") {
                        format!("Tag(handle={handle:?}, prefix={prefix:?})")
                    } else {
                        format!("<unreadable {value}>")
                    }
                }
            };
            format!(
                "Directive name={:?} value={value}",
                text(7).unwrap_or_default()
            )
        }
        "Alias" | "Anchor" => format!("{kind} {:?}", text(7).unwrap_or_default()),
        "Tag" => format!(
            "Tag handle={:?} suffix={:?}",
            text(7),
            text(8).unwrap_or_default()
        ),
        "Scalar" => format!(
            "Scalar {:?} plain={} style={:?}",
            text(7).unwrap_or_default(),
            token.get(8).and_then(Json::as_bool).unwrap_or_default(),
            text(9).and_then(|style| style.chars().next())
        ),
        other => other.to_owned(),
    };
    format!("{what} id={id:?} {start:?}-{end:?}")
}

fn recorded_lines(case: &ScanCase) -> Vec<String> {
    case.tokens
        .iter()
        .map(|token| recorded_line(token))
        .collect()
}

/// Where two token lists first differ, if they do.
fn tokens_differ(found: &[String], expected: &[String]) -> Option<String> {
    let index = (0..found.len().max(expected.len())).find(|&i| found.get(i) != expected.get(i))?;
    Some(format!(
        "{} tokens where Python has {}; token {index} is {} where Python's is {}",
        found.len(),
        expected.len(),
        cut(found.get(index)),
        cut(expected.get(index))
    ))
}

/// What differs between Rust's refusal and Python's exception.
fn error_differs(error: &YamlError, raised: &Raised) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut compare = |what: &str, ours: Option<&str>, theirs: Option<&str>| {
        if ours != theirs {
            wrong.push(format!("{what} {ours:?} where Python has {theirs:?}"));
        }
    };
    if raised.yaml_error {
        compare(
            "problem",
            error.problem.as_deref(),
            raised.problem.as_deref(),
        );
        compare(
            "context",
            error.context.as_deref(),
            raised.context.as_deref(),
        );
        if !matches!(error.kind, ErrorKind::Yaml) {
            wrong.push(format!(
                "an {} refusal where Python raised the YAMLError {}",
                kind_name(error),
                raised.class
            ));
        }
        if problem_mark(error) != raised.problem_mark {
            wrong.push(format!(
                "problem mark {:?} where Python has {:?}",
                problem_mark(error),
                raised.problem_mark
            ));
        }
        if context_mark(error) != raised.context_mark {
            wrong.push(format!(
                "context mark {:?} where Python has {:?}",
                context_mark(error),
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
        compare("problem", error.problem.as_deref(), raised.shown.as_deref());
        compare("context", error.context.as_deref(), None);
        if !matches!(error.kind, ErrorKind::Escape) {
            wrong.push(format!(
                "a {} refusal where Python let {} escape",
                kind_name(error),
                raised.class
            ));
        }
        if error.context_mark.is_some() {
            wrong.push(format!(
                "context mark {:?} where Python's exception has none",
                context_mark(error)
            ));
        }
        if error.line() != raised.line {
            wrong.push(format!(
                "line {:?} where Python's reader was on line {:?}",
                error.line(),
                raised.line
            ));
        }
    }
    wrong
}

/// Python's exception, for the messages.
fn described_raised(raised: &Raised) -> String {
    if raised.yaml_error {
        format!(
            "{} {:?} at {:?}",
            raised.class, raised.problem, raised.problem_mark
        )
    } else {
        format!("{} {:?}", raised.class, raised.shown)
    }
}

/// The scanner driven as `yaml.scan` drives it: `while check_token(): yield get_token()`. The
/// tokens given, and the error that ended it.
fn driven(text: &str) -> Result<(Vec<Token>, Option<YamlError>), String> {
    let reader = match Reader::new(text) {
        Ok(reader) => reader,
        Err(error) => return Ok((Vec::new(), Some(error))),
    };
    let mut scanner = Scanner::new(reader);
    let mut tokens = Vec::new();
    // Python gives at most 3 tokens a character, and 8 more: past this the scanner runs away.
    let most = 4 * text.chars().count() + 16;
    loop {
        match scanner.check_token(&[]) {
            Ok(false) => return Ok((tokens, None)),
            Ok(true) => {}
            Err(error) => return Ok((tokens, Some(error))),
        }
        match scanner.get_token() {
            Ok(Some(token)) => tokens.push(token),
            Ok(None) => {
                return Err(format!(
                    "token by token: get_token gave nothing after check_token found a token, \
                     after {} tokens",
                    tokens.len()
                ));
            }
            Err(error) => return Ok((tokens, Some(error))),
        }
        if tokens.len() > most {
            return Err(format!(
                "token by token: more than {most} tokens; the last is {}",
                cut(tokens.last().map(token_line).as_ref())
            ));
        }
    }
}

fn check_case(case: &ScanCase) -> Result<(), String> {
    let expected = recorded_lines(case);
    let mut wrong = Vec::new();

    match (scan(&case.text), &case.error) {
        (Ok(tokens), None) => {
            if let Some(why) = tokens_differ(&token_lines(&tokens), &expected) {
                wrong.push(format!("scan: {why}"));
            }
        }
        (Err(error), Some(raised)) => {
            let differs = error_differs(&error, raised);
            if !differs.is_empty() {
                wrong.push(format!(
                    "scan: {} ({})",
                    differs.join("; "),
                    described_error(&error)
                ));
            }
        }
        (Ok(tokens), Some(raised)) => wrong.push(format!(
            "scan: {} tokens where Python raised {}",
            tokens.len(),
            described_raised(raised)
        )),
        (Err(error), None) => wrong.push(format!(
            "scan: refused, {}, where Python scanned {} tokens",
            described_error(&error),
            expected.len()
        )),
    }

    match driven(&case.text) {
        Err(why) => wrong.push(why),
        Ok((tokens, error)) => {
            if let Some(why) = tokens_differ(&token_lines(&tokens), &expected) {
                wrong.push(format!("token by token: {why}"));
            }
            match (error, &case.error) {
                (None, None) => {}
                (Some(error), Some(raised)) => {
                    let differs = error_differs(&error, raised);
                    if !differs.is_empty() {
                        wrong.push(format!(
                            "token by token: {} ({})",
                            differs.join("; "),
                            described_error(&error)
                        ));
                    }
                }
                (None, Some(raised)) => wrong.push(format!(
                    "token by token: ended where Python raised {}",
                    described_raised(raised)
                )),
                (Some(error), None) => wrong.push(format!(
                    "token by token: refused, {}, where Python scanned to the end",
                    described_error(&error)
                )),
            }
        }
    }

    if wrong.is_empty() {
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

/// Every case of the sections scans as Python's did.
fn check_sections(sections: &[(&str, &[ScanCase])]) {
    let mut total = 0;
    let mut wrong = Vec::new();
    for (section, cases) in sections {
        assert!(!cases.is_empty(), "the golden's {section} holds no case");
        total += cases.len();
        for case in *cases {
            if let Err(why) = check_case(case) {
                wrong.push(format!(
                    "{section} {:?} ({:?}): {why}",
                    case.name,
                    short(&case.text)
                ));
            }
        }
    }
    let count = wrong.len();
    let more = count.saturating_sub(SHOWN);
    wrong.truncate(SHOWN);
    if more > 0 {
        wrong.push(format!("… and {more} more"));
    }
    assert!(
        count == 0,
        "{count} of {total} cases differ from PyYAML's scanner:\n{}",
        wrong.join("\n")
    );
}

fn check_section(section: &str, cases: &[ScanCase]) {
    check_sections(&[(section, cases)]);
}

/// The tokens of a text that must scan.
fn scanned(text: &str) -> Vec<Token> {
    match scan(text) {
        Ok(tokens) => tokens,
        Err(error) => panic!("{:?} is refused: {}", short(text), described_error(&error)),
    }
}

fn reader(text: &str) -> Reader {
    match Reader::new(text) {
        Ok(reader) => reader,
        Err(error) => panic!("{text:?} is refused: {}", described_error(&error)),
    }
}

// ---------------------------------------------------------------- the golden's sections

#[test]
fn the_golden_is_pyyaml_6_0_3_on_python_3_14_10() {
    assert_eq!(GOLDEN.versions.pyyaml, "6.0.3");
    assert_eq!(GOLDEN.versions.python, "3.14.10");
}

#[test]
fn record_pyyaml_s_corpus_scans_as_pyyaml() {
    let corpus = &GOLDEN.libyaml_corpus;
    for section in [
        "implicit",
        "styles",
        "anchors",
        "keys",
        "line_ends",
        "tags",
        "escapes",
        "conversions",
        "control",
        "line_breaks",
        "documents",
        "printed",
        "order",
    ] {
        assert!(
            corpus.contains_key(section),
            "the golden lacks record_pyyaml.py's {section}"
        );
    }
    let sections: Vec<(&str, &[ScanCase])> = corpus
        .iter()
        .map(|(section, cases)| (section.as_str(), cases.as_slice()))
        .collect();
    check_sections(&sections);
}

#[test]
fn simple_keys_end_past_1024_characters_and_at_a_line_break() {
    check_section("simple_keys", &GOLDEN.scanner_corpus.simple_keys);
}

#[test]
fn tabs_are_refused_where_pyyaml_refuses_them() {
    check_section("tabs", &GOLDEN.scanner_corpus.tabs);
}

#[test]
fn block_scalar_headers_indentation_and_chomping_scan_as_pyyaml() {
    check_section("block_scalars", &GOLDEN.scanner_corpus.block_scalars);
}

#[test]
fn quoted_scalars_fold_and_escape_as_pyyaml() {
    check_section("quoted", &GOLDEN.scanner_corpus.quoted);
}

#[test]
fn tags_and_uri_escapes_decode_as_pyyaml() {
    check_section("tags_and_uris", &GOLDEN.scanner_corpus.tags_and_uris);
}

#[test]
fn yaml_and_tag_directives_scan_as_pyyaml() {
    check_section("directives", &GOLDEN.scanner_corpus.directives);
}

#[test]
fn a_byte_order_mark_is_skipped_at_index_0_only() {
    check_section("byte_order_marks", &GOLDEN.scanner_corpus.byte_order_marks);
}

#[test]
fn found_characters_are_printed_with_python_repr() {
    check_section("found_characters", &GOLDEN.scanner_corpus.found_characters);
}

#[test]
fn plain_scalars_end_where_pyyaml_ends_them() {
    check_section("plain_scalars", &GOLDEN.scanner_corpus.plain_scalars);
}

#[test]
fn indentation_flow_and_document_markers_scan_as_pyyaml() {
    check_section("structure", &GOLDEN.scanner_corpus.structure);
}

/// A `]` or `}` outside a flow collection takes the flow level below 0, and Python reads on as in
/// a flow collection until a `[` or `{` brings it back.
#[test]
fn a_stray_flow_end_reads_on_as_pyyaml_does() {
    check_section("stray_flow_ends", &GOLDEN.scanner_corpus.stray_flow_ends);
}

/// Tokens wait while a simple key may still come: a required key going stale is an error before
/// the tokens scanned after it.
#[test]
fn tokens_wait_for_simple_keys_as_in_pyyaml() {
    check_section("look_ahead", &GOLDEN.scanner_corpus.look_ahead);
}

#[test]
fn characters_outside_the_printable_set_are_a_reader_error() {
    let cases = &GOLDEN.scanner_corpus.reader_errors;
    check_section("reader_errors", cases);
    for case in cases.iter().filter(|case| case.error.is_some()) {
        match Reader::new(&case.text) {
            Ok(_) => panic!("{:?}: Reader::new reads {:?}", case.name, case.text),
            Err(error) => assert_eq!(
                error,
                YamlError {
                    problem: None,
                    problem_mark: None,
                    context: None,
                    context_mark: None,
                    kind: ErrorKind::Yaml,
                },
                "{:?}",
                case.name
            ),
        }
    }
}

#[test]
fn python_exceptions_escape_the_scanner_with_their_text_at_their_line() {
    let cases = &GOLDEN.scanner_corpus.escapes;
    assert!(
        cases
            .iter()
            .all(|case| case.error.as_ref().is_some_and(|raised| !raised.yaml_error)),
        "every case of the section escapes"
    );
    check_section("escapes", cases);
}

/// Review Focus 5: YAML line counts as `PyYAML`'s reader counts them.
#[test]
fn line_breaks_count_as_pyyaml_counts_them() {
    check_section("line_breaks", &GOLDEN.scanner_corpus.line_breaks);
    for case in &GOLDEN.reader {
        let length = case.text.chars().count();
        assert_eq!(case.marks.len(), length + 1, "{:?}", case.text);
        let mut walked = reader(&case.text);
        for (step, expected) in case.marks.iter().enumerate() {
            assert_eq!(
                mark_of(walked.get_mark()),
                *expected,
                "{:?} after {step} characters",
                case.text
            );
            if step < length {
                walked.forward(1);
            }
        }
    }
}

#[test]
fn every_section_of_the_scanner_corpus_is_tested() {
    let sections = GOLDEN.scanner_corpus.sections();
    let total: usize = sections.iter().map(|(_, cases)| cases.len()).sum();
    assert!(total > 600, "the scanner corpus holds {total} cases");
    for (section, cases) in sections {
        assert!(!cases.is_empty(), "{section} holds no case");
    }
}

// ---------------------------------------------------------------- the reader

#[test]
fn forward_by_any_length_marks_as_one_character_at_a_time() {
    for case in &GOLDEN.reader {
        let length = case.text.chars().count();
        for first in 0..=length {
            for second in 0..=length - first {
                let mut jumped = reader(&case.text);
                jumped.forward(first);
                jumped.forward(second);
                assert_eq!(
                    mark_of(jumped.get_mark()),
                    case.marks[first + second],
                    "{:?} after forward({first}) and forward({second})",
                    case.text
                );
            }
        }
    }
}

#[test]
fn peek_past_the_end_is_nul_and_prefix_is_python_s_slice() {
    for case in &GOLDEN.reader {
        let at_start = reader(&case.text);
        for (length, expected) in case.prefixes.iter().enumerate() {
            assert_eq!(
                at_start.prefix(length),
                *expected,
                "{:?}: prefix({length})",
                case.text
            );
        }
        // The text and the '\0' the reader appends, as Python's buffer holds them.
        let buffer: Vec<char> = case.text.chars().chain(['\0']).collect();
        for position in 0..buffer.len() {
            let mut moved = reader(&case.text);
            moved.forward(position);
            for index in 0..buffer.len() + 3 {
                assert_eq!(
                    moved.peek(index),
                    buffer.get(position + index).copied().unwrap_or('\0'),
                    "{:?}: peek({index}) after forward({position})",
                    case.text
                );
            }
            for length in 0..buffer.len() + 3 - position {
                let expected: String = buffer.iter().skip(position).take(length).collect();
                assert_eq!(
                    moved.prefix(length),
                    expected,
                    "{:?}: prefix({length}) after forward({position})",
                    case.text
                );
            }
        }
    }
}

#[test]
fn reader_new_refuses_exactly_the_texts_python_s_reader_refuses() {
    let corpus = GOLDEN.libyaml_corpus.values().flatten().chain(
        GOLDEN
            .scanner_corpus
            .sections()
            .into_iter()
            .flat_map(|(_, cases)| cases),
    );
    let mut checked = 0;
    let mut refused = 0;
    for case in corpus {
        checked += 1;
        let python_refused = case
            .error
            .as_ref()
            .is_some_and(|raised| raised.class == "ReaderError");
        match (Reader::new(&case.text), python_refused) {
            (Ok(_), false) => {}
            (Ok(_), true) => panic!(
                "{:?} ({:?}): read where Python's reader refused it",
                case.name,
                short(&case.text)
            ),
            (Err(error), false) => panic!(
                "{:?} ({:?}): refused, {}, where Python's reader read it",
                case.name,
                short(&case.text),
                described_error(&error)
            ),
            (Err(error), true) => {
                refused += 1;
                assert_eq!(
                    (
                        error.problem,
                        error.problem_mark,
                        error.context,
                        error.context_mark
                    ),
                    (None, None, None, None),
                    "{:?}: a ReaderError has no problem and no mark",
                    case.name
                );
                assert_eq!(error.kind, ErrorKind::Yaml, "{:?}", case.name);
            }
        }
    }
    for case in &GOLDEN.reader {
        let _ = reader(&case.text);
    }
    assert!(
        refused > 30 && checked > 1500,
        "{refused} refusals in {checked} cases"
    );
}

// ---------------------------------------------------------------- tokens and the scanner's calls

#[test]
fn token_ids_are_those_of_tokens_py() {
    let kinds = [
        (
            "Directive",
            TokenKind::Directive {
                name: "YAML".to_owned(),
                value: DirectiveValue::Version("1".to_owned(), "1".to_owned()),
            },
        ),
        ("DocumentStart", TokenKind::DocumentStart),
        ("DocumentEnd", TokenKind::DocumentEnd),
        ("StreamStart", TokenKind::StreamStart),
        ("StreamEnd", TokenKind::StreamEnd),
        ("BlockSequenceStart", TokenKind::BlockSequenceStart),
        ("BlockMappingStart", TokenKind::BlockMappingStart),
        ("BlockEnd", TokenKind::BlockEnd),
        ("FlowSequenceStart", TokenKind::FlowSequenceStart),
        ("FlowMappingStart", TokenKind::FlowMappingStart),
        ("FlowSequenceEnd", TokenKind::FlowSequenceEnd),
        ("FlowMappingEnd", TokenKind::FlowMappingEnd),
        ("Key", TokenKind::Key),
        ("Value", TokenKind::Value),
        ("BlockEntry", TokenKind::BlockEntry),
        ("FlowEntry", TokenKind::FlowEntry),
        ("Alias", TokenKind::Alias("a".to_owned())),
        ("Anchor", TokenKind::Anchor("a".to_owned())),
        (
            "Tag",
            TokenKind::Tag {
                handle: None,
                suffix: "!".to_owned(),
            },
        ),
        (
            "Scalar",
            TokenKind::Scalar {
                value: String::new(),
                plain: true,
                style: None,
            },
        ),
    ];
    assert_eq!(kinds.len(), GOLDEN.ids.len());
    for (name, kind) in &kinds {
        assert_eq!(
            Some(kind.id()),
            GOLDEN.ids.get(*name).map(String::as_str),
            "{name}"
        );
    }
    // The ids are tokens.py's own, which the parser prints with `%r`: `'{'`, not `"'{'"`.
    assert_eq!(TokenKind::FlowMappingStart.id(), "{");
    assert_eq!(TokenKind::Key.id(), "?");
}

fn is_stream_start(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::StreamStart)
}

fn is_block_mapping_start(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::BlockMappingStart)
}

fn is_key(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Key)
}

fn is_scalar(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Scalar { .. })
}

fn is_stream_end(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::StreamEnd)
}

#[test]
fn check_peek_and_get_token_walk_the_tokens_as_pyyaml() {
    let mut scanner = Scanner::new(reader("a: 1"));
    let check = |scanner: &mut Scanner, choices: &[fn(&TokenKind) -> bool]| match scanner
        .check_token(choices)
    {
        Ok(found) => found,
        Err(error) => panic!("check_token: {}", described_error(&error)),
    };
    let peek = |scanner: &mut Scanner| match scanner.peek_token() {
        Ok(token) => token.map(token_line),
        Err(error) => panic!("peek_token: {}", described_error(&error)),
    };
    let get = |scanner: &mut Scanner| match scanner.get_token() {
        Ok(token) => token.as_ref().map(token_line),
        Err(error) => panic!("get_token: {}", described_error(&error)),
    };

    // No choices: any token.
    assert!(check(&mut scanner, &[]));
    assert!(check(&mut scanner, &[is_stream_start]));
    assert!(!check(&mut scanner, &[is_scalar, is_key]));
    let first = "StreamStart id=\"<stream start>\" [0, 0, 0]-[0, 0, 0]";
    assert_eq!(peek(&mut scanner).as_deref(), Some(first));
    assert_eq!(peek(&mut scanner).as_deref(), Some(first), "peek keeps it");
    assert_eq!(get(&mut scanner).as_deref(), Some(first));

    // The key is known only once its ':' is read.
    assert!(check(&mut scanner, &[is_scalar, is_block_mapping_start]));
    assert!(!check(&mut scanner, &[is_key]));
    let rest = [
        "BlockMappingStart id=\"<block mapping start>\" [0, 0, 0]-[0, 0, 0]",
        "Key id=\"?\" [0, 0, 0]-[0, 0, 0]",
        "Scalar \"a\" plain=true style=None id=\"<scalar>\" [0, 0, 0]-[1, 0, 1]",
        "Value id=\":\" [1, 0, 1]-[2, 0, 2]",
        "Scalar \"1\" plain=true style=None id=\"<scalar>\" [3, 0, 3]-[4, 0, 4]",
        "BlockEnd id=\"<block end>\" [4, 0, 4]-[4, 0, 4]",
        "StreamEnd id=\"<stream end>\" [4, 0, 4]-[4, 0, 4]",
    ];
    for expected in rest {
        assert_eq!(peek(&mut scanner).as_deref(), Some(expected));
        assert_eq!(get(&mut scanner).as_deref(), Some(expected));
    }

    // After the stream's end: nothing, as often as asked.
    for _ in 0..3 {
        assert!(!check(&mut scanner, &[]));
        assert!(!check(&mut scanner, &[is_stream_end]));
        assert_eq!(peek(&mut scanner), None);
        assert_eq!(get(&mut scanner), None);
    }
}

#[test]
fn scan_is_the_scanner_driven_to_the_end() {
    let text = "- a: [b, 'c']\n- !!str &x d\n- *x\n";
    let tokens = scanned(text);
    let (walked, error) = driven(text).unwrap_or_else(|why| panic!("{why}"));
    if let Some(error) = error {
        panic!("token by token: {}", described_error(&error));
    }
    assert_eq!(token_lines(&tokens), token_lines(&walked));
    assert!(matches!(
        tokens.first().map(|t| &t.kind),
        Some(TokenKind::StreamStart)
    ));
    assert!(matches!(
        tokens.last().map(|t| &t.kind),
        Some(TokenKind::StreamEnd)
    ));
}

/// A `check_token` choice.
type Choice = fn(&TokenKind) -> bool;

/// One `check_token` choice a kind, by its `id`.
const CHOICES: [(&str, Choice); 20] = [
    ("<directive>", |kind| {
        matches!(kind, TokenKind::Directive { .. })
    }),
    ("<document start>", |kind| {
        matches!(kind, TokenKind::DocumentStart)
    }),
    ("<document end>", |kind| {
        matches!(kind, TokenKind::DocumentEnd)
    }),
    ("<stream start>", |kind| {
        matches!(kind, TokenKind::StreamStart)
    }),
    ("<stream end>", |kind| matches!(kind, TokenKind::StreamEnd)),
    ("<block sequence start>", |kind| {
        matches!(kind, TokenKind::BlockSequenceStart)
    }),
    ("<block mapping start>", |kind| {
        matches!(kind, TokenKind::BlockMappingStart)
    }),
    ("<block end>", |kind| matches!(kind, TokenKind::BlockEnd)),
    ("[", |kind| matches!(kind, TokenKind::FlowSequenceStart)),
    ("{", |kind| matches!(kind, TokenKind::FlowMappingStart)),
    ("]", |kind| matches!(kind, TokenKind::FlowSequenceEnd)),
    ("}", |kind| matches!(kind, TokenKind::FlowMappingEnd)),
    ("?", |kind| matches!(kind, TokenKind::Key)),
    (":", |kind| matches!(kind, TokenKind::Value)),
    ("-", |kind| matches!(kind, TokenKind::BlockEntry)),
    (",", |kind| matches!(kind, TokenKind::FlowEntry)),
    ("<alias>", |kind| matches!(kind, TokenKind::Alias(_))),
    ("<anchor>", |kind| matches!(kind, TokenKind::Anchor(_))),
    ("<tag>", |kind| matches!(kind, TokenKind::Tag { .. })),
    ("<scalar>", |kind| matches!(kind, TokenKind::Scalar { .. })),
];

/// The scanner driven as a parser drives it: by `pattern`, each step peeks and checks the peeked
/// token's kind against every choice, or checks with every choice, or only checks, or not, then
/// takes a token. Python gives the same tokens and the same error whatever the mix (checked over
/// this golden's corpora when it was recorded). The tokens given, and the error that ended it.
fn interleaved(text: &str, pattern: usize) -> Result<(Vec<String>, Option<YamlError>), String> {
    let reader = match Reader::new(text) {
        Ok(reader) => reader,
        Err(error) => return Ok((Vec::new(), Some(error))),
    };
    let mut scanner = Scanner::new(reader);
    let mut given = Vec::new();
    let most = 4 * text.chars().count() + 16;
    let every: Vec<Choice> = CHOICES.iter().map(|(_, choice)| *choice).collect();
    let mut step = 0;
    loop {
        step += 1;
        match (step * pattern) % 4 {
            0 => match scanner.check_token(&[]) {
                Ok(true) => {}
                Ok(false) => return Ok((given, None)),
                Err(error) => return Ok((given, Some(error))),
            },
            1 => {
                let (line, id) = match scanner.peek_token() {
                    Ok(Some(token)) => (token_line(token), token.kind.id()),
                    Ok(None) => return Ok((given, None)),
                    Err(error) => return Ok((given, Some(error))),
                };
                let (same, others): (Vec<_>, Vec<_>) =
                    CHOICES.iter().partition(|(choice_id, _)| *choice_id == id);
                let same: Vec<Choice> = same.iter().map(|(_, choice)| *choice).collect();
                let others: Vec<Choice> = others.iter().map(|(_, choice)| *choice).collect();
                match scanner.check_token(&same) {
                    Ok(true) => {}
                    other => {
                        return Err(format!(
                            "check_token with the kind of the peeked {line} gave {other:?}"
                        ));
                    }
                }
                match scanner.check_token(&others) {
                    Ok(false) => {}
                    other => {
                        return Err(format!(
                            "check_token with every other kind than the peeked {line} gave \
                             {other:?}"
                        ));
                    }
                }
                match scanner.peek_token() {
                    Ok(Some(token)) if token_line(token) == line => {}
                    other => {
                        return Err(format!(
                            "peek_token gave {:?} after {line}",
                            other.map(|token| token.map(token_line))
                        ));
                    }
                }
            }
            2 => match scanner.check_token(&every) {
                Ok(_) => {}
                Err(error) => return Ok((given, Some(error))),
            },
            _ => {}
        }
        match scanner.get_token() {
            Ok(Some(token)) => given.push(token_line(&token)),
            Ok(None) => return Ok((given, None)),
            Err(error) => return Ok((given, Some(error))),
        }
        if given.len() > most {
            return Err(format!("more than {most} tokens"));
        }
    }
}

/// The Task 4 parser mixes `peek_token`, `check_token` with choices and `get_token`: any mix
/// gives Python's tokens, then Python's error where Python raised it.
#[test]
fn peek_check_and_get_in_any_mix_give_python_s_tokens_and_errors() {
    let corpus = GOLDEN.libyaml_corpus.values().flatten().chain(
        GOLDEN
            .scanner_corpus
            .sections()
            .into_iter()
            .flat_map(|(_, cases)| cases),
    );
    let mut checked = 0;
    let mut wrong = Vec::new();
    for case in corpus {
        checked += 1;
        let expected = recorded_lines(case);
        for pattern in [1, 2, 3] {
            let why = match interleaved(&case.text, pattern) {
                Err(why) => Some(why),
                Ok((taken, error)) => {
                    tokens_differ(&taken, &expected).or_else(|| match (error, &case.error) {
                        (None, None) => None,
                        (Some(error), Some(raised)) => {
                            let differs = error_differs(&error, raised);
                            (!differs.is_empty()).then(|| differs.join("; "))
                        }
                        (None, Some(raised)) => Some(format!(
                            "ended where Python raised {}",
                            described_raised(raised)
                        )),
                        (Some(error), None) => Some(format!(
                            "refused, {}, where Python scanned to the end",
                            described_error(&error)
                        )),
                    })
                }
            };
            if let Some(why) = why {
                wrong.push(format!(
                    "{:?} ({:?}), pattern {pattern}: {why}",
                    case.name,
                    short(&case.text)
                ));
                break;
            }
        }
    }
    let count = wrong.len();
    wrong.truncate(SHOWN);
    assert!(
        count == 0,
        "{count} of {checked} cases differ when the calls are mixed:\n{}",
        wrong.join("\n")
    );
}

// ---------------------------------------------------------------- Python's values and the rulings

#[test]
fn yaml_version_numbers_are_python_ints() {
    let version = |text: &str| -> (String, String) {
        match scanned(text).get(1).map(|token| &token.kind) {
            Some(TokenKind::Directive {
                name,
                value: DirectiveValue::Version(major, minor),
            }) if name == "YAML" => (major.clone(), minor.clone()),
            other => panic!("{:?}: the second token is {other:?}", short(text)),
        }
    };
    assert_eq!(
        version("%YAML 01.002\n---"),
        ("1".to_owned(), "2".to_owned())
    );
    assert_eq!(
        version("%YAML 0000.00000\n---"),
        ("0".to_owned(), "0".to_owned())
    );
    let digits = "1".repeat(4300);
    assert_eq!(
        version(&format!("%YAML {digits}.1\n---")),
        (digits.clone(), "1".to_owned())
    );

    let text = format!("a: 1\n...\n%YAML 1{digits}.1\n---");
    match scan(&text) {
        Ok(tokens) => panic!("4301 digits scanned to {} tokens", tokens.len()),
        Err(error) => {
            assert_eq!(error.kind, ErrorKind::Escape, "{}", described_error(&error));
            assert_eq!(
                error.problem.as_deref(),
                Some(
                    "Exceeds the limit (4300 digits) for integer string conversion: value has \
                     4301 digits; use sys.set_int_max_str_digits() to increase the limit"
                )
            );
            assert_eq!(error.line(), Some(2));
        }
    }
}

#[test]
fn a_lone_surrogate_escape_is_read_as_the_replacement_character() {
    let value = |text: &str| -> String {
        match scanned(text).get(1).map(|token| &token.kind) {
            Some(TokenKind::Scalar { value, .. }) => value.clone(),
            other => panic!("{text:?}: the second token is {other:?}"),
        }
    };
    assert_eq!(value("\"\\ud800\""), "\u{fffd}");
    assert_eq!(value("\"a\\uDFFFb\""), "a\u{fffd}b");
    // Two escapes make two lone surrogates in Python, not one character.
    assert_eq!(value("\"\\ud83d\\ude00\""), "\u{fffd}\u{fffd}");
    assert_eq!(value("\"\\U0000D800\""), "\u{fffd}");
    assert_eq!(value("\"\\U0001F600\""), "\u{1f600}");
    let flagged = GOLDEN
        .scanner_corpus
        .quoted
        .iter()
        .filter(|case| case.lone_surrogates)
        .count();
    assert_eq!(flagged, 4, "the golden's cases of lone surrogates");
}

// ---------------------------------------------------------------- size and depth

#[test]
fn a_large_document_and_a_long_line_scan_in_linear_time() {
    const LINES: usize = 5000;
    scaling_support::assert_grows_at_most(
        "a document of flow lists",
        (LINES / 10, LINES),
        TEN_TIMES,
        |lines| {
            let mut document = String::new();
            for line in 0..lines {
                let _ = writeln!(document, "key{line}: [{line}, 'v{line}']");
            }
            let (took, tokens) = scaling_support::timed(|| scanned(&document));
            // Key, scalar, value, '[', scalar, ',', scalar and ']' a line; the stream's start and
            // end, and the mapping's start and end.
            assert_eq!(tokens.len(), 8 * lines + 4);
            took
        },
    );
    scaling_support::assert_grows_at_most("a long line", (20_000, 200_000), TEN_TIMES, |length| {
        let line = format!("a: {}", "x".repeat(length));
        let (took, tokens) = scaling_support::timed(|| scanned(&line));
        assert_eq!(tokens.len(), 8);
        took
    });
}

#[test]
fn ten_thousand_nested_flow_collections_scan_without_recursion() {
    const LEVELS: usize = 10_000;
    let text = format!("{}{}", "[".repeat(LEVELS), "]".repeat(LEVELS));
    let tokens = scanned(&text);
    assert_eq!(tokens.len(), 2 * LEVELS + 2);
    assert!(matches!(tokens[LEVELS].kind, TokenKind::FlowSequenceStart));
    assert!(matches!(
        tokens[LEVELS + 1].kind,
        TokenKind::FlowSequenceEnd
    ));
    assert_eq!(mark_of(tokens[2 * LEVELS].end), [20_000, 0, 20_000]);
}

/// The check of a scan refused at the key: "mapping values are not allowed here", at `at` of
/// the text's length.
fn refused_at(at: fn(u64) -> [u64; 3]) -> impl Fn(usize, Result<Vec<Token>, YamlError>) {
    move |length, outcome| match outcome {
        Ok(tokens) => panic!("{length}: {} tokens", tokens.len()),
        Err(error) => {
            let length = u64::try_from(length).expect("a small length");
            assert_eq!(
                (error.problem.as_deref(), problem_mark(&error)),
                (
                    Some("mapping values are not allowed here"),
                    Some(at(length))
                ),
                "{length}: {}",
                described_error(&error)
            );
        }
    }
}

/// No quadratic `peek` or `prefix`: a megabyte of short lines, and lines of 100,000 characters,
/// each scanned in time that grows linearly from a tenth of the text.
#[test]
fn a_megabyte_of_lines_and_lines_of_100k_characters_scan_in_linear_time() {
    // `k0: v0` lines up to `bytes`: their count, and the text.
    let lines_of = |bytes: usize| {
        let mut document = String::new();
        let mut line = 0;
        while document.len() < bytes {
            let _ = writeln!(document, "k{line}: v{line}");
            line += 1;
        }
        (line, document)
    };
    assert_eq!(lines_of(1_000_000).0, 68_148);
    scaling_support::assert_grows_at_most(
        "a megabyte of lines",
        (100_000, 1_000_000),
        TEN_TIMES,
        |bytes| {
            let (lines, document) = lines_of(bytes);
            let (took, tokens) = scaling_support::timed(|| scanned(&document));
            // Key, scalar, value and scalar a line, as Python counts them (272,596 for the
            // megabyte).
            assert_eq!(tokens.len(), 4 * lines + 4);
            took
        },
    );

    let long = 100_000;
    // `text(length)` scanned at `long / 10` and `long` characters, its outcome checked by
    // `check(length, outcome)`.
    let grows = |what: &str,
                 text: &dyn Fn(usize) -> String,
                 check: &dyn Fn(usize, Result<Vec<Token>, YamlError>)| {
        scaling_support::assert_grows_at_most(what, (long / 10, long), TEN_TIMES, |length| {
            let text = text(length);
            let (took, outcome) = scaling_support::timed(|| scan(&text));
            check(length, outcome);
            took
        });
    };
    let value_of = |outcome: Result<Vec<Token>, YamlError>| match outcome
        .map(|tokens| tokens.into_iter().nth(5))
    {
        Ok(Some(Token {
            kind: TokenKind::Scalar { value, .. },
            ..
        })) => value,
        other => panic!(
            "the value is {:?}",
            other.map(|token| token.map(|t| token_line(&t)))
        ),
    };
    grows(
        "a plain key",
        &|length| format!("{}: v", "k".repeat(length)),
        &refused_at(|length| [length, 0, length]),
    );
    grows(
        "a quoted key",
        &|length| format!("\"{}\": v", "k".repeat(length)),
        &refused_at(|length| [length + 2, 0, length + 2]),
    );
    grows(
        "a plain value",
        &|length| format!("k: {}", "v".repeat(length)),
        &|length, outcome| assert_eq!(value_of(outcome).len(), length),
    );
    grows(
        "a value of words",
        &|length| format!("k: {}", "v ".repeat(length / 2)),
        &|length, outcome| assert_eq!(value_of(outcome).len(), length - 1),
    );
    grows(
        "a flow of items",
        &|length| format!("[{}]", "v, ".repeat(length / 3)),
        &|length, outcome| {
            // 33,333 items for 100,000 characters (Python's 66,004 tokens for 33,000).
            assert_eq!(
                outcome.map(|tokens| tokens.len()).ok(),
                Some(2 * (length / 3) + 4)
            );
        },
    );
}
