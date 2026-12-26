//! `h1 init` reads a project and prints the `env` block it implies.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Tools a project declares, one declaration per name: `cargo`,
/// `cargo>=1.92` or `node@20`, in the form `env` tools already take.
#[derive(Default)]
struct Tools(BTreeMap<String, String>);

impl Tools {
    fn add(&mut self, name: &str, rule: Option<String>) {
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.'));
        if !plain {
            return;
        }
        let spec = match &rule {
            Some(rule) => format!("{name}{rule}"),
            None => name.to_owned(),
        };
        let rank = |s: &str| (s.contains('@') || s.contains(">="), numbers(s));
        if self.0.get(name).is_none_or(|old| rank(&spec) > rank(old)) {
            self.0.insert(name.to_owned(), spec);
        }
    }
}

fn numbers(spec: &str) -> Vec<u64> {
    version_in(spec)
        .map(|v| v.split('.').filter_map(|p| p.parse().ok()).collect())
        .unwrap_or_default()
}

/// The first version-like number in `text`: `>=18.2 <21` gives `18.2`.
fn version_in(text: &str) -> Option<String> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let version: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let version = version.trim_end_matches('.');
    (!version.is_empty()).then(|| version.to_owned())
}

/// A minimum-version rule from a stated floor: `>=1.92`, `^20`, `3.9`.
fn at_least(text: &str) -> Option<String> {
    let tail = match text.find(">=") {
        Some(i) if i == 0 || text[..i].contains('<') => &text[i + 2..],
        _ => text,
    };
    version_in(tail).map(|v| format!(">={v}"))
}

/// An exact-series rule, as mise and asdf state versions: `@20`.
fn series(text: &str) -> Option<String> {
    version_in(text).map(|v| format!("@{v}"))
}

fn read(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name)).ok()
}

/// The value of a simple `key = "value"` line, quotes stripped.
fn toml_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?.trim_start();
        let value = rest.strip_prefix('=')?.trim();
        Some(value.trim_matches('"').to_owned())
    })
}

fn map_name(name: &str) -> &str {
    match name {
        "nodejs" => "node",
        "python" => "python3",
        "rust" => "cargo",
        "golang" => "go",
        other => other,
    }
}

fn detect(dir: &Path) -> Tools {
    let mut tools = Tools::default();
    if let Some(text) = read(dir, "Cargo.toml") {
        tools.add("cargo", None);
        if let Some(v) = toml_value(&text, "rust-version") {
            tools.add("cargo", at_least(&v));
        }
    }
    if let Some(text) = read(dir, "rust-toolchain.toml") {
        let channel = toml_value(&text, "channel").unwrap_or_default();
        tools.add("cargo", series(&channel));
    } else if let Some(text) = read(dir, "rust-toolchain") {
        tools.add("cargo", series(text.trim()));
    }
    if let Some(text) = read(dir, "package.json") {
        tools.add("node", None);
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(node) = json.pointer("/engines/node").and_then(|v| v.as_str()) {
                tools.add("node", at_least(node));
            }
            if let Some(pm) = json.get("packageManager").and_then(|v| v.as_str())
                && let Some((name, version)) = pm.split_once('@')
            {
                tools.add(name, at_least(version));
            }
        }
        for (lock, name) in [
            ("package-lock.json", "npm"),
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
        ] {
            if dir.join(lock).exists() {
                tools.add(name, None);
            }
        }
    }
    if let Some(text) = read(dir, "pyproject.toml") {
        tools.add("python3", None);
        if let Some(v) = toml_value(&text, "requires-python") {
            tools.add("python3", at_least(&v));
        }
    }
    if dir.join("requirements.txt").exists() {
        tools.add("python3", None);
    }
    if dir.join("uv.lock").exists() {
        tools.add("uv", None);
    }
    if let Some(text) = read(dir, "go.mod") {
        tools.add("go", None);
        for line in text.lines() {
            if let Some(version) = line.trim().strip_prefix("go ") {
                tools.add("go", at_least(version));
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.extension().is_some_and(|e| e == "tf") {
                tools.add("terraform", None);
                if let Ok(text) = std::fs::read_to_string(&path)
                    && let Some(v) = toml_value(&text, "required_version")
                {
                    tools.add("terraform", at_least(&v));
                }
            }
            if name == "Dockerfile"
                || name.starts_with("Dockerfile.")
                || matches!(
                    name.as_str(),
                    "compose.yml" | "compose.yaml" | "docker-compose.yml" | "docker-compose.yaml"
                )
            {
                tools.add("docker", None);
            }
        }
    }
    if let Some(text) = read(dir, "mise.toml").or_else(|| read(dir, ".mise.toml")) {
        tools.add("mise", None);
        let mut in_tools = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_tools = line == "[tools]";
            } else if in_tools && let Some((name, value)) = line.split_once('=') {
                let name = name.trim().trim_matches('"');
                let plain = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'));
                if plain {
                    tools.add(map_name(name), series(value));
                }
            }
        }
    }
    if let Some(text) = read(dir, ".tool-versions") {
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(name), Some(version)) = (parts.next(), parts.next())
                && !name.starts_with('#')
            {
                tools.add(map_name(name), series(version));
            }
        }
    }
    let workflows = dir.join(".github/workflows");
    if let Ok(entries) = std::fs::read_dir(&workflows)
        && entries.flatten().any(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x == "yml" || x == "yaml")
        })
    {
        tools.add("act", None);
    }
    tools
}

/// Variable names from `.env.example` / `.env.sample` — names only, never
/// values, and no other `.env*` file is ever opened.
fn required_vars(dir: &Path) -> BTreeSet<String> {
    let mut vars = BTreeSet::new();
    for file in [".env.example", ".env.sample"] {
        if let Some(text) = read(dir, file) {
            for line in text.lines() {
                let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
                // Prose and the later lines of a long value have no `=`.
                let Some((name, _)) = line.split_once('=') else {
                    continue;
                };
                let name = name.trim();
                let valid = name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if valid {
                    vars.insert(name.to_owned());
                }
            }
        }
    }
    vars
}

fn list(items: impl Iterator<Item = String>) -> String {
    let mut out = String::from("[");
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('"');
        out.push_str(&item);
        out.push('"');
    }
    out.push(']');
    out
}

/// `h1 init [DIR]`: print the plan the project implies, or with `write`
/// save it as `DIR/h1.bp` — only when no `h1.bp` is there already.
pub fn cmd_init(dir: &Path, write: bool) -> Result<String, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    let tools = detect(dir);
    let vars = required_vars(dir);
    let mut lines = vec!["battleplan 1".to_owned(), String::new(), "env {".to_owned()];
    if !tools.0.is_empty() {
        lines.push(format!("  tools = {}", list(tools.0.into_values())));
    }
    // An example file also names optional settings, so only what is set here is
    // required; a draft has to pass `h1 env check` as it is written.
    let (set, unset): (Vec<String>, Vec<String>) = vars
        .into_iter()
        .partition(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    if !set.is_empty() {
        lines.push(format!("  require = {}", list(set.into_iter())));
    }
    if !unset.is_empty() {
        lines.push(format!(
            "  # Named in the example file and not set here: {}. Add the needed ones to require.",
            unset.join(", ")
        ));
    }
    lines.push("}".to_owned());
    let plan = lines.join("\n");
    if !write {
        return Ok(plan);
    }
    let file = dir.join("h1.bp");
    let mut out = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(format!(
                "{} already exists; nothing changed",
                file.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    use std::io::Write as _;
    writeln!(out, "{plan}").map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(format!("written {}", file.display()))
}
