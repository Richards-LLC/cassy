use crate::worker_cli::worker_cli_from_agent;

#[test]
fn worker_cli_from_agent_parses_grok_metadata() {
    let mut agent = cas_types::Agent::new("sess-1".to_string(), "grok-worker".to_string());
    agent
        .metadata
        .insert("worker_cli".to_string(), "grok".to_string());
    assert_eq!(worker_cli_from_agent(&agent), cas_mux::SupervisorCli::Grok);
}

#[test]
fn worker_cli_from_agent_defaults_to_claude_when_missing_or_invalid() {
    let agent = cas_types::Agent::new("sess-1".to_string(), "legacy-worker".to_string());
    assert_eq!(
        worker_cli_from_agent(&agent),
        cas_mux::SupervisorCli::Claude,
        "no worker_cli metadata (legacy agent) must default to Claude"
    );

    let mut bad_agent = cas_types::Agent::new("sess-2".to_string(), "bad-worker".to_string());
    bad_agent
        .metadata
        .insert("worker_cli".to_string(), "not-a-real-cli".to_string());
    assert_eq!(
        worker_cli_from_agent(&bad_agent),
        cas_mux::SupervisorCli::Claude,
        "an unparseable worker_cli value must default to Claude, not panic"
    );
}
