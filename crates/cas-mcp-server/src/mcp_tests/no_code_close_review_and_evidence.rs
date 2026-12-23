//! `no_code_close_review_and_evidence` tests that need nothing from the `cas` application.

use crate::test_fixtures::no_code_close::*;
use cas_types::{Task, TaskStatus, TaskType};
use crate::test_env_guard::TestEnvGuard;

/// cas-b38a: a code methodology keeps the evidence measurement. A test-first
/// task with no commit of its own is not closed on evidence alone.
#[tokio::test]
async fn evidence_does_not_close_a_code_task_without_its_commits_cas_b38a() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-nc09";
    let mut task = parked_ops_task(id);
    task.execution_note = Some("test-first".into());
    f.put(&task);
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
    assert!(
        response.contains("EVIDENCE ONLY CLOSE REJECTED"),
        "{response}"
    );
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge);
}

#[tokio::test]
async fn no_code_qa_evidence_on_foreign_task_branch_measures_no_code_paths_gh1177() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "staging");
    let id = "cas-f178";
    let branch = format!("{LANE}-{id}");
    git(f.dir.path(), &["branch", &branch, LANE]);
    let mut task = assigned(id, TaskType::Task, "staging");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PR.into());
    f.put(&task);
    let proof = f.artifact(id);
    let response = call(&f.supervisor, serde_json::json!({
        "action": "close", "id": id, "reason": "Read-only diagnosis retained as an artifact",
        "evidence_only": true, "evidence_only_artifact_path": proof,
        "evidence_only_reference": PR,
    })).await;
    assert_closed_without_lane(&f, id, &response);
    let evidence = f.task(id).deliverables.evidence_only.expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
}

/// GH #2256: a peer review keeps its original empty source when a new
/// supervisor owns the Open task. Approval never erases reachable delivery.
#[tokio::test]
async fn approved_peer_review_no_delivery_missing_supervisor_lane_cas_e0ee() {
    let mut env = TestEnvGuard::temp_home();
    for case in ["unchanged", "missing", "foreign-tip", "remote-own", "bound-own"] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let id = "cas-e0ee";
        let source = if case == "foreign-tip" {
            "factory/nocode-worker-cas-e0ee"
        } else { "factory/peer-reviewer" };
        let side = "factory/earlier-review-work";
        let base = git(repo, &["rev-parse", "main"]);
        if case == "foreign-tip" {
            // cas-f8f8: the per-task source is gone, while the reusable
            // worker lane belongs to another task and must remain untouched.
            assert!(git(repo, &["for-each-ref", "--format=%(refname)",
                &format!("refs/heads/{source}"), &format!("refs/remotes/origin/{source}")]).is_empty());
            assert_eq!(git(repo, &["log", "-1", "--format=%s", LANE]), OTHER);
        } else {
            git(repo, &["branch", source, "main"]);
        }
        let own = if case.ends_with("own") {
            let checkout = f.cas_dir().join("worktrees").join(WORKER);
            git(&checkout, &["checkout", "-q", "-b", side, "main"]);
            git(&checkout, &["commit", "-q", "--allow-empty", "-m", "fix(cas-e0ee): earlier delivery"]);
            let own = git(&checkout, &["rev-parse", "HEAD"]);
            git(&checkout, &["push", "-q", "origin", side]);
            git(&checkout, &["checkout", "-q", LANE]);
            git(repo, &["branch", "-D", side]);
            Some(own)
        } else { None };
        if case == "missing" {
            git(repo, &["branch", "-D", source]);
        }
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        let source_assignee = if case == "foreign-tip" { WORKER } else { "peer-reviewer" };
        task.assignee = Some(if case == "foreign-tip" { WORKER } else { "nocode-supervisor-session" }.into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: source_assignee.into(), branch: source.into(), base_sha: base,
        });
        let original_start = task.deliverables.factory_branch_start.clone();
        f.put(&task);
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        let boundary = if case == "bound-own" {
            cas_types::VerificationProofBoundary::task_at(
                crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_with_anchors(
                    repo, repo, vec![own.clone().unwrap()],
                ).unwrap(),
            )
        } else { cas_types::VerificationProofBoundary::task() };
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.cas_dir(), id, "nocode-supervisor-session", "nocode-supervisor-session",
            &boundary, chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::approved(
            format!("ver-review-{case}"), id.into(), "Read-only review approved".into(),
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
        let response = call(&f.supervisor, serde_json::json!({
            "action":"close", "id":id, "no_delivery":true,
            "reason":"Peer review completed without code delivery",
        })).await;
        if let Some(own) = own {
            assert_eq!(f.task(id).status, TaskStatus::Open, "{case}: {response}");
            assert!(response.contains("G-47"), "{case}: {response}");
            // SHA and ref are actionable delivery data, independent of prose.
            assert!(response.contains(&own), "{case}: {response}");
            assert!(response.contains(&format!("refs/remotes/origin/{side}")), "{case}: {response}");
        } else {
            assert_closed_without_lane(&f, id, &response);
            assert_eq!(f.task(id).deliverables.factory_branch_start, original_start);
            assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
            if case == "foreign-tip" {
                assert_eq!(git(repo, &["rev-parse", LANE]), f.foreign_tip);
                assert_eq!(git(repo, &["rev-parse", &format!("origin/{LANE}")]), f.foreign_tip);
            }
        }
    }
}
