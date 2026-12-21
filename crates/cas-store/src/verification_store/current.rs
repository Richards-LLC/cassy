use super::*;

pub fn get_latest_verification_dispatch_with_conn(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<VerificationDispatch>> {
    conn.query_row(
        "SELECT id, task_id, receipt_id, delivery_transaction_id, repository_proof, requester_agent_id,
                owner_agent_id, verifier_agent_id, capability_id, state, requested_at,
                deadline_at, resolved_at, recovery_action, owner_factory_session, owner_machine_id
         FROM verification_dispatches
         WHERE task_id = ?1
         ORDER BY requested_at DESC, id DESC
         LIMIT 1",
        params![task_id],
        parse_dispatch,
    )
    .optional()
    .map_err(StoreError::Database)
}

/// Return the latest typed dispatch for one task.
pub fn get_latest_verification_dispatch(
    cas_dir: &Path,
    task_id: &str,
) -> Result<Option<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    get_latest_verification_dispatch_with_conn(&conn, task_id)
}

pub(super) fn latest_for_task_with_conn(
    conn: &Connection,
    task_id: &str,
    cycle: Option<&VerificationDispatch>,
) -> Result<Option<Verification>> {
    let verification = conn
        .query_row(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications WHERE task_id = ?1
               AND (?2 IS NULL OR dispatch_id = ?2
                    OR (dispatch_id IS NULL AND provenance = 'system'
                        AND status = 'rejected' AND created_at >= ?3))
             ORDER BY created_at DESC, dispatch_id IS NULL DESC, id DESC LIMIT 1",
            params![task_id, cycle.map(|d| &d.id), cycle.map(|d| d.requested_at.to_rfc3339())],
            SqliteVerificationStore::parse_verification,
        )
        .optional()
        .map_err(StoreError::Database)?;

    match verification {
        Some(mut v) => {
            v.issues = SqliteVerificationStore::load_issues(conn, &v.id)?;
            Ok(Some(v))
        }
        None => Ok(None),
    }
}

/// A system rejection recorded during this cycle can veto recovery even
/// without a dispatch ID. Only the exact review can supply approval. Filter
/// before ordering so a late verdict for an older dispatch hides neither.
pub fn current_verification(
    cas_dir: &Path,
    task_id: &str,
) -> Result<(Option<VerificationDispatch>, Option<Verification>)> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.unchecked_transaction()?;
    let dispatch = get_latest_verification_dispatch_with_conn(&tx, task_id)?;
    let verdict = latest_for_task_with_conn(&tx, task_id, dispatch.as_ref())?
        .filter(|row| dispatch.is_some() || row.dispatch_id.is_none());
    tx.commit()?;
    Ok((dispatch, verdict))
}
