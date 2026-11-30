//! `h1 vault status` for the `store` provider follows the store FILE: not ready (and it says where
//! it looked) until `h1 secret init` creates it, then ready. A custom `path` (relative to the .bp
//! file) and `$H1_STORE` both work, and the passphrase never appears in any output.

#![cfg(unix)]

use std::path::Path;
use std::process::Command;

fn h1(run: &Path, cfg: &Path, extra_env: &[(&str, &str)], args: &[&str]) -> (bool, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_h1"));
    cmd.args(args)
        .env("H1_DIR", run)
        .env("H1_CONFIG_DIR", cfg)
        .env("H1_STORE_PASSPHRASE", "test-pass")
        .env_remove("H1_STORE")
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("run h1");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn write_bp(path: &Path, vault_path_line: &str) {
    let text = format!(
        r#"battleplan 1
defaults {{
  model_policy = "system-one"
  sandbox = "local"
}}
provider "anthropic" {{ type = "anthropic" }}
model "haiku" {{
  provider = "anthropic"
  id = "claude-haiku-5-5"
  capabilities = ["chat"]
}}
system_one {{ fallback = "haiku" }}
vault "main" {{
  provider = "store"
{vault_path_line}
  secrets  = {{ API_KEY = "anthropic.api_key" }}
}}
harness "worker" {{
  kind  = "h1"
  role  = "worker"
  model = "system-one"
  open {{
    command  = ["cat"]
    detached = true
    env      = {{ API_KEY = "${{vault.main.API_KEY}}" }}
  }}
}}
team "default" {{
  root = "worker"
  members = []
}}
"#
    );
    std::fs::write(path, text).expect("write bp");
}

#[test]
fn status_follows_the_store_file() {
    let run = tempfile::tempdir().expect("run dir");
    let cfg = tempfile::tempdir().expect("config dir");
    let work = tempfile::tempdir().expect("work dir");
    let bp = work.path().join("team.bp");
    let bp_arg = bp.to_str().expect("utf-8 path");
    let status =
        |env: &[(&str, &str)]| h1(run.path(), cfg.path(), env, &["vault", "status", bp_arg]);

    // (a) default location, no store yet: not ready, and it says where it looked.
    write_bp(&bp, "");
    let (ok, out) = status(&[]);
    let default_store = cfg.path().join("store.age");
    assert!(!ok, "a: a missing store must not be ready:\n{out}");
    assert!(out.contains("not ready"), "a: says not ready:\n{out}");
    assert!(
        out.contains(&default_store.display().to_string()),
        "a: names the path it looked at:\n{out}"
    );

    // (b) after `h1 secret init` the same file is ready, exit 0, and no passphrase is printed.
    let (ok, out) = h1(run.path(), cfg.path(), &[], &["secret", "init"]);
    assert!(ok, "b: secret init failed:\n{out}");
    let (ok, out) = status(&[]);
    assert!(ok, "b: an existing store is ready:\n{out}");
    assert!(
        out.contains("vault main (store): ready"),
        "b: ready line:\n{out}"
    );
    assert!(!out.contains("not ready"), "b: not 'not ready':\n{out}");
    assert!(
        !out.contains("test-pass"),
        "b: the passphrase must never be printed:\n{out}"
    );

    // (c) a custom `path`, relative to the .bp file: missing, then present.
    write_bp(&bp, r#"  path = "custom/s.age""#);
    let custom = work.path().join("custom/s.age");
    let (ok, out) = status(&[]);
    assert!(!ok, "c: missing custom store is not ready:\n{out}");
    assert!(
        out.contains(&custom.display().to_string()),
        "c: names the custom path:\n{out}"
    );
    std::fs::create_dir_all(work.path().join("custom")).expect("custom dir");
    let custom_arg = custom.to_str().expect("utf-8 path");
    let (ok, out) = h1(
        run.path(),
        cfg.path(),
        &[],
        &["secret", "--store", custom_arg, "init"],
    );
    assert!(ok, "c: secret init --store failed:\n{out}");
    let (ok, out) = status(&[]);
    assert!(ok, "c: a custom store is ready:\n{out}");
    assert!(
        out.contains("vault main (store): ready"),
        "c: ready line:\n{out}"
    );

    // (d) no `path` line: $H1_STORE decides, and without it the (now absent) default is not ready.
    write_bp(&bp, "");
    std::fs::remove_file(&default_store).expect("remove default store");
    let (ok, out) = status(&[("H1_STORE", custom_arg)]);
    assert!(ok, "d: $H1_STORE points at an existing store:\n{out}");
    assert!(
        out.contains("vault main (store): ready"),
        "d: ready line:\n{out}"
    );
    let (ok, out) = status(&[]);
    assert!(
        !ok,
        "d: without $H1_STORE the default is missing again:\n{out}"
    );
    assert!(
        !out.contains("test-pass"),
        "d: the passphrase must never be printed:\n{out}"
    );
}
