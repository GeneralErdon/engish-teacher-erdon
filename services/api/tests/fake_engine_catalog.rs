//! `VT_FAKE_ENGINE=catalog vt-fake-engine` (`tests/fake_engine/fake_engine.rs`): the line the
//! local-mode flows' Hugging Face mirror (`apps/desktop/e2e/local/hf-mirror.ts`) reads to serve
//! its test models under the api's own names. It must name what a first run downloads, from the
//! api's catalog itself, so the flows follow the catalog when a model changes there.

use std::process::Command;

use serde_json::{Value, json};
use vt_api::domain::local_models::LOCAL_CHAT;
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE,
};

/// The fake engine, built by Cargo for the integration tests.
const FAKE: &str = env!("CARGO_BIN_EXE_vt-fake-engine");

#[test]
fn the_catalog_mode_prints_the_apis_catalog_as_one_json_line() {
    let output = Command::new(FAKE)
        .env("VT_FAKE_ENGINE", "catalog")
        .output()
        .expect("the fake engine runs");

    assert!(
        output.status.success(),
        "it exits 0: {:?}, stderr {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 on stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "one line: {stdout:?}");
    let printed: Value = serde_json::from_str(lines[0]).expect("a JSON line");
    let chat: Vec<&str> = LOCAL_CHAT.iter().map(|entry| entry.model_id).collect();
    assert_eq!(
        printed,
        json!({
            "recognition": DEFAULT_GPU_MODEL,
            "voice": {
                "model_id": LOCAL_VOICE.model_id,
                "files": [KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE],
            },
            "chat": chat,
        })
    );
}

#[test]
fn the_catalog_names_one_file_per_recognition_and_chat_model_and_a_repository_for_the_voice() {
    // The mirror serves `org/name/file`: a model id of three parts is one file of a repository.
    let output = Command::new(FAKE)
        .env("VT_FAKE_ENGINE", "catalog")
        .output()
        .expect("the fake engine runs");
    let printed: Value = serde_json::from_slice(&output.stdout).expect("a JSON line");

    let parts = |id: &Value| id.as_str().expect("a model id").split('/').count();
    assert_eq!(parts(&printed["recognition"]), 3, "{printed}");
    assert_eq!(parts(&printed["voice"]["model_id"]), 2, "{printed}");
    let chat = printed["chat"].as_array().expect("the chat models");
    assert_eq!(chat.len(), LOCAL_CHAT.len(), "{printed}");
    assert!(chat.iter().all(|id| parts(id) == 3), "{printed}");
}
