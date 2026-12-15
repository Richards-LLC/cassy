//! Thin CLI adapter; grammar and diagnostics live in qa_ledger.
use super::Cli;
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use std::{
    io::Write,
    path::{Path, PathBuf}};

#[derive(Args)]
pub struct LedgerArgs {
    #[command(subcommand)]
    command: LedgerCommand,
}
#[derive(Subcommand)]
enum LedgerCommand {
    /// Validate row grammar, counts and readable PASS captures
    Check {
        path: PathBuf,
        /// Apply this task's demo breadth policy
        #[arg(long)]
        task: Option<String>,
        /// Require every intended receipt delivery in the covers header
        #[arg(long, value_delimiter = ',', value_parser = crate::qa_ledger::covered_task_id)]
        covers: Vec<String>,
    },
    /// Create an honest ledger scaffold without overwriting evidence
    Init {
        #[arg(long)]
        task: String,
        /// Delivery IDs covered by the batch receipt (defaults to --task)
        #[arg(long, value_delimiter = ',', value_parser = crate::qa_ledger::covered_task_id)]
        covers: Vec<String>,
        /// Release review: ReleaseScope JSON whose transformation and epic
        /// blocks this RELEASE_VERDICT ledger publishes
        #[arg(long)]
        release_scope: Option<PathBuf>,
    },
}

pub(crate) fn check(path: &Path, task: Option<&cas_types::Task>) -> crate::qa_ledger::Report {
    task.map_or_else(|| crate::qa_ledger::check(path, 1), |task| crate::qa_ledger::check_for_task(path, task))
}

/// `cas qa ledger check --task`: the task's ledger rules and, when the ledger walks a production
/// candidate, the rules that candidate's batch receipt enforces.
pub(crate) fn check_task(root: &Path, path: &Path, task: &cas_types::Task) -> crate::qa_ledger::Report {
    crate::artifacts::proof::restore_cited_evidence(root, task, path);
    let mut report = check(path, Some(task));
    if let Err(refusal) = crate::qa_batch::production::check_ledger(root, task, path, &report) {
        report.refuse_production_walk(refusal);
    }
    report
}

pub fn execute(args: &LedgerArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    match &args.command {
        LedgerCommand::Check { path, task, covers } => {
            let mut report = match task {
                Some(id) => {
                    let root = cas_root.context("--task requires a Cassy project")?;
                    check_task(root, path, &crate::store::open_task_store(root)?.get(id)?)
                }
                None => check(path, None),
            };
            report.require_coverage(covers);
            if cli.json {
                let mut json = serde_json::to_value(&report)?;
                json["path"] = serde_json::json!(path);
                println!("{}", serde_json::to_string_pretty(&json)?);
            } else if report.ok {
                println!("Valid ledger: {} rows", report.rows.len());
            } else {
                println!("Invalid ledger: {} diagnostics", report.diagnostics.len());
                println!("Repair rows; rerun: cas qa ledger check <path> --task <id>");
                for d in &report.diagnostics {
                    let location = format!(
                        "line {}{} [{}]",
                        d.line,
                        d.row_id
                            .as_ref()
                            .map(|id| format!(" row {id}"))
                            .unwrap_or_default(),
                        d.field
                    );
                    println!("{}", crate::ui::widgets::truncate(&location, 80));
                    for value in [&d.message, &d.remedy] {
                        println!(
                            "  {}",
                            if cli.verbose || d.code == "production_walk" {
                                value.to_owned()
                            } else {
                                crate::ui::widgets::truncate(value, 78)
                            }
                        );
                    }
                }
            }
            if !report.ok {
                let error = anyhow::anyhow!("ledger validation failed");
                return Err(if cli.json {
                    super::JsonReportedFailure(error).into()
                } else {
                    error
                });
            }
        }
        LedgerCommand::Init { task: id, covers, release_scope } => {
            let cas_root = cas_root.context("ledger init requires a Cassy project")?;
            let store = crate::store::open_task_store(cas_root)?;
            let task = store.get(id)?;
            let parent = store.get_parent_epic(id)?;
            use crate::mcp::tools::core::task::{lifecycle::close_ops, repo_context};
            let target = close_ops::effective_close_work_target(&task, parent.as_ref());
            let repo = match target {
                Some(target) => {
                    repo_context::resolve_repo_context(cas_root, &target)
                        .map_err(|e| anyhow::anyhow!(e))?
                        .repo_root
                }
                None => close_ops::resolve_close_gate_repo_root(cas_root)
                    .map_err(|e| anyhow::anyhow!(e))?,
            };
            let caller = std::env::current_dir()?;
            let same_repo = repo_context::git_layout(&caller).ok()
                .zip(repo_context::git_layout(&repo).ok())
                .is_some_and(|((_, caller_common), (_, target_common))| caller_common == target_common);
            let repo = if same_repo {
                PathBuf::from(crate::qa_impact::io::git(&caller, &["rev-parse", "--show-toplevel"])?.trim()).canonicalize()?
            } else { repo };
            let config = crate::config::Config::load(cas_root)?;
            let impact = crate::qa_impact::predicted(&repo, &config.qa(), &task)?;
            let journeys = impact
                .journeys
                .into_iter()
                .filter(|j| j.status == "live")
                .map(|j| (j.id, j.name))
                .collect::<Vec<_>>();
            let source = task
                .deliverables
                .factory_branch_start
                .as_ref()
                .map(|start| start.branch.as_str())
                .or(task.deliverables.parked_branch.as_deref());
            let release = release_scope.as_deref()
                .map(|scope| super::release_adapters::review_blocks_for_scope(cas_root, scope)).transpose()?;
            let revision = match (release.as_ref(), source) {
                (Some((inventory, _)), _) => inventory.scope.final_release_sha.clone(),
                (None, Some(branch)) => {
                    // A local source remains authoritative for ongoing work.
                    // After branch cleanup, use the same immutable delivery
                    // identity as batch receipts, never a movable tag or HEAD.
                    crate::qa_impact::io::resolve_ref(&repo, &format!("refs/heads/{branch}"))
                        .or_else(|error| crate::qa_impact::io::resolve_ref(&repo, &format!("refs/remotes/origin/{branch}")).map_err(|_| error))
                        .with_context(|| {
                            format!("resolve recorded task source branch {branch:?} for {id}")
                        })?
                }
                (None, None) if task.deliverables.factory_branch_anchor.is_some()
                    || !task.deliverables.historical_factory_branch_anchors.is_empty() =>
                {
                    crate::qa_batch::delivery_anchor(&repo, &task)
                        .with_context(|| format!("resolve recorded delivery anchor for {id}"))?
                }
                (None, None) => crate::qa_impact::io::resolve_ref(&repo, "HEAD")?,
            };
            let production_walk = crate::qa_batch::production::walk_requirements(cas_root, &task, revision.trim());
            let mut covers = match &release {
                Some((inventory, _)) => inventory.deliveries.iter().map(|d| d.task_id.clone()).collect(),
                None if covers.is_empty() => vec![id.clone()],
                None => covers.clone(),
            };
            covers.sort_unstable();
            covers.dedup();
            let mut body = crate::qa_ledger::scaffold_with_coverage(&task, &journeys, revision.trim(), &covers);
            if let Some((_, blocks)) = release {
                body.push_str("\n## Release review blocks\n\nRemove any epic whose acceptance this review did not verify.\n\n");
                body.push_str(&blocks);
            }
            let paths = crate::config::resolved_factory_artifact_paths(
                cas_root,
                config.factory().artifacts_root.as_deref(),
            );
            let dir = paths.project_root.join(id);
            let mut components = Path::new(id).components();
            ensure!(
                matches!(components.next(), Some(std::path::Component::Normal(_)))
                    && components.next().is_none(),
                "task artifact directory escapes its project namespace"
            );
            // Validate existing ancestors before mkdir can follow a namespace alias.
            // Missing directories are safe to create; dangling links fail closed.
            for ancestor in [&paths.project_root, &dir] {
                match std::fs::symlink_metadata(ancestor) {
                    Ok(_) => ensure!(
                        crate::config::canonical_factory_task_artifact_dir(&paths.base, ancestor)
                            .is_some(),
                        "task artifact directory escapes its project namespace"
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
            std::fs::create_dir_all(&dir)?;
            ensure!(
                crate::config::canonical_factory_task_artifact_dir(&paths.base, &dir).is_some(),
                "task artifact directory escapes its project namespace"
            );
            let path = dir.join("LEDGER.md");
            // GH #1758: a resumed task keeps its ledger. Init never rewrites
            // existing evidence; it reports the path, or refuses with the
            // diagnostics when that ledger does not validate for this task.
            let resumed = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(body.as_bytes())?;
                    false
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => true,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot create {}; existing evidence is preserved", path.display())
                    });
                }
            };
            let mut report = check(&path, Some(&task));
            report.require_coverage(&covers);
            let (ok, rows, diagnostics) = (report.ok, report.rows.len(), report.diagnostics.len());
            if cli.json {
                let mut json = serde_json::to_value(report)?;
                json["path"] = serde_json::json!(path);
                json["task"] = serde_json::json!(id);
                json["resumed"] = serde_json::json!(resumed);
                json["production_walk"] = serde_json::json!(production_walk);
                println!("{}", serde_json::to_string_pretty(&json)?);
            } else {
                println!(
                    "{}",
                    if !resumed {
                        format!("Created ledger: {rows} rows")
                    } else if ok {
                        format!("Kept existing ledger: {rows} rows")
                    } else {
                        format!("Existing ledger kept but invalid: {diagnostics} diagnostics")
                    }
                );
                println!("Check: cas qa ledger check <path> --task {id} --covers <ids>");
                println!(
                    "Path: {}",
                    crate::ui::widgets::truncate(&path.display().to_string(), 74)
                );
                println!("Use --json for the full path.");
                if let Some(walk) = &production_walk {
                    println!("Production walk: {walk}");
                }
            }
            if resumed && !ok {
                let error = anyhow::anyhow!(
                    "existing ledger {} does not validate for {id}; nothing was overwritten. Repair it, then run cas qa ledger check",
                    path.display()
                );
                return Err(if cli.json { super::JsonReportedFailure(error).into() } else { error });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn init_uses_callers_worktree_registry_and_head_gh1975() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("primary");
        std::fs::create_dir(&repo).unwrap();
        let git = |at: &Path, args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").current_dir(at)
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
                .args(args).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/form.rs"), "pub fn form() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "primary"]);
        let root = crate::store::init_cas_dir(&repo).unwrap();
        let checkout = dir.path().join("worker");
        git(&repo, &["worktree", "add", "-q", "-b", "factory/fixture", checkout.to_str().unwrap()]);
        std::fs::create_dir_all(checkout.join("docs/qa")).unwrap();
        std::fs::write(checkout.join(crate::qa_registry::DEFAULT_PATH),
            "version: 1\nupdated: '2026-11-17'\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n  - id: HUB-J9\n    name: Worktree form\n    status: live\n    entry: {url: /form, trigger: Open}\n    steps: [Arrive]\n    owners: ['src/form.rs']\n    invariants: [INV]\n").unwrap();
        git(&checkout, &["add", "."]);
        git(&checkout, &["commit", "-qm", "worker registry"]);
        let head = git(&checkout, &["rev-parse", "HEAD"]);
        env.set_current_dir(checkout.join("src"));
        let mut config = crate::config::Config::default();
        let artifacts = dir.path().join("artifacts");
        config.set("factory.artifacts_root", artifacts.to_str().unwrap()).unwrap();
        config.save(&root).unwrap();
        let task = cas_types::Task::new("cas-worktree-ledger".into(), "Review src/form.rs".into());
        let store = crate::store::open_task_store(&root).unwrap();
        store.init().unwrap();
        store.create_atomic(&task, &[], None, None).unwrap();
        let args = LedgerArgs { command: LedgerCommand::Init { task: task.id.clone(), covers: Vec::new(), release_scope: None } };
        execute(&args, &Cli::parse_from(["cas"]), Some(&root)).unwrap();
        let path = crate::config::resolved_factory_artifact_paths(&root, config.factory().artifacts_root.as_deref())
            .project_root.join(&task.id).join("LEDGER.md");
        let body = std::fs::read_to_string(path).unwrap();
        assert_eq!(body.lines().find_map(|line| line.strip_prefix("build: ")), Some(head.as_str()));
        assert_eq!(crate::qa_ledger::parse(&body, 1).rows[0].id, "HUB-J9");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&checkout, &["symbolic-ref", "--short", "HEAD"]), "factory/fixture");

        let foreign = dir.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        git(&foreign, &["init", "-q", "-b", "main"]);
        std::fs::write(foreign.join("foreign.txt"), "unrelated caller\n").unwrap();
        git(&foreign, &["add", "."]);
        git(&foreign, &["commit", "-qm", "foreign"]);
        env.set_current_dir(&foreign);
        let primary_head = git(&repo, &["rev-parse", "HEAD"]);
        for (id, source, expected) in [
            ("cas-foreign-caller", None, primary_head.as_str()),
            ("cas-recorded-source", Some("factory/fixture"), head.as_str()),
        ] {
            let mut other = task.clone();
            other.id = id.into();
            other.deliverables.parked_branch = source.map(str::to_string);
            store.create_atomic(&other, &[], None, None).unwrap();
            let args = LedgerArgs { command: LedgerCommand::Init { task: id.into(), covers: Vec::new(), release_scope: None } };
            execute(&args, &Cli::parse_from(["cas"]), Some(&root)).unwrap();
            let path = crate::config::resolved_factory_artifact_paths(&root, config.factory().artifacts_root.as_deref())
                .project_root.join(id).join("LEDGER.md");
            let body = std::fs::read_to_string(path).unwrap();
            assert_eq!(body.lines().find_map(|line| line.strip_prefix("build: ")), Some(expected));
        }
    }
}

mod batch_evidence {
    use crate::mcp::tools::core::{
        task::{
            self, repo_context,
            lifecycle::{
                close_ops::{self, DeliveryContentPresence, TaskDeliveryRange},
                merge_close::{CassyMergeClose, delivery_tip_belongs_to_task},
                report_proof::{self, ReportGate},
                review_tier::{FORCE_VERIFIER_LABEL, VerificationTier, tier_for_delivery},
            },
        },
        workflow::{delivery_tip_ci_conclusion, premerge_verification as premerge},
    };
    use crate::qa_batch::integration::{
        Application, DeliveryApproval, DeliveryContent, DeliveryEvidence, DeliveryRange, MemberClose,
        ReportVerdict, ReviewEvidence,
    };
    use cas_types::{Agent, Task, WorkTarget};
    use std::path::{Path, PathBuf};

    impl DeliveryEvidence for Application {
        type ReceiptWindow = close_ops::TaskCommitReceiptWindow;

        fn owns_task(&self, task: &Task, root: &Path, project: Option<&str>) -> bool {
            task::task_owned_by_project(task, root, project)
        }

        fn work_target(&self, task: &Task, parent: Option<&Task>) -> Option<WorkTarget> {
            close_ops::effective_close_work_target(task, parent)
        }

        fn repo_answers_to(&self, repo: &Path, selector: &str) -> bool {
            repo_context::repo_answers_to(repo, selector)
        }

        fn repo_context(&self, root: &Path, target: &WorkTarget) -> Result<(PathBuf, String), String> {
            let context = repo_context::resolve_repo_context(root, target)?;
            Ok((context.repo_root, context.target_branch))
        }

        fn parent_branch(
            &self, worktree: Option<String>, epic: Option<String>, epic_target: Option<String>, repo: &Path,
        ) -> Result<String, String> {
            close_ops::resolve_close_parent_branch(worktree, epic, epic_target, repo)
        }

        fn default_branch(&self, repo: &Path) -> Result<String, String> {
            repo_context::resolve_default_branch(repo)
        }

        fn delivery_branch(&self, repo: &Path, task: &Task) -> Option<String> {
            close_ops::task_delivery_branch(repo, task)
        }

        fn delivery_tip(&self, repo: &Path, task: &Task, branch: &str) -> Option<String> {
            close_ops::delivery_branch_tip(repo, task, branch)
        }

        fn owns_tip(&self, repo: &Path, task: &Task, branch: &str, tip: &str) -> bool {
            delivery_tip_belongs_to_task(repo, task, branch, tip)
        }

        fn owns_range_commit(&self, repo: &Path, task: &Task, commits: &str) -> bool {
            let identity = close_ops::task_commit_identity(task, None);
            commits.lines().any(|commit| close_ops::commit_is_task_attributable(repo, commit, &identity))
        }

        fn approved_merge_parents(&self, task: &Task) -> Vec<String> {
            close_ops::task_commit_identity(task, None).approved_merge_parents
        }

        fn is_integrated(&self, repo: &Path, head: &str, target: &str) -> bool {
            close_ops::commit_is_merged_into_parent(repo, head, target)
        }

        fn squash_match(&self, repo: &Path, head: &str, target: &str) -> Option<String> {
            close_ops::find_squash_tree_match(repo, head, target)
        }

        fn squash_qa_anchor(
            &self, repo: &Path, target: &str, window: &Self::ReceiptWindow, task: &Task, head: &str,
        ) -> Option<String> {
            close_ops::squash_receipt_qa_anchor(repo, target, window, task, Some(head))
        }

        fn qa_paths(
            &self, repo: &Path, target: &str, history: &[cas_store::LeaseHistoryEntry], task: &Task, anchor: &str,
        ) -> Option<Vec<String>> {
            let window = close_ops::resolve_task_commit_receipt_window(
                task.created_at, history, close_ops::task_commit_identity(task, Some(anchor.into())),
            );
            close_ops::task_attribution::qa_paths(repo, target, &window, Some(anchor))
        }

        fn content(&self, repo: &Path, target: &str, delivery: &DeliveryRange<'_>) -> DeliveryContent {
            let presence = match delivery.base {
                Some(base) => close_ops::delivery_content_presence_from_base_on_target_for_task(
                    repo, base, delivery.anchor, delivery.shipped, target, delivery.task_id,
                ),
                None => close_ops::delivery_content_presence_on_target_for_task(
                    repo, delivery.shipped, target, delivery.task_id,
                ),
            };
            match presence {
                DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => DeliveryContent::Present,
                DeliveryContentPresence::Dropped { paths } => DeliveryContent::Dropped(paths),
                DeliveryContentPresence::Unknown { .. } => DeliveryContent::Unknown,
            }
        }

        fn prewalk<'a>(&self, repo: &Path, target: &str, deliveries: impl Iterator<Item = DeliveryRange<'a>>) {
            let deliveries: Vec<_> = deliveries.map(|delivery| TaskDeliveryRange {
                base: delivery.base,
                anchor: delivery.anchor,
                shipped: delivery.shipped,
                task_id: delivery.task_id,
            }).collect();
            close_ops::prewalk_task_deliveries(repo, target, &deliveries);
        }

        fn path_reverted(&self, repo: &Path, base: &str, anchor: &str, target: &str, task: &str, path: &str) -> bool {
            close_ops::release_dropped_path_reverted(repo, base, anchor, target, task, path)
        }

        fn generated_output(&self, repo: &Path, path: &str) -> bool {
            close_ops::release_generated_output(repo, path)
        }

        fn has_delivery_source(&self, repo: &Path, base: &str, anchor: &str, task: &str) -> bool {
            close_ops::release_delivery_has_source(repo, base, anchor, task)
        }

        fn drop_review_matches(
            &self, repo: &Path, anchor: &str, target: &str, paths: &[String], reason: &str,
        ) -> bool {
            matches!(close_ops::validated_delivery_drop_review(repo, anchor, target, paths, Some(reason)), Ok(Some(_)))
        }

        fn is_candidate_subject(&self, subject: &str) -> bool {
            subject.starts_with(premerge::CANDIDATE_COMMIT_PREFIX)
        }

        fn prepared_tree(&self, repo: &Path, base: &str, source: &str) -> Option<String> {
            premerge::prepared_merge_tree(repo, base, source)
        }

        fn regenerated_tree(&self, repo: &Path, base: &str, source: &str) -> Result<String, String> {
            premerge::regenerated_merge_tree(repo, base, source)
        }
    }

    impl ReportVerdict for ReportGate {
        fn covered(&self) -> bool {
            ReportGate::covered(self)
        }

        fn approved(&self) -> bool {
            self.approval().is_some()
        }

        fn retire_stale(self, root: &Path) -> Result<(), String> {
            ReportGate::retire_stale(self, root).map(drop)
        }

        fn recheck(&self, conn: &rusqlite::Connection, task: &Task) -> Result<(), &'static str> {
            ReportGate::recheck(self, conn, task, task, task)
        }
    }

    impl ReviewEvidence for Application {
        type Verdict = ReportGate;
        type CloseOutcome = CassyMergeClose;

        fn resolve_agent(&self, agents: &dyn cas_store::AgentStore, token: &str) -> Option<Agent> {
            task::resolve_agent_identity(agents, token)
        }

        fn mechanical(&self, task: &Task, repo: &Path) -> bool {
            tier_for_delivery(task, repo).is_some_and(|decision| decision.tier == VerificationTier::Mechanical)
        }

        fn forces_verifier(&self, task: &Task) -> bool {
            task.labels.iter().any(|label| label == FORCE_VERIFIER_LABEL)
        }

        fn reviewed_delivery(
            &self, root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
        ) -> Result<Option<DeliveryApproval>, String> {
            Ok(premerge::cycle::approved(root, repo, task, anchor, target)?.map(|approval| {
                let _registry_version = approval.registry_version;
                if approval.legacy { DeliveryApproval::Legacy } else { DeliveryApproval::Current }
            }))
        }

        fn read_report(
            &self, conn: &rusqlite::Connection, verification_on: bool, task: &Task,
        ) -> Result<Self::Verdict, String> {
            report_proof::read_report_verdict(conn, verification_on, task, task)
        }

        fn green_ci(&self, repo: &Path, anchor: &str) -> bool {
            delivery_tip_ci_conclusion(anchor, repo) == "success"
        }

        fn release_outcome(&self, outcome: MemberClose) -> Self::CloseOutcome {
            match outcome {
                MemberClose::NotEligible => CassyMergeClose::NotEligible,
                MemberClose::Closed { notice } => CassyMergeClose::Closed { notice },
                MemberClose::AlreadyClosed => CassyMergeClose::AlreadyClosed,
                MemberClose::Held(reason) => CassyMergeClose::Held(reason),
            }
        }

        #[cfg(test)]
        fn before_member_write(&self, task: &str) {
            close_ops::lifecycle_race_hook::fire(task);
        }

        #[cfg(test)]
        fn before_member_cas(&self, task: &str) {
            close_ops::lifecycle_race_hook::fire_before_cas(task);
        }
    }

    #[cfg(test)]
    impl crate::qa_batch::integration::BatchTestEvidence for Application {
        type Candidate = premerge::Candidate;
        type CycleStamp = premerge::cycle::Stamp;
        type Preview = crate::cli::release_automation::ReleasePreview;

        fn ledger_check(&self, path: &Path, task: Option<&Task>) -> crate::qa_ledger::Report {
            super::check(path, task)
        }

        fn ledger_check_task(&self, root: &Path, path: &Path, task: &Task) -> crate::qa_ledger::Report {
            super::check_task(root, path, task)
        }

        fn raw_merge_denial(&self, root: &Path, repo: &Path, role: &str, command: &str) -> Option<String> {
            let input = crate::hooks::HookInput {
                session_id: "raw-production-merge".into(), cwd: repo.display().to_string(),
                hook_event_name: "PreToolUse".into(), tool_name: Some("Bash".into()),
                agent_role: Some(role.into()),
                tool_input: Some(serde_json::json!({"command": command})),
                ..Default::default()
            };
            let output = crate::hooks::handlers::handle_pre_tool_use(&input, Some(root)).unwrap();
            crate::gates::facts::hook_denial(&output).map(str::to_owned)
        }

        fn candidate_prefix(&self) -> &'static str {
            premerge::CANDIDATE_COMMIT_PREFIX
        }

        fn visual_evidence(
            &self, root: &Path, task: &Task, dir: &Path, repo: &Path, head: &str, base: Option<&str>,
        ) -> Result<Vec<PathBuf>, String> {
            task::lifecycle::qa_evidence_gate::check_batch_visual_evidence(root, task, dir, repo, head, base)
        }

        fn cli_has_agent(&self, root: &Path) -> bool {
            crate::mcp::CasCore::for_cli(root.to_path_buf()).get_agent_id().is_ok()
        }

        fn report_proof(&self, root: &Path, task: &Task) -> Result<Option<String>, String> {
            Ok(report_proof::require_report_verdict(root, true, task, task)?.proof_to_record())
        }

        fn current_cycle(
            &self, conn: &rusqlite::Connection, task: &Task, anchor: &str,
        ) -> Result<Option<String>, String> {
            premerge::cycle::current(conn, task, anchor)
        }

        fn preview(
            &self,
            scope: crate::qa_batch::ReleaseScope,
            members: std::collections::BTreeMap<String, Self::CloseOutcome>,
        ) -> Self::Preview {
            crate::cli::release_automation::ReleasePreview::from_members(scope, members)
        }

        fn before_terminal_write(&self, task: &str, hook: impl FnOnce() + Send + 'static) {
            close_ops::lifecycle_race_hook::before_terminal_write(task, hook);
        }

        fn before_terminal_cas(&self, task: &str, hook: impl FnOnce() + Send + 'static) {
            close_ops::lifecycle_race_hook::before_terminal_cas(task, hook);
        }
    }
}
