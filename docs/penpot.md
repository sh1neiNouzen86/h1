# H1 Penpot integration design (1 page)

Goal: better-than-MCP Penpot access for agents, live-editing visible in the editor.

## Shape

- New crate `crates/h1-penpot` (lib, <200 lines per module) speaking Penpot's RPC API:
  `POST <base>/api/rpc/command/<name>` with header `x-token: <access-token>` and
  JSON body `{}` (endpoints: `get-self`, `get-projects`, `get-project-files`,
  `get-file`, `update-file`, `get-file-thumbnail`/export via `export-...` where present).
- New `h1 penpot <verb>` subcommand (crates/h1): whoami, projects, files, file,
  page/board/shape add|update|delete (JSON in on stdin, narrow JSON out),
  export png|svg <file> <board> [--scale N], open <file>.
- `--node` routes through the mesh like other h1 verbs; the token is attached by the
  node's H1 daemon from its store. Token NEVER appears in agent env, argv, logs,
  transcripts, or commits. Store path: H1 store key `penpot/token` (manager places it).

## Live editing

All mutations go through `update-file`, which is what open editors poll; editors
therefore update live. Verified: mock server + CLI round-trip. Unverified against
the real server until a token exists (see NEEDS).

## Penpot deployment (Bourbon k8s)

Manifests under ~/Projects/proxy-shootout/deploy/penpot/: frontend, backend,
exporter, postgres, valkey, PVCs, Secret by name only. dev quota is FULL: validate
with `kubectl apply --dry-run=server` only; real apply is a NEEDS to the manager.

## Agent injection

`h1` adds a 10-line Penpot usage note to the generated agent environment behind
`H1_PENPOT_NOTE=0|1` (default on when a token is present in the store), so it is
trivially off.

## NEEDS (from Kyle/manager)

a) access token placed via H1 store; b) quota + apply of manifests; c) tailnet/Gatehouse exposure.