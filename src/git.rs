//! Thin wrapper over the `git` executable plus parsers for its output.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

/// Variables that would redirect git to another repository, for example when
/// wt-gc is started from a git hook.
const REPO_ENV: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// A git invocation bound to one directory or repository.
#[derive(Debug, Clone)]
pub struct Git {
    target: Vec<OsString>,
}

impl Git {
    /// Runs git as if started in `dir`.
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            target: vec!["-C".into(), dir.into()],
        }
    }

    /// Runs git against a repository, without needing any checkout of it.
    pub fn in_repo(common_dir: &Path) -> Self {
        let mut target = OsString::from("--git-dir=");
        target.push(common_dir);
        Self {
            target: vec![target],
        }
    }

    fn output<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Output> {
        let mut command = Command::new("git");
        for name in REPO_ENV {
            command.env_remove(name);
        }
        // Reading must stay read-only (no index refresh) and must not start
        // programs configured by the repositories being scanned.
        command
            .env("LC_ALL", "C")
            // wt-gc only ever commits its squash probe; a fixed identity and
            // date give the same probe the same object id on every scan.
            .envs([
                ("GIT_AUTHOR_NAME", "wt-gc"),
                ("GIT_AUTHOR_EMAIL", "wt-gc@localhost"),
                ("GIT_AUTHOR_DATE", "@0 +0000"),
                ("GIT_COMMITTER_NAME", "wt-gc"),
                ("GIT_COMMITTER_EMAIL", "wt-gc@localhost"),
                ("GIT_COMMITTER_DATE", "@0 +0000"),
            ])
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .args(&self.target)
            .args(args)
            .output()
            .context("cannot run git; is it installed?")
    }

    /// Runs git and returns stdout, failing on a non-zero exit.
    pub fn bytes<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Vec<u8>> {
        let output = self.output(args)?;
        if !output.status.success() {
            bail!(
                "git {} failed: {}",
                args[0].as_ref().to_string_lossy(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    }

    /// Like [`Git::bytes`], as text without the trailing newline.
    pub fn text<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String> {
        let stdout = self.bytes(args)?;
        Ok(String::from_utf8_lossy(&stdout).trim_end().to_owned())
    }

    /// Whether git exits with success.
    pub fn succeeds<S: AsRef<OsStr>>(&self, args: &[S]) -> bool {
        self.output(args).is_ok_and(|out| out.status.success())
    }
}

/// One record of `git worktree list --porcelain -z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// `None` when the branch has no commits yet.
    pub head: Option<String>,
    /// Full ref name; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// `Some` when locked, holding the possibly empty reason.
    pub locked: Option<String>,
}

/// Parses `git worktree list --porcelain -z`. The first record is always the
/// main worktree.
pub fn parse_worktree_list(raw: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries: Vec<WorktreeEntry> = Vec::new();
    for field in raw.split(|&byte| byte == 0) {
        let (key, value) = match field.iter().position(|&byte| byte == b' ') {
            Some(at) => (&field[..at], &field[at + 1..]),
            None => (field, &[][..]),
        };
        if key == b"worktree" {
            entries.push(WorktreeEntry {
                path: path_from_bytes(value),
                ..Default::default()
            });
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        let text = || String::from_utf8_lossy(value).into_owned();
        match key {
            b"HEAD" => entry.head = Some(text()).filter(|sha| sha.bytes().any(|b| b != b'0')),
            b"branch" => entry.branch = Some(text()),
            b"locked" => entry.locked = Some(text()),
            _ => {}
        }
    }
    entries
}

/// What `git status` says about a worktree. Paths are relative to its root.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WorkingTree {
    /// Tracked files that differ from HEAD.
    pub modified: usize,
    pub untracked: Vec<PathBuf>,
    pub ignored: Vec<PathBuf>,
}

impl WorkingTree {
    pub fn read(git: &Git) -> Result<Self> {
        // Every flag is explicit because user config can hide untracked files.
        let raw = git.bytes(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignored=traditional",
            "--ignore-submodules=none",
        ])?;
        Ok(Self::parse(&raw))
    }

    fn parse(raw: &[u8]) -> Self {
        let mut tree = Self::default();
        let mut fields = raw.split(|&byte| byte == 0);
        while let Some(field) = fields.next() {
            if field.len() < 4 {
                continue;
            }
            let (code, path) = (&field[..2], path_from_bytes(&field[3..]));
            match code {
                b"??" => tree.untracked.push(path),
                b"!!" => tree.ignored.push(path),
                _ => {
                    tree.modified += 1;
                    // Renames and copies carry the original path in the next field.
                    if code.contains(&b'R') || code.contains(&b'C') {
                        fields.next();
                    }
                }
            }
        }
        tree
    }

    pub fn changes(&self) -> usize {
        self.modified + self.untracked.len()
    }
}

#[cfg(unix)]
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_worktree_attribute() {
        let raw = b"worktree /repo\0HEAD aaa\0branch refs/heads/main\0\0\
            worktree /wt/with space\0HEAD bbb\0detached\0locked on a\nUSB disk\0\0\
            worktree /wt/new\0HEAD 0000\0branch refs/heads/agent/x\0locked\0\0";
        let entries = parse_worktree_list(raw);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].branch.as_deref(), Some("refs/heads/main"));
        assert_eq!(entries[1].path, Path::new("/wt/with space"));
        assert_eq!(entries[1].branch, None);
        assert_eq!(entries[1].locked.as_deref(), Some("on a\nUSB disk"));
        assert_eq!(entries[2].head, None);
        assert_eq!(entries[2].locked.as_deref(), Some(""));
    }

    #[test]
    fn parses_status_and_skips_rename_sources() {
        let raw = b"R  new.rs\0?? old.rs\0 M lib.rs\0?? notes/\0!! target/\0";
        let tree = WorkingTree::parse(raw);
        assert_eq!(tree.modified, 2);
        assert_eq!(tree.untracked, [PathBuf::from("notes/")]);
        assert_eq!(tree.ignored, [PathBuf::from("target/")]);
        assert_eq!(tree.changes(), 3);
    }
}
