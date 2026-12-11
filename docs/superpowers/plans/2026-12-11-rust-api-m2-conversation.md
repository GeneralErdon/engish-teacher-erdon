# The api in Rust, milestone 2 (Conversation): Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** the Rust `vt-api` holds a whole spoken conversation the way the Python api does:
- `/ws/session`, with the tutor's streamed replies, corrections alongside, the voice sentence by sentence, and barge-in;
- every `/v1/speech/*` route, with the speech adapters behind them (Speaches, OpenAI-compatible speech, whisper.cpp, llama.cpp's Kokoro);
- the speech model downloads.

**Architecture:** new modules in `vt-api`, following the Python layers:
- `domain/{audio,speech}.rs` and `domain/notebook/session.rs`;
- `ports/{speech,notebook}.rs`;
- the speech adapters and the Hugging Face cache, in `adapters/`;
- `services/{speech,downloads}.rs`, `teacher/`, `realtime/`, and `http/{speech,ws}.rs`.

Two parts of the Python api wait for later milestones:
- **The learning folder (milestone 3).** The session talks to it through a `SessionNotebook` port. This milestone fills that port with a stand-in that keeps only the provider gate.
- **Local mode's engine wiring (milestone 4).** `SpeechService` carries its local-mode paths, tested with fakes, but `container.rs` wires services mode only.

**Tech Stack:** milestone 1's stack, which is Rust 1.99.1, axum 0.8.9, tokio 1.54.1, reqwest 0.13.5, rusqlite 0.43.0 and tracing 0.1.44. This milestone adds:
- features on existing pins: axum `ws`; reqwest `multipart`; tokio `fs` and `io-util`;
- new crates: jiter 0.19.0, regex 1.13.2, unicode-general-category 1.1.0, fs4 1.1.0, and tokio-util 0.7.20 with `rt`.

**Spec:** `docs/superpowers/specs/2026-12-10-rust-api-design.md` (milestone 2). Milestone 1's plan and its Execution record (`docs/superpowers/plans/2026-12-10-rust-api-m1-foundation.md`) hold the rulings this plan builds on.

## Global Constraints

- **Everything in milestone 1's Global Constraints holds:**
  - **Two roles.** A testing agent writes and audits every test and edits only test files. The implementer writes only implementation code.
  - **The per-task loop:** tests, then `unimplemented!()` signatures, RED, GREEN, the audit, fixes, and finally a `test(...)` commit followed by a `feat(...)` commit.
  - **No inline `#[cfg(test)]`.**
  - **Python's behaviour.** Behaviour matches the Python api's. Where output must match exactly, a golden is recorded from Python.
  - **Dependencies.** Exact pins under the two-week rule. C comes only from `ring` and `libsqlite3-sys`.
  - **Lints.** `unsafe_code = "forbid"`, and clippy pedantic with `-D warnings`.
  - **Commits.** Conventional Commits, each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - **Secrets** never appear in logs, `Debug`, errors or panics.
- **New dependencies**, all released on or before 2026-11-26 and pinned exactly:

  | Pin | Release | Why |
  |---|---|---|
  | `jiter = "=0.19.0"` | 2026-11-06 | pydantic-core's JSON parser |
  | `regex = "=1.13.2"` | 2026-11-18 | |
  | `unicode-general-category = "=1.1.0"` | 2025-09-16 | Unicode 16.0, the same as Python 3.14's |
  | `fs4 = "=1.1.0"` | 2026-04-28 | pure Rust over rustix and windows-sys; 1.1.1 is too new |
  | `tokio-util = "=0.7.20"` | 2026-10-09 | `CancellationToken`, `TaskTracker` with `rt` |

  - Features added to existing pins: axum `ws`, reqwest `multipart`, tokio `fs` and `io-util`.
  - Test-only: `tokio-tungstenite` at the version axum's `ws` resolves (0.29.0).
  - `cargo deny check bans` and `tests/c_dependencies.rs` must stay green after each addition.
- **Formatting:** run `rustfmt --edition 2024 <files>` on the implementation files you touched. Never run `cargo fmt -p vt-api`, because it rewrites the testing agent's files.
- **Commits:** `pre-commit` refuses to run while `.pre-commit-config.yaml` has unstaged changes. Stash that one file around a commit.
- **Windows:** before each `feat` commit, type-check for Windows using the stand-in C tools in `~/.cache/fakecc`, with `CC_x86_64_pc_windows_msvc`, `CXX_…` and `AR_…` pointed at its `cc` and `ar`:

  ```
  cargo clippy --keep-going --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
  ```

  It must be clean.
- **Registration:** every new module is declared in `lib.rs` or its `mod.rs`. Every new route is added to `http/openapi.rs`'s `ROUTES`, which `tests/contract.rs` reads.
- **Python behaviour that waits for later milestones.** Record each as a ruling wherever a test meets it.
  - **The learning folder (milestone 3).**
    - The conversation's memory is `""`, and its note is not written.
    - The provider gate still opens and closes as in Python.
    - The tests that need the real notebook or note-taker wait for milestone 3: `test_ws_api.py:450-633` and `test_task_routing.py`'s Notes task (586, 601-602).
  - **Local mode (milestone 4).**
    - Until milestone 4 wires the engines, `container.rs` builds the speech service in local mode as in services mode, but with `files: None`. Milestone 1's process tests run the binary in local mode with only `VT_LOCAL_ENGINES_DIR`, and must keep passing. Services mode's `HfModelFiles` (`resume = false`) cleans up partial files at startup, so pointing it at the app's models folder would delete resumable chat-model partials.
    - Milestone 4 restores Python's refusal of local mode without `VT_SPEECH_MODELS_DIR`, and adds that variable to milestone 1's process tests.
    - `SpeechService`'s local-mode behaviour is complete, and tested through its ports.
- **No new hosts (anti-goal).** The api reaches only these hosts, as Python did:
  - the configured speech servers (`VT_STT_BASE_URL`, `VT_TTS_BASE_URL`, `VT_STT_GPU_BASE_URL`);
  - milestone 1's chat providers;
  - Hugging Face for downloads: `HF_ENDPOINT` (default `https://huggingface.co`) and the storage hosts it redirects to.

## Review Focus

1. **Barge-in while the tutor is speaking.** The input is a new `input.text` or `input.interrupt` while the reply streams and its voice plays, or two turns that land together.
   - Expected: no audio frame of the interrupted reply after `assistant.text.done` with `interrupted: true`.
   - The reply's partial text is kept in the history.
   - The earlier turn's correction is still delivered.
   - Two replies never run at once.
   - *(Task 10 tests.)*
2. **The client goes away mid-turn.** The socket closes while a reply streams, a transcription runs and a correction is in flight.
   - Expected: no panic, and no error event sent to a dead socket.
   - The reply and the transcription stop. The correction gets its 10 s.
   - The notebook's `save_session` is called once, with the partial reply marked interrupted. The provider gate is closed.
   - This also holds when the close itself is cancelled.
   - *(Task 12 and Task 13 tests.)*
3. **A speech server that is down, slow, or stops mid-conversation.** Speaches or whisper.cpp is not running; a whisper.cpp `/load` or a transcription takes longer than 30 s but finishes within its own timeout; a voice server fails after its first chunk.
   - Expected: Python's error events: `stt_failed`, `tts_failed`, `speech_engine_unavailable` (sent once, with the switch to Speaches) and `speech_model_missing`.
   - The reply continues as text.
   - A slow but working server is waited for.
   - *(Task 3, Task 5 and Task 11 tests.)*
4. **What a client should never send.**

   | Input | Expected |
   |---|---|
   | Text frames that are not JSON or not a known event | `bad_event` with pydantic's text |
   | Events before `session.start` | `not_started` |
   | More audio than `max_turn_s` | The turn is cut and reported `cut: true` |
   | A commit of under 0.3 s | `audio_too_short` |
   | A frame over 16 MiB | Close code 1009 |
   | Invalid UTF-8 | Close code 1007 |

   The session keeps going in every case that does not close the socket. *(Task 1, Task 10, Task 11 and Task 13 tests.)*
5. **Shutdown with a conversation open.** Stdin closes while a reply streams.
   - Expected: the socket closes with 1012, and the session's close runs: the corrections' grace, then `save_session`.
   - A running speech download is stopped and its partial files are removed.
   - The process exits 0 within the 12 s graceful shutdown.
   - *(Task 13 tests.)*

---

### Task 1: The speech and WebSocket contracts validate as pydantic does

**Files:**
- Modify: `packages/contracts/src/{speech.rs,ws.rs}`, `packages/contracts/Cargo.toml` (`jiter`)
- Test: `packages/contracts/tests/{speech_validation.rs,ws_validation.rs}`, `packages/contracts/tests/golden/{record_speech_ws.py,speech_ws.json}`

**Interfaces:**
- Consumes: `validate::{FromJson, Issue, Loc, Fields, literal_issue}` and the readers in `validate.rs` (milestone 1).
- Produces:
  - **The speech bodies.** `impl FromJson` for:
    - `SpeechSettings`, the body of `PUT /v1/speech/settings`;
    - `DownloadRequest`, the body of `POST /v1/speech/models/{key}/download`;
    - `VoicePreview`, the body of `POST /v1/speech/preview`.

    Each gives pydantic's `loc`, `type` and `msg` for every constraint in `vt_contracts/speech.py`.
  - **`pub fn ws::parse_client_event(text: &str) -> Result<ClientEvent, String>`.** This is `CLIENT_EVENT.validate_json(text)`, and `Err` holds `str(ValidationError)`, the `bad_event` message, exactly as pydantic prints it.
  - **`impl Serialize` for every `ServerEvent`**, matching `event.model_dump_json()` byte for byte (`v` first, then `type`).

- [ ] **Step 1: The testing agent writes the tests.** It translates the speech and ws cases of `packages/contracts/tests/` (Python), and records a golden with `record_speech_ws.py` running pydantic:
  - valid and invalid bodies for the three models;
  - client events that are not JSON, have an unknown `type`, a missing field, a wrong type, extra fields, `v` other than 1, or are 1 MB long;
  - every server event, serialized.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-contracts --test speech_validation --test ws_validation`. Expected: FAIL (`not implemented`).
- [ ] **Step 3: Implement.** The frame parser follows pydantic-core, not `json.loads`.
  - **Parsing:** with jiter, as pydantic-core does.
    - The error texts are jiter's, with line and byte column.
    - The nesting limit is 200 non-empty containers.
    - `NaN`, `Infinity` and `1e400` read as floats.
    - A repeated key keeps its last value.
    - An integer of more than 4300 digits is "number out of range".
  - **The message:**
    - **Title:** `N validation error(s) for tagged-union[SessionStart,SessionUpdate,InputText,InputCommit,InputInterrupt,SessionEnd]`.
    - **Location:** tag and field are joined by `.`, and any part that contains a `.` is wrapped in backticks. A `json_invalid` error has no location line.
    - **Order (JSON mode):** `extra_forbidden` errors first, in input order and once per occurrence, then field errors in declaration order. A non-object is `dict_type` "Input should be an object".
    - **Value:** `input_value` is the Python `repr`, cut to `repr[:25] + "..." + repr[-24:]` past 50 characters (rounded to character boundaries). `union_tag_invalid` prints the tag with `str()`.
    - **Link:** `https://errors.pydantic.dev/2.14/v/<type>`.
  - **The speech bodies** use Python mode, as milestone 1's `Fields` does: fields first, then extras. `le` is checked before `ge`.
  - **One `repr` printer.** Move what both crates need of milestone 1's `python_json` `repr` printer into `vt-contracts`, and keep one copy.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(contracts): …`, `feat(contracts): speech and WebSocket events validated as pydantic does`).

### Task 2: The speech domain, audio, ports and the settings store

**Files:**
- Create: `services/api/src/domain/{audio.rs,speech.rs}`, `services/api/src/ports/speech.rs`, `services/api/src/adapters/sql/speech_settings.rs`
- Test: `services/api/tests/{speech_domain.rs,speech_store.rs}`. These translate `tests/unit/test_speech_domain.py`, `tests/unit/test_domain_audio.py`, and the speech-settings cases of the SQL tests.

**Interfaces:**
- Consumes: `Database` and `run` from `adapters/sql/database.rs`; the `speech_settings` table of `migrations/0001_initial.sql`; `ProviderError` and `StorageError` (milestone 1).
- Produces:
  - **`domain/audio.rs`:**
    - `pub fn duration_s(size_bytes: usize, sample_rate_hz: u32) -> f64`;
    - `pub fn to_wav(pcm: &[u8], sample_rate_hz: u32) -> Vec<u8>`: the 44-byte RIFF header Python's `wave` writes, mono and 16-bit, with an odd byte count written as `wave` writes it.
  - **`domain/speech.rs`:**
    - **Constants**, as Python's: `PIPER_SAMPLE_RATE_HZ`, `DEFAULT_GPU_MODEL`, `KOKORO_MODEL_FILE`, `KOKORO_MMPROJ_FILE`, `KOKORO_ALIAS`, `LOCAL_VOICE_SPEED_FACTOR`, `LOCAL_VOICE`.
    - **The catalog:** `pub struct CatalogEntry { key, kind: SpeechKind, model_id, label, hint, approx_mb: u32, english_only: bool, sample_rate_hz: Option<u32>, engine: SttEngine }`.
    - **Functions:**
      - `pub fn catalog(kind: SpeechKind, default_model_id: &str, engine: SttEngine, local: bool) -> Vec<CatalogEntry>`
      - `pub fn entry(key: &str) -> Option<CatalogEntry>`
      - `pub fn entry_for(model_id: &str) -> Option<CatalogEntry>`
      - `pub fn single_file_repos(gpu_default: &str) -> BTreeSet<String>`
      - `pub fn split_model_id(model_id: &str) -> Result<(String, Option<String>), String>`
      - `pub fn transcription_timeout_s(audio_s: f64) -> f64` (`30 + 3 × audio_s`)
    - **Session types:**
      - `pub struct VoiceChoice { model, voice, speed: f64, sample_rate_hz: Option<u32> }`
      - `pub struct Recognition { engine: SttEngine, model, server_model }`
      - `pub enum GpuProblem { Stopped, NoModelsDir, NoModel, LoadFailed }`
      - `pub struct SessionSpeech { recognition, voice, max_turn_s: u32, missing: Vec<SpeechKind>, fallback: Option<Recognition>, gpu_problem: Option<GpuProblem>, gpu_model_label: Option<String> }`
    - **Errors:**
      - `pub struct SpeechSettingsError { pub status: u16, pub message: String }`, with statuses 404, 409, 422, 500, 502 and 507.
      - `pub enum SpeechError { Provider(ProviderError), EngineUnreachable { base_url: String } }`, Python's `EngineUnreachable(ProviderError)`. Its `pub fn provider_error(&self) -> ProviderError` maps `EngineUnreachable` to reason `Connection`, with `"Could not connect to {base_url}."`.
  - **`ports/speech.rs`** (async-trait, `Send + Sync`): one trait per Python protocol, with the same methods.
    - `SpeechToText { transcribe(&self, wav: Vec<u8>, model: &str, timeout: Duration) -> Result<String, SpeechError>; status(&self, model: &str) -> ModelStatus }`.
    - `GpuSpeechToText: SpeechToText { running(); load(model) -> Result<(), SpeechError> }`.
    - `TextToSpeech { synthesize(&self, text: &str, voice: &VoiceChoice) -> BoxStream<'static, Result<Bytes, SpeechError>>; status(&self, model) -> ModelStatus }`.
    - `SpeechSettingsRepository { load() -> Result<Option<SpeechSettings>, StorageError>; save(&SpeechSettings) -> Result<(), StorageError> }`.
    - `SpeechModelServer { is_speaches(); installed() -> Result<BTreeSet<String>, SpeechError>; voices(model_id) -> Result<Vec<Voice>, SpeechError>; unload(model_id) -> Result<(), SpeechError> }`. This is Python's port. The router's `load` is a method of `LlamaRouter` alone (Task 3).
    - `ModelFiles`:
      - `progress() -> Option<(String, DownloadProgress)>`
      - `download(model_id) -> Result<(), DownloadFailure>`, where `DownloadFailure` is `Settings(SpeechSettingsError)` or `Cancelled`
      - `cancel()`
      - `delete(model_id) -> Result<(), SpeechSettingsError>`
      - `incomplete() -> BTreeSet<String>`
      - `present(&[String]) -> BTreeSet<String>`
      - `snapshot_path(model_id) -> Option<String>`
      - `snapshot_dir(model_id) -> Option<String>`
      - `cleanup()`

      As in `ports/speech.py`, a failed or cancelled download leaves no files behind (except partials kept for resume). `cancel()` returns only after the download has ended and its cleanup has finished. A second `cancel()` waits for the same end, and does not cut the cleanup short.
  - **`adapters/sql/speech_settings.rs`:** `SqlSpeechSettingsRepository::new(Arc<Database>)` implements the repository, reading and writing the row as `sql/speech_settings.py` does. A row that no longer validates loads as `None`.

- [ ] **Step 1: The testing agent writes the tests.**
  - The catalog compared entry by entry with a golden recorded from `vt_api.domain.speech`: keys, ids, labels, hints and sizes, per kind, engine and mode.
  - Every function above.
  - The WAV bytes against Python's `to_wav` for 0, 1 and 16,000 samples, and for an odd byte count.
  - The store's round trip, and its `None` for a broken row.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test speech_domain --test speech_store`. Expected: FAIL.
- [ ] **Step 3: Implement** the signatures above. The catalog's texts are copied verbatim from `domain/speech.py`.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the speech domain, its ports and its settings store`).

### Task 3: The speech adapters over HTTP

**Files:**
- Create: `services/api/src/adapters/{openai_stt.rs,openai_tts.rs,openai_models.rs,speaches.rs,whispercpp.rs,llama_router.rs}`
- Modify: `services/api/src/adapters/http_client.rs` (a client with no read timeout), `services/api/Cargo.toml` (reqwest `multipart`, `regex`)
- Test: `services/api/tests/speech_adapters.rs`, translating `test_openai_stt.py`, `test_openai_tts.py`, `test_speaches.py`, `test_whispercpp.py` and `test_llama_router.py`; and `services/api/tests/golden/{record_speech_adapters.py,speech_adapters.json}`

**Interfaces:**
- Consumes:
  - `http_client::client(…)` and `provider_errors` (milestone 1);
  - `ports/speech.rs`, `SpeechError` and `VoiceChoice` (Task 2).
  - Not `send_with_retry` or `successful`: Python built the speech clients with `max_retries=0`.
- Produces:
  - **Timeouts.** Python's speech clients use 30 s, and STT replaces that per call with `30 + 3 × audio_s`. reqwest's client-wide read timeout runs until the headers arrive, so:
    - `pub fn http_client::long_answers(use_proxy: bool, connect: Duration) -> reqwest::Client` is a client with a connect timeout and no read timeout.
    - Transcriptions (OpenAI STT and whisper.cpp) and whisper.cpp's `/load` and `/health` use that client, with a total `.timeout()` per request: the transcription's `30 + 3 × audio_s`, `/load` 120 s, `/health` 3 s.
    - The connect timeout is 30 s for STT and 3 s for whisper.cpp.
    - TTS, Speaches, the model lists and the router use milestone 1's `client` (30 s to connect, 30 s between reads), with no total timeout.
    - No speech request is retried, except whisper.cpp's one immediate resend after a dropped connection.
  - **`OpenAiSpeechToText::new(http, base_url: Url)`** implements `SpeechToText`.
    - It posts what the `openai` SDK's `audio.transcriptions.create` posted: multipart `file`, `model`, `language=en`, and the same response format.
    - It sends `Authorization: Bearer none`.
    - Errors map the way milestone 1's `provider_errors` maps the SDK's.
  - **`OpenAiTextToSpeech::new(http, base_url, api_key: String, TtsOptions { extra_body: serde_json::Map, speed_factor: f64, model_aliases: BTreeMap<String, String> })`** implements `TextToSpeech`. `TtsOptions::default()` is Python's services mode: no extra body, factor 1.0, no aliases. Its request:
    - The body is `audio.speech.with_streaming_response.create`'s: `model` (after the alias), `input`, `voice`, `speed = voice.speed × speed_factor`, and `response_format: "pcm"`.
    - `extra_body` is merged into the body, plus `sample_rate` only when `voice.sample_rate_hz` is set (Piper).
    - `api_key` is `"none"` in services mode, and the router's key in local mode.
    - The response streams in chunks of whole samples, with an odd byte carried over to the next chunk.
    - `status` resolves aliases too.
  - **`pub async fn openai_models::model_status(http, base_url: &Url, api_key: &str, model: &str) -> ModelStatus`.**
  - **`SpeachesServer::new(http, base_url)`** implements `SpeechModelServer`, with the paths, query parameters and English-voice filter of `speaches.py`.
  - **`WhisperCppSpeechToText::new(http, base_url, models_root: String)`** implements `GpuSpeechToText`, as `whispercpp.py` does:
    - **Constants:** `CONNECT_TIMEOUT_S = 3`, `HEALTH_TIMEOUT_S = 3` and `LOAD_TIMEOUT_S = 120`.
    - **Connection failures:** a refused or dropped connection is `SpeechError::EngineUnreachable`. A dropped one is sent once more, at once, first.
    - **The lock:** one lock spans a transcription and the load before it.
    - **Loaded model:** it loads only when the model differs from the last one loaded, and any failure forgets the loaded model.
    - **Annotations** (`[…]`, `(…)`, music notes, per `_ANNOTATION`) only decide "no speech": the text is returned unchanged, or as `""` when nothing is left once they are removed.
  - **`LlamaRouter::new(http, base_url, key)`** has `llama_router.py`'s methods: `installed`, `voices`, `unload`, and its own `load(alias)`. It takes "model is already running" and "model is not running" as success.

- [ ] **Step 1: The testing agent writes the tests** against wiremock, translating the five Python files. A golden recorded through the `openai` SDK pins the exact multipart and JSON bodies the speech requests carry. A slow-server test proves a transcription longer than 30 s is waited for. Use a paused clock or a short timeout through the per-request value. A second test proves a hung `/health` gives up after 3 s.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test speech_adapters`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the speech adapters: Speaches, OpenAI speech, whisper.cpp and the llama.cpp router`).

### Task 4: Speech model files: the Hugging Face cache and the resumable downloader

**Files:**
- Create: `services/api/src/adapters/{model_files.rs,hf_download.rs}`, `services/api/src/services/downloads.rs`
- Modify: `services/api/Cargo.toml` (`fs4`, tokio `fs` and `io-util`)
- Test: `services/api/tests/model_files.rs`, translating `test_model_files.py` and `test_model_download.py`

**Interfaces:**
- Consumes: `ModelFiles`, `DownloadFailure`, `SpeechSettingsError` and `split_model_id` (Task 2); `http_client` (milestone 1); `sha2` (already a dependency).
- Produces:
  - **`pub struct Hub { endpoint: Url, token: Option<SecretString> }`.** It is read from `HF_ENDPOINT` (default `https://huggingface.co`) and `HF_TOKEN`, as `huggingface_hub` read them. The token goes only to the endpoint's host, never to a host a redirect leads to.
  - **`HfModelFiles::new(cache_dir: PathBuf, single_file_repos: BTreeSet<String>, hub: Hub, resume: bool)`** implements `ModelFiles` with `model_files.py`'s rules:
    - **Marker and staleness:** the `.voice-tutor-downloading` marker, and `STALE_AFTER_S = 600` for `cleanup`.
    - **`resume`** keeps Python's policy on four points:
      - partial files are kept, or removed, on failure and on cancel (a learner's cancel always removes them);
      - `cleanup()` does nothing;
      - the baseline counts what is already on disk;
      - the 507 and `delete` texts follow it.

      Milestone 2 wires `resume = false`, and milestone 4 wires `true`.
    - **Size and space:**
      - The total size is read from `GET {endpoint}/api/models/{repo}?blobs=true` with a 30 s timeout. A missing single file is 502 `"Hugging Face has no file {f} in {repo}."`.
      - The disk-space check runs before starting (507, with Python's message). Free space is `fs4::available_space`, which is `f_bavail` and so matches `shutil.disk_usage().free`, not `free_space`.
    - **Progress** is counted in bytes.
    - **Messages:** Python's 502, 507 and 500 messages.
    - **Repository ids** are refused as `validate_repo_id` refuses them (`..`, `--`, and the character rules), which is stricter than `split_model_id`.
    - **Cancellation** is a `CancellationToken` plus a synchronous drop guard that removes the partial files (when the policy says so), so a dropped future still leaves none.
  - **`hf_download::download(http, hub: &Hub, cache_dir: &Path, model_id: &str, cancel: &CancellationToken, progress: impl Fn(u64)) -> Result<(), DownloadError>`.** This is `huggingface_hub` 2.2.0's resumable path, in process. It replaces the worker process, in both modes. The steps, as `file_download.py` does them:
    - **The repository:** read the main revision's commit and file list.
    - **The HEAD** on `{endpoint}/{repo}/resolve/{commit}/{file}`:
      - it is sent with `Accept-Encoding: identity`, following only relative redirects;
      - the ETag is `X-Linked-Etag`, else `ETag`, with quotes and `W/` removed;
      - the size is `X-Linked-Size`, else `Content-Length`, but never a redirect's;
      - the download URL is `Location`, when there is one.
    - **The GET:**
      - no request at all when the partial file already has the full size;
      - otherwise, append to `blobs/<etag>.incomplete` with a `Range` from its length; a partial longer than the file is removed first;
      - a 200 answer to a `Range` truncates the partial and starts over.
    - **Retries:** up to 5 resumed retries on connect, timeout or protocol errors, 1 s apart; 408 and 429 are retried. Timeouts are 10 s for the HEAD and between reads.
    - **Checks:**
      - the size, at the end (huggingface_hub's "Consistency check failed…" text);
      - **SHA-256** (the spec's requirement, beyond Python): when the ETag is a 64-hex LFS SHA-256, the complete blob is hashed before the rename. A mismatch removes the partial and fails with 502 `"Downloading {id} failed: {file} does not match its checksum."`.
    - **Into the cache:**
      - rename the blob to `blobs/<etag>`;
      - link `snapshots/<commit>/<file>` to it with a relative symlink; where links fail (Windows without developer mode), **move** the blob into the snapshot, as `huggingface_hub` does with a new blob;
      - write `refs/main`.
    - **Disk full:** `DownloadError::DiskFull` on `io::ErrorKind::StorageFull`. Python mapped both of Windows' disk-full errors (39 and 112) to `ENOSPC`.
  - **`services/downloads.rs`:** `reserve(files, owner)`, `release(files, owner)` and `busy(files) -> bool`, as `services/downloads.py` does them: one download at a time per cache folder.

- [ ] **Step 1: The testing agent writes the tests.** They use a temporary cache folder and wiremock as the Hub (commit, files, ETags, ranges, a redirect to another host). They translate every resume-specific case of `test_model_files.py` (921-1240) and cover:
  - a resume from a partial blob;
  - a partial file longer than the file;
  - a 200 answer to a range request;
  - a checksum mismatch;
  - cancellation that leaves no files, and two cancels;
  - a full disk;
  - the token kept from a redirect's host;
  - the cache layout, read back by `present` and `snapshot_path` exactly as `huggingface_hub`'s `scan_cache_dir` would read it (a golden recorded with Python over the same tree).

  Python tests of the worker process do not translate, and each gets a ruling:
  - terminate then kill, `nice`, `-I` isolation, die-with-parent, and `HF_HUB_DISABLE_XET` (`test_model_files.py:173, 351-430, 982, 1318-1364`);
  - `snapshot_download` (services mode's downloader in Python).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test model_files`. Expected: FAIL.
- [ ] **Step 3: Implement.** Two texts embedded a Python exception, and the Rust text replaces each with the Rust error's description (record each as a ruling):
  - `"Could not get the size of {id} from Hugging Face: {error}"`;
  - `"Downloading {id} failed: {reason}"` (the last line of the worker's traceback).
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): speech model downloads into the Hugging Face cache`).

### Task 5: The speech service: settings, sessions and transcription

**Files:**
- Create: `services/api/src/services/speech.rs`
- Test: `services/api/tests/speech_service.rs`, translating the settings, view, save, `for_session`, status, transcribe and synthesize cases of `test_speech_service.py`

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces:
  - **`pub struct SpeechDeps`**, with these fields:
    - `repository`, `stt`, `tts`, `recognition_server`, `voice_server`
    - `files: Option<Arc<dyn ModelFiles>>`
    - `defaults: SpeechSettings`
    - `gpu_stt: Option<Arc<dyn GpuSpeechToText>>`
    - `clock: Arc<dyn Fn() -> Instant + Send + Sync>`
    - `mode: SpeechMode`
    - `models_changed: Option<ModelsChanged>`, where `pub type ModelsChanged = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>`
  - **`SpeechService::new(SpeechDeps) -> Arc<SpeechService>`**, with `services/speech.py`'s methods and results:
    - `default_max_turn_s()`, `view()`, `save(SpeechSettings)`, `recognition_model()`;
    - `for_session() -> Result<SessionSpeech, SpeechServiceError>`;
    - `transcribe(wav, audio_s, &Recognition) -> Result<String, SpeechError>`;
    - `synthesize(text, &VoiceChoice) -> BoxStream<…>`;
    - `status() -> Result<SpeechStatus, SpeechServiceError>`.
  - **`pub enum SpeechServiceError { Settings(SpeechSettingsError), Storage(StorageError) }`.** `Storage` answers 500. View, models, `for_session` and status all read the repository.
  - **Rules:**
    - Every user-facing message is copied verbatim.
    - The settings lock is held across each read-modify-write.
    - The per-model transcription measurements are kept.

- [ ] **Step 1: The testing agent writes the tests**, translating these parts of `test_speech_service.py` with fake ports: services and local mode, the GPU problems, the session's speech, the status, and transcription.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test speech_service`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the speech service's settings and sessions`).

### Task 6: The speech service: models, downloads, voices and preview

**Files:**
- Modify: `services/api/src/services/speech.rs`
- Test: `services/api/tests/speech_service_models.rs`, translating the models, downloads, uninstall, voices, preview, local-mode and close cases of `test_speech_service.py`

**Interfaces:**
- Consumes: Task 5.
- Produces `SpeechService`'s other methods:
  - `models()`
  - `download(key, activate)`
  - `cancel_download(key)`
  - `uninstall(key)`
  - `voices(model_id)`
  - `preview(VoicePreview) -> Vec<u8>` (a WAV, with `PREVIEW_TEXT` verbatim)
  - `close()`, which stops a running download and waits for its cleanup.

  Three rules:
  - **The download check.** `download`'s check and the start of its task have no await between them, so two requests never both start one. It keeps one download at a time through `services/downloads.rs`.
  - **The download's end.** It can be awaited by several callers (`cancel_download`, `close`, a second cancel), for example a `Shared` join or a `watch` channel. A second cancel never cuts the first one's cleanup short.
  - **`models_changed`** runs to its end even when the caller is cancelled. Spawn it and await the handle (Python's `asyncio.shield`).

- [ ] **Step 1: The testing agent writes the tests**, translating the remaining tests of `test_speech_service.py`: downloads that finish, fail or are cancelled; two cancels (591-602); `models_changed` calls; local mode's voices and preview.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test speech_service_models`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test speech_service --test speech_service_models`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): speech models, downloads, voices and preview`).

### Task 7: The `/v1/speech` routes

**Files:**
- Create: `services/api/src/http/speech.rs`
- Modify: `services/api/src/{app.rs,container.rs,server.rs,http/openapi.rs}`
- Test:
  - `services/api/tests/speech_api.rs`, translating `tests/integration/test_speech_api.py`;
  - `tests/contract.rs`'s routed-operations check, which now includes the speech paths;
  - `tests/http_support/mod.rs`'s `fake_container()`, which gains the speech service.

**Interfaces:**
- Consumes: `SpeechService` (Tasks 5–6); the dispatcher's `TABLE`, `Body<T>` and `read_body`, and `RunningApi` (milestone 1).
- Produces:
  - **Routes**, registered in `speech.py`'s order after the learner routes, as Python includes the routers:
    - `GET` and `PUT /v1/speech/settings`
    - `GET /v1/speech/models`
    - `POST /v1/speech/models/{key}/download` (202)
    - `DELETE /v1/speech/models/{key}/download` (204)
    - `DELETE /v1/speech/models/{key}` (204)
    - `GET /v1/speech/voices?model=…` (a missing `model` is 422 at `["query","model"]`)
    - `POST /v1/speech/preview` (`audio/wav`)
    - `GET /v1/speech/status`
  - **Errors:** a `SpeechSettingsError` answers `{"detail": message}` with its status, and `Storage` answers 500.
  - **`Container`** gains `speech: Arc<SpeechService>`.
  - **Shutdown:**
    - `RunningApi::shutdown` awaits `speech.close()` after the server has stopped and before `drop(resources)`. `Resources::drop` is synchronous and cannot await it.
    - A `RunningApi` dropped without `shutdown` aborts the download task, and the drop guard removes its partial files.
  - **`build_container`** wires services mode as `container.py`'s `_services` does:
    - the speech clients of Task 3, with `"none"` as the key;
    - `HfModelFiles` (`resume = false`) only when `VT_SPEECH_MODELS_DIR` is set, with its `cleanup()` at startup;
    - whisper.cpp at `VT_STT_GPU_BASE_URL`.
  - **In local mode** it wires the same services-mode speech service, with `files: None` (see Global Constraints). Milestone 4 replaces it with `_local`'s wiring.

- [ ] **Step 1: The testing agent writes the tests**, translating `test_speech_api.py`. The router runs against fake speech servers (wiremock) and a temporary cache. Each answer is checked against the OpenAPI schemas. A shutdown test proves a running download's partial files are gone after `RunningApi::shutdown`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test speech_api --test contract`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then all of `cargo test -p vt-api`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the speech routes`).

### Task 8: The teacher and the sentence splitter

**Files:**
- Create: `services/api/src/teacher/{mod.rs,prompts.rs,conversation.rs,corrections.rs}`, `services/api/src/realtime/{mod.rs,sentences.rs}`, `services/api/src/pystr.rs` (Python's character classes)
- Modify: `services/api/Cargo.toml` (`unicode-general-category`, `regex`)
- Test: `services/api/tests/teacher.rs`, translating `test_teacher.py` and `test_sentences.py`; and `services/api/tests/golden/{record_teacher.py,teacher.json}`

**Interfaces:**
- Consumes: `ChatMessage`, `Role` (milestone 1); `LearnerProfile`, `CorrectionItem`, `CorrectionKind` (contracts).
- Produces:
  - **`pystr`: Python's `str` classes.** The `regex` crate's `\w` and `\s` are not Python's, so these are built from `unicode-general-category`:
    - `is_alnum(char)` is exactly categories L\*, Nd, Nl and No;
    - `is_word(char)` is `is_alnum` or `_`;
    - `is_space(char)` includes U+001C–U+001F;
    - `split_whitespace(&str)` and `strip(&str)` use `is_space`.

    Inside regexes, `\s` is spelled `[\s\x1C-\x1F]`, and `\w` is never used.
  - **`teacher::prompts`:**
    - `CONVERSATION`, `TOPIC`, `CORRECTIONS` and `NATURALNESS`, copied verbatim from `teacher/prompts.py`;
    - `pub fn substitute(template: &str, values: &[(&str, &str)]) -> String`, which follows `string.Template.substitute`: `$name`, `${name}` and `$$`, in a single pass, so a `$` inside a substituted value stays. An empty topic means no topic.
  - **`teacher::conversation`:**
    - `ADVANCED_LEVELS`;
    - `explanation_language(&LearnerProfile, native: &str) -> String`;
    - `reply_messages(history: &[ChatMessage], &LearnerProfile, topic: Option<&str>, memory: &str) -> Vec<ChatMessage>`;
    - `correction_messages(text, &LearnerProfile, native) -> Vec<ChatMessage>`.
  - **`teacher::corrections`:** `pub fn parse_correction(raw: &str, original: &str) -> Result<(String, Vec<CorrectionItem>), CorrectionParseError>` and `pub fn normalise(text: &str) -> String`. It follows Python's lenient parse:
    - it reads from the first `{` to the last `}`;
    - it follows `json.loads` rules, using milestone 1's `python_json`;
    - fields are pydantic's lax `str`, and `kind` defaults to `grammar`;
    - `\w` is `pystr::is_word`, so `normalise("café") == "cafe"` as in Python.
  - **`realtime::sentences`:**
    - `SentenceSplitter::new()`, with `feed(&mut self, &str) -> Vec<String>` and `flush(&mut self) -> Vec<String>`;
    - `speakable(&str) -> Option<String>`.

    It uses Python's `_END` (with `\s` spelled as above), `_ABBREVIATIONS` and `_MARKUP`, drops category `So`, and applies `pystr::is_alnum`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files and records a golden by running Python over a corpus:
  - prompts for every level and explanation choice, and topics holding `$`;
  - corrections from code fences, surrounding text, unknown kinds, no-op items and broken JSON, with combining marks (U+0301, U+0903), U+203F and `²`;
  - the splitter fed character by character and in chunks: abbreviations, `3.5`, ellipses, quotes, Markdown, emoji, CJK punctuation, and U+001C–U+001F.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test teacher`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the tutor's prompts, corrections and sentence splitting`).

### Task 9: The conversation's record and its notebook port

**Files:**
- Create: `services/api/src/domain/notebook/{mod.rs,session.rs}`, `services/api/src/ports/notebook.rs`, `services/api/src/services/session_notebook.rs`
- Modify: `services/api/src/container.rs` (a `ProviderGate` in the container)
- Test:
  - `services/api/tests/session_record.rs`, translating the `SessionRecord` cases of `test_notebook_session.py` (rendering and reading notes are milestone 3);
  - `tests/http_support/mod.rs`'s `fake_container()`, which gains the gate and the notebook.

**Interfaces:**
- Consumes: `ProviderGate` (milestone 1); `CorrectionItem`, `CefrLevel`, `InputSource` (contracts).
- Produces:
  - **`domain::notebook::session`:**
    - `SessionRecord::new(started: DateTime<FixedOffset>, level: CefrLevel, conversation_model: String)`;
    - its methods `started()`, `turns() -> &[Turn]`, `learner(turn_id, text, source)`, `tutor(turn_id, text, interrupted: bool)` and `correction(turn_id, corrected, items)`;
    - `pub struct Turn` and `pub struct NoteCorrection`, with the fields and the merge rules of `session.py`.
  - **`ports::notebook::SessionNotebook`** (async-trait):
    - `async memory() -> String`;
    - `async save_session(SessionRecord)`, which never fails;
    - `fn conversation_opened(provider_id: &str)` and `fn conversation_closed(provider_id: &str)`, which are synchronous, as in `services/notebook.py:260-264`. A drop guard calls them.
  - **`services::session_notebook::GateOnlyNotebook::new(Arc<ProviderGate>)`**, milestone 2's stand-in:
    - `memory` is `""`;
    - `save_session` logs at DEBUG that the learning folder arrives in milestone 3, and keeps the record for tests through `saved() -> Vec<SessionRecord>`;
    - the gate methods open and close the shared `ProviderGate`.
  - **`Container`** gains `gate: Arc<ProviderGate>` and `notebook: Arc<dyn SessionNotebook>`.

- [ ] **Step 1: The testing agent writes the tests.**
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test session_record`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then all of `cargo test -p vt-api`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the conversation's record and the notebook port`).

### Task 10: The conversation session: turns, replies and corrections

**Files:**
- Create: `services/api/src/realtime/session.rs`
- Modify: `services/api/Cargo.toml` (`tokio-util` with `rt`)
- Test: `services/api/tests/session_turns.rs` and a shared `services/api/tests/session_support/mod.rs`. They translate the start, memory and gate, text turns, replies, barge-in, corrections and metrics cases of `test_session.py`.

**Interfaces:**
- Consumes:
  - `LlmService::session_models`, and `LearnerService::{profile, native_language}` (milestone 1);
  - `SpeechService::{for_session, transcribe, synthesize, default_max_turn_s}` (Task 5);
  - the teacher and sentences (Task 8);
  - `SessionNotebook` and `SessionRecord` (Task 9);
  - `ClientEvent` and `ServerEvent` (contracts).
- Produces:
  - **Senders.** `Closed` means the socket is gone.
    - `pub type SendEvent = Arc<dyn Fn(ServerEvent) -> BoxFuture<'static, Result<(), Closed>> + Send + Sync>`
    - `pub type SendAudio = Arc<dyn Fn(Bytes) -> BoxFuture<'static, Result<(), Closed>> + Send + Sync>`
  - **The session.** `ConversationSession::new(SessionDeps { send, send_audio, llm, learner, speech, notebook, clock, now }) -> Arc<ConversationSession>`. It is an `Arc`, because its tasks call back into it.
  - **Methods.** Each takes `&self`.
    - `handle(&self, ClientEvent) -> Result<bool, SessionError>`, where `SessionError` is `Closed` or `Storage(StorageError)`.
      - The start fails when `session.ready` cannot be sent (test_session.py:2650-2661), or when `session_models` or `profile` fail.
      - The socket loop then logs Python's "Exception in ASGI application" and drops the socket with no close frame.
    - `audio(&self, Bytes)`, `learner_said(…)`, `interrupt()`, and `close()` (Task 12).
  - **State** lives under a `std::sync::Mutex` that is never held across an await.
  - **Python's constants:** `HISTORY_LIMIT = 20`, `MIN_SPEECH_S = 0.3`, `MEMORY_TIMEOUT_S = 5`, `CLOSE_GRACE_S = 10`.
  - **Messages:** every message is verbatim.
  - **Stopping a reply** has two levels:
    - **The soft stop** is a `CancellationToken`. The reply records its partial text as interrupted, synchronously and before any await. It then sends `assistant.text.done { interrupted: true }`, ignoring errors, stops its speaker, and ends. This is the code Python ran in `except CancelledError`.
    - **The hard stop** is the task's `AbortHandle`.
  - **Behaviour to keep exactly:**
    - **The reply task:** it is swapped, not awaited, before the previous one is stopped.
    - **Background work:** corrections are tracked apart from transcriptions, with a `TaskTracker` or `JoinSet`s.
    - **Warnings once:** the "corrections failed" warning goes out once, and is set before the send.
    - **`llm_failed`** leaves nothing in the history or the record, and sends no `text.done` or `turn.metrics` (session.py:410-412).
    - **The record** takes the correction before it is sent (464-472).
    - **`not_started`** has `retryable: false`.
    - **Rounding:** `round()` rounds ties to even, so `_elapsed_ms` and `ms_per_audio_s` use `round_ties_even`.
    - **Streaming:** `ChatModel::stream(…, None)`.
    - **Late failures:** background failures after the socket left are logged at DEBUG.

- [ ] **Step 1: The testing agent writes the tests**, translating its part of `test_session.py`. It uses fake chat models, fake speech ports, `GateOnlyNotebook`, and a paused tokio clock where Python patched time. It also writes the support module that Tasks 11 and 12 reuse.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test session_turns`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the conversation session's turns, replies and corrections`).

### Task 11: The conversation session: audio, transcription, GPU fallback and the voice

**Files:**
- Modify: `services/api/src/realtime/session.rs` (and `realtime/speaker.rs` if the speaker is split out)
- Test: `services/api/tests/session_audio.rs`, translating the audio buffer, `max_turn_s` cut, transcription, GPU fallback and `_Speaker` cases of `test_session.py`

**Interfaces:**
- Consumes: Task 10.
- Produces:
  - **The audio buffer** and its cut at `max_turn_s` (`cut: true`), `audio_too_short`, and transcription through the session's `Recognition`.
  - **The GPU-to-fallback switch** warns once, even when turns fail together: check and switch with no await between them. Every message is verbatim, including `_gpu_unavailable`'s four and `_GPU_STOPPED`.
  - **`_Speaker`:**
    - It speaks sentences one at a time and in order.
    - It sends `assistant.audio.started` before the first chunk, and `assistant.audio.done` at the end, with `interrupted: true` when it was stopped after audio began.
    - When the voice fails, it sends `tts_failed`, followed by `audio.done` (not interrupted) if audio had begun. The rest of the reply is not spoken, but its text goes on (session.py:533-548).

- [ ] **Step 1: The testing agent writes the tests**, translating its part of `test_session.py`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test session_audio`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test session_turns --test session_audio`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the conversation session's audio, transcription and voice`).

### Task 12: The conversation session: closing, cancellation and the record

**Files:**
- Modify: `services/api/src/realtime/session.rs`
- Test: `services/api/tests/session_close.rs`, translating `test_session.py:2380-2878`

**Interfaces:**
- Consumes: Tasks 10–11.
- Produces `close(&self)`, which is idempotent and has two phases:
  - **Phase 1 may be cut short:**
    - soft-stop the reply and await it;
    - abort the transcriptions;
    - wait up to `CLOSE_GRACE_S` for the corrections.
  - **Phase 2 always runs, even when the `close()` future is dropped.** A guard's synchronous `Drop`:
    - aborts every task through its `AbortHandle`;
    - spawns `save_session(record)` detached (Python's `_shielded`);
    - calls `conversation_closed` for each gate provider.

    On the normal path, phase 2 runs inline and awaits the save.

  The shutdown deadline (Task 13) cancels a session only through this guard.

- [ ] **Step 1: The testing agent writes the tests**, translating `test_session.py:2380-2878`, including:
  - a close cancelled during the grace (2440-2472): one save, the gate released, the correction cancelled;
  - a close cancelled during the save (2474-2495);
  - a close cancelled while the reply is stuck sending `assistant.text.done` (2851-2878): the reply is stopped and nothing is sent afterwards.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test session_close`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test session_turns --test session_audio --test session_close`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): closing a conversation session`).

### Task 13: `/ws/session`, and a shutdown that waits for conversations

**Files:**
- Create: `services/api/src/http/ws.rs`
- Modify: `services/api/src/{app.rs,server.rs,http/openapi.rs}`, `services/api/Cargo.toml` (axum `ws`; dev `tokio-tungstenite`), and `justfile` and `.github/workflows/ci.yml` (the WireMock container tests)
- Test:
  - `services/api/tests/ws_api.rs`, translating `tests/integration/test_ws_api.py`;
  - `services/api/tests/containers_task_routing.rs`, translating `tests/containers/test_task_routing.py` with testcontainers and the same WireMock image and stubs (`#[ignore = "needs Docker"]`);
  - additions to `services/api/tests/lifeline_process.rs`: a conversation open at shutdown.

**Interfaces:**
- Consumes: Tasks 9–12; the dispatcher in `app.rs`; `RunningApi` (milestone 1).
- Produces:
  - **`GET /ws/session`**, through the same dispatcher, after the trusted hosts:
    - **`origin_allowed`:** there is no `Origin`, or it is one of `VT_CORS_ORIGINS`, or its raw netloc equals the request's `Host`. The netloc is the text between `//` and the next `/`, `?` or `#` (ws.py:29), not a normalised host and port.
    - **A refused origin** gets the handshake answer uvicorn gave to a close before accept: HTTP 403.
    - **A plain GET without an upgrade** answers as Starlette did (the testing agent records it).
    - **A WebSocket upgrade on any other path** gets 403. Python gave 500 there with the UI mounted; record that as a ruling.
    - **Compression:** permessage-deflate is not negotiated.
  - **Limits, as uvicorn's defaults:**
    - messages up to 16 MiB; a larger one closes with 1009;
    - a ping every 20 s, and no pong within 20 s closes with 1011 "keepalive ping timeout";
    - invalid UTF-8 in a text frame closes with 1007.
  - **The socket loop:**
    - Text frames go through `parse_client_event`. A bad one gets `bad_event` (not retryable), and the session goes on.
    - Binary frames go to `audio`.
    - `handle` returning `Ok(false)` closes the socket normally. `Err` drops the socket as in Python (Task 10).
    - Frames are sent one at a time, with a `Mutex` around the sink.
    - `close()` runs when the loop ends, however it ends.
  - **Access log lines.** uvicorn's three lines, and no HTTP access line for an upgrade:
    - `<client> - "WebSocket /ws/session" [accepted]`
    - `... "WebSocket /ws/session" 403`, for a close before accept
    - `... "WebSocket /ws/session" <status>`, for an HTTP answer such as the trusted hosts' 400
  - **Sessions tracked for shutdown:**
    - `RunningApi::shutdown` closes every open conversation socket with 1012 (Service Restart), as uvicorn's shutdown did.
    - It waits for each session's `close()` within the same `GRACEFUL_SHUTDOWN`.
    - A session still closing at the deadline is dropped. Its guard (Task 12) still saves the record and closes the gate.
    - After the sessions comes `speech.close()` (Task 7).
  - **CI and justfile:** the api-rs job runs `cargo test -p vt-api --locked --test containers_task_routing -- --ignored` on Ubuntu on every run, as the Python `containers` job does, and `just test-containers` gains it.

- [ ] **Step 1: The testing agent writes the tests.**
  - It translates `test_ws_api.py` through a real WebSocket client against the in-process server, and `test_task_routing.py` through testcontainers.
  - Tests that need the real notebook wait for milestone 3 (Global Constraints). These are adapted to `GateOnlyNotebook::saved()`:
    - the record is saved before the 1000 close;
    - two conversations hold the gate until both end.
  - It adds a process test:
    - Setup: the binary in local mode with `VT_LOG_LEVEL=DEBUG`, a conversation with a correction held at a fake provider, then stdin closed.
    - Expected: close code 1012 on the client, `save_session` reached (its DEBUG log line), and exit 0 within 12 s.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test ws_api --test lifeline_process` and `cargo test -p vt-api --test containers_task_routing -- --ignored`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same commands, then `just check-api-rs && just test-api-rs`. Expected: PASS, with coverage ≥ 95 % of lines.
- [ ] **Step 5: Audit, then commit** (`feat(api): the realtime conversation over /ws/session`; `ci(ci): the Rust api's container tests`).

## After the milestone

1. A final whole-branch review of milestone 2's range, by a fresh reviewer on the most capable model.
2. One fix pass.
3. The Execution record, appended here.
4. Milestone 3's plan: the learning folder, the note-taker worker, the notebook and library routes, exercise checks and progress. It replaces `GateOnlyNotebook` with the real notebook service.

## Execution record

Executed inline (superpowers:executing-plans) on `feat/rust-api`, with testing agents writing every test (red first) and auditing every task, each task verified in a clean worktree (the workspace's tests, clippy `-D warnings` on Linux and the Windows type-check, `cargo deny check bans`, the Android library build), then one fresh whole-milestone review (Opus) and one fix pass. Copied from the run's ledger, which was then deleted. Each ruling reads `<what was decided> — <why> — cost if wrong`.

### Completed

- Task 1: complete (commits df24865..2b42d3a, tests: cargo test -p vt-contracts --locked → test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s)
- Task 2: complete (commits 2b42d3a..471ef8c, tests: cargo test -p vt-api --locked --test speech_domain --test speech_store --test chat_adapters → test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.87s)
- Task 3: complete (commits 471ef8c..ef34978, tests: cargo test -p vt-api --locked --test speech_stt --test speech_tts --test speaches --test whispercpp --test llama_router → test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.67s)
- Task 8: complete (commits a99d6d3..0f16392, tests: cargo test -p vt-api --locked --test teacher → test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.37s)
- Task 9: complete (commits d057903..6e3a32c, tests: cargo test -p vt-api --locked --test session_record → test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s)
- Task 4: complete (commits ef34978..6e3a32c, tests: cargo test -p vt-api --locked --test model_files → test result: ok. 148 passed; 0 failed; 3 ignored; 0 measured; 0 filtered out; finished in 15.47s)
- Task 5: complete (commits 6e3a32c..20d61ec, tests: cargo test -p vt-api --locked --test speech_service → test result: ok. 67 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.22s)
- Task 6: complete (commits 20d61ec..377f052, tests: cargo test -p vt-api --locked --test speech_service --test speech_service_models → test result: ok. 68 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.86s)
- Task 7: complete (commits f873791..99ef3da, tests: cargo test -p vt-api --locked --test speech_api --test contract → test result: ok. 34 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 12.06s)
- Task 10: complete (commits 99ef3da..87de845, tests: cargo test -p vt-api --locked --test session_turns → test result: ok. 68 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s)
- Task 11: complete (commits 651eb50..bcf532d, tests: cargo test -p vt-api --locked --test session_turns --test session_audio → test result: ok. 68 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s)
- Task 12: complete (commits bcf532d..8770194, tests: cargo test -p vt-api --locked --test session_turns --test session_audio --test session_close → test result: ok. 68 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s)
- Task 13: complete (commits 8770194..b130b24, tests: cargo test -p vt-api --locked --test ws_api --test lifeline_process → test result: ok. 44 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.30s)

### Audits

- Task 5: audit: no RED; 4 probes added (reads during a save, a save cancelled at the lock, the lock released before models_changed, the session's lookups at once).
- Task 7: audit: no RED; 8 probes added (the shutdown past its graceful window, a 204's headers, parse_qsl decoding, a bad body before the key, the Provider 500, files that cannot be removed, preview failures, two downloads at once).
- Task 10: audit: one RED fixed (a turn announced across a restart is answered on the new models: learner_said re-reads the session under the swap's lock); 9 probes added (stops at each await, two turns together, a start while a reply runs, recording before sending, close during an announcement).
- Task 11: audit: one RED fixed (a voice that ended by itself, after tts_failed or with the socket gone, got a second, interrupted audio.done); 3 tests and 5 golden scenarios added.
- Task 12: audit: two REDs fixed (a cut-short close where no runtime runs, or where the runtime is shutting down, lost the note); 5 probes added (a close dropped at each await of phase 1, a start racing a close on 4 threads × 300 rounds, a close between text.done and the voice's finish).
- Task 13: audit: 7 REDs fixed (latin-1 origins, 1012 ends the connection at once, a client gone is not an exception, reading paused while a frame waits, 1002 on protocol errors, websockets' handshake refusals, no access line for them); 11 probes added.

### Final review and fix pass

- Final review: Opus, whole milestone (a69d0e1..b130b24): no Critical; one Important; five Minor. Re-graded by effect: 1, 2, 4 and 5 enter the fix pass; 3 and 6 deferred.
- Final: fixed a shutdown while a client has stopped reading skipped the session's close (no note saved, gate held, tasks leaked): converse's drop guards close the session at once (close_now) and abort its reader; the reader's ping and flushes race the restart; its last close frame is bounded — a_shutdown_while_the_client_has_stopped_reading_still_closes_the_conversation RED→GREEN, suite 1306/1306.
- Final: fixed (re-graded Important: a download fails on Windows) the partial was opened in append mode, which on Windows cannot truncate when a server ignores the range — opened for writing from its end; covered by a_200_answer_to_a_range_starts_the_partial_over on Windows CI (unpushed: not yet run there).
- Final: fixed (re-graded Important: in milestone 3 a note whose write spans the deadline is lost) the normal close's save on the runtime was not waited for at the exit — counted in SAVES_ON_RUNTIMES, which notes_written awaits — a_note_whose_save_outlives_its_dropped_close_is_waited_for RED→GREEN, suite 1306/1306.
- Final: fixed (re-graded Important: signed CDN URLs reached the UI and the logs) transport errors carried reqwest's URL — without_url() — a_transport_failure_never_shows_a_signed_url RED→GREEN, suite 1306/1306.

### Rulings

- Ruling: plan approved automatically after its audit, at the maintainer's request (2026-12-11).
- Task 1: Ruling: client-event JSON is parsed with the jiter crate (=0.19.0, 2026-11-06), pydantic-core's own parser, so json_invalid messages and positions ('expected ident at line 1 column 2') match pydantic's — the plan named no parser for this — cost if wrong: a dependency more (pure Rust; checked by cargo deny and c_dependencies).
- Ruling: downloads verify LFS blobs against their SHA-256 ETag before the rename — the spec promises SHA-256 checks; Python checked only sizes — cost if wrong: one extra read of each downloaded file, and a 502 where Python would have kept a corrupt blob.
- Ruling: HF_ENDPOINT and HF_TOKEN are honoured as huggingface_hub honoured them; the token goes only to the endpoint's host — parity — cost if wrong: none beyond Python's.
- Ruling: the in-process resumable downloader replaces both Python paths (the --resume worker and snapshot_download) — the cache layout differs from snapshot_download's only while a download runs; the worker's nice(10) is lost, and a download now dies with the api instead of outliving it — cost if wrong: a download competes with the conversation for CPU.
- Ruling: local mode wires files: None until milestone 4 — services mode's cleanup() would delete resumable partials in the app's models folder — cost if wrong: speech downloads unavailable in local mode until milestone 4.
- Task 1: Ruling: pydantic-core 2.50.1 bundles an older jiter than 0.19.0 — there a 19-digit integer inside the i64 range is a big integer (never a boolean) and the minus sign counts toward the 4300-character integer limit; parse_client_event emulates both (|n| ≥ 10^18 is bool_type for speak; a post-parse scan reports "number out of range" at the first '-' outside a string followed by ≥ 4300 digits) — matches the golden recorded from pydantic — cost if wrong: an absurd frame answered with a slightly different bad_event text.
- Task 1: Ruling: the bad_event message is as large as pydantic's (≈19 MB for a 1 MB frame of 100,000 extra keys) — parity; frames are capped at 16 MiB (Task 13) — cost if wrong: a memory spike per such frame.
- Task 1: Ruling: milestone 1's repr printer moved into vt-contracts as the public module `python` (PyValue, repr, str_of, float_repr, string_repr, cut); vt-api's python_json re-exports what it used — one copy, as the plan's Step 3 asks — cost if wrong: none (vt-contracts gains a public module the api alone uses).
- Task 1: Ruling (supersedes the jiter 0.19.0 ruling and its emulation): jiter is pinned at =0.16.0, the version pydantic-core 2.50.1 bundles (its Cargo.toml at pydantic v2.14.1) — the audit found 0.19.0 differs (19-digit integers, the sign in the 4300 limit, errors after a long number) and emulating it was wrong in 19 golden cases; 0.16.0 matches every recorded frame with no emulation, and pydantic-core's str_as_int (NumberInt::try_from, clean_int_str, strip_leading_zeros with its `0-30` quirk) is ported over it — cost if wrong: an older dependency (2+ years of fixes behind; pure Rust, ahash and getrandom added; checked by cargo deny and the Android build).
- Task 2: Ruling: Python's repr now escapes unassigned code points by Python 3.14's Unicode 16 tables (unicode-general-category =1.1.0 in vt-contracts, with an ASCII fast path) — the audit found split_model_id's error differs from Python; this supersedes milestone 1's ruling that took unassigned code points as printable, so chat_adapters' `repr_unassigned` ruled difference goes (the testing agent updates that test) — cost if wrong: none; one table lookup per non-ASCII character printed.
- Task 2: Ruling: transcription_timeout_s is 30.0 + 3.0 * audio_s, two roundings as Python's sum (not mul_add) — the audit found 44,760 turn sizes differ in the last bit — cost if wrong: none.
- Task 2: Ruling: single_file_repos skips a GPU default that names no model, where Python raised at startup — a function of the domain cannot fail the startup; the configuration layer is where a bad VT_STT_GPU_MODEL should be refused — cost if wrong: a bad default is treated as a whole repository until refused elsewhere.
- Task 3: Ruling: the tests are split into five targets (speech_stt, speech_tts, speaches, whispercpp, llama_router, with tests/speech_support) instead of one speech_adapters.rs — one file would have passed 2000 lines — cost if wrong: none.
- Task 3: Ruling: the TTS adapter redacts its key from error messages in local mode, where Python passed no key and a router that echoed it leaked it — the Global Constraints forbid secrets in errors — cost if wrong: none.
- Task 3: Ruling: where Python let an exception escape (an STT answer without a text, a model list or registry that is not the expected shape, a router `voices` that cannot be iterated), the Rust adapter gives the error of every other unexpected answer: connection_failed for the SDK paths (milestone 1's ruling), "did not answer like …" for the httpx2 ones — cost if wrong: a crash replaced by an error event.
- Task 3: Ruling: Speaches, whisper.cpp and the router will get clients that do not follow redirects (Python's httpx2 clients did not; the openai SDK's did) — wired in Task 7; the adapters take whatever client they are given — cost if wrong: a redirecting speech server stops working where Python's openai paths followed it.
- Task 3: Ruling: queries are built with Url::query_pairs_mut, not reqwest's `query` feature — one dependency fewer — cost if wrong: none.
- Ruling: Task 8 (the teacher and the splitter) runs while Task 4's audit does, before Tasks 5–7 — it shares no interface with them (it consumes milestone 1's ChatMessage and the contracts only) — cost if wrong: none; each task keeps its own commits and ledger line.
- Task 4: Ruling: hf_download writes the partial with std::fs, synchronously per chunk — the bytes progress counts are on disk, and nothing writes after the future is dropped (a tokio::fs write in flight would) — cost if wrong: a runtime thread blocked for one chunk's write.
- Task 4: Ruling: every transport failure of a GET is resumed (connect, timeout, closed, cut, reset), where huggingface_hub resumed ConnectError, Timeout and RemoteProtocolError only — cost if wrong: a reset connection retried 5 times instead of failing at once.
- Task 4: Ruling: the HEAD follows redirects to the same origin, the endpoint, huggingface.co and hf.co (huggingface_hub 2.2.0's Hub origins), not only relative ones as the plan said — parity — cost if wrong: none.
- Task 4: Ruling: the 502 texts that embedded a Python exception now embed the Rust error: "Could not get the size of {id} from Hugging Face: {status} for url: {url}" (or reqwest's text) and "Downloading {id} failed: {reason}" with reason "{status} for url: {url}", "{url} did not answer in time.", reqwest's text, or huggingface_hub's "Consistency check failed: …" — cost if wrong: different words in a rare error toast.
- Task 4: Ruling: only HF_TOKEN is read (not HUGGING_FACE_HUB_TOKEN nor $HF_HOME/token) — the api's environment is the documented way to give a token — cost if wrong: a token stored by huggingface-cli login is not used.
- Task 4: Ruling: a refused repository id is a 422 SpeechSettingsError from download and delete, and present/snapshot_path/snapshot_dir skip it (Python raised ValueError) — cost if wrong: none.
- Task 4: Ruling: the Python worker-process tests (terminate then kill, nice, -I, die-with-parent, HF_HUB_DISABLE_XET) and the snapshot_download tests do not translate: the download runs in process, in both modes — cost if wrong: the download no longer runs at a lower CPU priority.
- Task 5: Ruling: SpeechDeps.clock is Arc<dyn Fn() -> f64> in seconds (Python's time.perf_counter), not Instant — the tests drive it with fake times as Python's did — cost if wrong: none. SpeechServiceError gains a Provider(ProviderError) variant beside Settings and Storage: Python's voices and preview raise ProviderError — cost if wrong: none.
- Task 4: Ruling: a listed file name or commit is refused unless every part is one plain name (no `..`, `.`, empty or absolute part; `\` on Windows) — stricter than `_get_pointer_path`, which let `..` climb inside `snapshots/`; no Hub file name has such parts — cost if wrong: none.
- Task 4: Ruling: the GET's wait for an answer has the 10 s timeout too (httpx's read timeout covered it), and covers connecting — cost if wrong: none.
- Task 4: Ruling: a cancel during the SHA-256 returns at once and stops the hashing thread at its next 64 KiB — cost if wrong: none.
- Task 4: Ruling: progress and the cancel handle belong to their attempt (an id); a download that ends leaves another's alone — beyond parity (Python lost its _task the same way) — cost if wrong: none.
- Task 4: Ruling: Hub::from_env() -> Result: an HF_ENDPOINT that is not an http(s) URL with a host stops startup with "HF_ENDPOINT must be an http:// or https:// URL: '<value>'.", where Python started and failed each download — silently using huggingface.co was the alternative — cost if wrong: an operator's typo stops the api instead of only its downloads.
- Task 4: Ruling: a 429's spent `RateLimit` (r=0) waits t+1 s, before a digits-only Retry-After (N+1 s, 408 too), before the 1-2-4-8-8 backoff; each resume starts the status retries over (each recursive http_get had its own http_stream_backoff) — parity — cost if wrong: none.
- Task 4: Ruling: an ETag that is not one plain file name is refused (502 "Hugging Face sent an ETag that cannot name a file for <url>.") before anything is written — huggingface_hub would write outside blobs/ — cost if wrong: none. An empty X-Linked-Etag / X-Linked-Size falls back to ETag / Content-Length, as Python's `or` — parity.
- Task 8: Ruling: substitute leaves a placeholder with no value, or a `$` that starts none, as written — Template.safe_substitute's result (22 refused templates pinned in the golden) — cost if wrong: none.
- Task 8: Ruling: the splitter finds a sentence's last word from the end (rsplit), not by splitting it all — the audit timed 36 s for a 4000-character reply fed a character at a time; now 2 s for the whole suite — cost if wrong: none.
- Task 9: Ruling: GateOnlyNotebook keeps every record, an empty one too, and logs its DEBUG line for each (Python's notebook skipped a record with no turns) — milestone 2's stand-in; test_session.py asserts on empty saved records — cost if wrong: none (milestone 3 replaces it).
- Task 9: Ruling: the tests' log capture keeps every callsite interested (two process-long dispatchers), fixing a tracing-core race where a callsite first reached on a thread with no subscriber was cached `never` — test support only; the same latent race in sql_storage and speech_store is fixed too — cost if wrong: none.
- Ruling: commits are made from a clean detached worktree holding exactly the commit's files (~/.cache/vt-diag/commit.sh), then the branch is moved there with a mixed reset — the pre-commit fmt hook checks the whole workspace, and testing agents' half-written files in the main tree failed it; the hooks still run, on exactly what is committed — cost if wrong: none.
- Task 5: Ruling: tell_engines spawns models_changed and awaits its handle, discarding a panic (Python passed an exception to the caller) — the shield must survive the caller's cancel — cost if wrong: a failing engine restart is not reported to the request that caused it.
- Task 6: Ruling: stop() (cancel_download, close) calls files.cancel() while the task is still fetching (the learner's cancel: with milestone 4's resume the kept partial goes too), then aborts the task (a task telling the engines ends at once; models_changed runs on in its own task), then waits for the task's end on a watch — Python only cancelled the task — cost if wrong: in milestone 4, a cancel landing before our download registers could stop another service's download in the shared folder (the audit's note; recheck when the setup queue arrives).
- Task 6: Ruling: models() reads the running download once per track, before listing: a download that ends meanwhile reads downloading, then installed, never available in between — the audit found the flicker (Python's GPU and local tracks had none) — cost if wrong: none.
- Task 6: Ruling: a store failure while activating a finished download logs at ERROR (Python's logger.exception) with last_error "Downloading {id} failed: {error}"; SpeechSettingsError and ProviderError failures log at WARN with their message — parity — cost if wrong: none.
- Task 4: Ruling (after the task): the HEAD client is built per download, not a process-wide static — a pooled keep-alive connection belongs to the runtime that opened it, and two runtimes alive at once (tests; an embedding app) handed each other a dying one (a_download_outlives_the_runtime_of_the_one_before_it, RED→GREEN) — cost if wrong: one TLS configuration built per download. Commits addecbc, f873791.
- Task 7: Ruling: SpeechServiceError::Provider answers the bare 500 (no Python speech route let a ProviderError escape) — cost if wrong: none.
- Task 7: Ruling: Resources gains close() (awaits speech.close(), the shutdown's step after serving stops and before the drop) and its Drop aborts a running download (an api dropped without shutdown); a failed start closes the database — cost if wrong: none.
- Task 10: Ruling: Task 10 implements close()'s normal path (interrupt, the 10 s grace for corrections, abort, save, gate closed) because its tests need it; Task 12 adds the cancel-safety — the testing agent's split — cost if wrong: none.
- Task 10: Ruling: interrupt() clears the reply only if it is still the one it stopped (Arc::ptr_eq), where Python set _reply = None unconditionally after its await and could orphan a reply swapped in meanwhile — an invisible fix — cost if wrong: none.
- Task 10: Ruling: a failed reply's send (the socket gone) and every background failure log at DEBUG ("A background task ended with …"), the reply's too (Python's asyncio would have logged an unretrieved reply exception at ERROR) — cost if wrong: none.
- Task 10: Ruling: input.commit's transcription arrives with Task 11; until then commit_audio checks not_started and audio_too_short only — cost if wrong: none (nothing serves the session before Task 13).
- Task 11: Ruling: the voice runs on its own task under a child of the reply's stop, every await of it watched (Review Focus 1: no audio frame after an interrupted text.done, swept over 320 sessions); the reply, not the speaker, sends the interrupted audio.done, after its text.done or llm_failed — Python's speaker could send audio between the reply's text.done and its own cancellation — cost if wrong: none.
- Task 11: Ruling: a stop landing while tts_failed or the final audio.done{false} is being sent ends the voice with audio.done{interrupted} — Python raised CancelledError inside its except ProviderError handler and left the client with a voice never closed — cost if wrong: one more frame than Python in a rare race.
- Task 12: Ruling: close() has two phases behind a Closing guard: phase 1 (interrupt, abort transcriptions, the 10 s grace) may be cut short; the guard's Drop runs phase 2 (abort every task, save the record, release the providers) however the close ends; the normal path awaits the save, then releases — Python's finally awaited the shielded save before releasing, which Drop cannot; a cut-short close releases the providers at once, before its save ends — cost if wrong: the note-taker may start on a provider a moment before a cut-short conversation's note lands.
- Task 12: Ruling: a cut-short close saves its note on a thread with its own current-thread runtime (never the closing runtime, which may be gone or shutting down), tracked in a static so the api's exit can wait (notes_written(timeout), for Task 13) — the audit found the note lost when the runtime shut down or no runtime ran (Python's asyncio.run finished the shielded save) — cost if wrong: one thread per cut-short close.
- Task 12: Ruling: start() checks `closing` and opens the gate and sets the session in one critical section after its awaits: a session closing meanwhile opens nothing and sends nothing (Python could leak the provider and send session.ready after its close; its socket loop never ran the two together) — cost if wrong: none.
- Task 12: Ruling: the speaker's DropGuard is defence in depth, untested through the public API (the soft stop always cancels its parent token first) — cost if wrong: none.
- Task 12: Ruling: a stop landing while the voice's own last report (its audio.done{false} or tts_failed) is on its way ends the voice once, as interrupted; Python said nothing more there — the Task 11 sweep requires a voice to end exactly once — cost if wrong: one frame unlike Python in a rare race.
- Task 13: Ruling: permessage-deflate is not negotiated (uvicorn 0.54 negotiated it when the client offered it, as browsers do) — the plan's call; the audio is PCM and the events are small — cost if wrong: more bytes on the loopback for the UI's text events.
- Task 13: Ruling: an Origin whose netloc Python's urlsplit refused (an unmatched IPv6 bracket, e.g. http://[::1) is a 403 where Python crashed with a 500; header values are read as latin-1, as uvicorn read them (an origin with bytes past ASCII was let in as "no Origin" before the audit) — cost if wrong: none.
- Task 13: Ruling: websockets' handshake refusals are judged first, before the trusted hosts and the route (405 with Allow: GET for another method; 400 for a missing or invalid Sec-WebSocket-Key, base64 of 16 bytes with binascii's complaint, or Sec-WebSocket-Version other than 13), with no access line — parity — cost if wrong: none.
- Task 13: Ruling: the server's 1012 (shutdown), 1011 (keepalive), 1009, 1007 and 1002 (protocol) closes end the connection at once, as uvicorn's shutdown and websockets' fail did; only session.end's 1000 waits (up to 10 s) for the client's answer; close reasons are tungstenite's words, not websockets' — cost if wrong: different reason text in a close frame.
- Task 13: Ruling: the reader holds at most one data frame the session has not taken, then stops reading (uvicorn's pause_reading): the client is held back by TCP instead of growing the api's memory (the audit sent 160 MiB in 1.5 s before) — cost if wrong: none.
- Task 13: Ruling: a client gone while it was being answered (SessionError::Closed) ends the conversation quietly, as Starlette's WebSocketDisconnect did; only a settings store's failure logs "Exception in ASGI application" and drops the socket — parity — cost if wrong: none.
- Task 13: Ruling: the shutdown closes open conversations with 1012 at once, waits for serving and then the conversations within the same 12 s deadline, drops those still closing (their close's guard saves the note on its own thread), waits up to 3 s for those notes, then closes the speech service — cost if wrong: a note still being written after 12 + 1 + 3 s is lost at the forced exit.
- Task 13: Ruling: tungstenite =0.29.0 is a direct dependency (the version axum's ws feature already locks) to tell the 1009/1007/1002 errors apart; .gitleaks.toml allows RFC 6455's sample key — cost if wrong: none.
- Ruling (for milestones 3 and 4): the shutdown's tail is one 5 s window in which notes_written, notebook.close(), speech.close() and the engines' stop run concurrently — M2's sequential notes_written(3 s) plus M3's 5 s window would have reached 21 s, past the lifeline's 20 s forced exit; with the window shared the worst case is 12 + 1 + 1 + 5 = 19 s — cost if wrong: a slow note-taker and a slow engine stop share the same 5 s.

### Notes for later milestones

- Task 6: note for milestone 4: downloads::busy cannot see a reservation made after our check and before our progress shows (Python's setup.py had the same, narrower, gap): the setup queue should check again after it reserves.
- Task 13: note: the feat commit 0a2b967 landed before its test commit b130b24: gitleaks flagged RFC 6455's sample key in the test files, and the commit script went on; the order is cosmetic (local, unpushed).

### Deferred minors

- Final: minor (deferred): under preemption, a speaker's audio frame could still follow an interrupted text.done (the token is checked before the sink's lock, the write lands after) — re-check the speaker's token after taking the sink lock.
- Final: minor (deferred): GateOnlyNotebook keeps every record in memory in production — milestone 3 replaces it before anything ships.
