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
- API keys only in the encrypted settings database; never in configs, logs, commits or test output (only obviously fake keys in tests).
- "This phone" sends no audio anywhere in this milestone: typed turns only, with voice replies off.
- Desktop all-in-one, client builds and Docker keep working as before; their tests stay green.
- Commits: Conventional Commits with scopes `api`, `desktop`, `ui`, `ci`, `deps`, `docs`; header ≤ 100 characters; end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Cargo runs `--offline --locked` where the network is not needed; format with `rustfmt --edition 2024`.

## Review Focus

1. **A typed turn with no speech engine anywhere:** the reply text appears, and the phone shows no voice error and makes no TTS or STT request. Pinned in Task 5 (integration) and Task 7 (UI).
2. **A wrapped master key the Keystore can no longer open** (data restored to a new phone, Keystore reset): the app still starts. The unreadable database is moved aside, a new key is made, the learner is told the saved provider keys must be entered again, and the notes are kept. Pinned in Task 5.
3. **Another app on the phone calling the loopback port:** no token, a wrong token, or the token in the wrong place all get `401`. The UI's own CORS preflight still works, and a WebSocket without the token is refused. Pinned in Task 2.
4. **Leaving and returning to the app mid-conversation:** the conversation is ended once (its note written once). On return, the practice page starts a fresh conversation, not a duplicate. Pinned in Task 7.
5. **Switching to "Another server" and back:** the embedded api stops, so no two apis share a database, and returns with the same data and a new token. A switch while it is still starting waits for it. Pinned in Task 5.

---

### Task 1: The Tauri crate in the root workspace

**Files:**
- Modify: `Cargo.toml` (members, profile), `Cargo.lock` (merged), `apps/desktop/src-tauri/Cargo.toml` (drop its `[profile.release]`; inherit `[workspace.package]` and `[workspace.lints]` where they match)
- Delete: `apps/desktop/src-tauri/Cargo.lock`
- Modify: `justfile` (every `--manifest-path {{ tauri_manifest }}` recipe becomes `-p voice-tutor-desktop`; `test-api-rs` and the api's clippy and fmt recipes add `--exclude voice-tutor-desktop`; lcov path), `.github/workflows/ci.yml` and `apps.yml` (`apps/desktop/src-tauri/target/…` becomes `target/…`), `scripts/version.py` only if it stops finding the desktop version
- Test: the existing suites (no new test files; config only)

**Interfaces:**
- Produces: package `voice-tutor-desktop` is a member of the root workspace; `cargo … --workspace --exclude voice-tutor-desktop` is the api's set; one `target/` at the root.

- [ ] **Step 1: Merge the lockfiles without new versions.** Add `apps/desktop/src-tauri` to `members` and remove it from `exclude`. Seed the root `Cargo.lock` with the desktop lock's `[[package]]` entries, then run `cargo metadata --offline --locked`. Fix only what cargo refuses.
- [ ] **Step 2: Check that no version is new.** Run `cargo tree --workspace -e normal,build --prefix none | sort -u`. Every `name vX.Y.Z` must appear in one of the two old lockfiles (`git show HEAD:Cargo.lock`, `git show HEAD:apps/desktop/src-tauri/Cargo.lock`). Expected: none outside both. Any forced unification gets a ledger `Ruling:`.
- [ ] **Step 3: One release profile.** Keep the root `[profile.release]` and drop the desktop's. Ruling (ledger it): no `panic = "abort"`, because the api catches handler panics (`catch_unwind` in `app.rs`) and the app now runs the api in-process.
- [ ] **Step 4: Update the recipes and the CI paths** as listed in Files.
- [ ] **Step 5: Verify.** Run `just check-desktop` (or its fmt, clippy and test commands), `cargo test --workspace --exclude voice-tutor-desktop --offline --locked`, and `cargo build -p vt-api --lib --target aarch64-linux-android` with the NDK variables the CI uses. Expected: all pass. The api's command set never compiles Tauri (`cargo tree -p vt-api | grep -c tauri` → 0).
- [ ] **Step 6: Commit.** `build(deps): the desktop shell joins the root workspace` (scope `deps`).

### Task 2: The api's per-launch token

**Files:**
- Modify: `services/api/src/config.rs` (field), `services/api/src/app.rs` (`AppState`, `dispatch`), `services/api/src/http/ws.rs` (token on upgrade)
- Create: `services/api/src/http/token.rs`
- Test: `services/api/tests/api_token.rs` (testing agent)

**Interfaces:**
- Produces: `Settings.api_token: Option<Secret>` (default `None`; env `VT_API_TOKEN`). `pub(crate) fn token::allowed(expected: &Secret, headers: &HeaderMap, query: Option<&str>, websocket: bool) -> bool`.
- With `api_token` set, every request needs it, as `Authorization: Bearer <token>` on HTTP and as `token=<token>` in the WebSocket's query string. Exceptions: a CORS preflight (`OPTIONS` with `Access-Control-Request-Method`) is answered as today. Without the token: `401`, JSON `{"detail":"Not authenticated"}`, header `WWW-Authenticate: Bearer`. For an upgrade, the `401` comes before the handshake. With `api_token` unset, nothing changes.

- [ ] **Step 1: Testing agent writes RED tests** in `tests/api_token.rs`, against `server::start` with `api_token = Some(Secret::new("fake-token-0123".into()))`:
  - `requests_without_the_token_get_401`: GET `/healthz` and GET `/v1/learner` with no `Authorization` → 401, the body and header above.
  - `a_wrong_or_misplaced_token_gets_401`: `Bearer wrong`, `bearer fake-token-0123` with a lowercase scheme (accepted: the scheme is case-insensitive), the token in the HTTP query string (refused), `Basic …` (refused).
  - `the_token_opens_every_route`: `/healthz` 200 and `/v1/learner` 200 with the header.
  - `a_preflight_needs_no_token`: an `OPTIONS` preflight from an allowed origin → as without a token, with no `401`.
  - `a_websocket_needs_the_token_in_its_query`: `/ws/session` upgrade without `token` → 401 and no upgrade; with `?token=fake-token-0123` → upgraded.
  - `without_a_token_setting_nothing_changes`: `api_token = None` → `/healthz` 200 with no header.
  - `the_token_is_never_logged`: the api's log for a refused and an accepted request does not contain `fake-token-0123`.
- [ ] **Step 2: Run it.** `cargo test -p vt-api --offline --locked --test api_token`. Expected: FAIL (no field `api_token`).
- [ ] **Step 3: Implement.** Add `api_token` to `Settings` (`defaults()` → `None`; `from_values` reads `api_token`). Add `token::allowed`, comparing in constant time with `ring::constant_time::verify_slices_are_equal`. In `dispatch`, after the trusted-hosts check: preflight first, then refuse without the token.
- [ ] **Step 4: Run.** `cargo test -p vt-api --offline --locked --test api_token` then `cargo test --workspace --exclude voice-tutor-desktop --offline --locked`. Expected: PASS; whole suite green.
- [ ] **Step 5: Commit.** `feat(api): a per-launch token guards the api when it runs inside the app`.

### Task 3: Android's JNI calls in vt-os, and the phone's trust

**Files:**
- Create: `packages/os/src/android.rs`
- Modify: `packages/os/src/lib.rs`, `packages/os/Cargo.toml` (android-only deps `jni = "=0.22.4"`, `ndk-context = "=0.1.1"`, `rustls-platform-verifier = "=0.7.1"`), `services/api/Cargo.toml` (android: `rustls-platform-verifier = "=0.7.1"`), `services/api/src/adapters/http_client.rs:256` (the android branch)
- Test: build checks only (no Android runtime in CI until milestone 4; noted in the ledger)

**Interfaces:**
- Produces (all `#[cfg(target_os = "android")]`, in `vt_os::android`):
  - `pub fn init_trust() -> Result<(), AndroidError>` initialises rustls-platform-verifier from the app's context (`ndk_context::android_context()` → `rustls_platform_verifier::android::init_with_env`). Idempotent.
  - `pub fn keystore_wrap(key: &[u8]) -> Result<Vec<u8>, AndroidError>` and `pub fn keystore_unwrap(wrapped: &[u8]) -> Result<Vec<u8>, AndroidError>` call the Kotlin class `io.github.generalerdon.voicetutor.KeyVault`'s static `wrap(Context, ByteArray): ByteArray` and `unwrap(Context, ByteArray): ByteArray`, loaded through the context's class loader. Kotlin exceptions become `AndroidError::Java(String)` (the exception's class and message, never key bytes).
  - `#[derive(Debug, thiserror::Error)] pub enum AndroidError { Jni(String), Java(String) }`.
- `vt-api` on android: `http_client` builds its rustls config with `rustls_platform_verifier::Verifier` (falling back to the bundled Mozilla roots only if `init_trust` was not called, with a `tracing::warn!`).

- [ ] **Step 1: Implement `vt_os::android`** with `#![allow(unsafe_code)]`, only around `JavaVM::from_raw` and `JObject::from_raw`, with a `// SAFETY:` comment on each.
- [ ] **Step 2: Implement the android branch** of `http_client.rs`.
- [ ] **Step 3: Verify.** Build `cargo build -p vt-os -p vt-api --lib --target aarch64-linux-android` and run `cargo clippy -p vt-os -p vt-api --lib --target aarch64-linux-android -- -D warnings`, both with the CI's NDK variables. Expected: both clean. Also run `cargo test --workspace --exclude voice-tutor-desktop --offline --locked`: green, since Linux is unchanged.
- [ ] **Step 4: Commit.** `feat(api): the phone's own certificate store, and Keystore calls for the app`.

### Task 4: One backend state for the desktop and the phone

**Files:**
- Move: `apps/desktop/src-tauri/src/local/choice.rs` and `state.rs` → `apps/desktop/src-tauri/src/backend/choice.rs` and `state.rs` (and their tests under `src/backend/tests/`), compiled when `local-backend` or `embedded-backend` is on
- Modify: `apps/desktop/src-tauri/src/lib.rs`, `src/local/mod.rs` (imports), `Cargo.toml` (feature `embedded-backend = ["dep:serde_json", "dep:tokio", "dep:vt-api", "dep:vt-os"]`; optional deps `vt-api = { path = "../../../services/api", optional = true }`, `vt-os = { path = "../../../packages/os", optional = true }`)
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
- Create: `apps/desktop/src-tauri/src/embedded/mod.rs` (Tauri wiring: commands and setup; excluded from coverage like `shell.rs`), `embedded/settings.rs`, `embedded/key.rs`, `embedded/manager.rs`
- Modify: `apps/desktop/src-tauri/src/shell.rs` (register under `#[cfg(feature = "embedded-backend")]`), `capabilities/` (the commands, for the phone's window)
- Test: `apps/desktop/src-tauri/tests/embedded.rs`, plus unit tests under `src/embedded/tests/` (testing agent)

**Interfaces:**
- Consumes: Task 2's `Settings.api_token`; Task 4's `Choice::ThisPhone`, `LocalBackend.token`, `choice::load(path, Choice::ThisPhone)`; `vt_api::server::{start, RunningApi}` (`local_addr()`, `shutdown_by(deadline)`); Task 3's `vt_os::android::{init_trust, keystore_wrap, keystore_unwrap}` (android only).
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
    - It does not unwrap: rename `voice-tutor.db` to `voice-tutor.db.unreadable-<unix seconds>` if it exists, then make a new key as above: `Replaced`.
    - The key reaches the api as base64 (the format `Settings.secret_key` takes).
  - `pub fn new_token() -> Secret`: 32 random bytes, base64url without padding.
  - `pub struct EmbeddedManager` with:
    - `pub async fn start(&self)`;
    - `pub async fn use_this_phone(&self) -> LocalBackend`;
    - `pub async fn use_another_server(&self, server: String) -> Result<LocalBackend, String>`;
    - `pub fn current(&self) -> LocalBackend`.
    - One switch at a time (a `tokio::sync::Mutex`). Stopping uses `shutdown_by(now + 14 s)`. Each start makes a new token. When the key was `Replaced`, `LocalBackend.message` reads: "This phone's saved settings could not be unlocked, so they were reset: enter your AI provider's key again. Your notes are kept."
  - Tauri commands with the desktop's names, so the UI is shared: `local_backend`, `use_this_computer` (switches to the phone's api), `use_another_server`, and `restart_local_backend` (stop, then start). The event `local-backend` is emitted on each change.
  - Setup on android: `init_trust()`, then the data dir from `app.path().app_data_dir()`, then `master_key`, then `start`, all before the web view's first request. The UI reads `local_backend` before loading, as on desktop.

- [ ] **Step 1: Testing agent writes RED unit tests** in `src/embedded/tests/`:
  - `the_settings_put_everything_under_the_data_dir`: every path field is under `data_dir`, `database_url` starts with `sqlite:////`, `port == 0`, `keyring == false`, the token and key are set, and there are no engines.
  - `a_missing_key_is_made_and_wrapped`: with a fake vault (XOR), `New`, the file exists, and a second call gives `Opened` with the same key.
  - `an_unreadable_key_moves_the_database_aside`: with the vault failing on `unwrap` and a `voice-tutor.db` present, `Replaced`; the database is renamed with the `.unreadable-` prefix, `notes/` is untouched, and a new key file exists.
  - `a_key_of_the_wrong_length_counts_as_unreadable`: unwrap returns 16 bytes → `Replaced`.
  - `tokens_are_long_and_never_repeat`: 1000 tokens, each 43 characters of base64url, all different.
- [ ] **Step 2: Testing agent writes RED integration tests** in `tests/embedded.rs`, on Linux with the feature on and the fake vault, against a stand-in OpenAI-compatible provider (wiremock, the api tests' style):
  - `this_phone_answers_only_with_its_token`: after `start`, `current().url` answers `/healthz` 200 with the token and 401 without it.
  - `a_typed_turn_gets_a_reply_and_no_speech_request`: save a provider with the fake key `sk-fake-test`, open `/ws/session?token=…`, send `session.start` with `speak: false`, then a typed turn. Text deltas arrive, then the turn's end. The stand-in saw the chat request. No `error` event and no `assistant.audio.*` event arrive, and the api's log has no speech request line.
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
- Modify: `gen/android/app/build.gradle.kts` (rustls-platform-verifier's Android component: its local Maven repository found with `cargo metadata`, as the crate's README shows; ProGuard keep rules for `KeyVault` and the verifier), `gen/android/app/src/main/AndroidManifest.xml` (`android:allowBackup="false"`: a restored database cannot be unlocked, Review Focus 2), the Tauri config the phone build uses (`tauri.android.conf.json`, or the existing one with `build.features: ["embedded-backend"]`; this replaces the client APK's config for Android), `justfile` (`android-apk` recipe)
- Test: build verification here; the runtime is checked on the APK (Task 8's list) and by milestone 4's emulator

**Interfaces:**
- Produces: `object KeyVault { @JvmStatic fun wrap(context: Context, key: ByteArray): ByteArray; @JvmStatic fun unwrap(context: Context, wrapped: ByteArray): ByteArray }`.
  - It uses AES-256-GCM under the Android Keystore alias `voice-tutor-master`, created on first use with no user authentication required.
  - The output is the 12-byte IV followed by the ciphertext and tag.
- The `just android-apk` recipe builds `tauri android build --apk --target aarch64` with the embedded backend.

- [ ] **Step 1: Implement** `KeyVault.kt` and the Gradle, manifest and config changes.
- [ ] **Step 2: Verify.** Run `just android-apk` locally (NDK at `~/Android/Sdk/ndk`). Expected: an APK under `gen/android/app/build/outputs/apk/`. Then check it:
  - `unzip -l` lists `lib/arm64-v8a/libvoice_tutor_lib.so`;
  - `apkanalyzer dex packages` (or `unzip` plus `strings`) shows `KeyVault`.
- [ ] **Step 3: Commit.** `feat(desktop): the Android project carries the Keystore helper and the phone build`.

### Task 7: The UI on the phone

**Files:**
- Modify: `apps/desktop/src/lib/local-backend.ts` (`choice` adds `'this_phone'`, `token: string | null`), `src/lib/platform.ts` (`backendToken(): string | null`; `resolveBackendUrl` treats `this_phone` like `this_computer`), `src/lib/api/client.ts` (an `onRequest` middleware adding `Authorization: Bearer <token>` when `backendToken()` is set), `src/features/practice/use-conversation.ts` (`sessionUrl` appends `token`; visibility handling), `src/features/settings/server-section.tsx` (labels), `src/features/settings/learning-folder-block.tsx` (no folder picker on the phone), `src/features/settings/speech-section.tsx` and `settings-page.tsx` (speech section hidden on the phone, with the line "The tutor's voice comes to this phone in the next update."), `src/features/practice/practice-page.tsx` (on the phone: no microphone, voice replies off, `speak: false`)
- Test: the matching `*.test.ts(x)` files (testing agent)

**Interfaces:**
- Consumes: Task 4's `LocalBackend` JSON (`choice: 'this_phone'`, `token`) and Task 5's commands.
- Produces: `export function onThisPhone(): boolean` in `platform.ts` (`localBackend()?.choice === 'this_phone'`).

- [ ] **Step 1: Testing agent writes RED Vitest tests.**
  - `client.test.ts` › `adds the bearer token on the phone`: with the local backend `{choice:'this_phone', token:'fake-token'}`, a request carries `Authorization: Bearer fake-token`. On desktop (`token: null`) no `Authorization` header.
  - `use-conversation.test.ts` › `the session URL carries the token on the phone`: `sessionUrl` → `…/ws/session?token=fake-token` (URL-encoded).
  - `use-conversation.test.ts` › `going to the background ends the conversation once on the phone`: an open conversation and `visibilitychange` to hidden end it the way the End button does, exactly once, even on two hidden events. Back to visible on the practice page starts one new conversation. On desktop, hidden does nothing.
  - `server-section.test.tsx` › `the phone offers This phone and Another server`: the radio labels are "This phone" and "Another server"; no "This computer"; no log-folder button.
  - `settings-page.test.tsx` › `the phone hides the speech section and says why`: the voice-update line is shown, with no speech models and no voice picker.
  - `learning-folder-block.test.tsx` › `the phone has no folder picker`.
  - `practice-page.test.tsx` › `the phone types and does not speak`: no microphone button, the composer is present, and `session.start` is sent with `speak: false`.
  - `setup-gate` stays as is: no first-run screen on the phone. Add a test for that if none covers `this_phone`.
- [ ] **Step 2: Run.** `pnpm --filter @voice-tutor/desktop test -- --run`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement** the changes listed in Files.
- [ ] **Step 4: Run.** `pnpm --filter @voice-tutor/desktop test -- --run`, `pnpm --filter @voice-tutor/desktop lint`, `pnpm --filter @voice-tutor/desktop typecheck` (or the repo's `just check-ui`). Expected: PASS and clean.
- [ ] **Step 5: Commit.** `feat(ui): This phone in Settings → Backend, typed conversations, the token`.

### Task 8: The CI, the prerelease and the docs

**Files:**
- Create: `.github/actions/android-apk/action.yml` (the steps of `apps.yml`'s `android` job: target, project check, signing, build), `.github/workflows/android-prerelease.yml`, `docs/android-m1-try-this.md` (the list to try, used as the release notes)
- Modify: `.github/workflows/apps.yml` (the `android` job uses the action; the APK now has the embedded backend), `.github/workflows/ci.yml` (Android build check: `vt-os` and the desktop crate with `embedded-backend` for `aarch64-linux-android`, clippy `-D warnings`), `docs/architecture.md`, `docs/development.md` (building and installing the phone app), `docs/roadmap.md` (tick milestone 1's items), `docs/superpowers/specs/2026-12-18-android-app-design.md` (Ruling: `this_phone` choice in place of `this_computer` labelled "This phone"; the UI knows it is the phone from that choice, so no api capability flag)
- Test: the workflow runs (below)

**Interfaces:**
- `android-prerelease.yml`: `on: workflow_dispatch` with input `milestone` (a number, required). It builds with the action, then runs `gh release create "android-m${milestone}" <apk renamed voice-tutor-android-m${milestone}-arm64.apk> --prerelease --latest=false --target "$GITHUB_SHA" --title "Android milestone ${milestone} (test build)" --notes-file docs/android-m${milestone}-try-this.md`. Permissions: `contents: write` only for that job. It does not touch `release.yml`'s names or the `latest` release.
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
- [ ] **Step 4: Push and publish.** Push `feat/android-app`, run `gh workflow run android-prerelease.yml --ref feat/android-app -f milestone=1`, and watch it. Expected: the prerelease `android-m1` exists, is not `latest`, and has the APK attached. `gh release view android-m1 --json isPrerelease,assets` → `true`, one `.apk`.
- [ ] **Step 5:** Give the maintainer the prerelease link and the try-this list.

---

## Execution record

(Filled during execution: rulings, deviations, deferred minors.)
