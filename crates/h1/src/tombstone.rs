//! Persistent tombstones for KIA agents.
//!
//! When an agent folds to a KIA state (`killed`, `exited`, `host-gone`), the daemon
//! writes a small JSON record under `<session dir>/tombstones/<name>.json` so the
//! grave survives even after the daemon itself restarts.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::fold::Tombstone;

fn tombstone_dir(session_dir: &Path) -> PathBuf {
    session_dir.join("tombstones")
}

fn tombstone_path(session_dir: &Path, name: &str) -> PathBuf {
    tombstone_dir(session_dir).join(format!("{name}.json"))
}

/// Write (or rewrite) the tombstone for `tomb.name`. Creates the directory.
pub fn write(session_dir: &Path, tomb: &Tombstone) -> io::Result<PathBuf> {
    let dir = tombstone_dir(session_dir);
    fs::create_dir_all(&dir)?;
    let path = tombstone_path(session_dir, &tomb.name);
    let json = serde_json::to_string_pretty(tomb).map_err(io::Error::other)?;
    fs::write(&path, format!("{json}\n"))?;
    Ok(path)
}

/// Read back a persisted tombstone, if any.
pub fn read(session_dir: &Path, name: &str) -> Option<Tombstone> {
    fs::read_to_string(tombstone_path(session_dir, name))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// List persisted tombstones (name without extension), best effort.
pub fn list(session_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(tombstone_dir(session_dir)) {
        for entry in entries.flatten() {
            if let Some(stem) = entry.path().file_stem() {
                out.push(stem.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("h1-tomb-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tomb(name: &str) -> Tombstone {
        Tombstone {
            name: name.into(),
            role: Some("worker".into()),
            time_ms: 1234,
            cause: "killed".into(),
            exit_code: Some(-9),
        }
    }

    #[test]
    fn write_and_read_roundtrip() {
        let dir = temp_dir("roundtrip");
        let t = tomb("w1");
        let path = write(&dir, &t).unwrap();
        assert_eq!(read(&dir, "w1"), Some(t));
        assert!(path.ends_with("tombstones/w1.json"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_missing_is_none_and_list_empty() {
        let dir = temp_dir("missing");
        assert!(read(&dir, "nobody").is_none());
        assert!(list(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_returns_names_sorted() {
        let dir = temp_dir("list");
        write(&dir, &tomb("b2")).unwrap();
        write(&dir, &tomb("a1")).unwrap();
        assert_eq!(list(&dir), vec!["a1", "b2"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
