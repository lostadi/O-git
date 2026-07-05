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

The goal is **minimum ceremony**. Run `./ogit help` for the common command list
or `./ogit <command> --help` for command-specific options.

```sh
# from the repository root, use the local launcher
./ogit info
./ogit understand
./ogit u

# machine-readable orientation report for scripts
./ogit info --json

# optional cap when a tree is too large for a quick language count
./ogit info --max-files 1000

# just capture the current state (intent auto-derived from last commit)
./ogit snapshot

# or with explicit label when you want one
./ogit snapshot --intent "ablation wave 3"

# typical with specific files
./ogit snapshot --input configs/wave3.yaml --output results/metrics.json

./ogit show
./ogit fsck
```

If installed on your `PATH`, use `ogit info` instead of `./ogit info`.

Run a command and automatically snapshot the result (intent defaults to the command):

```sh
./ogit run -- python train.py --config configs/wave3.yaml
```

This records the exact command, its exit code, git state, environment, and hashes of declared inputs/outputs.

`run` records the child command and exit code. It still writes a Git graph blob
if the child command fails, then exits with the same non-zero code.

`info`, `inspect`, and `u` are aliases for `understand`. They are read-only.
They scan the current repo or directory, skip common cache/build folders, and
print the information O-git can use: Git state, language mix, project
manifests, O-lang `# ogit:` declarations, saved receipts, visible graph
artifacts, and useful next commands.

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
