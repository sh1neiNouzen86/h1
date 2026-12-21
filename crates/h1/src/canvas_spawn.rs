//! Canvas tile spawn (M4): `POST /api/tiles` opens a new agent session
//! through the same daemon path `h1 open` uses, then the canvas picks it up
//! on the next refresh. Pure request handling + tests; the web layer just
//! forwards the validated request.

use serde::Deserialize;

/// The JSON body of `POST /api/tiles`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SpawnRequest {
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// Validate a spawn request; returns the normalized command words.
pub(crate) fn validate(req: &SpawnRequest) -> Result<Vec<String>, String> {
    if req.name.trim().is_empty() {
        return Err("name must not be empty".into());
    }
    crate::session::validate_name(&req.name).map_err(|e| e.to_string())?;
    if let Some(cwd) = &req.cwd
        && !std::path::Path::new(cwd).is_dir()
    {
        return Err(format!("working directory {cwd:?} does not exist"));
    }
    let words: Vec<String> = req.command.split_whitespace().map(String::from).collect();
    if words.is_empty() {
        return Err("command must not be empty".into());
    }
    Ok(words)
}

/// Build the daemon open request for a validated spawn (same shape `h1 open`
/// sends when a persistent daemon is running).
pub(crate) fn open_request(
    name: &str,
    command: Vec<String>,
    cwd: Option<String>,
) -> crate::daemon::OpenSessionRequest {
    crate::daemon::OpenSessionRequest {
        name: name.to_owned(),
        command,
        cwd,
        title: Some(format!("h1: {name}")),
        cols: 150,
        rows: 40,
        env: vec![],
        record: None,
        role: None,
        parent: None,
        model: None,
        brief: None,
        resume_log: None,
        new_cmd: None,
        ready_regex: None,
        auto_rearm: false,
        guard: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_spawn_splits_command_and_keeps_cwd() {
        let dir = std::env::temp_dir();
        let req = SpawnRequest {
            name: "canvas-worker-1".into(),
            command: "claude  --dangerously ".into(),
            cwd: Some(dir.to_string_lossy().into_owned()),
        };
        let words = validate(&req).expect("valid");
        assert_eq!(words, vec!["claude", "--dangerously"]);
        let open = open_request("canvas-worker-1", words, req.cwd.clone());
        assert_eq!(open.name, "canvas-worker-1");
        assert_eq!(open.title.as_deref(), Some("h1: canvas-worker-1"));
        assert_eq!(open.cwd, req.cwd);
    }

    #[test]
    fn bad_spawn_is_rejected() {
        assert!(
            validate(&SpawnRequest {
                name: " ".into(),
                command: "x".into(),
                cwd: None
            })
            .is_err()
        );
        assert!(
            validate(&SpawnRequest {
                name: "ok".into(),
                command: "  ".into(),
                cwd: None
            })
            .is_err()
        );
        assert!(
            validate(&SpawnRequest {
                name: "ok".into(),
                command: "x".into(),
                cwd: Some("/no/such/dir/at/all".into())
            })
            .is_err()
        );
        assert!(
            validate(&SpawnRequest {
                name: "../evil".into(),
                command: "x".into(),
                cwd: None
            })
            .is_err()
        );
    }
}
