# Android milestone 2: live calls on the phone — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An APK (`android-m2`) in which "This phone" holds a live voice call: the phone recognizes the learner and speaks as the tutor with models inside the APK, and the conversation goes through the learner's API key.

**Architecture:** A new crate, `packages/device-speech`, runs Kokoro and a small recognizer on RTen and implements `vt-api`'s speech ports. The phone app injects it through `server::start_with`'s `Overrides`, so Docker and the desktop never compile it. The models are fetched at build time, pinned by revision and SHA-256, and read in place from the APK. A new speech mode, `device`, tells the UI that nothing can be downloaded or swapped.

**Tech Stack:** Rust 1.99, RTen 0.28.0 (ONNX, pure Rust), loqui-g2p 0.4.0, ndk 0.9.0, Tauri 2.12, React/TypeScript, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-18-android-app-design.md`, "Speech on the phone" and "The speed check".

## Global Constraints

- No C dependencies beyond `ring` and `libsqlite3-sys`. New dependencies at least 2 weeks old, pinned exactly (`=x.y.z`).
- Idiomatic Rust; no `.clone()` abuse. `unsafe_code = "forbid"` everywhere but `vt-os`.
- Roles: the implementer writes only implementation code. The testing agent writes every test (RED first, then an audit) and touches only test files.
- The learner's voice never leaves the phone, and there is no cloud voice or recognition fallback. No model is downloaded on the phone.
- APK: arm64, minSdk 24, about 150–250 MB. Models load on first use, not at start.
- Memory: under 500 MB resident for the api with both models loaded; the recognizer under 300 MB.
- Speed on the phone: first audio within 1 s of a sentence being ready, real-time factor under 0.5, a 5 s turn recognized within 1.5 s.
- Desktop, client and Docker builds behave as before.
- RTen: `default-features = false, features = ["onnx_format", "contrib", "fft"]` (Kokoro needs STFT and quantized LSTMs). Its thread count is one constant, reported by the speed check.
- No model, corpus clip or generated audio is committed.
- Commits: Conventional Commits, scopes `api`, `desktop`, `ui`, `ci`, `deps`, `docs`; header ≤ 100 characters; end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- **The laptop is short of memory (2026-12-23):** no tests, linters, builds or model runs, and so no commits (the hooks run them), until the maintainer says so. Afterwards: one heavy job at a time, `CARGO_BUILD_JOBS=4`, Vitest with `--maxWorkers=2`.

## Review Focus

1. **Speaking over the tutor during a call:** inference cannot be stopped midway, so a dropped reply must not hold up the next one by more than the chunk being computed. Pinned in Task 3.
2. **Text Kokoro cannot say:** an emoji-only sentence, Spanish words, a URL, or more than 510 phoneme tokens. It gives short or no audio, never an error that ends the call. Pinned in Task 3.
3. **Silence, a cough, or a turn under 0.3 s:** the recognizer returns empty text or stops at its token cap; it never loops or invents a paragraph. Pinned in Task 4.
4. **A 5-minute turn** (`max_turn_s` allows 300) on recognizers trained on 30 s or less: it is cut at pauses and every part is transcribed. Pinned in Task 4.
5. **The first call ever:** Android's microphone prompt pauses the app, which must not end the conversation or the call. Pinned in Task 7.
6. **Settings that name models the phone does not have:** it speaks and listens with the shipped ones. Pinned in Task 5.

---

### Task 1: The Docker provider is no longer offered on the phone

Implemented and waiting to be verified: `use-llm.ts`, `task-row.tsx`, `language-model-section.tsx`, `home-page.tsx`, `practice-page.tsx`, with the testing agent's tests beside them.

- [x] **Step 1: RED.** 12 tests failed before the implementation, each for the missing behaviour.
- [x] **Step 2: Implement.**
- [ ] **Step 3: Verify** (needs the maintainer's go). `npx vitest run --maxWorkers=2`, then `npm run lint`, `npm run typecheck`, `npm run format:check`, one after another. Expected: all pass.
- [ ] **Step 4: Commit.** `fix(ui): the phone no longer offers the api's Docker provider`

### Task 1b: The microphone on Android

`on_permission_request` ran on Android's UI thread and called `webview.url()`, which waits for that same thread: a 10 s freeze, then a refusal. `android-m1` never used the microphone, so it did not show.

**Files:** `apps/desktop/src-tauri/src/shell.rs` (excluded from coverage: it needs a real web view; the policy stays in `permissions.rs`, with its tests).

- [x] **Step 1: Implement.** On Android, the page is noted in `on_page_load`, and the handler reads that note. Other systems still ask the web view.
- [ ] **Step 2: Verify** (needs the maintainer's go). Clippy for `aarch64-linux-android` with `embedded-backend`, and for the desktop; the `permissions` tests. Only a phone proves the prompt itself: it is first in the try-this list.
- [ ] **Step 3: Commit.** `fix(desktop): Android's microphone prompt no longer freezes the app`

### Task 2: Choose the recognizer and the Kokoro build

**Files:**
- Create: `packages/device-speech/Cargo.toml`, `src/lib.rs`, `src/source.rs`, `src/resample.rs` (24 kHz to 16 kHz), `src/kokoro.rs`, `src/phonemes.rs`, `src/moonshine.rs`, `src/whisper.rs`, `src/tokens.rs`, `examples/measure.rs`
- Create: `scripts/device_models.py` (pinned downloads), `packages/device-speech/measure/sentences.json`
- Modify: root `Cargo.toml` (member; `[profile.dev.package.<name>]` `opt-level = 3` for `rten`, `rten-base`, `rten-gemm`, `rten-onnx`, `rten-parallel`, `rten-shape-inference`, `rten-simd`, `rten-tensor`, `rten-vecmath`), `services/api/Dockerfile` (the new member's manifest and an empty `src/lib.rs`, as for the Tauri crate), `.gitignore`, the coverage recipes (exclude `kokoro.rs`, `moonshine.rs`, `whisper.rs`: only real models reach them), the spec ("Rulings during milestone 2", with the results table)
- Test: `packages/device-speech/tests/{phonemes,tokens,wer}.rs` (testing agent)

**Interfaces:**
- Produces:
  - `trait ModelSource: Send + Sync { fn read(&self, name: &str) -> io::Result<Vec<u8>>; }` and `struct Folder(PathBuf)`.
  - `Kokoro::load(&dyn ModelSource) -> Result<Kokoro, EngineError>`; `Kokoro::speak(&self, phonemes: &str, voice: &str, speed: f32) -> Result<Vec<f32>, EngineError>` (24 kHz).
  - `trait Recognizer: Send + Sync { fn transcribe(&self, samples: &[f32], stop: &AtomicBool) -> Result<String, EngineError>; }` (16 kHz; it looks at `stop` before each token), implemented by `Moonshine` and `Whisper`; `trait Speaker`, the same for `Kokoro::speak`. The adapters also take a stand-in: `DeviceVoice::with_engine(load)`, `DeviceHearing::with_engine(max_s, load)`.
- Model files, all from Hugging Face at a fixed revision:

| Model | Repository and revision | Files, int8 (full size) |
|---|---|---|
| Kokoro | `onnx-community/Kokoro-82M-v1.0-ONNX` @ `1939ad2a` | `model_quantized` 92 MB, `model_q8f16` 86 MB (f32: 326 MB) |
| Moonshine tiny | `onnx-community/moonshine-tiny-ONNX` @ `a6da1241` | 28 MB (109 MB) |
| Moonshine base | `onnx-community/moonshine-base-ONNX` @ `b1e9b6aa` | 63 MB (247 MB) |
| Whisper tiny.en | `onnx-community/whisper-tiny.en` @ `794207fe` | 41 MB (151 MB) |
| Whisper base.en | `onnx-community/whisper-base.en` @ `51eefc0a` | 77 MB (291 MB) |

- Beside the weights: one style file per voice (`voices/<id>.bin`, 0.5 MB each) and each recognizer's `tokenizer.json`. The script's table lists every file. By default it fetches what ships; `--all` adds the losing recognizers, the other Kokoro builds and the three Spanish voices, which are for measuring only.
- The type of Kokoro's `speed` input differs between exports: read it from the model.
- The APK budget also counts the voices and loqui-g2p's 20 MB of embedded data.
- RTen turns f16 weights into f32 when it loads them, so f16 shrinks the APK but not the memory. The int8 builds are tried first.
- `whisper-base.en`'s page names no licence: check the original model's before shipping it.

- [ ] **Step 1: Testing agent, RED:** token ids for a known phoneme string; the detokenizer on both `tokenizer.json` formats; word error rate; and "mistake kept": the error words of a sentence are in the transcript as spoken, ignoring case and punctuation (`goed` heard as `go` is lost).
- [ ] **Step 2: `scripts/device_models.py <folder> [--all]`** downloads into `<folder>`, checks each file's SHA-256 against the table in the script, and skips files already right.
- [ ] **Step 3: Implement the engines.** Greedy decoding, at most 6 tokens per second of audio plus 10. Whisper also gets a variant with an initial prompt written in learner English ("Yesterday I goed to home. She don't like it."), which may stop it from tidying mistakes.
- [ ] **Step 4: The test set** in `sentences.json`: 30 sentences with a mistake (each naming its error words) and 30 correct ones. `measure generate` speaks them with `af_heart`, `am_michael`, `bf_emma`, and with the Spanish voices `ef_dora`, `em_alex`, `em_santa`. L2-ARCTIC and Speak & Improve are used only if their licence and access allow it without registering in the maintainer's name; otherwise the spec records that they were left out.
- [ ] **Step 5: Measure.** `cargo run --release -p vt-device-speech --example measure -- recognizers`, one candidate per process so that memory is its own. Columns: mistakes kept (English voices, Spanish voices), word error rate on correct sentences, resident MB, seconds per second of audio. Then `measure voices` for the Kokoro builds: resident MB, real-time factor, and word error rate of the best recognizer on their audio.
- [ ] **Step 6: Decide by the spec's rule:** the smallest recognizer keeping the mistakes in at least 90 % of the error sentences, with word error rate no worse than Moonshine tiny's, under 300 MB. **If none does, stop: show the maintainer the table and let them decide.** Kokoro: the smallest build under the memory limit whose word error rate is within 2 points of f32's.
- [ ] **Step 7: Record** the table and the choice in the spec. The family that lost moves under `examples/measure/`, so the numbers can be run again without shipping it.
- [ ] **Step 8: Real-model tests.** The testing agent writes them ignored by default, with goldens recorded on the laptop; a CI job with cached models runs them, as the engines job does. Also run `docker build -f services/api/Dockerfile .`: pull requests to `develop` skip it.
- [ ] **Step 9: Commit.** `feat(api): Kokoro and small recognizers in pure Rust, and the measurement that picks one`

### Task 3: The tutor's voice adapter

**Files:**
- Create: `packages/device-speech/src/voice.rs`, `src/chunks.rs`, `src/lazy.rs`
- Test: `packages/device-speech/tests/{chunks,voice}.rs` (testing agent)

**Interfaces:**
- Consumes: `Kokoro`, `ModelSource` (Task 2); `vt_api::ports::speech::TextToSpeech`.
- Produces: `DeviceVoice::new(source: Arc<dyn ModelSource>) -> DeviceVoice`, which implements `TextToSpeech`; `KOKORO_ID: &str = "device/kokoro"`; `chunks(text: &str) -> Vec<&str>`; `within_limit(phonemes: &str) -> Vec<&str>`; `VOICES: &[Voice]` (Kokoro's English voices, `af_*`, `am_*`, `bf_*`, `bm_*`).

- [ ] **Step 1: Testing agent, RED:** `chunks` cuts only after `, ; : — . ! ?` followed by a space (never inside `1,000` or `3:30`) and loses no text; the first chunk ends at the first such cut at or after 12 characters, so that audio starts sooner, and later ones at sentence ends. `within_limit` then splits the phonemes at 510 tokens, between words, or inside a word that alone is longer (a URL). With a fake engine: the stream yields whole PCM16 samples chunk by chunk; dropping the stream stops after the chunk being computed; an emoji-only text yields no audio and no error; two replies never run at once; a failed load is an error for that turn, and the next turn tries again.
- [ ] **Step 2: Implement.** `lazy.rs` loads once on first use and lets a failed load be retried. Inference runs in `spawn_blocking`, one chunk at a time, feeding a channel of one chunk. A British voice uses `Dialect::British`; only the dialect in use is loaded, as each takes tens of MB.
- [ ] **Step 3:** `cargo test -p vt-device-speech --offline --locked`. Expected: PASS.
- [ ] **Step 4: Commit.** `feat(api): Kokoro speaks on the device, clause by clause`

### Task 4: The recognition adapter

**Files:**
- Create: `packages/device-speech/src/hearing.rs`, `src/pauses.rs`
- Test: `packages/device-speech/tests/{pauses,hearing}.rs` (testing agent)

**Interfaces:**
- Consumes: `Recognizer`, `lazy.rs`; `vt_api::ports::speech::SpeechToText`.
- Produces: `DeviceHearing::new(source: Arc<dyn ModelSource>) -> DeviceHearing`; `RECOGNIZER_ID: &str` (`"device/<the chosen one>"`); `cut_at_pauses(samples: &[f32], max_s: f32) -> Vec<Range<usize>>`.

- [ ] **Step 1: Testing agent, RED:** the ranges cover all the samples in order, each at most `max_s`, cut at the quietest 200 ms of the last third; a 300 s turn has every part transcribed and joined with one space; a turn whose loudest 30 ms is under -55 dBFS gives `""` without running the model, while a quiet voice at -45 dBFS is transcribed; a WAV that is not 16 kHz mono PCM16 is an error, not a panic; past `timeout`, or when the turn is dropped, the engine stops at the next token or part, and the next turn does not wait for the rest.
- [ ] **Step 2: Implement**, with `max_s` set to the chosen model's window (Whisper 30 s, Moonshine as measured).
- [ ] **Step 3:** Run the crate's tests. Expected: PASS.
- [ ] **Step 4: Commit.** `feat(api): the learner's voice is recognized on the device`

### Task 5: Speech mode `device` in the api

**Files:**
- Modify: `packages/contracts/src/speech.rs` (`SpeechMode::Device = "device"`), `services/api/src/container.rs` (`Overrides`, wiring), `services/api/src/services/speech.rs`, `apps/desktop/openapi.json` and the generated types
- Test: `services/api/tests/device_speech.rs` (testing agent)

**Interfaces:**
- Produces: `pub struct DeviceSpeech { pub stt: Arc<dyn SpeechToText>, pub tts: Arc<dyn TextToSpeech>, pub models: Arc<dyn SpeechModelServer>, pub recognizer: CatalogEntry, pub voice: CatalogEntry }` and `Overrides.device_speech: Option<DeviceSpeech>`.
- In device mode `GET /v1/speech/models` lists exactly the two shipped models, both installed, with no engines and nothing manageable. Saved ids that are not shipped give way to the shipped ones, without a "missing" notice, since the learner never chose them on the phone. Voice, speed and turn length save as usual. `ModelStatus.base_url` is `""` for the device.

- [ ] **Step 1: Testing agent, RED**, against `server::start_with` with fake adapters: a spoken turn over the WebSocket is transcribed, answered by a stand-in provider and spoken; settings saved by `android-m1` still work; choosing whisper.cpp, or any download, cancel or uninstall, answers 409 "This phone's speech models come with the app."; no request leaves for Speaches or whisper.cpp; no message mentions Speaches, whisper.cpp, Docker, `just` or `VT_`. Without the override, the existing speech suites pass unchanged.
- [ ] **Step 2: Implement:** `tracks` for `Device` is `[Speaches, Voice]`, whose server is `DeviceSpeech.models`. `models()` gets its own branch and `catalog` takes the mode instead of `local: bool`. `saved()` normalizes the ids and `stt_engine`, so that `missing` and `selected` are right. `gpu_stt` is `None`, and downloads are refused before looking at what is installed.
- [ ] **Step 3:** Run the api's suite and the contract tests; regenerate the types. Expected: PASS.
- [ ] **Step 4: Commit.** `feat(api): speech can run inside the api's own process`

### Task 6: The models inside the APK

**Files:**
- Modify: `packages/os/src/android.rs` (`pub fn read_asset(name: &str) -> io::Result<Vec<u8>>`), `packages/os/Cargo.toml` (`ndk = "=0.9.0"` and `ndk-sys = "=0.6.0"`, both already in the lock), `apps/desktop/src-tauri/Cargo.toml` (`vt-device-speech` in `embedded-backend`), `src/embedded/manager.rs`, `gen/android/app/build.gradle.kts` (`noCompress += "onnx"`), `gen/android/app/.gitignore` (`/src/main/assets/models`), `.github/actions/android-apk/action.yml`
- Create: `apps/desktop/src-tauri/src/embedded/speech.rs`
- Test: `apps/desktop/src-tauri/tests/embedded.rs` (testing agent)

**Interfaces:**
- Consumes: `DeviceSpeech`, `Overrides` (Task 5); `DeviceVoice`, `DeviceHearing`, `ModelSource`.
- Produces: `EmbeddedManager::new` also takes `models: Arc<dyn ModelSource>`: the APK's assets on Android, a folder in tests.

- [ ] **Step 1: Testing agent, RED:** the embedded api reports `device` mode with both models ready; it starts without reading any model; a missing model file fails the voice turn with a readable message, and typed turns still work.
- [ ] **Step 2: Implement.** `Context.getAssets()` over JNI, kept as a global reference, gives `AAssetManager_fromJava` its manager; each file is read straight into a buffer of its own length. Nothing is copied to the phone's storage, and nothing is left over after an update. `noCompress` only saves the time to unpack.
- [ ] **Step 3: The APK action** runs `scripts/device_models.py` into `gen/android/app/src/main/assets/models`, cached by the script's hash, unless the action's `cache` input is `"false"`. It fails if a model is missing from the APK or the APK is over 250 MB.
- [ ] **Step 4:** Run the desktop crate's tests, the Android clippy build, and `cargo deny`; check that `cargo tree -p voice-tutor-desktop` without `embedded-backend` has no `rten`. Expected: PASS.
- [ ] **Step 5: Commit.** `feat(desktop): the phone app carries its voice and its recognizer`

### Task 7: Calls and voice settings on the phone

**Files:**
- Modify: `apps/desktop/src/features/practice/practice-page.tsx`, `features/home/home-page.tsx`, `features/settings/settings-page.tsx`, `features/settings/voice-settings.tsx`, `features/settings/speech-section.tsx` (no `just voice`, Speaches or server address), `features/practice/use-recorder.ts`, `features/practice/use-conversation.ts`, `lib/platform.ts` (its comment)
- Create: `apps/desktop/src/lib/keep-awake.ts` (the Screen Wake Lock API; a window flag through a Tauri command if the web view lacks it)
- Test: the matching `*.test.tsx` (testing agent). No Playwright: `vt-api`'s own program has no device mode, so the end-to-end flow waits for milestone 3's emulator.

- [ ] **Step 1: Testing agent, RED:** on "This phone", Practice shows Call, the microphone and the voice switch, and asks for the speech status. The missing-key and missing-model notices also disable Call. Voice settings show the voices with previews, speed and turn length, but no model lists, engines or downloads. Home shows the voice as ready. Call asks for the microphone before the call opens, and `hidden` is ignored while that prompt is up. Leaving the app during a call ends the call and the conversation once, and returning does not restart the microphone on its own. Leaving while recording stops the recording. The screen stays on during a call, and only then.
- [ ] **Step 2: Implement** by removing the `onThisPhone()` gates for speech and reading `mode === 'device'`. Every other phone gate stays.
- [ ] **Step 3:** Vitest, lint, typecheck. Expected: PASS.
- [ ] **Step 4: Commit.** `feat(ui): live calls and the tutor's voice on the phone`

### Task 8: The speed check

**Files:**
- Create: `services/api/src/services/speech_check.rs`, `apps/desktop/src/features/settings/speed-check.tsx`
- Modify: `packages/contracts/src/speech.rs`, `services/api/src/http/speech.rs`, `services/api/src/app.rs`, `packages/os/src/android.rs`, the Tauri commands
- Test: `services/api/tests/device_speech.rs`, `speed-check.test.tsx` (testing agent)

**Interfaces:**
- Produces: `POST /v1/speech/check` → `SpeechCheck { voice_load_ms, first_audio_ms, voice_real_time_factor, recognition_load_ms, recognition_ms, clip_s, heard, resident_mb }`, answering 404 outside device mode; `POST /v1/speech/heard` (PCM16 mono at 16 kHz, 30 s at most, as the conversation's socket takes it) → `{ text }`, also device mode only, for the five sentences; `trait SpeechMeasure { fn unload(&self); async fn load(&self) -> Result<LoadTimes, SpeechError>; }` as a field of `DeviceSpeech`, so that a check after a call unloads first and times a real load; the Tauri command `phone_info` → `{ model, android, ram_mb, app_version }`.
- Settings has no About section, so the check lives in Settings → Voice.

- [ ] **Step 1: Testing agent, RED:** the numbers come from the adapters; a check during a conversation answers 409; a second one while one runs answers 409; the copied text has every value and no token, address or key.
- [ ] **Step 2: Implement.** The clip is a fixed text of about 5 s as the phone's Kokoro has just spoken it, resampled to 16 kHz, so nothing is recorded or shipped. Text is copied with the clipboard API, with a selectable box if that fails.
- [ ] **Step 3: "Read these 5 sentences":** the learner reads five sentences with mistakes, one at a time, and the screen shows what was heard and which mistakes were kept. The copied text includes it only if the learner did it.
- [ ] **Step 4:** Run both suites. Expected: PASS.
- [ ] **Step 5: Commit.** `feat(ui): check this phone's speech speed, and copy the result`

### Task 9: The test APK

**Files:**
- Create: `docs/android-m2-try-this.md`
- Modify: `docs/roadmap.md`, the spec's milestone order, `README.md` if it says the phone has no voice; third-party notices for RTen, loqui-g2p, Kokoro and the recognizer, as a file in the app that Settings → Voice links to (`bundle_backend.py` covers only `vt-api`)

- [ ] **Step 1:** Write the try-this list: the microphone is allowed the first time, a call with Gemini, interrupting the tutor, with and without headphones, a turn with a deliberate mistake, leaving the app during a call, the speed check, OpenRouter as an OpenAI-compatible provider.
- [ ] **Step 2:** Run every suite once. Open the pull request to `develop` and wait for green CI.
- [ ] **Step 3:** One fresh whole-branch review, then one fix pass.
- [ ] **Step 4: Ask the maintainer**, then push the tag `android-m2`.
- [ ] **Step 5:** Record the maintainer's numbers under the spec's "The phone's own numbers". If they miss the limits, follow the spec's order: more threads, a smaller build, then f32 with an 800 MB limit.
