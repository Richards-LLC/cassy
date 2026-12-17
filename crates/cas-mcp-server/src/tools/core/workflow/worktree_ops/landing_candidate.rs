//! CI v2 phase 2 (cas-8ac3): prove the exact landing tree once, at park.
//!
//! On a branch that takes landing receipts ([`landing_receipt`]), parked
//! deliveries wait in one queue per target. A candidate is the merge of every
//! waiting delivery onto the target's fetched tip, one commit per delivery
//! with the repository's generated output inside it. Its head is pushed to
//! `factory/candidate/<worker>/<head>`, where the full suite runs once, and the
//! target fast-forwards to that head on its receipt, so main CI reuses the
//! proof by tree hash.
//!
//! No timer batches work: a candidate is built only when none is in flight,
//! from everything waiting then. A moved target or a changed member spends the
//! proof and the candidate is rebuilt. A red batch drops the one member whose
//! own tip run is red and proves the reduced batch once; with no single
//! culprit, or a red re-proof, every member proves alone. A red proof never
//! lands a member, and a batch lands only once each member passed its own
//! merge gates.

use super::*;
use crate::factory_ci_retry::CiStatus;
use crate::worktree::GitOperations;
use landing_receipt::{Jobs, Policy, Refusal};
use serde::{Deserialize, Serialize};

/// A candidate with no required job running and no receipt is unproven once
/// this old: its CI never started, or it skipped the suite.
const START_GRACE_MINUTES: i64 = 10;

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
    /// The reduced batch that re-proves a red batch, once.
    reproof: bool,
    /// Republished after a cancelled required job, once.
    republished: bool,
    /// Deliveries that passed every gate of their own merge for this head.
    admitted: Vec<Admitted>,
    /// Tasks whose review waits for this candidate's build.
    unreviewed: Vec<String>,
}

impl Candidate {
    pub(super) fn head(&self) -> &str {
        self.commits.last().map_or(self.base.as_str(), String::as_str)
    }

    fn position(&self, member: &Member) -> Option<usize> {
        self.members.iter().position(|own| own.task == member.task && own.sha == member.sha)
    }
}

/// A member that passed its own merge gates, with the review (dispatch,
/// verdict) that approved it. The head lands once every member is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Admitted {
    task: String,
    review: Option<(String, String)>,
}

/// A delivery whose proof went red. It stands until the delivery changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Red {
    member: Member,
    head: String,
    job: Option<String>,
    url: Option<String>,
    reason: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    waiting: Vec<Member>,
    /// Members of a red batch with no clear culprit; each proves alone.
    singles: Vec<Member>,
    candidate: Option<Candidate>,
    red: Vec<Red>,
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
    let unproven = match landing_receipt::judge(policy, runs) {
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
    // runs, or the push is recent, a missing required job has yet to start.
    let running = runs.iter().any(|run| run.get("status").and_then(serde_json::Value::as_str) != Some("completed"));
    if running || chrono::Utc::now() - published_at < chrono::Duration::minutes(START_GRACE_MINUTES) {
        return Proof::Running { url: None };
    }
    Proof::Red { job: None, url: None, reason: unproven }
}

/// A re-park at a new SHA replaces the task's earlier entries; a red proof of
/// the old SHA no longer describes it.
fn enqueue(state: &mut State, member: &Member) {
    let same_delivery = |own: &Member| own.task != member.task || own.sha == member.sha;
    state.waiting.retain(same_delivery);
    state.singles.retain(same_delivery);
    state.red.retain(|red| same_delivery(&red.member));
    let known = state.waiting.iter()
        .chain(&state.singles)
        .chain(state.candidate.iter().flat_map(|candidate| &candidate.members))
        .chain(state.red.iter().map(|red| &red.member))
        .any(|own| own.task == member.task && own.sha == member.sha);
    if !known {
        state.waiting.push(member.clone());
    }
}

/// `factory/candidate/<worker>/`: the namespace candidate CI and its cleanup share.
fn namespace(member: &Member) -> String {
    member.branch.strip_prefix("factory/").unwrap_or(&member.task).chars()
        .map(|character| if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') { character } else { '-' })
        .collect()
}

/// Whether a queued delivery is still the one that was staged.
pub(super) fn standing_in<'a>(root: &'a Path, repo: &'a Path) -> impl Fn(&Member) -> bool + 'a {
    let tasks = crate::store::open_task_store(root).ok();
    move |member| {
        let at_sha = || GitOperations::new(repo.to_path_buf())
            .resolve_commit(&format!("refs/heads/{}", member.branch)).as_deref() == Some(member.sha.as_str());
        match tasks.as_ref().map(|tasks| tasks.get(&member.task)) {
            Some(Ok(task)) if member.parked => task.status == cas_types::TaskStatus::AwaitingMerge
                && task.deliverables.factory_branch_anchor.as_deref() == Some(member.sha.as_str()),
            Some(Ok(task)) => !task.is_terminal() && at_sha(),
            Some(Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_))) => !member.parked && at_sha(),
            // An unreadable store measures nothing; the candidate stands.
            _ => true,
        }
    }
}

/// This delivery's place in a proven candidate.
pub(super) struct Proven {
    pub(super) receipt: landing_receipt::Receipt,
    /// The candidate commit that merges this delivery; the head for the last member.
    pub(super) commit: String,
    /// The candidate holds other deliveries too; they land together.
    pub(super) batch: bool,
}

/// Why a delivery does not land now, with the line its refusal reports.
#[derive(Debug)]
pub(super) struct Hold {
    pub(super) refusal: Refusal,
    pub(super) note: String,
}

fn pending(sha: &str, url: Option<String>, note: String) -> Hold {
    Hold { refusal: Refusal::Ci(BranchCiState::CodePending { sha: sha.to_string(), url, waiting_for_rerun: false }), note }
}

/// One target's landing queue and the evidence it reads.
pub(super) struct Engine<'a> {
    pub(super) root: &'a Path,
    pub(super) repo: &'a Path,
    pub(super) target: &'a str,
    pub(super) policy: &'a Policy,
    /// The GitHub repository whose check runs are the receipts.
    pub(super) slug: Option<&'a str>,
    pub(super) standing: &'a dyn Fn(&Member) -> bool,
}

impl Engine<'_> {
    fn git(&self) -> GitOperations {
        GitOperations::new(self.repo.to_path_buf())
    }

    fn runs(&self, sha: &str) -> Option<Vec<serde_json::Value>> {
        landing_receipt::check_runs(self.repo, sha, self.slug)
    }

    fn retire(&self, candidate: &Candidate) {
        crate::factory_ci_retry::retire_candidate_ci(self.repo, &candidate.reference, candidate.head());
    }

    /// The one member of a red batch whose own tip run is red under the same policy.
    fn culprit(&self, candidate: &Candidate) -> Option<usize> {
        let mut red = candidate.members.iter().enumerate().filter(|(_, member)| {
            self.runs(&member.sha).is_some_and(|runs| matches!(landing_receipt::judge(self.policy, &runs), Jobs::Red { .. }))
        }).map(|(index, _)| index);
        let first = red.next()?;
        red.next().is_none().then_some(first)
    }

    /// Merge `members` onto `tip` in order and publish the head. A member that
    /// does not merge cleanly onto the batch so far is returned, left out.
    fn build(
        &self, tip: &str, members: &[Member], reproof: bool, republished: bool,
    ) -> Result<(Option<Candidate>, Vec<Member>), String> {
        let (mut kept, mut left_out, mut commits) = (Vec::new(), Vec::new(), Vec::new());
        let mut head = tip.to_string();
        for member in members {
            let tree = match super::super::premerge_verification::regenerated_merge_tree(self.repo, &head, &member.sha) {
                Ok(tree) => tree,
                Err(error) => {
                    tracing::info!(task = %member.task, %error, "delivery left out of the landing candidate");
                    left_out.push(member.clone());
                    continue;
                }
            };
            let mut message = format!("Merge {} ({}) into {}", member.branch, member.task, self.target);
            if republished {
                // A new commit, so the push starts a new run.
                message.push_str("\n\nCandidate republished after a cancelled CI run.");
            }
            head = landing_receipt::git_line(self.repo, &["commit-tree", &tree, "-p", &head, "-p", &member.sha, "-m", &message])?;
            commits.push(head.clone());
            kept.push(member.clone());
        }
        let Some(first) = kept.first() else {
            return Ok((None, Vec::new()));
        };
        let reference = format!("factory/candidate/{}/{head}", namespace(first));
        let outcome = self.git().publish_pinned_source_to_origin(&reference, &head, Duration::from_secs(120));
        if !outcome.is_published() {
            return Err(format!(
                "landing candidate {head} could not be published to {reference} ({})", outcome.push_state_label(),
            ));
        }
        Ok((Some(Candidate {
            base: tip.to_string(),
            members: kept,
            commits,
            reference,
            published_at: chrono::Utc::now(),
            reproof,
            republished,
            admitted: Vec::new(),
            unreviewed: Vec::new(),
        }), left_out))
    }

    /// Settle the candidate in flight against `tip` and its CI, then build the
    /// next one when none is left.
    fn advance(&self, state: &mut State, tip: &str) -> Result<(), String> {
        let git = self.git();
        let standing = |member: &Member| (self.standing)(member) && !git.is_ancestor(&member.sha, tip);
        state.waiting.retain(&standing);
        state.singles.retain(&standing);
        // A red run that was rerun is red no longer: the delivery is forgiven
        // and proven again from the queue.
        state.red.retain(|red| standing(&red.member) && !self.runs(&red.head).is_some_and(|runs| {
            matches!(landing_receipt::judge(self.policy, &runs), Jobs::Pending { .. } | Jobs::Complete { .. })
        }));
        // The members, `reproof` and `republished` of a candidate this pass owes.
        let mut next = None;
        if let Some(candidate) = state.candidate.take() {
            let head = candidate.head().to_string();
            let live: Vec<Member> = candidate.members.iter().filter(|member| standing(member)).cloned().collect();
            if live.len() != candidate.members.len() || candidate.base != tip {
                // A member left, the target moved or the candidate landed: the
                // proof is spent. What still stands is proven again, first.
                if !git.is_ancestor(&head, tip) {
                    self.retire(&candidate);
                }
                state.waiting.splice(0..0, live);
            } else {
                match self.runs(&head).map(|runs| proof(self.policy, &runs, candidate.published_at)) {
                    Some(Proof::Cancelled { .. }) if !candidate.republished => {
                        self.retire(&candidate);
                        next = Some((candidate.members, candidate.reproof, true));
                    }
                    Some(Proof::Red { job, url, reason }) => {
                        self.retire(&candidate);
                        let red = |member: &Member| Red {
                            member: member.clone(), head: head.clone(), job: job.clone(), url: url.clone(), reason: reason.clone(),
                        };
                        // A red batch gets one re-proof, without its culprit.
                        let culprit = if candidate.reproof { None } else { self.culprit(&candidate) };
                        if candidate.members.len() == 1 {
                            state.red.extend(candidate.members.iter().map(red));
                        } else if let Some(culprit) = culprit {
                            let mut reduced = candidate.members;
                            state.red.push(red(&reduced.remove(culprit)));
                            next = Some((reduced, true, false));
                        } else {
                            state.singles.splice(0..0, candidate.members);
                        }
                    }
                    // Unreadable CI is no answer; a running or complete proof stands.
                    _ => state.candidate = Some(candidate),
                }
            }
        }
        if state.candidate.is_some() {
            return Ok(());
        }
        let (members, reproof, republished) = match next {
            Some(next) => next,
            None if !state.singles.is_empty() => (vec![state.singles.remove(0)], false, false),
            None => (std::mem::take(&mut state.waiting), false, false),
        };
        if members.is_empty() {
            return Ok(());
        }
        match self.build(tip, &members, reproof, republished) {
            Ok((candidate, left_out)) => {
                if candidate.is_some() {
                    state.waiting.splice(0..0, left_out);
                }
                state.candidate = candidate;
                Ok(())
            }
            Err(error) => {
                // Nothing was published; the members wait for the next pass.
                state.waiting.splice(0..0, members);
                Err(error)
            }
        }
    }

    /// Add `members` to the queue and advance it on the fetched target `tip`.
    /// A queue another pass holds is left to that pass.
    pub(super) fn stage(&self, tip: &str, members: &[Member]) -> Result<(), String> {
        let Some(mut queue) = Queue::open(self.root, self.repo, self.target)? else {
            return Ok(());
        };
        for member in members {
            enqueue(&mut queue.state, member);
        }
        let advanced = self.advance(&mut queue.state, tip);
        queue.save()?;
        advanced
    }

    /// Whether the build of `member`'s candidate is green, so its review may start.
    fn build_green(&self, member: &Member) -> bool {
        let state = read_state(&queue_path(self.root, self.repo, self.target));
        state.candidate.as_ref().filter(|candidate| candidate.position(member).is_some())
            .and_then(|candidate| self.runs(candidate.head()))
            .is_some_and(|runs| landing_receipt::build_green(self.policy, &runs))
    }

    fn open(&self, member: &Member) -> Result<Queue, Hold> {
        match Queue::open(self.root, self.repo, self.target) {
            Ok(Some(queue)) => Ok(queue),
            Ok(None) => Err(pending(&member.sha, None,
                "Landing candidate: the queue is building a candidate; this delivery is proven by it or the next one.\n\n".into())),
            Err(error) => Err(Hold {
                refusal: Refusal::Landing(crate::gates::tag("G-108", format!("LANDING QUEUE UNAVAILABLE: {error}. No merge was attempted."))),
                note: String::new(),
            }),
        }
    }

    /// The landing gate, under the target lock: `member` is admitted on the
    /// receipt of the candidate that holds it, built on the fetched target
    /// `tip`. `reviewed` is false while its review waits for the candidate's
    /// build, and such a delivery is never admitted.
    pub(super) fn admit(&self, tip: &str, member: &Member, reviewed: bool) -> Result<Proven, Hold> {
        let mut queue = self.open(member)?;
        enqueue(&mut queue.state, member);
        if let Some(red) = queue.state.red.iter().find(|red| red.member.task == member.task && red.member.sha == member.sha) {
            let refusal = match &red.job {
                Some(job) => Refusal::Ci(BranchCiState::Red { sha: red.head.clone(), url: red.url.clone(), job: Some(job.clone()) }),
                None => landing_receipt::no_receipt(&red.head, &red.reason),
            };
            return Err(Hold { refusal, note: format!(
                "Landing candidate {} proved red for this delivery ({}). A red proof lands nothing: fix the delivery and park its new commit.\n\n",
                red.head, red.reason,
            ) });
        }
        let Some((candidate, index)) = queue.state.candidate.as_mut()
            .filter(|candidate| candidate.base == tip)
            .and_then(|candidate| candidate.position(member).map(|index| (candidate, index)))
        else {
            let note = match queue.state.candidate.as_ref() {
                Some(ahead) => format!(
                    "Landing candidate: this delivery joins the next candidate, built when {} ({}) lands or leaves the queue.\n\n",
                    ahead.head(), ahead.members.iter().map(|own| own.task.as_str()).collect::<Vec<_>>().join(", "),
                ),
                None => "Landing candidate: not built yet; the next pass builds it on the fetched target.\n\n".into(),
            };
            let sha = queue.state.candidate.as_ref().map_or(member.sha.clone(), |ahead| ahead.head().to_string());
            let _ = queue.save();
            return Err(pending(&sha, None, note));
        };
        let (head, own, reference) = (candidate.head().to_string(), candidate.commits[index].clone(), candidate.reference.clone());
        let Some(runs) = self.runs(&head) else {
            return Err(Hold { refusal: landing_receipt::no_receipt(&head, "the candidate's check runs could not be read"), note: String::new() });
        };
        candidate.unreviewed.retain(|task| task != &member.task);
        if !reviewed {
            candidate.unreviewed.push(member.task.clone());
        }
        let hold = match proof(self.policy, &runs, candidate.published_at) {
            Proof::Running { url } => Some(pending(&head, url, format!(
                "Landing candidate {head} ({reference}): the full suite is running on the exact landing tree.{}\n\n",
                if reviewed { "" } else { " Review starts when its build is green." },
            ))),
            Proof::Cancelled { url } => Some(Hold {
                // The next pass republishes the candidate once; after that the
                // rerun is owed by whoever cancelled it.
                refusal: Refusal::Ci(BranchCiState::CodePending { sha: head.clone(), url, waiting_for_rerun: candidate.republished }),
                note: format!("Landing candidate {head} ({reference}): a required job was cancelled.\n\n"),
            }),
            Proof::Red { job: Some(job), url, reason } => Some(Hold {
                refusal: Refusal::Ci(BranchCiState::Red { sha: head.clone(), url, job: Some(job) }),
                note: format!("Landing candidate {head} ({reference}) is red: {reason}. A red proof lands nothing.\n\n"),
            }),
            Proof::Red { job: None, reason, .. } => Some(Hold { refusal: landing_receipt::no_receipt(&head, reason), note: String::new() }),
            Proof::Complete if !reviewed => Some(pending(&head, None, format!(
                "Landing candidate {head} ({reference}): the suite is green; this delivery's review starts now.\n\n",
            ))),
            Proof::Complete => None,
        };
        let batch = candidate.members.len() > 1;
        let _ = queue.save();
        if let Some(hold) = hold {
            return Err(hold);
        }
        let receipt = landing_receipt::gate(self.policy, self.repo, &head, tip, Some(&runs))
            .map_err(|refusal| Hold { refusal, note: String::new() })?;
        Ok(Proven { receipt, commit: own, batch })
    }

    fn review_stands(&self, review: &Option<(String, String)>) -> bool {
        let Some((dispatch, verdict)) = review else {
            return true;
        };
        cas_store::get_verification_dispatch(self.root, dispatch)
            .is_ok_and(|dispatch| dispatch.state == cas_types::VerificationDispatchState::Resolved)
            && cas_store::get_verification_for_dispatch(self.root, dispatch).ok().flatten()
                .is_some_and(|own| &own.id == verdict && own.status == cas_types::VerificationStatus::Approved)
    }

    /// The last step before the merge, once `member` passed every other gate
    /// of its own merge: record that, and land only when every delivery in
    /// its candidate has done the same. `review` is the approval it passed
    /// on. `covers` is whether that review covers its commit behind a batch;
    /// a delivery it does not cover leaves the batch and proves alone.
    pub(super) fn confirm(
        &self, tip: &str, member: &Member, review: Option<(String, String)>, covers: Result<(), String>,
    ) -> Result<(), Hold> {
        let mut queue = self.open(member)?;
        let Some(candidate) = queue.state.candidate.as_mut()
            .filter(|candidate| candidate.base == tip && candidate.position(member).is_some())
        else {
            return Err(pending(&member.sha, None, "Landing candidate: the candidate changed during this merge; the next pass proves the new one.\n\n".into()));
        };
        let (head, reference) = (candidate.head().to_string(), candidate.reference.clone());
        if candidate.members.len() > 1 && let Err(error) = covers {
            let candidate = queue.state.candidate.take().expect("candidate in flight");
            self.retire(&candidate);
            let (alone, rest): (Vec<Member>, Vec<Member>) = candidate.members.into_iter().partition(|own| own.task == member.task);
            queue.state.singles.extend(alone);
            queue.state.waiting.splice(0..0, rest);
            let _ = queue.save();
            return Err(pending(&member.sha, None, format!(
                "Landing candidate {head}: this delivery cannot land behind its batch ({error}); it is proven alone.\n\n",
            )));
        }
        let members = candidate.members.clone();
        candidate.admitted.retain(|own| own.task != member.task
            && members.iter().any(|queued| queued.task == own.task && (self.standing)(queued))
            && self.review_stands(&own.review));
        candidate.admitted.push(Admitted { task: member.task.clone(), review });
        let owed: Vec<&str> = members.iter().map(|own| own.task.as_str())
            .filter(|task| !candidate.admitted.iter().any(|own| own.task == *task)).collect();
        let saved = queue.save();
        if !owed.is_empty() {
            return Err(pending(&head, None, format!(
                "Landing candidate {head} ({reference}) is proven for {} deliveries, which land together. This delivery passed its gates; still owed, each through its own merge: {}.\n\n",
                members.len(), owed.join(", "),
            )));
        }
        saved.map_err(|error| Hold { refusal: Refusal::Landing(crate::gates::tag("G-108", error)), note: String::new() })
    }
}

/// The GitHub repository whose check runs prove this checkout's candidates.
fn slug(repo: &Path) -> Option<String> {
    crate::github_repo::resolve_origin(repo, &crate::github_repo::gh_binary(), BRANCH_CI_LOOKUP_TIMEOUT)
        .ok().map(|origin| origin.canonical)
}

/// The receipt policy and repository of `target` at its fetched tip, when the
/// branch takes landing receipts.
fn receipt_target(repo: &Path, target: &str) -> Option<(String, Policy, Option<String>)> {
    let git = GitOperations::new(repo.to_path_buf());
    // Read the policy at the tracked tip first: a target that takes no
    // receipts costs no fetch.
    let tracked = git.resolve_commit(&format!("refs/remotes/origin/{target}"))?;
    landing_receipt::policy_for(repo, target, &tracked).ok().flatten()?;
    let tip = git.fetch_merge_target(target).ok().flatten()?;
    let policy = landing_receipt::policy_for(repo, target, &tip).ok().flatten()?;
    Some((tip, policy, slug(repo)))
}

/// `worktree_merge`, before the target lock: `member` joins its target's
/// queue, which builds its candidate when none is in flight. `Some(false)`
/// while that candidate's build is not green yet, so the review waits;
/// `None` when the target takes no receipts.
pub(super) fn stage_delivery(root: &Path, repo: &Path, target: &str, member: &Member) -> Option<bool> {
    let (tip, policy, slug) = receipt_target(repo, target)?;
    let standing = standing_in(root, repo);
    let engine = Engine { root, repo, target, policy: &policy, slug: slug.as_deref(), standing: &standing };
    if let Err(error) = engine.stage(&tip, std::slice::from_ref(member)) {
        tracing::warn!(task = %member.task, %error, "landing candidate not staged");
    }
    Some(engine.build_green(member))
}

/// A delivery admitted on its candidate's receipt, carried to the merge.
pub(super) struct Landing {
    policy: Policy,
    slug: Option<String>,
    member: Member,
    tip: String,
    pub(super) proven: Proven,
}

/// `worktree_merge`'s landing gate: [`Engine::admit`] for the queue of `target`.
pub(super) fn admit(
    root: &Path, repo: &Path, target: &str, policy: Policy, slug: Option<&str>, tip: &str, member: Member, reviewed: bool,
) -> Result<Landing, Hold> {
    let standing = standing_in(root, repo);
    let proven = Engine { root, repo, target, policy: &policy, slug, standing: &standing }.admit(tip, &member, reviewed)?;
    Ok(Landing { policy, slug: slug.map(str::to_string), member, tip: tip.to_string(), proven })
}

impl Landing {
    /// [`Engine::confirm`], immediately before the merge.
    pub(super) fn confirm(
        &self, root: &Path, repo: &Path, target: &str, review: Option<(String, String)>, covers: Result<(), String>,
    ) -> Result<(), Hold> {
        let standing = standing_in(root, repo);
        Engine { root, repo, target, policy: &self.policy, slug: self.slug.as_deref(), standing: &standing }
            .confirm(&self.tip, &self.member, review, covers)
    }
}

/// The daemon's pass: the parked deliveries `(task, branch, sha)` of `target`
/// join its queue, so a candidate starts at park and the next batch starts
/// when the previous candidate finishes.
pub fn stage_parked(root: &Path, repo: &Path, target: &str, parked: &[(String, String, String)]) -> Result<(), String> {
    let Some((tip, policy, slug)) = receipt_target(repo, target) else {
        return Ok(());
    };
    let members: Vec<Member> = parked.iter().map(|(task, branch, sha)| Member {
        task: task.clone(), branch: branch.clone(), sha: sha.clone(), parked: true,
    }).collect();
    let standing = standing_in(root, repo);
    let engine = Engine { root, repo, target, policy: &policy, slug: slug.as_deref(), standing: &standing };
    // A background poll: its GitHub reads are shared, not fresh per pass.
    standing_ci_reads(|| engine.stage(&tip, &members))
}

/// What an armed merge retry of `task` waits on when `target` takes landing
/// receipts: the candidate that holds it, whichever head that is by now.
/// Green re-enters `worktree_merge`, whose gate decides; `None` leaves other
/// targets to lane CI.
pub fn candidate_ci_status(root: &Path, repo: &Path, target: &str, task: &str, ci_sha: &str) -> Option<CiStatus> {
    let tip = GitOperations::new(repo.to_path_buf()).resolve_commit(&format!("refs/remotes/origin/{target}"))?;
    let policy = landing_receipt::policy_for(repo, target, &tip).ok().flatten()?;
    let state = read_state(&queue_path(root, repo, target));
    let holds = |members: &[Member]| members.iter().any(|member| member.task == task);
    let Some(candidate) = state.candidate.as_ref().filter(|candidate| holds(&candidate.members)) else {
        // Queued for the next candidate, which the daemon's pass builds.
        // Anything else is the gate's to explain.
        return Some(if holds(&state.waiting) || holds(&state.singles) { CiStatus::Pending } else {
            CiStatus::Green { sha: ci_sha.to_string() }
        });
    };
    let reenter = Some(CiStatus::Green { sha: candidate.head().to_string() });
    let Some(runs) = standing_ci_reads(|| landing_receipt::check_runs(repo, candidate.head(), slug(repo).as_deref())) else {
        return Some(CiStatus::Pending);
    };
    let admitted = candidate.admitted.iter().any(|own| own.task == task);
    match proof(&policy, &runs, candidate.published_at) {
        // Its review starts as soon as the build is green.
        Proof::Running { .. } if candidate.unreviewed.iter().any(|own| own == task) && landing_receipt::build_green(&policy, &runs) => reenter,
        Proof::Running { .. } => Some(CiStatus::Pending),
        // Through its own gates, and waiting for the rest of its batch.
        Proof::Complete if admitted && candidate.admitted.len() < candidate.members.len() => Some(CiStatus::Pending),
        Proof::Cancelled { .. } if candidate.republished => Some(CiStatus::Stopped(crate::factory_ci_retry::CI_CANCELLED_STOP.into())),
        Proof::Cancelled { .. } => Some(CiStatus::Pending),
        Proof::Complete | Proof::Red { .. } => reenter,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use landing_receipt::tests::{SHIPPED_POLICY, check_runs, complete, complete_except};
    use tempfile::TempDir;

    /// The repository's own regeneration step: an index of its sources.
    const REGENERATE: &str = "set -e\nmkdir -p cas-cli/src/builtins\nls *.rs > cas-cli/src/builtins/reference-history.json\n\
        git add cas-cli\ngit diff --cached --quiet || git commit -qm regenerate\n";

    fn stands(_: &Member) -> bool {
        true
    }

    /// A bare origin whose main carries the shipped policy, a clone of it and
    /// a `gh` that answers each commit's check runs from a file.
    struct Fixture {
        dir: TempDir,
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
                "#!/bin/sh\ncase \"$4\" in\n*/check-runs) sha=${{4%/check-runs}}\n\
                 cat '{}'/\"${{sha##*/}}.json\" 2>/dev/null || echo '{{\"check_runs\":[]}}' ;;\n*) exit 97 ;;\nesac\n",
                dir.path().join("checks").display(),
            ));
            env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
            let mut fixture = Self { dir, repo, policy: serde_json::from_str(SHIPPED_POLICY).unwrap(), base: String::new(), _env: env };
            let origin = fixture.dir.path().join("origin.git");
            fixture.git_in(fixture.dir.path(), &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
            fixture.git_in(fixture.dir.path(), &["init", "-q", "-b", "main", fixture.repo.to_str().unwrap()]);
            fixture.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
            fixture.git(&["config", "user.name", "Fixture"]);
            fixture.git(&["config", "user.email", "fixture@example.test"]);
            for (path, body) in [(landing_receipt::POLICY_PATH, SHIPPED_POLICY), (crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT, REGENERATE)] {
                std::fs::create_dir_all(fixture.repo.join(path).parent().unwrap()).unwrap();
                std::fs::write(fixture.repo.join(path), body).unwrap();
            }
            fixture.base = fixture.commit("base");
            fixture.git(&["push", "-q", "origin", "main"]);
            fixture.git(&["switch", "-q", "--detach"]);
            fixture
        }

        fn git_in(&self, cwd: &Path, args: &[&str]) -> String {
            let output = crate::bounded_process::Command::new("git").current_dir(cwd).args(args).output().unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        }

        fn git(&self, args: &[&str]) -> String {
            self.git_in(&self.repo, args)
        }

        /// Commit `<name>.rs` on the current HEAD.
        fn commit(&self, name: &str) -> String {
            std::fs::write(self.repo.join(format!("{name}.rs")), format!("// {name}\n")).unwrap();
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", name]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// A parked delivery `factory/<name>` of one commit on the first main.
        fn delivery(&self, name: &str) -> Member {
            self.git(&["switch", "-qc", &format!("factory/{name}"), &self.base]);
            let sha = self.commit(name);
            self.git(&["switch", "-q", "--detach"]);
            Member { task: format!("cas-{name}"), branch: format!("factory/{name}"), sha, parked: true }
        }

        /// Another writer lands `<name>.rs` on origin's main.
        fn move_main(&self, name: &str) -> String {
            self.git(&["switch", "-q", "--detach", &self.tip()]);
            let sha = self.commit(name);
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

        /// Publish the check runs GitHub holds at `sha`.
        fn checks(&self, sha: &str, runs: &[(&str, Option<&str>)]) {
            let body = serde_json::json!({"check_runs": check_runs(runs)}).to_string();
            std::fs::write(self.dir.path().join("checks").join(format!("{sha}.json")), body).unwrap();
        }

        fn engine(&self) -> Engine<'_> {
            Engine {
                root: self.dir.path(), repo: &self.repo, target: "main", policy: &self.policy,
                slug: Some("acme/cas"), standing: &stands,
            }
        }

        /// The daemon's pass over the parked `members`.
        fn stage(&self, members: &[Member]) {
            self.engine().stage(&self.tip(), members).unwrap();
        }

        fn candidate(&self) -> Candidate {
            read_state(&queue_path(self.dir.path(), &self.repo, "main")).candidate.expect("a candidate in flight")
        }

        /// `worktree_merge` of `member` with every other gate passing: stage,
        /// admit, confirm, then fast-forward main through the publication
        /// check. Returns the landed commit.
        fn merge(&self, member: &Member) -> Result<String, Hold> {
            let tip = self.tip();
            self.stage(std::slice::from_ref(member));
            let proven = self.engine().admit(&tip, member, true)?;
            self.engine().confirm(&tip, member, None, Ok(()))?;
            self.git(&["update-ref", "refs/heads/main", &tip]);
            let mut publish = |head: &str, base: &str| {
                proven.receipt.admit_landing(&self.repo, head, base)
                    .map_err(|mismatch| crate::worktree::GitError::CommandFailed(proven.receipt.explain(&mismatch)))?;
                self.git(&["push", "-q", "origin", &format!("{head}:refs/heads/main")]);
                Ok(head.to_string())
            };
            Ok(GitOperations::new(self.repo.clone())
                .land_commit_with_publication("main", &proven.receipt.head, &mut publish).unwrap().unwrap())
        }
    }

    /// The commit a held merge waits on.
    fn waits_on(hold: &Hold) -> &str {
        match &hold.refusal {
            Refusal::Ci(BranchCiState::CodePending { sha, .. }) => sha,
            other => panic!("not a pending hold: {other:?}"),
        }
    }

    /// cas-8ac3: a delivery lands only on its candidate's receipt. A green
    /// tip of its own proves nothing, and the generated output is inside the
    /// tree that was proven and landed.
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

        fixture.checks(candidate.head(), &complete());
        assert_eq!(fixture.merge(&a).unwrap(), candidate.head());
        assert_eq!(fixture.tip(), candidate.head(), "main fast-forwards to the proven commit");
        let generated = format!("{}:cas-cli/src/builtins/reference-history.json", candidate.head());
        assert_eq!(fixture.git(&["show", &generated]), "a.rs\nbase.rs");
    }

    /// cas-8ac3: the target moving under a candidate spends its proof. The
    /// candidate is rebuilt on the new target and only that receipt lands.
    #[test]
    fn moved_target_rebuilds_the_candidate() {
        let fixture = Fixture::new();
        let a = fixture.delivery("a");
        fixture.merge(&a).unwrap_err();
        let first = fixture.candidate();
        fixture.checks(first.head(), &complete());
        let moved = fixture.move_main("peer");

        let hold = fixture.merge(&a).unwrap_err();
        let rebuilt = fixture.candidate();
        assert_eq!((rebuilt.base.as_str(), waits_on(&hold)), (moved.as_str(), rebuilt.head()));
        assert_ne!(rebuilt.head(), first.head());
        assert!(!fixture.on_origin(&first.reference), "the spent candidate's ref is retired");
        assert_eq!(fixture.tip(), moved, "the first receipt lands nothing on the moved target");

        fixture.checks(rebuilt.head(), &complete());
        assert_eq!(fixture.merge(&a).unwrap(), rebuilt.head());
        assert_eq!(fixture.git(&["show", &format!("{}:cas-cli/src/builtins/reference-history.json", fixture.tip())]), "a.rs\nbase.rs\npeer.rs");
    }

    /// cas-8ac3: a red batch drops the member whose own tip is red and proves
    /// the rest once more. The culprit is refused and the rest lands on the
    /// new receipt, never on the red one.
    #[test]
    fn red_batch_reproves_without_its_culprit() {
        let fixture = Fixture::new();
        let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
        fixture.stage(&[a.clone(), b.clone()]);
        let batch = fixture.candidate();
        assert_eq!(batch.members, [a.clone(), b.clone()], "everything parked goes into one candidate");
        let red = complete_except("suite shard 2/3", Some("failure"));
        fixture.checks(batch.head(), &red);
        fixture.checks(&b.sha, &red);

        let hold = fixture.merge(&a).unwrap_err();
        let reduced = fixture.candidate();
        assert_eq!((reduced.members.as_slice(), reduced.reproof), ([a.clone()].as_slice(), true));
        assert_eq!(waits_on(&hold), reduced.head());
        let refused = fixture.merge(&b).unwrap_err();
        assert!(matches!(&refused.refusal, Refusal::Ci(BranchCiState::Red { sha, .. }) if sha == batch.head()), "{refused:?}");
        assert_eq!(fixture.tip(), fixture.base, "a red proof lands nothing");

        fixture.checks(reduced.head(), &complete());
        assert_eq!(fixture.merge(&a).unwrap(), reduced.head());
        assert_eq!(fixture.git(&["show", &format!("{}:cas-cli/src/builtins/reference-history.json", fixture.tip())]), "a.rs\nbase.rs");
    }

    /// cas-8ac3: a proven batch lands as one fast-forward, and only once
    /// every member passed its own merge gates.
    #[test]
    fn batch_lands_once_every_member_is_admitted() {
        let fixture = Fixture::new();
        let (a, b) = (fixture.delivery("a"), fixture.delivery("b"));
        fixture.stage(&[a.clone(), b.clone()]);
        let batch = fixture.candidate();
        fixture.checks(batch.head(), &complete());

        let hold = fixture.merge(&a).unwrap_err();
        assert!(waits_on(&hold) == batch.head() && hold.note.contains("still owed") && hold.note.contains(&b.task), "{hold:?}");
        assert_eq!(fixture.tip(), fixture.base, "one member's gates land nothing");
        assert_eq!(fixture.merge(&b).unwrap(), batch.head());
        assert_eq!(fixture.tip(), batch.head());
    }
}
