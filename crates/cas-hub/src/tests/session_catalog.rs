use super::*;

/// cas-55a4: the catalog names who a session's newest row was between,
/// never a paired device's label or the row's content.
#[test]
fn last_activity_names_parties_without_device_labels() {
    assert_eq!(
        crate::hub::activity_label("supervisor", "worker-1"),
        "supervisor → worker-1"
    );
    assert_eq!(
        crate::hub::activity_label("commander:Daniel@Pixel 10", "supervisor"),
        "Commander → supervisor"
    );
    assert_eq!(
        crate::hub::activity_label("relay-watchdog", "operator"),
        "relay-watchdog → Commander"
    );
    assert_eq!(
        crate::hub::activity_label("lifecycle-wake:worker-died:8290", "supervisor"),
        "lifecycle-wake → supervisor"
    );
    assert_eq!(
        crate::hub::activity_label("terminal", "terminal-history"),
        "terminal → supervisor"
    );
}

/// cas-eaa3: Commander's app switcher opens Explorer on the session's project,
/// so the session wire shape carries the project's cloud identity, the same
/// canonical id sync uses, and omits it when there is none to name.
#[test]
fn eaa3_session_reports_the_projects_cloud_identity_for_explorer() {
    let project = tempfile::tempdir().unwrap();
    let cas_root = project.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        "[project]\ncanonical_id = \"github.com/acme/widget\"\n",
    )
    .unwrap();
    assert_eq!(
        cloud_project_id(&cas_root).as_deref(),
        Some("github.com/acme/widget"),
        "the pinned identity Explorer filters on"
    );

    let mut session = fixture_session("factory-main");
    assert!(
        !serde_json::to_value(&session)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("cloud_project_id"),
        "no identity, no field"
    );
    session.cloud_project_id = Some("github.com/acme/widget".into());
    assert_eq!(
        serde_json::to_value(&session).unwrap()["cloud_project_id"],
        "github.com/acme/widget"
    );
}

#[test]
fn commander_identity_moves_with_database_and_survives_detach() {
    use cas_store::{PromptQueueStore, SqlitePromptQueueStore};
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("original");
    let moved = root.path().join("moved");
    std::fs::create_dir(&original).unwrap();
    let open = |path: &std::path::Path| {
        let store = SqlitePromptQueueStore::open(path).unwrap();
        store.init().unwrap();
        store
    };
    let store = open(&original);
    let id = store.commander_database_id().unwrap();
    store.bind_operator_feed(&cas_store::OperatorFeedBinding {
        account_id: "acct".into(), machine_id: "machine".into(), hub_id: "hub".into(),
        project_id: "feed".into(), bound_at: "2026-10-05T19:00:00Z".into(),
    }).unwrap();
    store.detach_operator_feed(chrono::Utc::now()).unwrap();
    drop(store);
    cas_store::shared_db::close_idle_connection(&original.join("cas.db"));
    std::fs::rename(&original, &moved).unwrap();
    std::fs::create_dir(&original).unwrap();
    assert_eq!(open(&moved).commander_database_id().unwrap(), id);
    assert_ne!(open(&original).commander_database_id().unwrap(), id);
}

/// cas-6f79: Commander titled a project card with its canonical id ("cas-src").
/// The session's human name is the configured display name, else the main
/// project's folder, and never the canonical id.
#[test]
fn project_name_is_the_display_name_or_folder_never_the_canonical_id_cas_6f79() {
    let parent = tempfile::tempdir().unwrap();
    let cas_root = parent.path().join("widget").join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let config = cas_root.join("config.toml");
    std::fs::write(&config, "[project]\ncanonical_id = \"cas-src\"\ndisplay_name = \" Cassy \"\n").unwrap();
    assert_eq!(project_display_name(&cas_root).as_deref(), Some("Cassy"));
    std::fs::write(&config, "[project]\ncanonical_id = \"cas-src\"\ndisplay_name = \"\"\n").unwrap();
    assert_eq!(project_display_name(&cas_root).as_deref(), Some("widget"));
}
