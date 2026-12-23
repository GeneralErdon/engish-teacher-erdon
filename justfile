# voice-tutor task runner: `just` lists the recipes, `just <recipe>` runs one.
# Same commands on Linux, macOS and Windows. Install: `uv tool install rust-just`.

# Bypass: npm/pnpm install .ps1 shims that the default Restricted policy refuses to run.
set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"]
# .env (if present) feeds the variables below, e.g. VT_PROFILE.
set dotenv-load

# Hardware profile for Docker Compose: cpu | nvidia | amd | external (docs/hardware.md)
PROFILE := env("VT_PROFILE", "cpu")

# Where `just dev` finds the chat model from the host. `external` reuses your own server URL.
LLM_DEV_URL := if PROFILE == "external" { replace(env("VT_LLM_BASE_URL", "http://localhost:11434/v1"), "host.docker.internal", "localhost") } else { "http://localhost:8081/v1" }

# Speaches service for the profile: speech recognition and the tutor's voice.
SPEECH := if PROFILE == "nvidia" { "stt-nvidia" } else { "stt-cpu" }

# Shared with Speaches (compose.yaml) so Settings → Voice can manage models. Linux only: the container
# writes there as uid 1000. Empty means unset.
MODELS_DEV_DIR := if os() == "linux" { "data/models" } else { "" }

desktop := "@voice-tutor/desktop"
desktop_crate := "voice-tutor-desktop"

# Coverage floor for every language. Never lower it to make a build pass (docs/development.md#testing).
COVERAGE_MIN := "97"

# The Rust api's floor, in lines (docs/superpowers/specs/2026-12-10-rust-api-design.md): async I/O
# error paths cost more to reach in Rust. Raise it once measured; never lower it.
API_RS_COVERAGE_MIN := "95"

# Rust files that need a real window, webview or process tree: excluded from coverage (see
# src-tauri/src/shell.rs and src/local/mod.rs).
# The phone's engines: only real models reach them (tests/real_models.rs, not in CI's coverage).
api_cov_ignore := 'device-speech/(src/(kokoro|moonshine|seq2seq)\.rs|examples/)'
rust_cov_ignore := "((main|shell)|local[/\\\\](mod|process))\\.rs$"

[private]
default:
    @just --list --unsorted

# Install every dependency and the git hooks
[group('setup')]
setup:
    uv sync --all-packages
    pnpm install
    cargo install --locked cargo-llvm-cov
    cargo install --locked cargo-deny@0.20.2
    uv run pre-commit install

# Format Python, TypeScript and Rust
[group('quality')]
fmt:
    uv run ruff check --fix .
    uv run ruff format .
    pnpm --filter {{ desktop }} format
    cargo fmt --all

# Lint and type-check everything (what CI runs)
[group('quality')]
check: check-py check-ui check-rust check-api-rs

# ruff, mypy --strict (pron, then the scripts)
[group('quality')]
check-py:
    uv run ruff check .
    uv run ruff format --check .
    uv run mypy services/pron/src services/pron/tests
    uv run mypy scripts

# ESLint (type-aware), tsc --noEmit, Prettier
[group('quality')]
check-ui:
    pnpm --filter {{ desktop }} lint
    pnpm --filter {{ desktop }} typecheck
    pnpm --filter {{ desktop }} format:check

# cargo fmt + clippy with warnings as errors
[group('quality')]
check-rust:
    cargo fmt --all --check
    cargo clippy -p {{ desktop_crate }} --all-targets --locked -- -D warnings
    cargo clippy -p {{ desktop_crate }} --all-targets --all-features --locked -- -D warnings

# Run every test suite, each with its 97% coverage floor (what CI runs)
[group('quality')]
test: test-py test-ui test-rust test-api-rs

# pytest (pron and the scripts); fails under 97% coverage of pron. Writes coverage.xml
[group('quality')]
test-py:
    uv run pytest --cov --cov-report=term-missing:skip-covered --cov-report=xml

# Vitest; fails under 97% coverage. Writes apps/desktop/coverage/ (lcov + html)
[group('quality')]
test-ui:
    pnpm --filter {{ desktop }} test:cov

# cargo test under cargo-llvm-cov; fails under 97% coverage. Writes target/lcov-desktop.info
[group('quality')]
test-rust:
    cargo llvm-cov -p {{ desktop_crate }} --all-features --locked --no-report
    cargo llvm-cov report -p {{ desktop_crate }} --ignore-filename-regex '{{ rust_cov_ignore }}' --summary-only --fail-under-lines {{ COVERAGE_MIN }} --fail-under-functions {{ COVERAGE_MIN }} --fail-under-regions {{ COVERAGE_MIN }}
    cargo llvm-cov report -p {{ desktop_crate }} --ignore-filename-regex '{{ rust_cov_ignore }}' --lcov --output-path target/lcov-desktop.info

# The Rust api and its contracts (the root workspace without the desktop shell): cargo fmt +
# clippy with warnings as errors
[group('quality')]
check-api-rs:
    cargo fmt --all --check
    cargo clippy --workspace --exclude {{ desktop_crate }} --all-targets --locked -- -D warnings

# The Rust api's tests under cargo-llvm-cov; fails under 95% of lines. Writes target/lcov-api.info.
# Then cargo-deny: no C build tool beyond ring and SQLite, for Linux, Windows and Android (the
# desktop shell is left out: Tauri's Linux and Windows deps build C, the phone's api does not)
[group('quality')]
test-api-rs:
    cargo llvm-cov --workspace --exclude {{ desktop_crate }} --locked --no-report
    cargo llvm-cov report --ignore-filename-regex '{{ api_cov_ignore }}' --summary-only --fail-under-lines {{ API_RS_COVERAGE_MIN }}
    cargo llvm-cov report --ignore-filename-regex '{{ api_cov_ignore }}' --lcov --output-path target/lcov-api.info
    cargo deny --locked --exclude {{ desktop_crate }} check bans

# Integration tests against containers (testcontainers; needs Docker): a recording mock stands in
# for the chat providers. Not part of `just test`.
[group('quality')]
test-containers:
    cargo test -p vt-api --locked --test containers_task_routing --test containers_notebook_flow --test containers_library_check -- --ignored

# The api's start time, memory and turn latencies against fake model servers, on the release build
# (`--api "NAME=COMMAND"` adds another api, `--baseline FILE.json` an earlier run; on AC power,
# with nothing else running). Not part of `just test`.
[group('quality')]
[positional-arguments]
[unix]
measure *args:
    cargo build --release -p vt-api --locked
    uv run scripts/measure_api.py --api "rust={target}/release/vt-api" "$@"

# PowerShell takes no positional arguments: on Windows an `--api` command cannot hold a space
[group('quality')]
[windows]
measure *args:
    cargo build --release -p vt-api --locked
    uv run scripts/measure_api.py --api "rust={target}/release/vt-api" {{ args }}

# The api's Docker image, run (needs Docker): VT_TEST_IMAGE names one already built; without it,
# services/api/Dockerfile is built as voice-tutor-api:test. Not part of `just test`.
[group('quality')]
test-image:
    uv run pytest -m image scripts/tests/test_api_image.py

# The api against the pinned llama.cpp and whisper.cpp engines (fetched first; downloads small
# test models the first time). Not part of `just test`.
[group('quality')]
test-engines: engines
    cargo test -p vt-api --locked --test engines_contract --test engines_lifetime --test engines_probe --test engines_local_api -- --ignored

# The real Ollama round trip (needs Docker; downloads the smallest chat model the first time)
[group('quality')]
test-ollama:
    cargo test -p vt-api --locked --test containers_ollama -- --ignored

# Playwright end-to-end tests: the built UI served by the real api (this repository's debug
# vt-api, built first), providers mocked in a container (needs Docker). Installs Chromium for
# Playwright the first time.
[group('quality')]
e2e:
    cargo build -p vt-api --locked
    pnpm --filter {{ desktop }} build
    pnpm --filter {{ desktop }} exec playwright install chromium
    pnpm --filter {{ desktop }} e2e

# End-to-end flows of the all-in-one app: the built UI against the api in local mode with the real
# engines (just engines), models from a local Hugging Face mirror, Tauri stood in by a bridge
[group('quality')]
e2e-local: engines
    cargo build -p vt-api --locked
    pnpm --filter {{ desktop }} build
    pnpm --filter {{ desktop }} exec playwright install chromium
    pnpm --filter {{ desktop }} e2e:local

# Fast test run without coverage (used by the pre-push hook)
[group('quality')]
test-fast:
    uv run pytest -q
    pnpm --filter {{ desktop }} test
    cargo test -p {{ desktop_crate }} --all-features --locked
    cargo test --workspace --exclude {{ desktop_crate }} --locked

# Known vulnerabilities in every lockfile, secrets and Dockerfile issues (needs Trivy installed)
[group('quality')]
security:
    uv audit --locked --preview-features audit-command
    pnpm audit --audit-level high
    trivy fs --config trivy.yaml .

# The committed OpenAPI document is the api's contract (`vt-api openapi` prints it byte for byte).
# Regenerate the UI's API types from it: apps/desktop/openapi.json -> src/generated/api.d.ts
[group('quality')]
types:
    pnpm --filter {{ desktop }} types

# Model services in Docker; the api and the UI (Vite) locally, in the browser
[group('dev')]
dev: models _serve

[parallel]
[private]
_serve: dev-api dev-ui

# Start pron and the PROFILE's model services in Docker and wait until they are healthy
[group('dev')]
models:
    docker compose --profile {{ PROFILE }} up -d --build --wait --scale api=0

# api on :8080 (the debug vt-api; no auto-reload: restart it after a change), using the model services published on localhost. `just dev-api 0.0.0.0` also listens on your network, for the installed app on a phone (no login: trusted networks only)
[env("VT_DATABASE_URL", "sqlite:///data/voice-tutor.db")]
[env("VT_LLM_BASE_URL", LLM_DEV_URL)]
[env("VT_NOTES_DIR", "data/notes")]
[env("VT_PRON_BASE_URL", "http://localhost:8001")]
[env("VT_SECRET_KEY_FILE", "data/secret.key")]
[env("VT_SPEECH_MODELS_DIR", MODELS_DEV_DIR)]
[env("VT_STT_BASE_URL", "http://localhost:8000/v1")]
[env("VT_STT_GPU_BASE_URL", "http://localhost:8002/v1")]
[env("VT_TTS_BASE_URL", "http://localhost:8000/v1")]
[env("VT_PORT", "8080")]
[group('dev')]
dev-api $VT_HOST="127.0.0.1":
    cargo run -p vt-api --bin vt-api --locked

# Speech on this machine: Speaches on :8000, waits until its models are downloaded (~700 MB the first time). `just voice gpu` also starts whisper.cpp on the GPU (:8002), Linux only, for AMD or Intel GPUs
[group('dev')]
voice engine="":
    @echo "{{ if engine == "gpu" { "Starting Speaches and whisper.cpp on the GPU. The first start downloads the models: docker compose logs -f " + SPEECH + " stt-gpu-model stt-gpu" } else if engine == "" { "Starting Speaches. The first start downloads the speech models: docker compose logs -f " + SPEECH } else { error("usage: just voice [gpu]") } }}"
    docker compose --profile {{ PROFILE }} {{ if engine == "gpu" { "--profile gpu" } else { "" } }} up -d --wait {{ SPEECH }} {{ if engine == "gpu" { "stt-gpu" } else { "" } }}

# Try it on your phone with a cloud chat model: `voice`, then the api and the HTTPS UI (`dev-lan`) together
[group('dev')]
dev-phone: voice _serve-lan

[parallel]
[private]
_serve-lan: dev-api dev-lan

# UI on http://localhost:1420 (Vite, hot reload)
[group('dev')]
dev-ui:
    pnpm --filter {{ desktop }} dev

# UI for a phone on the same Wi-Fi: https://<this computer's IP>:1420 (self-signed, so the mic works). With `just dev-api`
[env("VT_DEV_HTTPS", "1")]
[group('dev')]
dev-lan:
    pnpm --filter {{ desktop }} dev --host

# Tauri dev window (starts its own Vite). Backend: `just models` + `just dev-api`, or `just up`
[group('dev')]
desktop:
    pnpm --filter {{ desktop }} tauri dev

# The pinned llama.cpp and whisper.cpp engines (engines.toml) in .engines/, for local mode and its tests
[group('dev')]
engines:
    uv run --no-project scripts/engines.py fetch --dest .engines

# The listening check: Kokoro on the pinned llama-server, as the app asks it, says eight sentences
# into <target>/voice-check (WAVs and compare.html). The argument is a folder of an earlier run's
# WAVs to compare against, from the folder `just` is called in (exported as
# VT_VOICE_CHECK_REFERENCE, so it reads the same on sh and PowerShell). It prints the total length
# (Speaches said them in 40.3 s at speed 0.95).
[group('dev')]
voice-check reference="" $VT_VOICE_CHECK_REFERENCE=(if reference == "" { "" } else { join(invocation_directory(), reference) }): engines
    cargo test -p vt-api --locked --test voice_check -- --ignored --nocapture

# The all-in-one app in a Tauri dev window: it starts the api (this repository's debug vt-api,
# built first and found through `cargo metadata`, as VT_DEV_API_BIN) and the pinned engines
# itself, as the installed app does. Models download on its first run.
[group('dev')]
desktop-local: engines
    cargo build -p vt-api --locked
    uv run --no-project python -c "import json, os, subprocess, sys; target = json.loads(subprocess.run(['cargo', 'metadata', '--no-deps', '--format-version', '1'], capture_output=True, text=True, check=True).stdout)['target_directory']; os.environ['VT_DEV_API_BIN'] = os.path.join(target, 'debug', 'vt-api.exe' if os.name == 'nt' else 'vt-api'); sys.exit(subprocess.run('pnpm --filter {{ desktop }} tauri dev --features local-backend', shell=True).returncode)"

# Installers for the current OS (CI builds Windows, Linux and Android)
[group('release')]
bundle:
    pnpm --filter {{ desktop }} tauri build

# The all-in-one installers for this OS: the Rust api (vt-api, built in release with its
# third-party notices; no Python) and the pinned engines (spec: "Build, CI and development").
# Models are not inside: the app downloads them.
[group('release')]
bundle-local: engines
    @echo "Note: just engines lays out whisper.cpp's CPU build; only CI builds it with Vulkan (apps.yml)."
    uv run --no-project scripts/bundle_backend.py --dest apps/desktop/src-tauri/backend
    uv run --no-project python -c "import pathlib, shutil; to = pathlib.Path('apps/desktop/src-tauri/engines'); shutil.rmtree(to, ignore_errors=True); [shutil.copytree(pathlib.Path('.engines') / e, to / e, symlinks=True) for e in ('llama', 'whisper')]"
    pnpm --filter {{ desktop }} tauri build --features local-backend --config src-tauri/tauri.local.conf.json

# The client installers for this OS ("voice-tutor Client"): the UI only, for a backend elsewhere
[group('release')]
bundle-client:
    pnpm --filter {{ desktop }} tauri build --config src-tauri/tauri.client.conf.json

# The phone app's APK (arm64): the api runs inside it (feature embedded-backend, from
# tauri.android.conf.json). Needs the Android SDK and NDK (NDK_HOME); signed with
# gen/android/keystore.properties when it exists (CI writes it from the repository's secrets).
# The speech models are fetched into its assets first (about 160 MB, once).
[group('release')]
android-apk:
    uv run --no-project scripts/device_models.py apps/desktop/src-tauri/gen/android/app/src/main/assets/models
    pnpm --filter {{ desktop }} tauri android build --apk --target aarch64

# Set the release version in every package and lockfile: `just bump 0.2.0`, in the release PR
[group('release')]
bump version:
    uv run --no-project scripts/version.py bump {{ version }}
    uv lock
    cargo update --workspace --offline

# Full stack in Docker: `just up` or `just up amd`
[group('docker')]
up profile=PROFILE:
    docker compose --profile {{ profile }} up -d --build --wait

# Full stack in Docker, rebuilding api/pron when their code changes (Compose Watch)
[group('docker')]
watch profile=PROFILE:
    docker compose --profile {{ profile }} up --build --watch

# Stop every service of every profile
[group('docker')]
down:
    docker compose --profile "*" down

# Run the evaluations and refresh the README results table
[group('eval')]
eval: eval-pron eval-latency

# Mispronunciation detection on L2-ARCTIC: `just eval-pron /path/to/l2-arctic`
[group('eval')]
eval-pron DATASET_DIR="":
    @echo "not implemented yet: Phase 2 (docs/evaluation.md)"

# Voice-to-voice latency on the reference machine
[group('eval')]
eval-latency:
    @echo "not implemented yet: Phase 2 (docs/evaluation.md)"
