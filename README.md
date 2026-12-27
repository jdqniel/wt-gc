# wt-gc

> **Archived. No longer maintained: the parts I use now live in my own private tooling.**

[![CI](https://github.com/jdqniel/wt-gc/actions/workflows/ci.yml/badge.svg)](https://github.com/jdqniel/wt-gc/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Garbage collector for `git worktree` checkouts left behind by coding agents. Finds merged, gone, and stale worktrees—plus gigabytes of duplicated `target/`, `node_modules/`, and `.venv/` caches—and cleans them safely.

```sh
cargo install --git https://github.com/jdqniel/wt-gc
```

Requires Rust 1.85+ and git 2.36+ (Linux & macOS).

## Usage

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

Dry-run first, then apply:

```console
$ wt-gc prune
  would remove  gone     97.0 MiB  agent/cart-totals   ~/code/shop/.claude/worktrees/cart-totals
  would remove  merged  225.0 MiB  agent/fix-login     ~/code/shop/.claude/worktrees/fix-login     ignored files go too: .env
  skipped       dirty   128.0 MiB  agent/search-index  ~/code/shop/.claude/worktrees/search-index  1 uncommitted change
  would remove  stale    63.0 MiB  agent/try-redis     ~/code/shop/.claude/worktrees/try-redis

Dry run: 3 worktrees, 385.0 MiB. Repeat with --apply to delete.

$ wt-gc prune --apply
```

```sh
wt-gc clean-caches --apply       # purge ignored build caches in stale worktrees, keep worktrees
wt-gc --root ~/code              # scan every repo under a directory
wt-gc --days 30 --base develop   # customize staleness threshold and base branch
wt-gc --cache-dir build          # add custom cache directory name
wt-gc --json | jq '.worktrees[] | select(.prunable) | .path'
```

## Statuses

| Status | Meaning | `prune --apply` |
| --- | --- | --- |
| `merged` | Branch is in default branch (merge, rebase, or squash via patch-id) | removes |
| `gone` | Upstream branch was deleted | removes |
| `stale` | No commits or file changes for `--days` (default 14) | removes |
| `missing` | Directory already gone | clears git metadata |
| `dirty` | Uncommitted changes, in-progress merge/rebase, detached commits, or nested repo | keeps |
| `locked` | Locked with `git worktree lock` | keeps |
| `active` | Active or brand-new branch with no commits yet | keeps |

## Safety

- **Dry-run by default.** Only `--apply` deletes; branches are never deleted (`git worktree add <path> <branch>` restores).
- **Scoped `--force`:** only overrides `dirty`/`locked` when the worktree is also `merged`, `gone`, or `stale`. Never touches `active`, main, current, or parent worktrees.
- **TOCTOU check:** re-verifies git state immediately before each removal.
- **Strict caches:** `clean-caches` only deletes directories fully ignored by git.
- **Caveats:** never runs `git fetch` (run `git fetch --prune` first); removing a worktree deletes ignored files like `.env` (listed in dry-run); cannot detect live processes inside a worktree.

## Architecture

```text
discover ──▶ scan (rayon) ──▶ classify (pure) ──▶ gc ──▶ report (table / JSON)
```

```sh
make check   # fmt, clippy, unit + real-repo integration tests
```

Invariants: [AGENTS.md](AGENTS.md). License: [MIT](LICENSE).
