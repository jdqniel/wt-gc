//! Decides what a worktree is and whether it may be collected.
//!
//! Everything here is pure: `scan` gathers the facts, this module judges them.

use std::fmt;

use serde::Serialize;

/// The single label shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Merged,
    Gone,
    Stale,
    /// The directory no longer exists; only git's metadata is left.
    Missing,
    Dirty,
    Locked,
    Active,
}

/// Why a worktree is no longer needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Merged,
    Gone,
    Stale,
}

/// Why a worktree must not be removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub enum Protection {
    /// wt-gc is running inside it.
    Current,
    /// Another registered worktree lives inside it.
    ContainsWorktree,
    /// Its state could not be read, so nothing about it is known to be safe.
    Unreadable(String),
    Locked(String),
    Uncommitted(usize),
    /// A rebase, merge or similar is half done.
    InProgress(&'static str),
    /// Detached HEAD whose commits are on no branch or tag.
    UnreachableCommits,
    /// A submodule or separate clone lives inside it.
    NestedRepo(String),
}

impl Protection {
    /// Whether `prune --force` may override it.
    pub fn yields_to_force(&self) -> bool {
        !matches!(
            self,
            Self::Current | Self::ContainsWorktree | Self::Unreadable(_)
        )
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Facts {
    pub missing: bool,
    pub merged: bool,
    pub upstream_gone: bool,
    /// Whole days since the last commit or file change.
    pub idle_days: u64,
}

pub fn reason(facts: Facts, stale_after_days: u64) -> Option<Reason> {
    if facts.missing {
        None
    } else if facts.merged {
        Some(Reason::Merged)
    } else if facts.upstream_gone {
        Some(Reason::Gone)
    } else if facts.idle_days >= stale_after_days {
        Some(Reason::Stale)
    } else {
        None
    }
}

/// Protections win over reasons, so a label never understates the risk.
pub fn status(missing: bool, reason: Option<Reason>, protections: &[Protection]) -> Status {
    let mut label = match reason {
        Some(Reason::Merged) => Status::Merged,
        Some(Reason::Gone) => Status::Gone,
        Some(Reason::Stale) => Status::Stale,
        None if missing => Status::Missing,
        None => Status::Active,
    };
    for protection in protections {
        match protection {
            Protection::Locked(_) => return Status::Locked,
            // Shown in the notes; the label keeps saying what the worktree is.
            Protection::Current | Protection::ContainsWorktree => {}
            _ => label = Status::Dirty,
        }
    }
    label
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Merged => "merged",
            Self::Gone => "gone",
            Self::Stale => "stale",
            Self::Missing => "missing",
            Self::Dirty => "dirty",
            Self::Locked => "locked",
            Self::Active => "active",
        })
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Merged => "merged",
            Self::Gone => "gone",
            Self::Stale => "stale",
        })
    }
}

impl fmt::Display for Protection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Current => f.write_str("current directory"),
            Self::ContainsWorktree => f.write_str("contains another worktree"),
            Self::Unreadable(why) => write!(f, "unreadable: {why}"),
            Self::Locked(why) if why.is_empty() => f.write_str("locked"),
            Self::Locked(why) => write!(f, "locked: {why}"),
            Self::Uncommitted(1) => f.write_str("1 uncommitted change"),
            Self::Uncommitted(count) => write!(f, "{count} uncommitted changes"),
            Self::InProgress(what) => write!(f, "{what} in progress"),
            Self::UnreachableCommits => f.write_str("commits on no branch"),
            Self::NestedRepo(path) => write!(f, "contains repository {path}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_have_a_fixed_priority() {
        let all = Facts {
            missing: false,
            merged: true,
            upstream_gone: true,
            idle_days: 99,
        };
        assert_eq!(reason(all, 14), Some(Reason::Merged));
        let gone = Facts {
            merged: false,
            ..all
        };
        assert_eq!(reason(gone, 14), Some(Reason::Gone));
        let stale = Facts {
            upstream_gone: false,
            ..gone
        };
        assert_eq!(reason(stale, 14), Some(Reason::Stale));
        assert_eq!(reason(stale, 100), None);
        assert_eq!(
            reason(
                Facts {
                    missing: true,
                    ..all
                },
                14
            ),
            None
        );
    }

    #[test]
    fn stale_threshold_is_inclusive() {
        let facts = Facts {
            idle_days: 14,
            ..Facts::default()
        };
        assert_eq!(reason(facts, 14), Some(Reason::Stale));
        assert_eq!(reason(facts, 15), None);
    }

    #[test]
    fn protections_override_the_label() {
        let merged = Some(Reason::Merged);
        let dirty = Protection::Uncommitted(1);
        let locked = Protection::Locked(String::new());
        assert_eq!(status(false, merged, &[]), Status::Merged);
        assert_eq!(
            status(false, merged, &[Protection::Current]),
            Status::Merged
        );
        assert_eq!(
            status(false, merged, std::slice::from_ref(&dirty)),
            Status::Dirty
        );
        assert_eq!(status(false, merged, &[dirty, locked]), Status::Locked);
        assert_eq!(status(true, None, &[]), Status::Missing);
        assert_eq!(status(false, None, &[]), Status::Active);
    }

    #[test]
    fn force_never_overrides_structural_protections() {
        for hard in [
            Protection::Current,
            Protection::ContainsWorktree,
            Protection::Unreadable(String::new()),
        ] {
            assert!(!hard.yields_to_force(), "{hard:?}");
        }
        for soft in [
            Protection::Uncommitted(1),
            Protection::Locked(String::new()),
            Protection::InProgress("rebase"),
            Protection::UnreachableCommits,
            Protection::NestedRepo(String::new()),
        ] {
            assert!(soft.yields_to_force(), "{soft:?}");
        }
    }
}
