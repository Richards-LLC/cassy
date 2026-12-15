//! Regenerated build artifacts, promoted fragments and target-identical delivered paths.
use super::*;

/// Per-task close-time guard: reject `task.close` when the worker's
/// `factory/<assignee>` branch carries commits not present on the
/// parent epic branch.
///
/// Runs before the close review policy; consequently
/// `supervisor_override=true` cannot skip it. This is a data-state
/// guard, not a review gate — a reviewed-but-unmerged branch is
/// still stranded work, and the entire point of the cas-95ce/cas-754b
/// scoping decision is that there is no escape hatch (an escape
/// hatch would let the same workaround pattern persist that motivated
/// the EPIC).
///
/// Skipped (Proceed) when:
/// - `task.task_type == Epic` — epic close is already covered by
///   [`check_unmerged_epic_branches`] at the epic-id branch namespace.
/// - `task.assignee.is_none()` — orphaned task; nothing to check.
/// - A branch-less local-only legacy store has no delivery anchor.
///   Its later zero-commit and proof gates decide the delivery requirement.
///
/// A branch missing both locally and on origin is never assigned a commit
/// count. Cleared no-code tasks use external_ref proof; recorded code anchors
/// and validated receipts remain binding. Other remote-backed missing-ref
/// cases return Unresolved, without a merge preflight or parking mutation.
///
/// Rejects (Reject) when the factory branch has > 0 commits not on
/// `parent_branch`. The error message includes the stranded count,
/// the factory branch name, the parent branch name, and explicit
/// remediation steps.
///
/// `_req` is intentionally unused — supervisor_override does not affect
/// this guard. It is carried through so the call signature remains stable
/// for close-path callers and the structural placement is self-documenting.
///
/// ## cas-4b3f: anchored to the task's own commits, not branch HEAD
///
/// `count_unmerged_factory_commits` is always evaluated against a
/// *commit-ish*, not necessarily the branch name. When
/// `task.deliverables.factory_branch_anchor` is set (recorded by the
/// caller the FIRST time this gate rejected this specific task — see
/// `park_task_awaiting_merge`) and that sha still resolves in this
/// repo, it is used instead of the live `factory/<assignee>` HEAD.
///
/// Without this, a worker who starts a second task on the same
/// `factory/<assignee>` branch before the first task's commits are
/// merged re-strands the first task on every retry: the second task's
/// unmerged commits ride along on branch HEAD and the gate can't tell
/// them apart from the first task's own (already-merged) work. See
/// BUG-close-guard-branch-head-not-task-commits.md.
///
/// ## cas-cf64: the anchor is trusted ONLY while `status == AwaitingMerge`
///
/// An anchor is written exactly once, by `park_task_awaiting_merge`, which
/// sets `status = AwaitingMerge` in the SAME update — so in the intended
/// lifecycle an anchor is never present without that status. This is a
/// defense-in-depth guard against a data anomaly (for example, a legacy
/// stale anchor that predates the task-store invariant): if `status` isn't
/// `AwaitingMerge`, an existing anchor value is ignored and the gate falls
/// back to the live branch name, matching first-attempt behavior.
///
/// ## cas-2938: squash-equivalent convergence (content + live-ref)
///
/// The parked anchor is a *historical* commit-ish. GitHub squash-merge
/// rewrites the factory tip A into a new integration tip B that does not
/// have A as an ancestor, so raw ancestry against A never clears.
///
/// When the gate is evaluating a trusted AwaitingMerge anchor and that
/// anchor still looks stranded by rev-list ancestry, two secondary
/// signals may clear the gate without deleting the historical anchor:
///
/// 1. **Content / tip-tree reachability** — the anchor tip's tree object
///    is reachable from the parent (or `origin/<parent>`). Clean squash
///    of one or many commits produces a tip tree identical to the
///    pre-squash factory tip; this also preserves cas-4b3f serial-task
///    protection after squash (task A can close while task B's later
///    unmerged commits ride on the live factory HEAD).
/// 2. **Live-ref convergence** — the live `factory/<assignee>` tip is
///    **known** to have zero commits not on the parent, via
///    [`known_unmerged_factory_commits`] → [`KnownUnmergedCount::KnownZero`]
///    (never the fail-open `count_unmerged_factory_commits == 0`). Covers
///    conflict-resolved squashes whose tip tree differs from A after the
///    worker force-aligns the factory ref to the integration tip. Missing
///    refs / merge-base / rev-list failure are `Unknown` and do not clear
///    the gate. Cannot mask later unmerged serial work (KnownPositive).
///
/// ## cas-5485: stale pre-rebase factory SHA
///
/// A normal `git rebase` rewrites parked tip A → A' (new SHA). The first
/// park still stores A. After A' is integrated, ancestry against A never
/// clears. Secondary acceptance (fail-closed):
///
/// 1. **Tip-tree reachability** of A on parent (identical tip tree).
/// 2. **Live tip KnownZero** — factory HEAD fully integrated (no later
///    unmerged work). Does not help when serial task B advanced HEAD.
/// 3. **Cherry-equivalent patches of A on parent** — `git cherry` reports
///    every commit unique to A as equivalent (`-`) on parent/origin. This
///    is the task-specific proof for the rebased form A': it does **not**
///    require live HEAD to be zero-ahead, so serial B cannot mask or
///    satisfy task A. Unknown/failed cherry → not integrated (fail closed).
/// cas-a844: does the worker's factory branch have a genuine git merge
/// conflict against `parent_branch` — as opposed to simply carrying commits
/// not yet merged? Delegates to `GitOperations::preflight_merge_conflicts`
/// (bright-gopher-20's cas-e18f helper), which runs `git merge-tree
/// --write-tree` — it computes the merge purely in-memory and never touches
/// the working tree or index, so it's safe to call from this read-only
/// close-time gate.
///
/// Returns the conflicting file paths when the check succeeds (empty =
/// cleanly mergeable). Evaluation failures remain errors so the caller can
/// distinguish "clean" from "unknown" and keep the task's rework exit open.
/// Named paths beat a bare boolean: they're exactly what a
/// worker needs to go resolve the conflict, and what a supervisor needs to
/// judge severity, without either party re-running the check by hand.
pub(crate) fn factory_branch_merge_conflict_paths(
    repo_path: &std::path::Path,
    parent_branch: &str,
    factory_branch: &str,
) -> Result<Vec<String>, crate::worktree::GitError> {
    crate::worktree::GitOperations::new(repo_path.to_path_buf())
        .preflight_merge_conflicts(&freshest_target_ref(repo_path, parent_branch), factory_branch)
}

/// cas-baf7: committed build output that is regenerated from source, never
/// merged line by line. `hub-web/dist/**` is the Commander bundle; a project
/// may mark any other output `linguist-generated` in `.gitattributes`.
pub(super) fn regenerable_build_artifact(repo_path: &std::path::Path, path: &str) -> bool {
    if path != REFERENCE_HISTORY_LEDGER && crate::qa_pass::is_generated_artifact(path) {
        return true;
    }
    crate::bounded_process::Command::new("git")
        .args(["check-attr", "linguist-generated", "--", path])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| {
            let line = String::from_utf8_lossy(&output.stdout);
            matches!(line.trim().rsplit(": ").next(), Some("set" | "true"))
        })
}

/// cas-2ea6: the builtin reference-history ledger and its generator.
pub(super) const REFERENCE_HISTORY_LEDGER: &str = "cas-cli/src/builtins/reference-history.json";
pub(super) const REFERENCE_HISTORY_GENERATOR: &str = "scripts/gen-builtin-reference-history.sh";
pub(super) const REFERENCE_HISTORY_REGEN_SUBJECT: &str = "build(builtins): regenerate reference-history from merged history";

/// The required post-merge ledger refresh cites its generator's task, rather
/// than the worker's. Bind that exception to the actual merge and ledger-only
/// diff; ordinary source commits cannot borrow the generator's attribution.
pub(super) fn is_reference_history_regeneration(repo: &std::path::Path, commit: &str) -> bool {
    let Ok(metadata) = git_stdout_lines(repo, &["show", "-s", "--format=%P%x1f%B", commit]) else {
        return false;
    };
    let metadata = metadata.join("\n");
    let Some((parents, message)) = metadata.split_once('\u{1f}') else {
        return false;
    };
    let parents: Vec<_> = parents.split_whitespace().collect();
    let [merged] = parents.as_slice() else { return false; };
    if message != format!("{REFERENCE_HISTORY_REGEN_SUBJECT}\nRebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-fb11).", &merged[..9]) {
        return false;
    }
    git_stdout_lines(repo, &["rev-list", "--parents", "-n", "1", merged])
        .is_ok_and(|lines| lines.len() == 1 && lines[0].split_whitespace().count() == 3)
        && git_stdout_lines(repo, &["diff", "--name-only", "--no-renames", merged, commit, "--"])
            .is_ok_and(|paths| paths == [REFERENCE_HISTORY_LEDGER])
}
#[derive(serde::Deserialize)]
pub(super) struct ReferenceHistory {
    pub(super) version: u64,
    pub(super) files: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    #[serde(flatten)]
    pub(super) metadata: std::collections::BTreeMap<String, serde_json::Value>,
}

pub(super) fn parse_reference_history(bytes: &[u8]) -> Result<ReferenceHistory, String> {
    let history: ReferenceHistory =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if history.version != 1 {
        return Err(format!("unsupported reference history version {}", history.version));
    }
    Ok(history)
}

/// cas-2ea6: the most a keyed regeneration may take inside a close gate. A
/// few keys took about 1 s on cas-src (40 keys: 6 s); a whole-history run
/// takes about 30 s, which no close gate can spend.
pub(super) const REFERENCE_HISTORY_CAP: std::time::Duration = std::time::Duration::from_secs(15);

/// cas-2ea6: the ledger is derived from git history, so a lane's copy can
/// carry hashes of versions that never reached the target (the cas-9dee
/// shape). It is delivered when, for every key whose delivered hashes the
/// target lacks, the target's entry equals a fresh run of the target's own
/// generator for that key at the target (`--rev --only`). A target entry that
/// differs from that run stays dropped, and so does an undecidable run (an
/// older generator, the gate's deadline). Returns the acceptance note and the
/// paths that remain dropped.
pub(super) fn without_regenerated_ledger(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: Vec<String>,
) -> (Option<String>, Vec<String>) {
    if !paths.iter().any(|path| path == REFERENCE_HISTORY_LEDGER) {
        return (None, paths);
    }
    let origin = format!("origin/{parent_branch}");
    let target_ref = if git_ref_exists(repo_path, &origin) && git_commit_is_ancestor(repo_path, anchor, &origin) {
        origin
    } else {
        parent_branch.to_string()
    };
    let Some(target) = resolve_branch_sha(repo_path, &format!("{target_ref}^{{commit}}")) else {
        return (None, paths);
    };
    let Some(keys) = dropped_ledger_keys_regenerate(repo_path, anchor, &target) else {
        return (None, paths);
    };
    let note = format!(
        "{REFERENCE_HISTORY_LEDGER} entries {} on `{target_ref}` equal a fresh {REFERENCE_HISTORY_GENERATOR} run at {}; lane-only hashes are absent from that regenerated target catalog, not a drop (cas-2ea6)",
        keys.join(", "),
        &target[..target.len().min(12)],
    );
    (Some(note), paths.into_iter().filter(|path| path != REFERENCE_HISTORY_LEDGER).collect())
}

/// cas-7f95: `scripts/release.sh` folds each `changelog.d/<task>.md` fragment
/// into CHANGELOG.md and deletes the file in its `release: vX.Y.Z` commit, so
/// a delivery closing after a release no longer finds its fragment. A
/// fragment named in the delivered path was promoted, not dropped, when the
/// commit that deleted it on the target is a release commit that added every
/// entry line of the fragment to CHANGELOG.md, and the target still has them.
/// Headings are not compared: promotion merges same-title headings.
pub(super) fn without_promoted_changelog_fragments(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: Vec<String>,
    owners: &[&str],
) -> (Option<String>, Vec<String>) {
    type Key = (std::path::PathBuf, String, String, Vec<String>, Vec<String>);
    type Value = (Option<String>, Vec<String>);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Key, Value>>> = std::sync::OnceLock::new();
    let immutable = delivery_git::oid(anchor) && delivery_git::oid(parent_branch);
    let key = (repo_path.to_path_buf(), anchor.to_string(), parent_branch.to_string(), paths.clone(),
        owners.iter().map(|owner| owner.to_string()).collect());
    let cache = CACHE.get_or_init(Default::default);
    if immutable && let Some(value) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return value;
    }
    let value = without_promoted_changelog_fragments_uncached(repo_path, anchor, parent_branch, paths, owners);
    // A positive promotion is backed by immutable Git objects. A failure may
    // be a transient read/deadline error, so leave it retryable.
    if immutable && value.0.is_some() && let Ok(mut cache) = cache.lock() {
        if cache.len() >= 4096 { cache.clear(); }
        cache.insert(key, value.clone());
    }
    value
}

pub(super) fn without_promoted_changelog_fragments_uncached(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: Vec<String>,
    owners: &[&str],
) -> (Option<String>, Vec<String>) {
    let owned = |path: &str| {
        path.strip_prefix("changelog.d/")
            .and_then(|name| name.strip_suffix(".md"))
            .is_some_and(|owner| owners.contains(&owner))
    };
    if !paths.iter().any(|path| owned(path)) {
        return (None, paths);
    }
    let local_target = parent_branch.strip_prefix("origin/").unwrap_or(parent_branch);
    let origin = if parent_branch.starts_with("origin/") {
        parent_branch.to_string()
    } else {
        format!("origin/{parent_branch}")
    };
    let target_ref = if git_ref_exists(repo_path, &origin) && git_commit_is_ancestor(repo_path, anchor, &origin) {
        origin
    } else {
        local_target.to_string()
    };
    let git_text = |args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo_path)
            .measurement_output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let Some(changelog) = git_text(&["show", &format!("{target_ref}:CHANGELOG.md")]) else {
        return (None, paths);
    };
    let mut current = std::collections::HashSet::new();
    let mut in_released_version = false;
    for line in changelog.lines() {
        if line.starts_with("## [") {
            in_released_version = released_version_heading(line);
        } else if in_released_version {
            current.insert(line.trim_end());
        }
    }
    let is_release = |subject: &str| {
        subject.trim().strip_prefix("release: v").is_some_and(|version| {
            let parts: Vec<&str> = version.split('.').collect();
            parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
    };
    let mut promoted = Vec::new();
    let remaining = paths
        .into_iter()
        .filter(|path| {
            if !owned(path) {
                return true;
            }
            let Some(body) = git_text(&["show", &format!("{anchor}:{path}")]) else {
                return true;
            };
            let entries: Vec<&str> = body
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
                .collect();
            // Default path simplification hides the release when the train is
            // merged into a target that never held the fragment (cas-2fe8).
            let Some(release) = git_text(&["log", "--full-history", "-1", "--format=%H", "--diff-filter=D", &target_ref, "--", path])
                .map(|sha| sha.trim().to_string())
                .filter(|sha| !sha.is_empty())
            else {
                return true;
            };
            if !git_text(&["log", "-1", "--format=%s", &release]).is_some_and(|subject| is_release(&subject)) {
                return true;
            }
            // Only lines this release commit added to CHANGELOG.md count; an
            // older section holding the same text is not this promotion.
            let Some(diff) = git_text(&["diff", "--no-color", "--unified=0", &format!("{release}^1"), &release, "--", "CHANGELOG.md"]) else {
                return true;
            };
            let added: std::collections::HashSet<&str> = diff
                .lines()
                .filter(|line| !line.starts_with("+++"))
                .filter_map(|line| line.strip_prefix('+'))
                .map(str::trim_end)
                .collect();
            if entries.is_empty() || !entries.iter().all(|line| added.contains(line) && current.contains(line)) {
                return true;
            }
            promoted.push(format!("{path} by {}", &release[..release.len().min(12)]));
            false
        })
        .collect();
    if promoted.is_empty() {
        return (None, remaining);
    }
    (
        Some(format!(
            "changelog fragment {} was promoted into CHANGELOG.md on `{target_ref}` by its release commit, not dropped (cas-7f95)",
            promoted.join(", ")
        )),
        remaining,
    )
}

/// The release compiler consumes owned overview/bug-family fragments just as
/// it consumes changelog fragments. Prove the actual folded bytes at both the
/// deleting release and the current target; a path or release subject alone
/// cannot excuse a deletion.
pub(super) fn without_promoted_doc_fragments(
    repo: &std::path::Path, anchor: &str, target: &str, paths: Vec<String>, owners: &[&str],
) -> (Option<String>, Vec<String>) {
    type Key = (std::path::PathBuf, String, String, Vec<String>, Vec<String>);
    type Value = (Option<String>, Vec<String>);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Key, Value>>> = std::sync::OnceLock::new();
    let immutable = delivery_git::oid(anchor) && delivery_git::oid(target);
    let key = (repo.to_path_buf(), anchor.to_string(), target.to_string(), paths.clone(),
        owners.iter().map(|owner| owner.to_string()).collect());
    let cache = CACHE.get_or_init(Default::default);
    if immutable && let Some(value) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return value;
    }
    let value = without_promoted_doc_fragments_uncached(repo, anchor, target, paths, owners);
    // A positive promotion is backed by immutable Git objects. A failure may
    // be a transient read/deadline error, so leave it retryable.
    if immutable && value.0.is_some() && let Ok(mut cache) = cache.lock() {
        if cache.len() >= 4096 { cache.clear(); }
        cache.insert(key, value.clone());
    }
    value
}

pub(super) fn without_promoted_doc_fragments_uncached(
    repo: &std::path::Path, anchor: &str, target: &str, paths: Vec<String>, owners: &[&str],
) -> (Option<String>, Vec<String>) {
    let text = |rev: &str, path: &str| {
        crate::bounded_process::Command::new("git").args(["show", &format!("{rev}:{path}")])
            .current_dir(repo).measurement_output().ok()
            .filter(|out| out.status.success()).and_then(|out| String::from_utf8(out.stdout).ok())
    };
    let mut promoted = Vec::new();
    let remaining = paths.into_iter().filter(|path| {
        let overview = path.strip_prefix("docs/product-overview.d/")
            .and_then(|name| name.strip_suffix(".md"))
            .is_some_and(|owner| owners.contains(&owner));
        let family = path.strip_prefix("docs/qa/bug-families/")
            .filter(|name| !name.contains('/'))
            .and_then(|name| name.strip_suffix(".yaml").or_else(|| name.strip_suffix(".yml")));
        if (!overview && family.is_none()) || text(target, path).is_some() { return true; }
        let Some(body) = text(anchor, path) else { return true; };
        let value = serde_yaml::from_str::<serde_yaml::Value>(&body).ok();
        if !overview && !value.as_ref().is_some_and(|value| {
            ["tasks", "fixed_by"].iter().any(|field| value.get(*field).and_then(serde_yaml::Value::as_sequence)
                .is_some_and(|ids| ids.iter().filter_map(serde_yaml::Value::as_str).any(|id| owners.contains(&id))))
        }) { return true; }
        let Ok(deletions) = git_stdout_lines(repo, &["log", "--full-history", "-1", "--format=%H", "--diff-filter=D", target, "--", path]) else { return true; };
        let Some(release) = deletions.first().filter(|sha| !sha.is_empty()) else { return true; };
        let subject = git_stdout_lines(repo, &["show", "-s", "--format=%s", release]).ok();
        let is_release = subject.as_ref().and_then(|lines| lines.first()).and_then(|s| s.strip_prefix("release: v"))
            .is_some_and(|version| {
                let parts: Vec<_> = version.split('.').collect();
                parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            });
        if !is_release || !git_commit_is_ancestor(repo, anchor, release) { return true; }
        // An overview fragment expires at its release; only a bug family is folded.
        if let Some(key) = family {
            let aggregate = "docs/qa/journeys.yaml";
            let (Some(folded), Some(current)) = (text(release, aggregate), text(target, aggregate)) else { return true; };
            let value = value.unwrap();
            let yaml = |body: &str| serde_yaml::from_str::<serde_yaml::Value>(body).ok();
            let at_key = |body: &str| yaml(body).and_then(|v| v.get("bug_families").and_then(|v| v.get(key)).cloned());
            let folded = at_key(&folded).as_ref() == Some(&value) && at_key(&current).as_ref() == Some(&value)
                && text(&format!("{release}^1"), aggregate).and_then(|before| at_key(&before)).as_ref() != Some(&value);
            if !folded { return true; }
        }
        promoted.push(path.to_string());
        false
    }).collect();
    let note = (!promoted.is_empty()).then(|| format!("Owned doc fragments folded by a release and retained on {target}: {}", promoted.join(", ")));
    (note, remaining)
}

pub(super) fn released_version_heading(line: &str) -> bool {
    let Some(version) = line
        .strip_prefix("## [")
        .and_then(|line| line.split_once("] - ").map(|(version, _)| version))
    else {
        return false;
    };
    let components: Vec<_> = version.split('.').collect();
    components.len() == 3
        && components.iter().all(|component| {
            !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub(super) type PromotionNotes = std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>;

thread_local! {
    pub(super) static PROMOTION_NOTES: std::cell::RefCell<Option<PromotionNotes>> = const { std::cell::RefCell::new(None) };
}

/// Keep shared presence probes read-only while carrying their promotion
/// evidence back to the close gate that owns the persisted task note.
pub(super) struct PromotionAudit {
    pub(super) notes: Option<PromotionNotes>,
    pub(super) previous: Option<PromotionNotes>,
}

impl PromotionAudit {
    pub(super) fn new() -> Self {
        Self::inherit(Some(Default::default()))
    }

    pub(super) fn current() -> Option<PromotionNotes> {
        PROMOTION_NOTES.with(|notes| notes.borrow().clone())
    }

    pub(super) fn inherit(notes: Option<PromotionNotes>) -> Self {
        let previous = PROMOTION_NOTES.with(|current| current.replace(notes.clone()));
        Self { notes, previous }
    }

    pub(super) fn record(note: String) {
        if let Some(notes) = Self::current() {
            notes.lock().unwrap().insert(note);
        }
    }

    pub(super) fn note(&self) -> Option<String> {
        let notes = self.notes.as_ref()?.lock().unwrap();
        (!notes.is_empty()).then(|| notes.iter().cloned().collect::<Vec<_>>().join("; "))
    }
}

impl Drop for PromotionAudit {
    fn drop(&mut self) {
        PROMOTION_NOTES.with(|notes| notes.replace(self.previous.take()));
    }
}

/// The history-derived ledger drop exception and its audit note.
pub(super) fn without_regenerated_history(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: Vec<String>,
) -> (Option<String>, Vec<String>) {
    let (ledger, paths) = without_regenerated_ledger(repo_path, anchor, parent_branch, paths);
    (ledger, paths)
}

/// cas-2ea6: the ledger keys whose `anchor` hashes `target` lacks, when each
/// of their `target` entries equals the target generator's `--rev --only`
/// run. `None` when the drop must stand or cannot be decided.
pub(super) fn dropped_ledger_keys_regenerate(
    repo_path: &std::path::Path,
    anchor: &str,
    target: &str,
) -> Option<Vec<String>> {
    let show = |revision: &str, path: &str| {
        crate::bounded_process::Command::new("git")
            .args(["show", &format!("{revision}:{path}")])
            .current_dir(repo_path)
            .measurement_output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
    };
    let delivered = parse_reference_history(&show(anchor, REFERENCE_HISTORY_LEDGER)?).ok()?.files;
    let landed = parse_reference_history(&show(target, REFERENCE_HISTORY_LEDGER)?).ok()?.files;
    let dropped: Vec<String> = delivered
        .iter()
        .filter(|(key, hashes)| landed.get(*key).is_none_or(|kept| !hashes.is_subset(kept)))
        .map(|(key, _)| key.clone())
        .collect();
    if dropped.is_empty() {
        return None;
    }
    // An older generator ignores `--rev`/`--only` and would rewrite the
    // caller's checkout instead: run only one that declares `--only`.
    let generator = show(target, REFERENCE_HISTORY_GENERATOR)?;
    if !String::from_utf8_lossy(&generator).contains("--only)") {
        return None;
    }
    let scratch = tempfile::tempdir().ok()?;
    let script = scratch.path().join("gen-builtin-reference-history.sh");
    let fresh = scratch.path().join("reference-history.json");
    std::fs::write(&script, generator).ok()?;
    let mut command = crate::bounded_process::Command::new("bash");
    command.arg(&script).args(["--rev", target, "--output"]).arg(&fresh).current_dir(repo_path);
    for key in &dropped {
        command.args(["--only", key]);
    }
    let budget = epic_measurement::deadline()
        .map(|deadline| deadline.remaining())
        .unwrap_or(std::time::Duration::MAX)
        .min(REFERENCE_HISTORY_CAP);
    let started = std::time::Instant::now();
    let output = crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(budget),
        std::time::Duration::MAX,
    );
    tracing::info!(
        target: "cas::close",
        stage = "reference_history_regeneration",
        keys = dropped.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        ok = output.as_ref().is_ok_and(|output| output.status.success()),
        "cas-2ea6: keyed reference-history regeneration finished"
    );
    if !output.ok()?.status.success() {
        return None;
    }
    let regenerated = parse_reference_history(&std::fs::read(&fresh).ok()?).ok()?.files;
    dropped
        .iter()
        .all(|key| regenerated.get(key) == landed.get(key))
        .then_some(dropped)
}

/// cas-baf7: the delivery's own non-artifact paths (its source), measured
/// against the anchor's first parent, or its second for a merge anchor.
/// `None` when Git cannot say.
pub(in super::super) fn delivery_source_paths(
    repo_path: &std::path::Path,
    anchor: &str,
) -> Option<Vec<String>> {
    let base = if git_commit_parent_count(repo_path, anchor) >= 2 {
        format!("{anchor}^2")
    } else {
        format!("{anchor}^1")
    };
    let output = crate::bounded_process::Command::new("git")
        .args(["diff", "--name-only", "--no-renames", &base, anchor, "--"])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|path| !path.is_empty() && !regenerable_build_artifact(repo_path, path))
            .map(str::to_string)
            .collect(),
    )
}

/// cas-24d8: a regenerable artifact need not be walked line by line when the
/// delivery carries source. If it is dropped, cas-baf7's rule
/// ([`regenerated_artifact_drop_note`]) accepts it exactly when every other
/// dropped path is an artifact too. Walking a minified bundle through
/// hundreds of rebuilt epic commits was most of a 35s+ child close (cas-cee5
/// replay). Callers record the path as dropped and let that rule decide.
pub(in super::super) fn artifact_left_to_regeneration_rule(
    repo_path: &std::path::Path,
    anchor: &str,
    path: &str,
    carries_source: &std::cell::OnceCell<bool>,
) -> bool {
    regenerable_build_artifact(repo_path, path)
        && *carries_source.get_or_init(|| {
            delivery_source_paths(repo_path, anchor).is_some_and(|source| !source.is_empty())
        })
}

/// cas-baf7: when the only "dropped" paths are regenerable build artifacts,
/// the integration rebuilt them from the merged source of several deliveries
/// (the standard fix for bundle merge conflicts), so minified output can never
/// match one branch verbatim. The delivery still has to carry source, and every
/// source path it delivered was proven present (it is not in `dropped`).
/// Returns the decision note, or `None` when the drop must stand.
pub(crate) fn regenerated_artifact_drop_note(
    repo_path: &std::path::Path,
    anchor: &str,
    dropped: &[String],
) -> Option<String> {
    if dropped.is_empty()
        || !dropped
            .iter()
            .all(|path| regenerable_build_artifact(repo_path, path))
    {
        return None;
    }
    let source = delivery_source_paths(repo_path, anchor)?;
    if source.is_empty() {
        return None;
    }
    Some(format!(
        "only regenerated build artifact path(s) {} differ from delivery `{anchor}`; the target rebuilt them from merged source, and the delivery's source path(s) {} are present on the target (cas-baf7)",
        dropped.join(", "),
        source.join(", "),
    ))
}

pub(super) fn without_regenerated_artifacts(
    repo_path: &std::path::Path,
    paths: Vec<String>,
) -> (Option<String>, Vec<String>) {
    let (artifacts, source): (Vec<_>, Vec<_>) = paths
        .iter()
        .cloned()
        .partition(|path| regenerable_build_artifact(repo_path, path));
    if artifacts.is_empty() || source.is_empty() {
        return (None, paths);
    }
    let note = format!(
        "{} regenerated build artifact path(s) are rebuilt by the target and not measured as dropped content (cas-47c2c)",
        artifacts.len()
    );
    (Some(note), source)
}


/// cas-f38ca: a path the line proof calls dropped is present when the task's
/// final delivered tree holds it byte-for-byte on the target. The delivered
/// tree is the anchor, or the live factory tip when it descends from the
/// anchor and is already reachable on the target (a landing merge that
/// re-synced the epic). The blob must also differ from the task's delivery
/// base: content identical to where the task started (a reverted delivery)
/// is never proof of delivery. Epic accounting sets `include_live_tip=false`
/// to keep the recorded child anchor authoritative after lane reuse. A task-attributed
/// path effect must survive without restoring an imported baseline.
/// Returns the decision note for the accepted
/// paths and the paths that remain dropped; `None` when Git cannot decide.
pub(super) fn target_identical_delivered_paths(
    task: &Task,
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    content_window: Option<&TaskCommitReceiptWindow>,
    content_identity: &TaskCommitIdentity,
    paths: &[String],
    include_live_tip: bool,
) -> Option<(Option<String>, Vec<String>)> {
    let anchor = resolve_branch_sha(repo_path, &format!("{anchor}^{{commit}}"))?;
    let origin = format!("origin/{parent_branch}");
    let target_ref = if git_ref_exists(repo_path, &origin)
        && git_commit_is_ancestor(repo_path, &anchor, &origin)
    {
        origin
    } else {
        parent_branch.to_string()
    };
    let target = resolve_branch_sha(repo_path, &format!("{target_ref}^{{commit}}"))?;
    if !git_commit_is_ancestor(repo_path, &anchor, &target) {
        return None;
    }
    let fallback_window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::DateTime::from_timestamp(0, 0)?,
        task_floor: chrono::DateTime::from_timestamp(0, 0)?,
        basis: "task identity fallback",
        identity: content_identity.clone(),
    };
    let window = content_window.unwrap_or(&fallback_window);
    let base = task_attribution::final_snapshot_delivery_base(repo_path, parent_branch, window, &anchor)?;
    let mut delivered = vec![anchor.clone()];
    if include_live_tip
        && let Some(assignee) = task.assignee.as_deref()
        && let Some(tip) = resolve_branch_sha(
            repo_path,
            &close_measured_factory_branch(repo_path, task, assignee),
        )
        && tip != anchor
        && git_commit_is_ancestor(repo_path, &anchor, &tip)
        && git_commit_is_ancestor(repo_path, &tip, &target)
    {
        delivered.push(tip);
    }
    let mut identical = Vec::new();
    let mut dropped = Vec::new();
    for path in paths {
        let target_blob = tree_path_blob(repo_path, &target, path)?;
        let present = target_blob != tree_path_blob(repo_path, &base, path)?
            && delivered.iter().try_fold(false, |found, commit| {
                Some(found || tree_path_blob(repo_path, commit, path)? == target_blob
                    && task_attribution::final_path_snapshot_proven(repo_path, parent_branch, window, commit, &target, path)?)
            })?;
        if present {
            identical.push(path.clone());
        } else {
            dropped.push(path.clone());
        }
    }
    let note = (!identical.is_empty()).then(|| {
        format!(
            "path(s) {} are byte-identical on the delivered tree ({}) and target `{target}`, and differ from delivery base `{base}`; a task-attributed path effect survives without restoring an imported baseline, so the line proof's missing lines were not this delivery's final content (cas-f38ca, cas-5f0b)",
            identical.join(", "),
            delivered.join(", "),
        )
    });
    Some((note, dropped))
}
