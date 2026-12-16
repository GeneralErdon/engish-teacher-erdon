# The api in Rust, milestone 4 (Local mode): Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** the Rust `vt-api` runs the all-in-one app's local mode the way the Python api does:
- it starts, watches, restarts and stops `llama-server` (the router: the tutor's voice and the local chat models) and `whisper-server` (recognition);
- it reports the computer's hardware and recommends a chat model;
- it runs the first-run setup, and the local chat models' downloads and uninstalls;
- it serves `/v1/system`, `/v1/setup` and `/v1/llm/local-models/*` in local mode only.

**Architecture:** new modules, following the Python layers:
- **Pure rules:** `domain/{engines,local_models,recommend}.rs`.
- **Ports:** `ports/engines.rs` (`ProcessLauncher`, `EngineProcess`, `HealthProbe`, `Engines`) and `ports/system.rs` (`SystemProbe`), so that project 2 can plug in Android's own.
- **Adapters:** `adapters/{local_processes,system_probe}.rs`, on process-wrap as the Tauri crate uses it. Every engine is forked by one long-lived spawner thread.
- **OS calls that need `unsafe`:** a small crate, `packages/os` (`vt-os`). It holds the engines' parent-death signal on Linux and Windows' memory status.
- **Services:** `services/{engines,system,local_models,setup}.rs`.
- **Routes:** `http/local.rs`.
- **Wiring:** `container.rs`'s local wiring (`container.py`'s `_local`).

Milestone 2's speech adapters, its `HfModelFiles` with `resume`, `downloads::{reserve, release, busy}`, and `SpeechService`'s local mode are wired here. `SpeechService::close` changes so that closing the app keeps a resumable partial. The engines stay separate programs, as the spec requires.

**Tech Stack:** milestones 1–3's stack. This milestone adds process-wrap 10.0.1 (the Tauri crate's pin), nix 0.31.4, windows 0.62.2 and tokio's `process` feature, plus sysinfo 0.39.6 for tests only.

**Spec:** `docs/superpowers/specs/2026-12-10-rust-api-design.md` (milestone 4), and the all-in-one app's `docs/superpowers/specs/2026-12-03-desktop-all-in-one-design.md`. Milestones 1–3's plans, milestone 1's Execution record, and milestone 2's ledger (`.superpowers/sdd/2026-12-11-rust-api-m2-conversation/progress.md`) hold the rulings this plan builds on.

## Scope amendment (2026-12-11, the maintainer)

Approved after milestone 3, to finish sooner. It overrides the constraints below where they disagree:

- **Parity only where the app can observe it.** That covers the routes and the JSON the desktop UI reads, the engines' command lines, environment and preset file, the files local mode writes and reads back, the processes' lifetimes, and Python's constants (restarts, timeouts, margins).
- **Python-library quirks may differ.** Examples are pydantic's exact message for a body the app never sends, or a repr nobody reads.
  - A golden is recorded from Python only for output the app or an engine reads.
  - An audit finding that only such a quirk would show is ledgered as a ruling, not fixed.
- **No real users yet.** Nothing written by the Python api has to be migrated.
- **Builds.** Each commit is checked with tests, Linux clippy and `cargo deny check bans`. The Windows clippy type-check and the Android library build run once, at the milestone's end (`verify.sh <commit> <name> full`), not before each commit.
- **Unchanged:** the testing agent writes and audits every test, and the per-task loop stays as written.

## Global Constraints

- **Everything in milestones 1–3's Global Constraints holds:**
  - **Two roles.** A testing agent writes and audits every test and edits only test files (`tests/**`, goldens, e2e). The implementer writes only implementation code.
  - **The per-task loop:** tests, then `unimplemented!()` signatures, RED, GREEN, the audit, fixes, and finally a `test(...)` commit followed by a `feat(...)` commit.
  - **No inline `#[cfg(test)]`.**
  - **Python's behaviour**, with goldens recorded from Python where output must match exactly.
  - **Dependencies.** Exact pins under the two-week rule. C comes only from `ring` and `libsqlite3-sys`.
  - **Lints.** `unsafe_code = "forbid"`, and clippy pedantic with `-D warnings`.
  - **Commits.** Conventional Commits, each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - **Secrets** never appear in logs, `Debug`, errors, panics or engine command lines. The router's key goes to the router only, through its environment. `llama_env` keeps it in a plain `String`, so nothing that holds it derives `Debug`.
  - **No panics on input.** The embedded build aborts on panic, so nothing relies on `catch_unwind`.
  - **Logs from spawned work** carry the subscriber (`.with_current_subscriber()`, and the caller's dispatcher in blocking closures).
  - **The process:**
    - `rustfmt --edition 2024` on touched implementation files only;
    - `.pre-commit-config.yaml` stashed around commits, and commits made from milestone 2's clean worktree script;
    - the Windows clippy type-check with the stand-in C tools before each `feat` commit;
    - every new module registered in `lib.rs` or its `mod.rs`, and every new route in `http/openapi.rs`'s `ROUTES`.
- **New dependencies**, all released on or before 2026-11-28 and pinned exactly:

  | Pin | Release | Why |
  |---|---|---|
  | `process-wrap = { version = "=10.0.1", default-features = false, features = ["tokio1", "job-object", "creation-flags", "kill-on-drop"] }` | 2026-09-23 | the engines' processes, at the Tauri crate's pin. 10.0.2 and 11.0.0 (2026-11-24) are also eligible; one version across both crates is the choice (ruling) |
  | `nix = { version = "=0.31.4", features = ["process", "signal", "feature"] }` (Unix only) | 2026-11-17 | what process-wrap already locks. `prctl` (Linux only in nix), `getppid`, `kill` and `sysconf` are safe calls in it |
  | `windows = "=0.62.2"` (Windows only) | 2025-10-06 | the version process-wrap uses: `CREATE_NO_WINDOW`, and `GlobalMemoryStatusEx` in `vt-os` |
  | `sysinfo = "=0.39.6"` (dev-dependency) | 2026-07-09 | tests only: finding a process and its descendants on Windows, where there is no `/proc`. MIT, pure Rust |

  - **Features added to existing pins:** tokio's `process`, and `io-util` if milestone 2 has not added it already.
  - **No hardware crate in the api.** Python read `/proc/meminfo`, asked `llama-server --list-devices` for the GPUs, and called `GlobalMemoryStatusEx`; this plan does the same with what is already in the tree (ruling). sysinfo stays a test tool.
  - **Guards:** `cargo deny check bans`, `tests/c_dependencies.rs` and the Android lib build stay green after each addition.
  - **Notices:** process-wrap, nix and windows are MIT or Apache-2.0, and go on milestone 5's notices list ("After the milestone").
- **Unsafe code.** Only `packages/os` (`vt-os`) holds `unsafe`, as milestone 3's `vt-libyaml-events` does: `std`'s `CommandExt::pre_exec` is an `unsafe fn`, and so is every Win32 call.
  - Its manifest depends on process-wrap and tokio, on nix (Unix), and on windows with the features `Win32_System_SystemInformation` and `Win32_System_Threading`.
  - Its `[lints]` copy the workspace's, with `unsafe_code = "deny"`.
  - Its two modules are `#![allow(unsafe_code)]`, with a `// SAFETY:` comment on each block.
  - `vt-api` keeps `forbid`.
- **One thread forks every engine.** On Linux, `PR_SET_PDEATHSIG` fires when the *thread* that forked the child ends, not the process.
  - tokio's blocking threads end after 10 s idle, so an engine forked inside `spawn_blocking` or `block_in_place` would be killed about 10 s later.
  - **The rule:** every `CommandWrap::spawn` of an engine or a probe runs on the launcher's one long-lived spawner thread, which has entered the runtime's handle. Disk preparation may use `spawn_blocking`; the spawn itself never does.
- **No new hosts.** The engines listen on `127.0.0.1` only, on free ports chosen once. Every client that talks to them is built without a proxy (Task 11's table). Downloads go only to Hugging Face, as milestone 2 ruled.
- **Windows.** Every child process the api starts has `CREATE_NO_WINDOW`, and joins a kill-on-close job.
- **macOS** is a non-goal: there the death signal is a no-op.
- **The real engines.** Tests that run the pinned `llama-server` and `whisper-server` are `#[ignore = "needs the pinned engines"]`. They run through `just test-engines-rs` and CI's engines jobs. When a binary is missing, a test returns at once and prints the file it looked for; under `CI` it fails instead, as Python's skip did.
- **Fake engines.** Tests that need a program to start use `vt-fake-engine`, a `[[bin]]` of `vt-api` from the testing agent's `tests/fake_engine/fake_engine.rs`. The file is not named `main.rs`, so Cargo does not also discover it as a test target.
  - It links the `vt_api` library, so it can also stand in for an api that starts engines.
  - Its modes are chosen by an environment variable (`VT_FAKE_ENGINE`), because its arguments are the engine's.
  - A `[[bin]]` cannot use dev-dependencies, so its router mode serves HTTP with axum, a normal dependency.
  - Python started Python scripts as fake engines; a Rust test binary cannot be one, because libtest refuses an engine's arguments (ruling).
- **Python's constants, kept exactly:**
  - **Restarts:** `BACKOFF_S = [1, 2, 4, 8, 16, 30]`, `GIVE_UP_FAILURES = 5`, `GIVE_UP_WINDOW_S = 600`.
  - **Starting:** `START_TIMEOUT_S = 120`, `HEALTH_POLL_S = 0.25`, `HEALTH_TIMEOUT_S = 2`.
  - **Stopping:** `STOP_GRACE_S = 5`, polled every 0.1 s.
  - **Files:** `ENGINE_LOG_MAX_BYTES = 5 MiB`, `PRESET_FILE = "models.ini"`, `--models-max 2`.
  - **The probe:** `LIST_DEVICES_TIMEOUT_S = 10`.
  - **Models and disk:** `MARGIN_MB = 1536`, and setup's 10 % to spare (`× 1.1`).
- **Where local mode keeps its files**, as `_local` does:
  - the data folder is `VT_SPEECH_MODELS_DIR`'s parent;
  - `run/` holds `models.ini` and `home/` (the engines' `llama-cache` and `config`);
  - the engines' logs are `router.log` and `recognition.log` in `VT_LOG_DIR`, else the data folder's `logs/`.
- **Milestone 3 names.** Milestone 3 was not yet executed when this plan was written. This plan relies on these of its names:
  - `build_container_with(settings, Overrides { … })`, which this milestone extends;
  - `Resources` and its `close`;
  - `RunningApi::shutdown`'s steps;
  - `Container.notebook`;
  - `pystr::splitlines`.

  Use the names milestone 3 lands, and record any rename in the ledger.

## Review Focus

1. **An engine whose starting thread ends.** An engine started from a short-lived thread: a `spawn_blocking` closure, or a blocking thread tokio retires after 10 s idle.
   - Expected: the engine runs on; only the api's death ends it.
   - *(Task 4: `an_engine_outlives_the_thread_that_started_it`. It starts the engine inside `spawn_blocking` on a runtime with `thread_keep_alive(100 ms)`, waits 1 s, and checks that the engine still runs.)*
2. **A Windows router that crashes while its model instances live.** The router dies, and the instances it started are still in its job.
   - Expected: the supervisor sees the router's exit at once and restarts it; it never waits for the instances to end.
   - *(Task 4: `a_router_whose_children_live_on_is_seen_to_exit` (Windows, `vt-fake-engine` with a child of its own). Task 13: `a_crashed_router_with_loaded_instances_restarts_on_windows` (real engines).)*
3. **The app closed during a Settings → Voice download.**
   - Expected: the partial file is kept, and the download continues at the next launch, as the all-in-one spec says. Only the learner's Cancel removes it.
   - *(Task 11: `closing_keeps_a_settings_download_partial`.)*
4. **A hung `--list-devices`, abandoned or orphaned.** A `/v1/system` request dropped while the probe waits, or the api killed meanwhile.
   - Expected: the hung `llama-server` is gone in both cases.
   - *(Task 5: `a_dropped_gpus_call_leaves_no_process`, and `a_killed_api_leaves_no_list_devices_process` through the stand-in api.)*
5. **`close()` racing an engine start on several threads.**
   - Expected: after `close()`, no engine runs and none starts, whatever `ensure`, `models_changed` or a restart was doing; a dropped api leaves no engine either.
   - *(Task 7: `close_racing_ensure_models_changed_and_restarts`, on 4 threads × 200 rounds. Task 12: `a_dropped_api_leaves_no_engine`.)*
6. **A preset file that cannot be written** (a full disk, a read-only data folder).
   - Expected: at the api's start, the start stops with the reason, as Python's did; on a model change, the running router is kept and the change is retried at the next one.
   - *(Task 6: `an_unwritable_preset_stops_the_start`. Task 7: `an_unwritable_preset_keeps_the_running_router`.)*

---

### Task 1: `SetupChoice` validates as pydantic does

**Files:**
- Modify: `packages/contracts/src/local.rs`
- Test: `packages/contracts/tests/local_validation.rs`, `packages/contracts/tests/golden/{record_local.py,local.json}`

**Interfaces:**
- Consumes: `validate::{FromJson, Fields, literal, nullable}` (milestone 1).
- Produces: `impl FromJson for SetupChoice`:
  - `chat` is required, `"local"` or `"api"`;
  - `tier` is `"small"`, `"medium"` or `"large"`, and defaults to `null`;
  - extra fields are refused.

  A local choice without a tier passes here; the service refuses it (Task 9).

- [ ] **Step 1: The testing agent writes the tests.** It translates the validation cases of `packages/contracts/tests/test_local.py` and `test_local_setup.py`, against a golden recorded with pydantic: missing and wrong `chat`, wrong and `null` `tier`, extra fields, and a body that is not an object.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-contracts --test local_validation`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(contracts): …`, `feat(contracts): the first-run choice validated as pydantic does`).

### Task 2: Local mode's rules: the engines, the local chat models and the recommendation

**Files:**
- Create: `services/api/src/domain/{engines.rs,local_models.rs,recommend.rs}`
- Test: `services/api/tests/local_domain.rs`, translating `test_domain_engines.py`, `test_domain_uma.py`, `test_domain_local_models.py` and `test_recommend.py`; and `services/api/tests/golden/{record_local_domain.py,local_domain.json}`

**Interfaces:**
- Consumes: `split_model_id` (milestone 2); `pystr::splitlines` (milestone 3); `vt_contracts::python::repr`; `GpuInfo`, `ChatRecommendation`, `LocalTier`, `EngineName` (contracts).
- Produces:
  - **`domain::engines`:**
    - **Constants:** `BACKOFF_S`, `GIVE_UP_FAILURES`, `GIVE_UP_WINDOW_S` and `START_TIMEOUT_S` (Global Constraints).
    - **Restarts:** `backoff_s(failures: u32) -> f64`, and `FailureWindow` with `record(now: f64)`, `given_up(now: f64) -> bool` and `reset()`, in seconds.
    - **`pub enum EngineBinary { Llama, Whisper }`**, and **`executable(engines_dir: &Path, engine: EngineBinary, windows: bool) -> PathBuf`:** `<dir>/llama/llama-server[.exe]` and `<dir>/whisper/whisper-server[.exe]`.
    - **The preset:**
      - `RouterModel { alias, model: PathBuf, mmproj: Option<PathBuf>, ctx_size: Option<u32> }`;
      - `PresetPathError(String)`;
      - `router_preset(&[RouterModel]) -> Result<String, PresetPathError>`, with `version = 1`, one section per alias, and Python's two messages verbatim, quoting with Python's `repr`: a path holding `;`, `#`, `\r` or `\n` ("… Move the app's data folder to another path."), and a blank, leading-blank, `[]:*`-holding or repeated alias ("The router cannot serve a model named '…'.").
    - **Command lines:**
      - `llama_argv(binary, port, preset, models_max = 2) -> Vec<OsString>`, and `llama_env(key) -> Vec<(String, String)>` (`LLAMA_API_KEY`);
      - `whisper_argv(binary, port, model: &Path) -> Vec<OsString>`, with `--request-path /v1 --inference-path /audio/transcriptions -m <model>`.
    - **GPUs:**
      - `GpuDevice { name, total_mb: i64, free_mb: i64, device_id }`. Equality ignores `device_id`, as Python's `compare=False` does.
      - `parse_devices(text) -> Vec<GpuDevice>`, a full match of each line, split with `pystr::splitlines`;
      - `parse_uma(text) -> HashMap<String, bool>`;
      - `is_integrated(&GpuDevice, ram_total_mb) -> bool`. It uses checked arithmetic, and an overflow of `total_mb * 2` reads as integrated, as Python's unbounded integers would.

      Digits are ASCII only: an engine prints no other (ruling). A number past `i64` skips its line.
  - **`domain::local_models`:**
    - `MARGIN_MB = 1536`;
    - `LocalChatEntry { key, tier, model_id, alias, label, approx_mb }`;
    - `LOCAL_CHAT`: the three Gemma 3 tiers, copied verbatim;
    - `local_chat_entry(key)`, and `chat_single_file_repos() -> BTreeSet<String>`.
  - **`domain::recommend::recommend(gpus: &[GpuInfo], tiers: &[LocalChatEntry]) -> ChatRecommendation`.** An integrated GPU is capped at the medium tier. With no GPU that fits, the answer is `api` with the `small` tier.

- [ ] **Step 1: The testing agent writes the tests.** It translates the four files, with a golden of `router_preset`, `llama_argv` and `whisper_argv` over paths with spaces, accents, backslashes and the refused characters, and of `parse_devices` and `parse_uma` over the pinned b12556's recorded output. It adds:
  - device lines with a number one past `i64`, and a `total_mb` whose double overflows;
  - `recommend` cases: no GPU, an integrated GPU of 23,699 MiB in 32 GB, and a 16 GB discrete card.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_domain`. Expected: FAIL.
- [ ] **Step 3: Implement.** The device regexes are copied from `domain/engines.py`, with `\s` spelled as milestone 2 spells it.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): local mode's rules: the router's preset, the engines' command lines and the recommendation`).

### Task 3: The engines' ports, the spawner thread, the launcher and the health probe

**Files:**
- Create: `packages/os/{Cargo.toml,src/lib.rs}` (crate `vt-os`, empty modules for Task 4); `services/api/src/ports/{engines.rs,system.rs}`; `services/api/src/adapters/local_processes.rs`
- Modify:
  - the root `Cargo.toml` (the member);
  - `services/api/Cargo.toml`: `vt-os`, `process-wrap`, `nix` (Unix), `windows` (Windows), tokio's `process`, and `[[bin]] name = "vt-fake-engine", path = "tests/fake_engine/fake_engine.rs", test = false, doc = false`.
- Test: `services/api/tests/local_processes.rs`, and `services/api/tests/fake_engine/fake_engine.rs`, the testing agent's fake engine. They translate `test_local_processes.py`'s:
  - starting and logs (lines 177-500);
  - environment (501-560);
  - the health probe (782-846).

**Interfaces:**
- Consumes: `http_client::without_redirects` (milestone 2).
- Produces:
  - **`ports::engines`:**
    - `#[async_trait] pub trait EngineProcess: Send + Sync`, with:
      - `fn pid(&self) -> u32`;
      - `async fn wait(&self) -> i64`, which any number of callers may await. It gives the exit status as Python's `returncode`: the code; minus the signal number when a Unix process was killed by a signal; and the unsigned `DWORD` on Windows (ruling).
      - `fn terminate(&self)` and `fn kill(&self)`, which do nothing once it has exited.

      Dropping the last `Arc<dyn EngineProcess>` aborts its waiter, which kills the process (`KillOnDrop`).
    - `#[async_trait] pub trait ProcessLauncher: Send + Sync { async fn start(&self, argv: &[OsString], log_file: &Path, env: &[(String, String)], cwd: Option<&Path>) -> Result<Arc<dyn EngineProcess>, LaunchError>; }`. `LaunchError`'s `Display` is Python's `str(OSError)`:
      - **Unix:** `[Errno N] <strerror>: '<program>'`. A working folder that does not exist is checked before the spawn and named instead of the program, as Python's `chdir` failure was.
      - **Windows:** `[WinError N] <message>`, with the message's trailing dots and white space removed, as CPython removes them.
    - `#[async_trait] pub trait HealthProbe: Send + Sync { async fn healthy(&self, url: &str, key: Option<&str>) -> bool; }`, which never fails.
  - **`ports::system`:** `#[async_trait] pub trait SystemProbe: Send + Sync`, with:
    - `async fn gpus(&self) -> Vec<GpuInfo>`, which never fails;
    - `fn ram_mb(&self) -> (i64, i64)`;
    - `fn disk_free_mb(&self, path: &Path) -> io::Result<i64>`. The last two are blocking: the services call them on `spawn_blocking`.
  - **`adapters::local_processes`:**
    - **`free_port() -> io::Result<u16>`:** binds `127.0.0.1:0`, reads the port, and lets it go.
    - **`Spawner::new(handle: tokio::runtime::Handle) -> Arc<Spawner>`:** one long-lived thread that has entered `handle`. `spawn(&self, CommandWrap) -> io::Result<Box<dyn ChildWrapper>>` sends the command there and awaits the child. The thread ends when the `Spawner` is dropped.
    - **`SubprocessLauncher::new(spawner, home: Option<PathBuf>)`**, and `with_environment(spawner, home, environment: Vec<(OsString, OsString)>)` for tests. The test seam stands for `monkeypatch.setenv`, which a Rust test cannot do in-process. Each start:
      - prepares the disk on `spawn_blocking`: creates the log's folder, and renames a log larger than `ENGINE_LOG_MAX_BYTES` to `<name>.1`;
      - appends stdout and stderr to the log, and gives no stdin;
      - passes the api's environment without any variable whose upper-cased name starts with `LLAMA_`;
      - with `home`, makes `home/llama-cache` and `home/config` and sets `LLAMA_CACHE` and `XDG_CONFIG_HOME` to them, plus `APPDATA` on Windows;
      - adds `env` last;
      - forks through the `Spawner`, never from `spawn_blocking`.

      A waiter task owns the child and publishes its status. Terminate is `SIGTERM` on Unix; on Windows, terminate and kill end the process's job (Task 4).
    - **`HttpHealthProbe::new(reqwest::Client)`:** `GET`, with `Authorization: Bearer <key>` when given and a `HEALTH_TIMEOUT_S` timeout on each request. Only a 200 is healthy.

- [ ] **Step 1: The testing agent writes the tests.** It translates the lines above, using `vt-fake-engine` (`env!("CARGO_BIN_EXE_vt-fake-engine")`). The fake's modes are sleep, print the environment, write to stdout and stderr, and exit with a given code. `llama_variables_never_reach_an_engine` replaces the tests at lines 512-518 and 544-545 with `with_environment`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_processes`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then `cargo test --workspace`, the Windows type-check and the Android lib build. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the engines' launcher, its spawner thread and the health probe`).

### Task 4: Engines that never outlive the api

**Files:**
- Modify: `packages/os/{Cargo.toml,src/lib.rs}`, plus `src/die_with_parent.rs` and `src/memory.rs`; `services/api/src/adapters/local_processes.rs`; `services/api/Cargo.toml` (dev `sysinfo`)
- Test: additions to `services/api/tests/local_processes.rs` and to the fake engine. They translate `test_local_processes.py`'s:
  - `test_children_die_with_their_parent` (569-597), with both endings ("exits" and "is killed"), on Linux and Windows;
  - `test_children_get_sigkill_when_the_api_dies` (601);
  - `test_a_child_whose_api_died_before_its_death_signal_was_set_ends` (618);
  - `test_children_stay_in_the_apis_process_group` (638);
  - `test_closing_the_launcher_kills_its_children` (650-662) and `test_close_can_be_called_twice` (697), as "dropping the handle kills it".

**Interfaces:**
- Consumes: Task 3.
- Produces:
  - **`vt_os::DieWithParent`,** a process-wrap `CommandWrapper`:
    - **Linux:** its `pre_spawn` captures the parent's pid and registers a `pre_exec` that sets `PR_SET_PDEATHSIG` to `SIGKILL`, then kills itself if `getppid()` is no longer that pid. Only async-signal-safe calls run there, through nix, and nothing allocates. The signal fires when the thread that forked the child ends, which is why the `Spawner` exists.
    - **Android, macOS and Windows:** a no-op. nix offers `prctl` on Linux only, and no engine runs on Android until project 2.
    - **`#[doc(hidden)] DieWithParent::for_parent(pid)`:** a seam for the race test, giving a parent pid that has already gone.
  - **`vt_os::physical_memory_mb() -> Option<(u64, u64)>`:**
    - Windows: (total, available) from `GlobalMemoryStatusEx`;
    - Linux and Android: (total, total) from `sysconf`'s `_PHYS_PAGES`, as Python's fallback;
    - elsewhere, and on failure: `None`.
  - **The launcher's wrappers:**
    - **Unix:** `DieWithParent`, and no process group of its own, so the desktop app's group kill reaches the engines too;
    - **Windows:** `CreationFlags(CREATE_NO_WINDOW)` and `JobObject`;
    - **both:** `KillOnDrop`.
  - **Windows waiting.** process-wrap 10.0.1's `JobObjectChild::wait` waits for the main child, then for every process in the job, with no timeout. A router whose model instances live on would never be seen to exit. The waiter therefore awaits the inner child (`inner_mut().wait()`), and terminate and kill end the whole job.

- [ ] **Step 1: The testing agent writes the tests.** The fake engine gains a stand-in api mode, which starts an engine through `SubprocessLauncher` and prints that engine's pid, and a mode that starts a child of its own. Processes are checked through `/proc` on Linux and sysinfo on Windows. It adds:
  - `an_engine_dies_with_a_killed_api` (Linux and Windows);
  - `an_engine_outlives_the_thread_that_started_it`: started from inside `spawn_blocking` on a runtime with `thread_keep_alive(100 ms)`, the engine still runs 1 s later;
  - `a_router_whose_children_live_on_is_seen_to_exit` (Windows).

  `test_local_processes.py:679` (`_join_job` refused) does not translate: process-wrap starts the child suspended inside its job, so it never runs outside it (ruling).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_processes`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then the Windows type-check and the Android lib build. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): engines that never outlive the api`).

### Task 5: The hardware probe

**Files:**
- Create: `services/api/src/adapters/system_probe.rs`
- Test: `services/api/tests/system_probe.rs`, translating `test_system_probe.py`

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces **`LocalSystemProbe::new(llama_server: PathBuf, spawner: Arc<Spawner>)`**, and `with_timeout(llama_server, spawner, timeout: Duration)` for tests (Python's test patched `LIST_DEVICES_TIMEOUT_S`). It implements `SystemProbe`:
  - **`gpus`** runs `<llama-server> --verbose --list-devices`, in that order. `--list-devices` exits as soon as it is read, so a verbosity flag after it is never seen.
    - **The process** gets the launcher's wrappers (the death signal on Linux, a kill-on-close job on Windows, `CREATE_NO_WINDOW`) and `KillOnDrop`. It is forked by the `Spawner`, with no `LLAMA_*` variable and no stdin. A `gpus` call dropped mid-wait therefore kills it.
    - **The output:** stdout and stderr are read apart, then joined with `"\n"`. The parsers read lines, so the order does not matter (ruling). Both are decoded as UTF-8 with replacement.
    - **Failures:** a start error, a timeout (the process killed and reaped) or a non-zero exit gives no GPUs, with Python's three warnings verbatim.
    - **Integrated or not:** each device's `uma` flag decides, else `is_integrated` against the RAM.
  - **`ram_mb`** reads `/proc/meminfo`'s `MemTotal` and `MemAvailable` (kB integer-divided by 1024), as Python does. Without them, `vt_os::physical_memory_mb()`; on Windows, always that. Where that fails too, `(0, 0)`.
  - **`disk_free_mb`** is `fs4::available_space(path) / MiB`, which milestone 2 ruled is `shutil.disk_usage().free`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the file, using `vt-fake-engine` placed as `llama-server`, which prints the recorded b12556 output only for `--verbose --list-devices` in that order.
  - `test_system_probe_cuts_a_binary_that_hangs` (210) is translated with `with_timeout`.
  - It adds `garbage_output_gives_no_gpu`, `no_uma_line_falls_back_to_the_heuristic`, `a_dropped_gpus_call_leaves_no_process`, and `a_killed_api_leaves_no_list_devices_process` through the stand-in api.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test system_probe`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the hardware probe`).

### Task 6: The engine supervisor: running, restarting, giving up and closing

**Files:**
- Create: `services/api/src/services/engines.rs`
- Test: `services/api/tests/engine_supervisor.rs`, and a shared `services/api/tests/local_support/mod.rs` with a fake launcher and a fake health probe. It translates the tests of `test_engine_supervisor.py` that call neither `ensure` nor `models_changed`:
  - **starting:** 493, 536, 550, 562;
  - **recognition's working folder:** 603, 654, 673;
  - **crashes and backoff:** 716, 731, 769, 782, 822 (`test_binary_that_cannot_start_fails_with_its_path_and_log`), 857, 869;
  - **aclose:** 1130, 1148, 1159, 1174;
  - **Review Focus 2:** 1194;
  - **aclose in every phase:** 1390, 1408, 1419, 1429.

**Interfaces:**
- Consumes: Tasks 2–4; `ProviderError`, `StorageError` (milestone 1); `EngineStatus`, `EngineName`, `EngineState` (contracts).
- Produces:
  - **`EngineModels { router: Vec<RouterModel>, recognition: Option<PathBuf> }`**, and **`pub enum ModelsError { Storage(StorageError), Closing }`**.
  - **`SupervisorDeps { engines_dir, run_dir, log_dir, models: Arc<dyn Fn() -> BoxFuture<'static, Result<EngineModels, ModelsError>> + Send + Sync>, launcher: Arc<dyn ProcessLauncher>, probe: Arc<dyn HealthProbe>, port: Arc<dyn Fn() -> io::Result<u16> + Send + Sync>, new_key: Arc<dyn Fn() -> String + Send + Sync>, windows: bool, recognition_root: Option<PathBuf> }`.**
    - The default `new_key` is Python's `secrets.token_urlsafe(32)`: 32 random bytes in URL-safe base64 without padding.
    - Time is tokio's: tests run on a paused clock, where Python injected `clock` and `sleep` (ruling).
  - **`EngineSupervisor::new(SupervisorDeps) -> io::Result<Arc<EngineSupervisor>>`.** It chooses both ports and the key once, for the api's life; a port that cannot be found stops the start. Its methods:
    - `base_url(EngineName) -> String`: `http://127.0.0.1:<port>`, with no trailing slash. The UI shows `http://127.0.0.1:<port>/v1` exactly.
    - `router_key() -> &str`.
    - **`start() -> Result<(), String>`:** read the models, write the preset, and spawn the router, or block it with its preset error; spawn recognition when a model is set. It returns at once. A models error, or a preset that cannot be written, fails the api's start with the reason, as Python's exception did.
    - `status() -> Vec<EngineStatus>` (the router, then recognition), and `engine_status(EngineName)`;
    - `why_not_running(EngineName) -> String`, with Python's four sentences verbatim;
    - `close()`: never start again, then stop both engines concurrently;
    - `abort()`: synchronous, for `Resources`' `Drop`. It aborts every runner and drops every process, which kills them.
  - **One lock for `closed`.** Every `closed` check, and the action it guards (a spawn, a launch, a restart), happens under one `std::sync::Mutex` that `close()` also takes. Python relied on having no await between a check and its action; on a multi-threaded runtime, a `close()` on another thread could slip between them.
  - **The runner,** one task per engine life, spawned with `.with_current_subscriber()`:
    - **An attempt** launches the engine, then polls its health route every `HEALTH_POLL_S`: the router's `/health` with its key, and recognition's `/v1/health`.
    - **It fails** when the engine exits first ("{name} exited with status {code} before it answered ({binary}). See {log}."), or after `START_TIMEOUT_S` ("{name} did not answer within 120 s ({binary}). See {log}."), the engine then stopped. A launch error gives "{name} could not start ({binary}): {error}. See {log}.".
    - **A running engine that exits** is a failure: "{name} exited with status {code} ({binary}). See {log}.".
    - **Each failure** counts in the `FailureWindow` and logs "{message, its trailing dots removed} Restarting it in {n} s.". It backs off by `backoff_s`, and a wake cuts the backoff short.
    - **Giving up:** the fifth failure within the window gives the engine up (`failed`), with "Gave up the {name} engine after repeated failures: {message}".
    - **Resets:** a healthy start resets the backoff step. Starts the api asks for (new models) count no failure and reset the window.
    - **Each attempt holds a guard.** Its `Drop` counts the attempt finished and notifies the waiters, as Python's `finally` did, so an aborted attempt still counts.
  - **Stopping an engine:**
    - bump its generation and mark it stopped, unless it is blocked;
    - abort its runner and wait for it, unless the runner is the current task (Python's check);
    - terminate the process, then kill it after `STOP_GRACE_S`, and reap it;
    - notify the waiters.

    `close` during any phase leaves no process and starts nothing.
  - **Recognition's working folder.** With `recognition_root`, a model under it is passed as a path relative to it, and whisper-server runs there, so its arguments stay ASCII on Windows. Other models keep their absolute path.

- [ ] **Step 1: The testing agent writes the tests.** It translates the tests above with the fake launcher (processes it controls: exit, hang, ignore terminate) and the fake probe, on a paused clock. It adds `an_unwritable_preset_stops_the_start`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test engine_supervisor`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the engine supervisor runs, restarts and stops the engines`).

### Task 7: The engine supervisor: requests and model changes, and the ensured adapters

**Files:**
- Modify: `services/api/src/services/engines.rs`
- Test: `services/api/tests/engine_requests.rs`. It translates:
  - **from `test_engine_supervisor.py`, the tests that call `ensure` or `models_changed`:**
    - 624, 685, 745 (`five_failures_in_ten_minutes_give_up`), 844, 884 and 1210 (`test_every_request_for_a_broken_engine_tries_once_never_in_a_loop`);
    - the sections "models change", "ensure", "audit: ensure" and "audit: models change";
    - the rest of "audit: aclose in every phase" (1442-1540);
    - `test_engine_unavailable_is_a_provider_error` and `test_the_contract_names_the_engines_and_states_of_the_domain`;
  - **from `test_local_wiring.py`:**
    - the sections "the models folder" and "the ensured adapters";
    - `test_health_questions_do_not_restart_a_given_up_engine` (1136) and `test_health_questions_answer_while_the_engine_starts` (1174), which use only the supervisor and the ensured adapters.

**Interfaces:**
- Consumes: Task 6; `ModelFiles`, `GpuSpeechToText`, `TextToSpeech`, `SpeechError`, `VoiceChoice`, `LOCAL_VOICE`, `KOKORO_*` (milestone 2).
- Produces:
  - **`EngineSupervisor::ensure(EngineName) -> Result<(), ProviderError>`.** It returns once the engine runs. A stopped or given-up engine gets one more try now, under the engine's lock, so concurrent requests start it once.
    - **Refusals,** each `ProviderError { reason: Unavailable, … }` with Python's text: "The {engine} engine is stopped: the api is closing."; the blocked reason; "The recognition engine has no model: install a speech recognition model.".
    - **An engine already starting** is followed to its next attempt, which cuts a backoff short. Its failure is that attempt's error. An engine restarted on purpose meanwhile is followed into its new life.
    - **A dropped `ensure`** stops the process it launched and restores the state, as Python's shielded stop did. A guard's `Drop` spawns the stop on `Handle::try_current()` (the close waits for it), and never panics: with no runtime, it kills the process synchronously.
  - **`EngineSupervisor::models_changed()`.**
    - It rewrites the preset and restarts the router only when the preset changed.
    - It starts, restarts or stops recognition as its model changes.
    - A path the preset cannot hold stops a running router and blocks it.
    - A preset that cannot be written leaves the running router alone, with the warning "The router keeps its models: {preset} could not be written ({reason})". The text is not recorded, so the next change writes it again (ruling).
    - `ModelsError::Closing` (the speech service already gone) returns at once. `ModelsError::Storage` logs "The engines keep their models: {error}" at WARN (ruling: Python passed the exception to its caller).
    - It returns once each engine it restarted has made its first attempt, so what was downloaded is served when it returns.
    - It respects `close` at each step, under Task 6's lock.
  - **`#[async_trait] pub trait Engines: Send + Sync { async fn models_changed(&self); fn status(&self) -> Vec<EngineStatus>; }`** in `ports/engines.rs`, implemented by `EngineSupervisor`. The services of Tasks 8–9 take it, as Python's tests duck-typed a fake supervisor.
  - **`local_engine_models(files: &dyn ModelFiles, models_dir: &Path, recognition_model: &str) -> EngineModels`:** Kokoro first (its snapshot folder's model and `mmproj`), then each installed tier in `LOCAL_CHAT` order, and the selected whisper.cpp file when present.
  - **The ensured adapters** (`EnsuredGpuSpeechToText::new(inner, supervisor)`, `EnsuredTextToSpeech::new(inner, supervisor)`):
    - `transcribe`, `load` and `synthesize` call `ensure` first. Its error is `SpeechError::Provider`.
    - `running` is `false` when the engine is not running, else the inner adapter's answer.
    - `status` answers from the engine's state at once, and never starts it. A non-running engine's status is `ModelStatus { base_url: "<engine>/v1", model, reachable: false, model_ready: false, detail: why_not_running }`.

- [ ] **Step 1: The testing agent writes the tests**, translating the tests above with Task 6's fakes. It adds:
  - `an_unwritable_preset_keeps_the_running_router`;
  - `close_racing_ensure_models_changed_and_restarts`: on a 4-thread runtime, 200 rounds of `close()` against `ensure`, `models_changed` and a crash restart. After each round no fake process runs, and none starts later.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test engine_requests`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test engine_requests --test engine_supervisor`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): engines started on demand and on model changes`).

### Task 8: The hardware report and the local chat models

**Files:**
- Create: `services/api/src/services/{system.rs,local_models.rs}`
- Test: `services/api/tests/local_models_service.rs`, translating `test_local_models_service.py`; `tests/local_support/mod.rs` gains a fake `Engines` (`hold` and `release`, as `FakeSupervisor` has), a fake `SystemProbe` and fake model files

**Interfaces:**
- Consumes: Tasks 2 and 7; `ModelFiles`, `downloads::busy`, `SpeechSettingsError` (milestone 2); `LlmService::config` and `resolve_task` (milestone 1).
- Produces:
  - **`SystemService::new(probe: Arc<dyn SystemProbe>, engines: Arc<dyn Engines>, models_dir: PathBuf)`,** with:
    - `report() -> Result<SystemReport, io::Error>`: the GPUs, the RAM and disk on `spawn_blocking`, `recommend(gpus)`, and the engines' status. A disk error is a 500, as in Python.
    - `disk_free_mb() -> io::Result<i64>`.
  - **`LocalModelsService::new(files, llm, engines)`,** with:
    - **`view() -> Result<LocalChatModels, StorageError>`:** each tier's state (`downloading` with its progress, `installed` or `available`), its `in_use_by` (the tasks on "This computer", by alias, in `LLM_TASKS` order), and `last_error`.
    - **`download(key)`:**
      - 404 "There is no local chat model '…'." (Python's `repr`);
      - 409 "Another model is downloading: wait for it, or cancel it first." while any download runs;
      - otherwise it clears `last_error`, spawns the download, and answers the view.

      A failure's message becomes `last_error`, with the warning "Downloading {id} failed: {message}". A cancelled download ends silently. Success runs `models_changed` in its own task and awaits it (milestone 2's shield).
    - **`cancel(key)`** calls `files.cancel()` only while this tier is the download in progress, as `files.progress()` shows it. This closes milestone 2's note on a cancel landing on another service's download.
    - **`uninstall(key)`:**
      - 404;
      - 409 "{label} is in use by {tasks joined with ', '}: choose another model for {it|them} first.";
      - 409 "{label} is downloading: cancel it first.";
      - otherwise `files.delete`, then `models_changed` as above.
    - **`close()`** aborts a running download, which keeps its partial file under milestone 2's `resume` rule.

- [ ] **Step 1: The testing agent writes the tests**, translating the file. It adds `a_download_cancelled_while_the_engines_restart_leaves_the_router_running`, and report cases: a disk error, and the engines' status.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_models_service`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the hardware report and the local chat models`).

### Task 9: The first-run setup

**Files:**
- Create: `services/api/src/services/setup.rs`
- Test: `services/api/tests/setup_service.rs`, translating `test_setup_service.py`

**Interfaces:**
- Consumes: Tasks 7–8; `SpeechService::view`, `entry_for`, `LOCAL_VOICE`, `downloads::{reserve, release, busy}` (milestone 2); `LlmService::{config, assign_task}` (milestone 1).
- Produces **`SetupService::new(files, llm, speech, engines: Arc<dyn Engines>, system: Arc<SystemService>)`**, and **`pub enum SetupError { Refused(SpeechSettingsError), Storage(StorageError), Disk(io::Error) }`**. A refusal answers its status; the others are 500s. Its methods:
  - **`state() -> Result<SetupState, SetupError>`:**
    - voice is ready when the selected recognition file and Kokoro are present;
    - chat is ready when the conversation resolves to a saved provider, or to "This computer" with its tier's file present;
    - the items are the queue's while one exists, else the missing voice items as `needed`.
  - **`start(SetupChoice) -> Result<SetupState, SetupError>`:**
    - 422 "Choose the size of the local chat model." for `local` without a tier;
    - 409 "The first-run downloads are running already." while the queue runs;
    - 409 "Another model is downloading: wait for it, or cancel it first." while any download runs;
    - **The space check:** 507 "Not enough disk space: the models need about {needed} MB and {free} MB are free.", where `needed` is `round(sum × 1.1)`, rounding half to even as Python's `round` does. It counts only the missing models without a kept partial.
    - **The reservation:** `downloads::reserve`, then a second look at `files.progress()`. A download that began in between releases the reservation and answers 409 (ruling, closing milestone 2's note). If `state()` then fails, the reservation is released too.
    - It answers the state before the queue's first download can end, then spawns the queue.
  - **The queue** downloads the recognition model, Kokoro, then the tier, one at a time.
    - After each download it runs `models_changed` in a task of its own and awaits it, so a cancel never leaves the router stopped halfway.
    - **A failure** ends the queue with its message (`message`, else the error's text), logs "First-run download of {id} failed: {error}", and keeps the partial file. The items still waiting become `needed`.
    - **A cancelled download** ends the queue silently, its items `needed`.
    - With a local tier, it ends by assigning the conversation to "This computer" with the tier's alias.
    - The reservation is released however the queue ends.
  - **`cancel()`,** the learner's:
    1. `files.cancel()` when an item is downloading, so the partial goes;
    2. abort the queue and wait for it, then turn its `waiting` and `downloading` items into `needed`, which is what Python's `CancelledError` handler did;
    3. wait for an engine restart in flight;
    4. answer the state.
  - **`close()`,** the app closing: abort the queue (the partial is kept, its items `needed`), then wait for an engine restart in flight.

- [ ] **Step 1: The testing agent writes the tests**, translating the file with Task 8's fakes. It adds `a_reservation_made_meanwhile_turns_start_into_a_409`, `closing_keeps_the_partial_and_cancel_removes_it`, and a failing `state()` after the reservation.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test setup_service`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the first-run setup`).

### Task 10: The local-mode routes

**Files:**
- Create: `services/api/src/http/local.rs`
- Modify: `services/api/src/{app.rs,container.rs,http/mod.rs,http/openapi.rs}`
- Test:
  - `services/api/tests/local_api.rs`, translating `integration/test_local_api.py`, with `integration/local_api.py`'s app over fakes;
  - the cases of `test_local_host.py` milestone 1 has not translated;
  - `services/api/tests/contract.rs`, whose not-yet-ported list becomes empty;
  - `tests/http_support/mod.rs`'s `fake_container()`.

**Interfaces:**
- Consumes: Tasks 1 and 8–9; the dispatcher's `TABLE`, `Body<T>` and `local_routes` (milestone 1).
- Produces:
  - **Routes**, registered after the LLM routes and before the learner routes, only with `local_routes`, as `main.py` includes them. In `local.py`'s order:
    - `GET /v1/system`;
    - `GET /v1/setup`, `POST /v1/setup` (202) and `DELETE /v1/setup`;
    - `GET /v1/llm/local-models`;
    - `POST /v1/llm/local-models/{key}/download` (202), `DELETE /v1/llm/local-models/{key}/download` (204) and `DELETE /v1/llm/local-models/{key}` (204).

    Without `local_routes` they are absent: 404, or the UI's files, as milestone 1 routes any unknown path.
  - **Errors.** A `SpeechSettingsError` or `SetupError::Refused` answers its status with `{"detail": message}`, as `_LocalRoute` does. A storage or disk error is a 500.
  - **`Container`** gains `engines: Option<Arc<EngineSupervisor>>`, `system: Option<Arc<SystemService>>`, `setup: Option<Arc<SetupService>>` and `local_models: Option<Arc<LocalModelsService>>`. A local route on a container without them is a 500, as Python's attribute error was.
  - **`contract.rs`'s `UNREACHABLE`** gains four answers `openapi.json` documents but Python never gave:
    - the 507 of `POST …/{key}/download`;
    - the 422 of the three routes that take only a key.

- [ ] **Step 1: The testing agent writes the tests**, translating the files above. Every answer is checked against the OpenAPI schemas, and `contract.rs` reaches each documented answer of the eight operations, except those four.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_api --test contract --test http_app`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the local-mode routes`).

### Task 11: Local mode's wiring

**Files:**
- Modify: `services/api/src/container.rs`, `services/api/src/services/speech.rs` (`close`)
- Test: `services/api/tests/local_wiring.rs`, translating `test_local_wiring.py`'s section "build_container" (670-1017) and section "audit" (1018-1373), except 1136 and 1174 (Task 7) and 1278-1339 (Task 12). `tests/local_support/mod.rs` gains Python's router-serving fake launcher (`test_local_wiring.py:244-509`).

**Interfaces:**
- Consumes: Tasks 3–10; milestone 3's `build_container_with` and `Overrides`; milestone 2's speech wiring.
- Produces:
  - **The start-up refusal.** Local mode without `VT_SPEECH_MODELS_DIR` stops the start with `StartError::LocalModelsDir`, whose text is Python's "Local mode (VT_LOCAL_ENGINES_DIR) needs VT_SPEECH_MODELS_DIR, the app's models folder.". This restores what milestone 2 left out. The supervisor's own failures (no free port, a preset or models error at start) are `StartError::Engines(String)`.
  - **`Overrides`** gains:
    - `launcher: Option<Arc<dyn ProcessLauncher>>`, `probe: Option<Arc<dyn HealthProbe>>` and `system: Option<Arc<dyn SystemProbe>>`, which are Python's `build_container(launcher=, probe=)` seams;
    - `files: Option<Arc<dyn ModelFiles>>`, standing for the tests that patched `HfModelFiles` (`test_local_wiring.py:896, 1097`).
  - **`local_files_spec(settings) -> (PathBuf, BTreeSet<String>, bool)`:** the models folder, `single_file_repos(DEFAULT_GPU_MODEL) ∪ chat_single_file_repos()`, and `resume = true`. Python's `isolated=True` worker is milestone 2's in-process downloader.
  - **The engines' clients,** none of them through a proxy:

    | Client | Builder |
    |---|---|
    | the router (`LlamaRouter`) and the health probe | `without_redirects(false, 30 s)` |
    | whisper (`WhisperCppSpeechToText` at `<recognition>/v1`, models root `"."`) | `long_answers_without_redirects(false, Duration::from_secs(whispercpp::CONNECT_TIMEOUT_S))`, as `container.rs` builds it; a 30 s read timeout would cut its 120 s `/load` |
    | the voice (`OpenAiTextToSpeech`) | `client_with(false, 30 s)` |
    | local chat | `client(false)` |

  - **The local wiring**, as `_local` does it:
    - **The models folder:** `HfModelFiles` with `local_files_spec`.
    - **The launcher:** one `Spawner` on the runtime's handle, shared by `SubprocessLauncher` (with `run/home`) and `LocalSystemProbe`.
    - **The supervisor:**
      - its `models` closure reads the speech service's `recognition_model()` through a `OnceLock<Weak<SpeechService>>`, set once the service exists. A link that cannot be upgraded is `ModelsError::Closing`, and a settings error is `ModelsError::Storage`.
      - `port` is `free_port`, logs and `run/` are as in the Global Constraints, and `recognition_root` is the models folder.
    - **The speech service,** spelled out:
      - `stt` and `gpu_stt` are both the ensured recognition (`EnsuredGpuSpeechToText`);
      - `tts` is the ensured voice, with the router's key and `TtsOptions { extra_body: {"stream_format": "audio"}, speed_factor: LOCAL_VOICE_SPEED_FACTOR, model_aliases: {LOCAL_VOICE.model_id: KOKORO_ALIAS} }`;
      - `recognition_server` and `voice_server` are both the router;
      - the models folder above, `SpeechMode::Local`, and `models_changed` set to the supervisor's;
      - the defaults: `stt_model` from the settings, `stt_engine` `whispercpp`, `DEFAULT_GPU_MODEL`, Kokoro, `af_heart`, and `VT_TTS_SPEED` and `VT_MAX_TURN_S` as set (`container.py:312-326`).
    - **`SpeechService::close`** aborts its download task without calling `files.cancel()`. Only `cancel_download`, the learner's Cancel, calls it. Python's `aclose` only cancelled the task, so the resumable partial survived and the next launch continues it, as the all-in-one spec says (`2026-12-03-desktop-all-in-one-design.md:51`). Milestone 2 shared one `stop()` between the two.
    - **The LLM service:**
      - the environment provider is "This computer": `openai_compatible` at `<router>/v1`, the medium tier's alias, and the router's key;
      - chat goes through `HidingChatModelFactory`, which hides `kokoro`, over a factory whose local client is the one in the table;
      - `warm_up` is `ensure(Router)`, then `router.load(alias)`.
    - **The rest:** `SystemService`, `SetupService` and `LocalModelsService`; milestone 3's notebook, unchanged; `supervisor.start()`, awaited.

- [ ] **Step 1: The testing agent writes the tests.**
  - **Translations:** the sections above, through `build_container_with` and the router-serving fake launcher, including:
    - `test_a_download_from_settings_reaches_the_engines` (1083);
    - `test_a_too_big_model_in_a_conversation` (1210), which gets the memory hint;
    - `test_recognition_gets_ascii_paths_from_the_models_folder` (1376), through `build_container`, `speech.for_session()` and `transcribe`;
    - the base URL the UI shows, exactly `http://127.0.0.1:<port>/v1` (782).
  - **Not translated** (ruling): `test_local_wiring_isolates_the_download_worker` and `test_docker_wiring_leaves_the_download_worker_as_it_was`, because the worker is gone. `local_files_spec` is tested instead.
  - **Added:** `closing_keeps_a_settings_download_partial`: a Settings → Voice download cut by `speech.close()` keeps its partial, and `cancel_download` still removes one.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_wiring --test speech_service_models`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then all of `cargo test -p vt-api`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): local mode, wired`).

### Task 12: The shutdown with engines running, and the local-mode process tests

**Files:**
- Modify: `services/api/src/{server.rs,container.rs}`
- Test:
  - additions to `services/api/tests/local_wiring.rs`: `test_local_wiring.py`'s `test_router_traffic_never_goes_through_a_proxy` (1278-1339), and `test_the_router_key_goes_to_the_router_only` (1342);
  - additions to `services/api/tests/{lifeline_process.rs,entrypoint.rs}`. Milestone 1 and 2's local-mode process tests gain `VT_SPEECH_MODELS_DIR`;
  - the fake engine's router mode (`VT_FAKE_ENGINE=router`), serving the routes and the key check of the pinned b12556 with axum.

**Interfaces:**
- Consumes: Task 11; milestones 2 and 3's shutdown.
- Produces:
  - **Shutdown**, extending milestone 3's steps:
    1. The conversations close within `GRACEFUL_SHUTDOWN`, while the engines still run, so a correction can still reach a local model. Those still closing at the deadline are dropped (milestone 2's 1 s).
    2. Two things run together:
       - **One 5 s window** (milestone 3's) bounds `notes_written`, `notebook.close()`, `speech.close()`, `setup.close()` and `local_models.close()`, all concurrent. Milestone 2's own 3 s for the notes runs inside it, not after it.
       - **`engines.close()`** runs beside the window, not inside it. It terminates both engines at once, kills them after `STOP_GRACE_S` and reaps them, and so ends by itself. A timeout around it could cancel it just before its kill.
    3. `drop(resources)`. `Resources` holds the supervisor; its `Drop` calls `EngineSupervisor::abort()`, and process-wrap's `KillOnDrop` and job objects end anything left.

    The worst case is 12 + 1 + 5 s, plus the reap, under the lifeline's 20 s. Python stopped the engines after the other services; nothing in step 2 needs them, so they share the window (ruling). The desktop app's own `STOP_GRACE` is 15 s. When it kills the api's process group (Linux) or job (Windows) first, the engines end with it.
  - **A `RunningApi` dropped without `shutdown`** drops `Resources`, whose `abort()` kills every engine.

- [ ] **Step 1: The testing agent writes the tests.**
  - **`the_engines_stop_after_the_conversations_notes`:** a conversation whose held correction ends inside the 12 s; its note is written before the fake launcher sees `terminate`. It replaces `test_engines_stop_after_the_notebook`.
  - **`router_traffic_never_goes_through_a_proxy`:** the binary in local mode with `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` pointing at a counting proxy, and `vt-fake-engine` in router mode as `llama-server`. It asserts, as Python did (1334-1339):
    - every call succeeds;
    - no router call went through the proxy, and the key never reached it;
    - an internet provider ("Elsewhere") still went through it;
    - the router saw speech and chat.
  - **`a_dropped_api_leaves_no_engine`:** a `RunningApi` dropped with fake engines running; their pids are gone.
  - **The refusal** without `VT_SPEECH_MODELS_DIR`.
  - **stdin closed with an engine running:** the fake engine's pid is gone, and the exit is 0 within 20 s.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_wiring --test lifeline_process --test entrypoint`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then all of `cargo test -p vt-api`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): a shutdown that stops the engines`).

### Task 13: Against the pinned engines

**Files:**
- Modify:
  - `justfile` (`test-engines-rs`);
  - `.github/workflows/ci.yml`: the `engines` and `engines-windows` jobs gain the Rust steps, and their cache keys also hash `services/api/tests/engines_support/mod.rs`.
- Test: `services/api/tests/engines_support/mod.rs`, a port of `engines/conftest.py`, and `services/api/tests/{engines_contract.rs,engines_lifetime.rs,engines_probe.rs,engines_local_api.rs}`, translating `engines/test_engine_contract.py`, `test_engine_lifetime.py`, `test_hardware_probe.py` and `test_local_api_with_engines.py`

**Interfaces:**
- Consumes: Task 12; the pinned engines in `VT_TEST_ENGINES_DIR` (default `.engines`, filled by `just engines`).
- Produces:
  - **`engines_support`,** a port of `engines/conftest.py`:
    - **Binaries:** from `VT_TEST_ENGINES_DIR`, with the Global Constraints' rule for a missing one.
    - **Models:** the same pins (repositories, revisions and files) and the same cache folder, `VT_TEST_MODELS_DIR` (default `~/.cache/voice-tutor-test-models`). They are fetched with reqwest from `<endpoint>/<repo>/resolve/<revision>/<file>`, into a layout of their own, with no `huggingface_hub` (ruling).
    - **The app's models folder** is built in the Hugging Face cache layout, as `_install` builds it, under a user folder named `José Pérez`.
    - **Engines** run on free ports, are waited for on their health route, and are always stopped with what they started. Each writes a log, whose tail ends a failing test's report.
    - **The api in local mode** is the binary, started as the desktop app starts it.
  - **The lifetime tests** run `vt-fake-engine` as the stand-in api, in place of `unit/lifetime_child.py`, starting the real router through `SubprocessLauncher`:
    - `the_router_and_its_instances_end_with_a_killed_api` (Linux): the instances are found in `/proc`;
    - `a_killed_api_leaves_no_engine` (Linux and Windows);
    - `a_crashed_router_with_loaded_instances_restarts_on_windows`: the router is killed while both instances are loaded, and the supervisor restarts it.
  - **`test_paths_with_spaces_and_accents`** runs the api from the `José Pérez` folder.
  - **CI:**
    - the `engines` job runs `just test-engines-rs` beside the Python suite;
    - the `engines-windows` job runs `cargo test -p vt-api --locked --test local_processes --test engines_lifetime -- --include-ignored`.
  - **The recipe:** `just test-engines-rs` is `cargo test -p vt-api --locked --test engines_contract --test engines_lifetime --test engines_probe --test engines_local_api -- --ignored`, after `just engines`.

- [ ] **Step 1: The testing agent writes the tests**, translating the four files.
- [ ] **Step 2: RED.** Run: `just test-engines-rs`. Expected: FAIL.
- [ ] **Step 3: Implement** whatever the tests find missing, and the recipe and CI steps.
- [ ] **Step 4: GREEN.** Same command, then `just check-api-rs && just test-api-rs`. Expected: PASS, with coverage ≥ 95 % of lines.
- [ ] **Step 5: Audit, then commit** (`test(api): …`, `feat(api): …` for any fix, `ci(ci): the Rust api against the pinned engines`).

### Task 14: The all-in-one app's flows against the Rust api

**Files:**
- Modify: `apps/desktop/e2e/local/local-api.ts` (`VT_E2E_API_BIN`, the testing agent's)
- Test: `apps/desktop/e2e/local/{first-run.spec.ts,settings.spec.ts}`, run unchanged

**Interfaces:**
- Consumes: Tasks 12–13; milestone 3's `VT_E2E_API_BIN` in `stack.ts`.
- Produces: when `VT_E2E_API_BIN` is set, `local-api.ts` starts that binary in place of `uv run python -m vt_api`, with the same environment, working folder and logs. The Hugging Face mirror (`hf-mirror.ts`, `hub_mirror.py`) is unchanged.

- [ ] **Step 1: The testing agent** adds `VT_E2E_API_BIN` to `local-api.ts`.
- [ ] **Step 2: Run the flows.** Run: `cargo build -p vt-api && VT_E2E_API_BIN=$PWD/target/debug/vt-api just e2e-local`. Expected: the results, recorded in the ledger. Each failure is a RED for Step 3, with a test added where the api's own tests missed it.
- [ ] **Step 3: Implement** whatever the flows find missing.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS, with both specs.
- [ ] **Step 5: Audit, then commit** (`test(desktop): run the local-mode flows against the Rust api`, and `feat(api): …` for any fix).

## After the milestone

1. A final whole-branch review of milestone 4's range, by a fresh reviewer on the most capable model.
2. One fix pass.
3. The Execution record, appended here.
4. **For milestone 5's plan,** beyond milestone 3's list:
   - **The notices:** process-wrap's, nix's and windows' licence texts join the installers' notices.
   - **Bundling:** `vt-fake-engine` is built in release builds too. Bundling copies only `vt-api`, and must keep it that way.
   - **The default api:** `VT_E2E_API_BIN`'s binary becomes the default in `local-api.ts` as in `stack.ts`.
   - **Python the end-to-end tests still use:** `hf-mirror.ts` reads the catalog from `vt_api.domain`, and `hub_mirror.py` serves the mirror. Both must be replaced before Python goes.
   - **Docker:** `test_stt_gpu_start.py` tests `docker/stt-gpu/start.sh`, not the api, and moves with milestone 5's Docker work.

---

## Execution record

Executed inline (superpowers:executing-plans) on `feat/rust-api`, with testing agents writing every test (red first) and auditing every task, the tasks verified in clean worktrees (the workspace's tests, clippy `-D warnings` on Linux, `cargo deny check bans`; the Windows type-check and the Android library build at the milestone's end, per the scope amendment), the Rust api run against the pinned engines and through the all-in-one app's desktop flows, then three fresh reviewers (Opus) split by area and one fix pass. Copied from the run's ledger, which was then deleted. Each ruling reads `<what was decided> — <why> — cost if wrong`.

### Completed

- Task 1: complete (tests: cargo test -p vt-contracts --test local_validation → 15 passed)
- Task 2: complete (tests: cargo test -p vt-api --test local_domain → 53 passed)
- Tasks 3–5: complete (tests: cargo test -p vt-api --test local_processes --test system_probe --test c_dependencies → 50 + 25 + 14 passed; deny bans ok; clippy lib clean)
- Task 8: complete (commits ef6d6df..c9748b6, tests: cargo test -p vt-api --test local_models_service --test setup_service → 36/36, 57/57, 10 repeated runs; speech_service, speech_api, speech_service_models, model_files green)
- Task 9: complete (same commits as Task 8)
- Task 6: complete (commits c9748b6..19d6614, tests: cargo test -p vt-api --test engine_supervisor --test engine_requests → 44/44, 70/70; 10 repeated runs and 3 concurrent)
- Task 7: complete (same commits as Task 6)
- Task 10: complete (commits 19d6614..389aa1b, tests: verify.sh m4-t10 on 389aa1b, clean worktree → 93 binaries, 2974 passed, 0 failed, clippy linux clean, deny bans ok; local_api 44/44, contract 25/25, http_app 51/51)
- Task 11: complete (commits 389aa1b..a4a4f1d, tests: cargo test -p vt-api --test local_wiring --test speech_service_models → 21/21, 78/78; verified with Task 12 below)
- Task 12: complete pending its re-run audit (commits a4a4f1d..32eb8f1, tests: verify.sh m4-t11-12 on 32eb8f1, clean worktree → 95 binaries, 3012 passed, 0 failed, clippy linux clean, deny bans ok)
- Task 13: complete (commits 8579b80..a8e3e51, tests: the engines recipe → 27/27; then `just check-api-rs && just test-api-rs` → fmt and clippy clean, coverage 97.39 % of lines (≥ 95 %), deny bans ok)
- Task 14: complete (commits a8e3e51..ed12f3a, tests: `cargo build -p vt-api && VT_E2E_API_BIN=$PWD/target/debug/vt-api just e2e-local` → first-run.spec 4/4, settings.spec 2/2, twice (41.2 s, 40.7 s); Python baseline 6/6 (30.6 s); no engine left; no ERROR/panic in the logs)

### Audits

- Tasks 8–9: audit found 4 defects (RED): the reservation leaked when the queue was aborted before its first poll; a dropped POST /v1/setup left a queue "running" for ever; a dropped DELETE left items waiting; Local models and Start could both download at once (check-then-spawn). Fixed: `downloads::take(files, owner) -> Option<Held>` (one look at progress() and the reservations under one lock, a guard that releases on drop), used by Local models, Settings → Voice and the first run; the queue's `Hold` guard is built before the spawn and, however the queue ends, leaves nothing waiting and lets the folder go — or, if `start` gives up before the queue runs, puts the previous queue back.
- Tasks 6–7: audit found 3 defects (RED): a request racing a model change got a false "not running" (look and next_attempt read the engine in two lock steps); abort did not kill an engine launched as it landed (the aborted runner was cancelled in stop_process's grace); overlapping model changes could leave the engines on the older read (inherited from Python). Fixed: `Next::Follow { generation, finished }` from the same look; an `aborted` flag — a process launched after abort is killed at once and never kept; one `changes` async mutex around models_changed (its read included) and start.
- Task 10: audit found 1 RED: `start_setup` checked the service before reading the body (FastAPI validates the body first) — fixed, the body is read first; 7 more audit tests pass (HEAD, UI fallback, decoded keys, ignored bodies, CORS on refusals, no key in answers or logs).
- Task 11: audit added 16 tests (close/cancel races, failed starts, dropped api, the key in no log, warm-up warnings) — all GREEN; six mutations each caught. By reading: `local()` could fail after `supervisor.start()` without aborting — fixed, start() is now the last fallible step; the Resources Drop doc corrected (local mode keeps a resumable partial).
- Task 12: audit re-run: 2 RED — a dropped api left the first run's queue and a local model's download running (only the voice download was aborted) — fixed: `SetupService::abort`/`LocalModelsService::abort` (Background::abort) called from Resources' Drop (8579b80); 4 GREEN pins: the shutdown stops a first-run / local-model download, keeps its partial and the next launch resumes it; the engines stop beside the downloads outside their 5 s grace; closing stdin mid-download (binary) keeps the partial (dfeb335).

### Notes and findings

- Pre-flight: the plan was audited by a separate agent and approved automatically (5972917). Milestone 3's names it relies on all landed unchanged: build_container_with(settings, Overrides), Resources::close, RunningApi::shutdown, Container.notebook, pystr::splitlines, services::downloads::{reserve, release}.
- Note: M3 deferred TCP_NODELAY on accepted sockets (asyncio set it for uvicorn) to this milestone — goes into Task 11's wiring or the listener.
- Task 4: Note: an engine whose handle outlives the last Spawner is killed on Linux (the thread that forked it ended): the wiring must hold the Spawner as long as the supervisor.
- Task 4: Note: sysinfo =0.39.6 is a Windows-only dev-dependency; its new transitive crates were all released before 2026-11-28.
- Tasks 8–9: GREEN on the first run: local_models_service 33/33, setup_service 48/48 (6 repeated runs); clippy lib clean. Audit and the cancel-test update requested from the testing agent.
- Tasks 8–9: verify.sh c9748b6 m4-t8-9 (clean worktree): 90 binaries, 2809 passed, 0 failed, 35 ignored; clippy and deny clean.
- Tasks 6–7: GREEN on the first run: engine_supervisor 40/40, engine_requests 59/59, 8 repeated runs; clippy lib clean. Audit requested.
- Tasks 11–12: committed after the checkpoint: 6ff30fb test, a4a4f1d feat (Task 11, container.rs from its snapshot), 8607d52 test, 32eb8f1 feat (Task 12). Task 12's auditor was stopped at the usage limit before reporting; its partial test edits compile, are clippy-clean and pass (entrypoint 27, lifeline_process 16, local_shutdown 4, local_wiring 21, logs 20, speech_api 34, speech_service_models 78, ws_api 46). The Task 12 audit is re-run below.
- Task 13: commits 8579b80..a8e3e51 (b5c3965 tests, a8e3e51 ci); `cargo test -p vt-api --locked --test engines_contract --test engines_lifetime --test engines_probe --test engines_local_api -- --ignored` → 9/9, 5/5, 11/11, 2/2 (pinned engines on this machine).

### Final review and fix pass

- M4 final verify: verify.sh m4-final full on ed12f3a → 99 binaries, 3018 passed, 0 failed (62 ignored: the containers and engines suites), clippy linux and windows clean, deny bans ok, the Android library builds
- Final review (services, Opus): Critical none, Important none; verdict ready.
- Final review (engines and processes, Opus): Critical none; Important 1; verdict ready with fixes.
- Final: fix pass item E1 (Important): the preset is written in place (fs::write truncates first) — a full disk leaves models.ini empty or partial while preset_text keeps the old text: a kept router that restarts reads a broken preset, and a change back to the old models never rewrites it. Fix: write models.ini.tmp, rename over models.ini; forget preset_text on a failed write.
- Final: fix pass item E2 (re-graded Minor → Important: a Global Constraint, "nothing that holds the router key derives Debug"): `Launch` derives Debug and holds the key in its env.
- Final: fix pass item E3 (re-graded Minor → Important by effect: whisper marked Running while its requests reach llama-server, until the app restarts; ~1 in 28k starts): the two engines' ports can coincide (free_port twice, each released). Fix: re-pick while equal.
- Final review (wiring, HTTP, shutdown, Opus): Critical none, Important none; verdict ready.
- Final: fix pass item W1 (re-graded Minor → Important: a carried promise, and latency in the conversation's WebSocket, the core flow): TCP_NODELAY on accepted sockets, deferred from M3 to M4 (pre-flight note), never done.
- Final: fixed E1 (the preset written in place) — `write_whole` writes models.ini.tmp and renames it over models.ini, and a failed write forgets preset_text — a_preset_write_that_fails_midway_leaves_the_router_a_whole_preset and a_change_back_after_a_failed_preset_write_rewrites_the_preset RED→GREEN (ef5cae1, 228bd4c)
- Final: fixed E3 (the engines could share a port) — recognition's port chosen again while it is the router's (8 picks, then an error) — the_engines_get_ports_of_their_own_when_the_source_repeats_one RED→GREEN
- Final: Note: two earlier lines are superseded by the fix pass — "the preset is written with std::fs in place" (Tasks 6–7) is now written whole (beside, then renamed), and the pre-flight note's TCP_NODELAY is now set on every accepted socket.
- Final: fix pass verified: verify.sh m4-fixpass full on 228bd4c → 99 binaries, 3021 passed, 0 failed (62 ignored), clippy linux and windows clean, deny bans ok, the Android library builds

### Rulings

- Ruling: the maintainer's scope amendment (2026-12-11, written into the plan): parity only where the app or an engine can observe it; Python-library quirks may differ (ledgered, not fixed); no data migration; Windows clippy and the Android build run once at the milestone's end (verify.sh … full) — the plan's "Windows clippy before each feat commit" is superseded — cost if wrong: a Windows-only compile error found at the milestone's end instead of per task.
- Ruling: the maintainer (2026-12-14): idiomatic Rust over a 1:1 port of the Python modules — good practices, no .clone() abuse; where the plan mirrors a Python structure (mutable dataclass fields, private helpers) the Rust shape wins as long as the observable behaviour holds — cost if wrong: none for the app; an interface in a brief may differ and is ledgered when it does.
- Task 1: Ruling: tests compare accept/refuse, loc and type (scope amendment); the message test is kept only because the shared readers already give pydantic's text — a wording-only failure there is not a bug.
- Task 2: Ruling: stubs differ from the brief (given_up takes &mut self; llama_argv's models_max is a required u32; LOCAL_CHAT is a const array of &'static str) — Rust has no default arguments and the window forgets old failures as it answers — no cost.
- Task 2: Ruling: parse_uma also reads ASCII digits only and keeps the index as text (the brief wrote the ruling under parse_devices) — an engine prints no others.
- Tasks 3–5: Ruling: implemented and committed together (one test commit, one feat commit): the launcher, the death signal and the probe share bound_command and the fake engine — cost: a coarser history.
- Task 3: Ruling: LaunchError reads "<OS reason>: <program or folder>", not Python's "[Errno N] …" (scope amendment) — the UI shows it inside the engine's message; nobody parses it.
- Task 3: Ruling: a file with the exec bit that is no program is handed to /bin/sh by execvp and exits at once with a failure, where Python refused the start — the supervisor sees an engine that exited before answering, with the same advice (see the log) — cost: a less direct message for a corrupted binary.
- Tasks 8–9: Ruling: the fakes live in tests/local_services_support (not local_support, which Task 6's agent was still writing) — no cost.
- Task 8: Ruling: LocalModelsService::cancel returns Result and answers 404 for an unknown key, as Python did and the route documents (the brief listed no 404) — Task 10's contract test reaches it.
- Tasks 8–9: Ruling: idiomatic shape — a shared `Background` handle (abortable, awaitable by many) replaces Python's asyncio tasks for the download, the queue and the engines' restart; a `Release` guard lets the folder go however the queue ends — same observable behaviour.
- Tasks 8–9: Ruling: start takes the folder at its first look (before reading the settings and the disk), not after — a download asked for during those reads is refused 409 rather than racing; reads are milliseconds — cost if wrong: a rare 409 a retry clears.
- Tasks 8–9: Ruling: Settings → Voice now also holds the folder for its download (DOWNLOAD_OWNER), released before its end signal fires — closes the same race against the first run (a_voice_download_and_a_start_at_once_never_download_together) — cost if wrong: none seen; speech_service*/speech_api green.
- Tasks 8–9: Ruling: a Start refused at the second look or whose answer fails restores the previous queue's items (Python kept them) — the agent's two tests pin it.
- Tasks 8–9: Ruling: tests and feat committed with `pub mod engines;` held out of mod.rs (Task 6's stub stays uncommitted) so each commit builds alone.
- Tasks 6–7: RED from the testing agent: engine_supervisor 40, engine_requests 59 (98/99 failing on `not implemented`). Ruling: Python line 1390 split — `nothing_starts_after_close` (start only) in engine_supervisor, `nothing_is_ensured_or_changed_after_close` in engine_requests — so Task 6 could go GREEN alone; implemented together anyway.
- Tasks 6–7: Ruling: the inherent methods take `&self` (not `self: &Arc<Self>`); the supervisor keeps a `Weak<Self>` (Arc::new_cyclic) to spawn runners, so `Engines::models_changed(&self)` delegates — callers on `Arc` are unchanged — cost if wrong: none.
- Tasks 6–7: Ruling: idiomatic shape — one std Mutex over all mutable state (closed and both engines: every closed check and the spawn/launch/restart it guards sit under it), one `watch` channel as Python's per-engine `changed` events, runner lives identified by an id (a stale runner records nothing), an `Attempt` guard counting `finished` in the same lock step as the outcome, a `Request` guard whose Drop spawns the stop on a TaskTracker holding the engine's lock (close waits for the tracker), stop_process via timeout(STOP_GRACE_S) then kill instead of a 0.1 s poll — same observable behaviour.
- Tasks 6–7: Ruling: the preset is written with std::fs in place (a few lines) — tokio::fs would go through the blocking pool, which the paused clock does not see — cost if wrong: a sub-millisecond blocking write on a worker.
- Tasks 6–7: Ruling: `start` with ModelsError::Closing answers Ok and starts nothing; status message after a give-up is the failure message, "Gave up the … engine after repeated failures: …" is the WARN line (Python).
- Task 11: Ruling: the router-serving fake launcher goes into tests/wiring_support/mod.rs, not local_support/mod.rs, which the Tasks 6–7 audit is editing concurrently — same role, no cost. Stubs: Overrides {launcher, probe, system, files}, StartError::{LocalModelsDir, Engines}, local_files_spec (unimplemented).
- Tasks 6–7: Ruling: also fixed, found by reading (no test): a runner ending its backoff between close's two steps logged "Restarting it in 1 s" — attempts now tell `Failure::Closing` from a failure and record nothing for it; a request closed out is left `stopped`; `not_running` (the ensured adapters' health answer) reads state and reason in one lock step; the dead current-task check in stop removed — cost if wrong: none observable.
- Tasks 6–7: Ruling: overlapping model changes fixed though inherited (cheap: one mutex) — the speech, setup and local-models services each spawn models_changed, so overlap is reachable.
- Tasks 6–7: Ruling: committed together (Task 6 and 7 share engines.rs and were implemented in one pass).
- Task 10: Ruling: Task 10's container.rs (the four Option fields) committed from a snapshot, apart from Task 11's wiring in the same file — commit.sh gained `<path>=<source>` — cost if wrong: none (verified alone by verify.sh m4-t10).
- Task 11: Ruling: SpeechService close vs Cancel decided by one `stopping` AtomicU8 (compare_exchange, first wins): close aborts and keeps a resumable partial; a Cancel already removing files is waited for, not cut short — cost if wrong: a close racing a Cancel keeps the partial the Cancel meant to remove (shutdown only).
- Task 11: Ruling: the Spawner is created only when the launcher or the hardware probe is not overridden, and Resources holds it (dropped last) — cost if wrong: none observable.
- Task 12: Ruling: the brief's additions to local_wiring.rs go to tests/local_shutdown.rs (Task 11's auditor edits local_wiring.rs concurrently); `the_router_key_goes_to_the_router_only` is already Task 11's — cost if wrong: none.
- Task 11: Ruling: speech_api's milestone-2 interim test replaced by `local_mode_wires_its_own_speech_and_keeps_the_partial` — the interim ruling ended with this task.
- Task 11: Ruling: `local_wiring::a_too_big_model_shows_the_provider_error_load_accepted` failed once under heavy parallel load (line 494, the router's loads) and passed in 61 runs after (incl. 4 concurrent) — suspected free_port's bind-release-bind race between test processes; handed to Task 12's auditor — cost if wrong: a real intermittent warm-up miss in the app (the conversation still works; its model loads at the first reply).
- Task 12: Ruling: `ws_shutdown::a_shutdown_while_the_client_has_stopped_reading_still_closes_the_conversation` (milestone 3, Docker mode, paused clock) failed once in a full run under heavy parallel load ("the shutdown took 22.25s" virtual) and passes 6/6 alone — the paused clock auto-advances while blocking note writes run; untouched by Task 12's Docker path — cost if wrong: a real slow shutdown in Docker mode.
- Task 12: Ruling: the engines' ports are chosen once per api life (free_port: bind :0, release, the engine binds later), inherited from Python; the auditor confirmed the race (≈1e-4 per reservation under churn; recognition's port can stay unbound for hours) and that it explains both local_wiring flakes — not fixed in M4: a fix (a new port per launch, the adapters reading the base URL per request) touches the router, voice, recognition, chat and the environment provider's URL — cost if wrong: rarely, an engine cannot bind and stays failed until the app restarts; another program on that port would receive the router key. Carried to M5's list.
- Task 13: Rulings (testing agent's, accepted): engines_support reads/writes the Python suite's HF cache layout (no second download); one api per test behind a serial() mutex; the api-level lifetime tests live in engines_lifetime (so CI's Windows step runs them); the Rust api gets HF_ENDPOINT at a dead port instead of HF_HUB_OFFLINE; every local-api test asserts no ERROR/panic in api.log; added `the_router_key_reaches_the_router_only`.
- Task 13: Ruling: no retry when llama.cpp's router answers "failed to load" after its own instance lost a port race (seen once under load) — Python did not retry — cost if wrong: a rare first voice/chat request fails with a 502 and the next one works.
- Task 14: Ruling: the two download flows take ~4–5 s longer on the Rust debug build (the first run polls ~9 s vs ~2 s) — suspected unoptimised dependencies in the dev profile hashing each file's sha256; not acted on in M4 — measured with a release build in M5's measurements — cost if wrong: a real download slowdown in the shipped app.
- Final: Ruling: a Cancel of one whisper.cpp model removes every orphan .incomplete in the shared ggerganov/whisper.cpp folder, another model's kept partial included (model_files.rs, milestone 2, as Python's) — stands for M4 — cost if wrong: that other model downloads again from zero.
- Final: Ruling: a kept partial is invisible after a relaunch until the learner retries; setup's 507 check skips a model with any kept partial; a setup Cancel during an in-flight Start does nothing; uninstall does not check another service's download of the same model; the first-run screen after a relaunch lists only the voice items — all as Python's, the UI never reaches the races — stand — cost if wrong: hidden GBs on disk, a late 'not enough space' after the voice downloads.
- Final: Ruling: the engine-restart tasks spawned by setup, local models and speech are not aborted on drop — they do nothing after engines.abort() (the supervisor's closed flag) — stands — cost if wrong: none observable.
- Final: Ruling: on Windows a partial may survive a Cancel while a blocking hash still holds it open (hf_download, milestone 2) — stands — cost if wrong: a stale partial the next download resumes or replaces.
- Final: Ruling: the engines reviewer's declined items stand: llama.cpp ends its own instances after a SIGKILL (covered by engines_lifetime); the preset in LF on Windows (llama.cpp reads both); non-UTF-8 model paths written lossily (a Python-quirk difference); stop_process waiting forever on an unkillable process (inherited; the lifeline's forced exit bounds it); a panicking runner (not expected; the embedded build aborts); ram_mb read inline in gpus() (a fast /proc read, as Python) — cost if wrong: rare, not reachable by the app's normal use.
- Final: Ruling: the wiring reviewer's declined items stand: key_hint shows the router key's last 4 of 43 characters (Python parity); the warm-up awaited inline in session_models (Python's _warm); local chat's 30 s read timeout (Python's timeout_s=30); notebook.close vs engines.close ordering inside join! (one ERROR line and a retry next launch at worst); ~1 s margin under the forced exit (milestone 3's arithmetic) — cost if wrong: a slow first conversation start, a rare extra ERROR line.
- Final: Ruling: E2 (`Launch` derived Debug holding the key) fixed without a test — the type is private and nothing prints it; the derive's removal compiles, so nothing used it — cost if wrong: none.
- Final: Ruling: W1 (TCP_NODELAY) fixed without a test — the testing agent found no deterministic external observation (ss and /proc show no difference; getsockopt on the server's fd needs unsafe), only timing, which is ruled out as flaky; verified by reading server.rs (`tap_io` sets it on each accepted TcpStream, a failure logged at DEBUG) — cost if wrong: Nagle's delay on the conversation's small frames.

### Deferred minors

- setup `start` spawns its queue under its own lock; a spawn refused at runtime shutdown drops `Hold` there, which re-locks → that worker hangs until the lifeline's forced exit (tiny window). Fix: spawn first, then lock and store the task.
- setup's "second look" at progress() can no longer fire (take() checks under the same lock); reword its comment as defensive.
- speech.rs `abort_download` doc still says the drop guard removes what it wrote (local mode keeps a resumable partial).
- speech's `stopping: AtomicU8` + three constants could be `OnceLock<StopBy>` with an enum.
- local models' close does not wait for an engine restart in flight (setup's does); harmless (the supervisor checks closed).
- downloads' reservation is a process-wide static keyed by the folder Arc's address; a shared gate injected into the three services would be more idiomatic; reserve/release/busy are test-only now.
- close() is not a strict barrier for a launch already in flight (the attempt stops it itself, up to STOP_GRACE_S; in production Resources' Drop calls abort() right after, which kills it at once); the spawner could skip a job whose caller is gone (`reply.is_closed()`).
- a router being blocked (a path with ';') reads as Running during its stop; requests get HTTP errors instead of the blocked reason (as Python's).
- Windows exited() relies on JobObject being the last child-wrapping wrapper — pin it with a comment; models_changed is not cancel-safe alone (every caller spawns it) — say so in its doc.
- the `_spawner` field's comment overstates the field order (the launcher and the probe hold the same Arc).
- engine_models maps a non-storage SpeechServiceError to StorageError::Database (unreachable today).
- Option<LocalServices> into a 5-tuple is verbose; the 8 local routes are listed four times (contract.rs guards them).
