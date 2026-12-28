//! No review starts on a delivery whose own tests were never run (cas-311ba680).
//!
//! `scripts/ci-test-impact.py lane` names the set and the capped runner writes
//! a receipt per passing run. This only compares the two; it runs no test.
//! What cannot be known never blocks: the reviewer is told instead.

use super::*;
use crate::bounded_process::{Deadline, run_command};
use crate::factory_worker_check::{PassingTests, TestReceipt, TestTarget};

const LANE_SCRIPT: &str = "scripts/ci-test-impact.py";
const LANE_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);
const RECORD: &str = "tests.json";

/// The command that prints the set `require` holds a review for, or `None` in
/// a repository without the script, where no review is held.
pub(crate) fn lane_command(repo: &Path, commit: &str, target: &str) -> Option<String> {
    git(repo, &["cat-file", "-e", &format!("{commit}:{LANE_SCRIPT}")]).ok()
        .map(|_| format!("python3 {LANE_SCRIPT} lane --base-sha origin/{target}"))
}

/// The set the lane script prints at one commit.
#[derive(Clone, Deserialize)]
struct Lane {
    worker: Vec<Suite>,
    #[serde(default)]
    batch_packages: Vec<String>,
    batch: Option<String>,
    unrun: Vec<String>,
}

#[derive(Clone, Deserialize)]
struct Suite {
    args: Vec<String>,
    command: String,
}

impl Suite {
    /// `nextest run -p <crate> --lib|--test <harness> -E <names>`, as printed.
    fn package(&self) -> &str {
        self.args.get(3).map_or("", String::as_str)
    }

    fn harness(&self) -> Option<&str> {
        self.args.iter().position(|arg| arg == "--test").and_then(|at| self.args.get(at + 1)).map(String::as_str)
    }

    fn label(&self) -> String {
        format!("{} {}", self.package(), self.harness().unwrap_or("--lib"))
    }

    /// Every printed name ran, in one receipt or several.
    fn ran(&self, records: &[(String, Option<String>, TestReceipt)], batch_packages: &[String]) -> bool {
        fn names(filter: &str) -> impl Iterator<Item = &str> { filter.split('|').map(str::trim) }
        let expected_target = self
            .harness()
            .map_or(TestTarget::Lib, |harness| TestTarget::Test(harness.to_owned()));
        let ran: std::collections::BTreeSet<_> = records.iter()
            .filter(|(_, package, test)| test.widened.is_none()
                && test.batch_packages == batch_packages && test.workspace.is_none()
                && package.as_deref() == Some(self.package())
                && test.executed_target().as_ref() == Some(&expected_target))
            .filter_map(|(_, _, test)| test.executed_filter())
            .filter(|filter| !filter.contains('&'))
            .flat_map(names)
            .collect();
        self.args.last().is_some_and(|filter| names(filter).all(|name| ran.contains(name)))
    }
}

fn lane_at(core: &CasCore, task: &Task, repo: &Path, commit: &str, base: &str, deadline: Deadline) -> Result<Lane, String> {
    let checkout = crate::factory_review_scratch::create_candidate(&core.cas_root, repo, &task.id, commit)
        .map_err(|error| format!("no checkout of {}: {error:#}", short_sha(commit)))?;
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

/// Crates a supervisor ruled cannot be tested here: `tests not run: <crate>: <reason>`.
fn waived(core: &CasCore, task: &Task) -> HashMap<String, String> {
    crate::tools::core::task::supervisor_decisions(&core.cas_root, &task.id).iter()
        .filter_map(|note| note.trim().strip_prefix("tests not run:")?.split_once(':'))
        .map(|(package, reason)| (package.trim().to_owned(), reason.trim().to_owned()))
        .filter(|(_, reason)| !reason.is_empty())
        .collect()
}

/// What the reviewer is told about this delivery's tests, or the suites that
/// still have no passing run.
fn judge(core: &CasCore, task: &Task, repo: &Path, branch: &str, source: &str, target: &str, base: &str) -> Result<Result<serde_json::Value, Vec<Suite>>, String> {
    lane_command(repo, source, target).ok_or_else(|| format!("this repository has no {LANE_SCRIPT}"))?;
    let deadline = Deadline::after(LANE_BUDGET);
    let waived = waived(core, task);
    // A run on an earlier commit counts only from the checkout that made it.
    let checkout = crate::worktree::GitOperations::new(repo.to_path_buf()).list_worktrees().unwrap_or_default().into_iter()
        .find(|worktree| worktree.branch.as_deref() == Some(branch)).map_or_else(|| repo.to_path_buf(), |worktree| worktree.path);
    // An epic-bound delivery may merge the default branch instead of its epic.
    let mut targets = vec![target.to_owned()];
    targets.extend(crate::tools::core::task::repo_context::resolve_default_branch(repo).ok().filter(|branch| branch != target));
    let mut lanes: HashMap<String, Lane> = HashMap::new();
    let mut shortest: Option<Vec<Suite>> = None;
    for target in &targets {
        let passing = PassingTests::new(&core.cas_root, &checkout, source).with_target(target)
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
                None => lanes.entry(commit.clone()).or_insert(lane_at(core, task, repo, &commit, base, deadline)?).clone(),
            };
            let (ruled, mut missing): (Vec<_>, Vec<_>) = lane.worker.into_iter().filter(|suite| !suite.ran(passing.records(), &lane.batch_packages))
                .partition(|suite| waived.contains_key(suite.package()));
            if missing.is_empty() {
                let mut not_run = lane.unrun;
                not_run.extend(ruled.iter().map(|suite| format!("{}: {} (supervisor decision)", suite.label(), waived[suite.package()])));
                return Ok(Ok(serde_json::json!({"commit": source, "passed": passing.receipts(), "not_run": not_run})));
            }
            if let Some(batch) = lane.batch {
                for suite in &mut missing { suite.command.clear(); }
                missing[0].command = batch;
            }
            if shortest.as_ref().is_none_or(|best| missing.len() < best.len()) { shortest = Some(missing); }
        }
    }
    Ok(Err(shortest.unwrap_or_default()))
}

/// Hold a review whose delivery changes Rust until its printed test set has
/// passed on the source commit. `None` when it changes no Rust.
pub(super) fn require(core: &CasCore, task: &Task, repo: &Path, source: &str, target: &str) -> Result<Option<serde_json::Value>, McpError> {
    let started = std::time::Instant::now();
    let head = git(repo, &["rev-parse", source]).map_err(fail)?;
    let base = review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?;
    if review_paths(repo, &head, &base).is_some_and(|paths| !paths.iter().any(|path| path.ends_with(".rs"))) {
        return Ok(None);
    }
    let judged = judge(core, task, repo, source, &head, target, &base);
    let outcome = match &judged { Ok(Ok(_)) => "passed", Ok(Err(_)) => "missing", Err(_) => "unknown" };
    tracing::info!(task_id = %task.id, head, outcome, elapsed_ms = started.elapsed().as_millis() as u64, "Pre-review test receipts");
    let missing = match judged {
        Ok(Ok(tests)) => return Ok(Some(tests)),
        Err(reason) => return Ok(Some(serde_json::json!({"commit": head, "unknown": reason}))),
        Ok(Err(missing)) => missing,
    };
    // Reopens the worker's ready for this commit. The time keeps a repeated hold its own row.
    cas_store::note_delivery_reason(
        &core.cas_root, &task.id, &cas_store::DeliveryReason::held("tests_not_run"),
        Some(&format!("{head} {}", chrono::Utc::now().to_rfc3339())),
        &core.get_agent_id().unwrap_or_else(|_| "unregistered".to_string()),
    );
    let mut error = fail(format!(
        "task {}: review not started. These suites have no passing run at {}:\n{}\nThe worker runs each command once on that commit, then retry the merge. If a crate cannot be built here, the worker sends the supervisor a blocker with the build error; the supervisor's decision note `tests not run: <crate>: <reason>` lets the review start without it",
        task.id, short_sha(&head),
        missing.iter().map(|suite| if suite.command.is_empty() { format!("- {}", suite.label()) }
            else { format!("- {}: {}", suite.label(), suite.command) }).collect::<Vec<_>>().join("\n"),
    ));
    error.data = Some(serde_json::json!({
        "reason": "tests_not_run", "commit": head, "suites": missing.iter().map(Suite::label).collect::<Vec<_>>(),
    }));
    Err(error)
}

pub(super) fn record(candidate: &Candidate, tests: &serde_json::Value) -> Result<(), String> {
    std::fs::write(candidate.directory()?.join(RECORD), tests.to_string()).map_err(|error| error.to_string())
}

/// The review input [`record`] left for this candidate.
pub(super) fn recorded(candidate: &Candidate) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(candidate.directory().ok()?.join(RECORD)).ok()?).ok()
}
