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
