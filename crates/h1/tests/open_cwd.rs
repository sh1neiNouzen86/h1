//! `h1 open --cwd DIR` refuses a directory that does not exist instead of starting elsewhere.

use std::process::Command;

#[test]
fn open_refuses_a_missing_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("not-there");
    let out = Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(["open", "--detached", "-n", "cwd-probe", "--cwd"])
        .arg(&missing)
        .args(["--", "cat"])
        .env("H1_DIR", dir.path())
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "open must fail for a missing cwd");
    assert!(err.contains("does not exist"), "{err}");
    let list = Command::new(env!("CARGO_BIN_EXE_h1"))
        .arg("list")
        .env("H1_DIR", dir.path())
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&list.stdout).contains("cwd-probe"),
        "no session may start"
    );
}
