use super::*;

/// cas-0625: a theme's scene opens only through a DPoP-minted ticket, runs
/// script in a sandbox that grants nothing else, is framed by the minting
/// origin alone, and closes when the minting device is revoked.
#[tokio::test]
async fn theme_scene_is_ticketed_and_served_in_a_script_only_sandbox() {
    use crate::theme::store::{Author, Intent, ThemeChoice, ThemeStore};
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let spec: crate::theme::ThemeSpec = serde_json::from_value(serde_json::json!({
        "name": "Gusts", "seeds": {"canvas": "#E4EBF1", "accent": "#2F6A9A"},
        "scene": "<!doctype html><title>scene</title>",
    })).unwrap();
    let theme = crate::theme::solve(&spec).unwrap().theme;
    let id = ThemeChoice::Custom(theme.clone()).id();
    let store = ThemeStore::new(&f.hub_root);
    store.set(ThemeChoice::Custom(theme), Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
    // The scene's theme is now history, not current; a colourway has no scene.
    store.set(ThemeChoice::Colourway("moss".into()), Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
    let colourway = ThemeChoice::Colourway("moss".into()).id();
    let get = |path: String| f.app.clone().oneshot(Request::get(path).header("sec-fetch-dest", "iframe").body(Body::empty()).unwrap());

    let unsigned = f.app.clone().oneshot(Request::post(format!("/v1/theme/scene/{id}"))
        .header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED, "minting needs DPoP");
    for refused in [colourway.as_str(), "0000000000000000"] {
        let (status, _) = f.call("POST", &format!("/v1/theme/scene/{refused}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{refused} has no scene");
    }
    let (status, minted) = f.call("POST", &format!("/v1/theme/scene/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let url = minted["url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("/v1/scenes/") && url.ends_with(&format!("/{id}/wrapper")) && url.len() > "/v1/scenes/".len() + 40, "{url}");

    assert_eq!(f.app.clone().oneshot(Request::get(&url).body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::NOT_FOUND, "direct wrapper loads are refused");
    let wrapper = get(url.clone()).await.unwrap();
    assert_eq!(wrapper.status(), StatusCode::OK);
    assert_eq!(wrapper.headers()["content-security-policy"], crate::hub::visual_pages::scene_wrapper_csp("https://controller.example"));
    assert!(!wrapper.headers().contains_key("x-frame-options"));
    assert_eq!(to_bytes(wrapper.into_body(), usize::MAX).await.unwrap(), crate::hub::visual_pages::scene_wrapper().as_bytes());
    let scene_url = url.strip_suffix("wrapper").unwrap().to_owned() + "scene";
    let response = get(scene_url.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers["content-security-policy"],
        "sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example 'self'"
    );
    assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(headers["cache-control"].to_str().unwrap().contains("no-store"));
    assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
    assert!(!headers.contains_key("access-control-allow-origin"), "no origin may read a scene by script");
    assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap(), b"<!doctype html><title>scene</title>".as_slice());

    // The ticket opens that scene alone, and no visual-reply page.
    for path in [url.replace(&id, "0000000000000000"), url.replace(&id, &colourway), url.replace("/v1/scenes/", "/v1/pages/"), format!("/v1/scenes/not-a-ticket/{id}/wrapper"), format!("/v1/scenes/not-a-ticket/{id}/scene")] {
        let response = get(path.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{path}");
    }

    // Revoking the minting device closes the scene it opened.
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    for path in [url, scene_url] {
        assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
}

/// cas-3aff: a visual reply page opens only through a DPoP-minted ticket for
/// committed HTML in the session's thread, under a sandbox policy framed by the
/// minting origin alone, and serves only the page and passive sibling assets
/// through the shared session artifact path.
#[tokio::test]
async fn visual_reply_page_is_ticketed_sandboxed_and_serves_only_passive_assets() {
    use cas_store::{NewArtifact, SqliteArtifactStore};
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let upstream = wiremock::MockServer::start().await;
    let artifacts = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    for (id, mime, session) in [
        ("art-page", "text/html", OPS_SESSION),
        ("art-chart", "image/png", OPS_SESSION),
        ("art-diagram", "image/svg+xml", OPS_SESSION),
        ("art-other-page", "text/html", OPS_SESSION),
        ("art-data", "application/json", OPS_SESSION),
        ("art-foreign", "image/png", "another-session"),
    ] {
        artifacts.record_local(&NewArtifact {
            id: id.into(), task_id: OPS_TASK.into(), name: id.into(),
            mime: mime.into(), size_bytes: 6, sha256: "a".repeat(64),
        }).unwrap();
        artifacts.mark_uploaded(id, &format!("cloud-{id}")).unwrap();
        artifacts.mark_committed(id, None).unwrap();
        let row = queue.enqueue_with_session("supervisor", "operator", "report", session).unwrap();
        queue.stamp_operator_reply(row, "status", &[cas_types::ArtifactRef {
            artifact_id: id.into(), name: id.into(), mime: mime.into(), size_bytes: 6, sha256: "a".repeat(64),
        }]).unwrap();
    }
    let mut candidate = fixture_session(OPS_SESSION);
    candidate.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
    let events = MachineEventBus::new(4);
    f.app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![candidate])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()), events,
    ).with_auth(f.auth.clone()).with_artifact_cloud_client(
        crate::artifacts::cloud::ArtifactUploadClient::new(&upstream.uri(), "fixture-cloud-token"),
    ));
    let blob_origin = upstream.uri();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/api/artifacts/"))
        .respond_with(move |request: &wiremock::Request| {
            let id = request.url.path().split('/').nth(3).unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": id, "url": format!("{blob_origin}/blob/{id}"),
                "expires_at": (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
            }))
        }).mount(&upstream).await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/blob/"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"<h1></h1>"[..6].to_vec()))
        .mount(&upstream).await;
    let get = |path: String, origin: Option<&str>| {
        let request = Request::get(path);
        let request = match origin { Some(origin) => request.header("origin", origin), None => request };
        f.app.clone().oneshot(request.body(Body::empty()).unwrap())
    };

    let unsigned = f.app.clone().oneshot(Request::post(format!("/v1/sessions/{OPS_SESSION}/artifacts/art-page/page"))
        .header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED, "minting needs DPoP");
    for refused in ["art-chart", "art-missing", "art-foreign"] {
        let (status, _) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/{refused}/page"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{refused} is not an HTML page in this thread");
    }
    let (status, minted) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/art-page/page"), None).await;
    assert_eq!(status, StatusCode::OK);
    let page_url = minted["url"].as_str().unwrap().to_owned();
    let ticket_root = page_url.strip_suffix("art-page").unwrap().to_owned();
    assert!(ticket_root.starts_with("/v1/pages/") && ticket_root.len() > "/v1/pages/".len() + 40, "{page_url}");
    assert!(upstream.received_requests().await.unwrap().is_empty(), "minting never fetches the page");

    let expected_csp = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self' data:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example";
    for (path, mime) in [(page_url.clone(), "text/html"), (format!("{ticket_root}art-chart"), "image/png")] {
        let response = get(path.clone(), Some("null")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers();
        assert_eq!(headers["content-security-policy"], expected_csp, "{path}");
        assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
        assert_eq!(headers["content-type"], mime);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert!(headers["cache-control"].to_str().unwrap().contains("no-store"));
        assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
        assert!(!headers.contains_key("access-control-allow-origin"), "no origin may read a page by script");
    }
    // cas-a473: an SVG sibling, a document when opened alone, also keeps the
    // media route's own sandbox beside the page policy.
    let svg = get(format!("{ticket_root}art-diagram"), None).await.unwrap();
    assert_eq!(svg.status(), StatusCode::OK);
    let policies: Vec<_> = svg.headers().get_all("content-security-policy").iter().map(|value| value.to_str().unwrap().to_owned()).collect();
    assert_eq!(policies, [expected_csp, "default-src 'none'; sandbox"]);

    // A second page, JSON, another session's file, a missing artifact and an
    // unknown ticket are refused under Commander's own strict policy.
    for path in [
        format!("{ticket_root}art-other-page"),
        format!("{ticket_root}art-data"),
        format!("{ticket_root}art-foreign"),
        format!("{ticket_root}art-missing"),
        "/v1/pages/not-a-ticket/art-page".to_owned(),
    ] {
        let response = get(path.clone(), None).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{path}");
        assert!(response.headers()["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"), "{path}");
    }

    // Revoking the minting device closes the page it opened.
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    assert_ne!(get(page_url, None).await.unwrap().status(), StatusCode::OK);
}

#[cfg(unix)]
#[tokio::test]
async fn paired_session_previews_only_its_intact_local_publication() {
    use crate::artifacts::{PublishContext, paths::PublishRoots, publish};
    use cas_store::SqliteArtifactStore;

    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let artifacts_root = f._temp.path().join("artifacts");
    std::fs::write(
        f.cas_dir.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", artifacts_root.to_str().unwrap()),
    ).unwrap();
    let roots = PublishRoots::new(&f.cas_dir, &artifacts_root, OPS_TASK);
    let source = roots.task_artifacts_dir.join("screenshots/evidence.png");
    let png = include_bytes!("../../../../hub-web/e2e/media/evidence.png");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, png).unwrap();
    let store = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let outcome = publish(&PublishContext {
        store: &store,
        roots,
        task_id: OPS_TASK.into(),
        cloud: None,
    }, &source).unwrap();
    assert_eq!(outcome.artifact.status, "local");
    assert!(outcome.artifact.cloud_artifact_id.is_none());
    let id = &outcome.artifact.id;

    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    let row = queue.enqueue_with_session("supervisor", "operator", "media", OPS_SESSION).unwrap();
    queue.stamp_operator_reply(row, "status", &[outcome.artifact_ref()]).unwrap();
    let sessions = [OPS_SESSION, "another-session"].map(|name| {
        let mut session = fixture_session(name);
        session.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
        session
    });
    f.app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(sessions.to_vec())),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), f.events.clone()),
        f.events.clone(),
    ).with_auth(f.auth.clone()).with_effective_origin("https://controller.example"));

    let ticket_route = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/ticket");
    let foreign_ticket = format!("/v1/sessions/another-session/artifacts/{id}/ticket");
    assert_eq!(f.call("POST", &foreign_ticket, None).await.0, StatusCode::NOT_FOUND);
    let (status, ticket) = f.call("POST", &ticket_route, None).await;
    assert_eq!(status, StatusCode::OK);
    let content = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content?t={}", ticket["ticket"].as_str().unwrap());
    let fetch = || f.app.clone().oneshot(Request::get(content.as_str()).body(Body::empty()).unwrap());
    let response = fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(&to_bytes(response.into_body(), png.len()).await.unwrap()[..], &png[..]);

    let mut changed = png.to_vec();
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&source, changed).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
    std::fs::remove_file(&source).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
    let foreign = f._temp.path().join("not-in-artifacts.png");
    std::fs::write(&foreign, png).unwrap();
    std::os::unix::fs::symlink(&foreign, &source).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
}

/// Media elements need reusable, narrowly scoped capabilities instead of a
/// pairing credential in a URL (cas-1b35). One table drives the public router.
#[tokio::test]
async fn file_card_tickets_stream_documents_only_as_inert_text_and_recheck_pairing() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let report = f.cas_dir.parent().unwrap().join("report.html");
    let bytes = "<h1>Report</h1><script>parent.compromised=true</script>";
    std::fs::write(&report, bytes).unwrap();
    let id = format!("file-{}", URL_SAFE_NO_PAD.encode(report.to_str().unwrap()));
    let route = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}");
    let (status, ticket) = f.call("POST", &format!("{route}/ticket"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ticket["name"], "report.html");
    assert_eq!(ticket["mime"], "text/html");
    let content = format!("{route}/content?t={}", ticket["ticket"].as_str().unwrap());
    let get = || f.app.clone().oneshot(Request::get(&content).body(Body::empty()).unwrap());
    let response = get().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
    assert!(response.headers().get_all("content-security-policy").iter().any(|policy| policy == "default-src 'none'; sandbox"));
    assert_eq!(axum::body::to_bytes(response.into_body(), 1024).await.unwrap().as_ref(), bytes.as_bytes());
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    assert_eq!(get().await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn media_tickets_bind_thread_pairing_and_stream_ranges() {
    use cas_store::{NewArtifact, SqliteArtifactStore};
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let upstream = wiremock::MockServer::start().await;
    let artifacts = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    for (id, mime, session, size) in [
        ("art-image", "image/png", OPS_SESSION, 6),
        ("art-video", "video/mp4", OPS_SESSION, 6),
        ("art-svg", "image/SvG+xMl", OPS_SESSION, 6),
        ("art-stream", "video/mp4", OPS_SESSION, 2 * 1024 * 1024),
        ("art-pdf", "application/pdf", OPS_SESSION, 6),
        ("art-html", "text/html", OPS_SESSION, 6),
        ("art-large", "image/png", OPS_SESSION, cas_types::ARTIFACT_MAX_BYTES + 1),
        ("art-foreign", "image/png", "another-session", 6),
    ] {
        artifacts.record_local(&NewArtifact {
            id: id.into(), task_id: OPS_TASK.into(), name: id.into(),
            mime: mime.into(), size_bytes: size, sha256: "a".repeat(64),
        }).unwrap();
        artifacts.mark_uploaded(id, &format!("cloud-{id}")).unwrap();
        artifacts.mark_committed(id, None).unwrap();
        let row = queue.enqueue_with_session("supervisor", "operator", "media", session).unwrap();
        queue.stamp_operator_reply(row, "status", &[cas_types::ArtifactRef {
            artifact_id: id.into(), name: id.into(), mime: mime.into(),
            size_bytes: size, sha256: "a".repeat(64),
        }]).unwrap();
    }
    let mut candidate = fixture_session(OPS_SESSION);
    candidate.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
    let events = MachineEventBus::new(4);
    let media_state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![candidate])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()), events,
    ).with_auth(f.auth.clone()).with_artifact_cloud_client(
        crate::artifacts::cloud::ArtifactUploadClient::new(&upstream.uri(), "fixture-cloud-token")
    );
    let tick = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start = std::time::Instant::now();
    let media_state = media_state.with_artifact_stream_clock(Arc::new(move || {
        // First chunk, half a second, one second, then frozen: no wall-clock wait.
        let tick = tick.fetch_add(1, std::sync::atomic::Ordering::SeqCst).min(2);
        start + std::time::Duration::from_millis(tick as u64 * 500)
    }));
    f.app = router(media_state.clone());
    let origin = upstream.uri();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/api/artifacts/"))
        .respond_with(move |request: &wiremock::Request| {
            let id = request.url.path().split('/').nth(3).unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": id, "url": format!("{origin}/blob/{id}"),
                "expires_at": (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
            }))
        }).mount(&upstream).await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/blob/"))
        .respond_with(|request: &wiremock::Request| {
            assert!(request.headers.get("authorization").is_none(), "cloud bearer must stay at Cloud");
            if request.url.path().ends_with("cloud-art-stream") {
                return wiremock::ResponseTemplate::new(200).set_body_bytes(vec![b'v'; 2 * 1024 * 1024]);
            }
            match request.headers.get("range").and_then(|value| value.to_str().ok()) {
                Some("bytes=2-4") => wiremock::ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 2-4/6").set_body_bytes(b"cde"),
                Some("bytes=0-0") => wiremock::ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 0-0/6").set_body_bytes(b"a"),
                None => wiremock::ResponseTemplate::new(200).set_body_bytes(b"abcdef"),
                range => panic!("unexpected fixture Range {range:?}"),
            }
        }).mount(&upstream).await;
    let mut tickets = std::collections::BTreeMap::new();
    for (session, artifact, expected) in [
        (OPS_SESSION, "art-image", StatusCode::OK),
        (OPS_SESSION, "art-video", StatusCode::OK),
        (OPS_SESSION, "art-svg", StatusCode::OK),
        (OPS_SESSION, "art-stream", StatusCode::OK),
        (OPS_SESSION, "art-pdf", StatusCode::OK),
        (OPS_SESSION, "art-html", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-large", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-missing", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-foreign", StatusCode::NOT_FOUND),
        ("another-session", "art-image", StatusCode::NOT_FOUND),
    ] {
        let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/ticket");
        let (status, body) = f.call("POST", &uri, None).await;
        assert_eq!(status, expected, "{uri}");
        if expected == StatusCode::OK {
            assert!(!body["ticket"].as_str().unwrap().is_empty());
            tickets.insert(artifact, body["ticket"].as_str().unwrap().to_owned());
            assert!(body.get("url").is_none());
            let expires = chrono::DateTime::parse_from_rfc3339(body["expires_at"].as_str().unwrap()).unwrap();
            assert!(expires > chrono::Utc::now());
            assert!(expires <= chrono::Utc::now() + chrono::Duration::minutes(5));
        }
        assert!(upstream.received_requests().await.unwrap().is_empty(), "ticket issuance never fetches upstream");
    }
    // Count actual auth-store reads through the router, across many body chunks.
    let before_checks = f.auth.active_context_check_count();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-stream/content?t={}", tickets["art-stream"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap().len(), 2 * 1024 * 1024);
    let checks = f.auth.active_context_check_count() - before_checks;
    let mut followup_failures = Vec::new();
    if checks != 4 { followup_failures.push(format!("auth reads: expected two eager and two timed checks, got {checks}")); }
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-svg/content?t={}", tickets["art-svg"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/SvG+xMl");
    if !response.headers().get_all("content-security-policy").iter().any(|value| value == "default-src 'none'; sandbox") {
        followup_failures.push("SVG response lacks restrictive sandbox CSP".to_owned());
    }
    assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), &b"abcdef"[..]);
    assert!(followup_failures.is_empty(), "{}", followup_failures.join("; "));
    // The new GET rows fetched upstream; ticket issuance above still did not.
    let initial_fetches = upstream.received_requests().await.unwrap().len();
    // Same paired origin, independently authenticated device, insufficient scope.
    let denied_key = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let denied_scopes = [Scope::MachineRead].into_iter().collect();
    let now = chrono::Utc::now();
    let invitation = f.auth.mint_pairing("https://controller.example", denied_scopes, now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test",
        "https://controller.example", [Scope::MachineRead].into_iter().collect());
    exchange.public_key_jwk = public_jwk(&denied_key);
    let denied = f.auth.exchange_pairing(exchange, now).unwrap();
    let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-image/ticket");
    let response = f.app.clone().oneshot(Request::post(&uri).header("origin", "https://controller.example")
        .header("authorization", format!("DPoP {}", denied.credential))
        .header("dpop", sign_dpop(&denied_key, &denied.credential, "POST", &uri, now, &uuid::Uuid::new_v4().to_string()))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(upstream.received_requests().await.unwrap().len(), initial_fetches);
    let post_uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-image/ticket");
    let now = chrono::Utc::now();
    let context = f.auth.authenticate_dpop(&format!("DPoP {}", f.credential),
        &sign_dpop(&f.signing, &f.credential, "POST", &post_uri, now, &uuid::Uuid::new_v4().to_string()),
        "https://controller.example", "POST", &post_uri, now).unwrap();
    const HTML_MIME_ALLOWLIST: &[&str] = &["text/html"];
    let html = crate::hub::artifact_proxy::issue_session_artifact_ticket(
        &media_state, &context, OPS_SESSION, "art-html", HTML_MIME_ALLOWLIST,
    ).await.unwrap();
    let (bound, principal) = crate::hub::artifact_proxy::authenticate_session_artifact_ticket(
        &media_state, &html.ticket, "art-html",
    ).unwrap();
    assert_eq!(bound, OPS_SESSION);
    let page_bytes = crate::hub::artifact_proxy::fetch_session_artifact(
        &media_state, principal, &bound, "art-html", &axum::http::HeaderMap::new(), HTML_MIME_ALLOWLIST,
    ).await;
    assert_eq!(page_bytes.status(), StatusCode::OK);
    assert_eq!(page_bytes.headers()["content-type"], "text/html");
    assert_eq!(to_bytes(page_bytes.into_body(), 64).await.unwrap(), &b"abcdef"[..]);
    tickets.insert("art-html", html.ticket);
    for (id, requested, expected, mime, bytes) in [
        ("art-image", None, StatusCode::OK, "image/png", &b"abcdef"[..]),
        ("art-video", Some("bytes=2-4"), StatusCode::PARTIAL_CONTENT, "video/mp4", &b"cde"[..]),
        ("art-video", Some("bytes=0-0"), StatusCode::PARTIAL_CONTENT, "video/mp4", &b"a"[..]),
        ("art-pdf", None, StatusCode::OK, "application/pdf", &b"abcdef"[..]),
        // A valid HTML page capability never widens the media facade's fixed MIME list.
        ("art-html", None, StatusCode::NOT_FOUND, "text/html", &b""[..]),
    ] {
        let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content?t={}", tickets[id]);
        let mut request = Request::get(&uri).header("origin", "https://controller.example");
        if let Some(range) = requested { request = request.header("range", range); }
        let before = upstream.received_requests().await.unwrap().len();
        let response = f.app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), expected, "{id}");
        if expected == StatusCode::NOT_FOUND {
            assert_eq!(upstream.received_requests().await.unwrap().len(), before, "HTML media facade fetched upstream");
            continue;
        }
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["accept-ranges"], "bytes");
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        assert!(response.headers()["access-control-expose-headers"].to_str().unwrap().contains("Content-Range"));
        if requested.is_some() {
            assert_eq!(response.headers()["content-range"], if bytes.len() == 1 { "bytes 0-0/6" } else { "bytes 2-4/6" });
        }
        assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), bytes);
    }
    for (id, expected) in [("art-image", StatusCode::OK), ("art-foreign", StatusCode::NOT_FOUND),
        ("art-missing", StatusCode::NOT_FOUND), ("art-html", StatusCode::NOT_FOUND),
        ("art-large", StatusCode::NOT_FOUND)] {
        let before = upstream.received_requests().await.unwrap().len();
        let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content");
        let (status, _) = f.call("GET", &uri, None).await;
        assert_eq!(status, expected, "DPoP {id}");
        if expected != StatusCode::OK {
            assert_eq!(upstream.received_requests().await.unwrap().len(), before, "{id} fetched upstream");
        }
    }
    let range_uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-video/content?t={}", tickets["art-video"]);
    let before = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(range_uri).header("range", "bytes=99-")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()["content-range"], "bytes */6");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    let auth_path = f.hub_root.join("auth.json");
    let saved = std::fs::read(&auth_path).unwrap();
    std::fs::write(&auth_path, b"not-json").unwrap();
    let before = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-image/content?t={}", tickets["art-image"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    std::fs::write(auth_path, saved).unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "auth storage outage is retryable");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    artifacts.revoke("art-pdf", "supervisor", "Harmless media cleanup").unwrap();
    let before_revoke = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-pdf/content?t={}", tickets["art-pdf"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(upstream.received_requests().await.unwrap().len(), before_revoke);
    let expired = f.auth.issue_media_ticket(&context, OPS_SESSION, "art-video", now - chrono::Duration::minutes(6)).unwrap().ticket;
    let valid = tickets["art-image"].clone();
    let mut tampered = valid.clone();
    tampered.replace_range(3..4, if &tampered[3..4] == "A" { "B" } else { "A" });
    for (case, session, artifact, mut ticket) in [
        ("missing", OPS_SESSION, "art-image", String::new()),
        ("expired", OPS_SESSION, "art-video", expired),
        ("tampered", OPS_SESSION, "art-image", tampered),
        ("wrong artifact", OPS_SESSION, "art-pdf", valid.clone()),
        ("wrong session", "another-session", "art-image", valid.clone()),
        ("epoch", OPS_SESSION, "art-image", valid.clone()),
        ("revoked", OPS_SESSION, "art-image", valid),
    ] {
        if case == "epoch" {
            let uri = "/v1/auth/refresh";
            f.auth.refresh_device_credential(&format!("DPoP {}", f.credential),
                &sign_dpop(&f.signing, &f.credential, "POST", uri, now, &uuid::Uuid::new_v4().to_string()),
                "https://controller.example", "POST", uri, now).unwrap();
        }
        if case == "revoked" {
            // Use a freshly issued capability in the new epoch, so this row
            // proves revocation instead of merely repeating the epoch case.
            let fresh = f.auth.list_devices().unwrap().into_iter().find(|device| device.device_id == f.device_id).unwrap();
            let fresh_context = AuthContext { credential_id: fresh.credential_id, ..context.clone() };
            ticket = f.auth.issue_media_ticket(&fresh_context, OPS_SESSION, "art-image", now).unwrap().ticket;
            f.auth.revoke_device(&f.device_id, now).unwrap();
        }
        let before = upstream.received_requests().await.unwrap().len();
        let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/content?t={ticket}");
        let response = f.app.clone().oneshot(Request::get(&uri).header("range", "bytes=0-0")
            .body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{case}");
        assert_eq!(upstream.received_requests().await.unwrap().len(), before, "{case} fetched upstream");
        if case == "expired" {
            let (status, fresh) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/art-video/ticket"), None).await;
            assert_eq!(status, StatusCode::OK);
            let response = f.app.clone().oneshot(Request::get(format!(
                "/v1/sessions/{OPS_SESSION}/artifacts/art-video/content?t={}", fresh["ticket"].as_str().unwrap()))
                .header("range", "bytes=0-0").body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["content-range"], "bytes 0-0/6");
            assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), &b"a"[..]);
        }
    }
}

/// The hub and agent apply and revert the local choice, then report its palette.
#[tokio::test]
async fn theme_write_is_read_back_and_announced() {
    use crate::theme::capture::Shots;
    use crate::theme::ops::{SetRequest, Themes};
    use crate::theme::store::Author;
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{Value, json};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request as CloudRequest, ResponseTemplate};

    async fn next_report(
        reports: &mut tokio::sync::mpsc::UnboundedReceiver<(Value, bool)>,
    ) -> (Value, bool) {
        tokio::time::timeout(std::time::Duration::from_secs(10), reports.recv())
            .await
            .expect("Cloud received a theme report")
            .unwrap()
    }

    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: cloud.uri(),
        token: Some("fixture-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(f.hub_root.parent().unwrap())
    .unwrap();
    let machine = crate::hub::MachineIdentityStore::new(&f.hub_root)
        .load_or_create()
        .unwrap()
        .id;
    let (send, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let latest = std::sync::Mutex::new(None::<DateTime<Utc>>);
    Mock::given(method("PUT"))
        .and(path("/api/me/commander-theme"))
        .and(header("Authorization", "Bearer fixture-token"))
        .respond_with(move |request: &CloudRequest| {
            let body: Value = request.body_json().unwrap();
            let at: DateTime<Utc> = body["set_at"].as_str().unwrap().parse().unwrap();
            if body["colourway"] == "graphite" {
                send.send((body, false)).unwrap();
                return ResponseTemplate::new(503).set_delay(std::time::Duration::from_secs(4));
            }
            let mut latest = latest.lock().unwrap();
            let applied = latest.is_none_or(|winner| at > winner);
            if applied {
                *latest = Some(at);
            }
            let lost_response = body["colourway"] == "moss" && applied;
            send.send((body, applied)).unwrap();
            if lost_response {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"applied": applied}))
            }
        })
        .expect(7)
        .mount(&cloud)
        .await;

    let mut events = f.events.subscribe();
    let (status, body) = f
        .call("PUT", "/v1/theme", Some(json!({"colourway": "moss"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let moss = json!({"kind": "colourway", "colourway": "moss", "machine_id": machine, "set_at": body["current"]["set_at"]});
    assert_eq!(next_report(&mut reports).await, (moss.clone(), true));
    assert_eq!(next_report(&mut reports).await, (moss, false));
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("ThemeChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::ThemeChanged);
    assert_eq!(event.payload.expect("payload")["revision"], 1);
    let (status, theme) = f.call("GET", "/v1/theme", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(theme["current"]["choice"], json!({"colourway": "moss"}));
    assert_eq!(theme["owner"], "operator");

    let applied_at: DateTime<Utc> = theme["set_at"].as_str().unwrap().parse().unwrap();
    let themes = Themes::new(&f.hub_root);
    let agent = || Author {
        name: "agent-test".into(),
        role: "supervisor".into(),
    };
    let preview = themes
        .preview_with(
            json!({
                "name": "Fixture Rose",
                "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
                "scene": "<!doctype html><svg></svg>",
            }),
            applied_at,
            |_, _| {
                Ok(Shots {
                    captures: vec![],
                    unreadable: vec![],
                })
            },
        )
        .unwrap();
    let custom_at = applied_at + Duration::nanoseconds(1);
    themes
        .set(
            agent(),
            SetRequest {
                preview_id: Some(preview.preview_id),
                intent: Some("requested".into()),
                ..Default::default()
            },
            custom_at,
        )
        .unwrap();
    assert_eq!(preview.theme.light.len(), 15);
    assert_eq!(preview.theme.dark.len(), 15);
    let custom = json!({"kind": "custom", "name": "Fixture Rose", "machine_id": machine, "set_at": custom_at,
        "light": preview.theme.light, "dark": preview.theme.dark});
    assert_eq!(next_report(&mut reports).await, (custom, true));

    // An older report from a local revert cannot replace a newer Cloud choice.
    let stale_at = applied_at - Duration::nanoseconds(1);
    themes.revert(agent(), None, stale_at).unwrap();
    let stale = json!({"kind": "colourway", "colourway": "moss", "machine_id": machine, "set_at": stale_at});
    assert_eq!(next_report(&mut reports).await, (stale, false));

    let (status, body) = f
        .call("POST", "/v1/theme/revert", Some(json!({"to": "default"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let slate = json!({"kind": "colourway", "colourway": "slate", "machine_id": machine, "set_at": body["current"]["set_at"]});
    assert_eq!(next_report(&mut reports).await, (slate, true));

    // The local result is readable while Cloud is still unavailable.
    let changed = tokio::task::spawn_blocking(move || {
        themes.set(
            agent(),
            SetRequest {
                colourway: Some("graphite".into()),
                intent: Some("requested".into()),
                ..Default::default()
            },
            Utc::now(),
        )
    });
    let changed = tokio::time::timeout(std::time::Duration::from_secs(3), changed)
        .await
        .expect("local apply did not wait for Cloud")
        .unwrap()
        .unwrap();
    let (status, theme) = f.call("GET", "/v1/theme", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(theme["current"]["choice"], json!({"colourway": "graphite"}));
    assert_eq!(theme["set_at"], changed["set_at"]);
    let graphite = json!({"kind": "colourway", "colourway": "graphite", "machine_id": machine, "set_at": changed["set_at"]});
    assert_eq!(next_report(&mut reports).await, (graphite.clone(), false));
    assert_eq!(next_report(&mut reports).await, (graphite, false));
    cloud.verify().await;
}

/// A show a supervisor fires is announced once as ShowFired, with its author,
/// and a show fired before the hub started is never announced.
#[tokio::test]
async fn a_fired_show_is_announced_once_with_its_author() {
    let root = tempfile::tempdir().unwrap();
    let theme = root.path().join("theme");
    let heart = crate::theme::show::validate(serde_json::json!({"shells": [{"shape": "heart"}]})).unwrap();
    let author = |name: &str| crate::theme::store::Author { name: name.into(), role: "supervisor".into() };
    let store = crate::theme::show::ShowStore::new(&theme);
    store.fire(heart.clone(), author("old-owl-1"), chrono::Utc::now() - chrono::Duration::minutes(5)).unwrap();

    let events = MachineEventBus::new(16);
    let mut stream = events.subscribe();
    let _watch = crate::hub::watch_theme(root.path(), events.clone()).unwrap();
    store.fire(heart, author("agile-hawk-33"), chrono::Utc::now()).unwrap();

    let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.recv())
        .await
        .expect("ShowFired is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::ShowFired);
    let record = event.payload.expect("payload");
    assert_eq!((record["seq"].as_u64(), record["author"]["name"].as_str()), (Some(2), Some("agile-hawk-33")));
    assert_eq!(record["show"]["shells"][0]["shape"], "heart");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), stream.recv()).await.is_err(),
        "one show is announced once"
    );
}

#[tokio::test]
async fn commander_plays_a_saved_show_once_on_two_hub_streams() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: cloud.uri(),
        default_team_id: Some("fixture".into()),
        token: Some("fixture-token".into()),
        ..Default::default()
    }.save_user().unwrap();
    let cloud_show_list = "/api/teams/fixture/shows";
    Mock::given(method("GET"))
        .and(path(cloud_show_list))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "shows": [{"name":"Encore", "description":"A heart in pink"}]
        })))
        .up_to_n_times(1)
        .mount(&cloud).await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fixture/shows/Encore"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "show": {"spec":{"name":"Encore", "shells":[{"shape":"heart"}]}}
        })))
        .expect(1)
        .mount(&cloud).await;

    let f = ops_fixture([Scope::MachineRead, Scope::SessionRead].into_iter().collect());
    let _watch = crate::hub::watch_theme(&f.hub_root, f.events.clone()).unwrap();
    let route = "/v1/theme/shows";
    let (status, list) = f.call("GET", route, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["shows"][0]["name"], "release");
    assert_eq!(list["shows"][0]["builtin"], true);
    assert_eq!(list["shows"][1], json!({"name":"Encore", "description":"A heart in pink", "builtin":false}));

    let mut clients = Vec::new();
    let timeout = std::time::Duration::from_secs(5);
    for _ in 0..2 {
        let response = f.response("GET", "/v1/events", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        tokio::time::timeout(timeout, async {
            while let Some(frame) = stream.next().await {
                if std::str::from_utf8(&frame.unwrap()).unwrap().contains("event: replay_complete") {
                    return;
                }
            }
            panic!("the event stream ended during replay");
        }).await.expect("each client completes replay before playback");
        clients.push(stream);
    }

    let (status, fired) = f.call("POST", route, Some(json!({"name":"Encore"}))).await;
    assert_eq!(status, StatusCode::OK, "{fired}");
    let before_retry = chrono::Utc::now();
    let (status, refused) = f.call("POST", route, Some(json!({"name":"release"}))).await;
    let after_retry = chrono::Utc::now();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
    assert_eq!(refused["code"], "show_rate_limited");
    let retry_at: chrono::DateTime<chrono::Utc> = serde_json::from_value(refused["retry_at"].clone()).unwrap();
    let retry_after_ms = refused["retry_after_ms"].as_i64().unwrap();
    let remaining = |now| retry_at.signed_duration_since(now).num_milliseconds().max(0);
    assert!((remaining(after_retry)..=remaining(before_retry)).contains(&retry_after_ms), "{refused}");
    for mut stream in clients {
        let frame = tokio::time::timeout(timeout, stream.next()).await
            .expect("each client receives the live event").unwrap().unwrap();
        let event: serde_json::Value = std::str::from_utf8(&frame).unwrap().lines()
            .find_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap()).unwrap();
        assert_eq!(event["kind"], "show_fired", "{event}");
        assert_eq!(event["payload"]["seq"], fired["seq"]);
        assert_eq!(event["payload"]["author"]["role"], "operator");
        assert_eq!(event["payload"]["show"]["name"], "Encore");
        assert_eq!(event["payload"]["show"]["shells"][0]["shape"], "heart");
        assert!(tokio::time::timeout(std::time::Duration::from_millis(250), stream.next()).await.is_err());
    }

    Mock::given(method("GET"))
        .and(path(cloud_show_list))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&cloud).await;
    let (status, list) = f.call("GET", route, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["shows"].as_array().unwrap().len(), 1);
    assert_eq!(list["shows"][0]["name"], "release");
    assert_eq!(list["shows"][0]["builtin"], true);
    assert_eq!(list["library_error"]["code"], "library_unavailable");
    let fallback = ops_fixture([Scope::MachineRead].into_iter().collect());
    let (status, body) = fallback.call("POST", route, Some(json!({"name":"release"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn theme_image_is_served_by_its_id() {
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let images = f.hub_root.join("theme/images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::write(images.join("0123456789abcdef"), b"\xff\xd8\xff\xe0 dusk").unwrap();
    std::fs::write(images.join("fedcba9876543210"), b"GIF89a").unwrap();

    let get = |id: &'static str| {
        let uri = format!("/v1/theme/image/{id}");
        let proof = sign_dpop(&f.signing, &f.credential, "GET", &uri, chrono::Utc::now(), &uuid::Uuid::new_v4().to_string());
        let request = Request::builder()
            .uri(uri)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", f.credential))
            .header("dpop", proof)
            .body(Body::empty())
            .unwrap();
        f.app.clone().oneshot(request)
    };
    let kept = get("0123456789abcdef").await.unwrap();
    assert_eq!(kept.status(), StatusCode::OK);
    assert_eq!(kept.headers()["content-type"], "image/jpeg");
    assert_eq!(to_bytes(kept.into_body(), usize::MAX).await.unwrap(), b"\xff\xd8\xff\xe0 dusk".as_slice());
    for absent in ["fedcba9876543210", "0000000000000000", "state.json"] {
        assert_eq!(get(absent).await.unwrap().status(), StatusCode::NOT_FOUND, "{absent}");
    }
}
