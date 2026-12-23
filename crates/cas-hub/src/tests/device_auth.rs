use super::*;

#[tokio::test]
async fn h2_ws_04_ticket_is_five_minute_bound_single_use_under_race() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let (_, context) = paired_context(&auth, now, Scope::default_read_only());
    let ticket = auth
        .issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now)
        .unwrap();
    assert_eq!(ticket.expires_at, now + Duration::minutes(5));

    let first = auth.clone();
    let second = auth.clone();
    let raw = ticket.ticket.clone();
    let raw_two = raw.clone();
    let (one, two) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            first.consume_ws_ticket(
                &raw,
                "https://controller.example",
                "factory-a",
                "/v1/sessions/factory-a/attach",
                now,
            )
        }),
        tokio::task::spawn_blocking(move || {
            second.consume_ws_ticket(
                &raw_two,
                "https://controller.example",
                "factory-a",
                "/v1/sessions/factory-a/attach",
                now,
            )
        })
    );
    assert_eq!(
        usize::from(one.unwrap().is_ok()) + usize::from(two.unwrap().is_ok()),
        1
    );

    let before = std::fs::read(temp.path().join("hub/auth.json")).unwrap();
    let before_restart = auth.issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now).unwrap();
    let restarted = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    assert!(restarted.consume_ws_ticket(&before_restart.ticket, "https://controller.example", "factory-a", "/v1/sessions/factory-a/attach", now).is_err());
    assert_eq!(std::fs::read(temp.path().join("hub/auth.json")).unwrap(), before);

    let expired = auth
        .issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now)
        .unwrap();
    assert!(
        auth.consume_ws_ticket(
            &expired.ticket,
            "https://controller.example",
            "factory-a",
            "/v1/sessions/factory-a/attach",
            now + Duration::minutes(6),
        )
        .is_err()
    );
}

/// Large legacy ticket collections must be removed without losing durable identities.
#[test]
fn hub_auth_startup_compacts_legacy_tickets_and_keeps_devices() {
    use chrono::{Duration, Utc};
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let now = Utc::now();
    let (_, context) = paired_context(&auth, now, Scope::default_read_only());
    let path = root.join("auth.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let devices = legacy["devices"].clone();
    let pairings = legacy["pairings"].clone();
    let ticket = serde_json::json!({
        "ticket_hash": "redacted-ticket", "context": context, "session": "fixture",
        "endpoint": "/v1/sessions/fixture/attach", "issued_at": now - Duration::days(30),
        "expires_at": now - Duration::days(29), "consumed_at": now - Duration::days(30)
    });
    legacy["tickets"] = serde_json::Value::Array(vec![ticket; 10_977]);
    std::fs::write(&path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    drop(auth);
    let reopened = AuthStore::open(&root, "machine-test").unwrap();
    let compact = std::fs::read(&path).unwrap();
    assert!(compact.len() < 200_000, "startup left {} bytes of legacy tickets", compact.len());
    let compact: serde_json::Value = serde_json::from_slice(&compact).unwrap();
    assert_eq!(compact["devices"], devices);
    assert_eq!(compact["pairings"], pairings);
    // pin: older CLI versions require these legacy array keys to exist.
    assert_eq!(compact["tickets"], serde_json::json!([]));
    assert_eq!(compact["dpop_jtis"], serde_json::json!([]));
    let before = std::fs::read(&path).unwrap();
    let ticket = reopened.issue_ws_ticket(&context, "fixture", "/attach", now).unwrap();
    reopened.consume_ws_ticket(&ticket.ticket, "https://controller.example", "fixture", "/attach", now).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before, "ephemeral ticket traffic must not rewrite durable state");
}

#[test]
fn h2_scope_05_missing_device_context_is_fail_closed() {
    use chrono::Utc;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let context = AuthContext::test_fixture(
        "missing-device",
        "https://controller.example",
        Scope::default_read_only(),
    );
    assert!(
        auth.issue_ws_ticket(
            &context,
            "factory-a",
            "/v1/sessions/factory-a/attach",
            Utc::now(),
        )
        .is_err()
    );
}

#[test]
fn h2_audit_06_independent_process_writers_append_complete_records() {
    use chrono::Utc;
    use std::sync::Barrier;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let first = AuthStore::open(&state_dir, "machine-test").unwrap();
    let second = AuthStore::open(&state_dir, "machine-test").unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let write = |store: AuthStore, barrier: Arc<Barrier>, action: &'static str| {
        std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..64 {
                store
                    .audit(None, "allowed", action, None, None, Utc::now())
                    .unwrap();
            }
        })
    };
    let one = write(first, barrier.clone(), "first-writer");
    let two = write(second, barrier, "second-writer");
    one.join().unwrap();
    two.join().unwrap();

    let audit = std::fs::read_to_string(state_dir.join("audit.jsonl")).unwrap();
    let records = audit
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 128);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["action"] == "first-writer")
            .count(),
        64
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record["action"] == "second-writer")
            .count(),
        64
    );
}

#[test]
fn hub_audit_group_commit_rotates_and_bounds_retention() {
    use chrono::Utc;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    for _ in 0..64 {
        auth.audit(None, "allowed", "batch", None, None, Utc::now()).unwrap();
    }
    assert!(auth.audit_sync_count() < 64, "audit rows must share durability commits");
    let log = root.join(crate::hub::AUDIT_LOG_FILE);
    for _ in 0..4 {
        // A sparse file stands in for the measured 290 MB legacy log. Rotation
        // must use metadata and rename; it must not read that history.
        std::fs::OpenOptions::new().write(true).open(&log).unwrap().set_len(8 * 1024 * 1024).unwrap();
        auth.audit(None, "allowed", "after-rotation", None, None, Utc::now()).unwrap();
        let row: serde_json::Value = serde_json::from_slice(&std::fs::read(&log).unwrap()).unwrap();
        assert_eq!(row["action"], "after-rotation");
    }
    assert!(root.join("audit.jsonl.3").is_file());
    assert!(!root.join("audit.jsonl.4").exists());
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(root.join("audit.jsonl.3")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn h2_scope_05_each_mutation_has_an_exact_scope_and_legacy_interrupt_is_forbidden() {
    use crate::hub::factory_wire::MessageAttribution;

    let input = ClientMessage::Input {
        pane_id: "worker-1".into(),
        data: b"x".to_vec(),
    };
    let targeted = ClientMessage::InterruptPane {
        pane_id: "worker-1".into(),
    };
    let semantic = ClientMessage::SendMessage {
        target: "worker-1".into(),
        text: "status?".into(),
        summary: None,
        urgent: false,
        client_ref: None,
        in_reply_to: None,
        attribution: MessageAttribution {
            device_id: None,
            credential_id: None,
            device_label: None,
            operator_label: None,
            controller_origin: None,
            request_id: None,
            scopes: Vec::new(),
            operator_verified: false,
        },
    };
    let resize = ClientMessage::ResizePane {
        pane_id: "worker-1".into(),
        cols: 80,
        rows: 24,
    };
    let keyframe = ClientMessage::RequestPaneKeyframe {
        pane_id: "worker-1".into(),
    };
    let scrollback = ClientMessage::ScrollbackRequest {
        pane_id: "worker-1".into(),
        generation: 42,
        start_row: 0,
        count: 200,
    };
    let history = ClientMessage::ConversationHistoryRequest {
        request_id: "history-1".into(),
        before: None,
        limit: 50,
        device_id: "phone-7".into(),
    };

    assert_eq!(required_scope(&input), Some(Scope::PaneInput));
    // cas-f285: Commander never sizes a pane, so the hub exposes no resize.
    assert_eq!(required_scope(&resize), None);
    assert_eq!(required_scope(&keyframe), Some(Scope::PaneRead));
    assert_eq!(required_scope(&scrollback), Some(Scope::PaneRead));
    assert_eq!(required_scope(&history), Some(Scope::PaneRead));
    let notice_receipt = ClientMessage::OperatorNoticePersisted { notification_id: 76, device_id: "phone".into() };
    assert_eq!(required_scope(&notice_receipt), Some(Scope::PaneRead));
    assert!(crate::hub::server::is_pane_read_message(&notice_receipt));
    assert!(crate::hub::server::is_pane_read_message(&keyframe));
    assert!(crate::hub::server::is_pane_read_message(&scrollback));
    assert!(crate::hub::server::is_pane_read_message(&history));
    assert!(
        !crate::hub::server::is_pane_read_message(&resize),
        "ResizePane is not a pane read; no viewer may set pane geometry"
    );
    assert!(
        !crate::hub::server::is_pane_read_message(&input),
        "input remains a leased mutation"
    );
    assert!(
        !crate::hub::server::is_pane_read_message(&semantic),
        "SendMessage is a semantic mutation, not a pane read"
    );
    assert_eq!(required_scope(&targeted), Some(Scope::PaneInterrupt));
    assert_eq!(required_scope(&semantic), Some(Scope::MessageSend));
    assert_eq!(required_scope(&ClientMessage::Interrupt), None);
}

#[test]
fn h4_lease_04_two_devices_observe_one_controller_expiry_release_and_admin_takeover() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let scopes: std::collections::BTreeSet<Scope> = [
        Scope::MachineRead,
        Scope::SessionRead,
        Scope::PaneRead,
        Scope::PaneInput,
        Scope::HubAdmin,
    ]
    .into_iter()
    .collect();
    let pair = |label: &str| {
        let invitation = auth
            .mint_pairing("https://controller.example", scopes.clone(), now)
            .unwrap();
        let mut exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            scopes.clone(),
        );
        exchange.device_label = label.into();
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        AuthContext {
            device_id: credential.device_id,
            credential_id: credential.credential_id,
            device_label: label.into(),
            operator_label: "test operator".into(),
            controller_origin: "https://controller.example".into(),
            scopes: scopes.clone(),
            request_id: format!("request-{label}"), preview: false,
        }
    };
    let phone = pair("phone");
    let laptop = pair("laptop");

    auth.acquire_lease(&phone, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .held_by_me
    );
    let observed = auth.lease_status(&laptop, "factory-a", now).unwrap();
    assert_eq!(observed.controller_label.as_deref(), Some("phone"));
    assert!(!observed.held_by_me);
    assert!(auth.acquire_lease(&laptop, "factory-a", now).is_err());

    auth.acquire_or_force_lease(&laptop, "factory-a", now, true)
        .unwrap();
    assert_eq!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .controller_label
            .as_deref(),
        Some("laptop")
    );
    // The phone left with a stale held-by-me cache after the laptop took
    // control. Departure cleanup must not revoke its pairing or the laptop.
    auth.release_lease(&phone, "factory-a", now).unwrap();
    assert!(auth.lease_status(&laptop, "factory-a", now).unwrap().held_by_me);
    auth.release_lease(&laptop, "factory-a", now).unwrap();
    // Repeated cleanup after the owner already left is equally harmless.
    auth.release_lease(&laptop, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .controller_device_id
            .is_none()
    );

    auth.acquire_lease(&phone, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&laptop, "factory-a", now + Duration::seconds(31))
            .unwrap()
            .controller_device_id
            .is_none(),
        "expired leases stop enabling every viewer"
    );
    let cli = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    cli.revoke_device(&phone.device_id, now).unwrap();
    assert!(auth.acquire_lease(&laptop, "factory-a", now).is_ok(),
        "a CLI revocation immediately releases the cached controller lease");

}

#[test]
fn h2_perm_01_rejects_loose_or_symlinked_machine_auth_state() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = private_tempdir();
        let loose = temp.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(AuthStore::open(&loose, "machine-test").is_err());

        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = temp.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(AuthStore::open(&link, "machine-test").is_err());
    }
}

#[test]
fn h2_dpop_03_proof_is_key_method_uri_ath_time_and_replay_bound() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let authorization = format!("DPoP {}", credential.credential);
    let persisted = std::fs::read(temp.path().join("hub/auth.json")).unwrap();
    let proof = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-1",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &proof,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_ok()
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &proof,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_err(),
        "a DPoP jti is accepted once"
    );
    assert_eq!(std::fs::read(temp.path().join("hub/auth.json")).unwrap(), persisted,
        "ordinary DPoP traffic must not rewrite durable identities");
    // cas-3b22: the old skew window accepts this proof before a restart.
    // Delay the assertion so the red run also exercises the replay itself.
    let future = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now + chrono::Duration::seconds(60), "future");
    let before_restart = auth.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now);
    // A pre-boot proof with an unused jti must also be refused: after restart
    // the previous process's in-memory replay set no longer exists.
    let pre_boot = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now, "pre-boot-unused");
    let restarted = AuthStore::open_at(temp.path().join("hub"), "machine-test", now + chrono::Duration::seconds(1)).unwrap();
    let refused = restarted.authenticate_dpop(&authorization, &pre_boot, "https://controller.example", "GET", "/v1/sessions", now + chrono::Duration::seconds(2)).unwrap_err();
    assert!(matches!(refused.downcast_ref::<crate::hub::AuthRefusal>(), Some(crate::hub::AuthRefusal::StaleProof { .. })));

    // Replaying the formerly accepted +60s proof after restarting must fail
    // even though its iat clears the boot cutoff and its jti was forgotten.
    let refused = restarted.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now + chrono::Duration::seconds(2)).unwrap_err();
    assert_eq!(refused.downcast_ref::<crate::hub::AuthRefusal>(), Some(&crate::hub::AuthRefusal::StaleProof { skew_secs: 58 }));
    assert_eq!(before_restart.unwrap_err().downcast_ref::<crate::hub::AuthRefusal>(), Some(&crate::hub::AuthRefusal::StaleProof { skew_secs: 60 }));
    // Even one second ahead is a retryable stale proof, rather than a
    // credential failure or an entry in the volatile replay set.
    let future = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now + chrono::Duration::seconds(1), "slightly-fast");
    let refused = auth.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now).unwrap_err();
    let refusal = refused.downcast_ref::<crate::hub::AuthRefusal>().unwrap();
    assert_eq!(*refusal, crate::hub::AuthRefusal::StaleProof { skew_secs: 1 });
    assert!(refusal.retryable());

    let wrong_method = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-2",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &wrong_method,
            "https://controller.example",
            "POST",
            "/v1/sessions",
            now,
        )
        .is_err()
    );

    let mut revoked = auth.subscribe_revocations();
    auth.revoke_device(&credential.device_id, now).unwrap();
    assert_eq!(revoked.try_recv().unwrap(), credential.device_id);
    let after_revoke = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-3",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &after_revoke,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_err(),
        "revocation takes effect on the next request"
    );

    let audit = std::fs::read_to_string(temp.path().join("hub/audit.jsonl")).unwrap();
    assert!(audit.contains("dpop_replay") && audit.contains("device_revoke"));
    assert!(!audit.contains(&credential.credential));
}

#[test]
fn h2_self_grant_launch_requires_full_control_is_idempotent_and_audited() {
    use chrono::Utc;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let now = Utc::now();
    let full = [
        Scope::MachineRead,
        Scope::SessionRead,
        Scope::PaneRead,
        Scope::PaneInput,
        Scope::MessageSend,
        Scope::PaneInterrupt,
    ]
    .into_iter()
    .collect();
    let (credential, context) = paired_context(&auth, now, full);
    let before = std::fs::read_to_string(root.join(AUDIT_LOG_FILE)).unwrap();
    let scopes = auth.grant_own_session_launch(&context, now).unwrap();
    assert!(scopes.contains(&Scope::SessionLaunch));
    assert!(!scopes.contains(&Scope::FactoryManage));
    assert!(!scopes.contains(&Scope::HubAdmin));
    assert_eq!(
        auth.list_devices()
            .unwrap()
            .iter()
            .find(|device| device.device_id == credential.device_id)
            .unwrap()
            .scopes,
        scopes
    );
    assert_eq!(
        auth.grant_own_session_launch(&context, now).unwrap(),
        scopes
    );
    let audit = std::fs::read_to_string(root.join(AUDIT_LOG_FILE)).unwrap();
    assert_eq!(audit.matches("self_grant_session_launch").count(), 1);
    assert_eq!(audit.lines().count(), before.lines().count() + 1);
    assert!(audit.contains("https://controller.example"));
    let (_read_credential, read_context) = paired_context(&auth, now, Scope::default_read_only());
    let audit_path = root.join(AUDIT_LOG_FILE);
    let audit_before_refusal = std::fs::read_to_string(&audit_path).unwrap();
    assert!(auth.grant_own_session_launch(&read_context, now).is_err());
    assert_eq!(std::fs::read_to_string(&audit_path).unwrap(), audit_before_refusal);
    assert!(
        !auth
            .list_devices()
            .unwrap()
            .iter()
            .find(|device| device.device_id == read_context.device_id)
            .unwrap()
            .scopes
            .contains(&Scope::SessionLaunch)
    );
}

/// cas-0140: an audit row that cannot be written refuses its request, and the
/// hub records why: in memory, in audit-health.json, and so in `cas hub
/// status` and doctor. The record outlives a restart and the next written row
/// clears it. A quiet but healthy log is not reported as a failure.
#[cfg(unix)]
#[test]
fn cas_0140_audit_writer_failure_is_visible_and_clears_after_restart() {
    use chrono::Utc;
    use std::os::unix::fs::PermissionsExt;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let log = state_dir.join(crate::hub::AUDIT_LOG_FILE);
    let health = state_dir.join(crate::hub::AUDIT_HEALTH_FILE);
    let store = AuthStore::open(&state_dir, "machine-test").unwrap();
    store.audit(None, "allowed", "before-failure", None, None, Utc::now()).unwrap();
    let report = crate::hub::audit_writer_report(&state_dir, Utc::now());
    assert_eq!(report.status, "ok");
    assert!(report.last_row_at.is_some());
    assert!(!health.exists());

    // The log stops being a private regular file: every write now fails.
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.audit(None, "allowed", "during-failure", None, None, Utc::now()).is_err());
    assert!(store.audit(None, "denied", "dpop_auth", None, None, Utc::now()).is_err());
    let recorded = store.audit_health().expect("the failure is recorded in memory");
    assert_eq!(recorded.failures, 2);
    assert_eq!(recorded.last_action, "dpop_auth");
    assert_eq!(crate::hub::read_audit_health(&state_dir).unwrap(), Some(recorded.clone()));
    let report = crate::hub::audit_writer_report(&state_dir, Utc::now());
    assert!(report.is_failure());

    // A restarted hub still reports it until a row lands.
    drop(store);
    let restarted = AuthStore::open(&state_dir, "machine-test").unwrap();
    assert_eq!(restarted.audit_health(), Some(recorded));
    assert!(crate::hub::audit_writer_report(&state_dir, Utc::now()).is_failure());

    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600)).unwrap();
    restarted.audit(None, "allowed", "after-restart", None, None, Utc::now()).unwrap();
    assert_eq!(restarted.audit_health(), None);
    assert!(!health.exists(), "the first written row clears the failure record");
    assert_eq!(crate::hub::audit_writer_report(&state_dir, Utc::now()).status, "ok");
    let actions = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["action"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(actions, ["before-failure", "after-restart"]);
}

/// cas-d636: the soundwave denials (2026-09-26 22:58:05Z) were proofs signed
/// before the phone slept and sent when it woke, 266 s later. A stale proof is
/// now refused as `stale_proof` (retryable, with the skew in its audit row),
/// and a fresh proof from the same pairing recovers at once. Only a
/// definitive refusal (revoked) reads as one.
#[test]
fn cas_d636_a_stale_proof_is_a_retryable_refusal_and_a_fresh_proof_recovers() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing("https://controller.example", Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let authorization = format!("DPoP {}", credential.credential);
    let authenticate = |proof: &str| {
        auth.authenticate_dpop(&authorization, proof, "https://controller.example", "GET", "/v1/machine", now)
    };
    let refused = |proof: &str| *authenticate(proof).unwrap_err().downcast_ref::<AuthRefusal>().expect("a typed refusal");

    let asleep = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now - Duration::seconds(266), "slept");
    let stale = refused(&asleep);
    assert_eq!(stale, AuthRefusal::StaleProof { skew_secs: -266 });
    assert!(stale.retryable());
    assert_eq!(stale.code(), "stale_proof");
    assert_eq!(stale.dpop_error(), "invalid_dpop_proof");

    let fresh = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now, "woke");
    authenticate(&fresh).expect("a fresh proof from the same pairing recovers");
    assert_eq!(refused(&fresh), AuthRefusal::ProofReplay);
    let wrong_target = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now, "target");
    assert_eq!(refused(&wrong_target), AuthRefusal::InvalidProof);
    let other_key = SigningKey::random(&mut OsRng);
    let foreign = sign_dpop(&other_key, &credential.credential, "GET", "/v1/machine", now, "foreign");
    assert_eq!(refused(&foreign), AuthRefusal::KeyMismatch);
    assert!(!AuthRefusal::KeyMismatch.retryable());

    auth.revoke_device(&credential.device_id, now).unwrap();
    let after_revoke = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now, "revoked");
    let revoked = refused(&after_revoke);
    assert_eq!(revoked, AuthRefusal::Revoked);
    assert_eq!(revoked.dpop_error(), "invalid_token");
    assert!(!revoked.retryable());
    let unknown = auth
        .authenticate_dpop("DPoP not-a-credential", &after_revoke, "https://controller.example", "GET", "/v1/machine", now)
        .unwrap_err();
    assert_eq!(unknown.downcast_ref::<AuthRefusal>(), Some(&AuthRefusal::UnknownCredential));

    // Every denial names its reason in the audit log; the stale one its skew.
    let rows = std::fs::read_to_string(temp.path().join("hub/audit.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["outcome"] == "denied")
        .map(|row| (row["action"].as_str().unwrap().to_owned(), row["reason"].as_str().unwrap().to_owned(), row["detail"].as_str().map(str::to_owned)))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("dpop_auth".to_owned(), "stale_proof".to_owned(), Some("proof iat 266s behind the hub clock".to_owned())),
            ("dpop_replay".to_owned(), "proof_replay".to_owned(), None),
            ("dpop_auth".to_owned(), "invalid_proof".to_owned(), None),
            ("dpop_auth".to_owned(), "key_mismatch".to_owned(), None),
            ("dpop_auth".to_owned(), "revoked".to_owned(), None),
        ]
    );
}
