use super::*;

/// cas-5e53: an already-open SSE grant must end after another auth-store
/// process revokes its device, even with no event traffic or browser heartbeat.
#[tokio::test]
async fn installation_revoke_ends_open_sse_and_refuses_inventory_credential() {
    installation_revoke_sse(false).await;
}

#[tokio::test]
async fn installation_revoke_ends_idle_live_sse_after_replay_complete_cas_2b3a5() {
    installation_revoke_sse(true).await;
}

async fn installation_revoke_sse(drain_replay: bool) {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let now = Utc::now();
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let next_proof_id = std::cell::Cell::new(6u128);
    let request = |path: &str| {
        let proof_id = next_proof_id.get();
        next_proof_id.set(proof_id + 1);
        Request::get(path)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", credential.credential))
            .header("dpop", sign_dpop(&signing, &credential.credential, "GET", path, Utc::now(), &uuid::Uuid::from_u128(proof_id).to_string()))
            .body(Body::empty()).unwrap()
    };
    let inventory = app.clone().oneshot(request("/v1/auth/devices")).await.unwrap();
    assert_eq!(inventory.status(), StatusCode::OK);
    let devices: serde_json::Value = serde_json::from_slice(&to_bytes(inventory.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(devices[0]["device_id"], credential.device_id);
    assert_eq!(devices[0]["account_enrollment"]["state"], "unenrolled");
    let opened = app.clone().oneshot(request("/v1/events")).await.unwrap();
    assert_eq!(opened.status(), StatusCode::OK);
    let mut stream = opened.into_body().into_data_stream();
    if drain_replay {
        let mut received = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !received.contains("event: replay_complete") {
                let frame = stream.next().await.expect("authorized replay stays open").unwrap();
                received.push_str(std::str::from_utf8(&frame).unwrap());
            }
        }).await.expect("metadata and complete marker arrive before revocation");
        assert!(received.contains("event: stream_metadata"));
    }
    let other_process = AuthStore::open(&root, "machine-test").unwrap();
    other_process.revoke_device(&credential.device_id, Utc::now()).unwrap();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.expect("SSE must terminate without a heartbeat");
    assert!(ended.is_none());
    assert_eq!(app.oneshot(request("/v1/auth/devices")).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

/// cas-4634: the account challenge is issued to an authenticated device,
/// and an enrollment assertion on a hub with no operator-inbox principal is
/// refused with a closed code, leaving the installation unenrolled.
#[tokio::test]
async fn account_enrollment_routes_need_a_session_and_an_enrolled_hub() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let now = Utc::now();
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let post = |path: &str, body: &str, signed: bool| {
        let mut request = Request::post(path)
            .header("origin", "https://controller.example")
            .header("content-type", "application/json");
        if signed {
            request = request
                .header("authorization", format!("DPoP {}", credential.credential))
                .header("dpop", sign_dpop(&signing, &credential.credential, "POST", path, Utc::now(), &uuid::Uuid::from_u128(match path {
                    "/v1/auth/account/challenge" => 3,
                    "/v1/auth/account/enrollment" => 4,
                    _ => 5,
                }).to_string()));
        }
        request.body(Body::from(body.to_owned())).unwrap()
    };
    let refused = app.clone().oneshot(post("/v1/auth/account/challenge", "{}", false)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let issued = app.clone().oneshot(post("/v1/auth/account/challenge", "{}", true)).await.unwrap();
    assert_eq!(issued.status(), StatusCode::OK);
    let issued: serde_json::Value = serde_json::from_slice(&to_bytes(issued.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(issued["hub_id"], "machine-test");
    assert!(issued["hub_challenge"].as_str().is_some_and(|challenge| challenge.len() >= 32));
    let enrollment = app.clone().oneshot(post("/v1/auth/account/enrollment", r#"{"assertion":"a.b.c"}"#, true)).await.unwrap();
    assert_eq!(enrollment.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(enrollment.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["error"], "hub_not_enrolled");
    let inventory = app.oneshot(Request::get("/v1/auth/devices")
        .header("origin", "https://controller.example")
        .header("authorization", format!("DPoP {}", credential.credential))
        .header("dpop", sign_dpop(&signing, &credential.credential, "GET", "/v1/auth/devices", Utc::now(), &uuid::Uuid::from_u128(5).to_string()))
        .body(Body::empty()).unwrap()).await.unwrap();
    let devices: serde_json::Value = serde_json::from_slice(&to_bytes(inventory.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(devices[0]["account_enrollment"]["state"], "unenrolled");
}

#[tokio::test]
async fn h2_ws_04_cli_revocation_disconnects_a_running_hub_socket() {
    use chrono::Utc;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let running_hub_auth = AuthStore::open(&state_dir, "machine-test").unwrap();
    let cli_auth = AuthStore::open(&state_dir, "machine-test").unwrap();
    let now = Utc::now();

    let signing = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let invitation = cli_auth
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

    let daemon_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_port = daemon_listener.local_addr().unwrap().port();
    let (receipt_tx, receipt_rx) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(async move {
        let (stream, _) = daemon_listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let welcome = DaemonMessage::Welcome {
            session_name: "factory-a".into(),
            state: SessionState {
                focused_pane: None,
                panes: vec![],
                epic_id: None,
                epic_title: None,
                cols: 120,
                rows: 40,
            },
            scrollback: None,
            protocol_version: PROTOCOL_VERSION,
            capabilities: factory_test_host().daemon_capabilities(),
            pane_bootstrap: Vec::new(),
            supervisor_commands: Vec::new(),
        };
        socket
            .send(WsMessage::Binary(serde_json::to_vec(&welcome).unwrap()))
            .await
            .unwrap();
        let receipt = socket.next().await.unwrap().unwrap();
        receipt_tx.send(serde_json::from_slice::<serde_json::Value>(&receipt.into_data()).unwrap()).unwrap();
        futures_util::future::pending::<()>().await;
    });

    let mut session = fixture_session("factory-a");
    session.ws_port = Some(daemon_port);
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    )
    .with_auth(running_hub_auth.clone());
    let app = router(state);
    let pairing_response = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/pairing/exchange")
                .header("origin", "https://controller.example")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&exchange).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pairing_response.status(), StatusCode::OK);
    let credential: serde_json::Value = serde_json::from_slice(
        &to_bytes(pairing_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let credential_secret = credential["credential"].as_str().unwrap();
    let device_id = credential["device_id"].as_str().unwrap().to_owned();
    let proof = sign_dpop(
        &signing,
        credential_secret,
        "GET",
        "/v1/bootstrap",
        now,
        "running-hub-context",
    );
    let context = running_hub_auth
        .authenticate_dpop(
            &format!("DPoP {credential_secret}"),
            &proof,
            "https://controller.example",
            "GET",
            "/v1/bootstrap",
            now,
        )
        .unwrap();

    let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_address = hub_listener.local_addr().unwrap();
    let hub = tokio::spawn(async move {
        axum::serve(hub_listener, app).await.unwrap();
    });

    let endpoint = "/v1/sessions/factory-a/attach";
    let ticket = running_hub_auth
        .issue_ws_ticket(&context, "factory-a", endpoint, now)
        .unwrap();
    let mut request = format!("ws://{hub_address}{endpoint}?ticket={}", ticket.ticket)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "https://controller.example".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert!(matches!(
        socket.next().await,
        Some(Ok(WsMessage::Binary(_)))
    ));

    // A read-only viewer needs no control lease to persist attention. The
    // authenticated hub replaces a spoofed device before forwarding it.
    socket.send(WsMessage::Text(serde_json::json!({"OperatorNoticePersisted": {
        "notification_id": 76, "device_id": "forged-device"
    }}).to_string().into())).await.unwrap();
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), receipt_rx).await.unwrap().unwrap();
    assert_eq!(receipt["OperatorNoticePersisted"]["notification_id"], 76);
    assert_eq!(receipt["OperatorNoticePersisted"]["device_id"], device_id);

    cli_auth.revoke_device(&device_id, Utc::now()).unwrap();
    let disconnected = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            match socket.next().await {
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(
        disconnected.is_ok(),
        "a CLI revocation must close an already-upgraded socket in the running hub"
    );
    daemon.abort();
    hub.abort();
}

#[tokio::test]
async fn h2_self_grant_http_rejects_other_scopes_and_read_only_devices() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone())
        .with_effective_origin("https://controller.example"),
    );
    for scopes in [
        Scope::default_read_only(),
        [
            Scope::MachineRead,
            Scope::SessionRead,
            Scope::PaneRead,
            Scope::PaneInput,
            Scope::MessageSend,
            Scope::PaneInterrupt,
        ]
        .into_iter()
        .collect(),
    ] {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth
            .mint_pairing("https://controller.example", scopes.clone(), now)
            .unwrap();
        let mut exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            scopes.clone(),
        );
        exchange.public_key_jwk = public_jwk(&signing);
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        let send = |body: &'static str| {
            let proof = sign_dpop(
                &signing,
                &credential.credential,
                "POST",
                "/v1/auth/scopes",
                now,
                &uuid::Uuid::new_v4().to_string(),
            );
            Request::post("/v1/auth/scopes")
                .header("origin", "https://controller.example")
                .header("authorization", format!("DPoP {}", credential.credential))
                .header("dpop", proof)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap()
        };
        for body in [
            r#"{"add":["factory-manage"]}"#,
            r#"{"add":["session-launch","hub-admin"]}"#,
        ] {
            assert_eq!(
                app.clone().oneshot(send(body)).await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
        }
        let response = app
            .clone()
            .oneshot(send(r#"{"add":["session-launch"]}"#))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if scopes.contains(&Scope::PaneInput) {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
    }
}

/// cas-d636: the hub's 401 says why, readable cross-origin: the reason,
/// whether a fresh proof can succeed, the hub's clock, and RFC 9449's
/// `WWW-Authenticate: DPoP error=...`. cas-cb94: an auth-store failure is a
/// retryable 503, never a 401.
#[tokio::test]
async fn cas_d636_the_401_carries_a_machine_readable_reason_and_the_hub_clock() {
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
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity { id: "machine-test".into() },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone()),
    );
    let get = |proof: String, authorization: String| {
        Request::get("/v1/machine")
            .header("origin", "https://controller.example")
            .header("authorization", authorization)
            .header("dpop", proof)
            .body(Body::empty())
            .unwrap()
    };
    let authorization = format!("DPoP {}", credential.credential);
    let stale = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now - Duration::seconds(266), "slept"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(stale.headers()["access-control-allow-origin"], "https://controller.example");
    assert_eq!(stale.headers()["www-authenticate"], "DPoP error=\"invalid_dpop_proof\", error_description=\"stale_proof\"");
    // This origin is bound: correlate the refusal with its safe request ID.
    assert_eq!(stale.headers()["access-control-expose-headers"], "WWW-Authenticate, X-Cas-Request-Id");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(stale.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "stale_proof");
    assert_eq!(body["retryable"], true);
    assert!((body["server_time"].as_i64().unwrap() - Utc::now().timestamp()).abs() <= 5);

    let fresh = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "woke"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(fresh.status(), StatusCode::OK, "the retry with a fresh proof recovers");

    // cas-cb94: prowl's hub ran out of file descriptors and its auth-store IO
    // failure came back as a bare 401, which Commander read as revoked. A store
    // failure is a retryable 503 that names itself; the pairing is intact.
    let store = temp.path().join("hub/auth.json");
    let aside = temp.path().join("hub/auth.json.aside");
    std::fs::rename(&store, &aside).unwrap();
    std::fs::create_dir(&store).unwrap();
    let unavailable = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "io"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable.headers()["retry-after"], "2");
    assert_eq!(unavailable.headers()["access-control-allow-origin"], "https://controller.example");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(unavailable.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "auth_store_unavailable");
    assert_eq!(body["retryable"], true);
    std::fs::remove_dir(&store).unwrap();
    std::fs::rename(&aside, &store).unwrap();

    auth.revoke_device(&credential.device_id, Utc::now()).unwrap();
    let revoked = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "after"), authorization))
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(revoked.headers()["www-authenticate"], "DPoP error=\"invalid_token\", error_description=\"revoked\"");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(revoked.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "revoked");
    assert_eq!(body["retryable"], false);
}

const COMMANDER_PAIR_URI: &str = "/v1/operator/pairings";

fn read_only_wire() -> serde_json::Value {
    serde_json::json!(["machine-read", "session-read", "pane-read"])
}

/// cas-b5c8: a verified operator device (pane:input) creates a read-only
/// pairing link from Commander in place of `cas hub pair`. The link and its QR
/// go back to that device alone: nothing reaches the supervisor's queue, and
/// the audit rows name the origin and scopes but never the link.
#[tokio::test]
async fn cas_b5c8_operator_device_mints_a_read_only_pairing_only_it_sees() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let fixture = ops_fixture(scopes);

    let (status, body) = fixture
        .call(
            "POST",
            COMMANDER_PAIR_URI,
            Some(serde_json::json!({"origin": "https://phone.example/", "scopes": read_only_wire()})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["url"].as_str().expect("the link").to_owned();
    assert!(url.starts_with("https://phone.example/#pair="), "{url}");
    assert_eq!(body["scopes"], read_only_wire(), "{body}");
    assert_eq!(body["origin"], "https://phone.example");
    let size = body["qr"]["size"].as_u64().expect("the QR size") as usize;
    assert_eq!(body["qr"]["modules"].as_str().unwrap().len(), size * size);

    // The link pairs a device, read-only.
    let token = url.split("#pair=").nth(1).unwrap().split('&').next().unwrap().to_owned();
    let device = fixture
        .auth
        .exchange_pairing(
            PairingExchange::test_fixture(token.clone(), "machine-test", "https://phone.example", Scope::default_read_only()),
            chrono::Utc::now(),
        )
        .expect("the minted link pairs a device");
    assert_eq!(device.scopes, Scope::default_read_only());

    assert!(fixture.queued().is_empty(), "the link is never queued to a supervisor");
    let audit = fixture.audit("operator_pair");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"]);
    let rows = serde_json::to_string(&audit).unwrap();
    assert!(rows.contains("https://phone.example") && rows.contains(&fixture.device_id), "{rows}");
    assert!(!rows.contains(&token) && !rows.contains("#pair="), "an audit row never carries the link: {rows}");
}

/// cas-b5c8: an origin the operator confirms in any spelling a URL accepts is
/// minted as the browser's `location.origin`, so the device that opens the
/// link pairs. The hub compares origins byte for byte.
#[tokio::test]
async fn cas_b5c8_pairing_mints_the_browser_origin_not_the_typed_spelling() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let fixture = ops_fixture(scopes);

    for (typed, browser) in [
        ("https://PHONE.example:443", "https://phone.example"),
        ("HTTP://Phone.Example:80/", "http://phone.example"),
        ("https://phone.example:8443", "https://phone.example:8443"),
    ] {
        let (status, body) = fixture
            .call("POST", COMMANDER_PAIR_URI, Some(serde_json::json!({"origin": typed, "scopes": read_only_wire()})))
            .await;
        assert_eq!(status, StatusCode::OK, "{typed}: {body}");
        assert_eq!(body["origin"], browser, "{typed}");
        let url = body["url"].as_str().expect("the link");
        assert!(url.starts_with(&format!("{browser}/#pair=")), "{typed}: {url}");
        let token = url.split("#pair=").nth(1).unwrap().split('&').next().unwrap().to_owned();
        fixture
            .auth
            .exchange_pairing(
                PairingExchange::test_fixture(token, "machine-test", browser, Scope::default_read_only()),
                chrono::Utc::now(),
            )
            .unwrap_or_else(|error| panic!("{typed}: the browser's own origin must pair: {error:?}"));
    }
}

/// cas-b5c8: the attestation is the device credential. An agent holds none, a
/// device without pane:input is refused, and a confirmed scope set wider than
/// read-only or an unusable origin mints nothing.
#[tokio::test]
async fn cas_b5c8_pairing_refuses_agents_and_unattested_or_wider_requests() {
    let valid = serde_json::json!({"origin": "https://phone.example", "scopes": read_only_wire()});

    // An agent has no device credential.
    let reader = ops_fixture(control_scopes());
    let bare = Request::builder()
        .method("POST")
        .uri(COMMANDER_PAIR_URI)
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .body(Body::from(valid.to_string()))
        .unwrap();
    assert_eq!(reader.app.clone().oneshot(bare).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    // A paired device without pane:input is not the operator's.
    let (status, response) = reader.call("POST", COMMANDER_PAIR_URI, Some(valid.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    assert_eq!(response["required_scope"], "pane:input");

    // The operator's device still cannot mint control scopes or a bad origin.
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let operator = ops_fixture(scopes);
    for body in [
        serde_json::json!({"origin": "https://phone.example", "scopes": ["machine-read", "session-read", "pane-read", "pane-input"]}),
        serde_json::json!({"origin": "https://phone.example", "scopes": ["machine-read"]}),
        serde_json::json!({"origin": "https://phone.example/path", "scopes": read_only_wire()}),
        serde_json::json!({"origin": "javascript:alert(1)", "scopes": read_only_wire()}),
    ] {
        let (status, response) = operator.call("POST", COMMANDER_PAIR_URI, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    }
    assert!(reader.audit("operator_pair").is_empty() && operator.audit("operator_pair").is_empty(), "nothing was attested, so nothing was audited");
}

/// factory:operate is a real scope in every spelling, and the one scope a
/// control device may grant itself besides session launch. factory:manage is
/// never self-granted.
#[tokio::test]
async fn scope_factory_operate_roundtrip() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    assert_eq!(Scope::parse("factory:operate").unwrap(), Scope::FactoryOperate);
    assert_eq!(Scope::parse("factory-operate").unwrap(), Scope::FactoryOperate);
    assert_eq!(Scope::FactoryOperate.as_str(), "factory:operate");
    assert_eq!(Scope::FactoryOperate.as_wire(), "factory-operate");

    let mut full_control = control_scopes();
    full_control.extend([Scope::PaneInput, Scope::PaneInterrupt]);
    let control = ops_fixture(full_control);
    let grant = |body: &'static str| {
        let fixture = &control;
        async move {
            fixture
                .call("POST", "/v1/auth/scopes", Some(serde_json::from_str(body).unwrap()))
                .await
        }
    };
    let (status, _) = grant(r#"{"add":["factory-manage"]}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "factory:manage is never self-granted");
    let (status, body) = grant(r#"{"add":["factory-operate"]}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["scopes"].as_array().unwrap().iter().any(|scope| scope == "factory:operate"
            || scope == "factory-operate"
            || scope == "FactoryOperate"),
        "{body}"
    );
    assert_eq!(control.audit("self_grant_factory_operate").len(), 1);
    let (status, _) = grant(r#"{"add":["factory-operate"]}"#).await;
    assert_eq!(status, StatusCode::OK, "granting again is idempotent");
    assert_eq!(control.audit("self_grant_factory_operate").len(), 1);

    // The granted scope is usable at once.
    control.add_open_epic();
    let (status, body) = control
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000031",
            "op": {"kind": "focus_epic", "epic_id": "cas-ops-epic"},
            "expected": {"epic_id": null},
        }))
        .await;
    assert_ne!(status, StatusCode::FORBIDDEN, "{body}");

    let read_only = ops_fixture(Scope::default_read_only());
    let (status, _) = read_only
        .call(
            "POST",
            "/v1/auth/scopes",
            Some(serde_json::json!({"add": ["factory-operate"]})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a read-only pairing cannot grant itself control");
}

/// cas-93d1: a `cas hub preview` origin reads live data, but its device holds
/// only read scopes, every mutation class is refused (including mutation
/// routes that name a read scope, self-grant and pane input), and the device
/// stops authenticating, refresh included, when the preview window ends. A
/// live-origin device on the same hub is unaffected.
#[tokio::test]
async fn preview_origin_reads_but_every_mutation_class_is_refused_until_its_window_ends_cas_93d1() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let until = now + Duration::hours(1);
    let every: std::collections::BTreeSet<Scope> = [
        Scope::MachineRead, Scope::SessionRead, Scope::SessionLaunch, Scope::PaneRead, Scope::PaneInput,
        Scope::MessageSend, Scope::PaneInterrupt, Scope::FactoryOperate, Scope::FactoryManage, Scope::HubAdmin,
    ].into_iter().collect();
    let pair = |origin: &str, preview: bool, scopes: std::collections::BTreeSet<Scope>| {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = if preview { auth.mint_preview_pairing(origin, Some("cas-93d1"), until, now) } else { auth.mint_pairing(origin, scopes.clone(), now) }.unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", origin, scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        auth.exchange_pairing(exchange, now).map(|credential| (signing, credential))
    };
    let preview = "http://127.0.0.1:4999";
    assert!(pair(preview, true, every.clone()).is_err(), "a preview invitation never yields a mutating scope");
    let (preview_key, preview_device) = pair(preview, true, Scope::default_read_only()).unwrap();
    let (live_key, live_device) = pair("https://controller.example", false, every.clone()).unwrap();
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth.clone());
    let headers = |key: &SigningKey, credential: &DeviceCredential, origin: &str, method: &str, at| {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("origin", origin.parse().unwrap());
        headers.insert("authorization", format!("DPoP {}", credential.credential).parse().unwrap());
        headers.insert("dpop", sign_dpop(key, &credential.credential, method, "/v1/probe", at, &uuid::Uuid::new_v4().to_string()).parse().unwrap());
        headers
    };
    let read = crate::hub::server::authorize(&state, HubAction::SessionRead, Scope::SessionRead, &headers(&preview_key, &preview_device, preview, "GET", now), "GET", "/v1/probe")
        .unwrap().unwrap();
    assert!(read.preview);
    assert_eq!(read.scopes, Scope::default_read_only());
    for scope in every.iter().copied() {
        assert!(crate::hub::server::authorize(&state, HubAction::Mutation, scope, &headers(&preview_key, &preview_device, preview, "POST", now), "POST", "/v1/probe").is_err(),
            "preview mutation with {scope:?} must be refused");
        assert!(crate::hub::server::authorize(&state, HubAction::Mutation, scope, &headers(&live_key, &live_device, "https://controller.example", "POST", now), "POST", "/v1/probe").is_ok(),
            "a live device holding {scope:?} is unaffected");
    }
    let input = ClientMessage::Input { pane_id: "worker-1".into(), data: b"x".to_vec() };
    assert!(!read.has(required_scope(&input).unwrap()), "pane input over the socket needs a scope the preview never holds");
    assert!(auth.grant_own_scope(&read, Scope::SessionLaunch, now).is_err());
    // The window ends: no authentication, and no refresh that extends it.
    let after = until + Duration::seconds(1);
    let authenticate = |key: &SigningKey, credential: &DeviceCredential, origin: &str, jti: &str| auth.authenticate_dpop(
        &format!("DPoP {}", credential.credential), &sign_dpop(key, &credential.credential, "GET", "/v1/probe", after, jti), origin, "GET", "/v1/probe", after);
    assert!(authenticate(&preview_key, &preview_device, preview, "preview-after").is_err());
    let refresh = sign_dpop(&preview_key, &preview_device.credential, "POST", "/v1/auth/refresh", after, "refresh-after-preview");
    assert!(auth.refresh_device_credential(&format!("DPoP {}", preview_device.credential), &refresh, preview, "POST", "/v1/auth/refresh", after).is_err());
    assert!(authenticate(&live_key, &live_device, "https://controller.example", "live-after").is_ok());
    // Commander links the parked task to the preview only while it runs.
    assert_eq!(auth.live_previews(now).unwrap().iter().map(|window| (window.origin.as_str(), window.task.as_deref())).collect::<Vec<_>>(), [(preview, Some("cas-93d1"))]);
    assert!(auth.live_previews(after).unwrap().is_empty());
}
