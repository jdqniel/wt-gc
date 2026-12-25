//! Parallel disk usage.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use rayon::prelude::*;

/// Directory names that hold rebuildable output. A match is only a hint:
/// `scan` also requires that git ignores everything inside.
pub const DEFAULT_CACHE_DIRS: [&str; 13] = [
    "target",
    "node_modules",
    ".venv",
    "venv",
    "dist",
    ".next",
    ".nuxt",
    ".turbo",
    ".gradle",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheDir {
    pub path: PathBuf,
    pub bytes: u64,
}

/// Result of walking one worktree.
#[derive(Debug, Default)]
pub struct Usage {
    pub bytes: u64,
    /// Newest file modification outside cache directories.
    pub newest: Option<SystemTime>,
    /// Outermost cache-named directories.
    pub caches: Vec<CacheDir>,
    /// A `.git` found below the root: a submodule or an unrelated clone.
    pub nested_repo: Option<PathBuf>,
    /// Another registered worktree lives below the root.
    pub contains_worktree: bool,
}

impl Usage {
    fn merge(mut self, other: Self) -> Self {
        self.bytes += other.bytes;
        self.newest = self.newest.max(other.newest);
        self.caches.extend(other.caches);
        self.nested_repo = self.nested_repo.or(other.nested_repo);
        self.contains_worktree |= other.contains_worktree;
        self
    }
}

struct Walker<'a> {
    root: &'a Path,
    cache_names: &'a BTreeSet<OsString>,
    /// Checkouts measured on their own, so they are not counted here.
    other_worktrees: &'a HashSet<PathBuf>,
    /// Hard links already counted.
    seen: Mutex<HashSet<(u64, u64)>>,
}

/// Measures `root` without following symlinks. Unreadable entries count as empty.
pub fn measure(
    root: &Path,
    cache_names: &BTreeSet<OsString>,
    other_worktrees: &HashSet<PathBuf>,
) -> Usage {
    let walker = Walker {
        root,
        cache_names,
        other_worktrees,
        seen: Mutex::default(),
    };
    let mut usage = walker.visit(root, false);
    usage.caches.sort_by(|a, b| a.path.cmp(&b.path));
    usage
}

impl Walker<'_> {
    fn visit(&self, dir: &Path, in_cache: bool) -> Usage {
        let Ok(entries) = fs::read_dir(dir) else {
            return Usage::default();
        };
        let entries: Vec<_> = entries.flatten().collect();
        let is_nested_repo =
            dir != self.root && entries.iter().any(|entry| entry.file_name() == ".git");
        let mut usage = entries
            .into_par_iter()
            .map(|entry| {
                let path = entry.path();
                let name = entry.file_name();
                // `DirEntry::metadata` does not follow symlinks.
                let Ok(meta) = entry.metadata() else {
                    return Usage::default();
                };

                if !meta.is_dir() {
                    return Usage {
                        bytes: self.file_bytes(&meta),
                        newest: meta.modified().ok().filter(|_| !in_cache),
                        ..Usage::default()
                    };
                }
                if self.other_worktrees.contains(&path) {
                    return Usage {
                        contains_worktree: true,
                        ..Usage::default()
                    };
                }
                let is_cache = !in_cache && self.cache_names.contains(&name);
                let mut usage = self.visit(&path, in_cache || is_cache);
                // A "cache" with a repository inside may hold real work.
                if is_cache && usage.nested_repo.is_none() && !usage.contains_worktree {
                    usage.caches.push(CacheDir {
                        path,
                        bytes: usage.bytes,
                    });
                }
                usage
            })
            .reduce(Usage::default, Usage::merge);
        if is_nested_repo {
            usage.nested_repo = Some(dir.to_path_buf());
            // The outer repository cannot tell what is rebuildable in here.
            usage.caches.clear();
        }
        usage
    }

    #[cfg(unix)]
    fn file_bytes(&self, meta: &Metadata) -> u64 {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            let mut seen = self.seen.lock().expect("no thread panics holding the lock");
            if !seen.insert((meta.dev(), meta.ino())) {
                return 0;
            }
        }
        meta.blocks() * 512
    }

    #[cfg(not(unix))]
    fn file_bytes(&self, meta: &Metadata) -> u64 {
        meta.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> BTreeSet<OsString> {
        DEFAULT_CACHE_DIRS.iter().map(Into::into).collect()
    }

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7; bytes]).unwrap();
    }

    #[test]
    fn reports_only_outermost_caches() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("src/a.rs"), 10_000);
        write(&dir.path().join("web/node_modules/x/dist/i.js"), 50_000);
        let usage = measure(dir.path(), &names(), &HashSet::new());
        assert_eq!(usage.caches.len(), 1);
        assert_eq!(usage.caches[0].path, dir.path().join("web/node_modules"));
        assert!(usage.caches[0].bytes >= 50_000);
        assert!(usage.bytes >= usage.caches[0].bytes + 10_000);
    }

    #[test]
    #[cfg(unix)]
    fn counts_hard_links_once_and_ignores_symlink_targets() {
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("big"), 900_000);
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a"), 100_000);
        fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("target")).unwrap();
        let usage = measure(dir.path(), &names(), &HashSet::new());
        assert!((100_000..200_000).contains(&usage.bytes), "{}", usage.bytes);
        assert!(usage.caches.is_empty());
    }

    #[test]
    fn a_cache_holding_a_repository_is_not_a_cache() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".venv/src/lib/.git/HEAD"), 10);
        let usage = measure(dir.path(), &names(), &HashSet::new());
        assert!(usage.caches.is_empty());
        assert_eq!(usage.nested_repo, Some(dir.path().join(".venv/src/lib")));
    }

    #[test]
    fn registered_worktrees_below_are_flagged_and_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("inner");
        write(&inner.join("big"), 900_000);
        let usage = measure(dir.path(), &names(), &HashSet::from([inner]));
        assert!(usage.contains_worktree);
        assert_eq!(usage.bytes, 0);
    }
}
