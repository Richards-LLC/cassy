//! Durable, supervisor-authorized retries of merges refused only for CI or
//! held behind a target's in-flight gate run (GH #2833).
//! The daemon runs these off its control loop. A retry re-enters worktree_merge
//! with the original options, and never grants an override or relaxes its gates.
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
    fn rerun(&self, cwd: &Path, repo: &str, run: &str) -> bool;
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

/// cas-38c3: how one daemon re-entry settled, mapped directly from the merge
/// handler's one post-processor (`merge_response::settle`).
#[derive(Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// CI, this delivery's own merge or the target lock still pending. The
    /// intent keeps its place.
    Pending,
    /// GH #2833: queued behind the target's in-flight gate run.
    GateHeld(String),
    /// Held for an automatic or recorded continuation (a verdict marker).
    /// The intent retires quietly.
    HeldQuiet,
    /// Held by a gate only a person can clear. The queue place is released,
    /// the intent retires and the supervisor gets one notice naming `hold`.
    HeldNeedsAction { hold: String, detail: String },
    /// Refused for good; `ci_red` names the red lane SHA.
    Refused { detail: String, ci_red: Option<String> },
    Landed,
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
    /// cas-38c3: a merge that queued on the target lock. The intent keeps its
    /// queue place after the waiter stops, lands on its turn and never times out.
    #[serde(default)]
    pub target_queue: Option<TargetQueue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetQueue {
    /// When this entry's turn found CI still pending; bounds that wait.
    #[serde(default)]
    pub turn_at: Option<chrono::DateTime<chrono::Utc>>,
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
    intent_path(root, task).exists()
}

pub fn intent_path(root: &Path, task: &str) -> PathBuf {
    directory(root).join(format!("{task}.json"))
}

/// cas-38c3: a merge with queue `key` at `sha` took its target lock, so its
/// queued intent is spent. Other intents for the key are kept.
pub fn withdraw_queued(root: &Path, key: &str, sha: &str) {
    let path = intent_path(root, key);
    if let Some(request) = std::fs::read(&path).ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok())
        .filter(|request| request.target_queue.is_some() && request.gate_hold.is_none() && request.sha == sha)
    {
        retire_unless_replaced(&path, &request);
    }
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
    if request.gate_hold.is_none() && request.target_queue.is_none()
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
        match (&request.gate_hold, &request.target_queue) {
            (Some(head), _) => armed(&cas_store::DeliveryReason::held("G-178"), head),
            (None, Some(_)) => armed(&cas_store::DeliveryReason::held(cas_store::TARGET_LOCK_QUEUED), &request.sha),
            (None, None) => armed(&cas_store::DeliveryReason::CiPending, &request.ci_sha),
        }
    }
    Ok(())
}

/// Minimal result shared with the normal CI admission classifier.
#[derive(Debug, PartialEq, Eq)]
pub enum CiStatus {
    Green { sha: String },
    Red { sha: String },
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
        format!("merge-ci-retry:{}:{}", request.task, request.sha)
    };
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
        &key,
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

/// Where a landing of `request` is published: a LocalMerge delivery lands on
/// its local target, every other one on origin's.
fn target_ref(root: &Path, request: &Retry) -> String {
    let local = request.task_id()
        .and_then(|task| crate::store::open_task_store(root).ok()?.get(task).ok())
        .is_some_and(|task| task.delivery_mode == cas_types::DeliveryMode::LocalMerge);
    if local {
        format!("refs/heads/{}", request.target)
    } else {
        format!("refs/remotes/origin/{}", request.target)
    }
}

/// Recover the exact recorded landing, including after enqueue failed or the
/// daemon exited before consuming its intent. Never substitute today's HEAD.
fn landing_notice(root: &Path, request: &Retry, supervisor: &cas_types::Agent) -> Result<()> {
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
    let landed = match transactional {
        Some(sha) => Some(sha),
        None => cas_store::observed_delivery_merges_into(root, &request.target)?
            .into_iter().rev()
            .find(|merge| merge.task_id == request.task
                && merge.source_branch == request.branch
                && merge.source_commit_sha == request.sha)
            .map(|merge| merge.merge_commit_sha),
    };
    let Some(landed) = landed else { return Ok(()); };
    // A local merge record alone does not prove publication. The normal push
    // updates this tracking ref; no notice is sent for an unpublished merge.
    let git = crate::worktree::GitOperations::new(request.repo.clone());
    if !git.is_ancestor(&landed, &target_ref(root, request)) {
        return Ok(());
    }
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
    Ok(())
}

/// Re-enter the real merge handler for one durable session's ready requests.
/// Public only for the integration harness; this is not a stable library API.
#[doc(hidden)]
pub async fn retry_pending(root: &Path, session: &str) -> Result<()> {
    let dir = directory(root);
    if !dir.exists() {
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
            retire_unless_replaced(&path, &request);
            continue;
        }
        if crate::worktree::target_lock::queue_turn(root, &request.task)
            == crate::worktree::target_lock::QueueTurn::Waiting
        {
            continue;
        }
        let successor = if request.session == session {
            None
        } else {
            match successor_supervisor(root, &request, session) {
                Ok(Some(supervisor)) => Some(supervisor),
                Ok(None) => {
                    if !session_live(root, &request.session).unwrap_or(true) {
                        leave_queue(root, &request);
                    }
                    continue;
                }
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
    for (path, request, successor) in requests {
        let gate_released = released.get(&(request.repo.clone(), request.target.clone())) == Some(&true);
        if request.gate_hold.is_some() && !gate_released && !expired(&request) {
            continue;
        }
        match attempt(root, &request, session, successor, gate_released).await {
            Ok(false) => {}
            Ok(true) => retire_unless_replaced(&path, &request),
            Err(error) => {
                // Transport/store outages retain intent; they are not a CI
                // result and must not turn a temporary outage into a merge.
                tracing::warn!(task=%request.task, %error, "CI merge retry deferred");
            }
        }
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

fn delivery_landed(root: &Path, request: &Retry) -> Result<bool> {
    Ok(cas_store::get_latest_worker_delivery(root, &request.task)?
        .is_some_and(|(receipt, transaction)| {
            receipt.commit_sha == request.sha
                && matches!(
                    transaction.state,
                    cas_types::WorkerDeliveryState::Merged
                        | cas_types::WorkerDeliveryState::CloseReady
                        | cas_types::WorkerDeliveryState::Delivered
                )
        }))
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

/// GH #2833: one notice when a CI-green retry joins its target's gate-run queue.
fn hold_notice(root: &Path, request: &Retry, session: &str, detail: &str) -> Result<()> {
    let key = format!("merge-gate-hold:{}:{}", request.task, request.sha);
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        &key, "supervisor", detail, Some(session),
        Some("Merge queued behind a gate run"), Some(cas_store::NotificationPriority::Normal),
        &key, Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

fn leave_queue(root: &Path, request: &Retry) {
    crate::worktree::target_lock::leave_queue(root, &request.task);
}

/// cas-38c3: one notice when a queued merge's turn met a hold only a person
/// can clear. It names the hold; the queue place is already released.
fn held_notice(root: &Path, request: &Retry, session: &str, hold: &str, detail: &str) -> Result<()> {
    if let Some(task) = request.task_id() {
        cas_store::note_delivery_reason(root, task, &cas_store::DeliveryReason::held(hold), Some(detail), &request.supervisor);
    }
    // One notice per durable request occurrence and hold: a replayed outcome
    // is idempotent, a new attempt or a different hold is told again.
    let occurrence = request.armed_at.map_or_else(|| "unarmed".to_string(), |at| at.timestamp_micros().to_string());
    let key = format!("merge-held:{}:{}:{occurrence}:{hold}", request.task, request.sha);
    let body = format!(
        "Queued merge of {} at {} is held by {hold} and left the target queue: {detail}\nClear {hold}, then request the merge again.",
        request.task, request.sha,
    );
    crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
        &format!("lifecycle-wake:{key}"), "supervisor", &body, Some(session),
        Some(&format!("Queued merge held by {hold}")), Some(cas_store::NotificationPriority::Normal),
        &key, Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(())
}

/// cas-38c3: a queued entry that took its turn but found CI still pending
/// waits on a clock that starts at that turn, never inside the target lock.
fn queued_pending(root: &Path, request: &Retry, session: &str) -> Result<bool> {
    use crate::worktree::target_lock::{QueueTurn, queue_turn};
    if queue_turn(root, &request.task) != QueueTurn::NotQueued {
        return Ok(false);
    }
    match request.target_queue.as_ref().and_then(|queue| queue.turn_at) {
        None => {
            let mut stamped = request.clone();
            stamped.target_queue = Some(TargetQueue { turn_at: Some(chrono::Utc::now()) });
            replace(root, request, &stamped)?;
            Ok(false)
        }
        Some(turn) if chrono::Utc::now() - turn >= chrono::Duration::hours(2) => {
            notice(root, request, session,
                "CI did not finish within two hours of this merge's queue turn; inspect CI and request the exact merge again",
                None)?;
            Ok(true)
        }
        Some(_) => Ok(false),
    }
}

/// Write `next` over `current` unless a newer intent replaced it.
fn replace(root: &Path, current: &Retry, next: &Retry) -> Result<bool> {
    let dir = directory(root);
    let path = intent_path(root, &current.task);
    let on_disk = std::fs::read(&path).ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok());
    if on_disk.as_ref() != Some(current) {
        return Ok(false);
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(std::io::Write::by_ref(&mut temporary), next)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(true)
}

/// cas-38c3: a merge with queue `key` at `sha` entered its target's lock
/// queue. An armed record for that SHA becomes a queued entry and keeps its
/// identity (a gate-held record leaves the gate queue for the lock queue);
/// any other record is replaced by `request`. False when nothing is queued.
pub fn enqueue(root: &Path, key: &str, sha: &str, request: Option<&Retry>) -> Result<bool> {
    let current = std::fs::read(intent_path(root, key)).ok()
        .and_then(|bytes| serde_json::from_slice::<Retry>(&bytes).ok());
    match (current, request) {
        (Some(current), _) if current.sha == sha => {
            if current.target_queue.is_none() || current.gate_hold.is_some() {
                let mut queued = current.clone();
                queued.target_queue = Some(TargetQueue::default());
                queued.gate_hold = None;
                replace(root, &current, &queued)?;
                if let Some(task) = queued.task_id() {
                    cas_store::note_delivery_reason(root, task,
                        &cas_store::DeliveryReason::held(cas_store::TARGET_LOCK_QUEUED), Some(sha), &queued.supervisor);
                }
            }
            Ok(true)
        }
        (_, Some(request)) => arm(root, request).map(|()| true),
        (_, None) => Ok(false),
    }
}

/// Whether `session` still has a live supervisor to drain its entries.
fn session_live(root: &Path, session: &str) -> Result<bool> {
    Ok(crate::store::open_agent_store(root)?.list(None)?.iter().any(|agent| live_supervisor_in(agent, session)))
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
                leave_queue(root, request);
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
        if task.is_terminal() {
            landing_notice(root, request, &supervisor)?;
            return Ok(true);
        }
        if delivery_landed(root, request)? {
            landing_notice(root, request, &supervisor)?;
            return Ok(true);
        }
        // request_changes or a newer park already owns the next action. Retiring
        // this obsolete intent is not a worker blocker, even after its timeout.
        if obsolete(&task, request) { return Ok(true); }
        Some(task)
    };
    // cas-38c3: a queued entry is identity plus a queue place. At its turn,
    // ordinary admission alone judges CI, source, fast lane and delivery mode.
    let queued = request.target_queue.is_some();
    if !queued {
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
                    if runs.iter().all(|run| Application.rerun(&request.repo, &repo, run)) {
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
            CiStatus::Red { sha } => {
                notice("CI completed red", Some(sha.as_str()))?;
                return Ok(true);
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
    }
    match Application.merge_checked(root, request, &supervisor, gate_released).await? {
        // CI can change between the poll and admission. Keep the exact-SHA retry queued.
        MergeOutcome::Pending if queued => queued_pending(root, request, session),
        MergeOutcome::Pending => Ok(false),
        MergeOutcome::GateHeld(message) => {
            hold_notice(root, request, session, &message)?;
            Ok(false)
        }
        MergeOutcome::HeldQuiet => {
            leave_queue(root, request);
            Ok(true)
        }
        MergeOutcome::HeldNeedsAction { hold, detail } => {
            leave_queue(root, request);
            held_notice(root, request, session, &hold, &detail)?;
            Ok(true)
        }
        MergeOutcome::Refused { detail, ci_red } => {
            leave_queue(root, request);
            notice(&detail, ci_red.as_deref())?;
            Ok(true)
        }
        MergeOutcome::Landed => {
            landing_notice(root, request, &supervisor)?;
            let target_ref = target_ref(root, request);
            if !crate::worktree::GitOperations::new(request.repo.clone())
                .is_ancestor(&request.sha, &target_ref)
            {
                notice(&format!(
                    "CI passed but the exact delivery is absent from {target_ref}; inspect the target and retry the parked merge"
                ), None)?;
                return Ok(true);
            }
            let Some(task_id) = request.task_id() else { return Ok(true) };
            // The landing's close outcome, read once here rather than by every merge caller.
            let close_held = tasks.get(task_id).is_ok_and(|task| !task.is_terminal());
            tasks
                .append_note(
                    task_id,
                    &format!(
                        "Automatic CI merge retry completed for {} on {}.{}",
                        request.sha,
                        request.branch,
                        if close_held {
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
        cleanup: None, armed_at: Some(chrono::Utc::now()), ci_rerun: Vec::new(), fast_lane: false, gate_hold: None,
        unparked: None, target_queue: None };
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
        cleanup: None, armed_at: Some(chrono::Utc::now()), ci_rerun: Vec::new(), fast_lane: false,
        gate_hold: None, unparked: None, target_queue: None };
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

/// cas-38c3: an actionable-hold notice is bound to its request occurrence and
/// hold. A replay is idempotent; a different hold or a new attempt on the same
/// task and SHA each deliver their own notice.
#[cfg(test)]
#[test]
fn each_hold_on_one_request_and_each_new_attempt_gets_its_own_notice_cas_38c3() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let request = Retry { task: "cas-held".into(), worktree: "worker".into(), branch: "factory/worker".into(),
        sha: "a".repeat(40), ci_sha: "a".repeat(40), target: "main".into(), repo: temp.path().into(),
        supervisor: "owner".into(), session: "factory".into(), force: false, allow_trunk: false,
        cleanup: None, armed_at: Some(chrono::Utc::now()), ci_rerun: Vec::new(), fast_lane: false,
        gate_hold: None, unparked: None, target_queue: Some(TargetQueue::default()) };
    let held = || crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap()
        .into_iter().filter(|prompt| prompt.source.split(':').nth(1) == Some("merge-held")).count();

    held_notice(&root, &request, "factory", "G-92", "project hold").unwrap();
    held_notice(&root, &request, "factory", "G-92", "project hold").unwrap();
    assert_eq!(held(), 1, "a replayed outcome is idempotent");
    held_notice(&root, &request, "factory", "G-95", "peer ask").unwrap();
    assert_eq!(held(), 2, "a second, different hold on the same task and SHA is delivered");
    let rearmed = Retry { armed_at: request.armed_at.map(|at| at + chrono::Duration::seconds(1)), ..request.clone() };
    held_notice(&root, &rearmed, "factory", "G-92", "project hold").unwrap();
    assert_eq!(held(), 3, "a new attempt with the same hold is delivered");
}
