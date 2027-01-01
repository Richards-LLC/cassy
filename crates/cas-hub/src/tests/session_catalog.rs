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

    // The inbox keeps filing turns under the ID the project was bound with.
    let queue = cas_store::SqlitePromptQueueStore::open(&cas_root).unwrap();
    cas_store::PromptQueueStore::init(&queue).unwrap();
    assert_eq!(operator_project(&cas_root).0, None, "not bound");
    queue
        .bind_operator_feed(&cas_store::OperatorFeedBinding {
            account_id: "acct-1".into(),
            machine_id: "machine-1".into(),
            hub_id: "hub-1".into(),
            project_id: "github.com/acme/old-name".into(),
            bound_at: "2026-10-05T19:00:00Z".into(),
        })
        .unwrap();
    let (feed, checkout) = operator_project(&cas_root);
    assert_eq!(feed.as_deref(), Some("github.com/acme/old-name"));
    let checkout = checkout.unwrap();
    let binding = queue.operator_feed_binding().unwrap().unwrap();
    drop(queue);
    cas_store::shared_db::close_idle_connection(&cas_root.join("cas.db"));
    let moved = project.path().join("moved");
    std::fs::rename(&cas_root, &moved).unwrap();
    assert_eq!(operator_project(&moved), (feed.clone(), Some(checkout.clone())));
    std::fs::create_dir(&cas_root).unwrap();
    let replacement = cas_store::SqlitePromptQueueStore::open(&cas_root).unwrap();
    cas_store::PromptQueueStore::init(&replacement).unwrap();
    replacement.bind_operator_feed(&binding).unwrap();
    let (same_feed, fresh) = operator_project(&cas_root);
    assert_eq!(same_feed, feed);
    assert_ne!(fresh.unwrap(), checkout);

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
