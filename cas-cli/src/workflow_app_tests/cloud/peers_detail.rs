//! `cloud::peers_detail` through the `cas` application: a supervisor's
//! presence carries the harness auth state the application reports, and a
//! reset task goes through the application's task tools.


use crate::cloud::peers;
use crate::cloud::peers_detail::*;
use crate::types::{LeaseStatus, Task};
use chrono::{Duration, Utc};
pub(super) use crate::mcp::test_fixtures::cloud_peers_detail::*;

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
