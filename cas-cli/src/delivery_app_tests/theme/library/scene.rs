//! The source and destination use separate hub stores. Only Cloud and its
//! object store are replaced. The latter serves the actual uploaded bytes.
use super::*;
use crate::theme::capture::scene_bytes;
use crate::theme::store::{Intent, ThemeChoice, ThemeStore};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default)]
struct Cloud {
    supported: bool,
    rows: BTreeMap<String, Value>,
    files: BTreeMap<String, (Value, Vec<u8>)>,
    denied: bool,
    damaged: bool,
    concurrent_update: bool,
    downloads: usize,
}

impl Cloud {
    fn respond(&mut self, req: &Request, storage: &str) -> ResponseTemplate {
        let reply = |status, body| ResponseTemplate::new(status).set_body_json(body);
        let missing = || ResponseTemplate::new(404);
        let verb = req.method.as_str();
        let path = req.url.path();
        if let Some(id) = path.strip_prefix("/storage/") {
            assert!(req.headers.get("authorization").is_none());
            let (metadata, bytes) = self.files.get_mut(id).unwrap();
            if verb == "PUT" {
                assert!(bytes.is_empty(), "committed bytes must be reused");
                assert_eq!(metadata["mime"], req.headers["content-type"].to_str().unwrap());
                assert_eq!(metadata["size_bytes"], req.body.len());
                assert_eq!(metadata["sha256"], format!("{:x}", Sha256::digest(&req.body)));
                bytes.clone_from(&req.body);
                return ResponseTemplate::new(200);
            }
            self.downloads += 1;
            let mut download = bytes.clone();
            if self.damaged && metadata["mime"] == "model/gltf-binary" {
                *download.last_mut().unwrap() ^= 1;
            }
            return ResponseTemplate::new(200).set_body_bytes(download);
        }
        assert_eq!(req.headers["authorization"], "Bearer fixture-token");
        let signed = |id: &str| format!("{storage}/storage/{id}");
        if path == "/api/artifacts/begin" {
            let mut file: Value = req.body_json().unwrap();
            assert_eq!(file["team_id"], "team-a");
            assert!(file.get("project_id").is_none() && file.get("task_id").is_none());
            let image = file["purpose"] == "theme_image";
            assert!(image || file["purpose"] == "theme_asset");
            assert_eq!(file["name"], if image { "Commander background" } else { "Commander scene" });
            if image {
                assert_eq!(file["reuse"], true);
            }
            file.as_object_mut().unwrap().remove("name");
            file.as_object_mut().unwrap().remove("reuse");
            let id = format!("{}-{}", file["purpose"].as_str().unwrap(), &file["sha256"].as_str().unwrap()[..16]);
            file["artifact_id"] = json!(id);
            if let Some((existing, _)) = self.files.get(&id) {
                assert_eq!(file, *existing);
                file["reused"] = json!(true);
                if self.denied {
                    file["team_id"] = json!("another-team");
                }
                return reply(200, file);
            }
            let headers = json!({"Content-Type":file["mime"], "x-content-type":file["mime"]});
            self.files.insert(id.clone(), (file, vec![]));
            return reply(201, json!({"artifact_id":id, "upload_url":signed(&id), "required_headers":headers}));
        }
        if let Some(suffix) = path.strip_prefix("/api/artifacts/") {
            let (id, action) = suffix.split_once('/').unwrap();
            let (file, bytes) = &self.files[id];
            assert!(!bytes.is_empty());
            if action == "complete" {
                assert_eq!(
                    req.body_json::<Value>().unwrap(),
                    json!({"sha256":file["sha256"],"size_bytes":bytes.len()})
                );
                return reply(200, json!({}));
            }
            assert_eq!(action, "url");
            let mut view = file.clone();
            view["url"] = json!(signed(id));
            if self.denied && file["purpose"] == "theme_asset" && file["mime"] == "image/png" {
                view["team_id"] = json!("another-team");
            }
            return reply(200, view);
        }
        if path == "/api/teams/team-a/themes" {
            return reply(200, json!({"themes":[], "capabilities":{"scene_assets":self.supported}}));
        }
        let Some(name) = path.strip_prefix("/api/teams/team-a/themes/") else { return missing() };
        let name = urlencoding::decode(name).unwrap();
        match verb {
            "GET" => self.rows.get(name.as_ref()).map_or_else(missing, |row| reply(200, json!({"theme":row}))),
            "PUT" => {
                let mut row: Value = req.body_json().unwrap();
                let spec = &mut row["spec"];
                // Cloud parses and serializes the spec as JavaScript numbers.
                for key in ["/surface/density", "/parts/button/density"] {
                    if let Some(value) = spec.pointer_mut(key) {
                        assert_eq!(value.as_f64(), Some(1.0));
                        *value = json!(1);
                    }
                }
                assert!(serde_json::to_vec(spec).unwrap().len() <= MAX_LIBRARY_SPEC_BYTES);
                for key in ["background_image", "scene_file", "scene_assets"] {
                    assert!(spec.get(key).is_none());
                }
                assert_ne!(row["spec"]["scene"].is_string(), row["scene_source"].is_object());
                let expand = |reference: &mut Value, purpose: &str| {
                    let id = reference["artifact_id"].as_str().unwrap();
                    assert_eq!(*reference, json!({"artifact_id":id}));
                    let file = &self.files[id].0;
                    assert_eq!(file["purpose"], purpose);
                    *reference = file.clone();
                };
                if row["background_image"].is_object() {
                    assert!(serde_json::to_vec(&row["spec"]).unwrap().len() < 1024);
                    assert_eq!(row["scene_assets"]["rock.png"], row["scene_assets"]["alias.png"]);
                    for scheme in ["light", "dark"] {
                        expand(&mut row["background_image"][scheme], "theme_image");
                    }
                }
                for file in row["scene_assets"].as_object_mut().unwrap().values_mut() {
                    expand(file, "theme_asset");
                }
                if let Some(source) = row.get_mut("scene_source") {
                    expand(source, "theme_asset");
                }
                row["id"] = json!(format!("theme-{name}"));
                row["name"] = json!(name);
                row["created_at"] = json!("2026-12-07T04:00:00Z");
                row["updated_at"] = row["created_at"].clone();
                row["author"] = json!({"user_id":"member"});
                self.rows.insert(name.to_string(), row.clone());
                reply(201, json!({"theme":row}))
            }
            "PATCH" => {
                if std::mem::take(&mut self.concurrent_update) {
                    return reply(409, json!({"error":"concurrent_update"}));
                }
                let new_name = req.body_json::<Value>().unwrap()["name"].clone();
                let mut row = self.rows[name.as_ref()].clone();
                row["name"] = new_name.clone();
                row["spec"]["name"] = new_name.clone();
                if serde_json::to_vec(&row["spec"]).unwrap().len() > MAX_LIBRARY_SPEC_BYTES {
                    return reply(413, json!({"error":"spec exceeds 64 KiB"}));
                }
                if self.rows.contains_key(new_name.as_str().unwrap()) {
                    return reply(409, json!({"error":"name_taken"}));
                }
                self.rows.remove(name.as_ref());
                self.rows.insert(new_name.as_str().unwrap().to_owned(), row.clone());
                reply(200, json!({"theme":row}))
            }
            "DELETE" if self.rows.remove(name.as_ref()).is_some() => reply(200, json!({"deleted":true})),
            _ => missing(),
        }
    }
}

async fn team_library() -> (MockServer, Arc<Mutex<Cloud>>) {
    let server = MockServer::start().await;
    let cloud = Arc::new(Mutex::new(Cloud::default()));
    let api = cloud.clone();
    let storage = server.uri();
    Mock::given(path_regex("^/(api/(artifacts|teams)|storage)/"))
        .respond_with(move |req: &Request| api.lock().unwrap().respond(req, &storage))
        .mount(&server)
        .await;
    (server, cloud)
}

fn sender(root: &Path, endpoint: &str) -> (ThemeLibrary, Themes) {
    let cas = root.join(".cas");
    std::fs::create_dir_all(&cas).unwrap();
    let config = CloudConfig {
        endpoint: endpoint.into(),
        token: Some("fixture-token".into()),
        default_team_id: Some("team-a".into()),
        ..Default::default()
    };
    config.save_to(&root.join("cloud.json")).unwrap();
    let library = ThemeLibrary::new(endpoint, "fixture-token".into(), "team-a").unwrap();
    (library, Themes::new(&root.join("hub")).in_project(&cas))
}

#[tokio::test]
async fn publication_sizes_the_final_name_and_keeps_unreadable_entries_manageable() {
    let _env = TestEnvGuard::temp_home();
    let (server, cloud) = team_library().await;
    cloud.lock().unwrap().supported = true;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let root = tempfile::tempdir().unwrap();
        let (library, themes) = sender(root.path(), &endpoint);
        let store = ThemeStore::new(&root.path().join("hub"));
        let now = chrono::Utc::now();
        let atlas = root.path().join("atlas.json");
        std::fs::write(&atlas, "{}").unwrap();
        let mut spec: ThemeSpec = serde_json::from_value(json!({
            "name":"Reef", "seeds":{"canvas":"#EFE6EC","accent":"#C2416B"},
            "surface":{"density":1.0}, "parts":{"button":{"density":1.0}}, "scene":"<canvas>"
        })).unwrap();
        let padding = MAX_LIBRARY_SPEC_BYTES - serde_json::to_vec(&spec).unwrap().len();
        spec.scene.as_mut().unwrap().push_str(&" ".repeat(padding));
        assert_eq!(serde_json::to_vec(&spec).unwrap().len(), MAX_LIBRARY_SPEC_BYTES);
        spec.scene_assets.insert("atlas".into(), atlas.to_str().unwrap().into());
        let preview = themes.preview_with(json!(spec), now, |_, _| {
            Ok(Shots { captures: vec![], unreadable: vec![] })
        }).unwrap();
        library.save(themes.library_spec(Some(&preview.preview_id)).unwrap(), None, None, "source").unwrap();
        assert_eq!(library.get("Reef").unwrap().content.spec.surface["density"], json!(1));
        let rename = |name| themes.rename_library(&library, "Reef", name).err().unwrap().code;
        assert_eq!(rename("Longer Reef"), RefusalCode::LibrarySpecTooLarge);
        cloud.lock().unwrap().concurrent_update = true;
        assert_eq!(rename("Blue"), RefusalCode::LibraryUnavailable);

        // Resume the inline stage after a transient conflict. An older writer
        // has since occupied the short name with a permanently oversized spec.
        let mut incumbent = cloud.lock().unwrap().rows.remove("Reef").unwrap();
        assert!(incumbent["spec"]["scene"].is_string());
        cloud.lock().unwrap().concurrent_update = true;
        store.set(ThemeChoice::Custom(preview.theme), Author::operator(), Intent::Manual, now).unwrap();
        store.retry_library_saves().unwrap();
        assert_eq!(themes.read(now).unwrap()["current"]["library_save"]["status"], "pending");
        incumbent["spec"]["scene"] = json!("x".repeat(MAX_LIBRARY_SPEC_BYTES));
        cloud.lock().unwrap().rows.insert("Reef".into(), incumbent.clone());
        assert_eq!(library.get("Reef").unwrap_err().code, RefusalCode::LibrarySpecTooLarge);
        store.retry_library_saves().unwrap();
        let saved = themes.read(now).unwrap()["current"]["library_save"].clone();
        assert_eq!(saved["status"], "saved", "{saved}");
        let name = saved["name"].as_str().unwrap();
        assert!(name.starts_with("Reef ("));
        let published = cloud.lock().unwrap().rows[name].clone();
        assert!(published["scene_source"].is_object() && published["spec"].get("scene").is_none());
        assert_eq!(library.get(name).unwrap().content.spec.scene, spec.scene);
        assert_eq!(cloud.lock().unwrap().rows["Reef"], incumbent);
        assert!(themes.delete_library(&library, "Reef").unwrap().deleted);
        assert_eq!(library.get("Reef").unwrap_err().code, RefusalCode::LibraryNotFound);
        themes.rename_library(&library, name, "Reef with an external source").unwrap();
        assert_eq!(library.get("Reef with an external source").unwrap().content.spec.scene, spec.scene);
    }).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.iter().any(|req| req.method.as_str() == "PATCH"
        && req.body_json::<Value>().unwrap()["name"] == "Longer Reef"));
}

#[tokio::test]
async fn scene_and_both_plates_require_verified_team_files_before_local_preview_and_apply() {
    let _env = TestEnvGuard::temp_home();
    let (server, cloud) = team_library().await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let root = tempfile::tempdir().unwrap();
        let hub = root.path().join("hub");
        let empty = tempfile::tempdir().unwrap();
        let (library, source) = sender(root.path(), &endpoint);
        let target = Themes::new(empty.path());
        let texture = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQWXkGAAJeAYoQeoHSAAAAAElFTkSuQmCC")
            .unwrap();
        let mesh = b"glTF\x02\0\0\0\x30\0\0\0\x1c\0\0\0JSON{\"asset\":{\"version\":\"2.0\"}} ";
        let geometry = b"\x89GEO\x04\0\0\0\0\x2a\x80\xff";
        let mut html = String::from("<canvas></canvas><script>let a=window.sceneAssets</script>");
        html.push_str(&" ".repeat(MAX_LIBRARY_SCENE_BYTES - html.len()));
        // Identical bytes under a different purpose still need their own team artifact.
        let light = texture.clone();
        let dark = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgkbYGAACBAFu33JhiAAAAAElFTkSuQmCC")
            .unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = root.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let rock = write("private.png", &texture);
        let spec = json!({
            "name":"Reef", "seeds":{"canvas":"#EFE6EC","accent":"#C2416B"},
            "css":":root .conversation-shell { background: var(--theme-background-image); }",
            "background_image":{"light":write("a.png", &light), "dark":write("b.png", &dark)},
            "scene_file":write("private.html", html.as_bytes()),
            "scene_assets":{
                "rock.png":rock,"alias.png":rock,"reef.glb":write("private.glb", mesh),
                "vertices":write("private.bin", geometry)
            }
        });
        let now = chrono::Utc::now();
        let looked = |_: &Path, _: &ThemeChoice| Ok(Shots { captures: vec![], unreadable: vec![] });
        let preview = source.preview_with(spec, now, looked).unwrap();
        let original = scene_bytes(&hub.join("theme/previews"), &preview.theme).unwrap().unwrap();
        std::fs::remove_file(&rock).unwrap();
        let save =
            || library.save(source.library_spec(Some(&preview.preview_id)).unwrap(), Some("Backup"), None, "source");
        assert_eq!(save().unwrap_err().code, RefusalCode::LibraryUnavailable);
        assert!(cloud.lock().unwrap().files.is_empty());
        cloud.lock().unwrap().supported = true;
        save().unwrap();
        cloud.lock().unwrap().denied = true;
        assert!(save().is_err());
        cloud.lock().unwrap().denied = false;
        let store = ThemeStore::new(&hub);
        store.set(ThemeChoice::Custom(preview.theme.clone()), Author::operator(), Intent::Manual, now).unwrap();
        store.retry_library_saves().unwrap();
        assert_eq!(source.read(now).unwrap()["current"]["library_save"]["status"], "saved");
        assert_eq!(cloud.lock().unwrap().files.len(), 6);

        let get = || library.get("Reef").unwrap().content;
        let import = || {
            target.preview_library_with_for_test(&library, get(), now, |dir, choice| {
                assert_eq!(*choice, ThemeChoice::Custom(preview.theme.clone()));
                // All files must already be present. Compare the whole
                // document the browser receives, including its asset table.
                let document = scene_bytes(dir, &preview.theme)?.unwrap();
                assert_eq!(document.as_slice(), original.as_slice());
                looked(dir, choice)
            })
        };
        let apply = || {
            target.set_from_library(
                Author::operator(),
                get(),
                Some("saved".into()),
                preview.preview_id.clone(),
                Some("requested".into()),
                now,
            )
        };
        let dir = empty.path().join("theme");
        let row = cloud.lock().unwrap().rows["Reef"].clone();
        for (pointer, invalid) in [
            ("/scene_assets/reef.glb/team_id", json!("another-team")),
            ("/scene_assets/reef.glb/size_bytes", json!(16777216)),
            ("/scene_assets/reef.glb/mime", json!("text/plain")),
            ("/scene_assets/rock.png/mime", json!("application/json")), // disagrees with alias
            ("/scene_assets/reef.glb/sha256", json!("short")),
            ("/background_image/dark", Value::Null),
            ("/background_image/light/purpose", json!("theme_asset")),
            ("/scene_source/size_bytes", json!(65537)),
        ] {
            let mut bad = row.clone();
            *bad.pointer_mut(pointer).unwrap() = invalid;
            cloud.lock().unwrap().rows.insert("Reef".into(), bad);
            assert!(library.get("Reef").is_err(), "{pointer}");
        }
        for (field, value) in [
            ("scene_file", json!(rock)),
            ("scene_assets", json!({"rock":rock})),
            ("background_image", json!(rock)),
            ("scene", json!("duplicate source")),
        ] {
            let mut bad = row.clone();
            bad["spec"][field] = value;
            cloud.lock().unwrap().rows.insert("Reef".into(), bad);
            assert!(library.get("Reef").is_err(), "{field}");
        }
        // Correct hashes cannot rescue a PNG with no pixels after the
        // IDAT header or a frame shorter than its own declared length.
        for (pointer, truncated) in [
            ("/background_image/dark", &dark[..41]),
            ("/scene_assets/rock.png", &dark[..41]),
            ("/scene_assets/vertices", &geometry[..geometry.len() - 1]),
        ] {
            let mut bad = row.clone();
            let file = bad.pointer_mut(pointer).unwrap();
            file["artifact_id"] = json!("broken");
            file["size_bytes"] = json!(truncated.len());
            file["sha256"] = json!(format!("{:x}", Sha256::digest(truncated)));
            cloud.lock().unwrap().files.insert("broken".into(), (file.clone(), truncated.to_vec()));
            cloud.lock().unwrap().rows.insert("Reef".into(), bad);
            assert_eq!(import().unwrap_err().code, RefusalCode::ImageRefused, "{pointer}");
        }
        cloud.lock().unwrap().rows.insert("Reef".into(), row);
        cloud.lock().unwrap().denied = true;
        assert!(import().is_err());
        cloud.lock().unwrap().denied = false;
        cloud.lock().unwrap().damaged = true;
        assert!(import().is_err());
        assert!(!dir.join("images").exists() && !dir.join("assets").exists());
        cloud.lock().unwrap().damaged = false;
        assert!(apply().is_err());
        let before = cloud.lock().unwrap().downloads;
        let restored = import().unwrap();
        assert_eq!(cloud.lock().unwrap().downloads - before, 6);
        assert_eq!(restored.preview_id, preview.preview_id);
        assert_eq!(restored.theme, preview.theme);
        let assets = &restored.theme.scene_assets;
        assert_eq!(assets["rock.png"], assets["alias.png"]);
        let asset = |name: &str| dir.join("assets").join(&assets[name].id);
        assert_eq!(std::fs::read(asset("rock.png")).unwrap(), texture);
        assert_eq!(std::fs::read(asset("reef.glb")).unwrap(), mesh);
        assert_eq!(std::fs::read(asset("vertices")).unwrap(), geometry);
        for (scheme, bytes) in [(Scheme::Light, light), (Scheme::Dark, dark)] {
            let image = restored.theme.background.as_ref().unwrap().get(scheme);
            assert_eq!(std::fs::read(dir.join("images").join(&image.id)).unwrap(), bytes);
        }
        std::fs::write(asset("reef.glb"), b"changed").unwrap();
        assert!(apply().is_err());
        assert_eq!(target.read(now).unwrap()["revision"], 0);
        std::fs::write(asset("reef.glb"), mesh).unwrap();
        assert_eq!(apply().unwrap()["id"], restored.preview_id);
    })
    .await
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    // Six distinct files on each save, plus one refused cross-team reuse.
    assert_eq!(requests.iter().filter(|q| q.url.path() == "/api/artifacts/begin").count(), 13);
    assert_eq!(
        requests.iter().filter(|q| q.method.as_str() == "PUT" && q.url.path().starts_with("/storage/")).count(),
        6
    );
}
