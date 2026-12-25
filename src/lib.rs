//! Garbage collector for `git worktree` checkouts.
//!
//! The pipeline is `discover` (find repositories) → `scan` (inspect every
//! linked worktree) → `classify` (pure decision) → `gc` (act on it) →
//! `report` (print it).

pub mod classify;
pub mod cli;
pub mod discover;
pub mod disk;
pub mod gc;
pub mod git;
pub mod report;
pub mod scan;

use std::io::{self, Write};

use anyhow::{Context, Result};

use cli::{Cli, Command};
use gc::Mode;

/// Runs the CLI. Returns `false` when some part of the work failed.
pub fn run(cli: Cli) -> Result<bool> {
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .context("cannot resolve the current directory")?;
    let options = cli.scan_options(cwd.clone());

    let repos = if cli.root.is_empty() {
        vec![discover::repo_at(&cwd)?]
    } else {
        discover::repos_under(&cli.root, cli.max_depth)?
    };

    let mut ok = true;
    let mut worktrees = Vec::new();
    for repo in &repos {
        match scan::scan_repo(repo, &options) {
            Ok(found) => worktrees.extend(found),
            // One broken repository must not hide the others in a --root scan.
            Err(error) if repos.len() > 1 => {
                eprintln!("warning: skipping {}: {error:#}", repo.common_dir.display());
                ok = false;
            }
            Err(error) => return Err(error),
        }
    }

    let output = match cli.command.unwrap_or(Command::List) {
        Command::List => {
            if cli.json {
                report::list_json(&worktrees, options.days)?
            } else {
                report::list_table(&worktrees, options.days, report::use_color())
            }
        }
        Command::Prune { apply, force } => {
            let outcome = gc::prune(&repos, &worktrees, &options, Mode::from_apply(apply), force);
            ok &= !outcome.failed();
            if cli.json {
                report::outcome_json(&outcome)?
            } else {
                report::outcome_text(&outcome, "prune")
            }
        }
        Command::CleanCaches { apply } => {
            let outcome = gc::clean_caches(&worktrees, &options, Mode::from_apply(apply));
            ok &= !outcome.failed();
            if cli.json {
                report::outcome_json(&outcome)?
            } else {
                report::outcome_text(&outcome, "clean-caches")
            }
        }
    };

    match io::stdout().write_all(output.as_bytes()) {
        // `wt-gc | head` closing the pipe early is not an error.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(ok),
        result => result.map(|()| ok).context("cannot write to stdout"),
    }
}
