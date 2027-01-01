//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/factory_launch.rs` that need the `cas` application.
#![cfg(unix)]

use cas_types::Task;

use crate::mcp::tools::core::workflow::premerge_verification::{
    LaunchError, Retry, automatic, factory_launch::{launch, launch_with},
};

#[test]
fn retired_supervisor_dispatch_launches_for_claimed_successor_cas_32c2() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("owner-handoff");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    // No real provider/account is needed to prove the synchronous launch
    // and owner binding; provider preparation is asynchronous and isolated.
    env.set("CAS_TEST_HUB_PATH", env.home().join("no-provider"));
    let agents = cas_store::SqliteAgentStore::open(&root).unwrap();
    use cas_store::AgentStore;
    let mut previous = cas_types::Agent::new_with_role(
        "supervisor-a".into(), "previous".into(), cas_types::AgentRole::Supervisor,
    );
    previous.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    previous.factory_session = Some("retired-factory".into());
    agents.register(&previous).unwrap();
    let mut task = Task::new("cas-32c2-launch".into(), "Owner handoff".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.pending_verification = true;
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &previous.id, &previous.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() - chrono::Duration::minutes(1), false,
    ).unwrap();
    agents.unregister(&previous.id).unwrap();
    let mut successor = cas_types::Agent::new_with_role(
        "supervisor-b".into(), "successor".into(), cas_types::AgentRole::Supervisor,
    );
    successor.machine_id = previous.machine_id.clone();
    successor.factory_session = Some("successor-factory".into());
    agents.register(&successor).unwrap();
    let handoffs = agents.claim_supervisor_handoffs(&successor).unwrap();
    assert!(handoffs.iter().any(|handoff| handoff.agent_id == previous.id));
    assert!(agents.get(&previous.id).is_err());
    assert!(crate::mcp::tools::core::workflow::premerge_verification::automatic::recovery_retry(&root, &dispatch).is_none());
    assert!(launch(&root, "unrelated-factory", &dispatch.id).is_err());
    assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().owner_agent_id, previous.id);
    let launched = launch(&root, "successor-factory", &dispatch.id)
        .expect("retired owner must resolve through its claimed handoff")
        .expect("an unresolved dispatch must launch once");
    launched.join().unwrap();
    let current = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(current.owner_agent_id, successor.id);
    assert_eq!(current.requester_agent_id, previous.id);
    assert_eq!(current.repository, dispatch.repository);
    assert!(current.deadline_at > chrono::Utc::now());
    assert!(crate::mcp::tools::core::workflow::premerge_verification::automatic::recovery_retry(&root, &dispatch).is_some());
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let metadata: String = conn.query_row(
        "SELECT metadata FROM events WHERE json_extract(metadata,'$.code') = 'verification_owner_adopted' AND json_extract(metadata,'$.dispatch_id') = ?1",
        [&dispatch.id], |row| row.get(0),
    ).unwrap();
    let audit: serde_json::Value = serde_json::from_str(&metadata).unwrap();
    assert_eq!(audit["previous_owner"], previous.id);
    assert_eq!(audit["owner"], successor.id);
}

#[test]
fn restarted_supervisor_takes_over_errored_questioned_and_running_dispatches_cas_bb5c() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("restart-handoff");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_TEST_HUB_PATH", env.home().join("no-provider"));
    use cas_store::AgentStore;
    let agents = cas_store::SqliteAgentStore::open(&root).unwrap();
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let supervisor = |id: &str| {
        let mut agent = cas_types::Agent::new_with_role(
            id.into(), "agile-hawk".into(), cas_types::AgentRole::Supervisor,
        );
        agent.machine_id = Some(machine.clone());
        agent.factory_session = Some("steady-factory".into());
        agent
    };
    let previous = supervisor("supervisor-before");
    agents.register(&previous).unwrap();
    let dispatch_for = |task_id: &str, status: Option<cas_types::VerificationStatus>, claimed: bool| {
        let mut task = Task::new(task_id.into(), "Restart handoff".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.pending_verification = true;
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, task_id, &previous.id, &previous.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        if claimed {
            let mut child = cas_types::Agent::new_sub_agent(
                "question-child".into(), "task-verifier".into(), previous.id.clone(),
            );
            child.machine_id = previous.machine_id.clone();
            child.pid = Some(std::process::id());
            cas_store::issue_server_verifier_handoff(&root, task_id, &dispatch.id, &previous.id, "attempt").unwrap();
            cas_store::bind_server_verifier_handoff_and_register_child(&root, &previous.id, &child).unwrap();
        }
        if let Some(status) = status {
            let mut verdict = cas_types::Verification::new(format!("ver-{task_id}"), task_id.into());
            verdict.status = status;
            verdict.provenance = cas_types::VerificationProvenance::System;
            verdict.dispatch_id = Some(dispatch.id.clone());
            cas_store::add_system_verification(&root, &verdict).unwrap();
        }
        dispatch
    };
    let errored = dispatch_for("cas-bb5c-errored", Some(cas_types::VerificationStatus::Error), false);
    let questioned = dispatch_for("cas-bb5c-question", Some(cas_types::VerificationStatus::SupervisorCall), true);
    let claimed = cas_store::get_verification_dispatch(&root, &questioned.id).unwrap();
    assert_eq!(claimed.state, cas_types::VerificationDispatchState::Claimed);
    let running = |task_id: &str, daemon: bool| {
        let dispatch = dispatch_for(task_id, None, false);
        let mut child = cas_types::Agent::new_sub_agent(
            format!("{task_id}-child"), "task-verifier".into(), previous.id.clone(),
        );
        child.machine_id = previous.machine_id.clone();
        child.pid = Some(std::process::id());
        if daemon {
            child.metadata.insert(cas_store::AUTOMATIC_PREMERGE_OWNER_KEY.into(), dispatch.id.clone());
        }
        cas_store::issue_and_bind_server_verifier_handoff(
            &root, task_id, &dispatch.id, &format!("daemon:{}", dispatch.id), &child,
        ).unwrap();
        (cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap(), child.id)
    };
    let (reviewing, daemon_child) = running("cas-f9d7-daemon", true);
    let (native, native_child) = running("cas-f9d7-native", false);
    let (judged, judge) = running("cas-8999-verdict", true);
    let verifier = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    verifier.set_agent_id_for_testing(judge.clone());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let submit = || runtime.block_on(crate::async_runtime::heap_future(|| {
        verifier.cas_verification_add(rmcp::handler::server::wrapper::Parameters(
            serde_json::from_value(serde_json::json!({"task_id": judged.task_id,
                "dispatch_id": judged.id, "coverage":r#"{"task goal":"findings"}"#, "status": "rejected", "summary": "Restart path untested"}))
            .unwrap(),
        ))
    }));
    agents.register(&supervisor("supervisor-after")).unwrap();
    assert!(submit().is_err(), "a shut-down issuer's claim no supervisor adopted stays refused");
    let successor = agents.get("supervisor-after").unwrap();
    crate::mcp::daemon::registration::recover_supervisor_verification_dispatches(&root, &agents, &successor);
    launch(&root, "steady-factory", &errored.id)
        .unwrap_or_else(|error| panic!("{error}"))
        .expect("an unresolved dispatch must launch once")
        .join().unwrap();
    let current = |id: &str| cas_store::get_verification_dispatch(&root, id).unwrap();
    assert_eq!(current(&errored.id).owner_agent_id, successor.id);
    let question = current(&questioned.id);
    assert_eq!(question.owner_agent_id, successor.id);
    assert_eq!(question.state, claimed.state);
    assert_eq!(question.verifier_agent_id, claimed.verifier_agent_id);
    assert_eq!(question.capability_id, claimed.capability_id);
    let kept = current(&reviewing.id);
    assert_eq!(kept.owner_agent_id, successor.id);
    assert_eq!(kept.state, cas_types::VerificationDispatchState::Claimed);
    assert_eq!(kept.verifier_agent_id.as_deref(), Some(daemon_child.as_str()));
    assert_eq!(kept.capability_id, reviewing.capability_id);
    assert_eq!(kept.deadline_at, reviewing.deadline_at);
    // A second restart keeps the claim too, and the running verifier's verdict lands.
    agents.register(&supervisor("supervisor-again")).unwrap();
    let successor = agents.get("supervisor-again").unwrap();
    crate::mcp::daemon::registration::recover_supervisor_verification_dispatches(&root, &agents, &successor);
    // The daemon's refusal can arrive after the running verifier has answered.
    let task = verifier.open_task_store().unwrap().get(&judged.task_id).unwrap();
    let (sent, request) = std::sync::mpsc::channel();
    let (release, response) = std::sync::mpsc::channel();
    let late = automatic::launch_with_factory(&verifier, &task, &judged, move |_, _| {
        sent.send(()).unwrap();
        response.recv().unwrap();
        Err(LaunchError { retry: Retry::Never, message: "late daemon response".into() })
    }).unwrap().unwrap();
    request.recv().unwrap();
    submit().expect("the adopted successor vouches for the preserved claim");
    release.send(()).unwrap();
    late.join().unwrap();
    let verdict = cas_store::get_verification_for_dispatch(&root, &judged.id).unwrap().unwrap();
    assert_eq!(verdict.status, cas_types::VerificationStatus::Rejected);
    assert_eq!(verdict.agent_id.as_deref(), Some(judge.as_str()));
    assert_eq!(verdict.issuer_agent_id.as_deref(), Some(previous.id.as_str()));
    assert_eq!(current(&judged.id).state, cas_types::VerificationDispatchState::Resolved);
    // If it then ends without a verdict, the successor can still release it.
    agents.graceful_shutdown(&daemon_child).unwrap();
    let released = cas_store::recover_expired_dead_verifier_dispatch(
        &root, &reviewing.id, &agents.get(&successor.id).unwrap(), Some(&agents.get(&daemon_child).unwrap()),
        kept.deadline_at + chrono::Duration::seconds(1),
    ).unwrap();
    assert_eq!(released.state, cas_types::VerificationDispatchState::Pending);
    // A native child's claim still restarts under the new supervisor.
    let restarted = current(&native.id);
    assert_eq!(restarted.owner_agent_id, successor.id);
    assert_eq!(restarted.state, cas_types::VerificationDispatchState::Pending);
    assert!(restarted.verifier_agent_id.is_none());
    assert!(cas_store::inspect_bound_server_verifier_handoff(&root, &native.task_id, &native_child, Some(native.id.as_str())).is_err());
    assert_eq!(agents.get(&previous.id).unwrap().status, cas_types::AgentStatus::Shutdown);
    let live = agents.list(None).unwrap().into_iter()
        .filter(|agent| agent.name == "agile-hawk" && agent.is_alive()).count();
    assert_eq!(live, 1, "one live supervisor must remain");

    agents.graceful_shutdown(&successor.id).unwrap();
    let replay = || {
        assert!(launch_with(&root, "steady-factory", &judged.id, |_, _, _| panic!("started twice")).unwrap().is_none());
        assert!(automatic::launch(&verifier, &task, &judged).unwrap().is_none());
        let recorded = cas_store::get_verification_for_dispatch(&root, &judged.id).unwrap().unwrap();
        assert_eq!(serde_json::to_value(recorded).unwrap(), serde_json::to_value(&verdict).unwrap());
    };
    replay();
    cas_store::invalidate_verification_dispatch_for_new_cycle(&root, &task.id).unwrap();
    assert_eq!(current(&judged.id).state, cas_types::VerificationDispatchState::Invalidated);
    replay();
    let notices = |id: &str| -> i64 {
        rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
            "SELECT COUNT(*) FROM supervisor_queue WHERE instr(payload, ?1) > 0 AND instr(payload, 'Automatic verifier could not start') > 0",
            [id], |row| row.get(0),
        ).unwrap()
    };
    assert_eq!(notices(&judged.id), 0);

    let next = supervisor("supervisor-next");
    agents.register(&next).unwrap();
    let pending = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &next.id, &next.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    assert!(launch(&root, "other-factory", &pending.id).unwrap_err().starts_with("verifier_factory_scope:"));
    agents.graceful_shutdown(&next.id).unwrap();
    let daemon_root = root.clone();
    automatic::launch_with_factory(&verifier, &task, &pending, move |session, id| {
        let message = launch(&daemon_root, session, id).unwrap_err();
        assert!(message.starts_with("verifier_factory_owner:"), "{message}");
        Err(LaunchError { retry: Retry::Never, message })
    }).unwrap().unwrap().join().unwrap();
    assert_eq!(notices(&pending.id), 1);
    assert_eq!(current(&pending.id).state, cas_types::VerificationDispatchState::Pending);
}
