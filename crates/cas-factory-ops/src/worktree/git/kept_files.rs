//! Advance the operator's main checkout past a merge without touching the
//! files they hold there (cas-43d5b).

use std::collections::BTreeSet;
use std::path::Path;

use crate::bounded_process::Command;
use crate::worktree::git::{GitError, GitOperations, Result, head_branch_of, short_tip};

struct Change {
    path: String,
    /// `None` when the old tree has no such path.
    old: Option<String>,
    /// `None` when the new tree has no such path. Both are `<mode>,<object>`.
    new: Option<String>,
}

fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(GitError::CommandFailed(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| GitError::CommandFailed("a changed path is not valid UTF-8".into()))
}

fn paths(output: &str) -> impl Iterator<Item = String> + '_ {
    output.split_terminator('\0').map(str::to_owned)
}

fn changes(dir: &Path, old: &str, new: &str) -> Result<Vec<Change>> {
    let raw = git(dir, None, &["diff-tree", "-r", "-z", "--no-renames", "--raw", old, new])?;
    let mut fields = raw.split_terminator('\0');
    let mut changes = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let meta: Vec<_> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_object, new_object, _] = meta[..] else {
            return Err(GitError::CommandFailed(format!("unreadable tree difference for {path}")));
        };
        let entry = |mode: &str, object: &str| (mode != "000000").then(|| format!("{mode},{object}"));
        changes.push(Change {
            path: path.to_owned(),
            old: entry(old_mode, old_object),
            new: entry(new_mode, new_object),
        });
    }
    Ok(changes)
}

fn intersects(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| {
        inner.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    within(a, b) || within(b, a)
}

/// Whether an untracked or ignored file is in the way of `change`. Git's own
/// `read-tree -u` overwrites ignored files, so this cannot be left to it.
fn untracked_in_the_way(dir: &Path, change: &Change, changes: &[Change]) -> Result<bool> {
    if change.old.is_some() {
        return Ok(false);
    }
    let blocked_parent = Path::new(&change.path).ancestors().skip(1)
        .filter(|parent| !parent.as_os_str().is_empty())
        .find(|parent| std::fs::symlink_metadata(dir.join(parent)).is_ok_and(|meta| !meta.is_dir()));
    if let Some(parent) = blocked_parent {
        // A tracked file the merge replaces with a directory is not in the way.
        return Ok(!changes.iter().any(|other| other.old.is_some() && Path::new(&other.path) == parent));
    }
    match std::fs::symlink_metadata(dir.join(&change.path)) {
        Ok(meta) if meta.is_dir() => {
            let literal = format!(":(literal){}", change.path);
            Ok(!git(dir, None, &["ls-files", "--others", "-z", "--", &literal])?.is_empty())
        }
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

fn set_entries<'a>(
    dir: &Path,
    index: Option<&Path>,
    entries: impl Iterator<Item = (&'a str, Option<&'a String>)>,
) -> Result<()> {
    let (mut add, mut remove) = (Vec::new(), Vec::new());
    for (path, entry) in entries {
        match entry {
            Some(entry) => add.extend(["--cacheinfo".to_owned(), format!("{entry},{path}")]),
            None => remove.push(path),
        }
    }
    if !remove.is_empty() {
        let mut args = vec!["update-index", "--force-remove", "--"];
        args.extend(remove);
        git(dir, index, &args)?;
    }
    if !add.is_empty() {
        let mut args = vec!["update-index", "--add", "--replace"];
        args.extend(add.iter().map(String::as_str));
        git(dir, index, &args)?;
    }
    Ok(())
}

impl GitOperations {
    /// Advance the main checkout, on `target`, from `old` to `new`. A file the
    /// operator edited, staged or left untracked on a path the range changes
    /// stays byte for byte as it is and shows up as their edit on top of
    /// `new`; every other path follows. The branch ref is the caller's to move.
    /// An error means the checkout could not follow.
    pub(super) fn advance_main_checkout(&self, target: &str, old: &str, new: &str) -> Result<()> {
        let dir = self.repo_root.as_path();
        if head_branch_of(dir).as_deref() != Some(target) || self.merge_in_progress() {
            return Err(GitError::CommandFailed(format!(
                "{} is not on {target} or has a merge in progress", dir.display()
            )));
        }
        // Exits nonzero when edits exist; it only refreshes cached file times.
        let _ = git(dir, None, &["update-index", "-q", "--refresh"]);
        let diff = |cached: &[&str]| {
            let mut args = vec!["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"];
            args.extend(cached);
            args.extend([old, "--"]);
            git(dir, None, &args)
        };
        let staged: BTreeSet<String> = paths(&diff(&["--cached"])?).collect();
        let edited: BTreeSet<String> = paths(&diff(&[])?).collect();
        let changes = changes(dir, old, new)?;
        let mut held = BTreeSet::new();
        for change in &changes {
            if staged.iter().chain(&edited).any(|path| intersects(path, &change.path))
                || untracked_in_the_way(dir, change, &changes)?
            {
                held.insert(change.path.as_str());
            }
        }
        let kept: Vec<_> = changes.iter()
            .filter(|change| held.iter().any(|path| intersects(path, &change.path)))
            .collect();

        if kept.is_empty() {
            git(dir, None, &["read-tree", "-m", "-u", old, new])?;
            return Ok(());
        }
        // `new`, with every kept path as `old` has it: Git's own two-tree
        // update then has no reason to look at those files.
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        git(dir, Some(&index), &["read-tree", new])?;
        set_entries(dir, Some(&index), kept.iter().map(|change| (change.path.as_str(), change.old.as_ref())))?;
        let partial = git(dir, Some(&index), &["write-tree"])?;
        git(dir, None, &["read-tree", "-m", "-u", old, partial.trim()])?;
        // Unstaged files become edits against `new`. What the operator staged
        // stays staged.
        set_entries(dir, None, kept.iter()
            .filter(|change| !staged.iter().any(|path| intersects(path, &change.path)))
            .map(|change| (change.path.as_str(), change.new.as_ref())))?;

        let names = kept.iter().map(|change| Self::visible_git_label(&change.path)).collect::<Vec<_>>().join(", ");
        self.push_checkout_note(format!(
            "\nMain checkout: {target} advanced {} -> {} and your own version of {names} was left \
             as it is. Compare with the merged version before committing it.",
            short_tip(old), short_tip(new),
        ));
        Ok(())
    }
}
