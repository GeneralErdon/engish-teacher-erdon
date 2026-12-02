# Learning Folder Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** every conversation is saved as a Markdown note in a learning folder, and a note-taking agent then completes it and keeps the learner's goals, exercises and guides, under the Notes and Material AI tasks, without ever overwriting the learner's own edits.

**Architecture:**
- **Pure domain** (`vt_api/domain/notebook/`). It owns the folder's files: slugs and paths, front matter, the session note, `progress.md` and its operations, mistake keys, exercises, guides, the agent's `state.json`, and the tutor's memory block.
- **Storage.** A `FolderStore` port has a local adapter that writes atomically and stays inside the folder. Settings (folder, Automatic material) live in a single-row table.
- **Services.**
  - `NotebookService` saves a session note when a conversation closes.
  - `NotebookWorker` runs the Notes pass and the Material jobs one at a time, giving way to an open conversation on the same provider.
- **Integration.** The realtime session records turns and corrections and loads the memory block into the tutor's prompt. REST routes and a Settings block expose the folder, the switch and the status.

**Tech Stack:** Python 3.14, FastAPI, Pydantic 2, PyYAML (safe load and safe dump only), SQLAlchemy 2 + Alembic on SQLCipher, pytest, testcontainers + WireMock. React 19, TanStack Query, Vitest + Testing Library, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-01-learning-folder-design.md`. Read it before any task. The spec is the authority; this plan argues from it.

## Roles: read this first

The roles are the same as in project 1 (`docs/superpowers/plans/2026-11-30-model-per-task.md`, "Roles"):
- **The implementer** (the main session) writes only implementation code and never creates or edits a test file.
- **The testing agent** (a separate subagent) writes only tests and test-only files and never edits implementation code.

Each task marks its steps **[TEST]** or **[IMPL]**. The loop per task:
1. **[TEST] Red.** The testing agent writes the listed tests and shows that they fail for the expected reason.
2. **[IMPL] Green.** The implementer makes them pass.
3. **[TEST] Audit.** The testing agent reads the diff and adds deeper tests: edge cases, the spec's anti-goals, and the Review Focus lines assigned to the task. A failing audit test goes back to the implementer. A disagreement about intent goes to the spec and is written into the ledger.
4. **[IMPL] Commit.**

The ownership table in the project 1 spec ("How it gets built") applies unchanged. Shared files (dependencies, markers, scripts, accessible names) change only through the implementer, at the testing agent's request.

**Testing agent brief (pass it with every dispatch):**
- the spec path, this plan's path and the task number;
- the ownership table;
- "Write only test files and test-only files. Do not edit implementation code. Report what you wrote, the command you ran, and its output";
- for audits, the task's commit range.

## Global Constraints

- **The agent never runs during a turn.** It runs only after a conversation closes, in one worker, one job at a time.
- **The worker gives way to open conversations.** While a conversation is open, it starts no model call for a task whose resolved provider id equals that conversation's provider id. A call already running finishes.
- **Paths.** Every path in the folder is built by `domain/notebook/paths.py`:
  - folders `sessions/`, `exercises/`, `guides/<category>/` and `.tutor/`;
  - files `progress.md` and `.tutor/state.json`;
  - slugs `[a-z0-9-]`, at most 60 characters, never empty, `.` or `..`.

  The adapter refuses any path that resolves outside the folder, symlinks included.
- **YAML** is read with `yaml.safe_load` and written with `yaml.safe_dump(sort_keys=False, allow_unicode=True)` only. Model text never becomes a YAML key or a path without the domain's helpers.
- **The agent's keys in a session note** are exactly `notes`, `notes_attempts`, `notes_error`, `title`, `summary`, `topic`, `mistakes`, `vocabulary` and `requests`. Every other key and the whole body belong to the learner, and the agent never rewrites the body.
- **Constants:**

  | Name | Value |
  |---|---|
  | `RECURRING_SESSIONS` | 3 |
  | `AUTO_ITEMS_PER_CONVERSATION` | 2 |
  | `CLOSE_GRACE_S` | 10.0 |
  | `RUN_ATTEMPTS` | 3 |
  | `MAX_REQUEST_ATTEMPTS` | 5 |
  | `MEMORY_MAX_CHARS` | 1500 |
  | `GUIDE_MAX_CHARS` | 20_000 |
  | `SLUG_MAX` | 60 |

- **Limits:**
  - a material request text has 1 to 500 characters, trimmed;
  - an exercise set has 5 to 10 items, each with exactly one `____`;
  - a pass adds at most 2 goals, and advice has at most 5 items;
  - a folder path has at most 1024 characters.
- **Tasks** are `("conversation", "corrections", "notes", "material")` in that display order, labelled `Conversation`, `Corrections`, `Notes` and `Material`. Notes and Material default to "Same as conversation".
- **Status codes:**
  - 422 `{"detail": …}` for an invalid folder or request;
  - 404 for an unknown request id;
  - 202 for `POST /v1/notebook/requests`.
- **Keys never leak.** No API key appears in a note, `state.json`, a status error, a log line or a test fixture. Provider errors are redacted as in project 1.
- **Dates** use the api's local time zone, `datetime.now().astimezone()`.
- **Agent-written text** (summary, labels, explanations, guides) is in the learner's explanation language. Fixed labels written by the code (`**You:**`, `## Conversation`) are English.
- **Coverage floors stay at ≥ 97 %** for `just test-py` and `just test-ui`, and the import-linter contracts keep passing. `domain/notebook` imports only the standard library, `yaml`, `pydantic`, `vt_contracts` and `vt_api.domain`.
- **The UI** has English copy, follows `apps/desktop/DESIGN.md` (Pasaporte), works at 390 px and up in light and dark, and stays usable by keyboard and screen reader.
- **Commits** use Conventional Commits with the repository scopes and end with the session's `Co-Authored-By` line.

## Review Focus

These inputs are the most likely to bite a person, and the tests below would not otherwise exercise them. Each is pinned by a test in the task in brackets.

1. **[Task 8]** **A conversation ended by `session.end`.**
   - `handle(SessionEnd())` closes the session, then the WebSocket route's `finally` calls `close()` again.
   - Exactly one note is written and one Notes job queued.
2. **[Task 8]** **A voice turn still being transcribed when the socket closes.**
   - No reply starts after close and nothing raises.
   - The turn is not recorded, because it never reached the conversation.
3. **[Task 3]** **A goal the learner typed in Obsidian as a plain string** (`goals: ["Learn phrasal verbs"]`) is an active goal with that title. It does not break `progress.md`.
4. **[Task 6]** **A folder path saved as `~/notes` or with a trailing slash.**
   - `~` expands to the api user's home and the trailing slash is dropped.
   - A relative path such as `notes` answers 422: `"The folder must be an absolute path."`
5. **[Task 2]** **Spanish titles and keys** like `"Guía de entrevistas"`, `"Pasado simple (irregular)"` and `"../../etc"` slugify to `guia-de-entrevistas`, `pasado-simple-irregular` and `etc`. None of them can escape its folder.

---

### Task 1: Contracts and the two new tasks

**Files:**
- [IMPL] Create `packages/contracts/src/vt_contracts/notebook.py`.
- [IMPL] Modify:
  - `packages/contracts/src/vt_contracts/llm.py`: `LlmTask`, `LLM_TASKS`.
  - `services/api/src/vt_api/domain/llm.py`: `_TASK_LABELS`.
  - `apps/desktop/src/features/settings/use-llm.ts`: `taskLabel`.
- [TEST] Create `packages/contracts/tests/test_notebook.py`.
- [TEST] Modify `packages/contracts/tests/test_llm.py`, plus any api or UI test that counts tasks.

**Interfaces:**
- Produces:
  ```python
  # vt_contracts/llm.py
  type LlmTask = Literal["conversation", "corrections", "notes", "material"]
  LLM_TASKS: tuple[LlmTask, ...] = ("conversation", "corrections", "notes", "material")


  # vt_contracts/notebook.py
  class NotebookSettings(BaseModel):  # frozen, extra="forbid"; body of PUT /v1/notebook
      folder: str | None = Field(None, max_length=1024)  # stripped; "" → None; None: VT_NOTES_DIR
      auto_material: bool = False


  class FailedRequestView(BaseModel):  # frozen
      id: str
      text: str
      error: str


  class NotebookView(BaseModel):  # frozen; body of GET/PUT /v1/notebook and the 202
      folder: str  # the effective folder, absolute
      folder_source: Literal["saved", "environment"]
      auto_material: bool
      pending_notes: int
      pending_requests: int
      failed_requests: list[FailedRequestView]
      last_error: str | None
      state_rebuilt: bool


  class MaterialRequest(BaseModel):  # frozen, extra="forbid"; body of POST /v1/notebook/requests
      text: str  # stripped, 1–500 characters
  ```
- `taskLabel(task: LlmTask): string` returns the four labels above.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_llm_tasks_order`: `LLM_TASKS == ("conversation", "corrections", "notes", "material")`.
  - `test_notebook_settings_strip_and_bound`:
    - `NotebookSettings(folder="  /a  ").folder == "/a"`;
    - `NotebookSettings(folder="").folder is None`;
    - 1025 characters raise `ValidationError`;
    - an unknown field raises.
  - `test_material_request_is_trimmed_and_bounded`: `"  x "` becomes `"x"`. `""`, `"   "` and 501 characters raise.
  - In the api's `test_domain_llm.py`: `to_view` lists four tasks, in order, and `notes` and `material` are `same_as_conversation=True` on a fresh config.
  - In the UI tests: `taskLabel('notes') === 'Notes'` and `taskLabel('material') === 'Material'`. The Tasks block renders four rows.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest packages/contracts/tests -q`
  Expected: FAIL with `ModuleNotFoundError: vt_contracts.notebook`.

- [ ] **Step 3 [IMPL]: write the contracts, the labels (`"notes": "Notes"`, `"material": "Material"` in `_TASK_LABELS`, and the same map in `taskLabel`), then `just types`.**

- [ ] **Step 4 [IMPL]: run the suites.**
  Run: `uv run pytest packages/contracts/tests -q && just test-py && just test-ui`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(contracts): notebook settings and the Notes and Material tasks`.

---

### Task 2: Domain, part 1: paths, front matter, JSON answers, session note, state

**Files:**
- [IMPL] Modify:
  - `services/api/pyproject.toml`: add `pyyaml>=6.0.3`.
  - root `pyproject.toml`: add `types-pyyaml` to the dev group.
  - `uv.lock`.
- [IMPL] Create under `services/api/src/vt_api/domain/notebook/`:
  - `__init__.py` (docstring only);
  - `paths.py`;
  - `frontmatter.py`;
  - `answers.py`;
  - `session.py`;
  - `state.py`.
- [TEST] Create:
  - `services/api/tests/unit/test_notebook_paths.py`;
  - `test_notebook_frontmatter.py`;
  - `test_notebook_answers.py`;
  - `test_notebook_session.py`;
  - `test_notebook_state.py`.

**Interfaces:**
- Produces:
  ```python
  # paths.py
  SESSIONS_DIR: Final = PurePosixPath("sessions")
  EXERCISES_DIR: Final = PurePosixPath("exercises")
  GUIDES_DIR: Final = PurePosixPath("guides")
  PROGRESS_FILE: Final = PurePosixPath("progress.md")
  STATE_FILE: Final = PurePosixPath(".tutor/state.json")
  SLUG_MAX: Final = 60


  def slugify(text: str, *, fallback: str = "untitled") -> str: ...
  def session_path(started: datetime, taken: Collection[str]) -> PurePosixPath: ...
  def exercises_path(key: str) -> PurePosixPath: ...  # exercises/<slug>.md
  def guide_path(category: str, slug: str) -> PurePosixPath: ...  # guides/<slug>/<slug>.md


  # frontmatter.py
  class FrontMatterError(ValueError):
      line: int | None  # 1-based line in the file, when YAML reports one
      message: str


  def split_front_matter(text: str) -> tuple[dict[str, object], str]: ...
  def join_front_matter(meta: Mapping[str, object], body: str) -> str: ...
  def set_keys(text: str, updates: Mapping[str, object]) -> str: ...


  # answers.py
  class AnswerParseError(ValueError): ...


  def parse_json_answer[T: BaseModel](raw: str, model: type[T]) -> T: ...


  # session.py
  @dataclass(frozen=True, slots=True)
  class NoteCorrection:
      corrected: str
      items: tuple[CorrectionItem, ...]  # vt_contracts.ws


  @dataclass(slots=True)
  class Turn:
      turn_id: str
      source: Literal["text", "voice"]
      learner: str
      tutor: str = ""
      interrupted: bool = False
      correction: NoteCorrection | None = None


  class SessionRecord:
      def __init__(self, *, started: datetime, level: CefrLevel, conversation_model: str) -> None: ...

      started: datetime  # read-only property

      def learner(self, turn_id: str, text: str, source: Literal["text", "voice"]) -> None: ...
      def tutor(self, turn_id: str, text: str, *, interrupted: bool) -> None: ...
      def correction(self, turn_id: str, corrected: str, items: Sequence[CorrectionItem]) -> None: ...
      @property
      def turns(self) -> tuple[Turn, ...]: ...


  AGENT_KEYS: Final = (
      "notes",
      "notes_attempts",
      "notes_error",
      "title",
      "summary",
      "topic",
      "mistakes",
      "vocabulary",
      "requests",
  )


  @dataclass(frozen=True, slots=True)
  class NoteMistake:
      key: str
      label: str
      examples: tuple[str, ...]


  @dataclass(frozen=True, slots=True)
  class SessionMeta:
      path: PurePosixPath
      started: datetime
      notes: Literal["pending", "done"]
      attempts: int
      title: str | None
      summary: str | None
      mistakes: tuple[NoteMistake, ...]
      requests: tuple[str, ...]


  def render_session_note(record: SessionRecord, ended: datetime) -> str: ...
  def read_session_meta(path: PurePosixPath, text: str) -> SessionMeta | None: ...
  def transcript_for_model(text: str, budget: int) -> str: ...


  # state.py
  STATE_VERSION: Final = 1


  class CreatedFile(BaseModel):
      path: str
      kind: Literal["exercises", "guide"]
      key: str
      created: date


  class ExerciseItemRecord(BaseModel):
      id: str  # "<key>/<set>/<number>"
      path: str
      set: int
      number: int
      prompt: str
      answers: list[str]
      verdict: Literal["right", "wrong"] | None = None


  class QueuedRequest(BaseModel):
      id: str
      text: str
      source: Literal["conversation", "api"]
      attempts: int = 0
      error: str | None = None


  class FailedRequest(BaseModel):
      id: str
      text: str
      error: str


  class NotebookState(BaseModel):
      version: Literal[1] = 1
      created: list[CreatedFile] = []
      deleted: list[CreatedFile] = []
      items: list[ExerciseItemRecord] = []
      requests: list[QueuedRequest] = []
      failed: list[FailedRequest] = []
      agent_focus: str | None = None
      agent_advice: list[str] | None = None


  class StateError(ValueError): ...


  def parse_state(text: str) -> NotebookState: ...  # raises StateError
  def dump_state(state: NotebookState) -> str: ...  # JSON, indent 2
  def reconcile(state: NotebookState, existing: Collection[str]) -> NotebookState: ...
  def was_deleted(state: NotebookState, kind: Literal["exercises", "guide"], key: str) -> bool: ...
  ```

**Behaviour that tests and signatures leave open:**
- **`slugify`:** apply NFKD, drop combining marks, lowercase, replace runs of anything outside `[a-z0-9]` with `-`, strip `-`, cut to 60, strip `-` again. An empty result slugifies `fallback`; if that is empty too, the result is `"untitled"`.
- **`session_path`:** `sessions/YYYY-MM-DD-HHMM.md` from `started`. If that name is in `taken`, add `-2`, `-3` and so on before `.md`.
- **Front matter format:** `---\n<yaml>---\n<body>`, where the body is everything after the closing line, kept byte for byte.
  - `split_front_matter` on text with no opening `---` line returns `({}, text)`.
  - YAML that is not a mapping raises `FrontMatterError`.
  - `set_keys` changes only the given keys, keeps the order of the others, and appends new keys at the end.
- **`parse_json_answer`:**
  - strips a fenced block (```` ```json … ``` ````);
  - takes the text from the first `{` to the last `}`;
  - parses it with `json.loads`, then `model.model_validate`.
  - Every failure raises `AnswerParseError` with a message of one line under 300 characters that names the first problem. The retry prompt in Task 5 uses that message.
- **`render_session_note`:** front matter keys, in order:
  - `type: session`;
  - `started` and `ended` (ISO 8601 with offset);
  - `level`;
  - `conversation_model`;
  - `notes: pending`, `notes_attempts: 0`, `notes_error: null`.

  The body is `\n## Conversation\n\n` and then, per turn:
  ```
  **You:** <text>                      (voice turns: **You (voice):** <text>)

  > **Correction:** <corrected>
  > - ~~<original>~~ → **<suggestion>**: <explanation>

  **Tutor:** <text>                    (interrupted: append " *(interrupted)*")

  ```
  A turn without a correction has no quote block. A turn without a tutor reply has no `**Tutor:**` line.
- **`read_session_meta`** returns `None` when the front matter fails to parse or `type` is not `session`. Unknown or badly typed agent keys read as empty.
- **`transcript_for_model`:** the body only. If it is over `budget` characters, keep its first and last `budget // 2` characters, joined by `\n\n[…]\n\n`.
- **`reconcile`** moves every `created` entry whose `path` is not in `existing` to `deleted`, and drops `items` whose `path` is gone.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_slugify_folds_and_bounds`: these slugify as follows:

    | Input | Slug |
    |---|---|
    | `"Guía de entrevistas"` | `"guia-de-entrevistas"` |
    | `"Pasado simple (irregular)"` | `"pasado-simple-irregular"` |
    | `"../../etc"` | `"etc"` |
    | `"!!!"` | `"untitled"` |
    | `"a" * 80` | 60 characters |

    Also: `slugify("", fallback="Notes") == "notes"`, and no result contains `/` or equals `.` or `..`.
  - `test_session_path_avoids_collisions`: 15:30 on 2026-12-01 gives `sessions/2026-12-01-1530.md`. With that name in `taken` it gives `…-1530-2.md`; with both taken, `…-1530-3.md`.
  - `test_set_keys_keeps_body_and_other_keys`:
    - on a note with a learner-added key `mood: good` and an edited body, `set_keys(text, {"notes": "done", "title": "T"})` keeps `mood`;
    - the body is byte-identical;
    - `title` is added at the end.
  - `test_split_front_matter_reports_line`: an unclosed `[` inside the YAML raises `FrontMatterError` with `line` equal to the file line.
  - `test_parse_json_answer_tolerates_wrapping`:
    - a fenced answer, an answer with prose before and after, and a bare one all parse;
    - `"nothing"` raises `AnswerParseError`;
    - a missing required field raises `AnswerParseError` whose message names the field.
  - `test_render_session_note_shape`: a record with:
    - a text turn with a correction;
    - a voice turn whose reply was interrupted;
    - a third turn with no reply.

    The rendered note has the front matter above, `notes: pending`, and the body lines exactly as specified.
  - `test_read_session_meta_reads_agent_keys`: a note completed with `mistakes` reads them back as `NoteMistake`s. A note with `type: guide` gives `None`.
  - `test_transcript_budget_keeps_both_ends`: a 10,000-character body with budget 1,000 gives the first 500 and last 500 characters around `[…]`.
  - `test_state_round_trip_and_reconcile`:
    - `parse_state(dump_state(s)) == s`;
    - `reconcile` moves a missing file to `deleted`, and `was_deleted(state, "exercises", key)` is then `True`;
    - `parse_state("{")` and `parse_state('{"version": 2}')` raise `StateError`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit -q -k notebook`
  Expected: FAIL with `ModuleNotFoundError: vt_api.domain.notebook`.

- [ ] **Step 3 [IMPL]: add the dependencies and write the five modules.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `uv run pytest services/api/tests/unit -q -k notebook && uv run lint-imports`
  Expected: PASS, with all contracts kept.

- [ ] **Step 5 [TEST]: audit.** Include Review Focus 5. Then commit: `feat(api): learning folder domain: paths, front matter, session note, state`.

---

### Task 3: Domain, part 2: progress, mistakes, exercises, guides, memory

**Files:**
- [IMPL] Create in `services/api/src/vt_api/domain/notebook/`:
  - `progress.py`;
  - `mistakes.py`;
  - `exercises.py`;
  - `guides.py`;
  - `memory.py`.
- [TEST] Create:
  - `services/api/tests/unit/test_notebook_progress.py`;
  - `test_notebook_mistakes.py`;
  - `test_notebook_exercises.py`;
  - `test_notebook_guides.py`;
  - `test_notebook_memory.py`.

**Interfaces:**
- Consumes: Task 2 (`split_front_matter`, `join_front_matter`, `slugify`, `SessionMeta`, `NoteMistake`, `ExerciseItemRecord`).
- Produces:
  ```python
  # progress.py
  PROGRESS_BODY: Final = (
      "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n"
  )


  class Goal(BaseModel):  # extra="allow"; a plain string validates as Goal(title=<string>)
      id: str | None = None
      title: str  # 1–200
      status: Literal["active", "done", "dropped"] = "active"
      since: date | None = None


  class ProgressData(BaseModel):  # extra="allow"
      type: Literal["progress"] = "progress"
      goals: list[Goal] = []
      focus: str | None = None
      advice: list[str] = []
      updated: datetime | None = None


  class BrokenProgressError(ValueError):
      line: int | None
      message: str


  class GoalClose(BaseModel):
      id: str
      status: Literal["done", "dropped"]


  class ProgressOps(BaseModel):
      add_goals: list[str] = Field([], max_length=2)
      close_goals: list[GoalClose] = []
      focus: str | None = None
      advice: list[str] | None = Field(None, max_length=5)


  @dataclass(frozen=True, slots=True)
  class AgentWrote:
      focus: str | None
      advice: tuple[str, ...] | None


  def read_progress(text: str | None) -> ProgressData: ...  # raises BrokenProgressError
  def apply_progress(
      text: str | None, ops: ProgressOps, *, wrote: AgentWrote, today: date, now: datetime
  ) -> tuple[str, AgentWrote]: ...  # raises BrokenProgressError


  # mistakes.py
  RECURRING_SESSIONS: Final = 3


  @dataclass(frozen=True, slots=True)
  class KeyCount:
      key: str
      label: str
      sessions: int
      examples: tuple[str, ...]


  def key_counts(metas: Iterable[SessionMeta]) -> list[KeyCount]: ...
  def recurring(counts: Sequence[KeyCount]) -> list[KeyCount]: ...
  def normalise_key(raw: str, known: Collection[str]) -> str: ...


  # exercises.py
  BLANK: Final = "____"


  class ExerciseItem(BaseModel):  # prompt has exactly one BLANK
      prompt: str
      answers: list[str] = Field(min_length=1)
      hint: str | None = None


  class ExerciseSet(BaseModel):
      title: str
      items: list[ExerciseItem] = Field(min_length=5, max_length=10)


  @dataclass(frozen=True, slots=True)
  class FilledItem:
      record: ExerciseItemRecord
      answer: str


  @dataclass(frozen=True, slots=True)
  class Verdict:
      item_id: str
      correct: bool
      explanation: str


  def append_set(
      text: str | None, *, key: str, exercises: ExerciseSet, set_number: int, today: date
  ) -> tuple[str, list[ExerciseItemRecord]]: ...
  def answer_matches(answer: str, accepted: Sequence[str]) -> bool: ...
  def filled_items(text: str, records: Sequence[ExerciseItemRecord]) -> list[FilledItem]: ...
  def write_verdicts(text: str, verdicts: Sequence[tuple[FilledItem, Verdict]]) -> str: ...


  # guides.py
  GUIDE_MAX_CHARS: Final = 20_000


  def render_guide(
      *, title: str, category: str, body: str, request: str | None, created: date
  ) -> str: ...


  # memory.py
  MEMORY_MAX_CHARS: Final = 1500


  def memory_block(
      progress: ProgressData | None, counts: Sequence[KeyCount], last_summary: str | None
  ) -> str: ...
  ```

**Behaviour that tests and signatures leave open:**
- **`read_progress(None)`** returns an empty `ProgressData`.
- **What counts as broken.** `BrokenProgressError` is raised only for YAML that does not parse or a wrong type (`goals` not a list, a goal neither a mapping nor a string), and carries the line when known.
- **`apply_progress`:**
  1. Fills in missing goal ids with the first free `g<n>`, missing `since` with `today`, and the default status.
  2. Adds `add_goals`, skipping titles equal to an existing goal's under `casefold()`.
  3. Closes only `active` goals; ids that are unknown or not active are ignored.
  4. Focus: if the file's `focus` is non-empty and differs from `wrote.focus`, the learner owns it and `ops.focus` is ignored. Otherwise, a non-`None` `ops.focus` is set.
  5. Advice: the same rule with `wrote.advice`.
  6. Sets `updated=now`.
  7. Keeps the body, or writes `PROGRESS_BODY` when the file was new.
  8. Returns the new text and an `AgentWrote` holding the focus and advice the agent now owns, unchanged where the learner owns them.
- **`key_counts`:**
  - counts distinct sessions per key;
  - takes the label from the most recent session;
  - collects up to 3 examples;
  - sorts by sessions (descending), then key.
- **`normalise_key`** slugifies; when the slug is in `known` it is returned as is.
- **`append_set`:**
  - On a new file it writes front matter (`type: exercises`, `key`, `title`, `created`) and an `# <title>` heading.
  - It always appends, per set:
    ```
    \n## Set <n> · <YYYY-MM-DD>\n\n
    <i>. <prompt>
       > [!success]- Solution
       > <answers joined by " / ">
    ```
    Items are numbered from 1 in each set.
  - It returns one `ExerciseItemRecord` per item, with `id = f"{key}/{n}/{i}"`.
- **`answer_matches`:** both sides are `casefold()`ed, internal whitespace is collapsed, and trailing `.!?` and spaces are stripped.
- **`filled_items`:**
  - For each record without a verdict, it finds `## Set <set>` and, inside it, the line starting with `<number>. `.
  - It splits the record's prompt at `____` into a prefix and a suffix. If the line still contains `____`, the item is not filled.
  - If the line starts with the prefix and ends with the suffix (compared after stripping whitespace), the text between them is the answer.
  - Anything else is skipped.
- **`write_verdicts`** inserts one line indented three spaces right after each item's line, before its callout: `✓` when correct, else `✗ <first accepted answer>: <explanation>`.
- **`render_guide`:**
  - strips one leading front-matter block from `body`;
  - truncates it to `GUIDE_MAX_CHARS`, then appends `\n\n*(shortened)*` if cut;
  - writes the front matter `type: guide`, `title`, `category`, `created`, and `request` if given;
  - adds an `# <title>` heading if the body does not start with one.
- **`memory_block`:**
  - Returns `""` when there are no goals, focus, counts or summary.
  - Otherwise, these lines, omitting the empty ones:
    ```
    What you know about this learner from their learning folder:
    - Goals: <up to 5 active goal titles, "; "-joined>
    - Focus: <focus>
    - Recurring mistakes: <up to 5 "label (N sessions)", "; "-joined>
    - Last session: <summary>
    ```
  - It is cut to `MEMORY_MAX_CHARS`, shortening the last-session summary first.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_progress_plain_string_goal_is_active` (Review Focus 3): `goals: ["Learn phrasal verbs"]` reads as one active goal. `apply_progress` gives it id `g1` and `since=today`.
  - `test_progress_agent_never_reopens_or_retitles`:
    - a file where the learner set `g1` to `done` and renamed `g2`;
    - ops that close `g2`, close `g1` and add a goal with `g2`'s old title.

    Afterwards `g1` stays `done`, `g2` is closed with the learner's title, and the old title is added as a new goal.
  - `test_progress_focus_owned_by_learner`:
    - with `wrote.focus="A"` and file `focus: "B"`, `ops.focus="C"` leaves `B`;
    - with file `focus: ""`, the result is `C`, and the returned `wrote.focus == "C"`.
  - `test_progress_broken_yaml_raises_with_line`: `goals: [` raises `BrokenProgressError` with its line. `goals: 3` raises.
  - `test_progress_new_file_body`: `apply_progress(None, …)` ends with `PROGRESS_BODY`. A learner's body is kept byte for byte.
  - `test_key_counts_distinct_sessions`: the same key twice in one note counts once. Three notes give `recurring() == [that key]`; two give `[]`.
  - `test_append_set_and_records`:
    - a 5-item set on `None` writes the front matter, the `## Set 1 · 2026-12-01` heading and five callouts, with record ids `past-simple-irregular/1/1`…`/5`;
    - a second call on that text appends `## Set 2`.
  - `test_exercise_set_requires_one_blank`: a prompt with zero or two `____` raises `ValidationError`, and so do 4 or 11 items.
  - `test_filled_items_and_verdicts`:
    - the learner replaced item 1's blank with `"went"` and item 2's with `"goed"`, and rewrote item 3 entirely;
    - `filled_items` returns items 1 and 2 only;
    - `write_verdicts` puts `   ✓` under item 1 and `   ✗ went: …` under item 2, each before its callout.
  - `test_answer_matches_normalises`: `answer_matches(" Went. ", ["went"])` holds. `answer_matches("go", ["went"])` does not.
  - `test_render_guide_strips_model_front_matter_and_truncates`: a body starting with `---\ntitle: x\n---` loses it. A 25,000-character body is cut to 20,000 plus the marker.
  - `test_memory_block_empty_and_capped`: everything empty gives `""`. A 3,000-character summary gives a block of at most 1,500 characters that still holds the goals line.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit -q -k "notebook_progress or notebook_mistakes or notebook_exercises or notebook_guides or notebook_memory"`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write the five modules.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `uv run pytest services/api/tests/unit -q -k notebook && uv run lint-imports`
  Expected: PASS.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): progress operations, mistake keys, exercises, guides and the tutor's memory`.

---

### Task 4: Storage: the folder store and the notebook settings

**Files:**
- [IMPL] Create:
  - `services/api/src/vt_api/ports/notebook.py`;
  - `services/api/src/vt_api/adapters/local_folder.py`;
  - `services/api/src/vt_api/adapters/sql/notebook_settings.py`;
  - `services/api/src/vt_api/adapters/sql/migrations/versions/v0005_notebook_settings.py`.
- [IMPL] Modify `services/api/src/vt_api/adapters/sql/tables.py`, to add `NotebookSettingsRow`.
- [TEST] Create `services/api/tests/unit/test_local_folder.py`.
- [TEST] Extend `test_sql_storage.py` (the migration and the repository).

**Interfaces:**
- Produces:
  ```python
  # ports/notebook.py
  @dataclass(frozen=True, slots=True)
  class Stamp:
      mtime_ns: int
      size: int


  @dataclass(frozen=True, slots=True)
  class FileText:
      text: str
      stamp: Stamp


  class FolderUnavailableError(OSError):
      message: str


  class PathOutsideFolderError(ValueError): ...


  class FolderStore(Protocol):
      @property
      def root(self) -> Path: ...
      async def ensure(self) -> None: ...  # mkdir -p, then a write probe; FolderUnavailableError
      async def read(self, path: PurePosixPath) -> FileText | None: ...
      async def write(self, path: PurePosixPath, text: str) -> None: ...
      async def write_if_unchanged(
          self, path: PurePosixPath, text: str, expected: Stamp | None
      ) -> bool: ...
      async def list(
          self, directory: PurePosixPath, *, recursive: bool = False
      ) -> list[PurePosixPath]: ...


  type FolderStoreFactory = Callable[[Path], FolderStore]


  class NotebookSettingsRepository(Protocol):
      async def load(self) -> NotebookSettings | None: ...
      async def save(self, settings: NotebookSettings) -> None: ...


  # adapters/local_folder.py
  class LocalFolderStore:  # implements FolderStore; blocking I/O in anyio.to_thread
      def __init__(self, root: Path) -> None: ...


  # adapters/sql/notebook_settings.py
  class SqlNotebookSettingsRepository:  # implements NotebookSettingsRepository
      def __init__(self, database: Database) -> None: ...
  ```
- **Table `notebook_settings`:** single row (`id = 1` check constraint), `folder String(1024) NULL`, `auto_material Boolean NOT NULL server_default false`, `updated_at`. It is written with `write_single_row`.
- **Migration 0005** revises 0004, creates the table, and drops it on downgrade.

**Behaviour that tests and signatures leave open:**
- **Paths.** Every method takes a relative `PurePosixPath`.
  - An absolute path or a `..` part raises `PathOutsideFolderError`.
  - So does a path whose resolved real path falls outside `root.resolve()`, symlinks included.
- **`write`** creates the parent folders and writes a temporary file in the same folder, then calls `os.replace` (atomic).
- **`write_if_unchanged`** returns `False` without writing when the current stamp differs from `expected`, or when `expected is None` and the file exists.
- **`list`** returns `.md` and `.json` files sorted, skips dot-folders unless the directory itself is one, and returns an empty list for a missing directory.
- **`read`** decodes UTF-8 with `errors="replace"`.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_write_is_atomic_and_creates_parents`: writing `guides/a/b.md` creates the folders. No temporary file remains.
  - `test_paths_cannot_escape`: `../x.md`, `/etc/passwd`, and a symlink inside the folder that points outside each raise `PathOutsideFolderError` on `read` and `write`.
  - `test_write_if_unchanged`:
    - with the stamp just read, it returns `True`;
    - after another write to the file, the old stamp gives `False` and the content is left alone;
    - `expected=None` on an existing file gives `False`.
  - `test_ensure_reports_unwritable_folder`: a read-only folder (mode `0o555`) raises `FolderUnavailableError`. This is skipped when running as root.
  - `test_list_skips_dot_folders`: `.tutor/state.json` is not listed under `PurePosixPath(".")` with `recursive=True`.
  - `test_notebook_settings_round_trip`: `load()` is `None` on a fresh database. After `save(NotebookSettings(folder="/x", auto_material=True))` it reads back equal. A second save updates the single row.
  - `test_migration_0005_up_and_down`: from a database at 0004, upgrade creates `notebook_settings` and downgrade removes it. The table and migration agreement test passes.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_local_folder.py services/api/tests/unit/test_sql_storage.py -q`
  Expected: FAIL with `ModuleNotFoundError: vt_api.adapters.local_folder` and `vt_api.ports.notebook`.

- [ ] **Step 3 [IMPL]: write the port, the adapter, the row, the repository and migration 0005.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): folder store and notebook settings storage`.

---

### Task 5: Prompts, answer schemas and a model per task

**Files:**
- [IMPL] Modify:
  - `services/api/src/vt_api/teacher/prompts.py`: `CONVERSATION` gains `$memory` and the material instruction. Add the notebook templates.
  - `services/api/src/vt_api/teacher/conversation.py`: `reply_messages(..., memory="")` and `explanation_language()`.
  - `services/api/src/vt_api/services/llm.py`: `task_model()`.
- [IMPL] Create `services/api/src/vt_api/teacher/notebook.py`.
- [TEST] Modify `services/api/tests/unit/test_teacher.py` and `test_llm_service.py`.
- [TEST] Create `services/api/tests/unit/test_teacher_notebook.py`.

**Interfaces:**
- Consumes: Tasks 2–3 (`ProgressOps`, `ProgressData`, `ExerciseSet`, `FilledItem`, `KeyCount`).
- Produces:
  ```python
  # teacher/conversation.py
  def explanation_language(profile: LearnerProfile, native_language: str) -> str: ...
  def reply_messages(
      history: Sequence[ChatMessage],
      profile: LearnerProfile,
      topic: str | None = None,
      memory: str = "",
  ) -> list[ChatMessage]: ...


  # teacher/notebook.py: answer schemas (pydantic, extra ignored)
  class MistakeAnswer(BaseModel):
      key: str
      label: str
      examples: list[str] = Field([], max_length=5)


  class VocabularyAnswer(BaseModel):
      term: str
      meaning: str
      example: str = ""


  class VerdictAnswer(BaseModel):
      item: str
      correct: bool
      explanation: str = ""


  class NotesAnswer(BaseModel):
      title: str = Field(min_length=1, max_length=120)
      summary: str = Field(max_length=600)
      topic: str
      mistakes: list[MistakeAnswer] = Field([], max_length=10)
      vocabulary: list[VocabularyAnswer] = Field([], max_length=15)
      progress: ProgressOps = ProgressOps()
      verdicts: list[VerdictAnswer] = []
      requests: list[str] = Field([], max_length=5)


  class MaterialPlan(BaseModel):
      kind: Literal["exercises", "guide"]
      title: str = Field(min_length=1, max_length=120)
      key: str | None = None  # exercises
      category: str | None = None  # guide
      outline: list[str] = Field([], max_length=12)


  # teacher/notebook.py: message builders
  def notes_messages(
      *,
      transcript: str,
      profile: LearnerProfile,
      native_language: str,
      known_keys: Sequence[KeyCount],
      progress: ProgressData | None,
      to_check: Sequence[FilledItem],
      today: date,
  ) -> list[ChatMessage]: ...
  def plan_messages(
      *,
      request: str,
      profile: LearnerProfile,
      native_language: str,
      known_keys: Sequence[KeyCount],
      avoid: Sequence[str],
  ) -> list[ChatMessage]: ...
  def exercises_messages(
      *,
      key: str,
      label: str,
      examples: Sequence[str],
      profile: LearnerProfile,
      native_language: str,
      request: str | None,
  ) -> list[ChatMessage]: ...
  def guide_messages(
      *, plan: MaterialPlan, profile: LearnerProfile, native_language: str, request: str | None
  ) -> list[ChatMessage]: ...
  def retry_messages(
      messages: Sequence[ChatMessage], raw: str, problem: str
  ) -> list[ChatMessage]: ...


  # services/llm.py
  @dataclass(frozen=True, slots=True)
  class TaskModel:
      model: ChatModel
      task: ResolvedTask


  async def task_model(self, task: LlmTask) -> TaskModel: ...  # LlmService method
  ```

**Behaviour that tests and signatures leave open:**
- **`CONVERSATION`:**
  - It ends with `$topic$memory`. `memory` is `"\n\n" + block` when the block is non-empty, else `""`.
  - It gains this bullet, verbatim, after the corrections bullet: `- If the learner asks you to prepare exercises or a guide, say you will leave them in their learning folder after this conversation; never pretend to show them here.`
- **The notebook prompts** each end with "Reply with JSON only, no other text, in exactly this shape:" and the JSON shape, following `CORRECTIONS`. The guide-writing prompt is the exception: it asks for Markdown only.
- **The Notes prompt** lists the known keys (`key: label`) and tells the model to reuse one when the mistake is the same. It shows `progress` as YAML, and each item to check as `id | prompt | accepted answers | learner's answer`.
- **`retry_messages`** appends the raw answer as an assistant message and a user message: `"That answer could not be used: <problem>. Reply again with JSON only, in exactly the shape asked for."`
- **`explanation_language`** returns today's text from `correction_messages`, which then calls it.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `test_reply_messages_adds_memory_once`:
    - with `memory="M"`, the system prompt ends with `"\n\nM"`;
    - with `memory=""`, it equals today's prompt plus the new material bullet;
    - the system prompt is the same for every call with the same arguments.
  - `test_notes_messages_lists_keys_and_items`: the system or user text contains `past-simple-irregular: Irregular past simple`, the item id and the learner's answer, and the explanation language for `explanations="native"`, `es`.
  - `test_notes_answer_defaults`: `NotesAnswer.model_validate({"title": "T", "summary": "S", "topic": "x"})` is valid, with empty lists.
  - `test_material_plan_kinds`: `kind="video"` raises `ValidationError`.
  - `test_retry_messages_appends_problem`: the last message is `user` and contains the problem text.
  - `test_task_model_follows_conversation`: with nothing saved, `task_model("notes").task.provider_id == "environment"`. After assigning `notes` to a registered provider, it is that provider's id and model.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_teacher.py services/api/tests/unit/test_teacher_notebook.py services/api/tests/unit/test_llm_service.py -q`
  Expected: FAIL (ImportError for `teacher.notebook`, and `TypeError` for `memory`).

- [ ] **Step 3 [IMPL]: write the prompts, builders, schemas and `task_model`.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): prompts and answer formats for notes and study material`.

---

### Task 6: NotebookService: settings, saving a session, memory, requests, status

**Files:**
- [IMPL] Create:
  - `services/api/src/vt_api/services/notebook.py`;
  - `services/api/src/vt_api/services/provider_gate.py`.
- [TEST] Create:
  - `services/api/tests/unit/test_notebook_service.py`;
  - `test_provider_gate.py`.

**Interfaces:**
- Consumes:
  - Task 1's contracts;
  - Tasks 2–3's domain;
  - Task 4's `FolderStore`, `FolderStoreFactory` and `NotebookSettingsRepository`;
  - Task 5's `LlmService.task_model`.
- Produces:
  ```python
  # services/provider_gate.py
  class ProviderGate:
      def opened(self, provider_id: str) -> None: ...
      def closed(self, provider_id: str) -> None: ...  # never below zero
      def busy(self, provider_id: str) -> bool: ...
      async def wait_free(self, provider_id: str) -> None: ...  # returns at once when not busy


  # services/notebook.py
  class InvalidFolderError(ValueError):
      message: str  # → 422


  class UnknownRequestError(LookupError): ...  # → 404


  class NotebookService:
      def __init__(
          self,
          *,
          repository: NotebookSettingsRepository,
          folders: FolderStoreFactory,
          default_folder: Path,
          worker: "NotebookWorker",
          gate: ProviderGate,
          now: Callable[[], datetime] = _local_now,
          new_id: Callable[[], str] = lambda: uuid4().hex,
      ) -> None: ...
      async def view(self) -> NotebookView: ...
      async def save(self, settings: NotebookSettings) -> NotebookView: ...
      async def auto_material(self) -> bool: ...
      async def store(self) -> FolderStore: ...  # the effective folder's store
      async def memory(self) -> str: ...  # never raises; "" on any error
      def conversation_opened(self, provider_id: str) -> None: ...
      def conversation_closed(self, provider_id: str) -> None: ...
      async def save_session(self, record: SessionRecord) -> None: ...  # never raises
      async def request_material(self, text: str) -> NotebookView: ...
      async def dismiss(self, request_id: str) -> NotebookView: ...  # UnknownRequestError
      async def start(self) -> None: ...
      async def aclose(self) -> None: ...
  ```
  `NotebookWorker` is defined in Task 7. Here the service takes it as a constructor argument and calls only:
  - `enqueue_notes(root: Path, path: PurePosixPath)`;
  - `enqueue_requests(root: Path)`;
  - `recover(root: Path)`;
  - `run()`, as a task started by `start()`;
  - `last_error: str | None`;
  - `state_rebuilt: bool`.

  Task 6's tests pass a fake worker with these members.

**Behaviour that tests and signatures leave open:**
- **`save`:**
  - Applies `os.path.expanduser` to the folder and drops a trailing separator.
  - A path that is not absolute raises `InvalidFolderError("The folder must be an absolute path.")`.
  - `store.ensure()` failing raises `InvalidFolderError(<the adapter's message>)`.
  - Then it saves the settings and returns the view.
  - `None` saves the folder as unset, so `VT_NOTES_DIR` applies.
- **`save_session`:**
  - Does nothing when the record has no learner turn.
  - Otherwise it renders the note with `ended=now()` and writes it through the effective store with `write_if_unchanged(path, text, None)`, at a fresh `session_path`.
  - If the effective folder raises `FolderUnavailableError` and differs from `default_folder`, it writes to `default_folder` instead and sets the status error: `"The learning folder <saved> could not be written (<reason>); the note was saved in <default> instead."`
  - If that fails too, it logs and sets the status error: `"A conversation could not be saved: <reason>."`
  - On success it calls `worker.enqueue_notes(root, path)`.
- **`memory`:**
  - Reads `progress.md` and every session's meta from the effective store.
  - Passes the progress (`None` if missing or broken), `key_counts` and the summary of the newest note with `notes: done` to `memory_block`.
- **`request_material`** appends a `QueuedRequest(id=new_id(), text, source="api")` to `state.json` in the effective store, then calls `worker.enqueue_requests(root)`.
- **`dismiss`** removes the id from `state.failed`; an unknown id raises `UnknownRequestError`.
- **`view`:**
  - `pending_notes` counts session notes with `notes: pending`.
  - `pending_requests` is `len(state.requests)`.
  - `failed_requests` comes from `state.failed`.
  - `last_error` is the service's status error, or else the worker's `last_error`.
  - `state_rebuilt` is the worker's.
- **`start`** calls `worker.recover(root)` for the effective folder and starts `worker.run()`. **`aclose`** cancels it.

- [ ] **Step 1 [TEST]: write the failing tests** (in-memory fake `FolderStore`, fake repository, fake worker).
  - `test_save_rejects_relative_and_expands_home` (Review Focus 4):
    - `"notes"` raises `InvalidFolderError` with the exact message;
    - `"~/notes/"` saves `str(Path.home() / "notes")`.
  - `test_save_session_writes_note_and_enqueues`: a record with one turn writes `sessions/2026-12-01-1530.md` with `notes: pending`, and the worker receives `enqueue_notes(root, that path)`.
  - `test_save_session_skips_empty_conversation`: no learner turn means no file and no job.
  - `test_save_session_falls_back_to_default_folder`:
    - when the saved folder's store raises `FolderUnavailableError`, the note lands in `default_folder`;
    - `view().last_error` names both folders.
  - `test_same_minute_sessions_do_not_collide`: two records started in the same minute are written to `…-1530.md` and `…-1530-2.md`.
  - `test_memory_reads_folder`:
    - with a `progress.md` holding one active goal and three notes sharing a key, `memory()` contains the goal and `(3 sessions)`;
    - with a broken `progress.md`, `memory()` still returns the mistakes line and does not raise.
  - `test_request_and_dismiss`:
    - `request_material("phrasal verbs")` puts one entry in `state.json`, and `view().pending_requests == 1`;
    - `dismiss("missing")` raises `UnknownRequestError`.
  - `test_gate_waits_and_releases`: after `opened("p")`, `wait_free("p")` blocks; after `closed("p")` it returns. `wait_free("q")` returns at once. `closed` twice never goes negative.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_notebook_service.py services/api/tests/unit/test_provider_gate.py -q`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write `ProviderGate` and `NotebookService`.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): notebook service: folder settings, saved sessions, memory and requests`.

---

### Task 7: NotebookWorker: the Notes pass and the Material jobs

**Files:**
- [IMPL] Create `services/api/src/vt_api/services/notebook_worker.py`.
- [TEST] Create `services/api/tests/unit/test_notebook_worker.py`.

**Interfaces:**
- Consumes:
  - Tasks 2–3's domain;
  - Task 4's `FolderStoreFactory`;
  - Task 5's prompts, schemas and `LlmService.task_model`;
  - `LearnerService.profile()` and `.native_language`;
  - Task 6's `ProviderGate`.
- Produces:
  ```python
  RUN_ATTEMPTS: Final = 3
  MAX_REQUEST_ATTEMPTS: Final = 5
  AUTO_ITEMS_PER_CONVERSATION: Final = 2
  TRANSCRIPT_BUDGET: Final = 24_000  # characters; the builder's call, kept here


  class NotebookWorker:
      def __init__(
          self,
          *,
          llm: LlmService,
          learner: LearnerService,
          folders: FolderStoreFactory,
          gate: ProviderGate,
          auto_material: Callable[[], Awaitable[bool]],
          now: Callable[[], datetime],
          new_id: Callable[[], str],
      ) -> None: ...

      last_error: str | None
      state_rebuilt: bool

      def enqueue_notes(self, root: Path, path: PurePosixPath) -> None: ...
      def enqueue_requests(self, root: Path) -> None: ...
      async def recover(self, root: Path) -> None: ...  # queue pending notes, then requests
      async def run(self) -> None: ...  # forever; one job at a time
      async def drain(self) -> None: ...  # test helper: returns when the queue is empty and idle
  ```

**Behaviour that tests and signatures leave open.** The order inside a Notes job, for `root`, `path`:
1. Read the note. If it is gone, or `notes: done`, finish.
2. Load `state.json`. If it is missing while `sessions/` has other notes, or it fails to parse, rebuild a fresh state and set `state_rebuilt = True`. Then `reconcile` it with the store's file list.
3. Collect:
   - `key_counts` over every session meta;
   - the current `progress.md`, or `None` if broken (remembering the error);
   - the filled items across `exercises/`, auto-marking `answer_matches` as right;
   - the transcript (`TRANSCRIPT_BUDGET`).
4. Resolve `task_model("notes")`. Wait on `gate.wait_free(provider_id)`. Stream and join the answer, then `parse_json_answer(raw, NotesAnswer)`. On `AnswerParseError`, retry once with `retry_messages`.
5. Apply, each with `read` then `write_if_unchanged` (one re-read and re-apply if the stamp moved):
   1. `set_keys` on the note:
      - `notes: done`;
      - `title`, `summary`, `topic` (slug);
      - `mistakes`, with keys through `normalise_key`;
      - `vocabulary`, `requests`;
      - `notes_error: null`.
   2. `apply_progress` with `AgentWrote(state.agent_focus, state.agent_advice)`, skipped when the progress is broken. The resulting `AgentWrote` is stored in the state.
   3. `write_verdicts`, per exercises file, for the code's matches and the model's verdicts. Verdicts are recorded in `state.items`.
   4. Each request goes into `state.requests`, with `source="conversation"`.
6. Save the state. Then process the requests (below), then the automatic items.

**On failure** (`ProviderError`, or `AnswerParseError` after the retry):
- `set_keys` the note with `notes_attempts + 1` and `notes_error` (the message, at most 300 characters);
- set `last_error`;
- count the attempt for this run under `(path, provider_id, model)`.

A note is not queued again in this run once it has 3 attempts under the current `(provider_id, model)`. A different pair means a fresh budget.

**After every Notes job**, success or failure, queue the other `pending` notes still under budget.

**Requests**, processed in order for each queued request:
- plan with `plan_messages`, using `task_model("material")`, the gate and `MaterialPlan`;
- then:
  - **exercises:** `exercises_messages` → `ExerciseSet` → `append_set` on `exercises/<normalise_key(plan.key or plan.title)>.md`. Record the items and a `CreatedFile` if the file is new.
  - **guide:** `guide_messages` → Markdown → `render_guide` → `guides/<slug(category)>/<slug(title)>.md`, with `-2`, `-3` on collision. Record a `CreatedFile` with `key = slugify(title)`.
- requests ignore `was_deleted`: asking again means the learner wants it.
- remove the request when it succeeds.
- when it fails, `attempts += 1` and record the error. At `MAX_REQUEST_ATTEMPTS` it moves to `state.failed`.

**Automatic items** run only when `await auto_material()`, and at most `AUTO_ITEMS_PER_CONVERSATION` after each successful Notes job:
- each `recurring` key whose exercises file does not exist and was not deleted, or whose recorded items all have verdicts, gets a new set. `exercises_messages` is called with `request=None`.
- each goal added in this pass gets a guide planned from the goal's title, unless `was_deleted(state, "guide", slugify(goal title))`.

Failed automatic items are not queued.

**Gate.** `gate.wait_free` is awaited before every model call, with the provider id of the task making that call.

- [ ] **Step 1 [TEST]: write the failing tests.** Use a fake `ChatModel` per task, returning scripted answers and recording the messages, a temp-dir `LocalFolderStore`, and `drain()`.
  - `test_notes_pass_completes_note_and_progress`:
    - after a scripted `NotesAnswer` with one mistake, one goal and `focus`, the note has `notes: done`, `title` and `mistakes`;
    - `progress.md` has goal `g1` and the focus;
    - the note's body is byte-identical.
  - `test_notes_pass_retries_bad_json_once`:
    - first answer `"oops"`, second answer valid: the note is done, and the second call's last message contains the problem;
    - two bad answers: the note stays `pending` with `notes_attempts: 1` and a `notes_error`.
  - `test_failed_notes_stop_after_three_attempts_per_run`: with a provider raising `ProviderError` on every call, the note ends with `notes_attempts: 3` after `drain()`. The fake model was called exactly 3 times.
  - `test_recover_queues_pending_notes_and_requests`: a folder with two pending notes and one queued request is fully processed after `recover(root)` and `drain()`.
  - `test_requests_from_conversation_create_material_even_with_switch_off`:
    - `auto_material` is `False`;
    - the Notes answer has `requests: ["phrasal verbs exercises"]`;
    - the plan answer is `exercises` with key `phrasal-verbs`;
    - result: `exercises/phrasal-verbs.md` exists with `## Set 1`, and `state.created` lists it.
  - `test_failed_request_moves_to_failed_after_five_attempts`:
    - a material provider that always fails;
    - five drains, each preceded by `enqueue_requests`;
    - result: the request is in `state.failed` with its error and gone from `state.requests`.
  - `test_auto_material_only_when_switch_on_and_capped`:
    - three notes share key `k`, and the fourth pass adds two goals;
    - with the switch on, exactly 2 automatic items are created, exercises for `k` first;
    - with it off, none.
  - `test_deleted_material_is_not_regenerated`: `exercises/k.md` was created and the learner deleted it. The next pass with `k` recurring creates nothing for `k`, and `state.deleted` lists it.
  - `test_learner_edits_survive_a_pass`:
    - between reading and writing `progress.md`, the test edits the file (a goal set to `done`), through a store wrapper that edits on first `write_if_unchanged`;
    - after the pass, the goal is still `done` and the agent's new goal is added.
  - `test_verdicts_written_for_filled_items`:
    - item 1 was filled with the right answer and item 2 with a wrong one;
    - the model's verdict for item 2 is wrong, with an explanation;
    - the file shows `✓` and `✗ …`;
    - `state.items` records both verdicts, and a second pass sends no items to check.
  - `test_worker_waits_for_open_conversation_on_same_provider`:
    - after `gate.opened("environment")`, a queued Notes job makes no model call until `gate.closed("environment")`;
    - with Notes on another provider, it proceeds at once.
  - `test_no_key_in_note_or_state`: a provider error whose message contains the provider's key leaves no key text in the note, `state.json` or `last_error`.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_notebook_worker.py -q`
  Expected: FAIL with `ModuleNotFoundError`.

- [ ] **Step 3 [IMPL]: write `NotebookWorker`.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): note-taking worker: notes pass, verdicts, requested and automatic material`.

---

### Task 8: The realtime session records the conversation

**Files:**
- [IMPL] Modify `services/api/src/vt_api/realtime/session.py`.
- [TEST] Modify `services/api/tests/unit/test_session.py`.

**Interfaces:**
- Consumes:
  - Task 2's `SessionRecord`;
  - Task 5's `reply_messages(..., memory=)`;
  - Task 6's `NotebookService.memory`, `conversation_opened`, `conversation_closed` and `save_session`.
- Produces:
  ```python
  CLOSE_GRACE_S: Final = 10.0


  class ConversationSession:
      def __init__(
          self,
          *,
          send: Send,
          send_audio: SendAudio,
          llm: LlmService,
          learner: LearnerService,
          speech: SpeechService,
          notebook: NotebookService,
          clock: Callable[[], float] = time.perf_counter,
          now: Callable[[], datetime] = lambda: datetime.now().astimezone(),
      ) -> None: ...
  ```
  `_Started` gains `memory: str` and `record: SessionRecord`.

**Behaviour:**
- **`_start`:**
  - `memory = await notebook.memory()`;
  - `record = SessionRecord(started=now(), level=profile.level, conversation_model=f"{provider_name} · {model}")`;
  - `notebook.conversation_opened(conversation_task.provider_id)`.

  A second `session.start` closes nothing and opens nothing new: the first start's record and gate stay.
- **Recording:**
  - `learner_said` calls `record.learner(turn_id, text, source)`.
  - `_remember_reply` becomes `_remember_reply(turn_id, parts, interrupted)` and calls `record.tutor(...)` when there is text.
  - A successful `_run_correction` calls `record.correction(turn_id, corrected, items)`.
- **`_run_reply`** passes `started.memory` to `reply_messages`.
- **`close()`:**
  - It is idempotent: the second call returns at once.
  - It sets `_closing = True`, interrupts the reply, and waits up to `CLOSE_GRACE_S` for `_background` (`asyncio.wait`), then cancels what is left.
  - If the session started, it calls `await notebook.save_session(record)` in a `try`, and `notebook.conversation_closed(provider_id)` in its `finally`.
- **`learner_said`** returns without doing anything while `_closing`.

- [ ] **Step 1 [TEST]: write the failing tests**, with a fake `NotebookService` that records calls.
  - `test_close_saves_turns_replies_and_corrections`: two text turns, with replies and one correction, give `save_session` a record whose `turns` hold both, with the correction on the first.
  - `test_close_waits_for_correction_in_flight`:
    - the corrections model answers 0.2 s after `close()` is called;
    - the record has the correction;
    - with a correction slower than the grace (patch `CLOSE_GRACE_S` to 0.1), the record has none and the task is cancelled.
  - `test_close_twice_saves_once` (Review Focus 1): `handle(SessionEnd())`, then `close()`, leads to exactly one `save_session` call and one `conversation_closed`.
  - `test_no_reply_after_close` (Review Focus 2):
    - a voice commit whose transcription finishes during the grace starts no reply and sends no event;
    - the record does not hold that turn.
  - `test_memory_reaches_the_prompt`: with `memory()` returning `"M"`, the conversation model's first call has a system message ending with `"\n\nM"`.
  - `test_gate_opened_and_closed_with_conversation_provider`: `conversation_opened("environment")` happens on start, and `conversation_closed("environment")` on close, even when `save_session` raises.
  - `test_session_without_start_saves_nothing`: `close()` before `session.start` calls neither.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/unit/test_session.py -q`
  Expected: FAIL (`TypeError: unexpected keyword argument 'notebook'`, and missing calls).

- [ ] **Step 3 [IMPL]: make the session changes above.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py`
  Expected: PASS at ≥ 97 %.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): save every conversation and give the tutor the learner's memory`.

---

### Task 9: HTTP routes and wiring

**Files:**
- [IMPL] Create `services/api/src/vt_api/http/notebook.py`.
- [IMPL] Modify:
  - `services/api/src/vt_api/container.py`: build `ProviderGate`, `NotebookWorker` and `NotebookService`; add `notebook` to `Container`; start it, and `aclose` it on exit.
  - `services/api/src/vt_api/http/ws.py`: pass `notebook`.
  - `services/api/src/vt_api/main.py`: include the router.
  - `apps/desktop/src/generated/api.d.ts` and `apps/desktop/openapi.json` (`just types`).
- [TEST] Create `services/api/tests/integration/test_notebook_api.py`.
- [TEST] Modify `test_ws_api.py`, `test_app.py` and `test_openapi.py`, plus any test that builds a `Container`.

**Interfaces:**
- **Routes**, with tag `notebook`:
  - `GET /v1/notebook` → `NotebookView`.
  - `PUT /v1/notebook` (body `NotebookSettings`) → `NotebookView`, or 422 `{"detail": message}` for `InvalidFolderError`.
  - `POST /v1/notebook/requests` (body `MaterialRequest`) → 202 `NotebookView`.
  - `DELETE /v1/notebook/requests/{request_id}` → `NotebookView`, or 404 `{"detail": "No failed request with id <id>."}`.
- **Responses.** Declare 422 and 404 with the same `responses=` pattern as `http/llm.py`.
- **Wiring:**
  - `default_folder=settings.notes_dir.expanduser().absolute()`;
  - `folders=LocalFolderStore`;
  - the worker's `auto_material=notebook.auto_material`. Build the worker first with a closure over the service, or give the worker a setter. Either works, as long as there is no import of adapters outside `container.py`.

- [ ] **Step 1 [TEST]: write the failing tests**, through `create_app(container=…)` with real services on a temp folder and fake chat models.
  - `test_get_notebook_defaults`: `folder` is the temp `VT_NOTES_DIR`, `folder_source == "environment"`, `auto_material is False`, and the counts are 0.
  - `test_put_notebook_validates_folder`: `"relative"` answers 422 with the exact detail. An absolute temp path answers 200 with `folder_source == "saved"`.
  - `test_request_then_dismiss`:
    - `POST` answers 202 with `pending_requests == 1`;
    - after the scripted failures, `failed_requests` holds it, and `DELETE` empties it;
    - an unknown id answers 404.
  - `test_ws_conversation_writes_a_note`: a `/ws/session` conversation of two text turns, then disconnect. After the worker drains, the temp folder has one `sessions/*.md` with both turns, and its `notes` value is `done`.
  - `test_openapi_lists_notebook_routes`: the schema has the four operations, and the 422 and 404 response bodies.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `uv run pytest services/api/tests/integration -q`
  Expected: FAIL with 404 on `/v1/notebook`, and `TypeError` from building the session.

- [ ] **Step 3 [IMPL]: write the router and the wiring, then run `just types`.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-py && just test-ui && uv run lint-imports`
  Expected: PASS at ≥ 97 %, and the generated types are up to date.

- [ ] **Step 5 [TEST]: audit.** Then commit: `feat(api): notebook routes and wiring`.

---

### Task 10: Settings → Learning: the Learning folder block

**Files:**
- [IMPL] Create:
  - `apps/desktop/src/components/ui/switch.tsx`;
  - `apps/desktop/src/features/settings/use-notebook.ts`;
  - `apps/desktop/src/features/settings/learning-folder-block.tsx`.
- [IMPL] Modify `apps/desktop/src/features/settings/learning-section.tsx` to render the block after the level and explanations.
- [TEST] Create:
  - `apps/desktop/src/components/ui/switch.test.tsx`;
  - `apps/desktop/src/features/settings/learning-folder-block.test.tsx`.
- [TEST] Extend `apps/desktop/src/test/fake-api.ts` with `/v1/notebook` handlers.

**Interfaces:**
- Consumes: Task 9's routes and the generated `Schemas['NotebookView' | 'NotebookSettings']`.
- Produces:
  ```ts
  // components/ui/switch.tsx: a <button role="switch" aria-checked>, Pasaporte styles
  export function Switch(props: {
    checked: boolean
    onCheckedChange: (checked: boolean) => void
    disabled?: boolean
    id?: string
    'aria-labelledby'?: string
    'aria-describedby'?: string
  }): JSX.Element
  // features/settings/use-notebook.ts
  export const notebookQuery // api.queryOptions('get', '/v1/notebook')
  // features/settings/learning-folder-block.tsx
  export function LearningFolderBlock(): JSX.Element
  ```

**Copy** (verbatim):
- **Heading** (h3): `Learning folder`.
- **Folder field.**
  - Label: `Folder`.
  - Hint: `Where conversations, notes and study material are saved, on the machine that runs the api.`
  - Placeholder: the effective folder when the source is `environment`.
  - Buttons: `Save`, and `Use default`, which is shown only when the source is `saved`.
- **Switch.**
  - Label: `Automatic material`.
  - Description: `Also create exercises when a mistake keeps coming back, and a guide for each new goal. Off: only what you ask for.`
- **Notice:** `Conversations and notes are saved in this folder as plain text, not encrypted like your settings.`
- **Status** (`role="status"`), each part only when non-zero:
  - `{n} conversation(s) waiting for notes.` (singular `conversation … waiting` when n = 1);
  - `{n} request(s) waiting.`
- **`last_error`:** an alert titled `The note-taker could not finish`, with the message, then `Check the Notes and Material tasks under Language model.`
- **Failed requests:**
  - a list titled `Requests that failed`, each item showing `“{text}”`, its error, and a ghost button `Dismiss` with `aria-label="Dismiss “{text}”"`;
  - after a dismissal, the status announces `Dismissed.`
- **`state_rebuilt`:** a muted note: `The agent's records in .tutor/ were rebuilt: files already in the folder now count as yours.`
- **Errors.** A 422 on save shows its detail under the field with `aria-invalid`. Focus stays in the field.

- [ ] **Step 1 [TEST]: write the failing tests.**
  - `switch toggles and reports state`: it has `role="switch"`, `aria-checked` flips on click and on Space, and `disabled` blocks both.
  - `shows the effective folder and the plain-text notice`.
  - `saves a folder and shows it as saved`: type `/tmp/x`, press Save, and the PUT body is `{folder: "/tmp/x", auto_material: false}`. `Use default` then appears.
  - `use default sends folder null`.
  - `shows a 422 detail under the field`: the field has `aria-invalid="true"` and the detail text, and focus stays in the field.
  - `toggles automatic material`: the PUT body has `auto_material: true` and the current folder or `null`.
  - `lists failed requests and dismisses one`: it calls `DELETE /v1/notebook/requests/r1`, the item disappears, and `Dismissed.` is announced.
  - `status line counts pending notes and requests`, with the singular and plural forms.

- [ ] **Step 2 [TEST]: run and confirm they fail.**
  Run: `pnpm --filter @voice-tutor/desktop exec vitest run src/components/ui/switch.test.tsx src/features/settings/learning-folder-block.test.tsx`
  Expected: FAIL (modules not found).

- [ ] **Step 3 [IMPL]: write `Switch`, `notebookQuery` and `LearningFolderBlock`, and add the block to the Learning section.**

- [ ] **Step 4 [IMPL]: run.**
  Run: `just test-ui && pnpm --filter @voice-tutor/desktop build`
  Expected: PASS at ≥ 97 %, and the build succeeds.

- [ ] **Step 5 [TEST]: audit**, including 390 px and dark mode through the existing Testing Library setup. Then commit: `feat(ui): learning folder settings`.

---

### Task 11: Integration tests against containers

This task has no new implementation; the implementer fixes only what these tests expose.

**Files:**
- [TEST] Create `services/api/tests/containers/test_notebook_flow.py`, plus WireMock mappings beside it.

**Interfaces:**
- Consumes: the `wiremock` fixture from project 1. Notes are served on `/notes/v1` and Material on `/material/v1` (OpenAI-compatible), and also on `/notes-anthropic` (Anthropic) for one test.

- [ ] **Step 1 [TEST]: write the tests.**
  - `test_conversation_to_note_through_real_providers`:
    - register two providers and assign Notes and Material to them through the REST API;
    - hold a `/ws/session` conversation of three turns, then close it;
    - result: WireMock's journal shows the Notes request at `/notes/v1/chat/completions` with the Notes model, and the conversation's requests only at `/env/v1`;
    - the note is `done`, and `progress.md` exists.
  - `test_material_request_via_api_reaches_material_provider`: `POST /v1/notebook/requests` gives a plan request, then an exercises request, at `/material/v1`, and `exercises/<key>.md` exists.
  - `test_notes_over_anthropic_protocol`: the same as the first test, with Notes on the Anthropic-protocol stub.
  - `test_failing_notes_provider_keeps_note_pending_until_restart`:
    - the stub answers 500;
    - the note stays `pending` with `notes_error` and no key in it;
    - restart the app (new `create_app` on the same folder and database) with the stub fixed;
    - after `recover`, the note is `done`.

- [ ] **Step 2 [TEST]: run.**
  Run: `just test-containers`
  Expected: PASS. Any failure caused by implementation is fixed by the implementer and noted in the ledger.

- [ ] **Step 3 [IMPL]: commit** (the testing agent's files): `test(api): container tests for the learning folder`.

---

### Task 12: End-to-end flows, Docker and docs

**Files:**
- [TEST] Create `apps/desktop/e2e/learning-folder.spec.ts`, plus WireMock mappings.
- [IMPL] Modify:
  - `compose.yaml`: `TZ: ${TZ:-UTC}` in the api service environment.
  - `.env.example`: a `TZ=` line with a comment, and the `VT_NOTES_DIR` comment, which now describes the learning folder.
  - `docs/configuration.md`: `VT_NOTES_DIR` describes the learning folder and the Settings override; add a `TZ` row.
  - `docs/architecture.md`:
    - the "Markdown notes" storage paragraph describes the learning folder and its layout;
    - `note.ready` and "`session.end` triggers note generation" are replaced by "closing the conversation saves its note; the agent runs afterwards";
    - add ADR 14: "The learning folder is the single source of truth for learning content; the agent writes through validated JSON, plus Markdown for guide bodies".
  - `docs/roadmap.md`: Phase 1 "Session note (Markdown)", done 2026-12-…, linking the spec. The notes viewer stays open, for project 3.

- [ ] **Step 1 [TEST]: write the end-to-end flows** from the spec's list. All of them check files under the run's `VT_NOTES_DIR`.
  1. **Saved and enriched.** Send two text turns in Practice, go Home, and wait until a session note exists with both turns. Then its `notes` becomes `done` with a title.
  2. **Material on request.** One turn's text asks for exercises (the Notes stub returns `requests`). After leaving Practice, `exercises/*.md` exists. With the switch off, only the requested file appears.
  3. **Automatic material.**
     - Turn on Automatic material in Settings.
     - Seed two notes sharing a key (the testing agent writes them into the folder).
     - Hold a third conversation whose Notes answer repeats the key.
     - Result: an exercises file for the key appears.
  4. **Learner edits win.**
     - The test sets a goal to `done` in `progress.md`, fills a blank, and deletes an exercises file.
     - After the next conversation, the goal is still `done`, the blank has a verdict, and the deleted file is not back.
  5. **Settings.**
     - Change the folder to another temp directory in Settings, and the next note lands there.
     - The notice is visible.
     - With the Notes stub failing, Settings shows `1 conversation waiting for notes.` and the error alert.

- [ ] **Step 2 [TEST]: run.**
  Run: `just e2e`
  Expected: PASS, three runs in a row.

- [ ] **Step 3 [IMPL]: make the Docker and docs changes above.**

- [ ] **Step 4 [IMPL]: run the full gate.**
  Run: `just check && just test && just test-containers && just e2e`
  Expected: all pass at ≥ 97 % coverage.

- [ ] **Step 5 [IMPL]: commit.**
  - Tests: `test(ui): end-to-end flows for the learning folder`.
  - Docs and Docker: `docs: the learning folder in configuration, architecture and roadmap`.
