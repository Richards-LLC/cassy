//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/notifications.rs` that need the `cas` application.

use crate::hooks::{HookInput, handle_pre_compact};
use crate::store::init_cas_dir;
use std::path::PathBuf;
use tempfile::TempDir;

struct CasDir {
    _tmp: TempDir,
    pub root: PathBuf,
}

fn setup_cas() -> CasDir {
    let tmp = tempfile::tempdir().expect("TempDir");
    let root = init_cas_dir(tmp.path()).expect("init_cas_dir");
    CasDir { _tmp: tmp, root }
}

// -------------------------------------------------------------------------
// AC#5: inject direction preserved — handle_pre_compact still returns
//       a non-empty systemMessage even after flush is wired in
// -------------------------------------------------------------------------
#[test]
fn test_handle_pre_compact_inject_direction_preserved() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "native-phase");
    env.set("CAS_AGENT_NAME", "native-supervisor");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let cas = setup_cas();
    let mut supervisor = crate::types::Agent::new_with_role(
        "inject-test-session".into(), "native-supervisor".into(), crate::types::AgentRole::Supervisor);
    supervisor.factory_session = Some("native-phase".into());
    crate::store::open_agent_store(&cas.root).unwrap().register(&supervisor).unwrap();

    // Minimal HookInput — no transcript, so flush short-circuits gracefully
    let input = HookInput {
        session_id: "inject-test-session".to_string(),
        transcript_path: None,
        hook_event_name: "PreCompact".to_string(),
        ..Default::default()
    };

    // Even with an empty store (no high-importance memories), the function
    // must not error.  With memories present it would return Some(context).
    let result = handle_pre_compact(&input, Some(&cas.root));
    assert!(
        result.is_ok(),
        "handle_pre_compact must not error after B4 flush wired in; got: {result:?}"
    );
    // hook_specific_output must be None — PreCompact schema forbids it
    let output = result.unwrap();
    assert!(
        output.hook_specific_output.is_none(),
        "PreCompact must not set hookSpecificOutput (schema forbids it)"
    );
    let log = cas.root.join("logs").join(format!("factory-session-{}.log", chrono::Utc::now().date_naive()));
    let text = std::fs::read_to_string(&log).expect("native PreCompact leaves a lifecycle fact even without a transcript");
    let record: serde_json::Value = text.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| row["event"] == "pre_compact_fired").unwrap();
    assert_eq!(record["session_id"], "inject-test-session");
    assert_eq!(record["agent"], "native-supervisor");
    // cas-36ded6aa: the supervisor's handoff is saved before Claude compacts.
    let entries = crate::store::open_store(&cas.root).unwrap().list().unwrap();
    let lineage = cas_core::memory::handoff::HandoffLineage::for_agent(&supervisor);
    let handoff = cas_core::memory::handoff::current_handoff(&entries, "supervisor", Some(&lineage)).unwrap();
    assert!(handoff.title.as_deref().unwrap().starts_with("Supervisor handoff before compaction"), "{handoff:?}");

    // A save that cannot be written is logged and never blocks compaction.
    let handoffs = cas.root.join("supervisor-handoffs");
    std::fs::remove_dir_all(&handoffs).unwrap();
    std::fs::write(&handoffs, "").unwrap();
    handle_pre_compact(&input, Some(&cas.root)).unwrap();
    assert!(std::fs::read_to_string(&log).unwrap().contains("pre_compact_handoff_failed"));
}
