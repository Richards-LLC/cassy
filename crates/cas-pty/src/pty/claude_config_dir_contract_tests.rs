use super::*;

fn env_value(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .rev()
        .find_map(|(candidate, value)| (candidate == key).then(|| value.clone()))
}

#[test]
fn explicit_claude_config_dir_expands_tilde_into_worker_env() {
    let mut env = Vec::new();
    push_claude_config_dir_env(&mut env, "worker", Some("~/.claude-alt"));

    let home = dirs::home_dir().expect("test host has a home directory");
    assert_eq!(
        env_value(&env, "CLAUDE_CONFIG_DIR").as_deref(),
        Some(home.join(".claude-alt").to_string_lossy().as_ref())
    );
    assert_eq!(
        env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR").as_deref(),
        Some(home.join(".claude-alt").to_string_lossy().as_ref())
    );
}

#[test]
fn default_claude_config_dir_keeps_legacy_main_credential_store() {
    let mut env = Vec::new();
    let removes_secure_storage =
        push_claude_account_env(&mut env, "worker", Some("~/.claude"), None);

    assert!(removes_secure_storage);
    assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
}

#[test]
fn requester_secure_storage_preserves_unset_empty_and_set_values() {
    let cases = [
        (Some(None), None),
        (Some(Some("")), Some("")),
        (Some(Some("~/.claude-keychain")), Some("~/.claude-keychain")),
    ];
    let home = dirs::home_dir().expect("test host has a home directory");
    for (selector, expected) in cases {
        let mut config = PtyConfig::default();
        config.apply_claude_account(Some("~/.claude-work"), selector, Some("supervisor"));
        assert_eq!(
            env_value(&config.env, "CLAUDE_SECURESTORAGE_CONFIG_DIR").as_deref(),
            expected
                .map(|value| {
                    if value.is_empty() {
                        value.to_string()
                    } else {
                        home.join(value.trim_start_matches("~/"))
                            .to_string_lossy()
                            .into_owned()
                    }
                })
                .as_deref()
        );
        assert_eq!(
            config
                .env_remove
                .iter()
                .any(|key| key == "CLAUDE_SECURESTORAGE_CONFIG_DIR"),
            expected.is_none()
        );
    }
}

#[test]
fn omitted_claude_config_dir_adds_no_env_entry() {
    let mut env = Vec::new();
    push_claude_config_dir_env(&mut env, "worker", None);

    assert_eq!(env_value(&env, "CLAUDE_CONFIG_DIR"), None);
    assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
}

#[test]
fn non_worker_claude_config_dir_adds_no_env_entry() {
    let mut env = Vec::new();
    push_claude_config_dir_env(&mut env, "supervisor", Some("~/.claude-alt"));

    assert_eq!(env_value(&env, "CLAUDE_CONFIG_DIR"), None);
    assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
}
