//! Small typed client over Penpot's own RPC API.
//!
//! Penpot exposes everything as RPC commands at `POST <base>/api/rpc/command/<name>`
//! authenticated with a `Token` scheme. This client stays narrow on purpose:
//! verbs live in the `h1 penpot` CLI, this crate only speaks JSON.
//!
//! The access token must already be in hand; callers (the h1 daemon) own it so
//! it never reaches agent environments, argv or logs.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

/// JSON-RPC-ish client for one Penpot server.
#[derive(Debug, Clone)]
pub struct Client {
    /// Server origin, e.g. `http://localhost:9001` (no trailing slash).
    pub base: String,
    /// Penpot access token. Never print this.
    pub token: String,
}

impl Client {
    /// Build a client, trimming any trailing `/` from the base URL.
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    /// POST one RPC command and return the parsed JSON reply.
    pub fn command(&self, name: &str, params: Value) -> Result<Value> {
        let url = format!("{}/api/rpc/command/{name}", self.base);
        let agent = ureq::agent();
        let body = serde_json::to_string(&params)?;
        let reply = agent
            .post(&url)
            .set("Authorization", &format!("Token {}", self.token))
            .set("x-token", &self.token)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_string(&body)
            .map_err(|e| anyhow::anyhow!("{url}: {e}"))?;
        let status = reply.status();
        let text = reply.into_string()?;
        if !(200..300).contains(&status) {
            bail!("penpot {name} failed ({status}): {}", truncate(&text, 300));
        }
        // Empty bodies are valid for some commands.
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// The account the token belongs to (`get-self`).
    pub fn whoami(&self) -> Result<Value> {
        self.command("get-self", json!({}))
    }

    /// Projects visible to the account (`get-projects`).
    pub fn projects(&self) -> Result<Value> {
        self.command("get-projects", json!({}))
    }

    /// Files of one project (`get-project-files`).
    pub fn project_files(&self, project_id: &str) -> Result<Value> {
        self.command("get-project-files", json!({"project-id": project_id}))
    }

    /// Full file document (`get-file`).
    pub fn get_file(&self, file_id: &str) -> Result<Value> {
        self.command("get-file", json!({"id": file_id}))
    }

    /// Minimal file info (`get-file-info`), narrow by default.
    pub fn file_info(&self, file_id: &str) -> Result<Value> {
        self.command("get-file-info", json!({"id": file_id}))
    }

    /// Create a file (`create-file`) and return its id + name.
    pub fn create_file(&self, name: &str) -> Result<Value> {
        self.command("create-file", json!({"name": name, "params": {}}))
    }

    /// Send file changes (`update-file`); this is what live editors see.
    pub fn update_file(&self, file_id: &str, revn: u64, changes: Value) -> Result<Value> {
        let mut params: BTreeMap<&str, Value> = BTreeMap::new();
        params.insert("id", json!(file_id));
        params.insert("revn", json!(revn));
        params.insert("session-id", json!(file_id));
        params.insert("changes", changes);
        self.command("update-file", json!(params))
    }
}

/// Cut long server messages so nothing huge lands on stdout or in logs.
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}
