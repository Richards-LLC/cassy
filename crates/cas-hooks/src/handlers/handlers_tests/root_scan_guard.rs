//! Hook-only fixtures (GH #3009): no command here is ever run.
use crate::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;

fn refusal(command: &str, role: &str) -> Option<String> {
    let input = HookInput {
        session_id: "root-scan-fixture".into(),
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
fn worker_root_scans_are_refused_with_the_scoped_lookup_gh3009() {
    let _env = TestEnvGuard::temp_home();
    for command in [
        // The reported pipeline.
        "find / -name cas -type f -perm -u+x 2>/dev/null | head",
        "find -L / -name cas",
        "find /home/me/repo / -name cas",
        "find /* -name cas",
        "find / -maxdepth 12 -name cas",
        "find / -path /proc -prune -o -name cas -print",
        "bfs / -name cas",
        "fd -H cas /",
        "fdfind --search-path=/ cas",
        "fd -t f -d 9 cas /",
        "rg --files / | rg cas",
        "ls -laR /",
        "ls --recursive /",
        "du -sh /*",
        // `du` still reads everything below its print depth.
        "du -h --max-depth=1 / | sort -h",
        // Wrappers, nesting and a root working directory.
        "sudo nice -n 10 timeout 300 /usr/bin/find / -name cas",
        "bash -lc 'find / -name cas | head'",
        "BIN=$(find / -name cas | head -1); echo \"$BIN\"",
        "cd / && find . -name cas",
        "cd / && du -d 1",
    ] {
        let reason = refusal(command, "worker").unwrap_or_else(|| panic!("expected refusal: {command}"));
        assert!(reason.contains("[H-60]"), "{command}: {reason}");
        assert!(reason.contains("$CARGO_TARGET_DIR") && reason.contains("rg --files"), "{command}: {reason}");
    }
}

#[test]
fn bounded_scoped_and_quoted_scans_stay_allowed_gh3009() {
    let _env = TestEnvGuard::temp_home();
    for command in [
        "find / -maxdepth 2 -name cas",
        "fd -d 2 cas /",
        "fd --max-depth=2 cas /",
        "rg --files --max-depth 1 /",
        "ls -la /",
        "find . -name cas -type f | head",
        "find -name cas",
        "find \"$CARGO_TARGET_DIR\" -name cas",
        "find /test/target -path / -prune -o -name cas -print",
        "fd cas src",
        "rg --files -g '*.rs'",
        "ls -R crates",
        "du -sh /test/target",
        "cd /test/crates && find . -name cas",
        "echo 'find / -name cas'",
        "rg -n 'find / -name' crates",
        "git commit -m 'refuse find / and du /'",
        "cat <<'EOF'\nfind / -name cas\nEOF",
        "# find / -name cas\nls",
    ] {
        assert_eq!(refusal(command, "worker"), None, "{command}");
    }
    assert_eq!(refusal("find / -name cas", "supervisor"), None, "the guard is for workers");
}
