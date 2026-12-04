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
    }
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serializes")
}

#[test]
fn starting_on_this_computer_is_sent_in_camel_case_with_nulls() {
    let sent = json(&backend(Choice::ThisComputer, State::Starting));

    assert_eq!(
        sent,
        format!(
            r#"{{"choice":"this_computer","state":"starting","url":null,"server":null,"message":null,"logDir":"{LINUX_LOGS}"}}"#
        )
    );
}

#[test]
fn ready_carries_its_url() {
    let mut ready = backend(Choice::ThisComputer, State::Ready);
    ready.url = Some("http://127.0.0.1:49152".to_owned());

    assert_eq!(
        json(&ready),
        format!(
            r#"{{"choice":"this_computer","state":"ready","url":"http://127.0.0.1:49152","server":null,"message":null,"logDir":"{LINUX_LOGS}"}}"#
        )
    );
}

#[test]
fn failed_carries_its_message() {
    let mut failed = backend(Choice::ThisComputer, State::Failed);
    failed.message = Some("The api stopped 3 times in 2 minutes.".to_owned());

    assert_eq!(
        json(&failed),
        format!(
            r#"{{"choice":"this_computer","state":"failed","url":null,"server":null,"message":"The api stopped 3 times in 2 minutes.","logDir":"{LINUX_LOGS}"}}"#
        )
    );
}

#[test]
fn another_server_is_off_and_carries_its_address() {
    let mut off = backend(Choice::AnotherServer, State::Off);
    off.server = Some("http://192.168.1.20:8080".to_owned());

    assert_eq!(
        json(&off),
        format!(
            r#"{{"choice":"another_server","state":"off","url":null,"server":"http://192.168.1.20:8080","message":null,"logDir":"{LINUX_LOGS}"}}"#
        )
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
