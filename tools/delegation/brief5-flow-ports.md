You are a careful Rust test engineer. Workspace: /home/shin/Projects/h1. ONE new file, ONE test.

YOU MAY CREATE ONLY: /home/shin/Projects/h1/crates/h1/tests/flow_ports.rs . Edit nothing else (not crates/*/src, not Cargo.toml, no git). Other helpers work in other files at the same time; do NOT import from or depend on any other test file: write your own small helpers.

ISOLATION IS MANDATORY: every child process runs with a fresh temp dir for H1_DIR and for H1_CONFIG_DIR, and env_remove for H1_STORE, H1_SOCKET, H1_NAME. Never touch real ~/.config, ~/.pi or real h1 state. Use `tempfile` (already a dev-dependency). Drop every TcpListener you open before the test ends. #![cfg(unix)] at the top.

WHAT THE COMMANDS DO (verified, read crates/h1/src/portcmd.rs if unsure; run target/debug/h1 ports --help after `cargo build -p h1`)
- `h1 ports alloc --run RUN --range LOW-HIGH` picks the lowest port in the range that is not claimed by ANY run and has no listener, records the claim in the registry (H1_DIR) for RUN, and prints ONLY the port number on stdout (exit 0). If the range is full it prints nothing on stdout, a message on stderr, and exits 1.
- `h1 ports check PORT` exits 0 and prints "port N: free" when nothing listens and no run claimed it; exits 1 and prints who holds it otherwise (a listener line with its pid, and/or "claimed by run X").
- `h1 ports` (list) prints a table with PORT PID COMMAND RUN.
- `h1 resources [--run RUN]` lists registry records (kind port value N run=RUN ...). `h1 release --run RUN` frees that run's records only.

THE TEST, name `two_runs_share_a_port_range_without_collisions`. Steps (assert after each, message names the step). Use the range 46000-46009 (ten ports):
 1. Run A allocates 3 ports, run B allocates 3 ports (six `h1 ports alloc` calls, alternating A, B, A, B, A, B). Every printed value parses as u16, lies in the range, and all six are DISTINCT.
 2. Open a real std::net::TcpListener on 127.0.0.1 on a port in the range that is NOT one of the six (find one by trying ports 46000..=46009 not in the set; if none is free, widen to 46000-46019 for the whole test). Allocate again for run A: the result is never that listener's port and not one of the six.
 3. `h1 ports check <listener port>` exits 1 and its output contains this test process id (std::process::id()). (Linux only: wrap this single assertion in `#[cfg(target_os = "linux")]`.)
 4. `h1 ports` (list) output contains each of the six claimed ports and both run names "A"-style names you chose (use names like "flow-run-a" / "flow-run-b").
 5. `h1 ports check <one of A's ports>` exits 1 and mentions "flow-run-a".
 6. `h1 release --run flow-run-a` exits 0. Then `h1 resources` still lists B's three ports and none of A's; `h1 ports check <one of A's former ports>` exits 0 ("free"); a new allocation for run B can now return one of A's former ports (assert only that it succeeds and is not one of B's current ports).
 7. Drop the listener. `h1 release --run flow-run-b` exits 0 and `h1 resources` prints "no resources" (or an empty listing).
 8. A full range: allocate with `--range <p>-<p>` (a single free port p) twice for run flow-run-c: the first prints p, the second exits 1 with EMPTY stdout. Then release run flow-run-c.
Finish with a final assertion that `h1 resources` is empty.

HELPERS TO WRITE (small): struct Sandbox { h1_dir, cfg: TempDir }; fn h1(&Sandbox, args: &[&str]) -> (bool /*success*/, String /*stdout*/, String /*stderr*/), using env!("CARGO_BIN_EXE_h1"). Look at crates/h1/tests/resources_registry.rs for the existing style.

VERIFY from /home/shin/Projects/h1: `cargo test -p h1 --test flow_ports` passes 3 times in a row (it must not depend on any port outside the 46000-46019 range being free). `cargo clippy -p h1 --test flow_ports -- -D warnings` clean (skip if clippy missing). If a step fails because of a real tool bug, do NOT weaken the assertion and do NOT touch production code: keep it failing, mark the test `#[ignore = "bug: <one line>"]` only if you are sure it is the tool's fault, and report command, input, expected, actual.

FINAL REPORT: the three run results, any step that needed a change from this brief, and what you cleaned up.
