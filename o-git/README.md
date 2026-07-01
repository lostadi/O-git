# O-git Rust Frontend

This Rust CLI is the high-level capture frontend for `git O-git`.

It does not maintain its own snapshot store. Git owns persistence:

- graph payloads are Git blob objects
- the current graph tip is `refs/graphs/main`
- reads and writes go through the C builtin `git O-git`

The Rust side only captures richer project context and serializes it as TOML
before piping it to:

```sh
git O-git snapshot --stdin
```

## Build

```sh
cargo build
```

By default, the binary looks for the adjacent Git build wrapper at
`../bin-wrappers/git` from this checkout. Override it with:

```sh
OGIT_GIT=/path/to/git target/debug/O-git snapshot ...
```

## Usage

The goal is **minimum ceremony**. Run `O-git <command> --help` for the complete list of options with descriptions.

```sh
# just capture the current state (intent auto-derived from last commit)
O-git snapshot

# or with explicit label when you want one
O-git snapshot --intent "ablation wave 3"

# typical with specific files
O-git snapshot --input configs/wave3.yaml --output results/metrics.json

O-git show
O-git fsck
```

Run a command and automatically snapshot the result (intent defaults to the command):

```sh
O-git run -- python train.py --config configs/wave3.yaml
```

This records the exact command, its exit code, git state, environment, and hashes of declared inputs/outputs.

`run` records the child command and exit code. It still writes a Git graph blob
if the child command fails, then exits with the same non-zero code.

## Current Model

Each rich TOML snapshot records:

- Git commit, dirty state, status hash, and diff hash.
- Local environment basics, including `flake.lock`, `Cargo.lock`, Python path,
  Python version, shell, OS, and architecture when available.
- Input and output artifacts as path, kind, size, and deterministic SHA-256.
- Parent graph object ID, forming a chain through `refs/graphs/main`.
- A `graph.this_snapshot` SHA-256 over the canonical TOML body with that field
  cleared, separate from the Git blob object ID.

Git dirtiness checks ignore `.o-git/` and `O-git.lock` so local tool metadata
does not affect graph snapshots.
