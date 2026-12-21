use super::*;

const LINUX_LOGS: &str = "/home/learner/.local/share/io.github.generalerdon.voicetutor/logs";

fn backend(choice: Choice, state: State) -> LocalBackend {
    LocalBackend {
        choice,
        state,
        url: None,
        server: None,
        message: None,
        log_dir: LINUX_LOGS.to_owned(),
        token: None,
    }
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serializes")
}

/// What the UI receives, as JSON (field order aside).
fn sent(backend: &LocalBackend) -> serde_json::Value {
    serde_json::to_value(backend).expect("serializes")
}

#[test]
fn starting_on_this_computer_is_sent_in_camel_case_with_nulls() {
    assert_eq!(
        sent(&backend(Choice::ThisComputer, State::Starting)),
        serde_json::json!({
            "choice": "this_computer",
            "state": "starting",
            "url": null,
            "server": null,
            "message": null,
            "logDir": LINUX_LOGS,
            "token": null,
        })
    );
}

#[test]
fn ready_carries_its_url() {
    let mut ready = backend(Choice::ThisComputer, State::Ready);
    ready.url = Some("http://127.0.0.1:49152".to_owned());

    assert_eq!(
        sent(&ready),
        serde_json::json!({
            "choice": "this_computer",
            "state": "ready",
            "url": "http://127.0.0.1:49152",
            "server": null,
            "message": null,
            "logDir": LINUX_LOGS,
            "token": null,
        })
    );
}

#[test]
fn failed_carries_its_message() {
    let mut failed = backend(Choice::ThisComputer, State::Failed);
    failed.message = Some("The api stopped 3 times in 2 minutes.".to_owned());

    assert_eq!(
        sent(&failed),
        serde_json::json!({
            "choice": "this_computer",
            "state": "failed",
            "url": null,
            "server": null,
            "message": "The api stopped 3 times in 2 minutes.",
            "logDir": LINUX_LOGS,
            "token": null,
        })
    );
}

#[test]
fn another_server_is_off_and_carries_its_address() {
    let mut off = backend(Choice::AnotherServer, State::Off);
    off.server = Some("http://192.168.1.20:8080".to_owned());

    assert_eq!(
        sent(&off),
        serde_json::json!({
            "choice": "another_server",
            "state": "off",
            "url": null,
            "server": "http://192.168.1.20:8080",
            "message": null,
            "logDir": LINUX_LOGS,
            "token": null,
        })
    );
}

#[test]
fn every_state_has_its_snake_case_name() {
    for (state, name) in [
        (State::Off, r#""off""#),
        (State::Starting, r#""starting""#),
        (State::Ready, r#""ready""#),
        (State::Failed, r#""failed""#),
    ] {
        assert_eq!(json(&state), name);
    }
}

#[test]
fn every_choice_has_its_snake_case_name_both_ways() {
    for (choice, name) in [
        (Choice::ThisComputer, r#""this_computer""#),
        (Choice::ThisPhone, r#""this_phone""#),
        (Choice::AnotherServer, r#""another_server""#),
    ] {
        assert_eq!(json(&choice), name);
        assert_eq!(
            serde_json::from_str::<Choice>(name).expect("deserializes"),
            choice
        );
    }
}

#[test]
fn a_windows_log_folder_with_spaces_and_accents_reaches_the_ui_intact() {
    let folder = r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor\logs";
    let mut failed = backend(Choice::ThisComputer, State::Failed);
    failed.log_dir = folder.to_owned();

    let sent: serde_json::Value = serde_json::from_str(&json(&failed)).expect("is JSON");

    assert_eq!(sent["logDir"], folder);
}

#[test]
fn this_phone_serialises_as_this_phone() {
    assert_eq!(
        serde_json::to_value(Choice::ThisPhone).expect("serializes"),
        serde_json::json!("this_phone")
    );
}

#[test]
fn the_token_is_in_the_ui_json_only_when_set() {
    let mut ready = backend(Choice::ThisPhone, State::Ready);
    ready.url = Some("http://127.0.0.1:49152".to_owned());
    assert_eq!(sent(&ready)["token"], serde_json::Value::Null);
    assert!(
        sent(&ready)
            .as_object()
            .is_some_and(|fields| fields.contains_key("token")),
        "the field is always there, null when unset: {}",
        json(&ready)
    );

    ready.token = Some("t".to_owned());
    let with_token = sent(&ready);
    assert_eq!(with_token["token"], "t");
    assert_eq!(with_token["choice"], "this_phone");
    assert!(
        json(&ready).contains(r#""token":"t""#),
        "camelCase `token`: {}",
        json(&ready)
    );
}
