//! `cloud::peers_detail` through the `cas` application: a supervisor's
//! presence carries the harness auth state the application reports, and a
//! reset task goes through the application's task tools.

use std::path::Path;

use crate::cloud::coordinator::AgentInfo;
use crate::cloud::peers;
use crate::cloud::peers_detail::*;
use crate::types::{LeaseStatus, Task, TaskLease};
use chrono::{Duration, Utc};
use serde_json::json;

const REPO: &str = "github.com/acme/widgets";

/// The task tool's reset, as the MCP server runs it for `root`.
fn task_resetter(root: &Path) -> impl AsyncFn(&str) -> Result<(), String> {
    use crate::mcp::tools::TaskReleaseRequest;
    use rmcp::handler::server::wrapper::Parameters;

    let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
    async move |task_id: &str| {
        core.cas_task_reset(Parameters(TaskReleaseRequest {
            task_id: task_id.into(),
            force: None,
        }))
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
}

/// The epic close gate's stranded-branch measure for `task`: its factory
/// branch and the commits on it that `parent` lacks.
fn branch_status(task: &Task, parent: &str, repo: &Path) -> (Option<String>, u32) {
    use crate::mcp::tools::core::task::lifecycle::close_ops::collect_epic_branch_statuses;

    let row = collect_epic_branch_statuses(std::slice::from_ref(task), parent, repo).remove(0);
    (row.factory_branch, row.unmerged_count)
}

fn agent(id: &str, role: &str, session: &str, machine: &str, repo: &str, age: i64) -> AgentInfo {
    serde_json::from_value(json!({
        "id": id, "name": id, "agent_type": "worker", "status": "active",
        "pid": null, "session_id": null, "machine_id": machine,
        "last_heartbeat": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
        "active_tasks": 0, "user_id": "test-user", "team_id": "test-team", "project_id": "test-project",
        "metadata": {"role": role, "factory_session": session, "canonical_id": repo,
                     "hostname": machine, "focus": "cas-epic", "branch": format!("factory/{id}")}
    }))
    .unwrap()
}

fn lease(id: &str, owner: &str, status: LeaseStatus, expires: i64) -> TaskLease {
    TaskLease {
        task_id: id.into(),
        agent_id: owner.into(),
        status,
        acquired_at: Utc::now() - Duration::minutes(10),
        renewed_at: Utc::now() - Duration::seconds(30),
        expires_at: Utc::now() + Duration::seconds(expires),
        renewal_count: 1,
        epoch: 1,
        claim_reason: None,
    }
}

#[test]
fn cas_cd42_two_machine_inventory_preserves_private_stale_and_claim_authority() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let now = Utc::now();
    let observed = now - Duration::seconds(400);
    let mut epic = crate::types::Task::new("cas-epic".into(), "Shared epic".into());
    epic.task_type = crate::types::TaskType::Epic;
    epic.branch = Some("epic/target".into());
    tasks.add(&epic).unwrap();
    let mut parked = crate::types::Task::new("cas-parked".into(), "Parked work".into());
    parked.status = crate::types::TaskStatus::AwaitingMerge;
    parked.assignee = Some("worker-a".into());
    parked.deliverables.parked_branch = Some("factory/worker-a".into());
    parked.deliverables.factory_branch_anchor = Some("a".repeat(40));
    parked.deliverables.work_target = Some(crate::types::WorkTarget {
        repo_selector: "project:widgets".into(),
        target_branch: "epic/target".into(),
    });
    tasks.add(&parked).unwrap();
    let mut unlinked = parked.clone();
    unlinked.id = "cas-unlinked".into();
    tasks.add(&unlinked).unwrap();
    tasks
        .add_dependency(&crate::types::Dependency::new(
            parked.id.clone(),
            epic.id.clone(),
            crate::types::DependencyType::ParentChild,
        ))
        .unwrap();
    let prs = vec![
        PeerPr {
            url: Some("https://github.com/acme/widgets/pull/42".into()),
            head_sha: "b".repeat(40),
            branch: "factory/worker-a".into(),
            number: 42,
            state: "OPEN".into(),
            in_merge_queue: true,
        },
        PeerPr {
            url: Some("https://github.com/acme/widgets/pull/43".into()),
            head_sha: "c".repeat(40),
            branch: "epic/target".into(),
            number: 43,
            state: "OPEN".into(),
            in_merge_queue: false,
        },
    ];
    cas_store::insert_epic_split(
        &root,
        &cas_store::EpicSplit {
            id: "split-lanes".into(),
            epic_id: "cas-epic".into(),
            local_agent_id: "sup-a".into(),
            peer_agent_id: "sup-b".into(),
            peer_name: "sup-b".into(),
            peer_machine: "beta".into(),
            direction: cas_store::SplitDirection::Outgoing,
            state: cas_store::SplitState::Accepted,
            mine: vec!["cas-parked".into()],
            theirs: vec!["cas-unlinked".into()],
            reason: None,
            message_id: None,
            expires_at: now + Duration::hours(1),
            created_at: now,
            decided_at: Some(now),
            decided_by: None,
            cleanup_pending: false,
            expiry_notice_pending: false,
        },
    )
    .unwrap();
    save_pr_snapshot(&root, prs, observed);
    let mut agents = vec![
        agent("sup-a", "supervisor", "same", "alpha", REPO, 1),
        agent("sup-b", "supervisor", "same", "beta", REPO, 400),
        agent("worker-a", "worker", "same", "alpha", REPO, 1),
        agent("worker-b", "worker", "same", "beta", REPO, 1),
        agent("private", "supervisor", "private", "gamma", REPO, 1),
    ];
    let mut local = crate::types::Agent::new("sup-a".into(), "sup-a".into());
    local.role = crate::types::AgentRole::Supervisor;
    local.metadata = agents[0].metadata.clone();
    local
        .metadata
        .insert("clone_path".into(), "/alpha/worktree".into());
    let published = presence_agent(&root, &local);
    // Exercise the production presence metadata path, not a second serializer.
    let coordinator = crate::cloud::CloudCoordinator::new(crate::cloud::CloudConfig {
        token: Some("test-token".into()),
        ..Default::default()
    })
    .unwrap();
    let metadata = crate::cloud::presence::heartbeat_metadata(
        &coordinator,
        &published,
        Some("cas-epic"),
        Some("epic/target"),
    );
    for (key, value) in metadata {
        agents[0]
            .metadata
            .insert(key, value.as_str().unwrap().into());
    }
    agents[4].user_id = Some("other-user".into());
    agents[4].team_id = None; // Personal accounts still expose no cross-account claims.
    agents[4].metadata.insert(
        PR_META.into(),
        published.metadata[PR_META].clone(),
    );
    let locks = vec![
        lease("cas-epic", "sup-a", LeaseStatus::Active, 600),
        lease("cas-secret", "private", LeaseStatus::Active, 600),
    ];
    let details = assemble_peer_details(
        peers::repo_peers(&agents, REPO, &[], None, now),
        &agents,
        &locks,
        &[],
        tasks.as_ref(),
        Some("test-user"),
        now,
    );
    let a = details.iter().find(|d| d.owner == "sup-a").unwrap();
    assert_eq!(a.work.epics[0].owner.as_deref(), Some("sup-a"));
    assert_eq!(a.work.splits_status.state, "ready");
    assert_eq!(a.work.splits[0].id, "split-lanes");
    assert_eq!(
        a.work.splits[0].target_branch.as_deref(),
        Some("epic/target")
    );
    assert_eq!(a.work.splits[0].mine, ["cas-parked"]);
    assert!(
        a.work
            .tasks
            .iter()
            .any(|t| t.task_id == "cas-unlinked" && t.owner.is_none()),
        "parking releases claims, but a unique recorded assignment remains an observation"
    );
    assert_eq!(a.work.tasks[0].assignee.as_deref(), Some("worker-a"));
    assert!(
        a.work.tasks[0].owner.is_none(),
        "assignment and PR activity must not fabricate ownership"
    );
    assert_eq!(a.work.prs_status.state, "stale");
    assert_eq!(
        a.work.prs_status.observed_at,
        Some(observed),
        "heartbeat must not refresh the PR observation time"
    );
    assert_eq!(
        a.work.tasks[0].pr.as_ref().unwrap().head_sha,
        "b".repeat(40)
    );
    for kind in [
        "awaiting_merge",
        "parked_delivery",
        "open_epic_pr",
        "merge_queue",
    ] {
        assert!(
            a.work.waiting_merges.iter().any(|w| w.kind == kind),
            "missing {kind}"
        );
    }
    assert_eq!(
        a.workers
            .iter()
            .map(|w| w.name.as_str())
            .collect::<Vec<_>>(),
        ["worker-a"]
    );
    let parked_head = a
        .work
        .waiting_merges
        .iter()
        .find(|w| w.kind == "parked_delivery")
        .unwrap();
    assert_eq!(
        parked_head.head_sha.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    let queue_head = a
        .work
        .waiting_merges
        .iter()
        .find(|w| w.kind == "merge_queue")
        .unwrap();
    assert_eq!(
        queue_head.head_sha.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(queue_head.observed_at, Some(observed));
    let b = details.iter().find(|d| d.owner == "sup-b").unwrap();
    assert_eq!(b.work.observations_status.state, "stale");
    assert_eq!(b.work.prs_status.state, "unavailable");
    assert_eq!(b.workers[0].machine, "beta");
    let private = details.iter().find(|d| d.owner == "private").unwrap();
    assert_eq!(private.work.claims_status.state, "private");
    assert_eq!(private.work.tasks_status.state, "private");
    assert!(private.claims.is_empty() && private.work.prs.is_empty());
    assert!(
        !serde_json::to_string(private)
            .unwrap()
            .contains("cas-secret")
    );
    assert!(
        crate::store::open_agent_store(&root)
            .unwrap()
            .list(None)
            .unwrap()
            .is_empty(),
        "remote inventory must not register local agents"
    );
    let mut report = PeerReport::new(&root, None, true);
    report.peers = details;
    report.canonical_id = Some(REPO.into());
    report.cloud_presence_message.clear();
    report.mailbox_status.clear();
    let text = render_peer_report(&report, 80, true);
    for expected in [
        "Owner sup-a",
        "private work",
        "PRs stale at",
        "PRs unavailable at",
        "/alpha/worktree",
        "Head bbbbb",
        "open_epic_pr",
        "merge_queue",
        "Read-only:",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(!text.contains("Slack") && !text.contains("cas-secret"));
}

/// cas-47a2: reset retires a dead worker's branch binding; once the new
/// worker starts, the peer view names the new worker's branch, not the dead
/// one as a parked delivery, and the old branch survives only as history.
#[tokio::test]
async fn cas_47a2_reset_then_new_worker_start_shows_the_new_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = crate::types::Task::new("cas-reset".into(), "Reassigned work".into());
    task.status = crate::types::TaskStatus::InProgress;
    task.assignee = Some("dead-worker".into());
    // The dead worker's commit-time binding (attribution hook).
    task.deliverables.parked_branch = Some("factory/dead-worker-cas-reset".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    tasks.add(&task).unwrap();

    let reset_task = task_resetter(&root);
    reset_task("cas-reset").await.unwrap();
    let reset = tasks.get("cas-reset").unwrap();
    assert_eq!(reset.deliverables.parked_branch, None);
    assert_eq!(reset.deliverables.factory_branch_anchor, None);
    assert_eq!(reset.deliverables.handoff_branches, ["factory/dead-worker-cas-reset"]);
    assert_eq!(reset.deliverables.historical_factory_branch_anchors, ["a".repeat(40)]);

    // The new worker starts: assigned, in progress, live lease on its branch.
    let mut started = reset;
    started.status = crate::types::TaskStatus::InProgress;
    started.assignee = Some("new-worker".into());
    tasks.update(&started).unwrap();
    let mut worker = agent("new-worker", "worker", "lane", "alpha", REPO, 1);
    worker
        .metadata
        .insert("branch".into(), "factory/new-worker-cas-reset".into());
    let agents = vec![agent("sup", "supervisor", "lane", "alpha", REPO, 1), worker];
    let locks = vec![lease("cas-reset", "new-worker", LeaseStatus::Active, 600)];
    let details = assemble_peer_details(
        peers::repo_peers(&agents, REPO, &[], None, Utc::now()),
        &agents,
        &locks,
        &[],
        tasks.as_ref(),
        Some("test-user"),
        Utc::now(),
    );
    let work = &details[0].work;
    let row = work.tasks.iter().find(|t| t.task_id == "cas-reset").unwrap();
    assert_eq!(row.branch.as_deref(), Some("factory/new-worker-cas-reset"));
    assert_eq!(row.head_sha, None);
    assert!(
        work.waiting_merges.iter().all(|w| w.kind != "parked_delivery"),
        "{:?}",
        work.waiting_merges
    );

    // cas-b28c: the stranded-branch gate still measures the retired lane.
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "factory/dead-worker-cas-reset"]);
    git(&["commit", "-q", "--allow-empty", "-m", "dead worker's stranded work"]);
    git(&["checkout", "-q", "main"]);
    let (branch, count) =
        branch_status(&tasks.get("cas-reset").unwrap(), "main", repo.path());
    assert_eq!(branch.as_deref(), Some("factory/dead-worker-cas-reset"));
    assert_eq!(count, 1);

    // cas-2b10: an old-style shared lane retired by reset is still measured,
    // and commits claiming another task strand nothing here (cas-dbbf).
    let mut shared = crate::types::Task::new("cas-shared".into(), "Shared-lane work".into());
    shared.status = crate::types::TaskStatus::InProgress;
    shared.assignee = Some("dead-worker".into());
    shared.deliverables.parked_branch = Some("factory/dead-worker".into());
    tasks.add(&shared).unwrap();
    reset_task("cas-shared").await.unwrap();
    git(&["checkout", "-q", "-b", "factory/dead-worker", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "feat: later lane work (cas-beef)"]);
    let measure =
        || branch_status(&tasks.get("cas-shared").unwrap(), "main", repo.path());
    let (branch, count) = measure();
    assert_eq!(branch.as_deref(), Some("factory/dead-worker"));
    assert_eq!(count, 0);
    git(&["commit", "-q", "--allow-empty", "-m", "dead worker's own shared-lane work"]);
    let (_, count) = measure();
    assert_eq!(count, 2, "own work blocks epic close");
}
