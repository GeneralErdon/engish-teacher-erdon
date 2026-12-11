# The api in Rust, milestone 3 (Learning): Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** the Rust `vt-api` keeps the learning folder the way the Python api does:
- the conversation's note is written when the conversation ends, and the tutor starts from the folder's memory;
- the note-taker worker runs the Notes pass, progress, exercise checks, material requests and automatic material, with Python's scheduling, retries and provider gate;
- every `/v1/notebook/*` and `/v1/library/*` route answers as Python's does.

**Architecture:** new modules, following the Python layers:
- **YAML, as `frontmatter._safe_load` reads it.** libyaml's events come from `unsafe-libyaml`, wrapped in a small crate, `packages/libyaml-events` (`vt-libyaml-events`). When libyaml refuses a front matter, a hand port of PyYAML 6.0.3's pure-Python reader, scanner and parser (`pyyaml/pure/`) reads it again. Both paths share one composer and one `SafeConstructor` (`pyyaml/`). The emitter is a port of PyYAML's.
- **Python semantics at the crate root:** `pydatetime.rs`, `pydantic_lax.rs`, and additions to `pystr.rs`.
- **Pure rules:** `domain/notebook/*`, `domain/library/*` and `teacher/notebook.rs`.
- **Ports and adapters:** the folder ports join `ports/notebook.rs`. The adapters are `adapters/{local_folder,folder_browser,home}.rs` and `adapters/sql/notebook_settings.rs`.
- **Services:** `services/{folder_cache,exercise_checks,notebook,notebook_worker,library}.rs`.
- **Routes:** `http/{notebook,library}.rs`.

The real `NotebookService` replaces milestone 2's `GateOnlyNotebook` in `container.rs`. Nothing in the learning folder depends on local mode: milestone 4's local wiring hands the same notebook to its container.

**Tech Stack:** milestones 1 and 2's stack. This milestone adds unsafe-libyaml 0.2.11, unicode-normalization 0.1.24, caseless 0.2.2 and speedate 0.17.0.

**Spec:** `docs/superpowers/specs/2026-12-10-rust-api-design.md` (milestone 3). Milestone 1's plan and its Execution record, milestone 2's plan, and milestone 2's ledger (`.superpowers/sdd/2026-12-11-rust-api-m2-conversation/progress.md`) hold the rulings this plan builds on.

## Global Constraints

- **Everything in milestones 1 and 2's Global Constraints holds:**
  - **Two roles.** A testing agent writes and audits every test and edits only test files (`tests/**`, goldens, e2e). The implementer writes only implementation code.
  - **The per-task loop:** tests, then `unimplemented!()` signatures, RED, GREEN, the audit, fixes, and finally a `test(...)` commit followed by a `feat(...)` commit.
  - **No inline `#[cfg(test)]`.**
  - **Python's behaviour.** Behaviour matches the Python api's. Where output must match exactly, a golden is recorded from Python (`uv run`, from `services/api`) with a committed recorder.
  - **Dependencies.** Exact pins under the two-week rule. C comes only from `ring` and `libsqlite3-sys`.
  - **Lints.** `unsafe_code = "forbid"`, and clippy pedantic with `-D warnings`.
  - **Commits.** Conventional Commits, each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - **Secrets** never appear in logs, `Debug`, errors, panics, notes or `state.json`.
  - **The process:** `rustfmt --edition 2024` on touched implementation files only, `.pre-commit-config.yaml` stashed around commits, and the Windows clippy type-check with the stand-in C tools before each `feat` commit.
  - **Registration:** each new module goes in `lib.rs` or its `mod.rs`, and each new route in `http/openapi.rs`'s `ROUTES`.
- **New dependencies**, all released on or before 2026-11-27 and pinned exactly:

  | Pin | Release | Why |
  |---|---|---|
  | `unsafe-libyaml = "=0.2.11"` | 2024-03-17 | libyaml's events: a Rust transpile of libyaml 0.2.5, which PyYAML 6.0.3 bundles. MIT. It is used only in `vt-libyaml-events` |
  | `unicode-normalization = "=0.1.24"` | 2024-09-17 | NFKD and canonical combining classes, on Unicode 16.0 like Python 3.14 (0.1.25 is on 17.0, and 0.1.26 on 18.0) |
  | `caseless = "=0.2.2"` | 2024-12-30 | `str.casefold()`: full case folding, Unicode 16.0 |
  | `speedate = "=0.17.0"` | 2025-08-04 | the date parser pydantic-core 2.50.1 bundles (its `Cargo.toml` at pydantic v2.14.1), for pydantic's date messages. This follows milestone 2's jiter ruling |

  - **Transitive crates:** strum and strum_macros 0.27.2 (2025-07-19) come in; the rest are already locked. Any crate the resolver picks that is newer than 2026-11-27 is held back with `cargo update -p <crate> --precise <version>`.
  - **Guards:** `cargo deny check bans`, `tests/c_dependencies.rs` and the Android lib build stay green after each addition.
  - **Notices:** unsafe-libyaml's licence text, with libyaml's own MIT notice that it carries, joins the installers' `THIRD-PARTY-NOTICES.txt`. `scripts/bundle_backend.py` writes that file today, and milestone 5 rewrites it for the Rust binary, so the item is on milestone 5's list ("After the milestone").
- **Unsafe code.** Only `packages/libyaml-events` calls unsafe-libyaml's `unsafe fn` API, which the spec allows "where a dependency's API requires it, with a comment".
  - Its `[lints]` copy the workspace's, with `unsafe_code = "deny"`.
  - Its one FFI module is `#![allow(unsafe_code)]`, with a `// SAFETY:` comment on each block.
  - `vt-api` keeps `forbid`, which no module could lift.
- **No panics on input.** The embedded build aborts on panic, so nothing relies on `catch_unwind`.
  - Code driven by file contents, model answers or requests has no `unwrap`, `expect`, unchecked indexing or slicing, and no overflowing arithmetic.
  - The goldens' hostile corpora stand in for fuzzing.
- **Python strings.** Lengths, slices, `find` and indices count code points, as Python's `str` does, never bytes. Python's `split()`, `strip()`, `splitlines()`, `casefold()` and `isspace` go through `pystr`. Never use Rust's `split_whitespace`, `trim`, `lines` or `to_lowercase` where Python's result differs.
- **Blocking work** runs on `tokio::task::spawn_blocking`, as Python's `anyio.to_thread` did: every disk access, and the search's folding. No folder I/O runs on an async worker.
- **Logs from spawned work.** Every future the worker, the store or the library spawns uses `.with_current_subscriber()`. Every blocking closure runs under the caller's dispatcher (`tracing::dispatcher::get_default`, then `with_default` inside). Tests capture their logs this way.
- **Logs.** Each Python log call keeps its level and its words. The tracing target is the module path, for example `vt_api::services::notebook_worker`.
- **YAML.** Every front matter is read and written through `pyyaml`, and through no other YAML code.
- **Python's constants, kept exactly:**
  - **The notebook service:** `RECOVERY_WAIT` 1 s, and 20 note names tried.
  - **The worker:**
    - attempts and caps: `RUN_ATTEMPTS = 3`, `MAX_REQUEST_ATTEMPTS = 5`, `AUTO_ITEMS_PER_CONVERSATION = 2`;
    - sizes: `TRANSCRIPT_BUDGET = 24_000`, `REQUEST_MAX_CHARS = 500`;
    - output budgets: `NOTES_MAX_TOKENS = 4096`, `MATERIAL_MAX_TOKENS = 8192`;
    - waits: `WRITES_GRACE` 5 s, `SETTINGS_RECHECK` 1 s;
    - messages: an error is at most 300 characters, and a key of at least 8 characters is redacted;
    - files: 5 examples per mistake, and 99 names tried for a guide.
  - **The library:** `GOALS_SHOWN = 5`, `MISTAKES_SHOWN = 5`, `RECENT_SHOWN = 8`, `PROPERTY_VALUES_MAX = 10_000`, `NAME_MAX = 120`, `PATH_MAX = 1024`, and search's `MIN_QUERY = 2`, limit 50, 2 snippets per note and width 120.
  - **The folder browser:** `LISTED_MAX = 500`.
- **No new hosts.** The note-taker reaches only the providers assigned to the Notes and Material tasks, through milestone 1's chat adapters.
- **Milestone 2 names.** Some names come from milestone 2 tasks not yet merged when this plan was written: the query-string reader of `/v1/speech/voices`, the WireMock harness of `containers_task_routing.rs`, the WebSocket handler, and `RunningApi::shutdown`'s steps. Use the names milestone 2 lands, and record any rename in the ledger.

## Review Focus

1. **Coarse modification times.** FAT and exFAT keep 2 s, network shares and sync tools round or restore times, and an editor may save a file at the same size.
   - Expected, as Python: a guarded write is refused whenever the size or the mtime moved.
   - An edit that keeps both is Python's own limit: it is not seen. This is kept, recorded as a ruling, and pinned by a test so it never gets worse.
   - The UI's `version` behaves the same.
   - *(Task 11 tests: `a_same_size_edit_with_a_later_mtime_is_seen`, `an_edit_keeping_size_and_mtime_is_not_seen_as_in_python`, both through `File::set_times`. Task 18 test: `a_version_truncated_to_two_seconds_still_conflicts_on_a_new_size`.)*
2. **A large vault, or the home folder, with linked folders.** The learning folder may be an Obsidian vault of thousands of notes, or the learner's home folder, holding links to folders inside it, links out, and link loops.
   - Expected: a link to a folder inside is listed once and not entered, as `os.walk` does without `followlinks`.
   - A `sub/loop -> ..` link ends; links out are skipped; an unreadable subfolder is skipped silently, and only the start folder's read error is reported.
   - A warm scan reads no file's content.
   - The browser lists at most 500 folders.
   - Tree, search and dashboard on 5,000 notes answer within 2 s once warm.
   - *(Task 11: `a_loop_link_inside_the_root_ends_the_walk`, `a_linked_folder_inside_is_listed_once_and_not_entered`, `an_unreadable_subfolder_is_skipped_silently`, `an_unreadable_start_folder_is_reported`, `a_home_of_2000_folders_lists_500_sorted`. Task 12: `a_warm_scan_of_5000_notes_reads_no_file`. Task 17: `tree_search_and_dashboard_of_5000_notes_answer_in_linear_time_warm`.)*
3. **Time zones and DST.** Sessions started near midnight in other offsets, a conversation across a DST change, notes written by hand without an offset, and a naive time inside a DST gap or overlap.
   - Expected, as Python:
     - a note is named and counted on its own `started` day, in its own offset;
     - a naive time takes the local offset `astimezone()` gives;
     - streaks and weeks use the api's `now` in its own offset.
   - *(Task 6: `a_note_started_23_30_minus_03_is_named_by_its_own_day`, `naive_times_in_a_dst_gap_and_overlap_read_as_python`, which uses a golden recorded under `TZ=Europe/Paris` and the `LocalZone` seam. Task 10: `streak_and_week_count_each_note_on_its_own_day`. Task 17: `the_panel_uses_now_in_its_own_offset`.)*
4. **Windows file semantics.** A note held open by an editor, a rename that changes only the letter case, reserved names (`CON.md`), names ending in a dot or a space, a read-only note, and `\\?\` paths from canonicalising.
   - Expected, as Python on Windows:
     - a refused replace is a 422 with the OS's reason;
     - a case-only rename is "already exists" (409);
     - no `\\?\` prefix reaches a message, a path or a listing.
   - *(Task 11 `#[cfg(windows)]` tests in CI's Windows leg: `a_note_held_open_fails_with_the_windows_reason`, `a_case_only_rename_already_exists`, `a_reserved_name_is_reported_not_written`, `no_verbatim_prefix_leaves_the_store`. Task 18: `a_case_only_rename_is_409_on_windows`.)*
5. **Line breaks that Python's `splitlines` and YAML 1.1 see.** These are `\x0b`, `\x0c`, `\x1c`–`\x1e`, `\x85`, ` ` and ` `, in notes, front matter values, exercise files, titles and model text.
   - Expected: Python's results byte for byte:
     - fences found as `_parts` finds them, and `set_keys` cut where Python cuts;
     - YAML line counts as PyYAML's reader counts (`\x85`, ` ` and ` ` are breaks);
     - the emitter's escapes, exercise items found on the same lines, and titles from the same first line.
   - *(Task 3: `line_breaks_count_as_pyyaml_counts_them`. Task 5: `fences_and_cuts_around_every_python_line_break`. Task 9: `exercise_lines_ending_in_nel_or_ls`. Task 10: `a_title_after_a_form_feed`.)*

---

### Task 1: The notebook and library bodies validate as pydantic does

**Files:**
- Modify: `packages/contracts/src/{notebook.rs,library.rs}`
- Test: `packages/contracts/tests/learning_validation.rs`, `packages/contracts/tests/golden/{record_learning.py,learning.json}`

**Interfaces:**
- Consumes: `validate::{FromJson, Fields, Issue, Loc, string, nullable, boolean, min_length, max_length, pydantic_strip, python_strip}` (milestone 1).
- Produces: `impl FromJson` for six bodies, with pydantic's `loc`, `type` and `msg`, and lengths counted in code points.

  | Body | Rules |
  |---|---|
  | `NotebookSettings` | `folder` goes through `_blank_is_none` first: Python's `str.strip()` (`python_strip`), and blank becomes `None`. It then holds at most 1024 characters. `auto_material` defaults to `false` |
  | `MaterialRequest` | `text` is stripped (`pydantic_strip`), then 1–500 characters |
  | `FileWrite` | `path` is 1–1024 characters, `text` at most 1,000,000, and `version` is required but nullable |
  | `NewFolder`, `CheckRequest` | `path` is 1–1024 characters |
  | `MoveRequest` | `source` and `target` are 1–1024 characters each |

  Every body refuses extra fields.

- [ ] **Step 1: The testing agent writes the tests.** It translates the validation cases of `packages/contracts/tests/test_notebook.py` and `test_library.py`. A golden recorded with pydantic by `record_learning.py` covers:
  - blank and whitespace folders, and folders of 1024 and 1025 `ñ`;
  - a folder that is not a string, and `null` or a missing `version`;
  - misspelt or extra fields, and bodies that are not objects.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-contracts --test learning_validation`. Expected: FAIL (`not implemented`).
- [ ] **Step 3: Implement** the six impls, in pydantic's field and issue order (Python mode, as milestone 1's `Fields`).
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(contracts): …`, `feat(contracts): the notebook and library bodies validated as pydantic does`).

### Task 2: YAML values, and reading YAML as libyaml reads it

**Files:**
- Create:
  - `packages/libyaml-events/{Cargo.toml,src/lib.rs,src/ffi.rs}` (crate `vt-libyaml-events`);
  - `services/api/src/pyyaml/{mod.rs,value.rs,event.rs,resolve.rs,compose.rs,construct.rs,libyaml.rs}`;
  - `services/api/src/pydatetime.rs`.
- Modify: the root `Cargo.toml` (the member), `services/api/Cargo.toml` (`vt-libyaml-events`), `services/api/src/lib.rs`
- Test: `services/api/tests/pyyaml_libyaml.rs`, `services/api/tests/golden/{record_pyyaml.py,pyyaml_libyaml.json}`

**Interfaces:**
- Consumes: `vt_contracts::python::{PyValue, float_repr, string_repr}`.
- Produces:
  - **`vt_libyaml_events::events(source: &str) -> Result<Vec<RawEvent>, RawError>`:** libyaml 0.2.5's event stream, with the source passed as UTF-8 bytes, as `CParser` passes a `str`.
    - `RawEvent` mirrors `yaml_event_t`: its kind, anchor, tag, value, `plain_implicit`, `quoted_implicit`, style, the document and collection flags, and start and end marks (`RawMark { index, line, column }`, 0-based).
    - `RawError { problem, problem_mark, context, context_mark }`.
    - The parser and every event are freed on every path.
  - **`pydatetime::PyDateTime { naive: NaiveDateTime, offset: Option<FixedOffset> }`**, Python's naive or aware `datetime`. It has `isoformat(&self, sep: char) -> String` (microseconds only when non-zero) and `py_str()`, which is `isoformat(' ')`.
  - **`pyyaml::event`:** PyYAML's `events.py`.
    - `Mark { index: u64, line: u64, column: u64 }`;
    - `Event { kind: EventKind, start: Mark, end: Mark }`;
    - `EventKind`: `StreamStart`, `StreamEnd`, `DocumentStart { explicit, version: Option<(u32, u32)> }`, `DocumentEnd`, `Alias { anchor }`, `Scalar { anchor, tag, implicit: (bool, bool), value, style }`, `SequenceStart { anchor, tag, implicit, flow }`, `SequenceEnd`, `MappingStart { … }` and `MappingEnd`.

    `pyyaml::libyaml::events(source) -> Result<Vec<Event>, YamlError>` maps the raw events.
  - **`pyyaml::YamlError { problem: Option<String>, problem_mark: Option<Mark>, context: Option<String>, context_mark: Option<Mark>, kind: ErrorKind }`**, with `line() -> Option<u64>`: the problem mark, else the context mark.
    - `ErrorKind::Yaml` is a `YAMLError`: a libyaml refusal, or any composer or constructor error. It sends `safe_load` to the pure path (Task 4).
    - `ErrorKind::Escape` is an exception Python let escape `_load`, which is a ruling:
      - Python's `ValueError`s, such as "day 30 must be in range 1..28 for month 2 in year 2026", "month must be in 1..12, not 13", "could not convert string to float: 'x'", "invalid literal for int() with base 16: ''" and the 4300-digit text;
      - `!!bool maybe` (`KeyError`: `'maybe'`), `!!int ''` (`IndexError`: "string index out of range") and `!!timestamp x` (`AttributeError`: "'NoneType' object has no attribute 'groupdict'").

      Each is reported at the node's line with Python's `str()` of the exception. It skips the fallback, as in Python, where it was a 500.
  - **`pyyaml::Value`:** the Python objects `SafeConstructor` builds.
    - **Scalars:** `Null`, `Bool(bool)`, `Int(String)` (decimal digits and an optional `-`, of any size), `Float(f64)`, `Str(String)`, `Binary(Vec<u8>)`, `Date(NaiveDate)`, `DateTime(PyDateTime)`.
    - **Collections:** `Seq(Arc<Vec<Value>>)`, `Map(Arc<Vec<(Value, Value)>>)` (in insertion order; a repeated key keeps its first place and takes the last value), `Set(Arc<Vec<Value>>)`, and `Pairs(Arc<Vec<(Value, Value)>>)` (`!!omap` and `!!pairs`).
    - **`Recursive`:** an alias of a node still being built. In Python that is an object holding itself.
  - **`Value`'s methods:**
    - `py_str(&self) -> String`: Python's `str()`. A set prints in file order (ruling).
    - `py_eq(&self, &Value) -> bool`: Python's `==`, so `1 == 1.0 == True` and NaN differs from itself. It short-circuits on `Arc::ptr_eq`, Python's identity rule, so a NaN inside one shared list equals itself.
    - `From<&PyValue>`, for JSON answers and `state.json`.
  - **`pyyaml::resolve::resolve_scalar(value: &str, implicit: (bool, bool)) -> &'static str`:** PyYAML's YAML 1.1 `Resolver`.
    - It dispatches on the first character, with `''` for null, to the null, bool, int, float, timestamp, merge, value or str tags.
    - Its regexes are copied from `resolver.py`, with `\s` spelled as milestone 2 spells it.
    - It also serves the dumper (Task 5).
  - **`pyyaml::compose::compose(events: &mut dyn Iterator<Item = Result<Event, YamlError>>) -> Result<Option<Document>, YamlError>`:** PyYAML's composer.
    - It returns one document (`get_single_node`), as an arena of nodes with alias references.
    - Its messages are pure PyYAML's:
      - "found undefined alias 'x'" (problem, at the alias);
      - "found duplicate anchor 'x'; first occurrence" (context) with "second occurrence" (problem);
      - "expected a single document in the stream" (context) with "but found another document" (problem).
    - **`MAX_DEPTH = 1000`.** A deeper nesting is "the YAML is nested too deeply", an `ErrorKind::Yaml` with no further fallback. Python loaded 10,000 levels, because its constructor is iterative; the limit refuses what Python read (ruling).
  - **`pyyaml::construct::construct(&Document) -> Result<Value, YamlError>`:** PyYAML 6.0.3's `SafeConstructor`.
    - **Types:**
      - `int` takes `0b`, `0x`, a leading `0` for octal, `_` and base 60;
      - `float` takes `.inf`, `.nan`, `_` and base 60;
      - `timestamp` gives a date or a datetime, with the fraction cut to 6 digits and `Z` or an offset;
      - also `binary`, `set`, `omap` and `pairs`;
      - `<<` merges as `flatten_mapping` does, and `=` is the value key.
    - **Messages** are verbatim. For example: "could not determine a constructor for the tag '…'", "found unhashable key", and the merge's "expected a mapping or list of mappings for merging, but found …".
    - **Aliases** share their value through `Arc`, so an alias bomb costs no memory.
  - **`pyyaml::libyaml::load(source) -> Result<Value, YamlError>`:** `CSafeLoader`, which is these events, the composer and the constructor.

- [ ] **Step 1: The testing agent writes the tests.** `record_pyyaml.py` runs `yaml.load(text, Loader=yaml.CSafeLoader)` alone. For each case it records the value as tagged JSON with its Python `repr`, or the exception's class, whether it is a `YAMLError`, and its `str()`. The corpus:
  - every implicit form, including the ones learners type: `18:30`, `no`, `0755`, `1.10`, `~`, `2026-12-01`, `2026-12-01T15:30:12-03:00`, `2026-12-01 10:00:00.1234567Z`, `1e5`, `.NaN`, `+12_345`, `0b101`, `-0x1F`, `190:20:30.15`;
  - quoted, block and flow styles; anchors, aliases, merges and complex keys; duplicate keys;
  - CRLF, CR-only line ends, tabs, and a BOM at the start and inside;
  - `!!python/…`, `!!binary`, `!!set`, `!!omap`;
  - the escapes `2026-02-30`, `2026-13-01`, `!!bool maybe`, `!!int ''`, `!!timestamp x`, `!!float x`, `!!int 0x` and a 5000-digit integer;
  - control characters.

  The Rust test asserts equal values, a `Yaml` refusal exactly where `CSafeLoader` raised a `YAMLError`, and equal escape texts. It adds three bounded-time tests, each within a second:
  - a nine-level alias bomb loads;
  - 10,000 levels of nesting give the depth error;
  - `&a [*a]` holds `Recursive`.

  Control characters are refused with no problem and no line.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test pyyaml_libyaml`. Expected: FAIL.
- [ ] **Step 3: Implement.** The composer is iterative, or checks the depth before each descent.
- [ ] **Step 4: GREEN.** Same command, then `cargo test --workspace` and the Android lib build. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): YAML values, read as libyaml and PyYAML's safe constructor read them`).

### Task 3: PyYAML's pure-Python reader and scanner

**Files:**
- Create: `services/api/src/pyyaml/pure/{mod.rs,reader.rs,token.rs,scanner.rs}`
- Test: `services/api/tests/pyyaml_scanner.rs`, `services/api/tests/golden/{record_pyyaml_scanner.py,pyyaml_scanner.json}`

**Interfaces:**
- Consumes: `Mark`, `YamlError` (Task 2); `vt_contracts::python::string_repr`.
- Produces:
  - **`reader::Reader::new(text: &str) -> Result<Reader, YamlError>`:** PyYAML 6.0.3's `Reader` for a `str`.
    - `check_printable` refuses characters outside `NON_PRINTABLE`'s allowed set with a `ReaderError`, which has no problem and no mark, as `_load` reads it.
    - It has `peek(n)`, `prefix(n)`, `forward(n)` and `get_mark()`.
    - Lines count as PyYAML counts them: `\n`, `\x85`, ` `, ` `, and `\r` not followed by `\n`. Columns and indices count code points.
  - **`token::Token { kind: TokenKind, start: Mark, end: Mark }`,** with the kinds of `tokens.py`: directive, document start and end, stream start and end, block sequence and mapping starts, block end, flow sequence and mapping starts and ends, key, value, block entry, flow entry, alias, anchor, tag `(handle, suffix)`, and scalar `{ value, plain, style }`.
  - **`scanner::Scanner::new(Reader)`,** with `check_token`, `peek_token` and `get_token`. It is a line-for-line port of `scanner.py`:
    - simple keys, with the 1024-character limit; indentation, flow levels and tabs;
    - a BOM is skipped at index 0 only;
    - plain scalars, both quoted styles with their folding, and block scalars with chomping and indentation indicators;
    - double-quoted escapes as 6.0.3 has them, including `\/`, `\N`, `\_`, `\L` and `\P`;
    - `%YAML` and `%TAG` directives, and URIs whose `%`-escapes decode as UTF-8;
    - every `ScannerError`, with its problem, context and both marks verbatim, and found characters printed with Python's `%r`.

- [ ] **Step 1: The testing agent writes the tests.** `record_pyyaml_scanner.py` records `yaml.scan(text, Loader=yaml.SafeLoader)`, the pure scanner, as tokens (kind, value, marks) or as the error. The corpus is Task 2's, plus:
  - the scanner's edge cases: a key of 1024 and 1025 characters, tabs in indentation, block scalar headers, every escape, bad escapes, URIs with bad UTF-8, `%TAG` handles;
  - a BOM at the start and inside;
  - NEL, LS and PS inside plain, quoted and block scalars, and CR-only line ends (`line_breaks_count_as_pyyaml_counts_them`).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test pyyaml_scanner`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): PyYAML's pure reader and scanner`).

### Task 4: PyYAML's pure-Python parser, and `safe_load` as `_safe_load` reads

**Files:**
- Create: `services/api/src/pyyaml/pure/parser.rs`, `services/api/src/pyyaml/load.rs`
- Modify: `services/api/tests/golden/record_pyyaml.py`, which gains the `_safe_load` recording
- Test: `services/api/tests/pyyaml_load.rs`, `services/api/tests/golden/pyyaml_load.json`

**Interfaces:**
- Consumes: Tasks 2–3.
- Produces:
  - **`parser::Parser::new(Scanner)`,** an iterator of `Result<Event, YamlError>`. It ports `parser.py`'s state machine:
    - its implicit flags and tag-handle resolution;
    - its `%YAML` check: a major version other than 1 is "found incompatible YAML document (version 1.* is required)", and other minor versions are read;
    - every `ParserError` verbatim, for example "expected ',' or ']', but got '}'".
  - **`pyyaml::pure::load(source) -> Result<Value, YamlError>`:** the reader, the scanner, the parser, then Task 2's composer and constructor.
  - **`pyyaml::load::safe_load(source: &str) -> Result<Value, YamlError>`:** `frontmatter._safe_load`.
    - `libyaml::load` runs first.
    - On an `ErrorKind::Yaml` error, `pure::load` reads the text again, and its value or its error is the answer.
    - An `ErrorKind::Escape` is the answer at once.

- [ ] **Step 1: The testing agent writes the tests.** `record_pyyaml.py` records the real `frontmatter._safe_load` over Tasks 2 and 3's corpora, plus:
  - a BOM inside a value; `%YAML 1.3`, `%YAML 2.0` and `%TAG` directives;
  - every `ParserError` PyYAML can raise;
  - documents that libyaml refuses and PyYAML reads, and the other way round.

  It records the value, or the problem, the context and both marks. The Rust test compares values, texts and marks exactly.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test pyyaml_load`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test pyyaml_load --test pyyaml_scanner --test pyyaml_libyaml`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): YAML read as the api's Python read it: libyaml, then PyYAML`).

### Task 5: Writing YAML as PyYAML's `safe_dump` does, and front matter

**Files:**
- Create: `services/api/src/pyyaml/emit.rs`, `services/api/src/domain/notebook/frontmatter.rs`
- Modify: `services/api/src/pystr.rs`, `services/api/src/domain/notebook/mod.rs`
- Test: `services/api/tests/{pyyaml_dump.rs,frontmatter.rs}`, which translate `test_notebook_frontmatter.py`; and `services/api/tests/golden/{record_frontmatter.py,frontmatter.json}`

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces:
  - **`pystr::splitlines(text: &str, keepends: bool) -> Vec<&str>`:** Python's line ends, which are `\n`, `\r\n`, `\r`, `\x0b`, `\x0c`, `\x1c`–`\x1e`, `\x85`, ` ` and ` `.
  - **`pyyaml::emit::safe_dump(value: &Value, width: usize) -> Result<String, EmitError>`,** with `DEFAULT_WIDTH = 80`.
    - **What it ports:** PyYAML 6.0.3's `SafeRepresenter`, its `Serializer` with `ignore_aliases`, and its `Emitter`, with `frontmatter._dump`'s settings: `allow_unicode`, no key sorting, block style, indent 2, `\n`, and no document markers.
    - **Values:**
      - null, bools and ints as written;
      - floats as `represent_float` writes them: `.inf`, `.nan`, or `repr` in lower case with `.0` put before an `e`;
      - dates by `isoformat()`, and datetimes by `isoformat(' ')`;
      - `[]` and `{}` for empty collections.
    - **Strings** follow `analyze_scalar` and `choose_scalar_style`:
      - plain only when `resolve_scalar` reads it back as a string; otherwise single-quoted, else double-quoted with PyYAML's escapes;
      - folded at `width`;
      - a simple key only under 128 characters and on one line, else a `? ` key.
    - **What it refuses**, each a ruling:
      - `Binary`, `Set`, `Pairs` and `Recursive` give `EmitError::Unrepresentable`. Python wrote binary and sets back, crashed on omap and pairs, and recursed on a value that holds itself.
      - A tree of more than `MAX_EMIT_NODES = 100_000` nodes, aliases expanded, gives `EmitError::TooLarge`. Python hung.
  - **`domain::notebook::frontmatter`:**
    - `FENCE = "---"`.
    - `pub type Meta = Vec<(String, Value)>`, ordered with unique keys. Keys are `Value::py_str` of the YAML key, and a later key that prints the same replaces the earlier one in its place.
    - `pub struct FrontMatterError { pub message: String, pub line: Option<u64> }`. Its `Display` is `Line {line}: {message}`, or the message alone. Its fields come from the YAML error:
      - `line` is `YamlError::line()` + 2;
      - the message is `problem`, or "the YAML could not be read" when there is none;
      - a document that is not a mapping gives "The front matter must be a list of `key: value` lines." at line 2.
    - `split_front_matter(text: &str) -> Result<(Meta, &str), FrontMatterError>`. The body is borrowed, byte for byte.
    - `join_front_matter(meta: &[(String, Value)], body: &str) -> Result<String, FrontMatterError>`. An `EmitError` becomes "The front matter cannot be written: …", which only learner values can cause.
    - `set_keys(text: &str, updates: &[(String, Value)]) -> Result<String, FrontMatterError>` follows `set_keys` and `_blocks` exactly:
      - it cuts at `_is_key_line`, through `pystr::splitlines`;
      - comments and blank lines trail a block;
      - every block must load as one key;
      - otherwise the whole front matter is rewritten;
      - a newline is added before new keys when the kept text does not end in one.

- [ ] **Step 1: The testing agent writes the tests.** It translates `test_notebook_frontmatter.py`.
  - **The properties.** The hypothesis tests become a golden corpus: `record_frontmatter.py` generates about 600 cases per property with a seeded generator that mirrors `_TEXT` (without U+0085), `_VALUES` and `_LEARNER_VALUES`. It records `join_front_matter`, `split_front_matter` and `set_keys`, for notes the code wrote and notes a learner wrote.
  - **The dumps.** The golden also records `safe_dump` at widths 80 and 1000 of every representable type and of awkward strings:
    - long text, several lines, leading or trailing spaces;
    - `#`, `: `, `- `, both quotes, and every escape class;
    - characters outside the BMP, U+FEFF and U+2028;
    - keys of 127, 128 and 129 characters.
  - **Python's line breaks** inside lines and values (`fences_and_cuts_around_every_python_line_break`).
  - **The comparisons** are byte for byte.
  - **Bounded time:** `set_keys` on a note whose uncuttable front matter holds an alias bomb gives `TooLarge` within a second.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test pyyaml_dump --test frontmatter`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): YAML written as PyYAML writes it, and the notes' front matter`).

### Task 6: Paths, the session note, mistake keys and guides

**Files:**
- Create: `services/api/src/domain/notebook/{paths.rs,mistakes.rs,guides.rs}`
- Modify: `services/api/src/domain/notebook/session.rs`, `services/api/src/pystr.rs`, `services/api/src/pydatetime.rs`, `services/api/Cargo.toml` (`unicode-normalization`, `caseless`)
- Test: `services/api/tests/notebook_notes.rs` and `services/api/tests/golden/{record_notebook_notes.py,notebook_notes.json}`. These translate:
  - `test_notebook_paths.py`;
  - the rendering and reading cases of `test_notebook_session.py` (milestone 2 translated `SessionRecord`);
  - `test_notebook_mistakes.py` and `test_notebook_guides.py`.

**Interfaces:**
- Consumes: Task 5; `SessionRecord` and `Turn` (milestone 2).
- Produces:
  - **`pystr`:**
    - `casefold(&str) -> String`, which is `caseless::default_case_fold_str`;
    - `without_marks_nfkd(&str) -> String`: NFKD, without the characters whose canonical combining class is not 0 (`unicodedata.combining`).
  - **`pydatetime`:**
    - **`LocalZone`** is `Arc<dyn Fn(NaiveDateTime) -> Option<DateTime<FixedOffset>> + Send + Sync>`: a naive local time made aware as Python's `astimezone()` does it, through `_mktime` with `fold=0`.
      - **An overlap** takes the earlier instant: on 2026-10-25 in Paris, 02:30 is `+02:00`.
      - **A gap** takes the later instant: the time is read with the offset in force before the gap and shown in the offset after it, so 2026-03-29 02:30 in Paris is `03:30+02:00`. It is never `None`.
      - **A date out of range**, such as year 1 east of UTC, is `None`.

      `system_zone()` builds this rule on `chrono::Local`'s single, ambiguous and missing answers. Tests pass a two-offset Paris zone of their own, checked against a golden recorded under `TZ=Europe/Paris`.
    - `from_isoformat(text: &str) -> Option<PyDateTime>`: the grammar of CPython 3.14's `_pydatetime.datetime.fromisoformat`.
    - `local_aware(&PyDateTime, &LocalZone) -> Option<DateTime<FixedOffset>>`: an aware time as it is, and a naive one through the zone.
  - **`paths::RelPath`** models Python's `PurePosixPath`:
    - **What it keeps:** a root (`/`, or `//` exactly, while three or more slashes become `/`) and `..`. It drops empty and `.` segments. The empty path is `.`.
    - **Derives:** `Hash` and `Eq`; `Ord` compares part by part with the root first, so `a/b < a b < a-b`, as Python sorts paths.
    - **Methods:**
      - `new(&str)`, `root()`, `is_absolute()`;
      - `join`, `parent`, `name`, `stem`, `suffix`, `with_name`, `parts`;
      - `is_within(&RelPath)`, so that `a.is_within(&b)` is Python's `b in a.parents`;
      - `relative_to`, `as_str`, and `Display` as Python's `str()`.
  - **`paths`' constants:** `SESSIONS_DIR`, `EXERCISES_DIR`, `GUIDES_DIR`, `PROGRESS_FILE`, `STATE_FILE = ".tutor/state.json"` and `SLUG_MAX = 60`.
  - **`paths`' functions:**
    - `slugify(text, fallback) -> String`;
    - `session_path(started: DateTime<FixedOffset>, taken: &HashSet<String>) -> RelPath`, giving `YYYY-MM-DD-HHMM` in the start's own offset, then `-2` and on;
    - `exercises_path(key)`;
    - `guide_path(category, slug)`.
  - **`session`:**
    - `AGENT_KEYS`;
    - `pub enum NoteStatus { Pending, Done }`;
    - `NoteMistake { key, label, examples }`;
    - `SessionMeta { path: RelPath, started: DateTime<FixedOffset>, notes: NoteStatus, attempts: i64, title, summary: Option<String>, mistakes: Vec<NoteMistake>, requests: Vec<String>, ended: Option<DateTime<FixedOffset>> }`.

    Its functions:
    - `render_session_note(&SessionRecord, ended: DateTime<FixedOffset>) -> String`;
    - `read_session_meta(path: &RelPath, text: &str, zone: &LocalZone) -> Option<SessionMeta>`. A `notes_attempts` past `i64` reads as 0 (ruling).
    - `transcript_for_model(text, budget: usize) -> String`.
  - **`mistakes`:**
    - `RECURRING_SESSIONS = 3`;
    - `KeyCount { key, label, sessions: i64, examples: Vec<String> }`;
    - `key_counts(&[SessionMeta]) -> Vec<KeyCount>`, a stable sort by `started`;
    - `recurring(&[KeyCount])`;
    - `normalise_key(raw, known) -> String`.
  - **`guides`:** `GUIDE_MAX_CHARS = 20_000`, and `render_guide(title, category, body, request: Option<&str>, created: NaiveDate) -> String`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the four files and records a golden over a corpus:
  - slugs of accented, ligatured, CJK, emoji and empty titles;
  - rendered notes, with voice and text turns, corrections, interruptions, `$`, and model text that holds `---` or YAML;
  - metas read from hand-edited notes, including dates without offsets, `0001-01-01`, `notes_attempts: true`, and keys like `Past Simple`;
  - `fromisoformat` accepting or refusing about 80 strings;
  - `RelPath` against `PurePosixPath` for `//a`, `///a`, `a/../b`, `./a/` and the empty path.

  It adds Review Focus 3's two tests.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_notes`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test notebook_notes --test session_record`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the session note, the folder's paths and mistake keys`).

### Task 7: pydantic's lax validation, `state.json` and the JSON answers

**Files:**
- Create: `services/api/src/pydantic_lax.rs`, `services/api/src/domain/notebook/{state.rs,answers.rs}`
- Modify: `services/api/src/adapters/python_json.rs` (its error message), `services/api/Cargo.toml` (`speedate`)
- Test: `services/api/tests/notebook_state.rs`, translating `test_notebook_state.py` and `test_notebook_answers.py`; and `services/api/tests/golden/{record_lax.py,lax.json}`

**Interfaces:**
- Consumes: Tasks 2 and 6; `vt_contracts::validate::{Issue, Loc}`; `vt_contracts::library::Verdict`.
- Produces:
  - **`python_json::Failure::At { at: usize, msg: &'static str }`.** `msg` is CPython 3.14's `JSONDecodeError.msg`: "Expecting value", "Expecting ',' delimiter", "Illegal trailing comma before end of object", and so on. Callers that matched `At(_)` are updated; they are implementation files.
  - **`pydantic_lax`:** pydantic 2.14's lax Python-mode validation over `&pyyaml::Value`, giving pydantic's `type`, `msg` and error order. Its readers are:
    - `string`, and `constrained_string(min, max, strip)`;
    - `boolean`, `integer`, `date`, `datetime`;
    - `list_of(min, max, item)`, `literal`, `nullable`;
    - `model(fields, extra: Extra { Forbid, Ignore, Allow })`.

    Dates and datetimes parse with speedate, with pydantic's `date_parsing`, `date_from_datetime_inexact` and `datetime_parsing` messages.
  - **`state`:**
    - **Types:**
      - `STATE_VERSION = 1`;
      - `MaterialKind { Exercises, Guide }` and `RequestSource { Conversation, Api }`;
      - `CreatedFile { path, kind, key, created: NaiveDate }`;
      - `ExerciseItemRecord { id, path, set: i64, number: i64, prompt, answers: Vec<String>, verdict: Option<Verdict> }`;
      - `QueuedRequest { id, text, source, attempts: i64, error: Option<String> }` and `FailedRequest { id, text, error }`;
      - `NotebookState { created, deleted, items, requests, failed, agent_focus: Option<String>, agent_advice: Option<Vec<String>> }`, which is `Default`.
    - **Functions:**
      - `parse_state(text) -> Result<NotebookState, StateError>`: `python_json`, then the lax model with extra fields forbidden. A `Failure::Other`, meaning nesting past 1000 levels or a 4300-digit integer, is a `StateError`, so the state is rebuilt. Python answered a 500 there (ruling).
      - `dump_state(&NotebookState) -> String`: `json.dumps(indent=2, ensure_ascii=False) + "\n"`, `version` first and the fields in declaration order;
      - `reconcile(&NotebookState, existing: &HashSet<String>) -> Option<NotebookState>`, where `None` means unchanged;
      - `was_deleted(&NotebookState, MaterialKind, key)`.
  - **`answers`:**
    - `AnswerParseError(String)`;
    - `parse_json_answer<T>(raw: &str, model: impl Fn(&Value) -> Result<T, Vec<Issue>>) -> Result<T, AnswerParseError>`.

    It finds the code fence with Python's `_FENCE`, spelled `` (?s)```[a-zA-Z]*[\s\x1C-\x1F]*\n?(.*?)``` ``, then reads from the first `{` to the last `}`. Its messages are verbatim, and `_one_line` cuts at 280 characters.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files. `record_lax.py` runs pydantic 2.14.1 and records the value, or the first error's `loc` and `msg` and the error count, over two corpora:
  - `state.json` files: strings for ints, floats, `true` for an int, a date with a time, extra keys, wrong versions, and deep or huge JSON;
  - model answers: fenced, prose around, broken JSON (one case per `json.loads` message), `null` lists, `"true"` as a bool.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_state`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test notebook_state --test teacher --test chat_adapters`, where the last two still use `python_json`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): state.json and the models' JSON answers validated as pydantic does`).

### Task 8: `progress.md` and the tutor's memory

**Files:**
- Create: `services/api/src/domain/notebook/{progress.rs,memory.rs}`
- Test: `services/api/tests/notebook_progress.rs`, translating `test_notebook_progress.py` and `test_notebook_memory.py`; and a `progress` corpus added to `golden/lax.json` by `record_lax.py`

**Interfaces:**
- Consumes: Tasks 5–7.
- Produces:
  - **`progress`:**
    - **Types:**
      - `PROGRESS_BODY` and `GOAL_TITLE_MAX = 200`;
      - `GoalStatus { Active, Done, Dropped }`;
      - `Goal { id: Option<String>, title, status, since: Option<NaiveDate>, extra: Meta }`. A plain string is a goal with that title.
      - `ProgressData { goals, focus: Option<String>, advice: Vec<String>, updated: Option<PyDateTime>, extra: Meta }`. A `null` list is empty.
      - `BrokenProgressError { message, line }`, whose `Display` is like `FrontMatterError`'s;
      - `GoalClose { id, status }`;
      - `ProgressOps { add_goals, close_goals, focus: Option<String>, advice: Option<Vec<String>> }`, with `ProgressOps::from_value(&Value) -> Result<Self, Vec<Issue>>`: at most 2 goals to add, at most 5 pieces of advice, and closes only to `done` or `dropped`. `NotesAnswer` (Task 9) uses it for its `progress` field.
      - `AgentWrote { focus: Option<String>, advice: Option<Vec<String>> }`.
    - **Functions:**
      - `read_progress(Option<&str>) -> Result<ProgressData, BrokenProgressError>`. The message is the first error's `{loc}: {msg}`, and a front matter that never closes is "The front matter has no closing `---` line." at line 1.
      - `apply_progress(text: Option<&str>, &ProgressOps, &AgentWrote, today: NaiveDate, now: DateTime<FixedOffset>) -> Result<(String, AgentWrote), BrokenProgressError>`.
        - A `FrontMatterError` from reading becomes `BrokenProgressError { message, line }` with its message and line, as Python's `read_progress` does.
        - A `FrontMatterError` from the final `set_keys` is mapped the same way. Python could not fail there; in Rust only a learner's `Binary` or `Set` value in an uncuttable layout, or an alias bomb, can cause it.
        - The worker then leaves `progress.md` alone with its usual "could not be read" status.
      - `goal_yaml(&Goal) -> Value`, which is `model_dump()`: `id`, `title`, `status`, `since`, then the extras. Comparisons use `py_eq`.
  - **`memory`:** `MEMORY_MAX_CHARS = 1500`, and `memory_block(Option<&ProgressData>, &[KeyCount], last_summary: Option<&str>) -> String`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files. The progress corpus covers:
  - dates and datetimes as YAML values and as strings;
  - goals as strings, ints or lists, and `goals:` with nothing after it (Obsidian's empty properties);
  - extras of every YAML type;
  - learner edits to focus and advice.

  A bounded-time test (`apply_progress_on_an_alias_bomb_answers_in_bounded_time`) puts an alias bomb inside a goal's extras.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_progress`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): progress.md and the tutor's memory`).

### Task 9: Exercises, and the note-taker's prompts and answers

**Files:**
- Create: `services/api/src/domain/notebook/exercises.rs`, `services/api/src/teacher/notebook.rs`
- Modify: `services/api/src/teacher/{prompts.rs,mod.rs}`
- Test: `services/api/tests/notebook_exercises.rs`, translating `test_notebook_exercises.py`; `services/api/tests/teacher_notebook.rs`, translating `test_teacher_notebook.py`; and `services/api/tests/golden/{record_teacher_notebook.py,teacher_notebook.json}`

**Interfaces:**
- Consumes: Tasks 5–8; `ChatMessage`, `Role` (milestone 1); `prompts::substitute` and `conversation::explanation_language` (milestone 2).
- Produces:
  - **`exercises`:**
    - **Constants:** `BLANK = "____"`, `VERDICT_RIGHT = "✓"`, `VERDICT_WRONG = "✗"`.
    - **Types:**
      - `ExerciseItem { prompt, answers, hint }` and `ExerciseSet { title, items }`, with `ExerciseSet::from_value(&Value) -> Result<Self, Vec<Issue>>`. A prompt is made one line, each `_{3,}` becomes `BLANK`, and anything but exactly one blank is "Value error, the prompt must contain exactly one blank (____)". A set has 5–10 items, and an item at least one answer.
      - `FilledItem { record: ExerciseItemRecord, answer }`;
      - `ExerciseVerdict { item_id, correct: bool, explanation }`.
    - **Functions:**
      - `append_set(text: Option<&str>, key, &ExerciseSet, set_number: i64, today: NaiveDate) -> (String, Vec<ExerciseItemRecord>)`;
      - `answer_matches(answer, accepted: &[String]) -> bool`;
      - `filled_items(text, &[ExerciseItemRecord]) -> Vec<FilledItem>`;
      - `write_verdicts(text, &[(FilledItem, ExerciseVerdict)]) -> String`;
      - `set_numbers(text) -> Vec<i64>`, the worker's `_SET_HEADING`: `## Set ` at a line start, then ASCII digits, then a character that is not `pystr::is_word`, or the end. Headings with other digits, or numbers past `i64`, are skipped (ruling).
  - **`prompts`:** `JSON_ONLY`, `NOTES`, `NOTES_CONTEXT`, `CHECK`, `CHECK_CONTEXT`, `MATERIAL_PLAN`, `MATERIAL_CONTEXT`, `EXERCISES`, `EXERCISES_CONTEXT`, `GUIDE`, `GUIDE_CONTEXT` and `RETRY`, copied verbatim from `teacher/prompts.py`.
  - **`teacher::notebook`:**
    - **The answers**, each with `from_value(&Value) -> Result<Self, Vec<Issue>>` and with extra fields ignored:
      - `MistakeAnswer`, `VocabularyAnswer`, `VerdictAnswer`;
      - `NotesAnswer`: the title is stripped, then 1–120 characters; the summary at most 600; at most 10 mistakes, 15 vocabulary entries and 5 requests; `null` lists are empty;
      - `CheckAnswer`;
      - `MaterialPlan { kind: MaterialKind, title, key, category, outline }`.
    - **The messages:**
      - `KNOWN_KEYS_SHOWN = 40`;
      - `notes_messages(NotesContext { transcript, profile, native_language, known_keys, progress, to_check, today }) -> Result<Vec<ChatMessage>, EmitError>`. `_progress` dumps the progress pydantic-json-style (no `type`, `updated` or `None`s), with `safe_dump` at width 1000, stripped. A dump error is the caller's unusable answer (Task 14).
      - `check_messages`, `plan_messages`, `exercises_messages`, `guide_messages` and `retry_messages`, each returning `Vec<ChatMessage>`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files. A golden records:
  - every message list, for a corpus of profiles, progress files, keys and filled items;
  - the answer models' lax outcomes;
  - `append_set`, `filled_items` and `write_verdicts` over hand-edited exercise files: CRLF files, a renumbered set, an answer typed around the blank, verdict lines already there, and lines ending in NEL or LS (`exercise_lines_ending_in_nel_or_ls`).

  A bounded-time test runs `notes_messages` on a progress whose extras hold an alias bomb.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_exercises --test teacher_notebook`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, plus `--test teacher`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): exercise files, and the note-taker's prompts and answers`).

### Task 10: The library's rules: paths, notes, search, the panel's figures and records

**Files:**
- Create: `services/api/src/domain/library/{mod.rs,paths.rs,notes.rs,search.rs,dashboard.rs,records.rs}`
- Test: `services/api/tests/library_domain.rs` and `services/api/tests/golden/{record_library.py,library.json}`. These translate `test_library_paths.py`, `test_library_notes.py`, `test_library_search.py`, `test_library_dashboard.py` and `test_library_records.py`.

**Interfaces:**
- Consumes: `RelPath`, `SessionMeta`, `NotebookState`, `ExerciseItemRecord`, `Meta` (Tasks 5–7); `EntryKind`, `NoteKind` (contracts); `vt_contracts::python::repr`.
- Produces:
  - **`paths`:**
    - **Constants:** `PROTECTED_REASON`, `NAME_MAX`, `PATH_MAX`, `TRASH_DIR = ".trash"`, `NOTE_SUFFIX = ".md"`.
    - **`LibraryPathError(String)`.** Its messages quote the path with Python's `repr`, for example `'a/../b' leads out of the learning folder.`.
    - **Functions:**
      - `library_path(raw, note: bool) -> Result<RelPath, LibraryPathError>`;
      - `note_name(name) -> Result<String, LibraryPathError>`;
      - `protection(&RelPath, EntryKind) -> (Option<&'static str>, Option<&'static str>)`;
      - `trash_target(&RelPath, EntryKind, taken: &HashSet<String>) -> RelPath`.
  - **`notes`:**
    - `version_of(mtime_ns: i128, size: u64) -> String`;
    - `note_kind(&RelPath, Option<&Meta>) -> NoteKind`;
    - `note_title(&RelPath, Option<&Meta>, body) -> String`, using `pystr::splitlines`.
  - **`search`:**
    - `Hit { path, title, name_match, snippets: Vec<(String, String, String)> }`;
    - `fold(text) -> String`: `pystr::without_marks_nfkd`, then `pystr::casefold`;
    - `search(query, notes: &[(String, String, String)], folded: Option<&HashMap<String, String>>) -> Vec<Hit>`, with Python's limit, snippets and width.

    It folds character by character and keeps each character's origin. The next match is looked for past the snippet, found by bisection.
  - **`dashboard`:**
    - `streak(&HashSet<NaiveDate>, today) -> (i64, bool)`;
    - `week_figures(&[SessionMeta], today) -> (i64, i64)`, with Monday as the week's first day;
    - `exercise_stats(&[ExerciseItemRecord], existing: &HashSet<String>) -> (i64, i64, i64)`.
  - **`records`:** `moved(&NotebookState, source: &RelPath, target: &RelPath) -> Option<NotebookState>`, where `None` means unchanged.

- [ ] **Step 1: The testing agent writes the tests.** It translates the five files. A golden records:
  - `library_path` and `note_name` over hostile names: control characters, backslashes, `..`, dots, 1024 and 1025 characters, quotes inside the name (`repr` chooses `"` then);
  - search results over notes in NFC and NFD with `ß`, ligatures, emoji and combining marks, matched at the start, the end and twice within one snippet.

  It adds `streak_and_week_count_each_note_on_its_own_day` and `a_title_after_a_form_feed`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test library_domain`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the library's rules: paths, titles, search and the panel's figures`).

### Task 11: The folder ports and their adapters

**Files:**
- Modify: `services/api/src/ports/notebook.rs`, `services/api/src/adapters/{mod.rs,sql/mod.rs}`
- Create: `services/api/src/adapters/{local_folder.rs,folder_browser.rs,home.rs}`, `services/api/src/adapters/sql/notebook_settings.rs`
- Test:
  - `services/api/tests/local_folder.rs`, translating `test_local_folder.py`;
  - `services/api/tests/folder_browser.rs`, translating `test_folder_browser.py`;
  - `services/api/tests/sql_storage.rs` additions, translating:
    - `test_sql_storage.py:1094-1150`;
    - `test_unreadable_notebook_settings_fall_back` (1153-1172);
    - the `notebook_settings` case of `test_a_save_that_another_commits…` (1176-1183).

    The 0004→0005 upgrade test does not translate: there is one migration (milestone 1).

**Interfaces:**
- Consumes: `RelPath`, `TRASH_DIR`, `trash_target` (Tasks 6 and 10); `Database`, `write_single_row` and the `notebook_settings` table (milestone 1); `NotebookSettings` and its `FromJson` (Task 1).
- Produces, in `ports/notebook.rs` beside milestone 2's `SessionNotebook`:
  - **`Stamp { mtime_ns: i128, size: u64 }`,** with `Stamp::of(&std::fs::Metadata)` equal to Python's `st_mtime_ns`:
    - on Unix, `mtime() × 10⁹ + mtime_nsec()`;
    - on Windows, `(last_write_time() − 116444736000000000) × 100`.
  - **`pub enum Expected { Absent, Stamp(Stamp), Never }`.** `Never` matches no file: it stands for the `Stamp(-1, -1)` of a version that does not read (Task 18).
  - **`FileText { text: String, stamp: Stamp }`**, and **`Entry { path: RelPath, kind: EntryKind, stamp: Stamp }`**.
  - **`pub enum FolderError`.** Its `Display` is Python's `str(error)`.
    - `Unavailable { message, reason }`;
    - `Outside(String)`;
    - `Exists(RelPath)`: "{path} already exists.";
    - `Missing(RelPath)`: "{path} does not exist.".
  - **`FolderStore`** (async-trait), with `fn root(&self) -> &Path` and these async methods, each returning `Result<_, FolderError>`:
    - `ensure()`;
    - `read(&RelPath) -> Option<FileText>`;
    - `write(&RelPath, &str)`;
    - `write_if_unchanged(&RelPath, &str, Expected) -> bool`. `Never` still checks the path and the file, then answers `false`.
    - `list(&RelPath, recursive: bool) -> Vec<RelPath>`;
    - `scan(&RelPath, recursive: bool) -> Vec<Entry>`;
    - `make_folder(&RelPath)`;
    - `move_entry(source, target)`;
    - `trash(&RelPath) -> RelPath`.
  - **`pub type FolderStoreFactory = Arc<dyn Fn(&Path) -> Arc<dyn FolderStore> + Send + Sync>`.**
  - **`FolderNotListable { message }`,** built by `new(path: &Path, reason: &str)` with Python's sentence. **`FolderBrowser`:** `listing(&Path) -> Result<(PathBuf, Option<PathBuf>, Vec<String>), FolderNotListable>`.
  - **`NotebookSettingsRepository`:** `load() -> Result<Option<NotebookSettings>, StorageError>` and `save(&NotebookSettings)`.
  - **`Homes`:** `home() -> Option<PathBuf>` and `user_home(name) -> Option<PathBuf>`.
- And the adapters:
  - **`LocalFolderStore::new(root: PathBuf)`,** and `LocalFolderStore::with_ops(root, Arc<dyn FileOps>)` for tests.
    - **The `FileOps` seam:** `resolve(&Path) -> PathBuf`, `open_read(&Path) -> io::Result<File>` and `replace(from, to) -> io::Result<()>`. `StdFileOps` is the default.
    - **The text check comes first,** with no disk access: an absolute path, `..`, or an empty file path is `Outside("{path} is not inside the learning folder.")`.
    - **The disk check** runs again in the blocking thread right before each access, so a folder swapped for a link in between is caught. A target that is not the root and not under it is `Outside("{path} leads outside the learning folder.")`.
    - **`resolve`** is `os.path.realpath(strict=False)`:
      - On Unix, links are followed, a loop stops there, and a missing tail stays as written.
      - On Windows, as `ntpath.realpath`: the longest existing prefix is canonicalised, the `\\?\` and `\\?\UNC\` prefixes are removed where `ntpath` removes them, and the rest is appended. Containment then compares components case-insensitively, as `PureWindowsPath` does (ruling).
    - **Reading:** `read` takes `fstat` of the handle it reads, and decodes UTF-8-sig with U+FFFD replacement.
    - **Writing:** `write` goes through a temporary `.{name}.XXXXXXXX` file beside the target, then `replace`.
      - A rewrite keeps the file's mode. A new file is created with `0o666`, which the umask trims as `open()` did.
      - A failed write removes the temporary file.
      - Windows copies no attributes (ruling).
    - **Walking the folder.** `list` and `scan` walk as `local_folder.py`'s `_list` and `_scan` do over `os.walk`.
      - **Links:** a linked folder inside the root is listed by `scan` but never entered, so a `sub/loop -> ..` link ends the walk and nothing is listed twice. A link that leads out is skipped.
      - **Unreadable subfolders** are skipped silently, as `os.walk` does without `onerror`.
      - **The start folder:** only its read error is reported, as `Unavailable` ("read") from the first-entry probe. A missing start folder is empty.
      - **Names:** dot-entries are skipped; `scan` also skips names that are not UTF-8.
      - **Order:** both sort by `RelPath`.
    - **Changes:**
      - `make_folder` refuses with `Exists`;
      - `move_entry` refuses a folder moved into itself before making any folder: `Unavailable { message, reason }`, both "A folder cannot be moved into itself.", which the route answers 422. It refuses with `Missing` or `Exists`, and never replaces.
      - `trash` numbers the name within `.trash/` and refuses a `.trash` that leads out.
    - **Messages:** "The learning folder could not be {used|read|written}: {reason}.", where `reason` is the OS text without Rust's " (os error N)". A NUL in a path gives Python's "embedded null byte".
      - On Windows the reason is the system's `FormatMessage` text, such as "Access is denied". Python showed the C runtime's `strerror`, such as "Permission denied", for the calls it made through the CRT (ruling).
  - **`LocalFolderBrowser`** lists folders only:
    - no dot-folders and no names that are not UTF-8;
    - sorted by `pystr::casefold`, and stable;
    - at most `LISTED_MAX`;
    - the parent is `None` at a root;
    - Python's reasons "it does not exist" and "it is not a folder".
  - **`OsHomes`** implements `Homes` as Python's `expanduser` does.
    - **Unix:**
      - `~` is `$HOME`. Without it, Python fell back to `getpwuid(getuid())`. Rust has no libc, so it takes the uid that owns `/proc/self` and looks it up in `/etc/passwd`; where either is missing, there is no home (ruling).
      - `~name` is looked up in `/etc/passwd`. That misses users that only NSS knows, such as LDAP, SSSD or systemd-homed users (ruling).
    - **Windows:** `USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`, and `~name` as `ntpath` derives it from the home's parent.
  - **`SqlNotebookSettingsRepository::new(Arc<Database>)`.** It reads the single row through `NotebookSettings`' rules. A row that no longer validates logs a warning "Ignoring unreadable saved notebook settings" and loads as `None`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the three Python files on temporary folders with real links. The seven tests that monkeypatched Python each get a `FileOps` seam:

  | Python test (line) | Seam |
  |---|---|
  | `test_write_is_atomic_and_creates_parents` (147) | `replace` is recorded: the temporary file is a sibling of the target |
  | `test_a_failed_write_keeps_the_old_file` (180) | `replace` fails with an OS error: the reason is kept, and so is the old file |
  | `test_paths_are_resolved_only_in_the_worker_thread` (338) | `resolve` records thread ids, on a current-thread runtime: none is the test's thread |
  | `test_a_folder_linked_in_before_the_write_lands_is_not_written_through` (734) | the first `resolve` makes the link before resolving, where Python patched `run_sync` |
  | `test_the_folder_itself_is_never_written_from_beside_it` (764) | `replace` is recorded |
  | `test_the_stamp_read_never_belongs_to_a_newer_version` (869) | `open_read` opens, then the learner's save lands before the bytes are read |
  | `test_the_library_operations_resolve_paths_only_in_the_worker_thread` (1273) | as 338, for the library's operations |

  It adds the tests Review Focus 1, 2 and 4 name, including the walking tests: a `sub/loop -> ..` link, a linked folder inside, an unreadable subfolder (Unix, `chmod 000`), and an unreadable start folder. The Windows tests are `#[cfg(windows)]` and run in CI's Windows leg.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test local_folder --test folder_browser --test sql_storage`. Expected: FAIL.
- [ ] **Step 3: Implement.** Each method is one `spawn_blocking` call around a synchronous function, with the caller's dispatcher.
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the learning folder on disk, the folder browser and the notebook settings`).

### Task 12: The read cache and exercise checks

**Files:**
- Create: `services/api/src/services/{folder_cache.rs,exercise_checks.rs}`
- Test:
  - `services/api/tests/folder_cache.rs`, translating `test_folder_cache.py`;
  - `services/api/tests/exercise_checks.rs`, translating `test_exercise_checks.py`;
  - a new `services/api/tests/notebook_support/mod.rs` with recording, failing and hung stores, which Tasks 13–18 share and extend.

**Interfaces:**
- Consumes: Tasks 6, 7, 9 and 11.
- Produces:
  - **`FolderCache::new(zone: LocalZone)`.** Its methods, each failing with `FolderError`:
    - `entries(&dyn FolderStore)`;
    - `texts(store, dir: &RelPath, recursive) -> Vec<CachedText>`;
    - `session_metas(store) -> Vec<SessionMeta>`;
    - `search_view(root, &RelPath, Stamp) -> Option<SearchView>`, and `keep_search_view(root, RelPath, SearchView)`.

    The cache holds `CachedText { path, text: Arc<str>, stamp }` and `SearchView { stamp, title, folded: Arc<str> }`. Its maps live under a `std::sync::Mutex` that is never held across an await. A file is read again only when its stamp changes, and is forgotten when it leaves a scan.
  - **`exercise_checks`:**
    - `filled(store, &NotebookState, path: Option<&RelPath>) -> Result<(Vec<FilledItem>, Vec<(FilledItem, ExerciseVerdict)>), FolderError>`;
    - `write_verdicts_guarded(store, &[(FilledItem, ExerciseVerdict)]) -> Result<HashMap<String, Verdict>, FolderError>`. Two tries, then the warning "… kept changing while its verdicts were written; left alone".
    - `with_verdicts(NotebookState, &HashMap<String, Verdict>) -> NotebookState`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files, and adds `a_warm_scan_of_5000_notes_reads_no_file` through a recording store.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test folder_cache --test exercise_checks`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the learning folder's read cache and exercise checks`).

### Task 13: The notebook service

**Files:**
- Create: `services/api/src/services/notebook.rs`
- Test: `services/api/tests/notebook_service.rs`, translating `test_notebook_service.py`; `tests/notebook_support/mod.rs` gains a fake `NoteTaker`

**Interfaces:**
- Consumes: Tasks 6–12; `ProviderGate` and `SessionNotebook` (milestones 1 and 2).
- Produces:
  - **Helpers:** `read_state(store) -> Result<(NotebookState, bool), FolderError>`, `load_state`, and `sentence(text) -> String`.
  - **`pub enum JobError { Folder(FolderError), Storage(StorageError), FrontMatter(FrontMatterError) }`:** what stops a note-taker job or the recovery.
    - `FrontMatter` is a front matter that cannot be written outside the Notes pass's own steps (Task 14).
    - Its `Display` is Python's `str(error)`.
  - **The worker, as the service sees it.** `#[async_trait] pub trait NoteTaker: Send + Sync`:
    - `last_error() -> Option<String>` and `state_rebuilt() -> bool`;
    - `enqueue_notes(root: &Path, RelPath)` and `enqueue_requests(root: &Path)`;
    - `async recover(root: &Path) -> Result<(), JobError>`;
    - `async run(self: Arc<Self>, stop: CancellationToken)`.
  - **Wiring:** `NotebookDeps { repository, folders: FolderStoreFactory, default_folder: PathBuf, worker: Arc<dyn NoteTaker>, gate: Arc<ProviderGate>, now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>, new_id: Arc<dyn Fn() -> String + Send + Sync>, state_lock: Arc<tokio::sync::Mutex<()>>, cache: Arc<FolderCache>, browser: Option<Arc<dyn FolderBrowser>>, homes: Arc<dyn Homes>, cwd: PathBuf }`.
    - `cwd` is read once at start (ruling: Python read it on each call, and the api never changes it).
  - **`NotebookService::new(NotebookDeps) -> Arc<NotebookService>`.** Its methods:
    - `store()`, `auto_material()`, `state_lock()`, `cache()`;
    - `view() -> Result<NotebookView, StorageError>`;
    - `save(NotebookSettings) -> Result<NotebookView, NotebookError>`;
    - `folders(path: Option<&str>) -> Result<FolderListing, NotebookError>`;
    - `request_material(text)` and `dismiss(id)`;
    - `start() -> Running` and `close()`;
    - `impl SessionNotebook`: `memory`, `save_session`, `conversation_opened` and `conversation_closed`.

    `Running` holds the abort handles of the worker and the recovery. Task 20 keeps it in `Resources`.
  - **`pub enum NotebookError`:** `InvalidFolder(String)`, `UnknownRequest(String)` ("No failed request with id {id}."), `Folder(FolderError)`, `NotListable(FolderNotListable)` and `Storage(StorageError)`.
  - **Behaviour to keep exactly:**
    - **`save_session`:**
      - It skips an empty record.
      - Saves take a `saving` lock one at a time, so conversations that end together each pick a name.
      - It writes with `write_if_unchanged(…, Expected::Absent)` over up to 20 names.
      - **The fallbacks:** a saved folder that fails falls back to `VT_NOTES_DIR`, unless the saved folder is the default; settings that cannot be read save into `VT_NOTES_DIR`.
      - Every status sentence is verbatim, and the status clears on the next note saved.
      - It enqueues the Notes job after the write, and the note is on disk before `save_session` returns.
      - It never fails.
    - **The status.** `view`'s `last_error` is the service's error, else the folder's unreadable sentence, else the start error, else the worker's. `state_rebuilt` is the service's flag or the worker's, and stays set once set. A request on a broken `state.json` sets the service's flag.
    - **`memory`** is `""` on any problem, with the warning "The tutor starts without the learning folder's memory: …". It takes the newest done summary by start time. On a tie it takes the first note, as Python's `max` does; Rust's `max_by_key` would take the last.
    - **Folder paths** are normalised as Python's `Path` normalises them, through `config::python_path`. `save` stores, and `view` shows, `str(Path(folder).expanduser())`; `folders` lists the path in the same form.
    - **`start`** spawns the recovery and the worker, each with `.with_current_subscriber()`, and waits for the recovery up to `RECOVERY_WAIT`. A second start runs no second worker. A recovery that fails sets `sentence("Pending notes could not be queued at start: {error}")`.
    - **`close`** aborts the recovery, then cancels the worker's token and awaits it. A close before start, or twice, is harmless.
    - **`folders`** works as Python's:
      - `~` comes from `Homes`;
      - a relative path is taken from `cwd`;
      - with no path it starts at the folder in use, and falls back to the home only when that folder is not listable;
      - with no browser it answers `FolderNotListable::new(path or ".", "Browsing folders is not available.")`. Without a path that reads ". is not a folder that can be read (Browsing folders is not available)." (`notebook.py:244-245`, `ports/notebook.py:132`).

- [ ] **Step 1: The testing agent writes the tests.** It translates `test_notebook_service.py` with real folders, the fake `NoteTaker`, a paused clock for `RECOVERY_WAIT`, and fake `Homes`. `test_a_job_that_cannot_be_queued_never_raises_and_keeps_the_note` does not translate: enqueuing cannot fail in Rust (ruling).
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_service`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the notebook service: settings, the conversation's note, memory and requests`).

### Task 14: The note-taker: its loop, model calls, guarded writes and check jobs

**Files:**
- Create: `services/api/src/services/notebook_worker.rs`
- Modify:
  - `services/api/src/ports/notebook.rs` (`ProviderWait`);
  - `services/api/src/services/provider_gate.rs` (`impl ProviderWait`);
  - `services/api/Cargo.toml` (tokio-util's `rt` feature, if milestone 2 has not added it already).
- Test: `services/api/tests/notebook_check_job.rs`, translating:
  - `test_notebook_check_job.py`, except three tests that run a Notes pass and so move to Task 15: `test_check_and_notes_pass_never_duplicate_a_verdict`, `test_notes_pass_still_judges_filled_items` and `test_notes_pass_records_verdicts_with_its_requests_and_focus`;
  - `test_constants` from `test_notebook_worker.py`.

  Python's gate, retry and shutdown cases exist for check jobs too (`test_check_job_waits_for_an_open_conversation_on_its_provider`, `test_check_job_retries_bad_json_once`, `test_shutdown_during_the_check_call_leaves_the_folder_as_it_was`, `test_shutdown_while_a_check_writes_its_verdicts_writes_them_whole`), so this task's mechanisms are tested here without a Notes pass.

**Interfaces:**
- Consumes:
  - `LlmService::task_model` → `TaskModel { model, task: ResolvedTask }`, and `LearnerService::{profile, native_language}` (milestone 1);
  - Tasks 5–13.
- Produces:
  - **`#[async_trait] pub trait ProviderWait: Send + Sync { fn busy(&self, provider_id: &str) -> bool; async fn wait_free(&self, provider_id: &str); }`**, implemented by `ProviderGate`.
  - **`WorkerDeps { llm, learner, folders, gate: Arc<dyn ProviderWait>, auto_material: Arc<dyn Fn() -> BoxFuture<'static, Result<bool, StorageError>> + Send + Sync>, now, new_id, state_lock, cache }`.**
  - **`NotebookWorker::new(WorkerDeps) -> Arc<NotebookWorker>`.** It implements `NoteTaker` (Task 13). Its other methods are:
    - `enqueue_check(root: &Path, RelPath)`;
    - `checking(root: &Path) -> HashSet<RelPath>`, the checks queued or running;
    - `check_error(root: &Path, &RelPath) -> Option<String>`;
    - `drain()`, which returns once the queue is empty and no job runs, including jobs that jobs queued.

    `recover`, and the Notes and Requests jobs, stay `unimplemented!()` until Tasks 15–16. This task's tests queue only checks.
  - **The loop and the queue.** FIFO, and `Job` is `Notes { root, path } | Requests { root } | Check { root, path }`.
    - A job already waiting is not queued twice, and one job runs at a time.
    - A failed job logs ERROR "The note-taker could not finish a job" and sets `last_error` to `sentence("The note-taker could not finish a job: {error}")`; the next job runs.
    - Panics are not caught; inputs never panic (Global Constraints).
  - **Model calls:**
    - **Waiting for the provider.** Resolve the task's model, wait on `ProviderWait` for up to `SETTINGS_RECHECK`, and repeat. Moving the task to another provider ends the wait.
    - **Output budgets** go only to the Anthropic protocol.
    - **A `ProviderError`** is unusable. Its message is redacted ("[API key]", keys of at least 8 characters), put on one line, and cut to at most 300 characters with "…".
    - **`ask`** retries once with `retry_messages`. The second failure's message is its first 300 characters, on one line.
  - **Guarded writes** try twice, then are a conflict with the warning "{path} kept changing while the note-taker wrote it; left alone".
  - **`change_state`** applies a change to `state.json` as it is now, under the shared lock, after `reconcile`. A broken file sets `state_rebuilt`, which is never cleared.
  - **`write_step`** maps `Outside` and `Unavailable` to unusable, with the message `" ".join(str(error).split())[:300]`. It wraps only:
    - the check job's state read, its `filled`, and its `apply_verdicts`;
    - `exercises`' guarded write (Task 16);
    - `guide`'s free write (Task 16).
  - **Finishing (Python's `_finish` and `asyncio.shield`).** Once a model has answered, its writes run in a task on a `TaskTracker`, spawned with `.with_current_subscriber()` and awaited by the job. A stopped job therefore leaves them running. There are six such steps, by name:
    1. `note_failed` (Task 15);
    2. `apply_notes` (Task 15);
    3. a check job's `apply_verdicts` (this task);
    4. a request's `done` state change (Task 16);
    5. an automatic item's failure state change, `|fresh| fresh`, which records deletions (Task 16);
    6. an automatic item's `record` state change (Task 16).

    A request's failure state change is not shielded.
  - **Stopping.** `run` stops at once when `stop` fires and drops the job in progress. It then waits up to `WRITES_GRACE` for the tracked writes.
  - **Check jobs** (`_check_job` and `_judge`):
    - Exact matches are written whatever the model does.
    - The rest go to the Notes model through `check_messages` and `CheckAnswer`.
    - **A failure** (the provider, its answer, or the folder through `write_step`) is kept in `check_error` for that file until its next check starts. It logs "Answers in {path} could not be checked: {failure}" and sets `last_error` to `sentence("Answers in {path} could not be checked: {failure}")`.
    - `apply_verdicts` is shielded step 3, and updates `state.json` only when a verdict was written.

- [ ] **Step 1: The testing agent writes the tests.** It translates the tests listed under Files, with these fakes in `tests/notebook_support`:
  - fake chat models that answer from scripts, and that can hold an answer until released;
  - a fake `ProviderWait`, and a fake LLM repository to move a task mid-wait;
  - a paused clock for `SETTINGS_RECHECK` and `WRITES_GRACE`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_check_job`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, plus `--test notebook_service`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the note-taker's loop, model calls and answer checks`).

### Task 15: The note-taker: the Notes pass, recovery and the cache

**Files:**
- Modify: `services/api/src/services/notebook_worker.rs`
- Test: `services/api/tests/notebook_worker.rs` and `services/api/tests/notebook_worker_cache.rs`.
  - **From `test_notebook_worker.py`:**
    - **Recovery and jobs:** `test_recover_queues_pending_notes_and_requests`, `test_recover_leaves_done_notes_alone`, `test_a_job_that_crashes_does_not_stop_the_next`.
    - **The Notes pass:** `test_notes_pass_completes_note_and_progress`, `test_notes_pass_retries_bad_json_once`, `test_done_or_missing_note_is_skipped`, `test_a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it`, `test_a_note_that_cannot_be_completed_is_not_passed_again_and_again`, `test_a_blank_title_is_never_written`, `test_a_mistake_listed_ten_times_is_written_once`.
    - **Budgets and outages:** `test_failed_notes_stop_after_three_attempts_per_run`, `test_a_new_notes_model_gives_a_fresh_budget`, `test_an_outage_does_not_spend_every_retry`, `test_a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile`.
    - **Messages and keys:** `test_notes_error_is_at_most_300_characters`, `test_an_error_from_a_provider_without_a_key_is_kept_as_it_was`, `test_no_key_in_note_or_state`, `test_failures_are_logged_with_what_they_concern`.
    - **`state.json`:** `test_broken_state_json_is_rebuilt_and_reported`, `test_missing_state_json_is_a_rebuild_only_when_other_notes_exist`, `test_state_changes_made_while_the_model_runs_are_kept`.
    - **The learner's edits and progress:** `test_learner_edits_survive_a_pass`, `test_learner_edits_to_the_note_survive_a_pass`, `test_broken_progress_is_left_alone_and_reported`, `test_progress_broken_meanwhile_is_left_alone_and_reported`.
    - **Verdicts in the pass:** `test_verdicts_written_for_filled_items`, `test_an_exercise_file_deleted_meanwhile_gets_no_verdicts`, `test_an_exercise_file_gone_between_listing_and_reading_is_skipped`, `test_no_verdict_for_an_answer_the_learner_changed_meanwhile`, `test_verdicts_only_for_items_waiting_for_one`.
    - **The gate and shutdown during a Notes pass:** `test_worker_waits_for_open_conversation_on_same_provider`, `test_gate_is_awaited_before_every_model_call`, `test_moving_notes_to_another_provider_ends_the_wait`, `test_shutdown_during_the_notes_call_leaves_every_file_as_it_was`, `test_shutdown_while_a_pass_writes_its_results_loses_no_request`.
  - **The three Notes-pass tests of `test_notebook_check_job.py`** that Task 14 left.
  - **`test_notebook_worker_cache.py`,** in full.

**Interfaces:**
- Consumes: Task 14.
- Produces `recover`, the Notes job and its helpers (`notes_pass`, `note_failed`, `apply_notes`, `complete_note`, `update_progress`, `current_state`, `queue_pending`):
  - **Recovery** queues the folder's pending notes, then its requests job when `state.json` holds requests.
  - **Counting attempts.** Only an unusable Notes pass counts an attempt, against `RUN_ATTEMPTS` per (folder, note, provider id, model). An unusable pass is one of:
    - the provider failing, or the answer still not parsing after the retry;
    - a `notes_messages` dump error;
    - a conflict while completing the note: "{path} kept changing while its notes were written";
    - a `FrontMatterError` from the note's `set_keys`.

    Folder or settings errors from unguarded steps are job failures, which count nothing. After an unusable pass nothing else is queued. `note_failed` writes `notes_attempts` and `notes_error`; when its own `set_keys` fails, it warns and leaves the note.
  - **The Notes pass:**
    - **Order:** the note completes first, then `progress.md`, the verdicts, the requests in `state.json`, the other pending notes, the requests job, and automatic material.
    - **`state.json`** is rebuilt, and `state_rebuilt` set, when it is broken, or when it is missing while other notes exist (`current_state`).
    - **This task's scope.** The requests loop and the Automatic-material switch are implemented here. `make_requested` and the automatic makers stay `unimplemented!()` for Task 16, and these tests queue no request and leave Automatic material off.
  - **`last_error` in this task:**
    - an unusable pass sets `sentence("Notes for {path} could not be taken: {message}")`;
    - it is reset to `None` as soon as the Notes answer parses;
    - a broken `progress.md` sets "progress.md could not be read ({reason}); the agent left it alone.", not through `sentence()`, with the reason's trailing ". " removed.
  - **The cache.** Every listing of session notes goes through the shared `FolderCache`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the tests listed under Files with Task 14's fakes, and adds `a_notes_pass_on_an_alias_bomb_progress_is_unusable_within_a_second`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_worker --test notebook_worker_cache`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test notebook_worker --test notebook_worker_cache --test notebook_check_job`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the note-taker's Notes pass`).

### Task 16: The note-taker: material requests, guides and automatic material

**Files:**
- Modify: `services/api/src/services/notebook_worker.rs`
- Test: `services/api/tests/notebook_material.rs`.
  - **From `test_notebook_worker.py`, requests:** `test_requests_from_conversation_create_material_even_with_switch_off`, `test_conversation_requests_wait_in_the_queue_until_made`, `test_failed_request_moves_to_failed_after_five_attempts`, `test_each_request_counts_only_its_own_failures`, `test_a_request_queued_while_material_is_made_gets_made_too`, `test_a_long_request_from_a_conversation_is_trimmed_like_one_from_settings`.
  - **Exercises and guides:** `test_guide_request_gets_a_free_name`, `test_requested_material_is_made_even_if_deleted_before`, `test_requested_set_is_not_forced_into_a_file_the_learner_keeps_saving`, `test_a_request_whose_folder_refuses_the_write_fails_like_any_other`, `test_a_guide_with_no_free_name_left_is_a_failed_request`, `test_model_names_never_lead_outside_the_folder`, `test_material_waits_for_a_conversation_on_its_provider`, `test_model_text_cannot_add_headings_or_items_to_an_exercise_file`.
  - **Automatic material:** `test_auto_material_only_when_switch_on_and_capped`, `test_automatic_guides_only_for_goals_new_in_this_pass`, `test_deleted_material_is_not_regenerated`, `test_an_automatic_set_is_not_written_into_a_file_deleted_meanwhile`, `test_automatic_exercises_stop_at_the_cap`, `test_a_failed_automatic_item_is_not_queued_and_the_next_one_runs`, `test_failing_automatic_items_still_count_toward_the_cap`, `test_no_new_set_while_the_last_one_is_unfinished`, `test_a_goal_guide_the_learner_deleted_is_not_made_again_when_the_goal_returns`, `test_a_failed_goal_guide_does_not_stop_the_next`.
  - **`test_every_model_call_asks_for_its_tasks_output_budget`.** It moves here because it needs the Material calls too.

**Interfaces:**
- Consumes: Tasks 14–15.
- Produces `make_requested`, `exercises`, `guide`, `automatic` and their helpers:
  - **Requests** are made in order.
    - A failure logs "Material request {id} in {root} failed: {message}", sets `last_error` to `sentence("A material request failed: {message}")`, and counts only against that request. At `MAX_REQUEST_ATTEMPTS` the request moves to `failed`.
    - Success is shielded step 4.
  - **Exercises:** the next set number comes from `set_numbers`. A file being continued (`must_exist`) that the learner deleted meanwhile gets nothing written: "{path} was deleted or kept changing while the exercises were written".
  - **Guides:** a free name from `-2` up to `-99`, else "No free name for {base}".
  - **Automatic material:**
    - **The cap.** `AUTO_ITEMS_PER_CONVERSATION` caps tries, made or failed.
    - **The candidates, in order.** First the exercise candidates: recurring keys in `key_counts` order, skipping a key whose exercises the learner deleted (`slugify(key)`). A key is a candidate when its file is missing, or when every recorded item of that file has a verdict and there is at least one. Then guides, for the goals added in this pass whose `slugify(title)` guide was not deleted.
    - **The goal guide's plan request** is "A guide for the learner's new goal: {title}", with no known keys and the deleted paths to avoid. Its kind is forced to guide, and its key is `slugify(title)`.
    - **A failure** logs "Automatic material in {root} failed: {message}", never sets `last_error`, and runs shielded step 5. Success runs shielded step 6.

- [ ] **Step 1: The testing agent writes the tests**, translating the tests listed under Files with Task 14's fakes.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_material`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test notebook_material --test notebook_worker --test notebook_check_job`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the note-taker makes requested and automatic material`).

### Task 17: The library service: the tree, a note, search and the panel

**Files:**
- Create: `services/api/src/services/library.rs`
- Modify: `services/api/src/pydatetime.rs` (`from_timestamp_utc`)
- Test: `services/api/tests/library_reading.rs`, translating these sections of `test_library_service.py`:
  - "the tree", "a file", "search", "the panel", "the default clock";
  - "audit: odd front matter";
  - the file-view and dashboard cases of "audit: a broken state.json".

  `_when` and `_json` goldens are added to `golden/library.json`.

**Interfaces:**
- Consumes: everything before it, Tasks 1–16, and `tests/notebook_support`.
- Produces:
  - **`pub trait LibraryWorker: Send + Sync`**, with `enqueue_notes`, `enqueue_check`, `checking` and `check_error`, and its `impl` for `NotebookWorker` (Task 14) in `services/library.rs`.
  - **`pub enum LibraryError`:** `NotFound(String)`, `Exists(String)`, `Protected(String)`, `Path(LibraryPathError)`, `Folder(FolderError)`, `Conflict(Box<Option<LibraryFile>>)` and `Storage(StorageError)`.
  - **`LibraryService::new(notebook: Arc<NotebookService>, worker: Arc<dyn LibraryWorker>, cache: Arc<FolderCache>, now)`,** with `tree()`, `file(path)`, `search(q)` and `dashboard()`.
  - **`parse_note(text) -> Parsed { properties: Option<Meta>, error: Option<String>, body }`**, Python's `_parse`:
    - a text with front matter gives its properties, even empty ones: `---\n---\n` is `{}`;
    - a text without front matter has no properties;
    - a `FrontMatterError` gives `properties: None` and `error: Some(str(error))`, and the body is the whole text, so the title comes from the whole text.
  - **A note's view** (`_view`), all from the file as read:
    - its kind, title, `version_of` its stamp, properties and error;
    - its recorded items from `state.json` (none when the state is broken);
    - `checkable` (the waiting items filled in), `checking` and `check_error` from the worker;
    - `notes_pending` for a session note whose meta says pending;
    - its `protection` as a file.
  - **The tree** lists every folder and every `.md` file from one scan, with `modified` from `from_timestamp_utc` and each entry's protection.
  - **`properties_json(&Meta) -> serde_json::Map`**, Python's `_json`:
    - **The budget.** Each top-level property has its own `PROPERTY_VALUES_MAX`. Each value counts 1, containers included, and keys count nothing. Past the budget a value is `null`, and a container keeps its length, filled with `null`s. A value that holds itself (`Recursive`) is `null`.
    - **Scalars:**
      - a bool stays a bool, checked before the integers;
      - an integer is exact when it fits `i64` or `u64`. Beyond that it is an `f64` (ruling). Beyond `f64`'s range, above about 1.8 × 10³⁰⁸, it is `null` (ruling): Python printed every digit, which the UI's `JSON.parse` read as `Infinity`;
      - non-finite floats are `null`.
    - **Dates and times:** dates are `YYYY-MM-DD`. Datetimes use Python's `isoformat()`: a `T`, `+00:00` and never `Z`, a 6-digit fraction when the microseconds are non-zero, and no offset when naive. This is not `vt_contracts::datetime`, which writes pydantic's form.
    - **Other values:** binary and sets as Python's `str()`, with sets in file order.
  - **`pydatetime::from_timestamp_utc(mtime_ns: i128) -> Option<DateTime<FixedOffset>>`**, Python's `_when`:
    - the float `ns // 10⁹ + (ns % 10⁹) × 1e-9`;
    - `datetime.fromtimestamp(…, UTC)`, with microseconds rounded half to even;
    - `None` outside the years 1–9999, before as well as after.

    `TreeEntry.modified` and `RecentNote.modified` serialize as pydantic does, through `vt_contracts::datetime`: UTC as `Z`.
  - **The dashboard**, as `library.py:432-494` computes it:
    - `today` is the date of `now()`, in its own offset;
    - the streak counts the days of each session's `started`, in its own offset;
    - the week's figures come from `week_figures`;
    - the exercise figures count the recorded items of files that exist (a broken `state.json` reads as empty);
    - the goals are the first `GOALS_SHOWN` active goals of `progress.md`, and a `BrokenProgressError` leaves them empty with `goals_error` set to its `str()`;
    - the mistakes are the first `MISTAKES_SHOWN` of `key_counts`, each with `exercises/<key>.md` when that file exists;
    - the recent notes are the `.md` files except `progress.md`, by modification time, newest first (a stable sort), skipping those `from_timestamp_utc` cannot date, up to `RECENT_SHOWN`, each with its kind and title from `parse_note`.
  - **Search** folds in `spawn_blocking`, and the cache keeps the fresh views.

- [ ] **Step 1: The testing agent writes the tests.** It translates the sections above and adds:
  - `tree_search_and_dashboard_of_5000_notes_answer_in_linear_time_warm`;
  - `the_panel_uses_now_in_its_own_offset`;
  - `properties_json` cases: the per-property budget with a container cut short, integers past 64 bits and past `f64`, and datetimes with and without offsets or fractions;
  - `from_timestamp_utc` before year 1 and after year 9999;
  - bounded-time tests: a file whose front matter is an alias bomb or 10,000 levels deep answers within a second.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test library_reading`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the library's tree, notes, search and panel`).

### Task 18: The library service: writing, renaming, the trash and checks

**Files:**
- Modify: `services/api/src/services/library.rs`
- Test:
  - `services/api/tests/library_writing.rs`, translating these sections of `test_library_service.py`: "writing", "folders", "renaming", "deleting", "checking answers", "audit: versions", "audit: new names", "audit: renaming", and the check cases of "audit: a broken state.json";
  - `services/api/tests/library_with_the_note_taker.rs`, translating `test_library_with_the_note_taker.py`.

**Interfaces:**
- Consumes: everything before it, Tasks 1–17.
- Produces `LibraryService`'s other methods. `SAME_FOLDER` is verbatim. Each follows `library.py`:
  - **`check_new_name(&RelPath)`** refuses a name longer than `NAME_MAX` with "The name is longer than 120 characters.". It applies to new names only: a note written with `version: null`, a new folder, and a rename's target. A long name already on disk is left alone.
  - **`write(FileWrite)`:**
    - `library_path(path, note)`;
    - `check_new_name` when `version` is `null`;
    - `write_if_unchanged` with `stamp_of(version)`; a refusal is `Conflict` with the note as it is now, or `None` when it is gone.
  - **`make_folder(path)`:** `library_path`, `check_new_name`, then `Exists` as `LibraryError::Exists`.
  - **`move_entry(MoveRequest) -> MoveResult`**, in this order:
    1. `library_path` for the source, then for the target;
    2. the same parent, else `SAME_FOLDER`;
    3. the source's kind from one scan, else `NotFound`;
    4. a file's target must be a note (`library_path(target, note)`);
    5. `check_new_name(target)`;
    6. a protected source is `Protected`;
    7. under the state lock, the move: `Missing` becomes `NotFound`, and `Exists` becomes `Exists`. Then `state.json` is read again, and rewritten only when it is not broken and `moved` changed it.

    After the lock, a file whose target is directly in `sessions/`, and whose meta says `notes: pending`, is queued for its Notes pass again.
  - **`delete(path) -> TrashResult`:** `library_path`, the kind, the protection, then `trash`. Only `Missing` is mapped, to `NotFound`.
  - **`check(path)`:**
    - the note must exist, else `NotFound`;
    - under the state lock: read `state.json`, find the filled items, and write the exact matches' verdicts. When any were written and the state is not broken, `state.json` is read again under the lock and written with them.
    - the rest is queued as a check job, and the answer is the note as it is now.
  - **`stamp_of(version: Option<&str>) -> Expected`:** `None` is `Absent`.
    - A version is cut with `partition("-")`, and each part read with Python's `int()`: whitespace, a sign, single `_` between digits, and Unicode decimal digits.
    - A version that does not read is `Never`.

- [ ] **Step 1: The testing agent writes the tests.** It translates the sections and the file, with the worker from Tasks 14–16 where Python used it. It adds:
  - `a_version_truncated_to_two_seconds_still_conflicts_on_a_new_size`;
  - `a_case_only_rename_is_409_on_windows` (`#[cfg(windows)]`);
  - `a_folder_moved_into_itself_is_422`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test library_writing --test library_with_the_note_taker`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Run: `cargo test -p vt-api --test library_writing --test library_with_the_note_taker --test library_reading`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): writing, renaming and trashing notes, and checking answers`).

### Task 19: The `/v1/notebook` and `/v1/library` routes

**Files:**
- Create: `services/api/src/http/{notebook.rs,library.rs}`
- Modify: `services/api/src/{app.rs,container.rs,http/mod.rs,http/openapi.rs,http/body.rs,http/speech.rs}`. Milestone 2's `query_value` moves from `http/speech.rs` to `http/body.rs` and is extended there.
- Test:
  - `services/api/tests/notebook_api.rs`, translating `test_notebook_api.py`;
  - `services/api/tests/library_api.rs`, translating `test_library_api.py`;
  - `services/api/tests/contract.rs`, where the not-yet-ported list keeps only local mode's operations;
  - `services/api/tests/http_support/mod.rs`'s `fake_container()`, which gains the notebook and the library.

**Interfaces:**
- Consumes: Tasks 1, 13 and 17–18; the dispatcher's `TABLE`, `Body<T>` and the query reader (milestones 1 and 2).
- Produces:
  - **Routes.** They are registered after the learner routes and before the speech routes, as `main.py` includes the routers. The library routes come in `library.py`'s order:
    - `GET /tree`; `GET` and `PUT /file`;
    - `POST /folders` (201, body `null`); `POST /move`; `DELETE /entries?path=`;
    - `GET /search?q=`; `GET /dashboard`; `POST /check` (202).

    Then the notebook routes:
    - `GET` and `PUT /v1/notebook`;
    - `POST /requests` (202) and `DELETE /requests/{request_id}`;
    - `GET /folders?path=`.
  - **`TABLE` entries.** `GET` and `PUT` on `/v1/library/file`, and `GET` and `PUT` on `/v1/notebook`, are separate entries, each with its one method, as FastAPI registered two routes.
  - **Queries.** They are read as Starlette reads them: the raw query bytes as latin-1, then `parse_qsl` with blank values kept. `+` is a space, `%XX` decodes as UTF-8 (bad bytes as U+FFFD), and the last value wins. This is `query_value`, extended.
    - A missing required query (`path` of `/file` and `/entries`, `q` of `/search`) is 422 at `["query", <name>]`.
    - `GET /v1/notebook/folders`' `path` is optional: no `path` is `None`, and `path=` is `Some("")`.
  - **Errors**, as `_refused` and `http/notebook.py` map them:
    - `NotFound` and `UnknownRequest` are 404;
    - `Exists` and `Protected` are 409;
    - `Path`, `Folder(Unavailable)` (its message), `Folder(Outside)`, `InvalidFolder` and `NotListable` are 422;
    - `Conflict` is 409 with a `LibraryConflict` body;
    - `Storage` is 500.

    `Folder(Exists)` and `Folder(Missing)` reaching a route are 409 and 404 (ruling: Python answered 500 in those races).
  - **`Container`:** `notebook` becomes `Arc<NotebookService>`, which the WebSocket handler passes on as `Arc<dyn SessionNotebook>` (Task 20). `library: Arc<LibraryService>` is added.

- [ ] **Step 1: The testing agent writes the tests.** It translates the two files through the in-process server with real folders. Every answer is checked against the OpenAPI schemas by `contract.rs`'s helper.
  - `contract.rs` reaches every documented answer of the 14 routes. A learning folder placed under a regular file gives each route's 422.
  - It adds `a_folder_moved_into_itself_is_422` and `an_empty_path_query_lists_the_working_folder`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test notebook_api --test library_api --test contract`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the notebook and library routes`).

### Task 20: The wiring, the conversation's note, and the shutdown

**Files:**
- Modify: `services/api/src/{container.rs,server.rs}`, and the WebSocket handler (milestone 2)
- Test:
  - `services/api/tests/http_app.rs` additions, translating `test_app.py:118-583`;
  - `services/api/tests/ws_api.rs`, translating `test_ws_api.py:450-633` in full, in place of milestone 2's adapted versions;
  - `services/api/tests/lifeline_process.rs` additions.

**Interfaces:**
- Consumes: Tasks 11–19; `RunningApi`, `GRACEFUL_SHUTDOWN` and the lifeline (milestones 1 and 2).
- Produces:
  - **`build_container_with(settings, Overrides { folders: Option<FolderStoreFactory>, homes: Option<Arc<dyn Homes>>, cwd: Option<PathBuf> })`.** `build_container` calls it with the defaults. It wires as `container.py`'s `_notebook` does:
    - one gate (milestone 2's), one state lock and one cache, shared by the service, the worker and the library;
    - `SqlNotebookSettingsRepository`, `LocalFolderStore`, `LocalFolderBrowser` and `OsHomes`;
    - `default_folder` is `notes_dir` normalised by `config::python_path`, with `~` expanded, made absolute against `cwd`. An unknown `~user`, or no home at all, stops the start, as in Python, with `StartError::NotesDir(String)`, whose text is Python's "Could not determine home directory.".

    It then calls `notebook.start()` and keeps the returned `Running` in `Resources`, whose `Drop` aborts the worker and the recovery.
  - **The gate is counted once.** The WebSocket handler opens and closes the gate only through `SessionNotebook` (`NotebookService::conversation_opened` and `conversation_closed`), never through `container.gate` as well. Otherwise a conversation would be counted twice.
  - **`GateOnlyNotebook`** stays in the crate for the realtime tests, unwired (ruling).
  - **Shutdown.** `RunningApi::shutdown` runs these steps in order:
    1. The sessions close within `GRACEFUL_SHUTDOWN` (milestone 2). Their notes are written then.
    2. `notebook.close()` and `speech.close()` run concurrently. `speech.close()` is bounded by the same `WRITES_GRACE`, and the worker's writes in flight get it too.
    3. `drop(resources)`.

    The worst case is 12 + 5 s, under the lifeline's 20 s. A `RunningApi` dropped without `shutdown` drops `Resources`, which aborts the worker and the recovery.

- [ ] **Step 1: The testing agent writes the tests.**
  - **Translations:** the files above. The `~` and relative `VT_NOTES_DIR` cases of `test_app.py:129` build the container with `build_container_with` and a fake `homes` and `cwd`.
  - **WebSocket tests:**
    - the note is on disk before the 1000 close;
    - two conversations on one provider keep the note-taker off it until both end;
    - `one_conversation_counts_once_on_the_gate`: while it runs, `busy` is true; after it closes, it is false;
    - a hung folder does not hold up `session.ready`.
  - **Process tests:**
    - **A saved folder.** The binary runs with `VT_NOTES_DIR` and a fake provider. The test saves another folder with `PUT /v1/notebook`, holds a Notes call at the provider, opens a conversation with one turn, then closes stdin. Expected: close code 1012 on the client, the note in the saved folder with `notes: pending`, `VT_NOTES_DIR` empty, and exit 0 within 12 s.
    - **A restart** against that folder queues the note: the Notes request reaches the fake provider.
    - **The worst case.** A correction held past its grace, a Notes pass whose writes are held, and a speech download that will not stop. Expected: the process exits on its own, before the 20 s force exit.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --test http_app --test ws_api --test lifeline_process`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: GREEN.** Same command, then all of `cargo test -p vt-api`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`feat(api): the note-taker in the api, and a shutdown that lets it finish`).

### Task 21: The learning folder against real providers and the end-to-end flows, and CI

**Files:**
- Modify:
  - `apps/desktop/e2e/stack.ts`: `VT_E2E_API_BIN`, the testing agent's;
  - `justfile` (`test-containers`), and `.github/workflows/ci.yml` (the api-rs job's container step).
- Test:
  - `services/api/tests/containers_notebook_flow.rs`, translating `containers/test_notebook_flow.py`;
  - `services/api/tests/containers_library_check.rs`, translating `containers/test_library_check.py`;
  - `services/api/tests/containers_task_routing.rs` additions: the Notes task of `test_task_routing.py` (586, 601-602), which milestone 2 left out.

**Interfaces:**
- Consumes: Task 20; milestone 2's WireMock harness. If the harness lives inside `containers_task_routing.rs`, it moves to a shared `tests/containers_support/mod.rs`.
- Produces:
  - **The container tests** are `#[ignore = "needs Docker"]`. They use the same WireMock image, and read the stubs in place from `tests/containers/notebook_stubs/`.
  - **The api** runs through `server::start` with the providers at WireMock. The tests poll the folder and `GET /v1/notebook` with a bounded timeout, never a fixed sleep, and no assertion prints a key.
  - **CI:** the api-rs job's container step runs `--test containers_notebook_flow --test containers_library_check` beside `containers_task_routing`, on Ubuntu, on every run. `just test-containers` runs them too.
  - **The end-to-end flows.** When `VT_E2E_API_BIN` is set, `stack.ts` starts that binary in place of `uv run python -m vt_api`, with the same environment, working folder and log file. `learning-folder.spec.ts` and `library.spec.ts` run against `target/debug/vt-api` (they still read the folder with `folder_snapshot.py`).

- [ ] **Step 1: The testing agent writes the tests**, translating the three files, and adds `VT_E2E_API_BIN` to `stack.ts`.
- [ ] **Step 2: RED.** Run: `cargo test -p vt-api --locked --test containers_notebook_flow --test containers_library_check --test containers_task_routing -- --ignored`. Expected: FAIL.
- [ ] **Step 3: Implement** whatever the tests find missing, and the CI and justfile lines.
- [ ] **Step 4: GREEN.**
  - Run the same command, then `just check-api-rs && just test-api-rs`. Expected: PASS, with coverage ≥ 95 % of lines.
  - Then `cargo build -p vt-api && VT_E2E_API_BIN=$PWD/target/debug/vt-api pnpm --filter desktop e2e learning-folder.spec.ts library.spec.ts`. Expected: PASS.
- [ ] **Step 5: Audit, then commit** (`test(api): …`, `feat(api): …` for any fix, `ci(ci): the learning folder's container tests`).

## After the milestone

1. A final whole-branch review of milestone 3's range, by a fresh reviewer on the most capable model.
2. One fix pass.
3. The Execution record, appended here.
4. Milestone 4's plan: local mode. Its wiring hands the same notebook and library to the local container, and restores `VT_SPEECH_MODELS_DIR`'s check.
5. **For milestone 5's plan.** Two Python helpers outlive the Python api's tests and must be replaced before they are deleted:
   - `services/api/tests/folder_snapshot.py`: `learning-folder.spec.ts` reads the folder with it, through PyYAML.
   - `services/api/tests/v0003_db.py`: `stack.ts`'s upgrade flow seeds a revision-0003 database with it. With the Rust api, that flow becomes "a v0.2 file is moved aside".

   Milestone 5 also:
   - keeps `tests/containers/notebook_stubs/`;
   - makes `VT_E2E_API_BIN`'s binary the default;
   - writes the installers' `THIRD-PARTY-NOTICES.txt` for the Rust binary, with unsafe-libyaml's licence text and the libyaml MIT notice it carries.
