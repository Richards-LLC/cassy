use super::*;
use crate::hub::{AuthContext, AuthStore, DaemonConnector, MachineEventBus, Scope};
use crate::hub::factory_wire::{ClientMessage, DaemonMessage, MessageAttribution};
use futures_util::StreamExt;
use crate::hub::PairingExchange;
use crate::hub::SessionMultiplexer;

#[tokio::test]
async fn pane_read_stream_keeps_first_authorization_without_per_frame_audit_cas_89fa() {
    let temp = crate::test_paths::private_hub_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "audit-machine").unwrap();
    let now = chrono::Utc::now();
    let scopes = [Scope::PaneRead, Scope::PaneInput].into_iter().collect();
    let invite = auth.mint_pairing("https://controller.example", scopes, now).unwrap();
    let credential = auth.exchange_pairing(PairingExchange::test_fixture(
        invite.token, "audit-machine", "https://controller.example", invite.scopes.clone(),
    ), now).unwrap();
    let mut context = AuthContext::test_fixture(&credential.device_id, "https://controller.example", invite.scopes);
    context.credential_id = credential.credential_id;
    context.request_id = "read-stream-request".into();
    let session = "audit-stream-89fa";
    auth.acquire_lease(&context, session, now).unwrap();
    let trusted = Some((auth, context));
    let mut read_audit = ReadAudit::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (ready, connected) = tokio::sync::oneshot::channel();
    let (observed, delivered) = tokio::sync::oneshot::channel();
    let upstream = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ready.send(()).unwrap();
        for _ in 0..102 {
            let message = socket.next().await.unwrap().unwrap();
            serde_json::from_slice::<ClientMessage>(&message.into_data()).unwrap();
        }
        observed.send(()).unwrap();
        futures_util::future::pending::<()>().await;
    });
    let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
    let _viewer = connector.attach(session, port, std::iter::empty::<String>(), None).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), connected).await.unwrap().unwrap();
    let bytes = serde_json::to_vec(&ClientMessage::RequestPaneKeyframe { pane_id: "supervisor".into() }).unwrap();
    for _ in 0..100 {
        handle_client_message(&connector, session, &trusted, &bytes, &mut read_audit).await.unwrap();
    }
    let input = serde_json::to_vec(&ClientMessage::Input { pane_id: "supervisor".into(), data: b"x".to_vec() }).unwrap();
    for _ in 0..2 {
        handle_client_message(&connector, session, &trusted, &input, &mut read_audit).await.unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), delivered).await.unwrap().unwrap();
    drop(read_audit);
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(root.join("audit.jsonl")).unwrap()
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(rows.iter().filter(|row| row["action"] == "websocket_read").count(), 1);
    let mutations: Vec<_> = rows.iter().filter(|row| row["action"] == "websocket_mutation").collect();
    assert_eq!(mutations.len(), 2);
    assert!(mutations.iter().all(|row| row["request_id"] == "read-stream-request"));
    let summaries: Vec<_> = rows.iter().filter(|row| row["action"] == "websocket_read_summary").collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0]["request_id"], "read-stream-request");
    assert_eq!(summaries[0]["target_session"], session);
    let totals: serde_json::Value = serde_json::from_str(summaries[0]["detail"].as_str().unwrap()).unwrap();
    assert_eq!(totals["frames"], 100);
    assert_eq!(totals["bytes"], bytes.len() * 100);
    upstream.abort();
}

#[tokio::test]
async fn send_refusal_preserves_pairing_scope_and_lease_causes_cas_5e60() {
    for (cause, scopes, expected_code, required_scope) in [
        ("revoked", vec![Scope::MessageSend], "pairing_required", None),
        ("message-scope", vec![Scope::PaneRead], "message_send_required", Some("message:send")),
        ("lease", vec![Scope::PaneInput], "forbidden", None),
    ] {
        let temp = crate::test_paths::private_hub_tempdir();
        let auth = AuthStore::open(temp.path().join("hub"), "refusal-machine").unwrap();
        let now = chrono::Utc::now();
        let scopes = scopes.into_iter().collect();
        let invitation = auth.mint_pairing("https://controller.example", scopes, now).unwrap();
        let credential = auth.exchange_pairing(PairingExchange::test_fixture(
            invitation.token, "refusal-machine", "https://controller.example", invitation.scopes.clone(),
        ), now).unwrap();
        let context = AuthContext {
            device_id: credential.device_id, credential_id: credential.credential_id,
            device_label: "phone".into(), operator_label: "Operator".into(),
            controller_origin: "https://controller.example".into(), scopes: invitation.scopes,
            request_id: "refusal-request".into(), preview: false,
        };
        let frame = if cause == "lease" {
            serde_json::json!({"SupervisorCommand": {"command": "compact", "confirmed": false, "client_ref": "refused-send"}})
        } else {
            serde_json::json!({"SendMessage": {"target": "supervisor", "text": "Keep this message", "summary": "Test", "urgent": false, "client_ref": "refused-send", "attribution": MessageAttribution::default()}})
        };
        if cause == "revoked" {
            auth.revoke_device(&context.device_id, now).unwrap();
        }
        let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
        let failure = handle_client_message(&connector, "factory-a", &Some((auth, context)), &serde_json::to_vec(&frame).unwrap(), &mut ReadAudit::default())
            .await.expect_err("refusal must happen before the daemon boundary");
        assert!(!is_upstream_unavailable(&failure), "{cause}: {failure:#}");
        let legacy = legacy_send_error(&failure, Some("refused-send"));
        let multiplex = multiplex_send_error(&failure, "factory-a", Some("refused-send"));
        // pin: both socket protocols must preserve the refused operation's identity and actionable cause.
        assert_eq!(legacy["error"], expected_code, "{cause}: {failure:#}");
        assert_eq!(multiplex["error"]["code"], legacy["error"], "{cause}");
        assert_eq!(legacy["client_ref"], frame[if cause == "lease" { "SupervisorCommand" } else { "SendMessage" }]["client_ref"]);
        assert_eq!(multiplex["error"]["client_ref"], legacy["client_ref"]);
        assert_eq!(legacy["required_scope"].as_str(), required_scope, "{cause}");
        if cause != "lease" {
            assert!(legacy["message"].as_str().unwrap().contains("Pair this device again"), "{cause}");
            assert_eq!(multiplex["error"]["message"], legacy["message"]);
        }
    }
}

#[tokio::test]
async fn supervisor_commands_require_control_confirmation_and_private_audited_receipts() {
    use crate::hub::factory_wire::{SupervisorCommand, SupervisorCommandPhase, SupervisorCommandReceipt};
    let temp = crate::test_paths::private_hub_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "command-machine").unwrap();
    let now = chrono::Utc::now();
    let scopes: std::collections::BTreeSet<Scope> = [Scope::PaneInput, Scope::PaneRead].into_iter().collect();
    let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), now).unwrap();
    let credential = auth.exchange_pairing(PairingExchange::test_fixture(invitation.token, "command-machine", "https://controller.example", scopes.clone()), now).unwrap();
    let context = AuthContext {
        device_id: credential.device_id, credential_id: credential.credential_id,
        device_label: "phone".into(), operator_label: "Operator".into(),
        controller_origin: "https://controller.example".into(), scopes, request_id: "command-request".into(), preview: false,
    };
    let trusted = Some((auth.clone(), context.clone()));
    let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
    let command = |name: &str, confirmed: bool| serde_json::to_vec(&serde_json::json!({
        "SupervisorCommand": {"command": name, "confirmed": confirmed, "client_ref": "cmd-test"}
    })).unwrap();
    let no_lease = handle_client_message(&connector, "command-session", &trusted, &command("compact", false), &mut ReadAudit::default()).await.unwrap_err();
    assert!(!is_upstream_unavailable(&no_lease), "a command without control reached the daemon boundary");
    let cancel = serde_json::to_vec(&serde_json::json!({"SupervisorCommandCancel":{"client_ref":"cmd-test"}})).unwrap();
    let no_lease = handle_client_message(&connector, "command-session", &trusted, &cancel, &mut ReadAudit::default()).await.unwrap_err();
    assert!(!is_upstream_unavailable(&no_lease));
    auth.acquire_lease(&context, "command-session", now).unwrap();
    let allowed_cancel = handle_client_message(&connector, "command-session", &trusted, &cancel, &mut ReadAudit::default()).await.unwrap_err();
    assert!(is_upstream_unavailable(&allowed_cancel));
    let unconfirmed = handle_client_message(&connector, "command-session", &trusted, &command("clear", false), &mut ReadAudit::default()).await.unwrap_err();
    assert!(unconfirmed.to_string().contains("confirmation"));
    let arbitrary = handle_client_message(&connector, "command-session", &trusted, &command("/compact; whoami", true), &mut ReadAudit::default()).await.unwrap_err();
    assert!(!is_upstream_unavailable(&arbitrary));
    let allowed = handle_client_message(&connector, "command-session", &trusted, &command("compact", false), &mut ReadAudit::default()).await.unwrap_err();
    assert!(is_upstream_unavailable(&allowed), "allowlisted leased command did not reach the connector: {allowed:#}");

    let mut pending = PendingRefs::new();
    pending.insert(("command-session".into(), "cmd-test".into()), PendingRefKind::SupervisorCommand);
    let mut receipt = SupervisorCommandReceipt { device_id: "another-device".into(), client_ref: "cmd-test".into(), command: SupervisorCommand::Compact,
        phase: SupervisorCommandPhase::Observed, detail: "Native context reset observed".into(), output: String::new(), interactive: false, can_reload_now: false };
    let frame = |receipt| serde_json::to_vec(&DaemonMessage::SupervisorCommandReceipt { receipt }).unwrap();
    assert!(!admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &frame(receipt.clone())));
    receipt.device_id = context.device_id;
    let bytes = frame(receipt);
    assert!(admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &bytes));
    assert!(!admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &bytes));
    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(rows.iter().any(|row| row["action"] == "supervisor_command_invalid" && row["outcome"] == "denied"));
    // cas-7629: the refused unconfirmed Clear is denied, never left as a bare "requested".
    let clear: Vec<_> = rows.iter().filter(|row| row["action"] == "supervisor_command_clear").map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(clear, ["denied"], "{audit}");
    assert!(rows.iter().any(|row| row["action"] == "supervisor_command_receipt" && row["outcome"] == "observed"));
    pending.insert(("command-session".into(), "cmd-refused".into()), PendingRefKind::SupervisorCommand);
    let reason = "supervisor command failed: The supervisor is busy or its empty prompt is not confirmed.";
    let refusal = serde_json::to_vec(&DaemonMessage::Error { client_ref: Some("cmd-refused".into()), message: reason.into() }).unwrap();
    assert!(admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &refusal));
    assert!(!admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &refusal));
    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
    let kept: Vec<_> = audit.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["action"] == "supervisor_command_receipt" && row["outcome"] == "failed").collect();
    assert_eq!(kept.len(), 1, "{audit}");
    let detail: serde_json::Value = serde_json::from_str(kept[0]["detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail, serde_json::json!({"client_ref": "cmd-refused", "error": reason}), "{audit}");
}

/// cas-4039: a `!` line is typed into the supervisor's pane, so the hub
/// itself refuses an unpaired device, one without pane:input and one without
/// the lease, and no audit row ever carries the line.
#[tokio::test]
async fn a_shell_line_needs_pairing_pane_input_and_a_lease_and_stays_out_of_the_audit_cas_4039() {
    const LINE: &str = "cas hub pair --origin https://secret-4039.example";
    let temp = crate::test_paths::private_hub_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "shell-machine").unwrap();
    let now = chrono::Utc::now();
    let pair = |scopes: &[Scope]| {
        let scopes: std::collections::BTreeSet<Scope> = scopes.iter().copied().collect();
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), now).unwrap();
        let credential = auth.exchange_pairing(PairingExchange::test_fixture(
            invitation.token, "shell-machine", "https://controller.example", scopes.clone(),
        ), now).unwrap();
        AuthContext {
            device_id: credential.device_id, credential_id: credential.credential_id,
            device_label: "phone".into(), operator_label: "Operator".into(),
            controller_origin: "https://controller.example".into(), scopes, request_id: "shell-request".into(), preview: false,
        }
    };
    let reader = pair(&[Scope::MessageSend, Scope::PaneRead]);
    let writer = pair(&[Scope::PaneInput, Scope::PaneRead]);
    let frame = serde_json::to_vec(&serde_json::json!({"SupervisorCommand": {"command": "shell", "input": LINE, "client_ref": "cmd-shell"}})).unwrap();
    let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
    for (cause, device) in [("unpaired", None), ("no pane:input", Some(reader)), ("no lease", Some(writer.clone()))] {
        let trusted = device.map(|context| (auth.clone(), context));
        let failure = handle_client_message(&connector, "shell-session", &trusted, &frame, &mut ReadAudit::default())
            .await.expect_err("a refused device must not send a shell line");
        assert!(!is_upstream_unavailable(&failure), "{cause} reached the daemon boundary: {failure:#}");
    }
    auth.acquire_lease(&writer, "shell-session", now).unwrap();
    let allowed = handle_client_message(&connector, "shell-session", &Some((auth.clone(), writer)), &frame, &mut ReadAudit::default())
        .await.unwrap_err();
    assert!(is_upstream_unavailable(&allowed), "a leased pane:input device did not reach the connector: {allowed:#}");
    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
    assert!(audit.contains("supervisor_command_shell"), "{audit}");
    assert!(!audit.contains("secret-4039") && !audit.contains("hub pair"), "the line reached the audit log: {audit}");
}

/// Semantic sends need message:send alone, even without a pane lease.
/// They reach the upstream boundary; raw terminal input remains refused.
#[tokio::test]
async fn a_send_with_no_daemon_upstream_is_audited_and_retryable_cas_a0e2() {
    let temp = crate::test_paths::private_hub_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let now = chrono::Utc::now();
    let scopes: std::collections::BTreeSet<Scope> =
        [Scope::MessageSend, Scope::PaneRead].into_iter().collect();
    let invitation = auth
        .mint_pairing("https://controller.example", scopes.clone(), now)
        .unwrap();
    let exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        scopes.clone(),
    );
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let phone = AuthContext {
        device_id: credential.device_id,
        credential_id: credential.credential_id,
        device_label: "phone".into(),
        operator_label: "Daniel".into(),
        controller_origin: "https://controller.example".into(),
        scopes,
        request_id: "request-a0e2".into(), preview: false,
    };
    let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
    let frame = serde_json::json!({
        "SendMessage": {
            "client_ref": "send-a0e2",
            "target": "patient-pelican-9",
            "text": "Do the burn down",
            "summary": "Cassy Cloud message",
            "urgent": false,
            "attribution": {
                "device_id": null, "credential_id": null, "device_label": null,
                "operator_label": null, "controller_origin": null, "request_id": null
            }
        }
    });
    let bytes = serde_json::to_vec(&frame).unwrap();

    let failure = handle_client_message(
        &connector,
        "factory-a",
        &Some((auth.clone(), phone.clone())),
        &bytes,
     &mut ReadAudit::default())
    .await
    .expect_err("no daemon upstream can take the message");
    assert!(is_upstream_unavailable(&failure), "{failure:#}");
    assert_eq!(
        multiplex_send_error(&failure, "factory-a", Some("send-a0e2"))["error"]["code"],
        "upstream_unavailable"
    );

    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
    let row = audit
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| row["outcome"] == "unavailable")
        .unwrap_or_else(|| panic!("no unavailable audit row in:\n{audit}"));
    assert_eq!(row["action"], "websocket_mutation");
    assert_eq!(row["target_session"], "factory-a");
    assert_eq!(row["request_id"], "request-a0e2");

    // Giving this send-only device a lease must not grant raw pane input.
    auth.acquire_lease(&phone, "factory-a", now).unwrap();
    let input = serde_json::to_vec(&ClientMessage::Input {
        pane_id: "supervisor".into(),
        data: b"whoami\n".to_vec(),
    }).unwrap();
    let refused = handle_client_message(
        &connector,
        "factory-a",
        &Some((auth.clone(), phone)),
        &input,
     &mut ReadAudit::default())
    .await
    .expect_err("message:send and a lease do not grant pane:input");
    assert!(!is_upstream_unavailable(&refused));
    let legacy = legacy_send_error(&refused, Some("send-a0e2"));
    assert_eq!(legacy["error"], "forbidden");
    assert_eq!(legacy["required_scope"], "pane:input");
    assert!(legacy["message"].as_str().unwrap().contains("Pair this device again"));
    let multiplex = multiplex_send_error(&refused, "factory-a", Some("send-a0e2"));
    assert_eq!(multiplex["error"]["message"], legacy["message"]);
}
