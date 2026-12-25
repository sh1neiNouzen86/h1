//! h1-lib end to end, against a made-up home. Never the real one.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    h1_home: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!("h1-lib-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        let h1_home = base.join("h1-home");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&h1_home).unwrap();
        Self {
            base,
            home,
            h1_home,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[])
    }

    fn run_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_h1-lib"));
        cmd.args(args)
            .env("HOME", &self.home)
            .env("H1_HOME", &self.h1_home)
            .env_remove("H1_UNIT")
            .env_remove("H1_SCOPE")
            .env_remove("XDG_STATE_HOME");
        for (name, value) in extra {
            cmd.env(name, value);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "h1-lib {args:?} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn put(path: &Path, bytes: &[u8], mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// One alpha skill: nested folders, a run bit, a symlink, a credential file.
fn alpha(root: &Path, skill: &[u8]) {
    put(&root.join("SKILL.md"), skill, 0o644);
    put(
        &root.join("nested/deep/data.bin"),
        &[0, 1, 2, 250, 255, b'\n'],
        0o644,
    );
    put(
        &root.join("scripts/run.sh"),
        b"#!/bin/sh\necho alpha\n",
        0o755,
    );
    symlink("nested/deep/data.bin", root.join("link")).unwrap();
    put(
        &root.join(".env"),
        b"MADE_UP_TOKEN=not-a-real-secret\n",
        0o600,
    );
}

type Snapshot = BTreeMap<String, (String, Vec<u8>, u32)>;

fn snapshot(root: &Path) -> Snapshot {
    fn walk(dir: &Path, root: &Path, out: &mut Snapshot) {
        let mut paths: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        paths.sort();
        for path in paths {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let md = fs::symlink_metadata(&path).unwrap();
            let mode = md.permissions().mode() & 0o777;
            if md.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(
                    rel,
                    (
                        "link".into(),
                        target.as_os_str().as_encoded_bytes().to_vec(),
                        mode,
                    ),
                );
            } else if md.is_dir() {
                out.insert(rel, ("dir".into(), Vec::new(), mode));
                walk(&path, root, out);
            } else {
                out.insert(rel, ("file".into(), fs::read(&path).unwrap(), mode));
            }
        }
    }
    let mut out = Snapshot::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn import_ls_show_log_export_verify() {
    let fx = Fixture::new("main");
    // Equal copies under claude and agents; a differing copy under codex.
    alpha(
        &fx.home.join(".claude/skills/alpha"),
        b"# Alpha\nshared text\n",
    );
    alpha(
        &fx.home.join(".agents/skills/alpha"),
        b"# Alpha\nshared text\n",
    );
    alpha(
        &fx.home.join(".codex/skills/alpha"),
        b"# Alpha\ncodex text\n",
    );
    let beta = fx.home.join(".claude/skills/beta");
    put(&beta.join("SKILL.md"), b"# Beta\n", 0o644);
    put(
        &beta.join("credentials.json"),
        b"{\"made\":\"up\"}\n",
        0o600,
    );
    let before = snapshot(&fx.home);

    let out = fx.ok(&["import"]);
    assert!(out.contains("imported skill alpha (claude)"), "{out}");
    assert!(out.contains("imported skill alpha (agents)"), "{out}");
    assert!(out.contains("imported skill alpha@codex (codex)"), "{out}");
    assert!(out.contains("imported skill beta (claude)"), "{out}");
    assert!(out.contains(".env"), "{out}");
    assert!(out.contains("credentials.json"), "{out}");
    assert!(!out.contains("not-a-real-secret"), "{out}");
    assert!(out.contains("4 imported, 0 unchanged,"), "{out}");

    // A second import changes nothing.
    let out = fx.ok(&["import"]);
    assert!(out.contains("0 imported, 4 unchanged,"), "{out}");

    let out = fx.ok(&["ls"]);
    assert!(
        out.contains("skill alpha agents=agents,claude differs"),
        "{out}"
    );
    assert!(
        out.contains("skill alpha@codex agents=codex differs"),
        "{out}"
    );
    assert!(out.contains("skill beta agents=claude"), "{out}");

    let out = fx.ok(&["show", "alpha"]);
    assert!(out.contains("agents: agents, claude"), "{out}");
    assert!(out.contains("100755"), "{out}");
    assert!(out.contains("scripts/run.sh"), "{out}");
    assert!(out.contains("120000"), "{out}");
    assert!(out.contains("nested/deep/data.bin"), "{out}");
    assert!(out.contains("# Alpha"), "{out}");
    assert!(!out.contains(".env"), "{out}");
    assert!(!out.contains("not-a-real-secret"), "{out}");

    let out = fx.ok(&["log", "alpha"]);
    assert!(out.contains("import skill alpha"), "{out}");

    // Export one record, byte for byte, run bit and symlink included.
    let dest = fx.base.join("out-one");
    let out = fx.ok(&["export", "alpha", dest.to_str().unwrap()]);
    assert!(out.contains("exported skill alpha"), "{out}");
    let got = dest.join("alpha");
    assert_eq!(
        fs::read(got.join("SKILL.md")).unwrap(),
        b"# Alpha\nshared text\n"
    );
    assert_eq!(
        fs::read(got.join("nested/deep/data.bin")).unwrap(),
        [0, 1, 2, 250, 255, b'\n']
    );
    assert_eq!(
        fs::read(got.join("scripts/run.sh")).unwrap(),
        b"#!/bin/sh\necho alpha\n"
    );
    let mode = fs::metadata(got.join("scripts/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "run bit lost: {mode:o}");
    assert_eq!(
        fs::read_link(got.join("link")).unwrap(),
        PathBuf::from("nested/deep/data.bin")
    );
    assert!(!got.join(".env").exists());

    // Export everything: kind folders, the differing copy kept apart.
    let dest = fx.base.join("out-all");
    fx.ok(&["export", "--all", dest.to_str().unwrap()]);
    assert_eq!(
        fs::read(dest.join("skill/alpha/SKILL.md")).unwrap(),
        b"# Alpha\nshared text\n"
    );
    assert_eq!(
        fs::read(dest.join("skill/alpha@codex/SKILL.md")).unwrap(),
        b"# Alpha\ncodex text\n"
    );
    assert_eq!(
        fs::read(dest.join("skill/beta/SKILL.md")).unwrap(),
        b"# Beta\n"
    );
    assert!(!dest.join("skill/beta/credentials.json").exists());

    let out = fx.ok(&["verify"]);
    assert!(out.contains("ok skill alpha (claude)"), "{out}");
    assert!(out.contains("ok skill alpha (agents)"), "{out}");
    assert!(out.contains("ok skill alpha@codex (codex)"), "{out}");
    assert!(!out.contains("changed"), "{out}");
    assert!(!out.contains("missing"), "{out}");

    // Originals are exactly as they were.
    assert_eq!(snapshot(&fx.home), before);
}

#[test]
fn dry_run_imports_nothing_and_units_are_refused() {
    let fx = Fixture::new("dry");
    alpha(&fx.home.join(".claude/skills/alpha"), b"# Alpha\n");
    let before = snapshot(&fx.home);

    let out = fx.ok(&["import", "--dry-run"]);
    assert!(out.contains("would import skill alpha (claude)"), "{out}");
    let out = fx.run(&["ls"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no library yet"));

    for args in [&["import"][..], &["ls"][..], &["verify"][..]] {
        let out = fx.run_env(args, &[("H1_UNIT", "starport-1")]);
        assert!(!out.status.success(), "{args:?} ran for a unit");
        assert!(String::from_utf8_lossy(&out.stderr).contains("not for units"));
    }
    assert_eq!(snapshot(&fx.home), before);
}

#[test]
fn explicit_path_import() {
    let fx = Fixture::new("path");
    let skill = fx.home.join(".pi/agent/skills/gamma");
    put(&skill.join("SKILL.md"), b"# Gamma\n", 0o644);
    put(&skill.join("notes/todo.txt"), b"made up\n", 0o644);
    let arg: OsString = skill.clone().into();
    let out = fx.ok(&["import", arg.to_str().unwrap()]);
    assert!(out.contains("imported skill gamma (pi)"), "{out}");
    let out = fx.ok(&["ls", "--kind", "skill", "--agent", "pi"]);
    assert!(out.contains("skill gamma agents=pi"), "{out}");
}

#[test]
fn a_dangling_link_is_left_out_and_the_rest_is_imported() {
    let fx = Fixture::new("dangling");
    let commands = fx.home.join(".claude/commands");
    put(&commands.join("good.md"), b"good\n", 0o644);
    symlink(fx.base.join("gone.md"), commands.join("old.md")).unwrap();
    let out = fx.ok(&["import"]);
    assert!(out.contains("imported command good (claude)"), "{out}");
    assert!(out.contains("old.md: a link to nothing"), "{out}");
}

#[test]
fn a_linked_file_is_kept_by_its_text() {
    let fx = Fixture::new("linked");
    let real = fx.base.join("dotfiles/CLAUDE.md");
    put(&real, b"first\n", 0o644);
    fs::create_dir_all(fx.home.join(".claude")).unwrap();
    symlink(&real, fx.home.join(".claude/CLAUDE.md")).unwrap();
    fx.ok(&["import"]);
    let dest = fx.base.join("out");
    fx.ok(&["export", "claude", dest.to_str().unwrap()]);
    let got = dest.join("claude/CLAUDE.md");
    assert!(fs::symlink_metadata(&got).unwrap().is_file(), "only a link");
    assert_eq!(fs::read(&got).unwrap(), b"first\n");
    assert!(fx.ok(&["verify"]).contains("ok instructions claude"));
    fs::write(&real, "second\n").unwrap();
    let out = fx.run(&["verify"]);
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.contains("changed instructions claude"), "{out}");
    let out = fx.ok(&["import"]);
    assert!(out.contains("1 imported"), "{out}");
}

#[test]
fn two_files_with_one_name_do_not_overwrite_each_other() {
    let fx = Fixture::new("twins");
    put(&fx.home.join(".claude/agents/x.md"), b"the agent\n", 0o644);
    put(&fx.home.join(".claude/rules/x.md"), b"the rule\n", 0o644);
    fx.ok(&["import"]);
    let out = fx.ok(&["import"]);
    assert!(out.contains("0 imported, 2 unchanged"), "{out}");
    assert!(!fx.ok(&["verify"]).contains("changed"));
}

#[test]
fn a_copy_that_agrees_again_leaves_no_stale_source() {
    let fx = Fixture::new("agree");
    let claude = fx.home.join(".claude/skills/a/SKILL.md");
    let codex = fx.home.join(".codex/skills/a/SKILL.md");
    put(&claude, b"one\n", 0o644);
    put(&codex, b"two\n", 0o644);
    fx.ok(&["import"]);
    put(&codex, b"one\n", 0o644);
    fx.ok(&["import"]);
    let out = fx.run(&["verify"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // It differs again: the record it had is taken up, not a third one.
    put(&codex, b"three\n", 0o644);
    let out = fx.ok(&["import"]);
    assert!(out.contains("imported skill a@codex (codex)"), "{out}");
    assert!(fx.run(&["verify"]).status.success());
}

#[test]
fn a_name_with_two_dots_is_imported() {
    let fx = Fixture::new("dots");
    put(&fx.home.join(".claude/commands/a..b.md"), b"x\n", 0o644);
    let out = fx.ok(&["import"]);
    assert!(out.contains("imported command a..b (claude)"), "{out}");
    assert!(fx.ok(&["show", "a..b"]).contains("command a..b"));
}

#[test]
fn a_run_bit_for_others_only_is_not_a_change() {
    let fx = Fixture::new("bits");
    put(&fx.home.join(".claude/skills/a/SKILL.md"), b"x\n", 0o655);
    fx.ok(&["import"]);
    let out = fx.run(&["verify"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn a_deleted_twin_does_not_take_the_other_files_update() {
    let fx = Fixture::new("deleted-twin");
    let agent = fx.home.join(".claude/agents/x.md");
    let rule = fx.home.join(".claude/rules/x.md");
    put(&agent, b"the agent\n", 0o644);
    put(&rule, b"the rule\n", 0o644);
    fx.ok(&["import"]);
    fs::remove_file(&agent).unwrap();
    put(&rule, b"the rule, edited\n", 0o644);
    fx.ok(&["import"]);
    let out = fx.run(&["verify"]);
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(!out.contains("changed"), "{out}");
}
