//! Suite 1: resolve, check and diff the environment per scope.

use h1::env::{Request, Spec, Vars, diff, resolve, search};
use h1::plan::{Input, build};
use h1::secrets::Store;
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

/// Each way of being wrong is named; none of them yields a quiet wrong value.
#[test]
fn broken_declarations_are_named() {
    let break_it = |name: &str, bp: &str, dotenv: &str, want: &str| {
        let dir = scope(&format!("broken-{name}"), bp);
        std::fs::write(dir.join(".env"), dotenv).unwrap();
        let problems = match Spec::for_scope(&dir) {
            Err(e) => vec![e],
            Ok(spec) => {
                resolve(Request {
                    scope: &dir,
                    process: &vars(&[("PATH", "/usr/bin:/bin")]),
                    spec: &spec,
                    probe: true,
                })
                .problems
            }
        };
        assert!(
            problems.iter().any(|p| p.contains(want)),
            "{name}: wanted `{want}` in {problems:?}"
        );
        assert!(!problems.join(" ").contains("s3cret"), "{name} leaked");
    };
    let d = r#"env { dotenv = [".env"] }"#;
    break_it("syntax", "env { set = ", "", "line 1");
    break_it("unknown", "env { sett = {} }", "", "`sett`");
    break_it("type", "env { require = \"A\" }", "", "`require` must be");
    break_it("login", "env { login = \"maybe\" }", "", "`login` must be");
    break_it("require", "env { require = [\"A\"] }", "", "A is not set");
    break_it(
        "empty",
        "env { require = [\"A\"] set = { A = \"\" } }",
        "",
        "A is not set",
    );
    break_it(
        "unset",
        "env { require = [\"PATH\"] unset = [\"PATH\"] }",
        "",
        "PATH is not set",
    );
    break_it(
        "ref",
        "env { set = { B = \"${env.NOPE}/x\" } }",
        "",
        "${env.NOPE}",
    );
    break_it("word", "env { set = { B = \"${nope}\" } }", "", "${nope}");
    break_it(
        "name",
        "env { set = { \"a b\" = \"1\" } }",
        "",
        "not a variable name",
    );
    break_it(
        "tool",
        "env { tools = [\"no-such-h1\"] }",
        "",
        "not on PATH",
    );
    break_it(
        "version",
        "env { tools = [\"git>=999\"] }",
        "",
        "wants git>=999",
    );
    break_it(
        "rule",
        "env { tools = [\"git>=x\"] }",
        "",
        "no version number",
    );
    break_it(
        "account",
        "env { anchors = [\"forge.invalid/x\"] }",
        "",
        "not logged in",
    );
    break_it("nofile", "env { dotenv = [\"gone\"] }", "", "dotenv");
    break_it("noequals", d, "s3cret", "line 1 is not NAME=value");
    break_it("badkey", d, "1A=s3cret", "not a variable name");
    break_it("open", d, "A=\"s3cret", "never closes");
    break_it("trail", d, "A=\"s3cret\" x", "after its closing quote");
    break_it("dotref", d, "A=${NOPE}s3cret", "${NOPE}");
}

#[test]
fn dotenv_values_and_secrets() {
    let dir = scope(
        "values",
        r#"env { dotenv = [".env"] set = { BIN = "${env.BASE}/bin" AUTHED = "u ${env.DB_PASS}" } }"#,
    );
    std::fs::write(
        dir.join(".env"),
        "BASE=/opt\nPORT=80 # web\nHERE=${BASE}/x\nTWO=\"a\\nb\"\nRAW='${BASE} # kept'\n\
         DB_PASS=pass-one\n",
    )
    .unwrap();
    let get = |token: &str| {
        resolve(Request {
            scope: &dir,
            process: &vars(&[
                ("GITHUB_PAT", token),
                ("SENTRY_DSN", "https://abc@sentry.invalid/1"),
                ("HTTP_AUTH", "basic-zzz"),
                ("MYSQL_PWD", "mysql-zzz"),
                ("PWD", "/somewhere"),
            ]),
            spec: &Spec::for_scope(&dir).unwrap(),
            probe: false,
        })
    };
    let r = get("first-token");
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    let value = |k: &str| r.vars[k].value.as_str();
    assert_eq!(
        (
            value("BIN"),
            value("PORT"),
            value("HERE"),
            value("TWO"),
            value("RAW")
        ),
        ("/opt/bin", "80", "/opt/x", "a\nb", "${BASE} # kept")
    );
    let shown = serde_json::to_string(&r.masked()).unwrap();
    let saved = serde_json::to_string(&r.snapshot(b"key")).unwrap();
    for secret in [
        "first-token",
        "abc@sentry",
        "basic-zzz",
        "mysql-zzz",
        "pass-one",
    ] {
        assert!(
            !shown.contains(secret) && !saved.contains(secret),
            "{secret}"
        );
    }
    assert!(shown.contains("/somewhere"));
    // A changed secret shows as changed, and still not its value.
    let lines = diff(&r.snapshot(b"key"), &get("second-token").snapshot(b"key"));
    assert_eq!(lines, ["~ var GITHUB_PAT: <secret> -> <secret>"]);
    let across = diff(&r.snapshot(b"key"), &r.snapshot(b"other"));
    assert!(across.iter().all(|l| l.starts_with('?')), "{across:?}");
}

/// The real binary from a shell with nothing set: same place for its state,
/// nothing written into the project.
#[test]
fn an_empty_shell_leaves_the_project_alone() {
    let dir = scope("empty-shell", "env {}");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(["ls"])
        .env_clear()
        .current_dir(&dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("nothing is running"), "{said}");
    assert!(!dir.join(".h1").exists());
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(["env", "--json"])
        .env_clear()
        .env("H1_HOME", dir.join("home"))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn logs_pack_read_and_verify_every_byte() {
    use std::os::unix::fs::PermissionsExt;
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("logs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let source = root.join("source");
    std::fs::create_dir_all(source.join("sub")).unwrap();
    let odd: Vec<u8> = vec![0, 255, 10, 13, 0x80, b'x', 0];
    std::fs::write(source.join("empty.log"), b"").unwrap();
    std::fs::write(source.join("odd.bin"), &odd).unwrap();
    std::fs::write(source.join("name with spaces.log"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(
        source.join("sub/secret.log"),
        "a hunter2-secret b hunter2-secret",
    )
    .unwrap();
    let out = root.join("cold/run.h1log.zst");
    let index = h1::logs::pack(&source, &out, &["hunter2-secret".to_string()]).unwrap();
    assert_eq!(
        std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let dir_mode = std::fs::metadata(out.parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o777, 0o700);
    assert_eq!(index.entries.len(), 4);
    assert_eq!(h1::logs::index(&out).unwrap().entries[0].name, "empty.log");
    assert_eq!(h1::logs::read(&out, "empty.log").unwrap(), Vec::<u8>::new());
    assert_eq!(h1::logs::read(&out, "odd.bin").unwrap(), odd);
    assert_eq!(
        h1::logs::read(&out, "name with spaces.log").unwrap(),
        b"one\ntwo\nthree\n".to_vec()
    );
    assert_eq!(
        h1::logs::read(&out, "sub/secret.log").unwrap(),
        b"a <secret> b <secret>".to_vec()
    );
    assert_eq!(
        h1::logs::tail(&out, "name with spaces.log", 2).unwrap(),
        b"two\nthree\n".to_vec()
    );
    h1::logs::verify(&out).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    let scratch = root.join("scratch.zst");
    for pos in 0..bytes.len() {
        let mut flipped = bytes.clone();
        flipped[pos] ^= 1;
        std::fs::write(&scratch, &flipped).unwrap();
        assert!(h1::logs::verify(&scratch).is_err(), "flip at {pos}");
        std::fs::write(&scratch, &bytes[..pos]).unwrap();
        assert!(h1::logs::verify(&scratch).is_err(), "cut at {pos}");
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// Every file under `dir`, so a test can look for a value left in the clear.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            match entry.file_type().unwrap() {
                t if t.is_dir() => left.push(entry.path()),
                t if t.is_file() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found
}

/// gpg in the store's own folder, given the passphrase the owner would type.
fn typed_gpg(home: &Path, args: &[&str]) {
    let status = std::process::Command::new("gpg")
        .arg("--homedir")
        .arg(home.join("secrets/gpg"))
        .args(["--batch", "--quiet", "--pinentry-mode", "loopback"])
        .args(["--passphrase", "made-up-passphrase"])
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("the secret store needs gpg");
    assert!(status.success(), "gpg {args:?}");
}

#[test]
fn stored_secrets_stay_locked_until_a_plan_that_lists_them() {
    // Short: gpg's agent socket may have to live under it.
    let home = std::env::temp_dir().join(format!("h1s-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let store = Store::at(&home);
    assert!(store.set("API_KEY", "too-early").is_err(), "no key yet");
    std::fs::create_dir_all(home.join("secrets/gpg")).unwrap();
    std::fs::set_permissions(
        home.join("secrets/gpg"),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    typed_gpg(
        &home,
        &[
            "--quick-generate-key",
            "h1 secret store",
            "future-default",
            "default",
            "never",
        ],
    );
    store.lock();
    assert!(store.ready());

    // Storing needs no passphrase.
    store.set("API_KEY", "made-up-value-one").unwrap();
    store.set("OTHER_KEY", "made-up-value-two").unwrap();
    assert!(store.set("../escape", "x").is_err());
    assert_eq!(store.names(), ["API_KEY", "OTHER_KEY"]);
    for file in files(&home) {
        let bytes = std::fs::read(&file).unwrap();
        assert!(
            !bytes.windows(13).any(|w| w == b"made-up-value"),
            "plain value in {}",
            file.display()
        );
    }

    // Reading does, and the passphrase is gone right after.
    let wanted = ["API_KEY".to_owned()];
    assert!(store.open(&wanted, false).is_err(), "locked");
    let file = home.join("secrets/API_KEY.gpg");
    typed_gpg(&home, &["--decrypt", file.to_str().unwrap()]);
    let values = store.open(&wanted, false).unwrap();
    assert_eq!(values["API_KEY"], "made-up-value-one");
    assert!(store.open(&wanted, false).is_err(), "forgotten");

    // A scope sees the names, and nothing it starts sees a value.
    let dir = scope(
        "store",
        r#"env { require = ["API_KEY"] set = { COPY = "${env.OTHER_KEY}" } }"#,
    );
    let process = vars(&[("H1_HOME", home.to_str().unwrap()), ("PATH", "/usr/bin")]);
    let r = resolve(Request {
        scope: &dir,
        process: &process,
        spec: &Spec::for_scope(&dir).unwrap(),
        probe: false,
    });
    assert!(r.vars["API_KEY"].locked && r.vars["API_KEY"].source == "store");
    assert!(!r.child_env().contains_key("API_KEY"));
    assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    assert!(r.problems[0].contains("in the secret store"));

    // A plan grants by name: one production gets the value, the other nothing.
    let plain = scope("store-plan", "");
    let (mut plan, _) = build(Input {
        file: &plain.join("t.bp"),
        text: r#"
            production "granted" { run = ["true"] secrets = ["API_KEY"] }
            production "other" { run = ["true"] }
        "#,
        scope: &plain,
        process: &process,
        vars: &Vars::new(),
        probe: false,
    })
    .unwrap();
    assert_eq!(plan.locked, ["API_KEY"]);
    assert_eq!(plan.withheld, ["OTHER_KEY"]);
    assert!(plan.granted.is_empty(), "nothing is read to build a plan");
    plan.unlock(values);
    let of = |plan: &h1::plan::Plan, name: &str| {
        let p = plan.productions.iter().find(|p| p.name == name).unwrap();
        plan.env_for(&p.secrets)
    };
    assert_eq!(of(&plan, "granted")["API_KEY"], "made-up-value-one");
    assert!(!of(&plan, "other").contains_key("API_KEY"));
    assert!(plan.secrets.contains(&"made-up-value-one".to_owned()));

    // What is already set wins over the store.
    let mut set = process.clone();
    set.insert("API_KEY".into(), "from-the-shell".into());
    let r = resolve(Request {
        scope: &dir,
        process: &set,
        spec: &Spec::default(),
        probe: false,
    });
    assert_eq!(r.vars["API_KEY"].value, "from-the-shell");
    assert!(!r.vars["API_KEY"].locked);

    assert!(store.remove("API_KEY").unwrap());
    assert!(!store.remove("API_KEY").unwrap());
    store.lock();
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn a_kept_passphrase_opens_the_store_unasked() {
    use std::os::unix::fs::PermissionsExt;
    // Short: gpg's agent socket may have to live under it.
    let home = std::env::temp_dir().join(format!("h1k-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("secrets/gpg")).unwrap();
    std::fs::set_permissions(
        home.join("secrets/gpg"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    typed_gpg(
        &home,
        &[
            "--quick-generate-key",
            "h1 secret store",
            "future-default",
            "default",
            "never",
        ],
    );
    let script = home.join("sealer.sh");
    std::fs::write(
        &script,
        "while [ $# -gt 0 ]; do case $1 in encrypt) exec base64 ;; decrypt) exec base64 -d < \"$2\" ;; esac; shift; done\nexit 1\n",
    )
    .unwrap();
    let store = Store::at(&home).sealed_by(&["sh", script.to_str().unwrap()]);
    store.lock();
    assert!(store.ready());
    store.set("API_KEY", "made-up-value-one").unwrap();

    assert!(store.keep("wrong").is_err(), "wrong passphrase");
    assert!(!store.kept());
    store.keep("made-up-passphrase").unwrap();
    assert!(store.kept());
    let cred = home.join("secrets/passphrase.cred");
    let mode = std::fs::metadata(&cred).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let wanted = ["API_KEY".to_owned()];
    for _ in 0..2 {
        let values = store.open(&wanted, false).unwrap();
        assert_eq!(values["API_KEY"], "made-up-value-one");
    }
    assert!(store.forget().unwrap());
    assert!(!store.kept());
    assert!(store.open(&wanted, false).is_err(), "forgotten");
    assert!(!store.forget().unwrap());

    // A resume can tell the plan changed by its digest.
    let dir = scope("kept-plan", "");
    let process = vars(&[("PATH", "/usr/bin")]);
    let digest = |text: &str| {
        build(Input {
            file: &dir.join("t.bp"),
            text,
            scope: &dir,
            process: &process,
            vars: &Vars::new(),
            probe: false,
        })
        .unwrap()
        .0
        .digest
    };
    let one = digest("production \"one\" { run = [\"true\"] }");
    let two = digest("production \"two\" { run = [\"true\"] }");
    assert_eq!(one.len(), 64);
    assert_ne!(one, two);

    store.lock();
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn a_colour_is_not_a_secret_whatever_its_name() {
    assert!(!h1::env::is_secret("GUM_LOG_KEY_FOREGROUND", "#0d0807"));
    assert!(h1::env::is_secret("API_KEY", "#not-a-colour-1"));
}

#[test]
fn every_command_on_path_can_be_found() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scope("tools", "");
    let bin = dir.join("bin");
    let later = dir.join("later");
    for (folder, name, mode) in [
        (&bin, "zz-frobnicate", 0o755),
        (&bin, "frob", 0o755),
        (&bin, "zz-frob-notes", 0o644),
        (&later, "frob", 0o755),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        let file = folder.join(name);
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), later.display());
    let env = vars(&[("PATH", &path)]);
    let found: Vec<(String, PathBuf)> = search("frob", &env)
        .into_iter()
        .map(|f| (f.name, f.path))
        .collect();
    // The exact name first, the first folder wins, and a plain file is no command.
    assert_eq!(
        found,
        [
            ("frob".to_owned(), bin.join("frob")),
            ("zz-frobnicate".to_owned(), bin.join("zz-frobnicate")),
        ]
    );
    assert!(search("no-such-word-h1", &env).is_empty());
}

#[test]
fn editor_nvim_writes_keeps_and_overwrites_on_force() {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("editor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("nvim");
    let run = |args: &[&str], extra_env: &[(&str, &str)]| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_h1"));
        cmd.args(args).env_clear();
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    };

    // First install creates folders and writes all three files.
    let dir_str = dir.to_str().unwrap();
    let out = run(&["editor", "nvim", "--dir", dir_str], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let files = [
        (
            "ftdetect/bp.lua",
            include_str!("../editors/nvim/ftdetect/bp.lua"),
        ),
        (
            "syntax/battleplan.vim",
            include_str!("../editors/nvim/syntax/battleplan.vim"),
        ),
        (
            "ftplugin/battleplan.vim",
            include_str!("../editors/nvim/ftplugin/battleplan.vim"),
        ),
    ];
    for (rel, want) in files {
        let path = dir.join(rel);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
        assert!(
            stdout.contains(&format!("written    {}", path.display())),
            "{stdout}"
        );
    }

    // Second install reports every file unchanged.
    let out = run(&["editor", "nvim", "--dir", dir_str], &[]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for (rel, _) in files {
        let path = dir.join(rel);
        assert!(
            stdout.contains(&format!("unchanged  {}", path.display())),
            "{stdout}"
        );
    }

    // A modified file is kept unless --force is given.
    let syntax = dir.join("syntax/battleplan.vim");
    std::fs::write(&syntax, "\" local edit\n").unwrap();
    let out = run(&["editor", "nvim", "--dir", dir_str], &[]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("kept       {}", syntax.display())),
        "{stdout}"
    );
    assert_eq!(std::fs::read_to_string(&syntax).unwrap(), "\" local edit\n");

    let out = run(&["editor", "nvim", "--dir", dir_str, "--force"], &[]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("written    {}", syntax.display())),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(&syntax).unwrap(),
        include_str!("../editors/nvim/syntax/battleplan.vim")
    );

    // Default target honours XDG_CONFIG_HOME.
    let xdg = root.join("xdg");
    let out = run(
        &["editor", "nvim"],
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(xdg.join("nvim/ftdetect/bp.lua").is_file());

    // Refused inside a unit.
    let unit_dir = root.join("unit-nvim");
    let out = run(
        &["editor", "nvim", "--dir", unit_dir.to_str().unwrap()],
        &[("H1_UNIT", "worker-1")],
    );
    assert!(!out.status.success());
    assert!(!unit_dir.exists());

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn packed_logs_mask_planted_secrets() {
    let dir = scope("log-mask", "");
    let source = dir.join("run");
    std::fs::create_dir_all(&source).unwrap();
    let known = "planted-known-value-123456";
    let lines = [
        "ordinary line stays".to_string(),
        "MODE=fast TOKEN_COUNT=42".to_string(),
        format!("env {known} store planted-store-value-abcdef signin planted-signin-key-987654"),
        "MY_API_KEY=planted-assignment-value".to_string(),
        "ALREADY_API_KEY=<secret>".to_string(),
        "{\"api_key\": \"planted-json-value-123\"}".to_string(),
        "Authorization: Bearer planted-bearer-token-123".to_string(),
        "Authorization: Basic plantedbasic123456".to_string(),
        "Cookie: session=planted-cookie-value; theme=dark".to_string(),
        "postgres://user:planted-url-password@host/db".to_string(),
        "sk-plantedtoken123456 ghp_plantedtoken123456 AKIAPLANTED123456789".to_string(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJwbGFudGVkIn0.plantedSignature123".to_string(),
        "-----BEGIN PRIVATE KEY-----".to_string(),
        "plantedpemBody123456789".to_string(),
        "-----END PRIVATE KEY-----".to_string(),
        "planted\\u002dknown-value-123456".to_string(),
        "planted%2Dstore%2Dvalue%2Dabcdef".to_string(),
        "planted-known-".to_string(),
        "  value-123456".to_string(),
    ];
    std::fs::write(source.join("screen.txt"), lines.join("\n")).unwrap();
    let out = dir.join("run.pack");
    let _ = std::fs::remove_file(&out);
    let secrets = vec![
        known.to_string(),
        "planted-store-value-abcdef".to_string(),
        "planted-signin-key-987654".to_string(),
    ];
    h1::logs::pack(&source, &out, &secrets).unwrap();
    h1::logs::verify(&out).unwrap();
    let shown = String::from_utf8(h1::logs::read(&out, "screen.txt").unwrap()).unwrap();
    let raw = std::fs::read(&out).unwrap();
    for planted in [
        "planted-known",
        "planted-store",
        "planted-signin",
        "planted-assignment",
        "planted-json",
        "planted-bearer",
        "plantedbasic",
        "planted-cookie",
        "planted-url-password",
        "sk-planted",
        "ghp_planted",
        "AKIAPLANTED",
        "eyJhbGci",
        "plantedpem",
    ] {
        assert!(!shown.contains(planted), "{planted} leaked in {shown}");
        assert!(
            !raw.windows(planted.len()).any(|w| w == planted.as_bytes()),
            "{planted} in raw pack"
        );
    }
    assert!(shown.contains("ordinary line stays"));
    assert!(shown.contains("MODE=fast TOKEN_COUNT=42"), "{shown}");
    assert!(shown.contains("<secret>"));
    assert!(shown.contains("ALREADY_API_KEY=<secret>"), "{shown}");
    assert!(!shown.contains("<secret>>"), "{shown}");
}
