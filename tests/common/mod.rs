//! A real repository in a temporary directory, isolated from user git config.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tempfile::TempDir;

pub const DAY: u64 = 86_400;

pub struct Fixture {
    _tmp: TempDir,
    pub base: PathBuf,
    pub repo: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // macOS temp directories sit behind a symlink; git reports real paths.
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("app");
        let fixture = Self {
            _tmp: tmp,
            base,
            repo,
        };
        fixture.init(&fixture.repo);
        fixture
    }

    pub fn init(&self, repo: &Path) {
        fs::create_dir_all(repo).unwrap();
        self.git(repo, &["init", "-q", "-b", "main"]);
        write(&repo.join(".gitignore"), "target/\nnode_modules/\n.env\n");
        write(&repo.join("README"), "hello\n");
        self.commit(repo, "init");
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = isolated("git", dir).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub fn commit(&self, dir: &Path, message: &str) {
        self.git(dir, &["add", "-A"]);
        self.git(dir, &["commit", "-q", "-m", message]);
    }

    /// A linked worktree on a new branch of the same name, without commits.
    pub fn worktree(&self, name: &str) -> PathBuf {
        let path = self.base.join("wt").join(name);
        self.git(
            &self.repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
        path
    }

    /// A linked worktree with one commit of its own.
    pub fn worktree_with_work(&self, name: &str) -> PathBuf {
        let path = self.worktree(name);
        write(&path.join(format!("{name}.txt")), name);
        self.commit(&path, name);
        path
    }

    pub fn merged_worktree(&self, name: &str) -> PathBuf {
        let path = self.worktree_with_work(name);
        self.git(&self.repo, &["merge", "-q", "--no-ff", "--no-edit", name]);
        path
    }

    /// An unmerged worktree whose last commit and files are `days` old.
    pub fn old_worktree(&self, name: &str, days: u64) -> PathBuf {
        let path = self.worktree(name);
        write(&path.join(format!("{name}.txt")), name);
        self.git(&path, &["add", "-A"]);
        let when = SystemTime::now() - Duration::from_secs(days * DAY);
        let seconds = when
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let date = format!("@{seconds} +0000");
        let status = isolated("git", &path)
            .args(["commit", "-q", "-m", name])
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .status()
            .unwrap();
        assert!(status.success());
        self.age(&path, days);
        path
    }

    /// Backdates every file of a worktree, and its reflog.
    pub fn age(&self, worktree: &Path, days: u64) {
        let when = SystemTime::now() - Duration::from_secs(days * DAY);
        let admin = self.git(worktree, &["rev-parse", "--absolute-git-dir"]);
        backdate(&Path::new(&admin).join("logs"), when);
        backdate(worktree, when);
    }

    pub fn wt_gc(&self, dir: &Path, args: &[&str]) -> Output {
        isolated(env!("CARGO_BIN_EXE_wt-gc"), dir)
            .args(args)
            .output()
            .unwrap()
    }

    /// Runs wt-gc in the main worktree, expecting success.
    pub fn run(&self, args: &[&str]) -> String {
        let output = self.wt_gc(&self.repo, args);
        assert!(
            output.status.success(),
            "wt-gc {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    pub fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        serde_json::from_str(&self.run(&args)).unwrap()
    }

    /// The `list --json` record of one worktree.
    pub fn inspect(&self, worktree: &Path) -> Value {
        find(&self.json(&["list"])["worktrees"], worktree)
    }

    pub fn status(&self, worktree: &Path) -> String {
        self.inspect(worktree)["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

/// The record about `path` in a JSON array.
pub fn find(records: &Value, path: &Path) -> Value {
    records
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["path"] == path.to_str().unwrap())
        .unwrap_or_else(|| panic!("{} not in {records:#}", path.display()))
        .clone()
}

pub fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn isolated(program: &str, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Git reads a global ignore file from here even without a config.
        .env("XDG_CONFIG_HOME", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command
}

fn backdate(path: &Path, when: SystemTime) {
    let kind = fs::symlink_metadata(path).unwrap().file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            backdate(&entry.unwrap().path(), when);
        }
    } else if kind.is_file() {
        File::options()
            .append(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }
}
