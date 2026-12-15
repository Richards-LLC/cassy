//! Factory process discovery and lease recovery used by daemon maintenance.
//! The `cas` host owns orphan recovery; see [`crate::host`].

use std::path::Path;

use cas_runtime::agent_liveness::{RealProcessTable, find_worker_pid};
use cas_store::AgentStore;
use cas_types::Agent;

/// Tasks a worker-death recovery parked or held.
pub(super) struct OrphanRecoverySummary {
    pub recovered_task_ids: Vec<String>,
}

pub(super) fn recover_worker_vanished(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
) -> OrphanRecoverySummary {
    OrphanRecoverySummary {
        recovered_task_ids: crate::host::host().recover_worker_vanished(
            cas_root,
            agent_store,
            agent,
            held_task_ids,
            reason,
        ),
    }
}

pub(super) fn recover_expired_leases_for_dead_holders(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    expired: &[(String, String)],
    stale_threshold_secs: i64,
) -> Vec<OrphanRecoverySummary> {
    crate::host::host()
        .recover_expired_leases_for_dead_holders(cas_root, agent_store, expired, stale_threshold_secs)
        .into_iter()
        .map(|recovered_task_ids| OrphanRecoverySummary { recovered_task_ids })
        .collect()
}

pub(super) fn find_live_worker_pid(worker_name: &str) -> Option<u32> {
    find_worker_pid(&RealProcessTable, worker_name)
        .filter(|pid| cas_runtime::server_signals::pid_alive(*pid))
}
