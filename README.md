# h1

One runtime per scope. It resolves the environment, hosts every terminal, keeps
services healthy and runs agent units from one battle plan (`.bp`) until their
objective is met. No language model makes any of its decisions.

A scope is `H1_SCOPE`, else the parent agent's scope, else the git top level,
else the current folder. Each scope has its own daemon, started on demand.

## Build

Needs Rust 1.92+, git and zig 0.15.2 (for libghostty-vt; `mise install`).

    cargo build --release      # target/release/h1
    cargo test                 # the five suites: env, mux, services, plan, engine
    export PATH="$PWD/target/release:$PATH"   # or an older h1 on PATH runs instead

## Use

    h1 env                     # every variable and its source, tools, anchor accounts
    h1 env check               # fails if something the scope needs is missing
    h1 env --json > a.json     # snapshot, secrets left out
    h1 env diff a.json b.json  # compare two hosts or two moments
    h1 tools [WORD]            # every command on PATH, or those a word finds
    h1 init [DIR] [--write]    # draft an h1.bp env block from the project's files
    h1 doctor [DIR]            # is this scope all right? each problem with its fix

    h1 run NAME -- CMD...      # host a command in a terminal
    h1 ls | screen NAME | send NAME TEXT | key NAME enter | resize NAME 120x40 | kill NAME
    h1 events -f

    h1 plan FILE.bp            # check the plan and show the build
    h1 up FILE.bp              # run it
    h1 status | wait | mem
    h1 queue NAME N            # set a production's queue cap on the live run
    h1 find WORDS... [-k N]    # search finished units by meaning (needs embedder)
    h1 canvas [--all]          # the plan and the live feed on one page: see below
    h1 down                    # stop everything in this scope
    h1 trust [on|off|status]   # stop agent harnesses asking about folder trust
    h1 logs                    # packed logs of finished runs: search, show, verify, prune
    h1 sessions [WORD]         # past agent sessions in the log store
    h1 resume ID [--print]     # restore a past session and reopen it in its agent
    h1 log [UNIT]              # versions snapshotted from this scope
    h1 history [UNIT]          # what happened, oldest first: events and versions
    h1 recap [UNIT]            # Markdown recap per unit, for the next plan
    h1 diff A B                # what changed between two versions
    h1 restore ID [--exact | -- PATH...]  # bring a version back; --exact drops newer files
    h1 fork ID DIR | forks     # write a version out as an alternative

    h1 secret init             # make the store; gpg asks you for a passphrase
    h1 secret set NAME         # type the value (hidden), or pipe it in
    h1 secret ls | rm NAME
    h1 secret keep | forget    # keep the passphrase sealed to this machine, or stop

    h1 bunker -- CMD...        # run a command walled off from the machine
    h1 bunker check            # try each attack, inside and out

    h1 editor nvim             # install Neovim .bp syntax, ftdetect and ftplugin

    h1 note "done X; next Y"   # from inside a unit: for whoever continues the job
    h1 tally                   # jobs, memory, CPU and disk, counted now
    h1 usage                   # what is left of each service's limits
    h1 usage --json
    h1 usage --host NAME       # ask another machine, over ssh
    h1 usage report            # add one record, JSON on stdin
    h1 usage install claude    # status line hook (+ telemetry env); or agy
    h1 usage sessions          # snapshots kept from status lines, with totals
    h1 usage listen            # receive Claude Code telemetry on 127.0.0.1:4318
    h1 usage telemetry         # totals received by listen
    h1 tracker stop

Inside a unit, `h1 done` reports the objective complete.
With a `done` check in the plan, the check decides. If it fails after a unit
said it was done, H1 types why into the unit, once: what the command last
printed, or that the file does not exist.

## Folder trust

Agent programs ask before they work in a folder they do not know, which
holds up a unit nobody is watching. `h1 trust on` stops that: before each
unit starts, H1 marks folders trusted in the settings of Claude Code, Codex,
pi and agy. It is off until you turn it on.

Know what it trusts: the unit's folder, the scope folder and their
repositories, your home folder and `/`, and in pi every folder. That includes your own sessions outside H1, so a
repository you clone can run its own hooks and settings without asking. Tool,
delete and publish prompts are unchanged. `h1 trust off` puts back what was
there; each settings file is also copied once before its first change. A
unit cannot turn it on or off.

## The battle plan

    battleplan 1

    env      { require = ["HOME"] tools = ["pi", "zig@0.15", "cargo>=1.92"] anchors = ["github.com/you"] }
    variable "name" { default = "x" }            # ${var.name}, --var name=y
    defaults { deny = ["claude", "anthropic"] spawn_every = "1s" }
    embedder { url = "http://host:port/v1/embeddings" model = "name" dim = 768 }  # optional, see Recall

    house "muse" {                               # provider capacity
      run = ["pi", "--provider", "muse", "--model", "muse"]
      slots = 4
      secrets = ["MUSE_API_KEY"]                 # secrets its units get, by name
      probe = "http://host:port/v1/models"       # optional: tcp:, http:, cmd:
      fail = ["rate limit"]                      # screen text that blames the provider
      compact = "/compact"
      cooldown = "2m"
    }

    production "db" {                            # a service
      run = ["postgres"] health = "tcp:5432"     # tcp: http: cmd: log: file:
      after = ["other"] restart = 3 every = "2s" timeout = "30s"
      # restart caps recent restarts: a minute of health forgives them
    }

    production "workers" {                       # agent units
      houses = ["qwen4", "muse"]                 # first choice first
      units = 3 after = ["db"]
      queue = 5                                  # at most 5 waiting or running (the default)
      brief = "Write ${unit}.md about topic ${index}."
      done = "file:${unit}.md"                   # or cmd:...; without it, `h1 done`
      stall = "10m" budget = 60000 respawn = 20   # default 20 with done, else 2
    }

When `fail` text blames the provider, the house rests. If the screen names
when the limit resets ("resets in 2h 10m", "try again in 35 minutes",
"retry after 90s", "resets 11:30am", "resets at 14:00"), it rests until
that time plus a minute, at most 2 hours, and the try counts against
neither the unit's `respawn` allowance nor the house-failure limit: a
limit is nobody's failure. Otherwise it rests `cooldown`, doubled for
each failure in a row of that house, at most 1 hour. A unit that wins in
the house, or runs well for 5 minutes, ends the row.

The brief is passed as the last argument of the house's command, followed by the
unit's post, the done condition and the tools found on this host.

`part = "name"` on a production names the production line it belongs to.
Grouping only: it changes nothing about when units start.

Instead of `units`, a production can take
`decide = { house = "muse" question = "Spawn more?" }`: one worker starts,
then a decision unit in that house is asked the question. Each yes adds one
more worker and the question is asked again; a no stops the line growing.
`queue = 5` caps how many of a production's units are waiting or running
at once; the rest stay queued until one is done or failed. It is the
default, and house `slots` still apply. To spawn one and ask for more,
start with `queue = 1`, look at it with `h1 status` or the canvas, then
raise the cap on the live run with `h1 queue workers 3`: no restart,
running and finished units are untouched, and the plan file is not
changed. Lowering the cap only stops admission; it kills nothing.

A `done` check says the work exists, not that it is good. A production can add
`review = { house = "codex" question = "Is the job done, and done well?" }`:
when a unit finishes, a fresh unit in that house, which did not do the work,
checks it and answers yes or says what is wrong. An objection sends the work
back to the unit with those words; the third one fails it. Lines `after` this
one, and the observer's check, wait for the review. A review that leaves no
answer accepts the work, and the run's events say so. It goes with `units` or
`jobs`, not with `decide`.

A merge line is an ordinary production whose `after` lists every line it
merges, as the fusion core in `examples/conquest.bp` does: it starts only
when all of them are done, and its units merge and check the result.

An `observer { house = "muse" ... }` block watches the whole plan. With
`validate = "..."`, a unit in its house checks the first line's output
before dependents start; an objection sends that line back to redo it, and
only a plain no lets the plan proceed. When every line is done, `question`
is asked: yes ends the run, no starts another round, up to `rounds` (1 to
3) in all. `${round}` in a brief or `done` is the current round number, so
each round can keep its own folder. `spawn = "60s"` replaces a unit that
never starts working within that time; without it a quiet unit gets its
production's full `stall`.

A house can instead share one agent process among many units, over the Agent
Client Protocol. It takes `acp` in place of `run`:

    house "opencode" {
      acp = ["opencode", "acp"]
      sessions = 10                              # units per process
      slots = 20
      allow = ["shell", "read", "edit"]          # tools it may use
    }

These units report done with a tool on H1's own MCP server, since they share one
environment. `allow` lists tool names (`shell`, `webfetch`) or kinds (`read`,
`edit`, `execute`, `fetch`, `other`); everything else is refused. OpenCode ends
its turn on a refusal, and the unit then waits for `stall`. H1 tells OpenCode to
ask about every tool by adding `permission: ask` to `OPENCODE_CONFIG_CONTENT`,
unless the plan sets `permission` there itself. OpenCode's `execute` runs
scripts, network access included: `execute` allows it along with the shell, and
`other` allows it alone. MCP servers from the plan are reached through it.

Codex works the same way through its official adapter, `acp = ["codex-acp"]`.
H1 starts it in read-only mode (`INITIAL_AGENT_MODE`, unless the plan sets it):
commands that only read run without asking, and anything that writes or uses the
network asks, as kind `execute`. MCP servers in the production's `mcp` list are
allowed; any other needs `<server>_<tool>` in `allow`.

Terminal units of pi, Codex, OpenCode (`opencode run`) and Claude Code are given
the plan's MCP servers too.

## A run that keeps working

    production "work" {
      houses = ["muse"] jobs = "jobs" queue = 3
      brief = "Common rules for every job."
      done = "file:reports/${unit}.md"
    }

With `jobs`, a folder is the open list. Every `*.md` file in it is one unit,
`work-<file name>`, briefed with `brief` and then the file's text. Drop a file
in while the run is going and it is taken within a few seconds, with nobody
prompting; `queue` caps how many run at once. Such a run never finishes: it
waits for the next file until `h1 down`.

File names use letters, digits, `-` and `_`. Changing or removing a file does
nothing to a job already taken. A job is not repeated while the run lives, a
daemon restart included; after `h1 down`, a new `h1 up` does every file in the
folder again, so move finished ones out.

## Bunker

`h1 bunker -- CMD...` runs a command that can write only the folder you are in
and its own empty `/tmp`, on Linux with Landlock 6 or later, without root:

- it reads `/usr`, `/etc`, `/opt`, the folders on `PATH` and git's settings;
  the rest of your home, keyrings and H1's token are closed to it
- it sees only its own processes, and all of them end with it
- it cannot write `.git/hooks`, `.git/config` or `h1.bp`, or move `.git`
- it cannot reach the session bus, abstract sockets or input devices, and from
  Landlock 9 any other named socket outside its folders
- it cannot make namespaces, mount, trace, load BPF or raise privileges

It will not start where it can't do all of this, or in your home folder.

Limits: the network is the machine's own, so any host and local service answers.
The command keeps your environment, secrets included. A folder with no `.git` or
`h1.bp` can be given one, and submodule hooks are not pinned. Units of a plan
use it too (below).

### Units in the bunker

A `run` house's units start inside the bunker by default when H1 gave them a
private sign-in and knows what their program reads. They do not when the
sign-in is yours and shared, the house is `acp` or `bare = false`, the house
loads its own extension (`-e`), the folders are too wide, or the kernel
cannot. `h1 plan` prints `sandbox: yes` or why not, and each start records a
`bunker` event.

    house "muse" {
      run    = ["pi", "--provider", "muse", "--model", "muse", "-e", "${env.HOME}/ext/index.ts"]
      bunker = true                                   # always, or never start
      read   = ["${env.HOME}/.pi/agent/ext.json"]     # what the extension reads
      write  = ["${env.HOME}/.cache/mine"]
    }

`bunker = false` turns it off. `bunker = true` never falls back to running
outside: a unit that cannot be boxed is lost instead.

A unit can write its scope, its production's `cwd`, the `session` folder of
its unit folder (not the rest of it), its private sign-in copy, its answer
file if it is asked something, `CARGO_TARGET_DIR` and `TMPDIR` when they are
set, and `write`. It
reads the folders on its `PATH`, its program, the files its command names,
`read`, and the Rust and mise toolchain folders (not `~/.cargo` whole, which
holds the registry token). `h1 done` and `h1 note` work with the unit's own
token, which cannot start programs.

In a git worktree the unit can also write the repository it came from, so that
it can commit. Its `hooks` and `config` stay read-only, but the unit can move
any branch there. The scope or `cwd` must be the top of the repository.

The bunker does not cover:

- The network, which is open.
- What H1 runs outside: `done`, `probe` and service checks. A `cmd:` check
  that runs a script the unit can write lets the unit out.
- Git settings a unit can still plant: hooks under a `core.hooksPath` inside
  the scope, and submodule hooks.

Toolchains are read-only, so fetching new dependencies fails unless `write`
names their folder. Only `pi` units have been run this way so far.

## Bare agents and what H1 keeps

A house is bare unless it says `bare = false`: its agents start with nothing of
their own loaded, and H1 hands them what the job needs. Nothing on disk is
touched; these are switches given at start.

| Program | Switched off | What H1 hands it |
|---|---|---|
| `pi` | extensions, skills, prompt templates, context files, project files, its `mcp.json` | the brief, instructions, notes, and the plan's `mcp` servers |
| `codex exec` | `config.toml` and its rules | the brief, instructions, notes, and the plan's `mcp` servers |
| `claude` | MCP servers but the plan's | the brief, instructions, notes, and the plan's `mcp` servers |
| anything else, and `acp` houses | nothing | the brief, instructions, notes |

A provider that comes from a `pi` extension needs that extension named with
`-e` in `run`, or `bare = false`.

### Sign-ins

A bare unit does not see your whole sign-in folder. It gets a private copy
(folders `0700`, files `0600`, removed when the unit is replaced, finishes or
fails) holding only its house's sign-in: for `pi`, the one provider named by
`--provider` or `--model` in `auth.json` and `models.json`, with empty
settings; for `codex`, only `OPENAI_API_KEY` from `auth.json` (or an empty
folder when the key is in the environment), with sessions linked back so
they are not lost; for `claude` with `ANTHROPIC_API_KEY` set, an empty
private config folder. Copied keys are masked on screens and in logs. The
printed plan says `sign-in: private` or `sign-in: yours, shared (reason)`
for each house.

Some houses keep sharing your own sign-in: OAuth sign-ins, which cannot be
copied without signing you out; `pi` with no provider on the command;
`codex` or `claude` with no API key; programs H1 does not know; and `acp`
houses. `bare = false` turns all of this off.

Instructions are `AGENTS.md` in the H1 folder (`~/.local/state/h1`), for every
agent you run, then the project's `AGENTS.md` or `CLAUDE.md` files from the
repository root down to the unit's folder, 8000 bytes at most.

Continuing a job does not depend on an agent's own sessions or memory. Every
unit is asked to run `h1 note` after each step (ACP units call a `note` tool),
and whoever takes the post next, in any program, is given the notes. They are
kept per job until it is done, through restarts and `h1 down`.

## Tally

`h1 tally` prints one quick count of what H1 is using now: jobs by state,
memory and CPU summed over each live daemon and everything under it, and
disk (H1's home, the shared build folder when `CARGO_TARGET_DIR` names
one, and free space). Daemons are found from their records in H1's home
and asked directly; looking starts nothing, and dead records are skipped.

## Standing rules

H1 keeps the rules every agent must follow, so they do not depend on an
agent's memory.

    h1 rule add "serve apps from the cluster, not this machine"
    h1 rule add "no server left listening" --check "! ss -ltn | grep -q :8080"
    h1 rule list
    h1 rule rm 2

Every unit's brief carries all of them. A rule with `--check` is a gate: after
the production's own `done` check, the command runs in the unit's folder, and
while it fails the unit is not done and is told which rule. A production with
no `done` check runs the gates when its unit says `h1 done`. Review and
decision units are not gated. If the rules cannot be read, nothing passes.

Rules live in `rules.json` in the H1 home, with who added or removed each one,
when, and what it replaced. `add` and `rm` are refused inside a unit. That
stops a unit by accident, not by force: only a sandboxed unit cannot reach the
file. Gate commands run outside the sandbox, so do not point one at a script a
unit can write.

## Usage

One tracker process per H1 home holds what is left of each service's limits. It
takes `tracker.lock`, answers on `tracker.sock` and is started by the first
command that needs it, so any number of h1 commands share it. It saves every
change to `tracker.json`.

Numbers come from `h1 usage report`, `gh api rate_limit` (asked at most once a
minute) and `agy usage` (at most every 5 minutes). Nothing is worked out from
money spent, and what no source says is shown as `?`. After a reset time passes
the old count is dropped.

For Claude Code and Antigravity, `h1 usage install claude` (or `agy`) adds a
status line command to the tool's own settings (keeping every other key,
chaining any status line already there, and leaving a `.h1-bak` copy). The
tool then hands H1 one JSON object on stdin each refresh: rate limits go to
the tracker, and the newest snapshot per session (model, effort, cost, context
window, prompt cache, lines changed, durations; for agy, agent state and
subagent count) is kept under `usage/` in H1's home for `h1 usage sessions`.
For Claude it also sets the OpenTelemetry env so the tool exports metrics and
events to `h1 usage listen` on 127.0.0.1 only; `h1 usage telemetry` prints
the totals by metric and event name, model, type, tool, decision and language.

Every number comes from what the unmodified tool itself hands out: its status
line JSON, its OpenTelemetry export, or `agy usage`. H1 never reads any token,
cookie, keyring entry or credential file, makes no network call of its own,
and never stores an email, account id, prompt or response text, tool arguments
or file contents.

    echo '{"service":"demo","measure":"requests","used":30,"limit":120,
           "resets_at":"2027-01-01T00:00:00Z"}' | h1 usage report

These commands are refused inside a unit. Plans do not act on the numbers yet.

Usage and the tracker are behind the `usage` Cargo feature, on by default.
Build without them with `cargo build --no-default-features`: the `h1 usage`
and `h1 tracker` commands are then left out entirely.

## When H1 runs in the background

H1 starts its processes when a command needs them and stops them when there is
nothing left to do. Nothing starts at login.

The daemon of a folder stays while any of these holds:

- a `h1 run` command is still running
- a plan has a service up, or a unit working or still to come
- finished work is still being indexed for `h1 find`
- someone is looking: an open canvas, `h1 events -f`, `h1 wait`, or any command.
  This does not hold a run whose every unit is done and that has no service:
  it stops a minute after the last one, even with the desktop app open

After a minute with none of these it stops by itself, as `h1 down` would, and
records `idle_stop`. `h1 status` then says nothing is running; `h1 logs` still
has the run. The usage tracker stops after a minute without a request, and the
next `h1 usage` starts it with the same numbers.

`H1_IDLE` changes the minute (in seconds); `H1_IDLE=0` keeps them until `h1
down` and `h1 tracker stop`. A daemon that crashes or is shut down from outside
is different: the next command starts it again and resumes its plan.

## Health and recovery

`h1 doctor [DIR]` says whether a scope is all right, before, during or after a
run: the plan, tools, variables, git and sandbox support; whether the daemon
answers, which units and services failed; whether a recorded run is waiting to
resume and whether it can; processes a dead daemon left; whether H1's folders,
the state record and the standing rules can be read and written; free disk;
whether the version store verifies. Each problem comes with what fixes it. It
changes and starts nothing, and exits 1 when anything is missing or wrong.

Recovery goes back to the last recorded state, and units that were done are not
run again. H1 does not delete or write over your files to get there, and nothing
of it starts at login or boot.

| What happened | What to run | What you get |
| --- | --- | --- |
| 1. The daemon crashed, was killed or ran out of memory | `h1 status` (or another command that needs the daemon) | A new daemon ends what the old one left and resumes the run. `h1 down` instead ends the leftovers and resumes nothing; the next `h1 up` of that plan still skips the done units, until a second `h1 down` |
| 2. The machine rebooted or shut down | `h1 status` | The same. The run waits until you ask |
| 3. A state record is damaged | nothing extra: `h1 status` as above | A second copy of the last state takes over, and the damaged file is renamed `*.damaged`. With both lost, the next `h1 up` runs everything; `units/*/end.txt` in the state folder `h1 doctor` names still says which units had finished. A damaged standing rules file: run the fix `h1 doctor` prints |
| 4. A unit damaged files | `h1 log`, then `h1 restore ID [-- PATH...]` | The files as they were. What was there is saved as a version first. If the damage kept the run from resuming, `h1 up FILE` then goes on with the units left |
| 5. An agent session is lost | during a run, nothing | The unit is replaced; the new one gets the notes, and what the old one changed. Afterwards: `h1 logs`, `h1 logs restore RUN --to DIR`, then open the session file with its agent (`pi --session FILE`) |
| 6. The machine is lost | before: `h1 pack -o FILE` somewhere else, and push the code. After: check it out, `h1 unpack FILE`, `h1 up` | The run as packed: done units stay done, notes come back |

What does not come back:

- The attempt that was running: its conversation and half-done turn. Whoever
  takes the post next starts from the files and the notes (`h1 note`).
- Commands started with `h1 run`, caps changed with `h1 queue`, and anything
  told to the daemon while it was down.
- Files no version holds: ignored files, `.env` files, `.git` folders, files
  with a known secret value in them. A unit that reports no tool use has
  versions only from its start and its end.
- A bare `claude` unit's conversation, when it signs in with
  `ANTHROPIC_API_KEY`: its private folder goes with it.
- A process that moved into a session of its own can outlive a dead daemon.
- With the machine: whatever is in neither the bundle nor git, such as
  versions, logs, standing rules, secrets and uncommitted changes.

## The canvas

`h1 canvas` is one page for a run: the plan as a graph (solid lines for what
depends on what, dashed for what can trigger more work) beside a live feed with
a box to message a unit. `Terminals` adds each terminal to the canvas in a box
the size of its text, and `List` opens a sidebar to jump between them. Scroll to
pan, Ctrl+scroll or pinch to zoom, drag a box to move it (`Tidy` packs them
again), double-click to zoom to one, click to type. On Omarchy it takes the
desktop theme's colours.

`h1 canvas --all` serves the same page over every live scope instead, until
stopped; `--print` only prints its address. The runs are listed with how many of
their units are working, waiting on the owner or done, and choosing one shows its
graph, feed and terminals. This page only looks: it has no message box, takes no
keys, and its server passes on nothing but a run's state and feed. It starts no
daemon: dead scopes are skipped, and daemon tokens never reach the browser.

A `h1.fronts.json` file in the scope's folder adds battlefronts, each one card
with several objectives (the browser canvas) or `sections`, each with the agents
that work it in turn (the desktop app). H1 only shows them; it runs nothing from
the file.

    [{ "name": "Release", "note": "this week", "objectives": [
       { "name": "Tests green", "detail": "CI and act", "where": "laptop", "state": "not started" }] }]

## The desktop app

`app/` is a native (GPUI) client of the daemon: the canvas, a chat-like view of
one agent, a details panel and settings. The details panel lists the picked
unit's versions; opening one shows what it changed and the `h1 restore`
line to copy, which the app never runs itself. Pinch zooms the canvas. The
panes are read-only renderings of each agent's pseudo-terminal output; keys and clicks
never pass through into them. Its plan graph is drawn from the daemon's status, as the
browser page draws it, so it shows once a plan is up; the plan file's own text
sits beside it. One chat box under the canvas and the conversation
is the only way to write: click an agent to pick it, or write to one with `@name`.
Chat is one group conversation of the agents whose session folders `h1.chat.json`
lists (`members`: `name`, `sessions`), shown unmasked; pick several there.
It builds on its own, so the runtime needs no desktop libraries.

    cargo build --release --manifest-path app/Cargo.toml
    h1-app [--all] [--scope DIR] [--h1 PATH] [--view canvas|chat]

## What happens to a unit

| Seen | Then |
|---|---|
| done check passes | stopped, counted done |
| process left, or killed | KIA, replaced (up to `respawn`) |
| screen says nothing new for `stall` | KIA, replaced. Spinners and clocks do not count |
| died on start, or `fail` text on a still screen | the house rests (until a named reset time plus a minute, at most 2 hours; else `cooldown` doubled per failure in a row, at most 1 hour), next house in the ladder. A named limit does not count toward `respawn` |
| a pi reply fails | asked again twice, then the house rests |
| half of `budget` | pi compacts and is told its objective and progress again; other programs get the house's `compact` command typed |
| all of `budget` | KIA, replaced |

No agent spawns until every service is healthy.

Tool versions are remembered in `versions.json` while the program's file is
unchanged (a script for an hour), so `h1 env` starts few programs after the
first time. Version switchers such as `rustup` and `mise` are always asked.

Every unit is told the scope's plain variables, the names (never the values) of
the secrets it was given, the forge account from `anchors` and the host's tool
versions. pi units keep that and their brief in the system prompt.

## Versions

H1 snapshots the scope into a private git repository in its state folder,
separate from any repository of yours. A version is taken when a unit
starts, when a pi unit finishes a turn, after each tool action other than
reading (pi and ACP units report those), and again when a unit ends, done
or lost. If nothing changed since the last version, no commit is made, but
the action is
still linked to the version holding that state: its event reads
`<id> <why> (in this version)` and is not indexed again. An unchanged
`start` or `end` snapshot stays silent. Snapshots run on one
writer thread, never on the daemon's loop, and `h1 down` waits for the
queue to drain. A file holding a known secret value is left out.

When a unit ends, its last screen is kept as a transcript under
`refs/h1-transcripts/<unit>/<attempt>` in that repository, with known
secret values masked. A replacement unit's brief carries what its
predecessor changed, as a diff capped at 4000 characters.

`h1 log [UNIT]` lists versions newest first, `h1 diff A B` shows what
changed between two, and `h1 fork` writes a version into a new folder
as an alternative (`h1 forks` lists them). `h1 restore ID` brings the
whole scope back and leaves newer files in place, listing them;
`h1 restore ID --exact` also removes the files added since that
version that the printed "before restore" version holds, printing each
one, so restoring that version brings them back. `--exact` cannot be
combined with named paths (`h1 restore ID -- PATH...`).

### History

`h1 history [UNIT]` rebuilds what happened from H1's own records, with no
daemon running: one timeline, oldest first, merging the saved events with
the version store. Each version appears once, with its id and what changed,
even after its event has aged out of the saved events (only the last 4096
are kept); token counts are skipped. `UNIT` filters as it does for `h1 log`
(`NAME` or `NAME/ATTEMPT`). The last line says how to get a state back:
`h1 restore <ID>`, or `h1 fork <ID> <DIR>`.

### Recap

`h1 recap [UNIT]` makes the same records into a Markdown recap a planner
can use, with no daemon running and no agent report needed: one section
per unit with how it ended (done, failed, still going, or unknown) and
the reason, how many attempts it took, the files its versions changed,
and its last version id. A final "Not finished" section lists every unit
that did not end done, with the reason, ready to paste into a new plan's
briefs. The same records always give the same text.
`h1 recap --jobs DIR` also writes `DIR/<unit>.md` for each unit that did not
end done, ready for a production with `jobs = "DIR"`, with how it ended, its
attempts, files and last version; existing files are never overwritten.

## Secrets

A plan's processes get no secret variable unless their block asks for it with
`secrets = ["NAME", ...]`, on a `house`, `production` or `mcp` block:

| Listed on | Reaches |
|---|---|
| house | its units and its probe |
| production | its units or its service, and its `health` and `done` checks |
| mcp | that tool server |

A name that is not a secret variable of the scope is a plan problem, and so is
`${env.NAME}` of a secret. An `acp` house is one process for many units, so only
the house may list secrets there. `h1 plan` prints who gets which names and what
is withheld from all. `h1 run` is your own command and still gets everything.

Packed logs are masked when a run is saved, and again when printed: known
secret values (environment, granted from the store, copied for sign-in),
including JSON-escaped, percent-encoded and line-split forms, plus shapes
with no known value — secret-named assignments and JSON fields,
Authorization and Cookie headers, Bearer tokens, URL passwords, PEM
private keys, and common token shapes (sk-, ghp_, AKIA, JWT). An unknown
value with no secret name and no known shape is not masked. `--raw` and
`restore` return what is in the pack, so a pack made before a shape was
known can still hold it; printing without `--raw` masks it.

### The secret store

A secret need not sit in your environment or a `.env` file. `h1 secret init`
makes a gpg key of H1's own, in the H1 folder (`~/.local/state/h1/secrets`);
you type its passphrase into gpg's prompt, and H1 never sees it. `h1 secret set
NAME` needs no passphrase. Each value is one encrypted file, so only the names
are readable on disk.

A plan gets a stored secret the same way as any other: `secrets = ["NAME"]`.
By default every `h1 up` asks for the passphrase, reads only the names the
plan lists, and ends the store's gpg-agent, so nothing that starts afterwards
can use what you typed. gpg is told never to save the passphrase in a keyring,
and its dialog waits ten minutes, not pinentry's usual one. `h1 env` and `h1
plan` show stored names without opening the store, and `h1 run` hands out none.
A variable already set in the environment wins over the store.

`h1 secret keep` seals the passphrase with `systemd-creds --user` (never in
the desktop keyring), and then nothing asks: `h1 up` opens the store unasked,
and a crashed daemon can resume a plan with stored secrets, as long as the
plan file is unchanged since `h1 up`. The trade is that any program running as
you outside the sandbox can then open the store too. `h1 secret forget` undoes
it, and h1 asks each time again. Reinstalling the OS loses the kept copy, not
the secrets: type the passphrase at the next `h1 up`, or keep it again.

These commands are refused inside a unit, and a unit cannot open the store
through `h1 up`. Without a kept passphrase, a plan that needs the store is not
resumed by itself after its daemon dies: nobody is there to type, so run
`h1 up` again. Back up the H1 folder's `secrets` if the values are not kept
anywhere else.

This limits what a process is handed, not what it can read: units still run as
you, so a `.env` file or `/proc` is open to them until they are sandboxed.

If a daemon dies without `h1 down`, the next command starts a new one, ends the
processes the old one left and runs the plan again. Units already done stay done
(see [Health and recovery](#health-and-recovery)).

## Recall

Recall is the `recall` Cargo feature, on by default. A build with
`--no-default-features` leaves out the vector store: an `embedder` block
is rejected and `h1 find` fails, both saying the build has no recall
feature, while plans without an embedder behave as before.

With an `embedder` block, what each finished unit wrote is indexed for
search by meaning: its reported text, or for pi units the assistant text and
tool calls from its newest session transcript. Secret values are replaced
with `<secret>` first. The text is split into passages of about 1,600
characters, embedded in batches, and kept in the scope's state folder under
`recall/` (passages as git blobs, vectors beside them), so it survives the
plan and the daemon. Indexing runs off the daemon's loop; `h1 events` shows
`indexed` with the number of newly embedded passages, or `index_failed`.

`h1 find WORDS...` embeds the query and prints the closest passages with
their score and unit, five by default (`-k N`, at most 50). Without an
embedder in the running plan it fails. Units cannot search unless the block
says `units = true`; then each brief tells them how, and a unit can read what
any earlier unit of the scope wrote. The endpoint is OpenAI-style: h1
posts `{model, input}` and expects `data` items with `index` and
`embedding`, each vector exactly `dim` long. Only plain `http://` is
supported and no auth header is sent, so keep the embedder local or on a
trusted network.

## Editors

`h1 editor nvim [--dir DIR] [--force]` installs filetype detection, syntax
highlighting and `commentstring` for `.bp` files under `DIR` (default
`${XDG_CONFIG_HOME:-$HOME/.config}/nvim`), creating missing folders and
printing each path as `written`, `unchanged` or `kept`. Existing files that
differ are kept unless `--force` is given. Only `.bp` files whose first
non-blank, non-comment line starts with `battleplan ` take the `battleplan`
filetype; Android Blueprint files stay `bp`. Refused inside a unit.

## Sessions

Past agent sessions packed in the log store (runs named `sessions-...`) can
be listed and reopened. `h1 sessions [WORD] [--agent NAME]` prints one line
per session: agent, id, size and folder, newest run last. `h1 resume ID`
restores that session's files into its agent's folder (`~/.claude/projects`,
`~/.codex`, `~/.pi/agent/sessions`, `~/.grok/sessions` or `~/.gemini`) and
runs the agent on it in the folder the session ran in; ID may be a unique
prefix of 8 or more characters. A file already there with different bytes
is left alone and reported. `h1 resume ID --print` restores, then prints
the folder and command instead of running it.

## Moving a run to another machine

`h1 pack [-o FILE]` in a scope writes one bundle (default
`h1-transfer.json` in the scope): the plan file(s), which units are done,
each unit's notes, the plan's `--var` values, the fronts file, and the
scope repo's remote URL, branch and commit. Secret names travel, never a
value; pack refuses if a value would be written. It also refuses while
the work tree has uncommitted changes, unless `--dirty` is given. Packing
works while the plan is up; units in progress are named and start over on
the other machine.

On the other machine, check the repo out, carry the bundle over, and run
`h1 unpack FILE [DIR]` in that checkout. Unpack rewrites the old scope
path, renames a plan file already there that differs to
`*.before-unpack`, reports what is missing there (the commit not present, a secret not
set, a house command not found), and starts nothing. It prints the
`h1 up` to run; that run skips the done units and hands the notes back.
Both commands refuse inside a unit (`H1_UNIT` set) and make no network
calls of their own.

What does not travel: the code itself (it moves by git, hence the dirty
refusal), secret values (set them again on the new machine), uncommitted
changes even with `--dirty`, any in-progress unit's partial work, and
standing rules (they belong to the H1 home, not to a run). Unpack refuses a
bundle whose plan path or note names point outside the checkout or the
notes folder.

## Limits

- A `file:` check only proves the file exists. Agents are told the condition, so
  use `cmd:` when the content matters.
- Health is pi's own context estimate. Providers that report no usage are counted
  from the message text.
- Muse (muse-proxy) holds the history itself, rotates to a fresh chat every 14
  turns or 45,000 characters and then resends at most 15,000. `budget` measures
  pi's transcript, not what Muse still remembers: keep jobs small for it.
- Run on Linux, arm64 and x86-64 (CI). On macOS 15 and 26, CI builds it and runs
  the environment tests only. Take zig from Homebrew there (`brew install
  zig@0.15`): ziglang.org's 0.15.2 cannot link against the macOS 26 SDK.
  Windows is untried. `h1 mem` needs /proc.

## Waiting and disk variables

The daemon reads these from its own environment, so a live run can change one
and prove a rule quickly. Each is checked with `grep` in `src/`; defaults are
what `Limits::default()` and the scope code give when the variable is unset.

| Variable | What it waits on | Default | Where it is checked |
| --- | --- | --- | --- |
| `H1_HANG_S` | seconds a reporting unit says it is working without a word from its model, before the request counts as hung | 720 (12 min) | `src/units.rs` (`hang: secs("H1_HANG_S", ...)`) |
| `H1_TOOL_MAX_S` | the longest one tool call may run | 2700 (45 min) | `src/units.rs` (`tool_max: secs("H1_TOOL_MAX_S", ...)`) |
| `H1_PROMPT_GRACE_S` | how long a question for the owner holds a unit before it moves on | 300 (5 min) | `src/units.rs` (`prompt_grace: secs("H1_PROMPT_GRACE_S", ...)`) |
| `H1_TRY_MAX_S` | the longest one try may take, whatever its screen shows | 10800 (3 h) | `src/units.rs` (`try_max: secs("H1_TRY_MAX_S", ...)`) |
| `H1_IDLE` | how long H1's background processes stay with nothing running before they stop; 0 keeps them until `h1 down` | 60 s | `src/scope.rs` (`idle_limit()`) |
| `H1_MIN_FREE_MB` | MB free a new spawn needs on the scope and unit filesystems; under it, spawning waits and `h1 status` shows a disk event; 0 turns the guard off | 500 MB | `src/units.rs` (`min_free_mb()`) |
