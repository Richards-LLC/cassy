#!/usr/bin/env bash
set -euo pipefail

git apply --whitespace=nowarn - <<'PATCH'
diff --git a/crates/cas-mcp-server/src/tools/service/factory_remind.rs b/crates/cas-mcp-server/src/tools/service/factory_remind.rs
index e9812d8ad9..14b5cddc3f 100644
--- a/crates/cas-mcp-server/src/tools/service/factory_remind.rs
+++ b/crates/cas-mcp-server/src/tools/service/factory_remind.rs
@@ -920,7 +920,7 @@ impl CasService {
             )
         })?;
 
-        store.cancel(remind_id, &owner_id).map_err(|e| {
+        store.cancel_for_agent(remind_id, &owner_id).map_err(|e| {
             Self::error(
                 ErrorCode::INVALID_PARAMS,
                 format!("Failed to cancel reminder: {e}"),
diff --git a/crates/cas-store/src/reminder_store.rs b/crates/cas-store/src/reminder_store.rs
index 54ee78b597..0da25ba0a0 100644
--- a/crates/cas-store/src/reminder_store.rs
+++ b/crates/cas-store/src/reminder_store.rs
@@ -279,6 +279,51 @@ const MIGRATION_CROSS_SESSION: &str =
 const MIGRATION_TASK_ID: &str = "ALTER TABLE reminders ADD COLUMN task_id TEXT";
 /// Migration: when a worker hold suspended the reminder (cas-73b89).
 const MIGRATION_SUSPENDED_AT: &str = "ALTER TABLE reminders ADD COLUMN suspended_at TEXT";
+/// Migrations: the live supervisor registration that set the reminder in its
+/// registered factory `session_id`, by machine, registration epoch and name
+/// (cas-157e). NULL leaves the row unscoped.
+const MIGRATION_SUPERVISOR_SCOPE: [(&str, &str); 3] = [
+    ("supervisor_scope_machine", "ALTER TABLE reminders ADD COLUMN supervisor_scope_machine TEXT"),
+    ("supervisor_scope_epoch", "ALTER TABLE reminders ADD COLUMN supervisor_scope_epoch TEXT"),
+    ("supervisor_scope_name", "ALTER TABLE reminders ADD COLUMN supervisor_scope_name TEXT"),
+];
+
+const RECORD_SUPERVISOR_SCOPE_SQL: &str = "
+UPDATE reminders
+SET (supervisor_scope_machine, supervisor_scope_epoch, supervisor_scope_name) = (
+    SELECT a.machine_id, a.registered_at, a.name FROM agents a
+    WHERE a.id = reminders.supervisor_id AND a.role = 'supervisor'
+      AND a.status IN ('active', 'idle') AND a.factory_session = reminders.session_id
+      AND trim(coalesce(a.machine_id, '')) != '')
+WHERE id = ?1";
+
+const AGENT_MAY_CANCEL_SQL: &str = "
+WITH RECURSIVE
+  r AS (SELECT supervisor_id, session_id, supervisor_scope_machine AS machine,
+               supervisor_scope_epoch AS epoch, supervisor_scope_name AS name
+        FROM reminders WHERE id = ?1 AND status IN ('pending', 'suspended')),
+  chain(agent_id, epoch) AS (
+    SELECT supervisor_id, epoch FROM r WHERE machine IS NOT NULL
+    UNION
+    SELECT e.claimed_by, e.claimed_epoch
+    FROM agent_session_ends e JOIN chain c ON e.agent_id = c.agent_id AND e.registered_at = c.epoch, r
+    WHERE e.role = 'supervisor' AND e.machine_id = r.machine
+      AND json_extract(e.payload, '$.factory_session') = r.session_id
+      AND json_extract(e.payload, '$.name') = r.name)
+SELECT EXISTS(SELECT 1 FROM r WHERE machine IS NULL AND supervisor_id = ?2)
+    OR EXISTS(SELECT 1 FROM r, chain, agents a
+              WHERE a.id = ?2 AND a.role = 'supervisor' AND a.status IN ('active', 'idle')
+                AND a.factory_session = r.session_id AND a.machine_id = r.machine
+                AND chain.agent_id = a.id AND chain.epoch = a.registered_at
+                AND (a.name = r.name OR (a.id = r.supervisor_id AND a.registered_at = r.epoch)))";
+
+fn has_agents_table(conn: &Connection) -> Result<bool> {
+    Ok(conn.query_row(
+        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agents')",
+        [],
+        |row| row.get(0),
+    )?)
+}
 
 /// Trait for reminder storage operations
 #[allow(clippy::too_many_arguments)]
@@ -353,9 +398,19 @@ pub trait ReminderStore: Send + Sync {
     /// Mark a reminder as fired, optionally recording the triggering event
     fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<()>;
 
-    /// Cancel a reminder (must belong to the given owner)
+    /// Cancel a reminder by its recorded owner ID, for daemon and lifecycle
+    /// paths. An agent's own request uses [`Self::cancel_for_agent`].
     fn cancel(&self, id: i64, owner_id: &str) -> Result<()>;
 
+    /// Cancel at an agent's request (cas-157e). A reminder set by a live
+    /// supervisor in its factory stays bound to that registration, factory,
+    /// machine and the supervisor name it had then. A live supervisor there
+    /// may cancel it when it is that registration, or when it has that name
+    /// and reaches the registration through recorded handoff claims whose
+    /// every session end has the same factory, machine and name. An unscoped
+    /// reminder needs its exact owner.
+    fn cancel_for_agent(&self, id: i64, agent_id: &str) -> Result<()>;
+
     /// Suspend every pending reminder that targets an agent (worker hold).
     ///
     /// A hold is a pause: the worker's own wakes must not fire through it,
@@ -594,6 +649,15 @@ impl SqliteReminderStore {
             conn.execute_batch(MIGRATION_SUSPENDED_AT)?;
         }
 
+        for (column, migration) in MIGRATION_SUPERVISOR_SCOPE {
+            if conn
+                .prepare(&format!("SELECT {column} FROM reminders LIMIT 0"))
+                .is_err()
+            {
+                conn.execute_batch(migration)?;
+            }
+        }
+
         Ok(())
     }
 
@@ -756,7 +820,11 @@ impl ReminderStore for SqliteReminderStore {
                     task_id,
                 ],
             )?;
-            Ok(tx.last_insert_rowid())
+            let id = tx.last_insert_rowid();
+            if has_agents_table(tx)? {
+                tx.execute(RECORD_SUPERVISOR_SCOPE_SQL, [id])?;
+            }
+            Ok(id)
         })
     }
 
@@ -901,6 +969,25 @@ impl ReminderStore for SqliteReminderStore {
         Ok(())
     }
 
+    fn cancel_for_agent(&self, id: i64, agent_id: &str) -> Result<()> {
+        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
+            let allowed: bool =
+                tx.query_row(AGENT_MAY_CANCEL_SQL, params![id, agent_id], |row| row.get(0))?;
+            if !allowed
+                || tx.execute(
+                    "UPDATE reminders SET status = 'cancelled', cancelled_at = ?1 \
+                     WHERE id = ?2 AND status IN ('pending', 'suspended')",
+                    params![Utc::now().to_rfc3339(), id],
+                )? == 0
+            {
+                return Err(StoreError::NotFound(format!(
+                    "Reminder not found, not pending, or not cancellable by this agent: {id}"
+                )));
+            }
+            Ok(())
+        })
+    }
+
     fn suspend_pending_for_target(&self, target_id: &str) -> Result<usize> {
         let conn = crate::shared_db::lock_connection(&self.conn)?;
         let now = Utc::now().to_rfc3339();
PATCH
