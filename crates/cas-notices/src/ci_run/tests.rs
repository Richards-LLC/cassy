use super::*;

#[test]
fn ci_completed_filter_needs_the_full_sha() {
    assert!(parse_ci_completed(&serde_json::json!({"sha": "fba7a3365"})).is_err());
    assert!(parse_ci_completed(&serde_json::json!({"workflow": "CI"})).is_err());
}
