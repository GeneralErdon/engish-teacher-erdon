//! The api in local mode with the real engines, as the desktop app runs it (spec: "The process
//! tree", "The api: local mode", "How it gets built" → "Integration with real engines"): a port
//! of the Python suite's `engines/test_local_api_with_engines.py`, but its lifetime tests, which
//! are in `engines_lifetime` (the Windows job runs that target).
//!
//! The `vt-api` binary runs in a child process with its stdin a pipe, on a data folder under
//! "José Pérez" (Review Focus 1), with the pinned llama-server and whisper-server and small
//! models: base.en q8 for recognition, Kokoro, and `SmolLM2` 135M standing in for the small chat
//! tier (`engines_support`, "The api in local mode").
//!
//! Python shared one api among the tests that leave it running; here each test starts its own
//! (after its first run), and each checks at its end that its api logged no error.

mod engines_support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use engines_support::{
    LocalApi, LocalApps, OTHER_RECOGNITION, POLL, RECOGNITION, REQUEST_TIMEOUT, peak, read_wav,
    samples, serial, small_chat,
};
use serde_json::{Value, json};
use vt_api::domain::speech::{LOCAL_VOICE, entry_for};

const KOKORO_RATE_HZ: u32 = 24_000;
const MIC_RATE_HZ: u32 = 16_000;
/// A word of the preview's sentence ("Hi! I'm your English tutor. Shall we practise together?")
/// that whisper's base models hear.
const HEARD: &str = "tutor";
/// A killed engine runs again within this (plan, Task 9).
const RESTART: Duration = Duration::from_secs(10);

/// `POST /v1/speech/preview`: Kokoro on the router, the default voice.
fn voice() -> Value {
    json!({"model": LOCAL_VOICE.model_id, "voice": "af_heart", "speed": 1.0})
}

// ---------------------------------------------------------------- audio

/// PCM16 at `rate`, resampled (linearly) to what the microphone sends: 16 kHz.
fn to_mic(pcm: &[u8], rate: u32) -> Vec<u8> {
    let source = samples(pcm);
    let count = source.len() * MIC_RATE_HZ as usize / rate as usize;
    let step = f64::from(rate) / f64::from(MIC_RATE_HZ);
    let mut out = Vec::with_capacity(count * 2);
    for i in 0..count {
        #[allow(clippy::cast_precision_loss, reason = "a few seconds of samples")]
        let position = i as f64 * step;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a non-negative position within the samples"
        )]
        let j = position as usize;
        let fraction = position - position.floor();
        let following = source[(j + 1).min(source.len() - 1)];
        let value = f64::from(source[j]).mul_add(1.0 - fraction, f64::from(following) * fraction);
        #[allow(clippy::cast_possible_truncation, reason = "between two samples")]
        let sample = value.round() as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// The voice preview, Kokoro through the api: the tutor's sentence as a WAV at 24 kHz.
async fn tutor_speech(api: &LocalApi) -> Vec<u8> {
    let response = api.post("/v1/speech/preview", &voice()).await;
    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default().to_vec();
    assert_eq!(
        status,
        200,
        "{}\n{}",
        String::from_utf8_lossy(&bytes),
        api.log_text()
    );
    bytes
}

async fn spoken_into_the_mic(api: &LocalApi) -> Vec<u8> {
    let (channels, bits, rate, pcm) = read_wav(&tutor_speech(api).await);
    assert_eq!((channels, bits), (1, 16));
    to_mic(&pcm, rate)
}

/// What the api transcribes of `mic`, said in a new conversation (whose start loads the chosen
/// recognition model).
async fn heard(api: &LocalApi, mic: &[u8]) -> String {
    let mut talk = api.conversation(false).await;
    talk.say(mic).await;
    let (said, _) = talk.wait_for("transcript.final", REQUEST_TIMEOUT).await;
    talk.close().await;
    assert_eq!(said["source"], "voice", "{said}");
    said["text"].as_str().unwrap_or_default().to_owned()
}

/// whisper-server runs again, as a new process, within [`RESTART`] of `after`.
async fn wait_for_a_new_whisper(api: &LocalApi, before: u32, after: &str) {
    let deadline = Instant::now() + RESTART;
    loop {
        let pid = api.engine_pid("whisper-server");
        let state = api.engine_states().await["recognition"].clone();
        if pid.is_some_and(|pid| pid != before) && state["state"] == "running" {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "whisper-server is not running anew {RESTART:?} after {after}: {state}, pid {pid:?} \
             (was {before})\n{}",
            api.log_text()
        );
        tokio::time::sleep(POLL).await;
    }
}

/// whisper-server's `-m` as the api gave it, and the folder whisper-server runs in, which a
/// relative `-m` is read against (Linux: its command line and working folder in /proc).
#[cfg(target_os = "linux")]
fn whisper_model(api: &LocalApi) -> (String, PathBuf) {
    let whisper = api
        .engines()
        .into_iter()
        .find(|process| process.name == "whisper-server" && process.parent == api.pid())
        .expect("whisper-server runs");
    let at = whisper
        .argv
        .iter()
        .position(|arg| arg == "-m")
        .expect("a -m argument");
    let folder = std::fs::read_link(format!("/proc/{}/cwd", whisper.pid)).expect("its folder");
    (whisper.argv[at + 1].clone(), folder)
}

fn assert_no_unhandled_error(api: &LocalApi) {
    let errors = api.unhandled_errors();
    assert!(errors.is_empty(), "{errors:#?}\n{}", api.log_text());
}

// ---------------------------------------------------------------- an api after its first run

/// After its first run, the api starts the router and whisper-server itself, and reports both
/// running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_api_starts_both_engines() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;

    let (status, report, text) = LocalApi::json_of(api.get("/v1/system").await).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        report["engines"],
        json!([
            {"engine": "router", "state": "running", "message": null},
            {"engine": "recognition", "state": "running", "message": null},
        ])
    );
    let mut started: Vec<String> = api
        .engines()
        .into_iter()
        .filter(|process| process.parent == api.pid())
        .map(|process| process.name)
        .collect();
    started.sort();
    assert_eq!(started, ["llama-server", "whisper-server"]);
    let (_, setup, _) = LocalApi::json_of(api.get("/v1/setup").await).await;
    assert_eq!(setup["ready"], true, "{setup}");
    assert_eq!(setup["items"], json!([]), "{setup}");
    assert_no_unhandled_error(&api);
}

/// Kokoro's voice, sent as the microphone sends it over `/ws/session`, is transcribed by
/// whisper-server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_real_transcription() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let mic = spoken_into_the_mic(&api).await;

    let said = heard(&api, &mic).await;

    assert!(said.to_lowercase().contains(HEARD), "{said:?}");
    assert_no_unhandled_error(&api);
}

/// The voice preview is a WAV at 24 kHz; and a spoken reply streams to the app as PCM at 24 kHz,
/// in more than one piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn real_kokoro_speech_streams_pcm() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;

    let preview = api.post("/v1/speech/preview", &voice()).await;
    let status = preview.status();
    let content_type = preview
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = preview.bytes().await.unwrap_or_default();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(content_type, "audio/wav");
    let (channels, bits, rate, pcm) = read_wav(&bytes);
    assert_eq!((channels, bits, rate), (1, 16, KOKORO_RATE_HZ));
    #[allow(clippy::cast_precision_loss, reason = "a few seconds of audio")]
    let seconds = pcm.len() as f64 / 2.0 / f64::from(rate);
    assert!(
        1.5 < seconds && seconds < 15.0,
        "{seconds:.2} s for the preview's sentence"
    );
    assert!(peak(&pcm) > 1000, "silence");

    let mut talk = api.conversation(true).await;
    talk.send("input.text", json!({"text": "Hello! How are you today?"}))
        .await;
    let (started, _) = talk
        .wait_for("assistant.audio.started", REQUEST_TIMEOUT)
        .await;
    let (_, frames) = talk.wait_for("assistant.audio.done", REQUEST_TIMEOUT).await;
    talk.close().await;

    assert_eq!(started["sample_rate"], KOKORO_RATE_HZ, "{started}");
    assert!(
        frames.len() >= 2,
        "the reply's voice came in {} piece(s)",
        frames.len()
    );
    let voice: Vec<u8> = frames.concat();
    assert_eq!(voice.len() % 2, 0, "whole 16-bit samples");
    assert!(peak(&voice) > 1000, "silence");
    assert_no_unhandled_error(&api);
}

/// The "This computer" provider lists the installed tier (not Kokoro, which shares its router)
/// and answers through the router.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_chat_reply_through_the_router() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;

    let (_, settings, _) = LocalApi::json_of(api.get("/v1/llm/settings").await).await;
    let this_computer = settings["providers"][0].clone();
    assert_eq!(this_computer["name"], "This computer", "{settings}");
    assert_eq!(this_computer["id"], "environment", "{settings}");
    let (status, models, text) =
        LocalApi::json_of(api.get("/v1/llm/providers/environment/models").await).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(models["models"], json!([small_chat().alias]), "{models}");

    let (status, body, text) = LocalApi::json_of(
        api.post(
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": small_chat().alias}),
        )
        .await,
    )
    .await;

    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], true, "{body}\n{}", api.log_text());
    assert!(
        !body["reply"].as_str().unwrap_or_default().trim().is_empty(),
        "{body}"
    );
    assert_no_unhandled_error(&api);
}

/// Recognition switches between the two installed models through the speech settings (base.en
/// ↔ base.en q8): whisper-server restarts on the chosen file, and the next conversation
/// transcribes with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_model_switch() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let mic = spoken_into_the_mic(&api).await;

    for model_id in [OTHER_RECOGNITION.as_str(), RECOGNITION.as_str()] {
        let before = api
            .engine_pid("whisper-server")
            .expect("whisper-server runs");

        api.choose_recognition(model_id).await;

        wait_for_a_new_whisper(&api, before, &format!("choosing {model_id}")).await;
        #[cfg(target_os = "linux")]
        {
            let (argument, _) = whisper_model(&api);
            let file = model_id.rsplit('/').next().unwrap_or_default();
            let named = std::path::Path::new(&argument).file_name();
            assert_eq!(named, Some(std::ffi::OsStr::new(file)), "{argument}");
        }
        let said = heard(&api, &mic).await;
        assert!(said.to_lowercase().contains(HEARD), "{model_id}: {said:?}");
    }
    assert_no_unhandled_error(&api);
}

/// whisper-server crashes: the api starts it again, and recognition answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_killed_engine_is_restarted() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let killed = api
        .engine_pid("whisper-server")
        .expect("whisper-server runs");

    engines_support::kill_process(killed);

    wait_for_a_new_whisper(&api, killed, "it was killed").await;
    assert!(!engines_support::alive(killed));
    let (_, status, _) = LocalApi::json_of(api.get("/v1/speech/status").await).await;
    assert_eq!(status["recognition"]["reachable"], true, "{status}");
    // A killed engine is a warning, not an error.
    assert_no_unhandled_error(&api);
}

/// Review Focus 1: the data folder sits under "José Pérez", and the api runs from there, with the
/// engines on it. The preset, the recognition model, the logs, the database and the key are all
/// there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn paths_with_spaces_and_accents() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    // The engines have served a request, as the tests above make them.
    let mic = spoken_into_the_mic(&api).await;
    let said = heard(&api, &mic).await;
    assert!(said.to_lowercase().contains(HEARD), "{said:?}");
    let data = &api.data;

    assert!(
        data.root
            .components()
            .any(|part| part.as_os_str() == "José Pérez")
    );
    let preset = std::fs::read_to_string(data.run().join("models.ini")).expect("the preset");
    let paths: Vec<PathBuf> = preset
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(key.trim(), "model" | "mmproj"))
        .map(|(_, value)| PathBuf::from(value.trim()))
        .collect();
    // Kokoro, its mmproj, and the chat model.
    assert_eq!(paths.len(), 3, "{preset}");
    for path in &paths {
        assert!(path.starts_with(data.models()), "{preset}");
        assert!(path.is_file(), "{}", path.display());
    }
    #[cfg(target_os = "linux")]
    {
        // whisper-server.exe reads its arguments in the ANSI code page on Windows (the Task 9
        // ruling): it runs in the models folder, accents and all, and gets an ASCII `-m` there.
        let (argument, folder) = whisper_model(&api);
        assert!(argument.is_ascii(), "{argument}");
        assert!(!std::path::Path::new(&argument).is_absolute(), "{argument}");
        assert_eq!(
            folder,
            data.models().canonicalize().expect("the models folder")
        );
        assert!(
            folder
                .components()
                .any(|part| part.as_os_str() == "José Pérez")
        );
        assert!(folder.join(&argument).is_file(), "{argument}");
    }
    for log in ["api.log", "router.log", "recognition.log"] {
        let size = std::fs::metadata(data.logs().join(log)).map_or(0, |file| file.len());
        assert!(size > 0, "{log}");
    }
    assert!(data.database().is_file());
    assert!(data.secret_key().is_file());
    let states: Vec<Value> = api
        .engine_states()
        .await
        .into_values()
        .map(|engine| engine["state"].clone())
        .collect();
    assert_eq!(states, [json!("running"), json!("running")]);
    assert_no_unhandled_error(&api);
}

/// Python's last test on its shared api: everything the tests above did went through without an
/// error in `api.log`. Here, on an api of its own: a conversation's voice transcribed, a chat
/// reply, whisper-server killed and restarted, and a conversation after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn no_unhandled_error_in_the_api_log() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let mic = spoken_into_the_mic(&api).await;
    assert!(heard(&api, &mic).await.to_lowercase().contains(HEARD));
    let (_, chat, _) = LocalApi::json_of(
        api.post(
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": small_chat().alias}),
        )
        .await,
    )
    .await;
    assert_eq!(chat["ok"], true, "{chat}");
    let killed = api
        .engine_pid("whisper-server")
        .expect("whisper-server runs");
    engines_support::kill_process(killed);
    wait_for_a_new_whisper(&api, killed, "it was killed").await;
    assert!(heard(&api, &mic).await.to_lowercase().contains(HEARD));

    assert_no_unhandled_error(&api);
}

/// Beyond Python's suite, the Global Constraints on the real engines: the router's key reaches
/// the router alone, through its environment (never a command line, never whisper-server); the
/// model instances the api's router starts inherit it and refuse a request without it; the
/// router runs with `--models-max 2` and no `--api-key`; and no log in the data folder holds
/// the key (Linux: /proc). The key is read from the router's environment and compared, never
/// shown.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_key_reaches_the_router_only() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let (_, chat, _) = LocalApi::json_of(
        api.post(
            "/v1/llm/test",
            &json!({"provider_id": "environment", "model": small_chat().alias}),
        )
        .await,
    )
    .await;
    assert_eq!(chat["ok"], true, "{chat}");
    tutor_speech(&api).await;
    let router = api.engine_pid("llama-server").expect("the router runs");
    let whisper = api
        .engine_pid("whisper-server")
        .expect("whisper-server runs");
    let key = engines_support::environment_of(router)
        .remove("LLAMA_API_KEY")
        .expect("the router's key in its environment");
    assert!(!key.is_empty(), "an empty router key");

    assert!(
        !engines_support::environment_of(whisper).contains_key("LLAMA_API_KEY"),
        "whisper-server has the router's key in its environment"
    );
    for engine in api.engines() {
        assert!(
            !engine.argv.iter().any(|arg| arg.contains(&key)),
            "{} ({}) has the router's key on its command line",
            engine.name,
            engine.pid
        );
    }
    let router_argv = api
        .engines()
        .into_iter()
        .find(|process| process.pid == router)
        .expect("the router")
        .argv;
    assert!(
        router_argv
            .windows(2)
            .any(|pair| pair[0] == "--models-max" && pair[1] == "2"),
        "{router_argv:?}"
    );
    assert!(
        !router_argv.iter().any(|arg| arg == "--api-key"),
        "{router_argv:?}"
    );
    let ports: Vec<u16> = engines_support::descendants(router)
        .into_iter()
        .flat_map(|instance| engines_support::listening_ports(instance.pid))
        .collect();
    assert!(
        ports.len() >= 2,
        "Kokoro's and the chat model's instances: {ports:?}"
    );
    let client = engines_support::http();
    for port in ports {
        let url = format!("http://127.0.0.1:{port}/v1/models");
        let without = client.get(&url).send().await.expect("an answer").status();
        let with = client
            .get(&url)
            .bearer_auth(&key)
            .send()
            .await
            .expect("an answer")
            .status();
        assert_eq!((without.as_u16(), with.as_u16()), (401, 200), "{url}");
    }
    for log in api.log_files() {
        let text = std::fs::read(&log).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&text).contains(&key),
            "{} holds the router's key",
            log.display()
        );
    }
    assert_no_unhandled_error(&api);
}

// ---------------------------------------------------------------- a first launch

/// A first launch: the default recognition model is not installed, so whisper-server does not
/// run. The learner chooses an installed one (Settings → Voice): their next conversation
/// transcribes with it, without restarting the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn choosing_an_installed_recognition_model_starts_whisper() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.fresh().await;
    api.wait_until_running(&["router"], engines_support::START_TIMEOUT)
        .await;
    assert_eq!(api.engine_states().await["recognition"]["state"], "stopped");
    let mic = spoken_into_the_mic(&api).await;

    api.choose_recognition(&RECOGNITION).await;

    let said = heard(&api, &mic).await;
    assert!(said.to_lowercase().contains(HEARD), "{said:?}");
}

/// The learner switches recognition to base.en, then uninstalls base.en q8, the model the api
/// started whisper-server on (allowed: neither the default nor the chosen one). whisper-server
/// then crashes: the api starts it again on the chosen model, not on the file that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn a_model_switch_survives_a_whisper_crash() {
    let _serial = serial().await;
    let Some(apps) = LocalApps::new() else { return };
    let api = apps.ready().await;
    let mic = spoken_into_the_mic(&api).await;
    api.choose_recognition(&OTHER_RECOGNITION).await;
    let base_q8 = entry_for(&RECOGNITION).expect("base.en q8 in the catalog");
    let uninstalled = api
        .delete(&format!("/v1/speech/models/{}", base_q8.key))
        .await;
    let status = uninstalled.status();
    assert_eq!(
        status,
        204,
        "{}",
        uninstalled.text().await.unwrap_or_default()
    );
    let killed = api
        .engine_pid("whisper-server")
        .expect("whisper-server runs");

    engines_support::kill_process(killed);

    wait_for_a_new_whisper(&api, killed, "it was killed").await;
    #[cfg(target_os = "linux")]
    {
        let (argument, _) = whisper_model(&api);
        let named = std::path::Path::new(&argument).file_name();
        assert_eq!(
            named,
            Some(std::ffi::OsStr::new("ggml-base.en.bin")),
            "{argument}"
        );
    }
    let said = heard(&api, &mic).await;
    assert!(said.to_lowercase().contains(HEARD), "{said:?}");
}
