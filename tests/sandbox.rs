//! Units are sandboxed by default; `bunker = false` turns it off.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_default_unit_cannot_write_outside_the_scope_and_bunker_false_can() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sandbox-default");
    let _ = std::fs::remove_dir_all(&dir);
    for name in ["home", "repo", "outside", "bin"] {
        std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    // The scope is a linked worktree: commits write outside it.
    git(&dir.join("repo"), &["init", "-q"]);
    git(
        &dir.join("repo"),
        &["commit", "-qm", "init", "--allow-empty"],
    );
    git(
        &dir.join("repo"),
        &["worktree", "add", "-q", "-b", "work", "../scope"],
    );
    let scope = dir.join("scope");
    // A `pi` with a provider and no OAuth sign-in: H1 gives it a private one.
    // Asked for a review, it writes its answer file; else it tries to get out.
    let pi = dir.join("bin/pi");
    let outside = dir.join("outside").display().to_string();
    std::fs::write(
        &pi,
        format!(
            r#"#!/bin/sh
for brief; do :; done
answer=$(printf '%s' "$brief" | grep -o '/[^ ]*\.answer' | head -n 1)
if [ -n "$answer" ]; then echo yes > "$answer"; h1 done; sleep 60; fi
echo x > {outside}/$H1_UNIT
echo x > "$H1_UNIT_DIR/planted"
echo x > inside-$H1_UNIT
if [ "$H1_PRODUCTION" = in ]; then
  git add inside-$H1_UNIT && git -c user.name=t -c user.email=t@t commit -qm boxed
fi
h1 done
sleep 60
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pi = pi.display();
    let bp = format!(
        r#"house "boxed" {{ run = ["{pi}", "--provider", "demo"] }}
        house "open" {{ run = ["{pi}", "--provider", "demo"] bunker = false }}
        production "in" {{ houses = ["boxed"] brief = "x" review = {{ house = "boxed" question = "ok?" }} }}
        production "out" {{ houses = ["open"] brief = "x" }}"#
    );
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&scope)
            .env("HOME", dir.join("home"))
            .env("H1_HOME", dir.join("h1"))
            .env("H1_SCOPE", &scope)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("TMPDIR")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let plan = dir.join("t.bp").display().to_string();
    let printed = h1(&["plan", &plan]);
    assert!(
        printed.contains("sandbox: no (bunker = false)"),
        "{printed}"
    );
    if !printed.contains("sandbox: yes") {
        eprintln!("skipped: this kernel cannot run the bunker\n{printed}");
        return;
    }

    h1(&["up", &plan]);
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let status = h1(&["status"]);
        let done = |unit: &str| {
            status
                .lines()
                .any(|l| l.starts_with(unit) && l.contains(" done "))
        };
        if done("in-1") && done("out-1") && done("in-1-review-1") {
            break;
        }
        assert!(Instant::now() < end, "never done\n{status}");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(500));
    let events = h1(&["events"]);
    h1(&["down"]);
    assert!(scope.join("inside-in-1").exists());
    assert!(!dir.join("outside/in-1").exists(), "it got out");
    assert!(dir.join("outside/out-1").exists());
    assert!(git(&scope, &["log", "--format=%s"]).contains("boxed"));
    // The review answered from inside, and H1's own files were out of reach.
    assert!(events.contains("accepted"), "{events}");
    let states = std::fs::read_dir(dir.join("h1/scopes")).unwrap();
    let state = states.flatten().next().unwrap().path();
    assert!(
        !state.join("units/in-1.1/planted").exists(),
        "the unit wrote into its unit folder"
    );
}
