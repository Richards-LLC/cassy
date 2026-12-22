//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/notifications.rs` that need the `cas` application.

use crate::hooks::handlers::handlers_events::send_webhook_notification;
use crate::hooks::{HookInput, handle_notification, handle_pre_compact};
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

#[test]
fn notification_webhook_sender_rejects_non_https() {
    if std::env::var_os("CAS_2E34_REFUSAL_CAPTURE").is_some() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        std::fs::write(root.join("config.toml"),
            "[notifications]\nenabled = true\non_idle_prompt = true\nwebhook_url = ' https://hooks.example.test/private-destination '\n"
        ).unwrap();
        handle_notification(&HookInput {
            hook_event_name: "idle_prompt".into(),
            ..Default::default()
        }, Some(&root)).unwrap();
        return;
    }
    let error = send_webhook_notification(
        "file:///dev/null",
        "notification text must not leave over HTTP",
    )
    .expect_err("non-HTTPS destinations must be rejected before sending")
    .to_string();

    let name = concat!(module_path!(), "::notification_webhook_sender_rejects_non_https");
    let name = name.strip_prefix("cas::").unwrap_or(name);
    let fakebin = tempfile::tempdir().unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        for name in ["notify-send", "osascript"] {
            let program = fakebin.path().join(name);
            std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("CAS_2E34_REFUSAL_CAPTURE", "1")
        .env("PATH", fakebin.path())
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(&stdout, name);
    let warning = String::from_utf8_lossy(&output.stderr);
    assert_eq!(warning.lines().filter(|line| line.contains("notifications.webhook_url")).count(), 1, "{warning:?}");

    assert!(warning.contains("notifications.webhook_url"), "{warning}");
    assert!(!warning.contains("private-destination"), "destination leaked: {warning}");
}
