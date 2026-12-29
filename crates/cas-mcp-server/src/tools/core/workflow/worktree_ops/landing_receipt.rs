//! CI v2 phase 1 (cas-46b9): the one answer to "may this delivery land?" on a
//! branch whose tree carries [`POLICY_PATH`].
//!
//! Landing needs a candidate receipt: one GitHub Actions run at the delivery
//! tip in which every required job succeeded at full scope, the base that tip
//! was proven on, the ordered delivery commits and the proven tree. The merge
//! lands only when the target still sits on that base and the landing head
//! carries that exact tree. Docs-only deliveries require CI's factory-push
//! proof of its comparison base and its successful validation fan-in.
//! A lint-only green for code, a cancelled or missing required
//! shard, a missing receipt, a moved base or a different tree all refuse.
//! Optional jobs are never read, so a cancelled optional job cannot refuse
//! (cas-f0b3). Projects without the policy file keep lane-CI admission.
//!
//! Phase 2 (cas-8ac3): the tip is a landing candidate's head, the merge of the
//! parked deliveries onto the target ([`super::landing_candidate`]).

use super::*;

/// The in-repository policy that opts a target branch into receipt landing.
pub(super) const POLICY_PATH: &str = ".github/landing-receipt.json";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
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
    pub(super) landing_proof: Option<String>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum PolicyError {
    #[error("{0}")]
    Invalid(String),
    #[error("landing policy version {version} needs a newer Cassy (this reader supports through version 1); run cas update")]
    UpgradeRequired { version: u32 },
}

/// The policy at `tip` (the target's tip) when it governs branch `target`. A
/// policy that is present but unreadable refuses rather than silently admitting.
pub(super) fn policy_for(cwd: &Path, target: &str, tip: &str) -> Result<Option<Policy>, PolicyError> {
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    let spec = format!("{tip}:{POLICY_PATH}");
    if ci_git(cwd, &["cat-file", "-e", &spec], deadline).is_err() {
        return Ok(None);
    }
    let raw = ci_git(cwd, &["show", &spec], deadline).map_err(PolicyError::Invalid)?;
    // Read the version before the rest: a future schema may change required
    // fields, but its refusal must still explain how to upgrade the reader.
    #[derive(serde::Deserialize)]
    struct Version {
        version: u32,
    }
    let version: Version = serde_json::from_slice(&raw)
        .map_err(|error| PolicyError::Invalid(format!("{POLICY_PATH} on {target} is unreadable: {error}")))?;
    if version.version > 1 {
        return Err(PolicyError::UpgradeRequired { version: version.version });
    }
    // Additive fields within a supported version must not brick installed gates.
    let policy: Policy = serde_json::from_slice(&raw)
        .map_err(|error| PolicyError::Invalid(format!("{POLICY_PATH} on {target} is unreadable: {error}")))?;
    if policy.required_jobs.is_empty() {
        return Err(PolicyError::Invalid(format!("{POLICY_PATH} on {target} needs at least one required job")));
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
pub(super) enum Jobs {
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

fn judge_suite(policy: &Policy, runs: &[&serde_json::Value]) -> Jobs {
    let id = |run: &serde_json::Value| run.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let url = runs.iter().find_map(|run| run_url(run));
    let mut passed = Vec::new();
    let mut verdicts = Vec::new();
    for pattern in &policy.required_jobs {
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
pub(super) fn judge(policy: &Policy, runs: &[serde_json::Value]) -> Jobs {
    let suite = |run: &serde_json::Value| run.pointer("/check_suite/id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let mut suites: Vec<u64> = runs.iter().map(suite).collect();
    suites.sort_unstable();
    suites.dedup();
    let judged: Vec<Jobs> = suites.iter().rev()
        .map(|id| judge_suite(policy, &runs.iter().filter(|run| suite(run) == *id).collect::<Vec<_>>()))
        .collect();
    for (index, jobs) in judged.iter().enumerate() {
        if matches!(jobs, Jobs::Complete { .. }) {
            return judged[..index].iter().find(|newer| matches!(newer, Jobs::Red { .. })).unwrap_or(jobs).clone();
        }
    }
    judged.into_iter().min_by_key(rank).unwrap_or(Jobs::NoRuns)
}

pub(super) fn git_line(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    Ok(String::from_utf8_lossy(&ci_git(cwd, args, deadline)?).trim().to_string())
}

pub(super) fn no_receipt(tip: &str, reason: impl std::fmt::Display) -> Refusal {
    Refusal::Ci(BranchCiState::UnvalidatedCode {
        sha: tip.to_string(),
        reason: format!("no landing receipt: {reason}"),
    })
}

/// The check runs at `sha` on `repo`; `None` when the repository is unresolved
/// or GitHub could not be read.
pub(super) fn check_runs(cwd: &Path, sha: &str, repo: Option<&str>) -> Option<Vec<serde_json::Value>> {
    listed_runs(&fetch_branch_ci(sha, cwd, repo?, &crate::github_repo::gh_binary()))
}

/// How long admission waits for GitHub once the usual bound was too short.
const SLOW_GITHUB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// [`check_runs`] for the merge that lands on them. A read that timed out is
/// made once more with a longer bound: on Dec 29, 2026 GitHub took longer than
/// two seconds for minutes, and a proven candidate was refused three times.
/// Any answer GitHub gives, an error included, is final. The error says
/// whether GitHub still had not answered.
pub(super) fn admission_check_runs(cwd: &Path, sha: &str, repo: Option<&str>) -> Result<Vec<serde_json::Value>, bool> {
    let repo = repo.ok_or(false)?;
    let binary = crate::github_repo::gh_binary();
    let mut output = fetch_branch_ci(sha, cwd, repo, &binary);
    if output.timed_out() {
        output = super::branch_ci::fetch_branch_ci_within(sha, cwd, repo, &binary, SLOW_GITHUB_TIMEOUT);
    }
    listed_runs(&output).ok_or(output.timed_out())
}

fn listed_runs(output: &super::branch_ci::GhApiOutput) -> Option<Vec<serde_json::Value>> {
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok().filter(|_| output.success)?;
    parsed.get("check_runs")?.as_array().cloned()
}

/// The renamed docs fan-in is a receipt only for the latest factory run.
/// Any mismatch leaves the existing code verdict in charge.
fn judge_docs(
    policy: &Policy, cwd: &Path, tip: &str, target: &str,
    runs: &[serde_json::Value], repo: Option<&str>,
) -> Option<Jobs> {
    let pattern = policy.landing_proof.as_deref()?;
    let prefix = pattern.strip_suffix('*')?;
    let deadline = crate::bounded_process::Deadline::after(crate::git_evidence::CI_CLASS_TIMEOUT);
    if !crate::git_evidence::docs_only_diff(cwd, target, tip, deadline).ok()? { return None; }
    let base = git_line(cwd, &["merge-base", tip, target]).ok()?;
    let output = super::branch_ci::gh_api_get(
        &format!("repos/{}/actions/runs?head_sha={tip}", repo?), cwd, &crate::github_repo::gh_binary(),
    );
    let workflows: serde_json::Value = serde_json::from_slice(&output.stdout).ok().filter(|_| output.success)?;
    let latest = workflows.get("workflow_runs")?.as_array()?.iter()
        .filter(|run| text(run, "head_sha") == Some(tip) && matches!(text(run, "path"),
            Some(".github/workflows/lane.yml" | ".github/workflows/candidate.yml")))
        .max_by_key(|run| run.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0))?;
    if text(latest, "event") != Some("push")
        || !text(latest, "head_branch").is_some_and(|branch| branch.starts_with("factory/"))
    { return None; }
    let suite = latest.get("check_suite_id")?.as_u64()?;
    let mut proofs = runs.iter().filter(|run|
        run.pointer("/check_suite/id").and_then(serde_json::Value::as_u64) == Some(suite)
            && text(run, "name").is_some_and(|name| matches(pattern, job_name(name))));
    let proof = proofs.next()?;
    let expected = format!("{prefix}docs-only {base}");
    if proofs.next().is_some() || text(proof, "name").map(job_name) != Some(expected.as_str())
        || text(proof, "status") != Some("completed") || text(proof, "conclusion") != Some("success")
    { return None; }
    Some(Jobs::Complete { run: run_url(proof)?, jobs: vec![expected] })
}

/// Build the receipt for `tip` from its check runs (`None` when GitHub could
/// not be read) and check that `target` still sits on the receipt's base.
/// `target` is the target tip the merge lands on: the origin tip it fetched,
/// never a stale local ref, or publication would see the base move.
pub(super) fn gate(
    policy: &Policy,
    cwd: &Path,
    tip: &str,
    target: &str,
    runs: Option<&[serde_json::Value]>,
    repo: Option<&str>,
) -> Result<Receipt, Refusal> {
    let Some(runs) = runs else {
        return Err(no_receipt(tip, "the tip's check runs could not be read"));
    };
    let (verdict, scope) = match judge_docs(policy, cwd, tip, target, runs, repo) {
        Some(docs) => (docs, "docs-only"),
        None => (judge(policy, runs), "full"),
    };
    let (run, jobs) = match verdict {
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
    let target_tip = git_line(cwd, &["rev-parse", "--verify", &format!("{target}^{{commit}}")]).map_err(Refusal::Landing)?;
    let base = git_line(cwd, &["merge-base", tip, &target_tip]).map_err(Refusal::Landing)?;
    let deliveries = git_line(cwd, &["rev-list", "--reverse", &format!("{base}..{tip}")]).map_err(Refusal::Landing)?
        .lines().map(str::to_string).collect();
    let receipt = Receipt {
        workflow: policy.workflow.clone(),
        run,
        head: tip.to_string(),
        tree: git_line(cwd, &["rev-parse", &format!("{tip}^{{tree}}")]).map_err(Refusal::Landing)?,
        base,
        deliveries,
        scope,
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
pub(super) mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The shipped policy, so these tests pin what cas-src main enforces.
    pub(in super::super) const SHIPPED_POLICY: &str = include_str!("../../../../../../../.github/landing-receipt.json");

    #[test]
    fn shipped_policy_keeps_released_v530_schema() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ReleasedV530 {
            version: u32,
            branches: Vec<String>,
            workflow: String,
            required_jobs: Vec<String>,
            #[serde(default)]
            landing_proof: Option<String>,
        }
        let released: ReleasedV530 = serde_json::from_str(SHIPPED_POLICY).unwrap();
        assert_eq!(released.version, 1, "policy upgrades require a released-reader compatibility decision");
        let fixture = Fixture::new();
        let policy = policy_for(fixture.path(), "main", "main").unwrap().unwrap();
        assert_eq!((policy.branches, policy.workflow, policy.required_jobs, policy.landing_proof),
            (released.branches, released.workflow, released.required_jobs, released.landing_proof));

        let mut additive: serde_json::Value = serde_json::from_str(SHIPPED_POLICY).unwrap();
        additive["future_hint"] = true.into();
        let raw = additive.to_string();
        assert!(serde_json::from_str::<ReleasedV530>(&raw).is_err());
        std::fs::write(fixture.path().join(POLICY_PATH), raw).unwrap();
        fixture.commit("policy accepted only by the new reader", "base.rs");
        assert!(policy_for(fixture.path(), "main", "main").unwrap().is_some());

        additive.as_object_mut().unwrap().remove("future_hint");
        additive.as_object_mut().unwrap().remove("landing_proof");
        assert!(serde_json::from_value::<ReleasedV530>(additive.clone()).is_ok());
        additive["landing_proof"] = true.into();
        assert!(serde_json::from_value::<ReleasedV530>(additive).is_err());
    }

    #[test]
    fn supported_policy_ignores_additions_but_requires_valid_fields() {
        let fixture = Fixture::new();
        let mut policy: serde_json::Value = serde_json::from_str(SHIPPED_POLICY).unwrap();
        policy["future_hint"] = serde_json::json!({"enabled": true});
        for version in [0, 1] {
            policy["version"] = version.into();
            std::fs::write(fixture.path().join(POLICY_PATH), policy.to_string()).unwrap();
            fixture.commit("additive policy", "base.rs");
            assert!(policy_for(fixture.path(), "main", "main").unwrap().is_some());
        }
        for field in ["version", "branches", "workflow", "required_jobs"] {
            for malformed in [None, Some(serde_json::Value::Bool(true))] {
                let mut invalid = policy.clone();
                match malformed {
                    None => { invalid.as_object_mut().unwrap().remove(field); }
                    Some(value) => { invalid[field] = value; }
                }
                std::fs::write(fixture.path().join(POLICY_PATH), invalid.to_string()).unwrap();
                fixture.commit("invalid required field", "base.rs");
                assert!(policy_for(fixture.path(), "main", "main").is_err(), "{field}: {invalid}");
            }
        }
        policy["required_jobs"] = serde_json::json!([]);
        std::fs::write(fixture.path().join(POLICY_PATH), policy.to_string()).unwrap();
        fixture.commit("empty required jobs", "base.rs");
        assert!(policy_for(fixture.path(), "main", "main").is_err());
    }

    #[test]
    fn newer_policy_version_requires_upgrade_even_with_changed_schema() {
        let fixture = Fixture::new();
        // A future version can replace today's required fields entirely.
        std::fs::write(fixture.path().join(POLICY_PATH), r#"{"version":2,"new_schema":true}"#).unwrap();
        fixture.commit("future policy", "base.rs");
        assert!(matches!(policy_for(fixture.path(), "main", "main"),
            Err(PolicyError::UpgradeRequired { version: 2 })));
    }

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
            fixture.commit("base", "base.rs");
            fixture.git(&["switch", "-qc", "factory/fixture"]);
            let tip = fixture.commit("delivery", file);
            fixture.git(&["switch", "-q", "main"]);
            let gh = fixture.path().join(".git/gh-fixture");
            crate::test_paths::warm_stub(&gh, &format!(
                "#!/bin/sh\ncase \"$4\" in\n*/check-runs) cat '{}' ;;\n*/actions/runs?head_sha=*) cat '{}' ;;\n*) exit 97 ;;\nesac\n",
                fixture.path().join(".git/checks.json").display(),
                fixture.path().join(".git/workflow.json").display(),
            ));
            let mut fixture = Fixture { tip, ..fixture };
            fixture._env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
            fixture.workflow("push", "factory/fixture");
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
            std::fs::write(self.path().join(file), format!("// {message}\n")).unwrap();
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", message]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// Publish the tip's check runs for the `gh` stub.
        fn checks(&self, runs: &[(&str, Option<&str>)]) {
            self.write_checks(check_runs(runs));
        }

        fn write_checks(&self, runs: Vec<serde_json::Value>) {
            std::fs::write(self.path().join(".git/checks.json"), serde_json::json!({"check_runs": runs}).to_string()).unwrap();
        }

        fn workflow(&self, event: &str, branch: &str) {
            let tip = self.git(&["rev-parse", "factory/fixture"]);
            self.workflows(vec![serde_json::json!({
                "id": 700, "path": ".github/workflows/lane.yml", "event": event,
                "head_branch": branch, "head_sha": tip, "check_suite_id": 7,
            })]);
        }

        fn workflows(&self, runs: Vec<serde_json::Value>) {
            std::fs::write(self.path().join(".git/workflow.json"), serde_json::json!({"workflow_runs": runs}).to_string()).unwrap();
        }

        fn docs_checks(&self, class: &str) -> Vec<serde_json::Value> {
            let base = self.git(&["merge-base", "main", "factory/fixture"]);
            let name = format!("Landing proof {class} {base}");
            check_runs(&[
                ("Docs Lint", Some("success")),
                (&name, Some("success")),
                ("Fast Validation — suite archive build", Some("skipped")),
                ("Fast Validation — suite shard 1/1", Some("skipped")),
            ])
        }

        fn admit(&self) -> Result<Receipt, Refusal> {
            self.admit_onto("main")
        }

        /// Admit factory/fixture onto the target tip `target`.
        fn admit_onto(&self, target: &str) -> Result<Receipt, Refusal> {
            let policy = policy_for(self.path(), "main", target).unwrap().expect("main is a receipt branch");
            let tip = self.git(&["rev-parse", "factory/fixture"]);
            let repo = Some("acme/cas");
            let runs = super::check_runs(self.path(), &tip, repo);
            gate(&policy, self.path(), &tip, target, runs.as_deref(), repo)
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
    pub(in super::super) fn check_runs(runs: &[(&str, Option<&str>)]) -> Vec<serde_json::Value> {
        runs.iter().enumerate().map(|(id, (name, conclusion))| serde_json::json!({
            "id": id + 1, "name": name, "check_suite": {"id": 7},
            "status": if conclusion.is_some() { "completed" } else { "in_progress" },
            "conclusion": conclusion,
            "html_url": format!("{RUN}/job/{}", id + 1),
        })).collect()
    }

    /// A full lane run: required fan-in, archive build and shards 1..3 green.
    /// The optional heavy-slot archive was cancelled (cas-f0b3) and is ignored.
    pub(in super::super) fn complete() -> Vec<(&'static str, Option<&'static str>)> {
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
    pub(in super::super) fn complete_except(job: &str, conclusion: Option<&'static str>) -> Vec<(&'static str, Option<&'static str>)> {
        complete().into_iter().map(|(name, own)| (name, if name.ends_with(job) { conclusion } else { own })).collect()
    }

    #[test]
    fn docs_only_receipt_lands_its_proven_tree() {
        let fixture = Fixture::with_delivery("release.md");
        fixture.write_checks(fixture.docs_checks("docs-only"));
        let receipt = fixture.admit().expect("CI docs proof and fan-in admit skipped code jobs");
        let base = fixture.git(&["rev-parse", "main"]);
        assert_eq!((receipt.head.as_str(), receipt.base.as_str(), receipt.scope), (fixture.tip.as_str(), base.as_str(), "docs-only"));
        assert_eq!(receipt.deliveries, vec![fixture.tip.clone()]);
        assert_eq!(receipt.jobs, [format!("Landing proof docs-only {base}")]);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land docs", "factory/fixture"]);
        let head = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &head, &base), Ok(()));
    }

    #[test]
    fn docs_receipt_refuses_incomplete_or_superseded_proof() {
        let fixture = Fixture::with_delivery("release.md");
        let green = fixture.docs_checks("docs-only");
        for conclusion in [None, Some("failure"), Some("cancelled"), Some("skipped"), Some("neutral")] {
            let mut runs = green.clone();
            runs[1]["conclusion"] = serde_json::json!(conclusion);
            runs[1]["status"] = serde_json::json!(if conclusion.is_some() { "completed" } else { "in_progress" });
            fixture.write_checks(runs);
            assert!(fixture.refused(), "proof: {conclusion:?}");
        }
        fixture.write_checks(green.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, run)| run.clone()).collect());
        assert!(fixture.refused());
        let mut split = green.clone();
        split[1]["check_suite"]["id"] = serde_json::json!(8);
        fixture.write_checks(split);
        assert!(fixture.refused());
        for (new_suite, changed_name) in [(false, false), (false, true), (true, true)] {
            let mut runs = green.clone();
            let mut newer = green[1].clone();
            newer["id"] = serde_json::json!(99);
            if changed_name { newer["name"] = serde_json::json!("Landing proof docs-only newer-base"); }
            newer["conclusion"] = serde_json::json!("failure");
            if new_suite {
                newer["check_suite"]["id"] = serde_json::json!(8);
                fixture.workflows(vec![serde_json::json!({"id": 701, "path": ".github/workflows/lane.yml",
                    "event": "push", "head_sha": fixture.tip, "head_branch": "factory/fixture", "check_suite_id": 8})]);
            }
            runs.push(newer);
            fixture.write_checks(runs);
            assert!(fixture.refused());
        }
    }

    #[test]
    fn docs_receipt_refuses_wrong_base_or_nonfactory_event() {
        let fixture = Fixture::with_delivery("release.md");
        let mut wrong_base = fixture.docs_checks("docs-only");
        wrong_base[1]["name"] = serde_json::json!("Landing proof docs-only unmerged-epic-base");
        fixture.write_checks(wrong_base);
        assert!(fixture.refused());
        fixture.write_checks(fixture.docs_checks("docs-only"));
        for (event, branch) in [("pull_request", "factory/fixture"), ("push", "epic/fixture"), ("workflow_dispatch", "factory/fixture")] {
            fixture.workflow(event, branch);
            assert!(fixture.refused(), "{event}: {branch}");
        }
        fixture.workflows(Vec::new());
        assert!(fixture.refused());
        std::fs::remove_file(fixture.path().join(".git/workflow.json")).unwrap();
        assert!(fixture.refused());
        fixture.workflow("push", "factory/fixture");
        assert!(!fixture.refused());
    }

    #[test]
    fn latest_nonfactory_run_does_not_reuse_older_factory_proof() {
        let fixture = Fixture::with_delivery("release.md");
        fixture.write_checks(fixture.docs_checks("docs-only"));
        for (event, branch) in [("pull_request", "factory/fixture"), ("push", "epic/fixture")] {
            fixture.workflows(vec![
                serde_json::json!({"id": 700, "path": ".github/workflows/lane.yml", "event": "push",
                    "head_sha": fixture.tip, "head_branch": "factory/fixture", "check_suite_id": 7}),
                serde_json::json!({"id": 701, "path": ".github/workflows/lane.yml", "event": event,
                    "head_sha": fixture.tip, "head_branch": branch, "check_suite_id": 8}),
            ]);
            assert!(fixture.refused(), "{event}: {branch}");
        }
    }

    #[test]
    fn code_delivery_keeps_red_job_verdict() {
        let fixture = Fixture::new();
        let mut runs = check_runs(&complete_except("shard 1/3", Some("failure")));
        runs.push(fixture.docs_checks("rust-touched")[1].clone());
        fixture.write_checks(runs);
        assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::Red { job: Some(job), .. }))
            if job == "Fast Validation — suite shard 1/3"));
    }

    #[test]
    fn code_delivery_keeps_cancelled_retry() {
        let fixture = Fixture::new();
        let mut runs = check_runs(&complete_except("shard 1/3", Some("cancelled")));
        runs.push(fixture.docs_checks("rust-touched")[1].clone());
        fixture.write_checks(runs);
        assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::CodePending { waiting_for_rerun: true, .. }))));
    }

    #[test]
    fn docs_named_fan_in_cannot_certify_code_delivery() {
        let fixture = Fixture::new();
        fixture.write_checks(fixture.docs_checks("docs-only"));
        assert!(fixture.refused());
    }

    #[test]
    fn docs_factory_fan_in_is_not_branch_code_evidence() {
        let fixture = Fixture::with_delivery("release.md");
        let output = super::super::branch_ci::GhApiOutput {
            success: true, status: "success".into(), stderr: Vec::new(),
            stdout: serde_json::to_vec(&serde_json::json!({"check_runs": fixture.docs_checks("docs-only")})).unwrap(),
        };
        let state = super::super::branch_ci::classify_branch_ci_response("factory/fixture", &fixture.tip, output);
        assert!(matches!(super::super::branch_ci::require_code_validation(state), BranchCiState::UnvalidatedCode { .. }));
    }

    /// cas-a9bd: docs at the tip do not erase earlier code in the delivery.
    #[test]
    fn code_delivery_with_docs_only_tip_refuses_docs_receipt() {
        let fixture = Fixture::new();
        fixture.git(&["switch", "-q", "factory/fixture"]);
        fixture.commit("docs tip", "release.md");
        fixture.git(&["switch", "-q", "main"]);
        fixture.workflow("push", "factory/fixture");
        fixture.write_checks(fixture.docs_checks("docs-only"));
        assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::UnvalidatedCode { .. }))));
    }

    #[test]
    fn docs_only_receipt_refuses_moved_base() {
        let fixture = Fixture::with_delivery("release.md");
        fixture.write_checks(fixture.docs_checks("docs-only"));
        let receipt = fixture.admit().expect("docs receipt before target moved");
        let moved = fixture.commit("concurrent docs", "other.md");
        let refusal = fixture.admit().expect_err("docs-only target moved");
        assert!(matches!(&refusal, Refusal::Landing(message)
            if message.contains(&moved) && crate::gates::codes_in(message) == ["G-108"]), "{refusal:?}");
        assert_eq!(receipt.admit_landing(fixture.path(), &moved, &moved), Err(Mismatch::BaseMoved { now: moved }));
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
            (Vec::new(), Jobs::NoRuns),
            (vec![("Vercel Preview Comments", Some("success"))], Jobs::Absent { job: "Fast Validation".into() }),
            (complete_except("shard 1/3", Some("failure")), Jobs::Red { job: shard(1), url: url.clone() }),
            (complete_except("shard 1/3", None), Jobs::Pending { url }),
        ];
        for (runs, verdict) in cases {
            assert_eq!(judge(&policy, &check_runs(&runs)), verdict);
            fixture.checks(&runs);
            assert!(fixture.refused(), "{verdict:?}");
            if let Jobs::Cancelled { .. } = verdict {
                // Pending arms the automatic retry, which recovers the run.
                assert!(matches!(fixture.admit(), Err(Refusal::Ci(BranchCiState::CodePending { waiting_for_rerun: true, .. }))));
            }
        }
        assert!(matches!(
            gate(&policy, fixture.path(), &fixture.tip, "main", super::check_runs(fixture.path(), &fixture.tip, None).as_deref(), None),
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
        fixture.git(&["reset", "-q", "--hard", &fetched]);
        fixture.git(&["merge", "-q", "--no-ff", "-m", "land", "factory/fixture"]);
        let head = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(receipt.admit_landing(fixture.path(), &head, &fetched), Ok(()));
    }
}
