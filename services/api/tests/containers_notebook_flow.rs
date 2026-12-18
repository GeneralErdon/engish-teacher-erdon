//! The learning folder through the real api and its real clients, against a recording mock: a
//! conversation ends, its note is saved, the note-taker completes it on the Notes provider and
//! makes material on the Material provider. Translated from
//! `tests/containers/test_notebook_flow.py`.
//!
//! The api is the production wiring (`containers_support::Api`: `server::start`, the real
//! adapters, a database and the learning folder in a temporary directory, `VT_*` variables alone).
//! `WireMock` (`containers_support`, the image `tests/containers/conftest.py` names) imitates each
//! provider under its own path prefix, answering only its own key, built at run time:
//! - `/env/v1`: the environment's provider (`VT_LLM_*`), which runs the conversation and, since
//!   nothing else is assigned, its corrections (Chat Completions);
//! - `/notes/v1` and `/material/v1`: the Notes and Material tasks' providers (Chat Completions);
//! - `/notes-anthropic`: a Notes provider on the Messages API.
//!
//! What each model says lives in `tests/containers/notebook_stubs/`, read in place: one `WireMock`
//! mapping per model call, whose `request` names the prompt it answers and whose `response` is the
//! model's answer. `Mocked::answers` adds what exists only at run time (the provider's chat path,
//! its key and model) and streams the answer in the provider's protocol.
//!
//! The note-taker runs after the socket closes, on the api's own runtime: the tests poll the folder
//! and `GET /v1/notebook` with a bounded timeout, never a fixed sleep. No assertion prints a key.
//!
//! What changes:
//! - Python's `caplog` (DEBUG) is every line the api's runtime logged, at DEBUG
//!   (`containers_support::Logs`); a record's `getMessage()` is its line, message and fields.
//! - `api.client.__exit__` (the lifespan's end) is `RunningApi::shutdown`.
//!
//! Needs Docker: `cargo test -p vt-api --test containers_notebook_flow -- --ignored`.

mod containers_support;
mod ws_support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use containers_support::{
    Api, Logs, Mocked, Protocol, Seen, WireMock, api_settings, folder_files, front_matter, keys_in,
    keys_in_folder, session_notes, state, stub_answer, stub_mapping,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use vt_contracts::notebook::NotebookView;
use vt_contracts::ws::{ServerEvent, SessionReady};
use ws_support::{Frame, Socket, kind_of, open};

/// Built, not literals: secret scanners flag key-like literals.
fn env_key() -> String {
    format!("{}1101", "fake".repeat(3))
}
fn notes_key() -> String {
    format!("{}2202", "fake".repeat(3))
}
fn material_key() -> String {
    format!("{}3303", "fake".repeat(3))
}
fn notes_anthropic_key() -> String {
    format!("{}4404", "fake".repeat(3))
}

const ENV_MODEL: &str = "m-env";
const NOTES_MODEL: &str = "m-notes";
const NOTES_ANTHROPIC_MODEL: &str = "m-notes-claude";
const MATERIAL_MODEL: &str = "m-material";

/// Which model call a request is, by a phrase only its system prompt has (`teacher/prompts.rs`);
/// the mappings in `notebook_stubs/` match on the same phrases.
const CALLS: [(&str, &str); 6] = [
    ("friendly English conversation partner", "conversation"),
    ("corrections as JSON", "corrections"),
    ("You take notes for an English learner", "notes"),
    ("You plan study material", "plan"),
    ("You write fill-in-the-blank exercises", "exercises"),
    ("You write a short guide", "guide"),
];

const TURNS: [&str; 3] = [
    "I have went to the beach on Saturday",
    "The water were very cold but I swimmed a lot",
    "Can you make me a guide to the past simple?",
];

/// The output budget of every Notes call (`notebook_worker::NOTES_MAX_TOKENS`), as sent on the
/// wire.
const NOTES_MAX_TOKENS: u64 = 4096;

const TURN_TIMEOUT: Duration = Duration::from_secs(15);
/// Long enough never to fire on a working note-taker (the close grace for corrections in flight
/// is 10 s, and every test waits for its corrections first); a broken one fails instead of
/// hanging.
const NOTES_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(100);

/// Where the guide the learner asks for lands: `guides/<slug(category)>/<slug(title)>.md`.
const GUIDE_FILE: &str = "guides/grammar/the-past-simple.md";

fn notes_answer() -> Value {
    stub_answer("notes")
}
fn plan_guide() -> Value {
    stub_answer("plan-guide")
}
fn plan_exercises() -> Value {
    stub_answer("plan-exercises")
}
fn exercises_answer() -> Value {
    stub_answer("exercises")
}
fn correction() -> Value {
    stub_answer("corrections")
}
fn reply() -> String {
    stub_mapping("conversation")["response"]["body"]
        .as_str()
        .expect("the conversation's answer is text")
        .to_owned()
}

/// A JSON string's text (panics on anything else).
fn text(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("text expected: {value}"))
}

// ---------------------------------------------------------------- the mocked providers

fn env() -> Mocked {
    Mocked {
        owner: "env",
        name: "OpenAI-compatible (environment)",
        kind: "openai_compatible",
        protocol: Protocol::Openai,
        root: "/env/v1",
        key: env_key(),
    }
}

fn notes_provider() -> Mocked {
    Mocked {
        owner: "notes",
        name: "Notes (mock)",
        kind: "openai_compatible",
        protocol: Protocol::Openai,
        root: "/notes/v1",
        key: notes_key(),
    }
}

fn material_provider() -> Mocked {
    Mocked {
        owner: "material",
        name: "Material (mock)",
        kind: "openai_compatible",
        protocol: Protocol::Openai,
        root: "/material/v1",
        key: material_key(),
    }
}

fn notes_anthropic() -> Mocked {
    Mocked {
        owner: "notes-anthropic",
        name: "Notes on Claude (mock)",
        kind: "anthropic_compatible",
        protocol: Protocol::Anthropic,
        root: "/notes-anthropic",
        key: notes_anthropic_key(),
    }
}

/// Every key in play, and whose it is.
fn keys() -> Vec<(String, &'static str)> {
    [
        env(),
        notes_provider(),
        material_provider(),
        notes_anthropic(),
    ]
    .into_iter()
    .map(|mocked| (mocked.key, mocked.owner))
    .collect()
}

/// The environment's provider answers the conversation and its corrections.
async fn conversation_on_env(wiremock: &WireMock) {
    env().answers(wiremock, "conversation", ENV_MODEL, 0).await;
    env().answers(wiremock, "corrections", ENV_MODEL, 0).await;
}

// ---------------------------------------------------------------- what the mock received

/// Which model call a request was, by its system prompt; `None` when it is not one.
fn call_of(seen: &Seen) -> Option<&'static str> {
    CALLS
        .iter()
        .find(|(phrase, _)| seen.body.contains(phrase))
        .map(|(_, call)| *call)
}

/// The system prompt, on either protocol.
fn system_of(seen: &Seen) -> String {
    let request = seen.json();
    if let Some(system) = request.get("system") {
        // Messages API
        return match system {
            Value::String(system) => system.clone(),
            blocks => blocks
                .as_array()
                .expect("the system prompt's blocks")
                .iter()
                .map(|block| text(&block["text"]).to_owned())
                .collect(),
        };
    }
    request["messages"]
        .as_array()
        .expect("the messages")
        .iter()
        .filter(|message| message["role"] == "system")
        .map(|message| text(&message["content"]).to_owned())
        .collect()
}

/// One model call: which call, path, model, status.
type Call = (&'static str, String, Option<String>, u16);

/// Every model call, oldest first.
async fn calls(wiremock: &WireMock) -> Vec<Call> {
    wiremock
        .journal()
        .await
        .iter()
        .filter(|seen| seen.method == "POST")
        .filter_map(|seen| {
            call_of(seen).map(|call| (call, seen.path().to_owned(), seen.model(), seen.status))
        })
        .collect()
}

fn call(call: &'static str, path: &str, model: &str, status: u16) -> Call {
    (call, path.to_owned(), Some(model.to_owned()), status)
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort();
    items
}

// ---------------------------------------------------------------- the api

/// A `/ws/session` client that keeps every event it receives.
struct Conversation {
    socket: Socket,
}

impl Conversation {
    fn events(&self) -> Vec<ServerEvent> {
        self.socket.received_events()
    }

    fn kinds(&self) -> Vec<String> {
        self.socket.kinds()
    }

    /// One more frame, if one comes within `within`.
    async fn receive(&mut self, within: Duration) -> bool {
        match self.socket.try_next(within).await {
            None => false,
            Some(Frame::Text(_)) => true,
            Some(other) => panic!(
                "The api closed the session ({other:?}); it had sent {:?}",
                self.kinds()
            ),
        }
    }

    async fn until(&mut self, done: impl Fn(&[ServerEvent]) -> bool, what: &str) {
        let deadline = Instant::now() + TURN_TIMEOUT;
        while !done(&self.events()) {
            let left = deadline.saturating_duration_since(Instant::now());
            let received = !left.is_zero() && self.receive(left).await;
            assert!(
                received,
                "No {what} within {TURN_TIMEOUT:?}; the api sent {:?}",
                self.kinds()
            );
        }
    }

    /// Types `text`; this turn's events, up to its reply's metrics and its correction (so no
    /// correction is still in flight when the conversation ends).
    async fn turn(&mut self, text: &str) -> Vec<ServerEvent> {
        let start = self.events().len();
        self.socket
            .send_json(&json!({"type": "input.text", "v": 1, "text": text}))
            .await;
        let wanted = BTreeSet::from(["turn.metrics".to_owned(), "correction".to_owned()]);
        self.until(
            |events| {
                let seen: BTreeSet<String> = events[start..].iter().map(kind_of).collect();
                wanted.is_subset(&seen)
            },
            &format!("{wanted:?}"),
        )
        .await;
        self.events()[start..].to_vec()
    }

    fn ready(&self) -> SessionReady {
        match self.events().first() {
            Some(ServerEvent::SessionReady(ready)) => ready.clone(),
            other => panic!("session.ready first: {other:?}"),
        }
    }

    /// The conversation ends as the UI ends it: the socket closes (1000), with no `session.end`.
    async fn close(self) {
        self.socket.leave().await;
    }
}

/// A started session: `session.start` sent, `session.ready` received.
async fn conversation(api: &Api) -> Conversation {
    let url = format!("ws://{}/ws/session", api.address);
    let mut session = Conversation {
        socket: open(&url, &[]).await,
    };
    session
        .socket
        .send_json(&json!({"type": "session.start", "v": 1}))
        .await;
    session
        .until(|events| !events.is_empty(), "session.ready")
        .await;
    session
}

/// The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the mock:
/// nothing it calls leaves the test. Started again with the same `settings`, it is a new app on
/// the same database and learning folder.
fn settings(dir: &Path, wiremock: &WireMock) -> vt_api::config::Settings {
    let env = env();
    api_settings(
        dir,
        &[
            ("VT_LLM_PROVIDER", env.kind.to_owned()),
            ("VT_LLM_BASE_URL", env.base_url(wiremock)),
            ("VT_LLM_MODEL", ENV_MODEL.to_owned()),
            ("VT_LLM_API_KEY", env.key.clone()),
            (
                "VT_STT_BASE_URL",
                format!("{}/speech/v1", wiremock.base_url),
            ),
            (
                "VT_TTS_BASE_URL",
                format!("{}/speech/v1", wiremock.base_url),
            ),
            (
                "VT_STT_GPU_BASE_URL",
                format!("{}/speech-gpu/v1", wiremock.base_url),
            ),
        ],
    )
}

// ---------------------------------------------------------------- the learning folder

/// `check()` once it is not `None`; fails after [`NOTES_TIMEOUT`] with what the note-taker did:
/// the notebook's status, the folder and the model calls (no keys: the view redacts them, and the
/// calls are kinds and paths).
async fn eventually<T>(
    check: impl AsyncFn() -> Option<T>,
    what: &str,
    api: &Api,
    wiremock: &WireMock,
) -> T {
    let deadline = Instant::now() + NOTES_TIMEOUT;
    loop {
        if let Some(result) = check().await {
            return result;
        }
        if Instant::now() > deadline {
            let view = api.notebook().await;
            let files = folder_files(Path::new(&view.folder));
            panic!(
                "No {what} within {NOTES_TIMEOUT:?}: view {view:?}, files {files:?}, calls {:?}",
                calls(wiremock).await
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The view, once `notes` session notes are done, every file in `material` exists and no request
/// is left; `None` before. (A request is removed from `state.json` only after its file is written:
/// with the file there and no request left, its pass has finished.)
async fn settled(
    api: &Api,
    folder: &Path,
    notes: usize,
    material: &[&str],
) -> Option<NotebookView> {
    let written = session_notes(folder);
    if written.len() != notes
        || written
            .iter()
            .any(|note| front_matter(note).0["notes"] != "done")
    {
        return None;
    }
    if !material.iter().all(|path| folder.join(path).is_file()) {
        return None;
    }
    let view = api.notebook().await;
    (view.pending_notes == 0 && view.pending_requests == 0).then_some(view)
}

// ---------------------------------------------------------------- tests

/// Holds a three-turn conversation, closes it, and waits until its note is complete and the guide
/// the learner asked for is made. Checks what every Notes provider must give; returns the folder.
#[allow(clippy::too_many_lines, reason = "one Python helper, step by step")]
async fn conversation_to_note(
    api: &Api,
    wiremock: &WireMock,
    notes_on: &Mocked,
    notes_model: &str,
) -> PathBuf {
    let folder = PathBuf::from(api.notebook().await.folder);
    let mut session = conversation(api).await;
    let mut replies = Vec::new();
    for text in TURNS {
        for event in session.turn(text).await {
            if let ServerEvent::AssistantTextDone(done) = event {
                replies.push(done.text);
            }
        }
    }
    let ready = session.ready();
    session.close().await;
    assert_eq!(replies, vec![reply(); TURNS.len()]);
    assert_eq!(
        (ready.provider.as_str(), ready.model.as_str()),
        (env().name, ENV_MODEL)
    );

    let view = eventually(
        async || settled(api, &folder, 1, &[GUIDE_FILE]).await,
        "completed note and requested guide",
        api,
        wiremock,
    )
    .await;

    // Each call reached its own task's provider, with that task's model: the conversation and its
    // corrections only the environment's, the notes only Notes', the material only Material's.
    // Each stub also required its provider's own key.
    let made = calls(wiremock).await;
    let mut expected = Vec::new();
    for _ in TURNS {
        expected.push(call(
            "conversation",
            "/env/v1/chat/completions",
            ENV_MODEL,
            200,
        ));
        expected.push(call(
            "corrections",
            "/env/v1/chat/completions",
            ENV_MODEL,
            200,
        ));
    }
    expected.push(call("notes", &notes_on.chat_path(), notes_model, 200));
    expected.push(call(
        "plan",
        "/material/v1/chat/completions",
        MATERIAL_MODEL,
        200,
    ));
    expected.push(call(
        "guide",
        "/material/v1/chat/completions",
        MATERIAL_MODEL,
        200,
    ));
    assert_eq!(sorted(made.clone()), sorted(expected));
    // The note-taker ran after the conversation, never during a turn.
    let order: Vec<&str> = made.iter().map(|(call, ..)| *call).collect();
    assert_eq!(
        order[order.len().saturating_sub(3)..],
        ["notes", "plan", "guide"]
    );
    // The Notes model read the whole conversation, corrections included.
    let journal = wiremock.journal().await;
    let notes_requests: Vec<&Seen> = journal
        .iter()
        .filter(|seen| call_of(seen) == Some("notes") && seen.method == "POST")
        .collect();
    let [notes_request] = notes_requests[..] else {
        panic!("one Notes request: {}", notes_requests.len());
    };
    assert!(TURNS.iter().all(|text| notes_request.body.contains(text)));
    assert!(
        notes_request
            .body
            .contains(text(&correction()["corrected"]))
    );

    // The session note: written by the code, then completed by the Notes pass.
    let notes = session_notes(&folder);
    let [note] = &notes[..] else {
        panic!("one session note: {notes:?}");
    };
    let (meta, body) = front_matter(note);
    let answer = notes_answer();
    assert_eq!(meta["type"], "session");
    assert_eq!(
        (
            &meta["notes"],
            &meta["notes_attempts"],
            &meta["notes_error"]
        ),
        (&json!("done"), &json!(0), &Value::Null)
    );
    assert_eq!(
        (&meta["title"], &meta["summary"]),
        (&answer["title"], &answer["summary"])
    );
    assert_eq!(meta["topic"], "beach-holidays");
    let mistakes: Vec<&Value> = meta["mistakes"]
        .as_array()
        .expect("the note's mistakes")
        .iter()
        .map(|mistake| &mistake["key"])
        .collect();
    assert_eq!(mistakes, [&json!("past-simple-irregular")]);
    assert_eq!(meta["vocabulary"][0]["term"], "sunburnt");
    assert_eq!(meta["requests"], answer["requests"]);
    assert!(body.starts_with("\n## Conversation\n\n"), "{body}");
    for text in TURNS {
        assert!(body.contains(&format!("**You:** {text}\n")), "{body}");
    }
    let reply = reply();
    let corrected = correction()["corrected"].clone();
    assert_eq!(
        body.matches(&format!("**Tutor:** {reply}\n")).count(),
        TURNS.len()
    );
    // The stub's one correction quotes "have went": only the turns that hold it keep it, the
    // others' are discarded as quoting words the learner never wrote (grounding, 2026-12-18).
    let quoted = text(&correction()["items"][0]["original"]).to_owned();
    let grounded_turns = TURNS.iter().filter(|said| said.contains(&quoted)).count();
    assert_eq!(grounded_turns, 1);
    assert_eq!(
        body.matches(&format!("> **Correction:** {}\n", text(&corrected)))
            .count(),
        grounded_turns
    );

    // progress.md: created on first use, with the pass's goal, focus and advice.
    let (progress, _) = front_matter(&folder.join("progress.md"));
    assert_eq!(progress["type"], "progress");
    let goals: Vec<(&Value, &Value, &Value)> = progress["goals"]
        .as_array()
        .expect("the goals")
        .iter()
        .map(|goal| (&goal["id"], &goal["title"], &goal["status"]))
        .collect();
    assert_eq!(
        goals,
        [(
            &json!("g1"),
            &json!("Tell a story in the past"),
            &json!("active")
        )]
    );
    assert_eq!(progress["focus"], answer["progress"]["focus"]);
    assert_eq!(progress["advice"], answer["progress"]["advice"]);

    // The guide the learner asked for during the conversation.
    let (guide, guide_body) = front_matter(&folder.join(GUIDE_FILE));
    let plan = plan_guide();
    assert_eq!(
        (&guide["type"], &guide["title"], &guide["category"]),
        (&json!("guide"), &plan["title"], &plan["category"])
    );
    assert_eq!(guide["request"], "a guide to the past simple");
    assert!(guide_body.contains("## Irregular verbs"), "{guide_body}");
    let state = state(&folder);
    let created: Vec<(&Value, &Value)> = state["created"]
        .as_array()
        .expect("the created files")
        .iter()
        .map(|created| (&created["path"], &created["kind"]))
        .collect();
    assert_eq!(created, [(&json!(GUIDE_FILE), &json!("guide"))]);
    assert_eq!(
        (&state["requests"], &state["failed"]),
        (&json!([]), &json!([]))
    );

    assert_eq!(
        (
            view.pending_notes,
            view.pending_requests,
            view.failed_requests.len()
        ),
        (0, 0, 0)
    );
    assert_eq!(view.last_error, None);
    assert!(!view.state_rebuilt);
    assert_eq!(keys_in_folder(&folder, &keys()), []);
    folder
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn conversation_to_note_through_real_providers() {
    // test_notebook_flow.py:629-681: Notes and Material on their own providers, registered and
    // assigned through the REST API. A three-turn conversation closes; its note is completed on
    // the Notes provider, the guide the learner asked for is made on the Material provider, and
    // `progress.md` exists. The next conversation's tutor remembers it.
    let wiremock = WireMock::start().await;
    conversation_on_env(&wiremock).await;
    notes_provider()
        .answers(&wiremock, "notes", NOTES_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "plan-guide", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "guide", MATERIAL_MODEL, 0)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = Api::start(settings(dir.path(), &wiremock), &Logs::default(), &wiremock).await;
    let notes_id = api.register(&notes_provider()).await;
    api.assign("notes", &notes_id, NOTES_MODEL).await;
    let material_id = api.register(&material_provider()).await;
    api.assign("material", &material_id, MATERIAL_MODEL).await;

    let folder = conversation_to_note(&api, &wiremock, &notes_provider(), NOTES_MODEL).await;
    // On Chat Completions the note-taker leaves the output limit to the provider: OpenAI's
    // reasoning models refuse `max_tokens`, and a local server may count it against a small
    // context. (Only the Messages API, which needs a limit, gets the task's budget.)
    let mut note_taker: Vec<(&str, Value)> = wiremock
        .journal()
        .await
        .iter()
        .filter_map(|seen| {
            call_of(seen)
                .filter(|call| ["notes", "plan", "guide"].contains(call))
                .map(|call| {
                    let limit = seen.json().get("max_tokens").cloned();
                    (call, limit.unwrap_or_else(|| json!("no limit")))
                })
        })
        .collect();
    note_taker.sort_by_key(|(call, limit)| (*call, limit.to_string()));
    assert_eq!(
        note_taker,
        [
            ("guide", json!("no limit")),
            ("notes", json!("no limit")),
            ("plan", json!("no limit")),
        ]
    );

    // The next conversation starts with the learner's memory in the tutor's prompt.
    let calls_before = wiremock.journal().await.len();
    let mut session = conversation(&api).await;
    session.turn(TURNS[0]).await;
    session.close().await;
    let systems: Vec<String> = wiremock.journal().await[calls_before..]
        .iter()
        .filter(|seen| call_of(seen) == Some("conversation") && seen.method == "POST")
        .map(system_of)
        .collect();
    let [system] = &systems[..] else {
        panic!("one conversation call: {}", systems.len());
    };
    let answer = notes_answer();
    assert!(system.contains("Tell a story in the past"), "{system}");
    assert!(
        system.contains(text(&answer["progress"]["focus"])),
        "{system}"
    );
    assert!(
        system.contains("Irregular past simple (1 session)"),
        "{system}"
    );
    assert!(system.contains(text(&answer["summary"])), "{system}");
    // Its own note is completed too before the api stops (the same answer asks for the guide
    // again: asking again means the learner wants it).
    eventually(
        async || {
            settled(
                &api,
                &folder,
                2,
                &[GUIDE_FILE, "guides/grammar/the-past-simple-2.md"],
            )
            .await
        },
        "second completed note",
        &api,
        &wiremock,
    )
    .await;
    api.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn material_request_via_api_reaches_material_provider() {
    // test_notebook_flow.py:684-735: `POST /v1/notebook/requests` queues the request; the
    // note-taker plans it, then writes the exercises, both on the Material provider, and
    // `exercises/<key>.md` appears. Nothing else is asked of any model.
    let wiremock = WireMock::start().await;
    material_provider()
        .answers(&wiremock, "plan-exercises", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "exercises", MATERIAL_MODEL, 0)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = Api::start(settings(dir.path(), &wiremock), &Logs::default(), &wiremock).await;
    let material_id = api.register(&material_provider()).await;
    api.assign("material", &material_id, MATERIAL_MODEL).await;
    let folder = PathBuf::from(api.notebook().await.folder);
    let request = "Exercises on phrasal verbs, please";

    let queued = api
        .call(
            reqwest::Method::POST,
            "/v1/notebook/requests",
            Some(&json!({"text": request})),
        )
        .await;

    assert_eq!(queued.status, 202, "{}", queued.text);
    serde_json::from_str::<NotebookView>(&queued.text)
        .unwrap_or_else(|error| panic!("not a notebook view ({error}): {}", queued.text));
    let exercises_file = format!("exercises/{}.md", text(&plan_exercises()["key"]));
    let view = eventually(
        async || settled(&api, &folder, 0, &[exercises_file.as_str()]).await,
        "requested exercises",
        &api,
        &wiremock,
    )
    .await;
    assert_eq!(
        calls(&wiremock).await,
        [
            call("plan", "/material/v1/chat/completions", MATERIAL_MODEL, 200),
            call(
                "exercises",
                "/material/v1/chat/completions",
                MATERIAL_MODEL,
                200
            ),
        ]
    );
    let journal = wiremock.journal().await;
    let asked: Vec<&Seen> = journal
        .iter()
        .filter(|seen| matches!(call_of(seen), Some("plan" | "exercises")))
        .collect();
    let [plan_request, exercises_request] = asked[..] else {
        panic!("a plan and an exercises request: {}", asked.len());
    };
    assert!(plan_request.body.contains(request));
    assert!(exercises_request.body.contains(request));

    let (meta, body) = front_matter(&folder.join(&exercises_file));
    assert_eq!(meta["type"], "exercises");
    assert!(body.contains("## Set 1 · "), "{body}");
    let answer = exercises_answer();
    let items = answer["items"].as_array().expect("the exercise items");
    for (number, item) in (1..).zip(items) {
        assert!(
            body.contains(&format!("{number}. {}\n", text(&item["prompt"]))),
            "{body}"
        );
    }
    assert_eq!(body.matches("> [!success]- Solution").count(), items.len());
    let state = state(&folder);
    let created: Vec<(&Value, &Value)> = state["created"]
        .as_array()
        .expect("the created files")
        .iter()
        .map(|created| (&created["path"], &created["kind"]))
        .collect();
    assert_eq!(created, [(&json!(exercises_file), &json!("exercises"))]);
    let recorded: Vec<(Value, Value)> = state["items"]
        .as_array()
        .expect("the recorded items")
        .iter()
        .map(|item| (item["path"].clone(), item["prompt"].clone()))
        .collect();
    let expected: Vec<(Value, Value)> = items
        .iter()
        .map(|item| (json!(exercises_file), item["prompt"].clone()))
        .collect();
    assert_eq!(recorded, expected);
    assert_eq!(
        (&state["requests"], &state["failed"]),
        (&json!([]), &json!([]))
    );
    assert_eq!(
        (
            view.pending_requests,
            view.failed_requests.len(),
            view.last_error.as_deref()
        ),
        (0, 0, None)
    );
    // No session note (there was no conversation) and no progress.md (no Notes pass).
    assert_eq!(
        folder_files(&folder),
        [".tutor/state.json".to_owned(), exercises_file]
    );
    api.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn notes_over_anthropic_protocol() {
    // test_notebook_flow.py:738-756: the Notes task on a Messages API provider: the note is
    // completed the same way, and the request asks for the Notes pass's own output budget
    // (`NOTES_MAX_TOKENS`), not the adapter's 1024-token default, which cuts a long note's JSON.
    let wiremock = WireMock::start().await;
    conversation_on_env(&wiremock).await;
    notes_anthropic()
        .answers(&wiremock, "notes", NOTES_ANTHROPIC_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "plan-guide", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "guide", MATERIAL_MODEL, 0)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = Api::start(settings(dir.path(), &wiremock), &Logs::default(), &wiremock).await;
    let notes_id = api.register(&notes_anthropic()).await;
    api.assign("notes", &notes_id, NOTES_ANTHROPIC_MODEL).await;
    let material_id = api.register(&material_provider()).await;
    api.assign("material", &material_id, MATERIAL_MODEL).await;

    conversation_to_note(&api, &wiremock, &notes_anthropic(), NOTES_ANTHROPIC_MODEL).await;

    let journal = wiremock.journal().await;
    let notes_requests: Vec<&Seen> = journal
        .iter()
        .filter(|seen| call_of(seen) == Some("notes"))
        .collect();
    let [notes_request] = notes_requests[..] else {
        panic!("one Notes request: {}", notes_requests.len());
    };
    assert_eq!(notes_request.path(), "/notes-anthropic/v1/messages");
    assert!(system_of(notes_request).contains("You take notes for an English learner"));
    assert_eq!(notes_request.json()["max_tokens"], json!(NOTES_MAX_TOKENS));
    api.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn failing_notes_provider_keeps_note_pending_until_restart() {
    // test_notebook_flow.py:759-841: the Notes provider answers 500, repeating the key it was
    // sent. The note stays pending with the error, keyless, and the conversation is not lost. A
    // restart on the same folder and database, with the provider fixed, completes it.
    let wiremock = WireMock::start().await;
    let logs = Logs::default();
    conversation_on_env(&wiremock).await;
    notes_provider()
        .answers(&wiremock, "notes-fails", NOTES_MODEL, 0)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let settings = settings(dir.path(), &wiremock);
    let api = Api::start(settings.clone(), &logs, &wiremock).await;
    let notes_id = api.register(&notes_provider()).await;
    api.assign("notes", &notes_id, NOTES_MODEL).await;
    let material_id = api.register(&material_provider()).await;
    api.assign("material", &material_id, MATERIAL_MODEL).await;
    let folder = PathBuf::from(api.notebook().await.folder);

    let mut session = conversation(&api).await;
    session.turn(TURNS[0]).await;
    session.close().await;

    let failed_once = async || {
        let notes = session_notes(&folder);
        let meta = front_matter(notes.first()?).0;
        (meta["notes_attempts"].as_i64()? >= 1).then_some(meta)
    };
    let meta = eventually(failed_once, "failed Notes pass", &api, &wiremock).await;
    let notes = session_notes(&folder);
    let [note] = &notes[..] else {
        panic!("one session note: {notes:?}");
    };
    assert_eq!(
        (&meta["notes"], &meta["notes_attempts"]),
        (&json!("pending"), &json!(1))
    );
    let notes_error = text(&meta["notes_error"]);
    assert!(notes_error.contains("500"), "{notes_error}");
    // The provider's words reached the note, key replaced.
    assert!(notes_error.contains("[API key]"), "{notes_error}");
    assert!(meta.get("title").is_none(), "{meta}");
    let (_, body) = front_matter(note);
    // The conversation is on disk all the same.
    assert!(body.contains(&format!("**You:** {}\n", TURNS[0])), "{body}");
    let (view, first_view) = api.notebook_answer().await;
    assert_eq!(view.pending_notes, 1);
    let last_error = view.last_error.as_deref().expect("a last error");
    assert!(last_error.contains("[API key]"), "{last_error}");
    let notes_calls: Vec<Call> = calls(&wiremock)
        .await
        .into_iter()
        .filter(|(call, ..)| *call == "notes")
        .collect();
    assert_eq!(
        notes_calls,
        [call(
            "notes",
            "/notes/v1/chat/completions",
            NOTES_MODEL,
            500
        )]
    );
    assert_eq!(keys_in_folder(&folder, &keys()), []);

    // Restart: this app stops; a new one opens the same database (the providers and tasks are
    // saved there) and the same folder, with the provider fixed.
    api.stop().await;
    wiremock.reset().await;
    notes_provider()
        .answers(&wiremock, "notes", NOTES_MODEL, 0)
        .await;
    // The answer asks for it.
    material_provider()
        .answers(&wiremock, "plan-guide", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "guide", MATERIAL_MODEL, 0)
        .await;
    let restarted = Api::start(settings, &logs, &wiremock).await;

    let view = eventually(
        async || settled(&restarted, &folder, 1, &[GUIDE_FILE]).await,
        "note completed after the restart",
        &restarted,
        &wiremock,
    )
    .await;
    assert_eq!(session_notes(&folder), std::slice::from_ref(note));
    let (meta, after) = front_matter(note);
    assert_eq!(
        (&meta["notes"], &meta["notes_error"], &meta["title"]),
        (&json!("done"), &Value::Null, &notes_answer()["title"])
    );
    // The failed attempt stays counted.
    assert_eq!(meta["notes_attempts"], 1);
    // The transcript is never rewritten.
    assert_eq!(after, body);
    assert!(folder.join("progress.md").is_file());
    let made = calls(&wiremock).await;
    let notes_calls: Vec<&Call> = made.iter().filter(|(call, ..)| *call == "notes").collect();
    assert_eq!(
        notes_calls,
        [&call(
            "notes",
            "/notes/v1/chat/completions",
            NOTES_MODEL,
            200
        )]
    );
    assert!(
        !made
            .iter()
            .any(|(call, ..)| ["conversation", "corrections"].contains(call)),
        "{made:?}"
    );
    assert_eq!(
        (
            view.pending_notes,
            view.pending_requests,
            view.last_error.as_deref()
        ),
        (0, 0, None)
    );
    assert_eq!(keys_in_folder(&folder, &keys()), []);

    let (_, after_restart) = restarted.notebook_answer().await;
    restarted.stop().await;
    let logged = logs.text();
    let places = [
        ("first view".to_owned(), first_view),
        ("view after the restart".to_owned(), after_restart),
        ("the api's log".to_owned(), logged.clone()),
    ];
    assert_eq!(keys_in(&places, &keys()), []);
    assert!(
        logged.lines().any(|line| line.contains("[API key]")),
        "no log line holds the provider's words, key replaced"
    );
}
