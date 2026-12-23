//! `premerge_verification` tests that need nothing from the `cas` application.

use std::path::PathBuf;
use cas_types::{
    RepositoryProofBoundary, Task, Verification, VerificationDispatch, VerificationProvenance,
    VerificationStatus,
};
use crate::CasCore;
use crate::tools::core::task::lifecycle::repository_proof;
use crate::tools::core::workflow::premerge_verification::{
    Candidate,
    automatic,
    bound_candidate_key,
    candidate_for_dispatch,
    candidate_preparations,
    context_digest,
    git,
    inherited_supervisor_call_for_candidate,
    review_scope,
};
use crate::test_env_guard::TestEnvGuard;
use crate::test_fixtures::premerge_verification::*;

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
        assert_eq!(round(&task, "first")["reason"], "first_review");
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
    use crate::tools::core::workflow::verification_tools::review_content;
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
        let request = serde_json::json!({"task_id":"cas-aa157", "coverage":r#"{"task goal":"findings"}"#, "status":"rejected",
            "approach":r#"{"stands":true, "why":"only slips remain", "simplest":"sum each pair once"}"#, "summary":summary, "issues":serde_json::to_string(issues).unwrap()});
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
    assert_eq!(review["reason"], "first_review");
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
