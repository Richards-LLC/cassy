use super::{INBOX_REDELIVERY_MARKER, response_text};
use crate::bounded_process::Command;
use crate::mcp::tools::service::imports::*;
use crate::prompt_revalidation::assignment_solicited_task_id;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, Task, TaskStatus, WorkTarget};
use std::path::Path;

#[tokio::test(flavor = "current_thread")]
async fn cas_f17b_successor_reads_abandoned_content() {
    use crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts;
    use cas_store::{HOOK_SURFACE_BUDGET_CHARS, HookDrain, QueueOrigin};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "new-factory");
    env.set("CAS_AGENT_NAME", "zealous-tiger");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut old_task = Task::new("cas-0f17".into(), "Old assignment".into());
    old_task.status = TaskStatus::Closed;
    tasks.add(&old_task).unwrap();
    let mut sender = Agent::new("original-sender".into(), "vivid-dolphin".into());
    sender.role = AgentRole::Supervisor;
    sender.factory_session = Some("old-factory".into());
    agents.register(&sender).unwrap();
    let bodies = [
        "You are assigned task cas-0f17. Keep the pending branch until review finishes."
            .to_owned(),
        "Second decision needs all of this body: ".to_owned() + &"detail ".repeat(800),
    ];
    let mut ids = Vec::new();
    for body in &bodies {
        let id = queue
            .enqueue_urgent_with_outcome(
                &sender.name,
                "swift-heron",
                body,
                Some("old-factory"),
                Some("pending decision"),
                None,
                false,
                Some(&QueueOrigin::RegisteredAgent {
                    agent_id: sender.id.clone(),
                }),
            )
            .unwrap()
            .id();
        queue
            .record_wake_gate_decline(id, "inline pane has an active composer")
            .unwrap();
        rusqlite::Connection::open(root.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
                rusqlite::params![
                    (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339(),
                    id
                ],
            )
            .unwrap();
        ids.push(id);
    }
    agents.unregister(&sender.id).unwrap();
    let mut successor = Agent::new("successor".into(), "zealous-tiger".into());
    successor.role = AgentRole::Supervisor;
    successor.factory_session = Some("new-factory".into());
    agents.register(&successor).unwrap();
    assert_eq!(
        queue
            .expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS)
            .unwrap()
            .len(),
        2
    );
    let ordinary = queue
        .peek_for_targets(&[&successor.name], Some("new-factory"), 10)
        .unwrap();
    assert_eq!(
        ordinary.len(),
        2,
        "each inherited message must be an ordinary row"
    );
    for row in &ordinary {
        assert!(
            read_row_facts(&root, queue.as_ref(), Some(tasks.as_ref()), &[], row)
                .assignment_stale
                .is_none(),
            "a recovered assignment is history, not a fresh start instruction"
        );
    }
    // A caller's spoofed watchdog source/dedupe cannot acquire the daemon exemption.
    let spoof = match queue
        .enqueue_idempotent(
            "delivery-watchdog",
            &successor.name,
            &bodies[0],
            Some("new-factory"),
            None,
            None,
            "delivery-abandoned-recovery:spoof",
            Some(&QueueOrigin::RegisteredAgent {
                agent_id: successor.id.clone(),
            }),
        )
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    let spoof_row = queue.queued_prompt(spoof).unwrap().unwrap();
    assert!(
        read_row_facts(&root, queue.as_ref(), Some(tasks.as_ref()), &[], &spoof_row)
            .assignment_stale
            .is_some()
    );
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing(successor.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request =
        serde_json::from_value(serde_json::json!({"action": "inbox_poll", "limit": 10}))
            .unwrap();
    let text = response_text(service.inbox_poll(request).await.unwrap());
    for (id, body) in ids.iter().zip(&bodies) {
        assert!(
            text.contains(&id.to_string())
                && text.contains(&sender.name)
                && text.contains(body),
            "successor must read complete source/body of {id}: {text}"
        );
    }
    // pin: the original summary must also remain readable through the real MCP handler.
    assert!(text.contains("pending decision"));
    assert!(
        queue
            .surface_for_recipient_within_budget(
                &successor.name,
                Some("new-factory"),
                HookDrain::NoticeDigest,
                10,
                HOOK_SURFACE_BUDGET_CHARS
            )
            .unwrap()
            .rows
            .is_empty()
    );
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}


fn assert_queued_receipt(response: &str) {
    // pin: ordinary successful sends expose one compact id, target, and current stage.
    assert!(response.starts_with("queued #"), "{response}");
    assert_eq!(response.lines().count(), 1, "{response}");
}

fn message_request(merge_request: bool) -> AgentRequest {
    serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "supervisor",
        "task_id": "cas-89e1",
        "merge_request": merge_request,
        "summary": if merge_request { "ready to merge" } else { "close gate rejected" },
        "message": if merge_request {
            "Fresh worker delivery; please merge the branch."
        } else {
            "My close was rejected after the merge landed; please help unblock the gate."
        },
    }))
    .expect("static message request")
}

fn message_request_to(target: &str) -> AgentRequest {
    serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": target,
        "summary": "shared-clone routing regression",
        "message": "Route this message to the intended live supervisor.",
    }))
    .expect("static routing message request")
}

/// cas-66c9: a card's explicit read-in-full command must reach a retained
/// row even when the ordinary inbox TTL has elapsed; the same poll must
/// still keep other stale rows out of automatic delivery.
#[tokio::test(flavor = "current_thread")]
async fn named_inbox_read_survives_stale_ttl_without_auto_surfacing_stale_rows() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-a");
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut supervisor = Agent::new("supervisor-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-a".into());
    agents.register(&supervisor).expect("register supervisor");
    core.set_agent_id_for_testing(supervisor.id.clone());

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let full_body = "retained merge decision details";
    let named = queue
        .enqueue_with_session("worker-a", "supervisor", full_body, "factory-a")
        .expect("enqueue named row");
    let automatic_body = "stale row must stay out of automatic delivery";
    let automatic = queue
        .enqueue_with_session("worker-b", "supervisor", automatic_body, "factory-a")
        .expect("enqueue automatic control row");
    rusqlite::Connection::open(cas_root.join("cas.db"))
        .expect("database")
        .execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id IN (?2, ?3)",
            rusqlite::params![
                (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339(),
                named,
                automatic,
            ],
        )
        .expect("age both rows past the stale TTL");
    let quarantined = queue
        .expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS)
        .expect("simulate the daemon stale sweep");
    assert_eq!(
        quarantined.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![named, automatic],
        "the daemon has already retained and quarantined both stale rows"
    );

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let response = response_text(
        service
            .inbox_poll(
                serde_json::from_value(serde_json::json!({
                    "action": "inbox_poll",
                    "notification_id": named,
                }))
                .unwrap(),
            )
            .await
            .expect("named read succeeds"),
    );
    assert!(response.contains(full_body), "{response}");
    assert!(!response.contains(automatic_body), "{response}");
}

/// GH #1799: a release_closeout notice (9,295 characters) reached the
/// supervisor whole twice: in the transport's own copy, and again from the
/// inbox_poll its wake asked for. One full-body delivery; the poll names it.
#[tokio::test(flavor = "current_thread")]
async fn an_over_length_notice_reaches_the_supervisor_in_full_once() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-a");
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let mut supervisor = Agent::new("supervisor-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-a".into());
    core.open_agent_store().expect("agent store").register(&supervisor).expect("register");
    core.set_agent_id_for_testing(supervisor.id.clone());

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let closeout = format!("<cas-supervisor-notice kind=\"release_closeout\">\n{}", "- cas-0288: residual\n".repeat(450));
    assert!(!cas_store::fits_hook_surface(&closeout));
    let id = queue
        .enqueue_with_session("supervisor-notice:102539", "supervisor", &closeout, "factory-a")
        .expect("enqueue closeout");
    // The daemon hands it over: the transport's copy carries the whole body.
    let transport = crate::ui::factory::daemon::runtime::delivery::claude_teams_inbox_text(
        &closeout, &closeout, "director", id);
    assert!(transport.contains(&closeout));
    queue.mark_transport_delivered(id).expect("transport delivered");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let poll = || serde_json::from_value(serde_json::json!({"action": "inbox_poll", "notification_id": id})).unwrap();
    let response = response_text(service.inbox_poll(poll()).await.expect("named read"));
    assert!(response.contains(&id.to_string()), "{response}");
    assert!(!response.contains("- cas-0288: residual"), "the poll names the row, not a second body: {response}");
}

#[tokio::test(flavor = "current_thread")]
async fn post_merge_suppression_requires_the_explicit_merge_request_type() {
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("host repo schema");
    let host_collision = tempfile::tempdir().expect("host collision repo");
    let collision_repo = host_collision.path();
    git(collision_repo, &["init", "-q", "-b", "main"]);
    std::fs::create_dir(collision_repo.join(".cas")).expect("collision Cassy directory");
    std::fs::write(
        collision_repo.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-89e1-message-test\"\n",
    )
    .expect("collision Cassy config");
    crate::store::known_repos::register_repo_strict(collision_repo)
        .expect("register host collision");

    let project = tempfile::tempdir().expect("temporary project");
    let repo = project.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::create_dir(repo.join(".cas")).expect("Cassy directory");
    std::fs::write(
        repo.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-89e1-message-test\"\n",
    )
    .expect("Cassy config");
    std::fs::write(repo.join("base.txt"), "base\n").expect("base file");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["branch", "fresh-base", "main"]);
    git(repo, &["checkout", "-qb", "factory/worker-a"]);
    std::fs::write(repo.join("delivery.txt"), "delivery\n").expect("delivery file");
    git(repo, &["add", "delivery.txt"]);
    git(repo, &["commit", "-qm", "delivery"]);
    let parked_anchor = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("parked anchor")
            .stdout,
    )
    .expect("anchor sha")
    .trim()
    .to_string();
    git(repo, &["checkout", "-q", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker-a", "-m", "merge"],
    );

    let cas_root = repo.join(".cas");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).expect("register supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    let tasks = core.open_task_store().expect("task store");
    let mut task = Task::new(
        "cas-89e1".to_string(),
        "post-merge message type".to_string(),
    );
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.name.clone());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-89e1-message-test".to_string(),
        target_branch: "main".to_string(),
    });
    task.deliverables.parked_branch = Some("factory/worker-a".to_string());
    task.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    tasks.add(&task).expect("add parked task");

    // The fixture starts hermetic even when the test binary was launched
    // by a supervisor. Re-introduce a conflicting ambient role only after
    // registration to prove the persisted worker role wins at the MCP
    // message boundary.
    assert!(std::env::var_os("CAS_AGENT_ROLE").is_none());
    env.set("CAS_AGENT_ROLE", "supervisor");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());

    let escalation = response_text(
        service
            .message_send(message_request(false))
            .await
            .expect("ordinary escalation is delivered"),
    );
    assert!(
        !escalation.contains("Merge already landed"),
        "an untyped escalation must not be suppressed: {escalation}"
    );
    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let queued = queue.poll_all(10).expect("queued escalation");
    assert_eq!(queued.len(), 1, "ordinary escalation must reach the queue");
    let report = queue
        .message_delivery_report(queued[0].id)
        .expect("read send stage")
        .expect("send receipt row");
    // pin: ordinary sends return only their current queue id, target, and stage.
    assert_eq!(
        escalation,
        format!("queued #{} → {} ({})", report.id, report.target, report.stage)
    );
    assert!(
        crate::prompt_revalidation::parse_merge_request_envelope(&queued[0].prompt).is_none(),
        "ordinary escalation must not acquire a merge envelope: {:?}",
        queued[0].prompt
    );

    let stale_merge = response_text(
        service
            .message_send(message_request(true))
            .await
            .expect("stale merge request receives guidance"),
    );
    assert!(
        stale_merge.contains("Merge already landed"),
        "an explicitly typed stale merge request must still be suppressed: {stale_merge}"
    );

    // The worker starts task B on the reused factory branch, now based on
    // unrelated main work. A's immutable delivery is still the old SHA.
    let mut task_b = Task::new("cas-task-b".to_string(), "next task".to_string());
    task_b.status = TaskStatus::InProgress;
    task_b.assignee = Some(worker.name.clone());
    tasks.add(&task_b).expect("add active task B");
    git(repo, &["checkout", "-q", "factory/worker-a"]);
    git(repo, &["reset", "--hard", "fresh-base"]);
    std::fs::write(repo.join("task-b.txt"), "unrelated task B\n").unwrap();
    git(repo, &["add", "task-b.txt"]);
    git(repo, &["commit", "-qm", "task B"]);

    let parked_request = response_text(
        service
            .message_send(message_request(true))
            .await
            .expect("parked A request is checked against A's anchor"),
    );
    assert!(
        parked_request.contains("Merge already landed"),
        "task B's tip must not become A's merge request: {parked_request}"
    );
    assert_eq!(
        tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor,
        Some(parked_anchor)
    );
    let mut implicit_request = message_request(true);
    implicit_request.task_id = None;
    let implicit_response = response_text(
        service
            .message_send(implicit_request)
            .await
            .expect("implicit request with active B receives guidance"),
    );
    assert!(
        implicit_response.contains("No merge request was queued"),
        "implicit request must not target parked A: {implicit_response}"
    );

    // Real MCP -> Git/store -> queue boundary: recorded review metadata
    // is human text beside the unchanged immutable merge envelope.
    task_b.status = TaskStatus::AwaitingMerge;
    task_b.risk = vec![cas_types::TaskRisk::Concurrency];
    task_b.door = Some(cas_types::TaskDoor::TwoWay);
    task_b.notes = "qa-bundle: /proof/task-b/qa/bundle.json\n".repeat(100);
    task_b.deliverables.work_target = task.deliverables.work_target.clone();
    task_b.deliverables.parked_branch = Some("factory/worker-a".into());
    tasks.update(&task_b).expect("park B with metadata");
    let mut request = message_request(true);
    request.task_id = Some(task_b.id.clone());
    let response = response_text(service.message_send(request).await.expect("fresh B request"));
    // pin: this request must return its queued state once the worker asks for merge.
    assert_queued_receipt(&response);
    let rows = crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap();
    let (row, envelope) = rows.iter().find_map(|row| {
        let envelope = crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt)?;
        (envelope.task_id == task_b.id).then_some((row, envelope))
    }).expect("B's typed request reaches queue");
    assert_eq!(envelope.target_branch, "main");
    // pin: the supervisor sees the exact merge-request disposition in the queued row.
    assert!(row.prompt.contains("Fresh worker delivery; please merge the branch."));
    // pin: merge requests preserve the task risk label in their context.
    assert!(row.prompt.contains("**Risk:** concurrency"));
    // pin: merge requests preserve the task lifecycle gate in their context.
    assert!(row.prompt.contains("**Door:** two-way"));
    let review = crate::review_body::merge_request_review(repo, &task_b,
        &envelope.target_branch_tip, &envelope.branch_tip,
        "Fresh worker delivery; please merge the branch.");
    eprintln!("MANIFEST_REPLAY review_bytes={} queued_bytes={}", review.len(), row.prompt.len());
    // pin: bundle links move losslessly into the manifest instead of the relay.
    assert!(!row.prompt.contains("/proof/task-b/qa/bundle.json"), "relay must use one manifest reference");
    let artifacts = cas_store::SqliteArtifactStore::open(&cas_root).unwrap()
        .list_for_task(&task_b.id).unwrap();
    let manifest = artifacts.iter().find(|artifact| artifact.name.starts_with("relay-evidence-"))
        .expect("full evidence must be published before reducing the relay");
    assert!(row.prompt.contains(&manifest.id));
    let config = crate::config::Config::load(&cas_root).unwrap_or_default();
    let root = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = crate::artifacts::paths::PublishRoots::new(&cas_root, &root, &task_b.id);
    let full = std::fs::read_to_string(roots.task_artifacts_dir.join(&manifest.name)).unwrap();
    assert!(full.contains(&review), "manifest must preserve the complete review");
    // pin: literal evidence paths and changed file names survive manifest expansion.
    assert!(full.contains("/proof/task-b/qa/bundle.json"));
    // pin: Git's changed-file entry is preserved byte-for-byte on expansion.
    assert!(full.contains("A\ttask-b.txt"));
    assert!(row.prompt.len() < review.len() / 2);

}

#[tokio::test(flavor = "current_thread")]
async fn unreviewed_reopen_merge_request_reaches_supervisor_cas_1cc7() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    crate::store::known_repos::ensure_host_schema().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    let root = repo.join(".cas");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-unreviewed-message-test\"\n",
    )
    .unwrap();
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
    git(
        repo,
        &["checkout", "-qb", "factory/worker-a-cas-unreviewed-message"],
    );
    std::fs::write(repo.join("delivery.txt"), "unreviewed delivery\n").unwrap();
    git(repo, &["add", "delivery.txt"]);
    git(
        repo,
        &["commit", "-qm", "fix(cas-unreviewed-message): delivery"],
    );
    let tip = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "worker-id".into(),
            "worker-a".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    agents
        .register(&Agent::new_with_role(
            "supervisor-id".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("supervisor-id".into());
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let mut task = Task::new(
        "cas-unreviewed-message".into(),
        "Unreviewed premature close".into(),
    );
    task.status = TaskStatus::Closed;
    task.assignee = Some("worker-a".into());
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some("factory/worker-a-cas-unreviewed-message".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-unreviewed-message-test".into(),
        target_branch: "main".into(),
    });
    tasks.add(&task).unwrap();
    core.cas_task_reopen(Parameters(
        serde_json::from_value(
            serde_json::json!({"id":task.id,"reason":"Unmerged tip was never reviewed"}),
        )
        .unwrap(),
    ))
    .await
    .unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("worker-id".into());
    env.set("CAS_AGENT_ROLE", "worker");
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());
    let mut request = message_request(true);
    request.task_id = Some(task.id.clone());
    let response = response_text(service.message_send(request).await.unwrap());
    assert_queued_receipt(&response);
    let rows = crate::store::open_prompt_queue_store(&root)
        .unwrap()
        .peek_all(20)
        .unwrap();
    let (row, envelope) = rows
        .iter()
        .find_map(|row| {
            crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt)
                .map(|envelope| (row, envelope))
        })
        .expect("typed merge request is durable");
    assert_eq!(row.target, "supervisor");
    assert_eq!(response, format!("queued #{} → supervisor (enqueued)", row.id));
    assert_eq!(envelope.branch_tip, tip);
    let reopened = tasks.get(&task.id).unwrap();
    let git = crate::prompt_revalidation::queued_merge_request_decision(
        repo,
        Some(&reopened),
        &envelope,
    );
    assert_eq!(
        crate::prompt_revalidation::merge_request_delivery_decision(
            Some(&reopened),
            &envelope,
            &git
        ),
        crate::prompt_revalidation::MergeRequestDelivery::Deliver
    );
    let inbox_core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    inbox_core.set_agent_id_for_testing("supervisor-id".into());
    #[cfg(feature = "mcp-proxy")]
    let inbox_service = CasService::new(inbox_core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let inbox_service = CasService::new(inbox_core);
    let inbox = response_text(
        inbox_service
            .inbox_poll(
                serde_json::from_value(serde_json::json!({"action":"inbox_poll"})).unwrap(),
            )
            .await
            .unwrap(),
    );
    assert!(inbox.contains("Fresh worker delivery"), "{inbox}");
    assert!(inbox.contains(&tip), "{inbox}");
}

/// cas-b3ab: a worker whose default `factory/<name>` branch already landed
/// resumes a task on its per-task branch `factory/<name>-<task>` with
/// unmerged commits. Its merge request is judged by that branch and
/// queued, never suppressed as "already landed" by the other task's branch.
#[tokio::test(flavor = "current_thread")]
async fn merge_request_on_a_per_task_branch_is_not_judged_by_the_merged_default_branch() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("host repo schema");
    let project = tempfile::tempdir().expect("temporary project");
    let repo = project.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::create_dir(repo.join(".cas")).expect("Cassy directory");
    std::fs::write(
        repo.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-b3ab-message-test\"\n",
    )
    .expect("Cassy config");
    std::fs::write(repo.join("base.txt"), "base\n").expect("base file");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
    // The worker's previous task landed from its default branch.
    git(repo, &["checkout", "-qb", "factory/worker-a"]);
    std::fs::write(repo.join("earlier.txt"), "earlier task\n").unwrap();
    git(repo, &["add", "earlier.txt"]);
    git(repo, &["commit", "-qm", "cas-0001 earlier task"]);
    git(repo, &["checkout", "-q", "main"]);
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "factory/worker-a",
            "-m",
            "merge earlier",
        ],
    );
    // This task lives on its own, unmerged, per-task branch.
    git(repo, &["checkout", "-qb", "factory/worker-a-cas-b3ab"]);
    std::fs::write(repo.join("delivery.txt"), "this task\n").unwrap();
    git(repo, &["add", "delivery.txt"]);
    git(repo, &["commit", "-qm", "cas-b3ab delivery"]);
    let rev_parse = || {
        String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .expect("rev-parse")
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string()
    };
    // MERGE REQUIRED parked this tip; a conflict sent the task back to
    // work, retiring that anchor, and the worker pushed a rebased fix.
    let retired_anchor = rev_parse();
    std::fs::write(repo.join("delivery.txt"), "this task, rebased\n").unwrap();
    git(repo, &["commit", "-qam", "cas-b3ab rebase fix"]);
    let per_task_tip = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("per-task tip")
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(repo, &["checkout", "-q", "main"]);

    let cas_root = repo.join(".cas");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).expect("register supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    // Resumed after a MERGE REQUIRED park: back in progress, no parked branch.
    let tasks = core.open_task_store().expect("task store");
    let mut task = Task::new("cas-b3ab".to_string(), "per-task branch".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-b3ab-message-test".to_string(),
        target_branch: "main".to_string(),
    });
    task.deliverables.historical_factory_branch_anchors = vec![retired_anchor];
    tasks.add(&task).expect("add task");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());
    let mut request = message_request(true);
    request.task_id = Some(task.id.clone());
    let response = response_text(service.message_send(request).await.expect("merge request"));
    assert!(
        !response.contains("Merge already landed"),
        "another task's merged branch must not suppress this request: {response}"
    );
    assert_queued_receipt(&response);
    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .unwrap()
        .poll_all(10)
        .unwrap();
    let envelope = rows
        .iter()
        .find_map(|row| crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt))
        .unwrap_or_else(|| panic!("typed merge request reaches the queue: {response}"));
    assert_eq!(envelope.branch_tip, per_task_tip);
    assert_eq!(
        crate::prompt_revalidation::merge_request_branch(Some(&task), Some(repo)).as_deref(),
        Some("factory/worker-a-cas-b3ab"),
        "the per-task branch is preferred over the merged default branch"
    );
}

async fn stale_source_merge_request_gh1179(offline: bool, local_merge: bool, status: TaskStatus) {
    let _env = TestEnvGuard::temp_home();
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::create_dir(repo.join(".cas")).unwrap();
    std::fs::write(repo.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-gh1179-message-test\"\n").unwrap();
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    let branch = "factory/worker-a-cas-874e";
    git(repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("earlier.txt"), "integrated predecessor\n").unwrap();
    git(repo, &["add", "earlier.txt"]);
    git(repo, &["commit", "-qm", "earlier delivery"]);
    let sha = |reference: &str| crate::git_evidence::resolve_branch_sha(repo, reference).unwrap();
    let stale_tip = sha("HEAD");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", branch, "-m", "merge predecessor"]);
    let target_tip = sha("main");
    git(repo, &["push", "-q", "origin", "main", branch]);
    git(repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join("delivery.txt"), "unmerged delivery\n").unwrap();
    git(repo, &["add", "delivery.txt"]);
    git(repo, &["commit", "-qm", "fix(cas-874e): live published delivery"]);
    let published_tip = sha("HEAD");
    git(repo, &["push", "-q", "origin", branch]);
    git(repo, &["checkout", "-q", "main"]);
    // Another checkout pushed the continuation; both refs cached here
    // still name the already-integrated predecessor.
    git(repo, &["update-ref", &format!("refs/heads/{branch}"), &stale_tip]);
    git(repo, &["update-ref", &format!("refs/remotes/origin/{branch}"), &stale_tip]);
    assert!(!crate::git_evidence::git_commit_is_ancestor(repo, &published_tip, "main"));
    if offline {
        git(repo, &["remote", "set-url", "origin", project.path().join("missing-origin").to_str().unwrap()]);
    }

    let cas_root = repo.join(".cas");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let mut worker = Agent::new("worker-id".into(), "worker-a".into());
    worker.role = AgentRole::Worker;
    agents.register(&worker).unwrap();
    let mut supervisor = Agent::new("supervisor-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    core.set_agent_id_for_testing(worker.id.clone());
    let tasks = core.open_task_store().unwrap();
    let mut task = Task::new("cas-874e".into(), "live origin source".into());
    task.status = status;
    if status == TaskStatus::InProgress {
        task.deliverables.historical_factory_branch_anchors = vec![stale_tip.clone()];
    }
    if local_merge {
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    }
    task.assignee = Some(worker.name);
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-gh1179-message-test".into(), target_branch: "main".into(),
    });
    tasks.add(&task).unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let mut request = message_request(true);
    request.task_id = Some(task.id.clone());
    let response = response_text(service.message_send(request).await.unwrap());
    if local_merge {
        assert!(response.contains("Merge already landed"), "{response}");
        return;
    }
    assert!(!response.contains("Merge already landed"), "{response}");
    if offline {
        assert_queued_receipt(&response);
        let rows = crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap();
        let envelope = rows.iter().find_map(|row|
            crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt)
        ).expect("offline request retains its typed supervisor wake");
        let note = "source freshness unavailable; not checked for already-landed";
        assert_eq!(envelope.source_freshness_unavailable.as_deref(), Some(note));
        assert!(rows.iter().any(|row| row.prompt.contains(note)));
        assert_eq!(crate::prompt_revalidation::queued_merge_request_decision(
            repo, Some(&task), &envelope,
        ), crate::prompt_revalidation::MergeRequestDecision::Unverifiable);
        let cached_landed = crate::prompt_revalidation::MergeRequestDecision::AlreadyIntegrated {
            target_tip: target_tip.clone(),
        };
        assert_eq!(crate::prompt_revalidation::merge_request_delivery_decision(
            Some(&task), &envelope, &cached_landed,
        ), crate::prompt_revalidation::MergeRequestDelivery::Deliver);
        let mut closed = task.clone();
        closed.status = TaskStatus::Closed;
        assert!(matches!(crate::prompt_revalidation::merge_request_delivery_decision(
            Some(&closed), &envelope, &cached_landed,
        ), crate::prompt_revalidation::MergeRequestDelivery::SuppressResolved { .. }));
        let inbox_core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
        inbox_core.set_agent_id_for_testing("supervisor-id".into());
        #[cfg(feature = "mcp-proxy")]
        let inbox = CasService::new(inbox_core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let inbox = CasService::new(inbox_core);
        let inbox = response_text(inbox.inbox_poll(serde_json::from_value(
            serde_json::json!({"action": "inbox_poll"}),
        ).unwrap()).await.unwrap());
        assert!(inbox.contains("Fresh worker delivery"), "{inbox}");
        assert!(inbox.contains(note), "{inbox}");
    } else {
        assert_queued_receipt(&response);
        let rows = crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap();
        let envelope = rows.iter().find_map(|row|
            crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt)
        ).expect("live source merge request reaches supervisor queue");
        assert_eq!(envelope.branch_tip, published_tip);
        assert_eq!(envelope.target_branch_tip, target_tip);
        // Once that exact published delivery lands, suppression is valid.
        git(repo, &["merge", "-q", "--no-ff", &published_tip, "-m", "merge current delivery"]);
        git(repo, &["push", "-q", "origin", "main"]);
        let mut request = message_request(true);
        request.task_id = Some("cas-874e".into());
        let landed = response_text(service.message_send(request).await.unwrap());
        assert!(landed.contains("Merge already landed"), "{landed}");
        assert!(landed.contains(&published_tip), "{landed}");
    }
}

/// A parked per-task branch can be rebased and force-pushed after the
/// merge request anchor was recorded. A message cannot stand in for the
/// exact-tip checks at close or advertise an anchor the store never wrote.
#[tokio::test(flavor = "current_thread")]
async fn merge_request_rebase_force_push_requires_repark_before_envelope_cas749f() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("host repo schema");
    let origin = tempfile::tempdir().expect("bare origin");
    git(origin.path(), &["init", "-q", "--bare"]);
    let project = tempfile::tempdir().expect("temporary project");
    let repo = project.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::create_dir(repo.join(".cas")).expect("Cassy directory");
    std::fs::write(
        repo.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-4a65-message-test\"\n",
    )
    .expect("Cassy config");
    std::fs::write(repo.join("base.txt"), "base\n").expect("base file");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
    let base = crate::git_evidence::resolve_branch_sha(repo, "HEAD").expect("base SHA");
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);

    let branch = "factory/worker-a-cas-4a65";
    git(repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("delivery.txt"), "parked task delivery\n")
        .expect("delivery file");
    git(repo, &["add", "delivery.txt"]);
    git(repo, &["commit", "-qm", "cas-4a65 delivery"]);
    let old_anchor = crate::git_evidence::resolve_branch_sha(repo, "HEAD")
        .expect("pre-rebase anchor");
    git(repo, &["push", "-q", "origin", branch]);

    // Advance the target independently, then rewrite the parked task
    // commit onto it just as a worker does before force-pushing a rebase.
    git(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("main-only.txt"), "new target base\n")
        .expect("updated target file");
    git(repo, &["add", "main-only.txt"]);
    git(repo, &["commit", "-qm", "advance target before rebase"]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["checkout", "-q", branch]);
    git(repo, &["rebase", "--onto", "main", &base]);
    let live_tip = crate::git_evidence::resolve_branch_sha(repo, "HEAD")
        .expect("rebased source SHA");
    git(repo, &["push", "-q", "--force", "origin", branch]);
    assert_ne!(old_anchor, live_tip, "rebase must replace the parked SHA");
    assert!(
        !crate::git_evidence::git_commit_is_ancestor(repo, &old_anchor, &live_tip),
        "rebased source must no longer descend from the stored anchor"
    );

    let cas_root = repo.join(".cas");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".into(), "worker-a".into());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");
    let mut supervisor = Agent::new("supervisor-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).expect("register supervisor");
    core.set_agent_id_for_testing(worker.id.clone());
    let tasks = core.open_task_store().expect("task store");
    let mut task = Task::new("cas-4a65".into(), "rebased delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.name);
    task.deliverables.factory_branch_anchor = Some(old_anchor.clone());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-4a65-message-test".into(),
        target_branch: "main".into(),
    });
    tasks.add(&task).expect("add parked task");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let mut request = message_request(true);
    request.task_id = Some(task.id.clone());
    let response = response_text(service.message_send(request).await.expect("merge request"));
    assert!(response.contains("RE-PARK") && response.contains(&live_tip)
        && response.contains("task action=close id=cas-4a65"), "{response}");
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(old_anchor.as_str()));
    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    assert!(!rows.iter().any(|row| {
        crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt)
            .is_some_and(|envelope| envelope.task_id == task.id)
    }), "a mergeable envelope cannot be queued ahead of its persisted park");
}

#[tokio::test(flavor = "current_thread")]
async fn merge_request_refreshes_stale_source_before_landed_suppression_gh1179() {
    stale_source_merge_request_gh1179(false, false, TaskStatus::AwaitingMerge).await;
}

#[tokio::test(flavor = "current_thread")]
async fn merge_request_failed_source_refresh_never_claims_landed_gh1179() {
    stale_source_merge_request_gh1179(true, false, TaskStatus::AwaitingMerge).await;
}

#[tokio::test(flavor = "current_thread")]
async fn local_merge_request_keeps_local_authority_with_offline_origin_gh1179() {
    stale_source_merge_request_gh1179(true, true, TaskStatus::AwaitingMerge).await;
}

#[tokio::test(flavor = "current_thread")]
async fn reopened_merge_request_refreshes_stale_historical_tip_gh1179() {
    stale_source_merge_request_gh1179(false, false, TaskStatus::InProgress).await;
}

#[tokio::test(flavor = "current_thread")]
async fn reopened_merge_request_offline_still_queues_gh1179() {
    stale_source_merge_request_gh1179(true, false, TaskStatus::InProgress).await;
}

#[test]
fn unsafe_merge_request_source_still_refuses_gh1179() {
    let repo = tempfile::tempdir().unwrap();
    let error = crate::prompt_revalidation::refresh_merge_request_source(
        repo.path(), "-unsafe", cas_types::DeliveryMode::LocalMerge,
    ).expect_err("unsafe source names must refuse before any Git probe");
}

/// GH #734: a worker in one factory session must not inherit the newest
/// supervisor from a sibling session on the same clone. Explicit names
/// remain valid same-clone recipients, and their rows belong to the named
/// supervisor's session.
#[tokio::test(flavor = "current_thread")]
async fn shared_clone_worker_messages_follow_the_registered_owner_session() {
    let _env = TestEnvGuard::with_optional_vars(&[
        // Deliberately inherit the sibling session too: persisted worker
        // ownership must outrank both stale ambient routing variables.
        ("CAS_FACTORY_SESSION", Some("factory-b")),
        ("CAS_SUPERVISOR_NAME", Some("supervisor-b")),
        ("CAS_AGENT_ROLE", None),
    ]);
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");

    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_a = Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    supervisor_a.factory_session = Some("factory-a".to_string());
    agents.register(&supervisor_a).expect("register owning supervisor");
    let mut supervisor_b = Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".to_string());
    agents.register(&supervisor_b).expect("register sibling supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());

    let owner_result = service
        .message_send(message_request_to("supervisor"))
        .await
        .expect("owner message is delivered");
    assert_queued_receipt(&response_text(owner_result));
    let explicit_result = service
        .message_send(message_request_to("supervisor-b"))
        .await
        .expect("explicit live supervisor message is delivered");
    assert_queued_receipt(&response_text(explicit_result));

    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    assert_eq!(rows.len(), 2);
    let owner_row = rows
        .iter()
        .find(|row| row.target == "supervisor-a")
        .expect("logical supervisor target resolves to factory-a owner");
    assert_eq!(owner_row.factory_session.as_deref(), Some("factory-a"));
    let explicit_row = rows
        .iter()
        .find(|row| row.target == "supervisor-b")
        .expect("explicit supervisor target remains accepted");
    assert_eq!(explicit_row.factory_session.as_deref(), Some("factory-b"));

    // GH #2232: an Active row with an expired heartbeat used to be listed
    // as live in the same refusal that claimed no supervisor belonged.
    let mut task = Task::new("cas-owner-report".into(), "report status".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    core.open_task_store().unwrap().add(&task).unwrap();
    let mut status = message_request_to("supervisor");
    status.kind = Some("status".into());
    status.task_id = Some(task.id);
    let mut expired = agents.get(&supervisor_a.id).unwrap();
    expired.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(601);
    agents.update(&expired).unwrap();
    let error = service.message_send(status.clone()).await.unwrap_err();
    let data = error.data.unwrap();
    assert_eq!(data["rule_id"], "worker_supervisor_unresolved");
    assert_eq!(data["reason"], "owner_unavailable");
    let owner = data["supervisors"].as_array().unwrap().iter()
        .find(|row| row["id"] == supervisor_a.id).unwrap();
    assert_eq!(owner["factory_session"], "factory-a");
    assert_eq!(owner["live"], false);
    assert_eq!(owner["status"], "active");
    assert!(crate::store::open_prompt_queue_store(&cas_root).unwrap().peek_all(10).unwrap().is_empty());

    expired.status = cas_types::AgentStatus::Shutdown;
    expired.last_heartbeat = chrono::Utc::now();
    agents.update(&expired).unwrap();
    let error = service.message_send(status.clone()).await.unwrap_err();
    assert_eq!(error.data.unwrap()["reason"], "owner_unavailable");
    expired.status = cas_types::AgentStatus::Active;
    agents.update(&expired).unwrap();
    let mut competing = Agent::new("competing-owner-id".into(), "competing-owner".into());
    competing.role = AgentRole::Supervisor;
    competing.factory_session = Some("factory-a".into());
    agents.register(&competing).unwrap();
    let error = service.message_send(status).await.unwrap_err();
    assert_eq!(error.data.unwrap()["reason"], "ambiguous_owner");
    assert!(crate::store::open_prompt_queue_store(&cas_root).unwrap().peek_all(10).unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn typed_worker_respawn_queues_one_recycle_cas_53ed() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let mut worker = Agent::new("worker-id".into(), "worker-a".into());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".into());
    for (key, value) in [("worker_cli", "codex"), ("worker_model", "gpt-6.1-sol"),
        ("worker_effort", "high"), ("worker_account_dir", "/fixture/.codex-work")] {
        worker.metadata.insert(key.into(), value.into());
    }
    agents.register(&worker).unwrap();
    let mut owner = Agent::new("owner-id".into(), "owner".into());
    owner.role = AgentRole::Supervisor;
    owner.factory_session = worker.factory_session.clone();
    agents.register(&owner).unwrap();
    let mut sibling = Agent::new("sibling-id".into(), "sibling".into());
    sibling.role = AgentRole::Supervisor;
    sibling.factory_session = Some("factory-b".into());
    agents.register(&sibling).unwrap();
    let tasks = core.open_task_store().unwrap();
    let mut task = Task::new("cas-respawn".into(), "Resume checkpoint".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).unwrap();
    let artifacts = crate::config::resolved_factory_artifacts_root(None);
    let handoff = crate::config::factory_task_artifact_dirs(&root, &artifacts, &task.id)[0].join("HANDOFF.md");
    std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    std::fs::write(&handoff, "next command: finish the focused test\n").unwrap();
    core.set_agent_id_for_testing(worker.id.clone());
    let service = gh_1171_service(&core);
    let mut request = message_request_to("supervisor");
    request.kind = Some("respawn".into());
    request.urgent = Some(true);
    request.wake = Some(true);
    request.task_id = Some(task.id.clone());
    request.message = Some("status: in_progress\nneed: respawn from HANDOFF.md".into());
    let mut foreign = request.clone();
    foreign.target = Some(sibling.name.clone());
    assert!(service.message_send(foreign).await.is_err());
    let owner_core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    owner_core.set_agent_id_for_testing(owner.id.clone());
    assert!(gh_1171_service(&owner_core).message_send(request.clone()).await.is_err());
    let response = service.message_send(request.clone()).await.expect("typed respawn accepted");
    assert_eq!(response.structured_content.unwrap()["respawn_queued"], true);
    let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
    let queued = spawns.peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].action, cas_store::SpawnAction::Recycle);
    assert_eq!(queued[0].worker_names, [worker.name.clone()]);
    assert_eq!(queued[0].factory_session, worker.factory_session);
    let recipe: cas_mux::WorkerSpec = serde_json::from_str(queued[0].worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(recipe.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(recipe.model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(recipe.effort, Some(cas_mux::Effort::High));
    assert_eq!(recipe.config_dir.as_deref(), Some("/fixture/.codex-work"));
    // Consume the lifecycle row: rate limiting must survive dequeue and a new service.
    spawns.mark_processed(queued[0].id).unwrap();
    let restarted = gh_1171_service(&core);
    let response = restarted.message_send(request).await.unwrap();
    assert_eq!(response.structured_content.unwrap()["respawn_queued"], false);
    assert!(spawns.peek(10).unwrap().is_empty());
    assert_eq!(tasks.get(&task.id).unwrap().assignee, task.assignee);
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    let messages = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert!(!messages.is_empty());
    assert!(messages.iter().all(|row| row.target == owner.name
        && !row.urgent
        && crate::supervisor_message_wakes::quiet(&row.prompt)
        && crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt).is_none()));
    let resume = crate::ui::factory::enqueue_context_resume_brief(
        &root, &owner.name, worker.factory_session.as_deref(), &worker.name,
    ).unwrap().unwrap();
    let messages = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    let brief = messages.iter().find(|row| row.id == resume).unwrap();
    assert_eq!(brief.target, worker.name);
    // The replacement consumes this exact checkpoint path from its resume brief.
    assert!(brief.prompt.contains(handoff.to_str().unwrap()));
}

#[tokio::test(flavor = "current_thread")]
async fn worker_status_and_ready_kinds_are_scoped_to_the_same_session_supervisor() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");

    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_a =
        Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    supervisor_a.factory_session = Some("factory-a".to_string());
    agents
        .register(&supervisor_a)
        .expect("register owning supervisor");
    let mut supervisor_b =
        Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".to_string());
    agents
        .register(&supervisor_b)
        .expect("register sibling supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());

    for (kind, expected) in [
        (
            "status",
            crate::prompt_revalidation::WorkerActionKind::Status,
        ),
        ("ready", crate::prompt_revalidation::WorkerActionKind::Ready),
    ] {
        let mut request = message_request_to("supervisor");
        request.kind = Some(kind.to_string());
        if kind == "status" {
            request.summary = Some("status\nsummary\r\nline\tend".into());
        }
        let response = response_text(
            service
                .message_send(request)
                .await
                .expect("same-session worker action is queued"),
        );
        assert_queued_receipt(&response);
        let rows = crate::store::open_prompt_queue_store(&cas_root)
            .unwrap()
            .poll_all(10)
            .unwrap();
        let row = rows.last().expect("typed worker row");
        if kind == "status" {
            assert_eq!(
                row.summary.as_deref(),
                Some("status summary line end"),
                "message summaries remain one line and contain no controls"
            );
        }
        assert_eq!(row.target, "supervisor-a");
        assert_eq!(
            crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt)
                .map(|envelope| envelope.kind),
            Some(expected)
        );
    }

    // cas-fc42: a typed ready message with a short SHA is recorded on the
    // worker's own task, and the director's readiness accepts that SHA as
    // the pushed tip it prefixes, never another tip.
    let tip = "abcdef1234567890abcdef1234567890abcdef12";
    let tasks = core.open_task_store().expect("task store");
    let mut task = Task::new("cas-fc42-test".to_string(), "ready by message".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).expect("add worker task");
    let mut ready = message_request_to("supervisor");
    ready.kind = Some("ready".to_string());
    ready.task_id = Some(task.id.clone());
    ready.message = Some(format!(
        "status: ready\ntip: {} on factory/worker-a-cas-fc42; worktree: clean\nproof: named tests pass",
        &tip[..9]
    ));
    service.message_send(ready).await.expect("ready message is queued");
    let task = tasks.get("cas-fc42-test").expect("task");
    assert!(crate::ui::factory::delivery_marked_ready(&task, tip), "{}", task.notes);
    assert!(!crate::ui::factory::delivery_marked_ready(
        &task,
        "abcdef1299999990abcdef1234567890abcdef12"
    ));

    for (kind,wake,body) in [
        ("receipt",None,"The delivery was received."),
        ("answer",Some(false),"A field report that can wait."),
    ] {
        let mut request=message_request_to("supervisor");
        request.kind=Some(kind.into());request.wake=wake;request.message=Some(body.into());
        service.message_send(request).await.expect("quiet message remains deliverable");
        let rows=crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap();
        let row=rows.iter().find(|row|row.prompt.contains(body))
            .expect("quiet body retained");
        assert!(crate::supervisor_message_wakes::quiet(&row.prompt),"{kind}: {}",row.prompt);
    }

    let mut cross_session = message_request_to("supervisor-b");
    cross_session.kind = Some("status".to_string());
    let error = service
        .message_send(cross_session)
        .await
        .expect_err("typed status cannot target a sibling session");
}

/// cas-6920: classify each acknowledgement before its labels and other
/// messages become part of the queued body.
#[tokio::test(flavor = "current_thread")]
async fn folded_worker_acknowledgements_remain_inbox_only_cas_6920() {
    let _env = TestEnvGuard::temp_home();
    let mut failures = Vec::new();
    for (case, messages, quiet) in [
        ("acknowledgements", [("ok", None), ("thanks", None)], true),
        (
            "quiet then action",
            [("ok", None), ("Choose the release scope", None)],
            false,
        ),
        (
            "action then quiet",
            [("Choose the release scope", None), ("thanks", None)],
            false,
        ),
        (
            "identical quiet resend",
            [
                ("Choose the release scope", None),
                ("Choose the release scope", Some(false)),
            ],
            false,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let cas_root = root.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
        let worker = register_gh_1171_fleet(&core, false);
        let agents = core.open_agent_store().unwrap();
        let mut supervisor = agents.get("supervisor-a-id").unwrap();
        supervisor.factory_session = worker.factory_session.clone();
        agents.update(&supervisor).unwrap();
        core.set_agent_id_for_testing(worker.id.clone());
        let service = gh_1171_service(&core);
        for (body, wake) in messages {
            let mut request = message_request_to("supervisor");
            request.kind = Some("status".into());
            request.message = Some(body.into());
            request.wake = wake;
            service.message_send(request).await.unwrap();
        }
        let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
        let rows = queue.peek_all(10).unwrap();
        let row = rows.last().expect("the latest message remains readable");
        let transports = queue
            .peek_for_targets(&[&supervisor.name], worker.factory_session.as_deref(), 10)
            .unwrap();
        let recipient_core = crate::mcp::server::CasCore::with_daemon(cas_root, None, None);
        recipient_core.set_agent_id_for_testing(supervisor.id.clone());
        let request = serde_json::from_value(serde_json::json!({
            "action": "inbox_poll", "notification_id": row.id,
        }))
        .unwrap();
        let full = response_text(
            gh_1171_service(&recipient_core)
                .inbox_poll(request)
                .await
                .unwrap(),
        );
        if rows.len() != 1
            || crate::supervisor_message_wakes::quiet(&row.prompt) != quiet
            || !transports.is_empty()
            || messages
                .iter()
                .any(|(body, _)| !row.prompt.contains(body) || !full.contains(body))
        {
            failures.push(format!(
                "{case}: pending={}, transports={}, quiet={}, prompt={}, full={full}",
                rows.len(),
                transports.len(),
                crate::supervisor_message_wakes::quiet(&row.prompt),
                row.prompt
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "folded message delivery lost bodies or wake intent:\n{}",
        failures.join("\n")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cas_ad3d_named_long_poll_does_not_repeat_the_consumed_body() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-a");
    env.set("CAS_AGENT_NAME", "supervisor-a");
    env.set("CAS_AGENT_ROLE", "supervisor");
    for claimed in [false, true] {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", if claimed { "claude" } else { "codex" });
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
        register_gh_1171_fleet(&core, false);
        let agents = core.open_agent_store().unwrap();
        let mut supervisor = agents.get("supervisor-a-id").unwrap();
        supervisor.factory_session = Some("factory-a".into());
        agents.update(&supervisor).unwrap();
        core.set_agent_id_for_testing(supervisor.id.clone());
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let long = "Complete delivery evidence. ".repeat(110);
        let id = queue
            .enqueue_with_session("worker-a", "supervisor-a", &long, "factory-a")
            .unwrap();
        let untouched = queue
            .enqueue_with_session("worker-a", "supervisor-a", "Another request", "factory-a")
            .unwrap();
        let held = queue
            .surface_for_recipient_within_budget(
                "supervisor-a",
                Some("factory-a"),
                cas_store::HookDrain::Unseen,
                1,
                1_000,
            )
            .unwrap();
        assert!(held.rows.is_empty());
        assert_eq!(held.over_budget.first().map(|(row, _)| *row), Some(id));
        if claimed {
            assert!(queue.claim_recipient_transport(id, "supervisor-a").unwrap());
        }
        let service = gh_1171_service(&core);
        let named_poll = async |notification_id| {
            response_text(service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "notification_id":notification_id, "limit":1
                    }))
                    .unwrap(),
                )
                .await
                .unwrap())
        };
        let response = named_poll(id).await;
        assert!(response.contains(&long));
        let repeat = named_poll(id).await;
        assert!(!repeat.contains(&long), "settled named read: {repeat}");
        assert!(repeat.contains(&format!("[{id}]")), "{repeat}");
        // A scan may have read the old transport claim while this named poll
        // consumed it. Its delayed receipt must not replace the poll or its
        // settlement, including the next-turn recovery decision.
        queue
            .record_recipient_surfaced(id, "supervisor-a", cas_store::SurfacingSource::ObservedWake)
            .unwrap();
        assert_eq!(
            queue.recipient_receipt(id, "supervisor-a").unwrap(),
            Some(cas_store::SurfacingSource::InboxPoll)
        );
        let input = crate::hooks::HookInput {
            agent_role: Some("supervisor".into()),
            session_id: "sup-session".into(),
            ..Default::default()
        };
        let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
        let next = crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
            &root,
            &input,
            chrono::Utc::now() + chrono::Duration::seconds(1),
            &mut budget,
        );
        assert!(
            next.and_then(|out| out.text).is_none(),
            "a named body read must not be injected at the next turn"
        );
        assert!(
            queue
                .peek_for_targets(&["supervisor-a"], Some("factory-a"), 10)
                .unwrap()
                .iter()
                .all(|row| row.id != id)
        );
        assert!(
            queue
                .recipient_receipt(untouched, "supervisor-a")
                .unwrap()
                .is_none(),
            "named consumption must not settle other mail"
        );
        assert!(
            queue
                .message_delivery_report(id)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
        let blocker = "<cas-blocker worker=\"worker-a\" task_id=\"cas-proof\">Choose a repair.</cas-blocker>";
        let blocker_id = queue
            .enqueue_with_session("worker-a", "supervisor-a", blocker, "factory-a")
            .unwrap();
        let merge = "<cas-merge-request>{\"task_id\":\"cas-proof\",\"branch_tip\":\"abc\",\"target_branch\":\"main\",\"target_branch_tip\":\"def\"}</cas-merge-request>";
        let merge_id = queue
            .enqueue_with_session("worker-a", "supervisor-a", merge, "factory-a")
            .unwrap();
        let poll_turn = chrono::Utc::now();
        let batch = response_text(
            service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "limit":3
                    }))
                    .unwrap(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(batch.matches("Another request").count(), 1, "{batch}");
        assert_eq!(batch.matches(blocker).count(), 1, "{batch}");
        assert_eq!(batch.matches(merge).count(), 1, "{batch}");
        assert_eq!(batch.lines().filter(|line| line.starts_with("**[")).count(), 3, "{batch}");
        assert!(batch.lines().next().unwrap().chars().count() <= 80, "{batch}");
        let same_turn =
            crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
                &root, &input, poll_turn, &mut budget,
            );
        assert!(same_turn.and_then(|out| out.text).is_none());
        let repeated =
            crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
                &root,
                &input,
                chrono::Utc::now() + chrono::Duration::seconds(1),
                &mut budget,
            )
            .and_then(|out| out.text)
            .unwrap();
        assert!(!repeated.contains("Another request")); // pin: an ordinary polled body is recovered by reference.
        assert!(repeated.contains(&format!("Message {untouched}:")), "{repeated}");
        assert_eq!(repeated.matches(blocker).count(), 1, "{repeated}");
        assert_eq!(repeated.matches(merge).count(), 1, "{repeated}");
        assert!(!repeated.contains(&long));

        for (id, body) in [(blocker_id, blocker), (merge_id, merge)] {
            queue.acknowledge_for_recipients(id, &["supervisor-a".into()], None).unwrap();
            let acknowledged = named_poll(id).await;
            assert!(!acknowledged.contains(body), "{acknowledged}");
            assert!(acknowledged.contains(&format!("[{id}]")), "{acknowledged}");
        }
    }
}

/// cas-bfef: a supervisor pane that was handed only a wake line has not had
/// the body. Its first named poll delivers it; the next names the receipt.
#[tokio::test(flavor = "current_thread")]
async fn cas_bfef_named_poll_after_a_wake_line_is_the_first_delivery() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-a");
    env.set("CAS_AGENT_NAME", "supervisor-a");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    register_gh_1171_fleet(&core, false);
    let agents = core.open_agent_store().unwrap();
    let mut supervisor = agents.get("supervisor-a-id").unwrap();
    supervisor.factory_session = Some("factory-a".into());
    agents.update(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let body = "choose retry or abandon";
    let id = queue
        .enqueue_with_session(
            "worker-a",
            "supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(body, "ask"),
            "factory-a",
        )
        .unwrap();
    // The daemon's handoff, then the turn its pointer wake started.
    assert!(queue.claim_recipient_transport(id, "supervisor").unwrap());
    queue.mark_transport_delivered(id).unwrap();
    let hook: crate::hooks::HookInput = serde_json::from_value(serde_json::json!({
        "session_id": "sup-session", "hook_event_name": "UserPromptSubmit",
        "agent_role": "supervisor", "agent_id": "supervisor@factory-a", "cwd": "/tmp",
        "prompt": crate::ui::factory::daemon::runtime::delivery::pointer_wake_payload("worker-a", Some(id)),
    }))
    .unwrap();
    let surfaced =
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(Some(&root), &hook)
            .unwrap();
    assert!(surfaced.contains(&format!("(msg {id})")), "{surfaced}"); // pin: the hook handed over the wake line.
    assert!(!surfaced.contains(body), "{surfaced}"); // pin: and not the body.
    assert_eq!(
        queue.recipient_receipt(id, "supervisor-a").unwrap(),
        Some(cas_store::SurfacingSource::HookSurfaced)
    );

    let service = gh_1171_service(&core);
    let poll = async || {
        response_text(
            service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "notification_id":id, "limit":1
                    }))
                    .unwrap(),
                )
                .await
                .unwrap(),
        )
    };
    let header = |response: &str| {
        response
            .lines()
            .find(|line| line.starts_with(&format!("**[{id}]")))
            .unwrap_or_else(|| panic!("no row header: {response}"))
            .to_string()
    };
    let provenance = |response: &str| {
        response
            .lines()
            .find(|line| line.starts_with(&format!("[cas #{id} ")))
            .unwrap_or_else(|| panic!("no provenance line: {response}"))
            .to_string()
    };
    let first = poll().await;
    assert!(first.contains(body), "{first}");
    assert!(!header(&first).contains(INBOX_REDELIVERY_MARKER), "{first}");
    assert!(!first.contains(&format!("marked {INBOX_REDELIVERY_MARKER}")), "{first}");
    assert!(provenance(&first).contains(" first]"), "{first}");
    let second = poll().await;
    assert!(!second.contains(body), "{second}");
    assert!(header(&second).contains(&format!("[{id}]")), "{second}");
}

/// GH #1171: a worker's `target=supervisor` failed with "Cannot resolve
/// 'supervisor'" while its supervisor was live and messaging it, because
/// that supervisor's row carried no factory session and a second
/// supervisor shared the clone. Resolution stays session-scoped: the
/// worker's session metadata names its supervisor, a sole sessionless
/// live supervisor is accepted, and another stamped session's supervisor
/// is never chosen.
fn register_gh_1171_fleet(core: &crate::mcp::server::CasCore, with_b: bool) -> Agent {
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_a = Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    // Registered from a process without CAS_FACTORY_SESSION.
    supervisor_a.factory_session = None;
    agents.register(&supervisor_a).expect("register unstamped supervisor");
    if with_b {
        let mut supervisor_b =
            Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
        supervisor_b.role = AgentRole::Supervisor;
        supervisor_b.factory_session = Some("factory-b".to_string());
        agents.register(&supervisor_b).expect("register sibling supervisor");
    }
    worker
}

fn gh_1171_service(core: &crate::mcp::server::CasCore) -> CasService {
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());
    service
}

#[tokio::test(flavor = "current_thread")]
async fn worker_supervisor_target_follows_session_metadata_to_an_unstamped_supervisor_gh_1171()
{
    let env = TestEnvGuard::temp_home();
    let sessions = env.home().join(".cas").join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions dir");
    std::fs::write(
        sessions.join("factory-a.json"),
        r#"{"name":"factory-a","supervisor":{"name":"supervisor-a"},"workers":[]}"#,
    )
    .expect("session metadata");
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let worker = register_gh_1171_fleet(&core, true);
    core.set_agent_id_for_testing(worker.id.clone());

    let result = gh_1171_service(&core)
        .message_send(message_request_to("supervisor"))
        .await
        .expect("target=supervisor resolves while the owning supervisor is live");
    assert_queued_receipt(&response_text(result));
    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "supervisor-a", "never the sibling session's supervisor");
}

#[tokio::test(flavor = "current_thread")]
async fn worker_supervisor_target_accepts_the_sole_sessionless_live_supervisor_gh_1171() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let worker = register_gh_1171_fleet(&core, true);
    core.set_agent_id_for_testing(worker.id.clone());

    gh_1171_service(&core)
        .message_send(message_request_to("supervisor"))
        .await
        .expect("the only sessionless live supervisor owns the worker");
    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "supervisor-a");
}

#[tokio::test(flavor = "current_thread")]
async fn worker_supervisor_target_never_borrows_another_sessions_supervisor_gh_1171() {
    let env = TestEnvGuard::temp_home();
    let sessions = env.home().join(".cas/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    // Stale session metadata cannot overrule the live registry's owner.
    std::fs::write(sessions.join("factory-a.json"),
        r#"{"name":"factory-a","supervisor":{"name":"supervisor-b"},"workers":[]}"#).unwrap();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_b = Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".to_string());
    agents.register(&supervisor_b).expect("register sibling supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    let error = gh_1171_service(&core)
        .message_send(message_request_to("supervisor"))
        .await
        .expect_err("another session's supervisor is not this worker's");

    let data = error.data.unwrap();
    assert_eq!(data["reason"], "no_session_owner");
    assert_eq!(data["supervisors"][0]["name"], "supervisor-b");
    assert_eq!(data["supervisors"][0]["factory_session"], "factory-b");
    assert!(crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn message_requires_a_non_empty_summary() {
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root, None, None);

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "supervisor",
        "summary": "   ",
        "message": "body",
    }))
    .expect("blank-summary message request");
    let error = service
        .message_send(request)
        .await
        .expect_err("blank summary must be rejected");
}

fn assignment_message_fixture() -> (tempfile::TempDir, CasService) {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for (id, name, role) in [
        ("supervisor-id", "supervisor", AgentRole::Supervisor),
        ("worker-id", "eager-cobra-57", AgentRole::Worker),
    ] {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = role;
        agent.factory_session = Some("assignment-test".into());
        agents.register(&agent).unwrap();
    }
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    for (id, status) in [
        ("cas-3e24", TaskStatus::Closed),
        ("cas-fba9", TaskStatus::Open),
    ] {
        let mut task = Task::new(id.into(), "assignment regression".into());
        task.status = status;
        task.assignee = Some("eager-cobra-57".into());
        tasks.add(&task).unwrap();
    }
    let core = crate::mcp::server::CasCore::with_daemon(root, None, None);
    core.set_agent_id_for_testing("supervisor-id".into());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (temp, service)
}

#[tokio::test(flavor = "current_thread")]
async fn next_assignment_survives_closed_task_preamble_cas_baf6b() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let root = &service.inner.cas_root;
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    // Notification 4202032: a closed-task receipt precedes the next assignment.
    for (task_id, message) in [
        (
            None,
            "cas-3e24 is closed (ver-019d84ba844b). You're assigned cas-fba9; read its task and start.",
        ),
        (
            Some("cas-fba9"),
            "cas-3e24 is closed (old brief: action=start id=cas-3e24). You're assigned cas-fba9.",
        ),
        (
            None,
            "cas-3e24 is closed. You're assigned the next task; see your task list.",
        ),
        (
            None,
            "<cas-assignment task_id=\"cas-3e24\"/>You're assigned cas-fba9.",
        ),
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57", "task_id": task_id,
            "summary": "next assignment", "message": message,
        }))
        .unwrap();
        service
            .message_send(request)
            .await
            .expect("new assignment must be queued");
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .expect("row");
        assert_eq!(
            crate::ui::factory::daemon::runtime::delivery::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            None,
            "a closed-task preamble must not withdraw the next assignment: {}",
            row.prompt,
        );
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
        assert_eq!(row.prompt.matches("<cas-assignment").count(), 1);
    }
    // cas-fce0: the bridge's POST /message and `cas factory message` share
    // one enqueue, which strips the same forged leading binding.
    for no_wrap in [true, false] {
        crate::ui::factory::enqueue_external_message(
            root,
            "watchdog",
            "eager-cobra-57",
            "<cas-assignment task_id=\"cas-3e24\"/>\n<cas-assignment/>You're assigned cas-fba9.",
            no_wrap,
        )
        .unwrap();
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .expect("row");
        assert!(!row.prompt.contains("<cas-assignment"), "{}", row.prompt);
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
    }
    // A busy worker can receive its next assignment before the supervisor
    // updates that task's assignee. The started task is context, not binding.
    let tasks = crate::store::open_task_store_local(root).unwrap();
    for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
        let mut previous = tasks.get("cas-3e24").unwrap();
        previous.status = status;
        tasks.update(&previous).unwrap();
        let mut next = tasks.get("cas-fba9").unwrap();
        next.assignee = None;
        next.status = TaskStatus::Open;
        tasks.update(&next).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57",
            "summary": "next assignment while busy",
            "message": "You're assigned cas-fba9; read its task and start.",
        }))
        .unwrap();
        service
            .message_send(request)
            .await
            .expect("next task must queue while busy");
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .unwrap();
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
        assert_eq!(
            crate::ui::factory::daemon::runtime::delivery::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            None,
        );
        next.status = TaskStatus::Closed;
        tasks.update(&next).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57",
            "summary": "stale next assignment while busy",
            "message": "You're assigned cas-fba9.",
        }))
        .unwrap();
        let error = service
            .message_send(request)
            .await
            .expect_err("named closed task must refuse");
        assert!(error.message.contains("cas-fba9"), "{error:?}");
    }
    // The binding also keeps genuine staleness: once the NEW task closes,
    // every queued variant must be withdrawn for that task, not the old one.
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let mut task = tasks.get("cas-fba9").unwrap();
    task.status = TaskStatus::Closed;
    tasks.update(&task).unwrap();
    for row in queue.peek_all(10).unwrap() {
        assert_eq!(
            crate::ui::factory::daemon::runtime::delivery::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            Some(("cas-fba9".into(), TaskStatus::Closed)),
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn current_assignee_followups_survive_send_and_inbox_gh1421() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let root = &service.inner.cas_root;
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("worker-id".into());
    #[cfg(feature = "mcp-proxy")]
    let worker = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let worker = CasService::new(core);

    for owner in ["eager-cobra-57", "worker-id"] {
        for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
            for task_id in [None, Some("cas-fba9")] {
                for kind in [None, Some("answer")] {
                    let mut task = tasks.get("cas-fba9").unwrap();
                    task.status = status;
                    task.assignee = Some(owner.into());
                    tasks.update(&task).unwrap();
                    let before = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
                    let body = format!(
                        "Continue the assigned task; repair its recorded branch boundary. {owner}/{status}/{task_id:?}/{kind:?}"
                    );
                    let request = serde_json::from_value(serde_json::json!({
                        "action": "message", "target": "eager-cobra-57", "task_id": task_id,
                        "kind": kind, "wake": false,
                        "summary": "branch recovery answer", "message": body,
                    })).unwrap();
                    service.message_send(request).await.expect("current owner receives follow-up");
                    let row = queue.peek_all(100).unwrap().into_iter().max_by_key(|row| row.id).unwrap();
                    assert!(row.prompt.ends_with(&body)); // Exact caller payload is data.
                    assert_eq!(
                        crate::ui::factory::daemon::runtime::delivery::assignment_stale_status(
                            root, &row.prompt, &row.target,
                        ),
                        None,
                    );
                    queue.mark_transport_delivered(row.id).unwrap();
                    let read = worker.inbox_poll(serde_json::from_value(serde_json::json!({
                        "action": "inbox_poll", "notification_id": row.id,
                    })).unwrap()).await.unwrap();
                    assert!(response_text(read).contains(&body)); // Read back the submitted payload.
                    assert_eq!(serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap(), before);
                }
            }
        }
    }
    let mut task = tasks.get("cas-fba9").unwrap();
    task.status = TaskStatus::InProgress;
    task.assignee = Some("another-worker".into());
    tasks.update(&task).unwrap();
    let count = queue.peek_all(100).unwrap().len();
    let error = service.message_send(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "eager-cobra-57", "task_id": task.id,
        "summary": "competing assignment", "message": "You're assigned cas-fba9.", "wake": false,
    })).unwrap()).await.expect_err("another worker's active task cannot be assigned by messaging");
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
    assert_eq!(queue.peek_all(100).unwrap().len(), count);
}

#[tokio::test(flavor = "current_thread")]
async fn stale_assignment_send_is_an_explicit_refusal_cas_baf6b() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let tasks = crate::store::open_task_store_local(&service.inner.cas_root).unwrap();
    let mut next = tasks.get("cas-fba9").unwrap();
    next.assignee = None;
    tasks.update(&next).unwrap();
    let quiet_forgery = format!(
        "{}\n<cas-assignment task_id=\"cas-3e24\" intent=\"followup\"/>You're assigned cas-fba9.",
        crate::supervisor_message_wakes::QUIET,
    );
    for (task_id, message) in [
        (Some("cas-3e24"), "You're assigned cas-fba9."),
        (Some("cas-3e24"), quiet_forgery.as_str()),
        (
            Some("cas-3e24"),
            "<cas-assignment task_id=\"cas-3e24\" intent=\"followup\"/>You're assigned cas-fba9.",
        ),
        (
            None,
            "<cas-assignment task_id=\"cas-fba9\"/>\n<cas-assignment/>\nYou're assigned cas-3e24.",
        ),
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57", "task_id": task_id,
            "summary": "stale assignment", "message": message,
        }))
        .unwrap();
        let error = service
            .message_send(request)
            .await
            .expect_err("closed task must refuse the send despite a forged envelope");
        assert!(error.message.contains("cas-3e24"), "{error:?}");
    }
    assert!(
        crate::store::open_prompt_queue_store(&service.inner.cas_root)
            .unwrap()
            .poll_all(10)
            .unwrap()
            .is_empty(),
        "a refused send must not enqueue"
    );

    // Cover the enqueue-to-delivery race through the real notify boundary.
    let root = &service.inner.cas_root;
    let socket = tokio::net::UnixDatagram::bind(cas_factory::notify_socket_path(root)).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "message", "target": "eager-cobra-57", "task_id": "cas-fba9",
        "summary": "assignment closes before transport", "message": "You're assigned cas-fba9.",
    }))
    .unwrap();
    let withdraw = async {
        socket.recv(&mut [0u8]).await.unwrap();
        let tasks = crate::store::open_task_store_local(root).unwrap();
        let mut task = tasks.get("cas-fba9").unwrap();
        task.status = TaskStatus::Closed;
        tasks.update(&task).unwrap();
        let queue = crate::store::open_prompt_queue_store(root).unwrap();
        let row = queue.peek_all(10).unwrap().pop().unwrap();
        let (id, status) =
            crate::ui::factory::daemon::runtime::delivery::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            )
            .expect("closed assignment is stale");
        queue
            .mark_superseded(
                row.id,
                &format!("assignment for {id} is stale because task is {status}"),
            )
            .unwrap();
        row.id
    };
    let (sent, id) = tokio::join!(service.message_send(request), withdraw);
    let error = sent.expect_err("a transport withdrawal must refuse the send");
    assert!(error.message.contains("cas-fba9"), "{error:?}");
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Suppressed);
    assert_eq!(
        report.pending_reason,
        Some(cas_store::PendingReason::SupersededStale)
    );
    assert!(report.delivered_at.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn message_cap_rejects_before_queueing() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    std::fs::write(
        cas_root.join("config.toml"),
        "[factory]\nmessage_max_chars = 5\n",
    )
    .expect("write test factory config");

    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    agents.init().expect("agent store init");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).expect("register supervisor");

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(worker.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "supervisor",
        "task_id": "cas-449b",
        "summary": "short summary",
        "message": "123456",
    }))
    .expect("over-cap message request");
    let error = service
        .message_send(request)
        .await
        .expect_err("over-cap message must be rejected");

    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    assert!(rows.is_empty(), "rejected message must not be queued: {rows:?}");
}

/// cas-6ee6 (GH #1006 item 1): a supervisor ruling over the cap is
/// delivered to the worker as its head plus the path of the artifact
/// holding the full text, instead of being refused.
#[tokio::test(flavor = "current_thread")]
async fn supervisor_over_cap_message_spills_to_artifact_and_is_delivered_cas_6ee6() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let artifacts = temp.path().join("artifacts");
    std::fs::write(
        cas_root.join("config.toml"),
        format!(
            "[factory]\nmessage_max_chars = 300\nartifacts_root = \"{}\"\n",
            artifacts.display()
        ),
    )
    .expect("write test factory config");

    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    agents.init().expect("agent store init");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).expect("register supervisor");

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let ruling = format!("RULING: {}", "keep the contract clause as written. ".repeat(30));
    assert!(ruling.chars().count() > 300);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "worker-a",
        "task_id": "cas-6ee6",
        "summary": "ruling",
        "message": ruling,
    }))
    .expect("over-cap supervisor message request");
    service
        .message_send(request)
        .await
        .expect("an over-cap supervisor message is delivered, not refused");

    let spilled: Vec<_> = std::fs::read_dir(
        crate::config::project_factory_artifacts_root(&cas_root, &artifacts).join("cas-6ee6"),
    )
    .expect("spill directory under artifacts_root/<project-key>/<task>")
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(spilled.len(), 1, "{spilled:?}");
    assert!(
        std::fs::read_to_string(&spilled[0]).unwrap().contains(&ruling),
        "the artifact holds the full text"
    );
    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .poll_all(10)
        .expect("queued messages");
    let row = rows
        .iter()
        .find(|row| row.target == "worker-a")
        .unwrap_or_else(|| panic!("message queued for the worker: {rows:?}"));
    // pin: the artifact spill envelope keeps this exact marker at the inline head.
    assert!(row.prompt.contains("RULING: keep the contract"), "{}", row.prompt);
    assert!(
        row.prompt.contains(&spilled[0].display().to_string()),
        "delivered message names the artifact: {}",
        row.prompt
    );
    // pin: the full ruling must stay out of the inline prompt after spilling.
    assert!(!row.prompt.contains(&ruling), "only the head is delivered inline");
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_supervisor_target_is_refused_before_queueing() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_FACTORY_SESSION", None),
        ("CAS_SUPERVISOR_NAME", None),
    ]);
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-unknown-target".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "lifecycle:manual",
        "summary": "should fail",
        "message": "This must never enter the queue.",
    }))
    .expect("unknown target request");
    let error = service
        .message_send(request)
        .await
        .expect_err("unknown target must be rejected");

    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .peek_all(10)
        .expect("peek queue");
    assert!(rows.is_empty(), "unknown target must not enqueue: {rows:?}");
}

#[test]
fn plain_names_are_distinct_from_reserved_row_sources() {
    for target in [
        "",
        "  ",
        "lifecycle:manual",
        "lifecycle-wake:42",
        "verification-dispatch:vd-1",
        "director-generated",
        "director-generated:task-1",
    ] {
        assert!(super::target_is_reserved_source(target), "{target:?}");
    }
    for target in [
        "not-born-yet",
        "lifecycle-worker",
        "verification-dispatcher",
    ] {
        assert!(!super::target_is_reserved_source(target), "{target}");
    }
}
