use super::epic_close_owner_gate;

#[test]
fn test_9fff_owner_match_by_id_or_name_allows_close() {
    assert!(
        epic_close_owner_gate("cas-epic", "owner-id", Some("owner-id"), None, None).is_ok()
    );
    assert!(
        epic_close_owner_gate("cas-epic", "owner-sup", None, Some("owner-sup"), None).is_ok()
    );
}

#[test]
fn test_9fff_wrong_identity_rejects_close() {
    let err = epic_close_owner_gate(
        "cas-epic",
        "owner-id",
        Some("other-id"),
        Some("other-sup"),
        None,
    )
    .unwrap_err();
}

/// Review P1: unknown caller must fail closed — never fall through when
/// epic_verification_owner is set.
#[test]
fn test_9fff_unknown_caller_identity_fail_closed() {
    let err = epic_close_owner_gate("cas-epic", "owner-id", None, None, None).unwrap_err();
}

/// cas-cc74: close compare trims owner + identity facets.
#[test]
fn test_cc74_close_owner_gate_trims_whitespace() {
    assert!(
        epic_close_owner_gate("cas-epic", "  owner-id  ", Some("owner-id"), None, None).is_ok()
    );
    assert!(
        epic_close_owner_gate("cas-epic", "owner-id", Some("  owner-id  "), None, None).is_ok()
    );
}
