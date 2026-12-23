use crate::cloud::config::CloudConfig;

#[test]
fn config_set_team_roundtrip() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("cloud.json");

    let mut config = CloudConfig::default();
    config.set_team("550e8400-e29b-41d4-a716-446655440000", "<unknown>");
    config.save_to(&path).unwrap();

    let loaded = CloudConfig::load_from(&path).unwrap();
    assert_eq!(
        loaded.team_id.as_deref(),
        Some("550e8400-e29b-41d4-a716-446655440000")
    );
    assert_eq!(loaded.team_slug.as_deref(), Some("<unknown>"));

    let mut loaded = loaded;
    loaded.clear_team();
    loaded.save_to(&path).unwrap();

    let reloaded = CloudConfig::load_from(&path).unwrap();
    assert!(reloaded.team_id.is_none());
    assert!(reloaded.team_slug.is_none());
}
