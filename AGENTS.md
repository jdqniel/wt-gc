# wt-gc

Rust CLI that finds and removes leftover git worktrees. It deletes directories
on people's machines, so when a change trades safety for convenience, choose
safety.

## Commands

- `make check`: fmt, clippy with `-D warnings`, all tests. Must pass before every commit.
- `cargo test --test collection force`: one integration test file, filtered by name.
- `cargo run -- list --json`: read-only run against the current repository.

Never run `prune --apply` or `clean-caches --apply` on a real repository to try
a change. Write a test with `tests/common/mod.rs`, which builds a throwaway one.

## Architecture

| File | Role |
| --- | --- |
| `src/cli.rs` | clap definitions |
| `src/discover.rs` | finds repositories; separates the main worktree from linked ones |
| `src/scan.rs` | gathers facts per worktree, in parallel; rechecks them before deletion |
| `src/disk.rs` | parallel size walk; finds cache-named directories |
| `src/classify.rs` | pure decision: facts to `Status`, `Reason`, `Protection` |
| `src/gc.rs` | the only module that deletes |
| `src/report.rs` | table and JSON output |
| `src/git.rs` | the only module that spawns `git`; output parsers |

A worktree has a `Reason` to go (merged, gone, stale) and a list of
`Protection`s against it. It is removed only with a reason and no protection.
`Status` is just the label that summarizes both.

## Safety invariants

The integration tests cover these. Do not weaken a test to make a change pass.

1. Nothing is deleted without `--apply`.
2. The main worktree is never a candidate (`Checkouts::main` is a separate field).
3. `--force` lifts protections, never the need for a reason. An active worktree survives `--force`.
4. `Current`, `ContainsWorktree` and `Unreadable` do not yield to `--force`.
5. If git fails or the answer is unclear, the worktree is kept.
6. Protections are read again right before each removal.
7. `git worktree remove` gets `--force` only when a protection is being overridden, so git's own check stays active otherwise.
8. A cache is deleted only if git tracks nothing and sees nothing untracked in it. A matching name is not enough.
9. Branches are never deleted, and nothing uses the network.

## Conventions

- Git paths are bytes: use `-z` output and `path_from_bytes`, not `String`.
- Pass explicit flags to git where user config could change the output.
- Tests must not depend on the developer's git config; run git through the fixture.
- New dependencies need a reason a few lines of std cannot cover.
