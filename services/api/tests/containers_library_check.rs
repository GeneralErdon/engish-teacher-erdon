//! The library's "Check answers" through the real api and its real clients, against a recording
//! mock: translated from `tests/containers/test_library_check.py`.
//!
//! The api is the production wiring (`containers_support::Api`: `server::start`, the real
//! adapters, a database and the learning folder in a temporary directory, `VT_*` variables alone).
//! The exercise file is made the way the note-taker makes one: a material request on the Material
//! provider, so the file and its records in `.tutor/state.json` are the agent's own. The learner
//! then fills blanks through `PUT /v1/library/file` and presses "Check answers" (`POST
//! /v1/library/check`): exact answers are graded at once, the rest go to the note-taker's check
//! job on the Notes provider.
//!
//! `WireMock` (`containers_support`, the image `tests/containers/conftest.py` names) imitates each
//! provider under its own path prefix, answering only its own key, built at run time:
//! - `/env/v1`: the environment's provider (`VT_LLM_*`), which nothing here should call;
//! - `/notes/v1` and `/material/v1`: the Notes and Material tasks' providers (Chat Completions);
//! - `/notes-anthropic`: a Notes provider on the Messages API.
//!
//! What each model says lives in `tests/containers/notebook_stubs/`, read in place (see
//! `containers_notebook_flow.rs`): `check.json` judges the answers, `check-fails.json` is a 500
//! that repeats the key it was sent, `check-not-json.json` is an answer that is not valid JSON.
//!
//! The check job runs on the api's own runtime: the tests poll `GET /v1/library/file` with a
//! bounded timeout, never a fixed sleep. No assertion prints a key.
//!
//! What changes: each case of a parametrized test is a test of its own, named after its id.
//!
//! Needs Docker: `cargo test -p vt-api --test containers_library_check -- --ignored`.

mod containers_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use containers_support::{
    Answer, Api, Logs, Mocked, Protocol, Seen, WireMock, api_settings, keys_in, keys_in_folder,
    state, stub_answer,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use vt_api::pystr;
use vt_contracts::library::{LibraryFile, NoteKind};
use vt_contracts::notebook::NotebookView;

/// Built, not literals: secret scanners flag key-like literals. The same providers as
/// `containers_notebook_flow.rs`, with the same keys.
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

/// Not the defaults (B1, `es`): the check prompt must carry the learner's own profile.
const LEARNER_LEVEL: &str = "A2";
const LEARNER_L1: &str = "pt";

/// Which model call a request is, by a phrase only its system prompt has (`teacher/prompts.rs`);
/// the mappings in `notebook_stubs/` match on the same phrases.
const CALLS: [(&str, &str); 5] = [
    ("You check an English learner", "check"),
    ("You plan study material", "plan"),
    ("You write fill-in-the-blank exercises", "exercises"),
    ("friendly English conversation partner", "conversation"),
    ("You take notes for an English learner", "notes"),
];

/// The output budget of every Notes call, the check included, as the Messages API sends it.
const NOTES_MAX_TOKENS: u64 = 4096;

/// How long the Notes model takes to judge: long enough that the check is still pending when the
/// api answers, and when the learner reads or edits the file meanwhile.
const CHECK_DELAY_MS: u64 = 1500;
/// The slower model of the test that edits the file while the check runs.
const EDIT_DELAY_MS: u64 = 4000;

const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(100);

const BLANK: &str = "____";

/// The plan's key: the exercise file is `exercises/<key>.md`.
fn key() -> String {
    text(&stub_answer("plan-exercises")["key"]).to_owned()
}

fn exercises_file() -> String {
    format!("exercises/{}.md", key())
}

/// The exercise items the Material model writes: `(prompt, accepted answers)`.
fn items() -> Vec<(String, Vec<String>)> {
    stub_answer("exercises")["items"]
        .as_array()
        .expect("the exercise items")
        .iter()
        .map(|item| {
            let answers = item["answers"]
                .as_array()
                .expect("an item's answers")
                .iter()
                .map(|answer| text(answer).to_owned())
                .collect();
            (text(&item["prompt"]).to_owned(), answers)
        })
        .collect()
}

/// `<key>/<set>/<number>`: the agent's record ids, one set.
fn ids() -> Vec<String> {
    (1..=items().len())
        .map(|number| format!("{}/1/{number}", key()))
        .collect()
}

/// The Notes model's explanation of each item it judges.
fn why() -> BTreeMap<String, String> {
    stub_answer("check")["verdicts"]
        .as_array()
        .expect("the verdicts")
        .iter()
        .map(|verdict| {
            (
                text(&verdict["item"]).to_owned(),
                text(&verdict["explanation"]).to_owned(),
            )
        })
        .collect()
}

// What the learner writes in the blanks: two exact answers (an accepted answer other than the
// first, and different case), one right answer the file does not list, and one wrong answer.
// Item 5 stays blank.
const TURN_OFF: (usize, &str) = (1, "turn off");
const GET_UP: (usize, &str) = (2, "Get up");
const TAKE_CARE_OF: (usize, &str) = (3, "take care of");
const GIVED_UP: (usize, &str) = (4, "gived up");
const ANSWERS: [(usize, &str); 4] = [TURN_OFF, GET_UP, TAKE_CARE_OF, GIVED_UP];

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

/// The Notes model of each Notes provider.
fn notes_model(notes_on: &Mocked) -> &'static str {
    if notes_on.owner == notes_anthropic().owner {
        NOTES_ANTHROPIC_MODEL
    } else {
        NOTES_MODEL
    }
}

// ---------------------------------------------------------------- what the mock received

/// Which model call a request was, by its system prompt; `None` when it is not one.
fn call_of(seen: &Seen) -> Option<&'static str> {
    CALLS
        .iter()
        .find(|(phrase, _)| seen.body.contains(phrase))
        .map(|(_, call)| *call)
}

/// Every model call, oldest first: (which call, path, status).
async fn calls(wiremock: &WireMock) -> Vec<(&'static str, String, u16)> {
    wiremock
        .journal()
        .await
        .iter()
        .filter(|seen| seen.method == "POST")
        .filter_map(|seen| call_of(seen).map(|call| (call, seen.path().to_owned(), seen.status)))
        .collect()
}

async fn check_requests(wiremock: &WireMock) -> Vec<Seen> {
    wiremock
        .journal()
        .await
        .into_iter()
        .filter(|seen| call_of(seen) == Some("check"))
        .collect()
}

// ---------------------------------------------------------------- the api

fn library_file(answer: &Answer) -> LibraryFile {
    serde_json::from_str(&answer.text)
        .unwrap_or_else(|error| panic!("not a library file ({error}): {}", answer.text))
}

/// The library's routes, as the UI calls them.
impl Api {
    async fn file(&self) -> LibraryFile {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", &exercises_file())
            .finish();
        let answer = self
            .call(
                reqwest::Method::GET,
                &format!("/v1/library/file?{query}"),
                None,
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        library_file(&answer)
    }

    async fn put(&self, text: &str, version: Option<&str>) -> Answer {
        let body = json!({"path": exercises_file(), "text": text, "version": version});
        self.call(reqwest::Method::PUT, "/v1/library/file", Some(&body))
            .await
    }

    /// `PUT` the exercise file over `version`, as the learner's editor does.
    async fn write(&self, text: &str, version: Option<&str>) -> LibraryFile {
        let answer = self.put(text, version).await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        library_file(&answer)
    }

    /// Press "Check answers".
    async fn check(&self) -> LibraryFile {
        let body = json!({"path": exercises_file()});
        let answer = self
            .call(reqwest::Method::POST, "/v1/library/check", Some(&body))
            .await;
        assert_eq!(answer.status, 202, "{}", answer.text);
        library_file(&answer)
    }
}

/// The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the mock,
/// Material on its own provider and Notes on `notes_on`.
async fn start(dir: &Path, wiremock: &WireMock, notes_on: &Mocked) -> Api {
    let env = env();
    let settings = api_settings(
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
            ("VT_LEARNER_LEVEL", LEARNER_LEVEL.to_owned()),
            ("VT_LEARNER_L1", LEARNER_L1.to_owned()),
        ],
    );
    let api = Api::start(settings, &Logs::default(), wiremock).await;
    let material_id = api.register(&material_provider()).await;
    api.assign("material", &material_id, MATERIAL_MODEL).await;
    let notes_id = api.register(notes_on).await;
    api.assign("notes", &notes_id, notes_model(notes_on)).await;
    api
}

// ---------------------------------------------------------------- the learning folder

/// `check()` once it is not `None`; fails after [`TIMEOUT`] with the notebook's status, the
/// file's and the model calls (no keys: the views redact them, and the calls are kinds and
/// paths).
async fn eventually<T>(
    check: impl AsyncFn() -> Option<T>,
    what: &str,
    api: &Api,
    wiremock: &WireMock,
) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(result) = check().await {
            return result;
        }
        if Instant::now() > deadline {
            let view = api.notebook().await;
            let exercises = Path::new(&view.folder).join(exercises_file());
            let library = if exercises.is_file() {
                let mut file = api.file().await;
                file.text = String::new();
                Some(file)
            } else {
                None
            };
            panic!(
                "No {what} within {TIMEOUT:?}: view {view:?}, file {library:?}, calls {:?}",
                calls(wiremock).await
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

type Verdicts = BTreeMap<String, Option<String>>;

/// The agent's records of the exercise file, `.tutor/state.json` as on disk: id → verdict.
fn state_verdicts(folder: &Path) -> Verdicts {
    state(folder)["items"]
        .as_array()
        .expect("the recorded items")
        .iter()
        .filter(|item| item["path"] == exercises_file().as_str())
        .map(|item| {
            (
                text(&item["id"]).to_owned(),
                item["verdict"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn view_verdicts(view: &LibraryFile) -> Verdicts {
    view.items
        .iter()
        .map(|item| {
            let verdict = item.verdict.map(|verdict| {
                text(&serde_json::to_value(verdict).expect("a verdict as JSON")).to_owned()
            });
            (item.id.clone(), verdict)
        })
        .collect()
}

/// Every item's verdict: the ones given by number (`(3, "right")`), `None` for the rest.
fn verdicts(judged: &[(usize, &str)]) -> Verdicts {
    ids()
        .into_iter()
        .map(|id| {
            let number: usize = id
                .rsplit('/')
                .next()
                .and_then(|number| number.parse().ok())
                .expect("an item number");
            let verdict = judged
                .iter()
                .find(|(judged, _)| *judged == number)
                .map(|(_, verdict)| (*verdict).to_owned());
            (id, verdict)
        })
        .collect()
}

/// The note-taker makes `exercises/phrasal-verbs.md` from a material request, on the Material
/// provider, and records its items; the folder.
async fn make_exercises(api: &Api, wiremock: &WireMock) -> PathBuf {
    let folder = PathBuf::from(api.notebook().await.folder);
    let queued = api
        .call(
            reqwest::Method::POST,
            "/v1/notebook/requests",
            Some(&json!({"text": "Phrasal verbs, please"})),
        )
        .await;
    assert_eq!(queued.status, 202, "{}", queued.text);

    let made = async || -> Option<NotebookView> {
        if !folder.join(exercises_file()).is_file() {
            return None;
        }
        let view = api.notebook().await;
        (view.pending_requests == 0).then_some(view)
    };
    let view = eventually(made, "exercise file", api, wiremock).await;
    assert_eq!(
        (view.failed_requests.len(), view.last_error.as_deref()),
        (0, None)
    );
    // Every item recorded, none judged.
    assert_eq!(state_verdicts(&folder), verdicts(&[]));
    folder
}

/// Item `number`'s line, its blank filled with `answer` (left blank with `None`).
fn item_line(number: usize, answer: Option<&str>) -> String {
    let items = items();
    let prompt = &items[number - 1].0;
    match answer {
        None => format!("{number}. {prompt}\n"),
        Some(answer) => format!("{number}. {}\n", prompt.replace(BLANK, answer)),
    }
}

fn replaced(text: &str, old: &str, new: &str) -> String {
    assert_eq!(
        text.matches(old).count(),
        1,
        "{old:?} is not in the file once"
    );
    text.replace(old, new)
}

/// `text` with the blanks of these items filled in, as the learner writes them.
fn filled(text: &str, answers: &[(usize, &str)]) -> String {
    let mut text = text.to_owned();
    for (number, answer) in answers {
        text = replaced(
            &text,
            &item_line(*number, None),
            &item_line(*number, Some(answer)),
        );
    }
    text
}

/// Python's `line.strip()` starts with `✓` or `✗`.
fn is_verdict(line: &str) -> bool {
    let line = pystr::strip(line);
    line.starts_with('✓') || line.starts_with('✗')
}

/// The line under each item when it is a verdict (`✓`, `✗ …`), stripped; else `None`.
fn verdict_lines(text: &str) -> BTreeMap<usize, Option<String>> {
    let lines = pystr::splitlines(text, false);
    (1..=items().len())
        .map(|number| {
            let starts: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.starts_with(&format!("{number}. ")))
                .map(|(index, _)| index)
                .collect();
            let [index] = starts[..] else {
                panic!("item {number} is not in the file once: {text}");
            };
            let under = lines.get(index + 1).map_or("", |line| pystr::strip(line));
            (number, is_verdict(under).then(|| under.to_owned()))
        })
        .collect()
}

/// `text` with every verdict line taken out: what the learner wrote.
fn without_verdicts(text: &str) -> String {
    pystr::splitlines(text, true)
        .into_iter()
        .filter(|line| !is_verdict(line))
        .collect()
}

/// The verdict lines expected, by item number.
fn lines(expected: [Option<&str>; 5]) -> BTreeMap<usize, Option<String>> {
    (1..)
        .zip(expected)
        .map(|(number, line)| (number, line.map(str::to_owned)))
        .collect()
}

/// The file once no check is queued or running for it; `None` before.
async fn done(api: &Api) -> Option<LibraryFile> {
    let view = api.file().await;
    (!view.checking).then_some(view)
}

/// The learner fills four blanks through the library (two exact answers, two for the model) and
/// presses "Check answers": what they wrote, and the `202`.
async fn fill_and_check(api: &Api) -> (String, LibraryFile) {
    let before = api.file().await;
    assert_eq!(
        (
            before.kind,
            before.checkable,
            before.checking,
            before.check_error.as_deref()
        ),
        (NoteKind::Exercises, 0, false, None)
    );
    let written = filled(&before.text, &ANSWERS);
    let saved = api.write(&written, Some(&before.version)).await;
    assert_eq!(saved.text, written);
    assert_eq!(saved.checkable, 4);
    (written, api.check().await)
}

/// `✗ <first accepted answer of item 4>: <the model's why>`.
fn wrong_line() -> String {
    format!("✗ {}: {}", items()[3].1[0], why()[&ids()[3]])
}

// ---------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn check_answers_through_the_notes_provider_openai() {
    // test_library_check.py:543-638, `openai`.
    check_answers_through_the_notes_provider(&notes_provider()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn check_answers_through_the_notes_provider_anthropic() {
    // test_library_check.py:543-638, `anthropic`.
    check_answers_through_the_notes_provider(&notes_anthropic()).await;
}

/// The learner fills four blanks and presses "Check answers". The two exact answers get `✓` in
/// the `202` itself; the other two go to the check job, which asks the Notes model once, over its
/// own protocol, and writes its verdicts under the answers it judged: `✓`, and `✗ <expected>:
/// <why>`. Pressing again while it checks asks nothing more. The records get their verdicts and
/// nothing is left to check.
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn check_answers_through_the_notes_provider(notes_on: &Mocked) {
    let wiremock = WireMock::start().await;
    material_provider()
        .answers(&wiremock, "plan-exercises", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "exercises", MATERIAL_MODEL, 0)
        .await;
    let model = notes_model(notes_on);
    notes_on
        .answers(&wiremock, "check", model, CHECK_DELAY_MS)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = start(dir.path(), &wiremock, notes_on).await;
    let folder = make_exercises(&api, &wiremock).await;

    let (written, accepted) = fill_and_check(&api).await;

    // Exact answers are graded at once, before the api answers; the rest are queued.
    assert_eq!(
        verdict_lines(&accepted.text),
        lines([Some("✓"), Some("✓"), None, None, None])
    );
    assert_eq!(without_verdicts(&accepted.text), written);
    let graded = verdicts(&[(1, "right"), (2, "right")]);
    assert_eq!(view_verdicts(&accepted), graded);
    assert_eq!(state_verdicts(&folder), graded);
    assert_eq!(
        (
            accepted.checkable,
            accepted.checking,
            accepted.check_error.as_deref()
        ),
        (2, true, None)
    );
    // Pressing again while the model judges: nothing new is graded, and nothing is asked twice.
    let again = api.check().await;
    assert_eq!(again.text, accepted.text);
    assert_eq!((again.checkable, again.checking), (2, true));

    let done = eventually(async || done(&api).await, "finished check", &api, &wiremock).await;

    let wrong = wrong_line();
    assert_eq!(
        verdict_lines(&done.text),
        lines([
            Some("✓"),
            Some("✓"),
            Some("✓"),
            Some(&wrong),
            None, // never filled: the model's verdict for it is not written
        ])
    );
    // Nothing but the verdict lines changed.
    assert_eq!(without_verdicts(&done.text), written);
    for number in 1..=items().len() {
        let answer = ANSWERS
            .iter()
            .find(|(answered, _)| *answered == number)
            .map(|(_, answer)| *answer);
        assert_eq!(done.text.matches(&item_line(number, answer)).count(), 1);
    }
    let judged = verdicts(&[(1, "right"), (2, "right"), (3, "right"), (4, "wrong")]);
    assert_eq!(view_verdicts(&done), judged);
    assert_eq!(state_verdicts(&folder), judged);
    assert_eq!(
        (done.checkable, done.checking, done.check_error.as_deref()),
        (0, false, None)
    );
    assert_eq!(api.notebook().await.last_error, None);

    // One Notes call, on the Notes provider, for the two answers the code could not grade.
    assert_eq!(
        calls(&wiremock).await,
        [
            ("plan", material_provider().chat_path(), 200),
            ("exercises", material_provider().chat_path(), 200),
            ("check", notes_on.chat_path(), 200),
        ]
    );
    let checks = check_requests(&wiremock).await;
    let [seen] = &checks[..] else {
        panic!("one check request: {}", checks.len());
    };
    let request = seen.json();
    assert_eq!(request["model"], model);
    assert_eq!(request["stream"], true);
    let (system, turns) = if notes_on.protocol == Protocol::Anthropic {
        // The Messages API needs a limit: the Notes budget, not the adapter's 1024 default.
        assert_eq!(request["max_tokens"], json!(NOTES_MAX_TOKENS));
        (
            text(&request["system"]).to_owned(),
            request["messages"].clone(),
        )
    } else {
        // Chat Completions leaves the output limit to the provider (`containers_notebook_flow`).
        assert!(request.get("max_tokens").is_none(), "{request}");
        assert!(request.get("max_completion_tokens").is_none(), "{request}");
        let messages = request["messages"].as_array().expect("the messages");
        let [first, turns @ ..] = &messages[..] else {
            panic!("no messages: {request}");
        };
        assert_eq!(first["role"], "system");
        (
            text(&first["content"]).to_owned(),
            Value::Array(turns.to_vec()),
        )
    };
    assert!(
        system.starts_with(&format!(
            "You check an English learner's answers (CEFR level {LEARNER_LEVEL}) to \
             fill-in-the-blank exercises."
        )),
        "{system}"
    );
    assert!(
        system.contains(&format!(
            "with one short explanation in the learner's native language (ISO 639 code \
             `{LEARNER_L1}`)."
        )),
        "{system}"
    );
    assert!(
        system.contains("Reply with JSON only, no other text, in exactly this shape:"),
        "{system}"
    );
    assert!(
        system.ends_with(
            r#"{"verdicts": [{"item": "<item id>", "correct": true, "explanation": "<why, briefly>"}]}"#
        ),
        "{system}"
    );
    let items = items();
    let ids = ids();
    let asked: Vec<String> = [TAKE_CARE_OF, GIVED_UP]
        .iter()
        .map(|(number, answer)| {
            let (prompt, accepted) = &items[number - 1];
            format!(
                "{} | {prompt} | {} | {answer}",
                ids[number - 1],
                accepted.join(" / ")
            )
        })
        .collect();
    assert_eq!(
        turns,
        json!([{
            "role": "user",
            "content": format!(
                "Exercise items to check (id | prompt | accepted answers | learner's answer):\n{}",
                asked.join("\n")
            ),
        }])
    );
    assert_eq!(keys_in_folder(&folder, &keys()), []);
    api.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn failed_check_is_reported_and_leaves_the_file_alone_http_500() {
    // test_library_check.py:641-712, `http-500`.
    failed_check_is_reported_and_leaves_the_file_alone(
        "check-fails",
        1,
        "The provider failed (HTTP 500): ",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn failed_check_is_reported_and_leaves_the_file_alone_invalid_json() {
    // test_library_check.py:641-712, `invalid-json`.
    failed_check_is_reported_and_leaves_the_file_alone(
        "check-not-json",
        2,
        "The JSON is not valid: ",
    )
    .await;
}

/// The Notes model fails: it answers 500, repeating the key it was sent, or answers with JSON
/// that does not parse, twice (the answer and its one retry). The exact answers stay graded; no
/// model verdict line is written; the file shows `check_error` and the note-taker `last_error`,
/// both keyless. The next check, with the model fixed, clears the error and writes the verdicts.
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn failed_check_is_reported_and_leaves_the_file_alone(
    stub: &str,
    calls: usize,
    reason: &str,
) {
    let wiremock = WireMock::start().await;
    material_provider()
        .answers(&wiremock, "plan-exercises", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "exercises", MATERIAL_MODEL, 0)
        .await;
    notes_provider()
        .answers(&wiremock, stub, NOTES_MODEL, 0)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = start(dir.path(), &wiremock, &notes_provider()).await;
    let folder = make_exercises(&api, &wiremock).await;

    let (written, accepted) = fill_and_check(&api).await;

    let failed = async || {
        let view = done(&api).await?;
        view.check_error.is_some().then_some(view)
    };
    let view = eventually(failed, "failed check", &api, &wiremock).await;
    // The exact answers' `✓` only, written before the call.
    assert_eq!(view.text, accepted.text);
    assert_eq!(
        verdict_lines(&view.text),
        lines([Some("✓"), Some("✓"), None, None, None])
    );
    assert_eq!(without_verdicts(&view.text), written);
    let graded = verdicts(&[(1, "right"), (2, "right")]);
    assert_eq!(view_verdicts(&view), graded);
    assert_eq!(state_verdicts(&folder), graded);
    // Still there to check.
    assert_eq!((view.checkable, view.checking), (2, false));
    let check_error = view.check_error.clone().expect("a check error");
    assert!(check_error.starts_with(reason), "{check_error}");
    let last_error = api
        .notebook()
        .await
        .last_error
        .expect("the note-taker's last error");
    assert!(
        last_error.starts_with(&format!(
            "Answers in {} could not be checked: ",
            exercises_file()
        )),
        "{last_error}"
    );
    assert!(
        last_error.contains(check_error.trim_end_matches(['.', ' '])),
        "{last_error}"
    );
    let checks = check_requests(&wiremock).await;
    let status = if stub == "check-fails" { 500 } else { 200 };
    let answered: Vec<(String, u16)> = checks
        .iter()
        .map(|seen| (seen.path().to_owned(), seen.status))
        .collect();
    assert_eq!(
        answered,
        vec![(notes_provider().chat_path(), status); calls]
    );
    if stub == "check-fails" {
        // The provider's words arrive, its key replaced.
        assert!(check_error.contains("[API key]"), "{check_error}");
    } else {
        assert!(
            checks[1]
                .body
                .contains("That answer could not be used: The JSON is not valid"),
            "{}",
            checks[1].body
        );
    }
    let places = [
        ("check_error".to_owned(), check_error),
        ("last_error".to_owned(), last_error),
    ];
    assert_eq!(keys_in(&places, &keys()), []);
    assert_eq!(keys_in_folder(&folder, &keys()), []);

    // The model is fixed: pressing again judges the same two answers and clears the error.
    wiremock.reset().await;
    notes_provider()
        .answers(&wiremock, "check", NOTES_MODEL, CHECK_DELAY_MS)
        .await;
    let again = api.check().await;
    // Nothing exact left to grade.
    assert_eq!(again.text, accepted.text);
    assert_eq!((again.checkable, again.checking), (2, true));
    let done = eventually(
        async || done(&api).await,
        "check after the fix",
        &api,
        &wiremock,
    )
    .await;
    assert_eq!(done.check_error, None);
    let wrong = wrong_line();
    assert_eq!(
        verdict_lines(&done.text),
        lines([Some("✓"), Some("✓"), Some("✓"), Some(&wrong), None])
    );
    assert_eq!(without_verdicts(&done.text), written);
    assert_eq!(
        state_verdicts(&folder),
        verdicts(&[(1, "right"), (2, "right"), (3, "right"), (4, "wrong")])
    );
    assert_eq!(done.checkable, 0);
    let statuses: Vec<u16> = check_requests(&wiremock)
        .await
        .iter()
        .map(|seen| seen.status)
        .collect();
    assert_eq!(statuses, [200]);
    api.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn learner_edit_during_a_check_is_kept() {
    // test_library_check.py:715-771: while the Notes model judges (a slow answer), the learner
    // changes one judged answer, fills the last blank and adds a line. Their edit is saved and
    // kept: the verdict lands only under the answer still there as it was judged, and the changed
    // answer stays unjudged. Their editor's next save, based on the version before the verdicts,
    // is refused instead of erasing them; a second check grades the two exact answers at once,
    // without the model.
    let wiremock = WireMock::start().await;
    material_provider()
        .answers(&wiremock, "plan-exercises", MATERIAL_MODEL, 0)
        .await;
    material_provider()
        .answers(&wiremock, "exercises", MATERIAL_MODEL, 0)
        .await;
    notes_provider()
        .answers(&wiremock, "check", NOTES_MODEL, EDIT_DELAY_MS)
        .await;
    let dir = TempDir::new().expect("a temporary folder");
    let api = start(dir.path(), &wiremock, &notes_provider()).await;
    let folder = make_exercises(&api, &wiremock).await;
    let (_, accepted) = fill_and_check(&api).await;
    assert!(accepted.checking);

    // The model has the answers (WireMock journals a request as it arrives, before its delayed
    // answer): the learner edits now, from the version the `202` gave.
    eventually(
        async || {
            let checks = check_requests(&wiremock).await;
            (!checks.is_empty()).then_some(checks)
        },
        "check request",
        &api,
        &wiremock,
    )
    .await;
    let edited = replaced(
        &accepted.text,
        &item_line(GIVED_UP.0, Some(GIVED_UP.1)),
        &item_line(4, Some("gave up")),
    );
    let mut edited = filled(&edited, &[(5, "ran out")]);
    edited.push_str("\nMy own note: look after and take care of mean the same.\n");
    let saved = api.write(&edited, Some(&accepted.version)).await;
    assert_eq!(saved.text, edited);
    // The model has not answered yet.
    assert!(saved.checking);

    let done = eventually(async || done(&api).await, "finished check", &api, &wiremock).await;

    assert_eq!(
        verdict_lines(&done.text),
        lines([
            Some("✓"),
            Some("✓"),
            Some("✓"), // still the answer the model judged
            None,      // changed while it was judged: the `✗` for "gived up" is not written
            None,      // filled meanwhile, never asked about
        ])
    );
    // The edit, whole.
    assert_eq!(without_verdicts(&done.text), without_verdicts(&edited));
    assert_eq!(
        state_verdicts(&folder),
        verdicts(&[(1, "right"), (2, "right"), (3, "right")])
    );
    assert_eq!(
        (done.checkable, done.checking, done.check_error.as_deref()),
        (2, false, None)
    );
    assert_eq!(check_requests(&wiremock).await.len(), 1);

    // The learner's editor saves again over the version it had: refused, with the verdicts.
    let stale = api
        .put(&format!("{edited}More notes.\n"), Some(&saved.version))
        .await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    let current = &stale.json()["current"];
    assert_eq!(current["text"], done.text.as_str());
    let on_disk = std::fs::read_to_string(folder.join(exercises_file())).expect("the file");
    assert_eq!(on_disk, done.text);

    // The two answers left are exact now: graded at once, the model not asked.
    let graded = api.check().await;
    assert_eq!(verdict_lines(&graded.text), lines([Some("✓"); 5]));
    assert_eq!(without_verdicts(&graded.text), without_verdicts(&edited));
    assert_eq!(
        (
            graded.checkable,
            graded.checking,
            graded.check_error.as_deref()
        ),
        (0, false, None)
    );
    assert_eq!(
        state_verdicts(&folder),
        verdicts(&[
            (1, "right"),
            (2, "right"),
            (3, "right"),
            (4, "right"),
            (5, "right")
        ])
    );
    assert_eq!(check_requests(&wiremock).await.len(), 1);
    api.stop().await;
}
