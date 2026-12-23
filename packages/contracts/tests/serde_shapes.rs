//! Every `vt_contracts` type reads and writes the JSON that pydantic's `model_dump(mode="json")`
//! does.
//!
//! The samples are `tests/golden/samples.json`, recorded from the Python models by
//! `tests/golden/record_samples.py`: one entry per component name of the API contract (every model, every
//! `Literal` alias, and `ClientEvent` and `ServerEvent`). Added by hand since (Android milestone 2,
//! 2026-12-23): the phone's speed check (`SpeechCheck`, `HeardSpeech`) and a `SpeechModels` in
//! `device` mode, which the Python api never had. A WebSocket event's samples go through
//! its union (`ws::ClientEvent` or `ws::ServerEvent`), never the bare struct, because the union
//! owns the `type` field.

use std::fmt;

use serde::de::{DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vt_contracts::llm::{self, LlmTask};
use vt_contracts::{audio, health, learner, library, local, notebook, speech, ws};

const SAMPLES: &str = include_str!("golden/samples.json");

fn samples() -> serde_json::Map<String, Value> {
    serde_json::from_str(SAMPLES).expect("tests/golden/samples.json is a JSON object")
}

fn round_trip<T: DeserializeOwned + Serialize>(sample: &Value) -> Result<String, String> {
    let typed: T = serde_json::from_value(sample.clone())
        .map_err(|error| format!("does not deserialize: {error}"))?;
    serde_json::to_string(&typed).map_err(|error| format!("does not serialize: {error}"))
}

fn round_trip_event<E: DeserializeOwned + Serialize>(
    sample: &Value,
    is_expected_variant: fn(&E) -> bool,
) -> Result<String, String> {
    let event: E = serde_json::from_value(sample.clone())
        .map_err(|error| format!("does not deserialize: {error}"))?;
    if !is_expected_variant(&event) {
        return Err("deserializes as another variant of its union".to_owned());
    }
    serde_json::to_string(&event).map_err(|error| format!("does not serialize: {error}"))
}

/// Maps each golden name to its Rust type: `round_trip_named` reads a sample as that type and
/// writes it back as JSON text. `MAPPED` lists the names.
macro_rules! golden_types {
    (
        types: [$($module:ident::$ty:ident),* $(,)?],
        events: [$($union:ident::$variant:ident),* $(,)?] $(,)?
    ) => {
        fn round_trip_named(name: &str, sample: &Value) -> Result<String, String> {
            $(
                if name == stringify!($ty) {
                    return round_trip::<$module::$ty>(sample);
                }
            )*
            $(
                if name == stringify!($variant) {
                    return round_trip_event::<ws::$union>(sample, |event| {
                        matches!(event, ws::$union::$variant(_))
                    });
                }
            )*
            Err(format!(
                "no Rust type is mapped to {name:?}: add it to `golden_types!` in serde_shapes.rs"
            ))
        }

        const MAPPED: &[&str] = &[$(stringify!($ty),)* $(stringify!($variant),)*];
    };
}

golden_types! {
    types: [
        health::HealthResponse,
        learner::CefrLevel,
        learner::ExplanationLanguage,
        learner::LearnerProfile,
        learner::LearnerProfileView,
        llm::ProviderKind,
        llm::WireProtocol,
        llm::ApiKeyPolicy,
        llm::LlmTask,
        llm::ProviderInfo,
        llm::RegisteredProviderView,
        llm::TaskView,
        llm::LlmSettingsView,
        llm::ProviderCreate,
        llm::ProviderUpdate,
        llm::ProviderConnection,
        llm::TaskInput,
        llm::TaskTestRequest,
        llm::ModelList,
        llm::ConnectionTestResult,
        llm::ProblemDetail,
        llm::ValidationIssue,
        llm::ValidationProblem,
        llm::ProviderInUse,
        speech::SpeechKind,
        speech::SttEngine,
        speech::ModelState,
        speech::ModelStatus,
        speech::SpeechStatus,
        speech::SpeechSettings,
        speech::SpeechSettingsView,
        speech::DownloadProgress,
        speech::SpeechModel,
        speech::SpeechEngineState,
        speech::SpeechModels,
        speech::Voice,
        speech::DownloadRequest,
        speech::VoicePreview,
        speech::SpeechCheck,
        speech::HeardSpeech,
        local::LocalTier,
        local::EngineStatus,
        local::GpuInfo,
        local::ChatRecommendation,
        local::SystemReport,
        local::SetupItem,
        local::SetupState,
        local::SetupChoice,
        local::LocalChatModel,
        local::LocalChatModels,
        notebook::NotebookSettings,
        notebook::FailedRequestView,
        notebook::NotebookView,
        notebook::MaterialRequest,
        library::EntryKind,
        library::NoteKind,
        library::Protection,
        library::TreeEntry,
        library::LibraryTree,
        library::ExerciseItemView,
        library::LibraryFile,
        library::FileWrite,
        library::LibraryConflict,
        library::NewFolder,
        library::MoveRequest,
        library::MoveResult,
        library::TrashResult,
        library::SearchSnippet,
        library::SearchResult,
        library::SearchResults,
        library::ExerciseStats,
        library::GoalView,
        library::MistakeView,
        library::RecentNote,
        library::Dashboard,
        library::CheckRequest,
        library::FolderListing,
        ws::CorrectionKind,
        ws::ErrorCode,
        ws::CorrectionItem,
        ws::ClientEvent,
        ws::ServerEvent,
    ],
    events: [
        ClientEvent::SessionStart,
        ClientEvent::SessionUpdate,
        ClientEvent::InputText,
        ClientEvent::InputCommit,
        ClientEvent::InputInterrupt,
        ClientEvent::SessionEnd,
        ServerEvent::SessionReady,
        ServerEvent::TranscriptFinal,
        ServerEvent::AssistantTextDelta,
        ServerEvent::AssistantTextDone,
        ServerEvent::AssistantAudioStarted,
        ServerEvent::AssistantAudioDone,
        ServerEvent::Correction,
        ServerEvent::TurnMetrics,
        ServerEvent::ErrorEvent,
    ],
}

#[test]
fn every_sample_reads_and_writes_as_pydantic_does() {
    let mut failures = Vec::new();
    let mut checked = 0;
    for (name, list) in &samples() {
        for (index, sample) in list
            .as_array()
            .expect("a list of samples")
            .iter()
            .enumerate()
        {
            checked += 1;
            match round_trip_named(name, sample) {
                Err(error) => failures.push(format!("{name}[{index}] {error}\n  sample: {sample}")),
                Ok(text) => {
                    let written: Value = serde_json::from_str(&text).expect("serde_json output");
                    if written != *sample {
                        failures.push(format!(
                            "{name}[{index}] writes\n  {written}\ninstead of\n  {sample}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} samples differ from pydantic:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn every_mapped_type_has_samples() {
    let samples = samples();
    let unsampled: Vec<_> = MAPPED
        .iter()
        .filter(|name| !samples.contains_key(**name))
        .collect();
    assert!(
        unsampled.is_empty(),
        "mapped but not in samples.json: {unsampled:?}"
    );
    let mut sorted = MAPPED.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), MAPPED.len(), "a name is mapped twice");
}

// ---------------------------------------------------------------- field order

/// A JSON value that keeps the order in which an object's keys were written, whatever
/// `serde_json` features are on.
enum Ordered {
    Scalar,
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OrderedVisitor)
    }
}

struct OrderedVisitor;

impl<'de> Visitor<'de> for OrderedVisitor {
    type Value = Ordered;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_str<E>(self, _: &str) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_unit<E>(self) -> Result<Ordered, E> {
        Ok(Ordered::Scalar)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Ordered::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(Ordered::Object(entries))
    }
}

/// One line per object in `value`: its path, then its keys in order. A union writes an event's
/// `type` first and pydantic writes it second, after `v`: the top level's `type` is left out.
fn key_orders(value: &Ordered) -> Vec<String> {
    fn walk(value: &Ordered, path: &str, top: bool, lines: &mut Vec<String>) {
        match value {
            Ordered::Scalar => {}
            Ordered::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, &format!("{path}/{index}"), false, lines);
                }
            }
            Ordered::Object(entries) => {
                let keys: Vec<&str> = entries
                    .iter()
                    .map(|(key, _)| key.as_str())
                    .filter(|key| !(top && *key == "type"))
                    .collect();
                lines.push(format!("{path}: {}", keys.join(", ")));
                for (key, item) in entries {
                    walk(item, &format!("{path}/{key}"), false, lines);
                }
            }
        }
    }
    let mut lines = Vec::new();
    walk(value, "", true, &mut lines);
    lines
}

/// The fields of every struct are written in the pydantic model's order, and a free-form
/// object (`LibraryFile.properties`, the note's front matter, which the UI lists in order)
/// keeps the order it was read in.
#[test]
fn fields_are_written_in_pydantic_order() {
    let Ordered::Object(golden) = serde_json::from_str(SAMPLES).expect("samples.json") else {
        panic!("samples.json is an object");
    };
    let values = samples();
    let mut failures = Vec::new();
    for (name, list) in &golden {
        let Ordered::Array(ordered) = list else {
            panic!("{name}: a list of samples")
        };
        for (index, expected) in ordered.iter().enumerate() {
            let Ok(text) = round_trip_named(name, &values[name][index]) else {
                continue; // reported by `every_sample_reads_and_writes_as_pydantic_does`
            };
            let written: Ordered = serde_json::from_str(&text).expect("serde_json output");
            let (expected, written) = (key_orders(expected), key_orders(&written));
            if written != expected {
                failures.push(format!(
                    "{name}[{index}] writes keys\n  {}\ninstead of\n  {}",
                    written.join("\n  "),
                    expected.join("\n  ")
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ---------------------------------------------------------------- the WebSocket events

/// pydantic's `SessionStart()`: every field is written, `None` as `null`.
#[test]
fn a_new_session_start_writes_every_field() {
    let event = ws::ClientEvent::SessionStart(ws::SessionStart {
        v: ws::PROTOCOL_VERSION,
        topic: None,
        speak: false,
    });
    assert_eq!(
        serde_json::to_string(&event).expect("serializes"),
        r#"{"type":"session.start","v":1,"topic":null,"speak":false}"#
    );
}

// ---------------------------------------------------------------- timestamps

/// Timestamps no golden can carry, because a pydantic dump never reads back as them: an offset
/// with seconds, which pydantic 2.14 writes as its hours and minutes only (`Z` only for exactly
/// zero), and nanoseconds, which Python does not have (six digits at most, truncated).
#[test]
fn timestamps_beyond_the_goldens_are_written_as_pydantic_would() {
    use chrono::{FixedOffset, TimeZone, Timelike};

    let at = |offset_seconds: i32, nanos: u32| {
        FixedOffset::east_opt(offset_seconds)
            .expect("an offset")
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .expect("a time")
            .with_nanosecond(nanos)
            .expect("nanoseconds")
    };
    // Expected values from `TypeAdapter(datetime).dump_python(..., mode="json")`.
    let cases = [
        (at(-20_730, 0), "2026-01-01T00:00:00-05:45"),
        (at(20_730, 0), "2026-01-01T00:00:00+05:45"),
        (at(-30, 0), "2026-01-01T00:00:00-00:00"),
        (at(30, 0), "2026-01-01T00:00:00+00:00"),
        (at(-59, 0), "2026-01-01T00:00:00-00:00"),
        (at(3_599, 0), "2026-01-01T00:00:00+00:59"),
        (at(0, 1_500), "2026-01-01T00:00:00.000001Z"),
        (at(0, 999), "2026-01-01T00:00:00Z"),
        (at(0, 999_999_999), "2026-01-01T00:00:00.999999Z"),
    ];
    let mut failures = Vec::new();
    for (modified, expected) in cases {
        let note = library::RecentNote {
            path: "a.md".to_owned(),
            kind: library::NoteKind::Note,
            title: "a".to_owned(),
            modified,
        };
        let written = serde_json::to_value(&note).expect("serializes");
        if written["modified"] != expected {
            failures.push(format!(
                "{modified:?} writes {} instead of {expected:?}",
                written["modified"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---------------------------------------------------------------- constants

#[test]
fn llm_tasks_are_in_display_order() {
    assert_eq!(
        llm::LLM_TASKS,
        [
            LlmTask::Conversation,
            LlmTask::Corrections,
            LlmTask::Notes,
            LlmTask::Material
        ]
    );
}

/// `LlmTask` orders as `LLM_TASKS`, so a `BTreeMap<LlmTask, _>` lists tasks in display order.
#[test]
fn llm_tasks_sort_in_display_order() {
    let mut tasks = [
        LlmTask::Material,
        LlmTask::Notes,
        LlmTask::Conversation,
        LlmTask::Corrections,
    ];
    tasks.sort();
    assert_eq!(tasks, llm::LLM_TASKS);
}

#[test]
fn constants_are_the_python_ones() {
    assert_eq!(llm::ENVIRONMENT_PROVIDER_ID, "environment");
    assert_eq!(ws::PROTOCOL_VERSION, 1);
    assert_eq!(audio::SAMPLE_WIDTH_BYTES, 2);
    assert_eq!(audio::INPUT_SAMPLE_RATE_HZ, 16_000);
    assert_eq!(audio::INPUT_FRAME_MS, 20);
    assert_eq!(audio::INPUT_FRAME_SAMPLES, 320);
    assert_eq!(audio::INPUT_FRAME_BYTES, 640);
    assert_eq!(audio::OUTPUT_SAMPLE_RATE_HZ, 24_000);
    assert_eq!(library::FILE_TEXT_MAX, 1_000_000);
    assert_eq!(library::LIBRARY_PATH_MAX, 1024);
}
