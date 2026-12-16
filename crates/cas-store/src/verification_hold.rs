use std::path::Path;

use cas_types::VerificationDispatch;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::verification_store::{
    get_verification_dispatch_with_conn, invalidate_drifted_dispatch,
    retry_verification_dispatch_after_error_with_conn,
};

const PREREQUISITE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS verification_prerequisites (
    dispatch_id TEXT PRIMARY KEY,
    covering_receipt_id TEXT,
    recorded_at TEXT NOT NULL
)";

/// The epic QA prerequisite a review attempt started from, recorded when its
/// dispatch was minted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewPrerequisite {
    Covered { receipt_id: String },
    Owed,
}

/// A review stopped at owed evidence ends its attempt. The ERROR stays on
/// record, and the next close mints a fresh dispatch at the same tip.
pub fn end_held_verification_dispatch_with_conn(
    conn: &Connection, dispatch_id: &str, verifier_agent_id: &str,
    capability_id: Option<&str>, supervisor_direct: bool,
) -> Result<VerificationDispatch> {
    retry_verification_dispatch_after_error_with_conn(conn, dispatch_id, verifier_agent_id, capability_id, supervisor_direct)?;
    invalidate_drifted_dispatch(conn, &get_verification_dispatch_with_conn(conn, dispatch_id)?)
}

/// The first record for a dispatch stands; a later observation never rewrites it.
pub fn record_review_prerequisite_with_conn(
    conn: &Connection, dispatch_id: &str, prerequisite: &ReviewPrerequisite,
) -> Result<()> {
    conn.execute_batch(PREREQUISITE_SCHEMA)?;
    let receipt_id = match prerequisite {
        ReviewPrerequisite::Covered { receipt_id } => Some(receipt_id.as_str()),
        ReviewPrerequisite::Owed => None,
    };
    conn.execute(
        "INSERT OR IGNORE INTO verification_prerequisites (dispatch_id, covering_receipt_id, recorded_at)
         VALUES (?1, ?2, ?3)",
        params![dispatch_id, receipt_id, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

pub fn review_prerequisite(cas_dir: &Path, dispatch_id: &str) -> Result<Option<ReviewPrerequisite>> {
    let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
    let guard = crate::shared_db::lock_connection(&conn)?;
    guard.execute_batch(PREREQUISITE_SCHEMA)?;
    let row: Option<Option<String>> = guard
        .query_row(
            "SELECT covering_receipt_id FROM verification_prerequisites WHERE dispatch_id = ?1",
            [dispatch_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(row.map(|receipt_id| match receipt_id {
        Some(receipt_id) => ReviewPrerequisite::Covered { receipt_id },
        None => ReviewPrerequisite::Owed,
    }))
}
