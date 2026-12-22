//! Scope resolution: one H1 instance per scope.
//!
//! A scope is the unit of isolation for H1 daemons and their sessions. The key
//! is resolved once, by one small function, and everything H1 spawns inherits
//! `H1_SCOPE`, so nested calls land in the same scope:
//!
//! 1. `H1_SCOPE` env var (set by the hosting H1 for its agents, inherited),
//! 2. `H1_PARENT_SCOPE` env var (the scope of the H1-hosted agent that
//!    spawned this process, when H1 did not rewrite `H1_SCOPE` itself),
//! 3. the git toplevel of the current directory, or
//! 4. the current directory.
//!
//! The key itself is hashed so it can be a directory name; per-scope session
//! state then lives under `<base>/scopes/<hash>` and its own socket/pidfile/lock.

use std::{
    collections::hash_map::DefaultHasher,
    env,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

/// Resolve the scope key for the current process. See module docs for precedence.
pub fn scope_key() -> String {
    if let Some(scope) = env::var("H1_SCOPE").ok().filter(|s| !s.trim().is_empty()) {
        return scope;
    }
    if let Some(scope) = env::var("H1_PARENT_SCOPE")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        return scope;
    }
    if let Ok(out) = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        && out.status.success()
    {
        let toplevel = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !toplevel.is_empty() {
            return toplevel;
        }
    }
    env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .to_string_lossy()
        .into_owned()
}

/// Hash the scope key into a filesystem-safe directory name.
pub fn scope_hash(key: &str) -> String {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Directory holding per-scope state: sockets, registry, locks, pidfiles.
/// `base` is [`session::session_dir_base()`] (already H1_DIR-aware).
pub fn scope_dir(base: &Path) -> PathBuf {
    base.join("scopes").join(scope_hash(&scope_key()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    /// Env vars are process-global: serialize every test that touches them.
    pub(crate) fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn scope_hash_is_stable_and_differs() {
        let a = scope_hash("alpha");
        assert_eq!(a, scope_hash("alpha"));
        assert_ne!(a, scope_hash("beta"));
        // Filesystem-safe: hex only.
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn scope_dir_nests_under_base() {
        let _guard = env_lock().lock().unwrap();
        let dir = scope_dir(Path::new("/tmp/h1-base"));
        assert_eq!(
            dir,
            PathBuf::from("/tmp/h1-base/scopes").join(scope_hash(&scope_key()))
        );
        assert_eq!(
            dir.parent().unwrap().to_string_lossy(),
            "/tmp/h1-base/scopes"
        );
    }

    #[test]
    fn env_scope_wins_when_set() {
        let _guard = env_lock().lock().unwrap();
        // SAFETY: serialized by env_lock.
        unsafe { env::set_var("H1_SCOPE", "scope-test-123") };
        assert_eq!(scope_key(), "scope-test-123");
        unsafe { env::remove_var("H1_SCOPE") };
    }

    #[test]
    fn empty_env_scope_falls_back() {
        let _guard = env_lock().lock().unwrap();
        // SAFETY: serialized by env_lock.
        unsafe { env::set_var("H1_SCOPE", "   ") };
        assert_ne!(scope_key(), "   ");
        unsafe { env::remove_var("H1_SCOPE") };
    }

    #[test]
    fn parent_scope_used_when_no_h1_scope() {
        let _guard = env_lock().lock().unwrap();
        // SAFETY: serialized by env_lock.
        unsafe {
            env::remove_var("H1_SCOPE");
            env::set_var("H1_PARENT_SCOPE", "parent-scope-9");
            env::set_var("H1_SCOPE", "direct-wins");
        }
        assert_eq!(scope_key(), "direct-wins", "H1_SCOPE beats parent scope");
        // SAFETY: serialized by env_lock.
        unsafe { env::remove_var("H1_SCOPE") };
        assert_eq!(scope_key(), "parent-scope-9", "parent scope beats git/cwd");
        unsafe { env::remove_var("H1_PARENT_SCOPE") };
    }
}

#[cfg(test)]
mod dir_isolation {
    use crate::session;

    /// Same H1_DIR + same H1_SCOPE -> same session dir (reuse); different scope ->
    /// different dir (separate instance). One sequential test: env vars are global.
    #[test]
    fn session_dir_follows_scope() {
        let _guard = super::tests::env_lock().lock().unwrap();
        let base = std::env::temp_dir().join(format!("h1-scope-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // SAFETY: single test, no other lib test touches H1_DIR/H1_SCOPE.
        // SAFETY: serialized by env_lock.
        unsafe {
            std::env::set_var("H1_DIR", &base);
            std::env::set_var("H1_SCOPE", "scope-a");
        }
        let a1 = session::session_dir();
        unsafe { std::env::set_var("H1_SCOPE", "scope-b") };
        let b1 = session::session_dir();
        unsafe { std::env::set_var("H1_SCOPE", "scope-a") };
        let a2 = session::session_dir();
        unsafe {
            std::env::remove_var("H1_DIR");
            std::env::remove_var("H1_SCOPE");
        };
        assert_eq!(a1, a2, "same scope must reuse the same session dir");
        assert_ne!(a1, b1, "different scope must get its own session dir");
        assert!(a1.starts_with(&base));
        assert!(a1.parent().unwrap().ends_with("scopes"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
