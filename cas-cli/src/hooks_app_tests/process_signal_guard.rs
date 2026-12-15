//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/process_signal_guard.rs` that need the `cas` application.

use crate::hooks::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;

fn decision(command: &str, role: &str) -> Option<String> {
    let input = HookInput {
        session_id: "process-signal-fixture".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        agent_role: Some(role.into()),
        ..HookInput::default()
    };
    let output = handle_pre_tool_use(&input, None).unwrap();
    let specific = serde_json::to_value(output.hook_specific_output?).unwrap();
    (specific["permissionDecision"] == "deny")
        .then(|| specific["permissionDecisionReason"].as_str().unwrap().to_string())
}

#[test]
fn cas_a290_every_factory_role_refuses_pattern_signals() {
    let _env = TestEnvGuard::temp_home();
    // Native subagents inherit the supervisor role. The incident command was
    // auto-approved there even though the identical worker command was denied.
    for role in ["worker", "supervisor", "reviewer", "qa"] {
        for command in [
            "pkill -f \"nuxt prepare\" ; pkill -f \"pnpm install\"",
            "/usr/bin/pkill -TERM -f cargo",
            "killall cargo",
            "bash -lc 'pkill -f cargo'",
            "kill $(pgrep -f cargo)",
            "pgrep -f cargo | xargs kill",
            "for p in $(pgrep -f x); do kill $p; done",
            "ps aux | grep nuxt | awk '{print $2}' | xargs kill",
            "kill $(ps -ef | grep nuxt | awk '{print $2}')",
            "ps -eo pid,args | grep \"pnpm install\" | awk '{print $1}' | xargs kill -9",
            "xargs kill < <(pgrep -f x)",
            "eval \"pkill -f x\"",
            "P=pkill; $P -f x",
        ] {
            let reason = decision(command, role)
                .unwrap_or_else(|| panic!("{role} must refuse {command}"));
        }
        for command in [
            "kill 12345", "kill -0 12345", "kill \"$(cat .pid)\"", "kill $!",
            "pgrep -f x; kill 123", "cas factory shutdown",
        ] {
            assert!(decision(command, role).is_none(), "{role} must allow {command}");
        }
    }
}
