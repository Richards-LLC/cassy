use super::response_text;
use crate::bounded_process::Command;
use crate::tools::service::imports::*;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, Task, TaskStatus, WorkTarget};
use std::path::Path;

pub fn git(repo: &Path, args: &[&str]) {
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

pub fn message_request(merge_request: bool) -> AgentRequest {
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
    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let core = crate::server::CasCore::with_daemon(root.clone(), None, None);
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
    let core = crate::server::CasCore::with_daemon(root.clone(), None, None);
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
    let inbox_core = crate::server::CasCore::with_daemon(root.clone(), None, None);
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
    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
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

#[test]
fn unsafe_merge_request_source_still_refuses_gh1179() {
    let repo = tempfile::tempdir().unwrap();
    let error = crate::prompt_revalidation::refresh_merge_request_source(
        repo.path(), "-unsafe", cas_types::DeliveryMode::LocalMerge,
    ).expect_err("unsafe source names must refuse before any Git probe");
}

#[tokio::test(flavor = "current_thread")]
async fn message_requires_a_non_empty_summary() {
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::server::CasCore::with_daemon(cas_root, None, None);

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

/// cas-033a: at each cap a worker message is queued as written; one over it is
/// queued as a fitting preview whose path holds the exact text. Without an own
/// task or a contained directory, nothing is queued or stored.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn worker_over_cap_message_attaches_to_its_own_task_or_sends_nothing_cas_033a() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let artifacts = temp.path().join("artifacts");
    std::fs::write(
        cas_root.join("config.toml"),
        format!(
            "[factory]\nmessage_max_chars = 400\nmessage_max_chars_escalation = 450\nartifacts_root = \"{}\"\n",
            artifacts.display()
        ),
    )
    .expect("write test factory config");

    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    agents.init().expect("agent store init");
    for (id, name, role) in [
        ("worker-id", "worker-a", AgentRole::Worker),
        ("supervisor-id", "supervisor", AgentRole::Supervisor),
    ] {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = role;
        agent.factory_session = Some("factory-a".to_string());
        agents.register(&agent).expect("register agent");
    }
    let tasks = crate::store::open_task_store(&cas_root).expect("task store");
    tasks.init().expect("task store init");
    for (id, assignee) in [("cas-0001", "worker-a"), ("cas-0002", "worker-b")] {
        let mut task = Task::new(id.to_string(), "evidence".to_string());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(assignee.to_string());
        tasks.add(&task).expect("add task");
    }

    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing("worker-id".to_string());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let send = async |task_id: Option<&str>, blocker: bool, body: &str| {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "supervisor", "task_id": task_id,
            "blocker": blocker, "summary": "synthetic evidence", "message": body,
        }))
        .expect("worker message request");
        service.message_send(request).await
    };
    let prompts = || {
        crate::store::open_prompt_queue_store(&cas_root)
            .expect("prompt queue")
            .poll_all(10)
            .expect("queued messages")
            .into_iter()
            .map(|row| row.prompt)
            .collect::<Vec<_>>()
    };
    let project = crate::config::project_factory_artifacts_root(&cas_root, &artifacts);
    let own = project.join("cas-0001");
    let body = |seed: &str, length: usize| -> String {
        format!("{seed} <cas-tag> ").chars().chain("évidence ".chars().cycle()).take(length).collect()
    };

    send(Some("cas-0002"), false, &body("foreign", 401)).await.expect_err("another worker's task");
    let outside = tempfile::tempdir().expect("outside directory");
    std::fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(outside.path(), &own).unwrap();
    send(Some("cas-0001"), false, &body("escape", 401)).await.expect_err("storage leaves the task");
    std::fs::remove_file(&own).unwrap();
    assert!(prompts().is_empty(), "a refused message is not queued");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(!project.join("cas-0002").exists());

    // The second pair omits task_id, as nearly half of refused messages did.
    for (task_id, blocker, limit) in [(Some("cas-0001"), false, 400), (None, true, 450)] {
        let exact = body(&format!("exact {limit}"), limit);
        send(task_id, blocker, &exact).await.expect("a message at the cap");
        assert!(!own.exists(), "a message at the cap needs no attachment");
        let inline = exact.replace("<cas-", "&lt;cas-");
        assert!(prompts().iter().any(|prompt| prompt.contains(&inline)));

        let over = body(&format!("over {limit}"), limit + 1);
        send(task_id, blocker, &over).await.expect("an over-cap worker message");
        let files: Vec<_> = std::fs::read_dir(&own).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), over);
        let rows = prompts();
        let prompt = rows.iter().find(|prompt| prompt.starts_with(&format!("over {limit} &lt;cas-"))).expect("preview");
        let pointer = format!("{}]", files[0].display());
        let end = prompt.find(&pointer).expect("the preview names the attachment") + pointer.len();
        assert!(prompt[..end].chars().count() <= limit, "{prompt}");
        std::fs::remove_dir_all(&own).unwrap();
    }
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

    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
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
