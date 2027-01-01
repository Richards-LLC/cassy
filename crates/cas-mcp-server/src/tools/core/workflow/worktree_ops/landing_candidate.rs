//! CI v2 phase 2 (cas-8ac3): prove the exact landing tree.
//!
//! On a branch that takes landing receipts ([`landing_receipt`]), parked
//! deliveries wait in one queue per target. A candidate merges a group of
//! eligible deliveries onto the target's fetched tip, one commit per delivery
//! with the repository's generated output inside it. Its head is pushed to
//! `factory/candidate/<worker>/<head>`, where the full suite runs once, and the
//! target fast-forwards to that head on its receipt, so main CI reuses the
//! proof by tree hash.
//!
//! No timer batches work: a candidate is built only when none is in flight,
//! from deliveries whose required reviews stand. An idle queue can prove one
//! queued review alone. Its run yields to approved work and cannot be used
//! until that dispatch approves the exact delivery. A group holding a P0 goes
//! first, then displaced approvals. A moved target or a changed member spends
//! the proof and the candidate is rebuilt. A red batch drops the one member whose
//! own tip run is red and proves the reduced batch once; with no single
//! culprit, or a red re-proof, a multi-member batch bisects into halves until a
//! failing member is isolated. Surviving deliveries re-batch ahead of fresh
//! arrivals after a peer leaves or fails. A red proof never
//! lands a member, and a batch lands only once each member passed its own
//! merge gates.
//!
//! A proof covers one base, one head and one ordered list of deliveries, each
//! still parked at its commit for this repository and target. Admission and
//! the confirmation before the merge both measure all of it again; anything
//! that changed spends the proof, and anything unmeasured holds the landing.

use cas_workflow::landing_line::ProvenCandidate;
use super::*;
use super::super::premerge_verification::{self as review, Approval};
use crate::factory_ci_retry::{CiStatus, Retry};
use crate::worktree::GitOperations;
use landing_receipt::{Jobs, Policy, Refusal};
use serde::{Deserialize, Serialize};

/// A candidate with no required job running and no receipt is unproven this
/// long after its push or last finished check: its CI never started, or it
/// skipped the suite.
const START_GRACE_MINUTES: i64 = 10;
/// A red run's log can take this long to appear before the notice goes without it.
const FAILED_LOG_WAIT_MINUTES: i64 = 5;
const FAILED_LOG_TIMEOUT: Duration = Duration::from_secs(30);
/// Tests one job names in a red notice.
const MAX_NAMED_TESTS: usize = 10;
const MAX_RETIRED_COMMITS: usize = 64;
/// The daemon passes over the queue every ten seconds and each pass reads the
/// candidate's CI again, so a finished run is seen by the next one.
pub(super) const CANDIDATE_CI_TTL: Duration = Duration::from_secs(8);
/// A pass that only settles the queue holds its lock about a second.
const QUEUE_WAIT: Duration = Duration::from_secs(3);

/// `worktree_merge` refusals that hold a merge on the delivery's own review.
pub const REVIEW_HOLD_REASONS: [&str; 5] = [
    "automatic_verifier_scheduled",
    "automatic_verifier_running",
    "manual_verifier_pending",
    "verifier_replacement_scheduled",
    "candidate_preparation_pending",
];

/// One delivery in a target's landing queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// The parked task, or the `merge-<sha>` key of a merge that names none.
    pub task: String,
    pub branch: String,
    pub sha: String,
    /// A parked delivery stands while its task stays parked at `sha`; any
    /// other merge stands while its branch stays at `sha`.
    pub parked: bool,
    #[serde(default)]
    pub allow_trunk: bool,
}

impl Member {
    fn same_revision(&self, other: &Self) -> bool {
        self.task == other.task && self.branch == other.branch && self.sha == other.sha && self.parked == other.parked
    }
}

/// The merge of `members` onto `base`, pushed for one full CI run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub(super) base: String,
    pub(super) members: Vec<Member>,
    /// `commits[i]` merges `members[i]` onto `commits[i - 1]` (or `base`).
    pub(super) commits: Vec<String>,
    pub(super) reference: String,
    published_at: chrono::DateTime<chrono::Utc>,
    /// Only an idle queue publishes a single delivery still under review.
    #[serde(default)]
    review_dispatch: Option<String>,
    /// The reduced batch that re-proves a red batch, once.
    reproof: bool,
    /// Republished after a cancelled required job, once.
    republished: bool,
    /// Deliveries that passed every gate of their own merge for this head.
    admitted: Vec<Admitted>,
}

impl Candidate {
    pub(super) fn head(&self) -> &str {
        self.commits.last().map_or(self.base.as_str(), String::as_str)
    }

    fn position(&self, member: &Member) -> Option<usize> {
        self.members.iter().position(|own| own == member)
    }
}

/// A member that passed its own merge gates, with the review (dispatch,
/// verdict) that approved it. The head lands once every member is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Admitted {
    task: String,
    review: Option<(String, String)>,
}

/// A delivery proven red alone. The merge request it was proven for ends, even
/// when the target has moved since. Only a new request proves it again, and
/// only on another target tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Red {
    member: Member,
    #[serde(default)] // Older queues recorded no base: any tip is another one.
    base: String,
    #[serde(default)]
    at: Option<chrono::DateTime<chrono::Utc>>,
    head: String,
    job: Option<String>,
    url: Option<String>,
    reason: String,
}

/// Why a build left a delivery out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Cause {
    /// A measured conflict with the target.
    Conflict,
    /// The merge or the repository's regeneration step failed.
    Generation,
    /// The candidate was built and could not be pushed: every pass tries
    /// again. The other causes wait for a moved target or the delivery's own merge.
    Publication,
}

/// A delivery the last build could not take, alone on the target's tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unbuilt {
    member: Member,
    base: String,
    cause: Cause,
    reason: String,
}

impl Unbuilt {
    fn explain(&self, target: &str) -> String {
        let next = match self.cause {
            Cause::Conflict => "",
            Cause::Generation => " Its merge request stays, and it is built again when the target moves.",
            Cause::Publication => " Its merge request stays, and the next pass publishes it again.",
        };
        format!(
            "LANDING CANDIDATE NOT BUILT: {} at {} has no candidate on {target} at {}: {}.{next}",
            self.member.task, self.member.sha, self.base, self.reason,
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Rebuild {
    base: String,
    losses: Vec<PeerLoss>,
    reported: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PeerLoss {
    survivor: Member,
    since: chrono::DateTime<chrono::Utc>,
    repeat_cause: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    waiting: Vec<Member>,
    singles: Vec<Member>,
    /// Displaced groups and bisection halves, separate from fresh arrivals.
    /// Membership survives a queue reload. Approval is measured at selection.
    pending_batches: Vec<Vec<Member>>,
    /// Only halves of the same red proof may rejoin after isolation.
    bisections: Vec<Vec<Member>>,
    /// A reduced batch must bisect if its next proof is also red.
    reproof: Vec<Member>,
    rebuild: Option<Rebuild>,
    candidate: Option<Candidate>,
    red: Vec<Red>,
    unbuilt: Vec<Unbuilt>,
    retired_commits: Vec<String>,
}

impl State {
    fn members(&self) -> impl Iterator<Item = &Member> {
        self.waiting.iter()
            .chain(&self.singles)
            .chain(self.pending_batches.iter().flatten())
            .chain(self.candidate.iter().flat_map(|candidate| &candidate.members))
            .chain(self.red.iter().map(|red| &red.member))
            .chain(self.unbuilt.iter().map(|unbuilt| &unbuilt.member))
    }

    /// The trunk authorization of `member`'s revision after another call for
    /// it: both must grant it, so no call widens what is queued. Its place and
    /// its proof do not depend on the flag.
    fn narrow_trunk(&mut self, member: &Member) -> Member {
        let allow_trunk = member.allow_trunk
            && self.members().filter(|own| own.same_revision(member)).all(|own| own.allow_trunk);
        self.waiting.iter_mut()
            .chain(&mut self.singles)
            .chain(self.pending_batches.iter_mut().flatten())
            .chain(self.bisections.iter_mut().flatten())
            .chain(&mut self.reproof)
            .chain(self.candidate.iter_mut().flat_map(|candidate| &mut candidate.members))
            .chain(self.red.iter_mut().map(|red| &mut red.member))
            .chain(self.unbuilt.iter_mut().map(|unbuilt| &mut unbuilt.member))
            .filter(|own| own.same_revision(member))
            .for_each(|own| own.allow_trunk = allow_trunk);
        Member { allow_trunk, ..member.clone() }
    }

    fn passive_member(&self, member: &Member) -> Member {
        self.members().find(|own| own.allow_trunk && own.same_revision(member))
            .unwrap_or(member).clone()
    }

    /// Someone asked again to merge `member`: what it was refused for on
    /// another tip, or could not be built for, is measured anew.
    fn ask_again(&mut self, member: &Member, tip: &str) {
        let red: Vec<Red> = self.red.extract_if(.., |red| red.member == *member && red.base != tip).collect();
        let unbuilt = self.unbuilt
            .extract_if(.., |unbuilt| unbuilt.member == *member && unbuilt.cause != Cause::Publication).count();
        for red in &red {
            self.remember_retired(std::slice::from_ref(&red.head));
        }
        if !red.is_empty() || unbuilt > 0 {
            self.waiting.push(member.clone());
        }
    }

    fn prepend(&mut self, batch: Vec<Member>) {
        if !batch.is_empty() {
            self.pending_batches.insert(0, batch);
        }
    }

    fn bisect(&mut self, mut members: Vec<Member>) {
        if !self.bisections.iter().any(|family| family.contains(&members[0])) {
            self.bisections.push(members.clone());
        }
        let right = members.split_off(members.len().div_ceil(2));
        self.pending_batches.splice(0..0, [members, right]);
    }

    fn rejoin(&mut self, candidate: &Candidate, mut survivors: Vec<Member>) {
        if let Some(index) = self.bisections.iter()
            .position(|family| candidate.members.iter().all(|member| family.contains(member)))
        {
            let family = self.bisections.swap_remove(index);
            let siblings = self.pending_batches.extract_if(.., |batch| batch.iter().all(|member| family.contains(member)));
            survivors.extend(siblings.flatten());
        }
        self.prepend(survivors);
    }

    fn retain_pending(&mut self, keep: impl Fn(&Member) -> bool) {
        for batch in &mut self.pending_batches {
            batch.retain(&keep);
        }
        self.pending_batches.retain(|batch| !batch.is_empty());
        // Retire scheduling metadata with its exact revision. A replacement
        // or a standalone retry cannot inherit a place in a red split.
        let grouped = |member: &Member| self.pending_batches.iter().any(|batch| batch.contains(member))
            || self.unbuilt.iter().any(|item| item.cause == Cause::Publication && &item.member == member)
            || self.candidate.as_ref().is_some_and(|candidate| candidate.members.contains(member));
        self.bisections.retain_mut(|family| {
            family.retain(&grouped);
            family.len() > 1
        });
        self.reproof.retain(|member| grouped(member));
    }

    fn record_loss(&mut self, candidate: &Candidate, live: &[Member], cause: &str) {
        if live.is_empty() || live.len() == candidate.members.len() {
            return;
        }
        let history = self.rebuild.get_or_insert_with(|| Rebuild { base: candidate.base.clone(), ..Rebuild::default() });
        if history.reported { return }
        let departed = candidate.members.iter().filter(|member| !live.contains(member))
            .map(|member| member.task.as_str()).collect::<Vec<_>>().join(", ");
        for member in live.iter().filter(|member| member.parked) {
            if let Some(loss) = history.losses.iter_mut().find(|loss| loss.survivor.same_revision(member)) {
                loss.repeat_cause = Some(format!("{departed} {cause}"));
            } else {
                history.losses.push(PeerLoss {
                    survivor: member.clone(), since: candidate.published_at, repeat_cause: None,
                });
            }
        }
    }

    fn protect(&mut self, candidate: &Candidate, mut live: Vec<Member>) {
        if !live.is_empty() && live.len() < candidate.members.len() {
            // An exempt delivery has no verdict. Keep the ones that already
            // passed their gates together, but never carry admissions over.
            let confirmed = live.extract_if(.., |member| candidate.admitted.iter()
                .any(|own| own.task == member.task && own.review.is_none())).collect();
            self.rejoin(candidate, live);
            self.prepend(confirmed);
        } else {
            self.prepend(live);
        }
    }

    fn dissolve(&mut self, task: &str, loss: Option<&str>) -> Candidate {
        let candidate = self.candidate.take().expect("candidate in flight");
        let live: Vec<_> = candidate.members.iter().filter(|own| own.task != task).cloned().collect();
        if let Some(cause) = loss {
            self.record_loss(&candidate, &live, cause);
        }
        self.protect(&candidate, live);
        candidate
    }

    fn remember_retired(&mut self, commits: &[String]) {
        for commit in commits {
            if commit.is_empty() {
                continue;
            }
            self.retired_commits.retain(|seen| seen != commit);
            self.retired_commits.push(commit.clone());
        }
        if let Some(excess) = self.retired_commits.len().checked_sub(MAX_RETIRED_COMMITS) {
            self.retired_commits.drain(..excess);
        }
    }
}

fn queue_path(root: &Path, repo: &Path, target: &str) -> PathBuf {
    root.join("landing-candidates")
        .join(format!("{}.json", crate::worktree::target_lock::delivery_target_key(&queue_repo(repo), target)))
}

fn queue_repo(repo: &Path) -> PathBuf {
    GitOperations::new(repo.to_path_buf()).canonical_repo_key().unwrap_or_else(|_| repo.to_path_buf())
}

/// An unreadable queue is empty: its deliveries are staged again and proven
/// again, and nothing lands without a receipt read at the gate.
fn read_state(path: &Path) -> State {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(path = %path.display(), %error, "landing queue unreadable; starting empty");
            State::default()
        }),
        Err(_) => State::default(),
    }
}

/// One target's queue, held under its lock.
struct Queue {
    path: PathBuf,
    state: State,
    _lock: crate::worktree::target_lock::DeliveryTargetLock,
}

impl Queue {
    /// `None` while another pass holds the queue, typically to build a candidate.
    fn open(root: &Path, repo: &Path, target: &str) -> Result<Option<Self>, String> {
        let lock = crate::worktree::target_lock::try_lock_delivery_target(
            root, &queue_repo(repo), &format!("landing-queue:{target}"),
        ).map_err(|error| format!("landing queue lock for {target} is unavailable: {error}"))?;
        let path = queue_path(root, repo, target);
        Ok(lock.map(|lock| Self { state: read_state(&path), path, _lock: lock }))
    }

    /// [`Queue::open`] that outwaits a pass settling the queue. `None` is a build.
    fn open_settled(root: &Path, repo: &Path, target: &str) -> Result<Option<Self>, String> {
        let deadline = std::time::Instant::now() + QUEUE_WAIT;
        loop {
            let queue = Self::open(root, repo, target)?;
            if queue.is_some() || std::time::Instant::now() >= deadline {
                return Ok(queue);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn save(&self) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("landing queue {} could not be saved: {error}", self.path.display());
        let directory = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(directory).map_err(failed)?;
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(failed)?;
        serde_json::to_writer(&mut file, &self.state).map_err(|error| failed(error.into()))?;
        file.persist(&self.path).map_err(|error| failed(error.error))?;
        Ok(())
    }
}

/// What one CI run says about a candidate.
enum Proof {
    Complete,
    Running { url: Option<String> },
    Cancelled { url: Option<String> },
    /// A required job failed (`job`), or the run can never be a receipt.
    Red { job: Option<String>, url: Option<String>, reason: String },
}

fn proof(policy: &Policy, runs: &[serde_json::Value], published_at: chrono::DateTime<chrono::Utc>) -> Proof {
    let jobs = landing_receipt::judge(policy, runs);
    let skipped = matches!(jobs, Jobs::Skipped { .. });
    let unproven = match jobs {
        Jobs::Complete { .. } => return Proof::Complete,
        Jobs::Pending { url } => return Proof::Running { url },
        Jobs::Cancelled { url, .. } => return Proof::Cancelled { url },
        Jobs::Red { job, url } => {
            return Proof::Red { reason: format!("required job `{job}` failed"), job: Some(job), url };
        }
        Jobs::Skipped { job } => format!("required job `{job}` was skipped"),
        Jobs::Partial { family, .. } => format!("required job family `{family}` is not full scope"),
        Jobs::Absent { job } => format!("required job `{job}` never ran"),
        Jobs::NoRuns => "no check runs exist at this commit".to_string(),
    };
    // GitHub creates a run's jobs as it reaches them: while any check still
    // runs, or the push or the last finished check is recent, a missing
    // required job has yet to start. A skipped one already had its turn.
    let running = runs.iter().any(|run| run.get("status").and_then(serde_json::Value::as_str) != Some("completed"));
    let since = runs.iter().filter(|_| !skipped)
        .filter_map(|run| run.get("completed_at")?.as_str()?.parse().ok())
        .fold(published_at, chrono::DateTime::max);
    if running || chrono::Utc::now() - since < chrono::Duration::minutes(START_GRACE_MINUTES) {
        return Proof::Running { url: None };
    }
    Proof::Red { job: None, url: None, reason: unproven }
}

/// `factory/candidate/<worker>/`: the namespace candidate CI and its cleanup share.
fn namespace(member: &Member) -> String {
    member.branch.strip_prefix("factory/").unwrap_or(&member.task).chars()
        .map(|character| if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') { character } else { '-' })
        .collect()
}

/// The paths on which merging `source` onto `head` conflicts. `None` when Git
/// measured no conflict: the merge is clean, or Git itself failed.
fn conflicts(repo: &Path, head: &str, source: &str) -> Option<Vec<String>> {
    let output = crate::bounded_process::Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["merge-tree", "--write-tree", "--name-only", "--no-messages", head, source])
        .current_dir(repo)
        .output()
        .ok()?;
    // Exit 1 is a conflicted merge; its tree comes first, then the paths.
    let paths: Vec<String> = String::from_utf8_lossy(&output.stdout).lines().skip(1)
        .map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
    (output.status.code() == Some(1) && !paths.is_empty()).then_some(paths)
}

// gate-audit[allow_trunk]: input Recheck the G-140 authorization recorded in the member identity.
pub(super) fn standing_in<'a>(root: &'a Path, repo: &'a Path, target: &'a str) -> impl Fn(&Member) -> Option<bool> + 'a {
    use crate::tools::core::task::repo_context;
    let tasks = crate::store::open_task_store(root).ok();
    let key = queue_repo(repo);
    let git = GitOperations::new(repo.to_path_buf());
    let trunk = crate::config::Config::configured_epic_base_branch(repo).or_else(|| git.default_branch().ok());
    move |member| {
        let tasks = tasks.as_ref()?;
        let trunk = trunk.clone()?;
        let at_sha = || git.resolve_commit(&format!("refs/heads/{}", member.branch)).as_deref() == Some(member.sha.as_str());
        let task = match tasks.get(&member.task) {
            Ok(task) => Some(task),
            Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_)) => {
                if member.parked || member.task != format!("merge-{}", member.sha) || !at_sha() {
                    return Some(false);
                }
                None
            }
            Err(_) => return None,
        };
        let current_repo = match task.as_ref().and_then(|task| task.deliverables.work_target.as_ref()) {
            Some(wt) => match repo_context::resolve_repo_context(root, wt) {
                Ok(context) => context.repo_root,
                Err(_) => return Some(false),
            },
            None => root.parent().unwrap_or(root).to_path_buf(),
        };
        if GitOperations::new(current_repo).canonical_repo_key().ok().as_ref() != Some(&key) {
            return Some(false);
        }
        let worktree_parent = |id: Option<&str>| {
            let store = crate::store::open_worktree_store(root).ok()?;
            let worktree = match id {
                Some(id) => Some(store.get(id).ok()?),
                None => store.get_by_branch(&member.branch).ok()?,
            };
            Some(worktree.filter(|wt| wt.branch == member.branch && wt.status == cas_types::WorktreeStatus::Active)
                .map(|wt| wt.parent_branch))
        };
        let branch = if let Some(task) = task {
            let current = if member.parked {
                task.status == cas_types::TaskStatus::AwaitingMerge
                    && task.deliverables.factory_branch_anchor.as_deref() == Some(member.sha.as_str())
                    && task.deliverables.parked_branch.as_deref().is_none_or(|branch| branch == member.branch)
            } else {
                !task.is_terminal() && at_sha()
            };
            if !current || task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
                return Some(false);
            }
            let parent = if task.task_type == cas_types::TaskType::Epic {
                Some(task.clone())
            } else {
                tasks.get_parent_epic(&task.id).ok()?
            };
            let fallback = if declared_system_b_merge_target(&task, parent.as_ref(), &task.id).is_none() {
                worktree_parent(task.worktree_id.as_deref())?
            } else {
                None
            };
            match effective_task_merge_target(&task, parent.as_ref(), &member.branch, "landing queue", member.allow_trunk, || trunk, fallback) {
                Ok(resolved) => resolved.branch,
                Err(_) => return Some(false),
            }
        } else {
            match worktree_parent(None)? {
                Some(branch) => branch,
                None if member.allow_trunk => trunk,
                None => return Some(false),
            }
        };
        Some(repo_context::effective_epic_ref(root, &branch) == target)
    }
}

/// This delivery's place in a proven candidate.
#[derive(Debug)]
pub(super) struct Proven {
    pub(super) receipt: landing_receipt::Receipt,
    /// The candidate commit that merges this delivery; the head for the last member.
    pub(super) commit: String,
    /// Every delivery the receipt proved, in the order the candidate merges
    /// them. More than one land together.
    pub(super) members: Vec<Member>,
}

impl Proven {
    pub(super) fn batch(&self) -> bool {
        self.members.len() > 1
    }
}

/// Why a delivery does not land now, with the line its refusal reports.
#[derive(Debug)]
pub(super) struct Hold {
    pub(super) refusal: Refusal,
    pub(super) note: String,
    /// What the queue found, for a caller that acts on it; see [`code`].
    pub(super) code: Option<&'static str>,
}

/// The queue's own findings, as the `reason` of the refusal that reports them.
pub(super) mod code {
    pub(super) const SCOPE_CHANGED: &str = "landing_scope_changed";
    pub(super) const SCOPE_UNVERIFIED: &str = "landing_scope_unverified";
    pub(super) const PROOF_SPENT: &str = "landing_proof_spent";
    pub(super) const CANDIDATE_CHANGED: &str = "landing_candidate_changed";
    pub(super) const CONFLICT: &str = "landing_candidate_conflict";
    pub(super) const NOT_GENERATED: &str = "landing_candidate_not_generated";
    pub(super) const NOT_PUBLISHED: &str = "landing_candidate_not_published";
    /// GitHub did not answer in time, so an armed merge asks again.
    pub(in super::super) const GITHUB_TIMED_OUT: &str = "github_timed_out";
    pub(super) const QUEUE_UNAVAILABLE: &str = "landing_queue_unavailable";
}

fn pending(sha: &str, url: Option<String>, note: String) -> Hold {
    Hold { refusal: Refusal::Ci(BranchCiState::CodePending { sha: sha.to_string(), url, waiting_for_rerun: false }), note, code: None }
}

/// A landing refusal: nothing waits on it, the caller acts on its message.
fn refused(code: &'static str, message: String) -> Hold {
    Hold { refusal: Refusal::Landing(crate::gates::tag("G-108", message)), note: String::new(), code: Some(code) }
}

impl From<Refusal> for Hold {
    fn from(refusal: Refusal) -> Self {
        Self { refusal, note: String::new(), code: None }
    }
}

/// One target's landing queue and the evidence it reads.
pub(super) struct Engine<'a> {
    pub(super) root: &'a Path,
    pub(super) repo: &'a Path,
    pub(super) target: &'a str,
    pub(super) policy: &'a Policy,
    /// The GitHub repository whose check runs are the receipts.
    pub(super) slug: Option<&'a str>,
    pub(super) standing: &'a dyn Fn(&Member) -> Option<bool>,
    /// Whether anyone asked to merge this delivery. The deliveries of a
    /// candidate land together, so one nobody will merge holds back the rest.
    pub(super) requested: &'a dyn Fn(&Member) -> bool,
}

impl Engine<'_> {
    fn git(&self) -> GitOperations {
        GitOperations::new(self.repo.to_path_buf())
    }

    fn runs(&self, sha: &str) -> Option<Vec<serde_json::Value>> {
        landing_receipt::check_runs(self.repo, sha, self.slug)
    }

    fn retire(&self, state: &mut State, candidate: &Candidate) {
        state.remember_retired(&candidate.commits);
        drop(crate::factory_ci_retry::retire_candidate_ci(self.repo, &candidate.reference, candidate.head()));
    }

    /// The one member of a red batch whose own tip run is red under the same policy.
    fn culprit(&self, candidate: &Candidate) -> Option<usize> {
        let mut red = candidate.members.iter().enumerate().filter(|(_, member)| {
            self.runs(&member.sha).is_some_and(|runs| matches!(landing_receipt::judge(self.policy, &runs), Jobs::Red { .. }))
        }).map(|(index, _)| index);
        let first = red.next()?;
        red.next().is_none().then_some(first)
    }

    /// Select only between proofs. A review may resolve while a peer runs.
    /// Leave the rest in their own group for the next selection, even when
    /// that peer's landing moves the target. The group of a P0 goes first,
    /// with the P0 at its front, where no peer's conflict can leave it out.
    fn next_group(&self, state: &mut State, tip: &str) -> Vec<Member> {
        let ready = |member: &Member| (self.requested)(member) && self.review_stands(member, tip, None);
        let tasks = crate::store::open_task_store(self.root).ok();
        let urgent = |member: &Member| tasks.as_ref().and_then(|tasks| tasks.get(&member.task).ok())
            .is_some_and(|task| task.priority == cas_types::Priority::CRITICAL);
        let first = |member: &Member| urgent(member) && ready(member);
        if let Some(index) = state.pending_batches.iter().position(|batch| batch.iter().any(first)) {
            state.pending_batches[..=index].rotate_right(1);
        } else if let Some(index) = state.singles.iter().position(first) {
            return vec![state.singles.remove(index)];
        } else if state.waiting.iter().any(first) {
            state.waiting.sort_by_key(|member| !urgent(member));
            return std::mem::take(&mut state.waiting);
        }
        for batch in &mut state.pending_batches {
            let mut eligible: Vec<_> = batch.extract_if(.., |member| ready(member)).collect();
            if !eligible.is_empty() {
                eligible.sort_by_key(|member| !urgent(member));
                // A deferred review is no longer part of the red split.
                for family in &mut state.bisections {
                    family.retain(|member| !batch.contains(member));
                }
                state.pending_batches.retain(|batch| !batch.is_empty());
                return eligible;
            }
        }
        if let Some(index) = state.singles.iter().position(ready) {
            return vec![state.singles.remove(index)];
        }
        std::mem::take(&mut state.waiting)
    }

    fn commit_merge(
        &self,
        retired: &[String],
        tree: &str,
        head: &str,
        source: &str,
        base_message: &str,
    ) -> Result<String, String> {
        let mut attempt = 0u32;
        loop {
            let message = if attempt == 0 {
                base_message.to_string()
            } else {
                format!("{base_message}\n\nCandidate rebuild {}.", attempt + 1)
            };
            let commit = landing_receipt::git_line(
                self.repo,
                &["commit-tree", tree, "-p", head, "-p", source, "-m", &message],
            )?;
            if !retired.iter().any(|old| old == &commit) {
                return Ok(commit);
            }
            attempt += 1;
        }
    }

    /// `members` with each stack together: a delivery's source already holds
    /// the ones it is built on, so they land right below it and the merge of
    /// the top one is the whole stack on the target.
    fn stacked(&self, tip: &str, members: Vec<Member>) -> Vec<Member> {
        if members.len() < 2 {
            return members;
        }
        let carried: Vec<Vec<usize>> = members.iter().map(|top| {
            let commits = landing_receipt::git_line(self.repo, &["rev-list", &format!("{tip}..{}", top.sha)]).unwrap_or_default();
            let commits: std::collections::HashSet<&str> = commits.lines().collect();
            members.iter().enumerate()
                .filter(|(_, own)| own.sha != top.sha && commits.contains(own.sha.as_str()))
                .map(|(index, _)| index).collect()
        }).collect();
        let mut order = Vec::new();
        for index in 0..members.len() {
            let top = (0..members.len())
                .find(|top| carried[*top].contains(&index) && !carried.iter().any(|below| below.contains(top)))
                .unwrap_or(index);
            let mut stack = carried[top].clone();
            stack.push(top);
            stack.sort_by_key(|own| carried[*own].len());
            stack.retain(|own| !order.contains(own));
            order.extend(stack);
        }
        order.into_iter().map(|index| members[index].clone()).collect()
    }

    /// Whether `member` lands only by itself: its production QA batch is bound
    /// to the target tip.
    fn lands_alone(&self, member: &Member, tip: &str) -> bool {
        use crate::qa_batch::production;
        let epic = || crate::store::open_task_store(self.root).ok().and_then(|tasks| tasks.get(&member.task).ok())
            .is_some_and(|task| task.task_type == cas_types::TaskType::Epic);
        production::branch(self.root, self.repo).as_deref() == Some(self.target)
            && (!production::release_owns_visual(self.root) || epic())
            && !production::affected_deliveries(self.root, self.repo, self.target, tip, &member.sha).is_ok_and(|owed| owed.is_empty())
    }

    /// Whether the review of `member` covers its landing as `commit`, on top
    /// of the deliveries ahead of it in a candidate built on `tip`.
    fn covers(&self, member: &Member, tip: &str, commit: &str) -> Result<(), String> {
        self.approval(member, tip)?.map_or(Ok(()), |(_, approval)| approval.candidate.verify_landing(commit))
    }

    /// Use the immutable tree already prepared for a queued merge. A parked
    /// tip alone, a review prompt or a verdict on an older base cannot start CI.
    fn pending_review(&self, member: &Member, tip: &str) -> Option<(String, String)> {
        use cas_types::VerificationDispatchState::{Claimed, Pending};
        let dispatch = cas_store::get_latest_verification_dispatch(self.root, &member.task).ok()??;
        if !member.parked || !matches!(dispatch.state, Pending | Claimed)
            || dispatch.deadline_at <= chrono::Utc::now()
            || !(review::queued_merge_marker(self.root, &dispatch.id).is_file() || review::automatic::owns(self.root, &dispatch))
        {
            return None;
        }
        let candidate = review::original_candidate_for_dispatch(self.root, &dispatch).ok()??;
        if candidate.source_sha != member.sha || candidate.source_branch != member.branch
            || candidate.target_sha != tip || candidate.target_branch != self.target
            || queue_repo(&candidate.repository) != queue_repo(self.repo)
            || (self.standing)(member) != Some(true)
        {
            return None;
        }
        let task = crate::store::open_task_store(self.root).ok()?.get(&member.task).ok()?;
        candidate.validate(self.root, &task).ok()?;
        Some((dispatch.id, candidate.tree))
    }

    /// Merge `members` onto `tip` in order and publish the head. A member that
    /// conflicts with the batch so far, or cannot land in its place there,
    /// waits for the next candidate, and one whose merge fails any other way
    /// proves alone. Alone on `tip` there is
    /// nobody else to blame: the delivery is recorded with what failed.
    fn build(&self, state: &mut State, tip: &str, members: Vec<Member>, reproof: bool, republished: bool, parked: &[Member]) {
        let git = self.git();
        let (mut kept, mut commits, mut later) = (Vec::new(), Vec::new(), Vec::new());
        let mut head = tip.to_string();
        let unbuilt = |member: Member, cause: Cause, reason: String| Unbuilt { member, base: tip.to_string(), cause, reason };
        let idle = members.is_empty();
        let message = |member: &Member| format!("Merge {} ({}) into {}", member.branch, member.task, self.target);
        let mut alone = false;
        for member in self.stacked(tip, members) {
            if alone {
                later.push(member);
                continue;
            }
            let mut message = message(&member);
            if republished {
                // A new commit, so the push starts a new run.
                message.push_str("\n\nCandidate republished after a cancelled CI run.");
            }
            let merged = super::super::premerge_verification::regenerated_merge_tree(self.repo, &head, &member.sha)
                .and_then(|tree| self.commit_merge(&state.retired_commits, &tree, &head, &member.sha, &message));
            let error = match merged {
                Ok(commit) => {
                    // Nothing the run proves changes this answer, so it comes first.
                    let bound = self.lands_alone(&member, tip);
                    let place = if kept.is_empty() {
                        Ok(())
                    } else if bound {
                        Err("its production QA batch is bound to the target tip".to_string())
                    } else {
                        self.covers(&member, tip, &commit)
                    };
                    if let Err(error) = place {
                        tracing::info!(task = %member.task, %error, "delivery cannot land behind this landing candidate");
                        later.push(member);
                        continue;
                    }
                    alone = bound;
                    head = commit;
                    commits.push(head.clone());
                    kept.push(member);
                    continue;
                }
                Err(error) => error,
            };
            // Only a measured conflict is a conflict; anything else is the
            // regeneration step or Git failing, and is reported as that.
            let conflict = conflicts(self.repo, &head, &member.sha);
            tracing::info!(task = %member.task, %error, conflict = conflict.is_some(), "delivery left out of the landing candidate");
            match (conflict, head == tip) {
                (Some(paths), true) => state.unbuilt.push(unbuilt(member, Cause::Conflict, format!("it conflicts with {} in {}", self.target, paths.join(", ")))),
                (Some(_), false) => later.push(member),
                (None, true) => state.unbuilt.push(unbuilt(member, Cause::Generation, format!("its merge could not be generated ({error})"))),
                (None, false) => state.singles.push(member),
            }
        }
        state.prepend(later);
        // Only an idle pass can publish a pending review. Never regenerate
        // its tree or combine it with another delivery.
        let review_dispatch = if idle {
            let (member, (dispatch, tree)) = match parked.iter()
                .filter(|member| !state.members().any(|own| own.same_revision(member)))
                .find_map(|member| self.pending_review(member, tip).map(|review| (member, review)))
            {
                Some(early) => early,
                None => return,
            };
            let Ok(commit) = self.commit_merge(&state.retired_commits, &tree, tip, &member.sha, &message(member)) else { return };
            head = commit;
            commits.push(head.clone());
            kept.push(member.clone());
            Some(dispatch)
        } else {
            // Generation can take minutes. Never publish a stale local batch.
            if !kept.iter().all(|member| (self.standing)(member) == Some(true) && self.review_stands(member, tip, None)) {
                state.prepend(kept);
                return;
            }
            None
        };
        let Some(first) = kept.first() else { return };
        let reference = format!("factory/candidate/{}/{head}", namespace(first));
        let outcome = git.publish_pinned_source_to_origin(&reference, &head, Duration::from_secs(120));
        if !outcome.is_published() {
            let reason = format!("candidate {head} could not be published to {reference} ({})", outcome.push_state_label());
            tracing::warn!(target = %self.target, %reason, "landing candidate not published");
            if review_dispatch.is_none() {
                state.unbuilt.extend(kept.into_iter().map(|member| unbuilt(member, Cause::Publication, reason.clone())));
            }
            return;
        }
        state.reproof.retain(|member| !kept.contains(member));
        state.candidate = Some(Candidate {
            base: tip.to_string(),
            members: kept,
            commits,
            reference,
            published_at: chrono::Utc::now(),
            review_dispatch,
            reproof,
            republished,
            admitted: Vec::new(),
        });
    }

    /// Settle the candidate in flight against `tip` and its CI, then build the
    /// next one when none is left.
    fn advance(&self, state: &mut State, tip: &str, parked: &[Member]) {
        self.settle(state, tip, parked);
        if let Err(error) = self.report_stall(state) {
            tracing::warn!(target = %self.target, %error, "landing stall notice deferred");
        }
    }

    fn settle(&self, state: &mut State, tip: &str, parked: &[Member]) {
        let git = self.git();
        // An unmeasured delivery keeps its place; only the gate refuses it.
        let standing = |member: &Member| (self.standing)(member) != Some(false) && !git.is_ancestor(&member.sha, tip);
        // What could not be built is tried again on a moved target, and every
        // pass when the failure was the publication's.
        let (again, held): (Vec<Unbuilt>, Vec<Unbuilt>) = std::mem::take(&mut state.unbuilt).into_iter()
            .partition(|unbuilt| unbuilt.cause == Cause::Publication || unbuilt.base != tip);
        state.unbuilt = held;
        // A failed push belongs to one batch. Retry it intact, even when
        // target progress has cleared the stall history.
        let mut retry = Vec::new();
        for unbuilt in again {
            if unbuilt.cause == Cause::Publication {
                retry.push(unbuilt.member);
            } else {
                state.waiting.push(unbuilt.member);
            }
        }
        state.prepend(retry);
        state.unbuilt.retain(|unbuilt| standing(&unbuilt.member));
        // Fresh work re-enters through review. Displaced deliveries keep
        // their group while they stand, but still need review at selection.
        state.waiting.retain(|member| standing(member) && (self.requested)(member) && self.review_stands(member, tip, None));
        state.singles.retain(&standing);
        state.retain_pending(&standing);
        // A red run that was rerun is red no longer: the delivery is forgiven
        // and proven again from the queue once its merge is requested.
        state.red.retain(|red| standing(&red.member) && !((self.requested)(&red.member)
            && self.runs(&red.head).is_some_and(|runs| {
                matches!(landing_receipt::judge(self.policy, &runs), Jobs::Pending { .. } | Jobs::Complete { .. })
            })));
        let mut next = None;
        let mut republish = None;
        if let Some(mut candidate) = state.candidate.take() {
            let head = candidate.head().to_string();
            let live: Vec<_> = candidate.members.iter().filter(|member| standing(member)).cloned().collect();
            let read = || self.runs(&head).map(|runs| proof(self.policy, &runs, candidate.published_at));
            let alone = candidate.members.len() == 1 && live.len() == 1;
            // Only the original approval converts a speculative run into an
            // ordinary candidate. The usual review and base checks follow.
            if let Some(id) = &candidate.review_dispatch && alone
                && self.approval(&live[0], tip).is_ok_and(|approval|
                    approval.is_some_and(|(_, approval)| approval.dispatch_id == *id))
            {
                candidate.review_dispatch = None;
            }
            let reviewing = candidate.review_dispatch.as_ref().is_some_and(|id| {
                alone && candidate.base == tip
                    && self.pending_review(&live[0], tip).is_some_and(|(current, _)| current == *id)
            });
            let verdict = if alone && (candidate.review_dispatch.is_none() || reviewing) { read() } else { None };
            if candidate.review_dispatch.is_some() && !reviewing {
                self.retire(state, &candidate);
                state.waiting.extend(live.into_iter().filter(|member|
                    (self.requested)(member) && self.review_stands(member, tip, None)));
            } else if alone && let Some(Proof::Red { job, url, reason }) = verdict {
                // Red alone is final, also when the target moved before this
                // pass saw it: the outcome never depends on which came first.
                if reviewing {
                    let member = &live[0];
                    let detail = format!("Landing CI failed during review of {} at {}. Candidate {head} reported {reason}. {}",
                        member.task, member.sha, url.as_deref().unwrap_or_default());
                    if let Err(error) = self.stall_recipient(&[member]).and_then(|recipient| recipient.map_or(Ok(()), |recipient|
                        crate::supervisor_notices::enqueue_once(self.root, &recipient, "landing_ci_red", &detail, &head, None)))
                    {
                        tracing::warn!(%head, %error, "early CI failure notice failed");
                    }
                }
                self.retire(state, &candidate);
                state.rejoin(&candidate, Vec::new());
                state.red.extend(live.into_iter().map(|member| Red {
                    member, base: candidate.base.clone(), at: Some(chrono::Utc::now()), head: head.clone(),
                    job: job.clone(), url: url.clone(), reason: reason.clone(),
                }));
            } else if reviewing {
                // Even a green run yields to an approved group in this pass.
                let ready = self.next_group(state, tip);
                if ready.is_empty() {
                    state.candidate = Some(candidate);
                } else {
                    self.retire(state, &candidate);
                    next = Some(ready);
                }
            } else {
                if candidate.base == tip {
                    state.record_loss(&candidate, &live, "left the batch");
                }
                let (ready, reviewing): (Vec<_>, Vec<_>) = live.into_iter().partition(|member| self.review_stands(member, tip, None));
                if ready.len() != candidate.members.len() || candidate.base != tip {
                    // A member left, the target moved or the candidate landed: the
                    // proof is spent. What still stands is proven again, first.
                    if !git.is_ancestor(&head, tip) {
                        let reason = if candidate.base != tip {
                            format!("{} moved to {tip:.12} first", self.target)
                        } else {
                            let left = candidate.members.iter().filter(|member| !ready.contains(member))
                                .map(|member| member.task.as_str()).collect::<Vec<_>>().join(", ");
                            format!("{left} left the queue or has no review that covers it")
                        };
                        self.report_unlanded(&candidate, &reason);
                        self.retire(state, &candidate);
                    }
                    state.protect(&candidate, ready);
                    if !reviewing.is_empty() {
                        state.pending_batches.push(reviewing);
                    }
                } else {
                    match verdict.or_else(read) {
                        Some(Proof::Cancelled { .. }) if !candidate.republished => {
                            self.retire(state, &candidate);
                            next = Some(candidate.members);
                            republish = Some(candidate.reproof);
                        }
                        Some(Proof::Red { .. }) => {
                            self.retire(state, &candidate);
                            // A red batch gets one re-proof, without its culprit,
                            // which is then proven alone.
                            let culprit = if candidate.reproof { None } else { self.culprit(&candidate) };
                            if let Some(culprit) = culprit {
                                let mut reduced = candidate.members.clone();
                                state.singles.push(reduced.remove(culprit));
                                state.rejoin(&candidate, Vec::new());
                                state.record_loss(&candidate, &reduced, "failed CI");
                                state.reproof.extend_from_slice(&reduced);
                                state.prepend(reduced);
                            } else {
                                state.bisect(candidate.members);
                            }
                        }
                        // Unreadable CI is no answer; a running or complete proof stands.
                        _ => state.candidate = Some(candidate),
                    }
                }
            }
        }
        if state.candidate.is_none() {
            let members = next.unwrap_or_else(|| self.next_group(state, tip));
            let reproof = republish.unwrap_or_else(|| members.iter().any(|member| state.reproof.contains(member)));
            self.build(state, tip, members, reproof, republish.is_some(), parked);
        }
        if let Some(mut history) = state.rebuild.take() && history.base == tip {
            history.losses.retain(|loss| state.members().any(|member| member.same_revision(&loss.survivor)));
            if history.reported || !history.losses.is_empty() {
                state.rebuild = Some(history);
            }
        }
    }

    /// Tell the supervisor, once per head, why a candidate that passed CI is
    /// given up without landing.
    fn report_unlanded(&self, candidate: &Candidate, reason: &str) {
        let passed = self.runs(candidate.head())
            .is_some_and(|runs| matches!(proof(self.policy, &runs, candidate.published_at), Proof::Complete));
        if !passed {
            return;
        }
        let affected: Vec<&Member> = candidate.members.iter().filter(|member| member.parked).collect();
        let told = self.stall_recipient(&affected).and_then(|recipient| recipient.map_or(Ok(()), |recipient| {
            cas_workflow::landing_line::report_unlanded(self.root, &recipient, candidate.head(), self.target,
                &format!("{reason}. The deliveries that still stand are proven again."))
        }));
        if let Err(error) = told {
            tracing::warn!(target = %self.target, %error, "unlanded candidate notice deferred");
        }
    }

    /// The active lead owns the default branch queue, including deliveries
    /// from remote trains. Only the lead's machine can enqueue this action.
    fn stall_recipient(&self, affected: &[&Member]) -> Result<Option<crate::supervisor_notices::Recipient>, crate::error::CasError> {
        use crate::supervisor_notices::{Recipient, delivery_recovery_recipient, is_live};
        if let Some(crown) = crate::cloud::crown::snapshot(self.root)
            && crown.holder.expires_at > chrono::Utc::now() && lead_only_branch(&self.git(), self.target).unwrap_or(false)
        {
            return Ok(crate::store::open_agent_store(self.root)?.list(None)?.iter()
                .find(|agent| agent.id == crown.holder.agent_id && is_live(agent)).map(Recipient::agent));
        }
        let tasks = crate::store::open_task_store_local(self.root)?;
        for member in affected {
            if let Some(owner) = delivery_recovery_recipient(self.root, &tasks.get(&member.task)?, None)? {
                return Ok(Some(owner));
            }
        }
        Ok(None)
    }

    /// Only a published rebuild with the same tips after two lost peers is a
    /// stall. Polls and the expected steps of a red bisection never count.
    fn report_stall(&self, state: &mut State) -> Result<(), crate::error::CasError> {
        let (Some(history), Some(candidate)) = (&mut state.rebuild, &state.candidate) else { return Ok(()) };
        if history.reported { return Ok(()) }
        let mut affected = Vec::new();
        let mut causes = Vec::new();
        let mut since = candidate.published_at;
        for loss in &history.losses {
            if let Some(cause) = loss.repeat_cause.as_deref()
                && let Some(member) = candidate.members.iter().find(|member| member.same_revision(&loss.survivor))
            {
                affected.push(member);
                since = since.min(loss.since);
                if !causes.contains(&cause) { causes.push(cause); }
            }
        }
        if affected.is_empty() { return Ok(()) }
        let departed = causes.join(" and ");
        let Some(recipient) = self.stall_recipient(&affected)? else { return Ok(()) };

        let now = chrono::Utc::now();
        let age = |at: chrono::DateTime<chrono::Utc>| {
            let seconds = now.signed_duration_since(at).num_seconds().max(0);
            format!("{}m {}s", seconds / 60, seconds % 60)
        };
        let oldest = affected.iter().filter_map(|member| cas_store::first_park_at(self.root, &member.task).ok().flatten())
            .filter_map(|at| at.parse::<chrono::DateTime<chrono::Utc>>().ok()).min();
        let wait = oldest.map(|at| format!("oldest first park {} ago", age(at)))
            .unwrap_or_else(|| format!("waiting at least {} since the first build", age(since)));
        // The merge commit can predate the actual advance by a whole CI run.
        let remote = format!("refs/remotes/origin/{}", self.target);
        let progress = landing_receipt::git_line(self.repo, &["reflog", "show", "-1", "--date=unix", "--format=%H %gD", &remote])
            .ok().and_then(|line| line.strip_prefix(&format!("{} {remote}@{{", history.base))?.strip_suffix('}')?.parse().ok())
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|at| format!("last observed move {} ago", age(at)))
            .unwrap_or_else(|| format!("unchanged for at least {}", age(since)));
        let tips = affected.iter().map(|member| format!("{}@{:.12}", member.task, member.sha)).collect::<Vec<_>>().join(", ");
        let target_key = crate::worktree::target_lock::delivery_target_key(&queue_repo(self.repo), self.target);
        crate::supervisor_notices::enqueue_once(
            self.root, &recipient, "landing_rebuild_stall",
            &format!(
                "Landing stalled on {}@{:.12} ({progress}). Rebuilding {tips} again ({wait}) because {departed}. \
                 Keep repairs queued. When candidate {:.12} passes CI, retry worktree_merge for the listed deliveries.",
                self.target, history.base, candidate.head(),
            ),
            &format!("{target_key}:{}", history.base), None,
        )?;
        history.reported = true;
        history.losses.clear();
        Ok(())
    }

    /// Queue `member`, and return it as the queue holds it. Only another
    /// revision of its task spends a proof.
    fn enqueue(&self, state: &mut State, member: &Member) -> Member {
        let member = state.narrow_trunk(member);
        let keep = |own: &Member| own.task != member.task || *own == member;
        if state.candidate.as_ref().is_some_and(|candidate| !candidate.members.iter().all(keep)) {
            let spent = state.dissolve(&member.task, Some("was replaced"));
            self.report_unlanded(&spent, &format!("{} was replaced by another commit", member.task));
            self.retire(state, &spent);
        }
        state.waiting.retain(keep);
        state.singles.retain(keep);
        state.red.retain(|red| keep(&red.member));
        state.unbuilt.retain(|unbuilt| keep(&unbuilt.member));
        state.retain_pending(keep);
        if !state.members().any(|own| *own == member) {
            state.waiting.push(member.clone());
        }
        member
    }

    /// Returns a candidate whose proof is complete. Until its head is among
    /// `tried` it only waits to land: no other delivery is measured or built, which
    /// could take minutes under the queue's lock.
    pub(super) fn stage(&self, tip: &str, members: &[Member], passive: bool, tried: &[String]) -> Result<Option<ProvenCandidate>, String> {
        let Some(mut queue) = Queue::open(self.root, self.repo, self.target)? else {
            return Ok(None);
        };
        for member in members {
            let observed = if passive { queue.state.passive_member(member) } else { member.clone() };
            let own = self.enqueue(&mut queue.state, &observed);
            if !passive {
                queue.state.ask_again(&own, tip);
            }
        }
        let ready = self.proven(&queue.state).filter(|proven| !tried.contains(&proven.head)
            && queue.state.candidate.as_ref().is_some_and(|candidate| candidate.base == tip
                && candidate.members.iter().all(|member| (self.standing)(member) == Some(true)
                    && self.review_stands(member, tip, None))));
        if ready.is_some() {
            queue.save()?;
            return Ok(ready);
        }
        self.advance(&mut queue.state, tip, if passive { members } else { &[] });
        queue.save()?;
        Ok(self.proven(&queue.state))
    }

    fn proven(&self, state: &State) -> Option<ProvenCandidate> {
        let candidate = state.candidate.as_ref().filter(|candidate| candidate.review_dispatch.is_none())?;
        let runs = self.runs(candidate.head())?;
        matches!(proof(self.policy, &runs, candidate.published_at), Proof::Complete).then(|| ProvenCandidate {
            head: candidate.head().to_string(), repo: self.repo.to_path_buf(), target: self.target.to_string(),
            tasks: candidate.members.iter().map(|member| member.task.clone()).collect(),
        })
    }

    fn open(&self, member: &Member) -> Result<Queue, Hold> {
        match Queue::open_settled(self.root, self.repo, self.target) {
            Ok(Some(queue)) => Ok(queue),
            Ok(None) => Err(pending(&member.sha, None,
                "Landing candidate: the queue is building a candidate; this delivery is proven by it or the next one.\n\n".into())),
            Err(error) => Err(refused(code::QUEUE_UNAVAILABLE, format!("LANDING QUEUE UNAVAILABLE: {error}. No merge was attempted."))),
        }
    }

    /// Run `step` on the queue under its lock and keep what it changed, on a
    /// refusal as on success. A landing whose queue could not be saved is refused.
    fn locked<T>(&self, member: &Member, step: impl FnOnce(&mut State) -> Result<T, Hold>) -> Result<T, Hold> {
        let mut queue = self.open(member)?;
        let outcome = step(&mut queue.state);
        match queue.save() {
            Err(error) if outcome.is_ok() => Err(refused(code::QUEUE_UNAVAILABLE, format!("LANDING QUEUE UNAVAILABLE: {error}. No merge was attempted."))),
            _ => outcome,
        }
    }

    /// Measure `member` now. A delivery that is no longer the one staged, or
    /// that the task store cannot vouch for, is refused by name.
    fn measure(&self, member: &Member) -> Result<(), Hold> {
        match (self.standing)(member) {
            Some(true) => Ok(()),
            Some(false) => Err(refused(code::SCOPE_CHANGED, format!(
                "LANDING SCOPE CHANGED: {} is no longer parked at {} on {} for {} in this repository. No merge was attempted. Merge the delivery as it stands now.",
                member.task, member.sha, member.branch, self.target,
            ))),
            None => Err(refused(code::SCOPE_UNVERIFIED, format!(
                "LANDING SCOPE UNVERIFIED: the task store could not confirm that {} is still parked at {} for {}. No merge was attempted. Retry worktree_merge once the store reads.",
                member.task, member.sha, self.target,
            ))),
        }
    }

    /// Measure every delivery of the candidate in flight for `member`'s
    /// landing. One that left spends the proof; one unmeasured holds it.
    fn measure_candidate(&self, state: &mut State, member: &Member) -> Result<(), Hold> {
        let Some(candidate) = state.candidate.as_ref() else {
            return Ok(());
        };
        let Some(gone) = candidate.members.iter().find(|own| (self.standing)(own) == Some(false)).cloned() else {
            return candidate.members.iter().try_for_each(|own| self.measure(own));
        };
        let spent = state.dissolve(&gone.task, Some("left the batch"));
        self.report_unlanded(&spent, &format!("{} is no longer parked at its commit", gone.task));
        self.retire(state, &spent);
        Err(Hold { code: Some(code::PROOF_SPENT), ..pending(&member.sha, None, format!(
            "Landing candidate {}: {} is no longer parked at its commit for {} in this repository, so the proof is spent. The next pass proves what still stands.\n\n",
            spent.head(), gone.task, self.target,
        )) })
    }

    /// The landing gate, under the target lock: `member` is admitted on the
    /// receipt of the candidate that holds it, built on the fetched target
    /// `tip`.
    pub(super) fn admit(&self, tip: &str, member: &Member) -> Result<Proven, Hold> {
        self.measure(member)?;
        self.locked(member, |state| self.admit_in(state, tip, member))
    }

    fn admit_in(&self, state: &mut State, tip: &str, member: &Member) -> Result<Proven, Hold> {
        let member = &self.enqueue(state, member);
        let own = |queued: &Member| queued == member;
        if let Some(red) = state.red.iter().find(|red| own(&red.member)) {
            let refusal = match &red.job {
                Some(job) => Refusal::Ci(BranchCiState::Red { sha: red.head.clone(), url: red.url.clone(), job: Some(job.clone()) }),
                None => landing_receipt::no_receipt(&red.head, &red.reason),
            };
            return Err(Hold { refusal, code: None, note: format!(
                "Landing candidate {} proved red for this delivery ({}). A red proof lands nothing: fix the delivery and park its new commit, or rerun that CI run and request the merge again.\n\n",
                red.head, red.reason,
            ) });
        }
        if let Some(unbuilt) = state.unbuilt.iter().find(|unbuilt| own(&unbuilt.member)) {
            let code = match unbuilt.cause {
                Cause::Conflict => return Err(refused(code::CONFLICT, format!(
                    "{} No merge was attempted. Fix that, then retry worktree_merge, which builds the candidate again.",
                    unbuilt.explain(self.target),
                ))),
                Cause::Generation => code::NOT_GENERATED,
                Cause::Publication => code::NOT_PUBLISHED,
            };
            return Err(Hold { code: Some(code), ..pending(&member.sha, None, format!("{}\n\n", unbuilt.explain(self.target))) });
        }
        if !state.candidate.as_ref().is_some_and(|candidate| candidate.base == tip && candidate.position(member).is_some()) {
            let note = match state.candidate.as_ref() {
                Some(ahead) => format!(
                    "Landing candidate: this delivery joins the next candidate, built when {} ({}) lands or leaves the queue.\n\n",
                    ahead.head(), ahead.members.iter().map(|own| own.task.as_str()).collect::<Vec<_>>().join(", "),
                ),
                None => "Landing candidate: not built yet; the next pass builds it on the fetched target.\n\n".into(),
            };
            let sha = state.candidate.as_ref().map_or(member.sha.clone(), |ahead| ahead.head().to_string());
            return Err(pending(&sha, None, note));
        }
        self.measure_candidate(state, member)?;
        let candidate = state.candidate.as_ref().expect("candidate in flight");
        if candidate.review_dispatch.is_some() {
            return Err(pending(candidate.head(), None, "Landing candidate awaits approval of its review.\n\n".into()));
        }
        let index = candidate.position(member).expect("member of the candidate");
        let (head, reference) = (candidate.head().to_string(), candidate.reference.clone());
        let runs = landing_receipt::admission_check_runs(self.repo, &head, self.slug).map_err(|timed_out| Hold {
            code: timed_out.then_some(code::GITHUB_TIMED_OUT),
            ..landing_receipt::no_receipt(&head, "the candidate's check runs could not be read").into()
        })?;
        match proof(self.policy, &runs, candidate.published_at) {
            Proof::Running { url } => return Err(pending(&head, url, format!(
                "Landing candidate {head} ({reference}): the full suite is running on the exact landing tree.\n\n",
            ))),
            // The next pass republishes the candidate once; after that the
            // rerun is owed by whoever cancelled it.
            Proof::Cancelled { url } => return Err(Hold {
                refusal: Refusal::Ci(BranchCiState::CodePending { sha: head.clone(), url, waiting_for_rerun: candidate.republished }),
                note: format!("Landing candidate {head} ({reference}): a required job was cancelled.\n\n"),
                code: None,
            }),
            // The next staging pass proves the deliveries of a red batch
            // alone, or records the one that already was.
            Proof::Red { url, reason, .. } => return Err(pending(&head, url, format!(
                "Landing candidate {head} ({reference}) is red: {reason}. A red proof lands nothing; the next pass settles it.\n\n",
            ))),
            Proof::Complete => {}
        }
        let receipt = landing_receipt::gate(self.policy, self.repo, &head, tip, Some(&runs), self.slug)?;
        Ok(Proven { receipt, commit: candidate.commits[index].clone(), members: candidate.members.clone() })
    }

    /// The review `member` lands on, with its task. `None` when it needs none.
    fn approval(&self, member: &Member, base: &str) -> Result<Option<(cas_types::Task, Approval)>, String> {
        let tasks = crate::store::open_task_store(self.root).map_err(|error| error.to_string())?;
        let task = match tasks.get(&member.task) {
            Ok(task) => task,
            Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_))
                if !member.parked && member.task == format!("merge-{}", member.sha) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        Approval::for_landing(self.root, &task, self.repo, &member.sha, self.target, base)
            .map(|approval| approval.map(|approval| (task, approval)))
            .map_err(|error| error.message.to_string())
    }

    /// Ordinary publication and landing need a valid review. A batch peer already admitted under
    /// the target lock must still have the same dispatch and verdict.
    fn review_stands(&self, member: &Member, base: &str, admitted: Option<&Admitted>) -> bool {
        let (task, approval) = match self.approval(member, base) {
            Ok(Some(reviewed)) => reviewed,
            Ok(None) => return admitted.is_none_or(|own| own.review.is_none()),
            Err(_) => return false,
        };
        let candidate = &approval.candidate;
        candidate.task_id == member.task && candidate.source_sha == member.sha
            && candidate.source_branch == member.branch && candidate.target_branch == self.target
            && queue_repo(&candidate.repository) == queue_repo(self.repo)
            && admitted.is_none_or(|own| own.review.as_ref().is_some_and(|(id, verdict)|
                *id == approval.dispatch_id && *verdict == approval.verdict_id))
            && approval.recheck(self.root, &task, Some(base), false).is_ok()
    }

    /// The last step before the merge, once `member` passed every other gate
    /// of its own merge: record that, and land only when every delivery of
    /// the candidate `proven` was admitted on has done the same. The queue
    /// must still hold that exact candidate (base, head and deliveries in
    /// order), each delivery measured again. `review` is the approval
    /// `member` passed on, and `covers` is whether it may land behind its batch.
    pub(super) fn confirm(
        &self, proven: &Proven, member: &Member, review: Option<(String, String)>, covers: Result<(), String>,
    ) -> Result<(), Hold> {
        self.locked(member, |state| self.confirm_in(state, proven, member, review, covers))
    }

    fn confirm_in(
        &self, state: &mut State, proven: &Proven, member: &Member, review: Option<(String, String)>, covers: Result<(), String>,
    ) -> Result<(), Hold> {
        let admitted = |candidate: &Candidate| candidate.base == proven.receipt.base
            && candidate.head() == proven.receipt.head && candidate.members == proven.members;
        if !state.candidate.as_ref().is_some_and(admitted) {
            return Err(Hold { code: Some(code::CANDIDATE_CHANGED), ..pending(&member.sha, None,
                "Landing candidate: the candidate changed during this merge; the next pass proves the new one.\n\n".into()) });
        }
        self.measure_candidate(state, member)?;
        let head = proven.receipt.head.as_str();
        if proven.batch() && let Err(error) = covers {
            let spent = state.dissolve(&member.task, None);
            self.report_unlanded(&spent, &format!("{} cannot land behind its batch ({error})", member.task));
            state.singles.extend(spent.members.iter().filter(|own| own.task == member.task).cloned());
            self.retire(state, &spent);
            return Err(pending(&member.sha, None, format!(
                "Landing candidate {head}: this delivery cannot land behind its batch ({error}). It is proven alone.\n\n",
            )));
        }
        // The caller rechecks approvals under the target lock. Recheck an
        // exemption here too, before recording this member as admitted.
        let current = Admitted { task: member.task.clone(), review };
        let base = &proven.receipt.base;
        if current.review.is_none() && !self.review_stands(member, base, Some(&current)) {
            return Err(refused(code::SCOPE_CHANGED, format!(
                "Cannot confirm the review exemption for {} at {}. Retry worktree_merge for the current delivery.",
                member.task, member.sha,
            )));
        }
        let candidate = state.candidate.as_mut().expect("candidate in flight");
        let members = candidate.members.clone();
        candidate.admitted.retain(|own| own.task != member.task
            && members.iter().any(|queued| queued.task == own.task && self.review_stands(queued, base, Some(own))));
        candidate.admitted.push(current);
        let owed: Vec<&str> = members.iter().map(|own| own.task.as_str())
            .filter(|task| !candidate.admitted.iter().any(|own| own.task == *task)).collect();
        if owed.is_empty() {
            return Ok(());
        }
        Err(pending(head, None, format!(
            "Landing candidate {head} ({}) is proven for {} deliveries, which land together. This delivery passed its gates; still owed, each through its own merge: {}.\n\n",
            candidate.reference, members.len(), owed.join(", "),
        )))
    }
}

/// The GitHub repository whose check runs prove this checkout's candidates.
fn slug(repo: &Path) -> Option<String> {
    crate::github_repo::resolve_origin(repo, &crate::github_repo::gh_binary(), BRANCH_CI_LOOKUP_TIMEOUT)
        .ok().map(|origin| origin.canonical)
}

/// The fetched tip, receipt policy and repository of a target that takes landing receipts.
type ReceiptTarget = (String, Policy, Option<String>);

/// `None` when `target` takes no landing receipts. `Err` when it does, as far
/// as this checkout knows, and its fetched tip or policy could not be read:
/// nothing may be concluded from that.
fn receipt_target(repo: &Path, target: &str) -> Option<Result<ReceiptTarget, String>> {
    let git = GitOperations::new(repo.to_path_buf());
    // Read the policy at the tracked tip first: a target that takes no
    // receipts costs no fetch.
    let tracked = git.resolve_commit(&format!("refs/remotes/origin/{target}"))?;
    match landing_receipt::policy_for(repo, target, &tracked) {
        Ok(None) => return None,
        Ok(Some(_)) => {}
        Err(error) => return Some(Err(error.to_string())),
    }
    let tip = match git.fetch_merge_target(target) {
        Ok(Some(tip)) => tip,
        // Origin no longer has the branch: the local target is the authority.
        Ok(None) => return None,
        Err(error) => return Some(Err(format!("origin/{target} could not be fetched ({error})"))),
    };
    landing_receipt::policy_for(repo, target, &tip)
        .map_err(|error| error.to_string())
        .transpose()
        .map(|policy| Ok((tip, policy?, slug(repo))))
}

/// Stage an explicit merge outside the target lock. Admission re-reads the
/// fetched policy and requires a receipt even if this pass could not stage.
pub(super) fn stage_delivery(root: &Path, repo: &Path, target: &str, member: &Member) {
    let Some(Ok((tip, policy, slug))) = receipt_target(repo, target) else { return };
    if GitOperations::new(repo.to_path_buf()).is_ancestor(&member.sha, &tip) {
        return;
    }
    let standing = standing_in(root, repo, target);
    let requested = |own: &Member| own == member || merge_is_armed(root, own);
    let engine = Engine { root, repo, target, policy: &policy, slug: slug.as_deref(), standing: &standing, requested: &requested };
    if let Err(error) = engine.stage(&tip, std::slice::from_ref(member), false, &[]) {
        tracing::warn!(task = %member.task, %error, "landing candidate not staged");
    }
}

/// A delivery admitted on its candidate's receipt, carried to the merge.
#[derive(Debug)]
pub(super) struct Landing {
    policy: Policy,
    slug: Option<String>,
    member: Member,
    pub(super) proven: Proven,
}

/// `worktree_merge`'s landing gate: [`Engine::admit`] for the queue of `target`.
/// `None` when origin's `tip` already holds the delivery: a merge that was
/// published and is being finished has nothing left to prove, and never
/// rejoins the queue.
pub(super) fn admit(
    root: &Path, repo: &Path, target: &str, policy: Policy, slug: Option<&str>, tip: &str, member: Member,
) -> Result<Option<Landing>, Hold> {
    if GitOperations::new(repo.to_path_buf()).is_ancestor(&member.sha, tip) {
        return Ok(None);
    }
    let standing = standing_in(root, repo, target);
    let proven = Engine { root, repo, target, policy: &policy, slug, standing: &standing, requested: &|_| true }.admit(tip, &member)?;
    Ok(Some(Landing { policy, slug: slug.map(str::to_string), member, proven }))
}

impl Landing {
    /// [`Engine::confirm`], immediately before the merge.
    pub(super) fn confirm(
        &self, root: &Path, repo: &Path, target: &str, review: Option<(String, String)>, covers: Result<(), String>,
    ) -> Result<(), Hold> {
        let standing = standing_in(root, repo, target);
        Engine { root, repo, target, policy: &self.policy, slug: self.slug.as_deref(), standing: &standing, requested: &|_| true }
            .confirm(&self.proven, &self.member, review, covers)
    }

    /// The other deliveries of a task that land with this one.
    fn others(&self) -> impl Iterator<Item = &Member> {
        self.proven.members.iter().filter(|own| own.task != self.member.task && own.task != format!("merge-{}", own.sha))
    }

    /// Before the merge: every other delivery of the batch gets the delivery
    /// intent this one records for itself, so a merge cut short after
    /// publication is finished by each delivery's own retry.
    pub(super) fn intend_others(&self, root: &Path, target: &str, actor: &str) -> Result<(), String> {
        self.others().try_for_each(|other| {
            cas_store::record_pending_observed_delivery_merge(root, &other.task, &other.branch, target, &other.sha, actor)
                .map_err(|error| format!("the delivery intent of {}, which lands with it, could not be recorded: {error}", other.task))
        })
    }

    /// After the merge landed `landed`: the delivery fact of every other
    /// delivery in it, and its intent settled. Each closes through its own
    /// merge, which finds it contained.
    pub(super) fn observe_others(&self, root: &Path, repo: &Path, target: &str, landed: &str, actor: &str) -> Result<(), String> {
        let git = GitOperations::new(repo.to_path_buf());
        self.others().filter(|other| git.is_ancestor(&other.sha, landed)).try_for_each(|other| {
            cas_store::record_observed_delivery_merge(root, &other.task, &other.branch, target, &other.sha, landed, actor)
                .and_then(|()| cas_store::clear_pending_observed_delivery_merge(root, &other.task, &other.branch, target, &other.sha))
                .map_err(|error| format!(
                    "the delivery observation of {task}, which landed with it, could not be finalized: {error}. \
                     Retry worktree_merge for {task}; observation writes are idempotent and its retry finishes from the recorded intent",
                    task = other.task,
                ))
        })
    }
}

/// `task` was returned to its worker: dissolve the candidate that holds it and
/// cancel that candidate's run now. The next pass proves the other deliveries
/// without it. While another pass builds a candidate there is no run to
/// cancel, and that build measures its deliveries again before it publishes.
pub fn withdraw(root: &Path, repo: &Path, target: &str, task: &str) -> Result<(), String> {
    if !queue_path(root, repo, target).exists() {
        return Ok(());
    }
    let Some(mut queue) = Queue::open_settled(root, repo, target)? else { return Ok(()) };
    let git = GitOperations::new(repo.to_path_buf());
    let landed = format!("refs/remotes/origin/{target}");
    if !queue.state.candidate.as_ref().is_some_and(|candidate| {
        candidate.members.iter().any(|member| member.task == task) && !git.is_ancestor(candidate.head(), &landed)
    }) {
        return Ok(());
    }
    let spent = queue.state.dissolve(task, Some("was returned"));
    queue.state.remember_retired(&spent.commits);
    if let Ok(Some(policy)) = landing_receipt::policy_for(repo, target, &landed) {
        let slug = slug(repo);
        Engine { root, repo, target, policy: &policy, slug: slug.as_deref(), standing: &|_| None, requested: &|_| false }
            .report_unlanded(&spent, &format!("{task} was returned to its worker"));
    }
    let cancel = crate::factory_ci_retry::retire_candidate_ci(repo, &spent.reference, spent.head());
    queue.save()?;
    drop(queue);
    if let Some(cancel) = cancel {
        let _ = cancel.join();
    }
    Ok(())
}

fn merge_is_armed(root: &Path, member: &Member) -> bool {
    crate::factory_ci_retry::is_armed_for(root, &member.task, &member.sha)
}

/// The daemon batches eligible parked deliveries without starting reviews.
/// Only armed merges can batch. An idle queue may prove one queued review.
/// Returns a candidate that is proven and waits to land; one whose landing was
/// already `tried` no longer holds back other work.
pub fn stage_parked(
    root: &Path, repo: &Path, target: &str, parked: &[crate::factory_delivery_wake::Parked], tried: &[String],
) -> Result<Option<ProvenCandidate>, String> {
    let Some(measured) = receipt_target(repo, target) else {
        return Ok(None);
    };
    let (tip, policy, slug) = measured?;
    let members: Vec<Member> = parked.iter().map(|parked| Member {
        task: parked.task.clone(), branch: parked.branch.clone(), sha: parked.sha.clone(), parked: true,
        allow_trunk: false,
    }).collect();
    let standing = standing_in(root, repo, target);
    let requested = |own: &Member| merge_is_armed(root, own);
    let engine = Engine { root, repo, target, policy: &policy, slug: slug.as_deref(), standing: &standing, requested: &requested };
    // A background poll: its GitHub reads are shared, not fresh per pass.
    branch_ci::standing_ci_reads_within(CANDIDATE_CI_TTL, || engine.stage(&tip, &members, true, tried))
}

/// The log of the failed jobs of the run at `url`; `None` until GitHub has it.
fn failed_log(repo: &Path, url: &str) -> Option<String> {
    let (slug, run) = url.strip_prefix("https://github.com/")?.split_once("/actions/runs/")?;
    let mut command = crate::bounded_process::Command::new(crate::github_repo::gh_binary());
    command.current_dir(repo).env("GH_HOST", branch_ci::BRANCH_CI_HOST)
        .args(["run", "view", run, "--repo", slug, "--log-failed"]);
    let output = crate::bounded_process::run_command(
        &mut command, crate::bounded_process::Deadline::after(FAILED_LOG_TIMEOUT), FAILED_LOG_TIMEOUT,
    ).ok().filter(|output| output.status.success() && !output.stdout.is_empty())?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The failing tests of each job in a `gh run view --log-failed` log, whose
/// lines start with their job's name and a tab.
fn failed_jobs(log: &str, failing_tests: impl Fn(&str) -> Vec<String>) -> String {
    let mut jobs = Vec::<(&str, String)>::new();
    for line in log.lines() {
        let job = line.split_once('\t').map_or("", |(job, _)| job);
        let index = jobs.iter().position(|(own, _)| *own == job).unwrap_or_else(|| {
            jobs.push((job, String::new()));
            jobs.len() - 1
        });
        jobs[index].1.push_str(line);
        jobs[index].1.push('\n');
    }
    jobs.iter().filter_map(|(job, log)| {
        let tests = failing_tests(log);
        let shown = tests.iter().take(MAX_NAMED_TESTS).map(|test| format!("`{test}`")).collect::<Vec<_>>().join(", ");
        let more = tests.len().saturating_sub(MAX_NAMED_TESTS);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        (!tests.is_empty()).then(|| format!("job `{job}` failed {shown}{more}"))
    }).collect::<Vec<_>>().join("; ")
}

/// What an armed merge `request` waits on when its target takes landing
/// receipts: the candidate that holds it, whichever head that is by now.
/// Green re-enters `worktree_merge`, whose gate decides; `None` leaves other
/// targets to lane CI. A red proof ends the request only once staging has
/// recorded it for this delivery alone, so the passes may run in any order.
pub fn candidate_ci_status(root: &Path, request: &Retry, failing_tests: impl Fn(&str) -> Vec<String>) -> Option<CiStatus> {
    let (repo, target, task) = (request.repo.as_path(), request.target.as_str(), request.task.as_str());
    let tip = GitOperations::new(repo.to_path_buf()).resolve_commit(&format!("refs/remotes/origin/{target}"))?;
    let policy = landing_receipt::policy_for(repo, target, &tip).ok().flatten()?;
    let state = read_state(&queue_path(root, repo, target));
    let own = |member: &Member| member.task == task && member.sha == request.sha;
    // A request made after the proof asks for another one.
    let ended = |red: &&Red| own(&red.member)
        && red.at.is_none_or(|at| request.armed_at.is_none_or(|armed| armed <= at));
    if let Some(red) = state.red.iter().find(ended) {
        let log = red.url.as_deref().and_then(|url| failed_log(repo, url));
        // GitHub serves a run's log once the retired run has stopped.
        if log.is_none() && red.url.is_some()
            && red.at.is_some_and(|at| chrono::Utc::now() - at < chrono::Duration::minutes(FAILED_LOG_WAIT_MINUTES))
        {
            return Some(CiStatus::Pending);
        }
        let tests = log.map(|log| failed_jobs(&log, failing_tests)).unwrap_or_default();
        let tests = if tests.is_empty() { "its log names no failing test".to_string() } else { tests };
        let run = red.url.as_deref().map(|url| format!(" ({url})")).unwrap_or_default();
        return Some(CiStatus::RedAlone { sha: red.head.clone(), detail: format!(
            "Landing candidate {:.12} proved this delivery red alone: {}; {tests}{run}. Fix it and park the new commit. \
             To prove the same commit again, rerun that CI run or wait for the target to move, then request worktree_merge",

            red.head, red.reason,
        ) });
    }
    if let Some(unbuilt) = state.unbuilt.iter().find(|unbuilt| own(&unbuilt.member) && unbuilt.cause != Cause::Conflict) {
        return Some(CiStatus::Held(unbuilt.explain(target)));
    }
    let holds = |members: &[Member]| members.iter().any(|member| member.task == task);
    let Some(candidate) = state.candidate.as_ref().filter(|candidate| holds(&candidate.members)) else {
        // Behind a candidate in flight it waits for that one to finish.
        // Anything else is the merge's own pass to build, or its gate to explain.
        let queued = holds(&state.waiting)
            || holds(&state.singles)
            || state.pending_batches.iter().any(|batch| holds(batch));
        return Some(if state.candidate.is_some() && queued { CiStatus::Pending } else {
            CiStatus::Green { sha: request.ci_sha.clone() }
        });
    };
    if candidate.review_dispatch.is_some() {
        return Some(CiStatus::Pending);
    }
    let reenter = Some(CiStatus::Green { sha: candidate.head().to_string() });
    let Some(runs) = standing_ci_reads(|| landing_receipt::check_runs(repo, candidate.head(), slug(repo).as_deref())) else {
        return Some(CiStatus::Pending);
    };
    let admitted = candidate.admitted.iter().any(|own| own.task == task);
    match proof(&policy, &runs, candidate.published_at) {
        // A red batch is split, and a red delivery recorded, by the next staging pass.
        Proof::Running { .. } | Proof::Red { .. } => Some(CiStatus::Pending),
        // Through its own gates, and waiting for the rest of its batch.
        Proof::Complete if admitted && candidate.admitted.len() < candidate.members.len() => Some(CiStatus::Pending),
        Proof::Cancelled { .. } if candidate.republished => Some(CiStatus::Stopped(crate::factory_ci_retry::CI_CANCELLED_STOP.into())),
        Proof::Cancelled { .. } => Some(CiStatus::Pending),
        Proof::Complete => reenter,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use landing_receipt::tests::{CONFIGURED_POLICY, check_runs, complete, complete_except};
    use tempfile::TempDir;

    /// The repository's own regeneration step: an index of its sources.
    const REGENERATE: &str = "set -e\nmkdir -p cas-cli/src/builtins\nls *.rs > cas-cli/src/builtins/reference-history.json\n\
        git add cas-cli\ngit diff --cached --quiet || git commit -qm regenerate\n";
    /// `gh run view --log-failed`: the job, the step and the line.
    const FAILED_LOG: &str = "Fast Validation — suite shard 2/3\tTests\tFAILED turns_gear\n\
        Fast Validation\tFan in\tshard 2/3 failed\n";
    const GENERATED: &str = "cas-cli/src/builtins/reference-history.json";
    /// The origin as the checkout names it; Git reaches the bare fixture behind it.
    const ORIGIN: &str = "https://github.com/acme/cas.git";

    /// A bare origin whose main carries the configured policy, a clone of it, a
    /// task store and a `gh` that answers each commit's check runs from a file.
    struct Fixture {
        dir: TempDir,
        root: PathBuf,
        repo: PathBuf,
        policy: Policy,
        base: String,
        _env: crate::test_env_guard::TestEnvGuard,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let repo = dir.path().join("repo");
            let mut env = crate::test_env_guard::TestEnvGuard::new();
            std::fs::create_dir_all(dir.path().join("checks")).unwrap();
            let gh = dir.path().join("gh");
            crate::test_paths::warm_stub(&gh, &format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'repo view' ] && echo '{{\"nameWithOwner\":\"acme/cas\"}}' && exit 0\n\
                 [ \"$1 $2\" = 'run view' ] && {{ cat '{}'; exit; }}\n\
                 case \"$4\" in\n*/check-runs) sha=${{4%/check-runs}}\n\
                 at=${{0%/*}}; echo read >> $at/reads\n[ -f $at/slow ] && rm $at/slow && exec sleep 30\n[ -f $at/down ] && exit 1\n\
                 cat '{}'/\"${{sha##*/}}.json\" 2>/dev/null || echo '{{\"check_runs\":[]}}' ;;\n*) exit 97 ;;\nesac\n",
                dir.path().join("failed.log").display(), dir.path().join("checks").display(),
            ));
            std::fs::write(dir.path().join("failed.log"), FAILED_LOG).unwrap();
            env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
            let mut fixture = Self { dir, root: repo.join(".cas"), repo, policy: serde_json::from_str(CONFIGURED_POLICY).unwrap(), base: String::new(), _env: env };
            let origin = fixture.dir.path().join("origin.git");
            fixture.git_in(fixture.dir.path(), &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
            fixture.git_in(fixture.dir.path(), &["init", "-q", "-b", "main", fixture.repo.to_str().unwrap()]);
            fixture.git(&["remote", "add", "origin", ORIGIN]);
            fixture.git(&["config", &format!("url.{}.insteadOf", origin.display()), ORIGIN]);
            fixture.git(&["config", "user.name", "Fixture"]);
            fixture.git(&["config", "user.email", "fixture@example.test"]);
            fixture.write(".git/info/exclude", "/.cas/\n");
            fixture.write(".cas/config.toml", "[project]\ncanonical_id = \"landing-fixture\"\n[verification]\nenabled = false\n");
            fixture.write(landing_receipt::POLICY_PATH, CONFIGURED_POLICY);
            fixture.write(crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT, REGENERATE);
            fixture.base = fixture.commit("base.rs", "// base\n");
            fixture.git(&["push", "-q", "origin", "main"]);
            fixture.git(&["switch", "-q", "--detach"]);
            let lead = cas_types::Agent::new_with_role("lead".into(), "lead".into(), cas_types::AgentRole::Supervisor);
            crate::store::open_agent_store(&fixture.root).unwrap().register(&lead).unwrap();
            fixture
        }

        fn root(&self) -> &Path {
            &self.root
        }

        fn git_in(&self, cwd: &Path, args: &[&str]) -> String {
            let output = crate::bounded_process::Command::new("git").current_dir(cwd).args(args).output().unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        }

        fn git(&self, args: &[&str]) -> String {
            self.git_in(&self.repo, args)
        }

        fn write(&self, path: &str, body: &str) {
            std::fs::create_dir_all(self.repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(self.repo.join(path), body).unwrap();
        }

        /// Commit `body` as `path` on the current HEAD.
        fn commit(&self, path: &str, body: &str) -> String {
            self.write(path, body);
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", path]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// A parked delivery `factory/<name>` of one commit on the first main
        /// that writes `path`, with its task.
        fn delivery_of(&self, name: &str, path: &str, body: &str) -> Member {
            self.git(&["switch", "-qc", &format!("factory/{name}"), &self.base]);
            let sha = self.commit(path, body);
            self.git(&["switch", "-q", "--detach"]);
            let member = Member { task: format!("cas-{name}"), branch: format!("factory/{name}"), sha, parked: true, allow_trunk: false };
            let mut task = cas_types::Task::new(member.task.clone(), name.to_string());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:landing-fixture".into(), target_branch: "main".into(),
            });
            task.deliverables.factory_branch_anchor = Some(member.sha.clone());
            task.deliverables.parked_branch = Some(member.branch.clone());
            crate::store::open_task_store(self.root()).unwrap().add(&task).unwrap();
            member
        }

        /// A parked delivery that adds `<name>.rs`.
        fn delivery(&self, name: &str) -> Member {
            self.delivery_of(name, &format!("{name}.rs"), &format!("// {name}\n"))
        }

        fn task(&self, member: &Member) -> cas_types::Task {
            crate::store::open_task_store(self.root()).unwrap().get(&member.task).unwrap()
        }

        fn withdraw(&self, member: &Member) {
            let mut task = self.task(member);
            task.status = cas_types::TaskStatus::InProgress;
            crate::store::open_task_store(self.root()).unwrap().update(&task).unwrap();
        }

        fn stalls(&self) -> Vec<cas_store::QueuedPrompt> {
            crate::store::open_prompt_queue_store(self.root()).unwrap().peek_all(20).unwrap().into_iter()
                .filter(|row| matches!(crate::supervisor_notices::parse_notice(&row.prompt), Some(("landing_rebuild_stall", _))))
                .collect()
        }

        /// Another writer lands its own `<name>.rs` on origin's main.
        fn move_main(&self, name: &str) -> String {
            self.git(&["switch", "-q", "--detach", &self.tip()]);
            let sha = self.commit(&format!("{name}.rs"), "// main\n");
            self.git(&["push", "-q", "origin", "HEAD:refs/heads/main"]);
            sha
        }

        /// The fetched tip of origin's main.
        fn tip(&self) -> String {
            self.git(&["fetch", "-q", "origin", "main"]);
            self.git(&["rev-parse", "refs/remotes/origin/main"])
        }

        fn on_origin(&self, reference: &str) -> bool {
            !self.git(&["ls-remote", "origin", &format!("refs/heads/{reference}")]).is_empty()
        }

        /// The generated index inside the tree of `commit`.
        fn generated(&self, commit: &str) -> String {
            self.git(&["show", &format!("{commit}:{GENERATED}")])
        }

        /// Publish the check runs GitHub holds at `sha`.
        fn checks(&self, sha: &str, runs: &[(&str, Option<&str>)]) {
            self.check_bodies(sha, &check_runs(runs));
        }

        fn check_bodies(&self, sha: &str, runs: &[serde_json::Value]) {
            let body = serde_json::json!({"check_runs": runs}).to_string();
            std::fs::write(self.dir.path().join("checks").join(format!("{sha}.json")), body).unwrap();
        }

        /// The queue of main, measuring each delivery against the task store.
        fn engine<T>(&self, run: impl FnOnce(&Engine<'_>) -> T) -> T {
            let standing = standing_in(self.root(), &self.repo, "main");
            run(&Engine {
                root: self.root(), repo: &self.repo, target: "main", policy: &self.policy,
                slug: Some("acme/cas"), standing: &standing, requested: &|_| true,
            })
        }

        /// The daemon's pass over the parked `members`.
        fn stage(&self, members: &[Member]) {
            let tip = self.tip();
            self.engine(|engine| engine.stage(&tip, members, true, &[])).unwrap();
        }

        fn state(&self) -> State {
            read_state(&queue_path(self.root(), &self.repo, "main"))
        }

        fn candidate(&self) -> Candidate {
            self.state().candidate.expect("a candidate in flight")
        }

        /// What an armed merge retry of `member` is told.
        fn retry(&self, member: &Member) -> CiStatus {
            self.retry_armed(member, Some(chrono::DateTime::UNIX_EPOCH))
        }

        fn retry_armed(&self, member: &Member, armed_at: Option<chrono::DateTime<chrono::Utc>>) -> CiStatus {
            let request = Retry { armed_at, ..self.request(member) };
            candidate_ci_status(self.root(), &request, |log| {
                log.lines().filter_map(|line| line.split_once("FAILED ")).map(|(_, test)| test.to_string()).collect()
            }).expect("main takes receipts")
        }

        fn request(&self, member: &Member) -> Retry {
            Retry {
                task: member.task.clone(), worktree: member.branch.clone(), branch: member.branch.clone(),
                sha: member.sha.clone(), ci_sha: member.sha.clone(), target: "main".into(), repo: self.repo.clone(),
                supervisor: "supervisor".into(), session: "landing".into(), force: false, allow_trunk: false,
                cleanup: None, armed_at: Some(chrono::Utc::now()), delivery: None, ci_rerun: Vec::new(),
                fast_lane: false, gate_hold: None, unparked: None,
            }
        }

        /// `worktree_merge`'s landing gate for `member` on the fetched target.
        fn admit(&self, member: &Member) -> Result<Landing, Hold> {
            let tip = self.tip();
            Ok(admit(self.root(), &self.repo, "main", self.policy.clone(), Some("acme/cas"), &tip, member.clone())?
                .expect("origin does not hold the delivery yet"))
        }

        /// `worktree_merge` of `member` with every other gate passing: stage,
        /// admit, confirm, then the Git step the manager takes for an admitted
        /// candidate, through the publication check. Returns the landed
        /// commit. The manager's own checks need the application host and are
        /// tested beside it.
        fn merge(&self, member: &Member) -> Result<String, Hold> {
            self.merge_reviewed(member, None)
        }

        fn merge_reviewed(&self, member: &Member, review: Option<(String, String)>) -> Result<String, Hold> {
            let tip = self.tip();
            self.engine(|engine| engine.stage(&tip, std::slice::from_ref(member), false, &[])).unwrap();
            let landing = self.admit(member)?;
            landing.confirm(self.root(), &self.repo, "main", review, Ok(()))?;
            landing.intend_others(self.root(), "main", "supervisor").unwrap();
            let receipt = &landing.proven.receipt;
            self.git(&["update-ref", "refs/heads/main", &receipt.base]);
            let mut publish = |head: &str, base: &str| {
                receipt.admit_landing(&self.repo, head, base)
                    .map_err(|mismatch| crate::worktree::GitError::CommandFailed(receipt.explain(&mismatch)))?;
                self.git(&["push", "-q", "origin", &format!("{head}:refs/heads/main")]);
                Ok(head.to_string())
            };
            let landed = GitOperations::new(self.repo.clone())
                .land_commit_with_publication("main", &member.sha, &receipt.head, &mut publish).unwrap().unwrap();
            landing.observe_others(self.root(), &self.repo, "main", &landed, "supervisor").unwrap();
            Ok(landed)
        }

        fn land_batch(&self, members: &[Member]) -> String {
            let (last, earlier) = members.split_last().expect("non-empty batch");
            for member in earlier {
                let hold = self.merge(member).unwrap_err();
                assert!(hold.note.contains("still owed"), "{hold:?}");
            }
            self.merge(last).unwrap()
        }
    }

    /// The commit a held merge waits on.
    fn waits_on(hold: &Hold) -> &str {
        match &hold.refusal {
            Refusal::Ci(BranchCiState::CodePending { sha, .. }) => sha,
            other => panic!("not a pending hold: {other:?}"),
        }
    }

    /// What a landing gate that nothing waits on tells its caller.
    fn landing_message(hold: &Hold) -> &str {
        match &hold.refusal {
            Refusal::Landing(message) => message,
            other => panic!("something waits on this hold: {other:?}"),
        }
    }

    fn assert_pr_held(landing: &Landing) {
        let refusal = merge_attempt::protected_pr_route(true, true, Some(landing), false, || Ok(Some("source"))).unwrap_err();
        assert_eq!(refusal.data.unwrap()["reason"], "landing_receipt_pr_unsupported");
    }

    #[test]
    fn missing_job_is_awaited_from_the_last_finished_check() {
        let policy: Policy = serde_json::from_str(CONFIGURED_POLICY).unwrap();
        let now = chrono::Utc::now();
        // Published 13 minutes ago, every check over, the last one `idle` ago.
        let judged = |checks: &[(&str, Option<&str>)], idle: chrono::Duration| {
            let mut runs = check_runs(checks);
            for run in &mut runs {
                run["completed_at"] = serde_json::json!((now - chrono::Duration::minutes(12)).to_rfc3339());
            }
            runs[0]["completed_at"] = serde_json::json!((now - idle).to_rfc3339());
            proof(&policy, &runs, now - chrono::Duration::minutes(13))
        };
        let (seconds, past_grace) = (chrono::Duration::seconds(4), chrono::Duration::minutes(11));
        let mut absent = complete();
        absent.pop();
        assert!(matches!(judged(&absent, seconds), Proof::Running { .. }));
        assert!(matches!(judged(&absent, past_grace), Proof::Red { job: None, .. }));
        assert!(matches!(judged(&complete_except("Fast Validation", Some("skipped")), seconds), Proof::Red { job: None, .. }));
    }

    #[test]
    fn delivery_lands_only_on_its_candidate_receipt() {
        let fixture = Fixture::new();
        let a = fixture.delivery("a");
        fixture.checks(&a.sha, &complete());
        let hold = fixture.merge(&a).unwrap_err();
        let candidate = fixture.candidate();
        assert_eq!(waits_on(&hold), candidate.head());
        assert_eq!(candidate.reference, format!("factory/candidate/a/{}", candidate.head()));
        assert!(fixture.on_origin(&candidate.reference), "candidate CI runs on the pushed ref");
        assert_eq!(fixture.tip(), fixture.base, "nothing lands before the candidate's receipt");

        // Dec 29, 2026: GitHub answered too late, three merges in a row. One
        // slower read is allowed, and only its answer decides.
        let reads = || std::fs::read_to_string(fixture.dir.path().join("reads")).unwrap_or_default().lines().count();
        let slow_admission = || {
            std::fs::write(fixture.dir.path().join("slow"), "").unwrap();
            let before = reads();
            let admitted = fixture.admit(&a);
            assert_eq!(reads() - before, 2, "one timeout buys one more read");
            admitted
        };
        fixture.checks(candidate.head(), &complete_except("suite shard 2/3", Some("failure")));
        assert_eq!(waits_on(&slow_admission().unwrap_err()), candidate.head(), "a red answer still holds the merge");
        fixture.checks(candidate.head(), &complete());
        std::fs::write(fixture.dir.path().join("down"), "").unwrap();
        let unread = slow_admission().unwrap_err();
        assert!(matches!(unread.refusal, Refusal::Ci(BranchCiState::UnvalidatedCode { .. })), "{unread:?}");
        std::fs::remove_file(fixture.dir.path().join("down")).unwrap();
        // A green suite for the candidate's URL that names the delivery's commit.
        let mut foreign = check_runs(&complete());
        foreign[0]["head_sha"] = serde_json::json!(a.sha);
        fixture.check_bodies(candidate.head(), &foreign);
        let misnamed = slow_admission().map(|landing| landing.proven.receipt).unwrap_err();
        assert!(matches!(misnamed.refusal, Refusal::Ci(BranchCiState::UnvalidatedCode { .. })), "{misnamed:?}");
        assert!(fixture.admit(&a).is_err(), "a first answer is held to the same commit");
        assert_eq!(fixture.tip(), fixture.base);
        fixture.checks(candidate.head(), &complete());
        let landing = slow_admission().unwrap();
        assert_pr_held(&landing);
        let local = merge_attempt::protected_pr_route::<()>(false, true, None, false, || panic!("local merge probed GitHub"));
        assert_eq!(local.unwrap(), None);
        let ordinary = merge_attempt::protected_pr_route(true, true, None, false, || Ok(Some("source")));
        assert_eq!(ordinary.unwrap(), Some("source"));
        let owed = merge_attempt::protected_pr_route(true, true, None, true, || Ok(Some("source"))).unwrap_err();
        assert_eq!(owed.data.unwrap()["reason"], "landing_receipt_pr_unsupported");

        assert_eq!(fixture.merge(&a).unwrap(), candidate.head());
        assert_eq!(fixture.tip(), candidate.head(), "main fast-forwards to the proven commit");
        assert_eq!(fixture.generated(candidate.head()), "a.rs\nbase.rs");
    }

    #[test]
    fn unreviewed_candidate_cannot_outlive_its_exemption() {
        let fixture = Fixture::new();
        let mut member = fixture.delivery_of("guide", "docs/guide.md", "Guide\n");
        let mut task = fixture.task(&member);
        task.status = cas_types::TaskStatus::InProgress;
        task.deliverables.retain_factory_branch_anchor_as_history();
        crate::store::open_task_store(fixture.root()).unwrap().update(&task).unwrap();
        fixture.git(&["switch", "-q", &member.branch]);
        member.sha = fixture.commit("gear.rs", "fn turn() {}\n");
        member.parked = false;
        member.allow_trunk = true;
        fixture.stage(std::slice::from_ref(&member));
        let candidate = fixture.candidate();
        fixture.checks(candidate.head(), &complete());
        let landing = fixture.admit(&member).unwrap();

        // Review becomes mandatory while this explicit merge is in flight.
        fixture.write(".cas/config.toml", "[project]\ncanonical_id = \"landing-fixture\"\n[verification]\nenabled = true\nadvisory_only=false\n");
        let held = landing.confirm(fixture.root(), &fixture.repo, "main", None, Ok(())).unwrap_err();
        assert_eq!(held.code, Some(code::SCOPE_CHANGED));
        fixture.stage(&[]);
        assert!(fixture.state().candidate.is_none());
        assert!(!fixture.on_origin(&candidate.reference));
    }

    /// cas-8ac3: the target moving under a candidate spends its proof. The
    /// candidate is rebuilt on the new target and only that receipt lands.
    #[test]
    fn moved_target_rebuilds_the_candidate() {
        let fixture = Fixture::new();
        let a = fixture.delivery("a");
        fixture.merge(&a).unwrap_err();
        let first = fixture.candidate();
        fixture.stage(&[fixture.delivery("fresh")]);
        fixture.checks(first.head(), &complete());
        let moved = fixture.move_main("peer");

        let hold = fixture.merge(&a).unwrap_err();
        let rebuilt = fixture.candidate();
        assert_eq!((rebuilt.base.as_str(), waits_on(&hold)), (moved.as_str(), rebuilt.head()));
        assert_eq!(rebuilt.members, [a.clone()]);
        assert!(fixture.state().rebuild.is_none());
        assert_ne!(rebuilt.head(), first.head());
        assert!(!fixture.on_origin(&first.reference), "the spent candidate's ref is retired");
        assert_eq!(fixture.tip(), moved, "the first receipt lands nothing on the moved target");

        fixture.checks(rebuilt.head(), &complete());
        assert_eq!(fixture.merge(&a).unwrap(), rebuilt.head());
        assert_eq!(fixture.generated(&fixture.tip()), "a.rs\nbase.rs\npeer.rs");
    }

    /// cas-8ac3: a red batch drops the member whose own tip is red and proves
    /// the rest once more. The culprit is refused and the rest lands on the
    /// new receipt, never on the red one.
    #[test]
    fn red_batch_reproves_without_its_culprit() {
        let mut fixture = Fixture::new();
        fixture._env.set("GIT_AUTHOR_DATE", "1700000000 +0000");
        fixture._env.set("GIT_COMMITTER_DATE", "1700000000 +0000");
        let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
        fixture.stage(&[a.clone(), b.clone()]);
        let batch = fixture.candidate();
        assert_eq!(batch.members, [a.clone(), b.clone()], "everything parked goes into one candidate");
        let red = complete_except("suite shard 2/3", Some("failure"));
        fixture.checks(batch.head(), &red);
        fixture.checks(&b.sha, &red);

        fixture.stage(&[]);
        let reduced = fixture.candidate();
        assert_eq!((reduced.members.as_slice(), reduced.reproof), ([a.clone()].as_slice(), true));
        assert_ne!(reduced.head(), batch.commits[0], "reduced candidate must not reuse a retired batch commit");
        assert_eq!(fixture.retry(&a), CiStatus::Pending);
        fixture.checks(reduced.head(), &complete_except("suite shard 2/3", None));
        assert_eq!(fixture.retry(&a), CiStatus::Pending, "the reduced candidate still needs every shard");

        let hold = fixture.merge(&a).unwrap_err();
        assert_eq!(waits_on(&hold), reduced.head());
        let queued = fixture.merge(&b).unwrap_err();
        assert_eq!(waits_on(&queued), reduced.head(), "red in a batch ends no request: b is proven alone next");
        assert_eq!(fixture.retry(&b), CiStatus::Pending);
        assert_eq!(fixture.tip(), fixture.base, "a red proof lands nothing");

        fixture.checks(reduced.head(), &complete());
        assert_eq!(fixture.merge(&a).unwrap(), reduced.head());
        assert_eq!(fixture.generated(&fixture.tip()), "a.rs\nbase.rs");

        // Landing a moves main, and b gets its own candidate there.
        let hold = fixture.merge(&b).unwrap_err();
        let rebuilt = fixture.candidate();
        assert_eq!(rebuilt.base, reduced.head());
        assert_eq!(rebuilt.members, [b.clone()]);
        assert_ne!(rebuilt.head(), batch.head(), "rebuilt candidate must not collide with the retired red batch head");
        assert_eq!(waits_on(&hold), rebuilt.head());
        fixture.checks(rebuilt.head(), &complete());
        assert_eq!(fixture.merge(&b).unwrap(), rebuilt.head());
    }

    #[test]
    fn legacy_red_without_base_loads_for_reproof() {
        let state: State = serde_json::from_value(serde_json::json!({
            "waiting": [{"task": "cas-w", "branch": "factory/w", "sha": "w", "parked": true}],
            "singles": [{"task": "cas-s", "branch": "factory/s", "sha": "s", "parked": true}],
            "red": [{
                "member": {"task": "cas-a", "branch": "factory/a", "sha": "a", "parked": true},
                "head": "failed", "reason": "build failed"
            }]
        })).unwrap();
        assert!(state.red[0].base.is_empty());
        assert!(state.pending_batches.is_empty(), "old JSON without pending_batches defaults empty");
        assert_eq!(state.waiting.len(), 1);
        assert_eq!(state.singles.len(), 1);
    }

    #[test]
    fn red_batch_without_culprit_bisects_and_rebatches_healthy_queue() {
        let fixture = Fixture::new();
        let members: Vec<Member> = (1..=12).map(|i| fixture.delivery(&format!("m{i:02}"))).collect();
        let waiting = fixture.delivery("wait");
        for member in members.iter().chain(std::iter::once(&waiting)) {
            fixture.checks(&member.sha, &complete());
        }
        let red = complete_except("suite shard 2/3", Some("failure"));

        fixture.stage(&members);
        fixture.stage(std::slice::from_ref(&waiting));
        let batch12 = fixture.candidate();
        assert_eq!(batch12.members, members);
        assert_eq!(fixture.state().waiting, vec![waiting.clone()]);

        fixture.checks(batch12.head(), &red);
        let refused = fixture.admit(&members[0]).unwrap_err();
        assert_eq!(waits_on(&refused), batch12.head(), "a red batch refuses nobody");
        assert_eq!(fixture.retry(&members[0]), CiStatus::Pending);
        assert_eq!(fixture.tip(), fixture.base, "red candidate must never land");

        fixture.stage(&[]);
        let left6 = fixture.candidate();
        assert_eq!(left6.members, members[0..6]);
        let state = fixture.state();
        assert!(state.singles.is_empty(), "bisection must not explode into singles: {state:?}");
        assert_eq!(state.pending_batches, vec![members[6..12].to_vec()]);
        assert_eq!(state.waiting, vec![waiting.clone()]);
        assert_eq!(fixture.retry(&members[6]), CiStatus::Pending, "queued bisection half waits behind active half");

        fixture.checks(left6.head(), &complete());
        assert_eq!(fixture.land_batch(&members[0..6]), left6.head());
        assert_eq!(fixture.tip(), left6.head());

        fixture.stage(&[]);
        let right6 = fixture.candidate();
        assert_eq!(right6.base, left6.head());
        assert_eq!(right6.members, members[6..12]);
        assert!(fixture.state().pending_batches.is_empty());
        assert_eq!(fixture.state().waiting, vec![waiting.clone()]);
        fixture.checks(right6.head(), &red);

        fixture.stage(&[]);
        let left3 = fixture.candidate();
        assert_eq!(left3.members, members[6..9]);
        assert_eq!(fixture.state().pending_batches, vec![members[9..12].to_vec()]);
        fixture.checks(left3.head(), &red);

        fixture.stage(&[]);
        let pair = fixture.candidate();
        assert_eq!(pair.members, members[6..8]);
        assert_eq!(fixture.state().pending_batches, vec![vec![members[8].clone()], members[9..12].to_vec()]);
        fixture.checks(pair.head(), &red);

        fixture.stage(&[]);
        let solo_m07 = fixture.candidate();
        assert_eq!(solo_m07.members, vec![members[6].clone()]);
        assert_eq!(
            fixture.state().pending_batches,
            vec![vec![members[7].clone()], vec![members[8].clone()], members[9..12].to_vec()],
        );
        fixture.checks(solo_m07.head(), &complete());
        assert_eq!(fixture.land_batch(&members[6..7]), solo_m07.head());

        fixture.stage(&[]);
        let solo_m08 = fixture.candidate();
        assert_eq!(solo_m08.base, solo_m07.head());
        assert_eq!(solo_m08.members, vec![members[7].clone()]);
        fixture.checks(solo_m08.head(), &red);

        fixture.stage(&[]);
        let rebatched = fixture.candidate();
        let expected_tail = &members[8..];
        assert_eq!(rebatched.members, expected_tail);
        let state = fixture.state();
        assert!(state.pending_batches.is_empty(), "remaining halves must re-batch after Red isolation: {state:?}");
        assert!(state.singles.is_empty());
        assert_eq!(state.waiting, [waiting.clone()]);
        assert_eq!(state.red.len(), 1);
        assert_eq!(state.red[0].member, members[7]);
        let refused_m08 = fixture.merge(&members[7]).unwrap_err();
        assert!(matches!(&refused_m08.refusal, Refusal::Ci(BranchCiState::Red { sha, .. }) if sha == solo_m08.head()), "{refused_m08:?}");

        fixture.checks(rebatched.head(), &complete());
        assert_eq!(fixture.land_batch(expected_tail), rebatched.head());
        let generated = fixture.generated(&fixture.tip());
        for member in members.iter().filter(|m| m.task != members[7].task) {
            let file = format!("{}.rs", member.task.strip_prefix("cas-").unwrap());
            assert!(generated.contains(&file), "{file} should have landed: {generated}");
        }
        assert!(!generated.contains("m08.rs"), "isolated red member must not land: {generated}");
        assert!(!generated.contains("wait.rs"));
        fixture.stage(&[]);
        assert!(fixture.candidate().members.contains(&waiting));
    }

    #[test]
    fn single_member_red_records_red_and_reopened_member_rebatches() {
        let fixture = Fixture::new();
        let solo = fixture.delivery("solo");
        fixture.checks(&solo.sha, &complete());
        let red = complete_except("suite shard 2/3", Some("failure"));

        fixture.stage(std::slice::from_ref(&solo));
        let solo_cand = fixture.candidate();
        fixture.checks(solo_cand.head(), &red);
        fixture.stage(&[]);
        let state = fixture.state();
        assert!(state.candidate.is_none());
        assert!(state.pending_batches.is_empty());
        assert!(state.singles.is_empty());
        assert_eq!(state.red.len(), 1);
        assert_eq!(state.red[0].member, solo);
        let refused = fixture.merge(&solo).unwrap_err();
        assert!(matches!(&refused.refusal, Refusal::Ci(BranchCiState::Red { sha, .. }) if sha == solo_cand.head()), "{refused:?}");
        assert_eq!(fixture.tip(), fixture.base);

        let mut solo_task = fixture.task(&solo);
        solo_task.status = cas_types::TaskStatus::Open;
        crate::store::open_task_store(fixture.root()).unwrap().update(&solo_task).unwrap();

        let (a, b, c, d) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"), fixture.delivery("d"));
        for m in [&a, &b, &c, &d] {
            fixture.checks(&m.sha, &complete());
        }
        fixture.stage(&[a.clone(), b.clone(), c.clone(), d.clone()]);
        let batch4 = fixture.candidate();
        fixture.checks(batch4.head(), &red);
        fixture.stage(&[]);
        assert_eq!(fixture.candidate().members, [a.clone(), b.clone()]);
        assert_eq!(fixture.state().pending_batches, vec![vec![c.clone(), d.clone()]]);

        let mut task_a = fixture.task(&a);
        task_a.status = cas_types::TaskStatus::Open;
        crate::store::open_task_store(fixture.root()).unwrap().update(&task_a).unwrap();

        fixture.stage(&[]);
        let rebatched = fixture.candidate();
        assert_eq!(rebatched.members, [b.clone(), c.clone(), d.clone()]);
        assert!(fixture.state().pending_batches.is_empty());
        fixture.checks(rebatched.head(), &complete());
        assert_eq!(fixture.land_batch(&[b, c, d]), rebatched.head());
    }

    /// cas-8ac3: a proven batch lands as one fast-forward, and only once
    /// every member passed its own merge gates. The merge that lands it
    /// records the delivery of every member, and a member origin already
    /// holds is finished without rejoining the queue.
    #[test]
    fn batch_lands_once_every_member_is_admitted() {
        let fixture = Fixture::new();
        let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
        fixture.stage(&[a.clone(), b.clone()]);
        let batch = fixture.candidate();
        fixture.checks(batch.head(), &complete());
        assert_pr_held(&fixture.admit(&a).unwrap());

        let hold = fixture.merge(&a).unwrap_err();
        assert!(waits_on(&hold) == batch.head() && hold.note.contains("still owed") && hold.note.contains(&b.task), "{hold:?}");
        assert_eq!(fixture.tip(), fixture.base, "one member's gates land nothing");
        assert!(cas_store::observed_delivery_merges_into(fixture.root(), "main").unwrap().is_empty(), "a held member records nothing");
        assert_eq!(fixture.merge(&b).unwrap(), batch.head());
        assert_eq!(fixture.tip(), batch.head());

        let observed = cas_store::observed_delivery_merges_into(fixture.root(), "main").unwrap();
        assert!(matches!(observed.as_slice(), [earlier] if earlier.task_id == a.task
            && earlier.source_commit_sha == a.sha && earlier.merge_commit_sha == batch.head()), "{observed:?}");
        assert!(!cas_store::has_pending_observed_delivery_merge(fixture.root(), &a.task, &a.branch, "main", &a.sha).unwrap());
        fixture.stage(&[]);
        let tip = fixture.tip();
        let finished = admit(fixture.root(), &fixture.repo, "main", fixture.policy.clone(), Some("acme/cas"), &tip, a.clone());
        assert!(matches!(finished, Ok(None)), "origin holds it: nothing is left to prove");
        stage_delivery(fixture.root(), &fixture.repo, "main", &a);
        assert!(fixture.state().members().next().is_none(), "a landed delivery never rejoins the queue");
    }

    fn dispatch_reviews(fixture: &Fixture, members: &[&Member]) {
        use super::super::super::premerge_verification::context_digest;
        let root = fixture.root();
        let tasks = crate::store::open_task_store(root).unwrap();
        fixture.write(".cas/config.toml", "[project]\ncanonical_id = \"landing-fixture\"\n[verification]\nenabled = true\nadvisory_only=false\n");
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing("lead".into());
        for member in members {
            // Bind a real review in the local project, with main as its worktree parent.
            let mut task = fixture.task(member);
            task.deliverables.work_target = None;
            tasks.update(&task).unwrap();
            crate::store::open_worktree_store(root).unwrap().add(&cas_types::Worktree::new(
                task.id.clone(), member.branch.clone(), "main".into(), fixture.repo.join(&task.id),
            )).unwrap();
            let candidate = core.build_verification_candidate_sync(&task, &fixture.repo, &member.branch, "main",
                context_digest(root, &task).unwrap(), None).unwrap();
            cas_store::create_verification_dispatch_bound(root, &task.id, "lead", "lead",
                &cas_types::VerificationProofBoundary::task_at(candidate.proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        }
    }

    fn approve(fixture: &Fixture, member: &Member) -> (String, String) {
        verdict(fixture, member, cas_types::VerificationStatus::Approved)
    }

    fn verdict(fixture: &Fixture, member: &Member, status: cas_types::VerificationStatus) -> (String, String) {
        use cas_types::{Verification, VerificationProvenance};
        let root = fixture.root();
        let dispatch = cas_store::get_latest_verification_dispatch(root, &member.task).unwrap().unwrap();
        let mut verdict = Verification::new(format!("ver-{}", member.task), member.task.clone());
        verdict.status = status;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(dispatch.owner_agent_id.clone());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        let mut db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let tx = db.transaction().unwrap();
        cas_store::add_verification_with_conn(&tx, &verdict).unwrap();
        assert!(cas_store::resolve_verification_dispatch_with_conn(&tx, &dispatch.id, &dispatch.owner_agent_id, None, true).unwrap().is_some());
        tx.commit().unwrap();
        (dispatch.id, verdict.id)
    }

    #[test]
    fn early_green_waits_for_review_and_yields_to_approved_work() {
        for change in ["approved peer", "rejection", "revision", "base", "red"] {
            let fixture = Fixture::new();
            let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
            dispatch_reviews(&fixture, &[&a, &b]);
            for member in [&a, &b] {
                let dispatch = cas_store::get_latest_verification_dispatch(fixture.root(), &member.task).unwrap().unwrap();
                assert!(review::record_queued_merge(fixture.root(), &dispatch.id));
            }
            fixture.stage(&[a.clone(), b.clone()]);
            let early = fixture.candidate();
            assert_eq!(early.members, [a.clone()]);
            assert!(fixture.on_origin(&early.reference));
            fixture.checks(early.head(), &complete());
            let ready = fixture.engine(|engine| engine.stage(&fixture.tip(), &[a.clone(), b.clone()], true, &[])).unwrap();
            assert!(ready.is_none() && fixture.admit(&a).is_err(), "green alone must never land");
            assert!(matches!(fixture.retry(&a), CiStatus::Pending));
            assert_eq!(fixture.candidate().head(), early.head());
            match change {
                "approved peer" => { approve(&fixture, &b); }
                "rejection" => { verdict(&fixture, &a, cas_types::VerificationStatus::Rejected); }
                "revision" => {
                    fixture.git(&["switch", "-q", &a.branch]);
                    fixture.commit("a.rs", "// revised\n");
                }
                "base" => { fixture.move_main("other"); }
                "red" => fixture.checks(early.head(), &complete_except("Fast Validation", Some("failure"))),
                _ => unreachable!(),
            }
            fixture.stage(&[a.clone(), b.clone()]);
            assert!(!fixture.on_origin(&early.reference), "{change} must retire the earlier run");
            if change == "base" {
                assert!(fixture.state().candidate.is_none());
            } else {
                assert_eq!(fixture.candidate().members, [b], "{change}");
            }
            assert!(!fixture.git(&["rev-list", "origin/main"]).contains(early.head()));
            if change == "red" {
                assert!(matches!(fixture.retry(&a), CiStatus::RedAlone { .. }));
            }
        }
    }

    #[test]
    fn approval_while_a_survivor_rebuilds_keeps_its_place() {
        for standalone in [false, true] {
            let fixture = Fixture::new();
            let (a, b, c, d) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"), fixture.delivery("d"));
            fixture.stage(&[a.clone(), b.clone(), c.clone(), d.clone()]);
            let batch = fixture.candidate();
            let (repair, fresh) = (fixture.delivery("repair"), fixture.delivery("fresh"));
            fixture.stage(std::slice::from_ref(&repair));
            fixture.checks(batch.head(), &complete());
            // A queue from before review-first staging can still contain
            // pending peers. Both arrivals have their own valid approvals.
            dispatch_reviews(&fixture, &[&a, &b, &c, &d, &repair, &fresh]);
            let approval = approve(&fixture, &a);
            approve(&fixture, &repair);
            if standalone {
                let landing = fixture.admit(&a).unwrap();
                landing.confirm(fixture.root(), &fixture.repo, "main", Some(approval.clone()),
                    Err("requires its own proof".into())).unwrap_err();
            } else {
                fixture.withdraw(&d);
            }
            fixture.stage(&[]);
            let first = fixture.candidate();
            assert_eq!(first.members, [a.clone()], "the pending reviews cannot hold A, standalone={standalone}");
            assert_eq!(fixture.retry(&b), CiStatus::Pending);
            let second_approval = approve(&fixture, &b);
            approve(&fixture, &fresh);
            fixture.stage(std::slice::from_ref(&fresh));
            assert_eq!(fixture.candidate(), first, "B's approval must not interrupt A's proof");
            fixture.checks(first.head(), &complete());
            assert_eq!(fixture.merge_reviewed(&a, Some(approval)).unwrap(), first.head());
            fixture.stage(&[]);
            let second = fixture.candidate();
            assert_eq!(second.base, first.head());
            assert_eq!(second.members, [b.clone()], "B must stay ahead of pending C and new work");
            fixture.checks(second.head(), &complete());
            assert_eq!(fixture.merge_reviewed(&b, Some(second_approval)).unwrap(), second.head());
            assert_eq!(fixture.generated(&fixture.tip()), "a.rs\nb.rs\nbase.rs");
            fixture.stage(&[]);
            assert_eq!(fixture.candidate().members, [repair, fresh], "pending C cannot enter a build");
            assert_eq!(fixture.retry(&c), CiStatus::Pending);
        }
    }

    /// A build can finish and review can approve a delivery while another
    /// required job is running. No admission exists at that point.
    #[test]
    fn reviewed_survivors_stay_together_through_target_move_and_bisection() {
        let fixture = Fixture::new();
        let (a, b, c, d) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"), fixture.delivery("d"));
        fixture.stage(&[a.clone(), b.clone(), c.clone(), d.clone()]);
        let batch = fixture.candidate();
        fixture.checks(batch.head(), &complete_except("suite shard 2/3", None));
        dispatch_reviews(&fixture, &[&a, &b, &c]);
        approve(&fixture, &a);
        approve(&fixture, &b);
        assert_eq!(waits_on(&fixture.admit(&a).unwrap_err()), batch.head());
        assert!(fixture.candidate().admitted.is_empty());
        fixture.withdraw(&d);
        fixture.stage(&[]);
        assert_eq!(fixture.candidate().members, [a.clone(), b.clone()], "pending C must not delay approved A and B");
        let moved = fixture.move_main("peer");
        fixture.stage(&[fixture.delivery("fresh")]);
        let rebuilt = fixture.candidate();
        assert_eq!(rebuilt.base, moved);
        assert_eq!(rebuilt.members, [a.clone(), b.clone()]);
        assert!(fixture.state().rebuild.is_none());
        let red = complete_except("suite shard 2/3", Some("failure"));
        fixture.checks(rebuilt.head(), &red);
        fixture.stage(&[]);
        let left = fixture.candidate();
        assert_eq!(left.members, [a]);
        approve(&fixture, &c);
        fixture.checks(left.head(), &red);
        fixture.stage(&[]);
        let right = fixture.candidate();
        assert_eq!(right.members, [b.clone()], "isolating A must not rejoin deferred C");
        assert!(fixture.state().rebuild.is_none(), "bisection alone is not repeated displacement");
        fixture.checks(right.head(), &complete());
        assert_eq!(fixture.admit(&b).unwrap().proven.receipt.head, right.head());
    }

    #[test]
    fn stall_follows_the_revision_while_review_is_pending() {
        for (case, expected) in [("pending", 1), ("mixed", 1), ("target moved", 0), ("review only", 0), ("standalone", 0)] {
            let fixture = Fixture::new();
            let (a, b, c) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"));
            if case == "mixed" {
                let (x, d, e) = (fixture.delivery("x"), fixture.delivery("d"), fixture.delivery("e"));
                fixture.stage(&[a.clone(), b.clone(), c.clone(), x.clone()]);
                dispatch_reviews(&fixture, &[&a, &b, &x, &d, &e]);
                for member in [&x, &d, &e] {
                    approve(&fixture, member);
                }
                fixture.withdraw(&c);
                fixture.stage(&[]);
                assert_eq!(fixture.candidate().members, [x.clone()]);
                fixture.withdraw(&x);
                fixture.stage(&[d.clone(), e.clone()]);
                assert_eq!(fixture.candidate().members, [d.clone(), e.clone()]);
                fixture.withdraw(&e);
                fixture.stage(&[]);
                assert_eq!(fixture.candidate().members, [d.clone()]);
                fixture.withdraw(&d);
            } else {
                fixture.stage(&[a.clone(), b.clone(), c.clone()]);
                dispatch_reviews(&fixture, &[&a, &b, &c]);
                if !matches!(case, "review only" | "standalone") {
                    fixture.withdraw(&c);
                    fixture.stage(&[]);
                    assert!(fixture.state().candidate.is_none());
                }
            }
            approve(&fixture, &a);
            approve(&fixture, &b);
            if case == "standalone" {
                let approval = approve(&fixture, &c);
                fixture.checks(fixture.candidate().head(), &complete());
                fixture.admit(&c).unwrap().confirm(fixture.root(), &fixture.repo, "main", Some(approval),
                    Err("requires its own proof".into())).unwrap_err();
            }
            fixture.stage(&[]);
            assert_eq!(fixture.candidate().members, [a.clone(), b.clone()]);
            assert!(fixture.stalls().is_empty());
            let base = if case == "target moved" {
                let moved = fixture.move_main("peer");
                fixture.stage(&[]);
                moved
            } else {
                fixture.base.clone()
            };
            fixture.withdraw(&b);
            fixture.stage(&[]);
            let published = fixture.candidate();
            assert_eq!(published.base, base);
            assert_eq!(published.members, [a.clone()]);
            assert!(fixture.on_origin(&published.reference));
            assert_eq!(fixture.stalls().len(), expected, "{case}");
            fixture.stage(&[]);
            assert_eq!(fixture.candidate(), published);
            let notices = fixture.stalls();
            eprintln!("GH #2967 {case}: {} warnings for {} on {}", notices.len(), published.head(), published.base);
            assert_eq!(notices.len(), expected, "{case}");
            if let Some(notice) = notices.first() {
                eprintln!("{}", notice.prompt);
                assert!(notice.prompt.contains(&a.sha[..12]) && notice.prompt.contains(&b.task));
                assert!(!notice.prompt.contains(&c.task));
            }
        }
    }

    /// GH #2967: consecutive withdrawals and fresh arrivals on one target.
    #[test]
    fn approved_survivors_land_despite_churn() {
        let fixture = Fixture::new();
        let supervisor = crate::store::open_agent_store(fixture.root()).unwrap().get("lead").unwrap();
        let tasks = crate::store::open_task_store(fixture.root()).unwrap();
        let start = std::time::Instant::now();
        let (a, b, c, d) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"), fixture.delivery("d"));
        // The local lead owns main even when the first survivor's epic is remote.
        let mut epic = cas_types::Task::new("cas-parent".into(), "Remote train".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.epic_verification_owner = Some("remote".into());
        tasks.add(&epic).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(a.task.clone(), epic.id, cas_types::DependencyType::ParentChild)).unwrap();
        let now = chrono::Utc::now();
        crate::cloud::crown::record(fixture.root(), "landing-fixture", &crate::cloud::crown::Holder {
            agent_id: supervisor.id.clone(), name: supervisor.name.clone(), machine: "local".into(), renewed_at: now,
            expires_at: now + chrono::Duration::minutes(10), epoch: 1, renewal_count: 1,
        }, now).unwrap();
        let repair = fixture.delivery("repair");
        fixture.stage(&[a.clone(), b.clone(), c.clone(), d.clone()]);
        let first = fixture.candidate();
        fixture.stage(std::slice::from_ref(&repair));
        assert_eq!(fixture.candidate(), first, "an arrival cannot interrupt a valid run");
        fixture.checks(first.head(), &complete());
        for member in [&a, &b, &c] {
            assert_eq!(waits_on(&fixture.merge(member).unwrap_err()), first.head());
        }
        assert_eq!(fixture.candidate().admitted.len(), 3);

        fixture.withdraw(&d);
        fixture.stage(&[]);
        let second = fixture.candidate();
        assert_ne!(second.head(), first.head());
        assert_eq!(second.members, [a.clone(), b.clone(), c.clone()]);
        assert!(second.admitted.is_empty());
        assert!(fixture.stalls().is_empty());
        fixture.checks(second.head(), &complete());
        let stale = fixture.admit(&a).unwrap();

        fixture.git(&["switch", "-q", &c.branch]);
        let replacement = Member { sha: fixture.commit("c.rs", "// replacement\n"), ..c.clone() };
        let mut task = fixture.task(&c);
        task.deliverables.factory_branch_anchor = Some(replacement.sha.clone());
        tasks.update(&task).unwrap();
        fixture.stage(std::slice::from_ref(&replacement));
        let third = fixture.candidate();
        assert_ne!(third.head(), second.head());
        assert_eq!(third.members, [a.clone(), b.clone()]);
        assert_eq!(fixture.stalls().len(), 1);
        assert_eq!(stale.confirm(fixture.root(), &fixture.repo, "main", None, Ok(())).unwrap_err().code, Some(code::CANDIDATE_CHANGED));

        fixture.withdraw(&repair);
        fixture.stage(&[fixture.delivery("fresh")]);
        let last = fixture.candidate();
        assert_eq!(last, third);
        assert_eq!(fixture.tip(), fixture.base, "no earlier receipt may advance main");
        fixture.checks(last.head(), &complete());
        assert_eq!(fixture.land_batch(&last.members), last.head());
        assert_eq!(fixture.tip(), last.head());
        let elapsed = start.elapsed();
        let snapshots = [&first, &second, &third, &last].map(|batch|
            (batch.head(), batch.members.iter().map(|member| member.task.as_str()).collect::<Vec<_>>()));
        eprintln!("GH #2967 replay through origin/main in {elapsed:?}: {snapshots:?}");
        let notices = fixture.stalls();
        assert_eq!(notices.len(), 1);
        let notice = &notices[0];
        assert_eq!(notice.target, supervisor.name);
        let warning = &notice.prompt;
        assert!(crate::supervisor_notices::is_action_envelope(warning));
        eprintln!("{warning}");
        for value in [a.task.as_str(), b.task.as_str(), c.task.as_str(), &fixture.base[..12], &last.head()[..12]] {
            assert!(warning.contains(value), "{warning}");
        }
        // On the new base, only two deliveries have passed their gates.
        // A refused publication must not let the others back into that pair.
        let (e, f) = (fixture.delivery("e"), fixture.delivery("f"));
        fixture.stage(&[e.clone(), f.clone()]);
        let next = fixture.candidate();
        assert_eq!(next.base, last.head());
        assert!(fixture.state().rebuild.is_none());
        fixture.checks(next.head(), &complete());
        for member in [&replacement, &e] {
            assert_eq!(waits_on(&fixture.merge(member).unwrap_err()), next.head());
        }
        fixture.withdraw(&f);
        let origin = fixture.dir.path().join("origin.git");
        fixture.git_in(&origin, &["config", "receive.hideRefs", "refs/heads/factory/candidate/"]);
        fixture.stage(&[]);
        assert_eq!(fixture.state().unbuilt[0].cause, Cause::Publication);
        assert_eq!(fixture.admit(&e).unwrap_err().code, Some(code::NOT_PUBLISHED));
        fixture.git_in(&origin, &["config", "--unset", "receive.hideRefs"]);
        fixture.stage(&[fixture.delivery("g")]);
        assert_eq!(fixture.candidate().members, [replacement.clone(), e.clone()]);
        assert_eq!(fixture.stalls().len(), 1);
        let red = complete_except("suite shard 2/3", Some("failure"));
        fixture.checks(fixture.candidate().head(), &red);
        fixture.checks(&e.sha, &red);
        fixture.stage(&[]);
        fixture.stage(&[]);
        assert_eq!(fixture.candidate().members, [replacement]);
        assert!(fixture.candidate().reproof);
        let notices = fixture.stalls();
        assert_eq!(notices.len(), 2, "a new target re-arms the warning");
        assert!(notices.iter().any(|notice| notice.prompt.contains(&e.task) && notice.prompt.contains("failed CI")));
    }

    /// cas-8ac3: a proof covers the deliveries as they were proven. A member
    /// retargeted while it stays parked at its commit spends the proof at the
    /// next gate, and an admission made on the old head cannot confirm the
    /// candidate rebuilt on the same base.
    #[test]
    fn changed_delivery_spends_the_proof() {
        for change in ["move", "close", "retarget"] {
            let fixture = Fixture::new();
            let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
            let tasks = crate::store::open_task_store(fixture.root()).unwrap();
            let mut epic = cas_types::Task::new("cas-parent".into(), "parent".into());
            epic.task_type = cas_types::TaskType::Epic;
            epic.deliverables.work_target = fixture.task(&b).deliverables.work_target;
            tasks.add(&epic).unwrap();
            tasks.add_dependency(&cas_types::Dependency::new(b.task.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
            fixture.stage(&[a.clone(), b.clone()]);
            let batch = fixture.candidate();
            fixture.checks(batch.head(), &complete());
            let landing = fixture.admit(&a).unwrap();
            let first = fixture.admit(&b).unwrap();
            let pending = first.confirm(fixture.root(), &fixture.repo, "main", None, Ok(())).unwrap_err();
            assert_eq!(waits_on(&pending), batch.head());
            match change {
                "move" => epic.branch = Some("epic/live".into()),
                "close" => epic.status = cas_types::TaskStatus::Closed,
                "retarget" => {
                    let mut child = fixture.task(&b);
                    child.deliverables.work_target.as_mut().unwrap().target_branch = "release".into();
                    tasks.update(&child).unwrap();
                }
                _ => unreachable!(),
            }
            tasks.update(&epic).unwrap();

            let spent = landing.confirm(fixture.root(), &fixture.repo, "main", None, Ok(())).unwrap_err();
            assert_eq!((waits_on(&spent), spent.code), (a.sha.as_str(), Some(code::PROOF_SPENT)), "{spent:?}");
            assert!(!fixture.on_origin(&batch.reference), "the spent candidate's ref is retired");
            assert_eq!(fixture.admit(&b).unwrap_err().code, Some(code::SCOPE_CHANGED), "a retargeted delivery is not this queue's");

            fixture.stage(&[fixture.delivery("fresh")]);
            let alone = fixture.candidate();
            assert_eq!((alone.members.as_slice(), alone.base.as_str()), ([a.clone()].as_slice(), batch.base.as_str()));
            fixture.checks(alone.head(), &complete());
            let stale = landing.confirm(fixture.root(), &fixture.repo, "main", None, Ok(())).unwrap_err();
            assert_eq!(stale.code, Some(code::CANDIDATE_CHANGED), "{stale:?}");
            assert_eq!(fixture.tip(), fixture.base, "the old admission lands nothing");
            assert_eq!(fixture.merge(&a).unwrap(), alone.head());
            assert_eq!(fixture.generated(&fixture.tip()), "a.rs\nbase.rs");
        }
    }

    #[test]
    fn only_authorized_anonymous_merges_can_stand_without_a_task() {
        let fixture = Fixture::new();
        let mut member = fixture.delivery("named");
        member.parked = false;
        member.allow_trunk = true;
        let standing = standing_in(fixture.root(), &fixture.repo, "main");
        assert_eq!(standing(&member), Some(true));
        crate::store::open_task_store(fixture.root()).unwrap().delete(&member.task).unwrap();
        assert_eq!(standing(&member), Some(false));
        member.task = format!("merge-{}", member.sha);
        assert_eq!(standing(&member), Some(true));
        stage_delivery(fixture.root(), &fixture.repo, "main", &member);
        let prior = fixture.candidate();
        member.allow_trunk = false;
        assert_eq!(standing(&member), Some(false));
        assert_eq!(prior.position(&member), None);
        stage_delivery(fixture.root(), &fixture.repo, "main", &member);
        assert!(fixture.state().candidate.is_none());
        let worktrees = crate::store::open_worktree_store(fixture.root()).unwrap();
        let mut wt = cas_types::Worktree::new("wt-source".into(), member.branch.clone(), "main".into(), fixture.repo.clone());
        worktrees.add(&wt).unwrap();
        assert_eq!(standing(&member), Some(true));
        wt.status = cas_types::WorktreeStatus::Removed;
        worktrees.update(&wt).unwrap();
        assert_eq!(standing(&member), Some(false));
    }

    /// cas-0d5d: the poll staged a delivery without allow_trunk and its armed
    /// retry carried it. Either order keeps the place and the proof, and
    /// neither leaves the queue holding an authorization one call lacked.
    #[test]
    fn retry_with_another_allow_trunk_lands_on_the_same_proof() {
        for (queued, retried) in [(false, true), (true, false)] {
            let fixture = Fixture::new();
            let a = Member { allow_trunk: queued, ..fixture.delivery("a") };
            stage_delivery(fixture.root(), &fixture.repo, "main", &a);
            let proven = fixture.candidate();
            fixture.checks(proven.head(), &complete());

            let retry = Member { allow_trunk: retried, ..a.clone() };
            stage_delivery(fixture.root(), &fixture.repo, "main", &retry);
            let kept = fixture.candidate();
            assert_eq!(kept.head(), proven.head(), "queued {queued}, retried {retried}");
            assert_eq!(kept.members, [Member { allow_trunk: false, ..a }], "no call widens the queued authorization");
            assert_eq!(fixture.merge(&retry).unwrap(), proven.head());
        }
    }

    /// cas-0d5d: a P0 is proven next, ahead of a displaced group that would
    /// otherwise go first.
    #[test]
    fn waiting_p0_goes_into_the_next_candidate() {
        let fixture = Fixture::new();
        let (a, b, c) = (fixture.delivery("a"), fixture.delivery("b"), fixture.delivery("c"));
        let urgent = fixture.delivery("urgent");
        let mut task = fixture.task(&urgent);
        task.priority = cas_types::Priority::CRITICAL;
        crate::store::open_task_store(fixture.root()).unwrap().update(&task).unwrap();
        fixture.stage(&[a.clone(), b.clone(), c.clone()]);
        fixture.stage(&[urgent.clone()]);
        fixture.withdraw(&a);
        fixture.stage(&[]);
        assert_eq!(fixture.candidate().members, [urgent]);
        assert_eq!(fixture.state().pending_batches, [vec![b, c]], "the displaced group keeps its place behind it");
    }

    /// The answer to a delivery proven red alone is the same whether main moves
    /// before staging sees the red run, before the request is visited, or not
    /// at all. Only a new request on the moved main proves it again.
    #[test]
    fn red_alone_ends_the_request_in_any_order_cas_01b4() {
        for (before_staging, before_visit) in [(false, false), (false, true), (true, false)] {
            let fixture = Fixture::new();
            let solo = fixture.delivery("solo");
            fixture.stage(std::slice::from_ref(&solo));
            let run = fixture.candidate();
            fixture.checks(run.head(), &complete_except("suite shard 2/3", Some("failure")));
            assert_eq!(fixture.retry(&solo), CiStatus::Pending, "staging records the answer first");
            if before_staging {
                fixture.move_main("other");
            }
            fixture.stage(std::slice::from_ref(&solo));
            if before_visit {
                fixture.move_main("other");
                fixture.stage(std::slice::from_ref(&solo));
            }
            let log = fixture.dir.path().join("failed.log");
            std::fs::remove_file(&log).unwrap();
            assert_eq!(fixture.retry(&solo), CiStatus::Pending, "GitHub has no log yet");
            std::fs::write(&log, FAILED_LOG).unwrap();
            let status = fixture.retry(&solo);
            assert!(matches!(&status, CiStatus::RedAlone { sha, detail } if sha == run.head()
                && detail.contains("2/3") && detail.contains("turns_gear")), "{status:?}");
            fixture.stage(std::slice::from_ref(&solo));
            assert!(fixture.state().candidate.is_none(), "nothing proves it again on its own");
            let again = Some(chrono::Utc::now());
            assert_eq!(fixture.retry_armed(&solo, again), CiStatus::Green { sha: solo.sha.clone() }, "a newer request is not answered by it");
            let asked = fixture.merge(&solo).unwrap_err();
            if before_staging || before_visit {
                assert_eq!(waits_on(&asked), fixture.candidate().head());
            } else {
                assert!(matches!(&asked.refusal, Refusal::Ci(BranchCiState::Red { sha, .. }) if sha == run.head()), "{asked:?}");
            }
        }
    }

    /// cas-8ac3: a delivery the queue cannot build is told what failed. A
    /// measured conflict names its paths and goes back to its worker; a failed
    /// regeneration is reported as that and waits.
    #[test]
    fn unbuilt_delivery_is_refused_with_what_failed() {
        let fixture = Fixture::new();
        let a = fixture.delivery("a");
        fixture.move_main("a");
        let conflicted = fixture.merge(&a).unwrap_err();
        assert_eq!(conflicted.code, Some(code::CONFLICT), "{conflicted:?}");
        assert!(landing_message(&conflicted).contains("a.rs"), "{conflicted:?}");

        let broken = fixture.delivery_of("broken", crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT, "exit 3\n");
        let failed = fixture.merge(&broken).unwrap_err();
        assert_eq!(failed.code, Some(code::NOT_GENERATED), "{failed:?}");
        assert_eq!(waits_on(&failed), broken.sha);
        assert!(failed.note.contains(crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT), "{failed:?}");
        // Its request stays, and only a moved target or a new request tries again.
        let unbuilt = |base: &str| {
            let state = fixture.state();
            assert!(state.candidate.is_none(), "{state:?}");
            assert!(state.unbuilt.iter().any(|own| own.member == broken && own.base == base), "{state:?}");
            let held = fixture.retry(&broken);
            assert!(matches!(&held, CiStatus::Held(why) if why.contains(&broken.sha)), "{held:?}");
        };
        let tip = fixture.tip();
        fixture.stage(&[]);
        unbuilt(&tip);
        let moved = fixture.move_main("elsewhere");
        fixture.stage(&[]);
        unbuilt(&moved);
    }

    /// A proven candidate only waits to land; once its landing was tried,
    /// staging measures the queue again.
    #[test]
    fn staging_leaves_a_proven_candidate_alone_until_it_was_tried_cas_01b4() {
        let fixture = Fixture::new();
        let (a, moved) = (fixture.delivery("a"), fixture.delivery("moved"));
        fixture.stage(std::slice::from_ref(&a));
        let head = fixture.candidate().head().to_string();
        fixture.checks(&head, &complete());
        fixture.stage(std::slice::from_ref(&moved));
        let mut task = fixture.task(&moved);
        task.status = cas_types::TaskStatus::Open;
        crate::store::open_task_store(fixture.root()).unwrap().update(&task).unwrap();
        let tip = fixture.tip();
        let stage = |tried: &[String]| fixture.engine(|engine| engine.stage(&tip, &[], true, tried)).unwrap().expect("proven");
        assert_eq!(stage(&[]).tasks, [a.task.clone()]);
        assert_eq!(fixture.state().waiting, [moved], "nothing else was measured");
        assert_eq!(stage(std::slice::from_ref(&head)).head, head);
        assert!(fixture.state().waiting.is_empty());
    }

    /// A poll never grants trunk authority. An explicit merge can grant it
    /// for its own delivery, and a new tip cannot inherit it.
    #[test]
    fn passive_poll_preserves_authority_only_at_the_explicit_tip() {
        let fixture = Fixture::new();
        let b = Member { allow_trunk: true, ..fixture.delivery("b") };
        stage_delivery(fixture.root(), &fixture.repo, "main", &b);
        let own = fixture.candidate();
        let mut parked = crate::factory_delivery_wake::Parked {
            task: b.task.clone(), branch: b.branch.clone(), sha: b.sha.clone(),
        };
        stage_parked(fixture.root(), &fixture.repo, "main", std::slice::from_ref(&parked), &[]).unwrap();
        assert_eq!(fixture.candidate(), own);
        assert_eq!(own.members, [b.clone()]);
        fixture.git(&["switch", "-q", &b.branch]);
        let mut task = fixture.task(&b);
        let sha = fixture.commit("b.rs", "// replacement\n");
        task.deliverables.factory_branch_anchor = Some(sha.clone());
        crate::store::open_task_store(fixture.root()).unwrap().update(&task).unwrap();
        parked.sha = sha.clone();
        stage_parked(fixture.root(), &fixture.repo, "main", std::slice::from_ref(&parked), &[]).unwrap();
        assert!(!fixture.on_origin(&own.reference));
        assert!(fixture.state().candidate.is_none(), "nobody asked to merge the new tip");
        let moved = Member { sha: sha.clone(), ..b.clone() };
        crate::factory_ci_retry::arm(fixture.root(), &fixture.request(&moved)).unwrap();
        stage_parked(fixture.root(), &fixture.repo, "main", &[parked], &[]).unwrap();
        assert_eq!(fixture.candidate().members, [Member { sha, allow_trunk: false, ..b }]);
    }
}
