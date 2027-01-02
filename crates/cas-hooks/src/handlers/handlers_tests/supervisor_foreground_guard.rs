//! cas-803f: a supervisor's long foreground Bash call is flagged (H-49) so
//! operator and Commander messages can always reach it. Commands replay the
//! Nov 20 incidents; assertions read the gate code, never the wording.
use crate::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;

fn refusal_codes(tool_input: serde_json::Value) -> Option<Vec<&'static str>> {
    refusal_codes_as(tool_input, None)
}

fn refusal_codes_as(tool_input: serde_json::Value, agent_id: Option<&str>) -> Option<Vec<&'static str>> {
    let input = HookInput {
        session_id: "supervisor-foreground-fixture".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(tool_input),
        agent_role: Some("supervisor".into()),
        agent_id: agent_id.map(Into::into),
        ..HookInput::default()
    };
    let output = handle_pre_tool_use(&input, None).unwrap();
    assert!(!super::blocked(&output), "a demoted guard never blocks");
    Some(super::warned(&output)).filter(|codes| !codes.is_empty())
}

const LONG: &[&str] = &[
    "scripts/release.sh 9.99.0",
    "bash -lc 'scripts/release.sh 9.99.0'",
    "cd cas-cli && timeout 300 cargo nextest run -p cas --lib -E 'test(gates::registry_tests)'",
    "cargo build --release",
    "npm --prefix cas-hub run build",
    "pnpm test",
    "for i in $(seq 12); do ssh prowl true && break; sleep 10; done",
    "ssh prowl 'cd ~/cassy && timeout 3000 cargo build --release'",
    "timeout 590 bash -c 'until grep -q Summary target/run.log; do sleep 10; done'",
    "gh run watch 123",
];

#[test]
fn cas_803f_supervisor_long_foreground_bash_is_flagged() {
    let mut env = TestEnvGuard::temp_home();
    env.remove("CAS_FACTORY_SESSION");
    for agent_id in [None, Some("supervisor@fixture-team")] {
        for command in LONG {
            let codes = refusal_codes_as(serde_json::json!({"command": command}), agent_id);
            assert!(codes.as_deref().is_some_and(|codes| codes.contains(&"H-49")), "{agent_id:?} {command}: {codes:?}");
        }
    }
    let codes = refusal_codes(serde_json::json!({"command": "git fetch origin", "timeout": 600000}));
    assert!(codes.is_some_and(|codes| codes.contains(&"H-49")), "explicit timeout above 60 s");
}

#[test]
fn cas_803f_supervisor_backgrounded_long_bash_is_allowed() {
    let _env = TestEnvGuard::temp_home();
    for command in LONG {
        let codes = refusal_codes(serde_json::json!({"command": command, "run_in_background": true}));
        assert!(!codes.unwrap_or_default().contains(&"H-49"), "{command}");
    }
}

/// #3058: OpenCode's `shell` takes `background`, and its model reads the
/// warning with the result, after the command has run.
#[test]
fn opencode_shell_is_warned_with_its_own_parameter() {
    let _env = TestEnvGuard::temp_home();
    let warning = |tool: &str, tool_input: serde_json::Value| {
        let input = HookInput {
            session_id: "supervisor-foreground-fixture".into(),
            cwd: "/test".into(),
            hook_event_name: "PreToolUse".into(),
            tool_name: Some(tool.into()),
            tool_input: Some(tool_input),
            agent_role: Some("supervisor".into()),
            ..HookInput::default()
        };
        let output = serde_json::to_value(handle_pre_tool_use(&input, None).unwrap()).unwrap();
        output.pointer("/hookSpecificOutput/additionalContext").and_then(|context| context.as_str()).unwrap_or_default().to_string()
    };
    let opencode = warning("shell", serde_json::json!({"command": "pnpm test", "timeout": 600000}));
    assert!(opencode.contains("[H-49]") && opencode.contains("Next time pass background: true"), "{opencode}");
    assert!(!opencode.contains("run_in_background"), "{opencode}");
    let claude = warning("Bash", serde_json::json!({"command": "pnpm test"}));
    assert!(claude.contains("[H-49]") && claude.contains("Rerun with run_in_background: true"), "{claude}");
    let backgrounded = warning("shell", serde_json::json!({"command": "pnpm test", "background": true}));
    assert!(!backgrounded.contains("H-49"), "{backgrounded}");
}

#[test]
fn cas_803f_supervisor_short_bash_is_allowed() {
    let _env = TestEnvGuard::temp_home();
    for (command, timeout) in [
        ("git status", None),
        ("cargo --version", None),
        ("ssh prowl uptime", None),
        ("timeout 30 git fetch origin", None),
        ("git commit -m 'run cargo build later'", None),
        ("grep -n 'npm run build' docs/notes.md", None),
        ("git log --oneline -5", Some(60000)),
    ] {
        let mut tool_input = serde_json::json!({"command": command});
        if let Some(timeout) = timeout {
            tool_input["timeout"] = timeout.into();
        }
        assert!(!refusal_codes(tool_input).unwrap_or_default().contains(&"H-49"), "{command}");
    }
}

#[test]
fn cas_5495_self_matching_pgrep_wait_loop_is_flagged() {
    let _env = TestEnvGuard::temp_home();
    for command in [
        "while pgrep -f 'cargo build --release' >/dev/null; do sleep 5; done; echo built",
        "nohup bash -c 'until ! pgrep -af target/release/cas; do sleep 2; done' > wait.log 2>&1 &",
        "while [ -n \"$(pgrep -f cargo)\" ]; do sleep 5; done",
    ] {
        for tool_input in [
            serde_json::json!({"command": command, "run_in_background": true}),
            serde_json::json!({"command": command}),
        ] {
            let codes = refusal_codes(tool_input);
            assert!(codes.as_deref().is_some_and(|codes| codes.contains(&"H-51")), "{command}: {codes:?}");
        }
    }
}

#[test]
fn cas_2c0b8_gh_ci_poll_warns_and_one_off_reads_do_not() {
    let _env = TestEnvGuard::temp_home();
    let flagged = |command: &str| {
        let tool_input = serde_json::json!({"command": command, "run_in_background": true});
        refusal_codes(tool_input).unwrap_or_default().contains(&"H-58")
    };
    for command in [
        "gh run watch 20012345678 --exit-status",
        "gh pr checks 812 --watch --required",
        "until gh run view 20012345678 --json status -q .status | grep -q completed; do sleep 30; done",
        "for i in $(seq 40); do gh api repos/o/r/commits/abc/check-runs -q '.check_runs[].status'; sleep 20; done",
        "watch -n 30 gh run list --branch factory/x",
        "watch -n 30 'gh pr checks 812'",
    ] {
        assert!(flagged(command), "{command}");
    }
    for command in [
        "gh run view 20012345678 --log-failed",
        "gh pr checks 812",
        "for f in a b; do gh issue view $f; done",
        "git commit -m 'drop the gh run watch loop'",
    ] {
        assert!(!flagged(command), "{command}");
    }
}
