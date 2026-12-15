//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/unscoped_test_guard.rs` that need the `cas` application.

use crate::hooks::handlers::handle_pre_tool_use;
use cas_core::hooks::types::{HookInput, HookOutput};
use crate::test_env_guard::TestEnvGuard;

fn input(command: &str, role: &str) -> HookInput {
    HookInput {
        session_id: "test-session".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        agent_role: Some(role.into()),
        ..HookInput::default()
    }
}

fn deny_reason(out: &HookOutput) -> Option<String> {
    let value = serde_json::to_value(out.hook_specific_output.as_ref()?).ok()?;
    if value.get("permissionDecision")?.as_str()? != "deny" {
        return None;
    }
    value
        .get("permissionDecisionReason")
        .and_then(|reason| reason.as_str())
        .map(str::to_string)
}

/// cas-38e7: the shared-host memory admission is retired. A worker's browser
/// or JS suite is never rewritten through scripts/worker-memory.py, even when
/// the checkout still ships it, and no "admission unavailable" warning is
/// added; the original command's own denials still apply.
#[test]
fn worker_suites_run_unwrapped_without_memory_admission_cas_38e7() {
    use crate::test_env_guard::TestEnvGuard;
    for harness in ["claude", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let _env = TestEnvGuard::with_vars(&[("CAS_HOOK_HARNESS", harness), ("CAS_CLONE_PATH", cwd)]);
        let root = dir.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        for has_helper in [false, true] {
            if has_helper {
                std::fs::create_dir(dir.path().join("scripts")).unwrap();
                std::fs::write(dir.path().join("scripts/worker-memory.py"), "# fixture, never executed\n").unwrap();
            }
            // An unfiltered Playwright suite is denied to workers by the
            // browser tier guard, so a named spec stands in for it.
            for command in ["npm test", "npx playwright test e2e/journeys/answer-ask.journey.ts", "vitest run", "npm run build", "tsc --noEmit"] {
                let mut request = input(command, "worker");
                request.cwd = cwd.into();
                let out = handle_pre_tool_use(&request, Some(&root)).unwrap();
                assert!(deny_reason(&out).is_none(), "{command}: {out:?}");
                let value = serde_json::to_value(&out).unwrap();
                assert!(value.pointer("/hookSpecificOutput/updatedInput").is_none(), "{harness}: {command}: {out:?}");
                assert!(
                    !out.system_message.as_deref().is_some_and(|message| message.contains("memory admission")),
                    "{out:?}"
                );
            }
        }
        let mut request = input("npm test; node -e 'require(\"fs\").writeFileSync(\"secrets.json\", \"FIXTURE\")'", "worker");
        request.cwd = cwd.into();
        let out = handle_pre_tool_use(&request, Some(&root)).unwrap();
        let reason = deny_reason(&out).expect("credential write remains denied");
    }
}
