# Roadmap

Each phase ends with something usable and measured. Time boxes are deliberate: if a phase overruns by more than 50 %, stop and re-scope.

## Phase -1: Repository bootstrap
- [x] Local git repo (no remote yet), tooling, workspace layout, CI files, hello-world services with passing tests (2026-10-20)
- [ ] Tauri 2 + React app opens a native window on Linux and Windows. **Linux done** (Fedora 44, WebKitGTK 2.54, shows the api `/healthz`); Windows pending a manual run (CI already compiles, lints and tests the Rust shell on Windows)

## Phase 0: Spike (≤ 5 h)
- [ ] Mic capture inside Tauri on **Linux (WebKitGTK)** and **Windows (WebView2)**. Go/no-go for `getUserMedia`; otherwise native `cpal` fallback. Capture is implemented (AudioWorklet, tested with fakes, 2026-10-22); the manual check in both webviews is pending
- [ ] Silero VAD + Speaches + llama.cpp (Vulkan) + Kokoro wired in a throwaway script on the reference machine
- [ ] Measure voice-to-voice latency. **Go if p50 < 1.5 s**. Every turn reports speech recognition, first word, first sound and full reply times (`transcript.final.stt_ms`, `turn.metrics`), shown under each reply; voice to voice = heard + first sound. Pending: a run on the reference machine with the models downloaded
  - Compare speech recognition on the CPU (Speaches) and the GPU (`just voice gpu`, whisper.cpp) with the `heard` metric
- [ ] `pronounce-assess` / wav2vec2 phoneme model on 10 self-recorded sentences, compared with a commercial app. **Go if obvious errors are detected**

## Phase 1: Conversation MVP (≈ 20–25 h)
- [ ] (done in bootstrap) uv workspace, tooling, pre-commit, CI skeleton
- [x] `vt_contracts` WS protocol + generated TS types
- [x] `api`: settings, container, ports, OpenAI-compatible adapters, health checks
- [x] Chat model providers chosen from the UI: Ollama (local and cloud), OpenAI, Anthropic, Gemini, and any OpenAI- or Anthropic-compatible endpoint. API keys stay in the api and never come back to the UI (2026-10-21)
- [x] Settings stored encrypted: SQLCipher database (SQLAlchemy and its migrations, ready for a Postgres engine), API keys sealed again with AES-256-GCM, master key in the OS keyring (2026-10-22; the whole-file encryption went with [the api in Rust](#the-api-in-rust-2026-12), the sealed keys stayed)
- [x] UI shell: responsive navigation, Home (welcome + status), Settings, light/dark theme, typed API client generated from the api's OpenAPI schema (2026-10-21)
- [x] App (desktop, and Android next): configurable backend address in Settings → Backend, checked before it is used and saved on the device; the "disconnected" message says where to change it (2026-10-22)
- [x] Text conversation over `/ws/session`: streamed replies, Tandem-style corrections in the learner's chosen language, interruptions, per-turn latency (2026-10-22)
- [x] Push-to-talk voice turns: mic capture, local speech recognition (Speaches), the same reply and correction pipeline, interrupting the tutor by speaking (2026-10-22)
- [x] The tutor speaks: sentence-streamed TTS (Kokoro in Speaches), voice on/off per device, interrupting it stops the audio at once (2026-10-22)
- [x] Call mode, hands-free: Silero VAD in the UI ends each turn without a button, talking over the tutor interrupts it, an orb follows whoever talks, captions and corrections for after the call (2026-10-22)
- [x] Teacher: level-aware conversation + structured corrections (2026-10-22)
- [x] UI (desktop + browser): talk screen, live transcript, corrections panel
- [x] Speech settings: Settings → Voice picks the speech-recognition model, the tutor's voice and speed, and the turn length; models download, cancel and uninstall from the UI into a folder shared with Speaches (2026-10-26)
- [x] A model per AI task: providers are registered once (credentials included, any preset more than once, the `VT_LLM_*` one built in) and each task (conversation, corrections) picks a provider and a model, local or API; a failing corrections provider is reported once per conversation. Container integration tests (testcontainers + WireMock, a real Ollama) and Playwright end-to-end tests run in CI ([design](superpowers/specs/2026-11-30-model-per-task-design.md), 2026-12-01)
- [x] UI redesign, "Pasaporte": a passport-and-entry-stamps visual world for every screen in light and dark (oxblood cover shell, security-sage page, stamped corrections and level, guilloché rosettes, Schibsted Grotesk and Red Hat Mono), responsive from phones up, with no change in behaviour ([design](superpowers/specs/2026-11-30-ui-redesign-design.md), 2026-11-30)
- [x] The learning folder: every conversation is saved as a Markdown note, and a note-taking agent (the **Notes** and **Material** tasks, each with its own provider and model) completes it, keeps the learner's goals in `progress.md`, checks the exercises they fill in and writes exercises and guides on request or, with Automatic material on, by itself; the learner's own edits always win, and the tutor starts each conversation with a short memory of the folder. Settings → Learning sets the folder ([design](superpowers/specs/2026-12-01-learning-folder-design.md), 2026-12-02)
- [x] The library: a progress panel (streak, the week's conversations and minutes, exercises, goals, frequent mistakes, recent notes, Generate material), the file tree (create, rename, delete to `.trash/`, search), notes in a sanitised Obsidian-flavoured reading mode with exercises to fill in and check, and an editing mode with live preview and safe autosave; Settings → Learning browses the api's folders ([design](superpowers/specs/2026-12-02-library-design.md), 2026-12-03)
- [ ] `compose.yaml` with `cpu`, `amd`, `external` profiles; README quick start verified on a clean machine

## Phase 2: Pronunciation (≈ 15–20 h)
- [ ] `pron` service: G2P, recognizer, alignment, scoring (typed tensors)
- [ ] Drill mode in `api` and the UI with phoneme highlighting
- [ ] Drill selection from weakest phonemes
- [ ] `just eval-pron` on L2-ARCTIC; results in README

## Phase 3: Polish (≈ 8–12 h)
- [ ] Progress dashboard: streak, recurring mistakes and the week's figures are in the library's panel; weak phonemes pending (they need `pron`)
- [ ] `nvidia` profile, HTTPS profile (Caddy), Tailscale docs
- [x] Multi-arch images on GHCR; desktop installers built in CI; release workflow (v0.1.0, 2026-10-23)
- [ ] Demo video (2 min) and write-up
- [x] Licence: MIT (2026-10-26)

## Phase 4: One-click desktop install, no Docker (≈ 20–30 h)
Goal: download the installer, open it, talk. Docker Compose stays as the server and home-lab install; both run the same code ([architecture.md#distribution](architecture.md#distribution)).
- [x] **Linux and Windows:** the app starts the api, with its own Python (CPython 3.14 from python-build-standalone), and the api starts `llama-server` (the local chat models and the tutor's voice, Kokoro as GGUF) and `whisper-server`: Vulkan builds for AMD, NVIDIA and Intel GPUs that fall back to the CPU, pinned with checksums in `engines.toml`. Closing the app stops everything it started, after the open conversation's note is written ([ADR 16](architecture.md#architecture-decisions-summary), [design](superpowers/specs/2026-12-03-desktop-all-in-one-design.md), 2026-12-04)
- [x] **Linux and Windows:** first-run setup screen: hardware report (GPUs, RAM, free disk), a local chat model or an API recommended from the free GPU memory ([rule](hardware.md#what-the-first-run-recommends)), model downloads one at a time with progress that resume after an interruption, disk-space check, then into Practice (2026-12-04)
- [x] **Linux and Windows:** local chat models in Settings → Language model (three sizes to download and uninstall) and the built-in "This computer" provider; Settings → Backend switches between this computer and another server (2026-12-04)
- [x] **Linux and Windows:** installers built in CI in two flavours, the all-in-one `voice-tutor` and the client `voice-tutor Client`, with whisper.cpp built with Vulkan, third-party notices and no GPL code (2026-12-04)
- [ ] macOS: the engines with Metal, and its installer
- [ ] Pronunciation on ONNX Runtime, so no torch at runtime: the wav2vec2 phoneme model exported to ONNX. The voice no longer needs ONNX: Kokoro runs on llama.cpp
- [ ] Code signing (Windows) and notarization (macOS) when there is a budget for certificates
- [ ] The maintainer's [manual checklist](development.md#manual-checklist-the-all-in-one-app) on installed builds, and the measurements below

### Measurements

Goal 10 of the [design](superpowers/specs/2026-12-03-desktop-all-in-one-design.md#goals). Stop and re-scope if the installer passes ~400 MB without models.

| Measure | Figure | Where it comes from |
|---|---|---|
| Installer size without models, CI builds (Linux `.deb`, `.rpm`, `.AppImage`; Windows `.exe`, `.msi`) | pending (apps.yml) | The "Installer sizes" summary of apps.yml run 47383484148 |
| Installer size without models, a local build | `.deb` 185 MiB, `.rpm` 187 MiB, `.AppImage` 218 MiB | `just bundle-local` on Fedora, before the bundle stopped copying symbolic links as whole files: its backend was 355 MiB, and 276 MiB after that fix. The installers were not measured again. whisper.cpp in this build is the official CPU one, not CI's Vulkan build |
| Time from first launch to the first conversation | pending the maintainer's run | The maintainer's Fedora laptop (Intel Lunar Lake), `.rpm` and `.AppImage` |
| Idle memory | pending the maintainer's run | The same laptop |
| Voice-to-voice latency | pending the maintainer's run | The same laptop: `heard` + `first sound` under a reply |

## The api in Rust (2026-12)
The api, rewritten in Rust with the same behaviour wherever the app can see it ([ADR 17](architecture.md#architecture-decisions-summary), [design](superpowers/specs/2026-12-10-rust-api-design.md)), so it can go inside the Android app next. Done in five milestones on one branch:
- [x] axum, tokio, reqwest on rustls with ring, SQLite through rusqlite: no C dependency but `ring` and SQLite's, held by `cargo deny` and a test
- [x] Every route, event, error and file the UI or the learner sees, checked against recordings of the Python api; the UI's generated types unchanged
- [x] The settings database: API keys sealed per column as before, the file no longer encrypted whole; 0.2's file is moved aside once ([the way back](configuration.md#encryption))
- [x] The system's certificates and proxy (company proxies, antiviruses that inspect HTTPS)
- [x] The all-in-one app ships one binary instead of a bundled CPython; the Docker image is a Debian slim with the binary, built for amd64 and arm64
- [x] The Python api, its contracts, tests, recipes and CI jobs removed; `pron` stays Python

| Measure | Python 0.2 | Rust | Where it comes from |
|---|---|---|---|
| The all-in-one app's backend (bundled) | 276 MiB | 15.5 MiB | `just bundle-local`'s `backend/` on Linux |
| All-in-one `.deb` (local build, CPU whisper.cpp) | 185 MiB (with 0.2's earlier 355 MiB backend; not measured again) | 72.2 MiB | `just bundle-local` on Fedora |
| The api's Docker image | 459 MB | 182 MB | `docker image ls` after `just test-image` |
| Start (to `/healthz`) | 1203 ms | 11.1 ms | `just measure`: 10 starts each, medians |
| Idle memory (RSS, 10 s after start) | 182.0 MiB | 13.9 MiB | the same run |
| Memory during a conversation (peak RSS) | 184.5 MiB | 15.1 MiB | the same run, 3 conversations of 20 turns |
| The learner's message to the chat request | 2.3 ms | 0.6 ms | the same run, 57 turns each, medians |
| The reply's first sentence to its first audio frame | 1.7 ms | 0.6 ms | the same run |

The measured turn latencies are the api's own share of a turn, against fake model servers: from the learner's message to the chat request, and from the reply's first sentence to its first audio frame. Measured on 2026-12-17 on the maintainer's laptop (Intel Core Ultra 7 258V, Fedora, kernel 7.3, on AC power, performance governor), the release build against the last Python api (commit `6f457fd`), alternating in three rounds; the harness's own floor was 0.003 ms.

## Android app with the backend inside (project 2)
The reason for the Rust api: the Android app runs the same api in-process, so a phone works with no computer.
- [x] Its own design ([spec](superpowers/specs/2026-12-18-android-app-design.md), 2026-12-18)
- [x] Milestone 1, the api inside the app ([plan](superpowers/plans/2026-12-18-android-m1-app-with-api.md)):
  - [x] The Tauri crate in the root Cargo workspace, so the app links `vt-api` as a library (the release profile keeps unwinding; the api's own CI excludes the crate)
  - [x] A per-launch token guards the api inside the app (`VT_API_TOKEN`: Bearer header, `?token=` on the socket, redacted from the log)
  - [x] rustls' platform verifier started from Java (JNI), so the phone's own certificate store replaces the bundled Mozilla roots
  - [x] The master key wrapped by the Android Keystore; a database it can no longer open is moved aside, the notes kept
  - [x] Settings → Backend on the phone: "This phone" (the api inside) or "Another server"; typed practice through an AI provider's key; leaving the app ends the conversation and writes its note
  - [x] A test APK per milestone, as a GitHub prerelease (tag `android-m<N>`, [what to try](android-m1-try-this.md))
- [ ] Milestone 2, live calls on the phone (first priority, 2026-12-21): Kokoro for the voice and a small recognizer, both inside the APK; the conversation through an AI provider's key (Gemini, OpenRouter and others)
  - [x] The small speech recognizers measured: Moonshine base (int8), which keeps the most mistakes in the memory a phone has
  - [x] Kokoro and Moonshine on the phone, the Call button, and the speed check
  - [ ] Tried on a real phone, and its speed recorded
- [ ] Milestone 3: end-to-end tests on an Android emulator in CI, and the docs
- [ ] Last, much later: a small chat model (such as Gemma) running on the phone

## Later / maybe
- Python 3.15 once torch, onnxruntime and ctranslate2 publish cp315 wheels (one-line change: `.python-version` + `requires-python`)
- TypeScript 7 (native compiler) once `typescript-eslint` supports it; Node 26 LTS (2026-10-28) when convenient
- Try Astral's `ty` as the type checker once it leaves beta
- Pipecat or WebRTC transport as an alternative to the hand-written WebSocket
- The Docker flavour's voice on llama.cpp's Kokoro, as in the all-in-one app (it keeps Speaches for now)
- Wake word ("hey tutor") with a local model
- More learner L1s
