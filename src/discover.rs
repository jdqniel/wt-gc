//! Finds the repositories to scan.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::disk::DEFAULT_CACHE_DIRS;
use crate::git::{Git, WorktreeEntry, parse_worktree_list, path_from_bytes};

/// A repository, identified by the directory all its worktrees share.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Repo {
    pub common_dir: PathBuf,
}

/// The worktrees of a repository. The main one is kept apart so that no code
/// path can treat it as a candidate.
#[derive(Debug)]
pub struct Checkouts {
    pub main: PathBuf,
    pub linked: Vec<WorktreeEntry>,
}

impl Repo {
    pub fn git(&self) -> Git {
        Git::in_repo(&self.common_dir)
    }

    pub fn checkouts(&self) -> Result<Checkouts> {
        let raw = self
            .git()
            .bytes(&["worktree", "list", "--porcelain", "-z"])?;
        let mut entries = parse_worktree_list(&raw).into_iter();
        let main = entries
            .next()
            .context("git reported no main worktree")?
            .path;
        Ok(Checkouts {
            main,
            linked: entries.collect(),
        })
    }
}

/// The repository that contains `dir`.
pub fn repo_at(dir: &Path) -> Result<Repo> {
    let raw = Git::in_dir(dir)
        .bytes(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .map_err(|_| {
            anyhow!(
                "{} is not inside a git repository (use --root <DIR> to scan several)",
                dir.display()
            )
        })?;
    let path = path_from_bytes(raw.strip_suffix(b"\n").unwrap_or(&raw));
    let common_dir = path
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", path.display()))?;
    Ok(Repo { common_dir })
}

/// Every repository found under `roots`, without duplicates. A directory full
/// of linked worktrees resolves to the repositories they belong to.
pub fn repos_under(roots: &[PathBuf], max_depth: usize) -> Result<Vec<Repo>> {
    let mut repos = BTreeSet::new();
    for root in roots {
        let root = root
            .canonicalize()
            .with_context(|| format!("cannot open --root {}", root.display()))?;
        if !root.is_dir() {
            bail!("--root {} is not a directory", root.display());
        }
        walk(&root, max_depth, &mut repos);
    }
    Ok(repos.into_iter().collect())
}

fn walk(dir: &Path, depth: usize, repos: &mut BTreeSet<Repo>) {
    if dir.join(".git").exists() || is_bare_repo(dir) {
        match repo_at(dir) {
            Ok(repo) => {
                repos.insert(repo);
            }
            Err(_) => eprintln!("warning: skipping unreadable repository {}", dir.display()),
        }
        return;
    }
    if depth == 0 {
        return;
    }
    // Unreadable directories are common under a home directory; pass over them.
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let is_cache = DEFAULT_CACHE_DIRS
            .iter()
            .any(|name| entry.file_name() == *name);
        if is_dir && !is_cache {
            walk(&entry.path(), depth - 1, repos);
        }
    }
}

fn is_bare_repo(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}
