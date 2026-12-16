//! Local mode's contracts (`vt_contracts::local`) read and refuse JSON as the Python api's
//! pydantic models do. They translate `tests/test_local.py` and `tests/test_local_setup.py`.
//!
//! **The request body.** `POST /v1/setup`'s body, [`SetupChoice`], is the only one with a
//! `FromJson`. Its cases are `tests/golden/local.json`, recorded by
//! `tests/golden/record_local.py` through pydantic as the Python api's web framework runs it:
//! `validate_python(body, from_attributes=True)`, which is lax. Each case gives a JSON body and
//! either `ok`, the validated body as pydantic writes it, or `errors`, the 422 issues with `loc`
//! relative to the body, in pydantic's order: the fields in the model's order, then the extra
//! keys in the body's order.
//!
//! What the app can observe is whether a body passes, and each issue's `loc` and `type`: those
//! are checked apart from the messages (scope amendment, 2026-12-11). The messages are checked
//! too, in a test of their own, because `vt_contracts::validate`'s shared readers already give
//! pydantic's text.
//!
//! A local choice without a tier passes here: the setup service refuses it (Task 9).
//!
//! **The response contracts** ([`EngineStatus`], [`SetupItem`], [`LocalChatModel`], …) are
//! read with serde. Python's refusals of unknown fields and of values not listed translate to
//! `serde_json::from_value` errors, and its defaults to serde's. Python's `test_is_frozen` does
//! not translate: a Rust value has no setter to refuse. The round trip of every contract through
//! pydantic's JSON is `serde_shapes.rs`'s; the round trips here are of Python's examples.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use vt_contracts::llm::LlmTask;
use vt_contracts::local::{
    ChatChoice, ChatRecommendation, EngineName, EngineState, EngineStatus, GpuInfo, LocalChatModel,
    LocalChatModels, LocalTier, SetupChoice, SetupItem, SetupItemState, SetupState, SystemReport,
};
use vt_contracts::speech::ModelState;
use vt_contracts::validate::{FromJson, Issue};

const GOLDEN: &str = include_str!("golden/local.json");

/// The bodies with a `FromJson`, as named in local.json.
const BODIES: [&str; 1] = ["SetupChoice"];

const FAILED: &str =
    "recognition could not start (/opt/vt/engines/whisper/whisper-server): Exec format error.";

// ---------------------------------------------------------------- the golden

fn golden() -> serde_json::Map<String, Value> {
    serde_json::from_str(GOLDEN).expect("tests/golden/local.json is a JSON object")
}

struct Case {
    name: String,
    input: Value,
    /// The body as pydantic writes it, or its issues.
    expected: Result<Value, Vec<Issue>>,
}

fn cases(body: &str) -> Vec<Case> {
    let golden = golden();
    golden[body]
        .as_array()
        .unwrap_or_else(|| panic!("no cases for {body}"))
        .iter()
        .map(|case| {
            let name = case["name"].as_str().expect("a case has a name").to_owned();
            let expected = match (case.get("ok"), case.get("errors")) {
                (Some(ok), None) => Ok(ok.clone()),
                (None, Some(errors)) => Err(serde_json::from_value(errors.clone())
                    .unwrap_or_else(|error| panic!("{body} / {name}: issues: {error}"))),
                _ => panic!("{body} / {name}: a case has either ok or errors"),
            };
            Case {
                name,
                input: case["input"].clone(),
                expected,
            }
        })
        .collect()
}

/// What `T::from_json` makes of `input`: the body as JSON, or the issues.
fn outcome<T: FromJson + Serialize>(input: &Value) -> Result<Value, Vec<Issue>> {
    T::from_json(input).map(|body| serde_json::to_value(&body).expect("a valid body serializes"))
}

/// What the app sees of an outcome: the body, or each issue's `loc` and `type`.
fn observed(outcome: &Result<Value, Vec<Issue>>) -> Result<Value, Value> {
    match outcome {
        Ok(body) => Ok(body.clone()),
        Err(issues) => Err(Value::Array(
            issues
                .iter()
                .map(|issue| json!({"loc": issue.loc, "type": issue.kind}))
                .collect(),
        )),
    }
}

fn describe(outcome: &Result<Value, Value>) -> String {
    match outcome {
        Ok(body) => format!("ok {body}"),
        Err(issues) => format!("errors {issues}"),
    }
}

fn as_json(outcome: &Result<Value, Vec<Issue>>) -> Result<Value, Value> {
    match outcome {
        Ok(body) => Ok(body.clone()),
        Err(issues) => Err(serde_json::to_value(issues).expect("issues serialize")),
    }
}

/// What a body gives: itself as JSON, or its issues.
type Outcome = Result<Value, Vec<Issue>>;
/// What a test compares of an outcome.
type View = fn(&Outcome) -> Result<Value, Value>;

/// Every case whose outcome, seen through `view`, differs from pydantic's.
fn differences<T: FromJson + Serialize>(body: &str, view: View) -> (usize, Vec<String>) {
    let cases = cases(body);
    let mut failures = Vec::new();
    for case in &cases {
        let expected = view(&case.expected);
        let actual = view(&outcome::<T>(&case.input));
        if actual != expected {
            failures.push(format!(
                "{body} / {}\n  input:    {}\n  expected: {}\n  actual:   {}",
                case.name,
                case.input,
                describe(&expected),
                describe(&actual)
            ));
        }
    }
    (cases.len(), failures)
}

#[test]
fn a_setup_choice_is_accepted_or_refused_as_pydantic_does() {
    let (count, failures) = differences::<SetupChoice>("SetupChoice", observed);
    assert!(
        failures.is_empty(),
        "{} of {count} SetupChoice cases differ from pydantic in what passes, or in an issue's \
         loc or type:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn a_setup_choice_refusal_reads_as_pydantic_writes_it() {
    let (count, failures) = differences::<SetupChoice>("SetupChoice", as_json);
    assert!(
        failures.is_empty(),
        "{} of {count} SetupChoice cases differ from pydantic, messages included:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn every_recorded_body_is_tested() {
    let mut recorded: Vec<String> = golden().keys().cloned().collect();
    recorded.sort_unstable();
    let mut tested: Vec<String> = BODIES.iter().map(|body| (*body).to_owned()).collect();
    tested.sort_unstable();
    assert_eq!(recorded, tested);
}

/// The golden holds what the plan's Step 1 names: missing and wrong `chat`, wrong and `null`
/// `tier`, extra fields, and bodies that are not objects, refused and accepted.
#[test]
fn the_golden_holds_every_kind_of_case() {
    let cases = cases("SetupChoice");
    let refusals: Vec<Value> = cases
        .iter()
        .filter_map(|case| case.expected.as_ref().err())
        .flatten()
        .map(|issue| json!({"loc": issue.loc, "type": issue.kind}))
        .collect();
    for refusal in [
        json!({"loc": ["chat"], "type": "missing"}),
        json!({"loc": ["chat"], "type": "literal_error"}),
        json!({"loc": ["tier"], "type": "literal_error"}),
        json!({"loc": ["extra"], "type": "extra_forbidden"}),
        json!({"loc": [], "type": "model_attributes_type"}),
    ] {
        assert!(
            refusals.contains(&refusal),
            "no case is refused with {refusal}"
        );
    }
    let null_tier = cases
        .iter()
        .find(|case| case.input == json!({"chat": "local", "tier": null}))
        .expect("a case sends a null tier");
    assert_eq!(
        null_tier.expected,
        Ok(json!({"chat": "local", "tier": null}))
    );
}

// ---------------------------------------------------------------- the request body, by hand

/// `test_defaults`' `SetupChoice(chat="api").tier is None`, and the plan's rule that a local
/// choice without a tier passes here.
#[test]
fn a_choice_without_a_tier_has_none() {
    for (chat, choice) in [("api", ChatChoice::Api), ("local", ChatChoice::Local)] {
        assert_eq!(
            SetupChoice::from_json(&json!({"chat": chat})),
            Ok(SetupChoice {
                chat: choice,
                tier: None
            }),
            "{chat}"
        );
    }
}

#[test]
fn a_choice_takes_every_tier() {
    for (tier, expected) in [
        ("small", LocalTier::Small),
        ("medium", LocalTier::Medium),
        ("large", LocalTier::Large),
    ] {
        assert_eq!(
            SetupChoice::from_json(&json!({"chat": "local", "tier": tier})),
            Ok(SetupChoice {
                chat: ChatChoice::Local,
                tier: Some(expected)
            }),
            "{tier}"
        );
    }
}

/// `test_refuses_unknown_fields` and `test_refuses_what_is_not_listed` for `SetupChoice`.
#[test]
fn a_choice_refuses_what_is_not_listed() {
    for (name, body, kind) in [
        (
            "unknown field",
            json!({"chat": "local", "tier": "large", "extra": 1}),
            "extra_forbidden",
        ),
        ("setup choice", json!({"chat": "cloud"}), "literal_error"),
        (
            "setup tier",
            json!({"chat": "local", "tier": "huge"}),
            "literal_error",
        ),
    ] {
        let issues = SetupChoice::from_json(&body).expect_err(name);
        let kinds: Vec<&str> = issues.iter().map(|issue| issue.kind.as_str()).collect();
        assert_eq!(kinds, [kind], "{name}");
    }
}

// ---------------------------------------------------------------- the response contracts

fn lunar_lake() -> GpuInfo {
    GpuInfo {
        name: "Intel(R) Graphics (LNL)".to_owned(),
        total_mb: 23699,
        free_mb: 15088,
        integrated: true,
    }
}

fn kokoro() -> SetupItem {
    SetupItem {
        key: "kokoro".to_owned(),
        label: "Kokoro".to_owned(),
        approx_mb: 258,
        state: SetupItemState::Needed,
        done_bytes: 0,
        total_bytes: None,
        error: None,
    }
}

fn medium() -> LocalChatModel {
    LocalChatModel {
        key: "chat-medium".to_owned(),
        tier: LocalTier::Medium,
        label: "Gemma 3 4B (medium)".to_owned(),
        alias: "gemma-3-4b-it".to_owned(),
        approx_mb: 2374,
        state: ModelState::Available,
        done_bytes: None,
        total_bytes: None,
        in_use_by: Vec::new(),
    }
}

fn report() -> SystemReport {
    SystemReport {
        gpus: vec![lunar_lake()],
        ram_total_mb: 32768,
        ram_available_mb: 21000,
        disk_free_mb: 120_000,
        recommendation: ChatRecommendation {
            choice: ChatChoice::Local,
            tier: LocalTier::Medium,
        },
        engines: vec![EngineStatus {
            engine: EngineName::Router,
            state: EngineState::Running,
            message: None,
        }],
    }
}

fn state() -> SetupState {
    SetupState {
        voice_ready: false,
        chat_ready: false,
        ready: false,
        running: true,
        items: vec![kokoro()],
    }
}

/// Python's `EXAMPLES`, as JSON, by the model's name.
fn examples() -> Vec<(&'static str, Value)> {
    fn to_json(value: impl Serialize) -> Value {
        serde_json::to_value(value).expect("an example serializes")
    }
    vec![
        ("GpuInfo", to_json(lunar_lake())),
        (
            "ChatRecommendation",
            to_json(ChatRecommendation {
                choice: ChatChoice::Api,
                tier: LocalTier::Small,
            }),
        ),
        ("SystemReport", to_json(report())),
        ("SetupItem", to_json(kokoro())),
        ("SetupState", to_json(state())),
        (
            "SetupChoice",
            to_json(SetupChoice {
                chat: ChatChoice::Local,
                tier: Some(LocalTier::Large),
            }),
        ),
        ("LocalChatModel", to_json(medium())),
        (
            "LocalChatModels",
            to_json(LocalChatModels {
                models: vec![medium()],
                last_error: None,
            }),
        ),
        (
            "EngineStatus",
            to_json(EngineStatus {
                engine: EngineName::Recognition,
                state: EngineState::Failed,
                message: Some(FAILED.to_owned()),
            }),
        ),
    ]
}

/// Whether serde reads `value` as the contract named `name`.
fn reads_as(name: &str, value: &Value) -> Result<(), String> {
    fn read<T: DeserializeOwned + Serialize>(value: &Value) -> Result<(), String> {
        let typed: T = serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        let back = serde_json::to_value(&typed).expect("a contract serializes");
        if &back == value {
            Ok(())
        } else {
            Err(format!("read back as {back}"))
        }
    }
    match name {
        "GpuInfo" => read::<GpuInfo>(value),
        "ChatRecommendation" => read::<ChatRecommendation>(value),
        "SystemReport" => read::<SystemReport>(value),
        "SetupItem" => read::<SetupItem>(value),
        "SetupState" => read::<SetupState>(value),
        "SetupChoice" => read::<SetupChoice>(value),
        "LocalChatModel" => read::<LocalChatModel>(value),
        "LocalChatModels" => read::<LocalChatModels>(value),
        "EngineStatus" => read::<EngineStatus>(value),
        other => panic!("no contract named {other}"),
    }
}

/// `test_round_trips_through_json` and `test_engine_status_round_trips_through_json`.
#[test]
fn the_examples_round_trip_through_json() {
    for (name, example) in examples() {
        assert_eq!(reads_as(name, &example), Ok(()), "{name}: {example}");
    }
}

/// `test_refuses_unknown_fields` and `test_engine_status_rejects_unknown_fields`.
#[test]
fn the_contracts_refuse_unknown_fields() {
    for (name, example) in examples() {
        let mut fields = example
            .as_object()
            .expect("an example is an object")
            .clone();
        fields.insert("extra".to_owned(), json!(1));
        assert!(
            reads_as(name, &Value::Object(fields)).is_err(),
            "{name} took an unknown field"
        );
    }
    assert!(
        serde_json::from_value::<EngineStatus>(
            json!({"engine": "router", "state": "running", "pid": 4100})
        )
        .is_err()
    );
}

/// `test_defaults` and `test_engine_status_has_no_message_unless_one_is_given`.
#[test]
fn the_defaults() {
    let item: SetupItem = serde_json::from_value(
        json!({"key": "kokoro", "label": "Kokoro", "approx_mb": 258, "state": "needed"}),
    )
    .expect("an item without its defaults");
    assert_eq!(
        (item.done_bytes, item.total_bytes, item.error),
        (0, None, None)
    );

    let model: LocalChatModel = serde_json::from_value(json!({
        "key": "chat-medium",
        "tier": "medium",
        "label": "Gemma 3 4B (medium)",
        "alias": "gemma-3-4b-it",
        "approx_mb": 2374,
        "state": "available",
    }))
    .expect("a chat model without its defaults");
    assert_eq!(
        (model.done_bytes, model.total_bytes, model.in_use_by),
        (None, None, Vec::<LlmTask>::new())
    );

    let models: LocalChatModels = serde_json::from_value(json!({"models": []})).expect("no models");
    assert_eq!(models.last_error, None);

    let choice: SetupChoice = serde_json::from_value(json!({"chat": "api"})).expect("an API");
    assert_eq!(choice.tier, None);

    let status: EngineStatus =
        serde_json::from_value(json!({"engine": "router", "state": "running"}))
            .expect("a running router");
    assert_eq!(status.message, None);
}

#[test]
fn engine_status_takes_the_two_engines_and_four_states() {
    for engine in ["router", "recognition"] {
        for state in ["stopped", "starting", "running", "failed"] {
            let status: EngineStatus =
                serde_json::from_value(json!({"engine": engine, "state": state}))
                    .unwrap_or_else(|error| panic!("{engine} {state}: {error}"));
            assert_eq!(
                (status.engine.as_str(), status.state.as_str()),
                (engine, state)
            );
        }
    }
}

#[test]
fn engine_status_refuses_anything_else() {
    for (name, fields) in [
        // No voice fallback is built (ruling, Task 3/5).
        (
            "voice engine",
            json!({"engine": "voice", "state": "running"}),
        ),
        (
            "unknown state",
            json!({"engine": "router", "state": "crashed"}),
        ),
        ("no state", json!({"engine": "router"})),
        ("no engine", json!({"state": "running"})),
    ] {
        assert!(
            serde_json::from_value::<EngineStatus>(fields).is_err(),
            "{name}"
        );
    }
}

#[test]
fn setup_item_states() {
    for state in ["needed", "waiting", "downloading", "done", "failed"] {
        let mut fields = serde_json::to_value(kokoro()).expect("serializes");
        fields["state"] = json!(state);
        let item: SetupItem =
            serde_json::from_value(fields).unwrap_or_else(|error| panic!("{state}: {error}"));
        assert_eq!(item.state.as_str(), state);
    }
}

#[test]
fn local_chat_model_states() {
    for state in ["installed", "downloading", "available"] {
        let mut fields = serde_json::to_value(medium()).expect("serializes");
        fields["state"] = json!(state);
        let model: LocalChatModel =
            serde_json::from_value(fields).unwrap_or_else(|error| panic!("{state}: {error}"));
        assert_eq!(model.state.as_str(), state);
    }
}

#[test]
fn the_contracts_refuse_what_is_not_listed() {
    let with = |example: Value, field: &str, value: Value| {
        let mut fields = example;
        fields[field] = value;
        fields
    };
    let item = serde_json::to_value(kokoro()).expect("serializes");
    let model = serde_json::to_value(medium()).expect("serializes");
    for (name, contract, fields) in [
        (
            "item state",
            "SetupItem",
            with(item, "state", json!("cancelled")),
        ),
        (
            "chat model state",
            "LocalChatModel",
            with(model.clone(), "state", json!("removed")),
        ),
        (
            "tier",
            "LocalChatModel",
            with(model.clone(), "tier", json!("huge")),
        ),
        (
            "task",
            "LocalChatModel",
            with(model, "in_use_by", json!(["chatting"])),
        ),
        (
            "choice",
            "ChatRecommendation",
            json!({"choice": "cloud", "tier": "small"}),
        ),
        ("setup choice", "SetupChoice", json!({"chat": "cloud"})),
        (
            "setup tier",
            "SetupChoice",
            json!({"chat": "local", "tier": "huge"}),
        ),
    ] {
        assert!(reads_as(contract, &fields).is_err(), "{name}");
    }
}
