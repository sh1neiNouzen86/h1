//! The secret store: one gpg file per secret in the H1 folder, encrypted to a
//! key of its own. Setting a secret needs no passphrase. By default every
//! read asks for it, and it is forgotten as soon as the values are out, so
//! nothing that starts afterwards can use it. `keep` trades that for no
//! asking: the passphrase is sealed to this machine. Only names are ever on
//! disk in the clear.

use crate::env::Vars;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The user id of the store's key.
const KEY: &str = "h1 secret store";

/// The kept passphrase, sealed, inside the store folder.
const KEPT: &str = "passphrase.cred";

/// The most one secret may hold: more than any variable a process takes.
pub const LIMIT: usize = 64 * 1024;

pub struct Store {
    dir: PathBuf,
    /// The command that seals and unseals the kept passphrase.
    sealer: Vec<std::ffi::OsString>,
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
            sealer: vec!["systemd-creds".into()],
        }
    }

    /// Seal with another command. Tests only: no flag or variable sets this.
    pub fn sealed_by(mut self, command: &[&str]) -> Store {
        self.sealer = command.iter().map(|part| (*part).into()).collect();
        self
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

    /// One reader at a time: the last step ends the agent another would use.
    fn turn(&self) -> Result<std::fs::File, String> {
        std::fs::File::create(self.dir.join("lock"))
            .and_then(|f| f.lock().map(|()| f))
            .map_err(|e| format!("{}: {e}", self.dir.display()))
    }

    /// `value` encrypted to the store's key. No passphrase needed.
    fn encrypt(&self, value: &str) -> Result<Vec<u8>, String> {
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
            return Err(said(&out.stderr));
        }
        Ok(out.stdout)
    }

    /// One file decrypted: with `passphrase` on stdin if given, else by
    /// asking if `ask`, else not at all.
    fn decrypt(&self, file: &Path, passphrase: Option<&str>, ask: bool) -> Result<Vec<u8>, String> {
        let mut command = self.gpg();
        if passphrase.is_some() {
            command.args([
                "--batch",
                "--pinentry-mode",
                "loopback",
                "--passphrase-fd",
                "0",
            ]);
        } else if !ask {
            command.args(["--batch", "--pinentry-mode", "error"]);
        }
        let mut child = command
            .arg("--decrypt")
            .arg(file)
            .stdin(if passphrase.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(missing)?;
        let wrote = match passphrase {
            Some(passphrase) => child
                .stdin
                .take()
                .map(|mut pipe| pipe.write_all(passphrase.as_bytes())),
            None => None,
        };
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() || (passphrase.is_some() && !matches!(wrote, Some(Ok(())))) {
            return Err(said(&out.stderr));
        }
        Ok(out.stdout)
    }

    /// The sealer run with `args` after its fixed flags; `input` on stdin.
    fn run_sealer(
        &self,
        args: &[&std::ffi::OsStr],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        let needed = "keeping the passphrase needs systemd 256 or newer";
        let Some((program, before)) = self.sealer.split_first() else {
            return Err(needed.into());
        };
        let mut child = Command::new(program)
            .args(before)
            .args(["--user", "--no-ask-password", "--name=h1-secret-store"])
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {} ({e}); {needed}", program.to_string_lossy()))?;
        let wrote = match input {
            Some(input) => child.stdin.take().map(|mut pipe| pipe.write_all(input)),
            None => None,
        };
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() || (input.is_some() && !matches!(wrote, Some(Ok(())))) {
            let text = String::from_utf8_lossy(&out.stderr);
            let last = text
                .lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("no reason given");
            return Err(format!("{}; {needed}", last.trim()));
        }
        Ok(out.stdout)
    }

    fn seal(&self, passphrase: &str) -> Result<Vec<u8>, String> {
        self.run_sealer(
            &["encrypt".as_ref(), "-".as_ref(), "-".as_ref()],
            Some(passphrase.as_bytes()),
        )
    }

    fn unseal(&self) -> Result<String, String> {
        let file = self.dir.join(KEPT);
        let bytes = self.run_sealer(&["decrypt".as_ref(), file.as_os_str(), "-".as_ref()], None)?;
        String::from_utf8(bytes).map_err(|_| "the kept passphrase is not text".into())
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
        let bytes = self
            .encrypt(value)
            .map_err(|e| format!("{name}: gpg could not encrypt: {e}"))?;
        write_private(&file, &bytes).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// Delete `name`; false if it was not there.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        match std::fs::remove_file(self.file(name)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{name}: {e}")),
        }
    }

    /// Whether the passphrase is kept, sealed to this machine.
    pub fn kept(&self) -> bool {
        self.dir.join(KEPT).is_file()
    }

    /// Keep `passphrase`, sealed, so opening the store stops asking. It is
    /// checked against the store first; a wrong one keeps nothing.
    pub fn keep(&self, passphrase: &str) -> Result<(), String> {
        if !self.ready() {
            return Err("there is no secret store yet: run `h1 secret init`".into());
        }
        if passphrase.is_empty() || passphrase.contains('\n') {
            return Err("a passphrase is not empty and holds no newline".into());
        }
        let turn = self.turn()?;
        self.lock();
        let kept = (|| {
            let probe_bytes = self
                .encrypt("h1")
                .map_err(|e| format!("gpg could not encrypt: {e}"))?;
            let probe = self.dir.join("probe.tmp");
            write_private(&probe, &probe_bytes).map_err(|e| format!("{}: {e}", probe.display()))?;
            let opened = self.decrypt(&probe, Some(passphrase), false);
            let _ = std::fs::remove_file(&probe);
            self.lock();
            if !matches!(&opened, Ok(bytes) if bytes == b"h1") {
                return Err("that passphrase does not open the store".into());
            }
            let sealed = self.seal(passphrase)?;
            let file = self.dir.join(KEPT);
            write_private(&file, &sealed).map_err(|e| format!("{}: {e}", file.display()))?;
            match self.unseal() {
                Ok(back) if back == passphrase => Ok(()),
                Ok(_) => {
                    let _ = std::fs::remove_file(&file);
                    Err("the sealed passphrase did not read back; not keeping it".into())
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&file);
                    Err(e)
                }
            }
        })();
        self.lock();
        drop(turn);
        kept
    }

    /// Stop keeping the passphrase; false if it was not kept.
    pub fn forget(&self) -> Result<bool, String> {
        let file = self.dir.join(KEPT);
        match std::fs::remove_file(&file) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{}: {e}", file.display())),
        }
    }

    /// The values of `names`: unasked if the passphrase is kept, else asking
    /// for it if `ask` allows, then forgetting it either way.
    pub fn open(&self, names: &[String], ask: bool) -> Result<Vars, String> {
        let turn = self.turn()?;
        let read = (|| {
            let mut passphrase = if self.kept() {
                match self.unseal() {
                    Ok(passphrase) => Some(passphrase),
                    Err(e) if ask => {
                        eprintln!("h1: the kept passphrase does not work ({e}); asking instead");
                        None
                    }
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            let mut values = Vars::new();
            for name in names {
                let file = self.file(name)?;
                if !file.exists() {
                    return Err(format!("{name} is not in the secret store"));
                }
                let bytes = match self.decrypt(&file, passphrase.as_deref(), ask) {
                    Ok(bytes) => bytes,
                    Err(e) if passphrase.is_some() && ask => {
                        eprintln!("h1: the kept passphrase does not work ({e}); asking instead");
                        passphrase = None;
                        self.decrypt(&file, None, ask)
                            .map_err(|e| format!("{name}: the secret store stayed locked: {e}"))?
                    }
                    Err(e) => {
                        return Err(format!("{name}: the secret store stayed locked: {e}"));
                    }
                };
                let value = String::from_utf8(bytes)
                    .map_err(|_| format!("{name}: the stored value is not text"))?;
                values.insert(name.clone(), value);
            }
            Ok(values)
        })();
        self.lock();
        drop(turn);
        read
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
