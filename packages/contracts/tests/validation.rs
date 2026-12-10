//! Request bodies are accepted, normalized or refused exactly as the Python api does.
//!
//! The cases are `tests/golden/validation.json`, recorded by `tests/golden/record_validation.py`
//! through pydantic as the Python api's web framework runs it:
//! `validate_python(body, from_attributes=True)`, which is
//! lax (a boolean field takes `"yes"` or `1`) and refuses a body that is not an object with
//! `model_attributes_type`. Each case gives a JSON body and either `ok`, the validated body as
//! pydantic writes it, or `errors`, the 422 issues with `loc` relative to the body, in
//! pydantic's order.
//!
//! The order of `extra_forbidden` issues follows the body's keys as sent, so the input must
//! keep its key order when parsed (`serde_json`'s `preserve_order`).

use serde::Serialize;
use serde_json::Value;
use vt_contracts::validate::{FromJson, Issue, Loc};
use vt_contracts::{learner, llm};

const GOLDEN: &str = include_str!("golden/validation.json");

/// The bodies with a `FromJson` in this milestone, as named in validation.json.
const BODIES: [&str; 6] = [
    "LearnerProfile",
    "ProviderCreate",
    "ProviderUpdate",
    "ProviderConnection",
    "TaskInput",
    "TaskTestRequest",
];

fn golden() -> serde_json::Map<String, Value> {
    serde_json::from_str(GOLDEN).expect("tests/golden/validation.json is a JSON object")
}

/// What `T::from_json` makes of `input`, as JSON: the body, or the issues.
fn outcome<T: FromJson + Serialize>(input: &Value) -> Result<Value, Value> {
    match T::from_json(input) {
        Ok(body) => Ok(serde_json::to_value(&body).expect("a valid body serializes")),
        Err(issues) => Err(serde_json::to_value(&issues).expect("issues serialize")),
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

/// Runs every case recorded for `body` through `T::from_json` and reports each difference.
fn matches_pydantic<T: FromJson + Serialize>(body: &str) {
    let golden = golden();
    let cases = golden[body]
        .as_array()
        .unwrap_or_else(|| panic!("no cases for {body}"));
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().expect("a case has a name");
        let input = &case["input"];
        let expected = match (case.get("ok"), case.get("errors")) {
            (Some(ok), None) => Ok(ok.clone()),
            (None, Some(errors)) => Err(errors.clone()),
            _ => panic!("{body} / {name}: a case has either ok or errors"),
        };
        let actual = outcome::<T>(input);
        if actual != expected {
            failures.push(format!(
                "{body} / {name}\n  input:    {}\n  expected: {}\n  actual:   {}",
                shorten(input),
                describe(&expected),
                describe(&actual)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} {body} cases differ from pydantic:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}

#[test]
fn learner_profile_is_validated_as_pydantic_does() {
    matches_pydantic::<learner::LearnerProfile>("LearnerProfile");
}

#[test]
fn provider_create_is_validated_as_pydantic_does() {
    matches_pydantic::<llm::ProviderCreate>("ProviderCreate");
}

#[test]
fn provider_update_is_validated_as_pydantic_does() {
    matches_pydantic::<llm::ProviderUpdate>("ProviderUpdate");
}

#[test]
fn provider_connection_is_validated_as_pydantic_does() {
    matches_pydantic::<llm::ProviderConnection>("ProviderConnection");
}

#[test]
fn task_input_is_validated_as_pydantic_does() {
    matches_pydantic::<llm::TaskInput>("TaskInput");
}

#[test]
fn task_test_request_is_validated_as_pydantic_does() {
    matches_pydantic::<llm::TaskTestRequest>("TaskTestRequest");
}

#[test]
fn every_recorded_body_is_tested() {
    let mut recorded: Vec<String> = golden().keys().cloned().collect();
    recorded.sort_unstable();
    let mut tested: Vec<String> = BODIES.iter().map(|body| (*body).to_owned()).collect();
    tested.sort_unstable();
    assert_eq!(recorded, tested);
}

/// pydantic's error shape: `loc` (keys as strings, list indexes as integers), `msg`, then
/// `type`, and nothing else (never the input, which may hold an API key).
#[test]
fn an_issue_is_written_as_pydantic_reports_it() {
    let issue = Issue {
        loc: vec![
            Loc::Key("body".to_owned()),
            Loc::Key("items".to_owned()),
            Loc::Index(0),
        ],
        msg: "Field required".to_owned(),
        kind: "missing".to_owned(),
    };
    assert_eq!(
        serde_json::to_string(&issue).expect("serializes"),
        r#"{"loc":["body","items",0],"msg":"Field required","type":"missing"}"#
    );
    let model_level = Issue {
        loc: vec![],
        msg: "Value error, x".to_owned(),
        kind: "value_error".to_owned(),
    };
    assert_eq!(
        serde_json::to_string(&[model_level]).expect("serializes"),
        r#"[{"loc":[],"msg":"Value error, x","type":"value_error"}]"#
    );
}
