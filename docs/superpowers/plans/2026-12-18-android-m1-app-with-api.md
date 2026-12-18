# Android milestone 1: the app with the api inside — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An APK the maintainer installs from a GitHub prerelease (`android-m1`) in which "This phone" runs `vt-api` inside the app, with notebook, library and keys on the phone, and typed conversations through an API key.

**Architecture:** The Tauri crate joins the root Cargo workspace and links `vt-api` as a library. A new feature, `embedded-backend`, starts the api on `127.0.0.1` and a free port inside the app, guarded by a per-launch token. It speaks the desktop's `local-backend` protocol, so the UI's Settings → Backend works with a new `this_phone` choice. JNI code lives in `vt-os`, the crate that is allowed `unsafe`: the platform verifier and the Keystore-wrapped master key.

**Tech Stack:** Rust 1.99 (axum, tokio, rustls-platform-verifier 0.7.1, jni 0.22, ndk-context 0.1.1), Tauri 2.12, Kotlin (Android Keystore), React/TypeScript (Vitest), GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-18-android-app-design.md` (milestone 1 of its four).

## Global Constraints

- No C dependencies beyond `ring` and `libsqlite3-sys`; new dependencies at least 2 weeks old and pinned exactly (`=x.y.z`); prefer versions already in a `Cargo.lock`.
- Idiomatic Rust, not a port; no `.clone()` abuse. `vt-api` and the Tauri crate keep `unsafe_code = "forbid"`; `unsafe` only in `vt-os`, per module with `allow(unsafe_code)`.
- Roles: the implementer writes only implementation code. A testing agent writes every test (RED before the implementation, then an audit) and touches only test files.
- APK: arm64 (`aarch64-linux-android`), minSdk 24, targetSdk 37.
- API keys and the api token only in the encrypted settings database or in memory; never in configs, logs, commits or test output (only obviously fake keys in tests).
- "This phone" sends no audio anywhere in this milestone and makes no speech request: typed turns only, with voice replies off.
- Desktop all-in-one, client builds and Docker keep working as before; their tests stay green.
- Commits: Conventional Commits with scopes `api`, `desktop`, `ui`, `ci`, `deps`, `docker`, `docs`; header ≤ 100 characters; end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Cargo runs `--offline --locked` where the network is not needed; format with `rustfmt --edition 2024`.

## Review Focus

1. **A typed turn with no speech engine anywhere:** the reply text appears, and the phone shows no voice error and makes no TTS, STT or speech-status request. Pinned in Task 5 (integration) and Task 7 (UI).
2. **A wrapped master key the Keystore can no longer open** (data restored to a new phone, Keystore reset): the app still starts. The unreadable database is moved aside with its `-wal` and `-shm`, a new key is made, the learner is told the saved provider keys must be entered again, and the notes are kept. Pinned in Task 5.
3. **Another app on the phone calling the loopback port:** no token, a wrong token, or the token in the wrong place all get `401`. The UI's own CORS preflight (asking for `Authorization`) still works, a WebSocket without the token is refused, and the token never reaches `api.log`. Pinned in Task 2.
4. **Leaving and returning to the app mid-conversation:** the conversation is ended once (its note written once). On return, the practice page starts a fresh conversation, not a duplicate. Pinned in Task 7.
5. **Switching to "Another server" and back:** the embedded api stops, so no two apis share a database, and returns with the same data and a new token. A switch while it is still starting waits for it. Pinned in Task 5.

---

### Task 1: The Tauri crate in the root workspace

**Files:**
- Modify: `Cargo.toml` (members, profile), `Cargo.lock` (merged), `services/api/Cargo.toml` and `packages/contracts/Cargo.toml` (align the `serde` pin with the desktop's `=1.0.229`), `apps/desktop/src-tauri/Cargo.toml` (drop its `[profile.release]`; inherit `[workspace.lints]` where they match; **keep its literal `version = "…"`**, which `scripts/version.py` reads and writes)
- Delete: `apps/desktop/src-tauri/Cargo.lock`
- Modify, the api's command set (it must never compile Tauri):
  - `justfile`: every `--manifest-path {{ tauri_manifest }}` recipe (`check-rust`, `test-rust`, …) becomes `-p voice-tutor-desktop`; `test-api-rs`, `test-fast` and the api's clippy recipes add `--exclude voice-tutor-desktop`; `cargo deny --locked check bans` gets `--exclude voice-tutor-desktop` (its graph has `cc` and `pkg-config` through Tauri's Linux and Windows deps); `cargo fmt --all` stays as is (it has no `--exclude` and covers both crates); the two coverage runs write distinct files (`target/lcov-desktop.info`, `target/lcov-api.info`).
  - `.pre-commit-config.yaml`: the `clippy-api` and `cargo-test-api` pre-push hooks add `--exclude voice-tutor-desktop`.
  - `.github/workflows/ci.yml` and `apps.yml`: `apps/desktop/src-tauri/target/…` becomes `target/…`; the lcov file names above; the deny command.
  - `.github/actions/setup-rust`: its default `workspaces` (today `apps/desktop/src-tauri`) points the cache at the root `target/`.
  - `.github/dependabot.yml`: the cargo entry's `directories` keeps only `/`.
- Modify, the api's Docker image (`services/api/Dockerfile`, `.dockerignore`): un-ignore `apps/desktop/src-tauri/Cargo.toml`, COPY it, and create empty `apps/desktop/src-tauri/src/lib.rs` and `src/main.rs` stubs before `cargo build --locked -p vt-api` (cargo loads every member's manifest and target paths; the Dockerfile already stubs `fake_engine.rs` this way). Check `scripts/bundle_backend.py`'s `cargo metadata` too.
- Test: the existing suites (no new test files; config only)

**Interfaces:**
- Produces: package `voice-tutor-desktop` is a member of the root workspace; `cargo … --workspace --exclude voice-tutor-desktop` is the api's set; one `target/` at the root.

- [ ] **Step 1: Merge the lockfiles without new versions.** Add `apps/desktop/src-tauri` to `members` and remove it from `exclude`. Concatenating the two locks does not work (duplicate entries). Instead:
  1. For each crate and semver-compatible line, keep the highest version found in either old lock (a script over both `[[package]]` lists, run from the scratchpad).
  2. Align the `serde` pins (`=1.0.229` everywhere).
  3. Run `cargo metadata --offline` **without** `--locked` once to write the lock.
  4. Then `cargo metadata --offline --locked` passes.
- [ ] **Step 2: Check that no version is new.** Run `cargo tree --workspace -e normal,build --prefix none | sort -u`. Every `name vX.Y.Z` must appear in one of the two old lockfiles (`git show HEAD:Cargo.lock`, `git show HEAD:apps/desktop/src-tauri/Cargo.lock`). Expected: none outside both. Any forced unification gets a ledger `Ruling:` (the `serde` pin is one).
- [ ] **Step 3: One release profile.** Keep the root `[profile.release]` and drop the desktop's. Ruling (ledger it): no `panic = "abort"`, because the api catches handler panics (`catch_unwind` in `app.rs`) and the app now runs the api in-process.
- [ ] **Step 4: Update the recipes, hooks, CI, Dependabot and Docker files** as listed in Files.
- [ ] **Step 5: Verify.**
  - `just check-rust` and `just test-rust` (the desktop), `just test-api-rs` (includes the deny check → "bans ok"), `cargo test --workspace --exclude voice-tutor-desktop --offline --locked`.
  - `cargo build -p vt-api --lib --target aarch64-linux-android` with the NDK variables the CI uses.
  - `docker build -f services/api/Dockerfile .` (network: `dangerouslyDisableSandbox`). Expected: builds.
  - `cargo tree -p vt-api | grep -c tauri` → 0; `tests/c_dependencies.rs` green.
  - Expected: all pass.
- [ ] **Step 6: Commit.** `build(deps): the desktop shell joins the root workspace` (scope `deps`; the Docker change may be its own `build(docker): …` commit).

### Task 2: The api's per-launch token

**Files:**
- Modify: `services/api/src/config.rs` (field), `services/api/src/app.rs` (`AppState`, `dispatch`), `services/api/src/http/ws.rs` (token on upgrade), `services/api/src/http/cors.rs` (allow `Authorization` in the preflight when a token is set), `services/api/src/server.rs:283-308` (redact `token=` from the access line), `services/api/Cargo.toml` (`subtle = "=2.6.1"`, already in the lock)
- Create: `services/api/src/http/token.rs`
- Test: `services/api/tests/api_token.rs` (testing agent)

**Interfaces:**
- Produces: `Settings.api_token: Option<Secret>` (default `None`; env `VT_API_TOKEN`). `pub(crate) fn token::allowed(expected: &Secret, headers: &HeaderMap, query: Option<&str>, websocket: bool) -> bool`.
- With `api_token` set, every request needs it, as `Authorization: Bearer <token>` on HTTP and as `token=<token>` in the WebSocket's query string. Exception: a CORS preflight (`OPTIONS` with `Access-Control-Request-Method`) needs no token, and its allowed headers then include `Authorization`. Without the token: `401`, JSON `{"detail":"Not authenticated"}`, header `WWW-Authenticate: Bearer`. For an upgrade, the `401` comes before the handshake. With `api_token` unset, nothing changes (the preflight's allowed headers stay as today).
- The access log line never shows a `token` query value: `token=<redacted>`.

- [ ] **Step 1: Testing agent writes RED tests** in `tests/api_token.rs`, against `server::start` with `api_token = Some(Secret::new("fake-token-0123".into()))`:
  - `requests_without_the_token_get_401`: GET `/healthz` and GET `/v1/learner` with no `Authorization` → 401, the body and header above.
  - `a_wrong_or_misplaced_token_gets_401`: `Bearer wrong`, `bearer fake-token-0123` with a lowercase scheme (accepted: the scheme is case-insensitive), the token in the HTTP query string (refused), `Basic …` (refused).
  - `the_token_opens_every_route`: `/healthz` 200 and `/v1/learner` 200 with the header.
  - `a_preflight_needs_no_token_and_allows_authorization`: `OPTIONS` from `http://tauri.localhost` with `Access-Control-Request-Method: GET` and `Access-Control-Request-Headers: authorization, content-type` → 200, no `401`, and `access-control-allow-headers` includes `Authorization`.
  - `a_websocket_needs_the_token_in_its_query`: `/ws/session` upgrade without `token` → 401 and no upgrade; with `?token=fake-token-0123` → upgraded.
  - `without_a_token_setting_nothing_changes`: `api_token = None` → `/healthz` 200 with no header; the preflight's allowed headers are as before.
  - `the_token_is_never_logged`: the api's log for a refused request, an accepted request, an HTTP request with `?token=fake-token-0123`, and an accepted WebSocket upgrade does not contain `fake-token-0123`.
- [ ] **Step 2: Run it.** `cargo test -p vt-api --offline --locked --test api_token`. Expected: FAIL (no field `api_token`).
- [ ] **Step 3: Implement.** Add `api_token` to `Settings` (`defaults()` → `None`; `from_values` reads `api_token`). Add `token::allowed`, comparing in constant time with `subtle::ConstantTimeEq` (ring's `verify_slices_are_equal` is deprecated in 0.17.14). In `dispatch`, after the trusted-hosts check: preflight first, then refuse without the token. Allow `Authorization` in `cors.rs` when the token is set. Redact the query in the access line.
- [ ] **Step 4: Run.** `cargo test -p vt-api --offline --locked --test api_token` then `cargo test --workspace --exclude voice-tutor-desktop --offline --locked`. Expected: PASS; whole suite green.
- [ ] **Step 5: Commit.** `feat(api): a per-launch token guards the api when it runs inside the app`.

### Task 3: Android's JNI calls in vt-os, and the phone's trust

**Files:**
- Create: `packages/os/src/android.rs`
- Modify: `packages/os/src/lib.rs`, `packages/os/Cargo.toml` (android-only deps `jni = "=0.22.4"`, `ndk-context = "=0.1.1"`, `rustls-platform-verifier = "=0.7.1"`, `thiserror = "=2.0.21"`), `services/api/Cargo.toml` (android: `rustls-platform-verifier = "=0.7.1"`, `vt-os`), `services/api/src/adapters/http_client.rs:256` (the android branch)
- Test: build checks only (no Android runtime in CI until milestone 4; noted in the ledger)

**Interfaces:**
- Produces (all `#[cfg(target_os = "android")]`, in `vt_os::android`):
  - `pub fn init_trust() -> Result<(), AndroidError>` initialises rustls-platform-verifier from the app's context (`ndk_context::android_context()` → `JavaVM::from_raw`, `JObject::from_raw` → `rustls_platform_verifier::android::init_with_env`). Idempotent.
  - `pub fn trust_ready() -> bool`: `true` once `init_trust` has succeeded (a private `OnceLock`/`AtomicBool`). The verifier's own state is private and its first handshake panics when uninitialised, so callers check this.
  - `pub fn keystore_wrap(key: &[u8]) -> Result<Vec<u8>, AndroidError>` and `pub fn keystore_unwrap(wrapped: &[u8]) -> Result<Vec<u8>, AndroidError>` call the Kotlin class `io.github.generalerdon.voicetutor.KeyVault`'s static `wrap(Context, ByteArray): ByteArray` and `unwrap(Context, ByteArray): ByteArray`, loaded through the context's class loader. Kotlin exceptions become `AndroidError::Java(String)` (the exception's class and message, never key bytes).
  - `#[derive(Debug, thiserror::Error)] pub enum AndroidError { Jni(String), Java(String) }`.
- `vt-api` on android: `http_client`'s `TLS` `LazyLock` uses `rustls_platform_verifier::Verifier` when `vt_os::android::trust_ready()`, else the bundled Mozilla roots with a `tracing::warn!`. The app calls `init_trust` before the api starts (Task 5), so the lazy config sees it.

- [ ] **Step 1: Implement `vt_os::android`** with `#![allow(unsafe_code)]`, only around `JavaVM::from_raw` and `JObject::from_raw`, with a `// SAFETY:` comment on each.
- [ ] **Step 2: Implement the android branch** of `http_client.rs`.
- [ ] **Step 3: Verify.** Build `cargo build -p vt-os -p vt-api --lib --target aarch64-linux-android` and run `cargo clippy -p vt-os -p vt-api --lib --target aarch64-linux-android -- -D warnings`, both with the CI's NDK variables. Expected: both clean. Also run `cargo test --workspace --exclude voice-tutor-desktop --offline --locked` and `tests/c_dependencies.rs`: green.
- [ ] **Step 4: Commit.** `feat(api): the phone's own certificate store, and Keystore calls for the app`.

### Task 4: One backend state for the desktop and the phone

**Files:**
- Move: `apps/desktop/src-tauri/src/local/choice.rs` and `state.rs` → `apps/desktop/src-tauri/src/backend/choice.rs` and `state.rs` (and their tests under `src/backend/tests/`), compiled when `local-backend` or `embedded-backend` is on
- Modify: `apps/desktop/src-tauri/src/lib.rs` (`pub mod backend` under those features), `src/local/mod.rs` (imports), `Cargo.toml` (feature `embedded-backend = ["dep:serde_json", "dep:tokio", "dep:vt-api", "dep:vt-os", "dep:ring", "dep:base64"]`; optional deps `vt-api = { path = "../../../services/api", optional = true }`, `vt-os = { path = "../../../packages/os", optional = true }`, `ring` and `base64` at the versions already in the lock)
- Test: `apps/desktop/src-tauri/src/backend/tests/state.rs`, `tests/choice.rs` (testing agent)

**Interfaces:**
- Produces: `backend::state::Choice::{ThisComputer, ThisPhone, AnotherServer}`, serialised `this_computer`, `this_phone`, `another_server`. `backend::state::LocalBackend` gains `pub token: Option<String>` (camelCase `token`; `None` on desktop, where the api has no token). `backend::choice::load(path, default: Choice) -> SavedChoice` (the default is now a parameter: `ThisComputer` on desktop, `ThisPhone` on the phone).

- [ ] **Step 1: Testing agent writes RED tests.**
  - `this_phone_serialises_as_this_phone`: `serde_json::to_value(Choice::ThisPhone)` == `"this_phone"`.
  - `a_saved_this_phone_loads_back`: save then load returns `ThisPhone`.
  - `a_missing_choice_file_gives_the_default_passed`: load with `ThisPhone` gives `ThisPhone`; with `ThisComputer` gives `ThisComputer`.
  - `the_token_is_in_the_ui_json_only_when_set`: `token: Some("t")` → `"token":"t"`; `None` → `"token":null`.
  - The existing state and choice tests move along unchanged.
- [ ] **Step 2: Run.** `cargo test -p voice-tutor-desktop --features local-backend --offline --locked`. Expected: FAIL (no `ThisPhone`).
- [ ] **Step 3: Implement** the move, the variant, the field and the parameter. The desktop passes `ThisComputer` and `token: None`.
- [ ] **Step 4: Run.** `cargo test -p voice-tutor-desktop --all-features --offline --locked` and `cargo clippy -p voice-tutor-desktop --all-targets --all-features -- -D warnings`. Expected: PASS and clean.
- [ ] **Step 5: Commit.** `refactor(desktop): one backend state for the desktop and the phone`.

### Task 5: The embedded backend

**Files:**
- Create: `apps/desktop/src-tauri/src/embedded/mod.rs` (`pub mod settings; pub mod key; pub mod manager;` everywhere the feature is on, plus the Tauri wiring, commands and setup, only under `cfg(all(feature = "embedded-backend", target_os = "android"))`; the wiring is excluded from coverage like `shell.rs`), `embedded/settings.rs`, `embedded/key.rs`, `embedded/manager.rs`
- Modify: `apps/desktop/src-tauri/src/lib.rs` (`pub mod embedded` under the feature), `src/shell.rs` (register the embedded commands and setup only under the android cfg above, so `--all-features` on desktop keeps the `local-backend` set alone). No `capabilities/` change: app commands are not permission-gated here (`build.rs` calls plain `tauri_build::build()`), and the event is already allowed.
- Test: `apps/desktop/src-tauri/tests/embedded.rs`, plus unit tests under `src/embedded/tests/` (testing agent)

**Interfaces:**
- Consumes: Task 2's `Settings.api_token`; Task 4's `Choice::ThisPhone`, `LocalBackend.token`, `choice::load(path, Choice::ThisPhone)`; `vt_api::server::{start, RunningApi}` (`local_addr()`, `shutdown_by(deadline)`); `vt_api::logs::init`; Task 3's `vt_os::android::{init_trust, keystore_wrap, keystore_unwrap}` (android only).
- Produces:
  - `pub fn embedded_settings(data_dir: &Path, key: Secret, token: Secret) -> Settings`, which is `Settings::defaults()` with:
    - `host = "127.0.0.1"`, `port = 0`;
    - `cors_origins = ["http://tauri.localhost", "https://tauri.localhost"]`;
    - `notes_dir = data_dir/notes`;
    - `database_url = format!("sqlite:///{}", data_dir.join("voice-tutor.db").display())`, an absolute path with four slashes;
    - `secret_key = Some(key)`, `keyring = false`;
    - `log_dir = Some(data_dir/logs)`;
    - `api_token = Some(token)`;
    - `local_engines_dir = None`, `speech_models_dir = None`.
  - `pub trait KeyVault: Send + Sync { fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String>; fn unwrap(&self, wrapped: &[u8]) -> Result<Vec<u8>, String>; }` with `AndroidKeyVault` (android, over `vt_os::android`).
  - `pub enum MasterKey { Opened(Secret), New(Secret), Replaced { key: Secret, moved_aside: Option<PathBuf> } }`. `moved_aside` is `None` when there was no database to move.
  - `pub fn master_key(data_dir: &Path, vault: &dyn KeyVault) -> std::io::Result<MasterKey>`, over the file `data_dir/master.key.wrapped`:
    - It exists and unwraps to 32 bytes: `Opened`.
    - It is missing: make 32 random bytes (`ring::rand::SystemRandom`), wrap them, write them atomically (write beside, then rename): `New`.
    - It does not unwrap: rename `voice-tutor.db` to `voice-tutor.db.unreadable-<unix seconds>` if it exists, and its `-wal` and `-shm` with it (`…unreadable-<secs>-wal`, `-shm`), as the api's own move-aside does (`adapters/sql/database.rs:363-412`); a stale `-wal` left behind would replay the old rows into the new database. Then make a new key as above: `Replaced`.
    - The key reaches the api as base64 (the format `Settings.secret_key` takes).
  - `pub fn new_token() -> Secret`: 32 random bytes, base64url without padding.
  - `pub struct EmbeddedManager` with:
    - `pub fn new(data_dir: PathBuf, choice_file: PathBuf, vault: Arc<dyn KeyVault>, emit: Box<dyn Fn(&LocalBackend) + Send + Sync>) -> Self`;
    - `pub async fn start(&self)`;
    - `pub async fn use_this_phone(&self) -> LocalBackend`;
    - `pub async fn use_another_server(&self, server: String) -> Result<LocalBackend, String>`;
    - `pub fn current(&self) -> LocalBackend`.
    - One switch at a time (a `tokio::sync::Mutex`). Stopping uses `shutdown_by(now + 14 s)`. Each start makes a new token. When the key was `Replaced`, `LocalBackend.message` reads: "This phone's saved settings could not be unlocked, so they were reset: enter your AI provider's key again. Your notes are kept."
    - The first `start` installs the api's logger once per process (`vt_api::logs::init` into `data_dir/logs`, its guard kept in a `OnceLock`), as `main.rs` does for the server binary.
  - Tauri commands with the desktop's names, so the UI is shared: `local_backend`, `use_this_computer` (switches to the phone's api), `use_another_server`, `restart_local_backend` (stop, then start) and `open_logs` (the Failed screen in `local-backend-gate.tsx` calls it; on the phone it returns the log path in its error text if the folder cannot be opened). The event `local-backend` is emitted on each change.
  - Setup on android: `init_trust()`, then the data dir from `app.path().app_data_dir()`, then `master_key`, then `start`, all before the web view's first request. The UI reads `local_backend` before loading, as on desktop.

- [ ] **Step 1: Testing agent writes RED unit tests** in `src/embedded/tests/`:
  - `the_settings_put_everything_under_the_data_dir`: every path field is under `data_dir`, `database_url` starts with `sqlite:////`, `port == 0`, `keyring == false`, the token and key are set, and there are no engines.
  - `a_missing_key_is_made_and_wrapped`: with a fake vault (XOR), `New`, the file exists, and a second call gives `Opened` with the same key.
  - `an_unreadable_key_moves_the_database_aside`: with the vault failing on `unwrap` and `voice-tutor.db`, `voice-tutor.db-wal` and `voice-tutor.db-shm` present, `Replaced`; all three are renamed with the `.unreadable-` stamp, no `voice-tutor.db-wal` remains, `notes/` is untouched, and a new key file exists.
  - `a_key_of_the_wrong_length_counts_as_unreadable`: unwrap returns 16 bytes → `Replaced`.
  - `tokens_are_long_and_never_repeat`: 1000 tokens, each 43 characters of base64url, all different.
- [ ] **Step 2: Testing agent writes RED integration tests** in `tests/embedded.rs`, on Linux with the feature on and the fake vault, through `EmbeddedManager::new`, against a stand-in OpenAI-compatible provider (wiremock, the api tests' style):
  - `this_phone_answers_only_with_its_token`: after `start`, `current().url` answers `/healthz` 200 with the token and 401 without it.
  - `a_typed_turn_gets_a_reply_and_no_speech_request`: save a provider with the fake key `sk-fake-test`, open `/ws/session?token=…`, send `session.start` with `speak: false`, then a typed turn. Text deltas arrive, then the turn's end. The stand-in saw the chat request and nothing else (no speech path among its received requests). No `error` event and no `assistant.audio.*` event arrive.
  - `switching_away_stops_the_api_and_back_keeps_the_data`: write a note through the api, `use_another_server("http://192.168.0.10:8080")` → the old port refuses connections, `state == Off`; `use_this_phone()` → a new token (different from before), and the note is still there.
  - `a_switch_during_a_start_waits_for_it`: call `use_another_server` while `start` is still running; no two apis are serving at once (one port answers at most).
  - `a_replaced_key_is_told_to_the_learner`: with a failing vault and an existing database, `current().message` is the copy above.
- [ ] **Step 3: Run.** `cargo test -p voice-tutor-desktop --features embedded-backend --offline --locked`. Expected: FAIL (no `embedded` module).
- [ ] **Step 4: Implement** `settings.rs`, `key.rs` and `manager.rs` from the Interfaces block, then the wiring in `mod.rs` and `shell.rs`.
- [ ] **Step 5: Run.** The same command, then `cargo test -p voice-tutor-desktop --all-features --offline --locked` and clippy with `--all-features -D warnings` on Linux and on `aarch64-linux-android` (`--features embedded-backend`). Expected: PASS and clean.
- [ ] **Step 6: Commit.** `feat(desktop): the phone app runs the api inside itself`.

### Task 6: The Android project: Keystore class, verifier, phone build

**Files:**
- Create: `apps/desktop/src-tauri/gen/android/app/src/main/java/io/github/generalerdon/voicetutor/KeyVault.kt`
- Modify:
  - `gen/android/app/build.gradle.kts` and the project's repositories: rustls-platform-verifier's Android component comes from the remote Maven repository its 0.7.1 README names (`https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/`), at the version of `rustls-platform-verifier-android` in the root `Cargo.lock` (0.2.0). The README's snippets disagree on the group (`rustls` vs `org.rustls`): check which coordinates that repository serves and use one throughout. ProGuard: `-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }` and a keep rule for `KeyVault`.
  - `gen/android/app/src/main/AndroidManifest.xml`: `android:allowBackup="false"` (a restored database cannot be unlocked, Review Focus 2).
  - The Tauri config the phone build uses (`tauri.android.conf.json` with `build.features: ["embedded-backend"]`; this replaces the client APK's config for Android).
  - `justfile`: `android-apk` recipe.
- Test: build verification here; the runtime is checked on the APK (Task 8's list) and by milestone 4's emulator

**Interfaces:**
- Produces: `object KeyVault { @JvmStatic fun wrap(context: Context, key: ByteArray): ByteArray; @JvmStatic fun unwrap(context: Context, wrapped: ByteArray): ByteArray }`.
  - It uses AES-256-GCM under the Android Keystore alias `voice-tutor-master`, created on first use with no user authentication required.
  - The output is the 12-byte IV followed by the ciphertext and tag.
- The `just android-apk` recipe builds `tauri android build --apk --target aarch64` with the embedded backend.

- [ ] **Step 1: Implement** `KeyVault.kt` and the Gradle, manifest and config changes.
- [ ] **Step 2: Verify.** Run `just android-apk` locally (NDK at `~/Android/Sdk/ndk`; Gradle needs the network: `dangerouslyDisableSandbox`). Expected: an APK under `gen/android/app/build/outputs/apk/`. Then check it:
  - `unzip -l` lists `lib/arm64-v8a/libvoice_tutor_lib.so`;
  - `apkanalyzer dex packages` (or `unzip` plus `strings`) shows `KeyVault` and `org.rustls.platformverifier`.
  - If the local Android SDK lacks what Gradle needs, the CI build in Task 8 is the check; ledger it.
- [ ] **Step 3: Commit.** `feat(desktop): the Android project carries the Keystore helper and the phone build`.

### Task 7: The UI on the phone

**Files:**
- Modify:
  - `apps/desktop/src/lib/local-backend.ts` (`choice` adds `'this_phone'`, `token: string | null`)
  - `src/lib/platform.ts` (`backendToken(): string | null`; `resolveBackendUrl` treats `this_phone` like `this_computer`)
  - `src/lib/api/client.ts` (an `onRequest` middleware adding `Authorization: Bearer <token>` when `backendToken()` is set)
  - `src/features/practice/use-conversation.ts` (`sessionUrl` appends `token`; visibility handling)
  - `src/features/settings/server-section.tsx` (labels), `learning-folder-block.tsx` (no folder picker on the phone), `speech-section.tsx` and `settings-page.tsx` (speech section hidden on the phone, with the line "The tutor's voice comes to this phone in the next update.")
  - `src/features/practice/practice-page.tsx` (on the phone: no microphone, no Call, no "Set up the tutor's voice" link, voice replies off, `speak: false`, and `useSpeechStatus()` not called, so no `/v1/speech/status` request; without a key, the notice below)
- Test: the matching `*.test.ts(x)` files (testing agent)

**Interfaces:**
- Consumes: Task 4's `LocalBackend` JSON (`choice: 'this_phone'`, `token`) and Task 5's commands; `useLlmSettings` and `conversationOf` from `features/settings/use-llm.ts`.
- Produces: `export function onThisPhone(): boolean` in `platform.ts` (`localBackend()?.choice === 'this_phone'`).
- Background on the phone: when the page becomes hidden with a conversation open, send `session.end`, then close the socket (the call view's End button only leaves call mode, so it is not the path). When visible again on the practice page, `reconnect()` once.
- No key on the phone: when `conversationOf(settings).provider` is missing or its `api_key_set` is `false`, the practice page shows "Add your AI provider's key in Settings to start practising." with a link to Settings → AI provider, and the composer is disabled.

- [ ] **Step 1: Testing agent writes RED Vitest tests.**
  - `client.test.ts` › `adds the bearer token on the phone`: with the local backend `{choice:'this_phone', token:'fake-token'}`, a request carries `Authorization: Bearer fake-token`. On desktop (`token: null`) no `Authorization` header.
  - `use-conversation.test.ts` › `the session URL carries the token on the phone`: `sessionUrl` → `…/ws/session?token=fake-token` (URL-encoded).
  - `use-conversation.test.ts` › `going to the background ends the conversation once on the phone`: an open conversation and `visibilitychange` to hidden send one `session.end` and close the socket, exactly once even on two hidden events. Back to visible on the practice page opens one new socket. On desktop, hidden does nothing.
  - `server-section.test.tsx` › `the phone offers This phone and Another server`: the radio labels are "This phone" and "Another server"; no "This computer"; no log-folder button.
  - `settings-page.test.tsx` › `the phone hides the speech section and says why`: the voice-update line is shown, with no speech models and no voice picker.
  - `learning-folder-block.test.tsx` › `the phone has no folder picker`.
  - `practice-page.test.tsx` › `the phone types and does not speak`: no microphone button, no Call, no voice set-up link, the composer is present, `session.start` is sent with `speak: false`, and no request goes to `/v1/speech/status`.
  - `practice-page.test.tsx` › `the phone without a key says so and links to the setting`: settings whose conversation provider has `api_key_set: false` → the notice text, a link to Settings → AI provider, and a disabled composer.
  - `setup-gate` stays as is: no first-run screen on the phone. Add a test for that if none covers `this_phone`.
- [ ] **Step 2: Run.** `pnpm --filter @voice-tutor/desktop test -- --run`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement** the changes listed in Files.
- [ ] **Step 4: Run.** `pnpm --filter @voice-tutor/desktop test -- --run`, `pnpm --filter @voice-tutor/desktop lint`, `pnpm --filter @voice-tutor/desktop typecheck` (or the repo's `just check-ui`). Expected: PASS and clean.
- [ ] **Step 5: Commit.** `feat(ui): This phone in Settings → Backend, typed conversations, the token`.

### Task 8: The CI, the prerelease and the docs

**Files:**
- Create: `.github/actions/android-apk/action.yml` (the steps of `apps.yml`'s `android` job: target, project check, signing, build; the signing secrets come in as `inputs`, since a composite action cannot read `secrets`), `.github/workflows/android-prerelease.yml`, `docs/android-m1-try-this.md` (the list to try, used as the release notes)
- Modify: `.github/workflows/apps.yml` (the `android` job uses the action and passes the secrets; the APK now has the embedded backend), `.github/workflows/ci.yml` (Android build check: `vt-os` and the desktop crate with `embedded-backend` for `aarch64-linux-android`, clippy `-D warnings`), `docs/architecture.md`, `docs/development.md` (building and installing the phone app), `docs/roadmap.md` (tick milestone 1's items), `docs/superpowers/specs/2026-12-18-android-app-design.md` (Ruling: `this_phone` choice in place of `this_computer` labelled "This phone"; the UI knows it is the phone from that choice, so no api capability flag)
- Test: the workflow runs (below)

**Interfaces:**
- `android-prerelease.yml`: `on: push: tags: ['android-m*']`. A tag push runs the workflow file from the tagged commit, so it works before the file reaches `master` (a `workflow_dispatch` needs the file on the default branch). The milestone is the tag's suffix (`${GITHUB_REF_NAME#android-m}`, checked to be digits). It builds with the action, then runs `gh release create "$GITHUB_REF_NAME" <apk renamed voice-tutor-android-m${milestone}-arm64.apk> --verify-tag --prerelease --latest=false --title "Android milestone ${milestone} (test build)" --notes-file docs/android-m${milestone}-try-this.md`. Permissions: `contents: write` only for that job. It does not touch `release.yml`'s names or the `latest` release.
- `docs/android-m1-try-this.md`:
  1. Install the APK. It installs over the old client app, with the same signature.
  2. Settings → AI provider: add your key and pick a model.
  3. Practice: type a few turns and check the corrections.
  4. Library and notebook: the conversation's note appears.
  5. Leave the app for a minute mid-conversation and come back.
  6. Settings → Backend: switch to Another server and back.
  7. Report anything odd, with a screenshot.

- [ ] **Step 1: Implement** the action, the two workflows, the CI check and the docs.
- [ ] **Step 2: Verify locally.** `pnpm exec prettier --check .github` (or the repo's YAML lint), and `zizmor .github/workflows` if the pre-commit hook runs it. Expected: clean.
- [ ] **Step 3: Commit.** `ci(ci): the phone's prerelease APK, and the Android build check for the embedded app`.
- [ ] **Step 4: Push and publish** (ask the maintainer first: it publishes). Push `feat/android-app`, then `git tag android-m1 && git push origin android-m1`, and watch the run. Expected: the prerelease `android-m1` exists, is not `latest`, and has the APK attached. `gh release view android-m1 --json isPrerelease,assets` → `true`, one `.apk`.
- [ ] **Step 5:** Give the maintainer the prerelease link and the try-this list.

---

## Execution record

(Filled during execution: rulings, deviations, deferred minors.)

- Plan audit (2026-12-18): 21 findings applied — the preflight allows `Authorization`; the Docker image stubs the desktop member; `cargo deny` excludes it; the lock merge procedure; the token redacted from the access log; `-wal`/`-shm` moved aside; a tag-triggered prerelease; the verifier's remote Maven repository; `trust_ready()`; `subtle` for the comparison; `EmbeddedManager::new` and public modules; the logger installed by the manager; the embedded wiring only on Android; the no-key notice; no speech-status request; `session.end` on background; the hooks, Dependabot, cache, lcov and version details; no capabilities change; `thiserror`, `ring`, `base64` and `open_logs`; secrets as action inputs.
