# The api in Rust, milestone 1 (Foundation): Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** a Rust `vt-api` that starts, opens its settings database, and serves `/healthz`, `/openapi.json`, `/v1/learner` and every `/v1/llm/*` route exactly as the Python api does, with the chat adapters behind them.

**Architecture:** a root Cargo workspace with `packages/contracts` (`vt-contracts`: serde types plus pydantic-compatible request validation) and `services/api` (`vt-api`: library plus binary), next to the Python api, which stays until milestone 5. The api keeps the Python layers (domain, ports, adapters, services, http) and serves the committed `apps/desktop/openapi.json` as its contract. The Tauri crate stays its own workspace in this milestone.

**Tech Stack:** Rust 1.99.1 (edition 2024), axum 0.8.9, tokio 1.54.1, reqwest 0.13.5 (rustls + ring, webpki-roots), rusqlite 0.43.0 (bundled) + rusqlite_migration 2.9.0, RustCrypto (aes-gcm 0.11.1, hkdf 0.13.0, sha2 0.11.1), keyring-core 1.1.0, tracing 0.1.44.

**Spec:** `docs/superpowers/specs/2026-12-10-rust-api-design.md`

## Global Constraints

- **The two roles (the maintainer's standing rule):**
  - A **testing agent** (subagent) writes and audits every test. It only creates or edits test files: `packages/contracts/tests/**`, `services/api/tests/**`, and e2e or fixture files.
  - The **implementer** (main session) only writes implementation code. It never edits a test; a wrong test goes back to the testing agent with the reason.
- **Every task runs this loop:**
  1. The testing agent writes the task's tests (Step 1).
  2. The implementer adds the public signatures with `unimplemented!()` bodies, so the tests compile and fail at run time (RED).
  3. The implementer implements until GREEN.
  4. The testing agent audits the implementation against the Python module and the spec, and adds tests for any gap.
  5. The implementer fixes them.
  6. Two commits: `test(api|contracts): …` by the testing agent's work, then `feat(api|contracts): …`.
- **No inline `#[cfg(test)]` modules.** Tests live in `tests/` directories (integration-test crates) and test public items, so test files and implementation files never mix. Modules and items the tests need are `pub`.
- **Behaviour is the Python api's.**
  - **Translating:** each task names the Python test files to translate. Their assertions, values and messages carry over.
  - **Goldens:** where exact output matters (validation messages, JSON bodies, sealed values), the testing agent may record goldens by running the Python code (`uv run`) into `services/api/tests/golden/` with a committed recorder script. Python leaves the repo in milestone 5; the goldens stay.
- **Dependencies:**
  - Every version is the newest released on or before 2026-11-26 (the two-week rule) and is pinned exactly (`=x.y.z`) in `Cargo.toml`.
  - Versions for this plan: axum 0.8.9, tokio 1.54.1, tower 0.5.3, tower-http 0.7.1, http 1.5.0, reqwest 0.13.5 (`default-features = false`, features `rustls-no-provider`, `stream`, `json`), rustls 0.23.46 (`default-features = false`, features `ring`, `std`, `tls12`), webpki-roots 1.0.12, rusqlite 0.43.0 (`bundled`), rusqlite_migration 2.9.0, aes-gcm 0.11.1, hkdf 0.13.0, sha2 0.11.1, base64 0.23.1, rand 0.10.4, uuid 1.29.3, serde 1 (the version the lockfile resolves), serde_json 1.0.154, url 2.5.9, tracing 0.1.44, tracing-subscriber 0.3.23, futures 0.3.34, bytes 1.12.2, thiserror 2.0.21, async-trait 0.1.92, unicase 2.10.0, chrono 0.4.45, dotenvy 0.15.7, keyring-core 1.1.0, zbus-secret-service-keyring-store 1.0.1 (`crypto-rust`, Linux only), windows-native-keyring-store 1.1.0 (Windows only).
  - Test-only: wiremock 0.6.5, testcontainers 0.28.0, jsonschema 0.63.2 (`default-features = false`), tempfile 3.27.0.
- **C in the api's dependency graph:** only `ring` and `libsqlite3-sys` may build C (`cc`). No aws-lc, OpenSSL, libdbus, CMake, bindgen or pkg-config. Task 10 enforces it.
- **Lints:** `[lints.rust] unsafe_code = "forbid"`; `[lints.clippy] pedantic = "warn"`. `cargo clippy --all-targets -- -D warnings` is clean.
- **Commits:** Conventional Commits with scopes `api`, `contracts`, `ci`, `deps`, `docs`. Each message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- **Secrets:** no API key, master key or sealed value in logs, `Debug` output, error messages or panics. `Secret` redacts its `Debug`.
- **Version string:** `env!("CARGO_PKG_VERSION")`, from `[workspace.package] version = "0.2.0"`.

## Review Focus

1. **A request body the UI never sends:** extra fields, wrong types, `null`, an empty body or broken JSON. It must give a 422 with pydantic's `loc`, `type` and `msg`, never a 400 or a 500, and never echo the input (it may hold a key). *(Task 1 and Task 8 tests.)*
2. **A provider that fails mid-stream:** an SSE `error` event, a dropped connection after the first chunk, or a 200 with a non-SSE body. It must surface as the same `ProviderError` the Python SDKs produced, with the key redacted. *(Task 6 tests.)*
3. **A settings database in a bad state:**
   - a v0.2.0 SQLCipher file at the configured path;
   - an unreadable sealed key;
   - a directory that does not exist yet;
   - two saves at once.

   Expected: the old file is moved aside, an unreadable key reads back as no key with one error log line, folders are created with mode 0700 and files with 0600, and concurrent saves never lose one. *(Task 4 tests.)*
4. **A path or host with spaces and accents** (`VT_LOG_DIR`, `VT_DATABASE_URL`, `VT_SECRET_KEY_FILE`). It must work as on Python. *(Task 2, Task 4 and Task 9 tests.)*
5. **Shutdown while a request streams:** a `/v1/llm/test` waiting on a slow provider when stdin closes. The api stops within the 12 s grace period and the process exits 0; a hang past 20 s exits 1. *(Task 9 tests.)*

---

### Task 1: The workspace and `vt-contracts`

**Files:**
- Create: `Cargo.toml` (workspace root), `packages/contracts/Cargo.toml`, `packages/contracts/src/{lib.rs,health.rs,audio.rs,learner.rs,llm.rs,speech.rs,local.rs,notebook.rs,library.rs,ws.rs,validate.rs}`
- Test: `packages/contracts/tests/{serde_shapes.rs,schema_conformance.rs,validation.rs}`, `services/api/tests/golden/record_validation.py`, `services/api/tests/golden/validation.json`

**Interfaces:**
- Produces:
  - **One Rust type per pydantic model** in `packages/contracts/src/vt_contracts/*.py`. Each has the same name, the same fields in the same order and the same JSON names.
    - **Literals:** `Literal[...]` aliases become enums with `#[serde(rename_all = "snake_case")]` or explicit renames: `CefrLevel` (`"A1"`…), `ProviderKind`, `LlmTask` (derives `Ord` in `LLM_TASKS` order), `SttEngine`, `SpeechKind`, `WireProtocol`, `ApiKeyPolicy`, `LocalTier`, `CorrectionKind`, `ErrorCode`, `NoteKind`, `EntryKind`.
    - **Optional fields:** `Option<T>` fields serialize as `null`; no `skip_serializing_if`.
    - **Free-form JSON:** `JsonValue` maps to `serde_json::Value`.
    - **Timestamps:** `datetime` maps to `chrono::DateTime<chrono::FixedOffset>`, serialized as pydantic does (task 1 goldens show the form).
    - **WebSocket events:** they serialize `v` and `type` always. `ClientEvent` and `ServerEvent` are `#[serde(tag = "type")]` enums.
  - **Constants:** `llm::LLM_TASKS: [LlmTask; 4]`, `llm::ENVIRONMENT_PROVIDER_ID: &str = "environment"`, `ws::PROTOCOL_VERSION: u8 = 1`, `audio::{SAMPLE_WIDTH_BYTES, INPUT_SAMPLE_RATE_HZ, INPUT_FRAME_MS, INPUT_FRAME_SAMPLES, INPUT_FRAME_BYTES, OUTPUT_SAMPLE_RATE_HZ}`, `library::{FILE_TEXT_MAX, LIBRARY_PATH_MAX}`.
  - **`validate.rs`:**
    - `pub enum Loc { Key(String), Index(usize) }`, which serializes as a JSON string or integer.
    - `pub struct Issue { pub loc: Vec<Loc>, pub msg: String, pub kind: String }`, which serializes `kind` as `"type"`.
    - `pub trait FromJson: Sized { fn from_json(value: &serde_json::Value) -> Result<Self, Vec<Issue>>; }`. Its `loc` is relative to the body; the HTTP layer prefixes `"body"`.
    - `pub trait Literal: Sized { fn parse(text: &str) -> Option<Self>; const VALUES: &'static [&'static str]; }`, implemented by every Literal enum.
    - `pub fn literal_issue(values: &[&str], loc: Vec<Loc>) -> Issue`.
  - **`FromJson` impls in this milestone:** `LearnerProfile`, `ProviderCreate`, `ProviderUpdate`, `ProviderConnection`, `TaskInput`, `TaskTestRequest`. Later milestones add the others.
- Consumes: nothing.

- [ ] **Step 1: The testing agent writes the tests.**
  - **`serde_shapes.rs`:**
    - For each model, a JSON value recorded from pydantic (`model_dump(mode="json")`) deserializes into the Rust type and serializes back to an equal `serde_json::Value`. This includes `SessionStart {}` serializing to `{"type":"session.start","v":1,"topic":null,"speak":false}`.
    - `LLM_TASKS == [Conversation, Corrections, Notes, Material]`.
  - **`schema_conformance.rs`:** every sample in `serde_shapes.rs` validates against its component in `apps/desktop/openapi.json` (`#/components/schemas/<Name>`), checked with jsonschema. A test asserts that every component name in the document has a Rust type sampled; the WebSocket unions are checked through `ClientEvent` and `ServerEvent`.
  - **`validation.rs`:** for each `FromJson` body, the 422 issues equal the goldens recorded from pydantic by `record_validation.py`. Cases:
    - a missing field gives `type "missing"`, `msg "Field required"`;
    - an extra field gives `"extra_forbidden"`, `"Extra inputs are not permitted"`;
    - a wrong Literal gives `"literal_error"` with pydantic's quoted list;
    - strings too short or too long, with singular and plural;
    - a pattern mismatch (`ModelName` with a space);
    - a bad URL: not a URL, an `ftp://` scheme, empty;
    - `api_key` with a space gives `"value_error"`, `"Value error, An API key has no spaces or special characters inside: paste it again."`;
    - `TaskInput` with both forms or neither gives `loc []` and `"Value error, …"`;
    - a body that is not an object;
    - `null` for a non-optional field;
    - an integer for a string.

    It also checks normalization: `ProviderCreate.base_url` `"http://localhost:11434/"` reads back as `"http://localhost:11434"`; `api_key` `"  sk-x  "` reads as `"sk-x"`; and `name` is stripped.
  - **Issue order** is the order pydantic reports.
- [ ] **Step 2: RED.**
  - Create the workspace. The root `Cargo.toml` has `[workspace] resolver = "3"`, `members = ["packages/contracts", "services/api"]`, `exclude = ["apps/desktop/src-tauri"]`, and `[workspace.package] version = "0.2.0"`, `edition = "2024"`, `rust-version = "1.99"`, `license = "MIT"`. `services/api` starts as an empty lib so the workspace builds.
  - Add the types and signatures with `unimplemented!()` validators.
  - Run: `cargo test -p vt-contracts`. Expected: `serde_shapes` passes, and `validation` FAILS with "not implemented".
- [ ] **Step 3: Implement `validate.rs` and the six `FromJson` impls.**
  - **Messages** are pydantic-core's, from the goldens.
  - **URL validation:** use `url::Url::parse`, as pydantic-core uses the same crate. Allow only the `http` and `https` schemes, and strip the trailing `/` of the serialized URL.
  - **Lax coercion:** none. JSON types are strict, except that an integer field accepts a float with no fraction, as pydantic does.
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-contracts`. Expected: all pass.
- [ ] **Step 5: Audit, then commit.** The testing agent audits and adds tests; the implementer fixes them.

  ```bash
  git add Cargo.toml Cargo.lock packages/contracts services/api/Cargo.toml services/api/src/lib.rs services/api/tests/golden
  git commit  # test(contracts): …  then  feat(contracts): the HTTP and WebSocket types in Rust
  ```

### Task 2: Configuration (`config.rs`) and `Secret`

**Files:**
- Create: `services/api/Cargo.toml`, `services/api/src/{lib.rs,config.rs,secret.rs}`
- Test: `services/api/tests/config.rs` (translates `tests/unit/test_config.py`)

**Interfaces:**
- Produces:
  - **`secret.rs`:** `pub struct Secret(String)`, with `new(String)`, `expose(&self) -> &str` and `is_empty()`. `Debug` prints `Secret("**********")`; it implements no `Display`.
  - **`config.rs`:**
    - `pub struct Settings`: one `pub` field per `vt_api/config.py` field, same names.
      - **URLs** are `url::Url`.
      - **Paths** are `PathBuf`; `ui_dir`, `speech_models_dir`, `local_engines_dir` and `log_dir` are `Option`.
      - **Secrets:** `llm_api_key` is `Secret`; `secret_key` is `Option<Secret>`.
      - **Enums** come from `vt-contracts`, plus `Profile` and `LogLevel` (`Debug`, `Info`, `Warning`, `Error`, `Critical`) defined here.
    - `impl Settings`:
      - `pub fn from_env() -> Result<Settings, ConfigError>`: the process environment over `./.env`, `VT_` prefix, and an empty value means the default.
      - `pub fn from_vars(vars: &BTreeMap<String, String>) -> Result<Settings, ConfigError>`: pure.
      - `pub fn defaults() -> Settings`.
      - `pub fn local(&self) -> bool`.
    - `pub const DEFAULT_CORS_ORIGINS: [&str; 3]`.
    - `pub struct ConfigError { pub problems: Vec<ConfigProblem> }` and `pub struct ConfigProblem { pub variable: String, pub message: String }`. `Display` is one line per problem: `VT_PORT: <message>`.

- [ ] **Step 1: The testing agent translates `test_config.py`.**
  - It keeps the names, for example `defaults_match_docs`, `reads_vt_prefixed_environment`, `invalid_values_fail_at_startup`, `empty_values_mean_default`, `speech_limits_are_enforced` and `local_mode_paths_may_hold_spaces_and_accents`.
  - It adds:
    - `cors_origins_parse_from_a_json_list`;
    - `booleans_accept_pydantic_spellings` (`true/false/1/0/yes/no/on/off`, any case);
    - `a_dotenv_file_is_read_and_the_environment_wins`;
    - `secrets_never_show_in_debug`: `format!("{settings:?}")` does not contain the key.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test config`. Expected: FAIL (unimplemented).
- [ ] **Step 3: Implement.**
  - **Defaults** are exactly the Python ones, for example `database_url = "sqlite:////data/voice-tutor.db"`, `tts_speed = 0.95` and `max_turn_s = 120`.
  - **Ranges and patterns:**
    - `port` 1..=65535;
    - `llm_temperature` 0..=2;
    - `tts_speed` 0.7..=1.3;
    - `max_turn_s` 30..=300;
    - `learner_l1` matches `^[a-z]{2,3}$`;
    - `stt_gpu_models_root` matches `^/`;
    - `stt_gpu_model` matches `^[^/]+/[^/]+/[^/]+$`;
    - `database_url` matches `^sqlite:///[^?]+$`;
    - `ui_dir` and `local_engines_dir` must be existing directories.
  - **`DEFAULT_GPU_MODEL`** (`"ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"`) lives in `config.rs` until milestone 2 moves it to `domain/speech.rs`.
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test config`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(api)`, then `feat(api): read the VT_* configuration in Rust`).

### Task 3: Sealing and the master key

**Files:**
- Create: `services/api/src/adapters/{mod.rs,secret_box.rs,secret_key.rs,os_keyring.rs}`
- Test: `services/api/tests/{secret_box.rs,secret_key.rs}`, `services/api/tests/golden/{record_sealed.py,sealed.json}`

**Interfaces:**
- Produces:
  - **`secret_box.rs`:**
    - `pub fn derive_key(master: &[u8; 32], purpose: &str) -> [u8; 32]`: HKDF-SHA256, no salt, info `voice-tutor/<purpose>`.
    - `pub struct SecretBox`, with `new(key: [u8; 32])`, `seal(&self, plaintext: &str, context: &str) -> Vec<u8>`, and `open(&self, sealed: &[u8], context: &str) -> Result<String, SecretBoxError>`.
    - The layout is `0x01 | nonce(12) | ciphertext+tag(16)`, with `context` as the associated data.
  - **`secret_key.rs`:**
    - Constants: `KEY_BYTES = 32`, `KEYRING_SERVICE = "voice-tutor"`, `KEYRING_USERNAME = "master-key"`.
    - `pub trait Keyring: Send + Sync`, with `get_password(&self, service, username) -> Result<Option<String>, KeyringError>` and `set_password(&self, service, username, password) -> Result<(), KeyringError>`.
    - `pub enum KeySource { Environment, File, Keyring }`.
    - `pub struct MasterKey { pub value: [u8; 32], pub source: KeySource, pub location: String }`. Its `Debug` hides `value`.
    - `pub fn generate() -> String`.
    - `pub fn load_master_key(environment: Option<&str>, key_file: &Path, keyring: Option<&dyn Keyring>) -> Result<MasterKey, SecretKeyError>`. Blocking; same order as Python.
    - The error text keeps Python's wording, except that the command it suggests is `vt-api generate-key`.
  - **`os_keyring.rs`:** `pub fn usable_keyring() -> Option<Box<dyn Keyring>>`.
    - Linux: keyring-core with the zbus Secret Service store; `None` when no Secret Service answers.
    - Windows: Credential Manager.
    - Other targets: `None`.

- [ ] **Step 1: The testing agent translates `test_secret_box.py` and `test_secret_key.py`.**
  - It adds `opens_a_value_python_sealed`: goldens of `SecretBox(derive_key(m, "columns")).seal(...)`, recorded from Python, open in Rust with the same context, and fail with another context.
  - It adds `a_new_key_file_is_mode_0600_and_never_overwritten` (Unix).
  - It adds `a_failing_keyring_is_an_error_not_a_new_key`.
  - Keyring tests use an in-memory fake `Keyring`; `os_keyring` is not unit-tested.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test secret_box --test secret_key`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - **Nonces:** from `rand::rng()` (OS randomness).
  - **The new key file:** `OpenOptions::new().write(true).create_new(true)` with `mode(0o600)` on Unix; the parent directory is created with 0700.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): seal API keys and find the master key in Rust`).

### Task 4: The settings database

**Files:**
- Create: `services/api/src/adapters/sql/{mod.rs,database.rs,migrations.rs,learner_profile.rs,llm_config.rs}`, `services/api/src/ports/{mod.rs,learner.rs,llm.rs}` (the storage traits only; `ChatModel` arrives in Task 6), `services/api/src/domain/{mod.rs,llm.rs}` (the plain structs only), `services/api/migrations/0001_initial.sql`
- Test: `services/api/tests/sql_storage.rs` (translates the learner-profile and LLM parts of `test_sql_storage.py`; the speech and notebook parts come with their milestones)

**Interfaces:**
- Consumes: `SecretBox`, `derive_key`, `MasterKey` (Task 3); the domain types `SavedLlmSettings`, `RegisteredProvider` and `TaskAssignment`, whose plain structs are defined here in `domain/llm.rs` and whose behaviour comes in Task 5.
- Produces:
  - **`ports::StorageError`:** `thiserror`, wraps the database error; its message never holds a value.
  - **`ports::learner::LearnerProfileRepository`** (async_trait, `Send + Sync`): `load() -> Result<Option<LearnerProfile>, StorageError>` and `save(&LearnerProfile) -> Result<(), StorageError>`.
  - **`ports::llm::LlmConfigRepository`:** `load() -> Result<Option<SavedLlmSettings>, StorageError>`, `save(&SavedLlmSettings)` and `clear()`.
  - **`database.rs`:**
    - `pub struct Database` (holds one `rusqlite::Connection` behind a `std::sync::Mutex`, and `secrets: SecretBox`). Its methods:
      - `pub fn secrets(&self) -> &SecretBox`;
      - `pub async fn run<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, StorageError>`, run on `spawn_blocking`, one operation at a time;
      - `pub fn close(&self)`.
    - `pub fn sqlite_path(url: &str) -> Result<PathBuf, String>`, with Python's message.
    - `pub fn open_database(url: &str, master: &MasterKey) -> Result<Arc<Database>, DatabaseError>`. Blocking.
    - `pub fn write_single_row(tx: &Transaction, table: &str, values: &[(&str, &dyn ToSql)]) -> rusqlite::Result<()>`.
    - `pub const LEGACY_SUFFIX: &str = ".sqlcipher-v0.2"`.
  - **`llm_config.rs`:** `pub fn key_context(provider_id: &str, base_url: &str) -> String`, which returns `llm_providers.api_key|<id>|<base_url>`; `pub struct SqlLlmConfigRepository::new(Arc<Database>)`.
  - **`learner_profile.rs`:** `pub struct SqlLearnerProfileRepository::new(Arc<Database>)`.

- [ ] **Step 1: The testing agent translates the tests and adds:**
  - `a_v02_sqlcipher_file_is_moved_aside_and_a_fresh_database_created`: a file of random bytes at the path. After opening, `<path>.sqlcipher-v0.2` holds the same bytes and the new file starts with `SQLite format 3\0`. If the aside name is taken, `.sqlcipher-v0.2.1` is used.
  - `the_folder_is_0700_and_the_file_0600` (Unix).
  - `an_unreadable_sealed_key_reads_back_as_no_key` (it logs one error naming the provider, never the key).
  - `two_saves_at_once_both_complete`.
  - `paths_with_spaces_and_accents_work`.
  - `pragmas_are_set` (`foreign_keys = 1`, `secure_delete = 1`, `journal_mode = wal`).
  - `the_schema_is_the_python_one_at_revision_0005`: the five tables and their columns, compared with the `PRAGMA table_info` of a database the Python api creates (golden).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test sql_storage`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - **The migration:** `0001_initial.sql` creates `llm_providers`, `llm_tasks`, `learner_profile`, `speech_settings` and `notebook_settings` as `tables.py` defines them. That includes `CHECK (id = 1)` named `ck_<table>_single_row`, `updated_at` with a default of `CURRENT_TIMESTAMP`, and `server_default`s.
  - **`updated_at` on update:** each write sets it explicitly; there are no triggers.
  - **Opening a file:**
    1. Create the folder with mode 0700.
    2. Create the file with 0600 and `chmod` it to 0600 again.
    3. If the file is non-empty and lacks the SQLite header, move it aside and log a `warn!` saying where it went and that the settings must be entered again.
    4. Set the PRAGMAs, then migrate.
  - **Writes** run in one transaction each (`BEGIN IMMEDIATE` is fine with rusqlite).
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the settings database on SQLite`).

### Task 5: The LLM domain (`domain/llm.rs`)

**Files:**
- Modify: `services/api/src/domain/llm.rs` (the Task 4 structs gain their behaviour)
- Test: `services/api/tests/domain_llm.rs` (translates `test_domain_llm.py`)

**Interfaces:**
- Produces, all pure and with the Python names in snake_case:
  - **The presets:** `pub fn presets() -> &'static [ProviderInfo]` (the 7 presets, verbatim, in order) and `pub fn preset(kind: ProviderKind) -> &'static ProviderInfo`.
  - **Constants:** `pub const READ_ONLY_MESSAGE: &str`, `pub const KEY_HINT_MIN_LENGTH: usize = 12`.
  - **Provider errors:**
    - `pub enum ProviderErrorReason { Auth, NotFound, RateLimited, BadRequest, Unavailable, Connection }`.
    - `pub struct ProviderError { pub reason: ProviderErrorReason, pub message: String }`, which implements `Error`.
  - **Messages and connections:**
    - `pub enum Role { System, User, Assistant }`.
    - `pub struct ChatMessage { pub role: Role, pub content: String }`.
    - `pub struct ProviderConfig { pub kind: ProviderKind, pub base_url: String, pub model: String, pub api_key: Secret }`, with `fn protocol(&self) -> WireProtocol`.
  - **Saved settings:**
    - `pub struct RegisteredProvider { pub id, pub name, pub kind, pub base_url, pub api_key: Secret, pub from_environment: bool }`, with `config(&self, model: &str) -> ProviderConfig`.
    - `pub struct TaskAssignment { pub provider_id: String, pub model: String }`.
    - `pub struct SavedLlmSettings { pub providers: Vec<RegisteredProvider>, pub tasks: BTreeMap<LlmTask, TaskAssignment> }`.
  - **The config:**
    - `pub struct LlmConfig`, whose fields are private: providers in registry order, tasks, and `source: Source` (`Environment` or `Saved`).
    - `LlmConfig::new(providers: Vec<RegisteredProvider>, tasks: BTreeMap<LlmTask, TaskAssignment>, source) -> Result<LlmConfig, String>` checks the Python invariants.
    - It also has `providers()`, `provider(id)`, `tasks()`, `source()` and `saved() -> SavedLlmSettings`.
    - `pub struct ResolvedTask { pub provider_id: String, pub provider_name: String, pub config: ProviderConfig }`.
  - **Settings errors:** `pub enum SettingsError`, with these variants:
    - `Invalid(String)`;
    - `UnknownProvider(String)`, whose message is `No provider with id <id>.`;
    - `InUse { message: String, tasks: Vec<LlmTask> }`.
  - **Functions:**
    - `environment_config(kind, base_url: &str, model: &str, api_key: Secret, name: Option<&str>) -> LlmConfig`;
    - `merge_saved(&LlmConfig, &SavedLlmSettings) -> (LlmConfig, Vec<LlmTask>)`;
    - `add_provider(&LlmConfig, &ProviderCreate, new_id: &str)`;
    - `update_provider(&LlmConfig, id: &str, &ProviderUpdate)`;
    - `remove_provider(&LlmConfig, id: &str)`;
    - `assign_task(&LlmConfig, LlmTask, &TaskInput)`.

    Each of the last four returns `Result<LlmConfig, SettingsError>`.
    - `resolve_task(&LlmConfig, LlmTask) -> ResolvedTask`;
    - `provider_config(&LlmConfig, id: &str, model: &str) -> Result<ProviderConfig, SettingsError>`;
    - `listing_connection(&LlmConfig, &ProviderConnection) -> ProviderConfig`;
    - `to_view(&LlmConfig) -> LlmSettingsView`.
  - **Case folding:** names are compared without regard to case with `unicase`.

- [ ] **Step 1: The testing agent translates every test of `test_domain_llm.py`.**
  - The values and messages carry over, for example `"OpenAI needs an API key."`, `"A provider named X already exists."`, and the "used by Conversation, Notes and Material: choose another provider for them first." wording.
  - It adds `names_compare_with_unicode_case_folding` (`"Straße"` vs `"STRASSE"`, as Python's `casefold`).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test domain_llm`. Expected: FAIL.
- [ ] **Step 3: Implement**, one function per Python function, keeping the order rules: tasks always in `LLM_TASKS` order, and providers with the environment's first, then creation order.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the chat providers' rules in Rust`).

### Task 6: The chat adapters

**Files:**
- Create: `services/api/src/adapters/{http_client.rs,sse.rs,provider_errors.rs,anthropic_chat.rs,openai_chat.rs,chat_factory.rs}`
- Modify: `services/api/src/ports/llm.rs` (adds the chat traits)
- Test: `services/api/tests/chat_adapters.rs` (translates `test_chat_adapters.py`, with wiremock 0.6.5 standing in for the providers), `services/api/tests/containers_ollama.rs` (translates `containers/test_ollama_round_trip.py`; `#[ignore = "needs Docker"]`)

**Interfaces:**
- Consumes: `ChatMessage`, `ProviderConfig`, `ProviderError` (Task 5).
- Produces:
  - **The chat traits:**
    - `pub trait ChatModel: Send + Sync`, with `fn stream(&self, messages: Vec<ChatMessage>, max_tokens: Option<u32>) -> BoxStream<'static, Result<String, ProviderError>>` and `async fn list_models(&self) -> Result<Vec<String>, ProviderError>`.
    - `pub trait ChatModelFactory: Send + Sync`, with `fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel>`.
  - **`provider_errors.rs`:**
    - `redact(text, secret: Option<&str>) -> String`;
    - `from_status(status: u16, detail: &str, secret: Option<&str>) -> ProviderError`;
    - `connection_failed(base_url) -> ProviderError`;
    - `timed_out(base_url) -> ProviderError`;
    - `MAX_DETAIL_CHARS = 300`, `MIN_REDACTED_CHARS = 8`.
  - **`http_client.rs`:** `pub fn client(use_proxy: bool) -> reqwest::Client`. It uses rustls with ring and webpki-roots, the user agent `voice-tutor/<version>`, and a connect timeout of 30 s. `use_proxy = false` is `.no_proxy()`, for the loopback router.
  - **`sse.rs`:**
    - `pub struct SseEvent { pub event: Option<String>, pub data: String }`.
    - `pub fn sse_events(body: impl Stream<Item = reqwest::Result<Bytes>> + Send + 'static) -> BoxStream<'static, Result<SseEvent, ProviderError>>`.
  - **The protocols:**
    - `pub const DEFAULT_MAX_TOKENS: u32 = 1024`, `pub const ANTHROPIC_VERSION: &str = "2023-06-01"`.
    - `pub const MEMORY_HINT: &str = "Try a smaller local model in Settings → Language model."`.
    - Three models: `AnthropicChatModel`, `OpenAiChatModel` (with `memory_hint: bool`), and `OllamaChatModel`.
  - **`chat_factory.rs`:**
    - `pub const NO_KEY: &str = "none"`.
    - `pub struct HttpChatModelFactory`, built from `HttpChatModelFactory::new(http: reqwest::Client, local: Option<(String, reqwest::Client)>)`. `local` is the local router's base URL and a client without a proxy.
    - `pub struct HidingChatModelFactory::new(inner: Arc<dyn ChatModelFactory>, base_url: &str, hidden: HashSet<String>)`.
  - **What goes on the wire is what the SDKs sent:**
    - **Anthropic:** `POST {base}/v1/messages`, with headers `x-api-key` and `anthropic-version`. The body is `model`, `max_tokens` (the given value or 1024), and `system` (the system messages joined with `"\n\n"`, left out when empty), then `messages` (without system messages) and `stream: true`. Text comes from `content_block_delta` events whose delta type is `text_delta`. Models come from `GET {base}/v1/models`, paginated with `after_id` while `has_more`, then sorted.
    - **OpenAI:** `POST {base}/chat/completions` with `Authorization: Bearer <key or "none">`. The body is `model`, `messages` and `stream: true`, plus `max_tokens` only when given. Text comes from `choices[].delta.content` until `[DONE]`. Models come from `GET {base}/models`, with ids losing a `models/` prefix, then de-duplicated and sorted.
    - **Ollama:** the root is the base URL without `/v1`; chat goes through the OpenAI path at `{root}/v1`, and models come from `GET {root}/api/tags` (Bearer), sorted by unique `name`.
  - **Timeouts and retries:**
    - The timeout is 30 s to connect and 30 s between reads.
    - There is one retry before the first byte of a response: on a connection error, a timeout, or an HTTP 408, 409, 429 or 5xx. It waits `retry-after-ms` or `retry-after` when at most 60 s, else 0.5 s × jitter in [0.75, 1]; it is skipped when `x-should-retry: false`.
  - **Errors:**
    - A non-2xx response is `from_status(code, "Error code: <code> - <body text>", key)`.
    - A mid-stream error (OpenAI `{"error": …}` data, Anthropic `event: error`) maps as the Python tests pin it.
    - For the local router, a 5xx whose text holds `memory`, `alloc` or `failed to load` gets ` <MEMORY_HINT>` appended.

- [ ] **Step 1: The testing agent translates `test_chat_adapters.py` against wiremock.**
  - It asserts the exact request bodies and headers above.
  - It adds:
    - `no_key_sends_none_never_an_environment_key` (with `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` set in the test's environment, the request carries `none`);
    - `the_key_is_redacted_from_provider_errors`;
    - `a_mid_stream_error_is_a_provider_error`;
    - `a_dropped_connection_after_the_first_chunk_is_a_provider_error`;
    - `retry_once_then_fail`;
    - `retry_after_is_honoured`.
  - `containers_ollama.rs` keeps the real-Ollama round trip with the same image pin as `containers/conftest.py`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test chat_adapters`. Expected: FAIL.
- [ ] **Step 3: Implement.** The SSE parser follows the WHATWG rules the SDKs use: `event:` and `data:` lines, multi-line data joined with `\n`, and a blank line ending the event.
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test chat_adapters`, then `cargo test -p vt-api --test containers_ollama -- --include-ignored` where Docker runs. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): Anthropic, OpenAI and Ollama chat adapters over HTTP`).

### Task 7: The services (learner, LLM, provider gate)

**Files:**
- Create: `services/api/src/services/{mod.rs,learner.rs,llm.rs,provider_gate.rs}`
- Test: `services/api/tests/{llm_service.rs,learner_service.rs,provider_gate.rs}` (translate the three Python files; fakes go in `services/api/tests/support/mod.rs`)

**Interfaces:**
- Consumes: the Task 4 repositories (traits), Task 5 domain, Task 6 `ChatModelFactory`.
- Produces:
  - **`ServiceError`:** `pub enum ServiceError { Settings(SettingsError), Provider(ProviderError), Storage(StorageError) }`.
  - **`LearnerService`:**
    - built with `LearnerService::new(repository: Arc<dyn LearnerProfileRepository>, environment: LearnerProfile, native_language: String)`;
    - `native_language()`, `profile()`, `view() -> Result<LearnerProfileView, StorageError>`, and `save(LearnerProfile)`.
  - **`LlmService`:**
    - built with `LlmService::new(LlmDeps { repository, chat_models: Arc<dyn ChatModelFactory>, environment: LlmConfig, new_id: Arc<dyn Fn() -> String + Send + Sync>, warm_up: Option<WarmUp> })`;
    - `pub type WarmUp = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>`.
    - Methods with the Python names: `presets()`, `config()`, `view()`, `add_provider`, `update_provider`, `remove_provider`, `assign_task`, `reset`, `list_models`, `provider_models`, `test`, `task_model(LlmTask) -> TaskModel`, and `session_models() -> SessionModels`.
    - `TaskModel` and `SessionModels` keep the Python fields, with `Arc<dyn ChatModel>`.
    - Constants: `TEST_TIMEOUT = 60 s`, `MAX_REPLY_CHARS = 300`, `TEST_PROMPT = "Say hello to an English learner in one short sentence."`.
    - Changes are serialised by a `tokio::sync::Mutex<()>`.
    - The default `new_id` is `uuid::Uuid::new_v4().simple().to_string()`.
  - **`ProviderGate`:** `opened(&str)`, `closed(&str)`, `busy(&str) -> bool` and `async wait_free(&str)`, built on `std::sync::Mutex` and `tokio::sync::Notify`.

- [ ] **Step 1: The testing agent translates `test_llm_service.py`, `test_learner_service.py` and `test_provider_gate.py`.**
  - It adds `a_test_that_never_finishes_reports_the_60_s_message` with tokio's paused clock: `"No complete reply within 60 s."`.
  - It adds `two_concurrent_changes_both_persist`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test llm_service --test learner_service --test provider_gate`. Expected: FAIL.
- [ ] **Step 3: Implement**, mirroring `services/llm.py`. Keep `_to_store` (a conversation still on the environment's assignment is not stored) and `_as_loaded`, and the warning log line when a saved task's provider is gone.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the learner and LLM services in Rust`).

### Task 8: The HTTP app (routes, errors, middleware, contract)

**Files:**
- Create: `services/api/src/http/{mod.rs,errors.rs,body.rs,cors.rs,hosts.rs,openapi.rs,health.rs,learner.rs,llm.rs,static_ui.rs}`, `services/api/src/container.rs`, `services/api/src/app.rs`
- Test:
  - `services/api/tests/http_app.rs` (the parts of `integration/test_app.py` about health, CORS, the UI and the database at startup);
  - `services/api/tests/learner_api.rs`, `services/api/tests/llm_api.rs` (translate `test_learner_api.py` and `test_llm_api.py`);
  - `services/api/tests/contract.rs` (replaces `test_openapi.py`).

**Interfaces:**
- Consumes: the Task 7 services, Task 2 `Settings`.
- Produces:
  - **The container:**
    - `pub struct Container { pub llm: Arc<LlmService>, pub learner: Arc<LearnerService> }`, which later milestones extend.
    - `pub struct Resources`: what `build_container` opened (the database, HTTP clients), closed on drop.
    - `pub async fn build_container(settings: &Settings) -> Result<(Arc<Container>, Resources), StartError>`. It is the Docker or development wiring of `container.py`; local mode arrives in milestone 4.
  - **The router:** `pub fn router(settings: &Settings, container: Arc<Container>, local_routes: Option<bool>) -> axum::Router`.
  - **Errors:**
    - `pub enum ApiError { Detail(StatusCode, String), Validation(Vec<Issue>), Body(StatusCode, serde_json::Value), Internal }`, which implements `IntoResponse`.
    - `Internal` answers 500 with the text body `Internal Server Error`.
    - `From<ServiceError>` maps:
      - `UnknownProvider` to 404;
      - `Invalid` to 422 `{"detail"}`;
      - `InUse` to 409 `ProviderInUse`;
      - `Provider` to 502 `{"detail"}`;
      - `Storage` to `Internal`.
  - **Extractors:**
    - `pub struct Body<T: FromJson>(pub T)`. It prefixes `"body"` to issue locations.
      - **Broken JSON:** `{"type":"json_invalid","loc":["body",<character offset>],"msg":"JSON decode error"}`.
      - **A missing body:** `loc ["body"]`, `"missing"`.
    - `pub struct PathLiteral<T: Literal>(pub T)`, giving a 422 with `loc ["path", <name>]`.
  - **The contract (`openapi.rs`):**
    - `pub const DOCUMENT: &str = include_str!("../../../../apps/desktop/openapi.json")`.
    - `pub const LOCAL_PATHS: [&str; 4]`: `/v1/system`, `/v1/setup`, `/v1/llm/local-models`, `/v1/llm/local-models/{key}`. Take them from the document's paths that `http/local.py` serves.
    - `pub fn document(local_routes: bool) -> serde_json::Value`.
    - `pub const ROUTES: &[(&str, &str)]`: method and path template of every route this build serves. `router` is built from the same handlers, and a test keeps the two in step.
  - **Middleware and the UI:**
    - `cors.rs` replicates Starlette's `CORSMiddleware` with `allow_origins` = settings, methods `GET POST PUT PATCH DELETE`, and headers `Content-Type`. A preflight answers 200 `OK`; a disallowed origin, method or header answers 400 with Starlette's text.
    - `hosts.rs` (local mode only) answers 400 `Invalid host header` for any `Host` outside `127.0.0.1` and `localhost`, any port.
    - `static_ui.rs` serves `ui_dir` last, with `index.html` for directories, so API routes win.
  - **Unknown routes:** 404 `{"detail":"Not Found"}`; 405 `{"detail":"Method Not Allowed"}`; a path that matches only with or without a trailing slash answers a 307 redirect, as Starlette does.
  - **Routes in this milestone:**
    - `GET /healthz`, which answers `{"status":"ok","service":"api","version":"0.2.0"}`;
    - `GET /openapi.json`;
    - `GET` and `PUT /v1/learner`;
    - every `/v1/llm/*` route except `local-models`, with the Python status codes and bodies.

- [ ] **Step 1: The testing agent writes the tests.**
  - **The test app:** `tests/support` gets `spawn_app(settings, container) -> TestApp { base_url }`, serving the router on `127.0.0.1:0`; tests call it with reqwest.
  - **Translations:** `test_llm_api.py` and `test_learner_api.py` in full, and the health, CORS, UI and database-at-startup tests of `test_app.py`, for example `the_api_does_not_start_with_the_wrong_key`, which becomes "a corrupt key file stops the start with the file named".
  - **`contract.rs`:**
    - `every_route_served_is_documented`: `ROUTES` ⊆ the document's operations.
    - `the_document_is_served_as_committed` (with `local_routes = true` it equals the file; without, it lacks `LOCAL_PATHS`).
    - `responses_validate_against_their_schemas`: every JSON response the `llm_api` and `learner_api` tests receive validates against the response schema the document gives for that path, method and status. The tests record their responses through a support helper.
    - `not_yet_ported_routes_are_listed`: the documented operations missing from `ROUTES` equal a list kept in the test, which later milestones shrink to empty.
  - **Request bodies:** `a_422_never_echoes_the_body`; `broken_json_is_a_422`; `an_empty_body_is_a_422`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test http_app --test learner_api --test llm_api --test contract`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - The handlers mirror `http/llm.py` and `http/learner.py` one to one, keeping their status codes, for example `DELETE /v1/llm/providers/{id}`, which answers 409 with a `ProviderInUse` body.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): health, learner and LLM routes in Rust`).

### Task 9: The process (binary, logs, lifeline, shutdown, embedding)

**Files:**
- Create: `services/api/src/{main.rs,logs.rs,lifeline.rs,server.rs}`
- Test: `services/api/tests/{logs.rs,lifeline.rs,entrypoint.rs,lifeline_process.rs}` (translate `test_logs.py`, `test_lifeline.py`, `test_entrypoint.py`, `integration/test_lifeline_process.py`; the process tests run the built binary through `env!("CARGO_BIN_EXE_vt-api")`)

**Interfaces:**
- Consumes: `router`, `build_container`, `Settings`.
- Produces:
  - **`logs.rs`:**
    - `pub const MAX_BYTES: u64 = 5 * 1024 * 1024`, `pub const BACKUPS: usize = 3`.
    - `pub fn init(log_dir: Option<&Path>, level: LogLevel) -> std::io::Result<LogGuard>`. It writes to the console always, and to `<log_dir>/api.log` when given, rotated by size to `api.log.1` … `api.log.3`.
    - The file line format is Python's: `2026-12-10 14:24:00,123 INFO vt_api::services::llm: <message>`, with the levels named `DEBUG INFO WARNING ERROR`.
    - Each request writes one access line at INFO: `<client> - "<METHOD> <path> HTTP/1.1" <status>`.
  - **`lifeline.rs`:**
    - `pub const FORCE_EXIT_AFTER: Duration = Duration::from_secs(20)`.
    - `pub fn watch_stdin(stream: Option<Box<dyn Read + Send>>, on_end: impl FnOnce() + Send + 'static) -> JoinHandle<()>`. With `None` it reads the process's stdin, and calls back once on EOF, a read error or no stdin.
    - `pub fn force_exit_after(delay: Duration, exit: impl FnOnce(i32) + Send + 'static) -> ForcedExit`, with `ForcedExit::cancel(&self)`. Production passes `std::process::exit`.
  - **`server.rs` (the embedding entry point, for project 2):**
    - `pub const GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(12)`.
    - `pub async fn start(settings: Settings) -> Result<RunningApi, StartError>`. It opens the container, binds `host:port`, and serves in a spawned task.
    - `RunningApi` has `local_addr() -> SocketAddr`, `async shutdown(self) -> Result<(), StartError>` (graceful, then drops `Resources`), and `async wait(self)`.
  - **`main.rs`:**
    - `vt-api`: serve.
    - `vt-api openapi [PATH]`: write the document, or to stdout.
    - `vt-api generate-key`: print a new base64 key.
    - A bad setting exits 1 before binding, printing `ConfigError`.
    - In local mode, `watch_stdin(None, …)` begins the graceful shutdown and `force_exit_after(FORCE_EXIT_AFTER, process::exit)`. Otherwise SIGTERM or Ctrl-C begins it.

- [ ] **Step 1: The testing agent translates the four Python files**, keeping the names, for example `closing_stdin_shuts_the_api_down_gracefully`, `a_shutdown_that_hangs_is_forced_out`, `docker_mode_runs_on_without_a_stdin`, `local_mode_refuses_other_hosts_over_the_network`, and `main_fails_before_serving_on_a_bad_setting`.
  - It adds `the_graceful_shutdown_outlasts_the_session_close_within_the_app_wait` (12 s > 10 s, 12 s < 15 s; 20 s > 12 s).
  - It adds `start_and_shutdown_in_process` for the embedding API.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test logs --test lifeline --test entrypoint --test lifeline_process`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the vt-api binary with its lifeline and logs`).

### Task 10: Guards in CI and the justfile

**Files:**
- Create: `deny.toml` (root)
- Modify: `justfile` (recipes `check-api-rs`, `test-api-rs`; `check` and `test` include them), `.github/workflows/ci.yml` (a job "API (Rust)"), `.gitignore` if the root `target/` is not covered
- Test: CI itself, plus `services/api/tests/c_dependencies.rs`. That test runs `cargo metadata` and fails if a crate outside `ring` and `libsqlite3-sys` depends on `cc`, `cmake`, `bindgen` or `pkg-config` in the api's graph, for `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc` and `aarch64-linux-android`.

**Interfaces:**
- Consumes: the workspace.
- Produces:
  - `just check-api-rs`: fmt and clippy, `-D warnings`, `--locked`, for both crates.
  - `just test-api-rs`: llvm-cov over the workspace, failing under 95 % of lines, plus `cargo deny check bans`.
  - **The CI job** runs on Ubuntu and Windows (the same matrix rule as `desktop`). It runs both recipes, the container tests (`--include-ignored`, Ubuntu only), and `cargo build -p vt-api --lib --target aarch64-linux-android` with the NDK the runner image ships (`$ANDROID_NDK_LATEST_HOME`). It uploads the lcov report with the `api-rs` flag.

- [ ] **Step 1: The testing agent writes `c_dependencies.rs`.**
- [ ] **Step 2: RED check.** The test passes on the clean graph. Then add `aws-lc-rs` temporarily (a throwaway, never committed), watch the test FAIL, and remove it.
- [ ] **Step 3: Implement.**
  - **`deny.toml`:** `[bans] deny = [{ crate = "cc", wrappers = ["ring", "libsqlite3-sys"] }, { crate = "cmake" }, { crate = "bindgen" }, { crate = "pkg-config" }, { crate = "openssl-sys" }, { crate = "aws-lc-sys" }]`, with `[graph] targets` for the three triples.
  - **The recipes and the CI job**, using the existing setup actions and pins.
- [ ] **Step 4: GREEN.** Run: `just check-api-rs && just test-api-rs && cargo build -p vt-api --lib --target aarch64-linux-android`, with the NDK linker exported as in the spike. Expected: all succeed, and coverage ≥ 95 %.
- [ ] **Step 5: Audit, then commit** (`ci(ci): check and test the Rust api, and keep C out of it`).

## After the milestone

Run the whole Python suite once (`just test-py`) to confirm nothing on the Python side moved. Then write milestone 2's plan, for the conversation.

## Execution record

Executed inline (superpowers:executing-plans) on `feat/rust-api`, a testing agent writing every test, then one fresh whole-branch review and one fix pass. Copied from the run's ledger, which was then deleted. Each ruling reads `<what was decided> — <why> — cost if wrong`.

### Completed

- Task 1: complete (commits 16fa63e..dae628d, tests: cargo test -p vt-contracts --no-fail-fast → test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s)
- Task 2: complete (commits dae628d..a32d211, tests: cargo test -p vt-api --test config → test result: ok. 28 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s)
- Task 3: complete (commits a32d211..db2f1fc, tests: cargo test -p vt-api --test secret_box --test secret_key --no-fail-fast → test result: ok. 23 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s)
- Task 4: complete (commits db2f1fc..4d10eeb, tests: cargo test -p vt-api --test sql_storage → test result: ok. 54 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.95s)
- Task 5: complete (commits 4d10eeb..71b33c8, tests: cargo test -p vt-api --test domain_llm → test result: ok. 70 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.39s)
- Task 6: complete (commits 71b33c8..11becdc, tests: cargo test -p vt-api --test chat_adapters → test result: ok. 84 passed; 0 failed; 5 ignored; 0 measured; 0 filtered out; finished in 6.78s)
- Task 7: complete (commits 11becdc..834fef5, tests: cargo test -p vt-api --test llm_service --test learner_service --test provider_gate → test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.17s)
- Task 8: complete (commits 834fef5..c8233b3, tests: cargo test -p vt-api --test http_app --test learner_api --test llm_api --test contract → test result: ok. 39 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.56s)
- Task 9: complete (commits c8233b3..814e7ce, tests: cargo test -p vt-api --test logs --test lifeline --test entrypoint --test lifeline_process → test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.07s)
- Task 10: complete (commits 814e7ce..f6d0640, tests: sh -c 'just check-api-rs && just test-api-rs && CC_aarch64_linux_android=$ANDROID_HOME/ndk/30.0.16248370/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang AR_aarch64_linux_android=$ANDROID_HOME/ndk/30.0.16248370/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar cargo build --locked -p vt-api --lib --target aarch64-linux-android && cargo test --locked -p vt-api --test c_dependencies' → test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s)
- After M1: just test-py → 3140 passed, 2 skipped (Windows-only), 55 deselected; coverage 99.59% (floor 97%): the Python side did not move.
- Final review: fresh reviewer (Opus 5.5), 864c338..f6d0640 — no Critical; Important: quadratic body parsing (F1), Windows never compiled (F2-win); x-should-retry on a 2xx re-sends (re-graded Minor → Important: it duplicates a paid provider request) (F2).
- Final: fixed quadratic JSON object reading (python_json.rs keys indexed by a HashMap) — a_body_of_many_extra_keys_is_answered_in_time, a_body_of_many_extra_keys_holding_lone_surrogates_is_answered_in_time, a_repeated_key_keeps_its_first_place_and_its_last_value_in_a_large_body, a_large_object_inside_a_field_is_read_in_linear_time RED→GREEN, suite 559/559.
- Final: fixed a 2xx with x-should-retry: true being sent again (http_client.rs should_retry) — a_2xx_saying_x_should_retry_is_used_without_a_retry_openai, …_anthropic RED→GREEN, suite 559/559.
- Final: fixed tests that did not build on Windows (unused items under cfg(unix) in entrypoint, lifeline, lifeline_process, http_app) — clippy --target x86_64-pc-windows-msvc with stand-in C tools: errors before, clean after; the lib and binary type-checked clean for Windows.

### Rulings

- Task 1: Ruling: the plan left Rust names for inline pydantic Literals open — fixed them in the testing agent's brief (Source, HealthStatus, Service, FolderSource, EngineName, EngineState, ChatChoice, SetupItemState, SpeechMode, Accent, Gender, Verdict, InputSource; ints as i64, floats f64; WS structs carry `v`, the `type` tag lives on ClientEvent/ServerEvent) — names any later task uses — cost if wrong: renames across crates.
- Task 1: Ruling: contracts goldens live in packages/contracts/tests/golden/ (not services/api/tests/golden/) — tests and their data stay with the crate they test — cost if wrong: none.
- Task 1: Ruling: a boolean field given -9223372036854775809 answers bool_parsing where pydantic says bool_type — serde_json reads that integer as the f64 i64::MIN, so the two cannot be told apart without arbitrary-precision numbers — a different error type for a number no UI sends
- Task 2: Ruling: the brief's from_vars(vars) is from_sources(environment, dotenv: Option<&Path>) — the added test a_dotenv_file_is_read_and_the_environment_wins needs the .env path injectable without touching the process environment or the working directory; from_env keeps the brief's meaning — cost if wrong: none, one name
- Task 2: Ruling: .env files are read by a hand-written python-dotenv reader (services/api/src/config/dotenv.rs), and dotenvy is dropped — dotenvy expands a bare `$NAME` and resolves `${NAME}` from the process environment before earlier lines, which two recorded cases refute — cost if wrong: a few dozen lines to keep in step with python-dotenv.
- Task 2: Ruling: VT_CORS_ORIGINS that is not JSON reports "Input should be a JSON list of strings" — Python raises a SettingsError with no pydantic message to copy — cost if wrong: one message's wording.
- Task 2: Ruling: a .env that exists but cannot be read (permissions, not UTF-8) is a ConfigProblem naming the file's path, where Python crashes with a traceback — cost if wrong: none, both stop at startup.
- Task 2: Ruling: paths are written as Python's Path writes them (no `.` parts, no trailing or repeated separators), except that a leading `//` becomes `/`, where Python keeps it — the same folder on every system the api runs on — cost if wrong: a log line that differs.
- Task 2: Ruling: VT_CORS_ORIGINS=null means the default (pydantic-settings drops a JSON null as unset), pinned by the audit — cost if wrong: none.
- Task 3: Ruling: pin-project-lite is pinned to 0.2.16 (yanked) — every release 0.2.7–0.2.18 was yanked for a macro check that 0.2.19 (2026-12-02) fixes, and 0.2.19 is younger than the two-week rule; the bug only lets misuse of the macro compile, and the dependencies that use it already compile — cost if wrong: a cargo warning and a `yanked` finding for cargo-deny (Task 10) until 0.2.19 qualifies on 2026-12-16, when the lock moves to it.
- Task 3: Ruling: the OS keyring entries are the Python keyring's (Linux: Secret Service attributes service/username, found in any collection; Windows: target name "voice-tutor" via keyring-core's `target` modifier), so a v0.2 desktop keeps its master key — cost if wrong: a new key on first start (the v0.2 database is moved aside anyway).
- Task 3: Ruling: a key file whose existence cannot be checked (a folder without access) is SecretKeyError::File, where Python's exists() says False and would make a new key in the keyring — never replace the key the database was sealed with — cost if wrong: a startup error the user fixes with permissions.
- Task 3: Ruling: a new key file is synced to disk before the key is used, and every missing parent folder is made 0700 (Python: the last one only) — a crash right after creating it must not leave an empty file that blocks every later start; private folders all the way — cost if wrong: none.
- Task 3: Ruling: non-ASCII in VT_SECRET_KEY or the keyring, and a sealed value whose plaintext is not UTF-8, are Malformed / CannotOpen where Python raises ValueError / UnicodeDecodeError (pinned by the auditor) — cost if wrong: none, both refuse.
- Task 3: Ruling: a key file path under a regular file (ENOTDIR) is a File error too, with a keyring present (Python's exists() says False and uses the keyring) — same reason as the unreadable folder — cost if wrong: a startup error on a misconfigured VT_SECRET_KEY_FILE.
- Task 3: Ruling: when several Secret Service items match, the first is used, as Python's keyring does (keyring-core reports Ambiguous) — cost if wrong: none.
- Task 5: Ruling: LlmConfig::new also refuses a repeated provider id ("the provider id '<id>' is used twice") — Python's providers are a dict, where a repeat cannot exist; the Rust Vec needs the rule stated — cost if wrong: none.
- Task 5: Ruling: add_provider with a taken id is SettingsError::Invalid("provider id '<id>' is already taken") where Python raises a bare ValueError (a 500) — the HTTP layer only ever passes a fresh id, so the case is a programming error either way — cost if wrong: a 422 instead of a 500 for a bug.
- Task 5: Ruling: provider names fold with unicase's Unicode 17 tables, where Python 3.14's casefold uses Unicode 16 — 49 letters new in Unicode 17 (e.g. U+A7CE/U+A7CF, Beria Erfe) collide in Rust and not in Python; the rule is 'names compare without regard to case', which the newer tables follow better, and Python moves to Unicode 17 in its next release — cost if wrong: two providers named with letters added in 2025 that differ only by case cannot coexist.
- Task 4: Ruling: sqlite_path reproduces SQLAlchemy's make_url and render_as_string by hand (pattern backtracking, unquote, parse_qsl, quote/quote_plus) — the golden pins the Python messages, and the regex crate is not in the plan — cost if wrong: an error message that differs for an exotic VT_DATABASE_URL (config already refuses anything but ^sqlite:///[^?]+$).
- Task 4: Ruling: a v0.2 file's -wal and -shm move aside with it (the auditor showed SQLite deletes a stray WAL next to the fresh file, losing the old file's last commits) — cost if wrong: none.
- Task 4: Ruling: writes wait up to 5 s for another connection (busy_timeout), as Python's sqlite3 default did; writes use BEGIN IMMEDIATE (the plan allows it; Python avoided it only because sqlcipher3 crashed) — cost if wrong: none.
- Task 4: Ruling: rows of an unknown kind alone load as Some(empty) — Python checks for rows before filtering them — cost if wrong: none.
- Task 7: Ruling: a connection test's latency rounds an exact half millisecond up, where Python's round() goes to the even number — a tie to the nanosecond — cost if wrong: 1 ms in a shown latency.
- Task 7: Ruling: the provider gate wakes every waiter on any provider's last close (one tokio Notify), each re-checking its own provider — Python keeps one event per provider; the extra wake-ups are harmless (pinned by the audit) — cost if wrong: none.
- Task 6: Ruling: provider error bodies are parsed by a hand-written Python-json reader (adapters/python_json.rs: integers of any size, -0 as 0, NaN/Infinity, lone surrogates, strict strings) and printed as Python's str()/repr() — the SDKs' messages are pinned by the golden and serde_json cannot hold those values — cost if wrong: a differently printed error detail for an exotic body.
- Task 6: Ruling: in those messages, unassigned code points (Unicode category Cn other than non-characters, e.g. U+0378) print raw where Python escapes them (͸) — telling them apart needs Unicode's tables — cost if wrong: one character shown differently in an error message. *(Superseded in milestone 2, Task 2: Python's repr now escapes unassigned code points by Python 3.14's Unicode 16 tables.)*
- Task 6: Ruling: retry-after is honoured as a number of seconds (or retry-after-ms) between 0 and 60 s; an HTTP date or a longer wait falls back to the default ~0.5 s (the plan's rule; openai waited up to 120 s, anthropic any time, both read dates) — cost if wrong: a retry that comes sooner than a provider asked.
- Task 6: Ruling: a 2xx model list that is not JSON is connection_failed for all three protocols (Python crashed with AttributeError/ValidationError, a 500); non-JSON data inside a chat stream is skipped (Python crashed after the chunks before it) — cost if wrong: none, Python had no defined answer.
- Task 6: Ruling: no Referer on followed redirects (httpx sent none); x-api-key is forwarded to a redirect on another host by both clients, as in Python — cost if wrong: none (same as Python).
- Task 6: Ruling: provider error bodies nested deeper than 1000 lists/dicts, or with integers over 4300 digits, are not read as JSON (their stripped text is quoted), as Python's RecursionError and int() limit made the SDKs do — keeps the reader within a worker's stack (a 100,000-deep body crashed the process) — cost if wrong: an error body nested 1001–~10,000 deep is quoted raw where Python 3.14 printed it parsed.
- Task 8: Ruling: a request body that is not UTF-8 answers 400 {"detail":"There was an error parsing the body"}, as FastAPI does — Review Focus 1's 'never a 400' is about JSON the UI never sends (extra fields, types, null, empty, broken), which stay 422 — cost if wrong: a 400 the document does not list, for bytes no client sends.
- Task 8: Ruling: requests are routed by a hand-written dispatcher that reproduces Starlette's router (registration order, 405 naming the first matching route's method, 307 on a trailing slash, the UI mount taking every path no route fully matches), behind one axum fallback; tower and tower-http (plan) are not used and are dropped — axum's own routing answers 405s, HEAD and slashes differently, and the golden pins Starlette's — cost if wrong: none for the contract; more code to keep than axum's routes.
- Task 8: Ruling: the UI's files are served by a port of Starlette's StaticFiles (html mode) without ETag, Last-Modified, 304 or ranges — the UI is a local single-page app — cost if wrong: browsers re-download unchanged files.
- Task 8: Ruling: a JSON body is decoded as json.loads decodes bytes (BOMs, then json.detect_encoding's zero-byte rules, else UTF-8 — the audit found Python answered UTF-16/32 bodies with 200); text that does not decode (odd length, a raw lone surrogate in UTF-8/16/32, a UTF-32 unit past U+10FFFF) is a 400, where surrogatepass let raw surrogates through to pydantic's 422 string_unicode — no client encodes lone surrogates raw (TextEncoder writes U+FFFD, JSON.stringify escapes them) — cost if wrong: a 400 instead of a 422 for such bytes.
- Task 8: Ruling: FastAPI's /docs, /docs/oauth2-redirect and /redoc pages are not served — not in the contract, and they loaded Swagger UI from a CDN — cost if wrong: a developer opens /openapi.json in another viewer.
- Task 8: Ruling: a 307 for a request without a Host header has the bare path as its Location (Starlette wrote the server's own address) — the client resolves it against the URL it used; only HTTP/1.0 clients omit Host — cost if wrong: none.
- Task 8: Ruling: an escaped lone surrogate in a body string below the top level is pydantic's 422 string_unicode at that field (the validators see {} there and the field's refusal is renamed); an unknown field holding one stays extra_forbidden; a surrogate in a key prints as U+FFFD in the loc — cost if wrong: a loc shown with U+FFFD for a key no client sends.
- Task 8: Ruling: a request body nested past 1000 lists/objects is a 400, where Python 3.14 parsed bodies nested up to about 50,000 (its C recursion guard depends on the stack) — keeps the recursive reader inside a 2 MiB worker stack; no contract body nests past 2 — cost if wrong: a 400 instead of a 422 for absurd bodies.
- Task 8: Ruling: static files answer 404 (404.html in html mode) for a permission error, a symlink loop or a name too long, where Starlette answered 401, 500 and a JSON 404 — the UI's own build files are never unreadable — cost if wrong: a different status for a broken install's files.
- Task 8: Ruling: an Origin or Access-Control-Request-* header that is not ASCII is ignored (Starlette decoded it latin-1 and refused the preflight); both refuse, browsers never send one — cost if wrong: none.
- Task 9: Ruling: the startup line reads "vt-api running on http://ADDR (Press CTRL+C to quit)" (uvicorn wrote "Uvicorn running on"); the other uvicorn lines keep its words (Started/Finished server process [PID], Shutting down, Cancel N running task(s)…, Waiting for application shutdown., Application shutdown complete.); "Waiting for application startup." and "Application startup complete." are not written — the api is no longer uvicorn; nothing parses these lines (the desktop app only stores them) — cost if wrong: a log reader keyed on "Uvicorn".
- Task 9: Ruling: the console shows every record at VT_LOG_LEVEL and above (`LEVEL:     message`), the api's own included; Python's console showed uvicorn's records and only WARNING+ of the api's (logging's last resort) — the tests ask for "Settings database ready" there; more useful in the app's console log — cost if wrong: a noisier console at INFO.
- Task 9: Ruling: records of libraries that log through the `log` crate (not tracing) are not written; Python's root logger took every library's records — no `log` bridge added for M1 (no library record is needed yet) — cost if wrong: a library's warning missing from api.log.
- Task 9: Ruling: SIGTERM and Ctrl-C begin the graceful shutdown in every mode, stdin's end too in local mode (uvicorn's signal handlers ran in every mode) — cost if wrong: none.
- Task 9: Ruling: a request still running when the 12 s graceful shutdown gives up is cancelled and answered with a bare 500, then the container closes and the process exits 0 (uvicorn cancelled the task and answered 500) — cost if wrong: none.
- Task 9: Ruling: the access line shows the request target as sent (uvicorn re-quoted the decoded path: `/h%65althz` showed as `/healthz`) — cost if wrong: an escaped path logged escaped.
- Task 9: Ruling: `vt-api` with arguments other than `openapi [PATH]` or `generate-key` prints a usage line and exits 2 — Python's entry point ignored arguments — cost if wrong: none.
- Task 9: Ruling: a second Ctrl-C during the shutdown stops waiting, as uvicorn's did: the shutdown is dropped (the container closes), "Finished server process" is logged, exit code 1; a second SIGTERM forces nothing (as uvicorn) — cost if wrong: none.
- Task 9: Ruling: a RunningApi dropped without shutdown() stops taking connections (its stop signal is dropped with it) and closes its container at once, no graceful wait; requests still running finish against the closed container — the embedding app is to call shutdown() — cost if wrong: an embedding app that drops it gets errors on the requests in flight.
- Task 10: Ruling: deny.toml lets libsqlite3-sys (only) depend on pkg-config and vcpkg, where the plan banned pkg-config outright — they are its build dependencies for a system SQLite, unused with `bundled`, on every target; aws-lc-rs is banned too, and dev-dependencies are excluded (`exclude-dev`), as they never ship — cost if wrong: none (c_dependencies.rs checks the same rule).
- Task 10: Ruling: cargo-deny 0.20.2, the newest the pinned taiki-e/install-action (v2.87.29) knows; 0.22.1 is eligible but would need the action bumped — cost if wrong: none.
- Task 10: Ruling: CI runs the Ollama container test by name (`--test containers_ollama -- --ignored`) on Ubuntu, only on release pull requests and pushes like the Python `ollama` job (it downloads a model), not `--include-ignored`: the other ignored tests are halves run in child processes, or need the Python .venv — cost if wrong: the real Ollama round trip is not checked on develop pull requests.
- Task 10: Ruling: setup-rust gains `workspaces` and `tauri-libraries` inputs (the api's job caches the root target/ and skips Tauri's system libraries); pre-commit gains cargo-fmt-api (commit) and clippy-api / cargo-test-api (push), and `fmt`, `setup`, `test-fast` and docs/development.md cover the api — beyond the plan's files, the same gates the desktop crate has — cost if wrong: a slower push when the api changes.
- Final: Ruling: no body size cap is added (Python/uvicorn had none); the O(n) parse removes the CPU amplification, memory stays bounded by what the client sends — cost if wrong: a large body can use memory in Docker mode, as with Python.
- Final: Ruling: Anthropic model pages that always say has_more with the same last_id loop as the SDK looped — parity — cost if wrong: a hung model listing against a broken server.
- Final: Ruling: a base URL with credentials shows in "Could not connect to <url>." as in Python — parity, the user typed it — cost if wrong: a credential shown back to the person who entered it.
- Final: Ruling: Python quirks kept for parity and listed for the PR's bug list (spec): a 200 that is not SSE reports ok with an empty reply; an OpenAI mid-stream error reads "Could not connect to …"; an Anthropic mid-stream error reads "The provider refused the request: …" — cost if wrong: none now; fixed after parity is shipped.
- Final: Ruling: an unreadable sealed key logs one error per settings load, as Python did — cost if wrong: repeated log lines.
- Final: Ruling: /openapi.json outside local mode keeps components only the local routes use (FastAPI dropped them); the UI reads the committed document, not the served one — cost if wrong: a few unused schemas in the served document.
- Final: Ruling: a v0.2 master key kept in KWallet's own API is not looked up — the v0.2 database it sealed is moved aside, never read — cost if wrong: none.
- Final: Ruling: Windows is type-checked here (lib, binary, every test, clippy -D warnings) with stand-in C tools that write empty objects; running the Windows tests needs the first CI run, which needs the branch pushed — the maintainer's call (the PR opens after M5) — cost if wrong: a Windows-only runtime bug found later, in CI or on a machine.

### Deferred minors

- Final: minor (deferred): the SSE reader rescans its whole pending buffer on every chunk (sse.rs:79): O(chunks × line length) for a line split in many chunks — only a hostile or broken provider.
- Final: minor (deferred): Resources::drop closes the database under a std Mutex on an async worker (container.rs:34): during shutdown it may block that worker up to the 5 s busy timeout.
- Final: minor (deferred): environment values that are not UTF-8 are read lossily (config.rs:219): a non-UTF-8 VT_* path points elsewhere instead of being refused.
- Final: minor (deferred): the plan's Review Focus 1 says "never a 400", while the rulings answer 400 for undecodable bytes and nesting past 1000 — amend the wording when writing M2's plan.
- Final: minor (deferred): body.rs checks issues against the unreadable strings with Vec::contains (O(issues × unreadable)) — unreachable with today's contracts (their large bodies give only extra_forbidden, which skips it); use a HashSet once a contract has a list field.

### Notes

- Task 3: note (minor): on Windows the credential's UserName is not checked and there is no master-key@voice-tutor fallback as in Python's WinVaultKeyring — matters only when another user holds the plain target.
- Task 4: note: the Windows and Android builds of bundled SQLite need their C toolchains (MSVC, the NDK's clang); not checkable from this Linux host — CI (Task 10) builds Windows; Android is project 2.
- Task 6: note: RED was observed by the testing agent (0 passed, 64 failed on the unimplemented!() stubs, its report); I did not re-run it myself before implementing.
- Task 9: note: absolute-form request targets (`GET http://host/healthz`) are routed and logged as their path; uvicorn answered 404 — only proxies send them.
- Task 10: note: the Android build uses API level 24 for the C compiler (`aarch64-linux-android24-clang`), the app's minimum SDK; locally checked with NDK 30.0.16248370.
- Final: note for M2's plan: axum's graceful shutdown does not track upgraded WebSocket connections and the access middleware counts a WS request only until its 101 — RunningApi::shutdown needs explicit session tracking for the conversation's note; for project 2, build_container calls usable_keyring() itself — take an optional keyring through server::start.
