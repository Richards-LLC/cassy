use super::*;

/// The exact m213 dispatch table shape before m230 made repository proofs
/// durable. This is intentionally created outside the store so its modern
/// baseline DDL cannot mask the missing-column upgrade.
pub(super) fn create_pre_m230_dispatch_store(cas_dir: &std::path::Path) {
    let conn = Connection::open(cas_dir.join("cas.db")).expect("legacy fixture db");
    conn.execute_batch(
        "CREATE TABLE verification_dispatches (
                 id TEXT PRIMARY KEY,
                 task_id TEXT NOT NULL,
                 receipt_id TEXT,
                 delivery_transaction_id TEXT,
                 requester_agent_id TEXT NOT NULL,
                 owner_agent_id TEXT NOT NULL,
                 verifier_agent_id TEXT,
                 capability_id TEXT,
                 state TEXT NOT NULL DEFAULT 'pending',
                 requested_at TEXT NOT NULL,
                 deadline_at TEXT NOT NULL,
                 resolved_at TEXT,
                 recovery_action TEXT NOT NULL DEFAULT 'supervisor_redispatch_or_direct'
             );
             INSERT INTO verification_dispatches
                 (id, task_id, requester_agent_id, owner_agent_id, requested_at, deadline_at)
             VALUES
                 ('vdispatch-pre-m230', 'cas-pre-m230', 'worker', 'supervisor',
                  '2026-08-09T22:00:00+00:00', '2026-08-09T23:00:00+00:00');",
    )
    .expect("create pre-m230 dispatch fixture");
}
