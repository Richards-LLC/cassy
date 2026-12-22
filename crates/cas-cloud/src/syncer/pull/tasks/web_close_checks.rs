//! Note-merge checks the CLI runs with its own note writers. They stay beside
//! the private upsert paths they drive.

use super::{CloudSyncer, merge_task_notes};
use crate::store::{init_cas_dir, open_task_store};
use crate::syncer::{CloudSyncerConfig, UpsertResult};
use crate::types::{Task, TaskStatus};
use crate::{CloudConfig, SyncQueue};
use std::sync::Arc;
use tempfile::TempDir;

impl CloudSyncer {
    pub fn check_compacted_note_pulls(
        compact_task_notes: fn(
            &dyn cas_store::TaskStore,
            &std::path::Path,
            &str,
        ) -> anyhow::Result<String>,
    ) {
        fn peer(notes: &str) -> (TempDir, Arc<dyn cas_store::TaskStore>, CloudSyncer) {
            let temp = TempDir::new().unwrap();
            let cas_dir = init_cas_dir(temp.path()).unwrap();
            let store = open_task_store(&cas_dir).unwrap();
            let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new_without_hooks(queue, CloudConfig::default(), CloudSyncerConfig::default());
            let mut task = Task::new("cas-gh2309".to_string(), "oversized notes".to_string());
            task.notes = notes.to_string();
            store.add(&task).unwrap();
            (temp, store, syncer)
        }
        let lines = (0..30)
            .map(|i| format!("[2026-11-20 10:{i:02}] 📝 PROGRESS bulk {i}"))
            .collect::<Vec<_>>();
        let concurrent = "[2026-12-01 10:00] 📝 PROGRESS concurrent";
        let decision = cas_store::request_changes_audit_note(
            chrono::DateTime::parse_from_rfc3339("2026-11-19T10:00:00Z").unwrap().with_timezone(&chrono::Utc),
            "Preserve the review decision", "Keep prior commits",
        );
        let initial = format!("{decision}\n\n{}", lines.join("\n\n"));
        for compacted_peer_pulls in [false, true] {
            let (_a, compacted, compacted_sync) = peer(&initial);
            let (_b, stale, stale_sync) = peer(&initial);
            let archive = TempDir::new().unwrap();
            compact_task_notes(&*compacted, archive.path(), "cas-gh2309").unwrap();
            let compacted_notes = compacted.get("cas-gh2309").unwrap().notes;
            assert!(cas_store::task_note_markers::note_blocks(&compacted_notes).contains(&decision.as_str()));
            stale.append_note("cas-gh2309", concurrent).unwrap();

            let (receiver, receiver_sync, sender) = if compacted_peer_pulls {
                (&compacted, &compacted_sync, &stale)
            } else {
                (&stale, &stale_sync, &compacted)
            };
            let mut remote = sender.get("cas-gh2309").unwrap();
            remote.updated_at = receiver.get("cas-gh2309").unwrap().updated_at + chrono::Duration::minutes(1);
            let sent = remote.notes.clone();
            assert!(matches!(
                receiver_sync.upsert_task_with_strategy(&**receiver, remote, crate::syncer::ConflictResolution::KeepRecent, "sync-gh2309", "personal_pull"),
                Ok(UpsertResult::Updated)
            ));

            let notes = receiver.get("cas-gh2309").unwrap().notes;
            let blocks = cas_store::task_note_markers::note_blocks(&notes);
            for (i, line) in lines.iter().enumerate() {
                assert_eq!(blocks.contains(&line.as_str()), i >= 10, "bulk {i}, compacted_peer_pulls={compacted_peer_pulls}");
            }
            assert_eq!(blocks.iter().filter(|block| **block == concurrent).count(), 1);
            assert_eq!(blocks.iter().filter(|block| **block == decision.as_str()).count(), 1);
            assert_eq!(blocks.iter().filter(|block| block.contains("NOTES_COMPACTED")).count(), 1);
            assert_eq!(merge_task_notes(&notes, &sent), notes);
        }
    }

    pub fn check_repark_after_close(
        closed_note: fn(chrono::DateTime<chrono::Utc>, &str) -> String,
        parked_note: fn(chrono::DateTime<chrono::Utc>, &str) -> String,
    ) {
        use chrono::TimeZone;
        let at = |h: u32, m: u32, s: u32| chrono::Utc.with_ymd_and_hms(2026, 12, 5, h, m, s).unwrap();
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new_without_hooks(queue, CloudConfig::default(), CloudSyncerConfig::default());

        let close_note = closed_note(at(0, 34, 0), "PASS delivered");
        let park_note = parked_note(at(11, 18, 46), "MERGE REQUIRED");
        for park_note_already_local in [false, true] {
            let (closed_anchor, parked_anchor) = ("a".repeat(40), "b".repeat(40));
            let mut closed = Task::new(format!("cas-c959-closed-{park_note_already_local}"), "closed on one machine".into());
            closed.status = TaskStatus::Closed;
            closed.assignee = Some("golden-panda-6".into());
            closed.updated_at = at(0, 34, 0);
            closed.closed_at = Some(at(0, 34, 0));
            closed.close_reason = Some("PASS delivered".into());
            closed.notes = if park_note_already_local { format!("{close_note}\n\n{park_note}") } else { close_note.clone() };
            closed.deliverables.factory_branch_anchor = Some(closed_anchor.clone());
            closed.deliverables.green_merge_commit = Some("c".repeat(40));
            store.add(&closed).unwrap();
            let stale_close = store.get(&closed.id).unwrap();

            let mut reparked = stale_close.clone();
            reparked.status = TaskStatus::AwaitingMerge;
            reparked.assignee = Some("vivid-tiger-80".into());
            reparked.updated_at = at(11, 20, 10);
            reparked.closed_at = None;
            reparked.close_reason = None;
            reparked.deliverables = Default::default();
            reparked.deliverables.record_park(Some("factory/vivid-tiger-80"), Some(&parked_anchor), Some("vivid-tiger-80"));
            reparked.notes = format!("{close_note}\n\n{park_note}");

            let applied = syncer.upsert_task_with_owner_preference(&*store, reparked, true, None, "sync-c959", "team_pull");
            assert!(matches!(applied, Ok(UpsertResult::Updated)), "the re-park never replaced the close (park note already local: {park_note_already_local})");
            let adopted = store.get(&closed.id).unwrap();
            assert_eq!(adopted.status, TaskStatus::AwaitingMerge);
            assert_eq!(adopted.assignee.as_deref(), Some("vivid-tiger-80"));
            assert_eq!(adopted.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
            assert_eq!(adopted.deliverables.parked_branch.as_deref(), Some("factory/vivid-tiger-80"));
            assert!(adopted.closed_at.is_none());

            let mut replay = stale_close;
            replay.updated_at = at(11, 30, 0);
            let replayed = syncer.upsert_task_with_owner_preference(&*store, replay, true, None, "sync-replay", "team_pull");
            assert!(matches!(replayed, Ok(UpsertResult::Skipped(_))), "the stale close ended the new park");
            let kept = store.get(&closed.id).unwrap();
            assert_eq!(kept.status, TaskStatus::AwaitingMerge);
            assert_eq!(kept.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
        }
    }
}
