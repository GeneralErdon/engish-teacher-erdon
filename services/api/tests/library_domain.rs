//! The library's rules (`vt_api::domain::library`): the paths it may reach, new names, the
//! note-taker's protected places and trash names; a note's version, kind and title; search by
//! name and content; the panel's figures; and the note-taker's records after a move. As the Python
//! api has them (`services/api/src/vt_api/domain/library/{paths,notes,search,dashboard,
//! records}.py`).
//!
//! The first tests translate `tests/unit/test_library_paths.py`, `test_library_notes.py`,
//! `test_library_search.py`, `test_library_dashboard.py` and `test_library_records.py`, and keep
//! their names. Pytest's parametrized cases become loops; a `PurePosixPath` is a `RelPath`; a
//! front matter mapping is a `Meta`; `moved` answers `None` where Python returned the state it was
//! given. `test_snippets_are_as_wide_as_asked` is left out: `search` takes Python's defaults
//! (50 hits, 2 snippets of 120 characters), not other ones. The dashboard's notes are read with
//! the local zone at UTC-3, as Python's tests set `TZ=ART3`.
//!
//! The rest compare with `tests/golden/library.json`, recorded by
//! `tests/golden/record_library.py`:
//! - `library_path` and `note_name` over hostile names: control characters, backslashes, `..`,
//!   dots, blank parts, quotes (`repr` then chooses `"`), characters `repr` escapes, and 1024 and
//!   1025 characters of one, two and four bytes: the path, or the message exactly;
//! - `protection` and `trash_target`, a name ending in a dot among them (Python 3.14's suffix);
//! - `note_kind` and `note_title`, a title after each line break `str.splitlines` knows (Review
//!   Focus 5);
//! - `fold`, and `search` over notes in NFC and NFD, with `ß`, ligatures, emoji, combining marks,
//!   Korean, Greek, Cherokee, fullwidth letters, matches at the start, at the end and twice in one
//!   snippet; the same search given the folded texts answers the same;
//! - Review Focus 3: notes started near midnight in several offsets, each counted on its own
//!   `started` day by the streak and the week.
//!
//! The audit's tests close the file: a session's seconds truncated as Python's float
//! `total_seconds()` gives them, and a long repetitive query searched in linear time.

mod scaling_support;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value as Json;
use vt_api::domain::library::dashboard::{exercise_stats, streak, week_figures};
use vt_api::domain::library::notes::{note_kind, note_title, version_of};
use vt_api::domain::library::paths::{
    LibraryPathError, NAME_MAX, NOTE_SUFFIX, PATH_MAX, PROTECTED_REASON, TRASH_DIR, library_path,
    note_name, protection, trash_target,
};
use vt_api::domain::library::records::moved;
use vt_api::domain::library::search::{Hit, fold, search};
use vt_api::domain::notebook::frontmatter::{Meta, split_front_matter};
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::session::{NoteStatus, SessionMeta, read_session_meta};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, FailedRequest, MaterialKind, NotebookState, QueuedRequest,
    RequestSource,
};
use vt_api::pydatetime::{LocalZone, local_zone};
use vt_api::pyyaml::Value;
use vt_contracts::library::{EntryKind, LIBRARY_PATH_MAX, NoteKind, Verdict};

const GOLDEN_TEXT: &str = include_str!("golden/library.json");

const FILE: EntryKind = EntryKind::File;
const FOLDER: EntryKind = EntryKind::Folder;

fn path(text: &str) -> RelPath {
    RelPath::new(text)
}

/// `library_path(raw, note)` as its text, or the refusal's message.
fn read_path(raw: &str, note: bool) -> Result<String, String> {
    library_path(raw, note)
        .map(|read| read.as_str().to_owned())
        .map_err(|LibraryPathError(message)| message)
}

fn taken(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

// ---------------------------------------------------------------- test_library_paths.py

/// Ten 99-character folders, then a 24-character file name: 1024 characters.
fn longest_path() -> String {
    format!(
        "{}{}.md",
        format!("{}/", "a".repeat(99)).repeat(10),
        "b".repeat(21)
    )
}

#[test]
fn test_the_limits_and_the_reason_are_fixed() {
    assert_eq!(PROTECTED_REASON, "The note-taker keeps this here.");
    assert_eq!(NAME_MAX, 120);
    assert_eq!(PATH_MAX, 1024);
    assert_eq!(TRASH_DIR, ".trash");
    assert_eq!(NOTE_SUFFIX, ".md");
}

#[test]
fn test_library_path_accepts_names_people_write() {
    for raw in [
        "notes/a b.md",
        "Guía #2 100%?.md",
        "sessions",
        "guides/Guía de entrevistas",
    ] {
        assert_eq!(read_path(raw, false), Ok(raw.to_owned()));
    }
}

#[test]
fn test_library_path_accepts_1024_characters() {
    let longest = longest_path();
    assert_eq!(longest.chars().count(), 1024);
    assert_eq!(read_path(&longest, true), Ok(longest.clone()));
}

#[test]
fn test_library_path_refuses_what_leaves_the_folder_or_hides() {
    let too_long = format!("{}x.md", &longest_path()[..1021]);
    let raws = [
        "",
        "/a.md",
        "a/../b.md",
        ".tutor/state.json",
        "a/.hidden/b.md",
        "a\\b.md",
        "a\x00.md",
        "a//b.md",
        too_long.as_str(),
    ];
    for raw in raws {
        let refused = read_path(raw, false).expect_err(raw);
        assert_ne!(refused, "", "{raw:?}");
    }
}

#[test]
fn test_a_1025_character_path_is_one_too_many() {
    let too_long = format!("{}x.md", &longest_path()[..1021]);
    assert_eq!(too_long.chars().count(), 1025);
}

#[test]
fn test_a_note_path_ends_in_md() {
    assert_eq!(read_path("notes/a.md", true), Ok("notes/a.md".to_owned()));
    assert!(read_path("a.txt", true).is_err());
    assert!(read_path("notes", true).is_err());
}

#[test]
fn test_note_name_trims_and_adds_md() {
    let cases = [
        (" Plan ".to_owned(), "Plan.md".to_owned()),
        ("x.md".to_owned(), "x.md".to_owned()),
        ("Guía #2 100%?".to_owned(), "Guía #2 100%?.md".to_owned()),
        (
            format!("{}.md", "a".repeat(117)),
            format!("{}.md", "a".repeat(117)),
        ),
    ];
    for (name, result) in cases {
        assert_eq!(note_name(&name).map_err(|error| error.0), Ok(result));
    }
}

#[test]
fn test_note_name_refuses_what_is_not_one_name() {
    let long = "a".repeat(121);
    for name in ["a/b", ".x", "", "   ", "a\\b", "a\x00b", long.as_str()] {
        let refused = note_name(name).expect_err(name);
        assert_ne!(refused.0, "", "{name:?}");
    }
}

#[test]
fn test_protection() {
    let reason = Some(PROTECTED_REASON);
    let cases = [
        ("sessions", FOLDER, (reason, reason)),
        ("exercises", FOLDER, (reason, reason)),
        ("guides", FOLDER, (reason, reason)),
        ("progress.md", FILE, (reason, reason)),
        ("exercises/past-simple.md", FILE, (reason, None)),
        ("sessions/2026-12-02-1532.md", FILE, (None, None)),
        ("guides/x", FOLDER, (None, None)),
        ("guides/x/talking-about-work.md", FILE, (None, None)),
        ("notes/a.md", FILE, (None, None)),
        ("notes", FOLDER, (None, None)),
        ("sessions/x", FOLDER, (None, None)),
    ];
    for (raw, kind, expected) in cases {
        assert_eq!(protection(&path(raw), kind), expected, "{raw} {kind:?}");
    }
}

#[test]
fn test_trash_target_keeps_the_entrys_path() {
    assert_eq!(
        trash_target(&path("a/b.md"), FILE, &HashSet::new()),
        path(".trash/a/b.md")
    );
    assert_eq!(
        trash_target(&path("a/c"), FOLDER, &HashSet::new()),
        path(".trash/a/c")
    );
}

#[test]
fn test_trash_target_numbers_a_taken_file_before_its_extension() {
    let mut used = taken(&[".trash/a/b.md"]);
    assert_eq!(
        trash_target(&path("a/b.md"), FILE, &used),
        path(".trash/a/b 2.md")
    );
    used.insert(".trash/a/b 2.md".to_owned());
    assert_eq!(
        trash_target(&path("a/b.md"), FILE, &used),
        path(".trash/a/b 3.md")
    );
}

#[test]
fn test_trash_target_numbers_a_taken_folder_at_the_end() {
    assert_eq!(
        trash_target(&path("a/c"), FOLDER, &taken(&[".trash/a/c"])),
        path(".trash/a/c 2")
    );
    assert_eq!(
        trash_target(&path("a/v1.2"), FOLDER, &taken(&[".trash/a/v1.2"])),
        path(".trash/a/v1.2 2")
    );
}

#[test]
fn test_library_path_refuses_what_a_path_object_would_normalise() {
    for raw in [
        "a/",
        "notes/a.md/",
        "./a.md",
        "a/./b.md",
        ".",
        "..",
        "/",
        "//a.md",
        "a/..",
        "...",
        "notes/.md",
        ".trash/notes/a.md",
        "notes/.obsidian",
        "a\\..\\b.md",
    ] {
        assert!(read_path(raw, false).is_err(), "{raw:?} is read");
    }
}

#[test]
fn test_library_path_accepts_dots_and_signs_inside_names() {
    for raw in [
        "notes/a..b.md",
        "notes/v1.2/a.b.md",
        "notes/a.md.md",
        "%2e%2e/a.md",
        "notes/~/$HOME.md",
        "notes/a b/c d.md",
    ] {
        // Each ends in `.md`: Python's test reads it as a note when it does.
        assert_eq!(read_path(raw, true), Ok(raw.to_owned()), "{raw:?}");
    }
}

#[test]
fn test_library_path_keeps_a_name_as_it_is_written() {
    let decomposed = "notes/Gui\u{301}a.md";
    assert_eq!(read_path(decomposed, true), Ok(decomposed.to_owned()));
    assert_ne!(read_path(decomposed, true), Ok("notes/Guía.md".to_owned()));
}

#[test]
fn test_the_length_counts_characters_not_bytes() {
    let longest = format!(
        "{}{}.md",
        format!("{}/", "é".repeat(99)).repeat(10),
        "é".repeat(21)
    );
    assert_eq!(longest.chars().count(), PATH_MAX);
    assert_eq!(read_path(&longest, true), Ok(longest.clone()));
}

#[test]
fn test_the_domain_and_the_contract_share_the_path_limit() {
    assert_eq!(PATH_MAX, LIBRARY_PATH_MAX);
}

#[test]
fn test_a_note_path_ends_in_md_exactly() {
    for raw in ["notes/a.md.txt", "notes/a", "a.md/b", "notes/a.md "] {
        assert!(read_path(raw, true).is_err(), "{raw:?} is read");
    }
}

#[test]
fn test_note_name_audit() {
    let cases = [
        ("a".repeat(117), format!("{}.md", "a".repeat(117))),
        ("\tPlan\n".to_owned(), "Plan.md".to_owned()),
        ("  mi  nota  ".to_owned(), "mi  nota.md".to_owned()),
        ("a.b".to_owned(), "a.b.md".to_owned()),
        ("a..b".to_owned(), "a..b.md".to_owned()),
        ("notes.md.md".to_owned(), "notes.md.md".to_owned()),
    ];
    for (name, result) in cases {
        assert_eq!(note_name(&name).map_err(|error| error.0), Ok(result));
    }
}

#[test]
fn test_note_name_refuses_audit() {
    let long = "a".repeat(118);
    for name in [long.as_str(), "  .x", ".md", "..", "."] {
        assert!(note_name(name).is_err(), "{name:?} is accepted");
    }
}

#[test]
fn test_every_name_note_name_gives_is_a_valid_note_path() {
    let long = "a".repeat(117);
    for name in [
        " Plan ",
        "Guía #2 100%?",
        "a..b",
        "x.md",
        "  mi  nota  ",
        long.as_str(),
        "100%",
    ] {
        let created = format!(
            "notes/{}",
            note_name(name).map_err(|error| error.0).expect(name)
        );
        assert_eq!(read_path(&created, true), Ok(created.clone()));
    }
}

#[test]
fn test_only_the_note_takers_own_places_are_protected() {
    let cases = [
        ("notes/progress.md", FILE),
        ("notes/sessions", FOLDER),
        ("guides/exercises", FOLDER),
        ("notes/exercises/a.md", FILE),
        ("exercises/sub/a.md", FILE),
        ("exercises/sub", FOLDER),
        ("sessions/2026-12-02-1532", FOLDER),
        ("sessions.md", FILE),
        ("progress", FOLDER),
    ];
    for (raw, kind) in cases {
        assert_eq!(protection(&path(raw), kind), (None, None), "{raw}");
    }
}

#[test]
fn test_trash_target_audit() {
    let cases = [
        ("a/README", FILE, ".trash/a/README", ".trash/a/README 2"),
        ("a/a.b.md", FILE, ".trash/a/a.b.md", ".trash/a/a.b 2.md"),
        ("b.md", FILE, ".trash/b.md", ".trash/b 2.md"),
        ("a/b 2.md", FILE, ".trash/a/b 2.md", ".trash/a/b 2 2.md"),
        (
            "a/notes.md",
            FOLDER,
            ".trash/a/notes.md",
            ".trash/a/notes.md 2",
        ),
        (
            "v1.2/README",
            FILE,
            ".trash/v1.2/README",
            ".trash/v1.2/README 2",
        ),
        (
            "a/Guía #2 100%?.md",
            FILE,
            ".trash/a/Guía #2 100%?.md",
            ".trash/a/Guía #2 100%? 2.md",
        ),
    ];
    for (raw, kind, used, expected) in cases {
        assert_eq!(
            trash_target(&path(raw), kind, &taken(&[used])),
            path(expected),
            "{raw}"
        );
    }
}

#[test]
fn test_trash_target_takes_the_first_free_number() {
    let source = path("a/b.md");
    assert_eq!(
        trash_target(&source, FILE, &taken(&[".trash/a/b.md", ".trash/a/b 3.md"])),
        path(".trash/a/b 2.md")
    );
    assert_eq!(
        trash_target(
            &source,
            FILE,
            &taken(&[".trash/a/b.md", ".trash/a/b 2.md", ".trash/a/b 4.md"])
        ),
        path(".trash/a/b 3.md")
    );
}

#[test]
fn test_trash_target_counts_only_the_same_place() {
    let used = taken(&[".trash/b.md", ".trash/c/b.md", ".trash/a/b.md/x"]);
    assert_eq!(
        trash_target(&path("a/b.md"), FILE, &used),
        path(".trash/a/b.md")
    );
}

#[test]
fn test_trash_target_stays_in_the_trash_and_keeps_the_folders() {
    for raw in ["a/b/c.md", "c.md", "sessions/2026-12-02-1532.md"] {
        let source = path(raw);
        let target = trash_target(&source, FILE, &taken(&[&format!(".trash/{raw}")]));
        assert_eq!(target.parts()[0], ".trash");
        assert_eq!(
            target.parent(),
            path(".trash").join(source.parent().as_str())
        );
    }
}

fn controls() -> Vec<char> {
    (0_u8..0x20).map(char::from).chain(['\x7f']).collect()
}

#[test]
fn test_library_path_refuses_every_control_character() {
    for c in controls() {
        for raw in [
            format!("notes/a{c}b.md"),
            format!("{c}notes/a.md"),
            format!("notes/a.md{c}"),
        ] {
            assert!(read_path(&raw, false).is_err(), "{raw:?} is read");
        }
    }
}

#[test]
fn test_note_name_refuses_a_control_character_left_inside() {
    for c in controls() {
        for name in [format!("Plan{c}B"), format!("a{c}b.md")] {
            assert!(note_name(&name).is_err(), "{name:?} is accepted");
        }
    }
}

#[test]
fn test_control_whitespace_around_a_name_is_still_trimmed() {
    for (name, result) in [
        ("\tPlan\n", "Plan.md"),
        ("\r\nPlan\r\n", "Plan.md"),
        (" \t Plan B \t ", "Plan B.md"),
    ] {
        assert_eq!(
            note_name(name).map_err(|error| error.0),
            Ok(result.to_owned())
        );
    }
}

#[test]
fn test_library_path_refuses_a_segment_of_only_spaces() {
    for raw in [
        " ",
        "   ",
        "a/ /b.md",
        " /a.md",
        "notes/   ",
        "notes/ /  /a.md",
    ] {
        let refused = read_path(raw, false).expect_err(raw);
        assert_ne!(refused, "");
    }
}

#[test]
fn test_note_name_refuses_a_blank_name() {
    for name in ["   ", "   .md"] {
        assert!(note_name(name).is_err(), "{name:?} is accepted");
    }
}

#[test]
fn test_spaces_beside_other_characters_are_still_allowed() {
    for raw in ["notes/ draft /a b.md", "notes/a  b.md"] {
        assert_eq!(read_path(raw, true), Ok(raw.to_owned()));
    }
}

// ---------------------------------------------------------------- test_library_notes.py

fn meta(entries: &[(&str, Value)]) -> Meta {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

#[test]
fn test_version_of_joins_mtime_and_size() {
    assert_eq!(version_of(5, 7), "5-7");
    assert_eq!(
        version_of(1_764_700_000_123_456_789, 0),
        "1764700000123456789-0"
    );
}

#[test]
fn test_any_change_to_the_stamp_changes_the_version() {
    assert_ne!(version_of(5, 7), version_of(6, 7));
    assert_ne!(version_of(5, 7), version_of(5, 8));
}

#[test]
fn test_note_kind() {
    let session = meta(&[("type", text("session"))]);
    let exercises = meta(&[("type", text("exercises"))]);
    let guide = meta(&[("type", text("guide"))]);
    let progress = meta(&[("type", text("progress"))]);
    let keyed = meta(&[("key", text("past-simple"))]);
    let recipe = meta(&[("type", text("recipe"))]);
    let five = meta(&[("type", Value::Int("5".to_owned()))]);
    let empty = Meta::new();
    let cases: [(&str, Option<&Meta>, NoteKind); 16] = [
        (
            "sessions/2026-12-02-1532.md",
            Some(&session),
            NoteKind::Session,
        ),
        ("notes/talk.md", Some(&session), NoteKind::Session),
        ("exercises/past-simple.md", None, NoteKind::Exercises),
        (
            "exercises/past-simple.md",
            Some(&keyed),
            NoteKind::Exercises,
        ),
        ("notes/my-drills.md", Some(&exercises), NoteKind::Exercises),
        ("notes/interviews.md", Some(&guide), NoteKind::Guide),
        (
            "guides/interviews/talking-about-work.md",
            None,
            NoteKind::Guide,
        ),
        (
            "guides/interviews/talking-about-work.md",
            Some(&empty),
            NoteKind::Guide,
        ),
        ("progress.md", None, NoteKind::Progress),
        ("progress.md", Some(&progress), NoteKind::Progress),
        ("notes/a.md", None, NoteKind::Note),
        ("notes/a.md", Some(&empty), NoteKind::Note),
        ("a.md", Some(&recipe), NoteKind::Note),
        ("a.md", Some(&five), NoteKind::Note),
        ("notes/progress.md", None, NoteKind::Note),
        ("sessions/hand-written.md", None, NoteKind::Note),
    ];
    for (raw, properties, kind) in cases {
        assert_eq!(note_kind(&path(raw), properties), kind, "{raw}");
    }
}

const PLAN: &str = "notes/my plan.md";

#[test]
fn test_the_title_comes_from_the_front_matter_first() {
    let properties = meta(&[("title", text("Practising a job interview"))]);
    let title = note_title(&path(PLAN), Some(&properties), "\n# A heading\n\nText.\n");
    assert_eq!(title, "Practising a job interview");
}

#[test]
fn test_else_the_title_is_the_first_level_1_heading() {
    let body = "\nSome text first.\n\n## Set 1 · 2026-12-01\n\n# Past simple\n\n# Another\n";
    let typed = meta(&[("type", text("exercises"))]);
    assert_eq!(note_title(&path(PLAN), None, body), "Past simple");
    assert_eq!(note_title(&path(PLAN), Some(&typed), body), "Past simple");
}

#[test]
fn test_else_the_title_is_the_file_name() {
    for body in [
        "",
        "Just text.\n",
        "## Only a level 2 heading\n",
        "#hashtag, not a heading\n",
    ] {
        assert_eq!(note_title(&path(PLAN), None, body), "my plan");
        assert_eq!(note_title(&path(PLAN), Some(&Meta::new()), body), "my plan");
    }
}

#[test]
fn test_the_title_keeps_what_the_learner_wrote() {
    let named = path("Guía #2 100%?.md");
    assert_eq!(note_title(&named, None, ""), "Guía #2 100%?");
    assert_eq!(note_title(&named, None, "# ¿Qué tal? 🙂\n"), "¿Qué tal? 🙂");
}

fn list(values: Vec<Value>) -> Value {
    Value::Seq(Arc::new(values))
}

fn mapping(entries: Vec<(Value, Value)>) -> Value {
    Value::Map(Arc::new(entries))
}

#[test]
fn test_a_type_that_is_not_text_falls_back_to_the_folder() {
    let cases = [
        ("notes/a.md", list(vec![text("session")]), NoteKind::Note),
        (
            "notes/a.md",
            mapping(vec![(text("name"), text("session"))]),
            NoteKind::Note,
        ),
        (
            "exercises/a.md",
            list(vec![text("guide")]),
            NoteKind::Exercises,
        ),
        (
            "guides/a.md",
            mapping(vec![(text("a"), Value::Int("1".to_owned()))]),
            NoteKind::Guide,
        ),
        ("notes/a.md", Value::Null, NoteKind::Note),
        ("notes/a.md", Value::Bool(true), NoteKind::Note),
        ("notes/a.md", text(""), NoteKind::Note),
    ];
    for (raw, declared, kind) in cases {
        let properties = meta(&[("type", declared)]);
        assert_eq!(note_kind(&path(raw), Some(&properties)), kind, "{raw}");
    }
}

#[test]
fn test_note_kind_by_folder_audit() {
    let progress = meta(&[("type", text("progress"))]);
    let note = meta(&[("type", text("note"))]);
    let cases: [(&str, Option<&Meta>, NoteKind); 10] = [
        ("exercises.md", None, NoteKind::Note),
        ("guides.md", None, NoteKind::Note),
        ("exercises-old/a.md", None, NoteKind::Note),
        ("guidesx/a.md", None, NoteKind::Note),
        ("notes/exercises/a.md", None, NoteKind::Note),
        ("notes/guides/a.md", None, NoteKind::Note),
        ("exercises/sub/a.md", None, NoteKind::Exercises),
        ("guides/interviews/deep/a.md", None, NoteKind::Guide),
        ("notes/progress-log.md", Some(&progress), NoteKind::Note),
        ("notes/a.md", Some(&note), NoteKind::Note),
    ];
    for (raw, properties, kind) in cases {
        assert_eq!(note_kind(&path(raw), properties), kind, "{raw}");
    }
}

#[test]
fn test_a_title_that_is_not_usable_text_falls_back_to_the_heading() {
    let titles = [
        list(vec![text("A"), text("list")]),
        mapping(vec![(text("en"), text("Plan"))]),
        Value::Null,
        text(""),
        text("   "),
    ];
    for title in titles {
        let properties = meta(&[("title", title)]);
        assert_eq!(
            note_title(&path(PLAN), Some(&properties), "# Past simple\n"),
            "Past simple"
        );
        assert_eq!(note_title(&path(PLAN), Some(&properties), ""), "my plan");
    }
}

#[test]
fn test_a_front_matter_title_is_trimmed() {
    let properties = meta(&[("title", text("  Practising  interviews \n"))]);
    assert_eq!(
        note_title(&path(PLAN), Some(&properties), ""),
        "Practising  interviews"
    );
}

#[test]
fn test_an_empty_heading_is_skipped_and_line_ends_are_not_kept() {
    for body in [
        "#\n# Past simple\n",
        "#   \n# Past simple\n",
        "# \t \n\n# Past simple\n",
        "\r\n# Past simple\r\n\r\nText.\r\n",
        "Intro\r# Past simple\r",
    ] {
        assert_eq!(
            note_title(&path(PLAN), None, body),
            "Past simple",
            "{body:?}"
        );
    }
}

#[test]
fn test_only_empty_headings_give_the_file_name() {
    for body in ["#\n", "#   \n", "# \r\n"] {
        assert_eq!(note_title(&path(PLAN), None, body), "my plan", "{body:?}");
    }
}

#[test]
fn test_the_file_name_drops_only_the_md_extension() {
    assert_eq!(
        note_title(&path("guides/phrasal.verbs.get.md"), None, ""),
        "phrasal.verbs.get"
    );
    assert_eq!(
        note_title(&path("sessions/2026-12-02-1532.md"), Some(&Meta::new()), ""),
        "2026-12-02-1532"
    );
}

#[test]
fn a_title_after_a_form_feed() {
    // Review Focus 5: Python's `splitlines` ends a line at a form feed (and at `\x0b`, `\x1c` to
    // `\x1e`, NEL, LS and PS): the heading after one is the note's first.
    for line_break in [
        "\x0c", "\x0b", "\x1c", "\x1d", "\x1e", "\u{85}", "\u{2028}", "\u{2029}",
    ] {
        let body = format!("Intro{line_break}# Past simple{line_break}Text.");
        assert_eq!(
            note_title(&path(PLAN), None, &body),
            "Past simple",
            "{line_break:?}"
        );
    }
    // `\x1f` ends no line: the heading is not at a line's start.
    assert_eq!(
        note_title(&path(PLAN), None, "Intro\x1f# Past simple"),
        "my plan"
    );
}

// ---------------------------------------------------------------- test_library_search.py

type Note = (String, String, String);

fn note(path: &str, title: &str, text: &str) -> Note {
    (path.to_owned(), title.to_owned(), text.to_owned())
}

fn phrasal() -> Note {
    note(
        "guides/phrasal.md",
        "Phrasal verbs",
        "Phrasal verbs join a verb and a particle, and the pair means something new to learn. \
         Every weekday I get up early, and on Sundays I sleep until the sun is high over the hills.",
    )
}

fn together() -> Note {
    note(
        "sessions/a.md",
        "Get together",
        "We talked about the weekend and a film.",
    )
}

fn filler() -> String {
    "and so on ".repeat(15)
}

fn snippet(before: &str, found: &str, after: &str) -> (String, String, String) {
    (before.to_owned(), found.to_owned(), after.to_owned())
}

fn contiguous(text: &str, (before, found, after): &(String, String, String)) -> bool {
    text.contains(&format!("{before}{found}{after}"))
}

fn one_hit(query: &str, notes: &[Note]) -> Hit {
    let mut hits = search(query, notes, None);
    assert_eq!(hits.len(), 1, "{query:?}: {hits:?}");
    hits.remove(0)
}

#[test]
fn test_fold_ignores_case_and_accents() {
    for (input, folded) in [
        ("Guía", "guia"),
        ("ÑANDÚ", "nandu"),
        ("Get", "get"),
        ("Straße", "strasse"),
        ("", ""),
    ] {
        assert_eq!(fold(input), folded);
    }
}

#[test]
fn test_name_matches_come_first_then_content() {
    let results = search("GET", &[phrasal(), together()], None);
    let shown: Vec<(&str, &str, bool)> = results
        .iter()
        .map(|hit| (hit.path.as_str(), hit.title.as_str(), hit.name_match))
        .collect();
    assert_eq!(
        shown,
        [
            ("sessions/a.md", "Get together", true),
            ("guides/phrasal.md", "Phrasal verbs", false),
        ]
    );
    assert_eq!(results[0].snippets, []);
}

#[test]
fn test_a_snippet_is_the_text_around_the_match_as_written() {
    let hit = one_hit("GET", &[phrasal()]);
    let text = phrasal().2;
    assert_eq!(hit.snippets.len(), 1);
    let (before, found, after) = &hit.snippets[0];
    assert_eq!(found, "get");
    assert!(contiguous(&text, &hit.snippets[0]));
    let at = text.find("get").expect("a get");
    assert!(text[..at].ends_with(before.as_str()));
    assert!(text[at + 3..].starts_with(after.as_str()));
    assert!((40..=60).contains(&before.chars().count()));
    assert!((40..=60).contains(&after.chars().count()));
}

#[test]
fn test_a_short_text_is_whole_in_its_snippet() {
    let hit = one_hit("film", &[together()]);
    assert_eq!(
        hit.snippets,
        [snippet("We talked about the weekend and a ", "film", ".")]
    );
}

#[test]
fn test_search_ignores_accents_both_ways() {
    let plan = note(
        "notes/plan.md",
        "Plan",
        "Mi Guía de entrevistas, para repasar.",
    );
    for query in ["guia", "GUÍA", "Guía"] {
        let hit = one_hit(query, std::slice::from_ref(&plan));
        assert!(!hit.name_match);
        assert_eq!(
            hit.snippets,
            [snippet("Mi ", "Guía", " de entrevistas, para repasar.")]
        );
    }
}

#[test]
fn test_an_accented_title_matches_by_name() {
    let hit = one_hit("guia", &[note("notes/x.md", "Guía #2", "Nada que ver.")]);
    assert_eq!(
        (hit.path.as_str(), hit.title.as_str(), hit.name_match),
        ("notes/x.md", "Guía #2", true)
    );
}

#[test]
fn test_the_match_maps_back_after_a_letter_that_folds_longer() {
    let hit = one_hit(
        "guia",
        &[note("notes/de.md", "Deutsch", "Die Straße führt zur Guía.")],
    );
    assert_eq!(
        hit.snippets,
        [snippet("Die Straße führt zur ", "Guía", ".")]
    );
}

#[test]
fn test_a_query_under_2_characters_finds_nothing() {
    for query in ["", "g", "G", "é"] {
        assert_eq!(search(query, &[phrasal(), together()], None), []);
    }
}

#[test]
fn test_at_most_50_results() {
    let notes: Vec<Note> = (0..60)
        .map(|i| {
            note(
                &format!("notes/n{i}.md"),
                &format!("Note {i}"),
                "I get up early.",
            )
        })
        .collect();
    assert_eq!(search("get", &notes, None).len(), 50);
}

#[test]
fn test_at_most_2_snippets_per_note() {
    let filler = filler();
    let text = format!("{filler}I get up. {filler}You get on. {filler}We get off. {filler}");
    let hit = one_hit("get", &[note("notes/a.md", "Drills", &text)]);
    assert_eq!(hit.snippets.len(), 2);
    for found in &hit.snippets {
        assert_eq!(found.1, "get");
        assert!(contiguous(&text, found));
    }
}

#[test]
fn test_nothing_matches() {
    assert_eq!(search("zebra", &[phrasal(), together()], None), []);
}

#[test]
fn test_fold_audit() {
    for (input, folded) in [
        ("İstanbul", "istanbul"),
        ("¿Qué TAL?", "¿que tal?"),
        ("ﬁn", "fin"),
        ("Gui\u{301}a", "guia"),
        ("ÅNGSTRÖM", "angstrom"),
    ] {
        assert_eq!(fold(input), folded);
        assert_eq!(fold(folded), folded);
    }
}

#[test]
fn test_spaces_around_the_query_are_ignored() {
    let notes = [phrasal(), together()];
    for query in ["  get  ", "\tget\n", "GET "] {
        assert_eq!(search(query, &notes, None), search("get", &notes, None));
    }
}

#[test]
fn test_the_2_characters_are_counted_after_trimming() {
    for query in ["   ", " g ", "\té\n"] {
        assert_eq!(search(query, &[phrasal(), together()], None), []);
    }
}

#[test]
fn test_one_character_that_folds_to_two_is_searched() {
    let notes = [
        note("notes/de.md", "Deutsch", "Die Straße und die Strasse."),
        note("notes/f.md", "F", "Le fin."),
    ];
    for (query, at, found) in [
        (
            "ß",
            "notes/de.md",
            snippet("Die Stra", "ß", "e und die Strasse."),
        ),
        ("ﬁ", "notes/f.md", snippet("Le ", "fi", "n.")),
    ] {
        let hit = one_hit(query, &notes);
        assert_eq!((hit.path.as_str(), hit.snippets), (at, vec![found]));
    }
}

#[test]
fn test_a_decomposed_query_finds_a_composed_text() {
    let hit = one_hit("Gui\u{301}a", &[note("notes/a.md", "Plan", "Mi Guía.")]);
    assert_eq!(hit.snippets, [snippet("Mi ", "Guía", ".")]);
}

#[test]
fn test_a_match_at_the_edges_of_the_text() {
    for (text, found) in [
        ("Get up early.", snippet("", "Get", " up early.")),
        ("I have to get", snippet("I have to ", "get", "")),
        ("GET", snippet("", "GET", "")),
        ("I get\nup early.", snippet("I ", "get", "\nup early.")),
    ] {
        let hit = one_hit("get", &[note("notes/a.md", "Drills", text)]);
        assert_eq!(hit.snippets, [found], "{text:?}");
    }
}

#[test]
fn test_overlapping_matches_give_one_snippet() {
    let hit = one_hit("aa", &[note("notes/a.md", "Sounds", "aaaa")]);
    assert_eq!(hit.snippets, [snippet("", "aa", "aa")]);
}

#[test]
fn test_adjacent_matches_show_in_one_snippet() {
    let hit = one_hit("get", &[note("notes/a.md", "Drills", "getget get")]);
    assert_eq!(hit.snippets, [snippet("", "get", "get get")]);
}

#[test]
fn test_both_sides_are_cut_in_the_notes_own_characters() {
    let text = format!("{}get{}", "ß".repeat(100), "ß".repeat(100));
    let hit = one_hit("get", &[note("notes/a.md", "Drills", &text)]);
    assert_eq!(
        hit.snippets,
        [snippet(&"ß".repeat(60), "get", &"ß".repeat(60))]
    );
}

#[test]
fn test_a_match_keeps_its_decomposed_accent() {
    let hit = one_hit("café", &[note("notes/a.md", "Bar", "Un cafe\u{301} solo.")]);
    assert_eq!(hit.snippets, [snippet("Un ", "cafe\u{301}", " solo.")]);
}

#[test]
fn test_one_note_with_both_forms_of_an_accent_shows_each_as_written() {
    let (composed, decomposed) = ("café", "cafe\u{301}");
    let filler = filler();
    let text = format!("{filler}Un {composed} solo. {filler}Otro {decomposed} doble. {filler}");
    for query in ["cafe", "CAFÉ", composed, decomposed] {
        let hit = one_hit(query, &[note("notes/a.md", "Bar", &text)]);
        let found: Vec<&str> = hit
            .snippets
            .iter()
            .map(|(_, found, _)| found.as_str())
            .collect();
        assert_eq!(found, [composed, decomposed], "{query:?}");
        for part in &hit.snippets {
            assert!(contiguous(&text, part));
        }
    }
}

#[test]
fn test_both_sides_are_cut_in_the_notes_own_characters_when_accents_fold_away() {
    let accented = "e\u{301}";
    let text = format!("{}get{}", accented.repeat(100), accented.repeat(100));
    let hit = one_hit("get", &[note("notes/a.md", "Drills", &text)]);
    assert_eq!(
        hit.snippets,
        [snippet(&accented.repeat(30), "get", &accented.repeat(30))]
    );
}

#[test]
fn test_the_file_name_matches_even_when_the_title_does_not() {
    let hit = one_hit(
        "get",
        &[note(
            "guides/phrasal-get.md",
            "Phrasal verbs",
            "Nothing here.",
        )],
    );
    assert_eq!(
        (hit.path.as_str(), hit.name_match, hit.snippets.len()),
        ("guides/phrasal-get.md", true, 0)
    );
}

#[test]
fn test_the_extension_is_not_part_of_the_name() {
    let notes = [
        note("notes/a.md", "A", "Nothing here."),
        note("b.md", "B", "Nor here."),
    ];
    assert_eq!(search("md", &notes, None), []);
}

#[test]
fn test_a_name_match_also_shows_its_content() {
    let hit = one_hit("get", &[note("notes/get.md", "Get up", "I get up at six.")]);
    assert!(hit.name_match);
    assert_eq!(hit.snippets, [snippet("I ", "get", " up at six.")]);
}

#[test]
fn test_name_matches_come_first_even_past_the_cap() {
    let mut notes: Vec<Note> = (0..60)
        .map(|i| {
            note(
                &format!("notes/n{i}.md"),
                &format!("Note {i}"),
                "I get up early.",
            )
        })
        .collect();
    notes.push(note("notes/z.md", "Get together", "Nothing here."));
    let results = search("get", &notes, None);
    assert_eq!(results.len(), 50);
    assert_eq!(
        (results[0].path.as_str(), results[0].name_match),
        ("notes/z.md", true)
    );
    assert!(results[1..].iter().all(|hit| !hit.name_match));
}

#[test]
fn test_a_note_without_text_or_title_is_skipped() {
    assert_eq!(search("get", &[note("notes/a.md", "", "")], None), []);
}

#[test]
fn the_folded_texts_given_are_trusted() {
    // `folded` holds each note's text already folded: a note whose folded text lacks the query
    // is passed over, even if its text holds it, and one missing from it is folded here.
    let notes = [
        note("notes/a.md", "A", "I get up."),
        note("notes/b.md", "B", "You get on."),
        note("notes/get.md", "Named", "Nothing."),
    ];
    let folded: HashMap<String, String> = [
        ("notes/a.md".to_owned(), String::new()),
        ("notes/get.md".to_owned(), String::new()),
    ]
    .into_iter()
    .collect();
    let paths: Vec<(String, bool)> = search("get", &notes, Some(&folded))
        .into_iter()
        .map(|hit| (hit.path, hit.name_match))
        .collect();
    assert_eq!(
        paths,
        [
            ("notes/get.md".to_owned(), true),
            ("notes/b.md".to_owned(), false)
        ]
    );
}

// ---------------------------------------------------------------- test_library_dashboard.py

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real day")
}

fn today() -> NaiveDate {
    day(2026, 12, 2)
}

fn monday() -> NaiveDate {
    day(2026, 11, 30)
}

fn tuesday() -> NaiveDate {
    day(2026, 12, 1)
}

fn sunday() -> NaiveDate {
    day(2026, 11, 29)
}

fn days(list: &[NaiveDate]) -> HashSet<NaiveDate> {
    list.iter().copied().collect()
}

fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("UTC-3")
}

/// The api's local zone at UTC-3, as Python's tests set `TZ=ART3`.
fn zone_minus_3() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

fn at(on: NaiveDate, hour: u32, minute: u32, second: u32) -> DateTime<FixedOffset> {
    buenos_aires()
        .from_local_datetime(&on.and_hms_opt(hour, minute, second).expect("a time"))
        .single()
        .expect("one instant")
}

fn session(started: DateTime<FixedOffset>, ended: Option<DateTime<FixedOffset>>) -> SessionMeta {
    SessionMeta {
        path: path(&format!("sessions/{}.md", started.format("%Y-%m-%d-%H%M"))),
        started,
        notes: NoteStatus::Done,
        attempts: 1,
        title: None,
        summary: None,
        mistakes: Vec::new(),
        requests: Vec::new(),
        ended,
    }
}

#[test]
fn test_today_is_a_wednesday() {
    assert_eq!(chrono::Datelike::weekday(&today()), chrono::Weekday::Wed);
}

#[test]
fn test_streak() {
    let cases = [
        (
            vec![day(2026, 12, 2), day(2026, 12, 1), day(2026, 11, 30)],
            (3, true),
        ),
        (vec![day(2026, 12, 1), day(2026, 11, 30)], (2, false)),
        (vec![day(2026, 11, 29)], (0, false)),
        (Vec::new(), (0, false)),
        (vec![day(2026, 12, 2)], (1, true)),
        (
            vec![day(2026, 12, 2), day(2026, 11, 30), day(2026, 11, 29)],
            (1, true),
        ),
    ];
    for (list, expected) in cases {
        assert_eq!(streak(&days(&list), today()), expected, "{list:?}");
    }
}

#[test]
fn test_week_figures_count_from_monday() {
    let metas = [
        session(at(monday(), 9, 0, 0), Some(at(monday(), 9, 25, 0))),
        session(at(tuesday(), 18, 0, 0), Some(at(tuesday(), 18, 10, 0))),
        session(at(sunday(), 18, 0, 0), Some(at(sunday(), 19, 0, 0))),
    ];
    assert_eq!(week_figures(&metas, today()), (2, 35));
}

#[test]
fn test_the_week_starts_at_monday_midnight() {
    let metas = [
        session(at(sunday(), 23, 59, 0), Some(at(monday(), 0, 20, 0))),
        session(at(monday(), 0, 1, 0), Some(at(monday(), 0, 11, 0))),
    ];
    assert_eq!(week_figures(&metas, today()), (1, 10));
}

#[test]
fn test_a_session_without_a_usable_end_counts_with_no_minutes() {
    let metas = [
        session(at(today(), 9, 0, 0), None),
        session(at(today(), 10, 0, 0), Some(at(today(), 9, 0, 0))),
    ];
    assert_eq!(week_figures(&metas, today()), (2, 0));
}

#[test]
fn test_practice_time_rounds_down_to_whole_minutes() {
    let ten = [session(at(today(), 9, 0, 0), Some(at(today(), 9, 10, 59)))];
    let none = [session(at(today(), 9, 0, 0), Some(at(today(), 9, 0, 59)))];
    assert_eq!(week_figures(&ten, today()), (1, 10));
    assert_eq!(week_figures(&none, today()), (1, 0));
}

#[test]
fn test_a_week_without_sessions() {
    assert_eq!(week_figures(&[], today()), (0, 0));
    let last_week = [session(
        at(sunday(), 12, 0, 0),
        Some(at(sunday(), 13, 0, 0)),
    )];
    assert_eq!(week_figures(&last_week, today()), (0, 0));
}

const EXISTING: &str = "exercises/past-simple-irregular.md";
const GONE: &str = "exercises/articles.md";

fn item(at_path: &str, number: i64, verdict: Option<Verdict>) -> ExerciseItemRecord {
    let key = path(at_path).stem().to_owned();
    ExerciseItemRecord {
        id: format!("{key}/1/{number}"),
        path: at_path.to_owned(),
        set: 1,
        number,
        prompt: "Yesterday I ____ (go) to the office.".to_owned(),
        answers: vec!["went".to_owned()],
        verdict,
    }
}

fn existing(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

const RIGHT: Option<Verdict> = Some(Verdict::Right);
const WRONG: Option<Verdict> = Some(Verdict::Wrong);

#[test]
fn test_exercise_stats_count_judged_right_and_to_do() {
    let items = [
        item(EXISTING, 1, RIGHT),
        item(EXISTING, 2, WRONG),
        item(EXISTING, 3, None),
    ];
    assert_eq!(exercise_stats(&items, &existing(&[EXISTING])), (2, 1, 1));
}

#[test]
fn test_exercise_stats_ignore_items_of_files_that_are_gone() {
    let items = [
        item(EXISTING, 1, RIGHT),
        item(EXISTING, 2, WRONG),
        item(EXISTING, 3, None),
        item(GONE, 1, RIGHT),
        item(GONE, 2, WRONG),
        item(GONE, 3, None),
    ];
    assert_eq!(
        exercise_stats(&items, &existing(&[EXISTING, "progress.md"])),
        (2, 1, 1)
    );
    assert_eq!(exercise_stats(&items, &HashSet::new()), (0, 0, 0));
}

#[test]
fn test_no_exercises_yet() {
    assert_eq!(exercise_stats(&[], &existing(&[EXISTING])), (0, 0, 0));
}

#[test]
fn test_the_streak_crosses_months_and_years() {
    let cases = [
        (
            vec![day(2026, 12, 1), day(2026, 11, 30), day(2026, 11, 29)],
            day(2026, 12, 1),
            (3, true),
        ),
        (
            vec![
                day(2027, 1, 2),
                day(2027, 1, 1),
                day(2026, 12, 31),
                day(2026, 12, 30),
            ],
            day(2027, 1, 2),
            (4, true),
        ),
        (
            vec![day(2026, 12, 31), day(2026, 12, 30)],
            day(2027, 1, 1),
            (2, false),
        ),
        (
            vec![day(2028, 3, 1), day(2028, 2, 29), day(2028, 2, 28)],
            day(2028, 3, 1),
            (3, true),
        ),
        (
            vec![day(2027, 3, 1), day(2027, 2, 28)],
            day(2027, 3, 1),
            (2, true),
        ),
    ];
    for (list, on, expected) in cases {
        assert_eq!(streak(&days(&list), on), expected, "{list:?}");
    }
}

#[test]
fn test_two_sessions_on_one_day_are_one_day() {
    let list = [
        day(2026, 12, 2),
        day(2026, 12, 2),
        day(2026, 12, 1),
        day(2026, 12, 1),
    ];
    assert_eq!(streak(&days(&list), today()), (2, true));
}

#[test]
fn test_a_long_streak() {
    let mut all: HashSet<NaiveDate> = (0..400).map(|n| today() - Duration::days(n)).collect();
    assert_eq!(streak(&all, today()), (400, true));
    all.remove(&today());
    assert_eq!(streak(&all, today()), (399, false));
}

#[test]
fn test_the_week_crosses_the_year() {
    let friday = day(2027, 1, 1);
    let metas = [
        session(
            at(day(2026, 12, 28), 9, 0, 0),
            Some(at(day(2026, 12, 28), 9, 5, 0)),
        ),
        session(
            at(day(2026, 12, 31), 23, 0, 0),
            Some(at(day(2026, 12, 31), 23, 30, 0)),
        ),
        session(at(friday, 0, 30, 0), Some(at(friday, 0, 40, 0))),
        session(
            at(day(2026, 12, 27), 9, 0, 0),
            Some(at(day(2026, 12, 27), 10, 0, 0)),
        ),
    ];
    assert_eq!(week_figures(&metas, friday), (3, 45));
}

#[test]
fn test_on_a_monday_the_week_is_that_day() {
    let metas = [
        session(at(monday(), 7, 0, 0), Some(at(monday(), 7, 15, 0))),
        session(at(sunday(), 22, 0, 0), Some(at(sunday(), 22, 45, 0))),
    ];
    assert_eq!(week_figures(&metas, monday()), (1, 15));
}

#[test]
fn test_on_a_sunday_the_week_reaches_back_to_monday() {
    let next_sunday = day(2026, 12, 6);
    let metas = [
        session(at(monday(), 0, 0, 0), Some(at(monday(), 0, 10, 0))),
        session(
            at(next_sunday, 23, 59, 0),
            Some(at(next_sunday, 23, 59, 59)),
        ),
        session(at(sunday(), 23, 59, 0), Some(at(monday(), 0, 30, 0))),
    ];
    assert_eq!(week_figures(&metas, next_sunday), (2, 10));
}

#[test]
fn test_practice_time_compares_instants_not_clock_readings() {
    let started = at(today(), 9, 0, 0);
    let ended = Utc
        .with_ymd_and_hms(2026, 12, 2, 12, 25, 0)
        .single()
        .expect("an instant")
        .fixed_offset();
    assert_eq!(
        week_figures(&[session(started, Some(ended))], today()),
        (1, 25)
    );
}

#[test]
fn test_a_session_past_midnight_counts_whole_on_its_start_day() {
    let metas = [session(
        at(tuesday(), 23, 50, 0),
        Some(at(today(), 0, 20, 0)),
    )];
    assert_eq!(week_figures(&metas, today()), (1, 30));
}

#[test]
fn test_an_end_equal_to_the_start_adds_nothing() {
    let metas = [session(at(today(), 9, 0, 0), Some(at(today(), 9, 0, 0)))];
    assert_eq!(week_figures(&metas, today()), (1, 0));
}

#[test]
fn test_practice_time_floors_the_sum_not_each_session() {
    let metas: Vec<SessionMeta> = [9, 12, 18]
        .into_iter()
        .map(|hour| session(at(today(), hour, 0, 0), Some(at(today(), hour, 10, 40))))
        .collect();
    assert_eq!(week_figures(&metas, today()), (3, 32));
}

const NOTE: &str =
    "---\ntype: session\nstarted: {started}\n{ended}notes: done\n---\n\n## Conversation\n";

fn session_note(started: &str, ended: &str) -> String {
    NOTE.replace("{started}", started).replace("{ended}", ended)
}

#[test]
fn test_hand_made_session_notes_count_what_they_can() {
    let notes = [
        ("2026-12-01T09:00:00", "ended: 2026-12-01T09:25:00\n"),
        (
            "'2026-12-01T10:00:00-03:00'",
            "ended: '2026-12-01T10:10:00'\n",
        ),
        (
            "'2026-12-02T12:00:00+00:00'",
            "ended: '2026-12-02T09:20:00-03:00'\n",
        ),
        ("'2026-12-02T15:00:00-03:00'", ""),
        (
            "'2026-12-02T16:00:00-03:00'",
            "ended: '2026-12-02T15:00:00-03:00'\n",
        ),
        ("'2026-12-02T17:00:00-03:00'", "ended: 2026-12-02\n"),
        ("'2026-12-02T18:00:00-03:00'", "ended: '9999-12-31T23:59'\n"),
    ];
    let zone = zone_minus_3();
    let metas: Vec<SessionMeta> = notes
        .iter()
        .enumerate()
        .map(|(number, (started, ended))| {
            let text = session_note(started, ended);
            match read_session_meta(&path(&format!("sessions/n{number}.md")), &text, &zone) {
                Ok(Some(meta)) => meta,
                Ok(None) => panic!("{text:?} is not read as a session"),
                Err(error) => panic!("{text:?}: {}", error.message),
            }
        })
        .collect();
    assert_eq!(week_figures(&metas, today()), (7, 55));
}

#[test]
fn test_exercise_stats_add_up_every_existing_file() {
    let other = "exercises/articles.md";
    let items = [
        item(EXISTING, 1, RIGHT),
        item(EXISTING, 2, None),
        item(other, 1, RIGHT),
        item(other, 2, RIGHT),
        item(other, 3, WRONG),
        item(other, 4, None),
    ];
    assert_eq!(
        exercise_stats(&items, &existing(&[EXISTING, other])),
        (4, 3, 2)
    );
}

#[test]
fn test_every_item_wrong_is_judged_with_none_right() {
    let items = [item(EXISTING, 1, WRONG), item(EXISTING, 2, WRONG)];
    assert_eq!(exercise_stats(&items, &existing(&[EXISTING])), (2, 0, 0));
}

// ---------------------------------------------------------------- test_library_records.py

fn created(at_path: &str, kind: MaterialKind) -> CreatedFile {
    CreatedFile {
        path: at_path.to_owned(),
        kind,
        key: path(at_path).stem().to_owned(),
        created: day(2026, 12, 1),
    }
}

fn guide(at_path: &str) -> CreatedFile {
    created(at_path, MaterialKind::Guide)
}

fn records_state() -> NotebookState {
    NotebookState {
        created: vec![
            guide("guides/a/x.md"),
            guide("guides/a/y.md"),
            guide("guides/ab/z.md"),
            created("exercises/past-simple.md", MaterialKind::Exercises),
        ],
        deleted: vec![guide("guides/a/old.md")],
        items: vec![
            item("guides/a/x.md", 1, None),
            item("exercises/past-simple.md", 1, None),
        ],
        requests: vec![QueuedRequest {
            id: "r1".to_owned(),
            text: "A guide to the past simple".to_owned(),
            source: RequestSource::Api,
            attempts: 0,
            error: None,
        }],
        failed: vec![FailedRequest {
            id: "r0".to_owned(),
            text: "A poem".to_owned(),
            error: "Material failed".to_owned(),
        }],
        agent_focus: Some("Irregular verbs".to_owned()),
        agent_advice: Some(vec!["Speak more".to_owned()]),
    }
}

fn created_paths(state: &NotebookState) -> Vec<&str> {
    state
        .created
        .iter()
        .map(|file| file.path.as_str())
        .collect()
}

fn item_paths(state: &NotebookState) -> Vec<&str> {
    state.items.iter().map(|item| item.path.as_str()).collect()
}

fn moved_state(state: &NotebookState, source: &str, target: &str) -> NotebookState {
    moved(state, &path(source), &path(target)).expect("a record moves")
}

#[test]
fn test_moving_a_folder_rewrites_every_record_under_it() {
    let result = moved_state(&records_state(), "guides/a", "guides/b");
    assert_eq!(
        created_paths(&result),
        [
            "guides/b/x.md",
            "guides/b/y.md",
            "guides/ab/z.md",
            "exercises/past-simple.md"
        ]
    );
    assert_eq!(
        item_paths(&result),
        ["guides/b/x.md", "exercises/past-simple.md"]
    );
}

#[test]
fn test_moving_a_file_rewrites_only_that_file() {
    let result = moved_state(&records_state(), "guides/a/x.md", "guides/a/w.md");
    assert_eq!(
        created_paths(&result),
        [
            "guides/a/w.md",
            "guides/a/y.md",
            "guides/ab/z.md",
            "exercises/past-simple.md"
        ]
    );
    assert_eq!(
        item_paths(&result),
        ["guides/a/w.md", "exercises/past-simple.md"]
    );
}

#[test]
fn test_a_moved_record_keeps_everything_but_its_path() {
    let state = records_state();
    let result = moved_state(&state, "guides/a", "guides/b");
    let mut file = state.created[0].clone();
    file.path = "guides/b/x.md".to_owned();
    let mut first = state.items[0].clone();
    first.path = "guides/b/x.md".to_owned();
    assert_eq!(result.created[0], file);
    assert_eq!(result.items[0], first);
}

#[test]
fn test_the_rest_of_the_records_is_untouched() {
    let state = records_state();
    let mut result = moved_state(&state, "guides/a", "guides/b");
    result.created.clone_from(&state.created);
    result.items.clone_from(&state.items);
    assert_eq!(result, state);
}

#[test]
fn test_a_move_of_something_unrecorded_changes_nothing() {
    let state = records_state();
    assert_eq!(
        moved(&state, &path("notes/a.md"), &path("notes/b.md")),
        None
    );
    assert_eq!(
        moved(&state, &path("guides/a/x"), &path("guides/a/w")),
        None
    );
}

#[test]
fn test_the_state_it_was_given_is_not_changed() {
    let state = records_state();
    let before = state.clone();
    let _ = moved(&state, &path("guides/a"), &path("guides/b"));
    assert_eq!(state, before);
}

fn nested() -> NotebookState {
    NotebookState {
        created: vec![
            guide("guides/a/x.md"),
            guide("guides/a/b/y.md"),
            guide("guides/a/b/c/z.md"),
            guide("guides/a/bb/w.md"),
            guide("guides/a b/v.md"),
        ],
        items: vec![
            item("guides/a/b/c/z.md", 1, None),
            item("guides/a/x.md", 1, None),
        ],
        ..NotebookState::default()
    }
}

#[test]
fn test_moving_a_folder_carries_every_depth_under_it() {
    let result = moved_state(&nested(), "guides/a", "guides/z");
    assert_eq!(
        created_paths(&result),
        [
            "guides/z/x.md",
            "guides/z/b/y.md",
            "guides/z/b/c/z.md",
            "guides/z/bb/w.md",
            "guides/a b/v.md"
        ]
    );
    assert_eq!(item_paths(&result), ["guides/z/b/c/z.md", "guides/z/x.md"]);
}

#[test]
fn test_moving_a_nested_folder_leaves_its_parent_and_siblings() {
    let result = moved_state(&nested(), "guides/a/b", "guides/a/d");
    assert_eq!(
        created_paths(&result),
        [
            "guides/a/x.md",
            "guides/a/d/y.md",
            "guides/a/d/c/z.md",
            "guides/a/bb/w.md",
            "guides/a b/v.md"
        ]
    );
    assert_eq!(item_paths(&result), ["guides/a/d/c/z.md", "guides/a/x.md"]);
}

#[test]
fn test_a_target_under_the_source_rewrites_each_record_once() {
    let result = moved_state(&nested(), "guides/a", "guides/a/sub");
    assert_eq!(
        created_paths(&result)[..4],
        [
            "guides/a/sub/x.md",
            "guides/a/sub/b/y.md",
            "guides/a/sub/b/c/z.md",
            "guides/a/sub/bb/w.md"
        ]
    );
}

#[test]
fn test_a_target_above_the_source_rewrites_each_record_once() {
    let result = moved_state(&nested(), "guides/a/b", "guides/a");
    assert_eq!(
        created_paths(&result)[..3],
        ["guides/a/x.md", "guides/a/y.md", "guides/a/c/z.md"]
    );
}

#[test]
fn test_a_move_of_names_with_spaces_accents_and_signs() {
    let state = NotebookState {
        created: vec![guide("guides/Guía #2 100%?/a b.md")],
        ..NotebookState::default()
    };
    let result = moved_state(&state, "guides/Guía #2 100%?", "guides/Guía 3");
    assert_eq!(created_paths(&result), ["guides/Guía 3/a b.md"]);
}

#[test]
fn test_a_file_move_does_not_touch_a_folder_of_the_same_stem() {
    let state = NotebookState {
        created: vec![guide("guides/a.md"), guide("guides/a/x.md")],
        ..NotebookState::default()
    };
    let result = moved_state(&state, "guides/a.md", "guides/b.md");
    assert_eq!(created_paths(&result), ["guides/b.md", "guides/a/x.md"]);
}

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    library_path: Vec<PathCase>,
    note_name: Vec<NameCase>,
    protection: Vec<ProtectionCase>,
    trash_target: Vec<TrashCase>,
    titles: Vec<TitleCase>,
    fold: Vec<FoldCase>,
    /// The notes, then each query and its hits.
    search: Vec<Json>,
    days: Vec<DaysCase>,
    /// The library service's `_when` and `_json`, read by `tests/library_reading.rs`.
    #[serde(rename = "when")]
    _when: serde::de::IgnoredAny,
    #[serde(rename = "json")]
    _json: serde::de::IgnoredAny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    python: String,
    unicode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathCase {
    raw: String,
    note: bool,
    path: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameCase {
    name: String,
    result: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtectionCase {
    path: String,
    kind: String,
    reasons: (Option<String>, Option<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrashCase {
    path: String,
    kind: String,
    taken: Vec<String>,
    target: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TitleCase {
    path: String,
    /// The front matter's YAML, `null` for none.
    front: Option<String>,
    body: String,
    kind: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FoldCase {
    text: String,
    folded: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DaysCase {
    notes: Vec<String>,
    started_days: Vec<String>,
    today: String,
    streak: (i64, bool),
    week: (i64, i64),
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

fn kind_of(name: &str) -> EntryKind {
    match name {
        "file" => FILE,
        "folder" => FOLDER,
        other => panic!("no kind {other}"),
    }
}

fn report(wrong: &[String], total: usize) {
    assert!(
        wrong.is_empty(),
        "{} of {total} cases differ from Python:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_golden_is_python_3_14_10_on_unicode_16() {
    assert_eq!(GOLDEN.versions.python, "3.14.10");
    assert_eq!(GOLDEN.versions.unicode, "16.0.0");
}

#[test]
fn library_paths_and_new_names_read_as_python_reads_them() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.library_path {
        let expected = match (&case.path, &case.error) {
            (Some(read), None) => Ok(read.clone()),
            (None, Some(message)) => Err(message.clone()),
            _ => panic!("{:?}: neither a path nor an error", case.raw),
        };
        let found = read_path(&case.raw, case.note);
        if found != expected {
            wrong.push(format!(
                "library_path({:?}, note={}): {found:?} where Python's is {expected:?}",
                case.raw, case.note
            ));
        }
    }
    for case in &GOLDEN.note_name {
        let expected = match (&case.result, &case.error) {
            (Some(name), None) => Ok(name.clone()),
            (None, Some(message)) => Err(message.clone()),
            _ => panic!("{:?}: neither a name nor an error", case.name),
        };
        let found = note_name(&case.name).map_err(|error| error.0);
        if found != expected {
            wrong.push(format!(
                "note_name({:?}): {found:?} where Python's is {expected:?}",
                case.name
            ));
        }
    }
    report(&wrong, GOLDEN.library_path.len() + GOLDEN.note_name.len());
}

#[test]
fn protection_and_trash_targets_match_python() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.protection {
        let found = protection(&path(&case.path), kind_of(&case.kind));
        let expected = (case.reasons.0.as_deref(), case.reasons.1.as_deref());
        if found != expected {
            wrong.push(format!(
                "protection({:?}, {}): {found:?} where Python's is {expected:?}",
                case.path, case.kind
            ));
        }
    }
    for case in &GOLDEN.trash_target {
        let used: HashSet<String> = case.taken.iter().cloned().collect();
        let found = trash_target(&path(&case.path), kind_of(&case.kind), &used);
        if found.as_str() != case.target {
            wrong.push(format!(
                "trash_target({:?}, {}): {found} where Python's is {:?}",
                case.path, case.kind, case.target
            ));
        }
    }
    report(&wrong, GOLDEN.protection.len() + GOLDEN.trash_target.len());
}

#[test]
fn titles_and_kinds_match_python() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.titles {
        let properties = case.front.as_ref().map(|front| {
            match split_front_matter(&format!("---\n{front}---\n")) {
                Ok((properties, _)) => properties,
                Err(error) => panic!("{front:?}: {}", error.message),
            }
        });
        let kind = note_kind(&path(&case.path), properties.as_ref());
        let title = note_title(&path(&case.path), properties.as_ref(), &case.body);
        if kind.as_str() != case.kind || title != case.title {
            wrong.push(format!(
                "{:?} {:?} {:?}: {kind:?} {title:?} where Python's are {} {:?}",
                case.path, case.front, case.body, case.kind, case.title
            ));
        }
    }
    report(&wrong, GOLDEN.titles.len());
}

#[test]
fn fold_matches_python() {
    let wrong: Vec<String> = GOLDEN
        .fold
        .iter()
        .filter(|case| fold(&case.text) != case.folded)
        .map(|case| {
            format!(
                "fold({:?}) is {:?} where Python's is {:?}",
                case.text,
                fold(&case.text),
                case.folded
            )
        })
        .collect();
    report(&wrong, GOLDEN.fold.len());
}

fn hits_json(hits: &[Hit]) -> Json {
    Json::Array(
        hits.iter()
            .map(|hit| {
                serde_json::json!([
                    hit.path,
                    hit.title,
                    hit.name_match,
                    hit.snippets
                        .iter()
                        .map(|(before, found, after)| serde_json::json!([before, found, after]))
                        .collect::<Vec<Json>>(),
                ])
            })
            .collect(),
    )
}

#[test]
fn search_matches_python() {
    let (first, queries) = GOLDEN.search.split_first().expect("the notes");
    let notes: Vec<Note> = serde_json::from_value(first["notes"].clone()).expect("the notes");
    let folded: HashMap<String, String> = notes
        .iter()
        .map(|(at, _, text)| (at.clone(), fold(text)))
        .collect();
    let mut wrong = Vec::new();
    for case in queries {
        let query = case["query"].as_str().expect("a query");
        let expected = &case["hits"];
        let found = hits_json(&search(query, &notes, None));
        if found != *expected {
            wrong.push(format!("{query:?}: {found}\nwhere Python's are {expected}"));
        }
        let given = hits_json(&search(query, &notes, Some(&folded)));
        if given != *expected {
            wrong.push(format!(
                "{query:?} given the folded texts: {given}\nwhere Python's are {expected}"
            ));
        }
    }
    report(&wrong, queries.len());
}

#[test]
fn streak_and_week_count_each_note_on_its_own_day() {
    // Review Focus 3: notes started near midnight in other offsets count on their own `started`
    // day (the learner's clock), a naive one in the local zone (UTC-3 here).
    let zone = zone_minus_3();
    for case in &GOLDEN.days {
        let metas: Vec<SessionMeta> = case
            .notes
            .iter()
            .enumerate()
            .map(|(number, text)| {
                match read_session_meta(&path(&format!("sessions/n{number}.md")), text, &zone) {
                    Ok(Some(meta)) => meta,
                    Ok(None) => panic!("{text:?} is not read as a session"),
                    Err(error) => panic!("{text:?}: {}", error.message),
                }
            })
            .collect();
        let started: Vec<String> = metas
            .iter()
            .map(|meta| meta.started.date_naive().to_string())
            .collect();
        assert_eq!(started, case.started_days);
        let on: NaiveDate = case.today.parse().expect("a day");
        let practised: HashSet<NaiveDate> =
            metas.iter().map(|meta| meta.started.date_naive()).collect();
        assert_eq!(streak(&practised, on), case.streak, "the streak on {on}");
        assert_eq!(week_figures(&metas, on), case.week, "the week on {on}");
    }
}

// ---------------------------------------------------------------- audit

fn utc_micro(
    on: NaiveDate,
    (hour, minute, second): (u32, u32, u32),
    micro: u32,
) -> DateTime<FixedOffset> {
    on.and_hms_micro_opt(hour, minute, second, micro)
        .expect("a time")
        .and_utc()
        .fixed_offset()
}

#[test]
fn practice_time_truncates_each_session_as_pythons_float_seconds_do() {
    // `int((ended - started).total_seconds())`: `total_seconds()` is the microseconds over 10**6
    // rounded to the nearest float, so an end thousands of years ahead (a hand-written note may
    // hold one) can round its `.999999` up to the next second before the truncation.
    let started = at(today(), 9, 0, 0);
    // 251_606_001_599.999_999 s: Python counts 251_606_001_600 s, 4_193_433_360 minutes.
    let far = utc_micro(day(9999, 12, 30), (23, 59, 59), 999_999);
    assert_eq!(
        week_figures(&[session(started, Some(far))], today()),
        (1, 4_193_433_360)
    );
    // 139_634_598_308.999_991 s, which Python rounds to 139_634_598_309 (dividing the
    // microseconds already made a float gives 139_634_598_308); with 51 s more the sum reaches a
    // whole minute.
    let farther = utc_micro(day(6451, 10, 6), (16, 25, 8), 999_991);
    let short = session(at(today(), 10, 0, 0), Some(at(today(), 10, 0, 51)));
    assert_eq!(
        week_figures(&[session(started, Some(farther)), short], today()),
        (2, 2_327_243_306)
    );
}

#[test]
fn a_long_repetitive_query_over_a_1_mb_note_answers_in_linear_time() {
    // Python's `str.find` is linear; looking for the query at every position costs the query's
    // length at each one (60 000 x 1 000 000 here: Python answers in 0.46 s). With the note and
    // the query both twenty times longer, a linear search takes at most twenty times as long
    // (15 to 19 measured), one comparing the query at every position up to 400 times (97
    // measured, as that comparison is fast); the bound sits between.
    scaling_support::assert_grows_at_most("the search", (50_000, 1_000_000), 35.0, |length| {
        let query = format!("{}b", "a".repeat(length * 3 / 50));
        let text = format!("{}{query}", "a".repeat(length));
        let notes = [note("notes/a.md", "Drills", &text)];
        let (took, hits) = scaling_support::timed(|| search(&query, &notes, None));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippets, [snippet(&"a".repeat(60), &query, "")]);
        took
    });
}
