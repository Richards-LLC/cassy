//! What `cas opencode`'s shared diagnostics print for OpenCode.

use assert_cmd::Command;
use cas::store::{init_cas_dir, open_agent_store};
use cas::types::{Agent, AgentRole};
use cas_mux::{OpenCodeSessionState, opencode_session_state_path, persist_opencode_session_state};
use tempfile::TempDir;

fn cas_cmd(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(cas::test_paths::cas_binary());
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env_remove("CAS_ROOT")
        .env("CAS_SKIP_FACTORY_TOOLING", "1");
    cmd
}

fn stdout(cmd: &mut Command) -> String {
    String::from_utf8(cmd.assert().success().get_output().stdout.clone()).unwrap()
}

#[test]
fn doctor_and_debug_help_name_every_harness() {
    let home = TempDir::new().unwrap();
    for verb in ["doctor", "debug"] {
        let help = stdout(cas_cmd(home.path()).args(["opencode", verb, "--help"]));
        for harness in ["Claude", "Codex", "Grok", "OpenCode", "Antigravity"] {
            assert!(help.contains(harness), "{verb}: {harness}\n{help}");
        }
        assert!(!help.contains("JSONL"), "{help}");
    }
}

#[cfg(unix)]
#[test]
fn debug_prints_only_the_requested_tail_of_an_opencode_conversation() {
    let home = TempDir::new().unwrap();
    let root = init_cas_dir(home.path()).unwrap();
    let mut agent = Agent::new("oc-session".into(), "oc-worker".into());
    agent.role = AgentRole::Worker;
    agent.metadata.insert("worker_cli".into(), "opencode".into());
    open_agent_store(&root).unwrap().register(&agent).unwrap();
    let mut state = OpenCodeSessionState::new("oc-session", home.path().display().to_string());
    state.opencode_session_id = Some("ses_fixture".into());
    persist_opencode_session_state(&opencode_session_state_path(&root, "oc-session"), &state).unwrap();

    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    cas::test_paths::warm_stub(
        &bin.join("opencode"),
        r#"#!/bin/sh
printf '%s' '{"messages":[{"type":"user","text":"one\ntwo"},{"type":"assistant","content":[{"type":"text","text":"three\nfour\nfive"}]}]}'
"#,
    );
    let path = std::env::join_paths(std::iter::once(bin).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let debug = |tail: &str| {
        let out = stdout(cas_cmd(home.path()).env("PATH", &path).args([
            "opencode", "debug", "oc-worker", "--tail", tail, "--cas-root", root.to_str().unwrap(),
        ]));
        out.split_once("\n\n").expect("header, then the conversation").1.to_string()
    };
    assert_eq!(debug("2"), "four\nfive\n");
    assert_eq!(debug("20"), "[user] one\ntwo\n[assistant] three\nfour\nfive\n");
}

#[test]
fn accounts_list_shows_each_opencode_profile_and_only_what_its_files_prove() {
    let home = TempDir::new().unwrap();
    let write = |path: &str, text: &str| {
        let path = home.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(".opencode-work/config/opencode/opencode.json", r#"{"model":"local/one"}"#);
    write(".opencode-work/data/opencode/auth.json", r#"{"deepseek":{"type":"api","key":"sk-fixture-secret"}}"#);
    std::fs::create_dir_all(home.path().join(".opencode-empty")).unwrap();
    // Files that hold no usable login prove nothing.
    write(".opencode-hollow/data/opencode/auth.json", r#"{"deepseek":{}}"#);
    write(".opencode-blank/data/opencode/auth.json", "{}");
    // `cas opencode doctor` is a command, so this folder can't be opened.
    write(".opencode-doctor/config/opencode/opencode.json", "{}");
    // OpenCode's install folder is not a profile.
    std::fs::create_dir_all(home.path().join(".opencode/bin")).unwrap();
    let list = |extra: &[&str]| {
        stdout(
            cas_cmd(home.path())
                .current_dir(home.path())
                .env("XDG_DATA_HOME", home.path().join(".local/share"))
                .env_remove("CAS_OPENCODE_ACCOUNT_DIR")
                .args(["accounts", "list"])
                .args(extra),
        )
    };

    let json = list(&["--json"]);
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    let rows: Vec<_> = doc["opencode"]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["name"].as_str().unwrap(), row["configured"] == true, row["agent_login_saved"] == true))
        .collect();
    assert_eq!(rows, [
        ("main", false, false),
        ("blank", false, false),
        ("empty", false, false),
        ("hollow", false, false),
        ("work", true, true),
    ]);
    assert_eq!(doc["accounts"], serde_json::json!([]), "profiles are not subscriptions");

    let text = list(&[]);
    let section = text.split_once("\nOpenCode\n").expect("OpenCode group").1;
    let row = |name: &str| {
        let line = section.lines().find(|line| line.trim_start().starts_with(name)).unwrap();
        line.split_whitespace().skip(1).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(row("work"), "configured saved, not checked");
    for name in ["blank", "empty", "hollow"] {
        assert_eq!(row(name), "not set up none for agents");
    }
    assert!(!section.contains("doctor"), "{section}");
    let profiles = stdout(cas_cmd(home.path()).env_remove("CAS_OPENCODE_ACCOUNT_DIR").args(["opencode", "--list-profiles"]));
    for name in ["blank", "hollow"] {
        assert!(profiles.contains(&format!("{name}  (no settings or agent login yet)")), "{profiles}");
    }
    assert!(!(json + &text).contains("sk-fixture-secret"));
}
