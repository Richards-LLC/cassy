//! Durable records for published artifacts (cassy#910).
//!
//! One row per file a worker published. The row is written *before* any
//! network call, so a publish that cannot reach Cloud still leaves a
//! referenceable record — the message lane can cite `artifact_id` whether or
//! not storage is live.
//!
//! What this table deliberately never holds: the pre-signed upload URL and any
//! bearer token. Those are short-lived credentials; persisting one turns a
//! database read into an upload capability. `cloud_url` is the *durable*
//! location the server returns at complete, which is a different thing, and
//! [`SqliteArtifactStore::mark_uploaded`] refuses anything that looks like a
//! signed upload URL so the distinction cannot erode.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::error::StoreError;
use crate::{Result, shared_db};

/// SQLite DDL for the published-artifact ledger.
pub const ARTIFACT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    name TEXT NOT NULL,
    mime TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    cloud_artifact_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('local', 'uploaded', 'committed')),
    cloud_url TEXT,
    slack_permalink TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_artifacts_task ON artifacts(task_id, created_at);
CREATE INDEX IF NOT EXISTS idx_artifacts_sha256 ON artifacts(sha256);
"#;

/// Statement-level form used by the numbered migration runner.
pub const ARTIFACT_SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS artifacts (
        id TEXT PRIMARY KEY,
        task_id TEXT NOT NULL,
        name TEXT NOT NULL,
        mime TEXT NOT NULL,
        size_bytes INTEGER NOT NULL,
        sha256 TEXT NOT NULL,
        cloud_artifact_id TEXT,
        status TEXT NOT NULL CHECK (status IN ('local', 'uploaded', 'committed')),
        cloud_url TEXT,
        slack_permalink TEXT,
        created_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_artifacts_task ON artifacts(task_id, created_at)",
    "CREATE INDEX IF NOT EXISTS idx_artifacts_sha256 ON artifacts(sha256)",
];

/// Revocation is independent of the immutable file metadata and upload phase.
pub const ARTIFACT_REVOCATION_SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS artifact_revocations (
        artifact_id TEXT PRIMARY KEY REFERENCES artifacts(id),
        actor_id TEXT NOT NULL CHECK (length(trim(actor_id)) > 0),
        reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
        revoked_at TEXT NOT NULL,
        cloud_revoked_at TEXT
    )",
];

pub const ARTIFACT_PREVIEW_SOURCE_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS artifact_preview_sources (
        artifact_id TEXT PRIMARY KEY REFERENCES artifacts(id) ON DELETE CASCADE,
        task_relative_path TEXT NOT NULL
    )",
];

/// Local, non-portable authority binding a published artifact to the live
/// supervisor and factory session that published it. Never serialized into
/// synced proof notes.
pub const ARTIFACT_SESSION_PUBLICATION_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS artifact_session_publications (
        artifact_id TEXT PRIMARY KEY REFERENCES artifacts(id) ON DELETE CASCADE,
        factory_session TEXT NOT NULL CHECK (length(trim(factory_session)) > 0),
        publisher_agent_id TEXT NOT NULL CHECK (length(trim(publisher_agent_id)) > 0),
        published_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_artifact_session_publications_session
        ON artifact_session_publications(factory_session, publisher_agent_id)",
];

/// Verified publishing supervisor authority for a local artifact publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactSessionPublisher {
    pub factory_session: String,
    pub publisher_agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRevocation {
    pub artifact_id: String,
    pub actor_id: String,
    pub reason: String,
    pub revoked_at: String,
    /// None means Cloud deletion has not been acknowledged, not that it succeeded.
    pub cloud_revoked_at: Option<String>,
}

/// One published artifact, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedArtifact {
    pub id: String,
    pub task_id: String,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub cloud_artifact_id: Option<String>,
    pub status: String,
    /// Durable location the server returned at complete. Never an upload URL.
    pub cloud_url: Option<String>,
    pub slack_permalink: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<ArtifactRevocation>,
}

impl PublishedArtifact {
    pub fn access_status(&self) -> &str {
        if self.revocation.is_some() { "revoked" } else { &self.status }
    }
}

/// What a caller supplies to record a freshly hashed local file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArtifact {
    pub id: String,
    pub task_id: String,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Query-string markers that identify a pre-signed (credential-bearing) URL.
///
/// The list covers the signing schemes the storage backends in play actually
/// emit — S3/R2 SigV4, GCS V4, and Azure SAS. A URL carrying any of them is a
/// capability, not a location, and must never reach the database.
const SIGNED_URL_MARKERS: &[&str] = &[
    "x-amz-signature",
    "x-amz-credential",
    "x-amz-security-token",
    "x-goog-signature",
    "x-goog-credential",
    "signature=",
    "sig=",
    "se=",
    "token=",
    "access_token=",
    "upload_id=",
];

/// True when `url` carries what looks like an embedded credential.
///
/// Conservative by construction: a false positive costs a persisted download
/// link, a false negative persists an upload capability.
pub fn looks_like_signed_upload_url(url: &str) -> bool {
    let lowered = url.to_ascii_lowercase();
    let query = lowered.split_once('?').map(|(_, rest)| rest);
    match query {
        Some(query) => SIGNED_URL_MARKERS
            .iter()
            .any(|marker| query.contains(marker)),
        None => false,
    }
}

/// SQLite store for the published-artifact ledger.
pub struct SqliteArtifactStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl SqliteArtifactStore {
    pub fn open(cas_dir: &Path) -> Result<Self> {
        let conn = shared_db::shared_connection(&cas_dir.join("cas.db"))?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    /// Build a store over an already-shared connection, so a caller that
    /// already holds the process connection does not open a second one.
    pub fn from_connection(conn: Arc<Mutex<rusqlite::Connection>>) -> Result<Self> {
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    pub fn init(&self) -> Result<()> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        conn.execute_batch(ARTIFACT_SCHEMA)?;
        for statement in ARTIFACT_REVOCATION_SCHEMA_STATEMENTS {
            conn.execute(statement, [])?;
        }
        for statement in ARTIFACT_PREVIEW_SOURCE_SCHEMA {
            conn.execute(statement, [])?;
        }
        for statement in ARTIFACT_SESSION_PUBLICATION_SCHEMA {
            conn.execute(statement, [])?;
        }
        Ok(())
    }

    /// Record a hashed local file. The row lands as `local`; nothing about
    /// Cloud has happened yet.
    pub fn record_local(&self, artifact: &NewArtifact) -> Result<PublishedArtifact> {
        self.record_local_with_publication(artifact, None, None)
    }

    pub fn record_local_with_preview(
        &self,
        artifact: &NewArtifact,
        task_relative_path: Option<&str>,
    ) -> Result<PublishedArtifact> {
        self.record_local_with_publication(artifact, task_relative_path, None)
    }

    pub fn record_local_with_publication(
        &self,
        artifact: &NewArtifact,
        task_relative_path: Option<&str>,
        publisher: Option<&ArtifactSessionPublisher>,
    ) -> Result<PublishedArtifact> {
        if artifact.id.trim().is_empty() {
            return Err(StoreError::Parse(
                "an artifact record requires an id".to_string(),
            ));
        }
        if artifact.task_id.trim().is_empty() {
            return Err(StoreError::Parse(
                "an artifact record requires a task id".to_string(),
            ));
        }
        if artifact.name.trim().is_empty() {
            return Err(StoreError::Parse(
                "an artifact record requires a name".to_string(),
            ));
        }
        if artifact.size_bytes == 0 {
            return Err(StoreError::Parse(
                "an artifact record requires a non-zero size".to_string(),
            ));
        }
        if artifact.sha256.len() != 64 {
            return Err(StoreError::Parse(format!(
                "an artifact digest must be 64 hex characters, got {}",
                artifact.sha256.len()
            )));
        }
        let publisher = match publisher {
            Some(publisher) => {
                let factory_session = publisher.factory_session.trim();
                let publisher_agent_id = publisher.publisher_agent_id.trim();
                if factory_session.is_empty() || publisher_agent_id.is_empty() {
                    return Err(StoreError::Parse(
                        "an artifact session publication requires a non-empty factory_session and publisher_agent_id"
                            .to_string(),
                    ));
                }
                Some((factory_session, publisher_agent_id))
            }
            None => None,
        };

        let created_at = Utc::now().to_rfc3339();
        let mut conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO artifacts
                 (id, task_id, name, mime, size_bytes, sha256, cloud_artifact_id,
                  status, cloud_url, slack_permalink, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 'local', NULL, NULL, ?7)",
            params![
                artifact.id,
                artifact.task_id,
                artifact.name,
                artifact.mime,
                artifact.size_bytes as i64,
                artifact.sha256,
                created_at,
            ],
        )?;
        if let Some(path) = task_relative_path {
            tx.execute(
                "INSERT INTO artifact_preview_sources (artifact_id, task_relative_path) VALUES (?1, ?2)",
                params![artifact.id, path],
            )?;
        }
        if let Some((factory_session, publisher_agent_id)) = publisher {
            tx.execute(
                "INSERT INTO artifact_session_publications
                     (artifact_id, factory_session, publisher_agent_id, published_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![artifact.id, factory_session, publisher_agent_id, created_at],
            )?;
        }
        tx.commit()?;

        Ok(PublishedArtifact {
            id: artifact.id.clone(),
            task_id: artifact.task_id.clone(),
            name: artifact.name.clone(),
            mime: artifact.mime.clone(),
            size_bytes: artifact.size_bytes,
            sha256: artifact.sha256.clone(),
            cloud_artifact_id: None,
            status: "local".to_string(),
            cloud_url: None,
            slack_permalink: None,
            created_at,
            revocation: None,
        })
    }

    /// Bytes reached the upload URL. Records the server's artifact id only —
    /// the upload URL itself is a credential and is never stored.
    pub fn mark_uploaded(&self, id: &str, cloud_artifact_id: &str) -> Result<()> {
        if cloud_artifact_id.trim().is_empty() {
            return Err(StoreError::Parse(
                "an uploaded artifact requires the cloud artifact id".to_string(),
            ));
        }
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let changed = conn.execute(
            "UPDATE artifacts SET cloud_artifact_id = ?2, status = 'uploaded'
             WHERE id = ?1 AND status = 'local'
               AND NOT EXISTS (SELECT 1 FROM artifact_revocations WHERE artifact_id = ?1)",
            params![id, cloud_artifact_id],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!(
                "no local artifact {id} to mark uploaded"
            )));
        }
        Ok(())
    }

    /// The server confirmed the object. `cloud_url` is the durable location;
    /// a signed upload URL is refused here rather than quietly stored.
    pub fn mark_committed(&self, id: &str, cloud_url: Option<&str>) -> Result<()> {
        if let Some(url) = cloud_url
            && looks_like_signed_upload_url(url)
        {
            return Err(StoreError::Parse(
                "refusing to persist a signed upload URL as an artifact location".to_string(),
            ));
        }
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let changed = conn.execute(
            "UPDATE artifacts SET status = 'committed', cloud_url = ?2
             WHERE id = ?1 AND status IN ('local', 'uploaded')
               AND NOT EXISTS (SELECT 1 FROM artifact_revocations WHERE artifact_id = ?1)",
            params![id, cloud_url],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!(
                "no pending artifact {id} to mark committed"
            )));
        }
        Ok(())
    }

    /// Attach the Slack permalink a later relay produced.
    pub fn set_slack_permalink(&self, id: &str, permalink: &str) -> Result<()> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let changed = conn.execute(
            "UPDATE artifacts SET slack_permalink = ?2 WHERE id = ?1",
            params![id, permalink],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!("no artifact {id}")));
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<PublishedArtifact>> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, task_id, name, mime, size_bytes, sha256, cloud_artifact_id,
                    status, cloud_url, slack_permalink, created_at
             FROM artifacts WHERE id = ?1",
        )?;
        let mut row = stmt.query_row([id], row_to_artifact).optional()?;
        if let Some(artifact) = &mut row {
            artifact.revocation = revocation_with_conn(&conn, id)?;
        }
        Ok(row)
    }

    /// A published record is viewable in a thread only when that session's
    /// operator lane actually carries its URL-free attachment reference.
    pub fn get_for_session(&self, id: &str, session: &str) -> Result<Option<PublishedArtifact>> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, task_id, name, mime, size_bytes, sha256, cloud_artifact_id,
                    status, cloud_url, slack_permalink, created_at
             FROM artifacts WHERE id = ?1
               AND EXISTS (
                   SELECT 1 FROM prompt_queue q,
                       json_each(CASE WHEN json_valid(q.attachments) THEN q.attachments ELSE '[]' END) ref
                   WHERE q.factory_session = ?2 AND lower(q.target) = 'operator'
                     AND json_extract(ref.value, '$.artifact_id') = ?1
               )",
        )?;
        let mut row = stmt.query_row(params![id, session], row_to_artifact).optional()?;
        if let Some(artifact) = &mut row {
            artifact.revocation = revocation_with_conn(&conn, id)?;
        }
        Ok(row)
    }

    /// Return a published record only when it was locally recorded with
    /// verified publication authority for `session` by one of
    /// `publisher_agent_ids`. Foreign and unbound records return `Ok(None)`.
    pub fn get_published_by_supervisor_session(
        &self,
        id: &str,
        session: &str,
        publisher_agent_ids: &[&str],
    ) -> Result<Option<PublishedArtifact>> {
        if id.trim().is_empty() || session.trim().is_empty() || publisher_agent_ids.is_empty() {
            return Ok(None);
        }
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT a.id, a.task_id, a.name, a.mime, a.size_bytes, a.sha256,
                    a.cloud_artifact_id, a.status, a.cloud_url, a.slack_permalink,
                    a.created_at, p.publisher_agent_id
             FROM artifacts a
             INNER JOIN artifact_session_publications p ON p.artifact_id = a.id
             WHERE a.id = ?1 AND p.factory_session = ?2",
        )?;
        let Some((mut artifact, publisher_agent_id)) = stmt
            .query_row(params![id, session], |row| {
                Ok((row_to_artifact(row)?, row.get::<_, String>(11)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        if !publisher_agent_ids
            .iter()
            .any(|allowed| *allowed == publisher_agent_id)
        {
            return Ok(None);
        }
        artifact.revocation = revocation_with_conn(&conn, id)?;
        Ok(Some(artifact))
    }

    pub fn preview_source(&self, id: &str) -> Result<Option<String>> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        Ok(conn.query_row(
            "SELECT task_relative_path FROM artifact_preview_sources WHERE artifact_id = ?1",
            [id],
            |row| row.get(0),
        ).optional()?)
    }

    /// Newest first, so `cas artifact list` leads with what was just published.
    pub fn list_for_task(&self, task_id: &str) -> Result<Vec<PublishedArtifact>> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        list_task_artifacts_with_conn(&conn, task_id)
    }

    /// First writer wins: retries never replace the original audit identity/reason/time.
    pub fn revoke(&self, id: &str, actor_id: &str, reason: &str) -> Result<ArtifactRevocation> {
        if actor_id.trim().is_empty() || reason.trim().is_empty() {
            return Err(StoreError::Parse("revocation requires an actor and reason".into()));
        }
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        conn.execute(
            "INSERT INTO artifact_revocations (artifact_id, actor_id, reason, revoked_at)
             SELECT id, ?2, ?3, ?4 FROM artifacts WHERE id = ?1
             ON CONFLICT(artifact_id) DO NOTHING",
            params![id, actor_id.trim(), reason.trim(), Utc::now().to_rfc3339()],
        )?;
        revocation_with_conn(&conn, id)?.ok_or_else(|| StoreError::NotFound(format!("no artifact {id}")))
    }

    pub fn confirm_cloud_revocation(&self, id: &str, revoked_at: &str) -> Result<()> {
        chrono::DateTime::parse_from_rfc3339(revoked_at)
            .map_err(|_| StoreError::Parse("Cloud revocation acknowledgement requires an RFC3339 timestamp".into()))?;
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let changed = conn.execute(
            "UPDATE artifact_revocations SET cloud_revoked_at = COALESCE(cloud_revoked_at, ?2)
             WHERE artifact_id = ?1", params![id, revoked_at],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!("no artifact tombstone {id}")));
        }
        Ok(())
    }
}

pub fn list_task_artifacts_with_conn(conn: &rusqlite::Connection, task_id: &str) -> Result<Vec<PublishedArtifact>> {
    if !conn.table_exists(None, "artifacts")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, task_id, name, mime, size_bytes, sha256, cloud_artifact_id,
                status, cloud_url, slack_permalink, created_at
         FROM artifacts WHERE task_id = ?1 ORDER BY created_at DESC, id DESC",
    )?;
    let mut rows = stmt
        .query_map([task_id], row_to_artifact)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for artifact in &mut rows {
        artifact.revocation = revocation_with_conn(conn, &artifact.id)?;
    }
    Ok(rows)
}

fn revocation_with_conn(conn: &rusqlite::Connection, id: &str) -> Result<Option<ArtifactRevocation>> {
    Ok(conn.query_row(
        "SELECT artifact_id, actor_id, reason, revoked_at, cloud_revoked_at
         FROM artifact_revocations WHERE artifact_id = ?1", [id], |row| {
            Ok(ArtifactRevocation {
                artifact_id: row.get(0)?, actor_id: row.get(1)?, reason: row.get(2)?,
                revoked_at: row.get(3)?, cloud_revoked_at: row.get(4)?,
            })
        },
    ).optional()?)
}

fn row_to_artifact(row: &rusqlite::Row<'_>) -> rusqlite::Result<PublishedArtifact> {
    Ok(PublishedArtifact {
        id: row.get(0)?,
        task_id: row.get(1)?,
        name: row.get(2)?,
        mime: row.get(3)?,
        size_bytes: row.get::<_, i64>(4)?.max(0) as u64,
        sha256: row.get(5)?,
        cloud_artifact_id: row.get(6)?,
        status: row.get(7)?,
        cloud_url: row.get(8)?,
        slack_permalink: row.get(9)?,
        created_at: row.get(10)?,
        revocation: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn store() -> (TempDir, SqliteArtifactStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteArtifactStore::open(dir.path()).unwrap();
        (dir, store)
    }

    fn new_artifact(id: &str) -> NewArtifact {
        NewArtifact {
            id: id.to_string(),
            task_id: "cas-b72a".to_string(),
            name: "brief.pdf".to_string(),
            mime: "application/pdf".to_string(),
            size_bytes: 4_096,
            sha256: "b".repeat(64),
        }
    }

    #[test]
    fn artifact_revocation_preserves_audit_and_denies_resurrection_cas_6d35() {
        let dir = TempDir::new().unwrap();
        // Upgrade a database that predates tombstones through ordinary store bootstrap.
        let conn = rusqlite::Connection::open(dir.path().join("cas.db")).unwrap();
        conn.execute_batch(ARTIFACT_SCHEMA).unwrap();
        drop(conn);
        let store = SqliteArtifactStore::open(dir.path()).unwrap();
        for phase in ["local", "uploaded", "committed"] {
            let id = format!("art-{phase}");
            store.record_local(&new_artifact(&id)).unwrap();
            if phase != "local" { store.mark_uploaded(&id, "cloud-fixture").unwrap(); }
            if phase == "committed" { store.mark_committed(&id, None).unwrap(); }
            assert!(store.revoke(&id, "supervisor", " ").is_err());
            assert!(store.get(&id).unwrap().unwrap().revocation.is_none());
            let first = store.revoke(&id, "supervisor", "Harmless fixture cleanup").unwrap();
            assert_eq!(store.revoke(&id, "another-supervisor", "Retry reason").unwrap(), first);
            let record = store.get(&id).unwrap().unwrap();
            assert_eq!(record.status, phase);
            assert_eq!(record.revocation.as_ref(), Some(&first));
            assert_eq!(record.access_status(), "revoked");
            assert!(store.mark_uploaded(&id, "another-cloud-id").is_err());
            assert!(store.mark_committed(&id, None).is_err());
            assert!(store.list_for_task(&record.task_id).unwrap().iter()
                .find(|row| row.id == id).unwrap().revocation.is_some());
            let confirmed = "2026-11-09T21:00:00Z";
            store.confirm_cloud_revocation(&id, confirmed).unwrap();
            store.confirm_cloud_revocation(&id, "2026-11-10T21:00:00Z").unwrap();
            let reopened = SqliteArtifactStore::open(dir.path()).unwrap();
            let audit = reopened.get(&id).unwrap().unwrap().revocation.unwrap();
            assert_eq!(audit.actor_id, first.actor_id);
            assert_eq!(audit.reason, first.reason);
            assert_eq!(audit.revoked_at, first.revoked_at);
            assert_eq!(audit.cloud_revoked_at.as_deref(), Some(confirmed));
        }
        assert!(store.revoke("art-missing", "supervisor", "cleanup").is_err());
    }

    #[test]
    fn a_recorded_artifact_starts_local_and_reads_back() {
        let (_dir, store) = store();
        let recorded = store.record_local(&new_artifact("art-1")).unwrap();
        assert_eq!(recorded.status, "local");
        assert!(recorded.cloud_artifact_id.is_none());

        let fetched = store.get("art-1").unwrap().expect("row must exist");
        assert_eq!(fetched, recorded);
        assert!(store.get("art-missing").unwrap().is_none());
    }

    #[test]
    fn the_lifecycle_moves_local_to_uploaded_to_committed() {
        let (_dir, store) = store();
        store.record_local(&new_artifact("art-1")).unwrap();

        store.mark_uploaded("art-1", "cloud-99").unwrap();
        let uploaded = store.get("art-1").unwrap().unwrap();
        assert_eq!(uploaded.status, "uploaded");
        assert_eq!(uploaded.cloud_artifact_id.as_deref(), Some("cloud-99"));

        store
            .mark_committed("art-1", Some("https://cloud.example/a/cloud-99"))
            .unwrap();
        let committed = store.get("art-1").unwrap().unwrap();
        assert_eq!(committed.status, "committed");
        assert_eq!(
            committed.cloud_url.as_deref(),
            Some("https://cloud.example/a/cloud-99")
        );
    }

    #[test]
    fn a_row_never_moves_backwards() {
        let (_dir, store) = store();
        store.record_local(&new_artifact("art-1")).unwrap();
        store.mark_uploaded("art-1", "cloud-99").unwrap();

        let error = store.mark_uploaded("art-1", "cloud-99").unwrap_err();

        store.mark_committed("art-1", None).unwrap();
        assert!(
            store.mark_committed("art-1", None).is_err(),
            "a committed row is terminal"
        );
    }

    #[test]
    fn a_signed_upload_url_is_refused_as_a_location() {
        let (_dir, store) = store();
        store.record_local(&new_artifact("art-1")).unwrap();

        for signed in [
            "https://bucket.s3.amazonaws.com/o?X-Amz-Signature=deadbeef&X-Amz-Expires=900",
            "https://storage.googleapis.com/o?X-Goog-Signature=abc",
            "https://acct.blob.core.windows.net/c/o?sig=abc&se=2026-09-19T00%3A00%3A00Z",
            "https://cloud.example/upload?token=secret-bearer",
        ] {
            assert!(
                looks_like_signed_upload_url(signed),
                "must classify as signed: {signed}"
            );
            let error = store.mark_committed("art-1", Some(signed)).unwrap_err();
        }

        assert!(
            !looks_like_signed_upload_url("https://cloud.example/a/cloud-99"),
            "a plain durable location is not a credential"
        );
        assert!(
            !looks_like_signed_upload_url("https://cloud.example/a/cloud-99?download=1"),
            "an innocuous query must not trip the guard"
        );
        // The row is untouched by the refusals.
        assert_eq!(store.get("art-1").unwrap().unwrap().status, "local");
    }

    #[test]
    fn listing_is_scoped_to_a_task_and_newest_first() {
        let (_dir, store) = store();
        let mut first = new_artifact("art-1");
        first.name = "first.pdf".to_string();
        store.record_local(&first).unwrap();
        let mut second = new_artifact("art-2");
        second.name = "second.pdf".to_string();
        store.record_local(&second).unwrap();
        let mut other = new_artifact("art-3");
        other.task_id = "cas-other".to_string();
        store.record_local(&other).unwrap();

        let listed = store.list_for_task("cas-b72a").unwrap();
        assert_eq!(listed.len(), 2, "the other task's row must not appear");
        assert_eq!(listed[0].id, "art-2", "newest first");
        assert_eq!(listed[1].id, "art-1");
    }

    #[test]
    fn a_malformed_record_is_refused_before_it_reaches_the_table() {
        let (_dir, store) = store();
        for mutate in [
            (|a: &mut NewArtifact| a.id = String::new()) as fn(&mut NewArtifact),
            |a: &mut NewArtifact| a.task_id = String::new(),
            |a: &mut NewArtifact| a.name = "  ".to_string(),
            |a: &mut NewArtifact| a.size_bytes = 0,
            |a: &mut NewArtifact| a.sha256 = "short".to_string(),
        ] {
            let mut artifact = new_artifact("art-x");
            mutate(&mut artifact);
            assert!(store.record_local(&artifact).is_err());
        }
        assert!(
            store.list_for_task("cas-b72a").unwrap().is_empty(),
            "no partial row may survive a rejected record"
        );
    }

    #[test]
    fn the_status_column_rejects_a_value_outside_the_lifecycle() {
        let (_dir, store) = store();
        store.record_local(&new_artifact("art-1")).unwrap();
        let conn = store.conn.lock().unwrap();
        let error = conn
            .execute(
                "UPDATE artifacts SET status = 'published' WHERE id = 'art-1'",
                [],
            )
            .unwrap_err();
        assert!(
            matches!(error, rusqlite::Error::SqliteFailure(ref code, _) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_CHECK),
            "the schema, not just the API, pins the lifecycle: {error}"
        );
    }

    #[test]
    fn session_publication_authority_binds_only_same_supervisor_and_session() {
        let (_dir, store) = store();
        let publisher = ArtifactSessionPublisher {
            factory_session: "factory-a".into(),
            publisher_agent_id: "sup-a".into(),
        };
        store
            .record_local_with_publication(&new_artifact("art-bound"), None, Some(&publisher))
            .unwrap();
        store.record_local(&new_artifact("art-unbound")).unwrap();

        let found = store
            .get_published_by_supervisor_session("art-bound", "factory-a", &["sup-a"])
            .unwrap()
            .expect("same supervisor and session must resolve");
        assert_eq!(found.id, "art-bound");
        assert!(found.revocation.is_none());

        assert!(
            store
                .get_published_by_supervisor_session("art-bound", "factory-b", &["sup-a"])
                .unwrap()
                .is_none(),
            "foreign session must not resolve"
        );
        assert!(
            store
                .get_published_by_supervisor_session("art-bound", "factory-a", &["sup-other"])
                .unwrap()
                .is_none(),
            "different supervisor must not resolve"
        );
        assert!(
            store
                .get_published_by_supervisor_session("art-unbound", "factory-a", &["sup-a"])
                .unwrap()
                .is_none(),
            "unbound artifact must not resolve"
        );

        store.revoke("art-bound", "sup-a", "superseded").unwrap();
        let revoked = store
            .get_published_by_supervisor_session("art-bound", "factory-a", &["sup-a"])
            .unwrap()
            .unwrap();
        assert!(revoked.revocation.is_some());

        let blank = ArtifactSessionPublisher {
            factory_session: "  ".into(),
            publisher_agent_id: "sup-a".into(),
        };
        assert!(
            store
                .record_local_with_publication(&new_artifact("art-bad"), None, Some(&blank))
                .is_err()
        );
        assert!(store.get("art-bad").unwrap().is_none());
    }
}
