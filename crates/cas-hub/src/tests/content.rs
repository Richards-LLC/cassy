use super::*;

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

/// GH #3022: a reply's files download byte for byte under their own names, and
/// a refused path says why without telling whether anything exists there.
#[tokio::test]
async fn reply_files_download_unchanged_and_refused_paths_say_why() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    const ORIGIN: &str = "https://controller.example";
    // A host write grant can cover the fixture's temporary directory.
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = private_tempdir();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    crate::store::init_cas_dir(&project).unwrap();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let signing = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let scopes: std::collections::BTreeSet<_> = [Scope::SessionRead].into_iter().collect();
    let now = chrono::Utc::now();
    let invitation = auth.mint_pairing(ORIGIN, scopes.clone(), now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", ORIGIN, scopes);
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap().credential;
    let events = MachineEventBus::new(4);
    let session = HubSession { project_dir: Some(project.display().to_string()), ..fixture_session("factory-a") };
    let app = router(HubState::new_with_hooks(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()),
        events,
        super::broadcast::unused_hooks(),
    ).with_auth(auth).with_effective_origin(ORIGIN));
    let route = |path: &std::path::Path| {
        format!("/v1/sessions/factory-a/artifacts/file-{}", URL_SAFE_NO_PAD.encode(path.to_str().unwrap()))
    };
    let ticket = async |path: &std::path::Path| {
        let uri = format!("{}/ticket", route(path));
        let proof = sign_dpop(&signing, &credential, "POST", &uri, chrono::Utc::now(), &uuid::Uuid::new_v4().to_string());
        let response = app.clone().oneshot(Request::post(&uri).header("origin", ORIGIN)
            .header("authorization", format!("DPoP {credential}")).header("dpop", proof)
            .body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 8192).await.unwrap();
        (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
    };

    // The third column is the plain view: HTML has none here.
    for (name, bytes, viewed, disposition) in [
        ("Q4 report.pdf", &b"%PDF-1.7\n\0\xff\r\n"[..], Some(None), "attachment; filename=\"Q4 report.pdf\""),
        ("Prüfliste.xlsx", b"PK\x03\x04\0\xff\r\n", Some(Some("attachment")), "attachment; filename=\"Pr_fliste.xlsx\"; filename*=UTF-8''Pr%C3%BCfliste.xlsx"),
        ("page.html", b"<h1>Report</h1>", None, "attachment; filename=\"page.html\""),
    ] {
        let path = project.join(name);
        std::fs::write(&path, bytes).unwrap();
        let (status, minted) = ticket(&path).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!((minted["name"].as_str(), minted["size_bytes"].as_u64()), (Some(name), Some(bytes.len() as u64)));
        let content = format!("{}/content?t={}", route(&path), minted["ticket"].as_str().unwrap());
        let get = |uri: String| app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap());

        let view = get(content.clone()).await.unwrap();
        assert_eq!(view.status(), if viewed.is_some() { StatusCode::OK } else { StatusCode::NOT_FOUND }, "{name}");
        if let Some(expected) = viewed {
            let shown = view.headers().get("content-disposition").map(|value| value.to_str().unwrap().split(';').next().unwrap());
            assert_eq!(shown, expected, "{name}");
        }

        let response = get(format!("{content}&download=1")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let headers = response.headers();
        assert_eq!(headers["content-disposition"], disposition);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert!(headers["access-control-expose-headers"].to_str().unwrap().contains("Content-Disposition"));
        assert!(headers.get_all("content-security-policy").iter().any(|policy| policy == "default-src 'none'; sandbox"));
        assert_eq!(&to_bytes(response.into_body(), 64).await.unwrap()[..], bytes, "{name}");
    }

    let outside = temp.path().join("outside.xlsx");
    std::fs::write(&outside, b"PK\x03\x04").unwrap();
    for (path, status, body) in [
        (outside, StatusCode::FORBIDDEN, serde_json::json!({"error": "outside_write_roots"})),
        (temp.path().join("absent.xlsx"), StatusCode::FORBIDDEN, serde_json::json!({"error": "outside_write_roots"})),
        (project.join(".cas/config.json"), StatusCode::FORBIDDEN, serde_json::json!({"error": "private_path"})),
    ] {
        assert_eq!(ticket(&path).await, (status, body), "{}", path.display());
    }
    assert_eq!(ticket(&project.join("absent.xlsx")).await.0, StatusCode::NOT_FOUND);
}
