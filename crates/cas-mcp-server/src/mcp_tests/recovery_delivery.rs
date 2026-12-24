//! `recovery_delivery` tests that need nothing from the `cas` application.

use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Task, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;
use crate::CasCore;
use crate::tools::TaskCloseRequest;
use crate::tools::core::task::lifecycle::close_ops::commit_identity::task_commit_identity_in_repo;
use crate::tools::core::task::lifecycle::close_ops::task_attribution;
use crate::test_fixtures::recovery_delivery::*;

/// cas-8144: a follow-up task's lane fast-forwarded onto a commit whose
/// subject names the original task refused close and merge; only
/// cancel-and-recreate escaped. A logged-in supervisor's merge_source grant,
/// made through the real handler on the syncing store, adopts that commit.
/// Work stacked after the grant is still judged by its own subject.
#[tokio::test]
async fn merge_source_adopts_fast_forwarded_foreign_named_commit_cas_8144() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture_with_surface(&mut env, "note.txt", false);
    let repo = f.dir.path();
    let cas_dir = repo.join(".cas");
    crate::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:9".into(), token: Some("fixture-token".into()),
        team_id: Some("team-1".into()), ..Default::default()
    }.save_to_cas_dir(&cas_dir).unwrap();
    let tasks = open_task_store(&cas_dir).unwrap();
    git(&f.worker_path, &["reset", "-q", "--hard", "main"]);
    let base = git(repo, &["rev-parse", "main"]);
    std::fs::write(f.worker_path.join("fix.rs"), "fix\n").unwrap();
    git(&f.worker_path, &["add", "fix.rs"]);
    git(&f.worker_path, &["commit", "-qm", "fix(commander): repair the board (cas-e1db)"]);
    let moved = git(&f.worker_path, &["rev-parse", "HEAD"]);

    let mut task = tasks.get(TASK).unwrap();
    task.deliverables.parked_branch = None;
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: BRANCH.into(), base_sha: base,
    });
    tasks.update(&task).unwrap();
    assert!(task_attribution::started_delivery(repo, &task).is_err());

    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = CasCore::with_daemon(cas_dir.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    supervisor.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest { class_audit: None,
        id: TASK.into(),
        reason: format!("Follow-up delivers the original fix merge_source={moved}"),
    })).await.unwrap();
    let granted = tasks.get(TASK).unwrap();
    assert_eq!(granted.status, TaskStatus::InProgress);
    let delivery = task_attribution::started_delivery(repo, &granted).unwrap().unwrap();
    assert_eq!(delivery.commits, vec![moved.clone()]);
    let identity = task_commit_identity_in_repo(repo, &granted, None).unwrap();
    assert!(!task_attribution::commit_claims_another_task(repo, &moved, &identity));

    std::fs::write(f.worker_path.join("other.rs"), "other\n").unwrap();
    git(&f.worker_path, &["add", "other.rs"]);
    git(&f.worker_path, &["commit", "-qm", "fix(cas-dddd): unrelated delivery"]);
    assert!(task_attribution::started_delivery(repo, &granted).is_err());
}

/// cas-9184: a close of a batch lane (four merged factory tips, each side
/// carrying other tasks' commits, every lane merge granted) re-walked the whole
/// delivery from each gate and spawned the same `merge-base --is-ancestor`
/// probe hundreds of times, so G-55 outlived the close budget. Inside a close
/// each pair is asked once: later walks spawn nothing.
#[test]
fn batch_lane_with_four_merged_tips_asks_git_each_ancestry_pair_once_cas_9184() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture_with_surface(&mut env, "note.txt", false);
    let repo = f.dir.path();
    let worker = &f.worker_path;
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    git(worker, &["reset", "-q", "--hard", "main"]);
    let base = git(repo, &["rev-parse", "main"]);
    let mut grants = Vec::new();
    for lane in 0..4 {
        let side = format!("factory/side-{lane}");
        git(worker, &["switch", "-q", "-c", &side, &base]);
        for part in 0..3 {
            let file = format!("lane{lane}-{part}.txt");
            std::fs::write(worker.join(&file), "work\n").unwrap();
            git(worker, &["add", &file]);
            git(worker, &["commit", "-qm", &format!("fix(cas-{lane}a{part}b): lane {lane} part {part}")]);
        }
        git(worker, &["switch", "-q", BRANCH]);
        git(worker, &["merge", "-q", "--no-ff", &side, "-m", &format!("merge lane {lane}")]);
        grants.push(git(worker, &["rev-parse", "HEAD"]));
    }

    let mut task = tasks.get(TASK).unwrap();
    task.deliverables.parked_branch = None;
    let work_target = task.deliverables.work_target.clone().unwrap();
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: work_target.clone(),
        assignee: WORKER.into(),
        branch: BRANCH.into(),
        base_sha: base,
    });
    task.deliverables.authorized_merge_sources = grants
        .into_iter()
        .map(|commit| cas_types::AuthorizedMergeSource {
            commit,
            supervisor_id: "supervisor-session".into(),
            work_target: work_target.clone(),
        })
        .collect();
    tasks.update(&task).unwrap();

    let walk = || {
        let before = crate::git_evidence::ancestry_probes();
        task_attribution::started_delivery(repo, &task).unwrap();
        crate::git_evidence::ancestry_probes() - before
    };
    // Control: without a memo every walk pays for every pair again.
    let (cold, repeated) = (walk(), walk());
    assert!(cold > 12, "the batch walk asks about its side commits: {cold}");
    assert_eq!(repeated, cold, "no memo, so a second walk costs the same");

    let memo = crate::git_evidence::ReadMemo::default();
    let _scope = memo.enter();
    let (first, again) = (walk(), walk());
    assert!(first < cold, "the first walk asks each distinct pair once: {first} of {cold}");
    assert_eq!(again, 0, "a later gate's walk of the same delivery spawns no probe");
}

#[tokio::test]
async fn recovery_close_rejects_foreign_checkout_before_rebinding_cas_c6e1() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    git(
        &f.worker_path,
        &["checkout", "-q", "-b", "factory/another-worker"],
    );
    let output = close_output(&f).await;
    assert!(
        output.contains("PRE-CLOSE HOOK CONTEXT REJECTED"),
        "{output}"
    );
    let cas_dir = f.dir.path().join(".cas");
    let task = open_task_store(&cas_dir).unwrap().get(TASK).unwrap();
    assert_eq!(task.status, TaskStatus::InProgress, "{output}");
    assert_eq!(task.deliverables.parked_branch.as_deref(), Some(OLD_BRANCH));
    assert_eq!(
        task.deliverables.factory_branch_anchor.as_deref(),
        Some(f.predecessor.as_str())
    );
    assert!(task.deliverables.handoff_branches.is_empty());
}

/// cas-6c33 (GH2254, GH2280; cas-ff85's vdispatch-e726ab4b): a peer
/// machine's lane was never pushed here, the worker's checkout is elsewhere
/// and the supervisor's checkout sits on a stale `main`. The supervisor's
/// no-delivery close must bind the target tip, never that checkout HEAD.
#[tokio::test]
async fn peer_lane_no_delivery_close_binds_target_not_checkout_head_cas_6c33() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture_with_surface(&mut env, "note.txt", false);
    let repo = f.dir.path();
    let root = repo.join(".cas");
    let tasks = open_task_store(&root).unwrap();
    let target = git(repo, &["rev-parse", "main"]);
    let mut task = start_on_lane(tasks.as_ref(), &target);
    task.notes = "no changelog: disposable fixture".into();
    tasks.update(&task).unwrap();
    git(repo, &["worktree", "remove", "--force", f.worker_path.to_str().unwrap()]);
    git(repo, &["branch", "-q", "-D", BRANCH, OLD_BRANCH]);
    git(repo, &["update-ref", "-d", &format!("refs/remotes/origin/{BRANCH}")]);
    git(repo, &["update-ref", "refs/remotes/origin/main", &target]);
    git(repo, &["reset", "-q", "--hard", "main~1"]);
    let checkout_head = git(repo, &["rev-parse", "HEAD"]);
    let config = root.join("config.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap()
        .replace("enabled=false", "enabled=true")).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    let pending = text(supervisor.cas_task_close(Parameters(TaskCloseRequest {
        id: TASK.into(), reason: Some("Already fixed on the target".into()),
        commit_receipt: None, supervisor_override: None,
        no_delivery: Some(true), stranded_branch_override: None, search_manifest: None,
    })).await.unwrap());
    let dispatch = cas_store::get_latest_verification_dispatch(&root, TASK).unwrap()
        .unwrap_or_else(|| panic!("close must open a review cycle: {pending}"));
    let proof = dispatch.repository.as_ref().unwrap();
    assert_ne!(proof.head_commit, checkout_head, "{proof:?}");
    assert_eq!(proof.head_commit, target, "{proof:?}");
}

/// cas-7305: request_changes on an in-progress task (a pushed PR, no park) is
/// refused, and the refusal carries the exact calls that return the findings
/// to its worker: a decision note and a wake, each a replayable payload.
#[tokio::test]
async fn request_changes_on_in_progress_work_names_the_replayable_alternative_cas_7305() {
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let root = tempfile::TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-7305-open-pr".into(), "pushed, in progress".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("worker-a".into());
    tasks.add(&task).unwrap();
    let before = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();

    let reason = "split the migration from the handler change";
    let refusal = core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason.into(),
    })).await.expect_err("an in-progress task has no park to decline");
    assert_eq!(serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap(), before);
    let payload = |tool: &str| -> serde_json::Value {
        let line = refusal.message.lines()
            .find_map(|line| line.strip_prefix(&format!("{tool} ")).filter(|rest| rest.starts_with('{')))
            .unwrap_or_else(|| panic!("no {tool} payload: {}", refusal.message));
        serde_json::from_str(line).unwrap()
    };
    let note = payload("task");
    assert_eq!((note["action"].as_str(), note["id"].as_str(), note["note_type"].as_str()),
        (Some("notes"), Some(task.id.as_str()), Some("decision")));
    assert!(note["notes"].as_str().unwrap().contains(reason));
    let wake = payload("coordination");
    assert_eq!((wake["action"].as_str(), wake["target"].as_str()), (Some("message"), Some("worker-a")));
    assert!(wake["message"].as_str().unwrap().contains(reason));
}

/// cas-6ef5: request_changes on a task already auto-reopened (Open or InProgress)
/// succeeds idempotently — recording each reason once per cycle, reporting the
/// current status/assignee/lease, and preserving status, assignment, lease,
/// delivery cycle, premerge_repair, review history, and concurrent edits.
/// Never-parked Open/InProgress, Closed/Cancelled, and worker role still refuse.
#[tokio::test]
async fn request_changes_is_idempotent_on_auto_reopened_task_cas_6ef5() {
    use cas_types::{Agent, AgentRole, ClaimResult, Verification, VerificationProvenance, VerificationStatus};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let root = tempfile::TempDir::new().unwrap();
    let cas_dir = root.path().to_path_buf();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    let mut supervisor = Agent::new_with_role("sup-6ef5".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.pid = Some(std::process::id());
    agents.register(&supervisor).unwrap();
    let mut worker = Agent::new_with_role("worker-6ef5".into(), "worker-a".into(), AgentRole::Worker);
    worker.pid = Some(std::process::id());
    agents.register(&worker).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());

    // Negative control: never-parked Open task still refuses.
    let never_parked_open = Task::new("cas-6ef5-never-open".into(), "never parked".into());
    tasks.add(&never_parked_open).unwrap();
    assert!(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: never_parked_open.id.clone(), reason: "change something".into(),
    })).await.is_err(), "never-parked Open must still refuse");

    // Negative control: Closed task still refuses.
    let mut closed = Task::new("cas-6ef5-closed".into(), "closed".into());
    closed.status = TaskStatus::Closed;
    tasks.add(&closed).unwrap();
    assert!(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: closed.id.clone(), reason: "change something".into(),
    })).await.is_err(), "Closed task must still refuse");

    // Negative control: a task reopened from Closed via `Reopened:` (even if an earlier
    // cycle declined an anchor) is NOT in an auto-reopened changes-requested state.
    let mut reopened_from_closed = Task::new("cas-6ef5-reopened-closed".into(), "reopened from closed".into());
    reopened_from_closed.status = TaskStatus::Open;
    reopened_from_closed.deliverables.delivery_cycle = 2;
    reopened_from_closed.deliverables.declined_factory_branch_anchors = Some(vec!["b".repeat(40)]);
    reopened_from_closed.notes = format!(
        "[2026-12-23 10:00] {}prior return\n\n[2026-12-23 11:00] Reopened: actor=supervisor (sup-6ef5) reason=manual reopen",
        cas_store::REQUEST_CHANGES_AUDIT_PREFIX
    );
    tasks.add(&reopened_from_closed).unwrap();
    assert!(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: reopened_from_closed.id.clone(), reason: "change something".into(),
    })).await.is_err(), "Reopened-from-Closed task must still refuse");

    // Set up a parked delivery that gets rejected and auto-reopened via auto_return_premerge_rejection.
    let anchor = "a".repeat(40);
    let mut task = Task::new("cas-6ef5-auto".into(), "Auto-reopened delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.name.clone());
    task.description = "original description".into();
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    task.deliverables.parked_branch = Some("factory/worker-a".into());
    task.deliverables.delivery_cycle = 1;
    tasks.add(&task).unwrap();

    let dispatch = cas_store::create_verification_dispatch(
        &cas_dir, &task.id, &worker.id, &supervisor.id,
        chrono::Utc::now() + chrono::Duration::minutes(10),
    ).unwrap();
    let mut verdict = Verification::new("ver-6ef5".into(), task.id.clone());
    verdict.status = VerificationStatus::Rejected;
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(supervisor.id.clone());
    verdict.issuer_agent_id = Some(supervisor.id.clone());
    verdict.dispatch_id = Some(dispatch.id.clone());
    verdict.summary = "Missing backfill SQL".into();
    use cas_store::VerificationStore as _;
    {
        let mut conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let tx = conn.transaction().unwrap();
        cas_store::add_verification_with_conn(&tx, &verdict).unwrap();
        assert!(cas_store::resolve_verification_dispatch_with_conn(
            &tx, &dispatch.id, &supervisor.id, None, true,
        ).unwrap().is_some());
        tx.commit().unwrap();
    }

    let auto = cas_store::auto_return_premerge_rejection(
        &cas_dir, &task.id, &supervisor.id,
        &format!("Automatic repair for dispatch {}.\nMissing backfill SQL", dispatch.id),
        &dispatch.id, &anchor,
    ).unwrap();
    assert!(auto.is_some());

    let reopened = tasks.get(&task.id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Open);
    let repair_before = reopened.deliverables.premerge_repair.clone().unwrap();
    let cycle_before = reopened.deliverables.delivery_cycle;
    let verifications_before = cas_store::SqliteVerificationStore::open(&cas_dir).unwrap()
        .get_for_task(&task.id).unwrap();

    // Negative control: worker role (G-88) still refuses even on auto-reopened task.
    env.set("CAS_AGENT_ROLE", "worker");
    assert!(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: "worker attempt".into(),
    })).await.is_err(), "G-88 worker role refusal must stand");
    env.set("CAS_AGENT_ROLE", "supervisor");

    // 1. First request_changes on auto-reopened Open task succeeds and records reason once.
    let reason1 = "Attach backfill.sql addressing the review finding";
    let first = text(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason1.into(),
    })).await.expect("request_changes on auto-reopened Open must succeed"));
    assert!(first.to_ascii_lowercase().contains("open"), "must report Open status: {first}");
    assert!(first.contains(&worker.name), "must report assignee: {first}");
    assert!(first.contains(reason1), "must include reason: {first}");
    let after_first = tasks.get(&task.id).unwrap();
    assert_eq!(after_first.status, TaskStatus::Open);
    assert_eq!(after_first.assignee.as_deref(), Some(worker.name.as_str()));
    assert_eq!(after_first.deliverables.delivery_cycle, cycle_before);
    assert_eq!(after_first.deliverables.premerge_repair, Some(repair_before.clone()));
    assert_eq!(after_first.notes.matches(reason1).count(), 1);
    let prompts_after_first = crate::store::open_prompt_queue_store(&cas_dir).unwrap()
        .peek_all(50).unwrap().into_iter().filter(|p| p.target == worker.name).count();
    assert_eq!(prompts_after_first, 1);

    // 2. Repeated request_changes with the SAME reason is idempotent: recorded once, no duplicate wake.
    let second = text(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason1.into(),
    })).await.expect("repeated request_changes on Open must succeed"));
    assert!(second.to_ascii_lowercase().contains("open"), "{second}");
    let after_second = tasks.get(&task.id).unwrap();
    assert_eq!(after_second.notes.matches(reason1).count(), 1, "reason must stay recorded once");
    assert_eq!(after_second.updated_at, after_first.updated_at, "idempotent replay must not churn updated_at");
    let prompts_after_second = crate::store::open_prompt_queue_store(&cas_dir).unwrap()
        .peek_all(50).unwrap().into_iter().filter(|p| p.target == worker.name).count();
    assert_eq!(prompts_after_second, 1, "idempotent replay must not send duplicate worker prompt");

    // 3. Worker starts the task (Open -> InProgress with active lease) AND a concurrent edit updates description.
    let ClaimResult::Success(lease) = agents.try_claim(&task.id, &worker.id, 600, Some("repair")).unwrap()
        else { panic!("worker lease claim failed"); };
    let mut in_progress = tasks.get(&task.id).unwrap();
    in_progress.status = TaskStatus::InProgress;
    in_progress.description = "concurrently updated description".into();
    tasks.update(&in_progress).unwrap();

    // 4. request_changes on auto-reopened InProgress task succeeds, reports status + lease,
    //    preserves InProgress, lease epoch, concurrent edit, cycle, premerge_repair, and review history.
    let reason2 = "Also verify idempotency for the review finding";
    let third = text(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason2.into(),
    })).await.expect("request_changes on auto-reopened InProgress must succeed"));
    assert!(third.to_ascii_lowercase().contains("in_progress"), "must report in_progress: {third}");
    assert!(third.contains(&worker.name), "must report assignee: {third}");
    assert!(third.contains(&worker.id), "must report lease holder: {third}");
    assert!(third.contains(&format!("epoch {}", lease.epoch)), "must report lease epoch: {third}");
    let after_third = tasks.get(&task.id).unwrap();
    assert_eq!(after_third.status, TaskStatus::InProgress);
    assert_eq!(after_third.assignee.as_deref(), Some(worker.name.as_str()));
    assert_eq!(after_third.description, "concurrently updated description");
    assert_eq!(after_third.deliverables.delivery_cycle, cycle_before);
    assert_eq!(after_third.deliverables.premerge_repair, Some(repair_before.clone()));
    assert_eq!(after_third.notes.matches(reason2).count(), 1);
    let lease_after = agents.get_lease(&task.id).unwrap().expect("active lease must be preserved");
    assert_eq!((lease_after.agent_id, lease_after.epoch), (worker.id.clone(), lease.epoch));
    assert_eq!(
        cas_store::SqliteVerificationStore::open(&cas_dir).unwrap().get_for_task(&task.id).unwrap().len(),
        verifications_before.len(),
        "review history must be preserved"
    );
    assert!(
        crate::tools::core::task::repeat_review::supervisor_returns(&cas_dir, &task.id).unwrap().is_empty(),
        "idempotent request_changes on already-reopened task must not fabricate a second rejection"
    );

    // 5. Repeat reason2 on InProgress: still idempotent, recorded once!
    let fourth = text(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason2.into(),
    })).await.expect("repeated request_changes on InProgress must succeed"));
    assert!(fourth.to_ascii_lowercase().contains("in_progress"), "{fourth}");
    assert_eq!(tasks.get(&task.id).unwrap().notes.matches(reason2).count(), 1);
    assert_eq!(tasks.get(&task.id).unwrap().updated_at, after_third.updated_at);

    // 6. Expired un-reclaimed lease (status='active' in DB, expires_at in the past)
    //    must NOT be reported as an active lease.
    {
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let expired_at = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let updated = conn.execute(
            "UPDATE task_leases SET expires_at = ?2 WHERE task_id = ?1 AND status = 'active'",
            rusqlite::params![task.id, expired_at],
        ).unwrap();
        assert_eq!(updated, 1, "expected one active lease row to expire");
    }
    let expired_lease = agents.get_lease(&task.id).unwrap().expect("expired row still present before reclamation");
    assert!(!expired_lease.is_valid(), "lease must be expired");
    let fifth = text(core.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest {
        class_audit: None, id: task.id.clone(), reason: reason2.into(),
    })).await.expect("request_changes with expired lease must succeed"));
    assert!(
        !fifth.contains("active lease"),
        "expired un-reclaimed lease must not be reported as active: {fifth}"
    );
    assert!(
        fifth.contains(&format!("expired lease held by {} (epoch {})", worker.id, lease.epoch)),
        "expired lease must be accurately reported: {fifth}"
    );
}
