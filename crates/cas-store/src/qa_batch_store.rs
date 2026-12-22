//! Immutable, project-scoped staging QA receipts (GH #1203).
use crate::{Result, error::StoreError};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const QA_BATCH_SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS qa_batch_receipts (
        id TEXT PRIMARY KEY, project_id TEXT NOT NULL, receipt_json TEXT NOT NULL,
        recorded_at TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS idx_qa_batch_receipts_project
        ON qa_batch_receipts(project_id, recorded_at DESC)",
    "CREATE TABLE IF NOT EXISTS qa_batch_deferrals (
        task_id TEXT PRIMARY KEY, delivered_head TEXT NOT NULL, deferred_at TEXT NOT NULL)",
];

/// The schema of a QA walk's receipt.
pub const QA_BATCH_RECEIPT_SCHEMA: u32 = 1;
/// A release verdict has a QA receipt's shape but attests one code review of the
/// assembled tip, never a QA walk. Binaries that know only schema 1 skip it as QA
/// evidence, so the two cannot be mistaken across an upgrade.
pub const RELEASE_VERDICT_SCHEMA: u32 = 2;
/// A published release tag attests that a delivery's tree effect shipped.
/// It is neither a QA walk nor a code-review ledger.
pub const RELEASE_TAG_VERDICT_SCHEMA: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionCandidate {
    pub source_sha: String,
    pub base_sha: String,
    pub tree: String,
}

/// A walk recorded after the candidate moved off what it walked, by no rendered path: production
/// moved to `base_sha`, and/or the ledger walked the earlier candidate commit `built_sha`.
/// `changed_paths` counts what differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionCarry {
    pub base_sha: String,
    pub changed_paths: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QaBatchReceipt {
    pub schema_version: u32,
    pub id: String,
    pub project_id: String,
    pub ledger_artifact_id: String,
    pub ledger_path: String,
    pub ledger_sha256: String,
    pub ledger_size_bytes: u64,
    pub staging_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_candidate: Option<ProductionCandidate>,
    /// Git subtree hash of the walked Commander's dist, or an empty string when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_asset_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_carry: Option<ProductionCarry>,
    /// Only PASS tasks, each bound to its own delivery anchor.
    pub task_heads: BTreeMap<String, String>,
    pub recorder_agent_id: String,
    pub recorded_at: String,
    /// Present only for a verdict derived from a published version tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    /// Who walked the ledger (cas-26ac). Absent on receipts recorded before
    /// authors were tracked; present ones must stay outside each task's
    /// implementation lineage unless the operator overrode it for that task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_author_role: Option<String>,
    /// Task ID to the operator's recorded words for an author-lineage override.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub author_overrides: BTreeMap<String, String>,
    /// Set locally when the receipt arrived from a peer machine through task
    /// sync (cas-6048); its ledger bytes were validated where it was recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
}

fn connection(root: &Path) -> Result<std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>> {
    let conn = crate::shared_db::shared_connection(&root.join("cas.db"))?;
    {
        let guard = crate::shared_db::lock_connection(&conn)?;
        for sql in QA_BATCH_SCHEMA_STATEMENTS {
            guard.execute(sql, [])?;
        }
    }
    Ok(conn)
}

fn check_receipt(receipt: &QaBatchReceipt) -> Result<String> {
    let release_tag = receipt.schema_version == RELEASE_TAG_VERDICT_SCHEMA;
    if !matches!(receipt.schema_version, QA_BATCH_RECEIPT_SCHEMA | RELEASE_VERDICT_SCHEMA | RELEASE_TAG_VERDICT_SCHEMA)
        || receipt.id.is_empty()
        || receipt.project_id.is_empty()
        || receipt.task_heads.is_empty()
        || (!release_tag && receipt.ledger_size_bytes == 0)
        || receipt.recorder_agent_id.is_empty()
        || (release_tag && receipt.release_tag.as_deref().is_none_or(str::is_empty))
        || (!release_tag && receipt.release_tag.is_some())
        || (release_tag
            && (!receipt.ledger_artifact_id.is_empty()
                || !receipt.ledger_path.is_empty()
                || !receipt.ledger_sha256.is_empty()
                || receipt.ledger_author_id.is_some()
                || receipt.ledger_author_role.is_some()
                || !receipt.author_overrides.is_empty()))
    {
        return Err(StoreError::Parse("incomplete QA batch receipt".into()));
    }
    serde_json::to_string(receipt).map_err(|e| StoreError::Parse(e.to_string()))
}

pub fn record_qa_batch_receipt(root: &Path, receipt: &QaBatchReceipt) -> Result<()> {
    let json = check_receipt(receipt)?;
    let conn = connection(root)?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    // INSERT only: corrections create a new receipt, never rewrite an attestation.
    guard.execute(
        "INSERT INTO qa_batch_receipts (id, project_id, receipt_json, recorded_at)
        VALUES (?1, ?2, ?3, ?4)",
        params![receipt.id, receipt.project_id, json, receipt.recorded_at],
    )?;
    if receipt.schema_version == QA_BATCH_RECEIPT_SCHEMA {
        for task in receipt.task_heads.keys() {
            crate::delivery_reasons::note_delivery_reason_with_conn(
                &guard,
                task,
                &crate::delivery_reasons::DeliveryReason::QaWalkReceived,
                Some(&receipt.id),
                &receipt.recorder_agent_id,
            );
        }
    }
    Ok(())
}

/// Store a receipt recorded on a peer machine (cas-6048). Receipts are
/// immutable, so one already present, local or imported, is kept as is.
pub fn import_qa_batch_receipt(root: &Path, receipt: &QaBatchReceipt) -> Result<()> {
    let receipt = QaBatchReceipt {
        imported: true,
        ..receipt.clone()
    };
    let json = check_receipt(&receipt)?;
    let conn = connection(root)?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    guard.execute(
        "INSERT OR IGNORE INTO qa_batch_receipts (id, project_id, receipt_json, recorded_at)
        VALUES (?1, ?2, ?3, ?4)",
        params![receipt.id, receipt.project_id, json, receipt.recorded_at],
    )?;
    Ok(())
}

pub fn get_qa_batch_receipt(root: &Path, id: &str) -> Result<Option<QaBatchReceipt>> {
    let conn = connection(root)?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let json: Option<String> = guard
        .query_row(
            "SELECT receipt_json FROM qa_batch_receipts WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            error => Err(error),
        })?;
    json.map(|json| serde_json::from_str(&json).map_err(|e| StoreError::Parse(e.to_string())))
        .transpose()
}

pub fn list_qa_batch_receipts(root: &Path, project: &str) -> Result<Vec<QaBatchReceipt>> {
    let conn = connection(root)?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let mut stmt = guard.prepare(
        "SELECT receipt_json FROM qa_batch_receipts
        WHERE project_id=?1 ORDER BY recorded_at DESC, id DESC",
    )?;
    let rows = stmt
        .query_map([project], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|json| serde_json::from_str(&json).map_err(|e| StoreError::Parse(e.to_string())))
        .collect()
}

/// A park creates an obligation that classification changes cannot erase.
pub fn defer_qa_batch_evidence(root: &Path, task: &str, head: &str) -> Result<()> {
    let conn = connection(root)?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    guard.execute(
        "INSERT INTO qa_batch_deferrals (task_id, delivered_head, deferred_at)
        VALUES (?1, ?2, ?3) ON CONFLICT(task_id) DO UPDATE SET
        delivered_head=excluded.delivered_head, deferred_at=excluded.deferred_at",
        params![task, head, Utc::now().to_rfc3339()],
    )?;
    crate::delivery_reasons::note_delivery_reason_with_conn(
        &guard,
        task,
        &crate::delivery_reasons::DeliveryReason::QaWalkRequired,
        Some(head),
        "qa-batch",
    );
    Ok(())
}

pub fn has_qa_batch_deferral(root: &Path, task: &str) -> Result<bool> {
    // Default/per-task closes inspect old debt too. Do not install batch
    // tables or write anything when checking a legacy database with no debt.
    let conn = crate::shared_db::shared_connection(&root.join("cas.db"))?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let exists: bool = guard.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='qa_batch_deferrals')",
        [], |row| row.get(0))?;
    if !exists {
        return Ok(false);
    }
    Ok(guard.query_row(
        "SELECT EXISTS(SELECT 1 FROM qa_batch_deferrals WHERE task_id=?1)",
        [task],
        |row| row.get(0),
    )?)
}

/// Deferred deliveries whose task is still open. Reads only, and has no debt on a
/// database that predates the batch tables.
pub fn pending_qa_batch_deferrals(root: &Path) -> Result<Vec<String>> {
    batch_deferrals(root, false)
}

pub fn production_qa_batch_deferrals(root: &Path) -> Result<Vec<String>> {
    batch_deferrals(root, true)
}

fn batch_deferrals(root: &Path, include_closed: bool) -> Result<Vec<String>> {
    let conn = crate::shared_db::shared_connection(&root.join("cas.db"))?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let exists: bool = guard.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='qa_batch_deferrals')",
        [], |row| row.get(0))?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut statement = guard.prepare(
        "SELECT d.task_id FROM qa_batch_deferrals d JOIN tasks t ON t.id=d.task_id
         WHERE t.status <> 'cancelled' AND (?1 OR t.status <> 'closed')",
    )?;
    let rows = statement
        .query_map([include_closed], |row| row.get(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    Ok(rows)
}

pub fn qa_batch_receipts_for_task(
    root: &Path,
    project: &str,
    task: &str,
) -> Result<Vec<QaBatchReceipt>> {
    receipts_for_task(root, project, task, QA_BATCH_RECEIPT_SCHEMA)
}

/// The release verdicts naming `task`. They are kept apart from QA receipts: a
/// review is not a QA walk, and a QA walk never replaces the review. The close
/// policy may accept an exact release verdict for deferred Tier 1 batch debt.
pub fn release_verdicts_for_task(
    root: &Path,
    project: &str,
    task: &str,
) -> Result<Vec<QaBatchReceipt>> {
    Ok(list_qa_batch_receipts(root, project)?
        .into_iter()
        .filter(|receipt| {
            matches!(receipt.schema_version, RELEASE_VERDICT_SCHEMA | RELEASE_TAG_VERDICT_SCHEMA)
                && receipt.task_heads.contains_key(task)
        })
        .collect())
}

fn receipts_for_task(
    root: &Path,
    project: &str,
    task: &str,
    schema: u32,
) -> Result<Vec<QaBatchReceipt>> {
    Ok(list_qa_batch_receipts(root, project)?
        .into_iter()
        .filter(|receipt| receipt.schema_version == schema && receipt.task_heads.contains_key(task))
        .collect())
}

/// Lease release reason of a completed supervisor branch recovery; the full
/// recovered head follows it. Callers cannot choose a release reason, so the
/// append-only lease history is the durable recovery record.
pub const BRANCH_RECOVERY_COMPLETED: &str = "supervisor branch recovery completed at ";
/// Release reason of a recovery that did not finish. Never a recovery record.
pub const BRANCH_RECOVERY_INCOMPLETE: &str = "supervisor branch recovery incomplete";
/// Written by v5.16.0 and earlier for finished and failed recoveries alike,
/// without the head.
const LEGACY_BRANCH_RECOVERY: &str = "bounded supervisor branch recovery ended";

/// One agent's only involvement in a task: moving a stranded branch at `head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRecovery {
    pub agent_id: String,
    pub head: String,
    /// The record predates [`BRANCH_RECOVERY_COMPLETED`]: `head` is the anchor
    /// recorded before the recovery, and completion must be proven elsewhere.
    pub legacy: bool,
}

/// The task's one completed branch recovery, when every lease its agent ever
/// held on the task was for a recovery. `None` when any of that is unproven.
pub fn branch_recovery(root: &Path, task: &str) -> Result<Option<BranchRecovery>> {
    let conn = crate::shared_db::shared_connection(&root.join("cas.db"))?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let mut stmt = guard.prepare(
        "SELECT agent_id, event_type, timestamp, COALESCE(reason, ''), COALESCE(previous_agent_id, '')
         FROM task_lease_history WHERE task_id = ?1 AND event_type != 'renewed' ORDER BY id",
    )?;
    let rows = stmt
        .query_map([task], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?
        .collect::<rusqlite::Result<Vec<(String, String, String, String, String)>>>()?;
    let finished = |reason: &str| reason == LEGACY_BRANCH_RECOVERY || reason.starts_with(BRANCH_RECOVERY_COMPLETED);
    let mut completed = rows.iter().filter(|row| finished(&row.3));
    let (Some(done), None) = (completed.next(), completed.next()) else { return Ok(None) };
    let agent_id = &done.0;
    let own: Vec<_> = rows.iter().filter(|row| &row.0 == agent_id || &row.4 == agent_id).collect();
    let mut claimed_at = None;
    for lease in own.chunks(2) {
        let [claim, release] = lease else { return Ok(None) };
        if claim.1 != "claimed" || release.1 != "released"
            || !(finished(&release.3) || release.3 == BRANCH_RECOVERY_INCOMPLETE)
        {
            return Ok(None);
        }
        if finished(&release.3) {
            claimed_at = Some(&claim.2);
        }
    }
    let Some(claimed_at) = claimed_at else { return Ok(None) };
    if let Some(head) = done.3.strip_prefix(BRANCH_RECOVERY_COMPLETED) {
        return Ok(Some(BranchRecovery { agent_id: agent_id.clone(), head: head.into(), legacy: false }));
    }
    // The newest delivery cycle, untouched since before the recovery's claim.
    let cycle: Option<(String, String)> = guard
        .query_row(
            "SELECT anchors, updated_at FROM delivery_cycles WHERE task_id = ?1 ORDER BY cycle DESC LIMIT 1",
            [task],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((anchors, updated_at)) = cycle else { return Ok(None) };
    let time = |value: &str| chrono::DateTime::parse_from_rfc3339(value).ok();
    if !time(&updated_at).zip(time(claimed_at)).is_some_and(|(updated, claimed)| updated < claimed) {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Vec<String>>(&anchors)?
        .pop()
        .map(|head| BranchRecovery { agent_id: agent_id.clone(), head, legacy: true }))
}

/// Every recorded implementer identity, across all assignment/delivery cycles.
/// Read existing audit tables without installing schemas or truncating history.
/// Integration/verifier event actors are deliberately excluded: merging or
/// verifying another worker's delivery does not make someone its implementer.
/// `recovered_by` names an agent whose only leases were a branch recovery
/// ([`branch_recovery`]), so its lease rows are not authorship.
pub fn qa_task_implementation_actors(root: &Path, task: &str, recovered_by: Option<&str>) -> Result<Vec<String>> {
    let conn = crate::shared_db::shared_connection(&root.join("cas.db"))?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    let mut actors = std::collections::BTreeSet::new();
    for (table, columns) in [
        ("task_leases", &["agent_id"][..]),
        ("task_lease_history", &["agent_id", "previous_agent_id"][..]),
        (
            "worker_completion_receipts",
            &["worker_agent_id", "worker_name"][..],
        ),
        ("qa_passes", &["implementer_agent_id"][..]),
    ] {
        let exists: bool = guard.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !exists {
            continue;
        }
        for column in columns {
            // Table/column identifiers above are compile-time constants.
            let mut stmt = guard.prepare(&format!(
                "SELECT DISTINCT {column} FROM {table} WHERE task_id=?1 AND {column} IS NOT NULL"
            ))?;
            for actor in stmt.query_map([task], |row| row.get::<_, String>(0))? {
                let actor = actor?;
                let recovery_lease = table.starts_with("task_lease") && recovered_by == Some(actor.as_str());
                if !actor.trim().is_empty() && !recovery_lease {
                    actors.insert(actor);
                }
            }
        }
    }
    Ok(actors.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa_batch_store_all_recorded_implementation_actors_cas_d697() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            qa_task_implementation_actors(root.path(), "cas-one", None)
                .unwrap()
                .is_empty()
        );
        let conn = rusqlite::Connection::open(root.path().join("cas.db")).unwrap();
        conn.execute_batch("CREATE TABLE task_lease_history(task_id TEXT, agent_id TEXT, previous_agent_id TEXT);
            CREATE TABLE worker_completion_receipts(task_id TEXT, worker_agent_id TEXT, worker_name TEXT);
            CREATE TABLE qa_passes(task_id TEXT, implementer_agent_id TEXT);").unwrap();
        conn.execute(
            "INSERT INTO task_lease_history VALUES ('cas-one','old-owner','transferred-from')",
            [],
        )
        .unwrap();
        for _ in 0..120 {
            conn.execute(
                "INSERT INTO task_lease_history VALUES ('cas-one','new-owner',NULL)",
                [],
            )
            .unwrap();
        }
        conn.execute("INSERT INTO worker_completion_receipts VALUES ('cas-one','delivery-id','delivery-name')", []).unwrap();
        conn.execute(
            "INSERT INTO worker_completion_receipts VALUES ('cas-one','new-owner','new-owner')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO qa_passes VALUES ('cas-one','qa-implementer')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO task_lease_history VALUES ('cas-other','unrelated',NULL)",
            [],
        )
        .unwrap();
        assert_eq!(
            qa_task_implementation_actors(root.path(), "cas-one", None).unwrap(),
            vec![
                "delivery-id",
                "delivery-name",
                "new-owner",
                "old-owner",
                "qa-implementer",
                "transferred-from"
            ]
        );
    }

    fn receipt(id: &str, project: &str, tasks: &[&str]) -> QaBatchReceipt {
        QaBatchReceipt {
            schema_version: 1,
            id: id.into(),
            project_id: project.into(),
            ledger_artifact_id: "art-ledger".into(),
            ledger_path: "/ledger.md".into(),
            ledger_sha256: "a".repeat(64),
            ledger_size_bytes: 4,
            staging_sha: "b".repeat(40),
            production_candidate: None,
            production_asset_hash: None,
            production_carry: None,
            recorder_agent_id: "supervisor".into(),
            recorded_at: Utc::now().to_rfc3339(),
            release_tag: None,
            ledger_author_id: None,
            ledger_author_role: None,
            author_overrides: BTreeMap::new(),
            imported: false,
            task_heads: tasks
                .iter()
                .map(|id| ((*id).into(), "c".repeat(40)))
                .collect(),
        }
    }

    #[test]
    fn qa_batch_store_receipts_are_insert_only_cas_d697() {
        let root = tempfile::tempdir().unwrap();
        let original = receipt("qab-1", "project", &["cas-one"]);
        record_qa_batch_receipt(root.path(), &original).unwrap();
        let mut correction = original.clone();
        correction.staging_sha = "d".repeat(40);
        assert!(record_qa_batch_receipt(root.path(), &correction).is_err());
        assert_eq!(
            list_qa_batch_receipts(root.path(), "project").unwrap(),
            vec![original]
        );
    }

    #[test]
    fn qa_batch_store_lookup_scopes_project_and_task_cas_d697() {
        let root = tempfile::tempdir().unwrap();
        let first = receipt("qab-1", "project", &["cas-one", "cas-two"]);
        let second = receipt("qab-2", "project", &["cas-two"]);
        let foreign = receipt("qab-3", "other", &["cas-one"]);
        for receipt in [&first, &second, &foreign] {
            record_qa_batch_receipt(root.path(), receipt).unwrap();
        }
        assert_eq!(
            qa_batch_receipts_for_task(root.path(), "project", "cas-one").unwrap(),
            vec![first]
        );
        assert_eq!(
            qa_batch_receipts_for_task(root.path(), "project", "cas-two")
                .unwrap()
                .len(),
            2
        );
        assert!(
            qa_batch_receipts_for_task(root.path(), "project", "cas-missing")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            qa_batch_receipts_for_task(root.path(), "other", "cas-one").unwrap(),
            vec![foreign]
        );
    }

    #[test]
    fn qa_batch_store_debt_lookup_is_read_only_and_task_bound_cas_d697() {
        let root = tempfile::tempdir().unwrap();
        assert!(!has_qa_batch_deferral(root.path(), "cas-one").unwrap());
        let conn = rusqlite::Connection::open(root.path().join("cas.db")).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'qa_batch_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "default lookup must not create batch tables");
        defer_qa_batch_evidence(root.path(), "cas-one", "first-head").unwrap();
        defer_qa_batch_evidence(root.path(), "cas-one", "new-head").unwrap();
        assert!(has_qa_batch_deferral(root.path(), "cas-one").unwrap());
        assert!(!has_qa_batch_deferral(root.path(), "cas-two").unwrap());
        let head: String = conn
            .query_row(
                "SELECT delivered_head FROM qa_batch_deferrals WHERE task_id='cas-one'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(head, "new-head");
    }
}
