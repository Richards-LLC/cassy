//! Whether a commit's check-runs still hold a completion wake.

use cas_landing::branch_ci::{check_run_failed, check_run_unfinished, select_latest_check_runs};

/// cas-e845 / cas-ae6a: whether a `ci_completed` wake must keep waiting on a
/// commit's check-runs. It shares merge admission's per-check rules (latest
/// completed non-cancelled run per name; the same unfinished and red predicates), so a
/// wake never fires while one of those checks is still running. A failed
/// check settles at once, as admission answers CI RED. A check whose runs were
/// all cancelled has no rerun at this SHA: admission waits for one before it
/// merges, but a completion wake settles and reports the cancellation.
pub fn check_runs_still_running(runs: &[serde_json::Value]) -> bool {
    let (latest, _all_cancelled) = select_latest_check_runs(runs);
    !latest.iter().any(|run| check_run_failed(run))
        && latest.into_iter().any(check_run_unfinished)
}
