use super::append_spawn_audit;
use super::spawn_verification::{notify_supervisor_or_defer, record_terminal_spawn_state};
use crate::store::open_prompt_queue_store;
use crate::factory::daemon::FactoryDaemon;
use std::time::Instant;

pub(super) fn shutdown_targets(
    live_workers: &[String],
    in_flight_worker: Option<&str>,
    count: Option<usize>,
    names: &[String],
) -> Vec<String> {
    if !names.is_empty() {
        return names.to_vec();
    }

    let count = count.unwrap_or(0);
    let mut targets: Vec<String> = if count == 0 {
        live_workers.to_vec()
    } else {
        live_workers.iter().take(count).cloned().collect()
    };
    let should_include_in_flight = count == 0 || targets.len() < count;
    if should_include_in_flight {
        if let Some(worker) = in_flight_worker {
            if !targets.iter().any(|target| target == worker) {
                targets.push(worker.to_string());
            }
        }
    }
    targets
}

/// Mark only the currently-running spawn generation as cancelled. Retired
/// worker names in `dead_workers` are intentionally not consulted here:
/// a later spawn that reuses the same name is a different generation.
pub(super) fn cancel_targeted_in_flight_spawn(
    cancelled_spawns: &mut std::collections::HashSet<String>,
    in_flight_worker: Option<&str>,
    shutdown_targets: &[String],
    cancellation: Option<&crate::factory::app::provisioning::ProvisioningCancellation>,
) {
    if let Some(worker) = in_flight_worker {
        if shutdown_targets.iter().any(|target| target == worker) {
            cancelled_spawns.insert(worker.to_string());
            if let Some(cancellation) = cancellation {
                cancellation.cancel();
            }
        }
    }
}

pub(super) fn take_spawn_cancellation(
    cancelled_spawns: &mut std::collections::HashSet<String>,
    worker_name: &str,
) -> bool {
    cancelled_spawns.remove(worker_name)
}

/// Whether a pending spawn existed when a shutdown request was issued.
/// Queue IDs are monotonic. A direct GUI/WS action has no durable ID and is
/// conservatively treated as already pending so interactive shutdown keeps its
/// historical behavior.
pub(super) fn spawn_predates_shutdown(spawn_request: Option<i64>, shutdown_request: Option<i64>) -> bool {
    match (spawn_request, shutdown_request) {
        (Some(spawn), Some(shutdown)) => spawn <= shutdown,
        _ => true,
    }
}

pub(super) fn enqueue_spawn_cancelled_notice(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    worker_name: &str,
    cleanup_status: &str,
) -> anyhow::Result<i64> {
    let queue = open_prompt_queue_store(cas_dir)?;
    let summary = format!("Worker spawn cancelled: {worker_name}");
    let message = format!(
        "Factory spawn for worker '{worker_name}' was cancelled by a shutdown that arrived \
         while it was still building. No worker pane was registered. {cleanup_status}"
    );
    // The supervisor asked for the shutdown; this receipt is state (cas-7a05).
    let id = crate::factory::app::enqueue_state_notice(
        queue.as_ref(), "director", supervisor_name, Some(factory_session), Some(&summary), &message,
    )?;
    Ok(id)
}

/// cas-00d5: close out a shutdown request. The row gets a terminal
/// `stopped` or `failed` state (deferred to the store worker when this pass's
/// store budget is spent, never dropped), and a failure is queued to the
/// supervisor, who otherwise only saw "Queued shutdown request".
pub(super) fn record_shutdown_outcome(
    cas_dir: &std::path::Path,
    factory_session: &str,
    supervisor_name: &str,
    request_id: Option<i64>,
    report: &crate::factory::app::render_and_ops::epic_workers::ShutdownReport,
) {
    let stopped = report.stopped.len();
    let lines = shutdown_receipt_lines(report);
    let (audit_outcome, state) = if report.failed.is_empty() {
        ("completed", cas_store::SpawnLifecycleState::Stopped)
    } else {
        ("failed", cas_store::SpawnLifecycleState::Failed)
    };
    let detail = if lines.is_empty() {
        "No live workers matched the request.".to_string()
    } else {
        lines.join("; ")
    };
    append_spawn_audit(
        cas_dir,
        factory_session,
        request_id,
        None,
        "shutdown",
        audit_outcome,
        &detail,
    );
    if let Some(id) = request_id {
        record_terminal_spawn_state(cas_dir, id, state, None, &detail, false);
    }
    // cas-3e412: a completed shutdown stays in the spawn audit above. A
    // failure may leave a worker running, so the supervisor is told once.
    if report.failed.is_empty() {
        return;
    }
    let request = request_id
        .map(|id| format!("shutdown request {id}"))
        .unwrap_or_else(|| "direct shutdown request".to_string());
    let mut body = format!(
        "Factory {request}: {stopped} worker(s) stopped, {} failed. Workers that failed may still be running; retry shutdown_workers or check worker_status.\n- {}",
        report.failed.len(),
        lines.join("\n- "),
    );
    let released: Vec<&str> = report.stopped.iter().flat_map(|(_, tasks)| tasks).map(String::as_str).collect();
    if !released.is_empty() {
        body.push_str(&format!("\nNext action: reassign {}.", released.join(", ")));
    }
    let preserved: Vec<&str> = report
        .preserved_deliveries
        .iter()
        .flat_map(|(_, tasks)| tasks)
        .map(String::as_str)
        .collect();
    if !preserved.is_empty() {
        body.push_str(&format!(
            "\nPending deliveries preserved (not released to Open): {} — review/merge or decline with `task action=request_changes` before spawning or reassigning.",
            preserved.join(", "),
        ));
    }
    let summary = format!("Worker shutdown: {stopped} stopped, {} failed", report.failed.len());
    notify_supervisor_or_defer(cas_dir, supervisor_name, factory_session, summary, body, false);
}

/// Open, in-progress and blocked tasks still assigned to `worker`, by name or
/// by one of its `agent_ids`: the bindings a shutdown releases (cas-7a94).
/// AwaitingMerge stays bound.
pub(super) fn releasable_task_ids(cas_dir: &std::path::Path, worker: &str, agent_ids: &[String]) -> Vec<String> {
    let Ok(store) = crate::store::open_task_store_cached(cas_dir) else {
        return Vec::new();
    };
    store
        .list(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|task| {
            crate::factory::app::render_and_ops::epic_workers::held_by_worker(task, worker, agent_ids)
                && matches!(
                    task.status,
                    cas_types::TaskStatus::Open
                        | cas_types::TaskStatus::InProgress
                        | cas_types::TaskStatus::Blocked
                )
        })
        .map(|task| task.id)
        .collect()
}

/// One line per worker for the shutdown receipt (cas-b06f, cas-5bb2).
fn shutdown_receipt_lines(
    report: &crate::factory::app::render_and_ops::epic_workers::ShutdownReport,
) -> Vec<String> {
    report
        .stopped
        .iter()
        .map(|(name, released)| {
            let preserved = report
                .preserved_deliveries
                .iter()
                .find(|(worker, _)| worker == name)
                .map(|(_, tasks)| tasks.as_slice())
                .unwrap_or(&[]);
            match (released.is_empty(), preserved.is_empty()) {
                (true, true) => format!("{name}: stopped; held no open task"),
                (false, true) => format!("{name}: stopped; released {}", released.join(", ")),
                (true, false) => format!(
                    "{name}: stopped; preserved pending deliveries {} (not released to Open; review/merge or `task action=request_changes`)",
                    preserved.join(", "),
                ),
                (false, false) => format!(
                    "{name}: stopped; released {}; preserved pending deliveries {} (not released to Open; review/merge or `task action=request_changes`)",
                    released.join(", "),
                    preserved.join(", "),
                ),
            }
        })
        .chain(
            report
                .failed
                .iter()
                .map(|(name, error)| format!("{name}: NOT stopped: {error}")),
        )
        .collect()
}

impl FactoryDaemon {
    /// Process pending spawn actions without blocking the main loop.
    ///
    /// Git worktree creation (the slow part) runs on a background thread via
    /// `spawn_blocking`. Only one background spawn runs at a time. Each tick we
    /// either: (a) check if the in-flight spawn finished, or (b) start a new one.
    pub(in super::super) fn poll_worker_cleanup_jobs_at(&mut self, now: Instant) {
        self.app.poll_worker_worktree_cleanups();
        self.app.warn_worker_cleanups_at(now);
        self.app.expire_worker_cleanups_at(now);
    }
}
