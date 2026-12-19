use super::*;
use crate::backend::state::Choice;
use std::fs;
use std::path::{Path, PathBuf};

/// A fresh folder of its own under the system temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vt-choice-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("creates the scratch folder");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn file(&self) -> PathBuf {
        self.0.join("backend.json")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The names in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("lists the folder")
        .map(|entry| {
            entry
                .expect("reads an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn this_computer() -> SavedChoice {
    SavedChoice {
        choice: Choice::ThisComputer,
        server: None,
    }
}

fn another_server() -> SavedChoice {
    SavedChoice {
        choice: Choice::AnotherServer,
        server: Some("http://192.168.1.20:8080".to_owned()),
    }
}

fn nas() -> SavedChoice {
    SavedChoice {
        choice: Choice::AnotherServer,
        server: Some("http://nas.local:8080".to_owned()),
    }
}

#[test]
fn a_saved_choice_loads_back() {
    let scratch = Scratch::new("round-trip");

    for saved in [another_server(), this_computer()] {
        save(&scratch.file(), &saved).expect("saves");
        assert_eq!(load(&scratch.file(), Choice::ThisComputer), saved);
    }
}

#[test]
fn a_missing_file_means_this_computer() {
    let scratch = Scratch::new("missing");

    assert_eq!(load(&scratch.file(), Choice::ThisComputer), this_computer());
    assert_eq!(
        load(
            &scratch.path().join("no such folder").join("backend.json"),
            Choice::ThisComputer
        ),
        this_computer()
    );
}

#[test]
fn a_corrupt_file_means_this_computer() {
    let scratch = Scratch::new("corrupt");
    let corrupt: [&[u8]; 8] = [
        b"",
        b"not json",
        b"{\"choice\":",
        b"{\"choice\":\"the_moon\",\"server\":null}",
        b"{\"choice\":\"another_server\",\"server\":5}",
        b"[]",
        b"null",
        &[0xff, 0xfe, 0x00, 0x01],
    ];

    for contents in corrupt {
        fs::write(scratch.file(), contents).expect("writes the file");
        assert_eq!(
            load(&scratch.file(), Choice::ThisComputer),
            this_computer(),
            "{}",
            String::from_utf8_lossy(contents)
        );
    }
}

#[test]
fn an_unreadable_file_means_this_computer() {
    let scratch = Scratch::new("unreadable");
    // A folder where the file should be: it exists, but cannot be read as a file.
    fs::create_dir(scratch.file()).expect("creates the folder");

    assert_eq!(load(&scratch.file(), Choice::ThisComputer), this_computer());
}

#[test]
fn the_file_is_plain_json_with_snake_case_names() {
    let scratch = Scratch::new("format");

    save(&scratch.file(), &another_server()).expect("saves");

    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(scratch.file()).expect("reads the file"))
            .expect("is JSON");
    assert_eq!(
        written,
        serde_json::json!({"choice": "another_server", "server": "http://192.168.1.20:8080"})
    );
}

#[test]
fn a_file_written_by_an_earlier_version_loads() {
    let scratch = Scratch::new("earlier");
    fs::write(
        scratch.file(),
        r#"{"choice":"another_server","server":"http://nas.local:8080"}"#,
    )
    .expect("writes the file");

    assert_eq!(load(&scratch.file(), Choice::ThisComputer), nas());
}

#[test]
fn save_leaves_no_temp_file_behind() {
    let scratch = Scratch::new("no-temp");

    save(&scratch.file(), &another_server()).expect("creates the file");
    save(&scratch.file(), &this_computer()).expect("replaces the file");

    assert_eq!(entries(scratch.path()), ["backend.json"]);
}

#[test]
fn save_replaces_an_existing_file_whole() {
    let scratch = Scratch::new("replace");
    // Longer than anything save writes: a file overwritten in place would keep its tail.
    fs::write(scratch.file(), "x".repeat(4096)).expect("writes the file");

    save(&scratch.file(), &another_server()).expect("saves");

    let written = fs::read_to_string(scratch.file()).expect("reads the file");
    assert!(!written.contains('x'), "{written}");
    assert_eq!(
        load(&scratch.file(), Choice::ThisComputer),
        another_server()
    );
}

#[test]
fn save_creates_the_folder() {
    let scratch = Scratch::new("folder");
    let file = scratch
        .path()
        .join("config")
        .join("io.github.generalerdon.voicetutor")
        .join("backend.json");

    save(&file, &another_server()).expect("saves");

    assert_eq!(load(&file, Choice::ThisComputer), another_server());
}

#[test]
fn a_folder_with_spaces_and_accents_works() {
    let scratch = Scratch::new("accents");
    let folder = scratch.path().join("José Pérez").join("Application Data");
    let file = folder.join("backend.json");

    save(&file, &another_server()).expect("saves");

    assert_eq!(load(&file, Choice::ThisComputer), another_server());
    assert_eq!(entries(&folder), ["backend.json"]);
}

#[test]
fn a_save_that_cannot_write_returns_the_error() {
    let scratch = Scratch::new("cannot-write");
    // A file where the folder should be.
    let blocker = scratch.path().join("config");
    fs::write(&blocker, "").expect("writes the blocker");

    assert!(save(&blocker.join("backend.json"), &another_server()).is_err());
    assert_eq!(entries(scratch.path()), ["config"]);
}

#[test]
fn a_save_that_cannot_replace_the_file_leaves_no_temp_file_behind() {
    let scratch = Scratch::new("cannot-replace");
    // A folder (with something in it) where the file should be: the rename onto it fails.
    fs::create_dir(scratch.file()).expect("creates the folder");
    fs::write(scratch.file().join("keep"), "").expect("fills the folder");

    assert!(save(&scratch.file(), &another_server()).is_err());
    assert_eq!(entries(scratch.path()), ["backend.json"]);
}

/// Atomic means a reader sees the old choice or the new one, never a half-written file (which
/// would read as "This computer" and start the local api for nothing). Unix only: on Windows a
/// reader can briefly be refused while the file is replaced, which `load` also reads as the
/// default; the app never reads and writes the file at the same time.
#[cfg(unix)]
#[test]
fn a_reader_never_sees_a_half_written_file() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    let scratch = Scratch::new("atomic");
    let file = scratch.file();
    save(&file, &another_server()).expect("saves");

    // `done`: the writer has finished (whatever happened); `stop`: the reader saw enough.
    let (done, stop) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let writer = {
        let (file, done, stop) = (file.clone(), Arc::clone(&done), Arc::clone(&stop));
        thread::spawn(move || {
            let (one, other) = (nas(), another_server());
            let saved = (0..300)
                .take_while(|_| !stop.load(Ordering::SeqCst))
                .try_for_each(|round| save(&file, if round % 2 == 0 { &one } else { &other }));
            done.store(true, Ordering::SeqCst);
            saved
        })
    };

    let (one, other) = (nas(), another_server());
    let mut torn = None;
    while torn.is_none() {
        let finished = done.load(Ordering::SeqCst);
        let seen = load(&file, Choice::ThisComputer);
        if seen != one && seen != other {
            torn = Some(seen);
            stop.store(true, Ordering::SeqCst);
        } else if finished {
            break;
        }
    }
    let saved = writer.join().expect("the writer ends");
    assert!(torn.is_none(), "a reader saw {torn:?}");
    saved.expect("every save works");
}

/// A save that cannot even create its temp file (a read-only folder) fails and keeps the choice
/// saved before. Unix only: root ignores the mode, so the test checks it can still be refused.
#[cfg(unix)]
#[test]
fn a_save_that_cannot_create_its_temp_file_keeps_the_old_choice() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("read-only");
    save(&scratch.file(), &another_server()).expect("saves");
    let mode = |bits| fs::Permissions::from_mode(bits);
    fs::set_permissions(scratch.path(), mode(0o555)).expect("makes the folder read-only");
    let probe = scratch.path().join("probe");
    if fs::write(&probe, "").is_ok() {
        // Running as root: the folder is writable anyway.
        let _ = fs::remove_file(&probe);
        fs::set_permissions(scratch.path(), mode(0o755)).expect("restores the folder");
        return;
    }

    let saved = save(&scratch.file(), &this_computer());
    fs::set_permissions(scratch.path(), mode(0o755)).expect("restores the folder");

    assert!(saved.is_err());
    assert_eq!(
        load(&scratch.file(), Choice::ThisComputer),
        another_server()
    );
    assert_eq!(entries(scratch.path()), ["backend.json"]);
}

/// `use_this_computer` and `use_another_server` are async commands: Tauri runs them at once on
/// its thread pool, so two saves can overlap (the choice switched twice quickly). Every save
/// must succeed and leave one whole file, never a mix of two. Unix only: on Windows two renames
/// onto one file at the same instant can be refused by the OS itself.
#[cfg(unix)]
#[test]
fn saves_at_the_same_time_all_succeed_and_leave_one_whole_file() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    const SAVERS: usize = 8;
    let scratch = Scratch::new("concurrent");
    let barrier = Arc::new(Barrier::new(SAVERS));
    let savers: Vec<_> = (0..SAVERS)
        .map(|saver| {
            let (file, barrier) = (scratch.file(), Arc::clone(&barrier));
            thread::spawn(move || {
                // Of different lengths, so an overlap would leave a torn file.
                let saved = SavedChoice {
                    choice: Choice::AnotherServer,
                    server: Some(format!("http://{}.local:8080", "x".repeat(saver * 7 + 1))),
                };
                barrier.wait();
                (0..20)
                    .filter_map(|_| save(&file, &saved).err())
                    .map(|error| error.to_string())
                    .collect::<Vec<_>>()
            })
        })
        .collect();

    let errors: Vec<String> = savers
        .into_iter()
        .flat_map(|saver| saver.join().expect("the saver ends"))
        .collect();
    assert!(
        errors.is_empty(),
        "{} of {} saves failed, first: {:?}",
        errors.len(),
        SAVERS * 20,
        errors.first()
    );
    let written = fs::read_to_string(scratch.file()).expect("reads the file");
    let loaded: SavedChoice = serde_json::from_str(&written).expect("one whole file");
    assert_eq!(loaded.choice, Choice::AnotherServer);
    assert_eq!(entries(scratch.path()), ["backend.json"]);
}

fn this_phone() -> SavedChoice {
    SavedChoice {
        choice: Choice::ThisPhone,
        server: None,
    }
}

#[test]
fn a_saved_this_phone_loads_back() {
    let scratch = Scratch::new("this-phone");

    save(&scratch.file(), &this_phone()).expect("saves");

    // Whatever the default, the saved choice wins.
    assert_eq!(load(&scratch.file(), Choice::ThisComputer), this_phone());
    assert_eq!(load(&scratch.file(), Choice::ThisPhone), this_phone());
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(scratch.file()).expect("reads the file"))
            .expect("is JSON");
    assert_eq!(
        written,
        serde_json::json!({"choice": "this_phone", "server": null})
    );
}

#[test]
fn a_missing_choice_file_gives_the_default_passed() {
    let scratch = Scratch::new("default-passed");

    assert_eq!(load(&scratch.file(), Choice::ThisPhone), this_phone());
    assert_eq!(load(&scratch.file(), Choice::ThisComputer), this_computer());
}

#[test]
fn a_corrupt_or_unreadable_file_gives_the_default_passed() {
    let scratch = Scratch::new("default-corrupt");
    fs::write(scratch.file(), "not json").expect("writes the file");
    assert_eq!(load(&scratch.file(), Choice::ThisPhone), this_phone());

    fs::remove_file(scratch.file()).expect("removes the file");
    fs::create_dir(scratch.file()).expect("creates a folder in its place");
    assert_eq!(load(&scratch.file(), Choice::ThisPhone), this_phone());
}
