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

use crate::tools::core::imports::*;
use crate::tools::core::task::lifecycle::{repository_proof, review_tier};
use crate::tools::core::task::lifecycle::report_proof::{ReportGate, require_report_verdict};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Candidate {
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

pub enum CandidatePreparation {
    Ready(Result<Candidate, McpError>),
    Pending(Option<std::thread::JoinHandle<()>>),
}

#[derive(Default)]
pub struct CandidatePreparationFlight {
    result: Mutex<Option<Result<Candidate, McpError>>>,
    ready: Condvar,
}

pub fn candidate_preparations() -> &'static Mutex<HashMap<String, Arc<CandidatePreparationFlight>>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, Arc<CandidatePreparationFlight>>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

struct CandidatePreparationClaim(String);

impl Drop for CandidatePreparationClaim {
    fn drop(&mut self) {
        candidate_preparations().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

pub fn bounded_candidate_preparation(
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
    let phase = crate::tools::service::mutation_receipt::phase("candidate_preparation");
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

pub fn candidate_preparation_notice(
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
        crate::supervisor_notices::enqueue_with_context(&core.cas_root, &recipient, "premerge_candidate_failed",
            &format!("Merge candidate for {} failed: {}. Resolve the failure, then retry {retry}.", task.id,
                crate::tools::service::agent_search_system::system::redact_known_credentials(&failure)),
            &format!("{key}:{}", uuid::Uuid::new_v4()),
            Some(serde_json::json!({"task_id":task.id, "branch_tip":current.deliverables.factory_branch_anchor})))
            .map_err(|e| e.to_string())
    };
    if let Err(error) = notify() {
        tracing::warn!(task_id = %task.id, %error, "Candidate preparation notice failed");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InheritedSupervisorCall {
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

pub fn inherited_supervisor_call_for_candidate(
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
pub struct Approval {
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

/// cas-e4d3: whether a review still covers its delivery on the current
/// target. `Err` beside it means the re-check could not be measured (a git,
/// merge-tree, patch or regeneration failure): the review is kept and the
/// merge held, never retired on a failure that says nothing about the patch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// The review covers the delivery merged onto `target` as `tree`.
    Stands { target: String, tree: String },
    /// The target already contains the delivery, and that landing verified.
    Landed,
    /// The delivery, its patch or its review context changed; the text names what.
    Changed(String),
    /// The delivery no longer merges cleanly onto `target`.
    Conflicts { target: String },
}

impl Standing {
    /// The text a retirement notice or refusal names; for a standing review,
    /// why it is not a merge onto a moved target.
    fn cause(self, target_branch: &str) -> String {
        match self {
            Standing::Stands { target, .. } => format!("the review stands on {target_branch} at {}", short_sha(&target)),
            Standing::Landed => format!("{target_branch} already contains the delivery"),
            Standing::Changed(cause) => cause,
            Standing::Conflicts { target } => format!(
                "{target_branch} moved to {} and {RETIRED_BY_CONFLICT}", short_sha(&target)),
        }
    }

    /// The merged tree when the review stands on the target; any other
    /// outcome as the reason it does not.
    fn tree(self, target_branch: &str) -> Result<String, String> {
        match self {
            Standing::Stands { tree, .. } => Ok(tree),
            other => Err(other.cause(target_branch)),
        }
    }
}

/// Why an approval failed its re-check under the target lock (cas-e4d3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRecheck {
    /// The approval no longer covers the delivery; one fresh attempt decides again.
    Changed(String),
    /// The re-check could not be measured; the approval stands and the merge holds.
    Unmeasured(String),
}

impl std::fmt::Display for MergeRecheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MergeRecheck::Changed(reason) | MergeRecheck::Unmeasured(reason) => f.write_str(reason),
        }
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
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
pub struct TargetAdvance {
    pub dispatch_id: String,
    pub verdict_id: String,
    pub reviewed_candidate_sha: String,
    pub rebuilt_candidate_sha: String,
}

/// The rejection an independent review recorded on the parked tip itself. Its
/// dispatch has no merge candidate, so nothing else here would see it.
pub(crate) fn independent_rejection(root: &Path, task: &Task, dispatch: &VerificationDispatch) -> Result<Option<String>, String> {
    let anchor = task.deliverables.factory_branch_anchor.as_deref();
    if dispatch.state != cas_types::VerificationDispatchState::Resolved
        || dispatch.repository.as_ref().is_none_or(|proof| Some(proof.head_commit.as_str()) != anchor)
    {
        return Ok(None);
    }
    Ok(cas_store::get_verification_for_dispatch(root, &dispatch.id).map_err(|e| e.to_string())?
        .filter(|verdict| verdict.is_rejected()).map(|verdict| verdict.id))
}

pub mod carryover;
pub mod automatic;
pub use automatic::{DispatchTiming, run_harness_with_timing};
#[cfg(unix)]
pub use automatic::{LaunchError, Retry, retry_for_code};
pub use cas_review_facts::verdict::{accept_rejection, direct_verdict, open_question, question_route};
pub mod review_scope;
mod repair_artifacts;
mod test_receipts;

use repair_artifacts::{
    RepairArtifactScope, active_premerge_repair, materialize_repair_artifacts,
    materialize_repair_artifacts_for_prompt, repair_artifact_digest,
};
#[cfg(any(test, feature = "test-support"))]
pub use automatic::{launch_with_preparation as launch_verifier_with, prompt as verifier_prompt};
#[cfg(unix)]
pub mod factory_launch;
#[cfg(unix)]
pub use automatic::record_ended_reviews;
#[cfg(unix)]
pub use factory_launch::launch as launch_factory_verifier;
#[cfg(test)]
pub(crate) use factory_launch::launch_with as launch_factory_verifier_with;
/// The requester's launch entrypoint, for a test that runs it in a child process.
#[cfg(any(test, feature = "test-support"))]
pub use automatic::launch as launch_automatic_verifier;

pub const VERIFIER_FACTORY_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
pub mod cycle;
pub(crate) use carryover::merges_target_only;
pub use crate::tools::core::task::lifecycle::close_ops::commit_identity::CANDIDATE_COMMIT_PREFIX;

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

pub fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&git_bytes(repo, args)?).trim().to_string())
}

fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    if args.first() == Some(&"merge-tree") {
        // Candidate preparation precedes the manager's merge preflight.
        crate::worktree::git::ensure_merge_drivers(repo, args.get(2..).unwrap_or_default());
    }
    let _phase = (args.first() == Some(&"merge-tree"))
        .then(|| crate::tools::service::mutation_receipt::phase("merge-tree"));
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
        // Git merge-base --is-ancestor exits 1 with no stderr for a non-ancestor.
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
pub fn regenerated_merge_tree(repo: &Path, target: &str, source: &str) -> Result<String, String> {
    let merged = git(repo, &["merge-tree", "--write-tree", target, source])?;
    let tree = merged.lines().next().ok_or("merge candidate tree missing")?;
    if git(
        repo,
        &["ls-tree", "--name-only", tree, "--", crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT],
    )?.is_empty() {
        return Ok(tree.to_string());
    }
    // Regeneration takes minutes and the landing gates each ask for the same
    // merge: rebuild an exact (target, source) pair once.
    let commit = |rev: &str| git(repo, &["rev-parse", "--verify", &format!("{rev}^{{commit}}")]);
    let (target, source) = (&commit(target)?, &commit(source)?);
    let reference = format!("{REBUILT_MERGES}/{target}-{source}");
    let _building = rebuilding(&reference);
    if let Some(tree) = rebuilt_merge_tree(repo, &reference, target, source) {
        return Ok(tree);
    }
    let merged_head = git(
        repo,
        &["commit-tree", tree, "-p", target, "-p", source,
          "-m", "Prepare generated artifacts for merge candidate"],
    )?;
    let tree = crate::worktree::GitOperations::new(repo.to_path_buf())
        .regenerated_candidate_tree(&merged_head, target)
        .map_err(|error| error.to_string())?;
    // Recorded only now, so a failed or interrupted rebuild is never reused.
    if let Err(error) = record_rebuilt_merge(repo, &reference, &tree, target, source) {
        tracing::warn!(%error, "rebuilt merge tree not kept for reuse");
    }
    Ok(tree)
}

/// Successful rebuilds, one ref per (target, source) pair.
const REBUILT_MERGES: &str = "refs/cas/rebuilt-merges";
const MAX_REBUILT_MERGES: usize = 64;

/// Hold one pair, so a second caller in this process waits for the first
/// rebuild instead of repeating it.
fn rebuilding(reference: &str) -> impl Drop + use<> {
    use std::sync::{Condvar, Mutex, PoisonError};
    static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static FREED: Condvar = Condvar::new();
    struct Building(String);
    impl Drop for Building {
        fn drop(&mut self) {
            BUSY.lock().unwrap_or_else(PoisonError::into_inner).retain(|own| *own != self.0);
            FREED.notify_all();
        }
    }
    let busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    FREED.wait_while(busy, |busy| busy.iter().any(|own| own == reference))
        .unwrap_or_else(PoisonError::into_inner)
        .push(reference.to_string());
    Building(reference.to_string())
}

fn rebuilt_merge_tree(repo: &Path, reference: &str, target: &str, source: &str) -> Option<String> {
    let kept = git(repo, &["show", "-s", "--no-show-signature", "--format=%T %P", reference, "--"]).ok()?;
    kept.strip_suffix(&format!(" {target} {source}")).map(str::to_owned)
}

fn record_rebuilt_merge(repo: &Path, reference: &str, tree: &str, target: &str, source: &str) -> Result<(), String> {
    let rebuilt = git(repo, &["commit-tree", tree, "-p", target, "-p", source, "-m", "Rebuilt merge tree"])?;
    git(repo, &["update-ref", reference, &rebuilt])?;
    let kept = git(repo, &["for-each-ref", "--sort=-creatordate", "--format=%(refname)", REBUILT_MERGES])?;
    for old in kept.lines().filter(|own| *own != reference).skip(MAX_REBUILT_MERGES - 1) {
        git(repo, &["update-ref", "-d", old])?;
    }
    Ok(())
}

pub fn prepared_merge_tree(repo: &Path, target: &str, source: &str) -> Option<String> {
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
    path_patch_id(repo, target, tree, &[])?
        .ok_or_else(|| format!("delivered patch {target}..{tree} is empty or unreadable"))
}

/// The full-context patch-id of `target..tree` limited to `paths`. `None` is
/// an empty patch (the target already holds that content); `Err` means git
/// could not read it, which measures nothing (cas-e4d3).
fn path_patch_id(repo: &Path, target: &str, tree: &str, paths: &[&str]) -> Result<Option<String>, String> {
    use std::io::Write;
    use std::process::Stdio;
    let patch_id = |context: &str| -> Result<Option<String>, String> {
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
        if !diff.status.success() {
            return Err(format!("delivered patch {target}..{tree} is unreadable: {}",
                String::from_utf8_lossy(&diff.stderr).trim()));
        }
        if diff.stdout.is_empty() {
            return Ok(None);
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
            .map(|id| Some(id.to_string()))
            .ok_or_else(|| "git patch-id produced no id".to_string())
    };
    patch_id("-U3")
}

/// Review the fetched published target. An unpublished local merge can be
/// rolled back after a failed push; binding its SHA would invalidate an
/// approval when the published target later advances normally (cas-015e).
/// Local-only repositories retain their existing target fallback.
pub fn review_target(repo: &Path, target: &str) -> Result<String, String> {
    review_target_for_mode(repo, target, cas_types::DeliveryMode::PushBranch)
}

/// Resolve the merge/review target tip for `mode` without fetching (cas-80a2).
/// `LocalMerge` reads only the local target ref; `PushBranch` prefers the
/// published `refs/remotes/origin/{target}` ref and falls back locally when absent.
pub fn review_target_for_mode(
    repo: &Path,
    target: &str,
    mode: cas_types::DeliveryMode,
) -> Result<String, String> {
    if mode != cas_types::DeliveryMode::LocalMerge
        && let Ok(remote) = git(
            repo,
            &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{target}^{{commit}}")],
        )
    {
        return Ok(remote);
    }
    git(
        repo,
        &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}^{{commit}}")],
    )
    .or_else(|_| git(repo, &["rev-parse", target]))
}

/// Outcome of refreshing a delivery target tip once per attempt (cas-80a2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetRefresh {
    /// Target tip resolved cleanly (or `None` when the ref does not exist yet).
    Resolved(Option<String>),
    /// `PushBranch` fetch against `origin` failed; cached remote tracking refs
    /// must not be trusted as current published state.
    FetchFailed(String),
}

impl TargetRefresh {
    pub(super) fn resolved(&self) -> Option<&str> {
        match self {
            Self::Resolved(Some(tip)) => Some(tip.as_str()),
            _ => None,
        }
    }

    pub(super) fn fetch_error(&self) -> Option<&str> {
        match self {
            Self::FetchFailed(error) => Some(error.as_str()),
            _ => None,
        }
    }
}

pub(super) fn ensure_target_refreshed(
    state: &mut Option<TargetRefresh>,
    repo: &Path,
    target: &str,
    mode: cas_types::DeliveryMode,
) -> Result<(), McpError> {
    if state.is_none() {
        *state = Some(refresh_review_target_status(repo, target, mode)?);
    }
    Ok(())
}

/// Capture the published base before deciding whether review is required.
/// A local-only target has local authority. A failed fetch grants no exemption.
pub fn refresh_review_target(repo: &Path, target: &str) -> Result<Option<String>, McpError> {
    match refresh_review_target_status(repo, target, cas_types::DeliveryMode::PushBranch)? {
        TargetRefresh::Resolved(tip) => Ok(tip),
        TargetRefresh::FetchFailed(_) => Ok(None),
    }
}

/// Refresh and resolve the merge/review target tip once per attempt according
/// to `mode` (cas-80a2). `LocalMerge` never touches `origin`; `PushBranch`
/// fetches `origin/{target}`, preserves divergence refusal (G-110) and
/// origin-only targets (cas-bfa8), and returns `TargetRefresh::FetchFailed` on
/// fetch failure so stale cached remote refs are neither trusted nor granted an
/// exemption.
pub fn refresh_review_target_status(
    repo: &Path,
    target: &str,
    mode: cas_types::DeliveryMode,
) -> Result<TargetRefresh, McpError> {
    let operations = crate::worktree::GitOperations::new(repo.to_path_buf());
    let local_commit = || {
        operations
            .resolve_commit(&format!("refs/heads/{target}"))
            .or_else(|| operations.resolve_commit(target))
    };
    if mode == cas_types::DeliveryMode::LocalMerge {
        return Ok(TargetRefresh::Resolved(local_commit()));
    }
    let remote = match operations.fetch_merge_target(target) {
        Ok(Some(remote)) => remote,
        Ok(None) => return Ok(TargetRefresh::Resolved(local_commit())),
        Err(error) => return Ok(TargetRefresh::FetchFailed(error.to_string())),
    };
    let Ok(local) = git(
        repo,
        &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}^{{commit}}")],
    ) else {
        return Ok(TargetRefresh::Resolved(Some(remote)));
    };
    if local != remote {
        let count = |from: &str, to: &str| {
            operations.commits_behind(from, to)
                .map_err(|error| super::worktree_ops::target_preparation_error(target, error))
        };
        let ahead = count(&remote, &local)?;
        if ahead == 0 {
            return Ok(TargetRefresh::Resolved(Some(remote)));
        }
        let behind = count(&local, &remote)?;
        if behind > 0 {
            let message = super::worktree_ops::target_diverged_error(
                "", target, &local, &remote, ahead, behind,
            );
            return Err(McpError::invalid_params(message, None));
        }
    }
    Ok(TargetRefresh::Resolved(Some(remote)))
}

// Keep the registered refusal producer unambiguous for authority-site audits.
use self::premerge_verification_refusal as fail;

pub fn premerge_verification_refusal(message: impl std::fmt::Display) -> McpError {
    CasCore::error(
        ErrorCode::INVALID_PARAMS,
        crate::gates::tag("G-104",
            format!("PRE-MERGE VERIFICATION: {message}. Publication or close is held."),
        ),
    )
}

/// The production browser walk `candidate` still owes before it can land.
fn owed_batch_qa(core: &CasCore, task: &Task, repo: &Path, target: &str, candidate: &Candidate) -> Option<String> {
    if task.task_type != cas_types::TaskType::Epic && crate::qa_batch::production::release_owns_visual(&core.cas_root) {
        return None;
    }
    crate::qa_batch::production::admit(&core.cas_root, repo, target,
        &cas_store::ProductionCandidate { source_sha: candidate.source_sha.clone(),
            base_sha: candidate.target_sha.clone(), tree: candidate.tree.clone() },
        Some(&candidate.proof.head_commit), Some(&task.id)).err()
}

/// A merge held on `dispatch`. Every such hold names the walk still owed, since
/// approval alone does not land the merge while one is.
fn review_hold(reason: &str, dispatch: &VerificationDispatch, batch_qa: Option<String>, detail: &str) -> McpError {
    let batch_note = batch_qa.as_deref().map_or_else(String::new, |refusal|
        format!(" The approved merge also needs production batch QA; staff its browser walk now: {refusal}."));
    let mut error = premerge_verification_refusal(format!(
        "task {}: merge held on verification dispatch {}.{batch_note} {detail}", dispatch.task_id, dispatch.id));
    error.data = Some(serde_json::json!({
        "reason": reason, "dispatch_id": dispatch.id, "production_batch_qa": batch_qa,
    }));
    error
}

pub fn queued_dispatch(error: &McpError) -> Option<&str> {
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

pub fn queued_merge_marker(root: &Path, dispatch_id: &str) -> PathBuf {
    root.join("verification-queued-merges").join(dispatch_id)
}

pub fn record_queued_merge(root: &Path, dispatch_id: &str) -> bool {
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

pub fn held_allows_trunk(root: &Path, task_id: &str) -> bool {
    held_allow_trunk_marker(root, task_id).exists()
}

pub fn approved_queued_dispatch(root: &Path, dispatch_id: &str) -> Option<VerificationDispatch> {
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
pub struct QueuedMergeClaim {
    marker: PathBuf,
    claimed: PathBuf,
    /// The claim consumed the queued merge's marker.
    pub queued: bool,
    published: bool,
}

impl QueuedMergeClaim {
    pub fn settle(mut self, published: bool) {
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

pub enum MergeClaim {
    Won(QueuedMergeClaim),
    /// A rival holds the claim: this caller publishes nothing.
    Lost,
    /// No queued merge and no daemon-owned approval: nothing to decide.
    Idle,
}

pub fn claimed_queued_merge(root: &Path, dispatch_id: &str) -> PathBuf {
    root.join("verification-queued-merges").join(format!("{dispatch_id}.claimed"))
}

/// `approving` is a daemon-owned approval, which merges without any marker.
pub fn claim_queued_merge(root: &Path, dispatch_id: &str, approving: bool) -> MergeClaim {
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

/// The retirement cause whose recovery is a target merge into the delivery.
const RETIRED_BY_CONFLICT: &str = "now conflicts with the delivery";

fn drop_queued_merge(core: &CasCore, dispatch: &VerificationDispatch) {
    if core.current_verification_config().verification_advisory_only() { return; }
    let retired_retry = original_candidate_for_dispatch(&core.cas_root, dispatch)
        .ok()
        .flatten()
        .is_some_and(|old_candidate| {
            core.open_task_store()
                .ok()
                .and_then(|tasks| tasks.get(&dispatch.task_id).ok())
                .is_some_and(|task| {
                    task.deliverables
                        .factory_branch_anchor
                        .as_deref()
                        .is_some_and(|anchor| {
                            crate::factory_ci_retry::tip_superseded_by_anchor(
                                Some(&old_candidate.repository),
                                &task,
                                &old_candidate.source_sha,
                                anchor,
                            )
                        })
                })
                && crate::factory_ci_retry::retire_if_sha(
                    &core.cas_root,
                    &dispatch.task_id,
                    &old_candidate.source_sha,
                )
        });
    if let MergeClaim::Won(claim) = claim_queued_merge(&core.cas_root, &dispatch.id, false) {
        automatic::notify_retired(core, dispatch);
        claim.settle(true);
    } else if retired_retry {
        automatic::notify_retired(core, dispatch);
    }
}

/// A review retired before its queue marker existed found no marker to tell
/// the owner; the merge that has just queued on it tells them now.
pub fn notify_if_retired(core: &CasCore, dispatch_id: &str) {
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

pub fn bound_candidate_key(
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
/// (GH #2397). Local publications require the publisher's ledger and bytes.
enum ParentArtifact {
    Found { record: cas_store::PublishedArtifact, local_path: Option<PathBuf> },
    Missing { id: String, reason: String },
}

fn has_local_proof_receipt(task: &Task, id: &str) -> bool {
    let suffix = format!(" {id} (local-only)");
    task.notes.lines().any(|line| line.ends_with(&suffix))
}

fn verified_local_artifact_path(
    root: &Path, task_id: &str, record: &cas_store::PublishedArtifact,
) -> anyhow::Result<PathBuf> {
    crate::artifacts::proof::validate_reference(record, task_id)?;
    let config = crate::config::Config::load(root)?;
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = crate::artifacts::paths::PublishRoots::new(root, &base, task_id);
    let mut dirs = Vec::new();
    if let Some(dir) = roots.scoped_task_artifacts_dir() {
        dirs.push(dir);
    }
    if let Some(legacy) = crate::config::canonical_factory_task_artifact_dir(&base, &roots.legacy_task_artifacts_dir)
        && !dirs.contains(&legacy)
    {
        dirs.push(legacy);
    }
    anyhow::ensure!(
        !dirs.is_empty(),
        "missing local proof directory {}",
        roots.task_artifacts_dir.display()
    );

    // Existing non-image publications retain the basename and digest, but
    // no source path. Look for those bytes only in the owner's namespace.
    let fetched_name = format!("{}-{}", record.id, record.name);
    for dir in &dirs {
        for entry in walkdir::WalkDir::new(dir).min_depth(1).sort_by_file_name() {
            let entry = entry?;
            let file_name = entry.file_name();
            if !entry.file_type().is_file()
                || (file_name != record.name.as_str() && file_name != fetched_name.as_str())
            {
                continue;
            }
            let path = entry.path().canonicalize()?;
            let metadata = path.metadata()?;
            if path.starts_with(dir) && metadata.is_file() && metadata.len() == record.size_bytes {
                let (sha256, size) = crate::artifacts::digest_file(&path)?;
                if sha256 == record.sha256 && size == record.size_bytes {
                    return Ok(path);
                }
            }
        }
    }
    anyhow::bail!("no file matches the published name, size and SHA-256 in {}", dirs[0].display());
}

fn verified_local_parent_path(
    root: &Path, owner: &Task, record: &cas_store::PublishedArtifact,
) -> anyhow::Result<PathBuf> {
    verified_local_artifact_path(root, &owner.id, record)
}

/// Only the original local publication and its later supersession may
/// mention this revoked ledger. The replacement remains an ordinary proof
/// reference, so both digest and materialization still verify its bytes.
fn superseded_parent_ledger(root: &Path, parent: &Task, old: &cas_store::PublishedArtifact) -> bool {
    let Some(revocation) = &old.revocation else { return false };
    if old.status != "local" || old.task_id != parent.id || old.name != "LEDGER.md" {
        return false;
    }
    let mut tokens = revocation.reason.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
    let Some(batch) = tokens.clone().find(|token| token.starts_with("qab-")) else { return false };
    let Ok(Some(receipt)) = cas_store::get_qa_batch_receipt(root, batch) else { return false };
    let replacement = &receipt.ledger_artifact_id;
    if receipt.schema_version != cas_store::QA_BATCH_RECEIPT_SCHEMA
        || crate::cloud::resolve_canonical_id(root).as_ref() != Some(&receipt.project_id)
        || !replacement.starts_with("art-") || replacement.len() <= 4
        || !tokens.any(|token| token == replacement)
    {
        return false;
    }
    let original = format!(" {} (local-only)", old.id);
    let supersedes = format!("Supersedes {}", old.id);
    let current = format!(" {replacement} (local-only)");
    let mut proofs = parent.notes.lines().filter_map(|line| {
        let (stamp, body) = line.strip_prefix('[')?.split_once("] 🧪 PLATFORM_PROOF ")?;
        chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M").ok()?;
        Some(body)
    });
    if !proofs.any(|body| body.ends_with(&original))
        || !proofs.any(|body| body.split(". ").any(|part| part == supersedes)
            && body.ends_with(&current))
    {
        return false;
    }
    crate::artifacts::proof::lookup_metadata(root, None, replacement).is_ok_and(|artifact| {
        artifact.task_id == parent.id && artifact.access_status() == "local"
            && artifact.name == "LEDGER.md" && artifact.sha256 == receipt.ledger_sha256
            && artifact.size_bytes == receipt.ledger_size_bytes
    })
}

fn referenced_parent_artifacts(root: &Path, task: &Task) -> Result<Vec<ParentArtifact>, String> {
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let Some(parent) = tasks.get_parent_epic(&task.id).map_err(|error| error.to_string())? else {
        return Ok(Vec::new());
    };
    let scope = crate::tools::core::task::ProjectScope::current(root);
    if !scope.shows(task) || !scope.shows(&parent) {
        return Err(format!("Parent plan {} is outside this project's task scope", parent.id));
    }
    // Count before deduplication: any additional citation keeps a ledger active.
    let mut ids = std::collections::BTreeMap::new();
    for text in [&parent.description, &parent.design, &parent.acceptance_criteria, &parent.notes] {
        for line in text.lines().filter(|line| {
            !line.starts_with("ARTIFACT_PROOF:")
                && !line.split_once("] ").is_some_and(|(_, body)| body.starts_with("Published artifact "))
        }) {
            for id in line.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
                if id.starts_with("art-") && id.len() > 4 {
                    *ids.entry(id.to_string()).or_insert(0usize) += 1;
                }
            }
        }
    }
    let mut artifacts = Vec::new();
    for (id, mentions) in ids {
        let unavailable = |error: anyhow::Error| format!("Parent plan {} artifact {id} unavailable: {error:#}", parent.id);
        let owned = crate::artifacts::proof::lookup_metadata(root, None, &id)
            .map_err(|error| format!("{error:#}"))
            .and_then(|artifact| match tasks.get(&artifact.task_id) {
                Ok(owner) if scope.shows(&owner) => Ok((artifact, owner)),
                Ok(_) => Err(format!("owner {} is outside this project's task scope", artifact.task_id)),
                Err(_) => Err(format!("owner {} is not a known task", artifact.task_id)),
            });
        artifacts.push(match owned {
            Ok((record, _)) if mentions == 2 && superseded_parent_ledger(root, &parent, &record) => continue,
            // Only the local ledger can resolve a local-only publication. The
            // synced-note lookup accepts committed references exclusively.
            Ok((record, owner)) => {
                let local_path = if record.status == "local" {
                    Some(verified_local_parent_path(root, &owner, &record).map_err(unavailable)?)
                } else {
                    crate::artifacts::proof::validate(&record, &owner.id).map_err(unavailable)?;
                    None
                };
                ParentArtifact::Found { record, local_path }
            }
            Err(reason) if has_local_proof_receipt(&parent, &id) => return Err(unavailable(anyhow::anyhow!(
                "local-only proof requires its publishing machine's artifact record: {reason}"
            ))),
            Err(reason) => ParentArtifact::Missing { id, reason },
        });
    }
    Ok(artifacts)
}

pub fn materialize_parent_plan_artifacts(root: &Path, task: &Task) -> Result<Vec<serde_json::Value>, String> {
    referenced_parent_artifacts(root, task)?.into_iter().map(|artifact| match artifact {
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

pub fn context_digest(root: &Path, task: &Task) -> Result<String, String> {
    context_digest_for_tip(root, task, None)
}

pub(crate) fn context_digest_for_tip(
    root: &Path,
    task: &Task,
    active_tip: Option<&str>,
) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(b"cas-premerge-candidate-v2-regenerated\0");
    hash_plan_context(root, task, &mut hash)?;
    hash.update(parent_artifact_digest(root, task)?);
    if let Some(repair_bytes) = repair_artifact_digest(root, task, active_tip)? {
        hash.update(b"repair_artifacts\0");
        hash.update(repair_bytes);
    }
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
        let flow = directory.join(crate::tools::core::task::repeat_review::FLOW_FILE_NAME);
        match std::fs::read(&flow) {
            Ok(bytes) => {
                hash.update(b"flow\0");
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("PREMERGE_CONTEXT_FLOW_READ: {}: {error}", flow.display())),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn original_candidate_for_dispatch(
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

pub fn candidate_for_dispatch(root: &Path, dispatch: &VerificationDispatch) -> Result<Option<Candidate>, String> {
    Ok(bound_candidate(root, dispatch)?.map(|(candidate, _)| candidate))
}

fn bound_candidate(root: &Path, dispatch: &VerificationDispatch) -> Result<Option<(Candidate, bool)>, String> {
    let Some(original) = original_candidate_for_dispatch(root, dispatch)? else { return Ok(None) };
    Ok(carryover::mapped(root, dispatch, &original)?.or(Some((original, false))))
}

impl Candidate {
    fn changed_paths(&self) -> Result<Vec<String>, String> {
        let mut files = crate::delivery_identity::changed_paths(
            &self.repository, &self.target_sha, &self.proof.head_commit,
        ).ok_or_else(|| "could not measure the bound verification candidate diff".to_string())?;
        files.sort_unstable();
        Ok(files)
    }

    pub fn directory(&self) -> Result<PathBuf, String> {
        let key = candidate_manifest_key(self)?;
        Ok(self.cas_root.join("verification-candidates").join(key))
    }

    pub(crate) fn validate(&self, root: &Path, task: &Task) -> Result<(), String> {
        match self.validate_on_target(root, task)? {
            Standing::Stands { .. } | Standing::Landed => Ok(()),
            other => Err(other.cause(&self.target_branch)),
        }
    }

    /// cas-e4d3: does the review still cover this delivery on the current
    /// target? `Err` only when that could not be measured.
    fn validate_on_target(&self, root: &Path, task: &Task) -> Result<Standing, String> {
        self.validate_at(
            root,
            task,
            &review_target_for_mode(&self.repository, &self.target_branch, task.delivery_mode)?,
        )
    }

    fn validate_at(&self, root: &Path, task: &Task, target: &str) -> Result<Standing, String> {
        let repo = &self.repository;
        match git(repo, &["rev-parse", &self.source_branch]) {
            Ok(tip) if tip == self.source_sha => {}
            Ok(tip) => return Ok(Standing::Changed(format!("the delivery changed ({} moved from {} to {})",
                self.source_branch, short_sha(&self.source_sha), short_sha(&tip)))),
            Err(_) => return Ok(Standing::Changed(format!(
                "the delivery changed ({} no longer resolves)", self.source_branch))),
        }
        if let Err(error) = repository_proof::verify_repository_proof(&self.proof) {
            return Ok(Standing::Changed(format!("the reviewed candidate proof is no longer valid: {error}")));
        }
        let standing = if git(repo, &["merge-base", "--is-ancestor", &self.source_sha, target]).is_ok() {
            Ok(match self.verify_landing(target) {
                Ok(()) => Standing::Landed,
                Err(error) => Standing::Changed(format!(
                    "{} contains the delivery, but not as reviewed: {error}", self.target_branch)),
            })
        } else {
            self.standing_on(target)
        };
        // A change on the target is named first: returning a conflicted
        // delivery to its worker can also rewrite its review context.
        if matches!(standing, Ok(Standing::Changed(_) | Standing::Conflicts { .. })) {
            return standing;
        }
        if context_digest_for_tip(root, task, Some(&self.source_sha))? != self.context_digest {
            return Ok(Standing::Changed("the review's plan, policy or evidence changed".into()));
        }
        standing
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
        let target = review_target_for_mode(&self.repository, &self.target_branch, task.delivery_mode)?;
        if self.tree_on(&target)? != self.tree {
            return Err(
                "late verifier candidate tree changed; review the current candidate".into(),
            );
        }
        Ok(())
    }

    /// cas-80a2: why this candidate's review stopped covering the delivery,
    /// measured through the same delivery-mode target resolver the conflict
    /// probe and merge gate use.
    pub fn retirement_cause(&self) -> String {
        let task = crate::store::open_task_store(&self.cas_root)
            .ok()
            .and_then(|tasks| tasks.get(&self.task_id).ok());
        let Some(task) = task else {
            return "its delivery, target or review context changed".into();
        };
        match self.validate_on_target(&self.cas_root, &task) {
            Ok(standing @ (Standing::Changed(_) | Standing::Conflicts { .. })) => {
                standing.cause(&self.target_branch)
            }
            Err(error) => format!("its review could not be re-checked ({error})"),
            Ok(Standing::Stands { .. } | Standing::Landed)
                if matches!(
                    task.status,
                    cas_types::TaskStatus::Open | cas_types::TaskStatus::InProgress
                ) =>
            {
                "the delivery was returned to its worker".into()
            }
            Ok(Standing::Stands { .. } | Standing::Landed) => {
                "its proof or delivery cycle changed (the delivery, its patch and its review context did not)".into()
            }
        }
    }

    /// Independently reviewed siblings cannot widen this delivery's approval.
    pub fn tree_on(&self, target: &str) -> Result<String, String> {
        self.standing_on(target)?.tree(&self.target_branch)
    }

    fn standing_on(&self, target: &str) -> Result<Standing, String> {
        let stands = |tree: String| Standing::Stands { target: target.to_string(), tree };
        if target == self.target_sha {
            return Ok(stands(self.tree.clone()));
        }
        let tree = match regenerated_merge_tree(&self.repository, target, &self.source_sha) {
            Ok(tree) => tree,
            Err(error) => return match crate::worktree::GitOperations::new(self.repository.clone())
                .preflight_merge_conflicts(target, &self.source_sha)
            {
                Ok(paths) if !paths.is_empty() => Ok(Standing::Conflicts { target: target.to_string() }),
                _ => Err(error),
            },
        };
        if tree == self.tree || self.disjoint_target_advance(target)? {
            return Ok(stands(tree));
        }
        let patch_changed = || Standing::Changed(format!(
            "{} moved to {} and changed the delivered patch", self.target_branch, short_sha(target)));
        if git(&self.repository, &["merge-base", "--is-ancestor", &self.target_sha, target]).is_err() {
            return Ok(Standing::Changed(format!("{} moved to {} and no longer contains the reviewed target {}",
                self.target_branch, short_sha(target), short_sha(&self.target_sha))));
        }
        let base = git(
            &self.repository,
            &["merge-base", &self.target_sha, &self.source_sha],
        )?;
        let delivered_base = git(&self.repository, &["merge-base", target, &self.source_sha])?;
        let moved = repository_proof::delivery_paths_changed(
            &self.repository, &delivered_base, &self.source_sha, &self.target_sha, target,
        )?;
        for path in &moved {
            let reviewed = path_patch_id(&self.repository, &self.target_sha, &self.tree, &[path.as_str()])?;
            let current = path_patch_id(&self.repository, target, &tree, &[path.as_str()])?;
            if reviewed.is_none() || reviewed != current {
                return Ok(patch_changed());
            }
        }
        let changed = repository_proof::delivery_paths_changed(
            &self.repository,
            &base,
            &self.source_sha,
            &self.tree,
            &tree,
        )?
        .into_iter().any(|path| !moved.contains(&path));
        Ok(if changed { patch_changed() } else { stands(tree) })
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

    /// The target this delivery's review is measured on for `landed`. In a
    /// stack, the landings right below it are of deliveries its source
    /// carries: they are part of what was reviewed, not target movement.
    fn review_base(&self, landed: &str) -> Result<String, String> {
        let contains = |head: &str, commit: &str| git(&self.repository, &["merge-base", "--is-ancestor", commit, head]).is_ok();
        let mut base = self.landing_base(landed)?;
        while base != self.target_sha {
            let parents = git(&self.repository, &["show", "-s", "--format=%P", &base])?;
            let Some((below, carried)) = parents.split_once(' ') else { break };
            if !contains(&self.source_sha, carried) || !contains(below, &self.target_sha) {
                break;
            }
            base = below.to_string();
        }
        Ok(base)
    }

    pub fn verify_landing(&self, landed: &str) -> Result<(), String> {
        let expected = self.tree_on(&self.review_base(landed)?)?;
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

/// A live review covers the source's own changes against the captured base.
/// A local branch may already contain code that hasn't been published.
fn review_paths(repo: &Path, source: &str, base: &str) -> Option<Vec<String>> {
    let common = git(repo, &["merge-base", base, source]).ok()?;
    crate::delivery_identity::changed_paths(repo, &common, source)
}

/// Dispatch and publication share the same exemptions. Mechanical and
/// sampled work cannot skip a review that is already on record.
fn review_required(
    root: &Path, task: &Task, repo: &Path, source: &str, target: &str, base: Option<&str>,
    report: &ReportGate, dispatched: bool,
) -> Result<bool, McpError> {
    use crate::harness_policy::{supervisor_harness_from_env, verification_policy, worker_harness_from_env};
    if report.covered() {
        return Ok(true);
    }
    let fast_lane = crate::fast_lane::owns_review(root, task, repo, Some((source, base.unwrap_or(target))));
    if task.task_type == cas_types::TaskType::Epic
        || (task.depth == cas_types::TaskDepth::Light && !fast_lane)
        || !verification_policy(supervisor_harness_from_env(), worker_harness_from_env()).task_required()
    {
        return Ok(false);
    }
    if dispatched || fast_lane || crate::store::open_verification_store(root).map_err(fail)?
        .get_latest_for_task(&task.id).map_err(fail)?.is_some()
    {
        return Ok(true);
    }
    // A merge request cannot supply a missing target or revive a retired
    // anchor. Both exemptions below apply only to the recorded delivery.
    let (Some(tip), Some(base)) = (task.deliverables.factory_branch_anchor.as_deref(), base) else {
        return Ok(true);
    };
    if review_tier::recorded_target(task) != Some(target)
        || (source != tip && git(repo, &["rev-parse", "--verify", source]).as_deref() != Ok(tip))
    {
        return Ok(true);
    }
    let Some(paths) = review_paths(repo, tip, base) else {
        return Ok(true);
    };
    let Some(decision) = review_tier::tier_for_tip(task, tip, &paths) else {
        return Ok(true);
    };
    if decision.tier == review_tier::VerificationTier::Mechanical {
        return Ok(false);
    }
    let skipped = !crate::rapid_response::verification_sampled(&task.id)
        && crate::rapid_response::active_for_delivery(root, repo, task, Some(&paths)).is_some_and(|window| {
            crate::rapid_response::record_skip(
                root, &window, &task.id, "verification",
                "pre-merge verification not sampled (one task in four runs it)",
            )
        });
    Ok(!skipped)
}

fn target_advance_policy(approved: bool, report: &ReportGate, transactional: bool) -> TargetAdvancePolicy {
    if approved && !report.covered() && !transactional {
        TargetAdvancePolicy::RequireDisjoint
    } else {
        TargetAdvancePolicy::ExistingProof
    }
}

impl Approval {
    /// Read the current proof without dispatching a verifier from the daemon.
    /// Only a policy exemption may return success without an approval.
    pub(super) fn for_landing(
        root: &Path, task: &Task, repo: &Path, source_sha: &str, target: &str, base: &str,
    ) -> Result<Option<Self>, McpError> {
        let config = crate::config::Config::load(root).map_err(fail)?;
        if config.verification_advisory_only() || !config.verification_enabled() {
            return Ok(None);
        }
        let report = require_report_verdict(root, true, task, task).map_err(fail)?;
        let latest = cas_store::get_latest_verification_dispatch(root, &task.id).map_err(fail)?;
        if !review_required(root, task, repo, source_sha, target, Some(base), &report, latest.is_some())? {
            return Ok(None);
        }
        let dispatch = latest.filter(|d| d.state == cas_types::VerificationDispatchState::Resolved)
            .ok_or_else(|| fail("review outstanding"))?;
        let verdict = cas_store::get_verification_for_dispatch(root, &dispatch.id).map_err(fail)?
            .filter(|v| v.status == VerificationStatus::Approved)
            .ok_or_else(|| fail("review did not approve this delivery"))?;
        let (candidate, target_catch_up) = bound_candidate(root, &dispatch).map_err(fail)?
            .ok_or_else(|| fail("review has no bound candidate"))?;
        let transactional = dispatch.receipt().map_err(fail)?.transaction().is_some();
        Ok(Some(Self {
            candidate, dispatch_id: dispatch.id, verdict_id: verdict.id, target_catch_up,
            target_advance: target_advance_policy(true, &report, transactional),
        }))
    }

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

    fn reconcile_promotion(&self, mode: cas_types::DeliveryMode) -> Result<bool, String> {
        if self.promotion()?.is_some() {
            return Ok(true);
        }
        let candidate = &self.candidate;
        // A local merge whose push failed is not a landed mapping. With an
        // origin, only its tracking ref (refreshed by push and merge) can repair.
        let target = if mode == cas_types::DeliveryMode::LocalMerge {
            candidate.target_branch.clone()
        } else {
            let operations = crate::worktree::GitOperations::new(candidate.repository.clone());
            let tracked = format!("refs/remotes/origin/{}", candidate.target_branch);
            if operations.resolve_commit(&tracked).is_some() {
                tracked
            } else {
                operations
                    .fetch_merge_target(&candidate.target_branch)
                    .map_err(|error| format!("publication could not be confirmed: {error}"))?
                    .unwrap_or_else(|| candidate.target_branch.clone())
            }
        };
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

    pub fn validate_for_merge(&self, root: &Path, task: &Task) -> Result<(), MergeRecheck> {
        self.recheck(root, task, None, true)
    }

    // gate-audit[record_advance]: selector Both paths validate the approval. Only the locked merge records a target advance.
    pub(super) fn recheck(&self, root: &Path, task: &Task, base: Option<&str>, record_advance: bool) -> Result<(), MergeRecheck> {
        let changed = |reason: String| MergeRecheck::Changed(crate::gates::tag("G-104", reason));
        let candidate = &self.candidate;
        let unmeasured = |error: String| MergeRecheck::Unmeasured(crate::gates::tag("G-104", format!(
            "task {}: review {} still stands, but Cassy could not re-check it on {}: {error}. Nothing was retired; retry the merge once that is fixed",
            candidate.task_id, self.dispatch_id, candidate.target_branch)));
        let dispatch = cas_store::get_verification_dispatch(root, &self.dispatch_id)
            .map_err(|error| unmeasured(error.to_string()))?;
        let verdict = cas_store::get_verification_for_dispatch(root, &self.dispatch_id)
            .map_err(|error| unmeasured(error.to_string()))?;
        if dispatch.state != cas_types::VerificationDispatchState::Resolved
            || !verdict.is_some_and(|verdict| {
                verdict.id == self.verdict_id && verdict.status == VerificationStatus::Approved
            })
        {
            return Err(changed("the exact candidate approval is no longer current".into()));
        }
        let report = require_report_verdict(root, true, task, task);
        let Ok(report) = report else {
            return Err(changed("the approved report proof is no longer current".into()));
        };
        if report.covered() && !report.approves(&self.dispatch_id, &self.verdict_id) {
            return Err(changed("the approved report proof is no longer current".into()));
        }
        let standing = match base {
            Some(sha) => candidate.validate_at(root, task, sha),
            None => candidate.validate_on_target(root, task),
        };
        match standing.map_err(&unmeasured)? {
            Standing::Stands { target, tree } => {
                if record_advance && self.target_advance == TargetAdvancePolicy::RequireDisjoint && target != candidate.target_sha {
                    self.record_target_advance(&target, &tree).map_err(&unmeasured)?;
                }
                Ok(())
            }
            Standing::Landed => Ok(()),
            other => Err(changed(other.cause(&candidate.target_branch))),
        }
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

    pub fn verify_landing(&self, landed: &str) -> Result<(), String> {
        let candidate = &self.candidate;
        if self.target_advance == TargetAdvancePolicy::RequireDisjoint {
            let target = candidate.review_base(landed)?;
            if target != candidate.target_sha {
                let tree = candidate.standing_on(&target)
                    .and_then(|standing| standing.tree(&candidate.target_branch))
                    .map_err(|error| crate::gates::tag("G-104", error))?;
                candidate.verify_landed_tree(landed, &tree)?;
                return self.record_target_advance(&target, &tree);
            }
        }
        candidate.verify_landing(landed)
    }

    pub fn promote(&self, landed: &str) -> Result<(), String> {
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
    /// cas-8ac3: record this delivery's own commit in a published batch as
    /// its landing; the batch head above it is later target progress.
    pub(crate) fn promote_batch_landing(&self, landed: &str) -> Result<(), String> {
        if self.promotion()?.is_none() {
            self.promote(landed)?;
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
    pub fn verify_premerge_promotion(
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
        if !task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
            git(&candidate.repository, &["merge-base", "--is-ancestor", anchor, &candidate.source_sha]).is_ok()
        }) && !crate::tools::core::task::lifecycle::close_ops::verified_delivery::batch_landed_anchor_carries_review(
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
        if !approval.reconcile_promotion(task.delivery_mode).map_err(fail)? {
            return Err(fail(
                "candidate has no matching landed mapping; close cannot dispatch another verifier",
            ));
        }
        Ok(())
    }

    // gate[N-15 notice]: Candidate verification handoff or automatic verifier launch
    pub fn emit_premerge_review_handoff(
        &self,
        task: &Task,
        dispatch: &VerificationDispatch,
    ) -> Result<Option<std::thread::JoinHandle<()>>, McpError> {
        let _phase = crate::tools::service::mutation_receipt::phase("dispatch");
        if self.daemon.is_some() {
            return match automatic::launch(self, task, dispatch) {
                Ok(handle) => Ok(handle),
                Err(error) => {
                    automatic::launch_failed(self, dispatch, &error).map_err(fail)?;
                    Ok(None)
                }
            };
        }
        if self.current_verification_config().verification_advisory_only() && task.task_type != cas_types::TaskType::Epic {
            let agents = self.open_agent_store()?.list(None).map_err(fail)?;
            let recipient = crate::supervisor_notices::resolve(&agents, Some(&dispatch.owner_agent_id), None);
            crate::supervisor_notices::enqueue_once(&self.cas_root, &recipient, "advisory_review_requested",
                &format!("Advisory review available for {}. Get the independent review instructions with verification action=review_prompt task_id={}. Dispatch {}.", task.id, task.id, dispatch.id),
                &dispatch.id, Some(serde_json::json!({"task_id":task.id,"dispatch_id":dispatch.id}))).map_err(fail)?;
            return Ok(None);
        }
        let queue = crate::store::open_prompt_queue_store(&self.cas_root).map_err(fail)?;
        let location = dispatch.repository.as_ref().map(|proof| format!(
            "Review the disposable candidate at {} (head {}). PASS continues this merge; no worker close retry or second verifier is needed.",
            proof.worktree_root, proof.head_commit,
        ));
        crate::tools::core::task::lifecycle::supervisor_push::emit_candidate_verification_handoff(
            &self.cas_root, queue.as_ref(), dispatch, task.assignee.as_deref().unwrap_or("worker"),
            location.as_deref().unwrap_or("Review the exact candidate bound to this dispatch."),
            &automatic::retry_call(&self.cas_root, dispatch),
        ).map_err(fail)?;
        Ok(None)
    }

    pub(crate) fn advisory_dispatch(
        &self, task: &Task, requester: &str,
    ) -> Result<VerificationDispatch, McpError> {
        let owner = self.verification_dispatch_owner(requester)?;
        let boundary = if let Some(anchor) = &task.deliverables.factory_branch_anchor {
            let (repo, _) = crate::qa_batch::task_context(&self.cas_root, task).map_err(fail)?;
            let proof = crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                &repo, anchor, vec![anchor.clone()]).map_err(fail)?;
            cas_types::VerificationProofBoundary::task_at(proof)
        } else {
            cas_types::VerificationProofBoundary::task()
        };
        let report = require_report_verdict(&self.cas_root, true, task, task).map_err(fail)?
            .retire_stale(&self.cas_root).map_err(fail)?;
        let conn = cas_store::shared_db::open_writable(&self.cas_root.join("cas.db")).map_err(fail)?;
        cas_store::shared_db::install_busy_handler(&conn).map_err(fail)?;
        cas_store::create_verification_dispatch_reviewing_with_conn(
            &conn, &task.id, &owner, &owner, &boundary, report.proof_to_record().as_deref(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).map_err(fail)
    }

    pub(super) fn advisory_verdict_notice(
        &self, dispatch: &VerificationDispatch, verdict: &Verification,
    ) -> Result<String, McpError> {
        let agents = self.open_agent_store()?.list(None).map_err(fail)?;
        let recipient = crate::supervisor_notices::resolve(&agents, Some(&dispatch.owner_agent_id), None);
        let issues = serde_json::to_string(&verdict.issues).map_err(fail)?;
        crate::supervisor_notices::enqueue_once(&self.cas_root, &recipient, "advisory_verification",
            &format!("Advisory review for {} ({}): {}\n{}\nFindings: {}",
                dispatch.task_id, dispatch.id, verdict.status, verdict.summary, issues),
            &verdict.id, Some(serde_json::json!({"task_id":dispatch.task_id, "dispatch_id":dispatch.id,
                "verdict_id":verdict.id, "reviewed_head":dispatch.repository.as_ref().map(|repo| &repo.head_commit)})),
        ).map_err(fail)?;
        Ok("\nAdvisory findings sent to the supervisor.".into())
    }

    pub async fn continue_premerge_after_verdict(
        &self,
        dispatch: &VerificationDispatch,
        status: VerificationStatus,
    ) -> Result<String, McpError> {
        if self.current_verification_config().verification_advisory_only() {
            let verdict = cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?
                .ok_or_else(|| fail("advisory verdict is missing"))?;
            return self.advisory_verdict_notice(dispatch, &verdict);
        }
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
        if status == VerificationStatus::Approved {
            if let Some(superseded) = automatic::retire_superseded_approval_for_dispatch(self, dispatch).map_err(fail)? {
                return Ok(format!("\n{superseded}"));
            }
            if queued || automatic::owns(&self.cas_root, dispatch) {
                return automatic::approved(self, dispatch).await;
            }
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
            crate::tools::core::task::repair_class::class_audit_gap(&self.cas_root, &task.id));
        let action = match (rejection, class_gap) {
            (Some(_), _) if verdict.as_ref().is_some_and(Verification::rejects_on_warnings_only) => format!("Queued merge dropped, not landed. {} Unrelated deliveries may continue.",
                accept_rejection(verdict.as_ref(), &task.id, &dispatch.id)),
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
        use crate::tools::core::task::lifecycle::supervisor_push;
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
        if crate::tools::core::task::repair_class::class_audit_gap(&self.cas_root, &task.id).is_some() {
            return Ok(None);
        }
        let blocking = verdict.is_some_and(|row| row.status == VerificationStatus::Rejected
            && row.issues.iter().any(|issue| issue.severity == IssueSeverity::Blocking));
        if !blocking || !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::Blocked)
            || !supervisor_push::returned_task_owner_reachable(&self.cas_root, task).map_err(fail)?
        { return Ok(None); }
        let Some(candidate) = candidate_for_dispatch(&self.cas_root, dispatch).map_err(fail)? else { return Ok(None); };
        let reason = format!("Automatic repair for dispatch {}.\n{findings}", dispatch.id);
        let outcome = cas_store::auto_return_premerge_rejection(&self.cas_root, &task.id,
            &dispatch.owner_agent_id, &reason, &dispatch.id, &candidate.source_sha)
            .map_err(|error| crate::tools::core::task::repeat_review::transition_error(error))?;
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
            target_sha: review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?,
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

    fn premerge_repair_allows_same_tip(
        &self,
        current: &Task,
        receipt: &cas_types::PremergeRepair,
    ) -> Result<bool, McpError> {
        if cas_store::premerge_repair_criteria_amended(&self.cas_root, &current.id, receipt)
            .map_err(fail)?
        {
            return Ok(true);
        }
        let named = cas_store::premerge_repair_named_artifacts(&self.cas_root, &current.id, receipt)
            .map_err(fail)?;
        if named.is_empty() {
            return Ok(false);
        }
        // Verify every named repair artifact's bytes/proof before unlocking
        // same-commit re-review so tampered, missing, or revoked evidence refuses.
        for record in &named {
            let verified = if record.status == "committed" {
                crate::artifacts::proof::fetch_task(&self.cas_root, &current.id, &record.id)
                    .map(|_| ())
            } else {
                verified_local_artifact_path(&self.cas_root, &current.id, record).map(|_| ())
            };
            if let Err(error) = verified {
                let mut refusal = fail(format!(
                    "the automatic repair's named artifact {} ({}) failed verification: {error:#}",
                    record.id, record.name
                ));
                refusal.data = Some(serde_json::json!({
                    "reason": "premerge_repair_requires_new_commit",
                    "dispatch_id": receipt.dispatch_id,
                }));
                return Err(refusal);
            }
        }
        Ok(true)
    }

    /// Return a reusable approval, or dispatch this delivery's existing task
    /// verifier and return a hold. This runs before acquiring the target lock.
    // gate[G-104 merge-admission as-of]: Pre-merge verification hold on the candidate
    pub fn prepare_premerge_verification(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
    ) -> Result<Option<Approval>, McpError> {
        self.prepare_premerge_verification_with_target(task, repo, source, target, None)
    }

    pub(crate) fn prepare_premerge_verification_with_target(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
        prefetched_target: Option<&TargetRefresh>,
    ) -> Result<Option<Approval>, McpError> {
        // A target/context change must not buy another review of an unchanged
        // rejected delivery. The replicated receipt survives dispatch invalidation.
        let current = self.open_task_store()?.get(&task.id).map_err(fail)?;
        if crate::cloud::peer_mailbox::train_parks::owner_train(&self.cas_root,&current).map_err(fail)?.is_some() {
            let actor = self.open_agent_store()?.get(&self.get_agent_id()?).map_err(fail)?;
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&current,&actor).map_err(fail)?;
        }
        crate::cloud::peer_mailbox::train_parks::require_admitted(&self.cas_root,&current).map_err(fail)?;
        let config = self.current_verification_config();
        if config.verification_advisory_only() { return Ok(None); }
        // Every pre-merge review starts here, whoever moved the delivery.
        if let Some(owed) = crate::tools::core::task::repeat_review::approach_ruling_owed(&self.cas_root, &task.id, None).map_err(fail)? {
            return Err(owed);
        }
        let source_tip = if current.deliverables.premerge_repair.is_some() {
            Some(git(repo, &["rev-parse", source]).map_err(fail)?)
        } else {
            None
        };
        if let Some(receipt) = source_tip
            .as_deref()
            .and_then(|tip| active_premerge_repair(&self.cas_root, &current, Some(tip)))
            && !self.premerge_repair_allows_same_tip(&current, &receipt)?
        {
            let mut error = fail("the automatic repair needs a new source commit, amended acceptance criteria followed by a supervisor decision note, or a fresh non-revoked task repair artifact named by a supervisor decision note, before another review");
            error.data = Some(serde_json::json!({"reason": "premerge_repair_requires_new_commit", "dispatch_id": receipt.dispatch_id}));
            return Err(error);
        }
        if !config.verification_enabled() {
            return Ok(None);
        }
        let report = require_report_verdict(&self.cas_root, true, &current, task)
            .and_then(|gate| gate.retire_stale(&self.cas_root))
            .map_err(|message| fail(crate::gates::tag("G-68", message)))?;
        let latest = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)?;
        if let Some(dispatch) = latest.as_ref()
            && let Some(verdict) = independent_rejection(&self.cas_root, &current, dispatch).map_err(fail)?
        {
            return Err(fail(format!(
                "INDEPENDENT_REVIEW_REJECTED: {verdict} rejected this delivery; return it with {}task action=request_changes id={}",
                crate::tools::core::guidance::caller_prefix(), task.id,
            )));
        }
        // A prior dispatch already rules out both delivery-specific exemptions.
        // Otherwise refresh once, before a skip can return from this function.
        let mut target_refresh = prefetched_target.cloned();
        if latest.is_none() {
            ensure_target_refreshed(&mut target_refresh, repo, target, task.delivery_mode)?;
        }
        let base = target_refresh.as_ref().and_then(TargetRefresh::resolved).map(str::to_string);
        if !review_required(&self.cas_root, &current, repo, source, target, base.as_deref(), &report, latest.is_some())? {
            return Ok(None);
        }
        // A peer machine's committed evidence lands where the verifier reads,
        // before the digest so a restored LEDGER.md is part of this candidate.
        crate::artifacts::proof::materialize_peer_evidence(&self.cas_root, task).map_err(fail)?;
        materialize_parent_plan_artifacts(&self.cas_root, task).map_err(fail)?;
        let source_tip = match source_tip {
            Some(tip) => tip,
            None => git(repo, &["rev-parse", source]).map_err(fail)?,
        };
        let repair_artifacts =
            materialize_repair_artifacts(&self.cas_root, &current, Some(&source_tip)).map_err(fail)?;
        let digest = context_digest_for_tip(&self.cas_root, task, Some(&source_tip)).map_err(fail)?;
        let repository = repo.canonicalize().map_err(|error| {
            fail(format!("could not resolve candidate repository {}: {error}", repo.display()))
        })?;
        if !report.covered()
            && let Some(approval) = carryover::reuse(
                self,
                task,
                repo,
                source,
                target,
                &digest,
                latest.as_ref(),
                &mut target_refresh,
            )?
        {
            return Ok(Some(approval));
        }
        let mut inherited_supervisor_call = None;
        let mut drifted_dispatch = None;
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
            let target_advance = target_advance_policy(approved, &report, receipt.transaction().is_some());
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
                if approval.reconcile_promotion(task.delivery_mode).map_err(fail)? {
                    return Ok(Some(approval));
                }
            }
            let same_boundary = candidate.context_digest == digest
                && candidate.repository == repository
                && candidate.source_branch == source
                && candidate.target_branch == target;
            if same_boundary && target_advance == TargetAdvancePolicy::RequireDisjoint {
                ensure_target_refreshed(&mut target_refresh, repo, target, task.delivery_mode)?;
            }
            let standing = (same_boundary
                && !unbound_report_approval
                && dispatch.state != cas_types::VerificationDispatchState::Invalidated)
                .then(|| {
                    if let Some(error) = target_refresh.as_ref().and_then(TargetRefresh::fetch_error) {
                        Err(format!("could not refresh origin/{target}: {error}"))
                    } else {
                        candidate.validate_on_target(&self.cas_root, task)
                    }
                });
            let transactional_proof = || receipt.transaction().is_some()
                && repository_proof::verify_repository_proof(&candidate.proof).is_ok();
            let unmeasured = match &standing {
                Some(Err(error)) if !transactional_proof() => Some(error.clone()),
                _ => None,
            };
            let keeps_review = match &standing {
                Some(Ok(Standing::Stands { .. } | Standing::Landed) | Err(_)) => true,
                Some(Ok(Standing::Changed(_) | Standing::Conflicts { .. })) => transactional_proof(),
                None => false,
            };
            if keeps_review {
                if dispatch.state == cas_types::VerificationDispatchState::Resolved
                    && let Some(verdict) =
                        verdict.filter(|verdict| verdict.status == VerificationStatus::Approved)
                {
                    if let Some(error) = unmeasured {
                        let mut refusal = premerge_verification_refusal(format!(
                            "task {}: review {} still stands, but Cassy could not re-check it on {target}: {error}. Nothing was retired; retry the merge once that is fixed",
                            task.id, dispatch.id,
                        ));
                        refusal.data = Some(serde_json::json!({
                            "reason": "review_recheck_failed", "dispatch_id": dispatch.id,
                        }));
                        return Err(refusal);
                    }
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
                    return Err(review_hold("verifier_replacement_scheduled", dispatch,
                        owed_batch_qa(self, task, repo, target, &candidate),
                        "An automatic verifier replacement is scheduled on this exact dispatch. Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier"));
                }
                if dispatch.state == cas_types::VerificationDispatchState::TimedOut {
                    return Err(premerge_verification_refusal(format!(
                        "exact dispatch {} timed out. A registered supervisor must recover it. {} Then the supervisor retries {}factory action=worktree_merge id={} task_id={}. Do not ask the worker to finish an expired review.",
                        dispatch.id,
                        direct_verdict(dispatch),
                        crate::tools::core::guidance::supervisor_prefix(),
                        source,
                        task.id,
                    )));
                }
                let live = dispatch.deadline_at > chrono::Utc::now();
                let route = if live {
                    String::new()
                } else {
                    format!(" {}", direct_verdict(dispatch))
                };
                if matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed
                ) {
                    // The handoff above may have found the dispatch claimed meanwhile.
                    let current = cas_store::get_verification_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?;
                    let unclaimed = current.state == cas_types::VerificationDispatchState::Pending;
                    let route = if unclaimed { format!(" {}", direct_verdict(dispatch)) } else { route };
                    let batch_qa = owed_batch_qa(self, task, repo, target, &candidate);
                    if let Some(question) = open_question(&self.cas_root, &current).map_err(fail)? {
                        return Err(review_hold("manual_verifier_pending", &current, batch_qa, &question_route(&current, &question)));
                    }
                    let (reason, holder) = if !unclaimed && automatic::owns(&self.cas_root, &current) {
                        ("automatic_verifier_running", "The automatic verifier is reviewing")
                    } else if unclaimed {
                        ("manual_verifier_pending", "No verifier has claimed")
                    } else {
                        ("manual_verifier_pending", "A verifier holds")
                    };
                    return Err(review_hold(reason, &current, batch_qa, &format!(
                        "{holder} this exact candidate ({:?}). Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier{}{route}",
                        current.state, if route.is_empty() { "" } else { "." })));
                }
                return Err(premerge_verification_refusal(format!(
                    "task {}: merge held on verification dispatch {} ({:?}); finish this exact verdict before retrying the merge.{route} {}",
                    task.id, dispatch.id, dispatch.state, accept_rejection(
                        cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?.as_ref(), &task.id, &dispatch.id)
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
        // Parking changes the status and may pin the first anchor. A detached
        // build started now cannot continue across that delivery boundary.
        if task.status == cas_types::TaskStatus::InProgress && task.task_type != cas_types::TaskType::Epic {
            return Err(McpError::invalid_params(
                format!("Task {} is still in progress. Retry worktree_merge after the worker parks the delivery.", task.id),
                Some(serde_json::json!({"reason": "delivery_not_parked"})),
            ));
        }
        crate::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
            &self.cas_root,
            task,
            true,
        )
        .map_err(fail)?;
        ensure_target_refreshed(&mut target_refresh, repo, target, task.delivery_mode)?;
        if let Some(error) = target_refresh.as_ref().and_then(TargetRefresh::fetch_error) {
            return Err(fail(format!(
                "could not refresh origin/{target} before preparing verification candidate: {error}. Retry once origin is reachable"
            )));
        }
        let candidate = self.build_verification_candidate(
            task,
            repo,
            source,
            target,
            digest,
            inherited_supervisor_call,
        )?;
        let _retired = RetiredQueuedMerge {
            core: self,
            replaced: drifted_dispatch
                .map(|id| cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, id))
                .transpose()
                .map_err(fail)?,
        };
        candidate.validate(&self.cas_root, task).map_err(fail)?;
        test_receipts::record(&candidate, task).map_err(fail)?;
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
        let conn = cas_store::shared_db::open_writable(&self.cas_root.join("cas.db")).map_err(fail)?;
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
        if let Err(error) = review_scope::record_for_dispatch(self, &current, &dispatch, &repair_artifacts) {
            if !repair_artifacts.is_empty() {
                return Err(fail(error));
            }
            tracing::warn!(task_id = %task.id, dispatch_id = %dispatch.id, %error, "review scope not recorded at dispatch creation");
        }
        if let Err(error) = carryover::record_scope(&self.cas_root, task, &candidate) {
            tracing::warn!(task_id = %task.id, %error, "plan scope not recorded; a merge-only re-park will dispatch a new review");
        }
        let batch_qa = owed_batch_qa(self, task, repo, target, &candidate);
        if self.emit_premerge_review_handoff(task, &dispatch)?.is_some() || automatic::owns(&self.cas_root, &cas_store::get_verification_dispatch(&self.cas_root, &dispatch.id).map_err(fail)?) {
            return Err(review_hold("automatic_verifier_scheduled", &dispatch, batch_qa,
                "Automatic verifier startup is scheduled. Approval continues the merge automatically; verdicts needing attention wake you. Do not spawn another verifier"));
        }
        Err(review_hold("manual_verifier_pending", &dispatch, batch_qa, &format!(
            "Approval continues the merge automatically; a rejection drops it and wakes you. {}", direct_verdict(&dispatch))))
    }

    pub fn build_completion_candidate(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
    ) -> Result<Candidate, McpError> {
        crate::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
            &self.cas_root,
            task,
            true,
        )
        .map_err(fail)?;
        let source_tip = git(repo, &["rev-parse", source]).map_err(fail)?;
        let candidate = self.build_verification_candidate(
            task,
            repo,
            source,
            target,
            context_digest_for_tip(&self.cas_root, task, Some(&source_tip)).map_err(fail)?,
            None,
        )?;
        candidate.validate(&self.cas_root, task).map_err(fail)?;
        Ok(candidate)
    }

    pub fn build_verification_candidate_for_batch(
        &self, task: &Task, repo: &Path, source: &str, target: &str,
    ) -> Result<Candidate, McpError> {
        let source_tip = git(repo, &["rev-parse", source]).map_err(fail)?;
        // Production QA needs the built tree in this merge attempt. Only verifier
        // preparation can detach and resume by dispatching a review.
        self.build_verification_candidate_sync(
            task,
            repo,
            source,
            target,
            context_digest_for_tip(&self.cas_root, task, Some(&source_tip)).map_err(fail)?,
            None,
        )
    }

    pub fn build_verification_candidate(
        &self,
        task: &Task,
        repo: &Path,
        source: &str,
        target: &str,
        digest: String,
        inherited_supervisor_call: Option<InheritedSupervisorCall>,
    ) -> Result<Candidate, McpError> {
        let source_sha = git(repo, &["rev-parse", source]).map_err(fail)?;
        let target_sha = review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?;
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
        let wait = cas_types::test_wait("candidate_preparation").unwrap_or(std::time::Duration::from_secs(20));
        match bounded_candidate_preparation(key, wait,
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

    pub fn build_verification_candidate_sync(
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
        let target_sha = review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?;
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
            return self.record_candidate(task, candidate);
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
        self.record_candidate(task, candidate)
    }

    fn record_candidate(&self, task: &Task, candidate: Candidate) -> Result<Candidate, McpError> {
        let files = candidate.changed_paths().map_err(fail)?;
        let store = self.open_task_store()?;
        let mut current = store.get(&task.id).map_err(fail)?;
        if current.is_terminal() || current.status != task.status
            || current.deliverables.delivery_cycle != task.deliverables.delivery_cycle
            || current.deliverables.factory_branch_anchor != task.deliverables.factory_branch_anchor
            || current.deliverables.work_target != task.deliverables.work_target
        {
            return Err(fail("delivery changed during candidate preparation"));
        }
        let expected = current.clone();
        current.deliverables.files_changed = files;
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
        }
        if current.notes != expected.notes
            || current.deliverables.files_changed != expected.deliverables.files_changed
        {
            store.update_if_current(&current, &expected).map_err(fail)?;
        }
        Ok(candidate)
    }
}
