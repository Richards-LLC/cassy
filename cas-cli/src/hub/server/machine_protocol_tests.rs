use super::*;
use crate::hub::proxy_frame;

#[test]
fn proto_2_binary_output_keeps_terminal_bytes_raw_after_the_route_header() {
    let payload = vec![0, 255, 0x1b, b'[', b'H', b'o', b'k'];
    let encoded = machine_binary_frame(
        "factory-a",
        &proxy_frame(DaemonMessage::Output {
            pane_id: "supervisor".into(),
            data: payload.clone(),
        }),
    )
    .unwrap()
    .unwrap();

    assert_eq!(&encoded[..4], MACHINE_PROTOCOL_MAGIC);
    assert_eq!(encoded[4], 1);
    assert_eq!(u16::from_be_bytes([encoded[5], encoded[6]]), 9);
    assert_eq!(u16::from_be_bytes([encoded[7], encoded[8]]), 10);
    assert_eq!(&encoded[9..18], b"factory-a");
    assert_eq!(&encoded[18..28], b"supervisor");
    assert_eq!(&encoded[28..], payload);
    assert!(!encoded.windows(6).any(|window| window == b"Output"));
}

#[test]
fn non_pty_machine_messages_remain_on_the_json_channel() {
    let frame = proxy_frame(DaemonMessage::Pong);
    assert!(machine_binary_frame("factory-a", &frame).unwrap().is_none());
}

#[test]
fn legacy_forbidden_refusal_round_trips_client_ref_and_preserves_legacy_shape() {
    assert_eq!(
        legacy_forbidden_error(Some("send-42")),
        serde_json::json!({"error": "forbidden", "client_ref": "send-42"})
    );
    assert_eq!(
        legacy_forbidden_error(None),
        serde_json::json!({"error": "forbidden"})
    );
}

#[test]
fn multiplex_forbidden_refusal_round_trips_client_ref_and_preserves_legacy_shape() {
    assert_eq!(
        multiplex_forbidden_error("factory-a", Some("send-42")),
        serde_json::json!({
            "channel": "pty:factory-a",
            "error": {"code": "forbidden", "client_ref": "send-42"},
        })
    );
    assert_eq!(
        multiplex_forbidden_error("factory-a", None),
        serde_json::json!({
            "channel": "pty:factory-a",
            "error": {"code": "forbidden"},
        })
    );
}

/// cas-a0e2: a missing daemon upstream is answered with the retryable
/// `upstream_unavailable` code on both channels, carrying the client_ref;
/// any other failure keeps the `forbidden` refusal byte for byte.
#[test]
fn upstream_unavailable_is_a_distinct_retryable_code_cas_a0e2() {
    let unavailable = anyhow::Error::new(crate::hub::connector::UpstreamUnavailable {
        reason: "session upstream closed",
    });
    assert_eq!(
        legacy_send_error(&unavailable, Some("send-42")),
        serde_json::json!({
            "error": "upstream_unavailable",
            "retryable": true,
            "message": UPSTREAM_UNAVAILABLE_MESSAGE,
            "client_ref": "send-42",
        })
    );
    assert_eq!(
        multiplex_send_error(&unavailable, "factory-a", Some("send-42")),
        serde_json::json!({
            "channel": "pty:factory-a",
            "error": {
                "code": "upstream_unavailable",
                "retryable": true,
                "message": UPSTREAM_UNAVAILABLE_MESSAGE,
                "client_ref": "send-42",
            },
        })
    );
    // The browser's refusal rules must not read it as a control problem.
    for word in [
        "forbidden",
        "control",
        "lease",
        "denied",
        "permission",
        "observ",
    ] {
        assert!(
            !UPSTREAM_UNAVAILABLE_MESSAGE
                .to_ascii_lowercase()
                .contains(word),
            "{word}"
        );
    }

    let refused = anyhow::anyhow!("authorization refused");
    assert_eq!(
        legacy_send_error(&refused, Some("send-42")),
        legacy_forbidden_error(Some("send-42"))
    );
    assert_eq!(
        multiplex_send_error(&refused, "factory-a", None),
        multiplex_forbidden_error("factory-a", None)
    );
}

#[test]
fn message_queued_reaches_only_the_socket_that_submitted_its_ref() {
    let mut pending = PendingRefs::from([(("factory-a".to_owned(), "send-42".to_owned()), PendingRefKind::Send)]);
    let queued = serde_json::to_vec(&DaemonMessage::MessageQueued {
        client_ref: Some("send-42".to_owned()),
        notification_id: 812,
        target: "patient-pelican-9".to_owned(),
        stamped: true,
        device_label: None,
        operator_label: None,
    })
    .unwrap();
    assert!(admit_correlated_daemon_frame(
        &mut pending,
        "factory-a",
        &None,
        &queued
    ));
    assert!(
        pending.is_empty(),
        "receipt is single-delivery to its submitter"
    );
    assert!(!admit_correlated_daemon_frame(
        &mut pending,
        "factory-a",
        &None,
        &queued
    ));

    let error = serde_json::to_vec(&DaemonMessage::Error {
        message: "enqueue failed".to_owned(),
        client_ref: Some("send-99".to_owned()),
    })
    .unwrap();
    pending.insert(("factory-a".to_owned(), "send-99".to_owned()), PendingRefKind::Send);
    assert!(admit_correlated_daemon_frame(
        &mut pending,
        "factory-a",
        &None,
        &error
    ));
}

#[test]
fn live_operator_send_reaches_only_other_authenticated_viewers() {
    let temp = crate::test_paths::private_hub_tempdir();
    let store = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let scopes: std::collections::BTreeSet<Scope> = [Scope::PaneRead].into_iter().collect();
    let sender = AuthContext::test_fixture("phone", "https://controller.example", scopes.clone());
    let viewer = AuthContext::test_fixture("desktop", "https://controller.example", scopes);
    let frame = serde_json::to_vec(&DaemonMessage::OperatorMessage(
        crate::hub::factory_wire::ConversationHistoryMessage {
            notification_id: 41,
            client_ref: None,
            target: "supervisor".into(),
            text: "Question".into(),
            state: "sending".into(),
            pane_hold: None,
            stamped: true,
            reply_to: None,
            device_id: "phone".into(),
            operator_label: Some("Pixel 10".into()),
            session: "factory-a".into(),
            at: "2026-09-29T16:00:00Z".into(),
        },
    )).unwrap();
    assert!(!operator_message_allowed(&None, &frame));
    assert!(!operator_message_allowed(&Some((store.clone(), sender.clone())), &frame));
    assert!(operator_message_allowed(&Some((store.clone(), viewer)), &frame));
    let mut delivered: serde_json::Value = serde_json::from_slice(&frame).unwrap();
    delivered["OperatorMessage"]["state"] = serde_json::json!("delivered");
    let delivered = serde_json::to_vec(&delivered).unwrap();
    assert!(operator_message_allowed(&Some((store.clone(), sender.clone())), &delivered));
    // cas-062b: the sender also learns its turn is held behind its pane draft.
    let mut held: serde_json::Value = serde_json::from_slice(&frame).unwrap();
    held["OperatorMessage"]["pane_hold"] = serde_json::json!("Held: your pane draft is unsent");
    assert!(operator_message_allowed(&Some((store.clone(), sender)), &serde_json::to_vec(&held).unwrap()));
    let no_read = AuthContext::test_fixture("phone", "https://controller.example", Default::default());
    assert!(!operator_message_allowed(&Some((store, no_read)), &delivered));

}
