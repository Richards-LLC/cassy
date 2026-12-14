//! What one Cassy process may cost per minute. The quiet-factory soak test
//! fails CI over these, and the daemon's footprint watchdog alerts the
//! operator when a live machine stays over one for [`OVER_BUDGET_FOR`].
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

const PUBLISH_EVERY_SECS: u64 = 60;

static SPAWNS: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
static PUBLISHED_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn footprint_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".cas").join("footprint"))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// This thread's spawns and writes, which parallel tests cannot disturb.
    pub(crate) static THREAD_COUNTS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

pub(crate) fn note_spawn() {
    SPAWNS.fetch_add(1, Ordering::Relaxed);
    #[cfg(any(test, feature = "test-support"))]
    THREAD_COUNTS.with(|counts| counts.set((counts.get().0 + 1, counts.get().1)));
    publish();
}

pub(crate) fn note_write() {
    WRITES.fetch_add(1, Ordering::Relaxed);
    #[cfg(any(test, feature = "test-support"))]
    THREAD_COUNTS.with(|counts| counts.set((counts.get().0, counts.get().1 + 1)));
    publish();
}

/// Cumulative process-wide spawn and write totals.
pub(crate) fn activity_counts() -> (u64, u64) {
    (
        SPAWNS.load(Ordering::Relaxed),
        WRITES.load(Ordering::Relaxed),
    )
}

fn publish() {
    if cfg!(any(test, feature = "test-support")) {
        return;
    }
    let now = now_secs();
    let last = PUBLISHED_AT.load(Ordering::Relaxed);
    if last == 0 {
        let _ = PUBLISHED_AT.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
        return;
    }
    if now < last + PUBLISH_EVERY_SECS
        || PUBLISHED_AT
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let Some(dir) = footprint_dir().map(|dir| dir.join("proc")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let (spawns, writes) = activity_counts();
    let _ = std::fs::write(
        dir.join(std::process::id().to_string()),
        format!("{spawns} {writes}"),
    );
}
