use super::*;

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

#[test]
fn neon_stdio_child_runs_in_utc_so_naive_timestamps_are_not_shifted() {
    let env = with_pinned_timezone(
        "/home/u/.nvm/versions/node/v24/bin/npx",
        &args(&["-y", "@neondatabase/mcp-server-neon@0.6.5", "start"]),
        vec![("NEON_API_KEY".to_string(), "k".to_string())],
    );
    assert!(
        env.contains(&("TZ".to_string(), "UTC".to_string())),
        "{env:?}"
    );
    assert!(env.contains(&("NEON_API_KEY".to_string(), "k".to_string())));

    let postgres = with_pinned_timezone(
        "npx",
        &args(&[
            "-y",
            "@modelcontextprotocol/server-postgres",
            "postgres://db",
        ]),
        Vec::new(),
    );
    assert_eq!(postgres, vec![("TZ".to_string(), "UTC".to_string())]);
}

#[test]
fn an_operator_timezone_wins_and_other_servers_keep_the_host_zone() {
    let configured = vec![("TZ".to_string(), "America/New_York".to_string())];
    assert_eq!(
        with_pinned_timezone(
            "npx",
            &args(&["@neondatabase/mcp-server-neon"]),
            configured.clone()
        ),
        configured
    );
    assert!(
        with_pinned_timezone("npx", &args(&["@playwright/mcp@latest"]), Vec::new()).is_empty()
    );
}
