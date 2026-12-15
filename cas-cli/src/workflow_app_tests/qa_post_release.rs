//! `qa_post_release` through the `cas` application: batch receipt offers,
//! inbox boundaries and the post-release CLI reach MCP services, hooks and
//! the factory queue.

use crate::config::Config;
use crate::mcp::tools::core::task::close_refusal;
use crate::mcp::{CasCore, CasService};
use crate::ops::qa_workflow_hooks::test_hooks::QaTestHooks;
use crate::qa_ledger::Application;
use crate::qa_post_release::*;
use cas_core::hooks::types::HookInput;
use cas_types::{Task, TaskType};
use chrono::{DateTime, Utc};
use rmcp::{ErrorData, handler::server::wrapper::Parameters, model::CallToolResult};
use serde_json::json;
use std::fs;
use std::path::Path;

trait PostReleaseTestHooks {
    fn stale_claim(&self, root: &Path, session: &str, row: i64, worker: &str) -> bool;
    fn service(&self, root: &Path, agent: &str) -> impl QaService;
    fn surface_inbox(&self, root: &Path, input: &HookInput) -> Option<String>;
    fn record_refusal(
        &self,
        root: &Path,
        id: &str,
        code: &str,
        next_action: &str,
        message: &str,
    ) -> anyhow::Result<()>;
}

trait QaService {
    async fn verify(
        &self,
        request: cas_mcp::VerificationRequest,
    ) -> Result<CallToolResult, ErrorData>;
    async fn coordinate(
        &self,
        request: cas_mcp::CoordinationRequest,
    ) -> Result<CallToolResult, ErrorData>;
    async fn close_covered(&self, receipt: &cas_store::QaBatchReceipt);
}

impl PostReleaseTestHooks for Application {
    fn stale_claim(&self, root: &Path, session: &str, row: i64, worker: &str) -> bool {
        use crate::ui::factory::daemon::runtime::prompt_queue_jobs::{
            ClaimOutcome, run_claim_for_inject,
        };
        run_claim_for_inject(root, session, row, worker, worker, 1).outcome == ClaimOutcome::Stale
    }

    fn service(&self, root: &Path, agent: &str) -> impl QaService {
        let core = CasCore::with_daemon(root.to_owned(), None, None);
        core.set_agent_id_for_testing(agent.into());
        CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        )
    }

    fn surface_inbox(&self, root: &Path, input: &HookInput) -> Option<String> {
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(
            Some(root),
            input,
        )
    }

    fn record_refusal(
        &self,
        root: &Path,
        id: &str,
        code: &str,
        next_action: &str,
        message: &str,
    ) -> anyhow::Result<()> {
        let reply = close_refusal::gate(code, next_action, message);
        close_refusal::record(root, id, &Ok(reply))
    }
}

impl QaService for CasService {
    async fn verify(
        &self,
        request: cas_mcp::VerificationRequest,
    ) -> Result<CallToolResult, ErrorData> {
        self.verification(Parameters(request)).await
    }

    async fn coordinate(
        &self,
        request: cas_mcp::CoordinationRequest,
    ) -> Result<CallToolResult, ErrorData> {
        self.coordination(Parameters(request)).await
    }

    async fn close_covered(&self, receipt: &cas_store::QaBatchReceipt) {
        self.inner.close_release_covered_deliveries(receipt).await;
    }
}

/// cas-4b22: a parked delivery already on origin/<target> gets one
/// supervisor notice per uncovered set naming the exact batch_receipt call.
#[tokio::test]
async fn batch_receipt_offer_names_live_parked_deliveries_once_per_set_cas_3a25() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let git = |args: &[&str]| {
        let out = crate::bounded_process::Command::new("git").arg("-C").arg(project).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "qa@example.test"]);
    git(&["config", "user.name", "QA"]);
    fs::write(project.join(".gitignore"), ".cas/\nartifacts/\nLEDGER.md\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    let anchor = |name: &str| {
        fs::write(project.join(name), name).unwrap();
        git(&["add", name]);
        git(&["commit", "-qm", name]);
        git(&["rev-parse", "HEAD"])
    };
    let live = anchor("live.css");
    git(&["update-ref", "refs/remotes/origin/main", &live]);
    let unpushed = anchor("unpushed.md");
    let cas = crate::store::init_cas_dir(project).unwrap();
    env.set("CAS_ROOT", cas.to_str().unwrap());
    env.set("CAS_CLONE_PATH", project.to_str().unwrap());
    fs::write(cas.join("config.toml"), "[project]\ncanonical_id='batch-offer-fixture'\n[verification]\nenabled=true\n[qa]\nmode='batch'\n").unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("sup-4b22".into(), "release-sup".into(), cas_types::AgentRole::Supervisor);
    supervisor.factory_session = Some("old-session".into());
    crate::store::open_agent_store(&cas).unwrap().register(&supervisor).unwrap();
    let mut unrelated = cas_types::Agent::new_with_role("unrelated".into(), "other-supervisor".into(), cas_types::AgentRole::Supervisor);
    unrelated.registered_at = supervisor.registered_at + chrono::Duration::seconds(1);
    unrelated.factory_session = Some("new-session".into());
    crate::store::open_agent_store(&cas).unwrap().register(&unrelated).unwrap();
    let worker = cas_types::Agent::new_with_role("delivery-worker".into(), "delivery-worker".into(), cas_types::AgentRole::Worker);
    crate::store::open_agent_store(&cas).unwrap().register(&worker).unwrap();
    let tasks = crate::store::open_task_store(&cas).unwrap();
    let mut epic = Task::new("cas-offer-epic".into(), "Offer owner".into());
    epic.task_type = TaskType::Epic;
    epic.epic_verification_owner = Some(supervisor.id.clone());
    tasks.add(&epic).unwrap();
    let unavailable_anchor = "0".repeat(40);
    for (id, head) in [("cas-live", &live), ("cas-unpushed", &unpushed), ("cas-unavailable", &unavailable_anchor)] {
        let mut task = Task::new(id.into(), id.into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(worker.id.clone());
        task.risk = vec![cas_types::TaskRisk::None];
        task.deliverables.factory_branch_anchor = Some(head.clone());
        let branch = format!("factory/delivery-worker-{id}");
        if id != "cas-unavailable" { git(&["branch", &branch, head]); }
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:batch-offer-fixture".into(), target_branch: "main".into() },
            assignee: worker.id.clone(), branch, base_sha: base.clone(),
        });
        tasks.add(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(id.into(), epic.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
        cas_store::defer_qa_batch_evidence(&cas, id, head).unwrap();
    }
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 1);
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 0);
    // cas-8863: unrelated integrations move the target, not its live task set.
    let mut target_tip = live.clone();
    for name in ["unrelated-one", "unrelated-two"] {
        git(&["checkout", "-qb", name, &target_tip]);
        anchor(&format!("{name}.md"));
        git(&["checkout", "-q", "--detach", &target_tip]);
        git(&["merge", "--no-ff", "-qm", name, name]);
        target_tip = git(&["rev-parse", "HEAD"]);
        git(&["update-ref", "refs/remotes/origin/main", &target_tip]);
        assert_eq!(offer_batch_receipts(&cas).unwrap(), 0);
    }
    // A delivery parked later at the already-noticed tip still gets its own offer.
    let mut late = Task::new("cas-late".into(), "late".into());
    late.status = cas_types::TaskStatus::AwaitingMerge;
    late.deliverables.factory_branch_anchor = Some(base.clone());
    tasks.add(&late).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(late.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
    cas_store::defer_qa_batch_evidence(&cas, "cas-late", &base).unwrap();
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 1);
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 0);
    let rows = crate::store::open_supervisor_queue_store(&cas).unwrap().list_pending(&supervisor.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().any(|row| row.payload.contains(&format!("task_ids=[cas-late,cas-live] staging_sha={target_tip}"))),
        "{:?}",
        rows.iter().map(|row| &row.payload).collect::<Vec<_>>()
    );
    let payload = &rows.iter().find(|row| row.payload.contains(&format!("task_ids=[cas-live] staging_sha={live}"))).unwrap().payload;
    assert!(
        payload.contains(&format!("verification action=batch_receipt task_ids=[cas-live] staging_sha={live}")),
        "{payload}"
    );
    assert!(rows.iter().all(|row| !row.payload.contains("cas-unpushed")), "{rows:?}");

    // cas-0f7b: an ownership transfer after queue selection invalidates
    // the old recipient at the actual transport claim, not just emission.
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let old = queue.peek_all(10).unwrap();
    assert!(old.iter().all(|row| row.target == supervisor.name && row.factory_session == supervisor.factory_session));
    epic.epic_verification_owner = Some("remote-owner-not-registered-here".into());
    tasks.update(&epic).unwrap();
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 0);
    for row in &old {
        assert!(Application.stale_claim(&cas, "old-session", row.id, &supervisor.name));
        assert!(queue.queued_prompt(row.id).unwrap().unwrap().processed_at.is_some());
    }
    assert!(crate::store::open_supervisor_queue_store(&cas).unwrap().list_pending(&supervisor.id).unwrap().is_empty());
    epic.epic_verification_owner = Some(unrelated.id.clone());
    tasks.update(&epic).unwrap();
    // cas-3e412: once per set; a new owner does not get a second copy.
    for _ in 0..2 {
        assert_eq!(offer_batch_receipts(&cas).unwrap(), 0);
    }
    assert!(queue.peek_all(10).unwrap().iter().all(|row| row.target != unrelated.name));

    // GH #1656: both delivered tasks remain covered after their worker retires.
    let mut retired = tasks.get("cas-live").unwrap();
    retired.id = "cas-retired".into();
    tasks.add(&retired).unwrap();
    // cas-d31ab: two members share one hold kind, alongside review holds.
    for id in ["cas-held-a", "cas-held-b"] {
        let mut held = retired.clone();
        held.id = id.into();
        held.status = cas_types::TaskStatus::Blocked;
        tasks.add(&held).unwrap();
    }
    crate::store::open_agent_store(&cas).unwrap().unregister(&worker.id).unwrap();
    let ledger = project.join("LEDGER.md");
    fs::write(&ledger, crate::qa_ledger::scaffold(&tasks.get("cas-live").unwrap(), &[], "rev") + "\ncas-live PASS\ncas-retired PASS\ncas-held-a PASS\ncas-held-b PASS\n").unwrap();
    let store = cas_store::SqliteArtifactStore::open(&cas).unwrap();
    let context = crate::artifacts::PublishContext {
        store: &store,
        roots: crate::artifacts::paths::PublishRoots::new(&cas, &project.join("artifacts"), "cas-live"),
        task_id: "cas-live".into(), cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact.id;
    let service = Application.service(&cas, &unrelated.id);
    let request = |kind: &str| serde_json::from_value(serde_json::json!({
        "action": "batch_receipt", "verification_type": kind,
        "task_ids": ["cas-live", "cas-retired", "cas-held-a", "cas-held-b"], "staging_sha": target_tip,
        "ledger_artifact_id": artifact, "ledger_path": ledger, "ledger_author": "external-qa",
    })).unwrap();
    let text = |response: rmcp::model::CallToolResult| response.content.iter()
        .filter_map(|content| match content { rmcp::model::ContentBlock::Text(t) => Some(t.text.as_str()), _ => None })
        .collect::<Vec<_>>().join("\n");
    let qa = text(service.verify(request("task")).await.unwrap());
    let pending_holds = || crate::store::open_supervisor_queue_store(&cas).unwrap()
        .list_pending(&unrelated.id).unwrap().into_iter().filter(|row| {
            serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()["kind"] == "batch_close_hold"
        }).collect::<Vec<_>>();
    assert_eq!(pending_holds().len(), 1, "{qa}");
    let prompts = crate::store::open_prompt_queue_store(&cas).unwrap().peek_all(100).unwrap();
    let holds: Vec<_> = prompts.iter().filter(|row| row.summary.as_deref() == Some("batch_close_hold")).collect();
    assert_eq!(holds.len(), 1);
    assert!(holds.iter().all(|row| crate::supervisor_notices::is_action_envelope(&row.prompt)));
    let receipt = cas_store::list_qa_batch_receipts(&cas, "batch-offer-fixture").unwrap().remove(0);
    let payload: serde_json::Value = serde_json::from_str(&pending_holds()[0].payload).unwrap();
    let context = &payload["context"];
    assert_eq!(context["receipt_id"], receipt.id);
    assert_eq!(context["closed_count"], 0);
    let groups = context["held_by_kind"].as_object().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups["RELEASE_MEMBER_HELD"].as_array().unwrap().len(), 2);
    let mut member_ids = std::collections::BTreeSet::new();
    for member in groups.values().flat_map(|group| group.as_array().unwrap()) {
        let id = member["task_id"].as_str().unwrap();
        member_ids.insert(id.to_string());
        // Complete caller payloads are data, independent of notice prose.
        assert_eq!(member["next_action"], format!(
            "task action=close id={id} commit_receipt={} reason=\"<gate proof>\"", receipt.task_heads[id]));
        assert!(!member["reason"].as_str().unwrap().is_empty());
    }
    assert_eq!(member_ids, ["cas-live", "cas-retired", "cas-held-a", "cas-held-b"].map(String::from).into());
    for id in ["cas-live", "cas-retired", "cas-held-a", "cas-held-b"] {
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, if id.starts_with("cas-held-") { cas_types::TaskStatus::Blocked } else { cas_types::TaskStatus::AwaitingMerge });
        assert_eq!(task.notes.matches(&format!("BATCH_CLOSE_OUTCOME {}:", receipt.id)).count(), 1);
        assert!(pending_holds().iter().any(|row| row.payload.contains(id)));
    }
    // A continuation replay retries ordinary gates without duplicating its notice or outcome.
    service.close_covered(&receipt).await;
    assert_eq!(pending_holds().len(), 1);
    for id in ["cas-live", "cas-retired"] {
        assert_eq!(tasks.get(id).unwrap().notes.matches(&format!("BATCH_CLOSE_OUTCOME {}:", receipt.id)).count(), 1);
    }
    // A new receipt gets one grouped notice; replay of that receipt stays quiet.
    let qa = text(service.verify(request("task")).await.unwrap());
    assert_eq!(pending_holds().len(), 2);
    // cas-809a: an epic takes no receipt of its own, so its status names the child receipts covering it.
    let mut train = Task::new("cas-train".into(), "train".into());
    train.task_type = cas_types::TaskType::Epic;
    tasks.add(&train).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new("cas-live".into(), "cas-train".into(), cas_types::DependencyType::ParentChild)).unwrap();
    // cas-c041: once a post-merge reopen retires the active anchor, close reads the same receipt qa_status does.
    let mut reopened = tasks.get("cas-live").unwrap();
    let retired = reopened.deliverables.factory_branch_anchor.take().unwrap();
    reopened.deliverables.historical_factory_branch_anchors.push(retired);
    crate::qa_batch::ensure_deferred_close(&cas, &reopened, None, None).unwrap();
    let receipt_id = qa.split("qab-").nth(1).map(|rest| format!("qab-{}", rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>())).unwrap();
    let status = text(service.verify(serde_json::from_value(serde_json::json!({
        "action": "qa_status", "task_id": "cas-train",
    })).unwrap()).await.unwrap());
    assert!(status.contains("cas-live") && status.contains(&receipt_id), "{status}");
    // pin: a QA walk must name the remaining delivery-approval gate.

    assert_eq!(tasks.get("cas-live").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
    assert_eq!(offer_batch_receipts(&cas).unwrap(), 1, "only the uncovered late delivery needs a receipt");
    let rows = crate::store::open_supervisor_queue_store(&cas).unwrap().list_pending(&unrelated.id).unwrap();
    let latest = rows.iter().filter(|row| row.payload.contains("batch_receipt_offer"))
        .max_by_key(|row| row.id).unwrap();
    assert!(!latest.payload.contains("cas-live"), "covered anchor cannot be re-offered: {latest:?}");
    let refused = service.verify(request("release")).await.unwrap_err();
    assert!(refused.message.contains("RELEASE_REVIEW_COMPUTED"));
    assert!(cas_store::release_verdicts_for_task(&cas, "batch-offer-fixture", "cas-live").unwrap().is_empty());
    for id in ["cas-live", "cas-retired"] {
        assert_eq!(tasks.get(id).unwrap().status, cas_types::TaskStatus::AwaitingMerge);
    }

}

#[tokio::test]
async fn legacy_batch_overdue_is_withheld_at_inbox_boundaries_cas_0f7b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "batch-owner");
    env.set("CAS_FACTORY_SESSION", "batch-session");
    for hook in [false, true] {
        for delivered in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(dir.path()).unwrap();
            env.set("CAS_ROOT", root.to_str().unwrap());
            let mut owner = cas_types::Agent::new_with_role("batch-owner-id".into(), "batch-owner".into(), cas_types::AgentRole::Supervisor);
            owner.factory_session = Some("batch-session".into());
            crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
            let body = format!("obsolete-batch-{}", uuid::Uuid::new_v4());
            crate::supervisor_notices::enqueue(&root, &crate::supervisor_notices::Recipient::agent(&owner), "qa_batch_overdue", &body, "legacy").unwrap();
            let queue = crate::store::open_prompt_queue_store(&root).unwrap();
            let row = queue.peek_all(10).unwrap().remove(0);
            if delivered { queue.mark_transport_delivered(row.id).unwrap(); }
            if hook {
                let input = cas_core::hooks::types::HookInput {
                    agent_role: Some("supervisor".into()),
                    hook_event_name: "UserPromptSubmit".into(),
                    user_prompt: Some(format!("CAS wake: message {} from supervisor", row.id)),
                    ..Default::default()
                };
                let output = Application.surface_inbox(&root, &input);
                assert!(!output.is_some_and(|output| output.contains(&body)));
            } else {
                let service = Application.service(&root, &owner.id);
                let result = service.coordinate(serde_json::from_value(json!({"action":"inbox_poll", "notification_id":row.id})).unwrap()).await.unwrap();
                assert!(result.content.iter().all(|content| match content {
                    rmcp::model::ContentBlock::Text(text) => !text.text.contains(&body),
                    _ => true,
                }));
            }
            assert!(queue.queued_prompt(row.id).unwrap().is_some());
            let pending = crate::store::open_supervisor_queue_store(&root).unwrap().list_pending(&owner.id).unwrap();
            assert!(pending.is_empty(), "hook={hook} delivered={delivered}: {pending:?}");
        }
    }
}

#[test]
fn qa_post_release_verdict_sequences() {
    let start = DateTime::parse_from_rfc3339("2026-10-21T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let good = json!({"ok":true,"alarms":[],"checked_at":start,
        "readback":{"journey":"signup","subject":"opaque-1","invariants":["workspace"],"ok":true}});
    let no_readback = json!({"ok":true,"alarms":[],"checked_at":start});
    let mut alarm = good.clone();
    alarm["alarms"] = json!([{"id":"missing","summary":"Missing workspace","count":1}]);
    let mut bad_readback = good.clone();
    bad_readback["readback"]["ok"] = json!(false);
    let mut not_ok = good.clone();
    not_ok["ok"] = json!(false);
    for (name, minutes, outputs, expected) in [
        ("open", 10, vec![Some(good.clone())], Verdict::Pending),
        (
            "clean",
            30,
            vec![
                Some(good.clone()),
                Some(no_readback.clone()),
                Some(good.clone()),
            ],
            Verdict::Clean,
        ),
        ("alarm", 1, vec![Some(alarm)], Verdict::Failed),
        ("error", 1, vec![None], Verdict::Failed),
        (
            "readback failed",
            1,
            vec![Some(bad_readback)],
            Verdict::Failed,
        ),
        ("not ok", 1, vec![Some(not_ok)], Verdict::Failed),
        (
            "missing readback",
            30,
            vec![Some(no_readback.clone()); 3],
            Verdict::Failed,
        ),
        ("missing run", 31, vec![Some(good)], Verdict::Failed),
    ] {
        let receipt = Receipt {
            epic: "cas-epic".into(),
            sha: "a".repeat(40),
            started_at: start,
            window_mins: 30,
            interval_mins: 15,
            watch_first: Vec::new(),
            runs: outputs
                .into_iter()
                .enumerate()
                .map(|(i, output)| Run {
                    at: start + chrono::Duration::minutes(i as i64 * 15),
                    error: output.is_none().then(|| "timeout".into()),
                    output: output.map(|v| serde_json::from_value(v).unwrap()),
                })
                .collect(),
        };
        assert_eq!(
            receipt.verdict(start + chrono::Duration::minutes(minutes)),
            expected,
            "{name}"
        );
    }
    // Exercise the persisted start -> real bounded probe -> final receipt path.
    use cas_store::TaskStore;
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("QA_READ_TOKEN", "read-only-test-token");
    env.set("POST_RELEASE_PRIVATE", "must-not-inherit");
    let dir = tempfile::tempdir().unwrap();
    let cas = dir.path().join(".cas");
    fs::create_dir_all(&cas).unwrap();
    let tasks = crate::store::open_task_store_local(&cas).unwrap();
    tasks.init().unwrap();
    let mut epic = Task::new("cas-probe".into(), "Observe release".into());
    epic.task_type = TaskType::Epic;
    tasks.add(&epic).unwrap();
    // An unconfigured server must not spawn a task (no Tokio runtime here).
    spawn_runner(cas.clone());
    assert!(!cas.join("post-release").exists());
    let mut config = Config::default();
    for (key, value) in [
        ("command", "./check"),
        ("window_mins", "1"),
        ("interval_mins", "1"),
        ("timeout_secs", "2"),
        ("release_branches", "main"),
        ("env", "QA_READ_TOKEN"),
    ] {
        let key = format!("qa.post_release.{key}");
        config.set(&key, value).unwrap();
        assert_eq!(config.get(&key).as_deref(), Some(value));
        assert!(config.list().contains(&(key, value.into())));
    }
    config
        .set(
            "factory.artifacts_root",
            dir.path().join("artifacts").to_str().unwrap(),
        )
        .unwrap();
    config.save(&cas).unwrap();
    let lease = project_runner_lease(&cas).unwrap().unwrap();
    assert!(
        project_runner_lease(&cas).unwrap().is_none(),
        "only one project runner may own the lease"
    );
    drop(lease);
    assert!(
        project_runner_lease(&cas).unwrap().is_some(),
        "an exited owner releases the lease"
    );
    let observation_lock = lock(&cas, &epic.id).unwrap();
    assert!(
        lock_contention(&lock(&cas, &epic.id).unwrap_err()),
        "wrapped observation contention is a silent retry"
    );
    drop(observation_lock);
    let probe = dir.path().join("check");
    fs::write(&probe,format!("#!/bin/sh\n[ -z \"$POST_RELEASE_PRIVATE\" ] && [ \"$QA_READ_TOKEN\" = read-only-test-token ] || exit 1\nprintf '%s' '{}'\n",serde_json::json!({"ok":true,"alarms":[],"checked_at":start,"readback":{"journey":"signup","subject":"opaque-1","invariants":["workspace"],"ok":true}}))).unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
    let sha = "b".repeat(40);
    env.set("CAS_ROOT", &cas);
    Application.run_cli([
        "cas",
        "qa",
        "post-release",
        "start",
        "--epic",
        &epic.id,
        "--sha",
        &sha,
    ])
    .unwrap();
    let started = load(&cas, &epic.id).unwrap().unwrap();
    assert_eq!(
        crate::qa_post_release::start(&cas, &epic.id, &sha).unwrap().started_at,
        started.started_at,
        "same SHA start is idempotent"
    );
    tick(&cas).unwrap();
    let mut receipt = load(&cas, &epic.id).unwrap().unwrap();
    assert_eq!(receipt.runs.len(), 1);
    assert_eq!(receipt.verdict(Utc::now()), Verdict::Pending);
    receipt.started_at = Utc::now() - chrono::Duration::minutes(1);
    save(&cas, &receipt).unwrap();
    tick(&cas).unwrap();
    let receipt = load(&cas, &epic.id).unwrap().unwrap();
    assert_eq!(receipt.verdict(Utc::now()), Verdict::Clean, "{receipt:?}");
    assert!(gate(&cas, &tasks.get(&epic.id).unwrap(), false).is_none());
    Application.run_cli([
        "cas",
        "qa",
        "post-release",
        "status",
        "--epic",
        &epic.id,
        "--json",
    ])
    .unwrap();
    let artifact_base = crate::config::resolved_factory_artifacts_root(
        config.factory().artifacts_root.as_deref(),
    );
    assert!(
        crate::config::project_factory_artifacts_root(&cas, &artifact_base)
            .join(&epic.id)
            .join("post-release.json")
            .exists()
    );
}

#[test]
fn terminal_close_hold_notices_retire_before_transport_gh1813() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "close-holds");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.factory_session = Some("close-holds".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let mut task = cas_types::Task::new("cas-held".into(), "close held".into());
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    tasks.add(&task).unwrap();
    let mut other = cas_types::Task::new("cas-still-held".into(), "remaining hold".into());
    tasks.add(&other).unwrap();
    Application.record_refusal(&root, &task.id, "fixture_gate", "resolve_fixture", "held").unwrap();
    crate::supervisor_notices::enqueue_keyed(&root, &crate::supervisor_notices::Recipient::agent(&supervisor),
        "batch_close_hold", "held", "fixture-hold", Some(serde_json::json!({"held_by_kind": {"fixture_gate": [{"task_id":task.id}, {"task_id":other.id}]}}))).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    for row in &rows { assert!(batch_notice_deliverable(&root, queue.as_ref(), row).unwrap()); }
    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();
    for row in &rows {
        assert!(!batch_notice_deliverable(&root, queue.as_ref(), row).unwrap());
        assert!(queue.queued_prompt(row.id).unwrap().unwrap().processed_at.is_some());
    }
    let remaining = queue.peek_all(10).unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].prompt.contains(&other.id));
    assert!(!remaining[0].prompt.contains(&task.id));
    assert!(batch_notice_deliverable(&root, queue.as_ref(), &remaining[0]).unwrap());
    other.status = cas_types::TaskStatus::Closed;
    tasks.update(&other).unwrap();
    assert!(!batch_notice_deliverable(&root, queue.as_ref(), &remaining[0]).unwrap());
}

/// GH #2485: a recovery or review notice outlives the state it reported. It is
/// retired at the transport boundary once its task closed, re-delivered or
/// moved to a newer dispatch.
#[test]
fn closed_or_superseded_recovery_notices_retire_before_transport_gh2485() {
    use cas_types::{AgentRole, Task, TaskStatus};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "stale-notices");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("stale-notices".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let anchor = "a".repeat(40);
    let mut landed = Task::new("cas-landed".into(), "landed delivery".into());
    landed.status = TaskStatus::AwaitingMerge;
    landed.deliverables.factory_branch_anchor = Some(anchor.clone());
    tasks.add(&landed).unwrap();
    let mut review = Task::new("cas-review".into(), "reviewed delivery".into());
    review.deliverables.factory_branch_anchor = Some(anchor.clone());
    tasks.add(&review).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(&root, &review.id, "worker", "owner",
        &cas_types::VerificationProofBoundary::task_at(cas_types::RepositoryProofBoundary {
            peer_premerge: None, repository_root: "/fixture".into(), worktree_root: "/fixture".into(),
            head_commit: anchor.clone(), state_digest: "state".into(), target_branch: None, anchor_commits: vec![anchor.clone()],
        }), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
    let to = crate::supervisor_notices::Recipient::agent(&supervisor);
    let send = |kind: &str, detail: &str, context: serde_json::Value| {
        crate::supervisor_notices::enqueue_with_context(&root, &to, kind, detail, detail, Some(context)).unwrap();
    };
    send("post_merge_close_recovery", "recovery", serde_json::json!({"task_id": landed.id, "delivery": anchor}));
    send("premerge_verification", "current", serde_json::json!({"task_id": review.id, "dispatch_id": dispatch.id}));
    send("premerge_verification", "superseded", serde_json::json!({"task_id": review.id, "dispatch_id": "vdispatch-old"}));
    for (detail, dispatch) in [("legacy-open", dispatch.id.as_str()), ("legacy-lost", "vdispatch-unknown")] {
        crate::supervisor_notices::enqueue(&root, &to, "premerge_verification", detail, &format!("{dispatch}:rejected")).unwrap();
    }
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 5);
    let row = |detail: &str| rows.iter().find(|row| row.prompt.contains(detail)).unwrap();
    let deliverable = |detail: &str| batch_notice_deliverable(&root, queue.as_ref(), row(detail)).unwrap();
    assert!(deliverable("recovery"));
    assert!(deliverable("current"));
    assert!(deliverable("legacy-open"));
    assert!(batch_notice_deliverable(&root, queue.as_ref(), row("legacy-lost")).is_err(), "an unresolvable notice is held, not retired");
    assert!(!deliverable("superseded"));
    assert!(queue.queued_prompt(row("superseded").id).unwrap().unwrap().processed_at.is_some());
    for task in [&mut landed, &mut review] {
        task.status = TaskStatus::Closed;
        tasks.update(task).unwrap();
    }
    assert!(!deliverable("recovery"));
    assert!(!deliverable("current"));
    assert!(!deliverable("legacy-open"));
}
