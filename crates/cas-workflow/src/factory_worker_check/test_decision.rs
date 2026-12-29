//! The pre-review gate's test decision (cas-311ba680), read-only so the gate
//! and the green-delivery wake (cas-dab0755f) judge one delivery alike.
//!
//! `scripts/ci-test-impact.py lane` names the set and the capped runner writes
//! a receipt per passing run. This only compares the two; it runs no test and
//! records nothing but a lane plan the script completed.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bounded_process::{Command, Deadline, run_command};
use crate::types::{DeliveryMode, Task};

use super::{PassingTests, TestReceipt, TestTarget};

pub const LANE_SCRIPT: &str = "scripts/ci-test-impact.py";
const LANE_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);
/// Complete lane plans by repository, commit and base. Never a verdict.
const LANE_PLANS: &str = "lane-plans";

/// The command that prints the set the gate holds a review for, or `None` in
/// a repository without the script, where no review is held.
pub fn lane_command(repo: &Path, commit: &str, target: &str) -> Option<String> {
    super::git(repo, &["cat-file", "-e", &format!("{commit}:{LANE_SCRIPT}")]).ok()
        .map(|_| format!("python3 {LANE_SCRIPT} lane --base-sha origin/{target}"))
}

/// The merge or review target tip for `mode`, without fetching (cas-80a2).
/// `LocalMerge` reads only the local target ref; `PushBranch` prefers the
/// published `refs/remotes/origin/{target}` ref and falls back locally.
pub fn review_base(repo: &Path, target: &str, mode: DeliveryMode) -> Result<String, String> {
    let git = |args: &[&str]| super::git(repo, args).map_err(|error| error.to_string());
    if mode != DeliveryMode::LocalMerge
        && let Ok(remote) = git(&["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{target}^{{commit}}")])
    {
        return Ok(remote);
    }
    git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}^{{commit}}")])
        .or_else(|_| git(&["rev-parse", target]))
}

/// Decision notes a live supervisor recorded on this task, oldest first. The
/// notes tool stamps their body on the event, so a worker cannot author one.
pub fn supervisor_decisions(cas_root: &Path, task_id: &str) -> Vec<String> {
    use crate::types::{EventEntityType, EventType};
    let Ok(events) = crate::store::open_event_store(cas_root)
        .and_then(|store| Ok(store.list_for_entity(EventEntityType::Task, task_id, 10_000)?))
    else {
        return Vec::new();
    };
    let mut decisions: Vec<_> = events.into_iter()
        .filter(|event| event.event_type == EventType::TaskNoteAdded)
        .filter_map(|event| {
            let note = event.metadata.as_ref()?.get("supervisor_decision")?.as_str()?.to_string();
            Some((event.id, note))
        })
        .collect();
    decisions.sort();
    decisions.into_iter().map(|(_, note)| note).collect()
}

/// The set the lane script prints at one commit.
#[derive(Clone, Deserialize, Serialize)]
struct Lane {
    worker: Vec<Suite>,
    unrun: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Suite {
    args: Vec<String>,
    pub command: String,
}

impl Suite {
    /// `nextest run -p <crate> --lib|--test <harness> -E <names>`, as printed.
    pub fn package(&self) -> &str {
        self.args.get(3).map_or("", String::as_str)
    }

    fn harness(&self) -> Option<&str> {
        self.args.iter().position(|arg| arg == "--test").and_then(|at| self.args.get(at + 1)).map(String::as_str)
    }

    pub fn label(&self) -> String {
        format!("{} {}", self.package(), self.harness().unwrap_or("--lib"))
    }

    /// Every printed name ran, in one receipt or several.
    fn ran(&self, records: &[(String, Option<String>, TestReceipt)]) -> bool {
        fn names(filter: &str) -> impl Iterator<Item = &str> { filter.split('|').map(str::trim) }
        let expected_target = self
            .harness()
            .map_or(TestTarget::Lib, |harness| TestTarget::Test(harness.to_owned()));
        let ran: std::collections::BTreeSet<_> = records.iter()
            .filter(|(_, package, test)| test.widened.is_none()
                && package.as_deref() == Some(self.package())
                && test.executed_target().as_ref() == Some(&expected_target))
            .filter_map(|(_, _, test)| test.executed_filter())
            .filter(|filter| !filter.contains('&'))
            .flat_map(names)
            .collect();
        self.args.last().is_some_and(|filter| names(filter).all(|name| ran.contains(name)))
    }
}

/// What the gate decides about a delivery's tests.
pub enum TestDecision {
    /// The delivery changes no Rust, so no review waits on tests.
    NoRust,
    /// What the reviewer is told about this delivery's tests.
    Passed(serde_json::Value),
    /// The suites that still have no passing run.
    Missing(Vec<Suite>),
    /// What could not be known, which never holds a review.
    Unknown(String),
}

impl TestDecision {
    /// Whether the gate holds the review until more tests pass.
    pub fn holds(&self) -> bool {
        matches!(self, Self::Missing(_))
    }
}

/// The gate's decision for `head` published on `branch`, merging to
/// `target` from `base`. Reads receipts and decisions; runs no test.
pub fn decide(cas_root: &Path, task: &Task, repo: &Path, branch: &str, head: &str, target: &str, base: &str) -> TestDecision {
    let changed = super::git(repo, &["merge-base", base, head]).ok()
        .and_then(|common| crate::delivery_identity::changed_paths(repo, &common, head));
    if changed.is_some_and(|paths| !paths.iter().any(|path| path.ends_with(".rs"))) {
        return TestDecision::NoRust;
    }
    match judge(cas_root, task, repo, branch, head, target, base) {
        Ok(Ok(tests)) => TestDecision::Passed(tests),
        Ok(Err(missing)) => TestDecision::Missing(missing),
        Err(reason) => TestDecision::Unknown(reason),
    }
}

/// Crates a supervisor ruled cannot be tested here: `tests not run: <crate>: <reason>`.
fn waived(cas_root: &Path, task: &Task) -> HashMap<String, String> {
    supervisor_decisions(cas_root, &task.id).iter()
        .filter_map(|note| note.trim().strip_prefix("tests not run:")?.split_once(':'))
        .map(|(package, reason)| (package.trim().to_owned(), reason.trim().to_owned()))
        .filter(|(_, reason)| !reason.is_empty())
        .collect()
}

fn judge(cas_root: &Path, task: &Task, repo: &Path, branch: &str, source: &str, target: &str, base: &str) -> Result<Result<serde_json::Value, Vec<Suite>>, String> {
    let deadline = Deadline::after(LANE_BUDGET);
    let waived = waived(cas_root, task);
    // A run on an earlier commit counts only from the checkout that made it.
    let checkout = crate::worktree::GitOperations::new(repo.to_path_buf()).list_worktrees().unwrap_or_default().into_iter()
        .find(|worktree| worktree.branch.as_deref() == Some(branch)).map_or_else(|| repo.to_path_buf(), |worktree| worktree.path);
    // An epic-bound delivery may merge the default branch instead of its epic.
    let mut targets = vec![target.to_owned()];
    targets.extend(cas_landing::task_target::resolve_default_branch(repo).ok().filter(|branch| branch != target));
    let mut lanes: HashMap<String, Lane> = HashMap::new();
    let mut shortest: Option<Vec<Suite>> = None;
    for target in &targets {
        let passing = PassingTests::new(cas_root, &checkout, source).with_target(target)
            .with_synced(&task.deliverables.test_receipts);
        // The receipts' own carry rule decides which earlier commits still
        // count here; a clean merge of the target voids none. Their set is read
        // where they ran, since that merge can add a module to a changed crate.
        let mut commits = vec![source.to_owned()];
        for (tested, ..) in passing.records() {
            if !commits.contains(tested) { commits.push(tested.clone()); }
        }
        for commit in commits {
            let lane = match lanes.get(&commit) {
                Some(lane) => lane.clone(),
                None => {
                    let lane = lane_plan(cas_root, task, repo, &commit, target, base, deadline)?;
                    lanes.entry(commit.clone()).or_insert(lane).clone()
                }
            };
            let (ruled, missing): (Vec<_>, Vec<_>) = lane.worker.into_iter().filter(|suite| !suite.ran(passing.records()))
                .partition(|suite| waived.contains_key(suite.package()));
            if missing.is_empty() {
                let mut not_run = lane.unrun;
                not_run.extend(ruled.iter().map(|suite| format!("{}: {} (supervisor decision)", suite.label(), waived[suite.package()])));
                return Ok(Ok(serde_json::json!({"commit": source, "passed": passing.receipts(), "not_run": not_run})));
            }
            if shortest.as_ref().is_none_or(|best| missing.len() < best.len()) { shortest = Some(missing); }
        }
    }
    Ok(Err(shortest.unwrap_or_default()))
}

/// The set the lane script printed for `commit` against `base`: a complete
/// earlier run of the script on identical inputs, or a new run, kept only
/// when it finished cleanly.
fn lane_plan(cas_root: &Path, task: &Task, repo: &Path, commit: &str, target: &str, base: &str, deadline: Deadline) -> Result<Lane, String> {
    let inputs = serde_json::json!({"repo": repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf()), "commit": commit, "base": base});
    let path = cas_root.join(LANE_PLANS).join(format!("{:x}.json", Sha256::digest(inputs.to_string())));
    if let Some(lane) = std::fs::read(&path).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(|plan| plan["inputs"] == inputs)
        .and_then(|mut plan| serde_json::from_value::<Lane>(plan["lane"].take()).ok())
    {
        return Ok(lane);
    }
    lane_command(repo, commit, target).ok_or_else(|| format!("this repository has no {LANE_SCRIPT}"))?;
    let lane = lane_at(cas_root, task, repo, commit, base, deadline)?;
    let plan = serde_json::json!({"inputs": inputs, "lane": lane});
    if let Err(error) = std::fs::create_dir_all(cas_root.join(LANE_PLANS)).map_err(anyhow::Error::from)
        .and_then(|()| crate::fs_stamp::atomic_write(&path, &plan.to_string())) {
        tracing::warn!(%error, path = %path.display(), "lane plan not kept");
    }
    Ok(lane)
}

fn lane_at(cas_root: &Path, task: &Task, repo: &Path, commit: &str, base: &str, deadline: Deadline) -> Result<Lane, String> {
    let checkout = crate::factory_review_scratch::create_candidate(cas_root, repo, &task.id, commit)
        .map_err(|error| format!("no checkout of {}: {error:#}", &commit[..commit.len().min(12)]))?;
    let out = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    let output = run_command(
        Command::new("python3").args([LANE_SCRIPT, "lane", "--base-sha", base, "--out"]).arg(out.path())
            .current_dir(&checkout.path).env("PYTHONDONTWRITEBYTECODE", "1")
            .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_COMMON_DIR").env_remove("GIT_INDEX_FILE"),
        deadline, LANE_BUDGET,
    ).map_err(|error| format!("{LANE_SCRIPT} did not finish: {error:?}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{LANE_SCRIPT} failed: {}", stderr.trim().lines().last().unwrap_or("no output")));
    }
    let mut receipt: serde_json::Value = std::fs::read(out.path()).map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))?;
    serde_json::from_value(receipt["split"].take()).map_err(|error| format!("{LANE_SCRIPT} output: {error}"))
}
