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

mod signin {
    //! A unit sees only its house's sign-in: private copies, shared OAuth.

    use h1::env::Vars;
    use h1::signin::{self, Kind};
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn home(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("signin-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env(home: &Path, extra: &[(&str, &str)]) -> Vars {
        let mut vars = Vars::from([("HOME".into(), home.display().to_string())]);
        for (name, value) in extra {
            vars.insert((*name).into(), (*value).into());
        }
        vars
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| (*p).to_owned()).collect()
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn pi_keeps_only_its_provider() {
        let home = home("pi");
        let auth = json!({
            "anthropic": {"type": "api_key", "key": "sk-ant-1"},
            "openai": {"type": "api_key", "key": "sk-oai-2"}
        })
        .to_string();
        let models = json!({"providers": {
            "anthropic": {"apiKey": "sk-ant-1", "models": []},
            "openai": {"apiKey": "sk-oai-2", "models": []}
        }})
        .to_string();
        put(&home.join(".pi/agent/auth.json"), &auth);
        put(&home.join(".pi/agent/models.json"), &models);
        let private = home.join("signin/u.1");
        let session = home.join("session");
        let args = argv(&["pi", "--provider", "anthropic"]);
        assert_eq!(signin::plan(&args, &env(&home, &[])), Kind::Private);
        let made = signin::make(&args, &env(&home, &[]), &private, &session).unwrap();
        assert_eq!(made.kind, Kind::Private);
        let dir = private.join("pi");
        assert_eq!(
            read_json(&dir.join("auth.json")),
            json!({"anthropic": {"type": "api_key", "key": "sk-ant-1"}})
        );
        assert_eq!(
            read_json(&dir.join("models.json")),
            json!({"providers": {"anthropic": {"apiKey": "sk-ant-1", "models": []}}})
        );
        assert_eq!(read_json(&dir.join("settings.json")), json!({}));
        assert!(
            made.env
                .contains(&("PI_CODING_AGENT_DIR".into(), dir.display().to_string()))
        );
        assert!(made.env.contains(&(
            "PI_CODING_AGENT_SESSION_DIR".into(),
            session.display().to_string()
        )));
        assert!(made.keys.iter().any(|k| k == "sk-ant-1"));
        assert!(!made.keys.iter().any(|k| k == "sk-oai-2"));
        for file in ["auth.json", "models.json", "settings.json"] {
            assert_eq!(mode(&dir.join(file)), 0o600, "{file}");
        }
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&private), 0o700);
        assert_eq!(mode(&home.join("signin")), 0o700);
        // The user's files are byte-for-byte unchanged.
        assert_eq!(
            std::fs::read_to_string(home.join(".pi/agent/auth.json")).unwrap(),
            auth
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".pi/agent/models.json")).unwrap(),
            models
        );
    }

    #[test]
    fn codex_keeps_only_its_api_key() {
        let home = home("codex");
        let auth =
            json!({"OPENAI_API_KEY": "sk-codex", "tokens": {"access_token": "t"}}).to_string();
        put(&home.join(".codex/auth.json"), &auth);
        let private = home.join("signin/u.1");
        let session = home.join("session");
        let args = argv(&["codex", "exec"]);
        assert_eq!(signin::plan(&args, &env(&home, &[])), Kind::Private);
        let made = signin::make(&args, &env(&home, &[]), &private, &session).unwrap();
        let dir = private.join("codex");
        assert_eq!(
            read_json(&dir.join("auth.json")),
            json!({"OPENAI_API_KEY": "sk-codex"})
        );
        assert_eq!(mode(&dir.join("auth.json")), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(std::fs::read_link(dir.join("sessions")).unwrap(), session);
        assert!(
            made.env
                .contains(&("CODEX_HOME".into(), dir.display().to_string()))
        );
        assert_eq!(made.keys, ["sk-codex"]);
        assert_eq!(
            std::fs::read_to_string(home.join(".codex/auth.json")).unwrap(),
            auth
        );
    }
}
