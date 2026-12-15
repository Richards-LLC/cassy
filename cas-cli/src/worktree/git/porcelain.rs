use crate::bounded_process::Command;
use std::path::Path;

/// Single `git status --porcelain` entry.
///
/// `status` is the raw two-char porcelain code (e.g. `"??"`, `" M"`, `"M "`,
/// `"A "`). `path` is the file path relative to the worktree root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PorcelainEntry {
    pub status: String,
    pub path: String,
}

impl PorcelainEntry {
    /// True if this is an untracked file (`??` status).
    pub fn is_untracked(&self) -> bool {
        self.status.starts_with("??")
    }

    /// Short human label for the entry's state.
    pub fn label(&self) -> &'static str {
        match self.status.as_str() {
            "??" => "untracked",
            " M" => "modified",
            "M " | "MM" | "AM" => "modified-staged",
            "A " => "added",
            "D " | " D" => "deleted",
            _ => "changed",
        }
    }
}

/// Run `git status --porcelain=v1` in `repo` and parse the output.
///
/// Optional locks are off: this is a read-only probe that session-end and
/// inventory callers can have killed mid-run, and a killed default `git status`
/// leaves a holderless `index.lock` that blocks every later fast-forward of
/// that checkout (G-110, cas-ef98).
///
/// Returns `None` if git is unavailable, the directory is not a repo,
/// or the command fails. On success, returns an empty vec for a clean
/// tree.
pub fn porcelain_status(repo: &Path) -> Option<Vec<PorcelainEntry>> {
    let out = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .args(["status", "--porcelain=v1"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.len() < 3 {
            continue;
        }
        // Porcelain v1: "XY path", where XY are exactly 2 chars and then a space.
        let (status, rest) = line.split_at(2);
        // `rest` starts with a space; strip it.
        let path = rest.trim_start().to_string();
        entries.push(PorcelainEntry {
            status: status.to_string(),
            path,
        });
    }
    Some(entries)
}
