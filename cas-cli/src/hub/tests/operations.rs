use super::*;

fn request_merge(op_id: &str, tip: &str) -> serde_json::Value {
    serde_json::json!({
        "op_id": op_id,
        "op": {"kind": "request_merge", "task_id": OPS_TASK},
        "expected": {"status": "awaiting_merge", "tip": tip},
    })
}

/// O1: the hub's "ask the supervisor to merge" reaches the supervisor as the
/// same queue row an MCP `coordination message` produces (target, text,
/// session, summary, priority, urgency), stamped with the device that asked,
/// with requested and outcome audit rows and a FleetChanged event.
#[tokio::test]
async fn operations_request_merge_reuses_message_send() {
    let fixture = ops_fixture(control_scopes());
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(request_merge("6f1c2d3e-0000-4000-8000-000000000001", OPS_TIP))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "request_merge", "{body}");
    assert_eq!(body["op_id"], "6f1c2d3e-0000-4000-8000-000000000001");

    let rows = fixture.queued();
    assert_eq!(rows.len(), 1, "exactly one supervisor message: {rows:?}");
    let hub = &rows[0];
    let expected_text = crate::ops::fleet::request_merge_text(
        OPS_TASK,
        "Ship the ops facade",
        Some("factory/swift-lark-3-cas-ops1"),
        Some(OPS_TIP),
    );
    assert!(hub.prompt.contains(OPS_TASK) && hub.prompt.contains(OPS_TIP), "{}", hub.prompt);
    assert_eq!(hub.prompt, expected_text);

    // Parity with the row an MCP coordination message to the supervisor makes.
    let mcp_id = crate::store::open_prompt_queue_store(&fixture.cas_dir)
        .unwrap()
        .enqueue_urgent_with_outcome(
            "supervisor",
            "supervisor",
            &expected_text,
            Some(OPS_SESSION),
            hub.summary.as_deref(),
            None,
            false,
            None,
        )
        .unwrap()
        .id();
    let mcp = fixture
        .queued()
        .into_iter()
        .find(|row| row.id == mcp_id)
        .unwrap();
    assert_eq!(hub.target, mcp.target);
    assert_eq!(hub.prompt, mcp.prompt);
    assert_eq!(hub.factory_session, mcp.factory_session);
    assert_eq!(hub.summary, mcp.summary);
    assert_eq!(hub.priority, mcp.priority);
    assert_eq!(hub.urgent, mcp.urgent);
    let stamp = hub.operator.as_ref().expect("the device's operator stamp");
    assert!(stamp.verified);
    assert_eq!(stamp.device_id, fixture.device_id);

    let audit = fixture.audit("operation:request_merge");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    assert!(audit.iter().all(|row| row["target_session"] == OPS_SESSION && row["required_scope"] == "message:send"));

    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);
    assert_eq!(event.session.as_deref(), Some(OPS_SESSION));

    // A device without factory:operate learns which scope assignment needs.
    let (status, body) = fixture
        .operate(serde_json::json!({
            "op_id": "6f1c2d3e-0000-4000-8000-0000000000ff",
            "op": {"kind": "assign_task", "task_id": OPS_TASK, "assignee": null},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["required_scope"], "factory:operate", "assign_task needs factory:operate");
}

/// cas-ab04 (GH #1169 part 2): a paired device holding factory:manage grants
/// a task write access to a folder. The hub itself writes the grant to the
/// project's operator policy, recording the device; the task gets a note,
/// the supervisor gets a verified operator receipt in the conversation, and
/// every step is audited. Revoke removes it.
#[tokio::test]
async fn cas_ab04_paired_device_grants_and_revokes_write_access() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    let granted = fixture._temp.path().join("soundwave-config/docs/requests");
    std::fs::create_dir_all(&granted).unwrap();
    let granted = granted.canonicalize().unwrap();
    let uri = format!("/v1/sessions/{OPS_SESSION}/write-grants");

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({
                "action": "grant",
                "task": OPS_TASK,
                "path": granted.display().to_string(),
                "mode": "create+edit",
                "reason": "INGEST request files",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let device = format!("commander-device:{}", fixture.device_id);
    assert_eq!(body["grant"]["granted_by"], device.as_str(), "{body}");
    assert_eq!(body["grant"]["task"], OPS_TASK);

    let policy = crate::config::operator_policy::load_operator_policy(&fixture.cas_dir).unwrap();
    assert_eq!(policy.grants.len(), 1, "{policy:?}");
    assert_eq!(policy.grants[0].path, granted);
    assert_eq!(policy.grants[0].granted_by.as_deref(), Some(device.as_str()));
    let notes = crate::store::open_task_store(&fixture.cas_dir).unwrap().get(OPS_TASK).unwrap().notes;
    assert!(notes.contains("operator write grant") && notes.contains(&fixture.device_id), "{notes}");

    let rows = fixture.queued();
    let receipt = rows.iter().find(|row| row.prompt.contains("write access")).expect("a receipt to the supervisor");
    assert!(receipt.prompt.contains(OPS_TASK) && receipt.prompt.contains(&granted.display().to_string()), "{}", receipt.prompt);
    let stamp = receipt.operator.as_ref().expect("the device's operator stamp");
    assert!(stamp.verified);
    assert_eq!(stamp.device_id, fixture.device_id);
    let outcomes: Vec<_> = fixture
        .audit("write_grant")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "allowed"]);

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({"action": "revoke", "task": OPS_TASK})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], 1, "{body}");
    assert!(crate::config::operator_policy::load_operator_policy(&fixture.cas_dir).unwrap().grants.is_empty());

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({"action": "grant", "task": OPS_TASK, "path": granted.display().to_string(), "reason": " "})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a grant needs a reason: {body}");
}

/// cas-ab04: no device session, or a device without factory:manage, cannot
/// create a grant. An agent has no device credential, so it lands here.
#[tokio::test]
async fn cas_ab04_write_grants_refuse_unauthenticated_and_unscoped_callers() {
    let fixture = ops_fixture(control_scopes());
    let uri = format!("/v1/sessions/{OPS_SESSION}/write-grants");
    let body = serde_json::json!({
        "action": "grant",
        "task": OPS_TASK,
        "path": fixture._temp.path().display().to_string(),
        "reason": "agent forging a grant",
    });

    let (status, response) = fixture.call("POST", &uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    assert_eq!(response["required_scope"], "factory:manage");

    let bare = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = fixture.app.clone().oneshot(bare).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    assert!(
        !crate::config::operator_policy::operator_policy_path(&fixture.cas_dir).exists(),
        "no grant was written"
    );
}

/// A supervisor `kind=secret` turn, recorded the way `coordination message
/// target=operator kind=secret` records it (cas-1996).
fn record_secret_request(cas_dir: &std::path::Path, kind: crate::ui::factory::OperatorTurnKind, name: &str) -> i64 {
    record_secret_request_because(cas_dir, kind, name, "Needed to publish. Create one at the provider's API keys page.")
}

fn record_secret_request_because(cas_dir: &std::path::Path, kind: crate::ui::factory::OperatorTurnKind, name: &str, reason: &str) -> i64 {
    let payload = serde_json::to_string(&crate::ui::factory::OperatorReplyPayload {
        schema_version: 2,
        reply_to: None,
        message: reason.into(),
        summary: name.into(),
        device_id: "*".into(),
        operator_label: None,
        kind,
        attachments: Vec::new(),
        options: Vec::new(),
        reply_to_session: None,
        task_id: None,
    })
    .unwrap();
    crate::store::open_prompt_queue_store(cas_dir)
        .unwrap()
        .record_operator_turn(&cas_store::OperatorTurn {
            source: "supervisor",
            target: "operator",
            prompt: &payload,
            factory_session: Some(OPS_SESSION),
            metadata: cas_store::OperatorTurnMetadata {
                summary: Some(name),
                origin: Some(&cas_store::QueueOrigin::Daemon),
                kind: Some(kind.as_str()),
                ..Default::default()
            },
        })
        .unwrap()
        .id()
}

/// cas-1996: the operator answers an agent's secret request from a paired
/// device holding factory:manage. The value lands in a mode-600 file in the
/// configured destination, the supervisor gets a reply naming the path, and
/// the value is in no other file under the fixture (cas.db and its WAL, the
/// hub's audit log), no log line and no response. Declining saves nothing.
#[tokio::test]
async fn cas_1996_secret_answer_saves_a_private_file_and_sends_only_its_path() {
    use std::io::{Read, Seek};
    use std::os::unix::fs::PermissionsExt;
    const VALUE: &str = "sk_live_cas1996_d7f3a9c2e4b1";
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    let destination = fixture._temp.path().join("creds/<project>");
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &destination.display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let request = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let uri = format!("/v1/sessions/{OPS_SESSION}/secrets/{request}");

    let mut log = tempfile::tempfile().unwrap();
    let capture = log.try_clone().unwrap();
    let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || capture.try_clone().unwrap()).finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let (status, body) = fixture.call("POST", &uri, Some(serde_json::json!({"value": format!("  {VALUE}\n")}))).await;
    let (again, _) = fixture.call("POST", &uri, Some(serde_json::json!({"value": VALUE}))).await;
    drop(guard);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(again, StatusCode::CONFLICT, "an answered request cannot be answered again");

    let file = fixture._temp.path().join("creds/project/STRIPE_KEY");
    assert_eq!(body["path"], file.display().to_string(), "{body}");
    // cas-2f55: auto-delete is off unless chosen: nothing is listed for deletion.
    assert!(body["auto_delete"].is_null(), "{body}");
    assert!(!fixture.cas_dir.join("secret-auto-delete.json").exists());
    // pin: the file holds exactly the pasted value, with surrounding whitespace trimmed.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), VALUE, "saved trimmed");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(file.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

    let rows = fixture.queued();
    let reply = rows.iter().find(|row| row.target == "supervisor").expect("a reply to the supervisor");
    assert!(
        reply.prompt.starts_with(&format!("[CAS reply: explicitly acknowledges notification_id={request}]\n"))
            && reply.prompt.contains(&file.display().to_string()),
        "{}",
        reply.prompt
    );
    assert!(reply.operator.as_ref().is_some_and(|stamp| stamp.verified && stamp.device_id == fixture.device_id));
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    assert!(queue.queued_prompt(request).unwrap().unwrap().acked_at.is_some(), "the request is answered");
    let outcomes: Vec<_> = fixture.audit("secret_save").iter().map(|row| row["outcome"].as_str().unwrap().to_string()).collect();
    assert_eq!(outcomes, ["requested", "allowed", "requested", "invalid"]);

    // The value is nowhere else on disk, in the logs or in the response.
    let mut stack = vec![fixture._temp.path().to_path_buf()];
    let mut scanned = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path != file {
                let bytes = std::fs::read(&path).unwrap_or_default();
                assert!(!bytes.windows(VALUE.len()).any(|window| window == VALUE.as_bytes()), "the value leaked into {}", path.display());
                scanned += 1;
            }
        }
    }
    assert!(scanned > 2 && fixture.cas_dir.join("cas.db").exists(), "the scan read the store");
    log.rewind().unwrap();
    let mut logged = String::new();
    log.read_to_string(&mut logged).unwrap();
    assert!(!logged.contains(VALUE), "{logged}");
    assert!(!body.to_string().contains(VALUE));

    let declined = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "NPM_TOKEN");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{declined}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!fixture._temp.path().join("creds/project/NPM_TOKEN").exists());
    assert!(queue.queued_prompt(declined).unwrap().unwrap().acked_at.is_some(), "a decline answers the request");

    // cas-2f55: chosen on the card, the file goes once the supervisor answers the "saved" reply.
    let chosen = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "DEPLOY_KEY");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{chosen}"), Some(serde_json::json!({"value": "dk-value", "auto_delete": "after_use"})))
        .await;
    assert_eq!((status, &body["auto_delete"]), (StatusCode::OK, &serde_json::json!("after_use")), "{body}");
    let saved = fixture._temp.path().join("creds/project/DEPLOY_KEY");
    let reply = fixture.queued().into_iter().find(|row| row.target == "supervisor" && row.prompt.contains("DEPLOY_KEY")).unwrap();
    // pin: the supervisor learns from this reply that its own answer deletes the file.
    assert!(reply.prompt.contains("deleted once you confirm"), "{}", reply.prompt);
    assert!(crate::hub::secret_auto_delete::confirm_use(&fixture.cas_dir, OPS_SESSION, chosen).unwrap().is_empty(), "the request id is not the reply");
    assert_eq!(crate::hub::secret_auto_delete::confirm_use(&fixture.cas_dir, OPS_SESSION, reply.id).unwrap(), ["DEPLOY_KEY"]);
    assert!(!saved.exists());
}

/// cas-bd5d: a pairing with only message:send (the incident's had no
/// factory:manage) saves a requested secret. The save settles the request and
/// its identical repeat, in the queue and in a fresh thread's open attention;
/// the same request asked again stays settled; a new reason asks again.
#[tokio::test]
async fn cas_bd5d_provide_from_a_message_send_pairing_settles_the_request_and_its_repeats() {
    use crate::ui::factory::OperatorTurnKind::Secret;
    let fixture = ops_fixture(control_scopes());
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &fixture._temp.path().join("creds").display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let request = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let repeat = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let other = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_URL");
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    let open = || -> Vec<i64> { queue.conversation_open_attention(OPS_SESSION, "*").unwrap().into_iter().map(|row| row.id).collect() };
    assert_eq!(open(), [request, repeat, other]);

    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"value": "sob-value"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(fixture._temp.path().join("creds/SCHOOL_OF_BOTS_API_KEY").exists());
    for id in [request, repeat] {
        assert!(queue.queued_prompt(id).unwrap().unwrap().acked_at.is_some(), "request {id} is settled");
    }
    assert_eq!(open(), [other]);
    record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(open(), [other], "the same request asked again stays settled");
    let new_reason = record_secret_request_because(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY", "Staging needs it too.");
    assert_eq!(open(), [other, new_reason]);
}

/// cas-948d7: a Save whose file the hub has since deleted no longer settles
/// the same request asked again; a Decline keeps settling it.
#[tokio::test]
async fn cas_948d7_an_auto_deleted_save_stops_settling_repeats_but_a_decline_keeps_settling() {
    use crate::ui::factory::OperatorTurnKind::Secret;
    let fixture = ops_fixture(control_scopes());
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &fixture._temp.path().join("creds").display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let saved = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let declined = record_secret_request(&fixture.cas_dir, Secret, "NPM_TOKEN");
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    let open = || -> Vec<i64> {
        let released = crate::hub::secret_auto_delete::released_requests(&fixture.cas_dir, OPS_SESSION);
        queue.conversation_open_attention_released(OPS_SESSION, "*", &released).unwrap().into_iter().map(|row| row.id).collect()
    };
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{saved}"), Some(serde_json::json!({"value": "sob-value", "auto_delete": "1h"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{declined}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    record_secret_request(&fixture.cas_dir, Secret, "NPM_TOKEN");
    assert!(open().is_empty(), "a repeat of a declined request stays settled");

    let file = fixture._temp.path().join("creds/SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(
        crate::hub::secret_auto_delete::sweep_due(&fixture.cas_dir, chrono::Utc::now() + chrono::Duration::hours(2)).unwrap(),
        ["SCHOOL_OF_BOTS_API_KEY"]
    );
    assert!(!file.exists());
    let reasked = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(open(), [reasked], "the re-ask after the file is gone waits; the declined request stays settled");
}

/// cas-1996: a read-only pairing cannot answer, only an open secret request
/// of that session is answered, and nothing is written when refused.
/// cas-bd5d: a message:send pairing declines, and the decline answers the
/// request (the incident's pairing could not, so the card stayed forever).
#[tokio::test]
async fn cas_1996_secret_answer_refuses_unscoped_devices_and_other_turns() {
    let read_only = ops_fixture(Scope::default_read_only());
    let request = record_secret_request(&read_only.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let (status, body) = read_only
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["required_scope"], "message:send");

    let declining = ops_fixture(control_scopes());
    let request = record_secret_request(&declining.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "NPM_TOKEN");
    let (status, body) = declining
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let queue = crate::store::open_prompt_queue_store(&declining.cas_dir).unwrap();
    assert!(queue.queued_prompt(request).unwrap().unwrap().acked_at.is_some(), "the decline answers the request");
    let reply = declining.queued().into_iter().find(|row| row.target == "supervisor").expect("the supervisor hears the decline");
    assert!(reply.prompt.starts_with(&format!("[CAS reply: explicitly acknowledges notification_id={request}]\n")), "{}", reply.prompt);

    let fixture = ops_fixture(control_scopes());
    let destination = fixture._temp.path().join("creds");
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &destination.display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let ask = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Ask, "STRIPE_KEY");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{ask}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "an ask is not a secret request: {body}");
    let secret = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let (status, _) = fixture
        .call("POST", &format!("/v1/sessions/factory-other/secrets/{secret}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another session cannot answer it");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk", "decline": true})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // cas-2f55: an unknown deletion choice is refused before anything is saved.
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk", "auto_delete": "forever"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!destination.exists(), "nothing was written");
    // A name that already holds a file is refused, and the file is kept.
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(destination.join("STRIPE_KEY"), "existing").unwrap();
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("secret_exists")), "{body}");
    // pin: the existing file's bytes are untouched.
    assert_eq!(std::fs::read(destination.join("STRIPE_KEY")).unwrap(), b"existing");
    assert!(fixture.queued().iter().all(|row| row.target == "operator"), "nothing was sent");
}

/// A retried `op_id` returns the first outcome and sends nothing twice.
#[tokio::test]
async fn operations_op_id_is_idempotent() {
    let fixture = ops_fixture(control_scopes());
    let op_id = "6f1c2d3e-0000-4000-8000-000000000002";

    let first = fixture.operate(request_merge(op_id, OPS_TIP)).await;
    let retry = fixture.operate(request_merge(op_id, OPS_TIP)).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(retry, first, "a retry returns the first outcome");
    assert_eq!(fixture.queued().len(), 1, "a retry never sends twice");
    assert_eq!(
        fixture
            .audit("operation:request_merge")
            .iter()
            .filter(|row| row["outcome"] == "requested")
            .count(),
        1,
        "a replay runs nothing, so it requests nothing"
    );

    let another = fixture
        .operate(request_merge("6f1c2d3e-0000-4000-8000-000000000003", OPS_TIP))
        .await;
    assert_eq!(another.0, StatusCode::OK);
    assert_eq!(fixture.queued().len(), 2, "a new op_id is a new operation");
}

/// An `expected` precondition the fleet no longer meets returns 409 stale
/// with the current state, and nothing is sent or emitted.
#[tokio::test]
async fn operations_stale_expected_returns_409_without_side_effects() {
    let fixture = ops_fixture(control_scopes());
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(request_merge(
            "6f1c2d3e-0000-4000-8000-000000000004",
            "ffffffffffffffffffffffffffffffffffffffff",
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "stale");
    assert_eq!(body["current"]["status"], "awaiting_merge");
    assert_eq!(body["current"]["tip"], OPS_TIP);

    let stale_status = fixture
        .operate(serde_json::json!({
            "op_id": "6f1c2d3e-0000-4000-8000-000000000005",
            "op": {"kind": "request_merge", "task_id": OPS_TASK},
            "expected": {"status": "in_progress", "tip": OPS_TIP},
        }))
        .await;
    assert_eq!(stale_status.0, StatusCode::CONFLICT, "{}", stale_status.1);

    assert!(fixture.queued().is_empty(), "a stale operation sends nothing");
    let outcomes: Vec<_> = fixture
        .audit("operation:request_merge")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "stale", "requested", "stale"]);
    assert!(matches!(events.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
}

fn operate_scopes() -> std::collections::BTreeSet<Scope> {
    let mut scopes = control_scopes();
    // factory:operate gates O2, O3, O4 and O5 (S2, cas-9b08).
    scopes.insert(Scope::FactoryOperate);
    scopes
}

/// Add an open, unassigned task and return it as stored.
fn ready_task(fixture: &OpsFixture, id: &str) -> cas_types::Task {
    let store = crate::store::open_task_store(&fixture.cas_dir).unwrap();
    let task = cas_types::Task::new(id.to_string(), "Wire the assign op".to_string());
    store.add(&task).unwrap();
    store.get(id).unwrap()
}

fn stored_task(fixture: &OpsFixture, id: &str) -> cas_types::Task {
    crate::store::open_task_store(&fixture.cas_dir).unwrap().get(id).unwrap()
}

fn assign_op(
    op_id: &str,
    task_id: &str,
    assignee: Option<&str>,
    updated_at: &str,
    current: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "op_id": op_id,
        "op": {"kind": "assign_task", "task_id": task_id, "assignee": assignee},
        "expected": {"updated_at": updated_at, "assignee": current},
    })
}

/// A task note without its `[YYYY-MM-DD HH:MM] ` stamp, so two updates made
/// a minute apart compare equal.
fn unstamped_notes(task: &cas_types::Task) -> Vec<String> {
    task.notes
        .split("\n\n")
        .map(|note| {
            note.split_once("] ")
                .filter(|(stamp, _)| stamp.starts_with('['))
                .map_or(note, |(_, body)| body)
                .to_string()
        })
        .collect()
}

async fn supervisor_task_update(fixture: &OpsFixture, id: &str, assignee: &str, notes: Option<&str>) {
    let core = crate::mcp::CasCore::with_daemon(fixture.cas_dir.clone(), None, None);
    let request: crate::mcp::tools::TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": id,
        "assignee": assignee,
        "notes": notes,
    }))
    .unwrap();
    core.cas_task_update_with_target(request, None, None, false, None, None)
        .await
        .expect("the supervisor's task update succeeds");
}

/// O5 (S3): assigning from the hub runs the supervisor's `task_update`: the
/// same assignee and the same task note as that call, audited, followed by
/// FleetChanged, and answered with the inverse operation Undo sends.
/// Unassigning is the same operation with a null assignee.
#[tokio::test]
async fn operations_assign_task_matches_task_update() {
    let fixture = ops_fixture(operate_scopes());
    let mut events = fixture.events.subscribe();
    let hub_task = ready_task(&fixture, "cas-asg1");
    let mcp_task = ready_task(&fixture, "cas-asg2");

    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000101",
            "cas-asg1",
            Some("swift-lark-3"),
            &hub_task.updated_at.to_rfc3339(),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = &body["outcome"];
    assert_eq!(outcome["kind"], "assign_task", "{body}");
    assert_eq!(outcome["task_id"], "cas-asg1");
    assert_eq!(outcome["assignee"], "swift-lark-3");
    assert!(outcome["prior_assignee"].is_null(), "{body}");

    let assigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(assigned.assignee.as_deref(), Some("swift-lark-3"));
    assert_eq!(outcome["updated_at"], assigned.updated_at.to_rfc3339());
    let note = unstamped_notes(&assigned).pop().unwrap_or_default();
    assert!(
        note.contains("swift-lark-3") && note.contains("Commander"),
        "the assignment leaves a task note naming the assignee and Commander: {note:?}"
    );

    // The supervisor's own task update with that note yields the same task.
    supervisor_task_update(&fixture, "cas-asg2", "swift-lark-3", Some(&note)).await;
    let reference = stored_task(&fixture, "cas-asg2");
    assert_eq!(assigned.assignee, reference.assignee);
    assert_eq!(unstamped_notes(&assigned), unstamped_notes(&reference));
    assert_eq!(assigned.status, reference.status);
    assert_eq!(
        assigned.deliverables.handoff_branches,
        reference.deliverables.handoff_branches
    );
    assert_ne!(assigned.updated_at, hub_task.updated_at, "the update is stamped");
    let _ = mcp_task;

    // Undo is the inverse operation, preconditioned on the state just made.
    assert_eq!(
        outcome["inverse"],
        serde_json::json!({
            "op": {"kind": "assign_task", "task_id": "cas-asg1", "assignee": null},
            "expected": {"updated_at": assigned.updated_at.to_rfc3339(), "assignee": "swift-lark-3"},
        })
    );
    let audit = fixture.audit("operation:assign_task");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);

    // Unassign: the inverse, sent as Undo would send it.
    let mut undo = outcome["inverse"].clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000102".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["outcome"]["assignee"].is_null(), "{body}");
    assert_eq!(body["outcome"]["prior_assignee"], "swift-lark-3");
    let unassigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(unassigned.assignee, None);
    supervisor_task_update(&fixture, "cas-asg2", "", None).await;
    assert_eq!(stored_task(&fixture, "cas-asg2").assignee, None);
}

/// O5 (S3): assigning a task another device has assigned since the operator
/// looked returns 409 stale with the current assignee and changes nothing; so
/// does any update since (a changed `updated_at`).
#[tokio::test]
async fn operations_assign_stale_assignee() {
    let fixture = ops_fixture(operate_scopes());
    let mut events = fixture.events.subscribe();
    let seen = ready_task(&fixture, "cas-asg3");
    let seen_at = seen.updated_at.to_rfc3339();

    // Another device (or the supervisor) assigns it first.
    supervisor_task_update(&fixture, "cas-asg3", "other-worker", None).await;
    let current = stored_task(&fixture, "cas-asg3");

    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000103",
            "cas-asg3",
            Some("swift-lark-3"),
            &seen_at,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "stale");
    assert_eq!(body["current"]["assignee"], "other-worker");
    assert_eq!(body["current"]["updated_at"], current.updated_at.to_rfc3339());
    let after = stored_task(&fixture, "cas-asg3");
    assert_eq!(after.assignee.as_deref(), Some("other-worker"));
    assert_eq!(after.updated_at, current.updated_at, "a stale assign writes nothing");

    // The assignee matches but the task changed since: still stale.
    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000104",
            "cas-asg3",
            Some("swift-lark-3"),
            &seen_at,
            Some("other-worker"),
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored_task(&fixture, "cas-asg3").assignee.as_deref(), Some("other-worker"));

    let outcomes: Vec<_> = fixture
        .audit("operation:assign_task")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "stale", "requested", "stale"]);
    assert!(matches!(events.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
}

fn add_epic(fixture: &OpsFixture, id: &str) {
    let mut epic = cas_types::Task::new(id.to_string(), format!("Epic {id}"));
    epic.task_type = cas_types::TaskType::Epic;
    crate::store::open_task_store(&fixture.cas_dir).unwrap().add(&epic).unwrap();
}

fn focus_op(op_id: &str, epic_id: Option<&str>, current: Option<&str>) -> serde_json::Value {
    let op = match epic_id {
        Some(epic_id) => serde_json::json!({"kind": "focus_epic", "epic_id": epic_id}),
        None => serde_json::json!({"kind": "focus_epic", "clear": true}),
    };
    serde_json::json!({"op_id": op_id, "op": op, "expected": {"epic_id": current}})
}

/// O2 (S3): a focus answers with its inverse operation, which Undo sends as
/// a new operation: it restores the previous focus (a pin or no pin), and it
/// is itself stale once the focus has moved on.
#[tokio::test]
async fn operations_focus_epic_inverse() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = ops_fixture(operate_scopes());
    add_epic(&fixture, "cas-epa1");
    add_epic(&fixture, "cas-epa2");
    let metadata_path = crate::ui::factory::metadata_path(OPS_SESSION);
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let metadata = crate::ui::factory::create_metadata(OPS_SESSION, 12345, "supervisor", &[], None, None, None);
    std::fs::write(&metadata_path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    let pinned = || crate::ops::fleet::pinned_epic(OPS_SESSION);

    // No pin -> pin: the inverse clears, expecting the new pin.
    let (status, body) = fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000201", Some("cas-epa1"), None))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"));
    assert_eq!(body["outcome"]["prior_epic_id"], serde_json::Value::Null, "{body}");
    assert_eq!(
        body["outcome"]["inverse"],
        serde_json::json!({
            "op": {"kind": "focus_epic", "clear": true},
            "expected": {"epic_id": "cas-epa1"},
        })
    );
    let mut undo = body["outcome"]["inverse"].clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000202".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned(), None, "Undo restores no pin");

    // Pin -> another pin: the inverse re-pins the first epic.
    fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000203", Some("cas-epa1"), None))
        .await;
    let (status, body) = fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000204", Some("cas-epa2"), Some("cas-epa1")))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["prior_epic_id"], "cas-epa1");
    assert_eq!(
        body["outcome"]["inverse"],
        serde_json::json!({
            "op": {"kind": "focus_epic", "epic_id": "cas-epa1"},
            "expected": {"epic_id": "cas-epa2"},
        })
    );
    let inverse = body["outcome"]["inverse"].clone();
    let mut undo = inverse.clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000205".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"), "Undo restores the previous pin");

    // An Undo sent after the focus moved on is stale and changes nothing.
    let mut late = inverse;
    late["op_id"] = "6f1c2d3e-0000-4000-8000-000000000206".into();
    let (status, body) = fixture.operate(late).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["current"]["epic_id"], "cas-epa1");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"));
}

const OPS_WORKER: &str = "swift-lark-3";

const OPS_GENERATION: &str = "swift-lark-3-gen-2";

impl OpsFixture {
    /// A live worker of the session whose current registration (its spawn
    /// generation) is `generation`.
    fn register_worker(&self, generation: &str) {
        let mut agent = cas_types::Agent::new(generation.to_string(), OPS_WORKER.to_string());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(OPS_SESSION.to_string());
        agent.heartbeat();
        crate::store::open_agent_store(&self.cas_dir)
            .unwrap()
            .register(&agent)
            .unwrap();
    }

    pub(super) fn add_open_epic(&self) {
        let mut epic = cas_types::Task::new("cas-ops-epic".to_string(), "Ops epic".to_string());
        epic.task_type = cas_types::TaskType::Epic;
        crate::store::open_task_store(&self.cas_dir).unwrap().add(&epic).unwrap();
    }

    /// Pin the project's workers to a harness with no account probe, so
    /// the spawn body's login preflight does not depend on which CLIs this
    /// machine has logged in (`probe_account_auth` runs the real CLI).
    fn pin_worker_harness(&self) {
        let path = self.cas_dir.join("config.toml");
        let mut config = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!config.contains("[llm.worker]"), "fixture config already pins a worker harness");
        config.push_str("\n[llm.worker]\nharness = \"grok\"\n");
        std::fs::write(&path, config).unwrap();
    }

    fn spawn_queue(&self) -> Vec<cas_store::SpawnRequest> {
        crate::store::open_spawn_queue_store(&self.cas_dir)
            .unwrap()
            .peek(20)
            .unwrap()
    }
}

/// O3: adding a worker from the hub goes through the same MCP
/// `factory_spawn_workers` body, so it lands in the session's spawn queue
/// exactly as a supervisor's spawn would, under factory:operate.
#[tokio::test]
async fn operations_spawn_uses_factory_spawn_workers_queue() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = ops_fixture(operate_scopes());
    fixture.add_open_epic();
    fixture.pin_worker_harness();
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000001",
            "op": {"kind": "spawn_workers", "count": 1},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "spawn_workers", "{body}");

    let queued = fixture.spawn_queue();
    assert_eq!(queued.len(), 1, "one spawn request: {queued:?}");
    assert_eq!(queued[0].action, cas_store::SpawnAction::Spawn);
    assert_eq!(queued[0].count, Some(1));
    assert_eq!(queued[0].factory_session.as_deref(), Some(OPS_SESSION));

    let audit = fixture.audit("operation:spawn_workers");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    assert!(audit.iter().all(|row| row["required_scope"] == "factory:operate"));
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);

    // Bounds from the wire contract: 1-4 workers.
    let (status, _) = fixture
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000002",
            "op": {"kind": "spawn_workers", "count": 5},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fixture.spawn_queue().len(), 1, "a refused spawn queues nothing");

}

/// O6 and O7 are destructive: factory:operate is refused with the scope that
/// is needed, and factory:manage stops the worker through
/// `factory_shutdown_workers`.
#[tokio::test]
async fn operations_stop_requires_factory_manage() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let operator = ops_fixture(operate_scopes());
    operator.register_worker(OPS_GENERATION);
    for (op_id, op) in [
        (
            "9b080000-0000-4000-8000-000000000011",
            serde_json::json!({"kind": "shutdown_workers", "workers": [OPS_WORKER]}),
        ),
        (
            "9b080000-0000-4000-8000-000000000012",
            serde_json::json!({"kind": "recycle_worker", "worker": OPS_WORKER}),
        ),
        (
            "9b080000-0000-4000-8000-000000000014",
            serde_json::json!({"kind": "bestow_crown"}),
        ),
    ] {
        let (status, body) = operator
            .operate(serde_json::json!({
                "op_id": op_id,
                "op": op,
                "expected": {"worker": OPS_WORKER, "generation": OPS_GENERATION},
            }))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"], "scope_denied");
        assert_eq!(body["required_scope"], "factory:manage");
    }
    assert!(operator.spawn_queue().is_empty(), "a refused stop queues nothing");

    let mut scopes = operate_scopes();
    scopes.insert(Scope::FactoryManage);
    let manager = ops_fixture(scopes);
    manager.register_worker(OPS_GENERATION);
    let (status, body) = manager
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000013",
            "op": {"kind": "shutdown_workers", "workers": [OPS_WORKER]},
            "expected": {"worker": OPS_WORKER, "generation": OPS_GENERATION},
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "shutdown_workers");
    let queued = manager.spawn_queue();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].action, cas_store::SpawnAction::Shutdown);
    assert_eq!(queued[0].worker_names, vec![OPS_WORKER.to_string()]);
    let audit = manager.audit("operation:shutdown_workers");
    assert!(audit.iter().all(|row| row["required_scope"] == "factory:manage"), "{audit:?}");
}

/// Worker operations name the spawn generation the operator saw. A worker
/// that has since restarted is a different generation: 409 stale, the
/// current generation, and nothing queued or held.
#[tokio::test]
async fn operations_worker_generation_stale() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut scopes = operate_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    fixture.register_worker(OPS_GENERATION);

    for (op_id, op) in [
        (
            "9b080000-0000-4000-8000-000000000021",
            serde_json::json!({"kind": "shutdown_workers", "workers": [OPS_WORKER]}),
        ),
        (
            "9b080000-0000-4000-8000-000000000022",
            serde_json::json!({"kind": "recycle_worker", "worker": OPS_WORKER}),
        ),
        (
            "9b080000-0000-4000-8000-000000000023",
            serde_json::json!({"kind": "set_worker_hold", "worker": OPS_WORKER, "hold": true}),
        ),
    ] {
        let (status, body) = fixture
            .operate(serde_json::json!({
                "op_id": op_id,
                "op": op,
                "expected": {"worker": OPS_WORKER, "generation": "swift-lark-3-gen-1"},
            }))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "stale");
        assert_eq!(body["current"]["worker"], OPS_WORKER);
        assert_eq!(body["current"]["generation"], OPS_GENERATION);
    }
    assert!(fixture.spawn_queue().is_empty(), "a stale operation queues nothing");
    assert_eq!(
        crate::ui::factory::worker_holds_from_session_metadata_named(OPS_SESSION)
            .unwrap_or_default()
            .len(),
        0,
        "a stale hold holds nothing"
    );
}
