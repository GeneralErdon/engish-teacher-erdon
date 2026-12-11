//! The learning folder's request bodies are accepted, normalized or refused exactly as the Python
//! api does: `PUT /v1/notebook` ([`NotebookSettings`]), `POST /v1/notebook/requests`
//! ([`MaterialRequest`]), `PUT /v1/library/file` ([`FileWrite`]), `POST /v1/library/folders`
//! ([`NewFolder`]), `POST /v1/library/check` ([`CheckRequest`]) and `POST /v1/library/move`
//! ([`MoveRequest`]).
//!
//! The cases are `tests/golden/learning.json`, recorded by `tests/golden/record_learning.py`
//! through pydantic as the Python api's web framework runs it:
//! `validate_python(body, from_attributes=True)`, which is lax. Each case gives a JSON body and
//! either `ok`, the validated body as pydantic writes it, or `errors`, the 422 issues with `loc`
//! relative to the body, in pydantic's order: the fields in the model's order, then the extra keys
//! in the body's order. A string longer than 1000 characters is kept as
//! `{"$parts": [[piece, count], ...]}`, written out here before use.
//!
//! The `stripped` part gives, as `[first, last]` ranges, the code points each strip removes,
//! found by trying every one.
//!
//! What pydantic decides that a naive reading would not:
//! - the folder is stripped by Python's `str.strip()` (its `_blank_is_none`), which also removes
//!   the information separators U+001C to U+001F; the request's text by pydantic-core's
//!   `strip_whitespace`, which keeps them;
//! - lengths count code points: neither bytes nor UTF-16 units nor graphemes;
//! - paths and the file's text and version are never stripped, and a version has no bound;
//! - no number or boolean is taken for a string;
//! - `version` must be sent, even as `null`.
//!
//! The `lone_surrogates` part holds bodies with a lone surrogate (`"\ud800"`), which `json.loads`
//! keeps in a `str` and a Rust `String` cannot hold. pydantic refuses one (`string_unicode`) in
//! every constrained string and in the flag. Each case's input is the body as `vt-api`'s
//! `http/body.rs` hands it to the validators, `{}` at each place that held one (`surrogates`), and
//! the api renames a refusal at such a place `string_unicode`, but for an extra field. A plain
//! `str` takes a lone surrogate in pydantic (`FileWrite::version`), where the route is ruled to
//! answer 422: no case holds one there.

use std::fmt::Debug;

use serde::Serialize;
use serde_json::{Value, json};
use vt_contracts::library::{
    CheckRequest, FILE_TEXT_MAX, FileWrite, LIBRARY_PATH_MAX, MoveRequest, NewFolder,
};
use vt_contracts::notebook::{MaterialRequest, NotebookSettings};
use vt_contracts::validate::{FromJson, Issue, Loc};

const GOLDEN: &str = include_str!("golden/learning.json");

/// The bodies with a `FromJson`, as named in the golden's `bodies` and `lone_surrogates`.
const BODIES: [&str; 6] = [
    "NotebookSettings",
    "MaterialRequest",
    "FileWrite",
    "NewFolder",
    "CheckRequest",
    "MoveRequest",
];

/// The key of a string the golden keeps in parts.
const PARTS: &str = "$parts";

fn part(name: &str) -> serde_json::Map<String, Value> {
    let golden: Value =
        serde_json::from_str(GOLDEN).expect("tests/golden/learning.json is a JSON object");
    golden[name]
        .as_object()
        .unwrap_or_else(|| panic!("the golden has a {name} part"))
        .clone()
}

/// `value` with each `{"$parts": [[piece, count], ...]}` written out as its string.
fn expanded(value: &Value) -> Value {
    match value {
        Value::Object(map) if map.len() == 1 && map.contains_key(PARTS) => {
            let parts = map[PARTS].as_array().expect("$parts is a list");
            let text: String = parts
                .iter()
                .map(|part| {
                    let piece = part[0].as_str().expect("a piece is a string");
                    let count = part[1].as_u64().expect("a count is a number");
                    piece.repeat(usize::try_from(count).expect("a count that fits"))
                })
                .collect();
            Value::String(text)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), expanded(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(expanded).collect()),
        other => other.clone(),
    }
}

/// The issue the api reports where the body held a lone surrogate: the validators saw `{}` there,
/// and refused it at that place.
fn as_the_api_reports(issue: Issue, surrogates: &[Vec<Loc>]) -> Issue {
    if issue.kind != "extra_forbidden" && surrogates.contains(&issue.loc) {
        Issue::new(
            issue.loc,
            "string_unicode",
            "Input should be a valid string, unable to parse raw data as a unicode string",
        )
    } else {
        issue
    }
}

/// What `T::from_json` makes of `input`, as JSON: the body, or the issues.
fn outcome<T: FromJson + Serialize>(
    input: &Value,
    surrogates: &[Vec<Loc>],
) -> Result<Value, Value> {
    match T::from_json(input) {
        Ok(body) => Ok(serde_json::to_value(&body).expect("a valid body serializes")),
        Err(issues) => {
            let issues: Vec<Issue> = issues
                .into_iter()
                .map(|issue| as_the_api_reports(issue, surrogates))
                .collect();
            Err(serde_json::to_value(&issues).expect("issues serialize"))
        }
    }
}

fn shorten(value: &Value) -> String {
    const LIMIT: usize = 300;
    let text = value.to_string();
    if text.chars().count() <= LIMIT {
        text
    } else {
        format!(
            "{}… ({} characters)",
            text.chars().take(LIMIT).collect::<String>(),
            text.chars().count()
        )
    }
}

fn describe(outcome: &Result<Value, Value>) -> String {
    match outcome {
        Ok(body) => format!("ok {}", shorten(body)),
        Err(issues) => format!("errors {}", shorten(issues)),
    }
}

/// Runs every case recorded for `body` in the golden's `part` through `T::from_json`; returns
/// how many there were, and each difference.
fn differences<T: FromJson + Serialize>(part_name: &str, body: &str) -> (usize, Vec<String>) {
    let golden = part(part_name);
    let cases = golden[body]
        .as_array()
        .unwrap_or_else(|| panic!("no {part_name} cases for {body}"));
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().expect("a case has a name");
        let input = expanded(&case["input"]);
        let surrogates: Vec<Vec<Loc>> = case
            .get("surrogates")
            .map(|places| serde_json::from_value(places.clone()).expect("places are locations"))
            .unwrap_or_default();
        let expected = match (case.get("ok"), case.get("errors")) {
            (Some(ok), None) => Ok(expanded(ok)),
            (None, Some(errors)) => Err(errors.clone()),
            _ => panic!("{body} / {name}: a case has either ok or errors"),
        };
        let actual = outcome::<T>(&input, &surrogates);
        if actual != expected {
            failures.push(format!(
                "{part_name}.{body} / {name}\n  input:    {}\n  expected: {}\n  actual:   {}",
                shorten(&input),
                describe(&expected),
                describe(&actual)
            ));
        }
    }
    (cases.len(), failures)
}

fn matches_pydantic<T: FromJson + Serialize>(body: &str) {
    let (count, failures) = differences::<T>("bodies", body);
    assert!(
        failures.is_empty(),
        "{} of {count} {body} cases differ from pydantic:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn notebook_settings_are_validated_as_pydantic_does() {
    matches_pydantic::<NotebookSettings>("NotebookSettings");
}

#[test]
fn a_material_request_is_validated_as_pydantic_does() {
    matches_pydantic::<MaterialRequest>("MaterialRequest");
}

#[test]
fn a_file_write_is_validated_as_pydantic_does() {
    matches_pydantic::<FileWrite>("FileWrite");
}

#[test]
fn a_new_folder_is_validated_as_pydantic_does() {
    matches_pydantic::<NewFolder>("NewFolder");
}

#[test]
fn a_check_request_is_validated_as_pydantic_does() {
    matches_pydantic::<CheckRequest>("CheckRequest");
}

#[test]
fn a_move_request_is_validated_as_pydantic_does() {
    matches_pydantic::<MoveRequest>("MoveRequest");
}

#[test]
fn lone_surrogates_are_refused_where_pydantic_refuses_them() {
    let checks = [
        differences::<NotebookSettings>("lone_surrogates", "NotebookSettings"),
        differences::<MaterialRequest>("lone_surrogates", "MaterialRequest"),
        differences::<FileWrite>("lone_surrogates", "FileWrite"),
        differences::<NewFolder>("lone_surrogates", "NewFolder"),
        differences::<CheckRequest>("lone_surrogates", "CheckRequest"),
        differences::<MoveRequest>("lone_surrogates", "MoveRequest"),
    ];

    let count: usize = checks.iter().map(|(count, _)| count).sum();
    let failures: Vec<String> = checks.into_iter().flat_map(|(_, found)| found).collect();
    assert!(
        failures.is_empty(),
        "{} of {count} cases differ from pydantic:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn every_recorded_learning_body_is_tested() {
    let mut tested: Vec<String> = BODIES.iter().map(|body| (*body).to_owned()).collect();
    tested.sort_unstable();
    for part_name in ["bodies", "lone_surrogates"] {
        let mut recorded: Vec<String> = part(part_name).keys().cloned().collect();
        recorded.sort_unstable();
        assert_eq!(recorded, tested, "the golden's {part_name}");
    }
}

/// The code points the golden's `stripped` part gives for `field`.
fn stripped_by(field: &str) -> Vec<char> {
    let ranges: Vec<(u32, u32)> =
        serde_json::from_value(part("stripped")[field].clone()).expect("[first, last] ranges");
    ranges
        .into_iter()
        .flat_map(|(first, last)| first..=last)
        .map(|point| char::from_u32(point).expect("a code point"))
        .collect()
}

/// The code points `strip` removes from the ends of `<c>x`, trying every one.
fn stripped_here(strip: impl Fn(String) -> String) -> Vec<char> {
    (0..=u32::from(char::MAX))
        .filter_map(char::from_u32)
        .filter(|&point| strip(format!("{point}x")) == "x")
        .collect()
}

/// Every code point, not only the white space the cases name: the folder is stripped as Python's
/// `str.strip()` strips, the request's text as pydantic-core's `strip_whitespace` does.
#[test]
fn every_code_point_is_stripped_as_pydantic_strips_it() {
    let folder = stripped_here(|text| {
        NotebookSettings::from_json(&json!({ "folder": text }))
            .expect("a valid folder")
            .folder
            .expect("not blank")
    });
    let text = stripped_here(|text| {
        MaterialRequest::from_json(&json!({ "text": text }))
            .expect("a valid text")
            .text
    });

    assert_eq!(folder, stripped_by("folder"), "the folder");
    assert_eq!(text, stripped_by("text"), "the request's text");
}

// ---------------------------------------------------------------- the Python api's tests

fn issue(field: &str, kind: &str, msg: &str) -> Issue {
    Issue::new(vec![Loc::from(field)], kind, msg)
}

fn too_long(field: &str, max: usize) -> Issue {
    issue(
        field,
        "string_too_long",
        &format!("String should have at most {max} characters"),
    )
}

fn too_short(field: &str) -> Issue {
    issue(
        field,
        "string_too_short",
        "String should have at least 1 character",
    )
}

fn not_a_string(field: &str) -> Issue {
    issue(field, "string_type", "Input should be a valid string")
}

fn missing(field: &str) -> Issue {
    issue(field, "missing", "Field required")
}

fn extra(field: &str) -> Issue {
    issue(field, "extra_forbidden", "Extra inputs are not permitted")
}

fn settings(body: &Value) -> Result<NotebookSettings, Vec<Issue>> {
    NotebookSettings::from_json(body)
}

fn folder_of(folder: &str) -> Option<String> {
    settings(&json!({ "folder": folder }))
        .expect("a valid folder")
        .folder
}

fn request(body: &Value) -> Result<MaterialRequest, Vec<Issue>> {
    MaterialRequest::from_json(body)
}

fn text_of(text: &str) -> String {
    request(&json!({ "text": text }))
        .expect("a valid text")
        .text
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("a JSON body")
}

/// `test_notebook.py::test_notebook_settings_strip_and_bound`.
#[test]
fn notebook_settings_strip_and_bound() {
    let longest = format!("/{}", "a".repeat(1023));

    assert_eq!(folder_of("  /a  "), Some("/a".to_owned()));
    // An empty field means the environment's.
    assert_eq!(folder_of(""), None);
    assert_eq!(folder_of(&longest), Some(longest.clone()));
    assert_eq!(
        settings(&json!({ "folder": format!("{longest}a") })),
        Err(vec![too_long("folder", 1024)])
    );
    assert_eq!(
        settings(&json!({"folder": "/a", "auto_material": false, "extra": 1})),
        Err(vec![extra("extra")])
    );
}

/// `test_notebook.py::test_notebook_settings_default_to_the_environment_and_only_what_is_asked`:
/// `folder` null means `VT_NOTES_DIR`, and automatic material is off until switched on.
#[test]
fn notebook_settings_default_to_the_environment_and_only_what_is_asked() {
    assert_eq!(
        settings(&json!({})),
        Ok(NotebookSettings {
            folder: None,
            auto_material: false,
        })
    );
    assert_eq!(
        settings(&json!({"folder": null, "auto_material": true})),
        Ok(NotebookSettings {
            folder: None,
            auto_material: true,
        })
    );
}

/// `test_notebook.py::test_a_folder_of_only_whitespace_means_the_environment`: a cleared field
/// that kept a stray space is still a cleared field, not a folder named " ".
#[test]
fn a_folder_of_only_whitespace_means_the_environment() {
    for blank in ["   ", "\t", " \n "] {
        assert_eq!(folder_of(blank), None, "{blank:?}");
    }
}

/// `test_notebook.py::test_the_folder_bound_counts_after_trimming`.
#[test]
fn the_folder_bound_counts_after_trimming() {
    let folder = format!("/{}", "a".repeat(1023));

    assert_eq!(folder_of(&format!("  {folder}  ")), Some(folder));
}

/// `test_notebook.py::test_the_settings_body_reads_from_json_as_the_route_will`: a cleared field
/// may arrive as `""`, `"  "` or `null`.
#[test]
fn the_settings_body_reads_from_json_as_the_route_will() {
    for body in [
        r#"{"folder": ""}"#,
        r#"{"folder": "   "}"#,
        r#"{"folder": null}"#,
        "{}",
    ] {
        let read = settings(&parsed(body)).expect("a valid body");
        assert_eq!(read.folder, None, "{body}");
    }

    let saved = settings(&parsed(
        r#"{"folder": " /srv/notes ", "auto_material": true}"#,
    ))
    .expect("a valid body");

    assert_eq!(
        (saved.folder.as_deref(), saved.auto_material),
        (Some("/srv/notes"), true)
    );
}

/// `test_notebook.py::test_a_folder_that_is_not_text_is_refused`: never coerced into a path such
/// as "5" or "True".
#[test]
fn a_folder_that_is_not_text_is_refused() {
    for folder in [json!(5), json!(true), json!(["/a"]), json!({"path": "/a"})] {
        assert_eq!(
            settings(&json!({ "folder": folder })),
            Err(vec![not_a_string("folder")]),
            "{folder}"
        );
    }
}

/// `test_notebook.py::test_the_folder_bound_counts_characters_not_bytes`: a Spanish learner's
/// folder takes two bytes per accent.
#[test]
fn the_folder_bound_counts_characters_not_bytes() {
    let folder = format!("/{}", "é".repeat(1023));

    assert_eq!(folder_of(&folder), Some(folder.clone()));
    assert_eq!(
        settings(&json!({ "folder": format!("{folder}é") })),
        Err(vec![too_long("folder", 1024)])
    );
}

/// `test_notebook.py::test_the_folder_keeps_its_inner_spaces`: "My notes" is a folder name.
#[test]
fn the_folder_keeps_its_inner_spaces() {
    assert_eq!(
        folder_of(" /home/learner/My notes "),
        Some("/home/learner/My notes".to_owned())
    );
}

/// The folder goes through Python's `str.strip()`, the request's text through pydantic-core's
/// `strip_whitespace`: only the first removes the information separators U+001C to U+001F.
#[test]
fn the_folder_is_stripped_as_python_and_the_request_as_pydantic_core() {
    assert_eq!(folder_of("\u{1c}/a\u{1f}"), Some("/a".to_owned()));
    assert_eq!(folder_of("\u{1c}\u{1d}\u{1e}\u{1f}"), None);
    assert_eq!(folder_of("\u{3000}/a\u{a0}"), Some("/a".to_owned()));

    assert_eq!(text_of("\u{1c}x\u{1f}"), "\u{1c}x\u{1f}");
    assert_eq!(text_of("\u{3000}x\u{a0}"), "x");
    assert_eq!(
        request(&json!({ "text": format!("\u{1c}{}", "x".repeat(500)) })),
        Err(vec![too_long("text", 500)])
    );
}

/// `test_notebook.py::test_material_request_is_trimmed_and_bounded`.
#[test]
fn material_request_is_trimmed_and_bounded() {
    assert_eq!(text_of("  x "), "x");
    assert_eq!(text_of(&"x".repeat(500)), "x".repeat(500));

    assert_eq!(request(&json!({"text": ""})), Err(vec![too_short("text")]));
    assert_eq!(
        request(&json!({"text": "   "})),
        Err(vec![too_short("text")])
    );
    assert_eq!(
        request(&json!({ "text": "x".repeat(501) })),
        Err(vec![too_long("text", 500)])
    );
}

/// `test_notebook.py::test_the_request_bound_counts_after_trimming`.
#[test]
fn the_request_bound_counts_after_trimming() {
    assert_eq!(
        text_of(&format!("  {}\n", "x".repeat(500))),
        "x".repeat(500)
    );
}

/// `test_notebook.py::test_the_request_keeps_the_learners_words_inside`: only the ends are
/// trimmed, lines and spaces inside stay.
#[test]
fn the_request_keeps_the_learners_words_inside() {
    assert_eq!(
        text_of("  Ejercicios de phrasal verbs\n  con 'get'  "),
        "Ejercicios de phrasal verbs\n  con 'get'"
    );
}

/// `test_notebook.py::test_the_request_bound_counts_characters_not_bytes`.
#[test]
fn the_request_bound_counts_characters_not_bytes() {
    assert_eq!(text_of(&"ñ".repeat(500)), "ñ".repeat(500));
    assert_eq!(
        request(&json!({ "text": "ñ".repeat(501) })),
        Err(vec![too_long("text", 500)])
    );
}

/// `test_notebook.py::test_the_request_reads_from_json_as_the_route_will`.
#[test]
fn the_request_reads_from_json_as_the_route_will() {
    assert_eq!(
        request(&parsed(r#"{"text": " A guide to the past simple "}"#)),
        Ok(MaterialRequest {
            text: "A guide to the past simple".to_owned(),
        })
    );
    assert_eq!(
        request(&parsed(r#"{"text": " \n\t "}"#)),
        Err(vec![too_short("text")])
    );
}

/// `test_notebook.py::test_material_request_needs_its_text_and_nothing_else`.
#[test]
fn material_request_needs_its_text_and_nothing_else() {
    assert_eq!(request(&json!({})), Err(vec![missing("text")]));
    assert_eq!(
        request(&json!({"text": null})),
        Err(vec![not_a_string("text")])
    );
    assert_eq!(
        request(&json!({"text": 42})),
        Err(vec![not_a_string("text")])
    );
    assert_eq!(
        request(&json!({"text": "Exercises on phrasal verbs", "extra": 1})),
        Err(vec![extra("extra")])
    );
}

/// `test_notebook.py::test_request_bodies_refuse_misspelt_fields`: a misspelt field fails
/// instead of vanishing.
#[test]
fn request_bodies_refuse_misspelt_fields() {
    assert_eq!(
        settings(&json!({"Folder": "/a"})),
        Err(vec![extra("Folder")])
    );
    assert_eq!(
        request(&json!({"Text": "x"})),
        Err(vec![missing("text"), extra("Text")])
    );
}

fn refuses_an_extra_field<T: FromJson + Debug>(body: &Value) {
    let mut with_extra = body.clone();
    with_extra["extra"] = json!(1);

    assert!(T::from_json(body).is_ok(), "{body} is valid");
    assert_eq!(
        T::from_json(&with_extra).expect_err("an extra field is refused"),
        vec![extra("extra")],
        "{with_extra}"
    );
}

/// `test_library.py::test_request_bodies_refuse_unknown_fields`, and the notebook's bodies.
#[test]
fn request_bodies_refuse_unknown_fields() {
    refuses_an_extra_field::<FileWrite>(
        &json!({"path": "notes/a.md", "text": "Hello", "version": "5-7"}),
    );
    refuses_an_extra_field::<NewFolder>(&json!({"path": "notes"}));
    refuses_an_extra_field::<MoveRequest>(&json!({"source": "notes/a.md", "target": "notes/b.md"}));
    refuses_an_extra_field::<CheckRequest>(&json!({"path": "exercises/past-simple-irregular.md"}));
    refuses_an_extra_field::<NotebookSettings>(&json!({"folder": "/a"}));
    refuses_an_extra_field::<MaterialRequest>(&json!({"text": "A guide"}));
}

fn write(body: &Value) -> Result<FileWrite, Vec<Issue>> {
    FileWrite::from_json(body)
}

/// `test_library.py::test_file_write_text_is_at_most_a_million_characters`: characters, not
/// bytes, as a Spanish note takes two bytes per accent.
#[test]
fn file_write_text_is_at_most_a_million_characters() {
    for letter in ["a", "é"] {
        let text = letter.repeat(1_000_000);
        let written = write(&json!({"path": "a.md", "text": text, "version": null}))
            .expect("a million characters are valid");
        assert_eq!(written.text.chars().count(), 1_000_000, "{letter}");
    }

    assert_eq!(
        write(&json!({"path": "a.md", "text": "a".repeat(1_000_001), "version": null})),
        Err(vec![too_long("text", 1_000_000)])
    );
}

/// `test_library.py::test_file_write_text_may_be_empty`: a new note is created empty.
#[test]
fn file_write_text_may_be_empty() {
    assert_eq!(
        write(&json!({"path": "notes/new.md", "text": "", "version": null})),
        Ok(FileWrite {
            path: "notes/new.md".to_owned(),
            text: String::new(),
            version: None,
        })
    );
}

/// `test_library.py::test_file_write_path_is_1_to_1024_characters`.
#[test]
fn file_write_path_is_1_to_1024_characters() {
    let path = format!("{}.md", "a".repeat(1021));

    assert_eq!(
        write(&json!({"path": path, "text": "", "version": null}))
            .expect("1024 characters are valid")
            .path,
        path
    );
    assert_eq!(
        write(&json!({"path": "", "text": "", "version": null})),
        Err(vec![too_short("path")])
    );
    assert_eq!(
        write(&json!({"path": format!("{path}x"), "text": "", "version": null})),
        Err(vec![too_long("path", 1024)])
    );
}

/// `test_library.py::test_file_write_carries_the_version_it_was_based_on`: `null` means "create,
/// only if absent"; the field is always sent, so the UI must choose.
#[test]
fn file_write_carries_the_version_it_was_based_on() {
    assert_eq!(
        write(&parsed(
            r#"{"path": "notes/a.md", "text": "x", "version": null}"#
        ))
        .expect("a valid body")
        .version,
        None
    );
    assert_eq!(
        write(&parsed(
            r#"{"path": "notes/a.md", "text": "x", "version": "5-7"}"#
        ))
        .expect("a valid body")
        .version
        .as_deref(),
        Some("5-7")
    );

    assert_eq!(
        write(&json!({"path": "notes/a.md", "text": "x"})),
        Err(vec![missing("version")])
    );
}

/// `test_library.py::test_move_request_names_its_ends_source_and_target`: the spec's `{from,
/// to}` is `source` and `target`, as `from` is a Python keyword.
#[test]
fn move_request_names_its_ends_source_and_target() {
    let moved = MoveRequest::from_json(&parsed(
        r#"{"source": "notes/a.md", "target": "notes/b.md"}"#,
    ))
    .expect("a valid body");

    assert_eq!(
        (moved.source.as_str(), moved.target.as_str()),
        ("notes/a.md", "notes/b.md")
    );
    assert_eq!(
        MoveRequest::from_json(&json!({"from": "notes/a.md", "to": "notes/b.md"})),
        Err(vec![
            missing("source"),
            missing("target"),
            extra("from"),
            extra("to"),
        ])
    );
}

fn the_path_is_1_to_1024_characters<T: FromJson + Serialize + Debug>(body: &Value, field: &str) {
    let longest = format!("{}.md", "a".repeat(LIBRARY_PATH_MAX - 3));
    let with = |value: &str| {
        let mut changed = body.clone();
        changed[field] = json!(value);
        changed
    };

    let read = T::from_json(&with(&longest)).expect("1024 characters are valid");
    assert_eq!(
        serde_json::to_value(&read).expect("a body serializes")[field],
        json!(longest),
        "{field}"
    );
    assert_eq!(
        T::from_json(&with("")).expect_err("an empty path is refused"),
        vec![too_short(field)]
    );
    assert_eq!(
        T::from_json(&with(&format!("{longest}x"))).expect_err("1025 characters are refused"),
        vec![too_long(field, 1024)]
    );
}

/// `test_library.py::test_every_path_in_a_body_is_1_to_1024_characters`: the library's own
/// limit, so a long path is refused before any of its rules run.
#[test]
fn every_path_in_a_body_is_1_to_1024_characters() {
    the_path_is_1_to_1024_characters::<FileWrite>(
        &json!({"path": "a.md", "text": "", "version": null}),
        "path",
    );
    the_path_is_1_to_1024_characters::<NewFolder>(&json!({"path": "notes"}), "path");
    the_path_is_1_to_1024_characters::<MoveRequest>(
        &json!({"source": "notes/a.md", "target": "notes/b.md"}),
        "source",
    );
    the_path_is_1_to_1024_characters::<MoveRequest>(
        &json!({"source": "notes/a.md", "target": "notes/b.md"}),
        "target",
    );
    the_path_is_1_to_1024_characters::<CheckRequest>(&json!({"path": "exercises/a.md"}), "path");
}

/// `test_library.py::test_a_body_field_must_be_text`.
#[test]
fn a_body_field_must_be_text() {
    assert_eq!(
        write(&json!({"path": null, "text": "", "version": null})),
        Err(vec![not_a_string("path")])
    );
    assert_eq!(
        write(&json!({"path": "a.md", "text": null, "version": null})),
        Err(vec![not_a_string("text")])
    );
    assert_eq!(
        NewFolder::from_json(&json!({"path": null})),
        Err(vec![not_a_string("path")])
    );
    assert_eq!(
        MoveRequest::from_json(&json!({"source": "a.md", "target": null})),
        Err(vec![not_a_string("target")])
    );
    assert_eq!(
        CheckRequest::from_json(&json!({"path": 5})),
        Err(vec![not_a_string("path")])
    );
}

/// `test_library.py::test_the_limits_are_published`.
#[test]
fn the_limits_are_published() {
    assert_eq!(FILE_TEXT_MAX, 1_000_000);
    assert_eq!(LIBRARY_PATH_MAX, 1024);
}
