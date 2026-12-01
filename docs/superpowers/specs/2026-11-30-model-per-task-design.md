# Model per task: a provider registry and a model for each AI task

Status: approved on 2026-11-30, in conversation ("si, escríbelo así"), including the decisions listed under "Calls made while writing this up". One pull request into `develop` from its own branch, `feat/model-per-task`, started from `origin/develop` once the Pasaporte redesign (PR #50) is merged. The pull request contains this document, the implementation, and the new test infrastructure (testcontainers integration tests and Playwright end-to-end tests).

This is project 1 of 3 toward the learning folder, an Obsidian-like folder of notes, exercises and goals that an AI note-taker fills. Project 2 adds the note-taking and study-material tasks on top of what this one builds. Project 3 is the library UI.

## Why

The maintainer wants every key AI task to run on a provider and model chosen for that task alone. A provider can be local (Ollama, llama.cpp), cloud (Ollama Cloud) or a paid API (Anthropic, OpenAI, Gemini, any compatible endpoint). Example: Sonnet for the conversation, Haiku or a local Gemma for corrections, and later something else for notes. There are two reasons:

- to try models task by task;
- to move tasks off the GPU when local models compete for it.

Credentials are entered once per provider and reused by every task: "si tengo una api key de OpenAI, no voy a registrarla 3 veces".

Today there is one active provider. Both AI tasks, the reply and the correction (which run in parallel on each turn), use it.

The settings are stored one provider per kind (`llm_providers` keyed by `kind`), each with its own model. This shape blocks the request in two ways:

- **Two models of one provider would need the key entered twice.**
- **Two servers of the same kind cannot coexist.** For example, llama.cpp at home and OpenRouter are both "OpenAI-compatible".

## Goals

1. **A provider registry.**
   - Each registered provider has a name, a preset (`kind`), a base URL, and an optional API key. The key is stored once, encrypted as today.
   - Any preset can be registered more than once: two OpenAI-compatible servers, or a personal and a work OpenAI key.
   - Presets pre-fill the name and URL, as the preset grid does today.
2. **Tasks.** This project has two, Conversation and Corrections.
   - Each task uses one registered provider and one model.
   - Corrections can be set to "Same as conversation", which is the default. It then follows whatever the conversation uses.
3. **Model choice per task.**
   - The model is picked from the provider's list, which loads automatically when a provider is chosen. It is cached per provider, can be reloaded, and is filtered locally as you type, so no request goes out per keystroke.
   - A typed name is always accepted, because some servers do not list their models.
   - The existing `ModelPicker` behaviour carries over.
4. **A test per task.** Today's one-sentence connection test runs with a task's provider and the model on screen.
5. **The upgrade needs nothing from the user.** Saved providers become registered providers with their keys. The active provider and model become the Conversation task, and Corrections becomes "Same as conversation".
6. **Corrections failures are visible.** When Corrections uses a different provider or model from Conversation and that one fails, the learner is told which task failed and where to fix it, instead of silently getting no corrections.
7. **Test infrastructure ships in this pull request:**
   - integration tests against containers started by testcontainers;
   - Playwright end-to-end tests of the key flows;
   - both wired into `just` and CI.

## Non-goals

- Per-task parameters (temperature, max tokens, reasoning effort), per-task measurements, calibration, or evals. The maintainer may evaluate later with promptfoo.
- The note-taking and study-material tasks, and the learning folder itself (project 2).
- Speech settings: speech recognition and the tutor's voice already have their own settings.
- Fallback between providers, retries across providers, cost tracking, or usage limits.
- Changing the wire adapters (`ChatModel`, `SdkChatModelFactory`) or adopting an agent framework.

## Anti-goals

- **Entering the same key twice** to use two models of one provider.
- **A key reaching a server it was not entered for.** Today's rule stays, now per registered provider: changing a provider's URL drops its saved key unless a new key is given in the same change.
- **A key leaking.** No key may appear in an api response, a log line, an error message, a WebSocket event, a test report or a recorded request fixture.
- **A harder common case.** With one provider registered and Corrections on "Same as conversation", setup must be no slower than today: register the provider, pick the model, save.
- **An upgrade that breaks a working setup** or loses a saved key.
- **New copies of environment secrets in the database.** The `VT_LLM_*` variables keep their secrets in the environment. Today's code can copy the environment key into the database in one case: nothing saved yet, the form left the key empty, and a new model is saved. The new design never makes such a copy. The environment entry is read-only, and a key is reused only by the same registered provider at the same URL.

## Constraints

- **Hexagonal layout, as today.**
  - `domain` stays pure, with no I/O.
  - `ports` declares protocols, `adapters` implements them, `services` holds the use cases and `http` the routers.
  - The import-linter contracts in `pyproject.toml` must keep passing.
- **Contracts.**
  - REST and WebSocket bodies are Pydantic models in `packages/contracts/src/vt_contracts/` (`llm.py`, `ws.py`).
  - The UI's TypeScript types are generated from the api's OpenAPI schema (`just types`). CI fails if the generated code is stale.
- **Storage.**
  - SQLCipher through SQLAlchemy and Alembic, with a new revision `v0004`. Alembic runs at startup (`adapters/sql/database.py`).
  - API keys are sealed again per column with `SecretBox`, bound to a context string. Today the context is `llm_providers.api_key|{kind}|{base_url}`. The new binding must include the registered provider's id and its base URL, so a sealed key moved to another row or URL does not open.
- **The environment fallback stays.**
  - `VT_LLM_PROVIDER`, `VT_LLM_BASE_URL`, `VT_LLM_MODEL` and `VT_LLM_API_KEY` apply until something is saved from the UI.
  - The defaults point at the Compose llama.cpp server: `openai_compatible`, `http://llm:8080/v1`, `gemma-3-4b-it-q4`.
- **The UI and the api ship in the same release**, as with earlier REST changes. Breaking `/v1/llm/*` changes are allowed. The WebSocket protocol stays at `v: 1`; it only gains one error code.
- **Coverage floors stay**: 97 % for Python (pytest) and for the UI (vitest).
- **UI rules.**
  - The UI follows the Pasaporte design system (`apps/desktop/DESIGN.md`).
  - Product copy stays in English.
  - It must work from 390 px phones to wide desktops, in light and dark.
  - Keyboard and screen-reader use must stay at least as good as today.
- **Input limits.** Model names keep today's rule (1–200 characters, no whitespace) and keys today's limit (500 characters).

## Approaches

| Approach | Trade-off |
|---|---|
| **Registry plus tasks** (chosen) | Providers hold the connection and key once; tasks pick a provider and a model. Needs a data migration and a reworked settings section, but satisfies every goal. |
| Model stays on the provider, tasks pick a provider | Smallest change. Two models of one provider would mean registering the key twice, which is an anti-goal. |
| One provider per kind, tasks pick a kind and a model | Smaller migration. Cannot hold two servers or two keys of the same kind, and the maintainer wants to mix local and API freely. |

## Design

### Data

`llm_providers` is reshaped into the registry:

- `id`: an opaque string that is stable for the provider's life.
- `name`: trimmed, 1–60 characters, unique without regard to case.
- `kind`, `base_url`, and `api_key`. The key is sealed and bound to `id` and `base_url`.
- Timestamps.

The new `llm_tasks` table has one row per configured task:

- `task` is the primary key: `conversation` or `corrections`.
- `provider_id` and `model` are both empty for "Same as conversation".
- Conversation can never be "Same as conversation".

`llm_settings` (the single `active` row) goes away, because the Conversation task replaces it.

**The environment provider.** The `VT_LLM_*` provider shows in the registry as a built-in entry with the fixed id `environment`.
- It is labelled with its preset's label plus "(environment)".
- It is read-only: it cannot be edited, renamed or deleted, and its key never leaves the environment.
- Tasks may point at it. When nothing is saved, Conversation uses it with `VT_LLM_MODEL`, and Corrections is "Same as conversation".

**Dangling references.** A task that points at a provider that no longer exists is ignored on load with a warning. Corrections then falls back to "Same as conversation", and Conversation to the environment provider. This mirrors today's "ignoring saved settings" behaviour. Deletion of a provider in use is refused, so this only happens if the database is edited by hand.

**Migration `v0004`.**
- Each saved provider row becomes a registered provider: a new id, the name set to the preset's label, the same kind and URL.
- Its key is re-sealed under the new binding. Keys must survive the migration. Whether the re-seal runs inside the Alembic revision (with the `SecretBox` passed through `config.attributes`) or as a step right after `upgrade` is the builder's call.
- A key that cannot be decrypted (master key lost) becomes "no key", with the same error log as today.
- A saved row that holds a copy of the environment key, made by today's code, migrates like any other row. It becomes a registered provider with that key. This keeps the setup working and is no worse than today. "Reset to defaults" removes it.
- The active provider and its model become the Conversation task, and Corrections becomes "Same as conversation".
- The models saved on inactive providers are dropped. They were only the last model typed for a provider that was not in use.
- The downgrade may lose data but must not crash. Each kind keeps its first provider, and the Conversation provider becomes active.

### Domain (pure)

- `LlmTask` is a `Literal["conversation", "corrections"]` in `vt_contracts.llm`. Its order is the display order. Project 2 extends it.
- `RegisteredProvider` holds `id`, `name`, `kind`, `base_url`, `api_key` and a `from_environment` flag.
- A task assignment is either a provider id and a model, or "Same as conversation" (allowed for every task except Conversation).
- `LlmConfig` holds the providers by id, the assignments, and the `source` ("environment" or "saved"). It answers "which provider config and model does this task use?", following "Same as conversation" where set, and returns the `ProviderConfig` that the existing `ChatModelFactory` takes.

**Rules, all raising `InvalidSettingsError` with a message the UI can show:**
- A preset whose key is `required` must end up with a key.
- Names are unique.
- A task's provider must exist.
- The environment provider cannot be changed.
- A provider used by a task cannot be deleted. The error names the tasks that use it.

### API (`/v1/llm/*`)

The builder chooses the exact paths and body shapes within these rules.

- **The preset catalogue**, which today is `GET /v1/llm/providers`, moves to `GET /v1/llm/presets`.
- **`GET /v1/llm/settings`** returns:
  - the `source`;
  - the registered providers in creation order, environment first. Each has its id, name, kind, URL, `api_key_set`, `api_key_hint` (`…a1b2`) and `from_environment`. No key is ever returned;
  - every task in `LlmTask` order, with its provider id and model, or "Same as conversation".
- **Providers can be created, updated (name, URL, key) and deleted.**
  - The key field keeps today's meaning: `null` keeps the saved key, `""` removes it, anything else replaces it. A URL change without a new key drops the saved key.
  - Deleting a provider in use answers 409, with a body naming the tasks that use it.
- **A task can be set** to a provider and a model, or to "Same as conversation".
- **Model lists.**
  - Listing a registered provider's models uses its saved key.
  - The provider form keeps a way to list models from an unsaved connection, so a key can be checked before saving. As today, `api_key: null` reuses a saved key only for the same provider and the same URL.
- **The test** takes a provider id and a model, so it can test what is on screen before saving, and returns today's `ConnectionTestResult`.
- **`DELETE /v1/llm/settings`** forgets every saved provider, key and task. The environment then applies again.
- **Status codes:**
  - 422 for invalid input, with today's `{"detail": ...}` body;
  - 404 for an unknown provider id;
  - 409 for deleting a provider in use;
  - 502 or a failed `ConnectionTestResult` for provider failures, as today.

### Realtime session

- At `session.start`, the session resolves the Conversation and Corrections tasks separately and builds one `ChatModel` for each. When both resolve to the same provider and model, the builder may share one instance.
- Replies stream from the conversation model. Corrections run in parallel on the corrections model, as today.
- Settings changes apply from the next conversation, as today.
- `session.ready` keeps its shape. `provider` now carries the registered provider's name and `model` the conversation model, and the Practice header still shows the conversation model.
- **When the corrections model fails** with a `ProviderError` (auth, not found, connection, rate limit, bad request, unavailable):
  - If Corrections resolved at session start to a different provider-and-model pair from Conversation, the session sends one `error` event with a new code, `corrections_failed`, once per session. Its message names the Corrections task and points to Settings → Language model. It never contains a key.
  - If both tasks resolved to the same pair, no `corrections_failed` is sent, because the conversation's own `llm_failed` already reports the problem. The comparison is made once, at session start, not by waiting for the reply's outcome.
  - The turn's correction is skipped, as today.
  - Malformed correction JSON stays a silent skip with a warning log, as today, because that is the model's answer and not a configuration problem.

### Settings → Language model

The section becomes two blocks.

```
Providers
  Ollama · llama.cpp (environment)   http://llm:8080/v1      no key       built-in
  Anthropic                          https://api.anthropic.com  key …a1b2  Edit
  llama.cpp at home                  http://localhost:8080/v1   no key     Edit
  + Add provider

Tasks
  Conversation   [Anthropic ▾]                  [claude-sonnet-…        ] Test  Save
  Corrections    [Same as conversation ▾]
```

- **Providers.**
  - Each registered provider is listed with its name, URL in mono, key hint and preset.
  - "Add provider" opens the preset choice (today's `ProviderPicker` tiles) and a form for name, URL and key. The form has a "Check" action that lists models and shows the count or the provider's error.
  - The same form edits a provider. Delete asks for confirmation. When the provider is in use, it explains which tasks use it instead of deleting.
- **Tasks.**
  - Each row has a provider select, which for Corrections includes "Same as conversation", a `ModelPicker`, Test and Save.
  - The model list loads automatically for the chosen provider. A failed load shows the provider's message and leaves typing possible.
- **"Reset to defaults"** (back to the environment) stays, with its confirmation, and still says that saved keys are deleted.
- **When nothing is saved**, the section explains that the environment's provider is in use, as today.
- The Pasaporte ink for this section (blue) and the open-section layout stay. The builder decides the layout within `DESIGN.md`, including the narrow-screen layout of task rows.

### Practice

- The `corrections_failed` error shows through the existing error alert path, with the existing styling.
- Nothing else in Practice or the call changes.

## How it gets built: roles and tests

The maintainer's standing rule: **the implementer writes only implementation code; a separate testing agent writes only tests and audits the work.**
- The implementer never creates or edits a test.
- The testing agent never edits implementation code.
- For each plan task, the testing agent first writes the failing tests from this document and the plan (red). The implementer then makes them pass (green). Finally, the testing agent audits the result and adds deeper tests: edge cases, regressions, the anti-goals.
- When a test and the code disagree about intended behaviour, it goes back to this document, not to whoever is faster to edit.

**Who owns which files.** Test files and test-only files belong to the testing agent; everything else belongs to the implementer.

| Owner | Files |
|---|---|
| Testing agent | Everything under `services/api/tests/`<br>The UI's `*.test.ts(x)` files<br>The end-to-end folder<br>Fixtures, including the builder of the v0003 database<br>The recording mock's stub mappings<br>Test-only config files such as `conftest.py` and `playwright.config.ts` |
| Implementer | Dependencies and lockfiles, test dependencies included<br>Shared config: the pytest marker list in `pyproject.toml`, vitest's exclusion of the end-to-end folder, `package.json` scripts<br>`just` recipes<br>CI workflows and the `CI ok` list<br>Generated types (`just types`)<br>Anything in the UI that tests need, such as accessible names and roles |

The implementer makes shared-file changes when the testing agent asks for them. Infrastructure steps that have no behaviour to test (dependencies, recipes, CI) have no red step. Each is verified by running what it adds.

Test layers:

- **Unit.**
  - Domain rules, the repository, the migration (from a v0003 database with saved providers and keys), the service, the session's per-task model resolution and the `corrections_failed` path.
  - In the UI: the providers block, the tasks block and the error alert.
  - Existing tests that assert today's settings shapes are rewritten by the testing agent.
- **Integration with testcontainers** (Python `testcontainers`, pytest marker `containers`, recipe `just test-containers`):
  - **A recording HTTP mock in a container** (WireMock or equivalent) stands in for OpenAI-, Anthropic- and Ollama-protocol servers on separate URLs. Through the real api app, the tests prove:
    - each task's requests reach its own provider with its own model;
    - each key is sent only to the URL it was saved for;
    - model lists come from the right provider;
    - provider errors map to the right `ProviderError` reasons and to `corrections_failed`.
  - **A real Ollama container** with the smallest chat model Ollama serves runs one real round trip: list models, then stream a reply. The model is cached between CI runs.
  - Locally, the tests skip with a clear message when no Docker-compatible engine is reachable.
- **End to end with Playwright** (`@playwright/test`, headless Chromium, recipe `just e2e`). The tests run against the built UI and the real api process, with providers served by the same recording mock started through testcontainers. Key flows:
  1. **Upgrade.** The api starts on a v0003 database with a saved provider and key. Settings shows it as a registered provider, used by Conversation, with Corrections on "Same as conversation", and a conversation works.
  2. **Two providers, two tasks.** Register a hosted provider and a custom OpenAI-compatible one, put Conversation on one and Corrections on the other, and send a text turn. The reply and the correction both arrive, and the mock's request log shows which model served each.
  3. **Delete in use.** Deleting the provider Corrections uses is refused and names the task. After moving Corrections to "Same as conversation", the delete works.
  4. **Corrections provider failing.** With the corrections endpoint answering 401, the conversation still replies, and Practice shows the `corrections_failed` message pointing to Settings.
  5. **Reset.** "Reset to defaults" brings back the environment provider and the default tasks.
- **CI** (decided by the maintainer on 2026-11-30). The new jobs run on Linux runners with Docker, and the unit jobs and their coverage floors stay as they are.
  - The integration tests against the recording mock and the Playwright end-to-end tests run on every pull request into `develop`. They run in parallel with the existing jobs and gate the merge through `CI ok`.
  - The real-Ollama round trip downloads a model, so it runs only where the slow jobs already run: release pull requests, and pushes to `develop` and `master`, like the image builds. Release runs use no caches that pull-request runs could have written, as `.github/README.md` requires, so they download the model each time.
  - `.github/README.md` documents the new jobs.
  - The builder decides whether container and end-to-end coverage counts toward the floors.

## Left to the builder

- Exact endpoint paths, body shapes, the id format and the error body for 409, within the rules above.
- Where the key re-seal of the migration runs.
- The recording mock (WireMock or another one that runs as a container) and the Ollama test model.
- How Playwright starts the stack: testcontainers for Node, the Python fixtures, or a `just` recipe that Playwright's `webServer` calls.
- The layout of the two blocks within `DESIGN.md`.
- Whether Conversation and Corrections share one `ChatModel` instance when they resolve to the same provider and model.

## Calls made while writing this up

These were not discussed explicitly; the maintainer should check them.

1. **The environment provider is a built-in, read-only entry** (id `environment`) that tasks can point at. Its secrets stay in the environment. The alternative, copying it into the database on the first save, would break the anti-goal about environment secrets.
2. **Any preset can be registered more than once.** Names are unique without regard to case.
3. **Corrections defaults to "Same as conversation"** and follows the conversation's changes.
4. **Deleting a provider in use is refused** and names the tasks, rather than reassigning them silently.
5. **Test is per task**, with the provider and model on screen, before saving.
6. **Settings changes apply from the next conversation.**
7. **A failing corrections provider is reported once per session** with the new error code `corrections_failed`, but only when Corrections uses a different provider or model from Conversation.
8. **The preset catalogue moves from `/v1/llm/providers` to `/v1/llm/presets`.** This is a breaking REST change; the UI and the api ship together.
9. **The migration drops the models saved on inactive providers.**
10. **An environment key that today's code copied into the database migrates as an ordinary registered provider.** "Reset to defaults" removes it.
11. **Test files and test-only files belong to the testing agent; everything else to the implementer.** This includes test dependencies, recipes, CI and generated types. Infrastructure steps have no red step.
