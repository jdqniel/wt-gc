# wt-gc

[![CI](https://github.com/jdqniel/wt-gc/actions/workflows/ci.yml/badge.svg)](https://github.com/jdqniel/wt-gc/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A garbage collector for the git worktrees that AI coding agents leave behind.

Claude Code, Codex, Cursor and similar tools give each task its own
`git worktree`. Each one then builds its own `target/`, `node_modules/` or
`.venv/`. The branch gets merged, the worktree stays, and a few weeks later
dozens of them hold gigabytes of duplicated build output.

`wt-gc` finds them, tells you which ones are finished, and removes those
without touching work you have not saved.

## Install

```sh
cargo install --git https://github.com/jdqniel/wt-gc
```

Needs Rust 1.85+ and git 2.36+. Tested on Linux and macOS.

## Use

See what is there:

```console
$ wt-gc
~/code/shop
  STATUS  AGE  BRANCH                   SIZE     CACHES  PATH                                        NOTES
  merged   6d  agent/fix-login     225.0 MiB  225.0 MiB  ~/code/shop/.claude/worktrees/fix-login
  gone     9d  agent/cart-totals    97.0 MiB   97.0 MiB  ~/code/shop/.claude/worktrees/cart-totals
  stale   41d  agent/try-redis      63.0 MiB   63.0 MiB  ~/code/shop/.claude/worktrees/try-redis
  dirty   33d  agent/search-index  128.0 MiB  128.0 MiB  ~/code/shop/.claude/worktrees/search-index  1 uncommitted change
  active   3h  agent/checkout-v2    76.0 MiB   76.0 MiB  ~/code/shop/.claude/worktrees/checkout-v2

Reclaimable: 385.0 MiB in 3 worktrees (wt-gc prune)
       plus: 128.0 MiB of build caches in worktrees that stay (wt-gc clean-caches)
```

Preview the removal, then do it:

```console
$ wt-gc prune
  would remove  gone     97.0 MiB  agent/cart-totals   ~/code/shop/.claude/worktrees/cart-totals
  would remove  merged  225.0 MiB  agent/fix-login     ~/code/shop/.claude/worktrees/fix-login     ignored files go too: .env
  skipped       dirty   128.0 MiB  agent/search-index  ~/code/shop/.claude/worktrees/search-index  1 uncommitted change
  would remove  stale    63.0 MiB  agent/try-redis     ~/code/shop/.claude/worktrees/try-redis

Dry run: 3 worktrees, 385.0 MiB. Repeat with --apply to delete.

$ wt-gc prune --apply
```

More:

```sh
wt-gc clean-caches --apply       # delete build caches in stale worktrees, keep the worktrees
wt-gc --root ~/code              # every repository under a directory
wt-gc --days 30                  # stale after 30 days instead of 14
wt-gc --base develop             # measure "merged" against another branch
wt-gc --cache-dir build          # treat build/ as a cache too
wt-gc --json | jq '.worktrees[] | select(.prunable) | .path'
```

The exit code is 0 on success, 1 if anything failed and 2 for invalid arguments.

## Statuses

| Status | Meaning | `prune --apply` |
| --- | --- | --- |
| `merged` | The branch's work is in the default branch, by merge, rebase or squash | removes |
| `gone` | The upstream branch was deleted | removes |
| `stale` | No commits or file changes for `--days` days | removes |
| `missing` | The directory is already gone | clears git's metadata |
| `dirty` | Holds work that could be lost: uncommitted changes, a half-done rebase or merge, detached commits on no branch, or another repository inside | keeps |
| `locked` | Locked with `git worktree lock` | keeps |
| `active` | None of the above | keeps |

`wt-gc` never fetches. Run `git fetch --prune` first so that `merged` and
`gone` reflect the remote.

A new branch with no commits of its own counts as `active`, not `merged`: an
agent may be about to start working there.

## Safety

- **Dry run by default.** Only `--apply` deletes.
- **Branches are never deleted.** To get a removed worktree back, run
  `git worktree add <path> <branch>`.
- **`--force` is limited.** It includes `dirty` and `locked` worktrees only if
  they are also merged, gone or stale, and it does lose their uncommitted work.
  `active` worktrees are never removed.
- **Some worktrees are always kept:** the main one, the one you are in, any that
  contains another worktree, and any that git cannot read.
- **State is checked twice.** Each worktree is inspected again right before it is
  removed, and git's own check for uncommitted changes stays on.
- **A cache must be ignored by git.** A `dist/` with tracked or untracked files
  in it is left alone, whatever its name.

Know before you run it:

- Removing a worktree also deletes its ignored files, such as `.env`. The dry
  run names the ones that are not build caches.
- `wt-gc` cannot tell whether a process is running in a worktree. Check the
  dry run if agents are working at the same time.
- Sizes count hard links once per worktree. With package managers that link or
  clone files from a shared store, the space actually freed can be smaller.

## How it works

```text
discover ──▶ scan ──▶ classify ──▶ gc ──▶ report
 repos      facts     decision    delete   table / JSON
```

- `discover` reads `git worktree list --porcelain` and sets the main worktree apart.
- `scan` inspects worktrees and walks their files in parallel with
  [rayon](https://github.com/rayon-rs/rayon).
- `classify` is a pure function from facts to a decision.
- `gc` is the only module that deletes anything.

Squash merges are detected by comparing patch ids: the whole branch is written
as one unreferenced commit and looked up with `git cherry`. `git gc` cleans up
that object later.

## Development

```sh
make check   # format, clippy, tests
```

The integration tests build real repositories and worktrees in temporary
directories. [AGENTS.md](AGENTS.md) has the architecture and the safety rules
for contributors, human or not.

## License

[MIT](LICENSE)
