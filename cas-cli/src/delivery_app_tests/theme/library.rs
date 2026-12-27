//! The team theme library through the `cas` application: a library photo
//! round trip through the real MCP `theme` tool, and autosave replay, whose
//! applied themes are reported to Cloud with the hub's machine identity.
mod scene;

use std::path::Path;
use std::{collections::BTreeMap, sync::Mutex};

use base64::Engine;
use cas_cloud::CloudConfig;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::json;
use sha2::{Digest, Sha256};
use wiremock::matchers::{body_bytes, body_json, header, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::hub::HubRuntimePaths;
use crate::mcp::{CasCore, CasService};
use crate::test_env_guard::TestEnvGuard;
use crate::theme::capture::Shots;
use crate::theme::library::{MAX_LIBRARY_SCENE_BYTES, MAX_LIBRARY_SPEC_BYTES, ThemeLibrary};
use crate::theme::ops::Themes;
use crate::theme::store::{Author, is_staging_name};
use crate::theme::{Background, PerScheme, RefusalCode, Scheme, ThemeSpec, css};

#[tokio::test]
async fn theme_library_round_trips_team_entries_and_reports_cloud_refusals() {
    let first = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../hub-web/scenes/claw-clip.html"
    ));
    let scene = first.replace(
        "</svg>",
        r#"<image href="data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PHBhdGggZmlsbD0iI2Q4YjI2NCIgZD0iTTEgOFE4IDAgMTUgMVExNiAxMiAxIDhaIi8+PC9zdmc+" width="1" height="1"/></svg>"#,
    );
    let large_inline = format!(
        "{scene}{}",
        " ".repeat(48 * 1024 - scene.len())
    );
    for scene in [None, Some(scene), Some(large_inline)] {
        round_trip(scene).await;
    }
    round_trip_photo().await;
}

#[tokio::test]
async fn autosave_replays_offline_without_overwriting_a_competing_theme() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    use crate::theme::ops::SetRequest;
    use crate::theme::store::{Intent, ThemeChoice, ThemeStore};
    use std::sync::{Arc, atomic::{AtomicBool, AtomicU16, Ordering}};

    const LIBRARY: &str = "/api/teams/team-a/themes";
    const CLEANUP: &str = "Cleanup";
    let server = MockServer::start().await;
    let offline = Arc::new(AtomicBool::new(true));
    let list_status = Arc::new(AtomicU16::new(200));
    let rows = Arc::new(Mutex::new(BTreeMap::<String, serde_json::Value>::new()));
    let name = "Rose";
    let incumbent = json!({
        "id": "competing-id", "name": name, "description": "Another writer's theme",
        "author": {"user_id": "other"}, "machine": "other",
        "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
        "spec": {"name": name, "seeds": {"canvas": "#101A15", "accent": "#6FCF97"}},
    });
    let fixture_rows = Arc::clone(&rows);
    let fixture_offline = Arc::clone(&offline);
    let fixture_list_status = Arc::clone(&list_status);
    let fixture_incumbent = Mutex::new(Some(incumbent.clone()));
    Mock::given(path_regex(format!("^{LIBRARY}(?:/[^/]+)?$")))
        .and(header("Authorization", "Bearer fixture-token"))
        .respond_with(move |request: &Request| {
            let reply = |status, body| ResponseTemplate::new(status).set_body_json(body);
            let missing = || reply(404, json!({"error": "not_found"}));
            if fixture_offline.load(Ordering::SeqCst) {
                return reply(503, json!({"error": "unavailable"}));
            }
            let mut rows = fixture_rows.lock().unwrap();
            let entry_name = urlencoding::decode(request.url.path().strip_prefix(LIBRARY).unwrap().trim_start_matches('/')).unwrap();
            match request.method.as_str() {
                "GET" if entry_name.is_empty() => {
                    match fixture_list_status.load(Ordering::SeqCst) {
                        401 => reply(401, json!({"error": "unauthorized"})),
                        403 => reply(403, json!({"error": "forbidden"})),
                        _ => reply(200, json!({"themes": rows.values().collect::<Vec<_>>()})),
                    }
                }
                "GET" => rows.get(entry_name.as_ref()).map_or_else(missing, |row| reply(200, json!({"theme": row}))),
                "PUT" => {
                    let body: serde_json::Value = request.body_json().unwrap();
                    assert!(is_staging_name(&entry_name), "autosave PUT must never address a public name");
                    assert!(!rows.contains_key(entry_name.as_ref()), "autosave repeated the staging PUT");
                    let row = json!({
                        "id": if body["spec"]["name"] == name { "staged-id" } else { "cleanup-stage" },
                        "name": entry_name, "description": body["description"],
                        "author": {"user_id": "fixture"}, "machine": body["machine"],
                        "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
                        "spec": body["spec"],
                    });
                    rows.insert(entry_name.into_owned(), row.clone());
                    reply(201, json!({"theme": row}))
                }
                "PATCH" => {
                    let body: serde_json::Value = request.body_json().unwrap();
                    let new_name = body["name"].as_str().unwrap();
                    if new_name == name && let Some(other) = fixture_incumbent.lock().unwrap().take() {
                        rows.insert(name.to_owned(), other);
                    }
                    if new_name == CLEANUP {
                        let mut copy = rows[entry_name.as_ref()].clone();
                        copy["id"] = json!("cleanup-existing");
                        copy["name"] = json!(CLEANUP);
                        rows.insert(CLEANUP.to_owned(), copy);
                    }
                    if rows.contains_key(new_name) {
                        return reply(409, json!({"error": "name_taken"}));
                    }
                    let Some(mut row) = rows.remove(entry_name.as_ref()) else { return missing() };
                    row["name"] = json!(new_name);
                    row["spec"]["name"] = json!(new_name);
                    rows.insert(new_name.to_owned(), row);
                    // The rename committed and its response was lost.
                    reply(503, json!({"error": "unavailable"}))
                }
                "DELETE" if is_staging_name(&entry_name) => reply(403, json!({"error": "forbidden"})),
                _ => ResponseTemplate::new(405),
            }
        })
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let fixture = tempfile::tempdir().unwrap();
        let hub = fixture.path().join("hub");
        let config_path = fixture.path().join("cloud.json");
        let mut config = CloudConfig {
            endpoint,
            default_team_id: Some("team-a".into()),
            ..Default::default()
        };
        config.save_to(&config_path).unwrap();
        let themes = Themes::new(&hub);
        let store = || ThemeStore::new(&hub);
        let now = chrono::Utc::now();
        let spec = json!({"name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"}});
        let without_capture = |_: &Path, _: &ThemeChoice| Ok(Shots { captures: vec![], unreadable: vec![] });
        let preview = themes.preview_with(spec.clone(), now, without_capture).unwrap();
        store().set(ThemeChoice::Colourway("moss".into()), Author::operator(), Intent::Manual, now).unwrap();
        store().retry_library_saves().unwrap();
        assert!(rows.lock().unwrap().is_empty());
        assert!(themes.read(now).unwrap()["current"].get("library_save").is_none());

        let applied = themes.set(
            Author { name: "fixture-agent".into(), role: "standard".into() },
            SetRequest { preview_id: Some(preview.preview_id.clone()), intent: Some("requested".into()), ..Default::default() },
            now,
        ).unwrap();
        assert_eq!(applied["library_save"]["status"], "pending");
        store().retry_library_saves().unwrap(); // Signed out.
        config.token = Some("fixture-token".into());
        config.save_to(&config_path).unwrap();
        store().retry_library_saves().unwrap(); // Cloud is down.
        let pending = store().set_from_history(&preview.preview_id, Author::operator(), Intent::Manual, now).unwrap();
        let pending = json!(pending.current.unwrap());
        assert_eq!(pending["library_save"]["status"], "pending");
        assert_eq!(pending["author"]["role"], "operator");
        assert_eq!(pending["id"], preview.preview_id);
        assert!(rows.lock().unwrap().is_empty());
        let ids = [preview.preview_id.clone()];
        assert_eq!(store().save_history(&ids, "team-other").unwrap_err().code, RefusalCode::OutOfBounds);
        assert_eq!(store().save_history(&ids, "team-a").unwrap(), ids.to_vec());
        assert_eq!(themes.read(now).unwrap()["current"], pending);

        offline.store(false, Ordering::SeqCst);
        store().retry_library_saves().unwrap();
        assert_eq!(themes.read(now).unwrap()["current"]["library_save"]["status"], "pending");
        list_status.store(401, Ordering::SeqCst);
        store().retry_library_saves().unwrap(); // New store, as after hub restart.
        let signed_out = themes.read(now).unwrap();
        assert_eq!(signed_out["current"], pending);
        assert_eq!(signed_out["history"][0]["library_save"]["status"], "pending");
        list_status.store(403, Ordering::SeqCst);
        store().retry_library_saves().unwrap();
        let refused = themes.read(now).unwrap();
        assert_eq!(refused["current"]["library_save"]["status"], "refused");
        assert_eq!(refused["current"]["library_save"]["code"], "out_of_bounds");
        assert_eq!(refused["current"]["choice"], pending["choice"]);
        assert_eq!(refused["current"]["set_at"], pending["set_at"]);
        assert_eq!(refused["history"][0]["library_save"], refused["current"]["library_save"]);
        list_status.store(200, Ordering::SeqCst);
        let saved_name = {
            let mut rows = rows.lock().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows.remove(name), Some(incumbent));
            let (saved_name, row) = rows.first_key_value().unwrap();
            assert_ne!(saved_name, name);
            assert_eq!(row["id"], "staged-id");
            assert_eq!(row["spec"]["seeds"], spec["seeds"]);
            saved_name.clone()
        };

        themes.set(
            Author { name: "fixture-agent".into(), role: "standard".into() },
            SetRequest { preview_id: Some(preview.preview_id.clone()), intent: Some("requested".into()), ..Default::default() },
            now,
        ).unwrap();
        store().retry_library_saves().unwrap();
        let saved = themes.read(now).unwrap()["current"].clone();
        assert_eq!(saved["library_id"], "staged-id");
        assert_eq!(saved["library_save"], json!({"status": "saved", "name": saved_name}));
        {
            let rows = rows.lock().unwrap();
            assert_eq!(rows.keys().collect::<Vec<_>>(), [&saved_name]);
        }

        let mut cleanup = spec.clone();
        cleanup["name"] = json!(CLEANUP);
        let cleanup = themes.preview_with(cleanup, now, without_capture).unwrap();
        store().set(ThemeChoice::Custom(cleanup.theme), Author::operator(), Intent::Manual, now).unwrap();
        store().retry_library_saves().unwrap();
        let cleanup = themes.read(now).unwrap();
        assert_eq!(cleanup["current"]["library_save"]["code"], "out_of_bounds");
        assert_eq!(cleanup["history"][0]["library_save"], cleanup["current"]["library_save"]);

        // A legacy history photo can remain applied after its cached file
        // is lost. Reapplying it must surface the save refusal.
        let mut photo = preview.theme;
        photo.background = Some(PerScheme::Both(Background { id: "0123456789abcdef".into(), media_type: "image/png".into() }));
        let history = store().set(ThemeChoice::Custom(photo), Author::operator(), Intent::Manual, now).unwrap();
        store().retry_library_saves().unwrap();
        let refusal = themes.read(now).unwrap()["current"].clone();
        assert_eq!(refusal["library_save"]["code"], "image_refused");
        assert_eq!(refusal["id"], history.current.unwrap().id);

        let mut oversized = spec.clone();
        oversized["css"] = json!(" ".repeat(MAX_LIBRARY_SPEC_BYTES));
        let preview = themes.preview_with(oversized, now, without_capture).unwrap();
        store().set(ThemeChoice::Custom(preview.theme), Author::operator(), Intent::Manual, now).unwrap();
        store().retry_library_saves().unwrap();
        let refusal = themes.read(now).unwrap()["current"].clone();
        assert_eq!(refusal["library_save"]["code"], "library_spec_too_large");
    })
    .await
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    let saved_specs = requests.iter()
        .filter(|req| req.method.as_str() == "PUT" && req.url.path().starts_with(LIBRARY))
        .map(|req| req.body_json::<serde_json::Value>().unwrap()["spec"]["name"].clone())
        .collect::<Vec<_>>();
    assert_eq!(saved_specs, [json!(name), json!(CLEANUP)]);
    assert_eq!(requests.iter().filter(|req| req.method.as_str() == "PATCH").count(), 3);
}

async fn round_trip(scene: Option<String>) {
    let server = MockServer::start().await;
    let library_path = "/api/teams/team-a/themes";
    let entry_path = "/api/teams/team-a/themes/Rose%20%2F%20%E9%9B%AA";
    let name = "Rose / 雪";
    let description = "Quiet rose\nwith a hint of snow.";
    let mut entry = json!({
        "id": "theme-1", "name": name, "description": description,
        "author": {"user_id":"operator-a", "email":"operator@example.test"},
        "machine": "soundwave", "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
    });
    let auth = || header("Authorization", "Bearer fixture-token");
    Mock::given(method("GET"))
        .and(path(library_path))
        .and(auth())
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"themes": [entry.clone()]})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut spec: ThemeSpec = serde_json::from_value(json!({
        "name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
    }))
    .unwrap();
    spec.scene = scene;
    entry["spec"] = json!(spec);
    for (status, description, machine) in
        [(201u16, description, "soundwave"), (200, "", "prowl")]
    {
        let mut saved = entry.clone();
        saved["machine"] = json!(machine);
        saved["description"] = json!(description);
        Mock::given(method("PUT"))
            .and(path(entry_path))
            .and(auth())
            .and(body_json(
                json!({"spec": spec, "description": description, "machine": machine}),
            ))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"theme": saved})))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(entry_path))
        .and(auth())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"theme": entry})))
        .expect(1)
        .mount(&server)
        .await;

    for (verb, path_value, status) in [
        ("GET", "/api/teams/team-a/themes/missing", 404u16),
        (
            "GET",
            "/api/teams/team-b/themes/Rose%20%2F%20%E9%9B%AA",
            403,
        ),
    ] {
        Mock::given(method(verb))
            .and(path(path_value))
            .and(auth())
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
    }

    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let a = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
        let b = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-b").unwrap();
        let mut draft = spec.clone();
        draft.name = "Draft".into();
        let saved = a
            .save(draft, Some("  Rose / 雪  "), Some(description), "soundwave")
            .unwrap();
        assert_eq!(
            (
                saved.name.as_str(),
                saved.description.as_str(),
                saved.machine()
            ),
            (name, description, Some("soundwave"))
        );
        let listed = a.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, saved.id);
        assert_eq!(listed[0].description, description);
        assert!(json!(listed[0]).get("spec").is_none());
        let second_machine =
            ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
        let loaded = second_machine.get(name).unwrap().content.spec;
        assert_eq!(loaded, spec);
        assert_eq!(
            crate::theme::solve(&loaded).unwrap().theme.scene,
            spec.scene
        );
        let updated = a.save(spec.clone(), None, None, "prowl").unwrap();
        assert_eq!(
            (updated.id.as_str(), updated.description.as_str(), updated.machine()),
            (saved.id.as_str(), "", Some("prowl"))
        );

        if spec.scene.is_none() {
            let mut large = spec;
            large.css = Some(" ".repeat(65_536));
            assert_eq!(
                a.save(large, Some("oversized"), None, "prowl")
                    .unwrap_err()
                    .code,
                RefusalCode::LibrarySpecTooLarge
            );
        }
        assert_eq!(
            a.get("missing").unwrap_err().code,
            RefusalCode::LibraryNotFound
        );
        assert_eq!(
            b.get(name).unwrap_err().code,
            RefusalCode::LibraryUnavailable
        );
    })
    .await
    .unwrap();
}

async fn round_trip_photo() {
    use crate::theme::store::{Intent, ThemeChoice, ThemeStore};
    use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

    const LOST_RENAME: &str = "Dusk after reconnect";
    const BEGIN_FORBIDDEN: u8 = 1;
    const SIGNED_URL_EXPIRED: u8 = 2;
    const COMPLETE_FORBIDDEN: u8 = 3;
    let server = MockServer::start().await;
    let endpoint = server.uri();
    let bytes = base64::engine::general_purpose::STANDARD.decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQWXkGAAJeAYoQeoHSAAAAAElFTkSuQmCC",
    ).unwrap();
    let digest =
        json!({"size_bytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(&bytes))});
    let attachment = json!({"artifact_id": "photo-1"});
    let spec = json!({
        "name": "Photo", "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
        "css": ".conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }",
    });
    let portable = serde_json::from_value::<ThemeSpec>(spec.clone()).unwrap();
    let entry = json!({"theme": {
        "id": "theme-photo", "name": "Photo", "description": "A dusk photo", "machine": "first",
        "author": {"user_id": "fixture"}, "created_at": "2026-12-07T04:00:00Z",
        "updated_at": "2026-12-07T04:00:00Z", "spec": portable,
        "background_image": {"artifact_id": "photo-1", "mime": "image/png",
            "size_bytes": digest["size_bytes"], "sha256": digest["sha256"]},
    }});
    const THEMES: &str = "/api/teams/team-a/themes";
    let entry_path = "/api/teams/team-a/themes/Photo";
    let auth = || header("Authorization", "Bearer fixture-token");
    let upload_failure = Arc::new(AtomicU8::new(0));
    let reply = |step, success: ResponseTemplate| {
        let upload_failure = Arc::clone(&upload_failure);
        move |_: &Request| {
            if upload_failure.load(Ordering::SeqCst) == step {
                ResponseTemplate::new(403)
            } else {
                success.clone()
            }
        }
    };
    Mock::given(method("POST"))
        .and(path("/api/artifacts/begin"))
        .and(auth())
        .and(body_json(json!({
            "purpose": "theme_image", "team_id": "team-a", "name": "Commander background", "reuse": true,
            "mime": "image/png", "size_bytes": digest["size_bytes"], "sha256": digest["sha256"],
        })))
        .respond_with(reply(BEGIN_FORBIDDEN, ResponseTemplate::new(201).set_body_json(json!({
            "artifact_id": "photo-1", "upload_url": format!("{endpoint}/signed/upload?fixture=upload"),
            "required_headers": {"x-object-fixture": "private"},
        }))))
        .expect(4).mount(&server).await;
    Mock::given(method("PUT"))
        .and(path("/signed/upload"))
        .and(header("x-object-fixture", "private"))
        .and(header("Content-Type", "image/png"))
        .and(body_bytes(bytes.clone()))
        .respond_with(reply(SIGNED_URL_EXPIRED, ResponseTemplate::new(200)))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/artifacts/photo-1/complete"))
        .and(auth())
        .and(body_json(digest.clone()))
        .respond_with(reply(COMPLETE_FORBIDDEN, ResponseTemplate::new(200).set_body_json(json!({}))))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT")).and(path(entry_path)).and(auth())
        .and(body_json(json!({"spec": portable, "description": "A dusk photo", "machine": "first", "background_image": attachment})))
        .respond_with(ResponseTemplate::new(201).set_body_json(entry.clone()))
        .expect(1).mount(&server).await;
    let mut other = entry["theme"].clone();
    other["id"] = json!("theme-other");
    other["name"] = json!("Other");
    other["spec"]["name"] = json!("Other");
    let rows = Mutex::new(BTreeMap::from([("Photo".to_owned(), entry["theme"].clone()), ("Other".to_owned(), other)]));
    Mock::given(path_regex(format!("^{THEMES}(?:/[^/]+)?$")))
        .and(auth())
        .respond_with(move |request: &Request| {
            let reply = |status, body| ResponseTemplate::new(status).set_body_json(body);
            let missing = || reply(404, json!({"error": "not_found"}));
            let mut rows = rows.lock().unwrap();
            let suffix = request.url.path().strip_prefix(THEMES).unwrap();
            let name = urlencoding::decode(suffix.trim_start_matches('/')).unwrap();
            if suffix.is_empty() && request.method.as_str() == "GET" {
                return reply(200, json!({"themes": rows.values().collect::<Vec<_>>()}));
            }
            match request.method.as_str() {
                "GET" => rows.get(name.as_ref()).map_or_else(missing, |theme| reply(200, json!({"theme": theme}))),
                "PATCH" => {
                    let body: serde_json::Value = request.body_json().unwrap();
                    let new_name = body["name"].as_str().unwrap();
                    assert_eq!(body, json!({"name": new_name}));
                    if !rows.contains_key(name.as_ref()) { return missing() }
                    if name != new_name && rows.contains_key(new_name) {
                        return reply(409, json!({"error": "name_taken"}));
                    }
                    let mut theme = rows.remove(name.as_ref()).unwrap();
                    theme["name"] = json!(new_name);
                    theme["spec"]["name"] = json!(new_name);
                    rows.insert(new_name.to_owned(), theme.clone());
                    if new_name == LOST_RENAME {
                        return reply(503, json!({"error": "unavailable"}));
                    }
                    reply(200, json!({"theme": theme}))
                }
                "PUT" if is_staging_name(&name) => {
                    let body: serde_json::Value = request.body_json().unwrap();
                    assert_ne!(body["spec"]["seeds"]["canvas"], "#EFE6EC", "the old photo must not be saved again");
                    reply(403, json!({"error": "forbidden"}))
                }
                "DELETE" if name == "Offline" => reply(503, json!({"error": "unavailable"})),
                "DELETE" if rows.remove(name.as_ref()).is_some() => reply(200, json!({"deleted": true})),
                "DELETE" => missing(),
                _ => ResponseTemplate::new(405),
            }
        })
        .mount(&server).await;
    Mock::given(method("GET")).and(path("/api/artifacts/photo-1/url")).and(auth())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "artifact_id": "photo-1", "url": format!("{endpoint}/signed/download?fixture=download"),
            "mime": "image/png", "size_bytes": digest["size_bytes"],
        })))
        .expect(3).mount(&server).await;
    let mut tampered = bytes.clone();
    *tampered.last_mut().unwrap() ^= 1;
    let mut too_long = bytes.clone();
    too_long.push(0);
    for body in [tampered, too_long, bytes.clone()] {
        Mock::given(method("GET"))
            .and(path("/signed/download"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }

    let env = TestEnvGuard::temp_home();
    let root = env.home().join(".cas");
    CloudConfig {
        endpoint: endpoint.clone(),
        token: Some("fixture-token".into()),
        team_id: Some("team-a".into()),
        default_team_id: Some("team-a".into()),
        ..Default::default()
    }.save_to_cas_dir(&root).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.register_agent("theme-fixture".into(), "theme-fixture".into(), None).unwrap();
    let agent_store = core.open_agent_store().unwrap();
    let mut agent = agent_store.get("theme-fixture").unwrap();
    agent.role = crate::types::AgentRole::Standard;
    agent_store.update(&agent).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let hub = HubRuntimePaths::for_home(env.home());
    let target_root = hub.root().to_owned();
    let store = ThemeStore::new(&target_root);
    let endpoint_for_preview = endpoint.clone();
    tokio::task::spawn_blocking(move || {
        let fixture = tempfile::tempdir().unwrap();
        let source = Themes::new(&fixture.path().join("source"));
        let target = Themes::new(&target_root);
        let first = ThemeLibrary::new(&endpoint_for_preview, "fixture-token".into(), "team-a").unwrap();
        let second = ThemeLibrary::new(&endpoint_for_preview, "fixture-token".into(), "team-a").unwrap();
        let now = chrono::Utc::now();
        let looked = |_: &Path, _: &_| {
            Ok(Shots {
                captures: vec![],
                unreadable: vec![],
            })
        };
        let file = fixture.path().join("fixture.png");
        let mut local = spec;
        local["background_image"] = json!(file);
        let local_spec: ThemeSpec = serde_json::from_value(local.clone()).unwrap();
        std::fs::write(&file, b"GIF89a").unwrap();
        assert_eq!(
            first
                .save(local_spec.clone(), None, None, "first")
                .unwrap_err()
                .code,
            RefusalCode::ImageRefused
        );
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(css::MAX_IMAGE_BYTES + 1)
            .unwrap();
        assert_eq!(
            first
                .save(local_spec, None, None, "first")
                .unwrap_err()
                .code,
            RefusalCode::ImageRefused
        );
        std::fs::write(&file, &bytes).unwrap();

        let preview = source.preview_with(local, now, looked).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(preview.report_path).unwrap()).unwrap();
        assert!(saved["spec"].get("background_image").is_none());
        std::fs::remove_file(file).unwrap();
        first
            .save(
                source.library_spec(Some(&preview.preview_id)).unwrap(),
                None,
                Some("A dusk photo"),
                "first",
            )
            .unwrap();

        let get = || second.get("Photo").unwrap().content;
        let target_preview = |theme| target.preview_library_with_for_test(&second, theme, now, looked);
        let mut oversized = get();
        let Some(PerScheme::Both(photo)) = &mut oversized.background_image else { panic!("single photo") };
        photo.size_bytes = css::MAX_IMAGE_BYTES + 1;
        assert_eq!(
            target_preview(oversized).unwrap_err().code,
            RefusalCode::ImageRefused
        );
        let mut invalid_css = get();
        invalid_css.spec.css =
            Some(".conversation-shell { background: url(https://example.test/file); }".into());
        assert_eq!(
            target_preview(invalid_css).unwrap_err().code,
            RefusalCode::CssLoadsFile
        );
        for _ in 0..2 {
            assert_eq!(
                target_preview(get()).unwrap_err().code,
                RefusalCode::ImageRefused
            );
        }
        assert!(!target_root.join("theme/images").exists());

        let restored = target_preview(get()).unwrap();
        assert_eq!(restored.preview_id, preview.preview_id);
        assert!(restored.report.pairs.iter().all(|pair| pair.pass));
        let id = restored.theme.background.unwrap().get(Scheme::Light).id.clone();
        let kept = target_root.join("theme/images").join(id);
        assert_eq!(std::fs::read(&kept).unwrap(), bytes);
        let competing = target.preview_with(json!({
            "name": "Photo", "seeds": {"canvas": "#101A15", "accent": "#6FCF97"},
        }), now, looked).unwrap();
        ThemeStore::new(&target_root).set(
            ThemeChoice::Custom(competing.theme), Author::operator(), Intent::Manual, now,
        ).unwrap();
        let apply = || {
            target.set_from_library(
                Author::operator(),
                get(),
                None, // An applied theme persisted by a version that did not track its library ID.
                restored.preview_id.clone(),
                Some("requested".into()),
                now,
            )
        };
        assert_eq!(apply().unwrap()["id"], restored.preview_id);
        assert_eq!(std::fs::read(&kept).unwrap(), bytes);
        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        std::fs::write(&kept, corrupt).unwrap();
        assert_eq!(apply().unwrap_err().code, RefusalCode::ImageRefused);
        assert_eq!(target.read(now).unwrap()["revision"], 2);
        std::fs::write(kept, bytes).unwrap();
    })
    .await
    .unwrap();

    let tool = async |args: serde_json::Value, error: Option<&str>| {
        let result = service.theme(Parameters(serde_json::from_value(args).unwrap())).await.unwrap();
        assert_eq!(result.is_error.unwrap_or(false), error.is_some());
        let body = result.structured_content.unwrap();
        assert_eq!(body["code"].as_str(), error, "{body}");
        body
    };
    let read = json!({"action": "read"});
    let list = json!({"action": "list"});
    let before = tool(read.clone(), None).await;
    assert_eq!(before["current"]["library_save"]["status"], "pending");
    assert_eq!(before["history"][1]["library_save"]["status"], "pending");
    let catalog = tool(list.clone(), None).await;
    for invalid in ["", "a\nb", "Photo\n", &"雪".repeat(41)] {
        tool(json!({"action": "rename", "name": "Photo", "new_name": invalid}), Some("out_of_bounds")).await;
    }
    tool(json!({"action": "rename", "name": "Photo", "new_name": "Other"}), Some("library_name_taken")).await;
    assert_eq!(tool(list.clone(), None).await, catalog);
    assert_eq!(tool(read.clone(), None).await["current"], before["current"]);

    let new_name = "Dusk / 雪";
    let renamed = tool(json!({"action": "rename", "name": "Photo", "new_name": new_name}), None).await;
    let mut metadata = catalog["themes"][1].clone();
    metadata["name"] = json!(new_name);
    assert_eq!(renamed["theme"], metadata);
    assert_eq!(renamed["warning"], serde_json::Value::Null);
    let after = tool(read.clone(), None).await;
    let mut current = before["current"].clone();
    current["choice"]["custom"]["name"] = json!(new_name);
    current["library_id"] = json!("theme-photo");
    current["library_save"] = json!({"status": "saved", "name": new_name});
    assert_eq!(after["current"], current);
    assert_eq!(after["history"][0]["name"], new_name);
    assert_eq!(after["history"][0]["library_save"], current["library_save"]);
    assert_eq!(after["history"][1], before["history"][1]);
    assert_eq!(after["set_at"], before["set_at"]);

    let drain = async || {
        let store = store.clone();
        tokio::task::spawn_blocking(move || store.retry_library_saves().unwrap()).await.unwrap();
    };
    drain().await;
    let replayed = tool(read.clone(), None).await;
    assert_eq!(replayed["current"], current);
    assert_eq!(replayed["history"][1]["library_save"]["code"], "out_of_bounds");

    let original_preview = json!({
        "action": "set", "preview_id": before["current"]["id"], "intent": "requested",
    });
    tool(original_preview.clone(), None).await;
    let replay_pending = tool(read.clone(), None).await;
    tool(json!({"action": "rename", "name": "Other", "new_name": "Photo"}), None).await;
    tool(json!({"action": "rename", "name": "Photo", "new_name": "Other"}), None).await;
    assert_eq!(tool(read.clone(), None).await["current"], replay_pending["current"]);
    drain().await;
    let reapplied = tool(read.clone(), None).await;
    assert_eq!(reapplied["current"]["id"], current["id"]);
    assert_eq!(reapplied["current"]["choice"], current["choice"]);
    assert_eq!(reapplied["current"]["library_id"], "theme-photo");
    assert_eq!(reapplied["current"]["library_save"], current["library_save"]);
    assert_eq!(tool(list.clone(), None).await["themes"], json!([metadata, catalog["themes"][0]]));

    tool(json!({"action": "delete", "name": "Missing"}), Some("library_not_found")).await;
    tool(json!({"action": "delete", "name": "Offline"}), Some("library_unavailable")).await;

    // Simulate Cloud committing the rename without the local caller seeing
    // its response. The queued apply can still resume by the original ID.
    let reapply = store.clone();
    tokio::task::spawn_blocking(move || {
        let choice = reapply.read().unwrap().current.unwrap().choice;
        reapply.set(choice, Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
    }).await.unwrap();
    assert_eq!(tool(read.clone(), None).await["current"]["library_save"]["status"], "pending");
    tool(json!({"action": "rename", "name": new_name, "new_name": LOST_RENAME}), Some("library_unavailable")).await;
    drain().await;
    metadata["name"] = json!(LOST_RENAME);
    assert_eq!(tool(list.clone(), None).await["themes"], json!([metadata, catalog["themes"][0]]));
    let recovered = tool(read.clone(), None).await;
    assert_eq!(recovered["current"]["library_id"], "theme-photo");
    assert_eq!(recovered["current"]["choice"]["custom"]["name"], LOST_RENAME);
    assert_eq!(recovered["history"][0]["name"], LOST_RENAME);
    assert_eq!(recovered["history"][0]["library_save"], json!({"status": "saved", "name": LOST_RENAME}));

    // Delete while another apply of the original preview is queued. The
    // worker must not recreate the deleted row when it next drains.
    tool(original_preview, None).await;
    let queued = tool(read.clone(), None).await;
    assert_eq!(queued["current"]["library_save"]["status"], "pending");
    assert_eq!(tool(json!({"action": "delete", "name": LOST_RENAME}), None).await, json!({"deleted": true}));
    drain().await;
    let deleted = tool(read, None).await;
    assert_eq!(deleted["current"]["choice"], queued["current"]["choice"]);
    assert_eq!(deleted["current"]["set_at"], queued["current"]["set_at"]);
    assert!(deleted["current"].get("library_id").is_none());
    assert!(deleted["current"].get("library_save").is_none());
    assert!(deleted["history"][0].get("library_save").is_none());
    assert_eq!(deleted["history"][1]["name"], LOST_RENAME);
    assert!(deleted["history"][1].get("library_save").is_none());
    assert_eq!(tool(list, None).await["themes"], json!([catalog["themes"][0]]));

    tokio::task::spawn_blocking(move || {
        let ThemeChoice::Custom(mut photo) = store.read().unwrap().current.unwrap().choice else {
            panic!("the applied photo is missing");
        };
        photo.name = "New photo".into();
        let now = chrono::Utc::now();
        let apply = || store.set(ThemeChoice::Custom(photo.clone()), Author::operator(), Intent::Manual, now).unwrap();
        for (phase, status, reapply) in [
            (BEGIN_FORBIDDEN, "refused", true),
            (SIGNED_URL_EXPIRED, "pending", true),
            (COMPLETE_FORBIDDEN, "refused", false),
        ] {
            if reapply {
                apply();
            }
            upload_failure.store(phase, Ordering::SeqCst);
            store.retry_library_saves().unwrap();
            let state = store.read().unwrap();
            let current = json!(state.current.unwrap());
            assert_eq!(current["library_save"]["status"], status);
            assert_eq!(current["choice"]["custom"]["name"], "New photo");
            assert_eq!(json!(state.history[0])["library_save"], current["library_save"]);
            if status == "refused" {
                assert_eq!(current["library_save"]["code"], "image_refused");
            }
        }
    }).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests[..4]
            .iter()
            .map(|req| req.url.path())
            .collect::<Vec<_>>(),
        [
            "/api/artifacts/begin",
            "/signed/upload",
            "/api/artifacts/photo-1/complete",
            entry_path
        ]
    );
    assert!(
        requests
            .iter()
            .filter(|req| req.url.path().starts_with("/signed/"))
            .all(|req| req.headers.get("authorization").is_none())
    );
}

/// A baseline JPEG's width and height, from its frame header.
fn jpeg_size(bytes: &[u8]) -> (u16, u16) {
    let frame = bytes.windows(2).position(|pair| pair == [0xFF, 0xC0]).expect("a baseline frame");
    let number = |at: usize| u16::from_be_bytes([bytes[frame + at], bytes[frame + at + 1]]);
    (number(7), number(5))
}

/// A save carries its preview's desktop captures as compact gallery pictures
/// only to a Cloud that keeps them. A hub answers for a picture from its own
/// copy, then the one saved with the entry, then a capture it makes itself.
#[tokio::test]
async fn gallery_pictures_are_saved_where_cloud_keeps_them_and_served_by_the_hub() {
    use crate::theme::capture::{Capture, CapturesUnavailable, Viewport};
    use crate::theme::store::ThemeChoice;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    type Shot = fn(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>;
    /// What the browser leaves: the desktop page in each scheme, here a flat shade.
    fn photographed(dir: &Path, choice: &ThemeChoice) -> Result<Shots, CapturesUnavailable> {
        let folder = dir.join(choice.id());
        std::fs::create_dir_all(&folder).unwrap();
        let captures = [(Scheme::Light, "light", 255), (Scheme::Dark, "dark", 0)].map(|(scheme, name, shade)| {
            let path = folder.join(format!("desktop-{name}.png"));
            let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 1280, 800);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.write_header().unwrap().write_image_data(&vec![shade; 1280 * 800]).unwrap();
            Capture { viewport: Viewport::Desktop, scheme, path, graphics: Default::default() }
        });
        Ok(Shots { captures: captures.into(), unreadable: vec![] })
    }
    fn no_browser(_: &Path, _: &ThemeChoice) -> Result<Shots, CapturesUnavailable> {
        Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() })
    }

    let server = MockServer::start().await;
    let endpoint = server.uri();
    let keeps_pictures = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let row = |name: &str, content: serde_json::Value| {
        let mut theme = json!({
            "id": format!("theme-{name}"), "name": name, "description": "", "machine": "first",
            "author": {"user_id": "fixture"}, "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
        });
        theme.as_object_mut().unwrap().extend(content.as_object().unwrap().clone());
        theme
    };
    let spec = |name: &str| json!({"name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"}});
    // Pictures described in a shape this machine does not know.
    let rows = Mutex::new(BTreeMap::from([(
        "Legacy".to_owned(),
        row("Legacy", json!({"spec": serde_json::from_value::<ThemeSpec>(spec("Legacy")).unwrap(), "thumbnails": {"light": "an older shape"}})),
    )]));
    let files = Mutex::new(BTreeMap::<String, (serde_json::Value, Vec<u8>)>::new());
    Mock::given(wiremock::matchers::any())
        .respond_with({
            let (keeps_pictures, asked, endpoint) = (Arc::clone(&keeps_pictures), Arc::clone(&asked), endpoint.clone());
            move |request: &Request| {
                let reply = |body| ResponseTemplate::new(200).set_body_json(body);
                let (mut rows, mut files) = (rows.lock().unwrap(), files.lock().unwrap());
                asked.lock().unwrap().push(format!("{} {}", request.method, request.url.path()));
                let segments: Vec<&str> = request.url.path().trim_start_matches('/').split('/').collect();
                match (request.method.as_str(), segments.as_slice()) {
                    ("GET", ["api", "teams", "team-a", "themes"]) => reply(json!({
                        "themes": rows.values().collect::<Vec<_>>(),
                        "capabilities": {"theme_thumbnails": keeps_pictures.load(Ordering::SeqCst)},
                    })),
                    ("GET", ["api", "teams", "team-a", "themes", name]) => reply(json!({"theme": rows[*name]})),
                    ("PUT", ["api", "teams", "team-a", "themes", name]) => {
                        let mut theme = row(name, request.body_json().unwrap());
                        // Cloud answers with each picture's committed record.
                        for picture in theme.get_mut("thumbnails").into_iter().flat_map(|pair| pair.as_object_mut().unwrap().values_mut()) {
                            *picture = files[picture["artifact_id"].as_str().unwrap()].0.clone();
                        }
                        rows.insert((*name).to_owned(), theme.clone());
                        reply(json!({"theme": theme}))
                    }
                    ("POST", ["api", "artifacts", "begin"]) => {
                        let mut file: serde_json::Value = request.body_json().unwrap();
                        let id = format!("picture-{}", &file["sha256"].as_str().unwrap()[..8]);
                        file.as_object_mut().unwrap().retain(|field, _| !matches!(field.as_str(), "name" | "reuse"));
                        file["artifact_id"] = json!(id);
                        files.insert(id.clone(), (file, Vec::new()));
                        ResponseTemplate::new(201).set_body_json(json!({"artifact_id": id, "upload_url": format!("{endpoint}/signed/{id}")}))
                    }
                    ("PUT", ["signed", id]) => {
                        files.get_mut(*id).unwrap().1.clone_from(&request.body);
                        ResponseTemplate::new(200)
                    }
                    ("POST", ["api", "artifacts", _, "complete"]) => reply(json!({})),
                    ("GET", ["api", "artifacts", id, "url"]) => {
                        let mut view = files[*id].0.clone();
                        view["url"] = json!(format!("{endpoint}/signed/{id}"));
                        reply(view)
                    }
                    ("GET", ["signed", id]) => ResponseTemplate::new(200).set_body_bytes(files[*id].1.clone()),
                    _ => ResponseTemplate::new(405),
                }
            }
        })
        .mount(&server)
        .await;

    tokio::task::spawn_blocking(move || {
        let fixture = tempfile::tempdir().unwrap();
        let (source, target) = (Themes::new(&fixture.path().join("source")), Themes::new(&fixture.path().join("target")));
        let library = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
        let count = |line: &str| asked.lock().unwrap().iter().filter(|asked| asked.starts_with(line)).count();
        let preview = source.preview_with(spec("Rose"), chrono::Utc::now(), photographed).unwrap();
        let save = || library.save(source.library_spec(Some(&preview.preview_id)).unwrap(), None, None, "first").unwrap();

        // Today's Cloud would drop the pictures, so none are uploaded to be left without an owner.
        save();
        assert_eq!((count("PUT /api/teams/team-a/themes/Rose"), count("POST /api/artifacts/begin")), (1, 0));
        assert_eq!(library.get("Rose").unwrap().content.thumbnails, None);

        keeps_pictures.store(true, Ordering::SeqCst);
        save();
        assert_eq!((count("POST /api/artifacts/begin"), count("PUT /signed/")), (2, 2));
        let saved = library.get("Rose").unwrap().content.thumbnails.expect("the entry names both pictures");
        assert_ne!(saved.light, saved.dark);

        let key = |name: &str| library.list().unwrap().into_iter().find(|entry| entry.name == name).unwrap().thumbnail_key();
        let picture = |name: &str, key: &str, scheme, shoot: Shot| target.library_thumbnail_with(&library, name, key, scheme, shoot).unwrap();
        let compact = |(bytes, media_type): &(Vec<u8>, String)| (media_type.clone(), jpeg_size(bytes), bytes.len() < 16 * 1024);
        let whole = ("image/jpeg".to_owned(), (640, 400), true);

        // The saved picture is fetched once. After that this hub's own copy answers.
        let rose = key("Rose");
        let dark = picture("Rose", &rose, Scheme::Dark, no_browser).expect("the picture saved with the entry");
        assert_eq!(compact(&dark), whole);
        assert_eq!(picture("Rose", &rose, Scheme::Dark, no_browser), Some(dark.clone()));
        assert_eq!(count("GET /signed/"), 1);
        assert_ne!(picture("Rose", &rose, Scheme::Light, no_browser).expect("the other scheme's picture"), dark);
        // A key from before the entry changed, and one that is no key, name no picture.
        for stale in ["0000000000000000", "../../state.json"] {
            assert_eq!(picture("Rose", stale, Scheme::Dark, photographed), None, "{stale}");
        }

        // An entry without pictures this machine can read still reads. A hub
        // with a browser photographs it once, for both schemes.
        let legacy = key("Legacy");
        assert_ne!(legacy, rose);
        assert_eq!(library.get("Legacy").unwrap().content.thumbnails, None);
        assert_eq!(picture("Legacy", &legacy, Scheme::Light, no_browser), None);
        let light = picture("Legacy", &legacy, Scheme::Light, photographed).expect("a capture made on this hub");
        assert_eq!(compact(&light), whole);
        assert_ne!(picture("Legacy", &legacy, Scheme::Dark, no_browser).expect("the same run kept both schemes"), light);

        // Rose left the library: its pictures go, and no capture folder is left behind.
        target.keep_thumbnails(&[legacy.clone()]);
        let mut kept: Vec<_> = std::fs::read_dir(fixture.path().join("target/theme/thumbnails")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        kept.sort();
        assert_eq!(kept, [format!("{legacy}-dark"), format!("{legacy}-light")]);
    })
    .await
    .unwrap();
}
