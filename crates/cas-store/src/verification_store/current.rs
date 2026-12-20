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
) -> Result<Option<Verification>> {
    let verification = conn
        .query_row(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications WHERE task_id = ?1
             ORDER BY created_at DESC LIMIT 1",
            params![task_id],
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

/// Review metadata for recovery. A late verdict stays in task history but
/// only the current dispatch's own row (including a question) describes it.
/// Pre-dispatch tasks retain their unbound legacy verdict.
pub fn current_verification(
    cas_dir: &Path,
    task_id: &str,
) -> Result<(Option<VerificationDispatch>, Option<Verification>)> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.unchecked_transaction()?;
    let dispatch = get_latest_verification_dispatch_with_conn(&tx, task_id)?;
    let verdict = match &dispatch {
        Some(d) => get_verification_for_dispatch_with_conn(&tx, &d.id)?,
        None => latest_for_task_with_conn(&tx, task_id)?.filter(|row| row.dispatch_id.is_none()),
    };
    tx.commit()?;
    Ok((dispatch, verdict))
}
