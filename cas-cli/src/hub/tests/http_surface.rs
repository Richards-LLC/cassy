use super::*;

/// cas-0b3d: a paired browser's usage post is kept under its device, a
/// repeat replaces rather than adds, and a batch with one bad row is refused.
#[tokio::test]
async fn commander_usage_post_is_device_keyed_idempotent_and_validated() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), Utc::now()).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, Utc::now()).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let post = |body: String| Request::post("/v1/usage")
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .header("authorization", format!("DPoP {}", credential.credential))
        .header("dpop", sign_dpop(&signing, &credential.credential, "POST", "/v1/usage", Utc::now(), &uuid::Uuid::new_v4().to_string()))
        .body(Body::from(body)).unwrap();
    let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
    let row = |action: &str, journey: &str, count: u64| serde_json::json!({"day": today, "action": action, "journey": journey, "count": count});
    let batch = serde_json::json!({"entries": [row("reply.typed", "HUB-J5", 3)]}).to_string();
    for _ in 0..2 {
        assert_eq!(app.clone().oneshot(post(batch.clone())).await.unwrap().status(), StatusCode::OK);
    }
    let bad = serde_json::json!({"entries": [row("reply.typed", "HUB-J5", 9), row("Reply typed", "HUB-J5", 1)]}).to_string();
    let refused = app.clone().oneshot(post(bad)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let ledger = crate::hub::usage::read_ledger(&root).unwrap().unwrap();
    assert_eq!(ledger.devices.keys().collect::<Vec<_>>(), vec![&credential.device_id]);
    assert_eq!(crate::hub::usage::journey_totals(&ledger, Utc::now().date_naive(), 1).get("HUB-J5"), Some(&3));
    let unsigned = Request::post("/v1/usage").header("origin", "https://controller.example")
        .header("content-type", "application/json").body(Body::from(batch)).unwrap();
    assert_eq!(app.oneshot(unsigned).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn h1_origin_01_pre_auth_exposes_health_only_and_rejects_mutations() {
    let auth = PreAuthAuthorizer;

    assert!(auth.authorize(&HubRequest::health()).is_allowed());
    assert!(auth.authorize(&HubRequest::sessions(None)).is_denied());
    assert!(
        auth.authorize(&HubRequest::sessions(Some("https://evil.example")))
            .is_denied()
    );
    assert!(
        auth.authorize(&HubRequest::mutation(Some("http://127.0.0.1:4173")))
            .is_denied()
    );

    let health = HealthResponse::ready();
    let json = serde_json::to_value(health).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["ready"], true);
    assert_eq!(json["build"], cas_types::CAS_VERSION);
    assert_eq!(json.as_object().unwrap().len(), 3);
}

#[test]
fn h1_tls_02_plaintext_control_is_loopback_only() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4173);
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 10, 22)), 4173);

    assert!(validate_control_bind(loopback, TransportSecurity::Plaintext).is_ok());
    assert!(validate_control_bind(lan, TransportSecurity::Plaintext).is_err());
    assert!(validate_control_bind(lan, TransportSecurity::Tls13).is_ok());
    assert!(
        validate_control_bind(lan, TransportSecurity::TrustedLoopbackTlsProxy).is_err(),
        "a loopback TLS proxy never authorizes a non-loopback hub listener"
    );
}

#[test]
fn h1_machine_identity_is_stable_on_disk() {
    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let store = MachineIdentityStore::new(&state_dir);

    let first = store.load_or_create().unwrap();
    let second = store.load_or_create().unwrap();

    assert_eq!(first, second);
    assert!(!first.id.is_empty());
    assert_eq!(
        std::fs::read_to_string(state_dir.join("machine-id")).unwrap(),
        first.id
    );
}

#[tokio::test]
async fn h1_http_surface_is_real_and_origin_authorized() {
    let source = RecordingReadModel::with_sessions(vec![fixture_session("factory-a")]);
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(source.clone()),
        Arc::new(ExactOriginReadAuthorizer("http://127.0.0.1:4173")),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    );
    let app = router(state);

    let health = app
        .clone()
        .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert!(!health.headers().contains_key("access-control-allow-origin"));
    let health: serde_json::Value =
        serde_json::from_slice(&to_bytes(health.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        health,
        serde_json::json!({"schema_version": 1, "ready": true, "build": cas_types::CAS_VERSION})
    );

    let favicon = app
        .clone()
        .oneshot(
            Request::get("/commander/favicon.svg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(favicon.status(), StatusCode::OK);
    assert_eq!(favicon.headers()["content-type"], "image/svg+xml");
    assert!(
        to_bytes(favicon.into_body(), usize::MAX)
            .await
            .unwrap()
            .starts_with(b"<svg")
    );

    // cas-8951: every icon and the manifest index.html links is served.
    for (uri, content_type, magic) in [
        ("/commander/favicon-16.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/favicon-32.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/apple-touch-icon.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-192.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-512.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-maskable-192.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-maskable-512.png", "image/png", &b"\x89PNG"[..]),
        (
            "/commander/manifest.webmanifest",
            "application/manifest+json",
            &b"{"[..],
        ),
        (
            "/commander/cassy-tokens.css",
            "text/css; charset=utf-8",
            &b"/* Cassy Cloud design tokens"[..],
        ),
        // cas-4427: Commander's own UI and mono faces, self-hosted.
        ("/commander/inter.woff2", "font/woff2", &b"wOF2"[..]),
        ("/commander/jetbrains-mono.woff2", "font/woff2", &b"wOF2"[..]),
    ] {
        let asset = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK, "{uri}");
        assert_eq!(asset.headers()["content-type"], content_type, "{uri}");
        assert!(
            to_bytes(asset.into_body(), usize::MAX)
                .await
                .unwrap()
                .starts_with(magic),
            "{uri}"
        );
    }

    // cas-397a: built lazy chunks use the same router as fixed assets. The
    // compile-time fixtures are excluded from production binaries.
    for (uri, status, mime, cache, body) in [
        ("/commander/chunk-test-Ab12_cd3.js", StatusCode::OK, Some("text/javascript; charset=utf-8"), Some("public, max-age=31536000, immutable"), Some(&b"export const fixture = true;\n"[..])),
        ("/commander/chunk-test-Ab1-_cd3.css", StatusCode::OK, Some("text/css; charset=utf-8"), Some("public, max-age=31536000, immutable"), Some(&b".fixture { color: red; }\n"[..])),
        ("/commander/app.js", StatusCode::OK, Some("text/javascript; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/", StatusCode::OK, Some("text/html; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/theme-specimen.html?colourway=moss", StatusCode::OK, Some("text/html; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/chunk-missing-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js.map", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.html", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.JS", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js/extra", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/../chunk-test-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test..-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/%63hunk-test-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3%2Ejs", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js%00", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js%2Fextra", StatusCode::NOT_FOUND, None, None, None),
    ] {
        let response = app.clone().oneshot(Request::get(uri)
            .header("content-type", "text/html") // Request MIME never controls the response.
            .body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), status, "{uri}");
        if let Some(mime) = mime {
            assert_eq!(response.headers()["content-type"], mime, "{uri}");
        }
        if let Some(cache) = cache {
            assert_eq!(response.headers()["cache-control"], cache, "{uri}");
        } else {
            assert!(!response.headers().contains_key("cache-control"), "{uri}");
        }
        if let Some(body) = body {
            assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap(), body, "{uri}");
        }
    }

    let denied = app
        .clone()
        .oneshot(Request::get("/v1/sessions").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        source.read_count(),
        0,
        "denied reads never touch session state"
    );

    for uri in ["/v1/projects", "/v1/projects/browse?root=missing", "/v1/launch/profiles"] {
        let denied = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(source.read_count(), 0);

    let denied_launch = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","profile":"main"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(denied_launch.status(), StatusCode::UNAUTHORIZED);

    let allowed = app
        .oneshot(
            Request::get("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(allowed.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["sessions"][0]["name"], "factory-a");
    assert_eq!(body["sessions"][0]["liveness"], "live");
    assert_eq!(source.read_count(), 1);
}

#[tokio::test]
async fn catalog_failures_preserve_cors_for_authorized_reads() {
    #[derive(Clone)]
    struct FailedCatalog;
    impl SessionReadModel for FailedCatalog {
        fn list_sessions(&self) -> anyhow::Result<Vec<HubSession>> {
            anyhow::bail!("catalog unavailable")
        }
    }

    let origin = "http://127.0.0.1:4173";
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(FailedCatalog),
        Arc::new(ExactOriginReadAuthorizer(origin)),
        MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    ));
    for uri in ["/v1/projects", "/v1/sessions"] {
        let request = Request::get(uri).header("origin", origin).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()["access-control-allow-origin"], origin);
        assert_eq!(response.headers()["vary"], "Origin");
    }
}

#[tokio::test]
async fn h4_health_cors_allows_unpaired_trusted_origins_and_preserves_paired_origins() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    assert!(!Scope::default_read_only().contains(&Scope::SessionLaunch));
    let invitation = auth
        .mint_pairing("http://127.0.0.1:4173", Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "http://127.0.0.1:4173",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session(
                "factory-a",
            )])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone())
        .with_effective_origin("http://127.0.0.1:4173"),
    );
    let authorization = format!("DPoP {}", credential.credential);
    let health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "http://127.0.0.1:4173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        health.headers()["access-control-allow-origin"],
        "http://127.0.0.1:4173"
    );
    assert_eq!(health.headers()["vary"], "Origin");
    let unpaired_trusted_health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "https://hub.petrastella.io")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unpaired_trusted_health.status(), StatusCode::OK);
    assert_eq!(
        unpaired_trusted_health.headers()["access-control-allow-origin"],
        "https://hub.petrastella.io"
    );
    assert_eq!(unpaired_trusted_health.headers()["vary"], "Origin");
    let unpaired_health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !unpaired_health
            .headers()
            .contains_key("access-control-allow-origin")
    );
    let health_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/v1/health")
                .header("origin", "https://hub.petrastella.io")
                .header("access-control-request-method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        health_preflight.headers()["access-control-allow-origin"],
        "https://hub.petrastella.io"
    );
    assert_eq!(health_preflight.headers()["vary"], "Origin");
    let next_proof_id = std::cell::Cell::new(1u128);
    let proof = |method: &str, uri: &str| {
        let proof_id = next_proof_id.get();
        next_proof_id.set(proof_id + 1);
        sign_dpop(
            &signing,
            &credential.credential,
            method,
            uri,
            now,
            &uuid::Uuid::from_u128(proof_id).to_string(),
        )
    };

    let allowed = app
        .clone()
        .oneshot(
            Request::get("/v1/sessions")
                .header("host", "127.0.0.1:4173")
                .header("sec-fetch-site", "same-origin")
                .header("authorization", &authorization)
                .header("dpop", proof("GET", "/v1/sessions"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);

    let launch_denied = app
        .clone()
        .oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", &authorization)
                .header("dpop", proof("POST", "/v1/sessions"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(launch_denied.status(), StatusCode::FORBIDDEN);

    // cas-55a4: ending a session needs factory:manage, which a read-only
    // pairing does not hold; the refusal names the scope.
    let end_denied = app
        .clone()
        .oneshot(
            Request::delete("/v1/sessions/factory-a")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", &authorization)
                .header("dpop", proof("DELETE", "/v1/sessions/factory-a"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(end_denied.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(end_denied.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["required_scope"], "factory:manage");

    let extra_args = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("origin", "http://127.0.0.1:4173")
            .header("authorization", &authorization)
            .header("dpop", proof("POST", "/v1/sessions"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","args":["--cwd","/tmp/other"]}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(extra_args.status(), StatusCode::UNPROCESSABLE_ENTITY);

    for (site, host) in [
        (None, "127.0.0.1:4173"),
        (Some("cross-site"), "127.0.0.1:4173"),
        (Some("same-origin"), "127.0.0.1:9999"),
    ] {
        let mut request = Request::get("/v1/sessions")
            .header("host", host)
            .header("authorization", &authorization)
            .header("dpop", proof("GET", "/v1/sessions"));
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        assert_eq!(
            app.clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    let mutation = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/websocket-ticket")
                .header("host", "127.0.0.1:4173")
                .header("sec-fetch-site", "same-origin")
                .header("authorization", authorization)
                .header("dpop", proof("POST", "/v1/auth/websocket-ticket"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"session":"factory-a"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mutation.status(), StatusCode::UNAUTHORIZED);
    assert!(
        std::fs::read_to_string(temp.path().join("hub/audit.jsonl"))
            .unwrap()
            .contains("dpop_auth"),
        "the accepted real-browser read reaches DPoP verification and audit"
    );

    let launch_scopes: std::collections::BTreeSet<Scope> = [Scope::MachineRead, Scope::SessionLaunch].into_iter().collect();
    let invitation = auth
        .mint_pairing("http://127.0.0.1:4173", launch_scopes.clone(), Utc::now())
        .unwrap();
    let mut launch_exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "http://127.0.0.1:4173",
        launch_scopes,
    );
    launch_exchange.public_key_jwk = public_jwk(&signing);
    let launch_credential = auth.exchange_pairing(launch_exchange, Utc::now()).unwrap();
    let before_revoke = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("origin", "http://127.0.0.1:4173")
            .header("authorization", format!("DPoP {}", launch_credential.credential))
            .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"bogus"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(before_revoke.status(), StatusCode::BAD_REQUEST);
    for body in [
        r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude; echo unsafe"}"#,
        r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","name":"../escape"}"#,
    ] {
        let refused = app.clone().oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", format!("DPoP {}", launch_credential.credential))
                .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        ).await.unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    }
    auth.revoke_device(&launch_credential.device_id, chrono::Utc::now())
        .unwrap();
    let revoked_launch = app
        .oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", format!("DPoP {}", launch_credential.credential))
                .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_launch.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn h4_csp_03_commander_assets_are_self_hosted_and_strictly_sandboxed() {
    let events = MachineEventBus::new(4);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()),
        events,
    );
    let app = router(state);
    let response = app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    // Owned: the body is consumed below, and the CSP is still checked after.
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    for required in [
        "default-src 'none'",
        "script-src 'self';",
        "style-src 'self'",
        "object-src 'none'",
        "base-uri 'none'",
        "frame-ancestors 'none'",
        "form-action 'none'",
        "worker-src 'self'",
        "media-src 'self'",
        "img-src 'self' data:",
        // cas-3aff: Commander may frame a paired machine's sandboxed page.
        "frame-src 'self' https: http://127.0.0.1:*;",
    ] {
        assert!(csp.contains(required), "missing CSP directive {required}");
    }
    // pin: Native media and workers receive only these exact CSP sources.
    for (directive, expected) in [("img-src", "img-src 'self' data: blob:"),
        ("media-src", "media-src 'self'"), ("worker-src", "worker-src 'self'")] {
        let value = csp.split(';').map(str::trim)
            .find(|value| value.starts_with(&format!("{directive} "))).unwrap();
        assert_eq!(value, expected);
    }
    assert!(!csp.contains("'unsafe-inline'"));
    assert!(!csp.contains("'unsafe-eval'"));
    // cas-f285: Commander runs no WebAssembly terminal, so the CSP grants none.
    assert!(!csp.contains("wasm-unsafe-eval"));
    assert!(csp.contains("http://127.0.0.1:*"));
    assert!(csp.contains("ws://127.0.0.1:*"));
    assert!(!csp.contains(" http: "));
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("/commander/app.js"));
    let relay_metadata =
        "name=\"cas-pairing-relay-origin\" content=\"https://petra-stella-cloud.vercel.app\"";
    assert!(html.contains(relay_metadata));
    // cas-9b7d: the cloud operator inbox is the second reviewed origin. Its
    // API is named exactly in connect-src (production, /api/operator/ only).
    let inbox_metadata =
        "name=\"cas-operator-inbox-origin\" content=\"https://petra-stella-cloud.vercel.app\"";
    assert!(html.contains(inbox_metadata));
    assert_eq!(
        csp.matches(crate::hub::server::OPERATOR_INBOX_CSP_SOURCE).count(),
        1,
        "the operator inbox API source is pinned once in connect-src: {csp}"
    );
    let connect_src = csp
        .split(';')
        .map(str::trim)
        .find(|directive| directive.starts_with("connect-src "))
        .expect("connect-src directive");
    assert_eq!(
        connect_src,
        "connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* https://petra-stella-cloud.vercel.app/api/operator/",
        "connect-src names exactly the reviewed sources"
    );
    assert!(
        !html
            .replacen(relay_metadata, "", 1)
            .replacen(inbox_metadata, "", 1)
            .contains("https://"),
        "the reviewed pairing relay and operator inbox must be the embedded page's only external origins"
    );
    assert!(!html.contains("<script>"), "inline scripts are forbidden");

    let relay_response = app
        .oneshot(
            Request::post("/api/hub/pairing/requests")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        relay_response.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "the controller hub must not grow a pairing relay or control proxy"
    );
}

#[tokio::test]
async fn h0_tls_hsts_policy_is_bound_to_server_transport_not_client_headers() {
    let state = || {
        let events = MachineEventBus::new(4);
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(4), events.clone()),
            events,
        )
    };
    let spoofed_plaintext = router(state())
        .oneshot(
            Request::get("/")
                .header("host", "machine.tail.example")
                .header("forwarded", "proto=https;host=machine.tail.example")
                .header("x-forwarded-proto", "https")
                .header("x-forwarded-host", "machine.tail.example")
                .header("tailscale-user-login", "spoof@example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spoofed_plaintext.status(), StatusCode::OK);
    assert!(
        !spoofed_plaintext
            .headers()
            .contains_key("strict-transport-security"),
        "client-controlled proxy and identity headers cannot opt plaintext into HSTS"
    );

    let tls_response =
        router(state().with_response_transport(TransportSecurity::TrustedLoopbackTlsProxy))
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
    assert_eq!(tls_response.status(), StatusCode::OK);
    let headers = tls_response.headers();
    assert_eq!(
        headers.get_all("strict-transport-security").iter().count(),
        1
    );
    assert_eq!(headers["strict-transport-security"], "max-age=31536000");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
}

#[test]
fn h1_runtime_state_is_single_instance_and_round_trips() {
    let temp = private_tempdir();
    let paths = HubRuntimePaths::new(temp.path().join("hub"));
    let first_lock = paths.acquire_instance_lock().unwrap();
    assert!(paths.acquire_instance_lock().is_err());
    let owner = paths.read_lock_owner().unwrap();
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.phase, "starting");

    let record = HubProcessRecord {
        pid: std::process::id(),
        sid: None,
        pgid: None,
        bind: "127.0.0.1".into(),
        port: 4173,
        version: cas_types::CAS_VERSION.into(),
        started_at: "2026-08-09T00:00:00Z".into(),
        cgroup: None,
        launched_by: None,
        launched_at: None,
        public_url: None,
        tailscale_serve_port: None,
        tailscale_cli: None,
        tailscale_serve_target: None,
        transport_warning: None,
        nofile_limit: None,
        kernel_assigned_port: false,
    };
    paths.write_process_record(&record).unwrap();
    assert_eq!(paths.read_process_record().unwrap(), record);

    drop(first_lock);
    assert!(paths.read_lock_owner().is_none());
    assert!(paths.acquire_instance_lock().is_ok());
}

/// A read model whose reads park until the test opens the gate, standing in for
/// the SQLite stall (cas-e335) that pinned every Tokio worker of a macOS hub.
#[derive(Clone)]
struct StalledReadModel {
    gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    entered: Arc<std::sync::atomic::AtomicUsize>,
}

impl StalledReadModel {
    fn new() -> Self {
        Self {
            gate: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn release(&self) {
        let (open, wake) = &*self.gate;
        *open.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        wake.notify_all();
    }

    fn entered(&self) -> usize {
        self.entered.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn wait_until_entered(&self) -> bool {
        let (open, wake) = &*self.gate;
        let guard = open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (_guard, _) = wake.wait_timeout_while(guard, std::time::Duration::from_secs(5), |_| self.entered() == 0).unwrap();
        self.entered() > 0
    }
}

impl SessionReadModel for StalledReadModel {
    fn list_sessions(&self) -> anyhow::Result<Vec<HubSession>> {
        self.entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (open, wake) = &*self.gate;
        let mut guard = open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        wake.notify_all();
        while !*guard {
            guard = wake
                .wait(guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        Ok(vec![fixture_session("factory-a")])
    }
}

/// Plain-socket `/v1/health` probe that needs nothing from the Tokio runtime
/// under test, so it still reports when every runtime worker is pinned.
fn probe_health_blocking(address: SocketAddr) -> std::result::Result<(), String> {
    use std::io::{Read, Write};

    let timeout = std::time::Duration::from_secs(3);
    let mut stream = std::net::TcpStream::connect_timeout(&address, timeout)
        .map_err(|error| format!("connect: {error}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("read timeout: {error}"))?;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .map_err(|error| format!("write: {error}"))?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| format!("no /v1/health answer within {timeout:?}: {error}"))?;
    let response = String::from_utf8_lossy(&response);
    if response.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(format!(
            "unexpected /v1/health answer: {}",
            response.lines().next().unwrap_or_default()
        ))
    }
}

/// cas-e335 regression: a stalled session read must not take `/v1/health`
/// down with it. Before the fix `SessionCatalog::list` ran the synchronous read
/// model inline on the async worker, so as many stalled reads as there are
/// workers (the once-a-second catalog poller plus `/v1/sessions` reads) left
/// the hub alive, holding `hub.lock`, and unable to answer health. The body
/// deliberately blocks its own thread with std primitives: nothing here may
/// depend on a runtime worker being free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e335_health_answers_while_session_reads_are_stalled() {
    let read_model = StalledReadModel::new();
    let catalog = SessionCatalog::new(read_model.clone());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        catalog.clone(),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hub = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Each reader signals only after its actual catalog future is pending.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let catalog = catalog.clone();
            let ready = ready_tx.clone();
            tokio::spawn(async move {
                let read = catalog.list();
                futures_util::pin_mut!(read);
                assert!(futures_util::poll!(read.as_mut()).is_pending());
                ready.send(()).unwrap();
                read.await
            })
        })
        .collect();
    drop(ready_tx);
    let readers_pending = (0..4).all(|_| ready_rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok());
    let read_entered = read_model.wait_until_entered();

    let health = std::thread::spawn(move || probe_health_blocking(address))
        .join()
        .expect("health probe thread");
    let reads_started = read_model.entered();

    // Always unstall before asserting so a failure cannot hang the test.
    read_model.release();
    let outcomes = futures_util::future::join_all(readers).await;
    hub.abort();

    assert!(readers_pending && read_entered, "the catalog readers must be blocked before the probe");
    health.expect("/v1/health must answer while session reads are stalled");
    assert_eq!(
        reads_started, 1,
        "concurrent catalog callers share one in-flight read"
    );
    for outcome in outcomes {
        assert_eq!(
            outcome.expect("reader task").expect("catalog read").len(),
            1
        );
    }

    // A finished read is never reused: the next call reads again.
    assert_eq!(catalog.list().await.unwrap().len(), 1);
    assert_eq!(read_model.entered(), 2);
}

/// cas-b01a: Commander's "Restart hub" is an operator mutation. A pairing
/// without factory:manage is refused and restarts nothing.
#[tokio::test]
async fn machine_restart_needs_factory_manage_and_restarts_the_hub_once() {
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let origin = "http://127.0.0.1:4173";
    let mut manage = Scope::default_read_only();
    manage.insert(Scope::FactoryManage);
    for (scopes, status, restarts) in [
        (Scope::default_read_only(), StatusCode::FORBIDDEN, 0),
        (manage, StatusCode::ACCEPTED, 1),
    ] {
        let temp = private_tempdir();
        let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
        let now = chrono::Utc::now();
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth.mint_pairing(origin, scopes.clone(), now).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", origin, scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        let source = RecordingReadModel::with_sessions(vec![]);
        let events = MachineEventBus::new(16);
        let app = router(
            HubState::new(
                SessionCatalog::new(source.clone()),
                Arc::new(PreAuthAuthorizer),
                MachineIdentity { id: "machine-test".into() },
                DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
                events,
            )
            .with_auth(auth.clone())
            .with_effective_origin(origin),
        );
        let response = app
            .oneshot(
                Request::post("/v1/machine/restart")
                    .header("origin", origin)
                    .header("authorization", format!("DPoP {}", credential.credential))
                    .header("dpop", sign_dpop(&signing, &credential.credential, "POST", "/v1/machine/restart", now, &uuid::Uuid::new_v4().to_string()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(source.restart_count(), restarts);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
        if status == StatusCode::FORBIDDEN {
            assert_eq!(body["error"], "scope_denied");
            assert_eq!(body["required_scope"], "factory:manage");
        }
    }
}

/// cas-b01a: the restart runs the installed binary's own lifecycle command at
/// the address the hub already serves.
#[test]
fn hub_restart_command_runs_the_installed_binary_at_the_recorded_address() {
    let command = crate::hub::hub_restart_command(std::path::Path::new("/opt/cas/bin/cas"), "127.0.0.1", 4317);
    assert_eq!(command.get_program(), "/opt/cas/bin/cas");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["hub", "restart", "--bind", "127.0.0.1", "--port", "4317"]
    );
}
