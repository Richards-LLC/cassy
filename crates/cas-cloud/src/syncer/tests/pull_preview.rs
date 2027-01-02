//! `cas cloud pull --tasks-only`, `--entries-only` and `--dry-run` (GH #3086).

use chrono::{Duration, Utc};
use serde_json::json;

use super::pull_rig::PullRig;
use crate::EntityType;
use crate::store::*;
use crate::syncer::{PullOnly, PullOutcome, PullOutcome::*};
use crate::types::{Entry, Task, TaskStatus};

const POSITION: &str = "2026-12-01T00:00:00Z";

/// A filtered pull saves its own collection only, also when Cloud sends more,
/// and the next ordinary pull still asks for everything after the old position.
#[tokio::test]
async fn a_filtered_pull_leaves_the_other_collections_to_the_next_pull() {
    for team in [false, true] {
        for (only, full) in [
            (PullOnly::Tasks, false), (PullOnly::Tasks, true),
            (PullOnly::Entries, false), (PullOnly::Entries, true),
        ] {
            let mut rig = PullRig::new(team, &()).await;
            rig.queue.set_metadata(&rig.position_key(), POSITION).unwrap();
            rig.answer([json!({
                "tasks": [PullRig::owned(Task::new("task".into(), "from Cloud".into()))],
                "entries": [PullRig::owned(Entry::new("entry".into(), "from Cloud".into()))],
                "pulled_at": "2026-12-02T00:00:00Z",
            })]);
            let has = |rig: &PullRig| {
                let entries = open_store_local(&rig.root).unwrap();
                (rig.tasks.get("task").is_ok(), entries.get("entry").is_ok())
            };

            (rig.syncer.config.pull_only, rig.syncer.config.pull_full) = (Some(only), full);
            assert_eq!(rig.pull().errors, Vec::<String>::new());
            let case = format!("team={team} {only:?} full={full}");
            assert_eq!(has(&rig), (only == PullOnly::Tasks, only == PullOnly::Entries), "{case}");
            assert_eq!(rig.position().as_deref(), Some(POSITION), "{case}");

            (rig.syncer.config.pull_only, rig.syncer.config.pull_full) = (None, false);
            rig.pull();
            assert_eq!(has(&rig), (true, true), "{case}");
            let queries = rig.pull_queries().await;
            let since = format!("since={POSITION}");
            assert!(queries[0].contains(&format!("types={}", only.as_str())), "{case}: {queries:?}");
            assert_eq!(queries[0].contains(&since), !full, "{case}: {queries:?}");
            assert!(queries[1].contains(&since) && !queries[1].contains("types="), "{case}: {queries:?}");
        }
    }
}

/// The preview names what the pull then does to each task, and writes nothing.
#[tokio::test]
async fn a_preview_names_each_outcome_and_writes_nothing() {
    for team in [false, true] {
        let mut rig = PullRig::new(team, &()).await;
        rig.syncer.config.pull_full = true;
        rig.queue.set_metadata(&rig.position_key(), POSITION).unwrap();
        let old = Utc::now() - Duration::days(2);
        let task = |id: &str, status, notes: &str| {
            let mut task = Task::new(id.into(), id.into());
            (task.created_at, task.updated_at, task.status) = (old, old, status);
            task.notes = notes.into();
            task.origin_project = Some(PullRig::PROJECT.into());
            task
        };
        let note = "[2026-12-01 10:00] local note";
        let mut running = task("running", TaskStatus::InProgress, "");
        running.assignee = Some("worker-1".into());
        for local in [
            task("same", TaskStatus::Open, ""), task("newer", TaskStatus::Open, ""),
            task("noted", TaskStatus::Open, note), task("closed", TaskStatus::Closed, note),
            task("edited", TaskStatus::Open, ""), running,
        ] {
            rig.tasks.add(&local).unwrap();
        }
        let agents = open_agent_store(&rig.root).unwrap();
        agents.register(&crate::types::Agent::new("worker-1".into(), "worker-1".into())).unwrap();
        let mut edited = rig.tasks.get("edited").unwrap();
        edited.title = "my edit".into();
        SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config()).update(&edited).unwrap();
        for id in ["newer", "closed"] {
            rig.queue.record_revision(EntityType::Task, id, 3).unwrap();
        }

        let cloud = |id: &str, later: i64, notes: &str| {
            let mut row = PullRig::owned(task(id, TaskStatus::Open, notes));
            row["updated_at"] = json!(old + Duration::hours(later));
            if later != 0 { row["title"] = json!(format!("{id} in Cloud")); }
            row["revision"] = json!("4");
            row
        };
        let theirs = "[2026-12-01 11:00] their note";
        rig.answer([json!({
            "tasks": [
                cloud("same", 0, ""), cloud("newer", 1, ""), cloud("noted", 1, theirs),
                cloud("closed", 1, theirs), cloud("edited", -1, ""), cloud("running", 1, ""),
                cloud("absent", 1, ""),
            ],
            "pulled_at": "2026-12-02T00:00:00Z",
        })]);

        let before = rig.contents();
        let preview = rig.preview();
        assert_eq!(rig.contents(), before, "team={team}");
        assert_eq!(preview.errors, Vec::<String>::new());
        let mut seen: Vec<(&str, PullOutcome, bool, bool)> = preview.rows.iter()
            .map(|row| (&*row.entity_id, row.outcome, row.queued_edit, row.notes_merged))
            .collect();
        seen.sort_by_key(|row| row.0);
        assert_eq!(seen, [
            ("absent", CreateLocal, false, false),
            ("closed", TerminalStatusGuard, false, true),
            ("edited", KeepLocal, true, false),
            ("newer", OverwriteLocal, false, false),
            ("noted", UnionNotes, false, true),
            ("running", KeepLocal, false, false),
        ], "team={team}");
        assert_eq!(preview.unchanged, 1);
        let closed = serde_json::to_value(
            preview.rows.iter().find(|row| row.entity_id == "closed").unwrap()).unwrap();
        assert_eq!(closed["local"]["status"], "closed");
        assert_eq!(closed["local"]["revision"], 3);
        assert_eq!(closed["remote"]["status"], "open");
        assert_eq!(closed["remote"]["revision"], 4);
        assert_eq!(closed["remote"]["updated_at"], json!(old + Duration::hours(1)));

        rig.pull();
        for (id, title, status) in [
            ("absent", "absent in Cloud", TaskStatus::Open), ("closed", "closed", TaskStatus::Closed),
            ("edited", "my edit", TaskStatus::Open), ("newer", "newer in Cloud", TaskStatus::Open),
            ("noted", "noted in Cloud", TaskStatus::Open), ("running", "running", TaskStatus::InProgress),
        ] {
            let saved = rig.tasks.get(id).unwrap();
            assert_eq!((&*saved.title, saved.status), (title, status), "team={team} {id}");
            let both = saved.notes.contains("their note") && saved.notes.contains("local note");
            assert_eq!(both, matches!(id, "closed" | "noted"), "team={team} {id}");
        }
    }
}

/// Two differences that no field of the row carries: the revision of any kind
/// and the clock of an entry, whichever side is later.
#[tokio::test]
async fn a_preview_reports_a_difference_in_only_the_revision_or_the_entry_clock() {
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let at = Utc::now() - Duration::days(1);
        let mut task = Task::new("task".into(), "task".into());
        (task.created_at, task.updated_at) = (at, at);
        let rows = |revision: &str, clock: chrono::DateTime<Utc>| {
            let mut task = PullRig::owned(&task);
            task["revision"] = json!(revision);
            let entry = |id: &str, revision: &str, clock| {
                let mut entry = Entry::new(id.into(), "text".into());
                entry.created = at;
                let mut entry = PullRig::owned(entry);
                (entry["revision"], entry["updated_at"]) = (json!(revision), json!(clock));
                entry
            };
            json!({
                "tasks": [task],
                "entries": [entry("revised", revision, at), entry("touched", "3", clock)],
                "pulled_at": POSITION,
            })
        };
        rig.answer([rows("3", at), rows("3", at), rows("4", Utc::now() + Duration::hours(1))]);
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        // A pull gives an entry it creates the time it was saved here.
        let saved = at.to_rfc3339();
        rig.sql(&format!("UPDATE entries SET updated_at = '{saved}', changed_at = '{saved}' WHERE id = 'revised'"));
        let later_here = rig.preview();
        assert_eq!(later_here.unchanged, 2, "team={team} {later_here:?}");
        let [row] = &later_here.rows[..] else { panic!("team={team} {later_here:?}") };
        assert_eq!((&*row.entity_id, row.outcome, row.queued_edit), ("touched", KeepLocal, false));
        assert_eq!(row.changed_fields, ["updated_at"]);
        let clock = |side: &Option<crate::syncer::PullPreviewCopy>| side.as_ref().unwrap().updated_at.unwrap();
        assert!(clock(&row.local) > at && clock(&row.remote) == at, "{row:?}");

        let preview = rig.preview();
        let seen: Vec<_> = preview.rows.iter()
            .map(|row| (&*row.entity_id, row.changed_fields.join(",")))
            .collect();
        let expected = [("revised", "revision"), ("touched", "updated_at"), ("task", "revision")];
        assert_eq!(seen, expected.map(|(id, fields)| (id, fields.to_owned())), "team={team}");
    }
}

/// The pull position has passed the Cloud rows of these local changes, so the
/// pull is sent none of them. They are what the operator is looking for.
#[tokio::test]
async fn a_preview_shows_the_open_conflicts_and_edits_behind_the_position() {
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        rig.queue.set_metadata(&rig.position_key(), POSITION).unwrap();
        let old = Utc::now() - Duration::days(2);
        let task = |id: &str, status| {
            let mut task = Task::new(id.into(), id.into());
            (task.created_at, task.updated_at, task.status) = (old, old, status);
            task.origin_project = Some(PullRig::PROJECT.into());
            task
        };
        let edited = SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config());
        for id in ["parked", "waiting", "end"] {
            rig.tasks.add(&task(id, TaskStatus::Open)).unwrap();
        }
        let parked = task("guarded", TaskStatus::AwaitingMerge);
        rig.tasks.add(&parked).unwrap();
        for id in ["parked", "waiting"] {
            let mut mine = rig.tasks.get(id).unwrap();
            mine.title = "my edit".into();
            edited.update(&mine).unwrap();
        }
        let edge = crate::types::Dependency::new("waiting".into(), "end".into(), Default::default());
        edited.add_dependency(&edge).unwrap();
        // As a pull leaves a conflict that a full inventory did not settle.
        rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict' WHERE entity_id = 'parked'");
        let (team_id, retries) = (team.then_some(PullRig::TEAM), rig.syncer.config.max_retries);
        rig.queue.park_revision_conflicts(EntityType::Task, "parked", team_id, retries, Some("open")).unwrap();
        let closed = task("guarded", TaskStatus::Closed);
        let guard = json!({"local": rig.tasks.get("guarded").unwrap(), "rejected_remote": closed, "reason": "delivery_lifecycle_event"});
        rig.queue.record_conflict("task", "guarded", &guard.to_string(), "local", "task_lifecycle_guard", None, None).unwrap();

        let cloud = |id: &str| {
            let mut row = PullRig::owned(task(id, TaskStatus::Open));
            row["revision"] = json!("7");
            row
        };
        let nothing = json!({"tasks": [], "task_dependencies": [], "pulled_at": POSITION});
        let snapshot = json!({"tasks": [cloud("parked"), cloud("waiting")], "task_dependencies": []});
        rig.answer([nothing, snapshot]);
        let before = rig.contents();
        let preview = rig.preview();
        assert_eq!(rig.contents(), before, "team={team}");
        assert_eq!(preview.errors, Vec::<String>::new());
        let mut seen: Vec<_> = preview.rows.iter().map(|row| {
            assert_eq!(row.outcome, KeepLocal);
            let revision = row.remote.as_ref().map(|cloud| cloud.revision);
            (&*row.entity_id, &*row.reason, row.queued_edit, revision)
        }).collect();
        seen.sort();
        assert_eq!(seen, [
            ("guarded", "delivery_lifecycle_event", false, Some(None)),
            ("parked", "revision_conflict", true, Some(Some(7))),
            ("waiting", "unsent_edit_kept", true, Some(Some(7))),
            ("waiting:end:blocks", "unsent_edit_kept", true, None),
        ], "team={team}");

        // Cloud holds the edge with another time, and a pull replaces ours.
        let wire = |at: chrono::DateTime<Utc>| json!({
            "tasks": [cloud("parked"), cloud("waiting")],
            "task_dependencies": [{
                "from_id": "waiting", "to_id": "end", "dep_type": "blocks", "created_at": at,
                "project_id": PullRig::PROJECT, "origin_project": PullRig::PROJECT,
            }],
        });
        for (at, outcome) in [(old, OverwriteLocal), (edge.created_at, KeepLocal)] {
            rig.answer([wire(at)]);
            let preview = rig.preview();
            let row = preview.rows.iter().find(|row| row.entity_type == "task_dependency").unwrap();
            assert_eq!((row.outcome, row.queued_edit), (outcome, true), "team={team}");
            let clocks = [&row.local, &row.remote].map(|side| side.as_ref().unwrap().updated_at.unwrap());
            assert_eq!(clocks, [edge.created_at, at], "team={team}");
        }

        // Cloud deletes the edge whose upload still waits.
        let later = Utc::now() + Duration::hours(1);
        rig.answer([json!({
            "tasks": [cloud("parked"), cloud("waiting")],
            "task_dependencies": [{
                "from_id": "waiting", "to_id": "end", "dep_type": "blocks", "deleted": true,
                "deleted_at": later, "project_id": PullRig::PROJECT, "origin_project": PullRig::PROJECT,
            }],
        })]);
        let preview = rig.preview();
        let row = preview.rows.iter().find(|row| row.entity_type == "task_dependency").unwrap();
        assert_eq!((row.outcome, row.queued_edit), (DeleteLocal, true), "team={team}");
    }
}
