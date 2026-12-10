//! The golden samples and the Rust enums agree with the committed API contract,
//! `apps/desktop/openapi.json`, from which the UI's types are generated.
//!
//! A sample named `X` in `tests/golden/samples.json` must validate against
//! `#/components/schemas/X`, with every `$ref` resolved in the whole document and the `format`s
//! checked. `serde_shapes.rs` proves the Rust types write exactly these samples.

use std::collections::BTreeSet;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use vt_contracts::{health, learner, library, llm, local, notebook, speech, ws};

const DOCUMENT: &str = include_str!("../../../apps/desktop/openapi.json");
const SAMPLES: &str = include_str!("golden/samples.json");
const VALIDATION: &str = include_str!("golden/validation.json");

/// Components that have no samples of their own, and where their values are sampled instead.
const COVERED_ELSEWHERE: &[(&str, &str)] = &[
    (
        "HTTPValidationError",
        "FastAPI's default 422 body, documented on some routes; the api answers a \
         `ValidationProblem` there, which must validate against it",
    ),
    (
        "ValidationError",
        "an item of `HTTPValidationError`: every `ValidationIssue` validates",
    ),
    ("JsonValue", "the values of `LibraryFile.properties`"),
    (
        "_LibraryPath",
        "the paths of `FileWrite`, `NewFolder`, `MoveRequest` and `CheckRequest`",
    ),
];

fn document() -> Value {
    serde_json::from_str(DOCUMENT).expect("apps/desktop/openapi.json is JSON")
}

fn samples() -> serde_json::Map<String, Value> {
    serde_json::from_str(SAMPLES).expect("tests/golden/samples.json is a JSON object")
}

fn component_names(document: &Value) -> BTreeSet<String> {
    document["components"]["schemas"]
        .as_object()
        .expect("the document has components")
        .keys()
        .cloned()
        .collect()
}

/// A validator for `#/components/schemas/<name>`, resolving `$ref`s against the document.
fn validator(document: &Value, name: &str) -> jsonschema::Validator {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": format!("#/components/schemas/{name}"),
        "components": document["components"].clone(),
    });
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap_or_else(|error| panic!("{name}: the schema does not compile: {error}"))
}

/// Every reason `value` does not validate against the component `name`, one line each.
fn violations(document: &Value, name: &str, values: &[&Value], label: &str) -> Vec<String> {
    let validator = validator(document, name);
    let mut lines = Vec::new();
    for (index, value) in values.iter().enumerate() {
        for error in validator.iter_errors(*value) {
            lines.push(format!(
                "{label}[{index}] vs {name}, at {:?}: {error}",
                error.instance_path().to_string()
            ));
        }
    }
    lines
}

fn list(value: &Value) -> Vec<&Value> {
    value.as_array().expect("a JSON array").iter().collect()
}

/// The value of `key` in every sample of `model`.
fn field<'a>(
    samples: &'a serde_json::Map<String, Value>,
    model: &str,
    key: &str,
) -> Vec<&'a Value> {
    list(&samples[model])
        .into_iter()
        .map(|sample| &sample[key])
        .collect()
}

#[test]
fn every_sample_validates_against_its_component() {
    let document = document();
    let components = component_names(&document);
    let mut failures = Vec::new();
    for (name, values) in &samples() {
        if components.contains(name) {
            failures.extend(violations(&document, name, &list(values), name));
        } else {
            failures.push(format!(
                "{name}: sampled, but the document has no such component"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_component_is_sampled_or_covered_elsewhere() {
    let sampled: BTreeSet<String> = samples().keys().cloned().collect();
    let unsampled: BTreeSet<String> = component_names(&document())
        .difference(&sampled)
        .cloned()
        .collect();
    let covered: BTreeSet<String> = COVERED_ELSEWHERE
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        unsampled, covered,
        "the components without samples must be exactly those in COVERED_ELSEWHERE"
    );
}

#[test]
fn the_components_covered_elsewhere_hold_their_carriers_samples() {
    let document = document();
    let samples = samples();
    let mut failures = violations(
        &document,
        "HTTPValidationError",
        &list(&samples["ValidationProblem"]),
        "ValidationProblem",
    );
    failures.extend(violations(
        &document,
        "ValidationError",
        &list(&samples["ValidationIssue"]),
        "ValidationIssue",
    ));
    let properties: Vec<&Value> = field(&samples, "LibraryFile", "properties")
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(serde_json::Map::values)
        .collect();
    assert!(
        !properties.is_empty(),
        "no LibraryFile sample has properties"
    );
    failures.extend(violations(
        &document,
        "JsonValue",
        &properties,
        "LibraryFile.properties",
    ));
    let mut paths = field(&samples, "FileWrite", "path");
    paths.extend(field(&samples, "NewFolder", "path"));
    paths.extend(field(&samples, "MoveRequest", "source"));
    paths.extend(field(&samples, "MoveRequest", "target"));
    paths.extend(field(&samples, "CheckRequest", "path"));
    failures.extend(violations(
        &document,
        "_LibraryPath",
        &paths,
        "library paths",
    ));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The 422 bodies recorded from pydantic, with the `"body"` the HTTP layer puts first in each
/// `loc`, are what the document promises: a `ValidationProblem`, which also satisfies the
/// `HTTPValidationError` (the web framework's default) that some routes document.
#[test]
fn recorded_validation_errors_are_documented_422_bodies() {
    let document = document();
    let golden: serde_json::Map<String, Value> =
        serde_json::from_str(VALIDATION).expect("tests/golden/validation.json is a JSON object");
    let mut bodies = Vec::new();
    for cases in golden.values() {
        for case in list(cases) {
            if let Some(errors) = case.get("errors") {
                let detail: Vec<Value> = list(errors)
                    .into_iter()
                    .map(|issue| {
                        let mut issue = issue.clone();
                        let loc = issue["loc"].as_array_mut().expect("loc is a list");
                        loc.insert(0, json!("body"));
                        issue
                    })
                    .collect();
                bodies.push(json!({ "detail": detail }));
            }
        }
    }
    assert!(!bodies.is_empty(), "validation.json records no errors");
    let bodies: Vec<&Value> = bodies.iter().collect();
    let mut failures = violations(&document, "ValidationProblem", &bodies, "422");
    failures.extend(violations(&document, "HTTPValidationError", &bodies, "422"));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---------------------------------------------------------------- Literal enums

/// The values the document allows at `pointer`: an `enum`, a `const`, or the one non-null
/// member of an `anyOf` (`Literal[...] | None`).
fn documented_values(document: &Value, pointer: &str) -> Vec<String> {
    let schema = document
        .pointer(pointer)
        .unwrap_or_else(|| panic!("the document has nothing at {pointer}"));
    let strings = |values: &Value| -> Vec<String> {
        list(values)
            .into_iter()
            .map(|v| v.as_str().expect("a string").to_owned())
            .collect()
    };
    if let Some(values) = schema.get("enum") {
        return strings(values);
    }
    if let Some(value) = schema.get("const") {
        return vec![value.as_str().expect("a string const").to_owned()];
    }
    let members: Vec<Vec<String>> = list(&schema["anyOf"])
        .into_iter()
        .filter(|member| member.get("type") != Some(&json!("null")))
        .map(|member| strings(&member["enum"]))
        .collect();
    assert_eq!(members.len(), 1, "{pointer}: one non-null member of anyOf");
    members.into_iter().next().expect("one member")
}

/// `T` reads and writes each documented value unchanged, and refuses anything else: an unknown
/// value, and each documented value in another case.
fn check_enum<T: DeserializeOwned + Serialize>(
    document: &Value,
    type_name: &str,
    pointer: &str,
    failures: &mut Vec<String>,
) {
    let values = documented_values(document, pointer);
    for value in &values {
        match serde_json::from_value::<T>(json!(value)) {
            Err(error) => failures.push(format!(
                "{type_name}: refuses {value:?} ({pointer}): {error}"
            )),
            Ok(parsed) => {
                let written = serde_json::to_value(&parsed).expect("an enum serializes");
                if written != json!(value) {
                    failures.push(format!("{type_name}: reads {value:?} but writes {written}"));
                }
            }
        }
    }
    let mut strangers = vec!["__not_a_documented_value__".to_owned(), String::new()];
    for value in &values {
        for other in [value.to_uppercase(), value.to_lowercase()] {
            if !values.contains(&other) {
                strangers.push(other);
            }
        }
    }
    for stranger in strangers {
        if serde_json::from_value::<T>(json!(stranger)).is_ok() {
            failures.push(format!(
                "{type_name}: accepts {stranger:?}, which {pointer} does not"
            ));
        }
    }
}

/// Each Rust enum for a `Literal`, with every place the document spells out its values.
macro_rules! check_enums {
    ($document:expr, $failures:expr; $($ty:path => [$($pointer:literal),+ $(,)?]),* $(,)?) => {
        $($(check_enum::<$ty>($document, stringify!($ty), $pointer, $failures);)+)*
    };
}

#[test]
fn literal_enums_hold_exactly_the_documented_values() {
    let document = document();
    let mut failures = Vec::new();
    check_enums!(&document, &mut failures;
        health::HealthStatus => ["/components/schemas/HealthResponse/properties/status"],
        health::Service => ["/components/schemas/HealthResponse/properties/service"],
        learner::CefrLevel => ["/components/schemas/CefrLevel"],
        learner::ExplanationLanguage => ["/components/schemas/ExplanationLanguage"],
        learner::Source => [
            "/components/schemas/LearnerProfileView/properties/source",
            "/components/schemas/LlmSettingsView/properties/source",
            "/components/schemas/SpeechSettingsView/properties/source",
        ],
        llm::ProviderKind => ["/components/schemas/ProviderKind"],
        llm::WireProtocol => ["/components/schemas/WireProtocol"],
        llm::ApiKeyPolicy => ["/components/schemas/ApiKeyPolicy"],
        llm::LlmTask => ["/components/schemas/LlmTask"],
        speech::SpeechKind => ["/components/schemas/SpeechKind"],
        speech::SttEngine => ["/components/schemas/SttEngine"],
        speech::ModelState => [
            "/components/schemas/ModelState",
            "/components/schemas/LocalChatModel/properties/state",
        ],
        speech::SpeechMode => ["/components/schemas/SpeechModels/properties/mode"],
        speech::Accent => ["/components/schemas/Voice/properties/accent"],
        speech::Gender => ["/components/schemas/Voice/properties/gender"],
        local::LocalTier => ["/components/schemas/LocalTier"],
        local::EngineName => ["/components/schemas/EngineStatus/properties/engine"],
        local::EngineState => ["/components/schemas/EngineStatus/properties/state"],
        local::ChatChoice => ["/components/schemas/ChatRecommendation/properties/choice"],
        local::SetupItemState => ["/components/schemas/SetupItem/properties/state"],
        notebook::FolderSource => ["/components/schemas/NotebookView/properties/folder_source"],
        library::EntryKind => ["/components/schemas/EntryKind"],
        library::NoteKind => ["/components/schemas/NoteKind"],
        library::Verdict => ["/components/schemas/ExerciseItemView/properties/verdict"],
        ws::CorrectionKind => ["/components/schemas/CorrectionKind"],
        ws::ErrorCode => ["/components/schemas/ErrorCode"],
        ws::InputSource => ["/components/schemas/TranscriptFinal/properties/source"],
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
