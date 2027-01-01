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
