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
        .args(["status", "--porcelain=v1", "-z", "--no-renames"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    if !text.is_empty() && !text.ends_with('\0') {
        return None;
    }
    text.split_terminator('\0').map(|entry| {
        let status = entry.get(..2)?;
        let path = entry.get(2..)?.strip_prefix(' ')?;
        if path.is_empty() || !(matches!(status, "??" | "!!")
            || status != "  " && status.bytes().all(|byte| b" MADTU".contains(&byte)))
        {
            return None;
        }
        Some(PorcelainEntry { status: status.into(), path: path.into() })
    }).collect()
}
