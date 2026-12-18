//! Encrypted credential store for h1: one age passphrase-encrypted file.
//!
//! The file holds namespaces of secrets as JSON, encrypted with an age
//! scrypt passphrase. Wrong-passphrase decryption maps to
//! [`StoreError::BadPassphrase`] (age `DecryptError::DecryptionFailed`).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;

/// Secrets grouped by namespace, then by key.
type StoreData = BTreeMap<String, BTreeMap<String, String>>;

/// Errors returned by the credential store; never contain secret values.
#[derive(Debug)]
pub enum StoreError {
    /// The store file already exists.
    Exists,
    /// The store file does not exist.
    NotFound(PathBuf),
    /// Decryption failed because the passphrase is wrong.
    BadPassphrase,
    /// The file decrypted but its contents are invalid.
    Corrupt(String),
    /// One or more requested secrets are missing, listed by name only.
    MissingRefs(Vec<String>),
    /// State lock is currently held by another live process.
    Locked {
        path: PathBuf,
        holder: String,
        pid: u32,
    },
    /// An underlying I/O error.
    Io(io::Error),
}

impl fmt::Display for StoreError {
    /// Formats the error without ever including a secret value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Exists => write!(f, "store already exists"),
            StoreError::NotFound(path) => write!(f, "store not found: {}", path.display()),
            StoreError::BadPassphrase => write!(f, "incorrect passphrase"),
            StoreError::Corrupt(msg) => write!(f, "corrupt store: {msg}"),
            StoreError::MissingRefs(names) => write!(f, "missing secrets: {}", names.join(", ")),
            StoreError::Locked { path, holder, pid } => write!(
                f,
                "state lock {} is held by {holder} (pid {pid})",
                path.display()
            ),
            StoreError::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {
    /// Returns the underlying I/O error, if any.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(e) => Some(e),
            _ => None,
        }
    }
}

/// Path of the temporary file used by [`Store::save`].
fn tmp_path(path: &Path) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Creates the temporary file, with mode 0600 on unix at creation time. `create_new` refuses an
/// existing path (a stale file keeps its old mode, a symlink would be followed), so `save` removes
/// any leftover first.
#[cfg(unix)]
fn open_tmp(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Opens the temporary file on non-unix platforms.
#[cfg(not(unix))]
fn open_tmp(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// An encrypted credential store backed by a single file.
pub struct Store {
    /// Path of the store file.
    path: PathBuf,
    /// Passphrase, kept as a secret string and never printed.
    passphrase: SecretString,
    /// Secrets grouped by namespace, then by key.
    data: StoreData,
    /// Optional scrypt work factor override (low values are for tests only).
    work_factor: Option<u8>,
}

impl fmt::Debug for Store {
    /// Prints only the path and counts, never any value or the passphrase.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries: usize = self.data.values().map(BTreeMap::len).sum();
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("namespaces", &self.data.len())
            .field("entries", &entries)
            .finish()
    }
}

impl Store {
    /// Creates the store at `path`, failing with `Exists` if the file exists.
    pub fn create(path: impl Into<PathBuf>, passphrase: &str) -> Result<Store, StoreError> {
        Self::create_inner(path.into(), passphrase, None)
    }

    /// Creates a store with a given scrypt work factor; test-only fast path.
    #[cfg(test)]
    pub(crate) fn create_with_work_factor(
        path: impl Into<PathBuf>,
        passphrase: &str,
        log_n: u8,
    ) -> Result<Store, StoreError> {
        Self::create_inner(path.into(), passphrase, Some(log_n))
    }

    /// Shared implementation of `create` with an optional work factor.
    fn create_inner(
        path: PathBuf,
        passphrase: &str,
        work_factor: Option<u8>,
    ) -> Result<Store, StoreError> {
        if path.exists() {
            return Err(StoreError::Exists);
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder.recursive(true);
                builder.create(parent).map_err(StoreError::Io)?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent).map_err(StoreError::Io)?;
        }
        let store = Store {
            path,
            passphrase: SecretString::from(passphrase.to_owned()),
            data: BTreeMap::new(),
            work_factor,
        };
        store.save()?;
        Ok(store)
    }

    /// Opens an existing store, checking the passphrase by decrypting it.
    pub fn open(path: impl Into<PathBuf>, passphrase: &str) -> Result<Store, StoreError> {
        let path = path.into();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(path));
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        let store = Store {
            path,
            passphrase: SecretString::from(passphrase.to_owned()),
            data: BTreeMap::new(),
            work_factor: None,
        };
        let plaintext = store.decrypt_bytes(&bytes)?;
        let data: StoreData = serde_json::from_slice(&plaintext)
            .map_err(|_| StoreError::Corrupt(String::from("invalid store data")))?;
        Ok(Store { data, ..store })
    }

    /// Encrypts plaintext with the store passphrase.
    fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<Vec<u8>, StoreError> {
        let mut recipient = age::scrypt::Recipient::new(self.passphrase.clone());
        if let Some(log_n) = self.work_factor {
            recipient.set_work_factor(log_n);
        }
        age::encrypt(&recipient, plaintext)
            .map_err(|_| StoreError::Corrupt(String::from("failed to encrypt store")))
    }

    /// Decrypts ciphertext, mapping a wrong passphrase to `BadPassphrase`.
    fn decrypt_bytes(&self, ciphertext: &[u8]) -> Result<Vec<u8>, StoreError> {
        let identity = age::scrypt::Identity::new(self.passphrase.clone());
        age::decrypt(&identity, ciphertext).map_err(|e| match e {
            age::DecryptError::DecryptionFailed => StoreError::BadPassphrase,
            age::DecryptError::Io(inner) => StoreError::Io(inner),
            age::DecryptError::ExcessiveWork { .. } => {
                StoreError::Corrupt(String::from("excessive scrypt work factor"))
            }
            _ => StoreError::Corrupt(String::from("invalid encrypted store")),
        })
    }

    /// Sets a secret in memory only; call `save` to persist it.
    pub fn set(&mut self, ns: &str, key: &str, value: &str) {
        self.data
            .entry(ns.to_owned())
            .or_default()
            .insert(key.to_owned(), value.to_owned());
    }

    /// Returns a secret value, if present.
    pub fn get(&self, ns: &str, key: &str) -> Option<&str> {
        self.data.get(ns)?.get(key).map(String::as_str)
    }

    /// Removes a secret, returning true if it was present.
    pub fn remove(&mut self, ns: &str, key: &str) -> bool {
        let Some(keys) = self.data.get_mut(ns) else {
            return false;
        };
        let removed = keys.remove(key).is_some();
        if keys.is_empty() {
            self.data.remove(ns);
        }
        removed
    }

    /// Lists all (namespace, key) pairs in sorted order, never values.
    pub fn list(&self) -> Vec<(String, String)> {
        self.data
            .iter()
            .flat_map(|(ns, keys)| keys.keys().map(move |key| (ns.clone(), key.clone())))
            .collect()
    }

    /// Encrypts and atomically writes the store via a 0600 temporary file.
    pub fn save(&self) -> Result<(), StoreError> {
        let json = serde_json::to_vec(&self.data)
            .map_err(|_| StoreError::Corrupt(String::from("failed to serialize store")))?;
        let ciphertext = self.encrypt_bytes(&json)?;
        let tmp = tmp_path(&self.path);
        // A leftover from a crashed save must not be reused: it may have a looser mode.
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }
        let mut file = open_tmp(&tmp).map_err(StoreError::Io)?;
        if let Err(e) = file.write_all(&ciphertext).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(StoreError::Io(e));
        }
        drop(file);
        fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            StoreError::Io(e)
        })?;
        Ok(())
    }

    /// Returns the requested secrets as ("ns.key", value) pairs.
    pub fn scope(&self, wants: &[(&str, &str)]) -> Result<Vec<(String, String)>, StoreError> {
        let mut found = Vec::with_capacity(wants.len());
        let mut missing = Vec::new();
        for (ns, key) in wants {
            match self.get(ns, key) {
                Some(value) => found.push((format!("{ns}.{key}"), value.to_owned())),
                None => missing.push(format!("{ns}.{key}")),
            }
        }
        if missing.is_empty() {
            Ok(found)
        } else {
            Err(StoreError::MissingRefs(missing))
        }
    }

    /// Returns the path of the store file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Exclusive atomic filesystem state lock (`0600` on Unix) used by Terraform-style
/// `h1 apply` / `h1 destroy` reconciliation so concurrent runs never corrupt fleet state
/// and zero stray temp files are left behind.
#[derive(Debug)]
pub struct StateLock {
    path: PathBuf,
}

struct LockRecord {
    pid: u32,
    holder: String,
    acquired_ms: u64,
}

impl LockRecord {
    fn to_json_bytes(&self) -> Vec<u8> {
        serde_json::json!({
            "pid": self.pid,
            "holder": self.holder,
            "acquired_ms": self.acquired_ms,
        })
        .to_string()
        .into_bytes()
    }

    fn from_json_bytes(bytes: &[u8]) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        Some(Self {
            pid: v.get("pid")?.as_u64()? as u32,
            holder: v.get("holder")?.as_str()?.to_owned(),
            acquired_ms: v.get("acquired_ms").and_then(|x| x.as_u64()).unwrap_or(0),
        })
    }
}

fn pid_is_alive_local(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                if let Some(after) = stat.rsplit_once(')').map(|(_, r)| r.trim_start())
                    && matches!(after.chars().next(), Some('Z' | 'X' | 'x'))
                {
                    return false;
                }
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(true)
    }
}

impl StateLock {
    /// Acquire an exclusive lock at `path`, waiting up to `timeout` if held by a live process.
    /// Automatically reclaims stale locks left by crashed PIDs.
    pub fn acquire(
        path: impl Into<PathBuf>,
        holder: &str,
        timeout: std::time::Duration,
    ) -> Result<Self, StoreError> {
        let path = path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder.recursive(true);
                builder.create(parent).map_err(StoreError::Io)?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent).map_err(StoreError::Io)?;
        }
        let deadline = std::time::Instant::now() + timeout;
        let acquired_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let record = LockRecord {
            pid: std::process::id(),
            holder: holder.to_owned(),
            acquired_ms,
        };
        let payload = record.to_json_bytes();

        loop {
            match open_tmp(&path) {
                Ok(mut file) => {
                    if let Err(e) = file.write_all(&payload).and_then(|()| file.sync_all()) {
                        let _ = fs::remove_file(&path);
                        return Err(StoreError::Io(e));
                    }
                    return Ok(StateLock { path });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let existing: Option<LockRecord> = fs::read(&path)
                        .ok()
                        .and_then(|b| LockRecord::from_json_bytes(&b));
                    if let Some(ref rec) = existing
                        && !pid_is_alive_local(rec.pid)
                    {
                        // Stale lock from a dead process: remove and retry immediately.
                        let _ = fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        let (h, p) = existing
                            .map(|r| (r.holder, r.pid))
                            .unwrap_or_else(|| (String::from("unknown"), 0));
                        return Err(StoreError::Locked {
                            path,
                            holder: h,
                            pid: p,
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(StoreError::Io(e)),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// Low scrypt work factor used by every test for speed.
    const TEST_LOG_N: u8 = 3;
    /// Throwaway passphrase used by every test.
    const TEST_PASS: &str = "test-pass";

    /// Creates a fresh store in a new temp dir and returns it with its path.
    fn fresh_store() -> (tempfile::TempDir, PathBuf, Store) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("sub").join("store.age");
        let store =
            Store::create_with_work_factor(&path, TEST_PASS, TEST_LOG_N).expect("create store");
        (dir, path, store)
    }

    /// Opening with a wrong passphrase fails with `BadPassphrase`.
    #[test]
    fn wrong_passphrase() {
        let (_dir, path, mut store) = fresh_store();
        store.set("ns", "k", "v");
        store.save().expect("save");
        assert!(matches!(
            Store::open(&path, "wrong-pass"),
            Err(StoreError::BadPassphrase)
        ));
    }

    /// The store file is 0600 and its parent directory is 0700 (unix only).
    #[cfg(unix)]
    #[test]
    fn file_and_dir_modes() {
        let (_dir, path, _store) = fresh_store();
        let file_mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let parent = path.parent().expect("parent");
        let dir_mode = fs::metadata(parent)
            .expect("dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    /// Debug output never contains a stored secret value.
    #[test]
    fn debug_hides_values() {
        let (_dir, _path, mut store) = fresh_store();
        store.set("ns", "k", "s3cret-value");
        assert!(!format!("{store:?}").contains("s3cret-value"));
        assert!(!format!("{store:?}").contains(TEST_PASS));
    }

    /// Raw file bytes on disk never contain a stored secret value.
    #[test]
    fn disk_bytes_hide_values() {
        let (_dir, path, mut store) = fresh_store();
        store.set("ns", "k", "s3cret-value");
        store.save().expect("save");
        let bytes = fs::read(&path).expect("read file");
        assert!(!bytes.windows(12).any(|w| w == b"s3cret-value"));
    }

    /// Merged lifecycle and error cases: round-trip, create-existing, scope-missing, open-missing, no-leftover-tmp and stale-tmp.
    #[test]
    fn store_lifecycle_and_errors() {
        // was: round_trip
        {
            let (_dir, path, mut store) = fresh_store();
            store.set("ns1", "key1", "s3cret-value");
            store.set("ns1", "key2", "other");
            store.set("ns2", "key1", "third");
            store.save().expect("save");
            let opened = Store::open(&path, TEST_PASS).expect("open");
            assert_eq!(opened.get("ns1", "key1"), Some("s3cret-value"));
            assert_eq!(opened.get("ns1", "key2"), Some("other"));
            assert_eq!(opened.get("ns2", "key1"), Some("third"));
            assert_eq!(opened.get("ns1", "missing"), None);
            assert_eq!(
                opened.list(),
                vec![
                    (String::from("ns1"), String::from("key1")),
                    (String::from("ns1"), String::from("key2")),
                    (String::from("ns2"), String::from("key1")),
                ]
            );
        }
        // was: create_existing
        {
            let (_dir, path, _store) = fresh_store();
            assert!(matches!(
                Store::create(&path, TEST_PASS),
                Err(StoreError::Exists)
            ));
        }
        // was: scope_missing
        {
            let (_dir, _path, mut store) = fresh_store();
            store.set("a", "x", "s3cret-value");
            store.set("b", "y", "other");
            let got = store.scope(&[("b", "y"), ("a", "x")]).expect("scope");
            assert_eq!(
                got,
                vec![
                    (String::from("b.y"), String::from("other")),
                    (String::from("a.x"), String::from("s3cret-value")),
                ]
            );
            let err = store
                .scope(&[("a", "x"), ("a", "nope")])
                .expect_err("missing scope");
            let msg = format!("{err}");
            match err {
                StoreError::MissingRefs(names) => assert_eq!(names, vec![String::from("a.nope")]),
                other => panic!("unexpected scope error: {other}"),
            }
            assert!(msg.contains("a.nope"));
            assert!(!msg.contains("s3cret-value"));
        }
        // was: open_missing
        {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("nope.age");
            assert!(matches!(
                Store::open(&path, TEST_PASS),
                Err(StoreError::NotFound(_))
            ));
        }
        // was: no_leftover_tmp
        {
            let (_dir, path, mut store) = fresh_store();
            store.set("ns", "k", "v");
            store.save().expect("save");
            assert!(!tmp_path(&path).exists());
        }
        // was: stale_tmp_is_not_reused
        {
            let (_dir, path, mut store) = fresh_store();
            let tmp = tmp_path(&path);
            fs::write(&tmp, b"junk from a crashed save").expect("plant stale tmp");
            #[cfg(unix)]
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).expect("loosen mode");
            store.set("ns", "k", "v");
            store.save().expect("save over a stale tmp");
            assert!(!tmp.exists(), "tmp is renamed away");
            #[cfg(unix)]
            {
                let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
                assert_eq!(
                    mode, 0o600,
                    "the saved file is private even after a stale 0644 tmp"
                );
            }
            assert_eq!(
                Store::open(&path, TEST_PASS).expect("open").get("ns", "k"),
                Some("v")
            );
        }
    }

    #[test]
    fn state_lock_is_exclusive_reclaims_stale_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("fleet.state.lock");
        let guard = StateLock::acquire(&lock_path, "apply-1", std::time::Duration::from_millis(50))
            .expect("first lock");
        #[cfg(unix)]
        {
            let mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let err = StateLock::acquire(&lock_path, "apply-2", std::time::Duration::from_millis(50))
            .expect_err("second lock must fail while held");
        assert!(matches!(err, StoreError::Locked { .. }));
        drop(guard);
        assert!(!lock_path.exists(), "lock file removed on drop");

        // Plant a stale lock with an unreachable dead PID and verify reclamation.
        fs::write(
            &lock_path,
            r#"{"pid":99999999,"holder":"crashed","acquired_ms":1}"#,
        )
        .unwrap();
        let reclaimed =
            StateLock::acquire(&lock_path, "apply-3", std::time::Duration::from_millis(50))
                .expect("stale lock reclaimed");
        drop(reclaimed);
        assert!(!lock_path.exists());
    }
}
