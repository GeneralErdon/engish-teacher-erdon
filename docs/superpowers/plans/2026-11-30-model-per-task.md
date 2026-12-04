# Model per Task Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** a registry of providers whose credentials are entered once, with a provider and model chosen per AI task (Conversation and Corrections), plus testcontainers integration tests and Playwright end-to-end tests that run in CI.

**Architecture:**
- **Contracts and domain.** The domain replaces "one active provider" with a registry of providers (id → name, kind, URL, key) and a task table (task → provider id + model, or "Same as conversation"). The environment's `VT_LLM_*` provider is a built-in, read-only entry with id `environment`.
- **Storage.** A new Alembic revision reshapes the tables and re-seals keys.
- **API and session.** The REST API gains provider and task routes. The realtime session builds one chat model per task and reports a failing corrections provider once per session.
- **Settings UI.** The Language model section becomes two blocks, Providers and Tasks.

**Tech Stack:** Python 3.14, FastAPI, Pydantic 2, SQLAlchemy 2 + Alembic on SQLCipher, pytest, testcontainers (Python and Node), WireMock. React 19, TanStack Query, react-hook-form + zod, Vitest + Testing Library, Playwright.

**Spec:** `docs/superpowers/specs/2026-11-30-model-per-task-design.md`. Read it before any task. The spec is the authority; this plan argues from it.

## Roles: read this first

**The maintainer's standing rule**, also in the spec's "How it gets built":
- **The implementer** (the main session) writes only implementation code and never creates or edits a test file.
- **The testing agent** (a separate subagent) writes only tests and test-only files and never edits implementation code.

Each task below marks its steps **[TEST]** or **[IMPL]**. The loop per task:

1. **[TEST] Red.** The testing agent writes the failing tests the task lists, then runs them and shows that they fail for the expected reason.
2. **[IMPL] Green.** The implementer makes them pass without touching a test file.
3. **[TEST] Audit.** The testing agent reads the diff and adds deeper tests: edge cases, the spec's anti-goals, and the Review Focus lines assigned to the task. If an audit test fails, the implementer fixes the code. If a test and the code disagree about what is intended, the spec decides, and the disagreement is written into the ledger.
4. **[IMPL] Commit.** The implementer commits once the task's suite is green.

When the testing agent needs a shared file changed (dependencies, `pyproject.toml` markers, vitest config, `package.json` scripts, accessible names in the UI), it asks the implementer to make the change. Infrastructure steps have no red step; each is verified by running what it adds.

**Testing agent brief (pass it with every dispatch):**
- the spec path, this plan path, and the task number;
- the ownership table from the spec;
- "Write only test files and test-only files. Do not edit implementation code. Report what you wrote, the command you ran, and its output";
- for audit passes, the task's commit range.

## Global Constraints

- **Keys never leak.** No API key may appear in an api response, a log line, an error message, a WebSocket event, a test report or a recorded request fixture. Test keys are built at runtime, never written as literals (`"fake" * 3 + "3456"`, as in `test_llm_api.py`), because secret scanners flag key-like literals.
- **Key binding.** A key is reused only by the same registered provider at the same URL. Changing a provider's URL drops its key unless a new key comes in the same change.
- **The environment provider:**
  - It has id `environment` and is named `<preset label> (environment)`, e.g. `OpenAI-compatible (environment)`.
  - It is read-only: editing or deleting it raises `InvalidSettingsError`, with this exact message:
    `"The environment's provider comes from the VT_LLM_* variables and cannot be changed here."`
  - Its key never reaches the database.
- **Provider names** are trimmed, 1–60 characters, and unique under `str.casefold()`.
- **Models** are 1–200 characters with no whitespace (`ModelName`, unchanged). **Keys** are at most 500 characters.
- **Tasks** are `("conversation", "corrections")`, in that display order. Corrections defaults to "Same as conversation". Conversation can never be "Same as conversation".
- **Status codes.**
  - **409** when deleting a provider in use. The body is `ProviderInUse` and names the tasks.
  - **422** for invalid input, with today's `{"detail": ...}` body.
  - **404** for an unknown provider id.
  - **502** when a provider fails while listing its models.
- **`corrections_failed`** is sent at most once per session, and only when Corrections resolved at session start to a different (provider id, model) pair from Conversation.
- **The WebSocket protocol** stays at `v: 1`. Its only change is the new `ErrorCode` value `"corrections_failed"`.
- **Coverage floors stay at ≥ 97 %**, for both `just test-py` and `just test-ui`.
- **The import-linter contracts in `pyproject.toml` keep passing.** `domain` imports no adapters, `http`, `realtime` or web frameworks, and adapters are wired only in `container.py`.
- **UI copy** is English. The UI follows `apps/desktop/DESIGN.md` (Pasaporte; the Settings ink for this section is blue). It must work at 390 px and up, in light and dark, and stay usable by keyboard and screen reader.
- **Commits** use Conventional Commits with the repository scopes (`api`, `contracts`, `ui`, `ci`, `deps`, `docs`). Every commit message ends with the `Co-Authored-By` line from the session's attribution rule.

## Review Focus

The inputs most likely to bite a person, which the task tests below do not otherwise exercise. Each line is pinned by a test in the task named in brackets.

1. **[Task 4]** A v0003 database with **nothing saved** (no `llm_settings` row) migrates to an empty registry. `load()` returns `None`, and the environment applies.
2. **[Task 3]** **Editing a provider's URL without a new key** drops the saved key. A preset that requires a key then fails with `"<Label> needs an API key."` instead of saving a provider with no key.
3. **[Task 3]** **Two names that differ only in case or surrounding spaces**, such as `"OpenAI"` and `" openai "`, are rejected as duplicates.
4. **[Task 5]** **Editing or deleting the environment provider through the API** answers 422 with the read-only message. It is never 409, 404 or 500.
5. **[Task 6]** **Corrections points at a provider whose required key was dropped.** The session still starts and replies. The first failed correction sends exactly one `corrections_failed`, and its message contains no key.

---

### Task 1: Test harness (testcontainers and Playwright)

**Files:**
- [IMPL] Modify:
  - `pyproject.toml`: add `testcontainers` to `[dependency-groups].dev`. Add the `[tool.pytest]` markers `containers` and `ollama`, and add `-m "not containers"` to `addopts`.
  - `uv.lock`.
  - `apps/desktop/package.json`: add `@playwright/test` and `testcontainers` to devDependencies, and an `"e2e": "playwright test"` script.
  - `pnpm-lock.yaml`.
  - `apps/desktop/vite.config.ts`: set `test.include` to `['src/**/*.test.{ts,tsx}']`, so vitest never collects `e2e/`.
  - `apps/desktop/tsconfig.node.json` (or a new `tsconfig.e2e.json` referenced from `tsconfig.json`), so `tsc -b` and eslint cover `e2e/**/*.ts`.
  - `justfile`.
- [TEST] Create:
  - `services/api/tests/containers/conftest.py`
  - `services/api/tests/containers/test_harness.py`
  - `apps/desktop/e2e/playwright.config.ts`
  - `apps/desktop/e2e/global-setup.ts`
  - `apps/desktop/e2e/smoke.spec.ts`

**Interfaces:**
- Produces, for Tasks 9 and 10:
  - **pytest fixtures** in `tests/containers/conftest.py`:
    - `wiremock`: session scope, a running `wiremock/wiremock` container with a pinned tag. It exposes `.base_url: str`, `.stub(mapping: dict) -> None`, `.requests() -> list[dict]` (the request journal) and `.reset() -> None`.
    - `ollama`: session scope, marker `ollama`, a running `ollama/ollama` container with the smallest chat model pulled. It exposes `.base_url: str` and `.model: str`.
  - **The Playwright global setup.** It starts a WireMock container through testcontainers for Node and writes its URL to `process.env.VT_E2E_WIREMOCK`. It builds a temporary database path and starts the api (`uv run python -m vt_api`) with this environment:
    - `VT_PORT` set to a free port;
    - `VT_UI_DIR=apps/desktop/dist`;
    - `VT_DATABASE_URL=sqlite:///<tmp>/e2e.db`, `VT_SECRET_KEY` set to a generated key, and `VT_KEYRING=false`;
    - `VT_LLM_PROVIDER=openai_compatible` and `VT_LLM_BASE_URL=<wiremock>/env/v1`;
    - `VT_STT_BASE_URL` and `VT_TTS_BASE_URL` pointed at WireMock.

    It waits for `/healthz` and tears everything down afterwards. `baseURL` is the api's origin: the api serves the built UI, so there is no CORS and no proxy.
  - **Recipes:**
    - `just test-containers`: `uv run pytest -m "containers and not ollama"`.
    - `just test-ollama`: `uv run pytest -m ollama`.
    - `just e2e`: `pnpm --filter @voice-tutor/desktop build`, then `pnpm --filter @voice-tutor/desktop exec playwright install chromium`, then `pnpm --filter @voice-tutor/desktop e2e`.

- [ ] **Step 1 [IMPL]: add the dependencies, markers, config and recipes listed above.**
  - Keep `just test-py` and `just test-fast` free of container tests; the `addopts` marker filter does this.
  - Pin the Docker image tags in the testing agent's fixtures, not in the implementation.

- [ ] **Step 2 [IMPL]: verify that nothing else changed.**
  Run: `just test-py && just test-ui`
  Expected: both pass at ≥ 97 %, with the same test counts as before the change.

- [ ] **Step 3 [TEST]: write the fixtures and smoke tests.**
  - `test_wiremock_records_requests`: stub `GET /ping` → 200. Call it with httpx. Assert `wiremock.requests()[0]["request"]["url"] == "/ping"`.
  - `test_ollama_serves_its_model` (marker `ollama`): `GET {ollama.base_url}/api/tags` lists `ollama.model`.
  - `smoke.spec.ts`, "the app opens against the real api": go to `/`. The heading "Speak English with confidence." and the Online badge are visible.

- [ ] **Step 4 [IMPL]: run the harness.**
  Run: `just test-containers && just test-ollama && just e2e`
  Expected: 1 passed, 1 passed, 1 passed. If Docker is unreachable, the pytest fixtures skip with "Docker is not reachable", which the testing agent writes.

- [ ] **Step 5 [IMPL]: commit.**
  ```bash
  git add pyproject.toml uv.lock justfile apps/desktop/package.json pnpm-lock.yaml apps/desktop/vite.config.ts apps/desktop/tsconfig*.json services/api/tests/containers apps/desktop/e2e
  git commit -m "test(api): add the testcontainers and Playwright harness"
  ```

---

### Task 2: Contracts

**Files:**
- [IMPL] Modify: `packages/contracts/src/vt_contracts/llm.py` and `packages/contracts/src/vt_contracts/ws.py` (`ErrorCode`).
- [TEST] Modify: `packages/contracts/tests/test_llm.py` and `packages/contracts/tests/test_ws.py`.

**Interfaces:**
- Produces, in `vt_contracts.llm`. Keep `ProviderKind`, `WireProtocol`, `ProviderInfo`, `BaseUrl`, `ModelName`, `ModelList`, `ConnectionTestResult` and `ProblemDetail`. Remove `ProviderSettingsView`, `ProviderSettingsInput` and `ConnectionTestRequest`.
  ```python
  type LlmTask = Literal["conversation", "corrections"]
  LLM_TASKS: tuple[LlmTask, ...] = ("conversation", "corrections")
  ENVIRONMENT_PROVIDER_ID: Final = "environment"
  ProviderName = Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=60)]
  ProviderId = Annotated[str, Field(min_length=1, max_length=40, pattern=r"^[A-Za-z0-9_-]+$")]


  class RegisteredProviderView(_Frozen):  # id, name, kind, base_url, api_key_set: bool,
      ...  # api_key_hint: str | None, from_environment: bool


  class TaskView(_Frozen):  # task: LlmTask; provider_id: str | None; model: str | None;
      ...  # same_as_conversation: bool


  class LlmSettingsView(_Frozen):  # source: Literal["environment", "saved"];
      ...  # providers: list[RegisteredProviderView]; tasks: list[TaskView]


  class ProviderCreate(_Frozen):  # name: ProviderName; kind: ProviderKind; base_url: BaseUrl;
      ...  # api_key: str | None = Field(None, max_length=500)


  class ProviderUpdate(_Frozen):  # name; base_url; api_key (the same three fields, no kind)
      ...


  class ProviderConnection(_Frozen):  # kind; base_url; api_key (as today);
      ...  # + provider_id: ProviderId | None = None


  class TaskInput(_Frozen):  # provider_id: ProviderId | None = None;
      ...  # model: ModelName | None = None; same_as_conversation: bool = False


  class TaskTestRequest(_Frozen):  # provider_id: ProviderId; model: ModelName
      ...


  class ProviderInUse(_Frozen):  # detail: str; tasks: list[LlmTask]
      ...
  ```
  - **`TaskInput` validation:** either `same_as_conversation=True` with no provider and no model, or both `provider_id` and `model` set with `same_as_conversation=False`. Anything else fails validation.
  - **The key field.** On `ProviderCreate`, `ProviderUpdate` and `ProviderConnection`, `api_key` keeps today's meaning: `None` keeps or reuses the saved key, `""` removes it, and anything else replaces it.
- **`vt_contracts.ws.ErrorCode`** gains `"corrections_failed"`.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_provider_name_is_trimmed_and_bounded`: `ProviderCreate(name="  Home  ", ...).name == "Home"`. `""`, `"   "` and 61 characters each raise `ValidationError`.
  - `test_task_input_is_one_form_or_the_other`: these two are valid:
    - `TaskInput(same_as_conversation=True)`
    - `TaskInput(provider_id="abc", model="m")`

    These four raise `ValidationError`:
    - `TaskInput()`
    - `TaskInput(provider_id="abc")`
    - `TaskInput(same_as_conversation=True, model="m")`
    - `TaskInput(provider_id="abc", model="has space")`
  - `test_llm_tasks_order`: `LLM_TASKS == ("conversation", "corrections")`.
  - `test_api_key_is_bounded`: a 501-character `api_key` raises `ValidationError` on `ProviderCreate`.
  - In `test_ws.py`, `test_corrections_failed_is_an_error_code`: `ErrorEvent(code="corrections_failed", message="x", retryable=True)` validates.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `uv run pytest packages/contracts/tests -q`
  Expected: FAIL with `ImportError` / `cannot import name 'ProviderCreate'`.

- [ ] **Step 3 [IMPL]: write the models above in `vt_contracts/llm.py` and the new `ErrorCode` value in `ws.py`.** Give every model a docstring in the file's existing style.

- [ ] **Step 4 [IMPL]: run the contract tests.**
  Run: `uv run pytest packages/contracts/tests -q`
  Expected: PASS.

  The api will not import until Task 3. Do not run `just test-py` here.

- [ ] **Step 5 [TEST]: audit.** Then the implementer commits:
  ```bash
  git commit -am "feat(contracts): provider registry, tasks and corrections_failed"
  ```

---

### Task 3: Domain

**Files:**
- [IMPL] Modify: `services/api/src/vt_api/domain/llm.py`. Keep `PROVIDERS`, `ProviderError`, `ChatMessage`, `ProviderConfig` and `_key_hint`. Replace `LlmConfig`, `environment_config`, `resolve_connection`, `with_provider` and `to_view`.
- [TEST] Modify: `services/api/tests/unit/test_domain_llm.py`.

**Interfaces:**
- Consumes: Task 2's contracts.
- Produces:
  ```python
  class UnknownProviderError(LookupError): ...  # → 404


  class ProviderInUseError(InvalidSettingsError):  # → 409
      tasks: tuple[LlmTask, ...]


  @dataclass(frozen=True, slots=True)
  class RegisteredProvider:
      id: str
      name: str
      kind: ProviderKind
      base_url: str
      api_key: SecretStr
      from_environment: bool = False

      def config(self, model: str) -> ProviderConfig: ...


  @dataclass(frozen=True, slots=True)
  class TaskAssignment:
      provider_id: str
      model: str


  @dataclass(frozen=True, slots=True)
  class SavedLlmSettings:  # what the repository stores; never holds the environment provider
      providers: tuple[RegisteredProvider, ...]  # creation order
      tasks: Mapping[LlmTask, TaskAssignment]  # a missing task = Same as conversation


  @dataclass(frozen=True, slots=True)
  class LlmConfig:
      providers: Mapping[str, RegisteredProvider]  # environment first, then creation order
      tasks: Mapping[LlmTask, TaskAssignment]  # always has "conversation"
      source: Literal["environment", "saved"]

      # __post_init__ raises ValueError if "conversation" is missing or an assignment's provider is unknown
      def saved(self) -> SavedLlmSettings: ...  # drops the environment provider


  @dataclass(frozen=True, slots=True)
  class ResolvedTask:
      provider_id: str
      provider_name: str
      config: ProviderConfig  # config.model is set


  def environment_config(
      *, kind, base_url, model, api_key
  ) -> LlmConfig: ...  # same signature as today
  def merge_saved(
      environment: LlmConfig, saved: SavedLlmSettings
  ) -> tuple[LlmConfig, list[LlmTask]]: ...
  def add_provider(config: LlmConfig, create: ProviderCreate, new_id: str) -> LlmConfig: ...
  def update_provider(config: LlmConfig, provider_id: str, update: ProviderUpdate) -> LlmConfig: ...
  def remove_provider(config: LlmConfig, provider_id: str) -> LlmConfig: ...
  def assign_task(config: LlmConfig, task: LlmTask, update: TaskInput) -> LlmConfig: ...
  def resolve_task(config: LlmConfig, task: LlmTask) -> ResolvedTask: ...
  def listing_connection(config: LlmConfig, connection: ProviderConnection) -> ProviderConfig: ...
  def provider_config(config: LlmConfig, provider_id: str, model: str = "") -> ProviderConfig: ...
  def to_view(config: LlmConfig) -> LlmSettingsView: ...
  ```
- **`merge_saved`** returns the combined config (`source="saved"`) and the tasks it dropped because their provider was missing. When Conversation is dropped, it falls back to the environment's Conversation assignment.
- **Every mutating function** returns `source="saved"`.
- **The error messages are exact:**
  - `"<Label> needs an API key."` (today's wording)
  - `"A provider named <name> already exists."`
  - the read-only message from Global Constraints
  - `"Conversation needs its own provider and model."`
  - `"No provider with id <id>."` (`UnknownProviderError`)
  - `"<name> is used by <Conversation|Corrections|Conversation and Corrections>: choose another provider for <it|them> first."` (`ProviderInUseError`)

- [ ] **Step 1 [TEST]: write the failing tests** (`test_domain_llm.py`, pure, no I/O).
  - `test_environment_config_is_a_read_only_registry_entry`: the providers are `["environment"]`. The entry's name is `"OpenAI-compatible (environment)"` and `from_environment` is `True`. `tasks == {"conversation": TaskAssignment("environment", <model>)}` and `source == "environment"`.
  - `test_add_provider_keeps_the_key_once_and_reuses_it_for_two_tasks`: add an `anthropic` provider with key K. Assign it to Conversation with `"sonnet"` and to Corrections with `"haiku"`. `resolve_task` gives the same `api_key` K for both, and the models `"sonnet"` and `"haiku"`.
  - `test_same_preset_registered_twice`: two `openai_compatible` providers at different URLs coexist, with distinct ids.
  - `test_names_are_unique_ignoring_case_and_spaces` (Review Focus 3): `"OpenAI"`, then `" openai "`, raises `InvalidSettingsError("A provider named openai already exists.")`. The message names the name as typed and trimmed.
  - `test_url_change_without_key_drops_it` (Review Focus 2): for an `openai_compatible` provider with key K, updating the URL with `api_key=None` leaves `api_key_set` false. For an `openai` provider, it raises `InvalidSettingsError("OpenAI needs an API key.")`.
  - `test_environment_provider_is_read_only`: `update_provider` and `remove_provider` on `"environment"` raise `InvalidSettingsError` with the exact read-only message.
  - `test_remove_provider_in_use_names_the_tasks`: `ProviderInUseError.tasks == ("corrections",)`, with the exact message. Removing it after `assign_task(corrections, same_as_conversation)` succeeds.
  - `test_corrections_follow_conversation`: Corrections set to "Same as conversation" resolves to whatever Conversation resolves to, before and after Conversation changes.
  - `test_conversation_cannot_be_same_as_conversation`: raises with the exact message.
  - `test_assign_task_to_unknown_provider`: raises `UnknownProviderError`.
  - `test_merge_saved_drops_dangling_tasks`: a saved Corrections task pointing at a missing id is dropped and returned in the list. Corrections then resolves like Conversation.
  - `test_listing_connection_reuses_key_only_for_same_provider_and_url`: with `provider_id` set and the same URL, the key is reused. A different URL, a different id or no id gives an empty key.
  - `test_to_view_never_contains_a_key`: `K not in to_view(config).model_dump_json()`. The hint is `"…" + K[-4:]` when `len(K) >= 12`.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_domain_llm.py -q`
  Expected: FAIL with `ImportError` (`add_provider`).

- [ ] **Step 3 [IMPL]: implement the functions above.**
  - The domain stays pure.
  - Names compare under `name.strip().casefold()`.
  - `to_view` lists the providers in the order of `config.providers` and the tasks in `LLM_TASKS` order. A task missing from `config.tasks` is shown as `same_as_conversation=True`.

- [ ] **Step 4 [IMPL]: run the domain tests.**
  Run: `uv run pytest services/api/tests/unit/test_domain_llm.py -q`
  Expected: PASS.

- [ ] **Step 5 [TEST]: audit.** Then commit:
  ```bash
  git commit -am "feat(api): provider registry and per-task models in the domain"
  ```

---

### Task 4: Storage and migration v0004

**Files:**
- [IMPL] Modify:
  - `services/api/src/vt_api/adapters/sql/tables.py`: drop `LlmSettingsRow`, reshape `LlmProviderRow` and add `LlmTaskRow`.
  - `services/api/src/vt_api/adapters/sql/llm_config.py`.
  - `services/api/src/vt_api/adapters/sql/database.py`: `open_database` builds the `SecretBox` before migrating, and `migrate` gains a `secrets` parameter.
  - `services/api/src/vt_api/ports/llm.py`.
- [IMPL] Create: `services/api/src/vt_api/adapters/sql/migrations/versions/v0004_provider_registry.py`.
- [TEST] Modify: `services/api/tests/unit/test_sql_storage.py`. Fixtures that build a v0003 database go under `services/api/tests/`.

**Interfaces:**
- Consumes: `SavedLlmSettings`, `RegisteredProvider` and `TaskAssignment` (Task 3).
- Produces:
  - **The port:** `LlmConfigRepository.load() -> SavedLlmSettings | None` (`None` when there are no provider rows and no task rows), `.save(SavedLlmSettings) -> None` and `.clear() -> None`.
  - **`migrate(engine: Engine, secrets: SecretBox) -> None`.** It sets `config.attributes["secrets"]`.
  - **The tables:**
    - `llm_providers`: `id String(40)` PK, `name String(60)`, `kind String(40)`, `base_url String(2048)`, `api_key LargeBinary NULL`, `created_at`, `updated_at`.
    - `llm_tasks`: `task String(20)` PK, `provider_id String(40)`, `model String(200)`.

    There is no foreign key, because `environment` is not a row.
  - **The key context:** `f"llm_providers.api_key|{provider_id}|{base_url}"`. The v0003 context was `f"llm_providers.api_key|{kind}|{base_url}"`. The migration writes both strings inline and imports no app code, so later edits to the app cannot change a past migration.
- **Migration behaviour:** exactly the spec's "Migration `v0004`" bullets.
  - New ids are `uuid4().hex`.
  - Each name is the preset label from a mapping inlined in the migration.
  - A key that cannot be opened becomes `NULL`, with `logger.error("The saved API key for %s cannot be decrypted: enter it again", kind)`.
  - The downgrade keeps the first provider per kind and makes the Conversation provider active. If Conversation points at `environment`, there is no `llm_settings` row.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_repository_round_trip`: save two providers (one with a key) and two tasks, then load them back. The result is equal and in creation order.
  - `test_saved_keys_are_bound_to_provider_and_url`: copying one row's `api_key` bytes into another row makes it load with an empty key.
  - `test_migration_from_v0003_keeps_keys_and_the_active_model`: build a v0003 database with the old schema, `ollama_cloud` active with model `gpt-oss:120b` and key K, plus an inactive `openai` row with key K2. Upgrade it. Then:
    - two registered providers named `"Ollama Cloud"` and `"OpenAI"`;
    - their keys load as K and K2;
    - Conversation is the Ollama Cloud provider with `gpt-oss:120b`;
    - Corrections is missing (Same as conversation).
  - `test_migration_of_an_empty_v0003_database` (Review Focus 1): no `llm_settings` row. After the upgrade, `load()` is `None`.
  - `test_migration_with_an_undecryptable_key`: the key loads as empty, and the error log line is present without the key bytes.
  - `test_downgrade_does_not_crash`: upgrade, then downgrade to `0003`. `llm_settings.active` is the Conversation provider's kind.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_sql_storage.py -q`
  Expected: FAIL, because `load` still returns `LlmConfig` and there is no revision `0004`.

- [ ] **Step 3 [IMPL]: implement the tables, repository, `migrate(engine, secrets)` and revision `0004`.**
  - Inside the revision, read the old rows with `op.get_bind()`.
  - Create `llm_providers_new`, copy into it, drop `llm_providers` and `llm_settings`, rename `llm_providers_new` to `llm_providers`, and create `llm_tasks`.
  - Use `context.config.attributes["secrets"]` to open each old key and seal it again.

- [ ] **Step 4 [IMPL]: run the storage tests.**
  Run: `uv run pytest services/api/tests/unit/test_sql_storage.py -q`
  Expected: PASS.

- [ ] **Step 5 [TEST]: audit.** Then commit:
  ```bash
  git commit -am "feat(api): store the provider registry and tasks (migration 0004)"
  ```

---

### Task 5: Service, REST API and wiring

**Files:**
- [IMPL] Modify:
  - `services/api/src/vt_api/services/llm.py`
  - `services/api/src/vt_api/http/llm.py`
  - `services/api/src/vt_api/container.py` (`LlmService` construction is unchanged apart from the optional `new_id`)
- [TEST] Modify: `services/api/tests/unit/test_llm_service.py` and `services/api/tests/integration/test_llm_api.py`.

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces:
  ```python
  @dataclass(frozen=True, slots=True)
  class SessionModels:
      conversation: ChatModel
      conversation_task: ResolvedTask
      corrections: ChatModel
      corrections_task: ResolvedTask
      corrections_differs: bool  # (provider_id, model) pairs differ


  class LlmService:
      def __init__(
          self,
          *,
          repository,
          chat_models,
          environment: LlmConfig,
          new_id: Callable[[], str] = lambda: uuid4().hex,
      ) -> None: ...
      @staticmethod
      def presets() -> list[ProviderInfo]: ...
      async def config(self) -> LlmConfig: ...  # merge_saved; logs a warning per dropped task
      async def view(self) -> LlmSettingsView: ...
      async def add_provider(self, create: ProviderCreate) -> LlmSettingsView: ...
      async def update_provider(
          self, provider_id: str, update: ProviderUpdate
      ) -> LlmSettingsView: ...
      async def remove_provider(self, provider_id: str) -> LlmSettingsView: ...
      async def assign_task(self, task: LlmTask, update: TaskInput) -> LlmSettingsView: ...
      async def reset(self) -> LlmSettingsView: ...
      async def list_models(self, connection: ProviderConnection) -> list[str]: ...
      async def provider_models(self, provider_id: str) -> list[str]: ...
      async def test(self, request: TaskTestRequest) -> ConnectionTestResult: ...
      async def session_models(self) -> SessionModels: ...
  ```
  `active_chat` is removed; Task 6 replaces its only caller.
- **Routes**, all under `/v1/llm`. Every mutation returns the whole `LlmSettingsView`, so the UI replaces its cache without refetching, as today.

  | Route | Body | Returns | Errors |
  |---|---|---|---|
  | `GET /presets` | | `list[ProviderInfo]` | |
  | `GET /settings` | | `LlmSettingsView` | |
  | `DELETE /settings` | | `LlmSettingsView` | |
  | `POST /providers` | `ProviderCreate` | `LlmSettingsView` | 422 |
  | `PUT /providers/{provider_id}` | `ProviderUpdate` | `LlmSettingsView` | 404, 422 |
  | `DELETE /providers/{provider_id}` | | `LlmSettingsView` | 404, 409 (`ProviderInUse`), 422 (environment) |
  | `GET /providers/{provider_id}/models` | | `ModelList` | 404, 502 |
  | `POST /models` | `ProviderConnection` | `ModelList` | 502 (checks an unsaved connection) |
  | `PUT /tasks/{task}` | `TaskInput` | `LlmSettingsView` | 404, 422 |
  | `POST /test` | `TaskTestRequest` | `ConnectionTestResult` | 404 |

  Declare every error response with its model (`responses=`), so the OpenAPI schema and the generated TypeScript types carry it.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - **Service tests** (fake repository and fake factory, as `test_llm_service.py` does today):
    - `test_session_models_builds_one_model_per_task`: the factory receives two `ProviderConfig`s with the expected models, and `corrections_differs` is `True`.
    - `test_session_models_same_pair`: with Corrections on "Same as conversation", `corrections_differs` is `False`.
    - `test_test_uses_the_saved_key_of_that_provider`.
    - `test_reset_forgets_providers_keys_and_tasks`: `view().source == "environment"` and `providers == [environment]`.
  - **API tests** (`test_llm_api.py`, real service and SQL store, providers faked at the HTTP transport as today):
    - `test_register_two_providers_and_assign_tasks`
    - `test_delete_in_use_is_409_with_tasks`: `response.json() == {"detail": "...", "tasks": ["corrections"]}`.
    - `test_environment_provider_edits_are_422` (Review Focus 4): `PUT /providers/environment` and `DELETE /providers/environment` both answer 422 with the read-only message.
    - `test_unknown_provider_is_404`
    - `test_provider_models_lists_from_the_saved_connection`
    - `test_no_response_contains_a_key`: across all routes, the key does not appear in any `response.text`.
    - `test_presets_route_replaces_providers_catalogue`: `GET /v1/llm/presets` answers 200 with 7 presets.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_llm_service.py services/api/tests/integration/test_llm_api.py -q`
  Expected: FAIL (missing methods and routes).

- [ ] **Step 3 [IMPL]: implement the service and routes.**
  - Map the errors in the router: `UnknownProviderError` → 404, `ProviderInUseError` → 409 with a `ProviderInUse` body (`JSONResponse`), `InvalidSettingsError` → 422, and `ProviderError` from listing → 502.
  - `ProviderInUseError` subclasses `InvalidSettingsError`, so catch it first.
  - Do not run `just types` yet; Task 7 does it.

- [ ] **Step 4 [IMPL]: run the whole Python suite.**
  Run: `just check-py && just test-py`
  Expected: PASS at ≥ 97 % coverage. `test_session.py` may still need Task 6. If it fails only on `active_chat`, carry that into Task 6, write it in the ledger, and do not commit yet: Tasks 5 and 6 commit together.

- [ ] **Step 5 [TEST]: audit.** Then commit, together with Task 6 if Step 4 required it:
  ```bash
  git commit -am "feat(api): provider and task routes"
  ```

---

### Task 6: Realtime session with per-task models

**Files:**
- [IMPL] Modify: `services/api/src/vt_api/realtime/session.py`.
- [TEST] Modify: `services/api/tests/unit/test_session.py` and `services/api/tests/integration/test_ws_api.py`.

**Interfaces:**
- Consumes: `LlmService.session_models() -> SessionModels` (Task 5).
- Produces:
  - `_Started` gains `corrections_model: ChatModel` and `report_corrections: bool` (`= SessionModels.corrections_differs`). `ConversationSession` gains `self._corrections_reported = False`.
  - `session.ready` sends `provider = conversation_task.provider_name` and `model = conversation_task.config.model`.
  - **The `corrections_failed` message is exactly:**
    `f"Corrections are unavailable: {error.message} Check the Corrections task in Settings → Language model."`
    with `retryable=True`.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_reply_and_correction_use_their_own_models`: a fake factory records which model id each stream call used. After one turn, the reply was streamed by `"sonnet"` and the correction by `"haiku"`.
  - `test_session_ready_names_the_registered_provider`: `SessionReady.provider == "Anthropic at work"`.
  - `test_corrections_failed_once_when_models_differ` (Review Focus 5): the corrections model raises `ProviderError("auth", "The provider rejected the API key.")` on every call. After two turns:
    - exactly one `ErrorEvent(code="corrections_failed")` was sent, with the exact message;
    - both replies arrived;
    - no event's JSON contains the key.
  - `test_no_corrections_failed_when_same_pair`: the shared model fails. Only `llm_failed` events are sent, never `corrections_failed`.
  - `test_malformed_correction_json_stays_silent`: unchanged behaviour. No error event, and one warning log.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_session.py -q`
  Expected: FAIL (`active_chat` or a missing `corrections_failed`).

- [ ] **Step 3 [IMPL]: change `_start` and `_run_correction`.**
  - Split `ProviderError` from `CorrectionParseError`: the first may report, the second only logs.
  - Keep the existing warning log for both.

- [ ] **Step 4 [IMPL]: run the Python checks and suite.**
  Run: `just check-py && just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit:
  ```bash
  git commit -am "feat(api): a model per task in the conversation, and corrections_failed"
  ```

---

### Task 7: UI data layer, Home card and Providers block

**Files:**
- [IMPL] Run `just types`. It regenerates `apps/desktop/openapi.json` and `apps/desktop/src/generated/api.d.ts`.
- [IMPL] Modify:
  - `apps/desktop/src/features/settings/use-llm.ts`
  - `apps/desktop/src/features/settings/schema.ts`
  - `apps/desktop/src/features/settings/provider-picker.tsx`: it lists presets only, with no saved-settings badges.
  - `apps/desktop/src/features/home/home-page.tsx`
- [IMPL] Create:
  - `apps/desktop/src/features/settings/providers-block.tsx`
  - `apps/desktop/src/features/settings/provider-form.tsx`
- [IMPL] Delete: `apps/desktop/src/features/settings/language-model-form.tsx`, after Task 8 replaces its last use. Until then, `settings-page.tsx` renders the new blocks.
- [TEST] Modify:
  - `apps/desktop/src/test/fake-api.ts`, which implements the new routes with state
  - `apps/desktop/src/features/settings/settings-page.test.tsx`
  - `apps/desktop/src/features/home/home-page.test.tsx`
  - `apps/desktop/src/app/App.test.tsx`, where it asserts settings shapes
- [TEST] Create: `apps/desktop/src/features/settings/providers-block.test.tsx`.

**Interfaces:**
- Consumes: the generated `Schemas['LlmSettingsView' | 'RegisteredProviderView' | 'TaskView' | 'ProviderCreate' | 'ProviderUpdate' | 'ProviderInUse' | 'TaskInput' | 'TaskTestRequest']`.
- Produces:
  - **In `use-llm.ts`:**
    - `presetsQuery`, with `staleTime: Infinity`
    - `settingsQuery`
    - `providerModelsQuery(providerId: string)`: `GET /v1/llm/providers/{id}/models`, `staleTime: 5 * 60_000`, `retry: false`
    - `usePresets`, `useLlmSettings` and `useSetLlmSettings` (unchanged behaviour)
    - the types `RegisteredProvider`, `TaskView`, `LlmTask` and `Preset`
  - **In `schema.ts`:** `providerSchema(rules: KeyRules)`, with fields `name`, `kind`, `base_url` and `api_key`, and today's URL and key rules. `hasSavedKey(providerId, baseUrl)` is now keyed by provider id. The name messages are `"Enter a name."` and `"Keep the name under 60 characters."`.
  - **`<ProvidersBlock settings presets />`:**
    - It renders `<section aria-labelledby="providers-title">` with the `h3` "Providers".
    - It lists each provider with its name, its URL in mono, the key hint or "no key", and `Edit` / `Delete` buttons labelled `Edit <name>` and `Delete <name>`. The environment provider has no Edit or Delete; instead it shows the badge "built-in".
    - "Add provider" opens the preset choice followed by `<ProviderForm>`.
    - Delete asks "Delete <name>?" with Delete and Cancel. A 409 shows the API's `detail` in an alert and deletes nothing.
  - **`<ProviderForm mode="add"|"edit" preset initial? onDone />`:**
    - It has the fields Name, Base URL and API key, and the actions "Check" (lists models from the unsaved connection and shows `"<n> models available."` or the provider's error), Save and Cancel.
    - An empty key on edit keeps the saved key while the URL is unchanged, with today's hint copy.
  - **The Home card** shows the Conversation task as `<provider name> · <model>`. The "Saved in the app" / "From .env" badge still follows `source`.

- [ ] **Step 1 [IMPL]: run `just types`, then make the UI typecheck.** Wire `LanguageModelSection` to render `<ProvidersBlock>` with a placeholder for tasks, so the app builds.
  Run: `pnpm --filter @voice-tutor/desktop typecheck`
  Expected: PASS once the fake API compiles. The fake API is the testing agent's, so Step 2 comes first if needed.

- [ ] **Step 2 [TEST]: write the failing tests.**
  - `fake-api.ts` serves:
    - `GET /v1/llm/presets`
    - `GET`/`DELETE /v1/llm/settings`
    - `POST /v1/llm/providers`, `PUT /v1/llm/providers/:id` and `DELETE /v1/llm/providers/:id`, with 409 when the provider is in use
    - `GET /v1/llm/providers/:id/models`
    - `POST /v1/llm/models`
    - `PUT /v1/llm/tasks/:task`
    - `POST /v1/llm/test`

    It applies the same rules as the domain: unique names, the read-only environment provider, and key reuse by id and URL.
  - **`providers-block.test.tsx`:**
    - `lists the environment provider as built-in, without edit or delete`
    - `adds a custom OpenAI-compatible provider and shows it in the list`
    - `edits a provider's URL and asks for the key again` (the hint "The URL changed: enter the key again for this server.")
    - `refuses to delete a provider in use and names the task` (the alert text equals the 409 `detail`)
    - `rejects a duplicate name with the api's message`
    - `checks an unsaved connection and shows the model count`
  - **`home-page.test.tsx`:** `shows the conversation provider name and model`.

- [ ] **Step 3 [TEST]: run the tests and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop test`
  Expected: the new tests FAIL on missing components or copy.

- [ ] **Step 4 [IMPL]: build `ProvidersBlock`, `ProviderForm`, the schema, the hooks and the Home card.**
  - Reuse `Field`, `Input`, `Button`, `Alert`, `Badge` and the existing `ProviderPicker` tiles.
  - Follow `DESIGN.md`: an open section with `border-t` rows, mono for machine values, and the blue ink.
  - The layout works at 390 px: rows stack, and the actions wrap below.

- [ ] **Step 5 [IMPL]: run the UI checks and tests.**
  Run: `just check-ui && just test-ui`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 6 [TEST]: audit.** Then commit:
  ```bash
  git commit -am "feat(ui): providers registry in Settings"
  ```

---

### Task 8: Tasks block, reset and the Practice alert

**Files:**
- [IMPL] Create:
  - `apps/desktop/src/components/ui/native-select.tsx`: a styled native `<select>`, so mobile and screen readers get platform behaviour.
  - `apps/desktop/src/features/settings/tasks-block.tsx`
  - `apps/desktop/src/features/settings/task-row.tsx`
- [IMPL] Modify:
  - `apps/desktop/src/features/settings/settings-page.tsx`: `LanguageModelSection` = `ProvidersBlock` + `TasksBlock` + reset.
  - `apps/desktop/src/features/settings/model-picker.tsx`: `onLoad` becomes optional, so the list can be loaded automatically.
- [IMPL] Delete: `language-model-form.tsx`.
- [TEST] Create: `tasks-block.test.tsx`. [TEST] Modify: `settings-page.test.tsx` (reset) and `features/practice/practice-page.test.tsx` (the alert).

**Interfaces:**
- Consumes: Task 7's hooks and `ModelPicker`.
- Produces:
  - **`<TasksBlock settings />`** is a `<section aria-labelledby="tasks-title">` with the `h3` "Tasks". It has one `<TaskRow>` per `settings.tasks` entry, labelled "Conversation" and "Corrections".
  - **`<TaskRow>`:**
    - **Provider select.** Its accessible name is `"<Task> provider"`. Its options are each registered provider by name, plus `"Same as conversation"` first for Corrections.
    - **Model.** A `ModelPicker` whose list loads automatically from `providerModelsQuery(id)` when a provider is chosen. A failed load shows the provider's message as the field hint, and typing stays possible.
    - **Test.** Labelled `"Test <task>"`, it calls `POST /v1/llm/test` with the provider and model on screen. It shows "Replied in <n> ms: <reply>" or the failure, with today's copy.
    - **Save.** Labelled `"Save <task>"`, it calls `PUT /v1/llm/tasks/{task}` and replaces the settings cache.
    - With "Same as conversation" selected, the model field, Test and Save hide. Choosing that option saves at once.
  - **Reset** is today's "Reset to defaults" flow and copy, kept as is: the button is disabled while `source === "environment"`, and the notice after a reset reads "Back to the defaults from the environment. Saved keys were deleted."
  - **The environment note.** While `source === "environment"`, the section shows today's note: "Using the defaults from the environment (`VT_LLM_*`) until you save."
  - **Practice:** `corrections_failed` reaches the existing session-error alert. `use-conversation.ts` already routes unknown codes there, so no implementation change is expected. The test pins the behaviour.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `tasks-block.test.tsx`:
    - `corrections start as same as conversation, with no model field`
    - `picking a provider loads its models and filters as you type` (one request per provider, not per keystroke: assert the fake API's call count for `/models` is 1 after typing 5 characters)
    - `a typed model is saved when the provider cannot list models`
    - `test runs the model on screen before saving`
    - `saving corrections on another provider shows it after reload`
  - `practice-page.test.tsx`, `shows corrections_failed as a session alert`: the server sends the event, and the alert text equals the exact message from Task 6.
  - `settings-page.test.tsx`, `reset brings back the environment provider and default tasks`. It asserts the notice text, the environment note, and that Reset is disabled again.

- [ ] **Step 2 [TEST]: run the tests and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop test`
  Expected: the tasks-block tests FAIL. The practice test may pass at once, because it pins existing behaviour. That is recorded in the ledger as expected.

- [ ] **Step 3 [IMPL]: build `NativeSelect`, `TasksBlock` and `TaskRow`, finish `LanguageModelSection`, and delete `language-model-form.tsx`.**

- [ ] **Step 4 [IMPL]: run the UI checks, tests and build.**
  Run: `just check-ui && just test-ui && pnpm --filter @voice-tutor/desktop build`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [IMPL]: check the screens by eye.** Run the app (`just dev-api` + `just dev-ui`) and use Playwright to capture Settings → Language model at 390, 768 and 1440 px, in light and dark. Look for overflow, wrapping and focus rings, and fix what you find.

- [ ] **Step 6 [TEST]: audit.** Then commit:
  ```bash
  git commit -am "feat(ui): a provider and model for each task"
  ```

---

### Task 9: Container integration tests

**Files:**
- [TEST] Create:
  - `services/api/tests/containers/test_task_routing.py`
  - `services/api/tests/containers/test_ollama_round_trip.py`
  - the WireMock mappings under `services/api/tests/containers/mappings/`
- [IMPL] Fix only what these tests prove broken.

**Interfaces:**
- Consumes: Task 1's fixtures, and the api app built with `create_app` against a real SQLCipher file. `VT_LLM_*` points at WireMock.

- [ ] **Step 1 [TEST]: write the tests.**
  - **WireMock tests.** WireMock serves an OpenAI-protocol endpoint at `/openai/v1`, an Anthropic-protocol endpoint at `/anthropic`, and Ollama at `/ollama`, each requiring its own built test key.
    - `test_each_task_reaches_its_own_provider_and_model`: register the providers over REST and assign Conversation to Anthropic `m-conv` and Corrections to OpenAI `m-corr`. Open `/ws/session` and send one `input.text`. The journal shows `/anthropic/v1/messages` with `"model": "m-conv"` and `/openai/v1/chat/completions` with `"model": "m-corr"`.
    - `test_keys_go_only_to_their_own_url`: every journal entry's auth header (`x-api-key` or `authorization`) belongs to the URL it hit.
    - `test_model_lists_come_from_the_right_provider`
    - `test_provider_errors_map_to_reasons`: 401 → `auth`, 404 → `not_found`, 429 → `rate_limited`, a connection refused → `connection`. These are asserted through `POST /v1/llm/test` results.
    - `test_corrections_401_sends_corrections_failed_once`
  - **The real Ollama test.** `test_real_ollama_lists_and_streams` (marker `ollama`) registers the container as an `ollama` provider, lists models (contains `ollama.model`), and `POST /v1/llm/test` returns `ok=True` with a non-empty reply.

- [ ] **Step 2 [IMPL]: run the container tests, and fix the code (not the tests) on any failure.**
  Run: `just test-containers && just test-ollama`
  Expected: PASS.

- [ ] **Step 3 [IMPL]: commit.**
  ```bash
  git add services/api/tests/containers && git commit -m "test(api): per-task routing and key isolation against containers"
  ```

---

### Task 10: End-to-end flows

**Files:**
- [TEST] Create:
  - `apps/desktop/e2e/model-per-task.spec.ts`
  - the WireMock mappings it needs
  - the v0003 database builder for flow 1. It may call a small Python script under `services/api/tests/` through `uv run`.
- [IMPL] Fix only what these tests prove broken; add accessible names if the testing agent asks.

**Interfaces:**
- Consumes: Task 1's global setup. For flow 1, the setup accepts `VT_E2E_SEED=v0003` and builds the database before the api starts.

- [ ] **Step 1 [TEST]: write the spec's five flows** as five tests with these names and assertions:
  1. `upgrade keeps a saved provider working`: Settings lists "Ollama Cloud". The Conversation row shows it with `gpt-oss:120b`, and Corrections shows "Same as conversation". A typed message in Practice gets a reply.
  2. `two providers serve two tasks`: register "Hosted" (anthropic preset at WireMock) and "Home llama" (openai_compatible), and assign the tasks. In Practice, the reply and the "Looks good" stamp appear. WireMock's journal (`/__admin/requests`) shows each model on its own URL.
  3. `a provider in use cannot be deleted`: the alert names Corrections. After switching Corrections to "Same as conversation", the delete works.
  4. `failing corrections are reported`: the corrections endpoint answers 401. The reply arrives, and the alert reads the exact `corrections_failed` message.
  5. `reset returns to the environment`: after "Reset to defaults", only the built-in provider is listed, and the tasks are back to their defaults.

- [ ] **Step 2 [IMPL]: run the end-to-end suite, and fix the code (not the tests) on any failure.**
  Run: `just e2e`
  Expected: 6 passed (5 flows + smoke).

- [ ] **Step 3 [IMPL]: commit.**
  ```bash
  git add apps/desktop/e2e && git commit -m "test(ui): end-to-end flows for providers and tasks"
  ```

---

### Task 11: CI and docs

**Files:**
- [IMPL] Modify:
  - `.github/workflows/ci.yml`
  - `.github/README.md`
  - `docs/roadmap.md`
  - `docs/architecture.md`: an ADR row, "Provider registry and per-task models".
  - `docs/configuration.md`: the `VT_LLM_*` section, describing the built-in read-only provider.

**Interfaces:**
- **New jobs in `ci.yml`.** Pin every action by SHA with a version comment, and use `persist-credentials: false`, like the existing jobs.
  - `containers`, named "Containers · per-task routing (testcontainers)": runs on every PR and push and calls `just test-containers`.
  - `e2e`, named "E2E · Playwright": runs on every PR and push. It caches the Playwright browsers on PR runs only (`.github/README.md`: release builds use no PR-written caches), calls `just e2e`, and uploads `apps/desktop/playwright-report` when it fails.
  - `ollama`, named "Containers · real Ollama": runs only on release PRs and pushes, under the same condition as the image builds, and calls `just test-ollama`. It uses no cache.
  - `ci-ok.needs` gains `containers`, `e2e` and `ollama`. A skipped `ollama` counts as success, as it does today.

- [ ] **Step 1 [IMPL]: write the jobs and docs.**
  Run: `uv run pre-commit run --all-files`
  Expected: zizmor and every other hook pass.

- [ ] **Step 2 [IMPL]: run the whole local gate.**
  Run: `just check && just test && just test-containers && just e2e`
  Expected: PASS.

- [ ] **Step 3 [IMPL]: commit.**
  ```bash
  git commit -am "ci: run container and end-to-end tests on every pull request"
  ```

---

## After the last task

- **[TEST] A final audit of the whole branch.** The testing agent reads the full diff against the spec's anti-goals and adds any missing test. The implementer fixes what fails.
- **A whole-branch code review** by a fresh reviewer on the most capable model, with the package from `review-package`. Its findings go through the executing skill's fix pass. Every fix starts with a red test written by the testing agent.
- **Finishing the branch.** Use superpowers:finishing-a-development-branch. The integration path is a pull request into `develop`, and CI must show the new `containers` and `e2e` jobs green.
