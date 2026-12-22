//! The delivery cycle an approval belongs to, and the verdict a close reads for it.

use cas_types::{Task, VerificationDispatch, VerificationReceipt};
use rusqlite::{Connection, OptionalExtension, params};

pub fn current(
    conn: &Connection,
    task: &Task,
    anchor: &str,
) -> Result<Option<String>, String> {
    if !conn
        .table_exists(None, "delivery_cycles")
        .map_err(|e| e.to_string())?
    {
        return Ok(None);
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT cycle_id, anchors FROM delivery_cycles WHERE task_id=?1 AND ended_at IS NULL
         AND cycle>=?2 ORDER BY cycle DESC LIMIT 1",
            params![task.id, task.deliverables.delivery_cycle],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    row.map(|(id, anchors)| {
        let anchors: Vec<String> = serde_json::from_str(&anchors).map_err(|e| e.to_string())?;
        Ok(anchors.iter().any(|tip| tip == anchor).then_some(id))
    })
    .transpose()
    .map(Option::flatten)
}

/// Transaction receipts retain their protocol. Their task and delivered tip
/// must map to exactly one recorded cycle, never a guessed current cycle.
pub fn receipt_cycle(
    conn: &Connection,
    dispatch: &VerificationDispatch,
) -> Result<Option<String>, String> {
    match dispatch.receipt()? {
        VerificationReceipt::None => Ok(None),
        VerificationReceipt::DeliveryCycle(id) => Ok(Some(id.into())),
        VerificationReceipt::TransactionReceipt {
            receipt_id: id,
            transaction_id,
        } => {
            let (task, tip): (String, String) = conn
                .query_row(
                    "SELECT t.task_id,r.commit_sha FROM worker_delivery_transactions t
                 JOIN worker_completion_receipts r ON r.id=t.receipt_id AND r.task_id=t.task_id
                 WHERE t.id=?1 AND t.receipt_id=?2 AND t.task_id=?3",
                    params![transaction_id, id, dispatch.task_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|e| format!("TRANSACTION_CYCLE_MAPPING: {e}"))?;
            let mut rows = conn
                .prepare("SELECT cycle_id,anchors FROM delivery_cycles WHERE task_id=?1")
                .map_err(|e| e.to_string())?;
            let rows = rows
                .query_map([task], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let mut matches = Vec::new();
            for (cycle, anchors) in rows {
                let anchors: Vec<String> =
                    serde_json::from_str(&anchors).map_err(|e| e.to_string())?;
                if anchors.contains(&tip) {
                    matches.push(cycle);
                }
            }
            if matches.len() != 1 {
                return Err(format!(
                    "TRANSACTION_CYCLE_MAPPING: expected one cycle, found {}",
                    matches.len()
                ));
            }
            Ok(matches.pop())
        }
    }
}

/// Select close's current proof cycle without granting approval or changing state.
/// A pending/new dispatch prevents an older legacy row from authorizing close.
/// Daemon merge relays use the same selection before asking a worker to close;
/// repository, promotion and all other close gates remain authoritative.
pub fn close_cycle_verdict(
    root: &std::path::Path,
    dispatch: Option<&cas_types::VerificationDispatch>,
    legacy: Option<&cas_types::Verification>,
) -> cas_store::Result<Option<cas_types::Verification>> {
    match dispatch {
        Some(dispatch) if dispatch.state == cas_types::VerificationDispatchState::Resolved => {
            // An unbound system rejection can veto reuse, but cannot be
            // attributed to the verifier or authorize a typed close.
            let (_, verdict) = cas_store::current_verification(root, &dispatch.task_id)?;
            Ok(verdict.filter(|row| row.dispatch_id.as_deref() == Some(&dispatch.id)))
        }
        None => Ok(legacy.filter(|row| row.dispatch_id.is_none()).cloned()),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_types::VerificationProofBoundary;

    #[test]
    fn transaction_receipt_requires_exactly_one_cycle_cas_e01f() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let mut task = Task::new("cas-wcr-cycle".into(), "Transaction mapping".into());
        task.origin_project = Some("fixture".into());
        task.deliverables.factory_branch_anchor = Some("tip".into());
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&task)
            .unwrap();
        let conn = Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch(cas_store::DELIVERY_SCHEMA).unwrap();
        conn.execute("INSERT INTO worker_completion_receipts VALUES ('wcr-fixture',?1,'worker','worker','project:fixture','factory/w','tip','base','main','base','proof','scope',NULL,'2026-11-11T00:00:00Z')",[&task.id]).unwrap();
        conn.execute("INSERT INTO worker_delivery_transactions (id,receipt_id,task_id,state,created_at,updated_at) VALUES ('wdt-fixture','wcr-fixture',?1,'awaiting_merge','2026-11-11T00:00:00Z','2026-11-11T00:00:00Z')",[&task.id]).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            "worker",
            "supervisor",
            &VerificationProofBoundary::delivery("wcr-fixture".into(), "wdt-fixture".into()),
            chrono::Utc::now() + chrono::Duration::hours(1),
            false,
        )
        .unwrap();
        let cycle = current(&conn, &task, "tip").unwrap().unwrap();
        assert_eq!(
            receipt_cycle(&conn, &dispatch).unwrap(),
            Some(cycle.clone())
        );
        conn.execute(
            "UPDATE delivery_cycles SET anchors='[]' WHERE cycle_id=?1",
            [&cycle],
        )
        .unwrap();
        assert!(receipt_cycle(&conn, &dispatch).is_err());
        conn.execute(
            "UPDATE delivery_cycles SET anchors='[\"tip\"]' WHERE cycle_id=?1",
            [&cycle],
        )
        .unwrap();
        conn.execute("INSERT INTO delivery_cycles SELECT 'dc-ambiguous',project,task_id,cycle+1,anchors,start_base,ended_at,created_at,updated_at FROM delivery_cycles WHERE cycle_id=?1",[&cycle]).unwrap();
        assert!(receipt_cycle(&conn, &dispatch).is_err());
    }
}
