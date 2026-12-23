//! The secret store: one gpg file per secret in the H1 folder, encrypted to a
//! key of its own. Setting a secret needs no passphrase. Reading one does, and
//! the passphrase is forgotten as soon as the values are out, so nothing that
//! starts afterwards can use it. Only names are ever on disk in the clear.

use crate::env::Vars;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The user id of the store's key.
const KEY: &str = "h1 secret store";

/// The most one secret may hold: more than any variable a process takes.
pub const LIMIT: usize = 64 * 1024;

pub struct Store {
    dir: PathBuf,
}

/// A name a process can be given: a variable name that is also a safe file name.
pub fn is_name(name: &str) -> bool {
    crate::env::is_name(name) && name.len() <= 128
}

impl Store {
    /// The store of the H1 folder at `home`.
    pub fn at(home: &Path) -> Store {
        Store {
            dir: home.join("secrets"),
        }
    }

    fn keys(&self) -> PathBuf {
        self.dir.join("gpg")
    }

    fn file(&self, name: &str) -> Result<PathBuf, String> {
        if !is_name(name) {
            return Err(format!("`{name}` is not a variable name"));
        }
        Ok(self.dir.join(format!("{name}.gpg")))
    }

    /// Whether `h1 secret init` has made the key.
    pub fn ready(&self) -> bool {
        std::fs::read_dir(self.keys().join("private-keys-v1.d"))
            .is_ok_and(|mut keys| keys.any(|k| k.is_ok()))
    }

    /// The stored names, sorted. No store is no names.
    pub fn names(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter_map(|f| f.strip_suffix(".gpg").map(str::to_owned))
            .filter(|n| is_name(n))
            .collect();
        names.sort_unstable();
        names
    }

    fn gpg(&self) -> Command {
        let mut command = Command::new("gpg");
        command
            .arg("--homedir")
            .arg(self.keys())
            .args(["--quiet", "--no-greeting"]);
        // A passphrase typed at this terminal is asked for on this terminal.
        if let Some(tty) = terminal() {
            command.env("GPG_TTY", tty);
        }
        command
    }

    /// The store's folders, closed to other users, and the agent's settings:
    /// no offer to save the passphrase in a keyring, a short memory, and ten
    /// minutes to type it (pinentry's own limit is one).
    fn prepare(&self) -> Result<(), String> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let failed = |e: std::io::Error| format!("{}: {e}", self.dir.display());
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.keys())
            .map_err(failed)?;
        for dir in [&self.dir, &self.keys()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(failed)?;
        }
        write_private(
            &self.keys().join("gpg-agent.conf"),
            b"no-allow-external-cache\ndefault-cache-ttl 30\nmax-cache-ttl 60\npinentry-timeout 600\n",
        )
        .map_err(failed)
    }

    /// Make the store's key. gpg asks the owner for the passphrase; H1 never
    /// sees it.
    pub fn init(&self) -> Result<(), String> {
        if self.ready() {
            return Err(format!(
                "there is a secret store already, at {}",
                self.dir.display()
            ));
        }
        self.prepare()?;
        let status = self
            .gpg()
            .args([
                "--quick-generate-key",
                KEY,
                "future-default",
                "default",
                "never",
            ])
            .status()
            .map_err(missing)?;
        self.lock();
        if !status.success() || !self.ready() {
            return Err("gpg made no key; run `h1 secret init` again".into());
        }
        Ok(())
    }

    /// Encrypt `value` under `name`, replacing what was there.
    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let file = self.file(name)?;
        if !self.ready() {
            return Err("there is no secret store yet: run `h1 secret init`".into());
        }
        if value.is_empty() {
            return Err(format!("{name}: an empty value is not stored"));
        }
        if value.len() > LIMIT || value.contains('\0') {
            return Err(format!("{name}: a value is text of at most {LIMIT} bytes"));
        }
        let mut child = self
            .gpg()
            .args(["--batch", "--trust-model", "always", "--encrypt"])
            .args(["--recipient", KEY])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(missing)?;
        // Small enough that gpg's output never fills its pipe while we write.
        let wrote = child
            .stdin
            .take()
            .map(|mut pipe| pipe.write_all(value.as_bytes()));
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() || !matches!(wrote, Some(Ok(()))) {
            return Err(format!(
                "{name}: gpg could not encrypt: {}",
                said(&out.stderr)
            ));
        }
        write_private(&file, &out.stdout).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// Delete `name`; false if it was not there.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        match std::fs::remove_file(self.file(name)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{name}: {e}")),
        }
    }

    /// The values of `names`, asking for the passphrase if `ask` allows it,
    /// then forgetting it.
    pub fn open(&self, names: &[String], ask: bool) -> Result<Vars, String> {
        // One reader at a time: the last step ends the agent another would use.
        let turn = std::fs::File::create(self.dir.join("lock"))
            .and_then(|f| f.lock().map(|()| f))
            .map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let mut values = Vars::new();
        let read = names.iter().try_for_each(|name| {
            let file = self.file(name)?;
            if !file.exists() {
                return Err(format!("{name} is not in the secret store"));
            }
            let mut command = self.gpg();
            if !ask {
                command.args(["--batch", "--pinentry-mode", "error"]);
            }
            let out = command
                .arg("--decrypt")
                .arg(&file)
                .stdin(Stdio::null())
                .output()
                .map_err(missing)?;
            if !out.status.success() {
                return Err(format!(
                    "{name}: the secret store stayed locked: {}",
                    said(&out.stderr)
                ));
            }
            let value = String::from_utf8(out.stdout)
                .map_err(|_| format!("{name}: the stored value is not text"))?;
            values.insert(name.clone(), value);
            Ok(())
        });
        self.lock();
        drop(turn);
        read.map(|()| values)
    }

    /// Forget the passphrase: end the store's own gpg-agent, and no other.
    pub fn lock(&self) {
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(self.keys())
            .args(["--kill", "all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn missing(e: std::io::Error) -> String {
    format!("cannot run gpg ({e}); the secret store needs GnuPG")
}

/// gpg's last complaint, without its own name in front.
fn said(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let last = text.lines().rfind(|l| !l.trim().is_empty());
    last.map_or_else(
        || "gpg gave no reason".into(),
        |l| l.trim_start_matches("gpg: ").to_owned(),
    )
}

/// Replace `path` with `bytes`, readable by the owner alone from the start.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(bytes)?;
    std::fs::rename(temp, path)
}

/// The terminal this process reads from, if it has one.
fn terminal() -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is writable for the length given.
    let failed = unsafe { libc::ttyname_r(0, buf.as_mut_ptr().cast(), buf.len()) };
    let end = buf.iter().position(|&b| b == 0)?;
    (failed == 0 && end > 0).then(|| std::ffi::OsString::from_vec(buf[..end].to_vec()))
}

/// One secret from the keyboard without showing it, or the whole of a pipe.
/// One final newline is the Enter or the echo's, not the secret's.
pub fn read_value(name: &str) -> Result<String, String> {
    let mut before = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr fills the struct when it returns 0, and only then is
    // it read.
    let typed = unsafe { libc::tcgetattr(0, before.as_mut_ptr()) } == 0;
    let mut text = String::new();
    let read = if typed {
        // SAFETY: initialized by the successful tcgetattr above.
        let before = unsafe { before.assume_init() };
        let mut quiet = before;
        quiet.c_lflag &= !libc::ECHO;
        eprint!("{name} (typing stays hidden): ");
        // SAFETY: both structs are valid settings for the terminal on fd 0.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &quiet) };
        let read = std::io::stdin().read_line(&mut text);
        // SAFETY: restores the settings read above.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &before) };
        eprintln!();
        read
    } else {
        std::io::stdin()
            .take(LIMIT as u64 + 2)
            .read_to_string(&mut text)
    };
    read.map_err(|e| format!("{name}: {e}"))?;
    let text = text.strip_suffix('\n').unwrap_or(&text);
    Ok(text.strip_suffix('\r').unwrap_or(text).to_owned())
}
