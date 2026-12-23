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
fn pi_provider_comes_from_model_equals_form() {
    let home = home("pi-model");
    put(
        &home.join(".pi/agent/auth.json"),
        &json!({"openai": {"type": "api_key", "key": "sk-oai-2"}}).to_string(),
    );
    let private = home.join("signin/u.1");
    let args = argv(&[
        "/usr/bin/pi",
        "--model=openai/gpt-x",
        "--session-dir",
        "/tmp/s",
    ]);
    let made = signin::make(&args, &env(&home, &[]), &private, &home.join("session")).unwrap();
    assert_eq!(made.kind, Kind::Private);
    assert_eq!(
        read_json(&private.join("pi/auth.json")),
        json!({"openai": {"type": "api_key", "key": "sk-oai-2"}})
    );
    assert_eq!(
        read_json(&private.join("pi/models.json")),
        json!({"providers": {}})
    );
    // --session-dir was given, so H1 does not override it.
    assert!(
        !made
            .env
            .iter()
            .any(|(n, _)| n == "PI_CODING_AGENT_SESSION_DIR")
    );
}

#[test]
fn pi_oauth_is_shared_and_writes_nothing() {
    let home = home("pi-oauth");
    let auth = json!({
        "anthropic": {"type": "oauth", "access": "a", "refresh": "r", "expires": 1}
    })
    .to_string();
    put(&home.join(".pi/agent/auth.json"), &auth);
    let private = home.join("signin/u.1");
    let args = argv(&["pi", "--provider=anthropic"]);
    assert!(matches!(
        signin::plan(&args, &env(&home, &[])),
        Kind::Own(reason) if reason.contains("OAuth")
    ));
    let made = signin::make(&args, &env(&home, &[]), &private, &home.join("session")).unwrap();
    assert!(matches!(made.kind, Kind::Own(_)));
    assert!(made.env.is_empty() && made.keys.is_empty());
    assert!(!private.exists());
    assert_eq!(
        std::fs::read_to_string(home.join(".pi/agent/auth.json")).unwrap(),
        auth
    );
}

#[test]
fn pi_without_provider_and_bad_json() {
    let home = home("pi-none");
    let private = home.join("signin/u.1");
    let made = signin::make(
        &argv(&["pi"]),
        &env(&home, &[]),
        &private,
        &home.join("session"),
    )
    .unwrap();
    assert!(matches!(made.kind, Kind::Own(_)));
    assert!(!private.exists());
    put(&home.join(".pi/agent/auth.json"), "not json");
    let err = signin::make(
        &argv(&["pi", "--provider", "anthropic"]),
        &env(&home, &[]),
        &private,
        &home.join("session"),
    )
    .err()
    .unwrap();
    assert!(err.contains("not a JSON"), "{err}");
}

#[test]
fn codex_keeps_only_its_api_key() {
    let home = home("codex");
    let auth = json!({"OPENAI_API_KEY": "sk-codex", "tokens": {"access_token": "t"}}).to_string();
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

#[test]
fn codex_tokens_only_is_shared_env_key_is_private() {
    let home = home("codex-tokens");
    put(
        &home.join(".codex/auth.json"),
        &json!({"tokens": {"access_token": "t"}}).to_string(),
    );
    let private = home.join("signin/u.1");
    let args = argv(&["codex", "exec"]);
    let made = signin::make(&args, &env(&home, &[]), &private, &home.join("session")).unwrap();
    assert!(matches!(made.kind, Kind::Own(_)));
    assert!(!private.exists());
    // A key in the environment needs no copy: an empty private folder.
    let made = signin::make(
        &args,
        &env(&home, &[("CODEX_API_KEY", "sk-env")]),
        &private,
        &home.join("session"),
    )
    .unwrap();
    assert_eq!(made.kind, Kind::Private);
    assert!(!private.join("codex/auth.json").exists());
    assert_eq!(made.keys, ["sk-env"]);
}

#[test]
fn claude_and_unknown_programs() {
    let home = home("claude");
    let private = home.join("signin/u.1");
    let args = argv(&["claude"]);
    let made = signin::make(&args, &env(&home, &[]), &private, &home.join("session")).unwrap();
    assert!(matches!(made.kind, Kind::Own(_)));
    assert!(!private.exists());
    let made = signin::make(
        &args,
        &env(&home, &[("ANTHROPIC_API_KEY", "sk-ant")]),
        &private,
        &home.join("session"),
    )
    .unwrap();
    assert_eq!(made.kind, Kind::Private);
    assert!(made.env.contains(&(
        "CLAUDE_CONFIG_DIR".into(),
        private.join("claude").display().to_string()
    )));
    assert_eq!(mode(&private.join("claude")), 0o700);
    let made = signin::make(
        &argv(&["agy"]),
        &env(&home, &[]),
        &home.join("signin/u.2"),
        &home.join("session"),
    )
    .unwrap();
    assert!(matches!(made.kind, Kind::Own(_)));
}
