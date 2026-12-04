//! `plan` and `preview` show a lifecycle record (hook names and step kinds) and never a hook value.

use std::process::Command;

const SECRET: &str = "sentinel-hook-secret-7f3a";

const TEAM: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "model" capabilities = ["chat"] }
system_one { fallback = "m" }
vault "main" { provider = "env" }
harness "worker" {
  kind = "h1" role = "worker" model = "m"
  open { command = ["cat"] }
  setup {
    alloc "port" { range = "46000-46999" env = "HTTP_PORT" }
    run { command = ["tool"] env = { TOKEN = "${vault.main.HOOK_TOKEN}" } }
  }
  mount { send { text = "hello" } }
  unmount { send { text = "bye" } }
}
team "default" { root = "worker" }
"#;

fn bp(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bp"))
        .args(args)
        .current_dir(dir)
        .env("HOOK_TOKEN", SECRET)
        .env("H1_DIR", dir)
        .env("H1_HOME", dir)
        .env("H1_CONFIG_DIR", dir)
        .output()
        .expect("run bp");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "bp {args:?} failed: {text}");
    text
}

#[test]
fn plan_and_preview_show_lifecycle_record_without_values() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("team.bp"), TEAM).unwrap();
    let record = "setup: alloc port, run; mount: send; unmount: send";
    let plan = bp(dir.path(), &["plan", "team.bp"]);
    assert!(
        plan.contains(&format!("# lifecycle worker: {record}")),
        "plan lacks the lifecycle record: {plan}"
    );
    let preview = bp(dir.path(), &["preview", "team.bp"]);
    assert!(
        preview.contains(record),
        "preview lacks the lifecycle record: {preview}"
    );
    for (what, text) in [("plan", &plan), ("preview", &preview)] {
        assert!(
            !text.contains(SECRET),
            "{what} leaked a hook secret: {text}"
        );
        assert!(
            !text.contains("hello"),
            "{what} printed a hook value: {text}"
        );
    }
}
