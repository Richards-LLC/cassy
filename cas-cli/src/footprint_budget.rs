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

/// What an idle factory (one hub, one daemon, a Commander polling every five
/// seconds, no work queued) may cost per minute in total. The quiet-factory
/// soak test fails CI over these; idle work should be close to nothing.
pub mod idle {
    /// Processes started through `PATH`. Idle reads must be answered from
    /// caches; every past loop here was a `git` or `ps` per poll or per row.
    pub const SPAWNS_PER_MIN: u64 = 6;
    /// Create, modify, remove and write-close events under the projects,
    /// `.cas` and Codex trees. Logs and the hub's audit of each poll fit.
    pub const WRITES_PER_MIN: u64 = 300;
    /// File and directory opens under the same trees (Linux reports them).
    /// A rescan of a sessions tree or a queue reopened every tick does not fit.
    pub const OPENS_PER_MIN: u64 = 600;
    /// GitHub calls. Nothing idle needs GitHub.
    pub const GH_CALLS_PER_MIN: u64 = 1;
    /// CPU seconds of the hub and daemon process trees together.
    pub const CPU_SECS_PER_MIN: f64 = 3.0;
}
