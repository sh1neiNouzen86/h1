//! Secret vaults: where `${vault.NAME.KEY}` values come from.
//!
//! A `vault "NAME" { provider = ... }` block only describes WHERE a secret lives. Nothing is read
//! at parse, check or plan time: the value is fetched when `h1 up` opens a lab, held in
//! memory for that run, handed to the program through its ENVIRONMENT (never a command line, which
//! every process on the machine can read) and scrubbed from every message h1 prints.
//!
//! Built-in adapters are listed in [`PROVIDERS`]; `schema` validates a vault block against that
//! table. A NEW backend does not need a core edit: the `plugin` provider runs an external helper
//! program `h1-vault-<name>` found on PATH (see [`plugin_program`]). The contract is
//! `h1-vault-<name> <ref> <key>`, settings in `H1_VAULT_OPT_*` env vars, the value on stdout.

use crate::diag::suggest;
use crate::spec::Vault;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// One adapter: its name, the optional keys a `vault` block may carry for it, the required ones,
/// and the external program it needs on PATH (`""` when it needs none: `dotenv` reads a file,
/// `env` reads the process environment, and `command` uses the vault block's own argv).
/// `vault status` readiness is derived from this table: a CLI provider is ready iff its
/// program (or the configured `command` override for it) is found on PATH.
pub struct ProviderInfo {
    pub name: &'static str,
    pub keys: &'static [&'static str],
    pub required: &'static [&'static str],
    pub summary: &'static str,
    pub program: &'static str,
}

pub const PROVIDERS: &[ProviderInfo] = &[
    ProviderInfo {
        name: "dotenv",
        keys: &["path"],
        required: &[],
        summary: "KEY=VALUE file; path is relative to the .bp file (default .env)",
        program: "",
    },
    ProviderInfo {
        name: "env",
        keys: &[],
        required: &[],
        summary: "the process environment",
        program: "",
    },
    ProviderInfo {
        name: "command",
        keys: &["command"],
        required: &["command"],
        summary: "any CLI: an argv list where {ref} and {key} are substituted; the value is its stdout",
        program: "",
    },
    ProviderInfo {
        name: "1password",
        keys: &["account"],
        required: &[],
        summary: "1Password CLI: op read <ref> (ref is an op://vault/item/field URI)",
        program: "op",
    },
    ProviderInfo {
        name: "bitwarden",
        keys: &[],
        required: &[],
        summary: "Bitwarden CLI: bw get password|username|notes|uri|totp <item>, or <item>#<field> for a custom field (needs BW_SESSION / bw unlock)",
        program: "bw",
    },
    ProviderInfo {
        name: "bitwarden-secrets",
        keys: &[],
        required: &[],
        summary: "Bitwarden Secrets Manager CLI: bws secret get <id>; the value is the JSON field value",
        program: "bws",
    },
    ProviderInfo {
        name: "store",
        keys: &["path"],
        required: &[],
        summary: "h1's own encrypted store (age passphrase file): ref is NAMESPACE.KEY, path defaults to <config dir>/store.age, the passphrase comes from H1_STORE_PASSPHRASE",
        program: "",
    },
    ProviderInfo {
        name: "plugin",
        keys: &["plugin", "options", "account", "command"],
        required: &["plugin"],
        summary: "external helper h1-vault-<plugin> on PATH: called with <ref> <key>, value on stdout, options in H1_VAULT_OPT_* env vars",
        program: "",
    },
    ProviderInfo {
        name: "keychain",
        keys: &["account"],
        required: &[],
        summary: "macOS keychain: security find-generic-password -s <ref> -w",
        program: "security",
    },
];

/// A `plugin` vault runs the helper `h1-vault-<plugin>`. The helper is looked up by name on PATH
/// only when a secret is fetched or `vault status` runs; h1 keeps no registry and scans nothing
/// at startup, `check` and `plan` never look for it or run it.
pub fn plugin_program(plugin: &str) -> String {
    format!("h1-vault-{plugin}")
}

/// A plugin name is part of a program name, so it must be a plain token: no path separators.
pub fn valid_plugin_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
}

/// Optional check-time knowledge about a plugin h1 ships docs for. It only validates option names;
/// it plays no part in dispatch, and a plugin missing from this table works the same way.
pub struct PluginInfo {
    pub name: &'static str,
    pub options: &'static [&'static str],
    pub required_options: &'static [&'static str],
    pub needs_account: bool,
}

pub const KNOWN_PLUGINS: &[PluginInfo] = &[PluginInfo {
    name: "aliasvault",
    options: &["url", "keychain_service", "password_env"],
    required_options: &["url"],
    needs_account: true,
}];

pub fn known_plugin(name: &str) -> Option<&'static PluginInfo> {
    KNOWN_PLUGINS.iter().find(|p| p.name == name)
}

/// The program a vault needs on PATH: the vault block's `command` override, else the provider's
/// own program, else (for `plugin`) `h1-vault-<plugin>`. Empty when it needs none.
pub fn vault_program(vault: &Vault, info: &ProviderInfo) -> String {
    if let Some(first) = vault.command.first() {
        return first.clone();
    }
    match (info.name, &vault.plugin) {
        ("plugin", Some(p)) => plugin_program(p),
        _ => info.program.to_owned(),
    }
}

/// A vault `path` setting: `~/` is the home directory, an absolute path is itself, anything
/// else is relative to the `.bp` file.
pub fn resolve_vault_path(
    raw: &str,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, String> {
    if let Some(rest) = raw.strip_prefix("~/") {
        env("HOME")
            .map(|home| PathBuf::from(home).join(rest))
            .ok_or_else(|| "HOME is not set".to_owned())
    } else if Path::new(raw).is_absolute() {
        Ok(PathBuf::from(raw))
    } else {
        Ok(base_dir.join(raw))
    }
}

/// The credential store file when no path is configured: `$H1_STORE`, else `store.age` in the h1
/// config directory. An empty `H1_STORE` counts as unset. The one place this is decided, so
/// `up`, `vault status` and `h1 secret` always look at the same file.
pub fn default_store_path(env: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    if let Some(path) = env("H1_STORE").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    crate::pick::config_dir()
        .map(|dir| dir.join("store.age"))
        .ok_or_else(|| "no h1 config directory (set H1_CONFIG_DIR or HOME)".to_owned())
}

/// The store file of a `store` vault: its `path` setting when it has one, else the default.
pub fn store_file(
    configured: Option<&str>,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, String> {
    match configured {
        Some(raw) => resolve_vault_path(raw, base_dir, env),
        None => default_store_path(env),
    }
}

pub fn provider(name: &str) -> Option<&'static ProviderInfo> {
    PROVIDERS.iter().find(|p| p.name == name)
}

pub fn provider_names() -> Vec<&'static str> {
    PROVIDERS.iter().map(|p| p.name).collect()
}

/// Secret values shorter than this are not scrubbed from text: replacing a 1-2 character value
/// would mangle every message.
const MIN_SCRUB_LEN: usize = 3;

/// Provider/command output larger than this is rejected, so a broken or hostile CLI cannot make
/// h1 buffer unbounded output in memory.
const MAX_OUTPUT_BYTES: usize = 1 << 20;

/// Replace every known secret value in `text` with `***`.
pub fn scrub(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    let mut sorted: Vec<&String> = secrets
        .iter()
        .filter(|s| s.len() >= MIN_SCRUB_LEN)
        .collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in sorted {
        out = out.replace(s.as_str(), "***");
    }
    out
}

/// Parse `KEY=VALUE` lines: `#` comments, optional `export `, single quotes (raw), double quotes
/// (`\n`, `\"`, `\\` escapes), an unquoted value ends at ` #`. No interpolation, no multi-line values.
/// A leading UTF-8 BOM is stripped and CRLF line endings are accepted. Duplicate keys: the LAST
/// occurrence wins.
pub fn parse_dotenv(text: &str) -> HashMap<String, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            continue;
        }
        let value = value.trim();
        let parsed = if let Some(rest) = value.strip_prefix('"') {
            let mut s = String::new();
            let mut chars = rest.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some(other) => s.push(other),
                        None => s.push('\\'),
                    },
                    other => s.push(other),
                }
            }
            s
        } else if let Some(rest) = value.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or("").to_owned()
        } else {
            match value.find(" #") {
                Some(i) => value[..i].trim_end().to_owned(),
                None => value.to_owned(),
            }
        };
        out.insert(key.to_owned(), parsed);
    }
    out
}

/// Kill the child's whole process group (Unix): the child was spawned with `process_group(0)`,
/// so its pid is the group id and `kill -KILL -- -<pid>` takes down children it spawned too.
/// A no-op elsewhere, where the caller also kills the child directly.
#[cfg(unix)]
fn kill_process_group(child: &Child) {
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg("--")
        .arg(format!("-{}", child.id()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_process_group(_child: &Child) {}

/// `Command::spawn`, retried while the program file is "busy". ETXTBSY (errno 26 on Linux and macOS) is
/// transient by definition: it appears when the file was written an instant ago and a handle opened for
/// writing is still alive, for example in a forked child that has not reached `exec` yet. Any other error,
/// including a missing program, is returned at once.
pub(crate) fn spawn_retrying(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        const ETXTBSY: i32 = 26;
        for _ in 0..40 {
            match cmd.spawn() {
                Err(e) if e.raw_os_error() == Some(ETXTBSY) => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                other => return other,
            }
        }
    }
    cmd.spawn()
}

/// Run `argv` (no shell), return stdout without its trailing newline. This is the ONE shared
/// failure path for every external vault provider (the `command` arm and the CLI providers
/// via `run_provider`): on a non-zero exit the error carries the program name and the exit
/// status ONLY — never the arguments and never anything the program printed, because stdout
/// or stderr can hold the very secret being fetched, which is not yet cached and so cannot
/// be scrubbed by the caller. The one piece of stderr that survives is synthesized, not
/// quoted: stderr mentioning locking becomes the marker `vault is locked`, so callers can
/// still offer an unlock hint.
pub fn run_command(
    argv: &[String],
    extra_env: &[(String, String)],
    timeout: Duration,
) -> Result<String, String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| "empty command".to_owned())?;
    let name = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_owned();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(extra_env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Own process group, so a timeout can kill the whole tree and leave no orphan children.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = spawn_retrying(&mut cmd).map_err(|e| format!("could not run {name}: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = Read::take(&mut stdout, (MAX_OUTPUT_BYTES + 1) as u64).read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = Read::take(&mut stderr, (MAX_OUTPUT_BYTES + 1) as u64).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_process_group(&child);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{name} did not finish within {}s",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting for {name}: {e}")),
        }
    };
    let out = out_reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    if out.len() > MAX_OUTPUT_BYTES {
        return Err(format!(
            "{name} printed more than {MAX_OUTPUT_BYTES} bytes of output"
        ));
    }
    if !status.success() {
        let locked = String::from_utf8_lossy(&err)
            .to_lowercase()
            .contains("lock");
        return Err(if locked {
            format!("{name} exited with {status}: vault is locked")
        } else {
            format!("{name} exited with {status}")
        });
    }
    let text =
        String::from_utf8(out).map_err(|_| format!("{name} printed bytes that are not UTF-8"))?;
    Ok(text.trim_end_matches(['\n', '\r']).to_owned())
}

/// The vaults of one run. Values are cached in memory only, so a key used by many labs is fetched
/// once, and [`Vaults::values`] lists what to scrub from output.
pub struct Vaults<'a> {
    vaults: &'a [Vault],
    base_dir: PathBuf,
    env: &'a dyn Fn(&str) -> Option<String>,
    command_env: Vec<(String, String)>,
    timeout: Duration,
    cache: RefCell<HashMap<(String, String), String>>,
    files: RefCell<HashMap<PathBuf, HashMap<String, String>>>,
    stores: RefCell<HashMap<PathBuf, h1_store::Store>>,
}

impl<'a> Vaults<'a> {
    /// `base_dir` is the directory of the `.bp` file; `env` reads the process environment.
    pub fn new(
        vaults: &'a [Vault],
        base_dir: PathBuf,
        env: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        Vaults {
            vaults,
            base_dir,
            env,
            command_env: Vec::new(),
            timeout: Duration::from_secs(30),
            cache: RefCell::new(HashMap::new()),
            files: RefCell::new(HashMap::new()),
            stores: RefCell::new(HashMap::new()),
        }
    }

    /// Extra environment for provider CLIs (for example `OP_SERVICE_ACCOUNT_TOKEN`).
    pub fn with_command_env(mut self, env: Vec<(String, String)>) -> Self {
        self.command_env = env;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Every value fetched so far, for [`scrub`].
    pub fn values(&self) -> Vec<String> {
        self.cache.borrow().values().cloned().collect()
    }

    /// The secret for `${vault.NAME.KEY}`. Errors name the vault, key and provider, never a value.
    pub fn get(&self, name: &str, key: &str) -> Result<String, String> {
        let cache_key = (name.to_owned(), key.to_owned());
        if let Some(v) = self.cache.borrow().get(&cache_key) {
            return Ok(v.clone());
        }
        let vault = self
            .vaults
            .iter()
            .find(|v| v.name == name)
            .ok_or_else(|| format!("vault {name:?} is not declared"))?;
        let reference = vault
            .secrets
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, r)| r.clone())
            .unwrap_or_else(|| key.to_owned());
        let value = self
            .fetch(vault, key, &reference)
            .map_err(|e| format!("vault {name:?} ({}): key {key:?}: {e}", vault.provider))?;
        if value.is_empty() {
            return Err(format!(
                "vault {name:?} ({}): key {key:?}: the value is empty",
                vault.provider
            ));
        }
        self.cache.borrow_mut().insert(cache_key, value.clone());
        Ok(value)
    }

    fn fetch(&self, vault: &Vault, key: &str, reference: &str) -> Result<String, String> {
        match vault.provider.as_str() {
            "dotenv" => self.fetch_dotenv(vault, reference),
            "env" => (self.env)(reference)
                .ok_or_else(|| format!("environment variable {reference} is not set")),
            "command" => {
                let argv: Vec<String> = vault
                    .command
                    .iter()
                    .map(|a| a.replace("{ref}", reference).replace("{key}", key))
                    .collect();
                let prog = argv
                    .first()
                    .map(|p| {
                        Path::new(p)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(p)
                            .to_owned()
                    })
                    .unwrap_or_default();
                self.run_provider(
                    &argv,
                    &format!("could not run {prog}: the vault's command program is not runnable"),
                )
            }
            "1password" => self.fetch_1password(vault, reference),
            "bitwarden" => self.fetch_bitwarden(vault, reference),
            "bitwarden-secrets" => self.fetch_bitwarden_secrets(vault, reference),
            "keychain" => self.fetch_keychain(vault, reference),
            "store" => self.fetch_store(vault, reference),
            "plugin" => self.fetch_plugin(vault, key, reference),
            other => Err(format!("provider {other:?} is not available in this build")),
        }
    }

    /// The program for a CLI provider: `command = ["<path>"]` in the vault block overrides the
    /// program name (tests point it at a fake CLI; users can pin an absolute path).
    fn provider_bin(&self, vault: &Vault, default: &str) -> String {
        vault
            .command
            .first()
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    }

    /// Run an external provider (a CLI provider, or the `command` arm's program) through the
    /// shared failure path in [`run_command`]: a non-zero exit NEVER quotes anything the
    /// program printed — only the program name and exit status survive, plus the synthesized
    /// `vault is locked` marker, so the `bw` unlock translation still fires. A program that
    /// cannot be started at all becomes the one-line install hint. Remaining failures
    /// (timeout, oversized or non-UTF-8 output) carry no provider text by construction and
    /// are scrubbed against already-fetched values as defence in depth.
    fn run_provider(&self, argv: &[String], install_hint: &str) -> Result<String, String> {
        self.run_provider_env(argv, &[], install_hint)
    }

    fn run_provider_env(
        &self,
        argv: &[String],
        extra_env: &[(String, String)],
        install_hint: &str,
    ) -> Result<String, String> {
        let mut env = self.command_env.clone();
        env.extend(extra_env.iter().cloned());
        run_command(argv, &env, self.timeout).map_err(|e| {
            if e.starts_with("could not run ") {
                install_hint.to_owned()
            } else {
                scrub(&e, &self.values())
            }
        })
    }

    /// The `plugin` provider: `h1-vault-<plugin> <ref> <key>`. Settings travel in the environment
    /// (`H1_VAULT_OPT_<KEY>`, `H1_VAULT_ACCOUNT`), never in argv; the helper's stdout is the value,
    /// through the same failure contract as every other external provider.
    fn fetch_plugin(&self, vault: &Vault, key: &str, reference: &str) -> Result<String, String> {
        let plugin = vault
            .plugin
            .as_deref()
            .filter(|p| valid_plugin_name(p))
            .ok_or_else(|| "the vault has no valid \"plugin\" name".to_owned())?;
        let program = plugin_program(plugin);
        let argv = vec![
            self.provider_bin(vault, &program),
            reference.to_owned(),
            key.to_owned(),
        ];
        let mut env = vec![("H1_VAULT_PROTOCOL".to_owned(), "1".to_owned())];
        if let Some(account) = &vault.account {
            env.push(("H1_VAULT_ACCOUNT".to_owned(), account.clone()));
        }
        for (k, v) in &vault.options {
            let name: String = k
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            env.push((format!("H1_VAULT_OPT_{name}"), v.clone()));
        }
        self.run_provider_env(
            &argv,
            &env,
            &format!(
                "{program} is not installed: put the plugin helper on PATH (see the plugin's docs)"
            ),
        )
    }

    fn fetch_1password(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let mut argv = vec![
            self.provider_bin(vault, "op"),
            "read".to_owned(),
            reference.to_owned(),
        ];
        if let Some(account) = &vault.account {
            argv.push("--account".to_owned());
            argv.push(account.clone());
        }
        self.run_provider(&argv, "op is not installed: install the 1Password CLI (https://developer.1password.com/docs/cli/get-started) and run `op signin`")
    }

    fn fetch_bitwarden(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let bin = self.provider_bin(vault, "bw");
        if let Some((item, field)) = reference.split_once('#') {
            let argv = vec![
                bin,
                "get".to_owned(),
                "item".to_owned(),
                item.to_owned(),
                "--nointeraction".to_owned(),
                "--raw".to_owned(),
            ];
            let out = self.run_bitwarden(&argv)?;
            let json: serde_json::Value = serde_json::from_str(&out)
                .map_err(|_| "bw returned invalid JSON for the item".to_owned())?;
            let fields = json
                .get("fields")
                .and_then(|f| f.as_array())
                .ok_or_else(|| format!("item {item:?} has no custom fields"))?;
            return fields
                .iter()
                .find(|f| f.get("name").and_then(|n| n.as_str()) == Some(field))
                .and_then(|f| f.get("value"))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .ok_or_else(|| format!("item {item:?} has no custom field {field:?}"));
        }
        let (kind, item) = match reference.rsplit_once('/') {
            Some((item, kind @ ("username" | "password" | "notes" | "uri" | "totp"))) => {
                (kind, item)
            }
            _ => ("password", reference),
        };
        let argv = vec![
            bin,
            "get".to_owned(),
            kind.to_owned(),
            item.to_owned(),
            "--nointeraction".to_owned(),
            "--raw".to_owned(),
        ];
        self.run_bitwarden(&argv)
    }

    /// `bw` with the locked-vault translation: its error must tell the user to unlock.
    fn run_bitwarden(&self, argv: &[String]) -> Result<String, String> {
        self.run_provider(argv, "bw is not installed: install the Bitwarden CLI (https://bitwarden.com/help/cli) and run `bw unlock`").map_err(|e| {
            if e.to_lowercase().contains("lock") && !e.contains("bw unlock") { format!("Bitwarden vault is locked: run: bw unlock ({e})") } else { e }
        })
    }

    fn fetch_bitwarden_secrets(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let argv = vec![
            self.provider_bin(vault, "bws"),
            "secret".to_owned(),
            "get".to_owned(),
            reference.to_owned(),
            "--output".to_owned(),
            "json".to_owned(),
        ];
        let out = self.run_provider(&argv, "bws is not installed: install the Bitwarden Secrets Manager CLI (https://bitwarden.com/help/secrets-manager-cli)")?;
        let json: serde_json::Value = serde_json::from_str(&out)
            .map_err(|_| "bws returned invalid JSON for the secret".to_owned())?;
        json.get("value")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| "bws response has no string field \"value\"".to_owned())
    }

    fn fetch_keychain(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let mut argv = vec![
            self.provider_bin(vault, "security"),
            "find-generic-password".to_owned(),
            "-s".to_owned(),
            reference.to_owned(),
        ];
        if let Some(account) = &vault.account {
            argv.push("-a".to_owned());
            argv.push(account.clone());
        }
        argv.push("-w".to_owned());
        self.run_provider(
            &argv,
            "security is not available: the macOS keychain CLI ships with macOS",
        )
    }

    /// A vault `path` setting, see [`resolve_vault_path`].
    fn resolve_path(&self, raw: &str) -> Result<PathBuf, String> {
        resolve_vault_path(raw, &self.base_dir, self.env)
    }

    /// `store` provider: a value from h1's own encrypted store. The reference is
    /// `NAMESPACE.KEY`. The passphrase is read from `H1_STORE_PASSPHRASE` and never printed; the
    /// store is opened once per path and kept in memory for the run.
    fn fetch_store(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let (namespace, key) = reference
            .split_once('.')
            .filter(|(n, k)| !n.is_empty() && !k.is_empty())
            .ok_or_else(|| format!("store reference {reference:?} must look like NAMESPACE.KEY"))?;
        let path = store_file(vault.path.as_deref(), &self.base_dir, self.env)?;
        if !self.stores.borrow().contains_key(&path) {
            let passphrase = (self.env)("H1_STORE_PASSPHRASE").ok_or_else(|| {
                "H1_STORE_PASSPHRASE is not set: it unlocks the store (`h1 secret init` creates one)"
                    .to_owned()
            })?;
            let store = h1_store::Store::open(&path, &passphrase).map_err(|e| e.to_string())?;
            self.stores.borrow_mut().insert(path.clone(), store);
        }
        let stores = self.stores.borrow();
        stores[&path]
            .get(namespace, key)
            .map(str::to_owned)
            .ok_or_else(|| format!("{reference} is not in the store at {}", path.display()))
    }

    fn fetch_dotenv(&self, vault: &Vault, reference: &str) -> Result<String, String> {
        let raw = vault.path.as_deref().unwrap_or(".env");
        let path = self.resolve_path(raw)?;
        if !self.files.borrow().contains_key(&path) {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            self.files
                .borrow_mut()
                .insert(path.clone(), parse_dotenv(&text));
        }
        let files = self.files.borrow();
        let map = &files[&path];
        match map.get(reference) {
            Some(v) => Ok(v.clone()),
            None => {
                let hint = suggest(reference, map.keys().map(String::as_str))
                    .map(|s| format!(" Did you mean {s:?}?"))
                    .unwrap_or_default();
                Err(format!(
                    "{reference} is not set in {}.{hint}",
                    path.display()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(provider: &str) -> Vault {
        Vault {
            name: "v".into(),
            provider: provider.into(),
            path: None,
            account: None,
            command: Vec::new(),
            plugin: None,
            options: Vec::new(),
            secrets: Vec::new(),
            line: 1,
        }
    }

    #[test]
    fn dotenv_parsing_handles_quotes_comments_and_export() {
        // was: dotenv_parsing_handles_quotes_comments_and_export
        {
            let m = parse_dotenv(
                "# c\nA=1\nexport B = two words # note\nC=\"x\\ny\\\"z\"\nD='raw $HOME #not'\nbad line\n=nokey\nE=\n",
            );
            assert_eq!(m["A"], "1");
            assert_eq!(m["B"], "two words");
            assert_eq!(m["C"], "x\ny\"z");
            assert_eq!(m["D"], "raw $HOME #not");
            assert_eq!(m["E"], "");
            assert!(!m.contains_key("bad line"));
        }
    }

    #[test]
    fn scrub_replaces_longest_first_and_ignores_tiny_values() {
        let secrets = vec!["abc".to_owned(), "abcdef".to_owned(), "x".to_owned()];
        assert_eq!(
            scrub("key=abcdef and abc and x", &secrets),
            "key=*** and *** and x"
        );
    }

    #[test]
    fn dotenv_and_env_vault_reads() {
        // was: dotenv_vault_reads_relative_to_the_battleplan_directory
        {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("fleet.env"), "TOKEN=s3cret-token\n").unwrap();
            let mut v = vault("dotenv");
            v.path = Some("fleet.env".into());
            let vs = [v];
            let env = |_: &str| None;
            let vaults = Vaults::new(&vs, dir.path().to_path_buf(), &env);
            assert_eq!(vaults.get("v", "TOKEN").unwrap(), "s3cret-token");
            assert_eq!(vaults.values(), vec!["s3cret-token".to_owned()]);
        }
        // was: env_vault_reads_the_environment_and_secrets_map_renames_keys
        {
            let mut v = vault("env");
            v.secrets = vec![("API".into(), "REAL_NAME".into())];
            let vs = [v];
            let env = |n: &str| (n == "REAL_NAME").then(|| "from-env".to_owned());
            let vaults = Vaults::new(&vs, PathBuf::from("."), &env);
            assert_eq!(vaults.get("v", "API").unwrap(), "from-env");
            assert!(
                vaults
                    .get("v", "OTHER")
                    .unwrap_err()
                    .contains("OTHER is not set")
            );
        }
    }

    #[test]
    fn command_vault_substitution_and_timeout() {
        // was: command_vault_substitutes_ref_and_key_and_trims_the_newline
        {
            let mut v = vault("command");
            v.command = vec![
                "sh".into(),
                "-c".into(),
                "printf '%s:%s\\n' \"$0\" \"$1\"".into(),
                "{ref}".into(),
                "{key}".into(),
            ];
            v.secrets = vec![("K".into(), "the-ref".into())];
            let vs = [v];
            let env = |_: &str| None;
            let vaults = Vaults::new(&vs, PathBuf::from("."), &env);
            assert_eq!(vaults.get("v", "K").unwrap(), "the-ref:K");
        }
        // was: command_vault_times_out
        {
            let mut v = vault("command");
            v.command = vec!["sleep".into(), "5".into()];
            let vs = [v];
            let env = |_: &str| None;
            let err = Vaults::new(&vs, PathBuf::from("."), &env)
                .with_timeout(Duration::from_millis(200))
                .get("v", "K")
                .unwrap_err();
            assert!(err.contains("did not finish"), "{err}");
        }
    }

    #[test]
    fn empty_value_is_an_error_and_unknown_vault_is_reported() {
        let mut v = vault("env");
        v.secrets = vec![];
        let vs = [v];
        let env = |n: &str| (n == "EMPTY").then(String::new);
        let vaults = Vaults::new(&vs, PathBuf::from("."), &env);
        assert!(vaults.get("v", "EMPTY").unwrap_err().contains("empty"));
        assert!(
            vaults
                .get("nope", "K")
                .unwrap_err()
                .contains("not declared")
        );
    }

    #[test]
    fn values_are_cached_so_a_second_get_does_not_rerun_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("count");
        let mut v = vault("command");
        v.command = vec![
            "sh".into(),
            "-c".into(),
            // Forward slashes and quotes: sh reads a Windows backslash path as escapes.
            format!(
                "echo run >> '{}'; echo value",
                counter.display().to_string().replace('\\', "/")
            ),
        ];
        let vs = [v];
        let env = |_: &str| None;
        let vaults = Vaults::new(&vs, dir.path().to_path_buf(), &env);
        vaults.get("v", "K").unwrap();
        vaults.get("v", "K").unwrap();
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );
    }

    #[test]
    fn store_file_is_decided_in_one_place() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let base = Path::new("/plans");
        // (configured path, environment, expected file name or error)
        type Row = (
            Option<&'static str>,
            &'static [(&'static str, &'static str)],
            Result<&'static str, &'static str>,
        );
        let rows: [Row; 5] = [
            (Some("s.age"), &[], Ok("/plans/s.age")),
            (
                Some("/abs/s.age"),
                &[("H1_STORE", "/ignored")],
                Ok("/abs/s.age"),
            ),
            (Some("~/s.age"), &[("HOME", "/home/u")], Ok("/home/u/s.age")),
            (Some("~/s.age"), &[], Err("HOME is not set")),
            (None, &[("H1_STORE", "/env/s.age")], Ok("/env/s.age")),
        ];
        for (configured, vars, want) in rows {
            let got = store_file(configured, base, &env(vars));
            assert_eq!(
                got,
                want.map(PathBuf::from).map_err(str::to_owned),
                "{configured:?} {vars:?}"
            );
        }
        // an empty H1_STORE is unset, never the empty path.
        let got = default_store_path(&env(&[("H1_STORE", "")]));
        assert!(
            got.as_ref().map_or(true, |p| p.ends_with("store.age")),
            "{got:?}"
        );
    }
}
