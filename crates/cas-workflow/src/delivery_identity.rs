//! One delivery's identity against its current target, for every merge gate.
//!
//! Its own effect is the source's diff from its merge-base with the target, so
//! the target's own movement is never charged to it. Once it has landed, the
//! target is read as it stood before the landing
//! ([`crate::qa_evidence::delivery_range`]), and a landing that dropped or
//! superseded content does not shrink what the delivery changed. Its surface
//! fingerprint hashes the rendered files of the tree its merge produces, so
//! evidence bound to the pair survives a target move that leaves both alone.
//! [`effect_stands`] judges a delivery's change to one path against a later target.
use crate::git_evidence::measurement::CommandExt as _;
use crate::account_registry::RootAccountHost;
use crate::backlog_hygiene::TaskWorkflowHooks;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Output;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) enum ContentBoundary {
    Delivery,
    Recorded(String),
    AttributedCommit,
}

#[derive(Clone)]
pub struct DeliveryIdentity {
    /// Where the delivery's own change starts.
    pub base: String,
    /// Paths the delivery itself changes.
    pub paths: Vec<String>,
    repo: PathBuf,
    pub(crate) source: String,
    pub(crate) target: String,
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_string())
}

impl DeliveryIdentity {
    /// `target` is a branch, read at its freshest ref, or a commit.
    /// `recorded_base` bounds only a delivery that landed without a merge
    /// commit. `None` when Git cannot bound the delivery.
    pub fn measure(repo: &Path, source: &str, target: &str, recorded_base: Option<&str>) -> Option<Self> {
        let target = RootAccountHost::freshest_target_ref(repo, target);
        let (before, _) = crate::qa_evidence::delivery_range(repo, source, &target, recorded_base)?;
        let base = git(repo, &["merge-base", &before, source])?;
        Self::from_base(repo, source, &target, base)
    }

    /// Content gates use the same source boundary as review gates. A task's
    /// attributed first-parent range is already bounded by its caller and must
    /// retain that boundary, including when later task commits replaced it.
    pub(crate) fn for_content(repo: &Path, source: &str, target: &str, boundary: &ContentBoundary) -> Option<Self> {
        let source = git(repo, &["rev-parse", "--verify", &format!("{source}^{{commit}}")])?;
        let target = git(repo, &["rev-parse", "--verify", &format!("{target}^{{commit}}")])?;
        match boundary {
            ContentBoundary::Recorded(base) => {
                let base = git(repo, &["rev-parse", "--verify", &format!("{base}^{{commit}}")])?;
                Self::from_base(repo, &source, &target, base)
            }
            ContentBoundary::AttributedCommit => {
                let base = git(repo, &["rev-parse", "--verify", &format!("{source}^1")])?;
                Self::from_base(repo, &source, &target, base)
            }
            ContentBoundary::Delivery => {
                let identity = Self::measure(repo, &source, &target, None)?;
                let merge = git(repo, &["rev-parse", "--verify", &format!("{source}^2")]).is_some();
                if merge && changed_paths(repo, &format!("{source}^1"), &source)?.is_empty() {
                    return None;
                }
                if !identity.paths.is_empty() || merge {
                    return Some(identity);
                }
                let parent = git(repo, &["rev-parse", "--verify", &format!("{source}^1")])?;
                let final_change = Self::from_base(repo, &source, &target, parent)?;
                Some(if final_change.paths.iter().all(|path| matches!(tree_entry(repo, &source, path), Ok(None))) {
                    final_change
                } else {
                    identity
                })
            }
        }
    }

    fn from_base(repo: &Path, source: &str, target: &str, base: String) -> Option<Self> {
        let paths = changed_paths(repo, &base, source)?;
        Some(Self { base, paths, repo: repo.to_path_buf(), source: source.to_owned(), target: target.to_owned() })
    }

    /// The patch id of the delivery's own change, without generated artifacts: two tips with
    /// the same effect carry the same reviewed source.
    pub fn effect(&self) -> Option<String> {
        crate::qa_pass::source_patch_id(&self.repo, &self.source, &self.base)
    }

    /// One hash over every rendered-surface file in the tree that merging the
    /// source into the target produces. `None` when they do not merge cleanly.
    pub fn surface_fingerprint(&self, qa: &crate::config::QaConfig) -> Option<String> {
        let tree = merged_tree(&self.repo, &self.target, &self.source)?;
        let listing = git(&self.repo, &["-c", "core.quotepath=off", "ls-tree", "-r", &tree])?;
        let entries: Vec<(&str, String)> = listing
            .lines()
            .filter_map(|line| Some((line, line.split_once('\t')?.1.to_owned())))
            .collect();
        let paths: Vec<String> = entries.iter().map(|(_, path)| path.clone()).collect();
        let rendered: HashSet<String> = crate::qa_pass::rendered_surface_paths(qa, &paths).into_iter().collect();
        let mut hash = Sha256::new();
        for (line, _) in entries.iter().filter(|(_, path)| rendered.contains(path)) {
            hash.update(line.as_bytes());
            hash.update(b"\n");
        }
        Some(format!("{:x}", hash.finalize()))
    }
}

/// The tree that merging `source` into `target` produces; `None` when they do not merge cleanly.
pub fn merged_tree(repo: &Path, target: &str, source: &str) -> Option<String> {
    git(repo, &["merge-tree", "--write-tree", target, source])
}

/// Changed paths between two trees or commits, including deletions.
pub(crate) fn changed_paths(repo: &Path, before: &str, after: &str) -> Option<Vec<String>> {
    let output = run(repo, &["diff", "--name-only", "--no-renames", "-z", before, after, "--"]).ok()?;
    if !output.status.success() { return None; }
    let diff = String::from_utf8(output.stdout).ok()?;
    Some(diff.split_terminator('\0').map(str::to_owned).collect())
}

fn run(repo: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git").arg("-C").arg(repo).args(args).measurement_output().map_err(|error| error.to_string())
}

fn tree_entry(repo: &Path, revision: &str, path: &str) -> Result<Option<(u32, String)>, String> {
    let found = run(repo, &["ls-tree", "--full-tree", "-z", revision, "--", path])?;
    if !found.status.success() {
        return Err(format!("Git could not read `{revision}`"));
    }
    if found.stdout.is_empty() { return Ok(None); }
    let entry = String::from_utf8_lossy(&found.stdout);
    let mut fields = entry.split('\t').next().unwrap_or_default().split_whitespace();
    let (Some(mode), Some(_kind), Some(oid)) = (fields.next(), fields.next(), fields.next()) else {
        return Err(format!("Git could not read tree entry `{revision}:{path}`"));
    };
    let mode = u32::from_str_radix(mode, 8).map_err(|error| error.to_string())?;
    Ok(Some((mode, oid.to_owned())))
}

fn blob_text(repo: &Path, oid: &str) -> Result<Option<String>, String> {
    let output = run(repo, &["cat-file", "blob", oid])?;
    if !output.status.success() {
        return Err(format!("Git could not read blob `{oid}`"));
    }
    Ok((!output.stdout.contains(&0)).then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

fn line_counts(text: &str) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for line in text.lines() {
        *counts.entry(line).or_insert(0) += 1;
    }
    counts
}

/// A positive line-ownership proof cannot retain content while losing a
/// delivered mode change at its resolved target path.
pub(crate) fn mode_effect_stands(repo: &Path, parent: &str, delivery: &str, target: &str, path: &str, target_path: &str) -> Result<bool, String> {
    type Key = (PathBuf, String, String, String, String, String);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<Key, bool>>> = std::sync::OnceLock::new();
    let immutable = [parent, delivery, target].iter().all(|value|
        matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let key = (repo.to_path_buf(), parent.into(), delivery.into(), target.into(), path.into(), target_path.into());
    let cache = CACHE.get_or_init(Default::default);
    if immutable && let Some(stands) = cache.lock().ok().and_then(|cache| cache.get(&key).copied()) {
        return Ok(stands);
    }
    let stands = mode_effect_stands_uncached(repo, parent, delivery, target, path, target_path)?;
    if immutable && let Ok(mut cache) = cache.lock() {
        if cache.len() >= 4096 { cache.clear(); }
        cache.insert(key, stands);
    }
    Ok(stands)
}

fn mode_effect_stands_uncached(repo: &Path, parent: &str, delivery: &str, target: &str, path: &str, target_path: &str) -> Result<bool, String> {
    let Some((target_mode, _)) = tree_entry(repo, target, target_path)? else { return Ok(false); };
    let diff = run(repo, &["diff", "--raw", "--no-renames", "-z", parent, delivery, "--", path])?;
    if !diff.status.success() { return Err("Git could not measure delivered modes".into()); }
    if diff.stdout.is_empty() { return Ok(true); }
    let raw = String::from_utf8_lossy(&diff.stdout);
    let mut fields = raw.split('\0').next().unwrap_or_default().split_whitespace();
    let (Some(before), Some(delivered)) = (fields.next(), fields.next()) else {
        return Err("Git returned an unreadable delivered mode change".into());
    };
    let before = before.trim_start_matches(':');
    if before == "000000" || before == delivered || delivered == "000000" { return Ok(true); }
    let delivered = u32::from_str_radix(delivered, 8).map_err(|error| error.to_string())?;
    Ok(target_mode == delivered)
}

/// Whether what `delivery` changed in `path` since `parent` still stands in `target`. The
/// delivery's own effect is the lines whose count it moved; it stands while the target keeps each
/// one on the delivered side, wherever the lines now sit and whatever has been rewritten around
/// them. Lines with a letter or digit decide; a delivery that moved only others is judged by them.
/// Delivered mode changes must also survive. An absent or binary path stands
/// only as the delivery left it.
pub fn effect_stands(repo: &Path, parent: &str, delivery: &str, target: &str, path: &str) -> Result<bool, String> {
    effect_stands_at(repo, parent, delivery, target, path, path)
}

pub(crate) fn effect_stands_at(repo: &Path, parent: &str, delivery: &str, target: &str, path: &str, target_path: &str) -> Result<bool, String> {
    let (before, delivered, now) = (tree_entry(repo, parent, path)?, tree_entry(repo, delivery, path)?, tree_entry(repo, target, target_path)?);
    let mode = |entry: &Option<(u32, String)>| entry.as_ref().map(|(mode, _)| *mode);
    let mode_changed = before.is_some() && mode(&before) != mode(&delivered);
    if mode_changed && mode(&delivered) != mode(&now) {
        return Ok(false);
    }
    let (before, delivered, now) = (before.map(|(_, oid)| oid), delivered.map(|(_, oid)| oid), now.map(|(_, oid)| oid));
    if delivered == now {
        return Ok(true);
    }
    let (Some(before), Some(delivered), Some(now)) = (before, delivered, now) else { return Ok(false) };
    if before == delivered { return Ok(mode_changed); }
    let (Some(before), Some(delivered), Some(now)) =
        (blob_text(repo, &before)?, blob_text(repo, &delivered)?, blob_text(repo, &now)?)
    else {
        return Ok(false);
    };
    let (before, delivered, now) = (line_counts(&before), line_counts(&delivered), line_counts(&now));
    let count = |counts: &HashMap<&str, usize>, line: &str| counts.get(line).copied().unwrap_or(0);
    let moved: HashSet<&str> = before.keys().chain(delivered.keys()).copied()
        .filter(|line| count(&before, line) != count(&delivered, line))
        .collect();
    let lettered: Vec<&str> = moved.iter().copied().filter(|line| line.chars().any(char::is_alphanumeric)).collect();
    let judged: Vec<&str> = if lettered.is_empty() { moved.iter().copied().collect() } else { lettered };
    Ok(!judged.is_empty() && judged.iter().all(|line| {
        let delivered_count = count(&delivered, line);
        if delivered_count > count(&before, line) { count(&now, line) >= delivered_count } else { count(&now, line) <= delivered_count }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The epic's incident: walked UI deliveries were voided when a merge that
    /// touched no rendered file moved the target.
    #[test]
    fn identity_survives_a_target_move_that_leaves_the_surface_alone() {
        let repo = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("git").arg("-C").arg(repo.path()).args(args).output().unwrap();
            assert!(output.status.success(), "{args:?}");
        };
        let commit = |branch: &str, path: &str| {
            run(&["checkout", "-q", branch]);
            let file = repo.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, path).unwrap();
            run(&["add", "-A"]);
            run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", path]);
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "seed"]);
        run(&["branch", "lane"]);
        commit("lane", "hub-web/src/card.ts");
        let qa = crate::config::QaConfig {
            user_facing_paths: vec!["hub-web/**".into(), "!hub-web/dist/**".into()],
            ..Default::default()
        };
        let measure = || {
            let identity = DeliveryIdentity::measure(repo.path(), "lane", "main", None).unwrap();
            (identity.paths.clone(), identity.surface_fingerprint(&qa).unwrap())
        };
        let walked = measure();
        assert_eq!(walked.0, ["hub-web/src/card.ts"]);

        commit("main", "cas-cli/src/hooks/guard.rs");
        commit("main", "hub-web/dist/app.js");
        assert_eq!(measure(), walked);

        commit("main", "hub-web/src/other.ts");
        let moved = measure();
        assert_eq!(moved.0, walked.0);
        assert_ne!(moved.1, walked.1);
    }
}
