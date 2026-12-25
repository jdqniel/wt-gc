mod common;

use std::fs;

use common::{Fixture, write};

#[test]
fn merge_commit_is_merged() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    assert_eq!(f.status(&wt), "merged");
}

#[test]
fn rebase_merge_is_merged() {
    let f = Fixture::new();
    let wt = f.worktree_with_work("feature");
    write(&f.repo.join("other"), "moves main forward");
    f.commit(&f.repo, "other");
    f.git(&f.repo, &["cherry-pick", "feature"]);
    assert_eq!(f.status(&wt), "merged");
}

#[test]
fn squash_merge_is_merged() {
    let f = Fixture::new();
    let wt = f.worktree_with_work("feature");
    write(&wt.join("second.txt"), "second commit");
    f.commit(&wt, "second");
    f.git(&f.repo, &["merge", "-q", "--squash", "feature"]);
    f.commit(&f.repo, "feature (#1)");
    assert_eq!(f.status(&wt), "merged");
}

#[test]
fn fresh_branch_without_commits_is_active_not_merged() {
    let f = Fixture::new();
    let wt = f.worktree("just-created");
    let detached = f.base.join("wt/detached");
    f.git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            detached.to_str().unwrap(),
        ],
    );
    assert_eq!(f.status(&wt), "active");
    assert_eq!(f.status(&detached), "active");
}

#[test]
fn unmerged_work_is_active() {
    let f = Fixture::new();
    let wt = f.worktree_with_work("feature");
    assert_eq!(f.status(&wt), "active");
}

#[test]
fn a_checkout_of_the_default_branch_is_not_merged() {
    let f = Fixture::new();
    f.git(&f.repo, &["switch", "-q", "-c", "elsewhere"]);
    let wt = f.base.join("wt/main");
    f.git(
        &f.repo,
        &["worktree", "add", "-q", wt.to_str().unwrap(), "main"],
    );
    assert_eq!(f.status(&wt), "active");
}

#[test]
fn deleted_upstream_is_gone() {
    let f = Fixture::new();
    let remote = f.base.join("remote.git");
    f.git(&f.base, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    f.git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let wt = f.worktree_with_work("feature");
    f.git(&wt, &["push", "-q", "-u", "origin", "feature"]);
    assert_eq!(f.status(&wt), "active");
    f.git(&f.repo, &["push", "-q", "origin", "--delete", "feature"]);
    assert_eq!(f.status(&wt), "gone");
}

#[test]
fn stale_follows_the_days_option() {
    let f = Fixture::new();
    let wt = f.old_worktree("feature", 20);
    assert_eq!(f.status(&wt), "stale");
    let list = f.json(&["list", "--days", "30"]);
    assert_eq!(common::find(&list["worktrees"], &wt)["status"], "active");
}

#[test]
fn a_recent_file_change_keeps_an_old_branch_active() {
    let f = Fixture::new();
    let wt = f.old_worktree("feature", 60);
    // Ignored, so git status stays clean and only the timestamp tells.
    write(&wt.join(".env"), "KEY=1");
    assert_eq!(f.status(&wt), "active");
}

#[test]
fn rebuilding_a_cache_is_not_activity() {
    let f = Fixture::new();
    let wt = f.old_worktree("feature", 60);
    write(&wt.join("target/out"), "fresh build");
    assert_eq!(f.status(&wt), "stale");
}

#[test]
fn dirty_and_locked_win_over_merged() {
    let f = Fixture::new();
    let modified = f.merged_worktree("modified");
    write(&modified.join("README"), "edited");
    let untracked = f.merged_worktree("untracked");
    write(&untracked.join("notes.md"), "draft");
    let locked = f.merged_worktree("locked");
    write(&locked.join("notes.md"), "draft");
    f.git(
        &f.repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "in use",
            locked.to_str().unwrap(),
        ],
    );
    // User config must not be able to hide untracked files.
    f.git(&f.repo, &["config", "status.showUntrackedFiles", "no"]);

    assert_eq!(f.status(&modified), "dirty");
    assert_eq!(f.status(&untracked), "dirty");
    let locked = f.inspect(&locked);
    assert_eq!(locked["status"], "locked");
    assert_eq!(locked["reason"], "merged");
    assert_eq!(locked["prunable"], false);
}

#[test]
fn detached_commits_on_no_branch_are_dirty() {
    let f = Fixture::new();
    let wt = f.worktree("feature");
    f.git(&wt, &["switch", "-q", "--detach"]);
    write(&wt.join("orphan.txt"), "only here");
    f.commit(&wt, "orphan");
    f.age(&wt, 60);
    let record = f.inspect(&wt);
    assert_eq!(record["status"], "dirty");
    assert_eq!(record["protections"][0]["kind"], "unreachable_commits");
}

#[test]
fn a_half_done_merge_is_dirty() {
    let f = Fixture::new();
    let wt = f.merged_worktree("feature");
    let admin = f.git(&wt, &["rev-parse", "--absolute-git-dir"]);
    let head = f.git(&wt, &["rev-parse", "HEAD"]);
    write(&std::path::Path::new(&admin).join("MERGE_HEAD"), &head);
    assert_eq!(f.status(&wt), "dirty");
}

#[test]
fn a_broken_git_link_is_never_judged_by_the_enclosing_repo() {
    let f = Fixture::new();
    let wt = f.repo.join("target/inside");
    f.git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "inside",
            wt.to_str().unwrap(),
        ],
    );
    fs::remove_file(wt.join(".git")).unwrap();
    let record = f.inspect(&wt);
    assert_eq!(record["status"], "dirty");
    assert_eq!(record["protections"][0]["kind"], "unreadable");
}

#[test]
fn deleted_directory_is_missing() {
    let f = Fixture::new();
    let wt = f.worktree("feature");
    fs::remove_dir_all(&wt).unwrap();
    assert_eq!(f.status(&wt), "missing");
}

#[test]
fn base_option_replaces_the_default_branch() {
    let f = Fixture::new();
    f.git(&f.repo, &["switch", "-q", "-c", "develop"]);
    let wt = f.merged_worktree("feature");
    assert_eq!(f.status(&wt), "active");
    let list = f.json(&["list", "--base", "develop"]);
    assert_eq!(common::find(&list["worktrees"], &wt)["status"], "merged");
    let bad = f.wt_gc(&f.repo, &["--base", "nope"]);
    assert!(!bad.status.success());
}
