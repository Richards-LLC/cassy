//! cas-c7c2 — `memory recent` ordering contract.

use crate::support::*;
use cas::mcp::CasCore;
use cas::mcp::tools::*;
use rmcp::handler::server::wrapper::Parameters;
use rusqlite::Connection;

/// The listed rows of `memory recent`, after checking the declared order.
async fn recent_rows(service: &CasCore) -> Vec<String> {
    let result = service
        .cas_recent(Parameters(RecentRequest { n: 2 }))
        .await
        .expect("recent should succeed");
    let text = extract_text(result);
    assert!(
        text.contains("ordered_by: recent_at desc, id desc"),
        "recent response must state its ordering contract: {text}"
    );
    text.lines()
        .filter(|line| line.starts_with("- ["))
        .map(str::to_string)
        .collect()
}

fn remember_request(content: &str, title: &str) -> RememberRequest {
    RememberRequest {
        scope: "project".to_string(),
        content: content.to_string(),
        entry_type: "learning".to_string(),
        tags: None,
        title: Some(title.to_string()),
        importance: 0.5,
        valid_from: None,
        valid_until: None,
        team_id: None,
        bypass_overlap: None,
        mode: None,
        expected_updated_at: None,
        personal: None,
    }
}

#[tokio::test]
async fn recent_declares_and_applies_stable_id_tie_break() {
    let mut test_env = TestEnvGuard::temp_home();
    let (temp, service) = setup_cas(&mut test_env);
    // GH #2919: a signed-in project reads memory through the syncing wrapper.
    let mut cloud = cas::cloud::CloudConfig::default();
    cloud.token = Some("fixture-token".to_string());
    cloud
        .save_to_cas_dir(&temp.path().join(".cas"))
        .expect("cloud login fixture should save");

    let first = service
        .cas_remember(Parameters(remember_request(
            "recent ordering first entry",
            "first",
        )))
        .await
        .expect("first entry should be stored");
    let first_id = extract_entry_id(&extract_text(first))
        .expect("first entry id")
        .to_string();

    let second = service
        .cas_remember(Parameters(remember_request(
            "recent ordering second entry",
            "second",
        )))
        .await
        .expect("second entry should be stored");
    let second_id = extract_entry_id(&extract_text(second))
        .expect("second entry id")
        .to_string();
    // Memory IDs are opaque; creation order does not imply lexical order.
    assert_ne!(first_id, second_id, "fixtures must have distinct IDs");
    let mut expected_ids = [first_id.as_str(), second_id.as_str()];
    expected_ids.sort_unstable();
    let [lower_id, higher_id] = expected_ids;

    let conn = Connection::open(temp.path().join(".cas/cas.db"))
        .expect("test store database should be reachable");
    // Old rows last edited at the same instant: the ranking time, not the
    // creation time, is printed, and the tie falls to the higher id.
    const RANKED_AT: &str = "2026-08-09T12:00:00+00:00";
    conn.execute(
        "UPDATE entries SET created = ?1, updated_at = ?2 WHERE id IN (?3, ?4)",
        rusqlite::params!["2026-07-21T19:32:06+00:00", RANKED_AT, first_id, second_id],
    )
    .expect("fixture timestamps should tie");

    let tied = recent_rows(&service).await;
    assert_eq!(tied.len(), 2, "{tied:?}");
    assert!(tied[0].starts_with(&format!("- [{higher_id}] {RANKED_AT} ")), "{tied:?}");
    assert!(tied[1].starts_with(&format!("- [{lower_id}] {RANKED_AT} ")), "{tied:?}");

    // Feedback is maintenance: same rows, same printed times.
    service
        .cas_helpful(Parameters(IdRequest { id: lower_id.to_string() }))
        .await
        .expect("helpful should succeed");
    assert_eq!(recent_rows(&service).await, tied);

    // A content edit makes the row recent again.
    service
        .cas_update(Parameters(EntryUpdateRequest {
            valid_until: None,
            id: lower_id.to_string(),
            title: None,
            content: Some("recent ordering edited entry".to_string()),
            tags: None,
            importance: None,
        }))
        .await
        .expect("update should succeed");
    let edited = recent_rows(&service).await;
    assert!(edited[0].starts_with(&format!("- [{lower_id}] ")), "{edited:?}");
    assert!(!edited[0].contains(RANKED_AT), "{edited:?}");
    assert!(edited[1].starts_with(&format!("- [{higher_id}] {RANKED_AT} ")), "{edited:?}");
}
