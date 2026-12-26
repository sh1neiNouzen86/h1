//! The version store end to end: versions of a made-up scope, what they are
//! called, and getting work back from them.

use h1::versions::{GitVersions, Paths, VersionId, Versions, Who};
use std::fs;
use std::path::{Path, PathBuf};

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("versions-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("scope")).unwrap();
    dir
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn open(dir: &Path) -> (GitVersions, PathBuf) {
    let scope = dir.join("scope");
    let store = GitVersions::new(&scope, &dir.join("state"), Vec::new()).unwrap();
    (store, scope)
}

fn take(store: &GitVersions, unit: &str, why: &str) -> VersionId {
    store.snapshot(&Who::new(unit, 1), Paths::All, why).unwrap()
}

#[test]
fn exact_restore_removes_newer_files_and_undo_brings_them_back() {
    let dir = folder("restore-exact");
    let (store, scope) = open(&dir);
    fs::write(scope.join("a.txt"), "one\n").unwrap();
    let start = take(&store, "u", "start");
    // A power cut during a snapshot leaves git's lock files behind. Later
    // snapshots clear them and go on.
    for index in fs::read_dir(dir.join("state/index")).unwrap() {
        let mut lock = index.unwrap().path().into_os_string();
        lock.push(".lock");
        fs::write(lock, "").unwrap();
    }
    fs::write(scope.join("a.txt"), "two\n").unwrap();
    fs::write(scope.join("b.txt"), "new\n").unwrap();
    fs::create_dir_all(scope.join("sub")).unwrap();
    fs::write(scope.join("sub/c.txt"), "deep\n").unwrap();
    let before = take(&store, "u", "before restore");
    // Not held by `before`, so an exact restore must leave it alone:
    // restoring `before` could not bring it back.
    fs::write(scope.join("untracked.txt"), "keep\n").unwrap();

    let removed = store.restore_exact(&start, &before).unwrap();
    assert_eq!(removed, ["b.txt", "sub/c.txt"]);
    assert_eq!(read(&scope.join("a.txt")), "one\n");
    assert!(!scope.join("b.txt").exists());
    assert!(!scope.join("sub/c.txt").exists());
    assert_eq!(read(&scope.join("untracked.txt")), "keep\n");

    // Undo: the removed files were in the before version.
    store.restore(&before, &[]).unwrap();
    assert_eq!(read(&scope.join("a.txt")), "two\n");
    assert_eq!(read(&scope.join("b.txt")), "new\n");
    assert_eq!(read(&scope.join("sub/c.txt")), "deep\n");
}

#[cfg(unix)]
#[test]
fn restore_never_writes_or_removes_through_a_link() {
    let dir = folder("restore-link");
    let (store, scope) = open(&dir);
    fs::create_dir_all(scope.join("d")).unwrap();
    fs::write(scope.join("d/x"), "versioned\n").unwrap();
    let start = take(&store, "u", "start");

    // The folder is swapped for a link leading out of the scope.
    let outside = dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("x"), "mine\n").unwrap();
    fs::write(outside.join("y"), "mine too\n").unwrap();
    fs::remove_dir_all(scope.join("d")).unwrap();
    std::os::unix::fs::symlink(&outside, scope.join("d")).unwrap();

    assert!(store.restore(&start, &[]).is_err());
    assert!(store.restore(&start, &[scope.join("d/x")]).is_err());
    // Not in the version: restoring that path would remove it.
    assert!(store.restore(&start, &[scope.join("d/y")]).is_err());
    assert_eq!(read(&outside.join("x")), "mine\n");
    assert_eq!(read(&outside.join("y")), "mine too\n");
}

#[cfg(unix)]
#[test]
fn a_refused_restore_changes_nothing() {
    let dir = folder("restore-refused");
    let (store, scope) = open(&dir);
    fs::write(scope.join("a.txt"), "one\n").unwrap();
    fs::create_dir(scope.join("d")).unwrap();
    fs::write(scope.join("d/x"), "versioned\n").unwrap();
    let start = take(&store, "u", "start");
    fs::write(scope.join("a.txt"), "two\n").unwrap();
    let outside = dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("x"), "mine\n").unwrap();
    fs::remove_dir_all(scope.join("d")).unwrap();
    std::os::unix::fs::symlink(&outside, scope.join("d")).unwrap();

    assert!(store.restore(&start, &[]).is_err());
    // The refusal is for d/x; a.txt sorts first and must not have
    // been rewritten on the way to it.
    assert_eq!(read(&scope.join("a.txt")), "two\n");
    assert_eq!(read(&outside.join("x")), "mine\n");
}

#[test]
fn a_refused_exact_restore_removes_nothing() {
    let dir = folder("restore-exact-refused");
    let (store, scope) = open(&dir);
    fs::write(scope.join("a.txt"), "one\n").unwrap();
    fs::write(scope.join("thing"), "file\n").unwrap();
    let start = take(&store, "u", "start");
    fs::write(scope.join("a.txt"), "two\n").unwrap();
    fs::remove_file(scope.join("thing")).unwrap();
    fs::create_dir(scope.join("thing")).unwrap();
    fs::write(scope.join("thing/inner.txt"), "inner\n").unwrap();
    let before = take(&store, "u", "before restore");
    // Untracked, so the folder cannot become the file `thing` again:
    // the exact restore must refuse before removing or rewriting.
    fs::write(scope.join("thing/keep.txt"), "keep\n").unwrap();

    assert!(store.restore_exact(&start, &before).is_err());
    assert_eq!(read(&scope.join("a.txt")), "two\n");
    assert_eq!(read(&scope.join("thing/inner.txt")), "inner\n");
    assert_eq!(read(&scope.join("thing/keep.txt")), "keep\n");
}

#[test]
fn restore_never_removes_a_file_no_version_could_hold() {
    let dir = folder("restore-unversioned");
    let scope = dir.join("scope");
    let secret = "hunter2-secret".to_string();
    let store = GitVersions::new(&scope, &dir.join("state"), vec![secret.clone()]).unwrap();
    fs::write(scope.join("a.txt"), "one\n").unwrap();
    fs::write(scope.join(".gitignore"), "ignored.db\nbuild/\n").unwrap();
    let start = take(&store, "u", "start");

    fs::create_dir_all(scope.join("build")).unwrap();
    fs::create_dir_all(scope.join("inner/.git")).unwrap();
    let held = [
        ".env",
        "prod.env",
        "ignored.db",
        "build/out",
        "token.txt",
        "inner/file",
    ];
    for name in held {
        fs::write(scope.join(name), format!("{secret}\n")).unwrap();
    }
    for name in held {
        let refused = store.restore(&start, &[scope.join("a.txt"), scope.join(name)]);
        assert!(refused.is_err(), "{name} was not refused");
        assert!(scope.join(name).exists(), "{name} was removed");
    }
}

#[test]
fn a_file_ignored_later_leaves_versions_and_is_not_overwritten() {
    let dir = folder("ignored-later");
    let (store, scope) = open(&dir);
    fs::write(scope.join("late.log"), "old\n").unwrap();
    let first = take(&store, "u", "start");
    fs::write(scope.join(".gitignore"), "late.log\n").unwrap();
    fs::write(scope.join("late.log"), "new\n").unwrap();
    let second = take(&store, "u", "tool edit");
    // What `first` holds and `second` does not.
    assert_eq!(store.added(&second, &first).unwrap(), ["late.log"]);

    // No version holds "new", so nothing may write over it.
    assert!(store.restore(&first, &[]).is_err());
    assert!(store.restore(&first, &[scope.join("late.log")]).is_err());
    assert!(store.restore_exact(&first, &second).is_err());
    assert_eq!(read(&scope.join("late.log")), "new\n");
    assert!(
        scope.join(".gitignore").exists(),
        "a refusal changed things"
    );
}
