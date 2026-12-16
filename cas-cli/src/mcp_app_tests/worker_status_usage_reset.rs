//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/transcript_tests.rs` that need the `cas` application.

use crate::mcp::tools::service::factory_ops::transcripts::{
    STATUS_ROLLOUT_ENTRIES, STATUS_ROLLOUT_FILES, status_codex_rollout_entries,
    worker_usage_reset_lines,
};

#[test]
fn worker_status_reset_fallback_bounds_rollout_inventory_and_reads_recent_tails() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = env.home().join(".codex");
    let archive = root.join("sessions/2025/01/01");
    let recent = root.join("sessions/2026/10/27");
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::create_dir_all(&recent).unwrap();
    let now = chrono::Utc::now();
    for i in 0..=STATUS_ROLLOUT_FILES {
        let path = recent.join(format!("rollout-{i:02}.jsonl"));
        let body = if i == 0 { serde_json::json!({"rate_limits": {
            "primary": {"window_minutes":300,"resets_at":now.timestamp()+3600},
            "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+86400}
        }}).to_string() } else { "{}".into() };
        std::fs::write(&path, body).unwrap();
        std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(i as u64+10))).unwrap();
    }
    let prior_entries = status_codex_rollout_entries(&root).count();
    let archive_budget = STATUS_ROLLOUT_ENTRIES.saturating_sub(prior_entries);
    assert!(archive_budget > 1 && archive_budget < 300, "fixture cap must split the 300-file day");
    for i in 0..300 {
        let path = archive.join(format!("rollout-{i:03}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)).unwrap();
    }
    let old_sample = std::fs::read_dir(&archive).unwrap().take(archive_budget)
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let newest_candidates = (0..300).rev().take(archive_budget)
        .map(|i| format!("rollout-{i:03}.jsonl"))
        .filter(|name| name != "rollout-299.jsonl")
        .collect::<Vec<_>>();
    let skipped_newest = newest_candidates.iter()
        .find(|name| !old_sample.contains(*name))
        // Some filesystems already enumerate this prefix newest-first.
        // Keep that valid layout as a control instead of panicking.
        .or_else(|| newest_candidates.iter().find(|name| old_sample.contains(*name)))
        .expect("fixture must contain a newest-name candidate")
        .clone();
    let newest_path = archive.join(&skipped_newest);
    std::fs::write(&newest_path, serde_json::json!({"rate_limits": {
        "primary": {"window_minutes":300,"resets_at":now.timestamp()+3600},
        "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+86400}
    }}).to_string()).unwrap();
    std::fs::File::open(newest_path).unwrap().set_times(std::fs::FileTimes::new()
        .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(31))).unwrap();
    let newest_named_path = archive.join("rollout-299.jsonl");
    std::fs::write(&newest_named_path, serde_json::json!({"rate_limits": {
        "primary": {"window_minutes":300,"resets_at":now.timestamp()+7200},
        "secondary": {"window_minutes":10080,"resets_at":now.timestamp()+172800}
    }}).to_string()).unwrap();
    std::fs::File::open(newest_named_path).unwrap().set_times(std::fs::FileTimes::new()
        .set_modified(std::time::SystemTime::UNIX_EPOCH+std::time::Duration::from_secs(30))).unwrap();
    let inspected = status_codex_rollout_entries(&root).count();
    assert!(inspected <= STATUS_ROLLOUT_ENTRIES, "status scanned {inspected} entries");
    let mut agent = cas_types::Agent::new("bounded-reset".into(), "worker".into());
    agent.metadata.insert("worker_cli".into(), "codex".into());
    agent.metadata.insert("worker_account_dir".into(), root.to_string_lossy().into_owned());
    let newest = worker_usage_reset_lines(&agent, None, now);
    let expected_reset = crate::account_registry::usage::format_reset(Some(now + chrono::Duration::hours(1)), now);
    assert!(newest.contains(&format!("5h: {expected_reset}")) && newest.contains("weekly: resets "),
        "newest rollout name in a 300-file day folder must survive the inventory cap: {newest}");
    std::fs::remove_file(archive.join(&skipped_newest)).unwrap();
    let newest_named = worker_usage_reset_lines(&agent, None, now);
    let expected_named_reset = crate::account_registry::usage::format_reset(Some(now + chrono::Duration::hours(2)), now);
    assert!(newest_named.contains(&format!("5h: {expected_named_reset}")),
        "the newest filename must remain in the capped sample: {newest_named}");
    std::fs::remove_file(archive.join("rollout-299.jsonl")).unwrap();
    let unknown = worker_usage_reset_lines(&agent, None, now);
    assert!(!unknown.contains("resets "), "an older file outside the newest 8 by mtime must stay unknown: {unknown}");
    std::fs::remove_file(recent.join(format!("rollout-{:02}.jsonl", STATUS_ROLLOUT_FILES))).unwrap();
    let known = worker_usage_reset_lines(&agent, None, now);
    assert!(known.contains("5h: resets ") && known.contains("weekly: resets "), "{known}");
}
