//! The engine contract that the all-in-one design depends on (spec, "To verify first"), on the
//! pinned builds: a port of the Python suite's `engines/test_engine_contract.py`.
//!
//! When one fails on them, the plan takes the fallback (Task 1, step 5), and the ledger records
//! the ruling:
//! - the router does not serve Kokoro: a dedicated `llama-server` for the voice;
//! - speech does not stream: one request per sentence, without `stream_format`.
//!
//! Each test starts its own engines (Python shared them per module), one test at a time.

mod engines_support;

use std::collections::BTreeMap;

use engines_support::{
    CHAT_ALIAS, Engine, KOKORO_ALIAS, REQUEST_TIMEOUT, UserFolder, http, llama_server, peak,
    router, serial, wav, whisper, whisper_file, whisper_server,
};
use serde_json::{Value, json};

/// Two routes of a model instance that load nothing: its model, and its slots (whose prompts a
/// page could read).
#[cfg(target_os = "linux")]
const INSTANCE_ROUTES: [&str; 2] = ["/v1/models", "/slots"];

fn speech() -> Value {
    json!({
        "model": KOKORO_ALIAS,
        "voice": "af_heart",
        "input": "Hello there.",
        "response_format": "pcm",
        "stream_format": "audio",
    })
}

/// The same request, answered in one piece.
fn whole_speech() -> Value {
    let mut body = speech();
    body.as_object_mut()
        .expect("an object")
        .remove("stream_format");
    body
}

fn chat_request() -> Value {
    json!({
        "model": CHAT_ALIAS,
        "messages": [{"role": "user", "content": "Say hello."}],
        "max_tokens": 16,
        "temperature": 0,
    })
}

/// `audio/pcm;rate=24000;bits=16` → `("audio/pcm", {"rate": "24000", "bits": "16"})`.
fn media(content_type: &str) -> (String, BTreeMap<String, String>) {
    let mut parts = content_type.split(';').map(str::trim);
    let media_type = parts.next().unwrap_or_default().to_ascii_lowercase();
    let parameters = parts
        .filter_map(|parameter| parameter.split_once('='))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    (media_type, parameters)
}

/// What whisper-server hears in Kokoro saying "Hello there.", sent as the api sends it.
async fn transcribe_kokoro(whisper: &Engine, router: &Engine) -> String {
    let client = http();
    let speech = router
        .auth(client.post(router.url("/v1/audio/speech")))
        .json(&whole_speech())
        .send()
        .await
        .expect("the speech request");
    let status = speech.status();
    let content_type = speech
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let pcm = speech.bytes().await.expect("the speech");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&pcm));
    let (_, parameters) = media(&content_type);
    let rate: u32 = parameters["rate"].parse().expect("a rate");

    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(wav(&pcm, rate))
                .file_name("speech.wav")
                .mime_str("audio/wav")
                .expect("a MIME type"),
        )
        .text("response_format", "json")
        .text("language", "en");
    let response = client
        .post(whisper.url("/v1/audio/transcriptions"))
        .multipart(form)
        .send()
        .await
        .expect("the transcription request");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    assert_eq!(status, 200, "{text}");
    let answer: Value = serde_json::from_str(&text).expect("a JSON answer");
    answer["text"].as_str().expect("a text").to_owned()
}

/// The router hands `/v1/audio/speech` to Kokoro by the request's `model`, and the answer
/// streams: raw PCM16 at 24 kHz, as the Content-Type says, in more than one piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_serves_kokoro_speech() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;

    let mut response = router
        .auth(http().post(router.url("/v1/audio/speech")))
        .json(&speech())
        .send()
        .await
        .expect("the speech request");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mut chunks = Vec::new();
    while let Some(chunk) = response.chunk().await.expect("the speech's next piece") {
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
    }
    assert_eq!(status, 200, "{chunks:?}");

    let (media_type, parameters) = media(&content_type);
    assert_eq!(media_type, "audio/pcm", "{content_type}");
    assert_eq!(
        parameters.get("rate").map(String::as_str),
        Some("24000"),
        "{content_type}"
    );
    assert_eq!(
        parameters.get("bits").map_or("16", String::as_str),
        "16",
        "{content_type}"
    );
    assert_eq!(
        parameters
            .get("encoding")
            .map_or("signed-int", String::as_str),
        "signed-int",
        "{content_type}"
    );
    assert!(chunks.len() >= 2, "one piece of {} bytes", chunks[0].len());
    let pcm: Vec<u8> = chunks.concat();
    assert_eq!(pcm.len() % 2, 0, "whole 16-bit samples");
    #[allow(clippy::cast_precision_loss, reason = "a few seconds of audio")]
    let seconds = pcm.len() as f64 / 2.0 / 24_000.0;
    assert!(
        0.3 < seconds && seconds < 10.0,
        "{seconds:.2} s of audio for 'Hello there.'"
    );
    assert!(peak(&pcm) > 1000, "silence");
}

/// `GET /props?model=kokoro` lists Kokoro's voices by name, as the voice adapter reads them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_lists_kokoro_voices() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;

    let response = router
        .auth(http().get(router.url(&format!("/props?model={KOKORO_ALIAS}"))))
        .send()
        .await
        .expect("the props request");

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    assert_eq!(status, 200, "{text}");
    let props: Value = serde_json::from_str(&text).expect("JSON props");
    let voices: Vec<&str> = props["voices"]
        .as_array()
        .expect("a list of voices")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        voices.contains(&"af_heart"),
        "the default voice, American English: {voices:?}"
    );
    assert!(voices.contains(&"bm_george"), "a British one: {voices:?}");
}

/// One router serves the voice and the chat model, both loaded at once: speaking does not unload
/// the chat model, nor the other way round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_serves_a_chat_model_beside_kokoro() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let client = http();

    let speech = router
        .auth(client.post(router.url("/v1/audio/speech")))
        .json(&json!({
            "model": KOKORO_ALIAS,
            "voice": "af_heart",
            "input": "Hi.",
            "response_format": "pcm",
        }))
        .send()
        .await
        .expect("the speech request");
    let speech_status = speech.status();
    let speech_text =
        String::from_utf8_lossy(&speech.bytes().await.unwrap_or_default()).into_owned();
    let reply = router
        .auth(client.post(router.url("/v1/chat/completions")))
        .json(&chat_request())
        .send()
        .await
        .expect("the chat request");
    let reply_status = reply.status();
    let reply_text = reply.text().await.unwrap_or_default();
    let models = router
        .auth(client.get(router.url("/models")))
        .send()
        .await
        .expect("the models request");
    let models_status = models.status();
    let models_text = models.text().await.unwrap_or_default();

    assert_eq!(speech_status, 200, "{speech_text}");
    assert_eq!(reply_status, 200, "{reply_text}");
    let reply: Value = serde_json::from_str(&reply_text).expect("a JSON reply");
    let content = reply["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(!content.trim().is_empty(), "{reply}");
    assert_eq!(models_status, 200, "{models_text}");
    let models: Value = serde_json::from_str(&models_text).expect("JSON models");
    let status: BTreeMap<String, String> = models["data"]
        .as_array()
        .expect("a list of models")
        .iter()
        .map(|model| {
            (
                model["id"].as_str().unwrap_or_default().to_owned(),
                model["status"]["value"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        status,
        BTreeMap::from([
            (KOKORO_ALIAS.to_owned(), "loaded".to_owned()),
            (CHAT_ALIAS.to_owned(), "loaded".to_owned()),
        ])
    );
}

/// Every route that reaches a model needs the key. `/health` does not: the engine supervisor
/// polls it.
async fn requires_its_api_key(authorization: Option<&str>) {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let client = engines_support::http();
    let with = |request: reqwest::RequestBuilder| match authorization {
        Some(value) => request.header("Authorization", value),
        None => request,
    };
    let chat =
        json!({"model": CHAT_ALIAS, "messages": [{"role": "user", "content": "Say hello."}]});

    let mut statuses = BTreeMap::new();
    for (name, request) in [
        (
            "chat",
            client.post(router.url("/v1/chat/completions")).json(&chat),
        ),
        (
            "speech",
            client.post(router.url("/v1/audio/speech")).json(&speech()),
        ),
        (
            "voices",
            client.get(router.url(&format!("/props?model={KOKORO_ALIAS}"))),
        ),
        ("models", client.get(router.url("/models"))),
    ] {
        let answer = with(request).send().await.expect("an answer");
        statuses.insert(name, answer.status().as_u16());
    }
    let health = with(client.get(router.url("/health")))
        .send()
        .await
        .expect("the health answer");

    let refused: BTreeMap<&str, u16> = statuses.keys().map(|name| (*name, 401)).collect();
    assert_eq!(statuses, refused);
    assert_eq!(health.status(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_requires_its_api_key_without_one() {
    requires_its_api_key(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_requires_its_api_key_not_another() {
    requires_its_api_key(Some("Bearer not-the-key")).await;
}

/// Kokoro's PCM at 24 kHz, in a WAV file, is transcribed by whisper-server, which resamples it to
/// 16 kHz itself (no `--convert`, no ffmpeg).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn whisper_server_transcribes_kokoro() {
    let _serial = serial().await;
    let (Some(llama), Some(whisper_binary)) = (llama_server(), whisper_server()) else {
        return;
    };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let whisper = whisper(&whisper_binary, &folder).await;

    let heard = transcribe_kokoro(&whisper, &router).await;

    assert!(heard.to_lowercase().contains("hello"), "{heard:?}");
}

// ---------------------------------------------------------------- audit

/// The voice's speed setting (sent as `speed` by the voice adapter) reaches Kokoro: it is
/// accepted, and slower speech lasts longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn kokoro_speaks_at_the_requested_speed() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let client = http();

    let mut lengths = Vec::new();
    for speed in [0.8, 0.95, 1.25] {
        let mut body = whole_speech();
        body["input"] = json!("Hello there, how are you today?");
        body["speed"] = json!(speed);
        let response = router
            .auth(client.post(router.url("/v1/audio/speech")))
            .json(&body)
            .send()
            .await
            .expect("the speech request");
        let status = response.status();
        let bytes = response.bytes().await.unwrap_or_default();
        assert_eq!(status, 200, "{speed}: {}", String::from_utf8_lossy(&bytes));
        lengths.push(bytes.len());
    }

    let [slow, default, fast] = lengths[..] else {
        unreachable!()
    };
    assert!(slow > default && default > fast, "{lengths:?}");
    // 1.56 times, at an exact pace.
    assert!(slow * 4 > fast * 5, "{lengths:?}");
}

/// The processes that `pid` started (Linux: the parent in /proc/<pid>/stat).
#[cfg(target_os = "linux")]
fn children(pid: u32) -> Vec<u32> {
    engines_support::all_processes()
        .into_values()
        .filter(|process| process.parent == pid)
        .map(|process| process.pid)
        .collect()
}

/// The router runs each model in an instance of its own, on a port of its own. Each one requires
/// the router's key too: they inherit it from the environment (the Task 1 ruling; with
/// `--api-key` they would listen open). None has the key on its command line.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_router_children_require_the_key() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let key = router.key().expect("the router's key").to_owned();
    let client = http();
    let chat = router
        .auth(client.post(router.url("/v1/chat/completions")))
        .json(&chat_request())
        .send()
        .await
        .expect("the chat request");
    assert_eq!(
        chat.status(),
        200,
        "{}",
        chat.text().await.unwrap_or_default()
    );
    let speech = router
        .auth(client.post(router.url("/v1/audio/speech")))
        .json(&whole_speech())
        .send()
        .await
        .expect("the speech request");
    assert_eq!(speech.status(), 200);

    let children = children(router.pid);
    for child in &children {
        let command_line = std::fs::read(format!("/proc/{child}/cmdline")).unwrap_or_default();
        // Compared, never shown.
        assert!(
            !String::from_utf8_lossy(&command_line).contains(&key),
            "instance {child} has the router's key on its command line"
        );
    }
    let instances: BTreeMap<u32, std::collections::BTreeSet<u16>> = children
        .iter()
        .map(|child| (*child, engines_support::listening_ports(*child)))
        .filter(|(_, ports)| !ports.is_empty())
        .collect();
    assert!(
        instances.len() >= 2,
        "Kokoro's and the chat model's instances: {instances:?}"
    );
    let mut statuses = BTreeMap::new();
    for ports in instances.values() {
        for port in ports {
            for path in INSTANCE_ROUTES {
                let url = format!("http://127.0.0.1:{port}{path}");
                let without = client.get(&url).send().await.expect("an answer").status();
                let with = router
                    .auth(client.get(&url))
                    .send()
                    .await
                    .expect("an answer")
                    .status();
                statuses.insert(url, (without.as_u16(), with.as_u16()));
            }
        }
    }

    // Without the key, refused; with it, answered: the port is an instance, and the key is its.
    let expected: BTreeMap<String, (u16, u16)> = statuses
        .keys()
        .map(|url| (url.clone(), (401, 200)))
        .collect();
    assert_eq!(statuses, expected);
}

/// The recognition adapter asks whisper-server to load the learner's model by its path
/// (`POST /v1/load`) at the start of every conversation. A path with spaces and accents works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn whisper_server_loads_a_model_by_its_path() {
    let _serial = serial().await;
    let (Some(llama), Some(whisper_binary)) = (llama_server(), whisper_server()) else {
        return;
    };
    let folder = UserFolder::new();
    let router = router(&llama, &folder).await;
    let whisper = whisper(&whisper_binary, &folder).await;
    let models = folder.models.join("modèles à jour");
    std::fs::create_dir(&models).expect("a folder with accents");
    let model = models.join("ggml tiny.en q8_0.bin");
    engines_support::link(&whisper_file(), &model);

    let loaded = http()
        .post(whisper.url("/v1/load"))
        .multipart(reqwest::multipart::Form::new().text("model", model.display().to_string()))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .expect("the load request");

    let status = loaded.status();
    assert_eq!(status, 200, "{}", loaded.text().await.unwrap_or_default());
    let heard = transcribe_kokoro(&whisper, &router).await;
    assert!(heard.to_lowercase().contains("hello"), "{heard:?}");
}
