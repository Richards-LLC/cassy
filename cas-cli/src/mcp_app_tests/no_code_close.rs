//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/no_code_close_tests.rs` that need the `cas` application.
//!
//! GH #1133, #1147, #1151: a no-code task with no commit of its own closes on
//! its portable proof. The worker's lane may end in another task's delivery;
//! that delivery is never measured, parked or anchored as this task's.
use cas_types::{Rule, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::tools::core::task::lifecycle::close_ops::{VerificationSkipReason, lifecycle_race_hook};
use crate::mcp::{CasCore, CasService};
use crate::store::{
    open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    open_worktree_store,
};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, Dependency, DependencyType, TaskRisk, WorkTarget};
use std::path::{Path, PathBuf};

const PROJECT: &str = "cas-no-code-fixture";
const WORKER: &str = "nocode-worker";
const LANE: &str = "factory/nocode-worker";
/// Another task's delivery, named by its task id as factory commits are.
const OTHER: &str = "fix(cas-a0b1): another task's delivery";
pub const PROOF: &str = "https://example.test/deploys/month";

/// cas-3d72: throwaway native-proof workflows are explicitly non-delivery;
/// neither their stale anchor nor the worker's next task may become a merge.
#[tokio::test]
async fn never_merge_workflow_proof_closes_without_foreign_delivery_cas_3d72() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let id = "cas-3d72";
    let proof_branch = "factory/native-macos-proof";
    let standby_branch = "factory/native-macos-standby";
    // Allocating this task's lane inherits the preceding task's content;
    // its only unmerged subject must remain cas-a0b1, never this task's.
    let task_lane = format!("{LANE}-{id}");
    git(repo, &["branch", &task_lane, LANE]);
    assert_eq!(git(repo, &["log", "--format=%s", &format!("main..{task_lane}")]), OTHER);
    git(repo, &["checkout", "-q", "-b", proof_branch, "main"]);
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/proof.yml"), "name: native proof\n").unwrap();
    git(repo, &["add", ".github/workflows/proof.yml"]);
    git(repo, &["commit", "-q", "-m", "test(cas-3d72): throwaway native proof"]);
    let proof_tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", proof_branch]);
    git(repo, &["checkout", "-q", "-b", standby_branch, "main"]);
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/proof.yml"), "name: unused standby\n").unwrap();
    git(repo, &["add", ".github/workflows/proof.yml"]);
    git(repo, &["commit", "-q", "-m", "test(cas-3d72): unused proof standby"]);
    let stale_anchor = git(repo, &["rev-parse", "HEAD"]);
    let product_branch = "factory/contaminated-proof";
    git(repo, &["checkout", "-q", "-b", product_branch, proof_branch]);
    std::fs::write(repo.join("product.rs"), "pub fn product() {}\n").unwrap();
    git(repo, &["add", "product.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-3d72): product content"]);
    // Never-merge workflow proofs still inspect intermediate commits, even
    // though ordinary evidence deliveries are judged by their net diff.
    git(repo, &["rm", "product.rs"]);
    git(repo, &["commit", "-q", "-m", "revert(cas-3d72): product content"]);
    git(repo, &["checkout", "-q", "main"]);

    let mut task = assigned(id, TaskType::Task, "main");
    task.status = TaskStatus::Blocked;
    task.deliverables.factory_branch_anchor = Some(stale_anchor.clone());
    f.put(&task);
    claim(&f, id);
    let mut foreign = assigned("cas-a0b1", TaskType::Bug, "main");
    foreign.status = TaskStatus::AwaitingMerge;
    foreign.deliverables.factory_branch_anchor = Some(f.foreign_tip.clone());
    f.put(&foreign);
    let artifact = f.artifact(id);
    let request = serde_json::json!({
        "action": "close", "id": id,
        "reason": "Native proof accepted; workflow branches are never merged",
        "evidence_only": true, "evidence_only_artifact_path": artifact,
        "evidence_only_reference": format!("never-merge:branch:{proof_branch}"),
    });
    let refused = call(&f.worker, request.clone()).await;
    assert!(refused.contains("EVIDENCE ONLY CLOSE REJECTED"), "{refused}");
    assert!(refused.contains("supervisor"), "{refused}");
    assert_eq!(f.task(id).status, TaskStatus::Blocked, "{refused}");

    // Exercise the ordinary close handler too: its hook must not advertise
    // this shared checkout's other-task HEAD as a recovery commit receipt.
    let refused = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Native proof recorded",
    })).await;
    assert!(refused.contains("[G-59]"), "{refused}");
    assert!(
        !refused.contains(&format!("commit_receipt={}", f.foreign_tip)),
        "a foreign shared HEAD must not be offered as this task's receipt: {refused}"
    );

    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    let mut contaminated = request.clone();
    contaminated["evidence_only_reference"] =
        format!("never-merge:branch:{product_branch}").into();
    let refused = call(&f.supervisor, contaminated).await;
    assert!(refused.contains("EVIDENCE ONLY CLOSE REJECTED"), "{refused}");
    assert!(refused.contains("product.rs"), "{refused}");
    assert_eq!(f.task(id).status, TaskStatus::Blocked, "{refused}");
    let response = call(&f.supervisor, request).await;
    assert_closed_without_lane(&f, id, &response);
    let closed = f.task(id);
    let evidence = closed.deliverables.evidence_only.as_ref().expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
    assert_eq!(evidence.commit_sha, git(repo, &["rev-parse", "origin/main"]));
    assert_eq!(evidence.base_sha, evidence.commit_sha);
    assert!(evidence.reference.starts_with("never-merge:branch:"));
    assert!(closed.deliverables.factory_branch_anchor.is_none());
    assert_eq!(closed.assignee.as_deref(), Some(WORKER));
    assert!(closed.notes.contains(&proof_tip), "{}", closed.notes);
    assert!(closed.notes.contains(&stale_anchor), "{}", closed.notes);
    assert_eq!(git(repo, &["rev-parse", LANE]), f.foreign_tip);
    let unchanged = f.task(&foreign.id);
    assert_eq!(unchanged.status, foreign.status);
    assert_eq!(unchanged.assignee, foreign.assignee);
    assert_eq!(unchanged.deliverables.factory_branch_anchor, foreign.deliverables.factory_branch_anchor);
}

fn git_command(repo: &Path, args: &[&str]) -> crate::bounded_process::Command {
    let mut command = crate::bounded_process::Command::new("git");
    command.args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    command
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_command(repo, args).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub struct Fixture {
    dir: tempfile::TempDir,
    _origin: tempfile::TempDir,
    pub worker: CasService,
    pub supervisor: CasService,
    /// The worker lane's tip: another task's unmerged delivery.
    foreign_tip: String,
}

impl Fixture {
    pub fn cas_dir(&self) -> PathBuf {
        self.dir.path().join(".cas")
    }

    pub fn task(&self, id: &str) -> Task {
        open_task_store(&self.cas_dir()).unwrap().get(id).unwrap()
    }

    pub fn put(&self, task: &Task) {
        let store = open_task_store(&self.cas_dir()).unwrap();
        if store.get(&task.id).is_ok() {
            store.update(task).unwrap();
        } else {
            store.add(task).unwrap();
        }
    }

    fn artifact(&self, task_id: &str) -> PathBuf {
        let path = self
            .dir
            .path()
            .join("durable-artifacts")
            .join(task_id)
            .join("receipt.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "deploy receipt\n").unwrap();
        path
    }
}

pub async fn call(service: &CasService, request: serde_json::Value) -> String {
    let request = serde_json::from_value(request).unwrap();
    service
        .task(Parameters(request))
        .await
        .unwrap()
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A repository whose `target` is on origin and whose worker lane ends in
/// another task's delivery, pushed but not merged; the worker works in a
/// linked worktree on that lane, as a factory worker does.
pub fn fixture(env: &mut TestEnvGuard, target: &str) -> Fixture {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\ndurable-artifacts/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);
    if target != "main" {
        git(repo, &["checkout", "-q", "-b", target]);
        git(repo, &["push", "-q", "origin", target]);
    }
    git(repo, &["checkout", "-q", "-b", LANE, target]);
    std::fs::write(repo.join("other.rs"), "pub fn other() {}\n").unwrap();
    git(repo, &["add", "other.rs"]);
    git(repo, &["commit", "-q", "-m", OTHER]);
    let foreign_tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", LANE]);
    git(repo, &["checkout", "-q", "main"]);

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        format!(
            "[project]\ncanonical_id=\"{PROJECT}\"\n[factory]\nartifacts_root={:?}\n[verification]\nenabled=false\n[qa]\nmode='per_task'\n",
            repo.join("durable-artifacts").display().to_string()
        ),
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    open_task_store(&cas_dir).unwrap().init().unwrap();
    let worker_path = cas_dir.join("worktrees").join(WORKER);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    git(repo, &["worktree", "add", "-q", worker_path.to_str().unwrap(), LANE]);
    std::fs::create_dir_all(worker_path.join(".cas")).unwrap();
    std::fs::write(
        worker_path.join(".cas/config.toml"),
        format!("[project]\ncanonical_id=\"{PROJECT}\"\n"),
    )
    .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "nocode-worker-session".into(),
            WORKER.into(),
            AgentRole::Worker,
        ))
        .unwrap();
    agents
        .register(&Agent::new_with_role(
            "nocode-supervisor-session".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let worker = CasCore::with_daemon(cas_dir.clone(), None, None);
    worker.set_agent_id_for_testing("nocode-worker-session".into());
    let supervisor = CasCore::with_daemon(cas_dir, None, None);
    supervisor.set_agent_id_for_testing("nocode-supervisor-session".into());
    Fixture {
        dir,
        _origin: origin,
        worker: CasService::new(worker, None),
        supervisor: CasService::new(supervisor, None),
        foreign_tip,
    }
}

pub fn assigned(id: &str, task_type: TaskType, target: &str) -> Task {
    let mut task = Task::new(id.into(), format!("no-code {id}"));
    task.task_type = task_type;
    task.status = TaskStatus::InProgress;
    task.assignee = Some(WORKER.into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: target.into(),
    });
    task
}

/// GH #1577/#1430: losing an implementer cannot waive a task's review,
/// and an explicit waiver cannot replace an outstanding proof cycle.
#[tokio::test]
async fn retired_assignee_keeps_required_verification_cas_8826() {
    use cas_store::VerificationStore;
    use cas_types::{Verification, VerificationProvenance, VerificationStatus};
    let mut env = TestEnvGuard::temp_home();
    for identity in ["unregistered", "inactive", "unassigned", "active"] {
        for (prior, override_requested) in [("none", false), ("none", true), ("pending", true), ("error", true), ("legacy-error", true), ("legacy-wait", false)] {
            let f = fixture(&mut env, "main");
            let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
            config.set("verification.enabled", "true").unwrap();
            config.save(&f.cas_dir()).unwrap();
            env.set("CAS_AGENT_ROLE", "supervisor");
            let id = "cas-8826";
            let mut task = assigned(id, TaskType::Bug, "main");
            task.priority = cas_types::Priority(0);
            task.execution_note = Some("no-code".into());
            task.external_ref = Some(PROOF.into());
            f.put(&task);
            let verifications = cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap();
            if prior == "legacy-error" || prior == "legacy-wait" {
                let mut error = Verification::new("ver-prior-error".into(), id.into());
                error.provenance = VerificationProvenance::System;
                if prior == "legacy-wait" {
                    // GH #1712: an earlier attempt's untyped wait, days old, with no typed dispatch.
                    error.status = VerificationStatus::Pending;
                    error.summary = "Dispatch requested - task-verifier subagent must be spawned".into();
                    error.created_at = chrono::Utc::now() - chrono::Duration::minutes(5946);
                } else {
                    error.status = VerificationStatus::Error;
                    error.summary = "Legacy verifier requires supervisor recovery".into();
                }
                cas_store::add_system_verification(&f.cas_dir(), &error).unwrap();
            } else if prior != "none" {
                let dispatch = cas_store::create_verification_dispatch_bound(
                    &f.cas_dir(), id, "nocode-supervisor-session", "nocode-supervisor-session",
                    &cas_types::VerificationProofBoundary::task(),
                    chrono::Utc::now() + chrono::Duration::minutes(10), false,
                ).unwrap();
                if prior == "error" {
                    let mut error = Verification::new("ver-prior-error".into(), id.into());
                    error.status = VerificationStatus::Error;
                    error.summary = "Verifier could not establish the delivery boundary".into();
                    error.provenance = VerificationProvenance::SupervisorDirect;
                    error.agent_id = Some("nocode-supervisor-session".into());
                    error.issuer_agent_id = error.agent_id.clone();
                    error.dispatch_id = Some(dispatch.id.clone());
                    verifications.add(&error).unwrap();
                    let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
                    cas_store::resolve_verification_dispatch_with_conn(
                        &conn, &dispatch.id, "nocode-supervisor-session", None, true,
                    ).unwrap();
                }
            }
            let agents = open_agent_store(&f.cas_dir()).unwrap();
            match identity {
                "unregistered" => agents.unregister("nocode-worker-session").unwrap(),
                "inactive" => {
                    let mut worker = agents.get("nocode-worker-session").unwrap();
                    worker.status = cas_types::AgentStatus::Shutdown;
                    agents.update(&worker).unwrap();
                }
                "unassigned" => { task.assignee = None; f.put(&task); }
                _ => {}
            }
            let identity_request = serde_json::from_value(serde_json::json!({"id": id})).unwrap();
            let state = f.supervisor.inner.compute_verification_skip_reason(&task, &identity_request);
            match identity {
                "unregistered" => assert_eq!(state, VerificationSkipReason::AssigneeUnregistered { assignee: WORKER.into() }),
                "inactive" => assert!(matches!(state, VerificationSkipReason::AssigneeInactive { minutes_stale: Some(_) })),
                "unassigned" => assert_eq!(state, VerificationSkipReason::NoAssignee),
                _ => assert_eq!(state, VerificationSkipReason::None),
            }
            assert!(!state.is_skip(), "identity alone is not waiver authority: {state:?}");
            let response = call(&f.supervisor, serde_json::json!({
                "action":"close", "id":id, "reason":"External repair measured",
                "supervisor_override":override_requested,
            })).await;
            let closed = f.task(id);
            let latest = verifications.get_latest_for_task(id).unwrap();
            let waived = override_requested && prior == "none";
            assert_eq!(closed.status == TaskStatus::Closed, waived,
                "identity={identity} prior={prior} override={override_requested}: {response}");
            if waived {
                let row = latest.expect("explicit waiver is durable");
                assert_eq!(row.status, VerificationStatus::Skipped);
                assert_eq!(row.agent_id.as_deref(), Some("nocode-supervisor-session"));
            } else {
                assert!(latest.is_none_or(|row| row.status != VerificationStatus::Skipped), "{response}");
                assert!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().is_some(), "{response}");
            }
            if prior == "error" || prior == "legacy-error" {
                assert_eq!(verifications.get("ver-prior-error").unwrap().status, VerificationStatus::Error);
            }
        }
    }
}

pub fn claim(f: &Fixture, id: &str) {
    open_agent_store(&f.cas_dir())
        .unwrap()
        .try_claim(id, "nocode-worker-session", 1800, Some("assigned"))
        .unwrap();
}

fn issue_delivery(f: &Fixture, id: &str, target: &str) -> (PathBuf, String) {
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let lane = format!("{LANE}-{id}");
    git(&checkout, &["checkout", "-q", "-b", &lane, target]);
    let mut task = assigned(id, TaskType::Bug, target);
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: lane.clone(),
        base_sha: git(&checkout, &["rev-parse", "HEAD"]),
    });
    f.put(&task);
    claim(f, id);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.update(&agent).unwrap();
    (checkout, lane)
}

async fn park_for_repeat_review_gh2373(f: &Fixture, id: &str, target: &str) {
    let (checkout, lane) = issue_delivery(f, id, target);
    std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
    git(&checkout, &["add", "feature.rs"]);
    git(&checkout, &["commit", "-qm", &format!("feat({id}): implement transition")]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let response = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Transition implemented",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{response}");
}

async fn reject_repeat_review_gh2373(f: &Fixture, id: &str, finding: &str) -> serde_json::Value {
    let owner = "nocode-supervisor-session";
    let dispatch = cas_store::create_verification_dispatch_bound(
        &f.cas_dir(), id, owner, owner, &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    let request = serde_json::json!({
        "action":"add", "task_id":id, "dispatch_id":dispatch.id, "coverage":r#"{"task goal":"findings"}"#, "approach":r#"{"stands":true,"why":"One slip","simplest":"Delete the queue"}"#, "status":"rejected", "summary":finding,
    });
    let response = f.supervisor.verification(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let verdict = cas_store::get_verification_for_dispatch(&f.cas_dir(), &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, cas_types::VerificationStatus::Rejected);
    request
}



#[tokio::test]
async fn repeat_review_admits_repair_without_published_table_cas_09b9() {
    let mut env = TestEnvGuard::temp_home();
    let target = "epic/review-fixture";
    let f = fixture(&mut env, target);
    let repo = f.dir.path();
    git(repo, &["switch", target]);
    std::fs::write(repo.join("inherited.rs"), "pub fn inherited() {}\n").unwrap();
    git(repo, &["add", "inherited.rs"]);
    git(repo, &["commit", "-qm", "fix(cas-dead): inherited work"]);
    git(repo, &["push", "-q", "origin", target]);
    git(repo, &["switch", "main"]);
    let id = "cas-2373";
    env.set("CAS_AGENT_ROLE", "worker");
    park_for_repeat_review_gh2373(&f, id, target).await;
    let original = f.task(id).deliverables;
    let start = original.factory_branch_start.clone().unwrap();
    let work_target = original.work_target.clone().unwrap();
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let source_tip = git(&checkout, &["rev-parse", "HEAD"]);
    git(repo, &["switch", target]);
    std::fs::write(repo.join("next.rs"), "pub fn next() {}\n").unwrap();
    git(repo, &["add", "next.rs"]);
    git(repo, &["commit", "-qm", "fix(cas-beef): next work"]);
    git(repo, &["push", "-q", "origin", target]);
    git(repo, &["switch", "main"]);
    env.set("CAS_AGENT_ROLE", "supervisor");
    reject_repeat_review_gh2373(&f, id, "The abort transition is unreachable").await;
    reject_repeat_review_gh2373(&f, id, "A stale queue can claim the successor").await;
    let parked = f.task(id).deliverables;
    assert_eq!(parked.factory_branch_start.as_ref(), Some(&start));
    assert_eq!(parked.work_target.as_ref(), Some(&work_target));
    assert_eq!(parked.work_target_pinned, original.work_target_pinned);
    call(&f.supervisor, serde_json::json!({
        "action":"request_changes", "id":id, "reason":"approach: keep both mismatches are slips\nCorrect the mismatches",
    })).await;
    let returned = f.task(id);
    assert_eq!(returned.status, TaskStatus::Open);
    assert_eq!(returned.deliverables.work_target.as_ref(), Some(&work_target));
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut registration = agents.get("nocode-worker-session").unwrap();
    registration.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.update(&registration).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    f.worker.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action":"inbox_poll",
    })).unwrap())).await.unwrap();
    call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    call(&f.worker, serde_json::json!({"action":"update", "id":id, "status":"blocked"})).await;
    call(&f.worker, serde_json::json!({"action":"update", "id":id, "status":"open"})).await;
    call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).status, TaskStatus::InProgress);
    assert_eq!(agents.get_lease(id).unwrap().unwrap().agent_id, registration.id);
    assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref(), Some(&start));
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), source_tip);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let receiver_path = f.cas_dir().join("worktrees/target-receiver");
    git(repo, &["worktree", "add", "-q", "-b", "factory/target-receiver", receiver_path.to_str().unwrap(), target]);
    let mut receiver = Agent::new_with_role("target-receiver-session".into(), "target-receiver".into(), AgentRole::Worker);
    receiver.metadata.insert("clone_path".into(), receiver_path.display().to_string());
    agents.register(&receiver).unwrap();
    let receiver_tip = git(&receiver_path, &["rev-parse", "HEAD"]);
    call(&f.supervisor, serde_json::json!({
        "action":"update", "id":id, "proof_scope_fix":true,
        "target_branch":"main", "reason":"Explicit integration target control",
    })).await;
    assert_eq!(f.task(id).deliverables.work_target.as_ref().unwrap().target_branch, "main");
    let refused = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"transfer", "id":id, "to_agent":receiver.name,
        "adopt_branch":true, "supervisor_override":true,
    })).unwrap())).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(f.task(id).assignee.as_deref(), Some(WORKER));
    assert_eq!(git(&receiver_path, &["rev-parse", "HEAD"]), receiver_tip);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), source_tip);
    call(&f.supervisor, serde_json::json!({
        "action":"update", "id":id, "target_branch":target,
    })).await;
    call(&f.supervisor, serde_json::json!({
        "action":"transfer", "id":id, "to_agent":receiver.name,
        "adopt_branch":true, "supervisor_override":true,
    })).await;
    let transferred = f.task(id);
    assert_eq!(transferred.assignee.as_deref(), Some(receiver.name.as_str()));
    assert_eq!(transferred.deliverables.work_target.as_ref(), Some(&work_target));
    let adopted_start = transferred.deliverables.factory_branch_start.unwrap();
    assert_eq!(adopted_start.work_target, work_target);
    assert_eq!(adopted_start.base_sha, start.base_sha);
    assert_eq!(git(&receiver_path, &["rev-parse", "HEAD"]), source_tip);
    let receiver_core = CasCore::with_daemon(f.cas_dir(), None, None);
    receiver_core.set_agent_id_for_testing(receiver.id);
    env.set("CAS_AGENT_ROLE", "worker");
    let receiver_service = CasService::new(receiver_core, None);
    call(&receiver_service, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).status, TaskStatus::InProgress);
    assert_eq!(f.task(id).deliverables.work_target.as_ref(), Some(&work_target));
}

#[tokio::test]
async fn same_file_repeat_rejection_requires_flow_md_at_repark_cas_60ea() {
    use cas_types::{
        FindingReach, FindingTriage, IssueSeverity, ReviewImpact, VerificationIssue,
        VerificationStatus,
    };

    let mut env = TestEnvGuard::temp_home();
    let target = "epic/flow-fixture";
    let blocking = |file: &str, category: &str, problem: &str| VerificationIssue {
        impact: Some(ReviewImpact::Correctness),
        triage: FindingTriage {
            reach: FindingReach::Secondary,
            repro: Some("reproduced in fixture".into()),
            ..FindingTriage::default()
        },
        ..VerificationIssue::new(file.into(), category.into(), problem.into())
    };
    let warning = |file: &str, problem: &str| VerificationIssue {
        impact: Some(ReviewImpact::Improvement),
        severity: IssueSeverity::Warning,
        ..VerificationIssue::new(file.into(), "style".into(), problem.into())
    };
    for case in ["same_file", "different_files", "warnings_only"] {
        let f = fixture(&mut env, target);
        let id = "cas-60ea-repark";
        env.set("CAS_AGENT_ROLE", "worker");
        park_for_repeat_review_gh2373(&f, id, target).await;
        let checkout = f.cas_dir().join("worktrees").join(WORKER);

        env.set("CAS_AGENT_ROLE", "supervisor");
        let issue_sets: [Vec<VerificationIssue>; 2] = match case {
            "same_file" => [
                vec![blocking("feature.rs", "correctness", "Missing guard")],
                vec![blocking("feature.rs", "edge_case", "Reverse transition")],
            ],
            "different_files" => [
                vec![blocking("feature.rs", "correctness", "Missing guard")],
                vec![blocking("other.rs", "correctness", "Unrelated file")],
            ],
            "warnings_only" => [
                vec![warning("feature.rs", "Minor style 1")],
                vec![warning("feature.rs", "Minor style 2")],
            ],
            _ => unreachable!(),
        };
        for (idx, issues) in issue_sets.into_iter().enumerate() {
            let owner = "nocode-supervisor-session";
            let dispatch = cas_store::create_verification_dispatch_bound(
                &f.cas_dir(), id, owner, owner, &cas_types::VerificationProofBoundary::task(),
                chrono::Utc::now() + chrono::Duration::minutes(10), false,
            ).unwrap();
            let summary = if case == "warnings_only" {
                format!("AC1: NOT VERIFIED (round {idx})")
            } else {
                format!("Rejection {idx}")
            };
            let req = serde_json::json!({
                "action": "add",
                "task_id": id,
                "dispatch_id": dispatch.id,
                "coverage":r#"{"task goal":"findings"}"#, "approach":r#"{"stands":true,"why":"One slip","simplest":"Delete the queue"}"#, "status": "rejected",
                "summary": summary,
                "issues": serde_json::to_string(&issues).unwrap(),
            });
            let response = f.supervisor.verification(Parameters(serde_json::from_value(req).unwrap())).await.unwrap();
            assert_ne!(response.is_error, Some(true), "{case}: {response:?}");
            let recorded = cas_store::get_verification_for_dispatch(&f.cas_dir(), &dispatch.id).unwrap().unwrap();
            assert_eq!(recorded.status, VerificationStatus::Rejected, "{case} round {idx}");
            assert_eq!(recorded.blocking_count(), usize::from(case != "warnings_only"), "{case} round {idx}");
        }

        // cas-1182: nothing goes back to the worker until the supervisor rules on
        // the approach, and keeping it needs a reason.
        for reason in ["Fix the defect class", "approach: keep"] {
            let held = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
                "action": "request_changes", "id": id, "reason": reason,
            })).unwrap())).await.unwrap_err();
            assert_eq!(crate::gates::codes_in(&held.message), ["G-172"], "{case}: {held}");
            assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{case}: {reason}");
        }
        let notices = crate::store::open_supervisor_queue_store(&f.cas_dir()).unwrap().poll("nocode-supervisor-session", 20).unwrap();
        assert!(notices.iter().any(|notice| notice.payload.contains("Approach stands: One slip")
            && notice.payload.contains("Simplest safe version: Delete the queue")), "{case}: {notices:?}");
        let req_changes = call(&f.supervisor, serde_json::json!({
            "action": "request_changes", "id": id, "reason": "approach: keep the queue is needed offline\nFix the defect class",
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::Open, "{case}: {req_changes}");
        let prompts = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap().peek_all(50).unwrap();
        let worker_prompt = prompts.iter().rev().find(|row| row.target == WORKER).unwrap();
        assert!(worker_prompt.prompt.contains("FIX_THE_CLASS:"), "{case}: {}", worker_prompt.prompt);
        assert_eq!(worker_prompt.prompt.contains("FLOW.md"), case == "same_file", "{case}: {}", worker_prompt.prompt);

        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut registration = agents.get("nocode-worker-session").unwrap();
        registration.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&registration).unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        f.worker.coordination(Parameters(serde_json::from_value(serde_json::json!({
            "action": "inbox_poll",
        })).unwrap())).await.unwrap();
        let started = call(&f.worker, serde_json::json!({"action": "start", "id": id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{case}: {started}");

        std::fs::write(checkout.join("feature.rs"), format!("pub fn feature() -> &'static str {{ \"{case}\" }}\n")).unwrap();
        git(&checkout, &["add", "feature.rs"]);
        git(&checkout, &["commit", "-qm", &format!("fix({id}): repair {case}")]);
        git(&checkout, &["push", "-q", "origin", "HEAD"]);

        let first_attempt = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Repair delivered",
        })).await;
        if case != "same_file" {
            assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{case}: {first_attempt}");
            continue;
        }

        // Same-file 2nd rejection: refused without FLOW.md.
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{first_attempt}");
        assert_eq!(crate::gates::codes_in(&first_attempt), ["G-184"], "{first_attempt}");
        assert!(first_attempt.contains("FLOW.md"), "{first_attempt}");

        // Negative control: stub FLOW.md without a 3-column table is still refused.
        let evidence_dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
            &f.cas_dir(), &f.task(id),
        ).unwrap();
        std::fs::create_dir_all(&evidence_dir).unwrap();
        let flow_path = evidence_dir.join("FLOW.md");
        std::fs::write(&flow_path, "stub without table\n").unwrap();
        let stub_attempt = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Repair delivered",
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{stub_attempt}");
        assert_eq!(crate::gates::codes_in(&stub_attempt), ["G-184"], "{stub_attempt}");

        // Valid FLOW.md table admits re-park.
        std::fs::write(
            &flow_path,
            "| Outcome | Required result | Code line |\n| --- | --- | --- |\n| 2nd same-file rejection | Refuse re-park | feature.rs:1 |\n",
        ).unwrap();
        let accepted = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Repair delivered",
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{accepted}");
    }
}

/// cas-4b3a2: seven outside reviews rejected one idea and each went back as an
/// uncounted request_changes. The first two reasons here are its own.
#[tokio::test]
async fn a_second_outside_rejection_waits_for_a_ruling_on_the_approach_cas_1182() {
    let mut env = TestEnvGuard::temp_home();
    let target = "epic/outside-review-fixture";
    let mut f = fixture(&mut env, target);
    let id = "cas-1182-outside";
    env.set("CAS_AGENT_ROLE", "worker");
    park_for_repeat_review_gh2373(&f, id, target).await;
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut registration = agents.get("nocode-worker-session").unwrap();
    registration.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.update(&registration).unwrap();
    let first = "Independent data review of d2ed0a7ad1 found the held position replays rows that are not safe to replay, and one permanent fault stalls sync. Switch to retaining and retrying only the failed rows, as in the 2026-12-22 decision note.";
    let second = "Second independent review found losses that mostly need two overlapping pulls. Keep the retry list and make the five changes, A to E, in the latest decision note.";
    let request = |reason: String| f.supervisor.task(Parameters(serde_json::from_value(
        serde_json::json!({"action":"request_changes", "id":id, "reason":reason})).unwrap()));
    let push = |subject: &str| {
        std::fs::write(checkout.join("feature.rs"), format!("pub fn feature() {{}} // {subject}\n")).unwrap();
        git(&checkout, &["add", "feature.rs"]);
        git(&checkout, &["commit", "-qm", &format!("fix({id}): {subject}")]);
        git(&checkout, &["push", "-q", "origin", "HEAD"]);
    };
    let close = || call(&f.worker, serde_json::json!({"action":"close", "id":id, "reason":"Repair delivered"}));
    // A first rejection goes back as before, and red CI rejects nothing.
    for (reason, repair) in [(first, "retry only the failed rows"), ("Lane CI red: fix the lint and re-park for review.", "fix the lint")] {
        env.set("CAS_AGENT_ROLE", "supervisor");
        request(reason.into()).await.unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        f.worker.coordination(Parameters(serde_json::from_value(serde_json::json!({"action":"inbox_poll"})).unwrap())).await.unwrap();
        call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        push(repair);
        let parked = close().await;
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{parked}");
    }
    env.set("CAS_AGENT_ROLE", "supervisor");
    let held = request(second.into()).await.unwrap_err();
    assert_eq!(crate::gates::codes_in(&held.message), ["G-172"], "{held}");
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge);

    // The second review sees the first rejection, what repaired it, and the two questions.
    let prompt = crate::mcp::tools::core::workflow::premerge_verification::automatic::independent_prompt(&CasCore::with_daemon(f.cas_dir(), None, None), &f.task(id)).unwrap();
    let inputs = prompt.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("review").is_some()).unwrap();
    let earlier = inputs["review"]["earlier_reviews"].as_array().unwrap();
    assert_eq!(earlier.len(), 1, "{earlier:?}");
    assert_eq!(earlier[0]["summary"], first);
    assert!(earlier[0]["repair"].as_str().unwrap().contains("retry only the failed rows"), "{earlier:?}");
    assert!(prompt.contains(crate::mcp::tools::core::workflow::premerge_verification::automatic::APPROACH_REVIEW));

    // Once recorded, that rejection holds the next version whoever moves it:
    // the daemon following the push, the supervisor's merge or the worker's close.
    reject_repeat_review_gh2373(&f, id, "The kept row overwrites a newer one").await;
    for mut agent in agents.list(None).unwrap() {
        agent.factory_session = Some("approach-fixture".into());
        agents.update(&agent).unwrap();
    }
    push("a third version");
    let third = git(&checkout, &["rev-parse", "HEAD"]);
    let follow = || crate::factory_delivery_wake::follow_parked_pushes(&f.cas_dir(), "approach-fixture").unwrap();
    let state = || (f.task(id).deliverables.factory_branch_anchor,
        cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().map(|dispatch| (dispatch.id, dispatch.state)));
    let held = state();
    follow();
    follow();
    assert_eq!(state(), held);
    let told = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap().peek_all(50).unwrap().into_iter()
        .filter(|row| row.target == WORKER && row.summary.as_deref().is_some_and(|summary| summary.contains("ruling"))).count();
    assert_eq!(told, 1, "the worker hears once that its push waits");
    let supervisor = CasCore::with_daemon(f.cas_dir(), None, None);
    supervisor.set_agent_id_for_testing("nocode-supervisor-session".into());
    let unmerged = supervisor.worktree_merge(&format!("{LANE}-{id}"), false, Some(id), false, Some(false), false, None).await.unwrap_err();
    assert_eq!(crate::gates::codes_in(&unmerged.message), ["G-172"], "{unmerged}");
    assert_eq!(state(), held);
    env.set("CAS_AGENT_ROLE", "worker");
    let refused = close().await;
    assert_eq!(crate::gates::codes_in(&refused), ["G-172"], "{refused}");
    assert_eq!(state(), held);

    // The ruling releases the same push, and nothing announces a hold again.
    env.set("CAS_AGENT_ROLE", "supervisor");
    supervisor.cas_task_notes(Parameters(crate::mcp::tools::TaskNotesRequest {
        id: id.into(), note_type: "decision".into(), note: "approach: simplify".into(), reason: None, supervisor_override: None,
    })).await.unwrap();
    assert!(crate::mcp::tools::core::task::repeat_review::settle(&f.cas_dir(), id).unwrap().is_none());
    follow();
    assert_eq!(state().0, Some(third));

    // cas-0473: a third rejection ends `keep`, also when only the return's own
    // reason records it. The ruling on the second does not answer it.
    f.supervisor = CasService::new(supervisor, None);
    let owner = "nocode-supervisor-session";
    cas_store::create_verification_dispatch_bound(&f.cas_dir(), id, owner, owner, &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
    let refused = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"request_changes", "id":id, "reason":"approach: keep the list is needed\nThird review: fix the overwrite",
    })).unwrap())).await.unwrap_err();
    assert_eq!(crate::gates::codes_in(&refused.message), ["G-172"], "{refused}");
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge);
    let rule = |note: &str| call(&f.supervisor, serde_json::json!({"action":"notes", "id":id, "note_type":"decision", "notes":note}));
    let held = || crate::mcp::tools::core::task::repeat_review::settle(&f.cas_dir(), id).unwrap().is_some();
    // The operator's own reply allows `keep` for the rejections before it, not for the next one.
    let reply = || super::memory_lifecycle_regressions::policy_operator_message(f.dir.path(), "yes, one more round");
    let keep = |message: i64| format!("approach: keep the list is needed operator #{message}");
    let early = reply();
    reject_repeat_review_gh2373(&f, id, "The third version still overwrites a newer row").await;
    rule("approach: keep the list is needed").await;
    rule(&keep(early)).await;
    assert!(held(), "keep alone, or on a reply older than the third rejection");
    let allowed = reply();
    rule(&keep(allowed)).await;
    assert!(!held(), "keep on a reply newer than the rejection");
    reject_repeat_review_gh2373(&f, id, "The fourth version drops a row").await;
    rule(&keep(allowed)).await;
    assert!(held(), "the next rejection needs a new reply");
    rule("approach: drop").await;
    assert!(!held(), "drop needs no operator");
    // An approval starts the count again.
    let mut approved = cas_types::Verification::new("ver-0473-approved".into(), id.into());
    approved.status = cas_types::VerificationStatus::Approved;
    CasCore::with_daemon(f.cas_dir(), None, None).open_verification_store().unwrap().add(&approved).unwrap();
    reject_repeat_review_gh2373(&f, id, "The approved version misses an index").await;
    assert!(held());
    rule("approach: keep the index is one line").await;
    assert!(!held(), "keep on the first rejection after an approval");
}

/// cas-200efa20: without a factory no supervisor can rule, so the session that
/// owns the task does. A factory worker's own note still settles nothing.
#[tokio::test]
async fn a_session_without_a_factory_rules_on_its_own_repeated_rejections_cas_200efa20() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let config = f.cas_dir().join("config.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap().replace("enabled=false", "enabled=true")).unwrap();
    env.remove("CAS_FACTORY_MODE");
    env.remove("CAS_FACTORY_SESSION");
    env.remove("CAS_AGENT_ROLE");
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    for id in ["nocode-worker-session", "nocode-supervisor-session"] { agents.unregister(id).unwrap(); }
    let session = |name: &str| {
        agents.register(&Agent::new(format!("{name}-session"), name.into())).unwrap();
        let core = CasCore::with_daemon(f.cas_dir(), None, None);
        core.set_agent_id_for_testing(format!("{name}-session"));
        CasService::new(core, None)
    };
    let solo = session("solo");
    call(&solo, serde_json::json!({"action":"create", "title":"Repair the list", "task_type":"bug", "risk":"none"})).await;
    let id = &open_task_store(&f.cas_dir()).unwrap().list(None).unwrap()[0].id;
    call(&solo, serde_json::json!({"action":"start", "id":id})).await;
    std::fs::write(repo.join("feature.rs"), "pub fn feature() {}\n").unwrap();
    git(repo, &["add", "feature.rs"]);
    git(repo, &["commit", "-qm", &format!("fix({id}): repair")]);
    git(repo, &["push", "-q", "origin", "main"]);
    let tip = git(repo, &["rev-parse", "HEAD"]);

    let verdicts = CasCore::with_daemon(f.cas_dir(), None, None).open_verification_store().unwrap();
    let reject = |round: &str| {
        let mut verdict = cas_types::Verification::new(format!("ver-200e-{round}"), id.clone());
        verdict.status = cas_types::VerificationStatus::Rejected;
        verdicts.add(&verdict).unwrap();
    };
    let close = async |by: &CasService| {
        match by.task(Parameters(serde_json::from_value(serde_json::json!({"action":"close", "id":id, "commit_receipt":tip, "reason":"Repair delivered"})).unwrap())).await {
            Ok(result) => format!("{:?}", result.content),
            Err(error) => error.message.to_string(),
        }
    };
    let rule = async |by: &CasService, note: &str| call(by, serde_json::json!({"action":"notes", "id":id, "note_type":"decision", "notes":note})).await;
    reject("1");
    reject("2");
    // A worker that lost its environment is still a worker on its own record.
    let ordinary = agents.get("solo-session").unwrap();
    for (role, session) in [(AgentRole::Worker, None), (AgentRole::Standard, Some("factory-a".to_string()))] {
        let mut worker = ordinary.clone();
        worker.role = role;
        worker.factory_session = session;
        agents.unregister("solo-session").unwrap();
        agents.register(&worker).unwrap();
        rule(&solo, "approach: simplify").await;
        let refused = close(&solo).await;
        assert!(crate::gates::codes_in(&refused).contains(&"G-172"), "{role}: {refused}");
    }
    agents.unregister("solo-session").unwrap();
    agents.register(&ordinary).unwrap();

    let held = |refused: String, choices: &[&str]| {
        assert_eq!(crate::gates::codes_in(&refused), ["G-172"], "{refused}");
        assert!(!refused.to_lowercase().contains("supervisor"), "{refused}");
        for choice in choices { assert!(refused.contains(&format!("approach: {choice}")), "{refused}"); }
    };
    held(close(&solo).await, &["keep <why", "simplify", "drop"]);
    rule(&solo, "approach: keep the list is needed").await;
    let reviewed = close(&solo).await;
    assert_eq!(crate::gates::codes_in(&reviewed), ["G-68"], "a normal review: {reviewed}");
    reject("3");
    rule(&solo, "approach: keep the list is needed").await;
    held(close(&solo).await, &["simplify", "drop"]);
    // A later session rules only once the first has ended and no supervisor is live.
    let next = session("next");
    rule(&next, "approach: simplify").await;
    held(close(&next).await, &["simplify", "drop"]);
    agents.unregister("solo-session").unwrap();
    agents.register(&Agent::new_with_role("live-supervisor".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    rule(&next, "approach: simplify").await;
    let refused = close(&next).await;
    assert!(refused.contains("SUPERVISOR DECISION"), "{refused}");
    agents.unregister("live-supervisor").unwrap();
    held(close(&next).await, &["simplify", "drop"]);
    rule(&next, "approach: simplify").await;
    let reviewed = close(&next).await;
    assert_eq!(crate::gates::codes_in(&reviewed), ["G-68"], "a normal review: {reviewed}");
}

/// Ordinary parks must make all close-reason proof portable before handing
/// the delivery to a verifier on another machine (cas-dae1).
#[tokio::test(flavor = "multi_thread")]
async fn ordinary_park_requires_every_cited_local_proof_cas_dae1() {
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use wiremock::matchers::{body_partial_json, method, path};
    let mut env = TestEnvGuard::temp_home();
    for state in ["upload-failed", "missing", "published", "cited-copy"] {
        let f = fixture(&mut env, "main");
        let server = MockServer::start().await;
        std::fs::write(f.cas_dir().join("cloud.json"), serde_json::json!({
            "endpoint": server.uri(), "token": "fixture-token"
        }).to_string()).unwrap();
        let id = "cas-dae1";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        std::fs::write(checkout.join(".gitignore"), ".cas/\ndurable-artifacts/\ntarget/\n").unwrap();
        std::fs::write(checkout.join("own.md"), "delivery\n").unwrap();
        git(&checkout, &["add", ".gitignore", "own.md"]);
        git(&checkout, &["commit", "-qm", "docs(cas-dae1): owned delivery"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let capture = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
            &f.cas_dir(), &f.task(id),
        ).unwrap().join("capture.txt");
        let log = checkout.join("target/run.log");
        let mut files = vec![capture.clone(), log.clone()];
        if state == "cited-copy" {
            // The capture is not in the ledger, but the close reason cites it.
            // Its presence in the directory scan must not leave it optional.
            let root = capture.parent().unwrap();
            files.extend([root.join("LEDGER.md"), root.join("base.txt")]);
        }
        for (index, file) in files.iter().enumerate() {
            if state != "missing" {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                let body = if file.file_name().unwrap() == "LEDGER.md" {
                    "schema: 2\ncovers: cas-dae1\ncells=1; PASS=1; FAIL=0; NOT EXERCISED=0; NOT A ROUTE=0\nlabels: fixture=1\n\n| id | cell | expected | observed | verdict | label | evidence path | defect task |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n| M01 | probe | ok [source: own.md:1] | terminal: ok | PASS | fixture | base.txt | - |\n".to_string()
                } else { format!("proof {index}\n") };
                std::fs::write(file, body).unwrap();
            }
            let name = file.file_name().unwrap().to_str().unwrap();
            let response = if index < 2 && matches!(state, "upload-failed" | "cited-copy") {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "artifact_id": format!("cloud-{index}"),
                    "upload_url": format!("{}/blob/{index}", server.uri()), "required_headers": {}
                }))
            };
            Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                .and(body_partial_json(serde_json::json!({"name": name})))
                .respond_with(response).mount(&server).await;
            Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
                .respond_with(ResponseTemplate::new(200)).mount(&server).await;
            Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
                .mount(&server).await;
        }
        let reply = call(&f.worker, serde_json::json!({
            "action": "close", "id": id,
            "reason": format!("PASS proof=`{}` log=target/run.log", capture.display()),
        })).await;
        let task = f.task(id);
        if state == "published" {
            assert_eq!(task.status, TaskStatus::AwaitingMerge, "{reply}");
            let records = cas_store::SqliteArtifactStore::open(&f.cas_dir())
                .unwrap().list_for_task(id).unwrap();
            assert_eq!(records.len(), 2);
            assert!(records.iter().all(|artifact| artifact.status == "committed"));
            let manifest: serde_json::Value = task.notes.lines().find_map(|line| {
                serde_json::from_str(line.strip_prefix("EVIDENCE_SYNC: ")?).ok()
            }).expect("portable paths recorded for the peer");
            assert_eq!(manifest["files"].as_array().unwrap().len(), 2);
        } else {
            assert_eq!(task.status, TaskStatus::InProgress, "{state}: {reply}");
            assert!(reply.contains("EVIDENCE PUBLICATION INCOMPLETE"), "{reply}");
            for name in ["capture.txt", "run.log"] {
                assert!(reply.contains(name), "unpublished {name}: {reply}");
            }
            assert!(task.deliverables.parked_branch.is_none());
        }
    }
}

/// cas-7c35 (GH #2322, #2371): a re-park through the real close handler on a
/// task that already carries an older evidence summary replaces that summary,
/// keeps unrelated history, and never requires a file for prose naming target.
#[tokio::test(flavor = "multi_thread")]
async fn repark_replaces_older_evidence_summary_cas_7c35() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-7c35";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    std::fs::write(checkout.join("own.md"), "delivery\n").unwrap();
    git(&checkout, &["add", "own.md"]);
    git(&checkout, &["commit", "-qm", "docs(cas-7c35): owned delivery"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
        &f.cas_dir(), &f.task(id),
    ).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("capture.txt"), b"").unwrap();
    let mut task = f.task(id);
    task.notes = format!("{}\n\n[2026-11-23 23:00] keep this decision\n\n[2026-11-23 23:01] Evidence synced for review on the merge owner\nEVIDENCE_SYNC: {{\"machine_id\":\"m\",\"root\":\"/old-root\",\"files\":[],\"strict\":false}}\nFiles: 0; optional not published: 0; required not published: 0; excluded trees: 0. Full report: evidence-sync-report.json", task.notes);
    f.put(&task);
    assert!(!checkout.join("target").exists());
    let reply = call(&f.worker, serde_json::json!({
        "action": "close", "id": id,
        "reason": "PASS docs only: merged epic target into the delivery; target/owner unchanged.",
    })).await;
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::AwaitingMerge, "{reply}");
    assert_eq!(task.notes.lines().filter(|line| line.starts_with("EVIDENCE_SYNC: ")).count(), 1, "{}", task.notes);
    assert!(!task.notes.contains("/old-root"), "{}", task.notes);
    assert!(task.notes.contains("keep this decision"), "{}", task.notes);
}

/// cas-6897 (GH #2442): a no-code close that supplies its portable proof inline
/// parks although its own evidence publication advanced the task clock, while a
/// scope or ownership change that lands before the park write still refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn inline_no_code_park_survives_its_own_evidence_sync_gh2442() {
    let mut env = TestEnvGuard::temp_home();
    for concurrent in [None, Some("scope"), Some("owner")] {
        let f = fixture(&mut env, "main");
        let id = "cas-2442";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        let mut declared = f.task(id);
        declared.execution_note = Some("no-code".into());
        f.put(&declared);
        std::fs::write(checkout.join("runbook.md"), "deploy runbook\n").unwrap();
        git(&checkout, &["add", "runbook.md"]);
        git(&checkout, &["commit", "-qm", "docs(cas-2442): deploy runbook"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
            &f.cas_dir(), &f.task(id),
        ).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("capture.txt"), b"").unwrap();
        if let Some(change) = concurrent {
            let root = f.cas_dir();
            lifecycle_race_hook::before_park(id, move || {
                let store = open_task_store(&root).unwrap();
                let mut task = store.get(id).unwrap();
                match change {
                    "scope" => task.proof_targets = vec!["corrected::scope".into()],
                    _ => task.assignee = Some("another-worker".into()),
                }
                store.update(&task).unwrap();
            });
        }
        let reply = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "external_ref": PROOF,
            "reason": "PASS runbook delivered; no code changed.",
        })).await;
        let task = f.task(id);
        match concurrent {
            None => {
                assert_eq!(task.status, TaskStatus::AwaitingMerge, "{reply}");
                assert_eq!(task.external_ref.as_deref(), Some(PROOF), "the close's own proof is kept");
                assert_eq!(task.notes.lines().filter(|line| line.starts_with("EVIDENCE_SYNC: ")).count(), 1);
            }
            Some(change) => {
                assert!(reply.contains("PARK REFUSED"), "{change}: {reply}");
                assert_eq!(task.status, TaskStatus::InProgress, "{change}: {reply}");
                assert_eq!(task.proof_targets == ["corrected::scope"], change == "scope", "{change}");
                assert_eq!(task.assignee.as_deref() == Some("another-worker"), change == "owner", "{change}");
            }
        }
    }
}

/// cas-fd1c (GH #2212): a no-code delivery with a portable external_ref, whose
/// bundle files an earlier publication already receipted, parks through the
/// real close handler without uploading those files again, and the nested raw
/// and private request tree nothing cites is listed, never published.
#[tokio::test(flavor = "multi_thread")]
async fn no_code_park_reuses_published_bundle_and_skips_nested_raw_files_gh2212() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let server = MockServer::start().await;
    std::fs::write(f.cas_dir().join("cloud.json"), serde_json::json!({
        "endpoint": server.uri(), "token": "fixture-token"
    }).to_string()).unwrap();
    let id = "cas-2212";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    // The no-code declaration and its portable proof are recorded on the task.
    let mut declared = f.task(id);
    declared.execution_note = Some("no-code".into());
    declared.external_ref = Some(PROOF.into());
    f.put(&declared);
    std::fs::write(checkout.join(".gitignore"), ".cas/\ndurable-artifacts/\ntarget/\n").unwrap();
    std::fs::write(checkout.join("runbook.md"), "deploy runbook\n").unwrap();
    git(&checkout, &["add", ".gitignore", "runbook.md"]);
    git(&checkout, &["commit", "-qm", "docs(cas-2212): deploy runbook"]);
    git(&checkout, &["push", "-q", "origin", &lane]);

    let dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
        &f.cas_dir(), &f.task(id),
    ).unwrap();
    let write = |name: &str, body: &str| {
        let file = dir.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
        file
    };
    let published = [write("captures.log", "captures: ok\n"), write("private-map.json", "{\"map\":1}\n")];
    let summary = write("summary.md", "deployed\n");
    for index in 0..40 {
        write(&format!("raw/requests/{index:04}.json"), &format!("{{\"request\":{index}}}\n"));
    }
    write("raw/private/map.json", "{\"private\":true}\n");

    // Cloud accepts each file once by name; the bundle files are published
    // before the close, so durable committed receipts exist for them.
    for (index, name) in ["captures.log", "private-map.json", "summary.md"].into_iter().enumerate() {
        Mock::given(method("POST")).and(path("/api/artifacts/begin"))
            .and(body_partial_json(serde_json::json!({"name": name})))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"),
                "upload_url": format!("{}/blob/{index}", server.uri()), "required_headers": {}
            }))).mount(&server).await;
        Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
            .respond_with(ResponseTemplate::new(200)).mount(&server).await;
        Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
            .mount(&server).await;
    }
    let root = f.cas_dir();
    let (task_id, bundle) = (id.to_string(), published.to_vec());
    let receipts: Vec<String> = tokio::task::spawn_blocking(move || {
        let config = crate::config::Config::load(&root).unwrap_or_default();
        let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
        let store = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let context = crate::artifacts::PublishContext {
            store: &store,
            roots: crate::artifacts::paths::PublishRoots::new(&root, &base, &task_id),
            task_id: task_id.clone(), cloud: crate::artifacts::cloud_client(&root),
        };
        bundle.iter().map(|file| {
            let artifact = crate::artifacts::publish(&context, file).unwrap().artifact;
            assert_eq!(artifact.status, "committed");
            artifact.id
        }).collect()
    }).await.unwrap();
    let before = server.received_requests().await.unwrap().len();

    let reply = call(&f.worker, serde_json::json!({
        "action": "close", "id": id,
        "reason": format!("PASS bundle `{}` summary `{}`", published[0].display(), summary.display()),
    })).await;
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::AwaitingMerge, "{reply}");

    let uploads: Vec<serde_json::Value> = server.received_requests().await.unwrap()[before..].iter()
        .filter(|request| request.url.path() == "/api/artifacts/begin")
        .map(|request| serde_json::from_slice(&request.body).unwrap()).collect();
    assert_eq!(uploads.len(), 1, "only the unpublished summary uploads: {uploads:?}");
    assert_eq!(uploads[0]["name"], "summary.md");
    let store = cas_store::SqliteArtifactStore::open(&f.cas_dir()).unwrap();
    let records = store.list_for_task(id).unwrap();
    assert_eq!(records.len(), 3, "the bundle receipts are reused, the raw tree is not published");
    for (file, receipt) in published.iter().zip(&receipts) {
        let name = file.file_name().unwrap().to_str().unwrap();
        assert_eq!(records.iter().filter(|record| record.name == name).map(|record| &record.id).collect::<Vec<_>>(), [receipt]);
    }
    assert!(records.iter().all(|record| !record.name.ends_with(".json") || record.name == "private-map.json"));
    let manifest: serde_json::Value = task.notes.lines().find_map(|line| {
        serde_json::from_str(line.strip_prefix("EVIDENCE_SYNC: ")?).ok()
    }).expect("portable paths recorded for the peer");
    let mut files: Vec<&str> = manifest["files"].as_array().unwrap().iter()
        .map(|file| file["name"].as_str().unwrap()).collect();
    files.sort();
    assert_eq!(files, ["captures.log", "private-map.json", "summary.md"]);
}

#[tokio::test]
async fn own_contextual_task_mention_can_park_gh1496() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-eddf";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n// collection exemption\n").unwrap();
    git(&checkout, &["add", "own.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-eddf): own delivery"]);
    std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
    git(&checkout, &["commit", "-qam", "chore: leave cas-3094 typed collection exemptions to epic owner"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Own delivery ready",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{response}");
    assert!(!response.contains("foreign commit"), "{response}");
}

#[tokio::test]
async fn integrated_squash_receipt_survives_large_source_history_gh1454() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-5a43";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    for _ in 0..201 {
        git(&checkout, &["commit", "-q", "--allow-empty", "-m", "inherited history"]);
    }
    std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
    git(&checkout, &["add", "own.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-5a43): own delivery"]);
    let anchor = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let repo = f.dir.path();
    git(repo, &["merge", "-q", "--squash", &lane]);
    git(repo, &["commit", "-qm", "fix(cas-5a43): integrated squash"]);
    let receipt = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let mut task = f.task(id);
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some(lane);
    task.deliverables.factory_branch_anchor = Some(anchor);
    f.put(&task);
    let response = call(&f.supervisor, serde_json::json!({
        "action": "close", "id": id, "reason": "Recover integrated squash",
        "commit_receipt": receipt,
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Closed, "{response}");
}

/// GH #1442: task A parks and lands as a squash; the worker then commits task
/// B on top of A, with A's tip as B's start base. A's merged receipt still
/// closes A, whether B shares A's lane or A's merged lane was deleted.
#[tokio::test]
async fn merged_receipt_closes_after_next_task_commits_gh1442() {
    let mut env = TestEnvGuard::temp_home();
    for shared_lane in [true, false] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let id = "cas-a0a0";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        std::fs::write(checkout.join("a.rs"), "pub fn a() {}\n").unwrap();
        git(&checkout, &["add", "a.rs"]);
        git(&checkout, &["commit", "-qm", "fix(cas-a0a0): delivery A"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let a_tip = git(&checkout, &["rev-parse", "HEAD"]);
        let parked = call(&f.worker, serde_json::json!({"action":"close", "id":id, "reason":"Delivery A ready"})).await;
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{parked}");
        git(repo, &["merge", "-q", "--squash", &lane]);
        git(repo, &["commit", "-qm", "fix(cas-a0a0): delivery A (#1)"]);
        let receipt = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["push", "-q", "origin", "main"]);
        let b_lane = if shared_lane { lane.clone() } else { format!("{LANE}-cas-b0b0") };
        if !shared_lane {
            git(&checkout, &["checkout", "-q", "-b", &b_lane]);
        }
        let mut b = assigned("cas-b0b0", TaskType::Bug, "main");
        b.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: b.deliverables.work_target.clone().unwrap(),
            assignee: WORKER.into(), branch: b_lane.clone(), base_sha: a_tip,
        });
        f.put(&b);
        std::fs::write(checkout.join("b.rs"), "pub fn b() {}\n").unwrap();
        git(&checkout, &["add", "b.rs"]);
        git(&checkout, &["commit", "-qm", "fix(cas-b0b0): delivery B"]);
        git(&checkout, &["push", "-q", "origin", &b_lane]);
        let caller = if shared_lane { &f.worker } else {
            git(repo, &["branch", "-D", &lane]);
            git(repo, &["push", "-q", "origin", "--delete", &lane]);
            &f.supervisor
        };
        let response = call(caller, serde_json::json!({
            "action":"close", "id":id, "reason":"Delivery A merged",
            "commit_receipt": receipt, "supervisor_override": !shared_lane,
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::Closed, "shared_lane={shared_lane}: {response}");
        assert_eq!(f.task("cas-b0b0").status, TaskStatus::InProgress);
    }
}

#[tokio::test]
async fn explicit_staging_scope_fix_survives_epic_child_close_gh1452() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "staging");
    let repo = f.dir.path();
    git(repo, &["branch", "epic/child-target", "staging"]);
    git(repo, &["push", "-q", "origin", "epic/child-target"]);
    let id = "cas-ea89";
    let (checkout, lane) = issue_delivery(&f, id, "epic/child-target");
    let mut epic = assigned("cas-cca7", TaskType::Epic, "staging");
    epic.assignee = None;
    epic.branch = Some("epic/child-target".into());
    f.put(&epic);
    open_task_store(&f.cas_dir()).unwrap().add_dependency(&Dependency::new(
        id.into(), epic.id, DependencyType::ParentChild,
    )).unwrap();
    std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
    git(&checkout, &["add", "own.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-ea89): own delivery"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    git(repo, &["checkout", "-q", "staging"]);
    git(repo, &["merge", "-q", "--squash", &lane]);
    git(repo, &["commit", "-qm", "fix(cas-ea89): integrated squash"]);
    let receipt = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", "staging"]);
    let updated = call(&f.supervisor, serde_json::json!({
        "action": "update", "id": id, "proof_scope_fix": true,
        "target_branch": "staging", "reason": "Delivery intentionally integrated into staging",
    })).await;
    assert!(updated.contains("staging"), "{updated}");
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Delivery integrated into chosen target",
        "commit_receipt": receipt,
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Closed, "{response}");
}

/// The task closed on its proof and nothing of the lane was attributed to it.
fn assert_closed_without_lane(f: &Fixture, id: &str, response: &str) {
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::Closed, "{response}");
    assert!(
        !response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff) && !response.contains("DELIVERY BRANCH UNRESOLVED"),
        "{response}"
    );
    assert_ne!(
        task.deliverables.factory_branch_anchor.as_deref(),
        Some(f.foreign_tip.as_str()),
        "another task's delivery must never become this task's anchor"
    );
    assert!(
        task.deliverables.parked_branch.is_none(),
        "{:?}",
        task.deliverables.parked_branch
    );
}

/// cas-255b: a worker-created helper never allocated a lane or delivered code.
/// HEAD happens to be a previous UI merge; that is not the helper's delivery.
#[tokio::test]
async fn empty_helper_closes_without_qa_or_factory_branch_cas_255b() {
    let mut env = TestEnvGuard::temp_home();
    for lane_exists in [true, false] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        std::fs::write(worker_path.join("app.css"), "body { color: red; }\n").unwrap();
        git(&worker_path, &["add", "app.css"]);
        git(&worker_path, &["commit", "-q", "-m", OTHER]);
        git(repo, &["merge", "-q", "--no-ff", LANE, "-m", "Merge earlier UI delivery"]);
        git(repo, &["push", "-q", "origin", "main"]);
        if !lane_exists {
            git(repo, &["worktree", "remove", "--force", worker_path.to_str().unwrap()]);
            git(repo, &["branch", "-D", LANE]);
            git(repo, &["push", "-q", "origin", "--delete", LANE]);
        }
        let id = "cas-255b";
        let mut helper = assigned(id, TaskType::Task, "main");
        helper.title = "Own the iOS simulator".into();
        f.put(&helper);
        claim(&f, id);
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        // A real exact-task verdict still binds this undeclared helper;
        // only a fresh no-delivery declaration may waive its delivery gates.
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.cas_dir(), id, "nocode-worker-session", "nocode-supervisor-session",
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let pending = call(
            &f.worker,
            serde_json::json!({
                "action": "close", "id": id, "reason": "Simulator released",
                "no_delivery": true,
            }),
        ).await;
        assert!(pending.contains("VERIFICATION"), "{pending}");
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{pending}");
        let mut verdict = cas_types::Verification::approved(
            "ver-empty-helper".into(), id.into(), "Simulator released; no code delivered".into(),
        );
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("nocode-supervisor-session".into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        use cas_store::VerificationStore;
        cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(
            &conn, &dispatch.id, "nocode-supervisor-session", None, true,
        ).unwrap();
        let ordinary = call(
            &f.worker,
            serde_json::json!({"action": "close", "id": id, "reason": "Simulator released"}),
        ).await;
        assert_ne!(
            f.task(id).status, TaskStatus::Closed,
            "empty measurements and an earlier declaration must not waive an ordinary close: {ordinary}"
        );
        let missing_reason = call(
            &f.worker,
            serde_json::json!({"action": "close", "id": id, "no_delivery": true}),
        ).await;

        assert_ne!(f.task(id).status, TaskStatus::Closed, "{missing_reason}");
        let conflict = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Simulator released",
            "no_delivery": true, "execution_note": "no-code", "external_ref": PROOF,
        })).await;

        assert!(f.task(id).execution_note.is_none());

        // Deleted branches or an empty current range cannot erase a prior
        // delivery. Restore the original row so the valid retry is unchanged.
        let mut original = f.task(id);
        let mut historical = original.clone();
        historical.deliverables.historical_factory_branch_anchors.push(f.foreign_tip.clone());
        f.put(&historical);
        let recorded = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Simulator released", "no_delivery": true,
        })).await;
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{recorded}");
        // Without a baseline, naming the current row replaces all of it (cas-d209).
        original.baseline = Default::default();
        open_task_store(&f.cas_dir()).unwrap().update_if_current(&original, &f.task(id)).unwrap();
        let broken_ref = repo.join(".git/refs/heads").join(format!("{LANE}-{id}"));
        std::fs::create_dir_all(broken_ref.parent().unwrap()).unwrap();
        std::fs::write(&broken_ref, "unreadable-object\n").unwrap();
        let unknown = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Simulator released", "no_delivery": true,
        })).await;
        assert_ne!(f.task(id).status, TaskStatus::Closed, "unknown Git state is not absence: {unknown}");
        std::fs::remove_file(broken_ref).unwrap();
        if lane_exists {
            std::fs::write(worker_path.join("app.css"), "body { color: purple; }\n").unwrap();
            let dirty = call(&f.worker, serde_json::json!({
                "action": "close", "id": id, "reason": "Simulator released", "no_delivery": true,
            })).await;
            assert!(dirty.contains("UNCOMMITTED WORK"), "{dirty}");
            assert_ne!(f.task(id).status, TaskStatus::Closed, "{dirty}");
            git(&worker_path, &["checkout", "--", "app.css"]);
        }
        let response = call(
            &f.worker,
            serde_json::json!({
                "action": "close", "id": id, "reason": "Simulator released",
                "no_delivery": true,
            }),
        ).await;
        assert_closed_without_lane(&f, id, &response);
        assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
        assert!(f.task(id).execution_note.is_none());
        assert!(f.task(id).external_ref.is_none());
        assert!(f.task(id).notes.contains("No delivery declared"));
        assert!(f.task(id).notes.contains("nocode-worker-session"));
        assert!(cas_store::list_qa_passes(&f.cas_dir(), id).unwrap().is_empty());

        // An integrated own commit is still delivery even with an empty tree
        // delta. Put it outside the recent-50 subject scan to exercise the
        // full task-life attribution rather than just recent branch claims.
        if lane_exists {
            let empty_id = "cas-a94f-empty";
            f.put(&assigned(empty_id, TaskType::Task, "main"));
            claim(&f, empty_id);
            git(&worker_path, &["commit", "-q", "--allow-empty", "-m", "fix(cas-a94f-empty): task work"]);
            for _ in 0..51 {
                git(&worker_path, &["commit", "-q", "--allow-empty", "-m", OTHER]);
            }
            git(repo, &["merge", "-q", "--no-ff", LANE, "-m", "Merge empty helper delivery"]);
            git(repo, &["push", "-q", "origin", "main"]);
            let empty = call(&f.worker, serde_json::json!({
                "action": "close", "id": empty_id, "reason": "Helper finished", "no_delivery": true,
            })).await;
            assert!(empty.contains("NO DELIVERY"), "{empty}");
            assert_eq!(f.task(empty_id).status, TaskStatus::InProgress, "{empty}");
        }

        if lane_exists {
            // An unnamed unmerged commit is possible task work, even before any
            // delivery metadata is recorded. It must still owe its UI bundle.
            let code_id = "cas-255c";
            f.put(&assigned(code_id, TaskType::Task, "main"));
            claim(&f, code_id);
            std::fs::write(worker_path.join("app.css"), "body { color: blue; }\n").unwrap();
            git(&worker_path, &["add", "app.css"]);
            git(&worker_path, &["commit", "-q", "-m", "Change stylesheet"]);
            // Identify the unnamed work by its per-task lane so ordinary
            // close reaches QA instead of the unrelated branch-identity gate.
            let code_lane = format!("{LANE}-{code_id}");
            git(repo, &["branch", &code_lane, LANE]);
            let declared = call(
                &f.worker,
                serde_json::json!({
                    "action": "close", "id": code_id, "reason": "Stylesheet changed",
                    "no_delivery": true,
                }),
            ).await;
            assert!(declared.contains("NO DELIVERY"), "{declared}");
            assert_eq!(f.task(code_id).status, TaskStatus::InProgress, "{declared}");
            let refused = call(
                &f.worker,
                serde_json::json!({"action": "close", "id": code_id, "reason": "Stylesheet changed"}),
            ).await;
            assert!(crate::gates::codes_in(&refused).contains(&"G-59"), "{refused}");
            assert_eq!(f.task(code_id).status, TaskStatus::InProgress, "{refused}");

            // A clean, merged local lane must not hide the remote's newer
            // delivery. Keep the real pushed commit while restoring local.
            git(&worker_path, &["push", "-q", "origin", LANE]);
            git(&worker_path, &["reset", "--hard", "main"]);
            git(repo, &["branch", "-f", &code_lane, "main"]);
            let remote = call(&f.worker, serde_json::json!({
                "action": "close", "id": code_id, "reason": "Stylesheet changed", "no_delivery": true,
            })).await;
            assert!(remote.contains("NO DELIVERY"), "{remote}");
            assert_ne!(f.task(code_id).status, TaskStatus::Closed, "{remote}");
        }

        // A declaration cannot silently retire an existing independent QA
        // round, even if no code evidence is currently available.
        let qa_id = "cas-a94f-qa";
        f.put(&assigned(qa_id, TaskType::Task, "main"));
        claim(&f, qa_id);
        let now = chrono::Utc::now();
        cas_store::open_qa_pass(&f.cas_dir(), &cas_store::NewQaPass {
            task_id: qa_id, implementer_agent_id: "nocode-worker-session",
            branch: LANE, bound_head: &f.foreign_tip,
            deadline_at: now + chrono::Duration::minutes(10), max_rounds: 2,
        }, now).unwrap();
        let qa = call(&f.worker, serde_json::json!({
            "action": "close", "id": qa_id, "reason": "Simulator released", "no_delivery": true,
        })).await;
        assert!(qa.contains("NO DELIVERY") && qa.contains("QA round"), "{qa}");
        assert_eq!(f.task(qa_id).status, TaskStatus::InProgress, "{qa}");
    }
}

/// GH #1370: held A and later integrated C belong to separate deliveries;
/// neither can turn B's empty task lane into a code delivery.
#[tokio::test]
async fn no_delivery_isolates_held_and_integrated_sibling_lanes_gh1370() {
    let mut env = TestEnvGuard::temp_home();
    for (own_commit, legacy_start) in [(false, false), (false, true), (true, false)] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        let mut held = assigned("cas-a0b1", TaskType::Bug, "main");
        held.assignee = Some("held-worker".into());
        held.status = TaskStatus::AwaitingMerge;
        held.deliverables.parked_branch = Some(LANE.into());
        held.deliverables.factory_branch_anchor = Some(f.foreign_tip.clone());
        f.put(&held);

        let id = "cas-b3d4";
        let own_lane = format!("{LANE}-{id}");
        git(&worker_path, &["checkout", "-q", "-b", &own_lane, "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
        agents.update(&agent).unwrap();
        let mut helper = assigned(id, TaskType::Task, "main");
        helper.status = TaskStatus::Open;
        f.put(&helper);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
        assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref().unwrap().branch, own_lane);
        if legacy_start {
            // Older starts recorded the reusable lane before isolation.
            // The allocated task lane still defines B's actual delivery.
            let mut recorded = f.task(id);
            recorded.deliverables.factory_branch_start.as_mut().unwrap().branch = LANE.into();
            f.put(&recorded);
        }

        let c_lane = format!("{LANE}-cas-c3d4");
        git(repo, &["checkout", "-q", "-b", &c_lane, "main"]);
        std::fs::write(repo.join("sibling.rs"), "pub fn sibling() {}\n").unwrap();
        git(repo, &["add", "sibling.rs"]);
        git(repo, &["commit", "-q", "-m", "fix(cas-c3d4): separate delivery"]);
        let c_tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["push", "-q", "origin", &c_lane]);
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["merge", "-q", "--no-ff", &c_lane, "-m", "Integrate C"]);
        git(repo, &["push", "-q", "origin", "main"]);
        let mut delivered = assigned("cas-c3d4", TaskType::Bug, "main");
        delivered.assignee = Some("integrated-worker".into());
        delivered.status = TaskStatus::Closed;
        delivered.deliverables.parked_branch = Some(c_lane.clone());
        delivered.deliverables.factory_branch_anchor = Some(c_tip.clone());
        f.put(&delivered);
        if own_commit {
            std::fs::write(worker_path.join("own.rs"), "pub fn own() {}\n").unwrap();
            git(&worker_path, &["add", "own.rs"]);
            git(&worker_path, &["commit", "-q", "-m", "fix(cas-b3d4): own delivery"]);
        }
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Diagnosis finished", "no_delivery":true,
        })).await;
        if own_commit {
            assert!(response.contains("NO DELIVERY CLOSE REJECTED"), "{response}");
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{response}");
        } else {
            assert_closed_without_lane(&f, id, &response);
            assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
        }
        assert_eq!(f.task(&held.id).status, TaskStatus::AwaitingMerge);
        assert_eq!(git(repo, &["rev-parse", LANE]), f.foreign_tip);
        assert_eq!(git(repo, &["rev-parse", &c_lane]), c_tip);
        assert_eq!(f.task(&delivered.id).status, TaskStatus::Closed);
    }
}

/// GH #1939 (cas-aac3, cas-f45f): both retarget paths, `task update epic=`
/// and a `dep_add` parent link (cas-361e's case), carry an unchanged empty
/// source to the new target, so its no-delivery close is not refused G-47.
#[tokio::test]
async fn epic_retarget_rebinds_unchanged_started_source_before_no_delivery_close() {
    let mut env = TestEnvGuard::temp_home();
    for via_dep_add in [false, true] {
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    git(repo, &["checkout", "-q", "-b", "epic/next"]);
    git(repo, &["push", "-q", "origin", "epic/next"]);
    git(repo, &["checkout", "-q", "main"]);

    let tasks = open_task_store(&f.cas_dir()).unwrap();
    let target = |branch: &str| WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: branch.into(),
    };
    for (id, branch) in [("cas-aac3-old", "main"), ("cas-aac3-new", "epic/next")] {
        let mut epic = Task::new(id.into(), format!("train {branch}"));
        epic.task_type = TaskType::Epic;
        epic.branch = Some(branch.into());
        epic.deliverables.work_target = Some(target("main"));
        tasks.add(&epic).unwrap();
    }
    let id = "cas-aac3-child";
    let mut helper = assigned(id, TaskType::Task, "main");
    helper.status = TaskStatus::Open;
    f.put(&helper);
    if !via_dep_add {
        tasks.add_dependency(&Dependency::new(
            id.into(), "cas-aac3-old".into(), DependencyType::ParentChild,
        )).unwrap();
    }
    let retarget = if via_dep_add {
        serde_json::json!({"action":"dep_add", "id":id, "to_id":"cas-aac3-new", "dep_type":"parent"})
    } else {
        serde_json::json!({"action":"update", "id":id, "epic":"cas-aac3-new"})
    };
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut worker = agents.get("nocode-worker-session").unwrap();
    worker.metadata.insert(
        "clone_path".into(),
        f.cas_dir().join("worktrees").join(WORKER).display().to_string(),
    );
    agents.update(&worker).unwrap();

    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    let original = f.task(id).deliverables.factory_branch_start.unwrap();
    assert_eq!(original.work_target, target("main"), "{started}");
    let mut reassigned = f.task(id);
    reassigned.assignee = Some("another-worker".into());
    f.put(&reassigned);
    let refused = f.supervisor.task(Parameters(serde_json::from_value(retarget.clone()).unwrap())).await;
    assert!(refused.is_err(), "mismatched assignee must refuse the retarget");
    assert!(
        refused.as_ref().unwrap_err().message.contains("rebind_branch"),
        "mismatched source guidance names the supervisor recovery action: {refused:?}"
    );
    assert_ne!(tasks.get_parent_epic(id).unwrap().map(|epic| epic.id).as_deref(), Some("cas-aac3-new"), "{refused:?}");
    assert_eq!(f.task(id).deliverables.work_target, Some(target("main")), "{refused:?}");
    let mut restored = f.task(id);
    restored.assignee = Some(WORKER.into());
    f.put(&restored);

    let moved = call(&f.supervisor, retarget).await;
    let rebound = f.task(id);
    assert_eq!(rebound.deliverables.work_target, Some(target("epic/next")), "{moved}");
    assert_eq!(rebound.deliverables.factory_branch_start.as_ref().unwrap().work_target, target("epic/next"), "{moved}");
    assert!(rebound.notes.contains("DELIVERY BRANCH REBOUND"), "{moved}");

    let restarted = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref().unwrap().work_target, target("epic/next"), "{restarted}");
    let closed = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"No code was needed", "no_delivery":true,
    })).await;
    assert_closed_without_lane(&f, id, &closed);
    }
}

/// A derived empty ref cannot erase work on B's publicly recorded source.
#[tokio::test]
async fn no_delivery_keeps_generic_source_work_despite_empty_task_ref_gh1370() {
    let mut env = TestEnvGuard::temp_home();
    for remote_only in [false, true] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        git(repo, &["merge", "-q", "--ff-only", LANE]);
        git(repo, &["push", "-q", "origin", "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
        agents.update(&agent).unwrap();
        let id = "cas-b137";
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        let source = f.task(id).deliverables.factory_branch_start.unwrap();
        assert_eq!(source.branch, LANE, "{started}");
        git(repo, &["branch", &format!("{LANE}-{id}"), &source.base_sha]);
        std::fs::write(worker_path.join("own.rs"), "pub fn own() {}\n").unwrap();
        git(&worker_path, &["add", "own.rs"]);
        git(&worker_path, &["commit", "-q", "-m", "fix(cas-b137): real generic-source work"]);
        git(&worker_path, &["push", "-q", "origin", LANE]);
        if remote_only {
            git(&worker_path, &["reset", "-q", "--hard", &source.base_sha]);
        }
        assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Claims no delivery", "no_delivery":true,
        })).await;
        assert!(response.contains("NO DELIVERY CLOSE REJECTED"), "remote_only={remote_only}: {response}");
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{response}");
        assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref(), Some(&source));
    }
}

/// GH #1133: a deploy-only task targeting `main`, started on a lane whose tip
/// is another task's delivery. The worker declares no-code at close.
#[tokio::test]
async fn deploy_task_closes_on_no_code_proof_over_a_foreign_lane_gh1133() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-nc33";
    f.put(&assigned(id, TaskType::Task, "main"));
    claim(&f, id);
    let response = call(
        &f.worker,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Deployed the monthly release",
            "execution_note": "no-code", "external_ref": PROOF,
        }),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
    let task = f.task(id);
    assert_eq!(task.execution_note.as_deref(), Some("no-code"));
    assert_eq!(task.external_ref.as_deref(), Some(PROOF));
    assert!(task.notes.contains(PROOF), "{}", task.notes);
}

#[tokio::test]
async fn rule_gate_accepts_explicit_empty_sites_only_for_no_code_gh2430() {
    let mut env = TestEnvGuard::temp_home();
    for (id, no_code, changes_source) in [
        ("cas-c080", true, false),
        ("cas-c081", false, true),
        ("cas-c082", true, true),
    ] {
        let f = fixture(&mut env, "main");
        let scope = "Review findings before delivery";
        let mut rule = Rule::new("rule-197".into(), scope.into());
        rule.paths = "**/*.rs".into();
        rule.stakeholder = Some(cas_types::StakeholderAttribution {
            approval: None,
            name: "Operator".into(),
            quote: scope.into(),
            scope: scope.into(),
        });
        open_rule_store(&f.cas_dir()).unwrap().add(&rule).unwrap();
        let (checkout, lane) = issue_delivery(&f, id, "main");
        let mut task = f.task(id);
        task.description = "Follow rule-197 for this delivery".into();
        task.execution_note = no_code.then(|| "no-code".into());
        task.external_ref = no_code.then(|| PROOF.into());
        f.put(&task);
        if changes_source {
            std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
            git(&checkout, &["add", "own.rs"]);
            git(&checkout, &["commit", "-qm", &format!("fix({id}): own delivery")]);
            git(&checkout, &["push", "-q", "origin", &lane]);
        } else {
            let refused = call(&f.worker, serde_json::json!({
                "action": "close", "id": id, "reason": "Findings recorded",
            })).await;
            assert!(crate::gates::codes_in(&refused).contains(&"G-48"), "{refused}");
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{refused}");
        }

        let response = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Delivery recorded\nRule-driven sites: []",
        })).await;
        if changes_source {
            assert!(crate::gates::codes_in(&response).contains(&"G-48"), "{response}");
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{response}");
        } else {
            assert_eq!(f.task(id).status, TaskStatus::Closed, "{response}");
        }
    }
}

#[tokio::test]
async fn approved_host_only_close_validates_the_declared_linux_platform_gh2586() {
    use cas_store::VerificationStore;

    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");

    for (id, linux_scope, note_type, receipt, accepted) in [
        ("cas-a586", false, "platform_proof", "platform=linux; command=findmnt /srv/storage; result=PASS", false),
        ("cas-b586", true, "platform_proof", "platform=macos; command=findmnt /srv/linux; result=PASS", false),
        ("cas-c586", true, "platform_proof", "platform=linux; command=findmnt /srv/storage; result=FAIL", false),
        ("cas-d586", true, "progress", "platform=linux; command=findmnt /srv/storage; result=PASS", false),
        ("cas-2586", true, "platform_proof", "platform=linux; command=findmnt /srv/storage; result=PASS", true),
    ] {
        let mut task = assigned(id, TaskType::Task, "main");
        task.execution_note = Some("no-code".into());
        task.external_ref = Some(PROOF.into());
        task.risk = vec![TaskRisk::Platform];
        if linux_scope {
            task.labels.push("proof-platform:linux".into());
        }
        f.put(&task);
        call(&f.supervisor, serde_json::json!({
            "action": "notes", "id": id, "note_type": note_type, "notes": receipt,
        })).await;
        let mut rerendered = f.task(id);
        rerendered.notes = rerendered.notes.replace("🧪 PLATFORM_PROOF", "🔬 proof");
        f.put(&rerendered);
        let supervisor = "nocode-supervisor-session";
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.cas_dir(), id, supervisor, supervisor, &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::approved(
            format!("ver-{id}"), id.into(), "Storage validated".into(),
        );
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(supervisor.into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, supervisor, None, true).unwrap();

        let response = call(&f.supervisor, serde_json::json!({
            "action": "close", "id": id, "reason": "Storage migration validated",
        })).await;
        let current = f.task(id);
        if accepted {
            assert_closed_without_lane(&f, id, &response);
            assert!(current.deliverables.merge_commit.is_none());
            assert!(current.deliverables.commit_hash.is_none());
            assert_eq!(current.external_ref, task.external_ref);
            assert_eq!(current.risk, task.risk);
        } else {
            assert!(crate::gates::codes_in(&response).contains(&"G-78"), "{id}: {response}");
            assert_eq!(current.status, TaskStatus::InProgress);
        }
    }
}

/// Every proof correction and reopen must survive both terminal race windows.
#[tokio::test]
async fn close_refuses_terminal_write_over_a_concurrent_proof_scope_fix_cas_c202() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    for after_read in [false, true] {
        for field in ["reopen", "proof_targets", "risk", "execution_note", "work_target"] {
            let id = format!("cas-c202-{field}-{after_read}");
            f.put(&assigned(&id, TaskType::Task, "main"));
            claim(&f, &id);
            let cas_dir = f.cas_dir();
            let changed_id = id.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let hook = move || {
                let store = open_task_store(&cas_dir).unwrap();
                let loaded = store.get(&changed_id).unwrap();
                let mut corrected = loaded.clone();
                match field {
                    "reopen" => corrected.status = TaskStatus::Open,
                    "proof_targets" => corrected.proof_targets = vec!["pre_tool".into()],
                    "risk" => corrected.risk = vec![TaskRisk::Concurrency],
                    "execution_note" => corrected.execution_note = Some("test-first".into()),
                    "work_target" => corrected.deliverables.work_target.as_mut().unwrap().target_branch = "corrected".into(),
                    _ => unreachable!(),
                }
                corrected.notes.push_str("\n\nConcurrent correction");
                store.update_if_current(&corrected, &loaded).unwrap();
                tx.send(corrected).unwrap();
            };
            if after_read { lifecycle_race_hook::before_terminal_cas(&id, hook); }
            else { lifecycle_race_hook::before_terminal_write(&id, hook); }
            let response = call(&f.worker, serde_json::json!({
                "action": "close", "id": id, "reason": "Deployed the monthly release",
                "execution_note": "no-code", "external_ref": PROOF,
            })).await;
            let corrected = rx.try_recv().expect("race hook ran");
            let task = f.task(&id);
            assert_eq!(task.status, corrected.status, "{field}, after_read={after_read}: {response}");
            assert_eq!(task.proof_targets, corrected.proof_targets);
            assert_eq!(task.risk, corrected.risk);
            assert_eq!(task.execution_note, corrected.execution_note);
            assert_eq!(task.deliverables.work_target, corrected.deliverables.work_target);
            assert!(task.notes.contains("Concurrent correction"));
            assert!(response.contains("CLOSE REFUSED") && response.contains("Reload"), "{response}");
        }
    }
}

/// cas-d209: the close holds the row it read at its start, so an edit made
/// while its checks ran must stay on the closed task.
#[tokio::test]
async fn close_keeps_an_edit_made_while_it_ran_cas_d209() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-d209-close";
    f.put(&assigned(id, TaskType::Task, "main"));
    claim(&f, id);
    let cas_dir = f.cas_dir();
    lifecycle_race_hook::before_terminal_write(id, move || {
        let store = open_task_store(&cas_dir).unwrap();
        let mut edited = store.get(id).unwrap();
        edited.title = "Edited title".into();
        edited.acceptance_criteria = "Edited criteria".into();
        store.update(&edited).unwrap();
    });
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Deployed the monthly release",
        "execution_note": "no-code", "external_ref": PROOF,
    })).await;
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::Closed, "{response}");
    assert_eq!(task.title, "Edited title");
    assert_eq!(task.acceptance_criteria, "Edited criteria");
}

/// cas-d209: the worker learns which field stopped its close.
#[tokio::test]
async fn close_names_the_field_someone_else_changed_cas_d209() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-d209-refused";
    // Another task's lane records, which the final write retires.
    let mut lane = assigned(id, TaskType::Task, "main");
    lane.deliverables.parked_branch = Some(LANE.into());
    lane.deliverables.factory_branch_anchor = Some(f.foreign_tip.clone());
    f.put(&lane);
    claim(&f, id);
    let cas_dir = f.cas_dir();
    lifecycle_race_hook::before_terminal_write(id, move || {
        let store = open_task_store(&cas_dir).unwrap();
        let mut edited = store.get(id).unwrap();
        edited.deliverables.parked_branch = Some("factory/renamed".into());
        store.update(&edited).unwrap();
    });
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Deployed the monthly release",
        "execution_note": "no-code", "external_ref": PROOF,
    })).await;
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::InProgress, "{response}");
    assert_eq!(task.deliverables.parked_branch.as_deref(), Some("factory/renamed"));
    assert!(response.contains("CLOSE REFUSED") && response.contains("deliverables.parked_branch changed"), "{response}");
}

async fn note_only_close_race(rewrite: bool, after_read: bool) {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-3f81-race";
    let mut original = assigned(id, TaskType::Task, "main");
    original.notes = "[2026-10-21 14:17] Initial progress\n\nEarlier observation".into();
    f.put(&original);
    claim(&f, id);
    let cas_dir = f.cas_dir();
    let (notes_tx, notes_rx) = std::sync::mpsc::channel();
    let hook = move || {
        let store = open_task_store(&cas_dir).unwrap();
        if rewrite {
            let loaded = store.get(id).unwrap();
            let mut replaced = loaded.clone();
            replaced.notes = replaced.notes.replace("Initial progress", "Verified provenance");
            store.update_if_current(&replaced, &loaded).unwrap();
        }
        store.append_note(id, "[2026-10-21 14:18] Supervisor update\n\nSecond paragraph").unwrap();
        for _ in 0..2 {
            store.append_note(id, "[2026-10-21 14:19] Repeated observation").unwrap();
        }
        notes_tx.send(store.get(id).unwrap().notes).unwrap();
    };
    if after_read { lifecycle_race_hook::before_terminal_cas(id, hook); }
    else { lifecycle_race_hook::before_terminal_write(id, hook); }
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Deployment independently verified",
        "execution_note": "no-code", "external_ref": PROOF,
    })).await;
    let closed = f.task(id);
    let persisted_notes = notes_rx.try_recv().expect("terminal race hook ran");
    assert_eq!(closed.status, TaskStatus::Closed, "note-only changes allow close: {response}");
    assert!(closed.notes.starts_with(&persisted_notes), "concurrent timeline lost or reordered: {}", closed.notes);
    assert_eq!(closed.notes.matches("Initial progress").count(), usize::from(!rewrite));
    assert_eq!(closed.notes.matches("Earlier observation").count(), 1);
    assert_eq!(closed.notes.matches("Supervisor update").count(), 1);
    assert_eq!(closed.notes.matches("Repeated observation").count(), 2);
    assert!(closed.notes[persisted_notes.len()..].contains("Deployment independently verified"), "close audit follows concurrent notes: {}", closed.notes);
}

#[tokio::test]
async fn close_preserves_note_rewrites_without_duplicate_history_cas_90ea() {
    for rewrite in [false, true] { note_only_close_race(rewrite, false).await; }
}

#[tokio::test]
async fn close_retries_a_note_in_the_terminal_write_gap_cas_90ea() {
    note_only_close_race(false, true).await;
}

#[tokio::test]
async fn worker_no_code_train_child_parks_for_live_owner_cas_141a() {
    let mut env = TestEnvGuard::temp_home();
    for no_delivery in [false, true] {
    let target = "epic/owner-review";
    let f = fixture(&mut env, target);
    let owner_id = "nocode-supervisor-session";
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut owner = agents.get(owner_id).unwrap();
    owner.pid = Some(std::process::id());
    owner.cc_session_id = Some("owner-session-preserved-after-clear".into());
    agents.update(&owner).unwrap();
    let mut epic = Task::new("cas-141a-train".into(), "owned train".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    epic.branch = Some(target.into());
    epic.epic_verification_owner = Some(owner_id.into());
    f.put(&epic);
    let id = "cas-141a-child";
    let mut child = assigned(id, if no_delivery { TaskType::Spike } else { TaskType::Chore }, target);
    if no_delivery {
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        let source = format!("{LANE}-{id}");
        git(&checkout, &["checkout", "-q", "-b", &source, target]);
        git(f.dir.path(), &["branch", "-D", LANE]);
        git(f.dir.path(), &["push", "-q", "origin", "--delete", LANE]);
        child.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: child.deliverables.work_target.clone().unwrap(),
            assignee: WORKER.into(), branch: source,
            base_sha: git(f.dir.path(), &["rev-parse", target]),
        });
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    } else {
        child.execution_note = Some("no-code".into());
    }
    f.put(&child);
    open_task_store(&f.cas_dir()).unwrap().add_dependency(&Dependency::new(
        id.into(), epic.id.clone(), DependencyType::ParentChild,
    )).unwrap();
    claim(&f, id);
    let mut request = serde_json::json!({
        "action": "close", "id": id, "reason": "Measurement recorded",
        "external_ref": PROOF,
    });
    let reviewed = if no_delivery {
        request.as_object_mut().unwrap().remove("external_ref");
        request["no_delivery"] = true.into();
        let pending = call(&f.worker, request.clone()).await;
        let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id)
            .unwrap().unwrap_or_else(|| panic!("{pending}"));
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{pending}");
        let mut verdict = cas_types::Verification::approved(
            "ver-2284".into(), id.into(), "Commitless spike reviewed".into(),
        );
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner_id.into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        use cas_store::VerificationStore;
        cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, owner_id, None, true).unwrap();
        Some(dispatch.id)
    } else { None };
    let response = f.worker.task(Parameters(serde_json::from_value(request.clone()).unwrap()))
        .await.expect("worker close must park for the live train owner");
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let parked = f.task(id);
    assert_eq!(parked.status, TaskStatus::AwaitingMerge);
    assert!(parked.closed_at.is_none());
    assert!(parked.terminal_outcome.is_none());
    if !no_delivery { assert_eq!(parked.external_ref.as_deref(), Some(PROOF)); }
    assert!(agents.get_lease(id).unwrap().is_none());
    assert_eq!(agents.get(owner_id).unwrap().cc_session_id, owner.cc_session_id);

    if no_delivery { request.as_object_mut().unwrap().remove("no_delivery"); }
    agents.register(&Agent::new_with_role(
        "other-supervisor".into(), "other-supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let other = CasCore::with_daemon(f.cas_dir(), None, None);
    other.set_agent_id_for_testing("other-supervisor".into());
    let other = CasService::new(other, None);
    if no_delivery {
        epic.status = TaskStatus::Closed;
        f.put(&epic);
        owner.status = cas_types::AgentStatus::Shutdown;
        agents.update(&owner).unwrap();
    }
    let accepted = other.task(Parameters(serde_json::from_value(request).unwrap()))
        .await.unwrap();
    assert_ne!(accepted.is_error, Some(true), "{accepted:?}");
    let closed = f.task(id);
    assert_eq!(closed.status, TaskStatus::Closed);
    assert!(parked.deliverables.factory_branch_anchor.is_none());
    assert!(parked.deliverables.historical_factory_branch_anchors.is_empty());
    assert!(parked.deliverables.parked_branch.is_none());
    assert!(closed.deliverables.factory_branch_anchor.is_none());
    assert!(closed.deliverables.parked_branch.is_none());
    if let Some(dispatch) = reviewed {
        assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap().id, dispatch);
        assert!(closed.execution_note.is_none());
        assert_eq!(git(f.dir.path(), &["rev-parse", &child.deliverables.factory_branch_start.unwrap().branch]),
            git(f.dir.path(), &["rev-parse", target]));
    }
    }
}

/// GH #1147: a no-code spike created under a code epic inherits the epic's
/// WorkTarget. The worker's close must not park it for the epic branch.
#[tokio::test]
async fn no_code_spike_under_a_code_epic_closes_without_parking_gh1147() {
    let mut env = TestEnvGuard::temp_home();
    let epic_branch = "epic/nocode-spikes";
    let f = fixture(&mut env, epic_branch);
    let mut epic = Task::new("cas-nc47-epic".into(), "code epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    epic.branch = Some(epic_branch.into());
    epic.risk = vec![TaskRisk::None];
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: epic_branch.into(),
    });
    f.put(&epic);
    let id = "cas-nc47";
    let mut spike = assigned(id, TaskType::Spike, epic_branch);
    spike.execution_note = Some("no-code".into());
    spike.external_ref = Some("artifact:spike-findings".into());
    f.put(&spike);
    open_task_store(&f.cas_dir())
        .unwrap()
        .add_dependency(&Dependency::new(
            id.into(),
            epic.id.clone(),
            DependencyType::ParentChild,
        ))
        .unwrap();
    claim(&f, id);
    let response = call(
        &f.worker,
        serde_json::json!({"action": "close", "id": id, "reason": "Findings recorded"}),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
}

/// GH #1151: a no-code chore on a lane ending in another task's delivery,
/// already stuck from an earlier park that anchored that delivery. The
/// supervisor clears the code target and the worker's re-close succeeds; an
/// artifact-only twin closes by supervisor evidence_only with a `branch:`
/// reference and no commits of its own.
#[tokio::test]
async fn no_code_chore_on_a_foreign_lane_closes_after_target_clear_and_by_evidence_gh1151() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");

    let id = "cas-nc51";
    let mut chore = assigned(id, TaskType::Chore, "main");
    chore.execution_note = Some("no-code".into());
    chore.external_ref = Some("art-4b583703".into());
    // What a pre-fix close left behind: parked on the lane, anchored to the
    // other task's delivery.
    chore.status = TaskStatus::AwaitingMerge;
    chore.deliverables.parked_branch = Some(LANE.into());
    chore.deliverables.factory_branch_anchor = Some(f.foreign_tip.clone());
    f.put(&chore);
    claim(&f, id);
    let cleared = call(
        &f.supervisor,
        serde_json::json!({
            "action": "update", "id": id, "proof_scope_fix": true, "target_repo": "",
            "reason": "staging cleanup is external-only work",
        }),
    )
    .await;
    assert!(f.task(id).deliverables.work_target.is_none(), "{cleared}");
    // cas-3b42: the clear is recorded, so the target is absent by review.
    assert!(f.task(id).deliverables.work_target_cleared, "{cleared}");
    let response = call(
        &f.worker,
        serde_json::json!({"action": "close", "id": id, "reason": "Staging cleaned up"}),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);

    let twin = "cas-nc52";
    let mut spike = assigned(twin, TaskType::Spike, "main");
    spike.execution_note = Some("no-code".into());
    spike.external_ref = Some("art-5597".into());
    f.put(&spike);
    claim(&f, twin);
    let proof = f.artifact(twin);
    let response = call(
        &f.supervisor,
        serde_json::json!({
            "action": "close", "id": twin, "reason": "Spike findings retained as artifacts",
            "evidence_only": true, "evidence_only_artifact_path": proof,
            "evidence_only_reference": format!("branch:{LANE}"),
        }),
    )
    .await;
    assert_closed_without_lane(&f, twin, &response);
    let closed = f.task(twin);
    let evidence = closed.deliverables.evidence_only.as_ref().expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
    assert_ne!(evidence.commit_sha, f.foreign_tip);
}

/// A no-code declaration does not hide this task's own commits: a lane commit
/// naming the task, or an unnamed one that may be its work (cas-2387), keeps
/// the lane measured, and it must merge.
#[tokio::test]
async fn no_code_task_with_possible_own_lane_commits_still_requires_merge() {
    for (id, subject) in [
        ("cas-nc99", "docs(cas-nc99): deploy runbook"),
        ("cas-nc98", "deploy runbook"),
    ] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        std::fs::write(worker_path.join("runbook.md"), "deploy runbook\n").unwrap();
        git(&worker_path, &["add", "runbook.md"]);
        git(&worker_path, &["commit", "-q", "-m", subject]);
        git(&worker_path, &["push", "-q", "origin", LANE]);
        f.put(&assigned(id, TaskType::Task, "main"));
        claim(&f, id);
        let response = call(
            &f.worker,
            serde_json::json!({
                "action": "close", "id": id, "reason": "Deployed",
                "execution_note": "no-code", "external_ref": PROOF,
            }),
        )
        .await;
        assert!(
            response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff) || response.contains("DELIVERY BRANCH UNRESOLVED"),
            "{subject}: {response}"
        );
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{subject}");
    }
}

/// GH #1167: put an unnamed commit under the worker lane's foreign tip, the
/// way a lane carries a sync or an untagged commit from an earlier task. Under
/// cas-2387 that commit might be this task's work, so the worker's own close
/// keeps the delivery gates; the supervisor's review paths decide it.
fn bury_unnamed_lane_commit(f: &mut Fixture) {
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(&worker_path, &["reset", "-q", "--hard", "HEAD~1"]);
    std::fs::write(worker_path.join("shared.txt"), "shared fixture\n").unwrap();
    git(&worker_path, &["add", "shared.txt"]);
    git(&worker_path, &["commit", "-q", "-m", "sync shared fixtures"]);
    std::fs::write(worker_path.join("other.rs"), "pub fn other() {}\n").unwrap();
    git(&worker_path, &["add", "other.rs"]);
    git(&worker_path, &["commit", "-q", "-m", OTHER]);
    f.foreign_tip = git(&worker_path, &["rev-parse", "HEAD"]);
    git(&worker_path, &["push", "-q", "-f", "origin", LANE]);
}

fn no_code_spike(id: &str, target: &str) -> Task {
    let mut spike = assigned(id, TaskType::Spike, target);
    spike.execution_note = Some("no-code".into());
    spike.external_ref = Some("art-c203".into());
    spike
}

/// GH #1167 (1): a no-code spike whose target branch exists only on origin
/// (the main checkout tracks it remotely) closes on its proof. The lane's
/// commits all belong to another task; an unreadable local target must not
/// make them look like this task's.
#[tokio::test]
async fn no_code_spike_closes_when_its_target_exists_only_on_origin_gh1167() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "staging");
    git(f.dir.path(), &["branch", "-D", "staging"]);
    let id = "cas-c203";
    f.put(&no_code_spike(id, "staging"));
    claim(&f, id);
    let response = call(
        &f.worker,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Report delivered as an artifact",
            "execution_note": "no-code", "external_ref": "art-c203",
        }),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
}

/// cas-afd2: a dead verifier must not permanently jail either a source
/// delivery or a no-code report. An active cycle remains immutable.
#[tokio::test]
async fn expired_task_close_renews_verification_with_corrected_proof_cas_afd2() {
    use cas_types::{VerificationDispatchState as State, VerificationProofBoundary};
    for (no_code, recorded) in [(false, false), (true, false), (true, true)] {
        for state in ["due", "timed-out", "live"] {
            let mut env = TestEnvGuard::temp_home();
            let f = fixture(&mut env, "main");
            if recorded {
                let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
                config.set("verification.enabled", "true").unwrap();
                config.save(&f.cas_dir()).unwrap();
            }
            env.set("CAS_AGENT_ROLE", "worker");
            let id = "cas-afd2";
            if no_code {
                let mut task = no_code_spike(id, "main");
                task.external_ref = Some(PROOF.into());
                f.put(&task);
                claim(&f, id);
            } else {
                let (checkout, lane) = issue_delivery(&f, id, "main");
                let mut task = f.task(id);
                task.task_type = TaskType::Task;
                f.put(&task);
                std::fs::write(checkout.join("own.txt"), "own delivery\n").unwrap();
                git(&checkout, &["add", "own.txt"]);
                git(&checkout, &["commit", "-qm", "fix(cas-afd2): own delivery"]);
                git(&checkout, &["push", "-q", "origin", &lane]);
            }
            // The explicit dispatch still requires review if config changes.
            let deadline = chrono::Utc::now() + chrono::Duration::minutes(if state == "live" { 10 } else { -1 });
            let reviewed = recorded.then(|| {
                let report = f.task(id);
                crate::mcp::tools::core::task::lifecycle::report_proof::require_report_verdict(
                    &f.cas_dir(), true, &report, &report,
                ).unwrap().proof_to_record().unwrap()
            });
            cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap();
            let old = cas_store::create_verification_dispatch_reviewing_with_conn(
                &rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap(),
                id, "nocode-worker-session", "nocode-supervisor-session",
                &VerificationProofBoundary::task(), reviewed.as_deref(), deadline, false,
            ).unwrap();
            if state == "timed-out" {
                cas_store::timeout_verification_dispatch(&f.cas_dir(), id, chrono::Utc::now()).unwrap().unwrap();
            }
            let mut task = f.task(id);
            task.pending_verification = true;
            f.put(&task);
            let corrected = "https://example.test/deploys/corrected";
            let mut request = serde_json::json!({"action":"close", "id":id, "reason":"Corrected evidence recorded"});
            let corrects = no_code && !recorded;
            if corrects { request["external_ref"] = corrected.into(); }
            if corrects && state == "due" {
                let mut invalid = request.clone();
                invalid["external_ref"] = "/tmp/corrected-report.md".into();
                call(&f.worker, invalid).await;
                assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap(), old);
                assert_eq!(f.task(id).external_ref.as_deref(), Some(PROOF));
            }
            let response = call(&f.worker, request.clone()).await;
            let current = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap();
            assert_ne!(f.task(id).status, TaskStatus::Closed, "{no_code}/{recorded}/{state}: {response}");
            if state == "live" {
                assert_eq!(current.id, old.id, "{response}");
                if no_code { assert_eq!(f.task(id).external_ref.as_deref(), Some(PROOF)); }
                continue;
            }
            assert_ne!(current.id, old.id, "{no_code}/{recorded}/{state}: {response}");
            if recorded {
                use crate::mcp::tools::core::task::lifecycle::report_proof::ReportProof;
                let kept = ReportProof::recorded(&f.cas_dir(), &current.id).unwrap();
                assert!(kept.is_some(), "{state}: the replacement dispatch records no report proof: {response}");
                assert_eq!(kept, ReportProof::recorded(&f.cas_dir(), &old.id).unwrap(), "{state}: {response}");
            }
            assert_eq!(current.state, State::Pending, "{response}");
            assert!(current.deadline_at > chrono::Utc::now());
            assert!(f.task(id).pending_verification);
            assert_eq!(cas_store::get_verification_dispatch(&f.cas_dir(), &old.id).unwrap().state, State::TimedOut);
            if corrects { assert_eq!(f.task(id).external_ref.as_deref(), Some(corrected)); }
            // A retry must retain the fresh cycle, not dispatch again or close.
            let again = call(&f.worker, request).await;
            assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap().id, current.id, "{again}");
            assert_ne!(f.task(id).status, TaskStatus::Closed, "{again}");
        }
    }
}

/// GH #1766, #1817: a no-code spike's audit report is named LEDGER.md. Start
/// announces how close classifies that file; close accepts the report unless
/// it declares the canonical QA matrix, which stays validated.
#[tokio::test]
async fn no_code_audit_ledger_closes_unless_it_declares_the_qa_matrix_gh1766() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
    agents.update(&agent).unwrap();
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();
    let id = "cas-c766";
    let mut spike = no_code_spike(id, "main");
    spike.status = TaskStatus::Open;
    f.put(&spike);
    let started = call(&f.worker, serde_json::json!({"action": "start", "id": id})).await;
    for marker in crate::qa_ledger::DECLARATION_MARKERS {
        assert!(started.contains(marker), "start must announce the QA declaration: {started}");
    }
    let config = crate::config::Config::load(&f.cas_dir()).unwrap();
    let dir = &crate::config::resolved_factory_artifact_paths(
        &f.cas_dir(), config.factory().artifacts_root.as_deref(),
    ).task_dirs(id)[0];
    std::fs::create_dir_all(dir).unwrap();
    // The two original report shapes: #1766's cost tables with source links
    // and #1817's id-keyed audit rows (`L2`).
    let cost_report = "# Test audit\n\n| item | cost |\n|---|---|\n| [a.rs:1](https://example.test/a.rs) | 3m |\n";
    let value_report = "# Test audit\n\n| layer | cost | where |\n|---|---|---|\n| unit | 3m | ci |\n\n\
        | id | item | verdict | tests | evidence | fix | covering | confidence |\n\
        |---|---|---|---|---|---|---|---|\n| L2 | a.rs:1 | dup | t | e | f | none | high |\n";
    let foreign = crate::qa_ledger::scaffold(&no_code_spike("cas-other", "main"), &[], "deadbeef");
    let request = serde_json::json!({
        "action": "close", "id": id, "reason": "Audit report published",
        "execution_note": "no-code", "external_ref": "art-c766",
    });
    // Canonical declarations stay validated: a declared-but-invalid ledger,
    // and a well-formed canonical ledger written for another task.
    for (case, body) in [
        ("declared and invalid", format!("schema: 2\n{value_report}")),
        ("foreign canonical", foreign),
    ] {
        std::fs::write(dir.join("LEDGER.md"), body).unwrap();
        let refused = call(&f.worker, request.clone()).await;
        assert!(refused.contains("QA LEDGER REJECTED"), "{case}: {refused}");
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{case}");
    }
    for report in [cost_report, value_report] {
        std::fs::write(dir.join("LEDGER.md"), report).unwrap();
        let response = call(&f.worker, request.clone()).await;
        assert!(!response.contains("QA LEDGER REJECTED"), "{response}");
        assert!(response.contains("VERIFICATION"), "the report reaches ordinary verification: {response}");
    }
}

/// GH #1167 (2): the supervisor's evidence_only close of an artifact-only
/// no-code spike succeeds even when the worker lane holds an unnamed commit.
/// The supervisor reviewed the artifact; the lane is not measured.
#[tokio::test]
async fn evidence_only_closes_an_artifact_only_no_code_spike_gh1167() {
    let mut env = TestEnvGuard::temp_home();
    let mut f = fixture(&mut env, "main");
    bury_unnamed_lane_commit(&mut f);
    let id = "cas-c204";
    f.put(&no_code_spike(id, "main"));
    claim(&f, id);
    let proof = f.artifact(id);
    let response = call(
        &f.supervisor,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Spike report retained as an artifact",
            "evidence_only": true, "evidence_only_artifact_path": proof,
            "evidence_only_reference": format!("branch:{LANE}"),
        }),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
    let evidence = f.task(id).deliverables.evidence_only.expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
}

/// GH #1167 (3): after the supervisor clears the code target
/// (proof_scope_fix target_repo=""), the no-code spike closes on its proof
/// with no branch resolution and no merge-tree preflight, even though the
/// lane holds an unnamed commit. (A retained delivery anchor would stay
/// binding: cas-3067.)
#[tokio::test]
async fn cleared_target_no_code_spike_closes_without_branch_or_merge_tree_gh1167() {
    let mut env = TestEnvGuard::temp_home();
    let mut f = fixture(&mut env, "main");
    bury_unnamed_lane_commit(&mut f);
    let id = "cas-c205";
    let mut spike = no_code_spike(id, "main");
    spike.status = TaskStatus::AwaitingMerge;
    spike.deliverables.parked_branch = Some(LANE.into());
    f.put(&spike);
    claim(&f, id);
    let cleared = call(
        &f.supervisor,
        serde_json::json!({
            "action": "update", "id": id, "proof_scope_fix": true, "target_repo": "",
            "reason": "report-only spike: no code target",
        }),
    )
    .await;
    assert!(f.task(id).deliverables.work_target.is_none(), "{cleared}");
    // cas-3b42: the clear is recorded, so the target is absent by review.
    assert!(f.task(id).deliverables.work_target_cleared, "{cleared}");
    let response = call(
        &f.worker,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Report delivered",
            "execution_note": "no-code", "external_ref": "art-c203",
        }),
    )
    .await;
    assert!(!response.contains("merge-tree"), "{response}");
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::Closed, "{response}");
    assert!(
        !response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff) && !response.contains("DELIVERY BRANCH UNRESOLVED"),
        "{response}"
    );
}

/// GH #1901: a completed documentation delivery is not the current artifact.
#[tokio::test]
async fn artifact_scope_fix_retires_parked_docs_and_refuses_code_cas_3ff6() {
    for (code, already_cleared) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let id = "cas-8156";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        let path = if code { "product.rs" } else { "docs/design/proposal.brief.md" };
        std::fs::create_dir_all(checkout.join("docs/design")).unwrap();
        std::fs::write(checkout.join(path), "previous delivery\n").unwrap();
        git(&checkout, &["add", path]);
        git(&checkout, &["commit", "-qm", "docs(cas-8156): previous design"]);
        let old_tip = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        git(f.dir.path(), &["merge", "-q", "--ff-only", &lane]);
        git(f.dir.path(), &["push", "-q", "origin", "main"]);
        // Persist the previous park, then resume with a new portable artifact.
        let mut task = f.task(id);
        task.status = TaskStatus::AwaitingMerge;
        task.task_type = TaskType::Spike;
        task.execution_note = Some("no-code".into());
        task.external_ref = Some("artifact:art-current-design".into());
        task.deliverables.factory_branch_anchor = Some(old_tip.clone());
        task.deliverables.historical_factory_branch_anchors.push(old_tip.clone());
        task.deliverables.parked_branch = Some(lane.clone());
        task.deliverables.files_changed = vec![path.into()];
        if already_cleared {
            task.status = TaskStatus::Open;
            task.deliverables.work_target = None;
            task.deliverables.work_target_cleared = true;
        }
        let prior_target = task.deliverables.work_target.clone();
        f.put(&task);
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.set("qa.mode", "batch").unwrap();
        config.save(&f.cas_dir()).unwrap();
        let corrected = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"update", "id":id, "proof_scope_fix":true,
            "target_repo":"", "reason":"Published design replaces the old documentation delivery",
        })).unwrap())).await;
        if code {
            assert!(corrected.is_err(), "{corrected:?}");
            assert_eq!(f.task(id).deliverables.factory_branch_anchor.as_deref(), Some(old_tip.as_str()));
            assert_eq!(f.task(id).deliverables.work_target, prior_target);
            continue;
        }
        assert!(corrected.is_ok(), "{corrected:?}");
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Current design artifact delivered",
        })).await;
        assert!(!response.contains("[G-67]"), "{response}");
        let current = f.task(id);
        assert!(current.deliverables.factory_branch_anchor.is_none(), "{response}");
        assert!(current.deliverables.historical_factory_branch_anchors.is_empty());
        assert!(current.deliverables.factory_branch_start.is_none());
        assert!(current.deliverables.parked_branch.is_none());
        assert!(current.deliverables.files_changed.is_empty());
        assert_eq!(current.external_ref.as_deref(), Some("artifact:art-current-design"));
        if current.status != TaskStatus::Closed {
            let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap();
            assert!(dispatch.repository.is_none_or(|repository| repository.anchor_commits.is_empty()));
        }
    }
}

/// GH #1167 (4): unnamed lane work still keeps ordinary delivery gates.
#[tokio::test]
async fn unnamed_lane_commit_still_gates_code_and_worker_no_code_closes_gh1167() {
    for (id, no_code) in [("cas-c206", false), ("cas-c207", true)] {
        let mut env = TestEnvGuard::temp_home();
        let mut f = fixture(&mut env, "main");
        bury_unnamed_lane_commit(&mut f);
        let task = if no_code {
            no_code_spike(id, "main")
        } else {
            assigned(id, TaskType::Task, "main")
        };
        f.put(&task);
        claim(&f, id);
        let mut request = serde_json::json!({"action": "close", "id": id, "reason": "Done"});
        if no_code {
            request["execution_note"] = "no-code".into();
            request["external_ref"] = "art-c203".into();
        }
        let response = call(&f.worker, request).await;
        assert!(
            response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff) || response.contains("DELIVERY BRANCH UNRESOLVED"),
            "{id}: {response}"
        );
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{id}");
    }
}

/// What an operations task looks like after its first close parked it
/// (cas-3507): no execution_note, no commit of its own, a parked task branch
/// that was never pushed, and the conflict preflight flag that came with it.
fn parked_ops_task(id: &str) -> Task {
    let mut task = assigned(id, TaskType::Task, "main");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some(format!("{LANE}-{id}"));
    task.deliverables.merge_conflicted = true;
    task
}

const PR: &str = "https://github.com/example/cloud/pull/149";

/// cas-b38a: a parked operations task with no commit of its own closes when
/// the supervisor declares it no-code on the merged pull request that did
/// the work. Nothing of the lane is attributed to it.
#[tokio::test]
async fn parked_ops_task_closes_no_code_on_its_pull_request_cas_b38a() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-nc07";
    f.put(&parked_ops_task(id));
    let response = call(
        &f.supervisor,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Promotion merged and deployed",
            "execution_note": "no-code", "external_ref": PR,
        }),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
    let task = f.task(id);
    assert_eq!(task.execution_note.as_deref(), Some("no-code"));
    assert_eq!(task.external_ref.as_deref(), Some(PR));
}

/// cas-b38a: the same parked operations task closes by the supervisor's
/// evidence_only review, citing the pull request, with no paths measured.
#[tokio::test]
async fn parked_ops_task_closes_by_evidence_on_its_pull_request_cas_b38a() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-nc08";
    f.put(&parked_ops_task(id));
    let proof = f.artifact(id);
    let response = call(
        &f.supervisor,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Promotion merged and deployed",
            "evidence_only": true, "evidence_only_artifact_path": proof,
            "evidence_only_reference": PR,
        }),
    )
    .await;
    assert_closed_without_lane(&f, id, &response);
    let closed = f.task(id);
    assert!(!closed.deliverables.merge_conflicted);
    let evidence = closed
        .deliverables
        .evidence_only
        .clone()
        .expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
    assert!(
        closed
            .notes
            .contains("evidence-only close retired lane records"),
        "{}",
        closed.notes
    );
}

#[cfg(test)]
mod review_and_evidence;
#[cfg(test)]
mod lane_reuse;
