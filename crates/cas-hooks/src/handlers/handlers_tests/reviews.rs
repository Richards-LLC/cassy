use crate::handlers::*;

#[test]
fn test_build_learning_review_context_store_error() {
    use crate::store::mock::MockStore;
    use cas_store::StoreError;

    let store = MockStore::new();
    store.inject_error(StoreError::Other("Test store error".to_string()));

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.learning_review_enabled = true;
    hook_config.stop.learning_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return Some with error context (not None - fail explicitly, don't skip)
    let result = build_learning_review_context(&store, &config);
    assert!(
        result.is_some(),
        "Store error should return error context, not None"
    );
    let context = result.unwrap();
    assert!(
        context.contains("learning-review-error"),
        "Error context should indicate error: {context}"
    );
    assert!(
        context.contains("Failed to check"),
        "Error context should explain the failure: {context}"
    );
}

#[test]
fn test_build_learning_review_context_only_counts_unreviewed() {
    use crate::store::mock::MockStore;
    use crate::types::EntryType;

    let mut entries: Vec<Entry> = (0..3)
        .map(|i| {
            let mut entry = Entry::new(format!("entry-{i}"), format!("Learning {i}"));
            entry.entry_type = EntryType::Learning;
            entry.last_reviewed = None; // Unreviewed
            entry
        })
        .collect();

    for i in 3..5 {
        let mut entry = Entry::new(format!("entry-{i}"), format!("Learning {i}"));
        entry.entry_type = EntryType::Learning;
        entry.last_reviewed = Some(chrono::Utc::now()); // Reviewed
        entries.push(entry);
    }

    let store = MockStore::with_entries(entries);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.learning_review_enabled = true;
    hook_config.stop.learning_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return None since only 3 unreviewed (< threshold of 5)
    let result = build_learning_review_context(&store, &config);
    assert!(result.is_none());
}


#[test]
fn test_build_rule_review_context_disabled() {
    use crate::store::mock::MockRuleStore;

    let rule_store = MockRuleStore::new();
    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = false;
    config.hooks = Some(hook_config);

    // An explicit false override still disables the default-on review.
    let result = build_rule_review_context(&rule_store, &config);
    assert!(result.is_none());
}

#[test]
fn test_build_rule_review_context_below_threshold() {
    use crate::store::mock::MockRuleStore;
    use crate::types::{Rule, RuleStatus};

    let rules: Vec<Rule> = (0..3)
        .map(|i| {
            let mut rule = Rule::new(format!("rule-{i}"), format!("Rule content {i}"));
            rule.status = RuleStatus::Draft;
            rule
        })
        .collect();
    let rule_store = MockRuleStore::with_rules(rules);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return None since count (3) < threshold (5)
    let result = build_rule_review_context(&rule_store, &config);
    assert!(result.is_none());
}

#[test]
fn test_build_rule_review_context_at_threshold() {
    use crate::store::mock::MockRuleStore;
    use crate::types::{Rule, RuleStatus};

    let rules: Vec<Rule> = (0..5)
        .map(|i| {
            let mut rule = Rule::new(format!("rule-{i}"), format!("Rule content {i}"));
            rule.status = RuleStatus::Draft;
            rule
        })
        .collect();
    let rule_store = MockRuleStore::with_rules(rules);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return Some since count (5) >= threshold (5)
    let result = build_rule_review_context(&rule_store, &config);
    assert!(result.is_some());
    let context = result.unwrap();
    assert!(context.contains("rule-review required=\"true\""));
    assert!(context.contains("rule-reviewer"));
    assert!(!context.contains("Task tool"));
}

#[test]
fn test_build_rule_review_context_above_threshold() {
    use crate::store::mock::MockRuleStore;
    use crate::types::{Rule, RuleStatus};

    let rules: Vec<Rule> = (0..10)
        .map(|i| {
            let mut rule = Rule::new(format!("rule-{i}"), format!("Rule content {i}"));
            rule.status = RuleStatus::Draft;
            rule
        })
        .collect();
    let rule_store = MockRuleStore::with_rules(rules);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return Some since count (10) >= threshold (5)
    let result = build_rule_review_context(&rule_store, &config);
    assert!(result.is_some());
    let context = result.unwrap();
    assert!(context.contains("rule-review required=\"true\""));
    assert!(context.contains("10 rules"));
}

#[test]
fn test_build_rule_review_context_threshold_zero() {
    use crate::store::mock::MockRuleStore;

    let rule_store = MockRuleStore::new();
    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 0; // Invalid threshold
    config.hooks = Some(hook_config);

    // Should return error context since threshold = 0 is invalid
    let result = build_rule_review_context(&rule_store, &config);
    assert!(
        result.is_some(),
        "threshold=0 should return error context, not None"
    );
    let context = result.unwrap();
    assert!(
        context.contains("rule-review-error"),
        "Error context should indicate error: {context}"
    );
    assert!(
        context.contains("threshold"),
        "Error context should mention threshold: {context}"
    );
}

#[test]
fn test_build_rule_review_context_store_error() {
    use crate::store::mock::MockRuleStore;
    use cas_store::StoreError;

    let rule_store = MockRuleStore::new();
    rule_store.inject_error(StoreError::Other("Test store error".to_string()));

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return Some with error context (not None - fail explicitly, don't skip)
    let result = build_rule_review_context(&rule_store, &config);
    assert!(
        result.is_some(),
        "Store error should return error context, not None"
    );
    let context = result.unwrap();
    assert!(
        context.contains("rule-review-error"),
        "Error context should indicate error: {context}"
    );
    assert!(
        context.contains("Failed to check"),
        "Error context should explain the failure: {context}"
    );
}

#[test]
fn test_build_rule_review_context_only_counts_draft() {
    use crate::store::mock::MockRuleStore;
    use crate::types::{Rule, RuleStatus};

    let mut rules: Vec<Rule> = (0..3)
        .map(|i| {
            let mut rule = Rule::new(format!("rule-{i}"), format!("Draft rule {i}"));
            rule.status = RuleStatus::Draft;
            rule
        })
        .collect();

    for i in 3..5 {
        let mut rule = Rule::new(format!("rule-{i}"), format!("Proven rule {i}"));
        rule.status = RuleStatus::Proven;
        rules.push(rule);
    }

    let rule_store = MockRuleStore::with_rules(rules);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.rule_review_enabled = true;
    hook_config.stop.rule_review_threshold = 5;
    config.hooks = Some(hook_config);

    // Should return None since only 3 draft (< threshold of 5)
    let result = build_rule_review_context(&rule_store, &config);
    assert!(result.is_none());
}


#[test]
fn test_build_duplicate_detection_context_disabled() {
    use crate::store::mock::MockStore;

    let store = MockStore::new();
    let config = Config::default();

    // Default config has duplicate_detection_enabled = false
    let result = build_duplicate_detection_context(&store, &config);
    assert!(result.is_none());
}

#[test]
fn test_build_duplicate_detection_context_below_threshold() {
    use crate::store::mock::MockStore;

    let entries: Vec<Entry> = (0..10)
        .map(|i| Entry::new(format!("entry-{i}"), format!("Entry content {i}")))
        .collect();
    let store = MockStore::with_entries(entries);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.duplicate_detection_enabled = true;
    hook_config.stop.duplicate_detection_threshold = 20;
    config.hooks = Some(hook_config);

    // Should return None since count (10) < threshold (20)
    let result = build_duplicate_detection_context(&store, &config);
    assert!(result.is_none());
}

#[test]
fn test_build_duplicate_detection_context_at_threshold() {
    use crate::store::mock::MockStore;

    let entries: Vec<Entry> = (0..20)
        .map(|i| Entry::new(format!("entry-{i}"), format!("Entry content {i}")))
        .collect();
    let store = MockStore::with_entries(entries);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.duplicate_detection_enabled = true;
    hook_config.stop.duplicate_detection_threshold = 20;
    config.hooks = Some(hook_config);

    // Should return Some since count (20) >= threshold (20)
    let result = build_duplicate_detection_context(&store, &config);
    assert!(result.is_some());
    let context = result.unwrap();
    assert!(context.contains("duplicate-detection required=\"true\""));
    assert!(context.contains("duplicate-detector"));
    assert!(!context.contains("Task tool"));
}

#[test]
fn test_build_duplicate_detection_context_above_threshold() {
    use crate::store::mock::MockStore;

    let entries: Vec<Entry> = (0..30)
        .map(|i| Entry::new(format!("entry-{i}"), format!("Entry content {i}")))
        .collect();
    let store = MockStore::with_entries(entries);

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.duplicate_detection_enabled = true;
    hook_config.stop.duplicate_detection_threshold = 20;
    config.hooks = Some(hook_config);

    // Should return Some since count (30) >= threshold (20)
    let result = build_duplicate_detection_context(&store, &config);
    assert!(result.is_some());
    let context = result.unwrap();
    assert!(context.contains("duplicate-detection required=\"true\""));
    assert!(context.contains("30 entries"));
}

#[test]
fn test_build_duplicate_detection_context_threshold_zero() {
    use crate::store::mock::MockStore;

    let store = MockStore::new();
    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.duplicate_detection_enabled = true;
    hook_config.stop.duplicate_detection_threshold = 0; // Invalid threshold
    config.hooks = Some(hook_config);

    // Should return error context since threshold = 0 is invalid
    let result = build_duplicate_detection_context(&store, &config);
    assert!(
        result.is_some(),
        "threshold=0 should return error context, not None"
    );
    let context = result.unwrap();
    assert!(
        context.contains("duplicate-detection-error"),
        "Error context should indicate error: {context}"
    );
    assert!(
        context.contains("threshold"),
        "Error context should mention threshold: {context}"
    );
}

#[test]
fn test_build_duplicate_detection_context_store_error() {
    use crate::store::mock::MockStore;
    use cas_store::StoreError;

    let store = MockStore::new();
    store.inject_error(StoreError::Other("Test store error".to_string()));

    let mut config = Config::default();
    let mut hook_config = crate::config::HookConfig::default();
    hook_config.stop.duplicate_detection_enabled = true;
    hook_config.stop.duplicate_detection_threshold = 20;
    config.hooks = Some(hook_config);

    // Should return Some with error context (not None - fail explicitly, don't skip)
    let result = build_duplicate_detection_context(&store, &config);
    assert!(
        result.is_some(),
        "Store error should return error context, not None"
    );
    let context = result.unwrap();
    assert!(
        context.contains("duplicate-detection-error"),
        "Error context should indicate error: {context}"
    );
    assert!(
        context.contains("Failed to check"),
        "Error context should explain the failure: {context}"
    );
}
