#!/usr/bin/env bash
set -euo pipefail

git apply --whitespace=nowarn - <<'PATCH'
diff --git a/crates/cas-mcp-server/src/server/mod.rs b/crates/cas-mcp-server/src/server/mod.rs
index 6cb24d14fa..39a7b906ab 100644
--- a/crates/cas-mcp-server/src/server/mod.rs
+++ b/crates/cas-mcp-server/src/server/mod.rs
@@ -212,8 +212,14 @@ impl CasCore {
     /// successor: same harness incarnation and conversation, no recorded end.
     fn sibling_transport(&self, pinned: &crate::types::Agent, row: &crate::types::Agent) -> bool {
         use crate::daemon::{LivenessOutcome, PPID_STARTTIME_KEY};
-        pinned.ppid == row.ppid
-            && pinned.metadata.get(PPID_STARTTIME_KEY) == row.metadata.get(PPID_STARTTIME_KEY)
+        // cas-0c805: a row the SessionStart hook committed names the harness
+        // itself, with no parent. A Codex core pins that row.
+        let harness = |agent: &crate::types::Agent| match agent.ppid {
+            Some(parent) => (Some(parent), agent.metadata.get(PPID_STARTTIME_KEY)
+                .and_then(|start| start.parse::<u64>().ok())),
+            None => (agent.pid, agent.pid_starttime),
+        };
+        harness(pinned) == harness(row)
             && pinned.cc_session_id == row.cc_session_id
             && matches!(
                 crate::daemon::evaluate_liveness(
PATCH
