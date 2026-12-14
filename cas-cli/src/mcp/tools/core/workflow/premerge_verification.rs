//! The existing task verifier reviews an immutable merge candidate before publication.
//! Candidate preparation never holds the integration target lock. Promotion retains
//! the original dispatch and records the exact candidate-to-landed tree mapping.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use cas_types::{
    RepositoryProofBoundary, Task, Verification, VerificationDispatch, VerificationProvenance,
    VerificationStatus,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::mcp::tools::core::imports::*;
use crate::mcp::tools::core::task::lifecycle::{repository_proof, review_tier};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub cas_root: PathBuf,
    pub task_id: String,
    pub repository: PathBuf,
    pub source_branch: String,
    pub source_sha: String,
    pub target_branch: String,
    pub target_sha: String,
    pub tree: String,
    pub context_digest: String,
    pub proof: RepositoryProofBoundary,
    pub preparation_ms: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_supervisor_call: Option<InheritedSupervisorCall>,
}

enum CandidatePreparation {
    Ready(Result<Candidate, McpError>),
    Pending(Option<std::thread::JoinHandle<()>>),
}

#[derive(Default)]
struct CandidatePreparationFlight {
    result: Mutex<Option<Result<Candidate, McpError>>>,
    ready: Condvar,
}

fn candidate_preparations() -> &'static Mutex<HashMap<String, Arc<CandidatePreparationFlight>>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, Arc<CandidatePreparationFlight>>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

struct CandidatePreparationClaim(String);

impl Drop for CandidatePreparationClaim {
    fn drop(&mut self) {
        candidate_preparations().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

fn bounded_candidate_preparation(
    key: String,
    wait: std::time::Duration,
    prepare: impl FnOnce() -> Result<Candidate, McpError> + Send + 'static,
    detached: impl FnOnce(&Result<Candidate, McpError>) + Send + 'static,
) -> CandidatePreparation {
    let flight = {
        let mut active = candidate_preparations().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flight) = active.get(&key).cloned() {
            drop(active);
            // A concurrent exact receipt shares the same bounded build. Only a
            // real timeout may hold it; coalescing alone is not a pending result.
            let (result, _) = flight.ready.wait_timeout_while(
                flight.result.lock().unwrap_or_else(|e| e.into_inner()), wait,
                |result| result.is_none(),
            ).unwrap_or_else(|e| e.into_inner());
            return match result.clone() {
                Some(result) => CandidatePreparation::Ready(result),
                None => CandidatePreparation::Pending(None),
            };
        }
        let flight = Arc::new(CandidatePreparationFlight::default());
        active.insert(key.clone(), flight.clone());
        flight
    };
    let claim = CandidatePreparationClaim(key);
    let phase = crate::mcp::tools::service::mutation_receipt::phase("candidate_preparation");
    let (send, receive) = std::sync::mpsc::channel();
    // Receipt acknowledgement closes the timeout/send race: a completed result
    // that missed the response still produces its existing supervisor notice.
    let (acknowledge, acknowledged) = std::sync::mpsc::channel();
    let build_flight = flight.clone();
    let job = std::thread::Builder::new().name("premerge-candidate".into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(prepare))
            .unwrap_or_else(|_| Err(fail("candidate preparation worker panicked; retry the merge")));
        drop(phase);
        *build_flight.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
        build_flight.ready.notify_all();
        drop(claim);
        if send.send(result.clone()).is_err() || acknowledged.recv().is_err() {
            detached(&result);
        }
    });
    let job = match job {
        Ok(job) => job,
        Err(error) => {
            let result = Err(fail(error));
            *flight.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
            flight.ready.notify_all();
            return CandidatePreparation::Ready(result);
        }
    };
    match receive.recv_timeout(wait) {
        Ok(result) => {
            let _ = acknowledge.send(());
            CandidatePreparation::Ready(result)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => CandidatePreparation::Pending(Some(job)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => CandidatePreparation::Ready(Err(
            fail("candidate preparation worker stopped before returning its result; retry the merge"))),
    }
}

fn approved_delivery(
    root: &Path, task_id: &str, source: &str, source_sha: &str, target: &str,
) -> Option<VerificationDispatch> {
    let dispatch = cas_store::get_latest_verification_dispatch(root, task_id).ok()??;
    let approved = cas_store::get_verification_for_dispatch(root, &dispatch.id).ok()?
        .is_some_and(|verdict| verdict.status == VerificationStatus::Approved);
    let candidate = candidate_for_dispatch(root, &dispatch).ok()??;
    (dispatch.state == cas_types::VerificationDispatchState::Resolved && approved
        && candidate.source_branch == source && candidate.source_sha == source_sha
        && candidate.target_branch == target).then_some(dispatch)
}

/// What the supervisor's `worktree_merge` retry would do with this finished
/// candidate: land an approved delivery, or dispatch the pre-merge reviewer.
/// A hold that reports on its own (a live review of this tip, or a preparation
/// that notifies when it ends) is success; anything else is a failure to report.
fn continue_delivery(core: &CasCore, task: &Task, source: &str, candidate: &Candidate) -> Result<(), String> {
    let dispatch = if let Some(dispatch) = approved_delivery(&core.cas_root, &task.id,
        &candidate.source_branch, &candidate.source_sha, &candidate.target_branch)
    {
        dispatch
    } else {
        match core.prepare_premerge_verification(task, &candidate.repository, source, &candidate.target_branch) {
            Err(error) => {
                let reviewing = cas_store::get_latest_verification_dispatch(&core.cas_root, &task.id).ok().flatten()
                    .filter(|dispatch| matches!(dispatch.state,
                        cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed))
                    .and_then(|dispatch| candidate_for_dispatch(&core.cas_root, &dispatch).ok().flatten())
                    .is_some_and(|reviewed| reviewed.source_sha == candidate.source_sha);
                let preparing = error.data.as_ref().is_some_and(|data| data["reason"] == "candidate_preparation_pending");
                if !(reviewing || preparing) { return Err(error.message.to_string()); }
                if let Err(failure) = walk_forecast_notice(core, task, &error) {
                    tracing::warn!(task_id = %task.id, error = %failure, "Production walk forecast notice failed");
                }
                return Ok(());
            }
            Ok(Some(approval)) => cas_store::get_verification_dispatch(&core.cas_root, &approval.dispatch_id)
                .map_err(|error| error.to_string())?,
            Ok(None) => return Err("no pre-merge review was dispatched".into()),
        }
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build()
        .map_err(|e| e.to_string())
        .and_then(|runtime| runtime.block_on(crate::async_runtime::heap_future(||
            automatic::approved(core, &dispatch))).map_err(|e| e.message.to_string()))
        .map(drop)
}

fn walk_forecast_notice(core: &CasCore, task: &Task, held: &McpError) -> Result<(), String> {
    let Some(forecast) = held.data.as_ref().and_then(|data| data["production_batch_qa"].as_str()) else {
        return Ok(());
    };
    let agents = core.open_agent_store().map_err(|e| e.to_string())?.list(None)
        .map_err(|e| e.to_string())?;
    let owner = core.get_agent_id().map_err(|e| e.to_string())?;
    let recipient = crate::supervisor_notices::resolve(&agents, Some(&owner), None);
    crate::supervisor_notices::enqueue_with_context(&core.cas_root, &recipient, "production_walk_forecast",
        &format!("Task {} needs a production browser walk and its review has started; staff the walk now: {forecast}", task.id),
        &format!("{}:{:x}", task.id, Sha256::digest(forecast)),
        Some(serde_json::json!({"task_id": task.id, "branch_tip": task.deliverables.factory_branch_anchor})))
        .map_err(|e| e.to_string())
}

fn candidate_preparation_notice(
    core: &CasCore, task: &Task, source: &str, key: &str,
    result: &Result<Candidate, McpError>,
) {
    let notify = || -> Result<(), String> {
        let current = core.open_task_store().map_err(|e| e.to_string())?
            .get(&task.id).map_err(|e| e.to_string())?;
        if current.is_terminal() || current.status != task.status
            || current.deliverables.factory_branch_anchor != task.deliverables.factory_branch_anchor
            || current.deliverables.work_target != task.deliverables.work_target
        { return Ok(()); }
        let failure = match result {
            Ok(candidate) => match continue_delivery(core, &current, source, candidate) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            },
            Err(error) => error.to_string(),
        };
        let retry = format!("factory action=worktree_merge id={source} task_id={}", task.id);
        let agents = core.open_agent_store().map_err(|e| e.to_string())?.list(None)
            .map_err(|e| e.to_string())?;
        let owner = core.get_agent_id().map_err(|e| e.to_string())?;
        let recipient = crate::supervisor_notices::resolve(&agents, Some(&owner), None);
        // Each failed attempt is its own occurrence: a retry resolves the
        // same build key, and the idempotent queue dropped every failure
        // after the first, so the held retry never resolved (GH #2106).
        crate::supervisor_notices::enqueue_with_context(&core.cas_root, &recipient, "premerge_candidate_failed",
            &format!("Merge candidate for {} failed: {}. Resolve the failure, then retry {retry}.", task.id,
                crate::mcp::tools::service::agent_search_system::system::redact_known_credentials(&failure)),
            &format!("{key}:{}", uuid::Uuid::new_v4()),
            Some(serde_json::json!({"task_id":task.id, "branch_tip":current.deliverables.factory_branch_anchor})))
            .map_err(|e| e.to_string())
    };
    if let Err(error) = notify() {
        tracing::warn!(task_id = %task.id, %error, "Candidate preparation notice failed");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct InheritedSupervisorCall {
    pub prior_dispatch_id: String,
    pub question_verification_id: String,
    pub answer_verification_id: String,
    pub question: String,
    pub answer: String,
    pub answer_status: VerificationStatus,
    pub source_sha: String,
    pub prior_target_sha: String,
    pub target_sha: String,
}

fn inherited_supervisor_call_for_candidate(
    task: &Task,
    prior_dispatch: &VerificationDispatch,
    prior_candidate: &Candidate,
    candidate: &Candidate,
    verifications: &[Verification],
) -> Option<InheritedSupervisorCall> {
    if prior_dispatch.state != cas_types::VerificationDispatchState::Resolved
        || prior_dispatch.task_id != task.id
        || candidate.task_id != task.id
        || prior_candidate.task_id != task.id
        || prior_candidate.repository != candidate.repository
        || prior_candidate.source_branch != candidate.source_branch
        || prior_candidate.target_branch != candidate.target_branch
        || prior_candidate.context_digest != candidate.context_digest
        || prior_candidate.source_sha != candidate.source_sha
        || prior_candidate.target_sha == candidate.target_sha
        || task.deliverables.factory_branch_anchor.as_deref()
            != Some(candidate.source_sha.as_str())
        || prior_dispatch.repository.as_ref() != Some(&prior_candidate.proof)
    {
        return None;
    }

    let mut calls = verifications.iter().filter(|verification| {
        verification.dispatch_id.as_deref() == Some(prior_dispatch.id.as_str())
            && verification.provenance == VerificationProvenance::TaskVerifier
            && verification.status == VerificationStatus::SupervisorCall
            && prior_dispatch
                .verifier_agent_id
                .as_deref()
                .is_some_and(|id| verification.agent_id.as_deref() == Some(id))
            && verification.summary.to_ascii_uppercase().contains("NOT EXERCISED")
    });
    let question = calls.next()?;
    if calls.next().is_some() {
        return None;
    }
    let mut answers = verifications.iter().filter(|verification| {
        verification.dispatch_id.as_deref() == Some(prior_dispatch.id.as_str())
            && verification.provenance == VerificationProvenance::SupervisorDirect
            && verification
                .issuer_agent_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
            && matches!(verification.status, VerificationStatus::Approved | VerificationStatus::Rejected)
            && verification.created_at >= question.created_at
    });
    let answer = answers.next()?;
    if answers.next().is_some() {
        return None;
    }
    Some(InheritedSupervisorCall {
        prior_dispatch_id: prior_dispatch.id.clone(),
        question_verification_id: question.id.clone(),
        answer_verification_id: answer.id.clone(),
        question: question.summary.clone(),
        answer: answer.summary.clone(),
        answer_status: answer.status,
        source_sha: candidate.source_sha.clone(),
        prior_target_sha: prior_candidate.target_sha.clone(),
        target_sha: candidate.target_sha.clone(),
    })
}

#[derive(Debug, Clone)]
pub(crate) struct Approval {
    pub candidate: Candidate,
    pub dispatch_id: String,
    pub verdict_id: String,
    pub target_catch_up: bool,
    target_advance: TargetAdvancePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetAdvancePolicy {
    ExistingProof,
    RequireDisjoint,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Promotion {
    dispatch_id: String,
    verdict_id: String,
    source_sha: String,
    target_sha: String,
    candidate_tree: String,
    landed_sha: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct TargetAdvance {
    dispatch_id: String,
    verdict_id: String,
    reviewed_candidate_sha: String,
    rebuilt_candidate_sha: String,
}

mod peer;
mod carryover;
mod automatic;
pub(crate) use automatic::{direct_verdict, waiting_on_exhausted_accounts};
mod review_scope;
#[cfg(test)]
pub(crate) use automatic::{launch_with_preparation as launch_verifier_with, prompt as verifier_prompt};
#[cfg(unix)]
mod factory_launch;
#[cfg(unix)]
pub(crate) use factory_launch::launch as launch_factory_verifier;
#[cfg(test)]
pub(crate) use factory_launch::launch_with as launch_factory_verifier_with;
/// The requester's launch entrypoint, for a test that runs it in a child process.
#[cfg(test)]
pub(crate) use automatic::launch as launch_automatic_verifier;

pub(crate) const VERIFIER_FACTORY_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
pub(crate) const VERIFIER_FACTORY_STORE_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);
pub(crate) mod cycle;
pub(crate) use peer::legacy_peer_approval;
pub(crate) use carryover::merges_target_only;

pub(crate) const CANDIDATE_COMMIT_PREFIX: &str = "CAS_PREMERGE_CANDIDATE_V1 ";

fn proof_candidate_key(proof: &RepositoryProofBoundary) -> Result<Option<String>, String> {
    commit_candidate_key(Path::new(&proof.repository_root), &proof.head_commit)
}

/// The immutable candidate manifest whose synthetic commit is exactly `head`:
/// how a QA receipt's staging commit names the review that produced it.
pub(crate) fn candidate_at_head(root: &Path, repo: &Path, head: &str) -> Option<Candidate> {
    let key = commit_candidate_key(repo, head).ok()??;
    let bytes = std::fs::read(root.join("verification-candidates").join(&key).join("candidate.json")).ok()?;
    let candidate: Candidate = serde_json::from_slice(&bytes).ok()?;
    (candidate.cas_root == root
        && candidate.proof.head_commit == head
        && candidate_manifest_key(&candidate).ok()? == key)
        .then_some(candidate)
}

fn commit_candidate_key(repo: &Path, head: &str) -> Result<Option<String>, String> {
    let message = git(repo, &["show", "-s", "--format=%B", head])?;
    let Some(key) = message.strip_prefix(CANDIDATE_COMMIT_PREFIX) else {
        return Ok(None);
    };
    if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("candidate context identity is invalid".into());
    }
    Ok(Some(key.to_string()))
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&git_bytes(repo, args)?).trim().to_string())
}

fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    if args.first() == Some(&"merge-tree") {
        // Candidate preparation precedes the manager's merge preflight.
        crate::worktree::git::ensure_merge_drivers(repo, args.get(2..).unwrap_or_default());
    }
    let _phase = (args.first() == Some(&"merge-tree"))
        .then(|| crate::mcp::tools::service::mutation_receipt::phase("merge-tree"));
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|error| format!("PREMERGE_GIT_IO: git at {}: {error}", repo.display()))?;
    if !output.status.success() {
        // cas-c5db: `merge-base --is-ancestor` answers "no" with an empty
        // stderr; name the whole command and its exit so a refusal is actionable.
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exited with {} and no stderr", output.status)
        } else {
            stderr
        };
        return Err(format!("candidate `git {}`: {detail}", args.join(" ")));
    }
    Ok(output.stdout)
}

/// Build the tree the merge will ship, including repository-owned regeneration.
pub(crate) fn regenerated_merge_tree(repo: &Path, target: &str, source: &str) -> Result<String, String> {
    let merged = git(repo, &["merge-tree", "--write-tree", target, source])?;
    let tree = merged.lines().next().ok_or("merge candidate tree missing")?;
    if git(
        repo,
        &["ls-tree", "--name-only", tree, "--", crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT],
    )?.is_empty() {
        return Ok(tree.to_string());
    }
    let merged_head = git(
        repo,
        &["commit-tree", tree, "-p", target, "-p", source,
          "-m", "Prepare generated artifacts for merge candidate"],
    )?;
    crate::worktree::GitOperations::new(repo.to_path_buf())
        .regenerated_candidate_tree(&merged_head, target)
        .map_err(|error| error.to_string())
}

pub(crate) fn prepared_merge_tree(repo: &Path, target: &str, source: &str) -> Option<String> {
    let parents = format!("{target} {source} ");
    git(repo, &["for-each-ref", "--format=%(parent) %(tree)", "refs/cas/verification-candidates"]).ok()?
        .lines()
        .find_map(|line| line.strip_prefix(&parents).filter(|tree| !tree.contains(' ')).map(str::to_owned))
}

/// cas-d4b7: whitespace-exact, full-context (three-line) patch-id of the
/// change `tree` adds to `target`. Patch-ids ignore hunk headers, so a
/// zero-context id would hide a target edit beside a delivered hunk (`if ok`
/// to `if !ok` two lines away); only full-context identity may rebind. An
/// empty or unreadable patch is an error, never a match.
pub(crate) fn delivered_patch_id(repo: &Path, target: &str, tree: &str) -> Result<String, String> {
    delivered_patch_id_for_paths(repo, target, tree, &[])
}

fn delivered_patch_id_for_paths(repo: &Path, target: &str, tree: &str, paths: &[&str]) -> Result<String, String> {
    use std::io::Write;
    use std::process::Stdio;
    let patch_id = |context: &str| -> Result<String, String> {
        let isolated = |command: &mut Command| {
            command
                .arg("-C")
                .arg(repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_COMMON_DIR")
                .env_remove("GIT_INDEX_FILE");
        };
        let mut diff = Command::new("git");
        isolated(&mut diff);
        let diff = diff
            .args(["diff", "--binary", "--no-color", "--no-renames", "--no-ext-diff"])
            .args(["--no-textconv", context, target, tree])
            .arg("--")
            .args(paths)
            .output()
            .map_err(|error| error.to_string())?;
        if !diff.status.success() || diff.stdout.is_empty() {
            return Err(format!("delivered patch {target}..{tree} is empty or unreadable"));
        }
        let mut hash = Command::new("git");
        isolated(&mut hash);
        let mut child = hash
            .args(["patch-id", "--verbatim"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        child
            .stdin
            .take()
            .ok_or("patch-id stdin missing")?
            .write_all(&diff.stdout)
            .map_err(|error| error.to_string())?;
        let output = child.wait_with_output().map_err(|error| error.to_string())?;
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .filter(|_| output.status.success())
            .map(str::to_string)
            .ok_or_else(|| "git patch-id produced no id".to_string())
    };
    patch_id("-U3")
}

/// Review the fetched published target. An unpublished local merge can be
/// rolled back after a failed push; binding its SHA would invalidate an
/// approval when the published target later advances normally (cas-015e).
/// Local-only repositories retain their existing target fallback.
fn review_target(repo: &Path, target: &str) -> Result<String, String> {
    if let Ok(remote) = git(
        repo,
        &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{target}^{{commit}}")],
    ) {
        return Ok(remote);
    }
    git(repo, &["rev-parse", target])
}

/// Refresh origin's copy of the target and refuse a diverged target before
/// any candidate review is dispatched; the merge would refuse it afterwards.
fn refresh_review_target(repo: &Path, target: &str) -> Result<(), String> {
    let operations = crate::worktree::GitOperations::new(repo.to_path_buf());
    // Offline keeps the existing local authority; the merge reports it.
    let Ok(Some(remote)) = operations.fetch_merge_target(target) else {
        return Ok(());
    };
    // cas-bfa8: a train created on another machine has no local branch until
    // the merge creates it. Origin is then the only copy, so nothing diverges.
    let Ok(local) = git(
        repo,
        &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}^{{commit}}")],
    ) else {
        return Ok(());
    };
    let ordered = |older: &str, newer: &str| {
        git(repo, &["merge-base", "--is-ancestor", older, newer]).is_ok()
    };
    if local != remote && !ordered(&local, &remote) && !ordered(&remote, &local) {
        return Err(format!(
            "TARGET_DIVERGED_FROM_ORIGIN: local {target} at {} and origin/{target} at {} each hold commits the other lacks. No candidate review was dispatched. Reconcile {target} with origin/{target} (`git fetch origin {target}` then `git merge origin/{target}` on {target}), then retry worktree_merge",
            &local[..local.len().min(12)],
            &remote[..remote.len().min(12)],
        ));
    }
    Ok(())
}

// Keep the registered refusal producer unambiguous for authority-site audits.
use self::premerge_verification_refusal as fail;

fn premerge_verification_refusal(message: impl std::fmt::Display) -> McpError {
    CasCore::error(
        ErrorCode::INVALID_PARAMS,
        crate::gates::tag("G-104",
            format!("PRE-MERGE VERIFICATION: {message}. Publication or close is held."),
        ),
    )
}

pub(crate) fn queued_dispatch(error: &McpError) -> Option<&str> {
    let data = error.data.as_ref()?;
    matches!(
        data["reason"].as_str(),
        Some(
            "automatic_verifier_scheduled"
                | "verifier_replacement_scheduled"
                | "automatic_verifier_running"
                | "manual_verifier_pending"
        )
    )
    .then(|| data["dispatch_id"].as_str())?
}

fn queued_merge_marker(root: &Path, dispatch_id: &str) -> PathBuf {
    root.join("verification-queued-merges").join(dispatch_id)
}

pub(crate) fn record_queued_merge(root: &Path, dispatch_id: &str) -> bool {
    let marker = queued_merge_marker(root, dispatch_id);
    marker.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(marker, b"").is_ok()
}

fn held_allow_trunk_marker(root: &Path, task_id: &str) -> PathBuf {
    root.join("verification-held-allow-trunk").join(task_id)
}

// gate-audit[allow_trunk]: input Persisted for the approval's continuation merge, which passes it to the G-140 resolver; no refusal is decided here.
pub(crate) fn record_held_allow_trunk(root: &Path, task_id: &str, allow_trunk: bool) -> std::io::Result<()> {
    if !task_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "task id is not a file name"));
    }
    let marker = held_allow_trunk_marker(root, task_id);
    if allow_trunk {
        std::fs::create_dir_all(root.join("verification-held-allow-trunk"))?;
        return std::fs::write(marker, b"");
    }
    match std::fs::remove_file(marker) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn held_allows_trunk(root: &Path, task_id: &str) -> bool {
    held_allow_trunk_marker(root, task_id).exists()
}

pub(crate) fn approved_queued_dispatch(root: &Path, dispatch_id: &str) -> Option<VerificationDispatch> {
    let dispatch = cas_store::get_verification_dispatch(root, dispatch_id).ok()?;
    (dispatch.state == cas_types::VerificationDispatchState::Resolved
        && cas_store::get_verification_for_dispatch(root, dispatch_id).ok().flatten()
            .is_some_and(|verdict| verdict.status == VerificationStatus::Approved))
        .then_some(dispatch)
}

/// A queued merge has one outcome, decided by one compare-and-set: creating
/// its claim file. Exactly one caller wins, whether or not the merge's marker
/// exists yet, so an approval that begins before the marker is recorded still
/// excludes the continuation the marker later schedules. A published outcome
/// deletes both files (cas-0c94); an unpublished one puts the marker back so a
/// retried verdict still lands the merge.
struct QueuedMergeClaim {
    marker: PathBuf,
    claimed: PathBuf,
    /// The claim consumed the queued merge's marker.
    queued: bool,
    published: bool,
}

impl QueuedMergeClaim {
    fn settle(mut self, published: bool) {
        self.published = published;
    }
}

impl Drop for QueuedMergeClaim {
    fn drop(&mut self) {
        if self.published {
            let _ = std::fs::remove_file(&self.marker);
        } else if self.queued {
            let _ = std::fs::write(&self.marker, b"");
        }
        let _ = std::fs::remove_file(&self.claimed);
    }
}

enum MergeClaim {
    Won(QueuedMergeClaim),
    /// A rival holds the claim: this caller publishes nothing.
    Lost,
    /// No queued merge and no daemon-owned approval: nothing to decide.
    Idle,
}

fn claimed_queued_merge(root: &Path, dispatch_id: &str) -> PathBuf {
    root.join("verification-queued-merges").join(format!("{dispatch_id}.claimed"))
}

/// `approving` is a daemon-owned approval, which merges without any marker.
fn claim_queued_merge(root: &Path, dispatch_id: &str, approving: bool) -> MergeClaim {
    let (marker, claimed) = (queued_merge_marker(root, dispatch_id), claimed_queued_merge(root, dispatch_id));
    if !approving && !marker.exists() {
        return if claimed.exists() { MergeClaim::Lost } else { MergeClaim::Idle };
    }
    if let Some(dir) = claimed.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&claimed) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return MergeClaim::Lost,
        Err(_) => return MergeClaim::Idle,
    }
    let queued = std::fs::remove_file(&marker).is_ok();
    let claim = QueuedMergeClaim { marker, claimed, queued, published: false };
    if queued || approving { MergeClaim::Won(claim) } else { MergeClaim::Idle }
}

fn drop_queued_merge(core: &CasCore, dispatch: &VerificationDispatch) {
    if let MergeClaim::Won(claim) = claim_queued_merge(&core.cas_root, &dispatch.id, false) {
        automatic::notify_retired(core, dispatch);
        claim.settle(true);
    }
}

/// A review retired before its queue marker existed found no marker to tell
/// the owner; the merge that has just queued on it tells them now.
pub(crate) fn notify_if_retired(core: &CasCore, dispatch_id: &str) {
    if let Ok(dispatch) = cas_store::get_verification_dispatch(&core.cas_root, dispatch_id)
        && dispatch.state == cas_types::VerificationDispatchState::Invalidated
    {
        drop_queued_merge(core, &dispatch);
    }
}

struct RetiredQueuedMerge<'a> {
    core: &'a CasCore,
    replaced: Option<VerificationDispatch>,
}

impl Drop for RetiredQueuedMerge<'_> {
    fn drop(&mut self) {
        if let Some(old) = self.replaced.take() {
            drop_queued_merge(self.core, &old);
        }
    }
}

fn candidate_key(
    task: &str,
    repo: &Path,
    source: &str,
    source_sha: &str,
    target: &str,
    target_sha: &str,
    context: &str,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(
        "premerge-v1",
        task,
        repo,
        source,
        source_sha,
        target,
        target_sha,
        context,
    ))
    .map_err(|error| error.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn bound_candidate_key(
    task: &str,
    repo: &Path,
    source: &str,
    source_sha: &str,
    target: &str,
    target_sha: &str,
    context: &str,
    inherited: Option<&InheritedSupervisorCall>,
) -> Result<String, String> {
    let base = candidate_key(task, repo, source, source_sha, target, target_sha, context)?;
    let Some(inherited) = inherited else {
        return Ok(base);
    };
    let bytes = serde_json::to_vec(&("premerge-supervisor-call-v1", base, inherited))
        .map_err(|error| error.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn candidate_manifest_key(candidate: &Candidate) -> Result<String, String> {
    bound_candidate_key(
        &candidate.task_id,
        &candidate.repository,
        &candidate.source_branch,
        &candidate.source_sha,
        &candidate.target_branch,
        &candidate.target_sha,
        &candidate.context_digest,
        candidate.inherited_supervisor_call.as_ref(),
    )
}

fn write_once<T: Serialize + serde::de::DeserializeOwned + PartialEq>(
    path: &Path,
    value: &T,
) -> Result<(), String> {
    use std::io::Write;
    let directory = path.parent().ok_or("immutable record directory missing")?;
    let io_error = |error| format!("PREMERGE_CANDIDATE_RECORD_IO: {}: {error}", path.display());
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(io_error)?;
    file.write_all(&serde_json::to_vec(value).map_err(|error| error.to_string())?)
        .map_err(io_error)?;
    file.as_file()
        .sync_all()
        .map_err(io_error)?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let previous: T =
                serde_json::from_slice(&std::fs::read(path).map_err(io_error)?)
                    .map_err(|error| format!("PREMERGE_CANDIDATE_RECORD_PARSE: {}: {error}", path.display()))?;
            if &previous == value {
                Ok(())
            } else {
                Err("immutable candidate record changed".into())
            }
        }
        Err(error) => Err(io_error(error.error)),
    }
}

fn task_context(task: &Task) -> serde_json::Value {
    serde_json::json!({
        "id": task.id, "title": task.title, "description": task.description,
        "design": task.design, "acceptance_criteria": task.acceptance_criteria,
        "depth": task.depth, "labels": task.labels, "risk": task.risk,
        "proof_targets": task.proof_targets, "execution_note": task.execution_note,
        "work_target": task.deliverables.work_target,
        "proof": task.deliverables.parked_close_reason,
    })
}

/// A parent epic's text cites artifacts as context. Each cited ID resolves
/// against the task that owns it, and only within this project's task scope.
/// An unrelated mention that resolves nowhere is reported as missing context
/// (GH #2397). A local-only receipt still requires the publisher's own evidence.
enum ParentArtifact {
    Found { record: cas_store::PublishedArtifact, local_path: Option<PathBuf> },
    Missing { id: String, reason: String },
}

fn has_local_proof_receipt(task: &Task, id: &str) -> bool {
    let suffix = format!(" {id} (local-only)");
    task.notes.lines().any(|line| line.ends_with(&suffix))
}

fn verified_local_parent_path(
    root: &Path, owner: &Task, record: &cas_store::PublishedArtifact,
) -> anyhow::Result<PathBuf> {
    crate::artifacts::proof::validate_reference(record, &owner.id)?;
    let config = crate::config::Config::load(root)?;
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = crate::artifacts::paths::PublishRoots::new(root, &base, &owner.id);
    let dir = roots.scoped_task_artifacts_dir()
        .ok_or_else(|| anyhow::anyhow!("missing local proof directory {}", roots.task_artifacts_dir.display()))?;

    // Existing non-image publications retain the basename and digest, but
    // no source path. Look for those bytes only in the owner's namespace.
    for entry in walkdir::WalkDir::new(&dir).min_depth(1).sort_by_file_name() {
        let entry = entry?;
        if !entry.file_type().is_file() || entry.file_name() != record.name.as_str() {
            continue;
        }
        let path = entry.path().canonicalize()?;
        let metadata = path.metadata()?;
        if path.starts_with(&dir) && metadata.is_file() && metadata.len() == record.size_bytes {
            let (sha256, size) = crate::artifacts::digest_file(&path)?;
            if sha256 == record.sha256 && size == record.size_bytes {
                return Ok(path);
            }
        }
    }
    anyhow::bail!("no file matches the published name, size and SHA-256 in {}", dir.display());
}

fn referenced_parent_artifacts(root: &Path, task: &Task) -> Result<Vec<ParentArtifact>, String> {
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let Some(parent) = tasks.get_parent_epic(&task.id).map_err(|error| error.to_string())? else {
        return Ok(Vec::new());
    };
    let scope = crate::mcp::tools::core::task::ProjectScope::current(root);
    if !scope.shows(task) || !scope.shows(&parent) {
        return Err(format!("Parent plan {} is outside this project's task scope", parent.id));
    }
    let mut ids = std::collections::BTreeSet::new();
    for text in [&parent.description, &parent.design, &parent.acceptance_criteria, &parent.notes] {
        for line in text.lines().filter(|line| {
            !line.starts_with("ARTIFACT_PROOF:")
                && !line.split_once("] ").is_some_and(|(_, body)| body.starts_with("Published artifact "))
        }) {
            for id in line.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
                if id.starts_with("art-") && id.len() > 4 { ids.insert(id.to_string()); }
            }
        }
    }
    ids.into_iter().map(|id| {
        let unavailable = |error: anyhow::Error| format!("Parent plan {} artifact {id} unavailable: {error:#}", parent.id);
        // Which task owns the ID, if any in scope: an unresolvable mention is context, not a defect.
        let owned = crate::artifacts::proof::lookup_metadata(root, None, &id)
            .map_err(|error| format!("{error:#}"))
            .and_then(|artifact| match tasks.get(&artifact.task_id) {
                Ok(owner) if scope.shows(&owner) => Ok((artifact, owner)),
                Ok(_) => Err(format!("owner {} is outside this project's task scope", artifact.task_id)),
                Err(_) => Err(format!("owner {} is not a known task", artifact.task_id)),
            });
        match owned {
            // Only the local ledger can resolve a local-only publication. The
            // synced-note lookup accepts committed references exclusively.
            Ok((record, owner)) => {
                let local_path = if record.status == "local" && has_local_proof_receipt(&owner, &id) {
                    Some(verified_local_parent_path(root, &owner, &record).map_err(unavailable)?)
                } else {
                    crate::artifacts::proof::validate(&record, &owner.id).map_err(unavailable)?;
                    None
                };
                Ok(ParentArtifact::Found { record, local_path })
            }
            Err(reason) if has_local_proof_receipt(&parent, &id) => Err(unavailable(anyhow::anyhow!(
                "local-only proof requires its publishing machine's artifact record: {reason}"
            ))),
            Err(reason) => Ok(ParentArtifact::Missing { id, reason }),
        }
    }).collect()
}

fn materialize_parent_plan_artifacts(root: &Path, task: &Task) -> Result<Vec<serde_json::Value>, String> {
    referenced_parent_artifacts(root, task)?.into_iter().map(|artifact| match artifact {
        // A resolved artifact still proves its bytes before the verifier reads them.
        ParentArtifact::Found { record, local_path } => {
            let (record, path) = match local_path {
                Some(path) => (record, path),
                None => crate::artifacts::proof::fetch_task(root, &record.task_id, &record.id)
                    .map_err(|error| format!("Parent plan artifact {} ({}) unavailable: {error:#}", record.id, record.task_id))?,
            };
            Ok(serde_json::json!({
                "task_id":record.task_id, "artifact_id":record.id, "path":path, "sha256":record.sha256,
            }))
        }
        ParentArtifact::Missing { id, reason } => Ok(serde_json::json!({ "artifact_id": id, "missing_context": reason })),
    }).collect()
}

/// The digest covers what each parent mention resolved to, so new proof or a
/// newly resolvable mention invalidates the candidate.
fn parent_artifact_digest(root: &Path, task: &Task) -> Result<Vec<u8>, String> {
    let resolved: Vec<serde_json::Value> = referenced_parent_artifacts(root, task)?.into_iter().map(|artifact| match artifact {
        ParentArtifact::Found { record, .. } => serde_json::to_value(record).unwrap_or_default(),
        ParentArtifact::Missing { id, .. } => serde_json::json!({ "missing": id }),
    }).collect();
    serde_json::to_vec(&resolved).map_err(|error| error.to_string())
}

fn hash_plan_context(root: &Path, task: &Task, hash: &mut Sha256) -> Result<(), String> {
    hash.update(serde_json::to_vec(&task_context(task)).map_err(|error| error.to_string())?);
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let specs = crate::store::open_spec_store(root).map_err(|error| error.to_string())?;
    let mut plans = vec![task.clone()];
    let mut parent = tasks
        .get_parent_epic(&task.id)
        .map_err(|error| error.to_string())?;
    while let Some(epic) = parent {
        if plans.iter().any(|plan| plan.id == epic.id) {
            return Err("cyclic epic plan ancestry".into());
        }
        parent = tasks
            .get_parent_epic(&epic.id)
            .map_err(|error| error.to_string())?;
        plans.push(epic);
    }
    for plan in plans {
        hash.update(serde_json::to_vec(&task_context(&plan)).map_err(|error| error.to_string())?);
        let mut linked = specs
            .get_for_task(&plan.id)
            .map_err(|error| error.to_string())?;
        linked.sort_by(|a, b| a.id.cmp(&b.id));
        hash.update(serde_json::to_vec(&linked).map_err(|error| error.to_string())?);
    }
    Ok(())
}

fn context_digest(root: &Path, task: &Task) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(b"cas-premerge-candidate-v2-regenerated\0");
    hash_plan_context(root, task, &mut hash)?;
    hash.update(parent_artifact_digest(root, task)?);
    if let Some(train) = crate::cloud::peer_mailbox::train_parks::owner_train(root,task)? {
        hash.update(crate::factory_session_scope::train_owner_generation(&train)?.as_bytes());
    }
    crate::cloud::peer_mailbox::train_parks::require_admitted(root,task)?;
    let config = crate::config::Config::load(root).map_err(|error| error.to_string())?;
    hash.update(format!(
        "{}:{:?}",
        config.verification_enabled(),
        config.qa().mode
    ));
    let paths = crate::config::resolved_factory_artifact_paths(
        root,
        config.factory().artifacts_root.as_deref(),
    );
    for directory in crate::config::factory_task_artifact_dirs(root, &paths.base, &task.id) {
        let ledger = directory.join("LEDGER.md");
        match std::fs::read(&ledger) {
            Ok(bytes) => {
                hash.update(b"ledger\0");
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("PREMERGE_CONTEXT_LEDGER_READ: {}: {error}", ledger.display())),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn original_candidate_for_dispatch(
    root: &Path,
    dispatch: &VerificationDispatch,
) -> Result<Option<Candidate>, String> {
    let Some(proof) = dispatch.repository.as_ref() else {
        return Ok(None);
    };
    let Some(bound_key) = proof_candidate_key(proof)? else {
        return Ok(None);
    };
    let manifest = root
        .join("verification-candidates")
        .join(&bound_key)
        .join("candidate.json");
    let bytes = std::fs::read(&manifest).map_err(|error| format!(
        "VERIFIED_DELIVERY_CANDIDATE_READ: candidate manifest {} for dispatch {} (key {bound_key}): {error}",
        manifest.display(), dispatch.id,
    ))?;
    let candidate: Candidate = serde_json::from_slice(&bytes).map_err(|error| format!(
        "VERIFIED_DELIVERY_CANDIDATE_PARSE: candidate manifest {} for dispatch {} (key {bound_key}): {error}",
        manifest.display(), dispatch.id,
    ))?;
    const MISMATCH: &str = "candidate does not match its immutable dispatch proof";
    if bound_key != candidate_manifest_key(&candidate)? {
        return Err(MISMATCH.into());
    }
    if candidate.task_id != dispatch.task_id {
        let no_code_task = crate::store::open_task_store(root)
            .ok()
            .and_then(|tasks| tasks.get(&dispatch.task_id).ok())
            .is_some_and(|task| crate::qa_pass::is_no_code(&task));
        return if no_code_task { Ok(None) } else { Err(MISMATCH.into()) };
    }
    if candidate.proof != *proof
        || candidate.repository.to_string_lossy() != proof.repository_root
        || candidate.cas_root != root
        || git(
            &candidate.repository,
            &["rev-parse", &format!("{}^{{tree}}", proof.head_commit)],
        )? != candidate.tree
    {
        return Err(MISMATCH.into());
    }
    Ok(Some(candidate))
}

/// cas-7a05: one supervisor wake per approved candidate, whichever dispatch
/// approved it. A repeat approval of the same (task, tip, target) is not news;
/// a changed review context is a new candidate whose approval must wake.
fn approved_candidate_occurrence(candidate: &Candidate) -> String {
    format!("approved:{}:{}:{}:{}", candidate.task_id, candidate.source_sha,
        candidate.target_sha, candidate.context_digest)
}

pub(crate) fn candidate_for_dispatch(root: &Path, dispatch: &VerificationDispatch) -> Result<Option<Candidate>, String> {
    Ok(bound_candidate(root, dispatch)?.map(|(candidate, _)| candidate))
}

fn bound_candidate(root: &Path, dispatch: &VerificationDispatch) -> Result<Option<(Candidate, bool)>, String> {
    let Some(original) = original_candidate_for_dispatch(root, dispatch)? else { return Ok(None) };
    Ok(carryover::mapped(root, dispatch, &original)?.or(Some((original, false))))
}

impl Candidate {
    fn directory(&self) -> Result<PathBuf, String> {
        let key = candidate_manifest_key(self)?;
        Ok(self.cas_root.join("verification-candidates").join(key))
    }

    pub(crate) fn validate(&self, root: &Path, task: &Task) -> Result<(), String> {
        self.validate_on_target(root, task, TargetAdvancePolicy::ExistingProof).map(|_| ())
    }

    fn validate_on_target(&self, root: &Path, task: &Task, policy: TargetAdvancePolicy) -> Result<Option<(String, String)>, String> {
        if context_digest(root, task)? != self.context_digest
            || git(&self.repository, &["rev-parse", &self.source_branch])? != self.source_sha
        {
            return Err(
                "source, plan, policy or evidence changed; review the new candidate".into(),
            );
        }
        repository_proof::verify_repository_proof(&self.proof)
            .map_err(|error| error.to_string())?;
        let target = review_target(&self.repository, &self.target_branch)?;
        if git(
            &self.repository,
            &["merge-base", "--is-ancestor", &self.source_sha, &target],
        )
        .is_ok()
        {
            self.verify_landing(&target)?;
            Ok(None)
        } else {
            let tree = self.tree_on_with_policy(&target, policy)?;
            Ok((policy == TargetAdvancePolicy::RequireDisjoint && target != self.target_sha)
                .then_some((target, tree)))
        }
    }

    fn delivery_diff(&self, base: &str) -> Result<Vec<u8>, String> {
        git_bytes(&self.repository, &[
            "diff", "--raw", "--no-abbrev", "--no-renames", "--no-ext-diff", "--no-textconv",
            "-z", base, &self.source_sha, "--",
        ])
    }

    fn target_touched_delivery(
        &self, target: &str, base: &str, delivered: &[u8],
    ) -> Result<bool, String> {
        let delivered_paths: std::collections::HashSet<_> = delivered.split(|byte| *byte == 0)
            .skip(1).step_by(2).collect();
        let incoming = git_bytes(&self.repository, &[
            "log", "--format=", "--name-only", "-z", "--no-renames", "--no-notes", "--no-show-signature",
            "--diff-merges=first-parent",
            &format!("{}..{target}", self.target_sha), &format!("^{base}"), "--",
        ])?;
        Ok(incoming.split(|byte| *byte == 0).filter(|path| !path.is_empty())
            .any(|path| delivered_paths.contains(path)))
    }

    fn disjoint_target_advance(&self, target: &str) -> Result<bool, String> {
        let repo = &self.repository;
        if git(repo, &["merge-base", "--is-ancestor", &self.target_sha, target]).is_err() {
            return Ok(false);
        }
        let merge_base = |target| git(repo, &["merge-base", "--all", target, &self.source_sha]);
        let original_base = merge_base(&self.target_sha)?;
        let current_base = merge_base(target)?;
        if original_base.lines().count() != 1 || current_base.lines().count() != 1 {
            return Ok(false);
        }
        let reviewed = self.delivery_diff(&original_base)?;
        if current_base != original_base && self.delivery_diff(&current_base)? != reviewed {
            return Ok(false);
        }
        Ok(!self.target_touched_delivery(target, &original_base, &reviewed)?)
    }

    /// A late child may finish only the exact still-current reviewed candidate.
    pub(crate) fn validate_late_verdict(&self, root: &Path, task: &Task) -> Result<(), String> {
        self.validate(root, task)?;
        let target = review_target(&self.repository, &self.target_branch)?;
        if self.tree_on(&target)? != self.tree {
            return Err(
                "late verifier candidate tree changed; review the current candidate".into(),
            );
        }
        Ok(())
    }

    /// Independently reviewed siblings cannot widen this delivery's approval.
    fn tree_on(&self, target: &str) -> Result<String, String> {
        self.tree_on_with_policy(target, TargetAdvancePolicy::ExistingProof)
    }

    fn tree_on_with_policy(&self, target: &str, policy: TargetAdvancePolicy) -> Result<String, String> {
        // cas-4af9: the approval covers (source tip, candidate tree). A target
        // move that recomputes the exact reviewed tree, such as a ref fast-
        // forward or a queue merge of commits the source already carries,
        // changes no reviewed content, whatever the path overlap says.
        if target == self.target_sha {
            return Ok(self.tree.clone());
        }
        let tree = regenerated_merge_tree(&self.repository, target, &self.source_sha)?;
        if (tree == self.tree && policy == TargetAdvancePolicy::ExistingProof)
            || self.disjoint_target_advance(target)?
        {
            return Ok(tree);
        }
        git(
            &self.repository,
            &["merge-base", "--is-ancestor", &self.target_sha, target],
        )?;
        let base = git(
            &self.repository,
            &["merge-base", &self.target_sha, &self.source_sha],
        )?;
        // cas-c5db (cas-c9ec): commits the target gained that the source
        // already carries are target content, not delivered paths. Deliveries
        // are measured from the current merge base; target movement stays
        // measured from the reviewed target (cas-192b0).
        let delivered_base = git(&self.repository, &["merge-base", target, &self.source_sha])?;
        // cas-9888: the clean merge above is the mechanical re-check. A delivered
        // file the target also moved keeps its review when the delivered patch,
        // with its three lines of context, is identical on the reviewed and on
        // the current target: the moved hunks miss the delivery's own lines.
        // Only a hunk that reaches them (a conflict was refused above) needs a
        // new review. Shared docs and hot sources are compared hunk by hunk,
        // never waived by file.
        let moved = repository_proof::delivery_paths_changed(
            &self.repository, &delivered_base, &self.source_sha, &self.target_sha, target,
        )?;
        let overlapping = moved.iter().filter(|path| !delivered_patch_id_for_paths(
            &self.repository, &self.target_sha, &self.tree, &[path.as_str()],
        ).ok().zip(delivered_patch_id_for_paths(
            &self.repository, target, &tree, &[path.as_str()],
        ).ok()).is_some_and(|(reviewed, current)| reviewed == current)).cloned().collect::<Vec<_>>();
        if !overlapping.is_empty() {
            return Err(format!(
                "target changed reviewed delivery files: {}; review the new candidate",
                overlapping.join(", ")
            ));
        }
        let changed = repository_proof::delivery_paths_changed(
            &self.repository,
            &base,
            &self.source_sha,
            &self.tree,
            &tree,
        )?
        .into_iter().filter(|path| !moved.contains(path)).collect::<Vec<_>>();
        if !changed.is_empty() {
            return Err(format!(
                "recomputed merge changed reviewed delivery content: {}",
                changed.join(", ")
            ));
        }
        Ok(tree)
    }

    /// cas-7a8f: worktree_merge may add a regeneration commit
    /// (scripts/regenerate-generated-artifacts.sh) on top of the delivery
    /// merge. The landing is the first-parent commit below any such
    /// single-parent commits that touch only generated outputs.
    fn delivery_landing(&self, landed: &str) -> Result<String, String> {
        let mut landed = landed.to_string();
        while landed != self.source_sha {
            let parents = git(&self.repository, &["rev-list", "--parents", "-n", "1", &landed])?;
            let [_, parent] = parents.split_whitespace().collect::<Vec<_>>()[..] else {
                break;
            };
            let generated_only = git(
                &self.repository,
                &["diff", "--name-only", "--no-renames", parent, &landed],
            )?
            .lines()
            .all(crate::qa_pass::is_generated_artifact);
            if !generated_only
                || git(
                    &self.repository,
                    &["merge-base", "--is-ancestor", &self.source_sha, parent],
                )
                .is_err()
            {
                break;
            }
            landed = parent.to_string();
        }
        Ok(landed)
    }

    fn landing_base(&self, landed: &str) -> Result<String, String> {
        let landed = self.delivery_landing(landed)?;
        let landed = landed.as_str();
        git(
            &self.repository,
            &["merge-base", "--is-ancestor", &self.source_sha, landed],
        )?;
        if landed == self.source_sha {
            return Ok(self.target_sha.clone());
        }
        let parent = git(&self.repository, &["rev-parse", &format!("{landed}^1")])?;
        if git(
            &self.repository,
            &["merge-base", "--is-ancestor", &self.source_sha, &parent],
        )
        .is_ok()
        {
            return Err("this is subsequent target progress, not the delivery landing".into());
        }
        Ok(parent)
    }

    pub(crate) fn verify_landing(&self, landed: &str) -> Result<(), String> {
        let expected = self.tree_on(&self.landing_base(landed)?)?;
        self.verify_landed_tree(landed, &expected)
    }

    fn verify_landed_tree(&self, landed: &str, expected: &str) -> Result<(), String> {
        // Check the final bundle after regeneration, not the stale dist in
        // the merge commit below it. History/projection outputs retain their
        // existing regeneration exemption.
        let changed = git(
            &self.repository,
            &["diff", "--name-only", "--no-renames", expected, landed],
        )?;
        if changed.lines().any(|path| {
            !crate::qa_pass::is_generated_artifact(path) || path.starts_with("hub-web/dist/")
        }) {
            return Err(
                "landed tree differs from the recomputed approved delivery; publication refused"
                    .into(),
            );
        }
        Ok(())
    }
}

impl Approval {
    fn promotion(&self) -> Result<Option<Promotion>, String> {
        let path = self.candidate.directory()?.join("promotion.json");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("PREMERGE_PROMOTION_READ: {} for dispatch {}: {error}", path.display(), self.dispatch_id)),
        };
        let record: Promotion = serde_json::from_slice(&bytes).map_err(|error| format!(
            "PREMERGE_PROMOTION_PARSE: {} for dispatch {}: {error}", path.display(), self.dispatch_id,
        ))?;
        let candidate = &self.candidate;
        if record.dispatch_id != self.dispatch_id
            || record.verdict_id != self.verdict_id
            || record.source_sha != candidate.source_sha
            || record.target_sha != candidate.target_sha
            || record.candidate_tree != candidate.tree
        {
            return Err("candidate promotion does not match the approved proof".into());
        }
        candidate.verify_landing(&record.landed_sha)?;
        // The immutable landing was just checked against the approved tree.
        // Later edits on the same target do not undo that published review.
        let reachable = [
            &candidate.target_branch,
            &format!("origin/{}", candidate.target_branch),
        ]
        .iter()
        .any(|target| {
            git(
                &candidate.repository,
                &["merge-base", "--is-ancestor", &record.landed_sha, target],
            )
            .is_ok()
        });
        if !reachable {
            return Err("published candidate is absent from its target history".into());
        }
        Ok(Some(record))
    }

    fn reconcile_promotion(&self) -> Result<bool, String> {
        if self.promotion()?.is_some() {
            return Ok(true);
        }
        let candidate = &self.candidate;
        // A local merge whose push failed is not a landed mapping. With an
        // origin, only its tracking ref (refreshed by push and merge) can repair.
        let operations = crate::worktree::GitOperations::new(candidate.repository.clone());
        let tracked = format!("refs/remotes/origin/{}", candidate.target_branch);
        let target = if operations.resolve_commit(&tracked).is_some() { tracked } else { operations
            .fetch_merge_target(&candidate.target_branch)
            .map_err(|error| format!("publication could not be confirmed: {error}"))?
            .unwrap_or_else(|| candidate.target_branch.clone()) };
        let commits = git(
            &candidate.repository,
            &[
                "rev-list",
                "--first-parent",
                "--max-count=256",
                &format!("{}..{}", candidate.target_sha, target),
            ],
        )?;
        for landed in commits.lines() {
            if self.candidate.verify_landing(landed).is_ok() {
                self.promote(landed)?;
                return Ok(true);
            }
        }
        Ok(git(&candidate.repository, &["merge-base", "--is-ancestor", &candidate.source_sha, &target]).is_ok())
    }

    pub(crate) fn validate_for_merge(&self, root: &Path, task: &Task) -> Result<(), String> {
        let dispatch = cas_store::get_verification_dispatch(root, &self.dispatch_id)
            .map_err(|error| error.to_string())?;
        let verdict = cas_store::get_verification_for_dispatch(root, &self.dispatch_id)
            .map_err(|error| error.to_string())?;
        if dispatch.state != cas_types::VerificationDispatchState::Resolved
            || !verdict.is_some_and(|verdict| {
                verdict.id == self.verdict_id && verdict.status == VerificationStatus::Approved
            })
        {
            return Err(crate::gates::tag("G-104", "the exact candidate approval is no longer current"));
        }
        let report = crate::mcp::tools::core::task::lifecycle::report_proof::require_report_verdict(root, true, task, task);
        let Ok(report) = report else {
            return Err(crate::gates::tag("G-104", "the approved report proof is no longer current"));
        };
        if report.covered() && !report.approves(&self.dispatch_id, &self.verdict_id) {
            return Err(crate::gates::tag("G-104", "the approved report proof is no longer current"));
        }
        if let Some((target, tree)) = self.candidate.validate_on_target(root, task, self.target_advance)
            .map_err(|error| crate::gates::tag("G-104", error))?
        {
            self.record_target_advance(&target, &tree)?;
        }
        Ok(())
    }

    fn record_target_advance(&self, target: &str, tree: &str) -> Result<(), String> {
        let candidate = &self.candidate;
        let key = candidate_manifest_key(candidate)?;
        let repo = &candidate.repository;
        let reference = format!("refs/cas/verification-candidates/advance/{key}/{target}");
        let _lock = crate::worktree::target_lock::lock_delivery_target(&candidate.cas_root, repo, &reference)
            .map_err(|error| error.to_string())?;
        let rebuilt = match git(repo, &["rev-parse", "--verify", "--quiet", &reference]) {
            Ok(rebuilt) => rebuilt,
            Err(_) => {
                let rebuilt = git(repo, &["commit-tree", tree, "-p", target, "-p", &candidate.source_sha,
                    "-m", "Rebuild approved premerge candidate"])?;
                git(repo, &["update-ref", &reference, &rebuilt])?;
                rebuilt
            }
        };
        if git(repo, &["show", "-s", "--format=%T %P", &rebuilt])?
            != format!("{tree} {target} {}", candidate.source_sha)
        {
            return Err("rebuilt candidate does not match the clean merge".into());
        }
        let receipt = TargetAdvance {
            dispatch_id: self.dispatch_id.clone(),
            verdict_id: self.verdict_id.clone(),
            reviewed_candidate_sha: candidate.proof.head_commit.clone(),
            rebuilt_candidate_sha: rebuilt,
        };
        write_once(&candidate.directory()?.join(format!("advance-{target}.json")), &receipt)?;
        let note = format!(
            "Approval carried: dispatch={} verdict={} candidate={} -> {} (target {} -> {}).",
            receipt.dispatch_id, receipt.verdict_id, receipt.reviewed_candidate_sha,
            receipt.rebuilt_candidate_sha, candidate.target_sha, target,
        );
        let store = crate::store::open_task_store(&candidate.cas_root).map_err(|error| error.to_string())?;
        if !store.get(&candidate.task_id).map_err(|error| error.to_string())?.notes.lines().any(|line| line == note) {
            store.append_note(&candidate.task_id, &note).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    pub(crate) fn verify_landing(&self, landed: &str) -> Result<(), String> {
        let candidate = &self.candidate;
        if self.target_advance == TargetAdvancePolicy::RequireDisjoint {
            let target = candidate.landing_base(landed)?;
            if target != candidate.target_sha {
                let tree = candidate.tree_on_with_policy(&target, self.target_advance)
                    .map_err(|error| crate::gates::tag("G-104", error))?;
                candidate.verify_landed_tree(landed, &tree)?;
                return self.record_target_advance(&target, &tree);
            }
        }
        candidate.verify_landing(landed)
    }

    pub(crate) fn promote(&self, landed: &str) -> Result<(), String> {
        self.candidate.verify_landing(landed)?;
        let candidate = &self.candidate;
        let record = Promotion {
            dispatch_id: self.dispatch_id.clone(),
            verdict_id: self.verdict_id.clone(),
            source_sha: candidate.source_sha.clone(),
            target_sha: candidate.target_sha.clone(),
            candidate_tree: candidate.tree.clone(),
            landed_sha: landed.into(),
        };
        write_once(&candidate.directory()?.join("promotion.json"), &record)?;
        if self.target_catch_up {
            crate::quality_ledger::inherited_verdict_landed(
                &candidate.cas_root, &candidate.task_id, &self.verdict_id, landed,
            );
        }
        Ok(())
    }
    /// Persist only a confirmed landing. An unconfirmed first publication
    /// restores our own target ref, so another lane cannot ship a held source.
    pub(crate) fn finish_publication(
        &self,
        operations: &crate::worktree::GitOperations,
        outcome: &crate::worktree::git::TargetPushOutcome,
        attempted: &str,
    ) -> Result<Option<String>, String> {
        use crate::worktree::git::TargetPushOutcome;
        if outcome.is_published() {
            let landed = match outcome {
                TargetPushOutcome::Pushed { sha } | TargetPushOutcome::AlreadyCurrent { sha } => {
                    sha.as_str()
                }
                _ => attempted,
            };
            if let Some(record) = self.promotion()? {
                git(
                    &self.candidate.repository,
                    &["merge-base", "--is-ancestor", &record.landed_sha, landed],
                )?;
            } else {
                self.promote(landed)?;
            }
            return Ok(None);
        }
        if self.promotion()?.is_some() {
            return Ok(Some(
                "Previously published mapping retained; no local history was rewound.".into(),
            ));
        }
        self.verify_landing(attempted)?;
        let attempted_base = self.candidate.landing_base(attempted)?;
        let restored = restore_unpublished_merge(
            operations, &self.candidate.target_branch, &attempted_base, attempted,
        );
        Ok(Some(match restored {
            Ok(()) => format!(
                "Unconfirmed reviewed merge restored locally to {}. Candidate, source and approval retained; fix the push cause and retry.",
                attempted_base
            ),
            Err(error) => format!(
                "Local rollback declined: {error}. Inspect the target before retrying; concurrent history was preserved."
            ),
        }))
    }
}

/// Restore only the merge this publication attempted, retaining unrelated
/// working edits and any concurrent writer. Reviewed and no-dispatch merges
/// use the same compare-and-swap plus merge-path checkout repair.
pub(crate) fn restore_unpublished_merge(
    operations: &crate::worktree::GitOperations,
    target: &str,
    base: &str,
    attempted: &str,
) -> Result<(), String> {
    operations.compare_and_swap_ref(target, base, attempted)
        .map_err(|error| error.to_string())?;
    let checkouts = operations.list_worktrees().map_err(|error| error.to_string())?;
    for checkout in checkouts.iter().filter(|checkout| checkout.branch.as_deref() == Some(target)) {
        git(&checkout.path, &["read-tree", "-u", "-m", attempted, base])?;
    }
    Ok(())
}

impl CasCore {
    /// Close consumes the original approval through its immutable landed mapping.
    pub(crate) fn verify_premerge_promotion(
        &self,
        task: &Task,
        dispatch: &VerificationDispatch,
        verdict_id: &str,
        repo: &Path,
        target: &str,
    ) -> Result<(), McpError> {
        if dispatch.repository.as_ref().is_some_and(|proof| proof.peer_premerge.is_some()) {
            return Err(fail("Legacy peer approval cannot close this delivery; the train owner must issue its own verification cycle."));
        }
        let Some((candidate, target_catch_up)) = bound_candidate(&self.cas_root, dispatch).map_err(fail)?
        else {
            return Ok(());
        };
        // cas-b811: a parked anchor inside the reviewed source (a correction
        // pushed after park) is this delivery, as is a landed batch member's
        // tip that a batch receipt names; any other anchor is not.
        if !task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
            git(&candidate.repository, &["merge-base", "--is-ancestor", anchor, &candidate.source_sha]).is_ok()
        }) && !crate::mcp::tools::core::task::lifecycle::close_ops::verified_delivery::batch_landed_anchor_carries_review(
            &self.cas_root, repo, task, &candidate, target,
        ) {
            return Err(fail("landed candidate does not match this task delivery"));
        }
        let approval = Approval {
            candidate,
            dispatch_id: dispatch.id.clone(),
            verdict_id: verdict_id.into(),
            target_catch_up,
            target_advance: TargetAdvancePolicy::ExistingProof,
        };
        if !approval.reconcile_promotion().map_err(fail)? {
            return Err(fail(
                "candidate has no matching landed mapping; close cannot dispatch another verifier",
            ));
        }
        Ok(())
    }

    // gate[N-15 notice]: Candidate verification handoff or automatic verifier launch
    pub(crate) fn emit_premerge_review_handoff(
        &self,
        task: &Task,
        dispatch: &VerificationDispatch,
    ) -> Result<Option<std::thread::JoinHandle<()>>, McpError> {
        let _phase = crate::mcp::tools::service::mutation_receipt::phase("dispatch");
        if self.daemon.is_some() {
            return match automatic::launch(self, task, dispatch) {
                Ok(handle) => Ok(handle),
                Err(error) => {
                    automatic::attention(self, dispatch, &format!("Automatic verifier could not start: {error}. {}", automatic::recovery(&self.cas_root, dispatch)))
                        .map_err(fail)?;
                    Ok(None)
                }
            };
        }
        let queue = crate::store::open_prompt_queue_store(&self.cas_root).map_err(fail)?;
        let location = dispatch.repository.as_ref().map(|proof| format!(
            "Review the disposable candidate at {} (head {}). PASS continues this merge; no worker close retry or second verifier is needed.",
            proof.worktree_root, proof.head_commit,
        ));
        crate::mcp::tools::core::task::lifecycle::supervisor_push::emit_candidate_verification_handoff(
            &self.cas_root, queue.as_ref(), dispatch, task.assignee.as_deref().unwrap_or("worker"),
            location.as_deref().unwrap_or("Review the exact candidate bound to this dispatch."),
            &automatic::retry_call(&self.cas_root, dispatch),
        ).map_err(fail)?;
        Ok(None)
    }

    pub(crate) async fn continue_premerge_after_verdict(
        &self,
        dispatch: &VerificationDispatch,
        status: VerificationStatus,
    ) -> Result<String, McpError> {
        let approving = status == VerificationStatus::Approved && automatic::owns(&self.cas_root, dispatch);
        let claim = match claim_queued_merge(&self.cas_root, &dispatch.id, approving) {
            MergeClaim::Lost => return Ok("\nThis verdict's queued merge is already being continued.".into()),
            MergeClaim::Won(claim) => Some(claim),
            MergeClaim::Idle => None,
        };
        let queued = claim.as_ref().is_some_and(|claim| claim.queued);
        let result = self.continue_premerge_verdict(dispatch, status, queued).await;
        if let Some(claim) = claim {
            claim.settle(result.is_ok());
        }
        result
    }

    // gate-audit[queued]: selector Records that this call's claim consumed the queued-merge marker; it picks the continuation path and never waives a refusal.
    async fn continue_premerge_verdict(
        &self,
        dispatch: &VerificationDispatch,
        status: VerificationStatus,
        queued: bool,
    ) -> Result<String, McpError> {
        let task = self.open_task_store()?.get(&dispatch.task_id).map_err(fail)?;
        if task.is_terminal() {
            return Ok("\nThe delivery is already complete; its original approval is retained.".into());
        }
        if status == VerificationStatus::Approved && (queued || automatic::owns(&self.cas_root, dispatch)) {
            return automatic::approved(self, dispatch).await;
        }
        let agents = self.open_agent_store()?;
        let rows = agents.list(None).map_err(fail)?;
        let recipient =
            crate::supervisor_notices::resolve(&rows, Some(&dispatch.owner_agent_id), None);
        let verdict = cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?;
        let findings = verdict.as_ref().map(|verdict| format!("\n{}\nFindings: {}", verdict.summary,
            serde_json::to_string(&verdict.issues).unwrap_or_default())).unwrap_or_default();
        let rejection = if status == VerificationStatus::Rejected {
            // Old verdict callbacks cannot reopen a newer review or manual cycle.
            if cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)?
                .is_none_or(|latest| latest.id != dispatch.id)
            {
                return Ok("\nThis verdict was superseded; the current delivery is retained.".into());
            }
            if let Some(note) = self.redispatch_superseded(&task, dispatch)? {
                return Ok(note);
            }
            if let Some(note) = self.auto_return_premerge_repair(&task, dispatch, verdict.as_ref(), &findings)? {
                return Ok(note);
            }
            Some("hold_escalate")
        } else { None };
        let class_gap = rejection.and_then(|_|
            crate::mcp::tools::core::task::repair_class::class_audit_gap(&self.cas_root, &task.id));
        let action = match (rejection, class_gap) {
            (Some(_), Some(gap)) => format!("Queued merge dropped, not landed. Hold this unpublished delivery for the supervisor. Automatic repair is unavailable: {gap} Unrelated deliveries may continue."),
            (Some(_), None) => "Queued merge dropped, not landed. Hold this unpublished delivery for the supervisor. Automatic repair is unavailable: the rejection has no blocking finding, the worker cannot be reached, or the repair round is exhausted. Unrelated deliveries may continue.".into(),
            (None, _) if status == VerificationStatus::Approved => "The existing task verifier approved the candidate. Retry this delivery's worktree_merge; an unchanged candidate reuses this verdict. Changed delivery code or review context requires a new review. No worker close retry is needed.".into(),
            _ => "This delivery remains unpublished. Resolve this verdict or return only this delivery for repair; unrelated deliveries may continue.".into(),
        };
        crate::supervisor_notices::enqueue_once(
            &self.cas_root,
            &recipient,
            "premerge_verification",
            &format!(
                "Task {} dispatch {}: {status}. {action}{findings}",
                dispatch.task_id, dispatch.id
            ),
            &(status == VerificationStatus::Approved)
                .then(|| candidate_for_dispatch(&self.cas_root, dispatch).ok().flatten())
                .flatten()
                .map(|candidate| approved_candidate_occurrence(&candidate))
                .unwrap_or_else(|| format!("{}:{status}", dispatch.id)),
            Some(serde_json::json!({
                "task_id": dispatch.task_id, "dispatch_id": dispatch.id,
                "branch_tip": task.deliverables.factory_branch_anchor,
                "delivery_status": if status == VerificationStatus::Approved { "decision".into() } else { status.to_string() }, "rejection_action": rejection,
            })),
        )
        .map_err(fail)?;
        Ok(format!("\n{action}"))
    }

    /// A rejection of a candidate whose parked tip has since moved to a different effect judged
    /// a superseded delivery: review the current tip instead. `None` when the tip is the one
    /// judged or carries the same effect.
    fn redispatch_superseded(&self, task: &Task, dispatch: &VerificationDispatch) -> Result<Option<String>, McpError> {
        use crate::delivery_identity::DeliveryIdentity;
        let Some(candidate) = candidate_for_dispatch(&self.cas_root, dispatch).map_err(fail)? else { return Ok(None) };
        let Some(parked) = task.deliverables.factory_branch_anchor.as_deref().filter(|tip| *tip != candidate.source_sha) else { return Ok(None) };
        let effect = |tip: &str| DeliveryIdentity::measure(&candidate.repository, tip, &candidate.target_branch, None)?.effect();
        let (Some(parked_effect), Some(judged_effect)) = (effect(parked), effect(&candidate.source_sha)) else { return Ok(None) };
        if parked_effect == judged_effect { return Ok(None); }
        let held = self.prepare_premerge_verification(task, &candidate.repository, &candidate.source_branch, &candidate.target_branch);
        if cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)?
            .is_some_and(|latest| latest.id != dispatch.id)
        {
            return Ok(Some("\nThis verdict reviewed a superseded delivery and was discarded; the current tip was re-dispatched.".into()));
        }
        held.map(|_| None)
    }

    fn auto_return_premerge_repair(
        &self, task: &Task, dispatch: &VerificationDispatch,
        verdict: Option<&Verification>, findings: &str,
    ) -> Result<Option<String>, McpError> {
        use crate::mcp::tools::core::task::lifecycle::supervisor_push;
        use cas_types::{IssueSeverity, TaskStatus};
        if let Some(receipt) = &task.deliverables.premerge_repair {
            if receipt.dispatch_id == dispatch.id {
                // A lost response/wake retries the same queue key, not the decline.
                if task.status == TaskStatus::Open && task.deliverables.delivery_cycle == receipt.repair_cycle {
                    crate::store::publish_direct_task_write(&self.cas_root, &task.id).map_err(fail)?;
                    if supervisor_push::queue_premerge_repair_notice(&self.cas_root, task, &dispatch.id, findings)
                        .map_err(fail)?.is_none()
                    { return Ok(None); }
                }
                return Ok(Some("\nThe automatic repair was already returned to the assigned worker.".into()));
            }
            if receipt.repair_cycle == task.deliverables.delivery_cycle { return Ok(None); }
        }
        // cas-fd7b: recorded failing tests need a class audit, which only the
        // supervisor's request_changes can name; the hold notice says so.
        if crate::mcp::tools::core::task::repair_class::class_audit_gap(&self.cas_root, &task.id).is_some() {
            return Ok(None);
        }
        // cas-1909: every blocking rejection restarts its owner on the finding;
        // a dead owner is relaunched. A second rejection still holds.
        let blocking = verdict.is_some_and(|row| row.status == VerificationStatus::Rejected
            && row.issues.iter().any(|issue| issue.severity == IssueSeverity::Blocking));
        if !blocking || !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::Blocked)
            || !supervisor_push::returned_task_owner_reachable(&self.cas_root, task).map_err(fail)?
        { return Ok(None); }
        let Some(candidate) = candidate_for_dispatch(&self.cas_root, dispatch).map_err(fail)? else { return Ok(None); };
        let reason = format!("Automatic repair for dispatch {}.\n{findings}", dispatch.id);
        let outcome = cas_store::auto_return_premerge_rejection(&self.cas_root, &task.id,
            &dispatch.owner_agent_id, &reason, &dispatch.id, &candidate.source_sha)
            .map_err(|error| crate::mcp::tools::core::task::repeat_review::transition_error(&self.cas_root, &task.id, error))?;
        if outcome.is_none() {
            let current = self.open_task_store()?.get(&task.id).map_err(fail)?;
            if current.deliverables.premerge_repair.as_ref().is_some_and(|receipt| receipt.dispatch_id == dispatch.id) {
                return self.auto_return_premerge_repair(&current, dispatch, verdict, findings);
            }
            return Ok(None);
        }
        crate::store::publish_direct_task_write(&self.cas_root, &task.id).map_err(fail)?;
        let returned = self.open_task_store()?.get(&task.id).map_err(fail)?;
        if supervisor_push::queue_premerge_repair_notice(&self.cas_root, &returned, &dispatch.id, &reason)
            .map_err(fail)?.is_none()
        { return Ok(None); }
        Ok(Some("\nCassy returned the delivery to its assigned worker with the findings for one automatic repair. A new source commit and independent approval are required; another rejection holds for the supervisor.".into()))
    }

    fn inherited_supervisor_call_for_target(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
        digest: &str,
        prior_dispatch: &VerificationDispatch,
        prior_candidate: &Candidate,
    ) -> Result<Option<InheritedSupervisorCall>, McpError> {
        let repository = repo.canonicalize().map_err(fail)?;
        let preview = Candidate {
            cas_root: self.cas_root.clone(),
            task_id: task.id.clone(),
            repository,
            source_branch: source.into(),
            source_sha: git(repo, &["rev-parse", source]).map_err(fail)?,
            target_branch: target.into(),
            target_sha: review_target(repo, target).map_err(fail)?,
            tree: String::new(),
            context_digest: digest.into(),
            proof: prior_candidate.proof.clone(),
            preparation_ms: 0,
            inherited_supervisor_call: None,
        };
        let verifications = self
            .open_verification_store()?
            .get_for_task(&task.id)
            .map_err(fail)?;
        Ok(inherited_supervisor_call_for_candidate(
            task,
            prior_dispatch,
            prior_candidate,
            &preview,
            &verifications,
        ))
    }

    /// Return a reusable approval, or dispatch this delivery's existing task
    /// verifier and return a hold. This runs before acquiring the target lock.
    // gate[G-104 merge-admission as-of]: Pre-merge verification hold on the candidate
    pub(crate) fn prepare_premerge_verification(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
    ) -> Result<Option<Approval>, McpError> {
        use crate::harness_policy::{
            supervisor_harness_from_env, verification_policy, worker_harness_from_env,
        };
        // A target/context change must not buy another review of an unchanged
        // rejected delivery. The replicated receipt survives dispatch invalidation.
        let current = self.open_task_store()?.get(&task.id).map_err(fail)?;
        if crate::cloud::peer_mailbox::train_parks::owner_train(&self.cas_root,&current).map_err(fail)?.is_some() {
            let actor = self.open_agent_store()?.get(&self.get_agent_id()?).map_err(fail)?;
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&current,&actor).map_err(fail)?;
        }
        crate::cloud::peer_mailbox::train_parks::require_admitted(&self.cas_root,&current).map_err(fail)?;
        if let Some(receipt) = &current.deliverables.premerge_repair
            && receipt.repair_cycle == current.deliverables.delivery_cycle
            && git(repo, &["rev-parse", source]).map_err(fail)? == receipt.rejected_anchor
            && !cas_store::premerge_repair_amended(&self.cas_root, &task.id, receipt).map_err(fail)?
        {
            let mut error = fail("the automatic repair needs a new source commit, or amended acceptance criteria followed by a supervisor decision note, before another review");
            error.data = Some(serde_json::json!({"reason": "premerge_repair_requires_new_commit", "dispatch_id": receipt.dispatch_id}));
            return Err(error);
        }
        let config = self.load_config();
        let fast_lane =
            crate::fast_lane::owns_review(&self.cas_root, task, repo, Some((source, target)));
        use crate::mcp::tools::core::task::lifecycle::report_proof::require_report_verdict;
        let report = require_report_verdict(&self.cas_root, config.verification_enabled(), &current, task)
            .and_then(|gate| gate.retire_stale(&self.cas_root))
            .map_err(|message| fail(crate::gates::tag("G-68", message)))?;
        if (task.task_type == cas_types::TaskType::Epic && !report.covered())
            || (task.depth == cas_types::TaskDepth::Light && !fast_lane && !report.covered())
            || !config.verification_enabled()
            || (!report.covered()
                && !verification_policy(supervisor_harness_from_env(), worker_harness_from_env())
                    .task_required())
        {
            return Ok(None);
        }
        let latest =
            cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)?;
        let recorded = latest.is_some()
            || self
                .open_verification_store()?
                .get_latest_for_task(&task.id)
                .map_err(fail)?
                .is_some();
        if !recorded
            && !fast_lane
            && !report.covered()
            && review_tier::tier_for_delivery(task, repo)
                .is_some_and(|tier| tier.tier == review_tier::VerificationTier::Mechanical)
        {
            return Ok(None);
        }
        if !recorded
            && !fast_lane
            && !report.covered()
            && !crate::rapid_response::verification_sampled(&task.id)
            && crate::rapid_response::active_for_task_at(&self.cas_root, task, None).is_some_and(
                |window| {
                    crate::rapid_response::record_skip(
                        &self.cas_root,
                        &window,
                        &task.id,
                        "verification",
                        "pre-merge verification not sampled (one task in four runs it)",
                    )
                },
            )
        {
            return Ok(None);
        }
        // A peer machine's committed evidence lands where the verifier reads,
        // before the digest so a restored LEDGER.md is part of this candidate.
        crate::artifacts::proof::materialize_peer_evidence(&self.cas_root, task).map_err(fail)?;
        materialize_parent_plan_artifacts(&self.cas_root, task).map_err(fail)?;
        let digest = context_digest(&self.cas_root, task).map_err(fail)?;
        let repository = repo.canonicalize().map_err(|error| {
            fail(format!("could not resolve candidate repository {}: {error}", repo.display()))
        })?;
        if !report.covered()
            && let Some(approval) = carryover::reuse(self, task, repo, source, target, &digest, latest.as_ref())?
        {
            return Ok(Some(approval));
        }
        let mut inherited_supervisor_call = None;
        let mut drifted_dispatch = None;
        let mut refreshed_target = false;
        if let Some(dispatch) = latest.as_ref()
            && let Some((candidate, target_catch_up)) =
                bound_candidate(&self.cas_root, dispatch).map_err(fail)?
        {
            let receipt = dispatch.receipt().map_err(fail)?;
            let verdict = cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id)
                .map_err(fail)?;
            let unbound_report_approval = report.covered()
                && verdict.as_ref().is_some_and(|verdict| {
                    verdict.status == VerificationStatus::Approved && !report.approves(&dispatch.id, &verdict.id)
                });
            let approved = dispatch.state == cas_types::VerificationDispatchState::Resolved
                && verdict.as_ref().is_some_and(|verdict| verdict.status == VerificationStatus::Approved);
            let target_advance = if approved && !report.covered() && receipt.transaction().is_none() {
                TargetAdvancePolicy::RequireDisjoint
            } else {
                TargetAdvancePolicy::ExistingProof
            };
            if dispatch.state == cas_types::VerificationDispatchState::Resolved
                && !unbound_report_approval
                && candidate.repository == repository
                && candidate.source_branch == source
                && candidate.target_branch == target
                && task.deliverables.factory_branch_anchor.as_deref()
                    == Some(candidate.source_sha.as_str())
                && let Some(verdict) = verdict
                    .as_ref()
                    .filter(|verdict| verdict.status == VerificationStatus::Approved)
            {
                let approval = Approval {
                    candidate: candidate.clone(),
                    dispatch_id: dispatch.id.clone(),
                    verdict_id: verdict.id.clone(),
                    target_catch_up,
                    target_advance,
                };
                if approval.reconcile_promotion().map_err(fail)? {
                    return Ok(Some(approval));
                }
            }
            let same_boundary = candidate.context_digest == digest
                && candidate.repository == repository
                && candidate.source_branch == source
                && candidate.target_branch == target;
            if same_boundary && target_advance == TargetAdvancePolicy::RequireDisjoint
                && task.delivery_mode != cas_types::DeliveryMode::LocalMerge
            {
                refresh_review_target(repo, target).map_err(fail)?;
                refreshed_target = true;
            }
            if same_boundary
                && !unbound_report_approval
                && dispatch.state != cas_types::VerificationDispatchState::Invalidated
                && (candidate.validate_on_target(&self.cas_root, task, target_advance).is_ok()
                    || (receipt.transaction().is_some()
                        && repository_proof::verify_repository_proof(&candidate.proof).is_ok()))
            {
                if dispatch.state == cas_types::VerificationDispatchState::Resolved
                    && let Some(verdict) =
                        verdict.filter(|verdict| verdict.status == VerificationStatus::Approved)
                {
                    return Ok(Some(Approval {
                        candidate,
                        dispatch_id: dispatch.id.clone(),
                        verdict_id: verdict.id,
                        target_catch_up,
                        target_advance,
                    }));
                }
                let dispatch = automatic::recover_expired_claim(self, dispatch).map_err(|error| {
                    premerge_verification_refusal(format!(
                        "task {}: merge held on verification dispatch {} ({:?}); its expired hold was not recovered: {error}. {}",
                        task.id, dispatch.id, dispatch.state, automatic::recovery(&self.cas_root, dispatch),
                    ))
                })?;
                let dispatch = &dispatch;
                if matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending
                        | cas_types::VerificationDispatchState::Claimed
                ) && self.emit_premerge_review_handoff(task, dispatch)?.is_some()
                    && dispatch.state == cas_types::VerificationDispatchState::Pending
                {
                    // GH #2023: a retry after a failed attempt starts one
                    // replacement; say so rather than "finish this verdict".
                    let mut error = premerge_verification_refusal(format!(
                        "task {}: merge held on verification dispatch {}. An automatic verifier replacement is scheduled on this exact dispatch. Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier",
                        task.id, dispatch.id
                    ));
                    error.data = Some(serde_json::json!({
                        "reason": "verifier_replacement_scheduled", "dispatch_id": dispatch.id,
                    }));
                    return Err(error);
                }
                if dispatch.state == cas_types::VerificationDispatchState::TimedOut {
                    return Err(premerge_verification_refusal(format!(
                        "exact dispatch {} timed out. A registered supervisor must recover it. {} Then the supervisor retries {}factory action=worktree_merge id={} task_id={}. Do not ask the worker to finish an expired review.",
                        dispatch.id,
                        automatic::direct_verdict(dispatch),
                        crate::mcp::tools::core::guidance::supervisor_prefix(),
                        source,
                        task.id,
                    )));
                }
                // GH #2405: an expired hold names the supervisor's route; the
                // retry already tried to reclaim it.
                let live = dispatch.deadline_at > chrono::Utc::now();
                let route = if live {
                    String::new()
                } else {
                    format!(" {}", automatic::direct_verdict(dispatch))
                };
                if matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed
                ) {
                    let automatic_hold = dispatch.state == cas_types::VerificationDispatchState::Claimed
                        && automatic::owns(&self.cas_root, dispatch);
                    let (reason, holder) = if automatic_hold {
                        ("automatic_verifier_running", "The automatic verifier is reviewing")
                    } else {
                        ("manual_verifier_pending", "A verifier holds")
                    };
                    let mut error = premerge_verification_refusal(format!(
                        "task {}: merge held on verification dispatch {} ({:?}). {holder} this exact candidate. Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier{}{route}",
                        task.id, dispatch.id, dispatch.state, if route.is_empty() { "" } else { "." }
                    ));
                    error.data = Some(serde_json::json!({
                        "reason": reason, "dispatch_id": dispatch.id,
                    }));
                    return Err(error);
                }
                return Err(premerge_verification_refusal(format!(
                    "task {}: merge held on verification dispatch {} ({:?}); finish this exact verdict before retrying the merge.{route}",
                    task.id, dispatch.id, dispatch.state
                )));
            }
            if receipt.transaction().is_some() {
                return Err(fail(
                    "transactional candidate drifted; request changes and submit a fresh receipt against the current target before another review",
                ));
            }
            inherited_supervisor_call = self.inherited_supervisor_call_for_target(
                task,
                repo,
                source,
                target,
                &digest,
                dispatch,
                &candidate,
            )?;
            drifted_dispatch = Some(&dispatch.id);
        }
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
            &self.cas_root,
            task,
            true,
        )
        .map_err(fail)?;
        if !refreshed_target {
            refresh_review_target(repo, target).map_err(fail)?;
        }
        let candidate = self.build_verification_candidate(
            task,
            repo,
            source,
            target,
            digest,
            inherited_supervisor_call,
        );
        // cas-c896: bounded preparation is not drift. Keep the approval until
        // preparation settles; a real error or changed delivery still retires it.
        if let Err(error) = &candidate
            && error.data.as_ref().is_some_and(|data| data["reason"] == "candidate_preparation_pending")
        {
            return Err(error.clone());
        }
        let _retired = RetiredQueuedMerge {
            core: self,
            replaced: drifted_dispatch
                .map(|id| cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, id))
                .transpose()
                .map_err(fail)?,
        };
        let candidate = candidate?;
        candidate.validate(&self.cas_root, task).map_err(fail)?;
        if let Some(inherited) = &candidate.inherited_supervisor_call {
            let store = self.open_task_store()?;
            let current = store.get(&task.id).map_err(fail)?;
            let marker = format!(
                "INHERITED_SUPERVISOR_CALL: {}:{}",
                inherited.prior_dispatch_id, inherited.answer_verification_id
            );
            if !current.notes.lines().any(|line| line.contains(&marker)) {
                let inherited_json = serde_json::to_string(inherited).map_err(fail)?;
                let note = format!(
                    "[{}] 📝 PROGRESS {marker}; inherited={inherited_json}.",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                );
                store.append_note(&task.id, &note).map_err(fail)?;
            }
        }
        let requester = self.get_agent_id()?;
        let owner = self.verification_dispatch_owner(&requester)?;
        let boundary = cycle::boundary(&self.cas_root, task, candidate.proof.clone()).map_err(fail)?;
        let reviewed_proof = report.proof_to_record();
        let conn = rusqlite::Connection::open(self.cas_root.join("cas.db")).map_err(fail)?;
        cas_store::shared_db::install_busy_handler(&conn).map_err(fail)?;
        // gate[N-12 notice]: Premerge candidate verification dispatch
        let dispatch = cas_store::create_verification_dispatch_reviewing_with_conn(
            &conn,
            &task.id,
            &requester,
            &owner,
            &boundary,
            reviewed_proof.as_deref(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .map_err(fail)?;
        drop(conn);
        if let Err(error) = carryover::record_scope(&self.cas_root, task, &candidate) {
            tracing::warn!(task_id = %task.id, %error, "plan scope not recorded; a merge-only re-park will dispatch a new review");
        }
        // GH #2837: the merge after approval runs the production batch-QA gate
        // on this candidate. Name it now so the browser walk is staffed while
        // the review runs, not after the approved merge is refused.
        let release_walk_owns = task.task_type != cas_types::TaskType::Epic
            && crate::qa_batch::production::release_owns_visual(&self.cas_root);
        let batch_qa = (!release_walk_owns).then(|| crate::qa_batch::production::admit(&self.cas_root, repo, target,
            &cas_store::ProductionCandidate { source_sha: candidate.source_sha.clone(),
                base_sha: candidate.target_sha.clone(), tree: candidate.tree.clone() },
            Some(&candidate.proof.head_commit), Some(&task.id)).err()).flatten();
        let batch_note = batch_qa.as_deref().map_or_else(String::new, |refusal|
            format!(" The approved merge also needs production batch QA; staff its browser walk now: {refusal}."));
        if self.emit_premerge_review_handoff(task, &dispatch)?.is_some() || automatic::owns(&self.cas_root, &cas_store::get_verification_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?) {
            let mut error = fail(format!(
                "task {}: merge held on verification dispatch {}.{batch_note} Automatic verifier startup is scheduled. Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier",
                task.id, dispatch.id
            ));
            error.data = Some(serde_json::json!({
                "reason": "automatic_verifier_scheduled", "dispatch_id": dispatch.id,
                "production_batch_qa": batch_qa,
            }));
            return Err(error);
        }
        let mut error = fail(format!(
            "task {}: merge held on verification dispatch {}.{batch_note} Approval continues the merge automatically; a rejection drops it and wakes you. {}",
            task.id, dispatch.id, automatic::direct_verdict(&dispatch)
        ));
        error.data = Some(serde_json::json!({
            "reason": "manual_verifier_pending", "dispatch_id": dispatch.id,
            "production_batch_qa": batch_qa,
        }));
        Err(error)
    }

    pub(crate) fn build_completion_candidate(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
    ) -> Result<Candidate, McpError> {
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
            &self.cas_root,
            task,
            true,
        )
        .map_err(fail)?;
        let candidate = self.build_verification_candidate(
            task,
            repo,
            source,
            target,
            context_digest(&self.cas_root, task).map_err(fail)?,
            None,
        )?;
        candidate.validate(&self.cas_root, task).map_err(fail)?;
        Ok(candidate)
    }

    pub(super) fn build_verification_candidate_for_batch(
        &self, task: &Task, repo: &Path, source: &str, target: &str,
    ) -> Result<Candidate, McpError> {
        self.build_verification_candidate(task, repo, source, target, context_digest(&self.cas_root, task).map_err(fail)?, None)
    }

    fn build_verification_candidate(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
        digest: String,
        inherited_supervisor_call: Option<InheritedSupervisorCall>,
    ) -> Result<Candidate, McpError> {
        // Coalescing only schedules work. The unchanged builder's resolved
        // source/target/context key and file lock still own immutable authority.
        // cas-2c75: key on the resolved SHAs, so a retry after the target
        // moves never joins a build for the old target.
        let source_sha = git(repo, &["rev-parse", source]).map_err(fail)?;
        let target_sha = review_target(repo, target).map_err(fail)?;
        let identity = serde_json::to_vec(&(&self.cas_root, &task.id,
            &task.deliverables.factory_branch_anchor, repo, source, &source_sha, target,
            &target_sha, &digest, &inherited_supervisor_call)).map_err(fail)?;
        let key = format!("{:x}", Sha256::digest(identity));
        let worker = self.clone();
        let build_task = task.clone();
        let build_repo = repo.to_path_buf();
        let build_source = source.to_string();
        let build_target = target.to_string();
        let notice_core = self.clone();
        let notice_task = task.clone();
        let notice_source = source.to_string();
        let notice_key = key.clone();
        match bounded_candidate_preparation(key, std::time::Duration::from_secs(20),
            move || worker.build_verification_candidate_sync(&build_task, &build_repo,
                &build_source, &build_target, digest, inherited_supervisor_call),
            move |result| candidate_preparation_notice(&notice_core, &notice_task,
                &notice_source, &notice_key, result),
        ) {
            CandidatePreparation::Ready(result) => result,
            CandidatePreparation::Pending(_) => {
                cas_store::note_delivery_reason(
                    &self.cas_root,
                    &task.id,
                    &cas_store::DeliveryReason::CandidatePreparing,
                    Some(&source_sha),
                    &self.get_agent_id().unwrap_or_else(|_| "unregistered".to_string()),
                );
                let mut error = fail(format!(
                    "task {}: candidate preparation continues in the background; merge held. The merge continues automatically when preparation finishes (review starts, and its approval lands the delivery) and reports its outcome; do not retry", task.id));
                error.data = Some(serde_json::json!({"reason": "candidate_preparation_pending"}));
                Err(error)
            },
        }
    }

    fn build_verification_candidate_sync(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
        digest: String,
        inherited_supervisor_call: Option<InheritedSupervisorCall>,
    ) -> Result<Candidate, McpError> {
        let started = std::time::Instant::now();
        let source_sha = git(repo, &["rev-parse", source]).map_err(fail)?;
        let target_sha = review_target(repo, target).map_err(fail)?;
        let repository = repo.canonicalize().map_err(|error| {
            fail(format!("could not resolve candidate repository {}: {error}", repo.display()))
        })?;
        let key = bound_candidate_key(
            &task.id,
            &repository,
            source,
            &source_sha,
            target,
            &target_sha,
            &digest,
            inherited_supervisor_call.as_ref(),
        )
        .map_err(fail)?;
        let directory = self.cas_root.join("verification-candidates").join(key);
        let _candidate_lock = crate::worktree::target_lock::lock_delivery_target(
            &self.cas_root,
            repo,
            &format!("candidate:{}", directory.display()),
        )
        .map_err(fail)?;
        let manifest = directory.join("candidate.json");
        if manifest.exists() {
            let bytes = std::fs::read(&manifest).map_err(|error| {
                fail(format!("could not read cached candidate manifest {}: {error}", manifest.display()))
            })?;
            let candidate: Candidate = serde_json::from_slice(&bytes).map_err(|error| {
                fail(format!("could not parse cached candidate manifest {}: {error}", manifest.display()))
            })?;
            if candidate.task_id != task.id
                || candidate.repository != repository
                || candidate.source_branch != source
                || candidate.source_sha != source_sha
                || candidate.target_branch != target
                || candidate.target_sha != target_sha
                || candidate.context_digest != digest
                || candidate.inherited_supervisor_call != inherited_supervisor_call
                || candidate.cas_root != self.cas_root
                || proof_candidate_key(&candidate.proof)
                    .map_err(fail)?
                    .as_deref()
                    != directory.file_name().and_then(|name| name.to_str())
                || candidate.proof.repository_root != repository.to_string_lossy()
                || git(
                    repo,
                    &[
                        "rev-parse",
                        &format!("{}^{{tree}}", candidate.proof.head_commit),
                    ],
                )
                .map_err(fail)?
                    != candidate.tree
            {
                return Err(fail(
                    "cached candidate identity does not match the requested proof",
                ));
            }
            return Ok(candidate);
        }
        std::fs::create_dir_all(&directory).map_err(|error| {
            fail(format!("could not create candidate directory {}: {error}", directory.display()))
        })?;
        if let Some(dispatch) =
            cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)?
            && let Some(proof) = dispatch.repository.as_ref()
            && proof_candidate_key(proof).map_err(fail)?.as_deref()
                == directory.file_name().and_then(|name| name.to_str())
        {
            return Err(fail(format!(
                "candidate manifest {} is missing for existing dispatch {}; explicit recovery required",
                manifest.display(), dispatch.id,
            )));
        }
        let tree = regenerated_merge_tree(repo, &target_sha, &source_sha).map_err(fail)?;
        let candidate_sha = git(
            repo,
            &[
                "commit-tree",
                &tree,
                "-p",
                &target_sha,
                "-p",
                &source_sha,
                "-m",
                &format!(
                    "{CANDIDATE_COMMIT_PREFIX}{}",
                    directory
                        .file_name()
                        .and_then(|name| name.to_str())
                        .ok_or_else(|| fail("candidate key missing"))?
                ),
            ],
        )
        .map_err(fail)?;
        let key = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| fail("candidate key missing"))?;
        git(
            repo,
            &[
                "update-ref",
                &format!("refs/cas/verification-candidates/{key}"),
                &candidate_sha,
            ],
        )
        .map_err(fail)?;
        let checkout = crate::factory_review_scratch::create_candidate(
            &self.cas_root,
            repo,
            &task.id,
            &candidate_sha,
        )
        .map_err(fail)?;
        let mut proof =
            repository_proof::capture_repository_proof_at_target(repo, &candidate_sha, Vec::new())
                .map_err(fail)?;
        // The reviewed object is immutable; the managed checkout is a reading
        // location whose eventual GC cannot rewrite the original verdict.
        proof.worktree_root = checkout
            .path
            .canonicalize()
            .map_err(|error| {
                fail(format!("could not resolve candidate checkout {}: {error}", checkout.path.display()))
            })?
            .to_string_lossy()
            .into_owned();
        let candidate = Candidate {
            cas_root: self.cas_root.clone(),
            task_id: task.id.clone(),
            repository,
            source_branch: source.into(),
            source_sha,
            target_branch: target.into(),
            target_sha,
            tree,
            context_digest: digest,
            proof,
            preparation_ms: started.elapsed().as_millis(),
            inherited_supervisor_call,
        };
        write_once(&manifest, &candidate).map_err(fail)?;
        let store = self.open_task_store()?;
        let mut current = store.get(&task.id).map_err(fail)?;
        let expected = current.clone();
        let marker = "PREMERGE CANDIDATE PREPARATION";
        if !current
            .notes
            .lines()
            .any(|line| line.starts_with(&format!("{marker}:")))
        {
            current.notes.push_str(&format!(
                "\n\n{marker}: {} ms; source={} target={} candidate={} tree={}",
                candidate.preparation_ms,
                candidate.source_sha,
                candidate.target_sha,
                candidate.proof.head_commit,
                candidate.tree
            ));
            store.update_if_current(&current, &expected).map_err(fail)?;
        }
        Ok(candidate)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn inheritance_candidate(task_id: &str, source: &str, target: &str) -> Candidate {
        let repository = PathBuf::from("/repo");
        let proof = RepositoryProofBoundary {
            peer_premerge: None,
            repository_root: repository.display().to_string(),
            worktree_root: "/repo/candidate".into(),
            head_commit: "candidate-head".into(),
            state_digest: "state-digest".into(),
            target_branch: Some("epic/train".into()),
            anchor_commits: vec![source.into()],
        };
        Candidate {
            cas_root: PathBuf::from("/repo/.cas"),
            task_id: task_id.into(),
            repository,
            source_branch: "factory/worker".into(),
            source_sha: source.into(),
            target_branch: "epic/train".into(),
            target_sha: target.into(),
            tree: "candidate-tree".into(),
            context_digest: "context-digest".into(),
            proof,
            preparation_ms: 0,
            inherited_supervisor_call: None,
        }
    }

    #[test]
    fn carries_an_answer_for_unchanged_delivery_after_target_movement() {
        let now = chrono::Utc::now();
        let mut task = Task::new("cas-inherit-call".into(), "Review".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        let prior_candidate = inheritance_candidate(&task.id, &"a".repeat(40), &"b".repeat(40));
        let candidate = inheritance_candidate(&task.id, &"a".repeat(40), &"c".repeat(40));
        let prior_dispatch = VerificationDispatch {
            id: "vdispatch-prior".into(),
            task_id: task.id.clone(),
            receipt_id: None,
            delivery_transaction_id: None,
            repository: Some(prior_candidate.proof.clone()),
            requester_agent_id: "worker".into(),
            owner_agent_id: "supervisor".into(),
            verifier_agent_id: Some("verifier".into()),
            capability_id: None,
            state: cas_types::VerificationDispatchState::Resolved,
            requested_at: now - chrono::Duration::minutes(2),
            deadline_at: now + chrono::Duration::minutes(8),
            resolved_at: Some(now - chrono::Duration::minutes(1)),
            recovery_action: Default::default(),
        };
        let mut question = Verification::new("ver-question".into(), task.id.clone());
        question.status = VerificationStatus::SupervisorCall;
        question.provenance = VerificationProvenance::TaskVerifier;
        question.agent_id = Some("verifier".into());
        question.dispatch_id = Some(prior_dispatch.id.clone());
        question.summary = "SUPERVISOR CALL: 1 NOT EXERCISED row: HUB-J26".into();
        question.created_at = now - chrono::Duration::minutes(2);
        let mut answer = Verification::new("ver-answer".into(), task.id.clone());
        answer.status = VerificationStatus::Approved;
        answer.provenance = VerificationProvenance::SupervisorDirect;
        answer.issuer_agent_id = Some(prior_dispatch.owner_agent_id.clone());
        answer.dispatch_id = Some(prior_dispatch.id.clone());
        answer.summary = "Supervisor answer payload".into();
        answer.created_at = now - chrono::Duration::minutes(1);

        let inherited = inherited_supervisor_call_for_candidate(
            &task,
            &prior_dispatch,
            &prior_candidate,
            &candidate,
            &[question.clone(), answer.clone()],
        )
        .expect("target-only movement should carry the same row's answer");
        assert_eq!(inherited.prior_dispatch_id, prior_dispatch.id);
        assert_eq!(inherited.question_verification_id, question.id);
        assert_eq!(inherited.answer_verification_id, answer.id);
        assert_eq!(inherited.question, question.summary);
        assert_eq!(inherited.answer, answer.summary);

        let provenances = [
            VerificationProvenance::Legacy,
            VerificationProvenance::TaskVerifier,
            VerificationProvenance::SupervisorDirect,
            VerificationProvenance::System,
            VerificationProvenance::PeerAttested,
        ];
        for call_provenance in provenances {
            for answer_provenance in provenances {
                let mut pair = [question.clone(), answer.clone()];
                pair[0].provenance = call_provenance;
                pair[1].provenance = answer_provenance;
                assert_eq!(
                    inherited_supervisor_call_for_candidate(
                        &task,
                        &prior_dispatch,
                        &prior_candidate,
                        &candidate,
                        &pair,
                    )
                    .is_some(),
                    call_provenance == VerificationProvenance::TaskVerifier
                        && answer_provenance == VerificationProvenance::SupervisorDirect,
                    "call={call_provenance:?}, answer={answer_provenance:?}",
                );
            }
        }

        let statuses = [
            VerificationStatus::Approved,
            VerificationStatus::Rejected,
            VerificationStatus::SupervisorCall,
            VerificationStatus::Pending,
            VerificationStatus::Skipped,
            VerificationStatus::Error,
        ];
        for question_status in statuses {
            for answer_status in statuses {
                let mut pair = [question.clone(), answer.clone()];
                pair[0].status = question_status;
                pair[1].status = answer_status;
                assert_eq!(
                    inherited_supervisor_call_for_candidate(
                        &task,
                        &prior_dispatch,
                        &prior_candidate,
                        &candidate,
                        &pair,
                    )
                    .is_some(),
                    question_status == VerificationStatus::SupervisorCall
                        && matches!(answer_status, VerificationStatus::Approved | VerificationStatus::Rejected),
                    "question={question_status:?}, answer={answer_status:?}",
                );
            }
        }

        for verifier_id in [Some("verifier"), Some("other-verifier"), None] {
            let mut question_variant = question.clone();
            question_variant.agent_id = verifier_id.map(str::to_string);
            assert_eq!(
                inherited_supervisor_call_for_candidate(
                    &task,
                    &prior_dispatch,
                    &prior_candidate,
                    &candidate,
                    &[question_variant, answer.clone()],
                )
                .is_some(),
                verifier_id == Some("verifier"),
                "verifier={verifier_id:?}",
            );
        }

        for issuer_id in [Some("supervisor"), Some("other-supervisor"), Some(""), None] {
            let mut answer_variant = answer.clone();
            answer_variant.issuer_agent_id = issuer_id.map(str::to_string);
            assert_eq!(
                inherited_supervisor_call_for_candidate(
                    &task,
                    &prior_dispatch,
                    &prior_candidate,
                    &candidate,
                    &[question.clone(), answer_variant],
                )
                .is_some(),
                issuer_id.is_some_and(|id| !id.trim().is_empty()),
                "issuer={issuer_id:?}",
            );
        }

        let mut wrong_dispatch_answer = answer.clone();
        wrong_dispatch_answer.dispatch_id = Some("vdispatch-other".into());
        assert!(inherited_supervisor_call_for_candidate(
            &task,
            &prior_dispatch,
            &prior_candidate,
            &candidate,
            &[question.clone(), wrong_dispatch_answer],
        )
        .is_none());

        let changed_candidate = inheritance_candidate(&task.id, &"d".repeat(40), &"c".repeat(40));
        task.deliverables.factory_branch_anchor = Some(changed_candidate.source_sha.clone());
        assert!(inherited_supervisor_call_for_candidate(
            &task,
            &prior_dispatch,
            &prior_candidate,
            &changed_candidate,
            &[question, answer],
        )
        .is_none(), "changed delivery content must require a fresh supervisor decision");
    }

    pub(crate) fn run(repo: &Path, args: &[&str]) -> String {
        git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.invalid"].iter().chain(args).copied().collect::<Vec<_>>()).unwrap()
    }

    pub(crate) fn commit_file(repo: &Path, path: &str, body: &str, message: &str) -> String {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
        run(repo, &["add", "-A"]);
        run(repo, &["commit", "-q", "-m", message]);
        run(repo, &["rev-parse", "HEAD"])
    }

    fn parked_candidate(repo: &Path, source: &str, target: &str) -> Candidate {
        let source_sha = run(repo, &["rev-parse", source]);
        let tree = run(repo, &["merge-tree", "--write-tree", target, source])
            .lines().next().unwrap().to_string();
        Candidate {
            cas_root: repo.to_path_buf(), task_id: source.into(), repository: repo.to_path_buf(),
            source_branch: source.into(), source_sha, target_branch: "main".into(),
            target_sha: target.into(), tree, context_digest: String::new(),
            proof: RepositoryProofBoundary {
                peer_premerge: None, repository_root: String::new(), worktree_root: String::new(),
                head_commit: String::new(), state_digest: String::new(), target_branch: None,
                anchor_commits: Vec::new(),
            },
            inherited_supervisor_call: None,
            preparation_ms: 0,
        }
    }

    #[test]
    fn expired_dead_claim_merge_retry_preserves_candidate_cas_de6d() {
        for case in ["dead", "timedout-dead", "timedout-unclaimed", "timedout-retired-owner", "live", "unreadable", "mismatch", "shutdown", "unknown", "foreign", "unexpired", "other-owner", "stale-heartbeat", "question-sibling"] {
            let mut env = crate::test_support::TestEnvGuard::temp_home();
            crate::store::known_repos::ensure_host_schema().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path();
            run(repo, &["init", "-q", "-b", "epic/train"]);
            run(repo, &["config", "user.useConfigOnly", "true"]);
            run(repo, &["config", "user.name", "Fixture"]);
            run(repo, &["config", "user.email", "fixture@example.invalid"]);
            let root = crate::store::init_cas_dir(repo).unwrap();
            env.set("CAS_ROOT", &root);
            env.set("CAS_CLONE_PATH", repo);
            env.set("CAS_AGENT_ROLE", "supervisor");
            std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='dead-claim-fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
            commit_file(repo, "src/lib.rs", "base\n", "base");
            run(repo, &["checkout", "-q", "-b", "factory/worker"]);
            let source = commit_file(repo, "src/lib.rs", "delivery\n", "delivery");
            run(repo, &["checkout", "-q", "epic/train"]);
            let core = CasCore::with_daemon(root.clone(), None, None);
            let mut owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
            owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
            if case == "question-sibling" { owner.factory_session = Some("ready-session".into()); }
            let agents = core.open_agent_store().unwrap();
            agents.register(&owner).unwrap();
            core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let mut task = Task::new("cas-de6d-retry".into(), "Expired verifier retry".into());
            task.depth = cas_types::TaskDepth::Deep;
            task.assignee = Some("worker".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
            task.deliverables.parked_branch = Some("factory/worker".into());
            task.deliverables.factory_branch_anchor = Some(source);
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:dead-claim-fixture".into(), target_branch: "epic/train".into(),
            });
            core.open_task_store().unwrap().add(&task).unwrap();
            let first = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
            let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
                .unwrap_or_else(|| panic!("candidate did not dispatch: {first:?}"));
            let mut child = cas_types::Agent::new_sub_agent("old-child".into(), "task-verifier".into(), owner.id.clone());
            child.machine_id = owner.machine_id.clone();
            // Reap a real subprocess before retry: no sleep or invented dead PID.
            let mut process = crate::bounded_process::Command::new("true").spawn().unwrap();
            child.pid = Some(process.id());
            process.wait().unwrap();
            if matches!(case, "live" | "unreadable" | "mismatch" | "shutdown" | "stale-heartbeat" | "question-sibling") {
                child.pid = Some(std::process::id());
                crate::mcp::daemon::stamp_pid_fingerprint(&mut child, std::process::id());
                if case == "mismatch" { child.pid_starttime = Some(child.pid_starttime.expect("readable fixture fingerprint") + 1); }
            }
            if case == "unknown" { child.pid = None; }
            if case == "foreign" { child.machine_id = Some("peer-machine".into()); }
            // GH #2492: an expired hold that never bound a verifier is the
            // state a close retry leaves behind; it has no capability to bind.
            let old_capability = (!matches!(case, "timedout-unclaimed" | "timedout-retired-owner")).then(|| cas_store::issue_and_bind_server_verifier_handoff(
                &root, &task.id, &dispatch.id, "old-attempt", &child,
            ).unwrap());
            if case == "stale-heartbeat" {
                let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
                assert_eq!(before.state, cas_types::VerificationDispatchState::Claimed);
                let observed_owner = agents.get(&owner.id).unwrap();
                let observed_child = agents.get(&child.id).unwrap();
                agents.heartbeat(&child.id).unwrap();
                assert!(agents.get(&child.id).unwrap().last_heartbeat > observed_child.last_heartbeat);
                let fenced = cas_store::recover_expired_dead_verifier_dispatch(
                    &root, &dispatch.id, &observed_owner, Some(&observed_child),
                    before.deadline_at + chrono::Duration::seconds(1),
                ).unwrap();
                assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(before).unwrap(), "{case}");
                continue;
            }
            if case == "question-sibling" {
                // GH #2405: the verifier asked its question and exited, so the
                // expired claim holds a supervisor_call, not a verdict.
                let asker = CasCore::with_daemon(root.clone(), None, None);
                asker.bind_agent_identity(child.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
                let request = serde_json::from_value(serde_json::json!({
                    "task_id": task.id, "dispatch_id": dispatch.id,
                    "status": "supervisor_call", "summary": "Is the deferred journey acceptable?",
                })).unwrap();
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
                    .block_on(asker.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
            }
            if matches!(case, "shutdown" | "question-sibling") {
                child.status = cas_types::AgentStatus::Shutdown;
                agents.update(&child).unwrap();
            }
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            if case != "unexpired" {
                conn.execute("UPDATE verification_dispatches SET deadline_at=?2 WHERE id=?1",
                    rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()]).unwrap();
            }
            if matches!(case, "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner") {
                cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
            }
            let mut expected_owner = owner.id.clone();
            let retry_core = if case == "other-owner" {
                let peer = cas_types::Agent::new_with_role("peer-owner".into(), "peer".into(), cas_types::AgentRole::Supervisor);
                agents.register(&peer).unwrap();
                let retry = CasCore::with_daemon(root.clone(), None, None);
                retry.bind_agent_identity(peer.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
                retry
            } else if case == "question-sibling" {
                // The retry arrives on another live identity of the owner's session.
                // A distinct name: registering a same-named supervisor retires its predecessor.
                let mut sibling = cas_types::Agent::new_with_role("sibling-owner".into(), "sibling".into(), cas_types::AgentRole::Supervisor);
                sibling.machine_id = owner.machine_id.clone();
                sibling.factory_session = owner.factory_session.clone();
                agents.register(&sibling).unwrap();
                let retry = CasCore::with_daemon(root.clone(), None, None);
                retry.bind_agent_identity(sibling.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
                retry
            } else if case == "timedout-retired-owner" {
                // GH #2363: the owner's session ended and a claimed local
                // successor retries; the retry adopts the expired hold.
                agents.unregister(&owner.id).unwrap();
                let mut next = cas_types::Agent::new_with_role("successor".into(), "successor".into(), cas_types::AgentRole::Supervisor);
                next.machine_id = owner.machine_id.clone();
                next.factory_session = Some("successor-session".into());
                agents.register(&next).unwrap();
                cas_store::SqliteAgentStore::open(&root).unwrap().claim_supervisor_handoffs(&next).unwrap();
                expected_owner = next.id.clone();
                let retry = CasCore::with_daemon(root.clone(), None, None);
                retry.bind_agent_identity(next.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
                retry
            } else { core.clone() };
            let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            if matches!(case, "dead" | "timedout-dead") {
                // A death observation cannot authorize a different registration
                // or a child whose typed/legacy process fingerprint changed.
                let mut stale_owner = owner.clone();
                stale_owner.registered_at -= chrono::Duration::seconds(1);
                let mut stale_child = child.clone();
                stale_child.pid_starttime = Some(123);
                let mut stale_legacy = child.clone();
                stale_legacy.metadata.insert("pid_starttime".into(), "456".into());
                for (observed_owner, observed_child) in [(&stale_owner, &child), (&owner, &stale_child), (&owner, &stale_legacy)] {
                    let fenced = cas_store::recover_expired_dead_verifier_dispatch(&root, &dispatch.id,
                        observed_owner, Some(observed_child), chrono::Utc::now()).unwrap();
                    assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(&before).unwrap());
                }
            }
            if case == "unreadable" {
                // Keep the consumer/store real; inject only a failed OS read
                // while its PID existence probe still observes the live process.
                let observed = automatic::recover_expired_claim_with_probes(&retry_core, &before,
                    crate::mcp::daemon::pid_alive, |_| None).unwrap();
                assert_eq!(observed.state, before.state, "unreadable fingerprint must retain the live claim");
            }
            let held = retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
            assert!(held.is_err(), "retry must still await an independent verdict");
            let current = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_eq!(current.id, dispatch.id, "{case}");
            assert_eq!(current.owner_agent_id, expected_owner, "{case}");
            assert_eq!(current.repository, dispatch.repository);
            assert_eq!(current.requested_at, dispatch.requested_at);
            assert_eq!(current.receipt_id, dispatch.receipt_id);
            assert_eq!(
                cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().map(|verdict| verdict.status),
                (case == "question-sibling").then_some(VerificationStatus::SupervisorCall), "{case}",
            );
            let recover = matches!(case, "dead" | "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner" | "mismatch" | "shutdown" | "question-sibling");
            let audit_code = if case == "timedout-retired-owner" { "verification_owner_adopted" } else { "expired_verifier_claim_recovered" };
            let audits: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE json_extract(metadata,'$.code')=?2 AND json_extract(metadata,'$.dispatch_id')=?1",
                rusqlite::params![dispatch.id, audit_code], |row| row.get(0),
            ).unwrap();
            assert_eq!(audits, i64::from(recover), "{case}");
            if !recover {
                assert_eq!(serde_json::to_value(&current).unwrap(), serde_json::to_value(&before).unwrap(), "{case}");
                continue;
            }
            assert_eq!(current.state, cas_types::VerificationDispatchState::Pending, "{case}: {held:?}");
            assert!(current.deadline_at > chrono::Utc::now());
            assert!(current.verifier_agent_id.is_none() && current.capability_id.is_none());
            if let Some(old_capability) = &old_capability {
                let consumed: (Option<String>, String) = conn.query_row(
                    "SELECT c.consumed_at,h.state FROM verification_capabilities c JOIN verification_handoffs h ON h.capability_id=c.id WHERE c.id=?1",
                    [&old_capability.id], |row| Ok((row.get(0)?, row.get(1)?)),
                ).unwrap();
                assert!(consumed.0.is_some());
                assert_eq!(consumed.1, "consumed");
            }
            let replacement = cas_types::Agent::new_sub_agent("replacement".into(), "task-verifier".into(), current.owner_agent_id.clone());
            let new_capability = cas_store::issue_and_bind_server_verifier_handoff(&root, &task.id, &dispatch.id, "replacement-attempt", &replacement).unwrap();
            if let Some(old_capability) = &old_capability {
                assert_ne!(old_capability.id, new_capability.id);
                assert!(cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, &child.id, Some(&old_capability.id), false).is_err());
            }
            retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id.as_deref(), Some(replacement.id.as_str()));
        }
    }

    struct ProductionDelivery {
        _env: crate::test_support::TestEnvGuard,
        dir: tempfile::TempDir,
        root: PathBuf,
        core: CasCore,
        task: Task,
        owner: cas_types::Agent,
    }

    fn production_delivery(file: &str) -> ProductionDelivery {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        // The per-delivery walk under test; `qa.visual_gate=release` (the default) moves it to the release walk.
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n[qa]\nvisual_gate='delivery'\n").unwrap();
        let branch = "factory/worker";
        let checkout = root.join("worktrees/worker");
        run(repo, &["worktree", "add", "-qb", branch, checkout.to_str().unwrap(), "main"]);
        let source = commit_file(&checkout, file, "<h1>Delivery</h1>\n", "delivery");
        let core = CasCore::with_daemon(root.clone(), None, None);
        let agents = core.open_agent_store().unwrap();
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        agents.register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
        worker.metadata.insert("clone_path".into(), checkout.to_string_lossy().into_owned());
        agents.register(&worker).unwrap();
        let mut task = Task::new("cas-cafe".into(), "Rendered delivery".into());
        task.origin_project = Some("carry-production".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(worker.name);
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        let target = cas_types::WorkTarget { repo_selector: "project:carry-production".into(), target_branch: "main".into() };
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target, assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
        });
        task.deliverables.record_park(Some(branch), Some(&source), Some("worker"));
        core.open_task_store().unwrap().add(&task).unwrap();
        cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
        ProductionDelivery { _env: env, dir, root, core, task, owner }
    }

    #[tokio::test]
    async fn carried_review_uses_the_live_production_qa_candidate() {
        let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery("index.html");
        let repo = dir.path();
        let branch = "factory/worker";
        let held = core.prepare_premerge_verification(&task, repo, branch, "main").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("verification was not dispatched: {held:?}"));
        let initial = candidate_for_dispatch(&root, &dispatch).unwrap().unwrap();
        let batch_qa_at = |refusal: &str| -> Option<String> {
            let mut fields = refusal.split_ascii_whitespace();
            (fields.next() == Some("PRODUCTION_BATCH_QA_REQUIRED"))
                .then(|| fields.next()?.strip_prefix("candidate_sha=").map(str::to_owned)).flatten()
        };
        // GH #2837: the hold names the batch QA the approved merge will need.
        let forecast = held.data.as_ref().and_then(|data| data["production_batch_qa"].as_str());
        assert_eq!(forecast.and_then(batch_qa_at).as_deref(), Some(initial.proof.head_commit.as_str()), "{held:?}");
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
            "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
            rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
        ).unwrap();
        cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
            "summary": "Reviewed the exact candidate", "issues": "[]",
        })).unwrap();
        let approved = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
        assert_ne!(approved.is_error, Some(true), "{approved:?}");
        run(repo, &["commit", "--allow-empty", "-qm", "advance production"]);
        let moved = run(repo, &["rev-parse", "main"]);
        let fresh = core.build_verification_candidate_for_batch(&task, repo, branch, "main").unwrap();
        assert_ne!(fresh.proof.head_commit, initial.proof.head_commit);
        assert_eq!(fresh.target_sha, moved);
        let refused = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await.unwrap_err();
        assert_eq!(batch_qa_at(&*refused.message).as_deref(), Some(fresh.proof.head_commit.as_str()), "{refused:?}");
        // GH #2837: the merge an approval continues reports every refusal to
        // the supervisor as a merge_outcome, as a manual merge does.
        let refusals = || -> Vec<String> {
            crate::store::open_supervisor_queue_store(&root).unwrap().list_pending(&owner.id).unwrap().iter()
                .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
                .filter(|notice| notice["kind"] == "merge_outcome")
                .filter_map(|notice| notice["context"]["refusal"].as_str().map(str::to_owned)).collect()
        };
        let dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        automatic::approved(&core, &dispatch).await.unwrap();
        let reported = refusals();
        assert_eq!(reported.iter().map(String::as_str).map(batch_qa_at).collect::<Vec<_>>(),
            [Some(fresh.proof.head_commit.clone())], "{reported:?}");
        std::fs::create_dir_all(root.join("operator")).unwrap();
        std::fs::write(root.join("operator/project-hold.json"), serde_json::json!({
            "active": {"reason": "Review the plan", "operator": "operator-fixture", "set_at": "2026-11-03T14:00:00Z"},
            "history": []
        }).to_string()).unwrap();
        automatic::approved(&core, &dispatch).await.unwrap();
        let reported = refusals();
        assert!(reported.iter().any(|refusal| crate::gates::codes_in(refusal).contains(&"G-92")), "{reported:?}");
        // qa.visual_gate=release: the same approved rendered delivery merges with no walk.
        std::fs::remove_file(root.join("operator/project-hold.json")).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n").unwrap();
        let merged = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await;
        assert!(matches!(&merged, Ok(result) if result.is_error != Some(true)), "{merged:?}");
    }

    #[test]
    fn finished_candidate_forecasts_the_production_walk_its_merge_will_need_cas_64a0() {
        for (file, rendered) in [("index.html", true), ("engine.rs", false)] {
            let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery(file);
            let repo = dir.path();
            let candidate = core.build_verification_candidate(&task, repo, "factory/worker", "main",
                context_digest(&root, &task).unwrap(), None).unwrap();
            candidate_preparation_notice(&core, &task, "factory/worker", "cas-64a0", &Ok(candidate.clone()));
            assert!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some(), "{file}");
            let forecasts: Vec<String> = crate::store::open_supervisor_queue_store(&root).unwrap()
                .list_pending(&owner.id).unwrap().iter()
                .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
                .filter(|notice| notice["kind"] == "production_walk_forecast")
                .filter_map(|notice| notice["detail"].as_str().map(str::to_owned)).collect();
            if !rendered {
                assert!(forecasts.is_empty(), "{file}: {forecasts:?}");
                continue;
            }
            let [forecast] = forecasts.as_slice() else { panic!("{file}: {forecasts:?}") };
            let head = &candidate.proof.head_commit;
            let tokens: Vec<&str> = forecast.split_ascii_whitespace().collect();
            assert!(tokens.contains(&format!("candidate_sha={head}").as_str()), "{forecast}");
            assert!(tokens.contains(&format!("walk_build={head}").as_str()), "{forecast}");
            assert!(tokens.iter().any(|token| token.starts_with("walk_sweep=")), "{forecast}");
            assert!(tokens.iter().any(|token| token.starts_with("walk_journeys=")), "{forecast}");
            let refusal = crate::qa_batch::production::admit(&root, repo, "main",
                &cas_store::ProductionCandidate { source_sha: candidate.source_sha.clone(),
                    base_sha: candidate.target_sha.clone(), tree: candidate.tree.clone() },
                Some(head), Some(&task.id)).unwrap_err();
            assert!(forecast.contains(&refusal), "{forecast}");
        }
    }

    #[test]
    fn cas_da35c_expired_supervisor_approval_reuses_only_unchanged_candidate() {
        // A terminal close consumes the delivery cycle. Keep source-change
        // and final-close scenarios on independent real fixtures in this test.
        for close_delivery in [false, true] {
            let mut env = crate::test_support::TestEnvGuard::temp_home();
            crate::store::known_repos::ensure_host_schema().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path();
            run(repo, &["init", "-q", "-b", "epic/train"]);
            // Candidate commit-tree must use explicit fixture identity, never the
            // host's platform-dependent author/email auto-detection.
            run(repo, &["config", "user.useConfigOnly", "true"]);
            run(repo, &["config", "user.name", "Fixture"]);
            run(repo, &["config", "user.email", "fixture@example.invalid"]);
            let root = crate::store::init_cas_dir(repo).unwrap();
            env.set("CAS_ROOT", &root);
            env.set("CAS_CLONE_PATH", repo);
            env.set("CAS_AGENT_ROLE", "supervisor");
            std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
            commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
            run(repo, &["checkout", "-q", "-b", "factory/worker"]);
            let source = commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
            run(repo, &["checkout", "-q", "epic/train"]);
            let core = CasCore::with_daemon(root.clone(), None, None);
            let owner = cas_types::Agent::new_with_role(
                "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
            );
            core.open_agent_store().unwrap().register(&owner).unwrap();
            core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let mut task = Task::new("cas-da35c-reuse".into(), "Review approval reuse".into());
            task.depth = cas_types::TaskDepth::Deep;
            task.assignee = Some("worker".into());
            task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
            task.deliverables.parked_branch = Some("factory/worker".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:reuse-fixture".into(), target_branch: "epic/train".into(),
            });
            task.deliverables.factory_branch_anchor = Some(source);
            core.open_task_store().unwrap().add(&task).unwrap();
            let held = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
            let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
                .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
                rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
            ).unwrap();
            let expired = cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
            assert_eq!(expired.state, cas_types::VerificationDispatchState::TimedOut);
            let request = serde_json::from_value(serde_json::json!({
                "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
                "summary": "Supervisor reviewed the expired exact candidate", "issues": "[]",
            })).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
            assert_ne!(response.is_error, Some(true), "{response:?}");
            assert!(record_queued_merge(&root, &dispatch.id));
            assert_eq!(approved_queued_dispatch(&root, &dispatch.id).map(|approved| approved.id), Some(dispatch.id.clone()),
                "an approval recorded before the merge queued is found, so that merge lands it at once");
            let approval = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().unwrap();
            assert_eq!(approval.dispatch_id, dispatch.id);
            assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
            // A repeated park and accumulated notes change no delivered tree.
            core.open_task_store().unwrap().append_note(&task.id, "Another park with the same evidence").unwrap();
            let reparked = core.open_task_store().unwrap().get(&task.id).unwrap();
            let reused = core.prepare_premerge_verification(&reparked, repo, "factory/worker", "epic/train").unwrap().unwrap();
            assert_eq!(reused.dispatch_id, dispatch.id);
            reused.validate_for_merge(&root, &reparked).unwrap();
            // GH #2170: the administrative target correction invalidates the
            // old cycle, but merging only the new train changes no reviewed patch.
            run(repo, &["checkout", "-q", "-b", "epic/next"]);
            commit_file(repo, "src/sibling.rs", "sibling train work\n", "successor train");
            let service = crate::mcp::CasService::new(core.clone(), None);
            let correction = serde_json::from_value(serde_json::json!({
                "action":"update", "id":task.id, "proof_scope_fix":true,
                "target_branch":"epic/next", "reason":"carry approved delivery to successor train",
            })).unwrap();
            let corrected = runtime.block_on(service.task(rmcp::handler::server::wrapper::Parameters(correction))).unwrap();
            assert_ne!(corrected.is_error, Some(true), "{corrected:?}");
            run(repo, &["checkout", "-q", "factory/worker"]);
            run(repo, &["merge", "-q", "--no-ff", "epic/next", "-m", "merge successor only"]);
            let store = core.open_task_store().unwrap();
            task = store.get(&task.id).unwrap();
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
            store.update(&task).unwrap();
            run(repo, &["checkout", "-q", "epic/next"]);
            let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
                .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task.id], |row| row.get::<_, i64>(0)).unwrap();
            let before = dispatch_count();
            let carried = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
            assert_eq!(dispatch_count(), before);
            let carried = carried.unwrap().unwrap();
            assert_eq!(carried.dispatch_id, dispatch.id);
            assert_eq!(carried.verdict_id, approval.verdict_id);
            carried.validate_for_merge(&root, &task).unwrap();
            let repeated = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").unwrap().unwrap();
            assert_eq!(repeated.verdict_id, approval.verdict_id);
            assert_eq!(dispatch_count(), before);

            // The carried identity must also authorize publication and close.
            run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
            let landed = run(repo, &["rev-parse", "HEAD"]);
            carried.promote(&landed).unwrap();
            core.verify_premerge_promotion(&task, &dispatch, &approval.verdict_id, repo, "epic/next").unwrap();
            assert!(cycle::approved(&root, repo, &task, task.deliverables.factory_branch_anchor.as_deref().unwrap(), &landed).unwrap().is_some());
            if close_delivery {
                // Promotion alone missed the final close's ReviewedDelivery projection:
                // it must consume the derived proof while retaining the original verdict.
                let original_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
                let close = serde_json::from_value(serde_json::json!({
                    "id":task.id, "commit_receipt":landed, "supervisor_override":true,
                    "reason":"Reviewed carried merge; scoped proof deferred to fixture assembly",
                })).unwrap();
                let closed = runtime.block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(close)));
                assert_eq!(store.get(&task.id).unwrap().status, cas_types::TaskStatus::Closed, "{closed:?}");
                assert_eq!(dispatch_count(), before);
                assert_eq!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap().id, approval.verdict_id);
                assert_eq!(serde_json::to_value(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()).unwrap(), serde_json::to_value(original_verdict).unwrap());
                assert_eq!(serde_json::to_value(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().repository).unwrap(), serde_json::to_value(&dispatch.repository).unwrap());
                continue;
            }

            // A new commit in reviewed code still needs a real new review.
            run(repo, &["checkout", "-q", "factory/worker"]);
            let changed = commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source");
            task.deliverables.factory_branch_anchor = Some(changed);
            store.update(&task).unwrap();
            run(repo, &["checkout", "-q", "epic/next"]);
            let changed_review = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
            assert!(changed_review.is_err());
            let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_ne!(replacement.id, dispatch.id, "{changed_review:?}");
            let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
                "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0 AND instr(prompt, 'queued merge was dropped') > 0 AND instr(prompt, 'kind=\"merge_outcome\"') > 0",
                [&dispatch.id, &replacement.id], |row| row.get(0)).unwrap();
            assert_eq!(told, 1, "a replaced queued review drops its merge with one merge_outcome wake naming its successor");
            let approve_changed = serde_json::from_value(serde_json::json!({
                "task_id":task.id, "dispatch_id":replacement.id, "status":"approved",
                "summary":"Reviewed the changed source", "issues":"[]",
            })).unwrap();
            assert_ne!(runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(approve_changed))).unwrap().is_error, Some(true));
            // The original guard also holds a target edit in a reviewed file.
            // Resolving its actual merge conflict creates unreviewed content.
            commit_file(repo, "src/lib.rs", "target edit\nsecond\nthird\nfourth\nfifth\nlast\n", "target moved");
            run(repo, &["checkout", "-q", "factory/worker"]);
            let conflict = Command::new("git").current_dir(repo)
                .args(["merge", "--no-ff", "epic/next", "-m", "merge with resolution"]).output().unwrap();
            assert_eq!(conflict.status.code(), Some(1));
            std::fs::write(repo.join("src/lib.rs"), "resolved delivery\nsecond\nthird\nfourth\nfifth\nlast\n").unwrap();
            run(repo, &["add", "src/lib.rs"]);
            run(repo, &["commit", "-qm", "resolve reviewed content conflict"]);
            task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
            store.update(&task).unwrap();
            run(repo, &["checkout", "-q", "epic/next"]);
            assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").is_err());
            let resolved = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_ne!(resolved.id, replacement.id);
        }
    }

    #[test]
    fn clean_main_catch_up_keeps_approval() {
        check_main_catch_up("clean");
    }

    #[test]
    fn changed_or_conflicted_main_catch_up_requires_fresh_review() {
        for change in ["changed", "conflict", "disabled"] {
            check_main_catch_up(change);
        }
    }

    fn check_main_catch_up(change: &str) {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.useConfigOnly", "true"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
        commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
        commit_file(repo, "hub-web/dist/app.js", "base output\n", "base output");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
        let source = commit_file(repo, "hub-web/dist/app.js", "worker output\n", "worker output");
        run(repo, &["checkout", "-q", "main"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut task = Task::new("cas-d8cd5-merge-only".into(), "Merge-only re-park".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:reuse-fixture".into(), target_branch: "main".into(),
        });
        task.deliverables.factory_branch_anchor = Some(source.clone());
        let store = core.open_task_store().unwrap();
        store.add(&task).unwrap();
        let task_id = task.id.clone();
        let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task_id], |row| row.get::<_, i64>(0)).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let approve = |dispatch_id: &str, summary: &str| {
            let request = serde_json::from_value(serde_json::json!({
                "task_id": task_id, "dispatch_id": dispatch_id, "status": "approved",
                "summary": summary, "issues": "[]",
            })).unwrap();
            let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
            assert_ne!(response.is_error, Some(true), "{response:?}");
        };

        let prepare = |task: &Task| core.prepare_premerge_verification(task, repo, "factory/worker", "main");
        let held = prepare(&task).unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
            "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
            rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
        ).unwrap();
        cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        approve(&dispatch.id, "Supervisor reviewed the exact candidate");
        let approval = prepare(&task).unwrap().unwrap();
        assert_eq!(approval.dispatch_id, dispatch.id);

        commit_file(repo, "src/sibling.rs", "target work\n", "target moves");
        if change == "conflict" {
            commit_file(repo, "hub-web/dist/app.js", "main output\n", "main output");
        }
        run(repo, &["checkout", "-q", "factory/worker"]);
        if change == "conflict" {
            let merge = Command::new("git").current_dir(repo)
                .args(["merge", "--no-ff", "main", "-m", "merge main"]).output().unwrap();
            assert_eq!(merge.status.code(), Some(1));
            run(repo, &["checkout", "--theirs", "--", "hub-web/dist/app.js"]);
            run(repo, &["add", "hub-web/dist/app.js"]);
            run(repo, &["commit", "-qm", "resolve generated output conflict"]);
        } else {
            run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge main"]);
        }
        let tip = if change == "changed" {
            commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source")
        } else {
            commit_file(repo, "hub-web/dist/app.js", "rebuilt\n", "build(hub-web): regenerate dist")
        };
        let quality_rows = |check: &str| {
            cas_store::quality_events_for_task(&root, &task_id).unwrap().into_iter()
                .filter(|row| matches!(&row.payload, cas_store::QualityPayload::CheckRun { check_id, .. } if check_id == check))
                .collect::<Vec<_>>()
        };
        if change != "changed" {
            let reviewed = crate::qa_pass::source_patch_id(repo, &source, "main").unwrap();
            assert_eq!(crate::qa_pass::source_patch_id(repo, &tip, "main").as_deref(), Some(reviewed.as_str()));
        }
        if change == "disabled" {
            let path = root.join("config.toml");
            let config = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, format!("{config}carry_target_catch_up = false\n")).unwrap();
        }
        task = store.get(&task.id).unwrap();
        task.deliverables.factory_branch_anchor = Some(tip.clone());
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "main"]);
        let before = dispatch_count();
        let reviewed = prepare(&task);
        if change == "clean" {
            assert_eq!(dispatch_count(), before, "{reviewed:?}");
            let carried = reviewed.unwrap().unwrap();
            assert_eq!((carried.dispatch_id.as_str(), carried.verdict_id.as_str()), (dispatch.id.as_str(), approval.verdict_id.as_str()));
            assert_eq!(carried.candidate.source_sha, tip);
            carried.validate_for_merge(&root, &task).unwrap();
            assert_eq!(candidate_for_dispatch(&root, &dispatch).unwrap().unwrap().source_sha, tip);
            assert_eq!(prepare(&task).unwrap().unwrap().verdict_id, carried.verdict_id);
            assert_eq!(quality_rows("verifier_approval_inherited").len(), 1);

            run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
            carried.promote(&run(repo, &["rev-parse", "HEAD"])).unwrap();
            let landed = quality_rows("inherited_approval_merge").pop().unwrap();
            let red = commit_file(repo, "src/red.rs", "regression\n", "main regression");
            let record_failure = |id, hours| crate::quality_ledger::main_breakage_after_inheritance(
                &root, repo, &red, id, "https://github.test/runs/failure", landed.occurred_at + chrono::Duration::hours(hours),
            );
            record_failure(1, 1);
            record_failure(1, 1);
            record_failure(2, 25);
            assert_eq!(quality_rows("main_breakage_after_inherited_approval").len(), 1);
            return;
        }
        assert!(reviewed.is_err(), "{change}");
        assert_eq!(dispatch_count(), before + 1, "{change}: {reviewed:?}");
        assert_eq!(
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            cas_types::VerificationDispatchState::Invalidated,
        );
        assert!(quality_rows("verifier_approval_inherited").is_empty());
        let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(replacement.id, dispatch.id);
        // A supervisor verdict may end a running verifier only on a merge-only tip.
        assert!(!carryover::merges_target_only(&core, &task, &replacement));
        if change != "changed" { return; }
        approve(&replacement.id, "Reviewed the changed source");
        commit_file(repo, "src/other.rs", "more target work\n", "target moves again");
        run(repo, &["checkout", "-q", "factory/worker"]);
        run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge target again"]);
        task = store.get(&task.id).unwrap();
        task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "main"]);
        let merged = core.build_verification_candidate_for_batch(&task, repo, "factory/worker", "main").unwrap();
        let running = cas_store::create_verification_dispatch_reviewing_with_conn(
            &rusqlite::Connection::open(root.join("cas.db")).unwrap(), &task.id, "owner", "owner",
            &cycle::boundary(&root, &task, merged.proof.clone()).unwrap(), None,
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        assert!(carryover::merges_target_only(&core, &task, &running));
    }

    #[test]
    fn shared_upkeep_keeps_back_to_back_candidate_approvals_cas_e79d() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        let body = (0..24).map(|n| format!("section {n}\n")).collect::<String>();
        for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
            "cas-cli/src/builtins/reference-history.json"]
        {
            commit_file(repo, path, &body, "base upkeep");
        }
        let base = run(repo, &["rev-parse", "HEAD"]);
        for (branch, marker) in [("factory/a", 2), ("factory/b", 20)] {
            run(repo, &["checkout", "-q", "-b", branch, &base]);
            for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
                "cas-cli/src/builtins/reference-history.json"]
            {
                let edited = body.replace(&format!("section {marker}\n"),
                    &format!("section {marker}\nadded by {branch}\n"));
                commit_file(repo, path, &edited, "delivery upkeep");
            }
        }
        let first = parked_candidate(repo, "factory/a", &base);
        let second = parked_candidate(repo, "factory/b", &base);
        run(repo, &["checkout", "-q", "main"]);
        for candidate in [&first, &second] {
            let target = run(repo, &["rev-parse", "main"]);
            let tree = candidate.tree_on(&target).expect("unchanged reviewed doc hunks keep approval");
            run(repo, &["merge", "-q", "--no-ff", &candidate.source_branch, "-m", "land delivery"]);
            let landed = run(repo, &["rev-parse", "main"]);
            assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
            assert_eq!(candidate.verify_landing(&landed), Ok(()));
        }
        let overview = std::fs::read_to_string(repo.join("docs/PRODUCT_OVERVIEW.md")).unwrap();
        assert!(overview.contains("added by factory/a") && overview.contains("added by factory/b"));
    }

    #[test]
    fn overlapping_code_still_holds_candidate_cas_e79d() {
      for path in ["src/lib.rs", "docs/PRODUCT_OVERVIEW.md"] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        let base = commit_file(repo, path, "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/a"]);
        commit_file(repo, path, "delivered\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
        let candidate = parked_candidate(repo, "factory/a", &base);
        run(repo, &["checkout", "-q", "main"]);
        let target = commit_file(repo, path, "first\nsecond\nthird\nchanged\nfifth\nlast\n", "sibling edit");
        assert!(git(repo, &["merge-tree", "--write-tree", &target, &candidate.source_sha]).is_ok(),
            "the review guard must hold even a clean merge when reviewed context changed");
        assert!(candidate.tree_on(&target).is_err());
        assert_eq!(run(repo, &["rev-parse", "main"]), target);
      }
    }

    /// cas-bfa8: a train created on another machine exists only on origin
    /// until the first merge into it. Its first candidate must resolve.
    #[test]
    fn origin_only_train_resolves_on_the_first_candidate_cas_bfa8() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let seed = dir.path().join("seed");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "-q", "-b", "main"]);
        commit_file(&seed, "README.md", "base\n", "base");
        run(&seed, &["clone", "-q", "--bare", seed.to_str().unwrap(), origin.to_str().unwrap()]);
        run(&seed, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        // The other machine creates the train after this clone was made.
        run(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
        let train = commit_file(&seed, "train.md", "train\n", "train");
        run(&seed, &["push", "-q", "origin", "HEAD:refs/heads/epic/train"]);
        refresh_review_target(&repo, "epic/train").unwrap();
        assert_eq!(review_target(&repo, "epic/train").unwrap(), train);
        // A local train that diverged from origin is still refused.
        run(&repo, &["switch", "-q", "-c", "epic/train", "main"]);
        commit_file(&repo, "local.md", "local\n", "local");
        let refused = refresh_review_target(&repo, "epic/train").unwrap_err();
        assert!(refused.starts_with("TARGET_DIVERGED_FROM_ORIGIN"), "{refused}");
    }

    #[tokio::test]
    async fn premerge_rejection_round_policy_replays_cas_ed08() {
        replay_premerge_rejection(false).await;
    }

    #[tokio::test]
    async fn premerge_rejection_receipt_returns_from_blocked_cas_ed08() {
        replay_premerge_rejection(true).await;
    }

    async fn replay_premerge_rejection(transactional: bool) {
        use cas_types::VerificationIssue;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        // Replay the structured findings from ver-ca026909ea7b (cas-2f46)
        // and ver-22c4d2451b27 (cas-d740), independent of their summary prose.
        let simplicity: VerificationIssue = serde_json::from_value(serde_json::json!({
            "file": "scripts/ci-queue-flakes.py", "line": 320,
            "severity": "blocking", "category": "unnecessary_complexity", "impact": "correctness",
            "problem": "unused --expect", "triage": {"severity": "awkward", "reach": "secondary", "repro": "replayed on the delivery"}
        })).unwrap();
        let data_loss: VerificationIssue = serde_json::from_value(serde_json::json!({
            "file": "cas-cli/src/factory_review_scratch.rs", "line": 1221,
            "severity": "blocking", "category": "missing_validation", "impact": "safety",
            "problem": "citation protection bypass", "triage": {"severity": "data_loss", "reach": "secondary", "repro": "replayed on the delivery"}
        })).unwrap();
        env.set("CAS_FACTORY_SESSION", "ed08-fixture");
        let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
        worker.factory_session = Some("ed08-fixture".into());
        worker.pid = Some(std::process::id());
        core.open_agent_store().unwrap().register(&worker).unwrap();
        // cas-1909: a retired owner still bound to its task.
        let mut retired = cas_types::Agent::new_with_role("retired-id".into(), "retired-worker".into(), cas_types::AgentRole::Worker);
        retired.factory_session = Some("ed08-fixture".into());
        retired.status = cas_types::AgentStatus::Shutdown;
        core.open_agent_store().unwrap().register(&retired).unwrap();
        // cas-24ce: a running process with a late heartbeat, registered in its own factory session.
        let mut stale = cas_types::Agent::new_with_role("stale-id".into(), "stale-worker".into(), cas_types::AgentRole::Worker);
        stale.factory_session = Some("stale-fixture".into());
        stale.pid = Some(std::process::id());
        stale.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
        core.open_agent_store().unwrap().register(&stale).unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n").unwrap();
        // cas-1909: every blocking rejection returns to its owner for the one
        // repair round, behavioural findings and a dead owner included.
        let mut cases = vec![
            ("cas-2f46", vec![simplicity.clone()], true),
            ("cas-d740", vec![data_loss], true),
            ("dead_owner", vec![simplicity.clone()], true),
            ("stale_owner", vec![simplicity.clone()], true),
            ("empty", vec![], false),
            ("unavailable", vec![simplicity.clone()], false),
            ("blocked", vec![simplicity.clone()], false),
            // cas-fd7b: recorded failing tests with no class audit hold for the
            // supervisor even on an otherwise eligible finding.
            ("failing_tests", vec![simplicity.clone()], false),
        ];
        for category in ["documentation", "evidence"] {
            let mut issue = simplicity.clone();
            issue.category = category.into();
            issue.problem = "AC3 evidence is missing".into();
            cases.push((category, vec![issue], true));
        }
        if transactional { cases = vec![("transactional", vec![simplicity.clone()], true)]; }
        let mut expected_worker_prompts = std::collections::HashMap::<&str, usize>::new();
        for (name, issues, eligible) in cases {
            let owner_name = match name {
                "unavailable" => "absent", "dead_owner" => retired.name.as_str(), "stale_owner" => stale.name.as_str(), _ => worker.name.as_str(),
            };
            run(repo, &["checkout", "-q", "--detach", &source]);
            run(repo, &["update-ref", "refs/heads/factory/w", &source]);
            let mut task = Task::new(name.into(), "Review".into());
            task.assignee = Some(owner_name.into());
            task.origin_project = Some("fixture".into());
            task.status = if name == "blocked" { cas_types::TaskStatus::Blocked } else { cas_types::TaskStatus::AwaitingMerge };
            task.deliverables.factory_branch_anchor = Some(source.clone());
            task.deliverables.parked_branch = Some("factory/w".into());
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
                branch: "factory/w".into(), assignee: worker.name.clone(), base_sha: base.clone(),
            });
            if transactional {
                task.status = cas_types::TaskStatus::InProgress;
                task.pending_verification = true;
                task.deliverables.factory_branch_anchor = None;
                task.deliverables.work_target = task.deliverables.factory_branch_start.as_ref().map(|start| start.work_target.clone());
            }
            core.open_task_store().unwrap().add(&task).unwrap();
            let decide = |note: &str| core.cas_task_notes(rmcp::handler::server::wrapper::Parameters(
                crate::mcp::tools::TaskNotesRequest {
                    id: task.id.clone(), note_type: "decision".into(), note: note.into(), reason: None, supervisor_override: None,
                }
            ));
            // A ruling the reviewer already had does not amend anything afterwards.
            if name == "documentation" { decide("AC3 reads by its outcome").await.unwrap(); }
            if name == "failing_tests" {
                crate::mcp::tools::core::task::repair_class::record_failing_tests(&root, &task.id, &["ui::list::sorts".into()]);
            }
            let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
                context_digest(&root, &task).unwrap(), None).unwrap();
            let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
            let dispatch = if transactional {
                let cas_types::ClaimResult::Success(lease) = core.open_agent_store().unwrap()
                    .try_claim(&task.id, &worker.id, 600, Some(&owner.id)).unwrap() else { panic!("fixture lease"); };
                let input = cas_types::WorkerCompletionReceiptInput {
                    task_id: task.id.clone(), worker_agent_id: worker.id.clone(), repo_selector: "project:fixture".into(),
                    source_branch: "factory/w".into(), commit_sha: source.clone(), merge_base_sha: base.clone(),
                    target_branch: "main".into(), target_sha: base.clone(), proof_reference: "fixture-proof".into(),
                    scope_summary: "bounded repair".into(), artifact_path: None,
                };
                let receipt = cas_store::build_worker_completion_receipt(&input, &worker.name, chrono::Utc::now());
                cas_store::create_worker_delivery_with_dispatch_for_lease_at_repository(&root, &receipt,
                    cas_types::WorkerDeliveryState::AwaitingVerification, &worker.id, lease.epoch, &owner.id,
                    deadline, &candidate.proof).unwrap().1
            } else {
                cas_store::create_verification_dispatch_bound(&root, &task.id, &worker.id, &owner.id,
                    &cas_types::VerificationProofBoundary::task_at(candidate.proof), deadline, false).unwrap()
            };
            let mut verdict = Verification::new(format!("ver-{name}"), task.id.clone());
            verdict.status = VerificationStatus::Rejected;
            verdict.provenance = VerificationProvenance::SupervisorDirect;
            verdict.agent_id = Some(owner.id.clone());
            verdict.issuer_agent_id = Some(owner.id.clone());
            verdict.dispatch_id = Some(dispatch.id.clone());
            verdict.issues = issues.clone();
            core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(crate::mcp::tools::VerificationAddRequest {
                task_id: task.id.clone(), status: "rejected".into(), summary: "Review findings".into(),
                confidence: Some(1.0), issues: Some(serde_json::to_string(&issues).unwrap()),
                files_reviewed: Some("work.txt".into()), duration_ms: None,
                verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
            })).await.unwrap();
            for _ in 0..2 {
                assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_none());
                core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
            }
            let mut current = core.open_task_store().unwrap().get(&task.id).unwrap();
            assert_eq!(current.status, if eligible { cas_types::TaskStatus::Open } else { task.status }, "{name}");
            assert_eq!(current.assignee, task.assignee);
            let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(200).unwrap();
            let worker_prompts: Vec<_> = prompts.iter().filter(|p| p.target == owner_name).collect();
            // Each eligible dispatch adds exactly one worker prompt, even on replay.
            let expected = expected_worker_prompts.entry(owner_name).or_default();
            *expected += usize::from(eligible);
            assert_eq!(worker_prompts.len(), *expected, "{name}");
            // A dead owner is relaunched once, so the prompt has a worker to reach;
            // a running one is woken in its own session and never recycled.
            let session = if name == "stale_owner" { "stale-fixture" } else { "ed08-fixture" };
            let relaunch_pending = crate::store::open_spawn_queue_store(&root).unwrap()
                .has_pending_spawn(owner_name, Some(session)).unwrap();
            assert_eq!(relaunch_pending, name == "dead_owner", "{name}");
            if name == "stale_owner" {
                assert!(worker_prompts.iter().all(|p| p.factory_session.as_deref() == Some(session)), "{worker_prompts:?}");
            }
            if eligible {
                assert!(worker_prompts.iter().any(|p| p.prompt.contains(&serde_json::to_string(&issues).unwrap())), "{name}");
                let receipt = serde_json::to_value(&current.deliverables).unwrap();
                assert_eq!(receipt["premerge_repair"]["dispatch_id"], dispatch.id);
                assert_eq!(receipt["premerge_repair"]["rejected_anchor"], source);
                if transactional {
                    let (_, delivery) = cas_store::get_latest_worker_delivery(&root, &task.id).unwrap().unwrap();
                    assert_eq!(delivery.state, cas_types::WorkerDeliveryState::ChangesRequested);
                    assert!(!current.pending_verification);
                    assert!(crate::store::open_supervisor_queue_store(&root).unwrap().poll(&owner.id, 20).unwrap().is_empty());
                    continue;
                }
                // Restart reads the portable receipt. A re-park of identical
                // source must not mint another review, even after invalidation.
                current.status = task.status;
                current.deliverables.factory_branch_anchor = Some(source.clone());
                current.deliverables.parked_branch = Some("factory/w".into());
                core.open_task_store().unwrap().update(&current).unwrap();
                let restarted = CasCore::with_daemon(root.clone(), None, None);
                let refused = restarted.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit");
                // Even an old merge caller snapshot cannot discard the persisted guard.
                let stale = restarted.prepare_premerge_verification(&task, repo, "factory/w", "main").unwrap_err();
                assert_eq!(stale.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit");
                assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
                if matches!(name, "documentation" | "evidence") {
                    // cas-e54c: the unchanged tip reopens only for a live supervisor's decision
                    // made on amended criteria. Naming the rejected review is not enough.
                    let refuses = |current: &Task, step: &str| {
                        let refused = restarted.prepare_premerge_verification(current, repo, "factory/w", "main").unwrap_err();
                        assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit", "{name} {step}");
                        let minted = cas_store::create_verification_dispatch(&root, &task.id, &worker.id, &owner.id,
                            chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap_err();
                        assert!(matches!(minted, cas_store::StoreError::PremergeRepairRequiresNewCommit { .. }), "{name} {step}: {minted:?}");
                    };
                    decide(&format!("AC3 requirements unchanged, review {} stands", dispatch.id)).await.unwrap();
                    refuses(&current, "restated");
                    // Amending the criteria alone, with no ruling made on them, changes nothing.
                    let original = std::mem::replace(&mut current.acceptance_criteria, "AC3 reads by its outcome".into());
                    core.open_task_store().unwrap().update(&current).unwrap();
                    refuses(&current, "unattested");
                    decide("AC3 amended to read by its outcome").await.unwrap();
                    // Restoring the rejected criteria withdraws the amendment the ruling covered.
                    let amended = std::mem::replace(&mut current.acceptance_criteria, original);
                    core.open_task_store().unwrap().update(&current).unwrap();
                    refuses(&current, "restored");
                    current.acceptance_criteria = amended;
                    core.open_task_store().unwrap().update(&current).unwrap();
                    let held = core.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                    assert_ne!(held.data.as_ref().map(|data| &data["reason"]), Some(&serde_json::json!("premerge_repair_requires_new_commit")), "{name}");
                    let reviewed = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                    assert_ne!(reviewed.id, dispatch.id, "{name}");
                }
                if name != "cas-2f46" { continue; }
                // A corrected delivery in this repair cycle gets review, but
                // another rejection consumes no new automatic repair budget.
                let next = {
                    let corrected = commit_file(repo, "work.txt", "corrected\n", "apply findings");
                    run(repo, &["update-ref", "refs/heads/factory/w", &corrected]);
                    current.deliverables.factory_branch_anchor = Some(corrected);
                    core.open_task_store().unwrap().update(&current).unwrap();
                    let held = core.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                    assert_ne!(held.data.as_ref().map(|data| &data["reason"]), Some(&serde_json::json!("premerge_repair_requires_new_commit")));
                    let next = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                    assert_ne!(next.id, dispatch.id);
                    next
                };
                verdict.id.push_str("-next");
                verdict.dispatch_id = Some(next.id.clone());
                record_supervisor_rejection(&root, &verdict, &next);
                assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_some());
                assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, task.status);
                let after = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(200).unwrap();
                assert_eq!(after.iter().filter(|p| p.target == owner_name).count(), worker_prompts.len());
            }
            let notices = crate::store::open_supervisor_queue_store(&root).unwrap().poll(&owner.id, 20).unwrap();
            assert_eq!(notices.len(), 1, "{name}");
            let payload: serde_json::Value = serde_json::from_str(&notices[0].payload).unwrap();
            assert_eq!(payload["context"]["rejection_action"], "hold_escalate", "{name}");
            assert_eq!(notices[0].payload.contains("CLASS_AUDIT_REQUIRED"), name == "failing_tests", "{name}");
        }
    }

    #[tokio::test]
    async fn premerge_repair_rejects_retired_receipts_cas_ed08() {
        use cas_types::{Agent, AgentRole, ClaimResult, TaskStatus, WorkTarget, Worktree, WorkerDeliveryState};
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n[qa]\nevidence_gate=false\n").unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let worker = Agent::new_with_role("worker-id".into(), "w".into(), AgentRole::Worker);
        let owner = Agent::new_with_role("owner-id".into(), "owner".into(), AgentRole::Supervisor);
        let agents = core.open_agent_store().unwrap();
        agents.register(&worker).unwrap(); agents.register(&owner).unwrap();
        core.set_agent_id_for_testing(worker.id.clone());
        let worktree = Worktree::new(Worktree::generate_id(), "factory/w".into(), "main".into(), repo.into());
        core.open_worktree_store().unwrap().add(&worktree).unwrap();
        let mut task = Task::new("cas-ed08-receipt".into(), "Correct the returned delivery".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        task.origin_project = Some("fixture".into());
        task.worktree_id = Some(worktree.id);
        task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
        task.deliverables.delivery_cycle = 1;
        task.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
            dispatch_id: "declined-dispatch".into(), rejected_anchor: source.clone(),
            repair_cycle: task.deliverables.delivery_cycle, acceptance: None,
        });
        let tasks = core.open_task_store().unwrap();
        tasks.add(&task).unwrap();
        let ClaimResult::Success(lease) = agents.try_claim(&task.id, &worker.id, 600, Some(&owner.id)).unwrap()
            else { panic!("fixture lease"); };
        let input = cas_types::WorkerCompletionReceiptInput {
            task_id: task.id.clone(), worker_agent_id: worker.id.clone(), repo_selector: "project:fixture".into(),
            source_branch: "factory/w".into(), commit_sha: source.clone(), merge_base_sha: base.clone(),
            target_branch: "main".into(), target_sha: base, proof_reference: "fixture-proof".into(),
            scope_summary: "bounded repair".into(), artifact_path: None,
        };
        let receipt_task_id = task.id.clone();
        let assert_no_intent = || {
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            for table in ["worker_completion_receipts", "worker_delivery_transactions", "worker_delivery_events", "verification_dispatches"] {
                let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap();
                assert_eq!(count, 0, "{table}");
            }
            assert_eq!(agents.get_lease(&receipt_task_id).unwrap().unwrap().epoch, lease.epoch);
        };
        assert_no_intent();
        // The common mint also fails closed without a provable source.
        assert!(cas_store::create_verification_dispatch(&root, &task.id, &worker.id, &owner.id,
            chrono::Utc::now() + chrono::Duration::minutes(10)).is_err());
        assert_no_intent();
        let corrected = commit_file(repo, "work.txt", "corrected\n", "apply findings");
        task = tasks.get(&task.id).unwrap();
        task.deliverables.factory_branch_anchor = Some(corrected.clone());
        tasks.update(&task).unwrap();
        let candidate = core.build_completion_candidate(&task, repo, "factory/w", "main").unwrap();
        let old_receipt = cas_store::build_worker_completion_receipt_in_cycle(&input, &worker.name,
            chrono::Utc::now(), task.deliverables.delivery_cycle);
        // An advanced task anchor or synthetic candidate head cannot launder
        // the rejected source inside an immutable completion receipt.
        for constructor in 0..3 {
            let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
            let result = match constructor {
                0 => cas_store::create_worker_delivery_with_dispatch(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                    &worker.id, &owner.id, deadline),
                1 => cas_store::create_worker_delivery_with_dispatch_for_lease(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                    &worker.id, lease.epoch, &owner.id, deadline),
                _ => cas_store::create_worker_delivery_with_dispatch_for_lease_at_repository(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                    &worker.id, lease.epoch, &owner.id, deadline, &candidate.proof),
            };
            assert!(result.is_err(), "constructor {constructor} accepted unchanged receipt");
            assert_no_intent();
        }
    }

    #[tokio::test]
    async fn premerge_rejection_notice_carries_findings_cas_381f() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        let task = Task::new("cas-381f-fixture".into(), "Review".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch(&root, &task.id, "worker", &owner.id,
            chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap();
        let mut verdict = cas_types::Verification::new("verdict".into(), task.id.clone());
        verdict.status = VerificationStatus::Rejected;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.summary = "REJECTED: candidate loses the operator draft".into();
        verdict.dispatch_id = Some(dispatch.id.clone());
        record_supervisor_rejection(&root, &verdict, &dispatch);
        assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_none());
        core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].prompt.contains(&verdict.summary), "supervisor needs the actual findings: {:?}", prompts[0]);
    }

    /// cas-7a05 replays cas-2ec7 (Nov 30): one tip approved twice woke the
    /// supervisor twice. One wake per approved (task, tip, target).
    #[tokio::test]
    async fn repeat_approval_of_one_candidate_wakes_once_cas_7a05() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n").unwrap();
        let mut task = Task::new("cas-2ec7".into(), "Review".into());
        task.origin_project = Some("fixture".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.parked_branch = Some("factory/w".into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "factory/w".into(), assignee: "worker".into(), base_sha: base,
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        // Same candidate twice, then the target moves: a new candidate wakes.
        for (round, (move_target, wakes)) in [(false, 1), (false, 1), (true, 2)].into_iter().enumerate() {
            if move_target {
                run(repo, &["checkout", "-q", "main"]);
                commit_file(repo, "other.txt", "moved\n", "target moved");
                run(repo, &["checkout", "-q", "factory/w"]);
            }
            let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
                context_digest(&root, &task).unwrap(), None).unwrap();
            let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "worker", &owner.id,
                &cas_types::VerificationProofBoundary::task_at(candidate.proof),
                chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            let mut verdict = Verification::new(format!("ver-{round}"), task.id.clone());
            verdict.status = VerificationStatus::Approved;
            verdict.provenance = VerificationProvenance::SupervisorDirect;
            verdict.agent_id = Some(owner.id.clone());
            verdict.issuer_agent_id = Some(owner.id.clone());
            verdict.dispatch_id = Some(dispatch.id.clone());
            record_supervisor_rejection(&root, &verdict, &dispatch);
            core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
            let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
            assert_eq!(prompts.iter().filter(|p| p.target == owner.name).count(), wakes, "round {round}");
        }
    }

    fn record_supervisor_rejection(root: &Path, verdict: &Verification, dispatch: &VerificationDispatch) {
        let mut connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let transaction = connection.transaction().unwrap();
        cas_store::add_verification_with_conn(&transaction, verdict).unwrap();
        assert!(cas_store::resolve_verification_dispatch_with_conn(
            &transaction, &dispatch.id, &dispatch.owner_agent_id, None, true,
        ).unwrap().is_some());
        transaction.commit().unwrap();
    }

    #[test]
    fn landing_verifies_past_a_regenerated_artifact_commit_cas_7a8f() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        let target = commit_file(repo, "README.md", "base\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "cas-cli/src/builtins/skills/s.md", "new\n", "delivery");
        run(repo, &["checkout", "-q", "main"]);
        run(repo, &["merge", "-q", "--no-ff", "-m", "merge delivery", "factory/w"]);
        let regenerated = commit_file(
            repo,
            "cas-cli/src/builtins/reference-history.json",
            "{}\n",
            "build(builtins): regenerate reference-history from merged history",
        );
        let tree = run(repo, &["rev-parse", &format!("{source}^{{tree}}")]);
        let candidate = Candidate {
            cas_root: repo.to_path_buf(),
            task_id: "cas-7a8f".into(),
            repository: repo.to_path_buf(),
            source_branch: "factory/w".into(),
            source_sha: source,
            target_branch: "main".into(),
            target_sha: target,
            tree,
            context_digest: String::new(),
            proof: RepositoryProofBoundary {
                peer_premerge: None,
                repository_root: String::new(),
                worktree_root: String::new(),
                head_commit: String::new(),
                state_digest: String::new(),
                target_branch: None,
                anchor_commits: Vec::new(),
            },
            preparation_ms: 0,
            inherited_supervisor_call: None,
        };
        assert_eq!(candidate.verify_landing(&regenerated), Ok(()));

        // Adversarial probe: an ordinary commit on top is still later target
        // progress, never a landing of this delivery.
        let later = commit_file(repo, "README.md", "edited\n", "unrelated");
        assert_eq!(
            candidate.verify_landing(&later),
            Err("this is subsequent target progress, not the delivery landing".to_string())
        );
    }
    /// cas-2c75: a merge retried after its target moved builds against the new
    /// target tip; it never joins a build still running for the old one.
    #[test]
    fn candidate_for_a_moved_target_does_not_join_the_stale_build_cas_2c75() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let target = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        run(repo, &["checkout", "-q", "main"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut task = Task::new("cas-2c75".into(), "Moved target".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        core.open_task_store().unwrap().add(&task).unwrap();
        let digest = context_digest(&root, &task).unwrap();
        let stale = root.join("verification-candidates").join(bound_candidate_key(&task.id,
            &repo.canonicalize().unwrap(), "factory/w", &source, "main", &target, &digest, None).unwrap());
        // The build for the old target waits on its candidate lock.
        let held = crate::worktree::target_lock::lock_delivery_target(
            &root, repo, &format!("candidate:{}", stale.display()),
        ).unwrap();
        let first = {
            let (core, task, repo, digest) = (core.clone(), task.clone(), repo.to_path_buf(), digest.clone());
            std::thread::spawn(move || core.build_verification_candidate(&task, &repo, "factory/w", "main", digest, None))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while candidate_preparations().lock().unwrap().is_empty() {
            assert!(std::time::Instant::now() < deadline, "the first build never started");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let moved = commit_file(repo, "README.md", "moved\n", "target moves");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(held);
        });
        let candidate = core.build_verification_candidate(&task, repo, "factory/w", "main", digest, None);
        release.join().unwrap();
        let _ = first.join().unwrap();
        assert_eq!(candidate.unwrap().target_sha, moved, "the retry joined the stale-target build");
    }

    struct ApprovedTrainDelivery {
        _env: crate::test_support::TestEnvGuard,
        dir: tempfile::TempDir,
        root: PathBuf,
        core: CasCore,
        task: Task,
        source: String,
        candidate: Candidate,
        dispatch: VerificationDispatch,
    }

    fn train_readme(heading: &str, body: &str) -> String {
        format!("{heading}\n{}{body}\n{}footer\n", "filler\n".repeat(8), "filler\n".repeat(8))
    }

    struct BatchDelivery {
        _env: crate::test_support::TestEnvGuard,
        dir: tempfile::TempDir,
        root: PathBuf,
        core: CasCore,
        task: Task,
        source: String,
        target: String,
    }

    /// An awaiting-merge delivery whose standard review is required in batch mode.
    fn batch_delivery(id: &str) -> BatchDelivery {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let target = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        run(repo, &["checkout", "-q", "main"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\nvisual_gate='delivery'\n[verification]\nenabled=true\n").unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("candidate-owner".into());
        core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
            "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        )).unwrap();
        let mut task = Task::new(id.into(), "Slow immutable candidate".into());
        task.origin_project = Some("fixture".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "factory/w".into(), assignee: "worker".into(), base_sha: target.clone(),
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        BatchDelivery { _env: env, dir, root, core, task, source, target }
    }

    fn approved_train_delivery(target: &str) -> ApprovedTrainDelivery {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", target]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[verification]\nenabled = true\n").unwrap();
        commit_file(repo, "README.md", &train_readme("heading", "base"), "base");
        let lane = root.join("worktrees/worker");
        run(repo, &["worktree", "add", "-q", "-b", "factory/worker", lane.to_str().unwrap()]);
        let source = commit_file(&lane, "README.md", &train_readme("heading", "delivery"), "delivery");
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        let mut task = Task::new("cas-f638".into(), "Approved delivery".into());
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.parked_branch = Some("factory/worker".into());
        let mut epic = Task::new("cas-f638-epic".into(), "Train".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some(target.into());
        let tasks = core.open_task_store().unwrap();
        tasks.add(&epic).unwrap();
        tasks.add(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id.clone(),
            cas_types::DependencyType::ParentChild)).unwrap();
        core.open_worktree_store().unwrap().add(&cas_types::Worktree::new("factory/worker".into(),
            "factory/worker".into(), target.into(), lane)).unwrap();
        let candidate = core.build_verification_candidate_sync(&task, repo, "factory/worker", target,
            context_digest(&root, &task).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let mut verdict = Verification::new("ver-approved".into(), task.id.clone());
        verdict.status = VerificationStatus::Approved;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id.clone());
        record_supervisor_rejection(&root, &verdict, &dispatch);
        ApprovedTrainDelivery { _env: env, dir, root, core, task, source, candidate, dispatch }
    }

    #[test]
    fn approved_delivery_carries_only_across_disjoint_main_commits_cas_4045() {
        // cas-9888: a target edit far from the delivered lines carries the approval
        // even in the delivered file; an edit inside the delivered patch's
        // three-line context needs a fresh review.
        for (edit, overlap) in [("sibling", false), ("far", false), ("near", true)] {
            let ApprovedTrainDelivery { _env, dir, root, core, task, source, candidate, dispatch } =
                approved_train_delivery("main");
            let parent = core.open_task_store().unwrap().get_parent_epic(&task.id).unwrap();
            review_scope::inputs(&core, &task, parent.as_ref(), &dispatch).unwrap();
            let repo = dir.path();
            let moved = match edit {
                "sibling" => commit_file(repo, "sibling.txt", "unrelated\n", "land sibling delivery"),
                "far" => commit_file(repo, "README.md", &train_readme("new heading", "base"), "edit far from the delivery"),
                _ => commit_file(repo, "README.md", &train_readme("heading", "base")
                    .replacen("base\nfiller\nfiller\nfiller\n", "base\nfiller\nfiller\nedited\n", 1), "edit beside the delivery"),
            };
            let tree = run(repo, &["merge-tree", "--write-tree", &moved, &source]);
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let result = runtime.block_on(core.worktree_merge("factory/worker", false, Some(&task.id),
                true, Some(false), false, None));
            let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            let audit = candidate.directory().unwrap().join(format!("advance-{moved}.json"));
            if overlap {
                assert!(result.is_err(), "edit={edit}: {result:?}");
                assert_ne!(latest.id, dispatch.id);
                assert_eq!(run(repo, &["rev-parse", "main"]), moved);
                assert!(!audit.exists());
                let fresh = original_candidate_for_dispatch(&root, &latest).unwrap().unwrap();
                assert_eq!(fresh.target_sha, moved);
                let mut repaired = task.clone();
                repaired.notes.push_str(cas_store::REQUEST_CHANGES_AUDIT_PREFIX);
                let review = review_scope::inputs(&core, &repaired, parent.as_ref(), &latest).unwrap();
                assert_eq!(review["mode"], "full");
            } else {
                let result = result.unwrap();
                assert_ne!(result.is_error, Some(true), "{result:?}");
                assert_eq!(latest.id, dispatch.id);
                assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
                run(repo, &["merge-base", "--is-ancestor", &source, "main"]);
                let receipt: TargetAdvance = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
                assert_eq!(receipt.dispatch_id, dispatch.id);
                assert_eq!(receipt.reviewed_candidate_sha, candidate.proof.head_commit);
                assert_ne!(receipt.rebuilt_candidate_sha, receipt.reviewed_candidate_sha);
                assert_eq!(run(repo, &["show", "-s", "--format=%T %P", &receipt.rebuilt_candidate_sha]),
                    format!("{tree} {moved} {source}"));
            }
        }
    }

    #[test]
    fn approved_merge_continues_when_candidate_preparation_finishes_cas_f638() {
        use std::time::Duration;
        let ApprovedTrainDelivery { _env, dir, root, core, task, source, candidate, dispatch } = approved_train_delivery("epic/train");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let (notice_core, notice_task) = (core.clone(), task.clone());
        let CandidatePreparation::Pending(Some(job)) = bounded_candidate_preparation(
            "cas-f638".into(), Duration::ZERO,
            move || { let _ = gate.recv(); Ok(candidate) },
            move |result| candidate_preparation_notice(&notice_core, &notice_task,
                "factory/worker", "cas-f638", result),
        ) else { panic!("expected the merge to hold on a background build") };
        release.send(()).unwrap();
        job.join().unwrap();
        assert!(Command::new("git").current_dir(dir.path())
            .args(["merge-base", "--is-ancestor", &source, "epic/train"])
            .status().unwrap().success(), "the approved delivery did not land");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
            dispatch.id, "the approved candidate started another review");
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        assert!(!rows.iter().any(|row| row.summary.as_deref() == Some("premerge_candidate_ready")),
            "the supervisor was asked to retry: {rows:?}");
    }

    /// Dec 4, 11:31 PM ET: an approval that completed on prowl died on G-177 and
    /// the crown holder was never asked. A supervisor without the crown asks the
    /// holder once per dispatch and never attempts the merge.
    #[test]
    fn approved_default_branch_delivery_asks_the_crown_holder_cas_fc18() {
        use crate::cloud::crown::{Supervisor, test_cloud};
        // `..` would drop the fixture's temp dir, and its `.cas`, on this line.
        let ApprovedTrainDelivery { _env, dir: _dir, root, core, task, dispatch, .. } = approved_train_delivery("main");
        let mut config = std::fs::read_to_string(root.join("config.toml")).unwrap();
        config.push_str("[project]\ncanonical_id='fixture'\n");
        std::fs::write(root.join("config.toml"), config).unwrap();
        crate::cloud::CloudConfig { endpoint: "http://127.0.0.1:9".into(), token: Some("token".into()), ..Default::default() }
            .save_to_cas_dir(&root).unwrap();
        test_cloud::occupy(&root, Supervisor { agent_id: "holder".into(), name: "soundwave".into(), machine: "soundwave".into() });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for _ in 0..2 {
            runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        }
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let asked: Vec<String> = conn.prepare("SELECT json_extract(payload,'$.dedupe_key') FROM peer_message_outbox
            WHERE json_extract(payload,'$.recipient_agent_id')='holder'").unwrap()
            .query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(asked, [format!("merge-ready:{}:{}", task.id, dispatch.id)]);
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        assert!(!format!("{rows:?}").contains("G-177"), "the peer attempted the crown holder's merge: {rows:?}");
    }

    #[test]
    fn landed_approved_delivery_closes_without_another_review_cas_f638() {
        let ApprovedTrainDelivery { _env, dir, root, core, task, dispatch, .. } = approved_train_delivery("epic/train");
        let repo = dir.path();
        commit_file(repo, "README.md", &train_readme("new heading", "base"), "target edits a delivered file");
        run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge pull request"]);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let reconciled = runtime.block_on(core.worktree_merge("factory/worker", false, Some(&task.id),
            false, Some(false), false, None)).unwrap();
        assert_ne!(reconciled.is_error, Some(true), "{reconciled:?}");
        let close = serde_json::from_value(serde_json::json!({"id": task.id,
            "reason": "Landed through the merge queue on its approved tip"})).unwrap();
        let closed = runtime.block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(close)));
        assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status,
            cas_types::TaskStatus::Closed, "{closed:?}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
            dispatch.id, "the landed delivery started another review");
    }

    /// GH #2106: a retry after a failed candidate preparation builds again and
    /// fails again, but its notice reused the first failure's key, so the queue
    /// dropped it and the retry's "continues in the background" never resolved.
    #[test]
    fn each_failed_candidate_retry_reports_its_failure_gh2106() {
        use std::sync::mpsc;
        use std::time::Duration;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("candidate-owner".into());
        core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
            "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        )).unwrap();
        let mut task = Task::new("cas-c998".into(), "Failing candidate".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        core.open_task_store().unwrap().add(&task).unwrap();
        // The retry resolves the same source, target and context: one build key.
        let key = format!("failing-candidate:{}", root.display());
        for _ in 0..2 {
            let (release, gate) = mpsc::channel::<()>();
            let (notice_core, notice_task, notice_key) = (core.clone(), task.clone(), key.clone());
            let preparation = bounded_candidate_preparation(key.clone(), Duration::ZERO,
                move || { let _ = gate.recv(); Err(fail("reference-history exited 128")) },
                move |result| candidate_preparation_notice(&notice_core, &notice_task,
                    "factory/w", &notice_key, result),
            );
            let CandidatePreparation::Pending(Some(job)) = preparation else {
                panic!("expected the merge to hold on a background build");
            };
            release.send(()).unwrap();
            job.join().unwrap();
        }
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        let failed = rows.iter().filter(|row|
            row.summary.as_deref() == Some("premerge_candidate_failed")).count();
        assert_eq!(failed, 2, "each failed attempt reports its own failure");
    }

    #[test]
    fn slow_candidate_build_returns_hold_and_reuses_cache_cas_352b() {
        use std::sync::mpsc;
        use std::time::Duration;
        let BatchDelivery { _env, dir, root, core, task, source, target } = batch_delivery("cas-352b");
        let repo = dir.path();
        let digest = context_digest(&root, &task).unwrap();
        let key = bound_candidate_key(&task.id, &repo.canonicalize().unwrap(),
            "factory/w", &source, "main", &target, &digest, None).unwrap();
        let directory = root.join("verification-candidates").join(key);
        // Hold the actual immutable-candidate lock, not the provider-launch seam.
        let held = crate::worktree::target_lock::lock_delivery_target(
            &root, repo, &format!("candidate:{}", directory.display()),
        ).unwrap();
        let flight = format!("slow-candidate:{}", root.display());
        let worker = core.clone();
        let build_task = task.clone();
        let build_repo = repo.to_path_buf();
        let build_digest = digest.clone();
        let notice_core = core.clone();
        let notice_task = task.clone();
        let notice_key = flight.clone();
        let request_key = flight.clone();
        let (returned_tx, returned_rx) = mpsc::channel();
        let request = std::thread::spawn(move || {
            let result = bounded_candidate_preparation(request_key, Duration::ZERO,
                move || worker.build_verification_candidate_sync(&build_task, &build_repo,
                    "factory/w", "main", build_digest, None),
                move |result| candidate_preparation_notice(&notice_core, &notice_task,
                    "factory/w", &notice_key, result),
            );
            returned_tx.send(result).unwrap();
        });
        let early = returned_rx.recv_timeout(Duration::from_secs(5));
        let coalesced = if matches!(&early, Ok(CandidatePreparation::Pending(_))) {
            matches!(bounded_candidate_preparation(flight, Duration::ZERO,
                || panic!("duplicate candidate build"), |_| panic!("duplicate ready notice")),
                CandidatePreparation::Pending(None))
        } else { false };
        drop(held);
        request.join().unwrap();
        let job = match early.expect("the response must return while candidate preparation is locked") {
            CandidatePreparation::Pending(Some(job)) => job,
            _ => panic!("expected a background candidate build"),
        };
        job.join().unwrap();
        assert!(coalesced);
        assert!(directory.join("candidate.json").exists());
        let candidate = core.build_verification_candidate(&task, repo,
            "factory/w", "main", digest, None).unwrap();
        assert_eq!(candidate.source_sha, source);
        assert_eq!(candidate.target_sha, target);
        assert_eq!(run(repo, &["rev-parse", "main"]), target);
        assert_eq!(run(repo, &["rev-parse", "factory/w"]), source);
        // Standard code in batch mode must get its review before publication, and
        // the finished background build dispatches it with no supervisor retry.
        assert_eq!(review_tier::tier_for_delivery(&task, repo).unwrap().tier,
            review_tier::VerificationTier::Standard);
        assert!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some());
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        assert!(!rows.iter().any(|row| row.summary.as_deref() == Some("premerge_candidate_failed")), "{rows:?}");
    }

    #[test]
    fn walk_pinned_at_another_tasks_candidate_commit_resolves_without_candidate_cas_8d357() {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-8d35");
        let repo = dir.path();
        let digest = context_digest(&root, &task).unwrap();
        let candidate = core.build_verification_candidate_sync(
            &task, repo, "factory/w", "main", digest, None,
        ).unwrap();
        let mut walk = Task::new("cas-8d36".into(), "Batch QA walk".into());
        walk.execution_note = Some("no-code".into());
        walk.status = cas_types::TaskStatus::InProgress;
        core.open_task_store().unwrap().add(&walk).unwrap();
        let code = Task::new("cas-8d37".into(), "Code delivery".into());
        core.open_task_store().unwrap().add(&code).unwrap();
        let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
        let pinned = repository_proof::pin_repository_proof_to_head(&candidate.proof).unwrap();
        let walk_dispatch = cas_store::create_verification_dispatch_bound(
            &root, &walk.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(pinned.clone()), deadline, false,
        ).unwrap();
        let code_dispatch = cas_store::create_verification_dispatch_bound(
            &root, &code.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(pinned), deadline, false,
        ).unwrap();

        assert_eq!(candidate_for_dispatch(&root, &walk_dispatch), Ok(None));
        assert!(candidate_for_dispatch(&root, &code_dispatch).is_err());
        core.verify_premerge_promotion(&walk, &walk_dispatch, "ver-walk", repo, "main").unwrap();
        let review = review_scope::inputs(&core, &walk, None, &walk_dispatch).unwrap();
        assert_eq!(review["mode"], "full");

        let agents = core.open_agent_store().unwrap();
        let mut owner = agents.get("candidate-owner").unwrap();
        owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        agents.update(&owner).unwrap();
        let owner = agents.get("candidate-owner").unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute("UPDATE verification_dispatches SET deadline_at=?2 WHERE id=?1",
            rusqlite::params![walk_dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()]).unwrap();
        cas_store::timeout_verification_dispatch(&root, &walk.id, chrono::Utc::now()).unwrap().unwrap();
        let reissued = cas_store::recover_expired_dead_verifier_dispatch(
            &root, &walk_dispatch.id, &owner, None, chrono::Utc::now(),
        ).unwrap();
        assert_eq!(reissued.state, cas_types::VerificationDispatchState::Pending);
        let replacement = cas_store::claim_verification_dispatch_bound(
            &root, &walk_dispatch.id, "candidate-owner", "replacement-verifier", "replacement-capability",
        ).unwrap();
        assert_eq!(replacement.repository, walk_dispatch.repository);
        automatic::prompt(&core, &walk, &replacement).unwrap();
        let mut verdict = cas_types::Verification::approved("ver-replacement".into(), walk.id.clone(), "Walk evidence verified".into());
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("candidate-owner".into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(replacement.id.clone());
        use cas_store::VerificationStore;
        cas_store::SqliteVerificationStore::open(&root).unwrap().add(&verdict).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&conn, &replacement.id, "candidate-owner", None, true).unwrap();
        assert_eq!(cas_store::get_verification_dispatch(&root, &replacement.id).unwrap().state,
            cas_types::VerificationDispatchState::Resolved);

        let own = cas_store::create_verification_dispatch_bound(
            &root, &task.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()), deadline, false,
        ).unwrap();
        assert_eq!(candidate_for_dispatch(&root, &own).unwrap().unwrap().task_id, task.id);
        let mut forged = own.clone();
        forged.repository.as_mut().unwrap().state_digest = "0".repeat(64);
        assert!(candidate_for_dispatch(&root, &forged).is_err());

        let manifest = candidate.directory().unwrap().join("candidate.json");
        let mut corrupt = candidate.clone();
        corrupt.target_sha = "0".repeat(40);
        std::fs::write(&manifest, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(candidate_for_dispatch(&root, &walk_dispatch).is_err());
    }

    /// cas-02d0: a finished background candidate starts its pre-merge review
    /// itself; a delivery that moved meanwhile gets none, and a review that
    /// cannot start is reported rather than dropped.
    #[test]
    fn finished_candidate_starts_review_unless_delivery_moved_cas_02d0() {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-02d0");
        let candidate = core.build_verification_candidate(&task, dir.path(), "factory/w", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        let count = |kind: &str| crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
            .iter().filter(|row| row.summary.as_deref() == Some(kind)).count();
        let started = || cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some();
        let mut moved = task.clone();
        moved.status = cas_types::TaskStatus::Blocked;
        candidate_preparation_notice(&core, &moved, "factory/w", "cas-02d0", &Ok(candidate.clone()));
        assert!(!started(), "a moved delivery started a review");
        candidate_preparation_notice(&core, &task, "no-such-branch", "cas-02d0", &Ok(candidate.clone()));
        assert!(!started());
        assert_eq!(count("premerge_candidate_failed"), 1, "the failed start was not reported");
        candidate_preparation_notice(&core, &task, "factory/w", "cas-02d0", &Ok(candidate));
        assert!(started(), "the finished candidate did not start its review");
        assert_eq!(count("premerge_candidate_failed"), 1);
    }

    /// cas-fb3b (cas-4aaf, cas-5e11, cas-c593, cas-b8a0) and cas-1b38: the verifier raised a
    /// supervisor call for missing visual evidence while a published strict batch walk had seen
    /// the same rendered surface. The walk is found by the identity of the build it walked, which
    /// the receipt names: its own anchor plus the base would drop the other lanes of the stack.
    /// A rendered file that moved on main since the walk, or a delivery reworked since, is a
    /// different surface, which the walk did not see.
    #[test]
    fn verifier_finds_the_batch_walk_that_saw_its_surface_cas_fb3b() {
        for (name, restyled, reworked, covered) in [
            ("stacked", false, false, true), ("restyled", true, false, false), ("reworked", false, true, false),
        ] {
            let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-fb3b");
            let repo = dir.path();
            std::fs::write(repo.join(".git/info/exclude"), "LEDGER.md\nvisual-qa/\nartifacts/\n").unwrap();
            run(repo, &["checkout", "-q", "-b", "stack", "main"]);
            commit_file(repo, "other.html", "<p>other</p>\n", "stack member");
            run(repo, &["checkout", "-q", "factory/w"]);
            let anchor = commit_file(repo, "index.html", "<h1>Ranking</h1>\n", "render");
            // The walked build holds both lanes, so the delivery's own anchor is not that build.
            run(repo, &["checkout", "-q", "-b", "staging", "main"]);
            run(repo, &["merge", "-q", "--no-ff", "-m", "batch stack", "stack"]);
            run(repo, &["merge", "-q", "--no-ff", "-m", "batch lane", "factory/w"]);
            let staging = run(repo, &["rev-parse", "HEAD"]);
            run(repo, &["checkout", "-q", "main"]);
            let tasks = core.open_task_store().unwrap();
            let mut parked = tasks.get(&task.id).unwrap();
            parked.deliverables.factory_branch_anchor = Some(anchor.clone());
            tasks.update(&parked).unwrap();
            let mut owner = Task::new("cas-1b38".into(), "Browser walk".into());
            owner.origin_project = parked.origin_project.clone();
            owner.execution_note = Some("no-code".into());
            tasks.add(&owner).unwrap();
            cas_store::defer_qa_batch_evidence(&root, &parked.id, &anchor).unwrap();
            let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
            let sweep = crate::qa_batch::production_tests::write_sweep(repo, &staging);
            let (ledger, artifact) = crate::qa_batch::production_tests::publish_walk(
                &artifacts, &root, repo, &owner, &parked.id, &staging, &[(parked.id.as_str(), Some(sweep.as_str()))],
            );
            let recorder = cas_types::Agent::new_with_role("candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
            let receipt = crate::qa_batch::prepare_receipt(
                &root, &recorder, "external-reviewer", std::slice::from_ref(&parked.id), &staging,
                &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
            ).unwrap();
            cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
            // Main moves after the walk: the stack lands, and the surface may change under it.
            run(repo, &["merge", "-q", "--ff-only", "stack"]);
            if restyled { commit_file(repo, "style.css", "body { color: red; }\n", "restyle"); }
            if reworked {
                run(repo, &["checkout", "-q", "factory/w"]);
                parked.deliverables.factory_branch_anchor = Some(commit_file(repo, "index.html", "<h1>Reworked</h1>\n", "rework"));
                run(repo, &["checkout", "-q", "main"]);
                tasks.update(&parked).unwrap();
            }
            let candidate = core.build_verification_candidate_sync(&parked, repo, "factory/w", "main",
                context_digest(&root, &parked).unwrap(), None).unwrap();
            let dispatch = cas_store::create_verification_dispatch_bound(&root, &parked.id, "candidate-owner", "candidate-owner",
                &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
                chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            let input = automatic::prompt(&core, &parked, &dispatch).unwrap();
            let context = input.lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|value| value.get("qa").is_some()).unwrap();
            assert_eq!(context["qa"]["rendered_surface"], true, "{name}");
            assert_eq!(context["qa"]["visual_evidence_present"], covered, "{name}");
            // The verifier reads the receipt recorded after the worker's checklist, and the same journey rule.
            assert_eq!(context["qa"]["batch_receipts"][0]["id"], receipt.id, "{name}");
            assert!(input.contains(&format!("walk_journey_evidence={}", crate::qa_batch::production::JOURNEY_EVIDENCE_ID)), "{name}");
        }
    }

    /// cas-a70e: the strict visual bundle of a rendered delivery exists only after approval, when the
    /// merge gate demands its production walk. A branch with that gate hands the verifier the walk as
    /// the owner of the visual evidence; a branch without it still owes the bundle or a waiver.
    #[test]
    fn verifier_leaves_visual_evidence_to_the_production_walk_its_gate_demands_cas_a70e() {
        // qa.visual_gate=release (the default): the release walk owns the surface, so none is measured.
        for (name, extra_config, owned) in [("gated", "", Some(true)), ("ungated", "[factory]\nepic_base_branch='staging'\n", Some(false)), ("release", "", None)] {
            let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-a70e");
            let repo = dir.path();
            run(repo, &["checkout", "-q", "factory/w"]);
            let anchor = commit_file(repo, "index.html", "<h1>Ranking</h1>\n", "render");
            run(repo, &["checkout", "-q", "main"]);
            let tasks = core.open_task_store().unwrap();
            let mut parked = tasks.get(&task.id).unwrap();
            parked.deliverables.factory_branch_anchor = Some(anchor.clone());
            tasks.update(&parked).unwrap();
            cas_store::defer_qa_batch_evidence(&root, &parked.id, &anchor).unwrap();
            let mut config = std::fs::read_to_string(root.join("config.toml")).unwrap();
            if owned.is_none() { config = config.replace("visual_gate='delivery'\n", ""); }
            std::fs::write(root.join("config.toml"), format!("{config}{extra_config}")).unwrap();
            let candidate = core.build_verification_candidate_sync(&parked, repo, "factory/w", "main",
                context_digest(&root, &parked).unwrap(), None).unwrap();
            let dispatch = cas_store::create_verification_dispatch_bound(&root, &parked.id, "candidate-owner", "candidate-owner",
                &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
                chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            let input = automatic::prompt(&core, &parked, &dispatch).unwrap();
            let context = input.lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|value| value.get("qa").is_some()).unwrap();
            assert_eq!(context["qa"]["rendered_surface"], owned.map_or(serde_json::Value::Null, |_| true.into()), "{name}");
            assert_eq!(context["qa"]["visual_evidence_present"], false, "{name}");
            assert_eq!(context["qa"]["production_walk_owns_visual_evidence"], owned.unwrap_or(false), "{name}");
        }
    }

    /// cas-5e11: the verifier rejected a tip the worker had already replaced with a fix. That
    /// verdict reviewed a superseded delivery, so the current tip is reviewed instead; a tip
    /// with the same effect keeps its verdict.
    #[tokio::test]
    async fn rejection_of_a_superseded_tip_redispatches_cas_fb3b() {
        for (name, superseded) in [("fixed", true), ("synced", false)] {
            let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery(&format!("cas-fb3b-{name}"));
            let repo = dir.path();
            let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
                context_digest(&root, &task).unwrap(), None).unwrap();
            let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "candidate-owner", "candidate-owner",
                &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
                chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            run(repo, &["checkout", "-q", "factory/w"]);
            let moved = if superseded {
                commit_file(repo, "work.txt", "fixed\n", "fix")
            } else {
                run(repo, &["commit", "--allow-empty", "-qm", "sync"]);
                run(repo, &["rev-parse", "HEAD"])
            };
            run(repo, &["checkout", "-q", "main"]);
            let tasks = core.open_task_store().unwrap();
            let mut parked = tasks.get(&task.id).unwrap();
            parked.deliverables.factory_branch_anchor = Some(moved.clone());
            tasks.update(&parked).unwrap();
            let mut verdict = Verification::new(format!("ver-{name}"), task.id.clone());
            verdict.status = VerificationStatus::Rejected;
            verdict.provenance = VerificationProvenance::SupervisorDirect;
            verdict.agent_id = Some("candidate-owner".into());
            verdict.issuer_agent_id = Some("candidate-owner".into());
            verdict.dispatch_id = Some(dispatch.id.clone());
            record_supervisor_rejection(&root, &verdict, &dispatch);
            core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Rejected).await.unwrap();
            let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_eq!(latest.id != dispatch.id, superseded, "{name}");
            if superseded {
                assert_eq!(candidate_for_dispatch(&root, &latest).unwrap().unwrap().source_sha, moved);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_merge_candidate_returns_durable_receipt_and_later_notice_cas_f39e() {
        use crate::mcp::tools::service::CasService;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let target = commit_file(repo, ".gitignore", ".cas/\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
        run(repo, &["checkout", "-q", "main"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("merge-owner".into());
        core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
            "merge-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        )).unwrap();
        let mut task = Task::new("cas-f39e".into(), "Slow merge candidate".into());
        task.origin_project = Some("fixture".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "factory/w".into(), assignee: "worker".into(), base_sha: target.clone(),
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        let digest = context_digest(&root, &task).unwrap();
        let key = bound_candidate_key(&task.id, &repo.canonicalize().unwrap(),
            "factory/w", &source, "main", &target, &digest, None).unwrap();
        let directory = root.join("verification-candidates").join(key);
        let held = crate::worktree::target_lock::lock_delivery_target(
            &root, repo, &format!("candidate:{}", directory.display()),
        ).unwrap();
        let service = CasService::new(core.clone(), #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":task.id});
        let worker = core.clone();
        let build_repo = repo.to_path_buf();
        let (done, finished) = tokio::sync::oneshot::channel();
        let future = async move {
            crate::mcp::tools::service::mutation_receipt::run_on_blocking_pool(async move {
                let result = worker.prepare_premerge_verification(&task, &build_repo, "factory/w", "main")
                    .map(|_| rmcp::model::CallToolResult::success(vec![]));
                let _ = done.send(());
                result
            }).await.unwrap()
        };
        let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
            std::time::Duration::from_millis(500), std::time::Duration::ZERO, future).await;
        let pending = answer.as_ref().ok().and_then(|answer| answer.structured_content.as_ref())
            .and_then(|data| data["receipt_path"].as_str())
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        // Release the real candidate lock before any assertion, including red.
        drop(held);
        finished.await.unwrap();
        service.tool_work.wait_idle().await;
        let data = answer.expect("slow merge must return a receipt, not UNKNOWN").structured_content.unwrap();
        assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
        assert_eq!(data["state"], "preparing");
        let pending = pending.expect("receipt must exist before candidate preparation finishes");
        assert_eq!(pending["state"], "preparing");
        assert_eq!(pending["receipt_id"], data["receipt_id"]);
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(
            data["receipt_path"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(stored["state"], "queued_on_verdict");
        assert_eq!(stored["mutation_outcome"], "NOT_COMMITTED");
        let hold = stored["result"]["error"]["message"].as_str().unwrap();
        assert!(crate::gates::codes_in(hold).contains(&"G-104"));
        let rows = crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap();
        let notices: Vec<serde_json::Value> = rows.iter().map(|row| serde_json::from_str(&row.payload).unwrap()).collect();
        assert!(notices.iter().all(|notice| notice["kind"] != "merge_outcome"),
            "a slow queued merge is woken by its verdict, not by the queueing: {notices:?}");
        assert!(directory.join("candidate.json").exists());
        assert_eq!(run(repo, &["rev-parse", "main"]), target);

        // cas-cf53: a queued merge has one outcome, decided by one claim, whichever approval starts first.
        let dispatch = cas_store::get_latest_verification_dispatch(&root, "cas-f39e").unwrap().unwrap();
        let marker = queued_merge_marker(&root, &dispatch.id);
        let claimed = claimed_queued_merge(&root, &dispatch.id);
        let merge_outcomes = || crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap().iter()
            .filter(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()["kind"] == "merge_outcome").count();
        assert!(marker.exists(), "the queued merge was recorded");
        // An automatic approval that begins before the marker exists claims without it, so the
        // continuation the marker then schedules stands down instead of publishing a second outcome.
        std::fs::remove_file(&marker).unwrap();
        let MergeClaim::Won(early) = claim_queued_merge(&root, &dispatch.id, true) else { panic!("an approval with no marker still claims") };
        assert!(!early.queued);
        assert!(record_queued_merge(&root, &dispatch.id), "the merge queues while that approval runs");
        let standing_down = core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved).await.unwrap();
        assert!(standing_down.contains("already being continued"), "{standing_down}");
        assert_eq!(merge_outcomes(), 0, "the continuation that lost published nothing");
        early.settle(true);
        assert!(!marker.exists() && !claimed.exists(), "the one published outcome consumes the queued merge");
        // The other order: the marker is claimed first, and an automatic approval stands down.
        assert!(record_queued_merge(&root, &dispatch.id));
        let MergeClaim::Won(claim) = claim_queued_merge(&root, &dispatch.id, false) else { panic!("the first continuation claims the marker") };
        assert!(claim.queued);
        assert!(matches!(claim_queued_merge(&root, &dispatch.id, true), MergeClaim::Lost), "a racing automatic approval loses");
        let standing_down = core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved).await.unwrap();
        assert!(standing_down.contains("already being continued"), "{standing_down}");
        assert_eq!(merge_outcomes(), 0, "the continuation that lost published nothing");
        claim.settle(false);
        assert!(marker.exists() && !claimed.exists(), "an unpublished outcome puts the marker back for a retried verdict");
        let MergeClaim::Won(retry) = claim_queued_merge(&root, &dispatch.id, false) else { panic!("the retried verdict claims it again") };
        retry.settle(true);
        assert!(!marker.exists() && !claimed.exists(), "a published outcome deletes its marker");
        // A review retired before its marker existed is reported once, as the merge queues.
        cas_store::invalidate_verification_dispatch_for_proof_drift(&root, &dispatch.id).unwrap();
        assert!(record_queued_merge(&root, &dispatch.id));
        notify_if_retired(&core, &dispatch.id);
        notify_if_retired(&core, &dispatch.id);
        let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
            "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, 'queued merge was dropped') > 0",
            [&dispatch.id], |row| row.get(0)).unwrap();
        assert_eq!(told, 1, "a review retired before its marker existed still tells the owner once");
        assert!(!marker.exists(), "the reported outcome deletes its marker");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merge_held_on_the_daemon_verdict_is_queued_not_refused_cas_e5de() {
        use crate::mcp::tools::service::CasService;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("merge-owner".into());
        core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
            "merge-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        )).unwrap();
        let service = CasService::new(core.clone(), #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":"cas-e5de", "allow_trunk":true});
        let mut answers = Vec::new();
        for reason in ["automatic_verifier_scheduled", "manual_verifier_pending"] {
            let hold = async move {
                let mut error = premerge_verification_refusal("task cas-e5de: merge held on verification dispatch vd-queued. Automatic verifier startup is scheduled.");
                error.data = Some(serde_json::json!({"reason":reason, "dispatch_id":"vd-queued"}));
                Err::<rmcp::model::CallToolResult, McpError>(error)
            };
            let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
                std::time::Duration::from_secs(5), std::time::Duration::ZERO, hold).await
                .expect("a queued merge answers with a receipt, not a G-104 refusal");
            service.tool_work.wait_idle().await;
            answers.push(answer.structured_content.unwrap());
        }
        for data in &answers {
            assert_eq!(data["state"], "queued_on_verdict", "{data}");
            assert_eq!(data["mutation_outcome"], "NOT_COMMITTED");
            assert_eq!(data["dispatch_id"], "vd-queued");
            let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(
                data["receipt_path"].as_str().unwrap()).unwrap()).unwrap();
            assert_eq!(stored["state"], "queued_on_verdict");
        }
        assert!(queued_merge_marker(&root, "vd-queued").exists(), "the queued request is recorded so an approval lands it");
        assert!(held_allows_trunk(&root, "cas-e5de"));
        let rows = crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap();
        assert!(rows.iter().all(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()["kind"] != "merge_outcome"),
            "the verdict, not the queueing, wakes the owner: {rows:?}");
        for allow_trunk in [false, true] {
            let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":"cas-e5de", "allow_trunk":allow_trunk});
            let preparing = async {
                let mut error = premerge_verification_refusal("task cas-e5de: candidate preparation continues in the background; merge held");
                error.data = Some(serde_json::json!({"reason":"candidate_preparation_pending"}));
                Err::<rmcp::model::CallToolResult, McpError>(error)
            };
            let _ = service.call_with_deadline_and_grace("factory", arguments.as_object(),
                std::time::Duration::from_secs(5), std::time::Duration::ZERO, preparing).await;
            service.tool_work.wait_idle().await;
            assert_eq!(held_allows_trunk(&root, "cas-e5de"), allow_trunk, "a hold before any dispatch exists keeps the latest call's allow_trunk");
        }
    }

    #[test]
    fn candidate_regenerates_dist_like_worktree_merge_cas_e4b9() {
        use std::os::unix::fs::PermissionsExt;

        use crate::ui::factory::daemon::runtime::teams::TeamsManager;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        commit_file(repo, ".gitignore", ".cas/\n", "state");
        commit_file(repo, ".gitattributes", "hub-web/dist/** merge=cas-generated\n", "attributes");
        commit_file(repo, "hub-web/src/a", "a0\n", "source a");
        commit_file(repo, "hub-web/src/b", "b0\n", "source b");
        commit_file(repo, "hub-web/dist/app.js", "a0\nb0\n", "bundle");
        commit_file(repo, crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT,
            "#!/usr/bin/env bash\nset -euo pipefail\n\
             git diff --quiet \"$1\" \"$2\" -- hub-web/src && exit 0\n\
             cat hub-web/src/a hub-web/src/b > hub-web/dist/app.js\n\
             if [ -n \"$(git status --porcelain -- hub-web/dist)\" ]; then\n\
               git add hub-web/dist\n\
               git commit -q -m 'build(hub-web): regenerate dist from merged sources'\n\
               if ! git symbolic-ref -q HEAD; then\n\
                 test \"${CAS_AGENT_ROLE:-}:${CAS_AGENT_NAME:-}:${CAS_AGENT_ID:-}\" = 'merge-candidate::'\n\
               fi\n\
             fi\n", "generator");
        run(repo, &["checkout", "-q", "-b", "factory/w"]);
        commit_file(repo, "hub-web/src/b", "b1\n", "delivery source");
        commit_file(repo, "hub-web/dist/app.js", "a0\nb1\n", "delivery bundle");
        run(repo, &["checkout", "-q", "main"]);
        commit_file(repo, "hub-web/src/a", "a1\n", "target source");
        let target = commit_file(repo, "hub-web/dist/app.js", "a1\nb0\n", "target bundle");
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let task = Task::new("cas-e4b9-fixture".into(), "Review".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let hooks = repo.join(".git/fixture-hooks");
        std::fs::create_dir(&hooks).unwrap();
        let pre_commit = hooks.join("pre-commit");
        std::fs::write(&pre_commit, TeamsManager::WORKER_PRE_COMMIT_HOOK).unwrap();
        std::fs::set_permissions(&pre_commit, std::fs::Permissions::from_mode(0o755)).unwrap();
        run(repo, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_AGENT_NAME", "w");
        env.set("CAS_AGENT_ID", "fixture-worker");
        let candidate = core.build_verification_candidate(
            &task, repo, "factory/w", "main", "fixture".into(), None,
        ).unwrap();
        env.remove("CAS_AGENT_ID");
        env.remove("CAS_AGENT_NAME");
        env.remove("CAS_AGENT_ROLE");
        run(repo, &["config", "--unset", "core.hooksPath"]);
        let reviewed = run(repo, &["show", &format!("{}:hub-web/dist/app.js", candidate.proof.head_commit)]);
        assert_eq!(reviewed, "a1\nb1", "review must execute the bundle built from both merged inputs");
        assert_eq!(run(repo, &["rev-parse", "main"]), target);
        assert_eq!(run(repo, &["status", "--porcelain"]), "");
        assert_eq!(candidate.tree_on(&target).unwrap(), candidate.tree);
        let moved = commit_file(repo, "README.md", "unrelated\n", "target moved again");
        candidate.tree_on(&moved).unwrap();
        let operations = crate::worktree::GitOperations::new(repo.to_path_buf());
        let landed = operations.merge_branch("main", "factory/w", true).unwrap().unwrap();
        assert_eq!(run(repo, &["show", &format!("{landed}:hub-web/dist/app.js")]), reviewed);
        assert_eq!(candidate.verify_landing(&landed), Ok(()));
        // Rebuild the same original target to compare the complete tree, too.
        run(repo, &["checkout", "-q", "-b", "original-target", &target]);
        let exact = operations.merge_branch("original-target", "factory/w", true).unwrap().unwrap();
        assert_eq!(run(repo, &["rev-parse", &format!("{exact}^{{tree}}")]), candidate.tree);
        let corrupted = commit_file(repo, "hub-web/dist/app.js", "stale\n", "incorrect regeneration");
        assert!(candidate.verify_landing(&corrupted).is_err());
        // A broken generator cannot publish a stale review checkout.
        run(repo, &["checkout", "-q", "factory/w"]);
        commit_file(repo, crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT,
            "#!/usr/bin/env bash\nexit 3\n", "broken generator");
        assert!(core.build_verification_candidate(
            &task, repo, "factory/w", "original-target", "failure".into(), None,
        ).is_err());
    }

    /// cas-ded57: replay parallel top-of-map insertions through factory's manager,
    /// including its merge-tree preflight, before the real merge installs a driver.
    #[test]
    fn worktree_merge_parallel_journey_families_cas_ded57() {
        use crate::worktree::{WorktreeConfig, WorktreeError, WorktreeManager};
        use crate::worktree::git::GitError;
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        commit_file(repo, ".gitignore", ".cas/\n", "fixture state");
        let config = WorktreeConfig {
            auto_merge: true,
            base_path: repo.join(".cas/worker-fixtures").display().to_string(),
            ..Default::default()
        };
        let mut manager = WorktreeManager::new(repo, config).unwrap();
        let path = "docs/qa/journeys.yaml";
        std::fs::create_dir_all(repo.join("docs/qa")).unwrap();
        commit_file(repo, ".gitattributes", "docs/qa/journeys.yaml merge=cas-journeys\n", "attributes");
        let base = concat!(
            "version: 1\nupdated: '2026-11-07'\nenforce: enforce\n",
            "bug_families:\n  existing:\n    title: Existing case\n    tasks: [cas-base]\n",
            "invariants:\n  BASE:\n    statement: Existing invariant\n    check: Read it back\n",
            "journeys:\n- id: BASE\n  status: dark\n  status_reason: Fixture\n",
        );
        commit_file(repo, path, base, "registry");
        let target = manager.create_epic_branch("Journey Merge").unwrap();
        manager.git().checkout(&target).unwrap();
        // Every worker forks the same tip, before either has landed.
        let mut lanes = Vec::new();
        let add_entries = |key: &str| base
            .replace("bug_families:\n", &format!("bug_families:\n  {key}:\n    title: Case {key}\n    tasks: [cas-{key}]\n    invariants: [{key}]\n    journeys: [{key}]\n"))
            .replace("invariants:\n  BASE:", &format!("invariants:\n  {key}:\n    statement: Invariant {key}\n    check: Read it back\n  BASE:"))
            .replace("journeys:\n- id: BASE", &format!("journeys:\n- id: {key}\n  status: dark\n  status_reason: Fixture\n  invariants: [{key}]\n- id: BASE"));
        for (name, date, body) in [
            ("one", "2026-11-08", add_entries("one")),
            ("two", "2026-11-09", add_entries("two")),
            ("same-a", "2026-11-08", base.replace("cas-base", "cas-a").replace("enforce: enforce", "enforce: warn")),
            ("same-b", "2026-11-09", base.replace("cas-base", "cas-b")),
            ("policy", "2026-11-09", base.replace("enforce: enforce", "enforce: off")),
        ] {
            let lane = manager.create_for_worker(name).unwrap();
            commit_file(&lane.path, path, &body.replace("2026-11-07", date), name);
            lanes.push(lane);
        }
        // A non-queued delivery builds its candidate before manager preflight.
        let preview = |left: &str, right: &str| git(repo, &["merge-tree", "--write-tree", left, right])
            .expect("disjoint registry entries merge during candidate preparation");
        assert_eq!(preview(&lanes[0].branch, &lanes[1].branch), preview(&lanes[1].branch, &lanes[0].branch));
        for lane in &mut lanes[..2] {
            // Independently prove manager preflight reinstalls the driver,
            // rather than inheriting the candidate preparation's config.
            run(repo, &["config", "--remove-section", "merge.cas-journeys"]);
            manager.merge_and_cleanup(lane, false, false).expect("disjoint families merge");
        }
        // Load through the actual registry loader, rather than just looking for text.
        let registry = crate::qa_registry::load(&repo.join(path)).unwrap();
        assert_eq!(registry.updated.as_deref(), Some("2026-11-09"));
        assert_eq!(registry.bug_families.len(), 3);
        for key in ["one", "two", "existing"] {
            assert!(registry.bug_families.contains_key(key));
        }
        for key in ["one", "two", "BASE"] {
            assert!(registry.invariants.contains_key(key));
            assert!(registry.journeys.iter().any(|journey| journey.id == key));
        }
        let report = crate::qa_registry::check(repo, &repo.join(path)).unwrap();
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        manager.merge_and_cleanup(&mut lanes[2], false, false).unwrap();
        let before = manager.git().ref_sha(&target).unwrap();
        for lane in &mut lanes[3..] {
            let error = manager.merge_and_cleanup(lane, false, false).unwrap_err();
            assert!(matches!(error, WorktreeError::Git(GitError::MergeConflictPaths(ref paths))
                if paths == &[path.to_string()]), "{error:?}");
            assert_eq!(manager.git().ref_sha(&target).unwrap(), before);
            assert!(!manager.git().merge_in_progress());
        }
    }

}
