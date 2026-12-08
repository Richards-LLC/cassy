//! What one Cassy process may cost per minute. The quiet-factory soak test
//! fails CI over these, and the daemon's footprint watchdog alerts the
//! operator when a live machine stays over one for [`OVER_BUDGET_FOR`].
use std::time::Duration;

/// Processes one Cassy process starts per minute.
pub const SPAWNS_PER_MIN: u64 = 120;
/// CPU seconds one Cassy process uses per minute (a fifth of a core).
pub const CPU_SECS_PER_MIN: f64 = 12.0;
/// Files one Cassy process writes under `.cas` trees per minute.
pub const WRITES_PER_MIN: u64 = 120;
/// GitHub API calls one machine makes per minute.
pub const GH_CALLS_PER_MIN: u64 = 10;
/// GitHub core requests left in the shared hourly budget below which the
/// machine is over budget.
pub const GH_CORE_REMAINING_FLOOR: u64 = 500;
/// Live processes whose Cassy parent has exited.
pub const ORPHANS: u64 = 0;
/// How long a metric stays over budget before the operator is alerted.
pub const OVER_BUDGET_FOR: Duration = Duration::from_secs(10 * 60);
