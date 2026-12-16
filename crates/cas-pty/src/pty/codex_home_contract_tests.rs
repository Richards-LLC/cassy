use super::*;

fn worker_config() -> PtyConfig {
    PtyConfig {
        env: vec![("CAS_AGENT_ROLE".to_string(), "worker".to_string())],
        ..Default::default()
    }
}

#[test]
fn explicit_account_home_is_pushed_with_its_source_marker() {
    let mut config = worker_config();
    config.apply_codex_home(Some("/home/op/.codex-alt"), Some("explicit"));

    assert!(
        config
            .env
            .iter()
            .any(|(k, v)| k == "CODEX_HOME" && v == "/home/op/.codex-alt")
    );
    assert!(
        config
            .env
            .iter()
            .any(|(k, v)| k == "CAS_FACTORY_CODEX_HOME_SOURCE" && v == "explicit")
    );
}

#[test]
fn tilde_paths_are_expanded_like_the_claude_side() {
    let mut config = worker_config();
    config.apply_codex_home(Some("~/.codex-work"), Some("supervisor"));

    let value = config
        .env
        .iter()
        .find_map(|(k, v)| (k == "CODEX_HOME").then_some(v.as_str()))
        .expect("CODEX_HOME was not pushed");
    assert!(!value.starts_with('~'), "tilde was not expanded: {value}");
    assert!(value.ends_with("/.codex-work"));
}

#[test]
fn omitting_the_account_home_leaves_inheritance_untouched() {
    let mut config = worker_config();
    config.apply_codex_home(None, Some("supervisor"));

    assert!(!config.env.iter().any(|(k, _)| k == "CODEX_HOME"));
    assert!(
        !config
            .env
            .iter()
            .any(|(k, _)| k == "CAS_FACTORY_CODEX_HOME_SOURCE")
    );
}

#[test]
fn supervisor_panes_never_receive_a_worker_account_home() {
    let mut env = vec![("CAS_AGENT_ROLE".to_string(), "supervisor".to_string())];
    push_codex_home_env(&mut env, "supervisor", Some("/home/op/.codex-alt"));

    assert!(!env.iter().any(|(k, _)| k == "CODEX_HOME"));
}

#[test]
fn worker_home_is_an_existing_host_home() {
    let host_home = dirs::home_dir().expect("test host has a home directory");
    assert!(
        host_home.is_dir(),
        "host home must exist: {}",
        host_home.display()
    );

    let config = PtyConfig::codex(
        "test-worker",
        "worker",
        std::path::PathBuf::from("/tmp"),
        None,
        None,
        None,
        None,
        None,
        None,
    );
    let worker_home = config
        .env
        .iter()
        .rev()
        .find_map(|(key, value)| (key == "HOME").then_some(value.as_str()))
        .expect("Codex worker must receive an explicit HOME");
    assert_eq!(worker_home, host_home.to_string_lossy());
    assert!(std::path::Path::new(worker_home).is_dir());
    assert!(!config.env.iter().any(|(key, _)| key == "PLAYWRIGHT_MCP_USER_DATA_DIR"));
}
