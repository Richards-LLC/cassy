use super::*;

#[test]
fn server_handoff_is_unique_parent_bound_exact_and_secret_free() {
    let (_store, dir) = create_test_store();
    let sentinel = b"CAS_SENTINEL_RAW_VERIFIER_CREDENTIAL_6939";
    let dispatch = create_verification_dispatch(
        dir.path(),
        "cas-handoff-a",
        "parent-agent",
        "parent-agent",
        Utc::now() + Duration::minutes(10),
    )
    .expect("dispatch");
    let handoff = issue_server_verifier_handoff_with_secret(
        dir.path(),
        "cas-handoff-a",
        &dispatch.id,
        "parent-agent",
        "tool-use-a",
        sentinel,
    )
    .expect("sealed handoff");
    assert!(handoff.id.starts_with(SERVER_HANDOFF_ID_PREFIX));
    assert!(handoff.expires_at > dispatch.deadline_at,
        "official credential TTL must outlive the shorter dispatch work deadline");
    assert_eq!(handoff.expires_at, handoff.issued_at + Duration::minutes(VERIFIER_CAPABILITY_TTL_MINUTES));
    assert!(
        !serde_json::to_string(&handoff)
            .expect("serialize")
            .contains(std::str::from_utf8(sentinel).unwrap()),
        "typed handoff must never serialize raw entropy"
    );
    assert!(
        issue_server_verifier_handoff_with_secret(
            dir.path(),
            "cas-handoff-a",
            &dispatch.id,
            "parent-agent",
            "tool-use-b",
            b"other-secret",
        )
        .unwrap_err()
        .to_string()
        .contains("already awaiting SubagentStart"),
        "one parent cannot mint a second concurrent unbound handoff"
    );
    assert!(
        bind_server_verifier_handoff(dir.path(), "wrong-parent", "verifier-child").is_err(),
        "a different parent cannot bind the pending handoff"
    );

    let bound = bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child")
        .expect("bind exact official child");
    assert_eq!(bound.id, handoff.id);
    assert_eq!(bound.verifier_agent_id.as_deref(), Some("verifier-child"));
    assert!(
        !cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-a")
            .expect("bound cleanup no-op"),
        "cleanup must never remove a bound audit row"
    );
    assert!(
        inspect_bound_server_verifier_handoff(
            dir.path(),
            "cas-handoff-a",
            "wrong-child",
            Some(&dispatch.id),
        )
        .is_err(),
        "a different child cannot inspect the bound handoff"
    );
    assert!(
        inspect_bound_server_verifier_handoff(
            dir.path(),
            "cas-handoff-other",
            "verifier-child",
            Some(&dispatch.id),
        )
        .is_err(),
        "the bound handoff cannot cross task scope"
    );
    assert!(
        inspect_bound_server_verifier_handoff(
            dir.path(),
            "cas-handoff-a",
            "verifier-child",
            Some("vdisp-wrong"),
        )
        .is_err(),
        "the bound handoff cannot cross dispatch scope"
    );

    let inspected = inspect_bound_server_verifier_handoff(
        dir.path(),
        "cas-handoff-a",
        "verifier-child",
        Some(&dispatch.id),
    )
    .expect("inspect exact bound handoff");
    let conn = Connection::open(dir.path().join("cas.db")).expect("db");
    consume_server_verifier_handoff_with_conn(
        &conn,
        &inspected.id,
        "cas-handoff-a",
        "verifier-child",
    )
    .expect("consume once");
    assert!(
        consume_server_verifier_handoff_with_conn(
            &conn,
            &inspected.id,
            "cas-handoff-a",
            "verifier-child",
        )
        .is_err(),
        "server handoff replay must fail"
    );
    drop(conn);

    let sentinel_text = std::str::from_utf8(sentinel).unwrap();
    for name in ["cas.db", "cas.db-wal", "cas.db-shm"] {
        let path = dir.path().join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes
                    .windows(sentinel_text.len())
                    .any(|window| window == sentinel_text.as_bytes()),
                "raw sentinel leaked into {}",
                path.display()
            );
        }
    }
}

#[test]
fn replacement_handoff_claims_a_pending_dispatch_past_its_deadline_gh_2135() {
    let (_store, dir) = create_test_store();
    let dispatch = create_verification_dispatch(
        dir.path(),
        "cas-handoff-expired",
        "owner",
        "owner",
        Utc::now() - Duration::minutes(5),
    )
    .expect("dispatch");
    issue_server_verifier_handoff(dir.path(), "cas-handoff-expired", &dispatch.id, "owner", "replacement")
        .expect("replacement handoff on an expired pending dispatch");
    let bound = bind_server_verifier_handoff(dir.path(), "owner", "replacement-child")
        .expect("replacement claims the exact dispatch");
    assert_eq!(bound.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
    let claimed = get_verification_dispatch(dir.path(), &dispatch.id).unwrap();
    assert_eq!(claimed.state, VerificationDispatchState::Claimed);
    assert!(claimed.deadline_at > Utc::now());
}

#[test]
fn refused_replacement_handoff_is_typed_not_a_parse_error_gh_2135() {
    let (_store, dir) = create_test_store();
    let dispatch = create_verification_dispatch(
        dir.path(),
        "cas-handoff-foreign",
        "owner",
        "owner",
        Utc::now() + Duration::minutes(10),
    )
    .expect("dispatch");
    let child = Agent::new_sub_agent("child".into(), "task-verifier".into(), "not-the-owner".into());
    let error = issue_and_bind_server_verifier_handoff(
        dir.path(),
        "cas-handoff-foreign",
        &dispatch.id,
        "daemon:foreign",
        &child,
    )
    .unwrap_err();
    assert!(
        matches!(&error, StoreError::VerifierHandoffNotActive { dispatch_id } if *dispatch_id == dispatch.id),
        "{error:?}"
    );
    // A valid handoff can lose its active proof cycle before a child binds.
    issue_server_verifier_handoff(dir.path(), "cas-handoff-foreign", &dispatch.id, "owner", "late-bind").unwrap();
    let conn = Connection::open(dir.path().join("cas.db")).unwrap();
    conn.execute("UPDATE verification_dispatches SET owner_agent_id = 'new-owner' WHERE id = ?1", [&dispatch.id]).unwrap();
    let error = bind_server_verifier_handoff(dir.path(), "owner", "late-child").unwrap_err();
    assert!(matches!(error, StoreError::VerifierHandoffNotActive { dispatch_id } if dispatch_id == dispatch.id));

}

#[test]
fn server_handoff_cleanup_matches_only_exact_unbound_tool_use() {
    let (_store, dir) = create_test_store();
    let dispatch = create_verification_dispatch(
        dir.path(),
        "cas-handoff-cleanup",
        "parent-agent",
        "parent-agent",
        Utc::now() + Duration::minutes(10),
    )
    .expect("dispatch");
    issue_server_verifier_handoff_with_secret(
        dir.path(),
        "cas-handoff-cleanup",
        &dispatch.id,
        "parent-agent",
        "tool-use-exact",
        b"cleanup-secret",
    )
    .expect("handoff");
    assert!(
        !cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-wrong")
            .expect("wrong cleanup")
    );
    assert!(
        cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-exact")
            .expect("exact cleanup")
    );
    assert!(
        bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child").is_err(),
        "cleaned handoff cannot bind later"
    );
    let conn = Connection::open(dir.path().join("cas.db")).expect("db after cleanup");
    let pending_after_cleanup: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM verification_handoffs WHERE state = 'pending'",
            [],
            |row| row.get(0),
        )
        .expect("pending after cleanup");
    assert_eq!(
        pending_after_cleanup, 0,
        "exact failure cleanup must not leave an orphan pending handoff"
    );
    drop(conn);

    let expired = issue_server_verifier_handoff_with_secret(
        dir.path(),
        "cas-handoff-cleanup",
        &dispatch.id,
        "parent-agent",
        "tool-use-expired",
        b"expired-secret",
    )
    .expect("expiring handoff");
    let conn = Connection::open(dir.path().join("cas.db")).expect("db");
    conn.execute(
        "UPDATE verification_capabilities SET expires_at = ?2 WHERE id = ?1",
        params![expired.id, (Utc::now() - Duration::seconds(1)).to_rfc3339()],
    )
    .expect("expire handoff");
    drop(conn);
    assert!(
        bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child").is_err(),
        "expired handoff cannot bind"
    );
    let replacement = issue_server_verifier_handoff_with_secret(
        dir.path(),
        "cas-handoff-cleanup",
        &dispatch.id,
        "parent-agent",
        "tool-use-after-expiry",
        b"restart-secret",
    )
    .expect("expired unbound handoff is reaped before restart-safe issuance");
    let conn = Connection::open(dir.path().join("cas.db")).expect("db after restart");
    let (expired_rows, live_pending): (i64, i64) = conn
        .query_row(
            "SELECT
                    (SELECT COUNT(*) FROM verification_handoffs
                     WHERE capability_id = ?1),
                    (SELECT COUNT(*) FROM verification_handoffs
                     WHERE capability_id = ?2 AND state = 'pending')",
            params![expired.id, replacement.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("restart handoff state");
    assert_eq!(
        expired_rows, 0,
        "restart/expiry recovery must reap the orphaned pending row"
    );
    assert_eq!(
        live_pending, 1,
        "restart/expiry recovery must leave exactly the replacement pending"
    );
}
