# h1

h1 hosts interactive agent CLIs (Pi, Claude Code, Codex) in PTYs and orchestrates teams of them.
**battleplan** (`bp`) is its team description language: a `.bp` file declares the commander, the
roles, the models and the vault, and `h1` (or `bp`) checks, plans and launches it.
On the battlefield map, `pool` blocks are productions, agent sessions are units, and
`upgrade` blocks are upgrades (long-running local processes that buff productions).

```text
crates/h1                the PTY harness and orchestration runtime (binary: h1)
crates/battleplan        the .bp parser, vault and launcher plan (binaries: battleplan, bp)
crates/h1-ports          listening-port discovery and per-run port claims
crates/h1-store          the passphrase-encrypted credential file
crates/h1-reap           session verdicts, retry backoff, attempt caps and session budgets (h1 reap, h1 guard)
crates/h1-tokens         token usage read from harness transcripts (h1 tokens, h1 guard --max-tokens)
skills/h1-orchestrator   optional agent skill that teaches the judgment around h1
```

    cargo build --workspace
    cargo test  --workspace --locked

    cargo install --locked --path crates/h1          # h1
    cargo install --locked --path crates/battleplan  # battleplan and bp
    skills/h1-orchestrator/install.sh                # h1 + link the skill for Claude Code, Codex, Pi

    bp check crates/battleplan/examples/team.bp
    bp plan  crates/battleplan/examples/team.bp
    h1 ports
    h1 secret init

Start with [`crates/h1/README.md`](crates/h1/README.md) and the format reference in
[`crates/h1/docs/battleplan.md`](crates/h1/docs/battleplan.md). For how that format maps to
code — lexer, parser, scope, resolve, schema, pick, plan — see
[`crates/h1/docs/architecture.md`](crates/h1/docs/architecture.md). For the battlefield itself —
`h1 map` in the terminal and the canvas page the daemon serves — see
[`crates/h1/README.md#battlefield-map`](crates/h1/README.md#battlefield-map).

## Renamed from yah

battleplan was `yah`. Existing files need three changes:

| Was | Now |
|---|---|
| `team.yah` | `team.bp` |
| first line `yah 1` | first line `battleplan 1` |
| `YAH_EXTRA_DIR` (extra test corpus) | `BATTLEPLAN_EXTRA_DIR` |

The `yah` crate and binary are now `battleplan` and `bp`. Migrate a file with
`perl -0pi -e 's/^yah /battleplan /m' f.yah && mv f.yah f.bp`.

## Not included

This project was extracted from [agent-toolkit](https://github.com/TuanKietTran/agent-toolkit).
`system-one` (model picks) and `lab-gui` (browser view) stayed there. Without system-one, `model = "system-one"`
falls back to the configured fallback model; point h1 at a checkout with `H1_SYSTEM_ONE_DIR` or
`h1 doctor --set-system-one <dir>`.

MIT-NC, see [LICENSE](LICENSE).
