//! Command-line interface definition.

use std::path::{Component, Path, PathBuf};

use clap::{Parser, Subcommand};

use crate::disk::DEFAULT_CACHE_DIRS;
use crate::scan::Options;

/// Find and remove the git worktrees AI coding agents leave behind.
///
/// Nothing is deleted unless you pass --apply.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Scan every repository under this directory (repeatable) instead of the current one
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Vec<PathBuf>,

    /// How many directory levels --root descends while looking for repositories
    #[arg(long, global = true, default_value_t = 6, value_name = "N")]
    pub max_depth: usize,

    /// Days without commits or file changes before a worktree is stale
    #[arg(long, global = true, default_value_t = 14, value_name = "N")]
    pub days: u64,

    /// Branch that "merged" is measured against [default: origin/HEAD, then main, master, trunk]
    #[arg(long, global = true, value_name = "REF")]
    pub base: Option<String>,

    /// Extra directory name to treat as a build cache (repeatable)
    #[arg(long = "cache-dir", global = true, value_name = "NAME", value_parser = parse_dir_name)]
    pub cache_dirs: Vec<String>,

    /// Print machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Show every linked worktree with its status and disk usage (default)
    List,
    /// Remove merged, gone and stale worktrees (dry run unless --apply)
    Prune {
        /// Actually remove the worktrees
        #[arg(long)]
        apply: bool,
        /// Also remove merged, gone or stale worktrees that are dirty or locked. Loses uncommitted work
        #[arg(long)]
        force: bool,
    },
    /// Delete only the build caches inside stale worktrees (dry run unless --apply)
    CleanCaches {
        /// Actually delete the caches
        #[arg(long)]
        apply: bool,
    },
}

impl Cli {
    pub fn scan_options(&self, cwd: PathBuf) -> Options {
        Options {
            days: self.days,
            base: self.base.clone(),
            cache_dirs: DEFAULT_CACHE_DIRS
                .iter()
                .map(|name| name.to_string())
                .chain(self.cache_dirs.iter().cloned())
                .map(Into::into)
                .collect(),
            cwd,
        }
    }
}

/// Accepts a single directory name, so `--cache-dir` can never point at a path.
fn parse_dir_name(value: &str) -> Result<String, String> {
    let mut components = Path::new(value).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) if name == value && value != ".git" => {
            Ok(value.to_owned())
        }
        _ => Err("expected a single directory name, such as `build`".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn cache_dir_rejects_anything_but_a_plain_name() {
        assert!(parse_dir_name("build").is_ok());
        for bad in ["", ".", "..", "/", "a/b", "/tmp", "build/", ".git"] {
            assert!(parse_dir_name(bad).is_err(), "{bad:?} was accepted");
        }
    }
}
