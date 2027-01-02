//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/tests.rs` that need the `cas` application.

use std::path::{Path, PathBuf};

use cas_types::{Task, Verification, VerificationDispatch, VerificationProvenance, VerificationStatus};
use rmcp::ErrorData as McpError;

use crate::bounded_process::Command;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::review_tier;
use crate::mcp::tools::core::workflow::premerge_verification::{
    Candidate,
    CandidatePreparation,
    MergeClaim,
    TargetAdvance,
    approved_queued_dispatch,
    automatic,
    bound_candidate_key,
    bounded_candidate_preparation,
    candidate_for_dispatch,
    candidate_preparation_notice,
    carryover,
    claim_queued_merge,
    claimed_queued_merge,
    context_digest,
    cycle,
    git,
    held_allows_trunk,
    notify_if_retired,
    original_candidate_for_dispatch,
    premerge_verification_refusal,
    premerge_verification_refusal as fail,
    queued_merge_marker,
    record_queued_merge,
    review_scope,
};
use crate::test_env_guard::TestEnvGuard;
use cas_review_facts::verdict::waiting_on_exhausted_accounts;
pub(super) use crate::mcp::test_fixtures::premerge_verification::*;
pub(super) use crate::mcp::test_fixtures::premerge_verification::run;

mod candidate_reuse;
mod landing_review;

#[tokio::test]
async fn premerge_rejection_round_policy_replays_cas_ed08() {
    replay_premerge_rejection(false).await;
}

#[tokio::test]
async fn premerge_rejection_receipt_returns_from_blocked_cas_ed08() {
    replay_premerge_rejection(true).await;
}

async fn replay_premerge_rejection(transactional: bool) {
    use cas_types::VerificationIssue;

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.set_agent_id_for_testing(owner.id.clone());
    let simplicity: VerificationIssue = serde_json::from_value(serde_json::json!({
        "file": "scripts/ci-queue-flakes.py", "line": 320,
        "severity": "blocking", "category": "unnecessary_complexity", "impact": "correctness",
        "problem": "duplicate parser drops --expect", "triage": {"severity": "broken", "reach": "secondary",
            "repro": "run with --expect 1 and an empty queue; the command incorrectly succeeds"}
    })).unwrap();
    let data_loss: VerificationIssue = serde_json::from_value(serde_json::json!({
        "file": "cas-cli/src/factory_review_scratch.rs", "line": 1221,
        "severity": "blocking", "category": "missing_validation", "impact": "safety",
        "problem": "citation protection bypass", "triage": {"severity": "data_loss", "reach": "secondary", "repro": "replayed on the delivery"}
    })).unwrap();
    env.set("CAS_FACTORY_SESSION", "ed08-fixture");
    let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some("ed08-fixture".into());
    worker.pid = Some(std::process::id());
    core.open_agent_store().unwrap().register(&worker).unwrap();
    let mut retired = cas_types::Agent::new_with_role("retired-id".into(), "retired-worker".into(), cas_types::AgentRole::Worker);
    retired.factory_session = Some("ed08-fixture".into());
    retired.status = cas_types::AgentStatus::Shutdown;
    core.open_agent_store().unwrap().register(&retired).unwrap();
    let mut stale = cas_types::Agent::new_with_role("stale-id".into(), "stale-worker".into(), cas_types::AgentRole::Worker);
    stale.factory_session = Some("stale-fixture".into());
    stale.pid = Some(std::process::id());
    stale.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
    core.open_agent_store().unwrap().register(&stale).unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\nadvisory_only=false\n").unwrap();
    let mut cases = vec![
        ("cas-2f46", vec![simplicity.clone()], true),
        ("cas-d740", vec![data_loss], true),
        ("cas-a79e", vec![simplicity.clone()], true),
        ("cas-25ad", vec![simplicity.clone()], true),
        ("dead_owner", vec![simplicity.clone()], true),
        ("stale_owner", vec![simplicity.clone()], true),
        ("empty", vec![], false),
        ("unavailable", vec![simplicity.clone()], false),
        ("blocked", vec![simplicity.clone()], false),
        ("failing_tests", vec![simplicity.clone()], false),
    ];
    for category in ["documentation", "evidence"] {
        let mut issue = simplicity.clone();
        issue.category = category.into();
        issue.problem = "AC3 evidence is missing".into();
        cases.push((category, vec![issue], true));
    }
    cases.push(("artifact_repair", vec![simplicity.clone()], true));
    if transactional { cases = vec![("transactional", vec![simplicity.clone()], true)]; }
    let mut expected_worker_prompts = std::collections::HashMap::<&str, usize>::new();
    for (name, issues, eligible) in cases {
        let owner_name = match name {
            "unavailable" => "absent", "dead_owner" => retired.name.as_str(), "stale_owner" => stale.name.as_str(), _ => worker.name.as_str(),
        };
        run(repo, &["checkout", "-q", "--detach", &source]);
        run(repo, &["update-ref", "refs/heads/factory/w", &source]);
        let mut task = Task::new(name.into(), "Review".into());
        task.assignee = Some(owner_name.into());
        task.origin_project = Some("fixture".into());
        task.status = if name == "blocked" { cas_types::TaskStatus::Blocked } else { cas_types::TaskStatus::AwaitingMerge };
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.parked_branch = Some("factory/w".into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "factory/w".into(), assignee: worker.name.clone(), base_sha: base.clone(),
        });
        if transactional {
            task.status = cas_types::TaskStatus::InProgress;
            task.pending_verification = true;
            task.deliverables.factory_branch_anchor = None;
            task.deliverables.work_target = task.deliverables.factory_branch_start.as_ref().map(|start| start.work_target.clone());
        }
        core.open_task_store().unwrap().add(&task).unwrap();
        let decide = |note: &str| core.cas_task_notes(rmcp::handler::server::wrapper::Parameters(
            crate::mcp::tools::TaskNotesRequest {
                id: task.id.clone(), note_type: "decision".into(), note: note.into(), reason: None, supervisor_override: None,
            }
        ));
        // A ruling the reviewer already had does not amend anything afterwards.
        if name == "documentation" { decide("AC3 reads by its outcome").await.unwrap(); }
        if name == "failing_tests" {
            cas_review_facts::failing_tests::record_failing_tests(&root, &task.id, &["ui::list::sorts".into()]);
        }
        let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
        let dispatch = if transactional {
            let cas_types::ClaimResult::Success(lease) = core.open_agent_store().unwrap()
                .try_claim(&task.id, &worker.id, 600, Some(&owner.id)).unwrap() else { panic!("fixture lease"); };
            let input = cas_types::WorkerCompletionReceiptInput {
                task_id: task.id.clone(), worker_agent_id: worker.id.clone(), repo_selector: "project:fixture".into(),
                source_branch: "factory/w".into(), commit_sha: source.clone(), merge_base_sha: base.clone(),
                target_branch: "main".into(), target_sha: base.clone(), proof_reference: "fixture-proof".into(),
                scope_summary: "bounded repair".into(), artifact_path: None,
            };
            let receipt = cas_store::build_worker_completion_receipt(&input, &worker.name, chrono::Utc::now());
            cas_store::create_worker_delivery_with_dispatch_for_lease_at_repository(&root, &receipt,
                cas_types::WorkerDeliveryState::AwaitingVerification, &worker.id, lease.epoch, &owner.id,
                deadline, &candidate.proof).unwrap().1
        } else {
            cas_store::create_verification_dispatch_bound(&root, &task.id, &worker.id, &owner.id,
                &cas_types::VerificationProofBoundary::task_at(candidate.proof), deadline, false).unwrap()
        };
        let mut verdict = Verification::new(format!("ver-{name}"), task.id.clone());
        verdict.status = VerificationStatus::Rejected;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id.clone());
        verdict.issues = issues.clone();
        if name == "cas-25ad" {
            assert!(record_queued_merge(&root, &dispatch.id));
        }
        if name == "cas-a79e" {
            let answer = serde_json::json!({"coverage":r#"{"task goal":"findings"}"#, "status": "rejected", "summary": "Review findings",
                "issues": serde_json::to_string(&issues).unwrap()}).to_string();
            let output = root.join("verification-runs").join(&dispatch.id);
            std::fs::create_dir_all(&output).unwrap();
            automatic::launch_with_runner(&core, &task, &dispatch, output.join("verdict.json"), move |_, _, _| {
                let mut run = Command::new("true").output().map_err(|e| e.to_string())?;
                run.stdout = answer.clone().into_bytes();
                Ok((automatic::HarnessRun::Exited(run), None))
            }).unwrap().unwrap().join().unwrap();
        } else {
            core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(crate::mcp::tools::VerificationAddRequest {
                task_id: task.id.clone(), status: "rejected".into(), summary: "Review findings".into(),
                confidence: Some(1.0), coverage: Some(r#"{"task goal":"findings"}"#.into()), approach: None, issues: Some(serde_json::to_string(&issues).unwrap()),
                files_reviewed: Some("work.txt".into()), duration_ms: None,
                verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
            })).await.unwrap();
        }
        for _ in 0..2 {
            assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_none());
            core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
        }
        let mut current = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert_eq!(current.status, if eligible { cas_types::TaskStatus::Open } else { task.status }, "{name}");
        assert_eq!(current.assignee, task.assignee);
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(200).unwrap();
        let worker_prompts: Vec<_> = prompts.iter().filter(|p| p.target == owner_name).collect();
        // Each eligible dispatch adds exactly one worker prompt, even on replay.
        let expected = expected_worker_prompts.entry(owner_name).or_default();
        *expected += usize::from(eligible);
        assert_eq!(worker_prompts.len(), *expected, "{name}");
        // A dead owner is relaunched once, so the prompt has a worker to reach;
        // a running one is woken in its own session and never recycled.
        let session = if name == "stale_owner" { "stale-fixture" } else { "ed08-fixture" };
        let relaunch_pending = crate::store::open_spawn_queue_store(&root).unwrap()
            .has_pending_spawn(owner_name, Some(session)).unwrap();
        assert_eq!(relaunch_pending, name == "dead_owner", "{name}");
        if name == "stale_owner" {
            assert!(worker_prompts.iter().all(|p| p.factory_session.as_deref() == Some(session)), "{worker_prompts:?}");
        }
        if eligible {
            assert!(worker_prompts.iter().any(|p| p.prompt.contains(&serde_json::to_string(&issues).unwrap())), "{name}");
            let receipt = serde_json::to_value(&current.deliverables).unwrap();
            assert_eq!(receipt["premerge_repair"]["dispatch_id"], dispatch.id);
            assert_eq!(receipt["premerge_repair"]["rejected_anchor"], source);
            if transactional {
                let (_, delivery) = cas_store::get_latest_worker_delivery(&root, &task.id).unwrap().unwrap();
                assert_eq!(delivery.state, cas_types::WorkerDeliveryState::ChangesRequested);
                assert!(!current.pending_verification);
                assert!(crate::store::open_supervisor_queue_store(&root).unwrap().poll(&owner.id, 20).unwrap().is_empty());
                continue;
            }
            let main_moved = (name == "cas-25ad").then(|| {
                run(repo, &["checkout", "-q", "main"]);
                let moved = commit_file(repo, "sibling.txt", "unrelated\n", "main moves");
                run(repo, &["checkout", "-q", "--detach", &source]);
                moved
            });
            automatic::notify_retired(&core, &dispatch);
            let outcomes: Vec<String> = crate::store::open_supervisor_queue_store(&root).unwrap().poll(&owner.id, 20).unwrap()
                .iter().map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
                .filter(|notice| notice["kind"] == "merge_outcome")
                .map(|notice| notice["detail"].as_str().unwrap_or_default().to_string()).collect();
            let moved = main_moved.as_ref().map(|moved| {
                run(repo, &["update-ref", "refs/heads/main", &base]);
                format!("Since the review, main moved from {} to {}.", &base[..12], &moved[..12])
            });
            assert!(matches!(&outcomes[..], [detail] if detail.contains("rejected the delivery")
                && (main_moved.is_none() || detail.contains("dropped"))
                && detail.contains("one automatic repair") && !detail.contains("Request it again")
                && detail.contains("Blocking findings: ") && issues.iter().all(|issue| detail.contains(&issue.problem))
                && moved.as_ref().map_or(!detail.contains("moved"), |moved| detail.contains(moved.as_str()))),
                "{name}: {outcomes:?}");
            // Restart reads the portable receipt. A re-park of identical
            // source must not mint another review, even after invalidation.
            current.status = task.status;
            current.deliverables.factory_branch_anchor = Some(source.clone());
            current.deliverables.parked_branch = Some("factory/w".into());
            core.open_task_store().unwrap().update(&current).unwrap();
            let restarted = CasCore::with_daemon(root.clone(), None, None);
            let refused = restarted.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
            assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit");
            // Even an old merge caller snapshot cannot discard the persisted guard.
            let stale = restarted.prepare_premerge_verification(&task, repo, "factory/w", "main").unwrap_err();
            assert_eq!(stale.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit");
            assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
            if matches!(name, "documentation" | "evidence") {
                let refuses = |current: &Task, step: &str| {
                    let refused = restarted.prepare_premerge_verification(current, repo, "factory/w", "main").unwrap_err();
                    assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit", "{name} {step}");
                    let minted = cas_store::create_verification_dispatch(&root, &task.id, &worker.id, &owner.id,
                        chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap_err();
                    assert!(matches!(minted, cas_store::StoreError::PremergeRepairRequiresNewCommit { .. }), "{name} {step}: {minted:?}");
                };
                decide(&format!("AC3 requirements unchanged, review {} stands", dispatch.id)).await.unwrap();
                refuses(&current, "restated");
                // Amending the criteria alone, with no ruling made on them, changes nothing.
                let original = std::mem::replace(&mut current.acceptance_criteria, "AC3 reads by its outcome".into());
                core.open_task_store().unwrap().update(&current).unwrap();
                refuses(&current, "unattested");
                decide("AC3 amended to read by its outcome").await.unwrap();
                // Restoring the rejected criteria withdraws the amendment the ruling covered.
                let amended = std::mem::replace(&mut current.acceptance_criteria, original);
                core.open_task_store().unwrap().update(&current).unwrap();
                refuses(&current, "restored");
                current.acceptance_criteria = amended;
                core.open_task_store().unwrap().update(&current).unwrap();
                let held = core.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                assert_ne!(held.data.as_ref().map(|data| &data["reason"]), Some(&serde_json::json!("premerge_repair_requires_new_commit")), "{name}");
                let reviewed = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                assert_ne!(reviewed.id, dispatch.id, "{name}");
            }
            if name == "artifact_repair" {
                let config = crate::config::Config::load(&root).unwrap();
                let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
                let [task_dir, _] = crate::config::factory_task_artifact_dirs(&root, &base, &task.id);
                std::fs::create_dir_all(&task_dir).unwrap();
                let worker_core = CasCore::with_daemon(root.clone(), None, None);
                worker_core.set_agent_id_for_testing(worker.id.clone());
                let publish = |target_task: &str, file_path: &Path| {
                    let core_ref = worker_core.clone();
                    let target_task = target_task.to_string();
                    let file_path = file_path.to_path_buf();
                    async move {
                        core_ref.artifact_publish(rmcp::handler::server::wrapper::Parameters(
                            serde_json::from_value(serde_json::json!({
                                "action": "publish", "task_id": target_task, "path": file_path,
                            })).unwrap(),
                        )).await.unwrap();
                    }
                };
                let refuses_store = |current: &Task, step: &str| {
                    let refused = restarted.prepare_premerge_verification(current, repo, "factory/w", "main").unwrap_err();
                    assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit", "{name} {step}");
                    let minted = cas_store::create_verification_dispatch(&root, &task.id, &worker.id, &owner.id,
                        chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap_err();
                    assert!(matches!(minted, cas_store::StoreError::PremergeRepairRequiresNewCommit { .. }), "{name} {step}: {minted:?}");
                };
                let refuses_fs = |current: &Task, step: &str| {
                    let refused = restarted.prepare_premerge_verification(current, repo, "factory/w", "main").unwrap_err();
                    assert_eq!(refused.data.as_ref().unwrap()["reason"], "premerge_repair_requires_new_commit", "{name} {step}");
                };
                // 1. Fresh artifact with NO supervisor decision note: refusal stands.
                let sql_path = task_dir.join("backfill.sql");
                std::fs::write(&sql_path, "UPDATE orders SET status = 'fixed' WHERE id = 1;\n").unwrap();
                publish(&task.id, &sql_path).await;
                let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap().list_for_task(&task.id).unwrap();
                let backfill = artifacts.iter().find(|a| a.name == "backfill.sql").unwrap().clone();
                refuses_store(&current, "without_decision");

                // 2. Worker-authored decision note (not live supervisor authority): refusal stands.
                worker_core.cas_task_notes(rmcp::handler::server::wrapper::Parameters(
                    crate::mcp::tools::TaskNotesRequest {
                        id: task.id.clone(), note_type: "decision".into(),
                        note: "Accept backfill.sql for same-commit re-review".into(),
                        reason: None, supervisor_override: None,
                    },
                )).await.unwrap();
                refuses_store(&current, "worker_decision");

                // 3. Supervisor decision naming an unrelated/absent/substring artifact: refusal stands.
                decide("Accept missing.sql, my-backfill.sql, backfill.sql.bak, and ../other-task/backfill.sql").await.unwrap();
                refuses_store(&current, "unrelated_or_substring");

                // 4. Supervisor decision naming a stale artifact (recorded before rejection): refusal stands.
                let stale_path = task_dir.join("stale.sql");
                std::fs::write(&stale_path, "SELECT 1;\n").unwrap();
                publish(&task.id, &stale_path).await;
                let stale_art = cas_store::SqliteArtifactStore::open(&root).unwrap()
                    .list_for_task(&task.id).unwrap().into_iter().find(|a| a.name == "stale.sql").unwrap();
                {
                    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
                    let old_ts = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
                    conn.execute("UPDATE artifacts SET created_at = ?2 WHERE id = ?1",
                        rusqlite::params![stale_art.id, old_ts]).unwrap();
                }
                decide("Accept stale.sql for same-commit re-review").await.unwrap();
                refuses_store(&current, "stale_artifact");

                // 5. Other-task artifact cannot unlock this task's re-review.
                let foreign = Task::new("cas-foreign-art".into(), "Foreign".into());
                core.open_task_store().unwrap().add(&foreign).unwrap();
                let [foreign_dir, _] = crate::config::factory_task_artifact_dirs(&root, &base, &foreign.id);
                std::fs::create_dir_all(&foreign_dir).unwrap();
                let foreign_path = foreign_dir.join("foreign.sql");
                std::fs::write(&foreign_path, "SELECT 2;\n").unwrap();
                publish(&foreign.id, &foreign_path).await;
                let foreign_art = cas_store::SqliteArtifactStore::open(&root).unwrap()
                    .list_for_task(&foreign.id).unwrap().into_iter().find(|a| a.name == "foreign.sql").unwrap();
                decide(&format!("Accept {} (foreign.sql) for re-review", foreign_art.id)).await.unwrap();
                refuses_store(&current, "other_task_artifact");

                // 6. Revoked artifact cannot unlock re-review.
                let revoked_path = task_dir.join("revoked.sql");
                std::fs::write(&revoked_path, "DELETE FROM bad;\n").unwrap();
                publish(&task.id, &revoked_path).await;
                let revoked_art = cas_store::SqliteArtifactStore::open(&root).unwrap()
                    .list_for_task(&task.id).unwrap().into_iter().find(|a| a.name == "revoked.sql").unwrap();
                cas_store::SqliteArtifactStore::open(&root).unwrap()
                    .revoke(&revoked_art.id, &owner.id, "superseded").unwrap();
                decide(&format!("Accept revoked.sql ({}) for re-review", revoked_art.id)).await.unwrap();
                refuses_store(&current, "revoked_artifact");

                // 7. Live supervisor decision naming backfill.sql: tampered bytes and
                //    symlink escapes still refuse; intact bytes dispatch same-commit re-review
                //    without amending G-29-locked acceptance criteria, and reach verifier prompt.
                decide("Accept `backfill.sql` for same-commit re-review without a new commit.").await.unwrap();
                let original_sql = std::fs::read(&sql_path).unwrap();
                std::fs::write(&sql_path, "TAMPERED SQL;\n").unwrap();
                refuses_fs(&current, "tampered_bytes");
                #[cfg(unix)]
                {
                    let outside = dir.path().join("outside-backfill.sql");
                    std::fs::write(&outside, &original_sql).unwrap();
                    std::fs::remove_file(&sql_path).unwrap();
                    std::os::unix::fs::symlink(&outside, &sql_path).unwrap();
                    refuses_fs(&current, "symlink_escape");
                    std::fs::remove_file(&sql_path).unwrap();
                }
                std::fs::write(&sql_path, &original_sql).unwrap();
                assert_eq!(current.acceptance_criteria, task.acceptance_criteria, "criteria stay untouched under G-29");
                restarted.set_agent_id_for_testing(owner.id.clone());
                let held = restarted.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                assert_ne!(
                    held.data.as_ref().map(|data| &data["reason"]),
                    Some(&serde_json::json!("premerge_repair_requires_new_commit")),
                    "{name}: expected re-review dispatch, got: {held:?}"
                );
                let reviewed = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                assert_ne!(reviewed.id, dispatch.id, "{name}");
                // Both daemon prompt and independent_prompt deliver verified backfill.sql access!
                let mut verified_path = PathBuf::new();
                for (label, prompt_text) in [
                    ("daemon", automatic::prompt(&core, &current, &reviewed).unwrap()),
                    ("independent", automatic::independent_prompt(&core, &current).unwrap()),
                ] {
                    let inputs = prompt_text.lines()
                        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                        .find(|value| value.get("artifacts").is_some())
                        .unwrap_or_else(|| panic!("{label} prompt missing JSON inputs"));
                    if label == "daemon" {
                        assert_eq!(inputs["review"]["mode"], "delta", "{label}");
                        assert_eq!(inputs["review"]["prior_reviewed_sha"], source, "{label}");
                        assert_eq!(inputs["review"]["head"], source, "{label}");
                    }
                    let found = inputs["artifacts"].as_array().unwrap().iter()
                        .find(|a| a["artifact_id"] == backfill.id)
                        .unwrap_or_else(|| panic!("{label} prompt missing backfill.sql in artifacts: {}", inputs["artifacts"]));
                    assert_eq!(found["name"], "backfill.sql", "{label}");
                    assert_eq!(found["sha256"], backfill.sha256, "{label}");
                    assert_eq!(found["repair_artifact"], true, "{label}");
                    let path = PathBuf::from(found["path"].as_str().unwrap());
                    assert_eq!(std::fs::read(&path).unwrap(), original_sql, "{label}");
                    if label == "daemon" {
                        verified_path = path;
                    }
                    assert!(inputs["supervisor_decisions"].as_array().unwrap().iter()
                        .any(|d| d.as_str().is_some_and(|s| s.contains("backfill.sql"))), "{label}");
                }

                // 8. Dispatch scope is bound to the exact artifact identified for D2:
                //    a later supervisor decision naming other.sql must neither widen D2's
                //    prompt nor allow other.sql to block on D2.
                let other_path = task_dir.join("other.sql");
                std::fs::write(&other_path, "SELECT 99;\n").unwrap();
                publish(&task.id, &other_path).await;
                let other_art = cas_store::SqliteArtifactStore::open(&root).unwrap()
                    .list_for_task(&task.id).unwrap().into_iter().find(|a| a.name == "other.sql").unwrap();
                decide("Also note other.sql after D2 was dispatched.").await.unwrap();
                let d2_prompt_after = automatic::prompt(&core, &current, &reviewed).unwrap();
                let d2_inputs_after = d2_prompt_after.lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find(|value| value.get("artifacts").is_some()).unwrap();
                assert!(
                    d2_inputs_after["artifacts"].as_array().unwrap().iter()
                        .all(|a| a["artifact_id"] != other_art.id),
                    "D2 prompt must stay bound to backfill.sql and exclude post-dispatch other.sql"
                );

                // 9. Delta verdict normalization & real persistence on same-commit D2:
                //    a new blocking defect in verified backfill.sql (published name, line or
                //    line-less, or exact materialized path) stays Rejected + Blocking;
                //    unrelated files, repo subpaths sharing a basename, and unbound post-dispatch
                //    artifacts still use normal delta rules.
                let approach_json = serde_json::json!({
                    "stands": false,
                    "why": "backfill.sql misses the WHERE guard",
                    "simplest": "fix the SQL predicate or replace with code"
                }).to_string();
                let make_issue = |file: &str, line: Option<u32>, problem: &str| serde_json::json!({
                    "file": file,
                    "line": line,
                    "category": "correctness",
                    "severity": "blocking",
                    "impact": "correctness",
                    "problem": problem,
                    "triage": {
                        "severity": "data_loss",
                        "reach": "main",
                        "repro": "run the SQL statement against orders; rows are corrupted"
                    }
                });
                let judge_d2 = |issues_json: serde_json::Value| {
                    let req = crate::mcp::tools::VerificationAddRequest {
                        task_id: task.id.clone(),
                        status: "rejected".into(),
                        summary: "New defect in repair review".into(),
                        confidence: Some(1.0),
                        coverage: Some(r#"{"task goal":"findings"}"#.into()),
                        approach: Some(approach_json.clone()),
                        issues: Some(serde_json::to_string(&issues_json).unwrap()),
                        files_reviewed: Some("backfill.sql, work.txt".into()),
                        duration_ms: None,
                        verification_type: None,
                        verifier_capability: None,
                        dispatch_id: Some(reviewed.id.clone()),
                    };
                    crate::mcp::tools::core::workflow::verification_tools::review_content(
                        &restarted, &req, Some(&reviewed),
                    ).unwrap()
                };
                let verified_path_str = verified_path.to_string_lossy().into_owned();
                for (case_label, file, line) in [
                    ("published_name_with_line", "backfill.sql", Some(1)),
                    ("published_name_without_line", "backfill.sql", None),
                    ("materialized_path_with_line", verified_path_str.as_str(), Some(1)),
                ] {
                    let judged = judge_d2(serde_json::json!([
                        make_issue(file, line, "UPDATE omits tenant filter")
                    ]));
                    assert_eq!(judged.status, VerificationStatus::Rejected, "{case_label}: {judged:?}");
                    assert_eq!(judged.issues[0].severity, cas_types::IssueSeverity::Blocking, "{case_label}");
                }
                let other_canon = other_path.canonicalize().unwrap().to_string_lossy().into_owned();
                for (case_label, file) in [
                    ("unrelated_repo_file", "work.txt"),
                    ("same_basename_repo_subpath", "migrations/backfill.sql"),
                    ("unbound_post_dispatch_artifact_name", "other.sql"),
                    ("unbound_post_dispatch_artifact_path", other_canon.as_str()),
                ] {
                    let judged = judge_d2(serde_json::json!([
                        make_issue(file, Some(1), "New finding outside D2 repair scope")
                    ]));
                    assert_eq!(
                        judged.status, VerificationStatus::Approved,
                        "{case_label}: unrelated/unbound finding must follow normal delta rules: {judged:?}"
                    );
                    assert_eq!(judged.issues[0].severity, cas_types::IssueSeverity::Warning, "{case_label}");
                }

                // Persist the real rejection on D2 citing the exact materialized path.
                let persisted_issue = make_issue(&verified_path_str, Some(1), "UPDATE omits tenant filter");
                restarted.cas_verification_add(rmcp::handler::server::wrapper::Parameters(
                    crate::mcp::tools::VerificationAddRequest {
                        task_id: task.id.clone(),
                        status: "rejected".into(),
                        summary: "backfill.sql defect reproduced".into(),
                        confidence: Some(1.0),
                        coverage: Some(r#"{"task goal":"findings"}"#.into()),
                        approach: Some(approach_json.clone()),
                        issues: Some(serde_json::to_string(&serde_json::json!([persisted_issue])).unwrap()),
                        files_reviewed: Some(verified_path_str.clone()),
                        duration_ms: None,
                        verification_type: None,
                        verifier_capability: None,
                        dispatch_id: Some(reviewed.id.clone()),
                    },
                )).await.unwrap();
                let stored_d2 = cas_store::get_verification_for_dispatch(&root, &reviewed.id)
                    .unwrap().expect("D2 verdict persisted");
                assert_eq!(stored_d2.status, VerificationStatus::Rejected);
                assert_eq!(stored_d2.issues.len(), 1);
                assert_eq!(stored_d2.issues[0].severity, cas_types::IssueSeverity::Blocking);
                assert_eq!(stored_d2.issues[0].problem, "UPDATE omits tenant filter");
                // Host paths are redacted on persistence after repair_may_block matches them.
                assert!(
                    stored_d2.issues[0].file == "[REDACTED_PATH]"
                        || stored_d2.issues[0].file == verified_path_str,
                    "unexpected persisted file: {}", stored_d2.issues[0].file
                );

                // 10. Newer commit C2 != rejected_anchor in the same repair cycle:
                //     after abandoning/deleting local backfill.sql and other.sql from C1,
                //     dispatching D3 on C2 must succeed without reading abandoned C1 artifacts,
                //     and D3 delta verdict checks must tolerate D2's absolute artifact path.
                std::fs::remove_file(&sql_path).unwrap();
                std::fs::remove_file(&other_path).unwrap();
                assert_eq!(stored_d2.rejection.stands, Some(false));
                decide(&format!("approach: simplify\ncandidate: {source}\nworker: {}\nsource: work.txt\ncorrection: replace SQL with code\nrationale: preserve tenant scope", worker.name)).await.unwrap();
                run(repo, &["checkout", "-q", "factory/w"]);
                let c2 = commit_file(repo, "work.txt", "delivery\nrepaired in c2\n", "replace abandoned sql artifact");
                run(repo, &["checkout", "-q", "--detach", &c2]);
                let mut current_c2 = core.open_task_store().unwrap().get(&task.id).unwrap();
                current_c2.status = task.status;
                current_c2.deliverables.factory_branch_anchor = Some(c2.clone());
                current_c2.deliverables.parked_branch = Some("factory/w".into());
                core.open_task_store().unwrap().update(&current_c2).unwrap();
                let held_c2 = restarted.prepare_premerge_verification(&current_c2, repo, "factory/w", "main").unwrap_err();
                assert_ne!(
                    held_c2.data.as_ref().map(|data| &data["reason"]),
                    Some(&serde_json::json!("premerge_repair_requires_new_commit")),
                    "C2 != rejected_anchor must dispatch without failing on abandoned C1 artifacts: {held_c2:?}"
                );
                let d3 = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                assert_ne!(d3.id, reviewed.id);
                for (label, prompt_text) in [
                    ("daemon_c2", automatic::prompt(&core, &current_c2, &d3).unwrap()),
                    ("independent_c2", automatic::independent_prompt(&core, &current_c2).unwrap()),
                ] {
                    let inputs = prompt_text.lines()
                        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                        .find(|value| value.get("artifacts").is_some())
                        .unwrap_or_else(|| panic!("{label} prompt missing JSON inputs"));
                    assert!(
                        inputs["artifacts"].as_array().unwrap().iter()
                            .all(|a| a["repair_artifact"] != true),
                        "{label}: C2 prompt must not include abandoned C1 repair artifacts: {}", inputs["artifacts"]
                    );
                }
                // Sibling check: D3 repair_may_block must not fail git-diff on D2's
                // absolute materialized path, and still downgrades an unmodified line.
                let d3_unrelated = crate::mcp::tools::core::workflow::verification_tools::review_content(
                    &restarted,
                    &crate::mcp::tools::VerificationAddRequest {
                        task_id: task.id.clone(),
                        status: "rejected".into(),
                        summary: "Unrelated line in C2".into(),
                        confidence: Some(1.0),
                        coverage: Some(r#"{"task goal":"findings"}"#.into()),
                        approach: Some(approach_json),
                        issues: Some(serde_json::to_string(&serde_json::json!([
                            make_issue("work.txt", Some(1), "Unchanged line 1 finding")
                        ])).unwrap()),
                        files_reviewed: Some("work.txt".into()),
                        duration_ms: None,
                        verification_type: None,
                        verifier_capability: None,
                        dispatch_id: Some(d3.id.clone()),
                    },
                    Some(&d3),
                ).unwrap();
                assert_eq!(d3_unrelated.status, VerificationStatus::Approved);
                assert_eq!(d3_unrelated.issues[0].severity, cas_types::IssueSeverity::Warning);
            }
            if name != "cas-2f46" { continue; }
            // A corrected delivery in this repair cycle gets review, but
            // another rejection consumes no new automatic repair budget.
            let next = {
                let corrected = commit_file(repo, "work.txt", "corrected\n", "apply findings");
                run(repo, &["update-ref", "refs/heads/factory/w", &corrected]);
                current.deliverables.factory_branch_anchor = Some(corrected);
                core.open_task_store().unwrap().update(&current).unwrap();
                let held = core.prepare_premerge_verification(&current, repo, "factory/w", "main").unwrap_err();
                assert_ne!(held.data.as_ref().map(|data| &data["reason"]), Some(&serde_json::json!("premerge_repair_requires_new_commit")));
                let next = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
                assert_ne!(next.id, dispatch.id);
                next
            };
            verdict.id.push_str("-next");
            verdict.dispatch_id = Some(next.id.clone());
            record_supervisor_rejection(&root, &verdict, &next);
            let hold = crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().unwrap();
            assert!(hold.detail.contains("Common failure: blocking findings recur in scripts/ci-queue-flakes.py (2 of 2: unnecessary_complexity)."), "{}", hold.detail);
            assert!(hold.detail.contains("fix every finding in one repair"), "{}", hold.detail);
            assert!(hold.detail.contains("Before writing repair directions, re-derive the design from the source yourself"), "{}", hold.detail);
            assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, task.status);
            let after = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(200).unwrap();
            assert_eq!(after.iter().filter(|p| p.target == owner_name).count(), worker_prompts.len());
        }
        let notices = crate::store::open_supervisor_queue_store(&root).unwrap().poll(&owner.id, 20).unwrap();
        assert_eq!(notices.len(), 1, "{name}");
        let payload: serde_json::Value = serde_json::from_str(&notices[0].payload).unwrap();
        assert_eq!(payload["context"]["rejection_action"], "hold_escalate", "{name}");
        assert_eq!(notices[0].payload.contains("CLASS_AUDIT_REQUIRED"), name == "failing_tests", "{name}");
    }
}

#[tokio::test]
async fn premerge_rejection_reports_findings_and_lands_on_the_operators_merge_it() {
    let ApprovedTrainDelivery { _env, dir, root, core, task, source, dispatch, .. } = train_delivery("epic/train", None, None);
    core.set_agent_id_for_testing(dispatch.owner_agent_id.clone());
    let says = |words: &str| super::memory_lifecycle_regressions::policy_operator_message(dir.path(), words);
    let early = says("merge it");
    let mut verdict = Verification::new("verdict".into(), task.id.clone());
    verdict.status = VerificationStatus::Rejected;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(dispatch.owner_agent_id.clone());
    verdict.issuer_agent_id = verdict.agent_id.clone();
    verdict.summary = "REJECTED: candidate loses the operator draft".into();
    verdict.dispatch_id = Some(dispatch.id.clone());
    record_supervisor_rejection(&root, &verdict, &dispatch);
    assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_none());
    core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let prompts = queue.peek_all(10).unwrap();
    assert_eq!(prompts.iter().filter(|row| row.prompt.contains(&verdict.summary)).count(), 1, "{prompts:?}");

    let approve = |message: i64| core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(serde_json::from_value(serde_json::json!({
        "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved", "summary": format!("operator #{message}"),
    })).unwrap()));
    let history = || core.open_verification_store().unwrap().get_for_task(&task.id).unwrap();
    let unverified = queue.enqueue("commander:Operator@Phone", "supervisor", "merge it").unwrap();
    let lane = root.join("worktrees/worker");
    for (case, message) in [("early", early), ("unverified", unverified), ("negated", says("don't merge it")),
        ("withdrawn", says("merge it? no")), ("other task", says("merge it, cas-0eb1")),
        ("held task", says(&format!("merge it for cas-0eb1, keep {} on hold", task.id))), ("curly", says("merge it? don’t")), ("moved tip", says("merge it"))] {
        if case == "moved tip" { commit_file(&lane, "later.txt", "later\n", "later"); }
        let refused = approve(message).await.expect_err(case);
        assert_eq!(crate::gates::codes_in(&refused.message), ["G-155"], "{case}");
        assert_eq!(history().len(), 1, "{case}");
        assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, cas_types::TaskStatus::AwaitingMerge, "{case}");
    }
    run(&lane, &["reset", "-q", "--hard", &source]);
    let accepted = approve(says("yes, merge it")).await.unwrap();
    assert!(landed(dir.path(), &source, "epic/train"), "{accepted:?}");
    assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
    assert!(history().len() == 2 && history().iter().any(|row| row.id == verdict.id && row.is_rejected() && row.summary == verdict.summary));
}

#[tokio::test]
async fn repeat_approval_of_one_candidate_wakes_once_cas_7a05() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.set_agent_id_for_testing(owner.id.clone());
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\nadvisory_only=false\n").unwrap();
    let mut task = Task::new("cas-2ec7".into(), "Review".into());
    task.origin_project = Some("fixture".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    task.deliverables.parked_branch = Some("factory/w".into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
        branch: "factory/w".into(), assignee: "worker".into(), base_sha: base,
    });
    core.open_task_store().unwrap().add(&task).unwrap();
    // Same candidate twice, then the target moves: a new candidate wakes.
    for (round, (move_target, wakes)) in [(false, 1), (false, 1), (true, 2)].into_iter().enumerate() {
        if move_target {
            run(repo, &["checkout", "-q", "main"]);
            commit_file(repo, "other.txt", "moved\n", "target moved");
            run(repo, &["checkout", "-q", "factory/w"]);
        }
        let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "worker", &owner.id,
            &cas_types::VerificationProofBoundary::task_at(candidate.proof),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let mut verdict = Verification::new(format!("ver-{round}"), task.id.clone());
        verdict.status = VerificationStatus::Approved;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id.clone());
        record_supervisor_rejection(&root, &verdict, &dispatch);
        core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        assert_eq!(prompts.iter().filter(|p| p.target == owner.name).count(), wakes, "round {round}");
    }
}

#[tokio::test]
async fn advisory_verification_rejection_notifies_and_allows_merge() {
    let target = "epic/train";
    let ApprovedTrainDelivery { _env, dir, root, core, task, source, dispatch, .. } = train_delivery(target, None, None);
    assert!(!core.load_config().verification_advisory_only());
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled=true\n").unwrap();
    assert!(record_queued_merge(&root, &dispatch.id));
    assert!(core.prepare_premerge_verification(&task, dir.path(), "factory/worker", target).unwrap().is_none());
    let verdict = serde_json::json!({
        "task_id": task.id, "dispatch_id": dispatch.id, "status": "rejected",
        "summary": "AC1: NOT VERIFIED — Collapsed bar lacks a capture", "coverage": r#"{"task goal":"findings"}"#,
        "issues": r#"[{"file":"README.md","line":1,"category":"missing_validation","severity":"warning","problem":"Missing capture"}]"#,
    });
    core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(serde_json::from_value(verdict).unwrap())).await.unwrap();
    assert!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap().is_rejected());
    assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, task.status);
    assert!(queued_merge_marker(&root, &dispatch.id).exists());
    let notices = crate::store::open_supervisor_queue_store(&root).unwrap()
        .poll(&dispatch.owner_agent_id, 20).unwrap();
    assert!(notices.iter().any(|n| n.payload.contains("Collapsed bar lacks a capture") && n.payload.contains("Missing capture")), "{notices:?}");
    let merged = core.worktree_merge("factory/worker", false, Some(&task.id), true, Some(false), false, None).await.unwrap();
    assert!(landed(dir.path(), &source, target), "{merged:?}");
}

#[tokio::test]
async fn supervisor_accepts_a_rejection_only_when_no_finding_blocks() {
    for blocking in [false, true] {
        let ApprovedTrainDelivery { _env, dir, root, core, task, source, dispatch, .. } = train_delivery("epic/train", None, None);
        let add = |status: &str, summary: &str, issues: serde_json::Value| core.cas_verification_add(
            rmcp::handler::server::wrapper::Parameters(serde_json::from_value(serde_json::json!({
                "task_id": task.id, "dispatch_id": dispatch.id, "status": status, "summary": summary,
                "coverage": r#"{"task goal":"findings"}"#, "issues": issues.to_string(),
            })).unwrap()));
        let mut finding = serde_json::json!({"file": "README.md", "line": 1, "category": "missing_validation",
            "severity": "warning", "problem": "No capture shows the collapsed bar"});
        let mut findings = vec![finding.clone(); if blocking { 128 } else { 0 }];
        if blocking {
            finding["impact"] = "correctness".into();
            finding["triage"] = serde_json::json!({"reach": "secondary", "repro": "open README.md: the heading is gone"});
        }
        let rejected = format!("{:?}", add("rejected", "AC1: NOT VERIFIED — no capture", { findings.push(finding); findings.into() }).await.unwrap());
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
        assert!(verdict.is_rejected());
        assert_eq!(verdict.rejects_on_warnings_only(), !blocking);
        let call = format!("task_id={} dispatch_id={} status=approved summary=\"accept warnings: ", task.id, dispatch.id);
        let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(notices.iter().any(|notice| notice.prompt.contains(&call)), !blocking, "{rejected} {notices:?}");

        let refused = add("approved", "accept warnings: ", serde_json::json!([])).await.unwrap_err();
        assert_eq!(crate::gates::codes_in(&refused.message), ["G-155"]);
        assert_eq!(refused.message.contains(&call), !blocking, "{}", refused.message);
        let accepted = add("approved", "accept warnings: the release walk captures the bar", serde_json::json!([])).await;
        assert_eq!(accepted.is_ok(), !blocking, "{accepted:?}");
        assert_eq!(landed(dir.path(), &source, "epic/train"), !blocking, "{accepted:?}");
        let history = core.open_verification_store().unwrap().get_for_task(&task.id).unwrap();
        assert!(history.iter().any(|row| row.id == verdict.id && row.is_rejected()), "the rejection stays on record");
    }
}

struct ApprovedTrainDelivery {
    _env: TestEnvGuard,
    dir: tempfile::TempDir,
    root: PathBuf,
    core: CasCore,
    task: Task,
    source: String,
    candidate: Candidate,
    dispatch: VerificationDispatch,
}

fn train_readme(heading: &str, body: &str) -> String {
    format!("{heading}\n{}{body}\n{}footer\n", "filler\n".repeat(8), "filler\n".repeat(8))
}

fn approved_train_delivery(target: &str) -> ApprovedTrainDelivery {
    approved_train_delivery_for(target, None, |_| None)
}

/// `owner_session`: the supervisor registers in that factory session and owns
/// the train, so train authority (G-113) applies to the merge. `in_review`
/// runs once the review is dispatched, before its approval is recorded, and
/// may name the live supervisor that records it instead of the owner, as a
/// supervisor-direct verdict records its caller.
fn approved_train_delivery_for(target: &str, owner_session: Option<&str>, in_review: impl FnOnce(&Path) -> Option<String>)
    -> ApprovedTrainDelivery {
    let delivery = train_delivery(target, owner_session, None);
    let approver = in_review(delivery.root.as_path()).unwrap_or_else(|| delivery.dispatch.owner_agent_id.clone());
    record_approval(&delivery.root, &delivery.dispatch, &approver);
    delivery
}

/// A parked train delivery whose review dispatch has no verdict yet. It edits
/// README.md and, when named, also adds `also_delivered`.
fn train_delivery(target: &str, owner_session: Option<&str>, also_delivered: Option<&str>) -> ApprovedTrainDelivery {
    train_delivery_with_origin(target, owner_session, also_delivered, TrainOrigin::Local)
}

/// `HeldClose` is `Local` with a park reason that a close gate refuses.
/// `Named` is `Lane` in a project whose id a work target can name.
enum TrainOrigin { Local, HeldClose, Lane, Named, DocsTip, Receipt }

fn train_delivery_with_origin(target: &str, owner_session: Option<&str>, also_delivered: Option<&str>, origin: TrainOrigin)
    -> ApprovedTrainDelivery {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", target]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[verification]\nenabled = true\nadvisory_only=false\n").unwrap();
    if matches!(origin, TrainOrigin::Named) {
        let config = std::fs::read_to_string(root.join("config.toml")).unwrap();
        std::fs::write(root.join("config.toml"), format!("{config}[project]\ncanonical_id = 'train-fixture'\n")).unwrap();
    }
    if matches!(origin, TrainOrigin::Receipt) {
        std::fs::create_dir(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/landing-receipt.json"),
            r#"{"version":1,"branches":["main"],"workflow":"CI","required_jobs":["Validation"]}"#).unwrap();
    }
    commit_file(repo, "README.md", &train_readme("heading", "base"), "base");
    if target.starts_with("epic/") {
        run(repo, &["branch", "main"]);
    }
    let lane = root.join("worktrees/worker");
    run(repo, &["worktree", "add", "-q", "-b", "factory/worker", lane.to_str().unwrap()]);
    if let Some(path) = also_delivered {
        if matches!(origin, TrainOrigin::DocsTip) {
            commit_file(&lane, path, "delivered too\n", "code before docs");
        } else {
            std::fs::create_dir_all(lane.join(path).parent().unwrap()).unwrap();
            std::fs::write(lane.join(path), "delivered too\n").unwrap();
        }
    }
    let source = commit_file(&lane, "README.md", &train_readme("heading", "delivery"), "delivery");
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let core = CasCore::with_daemon(root.clone(), None, None);
    let mut owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = owner_session.map(str::to_owned);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.set_agent_id_for_testing(owner.id.clone());
    let mut task = Task::new("cas-f638".into(), "Approved delivery".into());
    if matches!(origin, TrainOrigin::HeldClose) {
        task.deliverables.parked_close_reason = Some("CI passed".into());
    }
    if matches!(origin, TrainOrigin::Local | TrainOrigin::HeldClose) {
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    } else {
        let remote = "git@github.com:org/verdict.git";
        let bare = repo.join(".git/origin.git");
        run(repo, &["init", "-q", "--bare", "-b", target, bare.to_str().unwrap()]);
        run(repo, &["config", &format!("url.{}.insteadOf", bare.display()), remote]);
        run(repo, &["remote", "add", "origin", remote]);
        run(repo, &["push", "-q", "origin", target, "factory/worker"]);
    }
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    task.deliverables.parked_branch = Some("factory/worker".into());
    let mut epic = Task::new("cas-f638-epic".into(), "Train".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some(target.into());
    epic.epic_verification_owner = owner_session.map(|_| owner.id.clone());
    let tasks = core.open_task_store().unwrap();
    tasks.add(&epic).unwrap();
    tasks.add(&task).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id.clone(),
        cas_types::DependencyType::ParentChild)).unwrap();
    core.open_worktree_store().unwrap().add(&cas_types::Worktree::new("factory/worker".into(),
        "factory/worker".into(), target.into(), lane)).unwrap();
    let candidate = core.build_verification_candidate_sync(&task, repo, "factory/worker", target,
        context_digest(&root, &task).unwrap(), None).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
        chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
    ApprovedTrainDelivery { _env: env, dir, root, core, task, source, candidate, dispatch }
}

/// `approver`'s supervisor-direct approval of the exact candidate.
fn record_approval(root: &Path, dispatch: &VerificationDispatch, approver: &str) {
    let mut verdict = Verification::new(format!("ver-approved-{}", dispatch.id), dispatch.task_id.clone());
    verdict.status = VerificationStatus::Approved;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(approver.to_string());
    verdict.issuer_agent_id = Some(approver.to_string());
    verdict.dispatch_id = Some(dispatch.id.clone());
    record_supervisor_rejection(root, &verdict, dispatch);
}

/// The open review rejects the delivery, the worker commits a repair, and a
/// second review opens on the repaired tip. A later review compares its scope
/// with the last rejection; an approval alone gives it nothing to compare.
fn reject_then_repair(delivery: &mut ApprovedTrainDelivery) {
    let ApprovedTrainDelivery { dir, root, core, task, source, candidate, dispatch, .. } = delivery;
    let tasks = core.open_task_store().unwrap();
    let parent = tasks.get_parent_epic(&task.id).unwrap();
    review_scope::inputs(core, task, parent.as_ref(), dispatch).unwrap();
    let owner = dispatch.owner_agent_id.clone();
    let mut verdict = Verification::new(format!("ver-rejected-{}", dispatch.id), task.id.clone());
    verdict.status = VerificationStatus::Rejected;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(owner.clone());
    verdict.issuer_agent_id = Some(owner.clone());
    verdict.dispatch_id = Some(dispatch.id.clone());
    verdict.issues.push(cas_types::VerificationIssue::new("README.md".into(), "correctness".into(), "Missing repair note".into()));
    record_supervisor_rejection(root, &verdict, dispatch);
    *source = commit_file(&root.join("worktrees/worker"), "REPAIR.md", "repaired\n", "repair");
    task.deliverables.factory_branch_anchor = Some(source.clone());
    tasks.update(task).unwrap();
    *candidate = core.build_verification_candidate_sync(task, dir.path(), "factory/worker", "main",
        context_digest(root, task).unwrap(), None).unwrap();
    *dispatch = cas_store::create_verification_dispatch_bound(root, &task.id, &owner, &owner,
        &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
        chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
}

/// Replay a queued approval against the real merge handler, Git origin and retry queue.
#[test]
fn queued_approval_obeys_merge_gates_cas_775e() {
    use crate::factory_ci_retry;
    use cas_store::DeliveryReason;
    use TrainOrigin::{DocsTip, Lane, Receipt};
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let session = "train-factory";
    for (case, origin, code) in [
        ("pending", Lane, true), ("pending", Lane, false), ("pending", DocsTip, true),
        ("red", Lane, true), ("classifier", DocsTip, true),
        ("outage", Lane, true), ("hold", Lane, true), ("receipt", Receipt, true),
    ] {
        let docs_tip = matches!(origin, DocsTip);
        let ApprovedTrainDelivery { _env: mut env, dir, root, core, task, source, dispatch, .. } =
            train_delivery_with_origin("main", Some(session), code.then_some("worker.rs"), origin);
        let repo = dir.path();
        let gh = root.join("gh");
        let publish = |file: &str, name: &str, result: Option<&str>| {
            let runs = serde_json::json!({"check_runs": [{"name": name,
                "status": if result.is_some() { "completed" } else { "in_progress" }, "conclusion": result}]});
            std::fs::write(root.join(file), runs.to_string()).unwrap();
        };
        let tip = |result| publish("lane.json", if docs_tip { "Docs Lint" } else { "Validation" }, result);
        if docs_tip {
            env.set("CAS_TEST_CODE_SHA", run(repo, &["rev-parse", &format!("{source}^")]));
            publish("code.json", "Validation", (case == "classifier").then_some("success"));
        }
        match case {
            "pending" => tip(None),
            "red" | "receipt" => tip(Some("failure")),
            "classifier" => std::fs::write(root.join("lane.json"), r#"{"check_runs":[
                {"name":"Classify CI diff","status":"completed","conclusion":"failure"},
                {"name":"Validation","status":"completed","conclusion":"skipped"}]}"#).unwrap(),
            "outage" => {} // A missing response makes gh exit unsuccessfully.
            _ => tip(Some("success")),
        }
        crate::test_paths::warm_stub(&gh, r#"#!/bin/sh
if [ "$1 $2" = 'repo view' ]; then echo '{"nameWithOwner":"org/verdict"}'; exit 0; fi
if [ "$1 $2" = 'api graphql' ]; then echo '{"data":{"repository":{"mergeQueue":null}}}'; exit 0; fi
case "$4" in
  */commits/"$CAS_TEST_LANE_SHA"/check-runs) cat "$CAS_ROOT/lane.json" ;;
  */commits/"$CAS_TEST_CODE_SHA"/check-runs) cat "$CAS_ROOT/code.json" ;;
  */commits/*/check-runs)
    head=${4%/check-runs}
    git show -s --format=%P "${head##*/}" | grep -q " $CAS_TEST_LANE_SHA$" || exit 1
    echo '{"check_runs":[{"name":"Validation","status":"completed","conclusion":"success"}]}' ;;
  *) exit 1 ;;
esac
"#);
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        env.set("CAS_TEST_LANE_SHA", &source);
        assert!(record_queued_merge(&root, &dispatch.id));
        let trunk = root.join("verification-held-allow-trunk");
        std::fs::create_dir_all(&trunk).unwrap();
        std::fs::write(trunk.join(&task.id), b"").unwrap();
        if case == "hold" {
            hold_main(&root, session);
        }
        record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        let detail = runtime.block_on(core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved)).unwrap();
        let on_main = || landed(repo, &source, "origin/main");
        let armed = || factory_ci_retry::is_armed(&root, &task.id);
        assert_eq!(on_main(), case == "receipt", "{case}: {detail}");
        assert_eq!(armed(), case == "pending", "{case}: {detail}");
        let reasons = cas_store::delivery_reasons_for_task(&root, &task.id).unwrap();
        let saw = |reason: DeliveryReason, sha: &str| reasons.iter().any(|row|
            row.reason == reason.code() && row.detail.as_deref() == Some(sha));
        match case {
            "pending" => {
                assert!(saw(DeliveryReason::CiPending, &source));
                tip(Some("success"));
                if docs_tip {
                    runtime.block_on(factory_ci_retry::retry_pending(&root, session)).unwrap();
                    assert!(!on_main() && armed(), "docs passed while code was still pending");
                    publish("code.json", "Validation", Some("success"));
                }
                runtime.block_on(factory_ci_retry::retry_pending(&root, session)).unwrap();
                assert!(on_main() && !armed(), "{reasons:?}");
            }
            "receipt" => assert!(saw(DeliveryReason::CiGreen, &run(repo, &["rev-parse", "origin/main"]))),
            "outage" => assert!(saw(DeliveryReason::held("G-108"), &source), "{detail}"),
            "hold" => assert!(crate::gates::codes_in(&detail).contains(&"G-179"), "{detail}"),
            "red" | "classifier" => {
                let reason = if case == "red" { DeliveryReason::CiRed } else { DeliveryReason::held("G-108") };
                assert!(saw(reason, &source), "{detail}");
                let rows = crate::store::open_supervisor_queue_store(&root).unwrap().poll("owner", 10).unwrap();
                let notices = rows.iter().filter(|row| {
                    let notice: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
                    notice["kind"] == "merge_outcome" && notice["context"]["dispatch_id"] == dispatch.id
                }).count();
                assert_eq!(notices, 1, "{rows:?}");
            }
            _ => unreachable!(),
        }
    }
}

/// A one-line web change, approved, catches up with main and merges again.
/// Cassy runs no CI, so the kept approval lands it. Another repository still
/// owes lane CI, and an unpublished source still lands nowhere.
#[test]
fn caught_up_approval_owes_no_ci_only_in_cassy() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let none = r#"echo '{"total_count":0,"check_runs":[]}'"#;
    let pending = r#"echo '{"total_count":1,"check_runs":[{"name":"Publish","status":"in_progress"}]}'"#;
    let missing = "echo 'gh: No commit found for SHA (HTTP 422)' >&2; exit 1";
    let policy = ".github/landing-receipt.json";
    for (repository, checks, on_main, refusal) in [
        ("Richards-LLC/cassy", none, "main.md", None),
        ("Richards-LLC/cassy", pending, policy, None),
        ("Richards-LLC/cassy", missing, "main.md", Some("G-107")),
        ("org/verdict", none, "main.md", Some("G-108")),
    ] {
        let origin = &format!("git@github.com:{repository}.git");
        let ApprovedTrainDelivery { _env: mut env, dir, root, core, mut task, source, .. } =
            train_delivery_with_origin("main", None, Some("hub-web/src/app.ts"), TrainOrigin::Named);
        let repo = dir.path();
        let store = core.open_task_store().unwrap();
        crate::store::known_repos::ensure_host_schema().unwrap();
        env.set("CAS_CLONE_PATH", repo);
        // Only a review dispatched by the handler records the plan an approval carries under.
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:train-fixture".into(), target_branch: "main".into(),
        });
        store.update(&task).unwrap();
        core.prepare_premerge_verification(&task, repo, "factory/worker", "main").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        let gh = root.join("gh");
        crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
case "$1 $2" in
  'repo view') echo '{"nameWithOwner":"org/verdict"}'; exit 0 ;;
  'api graphql') echo '{"data":{"repository":{"mergeQueue":null}}}'; exit 0 ;;
esac
case "$4" in
  */check-runs) CHECKS ;;
  *) exit 1 ;;
esac
"#.replace("CHECKS", checks).replace("org/verdict", repository));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let bare = repo.join(".git/origin.git");
        run(repo, &["config", &format!("url.{}.insteadOf", bare.display()), origin]);
        run(repo, &["remote", "set-url", "origin", origin]);
        record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        commit_file(repo, on_main, r#"{"version":1,"branches":["main"],"workflow":"CI","required_jobs":["Tests"]}"#, "main moves");
        run(repo, &["push", "-q", "origin", "main"]);
        let worker = root.join("worktrees/worker");
        run(&worker, &["merge", "-q", "--no-edit", "main"]);
        run(&worker, &["push", "-q", "origin", "factory/worker"]);
        let caught_up = run(&worker, &["rev-parse", "HEAD"]);
        let mut parked = store.get(&task.id).unwrap();
        parked.deliverables.factory_branch_anchor = Some(caught_up.clone());
        store.update(&parked).unwrap();

        let merged = runtime.block_on(core.worktree_merge("factory/worker", false, Some(&task.id), true, Some(false), false, None));
        assert_eq!(landed(repo, &caught_up, "origin/main"), refusal.is_none(), "{merged:?}");
        assert!(refusal.is_none_or(|code| crate::gates::codes_in(&format!("{merged:?}")).contains(&code)), "{merged:?}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id,
            "the approval of {source} carries over");
    }
}

fn hold_main(root: &Path, session: &str) {
    use crate::deterministic_red::{self, FailedLogSource};
    use crate::ui::factory::daemon::runtime::ci_watch::CiRun;
    struct Logs;
    impl FailedLogSource for Logs {
        fn failed_run_log(&self, _: u64) -> Result<Option<String>, String> {
            Ok(Some(include_str!("../../tests/fixtures/ci_deterministic/pr-gate-47416508714.log").into()))
        }
    }
    let runs = [1, 2].map(|id| serde_json::from_value::<CiRun>(serde_json::json!({
        "id": id, "name": "CI", "head_branch": "main", "head_sha": format!("{id:0>40}"),
        "html_url": format!("https://github.test/runs/{id}"), "status": "completed",
        "conclusion": "failure", "event": "push",
    })).unwrap());
    deterministic_red::observe(root, session, &Logs, &runs);
    assert!(deterministic_red::active_hold(root, "main").is_some());
}

#[test]
fn approved_delivery_carries_only_across_disjoint_main_commits_cas_4045() {
    #[derive(Debug, PartialEq)]
    enum Lands { BeforeVerdict, Queued, AtTargetLock }
    use Lands::*;
    enum Expect { Carries, Retired(&'static str), Held }
    use Expect::*;
    const PATCH: &str = "and changed the delivered patch";
    const CONFLICT: &str = "and now conflicts with the delivery";
    for (edit, lands, expect) in [
        ("sibling", AtTargetLock, Carries), ("sibling", BeforeVerdict, Carries), ("far", Queued, Carries),
        ("near", Queued, Retired(PATCH)), ("near", AtTargetLock, Retired(PATCH)),
        ("taken", Queued, Carries), ("taken edited", Queued, Retired(PATCH)),
        ("conflict", AtTargetLock, Retired(CONFLICT)), ("broken", Queued, Held), ("broken", AtTargetLock, Held),
    ] {
        let case = format!("{edit} lands {lands:?}");
        let mut delivery = train_delivery("main", None, edit.starts_with("taken").then_some("CHANGES.md"));
        if matches!(expect, Retired(PATCH)) {
            reject_then_repair(&mut delivery);
        }
        if lands != BeforeVerdict {
            record_approval(&delivery.root, &delivery.dispatch, &delivery.dispatch.owner_agent_id);
        }
        let ApprovedTrainDelivery { _env, dir, root, core, task, source, candidate, dispatch } = delivery;
        let parent = core.open_task_store().unwrap().get_parent_epic(&task.id).unwrap();
        review_scope::inputs(&core, &task, parent.as_ref(), &dispatch).unwrap();
        let repo = dir.path();
        let land = || match edit {
            "sibling" => commit_file(repo, "sibling.txt", "unrelated\n", "lane A lands"),
            "far" => commit_file(repo, "README.md", &train_readme("new heading", "base"), "edit far from the delivery"),
            "near" => commit_file(repo, "README.md", &train_readme("heading", "base")
                .replacen("base\nfiller\nfiller\nfiller\n", "base\nfiller\nfiller\nedited\n", 1), "edit beside the delivery"),
            // Main takes B's README edit but not CHANGES.md: the merged tree is the reviewed one.
            "taken" => commit_file(repo, "README.md", &train_readme("heading", "delivery"), "take part of the delivery"),
            "taken edited" => commit_file(repo, "README.md", &train_readme("new heading", "delivery"),
                "take part of the delivery and change one line"),
            "broken" => commit_file(repo, crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT,
                "#!/usr/bin/env bash\nexit 3\n", "lane A lands a broken generator"),
            _ => commit_file(repo, "README.md", &train_readme("heading", "main body"), "edit the delivered line"),
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let held_on_review = || {
            let held = runtime.block_on(core.worktree_merge("factory/worker", false, Some(&task.id),
                true, Some(false), false, None)).unwrap_err();
            let data = held.data.clone().unwrap_or_default();
            assert_eq!(data["reason"], "manual_verifier_pending", "{case}: {held:?}");
            assert_eq!(data["dispatch_id"], dispatch.id, "{case}: {held:?}");
        };
        if lands == BeforeVerdict {
            held_on_review();
        }
        // Lane B's merge queued on its review, as the merge response records it.
        assert!(record_queued_merge(&root, &dispatch.id));
        let held_allow_trunk = root.join("verification-held-allow-trunk");
        std::fs::create_dir_all(&held_allow_trunk).unwrap();
        std::fs::write(held_allow_trunk.join(&task.id), b"").unwrap();
        let mut moved = (lands != AtTargetLock).then(&land);
        if lands == BeforeVerdict {
            // AC2: the review still running when main moves keeps holding the merge.
            held_on_review();
            record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        }
        let continuation = core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved);
        let outcome = if lands == AtTargetLock {
            // Lane A's merge holds main's target lock. B's first poll runs its
            // approval check against the old main and parks on that lock; A
            // lands before releasing it.
            let key = crate::worktree::GitOperations::new(repo.to_path_buf()).canonical_repo_key().unwrap();
            let lane_a = crate::worktree::target_lock::lock_delivery_target(&root, &key, "main").unwrap();
            runtime.block_on(async {
                let mut continuation = std::pin::pin!(continuation);
                let first = std::future::poll_fn(|cx| std::task::Poll::Ready(
                    std::future::Future::poll(continuation.as_mut(), cx))).await;
                assert!(first.is_pending(), "{case}: B waits for the target lock");
                moved = Some(land());
                drop(lane_a);
                continuation.await
            })
        } else {
            runtime.block_on(continuation)
        };
        let (outcome, moved) = (outcome.unwrap(), moved.unwrap());
        let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        let audit = candidate.directory().unwrap().join(format!("advance-{moved}.json"));
        match expect {
            Held => {
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Resolved, "{case}: {outcome}");
            assert!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()
                .is_some_and(|verdict| verdict.status == VerificationStatus::Approved), "{case}");
            assert_eq!(latest.id, dispatch.id, "{case}: no second review");
            assert_eq!(run(repo, &["rev-parse", "main"]), moved, "{case}: nothing lands");
            assert!(!audit.exists());
            assert!(outcome.contains("could not re-check it on main"), "{case}: {outcome}");
            assert!(outcome.contains("The approval stands"), "{case}: {outcome}");
            }
            Retired(cause) => {
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Invalidated, "{case}: {outcome}");
            assert_eq!(run(repo, &["rev-parse", "main"]), moved, "{case}: nothing lands");
            assert!(!audit.exists());
            let retired = format!(
                "approved the delivery but was retired because main moved to {} {cause}, so its queued merge was dropped",
                &moved[..12],
            );
            assert!(outcome.contains(&retired), "{case}: {outcome}");
            let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
                "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0",
                [dispatch.id.as_str(), retired.as_str()], |row| row.get(0)).unwrap();
            assert_eq!(told, 1, "{case}: the owner is told once, with the cause");
            if edit == "conflict" {
                assert_eq!(latest.id, dispatch.id, "a conflict returns the delivery; no review can run yet");
                assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status,
                    cas_types::TaskStatus::Open, "{case}: conflict must return task to repair");
                assert!(outcome.contains("The delivery needs main merged into factory/worker with the conflict resolved"),
                    "{case}: {outcome}");
                continue;
            }
            assert_ne!(latest.id, dispatch.id);
            assert!(outcome.contains(&format!("Review {} replaced it", latest.id)), "{outcome}");
            let fresh = original_candidate_for_dispatch(&root, &latest).unwrap().unwrap();
            assert_eq!(fresh.target_sha, moved);
            let review = review_scope::inputs(&core, &task, parent.as_ref(), &latest).unwrap();
            assert_eq!(review["mode"], "full");
            assert_eq!(review["reason"], "target_scope_changed", "GH #2930 keeps an overlapping advance full");
            assert_eq!(review["prior_blocking_findings"][0]["problem"], "Missing repair note", "{case}: {review}");
            }
            Carries => {
            assert!(outcome.contains("the merge continued automatically"), "{case}: {outcome}");
            assert_eq!(latest.id, dispatch.id, "{case}: no second review");
            let tree = run(repo, &["merge-tree", "--write-tree", &moved, &source]);
            assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
            run(repo, &["merge-base", "--is-ancestor", &source, "main"]);
            let receipt: TargetAdvance = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
            assert_eq!(receipt.dispatch_id, dispatch.id);
            assert_eq!(receipt.reviewed_candidate_sha, candidate.proof.head_commit);
            assert_ne!(receipt.rebuilt_candidate_sha, receipt.reviewed_candidate_sha);
            assert_eq!(run(repo, &["show", "-s", "--format=%T %P", &receipt.rebuilt_candidate_sha]),
                format!("{tree} {moved} {source}"));
            }
        }
    }
}

#[test]
fn queued_review_conflict_recovery_uses_one_target_resolver_cas_80a2() {
    use cas_types::{Agent, AgentRole, DeliveryMode, TaskStatus, VerificationDispatchState};
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let allow_trunk_for = |root: &Path, task_id: &str| {
        let dir = root.join("verification-held-allow-trunk");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(task_id), b"").unwrap();
    };
    let attach_worker = |core: &CasCore, task_id: &str| {
        let worker = Agent::new_with_role("worker-agent".into(), "worker".into(), AgentRole::Worker);
        core.open_agent_store().unwrap().register(&worker).unwrap();
        let store = core.open_task_store().unwrap();
        let mut task = store.get(task_id).unwrap();
        task.assignee = Some("worker".into());
        store.update(&task).unwrap();
    };
    let push_from_detached = |repo: &Path, worktree: &Path, start: &str, branch: &str, body: &str, msg: &str| -> String {
        run(repo, &["worktree", "add", "-q", "--detach", worktree.to_str().unwrap(), start]);
        let sha = commit_file(worktree, "README.md", body, msg);
        run(worktree, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
        run(repo, &["worktree", "remove", "--force", worktree.to_str().unwrap()]);
        sha
    };

    // Case 1: published conflict resolution on origin/main preserves unchanged approval,
    // and an unreachable origin with stale conflicting cache never retires it.
    {
        let delivery = train_delivery_with_origin("main", None, None, TrainOrigin::Lane);
        record_approval(&delivery.root, &delivery.dispatch, &delivery.dispatch.owner_agent_id);
        let ApprovedTrainDelivery { _env, dir, root, core, task, source, candidate, dispatch } = delivery;
        let repo = dir.path();
        let bare = repo.join(".git/origin.git");
        run(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        attach_worker(&core, &task.id);
        allow_trunk_for(&root, &task.id);
        let base = run(repo, &["rev-parse", "main"]);
        let writer = root.join("origin-writer");
        let conflict = push_from_detached(
            repo, &writer, &base, "main", &train_readme("heading", "conflicting main"), "conflicting main",
        );
        // Cache the conflicting origin tip locally, then resolve it on published origin/main.
        run(repo, &["fetch", "-q", "origin", "main"]);
        assert_eq!(run(repo, &["rev-parse", "refs/remotes/origin/main"]), conflict);
        let resolved = push_from_detached(
            repo, &writer, &conflict, "main", &train_readme("heading", "base"), "resolve conflict on published main",
        );
        // Rewind local remote-tracking ref back to the stale conflicting tip.
        run(repo, &["update-ref", "refs/remotes/origin/main", &conflict]);
        assert_eq!(run(bare.as_path(), &["rev-parse", "refs/heads/main"]), resolved);

        // Fetch-failure safeguards: unreachable origin must not retire approval on either
        // a stale cached conflict or a stale cached non-conflicting near-edit.
        let near_edit = {
            run(repo, &["worktree", "add", "-q", "--detach", writer.to_str().unwrap(), &base]);
            let sha = commit_file(
                &writer,
                "README.md",
                &train_readme("heading", "base")
                    .replacen("base\nfiller\nfiller\nfiller\n", "base\nfiller\nfiller\nedited\n", 1),
                "stale near edit",
            );
            run(repo, &["worktree", "remove", "--force", writer.to_str().unwrap()]);
            sha
        };
        let missing = root.join("missing-origin.git");
        run(repo, &["remote", "set-url", "origin", missing.to_str().unwrap()]);
        for (stale_kind, stale_sha) in [("conflict", conflict.as_str()), ("near-edit", near_edit.as_str())] {
            run(repo, &["update-ref", "refs/remotes/origin/main", stale_sha]);
            let recheck = core.prepare_premerge_verification(&task, repo, "factory/worker", "main")
                .expect_err(&format!("unreachable origin with stale {stale_kind} cache must hold review"));
            let data = recheck.data.clone().unwrap_or_default();
            assert_eq!(data["reason"], "review_recheck_failed", "{stale_kind}: {recheck:?}");
            assert_eq!(data["dispatch_id"], dispatch.id, "{stale_kind}: {recheck:?}");
            let offline = runtime.block_on(core.worktree_merge(
                "factory/worker", false, Some(&task.id), true, Some(false), false, None,
            ));
            assert!(offline.is_err(), "unreachable origin with stale {stale_kind} cache must not merge: {offline:?}");
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                VerificationDispatchState::Resolved, "{stale_kind}: fetch failure must preserve unchanged approval");
            assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
                dispatch.id, "{stale_kind}: fetch failure must not create a replacement review");
            assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status,
                TaskStatus::AwaitingMerge, "{stale_kind}: fetch failure must not return task to repair");
        }
        run(repo, &["update-ref", "refs/remotes/origin/main", &conflict]);

        // Restore published origin: probe refreshes to `resolved`, approval stands, merge lands on `resolved`.
        run(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        assert!(record_queued_merge(&root, &dispatch.id));
        let outcome = runtime.block_on(
            core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved),
        ).unwrap();
        assert!(outcome.contains("the merge continued automatically"), "{outcome}");
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            VerificationDispatchState::Resolved, "{outcome}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
            dispatch.id, "no second review");
        let audit = candidate.directory().unwrap().join(format!("advance-{resolved}.json"));
        let receipt: TargetAdvance = serde_json::from_slice(&std::fs::read(audit).unwrap()).unwrap();
        assert_eq!(receipt.dispatch_id, dispatch.id);
        let landed = run(bare.as_path(), &["rev-parse", "refs/heads/main"]);
        assert_eq!(run(repo, &["rev-parse", "main"]), landed);
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^1")]), resolved);
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^2")]), source);
    }

    // Case 2: origin-only target (no local branch) is probed and returns real conflict to repair.
    {
        let delivery = train_delivery_with_origin("epic/train", None, None, TrainOrigin::Lane);
        record_approval(&delivery.root, &delivery.dispatch, &delivery.dispatch.owner_agent_id);
        let ApprovedTrainDelivery { _env, dir, root, core, task, dispatch, .. } = delivery;
        let repo = dir.path();
        let bare = repo.join(".git/origin.git");
        run(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        attach_worker(&core, &task.id);
        let base = run(repo, &["rev-parse", "epic/train"]);
        // Delete the local target branch so `epic/train` exists only on origin.
        run(repo, &["checkout", "-q", "main"]);
        run(repo, &["branch", "-D", "epic/train"]);
        assert!(!Command::new("git").current_dir(repo)
            .args(["show-ref", "--verify", "--quiet", "refs/heads/epic/train"]).status().unwrap().success());
        let writer = root.join("origin-only-writer");
        let origin_conflict = push_from_detached(
            repo, &writer, &base, "epic/train", &train_readme("heading", "origin train conflict"), "origin train conflict",
        );
        // Keep cached remote-tracking ref stale at base so the probe must fetch origin/epic/train.
        run(repo, &["update-ref", "refs/remotes/origin/epic/train", &base]);

        assert!(record_queued_merge(&root, &dispatch.id));
        let outcome = runtime.block_on(
            core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved),
        ).unwrap();
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            VerificationDispatchState::Invalidated, "{outcome}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
            dispatch.id, "conflict returns delivery without a replacement review");
        let returned = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert_eq!(returned.status, TaskStatus::Open, "real conflict must return to repair");
        assert_eq!(returned.deliverables.factory_branch_anchor, None);
        assert!(returned.notes.contains(&origin_conflict), "repair note must name origin target SHA: {}", returned.notes);
        assert!(!Command::new("git").current_dir(repo)
            .args(["show-ref", "--verify", "--quiet", "refs/heads/epic/train"]).status().unwrap().success(),
            "conflict probe must not create a local branch");
        assert_eq!(run(bare.as_path(), &["rev-parse", "refs/heads/epic/train"]), origin_conflict);
        let expected_notice = format!(
            "approved the delivery but was retired because epic/train moved to {} and now conflicts with the delivery, so its queued merge was dropped",
            &origin_conflict[..12],
        );
        assert!(outcome.contains(&expected_notice), "{outcome}");
        assert!(outcome.contains("The delivery needs epic/train merged into factory/worker with the conflict resolved"), "{outcome}");
        let worker_notices = crate::store::open_prompt_queue_store(&root).unwrap()
            .peek_unseen_for_recipient("worker", None, 10).unwrap();
        assert_eq!(worker_notices.len(), 1, "one worker conflict notice: {worker_notices:?}");
        assert!(worker_notices[0].prompt.contains(&origin_conflict) && worker_notices[0].prompt.contains("README.md"),
            "{}", worker_notices[0].prompt);
    }

    // Case 3: LocalMerge with an origin remote at a different commit: probe, worker notice,
    // and supervisor retirement notice all agree on the local commit (never origin).
    {
        let delivery = train_delivery_with_origin("main", None, None, TrainOrigin::Lane);
        record_approval(&delivery.root, &delivery.dispatch, &delivery.dispatch.owner_agent_id);
        let ApprovedTrainDelivery { _env, dir, root, core, task, dispatch, .. } = delivery;
        let repo = dir.path();
        let bare = repo.join(".git/origin.git");
        run(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        attach_worker(&core, &task.id);
        allow_trunk_for(&root, &task.id);
        let store = core.open_task_store().unwrap();
        let mut local_task = store.get(&task.id).unwrap();
        local_task.delivery_mode = DeliveryMode::LocalMerge;
        store.update(&local_task).unwrap();
        let base = run(repo, &["rev-parse", "main"]);
        // Advance origin/main (and its tracking ref) to a different conflicting commit than local main.
        let writer = root.join("localmerge-origin-writer");
        let origin_tip = push_from_detached(
            repo, &writer, &base, "main", &train_readme("heading", "origin-only conflict"), "origin conflict",
        );
        run(repo, &["fetch", "-q", "origin", "main"]);
        assert_eq!(run(repo, &["rev-parse", "refs/remotes/origin/main"]), origin_tip);
        let local_tip = commit_file(repo, "README.md", &train_readme("heading", "local main conflict"), "local conflict");
        assert_ne!(local_tip, origin_tip);

        // Case 4 (inline on the same disposable fixture before recovery runs):
        // a conflict first observed during preparation must not invalidate the prior
        // dispatch before the caller runs conflict recovery.
        let prep_err = core.prepare_premerge_verification(&local_task, repo, "factory/worker", "main").unwrap_err();
        assert!(crate::gates::codes_in(&prep_err.message).contains(&"G-104"), "{prep_err:?}");
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            VerificationDispatchState::Resolved,
            "failed conflicting build during preparation must not prematurely invalidate the dispatch");
        assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);

        // Now run the queued approved merge: probe, worker notice, and retirement notice all use local_tip.
        assert!(record_queued_merge(&root, &dispatch.id));
        let outcome = runtime.block_on(
            core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved),
        ).unwrap();
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            VerificationDispatchState::Invalidated, "{outcome}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
            dispatch.id);
        let returned = store.get(&task.id).unwrap();
        assert_eq!(returned.status, TaskStatus::Open, "real conflict must return to repair");
        assert_eq!(returned.deliverables.factory_branch_anchor, None);
        assert!(returned.notes.contains(&local_tip) && !returned.notes.contains(&origin_tip),
            "LocalMerge repair note must cite local commit {local_tip}, not origin {origin_tip}: {}", returned.notes);
        let expected_notice = format!(
            "approved the delivery but was retired because main moved to {} and now conflicts with the delivery, so its queued merge was dropped",
            &local_tip[..12],
        );
        assert!(outcome.contains(&expected_notice), "retirement notice must agree on local commit: {outcome}");
        assert!(!outcome.contains(&origin_tip[..12]), "retirement notice must not cite origin commit: {outcome}");
        assert!(outcome.contains("The delivery needs main merged into factory/worker with the conflict resolved"), "{outcome}");
        let worker_notices = crate::store::open_prompt_queue_store(&root).unwrap()
            .peek_unseen_for_recipient("worker", None, 10).unwrap();
        assert_eq!(worker_notices.len(), 1, "one worker conflict notice: {worker_notices:?}");
        assert!(worker_notices[0].prompt.contains(&local_tip) && !worker_notices[0].prompt.contains(&origin_tip),
            "worker notice must agree on local commit {local_tip}: {}", worker_notices[0].prompt);
        assert_eq!(run(repo, &["rev-parse", "main"]), local_tip);
        assert_eq!(run(bare.as_path(), &["rev-parse", "refs/heads/main"]), origin_tip);

        // Immediate post-conflict LocalMerge landing with origin/main still diverged:
        // worker resolves against local_tip, gets fresh approval bound to local_tip,
        // and worktree_merge lands cleanly on local main without G-112 rollback or
        // touching origin/main; reverse close-gate return also honors local main.
        let lane = root.join("worktrees/worker");
        assert!(!Command::new("git").current_dir(&lane).args(["merge", "main"]).status().unwrap().success());
        std::fs::write(lane.join("README.md"), train_readme("heading", "resolved local + worker")).unwrap();
        run(&lane, &["add", "README.md"]);
        run(&lane, &["commit", "-q", "-m", "resolve local conflict"]);
        let resolved_source = run(&lane, &["rev-parse", "HEAD"]);
        let mut reparked = store.get(&task.id).unwrap();
        reparked.status = TaskStatus::AwaitingMerge;
        reparked.deliverables.factory_branch_anchor = Some(resolved_source.clone());
        reparked.deliverables.parked_branch = Some("factory/worker".into());
        reparked.deliverables.parked_close_reason = Some("CI passed".into());
        store.update(&reparked).unwrap();
        let held = runtime.block_on(core.worktree_merge(
            "factory/worker", false, Some(&task.id), true, Some(false), false, None,
        )).expect_err("re-parked LocalMerge delivery must dispatch review against local_tip");
        let fresh_dispatch_id = held.data.as_ref().and_then(|d| d["dispatch_id"].as_str()).unwrap().to_string();
        let fresh_dispatch = cas_store::get_verification_dispatch(&root, &fresh_dispatch_id).unwrap();
        let fresh_candidate = original_candidate_for_dispatch(&root, &fresh_dispatch).unwrap().unwrap();
        assert_eq!(fresh_candidate.target_sha, local_tip, "fresh LocalMerge candidate must bind local_tip");
        record_approval(&root, &fresh_dispatch, &fresh_dispatch.owner_agent_id);
        let merged = runtime.block_on(core.worktree_merge(
            "factory/worker", false, Some(&task.id), true, Some(false), false, None,
        )).unwrap();
        assert!(!merged.is_error.unwrap_or(false), "approved diverged LocalMerge must not roll back: {merged:?}");
        let landed = run(repo, &["rev-parse", "main"]);
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^1")]), local_tip);
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^2")]), resolved_source);
        assert_eq!(run(bare.as_path(), &["rev-parse", "refs/heads/main"]), origin_tip, "origin must stay untouched");
        assert!(fresh_candidate.directory().unwrap().join("promotion.json").is_file(), "promotion must persist");
        let after_merge = store.get(&task.id).unwrap();
        assert_eq!(after_merge.status, TaskStatus::AwaitingMerge, "held close gate keeps task parked for return check");
        let returned_msg = crate::mcp::tools::core::task::lifecycle::merge_close::return_merged_delivery_for_source_fix(
            &root, "owner", &after_merge, repo, "main", "qa gate failed",
        ).unwrap();
        assert!(!returned_msg.is_empty(), "LocalMerge reverse close-gate return must resolve local main");
        assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Open);
    }

    // Case 3b/3c: LocalMerge lands cleanly when local main is ahead of origin/main
    // (no G-110 rollback) and when origin/main is ahead of local main (both approved
    // and unreviewed sibling: lands on local main without G-112 or merging origin).
    for (case, approved) in [
        ("local-ahead", true),
        ("origin-ahead-approved", true),
        ("origin-ahead-unreviewed", false),
    ] {
        let delivery = train_delivery_with_origin("main", None, None, TrainOrigin::Lane);
        if approved {
            record_approval(&delivery.root, &delivery.dispatch, &delivery.dispatch.owner_agent_id);
        }
        let ApprovedTrainDelivery { _env, dir, root, core, task, source, .. } = delivery;
        let repo = dir.path();
        let bare = repo.join(".git/origin.git");
        run(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        attach_worker(&core, &task.id);
        allow_trunk_for(&root, &task.id);
        if !approved {
            std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[verification]\nenabled = false\n").unwrap();
        }
        let store = core.open_task_store().unwrap();
        let mut local_task = store.get(&task.id).unwrap();
        local_task.delivery_mode = DeliveryMode::LocalMerge;
        store.update(&local_task).unwrap();
        let base = run(repo, &["rev-parse", "main"]);
        let (expected_parent, expected_origin, origin_only) = if case == "local-ahead" {
            let local_ahead = commit_file(repo, "local_only.txt", "unpushed local work\n", "unpushed local commit");
            (local_ahead, base.clone(), None)
        } else {
            let writer = root.join("ahead-origin-writer");
            run(repo, &["worktree", "add", "-q", "--detach", writer.to_str().unwrap(), &base]);
            let origin_ahead = commit_file(&writer, "origin_only.txt", "origin work\n", "origin ahead commit");
            run(&writer, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
            run(repo, &["worktree", "remove", "--force", writer.to_str().unwrap()]);
            run(repo, &["fetch", "-q", "origin", "main"]);
            (base.clone(), origin_ahead.clone(), Some(origin_ahead))
        };
        let cleanup = case != "origin-ahead-approved";
        let merged = runtime.block_on(core.worktree_merge(
            "factory/worker", false, Some(&task.id), true, Some(cleanup), false, None,
        )).unwrap();
        assert!(!merged.is_error.unwrap_or(false), "{case}: LocalMerge must succeed cleanly: {merged:?}");
        if cleanup {
            assert!(!root.join("worktrees/worker").exists(), "{case}: LocalMerge cleanup must remove worktree");
            assert!(!Command::new("git").current_dir(repo)
                .args(["show-ref", "--verify", "--quiet", "refs/heads/factory/worker"]).status().unwrap().success(),
                "{case}: LocalMerge cleanup must delete merged source branch");
        }
        let landed = run(repo, &["rev-parse", "main"]);
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^1")]), expected_parent, "{case}");
        assert_eq!(run(repo, &["rev-parse", &format!("{landed}^2")]), source, "{case}");
        assert_eq!(run(bare.as_path(), &["rev-parse", "refs/heads/main"]), expected_origin, "{case}: origin untouched");
        if let Some(origin_ahead) = origin_only {
            assert!(!Command::new("git").current_dir(repo)
                .args(["merge-base", "--is-ancestor", &origin_ahead, "main"]).status().unwrap().success(),
                "{case}: LocalMerge must not pull origin/main into local main");
        }
    }
}

#[test]
fn approved_merge_continues_when_candidate_preparation_finishes_cas_f638() {
    use std::time::Duration;
    let ApprovedTrainDelivery { _env, dir, root, core, task, source, candidate, dispatch } = approved_train_delivery("epic/train");
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (notice_core, notice_task) = (core.clone(), task.clone());
    let CandidatePreparation::Pending(Some(job)) = bounded_candidate_preparation(
        "cas-f638".into(), Duration::ZERO,
        move || { let _ = gate.recv(); Ok(candidate) },
        move |result| candidate_preparation_notice(&notice_core, &notice_task,
            "factory/worker", "cas-f638", result),
    ) else { panic!("expected the merge to hold on a background build") };
    release.send(()).unwrap();
    job.join().unwrap();
    assert!(Command::new("git").current_dir(dir.path())
        .args(["merge-base", "--is-ancestor", &source, "epic/train"])
        .status().unwrap().success(), "the approved delivery did not land");
    assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
        dispatch.id, "the approved candidate started another review");
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    assert!(!rows.iter().any(|row| row.summary.as_deref() == Some("premerge_candidate_ready")),
        "the supervisor was asked to retry: {rows:?}");
}

/// Dec 4, 11:31 PM ET: an approval that completed on prowl died on G-177 and
/// the crown holder was never asked. A supervisor without the crown asks the
/// holder once per dispatch and never attempts the merge.
#[test]
fn approved_default_branch_delivery_asks_the_crown_holder_cas_fc18() {
    // `..` would drop the fixture's temp dir, and its `.cas`, on this line.
    let ApprovedTrainDelivery { _env, dir: _dir, root, core, task, dispatch, .. } = approved_train_delivery("main");
    crown_held_elsewhere(&root);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for _ in 0..2 {
        runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
    }
    assert_eq!(merge_asks(&root), [format!("merge-ready:{}:{}", task.id, dispatch.id)]);
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    assert!(!format!("{rows:?}").contains("G-177"), "the peer attempted the crown holder's merge: {rows:?}");
    assert_eq!(approval_receipt(&root, "handed-off", &dispatch).map(|receipt| receipt["handed_off_by"].clone()),
        Some(serde_json::json!("owner")));
    assert_eq!(approval_receipt(&root, "approved", &dispatch), None);
}

#[test]
fn merge_gates_protect_master_when_init_default_branch_names_an_absent_main_cas_7412() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for gate in ["G-111", "lead-only"] {
        let ApprovedTrainDelivery { _env: mut env, dir, root, core, task, source, dispatch, .. } =
            train_delivery_with_origin("master", None, None, TrainOrigin::Lane);
        let repo = dir.path();
        run(repo, &["config", "init.defaultBranch", "main"]);
        run(repo, &["config", "remote.origin.followRemoteHEAD", "never"]);
        let gh = root.join("gh");
        crate::test_paths::warm_stub(&gh, "#!/bin/sh\nexit 1\n");
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        if gate == "lead-only" {
            crown_held_elsewhere(&root);
        }
        let detail = runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        assert!(!landed(repo, &source, "master"), "{gate}: {detail}");
        if gate == "lead-only" {
            assert_eq!(merge_asks(&root), [format!("merge-ready:{}:{}", task.id, dispatch.id)], "{detail}");
        } else {
            assert!(crate::gates::codes_in(&detail).contains(&"G-111"), "{detail}");
        }
    }
}

const CLOUD_PROJECT: &str = "[project]\ncanonical_id='fixture'\n";

fn crown_held_elsewhere(root: &Path) {
    use crate::cloud::crown::{Supervisor, test_cloud};
    let config = std::fs::read_to_string(root.join("config.toml")).unwrap();
    std::fs::write(root.join("config.toml"), format!("{config}{CLOUD_PROJECT}")).unwrap();
    crate::cloud::CloudConfig { endpoint: "http://127.0.0.1:9".into(), token: Some("token".into()), ..Default::default() }
        .save_to_cas_dir(root).unwrap();
    test_cloud::occupy(root, Supervisor { agent_id: "holder".into(), name: "soundwave".into(), machine: "soundwave".into() });
}

fn unlink_cloud(root: &Path) {
    let config = std::fs::read_to_string(root.join("config.toml")).unwrap();
    std::fs::write(root.join("config.toml"), config.replace(CLOUD_PROJECT, "")).unwrap();
    std::fs::remove_file(root.join("cloud.json")).unwrap();
}

fn merge_asks(root: &Path) -> Vec<String> {
    rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .prepare("SELECT json_extract(payload,'$.dedupe_key') FROM peer_message_outbox
            WHERE json_extract(payload,'$.recipient_agent_id')='holder'").unwrap()
        .query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn respawn_train_owner(root: &Path, session: &str, unregister: bool) -> cas_types::Agent {
    let agents = crate::store::open_agent_store(root).unwrap();
    let owner = agents.get("owner").unwrap();
    agents.shutdown_registration(&owner, Some("context respawn")).unwrap();
    if unregister {
        agents.unregister_registration(&owner).unwrap();
    }
    let mut live = cas_types::Agent::new_with_role("owner-respawned".into(), "supervisor".into(),
        cas_types::AgentRole::Supervisor);
    live.factory_session = Some(session.into());
    live.machine_id = owner.machine_id.clone();
    agents.register(&live).unwrap();
    live
}

/// `step`: `handed-off` (asked the crown holder) or `approved` (ran the merge).
fn approval_receipt(root: &Path, step: &str, dispatch: &VerificationDispatch) -> Option<serde_json::Value> {
    crate::store::open_supervisor_queue_store(root).unwrap()
        .get_by_transition_key(&format!("automatic-verifier-{step}:{}", dispatch.id)).unwrap()
        .map(|receipt| serde_json::from_str(&receipt.payload).unwrap())
}

/// A live supervisor of `session` on this machine registers under the owner's
/// ID, as an explicit SessionStart in another factory may (registration.rs).
fn reuse_owner_id(root: &Path, session: &str) -> cas_types::Agent {
    let agents = crate::store::open_agent_store(root).unwrap();
    let mut reused = cas_types::Agent::new_with_role("owner".into(), "other-supervisor".into(),
        cas_types::AgentRole::Supervisor);
    reused.factory_session = Some(session.into());
    reused.machine_id = agents.get("owner-respawned").unwrap().machine_id;
    agents.register(&reused).unwrap();
    reused
}

/// AC4: the owner respawns between dispatch and approval. The merge runs as
/// the live supervisor of the factory session recorded on the dispatch, even
/// when the owner's ID is live again in another factory session. A close that a
/// gate holds after the landing names that gate in the one landing notice, even
/// when a failed merge of the same tip already sent its own.
#[test]
fn approved_merge_runs_as_the_respawned_supervisor_cas_89f0() {
    for (unregister, reused) in [(true, false), (false, false), (true, true)] {
        let case = format!("unregister={unregister} reused={reused}");
        // The respawned supervisor records the approval of the review its predecessor dispatched.
        let origin = if unregister { TrainOrigin::Local } else { TrainOrigin::HeldClose };
        let ApprovedTrainDelivery { _env, dir, root, core, source, dispatch, .. } =
            train_delivery_with_origin("epic/train", Some("train-factory"), None, origin);
        let live = respawn_train_owner(&root, "train-factory", unregister);
        if reused {
            reuse_owner_id(&root, "other-factory");
        }
        if !unregister {
            let parked = core.open_task_store().unwrap().get(&dispatch.task_id).unwrap();
            crate::supervisor_notices::publish_merge_outcome(&root, Some(&live.id), "the merge failed",
                &crate::supervisor_notices::merge_outcome_occurrence(&parked).unwrap(),
                serde_json::json!({"task_id": parked.id})).unwrap();
        }
        record_approval(&root, &dispatch, &live.id);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let detail = runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        assert!(landed(dir.path(), &source, "epic/train"), "{case}: {detail}");
        let payload = approval_receipt(&root, "approved", &dispatch).unwrap();
        assert_eq!((&payload["requested_by"], &payload["executed_by"]),
            (&serde_json::json!("owner"), &serde_json::json!("owner-respawned")), "{case}: {payload}");
        let outcomes: Vec<serde_json::Value> = crate::store::open_supervisor_queue_store(&root).unwrap()
            .poll("owner-respawned", 20).unwrap().iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
            .filter(|notice| notice["kind"] == "merge_outcome").collect();
        let landings: Vec<_> = outcomes.iter().filter(|notice| notice["context"]["landed"] == true).collect();
        assert_eq!((outcomes.len(), landings.len()), (1 + usize::from(!unregister), 1), "{case}: {outcomes:?}");
        let codes = crate::gates::codes_in(landings[0]["detail"].as_str().unwrap());
        assert_eq!(codes.contains(&"G-31"), !unregister, "{case}: {landings:?}");
    }
}

/// The owner approves, then ends, stops heartbeating (still Active) or has its
/// ID reused by a supervisor of another factory session, live or since gone
/// stale, before the merge runs. A live supervisor of another factory session
/// never speaks for the recorded one, nor does the owner ask the crown holder
/// (FLOW.md rows 9, 10, 15).
#[test]
fn approved_merge_without_a_live_session_supervisor_refuses_g113_cas_89f0() {
    for (target, asked_while_live) in [("epic/train", false), ("main", false), ("main", true)] {
        for owner_end in ["deleted", "shut down", "heartbeat 301 s old", "ID reused in another factory",
            "ID reused in another factory, then stale"] {
            let case = format!("target={target} asked_while_live={asked_while_live} owner={owner_end}");
            let ApprovedTrainDelivery { _env, dir, root, core, source, dispatch, .. } =
                approved_train_delivery_for(target, Some("train-factory"), |_| None);
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            if target == "main" {
                crown_held_elsewhere(&root);
            }
            if asked_while_live {
                runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
            }
            if owner_end == "heartbeat 301 s old" {
                let agents = crate::store::open_agent_store(&root).unwrap();
                let mut owner = agents.get("owner").unwrap();
                owner.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(301);
                agents.update(&owner).unwrap();
            } else {
                respawn_train_owner(&root, "other-factory", owner_end != "shut down");
            }
            if owner_end.starts_with("ID reused") {
                let mut reused = reuse_owner_id(&root, "other-factory");
                if owner_end.ends_with("stale") {
                    reused.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(301);
                    crate::store::open_agent_store(&root).unwrap().update(&reused).unwrap();
                }
            }
            let detail = runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
            assert!(crate::gates::codes_in(&detail).contains(&"G-113"), "{case}: {detail}");
            assert!(!landed(dir.path(), &source, target), "{case}: {detail}");
            assert_eq!(merge_asks(&root).len(), usize::from(asked_while_live), "{case}");
        }
    }
}

/// A respawned supervisor replays the approval its predecessor handed to the
/// crown holder: the holder is not asked twice while that ask may still be
/// sent, even by a send leased past the retry lifetime. Only an abandoned ask
/// is asked again. Once the crown no longer sits on another machine, the
/// replay merges here, and the receipts keep both the hand-off and the
/// executor (FLOW.md rows 4-6, 10-12, 16-18).
#[test]
fn crown_handoff_replay_asks_again_only_when_abandoned_and_a_later_local_merge_credits_its_executor_cas_89f0() {
    for respawn in [None, Some(false), Some(true)] {
        let ApprovedTrainDelivery { _env, dir, root, core, source, dispatch, .. } =
            approved_train_delivery_for("main", Some("train-factory"), |_| None);
        crown_held_elsewhere(&root);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        let executor = match respawn {
            Some(unregister) => respawn_train_owner(&root, "train-factory", unregister).id,
            None => "owner".to_string(),
        };
        runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        assert_eq!(merge_asks(&root).len(), 1, "respawn={respawn:?}");
        let lifetime = crate::cloud::peer_mailbox::OUTBOX_TTL_SECS;
        for (ask, asks) in [(format!("state='retrying',created_at=created_at-{lifetime}-1"), 1), ("state='abandoned'".into(), 2)] {
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(&format!(
                "UPDATE peer_message_outbox SET {ask} WHERE id=(SELECT MAX(id) FROM peer_message_outbox
                    WHERE json_extract(payload,'$.recipient_agent_id')='holder')"), []).unwrap();
            runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
            assert_eq!(merge_asks(&root).len(), asks, "respawn={respawn:?} {ask}");
        }
        unlink_cloud(&root);
        let detail = runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        assert!(landed(dir.path(), &source, "main"), "respawn={respawn:?}: {detail}");
        let receipt = |step| approval_receipt(&root, step, &dispatch).unwrap_or_default();
        assert_eq!((&receipt("handed-off")["handed_off_by"], &receipt("approved")["executed_by"]),
            (&serde_json::json!("owner"), &serde_json::json!(executor)), "respawn={respawn:?}");
    }
}

#[test]
fn landed_approved_delivery_closes_without_another_review_cas_f638() {
    let ApprovedTrainDelivery { _env, dir, root, core, task, dispatch, .. } = approved_train_delivery("epic/train");
    let repo = dir.path();
    commit_file(repo, "README.md", &train_readme("new heading", "base"), "target edits a delivered file");
    run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge pull request"]);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let reconciled = runtime.block_on(core.worktree_merge("factory/worker", false, Some(&task.id),
        false, Some(false), false, None)).unwrap();
    assert_ne!(reconciled.is_error, Some(true), "{reconciled:?}");
    let close = serde_json::from_value(serde_json::json!({"id": task.id,
        "reason": "Landed through the merge queue on its approved tip"})).unwrap();
    let closed = runtime.block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(close)));
    assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status,
        cas_types::TaskStatus::Closed, "{closed:?}");
    assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id,
        dispatch.id, "the landed delivery started another review");
}

#[test]
fn each_failed_candidate_retry_reports_its_failure_gh2106() {
    use std::sync::mpsc;
    use std::time::Duration;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("candidate-owner".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let mut task = Task::new("cas-c998".into(), "Failing candidate".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    core.open_task_store().unwrap().add(&task).unwrap();
    // The retry resolves the same source, target and context: one build key.
    let key = format!("failing-candidate:{}", root.display());
    for _ in 0..2 {
        let (release, gate) = mpsc::channel::<()>();
        let (notice_core, notice_task, notice_key) = (core.clone(), task.clone(), key.clone());
        let preparation = bounded_candidate_preparation(key.clone(), Duration::ZERO,
            move || { let _ = gate.recv(); Err(fail("reference-history exited 128")) },
            move |result| candidate_preparation_notice(&notice_core, &notice_task,
                "factory/w", &notice_key, result),
        );
        let CandidatePreparation::Pending(Some(job)) = preparation else {
            panic!("expected the merge to hold on a background build");
        };
        release.send(()).unwrap();
        job.join().unwrap();
    }
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    let failed = rows.iter().filter(|row|
        row.summary.as_deref() == Some("premerge_candidate_failed")).count();
    assert_eq!(failed, 2, "each failed attempt reports its own failure");
}

#[test]
fn slow_candidate_build_returns_hold_and_reuses_cache_cas_352b() {
    use std::sync::mpsc;
    use std::time::Duration;
    let BatchDelivery { _env, dir, root, core, task, source, target } = batch_delivery("cas-352b");
    let repo = dir.path();
    let digest = context_digest(&root, &task).unwrap();
    let key = bound_candidate_key(&task.id, &repo.canonicalize().unwrap(),
        "factory/w", &source, "main", &target, &digest, None).unwrap();
    let directory = root.join("verification-candidates").join(key);
    // Hold the actual immutable-candidate lock, not the provider-launch seam.
    let held = crate::worktree::target_lock::lock_delivery_target(
        &root, repo, &format!("candidate:{}", directory.display()),
    ).unwrap();
    let flight = format!("slow-candidate:{}", root.display());
    let worker = core.clone();
    let build_task = task.clone();
    let build_repo = repo.to_path_buf();
    let build_digest = digest.clone();
    let notice_core = core.clone();
    let notice_task = task.clone();
    let notice_key = flight.clone();
    let request_key = flight.clone();
    let (returned_tx, returned_rx) = mpsc::channel();
    let request = std::thread::spawn(move || {
        let result = bounded_candidate_preparation(request_key, Duration::ZERO,
            move || worker.build_verification_candidate_sync(&build_task, &build_repo,
                "factory/w", "main", build_digest, None),
            move |result| candidate_preparation_notice(&notice_core, &notice_task,
                "factory/w", &notice_key, result),
        );
        returned_tx.send(result).unwrap();
    });
    let early = returned_rx.recv_timeout(Duration::from_secs(5));
    let coalesced = if matches!(&early, Ok(CandidatePreparation::Pending(_))) {
        matches!(bounded_candidate_preparation(flight, Duration::ZERO,
            || panic!("duplicate candidate build"), |_| panic!("duplicate ready notice")),
            CandidatePreparation::Pending(None))
    } else { false };
    drop(held);
    request.join().unwrap();
    let job = match early.expect("the response must return while candidate preparation is locked") {
        CandidatePreparation::Pending(Some(job)) => job,
        _ => panic!("expected a background candidate build"),
    };
    job.join().unwrap();
    assert!(coalesced);
    assert!(directory.join("candidate.json").exists());
    let candidate = core.build_verification_candidate(&task, repo,
        "factory/w", "main", digest, None).unwrap();
    assert_eq!(candidate.source_sha, source);
    assert_eq!(candidate.target_sha, target);
    assert_eq!(run(repo, &["rev-parse", "main"]), target);
    assert_eq!(run(repo, &["rev-parse", "factory/w"]), source);
    // Standard code in batch mode must get its review before publication, and
    // the finished background build dispatches it with no supervisor retry.
    assert_eq!(review_tier::tier_for_delivery(&task, repo).unwrap().tier,
        review_tier::VerificationTier::Standard);
    assert!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some());
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    assert!(!rows.iter().any(|row| row.summary.as_deref() == Some("premerge_candidate_failed")), "{rows:?}");
}

#[test]
fn finished_candidate_starts_review_unless_delivery_moved_cas_02d0() {
    let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-02d0");
    let candidate = core.build_verification_candidate(&task, dir.path(), "factory/w", "main",
        context_digest(&root, &task).unwrap(), None).unwrap();
    let count = |kind: &str| crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
        .iter().filter(|row| row.summary.as_deref() == Some(kind)).count();
    let started = || cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some();
    let mut moved = task.clone();
    moved.status = cas_types::TaskStatus::Blocked;
    candidate_preparation_notice(&core, &moved, "factory/w", "cas-02d0", &Ok(candidate.clone()));
    assert!(!started(), "a moved delivery started a review");
    candidate_preparation_notice(&core, &task, "no-such-branch", "cas-02d0", &Ok(candidate.clone()));
    assert!(!started());
    assert_eq!(count("premerge_candidate_failed"), 1, "the failed start was not reported");
    candidate_preparation_notice(&core, &task, "factory/w", "cas-02d0", &Ok(candidate));
    assert!(started(), "the finished candidate did not start its review");
    assert_eq!(count("premerge_candidate_failed"), 1);
}

#[test]
fn verifier_finds_the_batch_walk_that_saw_its_surface_cas_fb3b() {
    for (name, restyled, reworked, covered) in [
        ("stacked", false, false, true), ("restyled", true, false, false), ("reworked", false, true, false),
    ] {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-fb3b");
        let repo = dir.path();
        std::fs::write(repo.join(".git/info/exclude"), "LEDGER.md\nvisual-qa/\nartifacts/\n").unwrap();
        run(repo, &["checkout", "-q", "-b", "stack", "main"]);
        commit_file(repo, "other.html", "<p>other</p>\n", "stack member");
        run(repo, &["checkout", "-q", "factory/w"]);
        let anchor = commit_file(repo, "index.html", "<h1>Ranking</h1>\n", "render");
        // The walked build holds both lanes, so the delivery's own anchor is not that build.
        run(repo, &["checkout", "-q", "-b", "staging", "main"]);
        run(repo, &["merge", "-q", "--no-ff", "-m", "batch stack", "stack"]);
        run(repo, &["merge", "-q", "--no-ff", "-m", "batch lane", "factory/w"]);
        let staging = run(repo, &["rev-parse", "HEAD"]);
        run(repo, &["checkout", "-q", "main"]);
        let tasks = core.open_task_store().unwrap();
        let mut parked = tasks.get(&task.id).unwrap();
        parked.deliverables.factory_branch_anchor = Some(anchor.clone());
        tasks.update(&parked).unwrap();
        let mut owner = Task::new("cas-1b38".into(), "Browser walk".into());
        owner.origin_project = parked.origin_project.clone();
        owner.execution_note = Some("no-code".into());
        tasks.add(&owner).unwrap();
        cas_store::defer_qa_batch_evidence(&root, &parked.id, &anchor).unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let sweep = crate::qa_batch::production_tests::write_sweep(repo, &staging);
        let (ledger, artifact) = crate::qa_batch::production_tests::publish_walk(
            &artifacts, &root, repo, &owner, &parked.id, &staging, &[(parked.id.as_str(), Some(sweep.as_str()))],
        );
        let recorder = cas_types::Agent::new_with_role("candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        let receipt = crate::qa_batch::prepare_receipt(
            &root, &recorder, "external-reviewer", std::slice::from_ref(&parked.id), &staging,
            &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
        ).unwrap();
        cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
        // Main moves after the walk: the stack lands, and the surface may change under it.
        run(repo, &["merge", "-q", "--ff-only", "stack"]);
        if restyled { commit_file(repo, "style.css", "body { color: red; }\n", "restyle"); }
        if reworked {
            run(repo, &["checkout", "-q", "factory/w"]);
            parked.deliverables.factory_branch_anchor = Some(commit_file(repo, "index.html", "<h1>Reworked</h1>\n", "rework"));
            run(repo, &["checkout", "-q", "main"]);
            tasks.update(&parked).unwrap();
        }
        let candidate = core.build_verification_candidate_sync(&parked, repo, "factory/w", "main",
            context_digest(&root, &parked).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &parked.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let input = automatic::prompt(&core, &parked, &dispatch).unwrap();
        let context = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("qa").is_some()).unwrap();
        assert_eq!(context["qa"]["rendered_surface"], true, "{name}");
        assert_eq!(context["qa"]["visual_evidence_present"], covered, "{name}");
        // The verifier reads the receipt recorded after the worker's checklist, and the same journey rule.
        assert_eq!(context["qa"]["batch_receipts"][0]["id"], receipt.id, "{name}");
        assert!(input.contains(&format!("walk_journey_evidence={}", crate::qa_batch::production::JOURNEY_EVIDENCE_ID)), "{name}");
    }
}

#[test]
fn verifier_leaves_visual_evidence_to_the_production_walk_its_gate_demands_cas_a70e() {
    // qa.visual_gate=release (the default): the release walk owns the surface, so none is measured.
    for (name, extra_config, owned) in [("gated", "", Some(true)), ("ungated", "[factory]\nepic_base_branch='staging'\n", Some(false)), ("release", "", None)] {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-a70e");
        let repo = dir.path();
        run(repo, &["checkout", "-q", "factory/w"]);
        let anchor = commit_file(repo, "index.html", "<h1>Ranking</h1>\n", "render");
        run(repo, &["checkout", "-q", "main"]);
        let tasks = core.open_task_store().unwrap();
        let mut parked = tasks.get(&task.id).unwrap();
        parked.deliverables.factory_branch_anchor = Some(anchor.clone());
        tasks.update(&parked).unwrap();
        cas_store::defer_qa_batch_evidence(&root, &parked.id, &anchor).unwrap();
        let mut config = std::fs::read_to_string(root.join("config.toml")).unwrap();
        if owned.is_none() { config = config.replace("visual_gate='delivery'\n", ""); }
        std::fs::write(root.join("config.toml"), format!("{config}{extra_config}")).unwrap();
        let candidate = core.build_verification_candidate_sync(&parked, repo, "factory/w", "main",
            context_digest(&root, &parked).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &parked.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let input = automatic::prompt(&core, &parked, &dispatch).unwrap();
        let context = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("qa").is_some()).unwrap();
        assert_eq!(context["task"]["deliverables"]["files_changed"], serde_json::json!(["index.html", "work.txt"]));
        assert_eq!(context["qa"]["rendered_surface"], owned.map_or(serde_json::Value::Null, |_| true.into()), "{name}");
        assert_eq!(context["qa"]["visual_evidence_present"], false, "{name}");
        assert_eq!(context["qa"]["production_walk_owns_visual_evidence"], owned.unwrap_or(false), "{name}");
    }
}

#[tokio::test]
async fn rejection_of_a_superseded_tip_redispatches_cas_fb3b() {
    for (name, superseded) in [("fixed", true), ("synced", false)] {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery(&format!("cas-fb3b-{name}"));
        let repo = dir.path();
        let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        let tasks = core.open_task_store().unwrap();
        assert_eq!(tasks.get(&task.id).unwrap().deliverables.files_changed, ["work.txt"]);
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        run(repo, &["checkout", "-q", "factory/w"]);
        let moved = if superseded {
            run(repo, &["rm", "-q", "work.txt"]);
            commit_file(repo, "fix.txt", "fixed\n", "fix")
        } else {
            run(repo, &["commit", "--allow-empty", "-qm", "sync"]);
            run(repo, &["rev-parse", "HEAD"])
        };
        run(repo, &["checkout", "-q", "main"]);
        let mut parked = tasks.get(&task.id).unwrap();
        parked.deliverables.factory_branch_anchor = Some(moved.clone());
        tasks.update(&parked).unwrap();
        let mut verdict = Verification::new(format!("ver-{name}"), task.id.clone());
        verdict.status = VerificationStatus::Rejected;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("candidate-owner".into());
        verdict.issuer_agent_id = Some("candidate-owner".into());
        verdict.dispatch_id = Some(dispatch.id.clone());
        record_supervisor_rejection(&root, &verdict, &dispatch);
        core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Rejected).await.unwrap();
        let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_eq!(latest.id != dispatch.id, superseded, "{name}");
        if superseded {
            assert_eq!(tasks.get(&task.id).unwrap().deliverables.files_changed, ["fix.txt"]);
            assert_eq!(candidate_for_dispatch(&root, &latest).unwrap().unwrap().source_sha, moved);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_merge_candidate_returns_durable_receipt_and_later_notice_cas_f39e() {
    use crate::mcp::tools::service::CasService;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let target = commit_file(repo, ".gitignore", ".cas/\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
    run(repo, &["checkout", "-q", "main"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\nadvisory_only=false\n").unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("merge-owner".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "merge-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let mut task = Task::new("cas-f39e".into(), "Slow merge candidate".into());
    task.origin_project = Some("fixture".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
        branch: "factory/w".into(), assignee: "worker".into(), base_sha: target.clone(),
    });
    core.open_task_store().unwrap().add(&task).unwrap();
    let digest = context_digest(&root, &task).unwrap();
    let key = bound_candidate_key(&task.id, &repo.canonicalize().unwrap(),
        "factory/w", &source, "main", &target, &digest, None).unwrap();
    let directory = root.join("verification-candidates").join(key);
    let held = crate::worktree::target_lock::lock_delivery_target(
        &root, repo, &format!("candidate:{}", directory.display()),
    ).unwrap();
    let service = CasService::new(core.clone(), #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":task.id});
    let worker = core.clone();
    let build_repo = repo.to_path_buf();
    let (done, finished) = tokio::sync::oneshot::channel();
    let future = async move {
        crate::mcp::tools::service::mutation_receipt::run_on_blocking_pool(async move {
            let result = worker.prepare_premerge_verification(&task, &build_repo, "factory/w", "main")
                .map(|_| rmcp::model::CallToolResult::success(vec![]));
            let _ = done.send(());
            result
        }).await.unwrap()
    };
    let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
        std::time::Duration::from_millis(500), std::time::Duration::ZERO, future).await;
    let pending = answer.as_ref().ok().and_then(|answer| answer.structured_content.as_ref())
        .and_then(|data| data["receipt_path"].as_str())
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    // Release the real candidate lock before any assertion, including red.
    drop(held);
    finished.await.unwrap();
    service.tool_work.wait_idle().await;
    let data = answer.expect("slow merge must return a receipt, not UNKNOWN").structured_content.unwrap();
    assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
    assert_eq!(data["state"], "preparing");
    let pending = pending.expect("receipt must exist before candidate preparation finishes");
    assert_eq!(pending["state"], "preparing");
    assert_eq!(pending["receipt_id"], data["receipt_id"]);
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(
        data["receipt_path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(stored["state"], "queued_on_verdict");
    assert_eq!(stored["mutation_outcome"], "NOT_COMMITTED");
    let hold = stored["result"]["error"]["message"].as_str().unwrap();
    assert!(crate::gates::codes_in(hold).contains(&"G-104"));
    let rows = crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap();
    let notices: Vec<serde_json::Value> = rows.iter().map(|row| serde_json::from_str(&row.payload).unwrap()).collect();
    assert!(notices.iter().all(|notice| notice["kind"] != "merge_outcome"),
        "a slow queued merge is woken by its verdict, not by the queueing: {notices:?}");
    assert!(directory.join("candidate.json").exists());
    assert_eq!(run(repo, &["rev-parse", "main"]), target);

    let dispatch = cas_store::get_latest_verification_dispatch(&root, "cas-f39e").unwrap().unwrap();
    let marker = queued_merge_marker(&root, &dispatch.id);
    let claimed = claimed_queued_merge(&root, &dispatch.id);
    let merge_outcomes = || crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap().iter()
        .filter(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()["kind"] == "merge_outcome").count();
    assert!(marker.exists(), "the queued merge was recorded");
    // An automatic approval that begins before the marker exists claims without it, so the
    // continuation the marker then schedules stands down instead of publishing a second outcome.
    std::fs::remove_file(&marker).unwrap();
    let MergeClaim::Won(early) = claim_queued_merge(&root, &dispatch.id, true) else { panic!("an approval with no marker still claims") };
    assert!(!early.queued);
    assert!(record_queued_merge(&root, &dispatch.id), "the merge queues while that approval runs");
    let standing_down = core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved).await.unwrap();
    assert!(standing_down.contains("already being continued"), "{standing_down}");
    assert_eq!(merge_outcomes(), 0, "the continuation that lost published nothing");
    early.settle(true);
    assert!(!marker.exists() && !claimed.exists(), "the one published outcome consumes the queued merge");
    // The other order: the marker is claimed first, and an automatic approval stands down.
    assert!(record_queued_merge(&root, &dispatch.id));
    let MergeClaim::Won(claim) = claim_queued_merge(&root, &dispatch.id, false) else { panic!("the first continuation claims the marker") };
    assert!(claim.queued);
    assert!(matches!(claim_queued_merge(&root, &dispatch.id, true), MergeClaim::Lost), "a racing automatic approval loses");
    let standing_down = core.continue_premerge_after_verdict(&dispatch, VerificationStatus::Approved).await.unwrap();
    assert!(standing_down.contains("already being continued"), "{standing_down}");
    assert_eq!(merge_outcomes(), 0, "the continuation that lost published nothing");
    claim.settle(false);
    assert!(marker.exists() && !claimed.exists(), "an unpublished outcome puts the marker back for a retried verdict");
    let MergeClaim::Won(retry) = claim_queued_merge(&root, &dispatch.id, false) else { panic!("the retried verdict claims it again") };
    retry.settle(true);
    assert!(!marker.exists() && !claimed.exists(), "a published outcome deletes its marker");
    // A review retired before its marker existed is reported once, as the merge queues.
    cas_store::invalidate_verification_dispatch_for_proof_drift(&root, &dispatch.id).unwrap();
    assert!(record_queued_merge(&root, &dispatch.id));
    notify_if_retired(&core, &dispatch.id);
    notify_if_retired(&core, &dispatch.id);
    let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
        "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, 'queued merge was dropped') > 0",
        [&dispatch.id], |row| row.get(0)).unwrap();
    assert_eq!(told, 1, "a review retired before its marker existed still tells the owner once");
    assert!(!marker.exists(), "the reported outcome deletes its marker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_held_on_the_daemon_verdict_is_queued_not_refused_cas_e5de() {
    use crate::mcp::tools::service::CasService;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("merge-owner".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "merge-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let service = CasService::new(core.clone(), #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":"cas-e5de", "allow_trunk":true});
    let mut answers = Vec::new();
    for reason in ["automatic_verifier_scheduled", "manual_verifier_pending"] {
        let hold = async move {
            let mut error = premerge_verification_refusal("task cas-e5de: merge held on verification dispatch vd-queued. Automatic verifier startup is scheduled.");
            error.data = Some(serde_json::json!({"reason":reason, "dispatch_id":"vd-queued"}));
            Err::<rmcp::model::CallToolResult, McpError>(error)
        };
        let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
            std::time::Duration::from_secs(5), std::time::Duration::ZERO, hold).await
            .expect("a queued merge answers with a receipt, not a G-104 refusal");
        service.tool_work.wait_idle().await;
        let text = &answer.content[0].as_text().unwrap().text;
        assert_eq!(text.contains("No automatic verifier is reviewing"), reason == "manual_verifier_pending", "{text}");
        answers.push(answer.structured_content.unwrap());
    }
    for data in &answers {
        assert_eq!(data["state"], "queued_on_verdict", "{data}");
        assert_eq!(data["mutation_outcome"], "NOT_COMMITTED");
        assert_eq!(data["dispatch_id"], "vd-queued");
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(
            data["receipt_path"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(stored["state"], "queued_on_verdict");
    }
    assert!(queued_merge_marker(&root, "vd-queued").exists(), "the queued request is recorded so an approval lands it");
    assert!(held_allows_trunk(&root, "cas-e5de"));
    let rows = crate::store::open_supervisor_queue_store(&root).unwrap().poll("merge-owner", 10).unwrap();
    assert!(rows.iter().all(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()["kind"] != "merge_outcome"),
        "the verdict, not the queueing, wakes the owner: {rows:?}");
    for allow_trunk in [false, true] {
        let arguments = serde_json::json!({"action":"worktree_merge", "id":"factory/w", "task_id":"cas-e5de", "allow_trunk":allow_trunk});
        let preparing = async {
            let mut error = premerge_verification_refusal("task cas-e5de: candidate preparation continues in the background; merge held");
            error.data = Some(serde_json::json!({"reason":"candidate_preparation_pending"}));
            Err::<rmcp::model::CallToolResult, McpError>(error)
        };
        let pending = service.call_with_deadline_and_grace("factory", arguments.as_object(),
            std::time::Duration::from_secs(5), std::time::Duration::ZERO, preparing).await
            .expect("background preparation answers pending, not a G-104 refusal").structured_content.unwrap();
        assert_eq!((&pending["state"], &pending["mutation_outcome"]), (&"pending".into(), &"NOT_COMMITTED".into()), "{pending}");
        service.tool_work.wait_idle().await;
        assert_eq!(held_allows_trunk(&root, "cas-e5de"), allow_trunk, "a hold before any dispatch exists keeps the latest call's allow_trunk");
    }
}

#[test]
fn worktree_merge_parallel_journey_families_cas_ded57() {
    use crate::worktree::{WorktreeConfig, WorktreeError, WorktreeManager};
    use crate::worktree::git::GitError;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    commit_file(repo, ".gitignore", ".cas/\n", "fixture state");
    let config = WorktreeConfig {
        auto_merge: true,
        base_path: repo.join(".cas/worker-fixtures").display().to_string(),
        ..Default::default()
    };
    let mut manager = WorktreeManager::new(repo, config).unwrap();
    let path = "docs/qa/journeys.yaml";
    std::fs::create_dir_all(repo.join("docs/qa")).unwrap();
    commit_file(repo, ".gitattributes", "docs/qa/journeys.yaml merge=cas-journeys\n", "attributes");
    let base = concat!(
        "version: 1\nupdated: '2026-11-07'\nenforce: enforce\n",
        "bug_families:\n  existing:\n    title: Existing case\n    tasks: [cas-base]\n",
        "invariants:\n  BASE:\n    statement: Existing invariant\n    check: Read it back\n",
        "journeys:\n- id: BASE\n  status: dark\n  status_reason: Fixture\n",
    );
    commit_file(repo, path, base, "registry");
    let target = manager.create_epic_branch("Journey Merge").unwrap();
    manager.git().checkout(&target).unwrap();
    // Every worker forks the same tip, before either has landed.
    let mut lanes = Vec::new();
    let add_entries = |key: &str| base
        .replace("bug_families:\n", &format!("bug_families:\n  {key}:\n    title: Case {key}\n    tasks: [cas-{key}]\n    invariants: [{key}]\n    journeys: [{key}]\n"))
        .replace("invariants:\n  BASE:", &format!("invariants:\n  {key}:\n    statement: Invariant {key}\n    check: Read it back\n  BASE:"))
        .replace("journeys:\n- id: BASE", &format!("journeys:\n- id: {key}\n  status: dark\n  status_reason: Fixture\n  invariants: [{key}]\n- id: BASE"));
    for (name, date, body) in [
        ("one", "2026-11-08", add_entries("one")),
        ("two", "2026-11-09", add_entries("two")),
        ("same-a", "2026-11-08", base.replace("cas-base", "cas-a").replace("enforce: enforce", "enforce: warn")),
        ("same-b", "2026-11-09", base.replace("cas-base", "cas-b")),
        ("policy", "2026-11-09", base.replace("enforce: enforce", "enforce: off")),
    ] {
        let lane = manager.create_for_worker(name).unwrap();
        commit_file(&lane.path, path, &body.replace("2026-11-07", date), name);
        lanes.push(lane);
    }
    // A non-queued delivery builds its candidate before manager preflight.
    let preview = |left: &str, right: &str| git(repo, &["merge-tree", "--write-tree", left, right])
        .expect("disjoint registry entries merge during candidate preparation");
    assert_eq!(preview(&lanes[0].branch, &lanes[1].branch), preview(&lanes[1].branch, &lanes[0].branch));
    for lane in &mut lanes[..2] {
        // Independently prove manager preflight reinstalls the driver,
        // rather than inheriting the candidate preparation's config.
        run(repo, &["config", "--remove-section", "merge.cas-journeys"]);
        manager.merge_and_cleanup(lane, false, false).expect("disjoint families merge");
    }
    // Load through the actual registry loader, rather than just looking for text.
    let registry = crate::qa_registry::load(&repo.join(path)).unwrap();
    assert_eq!(registry.updated.as_deref(), Some("2026-11-09"));
    assert_eq!(registry.bug_families.len(), 3);
    for key in ["one", "two", "existing"] {
        assert!(registry.bug_families.contains_key(key));
    }
    for key in ["one", "two", "BASE"] {
        assert!(registry.invariants.contains_key(key));
        assert!(registry.journeys.iter().any(|journey| journey.id == key));
    }
    let report = crate::qa_registry::check(repo, &repo.join(path)).unwrap();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    manager.merge_and_cleanup(&mut lanes[2], false, false).unwrap();
    let before = manager.git().ref_sha(&target).unwrap();
    for lane in &mut lanes[3..] {
        let error = manager.merge_and_cleanup(lane, false, false).unwrap_err();
        assert!(matches!(error, WorktreeError::Git(GitError::MergeConflictPaths(ref paths))
            if paths == &[path.to_string()]), "{error:?}");
        assert_eq!(manager.git().ref_sha(&target).unwrap(), before);
        assert!(!manager.git().merge_in_progress());
    }
}

#[cfg(unix)]
#[test]
fn agy_verifier_fallback_and_own_delivery_failover_cas_3c8b() {
    use std::os::unix::fs::PermissionsExt;

    let child = std::env::var_os("CAS_TEST_AGY_CHILD").is_some();
    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude_home = env.home().join(".claude-review");
    let codex_home = env.home().join(".codex-review");
    std::fs::create_dir_all(&claude_home).unwrap();
    std::fs::create_dir_all(codex_home.join("sessions")).unwrap();
    std::fs::write(codex_home.join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    let reset = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
    std::fs::write(
        claude_home.join(".cas-claude-usage.json"),
        serde_json::json!({"identity": null, "observed_at": chrono::Utc::now(), "windows": [
            {"name": "5h", "used_percent": 10.0, "reset_at": reset, "spend_dollars": null},
            {"name": "weekly", "used_percent": 20.0, "reset_at": reset, "spend_dollars": null},
        ]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        bin.join("claude"),
        r#"#!/bin/sh
[ "$1" = --version ] && { echo '9.9.9 (Claude Code)'; exit 0; }
if [ "$1" = -p ]; then
    printf 'claude\n' >> "$CAS_TEST_AGY_LOG"
    if [ "$CAS_TEST_CLAUDE_MODE" = approve ]; then
        echo '{"status":"approved","summary":"Claude fallback verdict","confidence":0.9,"files_reviewed":"automatic.rs","issues":"[]"}'
        exit 0
    fi
    echo "You've hit your weekly limit"
    exit 1
fi
echo '{"loggedIn":true}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        bin.join("codex"),
        r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.174.0'; exit 0; }
if [ "$1" = login ]; then
    echo 'Logged in using ChatGPT'
    exit 0
fi
printf 'codex\n' >> "$CAS_TEST_AGY_LOG"
echo 'ERROR: Your workspace is out of credits. Add credits to continue.' >&2
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(bin.join("codex"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("bwrap"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(bin.join("bwrap"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let agy_bin = bin.join("agy");
    std::fs::write(
        &agy_bin,
        r#"#!/bin/sh
printf 'agy\n' >> "$CAS_TEST_AGY_LOG"
[ "$CAS_INTERNAL_LLM" = 1 ] && [ -z "$AGY_LLM_GATEWAY_URL$AGY_LLM_GATEWAY_API_KEY$AGY_LLM_GATEWAY_MODELS" ] || {
    echo 'gateway env leaked' >&2
    exit 2
}
has_model=0; has_sandbox=0; has_disable=0; has_add_dir=0; has_prompt=0
prev=""
for arg in "$@"; do
    case "$arg" in
        --effort|--effort=*) echo "forbidden --effort" >&2; exit 2 ;;
        --sandbox) has_sandbox=1 ;;
        --disable-slash-commands) has_disable=1 ;;
        -p=) echo "empty -p" >&2; exit 2 ;;
        -p=*) has_prompt=1 ;;
    esac
    [ "$prev" = --model ] && [ "$arg" = STOCK_AGY ] && has_model=1
    [ "$prev" = --add-dir ] && [ -n "$arg" ] && has_add_dir=1
    prev="$arg"
done
[ "$has_model$has_sandbox$has_disable$has_add_dir$has_prompt" = 11111 ] || {
    printf 'unexpected agy args: %s\n' "$*" >&2
    exit 2
}
if [ "$CAS_TEST_AGY_MODE" = quota ]; then
    echo '{"event":"result","result":{"conversation_id":"c1","status":"ERROR","response":"","error":"RESOURCE_EXHAUSTED: weekly limit reached"}}'
    exit 1
fi
if [ "$CAS_TEST_AGY_MODE" = auth ]; then
    echo 'Error: Please sign in to Antigravity' >&2
    exit 1
fi
printf '%s\n' '{"event":"init","conversation_id":"c1","init":{"model":"STOCK_AGY"}}'
printf '%s\n' '{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE"}}'
printf '%s\n' '{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Reviewed.\n```json\n{\"status\":\"approved\",\"summary\":\"Agy verdict recorded\",\"confidence\":0.95,\"files_reviewed\":\"automatic.rs\",\"issues\":\"[]\"}\n```\n"}}'
"#.replace("STOCK_AGY", cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Agy).unwrap().model.as_str()),
    )
    .unwrap();
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    if !child {
        let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::agy_verifier_fallback_and_own_delivery_failover_cas_3c8b"), "--nocapture"])
            .env("PATH", path)
            .env("CAS_TEST_AGY_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    env.set("CAS_TEST_HUB_PATH", &bin);
    env.set("AGY_LLM_GATEWAY_URL", "http://127.0.0.1:8317");
    env.set("AGY_LLM_GATEWAY_API_KEY", "test-key");
    env.set("AGY_LLM_GATEWAY_MODELS", "gemini-3-flash");
    let log = env.home().join("verifier-log");
    env.set("CAS_TEST_AGY_LOG", &log);

    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    let mut agy_worker = cas_types::Agent::new_with_role("agy-worker".into(), "agy-worker".into(), cas_types::AgentRole::Worker);
    agy_worker.metadata.insert("worker_cli".into(), "agy".into());
    let agents = core.open_agent_store().unwrap();
    agents.register(&owner).unwrap();
    agents.register(&agy_worker).unwrap();

    let make_dispatch = |id: &str, assignee: Option<&str>| {
        let mut task = Task::new(id.into(), id.into());
        task.assignee = assignee.map(str::to_string);
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            &owner.id,
            &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        (task, dispatch)
    };

    let (task_fallback, dispatch_fallback) = make_dispatch("cas-3c8b-fallback", None);
    std::fs::write(&log, "").unwrap();
    env.set("CAS_TEST_CLAUDE_MODE", "exhausted");
    env.set("CAS_TEST_AGY_MODE", "approve");
    automatic::launch_local(&core, &task_fallback, &dispatch_fallback).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(), ["claude", "codex", "agy"]);
    let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_fallback.id)
        .unwrap()
        .unwrap_or_else(|| {
            panic!(
                "missing agy fallback verdict; notices={:?}",
                crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap()
            )
        });
    assert_eq!(verdict.status, VerificationStatus::Approved);
    assert_eq!(verdict.provenance, VerificationProvenance::TaskVerifier);
    assert_eq!(verdict.summary, "Agy verdict recorded [EXTERNAL REVIEWER: agy]");
    let trust: serde_json::Value = serde_json::from_slice(
        &std::fs::read(env.home().join(".gemini/antigravity-cli/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(trust["trustedWorkspaces"].as_array().unwrap().iter().any(|p| p.as_str() == Some(dir.path().to_string_lossy().as_ref())));

    let (task_all_spent, dispatch_all_spent) = make_dispatch("cas-3c8b-spent", None);
    std::fs::write(&log, "").unwrap();
    env.set("CAS_TEST_AGY_MODE", "quota");
    automatic::launch_local(&core, &task_all_spent, &dispatch_all_spent).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(), ["agy"]);
    let spent_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_all_spent.id).unwrap().unwrap();
    assert_eq!(spent_verdict.status, VerificationStatus::SupervisorCall);
    assert!(waiting_on_exhausted_accounts(&spent_verdict));

    let _ = std::fs::remove_file(env.home().join(".gemini/antigravity-cli").join(crate::account_selection::EXHAUSTION_MARKER));
    let _ = std::fs::remove_file(claude_home.join(crate::account_selection::EXHAUSTION_MARKER));
    let (task_agy_auth, dispatch_agy_auth) = make_dispatch("cas-3c8b-agy-auth", Some(&agy_worker.name));
    std::fs::write(&log, "").unwrap();
    env.set("CAS_TEST_AGY_MODE", "auth");
    env.set("CAS_TEST_CLAUDE_MODE", "approve");
    automatic::launch_local(&core, &task_agy_auth, &dispatch_agy_auth).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(), ["agy", "claude"]);
    let fallback_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_agy_auth.id).unwrap().unwrap();
    assert_eq!(fallback_verdict.status, VerificationStatus::Approved);
    assert_eq!(fallback_verdict.summary, "Claude fallback verdict [EXTERNAL REVIEWER: claude]");

    // Direct Codex is still spent and Claude is healthy.
    let config = root.join("config.toml");
    let original = std::fs::read_to_string(&config).unwrap_or_default();
    std::fs::write(&config, "[factory]\nstrict_cli = true\n[llm.reviewer]\nharness = \"codex\"\n").unwrap();
    let (task, dispatch) = make_dispatch("cas-strict-direct", None);
    std::fs::write(&log, "").unwrap();
    automatic::launch_local(&core, &task, &dispatch).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state, cas_types::VerificationDispatchState::Pending);

    let local_review = |id, reviewer: &str| {
        std::fs::write(&config, format!(r#"
[llm]
local_only = true
[llm.local]
harnesses = ["opencode"]
models = ["local/review"]
[llm.reviewer]
{reviewer}
"#)).unwrap();
        let (task, dispatch) = make_dispatch(id, None);
        automatic::launch_local(&core, &task, &dispatch).unwrap().unwrap().join().unwrap();
        cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap()
    };
    let refused = local_review("cas-local-direct", r#"harness = "claude""#);
    assert_eq!(refused.status, VerificationStatus::SupervisorCall);
    assert!(refused.summary.contains("supervisor_direct") && refused.summary.contains("llm.reviewer.harness"), "{refused:?}");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_string();
    let models = std::thread::spawn(move || {
        let request = server.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(request.url(), "/v1/models");
        request.respond(tiny_http::Response::from_string(r#"{"data":[{"id":"review"}]}"#)).unwrap();
    });
    let opencode = bin.join("opencode");
    std::fs::write(&opencode, r#"#!/bin/sh
case "$*" in
    *--cassy-flag-check*) echo 'Unrecognized flag: --cassy-flag-check' >&2; exit 1 ;;
    debug*) echo '[{"info":{"providers":{"local":{"settings":{"baseURL":"http://ADDRESS/v1"},"models":{"review":{}}}}}}]' ;;
    models*) echo local/review ;;
    'run --standalone --agent reviewer --model local/review')
        read -r line || exit 2
        echo opencode >> "$CAS_TEST_AGY_LOG"
        echo '{"status":"approved","summary":"Local verdict","confidence":0.9,"files_reviewed":"automatic.rs","issues":"[]"}' ;;
    *) exit 3 ;;
esac
"#.replace("ADDRESS", &address)).unwrap();
    std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set("PATH", std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap());
    let allowed = local_review("cas-local-review", "harness = \"opencode\"\nmodel = \"local/review\"");
    assert_eq!(allowed.summary, "Local verdict", "{allowed:?}");
    assert_eq!(allowed.status, VerificationStatus::Approved);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "opencode\n");
    models.join().unwrap();
    std::fs::write(&config, original).unwrap();

    std::fs::remove_file(&agy_bin).unwrap();
    crate::account_selection::mark_exhausted(&claude_home, chrono::Utc::now()).unwrap();
    let (task_missing_agy, dispatch_missing_agy) = make_dispatch("cas-3c8b-missing-agy", Some(&agy_worker.name));
    std::fs::write(&log, "").unwrap();
    automatic::launch_local(&core, &task_missing_agy, &dispatch_missing_agy).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    let missing_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_missing_agy.id).unwrap().unwrap();
    assert_eq!(missing_verdict.status, VerificationStatus::SupervisorCall);
    assert!(waiting_on_exhausted_accounts(&missing_verdict));
}

#[cfg(unix)]
#[test]
fn gateway_enabled_verifier_routes_all_harnesses_and_fails_closed_cas_3c8b() {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    let child = std::env::var_os("CAS_TEST_GW_CHILD").is_some();
    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let secret = "gw-verifier-secret-3c8b";
    let key_file = env.home().join("gateway.key");
    std::fs::write(&key_file, format!("{secret}\n")).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let stale_claude = env.home().join(".claude-stale");
    std::fs::create_dir_all(&stale_claude).unwrap();
    std::fs::write(stale_claude.join(".cas-flags.json"), r#"{"stale_login":true}"#).unwrap();

    std::fs::write(
        bin.join("claude"),
        r#"#!/bin/sh
[ "$1" = --version ] && { echo '9.9.9 (Claude Code)'; exit 0; }
[ "$1" = auth ] && { echo '{"loggedIn":false}'; exit 1; }
printf 'claude\n' >> "$CAS_TEST_GW_LOG"
[ "$ANTHROPIC_BASE_URL" = "$CAS_TEST_GW_ENDPOINT" ] && [ "$ANTHROPIC_AUTH_TOKEN" = "$CAS_TEST_GW_SECRET" ] && [ -z "$ANTHROPIC_API_KEY" ] || {
    echo 'missing claude gateway env' >&2
    exit 2
}
case "$CLAUDE_CONFIG_DIR" in
    *"/claude-home") ;;
    *) echo "non-neutral CLAUDE_CONFIG_DIR=$CLAUDE_CONFIG_DIR" >&2; exit 2 ;;
esac
echo '{"status":"approved","summary":"Gateway Claude verdict","confidence":0.95,"files_reviewed":"automatic.rs","issues":"[]"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        bin.join("codex"),
        r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.174.0'; exit 0; }
[ "$1" = login ] && { echo 'Not logged in' >&2; exit 1; }
printf 'codex\n' >> "$CAS_TEST_GW_LOG"
[ "$CAS_TEST_GW_REFUSE" = 1 ] && { echo 'usage_limit_reached' >&2; exit 1; }
[ "$CAS_GATEWAY_API_KEY" = "$CAS_TEST_GW_SECRET" ] && [ -z "$OPENAI_API_KEY$CODEX_API_KEY$CODEX_ACCESS_TOKEN" ] || {
    echo 'missing codex gateway env' >&2
    exit 2
}
case "$CODEX_HOME" in
    *"/codex-home") ;;
    *) echo "non-neutral CODEX_HOME=$CODEX_HOME" >&2; exit 2 ;;
esac
has_provider=0; has_provider_table=0; last=""
for arg in "$@"; do
    [ "$arg" = 'model_provider="cas_gateway"' ] && has_provider=1
    case "$arg" in
        model_providers.cas_gateway=*) has_provider_table=1 ;;
    esac
    last="$arg"
done
[ "$has_provider$has_provider_table" = 11 ] && [ "$last" = - ] || {
    printf 'unexpected codex gateway args: %s\n' "$*" >&2
    exit 2
}
echo '{"status":"approved","summary":"Gateway Codex verdict","confidence":0.95,"files_reviewed":"automatic.rs","issues":"[]"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(bin.join("codex"), std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        bin.join("agy"),
        r#"#!/bin/sh
printf 'agy\n' >> "$CAS_TEST_GW_LOG"
[ "$AGY_LLM_GATEWAY_URL" = "$CAS_TEST_GW_ENDPOINT" ] && [ "$AGY_LLM_GATEWAY_API_KEY" = "$CAS_TEST_GW_SECRET" ] || {
    echo 'missing agy gateway env' >&2
    exit 2
}
case "$AGY_LLM_GATEWAY_MODELS" in
    *STOCK_AGY*) ;;
    *) echo "missing model in AGY_LLM_GATEWAY_MODELS=$AGY_LLM_GATEWAY_MODELS" >&2; exit 2 ;;
esac
for arg in "$@"; do
    case "$arg" in
        --effort|--effort=*) echo "forbidden --effort" >&2; exit 2 ;;
    esac
done
printf '%s\n' '{"event":"result","result":{"conversation_id":"gw1","status":"SUCCESS","response":"{\"status\":\"approved\",\"summary\":\"Gateway Agy verdict\",\"confidence\":0.95,\"files_reviewed\":\"automatic.rs\",\"issues\":\"[]\"}\n"}}'
"#.replace("STOCK_AGY", cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Agy).unwrap().model.as_str()),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("agy"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("bwrap"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(bin.join("bwrap"), std::fs::Permissions::from_mode(0o755)).unwrap();

    if !child {
        let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::gateway_enabled_verifier_routes_all_harnesses_and_fails_closed_cas_3c8b"), "--nocapture"])
            .env("PATH", path)
            .env("CAS_TEST_GW_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let expected_auth = format!("Authorization: Bearer {secret}");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop.clone();
    let quota = env.home().join("quota.json");
    let dashboard = quota.clone();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let served = [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Agy]
            .map(|cli| serde_json::json!({"id": cas_factory::reviewer_recipe_for_cli(cli).unwrap().model}));
        let body = serde_json::json!({"data": served}).to_string();
        while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.contains("/v0/management/") {
                        std::fs::read_to_string(&dashboard).unwrap()
                    } else {
                        body.clone()
                    };
                    let resp = if req.contains(&expected_auth) {
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    } else {
                        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
                    };
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    env.set("CAS_TEST_HUB_PATH", &bin);
    env.set("CAS_TEST_GW_ENDPOINT", &endpoint);
    env.set("CAS_TEST_GW_SECRET", secret);
    let log = env.home().join("gw-verifier-log");
    env.set("CAS_TEST_GW_LOG", &log);

    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!("[factory.gateway]\nenabled = true\nendpoint = {endpoint:?}\nkey_file = {:?}\n", key_file.display().to_string()),
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    let mut codex_worker = cas_types::Agent::new_with_role("gw-codex".into(), "gw-codex".into(), cas_types::AgentRole::Worker);
    codex_worker.metadata.insert("worker_cli".into(), "codex".into());
    let mut agy_worker = cas_types::Agent::new_with_role("gw-agy".into(), "gw-agy".into(), cas_types::AgentRole::Worker);
    agy_worker.metadata.insert("worker_cli".into(), "agy".into());
    let agents = core.open_agent_store().unwrap();
    agents.register(&owner).unwrap();
    agents.register(&codex_worker).unwrap();
    agents.register(&agy_worker).unwrap();

    let make_dispatch = |id: &str, assignee: Option<&str>| {
        let mut task = Task::new(id.into(), id.into());
        task.assignee = assignee.map(str::to_string);
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            &owner.id,
            &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        (task, dispatch)
    };

    for (id, assignee, expected_cli, expected_summary) in [
        ("cas-3c8b-gw-claude", None, "claude", "Gateway Claude verdict"),
        ("cas-3c8b-gw-codex", Some(codex_worker.name.as_str()), "codex", "Gateway Codex verdict"),
        ("cas-3c8b-gw-agy", Some(agy_worker.name.as_str()), "agy", "Gateway Agy verdict"),
    ] {
        let (task, dispatch) = make_dispatch(id, assignee);
        std::fs::write(&log, "").unwrap();
        automatic::launch_local(&core, &task, &dispatch).unwrap().unwrap().join().unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(), [expected_cli], "{id}");
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id)
            .unwrap()
            .unwrap_or_else(|| {
                panic!(
                    "{id}: missing gateway verdict; notices={:?}",
                    crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap()
                )
            });
        assert_eq!(verdict.status, VerificationStatus::Approved, "{id}");
        assert_eq!(verdict.provenance, VerificationProvenance::TaskVerifier, "{id}");
        assert_eq!(verdict.summary, format!("{expected_summary} [EXTERNAL REVIEWER: {expected_cli}]"), "{id}");
        assert!(!waiting_on_exhausted_accounts(&verdict), "{id}");
    }

    std::fs::write(
        root.join("config.toml"),
        format!("[factory.gateway]\nenabled = false\nendpoint = {endpoint:?}\nkey_file = {:?}\n", key_file.display().to_string()),
    )
    .unwrap();
    env.set(cas_mux::gateway::ROUTE_ENV, "gateway");
    let (pinned_task, pinned_dispatch) = make_dispatch("cas-3c8b-gw-pinned", None);
    std::fs::write(&log, "").unwrap();
    automatic::launch_local(&core, &pinned_task, &pinned_dispatch).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(), ["claude"]);
    assert_eq!(
        cas_store::get_verification_for_dispatch(&root, &pinned_dispatch.id).unwrap().unwrap().status,
        VerificationStatus::Approved
    );
    env.remove(cas_mux::gateway::ROUTE_ENV);

    // A single factory re-reads the reviewer settings on every dispatch.
    let observed = chrono::Utc::now();
    let reset = (observed + chrono::Duration::hours(2)).timestamp().to_string();
    let claude = serde_json::json!({"provider":"claude", "email":"c@example.com", "quota":{"observed_at":observed, "signals":{
        "Anthropic-Ratelimit-Unified-7d-Utilization":"0.10", "Anthropic-Ratelimit-Unified-7d-Reset":reset
    }}});
    let codex = |used: &str| serde_json::json!({"provider":"codex", "email":"x@example.com", "id_token":{"plan_type":"pro"},
        "quota":{"observed_at":observed, "signals":{
            "X-Codex-Primary-Window-Minutes":"300", "X-Codex-Primary-Used-Percent":used, "X-Codex-Primary-Reset-At":reset
        }}});
    for (case, settings, used, launches, cause) in [
        ("quota-first", "", Some("60"), "claude\n", None),
        ("available", "strict", Some("60"), "codex\n", None),
        ("absent", "strict", None, "", Some("no account on hub")),
        ("spent", "strict", Some("100"), "", Some("100%")),
        ("refused", "strict", Some("60"), "codex\n", Some("usage limit exhausted")),
        ("fallback", "prefer", Some("60"), "codex\nclaude\n", None),
    ] {
        let mut files = vec![claude.clone()];
        files.extend(used.map(codex));
        std::fs::write(&quota, serde_json::json!({"files":files}).to_string()).unwrap();
        let reviewer = if settings.is_empty() { "" } else { "[llm.reviewer]\nharness = \"codex\"\n" };
        std::fs::write(root.join("config.toml"), format!(
            "{reviewer}[factory]\nstrict_cli = {}\n[factory.gateway]\nenabled = true\nendpoint = {endpoint:?}\nkey_file = {key_file:?}\ndashboard = {endpoint:?}\ndashboard_key_file = {key_file:?}\n",
            settings == "strict"
        )).unwrap();
        env.set("CAS_TEST_GW_REFUSE", if matches!(case, "refused" | "fallback") { "1" } else { "0" });
        let (task, dispatch) = make_dispatch(&format!("cas-gw-{case}"), Some(&codex_worker.name));
        std::fs::write(&log, "").unwrap();
        automatic::launch_local(&core, &task, &dispatch).unwrap().unwrap().join().unwrap();
        let actual = std::fs::read_to_string(&log).unwrap();
        assert_eq!(actual, launches, "{case}");
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
        if let Some(cause) = cause {
            assert!(verdict.is_none(), "{case}");
            let live = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            assert_eq!(live.state, cas_types::VerificationDispatchState::Pending, "{case}");
            assert!(live.verifier_agent_id.is_none());
            let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
            assert!(notices.iter().any(|n| n.prompt.contains(&dispatch.id) && n.prompt.contains(cause)), "{case}: {notices:?}");
        } else {
            assert_eq!(verdict.unwrap().status, VerificationStatus::Approved, "{case}");
        }
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    server.join().unwrap();

    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_endpoint = format!("http://{}", closed_listener.local_addr().unwrap());
    drop(closed_listener);
    std::fs::write(
        root.join("config.toml"),
        format!("[factory.gateway]\nenabled = true\nendpoint = {dead_endpoint:?}\nkey_file = {:?}\n", key_file.display().to_string()),
    )
    .unwrap();
    let (dead_task, dead_dispatch) = make_dispatch("cas-3c8b-gw-dead", None);
    std::fs::write(&log, "").unwrap();
    automatic::launch_local(&core, &dead_task, &dead_dispatch).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "", "unreachable gateway must not fall back to direct");
    assert!(cas_store::get_verification_for_dispatch(&root, &dead_dispatch.id).unwrap().is_none());
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    let notice = prompts
        .iter()
        .find(|row| row.prompt.contains(&dead_dispatch.id))
        .expect("fail-closed gateway notice");
    assert!(notice.prompt.contains("verifier_gateway_unavailable"), "{notice:?}");
    assert!(!notice.prompt.contains(&dead_endpoint) && !notice.prompt.contains(secret), "{notice:?}");
}

#[tokio::test]
async fn superseded_approved_dispatch_retires_without_merging_on_anchor_advance_cas_6eb5() {
    use crate::factory_ci_retry::{Retry, arm, is_armed, retry_pending};
    for mode in ["ci_retry", "automatic_approved_under_lock", "preserves_tip_b_retry"] {
        let session = "cas-6eb5-factory";
        let ApprovedTrainDelivery {
            _env,
            dir,
            root,
            core,
            mut task,
            source: tip_a,
            dispatch,
            ..
        } = approved_train_delivery_for("main", Some(session), |_| None);
        let repo = dir.path();
        let lane = root.join("worktrees/worker");
        // Advance main and merge it into the worker branch (Dec 16 replay:
        // tip B is a merge of main onto tip A).
        commit_file(repo, "upstream.txt", "main advanced\n", "advance main");
        let main_before = run(repo, &["rev-parse", "main"]);
        let tip_a_retry = Retry {
            task: task.id.clone(),
            worktree: "factory/worker".into(),
            branch: "factory/worker".into(),
            sha: tip_a.clone(),
            ci_sha: tip_a.clone(),
            target: "main".into(),
            repo: repo.to_path_buf(),
            supervisor: dispatch.owner_agent_id.clone(),
            session: session.into(),
            force: false,
            allow_trunk: true,
            cleanup: Some(false),
            armed_at: Some(chrono::Utc::now()),
            delivery: None, ci_rerun: Vec::new(),
            fast_lane: false,
            gate_hold: None,
            unparked: None,
        };
        arm(&root, &tip_a_retry).unwrap();
        assert!(is_armed(&root, &task.id), "{mode}: CI-retry must be armed at tip A");
        assert!(record_queued_merge(&root, &dispatch.id), "{mode}");

        run(&lane, &["merge", "-q", "--no-ff", "main", "-m", "merge main into worker"]);
        let tip_b = run(&lane, &["rev-parse", "HEAD"]);
        assert_ne!(tip_b, tip_a, "{mode}: tip B must advance past tip A");
        task.deliverables.retain_factory_branch_anchor_as_history();
        task.deliverables.factory_branch_anchor = Some(tip_b.clone());
        core.open_task_store().unwrap().update(&task).unwrap();

        if mode == "preserves_tip_b_retry" {
            let tip_b_retry = Retry {
                sha: tip_b.clone(),
                ci_sha: tip_b.clone(),
                ..tip_a_retry.clone()
            };
            arm(&root, &tip_b_retry).unwrap();
        }

        let _lock = (mode == "automatic_approved_under_lock").then(|| {
            let key = crate::worktree::GitOperations::new(repo.to_path_buf())
                .canonical_repo_key()
                .unwrap();
            crate::worktree::target_lock::try_lock_delivery_target(
                &root,
                &key,
                &format!("delivery:{}", task.id),
            )
            .unwrap()
            .expect("test holds delivery lock")
        });

        match mode {
            "ci_retry" => {
                retry_pending(&root, session).await.unwrap();
                // Replay proves idempotency and no second notice.
                retry_pending(&root, session).await.unwrap();
            }
            "automatic_approved_under_lock" | "preserves_tip_b_retry" => {
                let outcome = automatic::approved(&core, &dispatch).await.unwrap();
                assert!(outcome.contains(&dispatch.id), "{mode}: {outcome}");
                assert!(outcome.contains(&tip_a), "{mode}: {outcome}");
                assert!(outcome.contains(&tip_b), "{mode}: {outcome}");
                assert!(!outcome.contains("The approval stands"), "{mode}: {outcome}");
                assert!(!outcome.contains("MERGE IN PROGRESS"), "{mode}: {outcome}");
            }
            _ => unreachable!(),
        }

        assert_eq!(
            run(repo, &["rev-parse", "main"]),
            main_before,
            "{mode}: no merge may be attempted for superseded tip A"
        );
        assert_eq!(
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            cas_types::VerificationDispatchState::Invalidated,
            "{mode}: stale approved dispatch must be retired"
        );
        assert!(
            !queued_merge_marker(&root, &dispatch.id).exists(),
            "{mode}: stale queued merge marker must be retired"
        );
        if mode == "preserves_tip_b_retry" {
            assert!(
                is_armed(&root, &task.id),
                "{mode}: retiring tip A must not delete a fresh CI-retry armed for tip B"
            );
            let saved: Retry = serde_json::from_slice(
                &std::fs::read(
                    root.join(cas_store::MERGE_CI_RETRY_DIR)
                        .join(format!("{}.json", task.id)),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(saved.sha, tip_b, "{mode}: tip B retry must remain intact");
        } else {
            assert!(
                !is_armed(&root, &task.id),
                "{mode}: stale CI-retry for tip A must be retired"
            );
        }

        let notices: Vec<serde_json::Value> = crate::store::open_supervisor_queue_store(&root)
            .unwrap()
            .poll(&dispatch.owner_agent_id, 20)
            .unwrap()
            .into_iter()
            .filter_map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).ok())
            .filter(|payload| payload["kind"] == "merge_outcome")
            .collect();
        assert_eq!(notices.len(), 1, "{mode}: one structured merge_outcome notice: {notices:?}");
        assert_eq!(notices[0]["context"]["dispatch_id"], dispatch.id, "{mode}: {:?}", notices[0]);
        assert_eq!(notices[0]["context"]["superseded_tip"], tip_a, "{mode}: {:?}", notices[0]);
        assert_eq!(notices[0]["context"]["current_anchor"], tip_b, "{mode}: {:?}", notices[0]);
        assert_eq!(notices[0]["context"]["retired"], true, "{mode}: {:?}", notices[0]);
        assert!(notices[0]["context"]["refusal"].is_null(), "{mode}: {:?}", notices[0]);

        let prompts: Vec<String> = crate::store::open_prompt_queue_store(&root)
            .unwrap()
            .peek_all(20)
            .unwrap()
            .into_iter()
            .filter(|row| row.summary.as_deref() == Some("merge_outcome"))
            .map(|row| row.prompt)
            .collect();
        assert_eq!(prompts.len(), 1, "{mode}: exactly one merge_outcome notice: {prompts:?}");
        let notice = &prompts[0];
        assert!(notice.contains(&dispatch.id), "{mode}: {notice}");
        assert!(notice.contains(&tip_a), "{mode}: notice must name superseded tip A: {notice}");
        assert!(notice.contains(&tip_b), "{mode}: notice must name current anchor tip B: {notice}");
        assert!(notice.contains("superseded tip"), "{mode}: {notice}");
        assert!(!notice.contains("The approval stands"), "{mode}: {notice}");
        assert!(!notice.contains("MERGE IN PROGRESS"), "{mode}: {notice}");
    }
}
