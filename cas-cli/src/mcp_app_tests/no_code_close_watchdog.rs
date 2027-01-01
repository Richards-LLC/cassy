//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/no_code_close_tests/review_and_evidence.rs` that need the `cas` application.

use cas_types::TaskType;

use crate::mcp_app_tests::no_code_close::{PROOF, assigned, call, claim, fixture};
use crate::store::{open_agent_store, open_task_store};
use crate::test_env_guard::TestEnvGuard;

#[tokio::test]
async fn pending_close_dispatch_suppresses_only_its_watchdog_relay_cas_31d9d() {
    const SESSION: &str = "pending-close-31d9d";
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.set("verification.advisory_only", "false").unwrap();
    config.save(&f.cas_dir()).unwrap();
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    for id in ["nocode-worker-session", "nocode-supervisor-session"] {
        let mut agent = agents.get(id).unwrap();
        agent.factory_session = Some(SESSION.into());
        agents.update(&agent).unwrap();
    }
    let mut task = assigned("cas-31d9d-pending", TaskType::Spike, "main");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    claim(&f, &task.id);
    let pending = call(&f.worker, serde_json::json!({
        "action":"close", "id":task.id, "reason":"Read-only investigation complete",
    })).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), &task.id)
        .unwrap().unwrap_or_else(|| panic!("{pending}"));
    assert_eq!(dispatch.state, cas_types::VerificationDispatchState::Pending);
    assert!(crate::mcp::tools::core::task::close_refusal::current(
        open_task_store(&f.cas_dir()).unwrap().as_ref(), &f.task(&task.id),
    ).unwrap().is_some());

    let mut epic = assigned("cas-31d9d-other-gate", TaskType::Epic, "main");
    epic.assignee = Some("supervisor".into());
    epic.deliverables.phase_outcome = Some(serde_json::json!({
        "target":{"completed":{"min":1}}, "evidence":null,
    }));
    f.put(&epic);
    let refused = call(&f.supervisor, serde_json::json!({
        "action":"close", "id":epic.id, "reason":"Delivered work is ready",
    })).await;
    let refusal = crate::mcp::tools::core::task::close_refusal::current(
        open_task_store(&f.cas_dir()).unwrap().as_ref(), &f.task(&epic.id),
    ).unwrap().unwrap_or_else(|| panic!("{refused}"));
    assert_eq!(refusal.code, "phase_outcome_gate");
    let journals = f.cas_dir().join("close-continuations");
    std::fs::create_dir_all(&journals).unwrap();
    std::fs::write(journals.join("late-31d9d.json"), serde_json::json!({
        "id": "late-31d9d", "task_id": epic.id, "owner": null, "session": SESSION, "failed": true,
        "note": format!("A close answered IN_PROGRESS before its handler finished. Result: refused: {refused}"),
    }).to_string()).unwrap();
    crate::mcp::tools::service::close_continuation::recover(&f.cas_dir());
    assert!(f.task(&epic.id).notes.contains("CLOSE_OUTCOME: continuation=late-31d9d"));
    assert!(crate::store::open_supervisor_queue_store(&f.cas_dir()).unwrap().list_pending(SESSION).unwrap().iter()
        .all(|notice| !notice.payload.contains("close_continuation_failed")));
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
    let sweep = |at| crate::mcp::host::task_tests::sweep_progress(&f.cas_dir(), SESSION, at);
    let relays = || queue.peek_all(100).unwrap().into_iter()
        .filter(|row| row.prompt.contains("progress_close_refused")).collect::<Vec<_>>();
    for minutes in [0, 45, 90] {
        sweep(dispatch.requested_at + chrono::Duration::minutes(minutes));
    }
    let rows = relays();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].target, "supervisor");
    assert!(rows[0].prompt.contains(&epic.id));
    assert!(queue.peek_all(100).unwrap().iter().all(|row| row.target != "operator"));

    cas_store::timeout_verification_dispatch(&f.cas_dir(), &task.id, dispatch.deadline_at).unwrap();
    sweep(dispatch.deadline_at);
    let rows = relays();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.prompt.contains(&task.id)).count(), 1);
}
