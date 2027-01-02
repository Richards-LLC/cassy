use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn connection(root: &Path) -> Result<Connection> {
    let db = cas_store::shared_db::open_writable(&root.join("cas.db"))?;
    db.busy_timeout(std::time::Duration::from_millis(100))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS efficiency_observations (
        kind TEXT NOT NULL, observation_key TEXT NOT NULL, occurred_at TEXT NOT NULL,
        payload TEXT NOT NULL, PRIMARY KEY(kind, observation_key))",
    )?;
    Ok(db)
}

fn record(db: &Connection, kind: &str, key: &str, at: DateTime<Utc>, payload: Value) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO efficiency_observations VALUES (?1,?2,?3,?4)",
        params![kind, key, at.to_rfc3339(), payload.to_string()],
    )?;
    Ok(())
}

/// Whether the recorded context alone proves that a success repeated the refused
/// operation: these actions succeed only when the named task is in the requested state.
/// Any other link is an estimate, including show and get, whose page is not recorded, and
/// claim, which also answers success when another agent holds the lease.
pub fn confirms_recovery(tool: &str, action: &str, task: Option<&str>) -> bool {
    tool == "task"
        && task.is_some()
        && matches!(
            action,
            "start" | "close" | "cancel" | "reopen" | "delete" | "release" | "reset"
        )
}

/// Link a success to the outstanding refusals it may answer. `operation_ref` is a digest
/// of what the call addressed; a refusal recorded with another digest stays unresolved.
pub fn tool_succeeded(
    root: &Path,
    actor: &str,
    tool: &str,
    action: &str,
    task: Option<&str>,
    operation_ref: &str,
    at: DateTime<Utc>,
) {
    let result = (|| -> Result<()> {
        let db = connection(root)?;
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS efficiency_refusal_context ON events (
                json_extract(metadata,'$.actor'),json_extract(metadata,'$.tool'),
                json_extract(metadata,'$.action'),json_extract(metadata,'$.task_id'))
             WHERE event_type='gate_refused' AND json_valid(metadata)",
        )?;
        let mut stmt = db.prepare("SELECT id FROM events WHERE event_type='gate_refused'
            AND json_valid(metadata) AND json_extract(metadata,'$.actor')=?1
            AND json_extract(metadata,'$.tool')=?2 AND json_extract(metadata,'$.action')=?3
            AND json_extract(metadata,'$.task_id') IS ?4 AND julianday(created_at)<=julianday(?5)
            AND coalesce(json_extract(metadata,'$.operation_ref'),?6)=?6
            AND NOT EXISTS (SELECT 1 FROM efficiency_observations o WHERE o.kind='refusal_recovered' AND o.observation_key=CAST(events.id AS TEXT))")?;
        let ids = stmt
            .query_map(params![actor, tool, action, task, at.to_rfc3339(), operation_ref], |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            record(
                &db,
                "refusal_recovered",
                &id.to_string(),
                at,
                json!({"actor":actor,"tool":tool,"action":action,"task_id":task}),
            )?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "cannot record refusal recovery");
    }
}

pub fn peer_admitted(
    root: &Path,
    message: &crate::cloud::peer_mailbox::ClaimedPeerMessage,
    at: DateTime<Utc>,
) {
    let result = connection(root).and_then(|db| record(&db, "peer_admitted", &message.id, at,
        json!({"created_at":message.created_at,"machine":message.sender_machine(),"recipient":message.recipient_agent_id})));
    if let Err(error) = result {
        tracing::warn!(%error, "cannot record peer admission latency");
    }
}

pub fn issue_closed(root: &Path, issue: &str, at: DateTime<Utc>) {
    let result = connection(root).and_then(|db| {
        record(
            &db,
            "issue_closed",
            &format!("{issue}|{}", at.timestamp_millis()),
            at,
            json!({"issue":issue}),
        )
    });
    if let Err(error) = result {
        tracing::warn!(%error, "cannot record issue closure observation");
    }
}

pub fn finding_reclassified(
    root: &Path,
    task: &str,
    before: &[String],
    after: &[String],
    at: DateTime<Utc>,
) {
    let labelled = |labels: &[String], label: &str| labels.iter().any(|item| item == label);
    if !labelled(before, "from-finding") || labelled(before, "reach:theoretical")
        || !labelled(after, "reach:theoretical")
    {
        return;
    }
    let result = connection(root).and_then(|db| {
        record(&db, "finding_judged_theoretical", &format!("{task}|{}", at.timestamp_micros()),
            at, json!({"task_id":task}))
    });
    if let Err(error) = result {
        tracing::warn!(%error, "cannot record finding reclassification");
    }
}

/// One routing attempt while this machine had no build capacity: what each peer machine
/// advertised then. A peer without a fresh sample carries null slots.
pub fn capped_capacity(root: &Path, task: &str, at: DateTime<Utc>, payload: Value) {
    let result = connection(root).and_then(|db| {
        record(&db, "capped_capacity", &format!("{task}|{}", at.timestamp() / 60), at, payload)
    });
    if let Err(error) = result {
        tracing::warn!(%error, "cannot record capped capacity sample");
    }
}
