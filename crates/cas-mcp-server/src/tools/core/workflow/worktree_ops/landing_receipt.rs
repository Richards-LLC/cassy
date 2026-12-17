//! CI v2 phase 1 (cas-46b9): the one answer to "may this delivery land?" on a
//! branch whose tree carries [`POLICY_PATH`].
//!
//! Landing needs a candidate receipt: one GitHub Actions run at the delivery
//! tip in which every required job succeeded at full scope, the base that tip
//! was proven on, the ordered delivery commits and the proven tree. The merge
//! lands only when the target still sits on that base and the landing head
//! carries that exact tree. Docs-only deliveries use the CI classifier over
//! the whole base..tip diff and require the classifier and docs jobs instead.
//! A lint-only green for code, a cancelled or missing required
//! shard, a missing receipt, a moved base or a different tree all refuse.
//! Optional jobs are never read, so a cancelled optional job cannot refuse
//! (cas-f0b3). Projects without the policy file keep lane-CI admission.

use super::*;

/// The in-repository policy that opts a target branch into receipt landing.
pub(super) const POLICY_PATH: &str = ".github/landing-receipt.json";
const CLASSIFICATION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub(super) version: u32,
    /// Target branches that land only on a receipt.
    pub(super) branches: Vec<String>,
    /// The workflow whose run is the receipt; named in every receipt.
    pub(super) workflow: String,
    /// Job names, with any `<caller job> / ` prefix removed. A trailing `*`
    /// matches a job family; `k/M` members must all be present.
    pub(super) required_jobs: Vec<String>,
    #[serde(default)]
    pub(super) docs_only_jobs: Vec<String>,
    #[serde(default)]
    pub(super) docs_script_jobs: Vec<String>,
}

/// The policy at `tip` (the target's tip) when it governs branch `target`. A
/// policy that is present but unreadable refuses rather than silently admitting.
pub(super) fn policy_for(cwd: &Path, target: &str, tip: &str) -> Result<Option<Policy>, String> {
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    let spec = format!("{tip}:{POLICY_PATH}");
    if ci_git(cwd, &["cat-file", "-e", &spec], deadline).is_err() {
        return Ok(None);
    }
    let raw = ci_git(cwd, &["show", &spec], deadline)?;
    let policy: Policy = serde_json::from_slice(&raw)
        .map_err(|error| format!("{POLICY_PATH} on {target} is unreadable: {error}"))?;
    if policy.version != 1 || policy.required_jobs.is_empty() {
        return Err(format!("{POLICY_PATH} on {target} needs version 1 and at least one required job"));
    }
    Ok(policy.branches.iter().any(|branch| branch == target).then_some(policy))
}

/// A complete candidate receipt for one delivery tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Receipt {
    pub(super) workflow: String,
    pub(super) run: String,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) deliveries: Vec<String>,
    pub(super) tree: String,
    pub(super) scope: &'static str,
    pub(super) jobs: Vec<String>,
}

/// Why a delivery may not land. `Ci` keeps the lane-CI plumbing (pending
/// arms the green retry; red names the job); `Landing` is a receipt refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    Ci(BranchCiState),
    Landing(String),
}

/// The required jobs of one run, judged together.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Jobs {
    Complete { run: String, jobs: Vec<String> },
    Pending { url: Option<String> },
    Red { job: String, url: Option<String> },
    Cancelled { job: String, url: Option<String> },
    /// A required job was skipped: a lint-only or docs-only run.
    Skipped { job: String },
    /// A `*` family ran only some of its `k/M` members.
    Partial { family: String, ran: usize, total: Option<u32> },
    /// A required job never ran in this run.
    Absent { job: String },
    /// No check run exists at the commit.
    NoRuns,
}

/// Why a receipt does not cover the landing commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Mismatch {
    /// The target moved off the proven base; `now` is its tip.
    BaseMoved { now: String },
    /// The landing commit carries `tree`, or does not contain the delivery.
    TreeDiffers { tree: String, contains: bool },
    /// Git could not read the landing commit.
    Unreadable(String),
}

fn text<'a>(run: &'a serde_json::Value, field: &str) -> Option<&'a str> {
    run.get(field).and_then(serde_json::Value::as_str)
}

/// `Full lane / Fast Validation` and `Fast Validation` are the same job.
fn job_name(name: &str) -> &str {
    name.rsplit(" / ").next().unwrap_or(name)
}

fn matches(pattern: &str, job: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => job.starts_with(prefix),
        None => job == pattern,
    }
}

/// `(k, M)` from a matrix member named `... k/M`.
fn member(job: &str) -> Option<(u32, u32)> {
    let (k, total) = job.rsplit(' ').next()?.split_once('/')?;
    Some((k.parse().ok()?, total.parse().ok()?))
}

fn run_url(run: &serde_json::Value) -> Option<String> {
    let url = text(run, "html_url")?;
    Some(url.split("/job/").next().unwrap_or(url).to_string())
}

/// Red outranks pending, pending outranks a cancellation, which outranks absence.
fn rank(jobs: &Jobs) -> u8 {
    match jobs {
        Jobs::Red { .. } => 0,
        Jobs::Pending { .. } => 1,
        Jobs::Cancelled { .. } => 2,
        Jobs::Skipped { .. } | Jobs::Partial { .. } | Jobs::Absent { .. } | Jobs::NoRuns => 3,
        Jobs::Complete { .. } => 4,
    }
}

fn judge_suite(policy: &Policy, runs: &[&serde_json::Value], docs_scripts: Option<bool>) -> Jobs {
    let id = |run: &serde_json::Value| run.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let url = runs.iter().find_map(|run| run_url(run));
    let mut passed = Vec::new();
    let mut verdicts = Vec::new();
    let mut patterns = if docs_scripts.is_some() { policy.docs_only_jobs.clone() } else { policy.required_jobs.clone() };
    if docs_scripts.is_some() {
        for pattern in policy.required_jobs.iter().chain(&policy.docs_script_jobs) {
            if !patterns.contains(pattern) { patterns.push(pattern.clone()); }
        }
    }
    for pattern in &patterns {
        // The latest attempt of each job in the family decides.
        let mut latest: Vec<&serde_json::Value> = Vec::new();
        for &run in runs {
            let Some(job) = text(run, "name").map(job_name).filter(|job| matches(pattern, job)) else { continue };
            match latest.iter_mut().find(|seen| text(seen, "name").map(job_name) == Some(job)) {
                Some(seen) if id(seen) >= id(run) => {}
                Some(seen) => *seen = run,
                None => latest.push(run),
            }
        }
        if docs_scripts.is_some()
            && !policy.docs_only_jobs.contains(pattern)
            && !(docs_scripts == Some(true) && policy.docs_script_jobs.contains(pattern))
            && latest.iter().all(|run| text(run, "conclusion") == Some("skipped"))
        {
            continue;
        }
        if latest.is_empty() {
            verdicts.push(Jobs::Absent { job: pattern.clone() });
            continue;
        }
        if pattern.ends_with('*') {
            let members: Vec<(u32, u32)> = latest.iter().filter_map(|run| text(run, "name").map(job_name).and_then(member)).collect();
            let total = members.first().map(|(_, total)| *total);
            let full = total.is_some_and(|total| {
                members.len() == latest.len()
                    && members.iter().all(|(_, other)| *other == total)
                    && (1..=total).all(|k| members.iter().any(|(own, _)| *own == k))
            });
            if !full {
                verdicts.push(Jobs::Partial { family: pattern.clone(), ran: latest.len(), total });
                continue;
            }
        }
        for run in latest {
            let job = text(run, "name").map(job_name).unwrap_or(pattern.as_str()).to_string();
            let url = run_url(run);
            verdicts.push(match text(run, "conclusion") {
                _ if text(run, "status").is_some_and(|status| status != "completed") => Jobs::Pending { url },
                Some("success") => { passed.push(job); continue; }
                Some("cancelled") => Jobs::Cancelled { job, url },
                Some("skipped" | "neutral") => Jobs::Skipped { job },
                None => Jobs::Pending { url },
                Some(_) => Jobs::Red { job, url },
            });
        }
    }
    verdicts.into_iter().min_by_key(rank).unwrap_or(Jobs::Complete {
        run: url.unwrap_or_else(|| "run URL unavailable".to_string()),
        jobs: passed,
    })
}

/// Judge every workflow run (check suite) at one commit. A complete run is the
/// receipt unless a newer run at the same commit went red. Without one, the
/// most actionable verdict refuses, the newest run first on a tie.
fn judge(policy: &Policy, runs: &[serde_json::Value], docs_scripts: Option<bool>) -> Jobs {
    let suite = |run: &serde_json::Value| run.pointer("/check_suite/id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let mut suites: Vec<u64> = runs.iter().map(suite).collect();
    suites.sort_unstable();
    suites.dedup();
    let judged: Vec<Jobs> = suites.iter().rev()
        .map(|id| judge_suite(policy, &runs.iter().filter(|run| suite(run) == *id).collect::<Vec<_>>(), docs_scripts))
        .collect();
    for (index, jobs) in judged.iter().enumerate() {
        if matches!(jobs, Jobs::Complete { .. }) {
            return judged[..index].iter().find(|newer| matches!(newer, Jobs::Red { .. })).unwrap_or(jobs).clone();
        }
    }
    judged.into_iter().min_by_key(rank).unwrap_or(Jobs::NoRuns)
}

fn git_line(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    Ok(String::from_utf8_lossy(&ci_git(cwd, args, deadline)?).trim().to_string())
}

fn no_receipt(tip: &str, reason: impl std::fmt::Display) -> Refusal {
    Refusal::Ci(BranchCiState::UnvalidatedCode {
        sha: tip.to_string(),
        reason: format!("no landing receipt: {reason}"),
    })
}

fn docs_only(cwd: &Path, base: &str, tip: &str) -> Option<bool> {
    let classify = || -> Result<Option<bool>, String> {
        let scripts = tempfile::tempdir().map_err(|error| error.to_string())?;
        let deadline = crate::bounded_process::Deadline::after(CLASSIFICATION_TIMEOUT);
        for file in ["scripts/classify-ci-diff.sh", "scripts/ci_rust_inputs.py", "scripts/classify-web-inputs.py",
            "scripts/ci-script-tests-for-diff.py", "cas-cli/Makefile"] {
            let content = ci_git(cwd, &["show", &format!("{base}:{file}")], deadline)?;
            let path = scripts.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).map_err(|error| error.to_string())?;
            std::fs::write(path, content).map_err(|error| error.to_string())?;
        }
        let mut command = Command::new("bash");
        command.current_dir(cwd).arg(scripts.path().join("scripts/classify-ci-diff.sh")).args([base, tip]);
        let output = crate::bounded_process::run_command(&mut command, deadline, CLASSIFICATION_TIMEOUT)
            .map_err(|error| format!("CI diff classifier failed: {error:?}"))?;
        if !output.status.success() || output.stdout != b"docs-only\n" { return Ok(None); }
        let mut command = Command::new("python3");
        command.current_dir(cwd).arg(scripts.path().join("scripts/classify-web-inputs.py")).args([base, tip, "--dist-policy"]);
        let output = crate::bounded_process::run_command(&mut command, deadline, CLASSIFICATION_TIMEOUT)
            .map_err(|error| format!("CI web classifier failed: {error:?}"))?;
        if !output.status.success() || output.stdout != b"false false\n" { return Ok(None); }
        let mut command = Command::new("python3");
        command.current_dir(cwd).args(["-B", "-c", r#"
from pathlib import Path
import runpy, subprocess, sys
selector = runpy.run_path(sys.argv[1])
changed = subprocess.check_output(['git', 'diff', '--name-only', '--no-renames', sys.argv[2], sys.argv[3]], text=True).splitlines()
selected = selector['select'](selector['tier_commands'](Path(sys.argv[1]).parent.parent), changed)
print(str(selector['requirements'](selected)['needed']).lower())
"#]).arg(scripts.path().join("scripts/ci-script-tests-for-diff.py")).args([base, tip]);
        let output = crate::bounded_process::run_command(&mut command, deadline, CLASSIFICATION_TIMEOUT)
            .map_err(|error| format!("CI script selector failed: {error:?}"))?;
        Ok(match (output.status.success(), output.stdout.as_slice()) {
            (true, b"true\n") => Some(true),
            (true, b"false\n") => Some(false),
            _ => None,
        })
    };
    classify().unwrap_or(None)
}

/// The receipt for the delivery at `source` (a branch or commit), read from
/// its tip's check runs on `repo` (`None` when the repository is unresolved).
/// `target` is the target tip the merge lands on: the origin tip it fetched,
/// never a stale local ref, or publication would see the base move.
pub(super) fn admit(
    policy: &Policy,
    cwd: &Path,
    source: &str,
    target: &str,
    repo: Option<&str>,
) -> Result<Receipt, Refusal> {
    let tip = git_line(cwd, &["rev-parse", "--verify", &format!("{source}^{{commit}}")])
        .map_err(|reason| no_receipt(source, reason))?;
    let runs = repo.and_then(|repo| {
        let output = fetch_branch_ci(&tip, cwd, repo, &crate::github_repo::gh_binary());
        let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok().filter(|_| output.success)?;
        parsed.get("check_runs")?.as_array().cloned()
    });
    gate(policy, cwd, &tip, target, runs.as_deref())
}

/// Build the receipt for `tip` from its check runs (`None` when GitHub could
/// not be read) and check that `target` still sits on the receipt's base.
fn gate(
    policy: &Policy,
    cwd: &Path,
    tip: &str,
    target: &str,
    runs: Option<&[serde_json::Value]>,
) -> Result<Receipt, Refusal> {
    let Some(runs) = runs else {
        return Err(no_receipt(tip, "the tip's check runs could not be read"));
    };
    let target_tip = git_line(cwd, &["rev-parse", "--verify", &format!("{target}^{{commit}}")]).map_err(Refusal::Landing)?;
    let base = git_line(cwd, &["merge-base", tip, &target_tip]).map_err(Refusal::Landing)?;
    let docs_scripts = if policy.docs_only_jobs.is_empty() { None } else { docs_only(cwd, &base, tip) };
    let docs_scripts = docs_scripts.filter(|needed| !*needed || !policy.docs_script_jobs.is_empty());
    let (run, jobs) = match judge(policy, runs, docs_scripts) {
        Jobs::Complete { run, jobs } => (run, jobs),
        Jobs::Pending { url } => return Err(Refusal::Ci(BranchCiState::CodePending { sha: tip.to_string(), url, waiting_for_rerun: false })),
        Jobs::Red { job, url } => return Err(Refusal::Ci(BranchCiState::Red { sha: tip.to_string(), url, job: Some(job) })),
        // Pending, not refused outright: the armed retry reruns the job or
        // republishes candidate CI, then lands on the new complete suite.
        Jobs::Cancelled { job, url } => {
            tracing::info!(%tip, %job, "required landing job cancelled; waiting for its rerun");
            return Err(Refusal::Ci(BranchCiState::CodePending { sha: tip.to_string(), url, waiting_for_rerun: true }));
        }
        Jobs::Skipped { job } => return Err(no_receipt(tip, format!(
            "required job `{job}` was skipped (a lint-only or docs-only run proves no code)",
        ))),
        Jobs::Partial { family, ran, total } => return Err(no_receipt(tip, format!(
            "required job family `{family}` is not full scope ({ran} of {} members ran)",
            total.map_or_else(|| "?".to_string(), |total| total.to_string()),
        ))),
        Jobs::Absent { job } => return Err(no_receipt(tip, format!("required job `{job}` never ran"))),
        Jobs::NoRuns => return Err(no_receipt(tip, "no check runs exist at this commit")),
    };
    let deliveries = git_line(cwd, &["rev-list", "--reverse", &format!("{base}..{tip}")]).map_err(Refusal::Landing)?
        .lines().map(str::to_string).collect();
    let receipt = Receipt {
        workflow: policy.workflow.clone(),
        run,
        head: tip.to_string(),
        tree: git_line(cwd, &["rev-parse", &format!("{tip}^{{tree}}")]).map_err(Refusal::Landing)?,
        base,
        deliveries,
        scope: if docs_scripts.is_some() { "docs-only" } else { "full" },
        jobs,
    };
    receipt.admit_base(&target_tip).map_err(|mismatch| Refusal::Landing(receipt.explain(&mismatch)))?;
    Ok(receipt)
}

impl Receipt {
    fn admit_base(&self, base: &str) -> Result<(), Mismatch> {
        if base == self.base {
            return Ok(());
        }
        Err(Mismatch::BaseMoved { now: base.to_string() })
    }

    /// The last check before publication: the landing commit must sit on the
    /// receipt's base, contain the delivery and carry the proven tree.
    pub(super) fn admit_landing(&self, cwd: &Path, head: &str, base: &str) -> Result<(), Mismatch> {
        self.admit_base(base)?;
        let tree = git_line(cwd, &["rev-parse", &format!("{head}^{{tree}}")]).map_err(Mismatch::Unreadable)?;
        let contains = git_line(cwd, &["merge-base", "--is-ancestor", &self.head, head]).is_ok();
        if tree == self.tree && contains {
            return Ok(());
        }
        Err(Mismatch::TreeDiffers { tree, contains })
    }

    /// The G-108 refusal for a landing this receipt does not cover.
    pub(super) fn explain(&self, mismatch: &Mismatch) -> String {
        let proof = format!(
            "its {} receipt ({}) proved tree {} for {} ({} delivery commit(s) on base {})",
            self.workflow, self.run, self.tree, self.head, self.deliveries.len(), self.base,
        );
        crate::gates::tag("G-108", match mismatch {
            Mismatch::BaseMoved { now } => format!(
                "LANDING BASE MOVED: refusing to land {}: {proof}, but the target is now at {now}. Catch the delivery up with the target and prove the new tree with full CI (or a factory/candidate/** push). Nothing was landed.",
                self.head,
            ),
            Mismatch::TreeDiffers { tree, contains } => format!(
                "LANDING TREE DIFFERS: refusing to land {}: the landing commit carries tree {tree}{}, but {proof}. Prove the landing tree before it lands. Nothing was landed.",
                self.head, if *contains { "" } else { " and does not contain the delivery" },
            ),
            Mismatch::Unreadable(reason) => format!(
                "LANDING RECEIPT UNCHECKED: refusing to land {}: the landing commit could not be read ({reason}); {proof}. Nothing was landed.",
                self.head,
            ),
        })
    }

    /// The admission line a merge receipt reports.
    pub(super) fn describe(&self) -> String {
        format!(
            "Landing receipt: {} run {} proved tree {} ({} scope, {} required jobs) for {} delivery commit(s) on base {}.\n\n",
            self.workflow, self.run, self.tree, self.scope, self.jobs.len(), self.deliveries.len(), self.base,
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The shipped policy, so these tests pin what cas-src main enforces.
    const SHIPPED_POLICY: &str = include_str!("../../../../../../../.github/landing-receipt.json");

    struct Fixture {
        repo: TempDir,
        tip: String,
        _env: crate::test_env_guard::TestEnvGuard,
    }

    impl Fixture {
        /// main carries the shipped policy; factory/fixture adds one code commit.
        fn new() -> Self {
            Self::with_delivery("delivery.rs")
        }

        fn with_delivery(file: &str) -> Self {
            let repo = TempDir::new().unwrap();
            let fixture = Self { repo, tip: String::new(), _env: crate::test_env_guard::TestEnvGuard::new() };
            fixture.git(&["init", "-q", "-b", "main"]);
            std::fs::create_dir_all(fixture.path().join(".github")).unwrap();
            std::fs::write(fixture.path().join(POLICY_PATH), SHIPPED_POLICY).unwrap();
            std::fs::create_dir_all(fixture.path().join("scripts")).unwrap();
            for (file, content) in [
                ("classify-ci-diff.sh", include_str!("../../../../../../../scripts/classify-ci-diff.sh")),
                ("ci_rust_inputs.py", include_str!("../../../../../../../scripts/ci_rust_inputs.py")),
                ("classify-web-inputs.py", include_str!("../../../../../../../scripts/classify-web-inputs.py")),
                ("ci-script-tests-for-diff.py", include_str!("../../../../../../../scripts/ci-script-tests-for-diff.py")),
            ] {
                std::fs::write(fixture.path().join("scripts").join(file), content).unwrap();
            }
            std::fs::create_dir_all(fixture.path().join("cas-cli")).unwrap();
            std::fs::write(fixture.path().join("cas-cli/Cargo.toml"), include_str!("../../../../../../../cas-cli/Cargo.toml")).unwrap();
            std::fs::write(fixture.path().join("cas-cli/Makefile"), include_str!("../../../../../../../cas-cli/Makefile")).unwrap();
            fixture.commit("base", "base.rs");
            fixture.git(&["switch", "-qc", "factory/fixture"]);
            let tip = fixture.commit("delivery", file);
            fixture.git(&["switch", "-q", "main"]);
            let gh = fixture.path().join(".git/gh-fixture");
            crate::test_paths::warm_stub(&gh, &format!(
                "#!/bin/sh\ncase \"$4\" in\n*/check-runs) cat '{}' ;;\n*) exit 97 ;;\nesac\n",
                fixture.path().join(".git/checks.json").display(),
            ));
            let mut fixture = Fixture { tip, ..fixture };
            fixture._env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
            fixture
        }

        fn path(&self) -> &Path {
            self.repo.path()
        }

        fn git(&self, args: &[&str]) -> String {
            let output = crate::bounded_process::Command::new("git")
                .current_dir(self.path())
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        }

        fn commit(&self, message: &str, file: &str) -> String {
            std::fs::create_dir_all(self.path().join(file).parent().unwrap()).unwrap();
            std::fs::write(self.path().join(file), format!("// {message}\n")).unwrap();
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", message]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// Publish the tip's check runs for the `gh` stub.
        fn checks(&self, runs: &[(&str, Option<&str>)]) {
            let body = serde_json::json!({"check_runs": check_runs(runs)}).to_string();
            std::fs::write(self.path().join(".git/checks.json"), body).unwrap();
        }

        fn admit(&self) -> Result<Receipt, Refusal> {
            self.admit_onto("main")
        }

        /// Admit factory/fixture onto the target tip `target`.
        fn admit_onto(&self, target: &str) -> Result<Receipt, Refusal> {
            let policy = policy_for(self.path(), "main", target).unwrap().expect("main is a receipt branch");
            admit(&policy, self.path(), "factory/fixture", target, Some("acme/cas"))
        }

        /// worktree_merge's admission refuses the delivery.
        fn refused(&self) -> bool {
            match self.admit() {
                Ok(_) => false,
                Err(Refusal::Ci(state)) => admit_branch_ci(&state).is_err(),
                Err(Refusal::Landing(_)) => true,
            }
        }
    }

    /// The workflow run every fixture check belongs to.
    const RUN: &str = "https://github.com/acme/cas/actions/runs/700";

    /// GitHub check runs: `(name, conclusion)`, `None` while running.
    fn check_runs(runs: &[(&str, Option<&str>)]) -> Vec<serde_json::Value> {
        runs.iter().enumerate().map(|(id, (name, conclusion))| serde_json::json!({
            "id": id + 1, "name": name, "check_suite": {"id": 7},
            "status": if conclusion.is_some() { "completed" } else { "in_progress" },
            "conclusion": conclusion,
            "html_url": format!("{RUN}/job/{}", id + 1),
        })).collect()
    }

    /// A full lane run: required fan-in, archive build and shards 1..3 green.
    /// The optional heavy-slot archive was cancelled (cas-f0b3) and is ignored.
    fn complete() -> Vec<(&'static str, Option<&'static str>)> {
        vec![
            ("Docs Lint", Some("success")),
            ("Full lane / Fast Validation — suite archive build (heavy slot)", Some("cancelled")),
            ("Full lane / Fast Validation — suite archive build", Some("success")),
            ("Full lane / Fast Validation — suite shard 1/3", Some("success")),
            ("Full lane / Fast Validation — suite shard 2/3", Some("success")),
            ("Full lane / Fast Validation — suite shard 3/3", Some("success")),
            ("Full lane / Fast Validation", Some("success")),
        ]
    }

    /// A full run whose job ending in `job` concluded `conclusion` instead.
    fn complete_except(job: &str, conclusion: Option<&'static str>) -> Vec<(&'static str, Option<&'static str>)> {
        complete().into_iter().map(|(name, own)| (name, if name.ends_with(job) { conclusion } else { own })).collect()
    }

    /// The classifier intentionally omitted the archive and shard jobs.
    fn docs_complete() -> Vec<(&'static str, Option<&'static str>)> {
        vec![
            ("Full lane / Classify CI diff", Some("success")),
            ("Full lane / Docs Lint", Some("success")),
            ("Full lane / Fast Validation", Some("skipped")),
        ]
    }

    #[test]
    fn docs_only_receipt_lands_its_proven_tree() {
        let fixture = Fixture::with_delivery("release.md");
        // Both docs requirements must succeed in the same workflow run.
        for job in ["Classify CI diff", "Docs Lint"] {
            for conclusion in [None, Some("failure"), Some("cancelled"), Some("skipped")] {
                fixture.checks(&docs_complete().into_iter().map(|(name, own)| {
                    (name, if name.ends_with(job) { conclusion } else { own })
                }).collect::<Vec<_>>());
                assert!(fixture.refused(), "{job}: {conclusion:?}");
            }
            fixture.checks(&docs_complete().into_iter().filter(|(name, _)| !name.ends_with(job)).collect::<Vec<_>>());
            assert!(fixture.refused(), "missing {job}");
        }
        for job in ["Fast Validation", "Scoped Validation (fast)", "Fast Validation — suite archive build"] {
            for conclusion in [None, Some("failure")] {
                let mut runs = docs_complete().into_iter().filter(|(name, _)| !name.ends_with(job)).collect::<Vec<_>>();
                runs.push((job, conclusion));
                fixture.checks(&runs);
                assert!(fixture.refused(), "{job}: {conclusion:?}");
            }
        }
        fixture.checks(&docs_complete());
        let receipt = fixture.admit().expect("canonical docs-only delivery admits skipped code jobs");
        let base = fixture.git(&["rev-parse", "main"]);
        assert_eq!((receipt.head.as_str(), receipt.base.as_str(), receipt.scope), (fixture.tip.as_str(), base.as_str(), "docs-only"));
        assert_eq!(receipt.deliveries, vec![fixture.tip.clone()]);
        assert_eq!(receipt.jobs, ["Classify CI diff", "Docs Lint"]);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land docs", "factory/fixture"]);
        let head = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &head, &base), Ok(()));
    }

    /// cas-a9bd: docs at the tip do not erase earlier code in the delivery.
    #[test]
    fn code_delivery_with_docs_only_tip_refuses_docs_receipt() {
        let fixture = Fixture::new();
        fixture.git(&["switch", "-q", "factory/fixture"]);
        fixture.commit("docs tip", "release.md");
        fixture.git(&["switch", "-q", "main"]);
        fixture.checks(&docs_complete());
        assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::UnvalidatedCode { .. }))));
    }

    #[test]
    fn docs_only_receipt_refuses_moved_base() {
        let fixture = Fixture::with_delivery("release.md");
        fixture.checks(&docs_complete());
        let receipt = fixture.admit().expect("docs receipt before target moved");
        let moved = fixture.commit("concurrent docs", "other.md");
        let refusal = fixture.admit().expect_err("docs-only target moved");
        assert!(matches!(&refusal, Refusal::Landing(message)
            if message.contains(&moved) && crate::gates::codes_in(message) == ["G-108"]), "{refusal:?}");
        assert_eq!(receipt.admit_landing(fixture.path(), &moved, &moved), Err(Mismatch::BaseMoved { now: moved }));
    }

    #[test]
    fn markdown_web_inputs_keep_full_receipt_admission() {
        let fixture = Fixture::with_delivery("hub-web/fixtures/assertion.md");
        fixture.checks(&complete_except("Docs Lint", Some("skipped")));
        let receipt = fixture.admit().expect("web input keeps full validation");
        assert_eq!(receipt.scope, "full");
        fixture.checks(&docs_complete());
        assert!(fixture.refused());
    }

    #[test]
    fn docs_script_inputs_require_selected_validation_in_the_same_run() {
        let fixture = Fixture::with_delivery("DESIGN.md");
        let green = vec![
            ("Full lane / Classify CI diff", Some("success")),
            ("Full lane / Docs Lint", Some("success")),
            ("Full lane / Scoped Validation (fast)", Some("success")),
            ("Full lane / Fast Validation", Some("success")),
        ];
        for job in ["Scoped Validation (fast)", "Fast Validation"] {
            for conclusion in [None, Some("failure"), Some("cancelled"), Some("skipped"), Some("neutral")] {
                fixture.checks(&green.iter().map(|&(name, own)| {
                    (name, if name.ends_with(job) { conclusion } else { own })
                }).collect::<Vec<_>>());
                assert!(fixture.refused(), "{job}: {conclusion:?}");
            }
            fixture.checks(&green.iter().copied().filter(|(name, _)| !name.ends_with(job)).collect::<Vec<_>>());
            assert!(fixture.refused(), "missing {job}");
        }
        let mut split = check_runs(&green);
        split[2]["check_suite"]["id"] = serde_json::json!(8);
        std::fs::write(fixture.path().join(".git/checks.json"), serde_json::json!({"check_runs": split}).to_string()).unwrap();
        assert!(fixture.refused());
        fixture.checks(&green);
        let receipt = fixture.admit().expect("selected script jobs passed");
        assert_eq!(receipt.scope, "docs-only");
        assert_eq!(receipt.jobs.len(), 4);
    }

    /// cas-46b9: a complete receipt lands; the publish check accepts exactly
    /// the proven tree on the proven base.
    #[test]
    fn complete_receipt_lands_its_proven_tree() {
        let fixture = Fixture::new();
        fixture.checks(&complete());
        assert!(!fixture.refused());
        let receipt = fixture.admit().expect("complete receipt");
        let base = fixture.git(&["rev-parse", "main"]);
        assert_eq!((receipt.head.as_str(), receipt.base.as_str(), receipt.scope), (fixture.tip.as_str(), base.as_str(), "full"));
        assert_eq!(receipt.deliveries, vec![fixture.tip.clone()]);
        assert_eq!(receipt.jobs.len(), 5, "{:?}", receipt.jobs);
        assert_eq!(receipt.run, RUN);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land", "factory/fixture"]);
        let head = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &head, &base), Ok(()));
        fixture.git(&["branch", "epic/other", "main"]);
        assert_eq!(policy_for(fixture.path(), "epic/other", "epic/other"), Ok(None), "other targets keep lane-CI admission");
    }

    /// cas-46b9: every incomplete receipt refuses landing, each for its own cause.
    #[test]
    fn incomplete_receipts_refuse_landing() {
        let fixture = Fixture::new();
        let policy = policy_for(fixture.path(), "main", "main").unwrap().unwrap();
        let shard = |k: u32| format!("Fast Validation — suite shard {k}/3");
        let url = Some(RUN.to_string());
        let cases = vec![
            // A lint-only green: the code jobs were skipped.
            (vec![("Docs Lint", Some("success")), ("Full lane / Fast Validation", Some("skipped"))],
             Jobs::Skipped { job: "Fast Validation".into() }),
            (complete_except("shard 2/3", Some("cancelled")), Jobs::Cancelled { job: shard(2), url: url.clone() }),
            (complete().into_iter().filter(|(name, _)| !name.ends_with("shard 3/3")).collect(),
             Jobs::Partial { family: "Fast Validation — suite shard *".into(), ran: 2, total: Some(3) }),
            // No receipt at all.
            (Vec::new(), Jobs::NoRuns),
            (complete_except("shard 1/3", Some("failure")), Jobs::Red { job: shard(1), url: url.clone() }),
            (complete_except("shard 1/3", None), Jobs::Pending { url }),
        ];
        for (runs, verdict) in cases {
            assert_eq!(judge(&policy, &check_runs(&runs), None), verdict);
            fixture.checks(&runs);
            assert!(fixture.refused(), "{verdict:?}");
            if let Jobs::Cancelled { .. } = verdict {
                // Pending arms the automatic retry, which recovers the run.
                assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::CodePending { waiting_for_rerun: true, .. }))));
            }
        }
        assert!(matches!(
            admit(&policy, fixture.path(), "factory/fixture", "main", None),
            Err(Refusal::Ci(BranchCiState::UnvalidatedCode { sha, .. })) if sha == fixture.tip
        ));
    }

    /// cas-46b9: a receipt proves one tree on one base. A moved target or a
    /// landing commit with any other tree refuses.
    #[test]
    fn moved_base_or_different_tree_refuses_landing() {
        let fixture = Fixture::new();
        fixture.checks(&complete());
        let receipt = fixture.admit().expect("complete receipt");
        let proven_base = receipt.base.clone();
        let moved = fixture.commit("concurrent landing", "other.rs");
        let refusal = fixture.admit().expect_err("target moved");
        assert!(matches!(&refusal, Refusal::Landing(message)
            if message.contains(&moved) && crate::gates::codes_in(message) == ["G-108"]), "{refusal:?}");
        assert_eq!(receipt.admit_landing(fixture.path(), &moved, &moved), Err(Mismatch::BaseMoved { now: moved.clone() }));
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land", "factory/fixture"]);
        let untested = fixture.git(&["rev-parse", "HEAD"]);
        let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &untested, &proven_base), Err(Mismatch::TreeDiffers { tree, contains: true }));
    }

    /// cas-46b9 review: a delivery that contains the origin tip the merge
    /// fetched lands on it, even while the local target ref is stale.
    #[test]
    fn receipt_base_is_the_fetched_target_tip() {
        let fixture = Fixture::new();
        fixture.checks(&complete());
        let stale = fixture.git(&["rev-parse", "main"]);
        let fetched = fixture.commit("landed outside this machine", "elsewhere.rs");
        fixture.git(&["switch", "-q", "factory/fixture"]);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "catch up", "main"]);
        fixture.git(&["switch", "-q", "main"]);
        fixture.git(&["reset", "-q", "--hard", &stale]);
        let receipt = fixture.admit_onto(&fetched).expect("the delivery contains the fetched tip");
        assert_eq!(receipt.base, fetched);
        // Publication reconciles main to the fetched tip, then merges.
        fixture.git(&["reset", "-q", "--hard", &fetched]);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land", "factory/fixture"]);
        let head = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &head, &fetched), Ok(()));
    }
}
