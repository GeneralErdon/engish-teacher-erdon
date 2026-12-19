# Architecture

## Goals and non-goals

**Goals**
- Natural voice conversation with < 1.5 s voice-to-voice latency on a mid-range GPU.
- Phoneme-level pronunciation feedback that is *measured*, not guessed.
- Runs the same on Linux, Windows and macOS; installable with one command.
- Every model is swappable (local ↔ cloud) through configuration only.

**Non-goals (for now)**
- Multi-user accounts or authentication (single user / trusted LAN).
- Mobile apps (the web UI is responsive and works on phones over HTTPS).
- Always-on wake-word listening.

## Components

| Component | Owner | Responsibility | Interface |
|---|---|---|---|
| `desktop` | this repo | **Tauri 2** shell (Rust) around the React UI: native window, installers, mic permission handling, optional native audio capture. In the all-in-one app it also starts, watches and stops the api ([ADR 16](#architecture-decisions-summary)) | Hosts `ui` |
| `ui` | this repo | React + TypeScript: mic capture (AudioWorklet), voice activity detection for call mode (Silero VAD on ONNX Runtime Web), playback, conversation, Markdown notes viewer, progress. Runs inside `desktop` **and** in a plain browser (served by `api`) | WebSocket + REST to `api` |
| `api` | this repo | Realtime session (turns, streamed replies and voice, cancellation), teacher logic, notes, progress, persistence. Written in Rust ([ADR 17](#architecture-decisions-summary)) | axum: REST + `/ws/session` |
| `pron` | this repo | Pronunciation scoring: G2P → phoneme recognition → alignment → per-phoneme verdicts | REST `POST /v1/score` |
| `stt` | third party | Speech-to-text, two engines picked in Settings → Voice: Speaches/faster-whisper (CPU) and whisper.cpp with Vulkan (GPU, `stt-gpu`). The all-in-one app runs whisper.cpp only, started by the api | OpenAI `/v1/audio/transcriptions` (whisper.cpp's server answers the same route; GGML models are loaded with its `/load`) |
| `llm` | third party | Chat model: Ollama (local or cloud), llama.cpp server, LM Studio, OpenAI, Anthropic, Gemini, or any compatible server. Chosen in the UI (`/v1/llm/*`) or with `VT_LLM_*`. The all-in-one app adds "This computer": the local chat models in a llama.cpp router the api starts | OpenAI `/v1/chat/completions` or Anthropic `/v1/messages` (streaming) |
| `tts` | third party | Text-to-speech: Kokoro on ONNX Runtime, served by the same Speaches as `stt` (Kokoro-FastAPI also works). The all-in-one app runs Kokoro as a GGUF model in the same llama.cpp router as the local chat models | OpenAI `/v1/audio/speech` (streaming PCM, 24 kHz) |

Only `api`, `pron`, `ui` and `desktop` contain our code. Everything else is replaceable infrastructure.

## Design principles

1. **Ports and adapters (hexagonal).** The api's domain (`domain`, `teacher`, `realtime`) depends on traits (ports); `pron`'s on `Protocol` interfaces. HTTP clients, databases and model servers are adapters. Swapping Ollama for a cloud API is a new adapter or just a new URL, never a domain change.
2. **Typed boundaries.** Every message crossing a process boundary is a typed value: serde types in `vt-contracts` for the api, Pydantic models for `pron`. The api's OpenAPI document (`apps/desktop/openapi.json`, served at `/openapi.json`) is committed, and the UI's TypeScript types are generated from it, so there is a single source of truth.
3. **Pure core, async shell.** Scoring, corrections parsing and progress aggregation are pure functions, easy to unit test. I/O lives at the edges.
4. **Cancellation is a feature.** Barge-in cancels LLM and TTS tasks (tokio tasks that end when their handle is aborted or dropped); every stage must be cancel-safe.
5. **Fail loudly at startup.** Configuration is validated before the api binds (`services/api/src/config.rs`, naming each bad variable); health checks verify each dependency before accepting sessions.

## Repository layout

```
voice-tutor/
├── README.md
├── compose.yaml                 # all services; hardware selected with --profile
├── engines.toml                 # the all-in-one app's llama.cpp and whisper.cpp, pinned by SHA-256
├── .env.example
├── justfile                     # single entry point for dev tasks (Linux, macOS, Windows)
├── Cargo.toml                   # Cargo workspace: the api and its crates (the Tauri app has its own)
├── Cargo.lock
├── deny.toml                    # cargo-deny: no C dependency but ring and SQLite's
├── pyproject.toml               # uv workspace root (pron) + shared ruff/mypy/pytest config
├── uv.lock
├── .python-version              # 3.14, for pron and the scripts (see docs/development.md#toolchain)
├── package.json                 # pnpm workspace root (pins pnpm via packageManager)
├── pnpm-workspace.yaml
├── pnpm-lock.yaml
├── .nvmrc                       # Node 24 LTS
├── rust-toolchain.toml          # pinned Rust + rustfmt + clippy
├── .pre-commit-config.yaml
├── .dockerignore                # build context is the repo root
├── .github/
│   ├── dependabot.yml           # weekly grouped updates per ecosystem
│   └── workflows/
│       ├── ci.yml               # lint, typecheck, tests (Rust on Linux + Windows), image builds
│       ├── apps.yml             # installers + APK: by hand, or called by release.yml
│       └── release.yml          # every merge into master: GitHub release + images to GHCR
├── docker/
│   ├── caddy/Caddyfile          # optional HTTPS for LAN access
│   └── stt-gpu/start.sh         # starts whisper.cpp (Vulkan: AMD/Intel) on the chosen GGML model
├── packages/                    # the api's own crates
│   ├── contracts/               # vt-contracts: the WS protocol, /healthz, audio constants (serde types)
│   ├── os/                      # vt-os: the OS calls that need unsafe (an engine's death signal, memory size)
│   ├── libyaml-events/          # vt-libyaml-events: libyaml's events, as PyYAML gets them (the notes' front matter)
│   └── unsafe-libyaml/          # libyaml in Rust, patched (PATCHES.md)
├── services/
│   ├── api/                     # vt-api (Rust)
│   │   ├── Cargo.toml
│   │   ├── Dockerfile           # cross-compiled release build on Debian slim; also builds the UI for browser mode
│   │   ├── migrations/          # SQL migrations, applied at startup (rusqlite_migration)
│   │   ├── src/
│   │   │   ├── main.rs          # `vt-api` (the server), `vt-api openapi [PATH]`, `vt-api generate-key`
│   │   │   ├── config.rs        # Settings: VT_* variables and .env, validated before binding
│   │   │   ├── server.rs        # start, graceful shutdown within the lifeline's budget
│   │   │   ├── container.rs     # dependency wiring: ports → adapters
│   │   │   ├── domain/          # values and rules: providers, speech, engines, the library, the notebook
│   │   │   ├── ports/           # traits: SpeechToText, ChatModel, TextToSpeech, engines, repositories
│   │   │   ├── services/        # use cases over the ports, called by http/
│   │   │   ├── adapters/
│   │   │   │   ├── http_client.rs   # reqwest + rustls: the system's certificates and proxy
│   │   │   │   ├── openai_chat.rs   # Chat Completions: OpenAI, Gemini, Ollama, llama.cpp, LM Studio...
│   │   │   │   ├── anthropic_chat.rs# Messages API: Anthropic and compatible servers
│   │   │   │   ├── openai_stt.rs / openai_tts.rs / whispercpp.rs / speaches.rs
│   │   │   │   ├── llama_router.rs  # the all-in-one app's llama.cpp router
│   │   │   │   ├── local_processes.rs # the engines' processes: start, watch, stop
│   │   │   │   ├── secret_key.rs    # master key: VT_SECRET_KEY, key file or OS keyring
│   │   │   │   ├── secret_box.rs    # HKDF subkeys + AES-256-GCM for secret columns
│   │   │   │   ├── sql/             # SQLite (rusqlite): the database, repositories, migrations
│   │   │   │   └── local_folder.rs  # the learning folder on disk: atomic writes, never outside it
│   │   │   ├── realtime/        # session.rs: turns, streamed replies, voice, corrections, barge-in; sentences.rs
│   │   │   ├── teacher/         # prompts, conversation, corrections parsing, the note-taker's prompts
│   │   │   ├── http/            # routers: health, llm, learner, speech, library, notebook, local, ws, openapi, static UI
│   │   │   └── pystr.rs …       # Python's string rules where the app can see them (the parity rulings)
│   │   └── tests/               # integration tests per area; golden/ recorded from the Python api;
│   │                            #   containers_* (testcontainers), engines_* (the pinned engines),
│   │                            #   voice_check.rs (`just voice-check`)
│   └── pron/
│       ├── Dockerfile
│       ├── pyproject.toml
│       ├── src/vt_pron/
│       │   ├── __main__.py      # `vt-pron`: uvicorn configured from Settings
│       │   ├── config.py        # Settings (prefix VT_PRON_)
│       │   ├── app.py           # FastAPI app: /v1/score, /healthz
│       │   ├── g2p.py           # text → reference phonemes (IPA)
│       │   ├── recognizer.py    # wav2vec2 CTC phoneme model (typed tensors)
│       │   ├── alignment.py     # reference ↔ recognised alignment
│       │   └── scoring.py       # verdicts + confidence per phoneme
│       └── tests/
├── apps/
│   └── desktop/                 # Vite + React + TypeScript UI, wrapped by Tauri 2
│       ├── package.json
│       ├── app-icon.svg         # source for `tauri icon`
│       ├── eslint.config.ts / vite.config.ts / tsconfig*.json
│       ├── components.json      # shadcn/ui CLI settings
│       ├── openapi.json         # the api's OpenAPI schema (`just types`; CI checks it is current)
│       ├── public/pcm-recorder.worklet.js # audio thread: mic → PCM16 16 kHz frames (resamples itself)
│       ├── src/
│       │   ├── styles.css       # Tailwind 4 + design tokens (OKLCH, light/dark)
│       │   ├── app/             # providers, router (hash history), query client, motion features
│       │   ├── routes/          # file-based routes: __root (app shell), index (Home), library (panel, notes), settings
│       │   ├── components/
│       │   │   ├── ui/          # shadcn/ui components (Radix), owned and edited here
│       │   │   └── layout/      # sidebar (desktop) and tab bar (phone), animated highlight
│       │   ├── features/
│       │   │   ├── home/        # welcome + status of the backend and the model
│       │   │   ├── status/      # api health polling
│       │   │   ├── conversation/# talk screen, live transcript, corrections
│       │   │   ├── drills/      # pronunciation practice with phoneme highlighting
│       │   │   ├── library/     # the learning folder: progress panel, file tree, search, Generate material,
│       │   │   │                #   reading mode (markdown/: sanitised Markdown, callouts, [[links]], tasks, exercises)
│       │   │   │                #   and editing mode (editor/: CodeMirror live preview, autosave, conflicts; lazy chunk)
│       │   │   ├── progress/    # charts, weak phonemes (planned)
│       │   │   └── settings/    # language model (providers, keys, test), appearance, backend, learning folder (browser)
│       │   ├── lib/
│       │   │   ├── api/         # openapi-fetch client + typed TanStack Query hooks, ApiError
│       │   │   ├── theme.ts     # system / light / dark, stored per device
│       │   │   ├── ws/          # typed WS client (uses generated types)
│       │   │   ├── audio/
│       │   │   │   ├── source.ts          # AudioSource interface, level meter, mic error messages
│       │   │   │   ├── web-audio-source.ts # getUserMedia + AudioWorklet (browser, WebView2, WebKitGTK)
│       │   │   │   ├── vad.ts             # call mode: Silero VAD (vad-web), utterances as PCM16 frames
│       │   │   │   ├── nativeSource.ts    # Tauri events from Rust capture (fallback)
│       │   │   │   └── player.ts          # 24 kHz PCM playback queue, output level, barge-in stop
│       │   │   └── platform.ts  # isTauri(), backend URL resolution
│       │   └── generated/       # api.d.ts (from openapi.json) and routeTree.gen.ts (do not edit)
│       ├── src-tauri/           # Rust: Tauri 2 app
│       │   ├── Cargo.toml
│       │   ├── tauri.conf.json
│       │   ├── tauri.local.conf.json  # the all-in-one overlay: the api and engines as resources, Linux package dependencies
│       │   ├── tauri.client.conf.json # the client overlay: "voice-tutor Client", its own identifier
│       │   ├── capabilities/    # Tauri permission manifests (least privilege: main.json grants only opener's open_url, http(s)/mailto)
│       │   └── src/
│       │       ├── main.rs
│       │       ├── lib.rs
│       │       ├── permissions.rs   # mic permission policy (on_permission_request) + WebKitGTK media stream
│       │       ├── audio.rs         # optional native capture (cpal) → PCM16 events
│       │       └── local/           # the all-in-one app's local backend (cargo feature `local-backend`): start, watch, restart and stop the api binary
│       └── tests/
├── eval/
│   ├── README.md
│   ├── run_pron_eval.py         # L2-ARCTIC mispronunciation detection
│   ├── run_latency_eval.py
│   └── results/latest.json
├── scripts/
│   ├── engines.py               # `just engines`: fetch and verify what engines.toml pins
│   ├── bundle_backend.py        # `just bundle-local`: the api's binary and its third-party notices
│   ├── measure_api.py           # `just measure`: start time, memory and turn latencies against fake providers
│   └── version.py               # the release version, the same in every package (`just bump`)
└── data/                        # runtime bind mount (gitignored): voice-tutor.db (API keys sealed), notes/. Model caches use Docker named volumes
```

## Realtime protocol (`/ws/session`)

One WebSocket per conversation. **Binary frames carry audio; text frames carry JSON events.** Every JSON event has `type` and `v` (protocol version). The events are serde types in `vt-contracts` (`ws.rs`); they are added to the OpenAPI document (which cannot describe WebSockets), so the UI gets generated TypeScript types for them too.

**Origin check.** Browsers apply no CORS to WebSockets: any page could open this socket and spend the learner's API credits. The api accepts only `VT_CORS_ORIGINS`, the page it serves itself, and clients that send no `Origin` (not browsers); others are closed with code 1008.

Implemented so far: `session.start` (with `speak`), `session.update`, `input.text`, binary audio + `input.commit` (push-to-talk), `input.interrupt`, `session.end` → `session.ready`, `transcript.final`, `assistant.text.delta`/`done`, `assistant.audio.started` + binary audio + `assistant.audio.done`, `correction`, `turn.metrics`, `error`. Drills follow.

**Call mode (hands-free).** Voice activity detection runs in the UI, not in the api: Silero VAD v5 on ONNX Runtime Web (`@ricky0123/vad-web`), loaded only when a call starts (the model, worklet and WebAssembly runtime are served from `/vad/` by the app itself, ~17 MB, no CDN). When the learner stops talking (900 ms of silence), the UI sends the utterance as PCM16 frames and `input.commit`, exactly like push-to-talk, so the protocol did not change. Barge-in happens where the audio plays: speech confirmed during the tutor's voice (400 ms over the threshold) stops the playback at once and sends `input.interrupt`. While the tutor speaks, the threshold goes up (0.5 → 0.8), so its own voice leaking from the speakers into the microphone does not count as the learner's; echo cancellation does the rest. The `vad.*` events below are therefore not used.

**The tutor's voice.** With `speak`, the session cuts the streamed reply into sentences (`realtime/sentences.rs`: terminal punctuation followed by whitespace, a few abbreviations kept whole, Markdown and emoji removed) and synthesises them one at a time, in order, while the model keeps writing. Audio frames go out as Speaches produces them, bracketed by `assistant.audio.started` and `assistant.audio.done`; the UI schedules them back to back in one `AudioContext` (`lib/audio/player.ts`). An interruption cancels the reply task, which cancels the voice task with it, and the UI drops any frames of that turn still in flight. If the voice fails, the reply goes on as text with a `tts_failed` error.

**Microphone capture.** The AudioContext runs at the device rate and the worklet averages the samples that fall in each 16 kHz output sample: Firefox and WebKit refuse to connect a microphone to a context at another rate, so asking the browser to resample is not portable. The api buffers up to the longest turn set in **Settings → Voice** (`VT_MAX_TURN_S` until one is saved, 120 s by default) and keeps a longer turn's first part, marking its transcript as cut; it rejects clips under 0.3 s, and transcribes on `input.commit`.

**Audio formats**
- Client → server: PCM16 little-endian, mono, **16 kHz**, 20 ms frames (640 bytes).
- Server → client: PCM16 little-endian, mono, **24 kHz** (Kokoro's native rate), chunked as produced.

**Client → server events**

| `type` | Payload | Meaning |
|---|---|---|
| `session.start` | `topic?`, `speak` (level and explanation language come from the learner profile, `/v1/learner`) | Begin a session; `speak` makes the tutor read its replies aloud |
| `session.update` | `speak` | Voice on or off, from the next reply |
| `input.text` | `text` | A typed message (same pipeline as a spoken one, without STT) |
| `input.commit` | — | Push-to-talk released: transcribe the binary frames received since the last turn |
| `input.interrupt` | — | User started speaking while the teacher talks |
| `drill.next` | `phonemes?` | Ask for the next drill sentence |
| `session.end` | — | Finish. Ending the conversation (this event or the socket closing) saves its note to the learning folder; the note-taker completes it afterwards |

**Server → client events**

| `type` | Payload | Meaning |
|---|---|---|
| `session.ready` | `level`, `provider`, `model` | Session started; which model answers |
| `vad.speech_started` / `vad.speech_stopped` | `t_ms` | Voice activity |
| `transcript.final` | `text`, `turn_id`, `source` (`text` \| `voice`), `stt_ms` | What the user said or typed; `stt_ms` is the transcription time |
| `assistant.text.delta` | `text`, `turn_id` | Streaming teacher text |
| `assistant.text.done` | `text`, `turn_id`, `interrupted` | The whole reply (what was sent, if interrupted) |
| `turn.metrics` | `turn_id`, `first_token_ms`, `reply_ms`, `first_audio_ms` | Reply latency (Phase 0 measurements), sent once the reply and its audio are complete. Voice to voice = `stt_ms + first_audio_ms` |
| `assistant.audio.started` / `assistant.audio.done` | `turn_id`, `sample_rate` / `turn_id`, `interrupted` | Bracket the binary TTS frames of one reply |
| `correction` | `turn_id`, `corrected`, `items: [{original, suggestion, kind, explanation}]`, `latency_ms` | Feedback on the learner's message, computed **in parallel with the reply** (a second LLM call, JSON validated); the UI diffs `corrected` against the message, Tandem-style. A new message interrupts the reply but not the previous correction |
| `drill.sentence` | `text`, `ipa`, `target_phonemes` | Sentence to read |
| `pron.result` | per-phoneme verdicts + overall score | Pronunciation feedback |
| `error` | `code`, `message`, `retryable` | Recoverable or fatal error |

### Turn lifecycle

```
user speaks ──► (call mode: VAD in the UI) ──► frames ──► input.commit (VAD end, or push-to-talk)
     ──► STT ──► transcript.final
     ──► teacher (LLM, streamed) ──► sentence splitter ──► TTS per sentence ──► audio frames
     └── in parallel (drill mode): pron.score(audio, target) ──► pron.result
barge-in: speech during playback ──► UI stops the audio + input.interrupt ──► cancel LLM + TTS tasks ──► new user turn
```

Text is sent to TTS **sentence by sentence** as the LLM streams, so audio starts before the full reply is generated.

## Pronunciation scoring (`pron`)

1. **G2P**: target sentence → reference phonemes (IPA) with a pronunciation dictionary and a G2P fallback for unknown words.
2. **Recognition**: wav2vec2 CTC phoneme model → per-frame phoneme posteriors.
3. **Alignment**: align recognised phonemes to the reference (edit-distance alignment over phonemes, refined with CTC forced alignment for timings).
4. **Scoring**: each reference phoneme gets `correct | mispronounced | missing`, plus `extra` insertions and a goodness-of-pronunciation-style confidence.

Tensor shapes are typed with `jaxtyping` and checked at runtime in tests (`beartype`), e.g. `Float[Tensor, "frames vocab"]`.

## Persistence

- **SQLite** (`data/voice-tutor.db`): today the settings saved from the UI (chat model providers with their API keys, learner profile); later sessions, turns, corrections and phoneme stats. It is a single-user app, so SQLite is the right tool: zero ops and trivially backed up. API keys are sealed per column (AES-256-GCM), with a master key kept out of the database, in the OS keyring when there is one; the file itself is not encrypted, and only its owner can read it ([configuration.md#encryption](configuration.md#encryption)).
- **rusqlite + SQL migrations.** Tables in portable SQL and migrations (`services/api/migrations/`) applied at startup. Queries run one at a time on a blocking thread: a few per minute need no async driver.
- **Version 0.2's file** was encrypted whole with SQLCipher, which needs C and OpenSSL; the Rust api cannot read it. At its first start it moves the file aside (`voice-tutor.db.sqlcipher-v0.2`) and makes a new one, so the settings saved in the UI are entered again; the learning folder is untouched ([configuration.md#encryption](configuration.md#encryption) has the way back to 0.2).
- **The learning folder** (`VT_NOTES_DIR`, `data/notes`, or a folder saved in Settings → Learning): plain Markdown with YAML front matter, Obsidian-compatible ([design](superpowers/specs/2026-12-01-learning-folder-design.md)).
  - `sessions/YYYY-MM-DD-HHMM.md`: one note per conversation, written by the code when it ends (transcript and corrections), then completed by the **Notes** task (title, summary, mistakes under stable keys, vocabulary, requests).
  - `progress.md`: goals, focus and advice, changed only through validated operations; the learner's edits win (the agent adds and closes goals, never reopens or retitles one; a focus or advice the learner wrote is theirs).
  - `exercises/<key>.md` (fill-in-the-blank sets the next pass checks) and `guides/<category>/<slug>.md`, made by the **Material** task on request, or by itself with Automatic material on.
  - `.tutor/state.json`: the agent's bookkeeping (what it created, what the learner deleted, items to check, queued requests).
  - The folder is the single source of truth for learning content and is **not encrypted** (Settings says so). Counts are computed from the notes, never stored. The note-taker runs in the api after conversations, one job at a time, never on a provider an open conversation uses; at the start of a conversation the tutor's prompt carries a short memory read from the folder. The UI's **Library** reads and edits the folder only through the api (`/v1/library`: tree, notes, folders, renames, trash, search, the progress panel's figures, Check answers), with the same path rules and locks the note-taker uses; it renders notes sanitised (`rehype-sanitize`, no raw HTML): they include model output ([design](superpowers/specs/2026-12-02-library-design.md)).

## Distribution

The same code ships in two forms. Only *who starts the processes* changes: the api reaches every model through a URL from its settings and never assumes Docker.

| Form | For | What runs where | Status |
|---|---|---|---|
| **Server** (Docker Compose) | Self-hosters, home labs, a GPU machine serving other devices | `api`, `pron` and the model servers in containers, hardware picked with `--profile`. The UI is served by the api (browser, phone over HTTPS) or used through the desktop app as a client | Phase 1 |
| **Desktop client** ("voice-tutor Client") | Anyone with a server already running, or a computer too light for the models | The installer contains only the Tauri window and the UI; it connects to the server set in Settings → Backend | Built for Linux and Windows (installers from Phase 3, renamed in Phase 4) |
| **Desktop all-in-one** ("voice-tutor") | Learners who should never see Docker or a terminal | The app starts the api (one Rust binary); the api starts llama.cpp (the local chat models and the tutor's voice) and whisper.cpp. A first-run screen recommends a local chat model or an API from the hardware and downloads the models with progress; closing the app stops everything ([ADR 16](#architecture-decisions-summary)) | Built for Linux and Windows (Phase 4); macOS later |
| **Phone app** (Android) | Learners practising away from a computer | The api runs inside the app (cargo feature `embedded-backend`, the same `vt-api` crate as a library) on a loopback port, every request carrying a token made at each launch; data in the app's private storage, the database's master key wrapped by the Android Keystore, TLS checked against the phone's certificate store. The conversation goes through an AI provider's key; "Another server" in Settings → Backend uses a voice-tutor server instead. Leaving the app ends the conversation, so its note is written ([design](superpowers/specs/2026-12-18-android-app-design.md)) | Milestone 1 (typed practice); the voice on the phone next |

Both desktop flavours install side by side: each has its own name and identifier, and the release names their files `voice-tutor-<os>…` (the all-in-one, the main download) and `voice-tutor-client-<os>…`. The all-in-one app keeps Settings → Backend: choosing another server stops its local backend, and choosing "This computer" starts it again.

**Why both.** Docker solves the hardware matrix (CPU, CUDA, ROCm, Vulkan) and the home-lab case, but asks a learner to install Docker. On Windows that also means WSL2. Desktop AI apps that "just work" bundle their engines instead: Jan (Tauri) and LM Studio ship llama.cpp and download models in-app; AnythingLLM publishes Desktop and Docker editions of one codebase. The all-in-one form also fixes the two cases Docker handles worst: **macOS** (no GPU in Docker, so Metal only works natively; not built yet) and **Windows with an AMD GPU**.

**Rules this sets for earlier phases**, so Phase 4 stays packaging work and not a rewrite:
- Prefer components that ship as native binaries or run on ONNX Runtime: llama.cpp and whisper.cpp (one Vulkan build covers AMD, NVIDIA and Intel), Kokoro ONNX, and the wav2vec2 phoneme model exported to ONNX. Torch may be used to export or evaluate models, not at runtime.
- Every model endpoint and data path comes from `Settings`; nothing in the api assumes container hostnames or `/data`.
- The desktop app talks to its backend through one configurable URL, so "client of a server" and "all-in-one" are the same UI.

**Not doing:** a button that runs `docker compose` from the app. It still requires Docker (and WSL2 on Windows), which is the barrier the all-in-one form removes.

## Architecture decisions (summary)

| # | Decision | Why | Alternative rejected |
|---|---|---|---|
| 1 | Audio is captured by the UI (webview/browser), never inside containers | Echo cancellation and noise suppression built in; Docker on Windows/macOS cannot reach the mic reliably | Native audio (PortAudio) inside containers |
| 1b | **Tauri 2 + React** desktop shell; the same UI also runs in a browser | Native window and installers on Windows/Linux with a small footprint; one UI codebase for desktop and home lab. **Linux caveat:** WebKitGTK silently denies `getUserMedia` unless the app answers the permission request, so `permissions.rs` registers Tauri's cross-platform `Builder::on_permission_request` (Tauri ≥ 2.12) to allow the **microphone only, for the app's own origins only** (bundled UI; dev server in debug builds), and enables WebKitGTK's `enable-media-stream` setting. Fallback: native capture with `cpal` behind the same `AudioSource` interface | Electron (heavier), native toolkits (two UIs) |
| 2 | Hand-written WebSocket pipeline (FastAPI until 0.2; axum since [ADR 17](#architecture-decisions-summary)) | Learning goal; full control over cancellation and latency | Pipecat / LiveKit Agents (good options; may be revisited) |
| 3 | Standard wire protocols, not vendors: OpenAI-compatible everywhere, plus the Anthropic Messages API for chat. Each protocol through one adapter on reqwest (until 0.2, the official `openai` and `anthropic` SDKs; the Rust adapters keep their errors, retries and streaming as the app saw them) | Two chat adapters cover Ollama (local and cloud), OpenAI, Gemini, llama.cpp, LM Studio, Anthropic and any compatible server; the same OpenAI-compatible approach covers Speaches and Kokoro | One SDK per vendor; hand-written HTTP clients |
| 4 | Separate `pron` service | Heavy ML deps (torch) isolated from the API; scalable and testable on its own | Scoring inside `api` |
| 5 | SQLite (API keys sealed per column; until 0.2 the whole file was also encrypted with SQLCipher, dropped by [ADR 17](#architecture-decisions-summary): it needs C and OpenSSL) + Markdown | Single user, zero ops, human-readable notes; saved API keys unreadable without the master key, which lives in the OS keyring | Postgres (planned as an option for servers), plain JSON files, SQLCipher (a C dependency, and nothing in the file but the keys needs hiding from the machine's own user) |
| 6 | Monorepo of workspaces: Cargo (the api and its crates; the Tauri app keeps its own), uv (`pron`) and pnpm (the UI) | One lockfile per ecosystem, shared tooling, fast installs | Poetry / separate repos |
| 7 | `just` as the task runner | Runs natively on Windows (PowerShell) as well as Linux/macOS; installs without admin rights (`uv tool install rust-just`) | Make (no native Windows), npm scripts (Node-only) |
| 8 | Two distributions of one codebase: Docker Compose (server) and, from Phase 4, a desktop installer that runs the backend as Tauri sidecars ([Distribution](#distribution)) | One-click install for learners; Docker keeps hardware profiles and the home-lab case; Vulkan builds cover every GPU vendor without per-vendor images; native Metal on macOS | Desktop-only bundle (loses the home-lab case), Docker-only (too hard for learners), the app driving `docker compose` (still needs Docker) |
| 9 | UI: TanStack Router (file routes, code split per page) + TanStack Query over a client generated from the api's OpenAPI schema (`openapi-fetch` + `openapi-react-query`); react-hook-form + zod; shadcn/ui (Radix) + Tailwind 4; `motion` loaded lazily (`LazyMotion`) | One source of truth for API types, from the api's committed OpenAPI document to the hooks; accessible primitives without a component library to fight; animations that cost nothing until first paint and respect reduced motion | Hand-written fetch types, Redux, MUI/Chakra, CSS-in-JS |
| 10 | Voice activity detection in the UI (Silero VAD on ONNX Runtime Web), not in the api | Barge-in where the audio plays, with no network round trip; the UI knows when the tutor is audible and makes detection stricter then; the protocol stays push-to-talk's (frames + `input.commit`), so the api needs no model and only receives speech | Silero in the api (continuous upstream audio, barge-in one round trip later, a model to download on the server) |
| 11 | The api owns speech model files; Speaches only serves them | Settings → Voice needs progress, cancel and uninstall from the UI, so the api downloads into a Hugging Face cache folder that Speaches mounts (`data/models`); Phase 4's first-run model download reuses the same manager | Speaches' own download endpoint (no progress, no cancel) |
| 12 | Speech recognition engines: Speaches and whisper.cpp (Vulkan) behind one port; the api switches between running servers and never manages containers | AMD and Intel GPUs transcribe through Vulkan without ROCm; the api only needs each server's URL and the shared model folder, so Compose, a native process (Phase 4, the same engine) and a remote server all work | The api starting and stopping containers through Docker's socket (root on the host) |
| 13 | A registry of providers and a provider and model per AI task, stored in the encrypted database; the `VT_LLM_*` provider is a built-in, read-only entry | Each task can run where it fits (a cloud model for corrections frees the GPU for the conversation) and is tried on its own; a key is entered once and reused by every task, bound to its provider and URL; environment secrets never reach the database | One active provider for everything; one provider per kind (no two servers of one kind, the same key entered twice for two models) |
| 14 | The learning folder is the single source of truth for learning content; the note-taker writes through validated JSON (notes, mistakes, progress operations, exercises, verdicts) and Markdown only for guide bodies, with every path, file name and front matter made by the code | The learner edits, creates and deletes files too, so one store avoids two copies drifting apart; validated JSON works with small local models and keeps the learner's edits and the counts under the code's control; no tool calling is needed from any provider | Progress in the database (drifts from the folder the learner edits); an agent with tools (needs tool calling in every adapter, hard to bound what it touches); everything as JSON (rigid guides) |
| 15 | The library goes through the api: `/v1/library` lists, reads, writes (each write against the version it was based on: a 409 shows the note as it is now, never merged), renames, trashes (to `.trash/`, never erased) and searches the folder, and computes the panel's figures, reading notes through a cache keyed by each file's stamp (path, mtime, size), so the panel and search re-read only what changed; the UI reads notes with `react-markdown` + `rehype-sanitize` (Obsidian's callouts, `[[links]]`, tasks and exercise blanks as remark plugins, no raw HTML) and edits them with CodeMirror 6 and a live-preview plugin, loaded lazily; the folder browser lists the api's own folders | The folder is on the machine that runs the api, which may not be the one showing the UI (browser, phone, Docker); one writer path shares the note-taker's locks and protections; the note-taker, Obsidian and the editor can all write the same file, so a save must know what it overwrites; notes hold model output, so nothing in them may run; plain Markdown stays plain (a WYSIWYG model would rewrite it) | Tauri's filesystem plugin and a native folder picker (desktop only, and the wrong machine when the api is elsewhere); last write wins (loses the note-taker's or Obsidian's changes); a WYSIWYG editor (ProseMirror/TipTap: rewrites the Markdown); rendering raw HTML |
| 16 | The all-in-one desktop app owns one process tree: **Tauri starts only the api, and the api starts the engines** ([design](superpowers/specs/2026-12-03-desktop-all-in-one-design.md)). The api is one binary (until 0.2, a bundled CPython 3.14 running it isolated, `python -I`; [ADR 17](#architecture-decisions-summary)), with its working folder in the app's data folder and no inherited `VT_*` variable. In local mode (`VT_LOCAL_ENGINES_DIR`) it starts one `llama-server` in router mode for the tutor's voice (Kokoro as GGUF) and any local chat model, and one `whisper-server` for speech recognition: Vulkan builds that fall back to the CPU, pinned with SHA-256 in `engines.toml`. **Local-mode security:** the api and the engines listen on `127.0.0.1` only, on free ports picked at launch; the api answers only the `Host` names `127.0.0.1` and `localhost`; the router's key is new for every api start and travels in its environment (`LLAMA_API_KEY`), never on its command line; the api stops when its stdin closes, a pipe the app holds; and no process outlives the app: a kill-on-close job on Windows (the api's own job for the engines nested in the app's), on Linux a process group for the api and a death signal on each engine. On exit the app waits up to 15 s for the api to write the open conversation's note, then ends the tree | The api already decides which model each task uses and downloads the models, so it knows when an engine must start, switch models or not run at all (no chat model when the learner uses an API): one source of truth, not repeated in Rust. One engine for chat and voice: Kokoro on llama.cpp reads English from the model's own dictionary, so espeak-ng (GPL-3.0) is not needed and the installer carries no GPL code; in the maintainer's listening test it sounded as good as Speaches' Kokoro and ran twice as fast. The `Host` check stops DNS rebinding (a page on another name that resolves to `127.0.0.1`). With `--api-key`, the pinned router started its model instances without the key and with CORS open to every origin; the key in the environment reaches them too, and stays out of the process list. A crash of the app closes the stdin pipe, so the api exits gracefully and its engines die with it. (Until 0.2: the bundled CPython ran the api exactly as development and CI did, with no freezing hooks) | Tauri sidecars for every process (ADR 8's first plan: a model change in Settings would restart processes Rust owns, repeating the api's knowledge in Rust); everything in one Python process through llama.cpp and whisper.cpp bindings (Vulkan builds by hand, behind upstream; a crashing model takes the api down); Kokoro on ONNX Runtime (`kokoro-onnx` does not install on Python 3.14, and needs espeak-ng); Speaches in the installer (a 3.35 GB image); PyInstaller (hand-written hooks for the encrypted database driver), Nuitka (long C builds), PyApp (a second copy in the user's folder); the router's `--api-key` |
| 17 | **The api in Rust** ([design](superpowers/specs/2026-12-10-rust-api-design.md)): axum and tokio, reqwest on rustls with ring, SQLite through rusqlite (SQLite compiled in); no C dependency but `ring` and SQLite's, which `cargo deny` and a test hold. One binary is the desktop app's backend, the Docker image's and, next, the Android app's. It keeps the Python api's behaviour wherever the app can see it (the same routes, JSON, errors, events and files, checked against recordings of the Python api), not its library quirks. **Deviations from the design:** the certificates are the system's own, read once with `rustls-native-certs` on Linux and through the platform verifier on Windows and macOS (Android keeps the Mozilla roots until the platform verifier is started from Java, project 2), not webpki-roots everywhere: a company proxy or an antivirus that inspects HTTPS installs its root in the system store; and the Tauri app keeps its own Cargo workspace (its `panic = "abort"` release profile would reach the api, whose tasks' panics are caught, and the api's CI would need Tauri's system libraries) | An APK cannot carry CPython and its wheels; Rust can be compiled into it. The all-in-one installer drops from a 276 MiB backend to 15.5 MiB, the Docker image from 459 MB to 182 MB, and against the Python api it starts in 11 ms instead of 1.2 s, idles in 14 MiB instead of 182 MiB, and adds 0.6 ms instead of 2.3 ms and 1.7 ms to a turn ([measurements](roadmap.md#the-api-in-rust-2026-12)). One language with the Tauri shell | Keep Python on the desktop and write a second backend for Android (two of everything); PyO3 or a Python on Android (CPython's Android builds and wheels for every dependency, a large APK); Go (a second runtime beside Rust's) |
