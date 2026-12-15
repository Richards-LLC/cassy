//! Factory process discovery and lease recovery used by daemon maintenance.

use crate::cli::factory::wedged::{RealProcessTable, find_worker_pid};
pub(super) use crate::mcp::tools::service::orphan_recovery::{
    recover_expired_leases_for_dead_holders, recover_worker_vanished,
};

pub(super) fn find_live_worker_pid(worker_name: &str) -> Option<u32> {
    find_worker_pid(&RealProcessTable, worker_name)
        .filter(|pid| cas_runtime::server_signals::pid_alive(*pid))
}
