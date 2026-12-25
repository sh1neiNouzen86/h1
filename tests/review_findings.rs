//! Regressions for the bugs found in the review of the rebuild branch.

use std::path::PathBuf;

#[cfg(unix)]
#[test]
fn cli_restore_checks_first_and_prints_a_command_that_works() {
    use h1::versions::{GitVersions, Paths, Versions, Who};
    use std::process::Command;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("findings-cli-restore");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("scope/.git")).unwrap();
    std::fs::create_dir_all(dir.join("scope/sub")).unwrap();
    let scope = std::fs::canonicalize(dir.join("scope")).unwrap();
    let hash = h1::scope::fnv(scope.as_os_str().as_encoded_bytes());
    let state = dir.join(format!("home/scopes/scope-{hash:016x}"));
    let store = GitVersions::new(&scope, &state, Vec::new()).unwrap();
    std::fs::write(scope.join("a.txt"), "one\n").unwrap();
    let start = store
        .snapshot(&Who::new("u", 1), Paths::All, "start")
        .unwrap();
    let added = scope.join("it's new.txt");
    std::fs::write(&added, "new\n").unwrap();

    let run = |program: &str, args: &[&str]| {
        let h1 = PathBuf::from(env!("CARGO_BIN_EXE_h1"));
        let path = format!("{}:/usr/bin:/bin", h1.parent().unwrap().display());
        let out = Command::new(program)
            .args(args)
            .current_dir(scope.join("sub"))
            .env_clear()
            .env("PATH", path)
            .env("HOME", &dir)
            .env("H1_HOME", dir.join("home"))
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    let h1 = env!("CARGO_BIN_EXE_h1");

    let (ok, _) = run(h1, &["restore", "0000000000"]);
    assert!(!ok);
    let (ok, _) = run(h1, &["restore", &start.0, "--", "../../outside"]);
    assert!(!ok);
    let log = store.log(&Who::new("", 0)).unwrap();
    assert_eq!(log.len(), 1, "a refused restore left a version behind");

    let (ok, out) = run(h1, &["restore", &start.0]);
    assert!(ok, "{out}");
    let command = out.lines().find(|l| l.starts_with("  h1 restore")).unwrap();
    let (ok, out) = run("/bin/sh", &["-c", command]);
    assert!(ok, "{out}");
    assert!(!added.exists(), "the printed command missed: {command}");
}
