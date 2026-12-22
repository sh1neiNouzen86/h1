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

    h1 run NAME -- CMD...      # host a command in a terminal
    h1 ls | screen NAME | send NAME TEXT | key NAME enter | kill NAME
    h1 events -f

    h1 plan FILE.bp            # check the plan and show the build
    h1 up FILE.bp              # run it
    h1 status | wait | mem
    h1 canvas                  # every terminal, live; click one to type into it
    h1 down                    # stop everything in this scope

Inside a unit, `h1 done` reports the objective complete.

## The battle plan

    battleplan 1

    env      { require = ["HOME"] tools = ["pi", "zig@0.15", "cargo>=1.92"] anchors = ["github.com/you"] }
    variable "name" { default = "x" }            # ${var.name}, --var name=y
    defaults { deny = ["claude", "anthropic"] spawn_every = "1s" }

    house "muse" {                               # provider capacity
      run = ["pi", "--provider", "muse", "--model", "muse"]
      slots = 4
      probe = "http://host:port/v1/models"       # optional: tcp:, http:, cmd:
      fail = ["rate limit"]                      # screen text that blames the provider
      compact = "/compact"
      cooldown = "2m"
    }

    production "db" {                            # a service
      run = ["postgres"] health = "tcp:5432"     # tcp: http: cmd: log: file:
      after = ["other"] restart = 3 every = "2s" timeout = "30s"
    }

    production "workers" {                       # agent units
      houses = ["qwen4", "muse"]                 # first choice first
      units = 3 after = ["db"]
      brief = "Write ${unit}.md about topic ${index}."
      done = "file:${unit}.md"                   # or cmd:...; without it, `h1 done`
      stall = "10m" budget = 60000 respawn = 20   # default 20 with done, else 2
    }

The brief is passed as the last argument of the house's command, followed by the
unit's post, the done condition and the tools found on this host.

## What happens to a unit

| Seen | Then |
|---|---|
| done check passes | stopped, counted done |
| process left, or killed | KIA, replaced (up to `respawn`) |
| screen says nothing new for `stall` | KIA, replaced. Spinners and clocks do not count |
| died on start, or `fail` text on a still screen | the house rests, next house in the ladder |
| half of `budget` | the house's `compact` command is typed |
| all of `budget` | KIA, replaced |

No agent spawns until every service is healthy.

## Limits

- A `file:` check only proves the file exists. Agents are told the condition, so
  use `cmd:` when the content matters.
- Health is pi's session size. Providers that report no usage are estimated from
  the message text, which leaves out the system prompt and tools.
- Built and run on Linux only; macOS and Windows are untried. `h1 mem` needs /proc.
