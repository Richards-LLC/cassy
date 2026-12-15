use super::resolve_factory_epic_owner;

#[test]
fn test_9fff_factory_epic_owner_prefers_agent_id() {
    let owner = resolve_factory_epic_owner(
        Some("agent-uuid".into()),
        Some("display-name".into()),
        Some("session".into()),
    )
    .unwrap();
    assert_eq!(owner, "agent-uuid");
}

#[test]
fn test_9fff_factory_epic_owner_falls_back_to_name_then_session() {
    assert_eq!(
        resolve_factory_epic_owner(None, Some("owner-sup".into()), Some("sess".into()))
            .unwrap(),
        "owner-sup"
    );
    assert_eq!(
        resolve_factory_epic_owner(None, None, Some("sess-only".into())).unwrap(),
        "sess-only"
    );
}

#[test]
fn test_9fff_factory_epic_create_rejects_when_identity_unresolvable() {
    let err = resolve_factory_epic_owner(None, None, None).unwrap_err();

    // Empty strings must not count as identity either.
    let err_empty =
        resolve_factory_epic_owner(Some("  ".into()), Some("".into()), None).unwrap_err();
}

/// cas-cc74: create write boundary trims owner identity before store.
#[test]
fn test_cc74_factory_epic_owner_trims_whitespace() {
    let owner =
        resolve_factory_epic_owner(Some("  agent-uuid  ".into()), Some("display".into()), None)
            .unwrap();
    assert_eq!(owner, "agent-uuid");
}
