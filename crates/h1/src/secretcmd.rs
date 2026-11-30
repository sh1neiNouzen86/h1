//! `h1 secret`: h1's own encrypted credential store (one age passphrase file).
//!
//! Secrets are addressed as `NAMESPACE.KEY`, for example `anthropic.api_key`. A `vault` block with
//! `provider = "store"` hands them to a program through its environment when `h1 up` opens it.
//!
//! Safety choices: there is no `--value` flag (a secret on the command line lands in shell history
//! and in every user's process list), `get` only says whether a key exists unless `--reveal` is
//! given, and `H1_STORE_PASSPHRASE` is removed from the environment of every hosted program.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use h1_store::Store;

#[derive(Debug, Args)]
pub struct SecretArgs {
    /// The store file. Default: $H1_STORE, else `store.age` in the h1 config directory.
    #[arg(long, global = true, value_name = "FILE")]
    store: Option<PathBuf>,
    #[command(subcommand)]
    command: SecretCommand,
}

#[derive(Debug, Subcommand)]
enum SecretCommand {
    /// Create an empty store, asking for a new passphrase twice.
    Init,
    /// Set NAMESPACE.KEY. The value is read from stdin when piped, else asked for without echo.
    Set(RefArg),
    /// Say whether NAMESPACE.KEY exists; --reveal prints its value.
    Get(GetArgs),
    /// List NAMESPACE.KEY names. Never prints values.
    List,
    /// Remove NAMESPACE.KEY.
    Rm(RefArg),
}

#[derive(Debug, Args)]
struct RefArg {
    /// The secret, as NAMESPACE.KEY.
    #[arg(value_name = "NAMESPACE.KEY")]
    reference: String,
}

#[derive(Debug, Args)]
struct GetArgs {
    /// The secret, as NAMESPACE.KEY.
    #[arg(value_name = "NAMESPACE.KEY")]
    reference: String,
    /// Print the value. Without it the command only reports whether the key exists.
    #[arg(long)]
    reveal: bool,
}

pub fn run(args: SecretArgs) -> Result<i32> {
    let path = store_path(args.store)?;
    match args.command {
        SecretCommand::Init => init(path),
        SecretCommand::Set(arg) => set(path, &arg.reference),
        SecretCommand::Get(arg) => get(path, &arg.reference, arg.reveal),
        SecretCommand::List => list(path),
        SecretCommand::Rm(arg) => rm(path, &arg.reference),
    }
}

fn store_path(flag: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = flag {
        return Ok(path);
    }
    if let Some(path) = std::env::var_os("H1_STORE") {
        return Ok(PathBuf::from(path));
    }
    crate::battleplan::pick::config_dir()
        .map(|dir| dir.join("store.age"))
        .context("no h1 config directory: set H1_CONFIG_DIR, HOME or --store")
}

/// `NAMESPACE.KEY` into its two non-empty halves.
fn split_reference(reference: &str) -> Result<(&str, &str)> {
    match reference.split_once('.') {
        Some((namespace, key)) if !namespace.is_empty() && !key.is_empty() => Ok((namespace, key)),
        _ => bail!("{reference:?} must look like NAMESPACE.KEY, for example anthropic.api_key"),
    }
}

/// The passphrase: `H1_STORE_PASSPHRASE` when set (scripts), else asked for without echo.
fn passphrase(prompt: &str) -> Result<String> {
    if let Ok(value) = std::env::var("H1_STORE_PASSPHRASE")
        && !value.is_empty()
    {
        return Ok(value);
    }
    if !std::io::stdin().is_terminal() {
        bail!("no terminal to ask for the passphrase: set H1_STORE_PASSPHRASE");
    }
    rpassword::prompt_password(prompt).context("could not read the passphrase")
}

fn open(path: &PathBuf) -> Result<Store> {
    let passphrase = passphrase("Store passphrase: ")?;
    Store::open(path, &passphrase).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

fn init(path: PathBuf) -> Result<i32> {
    let passphrase = if std::env::var("H1_STORE_PASSPHRASE").is_ok_and(|v| !v.is_empty()) {
        passphrase("")?
    } else {
        let first = passphrase("New store passphrase: ")?;
        if first.is_empty() {
            bail!("the passphrase must not be empty");
        }
        let again = rpassword::prompt_password("Repeat passphrase: ")
            .context("could not read the passphrase")?;
        if first != again {
            bail!("the two passphrases differ; nothing was created");
        }
        first
    };
    Store::create(&path, &passphrase).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    println!("created {}", path.display());
    Ok(0)
}

fn set(path: PathBuf, reference: &str) -> Result<i32> {
    let (namespace, key) = split_reference(reference)?;
    let value = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(format!("Value for {reference}: "))
            .context("could not read the value")?
    } else {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("could not read the value from stdin")?;
        text.trim_end_matches(['\n', '\r']).to_owned()
    };
    if value.is_empty() {
        bail!("the value is empty; nothing was stored");
    }
    let mut store = open(&path)?;
    store.set(namespace, key, &value);
    store.save().map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    println!("set {reference}");
    Ok(0)
}

fn get(path: PathBuf, reference: &str, reveal: bool) -> Result<i32> {
    let (namespace, key) = split_reference(reference)?;
    let store = open(&path)?;
    match store.get(namespace, key) {
        Some(value) if reveal => {
            println!("{value}");
            Ok(0)
        }
        Some(_) => {
            println!("{reference} is set (use --reveal to print it)");
            Ok(0)
        }
        None => {
            eprintln!("{reference} is not in the store");
            Ok(1)
        }
    }
}

fn list(path: PathBuf) -> Result<i32> {
    let store = open(&path)?;
    let items = store.list();
    if items.is_empty() {
        println!("the store is empty");
    }
    for (namespace, key) in items {
        println!("{namespace}.{key}");
    }
    Ok(0)
}

fn rm(path: PathBuf, reference: &str) -> Result<i32> {
    let (namespace, key) = split_reference(reference)?;
    let mut store = open(&path)?;
    if !store.remove(namespace, key) {
        eprintln!("{reference} is not in the store");
        return Ok(1);
    }
    store.save().map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    println!("removed {reference}");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::split_reference;

    #[test]
    fn reference_needs_both_halves() {
        assert_eq!(
            split_reference("anthropic.api_key").unwrap(),
            ("anthropic", "api_key")
        );
        // Only the first dot splits, so keys may contain dots.
        assert_eq!(split_reference("a.b.c").unwrap(), ("a", "b.c"));
        for bad in ["", "nodot", ".key", "ns.", "."] {
            assert!(split_reference(bad).is_err(), "{bad:?} should be rejected");
        }
    }
}
