use super::{announce_theme_write, watch_theme};
use crate::hub::{MachineEventBus, MachineEventKind};
use crate::theme::show::ShowStore;
use crate::theme::store::{Author, Intent, ThemeChoice, ThemeStore};
use serde_json::json;

#[tokio::test]
async fn watcher_ignores_access_and_announces_atomic_writes_once() {
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    use notify::{Event, EventKind};

    let root = tempfile::tempdir().unwrap();
    let store = ThemeStore::new(root.path());
    let shows = ShowStore::new(store.dir());
    let now = chrono::Utc::now();
    let show = crate::theme::show::validate(json!({"shells": [{"shape": "heart"}]})).unwrap();
    let set_theme = |colourway: &str| {
        store
            .set(ThemeChoice::Colourway(colourway.into()), Author::operator(), Intent::Manual, now)
            .unwrap()
    };
    let fire_show = |at| shows.fire(show.clone(), Author::operator(), at).unwrap();
    set_theme("moss");
    fire_show(now - chrono::Duration::minutes(5));

    let events = MachineEventBus::new(16);
    for kind in [
        EventKind::Access(AccessKind::Open(AccessMode::Any)),
        EventKind::Access(AccessKind::Close(AccessMode::Read)),
        EventKind::Any,
        EventKind::Other,
    ] {
        announce_theme_write(Ok(Event::new(kind)), &store, &shows, &events);
    }
    assert!(events.history().is_empty(), "access to unannounced state triggered an announcement");

    let mut stream = events.subscribe();
    let _watcher = watch_theme(root.path(), events.clone()).unwrap();
    let theme = set_theme("moss");
    let show = fire_show(now);
    let mut received = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.recv())
            .await
            .unwrap()
            .unwrap();
        received.push((event.kind, event.payload.unwrap()));
    }
    assert!(received.contains(&(
        MachineEventKind::ThemeChanged,
        json!({"revision": theme.revision, "set_at": theme.set_at}),
    )));
    assert!(received.contains(&(MachineEventKind::ShowFired, serde_json::to_value(show).unwrap())));

    announce_theme_write(
        Ok(Event::new(EventKind::Modify(ModifyKind::Any))),
        &store,
        &shows,
        &events,
    );
    assert_eq!(events.history().len(), 2, "each revision and sequence is announced once");
}
