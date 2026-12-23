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

    let mut memo = crate::git_evidence::AncestryMemo::default();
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
