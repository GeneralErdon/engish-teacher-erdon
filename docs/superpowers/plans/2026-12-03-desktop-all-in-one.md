# All-in-one Desktop App Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** an all-in-one desktop app for Linux and Windows whose installer carries the api (with its own CPython) and the llama.cpp and whisper.cpp engines; a first-run screen that picks the chat model and downloads the models; and a client-only flavour. Docker, the client and the phone app behave as today.

**Architecture:**
- **Tauri starts only the api, in local mode** (`VT_LOCAL_ENGINES_DIR` set), on a free loopback port, behind a kill-on-close job (Windows) or a process group (Linux). The api exits when its stdin closes.
- **The api's new `EngineSupervisor`** starts and watches two engines:
  - `llama-server` in router mode: the Kokoro voice and any local chat models;
  - `whisper-server`: speech recognition.

  The existing adapters are pointed at them: `WhisperCppSpeechToText` and `OpenAITextToSpeech`. The `VT_LLM_*` provider becomes "This computer".
- **New local-only routes:** `/v1/system` (hardware and recommendation), `/v1/setup` (first-run state and its download queue) and `/v1/llm/local-models`.
- **The UI** reads the local backend's state from Tauri commands and events. It shows Starting, Failed or First run before the router, and Settings gains "This computer" and Local models.
- **One manifest, `engines.toml`,** pins the engines and CPython by SHA-256. CI builds four desktop sets (all-in-one and client, for Linux and Windows) plus the APK.

**Tech Stack:**
- **api:** Python 3.14, FastAPI, uvicorn, huggingface_hub (existing), pytest.
- **Engines:** llama.cpp (official Vulkan builds, router mode, Kokoro GGUF), whisper.cpp (`whisper-server`, Vulkan built in CI), python-build-standalone CPython 3.14.
- **Shell:** Tauri 2, Rust 2024, plus:
  - `process-wrap` (std; job object with kill-on-close, process group);
  - `tauri-plugin-single-instance`;
  - `serde` / `serde_json`.
- **UI:** React 19, TanStack Router and Query, `@tauri-apps/api` (`core.invoke`, `event.listen`, `mocks` in tests), Vitest, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-03-desktop-all-in-one-design.md`. Read it before any task: it is the authority, and this plan argues from it.

## Roles: read this first

The roles are the same as in projects 1–3:
- **The implementer** (the main session) writes only implementation code and never creates or edits a test file.
- **The testing agent** (a separate subagent) writes only tests and test-only files: fixtures, mirrors, mocks and e2e helpers. It never edits implementation code.

Each task marks its steps **[TEST]** or **[IMPL]**. The loop per task:
1. **[TEST] Red.** The testing agent writes the listed tests and shows that they fail for the expected reason.
2. **[IMPL] Green.** The implementer makes them pass.
3. **[TEST] Audit.** The testing agent reads the diff and adds deeper tests: edge cases, the spec's anti-goals, and the Review Focus lines assigned to the task.
   - A failing audit test goes back to the implementer.
   - A disagreement about intent goes to the spec and is written into the ledger as a ruling.
4. **[IMPL] Commit.**

Shared files change only through the implementer, at the testing agent's request. These are `package.json`, `pyproject.toml` (markers, testpaths), `Cargo.toml`, `justfile`, CI workflows, and accessible names in components.

**Testing agent brief.** Pass it with every dispatch:
- the spec path, this plan's path and the task number;
- "Write only test files and test-only files. Do not edit implementation code. Report what you wrote, the command you ran, and its output";
- for audits, the task's commit range.

## Global Constraints

- **Platforms:** Linux x86_64 and Windows x64 (Windows 10 or newer, WebView2). macOS is out.
- **Nothing else changes behaviour.** The Docker flavour, the client app and the Android app stay as they are. Docker's wiring in `container.py` is untouched when `VT_LOCAL_ENGINES_DIR` is unset.
- **One codebase per language.**
  - Local mode is a wiring choice made by `VT_LOCAL_ENGINES_DIR`.
  - The import-linter contracts hold: adapters are wired only in `container.py`, and the domain stays pure.
- **Rust keeps `unsafe_code = "forbid"`.** Process lifetime code uses `process-wrap`.
- **Dependency ages.** Every new dependency, engine build and the CPython build is pinned at a version **at least two weeks old** on the day it is pinned.
  - The llama.cpp build must also be later than 2026-11-17, when Kokoro support landed (#32413).
  - Archives are verified by SHA-256 from `engines.toml`.
- **No GPL component ships.** No espeak-ng and no phonemizer. The bundle script fails if a bundled Python package's licence is GPL.
- **Local mode security:**
  - every process listens on `127.0.0.1` on a random free port;
  - the api allows only the `Host` names `127.0.0.1` and `localhost` (Starlette `TrustedHostMiddleware`);
  - `llama-server` gets a new random `--api-key` per api start.

  No login.
- **Lifecycle numbers:**
  - on exit the api gets **15 s** to shut down gracefully after its stdin closes;
  - the app restarts the api at most **3 times in 2 minutes**;
  - engines restart with backoff **1, 2, 4, 8, 16, 30 s**, and are given up after **5 failures in 10 minutes**.
- **Default models.** The spec lets the builder swap any of these for newer files at least two weeks old, which then becomes a ruling.
  - **Recognition:** `ggerganov/whisper.cpp/ggml-small.en-q8_0.bin` (252 MiB) by default; `ggerganov/whisper.cpp/ggml-base.en-q8_0.bin` (78 MiB) offered.
  - **Voice:** the repository `ggml-org/Kokoro-82M-GGUF` (`Kokoro-82M-F32.gguf`, 59 MiB, and `mmproj-Kokoro-82M-F16.gguf`, 199 MiB), voice `af_heart`.
  - **Chat tiers:**
    - `chat-small`: `ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf` (769 MiB);
    - `chat-medium`: `ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf` (2374 MiB);
    - `chat-large`: `ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf` (6962 MiB).
- **The recommendation rule** (spec, verbatim in effect):
  - **A discrete GPU:** the largest tier whose file plus **1.5 GB** (1536 MiB) fits in that GPU's free memory.
  - **An integrated GPU:** the same test, capped at `medium`.
  - **No fit:** recommend "api"; the local option offers `small`.
  - **Several GPUs:** the best.
- **Where things live.** Data is in Tauri's `app_data_dir`: `models/` (Hugging Face cache layout), `voice-tutor.db`, `secret.key` (fallback when there is no keyring) and `logs/`. Notes default to `<Documents>/voice-tutor`.
- **Coverage stays at or above 97 %** in Python, TypeScript and Rust. UI tests find elements by role, label and text.
- **UI tests never statically import files under `src-tauri/`.** They read them with `fs` at run time. The Docker UI build type-checks tests, and `.dockerignore` keeps `src-tauri` out, apart from `capabilities/`.
- **The installer budget** is about 400 MB without models. More than that: stop and re-scope (roadmap).
- **UI copy** is English and follows `apps/desktop/DESIGN.md`.

## Review Focus

These are the failure modes the spec implies but no task's base tests exercise, most likely first. Each has its test in the named task's audit step.

1. **A user folder with spaces and accents** (`C:\Users\José Pérez\AppData\…`). Every engine argument, preset path and model path works, because argv is never joined into a shell string and the preset escapes values. Tasks 3 and 9.
2. **An engine binary that cannot start**: a missing `libgomp`, an antivirus quarantine, or a lost exec bit. The engine ends `failed` with a message that names the binary and the log file, after the backoff, never in a tight loop. The UI shows the message. Tasks 5 and 14.
3. **A local chat model too big for the GPU at load time**: the router's child dies, or load returns an error.
   - The conversation still starts, and the reply shows the provider error with a hint to pick a smaller model.
   - The router itself stays "running".
   - The warm-up failure is logged, not raised.

   Task 7.
4. **The disk filling up during a download**, after the up-front space check passed. The download ends `failed` with a "not enough disk space" message, and its partial file is kept. "Try again" resumes it once space is freed. Tasks 6 and 13.
5. **Launching the app a second time** while it runs. The running window comes to the front, and no second api starts on the same database and models folder. Task 10, plus the manual checklist.

---

### Task 1: The engines manifest, `just engines`, and the engine contract check

**Files:**
- [IMPL] Create:
  - `engines.toml`, at the repo root;
  - `scripts/engines.py`, stdlib only.
- [IMPL] Modify:
  - `justfile` (`engines` recipe);
  - `.gitignore` (`/.engines/`);
  - `pyproject.toml`: testpaths gain `scripts/tests`; a new marker `engines`; addopts gain `and not engines`.
- [TEST] Create:
  - `scripts/tests/test_engines.py`;
  - `services/api/tests/engines/conftest.py`;
  - `services/api/tests/engines/test_engine_contract.py`.

**Interfaces:**
- Produces:
  ```toml
  # engines.toml (values are the pinned ones; the version comments say why)
  [llama]                       # a bNNNNN build: ≥ 2 weeks old and later than 2026-11-17
  version = "bNNNNN"
  [llama.linux-x86_64]
  url = "https://github.com/ggml-org/llama.cpp/releases/download/bNNNNN/llama-bNNNNN-bin-ubuntu-vulkan-x64.tar.gz"
  sha256 = "…"
  [llama.windows-x86_64]
  url = ".../llama-bNNNNN-bin-win-vulkan-x64.zip"
  sha256 = "…"
  [whisper]                     # the tag CI builds with Vulkan (Task 16); dev uses the official CPU archive
  version = "…"
  source = { url = ".../whisper.cpp/archive/refs/tags/<tag>.tar.gz", sha256 = "…" }
  [whisper.linux-x86_64]
  url = ".../whisper-bin-ubuntu-x64.tar.gz"
  sha256 = "…"
  [whisper.windows-x86_64]
  url = ".../whisper-bin-x64.zip"
  sha256 = "…"
  [python]                      # python-build-standalone release, CPython 3.14.x install_only, stripped
  version = "3.14.x"
  [python.linux-x86_64]
  url = "…"
  sha256 = "…"
  [python.windows-x86_64]
  url = "…"
  sha256 = "…"
  ```
  ```python
  # scripts/engines.py
  type Platform = Literal["linux-x86_64", "windows-x86_64"]
  def current_platform() -> Platform                      # raises SystemExit on any other OS/arch
  def load_manifest(path: Path) -> dict[str, Any]         # tomllib
  class ChecksumMismatch(Exception): ...                  # message names the file, the expected and the actual digest
  def verify(file: Path, sha256: str) -> None
  def fetch(manifest: dict[str, Any], dest: Path, platform: Platform, only: Collection[str] = ("llama", "whisper")) -> None
  def main(argv: list[str]) -> int                        # `fetch --dest DIR [--platform P] [--only llama,whisper,python]`
  ```
- **Layout after `fetch`:**
  - `dest/llama/llama-server[.exe]`, with its libraries beside it;
  - `dest/whisper/whisper-server[.exe]`;
  - `dest/python/` (CPython, only with `--only python`).

  Each engine sits in its own folder, so the two `ggml` copies never mix.
  - Extraction refuses paths leading out (`tarfile` `filter="data"`, and a zip member check).
  - Downloads are cached in `dest/.cache/` by SHA-256 and never re-fetched.
- **`just engines`** runs `uv run --no-project scripts/engines.py fetch --dest .engines`.

- [ ] **Step 1 [IMPL]: pin the versions.** Read the release pages. Pick the newest llama.cpp `bNNNNN` that is at least two weeks old and later than 2026-11-17. Pick the whisper.cpp tag whose `bNNNN` CPU archives exist, and a python-build-standalone release with CPython 3.14.x. Write the SHA-256 of each archive. Ledger: `Task 1: Ruling: pinned llama <b>, whisper <tag>, CPython <v> (<release>)`.

- [ ] **Step 2 [TEST]: write the failing tests.**
  - `scripts/tests/test_engines.py`, all offline, with archives built in `tmp_path` and served through `file://` URLs or a local `http.server`:
    - `test_verify_rejects_a_wrong_digest` (the message names the file and both digests);
    - `test_fetch_lays_out_each_engine_in_its_own_folder` (`llama/llama-server`, `whisper/whisper-server`; on `windows-x86_64` the `.exe` names);
    - `test_fetch_uses_the_cache` (a second fetch makes no request);
    - `test_extraction_refuses_paths_leading_out` (a `../evil` tar member and a zip member);
    - `test_unknown_platform_exits`.
  - `services/api/tests/engines/conftest.py`, marker `engines`:
    - skips with a clear reason when `VT_TEST_ENGINES_DIR` (default `.engines`) lacks the binaries;
    - downloads small models once into `VT_TEST_MODELS_DIR` (default `~/.cache/voice-tutor-test-models`) with `huggingface_hub`: `ggml-tiny.en-q8_0.bin`, the Kokoro repository, and a chat GGUF of at most 150 MB of the testing agent's choice;
    - starts engines on free ports with fixtures that always kill them.
  - `services/api/tests/engines/test_engine_contract.py`:
    - `test_router_serves_kokoro_speech`: `llama-server --models-preset <ini>` with Kokoro under the alias `kokoro`. `POST /v1/audio/speech` with `{"model": "kokoro", "voice": "af_heart", "input": "Hello there.", "response_format": "pcm", "stream_format": "audio"}` returns 200, PCM16 bytes at 24 kHz (from `Content-Type`), in at least two chunks.
    - `test_router_lists_kokoro_voices`: `GET /props?model=kokoro` lists `af_heart` and `bm_george`.
    - `test_router_serves_a_chat_model_beside_kokoro`: `/v1/chat/completions` with the tiny chat alias answers.
    - `test_router_requires_its_api_key`: no key gives 401.
    - `test_whisper_server_transcribes_kokoro`: Kokoro's PCM, wrapped as WAV, sent to `whisper-server … --request-path /v1 --inference-path /audio/transcriptions` contains "hello".

- [ ] **Step 3 [TEST]: run and confirm they fail.**
  Run: `uv run pytest scripts/tests -q --no-cov`
  Expected: FAIL with `ModuleNotFoundError: engines` (the script is missing).

- [ ] **Step 4 [IMPL]: write `scripts/engines.py`, `engines.toml`, the recipe, the ignore and the markers.**

- [ ] **Step 5 [IMPL]: run.**
  Run: `uv run pytest scripts/tests -q --no-cov && just engines && uv run pytest -m engines services/api/tests/engines -q --no-cov`
  Expected: script tests PASS; the engine contract tests PASS.
  **If a contract test fails** on the pinned build, rule now, before Task 3, and write it to the ledger:
  - router speech fails → `Task 1: Ruling: voice fallback — a dedicated llama-server for Kokoro (EngineName "voice"); the router serves chat only`;
  - streaming fails → `Task 1: Ruling: speech not streamed — one request per sentence (no stream_format)`.

  Also check `whisper-server --help` for an API-key option. If it has one, `whisper_argv` (Task 3) gains `--api-key` with the router's per-launch key. Ledger either way.

  Later tasks read these rulings. Their interfaces already carry both shapes.

- [ ] **Step 6 [TEST]: audit.** Then commit: `build: pin llama.cpp, whisper.cpp and CPython in engines.toml; just engines`.

---

### Task 2: The api's local mode: settings, stdin lifeline, logs and the Host check

**Files:**
- [IMPL] Modify:
  - `services/api/src/vt_api/config.py`;
  - `services/api/src/vt_api/__main__.py`;
  - `services/api/src/vt_api/main.py`.
- [IMPL] Create:
  - `services/api/src/vt_api/lifeline.py`;
  - `services/api/src/vt_api/logs.py`.
- [TEST] Modify `test_config.py` and `test_entrypoint.py`. Create `test_lifeline.py` and `test_local_host.py`.

**Interfaces:**
- Produces:
  ```python
  # config.py (added fields)
  local_engines_dir: DirectoryPath | None = None   # VT_LOCAL_ENGINES_DIR: set → local mode
  log_dir: Path | None = None                      # VT_LOG_DIR: api.log and one file per engine
  @property
  def local(self) -> bool                          # local_engines_dir is not None

  # lifeline.py
  def watch_stdin(on_end: Callable[[], None], stream: BinaryIO | None = None) -> threading.Thread
      # daemon thread; reads `stream` (default sys.stdin.buffer) until EOF or an error, then calls on_end once

  # logs.py
  def log_config(log_dir: Path | None, level: LogLevel) -> dict[str, Any] | None
      # None → uvicorn's default; else uvicorn's dict config plus a RotatingFileHandler on
      # log_dir/api.log (5 MB × 3) for the root, uvicorn and uvicorn.access loggers

  # __main__.py
  def main() -> None
      # uvicorn.Server(uvicorn.Config("vt_api.main:create_app", factory=True, host, port, log_level,
      #   log_config=log_config(...), server_header=False, timeout_graceful_shutdown=10));
      # in local mode, watch_stdin(lambda: setattr(server, "should_exit", True)) before server.run()

  # main.py
  # in local mode, create_app adds TrustedHostMiddleware(allowed_hosts=["127.0.0.1", "localhost"])
  # before CORS. Docker mode adds nothing.
  ```

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_local_mode_settings`:
    - `VT_LOCAL_ENGINES_DIR=<tmp dir>` gives `settings.local is True`;
    - unset gives `False`;
    - a missing directory fails validation;
    - `VT_LOG_DIR` is parsed.
  - `test_watch_stdin_calls_back_once_on_eof`: on an `os.pipe()` whose write end closes, `on_end` is called exactly once within 2 s.
  - `test_watch_stdin_calls_back_on_a_read_error`.
  - `test_main_wires_the_lifeline_only_in_local_mode`: with `uvicorn.Server` monkeypatched, closing stdin sets `should_exit`; in Docker mode no thread is started.
  - `test_local_mode_refuses_other_hosts`: a TestClient on `create_app(local settings, fake container)`:
    - `GET /healthz` with `Host: 127.0.0.1:1234` and `localhost:1234` gives 200;
    - with `Host: evil.example` it gives 400;
    - a WebSocket with a bad Host is refused.
  - `test_docker_mode_accepts_any_host`: in Docker mode, `Host: voice-tutor.lan` gives 200 (today's behaviour).
  - `test_log_config_writes_api_log` (a log line reaches `log_dir/api.log`) and `test_log_config_none_without_dir`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit -q -k "config or entrypoint or lifeline or local_host" --no-cov`
  Expected: FAIL with `ModuleNotFoundError: vt_api.lifeline` and `ValidationError` for the unknown field.

- [ ] **Step 3 [IMPL]: add the fields, `lifeline.py`, `logs.py`, the `__main__` server loop and the middleware.**

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): local mode settings, a stdin lifeline, file logs and a Host check`.

---

### Task 3: Engine rules in the domain, and the process ports

**Files:**
- [IMPL] Create:
  - `services/api/src/vt_api/domain/engines.py`;
  - `services/api/src/vt_api/ports/engines.py`.
- [TEST] Create `services/api/tests/unit/test_domain_engines.py`.

**Interfaces:**
- Produces:
  ```python
  # domain/engines.py (pure)
  type EngineName = Literal["recognition", "router", "voice"]   # "voice" only under the Task 1 fallback ruling
  type EngineState = Literal["stopped", "starting", "running", "failed"]
  BACKOFF_S: tuple[float, ...] = (1, 2, 4, 8, 16, 30)
  GIVE_UP_FAILURES = 5
  GIVE_UP_WINDOW_S = 600.0
  START_TIMEOUT_S = 120.0      # health must answer within this after a start (a model loads)

  def backoff_s(failures: int) -> float          # 1 → 1, 2 → 2, … ≥ 6 → 30
  class FailureWindow:
      def record(self, now: float) -> None
      def given_up(self, now: float) -> bool      # ≥ 5 failures within the last 600 s
      def reset(self) -> None

  def executable(engines_dir: Path, engine: Literal["llama", "whisper"], *, windows: bool) -> Path
      # engines_dir/llama/llama-server(.exe), engines_dir/whisper/whisper-server(.exe)

  @dataclass(frozen=True, slots=True)
  class RouterModel:
      alias: str
      model: Path
      mmproj: Path | None = None
      ctx_size: int | None = None

  def router_preset(models: Sequence[RouterModel]) -> str
      # llama-server --models-preset INI: one section per alias, keys `model`, `mmproj`, `ctx-size`;
      # values quoted so spaces, accents, backslashes and `;`/`#` survive (format confirmed in Task 1)
  def llama_argv(binary: Path, *, port: int, preset: Path, api_key: str, models_max: int = 2) -> list[str]
      # [binary, "--host", "127.0.0.1", "--port", str(port), "--models-preset", str(preset),
      #  "--models-max", str(models_max), "--api-key", api_key]
  def voice_argv(binary: Path, *, port: int, model: RouterModel, api_key: str) -> list[str]
      # the fallback: one llama-server for Kokoro (-m, --mmproj, --alias kokoro)
  def whisper_argv(binary: Path, *, port: int, model: Path) -> list[str]
      # [binary, "--host", "127.0.0.1", "--port", str(port), "--request-path", "/v1",
      #  "--inference-path", "/audio/transcriptions", "-m", str(model)]

  @dataclass(frozen=True, slots=True)
  class GpuDevice:
      name: str
      total_mb: int
      free_mb: int
  def parse_devices(text: str) -> list[GpuDevice]
      # lines "  Vulkan0: <name> (<total> MiB, <free> MiB free)"; "(none)", other backends' lines
      # and malformed lines are skipped
  def is_integrated(device: GpuDevice, ram_total_mb: int) -> bool
      # total_mb * 2 >= ram_total_mb: a GPU that reports half the system's memory or more shares it

  # ports/engines.py
  class EngineProcess(Protocol):
      @property
      def pid(self) -> int: ...
      async def wait(self) -> int: ...
      def terminate(self) -> None: ...
      def kill(self) -> None: ...
  class ProcessLauncher(Protocol):
      async def start(self, argv: Sequence[str], *, log_file: Path) -> EngineProcess: ...
          # raises OSError when the binary cannot start
  class HealthProbe(Protocol):
      async def healthy(self, url: str, api_key: str | None = None) -> bool: ...   # never raises
  ```

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_backoff_sequence`: `[backoff_s(n) for n in range(1, 8)] == [1, 2, 4, 8, 16, 30, 30]`.
  - `test_failure_window_gives_up_after_five_in_ten_minutes`:
    - five records at t = 0, 60, 120, 180, 240 give `given_up(240) is True`;
    - five spread over 601 s give `False`;
    - `reset()` clears.
  - `test_executable_names`: on Linux `…/llama/llama-server`; on Windows `…\whisper\whisper-server.exe`.
  - `test_router_preset_sections`: two models, Kokoro with an `mmproj`. Parsed back with `configparser`, each value equals the path. The paths contain spaces, accents (`José Pérez`), a `;` and Windows backslashes (Review Focus 1).
  - `test_llama_argv` and `test_whisper_argv`: the exact lists above, with a path containing spaces kept as one element.
  - `test_parse_devices`:
    - the Lunar Lake line `Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 10122 MiB free)` gives one device;
    - `(none)` gives `[]`;
    - two GPUs give two devices;
    - a garbage line is skipped.
  - `test_is_integrated`: 23699 MiB on 32768 MiB RAM gives `True`; 8192 on 32768 gives `False`; 12288 on 16384 gives `True`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_domain_engines.py -q --no-cov`
  Expected: FAIL with `ModuleNotFoundError: vt_api.domain.engines`.

- [ ] **Step 3 [IMPL]: write `domain/engines.py` and `ports/engines.py`.** The preset follows what Task 1 confirmed: llama.cpp's `--models-preset` INI and its quoting.

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit** (Review Focus 1 on paths). Then commit: `feat(api): engine rules: backoff, argv, router preset, GPU devices`.

---

### Task 4: Launching engines that never outlive the api

**Files:**
- [IMPL] Create `services/api/src/vt_api/adapters/local_processes.py`.
- [TEST] Create:
  - `services/api/tests/unit/test_local_processes.py`;
  - `services/api/tests/unit/lifetime_child.py`, a helper script the tests launch.

**Interfaces:**
- Consumes: `ProcessLauncher`, `EngineProcess` and `HealthProbe` (Task 3).
- Produces:
  ```python
  # adapters/local_processes.py
  def free_port() -> int                               # bind 127.0.0.1:0, read, close
  class SubprocessLauncher:                            # implements ProcessLauncher
      def __init__(self) -> None                       # Windows: creates one job object with
                                                       # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE (ctypes, kernel32)
      async def start(self, argv: Sequence[str], *, log_file: Path) -> EngineProcess
          # asyncio.create_subprocess_exec, stdin DEVNULL, stdout+stderr appended to log_file;
          # Linux: preexec_fn sets prctl(PR_SET_PDEATHSIG, SIGKILL) (ctypes libc);
          # Windows: creationflags CREATE_NO_WINDOW, then AssignProcessToJobObject
      def close(self) -> None                          # Windows: closes the job handle (kills members)
  class HttpHealthProbe:                               # implements HealthProbe
      def __init__(self, http: httpx2.AsyncClient) -> None
      async def healthy(self, url: str, api_key: str | None = None) -> bool   # GET url, 2 s timeout, 200 → True
  ```

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_free_port_is_bindable`.
  - `test_start_writes_output_to_the_log_file`: a `python -c "print('hi')"` child, and its log file contains `hi`.
  - `test_start_raises_oserror_for_a_missing_binary`.
  - `test_terminate_and_kill_end_the_child`.
  - `test_children_die_with_their_parent`:
    1. `lifetime_child.py` runs a `SubprocessLauncher` that starts `python -c "import time; time.sleep(60)"`, prints the grandchild's pid, then calls `os._exit(0)`.
    2. Within 3 s the grandchild's pid no longer runs.

    It runs on Linux in the normal suite, and on Windows in Task 9's job.
  - `test_health_probe`: a local `http.server` answering 200 gives `True`; 503 gives `False`; a closed port gives `False`; the key is sent as `Authorization: Bearer <key>`.
  - Skip markers keep the Windows-only and Linux-only parts honest:
    - `pytest.mark.skipif(sys.platform != "win32")` for the job-object test;
    - `pytest.mark.skipif(sys.platform == "win32")` for `PR_SET_PDEATHSIG`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_local_processes.py -q --no-cov`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write `local_processes.py`.** The ctypes code stays in one private function per OS, each under its `sys.platform` branch. Coverage excludes the other OS's branch with `# pragma: no cover`, and the Windows job in Task 9 covers it there.

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): launch engines bound to the api's life`.

---

### Task 5: The engine supervisor

**Files:**
- [IMPL] Create `services/api/src/vt_api/services/engines.py`.
- [IMPL] Modify `packages/contracts/src/vt_contracts/local.py` (create): `EngineStatus`.
- [TEST] Create `services/api/tests/unit/test_engine_supervisor.py`, with fakes for the launcher, the probe and the clock.

**Interfaces:**
- Consumes: Task 3 (rules, ports) and Task 4 (`free_port`) through the constructor.
- Produces:
  ```python
  # vt_contracts/local.py
  class EngineStatus(BaseModel):          # frozen, extra="forbid"
      engine: Literal["recognition", "router", "voice"]
      state: Literal["stopped", "starting", "running", "failed"]
      message: str | None = None          # failed: what happened, the binary and the log file

  # services/engines.py
  @dataclass(frozen=True, slots=True)
  class EngineModels:
      router: tuple[RouterModel, ...]     # Kokoro first, then installed local chat models
      recognition: Path | None            # the selected whisper.cpp file, if installed
      voice: RouterModel | None = None    # only under the fallback ruling

  class EngineUnavailable(ProviderError):  # like EngineUnreachable; message says which engine and why
      def __init__(self, engine: EngineName, message: str) -> None

  class EngineSupervisor:
      def __init__(self, *, engines_dir: Path, run_dir: Path, log_dir: Path,
                   models: Callable[[], Awaitable[EngineModels]],
                   launcher: ProcessLauncher, probe: HealthProbe,
                   port: Callable[[], int], new_key: Callable[[], str] = lambda: secrets.token_urlsafe(32),
                   clock: Callable[[], float] = time.monotonic,
                   sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
                   windows: bool = sys.platform == "win32") -> None
          # ports and the router key are chosen once, here, and kept for the api's life
      def base_url(self, engine: EngineName) -> str       # "http://127.0.0.1:<port>" (fixed)
      @property
      def router_key(self) -> str
      async def start(self) -> None                       # router always; recognition when a model is installed
      async def models_changed(self) -> None              # rewrite run_dir/models.ini, restart the router if
                                                          # its models changed; start or restart recognition
      async def ensure(self, engine: EngineName) -> None  # running → return; stopped/failed → start now
                                                          # (a given-up engine gets one more try); raises
                                                          # EngineUnavailable when it cannot be running
      def status(self) -> list[EngineStatus]
      async def aclose(self) -> None                      # terminate all, wait up to 5 s, kill the rest
  ```
- **Behaviour:**
  - A start waits for health (router `GET /health`, whisper `GET /v1/health`) up to `START_TIMEOUT_S`.
  - An unexpected exit records a failure and restarts after `backoff_s(failures)`, until `FailureWindow.given_up`, which sets `failed`.
  - `OSError` at start counts as a failure. Its message is `"<engine> could not start (<binary>): <error>. See <log file>."`.
  - Engine logs go to `log_dir/<engine>.log`.

- [ ] **Step 1 [TEST]: write the failing tests**, with a fake clock, a fake sleep that advances it, and a launcher whose processes exit on command.
  - `test_start_runs_the_router_and_recognition_when_installed`:
    - argv match `llama_argv` and `whisper_argv`;
    - the state goes `starting` then `running` once the probe answers.
  - `test_no_recognition_model_means_no_whisper` (state `stopped`).
  - `test_a_crash_restarts_with_backoff`: three crashes are followed by sleeps of 1, 2 and 4 s, and the engine runs again.
  - `test_five_failures_in_ten_minutes_give_up`: the state is `failed` with a message, and no sixth start happens until `ensure`.
  - `test_binary_that_cannot_start_fails_with_its_path_and_log` (Review Focus 2): the launcher raises `OSError(8, "Exec format error")`. The message contains the binary path and `recognition.log`, and the starts follow the backoff, not a tight loop.
  - `test_health_timeout_counts_as_a_failure`.
  - `test_models_changed_rewrites_the_preset_and_restarts_the_router_only_when_it_changed`.
  - `test_models_changed_starts_recognition_after_a_download`.
  - `test_ensure_retries_a_given_up_engine_once` and `test_ensure_raises_engine_unavailable`.
  - `test_ports_and_key_are_fixed_for_the_api_life`: a restart reuses the port and the key.
  - `test_aclose_terminates_then_kills`: a process that ignores terminate is killed after 5 s.
  - `test_voice_engine_under_the_fallback`: with `EngineModels.voice` set, a third process runs `voice_argv`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_engine_supervisor.py -q --no-cov`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write the contract and `services/engines.py`.** One watcher task per process waits on `process.wait()`, and an `asyncio.Lock` per engine serialises starts and stops.

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit** (Review Focus 2). Then commit: `feat(api): an engine supervisor with backoff and give-up`.

---

### Task 6: Local catalogs, whole-repository models, and downloads that resume

**Files:**
- [IMPL] Modify:
  - `services/api/src/vt_api/adapters/model_files.py`;
  - `services/api/src/vt_api/ports/speech.py`, the `ModelFiles` protocol;
  - `services/api/src/vt_api/domain/speech.py`.
- [IMPL] Create `services/api/src/vt_api/domain/local_models.py`.
- [TEST] Modify `test_model_files.py` and `test_domain_speech.py` (or create it). Create `test_domain_local_models.py`.

**Interfaces:**
- Produces:
  ```python
  # ports/speech.py: ModelFiles (added / changed)
  async def present(self, model_ids: Collection[str]) -> set[str]
      # now also whole-repository ids (`org/name`): complete when a snapshot holds every file of the
      # download, no `.incomplete` blob is left and no download of ours is writing it
  async def snapshot_dir(self, model_id: str) -> str | None   # whole repository: the snapshot folder, POSIX, relative
  # HfModelFiles(..., resume: bool = False): with resume, a download that fails or whose api was killed
  # keeps its partial blobs and the next download of that model continues them; only cancel() and
  # delete() remove them; cleanup() spares them. Without resume: today's behaviour, unchanged.
  # A failure for lack of space raises SpeechSettingsError(507, "Not enough disk space …") with resume
  # keeping the partial file.

  # domain/speech.py (added)
  LOCAL_VOICE = CatalogEntry("kokoro", "voice", "ggml-org/Kokoro-82M-GGUF", "Kokoro",
                             "The tutor's voice, on this computer", 258, True)
  KOKORO_MODEL_FILE = "Kokoro-82M-F32.gguf"
  KOKORO_MMPROJ_FILE = "mmproj-Kokoro-82M-F16.gguf"
  KOKORO_ALIAS = "kokoro"
  LOCAL_BASE_Q8 = _ggml("whispercpp-base-en-q8", "ggml-base.en-q8_0.bin", "Whisper base (English, q8)",
                        "Lightest, for slow computers", 78)   # local only: Docker's list stays as it is
  def catalog(kind, default_model_id, engine="openai", *, local: bool = False) -> list[CatalogEntry]
      # local: recognition → today's whisper.cpp entries plus LOCAL_BASE_Q8 (default
      # "whispercpp-small-en-q8", ggml-small.en-q8_0.bin); voice → [LOCAL_VOICE]

  # vt_contracts/local.py (added here; Task 8 adds the rest)
  type LocalTier = Literal["small", "medium", "large"]

  # domain/local_models.py (imports LocalTier from vt_contracts.local)
  @dataclass(frozen=True, slots=True)
  class LocalChatEntry:
      key: str           # "chat-small" | "chat-medium" | "chat-large"
      tier: LocalTier
      model_id: str      # org/name/file.gguf (single file)
      alias: str         # the router's model name and the provider's model id, e.g. "gemma-3-4b-it"
      label: str
      approx_mb: int
  LOCAL_CHAT: tuple[LocalChatEntry, ...]   # the three tiers of Global Constraints
  MARGIN_MB = 1536
  def local_chat_entry(key: str) -> LocalChatEntry | None
  def chat_single_file_repos() -> frozenset[str]
  ```

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_present_accepts_whole_repositories`:
    - a fake Kokoro snapshot with both files gives present;
    - with a `.incomplete` blob it is absent;
    - while marked downloading it is absent.
  - `test_snapshot_dir`.
  - `test_resume_keeps_partial_blobs_after_a_failure`: with `resume=True`, a worker that fails mid-way leaves the partial blob. The next `download()` worker is started without the folder being emptied, and its progress starts at the partial size.
  - `test_cancel_removes_partials_even_with_resume`.
  - `test_cleanup_spares_resumable_partials`, against `resume=False`, which still removes them as today.
  - `test_disk_full_during_download_keeps_the_partial_with_resume` (Review Focus 4): a worker that exits with ENOSPC gives a 507 message "Not enough disk space", and the partial is kept.
  - `test_local_catalog`:
    - local recognition lists today's whisper.cpp entries plus `whispercpp-base-en-q8` (`ggml-base.en-q8_0.bin`), with `whispercpp-small-en-q8` as the default;
    - local voice lists `ggml-org/Kokoro-82M-GGUF`;
    - Docker catalogs are unchanged: no `whispercpp-base-en-q8` there.
  - `test_local_chat_tiers`: three tiers, the sizes 769 / 2374 / 6962, unique aliases, and every `model_id` a single file.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit -q -k "model_files or domain_speech or local_models" --no-cov`
  Expected: FAIL (unknown keyword `resume`, missing names).

- [ ] **Step 3 [IMPL]: extend `HfModelFiles`, the port, `catalog()`, and add `domain/local_models.py`.** The worker (`adapters/model_download.py`) already downloads whole repositories with `snapshot_download`. Resuming relies on huggingface_hub continuing `.incomplete` blobs.

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit** (Review Focus 4). Then commit: `feat(api): local catalogs, whole-repository models and resumable downloads`.

---

### Task 7: Local wiring: recognition, voice and "This computer"

**Files:**
- [IMPL] Create `services/api/src/vt_api/adapters/llama_router.py`.
- [IMPL] Modify:
  - `adapters/openai_tts.py`;
  - `adapters/chat_factory.py` (a filtering wrapper);
  - `domain/llm.py` (`environment_config(name=…)`);
  - `services/llm.py` (`warm_up`);
  - `services/speech.py` (`mode`);
  - `packages/contracts/src/vt_contracts/speech.py` (`SpeechModels.mode`);
  - `container.py`.
- [TEST] Create `test_llama_router.py` and `test_local_wiring.py`. Modify `test_speech_service.py`, `test_llm_service.py`, `test_domain_llm.py` and `test_chat_adapters.py`.

**Interfaces:**
- Consumes: `EngineSupervisor`, `EngineModels` (Task 5); catalogs (Task 6); `HfModelFiles(resume=True)`.
- Produces:
  ```python
  # adapters/llama_router.py
  class LlamaRouter:   # SpeechModelServer for the local voice, plus router calls
      def __init__(self, http: httpx2.AsyncClient, base_url: str, api_key: str) -> None
      async def voices(self, model_id: str) -> list[Voice]   # GET /props?model=kokoro → English voices only
          # (a* american, b* british; f* female, m* male in the 2nd letter); others dropped
      async def is_speaches(self) -> bool                    # False
      async def installed(self) -> set[str]                  # set(): local mode reads files instead
      async def unload(self, model_id: str) -> None          # POST /models/unload {"model": alias}
      async def load(self, alias: str) -> None               # POST /models/load {"model": alias}; raises ProviderError

  # adapters/openai_tts.py
  OpenAITextToSpeech(client, *, extra_body: Mapping[str, Any] | None = None, speed_factor: float = 1.0)
      # local: extra_body={"stream_format": "audio"} (unless the Task 1 ruling says not streamed);
      # speed sent = voice.speed * speed_factor (calibrated in Task 17 so the pace matches today's)

  # adapters/chat_factory.py
  class HidingChatModelFactory:  # wraps a ChatModelFactory: list_models() of `base_url` drops `hidden`
      def __init__(self, inner: ChatModelFactory, base_url: str, hidden: frozenset[str]) -> None

  # domain/llm.py
  def environment_config(*, kind, base_url, model, api_key, name: str | None = None) -> LlmConfig
      # name None → today's "<label> (environment)"; local passes "This computer"

  # services/llm.py
  LlmService(..., warm_up: Callable[[str], Awaitable[None]] | None = None)
      # session_models(): when the conversation task resolves to ENVIRONMENT_PROVIDER_ID, await
      # warm_up(model) and log (never raise) a failure

  # services/speech.py
  SpeechService(..., mode: Literal["services", "local"] = "services")
      # local: engines == [whispercpp] only; recognition catalog local; voice catalog [LOCAL_VOICE];
      # installed voice and recognition models come from files.present; both tracks are manageable
      # with files; Speaches is never asked

  # vt_contracts/speech.py
  class SpeechModels(...):  mode: Literal["services", "local"] = "services"

  # container.py
  # build_container(settings): if settings.local → _local_wiring(...):
  #   HfModelFiles(models_dir, resume=True, single_file_repos=whisper + chat repos)
  #   EngineSupervisor(engines_dir=settings.local_engines_dir, run_dir=<models_dir>/../run,
  #     log_dir=settings.log_dir or <tmp>, models=<reads files + speech settings>, launcher=SubprocessLauncher(),
  #     probe=HttpHealthProbe(...), port=free_port); await supervisor.start(); stack.push_async_callback(supervisor.aclose)
  #   stt = WhisperCppSpeechToText(http, supervisor.base_url("recognition"), models_root=str(models_dir))
  #   tts = OpenAITextToSpeech(client(base_url=<router or voice>/v1, api_key=supervisor.router_key), …)
  #   voices = LlamaRouter(...)
  #   llm environment = environment_config(kind="openai_compatible", base_url=<router>/v1,
  #     model=<selected local alias or chat-medium's alias>, api_key=router_key, name="This computer")
  #   chat_models = HidingChatModelFactory(SdkChatModelFactory(...), <router>/v1, {KOKORO_ALIAS})
  #   SpeechService(mode="local", defaults=<local defaults: whispercpp, small.en q8, Kokoro, af_heart>)
  #   LlmService(warm_up=lambda alias: router.load(alias))
  # Container gains: engines: EngineSupervisor | None = None (None in Docker)
  ```

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_router_voices_keeps_english_with_accent_and_gender`, against a respx or ASGI fake of `/props`.
  - `test_router_load_sends_the_key` and `test_router_load_error_is_provider_error`.
  - `test_tts_sends_stream_format_and_scaled_speed`: `speed_factor=1.1` with `voice.speed=0.95` sends `1.045`; `extra_body` merged with Piper's `sample_rate` when both apply.
  - `test_hiding_factory_drops_kokoro_from_the_router_list_only`.
  - `test_environment_config_name`.
  - `test_session_models_warms_up_the_local_model` and `test_warm_up_failure_does_not_block_the_conversation` (Review Focus 3).
  - `test_speech_service_local_mode`:
    - `models()` lists only the whispercpp engine, the two recognition entries and Kokoro;
    - `mode == "local"`;
    - `status()` asks no Speaches;
    - download and uninstall work through files.
  - `test_local_wiring_builds_without_speaches`: `build_container(local settings)`, with the supervisor's launcher and probe patched by fakes through a test seam, yields a container whose `engines` is set and whose LLM view has the "This computer" provider.
  - `test_docker_wiring_is_unchanged`: without `VT_LOCAL_ENGINES_DIR`, the container has `engines is None`, Speaches adapters, and the environment provider named `"OpenAI-compatible (environment)"`.
  - `test_a_too_big_model_shows_the_provider_error` (Review Focus 3): the router returns 500 to a chat request with a load error. The conversation's reply path raises `ProviderError` whose message mentions memory, and the supervisor still reports the router `running`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests -q -k "llama_router or local_wiring or speech_service or llm_service or chat_adapters or domain_llm" --no-cov`
  Expected: FAIL with `ModuleNotFoundError: vt_api.adapters.llama_router` and unknown keywords.

- [ ] **Step 3 [IMPL]: write the adapters, the service options and `_local_wiring`.**
  - The test seam is a keyword `build_container(settings, *, launcher: ProcessLauncher | None = None, probe: HealthProbe | None = None)`, used only by tests; production passes nothing.
  - **The model memory hint:** when an OpenAI-compatible error body from the local router mentions `memory` or `alloc`, the provider error message appends "Try a smaller local model in Settings → Language model." This goes in `adapters/openai_chat.py`'s `provider_error` path, only for the router's base URL.

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports`. Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit** (Review Focus 3). Then commit: `feat(api): local wiring: whisper.cpp, Kokoro on llama.cpp and the This computer provider`.

---

### Task 8: The hardware report, first-run setup and local chat models (routes)

**Files:**
- [IMPL] Modify `packages/contracts/src/vt_contracts/local.py`.
- [IMPL] Create:
  - `services/api/src/vt_api/ports/system.py`;
  - `services/api/src/vt_api/adapters/system_probe.py`;
  - `services/api/src/vt_api/domain/recommend.py`;
  - `services/api/src/vt_api/services/setup.py`;
  - `services/api/src/vt_api/services/local_models.py`;
  - `services/api/src/vt_api/http/local.py`.
- [IMPL] Modify:
  - `main.py` (include the router only in local mode; `local_routes` for the schema);
  - `openapi.py` (schema with the local routes);
  - `container.py` (`Container.setup`, `Container.local_models`, `Container.system`).
- [IMPL] Run `just types`: `apps/desktop/openapi.json` and `apps/desktop/src/generated/api.d.ts`.
- [TEST] Create `test_recommend.py`, `test_system_probe.py`, `test_setup_service.py`, `test_local_models_service.py` and `services/api/tests/integration/test_local_api.py`.

**Interfaces:**
- Produces:
  ```python
  # vt_contracts/local.py (added; EngineStatus is from Task 5, LocalTier from Task 6)
  class GpuInfo(BaseModel):            name: str; total_mb: int; free_mb: int; integrated: bool
  class ChatRecommendation(BaseModel): choice: Literal["local", "api"]; tier: LocalTier   # the local tier offered
  class SystemReport(BaseModel):
      gpus: list[GpuInfo]; ram_total_mb: int; ram_available_mb: int; disk_free_mb: int
      recommendation: ChatRecommendation; engines: list[EngineStatus]
  class SetupItem(BaseModel):
      key: str; label: str; approx_mb: int
      state: Literal["needed", "waiting", "downloading", "done", "failed"]
      done_bytes: int = 0; total_bytes: int | None = None; error: str | None = None
  class SetupState(BaseModel):
      voice_ready: bool; chat_ready: bool; ready: bool      # ready = voice_ready and chat_ready
      running: bool; items: list[SetupItem]
  class SetupChoice(BaseModel):  chat: Literal["local", "api"]; tier: LocalTier | None = None   # tier required with local
  class LocalChatModel(BaseModel):
      key: str; tier: LocalTier; label: str; alias: str; approx_mb: int
      state: Literal["installed", "downloading", "available"]
      done_bytes: int | None = None; total_bytes: int | None = None
      in_use_by: list[LlmTask] = []
  class LocalChatModels(BaseModel): models: list[LocalChatModel]; last_error: str | None = None

  # domain/recommend.py
  def recommend(gpus: Sequence[GpuDevice], ram_total_mb: int, tiers: Sequence[LocalChatEntry] = LOCAL_CHAT) -> ChatRecommendation
      # per GPU: integrated = is_integrated(gpu, ram_total_mb); fitting = tiers with approx_mb + MARGIN_MB <= free_mb,
      # capped at "medium" if integrated; best over GPUs → ("local", that tier); none → ("api", "small")

  # ports/system.py
  class SystemProbe(Protocol):
      async def gpus(self) -> list[GpuDevice]: ...       # never raises: [] on any failure
      def ram_mb(self) -> tuple[int, int]: ...           # (total, available)
      def disk_free_mb(self, path: Path) -> int: ...
  # adapters/system_probe.py
  class LocalSystemProbe:  # runs `<engines>/llama/llama-server --list-devices` (10 s timeout) and parse_devices;
                           # RAM: /proc/meminfo on Linux, GlobalMemoryStatusEx (ctypes) on Windows; disk: shutil.disk_usage
      def __init__(self, llama_server: Path) -> None

  # services/setup.py
  class SetupService:
      def __init__(self, *, files: ModelFiles, llm: LlmService, speech: SpeechService,
                   supervisor: EngineSupervisor, system: SystemService) -> None
      async def state(self) -> SetupState
      async def start(self, choice: SetupChoice) -> SetupState
          # 409 SetupBusy when running; 507 before starting when the items do not fit on disk;
          # local: assigns the conversation task to "This computer" with the tier's alias once downloaded;
          # queue: recognition default, Kokoro, then the chat tier — each missing one, one at a time;
          # after each: supervisor.models_changed(); a failed item stops the queue with its error
      async def cancel(self) -> SetupState
          # stops the queue; the running download is cancelled (its partial removed, as Cancel does)
      async def aclose(self) -> None
  # services/local_models.py
  class LocalModelsService:
      def __init__(self, *, files: ModelFiles, llm: LlmService, supervisor: EngineSupervisor) -> None
      async def view(self) -> LocalChatModels
      async def download(self, key: str) -> LocalChatModels      # 404 unknown, 409 another download runs
      async def cancel(self, key: str) -> None
      async def uninstall(self, key: str) -> None                # 409 when a task uses it ("in use by …")
  # services/system.py
  class SystemService:
      def __init__(self, probe: SystemProbe, supervisor: EngineSupervisor, models_dir: Path) -> None
      async def report(self) -> SystemReport

  # http/local.py (mounted only in local mode; the schema always lists them)
  GET    /v1/system                                -> SystemReport
  GET    /v1/setup                                 -> SetupState
  POST   /v1/setup             body SetupChoice    -> 202 SetupState | 409 | 422 | 507
  DELETE /v1/setup                                 -> 200 SetupState (the queue cancelled)
  GET    /v1/llm/local-models                      -> LocalChatModels
  POST   /v1/llm/local-models/{key}/download       -> 202 LocalChatModels | 404 | 409 | 507
  DELETE /v1/llm/local-models/{key}/download       -> 204
  DELETE /v1/llm/local-models/{key}                -> 204 | 404 | 409
  # main.py: create_app(settings=None, container=None, *, local_routes: bool | None = None)
  #   None → settings.local; openapi.py passes True
  ```
- **"Chat ready"** follows the spec:
  - the conversation task resolves to "This computer" and its alias's file is present;
  - or it resolves to a saved provider.

  Nothing about tests is stored.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_recommend`, a table:

    | GPUs | RAM | Expected |
    |---|---|---|
    | discrete 8192 MiB free | 16384 MiB | ("local", "medium") |
    | discrete 12000 MiB free | 32768 MiB | ("local", "large"): 6962 + 1536 ≤ 12000 |
    | integrated 13000 MiB free (total 23699) | 32768 MiB | ("local", "medium"): capped |
    | discrete 2000 MiB free | 8192 MiB | ("api", "small"): 769 + 1536 > 2000 |
    | none | any | ("api", "small") |
    | discrete 3000 MiB and discrete 9000 MiB | 32768 MiB | ("local", "medium"): best of the two |
  - `test_system_probe`:
    - parses a fake `llama-server` script's output;
    - a binary that hangs is cut at 10 s and gives `[]`;
    - a missing binary gives `[]`;
    - RAM and disk give positive numbers.
  - `test_setup_state`:
    - on a fresh folder: not ready, items for whisper small, Kokoro and nothing for chat;
    - after the files are present and the conversation task is "This computer" with an installed alias: ready;
    - a saved API provider for the conversation counts as chat ready without any chat file.
  - `test_setup_start_local`:
    - the queue downloads the three items in order;
    - `models_changed` is called after each;
    - the conversation task ends assigned to "This computer" and the tier's alias;
    - `state()` shows `downloading` with bytes, then `done`.
  - `test_setup_start_api_downloads_only_voice`.
  - `test_setup_refuses_a_second_start` (409) and `test_setup_refuses_what_does_not_fit` (507 before any download).
  - `test_setup_failed_item_stops_the_queue_and_a_new_start_resumes`.
  - `test_setup_cancel_stops_the_queue_and_start_begins_again`.
  - `test_local_models_view_download_cancel_uninstall`, plus `test_uninstall_in_use_is_409`.
  - `test_local_routes_exist_only_in_local_mode`: Docker mode gives 404 on `/v1/system`; local mode gives 200, with a fake container.
  - `test_openapi_lists_the_local_routes`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests -q -k "recommend or system_probe or setup or local_models or local_api" --no-cov`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write the contracts, domain, probe, services, routes and wiring. Then run `just types`.**

- [ ] **Step 4 [IMPL]: run.** Run: `just test-py && uv run lint-imports && pnpm --filter @voice-tutor/desktop typecheck`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): hardware report, first-run setup and local chat models`.

---

### Task 9: The real-engine suite and its CI jobs

**Files:**
- [TEST] Create `services/api/tests/engines/test_local_api_with_engines.py`, and extend `conftest.py` from Task 1.
- [IMPL] Modify:
  - `justfile`: `test-engines` runs `just engines`, then `uv run pytest -m engines`;
  - `.github/workflows/ci.yml`.

**Interfaces:**
- **New CI jobs.** Both are added to `CI ok`'s `needs`.
  - `engines`, named "Engines · real llama.cpp and whisper.cpp", on `ubuntu-latest`.
    - `just engines` and the test models are cached by `engines.toml`'s hash and the model list.
    - It runs `uv run pytest -m engines`.
  - `engines-windows`, named "Engines · Windows process lifetime", on `windows-latest`.
    - It runs `uv run python scripts/engines.py fetch --dest .engines`, then `uv run pytest -m engines -k lifetime` and `uv run pytest services/api/tests/unit/test_local_processes.py`.

- [ ] **Step 1 [TEST]: write the tests**, against the real api in local mode (uvicorn in a subprocess, `VT_LOCAL_ENGINES_DIR=.engines`, the test models preinstalled into a temp `models/`, the chat entry pointed at the tiny GGUF through the alias override fixture). Each test from the spec:
  - `test_api_starts_both_engines` (`GET /v1/system` engines `running`);
  - `test_real_transcription` (a WAV through `/ws/session` or the speech service);
  - `test_real_kokoro_speech_streams_pcm` (voice preview returns a WAV at 24 kHz; the streaming path yields ≥ 2 chunks);
  - `test_chat_reply_through_the_router`;
  - `test_model_switch` (recognition base ↔ small);
  - `test_engine_killed_is_restarted` (kill whisper's pid; `running` again within 10 s);
  - `test_lifetime_api_killed_leaves_no_engine` (SIGKILL or `TerminateProcess` on the api; the engine pids are gone within 5 s);
  - `test_lifetime_stdin_closed_exits_cleanly_and_writes_the_note`:
    1. an open conversation with one turn;
    2. close the api's stdin;
    3. the process exits 0 within 15 s;
    4. the session note exists.
  - `test_paths_with_spaces_and_accents` (Review Focus 1): the whole folder lives under `tmp/José Pérez/data`.

- [ ] **Step 2 [TEST]: run.** Run: `just test-engines`. Expected: any failure is an implementation bug in Tasks 2–8 and goes back to the implementer. Fix until green.

- [ ] **Step 3 [IMPL]: add the recipe and the CI jobs.** Push the branch and confirm both jobs pass on GitHub. Ledger the run URL.

- [ ] **Step 4 [TEST]: audit.** Then commit: `test(api): the real-engine suite on Linux and Windows`.

---

### Task 10: The Tauri local backend (Rust)

**Files:**
- [IMPL] Modify:
  - `apps/desktop/src-tauri/Cargo.toml`: feature `local-backend = ["dep:process-wrap", "dep:tauri-plugin-single-instance", "dep:serde_json"]`; `serde` with derive;
  - `src/lib.rs`, `src/shell.rs`;
  - `justfile`: `rust_cov_ignore` gains `|local/(mod|process)\.rs`; `test-rust` and `check-rust` run with `--all-features`; `desktop-local` recipe.
- [IMPL] Create `apps/desktop/src-tauri/src/local/`, with these files:
  - `mod.rs` (wiring);
  - `process.rs` (wiring);
  - `choice.rs`, `restart.rs`, `env.rs`, `port.rs`, `health.rs` and `state.rs` (pure, tested).
- [TEST] Write the unit tests inside the pure modules (`#[cfg(test)] mod tests`), as today.

**Interfaces:**
- Produces:
  ```rust
  // state.rs: what the UI receives (serde, camelCase)
  #[derive(Clone, Serialize)] #[serde(rename_all = "camelCase")]
  pub struct LocalBackend { pub choice: Choice, pub state: State, pub url: Option<String>,
                            pub server: Option<String>, pub message: Option<String>, pub log_dir: String }
  #[derive(Clone, Copy, Serialize, PartialEq, Eq)] #[serde(rename_all = "snake_case")]
  pub enum State { Off, Starting, Ready, Failed }
  #[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)] #[serde(rename_all = "snake_case")]
  pub enum Choice { ThisComputer, AnotherServer }

  // choice.rs: the saved choice, in <app_config_dir>/backend.json
  #[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
  pub struct SavedChoice { pub choice: Choice, pub server: Option<String> }
  pub fn load(path: &Path) -> SavedChoice          // missing or unreadable → ThisComputer, None
  pub fn save(path: &Path, saved: &SavedChoice) -> io::Result<()>   // atomic: temp file + rename

  // restart.rs
  pub struct RestartPolicy { /* max 3 in 120 s */ }
  impl RestartPolicy { pub fn new() -> Self; pub fn allow(&mut self, now: Instant) -> bool; pub fn reset(&mut self) }

  // env.rs
  pub struct ApiPaths { pub data_dir: PathBuf, pub log_dir: PathBuf, pub notes_dir: PathBuf, pub engines_dir: PathBuf }
  pub fn api_environment(paths: &ApiPaths, port: u16) -> Vec<(String, String)>
    // VT_HOST=127.0.0.1, VT_PORT, VT_LOCAL_ENGINES_DIR, VT_LOG_DIR, VT_NOTES_DIR,
    // VT_DATABASE_URL=sqlite:///<data>/voice-tutor.db (forward slashes; four slashes on absolute POSIX),
    // VT_SECRET_KEY_FILE=<data>/secret.key, VT_SPEECH_MODELS_DIR=<data>/models, VT_KEYRING=true,
    // PYTHONUTF8=1, PYTHONDONTWRITEBYTECODE=1

  // port.rs
  pub fn free_port() -> io::Result<u16>

  // health.rs: no HTTP crate; a raw GET over TcpStream
  pub fn healthy(port: u16, timeout: Duration) -> bool   // "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:<port>\r\nConnection: close\r\n\r\n" → "HTTP/1.1 200"

  // mod.rs: commands (registered only with the feature) and the event "local-backend"
  #[tauri::command] pub fn local_backend(manager: State<'_, Manager>) -> LocalBackend
  #[tauri::command] pub fn restart_local_backend(...) -> LocalBackend
  #[tauri::command] pub fn use_this_computer(...) -> LocalBackend          // save, start
  #[tauri::command] pub fn use_another_server(server: String, ...) -> LocalBackend   // save, stop
  #[tauri::command] pub fn open_logs(...) -> Result<(), String>            // opener plugin, from Rust
  ```
- **The process (`process.rs`):**
  - **Release:** `<resource_dir>/backend/python/bin/python3 -m vt_api` (Linux), `<resource_dir>\backend\python\python.exe -m vt_api` (Windows).
  - **Debug:** `uv run --project <repo> vt-api` with `current_dir` set to the repo root (`env!("CARGO_MANIFEST_DIR")/../../..`) and `VT_LOCAL_ENGINES_DIR=<repo>/.engines`.
  - **Pipes:** stdin piped and kept open; stdout and stderr appended to `<log_dir>/api-console.log`.
  - **process-wrap:**
    - Windows: `JobObject` + `KillOnDrop` + `CreationFlags(CREATE_NO_WINDOW)`;
    - Linux: `ProcessGroup::leader()` + `KillOnDrop`, plus `PR_SET_PDEATHSIG` if process-wrap offers it (else the stdin lifeline covers a crash of the app).
- **The paths:**
  - `data_dir` is `app_data_dir()`;
  - `log_dir` is `<data>/logs`;
  - `notes_dir` is `document_dir()/voice-tutor`, or `<data>/notes` when the OS has no Documents folder;
  - `engines_dir` is `<resource_dir>/engines` (release) or `<repo>/.engines` (debug).
- **The manager (`mod.rs`)** starts the api at launch only when the saved choice is `ThisComputer`. With `AnotherServer` the state is `Off`, and nothing starts until `use_this_computer`. It runs one thread:
  1. pick the port;
  2. spawn;
  3. poll `healthy` every 250 ms for up to 60 s, then `Ready`;
  4. wait on exit, then `RestartPolicy::allow`, then respawn on a new port, else `Failed` with the last lines of `api-console.log`;
  5. emit `local-backend` on every change.

  **On exit:** `RunEvent::ExitRequested` drops the stdin pipe, waits up to 15 s for the api, then drops the wrapper, which kills the job or group.
- **Single instance:** `tauri-plugin-single-instance` focuses the main window on a second launch (Review Focus 5).

- [ ] **Step 1 [TEST]: write the failing tests** in the pure modules.
  - `choice`: round trip; a missing file gives the default; a corrupt file gives the default; save is atomic (a temp file never left behind).
  - `restart`: three allows in 120 s, the fourth denied, allowed again after the window, and `reset`.
  - `env`: exact pairs for a Linux path and for a Windows path with spaces and accents (`C:\Users\José Pérez\AppData\Roaming\…`). The database URL uses forward slashes.
  - `port`: bindable.
  - `health`: against a `TcpListener` thread answering `HTTP/1.1 200 OK` gives true; `503` gives false; no listener gives false within the timeout.
  - `state`: JSON is `{"choice":"this_computer","state":"starting","url":null,…,"logDir":"…"}`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --all-features --locked`
  Expected: FAIL to compile (missing modules).

- [ ] **Step 3 [IMPL]: write the modules, the wiring, the Cargo feature and dependencies** (each version at least two weeks old; ledger them), **and the recipes.** `just desktop-local` runs `just engines` and then `pnpm --filter @voice-tutor/desktop tauri dev --features local-backend`.

- [ ] **Step 4 [IMPL]: run.** Run: `just check-rust && just test-rust`. Expected: PASS, with coverage ≥ 97 % on the pure modules.
  Then `just desktop-local` by hand: the window shows the app once the api answers, and closing it leaves no `vt_api`, `llama-server` or `whisper-server` process (`pgrep -fa`). Ledger what was seen.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(desktop): the local backend: start, watch and stop the api`.

---

### Task 11: Two flavours and the bundled backend

**Files:**
- [IMPL] Create:
  - `apps/desktop/src-tauri/tauri.local.conf.json`;
  - `apps/desktop/src-tauri/tauri.client.conf.json`;
  - `scripts/bundle_backend.py`.
- [IMPL] Modify:
  - `justfile`: `bundle-local` and `bundle-client`; `bundle` stays as today;
  - `.gitignore`: `apps/desktop/src-tauri/backend/` and `apps/desktop/src-tauri/engines/`.
- [TEST] Create:
  - `scripts/tests/test_bundle_backend.py`;
  - `apps/desktop/src/lib/flavours.test.ts`, which reads the JSON files with `fs` at run time and never imports them.

**Interfaces:**
- **`tauri.conf.json` keeps** `productName` `voice-tutor` and identifier `io.github.generalerdon.voicetutor`. That base config serves Android and `just desktop`, unchanged.
- **`tauri.client.conf.json`:**
  ```json
  { "productName": "voice-tutor Client", "mainBinaryName": "voice-tutor-client",
    "identifier": "io.github.generalerdon.voicetutor.client" }
  ```
- **`tauri.local.conf.json`:**
  ```json
  { "bundle": { "resources": { "backend/": "backend/", "engines/": "engines/" },
                "linux": { "deb": { "depends": ["libgomp1", "libssl3"] },
                           "rpm": { "depends": ["libgomp", "openssl-libs"] } } } }
  ```
  The Vulkan loader stays optional. The builder adds a `recommends` entry where Tauri supports one; otherwise it is documented.
- **`scripts/bundle_backend.py`:**
  ```python
  def assemble(*, dest: Path, python_archive: Path, wheels: Sequence[Path], requirements: Path) -> None
      # dest/python/ = CPython from the archive; then `uv pip install --python <dest python> --no-deps
      # -r requirements.txt <wheels…>` (requirements from `uv export --package vt-api --no-dev
      # --no-emit-workspace --frozen`, wheels from `uv build --package vt-contracts` and `--package vt-api`);
      # removes test suites, idlelib, tkinter, ensurepip; compiles bytecode
  def licence_report(site_packages: Path) -> list[tuple[str, str]]   # (distribution, licence expression or classifier)
  class GplFound(Exception): ...                                      # lists the offending distributions
  def check_no_gpl(report: Sequence[tuple[str, str]]) -> None
  def write_notices(dest: Path, report, engines_dir: Path) -> None   # dest/THIRD-PARTY-NOTICES.txt with every licence
                                                                      # text found, plus the engines' LICENSE files
  def main(argv: list[str]) -> int   # `--dest apps/desktop/src-tauri/backend` (fetches CPython via engines.py)
  ```
- **`just bundle-local`:**
  1. `just engines`;
  2. assemble the backend;
  3. copy `.engines/{llama,whisper}` into `src-tauri/engines/`;
  4. `pnpm --filter @voice-tutor/desktop tauri build --features local-backend --config src-tauri/tauri.local.conf.json`.

  **`just bundle-client`** builds with `--config src-tauri/tauri.client.conf.json`.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_check_no_gpl_refuses_gpl`: `GPL-3.0-or-later` and the classifier `License :: OSI Approved :: GNU General Public License v3 (GPLv3)` raise `GplFound`. LGPL and MIT pass.
  - `test_licence_report_reads_metadata`, on fake dist-info folders.
  - `test_write_notices_includes_engine_licences`.
  - `test_assemble_layout`, with a fake archive and `uv` replaced by a stub script: `python/` exists, `idlelib` and `tkinter` are removed.
  - `flavours.test.ts`:
    - the base identifier is unchanged, so Android keeps it;
    - the client overlay has the `.client` identifier and the name "voice-tutor Client";
    - the local overlay bundles `backend/` and `engines/` and declares `libgomp1`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest scripts/tests -q --no-cov && pnpm --filter @voice-tutor/desktop test -- flavours`
  Expected: FAIL (missing module, missing files).

- [ ] **Step 3 [IMPL]: write the overlays, the script and the recipes.**

- [ ] **Step 4 [IMPL]: run.** Run the tests above. Then `just bundle-local` on Linux:
  - the `.rpm` and `.AppImage` exist;
  - record their sizes in the ledger (budget about 400 MB);
  - the bundle script reports no GPL.

- [ ] **Step 5 [TEST]: audit.** Then commit: `build(desktop): all-in-one and client flavours; the bundled backend`.

---

### Task 12: The UI and the local backend: URL, Starting and Failed, Settings → Backend

**Files:**
- [IMPL] Create:
  - `apps/desktop/src/lib/local-backend.ts`;
  - `apps/desktop/src/app/local-backend-gate.tsx`.
- [IMPL] Modify:
  - `apps/desktop/src/lib/platform.ts`;
  - `apps/desktop/src/main.tsx`;
  - `apps/desktop/src/app/App.tsx` (wrap the router);
  - `apps/desktop/src/features/settings/server-section.tsx`.
- [TEST] Create `local-backend.test.ts` and `local-backend-gate.test.tsx`. Modify `platform.test.ts` and `server-section.test.tsx`. Tauri IPC is mocked with `mockIPC` from `@tauri-apps/api/mocks`.

**Interfaces:**
- Consumes: the Tauri commands and the `local-backend` event (Task 10).
- Produces:
  ```ts
  // lib/local-backend.ts
  export type LocalState = 'off' | 'starting' | 'ready' | 'failed'
  export interface LocalBackend {
    choice: 'this_computer' | 'another_server'; state: LocalState
    url: string | null; server: string | null; message: string | null; logDir: string
  }
  export async function readLocalBackend(): Promise<LocalBackend | null>
    // null outside Tauri, and in the client and phone apps (the command does not exist)
  export function onLocalBackend(listener: (backend: LocalBackend) => void): Promise<() => void>
  export function restartLocalBackend(): Promise<LocalBackend>
  export function useThisComputer(): Promise<LocalBackend>
  export function useAnotherServer(server: string): Promise<LocalBackend>
  export function openLogs(): Promise<void>

  // lib/platform.ts
  export interface BackendContext { /* existing */ local: LocalBackend | null }
  export function setLocalBackend(backend: LocalBackend | null): void   // called once by main.tsx
  export function localBackend(): LocalBackend | null
  // resolveBackendUrl: ctx.local → (choice === 'another_server' ? ctx.local.server : ctx.local.url) ?? LOCAL_API;
  //   otherwise today's order. inApp() unchanged.

  // main.tsx: setLocalBackend(await readLocalBackend()); then `const { App } = await import('./app/App')`,
  //   so lib/api/client.ts reads the right base URL at import time.

  // app/local-backend-gate.tsx
  export function LocalBackendGate({ children }: { children: ReactNode }): ReactNode
    // no local backend, or 'off' → children
    // 'starting' → <main> with role="status" "Starting voice-tutor…"
    // 'failed'   → role="alert" with the message, buttons "Restart" and "Open logs folder"
    // 'ready'    → children; a later 'ready' with another url → reloadApp()
  ```
- **Settings → Backend, in the all-in-one app.** A radio group labelled "Backend" with two options:
  - **"This computer":** shows the state, e.g. "Running".
  - **"Another server":** today's address field and "Check and use", which then call `useAnotherServer(url)` and `reloadApp()`.

  Choosing "This computer" calls `useThisComputer()` and `reloadApp()`. The client and the phone keep today's section.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `readLocalBackend`: it returns `null` when `invoke` rejects with an unknown command, and returns the payload when mocked.
  - `resolveBackendUrl`:
    - local `this_computer` with a url gives that url;
    - `another_server` gives the server;
    - `null` local keeps today's cases, all of them still passing.
  - The gate:
    - Starting shows the status text;
    - Failed shows the message, and Restart calls `restart_local_backend`;
    - an emitted `ready` renders the children;
    - a `ready` on a new url reloads (`reloadApp` spied).
  - The server section:
    - the all-in-one shows both options;
    - choosing "Another server" checks `/healthz` and calls `use_another_server`;
    - the client shows today's form only.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop test -- local-backend platform server-section`
  Expected: FAIL (missing module and exports).

- [ ] **Step 3 [IMPL]: write the module, the gate, the platform changes, `main.tsx` and the section.**

- [ ] **Step 4 [IMPL]: run.** Run: `just check-ui && just test-ui`. Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(ui): the local backend's URL, Starting and Failed screens, and Settings → Backend`.

---

### Task 13: The first-run screen

**Files:**
- [IMPL] Create `apps/desktop/src/features/setup/`, with these files:
  - `use-setup.ts`;
  - `setup-gate.tsx`;
  - `first-run.tsx`;
  - `hardware-summary.tsx`;
  - `chat-choice.tsx`;
  - `download-progress.tsx`.
- [IMPL] Modify `apps/desktop/src/app/App.tsx` so that `SetupGate` sits inside `LocalBackendGate`.
- [TEST] Create the tests for each component and `first-run.test.tsx`.

**Interfaces:**
- Consumes:
  - the routes `GET /v1/system`, `GET` and `POST /v1/setup` (Task 8);
  - `ProviderForm` and the task assignment (`PUT /v1/llm/tasks/conversation`), which already exist;
  - `localBackend()` (Task 12).
- Produces:
  ```ts
  // use-setup.ts
  export const setupQuery     // api.queryOptions('get', '/v1/setup'), refetchInterval 1000 ms while state.running
  export const systemQuery    // api.queryOptions('get', '/v1/system')
  export function useStartSetup(): UseMutationResult<…>   // POST /v1/setup

  // setup-gate.tsx
  export function SetupGate({ children }: { children: ReactNode }): ReactNode
    // not the all-in-one, or another server in use → children
    // setup.ready → children; otherwise <FirstRun />; when it turns ready → children
  ```
- **The screen** follows the spec sketch. The copy is indicative; the accessible names are fixed:
  - **Heading:** "Welcome to voice-tutor".
  - **Hardware:** a "This computer" summary with GPU name and free memory, RAM and free disk.
  - **The chat choice:** a radio group labelled "Chat model".
    - "On this computer: <label> · <size>" carries "(recommended)" when `recommendation.choice === 'local'`. With choice `api` it reads "may be slow on this computer".
    - "An API", when chosen, renders `ProviderForm` inline. On save, its Test must pass, then the conversation task is assigned to the new provider. Start stays disabled until then.
  - **Voice:** "Voice (always on this computer): Whisper + Kokoro · <size>".
  - **Buttons:** "Start" → `POST /v1/setup`.
  - **Progress:** one row per item, `role="progressbar"` with `aria-valuenow`, the label and "<done> of <total> MB".
  - **"Cancel"** (`DELETE /v1/setup`): the screen stays usable, and Start begins again.
  - **On an item `failed`:** its error, and "Try again", which posts the same choice and resumes.
  - **Offline**, when the fetch fails before any download: "voice-tutor needs the internet once, to download the models."
  - **507:** the message from the api, plus the free disk.

- [ ] **Step 1 [TEST]: write the failing tests**, with mocked api routes (the same helpers as the existing feature tests) and `mockIPC`.
  - **The recommendation:**
    - local is preselected with "(recommended)";
    - with choice api, "An API" is preselected and the local row says "may be slow on this computer".
  - **Local:** Start posts `{chat: 'local', tier: 'medium'}`, the progress rows show, and when the setup query reports ready the children render.
  - **API:** the provider form appears; Start is disabled until a passing test and the task assignment; then it posts `{chat: 'api'}`.
  - **Failure:** a failed item shows its error, and Try again posts again.
  - **Cancel:** during the downloads it sends `DELETE /v1/setup`, and the choice is shown again.
  - **Offline:** shows the message.
  - **507:** the disk message is shown (Review Focus 4).
  - **The gate:** the client app renders children without asking `/v1/setup`, and another server in use renders children.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop test -- setup`
  Expected: FAIL (missing modules).

- [ ] **Step 3 [IMPL]: write the components.** Reuse `ProviderForm` as is.

- [ ] **Step 4 [IMPL]: run.** Run: `just check-ui && just test-ui`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit** (Review Focus 4). Then commit: `feat(ui): the first-run screen`.

---

### Task 14: Settings: Local models, and the voice section in local mode

**Files:**
- [IMPL] Create `apps/desktop/src/features/settings/local-models-block.tsx` and `use-local-models.ts`.
- [IMPL] Modify:
  - `language-model-section.tsx` (renders the block in the all-in-one);
  - `speech-section.tsx` and `engine-choice.tsx` (`mode === 'local'`);
  - `server-section.tsx` (engine states from `/v1/system` in the all-in-one).
- [TEST] Create `local-models-block.test.tsx`. Modify `speech-section.test.tsx` and `server-section.test.tsx`.

**Interfaces:**
- Consumes: `/v1/llm/local-models*` and `/v1/system` (Task 8); `SpeechModels.mode` (Task 7).
- **Local models** is a list labelled "Local models". Each row shows:
  - the label, the tier and the size;
  - its state: "Installed", "Downloading 120 of 2374 MB" with a progress bar, or nothing;
  - its actions: "Download", "Cancel" or "Uninstall".

  An uninstall refused with 409 shows the api's message. Polling runs every 1 s while a model downloads.
- **The voice section in local mode:**
  - the engine choice is hidden, because there is one engine;
  - the recognition list is titled "Speech recognition (on this computer)";
  - voices come from Kokoro.
- **The engine states** appear in Settings → Backend under "This computer": "Speech recognition: running" and "Voice and local chat: running".
  - A `failed` engine shows its message as an alert (Review Focus 2).

- [ ] **Step 1 [TEST]: write the failing tests.**
  - **Local models:** the list renders three tiers; Download posts; progress shows; Uninstall in use shows the 409 message; the block is absent in the client app.
  - **Voice section:** with `mode: 'local'`, no engine radio and the local heading.
  - **Backend section:** a failed engine message is shown as an alert.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop test -- local-models speech-section server-section`
  Expected: FAIL.

- [ ] **Step 3 [IMPL]: write the block and the section changes.**

- [ ] **Step 4 [IMPL]: run.** Run: `just check-ui && just test-ui`. Expected: PASS.

- [ ] **Step 5 [TEST]: audit** (Review Focus 2). Then commit: `feat(ui): local chat models and the voice section on this computer`.

---

### Task 15: End-to-end flows in local mode

**Files:**
- [TEST] Create these, all in `apps/desktop/e2e/local/`:
  - `playwright.local.config.ts`;
  - `global-setup.local.ts`;
  - `hf-mirror.ts`;
  - `tauri-bridge.ts`;
  - `first-run.spec.ts`;
  - `settings.spec.ts`.
- [IMPL] Modify:
  - `justfile`: the `e2e-local` recipe runs `pnpm build`, `just engines` and the local Playwright config;
  - `.github/workflows/ci.yml`: a job named "E2E · local mode (real engines)", on `ubuntu-latest`, with caches for the engines and the models; it is added to `CI ok`'s `needs`;
  - `apps/desktop/package.json`: an `e2e:local` script.

**Interfaces:**
- **The global setup** starts:
  - a Hugging Face mirror (`hf-mirror.ts`), a local HTTP server implementing the endpoints `huggingface_hub` uses for the catalog's ids. It serves the tiny test files under the real catalog names:
    - the tiny GGUF as `gemma-3-4b-it-Q4_K_M.gguf`;
    - `ggml-tiny.en-q8_0.bin` as `ggml-small.en-q8_0.bin`;
    - the real Kokoro files.
  - WireMock, for the API-provider flow (the existing helpers);
  - the api in local mode, with `HF_ENDPOINT` set to the mirror, a fresh data folder and `VT_LOCAL_ENGINES_DIR=.engines`.
- **`tauri-bridge.ts`** injects, through `page.addInitScript`, a `window.__TAURI_INTERNALS__` that answers `local_backend` with `{choice: 'this_computer', state: 'ready', url: <api>}` and records the other commands.
- The flows are spec items 1–6.

- [ ] **Step 1 [TEST]: write the flows.**
  1. **A fresh data folder** shows "Welcome to voice-tutor" with the hardware summary.
  2. **Local:** Start downloads the three items (the progress rows reach done) and lands in Practice.
  3. **A typed message** gets a reply from the local chat model. The tutor's sentence is spoken: an audio chunk event arrives on the socket.
  4. **"An API"** with a WireMock provider: the form, Test and Start download only the voice items, then Practice.
  5. **Settings → Voice** lists Kokoro's English voices, and Preview plays: the audio element gets a blob.
  6. **Settings → Backend** switches to another server (the bridge records `use_another_server`) and back.

- [ ] **Step 2 [TEST]: run.** Run: `just e2e-local`. Expected: any failure goes back to the implementer. Fix until green.

- [ ] **Step 3 [IMPL]: add the recipe, the script and the CI job.** Push the branch and confirm the job passes. Ledger the run.

- [ ] **Step 4 [TEST]: audit.** Then commit: `test(ui): end-to-end flows of the all-in-one app`.

---

### Task 16: CI builds of both flavours and the release layout

**Files:**
- [IMPL] Modify:
  - `.github/workflows/apps.yml`;
  - `.github/workflows/release.yml`.
- [IMPL] Create `.github/workflows/whisper-vulkan.yml`, a reusable workflow, or a job in `apps.yml`.

**Interfaces:**
- **`apps.yml` jobs:**
  - `desktop-client`: Linux and Windows, `tauri build --config src-tauri/tauri.client.conf.json`. Artifacts `voice-tutor-client-<platform>`.
  - `whisper-vulkan`: Linux and Windows. It builds `whisper-server` at `engines.toml`'s `[whisper].source` with `-DGGML_VULKAN=ON`:
    - Linux on `ubuntu-22.04` with the LunarG `vulkan-sdk` apt repo;
    - Windows with the LunarG SDK silent install.

    It is cached by the tag. The output layout matches `.engines/whisper/`.
  - `desktop-local`: needs `whisper-vulkan`. On Linux (`ubuntu-22.04`) and Windows it runs:
    1. `scripts/engines.py fetch --only llama,python`;
    2. download the `whisper-vulkan` artifact into `.engines/whisper/`;
    3. `scripts/bundle_backend.py`;
    4. copy the engines;
    5. `tauri build --features local-backend --config src-tauri/tauri.local.conf.json`.

    Artifacts `voice-tutor-<platform>`. The job prints the installer sizes to the job summary.
  - `android`: unchanged.
- **`release.yml`:**
  - `pick` gains `voice-tutor-client-linux-x86_64.AppImage`, `voice-tutor-client-linux-amd64.deb`, `voice-tutor-client-linux-x86_64.rpm`, `voice-tutor-client-windows-x64-setup.exe` and `voice-tutor-client-windows-x64.msi`.
  - The all-in-one keeps today's fixed names.
  - The notes table gets a "Windows / Linux (all-in-one)" row and a "client" row, and the sentence "The apps talk to the voice-tutor server…" becomes the two-flavour explanation.

- [ ] **Step 1 [IMPL]: write the workflows.** Validate them with `zizmor` through the pre-commit hook.

- [ ] **Step 2 [IMPL]: dispatch** `gh workflow run apps.yml --ref feat/all-in-one`, with `GH_TOKEN` from `gh auth token -u GeneralErdon`, and watch it.
  Expected: every job is green, and the artifacts exist.
  Ledger:
  - the run URL;
  - the four installer sizes, against the about-400 MB budget, with a ruling if it is exceeded (stop and re-scope, per the roadmap);
  - that the Windows all-in-one contains `backend\python\python.exe` and `engines\whisper\whisper-server.exe`.

- [ ] **Step 3 [IMPL]: commit:** `ci: build the all-in-one and client apps; whisper.cpp with Vulkan`.

---

### Task 17: The voice check, the speed calibration, docs and the manual checklist

**Files:**
- [IMPL] Create `scripts/voice_check.py`, which regenerates the listening page.
- [IMPL] Modify:
  - `docs/architecture.md`;
  - `README.md`;
  - `docs/configuration.md`;
  - `docs/development.md`;
  - `docs/hardware.md`;
  - `docs/roadmap.md`;
  - the speed factor in `container.py`.
- [TEST] Create `scripts/tests/test_voice_check.py`.

**Interfaces:**
- **`scripts/voice_check.py --engines .engines --models <cache> --out <dir>`:**
  - starts the pinned `llama-server` with Kokoro;
  - writes the eight sentences of the spec's listening test as WAV, at the app's default speed through the calibrated factor;
  - writes a `compare.html` that plays them, beside the reference WAVs passed with `--reference <dir>`, if given.
- **The speed calibration:** pick `speed_factor` so that the total length of the eight sentences is within 3 % of Speaches' 40.3 s at speed 0.95 (the spec's test). Ledger `Final: Ruling: speed_factor=<x> (<total> s)`.

- [ ] **Step 1 [TEST]: write the failing tests:** the HTML lists eight pairs; the CLI refuses a missing engines folder.

- [ ] **Step 2 [IMPL]: write the script, run it, and set the factor.**

- [ ] **Step 3 [IMPL]: write the docs.**
  - **`docs/architecture.md`:** ADR 16 covers the process tree, llama.cpp for chat and voice, the bundled CPython, and local-mode security. The Distribution table marks the all-in-one built for Linux and Windows.
  - **README:** two desktop flavours in the download table, and "Today the apps are clients" replaced.
  - **`docs/configuration.md`:** `VT_LOCAL_ENGINES_DIR` and `VT_LOG_DIR`.
  - **`docs/development.md`:** `just engines`, `just desktop-local`, `just test-engines`, `just e2e-local` and `just bundle-local`.
  - **The manual checklist,** taken verbatim from the spec, including:
    - "Listen to `voice_check.py`'s page for the pinned build";
    - "Launch the app twice: the window comes to the front, one api runs".
  - **`docs/hardware.md`:** the recommendation rule and why.
  - **`docs/roadmap.md`:** Phase 4 items ticked for Linux and Windows, and the measurements table, with "pending the maintainer's run" where only their machines can measure.

- [ ] **Step 4 [IMPL]: run the full gate.**
  Run: `just check && just test && just test-containers && just test-engines && just e2e && just e2e-local`
  Expected: all green.

- [ ] **Step 5 [TEST]: audit.** Then commit: `docs: the all-in-one app; a voice check for the pinned build`.

---

## After the last task

Follow the executing skill:
1. **The final whole-branch review** on the most capable model, with this plan's Review Focus and the ledger's rulings.
2. **One fix pass.**
3. **Push and open the pull request** into `develop`. The PR body has two parts:
   - what CI verified;
   - the manual checklist for the maintainer: Fedora laptop (`.rpm`, `.AppImage`) and Windows desktop with an AMD GPU (`.exe`), the listening check, and the measurements to record.

**Do not merge.**
