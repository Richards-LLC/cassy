//! Guide directory through the paired-device router, on a disposable checkout.
use super::*;
use cas_project::guide::Guide;
use serde_json::{Value, json};

const REGISTRY: &str = r#"schema_version: 1
vault_convention:
  dev_template: "ps-{slug}-dev"
  prod_template: "ps-{slug}-prod"
  shared_dev: "ps-shared-dev"
  service_account_template: "sa-ps-{slug}-dev"
projects:
  - slug: other
    name: "Other"
    repo: "acme/other"
    classification: assigned
    classification_reason: "fixture"
    scope: client
    cassy_project_id: "github.com/acme/other"
    primary_owner: "Owner"
    backup_owner: "TBD"
    slack_channel: null
    vaults:
      dev: "ps-other-dev"
      prod: "ps-other-prod"
    service_account: "sa-ps-other-dev"
    env_files: []
    docs: []
    rehearsal_status: "unverified"
"#;

fn slugs(directory: &Value) -> Vec<&str> {
    directory["projects"].as_array().unwrap().iter().map(|entry| entry["project"]["slug"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn paired_device_imports_a_registered_project_and_a_read_only_device_cannot_save() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let guide_dir = temp.path().join("guide");
    std::fs::create_dir(&guide_dir).unwrap();
    let registry = guide_dir.join("projects.yaml");
    std::fs::write(&registry, REGISTRY).unwrap();
    env.set("CAS_GUIDE_DIR", &guide_dir);

    let repo = temp.path().join("ledger");
    std::fs::create_dir_all(repo.join(".cas")).unwrap();
    std::fs::write(repo.join(".cas/config.toml"), "[project]\ncanonical_id = \"ledger-key\"\n").unwrap();
    let git = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap().status.success());
    git(&["init"]);
    git(&["remote", "add", "origin", "git@github.com:Acme/Ledger.git"]);
    crate::store::known_repos::ensure_host_schema().unwrap();
    crate::store::known_repos::register_repo_strict(&repo).unwrap();

    let reader = ops_fixture([Scope::MachineRead].into());
    let operator = ops_fixture([Scope::MachineRead, Scope::FactoryOperate].into());

    let (status, listed) = reader.call("GET", "/v1/guide/projects?scope=internal", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(slugs(&listed).is_empty(), "{listed}");
    assert_eq!(listed["importable"], json!([{"project_key": "ledger-key", "name": "ledger", "slug": null}]));

    let (status, preview) = reader.call("GET", "/v1/guide/preview?key=ledger-key", None).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["state"], "new");
    let mut project = preview["project"].clone();
    project["scope"] = json!("internal");
    let save = |key: &str| Some(json!({"project_key": key, "base_revision": null, "project": project.clone()}));

    let (status, refused) = reader.call("POST", "/v1/guide/save", save("ledger-key")).await;
    assert_eq!((status, &refused["required_scope"]), (StatusCode::FORBIDDEN, &json!("factory:operate")));
    let (status, refused) = operator.call("POST", "/v1/guide/save", save("/etc")).await;
    assert_eq!((status, &refused["error"]), (StatusCode::NOT_FOUND, &json!("unknown_project")));
    assert_eq!(std::fs::read_to_string(&registry).unwrap(), REGISTRY);

    let (status, saved) = operator.call("POST", "/v1/guide/save", save("ledger-key")).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let audit = operator.audit("guide:save");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"]);
    let (_, listed) = reader.call("GET", "/v1/guide/projects?scope=internal", None).await;
    assert_eq!(slugs(&listed), ["ledger"]);

    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/deploy.yml"), "on: push\njobs: {}\n").unwrap();
    git(&["add", ".github"]);
    let core = json!(Guide::at(&guide_dir).unwrap().preview(&repo).unwrap());
    let (status, shown) = reader.call("GET", "/v1/guide/project?key=ledger", None).await;
    assert_eq!((status, &shown), (StatusCode::OK, &core));
    assert!(!shown["drift"].as_array().unwrap().is_empty(), "{shown}");
    // The Guide stores origins as IDs; the registered key and the origin both open such an entry.
    let text = std::fs::read_to_string(&registry).unwrap();
    assert!(text.contains("cassy_project_id: ledger-key"), "{text}");
    std::fs::write(&registry, text.replace("cassy_project_id: ledger-key", "cassy_project_id: github.com/acme/ledger")).unwrap();
    for key in ["ledger-key", "github.com%2Facme%2Fledger"] {
        let (status, shown) = reader.call("GET", &format!("/v1/guide/project?key={key}"), None).await;
        assert_eq!((status, &shown["project"]["slug"]), (StatusCode::OK, &json!("ledger")), "{key}: {shown}");
    }

    // Start the shared CLI fixture from the same unlinked directory, in JSON-compatible YAML.
    let fixture = env.home().join("hitchhiker");
    std::fs::write(&fixture, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/cas-project/src/guide/fixtures/hitchhiker"))).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&fixture, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    env.set("HITCHHIKER_BIN", &fixture);
    env.set("HITCHHIKER_HUB", &guide_dir);
    // A hub restarted from a supervisor's pane keeps that role; the paired operator is still the caller.
    env.set("CAS_AGENT_ROLE", "supervisor");
    let original = serde_json::to_vec(&serde_yaml::from_str::<Value>(REGISTRY).unwrap()).unwrap();
    std::fs::write(&registry, &original).unwrap();
    assert!(Command::new(&fixture).arg("init-fixture").current_dir(&guide_dir).env_clear()
        .env("PATH", "/usr/bin:/bin").status().unwrap().success());
    let endpoint = "/v1/guide/save";
    let runbook = repo.join("runbook.md");
    std::fs::write(&runbook, "Deploy steps").unwrap();
    project["docs"] = json!([{"title":"Deploy", "url":"https://github.com/Acme/Ledger/blob/main/runbook.md", "link_status":"unverified"}]);
    let preview = json!({"project_key": "ledger-key", "action": "preview", "project": project});
    let (status, plan) = operator.call("POST", endpoint, Some(preview)).await;
    assert_eq!((status, &plan["status"]), (StatusCode::OK, &json!("preview")), "{plan}");
    assert_eq!(plan["entry"]["project"]["slug"], "ledger");
    assert!(plan["missing"].as_array().unwrap().contains(&json!("backup_owner")));
    let apply = |action: Value, review: &Value| Some(json!({"project_key": "ledger-key", "action": action, "project": review["entry"]["project"], "evidence": review["evidence"]}));
    let create = apply(json!("create_and_sync"), &plan);
    let (status, refused) = reader.call("POST", endpoint, create.clone()).await;
    assert_eq!((status, &refused["required_scope"]), (StatusCode::FORBIDDEN, &json!("factory:operate")));
    for invalid in [
        apply(json!({"update_and_sync": {}}), &plan),
        Some(json!({"project_key": "ledger-key", "project": project})),
        Some(json!({"project_key": "ledger-key", "action": "preview", "root": "/etc"})),
    ] {
        assert_eq!(operator.call("POST", endpoint, invalid).await.0, StatusCode::BAD_REQUEST);
    }
    // The registry and scanned workflow stay unchanged. Only the reviewed link breaks.
    std::fs::remove_file(&runbook).unwrap();
    let (status, rejected) = operator.call("POST", endpoint, create.clone()).await;
    assert_eq!((status, &rejected["error"]), (StatusCode::CONFLICT, &json!("stale")), "{rejected}");
    assert_eq!(std::fs::read(&registry).unwrap(), original);
    std::fs::write(runbook, "Deploy steps").unwrap();

    let failure = guide_dir.join("sync-fails");
    std::fs::write(&failure, "").unwrap();
    let (status, local) = operator.call("POST", endpoint, create).await;
    assert_eq!((status, &local["status"]), (StatusCode::OK, &json!("sync_failed")), "{local}");
    assert!(!guide_dir.join("remote.json").exists());
    std::fs::remove_file(failure).unwrap();
    let update = apply(json!({"update_and_sync": {"revision": local["revision"]}}), &local);
    let (status, shared) = operator.call("POST", endpoint, update).await;
    assert_eq!((status, &shared["status"]), (StatusCode::OK, &json!("synced")), "{shared}");
    let remote: Value = serde_json::from_slice(&std::fs::read(guide_dir.join("remote.json")).unwrap()).unwrap();
    assert_eq!(remote["projects"][1]["cassy_project_id"], "ledger-key");
    let audit = operator.audit("guide:sync");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "failed", "requested", "failed", "requested", "allowed"]);
}
