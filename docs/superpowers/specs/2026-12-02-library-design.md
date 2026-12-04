# The library: the learning folder inside the app

Status: approved on 2026-12-02 by delegation. The maintainer took the product decisions in conversation (marked *maintainer*), then said "continua por ahora con todo lo que recomiendes … te detienes solo al abrir el nuevo PR". The writer's calls are listed at the end. One pull request into `develop` from `feat/library` holds this document, the implementation and its tests.

This is project 3 of 3 toward the learning folder:
- Project 1 gave every AI task its own provider and model (PR #51).
- Project 2 saved every conversation and added the note-taking agent in the api (PR #53).
- Project 3, this document, shows the folder inside the app as a library.

## Why

The learning folder already fills itself:
- conversations land in `sessions/`;
- the agent keeps `progress.md`;
- the agent writes exercises and guides.

Today, though, the learner has to open the folder in Obsidian or a file manager to see any of it. The maintainer wants the folder inside the app, as an Obsidian-like library. Opening it a month from now should show three things:
- their progress;
- an index to their sessions, exercises and guides;
- the material itself, ready to read, edit and practise with.

## Decided by the maintainer (2026-12-02)

- **Editor.** A full Obsidian-like editor. A file opens in **reading mode** by default, and an **editing mode** is one switch away.
- **Layout A.** Three columns: the app menu, then a file tree with search on top, then the content. The content starts on the progress panel and the index, and a file opens in its place. On a phone, the tree goes into a drawer.
- **The panel as mocked.** It shows:
  - the streak;
  - conversations this week;
  - practice time;
  - the exercises score and what is left to do;
  - active goals;
  - frequent mistakes, with a link to their exercises;
  - recent files.

  A "Generate material" button sits on top.
- **In scope.**
  - The tree can create, rename and delete notes and folders.
  - Search covers names and content.
  - `[[links]]` between notes can be clicked.
- **Out of scope for now:** the graph view, backlinks, tabs and split view, tags, plugins.
- **Delegated:** "use what you recommend". So the writer chose:
  - a **"Check answers"** button on exercises;
  - a **folder browser served by the api** instead of a native picker.

## Goals

1. **A Library page** in the app's menu, between Practice and Settings, in layout A.
2. **A progress panel and index** as the library's first screen, computed from the folder alone. Nothing is stored in the database.
3. **A file tree** of the folder's notes and folders. It can create, rename and delete entries; deleting moves the entry to `.trash/`, never erases it.
4. **Search** by name and by content.
5. **Reading mode.** Obsidian-flavoured Markdown, rendered safely:
   - properties;
   - callouts, including the folded exercise solutions;
   - GFM;
   - `[[links]]`.
6. **Editing mode.** A CodeMirror editor with Obsidian-style live preview. It saves on its own, and it never overwrites a change it did not see.
7. **Exercises you can do in reading mode.** Each blank is a field. "Check answers" checks them now: exact answers at once, and the rest through the Notes model in the background.
8. **"Generate material"**, a dialog on the panel that calls the existing material request.
9. **A folder browser** in Settings → Learning. "Browse…" lists folders on the machine that runs the api, so it works from the desktop, the browser, a phone and Docker alike.
10. **Faster reads.** A cache of note reads, keyed by each file's stamp, so the panel, the tree, search and the tutor's memory do not re-read unchanged files.
11. **Tests at every layer** ship in this pull request, under the same roles as projects 1 and 2 (see "How it gets built").

## Non-goals

These were set aside by the maintainer:
- the graph view;
- the backlinks panel;
- tabs and split view;
- tags;
- plugins.

These are the writer's calls:
- Moving files between folders (drag and drop, or a "Move to…" dialog). Rename stays within the same folder.
- Updating links when a file is renamed.
- Images and attachments. Non-Markdown files are not listed, and `![[embeds]]` show as plain links.
- Editing properties through a form. In editing mode the front matter is raw YAML.
- Code highlighting per language inside fenced blocks.
- Weak phonemes on the panel. They need pronunciation scoring, which is phase 2 of the roadmap.
- Real-time co-editing, and offline editing without the api.
- Interactive goals on the panel. Goals there are read-only and link to `progress.md`.

## Anti-goals

The work fails, even if it technically runs, if any of these happens:
- **Text the learner typed is lost.** That includes an autosave that fails silently, or leaving a note with unsaved changes without being told.
- **A stale editor overwrites a newer file.** That newer file could be the note-taker's completed note, a verdict, or an edit made in Obsidian. Every write carries the version it was based on.
- **Note content runs code.** Notes include model output, so it is untrusted. No script, no `javascript:` link and no event-handler attribute may survive rendering.
- **The library makes conversations slower.** No heavy scan happens at a conversation's start; the cache handles that.
- **Something outside the folder can be read or written through the library api.** This includes `.tutor/state.json` and any dot-folder.
- **A deletion cannot be undone.** Everything deleted goes to `.trash/` in the folder, as Obsidian does.
- **The library only works on the desktop.** It must work in the browser and on a phone too.

## Constraints

- **Files go through the api.** The UI runs in Tauri, in the browser and on phones, and the api may run in Docker or on another machine. So the UI never touches the folder directly.
- **The front-end stack stays as it is:**
  - React 19;
  - TanStack Router and Query;
  - Tailwind v4 with the "Pasaporte" design system (`apps/desktop/DESIGN.md`);
  - Radix primitives;
  - lucide icons;
  - Motion.

  The look follows DESIGN.md in light and dark, with WCAG AA contrast and `prefers-reduced-motion` respected.
- **New libraries** must be pinned at versions at least two weeks old:
  - `react-markdown`, `remark-gfm`, `rehype-sanitize`, and whatever these need;
  - CodeMirror 6 (`@codemirror/state`, `view`, `commands`, `language`, `lang-markdown`, `search`, plus `@lezer/highlight`).

  The editor loads only on a note's page, in its own code chunk.
- **Coverage stays at or above 97 %** in every language, and the UI tests find elements by role, label and text.
- **Project 2's guarantees still hold:**
  - atomic writes;
  - writes guarded by stamp;
  - path checks that refuse anything leaving the folder;
  - the note-taker's shared `state.json` lock;
  - the agent never recreating what the learner deleted.

## Approaches

**How files reach the UI.**
1. **Through the api** (chosen). New `/v1/library` routes reuse `LocalFolderStore`, which already refuses paths outside the folder and writes atomically. This works wherever the api runs.
2. Tauri's file-system plugin on the desktop and the api elsewhere. That gives two code paths and two sets of rules. It also breaks when the api runs in Docker, because the folder lives inside the container.

**Editing mode.**
1. **CodeMirror 6 with live preview** (chosen). CodeMirror edits the text itself, so the file is byte-for-byte what the learner typed: front matter, callouts and spacing all survive. Live preview is a set of decorations that hide Markdown marks on lines the cursor is not on. This is how Obsidian's own editor is built.
2. CodeMirror in source mode only: syntax colours, no hidden marks. It is simpler, but further from "like Obsidian".
3. A WYSIWYG editor (ProseMirror, TipTap or Milkdown). It rewrites the Markdown on save, normalising spacing, lists and unknown syntax. That would mangle the agent's front matter and the exercise callouts and break the round-trip, so it is rejected.

**Reading mode.**
1. **`react-markdown` with `remark-gfm` and `rehype-sanitize`** (chosen), plus small local plugins for callouts, `[[links]]`, blanks and verdict lines. No raw HTML is rendered (`rehype-raw` is not used), and `rehype-sanitize` is the second line of defence. The architecture already names `rehype-sanitize`.
2. Rendering HTML in the api. This puts presentation in the api and makes interactive blanks harder.

**Opening exercises.**
1. **A "Check answers" button** (chosen). Exact matches are graded at once, the rest by the Notes model when it is free. It is cheap, and the learner decides when.
2. Checking automatically after each pause in typing. This costs a model call on every pause.
3. Checking only after the next conversation, as today. The library would then show no results.

**Picking the folder.**
1. **A folder browser served by the api** (chosen). It is correct everywhere, because the api shows its own machine's folders, which are the ones it can write.
2. A native picker in Tauri. It picks paths on the device, which are wrong under Docker, on a phone, or with a remote api.

## Design

### Navigation and routes

- **Menu.** "Library" joins the app menu and the phone's tab bar, with a book icon. The order is Home, Practice, Library, Settings.
- **Routes:**
  - `#/library` is the panel and index;
  - `#/library/<path>` is a file, for example `#/library/sessions/2026-12-02-1532.md`, so the back button and reloads work;
  - an unknown path shows "This note does not exist" with a way back to the panel.
- **Width.** The library uses the whole width beside the menu. The other pages keep their 5xl column.
- **From `md` up:**
  - the tree column is about 16rem, with the search field on top;
  - the content takes the rest, with a comfortable reading width for notes.
- **Below `md`:**
  - a "Files" button in the library's header opens the tree as a drawer;
  - choosing a file closes it.

### The tree

- **What it shows.** Folders and `.md` files of the folder in use. Entries starting with a dot (`.tutor`, `.obsidian`, `.trash`, `.git`) are hidden, and so are other file types.
- **Order:**
  - folders come first, then files, case-insensitive A→Z;
  - files directly in `sessions/` go newest first, since their names are dates.
- **Interaction:**
  - it follows the WAI-ARIA tree pattern: arrow keys, Home and End, Enter opens, Right and Left expand and collapse;
  - the open file is highlighted and its folders expanded;
  - which folders are expanded is remembered on the device.
- **Creating.** "New note" and "New folder" sit on top of the tree. They create in the folder of the selection (the open file's folder, or the root). The new entry's name is edited in place.
  - **A new note** is `<name>.md`, created empty. It opens in editing mode.
  - **Names** have no `/`, `\`, NUL or leading dot and are at most 120 characters. `.md` is added if missing. A name that already exists is refused with a message.
- **Renaming and deleting.** These are on each entry's menu: a "⋯" button shown on hover or focus, the context menu and long-press.
  - **Rename** is edited in place and stays within the same folder.
  - **Delete** asks first: "Move «name» to the trash? It goes to .trash in your learning folder." It then moves the entry to `.trash/<its path>`, adding ` 2`, ` 3`… before the extension if that path is taken.
- **The note-taker's fixed places are protected.** The agent finds its material by fixed paths:
  - session notes directly in `sessions/`;
  - exercises at `exercises/<key>.md`;
  - goals in `progress.md`, recreated when missing.

  Renaming any of these would make the agent lose track of them and write duplicates. So:
  - **The folders `sessions/`, `exercises/` and `guides/`** cannot be renamed or deleted.
  - **`progress.md`** cannot be renamed or deleted.
  - **Files in `exercises/`** cannot be renamed, because their names are the mistake keys. They can be deleted, and the agent then never remakes them on its own.
  - **Everything else** can be renamed and deleted. That covers session notes within `sessions/`, guides and their category folders, and the learner's own notes and folders.

  The menu shows these actions disabled, with the reason ("The note-taker keeps this here"). The api refuses them too, with 409.
- **Keeping up to date.** The tree is read again when the library opens, when the window regains focus, and every 10 s while the library is open. Listing touches no file content, so it is cheap.

### Search

- **Where.** The field sits above the tree. Results replace the tree while it holds text, and Esc clears it. Ctrl/Cmd+K focuses it.
- **Matching.** Searching starts at 2 characters, after a short pause. It ignores case and accents and matches substrings.
- **Results:**
  - name matches come first, then content matches;
  - each result shows the note's title, its path and up to 2 snippets of about 120 characters around the match, with the match marked;
  - there are at most 50 results;
  - Enter opens the first result.

### The panel and index

The panel is the library's first screen. All its figures are computed by the api from the folder, in its local time:
- **Header.** The label "Your notebook", the title "Progress", and the **Generate material** button.
- **Streak.** Consecutive days with at least one session note. The day comes from the session's `started`, in its own offset.
  - The streak stays alive if the last session was today or yesterday.
  - If it was yesterday, a hint says "Practise today to keep it".
  - Zero shows "Start one today".
- **This week.** The number of sessions started since Monday 00:00, local time.
- **Practice time.** The sum of `ended − started` for this week's sessions, in minutes. A note without a readable `ended` counts as 0. It is labelled "practice time", not "speaking time", because only the start and end are known.
- **Exercises:**
  - the percentage right among judged items, from `state.json`;
  - the number of items still to do, meaning items without a verdict in files that still exist;
  - "No exercises yet" when there are none.
- **Active goals.** Up to 5 active goals from `progress.md`, with "All goals →" opening `progress.md`. When `progress.md` is broken, the panel shows the reason and a link to open it.
- **Frequent mistakes.** The top 5 keys by number of sessions (project 2's key counts), each with its label and "N conversations".
  - **"Exercises →"** opens `exercises/<key>.md` when it exists.
  - Otherwise it sends a material request, "Exercises on <label>". The button then reads "Requested".
- **Recent.** The 8 most recently modified notes, `progress.md` excluded. Each shows a type icon (session, exercises, guide, note), its title and a relative date.
- **Note-taker status.** When there is work in progress, one line says "The note-taker is working on 2 notes and 1 request". When something failed, it says "1 request failed: see Settings". This line comes from `GET /v1/notebook`.
- **Empty folder.** "Your notebook is empty. Practise a conversation and its note will appear here", with a link to Practice.
- **Refresh.** The panel refreshes when the library opens and every 5 s while the note-taker has pending work.

### A note: reading mode

**Header**
- the folder path as breadcrumbs;
- the **title**, which is the front matter's `title`, else the first `# heading`, else the file name;
- a segmented control, **Reading | Editing**;
- the entry's "⋯" menu, with Rename and Delete.

Every file opens in reading mode.

**Properties.** The front matter is shown as a compact list of keys and values, as in Obsidian's Properties:
- lists show as chips;
- nested values show as text;
- front matter that cannot be read shows "Properties cannot be read: <reason>" above the body.

**Body.** It is CommonMark plus GFM (tables, task lists, strikethrough, autolinks), with these extras:
- **Callouts:** `> [!type] Title`, plus `-` (folded) or `+` (open) for foldable ones.
  - Foldable callouts are disclosure widgets.
  - The types note, tip, success, warning, danger/error, question, example and quote map to the design's inks.
  - An unknown type renders as note.
- **`[[target]]`, `[[target|alias]]` and `[[target#heading]]`** resolve as Obsidian does: by file name without `.md`, ignoring case, and the shortest path wins.
  - Clicking one opens the note and scrolls to the heading if there is one.
  - An unresolved link looks muted. Clicking it creates `<target>.md` at the folder's root and opens it in editing mode.
- **Other links:**
  - relative Markdown links to `.md` files open in the library;
  - `http(s)` links open outside the app (a new browser tab, or the system browser in the desktop app);
  - anything else is shown as text.
- **Task checkboxes** can be ticked, which changes `[ ]` to `[x]` and back in the file.
- **No raw HTML.** HTML in a note shows as text.

**Keeping up to date.** The file is read again when the window regains focus. It is also read every 5 s while a session note's notes are pending or a check is running.

### Exercises in reading mode

These apply to the agent's exercise files: the files in `exercises/` whose items `state.json` records.
- **Blanks.**
  - Each `____` in a **recorded** item becomes a text field labelled "Answer to item N". A recorded item is one in the agent's `items`; the UI matches it by its `## Set N` section and item number. Only recorded items can be checked, because checking needs the item's prompt and accepted answers.
  - A `____` anywhere else stays text: in a note the learner wrote, or an item whose record was lost when `state.json` was rebuilt. It can be filled in editing mode.
  - Enter, or leaving the field, writes the answer into that line in place of the blank. The write carries the version, like any other edit.
  - An item already answered shows the answer as text; to change it, use editing mode.
- **Verdicts.**
  - A verdict line `✓` is shown as "Right", in green.
  - A line `✗ expected: why` is shown in red, with the expected answer and the reason.
  - The solutions stay folded.
- **"Check answers (N)"** is shown on exercise files. N counts the items that are filled but not yet judged, and the button is disabled at 0. Pressing it does two things:
  - **Exact answers right away.** The api grades exact matches (the same rule as project 2: case, spacing and final punctuation ignored) and writes them at once.
  - **The rest in the background.** The others go to the note-taker as a **check job**: one Notes call with only the items, same gate and same budgets. The verdicts are written when it answers.

  While a check is pending the view shows "Checking…". If the check fails, it shows "Could not check: <reason>".
- **A verdict is never written twice.** An item whose next line is already a verdict counts as judged, whoever wrote it. A check job and a Notes pass may then run near each other without duplicating lines.

### A note: editing mode

- **The editor.** CodeMirror 6 with Markdown and GFM, in the design's fonts and colours.
- **Live preview.** On lines the cursor is not on:
  - `#` heading marks are hidden and the heading keeps its size;
  - emphasis, strikethrough and inline-code marks are hidden;
  - `[text](url)` shows only the text, as a link;
  - `[[target]]` shows as a link;
  - `- [ ]` becomes a checkbox that can be ticked;
  - `---` horizontal rules become a line;
  - blockquote and callout marks are dimmed.

  The front matter stays raw YAML in a muted block. Tables and code blocks stay as source.
- **Keys:**
  - Ctrl/Cmd+E switches between reading and editing, as in Obsidian;
  - Ctrl/Cmd+S saves now;
  - Ctrl/Cmd+F opens find and replace;
  - undo and redo;
  - Enter continues a list, and Tab and Shift+Tab indent it.
- **Saving.** The note saves on its own 1 s after the last keystroke. It also saves at once when the mode switches, when another file opens, when leaving the library, and when the window is hidden or loses focus.
  - The header shows "Saved", "Saving…", "Unsaved changes" or "Not saved: <reason>".
  - The status is announced politely.
- **Conflict.** If the file changed since the editor loaded it, a banner says: "This note changed outside the editor (the note-taker or another app)." It offers:
  - **Keep my version**, which writes the editor's text over the new version;
  - **Use the other version**, which asks first and then drops the editor's text and loads the file.

  Autosave pauses while a conflict is open. Nothing is ever merged silently.
- **The file was deleted elsewhere.** The banner offers **Save it again**, which creates it, or **Close**.
- **Leaving with unsaved changes.** The pending save is flushed first. If it fails, the app asks "Leave without saving?".

### Generate material

The button on the panel opens a dialog:
- the question "What would you like?";
- a text area of at most 500 characters, with a counter and an example such as "Exercises on phrasal verbs with get";
- a **Send** button.

Send calls `POST /v1/notebook/requests` (project 2), closes the dialog and announces "Requested. The note-taker will make it when it is free." The status line on the panel shows it while pending. Failed requests stay in Settings, as today.

### The folder browser (Settings → Learning)

"Browse…" sits beside the folder field and opens a dialog:
- **The heading** reads "Folders on the computer that runs the api".
- **Navigation** is the current path as breadcrumbs, an **Up** button and the subfolders, sorted. Dot-folders are hidden, and the list holds at most 500.
- **Choosing.** **Use this folder** puts the path in the field. Nothing is saved until **Save**, as today.
- **Where it starts:**
  - the path in the field, if it is a readable folder;
  - else the folder in use;
  - else the api user's home.
- **A folder that cannot be read** shows its reason and keeps the dialog usable.

### API

The new contracts go in `vt_contracts/library.py`. Every route works on the folder in use: the saved one, else `VT_NOTES_DIR`.

**Paths**
- A path is relative and POSIX. It may not contain `..`, an absolute path, a NUL character, or any segment starting with `.`. Breaking these rules gives a 422.
- Files that are created or written must end in `.md`.
- `.tutor/`, `.trash/` and every other dot-path are unreachable.

**Versions.** Each file carries a **version**: an opaque string built from its stamp (`mtime_ns` and `size`). Any change to the file changes it.

**Routes**

| Route | What it does |
|---|---|
| `GET /v1/library/tree` | Every folder and `.md` file: `{path, kind: "file" \| "folder", modified, protected: {rename, delete}}`, as a flat list. |
| `GET /v1/library/file?path=` | `LibraryFile`: `path`, `text`, `version`, `title`, `kind` (`session` \| `exercises` \| `guide` \| `progress` \| `note`), `properties` (a JSON object or `null`), `properties_error`, `items` (the recorded exercise items of this file: `[{id, set, number, verdict}]`), `checkable` (an integer: the recorded items that are filled and not yet judged), `checking`, `check_error`, `notes_pending`, `protected` (`{rename, delete}`: whether each is refused, see "The tree"). A missing file gives 404. |
| `PUT /v1/library/file` | Body `{path, text, version}`, where `version: null` means "create, only if absent". 200 with the new `LibraryFile`. **409** `LibraryConflict {current: LibraryFile \| null}` when the version no longer matches (`null`: the file is gone). |
| `POST /v1/library/folders` | Body `{path}`. 201, or 409 if the folder exists. |
| `POST /v1/library/move` | Body `{from, to}`, within the same folder. 200 `{path}`. 404 if the source is missing, 409 if the target exists. |
| `DELETE /v1/library/entries?path=` | Moves the entry to `.trash/`. 200 `{trashed_to}`, or 404. |
| `GET /v1/library/search?q=` | `{results: [{path, title, name_match, snippets: [{text, start, end}]}]}`, where `start` and `end` mark the match inside `text`. |
| `GET /v1/library/dashboard` | The figures above: `streak_days`, `practised_today`, `week_sessions`, `week_minutes`, `exercises {judged, right, to_do}`, `goals [{id, title}]` (or `goals_error`), `mistakes [{key, label, sessions, exercises_path}]`, `recent [{path, kind, title, modified}]`. |
| `POST /v1/library/check` | Body `{path}`. Grades exact matches, queues the rest, and answers 202 with the `LibraryFile`. |
| `GET /v1/notebook/folders?path=` | `{path, parent, folders: [name]}` for the folder browser. An absent `path` means the starting point above. A folder that cannot be read gives 422. |

**Errors.** A folder that cannot be read or written gives 422 with `detail`, as the notebook routes already do.

**Concurrency and the agent's records**
- **The editor and the agent.** Writes from the editor are stamp-guarded against the agent's writes and against other apps.
- **Moving files the agent made.** The only agent-made files that can move are guides, since exercises stay put (see "The tree"). Moving a guide, or a guide category folder by prefix, rewrites its `created` records in `state.json` under the shared lock, so it does not count as deleted.
- **Protected places.** Moves and deletes of the protected places answer 409 with the reason.
- **Moving a pending session.** Moving a pending session note within `sessions/` queues its Notes pass again under the new name.
- **Deleting.** Deleting, which means moving to `.trash/`, is the same as deleting by hand: the agent's reconciliation records it, and the file is never recreated.

**The read cache.**
- **Scanning.** A `scan(directory, recursive)` on the folder store returns paths with their stamps in one walk.
- **The cache.** A shared cache keyed by folder, path and stamp keeps file texts and parsed session metadata. Only changed files are read again, and entries that disappear from a scan are dropped.
- **Who uses it.** The tree, the panel, search, the tutor's memory, the Settings status and the note-taker's listings.
- **Target.** A warm panel or Settings status at 1000 notes needs only `stat` calls (under ~50 ms on a local disk).

### The note-taker: check jobs

- **`enqueue_check(root, path)`** adds a check job. It is deduplicated like the other jobs.
- **The job.** It reads the file's filled, unjudged items and asks the Notes task with a short check prompt: the same verdict shape as the Notes answer, and the same lenient parsing with one retry. It then writes verdicts with the same "still the answer judged" rule and updates `state.json`.
- **Failure.** A failure is remembered per path, as `check_error`, until that path's next check, and it also sets `last_error`.
- **What the file view reads.** The worker exposes which paths have a check queued or running.

### Security and privacy

- **Untrusted content.**
  - Rendering ignores raw HTML and sanitises the rest.
  - Links are limited to `http`, `https`, `mailto` and in-library targets.
  - The blank fields and the callout widgets are produced by the app's own plugins, never by HTML in the note.
- **The folder browser** lists folder names only (no files) that the api's user can read. The api has no login and is meant for trusted networks (already documented). `docs/configuration.md` says that the browser exposes folder names to whoever can reach the api.
- **No new data in the database.** The panel's figures are computed, never stored.

## How it gets built: roles and tests

The maintainer's standing rule, as in projects 1 and 2: **the implementer writes only implementation code; a separate testing agent writes only tests and audits the work.**
- The implementer never creates or edits a test.
- The testing agent never edits implementation code.
- For each plan task, the testing agent first writes the failing tests (red), and the implementer makes them pass (green). The testing agent then audits the result and adds deeper tests: edge cases, regressions, the anti-goals.

**Test layers**
- **Unit (pytest):**
  - the panel's figures: streak across midnight and offsets, the week starting Monday, a missing `ended`;
  - search: folding, snippets, ordering, the cap;
  - path rules;
  - trash naming;
  - record rewrites on a move;
  - verdicts never written twice;
  - the cache: a changed stamp is read again, a vanished file is dropped;
  - adapter operations: scan, move, trash, create folder, list folders; links leading out; dot-paths refused;
  - the check job: gate, exact against model verdicts, failure, no duplicates;
  - every route's status codes.
- **Integration with testcontainers:** the check flow through the real api against WireMock, on both the OpenAI and the Anthropic protocol.
- **UI (Vitest):**
  - the renderer: callouts folding; links resolved and unresolved; `<script>` and `javascript:` neutralised; blanks mapped to the right source offset, also with emoji or other astral characters before them;
  - the tree: keyboard, create, rename, delete;
  - search;
  - the panel: data, empty and broken-progress states;
  - the editor: autosave timing, the conflict banner, Ctrl+E;
  - Generate material;
  - the folder browser;
  - the menu entry.
- **End to end (Playwright, real api and WireMock):**
  1. The panel shows the figures of a seeded folder.
  2. Opening a session, editing it, waiting for the autosave and reloading shows the change.
  3. A file changed on disk while editing shows the banner, and "Keep my version" wins.
  4. Filling a blank and pressing Check answers gives an exact ✓ at once and a model ✗ from WireMock.
  5. A note is created, renamed and deleted, and ends up in `.trash/`.
  6. Search finds a word in a note's body.
  7. A `[[link]]` opens its target.
  8. Generate material makes the file appear (WireMock material stubs).
  9. The folder browser picks a folder.
  10. At phone width, the tree drawer works.
- **Docs.**
  - `docs/architecture.md` gets ADR 15: the library goes through the api, CodeMirror with live preview, react-markdown sanitised, `.trash`, the read cache.
  - `docs/configuration.md` gets the folder browser note.
  - The roadmap ticks the library.
  - `PRODUCT.md` and the README mention the library.

## Left to the builder

- Exact copy beyond the strings above, and the icons.
- The CodeMirror theme details, which callout type gets which ink, and the tree's indentation.
- Debounce timings within the ranges given.
- How the shell lets the library opt out of the 5xl column.
- How external links open in the desktop app. The opener plugin is fine, limited to `http(s)` with the least-privilege capability.
- The split of the read cache between `scan` and its users, as long as the target holds.

## Calls made while writing this up

The maintainer delegated these ("lo que recomiendes"):
- **Check answers** is a button. Exact matches are graded at once and the rest by the Notes model in the background.
- **A folder browser served by the api** replaces the native picker.
- **The figures:**
  - practice time covers this week and is labelled "practice time";
  - the streak counts calendar days by the session's own offset;
  - exercises come from `state.json`;
  - recent files are ordered by modification time, `progress.md` excluded.
- **Delete moves to `.trash/`**, as Obsidian does, and nothing is erased.
- **Rename stays within the same folder.** Moving and link updates are out.
- **Files are listed by name** in the tree, as Obsidian does. Titles appear in the index, search and the note header.
- **`sessions/` sorts newest first.**
- **Unresolved `[[links]]` create the note at the root** when clicked, as Obsidian does by default.
- **Task checkboxes can be ticked in reading mode.**
- **Raw HTML in notes is shown as text.**
- **Front matter is edited as raw YAML** in editing mode.
- **Autosave** runs 1 s after typing stops, and conflicts are always asked about.
- **Ctrl/Cmd+E** switches modes and **Ctrl/Cmd+K** goes to search.
- **The tree and search use dedicated routes**, not the notebook's.

Settled after the builder check (a fresh reviewer read this document and asked two questions):
- **The agent's fixed places are protected.** `sessions/`, `exercises/`, `guides/` and `progress.md` cannot be renamed or deleted, and exercise files cannot be renamed. The alternatives:
  - letting the agent recreate its layout would leave duplicates;
  - making the agent follow renames would need its own design.
- **Only recorded items become fields and get checked.** Checking needs the accepted answers. A blank the agent did not write stays text, and editing mode can fill it.
