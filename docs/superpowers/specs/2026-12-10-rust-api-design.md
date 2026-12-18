# The api in Rust

Status: draft, 2026-12-10. One pull request into `develop` from `feat/rust-api`. The maintainer agreed to the findings and proposals below on 2026-12-10, chose on-device speech recognition for the phone (option A), and asked to go ahead without further questions. Decisions marked **(my call)** are the builder's, open to correction.

This is the first of two projects:

1. **The api in Rust (this document).** It replaces the Python api with one that behaves the same, for the desktop app, Docker and development. The UI does not change.
2. **The Android app with the backend inside.** The APK runs this api in-process, with Kokoro (the tutor's voice) and a small speech recognizer on the phone. There are no model downloads on the phone's own backend: conversation needs an API key or another backend, such as the learner's PC. It gets its own design after this one is merged, informed by the spike below.

## Why

- **The phone.** The maintainer wants the small models (the voice, speech recognition and, later, pronunciation) to run inside the Android app, the way the Windows installer carries everything. Python cannot be embedded in an APK in any practical way; Rust can, because the Tauri shell is already a Rust library that Android loads.
- **Performance.** Startup, memory and per-turn overhead. Python was the proof of concept.
- **One backend language.** The desktop shell is already Rust.

## The spike (2026-12-10)

A throwaway program checked that the phone's models run in pure Rust: Kokoro through RTen 0.28.0 (a pure-Rust ONNX runtime) with phonemes from loqui-g2p 0.4.0 (a pure-Rust port of misaki, Kokoro's own G2P, with a small neural model for unknown words instead of the GPL espeak-ng), and Moonshine tiny through speech-to-text 0.2.0 (burn 0.22.1, CPU backend).

| On the maintainer's laptop (Intel Lunar Lake, 8 threads) | Load | Time per second of audio |
|---|---|---|
| Phonemes (loqui-g2p) | 0.14 s | 1–3 ms per sentence |
| Voice (Kokoro, f32) | 0.23 s | 0.27 s |
| Recognition (Moonshine tiny) | 0.12 s | 0.04 s |

- **C dependencies:** none (`cargo tree -i cc` finds nothing).
- **Memory:** peak 750 MB; the phone needs a smaller Kokoro, quantized.
- **Recognition quality:** good, but Moonshine heard "I goed to the park" as "I go to the park". A tutor needs to hear the learner's mistakes, so project 2 measures this.
- **The phone's own numbers** come from the same program built for `aarch64-linux-android` and are recorded in project 2's design.

## What exists today

- **`services/api`**, Python 3.14, FastAPI:
  - About 14,000 lines of source and 52,000 of tests.
  - 34 HTTP paths and the `/ws/session` WebSocket.
  - **Settings:** a SQLCipher database (5 tables, 5 Alembic revisions), with API keys sealed again per column using AES-256-GCM. The master key lives in the OS keyring, or in `VT_SECRET_KEY` / `VT_SECRET_KEY_FILE`.
  - **Chat:** adapters for Anthropic, OpenAI-compatible APIs and Ollama.
  - **Speech:** Speaches, OpenAI's speech API, whisper.cpp and llama.cpp's Kokoro.
  - **Learning:** the learning folder, the note-taker worker and the library.
  - **Local mode:** starts `llama-server` and `whisper-server` and manages them, probes the hardware, runs the first-run setup and downloads models.
- **`packages/contracts`:** pydantic models (`vt_contracts`) for the HTTP bodies and the WebSocket events.
  - The api's OpenAPI document (`apps/desktop/openapi.json`, OpenAPI 3.1, 99 schemas) also carries the WebSocket events as components (`ClientEvent`, `ServerEvent`).
  - The UI generates `src/generated/api.d.ts` from it with openapi-typescript.
- **The desktop app (Tauri 2, Rust)** spawns the api from a bundled CPython (`src-tauri/src/local/command.rs`). It holds the api's stdin open as a lifeline, finds a free port, polls `/healthz` and restarts the api when it crashes.
- **The Playwright end-to-end tests** start the api as a separate process (`apps/desktop/e2e/stack.ts`), so they can run against any implementation.
- **`services/pron`** is a stub (a health endpoint) that imports one model from `vt_contracts`.

## Goals

1. **Same behaviour.** Every HTTP path and the WebSocket protocol behave as the Python api does today: the same requests, responses, status codes, error bodies, events and their order, and timings that matter (sentence-streamed voice, barge-in, the note written when a conversation ends).
2. **The UI does not change.**
   - **The contract:** the Rust api serves an OpenAPI 3.1 document, with the WebSocket events as components, from which openapi-typescript generates an `api.d.ts` the UI compiles against unchanged. The target is a byte-identical `api.d.ts`; every difference that remains is listed in the pull request with its reason.
   - **The tests:** all UI unit tests and Playwright end-to-end tests pass against the Rust api.
3. **Same configuration.** The same `VT_*` variables, defaults and validation (`config.py`), and the same log lines' meaning, log directory and level.
4. **Settings storage:**
   - **The database:** SQLite (bundled, through rusqlite) with embedded migrations. API keys stay sealed with AES-256-GCM, under a key derived with HKDF-SHA256 from the master key and bound to their row, as `secret_box.py` does today: same purpose strings, same layout `version | nonce | ciphertext+tag`.
   - **The master key:** from the OS keyring, or `VT_SECRET_KEY` / `VT_SECRET_KEY_FILE`.
   - **No whole-file encryption.** SQLCipher needs OpenSSL in C. The maintainer accepted that non-secret settings (the profile, provider names, the learning folder's path) are readable on disk.
   - **Existing data.** `VT_DATABASE_URL` keeps its meaning and default. A SQLCipher database from v0.2.0 at that path (a file that does not start with SQLite's header) is not imported. It is moved aside, intact, to `<file>.sqlcipher-v0.2`, and a fresh database is created in its place. The api logs once where the old file went and that the settings must be entered again **(my call:** the desktop app and Docker keep their paths). Learning-folder notes are not affected.
5. **The desktop app:**
   - **The api:** the all-in-one app starts the Rust api binary in place of the bundled CPython. The lifeline, port, health check, restart and logs work the same.
   - **The engines:** `llama-server` and `whisper-server` stay as they are, as separate programs started by the api.
   - **The installers** no longer carry Python.
6. **Docker.** The api image is built from the Rust binary. `compose.yaml` keeps its services, profiles and variables.
7. **No C++ and no system libraries linked into the api.**
   - **Allowed C:** two small C libraries that cargo compiles itself with the target's C compiler, with no CMake: SQLite (bundled) and `ring` (rustls's cryptography).
   - **Not allowed:** aws-lc, OpenSSL, libdbus, ONNX Runtime, whisper.cpp or llama.cpp linked in.
   - **Enforced in CI:** a check fails the build when a new crate that compiles C or C++ appears outside the allowed list.
8. **Embeddable.**
   - **The crates:** the api is a library crate with one entry point that serves on a given address and returns a handle to stop it, and a thin binary around it.
   - **Ports:** platform-dependent parts (the OS keyring, the engines, the hardware probe, the folder browser) sit behind traits, so project 2 can plug in Android's versions without touching the rest.
   - **Building for Android:** the library compiles for `aarch64-linux-android` in CI (a build check only; running it there is project 2).
9. **Faster, measured.** The pull request reports, Python vs Rust, on the maintainer's laptop:
   - the time from start to the first `/healthz` answer;
   - idle memory;
   - memory during a text conversation;
   - the api's own time per turn: from the transcript to the first token request, and from the first sentence to the first audio chunk, with the same fake providers.
10. **Tests (the standing rule):**
    - **Who writes them:** the testing agent writes every test, red first, then audits. The implementer writes only implementation code.
    - **Kinds:**
      - Rust unit tests;
      - integration tests through the HTTP and WebSocket surface;
      - container tests with testcontainers-rs (WireMock for the providers, a real Ollama), as `services/api/tests/containers` does today;
      - the engines tests against the real pinned `llama-server` and `whisper-server`;
      - the Playwright end-to-end tests.
    - **Coverage:** measured with cargo-llvm-cov. The floor is 95 % of lines **(my call:** today's Python floor is 97 %; async I/O error paths in Rust are costlier to reach, and the floor can rise once measured).
11. **The Python api is removed** at the end of the pull request: `services/api` (Python), `packages/contracts` and their tests. The uv workspace keeps `services/pron`, which gets its own small health model **(my call)**.
12. **Docs** (architecture, development, configuration, roadmap, README, third-party notices) describe the Rust api. The roadmap gains the Android project.

## Non-goals

- The Android app, on-device models and the Android keystore are project 2.
- New features or behaviour changes, including fixing Python quirks that the UI depends on. A bug found on the way is reported in the pull request, not silently fixed, unless the fix is invisible to the UI.
- Porting `services/pron`.
- Langfuse, promptfoo and the paused evals design.

## Anti-goals

- **UI changes:** a UI change needed to make the Rust api work.
- **Slower turns:** a turn whose voice starts later than with the Python api.
- **New connections:** the api talking to any host the Python api did not.
- **Secrets on disk:** an API key reaching the disk, the logs or the UI unsealed.
- **C++ linked in:** a C++ dependency linked into the api "for now".

## Constraints

- **Versions:**
  - Rust 1.99.1, as `rust-toolchain.toml` pins it; edition 2024.
  - Every dependency version is at least two weeks old on the day it is pinned. Pins are exact for crates that move fast (as the Tauri crate does).
- **Licences:** no GPL. Third-party notices are updated for the installers.
- **Lints:** `unsafe_code = "forbid"` in the api crates, except where a dependency's API requires it, with a comment. Clippy pedantic is on, as in the Tauri crate.
- **Commits:** Conventional Commits, scopes from `commitlint.config.mjs`.
- **CI:** CI runs the Rust tests on Linux and Windows, the container tests on Linux, and the Android build check.
- **Secrets:** API keys never in logs, configs or commits.
- **Licence of the code:** the api is MIT, as today.

## Approaches considered

- **A. Port module by module on one branch, Python kept until the switch (chosen).**
  - **How:** the Rust api grows next to the Python one, in the same layers (domain, ports, adapters, services, http, realtime, teacher). The last milestone points the desktop app, Docker and the end-to-end tests at it and deletes the Python api.
  - **Checking it:** the end-to-end tests and the generated `api.d.ts` are the parity check.
  - **Trade-off:** a long branch and one large pull request, as the maintainer asked.
- **B. A Rust front that forwards to Python, route by route.** Rejected: two runtimes in every installer while it lasts, and nothing reaches Android until the end anyway.
- **C. Rust only for Android, Python kept for desktop and Docker.** Rejected: two backends to keep in step, against the maintainer's "rewrite everything".

## How it is built

### Crates

- **The workspace:** a root Cargo workspace (one `Cargo.lock`) with `apps/desktop/src-tauri`, and two new members:
  - **`packages/contracts` → `vt-contracts`:** the HTTP and WebSocket types (serde), and request validation that reports problems as pydantic does. That means the same `loc`, `type` and `msg` for the constraints in use, because the UI shows `msg`.
  - **`services/api` → `vt-api`:** a library plus the `vt-api` binary. It also writes the OpenAPI document (`vt-api openapi <path>`, replacing `vt-api-openapi`).
- **The layers** keep today's names and boundaries (`domain` is pure; `ports` are traits; `adapters`, `services`, `http`, `realtime`, `teacher`), so each Python module has an obvious Rust home. The prompts in `teacher/prompts.py` are copied verbatim.

### Stack

All are pure Rust except where noted. Exact versions are pinned in the plan.

| Need | Crate |
|---|---|
| HTTP, WebSocket, static UI | axum 0.8, tokio 1.54, tower-http 0.7 (CORS, static files) |
| OpenAPI 3.1 | **contract-first (my call, decided while planning milestone 1):** the committed `apps/desktop/openapi.json` becomes the source of truth. The api serves it as it is, filtering out the local-mode paths outside local mode as today; `vt-api openapi <path>` writes it. Contract tests check that every documented operation is routed and that responses validate against their schemas. This makes `api.d.ts` byte-identical by construction; generating FastAPI's exact document (titles, operation ids, docstrings) from Rust types would be fiddly work for no gain. An API change from now on edits `openapi.json` first |
| Outbound HTTP | reqwest 0.13 with `rustls-no-provider` + `ring`, and webpki-roots (the same Mozilla roots as Python's certifi) |
| Chat providers | raw HTTP with streaming (server-sent events) for today's three wire protocols: `anthropic` (the Messages API), `openai` (Chat Completions; Gemini goes through its OpenAI-compatible endpoint) and `ollama` (Chat Completions under `/v1` plus Ollama's model list). Request parameters stay those of today's adapters. There is no official Rust SDK |
| Database | rusqlite 0.43 (`bundled`) + rusqlite_migration 2.9 |
| Sealing | aes-gcm, hkdf, sha2 (RustCrypto) |
| OS keyring | keyring-core 1.1 + zbus-secret-service-keyring-store (`crypto-rust`, Linux) + windows-native-keyring-store |
| Child processes | process-wrap 10 (as the Tauri crate), for the engines |
| Model downloads | the api's own resumable downloader over reqwest range requests, with SHA-256 checks; hf-hub 1.0 restarts from zero and forces aws-lc, so it is not used |
| Logs | tracing + tracing-subscriber + tracing-appender (`VT_LOG_DIR`) |
| YAML front matter | left to the builder: a maintained pure-Rust crate that round-trips Obsidian front matter as `pyyaml` does today |

### The desktop app

- **How it starts the api:** `local/command.rs` starts `<resources>/backend/vt-api` (`vt-api.exe` on Windows) in place of `python -I -X utf8 -B -m vt_api`. The environment, stdin lifeline, port and health check are unchanged.
- **Bundling:** the installers bundle the binary, built for the target, in place of `backend/python`.

### Docker

- **The image:** a multi-stage build (Rust builder, then a small runtime image) that serves the built UI from `VT_UI_DIR` as today. Image names and tags don't change.

## Milestones

Each milestone gets its own plan, written when the previous one is done. All live on `feat/rust-api`, and the pull request opens after the last.

1. **Foundation:**
   - the workspace and contracts, and the OpenAPI and WebSocket schemas;
   - config, logs, the lifeline and `/healthz`;
   - settings storage and the master key;
   - the learner and LLM settings routes, with the chat adapters and provider errors.
2. **Conversation:**
   - `/ws/session` with the teacher (conversation and corrections) and sentence streaming;
   - the speech settings, models, voices and status routes;
   - the speech adapters (Speaches, OpenAI STT/TTS, whisper.cpp, llama.cpp's Kokoro).
3. **Learning:** the learning folder, the note-taker worker, the notebook routes, the library routes, exercise checks and progress.
4. **Local mode:** engine lifetimes, the hardware probe, first-run setup, local models, downloads and recommendations.
5. **Switch-over:**
   - the desktop app on the Rust binary, Docker, the justfile and CI;
   - the end-to-end tests on Rust and the measurements;
   - the docs;
   - removing the Python api.

## Left to the builder

- **Internal names and module boundaries** inside each layer, as long as each Python module's behaviour has one clear Rust home.
- **The YAML crate,** the SSE parser, and whether the WebSocket session runs as one task or several.
- **How the C check in CI is written:** cargo-deny bans, or a script over `cargo metadata` for crates whose build script uses `cc`.
