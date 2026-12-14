use crate::config::meta::*;

#[test]
fn cas_8095_team_only_config_roundtrips_through_registered_accessors() {
    let reg = ConfigRegistry::new();
    reg.validate("cloud.team_only", "true").unwrap();
    assert!(reg.validate("cloud.team_only", "not-a-bool").is_err());
    let mut config = crate::config::Config::default();
    assert_eq!(config.get("cloud.team_only").as_deref(), Some("false"));
    config.set("cloud.team_only", "true").unwrap();
    assert_eq!(config.get("cloud.team_only").as_deref(), Some("true"));
    assert!(
        config
            .list()
            .contains(&("cloud.team_only".into(), "true".into()))
    );
    let source = toml::to_string(&config).unwrap();
    let mut parsed: crate::config::Config = toml::from_str(&source).unwrap();
    assert_eq!(parsed.get("cloud.team_only").as_deref(), Some("true"));
    parsed
        .set(
            "cloud.team_only",
            reg.get("cloud.team_only").unwrap().default,
        )
        .unwrap();
    assert_eq!(parsed.get("cloud.team_only").as_deref(), Some("false"));
}

#[test]
fn test_registry_has_all_sections() {
    let reg = ConfigRegistry::new();
    let sections = reg.sections();

    assert!(sections.contains(&"sync"));
    assert!(sections.contains(&"cloud"));
    assert!(sections.contains(&"hooks"));
    assert!(sections.contains(&"hooks.stop"));
    assert!(sections.contains(&"hooks.plan_mode"));
    assert!(sections.contains(&"tasks"));
    assert!(sections.contains(&"issues"));
    assert!(sections.contains(&"history"));
    assert!(sections.contains(&"dev"));
    assert!(sections.contains(&"notifications"));
    // New sections
    assert!(sections.contains(&"coordination"));
    assert!(sections.contains(&"lease"));
    assert!(sections.contains(&"telemetry"));
    assert!(sections.contains(&"skill_validation"));
}

#[test]
fn test_registry_count() {
    let reg = ConfigRegistry::new();
    // Should have 50 options across all sections (33 + 17 notification options)
    assert!(
        reg.count() >= 50,
        "Expected 50+ config options, got {}",
        reg.count()
    );
}

#[test]
fn test_validate_bool() {
    let reg = ConfigRegistry::new();

    assert!(reg.validate("sync.enabled", "true").is_ok());
    assert!(reg.validate("sync.enabled", "false").is_ok());
    assert!(reg.validate("sync.enabled", "yes").is_ok());
    assert!(reg.validate("sync.enabled", "invalid").is_err());
    for (value, expected) in [
        ("yes", "true"),
        ("no", "false"),
        ("1", "true"),
        ("0", "false"),
    ] {
        assert!(reg.validate("sync.enabled", value).is_ok());
        let mut config = crate::config::Config::default();
        config
            .set("sync.enabled", value)
            .unwrap_or_else(|error| panic!("registry-approved boolean {value} was rejected: {error}"));
        assert_eq!(config.get("sync.enabled").as_deref(), Some(expected), "{value}");
    }
    assert!(reg.validate("sync.promotion_threshold", "2").is_ok());
    assert!(reg.validate("sync.promotion_threshold", "1").is_err());
    assert!(reg.validate("sync.demotion_threshold", "2").is_ok());
    assert!(reg.validate("sync.demotion_threshold", "1").is_err());
    assert!(reg.validate("skill_validation.require_sandbox", "true").is_ok());
    assert!(reg.validate("skill_validation.require_sandbox", "maybe").is_err());
}

#[test]
fn test_validate_int_range() {
    let reg = ConfigRegistry::new();

    assert!(reg.validate("cloud.interval_secs", "300").is_ok());
    assert!(reg.validate("cloud.interval_secs", "30").is_ok());
    assert!(reg.validate("cloud.interval_secs", "3600").is_ok());
    assert!(reg.validate("cloud.interval_secs", "9").is_err()); // Below min
    assert!(reg.validate("cloud.interval_secs", "10000").is_err()); // Above max
    assert!(reg.validate("cloud.queue_pending_warning", "200").is_ok());
    assert!(reg.validate("cloud.queue_pending_warning", "0").is_err());
    assert!(reg.validate("cloud.queue_oldest_warning_secs", "21600").is_ok());
    assert!(reg.validate("cloud.queue_oldest_warning_secs", "59").is_err());
}

#[test]
fn test_search() {
    let reg = ConfigRegistry::new();

    let results = reg.search("token");
    assert!(results.len() >= 2); // hooks.token_budget and hooks.plan_mode.token_budget
}

#[test]
fn test_section_keys() {
    let reg = ConfigRegistry::new();

    let sync_keys = reg.section_keys("sync");
    assert!(sync_keys.contains(&"sync.enabled"));
    assert!(sync_keys.contains(&"sync.target"));
    assert!(sync_keys.contains(&"sync.min_helpful"));
    assert!(sync_keys.contains(&"sync.promotion_threshold"));
    assert!(sync_keys.contains(&"sync.demotion_threshold"));
    assert!(sync_keys.contains(&"sync.promotion_evidence"));
}

#[test]
fn test_is_modified() {
    let reg = ConfigRegistry::new();
    let meta = reg.get("sync.enabled").unwrap();

    assert!(!meta.is_modified("true"));
    assert!(meta.is_modified("false"));
}

fn doc_config_rows(doc: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in doc.lines() {
        if line.starts_with("| Config key | Default |") {
            in_table = true;
        } else if !line.starts_with('|') {
            in_table = false;
        } else if in_table && !line.starts_with("| ---") {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(|cell| cell.trim().trim_matches('`')).collect();
            rows.push((cells[0].to_string(), cells[1].to_string()));
        }
    }
    rows
}

fn doc_config_mismatches(doc: &str) -> Vec<String> {
    let registry = ConfigRegistry::new();
    let config = crate::config::Config::default();
    doc_config_rows(doc)
        .into_iter()
        .filter(|(key, default)| {
            registry.get(key).map(|meta| meta.default) != Some(default.as_str())
                || config.get(key).as_deref() != Some(default.as_str())
        })
        .map(|(key, _)| key)
        .collect()
}

#[test]
fn contributing_config_defaults_match_the_registry_and_config() {
    let doc = include_str!("../../../../../cas-cli/docs/CONTRIBUTING.md");
    assert!(doc_config_rows(doc).len() >= 4);
    assert_eq!(Vec::<String>::new(), doc_config_mismatches(doc));
    let wrong = "| Config key | Default |\n| --- | --- |\n| `factory.build_guard.max_load_ratio` | `9.0` |\n| `factory.no_such_key` | `1` |\n";
    assert_eq!(vec!["factory.build_guard.max_load_ratio", "factory.no_such_key"], doc_config_mismatches(wrong));
}
