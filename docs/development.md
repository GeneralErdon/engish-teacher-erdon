# Development guide

## Toolchain

Versions were verified on **2026-10-20** (Phase -1). Bump them on purpose, never by accident: every one is pinned in a file that tools and CI read.

| Concern | Python (`packages/*`, `services/*`) | Web + desktop (`apps/desktop`) |
|---|---|---|
| Runtime | **Python 3.14** (`.python-version`). Rule: the latest stable Python **for which torch, onnxruntime and ctranslate2 publish wheels**. Python 3.15.0 is out (2026-10-09), but torch 2.14, onnxruntime 1.31 and ctranslate2 4.8 ship wheels only up to cp314, so we stay on 3.14 until they catch up. | **Node 24 LTS** (`.nvmrc`); Node 26 becomes LTS on 2026-10-28. **Rust 1.99.1** (`rust-toolchain.toml`) |
| Packages | [**uv**](https://docs.astral.sh/uv/) workspace: one `uv.lock`, `uv add`, `uv run`. No pip, Poetry or `requirements.txt` | **pnpm 12** workspace (`pnpm-workspace.yaml`, version pinned in `package.json#packageManager`): one `pnpm-lock.yaml` |
| Framework | FastAPI, Pydantic v2, pydantic-settings, uvicorn | React 19, Vite 8, Tauri 2 |
| Lint + format | **ruff** (`ruff check`, `ruff format`) | ESLint 10 (flat config, `typescript-eslint` strict type-checked) + Prettier; `cargo fmt` + `cargo clippy -D warnings` (pedantic) |
| Types | **mypy `--strict`** + pydantic plugin | TypeScript **6.0** strict (`tsc -b`); see the note below |
| Architecture | import-linter contracts (layering, service independence) | Tauri capabilities (least privilege) |
| Tests | **pytest 9**, pytest-asyncio, pytest-cov, hypothesis (property tests), httpx2 (ASGI client) | Vitest + Testing Library (jsdom); `cargo test` |
| Tensor typing | `jaxtyping` + `beartype`, added with torch in Phase 2 | — |
| Tasks | [**just**](https://just.systems) (`justfile`): one entry point on Linux, macOS and **Windows** (make does not run natively there) | |
| Hooks | **pre-commit** in three stages: format/lint/secrets on commit, commitlint on the message, types/architecture/tests on push ([.github/README.md](../.github/README.md#hooks-vs-ci)) | commitlint (Conventional Commits) |
| Coverage | pytest-cov, **≥ 97 %** | Vitest v8 and cargo-llvm-cov, **≥ 97 %** |
| CI/CD | GitHub Actions: `ci.yml`, `security.yml` (uv audit, pnpm audit, Trivy, dependency review), `codeql.yml`, `apps.yml` (installers and APK), `release.yml` (every merge into `master`); Codecov | |

Notes on choices that are not the newest thing available:

- **TypeScript 6.0, not 7.** TypeScript 7 (the Go-native compiler) is out, but `typescript-eslint` supports `typescript <6.1`, and type-aware linting matters more here than compile speed. Move to 7 when `typescript-eslint` does.
- **ESLint, not oxlint.** `create-vite` now defaults to oxlint (faster, fewer type-aware rules). Kept ESLint + `typescript-eslint` strict type-checked as the docs specified; revisit if lint time becomes a problem.
- **mypy, not ty.** Astral's `ty` is still beta (0.0.x, `Development Status :: 4 - Beta`). It can be tried with `uvx ty check`, but mypy `--strict` stays the gate until ty is stable.
- **httpx2, no respx.** `httpx2` is the maintained fork of `httpx`: Starlette 1.x uses it for its test client, and the `openai` and `anthropic` SDKs are built on it. Adapter contract tests fake providers with its built-in `httpx2.MockTransport` (canned responses, every request recorded), so `respx`, which still targets `httpx`, is not needed.

### First-time setup

```bash
# uv (Python + packaging) and just (task runner), both user-level, no sudo
curl -LsSf https://astral.sh/uv/install.sh | sh
uv tool install rust-just

# Rust, for the desktop app (rust-toolchain.toml selects the exact version)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Node 24 (e.g. `nvm install 24`); pnpm switches itself to the pinned version
npm install -g pnpm

# Tauri 2 system dependencies
#   Fedora:  sudo dnf install webkit2gtk4.1-devel openssl-devel curl wget file \
#              libappindicator-gtk3-devel librsvg2-devel libxdo-devel
#            sudo dnf group install c-development
#   Debian/Ubuntu: see .github/workflows/ci.yml (apt list)
#   Windows: WebView2 runtime (preinstalled on 10/11) + "Desktop development with C++" build tools

just setup
```

Windows: `winget install astral-sh.uv Casey.Just Rustlang.Rustup OpenJS.NodeJS.LTS pnpm.pnpm`, then `just setup`. The `justfile` runs recipes with PowerShell there (`-ExecutionPolicy Bypass`, so the npm/pnpm `.ps1` shims work).

## just recipes

Run `just` to list them. The Docker profile comes from `VT_PROFILE` in `.env` (default `cpu`).

| Recipe | Does |
|---|---|
| `just setup` | `uv sync --all-packages`, `pnpm install`, cargo-llvm-cov and cargo-deny, `pre-commit install` |
| `just fmt` | ruff (fix + format), prettier, cargo fmt |
| `just check` | ruff, mypy --strict, import-linter, eslint, tsc, prettier --check, cargo fmt --check, clippy (`check-py`, `check-ui`, `check-rust`, `check-api-rs` run each part; `check-api-rs` is the Rust api's workspace) |
| `just test` | pytest, Vitest and cargo test, each **failing under 97 % coverage** (`test-py`, `test-ui`, `test-rust`), and the Rust api's tests failing under 95 % of lines plus `cargo deny check bans`, which keeps C out of the api's graph beyond ring and SQLite (`test-api-rs`) |
| `just test-fast` | The four suites without coverage (what the pre-push hook runs) |
| `just security` | `uv audit` + `pnpm audit` + Trivy (CI policy in `trivy.yaml`): known vulnerabilities, secrets, Dockerfiles. Needs [Trivy](https://trivy.dev) installed |
| `just types` | Regenerate the UI's API types: the api's OpenAPI schema (`vt-api-openapi`, no server needed) → `apps/desktop/openapi.json` → `src/generated/api.d.ts` (openapi-typescript). With the api running, `pnpm --filter @voice-tutor/desktop types:live` reads `/openapi.json` from it instead |
| `just dev` | `pron` and the profile's model services in Docker; `api` (uvicorn --reload) and the UI (Vite, http://localhost:1420) locally |
| `just dev-api` / `just dev-ui` | One half of `just dev`. `just dev-api 0.0.0.0` listens on the network too, for the installed app on another device (no login: trusted networks only). Vite forwards `/v1`, `/healthz` and `/ws` to the api (`VT_API_URL`, default `http://localhost:8080`), so in a browser the page and the api share one origin |
| `just dev-lan` | `dev-ui` for a phone on the same Wi-Fi: every interface, HTTPS with a self-signed certificate (`@vitejs/plugin-basic-ssl`), because `getUserMedia` needs a secure page. Run it with `just dev-api` |
| `just voice` | Speaches (speech recognition + the tutor's voice) in Docker on :8000; waits until both models are downloaded (first start only) |
| `just dev-phone` | `voice`, then `dev-api` and `dev-lan` together: the whole loop on a phone with a cloud chat model |
| `just desktop` | `tauri dev` window (it starts its own Vite on :1420, so do not combine it with `just dev`; run `just models` + `just dev-api`, or `just up`, for the backend) |
| `just bundle` | `tauri build` installers for the current OS, with neither flavour's overlay: a client under the all-in-one's name. Prefer the two below |
| `just engines` | Fetch what `engines.toml` pins into `.engines/` (git-ignored), checked by SHA-256 and cached in `.engines/.cache/`: llama.cpp's official Vulkan build and whisper.cpp's official CPU build ([the all-in-one app](#the-all-in-one-app)) |
| `just desktop-local` | The all-in-one app in a `tauri dev` window (`--features local-backend`), after `just engines`: it starts the api from the repository, which starts the engines of `.engines/` |
| `just test-engines` | The api against the real engines (`pytest -m engines`), after `just engines`. Downloads its small models once (649 MB) into `~/.cache/voice-tutor-test-models` (`VT_TEST_MODELS_DIR`). Not part of `just test` |
| `just e2e-local` | Playwright flows of the all-in-one app: the built UI against the api in local mode with the real engines and tiny models from a local Hugging Face mirror, Tauri replaced by a bridge. Needs Docker (WireMock, for the "An API" flow) |
| `just bundle-local` / `just bundle-client` | The all-in-one installers for this OS (the api with its own CPython in `src-tauri/backend/`, the engines in `src-tauri/engines/`, the third-party notices; no models) / the client's, "voice-tutor Client" |
| `just up [profile]` | Full stack in Docker (`just up amd`) |
| `just watch [profile]` | Full stack in Docker with Compose Watch: api/pron images are rebuilt when their code changes |
| `just down` | Stop every service |
| `just eval` | Run evaluations and refresh the README results table *(Phase 2)* |

`just dev` vs `just watch`: `dev` runs the api on your machine with instant reload and a debugger-friendly process; `watch` runs exactly the production images and rebuilds them on change (a few seconds, thanks to the uv and pnpm cache mounts).

CI (`.github/workflows/ci.yml`) runs `just check-*` and `just test-*` per stack, Rust on Ubuntu **and Windows**, and builds both Docker images; it also runs `just test-engines` and `just e2e-local` on Ubuntu, and the process-lifetime tests of the real engines on Windows. `security.yml` and `codeql.yml` scan dependencies, secrets and code. What each job enforces, how it maps to the git hooks, and the branch protection: [.github/README.md](../.github/README.md). CI also fails if `just types` or the TanStack Router route tree would change, and from Phase 2 if the README results block would (generated files must be committed up to date).

### Desktop app notes

- The window's Content Security Policy (`src-tauri/tauri.conf.json`) allows `connect-src` to any `http:`, `https:`, `ws:` and `wss:` address: the backend is the one set in Settings → Backend, and the all-in-one app's api listens on a port picked at each start.
- `capabilities/main.json` grants the opener's `open_url`, scoped to `https://`, `http://` and `mailto:` links, which notes open in the system browser, and the event listening the all-in-one app's `local-backend` event needs. Everything else goes to the api over HTTP/WebSocket. Add the one permission a feature needs, never a whole plugin's defaults.

### The all-in-one app

The all-in-one flavour is the same app built with the cargo feature `local-backend` and the overlay `src-tauri/tauri.local.conf.json`; the client is built with `src-tauri/tauri.client.conf.json` ([ADR 16](architecture.md#architecture-decisions-summary), [design](superpowers/specs/2026-12-03-desktop-all-in-one-design.md)).

- **The engines.** `engines.toml` pins llama.cpp, whisper.cpp and CPython by URL and SHA-256, at versions at least two weeks old; `scripts/engines.py` fetches them (`just engines`, CI, the installer builds). whisper.cpp publishes CPU builds only: `just engines` takes those, and CI builds `whisper-server` with Vulkan from the same tag for the installers. So a local `just bundle-local` transcribes on the CPU.
- **`just desktop-local`.** Debug builds start the api with `uv run --project <repo> vt-api`, not a bundled Python, and the engines from `.engines/`. Release builds start `<resources>/backend/python/…/python -I -X utf8 -B -m vt_api`. Either way the api runs in the app's data folder with no inherited `VT_*` variable, so the repository's `.env` does not apply; its variables are listed in [configuration.md](configuration.md#local-mode-the-all-in-one-app).
- **The bundle.** `scripts/bundle_backend.py` installs the locked requirements straight into the pinned CPython (no virtual environment), removes what a learner never runs, and compiles hash-checked bytecode. It stops on a bundled package whose licence is GPL with no other choice (LGPL passes, and so does a choice such as `GPL-2.0-or-later OR MIT`), and on an engine folder without its `LICENSE`. `THIRD-PARTY-NOTICES.txt` gathers every licence text, with OpenSSL's and SQLCipher's from `scripts/licences/`.
- **One instance.** A second launch brings the running window to the front; no second api starts.

### Adding dependencies

```bash
uv add --package vt-api httpx2                 # runtime dependency of one service
uv add --dev pytest-xdist                      # dev tool for the whole workspace ([dependency-groups])
pnpm --filter @voice-tutor/desktop add zod     # UI dependency
cargo add --manifest-path apps/desktop/src-tauri/Cargo.toml cpal
```

Commit `uv.lock`, `pnpm-lock.yaml` and `Cargo.lock` together with the change.

## Code conventions

- **Layering rule**: `domain` imports nothing from `adapters`, `http` or `realtime`. `ports` are `typing.Protocol`s. `services` hold the use cases the HTTP layer calls and depend on ports only. Wiring happens only in `container.py`. Enforced by the `import-linter` contracts in the root `pyproject.toml` (`just check`).
- **No `Any` at boundaries**: external payloads are parsed into Pydantic models immediately; internal code receives typed objects.
- **Value objects are immutable**: `@dataclass(frozen=True, slots=True)` or Pydantic models with `frozen=True`.
- **Async everywhere in `api`**: no blocking calls in the event loop. CPU-bound work (VAD on large buffers, resampling) goes through `anyio.to_thread` or the `pron` service.
- **Cancellation-safe**: any coroutine in the turn pipeline must clean up on `CancelledError` (close streams, release buffers) and re-raise.
- **Prompts are code**: templates live in `teacher/prompts/*.md`, are versioned, and have snapshot tests.
- **Structured LLM output**: corrections are requested as JSON and validated with Pydantic; invalid output triggers one repair attempt and then degrades gracefully (no correction shown, error logged).
- **Logging**: `structlog`, JSON in containers, pretty in dev; include `session_id` and `turn_id` on every log line.
- **Config**: only through `Settings` (pydantic-settings, `VT_` prefix). No `os.getenv` elsewhere.

## Typing ML code

```python
from jaxtyping import Float
from torch import Tensor


def phoneme_posteriors(audio: Float[Tensor, "samples"]) -> Float[Tensor, "frames vocab"]: ...
```

- Audio in Python is `numpy.typing.NDArray[np.float32]` (mono, [-1, 1]) at the boundaries, `torch.Tensor` only inside `vt_pron.recognizer`.
- Sample rate travels with the data (`AudioClip(samples, sample_rate)` value object); never assume it.

## Testing strategy

| Layer | What | How |
|---|---|---|
| Unit | Scoring, alignment, corrections parsing, progress aggregation, audio framing | Pure functions; hypothesis for alignment invariants |
| Contract | Each adapter against a recorded/fake server | `httpx2.MockTransport` with canned provider responses (JSON and SSE streams), passed to the SDK clients; one test per port method plus every error mapping |
| Realtime | Full WS session with fake STT/LLM/TTS adapters | Starlette `TestClient` WebSocket; asserts event order, barge-in cancellation, error paths |
| Golden audio | `pron` on short WAV fixtures with known verdicts | Tolerance-based assertions; runs on CPU in CI |
| Eval (not CI) | L2-ARCTIC + latency | `just eval`; results committed to `eval/results/` |
| UI | Audio worklet framing, WS client, Markdown rendering is sanitised | Vitest + Testing Library |
| Desktop | Permission handler logic, native audio framing; the local backend's pure modules (choice, restart policy, ports, the api's environment) | `cargo test`; manual smoke test of mic on Windows and Linux before each release |
| Engines | The api in local mode with the pinned `llama-server` and `whisper-server`: both engines start, a real transcription, Kokoro's streamed speech, a chat reply through the router, a model switch, an engine killed and restarted, the api killed with no engine left behind, stdin closed with a clean exit | `just test-engines`; the lifetime tests also on Windows in CI |
| E2E, local mode | The all-in-one app's flows: first run (local, and an API), a typed message answered and spoken, Settings → Voice, Settings → Backend | `just e2e-local` (Playwright) |
| Installed builds | The all-in-one app on real hardware | [The manual checklist](#manual-checklist-the-all-in-one-app) |

### Coverage

**Floor: 97 % of lines, branches and functions in every language** (Python, TypeScript, Rust), enforced by `just test` and CI. It is a floor, not a target: raise it as the suite grows and **never lower it to make a build pass**.

- Coverage is a minimum, not the goal: adapters still need contract tests, and a line executed is not a line asserted.
- Exclusions are few and justified next to their configuration: entrypoints (`src/main.tsx`, `main.rs`), code that needs a real window/webview (`src-tauri/src/shell.rs`; keep logic out of it, in tested modules), generated code and test helpers.
- `if __name__ == "__main__":` and `if TYPE_CHECKING:` blocks are excluded in Python.

### Manual checklist: the all-in-one app

On installed builds, before merging. The maintainer runs it, like the manual tests of projects 1–3. The pull request is opened with CI green, and its description says what is left for this check:
- Linux `.rpm` and `.AppImage` on the maintainer's Fedora laptop (Intel Lunar Lake, integrated GPU). The measurements of goal 10 come from this machine; they go in the [roadmap's table](roadmap.md#measurements).
- Windows `.exe` on the maintainer's Windows desktop, which has an AMD GPU, so the Vulkan path is tried on real hardware.

Use the installers CI builds (`apps.yml`'s artifacts), not a local `just bundle-local`: only CI builds whisper.cpp with Vulkan, so a local bundle transcribes on the CPU and its latency is not the app's.

The checklist:
- first run, local and API;
- a voice conversation;
- close mid-conversation, and the note is there;
- kill the app from the task manager, and no process is left;
- reopen offline;
- switch to another server and back;
- uninstall;
- listen to `voice_check.py`'s page for the pinned build;
- launch the app twice: the window comes to the front, one api runs;
- relaunch within 15 s of closing: the old instance is still ending (up to 15 s), so the relaunch goes to it and seems not to open;
- each chat tier on this computer (small, medium, large, from Settings → Language model → Local models) gives a reply and a valid correction in a short real conversation: CI's tests use a tiny stand-in model, never the Gemma files;
- on a clean Windows (a VM with no Visual C++ redistributable installed), the `.exe` installs, starts, and transcribes;
- on GNOME (Wayland), a second launch may not raise the window (the desktop refuses focus requests): check that no second api runs.

**The voice check.** `uv run scripts/voice_check.py --engines .engines --models <cache> --out <dir> [--reference <dir>]` starts the pinned `llama-server` with Kokoro, writes the eight sentences of the [design's listening test](superpowers/specs/2026-12-03-desktop-all-in-one-design.md#to-verify-first-the-plans-first-task) as WAV files at the app's default speed, and writes a `compare.html` that plays them, beside the reference WAVs of `--reference` when it is given.

**Is anything left running?** On Linux, `pgrep -af 'vt_api|llama-server|whisper-server'` lists the api and the engines; on Windows, the Details tab of the Task Manager (`python.exe`, `llama-server.exe`, `whisper-server.exe`). The logs are in `logs/` in the app's data folder ([where](configuration.md#local-mode-the-all-in-one-app)).

## Branches and commits (git flow)

| Branch | Purpose | Branches from | Merges into |
|---|---|---|---|
| `master` | Released code only; every merge is released as `vX.Y.Z` by CI ([how](../.github/README.md#releasing)) | — | — |
| `develop` | Integration branch: the next release | `master` | — |
| `feat/<short-name>` | One feature | `develop` | `develop` (PR) |
| `fix/<short-name>` | One bug fix | `develop` | `develop` (PR) |
| `release/X.Y.Z` | Freeze, version bump (`just bump X.Y.Z`) | `develop` | `master` + back into `develop` |
| `hotfix/<short-name>` | Urgent fix on released code | `master` | `master` + `develop` |

- Never commit directly to `master` or `develop`: open a PR, and merge it only with CI green.
- Conventional Commits (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`, `ci:`).
- Small PRs, each with tests; `master` is always releasable.
- Architecture changes get a short ADR appended to the table in [architecture.md](architecture.md#architecture-decisions-summary).
