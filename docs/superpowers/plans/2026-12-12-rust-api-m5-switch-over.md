# The api in Rust, milestone 5 (Switch-over): Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** everything that ran the Python api runs the Rust `vt-api`, and the Python api is gone:
- the api trusts the certificates and proxy the computer is set up with, as Python did;
- its shutdown fits the desktop app's 15 s;
- the all-in-one app bundles and starts `vt-api`, and its installers carry no Python;
- the Docker image is built from the Rust binary;
- the justfile, CI and the end-to-end flows use it;
- the measurements (spec goal 9) are taken while both apis still exist;
- the docs describe the Rust api;
- the pull request's description is assembled, but the user opens the pull request.

**Architecture:** two changes inside the api, then what surrounds it:
- **The api.**
  - `adapters/http_client.rs` verifies TLS with the platform's verifier and reads the system proxy (Task 1).
  - The shutdown runs to one deadline per cause (Task 2).
  - `adapters/sql/database.rs` waits for a v0.2 database another program still holds (Task 2).
- **The installers.**
  - `scripts/bundle_backend.py` builds `vt-api` and writes the third-party notices from `cargo metadata`.
  - The desktop app's `local/command.rs` starts `<resources>/backend/vt-api`.
- **Docker.** `services/api/Dockerfile` becomes a Rust build that cross-compiles for each platform, followed by a small Debian runtime image that carries its notices.
- **The end-to-end flows.** `stack.ts` and `local-api.ts` start the binary by default. The three Python helpers the flows still used are replaced in TypeScript.
- **The tools.**
  - `scripts/measure_api.py` runs either api against the same fake providers.
  - The listening check, `voice_check.py`, becomes an ignored Rust test.
- **The removal.** The Python api, `packages/contracts` (Python), their tests and every hook, job and recipe that served them are deleted. The uv workspace keeps `services/pron`, with its own health model.

**Tech Stack:** milestones 1–4's stack, plus:
- **New crate:** `rustls-platform-verifier` 0.7.1, already in `Cargo.lock` through reqwest.
- **New features:** reqwest's `system-proxy`.
- **Test-only:** `tokio-rustls` at its locked version.
- **New npm package:** `yaml` 2.9.1, for the end-to-end flows only.
- **Docker images:** `rust:1.99.1-slim-trixie` (build) and `debian:trixie-20261123-slim` (runtime).

**Spec:** `docs/superpowers/specs/2026-12-10-rust-api-design.md` (milestone 5; goals 2, 5, 6, 9, 10, 11 and 12). Milestones 1–4's plans and their Execution records hold the rulings this plan builds on and the items they left for this milestone ("After the milestone").

## Scope amendment (2026-12-11, the maintainer)

Approved after milestone 3 (applies here too), to finish sooner. It overrides the constraints below where they disagree:

- **Parity only where the app can observe it.** That covers the routes and the JSON the desktop UI reads, the engines' command lines, environment and preset file, the files local mode writes and reads back, the processes' lifetimes, and Python's constants (restarts, timeouts, margins).
- **Python-library quirks may differ.** Examples are pydantic's exact message for a body the app never sends, or a repr nobody reads.
  - A golden is recorded from Python only for output the app or an engine reads.
  - An audit finding that only such a quirk would show is ledgered as a ruling, not fixed.
- **No real users yet.** Nothing written by the Python api has to be migrated.
- **Builds.** Each commit is checked with tests, Linux clippy and `cargo deny check bans`. The Windows clippy type-check and the Android library build run once, at the milestone's end (`verify.sh <commit> <name> full`), not before each commit.
- **Unchanged:** the testing agent writes and audits every test, and the per-task loop stays as written.

Further, for this milestone:

- **Task 12 deletes every line of Python in the api.** After the switch-over is verified, the app's backend is Rust only.
- **v0.2 upgrade paths** (Task 2's held v0.2 database, Task 4's NSIS cleanup) only serve the maintainer's own install. Each is kept only where it is cheap; otherwise a ruling drops it.

## Carried from milestone 4

Milestone 4's Execution record (`2026-12-12-rust-api-m4-local-mode.md`) holds its rulings and deferred minors. Two of its rulings land here:

- **The engines' ports.** They are chosen once per api life (`free_port`: bind `:0`, release, the engine binds later), as Python chose them. The auditor confirmed the race with other programs (about 1e-4 per reservation under port churn; recognition's port can stay unbound for hours, until a whisper model is installed). An engine that cannot bind stays failed until the app restarts, and a program on that port would receive the router's key. Decide in this milestone: a new port per launch (the adapters read the base URL per request), or a ruling that keeps it.
- **Downloads on a release build.** On the debug build the first run's downloads took about 4–5 s longer than Python's (dependencies unoptimised, each file's sha256 checked). Task 8's measurements include a first-run download on the release build; a real slowdown there is a finding.

## Global Constraints

- **Everything in milestones 1–4's Global Constraints holds:**
  - **The per-task loop.** Step 1 is the testing agent's: tests or end-to-end changes, red first. Then come RED, Implement, GREEN, the testing agent's audit, fixes, and the commits: `test(...)` first, then the change.
  - **Python's behaviour.** The api keeps it. A bug found on the way is reported in the pull request, not silently fixed, unless the fix is invisible to the UI.
  - **Dependencies.** Exact pins under the two-week rule. The api links only pure Rust, plus `ring` and `libsqlite3-sys` (SQLite) for C; `cargo deny check bans` and `tests/c_dependencies.rs` stay green.
  - **Lints.** `unsafe_code = "forbid"`, and clippy pedantic with `-D warnings`.
  - **Commits.** Conventional Commits with `commitlint.config.mjs`'s scopes, each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - **Secrets** never appear in logs, `Debug`, errors, panics, notes, notices or test output.
  - **The process:**
    - `rustfmt --edition 2024` on touched implementation files only;
    - `.pre-commit-config.yaml` stashed around commits, and commits made from milestone 2's clean worktree script;
    - the Windows clippy type-check with the stand-in C tools before each commit that touches Rust.
- **Ruling: the desktop shell's own crates get no notices file in this milestone.** v0.2 shipped none, so nothing regresses; the notices cover what the api links. If wrong: the installers lack the shell's crate notices, as v0.2's did; listed in Task 13 for the maintainer.
- **Precondition:** `uv lock --check` passes. Milestone 3's Task 2 lists the uv members by name; milestone 4's `packages/os` is a Rust crate and needs no uv entry.
- **Who writes what:**

  | Files | Owner |
  |---|---|
  | Tests, test helpers and test fixtures: `services/api/tests/**` (with `fake_engine.rs`), `packages/contracts/tests/**`, `scripts/tests/**`, `services/pron/tests/**`, `apps/desktop/src-tauri/src/local/tests/**`, `apps/desktop/e2e/**` | testing agent |
  | A test-only dependency and its lockfile lines: `tokio-rustls` in `services/api/Cargo.toml`'s dev-dependencies, `yaml` in `apps/desktop/package.json` and `pnpm-lock.yaml` | testing agent, in the task that needs it |
  | Implementation: `services/api/src/**`, `services/pron/src/**`, `apps/desktop/src-tauri/src/**` outside `tests/`, `apps/desktop/src-tauri/windows/**`, `scripts/*.py`, `scripts/licences/**` | implementer |
  | Build, CI, Docker and configuration: `justfile`, `.github/**`, `services/*/Dockerfile`, `compose.yaml`, `.dockerignore`, the `Cargo.toml`s and `Cargo.lock`s, `pyproject.toml` with `uv.lock`, `engines.toml`, `.pre-commit-config.yaml`, `codecov.yml`, `trivy.yaml`, the Tauri configs | implementer |
  | Docs: `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `docs/*.md`, `.github/README.md`, `services/*/README.md`, `packages/*/README.md`, `.env.example` | implementer |
  | Deleting Python (Task 12) | testing agent for tests and Python test helpers; implementer for sources, manifests and configuration |
  | The pull request's description (Task 13) | implementer, checked against the testing agent's checklist |

  The testing agent also audits tasks with no Rust in them: it checks the deliverable against the task's **Produces** and runs the task's GREEN commands itself.
- **New dependencies,** released on or before 2026-11-28 and pinned exactly:

  | Pin | Release | Why |
  |---|---|---|
  | `rustls-platform-verifier = "=0.7.1"` (every target but Android) | 2026-09-24 | the system's certificates, as Python's `default_ssl_context` used them (Task 1). MIT OR Apache-2.0, no C; already locked through reqwest's `rustls-no-provider` |
  | reqwest feature `system-proxy` | — | Windows' registry proxy, as httpx2 fell back to it (Task 1). It adds `windows-registry` on Windows; record the version it resolves to, with its release date, and hold back anything newer than 2026-11-28 with `cargo update --precise` |
  | `tokio-rustls` (dev) at the locked `=0.26.6` | — | the private-CA TLS server of Task 1's tests |
  | `"yaml": "2.9.1"` (npm, `devDependencies` of `@voice-tutor/desktop`) | 2026-09-11 | The flows read the learning folder's front matter as an editor would (Task 6). ISC licence. It is already in `pnpm-lock.yaml` as a transitive dependency |

  - **Docker:**
    - `rust:1.99.1-slim-trixie` is Rust 1.99.1, as `rust-toolchain.toml` pins it.
    - `debian:trixie-20261123-slim` is the Debian of today's `python:3.14-slim-trixie`.
    - The runtime installs `tzdata` and `ca-certificates` with apt. The build stage installs `python3` with apt, for the notices. An arm64 cross build also installs `gcc-aarch64-linux-gnu` and `libc6-dev-arm64-cross`.
  - **Python:** no new package. The measurement script uses `websockets`, already locked in the uv dev group.
- **Built binaries are found through Cargo.** Every path to a built binary is under `cargo metadata --no-deps --format-version 1`'s `target_directory`, not `target/`, so a `CARGO_TARGET_DIR` works. This covers the bundle, the end-to-end harnesses, `just measure` and `just desktop-local`.
- **Python stays runnable until Task 12,** the last task that changes the repository. Before it:
  - nothing under `services/api/src/vt_api`, `packages/contracts/src/vt_contracts` or their Python tests is deleted;
  - `just test-py` passes after every task.
- **The Tauri crate stays its own workspace.** This is a deviation from the spec's "a root Cargo workspace (one Cargo.lock) with apps/desktop/src-tauri", listed in Task 13. The reasons:
  - **Panics.** The Tauri crate's release profile has `panic = "abort"`. In one workspace, that profile would reach `vt-api`, whose spawned tasks' panics are deliberately caught (milestone 2's Task 5 ruling on `tell_engines`).
  - **C checks.** `deny.toml` bans `pkg-config` outside `libsqlite3-sys`, and `webkit2gtk-sys` needs it.
  - **CI.** `--workspace` clippy and tests in the `api-rs` job would need Tauri's system libraries.
  - **Paths.** `apps.yml` and `release.yml` use `src-tauri/target`'s bundle paths.

  Cost if wrong: in project 2, the APK resolves `vt-api`'s dependencies through Tauri's own lock, which neither `c_dependencies.rs` nor `cargo deny` checks.
- **No new hosts.**
  - The fakes of the end-to-end flows and of the measurements listen on `127.0.0.1`.
  - The only internet access is the test models' download from `huggingface.co`, as before.
  - The system proxy (Task 1) changes the route to a host, never the host.
- **Nothing is pushed and no pull request is opened.** Both are the user's call.
- **Milestone 3 and 4 names.** This plan was written before milestones 3 and 4 were executed. It relies on these of their names:
  - `VT_E2E_API_BIN` in `stack.ts` and `local-api.ts`;
  - `vt-fake-engine` and its `VT_FAKE_ENGINE` modes;
  - `engines_support`'s binaries and test-model cache layout;
  - `just test-engines-rs`;
  - `vt_api::domain::local_models::LOCAL_CHAT`;
  - `vt_api::domain::engines::{llama_argv, llama_env, router_preset, RouterModel, executable}`;
  - the shutdown's tail, as milestones 3 and 4 shaped it;
  - the crates `packages/libyaml-events` and `packages/os`;
  - the container tests' target names.

  Use the names they land, and record any rename in the ledger (`.superpowers/sdd/2026-12-12-rust-api-m5-switch-over/progress.md`).

## Review Focus

1. **TLS interception or a private CA.**
   - The input:
     - an antivirus that inspects TLS (Kaspersky, ESET, Avast) with its root in the Windows store;
     - a corporate proxy such as Zscaler;
     - a Docker host that sets `SSL_CERT_FILE`.
   - Expected: the providers still answer, as with Python. Its httpx2 2.15.1 `default_ssl_context` honoured `SSL_CERT_FILE` and `SSL_CERT_DIR`, the Windows store through truststore, and the system bundle on Linux and python:slim.
   - *(Task 1: `a_private_ca_is_refused_without_ssl_cert_file`, `a_private_ca_in_ssl_cert_file_is_trusted`, `a_private_ca_in_ssl_cert_dir_is_trusted`. Task 5: `test_a_private_ca_from_ssl_cert_file_is_trusted`.)*
2. **A Windows proxy set in the system settings**, with no proxy variables.
   - Expected: providers are reached through it, as httpx2 fell back to the registry through urllib's `getproxies`. The local engines are never reached through it.
   - *(Task 1: `the_registry_proxy_is_used_when_no_variable_is_set`, `a_proxy_variable_wins_over_the_registry`, `a_client_without_proxy_ignores_the_registry`.)*
3. **Docker on Apple Silicon,** which runs the arm64 image.
   - Expected: it starts, as the amd64 one does.
   - *(Task 5: CI runs the arm64 image under QEMU, `vt-api openapi /dev/null`.)*
4. **Upgrading from v0.2,** above all on Windows.
   - The input:
     - the v0.2 SQLCipher database, possibly still held by a v0.2 api or an antivirus scan;
     - its key;
     - a learning folder;
     - v0.2's 276 MiB `backend\python` left in the install folder by an NSIS install over it.
   - Expected:
     - the database is moved aside once and intact, waiting while it is held, with a log line saying why;
     - a fresh database is made, and one log line says where the old one went;
     - default settings, untouched notes, and no second move at the next start;
     - in Docker, the moved file keeps its owner;
     - no `backend\python` after the install.
   - *(Task 2: `a_held_file_is_retried_then_moved`, `a_v02_file_held_without_share_delete_is_moved_once_released` (Windows). Task 4: the NSIS hook, and `apps.yml`'s install over v0.2.0. Task 5: `test_a_v02_database_in_data_is_moved_aside`. Task 6: `a v0.2 database is moved aside and the settings start fresh`. Task 11: the checklist's install over v0.2.0's `.exe` and `.msi`.)*
5. **An antivirus that quarantines the unsigned `vt-api.exe`.**
   - Expected: the app says the api is missing or blocked and names the antivirus, and Troubleshooting says what to do.
   - *(Task 4: `a_missing_api_names_the_antivirus`, `a_blocked_api_on_windows_names_the_antivirus`. Task 11: the Troubleshooting entry, and a checklist run on a VM with Defender's real-time protection.)*
6. **A slow folder when the app closes.** A conversation's note is still being written when the desktop's 15 s kill comes.
   - Expected: the note is on disk, and the api has exited 0 before the kill.
   - *(Task 2: `stdin_closed_with_a_slow_note_writes_it_and_exits_within_15_s`.)*
7. **A Windows computer without the Visual C++ runtime.**
   - Expected: the installed api starts. python-build-standalone shipped `vcruntime140.dll` beside `python.exe`, so `vt-api.exe` must carry its C runtime too.
   - *(Task 3: `test_windows_builds_link_the_c_runtime_statically`, and `apps.yml`'s check for no `VCRUNTIME140` import.)*
8. **A Docker server with a zone name in `TZ`, stopped with `docker compose stop`.**
   - Expected:
     - the zone is known, so note names follow it. Python's slim image carried `tzdata`; Debian's slim image does not;
     - the image reports itself healthy without Python;
     - the api exits 0 inside the 20 s grace.
   - *(Task 5: `test_a_time_zone_name_is_known`, `test_the_image_reports_itself_healthy`, `test_docker_stop_ends_the_api_cleanly`.)*

---

### Task 1: The api trusts the system's certificates and proxy

**Files:**
- Modify:
  - `services/api/Cargo.toml`:
    - `rustls-platform-verifier = "=0.7.1"` under `[target.'cfg(not(target_os = "android"))'.dependencies]`;
    - `webpki-roots` moves under `[target.'cfg(target_os = "android")'.dependencies]`;
    - reqwest gains `system-proxy`;
  - `services/api/src/adapters/http_client.rs`;
  - `Cargo.lock`.
- Test:
  - `services/api/tests/http_trust.rs` (new);
  - `services/api/tests/fixtures/tls/{ca.pem,server.pem,server-key.pem}`: a private CA and a server certificate for `127.0.0.1` and `localhost`, valid until 2126, made once with `openssl` (the command is in the test's doc comment);
  - `services/api/Cargo.toml`'s dev-dependency `tokio-rustls = "=0.26.6"`;
  - `.github/workflows/ci.yml`: the `api-rs` job's Windows leg also runs `cargo test -p vt-api --locked --test http_trust -- --ignored`.

**Interfaces:**
- Consumes: milestone 1's `http_client` builders (`client`, `without_redirects`, milestone 2's `long_answers`, and every builder taking `use_proxy`). Their signatures do not change.
- Produces:
  - **The TLS configuration** keeps the ring provider and rustls' safe default versions. What it trusts depends on the target:
    - **Every target but Android:** `rustls_platform_verifier::Verifier` with the ring provider.
      - On Linux, that is rustls-native-certs' store: `SSL_CERT_FILE` and `SSL_CERT_DIR`, else the system bundle.
      - On Windows, it is the OS store, where antivirus and corporate roots are installed.
    - **Android:** webpki-roots, as today, until project 2 initialises the platform verifier through JNI.
  - **Errors while loading the store.** An unreadable `SSL_CERT_FILE`, or a folder that cannot be read, is logged once at WARN with the reason. Building a client never panics.
  - **Proxies.**
    - A client with `use_proxy` takes reqwest's system proxy: the proxy variables first, as httpx2 did, then on Windows the registry's Internet Settings, as urllib's `getproxies_registry` did.
    - A client without `use_proxy` takes none, the registry's included: the local engines and whisper.cpp, as milestone 4 ruled.
  - **Ruling,** superseding the spec's "webpki-roots (the same Mozilla roots as Python's certifi)", which was wrong for the pinned stack:
    - the api trusts the platform's verifier;
    - on Windows, `SSL_CERT_FILE` is not read: the OS store is, as truststore used it;
    - cost if wrong: a Windows user who set `SSL_CERT_FILE` for Python must install the CA in the Windows store instead.

- [ ] **Step 1: The testing agent writes the tests.** Each case runs in a child process, because the variables are process-wide, as milestone 1's process tests do. The private-CA cases use a `tokio-rustls` server with the fixtures, answering one Chat Completions model list:
  - `a_private_ca_is_refused_without_ssl_cert_file`: the model list fails with `connection_failed`;
  - `a_private_ca_in_ssl_cert_file_is_trusted` (Linux);
  - `a_private_ca_in_ssl_cert_dir_is_trusted` (Linux, a hashed folder made with `openssl rehash` at fixture time);
  - `an_unreadable_ssl_cert_file_is_logged_once`.

  The registry cases are `#[cfg(windows)]` and `#[ignore = "changes the user's proxy settings"]`. Each sets `HKCU\…\Internet Settings` `ProxyEnable` and `ProxyServer` to a counting proxy with `reg add`, and restores them on drop:
  - `the_registry_proxy_is_used_when_no_variable_is_set`;
  - `a_proxy_variable_wins_over_the_registry`;
  - `a_client_without_proxy_ignores_the_registry`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --locked --test http_trust`. Expected: FAIL (the private CA is never trusted).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.**
  - **The tests:** the same command, then all of `cargo test -p vt-api --locked`. Expected: PASS.
  - **The guards:**
    - `cargo deny --locked check bans`;
    - `cargo test -p vt-api --locked --test c_dependencies`;
    - the Android library build (webpki-roots' path);
    - the Windows clippy type-check, which compiles the registry cases.
  - **The new crates:** `cargo tree -p vt-api -e normal -i rustls-platform-verifier --target x86_64-unknown-linux-gnu`, and the same for Windows. Each crate the feature added is recorded with its release date in the ledger.
- [ ] **Step 5: Audit, then commit** (`test(api): a private CA and the system proxy`, then `feat(api): trust the system's certificates and proxy, as Python did`, then `ci(ci): the registry proxy on Windows`).

### Task 2: The shutdown fits the desktop's 15 s, and a held v0.2 database is waited for

**Files:**
- Modify:
  - `services/api/src/{server.rs,lifeline.rs,main.rs}`, and wherever milestones 3 and 4 put the shutdown's tail (`container.rs`'s `Resources`);
  - `services/api/src/adapters/sql/database.rs`.
- Test:
  - `services/api/tests/shutdown_budget.rs` (new);
  - `services/api/tests/{lifeline_process.rs,sql_storage.rs}`;
  - `apps/desktop/e2e/local/local-api.ts`: `API_STOP_TIMEOUT_MS = 15_000`, the desktop's `STOP_GRACE`.

**Interfaces:**
- Consumes: milestones 2–4's shutdown, which today budgets 12 + 1 + 1 + 5 = 19 s, plus `RUNTIME_CLOSE` (1 s) and `Resources`' drop (up to SQLite's 5 s busy timeout). That reaches `FORCE_EXIT_AFTER` (20 s), past the desktop's `STOP_GRACE` (15 s), after which it kills the api's group or job.
- Produces:
  - **The deadlines** (ruling):
    - `pub const LIFELINE_SHUTDOWN: Duration` is 14 s, in `lifeline.rs`. It runs from stdin's close to the process's exit, everything included.
    - `pub const SIGNAL_SHUTDOWN: Duration` is 19 s, in `server.rs`. It covers SIGTERM and Ctrl-C, inside Docker's 20 s `stop_grace_period`.
    - `STOP_GRACE` (15 s) and `FORCE_EXIT_AFTER` (20 s) do not change.
  - **`RunningApi::shutdown_by(self, deadline: tokio::time::Instant)`:**
    - **Conversations** close within `min(now + GRACEFUL_SHUTDOWN, deadline)`, so they keep their 12 s.
    - **The tail** gets what is left, in this order:
      1. the notes of conversations dropped at the deadline (`notes_written`);
      2. the notebook, speech, setup and local-models `close()`, together.
    - **The engines** are terminated when the tail starts, and killed at `STOP_GRACE_S` or at the deadline, whichever comes first.
    - **`Resources`' drop**, which closes the database, ends by the deadline too: its busy timeout is cut to what is left.
    - **`shutdown()`** stays for embedding apps: it is `shutdown_by(now + SIGNAL_SHUTDOWN − RUNTIME_CLOSE)`.
  - **`main.rs`:**
    - stdin's end calls `shutdown_by(closed_at + LIFELINE_SHUTDOWN − RUNTIME_CLOSE)`;
    - a signal calls `shutdown_by(now + SIGNAL_SHUTDOWN − RUNTIME_CLOSE)`;
    - `runtime.shutdown_timeout(RUNTIME_CLOSE)` follows, inside the deadline.
  - **Comments.** `server.rs:24-25` and `lifeline.rs:9-11` state these budgets. The plan's earlier "STOP_GRACE unchanged, as the spec says" misread the spec, which never names it.
  - **The move aside retries a held file.** `pub fn move_aside_with(path: &Path, rename: impl FnMut(&Path, &Path) -> io::Result<()>, sleep: impl FnMut(Duration)) -> io::Result<PathBuf>` replaces the bare rename.
    - **What is retried:** a rename refused because another program holds the file, which is Windows' raw errors 32 (`ERROR_SHARING_VIOLATION`), 33 (`ERROR_LOCK_VIOLATION`) and 5 (`ERROR_ACCESS_DENIED`). Nothing else is retried.
    - **How:** every 250 ms, for up to 5 s.
    - **The log:** one WARN on the first refusal, "The settings database {path} is in use by another program ({error}); trying again for up to 5 s."
    - **Giving up:** the last refusal fails the start with the existing file error and that reason.

- [ ] **Step 1: The testing agent writes the tests.**
  - **`shutdown_budget.rs`,** on a paused clock with fake services and engines:
    - `conversations_keep_their_12_s`;
    - `the_tail_gets_what_is_left_notes_first`;
    - `engines_are_terminated_then_killed_by_the_deadline`;
    - `the_database_close_counts_inside_the_deadline`.
  - **`lifeline_process.rs`:**
    - `stdin_closed_with_a_slow_note_writes_it_and_exits_within_15_s`.
      - Setup: the binary in local mode with fake engines, and a conversation whose correction is held past its grace. The note's write is delayed about 2 s through a seam the testing agent picks and records in the ledger, for example holding the learning folder's lock if milestone 3's store takes one.
      - Expected: the note is on disk, and the exit is 0 within 15 s of stdin's close.
    - `sigterm_keeps_its_19_s_with_the_runtime_close_inside`: the exit is within 20 s.
  - **`sql_storage.rs`:**
    - `a_held_file_is_retried_then_moved`: a fake rename refuses twice with raw error 32;
    - `a_file_held_past_5_s_fails_the_start_with_the_reason`;
    - `other_errors_are_not_retried`;
    - `a_v02_file_held_without_share_delete_is_moved_once_released`: `#[cfg(windows)]`, a real handle opened with `share_mode(0)` and released after 1 s.
  - **`local-api.ts`:** its stop timeout is 15 s.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --locked --test shutdown_budget --test lifeline_process --test sql_storage`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.**
  - Run the same command, then all of `cargo test -p vt-api --locked`, and the Windows type-check. Expected: PASS.
  - Run milestone 4's `just test-engines-rs`. Expected: PASS: the engines still stop.
- [ ] **Step 5: Audit, then commit** (`test(api): a shutdown inside the desktop's 15 s, and a v0.2 database still held`, then `fix(api): one deadline per shutdown, and wait for a held v0.2 database`).

### Task 3: The bundle of the Rust api, its notices, and the installers' checks

**Files:**
- Modify:
  - `scripts/bundle_backend.py`, rewritten;
  - `scripts/engines.py`, which drops `python`;
  - `engines.toml`, which drops `[python]` and its header line;
  - the root `Cargo.toml`: `[profile.release]` gains `strip = true`;
  - `justfile`: `bundle-local`'s comment;
  - `.github/workflows/apps.yml`: the `desktop-local` job and the header comment, so that the workflow never runs a half-switched bundle.
- Create:
  - `scripts/licences/sqlite.txt`: SQLite's public-domain dedication, from sqlite.org/copyright.html;
  - `scripts/licences/spdx/<id>.txt`: the standard text of each SPDX licence a crate without licence files declares (MIT, Apache-2.0 and whatever else the graph needs);
  - `scripts/licences/libyaml.txt`, only if the `unsafe-libyaml` package does not carry libyaml's own MIT notice. Kirill Simonov's and Ingy döt Net's copyright lines are the test.
- Delete: `scripts/licences/{openssl.txt,sqlcipher.txt}`.
- Test:
  - `scripts/tests/test_bundle_backend.py`, rewritten;
  - `scripts/tests/fixtures/cargo_metadata.json`, a small hand-made graph, with crate folders beside it;
  - `scripts/tests/test_engines.py`, which loses the `python` pins.

**Interfaces:**
- Consumes: `cargo metadata`, and the engines' folders laid out by `just engines`.
- Produces: `bundle_backend.py`, run as `uv run --no-project scripts/bundle_backend.py [--dest DIR] [--engines DIR] [--target TRIPLE] [--notices-only] [--no-engines]`.
  - **Where it runs:** standard library only, on Python 3.13 or later, which is Debian trixie's `python3` (Task 5 runs it in the image's build stage). `engines` is imported only where it is needed.
  - **`host_target() -> str`:** the `host:` line of `rustc -vV`.
  - **`cargo_metadata(target: str) -> dict`:** `cargo metadata --format-version 1 --locked --filter-platform <target>`.
  - **`build_api(target: str, target_dir: Path) -> Path`:**
    - It runs `cargo build --release --locked -p vt-api --bin vt-api --target <target>` at the repository root.
    - It returns `<target_dir>/<target>/release/vt-api` (with `.exe` for Windows), where `target_dir` is the metadata's `target_directory`.
    - It never builds or copies `vt-fake-engine`.
    - For a `*-windows-msvc` target, it appends `-C target-feature=+crt-static` to the inherited `RUSTFLAGS`. With `--target`, the flag reaches the api, not the build scripts.
  - **`crates(metadata: Mapping[str, Any], package: str = "vt-api") -> list[Crate]`.** `Crate(name: str, version: str, licence: str, authors: list[str], texts: list[tuple[str, str]])`.
    - **Which crates:** those `package` reaches through normal dependencies, following `resolve.nodes[].deps[].dep_kinds` whose `kind` is `null`. Proc macros are included. Build-only and dev-only crates are left out, and so are workspace members (the repository's own MIT code).
    - `packages/unsafe-libyaml` (milestone 3's vendored copy, with its `PATCHES.md`) is excluded from the workspace, so it is not a member: it is third-party code and goes in with its `LICENSE-MIT`.
    - **`licence`:** the crate's `license`, else `"see <license_file>"`.
    - **`texts`, files only:**
      - each file in the crate's folder whose lower-cased name starts with `licen`, `copying` or `notice` (`windows` ships `license-mit`);
      - every file inside a REUSE-style `LICENSES/` folder;
      - its `license_file`.
  - **`check_no_gpl(report: Sequence[tuple[str, str]]) -> None` and `GplFound`** are kept as they are, reading each crate's `licence`.
  - **`write_notices(dest: Path, crates: Sequence[Crate], engines_dir: Path | None) -> None`.** It writes `dest/THIRD-PARTY-NOTICES.txt`, in this order:
    1. llama.cpp's and whisper.cpp's `LICENSE*`, unless `engines_dir` is `None`. A missing one stops the build, as today.
    2. SQLite's text from `scripts/licences/sqlite.txt` ("SQLite (public domain), built into vt-api"), and libyaml's if vendored.
    3. Each crate as `=== <name> <version> (<licence>) ===` with its texts.
       - A crate with no text gets the standard text of each SPDX id in its expression from `scripts/licences/spdx/`, under a `Copyright: <authors>` line.
       - A missing standard text stops the build.

    There is no CPython, OpenSSL or SQLCipher section.
  - **`assemble(dest: Path, binary: Path) -> None`.**
    - It empties `dest` first, so an earlier `python/` goes.
    - It copies the binary as `vt-api` (`vt-api.exe`) with its mode.
    - `dest` then holds exactly the binary and the notices.
  - **`main(argv)`.**
    - `--target` defaults to `host_target()`.
    - `--notices-only` writes the notices for `--target` without building. That checks the Windows notices from Linux, and serves the Docker image.
    - `--no-engines` leaves the engines' licences out, for the Docker image.
    - It prints the backend's size, the number of crates and "no GPL".
  - **`engines.py`:** `ENGINES` is `("llama", "whisper")`, and `--only` names those two.
  - **`apps.yml`'s `desktop-local` job:**
    - **Setup:**
      - `engines.py fetch --only llama`;
      - `setup-rust` caches both workspaces: `workspaces` holds `apps/desktop/src-tauri` and `.`, newline-separated.
    - **Linux package checks:**
      - the `.deb` holds `backend/vt-api`, `backend/THIRD-PARTY-NOTICES.txt` and both engines;
      - no path in it contains `backend/python` or `vt-fake-engine`.
    - **Linux run check.** The extracted package's `vt-api`:
      - is executable;
      - `vt-api openapi "$RUNNER_TEMP/openapi.json"` writes a file equal to `apps/desktop/openapi.json` (`cmp`);
      - started as the app starts it (`env.rs`'s variables with `VT_KEYRING=false`, the package's engines, stdin a pipe held open), it answers `/healthz` within 60 s;
      - after its stdin closes, it exits 0 within 15 s.
    - **Windows checks** on the NSIS-installed app:
      - `backend\vt-api.exe` and both engines are installed;
      - no import name in `vt-api.exe` starts with `VCRUNTIME140` (`Select-String` over the file), so `vcruntime140_1.dll` counts too;
      - `vt-api.exe openapi <file>` exits 0, and its file equals the committed `openapi.json` (`fc.exe /b`);
      - started as the app starts it, it answers `/healthz` within 60 s and exits 0 within 15 s after its stdin closes;
      - the engine checks are kept.

- [ ] **Step 1: The testing agent writes the tests.**
  - **Building:**
    - `test_build_api_builds_only_the_api_binary`: the exact command line, with `--locked`, `--release`, `-p vt-api`, `--bin vt-api` and `--target`;
    - `test_the_binary_comes_from_cargos_target_directory`;
    - `test_windows_builds_link_the_c_runtime_statically`: `+crt-static` for `x86_64-pc-windows-msvc`, not for `x86_64-unknown-linux-gnu`, and an inherited `RUSTFLAGS` kept.
  - **The backend:**
    - `test_the_backend_holds_only_the_api_and_its_notices`, with `vt-fake-engine` beside `vt-api` in the target folder and a `python/` left in `dest`;
    - `test_assemble_keeps_the_exec_bit` (Unix).
  - **The crates:**
    - `test_crates_are_the_apis_normal_dependencies`. The fixture has a dev-only crate, a build-only crate, a crate reached both normally and as a build dependency, and a workspace member.
    - `test_licence_files_are_found_whatever_their_case`: `license-mit`, `LICENSE-BoringSSL`, `COPYING`, `NOTICE`;
    - `test_a_reuse_licenses_folder_is_read_file_by_file`;
    - `test_a_license_file_field_is_read`;
    - `test_a_crate_without_licence_files_gets_the_standard_spdx_text`;
    - `test_a_missing_standard_text_stops_the_bundle`;
    - `test_a_gpl_crate_stops_the_bundle`;
    - the SPDX cases of `check_no_gpl`, kept.
  - **The notices:**
    - `test_write_notices_*`: the engines' licences, a missing engine licence refused, SQLite's text, no CPython, OpenSSL or SQLCipher section;
    - `test_no_engines_leaves_the_engines_out`;
    - `test_main_assembles_from_cargo`, with `subprocess` faked;
    - `test_the_script_needs_only_the_standard_library`, kept;
    - `test_the_script_parses_as_python_3_13`: `ast.parse` with `feature_version=(3, 13)`.
  - **`test_engines.py`:** the `python` pins and their cases go.
- [ ] **Step 2: RED.** Run: `uv run pytest scripts/tests/test_bundle_backend.py scripts/tests/test_engines.py`. Expected: FAIL.
- [ ] **Step 3: Implement** the signatures above and the `apps.yml` steps.
- [ ] **Step 4: GREEN.**
  - Run the same command, then `just check-py` and `uv run pre-commit run zizmor --all-files`. Expected: PASS.
  - Run `uv run --no-project scripts/bundle_backend.py --dest <scratch>/backend` on this Linux laptop. Expected:
    - `<scratch>/backend` lists exactly `THIRD-PARTY-NOTICES.txt` and `vt-api`;
    - the notices hold `unsafe-libyaml` with libyaml's copyright lines, `process-wrap`, `nix`, `ring`'s three texts, `rustls-platform-verifier`, `rustls-native-certs` and SQLite's dedication, and no `webpki-roots`, which only Android links now (Task 1).
  - Run `… --notices-only --target x86_64-pc-windows-msvc --dest <scratch>/win`. Expected: it holds `windows`, `windows-registry`, `windows-native-keyring-store` and `process-wrap`, and no `nix`.
  - Record the backend's size in the ledger. v0.2's was 276 MiB.
- [ ] **Step 5: Audit, then commit** (`test(desktop): the bundle of the Rust api and its notices`, then `build(desktop): bundle the Rust api with its third-party notices, without Python`, then `ci(ci): check the all-in-one installers' Rust api`).

### Task 4: The desktop app starts the Rust api

**Files:**
- Modify:
  - `apps/desktop/src-tauri/src/local/{command.rs,env.rs,logs.rs,mod.rs}`;
  - `apps/desktop/src-tauri/tauri.local.conf.json`: `bundle.windows.nsis.installerHooks`;
  - the root `Cargo.toml`: `[profile.dev.package.sha2] opt-level = 3`;
  - `justfile`: `desktop-local`;
  - `.github/workflows/apps.yml`: the install over v0.2.0.
- Create: `apps/desktop/src-tauri/windows/hooks.nsh`
- Test: `apps/desktop/src-tauri/src/local/tests/{command.rs,env.rs,logs.rs}`

**Interfaces:**
- Consumes: Task 3's backend layout.
- Produces:
  - **`command::bundled(resource_dir: &Path, work_dir: &Path) -> ApiCommand`** gives:
    - `program`: `<resources>/backend/vt-api` (`vt-api.exe` on Windows);
    - `args`: none;
    - `current_dir`: `work_dir`.
  - **`command::from_repository(repo: &Path, work_dir: &Path, configured: Option<PathBuf>) -> ApiCommand`** gives `configured`, else `<repo>/target/debug/vt-api` (`.exe` on Windows), with no arguments.
    - `mod.rs` passes `VT_DEV_API_BIN`, which `just desktop-local` sets from `cargo metadata` after `cargo build -p vt-api --locked`.
    - It is a `VT_*` variable, so `foreign_variables` keeps it from the api.
  - **`command::foreign_variables`** is unchanged.
  - **`env::api_environment`** loses `PYTHONUTF8` and `PYTHONDONTWRITEBYTECODE`, which nothing reads now (ruling). The other variables keep their order.
  - **`logs::spawn_failure(program: &Path, error: &std::io::Error) -> String`.** `mod.rs`'s start failure shows it.
    - A missing program (`NotFound`), and on Windows raw errors 225 (`ERROR_VIRUS_INFECTED`) and 226 (`ERROR_VIRUS_DELETED`), give: "The api is missing or was blocked ({program}). An antivirus may have quarantined it: restore it from the antivirus's quarantine, or reinstall voice-tutor."
    - Any other error keeps today's "The api could not start ({program}): {error}."
  - **What stays:** the lifeline, port, health check, restart policy, logs, `START_TIMEOUT` and `STOP_GRACE` (15 s; Task 2 makes the api fit it). `mod.rs` drops its CPython wording.
  - **`hooks.nsh`:** `!macro NSIS_HOOK_POSTINSTALL` with `RMDir /r "$INSTDIR\backend\python"`, the 276 MiB v0.2 leaves when the new build is installed over it. An MSI major upgrade removes v0.2's files by itself.
  - **The `sha2` opt-level** (ruling): debug builds check multi-GB downloads with SHA-256. Cost if wrong: a slightly longer first debug build.
  - **`apps.yml`'s Windows leg.** It installs v0.2.0's NSIS setup from the v0.2.0 release silently, then this build's over it. Expected: `backend\python` is gone, and the installed `vt-api.exe` answers `/healthz`.

- [ ] **Step 1: The testing agent writes the tests:**
  - **`command.rs`:**
    - `the_bundled_api_on_linux_is_backend_vt_api`;
    - `the_bundled_api_on_windows_is_backend_vt_api_exe`;
    - `the_bundled_api_takes_no_arguments`;
    - `the_bundled_api_runs_in_the_work_folder`, kept;
    - `the_debug_api_is_the_repositorys_debug_build`;
    - `the_debug_api_is_the_configured_binary_when_given`.
  - **`env.rs`:** `the_api_environment_names_no_python_variable`, with the full list of the variables left, in order.
  - **`logs.rs`:**
    - `a_missing_api_names_the_antivirus`;
    - `a_blocked_api_on_windows_names_the_antivirus` (`#[cfg(windows)]`, raw errors 225 and 226);
    - `other_start_failures_keep_their_text`.

  The `-I -X utf8 -B` cases and the `uv run` case go.
- [ ] **Step 2: RED.** Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --all-features --locked local::`. Expected: FAIL.
- [ ] **Step 3: Implement**, including the recipe, the hook and the `apps.yml` step.
- [ ] **Step 4: GREEN.**
  - **The crate:** `just check-rust && just test-rust`. Expected: PASS, coverage ≥ 97 %.
  - **The type-check for Windows:** `cargo clippy --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets --all-features --locked --target x86_64-pc-windows-msvc -- -D warnings`, with the stand-in C tools. If tauri-build's resource step cannot run on Linux, record that the Windows leg waits for the first CI run (milestone 1's ruling).
  - **The installers:** `just bundle-local` on this laptop, then Task 3's Linux run check's commands against the built `.deb` (`dpkg-deb -x`, or `rpm2cpio` for the `.rpm`). Expected: as in `apps.yml`. Record the installer sizes in the ledger.
  - **The workflow:** `uv run pre-commit run zizmor --all-files`. Expected: clean.
- [ ] **Step 5: Audit, then commit** (`test(desktop): the app starts the bundled vt-api, and names an antivirus that blocked it`, then `feat(desktop): start the Rust api in place of the bundled Python`, then `ci(ci): install the all-in-one app over v0.2.0 on Windows`).

### Task 5: The api image is built from the Rust binary

**Files:**
- Modify:
  - `services/api/Dockerfile`, rewritten;
  - `.dockerignore`: `target`, `**/target`, `.engines`;
  - `compose.yaml`: the api's `develop.watch`;
  - `.github/workflows/ci.yml`: the `docker` job;
  - `.github/dependabot.yml`: the `docker` ecosystem ignores the `rust` image, which `rust-toolchain.toml`'s bumps move by hand. The Dockerfile says so beside the `FROM`;
  - `justfile`: `test-image`;
  - the root `pyproject.toml`: the marker `image`, which `addopts` leaves out.
- Test:
  - `scripts/tests/test_api_image.py`;
  - `services/api/tests/unit/test_stt_gpu_start.py` moves to `scripts/tests/test_stt_gpu_start.py`. It tests `docker/stt-gpu/start.sh`, and moves with the Docker work, as milestone 4 noted. Its path to the script follows.

**Interfaces:**
- Consumes: the root workspace, `apps/desktop/openapi.json` (which `vt-api` embeds with `include_str!`), the UI build, Task 3's `--notices-only --no-engines`, and Task 1's platform verifier.
- Produces:
  - **The build stage** runs `FROM --platform=$BUILDPLATFORM rust:1.99.1-slim-trixie`. It cross-compiles for `$TARGETPLATFORM`:
    - `amd64` is `x86_64-unknown-linux-gnu`, and `arm64` is `aarch64-unknown-linux-gnu`;
    - an arm64 build adds the target with `rustup target add aarch64-unknown-linux-gnu`, and uses the cross gcc for ring and SQLite (`CC_…`, `AR_…`, `CARGO_TARGET_…_LINKER`), so it never compiles Rust under QEMU (ruling).
    - It runs `cargo build --release --locked -p vt-api --bin vt-api --target <triple>`, with BuildKit cache mounts for the registry and `target/`.
    - It then runs `python3 scripts/bundle_backend.py --notices-only --no-engines --target <triple> --dest /out` with apt's `python3`.
    - It sees only what those two read:
      - the workspace manifests and `Cargo.lock`;
      - the members' sources and `services/api/migrations`;
      - the source of the `[[bin]]` the manifest names (`vt-fake-engine`'s);
      - `apps/desktop/openapi.json`;
      - `scripts/bundle_backend.py`, `scripts/engines.py` and `scripts/licences/`.
    - It does not copy `rust-toolchain.toml`, whose components are for development.
  - **The UI stage** is today's, on `$BUILDPLATFORM`.
  - **The runtime stage** is `debian:trixie-20261123-slim` with `tzdata` and `ca-certificates` (the platform verifier reads the system bundle).
    - The notices go to `/usr/share/doc/voice-tutor/THIRD-PARTY-NOTICES.txt`.
    - It keeps today's setup:
      - user `app`, uid 1000, and `/data` owned by it;
      - `VT_HOST=0.0.0.0`, `VT_PORT=8080`, `VT_UI_DIR=/app/ui`;
      - `EXPOSE 8080`, and `CMD ["vt-api"]` with the binary at `/usr/local/bin/vt-api`.
  - **`HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --start-interval=2s --retries=3`.** It uses bash's `/dev/tcp` on `127.0.0.1:${VT_PORT}`: a `GET /healthz` with `Host: 127.0.0.1` and `Connection: close`, healthy on a `200` status line (ruling: no curl, and no new `vt-api` subcommand).
  - **Image names and tags** don't change. `release.yml` keeps `platforms: linux/amd64,linux/arm64`, with its QEMU step.
  - **`compose.yaml`:** the api's watch rebuilds on:
    - `services/api/src`, `services/api/migrations` and `services/api/Cargo.toml`;
    - `packages`, `Cargo.toml` and `Cargo.lock`;
    - `apps/desktop/openapi.json`, `apps/desktop/src` and `pnpm-lock.yaml`.

    `uv.lock` leaves the api's list. Services, profiles and variables are unchanged.
  - **`just test-image`** runs `uv run pytest -m image scripts/tests/test_api_image.py`. `VT_TEST_IMAGE` names an image already built; without it, the test builds `services/api/Dockerfile` as `voice-tutor-api:test`.
  - **CI's `docker` job,** on release pull requests and pushes. It sets up QEMU with `docker/setup-qemu-action`, at `release.yml`'s pinned SHA, then runs three builds sharing one gha cache scope:
    1. `linux/amd64,linux/arm64`, not loaded: the multi-platform build;
    2. `linux/arm64`, loaded as `voice-tutor-api:ci-arm64`, then `docker run --rm --platform linux/arm64 voice-tutor-api:ci-arm64 vt-api openapi /dev/null` under QEMU;
    3. `linux/amd64`, loaded as `voice-tutor-api:ci`, then `VT_TEST_IMAGE=voice-tutor-api:ci just test-image`, with `setup-python`.

- [ ] **Step 1: The testing agent writes the tests.** Each is `@pytest.mark.image`, runs a container, and always removes it.
  - **The bind-mounted `/data`:** a temporary folder, `chmod 0777`, because a GitHub runner's uid 1001 owns it and the container's uid 1000 must write there.
  - **The tests:**
    - `test_the_image_answers_healthz_with_the_release_version`: `{"status":"ok","service":"api","version":<python3 scripts/version.py check>}`;
    - `test_the_image_serves_the_built_ui`: `GET /` is the built `index.html`;
    - `test_the_image_reports_itself_healthy`: `docker inspect`'s health is `healthy` within 30 s;
    - `test_the_image_runs_as_uid_1000_and_keeps_its_files_in_data`: `voice-tutor.db` and `secret.key` (mode 0600) in the mounted folder, owned by uid 1000;
    - `test_a_time_zone_name_is_known`: with `TZ=Europe/Paris`, `date +%Z` in the container prints `CET` or `CEST`;
    - `test_a_v02_database_in_data_is_moved_aside`. Setup: random bytes are written at `voice-tutor.db` from inside a container running as uid 1000. Expected: they become `voice-tutor.db.sqlcipher-v0.2`, byte for byte and keeping their owner, beside a new SQLite file;
    - `test_docker_stop_ends_the_api_cleanly`: `docker stop -t 20` gives exit code 0 within 20 s, and the log holds "Application shutdown complete." before "Finished server process [1]";
    - `test_the_image_carries_no_python`: `command -v python3` fails in the container;
    - `test_the_image_carries_its_third_party_notices`: `/usr/share/doc/voice-tutor/THIRD-PARTY-NOTICES.txt` names `ring`, `rustls` and `unsafe-libyaml` and holds SQLite's dedication, with no `llama.cpp` section;
    - `test_a_private_ca_from_ssl_cert_file_is_trusted`. Setup: a TLS server on the host with Task 1's fixtures, the container on the host network, and the provider at `https://127.0.0.1:<port>/v1`. Expected: the model list fails without `SSL_CERT_FILE`, and answers with the CA mounted and `SSL_CERT_FILE` pointing at it.

  The testing agent also moves `test_stt_gpu_start.py`.
- [ ] **Step 2: RED.** Run: `uv run pytest -m image scripts/tests/test_api_image.py`. Expected: a collection error, because the marker `image` is not registered yet (pytest's strict mode) and `just test-image` does not exist. That is the RED.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.**
  - Run `just test-image`, `uv run pytest scripts/tests/test_stt_gpu_start.py`, `docker compose --profile "*" config --quiet` and `docker compose build api pron`. Expected: PASS.
  - If the `trivy` command is installed, `trivy fs --config trivy.yaml services/api/Dockerfile` is also clean: the user, the healthcheck and the pinned images.
  - Run `docker buildx build --platform linux/arm64 -f services/api/Dockerfile .` and the arm64 smoke run if this laptop has QEMU; otherwise record that CI's release-PR `docker` job does both.
  - Run `uv run pre-commit run zizmor --all-files`. Expected: clean.
  - Record the image's size beside the Python image's in the ledger.
- [ ] **Step 5: Audit, then commit** (`test(docker): the api image`, then `build(docker): the api image from the Rust binary`, then `ci(ci): build both platforms, run arm64 under QEMU and test the api image`).

### Task 6: The end-to-end flows run on the Rust api

**Files:**
- Modify (the testing agent's):
  - `apps/desktop/e2e/{stack.ts,global-setup.ts,learning-folder.spec.ts,model-per-task.spec.ts,wiremock.ts}`;
  - `apps/desktop/package.json` (`yaml`) with `pnpm-lock.yaml`.
- Create (the testing agent's): `apps/desktop/e2e/folder-snapshot.ts`
- Modify (the implementer's):
  - `justfile`: `e2e` runs `cargo build -p vt-api --locked` before the UI build;
  - `.github/workflows/ci.yml`: the `e2e` job;
  - the api's source, for whatever the flows find.

**Interfaces:**
- Consumes: milestone 3's `VT_E2E_API_BIN` in `stack.ts`, and `adapters/sql/database.rs`'s move-aside warning ("The settings database … is from voice-tutor 0.2 (SQLCipher) …").
- Produces:
  - **`stack.ts`:**
    - **The binary.** `export function apiBinary(): string` is `VT_E2E_API_BIN`, else `<target_directory>/debug/vt-api` (with `.exe` on Windows). `target_directory` comes from one `cargo metadata --no-deps --format-version 1`. `export function targetDirectory(): string` is exported for Task 7.
    - **Starting it.** `startApi(env, cwd, logFile)` spawns it with no arguments. A missing binary fails at once with "run `just e2e`, which builds it".
    - **What goes:**
      - the `uv run python -m vt_api` start, and `PYTHON_KEYRING_BACKEND`. The Python api stays in the tree until Task 12, but the flows no longer start it (ruling);
      - `seedV0003Database` and `V0003Provider`.
    - **`export async function seedV02Database(env: NodeJS.ProcessEnv): Promise<Buffer>`** writes 8192 random bytes at `VT_DATABASE_URL`'s path, a stand-in for a SQLCipher file, and returns them (ruling).
  - **`folder-snapshot.ts`:** `export async function snapshot(folder: string): Promise<Folder>`. It keeps `folder_snapshot.py`'s contract, read independently of the api's code, as an editor would:
    - **Files:** sorted relative paths with `/`. A file whose own name starts with `.` is left out, so `.tutor/state.json` stays. A missing folder is `{}`.
    - **Text:** UTF-8, with replacement characters.
    - **`.md` files:**
      - The fence is found on Python's `splitlines(keepends=True)` breaks: `\r\n`, `\n`, `\r`, `\v`, `\f`, `\x1c`–`\x1e`, `\x85`, U+2028 and U+2029.
      - `meta` is read with `yaml`'s `parse` in the YAML 1.1 schema, adjusted to read as PyYAML's `safe_load`:
        - only `timestamp` is dropped, so dates stay their text, as `_iso` printed them; `intTime` and `floatTime` stay;
        - the booleans follow PyYAML's resolver: `yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF`. yaml 2.9.1 also reads `y`, `Y`, `n` and `N`, which PyYAML keeps as strings.
      - A YAML error or a value that is not a mapping is `null`. `body` is everything after the closing fence.
    - **`.json` files:** `json` is `JSON.parse`, else `null`.
  - **`model-per-task.spec.ts`:** the upgrade flow becomes `a v0.2 database is moved aside and the settings start fresh`.

- [ ] **Step 1: The testing agent writes the end-to-end changes:**
  - **The harness:** `stack.ts` and `folder-snapshot.ts` as above. `learning-folder.spec.ts` reads the folder with `snapshot()`. Comments that named Python modules name the Rust ones (`services/api/src/teacher/prompts.rs` in `wiremock.ts`).
  - **The upgrade flow.** Setup: `seedV02Database` runs and a plain `my-notes.md` is written in `VT_NOTES_DIR` before the api starts. Expected:
    - Settings lists only the environment's provider, and Practice uses it;
    - `<db>.sqlcipher-v0.2` holds the seeded bytes, and `<db>` starts with `SQLite format 3\0`;
    - the api log carries the warning once;
    - `my-notes.md` is unchanged;
    - after the api is restarted on the same folder, there is no `<db>.sqlcipher-v0.2.1`, and the log has no second warning.
- [ ] **Step 2: Run the flows.** Run: `cargo build -p vt-api --locked && just e2e`. Expected: the results, recorded in the ledger. Each failure is a RED for Step 3, with a test added in `services/api/tests` where the api's own tests missed it.
- [ ] **Step 3: Implement** whatever the flows find, plus the recipe and the `e2e` job: `setup-just` and `setup-rust` (`workspaces: .`, `tauri-libraries: "false"`, `cache-key: e2e`) replace `setup-python`.
- [ ] **Step 4: GREEN.** Run: `just e2e` and `just check-ui`. Expected: every spec passes.
- [ ] **Step 5: Audit, then commit** (`test(desktop): the end-to-end flows on the Rust api`, then `fix(api): …` for any fix, then `ci(ci): the end-to-end flows on the Rust api`).

### Task 7: The local-mode flows run on the Rust api

**Files:**
- Modify (the testing agent's):
  - `apps/desktop/e2e/local/{local-api.ts,hf-mirror.ts,global-setup.local.ts}`;
  - `services/api/tests/fake_engine/fake_engine.rs`: the `catalog` mode.
- Create (the testing agent's): `apps/desktop/e2e/local/hub-mirror.ts`, `services/api/tests/fake_engine_catalog.rs`
- Modify (the implementer's):
  - `justfile`: `e2e-local` runs `cargo build -p vt-api --locked` first;
  - `.github/workflows/ci.yml`: the `e2e-local` job;
  - the api's source, for whatever the flows find.

**Interfaces:**
- Consumes:
  - Task 6's `apiBinary()` and `targetDirectory()`;
  - milestone 4's `VT_E2E_API_BIN` in `local-api.ts`, `vt-fake-engine` and `engines_support`'s model cache layout;
  - `vt_api::domain::speech::{DEFAULT_GPU_MODEL, KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE, LOCAL_VOICE}` and `vt_api::domain::local_models::LOCAL_CHAT`.
- Produces:
  - **`local-api.ts`:** `startLocalApi` spawns `apiBinary()` with no arguments, in its own process group as today, with the same environment less every `PYTHON*` variable. The `uv run` start goes. The stop timeout stays Task 2's 15 s.
  - **`VT_FAKE_ENGINE=catalog vt-fake-engine`** prints one JSON line and exits 0:

    ```json
    {"recognition": "<DEFAULT_GPU_MODEL>", "voice": {"model_id": "<LOCAL_VOICE.model_id>", "files": ["<KOKORO_MODEL_FILE>", "<KOKORO_MMPROJ_FILE>"]}, "chat": ["<each LOCAL_CHAT model id, in order>"]}
    ```

    The flows thus follow the api's own catalog, as `vt_api.domain` let them (ruling).
  - **`hf-mirror.ts`** keeps `prepareMirrorFolder(folder, logFile): Promise<string[]>` and `startHfMirror(folder, logFile): Promise<HfMirror>`.
    - **The catalog** comes from `VT_E2E_FAKE_ENGINE_BIN`, else `<targetDirectory()>/debug/vt-fake-engine` (with `.exe` on Windows).
    - **The test models** are the same `PINS`, fetched with `fetch` from `https://huggingface.co/<repo>/resolve/<revision>/<file>` into `testModelsDir`, in `engines_support`'s layout, so one download serves both suites.
      - A download is written to `<file>.part` and renamed when complete.
      - It is checked against the answer's `X-Linked-Etag` when that is a 64-hex SHA-256.
      - No token is sent.
    - **The mirror** is served in the Playwright runner's own process by `hub-mirror.ts`, not by a child process.
  - **`hub-mirror.ts`:** `export async function startHubMirror(folder: string, log: (line: string) => void): Promise<{ url: string; stop: () => Promise<void> }>`. It serves `hub_mirror.py`'s script mode on `127.0.0.1`, on a free port. It serves `<org>/<name>/<file>` under `<folder>` as repository `<org>/<name>`, and logs every request with its `Range`:
    - **Repository info:** `GET /api/models/{org}/{name}`, with or without `?blobs=true`, and `GET /api/models/{org}/{name}/revision/{rev}` answer `id`, `sha` and `siblings`, each with `rfilename`, `size`, `blobId` and `lfs {sha256, size}`.
    - **Files:** `HEAD` and `GET /{org}/{name}/resolve/{rev}/{file}`.
      - Headers: `X-Repo-Commit`, `ETag` and `X-Linked-Etag` (the quoted SHA-256), `X-Linked-Size`, `Content-Length` and `Accept-Ranges: bytes`.
      - `Range: bytes=N-` and `bytes=N-M` give a 206 with `Content-Range`.
    - **Revisions:** `{rev}` is `main` or the folder's commit, a SHA-1 of its sorted listing. Anything else is a 404 with the Hub's `X-Error-Code` (`RepoNotFound`, `RevisionNotFound` or `EntryNotFound`).
    - **Hashes:** each file's SHA-256 is computed once at the start, within the current 180 s.

- [ ] **Step 1: The testing agent writes the changes:**
  - the harness as above;
  - the `catalog` mode;
  - `fake_engine_catalog.rs`, which runs the binary and compares its line with the constants.
- [ ] **Step 2: Run the flows.** Run: `cargo test -p vt-api --locked --test fake_engine_catalog`, then `cargo build -p vt-api --locked && just e2e-local`. Expected: the results, recorded in the ledger. Each failure is a RED for Step 3.
- [ ] **Step 3: Implement** whatever the flows find, plus the recipe and the `e2e-local` job.
  - `setup-just` and `setup-rust` (`workspaces: .`, `tauri-libraries: "false"`) replace `setup-python`.
  - `just engines` runs `uv run --no-project`, so the job adds `astral-sh/setup-uv` at the pinned SHA and version that `setup-python` uses.
  - The cache key keeps hashing `engines.toml` and `hf-mirror.ts`.
- [ ] **Step 4: GREEN.** Run: `just e2e-local` and `just check-ui`. Expected: `first-run.spec.ts` and `settings.spec.ts` pass.
- [ ] **Step 5: Audit, then commit** (`test(desktop): the local-mode flows on the Rust api`, then `fix(api): …` for any fix, then `ci(ci): the local-mode flows on the Rust api`).

### Task 8: The measurements, Python against Rust

**Files:**
- Create: `scripts/measure_api.py`
- Modify: `justfile` (`measure *args`, in the `quality` group), the root `pyproject.toml` (the marker `measure`, which `addopts` leaves out)
- Test: `scripts/tests/test_measure_api.py`

**Interfaces:**
- Consumes: both apis, on this laptop. This must run before Task 12.
- Produces:
  - **The command:** `uv run scripts/measure_api.py --api NAME=COMMAND [--api …] [--baseline FILE.json …] [--rounds 3] [--starts 10] [--turns 20] [--out DIR]`.
    - **Order.** The apis alternate in rounds: P, R, P, R, P, R for `--rounds 3`. Each round runs `--starts / --rounds` measured starts and one conversation per api, and the samples are pooled per api.
    - **Output.** Each api's results go to `DIR/NAME.json`. A Markdown table with one column per api (baselines included) is printed on stdout.
    - **The recipe.** `just measure *args` runs `cargo build --release -p vt-api --locked`, then the script with `--api rust=<target_directory>/release/vt-api` and the recipe's arguments.
    - **After Task 12** Python is measured only from a worktree at the commit before Task 12, with `--api "python=.venv/bin/python -m vt_api"`. See "Before Task 12".
  - **One database per api.** For each api, an unmeasured warm-up start creates the database, the master key and Python's bytecode. Every measured start reopens them. No measured start pays for SQLCipher's creation or Alembic's five revisions.
  - **The api's environment:** `api_environment(port: int, work_dir: Path, fakes_url: str, inherited: Mapping[str, str]) -> dict[str, str]`.
    - It is `stack.ts`'s environment, with every model server at the fakes.
    - It carries `VT_KEYRING=false`, `VT_LOG_LEVEL=INFO`, and none of the caller's `VT_*`.
  - **`FakeProviders`:** a `ThreadingHTTPServer` on `127.0.0.1` with a `url` and `events: list[tuple[str, int]]` (an event name and `time.perf_counter_ns()`). The script sets `sys.setswitchinterval(1e-4)`, so the fakes' threads answer promptly. It answers only what `apps/desktop/e2e/wiremock.ts`'s stubs answer for a spoken conversation:
    - the model lists, with the chat, STT and TTS defaults;
    - the chat:
      - A request with `stream: true` gets server-sent events.
      - The conversation prompt is told from the corrections prompt by `wiremock.ts`'s `PROMPT_PHRASE`.
      - The reply is three fixed sentences, each chunk flushed 20 ms apart. The event `first_sentence` is recorded after the chunk that ends the first sentence is flushed.
      - The corrections get a fixed "no mistakes" answer.
    - `/audio/speech`: 0.5 s of PCM at 24 kHz, in 4 chunks, at once.

    Every request records its event on arrival. Anything else is a 404, with a line on stderr.
  - **`harness_floor_ms() -> Summary`:** the harness's own resolution. It is the time from a fake flushing a chunk to a client socket in the same process reading it, over 200 tries. It is reported beside the results.
  - **`rss_kib(status: str) -> tuple[int, int]`** returns `VmRSS` and `VmHWM` from `/proc/<pid>/status`.
  - **`summary(values: Sequence[float]) -> Summary(median, q1, q3, low, high, n)`.**
  - **`markdown(results: Mapping[str, Results]) -> str`.**
  - **`Results`** (JSON):
    - `start_s`: the time from spawn to the first 200 on `/healthz`, polled every 10 ms;
    - `idle_rss_kib`: `VmRSS` 10 s after `/healthz`, for each start;
    - `conversation_peak_rss_kib` (sampled every 50 ms) and `conversation_hwm_kib`, over each conversation of `--turns` text turns;
    - `to_first_token_request_ms` and `sentence_to_first_audio_ms`, per turn after one warm-up turn per conversation. These are the spec's two measures, on the script's own clock:
      - the first runs from sending `input.text` to the fake chat receiving the conversation request;
      - the second runs from the `first_sentence` event to the first binary frame on the socket;
    - `machine`:
      - the CPU model, threads, kernel, `rustc -V`, the Python version and `git rev-parse HEAD`;
      - the power profile (`powerprofilesctl get`), whether on AC (`/sys/class/power_supply/*/online`), the CPU governor, and `/proc/loadavg` before and after.

    The session is the UI's spoken one: `{"type":"session.start","v":1,"topic":null,"speak":true}`. A turn ends when `assistant.text.done`, `assistant.audio.done` and the correction have all arrived.
  - **Where the apis come from** (ruling): Python from the development venv (`.venv/bin/python -m vt_api`), Rust from the release build that the installers ship.

- [ ] **Step 1: The testing agent writes the tests:**
  - `test_rss_is_read_from_proc_status`;
  - `test_summary_gives_the_median_quartiles_and_range`, with odd and even counts;
  - `test_the_table_puts_each_api_and_baseline_in_a_column`;
  - `test_the_api_gets_no_inherited_vt_variable`;
  - `test_the_apis_alternate_in_rounds`;
  - `test_measured_starts_reopen_the_warm_up_database`;
  - `test_the_fake_chat_streams_the_reply_and_records_its_times`, through a plain HTTP client;
  - `test_the_fake_answers_corrections_without_streaming`;
  - `test_an_unexpected_request_is_a_404_reported`;
  - `test_a_short_run_against_the_rust_api`: `@pytest.mark.measure`, so neither the default run nor pre-push reaches it with a stale binary. It runs `--rounds 1 --starts 1 --turns 2` against a freshly built `vt-api`, and checks every field is filled.
- [ ] **Step 2: RED.** Run: `uv run pytest scripts/tests/test_measure_api.py`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.**
  - Run the same command, `cargo build --release -p vt-api --locked && uv run pytest -m measure scripts/tests/test_measure_api.py`, and `just check-py`. Expected: PASS.
  - **The run.** On this laptop, the maintainer's, on AC power with no other build or test running, the executor runs `just measure --api "python=.venv/bin/python -m vt_api" --out .superpowers/sdd/2026-12-12-rust-api-m5-switch-over/measurements`.
    - It records the table and the `machine` block in the ledger, and keeps `python.json` as the baseline for later Rust runs.
    - The user may run it again on an idle machine before opening the pull request.
  - **The stop rule.** For either per-turn measure, the Rust median may be longer than Python's by more than `max(IQR, 1 ms)`, taking the larger of the two apis' IQRs. That is the spec's anti-goal "slower turns": stop and report to the user before Task 9. A smaller difference is noise, and is reported as such.
- [ ] **Step 5: Audit, then commit** (`test(api): the measurement script`, then `chore(api): measure the Python and Rust apis against the same fake providers`).

### Task 9: The listening check, ported

**Files:**
- Create (the testing agent's): `services/api/tests/voice_check.rs`
- Modify (the implementer's): `justfile` (`voice-check reference=""`, in the `dev` group)

**Interfaces:**
- Consumes:
  - `engines_support`'s binaries and Kokoro's test files (milestone 4);
  - `vt_api::domain::engines::{executable, llama_argv, llama_env, router_preset, RouterModel}`;
  - `vt_api::domain::speech::{KOKORO_ALIAS, KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE, LOCAL_VOICE, LOCAL_VOICE_SPEED_FACTOR}`;
  - the default `VT_TTS_SPEED` from the api's `config.rs` defaults.
- Produces:
  - **`voice_check.rs`:** a port of `scripts/voice_check.py`, `#[ignore = "the listening check: just voice-check"]`. It reads the api's own constants, so the check and the app cannot drift apart. It keeps the script's behaviour:
    - **The sentences:** the eight `SENTENCES`, copied verbatim, with voice `af_heart`.
    - **The engine:**
      - the pinned `llama-server` starts as the app starts it: the router preset naming Kokoro `kokoro`, a new key in its environment (`llama_env`), on `127.0.0.1`, with none of the caller's `LLAMA_*`;
      - the waits are `START_TIMEOUT_S = 120` and `SPEECH_TIMEOUT_S = 300`;
      - `llama-server` is always stopped.
    - **The requests:** each sentence is asked for as the api asks, at the default speed times `LOCAL_VOICE_SPEED_FACTOR`, as PCM16 at 24 kHz.
    - **The output** goes to `VT_VOICE_CHECK_OUT` (default `<target_directory>/voice-check`):
      - each sentence as `NN.wav`;
      - `llama-server.log`;
      - `compare.html`, the same page as `compare_html`, beside the WAVs of `VT_VOICE_CHECK_REFERENCE` when it is set (read before this run overwrites them).
    - **The models** come from `VT_VOICE_CHECK_MODELS`, a Hugging Face cache such as the app's models folder, else `engines_support`'s test models. The errors are the script's: no Kokoro in the cache, and a snapshot missing one of the two files.
    - **The report:** it prints the total length, which the speed factor calibrates to match Speaches' 40.3 s at speed 0.95.
    - **Assertions:** eight non-empty WAVs, and a page with eight rows.
  - **`just voice-check reference=""`** runs `just engines`, then `cargo test -p vt-api --locked --test voice_check -- --ignored --nocapture`, with `VT_VOICE_CHECK_REFERENCE={{ reference }}`.
  - **`scripts/voice_check.py` and its test** stay until Task 12 deletes them. The docs point at `just voice-check` (Task 11).

- [ ] **Step 1: The testing agent writes `voice_check.rs`.**
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --locked --test voice_check -- --ignored`. Expected: FAIL (`just voice-check` is missing; a name the test needs is not public).
- [ ] **Step 3: Implement** the recipe, and make public any constant or function the port needs.
- [ ] **Step 4: GREEN.** Run: `just voice-check`. Expected: eight WAVs, the page and the total length, which is recorded in the ledger beside `voice_check.py`'s total on the same engines.
- [ ] **Step 5: Audit, then commit** (`test(api): the listening check in Rust`, then `build(api): just voice-check`).

### Task 10: The release version and the development recipes follow the Rust api

**Files:**
- Modify:
  - `scripts/version.py`;
  - `justfile`: `bump`, `types` and `dev-api`;
  - `.github/workflows/ci.yml`: the `ui` job;
  - `.github/dependabot.yml`;
  - `trivy.yaml`: `skip-dirs` gains `target`;
  - both `Cargo.lock`s, for `pin-project-lite` (Step 3b).
- Test: `scripts/tests/test_version.py` (new)

**Interfaces:**
- Produces:
  - **`version.py`.** `PACKAGES` is the root `Cargo.toml` (its `[workspace.package]` version, which `vt-api` and its crates inherit), `apps/desktop/src-tauri/Cargo.toml` and `services/pron/pyproject.toml`.
    - `read()` takes `workspace.package`, then `package`, then `project`.
    - `bump` replaces the first `^version = ` line, which leaves `rust-version` alone.
    - Today `just bump` leaves `vt-api` at 0.2.0, and the api's `/healthz` reports that version.
  - **`just bump`** also runs `cargo update --workspace --offline` at the root.
  - **`just types`** is `pnpm --filter @voice-tutor/desktop types` alone. The committed `openapi.json` is the source (milestone 1's contract-first ruling), and `vt-api openapi` writes the same bytes.
  - **The `ui` job:** `setup-just` replaces `setup-python`. The diff check of `openapi.json` and `src/generated` stays.
  - **`just dev-api host="127.0.0.1"`:** `cargo run -p vt-api --locked`, with the recipe's variables plus `VT_HOST={{ host }}` and `VT_PORT=8080`. There is no auto-reload; a change needs a restart (ruling).
  - **Dependabot:** the `cargo` ecosystem covers `/` as well as `/apps/desktop/src-tauri`.
  - **`pin-project-lite`** moves from 0.2.16 (root lock) and 0.2.17 (Tauri lock), both yanked, to 0.2.19, once 0.2.19 (2026-12-02) is two weeks old on 2026-12-16. This is milestone 1's ruling.

- [ ] **Step 1: The testing agent writes `test_version.py`**, over a temporary copy of the manifests:
  - `test_check_reads_the_rust_workspace_version`;
  - `test_check_names_the_rust_workspace_when_it_is_behind`;
  - `test_bump_sets_every_package_including_the_rust_workspace`;
  - `test_bump_leaves_rust_version_alone`;
  - `test_the_python_api_packages_are_not_checked`.
- [ ] **Step 2: RED.** Run: `uv run pytest scripts/tests/test_version.py`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 3b: `pin-project-lite`.** On or after 2026-12-16, run `cargo update -p pin-project-lite --precise 0.2.19` in both workspaces, then `cargo deny --locked check` and both crates' tests. Before that date, it goes on Task 13's maintainer list.
- [ ] **Step 4: GREEN.**
  - Run the same command and `python3 scripts/version.py check`. Expected: PASS and `0.2.0`.
  - Run `just types && git diff --exit-code apps/desktop/openapi.json apps/desktop/src/generated`. Expected: regenerating changes nothing. The byte-identical gate against `develop` is Task 12's.
  - Run `just dev-api`. Expected: it answers `/healthz` on :8080. Then stop it.
  - Run `uv run pre-commit run zizmor --all-files`. Expected: clean.
- [ ] **Step 5: Audit, then commit** (`test(release): the version of the Rust workspace`, then `build(release): the release version and the development recipes follow the Rust api`, then `ci(ci): generated types without Python, and dependency updates for the Rust api`, then `chore(deps): pin-project-lite 0.2.19` if Step 3b ran).

### Task 11: The docs describe the Rust api

**Files:**
- Modify:
  - `README.md`, `CONTRIBUTING.md`, `SECURITY.md`;
  - `docs/{architecture,development,configuration,roadmap,hardware}.md`;
  - `.github/README.md`, `.env.example`;
  - `services/api/README.md`, `packages/contracts/README.md`.
- Test: `scripts/tests/test_docs.py` (new)

**Interfaces:**
- Consumes: Tasks 1–10, and the measurements (Task 8). The docs describe the state Task 12 leaves: no Python api, and its recipes and jobs renamed or gone.
- Produces:
  - **`architecture.md`:**
    - **Text:**
      - the components table (axum);
      - the repository layout: the Rust crates and their layers, `scripts/bundle_backend.py`, `measure_api.py` and `tests/voice_check.rs`;
      - Persistence: SQLite with API keys sealed per column, no whole-file encryption, and v0.2's file moved aside;
      - Distribution.
    - **ADRs:**
      - a new ADR 17, "The api in Rust", with its why, the approaches considered and the measurements' link;
      - it states the trust store (Task 1) and the separate Tauri workspace (Global Constraints) as deviations from the spec;
      - ADRs 2, 5 and 16 are amended where they name FastAPI, SQLCipher or the bundled CPython.
  - **`development.md`:**
    - **Tools:** the toolchain table (a Rust api column), and adding dependencies (`cargo add -p vt-api` with an exact pin and the two-week rule).
    - **Conventions:** the code conventions for the api (layers by module, no inline `#[cfg(test)]`, `unsafe` only in `vt-os` and `vt-libyaml-events`, `pystr` for Python string rules).
    - **Tests:** the testing strategy and coverage (the api's 95 % of lines).
    - **Building:** the bundle paragraph (notices from `cargo metadata`, the static C runtime on Windows).
    - **Recipes:** `just measure`, `just test-image` and `just voice-check`. The voice check's paragraph and the manual checklist's listening step point at `just voice-check`.
    - **The manual checklist gains two steps:**
      - install v0.2.0's `.exe` and `.msi`, set them up, then install the new build over each. Expected: the settings are moved aside once, the notes kept, and no `backend\python` is left;
      - a run on a Windows VM with Defender's real-time protection on.
  - **`configuration.md`:**
    - "api (`services/api/src/config.rs`)";
    - Encryption: keys sealed per column, the master key's sources, the v0.2 upgrade note, and the way back: restore `<db>.sqlcipher-v0.2` over the new file before reinstalling 0.2;
    - Network: `SSL_CERT_FILE` and `SSL_CERT_DIR` on Linux and in Docker, the Windows certificate store, and the proxy variables, then Windows' system proxy;
    - every variable keeps its meaning, default and validation.
  - **`roadmap.md`:**
    - **A done phase, "The api in Rust (2026-12)":** what changed, Task 8's measurement table, and the installer and image sizes from Tasks 3–5.
    - **A new phase, "Android app with the backend inside" (project 2),** from the spec's introduction: Kokoro and a small recognizer on the phone, conversation through an API key or another backend, and its own design after this merge. It notes the platform verifier's JNI start (Task 1) and the workspace merge (Global Constraints) as its first steps.
  - **`README.md`:**
    - Requirements and toolchain, running locally (`just dev-api` with `cargo run`);
    - the api's own docs: the line "API docs at /docs" (`README.md:199`) goes, because the Rust api serves `/openapi.json` and no `/docs` (milestone 1's Task 8 ruling);
    - "Desktop app and installers": no Python inside;
    - Commands, project layout, Credits and Results;
    - **Troubleshooting entries:**
      - "Settings are empty after updating from 0.2", with the way back;
      - "The app says the api is missing or was blocked" (antivirus);
      - "A provider fails behind a company proxy or an antivirus that inspects HTTPS".
  - **`SECURITY.md`:** the change of encryption at rest. Settings are no longer encrypted whole; API keys stay sealed per column with the master key.
  - **`.github/README.md`:** the hooks-vs-CI table, without import-linter or the Python api's jobs.
  - **`services/api/README.md` and `packages/contracts/README.md`:** each describes its Rust crate.

- [ ] **Step 1: The testing agent writes `test_docs.py`.** It covers the files above and leaves `docs/superpowers/**` alone, since plans and specs are history:
  - `test_every_relative_link_resolves`: the file, and a `#anchor` by GitHub's heading slugs;
  - `test_every_just_recipe_named_exists`, against the justfile's recipe lines;
  - `test_no_doc_names_the_python_api`. The patterns are `src/vt_api`, `vt_api.`, `vt_contracts.`, `python -m vt_api`, `vt-api-openapi`, `import-linter`, `lint-imports`, `alembic`, `sqlcipher3`, `uvicorn --factory vt_api` and `voice_check.py`;
  - `test_no_doc_promises_api_docs_at_docs`: no `/docs` route named.
- [ ] **Step 2: RED.** Run: `uv run pytest scripts/tests/test_docs.py`. Expected: FAIL.
- [ ] **Step 3: Implement** the docs.
- [ ] **Step 4: GREEN.** Run the same command, and `uv run pre-commit run --all-files`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(docs): links, recipes and the Python api in the docs`, then `docs(docs): the api in Rust, and the Android project on the roadmap`).

### Before Task 12: the milestone's review and fix pass

These are "After the milestone" steps 1–2, moved here so that the review sees Python still in place.
1. **The review.** A final whole-branch review of milestone 5's range so far (Tasks 1–11), by a fresh reviewer on the most capable model.
2. **One fix pass.**
3. **The Python worktree.**
   - `git worktree add ../voice-tutor-m5-python HEAD`, the commit before Task 12, then `uv sync --all-packages --locked` and `cargo build --release -p vt-api --locked` there.
   - Its path and commit are named in the ledger. Task 13's re-measure and any later Python run use it. It is removed after the pull request is merged.

### Task 12: The Python api is removed

**Files:**
- Delete, by the testing agent:
  - `services/api/tests/{conftest.py,unit/,integration/,engines/}`;
  - the Python files of `services/api/tests/containers/`. `containers/notebook_stubs/` stays where the Rust container tests read it;
  - `services/api/tests/{folder_snapshot.py,v0003_db.py,hub_mirror.py,local_fakes.py}`;
  - `services/api/tests/golden/record_*.py` and `packages/contracts/tests/golden/record_*.py`. The golden JSON files stay (ruling);
  - `services/api/tests/secret_box.rs`'s `rust_sealed_values_open_in_python` (`#[ignore]`, it runs the `.venv`'s Python with `record_sealed.py`), with its `python()` helper;
  - any other Rust test that runs the `.venv`'s Python. `grep -rn "\.venv" services/api/tests packages/contracts/tests` finds them;
  - `packages/contracts/tests/{conftest.py,test_*.py}`;
  - `scripts/tests/test_voice_check.py`.
- Create, by the testing agent: `services/api/tests/golden/README.md` and `packages/contracts/tests/golden/README.md`. Each names the commit that still holds the recorders (the Python worktree's) and how to read one back (`git show <commit>:<path>`).
- Delete, by the implementer:
  - `services/api/src/vt_api/` and `services/api/pyproject.toml`;
  - `packages/contracts/src/vt_contracts/` and `packages/contracts/pyproject.toml`;
  - `scripts/voice_check.py`, which Task 9 replaced.
- Create: `services/pron/src/vt_pron/health.py`
- Modify:
  - **pron:** `services/pron/src/vt_pron/app.py`, `services/pron/pyproject.toml`, `services/pron/Dockerfile`;
  - **Python configuration:** the root `pyproject.toml` with `uv.lock`;
  - **Recipes and hooks:** `justfile`, `.pre-commit-config.yaml`;
  - **CI:** `.github/workflows/ci.yml`, `.github/actions/setup-python/action.yml` (its comment), `codecov.yml`;
  - **Compose:** `compose.yaml`, pron's watch list.
- Test:
  - `services/pron/tests/test_app.py`;
  - `scripts/tests/conftest.py`, simplified: no `services/api/tests/engines` package is left to collide with;
  - `scripts/tests/test_workspace.py` (new).

**Interfaces:**
- Produces:
  - **`vt_pron.health.HealthResponse`**, frozen, with `extra="forbid"`: `status: Literal["ok"]`, `service: Literal["pron"]` and `version: str`. The wire answer is unchanged. pron's `pyproject.toml` drops `vt-contracts` and its `tool.uv.sources`.
  - **The root `pyproject.toml`:**
    - **Workspace and lint:** `[tool.uv.workspace] members = ["services/pron"]`. Ruff's `src` and isort's `known-first-party` name only pron.
    - **pytest:** `testpaths` are `services/pron/tests` and `scripts/tests`. Markers keep `image` and `measure`, and drop `containers`, `ollama` and `engines`.
    - **Coverage:** `source = ["vt_pron"]`, with `fail_under = 97` kept.
    - **`[tool.importlinter]`** goes (ruling).
    - **The dev group** keeps only what pron's tests, the scripts' tests, the hooks and `measure_api.py` import: `httpx2`, `pytest`, `pytest-cov`, `mypy`, `ruff`, `pre-commit` and `websockets`.
      - No remaining test is async, so `pytest-asyncio` goes with its `asyncio_mode` and `asyncio_default_fixture_loop_scope` settings.
      - `hypothesis`, `import-linter`, `testcontainers` and `types-pyyaml` go too.
  - **`justfile`:**
    - `check-py`: `mypy services/pron/src services/pron/tests` and `mypy scripts`, with no `lint-imports`;
    - `test-containers`: the Rust container tests alone;
    - `test-ollama`: `cargo test -p vt-api --locked --test containers_ollama -- --ignored`;
    - `test-engines`: milestone 4's `test-engines-rs`, renamed. `check-api-rs` and `test-api-rs` keep their names (ruling);
    - `test-fast`: `pytest -q` now covers pron and the scripts.
  - **`.pre-commit-config.yaml`:**
    - mypy runs over `services/pron/src` and `scripts`;
    - import-linter goes;
    - pytest's `files` are `^(services/pron|scripts)/`;
    - the api hooks' `files` (`cargo-fmt-api`, `clippy-api`, `cargo-test-api`) cover every crate under `packages/` and `apps/desktop/openapi.json`.
  - **`ci.yml`:**
    - **`python`:** it is named "Python (pron, scripts) · ruff, mypy, pytest ≥97%".
    - **`containers` and `ollama`** go: the `api-rs` job runs the Rust container tests and Ollama (ruling).
    - **`engines` and `engines-windows`:** they run only the Rust steps, with `setup-rust`. They keep `uv` for `engines.py`. Their cache key hashes `engines.toml` and `services/api/tests/engines_support/mod.rs`.
    - **`ci-ok`'s `needs`** follow.
  - **`codecov.yml`:**
    - the `python` flag covers `services/pron/`, and a new `api-rs` flag covers `services/api/` and `packages/`;
    - the `api-rs` flag's project and patch targets are 95 %, the api's floor. The others keep 97 %.
  - **`services/pron/Dockerfile`:** it binds and copies no other member's `pyproject.toml`.

- [ ] **Step 1: The testing agent:**
  - rewrites `test_app.py` to import `vt_pron.health`;
  - writes `test_workspace.py`'s `test_the_python_workspace_is_pron`: the members are `["services/pron"]`, and `importlib.util.find_spec("vt_api")` and `find_spec("vt_contracts")` are `None`;
  - deletes the files listed above, and writes the two golden READMEs.
- [ ] **Step 2: RED.** Run: `uv run pytest services/pron/tests scripts/tests/test_workspace.py`. Expected: FAIL (`No module named 'vt_pron.health'`; `vt_api` found).
- [ ] **Step 3: Implement**, deleting the sources and manifests, then `uv lock`.
- [ ] **Step 4: GREEN.** Every gate, on this laptop:
  - **Python and the guards:**
    - `uv sync --all-packages --locked` and `uv lock --check`;
    - `just check && just test`: Python ≥ 97 %, UI ≥ 97 %, desktop ≥ 97 %, api ≥ 95 % of lines (spec goal 10);
    - `cargo deny --locked check bans`, `cargo test -p vt-api --locked --test c_dependencies`, the Android library build and the Windows type-check.
  - **Containers, engines and the flows:**
    - `just test-containers`, `just test-engines`, `just e2e`, `just e2e-local` and `just test-image`;
    - the flows once against the release build, as the installers ship it: `cargo build --release -p vt-api --locked && VT_E2E_API_BIN=<target_directory>/release/vt-api just e2e`.
  - **Hooks and Docker:**
    - `uv run pre-commit run --all-files` and `uv run pre-commit run --all-files --hook-stage pre-push`;
    - `docker compose --profile "*" config --quiet`.
  - **The UI's contract** (spec goal 2): `git diff --exit-code develop -- apps/desktop/src/generated/api.d.ts`. Expected: no difference, or only those listed in the ledger with their reasons, which Task 13 carries.
  - **No reference left:**
    - `git grep -nE "python -m vt_api|from vt_api|import vt_api|uv run.*vt_api|vt-api-openapi|lint-imports|voice_check\.py" -- ':!docs/superpowers' ':!apps/desktop/openapi.json' ':!apps/desktop/src/generated'` prints nothing. `openapi.json` and `api.d.ts` keep the schema title `vt_contracts.audio`, because they must stay byte-identical;
    - a match in a Rust comment is reworded to name the file in git history;
    - Task 11's `test_docs.py` still passes.

  Expected: all pass.
- [ ] **Step 5: Audit, then commit** (`test(pron): its own health model, and the Python api's tests removed`, then `refactor(pron): its own health model`, then `chore(api): remove the Python api and its contracts`, then `ci(ci): the Python jobs keep pron and the scripts`).

### Task 13: The pull request's description

This task runs after Task 12's audit and the Execution record ("After the milestone").

**Files:**
- Create, in the ledger folder, which git ignores:
  - `.superpowers/sdd/2026-12-12-rust-api-m5-switch-over/pr-checklist.md` (the testing agent's);
  - `.superpowers/sdd/2026-12-12-rust-api-m5-switch-over/pr-description.md`;
  - `pr-comment.md`, only if the description passes GitHub's 65,536-character limit.

**Interfaces:**
- Consumes:
  - the Execution records of milestones 1–5, and the ledger;
  - Task 8's measurements, and the Python worktree;
  - `git diff develop...HEAD`.
- Produces:
  - **The title:** `feat(api): the api in Rust`.
  - **The body,** into `develop`, in this order:
    1. **Summary:** what changed, and project 2 next.
    2. **Goals 1–12,** each with its evidence: the command and its result. The deviations from the spec are marked:
       - the separate Tauri workspace (Global Constraints);
       - the trust store, which supersedes "the same Mozilla roots as certifi" (Task 1).
    3. **The measurements.**
       - These are Task 8's table, with its `machine` block and the harness's floor.
       - If any commit after Task 8 touched `services/api/src`, Rust is measured again with `--baseline …/measurements/python.json`, and both runs are shown.
       - The installer and image sizes are included.
    4. **`openapi.json` and `api.d.ts`:**
       - `git diff develop...HEAD -- apps/desktop/openapi.json apps/desktop/src/generated/api.d.ts`;
       - every difference left, with its reason, or "none".
    5. **Rulings:** every ruling of milestones 1–5, one line each, grouped by milestone and task. Each line gives what was decided and its cost if wrong, and links its Execution record for the why.
    6. **Python quirks kept for parity.**
    7. **Bugs found in Python on the way:** every ruling and note where Python crashed, raised, let an exception escape or answered 500, and milestone 1's quirks "listed for the PR's bug list".
    8. **Deferred minors and notes for later.**
    9. **The upgrade note for the release:**
       - a v0.2 database is moved aside, and providers, keys and voices must be entered again; notes are untouched;
       - the way back to 0.2.
    10. **Left for the maintainer:**
        - **Rulings made without waiting,** at the maintainer's request, to confirm or reverse:
          - the platform trust store and the system proxy (Task 1);
          - the 14 s and 19 s shutdown deadlines (Task 2);
          - the separate Tauri workspace (Global Constraints);
          - the listening check as an ignored Rust test (Task 9);
          - the measurement's noise rule (Task 8);
          - the PR's length split.
        - **Pushing,** and opening this pull request.
        - **`gh workflow run ci.yml --ref feat/rust-api`.** It runs what no run has yet: the Windows legs (milestone 1's ruling), the Docker builds and tests with arm64, the release-PR-only jobs, Ollama, and Task 1's registry cases.
        - **`gh workflow run apps.yml --ref feat/rust-api`,** with the install over v0.2.0, then the manual checklist on the installed builds, the Defender VM included.
        - **`pin-project-lite` 0.2.19,** if Task 10's Step 3b could not run yet.
  - The body ends with `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.
  - **The length:** if the body passes 65,536 characters, sections 5–8 move whole into `pr-comment.md`, which the user posts as the first comment (ruling).

- [ ] **Step 1: The testing agent writes `pr-checklist.md`** from the five Execution records:
  - every ruling, quirk, Python crash, deferred minor and note, as a line each with its milestone and task, and the count per milestone;
  - the twelve goals, and the maintainer items above.
- [ ] **Step 2: RED.** The description does not exist. Each checklist item is unmatched.
- [ ] **Step 3: Write the description.** If section 3's rule asks for it, first run `just measure --baseline .superpowers/sdd/2026-12-12-rust-api-m5-switch-over/measurements/python.json --out .superpowers/sdd/2026-12-12-rust-api-m5-switch-over/measurements/after`.
- [ ] **Step 4: GREEN.** The testing agent checks:
  - every checklist item has its line;
  - `wc -m` is at most 65,536 for each file;
  - `gitleaks detect --no-git --source .superpowers/sdd/2026-12-12-rust-api-m5-switch-over` finds nothing.
- [ ] **Step 5: Audit.** There is no commit: the folder is git-ignored. The files go to the user.

## After the milestone

1. **Before Task 12:** the final review and the fix pass, as "Before Task 12" sets out.
2. **After Task 12's audit:** the Execution record, appended here in milestones 1–4's form, with Task 12's own audit.
3. Task 13.
4. **The hand-off to the user.** The user pushes the branch and opens the pull request into `develop` with Task 13's files. Before that, the user may:
   - re-run the measurements on an idle laptop: Rust with `--baseline …/python.json`, and Python from the worktree;
   - run the two workflows and the manual checklist, as Task 13's section 10 lists.
5. **After the merge:**
   - the Python worktree is removed;
   - project 2's design, the Android app with the backend inside, informed by the spike.
