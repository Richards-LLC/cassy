//! Recovery hints are commands for the caller, not aliases in user-authored text.
use super::*;
use crate::test_env_guard::TestEnvGuard;

pub const HARNESSES: [(&str, &str); 4] = [
    ("claude", "mcp__cas__"),
    ("codex", "mcp__cs__"),
    ("grok", "cas__"),
    ("opencode", "cas_"),
];

pub fn service(harness: &str, role: crate::types::AgentRole) -> (tempfile::TempDir, CasService) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".cas")).unwrap();
    let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
    core.register_agent("recovery-caller".into(), "recovery-caller".into(), None)
        .unwrap();
    let store = core.open_agent_store().unwrap();
    let mut agent = store.get("recovery-caller").unwrap();
    agent.role = role;
    agent.metadata.insert("worker_cli".into(), harness.into());
    store.update(&agent).unwrap();
    (dir, CasService::new(core, #[cfg(feature = "mcp-proxy")] None))
}

#[test]
fn qa_rejection_quotes_never_grant_merge_sources_cas_09f7() {
    use cas_types::{AgentRole, Task, TaskStatus, WorkTarget};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let (dir, service) = service("codex", AgentRole::Worker);
    let root = dir.path().join(".cas");
    env.set("CAS_ROOT", &root);
    let tasks = service.inner.open_task_store().unwrap();
    for (index, marker) in ["a".repeat(40), "release/moving".into(), String::new()]
        .iter()
        .enumerate()
    {
        let mut task = Task::new(format!("cas-quoted-{index}"), "Quoted QA finding".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("implementer".into());
        task.deliverables.parked_branch = Some("factory/implementer".into());
        task.deliverables.factory_branch_anchor = Some("b".repeat(40));
        task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:qa-quoted-fixture".into(),
            target_branch: "main".into(),
        });
        tasks.add(&task).unwrap();
        let now = chrono::Utc::now();
        let cas_store::QaPassOpen::Dispatched(pass) = cas_store::open_qa_pass(
            &root,
            &cas_store::NewQaPass {
                task_id: &task.id,
                implementer_agent_id: "implementer",
                branch: "factory/implementer",
                bound_head: &"b".repeat(40),
                deadline_at: now + chrono::Duration::minutes(5),
                max_rounds: 3,
            },
            now,
        )
        .unwrap() else {
            panic!("fixture must open a QA round")
        };
        let quoted = format!("Copied finding contains merge_source={marker}");
        let routed = service.route_qa_rejection(&pass, "independent-reviewer", &quoted);
        let reopened = tasks.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open, "{routed}");
        assert!(
            reopened.deliverables.authorized_merge_sources.is_empty(),
            "QA findings are data: {marker}"
        );
        assert!(reopened.notes.contains(&quoted));
    }
}

#[tokio::test]
async fn recovery_guidance_missing_parameters_four_harnesses() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    // Registered caller evidence must win over a stale process hint.
    env.set("CAS_FACTORY_WORKER_CLI", "claude");
    for (harness, prefix) in HARNESSES {
        let (_dir, service) = service(harness, crate::types::AgentRole::Worker);
        for action in [
            "show",
            "start",
            "close",
            "notes",
            "claim",
            "reset",
            "transfer",
            "update",
            "reopen",
            "delete",
            "release",
            "dep_add",
            "dep_remove",
            "dep_list",
        ] {
            let error = service
                .task(Parameters(
                    serde_json::from_value(serde_json::json!({"action": action})).unwrap(),
                ))
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            assert!(error.data.is_none());
        }
        let error = service
            .memory(Parameters(
                serde_json::from_value(serde_json::json!({"action": "get"})).unwrap(),
            ))
            .await
            .unwrap_err();

        let error = service
            .factory(Parameters(
                serde_json::from_value(serde_json::json!({"action": "epic_status"})).unwrap(),
            ))
            .await
            .unwrap_err();
    }
}

pub fn task(service: &CasService, id: &str, kind: crate::types::TaskType) {
    let mut task = crate::types::Task::new(id.into(), "literal mcp__cas__task must stay".into());
    task.task_type = kind;
    task.assignee = Some("recovery-caller".into());
    service.inner.open_task_store().unwrap().add(&task).unwrap();
}

pub fn text(result: CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn recovery_guidance_unknown_caller_uses_own_role_fallback() {
    let mut env = TestEnvGuard::temp_home();
    for (role, own, other, expected) in [
        ("supervisor", "codex", "claude", "mcp__cs__"),
        ("worker", "grok", "codex", "cas__"),
        ("worker", "unknown", "codex", "mcp__cas__"),
    ] {
        env.set("CAS_AGENT_ROLE", role);
        env.set(
            "CAS_FACTORY_WORKER_CLI",
            if role == "worker" { own } else { other },
        );
        env.set(
            "CAS_FACTORY_SUPERVISOR_CLI",
            if role == "supervisor" { own } else { other },
        );
        let dir = tempfile::TempDir::new().unwrap();
        let service = CasService::new(
            CasCore::with_daemon(dir.path().join(".cas"), None, None),
            #[cfg(feature = "mcp-proxy")] None,
        );
        let error = service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({"action": "show"})).unwrap(),
            ))
            .await
            .unwrap_err();
    }
}

#[tokio::test]
async fn recovery_guidance_named_recipient_is_not_the_callers_harness() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("codex")),
        ("CAS_FACTORY_WORKER_CLI", Some("claude")),
    ]);
    let (_dir, service) = service("claude", crate::types::AgentRole::Supervisor);
    let store = service.inner.open_agent_store().unwrap();
    let mut worker = crate::types::Agent::new("other-id".into(), "other-worker".into());
    worker.role = crate::types::AgentRole::Worker;
    for (harness, prefix) in HARNESSES {
        worker.metadata.insert("worker_cli".into(), harness.into());
        store.register(&worker).unwrap();
        assert_eq!(
            service.inner.recipient_guidance_prefix("other-worker"),
            Some(prefix)
        );
        assert_eq!(
            service.inner.recipient_guidance_prefix("other-id"),
            Some(prefix)
        );
    }
    worker
        .metadata
        .insert("worker_cli".into(), "unknown".into());
    store.update(&worker).unwrap();
    assert_eq!(
        service.inner.recipient_guidance_prefix("other-worker"),
        None
    );
    assert_eq!(service.inner.recipient_guidance_prefix("absent"), None);
    // The caller still receives its own executable recovery action.
    let error = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({"action":"show"})).unwrap(),
        ))
        .await
        .unwrap_err();
}

#[tokio::test]
async fn recovery_guidance_claim_and_message_errors_four_harnesses() {
    let mut env = TestEnvGuard::temp_home();
    for (harness, prefix) in HARNESSES {
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_FACTORY_WORKER_CLI", "claude");
        let (_dir, worker) = service(harness, crate::types::AgentRole::Worker);
        task(&worker, "cas-claim", crate::types::TaskType::Task);
        let result = worker
            .task(Parameters(
                serde_json::from_value(serde_json::json!({"action":"claim", "id":"cas-claim"}))
                    .unwrap(),
            ))
            .await
            .unwrap();
        let output = text(result);
        assert!(output.contains("Task claimed"), "{output}");
        assert!(
            output.contains(&format!("{prefix}task action=start")),
            "{output}"
        );
        assert!(
            output.contains(&format!("{prefix}memory action=remember")),
            "{output}"
        );
        let error = worker
            .coordination(Parameters(
                serde_json::from_value(
                    serde_json::json!({"action":"message", "target":"supervisor"}),
                )
                .unwrap(),
            ))
            .await
            .unwrap_err();

        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        let (_dir, supervisor) = service("claude", crate::types::AgentRole::Supervisor);
        task(
            &supervisor,
            "cas-refuse-claim",
            crate::types::TaskType::Task,
        );
        let error = supervisor
            .task(Parameters(
                serde_json::from_value(
                    serde_json::json!({"action":"claim", "id":"cas-refuse-claim"}),
                )
                .unwrap(),
            ))
            .await
            .unwrap_err();
    }
}

#[tokio::test]
async fn recovery_guidance_parked_start_names_the_registered_supervisor_harness() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_WORKER_CLI", "claude");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    for (harness, prefix) in HARNESSES {
        let (_dir, service) = service("grok", crate::types::AgentRole::Worker);
        let store = service.inner.open_agent_store().unwrap();
        let mut supervisor =
            crate::types::Agent::new("named-supervisor".into(), "named-supervisor".into());
        supervisor.role = crate::types::AgentRole::Supervisor;
        supervisor
            .metadata
            .insert("supervisor_cli".into(), harness.into());
        store.register(&supervisor).unwrap();
        let mut worker = store.get("recovery-caller").unwrap();
        worker.parent_id = Some(supervisor.id.clone());
        store.update(&worker).unwrap();
        task(&service, "cas-parked", crate::types::TaskType::Task);
        let tasks = service.inner.open_task_store().unwrap();
        let mut parked = tasks.get("cas-parked").unwrap();
        parked.status = crate::types::TaskStatus::AwaitingMerge;
        tasks.update(&parked).unwrap();
        let error = service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({"action":"start", "id":"cas-parked"}))
                    .unwrap(),
            ))
            .await
            .unwrap_err();

        assert_eq!(
            tasks.get("cas-parked").unwrap().status,
            crate::types::TaskStatus::AwaitingMerge
        );
        supervisor.metadata.remove("supervisor_cli");
        store.update(&supervisor).unwrap();
        let error = service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({"action":"start", "id":"cas-parked"}))
                    .unwrap(),
            ))
            .await
            .unwrap_err();
    }
}

#[tokio::test]
async fn recovery_guidance_pending_close_uses_registered_supervisor_verification_tool() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_WORKER_CLI", "grok");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    for (harness, prefix) in HARNESSES
        .into_iter()
        .map(|(h, p)| (Some(h), p))
        .chain([(None, "")])
    {
        let (_dir, service) = service("grok", crate::types::AgentRole::Worker);
        let store = service.inner.open_agent_store().unwrap();
        let mut supervisor =
            crate::types::Agent::new("verification-owner".into(), "verification-owner".into());
        supervisor.role = crate::types::AgentRole::Supervisor;
        if let Some(harness) = harness {
            supervisor
                .metadata
                .insert("supervisor_cli".into(), harness.into());
        }
        store.register(&supervisor).unwrap();
        let mut worker = store.get("recovery-caller").unwrap();
        worker.parent_id = Some(supervisor.id.clone());
        store.update(&worker).unwrap();
        task(&service, "cas-exact-dispatch", crate::types::TaskType::Task);
        let dispatch = cas_store::create_verification_dispatch(
            &service.inner.cas_root,
            "cas-exact-dispatch",
            &worker.id,
            &supervisor.id,
            chrono::Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();
        let result = service
            .task(Parameters(
                serde_json::from_value(
                    serde_json::json!({"action":"close", "id":"cas-exact-dispatch"}),
                )
                .unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let output = text(result);
        assert!(output.contains("VERIFICATION REQUIRED"), "{output}");
        assert!(
            output.contains(&format!(
                "recover without them: {prefix}verification action=add"
            )),
            "{harness:?}: {output}"
        );
        assert!(
            output.contains(&format!("dispatch_id={}", dispatch.id)),
            "{output}"
        );
        assert_eq!(
            service
                .inner
                .open_task_store()
                .unwrap()
                .get("cas-exact-dispatch")
                .unwrap()
                .status,
            crate::types::TaskStatus::Open
        );
        assert_eq!(
            cas_store::get_latest_verification_dispatch(
                &service.inner.cas_root,
                "cas-exact-dispatch"
            )
            .unwrap()
            .unwrap()
            .state,
            crate::types::VerificationDispatchState::Pending
        );
    }
}
