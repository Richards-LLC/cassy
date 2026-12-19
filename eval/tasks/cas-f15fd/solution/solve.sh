#!/usr/bin/env bash
set -euo pipefail

git apply --whitespace=nowarn - <<'PATCH'
diff --git a/cas-cli/src/mcp/daemon_hooks.rs b/cas-cli/src/mcp/daemon_hooks.rs
index 2b35e0988e..9664621892 100644
--- a/cas-cli/src/mcp/daemon_hooks.rs
+++ b/cas-cli/src/mcp/daemon_hooks.rs
@@ -286,10 +286,6 @@ impl DaemonMcpHooks for McpHost {
         workflow::check_runs_still_running(runs)
     }
 
-    fn check_suite_passed(&self, runs: &[Value]) -> bool {
-        workflow::check_suite_passed(runs)
-    }
-
     fn direct_verdict(&self, dispatch: &VerificationDispatch) -> String {
         premerge_verification::direct_verdict(dispatch)
     }
diff --git a/crates/cas-factory-runtime/src/factory/daemon/mcp_hooks.rs b/crates/cas-factory-runtime/src/factory/daemon/mcp_hooks.rs
index 2b588e5039..75944a074a 100644
--- a/crates/cas-factory-runtime/src/factory/daemon/mcp_hooks.rs
+++ b/crates/cas-factory-runtime/src/factory/daemon/mcp_hooks.rs
@@ -213,7 +213,6 @@ pub trait DaemonMcpHooks: Send + Sync {
     fn resolve_repo_root(&self, root: &Path, target: &WorkTarget) -> Option<PathBuf>;
 
     fn check_runs_still_running(&self, runs: &[Value]) -> bool;
-    fn check_suite_passed(&self, runs: &[Value]) -> bool;
 
     fn direct_verdict(&self, dispatch: &VerificationDispatch) -> String;
     fn launch_factory_verifier(
diff --git a/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch.rs b/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch.rs
index 564b0bba98..871e80b63c 100644
--- a/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch.rs
+++ b/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch.rs
@@ -282,7 +282,7 @@ pub fn ci_completed_runs(
     transport: &impl CiTransport,
     condition: &CiCompleted,
 ) -> Result<Option<Vec<CiRun>>, CiWatchError> {
-    let mut runs: Vec<CiRun> = transport
+    let runs: Vec<CiRun> = transport
         .runs_for_sha(&condition.sha)?
         .into_iter()
         .filter(|run| match &condition.workflow {
@@ -312,13 +312,7 @@ pub fn ci_completed_runs(
         if mcp().check_runs_still_running(&ours) {
             return Ok(None);
         }
-        for run in runs.iter_mut().filter(|run| run.conclusion.as_deref() == Some("cancelled")) {
-            let own: Vec<serde_json::Value> =
-                ours.iter().filter(|check| suite_of(*check) == run.check_suite_id).cloned().collect();
-            if mcp().check_suite_passed(&own) {
-                run.conclusion = Some("success".to_string());
-            }
-        }
+        // Check runs gate readiness only. The workflow conclusion is GitHub's.
     }
     Ok(Some(runs))
 }
diff --git a/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch/delivery_wake.rs b/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch/delivery_wake.rs
index 41f8c6ffe6..34fbac8957 100644
--- a/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch/delivery_wake.rs
+++ b/crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch/delivery_wake.rs
@@ -131,8 +131,10 @@ pub fn delivery_ci_rearms(
                 && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true)
                 && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha")).and_then(serde_json::Value::as_str) == Some(sha);
             if rows.iter().filter(ours).any(|row| row.status == cas_store::ReminderStatus::Pending) { continue; }
+            // A manual reminder or another task may have delivered this
+            // observation. Its coalesced watch still tracks future attempts.
             let Some(fired) = rows.iter().filter(ours).rev()
-                .find(|row| row.status == cas_store::ReminderStatus::Fired) else { continue };
+                .find(|row| row.observed_completion()) else { continue };
             let filter = fired.trigger_filter.as_ref().expect("filtered CI condition");
             let condition = parse_ci_completed(filter).map_err(anyhow::Error::msg)?;
             let runs: Vec<_> = transport.runs_for_sha(sha).map_err(|error| anyhow::anyhow!("{error}"))?.into_iter().filter(|run| {
diff --git a/crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminders.rs b/crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminders.rs
index fee21aba39..8fc8ca7d0c 100644
--- a/crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminders.rs
+++ b/crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminders.rs
@@ -519,9 +519,13 @@ pub fn fire_reminder(
     let event_json = triggering_event.map(ReminderTriggerContext::to_json);
 
     // Mark as fired first to prevent double-fire on next tick
-    if let Err(e) = reminder_store.mark_fired(reminder.id, event_json.as_ref()) {
-        tracing::error!("Failed to mark reminder {} as fired: {}", reminder.id, e);
-        return;
+    match reminder_store.mark_fired(reminder.id, event_json.as_ref()) {
+        Ok(true) => {}
+        Ok(false) | Err(cas_store::StoreError::NotFound(_)) => return,
+        Err(e) => {
+            tracing::error!("Failed to mark reminder {} as fired: {}", reminder.id, e);
+            return;
+        }
     }
 
     let mut payload = serde_json::json!({
diff --git a/crates/cas-store/src/reminder_store.rs b/crates/cas-store/src/reminder_store.rs
index 0da25ba0a0..04c7231fb7 100644
--- a/crates/cas-store/src/reminder_store.rs
+++ b/crates/cas-store/src/reminder_store.rs
@@ -132,8 +132,8 @@ pub struct Reminder {
     pub fired_at: Option<DateTime<Utc>>,
     /// When the reminder was cancelled (if it was)
     pub cancelled_at: Option<DateTime<Utc>>,
-    /// JSON snapshot of the DirectorEvent that triggered this reminder
-    /// (only set for event-based reminders after firing)
+    /// Event observed by this reminder, including a CI observation
+    /// already delivered through another subscription.
     pub fired_event: Option<serde_json::Value>,
     /// Factory session that registered this reminder (`CAS_FACTORY_SESSION`).
     /// Event-based fires only match in this session (cas-fcd4 multi-factory).
@@ -156,6 +156,15 @@ pub struct Reminder {
     pub task_id: Option<String>,
 }
 
+impl Reminder {
+    /// A duplicate CI watch records the observation without issuing a wake.
+    pub fn observed_completion(&self) -> bool {
+        self.status == ReminderStatus::Fired
+            || (self.status == ReminderStatus::Cancelled
+                && self.fired_event.as_ref().is_some_and(|event| event["event_type"] == "ci_completed"))
+    }
+}
+
 /// Wire prefix that marks a prompt-queue row as a fired-reminder delivery.
 ///
 /// The prompt queue has no message-type column, so this prefix IS the
@@ -395,8 +404,9 @@ pub trait ReminderStore: Send + Sync {
     /// Get pending event-based reminders matching a specific event type
     fn get_event_reminders(&self, event_type: &str) -> Result<Vec<Reminder>>;
 
-    /// Mark a reminder as fired, optionally recording the triggering event
-    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<()>;
+    /// Claim delivery and record the event. False consumes a duplicate CI
+    /// observation without delivering another wake.
+    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<bool>;
 
     /// Cancel a reminder by its recorded owner ID, for daemon and lifecycle
     /// paths. An agent's own request uses [`Self::cancel_for_agent`].
@@ -932,23 +942,46 @@ impl ReminderStore for SqliteReminderStore {
         Ok(reminders)
     }
 
-    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<()> {
-        let conn = crate::shared_db::lock_connection(&self.conn)?;
+    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<bool> {
         let now = Utc::now().to_rfc3339();
         let event_str = fired_event.map(|e| e.to_string());
-
-        let rows = conn.execute(
-            "UPDATE reminders SET status = 'fired', fired_at = ?, fired_event = ? WHERE id = ? AND status = 'pending'",
-            params![now, event_str, id],
-        )?;
-
-        if rows == 0 {
-            return Err(StoreError::NotFound(format!(
-                "Reminder not found or not pending: {id}"
-            )));
-        }
-
-        Ok(())
+        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
+            if fired_event.is_some_and(|event| event["event_type"] == "ci_completed")
+                && tx.execute(
+                    "UPDATE reminders AS pending
+                     SET status = 'cancelled', cancelled_at = ?1, fired_event = ?2
+                     WHERE id = ?3 AND status = 'pending' AND EXISTS (
+                         SELECT 1 FROM reminders AS prior
+                         WHERE prior.status = 'fired' AND prior.trigger_event = 'ci_completed'
+                           AND coalesce(prior.target_id, prior.supervisor_id)
+                               = coalesce(pending.target_id, pending.supervisor_id)
+                           AND json_extract(prior.fired_event, '$.data.sha') = json_extract(?2, '$.data.sha')
+                           AND (json_extract(prior.fired_event, '$.data.workflow') IS NULL)
+                               = (json_extract(?2, '$.data.workflow') IS NULL)
+                           AND NOT EXISTS (
+                               SELECT json_extract(value, '$.id'), json_extract(value, '$.attempt')
+                               FROM json_each(?2, '$.data.runs')
+                               EXCEPT
+                               SELECT json_extract(value, '$.id'), json_extract(value, '$.attempt')
+                               FROM json_each(prior.fired_event, '$.data.runs')
+                           )
+                     )",
+                    params![now, event_str, id],
+                )? != 0
+            {
+                return Ok(false);
+            }
+            let rows = tx.execute(
+                "UPDATE reminders SET status = 'fired', fired_at = ?, fired_event = ? WHERE id = ? AND status = 'pending'",
+                params![now, event_str, id],
+            )?;
+            if rows == 0 {
+                return Err(StoreError::NotFound(format!(
+                    "Reminder not found or not pending: {id}"
+                )));
+            }
+            Ok(true)
+        })
     }
 
     fn cancel(&self, id: i64, owner_id: &str) -> Result<()> {
diff --git a/crates/cas-workflow/src/factory_delivery_wake.rs b/crates/cas-workflow/src/factory_delivery_wake.rs
index b10d6a80d0..d7a9fe3e79 100644
--- a/crates/cas-workflow/src/factory_delivery_wake.rs
+++ b/crates/cas-workflow/src/factory_delivery_wake.rs
@@ -100,17 +100,35 @@ pub fn full_sha(value: &str) -> bool {
     value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
 }
 
+fn local_assignee<'a>(registered: &'a [Agent], task: &Task, fallback: Option<&str>) -> Option<&'a Agent> {
+    use cas_project::task_audit::{PARKED, PARKED_STATE};
+
+    let assignee = task.assignee.as_deref().or(fallback)?;
+    let machine = Agent::get_or_generate_machine_id();
+    let origin = task.notes.rsplit("\n\n").find_map(|block| {
+        let (_, event) = crate::cloud::syncer::pull::lifecycle_audit_note(block)?;
+        let (_, state) = event.strip_prefix(PARKED)?.rsplit_once(PARKED_STATE)?;
+        let (_, park) = state.split_once("[CAS_PARK origin_machine=")?;
+        park.split_whitespace().next()
+    });
+    if origin.is_some_and(|host| host != machine) { return None; }
+    registered.iter().find(|agent| (agent.id == assignee || agent.name == assignee)
+        && agent.machine_id.as_ref().is_none_or(|id| id == &machine))
+}
+
+/// CI and landing reminders stay on the assignee's host, even when
+/// another host holds the crown for the merge.
 pub fn owner(root: &Path, task: &Task, actor: &str) -> Result<Option<Agent>> {
     let agents = crate::store::open_agent_store(root)?;
     let registered = agents.list(None)?;
-    if let Some((holder, _)) = crown_merge(root, task) {
-        return Ok(registered.into_iter().find(|agent| agent.id == holder.agent_id
-            && agent.role == cas_types::AgentRole::Supervisor && agent.status != cas_types::AgentStatus::Shutdown));
+    let Some(actor) = local_assignee(&registered, task, Some(actor))
+        else { return Ok(None) };
+    if let Some((holder, _)) = crown_merge(root, task)
+        && let Some(lead) = registered.iter().find(|agent| agent.id == holder.agent_id
+            && agent.role == cas_types::AgentRole::Supervisor && agent.status != cas_types::AgentStatus::Shutdown)
+    {
+        return Ok(Some(lead.clone()));
     }
-    let actor = task.assignee.as_deref().and_then(|assignee| registered.iter()
-        .find(|agent| agent.id == assignee || agent.name == assignee))
-        .or_else(|| registered.iter().find(|agent| agent.id == actor || agent.name == actor));
-    let Some(actor) = actor else { return Ok(None) };
     let supervisor = match crate::factory_session_scope::adopted_worker_supervisor(root, actor) {
         Some(supervisor) => supervisor,
         None => {
@@ -124,8 +142,7 @@ pub fn owner(root: &Path, task: &Task, actor: &str) -> Result<Option<Agent>> {
 }
 
 /// cas-25ad: the unexpired crown holder and the default branch `task` merges
-/// into, when that merge is lead-only (G-177). Every wake, queue and relay
-/// path asks this, so each names the supervisor the merge gate admits.
+/// into, when that merge is lead-only (G-177).
 pub fn crown_merge(root: &Path, task: &Task) -> Option<(crate::cloud::crown::Holder, String)> {
     let holder = crate::cloud::crown::snapshot(root)?.holder;
     if holder.expires_at <= chrono::Utc::now() {
@@ -138,6 +155,17 @@ pub fn crown_merge(root: &Path, task: &Task) -> Option<(crate::cloud::crown::Hol
 pub fn arm_event(
     root: &Path, supervisor: &Agent, task: &str, event: &str, filter: &Value, rearm: bool,
 ) -> Result<()> {
+    match crate::store::open_task_store_local(root)?.get(task) {
+        Ok(delivery) => {
+            if local_assignee(&crate::store::open_agent_store(root)?.list(None)?, &delivery, None).is_none() {
+                return Ok(());
+            }
+        }
+        Err(cas_store::StoreError::TaskNotFound(_)) => {
+            if !task.strip_prefix("merge-").is_some_and(full_sha) { return Ok(()) }
+        }
+        Err(error) => return Err(error.into()),
+    }
     let mut filter = filter.clone();
     filter["delivery_wake"] = Value::Bool(true);
     let lock = std::fs::OpenOptions::new().create(true).truncate(false)
@@ -150,7 +178,7 @@ pub fn arm_event(
     if reminders.list_for_task(task)?.iter().any(|row| {
         row.trigger_event.as_deref() == Some(event)
             && row.trigger_filter.as_ref() == Some(&filter)
-            && (row.status == ReminderStatus::Pending || (!rearm && row.status == ReminderStatus::Fired))
+            && (row.status == ReminderStatus::Pending || (!rearm && row.observed_completion()))
     }) { return Ok(()); }
     reminders.create_with_scope(
         &supervisor.id, None,
@@ -465,9 +493,11 @@ fn parked_in_project(root: &Path, task: &Task, project_id: Option<&str>) -> bool
         && Application.task_owned_by_project(task, root, project_id)
 }
 
-/// The delivery's wake goes to its owner, so another session's supervisor
-/// leaves it to that session's own pass.
+/// A local reminder does not confer merge authority on the worker's host.
 fn owned_by(root: &Path, task: &Task, supervisor: &Agent) -> bool {
+    if let Some((holder, _)) = crown_merge(root, task) {
+        return holder.agent_id == supervisor.id;
+    }
     owner(root, task, &supervisor.id).ok().flatten().is_some_and(|owner| owner.id == supervisor.id)
 }
 
PATCH
