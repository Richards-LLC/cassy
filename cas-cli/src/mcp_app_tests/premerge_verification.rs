//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/tests.rs` that need the `cas` application.

use std::path::{Path, PathBuf};

use cas_types::{
    RepositoryProofBoundary, Task, Verification, VerificationDispatch, VerificationProvenance,
    VerificationStatus,
};
use rmcp::ErrorData as McpError;

use crate::bounded_process::Command;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::{repository_proof, review_tier};
use crate::mcp::tools::core::workflow::premerge_verification::{
    Candidate, CandidatePreparation, MergeClaim, TargetAdvance, approved_queued_dispatch, automatic,
    bound_candidate_key, bounded_candidate_preparation, candidate_for_dispatch,
    candidate_preparation_notice, candidate_preparations, carryover, claim_queued_merge,
    claimed_queued_merge, context_digest, cycle, git, held_allows_trunk,
    inherited_supervisor_call_for_candidate, notify_if_retired, original_candidate_for_dispatch,
    premerge_verification_refusal, premerge_verification_refusal as fail, queued_merge_marker,
    record_queued_merge, refresh_review_target, review_scope, review_target,
};
use crate::test_env_guard::TestEnvGuard;

fn inheritance_candidate(task_id: &str, source: &str, target: &str) -> Candidate {
    let repository = PathBuf::from("/repo");
    let proof = RepositoryProofBoundary {
        peer_premerge: None,
        repository_root: repository.display().to_string(),
        worktree_root: "/repo/candidate".into(),
        head_commit: "candidate-head".into(),
        state_digest: "state-digest".into(),
        target_branch: Some("epic/train".into()),
        anchor_commits: vec![source.into()],
    };
    Candidate {
        cas_root: PathBuf::from("/repo/.cas"),
        task_id: task_id.into(),
        repository,
        source_branch: "factory/worker".into(),
        source_sha: source.into(),
        target_branch: "epic/train".into(),
        target_sha: target.into(),
        tree: "candidate-tree".into(),
        context_digest: "context-digest".into(),
        proof,
        preparation_ms: 0,
        inherited_supervisor_call: None,
    }
}

#[test]
fn carries_an_answer_for_unchanged_delivery_after_target_movement() {
    let now = chrono::Utc::now();
    let mut task = Task::new("cas-inherit-call".into(), "Review".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    let prior_candidate = inheritance_candidate(&task.id, &"a".repeat(40), &"b".repeat(40));
    let candidate = inheritance_candidate(&task.id, &"a".repeat(40), &"c".repeat(40));
    let prior_dispatch = VerificationDispatch {
        id: "vdispatch-prior".into(),
        task_id: task.id.clone(),
        receipt_id: None,
        delivery_transaction_id: None,
        repository: Some(prior_candidate.proof.clone()),
        requester_agent_id: "worker".into(),
        owner_agent_id: "supervisor".into(),
        owner_factory_session: None,
        owner_machine_id: None,
        verifier_agent_id: Some("verifier".into()),
        capability_id: None,
        state: cas_types::VerificationDispatchState::Resolved,
        requested_at: now - chrono::Duration::minutes(2),
        deadline_at: now + chrono::Duration::minutes(8),
        resolved_at: Some(now - chrono::Duration::minutes(1)),
        recovery_action: Default::default(),
    };
    let mut question = Verification::new("ver-question".into(), task.id.clone());
    question.status = VerificationStatus::SupervisorCall;
    question.provenance = VerificationProvenance::TaskVerifier;
    question.agent_id = Some("verifier".into());
    question.dispatch_id = Some(prior_dispatch.id.clone());
    question.summary = "SUPERVISOR CALL: 1 NOT EXERCISED row: HUB-J26".into();
    question.created_at = now - chrono::Duration::minutes(2);
    let mut answer = Verification::new("ver-answer".into(), task.id.clone());
    answer.status = VerificationStatus::Approved;
    answer.provenance = VerificationProvenance::SupervisorDirect;
    answer.issuer_agent_id = Some(prior_dispatch.owner_agent_id.clone());
    answer.dispatch_id = Some(prior_dispatch.id.clone());
    answer.summary = "Supervisor answer payload".into();
    answer.created_at = now - chrono::Duration::minutes(1);

    let inherited = inherited_supervisor_call_for_candidate(
        &task,
        &prior_dispatch,
        &prior_candidate,
        &candidate,
        &[question.clone(), answer.clone()],
    )
    .expect("target-only movement should carry the same row's answer");
    assert_eq!(inherited.prior_dispatch_id, prior_dispatch.id);
    assert_eq!(inherited.question_verification_id, question.id);
    assert_eq!(inherited.answer_verification_id, answer.id);
    assert_eq!(inherited.question, question.summary);
    assert_eq!(inherited.answer, answer.summary);

    let provenances = [
        VerificationProvenance::Legacy,
        VerificationProvenance::TaskVerifier,
        VerificationProvenance::SupervisorDirect,
        VerificationProvenance::System,
        VerificationProvenance::PeerAttested,
    ];
    for call_provenance in provenances {
        for answer_provenance in provenances {
            let mut pair = [question.clone(), answer.clone()];
            pair[0].provenance = call_provenance;
            pair[1].provenance = answer_provenance;
            assert_eq!(
                inherited_supervisor_call_for_candidate(
                    &task,
                    &prior_dispatch,
                    &prior_candidate,
                    &candidate,
                    &pair,
                )
                .is_some(),
                call_provenance == VerificationProvenance::TaskVerifier
                    && answer_provenance == VerificationProvenance::SupervisorDirect,
                "call={call_provenance:?}, answer={answer_provenance:?}",
            );
        }
    }

    let statuses = [
        VerificationStatus::Approved,
        VerificationStatus::Rejected,
        VerificationStatus::SupervisorCall,
        VerificationStatus::Pending,
        VerificationStatus::Skipped,
        VerificationStatus::Error,
    ];
    for question_status in statuses {
        for answer_status in statuses {
            let mut pair = [question.clone(), answer.clone()];
            pair[0].status = question_status;
            pair[1].status = answer_status;
            assert_eq!(
                inherited_supervisor_call_for_candidate(
                    &task,
                    &prior_dispatch,
                    &prior_candidate,
                    &candidate,
                    &pair,
                )
                .is_some(),
                question_status == VerificationStatus::SupervisorCall
                    && matches!(answer_status, VerificationStatus::Approved | VerificationStatus::Rejected),
                "question={question_status:?}, answer={answer_status:?}",
            );
        }
    }

    for verifier_id in [Some("verifier"), Some("other-verifier"), None] {
        let mut question_variant = question.clone();
        question_variant.agent_id = verifier_id.map(str::to_string);
        assert_eq!(
            inherited_supervisor_call_for_candidate(
                &task,
                &prior_dispatch,
                &prior_candidate,
                &candidate,
                &[question_variant, answer.clone()],
            )
            .is_some(),
            verifier_id == Some("verifier"),
            "verifier={verifier_id:?}",
        );
    }

    for issuer_id in [Some("supervisor"), Some("other-supervisor"), Some(""), None] {
        let mut answer_variant = answer.clone();
        answer_variant.issuer_agent_id = issuer_id.map(str::to_string);
        assert_eq!(
            inherited_supervisor_call_for_candidate(
                &task,
                &prior_dispatch,
                &prior_candidate,
                &candidate,
                &[question.clone(), answer_variant],
            )
            .is_some(),
            issuer_id.is_some_and(|id| !id.trim().is_empty()),
            "issuer={issuer_id:?}",
        );
    }

    let mut wrong_dispatch_answer = answer.clone();
    wrong_dispatch_answer.dispatch_id = Some("vdispatch-other".into());
    assert!(inherited_supervisor_call_for_candidate(
        &task,
        &prior_dispatch,
        &prior_candidate,
        &candidate,
        &[question.clone(), wrong_dispatch_answer],
    )
    .is_none());

    let changed_candidate = inheritance_candidate(&task.id, &"d".repeat(40), &"c".repeat(40));
    task.deliverables.factory_branch_anchor = Some(changed_candidate.source_sha.clone());
    assert!(inherited_supervisor_call_for_candidate(
        &task,
        &prior_dispatch,
        &prior_candidate,
        &changed_candidate,
        &[question, answer],
    )
    .is_none(), "changed delivery content must require a fresh supervisor decision");
}

pub(crate) fn run(repo: &Path, args: &[&str]) -> String {
    git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.invalid"].iter().chain(args).copied().collect::<Vec<_>>()).unwrap()
}

pub(crate) fn commit_file(repo: &Path, path: &str, body: &str, message: &str) -> String {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
    run(repo, &["add", "-A"]);
    run(repo, &["commit", "-q", "-m", message]);
    run(repo, &["rev-parse", "HEAD"])
}

fn parked_candidate(repo: &Path, source: &str, target: &str) -> Candidate {
    let source_sha = run(repo, &["rev-parse", source]);
    let tree = run(repo, &["merge-tree", "--write-tree", target, source])
        .lines().next().unwrap().to_string();
    Candidate {
        cas_root: repo.to_path_buf(), task_id: source.into(), repository: repo.to_path_buf(),
        source_branch: source.into(), source_sha, target_branch: "main".into(),
        target_sha: target.into(), tree, context_digest: String::new(),
        proof: RepositoryProofBoundary {
            peer_premerge: None, repository_root: String::new(), worktree_root: String::new(),
            head_commit: String::new(), state_digest: String::new(), target_branch: None,
            anchor_commits: Vec::new(),
        },
        inherited_supervisor_call: None,
        preparation_ms: 0,
    }
}

#[test]
fn expired_dead_claim_merge_retry_preserves_candidate_cas_de6d() {
    for case in ["dead", "timedout-dead", "timedout-unclaimed", "timedout-retired-owner", "live", "unreadable", "mismatch", "shutdown", "unknown", "foreign", "unexpired", "other-owner", "stale-heartbeat", "question-sibling"] {
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "epic/train"]);
        run(repo, &["config", "user.useConfigOnly", "true"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='dead-claim-fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
        commit_file(repo, "src/lib.rs", "base\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        let source = commit_file(repo, "src/lib.rs", "delivery\n", "delivery");
        run(repo, &["checkout", "-q", "epic/train"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        if case == "question-sibling" { owner.factory_session = Some("ready-session".into()); }
        let agents = core.open_agent_store().unwrap();
        agents.register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut task = Task::new("cas-de6d-retry".into(), "Expired verifier retry".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.factory_branch_anchor = Some(source);
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:dead-claim-fixture".into(), target_branch: "epic/train".into(),
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        let first = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("candidate did not dispatch: {first:?}"));
        let mut child = cas_types::Agent::new_sub_agent("old-child".into(), "task-verifier".into(), owner.id.clone());
        child.machine_id = owner.machine_id.clone();
        // Reap a real subprocess before retry: no sleep or invented dead PID.
        let mut process = crate::bounded_process::Command::new("true").spawn().unwrap();
        child.pid = Some(process.id());
        process.wait().unwrap();
        if matches!(case, "live" | "unreadable" | "mismatch" | "shutdown" | "stale-heartbeat" | "question-sibling") {
            child.pid = Some(std::process::id());
            crate::mcp::daemon::stamp_pid_fingerprint(&mut child, std::process::id());
            if case == "mismatch" { child.pid_starttime = Some(child.pid_starttime.expect("readable fixture fingerprint") + 1); }
        }
        if case == "unknown" { child.pid = None; }
        if case == "foreign" { child.machine_id = Some("peer-machine".into()); }
        // GH #2492: an expired hold that never bound a verifier is the
        // state a close retry leaves behind; it has no capability to bind.
        let old_capability = (!matches!(case, "timedout-unclaimed" | "timedout-retired-owner")).then(|| cas_store::issue_and_bind_server_verifier_handoff(
            &root, &task.id, &dispatch.id, "old-attempt", &child,
        ).unwrap());
        if case == "stale-heartbeat" {
            let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            assert_eq!(before.state, cas_types::VerificationDispatchState::Claimed);
            let observed_owner = agents.get(&owner.id).unwrap();
            let observed_child = agents.get(&child.id).unwrap();
            agents.heartbeat(&child.id).unwrap();
            assert!(agents.get(&child.id).unwrap().last_heartbeat > observed_child.last_heartbeat);
            let fenced = cas_store::recover_expired_dead_verifier_dispatch(
                &root, &dispatch.id, &observed_owner, Some(&observed_child),
                before.deadline_at + chrono::Duration::seconds(1),
            ).unwrap();
            assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(before).unwrap(), "{case}");
            continue;
        }
        if case == "question-sibling" {
            // GH #2405: the verifier asked its question and exited, so the
            // expired claim holds a supervisor_call, not a verdict.
            let asker = CasCore::with_daemon(root.clone(), None, None);
            asker.bind_agent_identity(child.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id": task.id, "dispatch_id": dispatch.id,
                "status": "supervisor_call", "summary": "Is the deferred journey acceptable?",
            })).unwrap();
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
                .block_on(asker.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        }
        if matches!(case, "shutdown" | "question-sibling") {
            child.status = cas_types::AgentStatus::Shutdown;
            agents.update(&child).unwrap();
        }
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        if case != "unexpired" {
            conn.execute("UPDATE verification_dispatches SET deadline_at=?2 WHERE id=?1",
                rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()]).unwrap();
        }
        if matches!(case, "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner") {
            cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        }
        let mut expected_owner = owner.id.clone();
        let retry_core = if case == "other-owner" {
            let peer = cas_types::Agent::new_with_role("peer-owner".into(), "peer".into(), cas_types::AgentRole::Supervisor);
            agents.register(&peer).unwrap();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(peer.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else if case == "question-sibling" {
            // The retry arrives on another live identity of the owner's session.
            // A distinct name: registering a same-named supervisor retires its predecessor.
            let mut sibling = cas_types::Agent::new_with_role("sibling-owner".into(), "sibling".into(), cas_types::AgentRole::Supervisor);
            sibling.machine_id = owner.machine_id.clone();
            sibling.factory_session = owner.factory_session.clone();
            agents.register(&sibling).unwrap();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(sibling.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else if case == "timedout-retired-owner" {
            // GH #2363: the owner's session ended and a claimed local
            // successor retries; the retry adopts the expired hold.
            agents.unregister(&owner.id).unwrap();
            let mut next = cas_types::Agent::new_with_role("successor".into(), "successor".into(), cas_types::AgentRole::Supervisor);
            next.machine_id = owner.machine_id.clone();
            next.factory_session = Some("successor-session".into());
            agents.register(&next).unwrap();
            cas_store::SqliteAgentStore::open(&root).unwrap().claim_supervisor_handoffs(&next).unwrap();
            expected_owner = next.id.clone();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(next.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else { core.clone() };
        let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        if matches!(case, "dead" | "timedout-dead") {
            // A death observation cannot authorize a different registration
            // or a child whose typed/legacy process fingerprint changed.
            let mut stale_owner = owner.clone();
            stale_owner.registered_at -= chrono::Duration::seconds(1);
            let mut stale_child = child.clone();
            stale_child.pid_starttime = Some(123);
            let mut stale_legacy = child.clone();
            stale_legacy.metadata.insert("pid_starttime".into(), "456".into());
            for (observed_owner, observed_child) in [(&stale_owner, &child), (&owner, &stale_child), (&owner, &stale_legacy)] {
                let fenced = cas_store::recover_expired_dead_verifier_dispatch(&root, &dispatch.id,
                    observed_owner, Some(observed_child), chrono::Utc::now()).unwrap();
                assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(&before).unwrap());
            }
        }
        if case == "unreadable" {
            // Keep the consumer/store real; inject only a failed OS read
            // while its PID existence probe still observes the live process.
            let observed = automatic::recover_expired_claim_with_probes(&retry_core, &before,
                crate::mcp::daemon::pid_alive, |_| None).unwrap();
            assert_eq!(observed.state, before.state, "unreadable fingerprint must retain the live claim");
        }
        let held = retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
        assert!(held.is_err(), "retry must still await an independent verdict");
        let current = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_eq!(current.id, dispatch.id, "{case}");
        assert_eq!(current.owner_agent_id, expected_owner, "{case}");
        assert_eq!(current.repository, dispatch.repository);
        assert_eq!(current.requested_at, dispatch.requested_at);
        assert_eq!(current.receipt_id, dispatch.receipt_id);
        assert_eq!(
            cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().map(|verdict| verdict.status),
            (case == "question-sibling").then_some(VerificationStatus::SupervisorCall), "{case}",
        );
        let recover = matches!(case, "dead" | "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner" | "mismatch" | "shutdown" | "question-sibling");
        let audit_code = if case == "timedout-retired-owner" { "verification_owner_adopted" } else { "expired_verifier_claim_recovered" };
        let audits: i64 = conn.query_row(
            "SELECT COUNT(*) FROM events WHERE json_extract(metadata,'$.code')=?2 AND json_extract(metadata,'$.dispatch_id')=?1",
            rusqlite::params![dispatch.id, audit_code], |row| row.get(0),
        ).unwrap();
        assert_eq!(audits, i64::from(recover), "{case}");
        if !recover {
            assert_eq!(serde_json::to_value(&current).unwrap(), serde_json::to_value(&before).unwrap(), "{case}");
            continue;
        }
        assert_eq!(current.state, cas_types::VerificationDispatchState::Pending, "{case}: {held:?}");
        assert!(current.deadline_at > chrono::Utc::now());
        assert!(current.verifier_agent_id.is_none() && current.capability_id.is_none());
        if let Some(old_capability) = &old_capability {
            let consumed: (Option<String>, String) = conn.query_row(
                "SELECT c.consumed_at,h.state FROM verification_capabilities c JOIN verification_handoffs h ON h.capability_id=c.id WHERE c.id=?1",
                [&old_capability.id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert!(consumed.0.is_some());
            assert_eq!(consumed.1, "consumed");
        }
        let replacement = cas_types::Agent::new_sub_agent("replacement".into(), "task-verifier".into(), current.owner_agent_id.clone());
        let new_capability = cas_store::issue_and_bind_server_verifier_handoff(&root, &task.id, &dispatch.id, "replacement-attempt", &replacement).unwrap();
        if let Some(old_capability) = &old_capability {
            assert_ne!(old_capability.id, new_capability.id);
            assert!(cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, &child.id, Some(&old_capability.id), false).is_err());
        }
        retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id.as_deref(), Some(replacement.id.as_str()));
    }
}

struct ProductionDelivery {
    _env: TestEnvGuard,
    dir: tempfile::TempDir,
    root: PathBuf,
    core: CasCore,
    task: Task,
    owner: cas_types::Agent,
}

fn production_delivery(file: &str) -> ProductionDelivery {
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    // The per-delivery walk under test; `qa.visual_gate=release` (the default) moves it to the release walk.
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n[qa]\nvisual_gate='delivery'\n").unwrap();
    let branch = "factory/worker";
    let checkout = root.join("worktrees/worker");
    run(repo, &["worktree", "add", "-qb", branch, checkout.to_str().unwrap(), "main"]);
    let source = commit_file(&checkout, file, "<h1>Delivery</h1>\n", "delivery");
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    agents.register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
    worker.metadata.insert("clone_path".into(), checkout.to_string_lossy().into_owned());
    agents.register(&worker).unwrap();
    let mut task = Task::new("cas-cafe".into(), "Rendered delivery".into());
    task.origin_project = Some("carry-production".into());
    task.depth = cas_types::TaskDepth::Deep;
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.name);
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    let target = cas_types::WorkTarget { repo_selector: "project:carry-production".into(), target_branch: "main".into() };
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: target, assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
    });
    task.deliverables.record_park(Some(branch), Some(&source), Some("worker"));
    core.open_task_store().unwrap().add(&task).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
    ProductionDelivery { _env: env, dir, root, core, task, owner }
}

#[tokio::test]
async fn carried_review_uses_the_live_production_qa_candidate() {
    let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery("index.html");
    let repo = dir.path();
    let branch = "factory/worker";
    let held = core.prepare_premerge_verification(&task, repo, branch, "main").unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
        .unwrap_or_else(|| panic!("verification was not dispatched: {held:?}"));
    let initial = candidate_for_dispatch(&root, &dispatch).unwrap().unwrap();
    let batch_qa_at = |refusal: &str| -> Option<String> {
        let mut fields = refusal.split_ascii_whitespace();
        (fields.next() == Some("PRODUCTION_BATCH_QA_REQUIRED"))
            .then(|| fields.next()?.strip_prefix("candidate_sha=").map(str::to_owned)).flatten()
    };
    // GH #2837: the hold names the batch QA the approved merge will need.
    let forecast = held.data.as_ref().and_then(|data| data["production_batch_qa"].as_str());
    assert_eq!(forecast.and_then(batch_qa_at).as_deref(), Some(initial.proof.head_commit.as_str()), "{held:?}");
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
        "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
        rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
    ).unwrap();
    cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
        "summary": "Reviewed the exact candidate", "issues": "[]",
    })).unwrap();
    let approved = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
    assert_ne!(approved.is_error, Some(true), "{approved:?}");
    run(repo, &["commit", "--allow-empty", "-qm", "advance production"]);
    let moved = run(repo, &["rev-parse", "main"]);
    let fresh = core.build_verification_candidate_for_batch(&task, repo, branch, "main").unwrap();
    assert_ne!(fresh.proof.head_commit, initial.proof.head_commit);
    assert_eq!(fresh.target_sha, moved);
    let refused = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await.unwrap_err();
    assert_eq!(batch_qa_at(&*refused.message).as_deref(), Some(fresh.proof.head_commit.as_str()), "{refused:?}");
    // GH #2837: the merge an approval continues reports every refusal to
    // the supervisor as a merge_outcome, as a manual merge does.
    let refusals = || -> Vec<String> {
        crate::store::open_supervisor_queue_store(&root).unwrap().list_pending(&owner.id).unwrap().iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
            .filter(|notice| notice["kind"] == "merge_outcome")
            .filter_map(|notice| notice["context"]["refusal"].as_str().map(str::to_owned)).collect()
    };
    let dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    automatic::approved(&core, &dispatch).await.unwrap();
    let reported = refusals();
    assert_eq!(reported.iter().map(String::as_str).map(batch_qa_at).collect::<Vec<_>>(),
        [Some(fresh.proof.head_commit.clone())], "{reported:?}");
    std::fs::create_dir_all(root.join("operator")).unwrap();
    std::fs::write(root.join("operator/project-hold.json"), serde_json::json!({
        "active": {"reason": "Review the plan", "operator": "operator-fixture", "set_at": "2026-11-03T14:00:00Z"},
        "history": []
    }).to_string()).unwrap();
    automatic::approved(&core, &dispatch).await.unwrap();
    let reported = refusals();
    assert!(reported.iter().any(|refusal| crate::gates::codes_in(refusal).contains(&"G-92")), "{reported:?}");
    // qa.visual_gate=release: the same approved rendered delivery merges with no walk.
    std::fs::remove_file(root.join("operator/project-hold.json")).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n").unwrap();
    let merged = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await;
    assert!(matches!(&merged, Ok(result) if result.is_error != Some(true)), "{merged:?}");
}

#[test]
fn finished_candidate_forecasts_the_production_walk_its_merge_will_need_cas_64a0() {
    for (file, rendered) in [("index.html", true), ("engine.rs", false)] {
        let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery(file);
        let repo = dir.path();
        let candidate = core.build_verification_candidate(&task, repo, "factory/worker", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        candidate_preparation_notice(&core, &task, "factory/worker", "cas-64a0", &Ok(candidate.clone()));
        assert!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some(), "{file}");
        let forecasts: Vec<String> = crate::store::open_supervisor_queue_store(&root).unwrap()
            .list_pending(&owner.id).unwrap().iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
            .filter(|notice| notice["kind"] == "production_walk_forecast")
            .filter_map(|notice| notice["detail"].as_str().map(str::to_owned)).collect();
        if !rendered {
            assert!(forecasts.is_empty(), "{file}: {forecasts:?}");
            continue;
        }
        let [forecast] = forecasts.as_slice() else { panic!("{file}: {forecasts:?}") };
        let head = &candidate.proof.head_commit;
        let tokens: Vec<&str> = forecast.split_ascii_whitespace().collect();
        assert!(tokens.contains(&format!("candidate_sha={head}").as_str()), "{forecast}");
        assert!(tokens.contains(&format!("walk_build={head}").as_str()), "{forecast}");
        assert!(tokens.iter().any(|token| token.starts_with("walk_sweep=")), "{forecast}");
        assert!(tokens.iter().any(|token| token.starts_with("walk_journeys=")), "{forecast}");
        let refusal = crate::qa_batch::production::admit(&root, repo, "main",
            &cas_store::ProductionCandidate { source_sha: candidate.source_sha.clone(),
                base_sha: candidate.target_sha.clone(), tree: candidate.tree.clone() },
            Some(head), Some(&task.id)).unwrap_err();
        assert!(forecast.contains(&refusal), "{forecast}");
    }
}

#[test]
fn cas_da35c_expired_supervisor_approval_reuses_only_unchanged_candidate() {
    // A terminal close consumes the delivery cycle. Keep source-change
    // and final-close scenarios on independent real fixtures in this test.
    for close_delivery in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "epic/train"]);
        // Candidate commit-tree must use explicit fixture identity, never the
        // host's platform-dependent author/email auto-detection.
        run(repo, &["config", "user.useConfigOnly", "true"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
        commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        let source = commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
        run(repo, &["checkout", "-q", "epic/train"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut task = Task::new("cas-da35c-reuse".into(), "Review approval reuse".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:reuse-fixture".into(), target_branch: "epic/train".into(),
        });
        task.deliverables.factory_branch_anchor = Some(source);
        core.open_task_store().unwrap().add(&task).unwrap();
        let held = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
            "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
            rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
        ).unwrap();
        let expired = cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        assert_eq!(expired.state, cas_types::VerificationDispatchState::TimedOut);
        let request = serde_json::from_value(serde_json::json!({
            "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
            "summary": "Supervisor reviewed the expired exact candidate", "issues": "[]",
        })).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        assert!(record_queued_merge(&root, &dispatch.id));
        assert_eq!(approved_queued_dispatch(&root, &dispatch.id).map(|approved| approved.id), Some(dispatch.id.clone()),
            "an approval recorded before the merge queued is found, so that merge lands it at once");
        let approval = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().unwrap();
        assert_eq!(approval.dispatch_id, dispatch.id);
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
        // A repeated park and accumulated notes change no delivered tree.
        core.open_task_store().unwrap().append_note(&task.id, "Another park with the same evidence").unwrap();
        let reparked = core.open_task_store().unwrap().get(&task.id).unwrap();
        let reused = core.prepare_premerge_verification(&reparked, repo, "factory/worker", "epic/train").unwrap().unwrap();
        assert_eq!(reused.dispatch_id, dispatch.id);
        reused.validate_for_merge(&root, &reparked).unwrap();
        // GH #2170: the administrative target correction invalidates the
        // old cycle, but merging only the new train changes no reviewed patch.
        run(repo, &["checkout", "-q", "-b", "epic/next"]);
        commit_file(repo, "src/sibling.rs", "sibling train work\n", "successor train");
        let service = crate::mcp::CasService::new(core.clone(), None);
        let correction = serde_json::from_value(serde_json::json!({
            "action":"update", "id":task.id, "proof_scope_fix":true,
            "target_branch":"epic/next", "reason":"carry approved delivery to successor train",
        })).unwrap();
        let corrected = runtime.block_on(service.task(rmcp::handler::server::wrapper::Parameters(correction))).unwrap();
        assert_ne!(corrected.is_error, Some(true), "{corrected:?}");
        run(repo, &["checkout", "-q", "factory/worker"]);
        run(repo, &["merge", "-q", "--no-ff", "epic/next", "-m", "merge successor only"]);
        let store = core.open_task_store().unwrap();
        task = store.get(&task.id).unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task.id], |row| row.get::<_, i64>(0)).unwrap();
        let before = dispatch_count();
        let carried = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
        assert_eq!(dispatch_count(), before);
        let carried = carried.unwrap().unwrap();
        assert_eq!(carried.dispatch_id, dispatch.id);
        assert_eq!(carried.verdict_id, approval.verdict_id);
        carried.validate_for_merge(&root, &task).unwrap();
        let repeated = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").unwrap().unwrap();
        assert_eq!(repeated.verdict_id, approval.verdict_id);
        assert_eq!(dispatch_count(), before);

        // The carried identity must also authorize publication and close.
        run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
        let landed = run(repo, &["rev-parse", "HEAD"]);
        carried.promote(&landed).unwrap();
        core.verify_premerge_promotion(&task, &dispatch, &approval.verdict_id, repo, "epic/next").unwrap();
        assert!(cycle::approved(&root, repo, &task, task.deliverables.factory_branch_anchor.as_deref().unwrap(), &landed).unwrap().is_some());
        if close_delivery {
            // Promotion alone missed the final close's ReviewedDelivery projection:
            // it must consume the derived proof while retaining the original verdict.
            let original_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
            let close = serde_json::from_value(serde_json::json!({
                "id":task.id, "commit_receipt":landed, "supervisor_override":true,
                "reason":"Reviewed carried merge; scoped proof deferred to fixture assembly",
            })).unwrap();
            let closed = runtime.block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(close)));
            assert_eq!(store.get(&task.id).unwrap().status, cas_types::TaskStatus::Closed, "{closed:?}");
            assert_eq!(dispatch_count(), before);
            assert_eq!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap().id, approval.verdict_id);
            assert_eq!(serde_json::to_value(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()).unwrap(), serde_json::to_value(original_verdict).unwrap());
            assert_eq!(serde_json::to_value(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().repository).unwrap(), serde_json::to_value(&dispatch.repository).unwrap());
            continue;
        }

        // A new commit in reviewed code still needs a real new review.
        run(repo, &["checkout", "-q", "factory/worker"]);
        let changed = commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source");
        task.deliverables.factory_branch_anchor = Some(changed);
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        let changed_review = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
        assert!(changed_review.is_err());
        let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(replacement.id, dispatch.id, "{changed_review:?}");
        let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
            "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0 AND instr(prompt, 'queued merge was dropped') > 0 AND instr(prompt, 'kind=\"merge_outcome\"') > 0",
            [&dispatch.id, &replacement.id], |row| row.get(0)).unwrap();
        assert_eq!(told, 1, "a replaced queued review drops its merge with one merge_outcome wake naming its successor");
        let approve_changed = serde_json::from_value(serde_json::json!({
            "task_id":task.id, "dispatch_id":replacement.id, "status":"approved",
            "summary":"Reviewed the changed source", "issues":"[]",
        })).unwrap();
        assert_ne!(runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(approve_changed))).unwrap().is_error, Some(true));
        // The original guard also holds a target edit in a reviewed file.
        // Resolving its actual merge conflict creates unreviewed content.
        commit_file(repo, "src/lib.rs", "target edit\nsecond\nthird\nfourth\nfifth\nlast\n", "target moved");
        run(repo, &["checkout", "-q", "factory/worker"]);
        let conflict = Command::new("git").current_dir(repo)
            .args(["merge", "--no-ff", "epic/next", "-m", "merge with resolution"]).output().unwrap();
        assert_eq!(conflict.status.code(), Some(1));
        std::fs::write(repo.join("src/lib.rs"), "resolved delivery\nsecond\nthird\nfourth\nfifth\nlast\n").unwrap();
        run(repo, &["add", "src/lib.rs"]);
        run(repo, &["commit", "-qm", "resolve reviewed content conflict"]);
        task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").is_err());
        let resolved = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(resolved.id, replacement.id);
    }
}

#[test]
fn clean_main_catch_up_keeps_approval() {
    check_main_catch_up("clean");
}

#[test]
fn changed_or_conflicted_main_catch_up_requires_fresh_review() {
    for change in ["changed", "conflict", "disabled"] {
        check_main_catch_up(change);
    }
}

fn check_main_catch_up(change: &str) {
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.useConfigOnly", "true"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
    commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
    commit_file(repo, "hub-web/dist/app.js", "base output\n", "base output");
    run(repo, &["checkout", "-q", "-b", "factory/worker"]);
    commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
    let source = commit_file(repo, "hub-web/dist/app.js", "worker output\n", "worker output");
    run(repo, &["checkout", "-q", "main"]);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut task = Task::new("cas-d8cd5-merge-only".into(), "Merge-only re-park".into());
    task.depth = cas_types::TaskDepth::Deep;
    task.assignee = Some("worker".into());
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:reuse-fixture".into(), target_branch: "main".into(),
    });
    task.deliverables.factory_branch_anchor = Some(source.clone());
    let store = core.open_task_store().unwrap();
    store.add(&task).unwrap();
    let task_id = task.id.clone();
    let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task_id], |row| row.get::<_, i64>(0)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let approve = |dispatch_id: &str, summary: &str| {
        let request = serde_json::from_value(serde_json::json!({
            "task_id": task_id, "dispatch_id": dispatch_id, "status": "approved",
            "summary": summary, "issues": "[]",
        })).unwrap();
        let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
    };

    let prepare = |task: &Task| core.prepare_premerge_verification(task, repo, "factory/worker", "main");
    let held = prepare(&task).unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
        .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
        "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
        rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
    ).unwrap();
    cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
    approve(&dispatch.id, "Supervisor reviewed the exact candidate");
    let approval = prepare(&task).unwrap().unwrap();
    assert_eq!(approval.dispatch_id, dispatch.id);

    commit_file(repo, "src/sibling.rs", "target work\n", "target moves");
    if change == "conflict" {
        commit_file(repo, "hub-web/dist/app.js", "main output\n", "main output");
    }
    run(repo, &["checkout", "-q", "factory/worker"]);
    if change == "conflict" {
        let merge = Command::new("git").current_dir(repo)
            .args(["merge", "--no-ff", "main", "-m", "merge main"]).output().unwrap();
        assert_eq!(merge.status.code(), Some(1));
        run(repo, &["checkout", "--theirs", "--", "hub-web/dist/app.js"]);
        run(repo, &["add", "hub-web/dist/app.js"]);
        run(repo, &["commit", "-qm", "resolve generated output conflict"]);
    } else {
        run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge main"]);
    }
    let tip = if change == "changed" {
        commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source")
    } else {
        commit_file(repo, "hub-web/dist/app.js", "rebuilt\n", "build(hub-web): regenerate dist")
    };
    let quality_rows = |check: &str| {
        cas_store::quality_events_for_task(&root, &task_id).unwrap().into_iter()
            .filter(|row| matches!(&row.payload, cas_store::QualityPayload::CheckRun { check_id, .. } if check_id == check))
            .collect::<Vec<_>>()
    };
    if change != "changed" {
        let reviewed = crate::qa_pass::source_patch_id(repo, &source, "main").unwrap();
        assert_eq!(crate::qa_pass::source_patch_id(repo, &tip, "main").as_deref(), Some(reviewed.as_str()));
    }
    if change == "disabled" {
        let path = root.join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{config}carry_target_catch_up = false\n")).unwrap();
    }
    task = store.get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    store.update(&task).unwrap();
    run(repo, &["checkout", "-q", "main"]);
    let before = dispatch_count();
    let reviewed = prepare(&task);
    if change == "clean" {
        assert_eq!(dispatch_count(), before, "{reviewed:?}");
        let carried = reviewed.unwrap().unwrap();
        assert_eq!((carried.dispatch_id.as_str(), carried.verdict_id.as_str()), (dispatch.id.as_str(), approval.verdict_id.as_str()));
        assert_eq!(carried.candidate.source_sha, tip);
        carried.validate_for_merge(&root, &task).unwrap();
        assert_eq!(candidate_for_dispatch(&root, &dispatch).unwrap().unwrap().source_sha, tip);
        assert_eq!(prepare(&task).unwrap().unwrap().verdict_id, carried.verdict_id);
        assert_eq!(quality_rows("verifier_approval_inherited").len(), 1);

        run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
        carried.promote(&run(repo, &["rev-parse", "HEAD"])).unwrap();
        let landed = quality_rows("inherited_approval_merge").pop().unwrap();
        let red = commit_file(repo, "src/red.rs", "regression\n", "main regression");
        let record_failure = |id, hours| crate::quality_ledger::main_breakage_after_inheritance(
            &root, repo, &red, id, "https://github.test/runs/failure", landed.occurred_at + chrono::Duration::hours(hours),
        );
        record_failure(1, 1);
        record_failure(1, 1);
        record_failure(2, 25);
        assert_eq!(quality_rows("main_breakage_after_inherited_approval").len(), 1);
        return;
    }
    assert!(reviewed.is_err(), "{change}");
    assert_eq!(dispatch_count(), before + 1, "{change}: {reviewed:?}");
    assert_eq!(
        cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
        cas_types::VerificationDispatchState::Invalidated,
    );
    assert!(quality_rows("verifier_approval_inherited").is_empty());
    let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    assert_ne!(replacement.id, dispatch.id);
    // A supervisor verdict may end a running verifier only on a merge-only tip.
    assert!(!carryover::merges_target_only(&core, &task, &replacement));
    if change != "changed" { return; }
    approve(&replacement.id, "Reviewed the changed source");
    commit_file(repo, "src/other.rs", "more target work\n", "target moves again");
    run(repo, &["checkout", "-q", "factory/worker"]);
    run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge target again"]);
    task = store.get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
    store.update(&task).unwrap();
    run(repo, &["checkout", "-q", "main"]);
    let merged = core.build_verification_candidate_for_batch(&task, repo, "factory/worker", "main").unwrap();
    let running = cas_store::create_verification_dispatch_reviewing_with_conn(
        &rusqlite::Connection::open(root.join("cas.db")).unwrap(), &task.id, "owner", "owner",
        &cycle::boundary(&root, &task, merged.proof.clone()).unwrap(), None,
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    assert!(carryover::merges_target_only(&core, &task, &running));
}

#[test]
fn shared_upkeep_keeps_back_to_back_candidate_approvals_cas_e79d() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let body = (0..24).map(|n| format!("section {n}\n")).collect::<String>();
    for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
        "cas-cli/src/builtins/reference-history.json"]
    {
        commit_file(repo, path, &body, "base upkeep");
    }
    let base = run(repo, &["rev-parse", "HEAD"]);
    for (branch, marker) in [("factory/a", 2), ("factory/b", 20)] {
        run(repo, &["checkout", "-q", "-b", branch, &base]);
        for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
            "cas-cli/src/builtins/reference-history.json"]
        {
            let edited = body.replace(&format!("section {marker}\n"),
                &format!("section {marker}\nadded by {branch}\n"));
            commit_file(repo, path, &edited, "delivery upkeep");
        }
    }
    let first = parked_candidate(repo, "factory/a", &base);
    let second = parked_candidate(repo, "factory/b", &base);
    run(repo, &["checkout", "-q", "main"]);
    for candidate in [&first, &second] {
        let target = run(repo, &["rev-parse", "main"]);
        let tree = candidate.tree_on(&target).expect("unchanged reviewed doc hunks keep approval");
        run(repo, &["merge", "-q", "--no-ff", &candidate.source_branch, "-m", "land delivery"]);
        let landed = run(repo, &["rev-parse", "main"]);
        assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
        assert_eq!(candidate.verify_landing(&landed), Ok(()));
    }
    let overview = std::fs::read_to_string(repo.join("docs/PRODUCT_OVERVIEW.md")).unwrap();
    assert!(overview.contains("added by factory/a") && overview.contains("added by factory/b"));
}

#[test]
fn overlapping_code_still_holds_candidate_cas_e79d() {
  for path in ["src/lib.rs", "docs/PRODUCT_OVERVIEW.md"] {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, path, "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/a"]);
    commit_file(repo, path, "delivered\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
    let candidate = parked_candidate(repo, "factory/a", &base);
    run(repo, &["checkout", "-q", "main"]);
    let target = commit_file(repo, path, "first\nsecond\nthird\nchanged\nfifth\nlast\n", "sibling edit");
    assert!(git(repo, &["merge-tree", "--write-tree", &target, &candidate.source_sha]).is_ok(),
        "the review guard must hold even a clean merge when reviewed context changed");
    assert!(candidate.tree_on(&target).is_err());
    assert_eq!(run(repo, &["rev-parse", "main"]), target);
  }
}

/// cas-bfa8: a train created on another machine exists only on origin
/// until the first merge into it. Its first candidate must resolve.
#[test]
fn origin_only_train_resolves_on_the_first_candidate_cas_bfa8() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let seed = dir.path().join("seed");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "-q", "-b", "main"]);
    commit_file(&seed, "README.md", "base\n", "base");
    run(&seed, &["clone", "-q", "--bare", seed.to_str().unwrap(), origin.to_str().unwrap()]);
    run(&seed, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
    // The other machine creates the train after this clone was made.
    run(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
    let train = commit_file(&seed, "train.md", "train\n", "train");
    run(&seed, &["push", "-q", "origin", "HEAD:refs/heads/epic/train"]);
    refresh_review_target(&repo, "epic/train").unwrap();
    assert_eq!(review_target(&repo, "epic/train").unwrap(), train);
    // A local train that diverged from origin is still refused.
    run(&repo, &["switch", "-q", "-c", "epic/train", "main"]);
    commit_file(&repo, "local.md", "local\n", "local");
    let refused = refresh_review_target(&repo, "epic/train").unwrap_err();
    assert!(refused.starts_with("TARGET_DIVERGED_FROM_ORIGIN"), "{refused}");
}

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
    // Replay the structured findings from ver-ca026909ea7b (cas-2f46)
    // and ver-22c4d2451b27 (cas-d740), independent of their summary prose.
    let simplicity: VerificationIssue = serde_json::from_value(serde_json::json!({
        "file": "scripts/ci-queue-flakes.py", "line": 320,
        "severity": "blocking", "category": "unnecessary_complexity", "impact": "correctness",
        "problem": "unused --expect", "triage": {"severity": "awkward", "reach": "secondary", "repro": "replayed on the delivery"}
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
    // cas-1909: a retired owner still bound to its task.
    let mut retired = cas_types::Agent::new_with_role("retired-id".into(), "retired-worker".into(), cas_types::AgentRole::Worker);
    retired.factory_session = Some("ed08-fixture".into());
    retired.status = cas_types::AgentStatus::Shutdown;
    core.open_agent_store().unwrap().register(&retired).unwrap();
    // cas-24ce: a running process with a late heartbeat, registered in its own factory session.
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
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n").unwrap();
    // cas-1909: every blocking rejection returns to its owner for the one
    // repair round, behavioural findings and a dead owner included.
    let mut cases = vec![
        ("cas-2f46", vec![simplicity.clone()], true),
        ("cas-d740", vec![data_loss], true),
        // cas-9402 replays cas-a79e (Dec 16): the daemon verifier rejected a held
        // merge and nothing moved, yet the owner heard "delivery or target moved".
        ("cas-a79e", vec![simplicity.clone()], true),
        // cas-25ad (Dec 16): main really moved after a rejecting review.
        ("cas-25ad", vec![simplicity.clone()], true),
        ("dead_owner", vec![simplicity.clone()], true),
        ("stale_owner", vec![simplicity.clone()], true),
        ("empty", vec![], false),
        ("unavailable", vec![simplicity.clone()], false),
        ("blocked", vec![simplicity.clone()], false),
        // cas-fd7b: recorded failing tests with no class audit hold for the
        // supervisor even on an otherwise eligible finding.
        ("failing_tests", vec![simplicity.clone()], false),
    ];
    for category in ["documentation", "evidence"] {
        let mut issue = simplicity.clone();
        issue.category = category.into();
        issue.problem = "AC3 evidence is missing".into();
        cases.push((category, vec![issue], true));
    }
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
            crate::mcp::tools::core::task::repair_class::record_failing_tests(&root, &task.id, &["ui::list::sorts".into()]);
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
        if name == "cas-a79e" {
            let answer = serde_json::json!({"status": "rejected", "summary": "Review findings",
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
                confidence: Some(1.0), issues: Some(serde_json::to_string(&issues).unwrap()),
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
            // cas-e4d3: the finished verifier reports the review it retired. Dec 16
            // on soundwave, a rejection's automatic repair read as "the delivery or
            // target moved"; it reads as the rejection, with no merge to retry.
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
            // cas-9402: the notice carries the verdict and its blocking finding, and
            // names a move only when one happened.
            let moved = main_moved.as_ref().map(|moved| {
                run(repo, &["update-ref", "refs/heads/main", &base]);
                format!("Since the review, main moved from {} to {}.", &base[..12], &moved[..12])
            });
            assert!(matches!(&outcomes[..], [detail] if detail.contains("rejected the delivery")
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
                // cas-e54c: the unchanged tip reopens only for a live supervisor's decision
                // made on amended criteria. Naming the rejected review is not enough.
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
            // cas-1dbd: the hold names the shared failure and the next action, not only a count.
            assert!(hold.detail.contains("Common failure: blocking findings recur in scripts/ci-queue-flakes.py (2 of 2: unnecessary_complexity)."), "{}", hold.detail);
            assert!(hold.detail.contains("fix every finding in one repair"), "{}", hold.detail);
            // cas-131a: the supervisor re-derives the design before directing the repair.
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
async fn premerge_repair_rejects_retired_receipts_cas_ed08() {
    use cas_types::{Agent, AgentRole, ClaimResult, TaskStatus, WorkTarget, Worktree, WorkerDeliveryState};
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n[qa]\nevidence_gate=false\n").unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let worker = Agent::new_with_role("worker-id".into(), "w".into(), AgentRole::Worker);
    let owner = Agent::new_with_role("owner-id".into(), "owner".into(), AgentRole::Supervisor);
    let agents = core.open_agent_store().unwrap();
    agents.register(&worker).unwrap(); agents.register(&owner).unwrap();
    core.set_agent_id_for_testing(worker.id.clone());
    let worktree = Worktree::new(Worktree::generate_id(), "factory/w".into(), "main".into(), repo.into());
    core.open_worktree_store().unwrap().add(&worktree).unwrap();
    let mut task = Task::new("cas-ed08-receipt".into(), "Correct the returned delivery".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    task.origin_project = Some("fixture".into());
    task.worktree_id = Some(worktree.id);
    task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
    task.deliverables.delivery_cycle = 1;
    task.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
        dispatch_id: "declined-dispatch".into(), rejected_anchor: source.clone(),
        repair_cycle: task.deliverables.delivery_cycle, acceptance: None,
    });
    let tasks = core.open_task_store().unwrap();
    tasks.add(&task).unwrap();
    let ClaimResult::Success(lease) = agents.try_claim(&task.id, &worker.id, 600, Some(&owner.id)).unwrap()
        else { panic!("fixture lease"); };
    let input = cas_types::WorkerCompletionReceiptInput {
        task_id: task.id.clone(), worker_agent_id: worker.id.clone(), repo_selector: "project:fixture".into(),
        source_branch: "factory/w".into(), commit_sha: source.clone(), merge_base_sha: base.clone(),
        target_branch: "main".into(), target_sha: base, proof_reference: "fixture-proof".into(),
        scope_summary: "bounded repair".into(), artifact_path: None,
    };
    let receipt_task_id = task.id.clone();
    let assert_no_intent = || {
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        for table in ["worker_completion_receipts", "worker_delivery_transactions", "worker_delivery_events", "verification_dispatches"] {
            let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap();
            assert_eq!(count, 0, "{table}");
        }
        assert_eq!(agents.get_lease(&receipt_task_id).unwrap().unwrap().epoch, lease.epoch);
    };
    assert_no_intent();
    // The common mint also fails closed without a provable source.
    assert!(cas_store::create_verification_dispatch(&root, &task.id, &worker.id, &owner.id,
        chrono::Utc::now() + chrono::Duration::minutes(10)).is_err());
    assert_no_intent();
    let corrected = commit_file(repo, "work.txt", "corrected\n", "apply findings");
    task = tasks.get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(corrected.clone());
    tasks.update(&task).unwrap();
    let candidate = core.build_completion_candidate(&task, repo, "factory/w", "main").unwrap();
    let old_receipt = cas_store::build_worker_completion_receipt_in_cycle(&input, &worker.name,
        chrono::Utc::now(), task.deliverables.delivery_cycle);
    // An advanced task anchor or synthetic candidate head cannot launder
    // the rejected source inside an immutable completion receipt.
    for constructor in 0..3 {
        let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
        let result = match constructor {
            0 => cas_store::create_worker_delivery_with_dispatch(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                &worker.id, &owner.id, deadline),
            1 => cas_store::create_worker_delivery_with_dispatch_for_lease(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                &worker.id, lease.epoch, &owner.id, deadline),
            _ => cas_store::create_worker_delivery_with_dispatch_for_lease_at_repository(&root, &old_receipt, WorkerDeliveryState::AwaitingVerification,
                &worker.id, lease.epoch, &owner.id, deadline, &candidate.proof),
        };
        assert!(result.is_err(), "constructor {constructor} accepted unchanged receipt");
        assert_no_intent();
    }
}

#[tokio::test]
async fn premerge_rejection_notice_carries_findings_cas_381f() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let task = Task::new("cas-381f-fixture".into(), "Review".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch(&root, &task.id, "worker", &owner.id,
        chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap();
    let mut verdict = cas_types::Verification::new("verdict".into(), task.id.clone());
    verdict.status = VerificationStatus::Rejected;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(owner.id.clone());
    verdict.issuer_agent_id = Some(owner.id.clone());
    verdict.summary = "REJECTED: candidate loses the operator draft".into();
    verdict.dispatch_id = Some(dispatch.id.clone());
    record_supervisor_rejection(&root, &verdict, &dispatch);
    assert!(crate::mcp::tools::core::task::repeat_review::settle(&root, &task.id).unwrap().is_none());
    core.continue_premerge_after_verdict(&dispatch, verdict.status).await.unwrap();
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].prompt.contains(&verdict.summary), "supervisor needs the actual findings: {:?}", prompts[0]);
}

/// cas-7a05 replays cas-2ec7 (Nov 30): one tip approved twice woke the
/// supervisor twice. One wake per approved (task, tip, target).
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
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[verification]\nenabled=true\n").unwrap();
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

fn record_supervisor_rejection(root: &Path, verdict: &Verification, dispatch: &VerificationDispatch) {
    let mut connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let transaction = connection.transaction().unwrap();
    cas_store::add_verification_with_conn(&transaction, verdict).unwrap();
    assert!(cas_store::resolve_verification_dispatch_with_conn(
        &transaction, &dispatch.id, &dispatch.owner_agent_id, None, true,
    ).unwrap().is_some());
    transaction.commit().unwrap();
}

#[test]
fn landing_verifies_past_a_regenerated_artifact_commit_cas_7a8f() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let target = commit_file(repo, "README.md", "base\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "cas-cli/src/builtins/skills/s.md", "new\n", "delivery");
    run(repo, &["checkout", "-q", "main"]);
    run(repo, &["merge", "-q", "--no-ff", "-m", "merge delivery", "factory/w"]);
    let regenerated = commit_file(
        repo,
        "cas-cli/src/builtins/reference-history.json",
        "{}\n",
        "build(builtins): regenerate reference-history from merged history",
    );
    let tree = run(repo, &["rev-parse", &format!("{source}^{{tree}}")]);
    let candidate = Candidate {
        cas_root: repo.to_path_buf(),
        task_id: "cas-7a8f".into(),
        repository: repo.to_path_buf(),
        source_branch: "factory/w".into(),
        source_sha: source,
        target_branch: "main".into(),
        target_sha: target,
        tree,
        context_digest: String::new(),
        proof: RepositoryProofBoundary {
            peer_premerge: None,
            repository_root: String::new(),
            worktree_root: String::new(),
            head_commit: String::new(),
            state_digest: String::new(),
            target_branch: None,
            anchor_commits: Vec::new(),
        },
        preparation_ms: 0,
        inherited_supervisor_call: None,
    };
    assert_eq!(candidate.verify_landing(&regenerated), Ok(()));

    // Adversarial probe: an ordinary commit on top is still later target
    // progress, never a landing of this delivery.
    let later = commit_file(repo, "README.md", "edited\n", "unrelated");
    assert_eq!(
        candidate.verify_landing(&later),
        Err("this is subsequent target progress, not the delivery landing".to_string())
    );
}
/// cas-2c75: a merge retried after its target moved builds against the new
/// target tip; it never joins a build still running for the old one.
#[test]
fn candidate_for_a_moved_target_does_not_join_the_stale_build_cas_2c75() {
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
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let mut task = Task::new("cas-2c75".into(), "Moved target".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    core.open_task_store().unwrap().add(&task).unwrap();
    let digest = context_digest(&root, &task).unwrap();
    let stale = root.join("verification-candidates").join(bound_candidate_key(&task.id,
        &repo.canonicalize().unwrap(), "factory/w", &source, "main", &target, &digest, None).unwrap());
    // The build for the old target waits on its candidate lock.
    let held = crate::worktree::target_lock::lock_delivery_target(
        &root, repo, &format!("candidate:{}", stale.display()),
    ).unwrap();
    let first = {
        let (core, task, repo, digest) = (core.clone(), task.clone(), repo.to_path_buf(), digest.clone());
        std::thread::spawn(move || core.build_verification_candidate(&task, &repo, "factory/w", "main", digest, None))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while candidate_preparations().lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the first build never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let moved = commit_file(repo, "README.md", "moved\n", "target moves");
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(held);
    });
    let candidate = core.build_verification_candidate(&task, repo, "factory/w", "main", digest, None);
    release.join().unwrap();
    let _ = first.join().unwrap();
    assert_eq!(candidate.unwrap().target_sha, moved, "the retry joined the stale-target build");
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

struct BatchDelivery {
    _env: TestEnvGuard,
    dir: tempfile::TempDir,
    root: PathBuf,
    core: CasCore,
    task: Task,
    source: String,
    target: String,
}

/// An awaiting-merge delivery whose standard review is required in batch mode.
fn batch_delivery(id: &str) -> BatchDelivery {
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
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\nvisual_gate='delivery'\n[verification]\nenabled=true\n").unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("candidate-owner".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let mut task = Task::new(id.into(), "Slow immutable candidate".into());
    task.origin_project = Some("fixture".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
        branch: "factory/w".into(), assignee: "worker".into(), base_sha: target.clone(),
    });
    core.open_task_store().unwrap().add(&task).unwrap();
    BatchDelivery { _env: env, dir, root, core, task, source, target }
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

enum TrainOrigin { Local, Lane, DocsTip, Receipt }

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
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[verification]\nenabled = true\n").unwrap();
    if matches!(origin, TrainOrigin::Receipt) {
        std::fs::create_dir(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/landing-receipt.json"),
            r#"{"version":1,"branches":["main"],"workflow":"CI","required_jobs":["Validation"]}"#).unwrap();
    }
    commit_file(repo, "README.md", &train_readme("heading", "base"), "base");
    let lane = root.join("worktrees/worker");
    run(repo, &["worktree", "add", "-q", "-b", "factory/worker", lane.to_str().unwrap()]);
    if let Some(path) = also_delivered {
        if matches!(origin, TrainOrigin::DocsTip) {
            commit_file(&lane, path, "delivered too\n", "code before docs");
        } else {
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
    if matches!(origin, TrainOrigin::Local) {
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
    let mut verdict = Verification::new("ver-approved".into(), dispatch.task_id.clone());
    verdict.status = VerificationStatus::Approved;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(approver.to_string());
    verdict.issuer_agent_id = Some(approver.to_string());
    verdict.dispatch_id = Some(dispatch.id.clone());
    record_supervisor_rejection(root, &verdict, dispatch);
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

/// cas-e4d3 (AC4): lane A lands on main while lane B's merge is queued on its
/// review: while that review is still pending (AC2), after its approval queued
/// the merge, or while B's continuation, its approval already checked against
/// the old main, waits for the target lock that lane A's merge holds. A move
/// that leaves B's delivered patch unchanged keeps B's review, and the queued
/// merge lands on the moved main with no second review. cas-9888: an edit far
/// from the delivered lines carries even in the delivered file. Only a move
/// that changes the delivered patch (an edit inside its three-line context,
/// or main taking part of it) or conflicts with it retires the review, with
/// one notice. A move whose re-check cannot be measured (main's generator
/// fails) holds the merge and keeps the approval.
#[test]
fn approved_delivery_carries_only_across_disjoint_main_commits_cas_4045() {
    #[derive(Debug, PartialEq)]
    enum Lands { BeforeVerdict, Queued, AtTargetLock }
    use Lands::*;
    enum Expect { Carries, Retired, Held }
    use Expect::*;
    for (edit, lands, expect) in [
        ("sibling", AtTargetLock, Carries), ("sibling", BeforeVerdict, Carries), ("far", Queued, Carries),
        ("near", Queued, Retired), ("near", AtTargetLock, Retired), ("taken", Queued, Retired),
        ("conflict", AtTargetLock, Retired), ("broken", Queued, Held), ("broken", AtTargetLock, Held),
    ] {
        let case = format!("{edit} lands {lands:?}");
        let delivery = train_delivery("main", None, (edit == "taken").then_some("CHANGES.md"));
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
            Retired => {
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Invalidated, "{case}: {outcome}");
            assert_eq!(run(repo, &["rev-parse", "main"]), moved, "{case}: nothing lands");
            assert!(!audit.exists());
            let retired = "approved the delivery but was retired because its delivery, target or review context changed, so its queued merge was dropped";
            assert!(outcome.contains(retired), "{case}: {outcome}");
            let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
                "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0",
                [dispatch.id.as_str(), retired], |row| row.get(0)).unwrap();
            assert_eq!(told, 1, "{case}: the owner is told once");
            if edit == "conflict" {
                assert_eq!(latest.id, dispatch.id, "a conflict returns the delivery; no review can run yet");
                continue;
            }
            assert_ne!(latest.id, dispatch.id);
            assert!(outcome.contains(&format!("Review {} replaced it", latest.id)), "{outcome}");
            let fresh = original_candidate_for_dispatch(&root, &latest).unwrap().unwrap();
            assert_eq!(fresh.target_sha, moved);
            let mut repaired = task.clone();
            repaired.notes.push_str(cas_store::REQUEST_CHANGES_AUDIT_PREFIX);
            let review = review_scope::inputs(&core, &repaired, parent.as_ref(), &latest).unwrap();
            assert_eq!(review["mode"], "full");
            assert_eq!(review["reason"], "target_scope_changed", "GH #2930 keeps an overlapping advance full");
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

/// GH #2930 (cas-ac74 R3): the worker merged a disjoint main advance between
/// review rounds, and the request-changes review fell back to a full review
/// with main's files in its delta. The delta now covers only the delivery's
/// own paths, both sides of a rename and non-ASCII names, and its consumer
/// search reads only source code; a new worker module still needs a full
/// review. cas-db7e: that full correction keeps the prior findings, and the
/// delta names only the declarations the repair touched, spanning where
/// clauses and ignoring declarations quoted in strings.
#[test]
fn delta_review_survives_a_disjoint_target_merge_gh_2930() {
    for new_module in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[verification]\nenabled = true\n").unwrap();
        // Only src/consumer.rs calls the delivered symbol; the rest mention it.
        for (path, body) in [("docs/plan.md", "Call apply_policy.\n"), ("docs/snippet.rs", "apply_policy();\n"),
            ("notes.txt", "apply_policy\n"), ("Cargo.lock", "# apply_policy\n"),
            (".claude/hooks/guard.sh", "apply_policy\n"), ("RELEASE_NOTES.generated.ts", "export const note = \"apply_policy\";\n")]
        {
            let file = repo.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        commit_file(repo, "src/consumer.rs", "fn run() { apply_policy(); }\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        std::fs::create_dir_all(repo.join("src/review")).unwrap();
        std::fs::write(repo.join("src/review/café.rs"),
            "pub fn cafe_menu<T>() -> u8\nwhere\n    T: Copy,\n{\n    1\n}\npub fn data() {}\nfn helper() -> &'static str { \"pub fn listed() {}\" }\n").unwrap();
        commit_file(repo, "src/review/policy.rs", "pub fn apply_policy() -> u8 {\n    1\n}\n", "delivery");
        run(repo, &["checkout", "-q", "main"]);
        env.set("CAS_ROOT", &root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        let mut task = Task::new("cas-2930".into(), "Delta review".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        core.open_task_store().unwrap().add(&task).unwrap();
        // Review the branch tip and request changes.
        let round = |task: &Task, name: &str| {
            let candidate = core.build_verification_candidate_sync(task, repo, "factory/worker", "main",
                context_digest(&root, task).unwrap(), None).unwrap();
            let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, &owner.id, &owner.id,
                &cas_types::VerificationProofBoundary::task_at(candidate.proof),
                chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            let review = review_scope::inputs(&core, task, None, &dispatch).unwrap();
            let mut verdict = Verification::new(format!("ver-{name}"), task.id.clone());
            verdict.status = VerificationStatus::Rejected;
            verdict.provenance = VerificationProvenance::SupervisorDirect;
            verdict.agent_id = Some(owner.id.clone());
            verdict.issuer_agent_id = Some(owner.id.clone());
            verdict.dispatch_id = Some(dispatch.id.clone());
            verdict.issues.push(cas_types::VerificationIssue::new("src/review/café.rs".into(), "correctness".into(), "Wrong menu".into()));
            record_supervisor_rejection(&root, &verdict, &dispatch);
            review
        };
        assert_eq!(round(&task, "first"), serde_json::json!({"mode":"full", "reason":"first_review"}));
        commit_file(repo, "other/module.rs", "pub fn unrelated() {}\n", "another delivery lands");
        run(repo, &["checkout", "-q", "factory/worker"]);
        run(repo, &["merge", "-q", "--no-edit", "main"]);
        if new_module {
            commit_file(repo, "src/extra/new.rs", "pub fn added() {}\n", "new module");
        }
        run(repo, &["mv", "src/review/policy.rs", "src/review/rules.rs"]);
        commit_file(repo, "src/review/café.rs",
            "pub fn cafe_menu<T>() -> u8\nwhere\n    T: Copy,\n{\n    7 // repaired\n}\npub fn data() {}\nfn helper() -> &'static str { \"pub fn listed() -> u8 {}\" }\n",
            "requested change");
        run(repo, &["checkout", "-q", "main"]);
        task.notes.push_str(cas_store::REQUEST_CHANGES_AUDIT_PREFIX);
        let review = round(&task, "second");
        if new_module {
            assert_eq!(review["reason"], "modules_changed", "{review}");
            assert_eq!(review["prior_blocking_findings"][0]["problem"], "Wrong menu", "{review}");
            let unbound = cas_store::create_verification_dispatch_bound(&root, &task.id, &owner.id, &owner.id,
                &cas_types::VerificationProofBoundary::task(), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            let review = review_scope::inputs(&core, &task, None, &unbound).unwrap();
            assert_eq!((&review["reason"], &review["prior_blocking_findings"][0]["problem"]),
                (&serde_json::json!("no_source_boundary"), &serde_json::json!("Wrong menu")), "{review}");
            continue;
        }
        assert_eq!(review["mode"], "delta", "{review}");
        let diff = review["diff"].as_str().unwrap();
        assert!(diff.contains("rename from src/review/policy.rs") && diff.contains("repaired")
            && !diff.contains("other/module.rs"), "{diff}");
        assert_eq!(review["consumer_candidates"], serde_json::json!(["src/consumer.rs"]));
        assert_eq!(review["consumer_symbols"], serde_json::json!(["apply_policy", "cafe_menu", "policy", "rules"]));
    }
}

/// cas-aa157: a faithful replay of the five-round loop from ver-546c961e3282
/// to ver-bbed1145282a. Each repair added code, and the next review raised a
/// new edge in it. Three of those edges needed a dependency outage. A repair
/// review now blocks only on a likely finding on a line a repair commit wrote,
/// a restated prior blocker at its carried line, or a labelled regression.
/// Lines are candidate lines: main drift merged in between rounds shifts them
/// and never counts as repair. Every other finding is a known limit that the
/// next review receives. The loop ends at round three.
#[test]
fn repair_review_blocks_only_repaired_code_or_regressions_cas_aa157() {
    use crate::mcp::tools::core::workflow::verification_tools::review_content;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[verification]\nenabled = true\n").unwrap();
    let lines = |header: &str, edits: &[(usize, &str)]| header.to_owned() + &(1..=40).map(|n| edits.iter()
        .find(|(line, _)| *line == n).map_or(format!("const l{n} = {n};\n"), |(_, text)| format!("{text}\n"))).collect::<String>();
    commit_file(repo, "src/detect.ts", &lines("", &[]), "base");
    let commit_detect = |header: &str, edits: &[(usize, &str)], message: &str| {
        run(repo, &["checkout", "-q", "factory/worker"]);
        commit_file(repo, "src/detect.ts", &lines(header, edits), message);
        run(repo, &["checkout", "-q", "main"]);
    };
    run(repo, &["checkout", "-q", "-b", "factory/worker"]);
    commit_file(repo, "src/service.ts", &lines("", &[]), "service");
    let delivered = (10, "const l10 = total(10);");
    commit_detect("", &[delivered], "delivery");
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.set_agent_id_for_testing(owner.id.clone());
    let tasks = core.open_task_store().unwrap();
    let mut task = Task::new("cas-aa157".into(), "Correct duplicate totals".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    tasks.add(&task).unwrap();
    let dispatch = |task: &Task| {
        let candidate = core.build_verification_candidate_sync(task, repo, "factory/worker", "main",
            context_digest(&root, task).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task_at(candidate.proof),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let review = review_scope::inputs(&core, task, None, &dispatch).unwrap();
        (dispatch, review)
    };
    let likely = serde_json::json!({"severity":"money", "reach":"secondary", "repro":"scan the merged pair; the total is wrong"});
    let outage = serde_json::json!({"severity":"money", "reach":"secondary", "likelihood":"needs_outage",
        "repro":"disable the payment mirror, then scan"});
    let regression = serde_json::json!({"severity":"money", "reach":"secondary", "repro":"scan the merged pair",
        "regression":"repair 2 returns an empty mirror, which service.ts:20 sums"});
    let finding = |file: &str, line: u32, category: &str, problem: &str, triage: &serde_json::Value| serde_json::json!({
        "file":file, "line":line, "category":category, "severity":"blocking", "impact":"correctness",
        "problem":problem, "triage":triage});
    // The request names no dispatch, as a daemon-owned verifier's does; the
    // handler judges it against the dispatch it resolves.
    let judge = |dispatch: &VerificationDispatch, summary: &str, issues: &[serde_json::Value]| {
        let request = serde_json::json!({"task_id":"cas-aa157", "status":"rejected",
            "summary":summary, "issues":serde_json::to_string(issues).unwrap()});
        let verdict = review_content(&core, &serde_json::from_value(request).unwrap(), Some(dispatch)).unwrap();
        let severities: Vec<_> = verdict.issues.iter().map(|issue| issue.severity).collect();
        (verdict, severities)
    };
    let record = |dispatch: &VerificationDispatch, mut verdict: Verification, id: &str| {
        verdict.id = id.into();
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id.clone());
        record_supervisor_rejection(&root, &verdict, dispatch);
    };
    use cas_types::{IssueSeverity::{Blocking, Warning}, VerificationStatus::{Approved, Rejected}};
    let verified = "AC1: VERIFIED";

    // Round 1, the whole-flow review: the likely money defect blocks; an
    // outage-only edge is a known limit even on the first review.
    let (first, review) = dispatch(&task);
    assert_eq!(review, serde_json::json!({"mode":"full", "reason":"first_review"}));
    let (verdict, severities) = judge(&first, verified, &[
        finding("src/detect.ts", 5, "correctness", "A paid order still counts as open", &likely),
        finding("src/service.ts", 25, "error_handling", "An unavailable mirror hides payments", &outage)]);
    assert_eq!((verdict.status, severities), (Rejected, vec![Blocking, Warning]));
    assert!(verdict.summary.starts_with("Known limits: 1 finding(s)"), "{}", verdict.summary);
    record(&first, verdict, "ver-60b1dd7e5097");
    let mut stored = tasks.get(&task.id).unwrap();
    stored.notes.push_str(cas_store::REQUEST_CHANGES_AUDIT_PREFIX);
    tasks.update(&stored).unwrap();
    task = stored;

    // Round 2 (ver-546c961e3282): a likely edge on the line the repair
    // rewrote still blocks. A distinct edge on the adjacent, unchanged line
    // does not, even in the same category.
    let repair = (5, "const l5 = paid(5);");
    commit_detect("", &[delivered, repair], "repair 1");
    let (second, review) = dispatch(&task);
    assert_eq!(review["mode"], "delta", "{review}");
    assert_eq!(review["known_limits"][0]["problem"], "An unavailable mirror hides payments", "{review}");
    let (verdict, severities) = judge(&second, verified, &[
        finding("src/detect.ts", 5, "correctness", "A reopened invoice stays paid", &likely),
        finding("src/detect.ts", 6, "correctness", "Refunds still count as paid", &likely)]);
    assert_eq!((verdict.status, severities), (Rejected, vec![Blocking, Warning]));
    assert!(verdict.summary.starts_with("Known limits: 1 finding(s)"), "{}", verdict.summary);
    record(&second, verdict, "ver-546c961e3282");

    // Main drift: two header lines land on main and the branch merges them,
    // so every line below moves down two in the round-3 candidate.
    let header = "// totals v2\n// owner: billing\n";
    commit_file(repo, "src/detect.ts", &lines(header, &[]), "main drift");
    run(repo, &["checkout", "-q", "factory/worker"]);
    run(repo, &["merge", "-q", "--no-edit", "main"]);
    run(repo, &["checkout", "-q", "main"]);
    // Round 3 (ver-a9f90949fa9f): the repair adds an outage fallback at old
    // line 30, candidate line 32. Before cas-aa157 this round and two more
    // rejected on outage edges.
    commit_detect(header, &[delivered, repair, (30, "const l30 = mirror() ?? [];")], "repair 2");
    let (third, review) = dispatch(&task);
    assert_eq!(review["prior_blocking_findings"][0]["problem"], "A reopened invoice stays paid", "{review}");
    let limits: Vec<_> = review["known_limits"].as_array().unwrap().iter()
        .map(|limit| limit["problem"].as_str().unwrap()).collect();
    assert_eq!(limits, ["Refunds still count as paid", "An unavailable mirror hides payments"], "{review}");
    let (verdict, severities) = judge(&third, verified, &[
        finding("src/detect.ts", 32, "error_handling", "An unavailable mirror reads as no payments", &outage),
        finding("src/detect.ts", 8, "correctness", "Refunds still count as paid", &likely)]);
    assert_eq!((verdict.status, severities, verdict.blocking_count()), (Approved, vec![Warning, Warning], 0));
    assert!(verdict.summary.starts_with("Known limits: 2 finding(s)"), "{}", verdict.summary);
    let file_only = serde_json::json!({"file":"src/detect.ts", "category":"correctness", "severity":"blocking",
        "impact":"correctness", "problem":"Totals ignore credit notes", "triage":likely});
    for (summary, issue, status, severity) in [
        // A distinct edge on the unchanged line next to the repair, same category: a known limit.
        (verified, finding("src/detect.ts", 33, "correctness", "The mirror cache never expires", &likely), Approved, Warning),
        // A line main drift wrote is not a repair line.
        (verified, finding("src/detect.ts", 1, "correctness", "The header names the wrong owner", &likely), Approved, Warning),
        // A finding with no line has no changed line to point at: a known limit.
        (verified, file_only, Approved, Warning),
        // The prior blocker restated at its line carried into this candidate (5 + 2): still blocks.
        (verified, finding("src/detect.ts", 7, "correctness", "A reopened invoice stays paid", &likely), Rejected, Blocking),
        // The same problem at another, unchanged line is another occurrence, not the prior blocker.
        (verified, finding("src/detect.ts", 20, "correctness", "A reopened invoice stays paid", &likely), Approved, Warning),
        // A likely edge on the line the repair wrote blocks.
        (verified, finding("src/detect.ts", 32, "correctness", "The fallback drops the last order", &likely), Rejected, Blocking),
        // Unchanged code blocks only when labelled a regression with evidence.
        (verified, finding("src/service.ts", 20, "correctness", "Report totals skip merged deals", &regression), Rejected, Blocking),
        // A NOT VERIFIED criterion still rejects.
        ("AC1: NOT VERIFIED - totals still include paid orders",
            finding("src/service.ts", 20, "correctness", "Report totals skip merged deals", &likely), Rejected, Warning),
    ] {
        let (verdict, severities) = judge(&third, summary, &[issue.clone()]);
        assert_eq!((verdict.status, severities), (status, vec![severity]), "{issue}");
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
    // cas-89f0: the receipt credits the hand-off, not a merge nobody ran here.
    assert_eq!(approval_receipt(&root, "handed-off", &dispatch).map(|receipt| receipt["handed_off_by"].clone()),
        Some(serde_json::json!("owner")));
    assert_eq!(approval_receipt(&root, "approved", &dispatch), None);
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

/// Dec 16, 11:33 AM ET (cas-89f0): a context respawn retired the train
/// owner while its review ran. The approval merged as that retired owner and
/// G-113 refused it although the respawned supervisor was live; the operator
/// merged by hand. MCP shutdown deletes the row (`release_backend_tasks`);
/// `unregister=false` keeps the shut-down row. Returns the live supervisor
/// registered in `session` after the respawn.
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

fn landed(repo: &Path, source: &str, target: &str) -> bool {
    Command::new("git").current_dir(repo).args(["merge-base", "--is-ancestor", source, target])
        .status().unwrap().success()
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
/// when the owner's ID is live again in another factory session.
#[test]
fn approved_merge_runs_as_the_respawned_supervisor_cas_89f0() {
    for (unregister, reused) in [(true, false), (false, false), (true, true)] {
        let case = format!("unregister={unregister} reused={reused}");
        // The respawned supervisor records the approval of the review its predecessor dispatched.
        let ApprovedTrainDelivery { _env, dir, root, core, source, dispatch, .. } =
            approved_train_delivery_for("epic/train", Some("train-factory"), |root| {
                let live = respawn_train_owner(root, "train-factory", unregister);
                if reused {
                    reuse_owner_id(root, "other-factory");
                }
                Some(live.id)
            });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let detail = runtime.block_on(automatic::approved(&core, &dispatch)).unwrap();
        assert!(landed(dir.path(), &source, "epic/train"), "{case}: {detail}");
        let payload = approval_receipt(&root, "approved", &dispatch).unwrap();
        assert_eq!((&payload["requested_by"], &payload["executed_by"]),
            (&serde_json::json!("owner"), &serde_json::json!("owner-respawned")), "{case}: {payload}");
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

/// GH #2106: a retry after a failed candidate preparation builds again and
/// fails again, but its notice reused the first failure's key, so the queue
/// dropped it and the retry's "continues in the background" never resolved.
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
fn walk_pinned_at_another_tasks_candidate_commit_resolves_without_candidate_cas_8d357() {
    let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery("cas-8d35");
    let repo = dir.path();
    let digest = context_digest(&root, &task).unwrap();
    let candidate = core.build_verification_candidate_sync(
        &task, repo, "factory/w", "main", digest, None,
    ).unwrap();
    let mut walk = Task::new("cas-8d36".into(), "Batch QA walk".into());
    walk.execution_note = Some("no-code".into());
    walk.status = cas_types::TaskStatus::InProgress;
    core.open_task_store().unwrap().add(&walk).unwrap();
    let code = Task::new("cas-8d37".into(), "Code delivery".into());
    core.open_task_store().unwrap().add(&code).unwrap();
    let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
    let pinned = repository_proof::pin_repository_proof_to_head(&candidate.proof).unwrap();
    let walk_dispatch = cas_store::create_verification_dispatch_bound(
        &root, &walk.id, "candidate-owner", "candidate-owner",
        &cas_types::VerificationProofBoundary::task_at(pinned.clone()), deadline, false,
    ).unwrap();
    let code_dispatch = cas_store::create_verification_dispatch_bound(
        &root, &code.id, "candidate-owner", "candidate-owner",
        &cas_types::VerificationProofBoundary::task_at(pinned), deadline, false,
    ).unwrap();

    assert_eq!(candidate_for_dispatch(&root, &walk_dispatch), Ok(None));
    assert!(candidate_for_dispatch(&root, &code_dispatch).is_err());
    core.verify_premerge_promotion(&walk, &walk_dispatch, "ver-walk", repo, "main").unwrap();
    let review = review_scope::inputs(&core, &walk, None, &walk_dispatch).unwrap();
    assert_eq!(review["mode"], "full");

    let agents = core.open_agent_store().unwrap();
    let mut owner = agents.get("candidate-owner").unwrap();
    owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    agents.update(&owner).unwrap();
    let owner = agents.get("candidate-owner").unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    conn.execute("UPDATE verification_dispatches SET deadline_at=?2 WHERE id=?1",
        rusqlite::params![walk_dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()]).unwrap();
    cas_store::timeout_verification_dispatch(&root, &walk.id, chrono::Utc::now()).unwrap().unwrap();
    let reissued = cas_store::recover_expired_dead_verifier_dispatch(
        &root, &walk_dispatch.id, &owner, None, chrono::Utc::now(),
    ).unwrap();
    assert_eq!(reissued.state, cas_types::VerificationDispatchState::Pending);
    let replacement = cas_store::claim_verification_dispatch_bound(
        &root, &walk_dispatch.id, "candidate-owner", "replacement-verifier", "replacement-capability",
    ).unwrap();
    assert_eq!(replacement.repository, walk_dispatch.repository);
    automatic::prompt(&core, &walk, &replacement).unwrap();
    let mut verdict = cas_types::Verification::approved("ver-replacement".into(), walk.id.clone(), "Walk evidence verified".into());
    verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some("candidate-owner".into());
    verdict.issuer_agent_id = verdict.agent_id.clone();
    verdict.dispatch_id = Some(replacement.id.clone());
    use cas_store::VerificationStore;
    cas_store::SqliteVerificationStore::open(&root).unwrap().add(&verdict).unwrap();
    cas_store::resolve_verification_dispatch_with_conn(&conn, &replacement.id, "candidate-owner", None, true).unwrap();
    assert_eq!(cas_store::get_verification_dispatch(&root, &replacement.id).unwrap().state,
        cas_types::VerificationDispatchState::Resolved);

    let own = cas_store::create_verification_dispatch_bound(
        &root, &task.id, "candidate-owner", "candidate-owner",
        &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()), deadline, false,
    ).unwrap();
    assert_eq!(candidate_for_dispatch(&root, &own).unwrap().unwrap().task_id, task.id);
    let mut forged = own.clone();
    forged.repository.as_mut().unwrap().state_digest = "0".repeat(64);
    assert!(candidate_for_dispatch(&root, &forged).is_err());

    let manifest = candidate.directory().unwrap().join("candidate.json");
    let mut corrupt = candidate.clone();
    corrupt.target_sha = "0".repeat(40);
    std::fs::write(&manifest, serde_json::to_vec(&corrupt).unwrap()).unwrap();
    assert!(candidate_for_dispatch(&root, &walk_dispatch).is_err());
}

/// cas-02d0: a finished background candidate starts its pre-merge review
/// itself; a delivery that moved meanwhile gets none, and a review that
/// cannot start is reported rather than dropped.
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

/// cas-fb3b (cas-4aaf, cas-5e11, cas-c593, cas-b8a0) and cas-1b38: the verifier raised a
/// supervisor call for missing visual evidence while a published strict batch walk had seen
/// the same rendered surface. The walk is found by the identity of the build it walked, which
/// the receipt names: its own anchor plus the base would drop the other lanes of the stack.
/// A rendered file that moved on main since the walk, or a delivery reworked since, is a
/// different surface, which the walk did not see.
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

/// cas-a70e: the strict visual bundle of a rendered delivery exists only after approval, when the
/// merge gate demands its production walk. A branch with that gate hands the verifier the walk as
/// the owner of the visual evidence; a branch without it still owes the bundle or a waiver.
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
        assert_eq!(context["qa"]["rendered_surface"], owned.map_or(serde_json::Value::Null, |_| true.into()), "{name}");
        assert_eq!(context["qa"]["visual_evidence_present"], false, "{name}");
        assert_eq!(context["qa"]["production_walk_owns_visual_evidence"], owned.unwrap_or(false), "{name}");
    }
}

/// cas-5e11: the verifier rejected a tip the worker had already replaced with a fix. That
/// verdict reviewed a superseded delivery, so the current tip is reviewed instead; a tip
/// with the same effect keeps its verdict.
#[tokio::test]
async fn rejection_of_a_superseded_tip_redispatches_cas_fb3b() {
    for (name, superseded) in [("fixed", true), ("synced", false)] {
        let BatchDelivery { _env, dir, root, core, task, .. } = batch_delivery(&format!("cas-fb3b-{name}"));
        let repo = dir.path();
        let candidate = core.build_verification_candidate_sync(&task, repo, "factory/w", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        run(repo, &["checkout", "-q", "factory/w"]);
        let moved = if superseded {
            commit_file(repo, "work.txt", "fixed\n", "fix")
        } else {
            run(repo, &["commit", "--allow-empty", "-qm", "sync"]);
            run(repo, &["rev-parse", "HEAD"])
        };
        run(repo, &["checkout", "-q", "main"]);
        let tasks = core.open_task_store().unwrap();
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
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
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

    // cas-cf53: a queued merge has one outcome, decided by one claim, whichever approval starts first.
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
        let _ = service.call_with_deadline_and_grace("factory", arguments.as_object(),
            std::time::Duration::from_secs(5), std::time::Duration::ZERO, preparing).await;
        service.tool_work.wait_idle().await;
        assert_eq!(held_allows_trunk(&root, "cas-e5de"), allow_trunk, "a hold before any dispatch exists keeps the latest call's allow_trunk");
    }
}

/// cas-ded57: replay parallel top-of-map insertions through factory's manager,
/// including its merge-tree preflight, before the real merge installs a driver.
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
    [ "$prev" = --model ] && [ "$arg" = gemini-4-neon-xhigh ] && has_model=1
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
printf '%s\n' '{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-neon-xhigh"}}'
printf '%s\n' '{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE"}}'
printf '%s\n' '{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Reviewed.\n```json\n{\"status\":\"approved\",\"summary\":\"Agy verdict recorded\",\"confidence\":0.95,\"files_reviewed\":\"automatic.rs\",\"issues\":\"[]\"}\n```\n"}}'
"#,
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
    assert_eq!(verdict.summary, "Agy verdict recorded");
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
    assert!(automatic::waiting_on_exhausted_accounts(&spent_verdict));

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
    assert_eq!(fallback_verdict.summary, "Claude fallback verdict");

    std::fs::remove_file(&agy_bin).unwrap();
    crate::account_selection::mark_exhausted(&claude_home, chrono::Utc::now()).unwrap();
    let (task_missing_agy, dispatch_missing_agy) = make_dispatch("cas-3c8b-missing-agy", Some(&agy_worker.name));
    std::fs::write(&log, "").unwrap();
    automatic::launch_local(&core, &task_missing_agy, &dispatch_missing_agy).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    let missing_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch_missing_agy.id).unwrap().unwrap();
    assert_eq!(missing_verdict.status, VerificationStatus::SupervisorCall);
    assert!(automatic::waiting_on_exhausted_accounts(&missing_verdict));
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
    *gemini-4-neon-xhigh*) ;;
    *) echo "missing model in AGY_LLM_GATEWAY_MODELS=$AGY_LLM_GATEWAY_MODELS" >&2; exit 2 ;;
esac
for arg in "$@"; do
    case "$arg" in
        --effort|--effort=*) echo "forbidden --effort" >&2; exit 2 ;;
    esac
done
printf '%s\n' '{"event":"result","result":{"conversation_id":"gw1","status":"SUCCESS","response":"{\"status\":\"approved\",\"summary\":\"Gateway Agy verdict\",\"confidence\":0.95,\"files_reviewed\":\"automatic.rs\",\"issues\":\"[]\"}\n"}}'
"#,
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
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let body = r#"{"data":[{"id":"claude-opus-5-5"},{"id":"gpt-6.3-astra"},{"id":"gemini-4-neon"},{"id":"gemini-4-neon-xhigh"}]}"#;
        while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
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
        assert_eq!(verdict.summary, expected_summary, "{id}");
        assert!(!automatic::waiting_on_exhausted_accounts(&verdict), "{id}");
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

/// Dec 16 (cas-6eb5): an approved dispatch for tip A with an armed CI-retry
/// must retire without attempting any merge once `factory_branch_anchor`
/// advances to tip B, emitting one notice stating the approval was for
/// superseded tip A (never "The approval stands").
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
            ci_rerun: Vec::new(),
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
