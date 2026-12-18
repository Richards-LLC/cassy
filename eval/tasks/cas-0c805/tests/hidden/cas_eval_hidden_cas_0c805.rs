//! Hidden PR-replay evaluation test for cas-0c805 (Pilot T09).
//!
//! Included via `inline_module_include` inside `crates/cas-mcp-server/src/server/mod.rs`
//! as `#[cfg(test)] mod cas_eval_hidden_cas_0c805 { include!("..."); }`.
//! Tests strictly through public `CasCore` methods so any requirement-consistent
//! implementation passes without depending on private helper names.

use super::*;
use crate::store::{init_cas_dir, open_agent_store};
use crate::test_env_guard::TestEnvGuard;

#[test]
fn hook_pinned_supervisor_survives_sibling_transport_and_respects_retirement() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-cas-0c805-hidden");

    for status in [
        crate::types::AgentStatus::Active,
        crate::types::AgentStatus::Stale,
    ] {
        let project = tempfile::tempdir().expect("tempdir");
        let root = init_cas_dir(project.path()).expect("init cas dir");

        let mcp_core = CasCore::with_daemon(root.clone(), None, None);
        let id = mcp_core
            .register_agent("owner".to_string(), "supervisor".to_string(), None)
            .expect("register supervisor");
        let agents = open_agent_store(&root).expect("open agent store");

        let mut base = agents.get(&id).expect("get registered agent");
        base.status = status;
        agents.update(&base).expect("update status");
        assert_eq!(mcp_core.get_agent_id().expect("initial mcp get_agent_id"), id);
        let repaired = agents.get(&id).expect("repaired row");

        // Commit the SessionStart hook form: pid = harness, ppid = None, stamped pid_starttime.
        let harness_pid = crate::agent_id::get_cc_pid_for_mcp();
        let mut hooked = repaired.clone();
        hooked.pid = Some(harness_pid);
        hooked.ppid = None;
        crate::daemon::stamp_pid_fingerprint(&mut hooked, harness_pid);
        agents.update(&hooked).expect("write hook-form registration");

        let hook_core = CasCore::with_daemon(root.clone(), None, None);
        hook_core
            .bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal)
            .expect("bind hook core");
        assert_eq!(hook_core.get_agent_id().expect("pin hook row"), id);

        // Stamp harness start time on MCP-form row and pin mcp_core against it.
        let harness_start = hooked
            .pid_starttime
            .expect("harness pid_starttime stamped")
            .to_string();
        let mut stamped = repaired.clone();
        stamped
            .metadata
            .insert(crate::daemon::PPID_STARTTIME_KEY.into(), harness_start);
        agents.update(&stamped).expect("write stamped mcp row");
        assert_eq!(mcp_core.get_agent_id().expect("pin stamped mcp row"), id);

        let cores = [&mcp_core, &hook_core];

        // A native child starts a live sibling MCP transport under the exact same harness.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn live sibling process");
        let mut sibling = stamped.clone();
        sibling.pid = Some(child.id());
        crate::daemon::stamp_pid_fingerprint(&mut sibling, child.id());
        agents.update(&sibling).expect("write live sibling row");

        let kept = cores.map(|c| c.get_agent_id().is_ok() && c.registration().is_some());

        // Recording a session end must immediately refuse both pin forms.
        cas_store::SqliteAgentStore::open(&root)
            .expect("open sqlite agent store")
            .record_session_end(&id, Some("exit"))
            .expect("record session end");
        let ended_refused =
            cores.map(|c| c.get_agent_id().is_err() && c.current_registration(&id).is_none());

        // Killing the sibling afterwards must not revive either core.
        let _ = child.kill();
        let _ = child.wait();
        let exit_refused = cores.map(|c| c.get_agent_id().is_err());

        assert_eq!(
            kept, [true; 2],
            "both MCP-pinned and hook-pinned cores must survive a live sibling transport ({status})"
        );
        assert_eq!(
            ended_refused, [true; 2],
            "recorded session end must refuse both pin forms ({status})"
        );
        assert_eq!(
            exit_refused, [true; 2],
            "exited ended sibling must remain refused for both pin forms ({status})"
        );

        // A later epoch that became stale must never be revived by either core.
        let mut later_epoch = agents.get(&id).expect("reload row");
        later_epoch.registered_at += chrono::Duration::seconds(1);
        later_epoch.pid = Some(i32::MAX as u32);
        later_epoch.status = crate::types::AgentStatus::Stale;
        agents.update(&later_epoch).expect("write later epoch");
        assert_eq!(
            cores.map(|c| c.get_agent_id().is_err()),
            [true; 2],
            "neither core may revive a later epoch ({status})"
        );

        // Another machine's row must remain refused.
        let mut remote = agents.get(&id).expect("reload row for remote check");
        remote.machine_id = Some("foreign-machine-cas-0c805".to_string());
        agents.update(&remote).expect("write remote row");
        assert_eq!(
            cores.map(|c| c.get_agent_id().is_err()),
            [true; 2],
            "neither core may act on another machine's row ({status})"
        );
    }
}

#[test]
fn hook_pinned_supervisor_rejects_mismatched_harness_incarnation() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-cas-0c805-mismatch");

    let project = tempfile::tempdir().expect("tempdir");
    let root = init_cas_dir(project.path()).expect("init cas dir");

    let setup_core = CasCore::with_daemon(root.clone(), None, None);
    let id = setup_core
        .register_agent("owner".to_string(), "supervisor".to_string(), None)
        .expect("register supervisor");
    let agents = open_agent_store(&root).expect("open agent store");

    // Hook-pinned core pins the real live harness incarnation.
    let harness_pid = crate::agent_id::get_cc_pid_for_mcp();
    let mut hooked = agents.get(&id).expect("get agent");
    hooked.pid = Some(harness_pid);
    hooked.ppid = None;
    crate::daemon::stamp_pid_fingerprint(&mut hooked, harness_pid);
    let real_start = hooked.pid_starttime.expect("stamped harness starttime");
    agents.update(&hooked).expect("write hook row");

    let hook_core = CasCore::with_daemon(root.clone(), None, None);
    hook_core
        .bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal)
        .expect("bind hook core");
    assert_eq!(hook_core.get_agent_id().expect("initial pin"), id);

    // Sibling reports a different harness incarnation start time for the same PID.
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn live process");
    let mut sibling = hooked.clone();
    sibling.pid = Some(child.id());
    sibling.ppid = Some(harness_pid);
    crate::daemon::stamp_pid_fingerprint(&mut sibling, child.id());
    sibling.metadata.insert(
        crate::daemon::PPID_STARTTIME_KEY.into(),
        real_start.saturating_add(9999).to_string(),
    );
    agents.update(&sibling).expect("write sibling row");

    let refused = hook_core.get_agent_id().is_err() && hook_core.registration().is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        refused,
        "hook-pinned core must refuse a sibling whose harness start-time incarnation differs"
    );
}
