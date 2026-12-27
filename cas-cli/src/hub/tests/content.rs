use super::*;

/// cas-0625: a theme's scene opens only through a DPoP-minted ticket, runs
/// script in a sandbox that grants nothing else, is framed by the minting
/// origin alone, and closes when the minting device is revoked.
#[tokio::test]
async fn theme_scene_is_ticketed_and_served_in_a_script_only_sandbox() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::Digest;
    use crate::theme::capture::{Served, Shots, SpecimenServer, scene_bytes};
    use crate::theme::ops::{SetRequest, Themes};
    use crate::theme::store::{Author, Intent, RevertTo, ThemeChoice, ThemeStore};
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let project = f.cas_dir.parent().unwrap();
    // Each `<title>` before the real one is in a comment or an attribute value.
    let prologue = "<!-- <title> --!><!doctype html><?x <title?><HTML lang=en data-a='><title>'><head data-backend = \"webgl2><title>\" data-b=it's>";
    let source = &format!("{prologue}<title>scene</title><script>window.ready = window.sceneAssets['mesh.bin'].bytes[1]</script>");
    let texture = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQWXkGAAJeAYoQeoHSAAAAAElFTkSuQmCC";
    let mesh = b"\x89GEO\x0c\0\0\0\0\x2a\xff</script>";
    for (file, bytes) in [("reef.html", source.as_bytes()), ("tex.png", &STANDARD.decode(texture).unwrap()), ("buffer.bin", mesh)] {
        std::fs::write(project.join(file), bytes).unwrap();
    }
    let spec = serde_json::json!({
        "name": "Gusts", "seeds": {"canvas": "#E4EBF1", "accent": "#2F6A9A"},
        "scene_file": project.join("reef.html"),
        "scene_assets": {"reef.png": project.join("tex.png"), "mesh.bin": project.join("buffer.bin")},
    });
    let themes = Themes::new(&f.hub_root).in_project(&f.cas_dir);
    let mut specimen = String::new();
    let preview = themes.preview_with(spec, chrono::Utc::now(), |dir, choice| {
        let ThemeChoice::Custom(theme) = choice else { unreachable!() };
        let server = SpecimenServer::start(Served {
            assets: |_| None, theme: None, background: None, scene: scene_bytes(dir, theme)?,
        }).unwrap();
        let url = format!("http://{}/commander/preview-scene", server.addr);
        specimen = ureq::get(&format!("{url}/scene")).call().unwrap().into_string().unwrap();
        assert!(matches!(ureq::get(&format!("{url}/assets/reef.png")).call(), Err(ureq::Error::Status(404, _))));
        Ok(Shots { captures: vec![], unreadable: vec![] })
    }).unwrap();
    let id = preview.preview_id;
    assert_eq!(preview.theme.scene.as_deref(), Some(source.as_str()));
    let report = std::fs::read_to_string(&preview.report_path).unwrap();
    assert!(!report.contains(&*project.to_string_lossy()) && !report.contains(texture));
    let draft = themes.library_spec(Some(&id)).unwrap();
    assert!(draft.spec.scene_file.is_none() && draft.spec.scene_assets.is_empty());
    for file in ["reef.html", "tex.png", "buffer.bin"] {
        std::fs::remove_file(project.join(file)).unwrap();
    }
    let request = || SetRequest { preview_id: Some(id.clone()), intent: Some("requested".into()), ..Default::default() };
    themes.set(Author::operator(), request(), chrono::Utc::now()).unwrap();
    let store = ThemeStore::new(&f.hub_root);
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
    assert_eq!(wrapper.headers()["content-security-policy"], crate::hub::scene_wrapper_csp("https://controller.example"));
    assert!(!wrapper.headers().contains_key("x-frame-options"));
    assert_eq!(to_bytes(wrapper.into_body(), usize::MAX).await.unwrap(), crate::hub::scene_wrapper().as_bytes());
    let scene_url = url.strip_suffix("wrapper").unwrap().to_owned() + "scene";
    let response = get(scene_url.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers["content-security-policy"],
        "sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; worker-src blob:; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example 'self'"
    );
    assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(headers["cache-control"].to_str().unwrap().contains("no-store"));
    assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
    assert!(!headers.contains_key("access-control-allow-origin"), "no origin may read a scene by script");
    let live = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
    assert_eq!(live, specimen);
    assert!(live.contains(texture) && live.contains(&STANDARD.encode(mesh)) && !live.contains(&*project.to_string_lossy()));
    // The asset scripts sit whole before the first authored element, and nothing else changes.
    let added = live.strip_prefix(prologue).unwrap().strip_suffix(&source[prologue.len()..]).unwrap();
    assert!(added.starts_with("<script type=") && added.contains("window.sceneAssets =") && added.ends_with("</script>"));
    assert_eq!(get(url.replace("wrapper", "assets/reef.png")).await.unwrap().status(), StatusCode::NOT_FOUND);

    // The ticket opens that scene alone, and no visual-reply page.
    for path in [url.replace(&id, "0000000000000000"), url.replace(&id, &colourway), url.replace("/v1/scenes/", "/v1/pages/"), format!("/v1/scenes/not-a-ticket/{id}/wrapper"), format!("/v1/scenes/not-a-ticket/{id}/scene")] {
        let response = get(path.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{path}");
    }

    // Replacements of exactly the same size and missing content both fail
    // closed. Revert reuses the checked copy even after source deletion.
    let asset = &preview.theme.scene_assets["mesh.bin"];
    assert_eq!(asset.bytes, mesh.len());
    assert_eq!(asset.id, &format!("{:x}", sha2::Sha256::digest(mesh))[..16]);
    let kept = store.dir().join("assets").join(&asset.id);
    assert_eq!(std::fs::read(&kept).unwrap(), mesh);
    let mut changed = *mesh;
    changed[9] = 0;
    std::fs::write(&kept, changed).unwrap();
    assert_eq!(get(scene_url.clone()).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert!(themes.set(Author::operator(), request(), chrono::Utc::now()).is_err());
    std::fs::remove_file(&kept).unwrap();
    let revert = || store.revert(RevertTo::Previous, Author::operator(), chrono::Utc::now());
    assert!(revert().is_err());
    assert_eq!(store.read().unwrap().current.unwrap().id, colourway);
    std::fs::write(&kept, mesh).unwrap();
    assert_eq!(revert().unwrap().current.unwrap().id, id);
    assert_eq!(store.scene(&id).unwrap(), specimen);

    // Revoking the minting device closes the scene it opened.
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    for path in [url, scene_url] {
        assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
}

/// The page policy Commander frames, for `https://controller.example`: script
/// in an opaque sandbox. The one wall is what the sandbox leaves out.
const STAGE_CSP: &str = "sandbox allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads allow-pointer-lock allow-presentation; default-src 'self' data: blob: https:; script-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob: https:; style-src 'self' 'unsafe-inline' https:; worker-src 'self' blob:; base-uri 'self'; frame-ancestors https://controller.example";

/// The hub's bridge, as the first script of a served document.
fn stage_bridge() -> String {
    format!("<script>{}</script>", include_str!("../../../../crates/cas-hub/src/stage_bridge.js"))
}

/// cas-3aff: a visual reply page opens only through a DPoP-minted ticket for
/// committed HTML in the session's thread, runs script in an opaque sandbox
/// framed by the minting origin alone, and loads any artifact of its own
/// thread through the shared session artifact path.
#[tokio::test]
async fn visual_reply_page_is_ticketed_runs_in_an_opaque_sandbox_and_serves_its_thread() {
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

    // The one wall: script runs, but never with the hub's origin or the top window.
    assert!(STAGE_CSP.starts_with("sandbox allow-scripts ") && !STAGE_CSP.contains("allow-same-origin") && !STAGE_CSP.contains("allow-top-navigation"));
    // The page, an image, an SVG, a second page and JSON from the same thread.
    for (id, mime) in [("art-page", "text/html"), ("art-chart", "image/png"), ("art-diagram", "image/svg+xml"),
        ("art-other-page", "text/html"), ("art-data", "application/json")] {
        let path = format!("{ticket_root}{id}");
        let response = get(path.clone(), Some("null")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers();
        let policies: Vec<_> = headers.get_all("content-security-policy").iter().collect();
        assert_eq!(policies, [STAGE_CSP], "{path}");
        assert_eq!(headers["content-type"], mime);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        // A published artifact never changes under its id.
        assert_eq!(headers["cache-control"], "private, max-age=28800, immutable", "{path}");
        assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
        // The sandboxed page has no origin, so it reads its siblings across
        // origins; the page itself is navigated to and read by no one.
        assert_eq!(headers.get("access-control-allow-origin").map(|value| value.to_str().unwrap()), (id != "art-page").then_some("*"), "{path}");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let stored = &b"<h1></h1>"[..6];
        let expected = if mime == "text/html" { [stage_bridge().as_bytes(), stored].concat() } else { stored.to_vec() };
        assert_eq!(body, expected, "{path}");
    }

    // A reply's live HTML: the ticket opens an empty document with the bridge
    // under the same policy, and nothing beside it. The hub holds no HTML.
    let (status, minted) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/stage-live/page"), None).await;
    assert_eq!(status, StatusCode::OK);
    let live_url = minted["url"].as_str().unwrap().to_owned();
    let response = get(live_url.clone(), Some("null")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get_all("content-security-policy").iter().collect::<Vec<_>>(), [STAGE_CSP]);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(!response.headers().contains_key("access-control-allow-origin"));
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body, format!("<!doctype html>{}", stage_bridge()).as_bytes());
    let live_root = live_url.strip_suffix("stage-live").unwrap();
    for beside in ["art-chart", "art-page", "stage-live/art-chart"] {
        let response = get(format!("{live_root}{beside}"), None).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "a live page opens nothing beside it: {beside}");
    }
    let response = get(format!("{ticket_root}stage-live"), None).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "a page's ticket opens no live page");
    let (status, _) = f.call("POST", "/v1/sessions/not-a-session/artifacts/stage-live/page", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a live page is minted only for a session this machine runs");

    // A published page opens its thread and nothing on disk. The file is a
    // real file card of this session, yet not one of the page's siblings.
    let on_disk = f.cas_dir.parent().unwrap().join("chart.png");
    std::fs::write(&on_disk, b"\x89PNG\r\n\x1a\n0000").unwrap();
    let encode = |path: &str| base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, path);
    let card = format!("file-{}", encode(on_disk.to_str().unwrap()));
    let (status, _) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/{card}/ticket"), None).await;
    assert_eq!(status, StatusCode::OK, "the file card itself opens");

    // A file or image reference, another session's file, a missing artifact
    // and an unknown ticket are refused under Commander's own strict policy.
    for path in [
        format!("{ticket_root}{card}"),
        format!("{ticket_root}local-{}", encode("cas-ops1/shot.png")),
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
    // A live page has no file whose fetch would recheck the device: it is refused as any unknown ticket is.
    let response = get(live_url, None).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()["x-frame-options"], "DENY");
    assert!(response.headers()["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"));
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

/// cas-678b3620: mirrored supervisor answers bind only verified same-supervisor
/// same-session published images into `prompt_queue.attachments` while keeping
/// `OperatorReplyPayload.attachments` empty (no duplicate attachment cards) and
/// leaving `SqliteArtifactStore::get_for_session` untouched.
#[cfg(unix)]
#[tokio::test]
async fn mirrored_supervisor_answer_serves_verified_published_png_only_to_originating_session_cas_678b3620() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use cas_mcp::ArtifactRequest;
    use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqliteArtifactStore};
    use cas_types::{Agent, AgentRole};
    use crate::ui::factory::daemon::runtime::commander_mirror::{
        MirrorScanState, scan_supervisor_replies,
    };

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_SESSION_ID");
    env.remove("CAS_ROOT");
    env.remove("CAS_CLONE_PATH");
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    assert!(
        crate::artifacts::cloud_client(&f.cas_dir).is_none(),
        "synthetic fixture must never inherit live Cloud credentials"
    );
    let project_root = f.cas_dir.parent().unwrap().to_path_buf();
    let artifacts_root = f._temp.path().join("artifacts");
    std::fs::write(
        f.cas_dir.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", artifacts_root.to_str().unwrap()),
    )
    .unwrap();
    let png = include_bytes!("../../../../hub-web/e2e/media/evidence.png");
    let roots = crate::artifacts::paths::PublishRoots::new(&f.cas_dir, &artifacts_root, OPS_TASK);
    std::fs::create_dir_all(roots.task_artifacts_dir.join("screenshots")).unwrap();
    let write_fixture = |rel: &str, bytes: &[u8]| {
        let path = roots.task_artifacts_dir.join(rel);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let own_local_path = write_fixture("screenshots/own-local.png", png);
    let own_committed_path = write_fixture("screenshots/own-committed.png", png);
    let revoked_before_path = write_fixture("screenshots/revoked-before.png", png);
    let revoked_after_path = write_fixture("screenshots/revoked-after.png", png);
    let worker_unbound_path = write_fixture("screenshots/worker-unbound.png", png);
    let foreign_path = write_fixture("screenshots/foreign.png", png);
    let fenced_path = write_fixture("screenshots/fenced.png", png);

    let agents = SqliteAgentStore::open(&f.cas_dir).unwrap();
    agents.init().unwrap();
    let account = f._temp.path().join("supervisor-codex-account");
    let register = |id: &str, name: &str, role: AgentRole, session: &str, with_account: bool| {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some(session.into());
        if with_account {
            agent.metadata.insert("supervisor_cli".into(), "codex".into());
            agent.metadata.insert(
                "supervisor_account_dir".into(),
                account.to_string_lossy().into_owned(),
            );
        }
        agents.register(&agent).unwrap();
        agent
    };
    let supervisor = register("sup-origin", "origin-supervisor", AgentRole::Supervisor, OPS_SESSION, true);
    let worker = register("worker-origin", "origin-worker", AgentRole::Worker, OPS_SESSION, false);
    let foreign_sup = register("sup-foreign", "foreign-supervisor", AgentRole::Supervisor, "another-session", false);

    // An inherited/spoofed CAS_SESSION_ID without process ownership must not grant publication authority.
    env.set("CAS_SESSION_ID", &supervisor.id);
    assert!(
        crate::mcp::CasCore::for_cli(f.cas_dir.clone())
            .verified_supervisor_session_publisher()
            .is_none(),
        "env-inherited supervisor identity must never grant session publication authority"
    );
    env.remove("CAS_SESSION_ID");

    let publish_as = |agent_id: &str, path: &std::path::Path| {
        let cas_root = f.cas_dir.clone();
        let agent_id = agent_id.to_owned();
        let path = path.display().to_string();
        async move {
            let core = crate::mcp::CasCore::with_daemon(cas_root, None, None);
            core.bind_agent_identity(agent_id, crate::mcp::AgentIdentitySource::ServerInternal)
                .unwrap();
            let result = core
                .artifact_publish(rmcp::handler::server::wrapper::Parameters(ArtifactRequest {
                    action: "publish".into(),
                    task_id: Some(OPS_TASK.into()),
                    path: Some(path),
                    id: None,
                    note_type: None,
                    notes: None,
                    reason: None,
                    channel: None,
                    reply_to: None,
                    title: None,
                    initial_comment: None,
                }))
                .await
                .unwrap();
            let text = result
                .content
                .iter()
                .filter_map(|item| item.as_text().map(|text| text.text.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            text.split_whitespace()
                .find(|token| token.starts_with("art-"))
                .expect("artifact id in publish response")
                .trim_end_matches(['.', ',', ':', ';'])
                .to_owned()
        }
    };

    let own_local_id = publish_as(&supervisor.id, &own_local_path).await;
    let own_committed_id = publish_as(&supervisor.id, &own_committed_path).await;
    let revoked_before_id = publish_as(&supervisor.id, &revoked_before_path).await;
    let revoked_after_id = publish_as(&supervisor.id, &revoked_after_path).await;
    let worker_unbound_id = publish_as(&worker.id, &worker_unbound_path).await;
    let foreign_id = publish_as(&foreign_sup.id, &foreign_path).await;
    let fenced_id = publish_as(&supervisor.id, &fenced_path).await;

    let store = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    store.mark_uploaded(&own_committed_id, "cloud-own-committed").unwrap();
    store.mark_committed(&own_committed_id, None).unwrap();
    store.revoke(&revoked_before_id, &supervisor.id, "pre-mirror revoke").unwrap();

    // Disposable synthetic Codex supervisor rollout containing the final answer.
    let rollout_dir = account.join("sessions/2026/12/23");
    std::fs::create_dir_all(&rollout_dir).unwrap();
    let start = chrono::Utc::now() + chrono::Duration::seconds(1);
    let at = |offset: i64| (start + chrono::Duration::seconds(offset)).to_rfc3339();
    let answer_text = format!(
        "Synthetic QA review.\n\n\
         ![Own local](artifact:{own_local_id})\n\
         ![Own committed](artifact:{own_committed_id})\n\
         ![Revoked before](artifact:{revoked_before_id})\n\
         ![Revoked after](artifact:{revoked_after_id})\n\
         ![Worker unbound](artifact:{worker_unbound_id})\n\
         ![Foreign session](artifact:{foreign_id})\n\
         ![Existing local](screenshots/own-local.png)\n\
         ```md\n![Fenced](artifact:{fenced_id})\n```"
    );
    let rollout_lines = [
        serde_json::json!({"type":"session_meta","payload":{"cwd":project_root.to_str().unwrap(),"source":"cli"}}),
        serde_json::json!({"timestamp":at(0),"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-qa"}}),
        serde_json::json!({"timestamp":at(1),"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Share the QA screenshot"}]}}),
        serde_json::json!({"timestamp":at(3),"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":answer_text}]}}),
        serde_json::json!({"timestamp":at(4),"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-qa"}}),
    ];
    std::fs::write(
        rollout_dir.join("rollout-2026-12-23T12-00-00-qa.jsonl"),
        rollout_lines.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    let all_agents = agents.list(None).unwrap();
    scan_supervisor_replies(
        &f.cas_dir,
        &project_root,
        OPS_SESSION,
        queue.as_ref(),
        &all_agents,
        &mut MirrorScanState::default(),
    );

    // Reload path (`conversation_history`): zero duplicate payload attachment cards.
    let history = queue.conversation_history(OPS_SESSION, "phone", None, 20).unwrap();
    let mirrored = history
        .iter()
        .find(|row| row.target == "operator")
        .expect("mirrored supervisor reply in history");
    let payload: crate::hub::factory_wire::OperatorReplyPayload =
        serde_json::from_str(&mirrored.prompt).unwrap();
    assert!(
        payload.attachments.is_empty(),
        "mirrored reply payload must not duplicate inline images as attachment cards"
    );
    let bound_ids: Vec<&str> = mirrored
        .attachments
        .iter()
        .map(|item| item.artifact_id.as_str())
        .collect();
    assert_eq!(
        bound_ids,
        vec![own_local_id.as_str(), own_committed_id.as_str(), revoked_after_id.as_str()]
    );

    // Real hub router + mock Cloud upstream for the committed PNG.
    let upstream = wiremock::MockServer::start().await;
    let origin = upstream.uri();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/api/artifacts/cloud-own-committed/url"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "artifact_id": "cloud-own-committed",
            "url": format!("{origin}/blob/cloud-own-committed"),
            "expires_at": (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
        })))
        .mount(&upstream)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/blob/cloud-own-committed"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(png.to_vec()))
        .mount(&upstream)
        .await;

    let sessions = [OPS_SESSION, "another-session"].map(|name| {
        let mut session = fixture_session(name);
        session.project_dir = Some(project_root.display().to_string());
        session
    });
    f.app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(sessions.to_vec())),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity { id: "machine-test".into() },
            DaemonConnector::new(SessionMultiplexer::new(4), f.events.clone()),
            f.events.clone(),
        )
        .with_auth(f.auth.clone())
        .with_effective_origin("https://controller.example")
        .with_artifact_cloud_client(crate::artifacts::cloud::ArtifactUploadClient::new(
            &upstream.uri(),
            "fixture-cloud-token",
        )),
    );

    // Same supervisor & session local + committed PNGs and existing local path resolve.
    let existing_local_id = format!(
        "local-{}",
        URL_SAFE_NO_PAD.encode(format!("{OPS_TASK}/screenshots/own-local.png"))
    );
    for allowed_id in [own_local_id.as_str(), own_committed_id.as_str(), existing_local_id.as_str()] {
        let ticket_uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{allowed_id}/ticket");
        let (status, ticket) = f.call("POST", &ticket_uri, None).await;
        assert_eq!(status, StatusCode::OK, "{ticket_uri}");
        let content_uri = format!(
            "/v1/sessions/{OPS_SESSION}/artifacts/{allowed_id}/content?t={}",
            ticket["ticket"].as_str().unwrap()
        );
        let response = f
            .app
            .clone()
            .oneshot(Request::get(&content_uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{content_uri}");
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(
            &to_bytes(response.into_body(), png.len()).await.unwrap()[..],
            &png[..]
        );
    }

    // Unrelated session cannot see same-session images.
    for id in [own_local_id.as_str(), own_committed_id.as_str(), revoked_after_id.as_str()] {
        let foreign_uri = format!("/v1/sessions/another-session/artifacts/{id}/ticket");
        assert_eq!(f.call("POST", &foreign_uri, None).await.0, StatusCode::NOT_FOUND, "{foreign_uri}");
    }

    // Foreign, unbound, pre-revoked, and code-fenced images stay unavailable.
    for denied_id in [
        revoked_before_id.as_str(),
        worker_unbound_id.as_str(),
        foreign_id.as_str(),
        fenced_id.as_str(),
    ] {
        let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{denied_id}/ticket");
        assert_eq!(f.call("POST", &uri, None).await.0, StatusCode::NOT_FOUND, "{uri}");
    }

    // Revocation after mirroring immediately closes both new tickets and an already-minted ticket.
    let (status, pre_revoke_ticket) = f
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/{revoked_after_id}/ticket"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let pre_revoke_content = format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/{revoked_after_id}/content?t={}",
        pre_revoke_ticket["ticket"].as_str().unwrap()
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(Request::get(&pre_revoke_content).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    store.revoke(&revoked_after_id, &supervisor.id, "post-mirror revoke").unwrap();
    assert_eq!(
        f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/{revoked_after_id}/ticket"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(Request::get(&pre_revoke_content).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

/// A reply's local files (GH #2987): Markdown streams only as inert text, an
/// HTML file is a page that runs with the files beside it and nothing private,
/// and a clip of any size streams by Range.
#[tokio::test]
async fn local_files_frame_pages_with_their_siblings_and_stream_large_media_by_range() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::io::{Seek, Write};
    // A host write grant can cover the fixture's temporary directory.
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let project = f.cas_dir.parent().unwrap();
    let report = project.join("report.html");
    let bytes = "<!doctype html><h1>Report</h1><script type=module src=./assets/app.js></script>";
    let write = |path: &str, bytes: &[u8]| {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    };
    write("report.html", bytes.as_bytes());
    let notes = write("notes.md", b"# Notes");
    let chart = write("chart.png", b"\x89PNG\r\n\x1a\n0000");
    let outside = project.parent().unwrap().join("outside.html");
    std::fs::write(&outside, bytes).unwrap();
    let file_id = |path: &std::path::Path| format!("file-{}", URL_SAFE_NO_PAD.encode(path.to_str().unwrap()));
    let id = file_id(&report);
    let artifact = |id: &str, action: &str| format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/{action}");
    // A sandboxed page's own requests carry an opaque origin.
    let get = |path: String| f.app.clone().oneshot(Request::get(path).header("origin", "null").body(Body::empty()).unwrap());

    // Markdown and a clip's chapter file are read by Commander from inert
    // text. An HTML file's media ticket only names it: its bytes are a page,
    // never text at the hub origin.
    let chapters = write("walk.vtt", b"WEBVTT\n\n00:00.000 --> 00:05.000\nIntro\n");
    let mut content = Vec::new();
    for (path, name, mime, served) in [(&notes, "notes.md", "text/markdown", StatusCode::OK), (&chapters, "walk.vtt", "text/vtt", StatusCode::OK), (&report, "report.html", "text/html", StatusCode::NOT_FOUND)] {
        let (status, ticket) = f.call("POST", &artifact(&file_id(path), "ticket"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((ticket["name"].as_str().unwrap(), ticket["mime"].as_str().unwrap()), (name, mime));
        content.push(format!("{}?t={}", artifact(&file_id(path), "content"), ticket["ticket"].as_str().unwrap()));
        let response = f.app.clone().oneshot(Request::get(content.last().unwrap()).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), served, "{name}");
        if served == StatusCode::OK {
            assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
            assert!(response.headers().get_all("content-security-policy").iter().any(|policy| policy == "default-src 'none'; sandbox"));
            assert_eq!(response.headers()["cache-control"], "private, no-store", "a file on disk can change");
            assert_eq!(axum::body::to_bytes(response.into_body(), 1024).await.unwrap().as_ref(), std::fs::read(path).unwrap());
        }
    }

    for refused in [&chart, &notes, &outside] {
        let (status, _) = f.call("POST", &artifact(&file_id(refused), "page"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{} is not an HTML file under a write root", refused.display());
    }
    let (status, minted) = f.call("POST", &artifact(&id, "page"), None).await;
    assert_eq!(status, StatusCode::OK);
    let page_url = minted["url"].as_str().unwrap().to_owned();
    let ticket_root = page_url.strip_suffix(&id).unwrap().to_owned();
    let response = get(page_url.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let policies: Vec<_> = response.headers().get_all("content-security-policy").iter().collect();
    assert_eq!(policies, [STAGE_CSP]);
    assert_eq!(response.headers()["content-type"], "text/html; charset=utf-8");
    assert!(!response.headers().contains_key("x-frame-options") && !response.headers().contains_key("access-control-allow-origin"));
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 4096).await.unwrap().as_ref(),
        bytes.replacen("<!doctype html>", &format!("<!doctype html>{}", stage_bridge()), 1).as_bytes(),
        "the bridge follows the doctype"
    );

    // The files beside the page, by the relative path the page names them.
    write("assets/app.js", b"import './data.js'");
    write("data.json", b"{}");
    write("chapters.vtt", b"WEBVTT");
    write("pages/detail.html", b"<h2>Detail</h2>");
    for (path, mime, body) in [
        ("assets/app.js", "text/javascript", b"import './data.js'".to_vec()),
        ("data.json", "application/json", b"{}".to_vec()),
        ("chapters.vtt", "text/vtt", b"WEBVTT".to_vec()),
        ("chart.png", "image/png", b"\x89PNG\r\n\x1a\n0000".to_vec()),
        ("pages/detail.html", "text/html; charset=utf-8", [stage_bridge().as_bytes(), b"<h2>Detail</h2>"].concat()),
    ] {
        let response = get(format!("{ticket_root}{path}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()["content-type"], mime, "{path}");
        assert_eq!(response.headers()["access-control-allow-origin"], "*", "{path}: the page's own origin is opaque");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        let policies: Vec<_> = response.headers().get_all("content-security-policy").iter().collect();
        assert_eq!(policies, [STAGE_CSP], "{path}");
        assert_eq!(axum::body::to_bytes(response.into_body(), 4096).await.unwrap().as_ref(), body.as_slice(), "{path}");
    }

    // Nothing above the page's directory, nothing private, no untyped file and
    // no other file card: each is a plain 404 under Commander's own policy.
    for private in [".git/config.js", ".cas/state.json", "transcripts/turn.json", "sessions/live.json", "nested/.git/hooks.js", ".env", "key.pem"] {
        write(private, b"{}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, project.join("escape.html")).unwrap();
    for refused in [
        ".git/config.js", ".cas/state.json", "transcripts/turn.json", "sessions/live.json", "nested/.git/hooks.js",
        ".env", "key.pem", "escape.html", "missing.js", "assets", "%2e%2e/outside.html", "assets/%2e%2e/%2e%2e/outside.html",
        &file_id(&chart), &file_id(&outside),
    ] {
        let response = get(format!("{ticket_root}{refused}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{refused}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{refused}");
        assert!(!response.headers().contains_key("access-control-allow-origin"), "{refused}");
    }

    // A sibling's real target stays in the page's own directory. A link that
    // leads up to another readable project file is refused; one that stays is not.
    #[cfg(unix)]
    {
        let detail = project.join("pages/detail.html");
        write("pages/local.json", b"[]");
        std::os::unix::fs::symlink(project.join("data.json"), project.join("pages/up.json")).unwrap();
        std::os::unix::fs::symlink(project.join("assets"), project.join("pages/up")).unwrap();
        std::os::unix::fs::symlink(project.join("pages/local.json"), project.join("pages/alias.json")).unwrap();
        let (status, minted) = f.call("POST", &artifact(&file_id(&detail), "page"), None).await;
        assert_eq!(status, StatusCode::OK);
        let nested_root = minted["url"].as_str().unwrap().strip_suffix(&file_id(&detail)).unwrap().to_owned();
        for (path, expected) in [("local.json", StatusCode::OK), ("alias.json", StatusCode::OK),
            ("up.json", StatusCode::NOT_FOUND), ("up/app.js", StatusCode::NOT_FOUND)] {
            let response = get(format!("{nested_root}{path}")).await.unwrap();
            assert_eq!(response.status(), expected, "{path}");
            assert_eq!(response.headers().contains_key("access-control-allow-origin"), expected == StatusCode::OK, "{path}");
        }
    }

    // A clip past the old 10 and 25 MiB caps seeks to its last bytes, as a
    // file card and as the page's sibling.
    let clip = project.join("walk.mp4");
    let size = 26 * 1024 * 1024 + 3;
    let mut file = std::fs::File::create(&clip).unwrap();
    file.write_all(b"\0\0\0\x18ftypmp42").unwrap();
    file.seek(std::io::SeekFrom::Start(size - 3)).unwrap();
    file.write_all(b"end").unwrap();
    drop(file);
    let (status, ticket) = f.call("POST", &artifact(&file_id(&clip), "ticket"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ticket["mime"], "video/mp4");
    let card = format!("{}?t={}", artifact(&file_id(&clip), "content"), ticket["ticket"].as_str().unwrap());
    for (path, origin) in [(card, None), (format!("{ticket_root}walk.mp4"), Some("*"))] {
        let response = f.app.clone().oneshot(Request::get(&path).header("range", "bytes=-3").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{path}");
        assert_eq!(response.headers()["content-type"], "video/mp4");
        assert_eq!(response.headers()["accept-ranges"], "bytes");
        assert_eq!(response.headers()["content-range"], format!("bytes {}-{}/{size}", size - 3, size - 1).as_str());
        assert_eq!(response.headers().get("access-control-allow-origin").map(|value| value.to_str().unwrap()), origin);
        assert_eq!(axum::body::to_bytes(response.into_body(), 16).await.unwrap().as_ref(), b"end");
    }

    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    assert_eq!(f.app.clone().oneshot(Request::get(&content[0]).body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    for path in [page_url, format!("{ticket_root}data.json")] {
        assert_ne!(get(path).await.unwrap().status(), StatusCode::OK);
    }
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
            // A working session, not five minutes: a clip left open keeps seeking.
            assert!(expires > chrono::Utc::now() + chrono::Duration::hours(7));
            assert!(expires <= chrono::Utc::now() + chrono::Duration::hours(8));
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
        // A published artifact never changes under its id.
        assert_eq!(response.headers()["cache-control"], "private, max-age=28800, immutable");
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
    let expired = f.auth.issue_media_ticket(&context, OPS_SESSION, "art-video", now - chrono::Duration::hours(9)).unwrap().ticket;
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
    use sha2::Digest;
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let images = f.hub_root.join("theme/images");
    std::fs::create_dir_all(&images).unwrap();
    let dusk = b"\xff\xd8\xff\xe0 dusk";
    let id = format!("{:x}", sha2::Sha256::digest(dusk))[..16].to_owned();
    std::fs::write(images.join(&id), dusk).unwrap();
    // An image that is no longer the bytes its id names is not shown.
    std::fs::write(images.join("fedcba9876543210"), dusk).unwrap();

    let get = |id: &str| {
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
    let kept = get(&id).await.unwrap();
    assert_eq!(kept.status(), StatusCode::OK);
    assert_eq!(kept.headers()["content-type"], "image/jpeg");
    assert_eq!(to_bytes(kept.into_body(), usize::MAX).await.unwrap(), dusk.as_slice());
    for absent in ["fedcba9876543210", "0000000000000000", "state.json"] {
        assert_eq!(get(absent).await.unwrap().status(), StatusCode::NOT_FOUND, "{absent}");
    }
}

/// The catalog names each team theme's picture. The hub answers for one it
/// holds under that name, to a paired device only, and forgets the ones no
/// entry names any more.
#[tokio::test]
async fn team_theme_pictures_are_named_by_the_catalog_and_served_from_the_hub() {
    use serde_json::json;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, Request as CloudRequest, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: cloud.uri(),
        default_team_id: Some("fixture".into()),
        token: Some("fixture-token".into()),
        ..Default::default()
    }.save_user().unwrap();
    Mock::given(method("GET"))
        .and(path_regex("^/api/teams/fixture/themes(/[^/]+)?$"))
        .respond_with(|request: &CloudRequest| {
            let entry = |name: &str| json!({
                "id": format!("theme-{name}"), "name": name, "description": "", "author": {"user_id": "fixture"},
                "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
                "spec": {"name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"}},
            });
            ResponseTemplate::new(200).set_body_json(match request.url.path_segments().unwrap().nth(4) {
                Some(name) => json!({"theme": entry(name)}),
                None => json!({"themes": [entry("Rose"), entry("Moss")]}),
            })
        })
        .mount(&cloud).await;

    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let (status, catalog) = f.call("GET", "/v1/theme/library", None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let key = |at: usize| catalog["themes"][at]["thumbnail"].as_str().unwrap().to_owned();
    let (rose, moss) = (key(0), key(1));
    assert!(rose.len() == 16 && rose != moss, "{catalog}");

    let pictures = f.hub_root.join("theme/thumbnails");
    std::fs::create_dir_all(&pictures).unwrap();
    let dusk = b"\xff\xd8\xff\xe0 dusk";
    for held in [format!("{rose}-dark"), "0000000000000000-dark".into()] {
        std::fs::write(pictures.join(held), dusk).unwrap();
    }
    let uri = |key: &str| format!("/v1/theme/library/thumbnail?name=Rose&key={key}&scheme=dark");

    let held = f.response("GET", &uri(&rose), None).await;
    assert_eq!(held.status(), StatusCode::OK);
    assert_eq!(held.headers()["content-type"], "image/jpeg");
    assert_eq!(to_bytes(held.into_body(), usize::MAX).await.unwrap(), dusk.as_slice());
    // Under a key that is not this entry's there is no picture, and the card keeps its palette.
    assert_eq!(f.response("GET", &uri(&moss), None).await.status(), StatusCode::NO_CONTENT);
    let unpaired = Request::builder().uri(uri(&rose)).header("origin", "https://controller.example").body(Body::empty()).unwrap();
    assert_eq!(f.app.clone().oneshot(unpaired).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    assert_eq!(f.call("GET", "/v1/theme/library", None).await.1, catalog);
    let left: Vec<_> = std::fs::read_dir(&pictures).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(left, [format!("{rose}-dark")]);
}
