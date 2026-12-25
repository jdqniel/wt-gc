//! Gathers the facts about every linked worktree of a repository.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;

use crate::classify::{self, Facts, Protection, Reason, Status};
use crate::discover::{Checkouts, Repo};
use crate::disk::{self, CacheDir};
use crate::git::{Git, WorkingTree, WorktreeEntry, path_from_bytes};

const DAY: u64 = 24 * 60 * 60;

#[derive(Debug, Clone)]
pub struct Options {
    /// Idle days after which a worktree is stale.
    pub days: u64,
    /// Overrides default-branch detection.
    pub base: Option<String>,
    pub cache_dirs: BTreeSet<OsString>,
    /// Canonical current directory; its worktree is never removed.
    pub cwd: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Worktree {
    pub repo: Repo,
    /// Path of the repository's main worktree.
    pub main: PathBuf,
    pub entry: WorktreeEntry,
    pub status: Status,
    /// Why it can go, even when a protection currently forbids it.
    pub reason: Option<Reason>,
    pub protections: Vec<Protection>,
    pub last_activity: Option<SystemTime>,
    /// Time since `last_activity`.
    pub idle: Duration,
    pub bytes: u64,
    /// Build caches that are safe to delete.
    pub caches: Vec<CacheDir>,
    /// Ignored paths that are not caches, such as `.env`. Removal deletes them.
    pub ignored: Vec<PathBuf>,
}

impl Worktree {
    pub fn path(&self) -> &Path {
        &self.entry.path
    }

    /// Branch name, or the abbreviated commit when HEAD is detached.
    pub fn label(&self) -> String {
        match (&self.entry.branch, &self.entry.head) {
            (Some(branch), _) => short_branch(branch).to_owned(),
            (None, Some(head)) => format!("({})", &head[..head.len().min(8)]),
            (None, None) => "(no commits)".to_owned(),
        }
    }

    pub fn cache_bytes(&self) -> u64 {
        self.caches.iter().map(|cache| cache.bytes).sum()
    }

    /// Whether a plain `prune` would remove it.
    pub fn is_prunable(&self) -> bool {
        self.reason.is_some() && self.protections.is_empty()
    }

    /// Whether `clean-caches` covers it. Uncommitted changes do not matter
    /// because only ignored files are deleted.
    pub fn has_cleanable_caches(&self, days: u64) -> bool {
        !self.caches.is_empty()
            && self.idle.as_secs() / DAY >= days
            && !self.protections.iter().any(|protection| {
                matches!(
                    protection,
                    Protection::Locked(_) | Protection::Current | Protection::Unreadable(_)
                )
            })
    }
}

pub fn short_branch(full: &str) -> &str {
    full.strip_prefix("refs/heads/").unwrap_or(full)
}

/// Inspects every linked worktree of `repo`, in parallel.
pub fn scan_repo(repo: &Repo, options: &Options) -> Result<Vec<Worktree>> {
    let checkouts = repo.checkouts()?;
    if checkouts.linked.is_empty() {
        return Ok(Vec::new());
    }
    let context = RepoContext::load(repo, options)?;
    Ok(checkouts
        .linked
        .par_iter()
        .map(|entry| scan_worktree(repo, &checkouts, entry, &context, options))
        .collect())
}

/// Facts shared by all the worktrees of a repository.
struct RepoContext {
    bases: Vec<Base>,
    /// Full names of the local branches whose upstream was deleted.
    gone: HashSet<String>,
}

struct Base {
    /// Full ref name, or the user's `--base` as typed.
    name: String,
    commit: String,
}

impl RepoContext {
    fn load(repo: &Repo, options: &Options) -> Result<Self> {
        let git = repo.git();
        let refs = git.text(&[
            "for-each-ref",
            "--format=%(refname) %(upstream:track,nobracket)",
            "refs/heads",
        ])?;
        let gone = refs
            .lines()
            .filter_map(|line| line.strip_suffix(" gone"))
            .map(str::to_owned)
            .collect();
        Ok(Self {
            bases: find_bases(&git, options.base.as_deref())?,
            gone,
        })
    }

    /// Whether `branch` is itself the default branch.
    fn is_base(&self, branch: &str) -> bool {
        self.bases
            .iter()
            .any(|base| base.name == branch || base.name == short_branch(branch))
    }
}

/// The refs that "merged" is measured against: the local and the remote copy
/// of the default branch, since either can be ahead.
fn find_bases(git: &Git, requested: Option<&str>) -> Result<Vec<Base>> {
    let resolve = |name: &str| {
        let spec = format!("{name}^{{commit}}");
        git.text(&["rev-parse", "--verify", "--quiet", &spec])
            .ok()
            .map(|commit| Base {
                name: name.to_owned(),
                commit,
            })
    };
    if let Some(name) = requested {
        ensure!(!name.starts_with('-'), "invalid --base {name}");
        let base = resolve(name).with_context(|| format!("--base {name} is not a commit"))?;
        return Ok(vec![base]);
    }
    let both = |branch: &str| -> Vec<Base> {
        ["refs/heads/", "refs/remotes/origin/"]
            .iter()
            .filter_map(|prefix| resolve(&format!("{prefix}{branch}")))
            .collect()
    };
    let origin_head = git
        .text(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
        .ok();
    let declared = origin_head
        .as_deref()
        .and_then(|name| name.strip_prefix("refs/remotes/origin/"));
    Ok(declared
        .into_iter()
        .chain(["main", "master", "trunk"])
        .map(both)
        .find(|bases| !bases.is_empty())
        .unwrap_or_default())
}

fn scan_worktree(
    repo: &Repo,
    checkouts: &Checkouts,
    entry: &WorktreeEntry,
    context: &RepoContext,
    options: &Options,
) -> Worktree {
    let mut worktree = Worktree {
        repo: repo.clone(),
        main: checkouts.main.clone(),
        entry: entry.clone(),
        status: Status::Missing,
        reason: None,
        protections: Vec::new(),
        last_activity: None,
        idle: Duration::ZERO,
        bytes: 0,
        caches: Vec::new(),
        ignored: Vec::new(),
    };
    let path = &entry.path;
    // An unreadable path is not a missing one: only trust a definite "no".
    if matches!(path.try_exists(), Ok(false)) {
        worktree
            .protections
            .extend(entry.locked.clone().map(Protection::Locked));
        worktree.status = classify::status(true, None, &worktree.protections);
        return worktree;
    }

    let others: HashSet<PathBuf> = checkouts
        .linked
        .iter()
        .map(|other| &other.path)
        .chain([&checkouts.main])
        .filter(|other| *other != path)
        .cloned()
        .collect();
    let usage = disk::measure(path, &options.cache_dirs, &others);
    worktree.bytes = usage.bytes;

    let git = Git::in_dir(path);
    let (protections, state) = protections(repo, checkouts, entry, options);
    worktree.protections = protections;
    if let Some(nested) = &usage.nested_repo {
        let relative = nested.strip_prefix(path).unwrap_or(nested);
        worktree
            .protections
            .push(Protection::NestedRepo(relative.display().to_string()));
    }

    let mut facts = Facts::default();
    if let Some(state) = state {
        worktree.last_activity = [
            usage.newest,
            commit_time(&git),
            modified(&state.admin_dir.join("logs/HEAD")),
        ]
        .into_iter()
        .max()
        .flatten();
        worktree.idle = worktree
            .last_activity
            .and_then(|time| SystemTime::now().duration_since(time).ok())
            .unwrap_or_default();
        worktree.caches = rebuildable(&git, path, &state.tree, usage.caches);
        worktree.ignored = state.tree.ignored;
        worktree
            .ignored
            .retain(|ignored| !ignored.iter().any(|part| options.cache_dirs.contains(part)));
        facts = Facts {
            missing: false,
            merged: is_merged(&git, entry, context),
            upstream_gone: entry
                .branch
                .as_ref()
                .is_some_and(|branch| context.gone.contains(branch)),
            idle_days: worktree.idle.as_secs() / DAY,
        };
    }
    worktree.reason = classify::reason(facts, options.days);
    worktree.status = classify::status(false, worktree.reason, &worktree.protections);
    worktree
}

/// What git knows about a readable worktree.
struct State {
    tree: WorkingTree,
    /// The worktree's private directory, `<repo>/.git/worktrees/<id>`.
    admin_dir: PathBuf,
}

/// Everything that forbids removing the worktree right now. The state is
/// missing when git could not read it, which is itself a protection.
fn protections(
    repo: &Repo,
    checkouts: &Checkouts,
    entry: &WorktreeEntry,
    options: &Options,
) -> (Vec<Protection>, Option<State>) {
    let path = &entry.path;
    let mut found = Vec::new();
    if let Some(why) = &entry.locked {
        found.push(Protection::Locked(why.clone()));
    }
    if options.cwd.starts_with(path) {
        found.push(Protection::Current);
    }
    let holds_another = checkouts
        .linked
        .iter()
        .map(|other| &other.path)
        .chain([&checkouts.main])
        .any(|other| other != path && other.starts_with(path));
    if holds_another {
        found.push(Protection::ContainsWorktree);
    }

    let git = Git::in_dir(path);
    let state = match read_state(&git, repo, path) {
        Ok(state) => state,
        Err(error) => {
            let why = format!("{error:#}");
            let first_line = why.lines().next().unwrap_or_default().to_owned();
            found.push(Protection::Unreadable(first_line));
            return (found, None);
        }
    };
    if state.tree.changes() > 0 {
        found.push(Protection::Uncommitted(state.tree.changes()));
    }
    if let Some(operation) = operation_in_progress(&state.admin_dir) {
        found.push(Protection::InProgress(operation));
    }
    if let (None, Some(head)) = (&entry.branch, &entry.head) {
        if !is_reachable(&git, head) {
            found.push(Protection::UnreachableCommits);
        }
    }
    (found, Some(state))
}

fn read_state(git: &Git, repo: &Repo, path: &Path) -> Result<State> {
    let raw = git.bytes(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--absolute-git-dir",
    ])?;
    let lines: Vec<PathBuf> = raw
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(path_from_bytes)
        .collect();
    let [top, common, admin_dir] = lines.as_slice() else {
        bail!("unexpected output from git rev-parse");
    };
    // If the `.git` file is gone, git silently answers for the repository
    // around the worktree. Never act on that answer.
    ensure!(
        top.canonicalize()? == path.canonicalize()? && common.canonicalize()? == repo.common_dir,
        "its .git link is broken"
    );
    Ok(State {
        tree: WorkingTree::read(git)?,
        admin_dir: admin_dir.clone(),
    })
}

fn operation_in_progress(admin_dir: &Path) -> Option<&'static str> {
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .find(|(marker, _)| admin_dir.join(marker).exists())
    .map(|(_, name)| name)
}

/// Whether a branch or tag still leads to `commit`.
fn is_reachable(git: &Git, commit: &str) -> bool {
    git.text(&[
        "for-each-ref",
        "--count=1",
        "--contains",
        commit,
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ])
    .is_ok_and(|refs| !refs.is_empty())
}

fn commit_time(git: &Git) -> Option<SystemTime> {
    let seconds = git
        .text(&["log", "-1", "--no-show-signature", "--format=%ct", "HEAD"])
        .ok()?
        .parse()
        .ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// Whether the work done in this worktree already landed on the default
/// branch through a merge, rebase or squash. Any doubt means "no".
fn is_merged(git: &Git, entry: &WorktreeEntry, context: &RepoContext) -> bool {
    let Some(head) = &entry.head else {
        return false;
    };
    if entry
        .branch
        .as_ref()
        .is_some_and(|branch| context.is_base(branch))
    {
        return false;
    }
    context.bases.iter().any(|base| {
        if git.succeeds(&["merge-base", "--is-ancestor", head, &base.commit]) {
            // A branch just created from the default branch is an ancestor of
            // it too, but an agent may be about to start working there.
            return has_own_commits(git, entry.branch.as_deref().unwrap_or("HEAD"));
        }
        all_patches_in(git, &base.commit, head) || squashed_into(git, &base.commit, head)
    })
}

/// Whether the reflog shows commits being made on `name`. Without a reflog
/// there is no evidence, so the answer is no.
fn has_own_commits(git: &Git, name: &str) -> bool {
    git.text(&[
        "log",
        "--walk-reflogs",
        "--no-show-signature",
        "--format=%gs",
        name,
        "--",
    ])
    .is_ok_and(|log| {
        log.lines().any(|line| {
            ["commit", "cherry-pick", "am:"]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        })
    })
}

/// Rebase merges: every commit has an equivalent patch in `base`.
fn all_patches_in(git: &Git, base: &str, head: &str) -> bool {
    git.text(&["cherry", base, head])
        .is_ok_and(|list| !list.is_empty() && list.lines().all(|line| line.starts_with('-')))
}

/// Squash merges: the whole branch as one patch has an equivalent in `base`.
///
/// This writes one unreferenced commit object, which `git gc` later drops.
fn squashed_into(git: &Git, base: &str, head: &str) -> bool {
    let squash = || -> Result<String> {
        let fork = git.text(&["merge-base", base, head])?;
        let tree = format!("{head}^{{tree}}");
        git.text(&[
            "commit-tree",
            &tree,
            "-p",
            &fork,
            "-m",
            "wt-gc squash probe",
        ])
    };
    squash().is_ok_and(|commit| all_patches_in(git, base, &commit))
}

/// Keeps the caches in which git tracks nothing and sees nothing untracked,
/// which means that every file inside is ignored.
fn rebuildable(git: &Git, root: &Path, tree: &WorkingTree, caches: Vec<CacheDir>) -> Vec<CacheDir> {
    if caches.is_empty() {
        return caches;
    }
    let Ok(index) = git.bytes(&["ls-files", "-z"]) else {
        return Vec::new();
    };
    let tracked_dirs: HashSet<PathBuf> = index
        .split(|&byte| byte == 0)
        .flat_map(|file| {
            path_from_bytes(file)
                .ancestors()
                .skip(1)
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .collect();
    caches
        .into_iter()
        .filter(|cache| {
            cache.path.strip_prefix(root).is_ok_and(|relative| {
                !tracked_dirs.contains(relative)
                    && !tree.untracked.iter().any(|untracked| {
                        untracked.starts_with(relative) || relative.starts_with(untracked)
                    })
            })
        })
        .collect()
}

/// Reads the protections again just before removal, because an agent may have
/// touched the worktree since the scan. Fails if HEAD moved in the meantime.
pub fn recheck(worktree: &Worktree, options: &Options) -> Result<Vec<Protection>> {
    let checkouts = worktree.repo.checkouts()?;
    let entry = current_entry(worktree, &checkouts)?;
    Ok(protections(&worktree.repo, &checkouts, entry, options).0)
}

/// Returns the caches from the scan that are still safe to delete.
pub fn recheck_caches(worktree: &Worktree, options: &Options) -> Result<Vec<CacheDir>> {
    let checkouts = worktree.repo.checkouts()?;
    let entry = current_entry(worktree, &checkouts)?;
    let (protections, state) = protections(&worktree.repo, &checkouts, entry, options);
    let state = state.context("the worktree can no longer be read")?;
    if protections
        .iter()
        .any(|protection| matches!(protection, Protection::Locked(_)))
    {
        bail!("the worktree was locked after the scan");
    }
    let git = Git::in_dir(worktree.path());
    Ok(rebuildable(
        &git,
        worktree.path(),
        &state.tree,
        worktree.caches.clone(),
    ))
}

fn current_entry<'a>(worktree: &Worktree, checkouts: &'a Checkouts) -> Result<&'a WorktreeEntry> {
    let entry = checkouts
        .linked
        .iter()
        .find(|entry| entry.path == worktree.entry.path)
        .context("the worktree is no longer registered")?;
    ensure!(
        entry.head == worktree.entry.head && entry.branch == worktree.entry.branch,
        "HEAD moved after the scan"
    );
    Ok(entry)
}
