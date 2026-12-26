//! Two temp homes and two temp checkouts stand in for two machines:
//! pack after one unit is done, unpack, up, and only the other unit runs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SECRET: &str = "s3cr3t-value-123";

struct Machine {
    home: PathBuf,
    fake: PathBuf,
    scope: PathBuf,
}

impl Machine {
    fn h1(&self, args: &[&str], secret: bool, unit: bool) -> (bool, String) {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_h1"));
        cmd.args(args)
            .current_dir(&self.scope)
            .env("H1_HOME", &self.home)
            .env("H1_SCOPE", &self.scope)
            .env("HOME", &self.fake)
            .env("XDG_CONFIG_HOME", self.fake.join("config"))
            .env("XDG_STATE_HOME", self.fake.join("state"))
            .env("XDG_DATA_HOME", self.fake.join("data"))
            .env_remove("H1_SERVICE")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env_remove("H1_IDLE");
        if secret {
            cmd.env("DEMO_TOKEN", SECRET);
        } else {
            cmd.env_remove("DEMO_TOKEN");
        }
        if unit {
            cmd.env("H1_UNIT", "u-1");
        } else {
            cmd.env_remove("H1_UNIT");
        }
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn ok(&self, args: &[&str], secret: bool) -> String {
        let (good, text) = self.h1(args, secret, false);
        assert!(good, "h1 {args:?} failed: {text}");
        text
    }

    fn done(&self, unit: &str) -> bool {
        let (_, text) = self.h1(&["status"], true, false);
        text.lines()
            .any(|l| l.starts_with(unit) && l.contains(" done "))
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn contains_text(dir: &Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let path = e.path();
        if path.is_dir() {
            contains_text(&path, needle)
        } else {
            std::fs::read_to_string(&path).is_ok_and(|t| t.contains(needle))
        }
    })
}

#[test]
fn a_packed_run_resumes_on_the_other_machine() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("transfer");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("a")).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let a = Machine {
        home: base.join("home-a"),
        fake: base.join("fake-a"),
        scope: base.join("a"),
    };
    let b = Machine {
        home: base.join("home-b"),
        fake: base.join("fake-b"),
        scope: base.join("b"),
    };
    // u-1 finishes anywhere; u-2 only finishes in checkout b, so on a it is
    // still in progress when the run is packed.
    std::fs::write(
        a.scope.join("t.bp"),
        "variable \"who\" { default = \"nobody\" }\nhouse \"h\" { run = [\"sh\", \"agent.sh\"] slots = 2 }\nproduction \"u\" { houses = [\"h\"] units = 2 brief = \"job-${var.who}-${unit}\" stall = \"10m\" secrets = [\"DEMO_TOKEN\"] }\n",
    )
    .unwrap();
    std::fs::write(
        a.scope.join("agent.sh"),
        "echo $H1_UNIT $PWD >> ../ran.log\nh1 note note-from-$H1_UNIT || true\ncase $PWD in */b) h1 done ;; *) test $H1_UNIT = u-1 && h1 done ;; esac\nsleep 60\n",
    )
    .unwrap();
    git(&a.scope, &["init", "-q", "-b", "main"]);
    git(&a.scope, &["add", "."]);
    git(
        &a.scope,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "plan",
        ],
    );
    git(&base, &["clone", "-q", "a", "b"]);
    let bundle = base.join("bundle.json");
    let bundle_arg = bundle.to_string_lossy().into_owned();

    // A dirty tree is refused: code travels by git, not in the bundle.
    std::fs::write(a.scope.join("dirty.txt"), "x").unwrap();
    let (good, text) = a.h1(&["pack", "-o", &bundle_arg], true, false);
    assert!(!good && text.contains("uncommitted"), "{text}");
    std::fs::remove_file(a.scope.join("dirty.txt")).unwrap();
    // And pack does not run inside a unit.
    let (good, text) = a.h1(&["pack", "-o", &bundle_arg], true, true);
    assert!(!good && text.contains("inside a unit"), "{text}");

    a.ok(&["up", "t.bp", "--var", "who=world"], true);
    let ran = base.join("ran.log");
    let lines = || std::fs::read_to_string(&ran).unwrap_or_default();
    wait("both units ran on a, u-1 done", || {
        let text = lines();
        text.contains("u-1 ") && text.contains("u-2 ") && a.done("u-1")
    });
    // The record is written on the daemon's next tick.
    std::thread::sleep(Duration::from_millis(600));

    let packed = a.ok(&["pack", "-o", &bundle_arg], true);
    assert!(packed.contains("u-2"), "{packed}");
    assert!(packed.contains("DEMO_TOKEN"), "{packed}");
    let text = std::fs::read_to_string(&bundle).unwrap();
    assert!(text.contains("DEMO_TOKEN"), "secret name travels");
    assert!(!text.contains(SECRET), "secret value must not travel");
    assert!(text.contains("world"), "vars travel: {text}");
    a.ok(&["down"], true);

    // A plan already on the other machine that differs is renamed, not lost.
    let mine = std::fs::read_to_string(b.scope.join("t.bp")).unwrap() + "// mine\n";
    std::fs::write(b.scope.join("t.bp"), &mine).unwrap();
    let b_arg = b.scope.to_string_lossy().into_owned();
    let unpacked = b.ok(&["unpack", &bundle_arg, &b_arg], false);
    assert!(
        unpacked.contains("secret DEMO_TOKEN is not set"),
        "{unpacked}"
    );
    assert!(unpacked.contains("skipped: u-1"), "{unpacked}");
    assert!(unpacked.contains("--var who=world"), "{unpacked}");
    assert!(unpacked.contains("nothing was started"), "{unpacked}");
    assert_eq!(
        std::fs::read_to_string(b.scope.join("t.bp.before-unpack")).unwrap(),
        mine
    );
    assert!(
        contains_text(&b.home, "note-from-u-2"),
        "notes are handed back"
    );

    b.ok(&["up", "t.bp", "--var", "who=world"], true);
    wait("u-2 done on b", || b.done("u-2"));
    std::thread::sleep(Duration::from_millis(300));
    b.ok(&["down"], true);

    let text = lines();
    let count = |unit: &str, end: &str| {
        text.lines()
            .filter(|l| l.starts_with(unit) && l.ends_with(end))
            .count()
    };
    assert_eq!(count("u-1", "/a"), 1, "{text}");
    assert_eq!(count("u-2", "/a"), 1, "{text}");
    assert_eq!(count("u-1", "/b"), 0, "done unit ran again: {text}");
    assert_eq!(count("u-2", "/b"), 1, "{text}");
}

#[test]
fn unpack_refuses_a_bundle_that_points_outside_the_checkout() {
    let root = std::env::temp_dir().join(format!("h1-transfer-escape-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let checkout = root.join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    let bundle = |plan: &str, note: &str| {
        serde_json::json!({
            "version": 1, "scope": "/old/scope", "plan": plan, "plan_text": "text",
            "vars": {}, "done": [], "notes": [[note, "text"]], "fronts": null,
            "remote": "", "branch": "", "commit": "", "secrets": [], "houses": [],
        })
        .to_string()
    };
    for (plan, note) in [
        ("../escaped.bp", "a-1.md"),
        ("/escaped.bp", "a-1.md"),
        ("h1.bp", "../../escaped.md"),
    ] {
        let file = root.join("bundle.json");
        std::fs::write(&file, bundle(plan, note)).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_h1"))
            .arg("unpack")
            .arg(&file)
            .arg(&checkout)
            .env("H1_HOME", root.join("home"))
            .env_remove("H1_UNIT")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{plan} {note} was accepted");
        assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to unpack"));
        assert_eq!(std::fs::read_dir(&checkout).unwrap().count(), 0);
    }
    assert!(!root.join("escaped.bp").exists());
    std::fs::remove_dir_all(&root).unwrap();
}
