//! Applies the decisions. Nothing outside this module deletes anything.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use serde::Serialize;

use crate::classify::{Protection, Status};
use crate::discover::Repo;
use crate::scan::{self, Options, Worktree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    DryRun,
    Apply,
}

impl Mode {
    pub fn from_apply(apply: bool) -> Self {
        if apply { Self::Apply } else { Self::DryRun }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    WouldRemove,
    Removed,
    Skipped,
    Failed,
}

/// What happened to one path.
#[derive(Debug)]
pub struct Item {
    pub action: Action,
    pub path: PathBuf,
    /// Branch or commit of the worktree.
    pub branch: String,
    pub status: Status,
    pub bytes: u64,
    /// Why it was skipped, why it failed or what else goes with it.
    pub detail: Option<String>,
}

#[derive(Debug)]
pub struct Outcome {
    pub applied: bool,
    pub items: Vec<Item>,
    /// Problems that belong to a repository, not to one of the items.
    pub errors: Vec<String>,
}

impl Outcome {
    fn new(mode: Mode) -> Self {
        Self {
            applied: mode == Mode::Apply,
            items: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub fn failed(&self) -> bool {
        !self.errors.is_empty() || self.items.iter().any(|item| item.action == Action::Failed)
    }
}

fn item(worktree: &Worktree, action: Action, detail: Option<String>) -> Item {
    Item {
        action,
        path: worktree.path().to_path_buf(),
        branch: worktree.label(),
        status: worktree.status,
        bytes: worktree.bytes,
        detail,
    }
}

/// Removes the worktrees that have a reason to go and nothing protecting them.
/// `force` lifts the protections that yield to it, never the reason: an active
/// worktree is safe even with `force`.
pub fn prune(
    repos: &[Repo],
    worktrees: &[Worktree],
    options: &Options,
    mode: Mode,
    force: bool,
) -> Outcome {
    let mut outcome = Outcome::new(mode);
    for worktree in worktrees.iter().filter(|w| w.reason.is_some()) {
        let result = if let Some(why) = blockers(&worktree.protections, force) {
            item(worktree, Action::Skipped, Some(why))
        } else if mode == Mode::DryRun {
            item(worktree, Action::WouldRemove, ignored_note(worktree))
        } else {
            match remove(worktree, options, force) {
                Ok(None) => item(worktree, Action::Removed, ignored_note(worktree)),
                Ok(Some(why)) => item(worktree, Action::Skipped, Some(why)),
                Err(error) => item(worktree, Action::Failed, Some(format!("{error:#}"))),
            }
        };
        outcome.items.push(result);
    }

    for repo in repos {
        let mut action = Action::WouldRemove;
        if mode == Mode::Apply {
            action = Action::Removed;
            if let Err(error) = repo.git().bytes(&["worktree", "prune"]) {
                outcome
                    .errors
                    .push(format!("{}: {error:#}", repo.common_dir.display()));
                action = Action::Failed;
            }
        }
        let missing = worktrees
            .iter()
            .filter(|w| w.repo == *repo && w.status == Status::Missing);
        for worktree in missing {
            let note = "directory already gone, only git metadata left".to_owned();
            outcome.items.push(item(worktree, action, Some(note)));
        }
    }
    outcome
}

/// Removes one worktree, or returns why it must stay after all.
fn remove(worktree: &Worktree, options: &Options, force: bool) -> Result<Option<String>> {
    let mut protections = scan::recheck(worktree, options)?;
    if let Some(why) = blockers(&protections, force) {
        return Ok(Some(format!("changed since the scan: {why}")));
    }
    protections.extend(worktree.protections.iter().cloned());

    let mut args: Vec<OsString> = vec!["worktree".into(), "remove".into()];
    // Without --force git runs its own check for uncommitted work, so pass it
    // only when there is a protection to override. Locks need it twice.
    if !protections.is_empty() {
        args.push("--force".into());
    }
    if protections
        .iter()
        .any(|protection| matches!(protection, Protection::Locked(_)))
    {
        args.push("--force".into());
    }
    args.push("--".into());
    args.push(worktree.path().into());
    worktree.repo.git().bytes(&args)?;
    Ok(None)
}

/// The protections that apply, as text, or `None` when removal may go ahead.
fn blockers(protections: &[Protection], force: bool) -> Option<String> {
    let blocking: Vec<String> = protections
        .iter()
        .filter(|protection| !(force && protection.yields_to_force()))
        .map(ToString::to_string)
        .collect();
    (!blocking.is_empty()).then(|| blocking.join(", "))
}

/// Git deletes ignored files without asking, so name the ones that are not
/// build caches.
fn ignored_note(worktree: &Worktree) -> Option<String> {
    const SHOWN: usize = 3;
    let ignored = &worktree.ignored;
    if ignored.is_empty() {
        return None;
    }
    let mut names: Vec<String> = ignored
        .iter()
        .take(SHOWN)
        .map(|path| path.display().to_string())
        .collect();
    if ignored.len() > SHOWN {
        names.push(format!("{} more", ignored.len() - SHOWN));
    }
    Some(format!("ignored files go too: {}", names.join(", ")))
}

/// Deletes the build caches of idle worktrees and leaves everything else.
pub fn clean_caches(worktrees: &[Worktree], options: &Options, mode: Mode) -> Outcome {
    let mut outcome = Outcome::new(mode);
    let targets = worktrees
        .iter()
        .filter(|worktree| worktree.has_cleanable_caches(options.days));
    for worktree in targets {
        let still_safe = match mode {
            Mode::DryRun => Ok(worktree.caches.clone()),
            Mode::Apply => scan::recheck_caches(worktree, options),
        };
        for cache in &worktree.caches {
            let (action, detail) = match &still_safe {
                Err(error) => (Action::Skipped, Some(format!("{error:#}"))),
                Ok(safe) if !safe.contains(cache) => (
                    Action::Skipped,
                    Some("no longer fully ignored by git".to_owned()),
                ),
                Ok(_) if mode == Mode::DryRun => (Action::WouldRemove, None),
                // Does not follow symlinks.
                Ok(_) => match fs::remove_dir_all(&cache.path) {
                    Ok(()) => (Action::Removed, None),
                    Err(error) => (Action::Failed, Some(error.to_string())),
                },
            };
            outcome.items.push(Item {
                path: cache.path.clone(),
                bytes: cache.bytes,
                ..item(worktree, action, detail)
            });
        }
    }
    outcome
}
