use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use crate::bounded_process::Command;

use serde::Serialize;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct RuleFileDeletion {
    pub path: PathBuf,
    pub location: &'static str,
    pub revision: Option<String>,
}

fn git(root: &Path, args: &[&str], path: &Path) -> io::Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(root)
        .arg("--literal-pathspecs")
        .args(args)
        .arg("--")
        .arg(path)
        .output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

fn deletion(root: &Path, file: &Path) -> io::Result<Option<RuleFileDeletion>> {
    let Ok(path) = file.strip_prefix(root) else {
        return Ok(None);
    };
    if path.components().any(|c| c == Component::ParentDir) {
        return Ok(None);
    }
    if !git(root, &["ls-files", "-z", "--cached"], path)?.is_empty() {
        return Ok((!file.is_file()
            && !git(root, &["ls-files", "-z", "--deleted"], path)?.is_empty())
        .then(|| RuleFileDeletion {
            path: path.into(),
            location: "worktree",
            revision: None,
        }));
    }
    let head = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()?;
    if head.status.code() == Some(1) {
        return Ok(None);
    }
    if !head.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&head.stderr).into_owned(),
        ));
    }
    let staged = !git(
        root,
        &[
            "diff",
            "--cached",
            "--no-renames",
            "--diff-filter=D",
            "--name-only",
            "-z",
        ],
        path,
    )?
    .is_empty();
    if staged && file.is_file() {
        return Ok(None);
    }
    let mut log = vec![
        "log",
        "-1",
        "--first-parent",
        "-m",
        "--no-renames",
        "--no-use-mailmap",
        "--format=%H%x00%an%x00%ae%x00%s",
    ];
    if !staged {
        log.push("--diff-filter=D");
    }
    let metadata = git(root, &log, path)?;
    let metadata = String::from_utf8_lossy(&metadata);
    let mut fields = metadata.trim_end().splitn(4, '\0');
    let (Some(revision), Some(author), Some(email), Some(subject)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Ok(None);
    };
    if !staged && crate::worktree::git::is_managed_sync_commit(author, email, subject) {
        return Ok(None);
    }
    Ok(Some(RuleFileDeletion {
        path: path.into(),
        location: if staged { "index" } else { "commit" },
        revision: Some(revision.into()),
    }))
}

fn keep_receipt(root: &Path, id: &str) -> PathBuf {
    crate::store::SyncingRuleStore::receipt_path(root, id).with_extension("keep.json")
}

pub(crate) fn lock_decision(root: &Path, id: &str) -> io::Result<File> {
    let path =
        crate::store::SyncingRuleStore::receipt_path(root, id).with_extension("decision.lock");
    std::fs::create_dir_all(path.parent().expect("decision lock directory"))?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    Ok(lock)
}

pub(crate) fn pending_deletion(
    root: &Path,
    file: &Path,
    id: &str,
) -> io::Result<Option<RuleFileDeletion>> {
    let Some(repo) = root.ancestors().find(|dir| dir.join(".git").exists()) else {
        return Ok(None);
    };
    let Some(deletion) = deletion(repo, file)? else {
        return Ok(None);
    };
    let Some(revision) = deletion.revision.as_deref() else {
        return Ok(Some(deletion));
    };
    let Some(saved) = std::fs::read(keep_receipt(root, id))
        .ok()
        .and_then(|saved| serde_json::from_slice::<serde_json::Value>(&saved).ok())
    else {
        return Ok(Some(deletion));
    };
    let saved = &saved["deletion"];
    if *saved == serde_json::json!(deletion) {
        return Ok(None);
    }
    if deletion.location == "commit"
        && saved["location"] == "index"
        && saved["path"] == serde_json::json!(deletion.path)
    {
        let before = format!("{revision}^1");
        let prior = git(
            repo,
            &["log", "-1", "--first-parent", "--format=%H", &before],
            &deletion.path,
        )?;
        if saved["revision"] == String::from_utf8_lossy(&prior).trim() {
            return Ok(None);
        }
    }
    Ok(Some(deletion))
}

pub(crate) fn record_keep(root: &Path, id: &str, decision: &serde_json::Value) -> io::Result<()> {
    use std::io::Write;
    let path = keep_receipt(root, id);
    let directory = path.parent().expect("keep receipt directory");
    std::fs::create_dir_all(directory)?;
    let mut receipt = tempfile::NamedTempFile::new_in(directory)?;
    receipt.write_all(&serde_json::to_vec(decision)?)?;
    receipt.persist(path).map_err(|err| err.error)?;
    Ok(())
}
