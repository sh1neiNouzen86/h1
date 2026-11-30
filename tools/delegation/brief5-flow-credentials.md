You are a careful Rust test engineer. Workspace: /home/shin/Projects/h1. ONE new file, ONE test.

YOU MAY CREATE ONLY: /home/shin/Projects/h1/crates/h1/tests/flow_credentials.rs . Edit nothing else (not crates/*/src, not Cargo.toml, no git). Other helpers work in other files at the same time.

ISOLATION IS MANDATORY: every child process runs with fresh temp dirs for H1_DIR and H1_CONFIG_DIR, H1_STORE_PASSPHRASE=test-pass, and env_remove for H1_STORE, H1_SOCKET, H1_NAME. Never touch the real ~/.config, ~/.pi or real h1 state. Use `tempfile` (already a dev-dependency). The test MUST clean up even when an assertion fails (a Drop guard that runs `h1 down FILE` and `h1 gc` and kills leftovers whose command line contains the temp dir path).

WHAT THIS TEST IS: a REAL first-time setup, run with the real binary env!("CARGO_BIN_EXE_h1"), step by step. A human did exactly this by hand just now and it worked; your job is to freeze it as a test. Hand-run result: the hosted program saw `API_KEY=s3cret-value-1` and `H1_STORE_PASSPHRASE` UNSET; no file under the temp dirs contained the secret or the passphrase; `h1 down` left no session, no resource, no process.

IMPORTANT FACTS (verified)
- `h1 up` starts `h1` BY NAME, so the child's PATH must start with the directory of CARGO_BIN_EXE_h1.
- A harness with `open { detached = true }` runs without opening a window. USE IT.
- In a .bp file `${...}` is interpolation: never put shell `${VAR}` in a .bp string. Put the shell logic in a script file and call `["sh", "<path>/probe.sh"]`.
- `h1 secret init` and `h1 secret set NAMESPACE.KEY` read the passphrase from H1_STORE_PASSPHRASE; `set` reads the value from stdin when piped. `h1 secret get KEY` without --reveal only says it is set.
- Known bug being fixed by another helper right now: `h1 vault status FILE` reports a `store` vault as "not ready: no command configured". DO NOT assert anything about `vault status`.

THE TEST, name `fresh_setup_to_running_lab_and_back_to_clean`. Steps (assert after each, message names the step):
 1. `h1 secret init` -> exit 0, file $H1_CONFIG_DIR/store.age exists, mode 0600 (unix).
 2. `h1 secret set anthropic.api_key` with stdin "s3cret-value-1" -> exit 0. `h1 secret list` prints `anthropic.api_key` and neither stdout nor stderr contain "s3cret-value-1". `h1 secret get anthropic.api_key` (no --reveal) does not print the value; with --reveal it prints exactly the value.
 3. Write into the work dir (a) probe.sh:
      #!/bin/sh
      printf '%s|%s' "$API_KEY" "${H1_STORE_PASSPHRASE-unset}" > <WORK>/seen.txt
      sleep 25
    (chmod 0755; in Rust build the text with format! and replace <WORK>; mind the escaping of `{}` in format! or use string replace) and (b) team.bp, using this template (replace <WORK>):
      battleplan 1
      defaults {
        model_policy = "system-one"
        sandbox = "local"
      }
      provider "anthropic" { type = "anthropic" }
      model "haiku" {
        provider = "anthropic"
        id = "claude-haiku-5-5"
        capabilities = ["chat"]
      }
      system_one { fallback = "haiku" }
      vault "main" {
        provider = "store"
        secrets  = { API_KEY = "anthropic.api_key" }
      }
      harness "worker" {
        kind  = "h1"
        role  = "worker"
        model = "system-one"
        open {
          command  = ["sh", "<WORK>/probe.sh"]
          detached = true
          env      = { API_KEY = "${vault.main.API_KEY}" }
        }
      }
      team "default" {
        root = "worker"
        members = []
        graph = true
      }
 4. `h1 check team.bp` exit 0. `h1 plan team.bp` and `h1 preview team.bp` exit 0 and their stdout+stderr do NOT contain "s3cret-value-1".
 5. `h1 up team.bp` exit 0. Poll (loop with 100 ms sleeps, 15 s timeout, never one fixed sleep) until <WORK>/seen.txt exists and is non-empty. Assert its content is exactly `s3cret-value-1|unset` (the secret reached the program's environment, the passphrase did not).
 6. Walk every file under H1_DIR, H1_CONFIG_DIR (EXCEPT store.age itself, which is binary and must not contain the plain value either: assert that too with a bytes search) and WORK (except seen.txt): none contains "s3cret-value-1" or "test-pass" as plain text/bytes. The stdout+stderr of `h1 up` and of `h1 runs` contain neither.
 7. `h1 runs` lists one run and `h1 list` shows the session named `worker`.
 8. `h1 down team.bp` exit 0; then `h1 list` shows no sessions, `h1 resources` shows no resources, and no process whose command line contains the temp dir path is still alive (check with `pgrep -f <path>` via std::process::Command; exit status 1 means none).

HELPERS TO WRITE (small): a struct Sandbox { h1_dir, cfg, work: TempDir } ; fn h1(&Sandbox, args: &[&str], stdin: Option<&str>) -> (bool /*success*/, String /*stdout*/, String /*stderr*/); fn wait_for_file(path, Duration) -> Option<String>; struct Cleanup guard with Drop. Look at crates/h1/tests/resources_registry.rs for the existing style (it also uses env!("CARGO_BIN_EXE_h1") and H1_DIR). #![cfg(unix)] at the top.

VERIFY from /home/shin/Projects/h1: `cargo test -p h1 --test flow_credentials` passes, 3 runs in a row (the default scrypt work factor makes init/set/up take a few seconds each; that is expected). `cargo clippy -p h1 --test flow_credentials -- -D warnings` clean (skip if clippy is missing). If a step fails because of a real tool bug, do NOT weaken the assertion and do NOT touch production code: keep the failing assertion, mark the test `#[ignore = "bug: <one line>"]` only if you are sure it is the tool's fault, and report command, input, expected, actual.

FINAL REPORT: the three run results, the elapsed time of one run, whether any step needed a change from this brief, and what you cleaned up.
