use super::validate_supervisor_override;

#[test]
fn supervisor_override_requires_a_non_empty_reason() {
    let error = validate_supervisor_override(true, Some("   "), true)
        .expect_err("supervisor override without a reason must be rejected");
}

#[test]
fn supervisor_override_is_supervisor_only() {
    let error = validate_supervisor_override(true, Some("reviewed"), false)
        .expect_err("workers must not issue supervisor overrides");
}
