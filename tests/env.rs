//! Suite 1: resolve, check and diff the environment per scope.

use h1::env::{Request, Spec, Vars, diff, resolve};
use std::path::{Path, PathBuf};

fn scope(name: &str, bp: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("env-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("h1.bp"), bp).unwrap();
    std::fs::write(dir.join(".env"), "FROM_FILE='x y'\nSHARED=file\n# c\n").unwrap();
    dir
}

fn vars(pairs: &[(&str, &str)]) -> Vars {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn resolves_in_order_and_hides_secrets() {
    let dir = scope(
        "resolve",
        r#"env {
             dotenv = [".env"]
             set = { OUT = "${scope}/out", HOME_COPY = "${env.HOME}" }
           }"#,
    );
    let spec = Spec::for_scope(&dir).unwrap();
    let process = vars(&[
        ("HOME", "/h"),
        ("SHARED", "process"),
        ("API_TOKEN", "hunter2"),
        ("DB", "postgres://u:pw@host/db"),
        ("CLAUDECODE", "1"),
    ]);
    let r = resolve(Request {
        scope: &dir,
        process: &process,
        spec: &spec,
        probe: false,
    });

    assert_eq!(r.vars["FROM_FILE"].value, "x y");
    assert_eq!(r.vars["SHARED"].value, "process", "process beats dotenv");
    assert_eq!(r.vars["HOME_COPY"].value, "/h");
    assert_eq!(r.vars["OUT"].value, format!("{}/out", dir.display()));
    assert_eq!(r.vars["H1_SCOPE"].value, dir.display().to_string());

    let shown = serde_json::to_string(&r.masked()).unwrap();
    assert!(!shown.contains("hunter2") && !shown.contains("u:pw"));
    let child = r.child_env();
    assert_eq!(child["API_TOKEN"], "hunter2");
    assert!(!child.contains_key("CLAUDECODE"), "parent agent leaked");
}

#[test]
fn check_reports_what_is_missing() {
    let dir = scope(
        "check",
        r#"env { require = ["NEEDED"] tools = ["no-such-tool-h1"] }"#,
    );
    let spec = Spec::for_scope(&dir).unwrap();
    let r = resolve(Request {
        scope: &dir,
        process: &vars(&[("PATH", "/usr/bin")]),
        spec: &spec,
        probe: false,
    });
    assert_eq!(
        r.problems,
        [
            "required variable NEEDED is not set",
            "tool no-such-tool-h1 is not on PATH"
        ]
    );
    // A tool that is there in the wrong version is missing too.
    let dir = scope(
        "version",
        r#"env { tools = ["faketool@1.2", "faketool>=2"] }"#,
    );
    let tool = dir.join("faketool");
    std::fs::write(&tool, "#!/bin/sh\necho faketool v1.2.9\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", dir.display());
    let r = resolve(Request {
        scope: &dir,
        process: &vars(&[("PATH", &path)]),
        spec: &Spec::for_scope(&dir).unwrap(),
        probe: true,
    });
    assert_eq!(
        r.problems,
        ["tool faketool is \"faketool v1.2.9\", the scope wants faketool>=2"]
    );
    let bad = scope("typo", "env { requre = [] }");
    assert!(Spec::for_scope(&bad).unwrap_err().contains("requre"));
}

#[test]
fn diff_is_per_scope() {
    let a = scope("diff-a", "env { set = { MODE = \"a\" } }");
    let b = scope("diff-b", "env { set = { MODE = \"b\" } }");
    let process = vars(&[("PATH", "/usr/bin")]);
    let get = |dir: &Path| {
        resolve(Request {
            scope: dir,
            process: &process,
            spec: &Spec::for_scope(dir).unwrap(),
            probe: false,
        })
    };
    assert!(diff(&get(&a), &get(&a)).is_empty());
    let lines = diff(&get(&a), &get(&b));
    assert!(
        lines.contains(&"~ var MODE: a -> b".to_string()),
        "{lines:?}"
    );
    assert!(lines.iter().any(|l| l.starts_with("~ scope:")));
}
