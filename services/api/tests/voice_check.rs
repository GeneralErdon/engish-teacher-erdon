//! The listening check for the pinned llama.cpp build: Kokoro says the tutor's eight test
//! sentences. A port of the Python script `scripts/voice_check`, which git history keeps at
//! commit 6f457fd; `just voice-check [reference]` runs it, after `just engines`.
//!
//! 1. The pinned `llama-server` (`engines_support`'s: `VT_TEST_ENGINES_DIR`, default `.engines`)
//!    starts as the app starts it: through the api's own launcher (none of the caller's
//!    `LLAMA_*`, bound to the check's life), the router with a preset naming Kokoro `kokoro`, a
//!    new key in its environment (`llama_env`), on 127.0.0.1. It is always stopped: when the
//!    check is done, when it fails, and by the kernel when the check is interrupted or killed (as
//!    the app's engines: the death signal on Linux, a kill-on-close job on Windows).
//! 2. Each sentence is asked for as the api asks (`OpenAiTextToSpeech` on the local router): the
//!    default voice at the app's default speed times `LOCAL_VOICE_SPEED_FACTOR`, as PCM16 at
//!    24 kHz, and saved as `NN.wav`. The total length is printed: the speed factor is calibrated so
//!    that it matches Speaches' 40.3 s for the same sentences at speed 0.95.
//! 3. `compare.html` plays each sentence, beside the same sentence of an earlier check or of
//!    Speaches (`VT_VOICE_CHECK_REFERENCE`, holding `01.wav` to `08.wav`), if given.
//!
//! The variables (an empty one is unset; a relative path is read against the repository):
//! - `VT_VOICE_CHECK_OUT`: where the WAVs, `llama-server.log` and `compare.html` go (default
//!   `<target directory>/voice-check`);
//! - `VT_VOICE_CHECK_REFERENCE`: the reference WAVs, read before this run overwrites anything
//!   (it may be the output folder of an earlier check, or the copies its page plays);
//! - `VT_VOICE_CHECK_MODELS`: a Hugging Face cache holding `ggml-org/Kokoro-82M-GGUF`, such as
//!   the app's models folder. Unset: the engine tests' Kokoro (`VT_TEST_MODELS_DIR`, at its pinned
//!   revision, fetched once).
//!
//! It reads the api's own constants and functions, so the check and the app cannot drift apart.

mod engines_support;

use std::cmp::Reverse;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use engines_support::{
    ENGINES_DIR, STOP_TIMEOUT, Scratch, free_port, kokoro_files, read_wav, repo, tail, wav,
};
use futures::FutureExt as _;
use serde_json::json;
use tokio::runtime::Handle;
use vt_api::adapters::http_client::client_with;
use vt_api::adapters::local_processes::{HttpHealthProbe, Spawner, SubprocessLauncher};
use vt_api::config::Settings;
use vt_api::domain::engines::{
    EngineBinary, RouterModel, executable, llama_argv, llama_env, router_preset,
};
use vt_api::domain::speech::{
    KOKORO_ALIAS, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE, LOCAL_VOICE_SPEED_FACTOR,
};
use vt_api::ports::engines::{EngineProcess, HealthProbe as _, ProcessLauncher as _};
use vt_api::services::engines::{MODELS_MAX, new_router_key};

/// The listening test's sentences (the spec's "eight tutor sentences"): a greeting, a correction
/// with quotes, tenses, numbers and times, a sound drill, names, a rephrasing, questions.
const SENTENCES: [&str; 8] = [
    "Hi! I'm your English tutor. What would you like to talk about today?",
    concat!(
        r#"Great job. Just one small correction: we say "I have lived here for three years", "#,
        r#"not "I live here since three years"."#,
    ),
    concat!(
        "Did you read the article I mentioned? I read it yesterday, and I'd love to hear what you ",
        "think.",
    ),
    "The meeting moved to 3:30 p.m. on Tuesday, November 4th, so we have about forty-five minutes.",
    r#"Let's practise the "th" sound: think, though, thorough, and throughout."#,
    "My friend Siobhan from Edinburgh keeps her notes in Obsidian, and Nguyen prefers Notion.",
    "If you're not sure, try rephrasing it: could you tell me where the station is?",
    "Wow, that's interesting! How did you feel when it happened? Were you nervous, or excited?",
];

/// The app's default voice in local mode (`container.rs`, `local_speech`).
const VOICE: &str = "af_heart";

/// Kokoro's PCM16, mono.
const SAMPLE_RATE: u32 = 24_000;

const START_TIMEOUT_S: u64 = 120;
/// A first request loads Kokoro.
const SPEECH_TIMEOUT_S: u64 = 300;
const HEALTH_POLL: Duration = Duration::from_millis(200);
/// The lines of llama-server's log that a failed start shows.
const LOG_LINES: usize = 20;
/// How much of a refused speech request's answer the failure shows.
const DETAIL_CHARS: usize = 300;

// ---------------------------------------------------------------- the page

/// Python's `html.escape`: `&`, `<`, `>` and both quotes.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn player(src: &str) -> String {
    format!(
        r#"<audio controls preload="none" src="{}"></audio>"#,
        escape(src)
    )
}

/// A page that plays each sentence's generated audio, beside its reference if given. URLs are
/// relative to the page, written as given.
fn compare_html(sentences: &[&str], generated: &[String], reference: Option<&[String]>) -> String {
    let rows: Vec<String> = sentences
        .iter()
        .enumerate()
        .map(|(index, sentence)| {
            let mut players = vec![player(&generated[index])];
            if let Some(reference) = reference {
                players.push(player(&reference[index]));
            }
            format!(
                "<li><p>{}</p>\n<div>{}</div></li>",
                escape(sentence),
                players.concat()
            )
        })
        .collect();
    let columns = if reference.is_some() {
        "this build, then the reference"
    } else {
        "this build"
    };
    format!(
        concat!(
            "<!doctype html>\n",
            r#"<html lang="en"><head><meta charset="utf-8"><title>Voice check</title>"#,
            "\n",
            "<style>body{{font-family:sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem}}",
            "li{{margin-bottom:1.5rem}}audio{{margin-right:1rem}}</style></head>\n",
            "<body><h1>Voice check</h1><p>Each sentence: {columns}.</p>\n<ol>\n",
            "{rows}",
            "\n</ol></body></html>\n",
        ),
        columns = columns,
        rows = rows.join("\n"),
    )
}

// ---------------------------------------------------------------- finding the files

/// A variable's path, read against the repository when relative; `None` when unset or empty.
fn path_from(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
    let path = PathBuf::from(value);
    Some(if path.is_absolute() {
        path
    } else {
        repo().join(path)
    })
}

/// Cargo's target directory: the parent of the integration tests' `<target>/tmp`.
fn target_directory() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("CARGO_TARGET_TMPDIR is <target>/tmp")
        .to_owned()
}

/// `01.wav` to `08.wav`.
fn wav_names() -> Vec<String> {
    (1..=SENTENCES.len())
        .map(|number| format!("{number:02}.wav"))
        .collect()
}

/// Kokoro's model and mmproj in a Hugging Face cache: the snapshot `refs/main` names, else the
/// newest one that holds both files (the engine tests' cache has no refs).
fn kokoro_in(models: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !models.is_dir() {
        return Err(format!(
            "{}: no such folder (a Hugging Face cache holding Kokoro)",
            models.display()
        ));
    }
    let model_id = &LOCAL_VOICE.model_id;
    let repo = models.join(format!("models--{}", model_id.replace('/', "--")));
    let snapshots = repo.join("snapshots");
    if !snapshots.is_dir() {
        return Err(format!(
            "{}: no Kokoro ({model_id}) in this cache",
            models.display()
        ));
    }
    let mut candidates: Vec<PathBuf> = fs::read_to_string(repo.join("refs").join("main"))
        .map(|main| snapshots.join(main.trim()))
        .into_iter()
        .collect();
    let mut on_disk: Vec<(SystemTime, PathBuf)> = fs::read_dir(&snapshots)
        .map_err(|error| format!("{}: {error}", snapshots.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .map(|path| {
            let changed = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (changed, path)
        })
        .collect();
    on_disk.sort_by_key(|(changed, _)| Reverse(*changed));
    candidates.extend(on_disk.into_iter().map(|(_, path)| path));
    for snapshot in &candidates {
        let (model, mmproj) = (
            snapshot.join(KOKORO_MODEL_FILE),
            snapshot.join(KOKORO_MMPROJ_FILE),
        );
        if model.is_file() && mmproj.is_file() {
            return Ok((model, mmproj));
        }
    }
    for snapshot in &candidates {
        for (name, missing) in [
            (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE),
            (KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE),
        ] {
            if snapshot.join(name).is_file() {
                return Err(format!("{}: Kokoro has no {missing}", snapshot.display()));
            }
        }
    }
    Err(format!(
        "{}: no Kokoro files ({KOKORO_MODEL_FILE}, {KOKORO_MMPROJ_FILE})",
        models.display()
    ))
}

/// The reference WAVs, by name, read now.
fn read_references(folder: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    if !folder.is_dir() {
        return Err(format!("{}: no such reference folder", folder.display()));
    }
    let names = wav_names();
    if let Some(name) = names.iter().find(|name| !folder.join(name).is_file()) {
        return Err(format!(
            "{}: no {name} among the reference WAVs",
            folder.display()
        ));
    }
    names
        .into_iter()
        .map(|name| {
            let file = folder.join(&name);
            let content =
                fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
            Ok((name, content))
        })
        .collect()
}

// ---------------------------------------------------------------- llama-server

async fn wait_healthy(
    server: &dyn EngineProcess,
    probe: &HttpHealthProbe,
    base: &str,
    key: &str,
    log: &Path,
) -> Result<(), String> {
    let url = format!("{base}/health");
    let deadline = Instant::now() + Duration::from_secs(START_TIMEOUT_S);
    while Instant::now() < deadline {
        if let Some(status) = server.wait().now_or_never() {
            // A missing Vulkan library or DLL says so only in llama-server's own output.
            return Err(format!(
                "llama-server exited with status {status} before it was ready. The end of its \
                 log ({}):\n{}",
                log.display(),
                tail(log, LOG_LINES)
            ));
        }
        if probe.healthy(&url, Some(key)).await {
            return Ok(());
        }
        tokio::time::sleep(HEALTH_POLL).await;
    }
    Err(format!(
        "llama-server did not answer {url} within {START_TIMEOUT_S} s"
    ))
}

/// What `OpenAiTextToSpeech` sends to the local router (`container.rs`, `local_speech`).
async fn speak(
    http: &reqwest::Client,
    base: &str,
    key: &str,
    sentence: &str,
    speed: f64,
) -> Result<Vec<u8>, String> {
    let body = json!({
        "model": KOKORO_ALIAS,
        "voice": VOICE,
        "input": sentence,
        "response_format": "pcm",
        "stream_format": "audio",
        "speed": speed,
    });
    let answer = http
        .post(format!("{base}/v1/audio/speech"))
        .bearer_auth(key)
        .header("accept", "application/octet-stream")
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("a speech request to llama-server failed: {error}"))?;
    let status = answer.status();
    let content = answer
        .bytes()
        .await
        .map_err(|error| format!("llama-server's speech broke off: {error}"))?;
    if !status.is_success() {
        let detail: String = String::from_utf8_lossy(&content)
            .chars()
            .take(DETAIL_CHARS)
            .collect();
        return Err(format!(
            "llama-server answered {} to a speech request: {detail}",
            status.as_u16()
        ));
    }
    Ok(content.to_vec())
}

/// Asks it to stop, then kills it if it has not within [`STOP_TIMEOUT`].
async fn stop(server: &dyn EngineProcess) {
    server.terminate();
    if tokio::time::timeout(STOP_TIMEOUT, server.wait())
        .await
        .is_err()
    {
        server.kill();
        server.wait().await;
    }
}

/// The pinned `llama-server` on Kokoro's `model` and `mmproj`, its output in `log`: each sentence
/// at `speed`, in order. It is stopped before this returns, whatever happened: asked to stop
/// (then killed), or, should anything here panic, killed as its handle drops (the launcher's
/// `KillOnDrop`), and by the kernel when the launcher's spawner thread ends (Linux) or its job
/// closes (Windows).
async fn speak_the_sentences(
    binary: &Path,
    model: PathBuf,
    mmproj: PathBuf,
    log: &Path,
    speed: f64,
) -> Result<Vec<Vec<u8>>, String> {
    let key = new_router_key();
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    // This run's output only: the launcher appends.
    File::create(log).map_err(|error| format!("{}: {error}", log.display()))?;
    let scratch = Scratch::new("vt-voice-check-");
    let preset = scratch.path().join("models.ini");
    let text = router_preset(&[RouterModel {
        alias: KOKORO_ALIAS.to_owned(),
        model,
        mmproj: Some(mmproj),
        ctx_size: None,
    }])
    .map_err(|error| error.to_string())?;
    fs::write(&preset, text).map_err(|error| format!("{}: {error}", preset.display()))?;
    // As the app starts it: its environment without the caller's `LLAMA_*`, llama.cpp's own
    // folders in a home of its own, the key in its environment.
    let launcher = SubprocessLauncher::new(
        Spawner::new(Handle::current()),
        Some(scratch.path().join("home")),
    );
    let server = launcher
        .start(
            &llama_argv(binary, port, &preset, MODELS_MAX),
            log,
            &llama_env(&key),
            None,
        )
        .await
        .map_err(|error| format!("llama-server does not start: {error}"))?;
    let spoken = async {
        let http = client_with(false, Duration::from_secs(SPEECH_TIMEOUT_S));
        let probe = HttpHealthProbe::new(http.clone());
        wait_healthy(&*server, &probe, &base, &key, log).await?;
        let mut pcms = Vec::with_capacity(SENTENCES.len());
        for sentence in SENTENCES {
            pcms.push(speak(&http, &base, &key, sentence, speed).await?);
        }
        Ok(pcms)
    }
    .await;
    stop(&*server).await;
    spoken
}

fn seconds(pcm: &[u8]) -> f64 {
    let samples = u32::try_from(pcm.len() / 2).expect("less than a day of audio");
    f64::from(samples) / f64::from(SAMPLE_RATE)
}

// ---------------------------------------------------------------- the check

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "the listening check: just voice-check"]
async fn kokoro_says_the_eight_sentences_on_the_pinned_build() {
    // Everything is checked before llama-server starts.
    let engines = &*ENGINES_DIR;
    assert!(
        engines.is_dir(),
        "{}: no such engines folder (just engines)",
        engines.display()
    );
    let binary = executable(engines, EngineBinary::Llama, cfg!(windows));
    assert!(
        binary.is_file(),
        "{}: no llama-server in the engines folder (just engines)",
        binary.display()
    );
    let (model, mmproj) = match path_from("VT_VOICE_CHECK_MODELS") {
        Some(models) => kokoro_in(&models).unwrap_or_else(|message| panic!("{message}")),
        None => kokoro_files(),
    };
    // Read now: the reference may be the output folder itself (an earlier check) or the copies
    // its page plays, which this run overwrites.
    let references = path_from("VT_VOICE_CHECK_REFERENCE")
        .map(|folder| read_references(&folder).unwrap_or_else(|message| panic!("{message}")));

    let speed = Settings::defaults().tts_speed * LOCAL_VOICE_SPEED_FACTOR;
    let out =
        path_from("VT_VOICE_CHECK_OUT").unwrap_or_else(|| target_directory().join("voice-check"));
    fs::create_dir_all(&out).unwrap_or_else(|error| panic!("{}: {error}", out.display()));
    let pcms = speak_the_sentences(&binary, model, mmproj, &out.join("llama-server.log"), speed)
        .await
        .unwrap_or_else(|message| panic!("{message}"));

    let mut total = 0.0;
    let mut generated = Vec::with_capacity(pcms.len());
    for (name, pcm) in wav_names().into_iter().zip(&pcms) {
        let file = out.join(&name);
        fs::write(&file, wav(pcm, SAMPLE_RATE))
            .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
        total += seconds(pcm);
        generated.push(name);
    }
    let linked = references.map(|references| {
        let folder = out.join("reference");
        fs::create_dir_all(&folder).unwrap_or_else(|error| panic!("{}: {error}", folder.display()));
        references
            .into_iter()
            .map(|(name, content)| {
                let file = folder.join(&name);
                fs::write(&file, content)
                    .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
                format!("reference/{name}")
            })
            .collect::<Vec<_>>()
    });
    let page_file = out.join("compare.html");
    fs::write(
        &page_file,
        compare_html(&SENTENCES, &generated, linked.as_deref()),
    )
    .unwrap_or_else(|error| panic!("{}: {error}", page_file.display()));
    println!(
        "{} sentences at speed {speed:.3} (factor {LOCAL_VOICE_SPEED_FACTOR}): total {total:.2} \
         s; {}",
        pcms.len(),
        page_file.display()
    );

    assert_eq!(generated, wav_names());
    for name in &generated {
        let (channels, bits, rate, samples) = read_wav(&fs::read(out.join(name)).expect("a WAV"));
        assert_eq!((channels, bits, rate), (1, 16, SAMPLE_RATE), "{name}");
        assert!(!samples.is_empty(), "{name} holds no audio");
    }
    let page = fs::read_to_string(&page_file).expect("the page");
    assert_eq!(
        page.matches("<li>").count(),
        SENTENCES.len(),
        "a row per sentence: {page}"
    );
}

// ---------------------------------------------------------------- the check's own pieces

#[test]
fn the_page_plays_each_sentence_beside_its_reference_and_escapes_text() {
    let generated = wav_names();
    let reference: Vec<String> = generated
        .iter()
        .map(|name| format!("reference/{name}"))
        .collect();
    let compared = compare_html(&SENTENCES, &generated, Some(&reference));
    let rows: Vec<&str> = compared.split("<li>").skip(1).collect();
    assert_eq!(rows.len(), SENTENCES.len(), "{compared}");
    for (index, row) in rows.iter().enumerate() {
        let first = format!(r#"src="{}""#, generated[index]);
        let second = format!(r#"src="{}""#, reference[index]);
        let (Some(first), Some(second)) = (row.find(&first), row.find(&second)) else {
            panic!("row {index} lacks its recordings: {row}");
        };
        assert!(first < second, "this build, then the reference: {row}");
        assert_eq!(row.matches("<audio").count(), 2, "{row}");
    }
    assert!(compared.contains("this build, then the reference"));

    let alone = compare_html(&SENTENCES, &generated, None);
    assert_eq!(alone.matches("<li>").count(), SENTENCES.len());
    assert_eq!(alone.matches("<audio").count(), SENTENCES.len());
    assert!(!alone.contains("reference"), "{alone}");

    let marked = compare_html(
        &[r#"Tom & Jerry say "<b>hi</b>" & 'bye'"#],
        &["one's.wav".to_owned()],
        Some(&[r#"ref/a"b.wav"#.to_owned()]),
    );
    assert!(
        marked.contains(
            "Tom &amp; Jerry say &quot;&lt;b&gt;hi&lt;/b&gt;&quot; &amp; &#x27;bye&#x27;"
        ),
        "{marked}"
    );
    assert!(marked.contains(r#"src="one&#x27;s.wav""#), "{marked}");
    assert!(marked.contains(r#"src="ref/a&quot;b.wav""#), "{marked}");
}

const REVISION: &str = "ed4a98eab16351c7d803ff011e88267a5b036666";
const OTHER_REVISION: &str = "1111111111111111111111111111111111111111";

/// Kokoro's snapshot `revision` in the cache `models`, holding `files`.
fn snapshot(models: &Path, revision: &str, files: &[&str]) -> PathBuf {
    let folder = models
        .join(format!(
            "models--{}",
            LOCAL_VOICE.model_id.replace('/', "--")
        ))
        .join("snapshots")
        .join(revision);
    fs::create_dir_all(&folder).expect("a snapshot");
    for name in files {
        fs::write(folder.join(name), format!("a fake {name} at {revision}")).expect("a file");
    }
    folder
}

fn refs_main(models: &Path, revision: &str) {
    let refs = models
        .join(format!(
            "models--{}",
            LOCAL_VOICE.model_id.replace('/', "--")
        ))
        .join("refs");
    fs::create_dir_all(&refs).expect("refs/");
    fs::write(refs.join("main"), revision).expect("refs/main");
}

/// `folder` reads as changed an hour from now: the newest on disk.
fn newer(folder: &Path) {
    #[cfg(unix)]
    File::open(folder)
        .and_then(|handle| handle.set_modified(SystemTime::now() + Duration::from_secs(3600)))
        .expect("a later time");
    // Elsewhere it is only as new as its creation, after the others.
    #[cfg(not(unix))]
    let _ = folder;
}

#[test]
fn kokoro_is_the_snapshot_refs_main_names_else_the_newest_that_holds_both_files() {
    let both = [KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE];
    let files = |folder: &Path| {
        (
            folder.join(KOKORO_MODEL_FILE),
            folder.join(KOKORO_MMPROJ_FILE),
        )
    };

    let cache = tempfile::tempdir().expect("a cache");
    let current = snapshot(cache.path(), REVISION, &both);
    refs_main(cache.path(), REVISION);
    newer(&snapshot(cache.path(), OTHER_REVISION, &both));
    assert_eq!(kokoro_in(cache.path()), Ok(files(&current)));

    // A download that has not finished: `refs/main` is written before the files.
    let cache = tempfile::tempdir().expect("a cache");
    let complete = snapshot(cache.path(), REVISION, &both);
    newer(&snapshot(
        cache.path(),
        OTHER_REVISION,
        &[KOKORO_MODEL_FILE],
    ));
    refs_main(cache.path(), OTHER_REVISION);
    assert_eq!(kokoro_in(cache.path()), Ok(files(&complete)));

    // A `refs/main` naming a snapshot that is gone.
    let cache = tempfile::tempdir().expect("a cache");
    let complete = snapshot(cache.path(), REVISION, &both);
    refs_main(cache.path(), OTHER_REVISION);
    assert_eq!(kokoro_in(cache.path()), Ok(files(&complete)));

    // A newer download that has not finished, and no refs.
    let cache = tempfile::tempdir().expect("a cache");
    let complete = snapshot(cache.path(), REVISION, &both);
    newer(&snapshot(
        cache.path(),
        OTHER_REVISION,
        &[KOKORO_MMPROJ_FILE],
    ));
    assert_eq!(kokoro_in(cache.path()), Ok(files(&complete)));

    // The engine tests' cache: no refs.
    let cache = tempfile::tempdir().expect("a cache");
    let only = snapshot(cache.path(), REVISION, &both);
    assert_eq!(kokoro_in(cache.path()), Ok(files(&only)));
}

#[test]
fn a_cache_without_kokoro_or_with_half_of_it_says_what_is_missing() {
    let cache = tempfile::tempdir().expect("a cache");
    let error = kokoro_in(cache.path()).expect_err("an empty cache");
    assert!(
        error.contains(&format!("no Kokoro ({})", LOCAL_VOICE.model_id)),
        "{error}"
    );

    let missing = cache.path().join("not there");
    let error = kokoro_in(&missing).expect_err("no folder");
    assert!(error.contains("no such folder"), "{error}");

    for (present, absent) in [
        (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE),
        (KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE),
    ] {
        let cache = tempfile::tempdir().expect("a cache");
        let half = snapshot(cache.path(), REVISION, &[present]);
        assert_eq!(
            kokoro_in(cache.path()),
            Err(format!("{}: Kokoro has no {absent}", half.display()))
        );
    }
}

#[test]
fn a_reference_needs_the_eight_recordings() {
    let folder = tempfile::tempdir().expect("a folder");
    let reference = folder.path().join("speaches 0.95");
    let error = read_references(&reference).expect_err("no folder");
    assert!(error.contains("no such reference folder"), "{error}");

    fs::create_dir_all(&reference).expect("the reference folder");
    for name in wav_names() {
        fs::write(reference.join(&name), name.as_bytes()).expect("a recording");
    }
    let read = read_references(&reference).expect("eight recordings");
    assert_eq!(
        read,
        wav_names()
            .into_iter()
            .map(|name| {
                let content = name.as_bytes().to_vec();
                (name, content)
            })
            .collect::<Vec<_>>()
    );

    fs::remove_file(reference.join("05.wav")).expect("one gone");
    let error = read_references(&reference).expect_err("a sentence missing");
    assert!(error.contains("no 05.wav"), "{error}");
}
