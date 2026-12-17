//! Folders on the machine that runs the api, for Settings' folder browser, as
//! `vt_api/adapters/folder_browser.py` lists them (`vt_api::adapters::folder_browser`): names
//! only, never a file; no dot-folders and no names that are not UTF-8; sorted by `str.casefold`;
//! at most `LISTED_MAX` (500); a path that is not a folder that can be read is refused with its
//! reason, as "{path} is not a folder that can be read ({reason})." And the homes the browser
//! starts from, as Python's `expanduser` finds them (`vt_api::adapters::home::OsHomes`).
//!
//! The browser tests translate `6f457fd:services/api/tests/unit/test_folder_browser.py` on real
//! folders in a temporary directory, with real links, and add Review Focus 2's
//! `a_home_of_2000_folders_lists_500_sorted`, whose names sort differently by `casefold` than by
//! lower case (`aß` before `Ast`, `ﬁnal` before `folder`).
//!
//! The home tests run in a child process of this test binary, whose environment they set (no test
//! may change this process's):
//! - Unix: `~` is `$HOME`; without it, the uid that owns `/proc/self` (the process's own folder,
//!   the link followed) looked up in `/etc/passwd`; `~name` from `/etc/passwd` (ruling: users only
//!   NSS knows are not found).
//! - Windows: `USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`; `~name` as `ntpath.expanduser` derives
//!   it, the home's parent joined with the name when the home is the current user's.
//!
//! Left out: Python's `test_the_folder_browser_touches_the_disk_only_in_a_worker_thread`, which
//! monkeypatched `os.scandir`: the plan gives the browser no seam to record threads with.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use vt_api::adapters::folder_browser::{LISTED_MAX, LocalFolderBrowser};
use vt_api::adapters::home::OsHomes;
use vt_api::ports::notebook::{FolderBrowser, FolderNotListable, Homes};

/// Set in the child process that runs a home test with the environment given.
const CHILD: &str = "VT_FOLDER_BROWSER_CHILD";

// ---------------------------------------------------------------- helpers

fn mkdirs(base: &Path, names: &[&str]) {
    for name in names {
        fs::create_dir_all(base.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

fn owned(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

/// The listing of `path`, which must be a folder that can be read.
async fn listing(path: &Path) -> (PathBuf, Option<PathBuf>, Vec<String>) {
    match LocalFolderBrowser.listing(path).await {
        Ok(listed) => listed,
        Err(error) => panic!("{}: {}", path.display(), error.message),
    }
}

/// The refusal of `path`, which must not be a folder that can be read.
async fn refusal(path: &Path) -> FolderNotListable {
    match LocalFolderBrowser.listing(path).await {
        Ok((_, _, names)) => panic!("{} was listed: {names:?}", path.display()),
        Err(error) => error,
    }
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_dir(target, link)
        .unwrap_or_else(|error| panic!("{} (developer mode?): {error}", link.display()));
}

#[cfg(unix)]
fn link_file(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

#[cfg(windows)]
fn link_file(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_file(target, link)
        .unwrap_or_else(|error| panic!("{} (developer mode?): {error}", link.display()));
}

/// Whether permissions stop this process (they do not stop root).
#[cfg(unix)]
fn permissions_apply() -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let probe = TempDir::new().expect("a temporary folder");
    let locked = probe.path().join("locked");
    fs::create_dir(&locked).expect("made");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    let applies = fs::read_dir(&locked).is_err();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
    if !applies {
        eprintln!("skipped: permissions do not apply to this user (root)");
    }
    applies
}

// ---------------------------------------------------------------- the browser

#[tokio::test]
async fn folder_browser_lists_subfolders_only() {
    // The subfolders' names, as they are written (spaces, accents, capitals), sorted by
    // `casefold` (`apps` before `Documents`). Files and dot-folders are left out. The path comes
    // back as it was asked, and `parent` is the folder above, for the Up button.
    let temp = TempDir::new().expect("a temporary folder");
    let home = temp.path().join("home");
    mkdirs(
        &home,
        &[
            "Documents",
            "music",
            "Zeta",
            "apps",
            "Inglés con Ñoño",
            ".config",
            ".cache",
        ],
    );
    fs::write(home.join("notes.md"), "a file, not a folder\n").expect("written");
    fs::write(home.join(".profile"), "a hidden file\n").expect("written");

    let (path, parent, names) = listing(&home).await;

    assert_eq!(path, home);
    assert_eq!(parent.as_deref(), Some(temp.path()));
    assert_eq!(
        names,
        owned(&["apps", "Documents", "Inglés con Ñoño", "music", "Zeta"])
    );
}

#[tokio::test]
async fn folder_browser_lists_at_most_500() {
    // A folder with 520 subfolders (a downloads folder, a mail archive): the first 500 in the
    // order shown, never an unbounded list.
    let temp = TempDir::new().expect("a temporary folder");
    let crowded = temp.path().join("crowded");
    let made: Vec<String> = (0..520)
        .map(|number| {
            format!(
                "{}older {number:03}",
                if number % 2 == 1 { 'F' } else { 'f' }
            )
        })
        .collect();
    for name in &made {
        fs::create_dir_all(crowded.join(name)).expect("made");
    }
    // ASCII names that differ by more than their capitals: lower case orders them as `casefold`.
    let mut expected = made.clone();
    expected.sort_by_key(|name| name.to_lowercase());
    expected.truncate(500);

    let (_, _, names) = listing(&crowded).await;

    assert_eq!(LISTED_MAX, 500);
    assert_eq!(names.len(), LISTED_MAX);
    assert_eq!(names, expected);
    assert_eq!(
        names[..3],
        owned(&["folder 000", "Folder 001", "folder 002"])
    );
}

#[tokio::test]
async fn a_home_of_2000_folders_lists_500_sorted() {
    // Review Focus 2. A home folder of 2000 folders lists the first 500 by `str.casefold`, which is
    // not lower case: `aß` folds to `ass` (before `Ast`), `ﬁnal` to `final` (before `folder`),
    // and `Éclair` comes after every `folder`. Python's order, checked with Python 3.14.
    let temp = TempDir::new().expect("a temporary folder");
    let home = temp.path().join("home");
    let mut made: Vec<String> = (0..1996)
        .map(|number| {
            format!(
                "{}older {number:04}",
                if number % 2 == 1 { 'F' } else { 'f' }
            )
        })
        .collect();
    made.extend(owned(&["aß", "Ast", "\u{fb01}nal", "Éclair"]));
    for name in &made {
        fs::create_dir_all(home.join(name)).expect("made");
    }
    let mut expected = owned(&["aß", "Ast", "\u{fb01}nal"]);
    expected.extend((0..497).map(|number| {
        format!(
            "{}older {number:04}",
            if number % 2 == 1 { 'F' } else { 'f' }
        )
    }));

    let (_, _, names) = listing(&home).await;

    assert_eq!(names.len(), 500);
    assert_eq!(names[..6], expected[..6]);
    assert_eq!(names, expected);
}

#[cfg(unix)]
#[tokio::test]
async fn the_file_system_root_has_no_parent() {
    // At `/` there is nowhere to go up to: `parent` is `None`, so the dialog disables Up.
    let (path, parent, names) = listing(Path::new("/")).await;

    assert_eq!(path, Path::new("/"));
    assert_eq!(parent, None);
    assert!(names.contains(&"usr".to_owned()), "{names:?}");
    assert!(names.iter().all(|name| !name.starts_with('.')), "{names:?}");
    let mut sorted = names.clone();
    sorted.sort_by_key(|name| name.to_lowercase());
    assert_eq!(names, sorted);
}

#[cfg(windows)]
#[tokio::test]
async fn the_file_system_root_has_no_parent() {
    // At a drive's root there is nowhere to go up to: `parent` is `None`.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let root = PathBuf::from(format!("{drive}\\"));

    let (path, parent, names) = listing(&root).await;

    assert_eq!(path, root);
    assert_eq!(parent, None);
    assert!(names.contains(&"Windows".to_owned()), "{names:?}");
}

#[tokio::test]
async fn a_path_that_is_not_a_readable_folder_is_refused() {
    // `FolderNotListable` (the route answers 422), whose message is "{path} is not a folder that
    // can be read ({reason}).", so the dialog can show why.
    let temp = TempDir::new().expect("a temporary folder");
    let file = temp.path().join("chosen");
    fs::write(&file, "a file, not a folder\n").expect("written");
    let missing = temp.path().join("missing");

    for (path, reason) in [
        (&file, "it is not a folder"),
        (&missing, "it does not exist"),
    ] {
        let error = refusal(path).await;
        let expected = format!(
            "{} is not a folder that can be read ({reason}).",
            path.display()
        );
        assert_eq!(error.message, expected);
        assert_eq!(error.to_string(), expected);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_nobody_may_read_is_refused_with_the_systems_reason() {
    use std::os::unix::fs::PermissionsExt as _;
    if !permissions_apply() {
        return;
    }
    let temp = TempDir::new().expect("a temporary folder");
    let path = temp.path().join("chosen");
    fs::create_dir_all(path.join("inside")).expect("made");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");

    let error = refusal(&path).await;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");

    assert_eq!(
        error.message,
        format!(
            "{} is not a folder that can be read (Permission denied).",
            path.display()
        )
    );
}

#[test]
fn the_reason_loses_its_final_dots_and_spaces() {
    // Python's `reason.rstrip('. ')`: a Windows text ends with a full stop, which the sentence
    // would double.
    let path = Path::new("/media/usb");
    for (reason, shown) in [
        ("Permission denied", "Permission denied"),
        ("Access is denied.", "Access is denied"),
        ("The device is not ready. ", "The device is not ready"),
        ("it does not exist", "it does not exist"),
    ] {
        let error = FolderNotListable::new(path, reason);
        assert_eq!(
            error.message,
            format!("/media/usb is not a folder that can be read ({shown}).")
        );
    }
}

#[tokio::test]
async fn links_to_folders_are_folders() {
    // A link to a folder (a synced drive linked into the home folder) opens as a folder, so it is
    // listed by its own name. A link to a file, and a link to something gone, are not folders.
    let temp = TempDir::new().expect("a temporary folder");
    let home = temp.path().join("home");
    mkdirs(&home, &["Documents"]);
    let elsewhere = temp.path().join("Dropbox");
    fs::create_dir(&elsewhere).expect("made");
    link_dir(&elsewhere, &home.join("Dropbox"));
    fs::write(home.join("notes.md"), "a file\n").expect("written");
    link_file(&home.join("notes.md"), &home.join("latest.md"));
    link_dir(&temp.path().join("usb"), &home.join("Unplugged"));

    let (_, _, names) = listing(&home).await;

    assert_eq!(names, owned(&["Documents", "Dropbox"]));
}

#[cfg(unix)]
#[tokio::test]
async fn folder_names_that_are_not_utf8_are_left_out() {
    // Ruling (Python's Task 2 audit): a folder whose name is not UTF-8 ("Música" in Latin-1)
    // cannot be sent to the UI. It is left out; the same name written in UTF-8 is listed.
    use std::os::unix::ffi::OsStrExt as _;
    let temp = TempDir::new().expect("a temporary folder");
    let home = temp.path().join("home");
    mkdirs(&home, &["Documents"]);
    if fs::create_dir(home.join(std::ffi::OsStr::from_bytes(b"M\xfasica"))).is_err() {
        eprintln!("skipped: this file system refuses names that are not UTF-8");
        return;
    }
    mkdirs(&home, &["Música"]);

    let (_, _, names) = listing(&home).await;

    assert_eq!(names, owned(&["Documents", "Música"]));
}

// ---------------------------------------------------------------- homes

/// Runs the ignored test `test` of this binary in a child process, with `set` set and `removed`
/// removed from its environment. It must run and pass.
fn in_child(test: &str, set: &[(&str, &str)], removed: &[&str]) {
    let set: Vec<(&str, OsString)> = set
        .iter()
        .map(|(name, value)| (*name, OsString::from(value)))
        .collect();
    in_child_os(test, &set, removed);
}

/// As `in_child`, with values that need not be UTF-8.
fn in_child_os(test: &str, set: &[(&str, OsString)], removed: &[&str]) {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([test, "--exact", "--ignored", "--test-threads=1"]);
    command.env_remove("RUST_MIN_STACK").env(CHILD, "1");
    for name in removed {
        command.env_remove(name);
    }
    command.envs(set.iter().map(|(name, value)| (*name, value.as_os_str())));
    let output = command.output().expect("the test binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "{test} failed in a child process:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "{test} did not run in the child process:\n{stdout}"
    );
}

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// `/etc/passwd`'s entries as `(name, uid, home)`, comments and short lines left out.
#[cfg(unix)]
fn passwd() -> Vec<(String, String, String)> {
    let Ok(text) = fs::read_to_string("/etc/passwd") else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            (fields.len() >= 7).then(|| {
                (
                    fields[0].to_owned(),
                    fields[2].to_owned(),
                    fields[5].to_owned(),
                )
            })
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn the_home_is_home_from_the_environment() {
    in_child(
        "child_home_from_the_environment",
        &[("HOME", "/srv/learner/home")],
        &[],
    );
}

#[cfg(unix)]
#[test]
#[ignore = "run by the_home_is_home_from_the_environment, in a child process"]
fn child_home_from_the_environment() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("/srv/learner/home")));
}

#[cfg(unix)]
#[test]
fn an_empty_home_is_the_root() {
    // `posixpath.expanduser`: `userhome.rstrip('/')`, then `or '/'`.
    in_child("child_empty_home", &[("HOME", "")], &[]);
}

#[cfg(unix)]
#[test]
#[ignore = "run by an_empty_home_is_the_root, in a child process"]
fn child_empty_home() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("/")));
}

#[cfg(unix)]
#[test]
fn a_homes_trailing_slashes_go() {
    in_child(
        "child_home_with_slashes",
        &[("HOME", "/srv/learner//")],
        &[],
    );
}

#[cfg(unix)]
#[test]
#[ignore = "run by a_homes_trailing_slashes_go, in a child process"]
fn child_home_with_slashes() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("/srv/learner")));
}

#[cfg(unix)]
#[test]
fn a_home_that_is_not_utf8_is_kept_byte_for_byte() {
    // Python keeps the environment's bytes (`surrogateescape`), so `~` is the very folder `HOME`
    // names; a lossy reading would name another, which does not exist.
    use std::os::unix::ffi::OsStrExt as _;
    in_child_os(
        "child_home_not_utf8",
        &[(
            "HOME",
            std::ffi::OsStr::from_bytes(b"/srv/caf\xe9").to_owned(),
        )],
        &[],
    );
}

#[cfg(unix)]
#[test]
#[ignore = "run by a_home_that_is_not_utf8_is_kept_byte_for_byte, in a child process"]
fn child_home_not_utf8() {
    use std::os::unix::ffi::OsStrExt as _;
    if !is_child() {
        return;
    }
    assert_eq!(
        OsHomes.home(),
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(b"/srv/caf\xe9")))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn without_home_the_owner_of_proc_self_is_looked_up() {
    // Python fell back to `getpwuid(getuid())`; without libc, the uid is the owner of the
    // process's own `/proc` folder (the `/proc/self` link followed), and its home comes from
    // `/etc/passwd`. A uid that file does not list has no home (ruling).
    in_child("child_home_from_passwd", &[], &["HOME"]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run by without_home_the_owner_of_proc_self_is_looked_up, in a child process"]
fn child_home_from_passwd() {
    use std::os::unix::fs::MetadataExt as _;
    if !is_child() {
        return;
    }
    let uid = fs::metadata("/proc/self")
        .expect("/proc/self")
        .uid()
        .to_string();
    let expected = passwd()
        .into_iter()
        .find(|(_, listed, _)| *listed == uid)
        .map(|(_, _, home)| PathBuf::from(home));

    assert_eq!(OsHomes.home(), expected, "uid {uid}");
}

#[cfg(unix)]
#[test]
fn a_named_users_home_comes_from_etc_passwd() {
    // `~name`: the first entry of that name in `/etc/passwd`; a name it does not list has none.
    let entries = passwd();
    assert!(!entries.is_empty(), "/etc/passwd lists no user");
    let mut seen = std::collections::HashSet::new();
    for (name, _, home) in &entries {
        if seen.insert(name.clone()) {
            assert_eq!(OsHomes.user_home(name), Some(PathBuf::from(home)), "{name}");
        }
    }
    assert_eq!(OsHomes.user_home("no-such-learner-9f3a"), None);
}

#[cfg(windows)]
#[test]
fn the_home_is_the_user_profile() {
    in_child(
        "child_home_is_the_user_profile",
        &[("USERPROFILE", "C:\\Users\\ana"), ("USERNAME", "ana")],
        &[],
    );
}

#[cfg(windows)]
#[test]
#[ignore = "run by the_home_is_the_user_profile, in a child process"]
fn child_home_is_the_user_profile() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("C:\\Users\\ana")));
    assert_eq!(
        OsHomes.user_home("ana"),
        Some(PathBuf::from("C:\\Users\\ana"))
    );
    assert_eq!(
        OsHomes.user_home("bob"),
        Some(PathBuf::from("C:\\Users\\bob"))
    );
}

#[cfg(windows)]
#[test]
fn another_users_home_is_not_guessed_from_an_unusual_profile() {
    // `ntpath.expanduser`: when the profile is not named after the current user, another user's
    // home cannot be guessed from it.
    in_child(
        "child_home_unusual_profile",
        &[("USERPROFILE", "C:\\Users\\ana"), ("USERNAME", "someone")],
        &[],
    );
}

#[cfg(windows)]
#[test]
#[ignore = "run by another_users_home_is_not_guessed_from_an_unusual_profile, in a child process"]
fn child_home_unusual_profile() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("C:\\Users\\ana")));
    assert_eq!(OsHomes.user_home("bob"), None);
}

#[cfg(windows)]
#[test]
fn without_a_profile_the_home_is_homedrive_and_homepath() {
    in_child(
        "child_home_drive_and_path",
        &[("HOMEDRIVE", "D:"), ("HOMEPATH", "\\Homes\\ana")],
        &["USERPROFILE"],
    );
    in_child(
        "child_no_home",
        &[],
        &["USERPROFILE", "HOMEDRIVE", "HOMEPATH"],
    );
}

#[cfg(windows)]
#[test]
#[ignore = "run by without_a_profile_the_home_is_homedrive_and_homepath, in a child process"]
fn child_home_drive_and_path() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), Some(PathBuf::from("D:\\Homes\\ana")));
}

#[cfg(windows)]
#[test]
#[ignore = "run by without_a_profile_the_home_is_homedrive_and_homepath, in a child process"]
fn child_no_home() {
    if !is_child() {
        return;
    }
    assert_eq!(OsHomes.home(), None);
    assert_eq!(OsHomes.user_home("ana"), None);
}
