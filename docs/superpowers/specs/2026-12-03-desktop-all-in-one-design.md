# The all-in-one desktop app: the whole backend inside the installer

Status: approved by the maintainer on 2026-12-03. The maintainer took the product decisions in conversation (marked *maintainer*); the writer's calls are listed at the end. Branch `feat/all-in-one` from `develop`; one pull request holds this document, the implementation and its tests.

This is phase 4 of the roadmap ("one-click desktop install, no Docker"), narrowed to Linux and Windows. Pronunciation (phase 2) is not built yet, so `pron` is not part of it.

## Why

Today every app is a client. The desktop installers and the Android APK contain the window and the UI only. Whoever installs them must also run the backend with Docker: the api, Speaches for speech recognition and the tutor's voice, and llama.cpp or Ollama for the chat model. That means cloning the repository, installing Docker (and WSL2 on Windows) and picking a hardware profile.

The maintainer wants a desktop app that is **plug and play**: install it, open it, and talk to the tutor, with no Docker, no terminal and no Settings to fill in first. Some computers cannot run models well, so a second desktop app stays a pure client that connects to a backend on another machine. Phones stay pure clients.

## Decided by the maintainer (2026-12-03)

- **Two desktop flavours, for Linux and Windows:**
  - **All-in-one.** Opening the app starts the whole backend as processes of the app: the api, speech recognition, the tutor's voice and, if chosen, the chat model.
  - **Client (UI only).** Today's app, for computers where running the models would be too heavy. It connects to a backend elsewhere through Settings → Backend.
- **Phones: client only.** Running the api (Python) and a useful chat model on a phone is not viable; the voice models alone could run, but that would mean rewriting the backend.
- **No release yet.** Deploying the server with a login comes last, after this.
- **The chat model is chosen on a first-run screen** (option B). The voice is always local. The screen recommends "a local model" or "an API" from the computer's hardware, and the learner confirms with one click.
- **Models are downloaded by the app on first run**, with progress, not shipped in the installer. Updates never download them again.
- **After the first run** the app works offline when the chat model is local.
- **Closing the app stops every process** it started.
- **The learning folder** defaults to `Documents/voice-tutor`, so Obsidian can open it, and Settings → Learning → Browse… shows the computer's own folders.
- **Settings → Backend stays** in the all-in-one app. Pointing it at another server stops the local backend; going back to "This computer" starts it.
- **macOS later.**
- **Approach B:** Tauri starts only the api; the api starts and stops the model engines.
- **The voice runs on llama.cpp** (Kokoro converted to GGUF), not on ONNX Runtime with espeak-ng. In a listening test of eight tutor sentences, the maintainer found both equally good. Whisper transcribed both word for word the same; only rare names differed.

## Goals

1. **An all-in-one installer** for Linux (`.deb`, `.rpm`, `.AppImage`) and Windows (NSIS `.exe`, `.msi`). It holds the UI, the api with its own Python, and the llama.cpp and whisper.cpp engines. It needs no Docker and no system Python.
2. **A client installer** for each OS: today's app under a new name, and unchanged in behaviour. The Android APK keeps its behaviour.
3. **A first-run screen**, shown when the local backend has no usable chat model or no voice models:
   - it states the computer's hardware: GPU and its memory, RAM, free disk;
   - it lets the learner choose the chat model, local or an API, with a recommendation;
   - it downloads what is needed, with progress per model, and opens the app when done.
4. **One local backend lifecycle**, owned by the app:
   - starts with the window, on a free loopback port;
   - shows "Starting…" until the api answers;
   - restarts the api if it dies;
   - stops everything on exit after giving an open conversation time to save its note.
5. **The api runs the engines in local mode:**
   - one `llama-server` in router mode for the tutor's voice (Kokoro) and any local chat models;
   - one `whisper-server` for speech recognition.

   The api starts an engine only when something needs it, restarts it if it crashes, and reports its state.
6. **Local chat models are managed from the app:**
   - a small curated catalog to download and uninstall in Settings → Language model;
   - a built-in "This computer" provider that every AI task can pick, as with any other provider.
7. **Downloads survive interruptions.** A download cut by the network, by closing the app or by a crash continues where it stopped on the next try. A full disk is refused before starting.
8. **GPU when there is one.** The engines use Vulkan (AMD, NVIDIA, Intel, integrated GPUs included) and fall back to the CPU by themselves.
9. **Engine versions are pinned with checksums** in one manifest. CI builds both flavours of both OSes from it, and a `just` recipe gives developers the same engines.
10. **Measured:**
    - installer size without models;
    - time from first launch to the first conversation;
    - idle memory;
    - voice-to-voice latency on the maintainer's laptop.

    The figures are written in the docs.
11. **Tests at every layer** ship in this pull request, under the same roles as projects 1–3 (see "How it gets built").

## Non-goals

These were set aside by the maintainer:
- macOS.
- Running models on phones.
- A server login, and running the server for other people.
- Publishing a release.

These are the writer's calls:
- **Pronunciation scoring (`pron`).** Phase 2 will decide how it runs locally.
- **Changing the Docker flavour.** It keeps Speaches; moving it to llama.cpp's Kokoro is a possible later step.
- **An auto-updater, and code signing.** Windows SmartScreen still asks, as today.
- **A system tray icon, or running in the background after the window closes.**
- **Choosing the GPU, or forcing the CPU**, from the UI.
- **Speech recognition through llama.cpp** (Qwen3-ASR, Voxtral). Whisper stays.
- **Languages other than English for the voice.** Kokoro's other voices are not listed.

## Anti-goals

The work fails, even if it technically runs, if any of these happens:
- **A process outlives the app**, after a normal exit or after a crash of the app or the api. This includes the api, an engine, or a router's child.
- **A conversation's note is lost on exit.** Closing the window must let the api write the open conversation, as `docker compose stop` does today with its 20 s grace period.
- **The first run strands the learner.** A failed or interrupted download, a full disk, no network or a missing GPU each ends on a clear message and a way forward, never on a spinner.
- **The installer carries GPL code**, which would put the all-in-one distribution under GPL terms. espeak-ng and phonemizer stay out.
- **Anything on the computer other than the app can use the local api or its engines without effort.** That means DNS rebinding, a web page guessing a fixed port, or the router answering any origin.
- **The Docker flavour, the client or the phone app changes behaviour.**
- **A model download is repeated by an update or a reinstall.**

## Constraints

- **The api stays one codebase.** Local mode is a different wiring in `container.py`: new adapters behind existing or new ports, chosen by settings. Docker keeps today's wiring. The import-linter contracts hold.
- **The UI stays one codebase.** The flavour shows only through what the Tauri side reports, and through what the api already reports (engines, providers, models).
- **The Rust shell keeps `unsafe_code = "forbid"`.** Process-group and job-object code comes from a maintained crate, `process-wrap`, with kill-on-job-close on Windows.
- **Dependency ages.** New crates, Python packages, the Python runtime and engine builds are pinned at versions at least two weeks old.
  - Kokoro support landed in llama.cpp on 2026-11-17 (#32413). The pinned build must be later than that and at least two weeks old.
  - The engines' archives are taken from their official releases where they exist, and verified by SHA-256.
- **No system dependencies on Windows** beyond Windows 10 or newer and WebView2.
- **Linux dependencies.** On Linux the packages declare what the engines need: `libgomp1`, OpenSSL 3, and the Vulkan loader as optional. The binaries are built on Ubuntu 22.04 so they run on that and newer, and on Fedora.
- **Coverage stays at or above 97 %** in every language. The UI tests find elements by role, label and text.
- **Installer budget:** about 400 MB without models, the roadmap's stop-and-rescope line.

## Approaches

**Who starts the engines.**
1. **Tauri starts only the api; the api starts the engines** (chosen, *maintainer*).
   - The api already decides which model each task uses, downloads models and stores settings. So it also knows when an engine must start, restart with another model, or not run at all: llama.cpp loads no chat model when the learner uses an API.
   - One source of truth. The same local mode can later run a home server without Docker.
2. Tauri starts everything.
   - The api barely changes.
   - But model changes made in Settings would have to restart processes that Rust owns, duplicating the api's knowledge in Rust and the UI.
3. Everything inside one Python process, through Python bindings to whisper.cpp and llama.cpp.
   - Vulkan builds of those bindings must be compiled by hand and lag behind upstream.
   - A crashing model takes the api down. Rejected.

**The tutor's voice.**
1. **Kokoro on llama.cpp (GGUF)** (chosen after the listening test, *maintainer*).
   - The same Kokoro-82M weights.
   - English pronunciation comes from the dictionary stored in the model, and words missing from it are predicted from their spelling. No espeak.
   - It runs in the same engine as local chat models.
   - It was twice as fast as Speaches on the maintainer's laptop (Intel Lunar Lake).
   - Licences: MIT and Apache-2.0.
2. Kokoro on ONNX Runtime inside the api (`kokoro-onnx`).
   - It does not install on Python 3.14; its code would have to be copied.
   - It needs espeak-ng (GPL-3.0) for pronunciation, so the installer would be distributed under GPL terms, or espeak-ng would have to be built and shipped as a separate program.
3. Speaches as is.
   - Its image is 3.35 GB of Python and ML libraries. Rejected.

**How models arrive.**
1. **The app downloads them on first run** (chosen, *maintainer*).
   - One flow for all five installer formats.
   - The app knows the hardware, so it can size the chat model.
   - Models persist across updates.
2. Inside the installer.
   - About 0.5 GB more, up to 3 GB with a chat model, downloaded again with every update.
3. Downloaded by the installer.
   - Only NSIS can do it, with no progress UI and no retry.

**How the api is packaged.**
1. **A relocatable CPython from python-build-standalone** (writer's call), as uv uses. The locked, non-editable requirements are installed straight into it (no virtual environment), and it is shipped as Tauri resources.
   - It runs exactly like development and CI, with no freezing hooks.
   - About 35 MB for Python, plus the packages.
2. PyInstaller in onedir mode. It works on 3.14 but needs hand-written hooks for `sqlcipher3`, and behaves differently from development.
3. Nuitka and PyApp were rejected:
   - Nuitka needs long C builds.
   - PyApp installs itself into the user's folder on first run, a second copy on disk.

## Design

### The process tree

```
voice-tutor (Tauri)                    window + UI; owns a kill-on-close job (Windows) / process group (Linux)
└── api (bundled CPython, uvicorn)     127.0.0.1:<free port>; local mode
    ├── llama-server --models-preset   127.0.0.1:<free port>, per-launch API key
    │   ├── child: Kokoro (voice)      loaded on demand by the router
    │   └── child: <chat model>        only if a local chat model is in use
    └── whisper-server                 127.0.0.1:<free port>; only if a recognition model is installed
```

**Tauri** starts the api, never the engines.
- **The api exits when its stdin closes.** In local mode a watcher thread treats end-of-file as a shutdown request.
- **A normal exit:**
  1. Tauri closes the api's stdin.
  2. The api shuts down gracefully: the open conversation's note is written, and the engines are stopped.
  3. Tauri waits up to 15 s, then kills the job.
- **A crash or kill of the app** leaves nothing running:
  - Windows: the job object's kill-on-close.
  - Linux: the process group, plus `PR_SET_PDEATHSIG`, plus the stdin end-of-file.
- **A crash of the api alone kills its engines.** The api spawns them so they die with it: a death signal on Linux, and its own kill-on-close job on Windows, nested in the app's job.

**On Windows**, no console window ever appears for any process.

### Tauri: the local backend

The cargo feature `local-backend` plus a Tauri config overlay (`tauri.local.conf.json`) make the all-in-one flavour. Without them the build is today's client.

**What the overlay adds:**
- the resources `backend/` (CPython plus the api), `engines/llama/` and `engines/whisper/`. The two engines stay in separate folders because their `ggml` libraries share file names but not versions;
- the product name `voice-tutor`, and the Linux package dependencies.

**At launch**, unless the saved choice is another server:
1. Pick a free loopback port.
2. Start the api with:
   - `VT_HOST=127.0.0.1` and `VT_PORT`;
   - `VT_LOCAL_ENGINES_DIR=<resources>/engines`;
   - `VT_DATABASE_URL`, `VT_SECRET_KEY_FILE`, `VT_SPEECH_MODELS_DIR` and `VT_LOG_DIR`, all under the app's data folder;
   - `VT_NOTES_DIR=<Documents>/voice-tutor`.
3. Wait for `/healthz`. A port taken in the meantime means retry on another port.

**Where things live** (Tauri's `app_data_dir`):
- `models/` holds every downloaded model, in the Hugging Face cache layout the api already uses;
- `voice-tutor.db` holds the settings;
- `logs/` holds the logs of the api and of each engine, rotated;
- the master key goes in the OS keyring when there is one, else in `secret.key` there. The existing logic stays.

**What the UI learns from Tauri.** A command returns the local backend's state:
- `off` (another server is in use);
- `starting`;
- `ready` (with its URL);
- `failed` (with a message and the log folder).

An event announces every change. There are also commands to restart it, and to switch between "This computer" and another server.
- **The saved choice** lives on the Rust side, so it is known before the UI loads, and the api is not started for nothing when another server is used.
- **Restarts.** If the api exits unexpectedly, Tauri restarts it, at most 3 times in 2 minutes, then reports `failed`.

**`platform.ts`.** In the all-in-one app, the default backend is the URL Tauri reports instead of `http://localhost:8080`. A server saved in Settings → Backend still wins. The client app and the phone keep today's rules.

### The api: local mode

Local mode is on when `VT_LOCAL_ENGINES_DIR` is set. It changes the wiring, not the domain.

**The engine supervisor.** This is a new service behind a port. The adapter is process-based; the tests use fakes.
- **Starting:** it picks free loopback ports, starts `whisper-server` and `llama-server` with their arguments, and waits for each one's health check.
- **Restarting:** a crashed engine is restarted with backoff from 1 s to 30 s. After 5 failures in 10 minutes it is reported as stopped, and the next request that needs it tries again.
- **Logging:** each engine's output goes to its log file.
- **Status:** it reports each engine's state for the existing status routes, so Settings and the "disconnected" messages explain a stopped engine.
- **`llama-server` runs in router mode** from a preset file the api writes, listing:
  - Kokoro (its model and its `mmproj`);
  - each installed local chat model.

  The preset is rewritten, and the router restarted, when the set of installed local models changes. The router loads models on demand and unloads the least recently used one when GPU memory runs short.
  - Each launch gets a new random API key (`--api-key`), which the api sends.
- **`whisper-server`** starts on the selected recognition model with the routes the api already uses: `--request-path /v1 --inference-path /audio/transcriptions`. Its `/load` switches models as it does today.

**The wiring in local mode:**
- **Speech recognition** is the existing `WhisperCppSpeechToText`, pointed at the local server.
  - The models root is the local `models/` folder.
  - Speaches does not exist here, so the engines listed are whisper.cpp only.
  - The existing "GPU" wording becomes "This computer", because it may run on the CPU.
- **The voice** is the existing `OpenAITextToSpeech`, pointed at the router.
  - The model is the router's name for Kokoro.
  - It sends `stream_format: "audio"` so audio streams as it is produced.
  - The voice list comes from a new adapter for the `SpeechModelServer` role, which reads the router's `GET /props`. It keeps the English voices only (`a*` and `b*`), with accent and gender taken from the name.
  - **Speed:** at the same speed setting, the llama.cpp voice spoke about 12 % slower in the test. The learner's speed setting keeps meaning today's pace (the builder calibrates the factor).
- **The chat model.**
  - The environment provider (`VT_LLM_*`) becomes the built-in **"This computer"** provider: the router's URL and key, listing the installed local chat models.
  - Saved providers work as today, so a learner who picks an API at first run simply has that provider saved for the conversation task.
  - The other tasks default to "same as conversation", as today.
  - When a conversation starts on a local model, the api asks the router to load it, so the first reply is not slowed by loading.
- **Security.** In local mode the api answers only requests whose `Host` is its own loopback address and port. That blocks DNS rebinding. CORS and the WebSocket origin check stay as they are.

**The catalog** grows, in `domain/speech.py` and a new list of local chat models:
- **Recognition:** whisper.cpp `ggml-small.en-q8_0.bin` (252 MiB) is the default; `ggml-base.en-q8_0.bin` (78 MiB) is offered for slow computers.
- **Voice:** `ggml-org/Kokoro-82M-GGUF`. It is one catalog entry of two files: the model (59 MiB) and the `mmproj` (199 MiB).
- **Chat, three tiers** of current instruct models, Q4, at least two weeks old:
  - small: about 1–2 GB;
  - medium: about 2.5–3 GB, today's default class, `gemma-3-4b-it`;
  - large: about 7–9 GB.

  Which tier a computer gets is decided only by the recommendation rule below. The builder picks the exact files. Each must return valid corrections with the app's prompts, checked through the existing container tests' stubs and one real run.

**Downloads.**
- They reuse `HfModelFiles` and its progress, with two changes:
  - an entry can have several files, as Kokoro does;
  - a download that was interrupted, as opposed to cancelled by the learner, keeps its partial file and resumes.

  `cleanup()` must spare those files.
- The first-run downloads run as a queue, one model at a time, with progress for each and in total.
- A download that cannot fit on the disk is refused before it starts (507, as today).

**The hardware report**, `GET /v1/system`, only in local mode:
- **GPUs:** each device as `llama-server --list-devices` reports it, with name, total and free memory. These are exactly the devices the engine will use.
- **RAM:** total and available.
- **Disk:** free space on the models folder.
- **Recommendation:** the recommended chat choice and the tier that fits. The rule:
  - **A discrete GPU:** the largest tier whose file plus 1.5 GB fits in that GPU's free memory.
  - **An integrated GPU** (one that shares the system's memory, such as Intel Lunar Lake): the same fit test, capped at the medium tier. Shared memory is slower, and a larger model would hurt voice-to-voice latency.
  - **No GPU, or none where even the small tier fits:** the recommendation is "an API". "On this computer" still offers the small tier, marked "may be slow on this computer".
  - **Several GPUs:** the one that gives the largest tier.
  - `--list-devices` reports names and memory but not the device type. The builder finds out whether a GPU is integrated by another route: Vulkan's device type, ggml's `uma` flag, or the GPU APIs of the OS.

**Setup state**, `GET /v1/setup`, also only in local mode. It is derived, never stored:
- **Voice:** whether the recognition and voice models are installed.
- **Chat:** whether the conversation task has a usable provider. That means either:
  - it resolves to "This computer" and the selected local model is installed;
  - or it resolves to a saved provider.

  Test results are not stored: no migration, and offline launches never send the learner back to the first-run screen. The first-run screen's "An API" path enables Start only after the provider's Test passes. A key revoked later shows the existing provider errors, not the first-run screen.
- **Downloads:** the queue's progress.
- **Starting it:** `POST /v1/setup` takes the choice (a local tier, or "API" after a provider was saved through the existing provider routes) and starts the queue.

### The UI

**Starting.** While the local backend is `starting`, the window shows a quiet "Starting voice-tutor…" screen.
- **On `failed`:** the message, a Restart button and "Open logs folder".
- **On `ready`:** the app routes to the first-run screen when `GET /v1/setup` says something is missing, else to the app.

**The first-run screen** follows DESIGN.md; the copy below is indicative.
```
┌ Welcome to voice-tutor ──────────────────────────────┐
│ This computer: Intel Graphics (LNL) · 10 GB free     │
│                32 GB RAM · 120 GB free disk          │
│                                                      │
│ Chat model                                           │
│  ● On this computer: <medium tier> · 2.5 GB  (recommended)
│  ○ An API: Anthropic, OpenAI, Gemini, Ollama…        │
│     └ the existing provider form, inline, with Test  │
│                                                      │
│ Voice (always on this computer): Whisper + Kokoro · 0.5 GB
│                                        [ Start ]     │
└──────────────────────────────────────────────────────┘
→ one progress row per model (name, MB of MB, speed), Cancel
→ done: into Practice
```

- **"An API"** opens the existing provider form inline. It is saved and tested as in Settings → Language model, and becomes the conversation provider.
- **On a failed or interrupted download** the screen offers "Try again", which resumes.
- **Offline:** the screen says it needs the internet once, for the downloads.
- **Cancel:** the screen stays usable, and Start begins again.

**Settings in the all-in-one app:**
- **Backend:** "This computer" (with its state) or "Another server" (today's field and Check and use).
  - Switching stops or starts the local backend through Tauri, then reloads, as today.
- **Voice:** the same screen, fed by what the api reports.
  - The engines are "This computer" (whisper.cpp).
  - The voice models are Kokoro's English voices.
  - Download and uninstall work as today.
- **Language model:** the provider list shows the built-in "This computer". A **Local models** list shows the catalog tiers with size, status, Download, Uninstall and progress. It reuses the Voice screen's model rows.

**The client app** and the phone app are unchanged, apart from the client's name.

### Build, CI and development

**`engines.toml`**, at the repo root, is the manifest. For each engine and OS it holds the version, the URL and the SHA-256:
- **llama.cpp:** the official `bin-win-vulkan-x64.zip` and `bin-ubuntu-vulkan-x64.tar.gz` of the pinned build. Both fall back to the CPU by themselves.
- **whisper.cpp:** it publishes only CPU builds, so CI builds `whisper-server` with `-DGGML_VULKAN=ON` at the pinned tag.
  - Linux on Ubuntu 22.04, with the LunarG SDK.
  - Windows with the LunarG SDK.
  - The result is cached by tag.
- **python-build-standalone:** the pinned CPython 3.14 `install_only` archives.

**`apps.yml`** builds four sets of desktop installers (all-in-one and client, for Linux and Windows) and the APK.
- The all-in-one jobs:
  1. assemble `backend/` with `uv export --no-dev --no-editable` installed into the standalone CPython;
  2. fetch and verify the engines;
  3. build with `--features local-backend --config tauri.local.conf.json`.
- `release.yml` publishes them under fixed names:
  - `voice-tutor-<os>…` for the all-in-one, the main download;
  - `voice-tutor-client-<os>…` for the client.

  Its notes table lists both.

**Development:**
- `just engines` downloads (or, for whisper.cpp with Vulkan on Linux, builds) the pinned engines into a git-ignored `.engines/`.
- `just desktop-local` runs `tauri dev` with the feature. In debug builds the api starts from the repository with `uv run vt-api`, not from a bundled runtime.

**Licences.** A third-party notices file ships in the bundle:
- llama.cpp, whisper.cpp and ggml (MIT);
- CPython (PSF) and OpenSSL (Apache-2.0);
- SQLCipher (BSD);
- every bundled Python package's licence.

Models are downloaded, not shipped: Kokoro is Apache-2.0 and Whisper is MIT. No GPL component ships.

### Docs

- **`docs/architecture.md`:** ADR 16 covers the all-in-one process tree, llama.cpp for both chat and voice, the bundled CPython, and the local-mode security. The Distribution table moves the all-in-one from "Phase 4" to built, for Linux and Windows.
- **README:** the download table lists both desktop flavours, and the text drops "Today the apps are clients".
- **`docs/configuration.md`:** the local-mode variables.
- **`docs/development.md`:** `just engines`, `just desktop-local`, and the manual checklist.
- **`docs/hardware.md`:** what the first-run screen recommends and why.
- **The roadmap** ticks the Phase 4 items that are done and records the measurements.

## How it gets built: roles and tests

The maintainer's standing rule, as in projects 1–3: **the implementer writes only implementation code; a separate testing agent writes only tests and audits the work.**
- The implementer never creates or edits a test.
- The testing agent never edits implementation code.
- For each plan task, the testing agent first writes the failing tests (red), and the implementer makes them pass (green). The testing agent then audits the result and adds deeper tests: edge cases, regressions, the anti-goals.

**Test layers**
- **Unit (pytest):**
  - the supervisor with a fake process launcher: start, health wait, backoff, give-up, restart on demand, status;
  - the preset file;
  - the router's voice adapter (`/props` to English voices);
  - the hardware report's parsing of `--list-devices` (none, one GPU, an integrated GPU, malformed output);
  - the recommendation rule;
  - setup state;
  - multi-file catalog entries;
  - resume versus cancel in `HfModelFiles`;
  - the `Host` check;
  - the stdin shutdown;
  - local-mode wiring, including that Docker wiring is unchanged.
- **Unit (cargo test):**
  - the backend-choice store;
  - the restart policy (3 times in 2 minutes);
  - port selection with retry;
  - the environment the api is given.

  Pure modules as today; the Tauri wiring stays out of coverage, as `shell.rs` does.
- **Integration with real engines:** a new CI job on Linux, plus a Windows job for the process-lifetime tests.
  - The pinned `llama-server` and `whisper-server` run with small cached models: `ggml-tiny.en-q8_0.bin` (42 MiB), Kokoro, and a tiny chat GGUF.
  - It covers:
    - the api starting both engines;
    - a real transcription;
    - real Kokoro speech, streamed as PCM at 24 kHz;
    - a chat reply through the router;
    - a model switch;
    - an engine killed and restarted;
    - the api killed, with no engine left behind;
    - stdin closed, with a clean exit and the note written.
- **Integration with testcontainers:** the Docker flavour's existing suites keep running unchanged; they are the guard that it did not move.
- **UI (Vitest):**
  - the Starting and Failed screens;
  - the first-run screen: recommendation, local versus API, progress, a failed download, try again, offline;
  - Settings → Backend with "This computer";
  - the Local models list;
  - `platform.ts` with the Tauri-reported URL.

  Tauri's IPC is mocked with `@tauri-apps/api/mocks`.
- **End to end (Playwright):** the browser build against the real api in local mode with the real engines and the tiny models, the Tauri bridge mocked.
  1. A fresh data folder shows the first-run screen with the hardware report.
  2. Choosing local downloads the models (served from a local mirror of the tiny files) and lands in Practice.
  3. A typed message gets a reply from the local chat model and is spoken by Kokoro.
  4. Choosing "An API" with a WireMock provider sets up the conversation and skips the chat download.
  5. Settings → Voice lists Kokoro's English voices and previews one.
  6. Settings → Backend switches to another server and back.
- **Manual, on installed builds**, before merging. The maintainer runs it, like the manual tests of projects 1–3. The pull request is opened with CI green, and its description says what is left for this check:
  - Linux `.rpm` and `.AppImage` on the maintainer's Fedora laptop (Intel Lunar Lake, integrated GPU). The measurements of goal 10 come from this machine.
  - Windows `.exe` on the maintainer's Windows desktop, which has an AMD GPU, so the Vulkan path is tried on real hardware.

  The checklist:
  - first run, local and API;
  - a voice conversation;
  - close mid-conversation, and the note is there;
  - kill the app from the task manager, and no process is left;
  - reopen offline;
  - switch to another server and back;
  - uninstall.

## Left to the builder

- Exact copy beyond the strings above, and the screens' layout within DESIGN.md.
- The pinned versions:
  - llama.cpp build;
  - whisper.cpp tag;
  - CPython 3.14 patch level;
  - `process-wrap`;
  - the three chat tier files.

  Each must be at least two weeks old, with the constraints above.
- How the api detects RAM: the standard library or a small pinned package.
- How the router is told about models: a preset file, or `--models-dir` plus load and unload calls, as long as the behaviour above holds.
- The calibration factor that keeps the voice's speed setting at today's pace.
- Whether `whisper-server` accepts an API key. If it does, use a per-launch key as with llama.cpp; if not, loopback plus a random port is accepted.
- How the Linux Vulkan build of whisper.cpp is produced: a full build, or the official CPU archive plus a `ggml-vulkan` built at the same tag.

## To verify first (the plan's first task)

**What the listening test used.** llama.cpp nightly `b12952` (2026-12-03, Linux Vulkan archive), run as a single model: `llama-server -hf ggml-org/Kokoro-82M-GGUF`. It made whole WAV files, not streams, and read the voice list from `GET /props`. That build is too new to pin.

**The pin** is the newest build at least two weeks old when the engines task runs. It must be later than 2026-11-17.
- If router mode or streaming fails on it, the plan takes the fallbacks below at once rather than waiting for a newer build. Upgrading to the main design is a later, separate change.
- The builder regenerates the eight sentences of the listening test with the pinned build. The maintainer listens to them before merging; this is on the manual checklist.

These are unverified, and each has a fallback:
- **The router serves Kokoro.** `llama-server` in router mode serves Kokoro's `/v1/audio/speech` and `/props` by the request's `model`, with the `mmproj`.
  - Fallback: a second `llama-server` dedicated to the voice, started by the same supervisor.
- **Streaming speech.** `stream_format: "audio"` with `response_format: "pcm"` streams through the OpenAI SDK's streaming response as the adapter expects.
  - Fallback: one non-streamed request per sentence. The app already speaks sentence by sentence, and the test generated a sentence in about 1 s.
- **Subprocesses under uvicorn on Windows.** asyncio subprocesses and the nested job object work there.
  - Fallback: threads with `subprocess.Popen`.

## Calls made while writing this up

- **Naming.** The all-in-one takes the existing product name, identifier and release file names, `voice-tutor`: it is the main download. The client becomes "voice-tutor Client", with the identifier `io.github.generalerdon.voicetutor.client`, so both can be installed side by side. The Android identifier does not change.
- **Packaging.** The api ships as python-build-standalone CPython plus the locked packages, as Tauri resources.
- **Lifecycle.**
  - The api exits on stdin end-of-file, and is given 15 s to shut down gracefully on exit.
  - The app restarts the api at most 3 times in 2 minutes.
  - An engine is restarted with backoff, and given up after 5 failures in 10 minutes.
- **Security in local mode:**
  - loopback only, with random ports;
  - a `Host` check against DNS rebinding;
  - a per-launch key on llama.cpp.

  No login, as the maintainer asked.
- **The default models.**
  - Recognition: whisper.cpp small.en q8, with base.en offered.
  - Voice: Kokoro's American female voice `af_heart`, today's default.
  - Chat: three tiers.
  - The recommendation rule is "file + 1.5 GB fits in free GPU memory".
- **Downloads resume** after an interruption. Only the learner's Cancel deletes partial files.
- **The models live in the app's data folder.** Uninstalling the app leaves them, as most model apps do; Settings uninstalls them one by one.
- **`GET /v1/system` and `GET /v1/setup` exist only in local mode.** The Docker flavour answers 404, and the client and phone never ask.
- **Speech recognition stays on whisper.cpp,** whose support the api already has, rather than llama.cpp's speech models.

Settled after the builder check (a fresh reviewer read this document and asked four questions):
- **The recommendation rule is exact.**
  - An integrated GPU is capped at the medium tier.
  - With no fitting GPU the recommendation is an API, and the small tier stays on offer.
  - The tiers carry no thresholds of their own.
- **A usable chat provider needs no stored test result.**
  - First run's API path requires a passing Test before Start.
  - Nothing new goes into the database, so the Docker flavour's data does not change.
- **The llama.cpp pin.** It is the newest build at least two weeks old.
  - If a feature is missing on it, the fallbacks are taken at once.
  - The maintainer listens to the pinned build's voice before merging.
- **The manual checklist and the measurements** are the maintainer's, on their Fedora laptop and their Windows desktop with an AMD GPU, before merging.
