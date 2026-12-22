# h1

A small Rust CLI for agents and humans to run another command inside a pseudo-terminal (PTY), interact with it, and optionally save a machine-readable session transcript.

## Direct interactive proxy

```sh
h1 run -- command --flag
h1 run --record session.jsonl -- command
printf 'answer\n' | h1 run -- command
```

## Headless agent control

Start the PTY host as a long-running process, then control it from separate calls:

```sh
h1 host -r pi.jsonl -- pi --no-session
h1 send -e 'Reply exactly: HELLO'
h1 screen
h1 attach
h1 send -e '/exit'
```

`ask [-i IDLE_MS] [-t TIMEOUT_S] 'text'` is send + Enter + wait until the screen stops changing + screen in one call (`h1 ask -s SOCK 'Reply: HELLO'`). `screen` renders the current ANSI TUI into plain text. `attach` requires terminal stdin, foregrounds the hosted PTY in the current terminal, and forwards keys until Ctrl-]. `foreground [-s SOCKET] [-- COMMAND...]` opens an attached terminal in a new window when called from a non-terminal context; with a command, it first starts a detached host for it (`h1 foreground -- pi`). Set `H1_TERMINAL` or pass `foreground --terminal NAME`; macOS defaults to Ghostty. `--enter`/`-e` sends carriage return, matching a real terminal Enter key.

## Named sessions and what they are doing

Several hosted programs at once, each in its own window, by name (spec 007):

```sh
h1 open -n ux --title "ux lab" --cwd D:\work -- pi --no-session   # a visible window, QuickEdit off, sized, titled
h1 list                                   # name, state, size, pid, program of every running session
h1 send -n ux --paced --file brief.txt -e # typed in chunks so a TUI does not read it as a paste
h1 key  -n ux Down*2 Enter                # named keys instead of escape sequences
h1 wait -n ux --asking                    # block until a dialog is showing (exit 124 on timeout)
h1 watch -n ux                            # one line each time it starts asking, stalls, or ends
h1 status -n ux --json                    # working | asking | stalled | gone, size, quiet time
h1 screen -n ux --tail 12 --compact       # only the last lines; --json [--spans] for cells and colours
h1 stop -n ux
```

`stalled` means no output for a while and no dialog: the program ended its turn and waits for you, even if it only asked a question in plain words. Every command also works against hosts started before these commands existed (it falls back to `send` and `screen`), and `-s PATH` still works wherever `-n NAME` does.

## Signals, events and relations

Sessions can message each other, watch each other's state, and declare how they are related (contract: `src/wire.rs`). All of it is in-memory state in each session's own host process, over the same per-session socket as the control commands above: there is no central daemon and nothing is written to disk. An edge is stored in both endpoint hosts. Streams print one JSON object per line (a `{"frame":"signal",...}` or `{"frame":"event",...}` object), ending with `{"frame":"end"}` when the host exits.

```sh
h1 relation add producer parent consumer --cascade   # producer is consumer's parent; ending producer stops consumer
h1 relation add consumer depends_on producer         # consumer needs producer; producer ending raises relation_ended on consumer
h1 signal emit -n producer --to consumer data.ready --text ready   # deliver a named signal to consumer's listeners
h1 signal listen -n consumer --signal data.ready --count 1           # print one matching signal and exit
h1 event subscribe -n consumer --kind exited,relation_ended --count 2   # consumer's state changes, one JSON event per line
h1 relation list -n consumer --json                  # every edge this host knows, both directions
h1 relation graph                                    # every edge across the running sessions
h1 relation remove consumer depends_on producer
```

- **Signals** are named, typed messages between sessions: `signal emit [-n FROM] (--to APP | --all) NAME [--type T] [--data JSON | --text TEXT]`, `signal listen -n APP [--signal N] [--type T] [--count N] [--timeout-ms MS]`. A name is `[A-Za-z0-9._-]{1,64}` (e.g. `data.ready`); `--type` is a payload label and defaults to `json`.
- **Events** are a host's own state changes: `started`, `asking`, `stalled`, `idle`, `exited` (detail carries `exit_code`), `closed` (the last event of a session) and `relation_ended`. `event subscribe (-n APP... | --all) [--kind K,K] [--count N] [--timeout-ms MS]` streams them; a new subscriber first gets the current state replayed as one event. A `relation_ended` event is delivered to the receiving session, with detail `{"ended": <name>, "relation": <kind>, "role": "from"|"to"}` (the role of the ended session in that edge).
- **Relations** are typed edges: `parent`, `supervises`, `depends_on`, `pairs_with` (symmetric). `relation add FROM KIND TO [--cascade]` is sent to `from` and mirrored to `to`. When a host ends it releases its edges to its peers: they drop the edge, raise `relation_ended`, and stop their children on `--cascade` parent edges (cascade is only meaningful for `parent`).

[`examples/signals-pair.bp`](examples/signals-pair.bp) brings the `producer`/`consumer` pair above up as one team.

## Session metadata

Session hierarchy metadata comes from `open --role ROLE --parent NAME [--model PROVIDER/ID]`. A session opened from inside another one is attached to it automatically (the hosted program gets `H1_SELF`). `open --brief FILE [--resume-log FILE] [--new-cmd TEXT] [--ready-regex RE]` also stores those renew settings in the registry — paths and settings only, never file contents or secret values — so the session can later be renewed with its context.

## All agents on this machine

```sh
h1 agents                       # every agent instance: labs, Claude Code sessions (including the one you are in), and every other detected agent CLI (see "What `agents` detects")
h1 agents --json                # {generatedAt, agents:[...]} for scripts
h1 agents --publish --watch 5   # also keep ~/.h1/agents.json fresh (atomic writes) for other readers
```

Discovery is read-only and does not need the labs to cooperate: the process table finds every agent program and every lab host (the host's command line carries the lab's name, role, parent and model, in the current and the older `host -s NAME` form); `~/.claude/sessions/<pid>.json` gives each Claude Code session's id, status and directory, which is how the session you are typing in is found and marked; a transcript tail supplies the model, the token count and a short, redacted last message; a lab's own screen supplies working/asking/stalled and Pi's context figure. Helper processes (a browser native host, `claude mcp`) are not agents. Nothing is sent to any agent.

### What `agents` detects

Detection is data-driven: a rule table maps each harness `kind` to executable basenames and, for programs launched through an interpreter (`node`, `bun`, `deno`, `python3`, `python`, `uv`), script-path keywords. Built-in kinds: `claude`, `pi`, `opencode`, `codex`, `gemini`, `aider`, `cursor-agent`, `goose`, `amp`, `crush`, `qwen`, `kimi`, `droid`, `copilot-cli`, `cline`, `continue`, `cody`. Short, ambiguous names (`goose`, `amp`, `crush`, `droid`, `cline`, `cody`, and `cn` for Continue) are weak: a bare basename only counts from a known install path or with a script-keyword hit.

One record per session: interpreter and wrapper chains and a harness's own child processes are folded into the session's record, and a record from a lab host or a Claude session file takes precedence over a bare process match (`source`: `lab`, `claude-session`, `process`). Never reported as agents: lab hosts and terminals, editor helpers (`extensionHost`, `Code Helper`), MCP servers and helpers (`claude mcp`, `mcp-server`, `claude --chrome-native-host`), `--version`/`--help` probes, and `h1 agents` itself.

`agents --kind KIND` accepts any string: a built-in kind, a custom kind defined in `~/.h1/harnesses.toml`, or an unknown name, which matches nothing (it is not an error).

Custom rules live in `~/.h1/harnesses.toml`, one `[[harness]]` table per rule:

```toml
[[harness]]
kind = "myagent"
exe_names = ["myagent"]
script_keywords = ["myagent/dist/cli.js"]
weak_exe = false
```

Keys: `kind`, `exe_names`, `script_keywords`, `argv_keywords`, `interpreters`, `env_keys`, `exclude_argv`, `weak_exe`. A user rule whose `kind` matches a built-in replaces that rule's non-empty fields; a new `kind` is appended. A missing or malformed file is ignored and never breaks scanning. `env_keys` only document the marker variables that relocate a harness's home directory; they are never a required signal, and their values never appear in output.

`--json` records carry `kind`, `name`, `role`, `parent`, `pid`, `hostPid`, `cwd`, `model`, `status`, `context`, `uptime`, `last`, `tty`, `sessionId`, `source`, `managed`, `thisSession`. Every field except `status` may be absent. `tty` (the controlling terminal, absent for daemons) is new: older consumers can ignore it, and older files without it still parse.

Scan platform support: live-verified on macOS. On Linux the same `ps` table is used, with working directories read from `/proc/<pid>/cwd` instead of `lsof`; that path is not yet live-verified. The scan relies on `ps`, so it is not supported on Windows (the rest of the CLI is, see below).

## Agents: start and adopt

The four agent CLIs that `agents` reports as startable have their own start commands. Each one starts the program in an h1 session, with the same hosting as `open`, attached in its own window unless `--detached` is given. The session is named after the kind unless `-n` says otherwise, and `--cwd DIR` sets where the program starts:

```sh
$ h1 claude                       # a session named claude, attached
$ h1 pi -n research               # a session named research
$ h1 opencode --cwd /work/repo    # started in /work/repo
$ h1 codex --detached             # hosted but not attached: for scripts and tests
```

Anything after `--` is passed through to the program untouched:

```sh
$ h1 claude -- --model opus       # runs claude --model opus
$ h1 pi -- --no-session           # runs pi --no-session
```

An agent that is already running outside h1 can be brought in with `h1 adopt <PID|NAME>`, where the target is a pid or the exact name `h1 agents` reports; `h1 attach --agent <PID|NAME>` is the same operation through `attach`. A foreign process has no h1 PTY, so adopt does not take the process over: it starts a new h1 session (named with `-n`, or `adopt-<kind>-<pid>`) in the agent's working directory, running that kind's resume command for the session the agent already has:

| Kind | With a recorded session id | Without one |
|---|---|---|
| `claude` | `claude --resume <id>` | cannot be adopted: no recorded session id |
| `pi` | `pi --session <id>` | `pi --continue` |
| `opencode` | `opencode --session <id>` | `opencode --continue` |
| `codex` | `codex resume <id>` | `codex resume --last` |

```sh
$ h1 adopt 12345                  # resume the agent with pid 12345 in a new session
$ h1 adopt research --detached    # by name, hosted but not attached
$ h1 attach --agent 12345         # the same, through attach
```

Only those four kinds can be adopted: adopting any other detected kind fails with `<kind> cannot be adopted: only claude, pi, opencode and codex support resume`. A target that matches nothing fails saying no running agent matches it, and a name that matches more than one agent fails listing the matching pids; use a pid instead. If the target is already an h1 lab, adopt prints that it is already hosted by h1 and attaches to it instead of resuming.

The original process keeps running: adopt never kills or signals it, and the new session resumes its conversation while the old one is still alive. For `claude`, exit the original process first, so the two do not both write to the same session.

## Recoverable sessions

A lab can remember how to pick its work back up after you start it over with `/new`, without you pasting the brief again. `open` (and `host`) store **paths and settings only**, never file contents and never secret values:

- `--brief FILE`: the brief to re-arm with (absolute path).
- `--resume-log FILE`: a status log; its last five lines go into the re-arm prompt.
- `--new-cmd TEXT`: the command that starts a fresh session in the hosted program (default `/new`).
- `--ready-regex RE`: what the screen must show before the re-arm is typed (default: the screen is quiet for two seconds).
- `--auto-rearm`: the host watches what is typed into the lab and re-arms by itself when a submitted line is exactly the new-session command. Off by default.

`h1 renew -n NAME` renews a live lab on demand: it sends the new-session command, waits for the ready screen, then types the re-arm prompt and presses Enter once. The prompt is **one line**: a short header, the last five resume-log lines and the brief, with line breaks collapsed to spaces. A brief longer than 2000 characters is not inlined; the prompt says `read <brief path> and continue` instead. If the screen does not change after the prompt, `renew` exits with status 1 and a one-line reason and does not press Enter again.

With `--auto-rearm`, you type `/new` and Enter in the lab yourself (attached, or with `h1 send`), and the re-arm follows once the screen is ready. Only a submitted line that equals the new-session command counts: text that merely contains it, such as `please do not run /new yet`, does nothing, and backspace and arrow keys are followed. `h1 renew` does not trigger a second re-arm.

```sh
h1 open -n worker --detached --auto-rearm --brief /abs/brief.md --resume-log /abs/status.log -- pi
```

### Recover

If the host itself dies — a crash, a kill, a reboot — the registry record remains, and `h1 recover -n NAME` reopens the lab from it: the recorded command, working directory, size, title, role, parent and model, plus the stored brief, resume log, new-session command and ready pattern. `h1 recover --all` recovers every record whose host is gone. The record stores the **names** of the `--env` variables the lab was opened with, never their values: each value is taken from the current environment, and if a recorded name is not set there, recovery fails listing the missing names only. After reopening, recover runs the same re-arm as `renew` when a brief or resume log is stored, and prints `recovered NAME`. `h1 list` hides a session whose host is gone but never delete its record (`h1 list --all` shows it); only `h1 stop` removes a record. Recover passes the recorded variable names with their current values to the reopened host as `--env NAME=value`, so those values are visible in that host's process arguments, exactly as with `h1 open --env`. A lab whose host still answers is refused and never touched. `h1 doctor` lists sessions that have a record but no host and says `h1 recover` would fix them.

## Credential store

h1 keeps its own secrets in one file of `NAMESPACE.KEY` entries, encrypted with a passphrase (age). The file is `store.age` in the h1 config directory (`$H1_CONFIG_DIR`, else `$XDG_CONFIG_HOME/h1`, else `~/.config/h1`) and is created with mode 0600. `--store FILE` or `$H1_STORE` point somewhere else.

The passphrase is asked for without echo. For scripts, `H1_STORE_PASSPHRASE` supplies it. h1 removes that variable from the environment of every program it hosts, so an agent never sees it.

```sh
$ h1 secret init
$ h1 secret set anthropic.api_key        # reads the value from stdin when piped, else asks without echo
$ h1 secret get anthropic.api_key        # says only whether it exists
$ h1 secret get anthropic.api_key --reveal
$ h1 secret list                         # names only, never values
$ h1 secret rm anthropic.api_key
```

A battleplan reads the store through a `store` vault and hands each value to the program's environment, never its command line:

```text
vault "main" {
  provider = "store"
  secrets  = { API_KEY = "anthropic.api_key" }
}
...
open { env = { API_KEY = "${vault.main.API_KEY}" } }
```

Limits, plainly: the key comes from a passphrase only (a system keyring key source is planned, not built), and decrypted values sit in h1's memory as ordinary strings for the length of a command (they are not zeroed). Secrets are scrubbed from errors and plans, and nothing decrypted is written to disk.

## Ports

`h1 ports` lists the listening TCP ports on the machine with the process that holds each and the run that claimed it, if any.

```sh
$ h1 ports alloc --run r1 --range 46000-46099   # claim the lowest free port in the range, print it
$ h1 ports check 46000                          # who holds it; exit 1 when it is not free
$ h1 resources --run r1                         # the claim is a registry record
$ h1 release --run r1                           # frees every resource recorded for the run
```

`ports alloc` picks a port that has no listener and that no run has claimed, and records the claim before it prints, so two runs allocating from the same range never get the same port. It prints only the port on stdout, and exits 1 with nothing on stdout when the range is full. The default range is 3000-3999.

`h1 alloc port N` records a claim on a port you chose. It refuses (exit 1) when a different run already claimed that port, and it does not look at listeners, so a run can record a port its own service already uses. Use `h1 ports alloc` to be given a free one.

## Ownership audit

Helpers that share one working tree sometimes edit files that were not theirs. A harness can declare what it may touch, and `h1 audit` compares that with what actually changed.

```text
harness "worker" {
  count     = 2
  owns      = ["crates/w${index}", "docs/w${index}.md"]   # globs from the repository root
  done_when = "cargo test -p w${index}"                      # exits 0 when the work is accepted
  ...
}
```

```sh
$ h1 audit --run ID                     # which harness owns each changed file
$ h1 audit --run ID --accept            # also run every done_when, one at a time
$ h1 audit --run ID --root ../other --accept --timeout 10m
```

`audit` reads `git status` in `--root` (default: the current directory) and prints one line per changed file: `owned` (one harness claims it), `SHARED` (several do, so the claims overlap), or `UNOWNED` (nobody does). It exits 1 when anything is shared or unowned. `--accept` runs each `done_when` in the root with a time limit (default 5m, then the command is killed) and prints `pass` or `FAIL` with the last line of its output.

What it cannot do: git shows that a file changed, not who changed it. With several helpers in one tree, an `owned` file is attributed to its owner and an `UNOWNED` file is a violation by somebody. To catch a helper writing into a file that another helper owns you need separate trees. A run whose harnesses declare no `owns` has nothing to compare, and `audit` says so.

## Lifecycle: reap and guard

Finished agents keep burning tokens when loops keep poking idle labs, and failed agents need a manual renew. `h1 reap` covers the finished case and `h1 guard` the failed case. Both need a scope, because they act on sessions: `--run ID` (the sessions of one run), `-n NAME` (repeatable) or `--all`. Both accept `--dry-run`, which prints what they would do and changes nothing.

A finished session is one whose log says DONE, LAB-DONE or `queue 0 open`, whose screen shows no open todo, and which has been idle for the ttl (default 10m), or whose program or host is already gone. The log is the session's `--resume-log`; a session without one is judged by the last lines of its screen. `reap` makes one pass and stops each finished session.

```sh
$ h1 reap --run ID --ttl 10s
$ h1 reap -n worker-1 -n worker-2 --dry-run
```

A failed session is one whose screen shows an `Error:` line that names the API or a proxy, whose program exited while its host still answers, whose host is gone but whose registry record remains, or which has open todos and no output for longer than `--stall-limit` (default 30m). With `--spin-limit TIME` (off by default) a session whose screen keeps changing while no file under its directory has been edited for that long also counts as failed. This catches a helper that loops in its todo tool with a busy screen and edits nothing. `guard` re-arms a failed session with `renew`, or with `recover` when its host is gone.

```sh
$ h1 guard --run ID --once
$ h1 guard --run ID --interval 60s --spin-limit 15m
```

`guard` is a single loop: look at every session in scope, decide, run what was decided, sleep. It never re-arms a finished session. Each session gets at most `--max-attempts` (default 5) renews or recovers, spaced by a doubling backoff from 5s up to 10 minutes; a session that stays healthy for 10 minutes gets its attempts back. A second cap, at most 6 actions per session in any 10 minutes, ends a renew loop that keeps resetting itself. At the cap `guard` gives up or suspends that session and says so, and the others carry on. Actions run one at a time. The loop ends when every session in scope is finished or given up on, when none is left, or after `--max-ticks` looks. `--once` and `--dry-run` make one look.

`reap` and `guard` print one line per action and append it to `reap.log` / `guard.log` in the session directory (`--log FILE` changes that). When the session belongs to a run, the action is also recorded as an event in `<run>.events.jsonl` next to the run manifest, which `h1 down` removes with the manifest. The attempt counters live in the `guard` process: restarting it starts them again.

## Tokens

h1 hosts a program in a PTY and never sees its API traffic, so it counts tokens from the transcript the program writes. Only Claude Code's is read so far (`$CLAUDE_CONFIG_DIR/projects/<directory>/*.jsonl`, default `~/.claude`). A session of any other program is listed as not counted, never as zero.

```sh
$ h1 tokens --run ID
$ h1 tokens -n worker-1 --json
```

Claude Code repeats a message's usage on every line that carries one of its content blocks, so h1 counts each message id once, keeping the larger value if a record grew while it streamed. A message replayed into a resumed session's new file is counted once across files. What counts as *spent* is input + output + cache writes. Cache reads are the same context read again every turn; they are shown and left out of the total, because counting them would use up a limit on idle history instead of new work.

Which transcript belongs to which session is a guess: the files in the session's directory that changed since it started. With `--run` the start is the run's creation time, so sessions that already stopped still count. Two Claude Code sessions in one directory look the same, and so would your own interactive session started there after the run began. The files that were counted are always printed, and a file claimed by several sessions is marked as one that cannot be split.

A run's limit is `defaults { max_tokens = N }` in the `.bp` file or `h1 up --max-tokens N`; `up` writes it into the run manifest. `h1 guard` stops re-arming once the sessions in scope have spent that much:

```sh
$ h1 guard --run ID --interval 60s
$ h1 guard -n worker-1 --max-tokens 2000000
```

`--max-tokens` on `guard` overrides the manifest's limit. When the limit is reached the guard prints one `budget:` line, logs it (and records a `budget` event for the run), and exits with status 1. Sessions that are running are left alone; only the bringing back of failed ones stops. `reap` ignores the limit, since stopping finished sessions only saves tokens. A guard that is never started enforces nothing, and the limit is checked once per look, so a session can pass it by up to one interval of work.

## Platforms

Linux, macOS and Windows (native, through ConPTY) are supported. [`.github/workflows/ci.yml`](.github/workflows/ci.yml) builds and tests all three; see [`specs/006-cross-platform.md`](specs/006-cross-platform.md) for what has been verified on each.

| | `--socket PATH` is | Access |
|---|---|---|
| Linux, macOS | a Unix-domain socket file, removed when the child exits | mode `0600` |
| Windows | only a name: it is mapped to the named pipe `\\.\pipe\h1-<hash>` and no file is created; the pipe disappears when the host ends | a DACL that allows only the current user |

By default `host`, `send` and `screen` use `$H1_SOCKET`, or `h1.sock` under `$XDG_RUNTIME_DIR`, `$TMPDIR`, or the system temp directory. Override with `--socket PATH`/`-s PATH`; `h1 socket -p` prints the resolved default. Short forms include `-r` for `--record`, `-C`/`-R` for `--cols`/`--rows`, and `-e`/`-c`/`-d` for `send --enter`/`--ctrl-c`/`--ctrl-d`. On Windows any path-like name works, for example `C:\Temp\pi.sock`.

On Windows, `run` ends a piped stdin with Ctrl-Z and Enter, because a console ignores Ctrl-D.

## Doctor

```sh
h1 doctor   # diagnose rename/migration problems; exit 1 if anything needs attention
```

`h1 doctor` prints names and paths only, never registry values: the registry dir in use (`$H1_DIR` if set, else the resolved temp default) and whether it exists, whether the pre-rename registries still hold sessions — the one under the home dir and the one under the temp dir that the pre-rename tool actually used (a single warning line each if so, because those labs will not show in h1 list), which `h1` and old-named binaries and a retired `labctl` are on `PATH`, whether the h1-orchestrator skill links resolve (Claude Code, Codex and Pi skill dirs), whether links left by the retired lab-commander skill are still installed, and whether any running process is an old-named binary (one warning line per such process, naming its pid). A not-yet-created registry dir and an empty pre-rename registry are informational only. Exit is 1 when a pre-rename registry still holds sessions, an old-named binary is still on `PATH`, `h1` is missing from `PATH`, a skill link is broken, a retired lab-commander link is still installed, or an old-named process is still running; otherwise 0. With `--fix-hints`, after the findings doctor prints a fix-hints section with the exact shell command for each fixable finding (`kill <pid>` for a stale old process, `ln -sfn <this repo>/skills/h1-orchestrator <link path>` for a broken h1-orchestrator skill link, `rm` for a retired lab-commander link and for the stale old-named binary on `PATH`); those commands are printed only, never executed, and findings with no safe one-line fix (such as an old registry still holding sessions) get no hint. Doctor also prints two system-one lines (where the system-one package was found, or that it was not found and where it looked, plus a sample pick against a small catalog, falling back to `claude-sonnet-5-5` when system-one is unavailable or chooses an unknown model); those lines are informational only and never affect the exit code. System-one runs under `$H1_PYTHON` when set, else the package's own `.venv` (created by `uv sync`), else the first of `python3` and `python` that runs (on Windows `python3` is often only the Microsoft Store stub). With `--set-system-one <dir>`, doctor first validates `<dir>` as a system-one package directory (it must contain `src/system_one`) and stores it in the h1 config directory for later picks, printing `system-one: stored <dir>`, then runs the normal diagnosis; an invalid directory is an error and nothing is stored.

Doctor output is stable: the status lines below always appear in this order, followed by any process findings (one per matching process, in process-list order), then the fix-hints section (only with `--fix-hints` and only when at least one hint exists), then the verdict line. Paths, counts, pids and subcommand names vary; the wording does not. One verbatim sample per line kind and variant:

- Current registry dir, exists: `registry dir: /tmp/h1 (exists)`
- Current registry dir, not created yet: `registry dir: /tmp/h1 (not created yet)`
- Old temp-dir registry still holds sessions (attention): `old registry /tmp/agent-cli-lab still holds 2 sessions: those labs do not show in h1 list`
- Old temp-dir registry present but empty: `old registry dir: /tmp/agent-cli-lab (present, 0 sessions)`
- Old temp-dir registry absent: `old registry dir: /tmp/agent-cli-lab (not present)`
- Old home-dir registry still holds sessions (attention): `warning: old registry /Users/x/.agent-cli-lab still holds 1 session(s) while /tmp/h1 is in use - old labs will not show in h1 list`
- Old home-dir registry exists but holds no sessions: `old registry dir: /Users/x/.agent-cli-lab (exists, no sessions)`
- Old home-dir registry absent: `old registry dir: /Users/x/.agent-cli-lab (not present)`
- `h1` found on `PATH`: `h1 on PATH: /Users/x/.local/bin/h1`
- `h1` missing from `PATH` (attention): `h1 on PATH: not found`
- Old binary still on `PATH` (attention): `old binary agent-cli-lab on PATH: /Users/x/.local/bin/agent-cli-lab (stale, pre-rename)`
- Old binary not on `PATH`: `old binary agent-cli-lab on PATH: not found`
- `labctl` shim on `PATH`: `labctl shim on PATH: /Users/x/.local/bin/labctl (retired, execs h1: call h1 directly)`
- `labctl` shim not on `PATH`: `labctl shim on PATH: not found`
- Skill link resolves: `skill link /Users/x/.codex/skills/h1-orchestrator: ok`
- Skill link broken (attention): `skill link /Users/x/.codex/skills/h1-orchestrator: broken`
- Skill link absent: `skill link /Users/x/.codex/skills/h1-orchestrator: not installed`
- Retired lab-commander link still installed (attention): `retired link /Users/x/.claude/skills/lab-commander: still installed (lab-commander was replaced by h1-orchestrator)`
- System-one found: `system-one: found at /Users/x/system-one`
- System-one not found: `system-one: not found (looked: H1_SYSTEM_ONE_DIR (unset))`
- Sample pick via system-one: `system-one sample pick: claude-haiku-5-5 (via system-one: test-rule test reason)`
- Sample pick, fallback on unknown model: `system-one sample pick: claude-sonnet-5-5 (via fallback: system-one chose unknown model claude-unknown-0)`
- Sample pick, fallback when unavailable: `system-one sample pick: claude-sonnet-5-5 (via fallback: system-one unavailable: boom)`
- Old console process (attention): `old console pid 1234 cannot see h1 labs: close it and use h1 list`
- Other old-binary process (attention): `old process pid 1235 (host) runs the pre-rename binary: restart it as h1`
- Verdict, nothing needs attention: `doctor: ok`
- Verdict, something needs attention (exit 1): `doctor: attention needed`

With `--fix-hints`, each hint is printed on its own line, indented by two spaces, under a header line. The `kill` hint is emitted for an old-binary process; the `ln -sfn` hint only for a broken h1-orchestrator skill link, with its source copied from a skill link that already resolves; when no skill link resolves, the fallback line replaces the `ln -sfn` hint (at most once); an `rm` hint for each retired lab-commander link; and the warning line is always printed immediately above the `rm` hint for the stale old binary:

```
fix hints (print only, not executed):
  kill 1234
  ln -sfn /Users/x/checkout/skills/h1-orchestrator /Users/x/.codex/skills/h1-orchestrator
  no working skill link to copy: run skills/h1-orchestrator/install.sh from your checkout
  rm /Users/x/.claude/skills/lab-commander
  only after your agent-toolkit checkout contains the h1 rename (git pull); scripts that still call the old binary stop working until then
  rm /Users/x/.local/bin/agent-cli-lab
```

## Migration

The binary was renamed from `agent-cli-lab` to `h1`. The `labctl` compatibility shim was retired with the lab-commander skill; call `h1` directly. Every environment variable was renamed with it:

| Before | After |
|---|---|
| `AGENT_CLI_LAB_AGENTS` | `H1_AGENTS` |
| `AGENT_CLI_LAB_BIN` | `H1_BIN` |
| `AGENT_CLI_LAB_DIR` | `H1_DIR` |
| `AGENT_CLI_LAB_NAME` | `H1_NAME` |
| `AGENT_CLI_LAB_SELF` | `H1_SELF` |
| `AGENT_CLI_LAB_SOCKET` | `H1_SOCKET` |
| `AGENT_CLI_LAB_TERMINAL` | `H1_TERMINAL` |

Move the data directory to its new location:

```sh
mv ~/.agent-cli-lab ~/.h1
```

## Battlefield map

`h1 map` prints a terminal HUD of the live battlefield: command centers dispatch units (agent sessions), productions (`.bp` pools) spawn units, and upgrades (long-running local processes, declared with `upgrade` blocks; `service` is a legacy alias) buff the productions that use them. `h1 map plan.bp` overlays a battleplan, `--watch 2` refreshes, and `--json` prints the version 1 map contract (field names such as `buildings` and the `service` building kind are kept for compatibility).

The daemon serves the same map as a canvas page with Perlin-noise (fbm) terrain (seeded from the battleplan name, so a plan always gets the same map), productions and upgrades placed on buildable ground, and units moving along their edges:

```sh
$ h1 daemon start --http 127.0.0.1:7431 --token-env H1_MAP_TOKEN
```

Then open `http://127.0.0.1:7431/battlefield?token=<token>` (the token is the value of the named environment variable; `/battlefield` and `/v1/*` require it, loopback without a token also works). The page is embedded in the binary, needs no external assets, updates live over `/v1/events` with `/v1/map` polling as fallback, and keeps the last frame with a notice if the daemon goes away. Hover or arrow keys inspect a node, click or Enter pins it, and `prefers-reduced-motion` stops unit movement.

### Plan overlay: `--plan` / `H1_PLAN`

`h1 daemon run --http --plan FILE.bp` (or `H1_PLAN=FILE.bp`) loads a battleplan at daemon
start and overlays its declared `pool` productions onto `/v1/map`, exactly like
`h1 map FILE.bp --json` does: houses appear at 0 units when nothing has spawned yet, the
JSON stays `version: 1` (additive fields only), and with no plan the map is unchanged.

### Fleet production: `h1 produce FILE.bp`

`h1 produce FILE.bp` reads a battleplan's `pool` blocks and prints the production plan
as JSON (dry-run by default). With `--run` it spawns instances for pools that have no
live unit (an agent in the pool's `constraints.worktree`, or named after the pool);
`--attempt-cap N` (default 3) caps instances per pool. The `.bp` path never runs the
node-TOML flow; use `h1 produce NODE.toml` for that.

The same page carries a tab bar: **Battlefield** | **Terminals**. The Terminals tab (`/terminals`, same token policy as `/battlefield`) gathers every running unit onto an infinite canvas, each node a live read-only mirror of that unit's terminal — rendered screen with ANSI colours and cursor, header with name, state (working/asking/stalled) and model. Drag to pan, ctrl+wheel to zoom, drag a header to move a node, and expand a node (button or double-click) for a large view. New units appear and ended ones disappear. Mirrors update from `GET /v1/sessions` plus `GET /v1/screen/<session>` (404 for an unknown session), nudged by `/v1/events`; no keystrokes are sent from the browser.

## Build and test

```sh
cargo build --locked
cargo test --locked
```

Needs Rust 1.89 or newer (`std::fs::File::lock` guards the resource registry and the run lease). On Windows, either the MSVC or the GNU toolchain works. See [`specs/005-local-lifecycle.md`](specs/005-local-lifecycle.md) for setup and teardown, including Docker.

See [`specs/`](specs/) for prioritized problems and acceptance criteria.

## Orchestration skill

h1 is the orchestration runtime: everything above works without any skill. The optional [`h1-orchestrator`](../../skills/h1-orchestrator) skill teaches an agent the judgment around it (when to delegate, which team, how to brief, supervise, verify and clean up) and ships no scripts. Run `skills/h1-orchestrator/install.sh` to install the binary with `cargo install` and link the skill for Claude Code, Codex and Pi; `skills/install.py` alone only links. It replaces the `lab-commander` skill and its `labctl`, `lab-team`, `lab-watch`, `lab-clean` and `lab-gui` helpers.

## Resources

A run can record the things it creates, so they can be listed and freed together instead of leaking:

```sh
$ h1 alloc worktree ./wt --run run1
$ h1 alloc port 45991 --run run1
$ h1 resources --run run1
$ h1 gc --run run1
```

`alloc` records a `worktree|clone|tmp|port|proc` value against `--run` in `$H1_DIR/resources.json`; a relative path is recorded as an absolute one. `h1 resources` lists the live ones with their owner run and age, and `h1 release|gc [--run R]` frees them: a tmp path is removed; a git worktree is removed with `git worktree remove` (never `--force`, so its branch and commits survive) and a worktree or clone with uncommitted changes is kept, reported as `kept ... (reason)` and left on record; a proc pid is killed (`kill` on Linux and macOS, `taskkill /T` on Windows); a port claim is removed from the record; the listener itself is never killed. Without `--run` they act on every run's resources. Stopping a session releases its run automatically, and `h1 doctor` flags resources leaked from dead runs. A battleplan team claims through the same registry: `h1 up` runs its `setup` hooks (ports, worktrees, tmp directories) under the run id, and `h1 down` releases them; see [Lifecycle hooks](docs/battleplan.md#lifecycle-hooks). Every change to `resources.json` holds an OS lock on `resources.lock` (freed by the OS if h1 dies) across the read, the conflict check and the write, and replaces the file whole, so concurrent runs never double-claim a port or drop each other's records; a malformed registry is an error, never read as empty.
