//! Renders results as an aligned table or JSON.

use std::fmt::Write as _;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use serde_json::json;

use crate::classify::Status;
use crate::gc::{Action, Item, Outcome};
use crate::scan::Worktree;

pub fn use_color() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

struct Totals {
    prunable: usize,
    prunable_bytes: u64,
    /// Caches in worktrees that `prune` would keep.
    extra_cache_bytes: u64,
}

fn totals(worktrees: &[Worktree], days: u64) -> Totals {
    let mut totals = Totals {
        prunable: 0,
        prunable_bytes: 0,
        extra_cache_bytes: 0,
    };
    for worktree in worktrees {
        if worktree.is_prunable() {
            totals.prunable += 1;
            totals.prunable_bytes += worktree.bytes;
        } else if worktree.has_cleanable_caches(days) {
            totals.extra_cache_bytes += worktree.cache_bytes();
        }
    }
    totals
}

pub fn list_table(worktrees: &[Worktree], days: u64, color: bool) -> String {
    if worktrees.is_empty() {
        return "No linked worktrees found.\n".to_owned();
    }
    let mut out = String::new();
    // Worktrees arrive grouped by repository.
    for (index, group) in worktrees.chunk_by(|a, b| a.repo == b.repo).enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "{}", display_path(&group[0].main));
        let mut group: Vec<&Worktree> = group.iter().collect();
        group.sort_by_key(|w| (w.status, std::cmp::Reverse(w.bytes)));
        out.push_str(&table(&group, color));
    }

    let totals = totals(worktrees, days);
    let _ = writeln!(
        out,
        "\nReclaimable: {} in {} (wt-gc prune)",
        size(totals.prunable_bytes),
        count(totals.prunable, "worktree"),
    );
    if totals.extra_cache_bytes > 0 {
        let _ = writeln!(
            out,
            "       plus: {} of build caches in worktrees that stay (wt-gc clean-caches)",
            size(totals.extra_cache_bytes)
        );
    }
    out
}

fn table(worktrees: &[&Worktree], color: bool) -> String {
    let mut rows =
        vec![["STATUS", "AGE", "BRANCH", "SIZE", "CACHES", "PATH", "NOTES"].map(String::from)];
    for worktree in worktrees {
        let notes: Vec<String> = worktree
            .protections
            .iter()
            .map(ToString::to_string)
            .collect();
        rows.push([
            worktree.status.to_string(),
            worktree
                .last_activity
                .map_or_else(|| "-".to_owned(), |_| age(worktree.idle)),
            clean(&worktree.label()),
            size(worktree.bytes),
            size(worktree.cache_bytes()),
            display_path(worktree.path()),
            clean(&notes.join(", ")),
        ]);
    }
    let paint = |row: usize, cell: String| match row.checked_sub(1) {
        Some(at) if color => format!("\x1b[{}m{cell}\x1b[0m", color_code(worktrees[at].status)),
        _ => cell,
    };
    align(&rows, &[1, 3, 4], paint)
}

/// Lays out rows in columns. `right` lists the right-aligned columns; `paint`
/// styles the first cell after padding, so escapes do not affect the widths.
fn align<const N: usize>(
    rows: &[[String; N]],
    right: &[usize],
    paint: impl Fn(usize, String) -> String,
) -> String {
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    });
    let mut out = String::new();
    for (index, row) in rows.iter().enumerate() {
        let mut line = String::new();
        for (column, cell) in row.iter().enumerate() {
            let width = widths[column];
            let cell = if right.contains(&column) {
                format!("{cell:>width$}")
            } else {
                format!("{cell:<width$}")
            };
            line.push_str("  ");
            line.push_str(&if column == 0 {
                paint(index, cell)
            } else {
                cell
            });
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn color_code(status: Status) -> u8 {
    match status {
        Status::Merged | Status::Gone | Status::Stale | Status::Missing => 32,
        Status::Dirty | Status::Locked => 33,
        Status::Active => 36,
    }
}

pub fn outcome_text(outcome: &Outcome, command: &str) -> String {
    let mut out = String::new();
    let rows: Vec<[String; 6]> = outcome
        .items
        .iter()
        .map(|item| {
            [
                match item.action {
                    Action::WouldRemove => "would remove",
                    Action::Removed => "removed",
                    Action::Skipped => "skipped",
                    Action::Failed => "FAILED",
                }
                .to_owned(),
                item.status.to_string(),
                size(item.bytes),
                clean(&item.branch),
                display_path(&item.path),
                clean(item.detail.as_deref().unwrap_or_default()),
            ]
        })
        .collect();
    out.push_str(&align(&rows, &[2], |_, cell| cell));
    for error in &outcome.errors {
        let _ = writeln!(out, "error: {}", clean(error));
    }

    let done = if outcome.applied {
        Action::Removed
    } else {
        Action::WouldRemove
    };
    let affected: Vec<&Item> = outcome.items.iter().filter(|i| i.action == done).collect();
    if affected.is_empty() {
        out.push_str("Nothing to remove.\n");
        return out;
    }
    let bytes = size(affected.iter().map(|item| item.bytes).sum());
    let noun = if command == "prune" {
        "worktree"
    } else {
        "cache"
    };
    let affected = count(affected.len(), noun);
    let _ = if outcome.applied {
        writeln!(out, "\nRemoved {affected}, {bytes}.")
    } else {
        writeln!(
            out,
            "\nDry run: {affected}, {bytes}. Repeat with --apply to delete."
        )
    };
    out
}

pub fn list_json(worktrees: &[Worktree], days: u64) -> Result<String> {
    let totals = totals(worktrees, days);
    let rows: Vec<_> = worktrees
        .iter()
        .map(|worktree| {
            json!({
                "repo": lossy(&worktree.main),
                "path": lossy(worktree.path()),
                "branch": worktree.entry.branch.as_deref().map(crate::scan::short_branch),
                "head": worktree.entry.head,
                "status": worktree.status,
                "reason": worktree.reason,
                "protections": worktree.protections,
                "prunable": worktree.is_prunable(),
                "last_activity": worktree.last_activity
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|time| time.as_secs()),
                "bytes": worktree.bytes,
                "cache_bytes": worktree.cache_bytes(),
                "caches": worktree.caches.iter().map(|cache| json!({
                    "path": lossy(&cache.path),
                    "bytes": cache.bytes,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut out = serde_json::to_string_pretty(&json!({
        "worktrees": rows,
        "totals": {
            "prunable": totals.prunable,
            "prunable_bytes": totals.prunable_bytes,
            "extra_cache_bytes": totals.extra_cache_bytes,
        },
    }))?;
    out.push('\n');
    Ok(out)
}

pub fn outcome_json(outcome: &Outcome) -> Result<String> {
    let items: Vec<_> = outcome
        .items
        .iter()
        .map(|item| {
            json!({
                "action": item.action,
                "path": lossy(&item.path),
                "branch": item.branch,
                "status": item.status,
                "bytes": item.bytes,
                "detail": item.detail,
            })
        })
        .collect();
    let mut out = serde_json::to_string_pretty(&json!({
        "applied": outcome.applied,
        "items": items,
        "errors": outcome.errors,
    }))?;
    out.push('\n');
    Ok(out)
}

fn lossy(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn display_path(path: &Path) -> String {
    let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty());
    let shown = match home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => Path::new("~").join(rest),
        None => path.to_path_buf(),
    };
    clean(&shown.to_string_lossy())
}

/// Replaces control characters, so a hostile path cannot drive the terminal.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    // 1023.95 would round up to "1024.0".
    while value >= 1023.95 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        _ => format!("{value:.1} {}", UNITS[unit]),
    }
}

fn age(idle: Duration) -> String {
    match idle.as_secs() {
        s if s < 60 => "now".to_owned(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(size(5 << 30), "5.0 GiB");
    }

    #[test]
    fn formats_ages() {
        assert_eq!(age(Duration::from_secs(5)), "now");
        assert_eq!(age(Duration::from_secs(7_300)), "2h");
        assert_eq!(age(Duration::from_secs(86_400 * 40)), "40d");
    }

    #[test]
    fn strips_terminal_escapes() {
        assert_eq!(clean("a\x1b[2Jb\n"), "a?[2Jb?");
    }

    #[test]
    fn color_does_not_change_alignment() {
        let rows = [["a", "1"], ["bbb", "22"]].map(|row| row.map(String::from));
        let plain = align(&rows, &[1], |_, cell| cell);
        assert_eq!(plain, "  a     1\n  bbb  22\n");
        let painted = align(&rows, &[1], |_, cell| format!("<{cell}>"));
        assert_eq!(painted, "  <a  >   1\n  <bbb>  22\n");
    }
}
