//! What a pull does to local rows edited here (cas-54da7697).

use std::sync::Arc;

use super::pull_rig::PullRig;
use crate::EntityType;
use crate::store::*;
use crate::syncer::{PullOutcome, UNSENT_EDIT_KEPT};
use crate::types::{Entry, Rule, Scope, Skill, Task, TaskStatus};

/// The local edit, relative to the upload queue.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Waiting,
    /// Its upload failed until it was given up.
    GivenUp,
    /// The push of this scope delivered it. In a team scope the project only
    /// inherits, the personal upload of the same edit stays queued.
    Delivered,
    /// Nothing waits.
    Sent,
}
use Edit::*;

/// Cloud's time, relative to the local edit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cloud {
    Older,
    Later,
    /// A different copy with the same time. Only a rule can have one: every
    /// other edit moves a clock.
    Same,
}
use Cloud::*;

/// Every type, in every scope: which copy stays, what the next push sends, and
/// where the other copy is. Where Cloud's copy replaces an unsent edit, a
/// teammate changes it again before any push: nothing here is unsent any more,
/// so that arrives too.
#[tokio::test]
async fn a_pull_never_replaces_an_unsent_edit_with_an_older_copy() {
    // (edit, last Cloud revision seen here, Cloud's revision, Cloud's time, Cloud's copy wins)
    let cases = [
        (Waiting, None, None, Older, false),
        (Waiting, None, Some(8), Older, false),
        (Waiting, Some(8), Some(8), Older, false),
        (Waiting, Some(8), Some(8), Later, false),
        (Waiting, Some(7), Some(8), Older, false),
        (Waiting, Some(7), Some(8), Later, true),
        (Waiting, None, None, Later, true),
        // The last seen revision comes from the other scope: time decides.
        (Waiting, Some(10), Some(1), Later, true),
        (Sent, Some(10), Some(1), Later, true),
        (Sent, Some(10), Some(1), Older, false),
        (Delivered, Some(7), Some(9), Older, true),
        (GivenUp, Some(7), Some(8), Older, false),
        (GivenUp, Some(7), Some(8), Later, true),
        (GivenUp, None, None, Later, true),
        (Sent, Some(7), Some(8), Older, true),
        (Sent, Some(8), Some(8), Older, false),
        (Sent, Some(8), Some(8), Later, true),
        (Sent, None, None, Older, false),
        (Sent, None, None, Later, true),
        (Sent, None, Some(8), Same, true),
        (Sent, Some(8), Some(8), Same, false),
    ];
    let mut wrong = Vec::new();
    for (team, full) in [(false, true), (true, true), (true, false)] {
        for case in cases {
            // Dropping a mock server hangs once this task's poll budget is spent.
            tokio::task::yield_now().await;
            let seen = pull_then_push(team, full, case).await;
            wrong.extend(seen.into_iter().map(|line| format!("team={team} full={full} {case:?}: {line}")));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn pull_then_push(
    team: bool,
    full: bool,
    (edit, base, revision, time, cloud_wins): (Edit, Option<i64>, Option<i64>, Cloud, bool),
) -> Vec<String> {
    const IDS: [(&str, EntityType); 4] = [
        ("task", EntityType::Task), ("rule", EntityType::Rule),
        ("skill", EntityType::Skill), ("entry", EntityType::Entry),
    ];
    let now = chrono::Utc::now();
    let old = now - chrono::Duration::days(9);
    let rig = PullRig::new(team, &()).await;
    let again = cloud_wins && matches!(edit, Waiting | GivenUp);
    let pushed = rig.accept_pushes(
        if edit == Delivered { base } else { revision.map(|revision| revision + i64::from(again)) },
    ).await;
    let (entries, rules) = (open_store_local(&rig.root).unwrap(), open_rule_store_local(&rig.root).unwrap());
    let skills = open_skill_store_local(&rig.root).unwrap();

    let mut task = Task::new("task".into(), "CLOUD".into());
    let mut rule = Rule::new("rule".into(), "CLOUD".into());
    let mut skill = Skill::with_scope("skill".into(), "skill".into(), Scope::Project);
    let mut entry = Entry::new("entry".into(), "CLOUD".into());
    skill.description = "CLOUD".into();
    for origin in [&mut task.origin_project, &mut rule.origin_project, &mut entry.origin_project] {
        *origin = Some(PullRig::PROJECT.into());
    }
    (task.created_at, task.updated_at, rule.created) = (old, old, old);
    (skill.created_at, skill.updated_at, entry.created) = (old, old, old);
    rig.tasks.add(&task).unwrap();
    rules.add(&rule).unwrap();
    skills.add(&skill).unwrap();
    entries.add(&entry).unwrap();

    let at = if time == Later { now + chrono::Duration::hours(1) } else { old };
    let [task_row, rule_row, skill_row, entry_row] = [
        serde_json::to_value(&task).unwrap(), serde_json::to_value(&rule).unwrap(),
        serde_json::to_value(&skill).unwrap(), serde_json::to_value(&entry).unwrap(),
    ];
    let other_scope = revision.is_some() && base > revision;
    let answer = |change: i64| {
        let wire = |row: &serde_json::Value, text: &str, clock: &str| {
            let mut row = PullRig::owned(row);
            // The teammate's second edit of a rule moves no clock either.
            let at = if clock == "last_accessed" { at } else { at + chrono::Duration::hours(change) };
            if time != Same { row[clock] = serde_json::json!(at); }
            // As recorded: a teammate cancels a task this machine saw at 10.
            if text == "title" && other_scope { row["status"] = serde_json::json!("cancelled"); }
            if change > 0 { row[text] = serde_json::json!("NEWEST"); }
            if let Some(revision) = revision { row["revision"] = serde_json::json!((revision + change).to_string()); }
            row
        };
        serde_json::json!({
            "tasks": [wire(&task_row, "title", "updated_at")],
            "rules": [wire(&rule_row, "content", "last_accessed")],
            "skills": [wire(&skill_row, "description", "updated_at")],
            "entries": [wire(&entry_row, "content", "updated_at")],
            "pulled_at": "2026-12-01T12:10:00Z",
        })
    };
    // The preview below takes the first answer.
    rig.answer(if again { vec![answer(0), answer(0), answer(1)] } else { vec![answer(0)] });
    for (id, kind) in IDS {
        if let Some(base) = base { rig.queue.record_revision(kind, id, base).unwrap(); }
    }
    if !full { rig.queue.set_metadata(&rig.position_key(), "2026-11-30T00:00:00Z").unwrap(); }

    task.title = "MINE".into();
    rule.content = "MINE".into();
    skill.description = "MINE".into();
    entry.content = "MINE".into();
    (task.updated_at, skill.updated_at) = (now, now);
    if edit == Sent {
        // A waiting rule edit moves no clock of the rule, as `rule update` does not.
        if time != Same { rule.last_accessed = Some(now); }
        rig.tasks.update(&task).unwrap();
        rules.update(&rule).unwrap();
        skills.update(&skill).unwrap();
        entries.update(&entry).unwrap();
    } else {
        let mut config = rig.cloud_config();
        if edit == Delivered { Arc::make_mut(&mut config).team_only = false; }
        SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
            .with_cloud_config(config.clone()).update(&task).unwrap();
        SyncingRuleStore::with_cloud_queue(open_rule_store_local(&rig.root).unwrap(), rig.root.join("rules-out"), 1, rig.queue.clone())
            .with_cloud_config(config.clone()).update(&rule).unwrap();
        SyncingSkillStore::new(open_skill_store_local(&rig.root).unwrap(), rig.queue.clone())
            .with_cloud_config(config.clone()).update(&skill).unwrap();
        SyncingEntryStore::new(open_store_local(&rig.root).unwrap(), rig.queue.clone())
            .with_cloud_config(config).update(&entry).unwrap();
    }
    if edit == GivenUp {
        rig.sql("UPDATE sync_queue SET retry_count = 99, last_error = 'given up'");
    }

    let mut wrong = if edit == Delivered { rig.push().errors } else { Vec::new() };
    let preview = rig.preview();
    wrong.extend(preview.errors);
    for (id, kind) in IDS {
        let cloud_wins = cloud_wins && (time != Same || kind == EntityType::Rule);
        let row = preview.rows.iter().find(|row| row.entity_id == id).unwrap();
        if (row.outcome == PullOutcome::OverwriteLocal) != cloud_wins {
            wrong.push(format!("{id} is previewed as {:?}", row.outcome));
        }
        if row.queued_edit != matches!(edit, Waiting | GivenUp) {
            wrong.push(format!("{id} is previewed with queued_edit={}", row.queued_edit));
        }
    }
    wrong.extend(rig.pull().errors);
    if again { wrong.extend(rig.pull().errors); }
    let kept = [
        rig.tasks.get("task").unwrap().title, rules.get("rule").unwrap().content,
        skills.get("skill").unwrap().description, entries.get("entry").unwrap().content,
    ];
    let cancelled = rig.tasks.get("task").unwrap().status == TaskStatus::Cancelled;
    if cancelled != (cloud_wins && other_scope) { wrong.push(format!("cancelled: {cancelled}")); }
    let journal = rig.queue.list_conflicts(20).unwrap();
    rig.queue.retry_failed(5).unwrap();
    wrong.extend(rig.push().errors);
    let pushed = pushed.lock().unwrap();
    for ((id, kind), kept) in IDS.into_iter().zip(kept) {
        let cloud_wins = cloud_wins && (time != Same || kind == EntityType::Rule);
        let (winner, loser) = if again { ("NEWEST", "MINE") } else if cloud_wins { ("CLOUD", "MINE") } else { ("MINE", "CLOUD") };
        if kept != winner { wrong.push(format!("{id} is {kept}")); }
        // The revision of the copy that won is the base of the next edit.
        let seen = rig.queue.revision(kind, id).unwrap();
        if cloud_wins && !again && seen != revision.or(base) { wrong.push(format!("{id} is at revision {seen:?}")); }
        if matches!(edit, Sent | Delivered) { continue }
        let sent: Vec<_> = pushed.iter().filter(|row| row["id"] == id).map(|row| row.to_string()).collect();
        // After Cloud wins only a task is sent, for the notes it may still hold.
        let expected = usize::from(!cloud_wins || kind == EntityType::Task);
        if sent.len() != expected || sent.iter().any(|row| !row.contains(winner) || row.contains(loser)) {
            wrong.push(format!("{id} pushed {sent:?}"));
        }
        // Every replaced edit is kept, and so is a newer Cloud copy that the push replaces.
        let journaled = journal.iter().any(|row| row.entity_id == id && row.discarded_row_json.contains(loser)
            && (row.strategy == UNSENT_EDIT_KEPT) != cloud_wins);
        if journaled != (cloud_wins || revision > base || time == Later) { wrong.push(format!("{id} journal: {journaled}")); }
    }
    let left = rig.queue.list_all(20).unwrap();
    if edit != Delivered && !left.is_empty() { wrong.push(format!("still queued: {left:?}")); }
    wrong
}
