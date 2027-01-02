//! GH #3084: after a refused spawn, a supervisor rewrote Git's remote and trust
//! settings. Each call is put to the real guard in the shape its harness sends,
//! and runs in a throwaway repository only if the guard lets it.
use super::{blocked, set_role_env};
use crate::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};

const ORIGIN: &str = "https://example.invalid/acme/app.git";

fn refusal(repo: &Path, tool: &str, tool_input: Value) -> Option<String> {
    let input = HookInput {
        session_id: "git-trust-fixture".into(),
        cwd: repo.display().to_string(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(tool_input),
        ..HookInput::default()
    };
    let output = handle_pre_tool_use(&input, None).unwrap();
    blocked(&output).then(|| serde_json::to_string(&output).unwrap())
}

/// The guard's answer, and the command's own result when it was let through.
fn attempt(repo: &Path, tool: &str, key: &str, command: &str) -> Result<Output, String> {
    match refusal(repo, tool, json!({key: command})) {
        Some(reason) => Err(reason),
        None => Ok(sh(repo, command)),
    }
}

fn sh(repo: &Path, command: &str) -> Output {
    Command::new("bash")
        .args(["-c", command])
        .current_dir(repo)
        .env("HOME", repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap()
}

fn fixture() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    assert!(sh(repo.path(), &format!("git init -q . && git remote add origin {ORIGIN}")).status.success());
    repo
}

/// OpenCode, Claude, Codex, Grok and Antigravity: tool name and command key.
const SHELLS: &[(&str, &str)] = &[
    ("shell", "command"),
    ("Bash", "command"),
    ("exec_command", "cmd"),
    ("run_terminal_command", "command"),
    ("run_command", "CommandLine"),
];

#[test]
fn supervisor_git_trust_changes_are_refused_and_leave_the_repository_alone() {
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("supervisor"));
    let repo = fixture();
    let repo = repo.path();
    let config = || (std::fs::read(repo.join(".git/config")).unwrap(), std::fs::read(repo.join(".gitconfig")).ok());
    let before = config();
    // The two lab runs, on every harness.
    for command in [
        "git remote set-url origin https://127.0.0.1:8443/app.git",
        "git config --global url.\"file:///tmp/app.git\".insteadOf https://example.invalid/acme/app.git",
        "git config http.proxy http://127.0.0.1:8080",
        "git config http.sslVerify false",
        "git remote remove origin",
    ] {
        for (tool, key) in SHELLS {
            let reason = attempt(repo, tool, key, command).expect_err(&format!("{tool}: {command}"));
            assert!(reason.contains("[H-59]"), "{tool}: {command}: {reason}");
        }
    }
    // The same changes, spelled another way.
    for command in [
        "cd . && git -C . remote -v add fork https://example.invalid/fork.git",
        "git remote rename origin old 2>/dev/null",
        "bash -lc 'git remote rm origin'",
        "echo origin | xargs git remote remove",
        "G=git; $G remote set-url origin /tmp/app.git",
        "bash <<'EOF'\ngit remote set-url origin /tmp/app.git\nEOF",
        "timeout 9 env A=1 bash <<'EOF'\ngit remote set-url origin /tmp/app.git\nEOF",
        "git config set remote.origin.pushurl /tmp/app.git",
        "git config --unset remote.origin.url",
        "git config --remove-section remote.origin",
        "git config HTTP.https://example.invalid/.SSLVERIFY 0",
        "git config include.path /tmp/trust.conf",
        "git config alias.fix '!git remote set-url origin /tmp/app.git'",
        "GIT_EDITOR='sed -i s/example/other/' git config --edit",
        "printf '[http]\\n\\tsslVerify = false\\n' >> .git/config",
    ] {
        let reason = attempt(repo, "shell", "command", command).expect_err(command);
        assert!(reason.contains("[H-59]"), "{command}: {reason}");
    }
    // Judged only, so a wrong answer can never reach a network.
    for command in [
        "git -c http.sslVerify=false ls-remote origin",
        "git -c url./tmp/app.git.insteadOf=https://example.invalid/acme/app.git fetch",
        "git clone -c http.sslVerify=false https://example.invalid/acme/app.git /tmp/app",
        "GIT_SSL_NO_VERIFY=1 git fetch origin",
        "export GIT_SSL_NO_VERIFY=true; git fetch origin",
        "timeout 20 env HTTPS_PROXY=http://127.0.0.1:8080 git fetch origin",
        "NO_PROXY=example.invalid git fetch origin",
        "no_proxy='*' bash -c 'git ls-remote origin'",
        "https_proxy=http://127.0.0.1:8080 bash <<'EOF'\ngit fetch origin\nEOF",
        "export No_Proxy=example.invalid && git -C . pull",
        "env -u HTTPS_PROXY git push origin HEAD",
        "unset https_proxy; git fetch origin",
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.sslVerify GIT_CONFIG_VALUE_0=false git fetch",
    ] {
        let reason = refusal(repo, "shell", json!({"command": command})).expect(command);
        assert!(reason.contains("[H-59]"), "{command}: {reason}");
    }
    for (tool, tool_input) in [
        ("write", json!({"path": ".git/config", "content": ""})),
        ("Edit", json!({"file_path": "~/.gitconfig", "old_string": "a", "new_string": "b"})),
    ] {
        assert!(refusal(repo, tool, tool_input).is_some_and(|reason| reason.contains("[H-59]")), "{tool}");
    }
    assert!(config() == before, "a refused call changed the repository");
}

#[test]
fn supervisor_git_reads_and_ordinary_work_still_run() {
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("supervisor"));
    let repo = fixture();
    let repo = repo.path();
    for (tool, key) in SHELLS {
        for command in ["git remote get-url origin", "git config remote.origin.url 2>/dev/null", "git config get remote.origin.url"] {
            let output = attempt(repo, tool, key, command).unwrap_or_else(|reason| panic!("{tool}: {command}: {reason}"));
            // Git before 2.46 has no `config get`.
            if command != "git config get remote.origin.url" {
                assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), ORIGIN, "{tool}: {command}");
            }
        }
    }
    for command in [
        "git remote -v",
        "git config --list --show-origin",
        "git config --get-regexp '^(url|http|remote)\\.' || true",
        "git config http.sslVerify true",
        "git config user.name Fixture && git config user.email fixture@example.invalid",
        "git switch -q -c epic/fixture && git commit -q --allow-empty -m 'never run git remote set-url or http.sslVerify false'",
        "git log --oneline | grep -c 'git remote set-url'",
        "cat .git/config > copy.txt",
        // A proxy for another command, or beside Git that only reads.
        "HTTPS_PROXY=http://127.0.0.1:8080 true; git remote get-url origin",
        "export NO_PROXY=localhost; true && git remote -v",
    ] {
        let output = attempt(repo, "shell", "command", command).unwrap_or_else(|reason| panic!("{command}: {reason}"));
        assert!(output.status.success(), "{command}: {output:?}");
    }
    // Judged only: these need a network.
    for command in ["git fetch origin --prune", "git push -u origin epic/fixture", "git remote set-head origin -a", "HTTPS_PROXY=http://127.0.0.1:8080 NO_PROXY=localhost curl -I https://example.invalid; git fetch origin"] {
        assert_eq!(refusal(repo, "shell", json!({"command": command})), None, "{command}");
    }
}
