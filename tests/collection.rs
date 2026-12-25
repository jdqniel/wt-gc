mod common;

use std::fs;

use clap::Parser;
use common::{Fixture, find, write};
use wt_gc::cli::Cli;
use wt_gc::gc::{self, Action, Mode};
use wt_gc::{discover, scan};

#[test]
fn prune_is_a_dry_run_by_default() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    let result = f.json(&["prune"]);
    assert_eq!(result["applied"], false);
    assert_eq!(find(&result["items"], &wt)["action"], "would_remove");
    assert!(wt.exists());
    assert!(f.git(&f.repo, &["worktree", "list"]).contains("feature"));
}

#[test]
fn apply_removes_candidates_and_keeps_everything_else() {
    let f = Fixture::new();
    let merged = f.merged_worktree("merged");
    let stale = f.old_worktree("stale", 30);
    let active = f.worktree_with_work("active");
    let dirty = f.merged_worktree("dirty");
    write(&dirty.join("notes.md"), "draft");
    let locked = f.merged_worktree("locked");
    f.git(&f.repo, &["worktree", "lock", locked.to_str().unwrap()]);
    let missing = f.worktree("missing");
    fs::remove_dir_all(&missing).unwrap();

    let result = f.json(&["prune", "--apply"]);

    assert!(!merged.exists() && !stale.exists());
    assert!(active.exists() && locked.exists());
    assert_eq!(fs::read_to_string(dirty.join("notes.md")).unwrap(), "draft");
    assert_eq!(find(&result["items"], &dirty)["action"], "skipped");
    assert_eq!(find(&result["items"], &locked)["action"], "skipped");
    assert_eq!(find(&result["items"], &missing)["action"], "removed");
    assert!(f.repo.join("README").exists());

    let listed = f.git(&f.repo, &["worktree", "list"]);
    assert_eq!(listed.lines().count(), 4, "{listed}");
    // Branches always survive, so unmerged work can be checked out again.
    let branches = f.git(&f.repo, &["branch", "--format=%(refname:short)"]);
    for name in ["merged", "stale", "missing"] {
        assert!(branches.lines().any(|line| line == name), "{branches}");
    }
}

#[test]
fn force_removes_dirty_and_locked_candidates_but_not_active_ones() {
    let f = Fixture::new();
    let dirty = f.merged_worktree("dirty");
    write(&dirty.join("notes.md"), "draft");
    let locked = f.merged_worktree("locked");
    f.git(&f.repo, &["worktree", "lock", locked.to_str().unwrap()]);
    let in_use = f.worktree_with_work("in-use");
    write(&in_use.join("notes.md"), "being written right now");

    f.run(&["prune", "--force"]);
    assert!(
        dirty.exists() && locked.exists(),
        "--force alone is a dry run"
    );

    f.run(&["prune", "--force", "--apply"]);
    assert!(!dirty.exists() && !locked.exists());
    assert!(in_use.join("notes.md").exists());
}

#[test]
fn the_current_worktree_survives_even_force() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    write(&wt.join("sub/file"), "x");
    let output = f.wt_gc(&wt.join("sub"), &["prune", "--force", "--apply"]);
    assert!(output.status.success());
    assert!(wt.join("sub/file").exists());
}

#[test]
fn a_worktree_holding_another_one_is_kept() {
    let f = Fixture::new();
    let outer = f.merged_worktree("outer");
    // Under an ignored directory, so git itself would delete it silently.
    let inner = outer.join("target/inner");
    f.git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inner",
            inner.to_str().unwrap(),
        ],
    );
    f.run(&["prune", "--force", "--apply"]);
    assert!(inner.join("README").exists());
}

#[test]
fn an_ignored_clone_inside_blocks_removal() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    f.init(&wt.join("node_modules/clone"));
    assert_eq!(f.status(&wt), "dirty");
    f.run(&["prune", "--apply"]);
    assert!(wt.join("node_modules/clone/README").exists());
}

#[test]
fn dry_run_names_ignored_files_that_would_be_lost() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    write(&wt.join(".env"), "KEY=1");
    write(&wt.join("target/out"), "x");
    let item = find(&f.json(&["prune"])["items"], &wt);
    assert_eq!(item["detail"], "ignored files go too: .env");
}

#[test]
fn clean_caches_deletes_only_ignored_caches_of_idle_worktrees() {
    let f = Fixture::new();
    let old = f.old_worktree("old", 30);
    write(&old.join("notes.md"), "draft");
    write(&old.join("target/debug/app"), "binary");
    write(&old.join("web/node_modules/x/index.js"), "x");
    // Named like a cache, but git does not ignore it.
    write(&old.join("dist/handmade.js"), "source");
    f.age(&old, 30);
    let recent = f.worktree_with_work("recent");
    write(&recent.join("target/debug/app"), "binary");

    let plan = f.json(&["clean-caches"]);
    assert_eq!(plan["items"].as_array().unwrap().len(), 2);
    assert!(old.join("target").exists());

    f.run(&["clean-caches", "--apply"]);
    assert!(!old.join("target").exists());
    assert!(!old.join("web/node_modules").exists());
    assert!(old.join("dist/handmade.js").exists());
    assert!(old.join("notes.md").exists());
    assert!(recent.join("target/debug/app").exists());
}

#[test]
fn tracked_files_protect_a_cache_directory() {
    let f = Fixture::new();
    let wt = f.old_worktree("old", 30);
    write(&wt.join("target/keep.txt"), "tracked despite .gitignore");
    f.git(&wt, &["add", "-f", "target/keep.txt"]);
    f.git(&wt, &["commit", "-q", "-m", "keep"]);
    write(&wt.join("target/out"), "x");
    f.run(&["clean-caches", "--apply", "--days", "0"]);
    assert!(wt.join("target/out").exists());
}

#[test]
fn clean_caches_skips_locked_worktrees() {
    let f = Fixture::new();
    let wt = f.old_worktree("old", 30);
    write(&wt.join("target/out"), "x");
    f.git(&f.repo, &["worktree", "lock", wt.to_str().unwrap()]);
    f.run(&["clean-caches", "--apply"]);
    assert!(wt.join("target/out").exists());
}

#[test]
fn root_scans_many_repositories_once_each() {
    let f = Fixture::new();
    let first = f.merged_worktree("feature");
    let other = f.base.join("nested/other");
    f.init(&other);
    let second = f.base.join("wt/other-feature");
    f.git(
        &other,
        &["worktree", "add", "-q", "-b", "x", second.to_str().unwrap()],
    );
    // `wt/` holds linked worktrees of both repositories, found a second time.
    let list = f.json(&["--root", f.base.to_str().unwrap()]);
    assert_eq!(list["worktrees"].as_array().unwrap().len(), 2);
    assert_eq!(find(&list["worktrees"], &first)["status"], "merged");
    assert_eq!(find(&list["worktrees"], &second)["status"], "active");
}

#[test]
fn bare_repositories_work() {
    let f = Fixture::new();
    let bare = f.base.join("bare.git");
    f.git(
        &f.base,
        &[
            "clone",
            "-q",
            "--bare",
            f.repo.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let wt = f.base.join("bare-wt");
    f.git(
        &bare,
        &["worktree", "add", "-q", "-b", "x", wt.to_str().unwrap()],
    );
    let output = f.wt_gc(&bare, &["prune", "--apply", "--days", "0"]);
    assert!(output.status.success());
    assert!(!wt.exists());
    assert!(bare.join("HEAD").exists());
}

#[test]
fn table_shows_status_and_total() {
    let f = Fixture::new();
    f.merged_worktree("feature");
    let table = f.run(&[]);
    assert!(table.contains("STATUS"), "{table}");
    assert!(table.contains("merged"), "{table}");
    assert!(table.contains("in 1 worktree (wt-gc prune)"), "{table}");
}

#[test]
fn outside_a_repository_explains_what_to_do() {
    let f = Fixture::new();
    let output = f.wt_gc(&f.base, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--root"));
}

#[test]
fn changes_made_after_the_scan_stop_the_removal() {
    let f = Fixture::new();
    let edited = f.merged_worktree("edited");
    let committed = f.merged_worktree("committed");
    let options = Cli::parse_from(["wt-gc"]).scan_options(f.repo.clone());
    let repo = discover::repo_at(&f.repo).unwrap();
    let worktrees = scan::scan_repo(&repo, &options).unwrap();
    assert!(worktrees.iter().all(|worktree| worktree.is_prunable()));

    write(&edited.join("notes.md"), "written after the scan");
    write(&committed.join("late.txt"), "committed after the scan");
    f.commit(&committed, "late");

    let outcome = gc::prune(&[repo], &worktrees, &options, Mode::Apply, false);
    let action = |path| {
        let item = outcome.items.iter().find(|item| item.path == path);
        item.unwrap().action
    };
    assert_eq!(action(edited.clone()), Action::Skipped);
    assert_eq!(action(committed.clone()), Action::Failed);
    assert!(edited.join("notes.md").exists() && committed.join("late.txt").exists());
}
