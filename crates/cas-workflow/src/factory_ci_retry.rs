//! Durable, supervisor-authorized retries of merges refused only for CI or
//! held behind a target's in-flight gate run (GH #2833).
//! The daemon runs these off its control loop. A retry re-enters worktree_merge
//! with the original options, and never grants an override or relaxes its gates.
use crate::landing_line::{LandingLine, ProvenCandidate};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::bounded_process::{Deadline, run_command};
use crate::factory_build_routing::Application;

pub trait CiRetryHooks {
    fn gate_released(&self, root: &Path, request: &Retry) -> bool;
    fn ci_status(&self, root: &Path, request: &Retry) -> CiStatus;
    fn rerun(&self, cwd: &Path, repo: &str, run: &str, failed_only: bool) -> bool;
    /// Re-enter the merge handler as `supervisor`. The future owns its inputs.
    fn merge_checked(
        &self,
        root: &Path,
        request: &Retry,
        supervisor: &cas_types::Agent,
        gate_released: bool,
    ) -> MergeFuture<'_>;
}

/// The merge re-entry [`CiRetryHooks::merge_checked`] returns.
pub type MergeFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<MergeOutcome>> + Send + 'a>>;

pub enum MergeOutcome {
    Pending,
    /// The merge is held on this delivery's own review, whose approval
    /// continues it; the retry has nothing left to wait for.
    Reviewing,
    Held(String),
    Refused(String),
    /// `close_held` is the gate that refused the close after the landing.
    Accepted { queued: bool, close_held: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retry {
    pub task: String,
    pub worktree: String,
    pub branch: String,
    pub sha: String,
    pub ci_sha: String,
    pub target: String,
    pub repo: PathBuf,
    pub supervisor: String,
    pub session: String,
    pub force: bool,
    pub allow_trunk: bool,
    pub cleanup: Option<bool>,
    /// Older intents have no known start time and must be reviewed, not wait
    /// forever or acquire a new lease every time the daemon reads them.
    #[serde(default)]
    pub armed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Bound once while arming. Older or ambiguous intents cannot restart failed jobs.
    #[serde(default)]
    pub delivery: Option<DeliveryRun>,
    /// Cancelled checks for which this intent already requested one replacement.
    /// They can remain the latest checks until the new run appears.
    #[serde(default)]
    pub ci_rerun: Vec<u64>,
    #[serde(default)]
    pub fast_lane: bool,
    /// GH #2833: the target's PR head whose in-flight gate run or QA walk
    /// queued this merge; it lands once that run finishes.
    #[serde(default)]
    pub gate_hold: Option<String>,
    /// GH #2833: set on a gate-held merge with no parked delivery. It resumes
    /// through normal admission bound to `sha`; `task` is then only its key.
    #[serde(default)]
    pub unparked: Option<Unparked>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unparked {
    /// The task the merge request named, if any.
    pub task_id: Option<String>,
}

impl Retry {
    pub fn task_id(&self) -> Option<&str> {
        match &self.unparked {
            Some(unparked) => unparked.task_id.as_deref(),
            None => Some(self.task.as_str()),
        }
    }
}

pub const CI_CANCELLED_STOP: &str =
    "CI was cancelled and no replacement check is running; inspect CI and request the merge again";
pub const CI_PENDING: &str = "ci_pending";
pub use cas_types::CI_PENDING_RETRY_ARMED;
pub const PR_MERGE_QUEUED: &str = "delivery_pr_merge_queued";

fn directory(root: &Path) -> PathBuf {
    root.join(cas_store::MERGE_CI_RETRY_DIR)
}

pub fn is_armed(root: &Path, task: &str) -> bool {
    directory(root).join(format!("{task}.json")).exists()
}

/// A merge of `task` at exactly `sha` was requested and still waits to run.
pub fn is_armed_for(root: &Path, task: &str, sha: &str) -> bool {
    std::fs::read(directory(root).join(format!("{task}.json"))).ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok())
        .is_some_and(|request| request.sha == sha)
}

/// Retire an armed CI merge retry only while its recorded delivery SHA still
/// matches `superseded_sha`, never touching a fresh retry armed for a newer tip.
pub fn retire_if_sha(root: &Path, task: &str, superseded_sha: &str) -> bool {
    if task.is_empty() || !task.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let path = directory(root).join(format!("{task}.json"));
    let Some(current) = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok())
    else {
        return false;
    };
    if current.sha != superseded_sha {
        return false;
    }
    retire_unless_replaced(&path, &current);
    !path.exists()
}

const PREMERGE_CANDIDATE_PREFIX: &str = "CAS_PREMERGE_CANDIDATE_V1 ";

fn git_isolated(repo: &Path, args: &[&str]) -> Result<String> {
    let output = git_bounded_output(repo, args, Duration::from_secs(5))?;
    anyhow::ensure!(
        output.status.success(),
        "retry Git lookup failed: {}",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn candidate_source_sha(
    root: &Path,
    task: &cas_types::Task,
    dispatch_id: &str,
    key: &str,
) -> Option<String> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let dir = root.join("verification-candidates").join(key);
    if let Ok(bytes) = std::fs::read(dir.join("carryover.json"))
        && let Ok(mapping) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && mapping["authorization"]["dispatch_id"].as_str() == Some(dispatch_id)
        && mapping["authorization"]["cycle"].as_u64()
            == Some(u64::from(task.deliverables.delivery_cycle))
        && let Some(carried_key) = mapping["candidate_key"].as_str()
        && carried_key.len() == 64
        && carried_key.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(carried_bytes) = std::fs::read(
            root.join("verification-candidates")
                .join(carried_key)
                .join("candidate.json"),
        )
        && let Ok(carried) = serde_json::from_slice::<serde_json::Value>(&carried_bytes)
        && let Some(sha) = carried["source_sha"].as_str()
        && !sha.is_empty()
        && task.deliverables.factory_branch_anchor.as_deref() == Some(sha)
    {
        return Some(sha.to_owned());
    }
    let bytes = std::fs::read(dir.join("candidate.json")).ok()?;
    let candidate: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    candidate["source_sha"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Whether `approved_tip` has been superseded by `current_anchor`.
///
/// Equal tips are current. A post-park correction commit reviewed ahead of the
/// recorded anchor already contains `current_anchor` (`cas-b811`) and is not
/// superseded unless `approved_tip` was explicitly retired into
/// `historical_factory_branch_anchors`.
pub fn tip_superseded_by_anchor(
    repo: Option<&Path>,
    task: &cas_types::Task,
    approved_tip: &str,
    current_anchor: &str,
) -> bool {
    if approved_tip == current_anchor {
        return false;
    }
    if task
        .deliverables
        .historical_factory_branch_anchors
        .iter()
        .any(|old| old == approved_tip)
    {
        return true;
    }
    if let Some(repo) = repo
        && git_isolated(repo, &["merge-base", "--is-ancestor", current_anchor, approved_tip]).is_ok()
    {
        return false;
    }
    true
}

/// The tip `dispatch` approved when the task's current `factory_branch_anchor`
/// has since advanced past it; `None` when the anchor still matches, the
/// approval covers a post-park correction containing the anchor, or the
/// approval was validly carried forward to the current anchor.
pub fn superseded_approved_tip(
    root: &Path,
    task: &cas_types::Task,
    dispatch: &cas_types::VerificationDispatch,
) -> Option<String> {
    let current_anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    let repo = dispatch
        .repository
        .as_ref()
        .map(|proof| Path::new(&proof.repository_root));
    let approved_tip = if let Some(proof) = dispatch.repository.as_ref() {
        git_isolated(
            Path::new(&proof.repository_root),
            &["show", "-s", "--format=%B", &proof.head_commit],
        )
        .ok()
        .and_then(|message| {
            let key = message.strip_prefix(PREMERGE_CANDIDATE_PREFIX)?;
            candidate_source_sha(root, task, &dispatch.id, key.trim())
        })
        .or_else(|| match proof.anchor_commits.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        })
    } else {
        None
    }
    .or_else(|| {
        task.deliverables
            .premerge_approval
            .as_ref()
            .filter(|approval| {
                approval.dispatch_id == dispatch.id && !approval.approved_anchor.is_empty()
            })
            .map(|approval| approval.approved_anchor.clone())
    })
    .or_else(|| {
        matches!(
            dispatch.receipt(),
            Ok(cas_types::VerificationReceipt::TransactionReceipt { .. })
        )
        .then(|| {
            cas_store::get_latest_worker_delivery(root, &task.id)
                .ok()
                .flatten()
                .map(|(receipt, _)| receipt.commit_sha)
        })
        .flatten()
    })?;
    tip_superseded_by_anchor(repo, task, &approved_tip, current_anchor).then_some(approved_tip)
}

fn superseded_approval_notice(
    task_id: &str,
    dispatch_id: &str,
    superseded_tip: &str,
    current_anchor: &str,
    replacement: Option<&str>,
) -> String {
    let next = match replacement {
        Some(latest) => format!("Review {latest} replaced it and now holds this delivery."),
        None => format!("Request a fresh review for {current_anchor} before merging."),
    };
    format!(
        "Task {task_id} dispatch {dispatch_id}: approval was for superseded tip {superseded_tip} \
         (delivery anchor is now {current_anchor}), so its stale approval and any armed retry were \
         retired and its queued merge was dropped; no merge was attempted. {next}"
    )
}

/// Publish one idempotent `merge_outcome` notice stating that `dispatch`'s
/// approval was for `superseded_tip` and has been retired without merging.
pub fn publish_superseded_approval_notice(
    root: &Path,
    dispatch: &cas_types::VerificationDispatch,
    superseded_tip: &str,
    current_anchor: &str,
    replacement: Option<&str>,
) -> String {
    let detail = superseded_approval_notice(
        &dispatch.task_id,
        &dispatch.id,
        superseded_tip,
        current_anchor,
        replacement,
    );
    if let Err(error) = crate::supervisor_notices::publish_merge_outcome(
        root,
        Some(&dispatch.owner_agent_id),
        &detail,
        &format!("{}:retired", dispatch.id),
        serde_json::json!({
            "task_id": dispatch.task_id,
            "dispatch_id": dispatch.id,
            "superseded_tip": superseded_tip,
            "current_anchor": current_anchor,
            "retired": true,
        }),
    ) {
        tracing::warn!(
            dispatch_id = %dispatch.id,
            %error,
            "superseded approval notice not recorded"
        );
    }
    detail
}

/// Retire a stale approved dispatch for `superseded_tip`, clear any armed
/// CI-retry for that same tip and stale queued-merge marker, and emit one
/// idempotent `merge_outcome` notice without attempting a merge.
pub fn retire_superseded_approved_dispatch(
    root: &Path,
    dispatch: &cas_types::VerificationDispatch,
    superseded_tip: &str,
    current_anchor: &str,
) -> String {
    let latest = cas_store::get_latest_verification_dispatch(root, &dispatch.task_id)
        .ok()
        .flatten();
    if latest.as_ref().is_some_and(|live| {
        live.id == dispatch.id && live.state != cas_types::VerificationDispatchState::Invalidated
    }) {
        let retired = if matches!(
            dispatch.receipt(),
            Ok(cas_types::VerificationReceipt::TransactionReceipt { .. })
        ) || dispatch.repository.is_none()
        {
            cas_store::invalidate_verification_dispatch_for_new_cycle(root, &dispatch.task_id)
                .map(|_| ())
        } else {
            cas_store::invalidate_verification_dispatch_for_repository_drift(root, &dispatch.id)
                .map(|_| ())
        };
        if let Err(error) = retired {
            tracing::warn!(
                task = %dispatch.task_id,
                dispatch_id = %dispatch.id,
                %error,
                "cannot retire superseded approved dispatch"
            );
        }
    }
    let _ = retire_if_sha(root, &dispatch.task_id, superseded_tip);
    let marker = root.join("verification-queued-merges").join(&dispatch.id);
    if let Err(error) = std::fs::remove_file(&marker)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %marker.display(),
            %error,
            "cannot remove stale queued merge marker"
        );
    }
    let replacement = latest
        .as_ref()
        .filter(|live| live.id != dispatch.id)
        .map(|live| live.id.as_str());
    publish_superseded_approval_notice(root, dispatch, superseded_tip, current_anchor, replacement)
}

/// cas-6eb5: when an armed retry for tip A sees `factory_branch_anchor` has
/// advanced to tip B, retire any stale approved dispatch for tip A and notify
/// the supervisor once instead of dropping it silently or attempting a merge.
fn retire_superseded_approval_for_retry(root: &Path, request: &Retry) {
    if request.unparked.is_some() {
        return;
    }
    let Some(task) = crate::store::open_task_store(root)
        .ok()
        .and_then(|tasks| tasks.get(&request.task).ok())
    else {
        return;
    };
    if task.status != cas_types::TaskStatus::AwaitingMerge {
        return;
    }
    let Some(current_anchor) = task.deliverables.factory_branch_anchor.as_deref() else {
        return;
    };
    if current_anchor == request.sha {
        return;
    }
    let Ok(Some(dispatch)) = cas_store::get_latest_verification_dispatch(root, &task.id) else {
        return;
    };
    let approved = cas_store::get_verification_for_dispatch(root, &dispatch.id)
        .ok()
        .flatten()
        .is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::Approved);
    if !approved {
        return;
    }
    let Some(approved_tip) = superseded_approved_tip(root, &task, &dispatch) else {
        return;
    };
    let _ = retire_superseded_approved_dispatch(root, &dispatch, &approved_tip, current_anchor);
}

pub fn arm(root: &Path, request: &Retry) -> Result<()> {
    anyhow::ensure!(
        request
            .task
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid retry task id"
    );
    let dir = directory(root);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", request.task));
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(std::io::Write::by_ref(&mut temporary), request)?;
    temporary.as_file().sync_all()?;
    if request.gate_hold.is_none()
        && crate::factory_delivery_wake::full_sha(&request.ci_sha)
        && let Ok(supervisor) = crate::store::open_agent_store(root)?.get(&request.supervisor)
    {
        crate::factory_delivery_wake::arm_task_id(root, &request.task, &request.supervisor);
        crate::factory_delivery_wake::arm_event(root, &supervisor, &request.task, "ci_completed",
            &serde_json::json!({"sha": request.ci_sha, "workflow": "CI"}), true)?;
    }
    temporary.persist(path).map_err(|e| e.error)?;
    if let Some(task) = request.task_id() {
        let armed = |reason: &cas_store::DeliveryReason, detail: &str| {
            cas_store::note_delivery_reason(root, task, reason, Some(detail), &request.supervisor)
        };
        armed(&cas_store::DeliveryReason::MergeRetryArmed, &request.sha);
        match &request.gate_hold {
            Some(head) => armed(&cas_store::DeliveryReason::held("G-178"), head),
            None => armed(&cas_store::DeliveryReason::CiPending, &request.ci_sha),
        }
    }
    Ok(())
}

/// Minimal result shared with the normal CI admission classifier.
#[derive(Debug, PartialEq, Eq)]
pub enum CiStatus {
    Green { sha: String },
    Red { sha: String, detail: Option<String> },
    /// A landing candidate with this delivery alone is red: the request ends.
    RedAlone { sha: String, detail: String },
    /// No landing candidate could be built yet: the request stays, told once.
    Held(String),
    Infrastructure { sha: String, delivery: DeliveryRun, detail: String },
    Pending,
    /// Cancelled with no replacement run: the cancelled workflow `runs` in
    /// `repo`, their commit, and the ids of the cancelled `checks` they hold.
    Cancelled { sha: String, repo: String, runs: Vec<String>, checks: Vec<u64> },
    Stopped(String),
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.current_dir(repo).env("GIT_TERMINAL_PROMPT", "0").args(args);
    let timeout = Duration::from_secs(if args.first() == Some(&"push") { 15 } else { 5 });
    let output = run_command(&mut command, Deadline::after(timeout), timeout)
        .map_err(|e| anyhow::anyhow!("retry Git lookup failed: {e:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "retry Git lookup failed: {}",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Whether a `factory/candidate/<worker>/<sha>` push runs CI at `sha`:
/// candidate.yml runs on exactly those refs (cas-46b9, which excludes them
/// from lane.yml), or a legacy lane.yml runs on every `factory/**` push.
fn has_candidate_ci(repo: &Path, sha: &str) -> bool {
    let push_branches = |workflow: &str| -> Option<Vec<String>> {
        let text = git(repo, &["show", &format!("{sha}:.github/workflows/{workflow}")]).ok()?;
        let parsed: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
        let push = &parsed["on"]["push"];
        if push.as_mapping()?.len() != 1 {
            return None;
        }
        push["branches"].as_sequence()?.iter().map(|branch| branch.as_str().map(str::to_owned)).collect()
    };
    push_branches("candidate.yml").is_some_and(|branches| branches == ["factory/candidate/**"])
        || push_branches("lane.yml").is_some_and(|branches| branches == ["factory/**"])
}

fn candidate_branch_prefix(worker: &str) -> Option<String> {
    (!worker.is_empty() && worker.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
    })).then(|| format!("factory/candidate/{worker}/"))
}

/// Remote candidate refs as (ref, sha). `tasks` also takes per-task namespaces
/// `<worker>-<task>/`, which a worker's own branch name can produce.
fn candidate_ci_refs(repo: &Path, prefix: &str, tasks: bool) -> Result<Vec<(String, String)>> {
    let namespace = format!("refs/heads/{prefix}");
    let per_task = format!("{}-", namespace.trim_end_matches('/'));
    let mut args = vec!["ls-remote".to_string(), "--heads".into(), "origin".into(), format!("{namespace}*")];
    if tasks { args.push(format!("{per_task}*")); }
    let listing = git(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(listing.lines().filter_map(|line| {
        let (sha, reference) = line.split_once('\t')?;
        let owner = reference.strip_suffix(sha)?.strip_suffix('/')?;
        let ours = format!("{owner}/") == namespace
            || (tasks && owner.starts_with(&per_task) && !owner[per_task.len()..].contains('/'));
        (ours && crate::factory_delivery_wake::full_sha(sha))
            .then(|| (reference.to_owned(), sha.to_owned()))
    }).collect())
}

fn delete_candidate_ci_refs(repo: &Path, refs: &[(String, String)]) -> Result<()> {
    if refs.is_empty() { return Ok(()); }
    let mut args = vec!["push".to_string(), "--atomic".into()];
    args.extend(refs.iter().map(|(reference, sha)| format!("--force-with-lease={reference}:{sha}")));
    args.push("origin".into());
    args.extend(refs.iter().map(|(reference, _)| format!(":{reference}")));
    git(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(())
}

pub fn sweep_candidate_ci(repo: &Path, worker: &str, delete: impl Fn(&str) -> bool) {
    let Some(prefix) = candidate_branch_prefix(worker) else { return; };
    if !crate::worktree::GitOperations::new(repo.to_path_buf()).has_origin_remote() { return; }
    let result = candidate_ci_refs(repo, &prefix, true).and_then(|mut refs| {
        refs.retain(|(_, sha)| delete(sha));
        delete_candidate_ci_refs(repo, &refs)
    });
    if let Err(error) = result {
        tracing::warn!(%worker, %error, "candidate CI ref cleanup deferred");
    }
}

/// The landing queue retires a spent proof under its lock. Only the caller
/// that deleted the pinned ref can cancel its run, on the returned thread and
/// outside the queue lock.
pub fn retire_candidate_ci(repo: &Path, reference: &str, sha: &str) -> Option<std::thread::JoinHandle<()>> {
    let (prefix, suffix) = reference.rsplit_once('/')?;
    let worker = prefix.strip_prefix("factory/candidate/")?;
    if suffix != sha || !crate::factory_delivery_wake::full_sha(sha)
        || candidate_branch_prefix(worker).is_none() || !git_has_origin_remote(repo)
    {
        return None;
    }
    let origin = candidate_origin(repo);
    if let Err(error) = delete_candidate_ci_refs(repo, &[(format!("refs/heads/{reference}"), sha.to_owned())]) {
        tracing::warn!(%reference, %error, "landing candidate ref cleanup deferred");
        return None;
    }
    let origin = origin?;
    let gh = crate::github_repo::gh_binary();
    let (repo, reference, sha) = (repo.to_owned(), reference.to_owned(), sha.to_owned());
    std::thread::Builder::new().name("retire-candidate-ci".into()).spawn(move || {
        if let Some(id) = cancel_retired_run(&repo, &gh, &origin, &reference, &sha) {
            tracing::info!(%reference, %origin, id, "requested cancellation of retired candidate CI");
        }
    }).ok()
}

// Verify the configured identity without relying on a cached slug after a
// remote change. Multiple URLs or a separate push URL are ambiguous.
fn candidate_origin(repo: &Path) -> Option<String> {
    let config = git_isolated(repo, &["config", "--get-regexp", r"^remote\.origin\.(url|pushurl)$"]).ok()?;
    let url = config.strip_prefix("remote.origin.url ")?;
    let slug = crate::github_repo::origin_slug(repo, Duration::from_secs(2)).ok()??;
    (!url.contains('\n') && crate::git_evidence::parse_origin_url(url)?.full_name() == slug).then_some(slug)
}

fn cancel_retired_run(repo: &Path, gh: &Path, origin: &str, reference: &str, sha: &str) -> Option<u64> {
    let _background = crate::gh_budget::background();
    let timeout = Duration::from_secs(10);
    let deadline = Deadline::after(timeout);
    // Follow GitHub's spelling and redirects for Actions, but recheck the
    // configured origin that owned the deletion before sending the POST.
    let canonical = crate::github_repo::resolve_slug(origin, repo, gh, deadline.remaining()).ok()?.canonical;
    let api = |method: &str, path: &str| {
        let mut command = Command::new(gh);
        command.current_dir(repo).env("GH_HOST", "github.com")
            .args(["api", "-X", method, &format!("repos/{canonical}/actions/{path}")]);
        let output = run_command(&mut command, deadline, timeout).ok()?;
        output.status.success().then_some(output.stdout)
    };
    let list = api("GET", &format!("workflows/candidate.yml/runs?event=push&head_sha={sha}&branch={reference}"))?;
    let response: serde_json::Value = serde_json::from_slice(&list).ok()?;
    let runs = response["workflow_runs"].as_array()?;
    if response["total_count"].as_u64()? != runs.len() as u64 { return None; }
    let matches_repo = |repo: &serde_json::Value| {
        repo["full_name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(&canonical))
    };
    let mut active = runs.iter().filter(|run| {
        matches_repo(&run["repository"]) && matches_repo(&run["head_repository"])
            && run["path"] == ".github/workflows/candidate.yml" && run["event"] == "push"
            && run["head_branch"] == reference && run["head_sha"] == sha
            && matches!(run["status"].as_str(), Some("queued" | "in_progress"))
            && run.get("conclusion").is_some_and(serde_json::Value::is_null)
    });
    let id = active.next()?["id"].as_u64()?;
    // A late response cannot spend a recreated ref or a commit now reachable
    // from a branch. Completion racing the POST is terminal, never retried.
    if id == 0 || active.next().is_some()
        || !git_isolated(repo, &["for-each-ref", "--contains", sha, "--count=1", "refs/heads", "refs/remotes"]).ok()?.is_empty()
        || !git_isolated(repo, &["ls-remote", "--heads", "origin", &format!("refs/heads/{reference}")]).ok()?.is_empty()
        || candidate_origin(repo).as_deref() != Some(origin)
    {
        return None;
    }
    api("POST", &format!("runs/{id}/cancel"))?;
    Some(id)
}

pub fn clean_landed_candidate_ci(repo: &Path, branch: &str, source: &str) {
    let Some(worker) = branch.strip_prefix("factory/") else { return; };
    if !has_candidate_ci(repo, source) {
        return;
    }
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    sweep_candidate_ci(repo, worker, |sha| git.is_ancestor(sha, source));
}

fn source_matches(request: &Retry) -> Result<bool> {
    let remote = git(
        &request.repo,
        &[
            "ls-remote",
            "origin",
            &format!("refs/heads/{}", request.branch),
        ],
    )?;
    if remote.split_whitespace().next() != Some(request.sha.as_str()) {
        return Ok(false);
    }
    // A live worker can move its local branch before pushing. Both identities
    // must still name the authorized commit; an absent local ref is recovered
    // by worktree_merge's normal pushed-delivery path.
    if let Ok(local) = git(
        &request.repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}", request.branch),
        ],
    ) {
        return Ok(local == request.sha);
    }
    Ok(true)
}

fn notice(root: &Path, request: &Retry, session: &str, detail: &str, red: Option<&str>) -> Result<()> {
    if let Some(task) = request.task_id() {
        let reason = if red.is_some() {
            cas_store::DeliveryReason::CiRed
        } else {
            cas_store::DeliveryReason::held("merge_stopped")
        };
        cas_store::note_delivery_reason(root, task, &reason, Some(red.unwrap_or(detail)), &request.supervisor);
    }
    let key = if red.is_some() {
        // Share the existing CI watcher's key: polling order and daemon restarts
        // must not produce a second red-CI supervisor turn for the same lane SHA.
        format!("ci-red-run:{}:{}", request.branch, request.sha)
    } else {
        ended_key(request)
    };
    notice_keyed(root, request, session, detail, &key)
}

/// One request ends once. Another request for the same commit has its own notice.
fn ended_key(request: &Retry) -> String {
    let armed = request.armed_at.map_or(0, |at| at.timestamp_micros());
    format!("merge-ci-retry:{}:{}:{armed}", request.task, request.sha)
}

fn notice_keyed(root: &Path, request: &Retry, session: &str, detail: &str, key: &str) -> Result<()> {
    // cas-dc08: name the branch's registered owner; the raw branch remainder
    // (`<worker>-<task>`) is not a worker.
    let registered = crate::factory_isolation::registered_factory_names(root);
    let worker = match crate::factory_isolation::branch_ownership("", Some(&request.branch), &registered) {
        crate::factory_isolation::BranchOwnership::Sibling { owner } => owner,
        _ => "unregistered".to_string(),
    };
    let worker = worker.as_str();
    let body = crate::prompt_revalidation::attach_blocker_envelope(
        &format!(
            "Automatic merge stopped for {} at {}: {detail}. No automatic override was granted.",
            request.task, request.sha
        ),
        worker,
        request.task_id(),
    );
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        &format!("lifecycle-wake:{key}"),
        "supervisor",
        &body,
        Some(session),
        Some("Parked merge requires attention"),
        Some(cas_store::NotificationPriority::High),
        key,
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

/// Recover the exact recorded landing, including after enqueue failed or the
/// daemon exited before consuming its intent. Never substitute today's HEAD.
fn published_landing(root: &Path, request: &Retry) -> Result<Option<String>> {
    let transactional = cas_store::get_latest_worker_delivery(root, &request.task)?
        .filter(|(receipt, transaction)| {
            receipt.commit_sha == request.sha
                && receipt.source_branch == request.branch
                && receipt.target_branch == request.target
                && matches!(transaction.state,
                    cas_types::WorkerDeliveryState::Merged
                    | cas_types::WorkerDeliveryState::CloseReady
                    | cas_types::WorkerDeliveryState::Delivered)
        })
        .and_then(|(_, transaction)| transaction.merge_commit_sha);
    let git = crate::worktree::GitOperations::new(request.repo.clone());
    let origin = format!("refs/remotes/origin/{}", request.target);
    let landed = match transactional {
        Some(sha) => Some(sha),
        // An observed merge contains the source. Avoid scanning the target's
        // entire history of observations on every poll of an unmerged lane.
        None if !git.is_ancestor(&request.sha, &origin) => None,
        None => cas_store::observed_delivery_merges_into(root, &request.target)?
            .into_iter().rev()
            .find(|merge| merge.task_id == request.task
                && merge.source_branch == request.branch
                && merge.source_commit_sha == request.sha)
            .map(|merge| merge.merge_commit_sha),
    };
    // A local record alone does not prove publication.
    Ok(landed.filter(|merge| git.is_ancestor(merge, &origin)))
}

/// True only when the exact landing is published and its quiet receipt is durable.
fn landing_notice(root: &Path, request: &Retry, supervisor: &cas_types::Agent) -> Result<bool> {
    let Some(landed) = published_landing(root, request)? else { return Ok(false); };
    let key = format!("merge-ci-retry-landed:{}:{}:{}:{}",
        request.task, request.sha, request.target, request.supervisor);
    let body = format!(
        "{}\nAutomatic CI merge landed {} at {} on {}.",
        cas_store::QUIET_MESSAGE_MARKER, request.task, landed, request.target,
    );
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        &key, &supervisor.name, &body, supervisor.factory_session.as_deref(),
        Some("Automatic merge landed"), Some(cas_store::NotificationPriority::Normal),
        &key, Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(true)
}

/// Tell the supervisor once why the close after this landing was refused. No
/// one called this merge, so its reply reaches nobody.
fn close_held_notice(root: &Path, request: &Retry, supervisor: &cas_types::Agent, gate: &str) -> Result<()> {
    let task = crate::store::open_task_store(root)?.get(&request.task)?;
    let Some(landed) = published_landing(root, request)?.or_else(|| task.deliverables.green_merge_commit.clone())
    else { return Ok(()) };
    let Some(recipient) = crate::supervisor_notices::delivery_recovery_recipient(
        root, &task, supervisor.factory_session.as_deref(),
    )? else { return Ok(()) };
    crate::supervisor_notices::enqueue_with_context(
        root, &recipient, "post_merge_close_recovery",
        &format!("Delivery {} for {} is on {} at {landed}, but Cassy's close is held. The supervisor owns this gate; the delivery remains parked.\n{gate}",
            request.sha, request.task, request.target),
        &format!("{}:{}:{landed}", request.task, request.sha),
        Some(serde_json::json!({"task_id": request.task, "delivery": request.sha, "merge": landed,
            "target": request.target, "owner": "supervisor"})),
    )?;
    Ok(())
}

/// Ground-truth target-ancestry disposition for an abandoned merge receipt
/// whose owning handler is no longer running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeadMergeDisposition {
    /// Confirmed the delivery already landed on the target (or the receipt
    /// itself already recorded `mutation_outcome == "COMMITTED"`).
    AlreadyLanded { commit: String },
    /// Confirmed the delivery commit is not on the target.
    Uncommitted,
    /// Target ancestry could not be confirmed (missing task/commit/repo or
    /// unreachable origin); callers must not blindly re-merge.
    Unknown,
}

/// Cross-platform liveness probe for a merge receipt's `process_id` and
/// optional `process_starttime` fingerprint. Rejects non-positive / out-of-range
/// PIDs so `kill(0, 0)` or `kill(-1, 0)` can never execute.
fn receipt_process_alive(pid: u32, starttime: Option<u64>) -> bool {
    match starttime {
        Some(expected) => cas_runtime::process_liveness::pid_matches_fingerprint(pid, expected),
        None => cas_runtime::process_liveness::pid_alive(pid),
    }
}

fn git_bounded_output(repo: &Path, args: &[&str], timeout: Duration) -> Result<std::process::Output> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .args(args);
    run_command(&mut command, Deadline::after(timeout), timeout)
        .map_err(|e| anyhow::anyhow!("merge receipt Git lookup failed: {e:?}"))
}

fn git_resolve_commit_bounded(repo: &Path, spec: &str) -> Option<String> {
    if spec.is_empty() || spec.starts_with('-') {
        return None;
    }
    let output = git_bounded_output(
        repo,
        &["rev-parse", "--verify", &format!("{spec}^{{commit}}")],
        Duration::from_secs(1),
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    crate::factory_delivery_wake::full_sha(&sha).then_some(sha)
}

fn git_has_origin_remote(repo: &Path) -> bool {
    git_bounded_output(repo, &["remote", "get-url", "origin"], Duration::from_secs(1))
        .is_ok_and(|output| output.status.success())
}

fn git_origin_lacks_branch(repo: &Path, target: &str) -> bool {
    git_bounded_output(
        repo,
        &[
            "ls-remote",
            "--exit-code",
            "--heads",
            "origin",
            &format!("refs/heads/{target}"),
        ],
        Duration::from_secs(1),
    )
    .is_ok_and(|output| output.status.code() == Some(2))
}

fn git_is_shallow_repo(repo: &Path) -> bool {
    git_bounded_output(
        repo,
        &["rev-parse", "--is-shallow-repository"],
        Duration::from_secs(1),
    )
    .ok()
    .filter(|output| output.status.success())
    .and_then(|output| String::from_utf8(output.stdout).ok())
    .is_none_or(|stdout| stdout.trim() != "false")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AncestorCheck {
    Yes,
    No,
    MissingCommit,
    Error,
}

fn git_is_ancestor_checked(repo: &Path, commit: &str, target_ref: &str) -> AncestorCheck {
    let Ok(output) = git_bounded_output(
        repo,
        &["merge-base", "--is-ancestor", commit, target_ref],
        Duration::from_secs(1),
    ) else {
        return AncestorCheck::Error;
    };
    match output.status.code() {
        Some(0) => AncestorCheck::Yes,
        Some(1) => AncestorCheck::No,
        _ => {
            if git_resolve_commit_bounded(repo, target_ref).is_some()
                && git_resolve_commit_bounded(repo, commit).is_none()
            {
                AncestorCheck::MissingCommit
            } else {
                AncestorCheck::Error
            }
        }
    }
}

fn normalize_target_branch(target: &str) -> &str {
    let trimmed = target.trim();
    trimmed
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| trimmed.strip_prefix("refs/heads/"))
        .or_else(|| trimmed.strip_prefix("origin/"))
        .unwrap_or(trimmed)
}

fn find_dead_receipt_worktree(
    root: &Path,
    task: &cas_types::Task,
    source: Option<&str>,
) -> Option<cas_types::Worktree> {
    let store = crate::store::open_worktree_store(root).ok()?;
    task.worktree_id
        .as_deref()
        .and_then(|id| store.get(id).ok())
        .or_else(|| {
            source.and_then(|src| {
                store
                    .get(src)
                    .ok()
                    .or_else(|| store.get_by_branch(src).ok().flatten())
            })
        })
}

fn resolve_dead_receipt_repo_and_target(
    root: &Path,
    tasks: &dyn cas_store::TaskStore,
    task: &cas_types::Task,
    latest_delivery: Option<&(cas_types::WorkerCompletionReceipt, cas_types::WorkerDeliveryTransaction)>,
    worktree: Option<&cas_types::Worktree>,
    resolved_context: Option<(&Path, &str)>,
) -> Option<(PathBuf, String)> {
    if let Some((repo, target)) = resolved_context {
        let target = normalize_target_branch(target);
        if !target.is_empty() && !target.starts_with('-') && repo.exists() {
            return Some((repo.to_path_buf(), target.to_string()));
        }
    }
    let default_repo = root.parent().unwrap_or(root).to_path_buf();
    let epic = tasks.get_parent_epic(&task.id).ok().flatten();
    let work_target = task
        .deliverables
        .work_target
        .as_ref()
        .or_else(|| epic.as_ref().and_then(|e| e.deliverables.work_target.as_ref()));
    let (repo, target) = if let Some(wt) = work_target {
        // Declared work_target must resolve with identity verification; never
        // silently fall back to default_repo or an unvalidated binding.
        let context = cas_repo_facts::repo_context::resolve_repo_context(root, wt).ok()?;
        (context.repo_root, normalize_target_branch(&context.target_branch).to_string())
    } else if let Some((receipt, _)) = latest_delivery
        && !receipt.target_branch.trim().is_empty()
    {
        (
            default_repo,
            normalize_target_branch(&receipt.target_branch).to_string(),
        )
    } else if let Some(wt) = worktree {
        (default_repo, normalize_target_branch(&wt.parent_branch).to_string())
    } else if let Some(branch) = epic.as_ref().and_then(|e| e.branch.as_deref()) {
        (default_repo, normalize_target_branch(branch).to_string())
    } else {
        let detected = crate::worktree::GitOperations::new(default_repo.clone())
            .default_branch()
            .ok()?;
        (default_repo, normalize_target_branch(&detected).to_string())
    };
    (!target.is_empty() && !target.starts_with('-') && repo.exists()).then_some((repo, target))
}

fn collect_dead_receipt_delivery_commits(
    repo: &Path,
    task: &cas_types::Task,
    latest_delivery: Option<&(cas_types::WorkerCompletionReceipt, cas_types::WorkerDeliveryTransaction)>,
    worktree: Option<&cas_types::Worktree>,
    source: Option<&str>,
) -> Vec<String> {
    let start_base = task
        .deliverables
        .factory_branch_start
        .as_ref()
        .map(|start| start.base_sha.as_str());
    let valid_delivery_sha = |sha: Option<&str>| -> Option<String> {
        let sha = sha?;
        (crate::factory_delivery_wake::full_sha(sha) && Some(sha) != start_base)
            .then(|| sha.to_string())
    };
    let mut commits = Vec::new();
    let mut push_unique = |sha: String| {
        if !commits.contains(&sha) {
            commits.push(sha);
        }
    };
    let primary_source = valid_delivery_sha(task.deliverables.factory_branch_anchor.as_deref())
        .or_else(|| {
            latest_delivery.and_then(|(receipt, _)| valid_delivery_sha(Some(&receipt.commit_sha)))
        })
        .or_else(|| valid_delivery_sha(task.deliverables.commit_hash.as_deref()))
        .or_else(|| {
            let candidates = [
                source,
                task.deliverables.parked_branch.as_deref(),
                worktree.map(|wt| wt.branch.as_str()),
            ];
            for candidate in candidates.into_iter().flatten() {
                if let Some(sha) = git_resolve_commit_bounded(repo, candidate)
                    .filter(|sha| Some(sha.as_str()) != start_base)
                {
                    return Some(sha);
                }
                if !candidate.contains('/')
                    && let Some(sha) =
                        git_resolve_commit_bounded(repo, &format!("factory/{candidate}"))
                            .filter(|sha| Some(sha.as_str()) != start_base)
                {
                    return Some(sha);
                }
            }
            None
        });
    if let Some(sha) = primary_source.clone() {
        push_unique(sha);
    }
    if let Some((receipt, tx)) = latest_delivery
        && matches!(
            tx.state,
            cas_types::WorkerDeliveryState::Merged
                | cas_types::WorkerDeliveryState::CloseReady
                | cas_types::WorkerDeliveryState::Delivered
        )
        && primary_source
            .as_deref()
            .is_none_or(|src| src == receipt.commit_sha)
        && let Some(merge_sha) = tx
            .merge_commit_sha
            .as_deref()
            .filter(|sha| crate::factory_delivery_wake::full_sha(sha))
    {
        push_unique(merge_sha.to_string());
    }
    if task.deliverables.delivery_pr_merged_at.is_some()
        && let Some(pr_merge) = task
            .deliverables
            .delivery_pr_merge_commit
            .as_deref()
            .filter(|sha| crate::factory_delivery_wake::full_sha(sha))
    {
        push_unique(pr_merge.to_string());
    }
    commits
}

fn check_commits_against_target_ref(
    repo: &Path,
    commits: &[String],
    target: &str,
    target_ref: &str,
    target_label: &str,
    target_freshly_confirmed: bool,
) -> DeadMergeDisposition {
    let Some(target_tip) = git_resolve_commit_bounded(repo, target_ref) else {
        return DeadMergeDisposition::Unknown;
    };
    let mut confirmed_uncommitted = true;
    for sha in commits {
        match git_is_ancestor_checked(repo, sha, target_ref) {
            AncestorCheck::Yes => {
                return DeadMergeDisposition::AlreadyLanded {
                    commit: format!(
                        "merge {target_tip} into {target}; already landed on {target_label} before previous handler exited"
                    ),
                };
            }
            AncestorCheck::No => {}
            AncestorCheck::MissingCommit => {
                if !target_freshly_confirmed || git_is_shallow_repo(repo) {
                    confirmed_uncommitted = false;
                }
            }
            AncestorCheck::Error => {
                confirmed_uncommitted = false;
            }
        }
    }
    if confirmed_uncommitted {
        DeadMergeDisposition::Uncommitted
    } else {
        DeadMergeDisposition::Unknown
    }
}

/// Inspect target ancestry for an abandoned `preparing`/`merged` receipt so
/// recovery never blindly re-merges an already-landed delivery and never wedges
/// an uncommitted one behind a manual retry loop.
pub fn classify_dead_merge_receipt(
    root: &Path,
    status: &serde_json::Value,
    task_id: Option<&str>,
    source: Option<&str>,
    resolved_context: Option<(&Path, &str)>,
) -> DeadMergeDisposition {
    if status["mutation_outcome"].as_str() == Some("COMMITTED") {
        let commit = status["commit"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "merge committed before previous handler exited".to_string());
        return DeadMergeDisposition::AlreadyLanded { commit };
    }
    let Some(task_id) = task_id.or_else(|| status["task_id"].as_str()) else {
        return DeadMergeDisposition::Unknown;
    };
    let source = source.or_else(|| status["source"].as_str());
    let Ok(tasks) = crate::store::open_task_store_local(root) else {
        return DeadMergeDisposition::Unknown;
    };
    let Ok(task) = tasks.get(task_id) else {
        return DeadMergeDisposition::Unknown;
    };
    let latest_delivery = cas_store::get_latest_worker_delivery(root, &task.id)
        .ok()
        .flatten();
    let worktree = find_dead_receipt_worktree(root, &task, source);
    let Some((repo, target)) = resolve_dead_receipt_repo_and_target(
        root,
        tasks.as_ref(),
        &task,
        latest_delivery.as_ref(),
        worktree.as_ref(),
        resolved_context,
    ) else {
        return DeadMergeDisposition::Unknown;
    };
    let commits = collect_dead_receipt_delivery_commits(
        &repo,
        &task,
        latest_delivery.as_ref(),
        worktree.as_ref(),
        source,
    );
    if commits.is_empty() {
        return DeadMergeDisposition::Unknown;
    }

    let local_only =
        task.delivery_mode == cas_types::DeliveryMode::LocalMerge || !git_has_origin_remote(&repo);
    if !local_only {
        let origin_ref = format!("refs/remotes/origin/{target}");
        let origin_label = format!("origin/{target}");
        if let DeadMergeDisposition::AlreadyLanded { commit } = check_commits_against_target_ref(
            &repo,
            &commits,
            &target,
            &origin_ref,
            &origin_label,
            false,
        ) {
            return DeadMergeDisposition::AlreadyLanded { commit };
        }
        let fetched = git_bounded_output(
            &repo,
            &[
                "fetch",
                "--no-write-fetch-head",
                "origin",
                &format!("+refs/heads/{target}:{origin_ref}"),
            ],
            Duration::from_secs(2),
        )
        .is_ok_and(|output| output.status.success());
        if fetched {
            return check_commits_against_target_ref(
                &repo,
                &commits,
                &target,
                &origin_ref,
                &origin_label,
                true,
            );
        }
        if !git_origin_lacks_branch(&repo, &target) {
            return DeadMergeDisposition::Unknown;
        }
    }

    let local_ref = format!("refs/heads/{target}");
    check_commits_against_target_ref(&repo, &commits, &target, &local_ref, &target, true)
}

fn persist_receipt_json(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    let dir = path.parent().expect("receipt directory");
    std::fs::create_dir_all(dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temporary, &serde_json::to_vec_pretty(value)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn belongs_to_other_live_session(
    root: &Path,
    task: Option<&cas_types::Task>,
    source: Option<&str>,
    session: &str,
) -> bool {
    if session.trim().is_empty() {
        return false;
    }
    let worker_name = task
        .and_then(|t| t.assignee.as_deref())
        .or_else(|| source.map(|s| s.strip_prefix("factory/").unwrap_or(s)))
        .filter(|name| !name.is_empty());
    let Some(worker_name) = worker_name else {
        return false;
    };
    let Some(agents) = crate::store::open_agent_store(root)
        .ok()
        .and_then(|s| s.list(None).ok())
    else {
        return false;
    };
    let Some(other_session) = agents
        .iter()
        .find(|agent| cas_types::task_assignee_matches(Some(worker_name), &agent.id, &agent.name))
        .and_then(|agent| agent.factory_session.as_deref())
        .filter(|owner_session| !owner_session.trim().is_empty() && *owner_session != session)
    else {
        return false;
    };
    agents
        .iter()
        .any(|agent| live_supervisor_in(agent, other_session))
}

fn has_actionable_retry_for_session(root: &Path, task_id: &str, session: &str) -> bool {
    if task_id.is_empty() || !task_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let path = directory(root).join(format!("{task_id}.json"));
    let Some(request) = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok())
    else {
        return false;
    };
    if moved_on(root, &request) {
        return false;
    }
    request.session == session
        || successor_supervisor(root, &request, session)
            .ok()
            .flatten()
            .is_some()
}

#[allow(clippy::too_many_arguments)]
fn emit_interrupted_receipt_notice(
    root: &Path,
    session: &str,
    receipt_id: &str,
    receipt_path: &Path,
    pid: Option<u32>,
    task_id: Option<&str>,
    task: Option<&cas_types::Task>,
    source: Option<&str>,
    confirmed_uncommitted: bool,
) -> Result<()> {
    let key = format!("merge-receipt-interrupted:{receipt_id}");
    let task_label = task_id.unwrap_or("<unknown task>");
    let pid_label = pid.map_or_else(|| "unknown".to_string(), |p| p.to_string());
    let detail_status = if confirmed_uncommitted {
        "Delivery commit was confirmed not on target; stale .active pointer cleared and receipt marked interrupted (UNKNOWN). Retry worktree_merge to resume."
    } else {
        "Stale .active pointer cleared and receipt marked interrupted (UNKNOWN). Check target ancestry and retry worktree_merge to resume."
    };
    if let Some(tid) = task_id {
        cas_store::note_delivery_reason(
            root,
            tid,
            &cas_store::DeliveryReason::held("merge_interrupted"),
            Some(&format!("dead PID {pid_label}, receipt {receipt_id}")),
            "daemon",
        );
    }
    let worker = task
        .and_then(|t| t.assignee.as_deref())
        .or_else(|| source.map(|s| s.strip_prefix("factory/").unwrap_or(s)))
        .filter(|w| !w.is_empty())
        .unwrap_or("daemon");
    let message = format!(
        "Interrupted merge recovered for {task_label} (receipt {receipt_id}, dead PID {pid_label}, path {}): {detail_status}",
        receipt_path.display()
    );
    let body = crate::prompt_revalidation::attach_blocker_envelope(&message, worker, task_id);
    let session_opt = (!session.trim().is_empty()).then_some(session);
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        &format!("lifecycle-wake:{key}"),
        "supervisor",
        &body,
        session_opt,
        Some("Interrupted merge receipt recovered"),
        Some(cas_store::NotificationPriority::High),
        &key,
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

fn sweep_one_active_merge_receipt(root: &Path, session: &str, dispatch: &Path) -> Result<()> {
    let open_lock = |extension| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dispatch.with_extension(extension))
    };
    let admission = open_lock("admit")?;
    if admission.try_lock_exclusive().is_err() {
        return Ok(());
    }
    let owner = open_lock("running")?;
    if owner.try_lock_exclusive().is_err() {
        // Live merge handler holds `.running` flock — never touch.
        return Ok(());
    }
    let bytes = match std::fs::read(dispatch) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let Ok(stored_id) = serde_json::from_slice::<String>(&bytes) else {
        return Ok(());
    };
    let Ok(id) = uuid::Uuid::parse_str(&stored_id) else {
        return Ok(());
    };
    let receipt_path = dispatch.with_file_name(format!("{id}.json"));
    let receipt_bytes = match std::fs::read(&receipt_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut status: serde_json::Value = match serde_json::from_slice(&receipt_bytes) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    if !matches!(status["state"].as_str(), Some("preparing" | "merged")) {
        return Ok(());
    }
    let pid = status["process_id"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok());
    let starttime = status["process_starttime"].as_u64();
    if pid.is_some_and(|pid| receipt_process_alive(pid, starttime)) {
        // Live process owns this receipt — never touch.
        return Ok(());
    }
    let task_id = status["task_id"].as_str().map(str::to_owned);
    let source = status["source"].as_str().map(str::to_owned);
    let task = task_id
        .as_deref()
        .and_then(|tid| crate::store::open_task_store_local(root).ok()?.get(tid).ok());
    if belongs_to_other_live_session(root, task.as_ref(), source.as_deref(), session) {
        return Ok(());
    }
    let disposition = classify_dead_merge_receipt(
        root,
        &status,
        task_id.as_deref(),
        source.as_deref(),
        None,
    );
    match &disposition {
        DeadMergeDisposition::AlreadyLanded { commit } => {
            status["state"] = "completed".into();
            status["mutation_outcome"] = "COMMITTED".into();
            if status["commit"].is_null() {
                status["commit"] = serde_json::json!(commit);
            }
            persist_receipt_json(&receipt_path, &status)?;
            if let Err(error) = std::fs::remove_file(dispatch)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %dispatch.display(), %error, "cannot remove stale active merge pointer");
            }
            return Ok(());
        }
        DeadMergeDisposition::Uncommitted | DeadMergeDisposition::Unknown => {
            status["state"] = "interrupted".into();
            if status["mutation_outcome"] != "COMMITTED" {
                status["mutation_outcome"] = "UNKNOWN".into();
            }
            persist_receipt_json(&receipt_path, &status)?;
            if let Err(error) = std::fs::remove_file(dispatch)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %dispatch.display(), %error, "cannot remove stale active merge pointer");
            }
        }
    }
    drop(owner);
    drop(admission);

    if task.as_ref().is_some_and(cas_types::Task::is_terminal) {
        return Ok(());
    }
    if task_id
        .as_deref()
        .is_some_and(|tid| has_actionable_retry_for_session(root, tid, session))
    {
        return Ok(());
    }
    emit_interrupted_receipt_notice(
        root,
        session,
        &id.to_string(),
        &receipt_path,
        pid,
        task_id.as_deref(),
        task.as_ref(),
        source.as_deref(),
        matches!(disposition, DeadMergeDisposition::Uncommitted),
    )?;
    Ok(())
}

/// Sweep `<cas_dir>/merge-receipts/*.active` for dead-PID `preparing`/`merged`
/// receipts whose `.running` flock is unlocked and owning process is dead.
fn sweep_dead_merge_receipts(root: &Path, session: &str) -> Result<()> {
    let receipts_dir = root.join("merge-receipts");
    if !receipts_dir.exists() {
        return Ok(());
    }
    let entries = match std::fs::read_dir(&receipts_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let dispatch = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                tracing::warn!(%error, "cannot read merge-receipts directory entry");
                continue;
            }
        };
        if dispatch.extension().and_then(|ext| ext.to_str()) != Some("active") {
            continue;
        }
        if let Err(error) = sweep_one_active_merge_receipt(root, session, &dispatch) {
            tracing::warn!(
                path = %dispatch.display(),
                %error,
                "dead merge receipt sweep skipped entry"
            );
        }
    }
    Ok(())
}

/// Re-enter the real merge handler for one durable session's ready requests.
/// Public only for the integration harness; this is not a stable library API.
#[doc(hidden)]
pub async fn retry_pending(root: &Path, session: &str) -> Result<()> {
    retry_pending_after(root, session, &LandingLine::default(), &[]).await
}

/// [`retry_pending`], with the deliveries of the `proven` candidates first.
/// Ends early when `line` learns of another proven candidate, whose
/// deliveries then lead the next pass.
pub async fn retry_pending_after(
    root: &Path, session: &str, line: &LandingLine, proven: &[ProvenCandidate],
) -> Result<()> {
    if let Err(error) = sweep_dead_merge_receipts(root, session) {
        tracing::warn!(%error, "dead merge receipt sweep failed");
    }
    let dir = directory(root);
    if !dir.exists() {
        line.tried(root, session, proven, &[]);
        return Ok(());
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("runner.lock"))?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(());
    }
    let mut requests = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                tracing::warn!(%error, "cannot read CI retry directory entry");
                continue;
            }
        };
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let request: Retry = match std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
        {
            Ok(request) => request,
            Err(error) => {
                tracing::warn!(path=%path.display(), %error, "quarantining unreadable CI merge retry");
                // Preserve the evidence, but don't let one old-schema or
                // damaged file abort every healthy request or warn each pass.
                if let Err(error) = std::fs::rename(&path, path.with_extension("invalid")) {
                    tracing::warn!(path=%path.display(), %error, "cannot quarantine CI merge retry");
                }
                continue;
            }
        };
        if moved_on(root, &request) {
            retire_superseded_approval_for_retry(root, &request);
            retire_unless_replaced(&path, &request);
            continue;
        }
        let successor = if request.session == session {
            None
        } else {
            match successor_supervisor(root, &request, session) {
                Ok(Some(supervisor)) => Some(supervisor),
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(task=%request.task, %error, "CI merge retry deferred");
                    continue;
                }
            }
        };
        requests.push((path, request, successor));
    }
    // GH #2833: decide each held target's release once, before any merge.
    // The batch's first push starts a new run; that run must not re-hold the
    // rest of the batch.
    let mut released = std::collections::HashMap::new();
    for (_, request, _) in &requests {
        if request.gate_hold.is_some() {
            released.entry((request.repo.clone(), request.target.clone())).or_insert_with(|| {
                Application.gate_released(root, request)
            });
        }
    }
    let leads = |task: &str| proven.iter().any(|candidate| candidate.tasks.iter().any(|own| own == task));
    requests.sort_by_key(|(_, request, _)| !leads(&request.task));
    let mut outcomes = Vec::new();
    let mut landing = true;
    for (path, request, successor) in requests {
        let leading = leads(&request.task);
        if !leading {
            if std::mem::take(&mut landing) {
                line.tried(root, session, proven, &outcomes);
            }
            if line.has_newer(proven) {
                return Ok(());
            }
        }
        let gate_released = released.get(&(request.repo.clone(), request.target.clone())) == Some(&true);
        if request.gate_hold.is_some() && !gate_released && !expired(&request) {
            outcomes.push((request.task, "held behind a gate run".to_string()));
            continue;
        }
        let outcome = attempt(root, &request, session, successor, gate_released).await;
        if leading {
            outcomes.push((request.task.clone(), match &outcome {
                Ok(false) => "its merge is still pending".to_string(),
                Ok(true) => "its automatic merge ended; see its own notice".to_string(),
                Err(error) => format!("its merge failed: {error}"),
            }));
        }
        match outcome {
            Ok(false) => {}
            Ok(true) => retire_unless_replaced(&path, &request),
            Err(error) => {
                // Transport/store outages retain intent; they are not a CI
                // result and must not turn a temporary outage into a merge.
                tracing::warn!(task=%request.task, %error, "CI merge retry deferred");
            }
        }
    }
    if landing {
        line.tried(root, session, proven, &outcomes);
    }
    Ok(())
}

fn retire_unless_replaced(path: &Path, request: &Retry) {
    let current = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok());
    if current.as_ref() == Some(request)
        && let Err(error) = std::fs::remove_file(path)
    {
        tracing::warn!(path=%path.display(), %error, "cannot retire CI merge retry");
    }
}

fn moved_on(root: &Path, request: &Retry) -> bool {
    request.unparked.is_none()
        && crate::store::open_task_store(root)
            .ok()
            .and_then(|tasks| tasks.get(&request.task).ok())
            .is_some_and(|task| obsolete(&task, request))
}

/// Remember which cancelled checks the replacement covers. False when a newer
/// supervisor intent replaced this one.
fn mark_rerun(root: &Path, request: &Retry, checks: &[u64]) -> Result<bool> {
    let dir = directory(root);
    let path = dir.join(format!("{}.json", request.task));
    let current = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok());
    if current.as_ref() != Some(request) {
        return Ok(false);
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    let mut value = serde_json::to_value(request)?;
    value["ci_rerun"] = serde_json::to_value(checks)?;
    serde_json::to_writer(std::io::Write::by_ref(&mut temporary), &value)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRun {
    pub repo: String,
    #[serde(default)]
    pub workflow_id: u64,
    pub run: u64,
    pub attempt: u64,
    #[serde(default)]
    pub event: String,
}

impl DeliveryRun {
    fn same_run(&self, other: &Self) -> bool {
        self.workflow_id != 0 && self.workflow_id == other.workflow_id
            && self.run != 0 && self.run == other.run && self.repo.eq_ignore_ascii_case(&other.repo)
            && self.event == other.event && matches!(self.event.as_str(), "push" | "pull_request")
    }
}

/// Under runner.lock, share the one-shot claim across intents and daemon restarts.
#[derive(Serialize, Deserialize)]
struct InfraIncident {
    #[serde(flatten)]
    delivery: DeliveryRun,
    sha: String,
    branch: String,
    task: String,
    at: chrono::DateTime<chrono::Utc>,
    requested: bool,
    outage: bool,
}

fn infra_incidents(root: &Path) -> Result<Vec<InfraIncident>> {
    match std::fs::read(directory(root).join("infrastructure.state")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FailureRelay {
    Report,
    Defer,
    Infrastructure,
}

/// A watcher may not own this retry, or the owner may still hold runner.lock.
/// Read the intent *before* the receipt: the owner persists its classification
/// before retiring the intent, so a concurrent handoff cannot miss both.
pub fn failure_relay(
    root: &Path, task_id: Option<&str>, delivery: Option<&DeliveryRun>, sha: &str, branch: &str,
) -> FailureRelay {
    let Some(run) = delivery.filter(|run| run.attempt > 0) else {
        return FailureRelay::Report;
    };
    let matching_task = |task: &str| task_id.is_none_or(|id| id == task);
    let matching_intent = |entry: std::fs::DirEntry| {
        let path = entry.path();
        if path.extension()? != "json" { return None; }
        let request: Retry = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        let bound = request.delivery.as_ref()?;
        if request.branch != branch || request.ci_sha != sha || request.unparked.is_some()
            || request.gate_hold.is_some() || expired(&request) || !matching_task(&request.task)
            || !bound.same_run(run)
            || path.file_stem() != Some(request.task.as_ref())
        {
            return None;
        }
        let task = crate::store::open_task_store(root).ok()?.get(&request.task).ok()?;
        (!obsolete(&task, &request)
            && task.deliverables.parked_branch.as_deref().is_none_or(|parked| parked == branch)
            && crate::github_repo::origin_slug(&request.repo, Duration::from_secs(2))
                .is_ok_and(|slug| slug.is_some_and(|slug| slug.eq_ignore_ascii_case(&run.repo))))
            .then_some((request.task, bound.attempt))
    };
    let pending: Vec<_> = std::fs::read_dir(directory(root)).into_iter().flatten()
        .flatten().filter_map(matching_intent).collect();
    let incidents = infra_incidents(root).unwrap_or_default();
    let matching = incidents.iter().filter(|i| i.delivery.same_run(run) && i.sha == sha
        && i.branch == branch && matching_task(&i.task));
    if matching.clone().any(|i| i.delivery.attempt == run.attempt) {
        FailureRelay::Infrastructure
    } else if pending.iter().any(|(task, attempt)| *attempt == run.attempt
        || (*attempt == 1 && run.attempt == 2 && matching.clone().any(|i|
            i.task == *task && i.requested && i.delivery.attempt == 1))) {
        FailureRelay::Defer
    } else {
        FailureRelay::Report
    }
}

fn infrastructure_failure(
    root: &Path,
    request: &Retry,
    session: &str,
    sha: &str,
    delivery: &DeliveryRun,
    detail: &str,
) -> Result<bool> {
    use chrono::{Duration, Utc};
    let path = directory(root).join("infrastructure.state");
    let mut incidents = infra_incidents(root)?;
    let now = Utc::now();
    incidents.retain(|i| now - i.at < Duration::hours(2));
    let repo = &delivery.repo;
    let run = delivery.run;
    if let Some(prior) = incidents.iter().find(|i| i.delivery == *delivery) {
        return Ok(!prior.requested);
    }
    let intent = directory(root).join(format!("{}.json", request.task));
    if serde_json::from_slice::<Retry>(&std::fs::read(intent)?)? != *request || moved_on(root, request) {
        return Ok(false);
    }
    incidents.push(InfraIncident {
        delivery: delivery.clone(), sha: sha.into(), branch: request.branch.clone(), task: request.task.clone(),
        at: now, requested: false, outage: false,
    });
    persist_receipt_json(&path, &serde_json::to_value(&incidents)?)?;
    let stopped = delivery.attempt != 1 || !Application.rerun(&request.repo, repo, &run.to_string(), true);
    if !stopped {
        incidents.last_mut().unwrap().requested = true;
        persist_receipt_json(&path, &serde_json::to_value(&incidents)?)?;
    }
    if stopped && let Some(task) = request.task_id() {
        cas_store::note_delivery_reason(root, task, &cas_store::DeliveryReason::held("ci_infrastructure"),
            Some(detail), &request.supervisor);
    }
    let recent = incidents.iter().filter(|i| &i.delivery.repo == repo && now - i.at < Duration::hours(1));
    if recent.clone().any(|i| i.outage) {
        return Ok(stopped);
    }
    let branches = recent.clone().map(|i| &i.branch).collect::<std::collections::HashSet<_>>();
    let outage = branches.len() >= 2;
    if outage || stopped {
        let (key, message) = if outage {
            let count = recent.map(|i| &i.task).collect::<std::collections::HashSet<_>>().len();
            (format!("ci-infra-outage:{repo}:{}:{}", run, delivery.attempt),
                format!("CI infrastructure outage in {repo}. {count} deliveries affected. {detail}"))
        } else {
            (format!("ci-infra-stop:{repo}:{run}"),
                format!("Automatic merge stopped for {} after a CI infrastructure failure. {detail}", request.task))
        };
        crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
            &format!("lifecycle-wake:{key}"), "supervisor", &message, Some(session),
            Some("CI infrastructure failure"), Some(cas_store::NotificationPriority::High),
            &key, Some(&cas_store::QueueOrigin::Daemon),
        )?;
        if outage {
            incidents.last_mut().unwrap().outage = true;
            persist_receipt_json(&path, &serde_json::to_value(&incidents)?)?;
        }
    }
    Ok(stopped)
}

fn live_supervisor_in(agent: &cas_types::Agent, session: &str) -> bool {
    agent.role == cas_types::AgentRole::Supervisor
        && agent.is_alive()
        && agent.factory_session.as_deref() == Some(session)
}

fn current_supervisor(
    agents: &[cas_types::Agent],
    recorded: cas_types::Agent,
    session: &str,
) -> Option<cas_types::Agent> {
    if live_supervisor_in(&recorded, session) {
        return Some(recorded);
    }
    agents
        .iter()
        .filter(|agent| {
            live_supervisor_in(agent, session) && agent.name == recorded.name
                && agent.machine_id == recorded.machine_id
        })
        .max_by_key(|agent| agent.registered_at)
        .cloned()
}

fn successor_supervisor(
    root: &Path,
    request: &Retry,
    session: &str,
) -> Result<Option<cas_types::Agent>> {
    use cas_runtime::process_liveness::{LivenessOutcome, evaluate_liveness, pid_alive, pid_matches_fingerprint};
    use cas_types::{Agent, AgentRole, AgentStatus};

    let agents = crate::store::open_agent_store(root)?;
    let recorded = match agents.get(&request.supervisor) {
        Ok(supervisor) => Some(supervisor),
        Err(cas_store::StoreError::NotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let machine = Agent::get_or_generate_machine_id();
    let local = |agent: &Agent| agent.machine_id.as_deref() == Some(machine.as_str());
    let dead = |agent: &Agent| {
        agent.status == AgentStatus::Shutdown
            || matches!(
                evaluate_liveness(agent, pid_alive, pid_matches_fingerprint),
                LivenessOutcome::Dead { .. }
            )
    };
    if session.trim().is_empty()
        || recorded.as_ref().is_some_and(|prior| {
            prior.role != AgentRole::Supervisor
                || !local(prior)
                || prior.factory_session.as_deref() != Some(request.session.as_str())
                || !dead(prior)
        })
    {
        return Ok(None);
    }
    let store = cas_store::SqliteAgentStore::open(root)?;
    for successor in agents.list(None)?.iter().filter(|agent| {
        live_supervisor_in(agent, session) && local(agent) && !dead(agent)
    }) {
        let same_supervisor = recorded.as_ref().is_some_and(|prior| {
            successor.name == prior.name && successor.registered_at > prior.registered_at
        });
        if same_supervisor
            || store.supervisor_handoffs_claimed_by(successor)?.iter().any(|handoff| {
                handoff.agent_id == request.supervisor
                    && handoff.factory_session.as_deref() == Some(request.session.as_str())
            })
        {
            return Ok(Some(successor.clone()));
        }
    }
    Ok(None)
}

fn obsolete(task: &cas_types::Task, request: &Retry) -> bool {
    task.status != cas_types::TaskStatus::AwaitingMerge
        || task.deliverables.factory_branch_anchor.as_deref() != Some(&request.sha)
}

fn expired(request: &Retry) -> bool {
    request.armed_at.is_none_or(|start| chrono::Utc::now() - start >= chrono::Duration::hours(2))
}

/// One notice for a request that stays and has to wait.
fn hold_notice(root: &Path, session: &str, key: &str, summary: &str, detail: &str) -> Result<()> {
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        key, "supervisor", detail, Some(session),
        Some(summary), Some(cas_store::NotificationPriority::Normal),
        key, Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

async fn attempt(
    root: &Path,
    request: &Retry,
    session: &str,
    successor: Option<cas_types::Agent>,
    gate_released: bool,
) -> Result<bool> {
    let notice = |detail: &str, red| notice(root, request, session, detail, red);
    let agents = crate::store::open_agent_store(root)?;
    let supervisor = if let Some(successor) = successor {
        match agents.get(&successor.id) {
            Ok(current) if live_supervisor_in(&current, session)
                && current.machine_id == successor.machine_id
                && current.registered_at == successor.registered_at => current,
            Ok(_) | Err(cas_store::StoreError::NotFound(_)) => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    } else {
        let recorded = match agents.get(&request.supervisor) {
            Ok(supervisor) => Some(supervisor),
            Err(cas_store::StoreError::NotFound(_)) => None,
            Err(error) => return Err(error.into()),
        };
        let agents = agents.list(None)?;
        let prior_exists = recorded.is_some();
        let Some(supervisor) = recorded.and_then(|prior| current_supervisor(&agents, prior, session)) else {
            if !agents.iter().any(|agent| live_supervisor_in(agent, session)) {
                return Ok(false);
            }
            let detail = if prior_exists {
                "the authorizing supervisor session is no longer live"
            } else {
                "the authorizing supervisor no longer exists"
            };
            notice(detail, None)?;
            return Ok(true);
        };
        supervisor
    };
    let tasks = crate::store::open_task_store(root)?;
    let task = if request.unparked.is_some() { None } else {
        let task = match tasks.get(&request.task) {
            Ok(task) => task,
            Err(cas_store::StoreError::NotFound(_)) => {
                notice("the parked task no longer exists", None)?;
                return Ok(true);
            }
            Err(error) => return Err(error.into()),
        };
        // A replay can arrive while a published fast-lane merge still awaits
        // deferred checks at close. Never run admission again for that landing.
        if landing_notice(root, request, &supervisor)? || task.is_terminal() {
            return Ok(true);
        }
        // request_changes or a newer park already owns the next action. Retiring
        // this obsolete intent is not a worker blocker, even after its timeout.
        if obsolete(&task, request) {
            retire_superseded_approval_for_retry(root, request);
            return Ok(true);
        }
        Some(task)
    };
    if expired(request) {
        notice(
            "the two-hour CI wait expired (or its start time is unknown); inspect CI and request the exact merge again",
            None,
        )?;
        return Ok(true);
    }
    let source = if request.unparked.is_some() { Ok(true) } else { source_matches(request) };
    if matches!(source, Ok(false)) {
        notice(
            "the parked lane moved or was reopened; re-park and request its new SHA",
            None,
        )?;
        return Ok(true);
    }
    match Application.ci_status(root, request) {
        CiStatus::Pending => return Ok(false),
        CiStatus::Cancelled { sha, repo, runs, checks } => {
            if request.ci_rerun.is_empty() {
                let worker = task.as_ref()
                    .filter(|_| !request.fast_lane)
                    .and_then(|_| request.branch.strip_prefix("factory/"));
                if let Some(worker) = worker
                    && let Some(prefix) = candidate_branch_prefix(worker)
                    && has_candidate_ci(&request.repo, &sha)
                {
                    source?;
                    use crate::worktree::git::{GitOperations, TargetPushOutcome};
                    let candidate = format!("{prefix}{sha}");
                    let previous = candidate_ci_refs(&request.repo, &prefix, false);
                    let git = GitOperations::new(request.repo.clone());
                    let outcome = git.publish_pinned_source_to_origin(
                        &candidate,
                        &sha,
                        Duration::from_secs(120),
                    );
                    if matches!(outcome, TargetPushOutcome::Pushed { .. } | TargetPushOutcome::AlreadyCurrent { .. }) {
                        if source_matches(request).is_ok_and(|matches| matches)
                            && let Err(error) = previous.and_then(|mut refs| {
                                refs.retain(|(_, older)| older != &sha);
                                delete_candidate_ci_refs(&request.repo, &refs)
                            })
                        {
                            tracing::warn!(%worker, %error, "superseded candidate CI ref cleanup deferred");
                        }
                        // Retrying the same ref and SHA is a no-op on origin.
                        mark_rerun(root, request, &checks)?;
                        return Ok(false);
                    }
                    notice(&format!("candidate CI for {sha} could not be published ({})", outcome.push_state_label()), None)?;
                    return Ok(true);
                }
                if !mark_rerun(root, request, &checks)? {
                    return Ok(false);
                }
                if runs.iter().all(|run| Application.rerun(&request.repo, &repo, run, false)) {
                    return Ok(false);
                }
            } else if checks.iter().all(|check| request.ci_rerun.contains(check)) {
                return Ok(false);
            }
            notice(CI_CANCELLED_STOP, None)?;
            return Ok(true);
        }
        CiStatus::Stopped(detail) => {
            notice(&detail, None)?;
            return Ok(true);
        }
        CiStatus::Infrastructure { sha, delivery, detail } => {
            source?;
            if request.delivery.as_ref() != Some(&delivery) && !(delivery.attempt == 2
                && request.delivery.as_ref().is_some_and(|bound| bound.attempt == 1 && bound.same_run(&delivery))
                && infra_incidents(root)?.iter().any(|i| i.requested && i.delivery.attempt == 1
                    && i.delivery.same_run(&delivery) && i.sha == sha && i.branch == request.branch && i.task == request.task))
            {
                notice("CI completed red", Some(&sha))?;
                return Ok(true);
            }
            return infrastructure_failure(root, request, session, &sha, &delivery, &detail);
        }
        CiStatus::Red { sha, detail } => {
            let detail = detail.map(|line| format!("CI completed red. {line}"));
            notice(detail.as_deref().unwrap_or("CI completed red"), Some(sha.as_str()))?;
            return Ok(true);
        }
        CiStatus::RedAlone { sha, detail } => {
            if let Some(task) = request.task_id() {
                cas_store::note_delivery_reason(root, task, &cas_store::DeliveryReason::CiRed, Some(&sha), &request.supervisor);
            }
            notice_keyed(root, request, session, &detail, &ended_key(request))?;
            return Ok(true);
        }
        CiStatus::Held(detail) => {
            hold_notice(root, session, &format!("landing-not-built:{}", ended_key(request)),
                "Landing candidate not built", &detail)?;
            return Ok(false);
        }
        CiStatus::Green { sha } => {
            if let Some(task) = request.task_id() {
                cas_store::note_delivery_reason(
                    root, task, &cas_store::DeliveryReason::CiGreen, Some(&sha), &request.supervisor,
                );
            }
        }
    }
    if let Err(error) = source {
        notice(&format!(
            "CI passed but the exact source could not be verified ({error}); check origin access and retry the parked merge"
        ), None)?;
        return Ok(true);
    }
    match Application.merge_checked(root, request, &supervisor, gate_released).await? {
        // CI can change between the poll and admission. Keep the exact-SHA retry queued.
        MergeOutcome::Pending => Ok(false),
        MergeOutcome::Reviewing => Ok(true),
        MergeOutcome::Held(message) => {
            // GH #2833: a CI-green retry joins its target's gate-run queue.
            hold_notice(root, session, &format!("merge-gate-hold:{}:{}", request.task, request.sha),
                "Merge queued behind a gate run", &message)?;
            Ok(false)
        }
        MergeOutcome::Refused(message) => {
            notice(&message, None)?;
            Ok(true)
        }
        MergeOutcome::Accepted { queued, close_held } => {
            landing_notice(root, request, &supervisor)?;
            let target_ref = if task.as_ref().is_some_and(|task| task.delivery_mode == cas_types::DeliveryMode::LocalMerge) {
                format!("refs/heads/{}", request.target)
            } else {
                format!("refs/remotes/origin/{}", request.target)
            };
            if !queued && !crate::worktree::GitOperations::new(request.repo.clone())
                .is_ancestor(&request.sha, &target_ref)
            {
                notice(&format!(
                    "CI passed but the exact delivery is absent from {target_ref}; inspect the target and retry the parked merge"
                ), None)?;
                return Ok(true);
            }
            let Some(task_id) = request.task_id() else { return Ok(true) };
            if let Some(gate) = &close_held {
                close_held_notice(root, request, &supervisor, gate)?;
            }
            tasks
                .append_note(
                    task_id,
                    &format!(
                        "Automatic CI merge retry completed for {} on {}.{}",
                        request.sha,
                        request.branch,
                        if close_held.is_some() {
                            " Merge landed; close held by the recorded task gate."
                        } else {
                            ""
                        }
                    ),
                )
                .context("record automatic retry outcome")?;
            Ok(true)
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn retirement_only_cancels_the_spent_candidate_once() {
    use serde_json::json;
    use std::fs;
    use std::io::Write;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| git(repo, args).unwrap();
    let origin = "https://github.com/acme/cas.git";
    run(&["init", "-b", "main"]);
    run(&["init", "--bare", "origin.git"]);
    run(&["remote", "add", "origin", origin]);
    let local = format!("url.{}.insteadOf", repo.join("origin.git").display());
    run(&["config", &local, origin]);
    run(&["config", "user.email", "fixture@example.test"]);
    run(&["config", "user.name", "Fixture"]);
    run(&["commit", "--allow-empty", "-m", "base"]);
    let sha = run(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "spent"]);
    let next = run(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "replacement"]);
    let reference = format!("factory/candidate/a/{sha}");
    let replacement = format!("factory/candidate/a/{next}");
    let publish = |head: &str| run(&["push", "origin", &format!("{head}:refs/heads/{reference}")]);
    run(&["push", "origin", "main", &format!("{next}:refs/heads/{replacement}")]);
    let gh = repo.join("gh");
    crate::test_paths::warm_stub(&gh, r#"#!/bin/sh
set -eu
test "$GH_HOST" = github.com
if test "$1 $2" = "repo view"; then
    case "$3" in
      acme/cas|former/project) echo '{"nameWithOwner":"Acme/Cas"}' ;;
      *) exit 97 ;;
    esac
    exit 0
fi
test "$1" = api
echo "$3 $4" >> requests
case "$3" in
  GET)
    if test -p release; then read -r signal < release; fi
    if test -f switch-origin; then git remote set-url origin https://github.com/acme/cas.git; fi
    if test -f reclaim; then git --git-dir=origin.git update-ref "$REF" "$SHA"; fi
    cat runs.json ;;
  POST)
    if test -f completed; then echo 'HTTP 409' >&2; exit 1; fi ;;
  *) exit 97 ;;
esac
"#);
    env.set(crate::github_repo::GH_BIN_ENV, gh);
    env.set("REF", format!("refs/heads/{reference}"));
    env.set("SHA", &sha);
    let spent = json!({
        "id": 50844763534_u64, "head_branch": reference, "head_sha": sha,
        "path": ".github/workflows/candidate.yml", "event": "push",
        "repository": {"full_name":"Acme/Cas"}, "head_repository": {"full_name":"Acme/Cas"},
        "status": "in_progress", "conclusion": null
    });
    let mut current = spent.clone();
    current["id"] = json!(50845598520_u64);
    current["head_branch"] = json!(replacement);
    current["head_sha"] = json!(next);
    let mut runs = vec![current, spent.clone()];
    for (key, value) in [
        ("head_branch", "main"), ("head_branch", "factory/a"), ("head_branch", &format!("factory/candidate/b/{sha}")),
        ("head_sha", next.as_str()), ("path", ".github/workflows/release.yml"),
        ("status", "completed"), ("event", "workflow_dispatch"), ("conclusion", "success"),
        ("repository", "foreign"), ("head_repository", "fork"),
    ] {
        let mut other = spent.clone();
        other["id"] = json!(runs.len());
        other[key] = if key.ends_with("repository") { json!({"full_name":value}) } else { json!(value) };
        runs.push(other);
    }
    let respond = |rows: &[serde_json::Value]| fs::write(repo.join("runs.json"),
        json!({"total_count": rows.len(), "workflow_runs": rows}).to_string()).unwrap();
    respond(&runs);
    let retire = || retire_candidate_ci(repo, &reference, &sha).unwrap().join().unwrap();
    let calls = || fs::read_to_string(repo.join("requests")).unwrap();
    publish(&sha);
    // The lookup cannot complete until retirement gives the queue control back.
    assert!(Command::new("mkfifo").current_dir(repo).arg("release").status().unwrap().success());
    let mut release = fs::OpenOptions::new().read(true).write(true).open(repo.join("release")).unwrap();
    let lookup = retire_candidate_ci(repo, &reference, &sha).unwrap();
    writeln!(release, "continue").unwrap();
    lookup.join().unwrap();
    fs::remove_file(repo.join("release")).unwrap();
    assert!(retire_candidate_ci(repo, &reference, &sha).is_none(), "lease already spent");
    assert!(git_origin_lacks_branch(repo, &reference));
    let first = calls();
    let requests: Vec<_> = first.lines().map(|line| line.split_once(' ').unwrap()).collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].0, "GET");
    let (path, query) = requests[0].1.split_once('?').unwrap();
    assert_eq!(path, "repos/Acme/Cas/actions/workflows/candidate.yml/runs");
    assert!(query.contains(&format!("head_sha={sha}")));
    assert_eq!(requests[1], ("POST", "repos/Acme/Cas/actions/runs/50844763534/cancel"));

    // A renamed repository resolves to the same run. Completion after
    // selection must not retry or affect the replacement.
    let alias = "https://github.com/former/project.git";
    run(&["config", "--add", &local, alias]);
    run(&["remote", "set-url", "origin", alias]);
    fs::write(repo.join("completed"), "").unwrap();
    publish(&sha);
    retire();
    assert_eq!(calls(), first.repeat(2));
    // Even another alias of the same repository cannot inherit the lease.
    fs::write(repo.join("switch-origin"), "").unwrap();
    publish(&sha);
    retire();
    assert_eq!(run(&["config", "--get", "remote.origin.url"]), origin);
    assert_eq!(calls().matches("POST").count(), 2);
    fs::remove_file(repo.join("switch-origin")).unwrap();
    fs::write(repo.join("reclaim"), "").unwrap();
    publish(&sha);
    retire();
    assert!(!git_origin_lacks_branch(repo, &reference), "ref reclaimed during lookup");
    fs::remove_file(repo.join("reclaim")).unwrap();
    let mut duplicate = spent;
    duplicate["id"] = json!(50844763535_u64);
    duplicate["status"] = json!("queued");
    runs.push(duplicate);
    respond(&runs);
    retire();
    runs.pop();
    respond(&runs);
    publish(&next);
    assert!(retire_candidate_ci(repo, &reference, &sha).is_none(), "changed lease");
    assert!(run(&["ls-remote", "origin", &reference]).starts_with(&next));
    run(&["push", "origin", &format!("+{sha}:refs/heads/{reference}")]);
    run(&["update-ref", "refs/heads/main", &sha]);
    retire();
    assert_eq!(calls().matches("POST").count(), 2, "reclaimed, ambiguous and landed runs protected");
    assert!(run(&["ls-remote", "origin", &replacement]).starts_with(&next));
    env.set("CAS_TEST_GH_BUDGET", "1");
    crate::gh_budget::set_backoff(Duration::from_secs(120));
    let before = calls();
    publish(&sha);
    retire();
    assert_eq!(calls(), before);
    assert!(git_origin_lacks_branch(repo, &reference));
}

#[cfg(test)]
#[tokio::test]
async fn reopened_merge_intent_retires_without_worker_blocker_cas_ae2c() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.factory_session = Some("ci-retry".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let mut task = cas_types::Task::new("cas-reopened".into(), "returned delivery".into());
    task.status = cas_types::TaskStatus::InProgress;
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let request = Retry { task: task.id, worktree: "worker".into(), branch: "factory/worker".into(),
        sha: "a".repeat(40), ci_sha: "a".repeat(40), target: "epic/train".into(), repo: temp.path().into(),
        supervisor: supervisor.id, session: "ci-retry".into(), force: false, allow_trunk: false,
        cleanup: None, armed_at: Some(chrono::Utc::now()), delivery: None, ci_rerun: Vec::new(), fast_lane: false, gate_hold: None,
        unparked: None };
    assert!(attempt(&root, &request, &request.session, None, false).await.unwrap());
    assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap().is_empty());
}

#[cfg(test)]
#[tokio::test]
async fn a_task_closed_while_its_retry_is_armed_retires_the_record_cas_dc01() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let sha = "a".repeat(40);
    let mut task = cas_types::Task::new("cas-parked".into(), "parked delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(sha.clone());
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    tasks.add(&task).unwrap();
    let request = Retry { task: task.id.clone(), worktree: "worker".into(), branch: "factory/worker".into(),
        sha: sha.clone(), ci_sha: sha, target: "main".into(), repo: temp.path().into(),
        supervisor: "gone".into(), session: "dead-factory".into(), force: false, allow_trunk: false,
        cleanup: None, armed_at: Some(chrono::Utc::now()), delivery: None, ci_rerun: Vec::new(), fast_lane: false,
        gate_hold: None, unparked: None };
    let record = directory(&root).join("cas-parked.json");

    arm(&root, &request).unwrap();
    assert!(is_armed(&root, &task.id));
    task.status = cas_types::TaskStatus::Closed;
    task.closed_at = Some(chrono::Utc::now());
    tasks.update(&task).unwrap();
    assert!(!record.exists(), "closing the task must retire its armed retry");

    let receipt = cas_store::build_worker_completion_receipt(
        &cas_types::WorkerCompletionReceiptInput {
            task_id: task.id.clone(), worker_agent_id: "worker".into(),
            repo_selector: "remote:github.com/org/repo".into(), source_branch: "factory/worker".into(),
            commit_sha: request.sha.clone(), merge_base_sha: "b".repeat(40), target_branch: "main".into(),
            target_sha: "c".repeat(40), proof_reference: "proof".into(), scope_summary: "scope".into(),
            artifact_path: None,
        },
        "worker",
        chrono::Utc::now(),
    );
    cas_store::create_worker_delivery_with_dispatch(
        &root, &receipt, cas_types::WorkerDeliveryState::Delivered, "worker", "supervisor",
        chrono::Utc::now() + chrono::Duration::minutes(10),
    ).unwrap();
    arm(&root, &request).unwrap();
    retry_pending(&root, "live-factory").await.unwrap();
    assert!(!record.exists(), "the runner must drop a record whose task is no longer parked");
    assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap().is_empty());
}

#[cfg(test)]
#[tokio::test]
async fn dead_pid_preparing_merge_receipt_sweep_recovers_and_preserves_live_cas_b046() {
    use std::process::Command as StdCommand;

    assert!(!receipt_process_alive(0, None));
    assert!(!receipt_process_alive(u32::MAX, None));
    let current_pid = std::process::id();
    let current_starttime = cas_runtime::process_liveness::read_pid_starttime(current_pid);
    assert!(receipt_process_alive(current_pid, current_starttime));
    if let Some(st) = current_starttime {
        assert!(!receipt_process_alive(current_pid, Some(st.wrapping_add(1))));
    }

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    let run_git = |args: &[&str]| -> String {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "test@test.com"]);
    run_git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);
    let base_sha = run_git(&["rev-parse", "main"]);

    // Branch 1: uncommitted delivery (not on main).
    run_git(&["checkout", "-b", "factory/worker-uncommitted", "main"]);
    std::fs::write(repo.join("uncommitted.txt"), "pending work\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "uncommitted work"]);
    let uncommitted_sha = run_git(&["rev-parse", "HEAD"]);

    // Branch 2: already-landed delivery (merged onto main).
    run_git(&["checkout", "-b", "factory/worker-landed", "main"]);
    std::fs::write(repo.join("landed.txt"), "landed work\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "landed work"]);
    let landed_sha = run_git(&["rev-parse", "HEAD"]);
    run_git(&["checkout", "main"]);
    run_git(&["merge", "--no-ff", "-m", "merge landed", "factory/worker-landed"]);
    let landed_target_tip = run_git(&["rev-parse", "main"]);

    // Branch 3: uncommitted delivery for recycled-PID starttime mismatch case.
    run_git(&["checkout", "-b", "factory/worker-recycled", &base_sha]);
    std::fs::write(repo.join("recycled.txt"), "recycled work\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "recycled work"]);
    let recycled_sha = run_git(&["rev-parse", "HEAD"]);
    run_git(&["checkout", "main"]);

    std::fs::create_dir(repo.join(".cas")).unwrap();
    std::fs::write(repo.join(".cas/config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
    let root = crate::store::init_cas_dir(repo).unwrap();
    let repo_selector = "project:fixture".to_string();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let add_parked = |id: &str, assignee: &str, sha: &str, selector: &str| {
        let mut task = cas_types::Task::new(id.into(), format!("delivery {id}"));
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.assignee = Some(assignee.into());
        task.deliverables.factory_branch_anchor = Some(sha.into());
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: selector.into(),
            target_branch: "main".into(),
        });
        tasks.add(&task).unwrap();
    };
    add_parked("cas-dead-uncommitted", "worker-uncommitted", &uncommitted_sha, &repo_selector);
    add_parked("cas-dead-landed", "worker-landed", &landed_sha, &repo_selector);
    add_parked("cas-live-locked", "worker-uncommitted", &uncommitted_sha, &repo_selector);
    add_parked("cas-live-pid", "worker-uncommitted", &uncommitted_sha, &repo_selector);
    add_parked("cas-dead-recycled", "worker-recycled", &recycled_sha, &repo_selector);
    // 6. Foreign declared work_target: must fail closed to Unknown, never Uncommitted.
    let foreign_sha = "f".repeat(40);
    add_parked(
        "cas-dead-foreign",
        "worker-foreign",
        &foreign_sha,
        "project:github.com/org/other-repo",
    );

    let receipts_dir = root.join("merge-receipts");
    std::fs::create_dir_all(&receipts_dir).unwrap();
    let write_active_receipt =
        |fp: &str, id: &str, task_id: &str, source: &str, pid: u32, starttime: Option<u64>| {
            let mut body = serde_json::json!({
                "receipt_id": id,
                "task_id": task_id,
                "source": source,
                "process_id": pid,
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS",
            });
            if let Some(st) = starttime {
                body["process_starttime"] = st.into();
            }
            let receipt_path = receipts_dir.join(format!("{id}.json"));
            std::fs::write(&receipt_path, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
            let active_path = receipts_dir.join(format!("{fp}.active"));
            std::fs::write(&active_path, serde_json::to_vec(&id).unwrap()).unwrap();
            (active_path, receipt_path)
        };

    // 1. Dead-PID uncommitted receipt (no merge-ci-retries directory at all!).
    let dead_uncommitted_id = "11111111-1111-4111-8111-111111111111";
    let (dead_uncommitted_active, dead_uncommitted_receipt) = write_active_receipt(
        "fp-dead-uncommitted",
        dead_uncommitted_id,
        "cas-dead-uncommitted",
        "factory/worker-uncommitted",
        u32::MAX,
        None,
    );

    // 2. Dead-PID already-landed receipt.
    let dead_landed_id = "22222222-2222-4222-8222-222222222222";
    let (dead_landed_active, dead_landed_receipt) = write_active_receipt(
        "fp-dead-landed",
        dead_landed_id,
        "cas-dead-landed",
        "factory/worker-landed",
        u32::MAX,
        None,
    );

    // 3. Live-locked receipt (`.running` flock held; even a stale PID must never be touched).
    let live_locked_id = "33333333-3333-4333-8333-333333333333";
    let (live_locked_active, live_locked_receipt) = write_active_receipt(
        "fp-live-locked",
        live_locked_id,
        "cas-live-locked",
        "factory/worker-uncommitted",
        u32::MAX,
        None,
    );
    let live_running_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(live_locked_active.with_extension("running"))
        .unwrap();
    live_running_lock.lock_exclusive().unwrap();

    // 4. Live-PID receipt (`.running` unlocked, live matching PID + starttime).
    let live_pid_id = "44444444-4444-4444-8444-444444444444";
    let (live_pid_active, live_pid_receipt) = write_active_receipt(
        "fp-live-pid",
        live_pid_id,
        "cas-live-pid",
        "factory/worker-uncommitted",
        current_pid,
        current_starttime,
    );

    // 5. Recycled-PID receipt (live PID number, wrong starttime fingerprint).
    let recycled_id = "55555555-5555-4555-8555-555555555555";
    let recycled_case = current_starttime.map(|st| {
        write_active_receipt(
            "fp-dead-recycled",
            recycled_id,
            "cas-dead-recycled",
            "factory/worker-recycled",
            current_pid,
            Some(st.wrapping_add(1)),
        )
    });

    // 6. Foreign declared work_target receipt: must classify Unknown (never Uncommitted).
    let foreign_id = "66666666-6666-4666-8666-666666666666";
    let (foreign_active, foreign_receipt) = write_active_receipt(
        "fp-dead-foreign",
        foreign_id,
        "cas-dead-foreign",
        "factory/worker-foreign",
        u32::MAX,
        None,
    );
    let foreign_status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&foreign_receipt).unwrap()).unwrap();
    assert_eq!(
        classify_dead_merge_receipt(
            &root,
            &foreign_status,
            Some("cas-dead-foreign"),
            Some("factory/worker-foreign"),
            None,
        ),
        DeadMergeDisposition::Unknown,
        "foreign declared work_target must fail closed to Unknown instead of falling back to default_repo"
    );

    // Run twice to prove idempotent notice deduplication even without merge-ci-retries/.
    assert!(!directory(&root).exists());
    retry_pending(&root, "sweep-factory").await.unwrap();
    retry_pending(&root, "sweep-factory").await.unwrap();

    // 1. Dead uncommitted receipt: interrupted + UNKNOWN + .active removed + one notice.
    assert!(!dead_uncommitted_active.exists());
    let updated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&dead_uncommitted_receipt).unwrap()).unwrap();
    assert_eq!(updated["state"], "interrupted");
    assert_eq!(updated["mutation_outcome"], "UNKNOWN");

    // 2. Dead already-landed receipt: completed + COMMITTED + .active removed + no error notice.
    assert!(!dead_landed_active.exists());
    let landed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&dead_landed_receipt).unwrap()).unwrap();
    assert_eq!(landed["state"], "completed");
    assert_eq!(landed["mutation_outcome"], "COMMITTED");
    assert!(
        landed["commit"]
            .as_str()
            .is_some_and(|text| text.contains(&landed_target_tip)),
        "landed receipt should name target tip: {landed}"
    );

    // 3 & 4. Live negative controls: completely untouched!
    for (label, active, receipt) in [
        ("live-locked", &live_locked_active, &live_locked_receipt),
        ("live-pid", &live_pid_active, &live_pid_receipt),
    ] {
        assert!(active.exists(), "{label}: active pointer must remain untouched");
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
        assert_eq!(saved["state"], "preparing", "{label}: state must stay preparing");
        assert_eq!(saved["mutation_outcome"], "IN_PROGRESS", "{label}: outcome must stay IN_PROGRESS");
    }
    drop(live_running_lock);

    // 5. Recycled PID with mismatched starttime: detected as dead and recovered.
    if let Some((recycled_active, recycled_receipt)) = &recycled_case {
        assert!(!recycled_active.exists());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(recycled_receipt).unwrap()).unwrap();
        assert_eq!(saved["state"], "interrupted");
        assert_eq!(saved["mutation_outcome"], "UNKNOWN");
    }

    // 6. Foreign declared work_target: swept as interrupted/UNKNOWN, notice must NOT claim confirmed not on target.
    assert!(!foreign_active.exists());
    let foreign_after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&foreign_receipt).unwrap()).unwrap();
    assert_eq!(foreign_after["state"], "interrupted");
    assert_eq!(foreign_after["mutation_outcome"], "UNKNOWN");

    // Check deduplicated supervisor notices in prompt_queue.
    let prompts = crate::store::open_prompt_queue_store(&root)
        .unwrap()
        .peek_all(20)
        .unwrap();
    let expected_notices = 2 + usize::from(recycled_case.is_some());
    assert_eq!(
        prompts.len(),
        expected_notices,
        "expected exactly {expected_notices} deduplicated notice(s): {prompts:?}"
    );
    let foreign_notice = prompts
        .iter()
        .find(|row| row.source == format!("lifecycle-wake:merge-receipt-interrupted:{foreign_id}"))
        .expect("notice for foreign dead receipt");
    assert!(
        !foreign_notice.prompt.contains("confirmed not on target"),
        "unverified foreign work_target must not claim confirmed uncommitted: {}",
        foreign_notice.prompt
    );
    assert!(foreign_notice.prompt.contains("Check target ancestry"));
    let uncommitted_notice = prompts
        .iter()
        .find(|row| row.source == format!("lifecycle-wake:merge-receipt-interrupted:{dead_uncommitted_id}"))
        .expect("notice for dead uncommitted receipt");
    assert_eq!(uncommitted_notice.target, "supervisor");
    assert_eq!(uncommitted_notice.factory_session.as_deref(), Some("sweep-factory"));
    assert!(uncommitted_notice.prompt.contains("cas-dead-uncommitted"));
    let blocker = crate::prompt_revalidation::parse_blocker_envelope(&uncommitted_notice.prompt)
        .expect("interrupted receipt notice must carry a corroborated blocker wake envelope");
    assert_eq!(blocker.task_id.as_deref(), Some("cas-dead-uncommitted"));
    assert!(
        !prompts.iter().any(|row| row.prompt.contains("cas-dead-landed")
            || row.prompt.contains("cas-live-locked")
            || row.prompt.contains("cas-live-pid")),
        "landed and live receipts must not emit interrupted notices: {prompts:?}"
    );
}
