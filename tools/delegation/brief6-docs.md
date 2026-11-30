You are a careful technical writer who verifies every claim by running it. Workspace: /home/shin/Projects/h1.

YOU MAY EDIT ONLY: /home/shin/Projects/h1/crates/h1/README.md, /home/shin/Projects/h1/README.md (root), /home/shin/Projects/h1/crates/h1/tests/readme_examples.rs (only its SKIPPED list, see rule 5). Nothing else: no crates/*/src, no Cargo.toml, no git. Other helpers edit other files at the same time. If a build fails in a file you do not own, wait 30 seconds and retry; never fix it.

TASK: write two missing sections in crates/h1/README.md and add three crate lines to the root README.md.

1. crates/h1/README.md: insert, directly BEFORE the heading `## Lifecycle: reap and guard`, two new `##` sections in this order, "## Credential store" then "## Ports". Do not touch the Lifecycle section or any other existing text (someone else edits it later).
2. "## Credential store" must say, each as short prose or a bullet, and ONLY what you verified:
   - what it is: h1's own encrypted file of NAMESPACE.KEY secrets (age passphrase encryption, file mode 0600), default `store.age` in the h1 config dir, `--store FILE` or `$H1_STORE` overrides;
   - the passphrase comes from `H1_STORE_PASSPHRASE` or is asked for; h1 removes `H1_STORE_PASSPHRASE` from every program it hosts;
   - the commands `h1 secret init|set|get|list|rm` with one fenced example block (set reads the value from stdin when piped; `get` says only whether it exists unless `--reveal`; `list` never prints values);
   - how a battleplan uses it: a `vault "NAME" { provider = "store"  secrets = { ENV_NAME = "namespace.key" } }` block and `env = { ENV_NAME = "${vault.NAME.ENV_NAME}" }` in a harness `open` block (read crates/h1/docs/battleplan.md and crates/battleplan/src/vault.rs for the exact syntax);
   - limits, stated plainly: the key comes from a passphrase only (a system-keyring key source is planned, not built); decrypted values live in memory as ordinary strings (no zeroizing); nothing else is cached on disk.
3. "## Ports" must say: what `h1 ports` (list), `h1 ports alloc --run RUN [--range LOW-HIGH]` and `h1 ports check PORT` do, the exit codes, that claims live in the registry (`h1 resources`, freed by `h1 release --run RUN` or `h1 stop`), that `h1 ports alloc` is the collision-safe way to take a port, and that `h1 alloc port N` only RECORDS a claim without checking other runs (so two runs can still claim the same port). One fenced example block.
4. Root README.md: in the first ```text block (the crate list) add three lines in the same column alignment, between `crates/battleplan` and `skills/h1-orchestrator`:
   crates/h1-ports      listening-port discovery and per-run port claims
   crates/h1-store      the passphrase-encrypted credential file
   crates/h1-reap       session lifecycle verdicts, retry backoff and run budgets (used by h1 reap/guard once wired)
   (re-align the left column so all lines match). Change nothing else in the root README.
5. crates/h1/tests/readme_examples.rs classifies EVERY `h1 ...` line in a fenced block of the h1 README: it must be in RUN_VERBATIM or SKIPPED. Put each new `h1 ...` example line into SKIPPED with a one-line reason ("needs a store passphrase", "binds a real port"), copying the style of the entries already there. Do not add to RUN_VERBATIM.

VERIFY EVERY CLAIM by running it in isolation: `export H1_DIR=$(mktemp -d) H1_CONFIG_DIR=$(mktemp -d) H1_STORE_PASSPHRASE=test-pass` and use /home/shin/Projects/h1/target/debug/h1 (run `cargo build -p h1` first). Never touch the real ~/.config or real h1 state. Read crates/h1/src/secretcmd.rs, crates/h1/src/portcmd.rs, crates/h1-store/src/lib.rs and crates/h1-ports/src/lib.rs first. If the code and this brief disagree, the code wins: write what it does and tell me in the report.

STYLE: match the README (plain sentences, no marketing, no emoji, no em-dash overuse, 4-space or fenced blocks like the neighbours). Each section 12 to 30 lines.

DONE WHEN, from /home/shin/Projects/h1: `cargo test -p h1 --test readme_examples --test docs_check` passes, and `git diff --stat` shows only the three files above (`git status` may show other helpers' new test files, which are not yours).

FINAL REPORT: the commands you ran to verify, any place the code differed from this brief, and what temp dirs you removed.
