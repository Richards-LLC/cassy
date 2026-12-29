//! Thread-scoped bounds on store waits (GH #1165).
//!
//! The factory daemon renders the TUI and forwards keystrokes on one thread.
//! Before this module, a store call on that thread could wait out a foreign
//! SQLite write lock (5 s busy handler, then up to ~31 s of retries) or a
//! cross-process flock, and the operator's terminal froze for minutes.
//!
//! Two thread-local scopes let such a thread bound or forbid those waits
//! without changing any other thread's behaviour:
//!
//! - [`bound_waits_until`] sets a deadline. Every wait the store layer runs
//!   on this thread checks it: the SQLite busy handler, the
//!   `begin_immediate_with_retry` and `with_write_retry` backoffs, the
//!   in-process connection mutex, and file locks taken through
//!   [`lock_file_exclusive_within_budget`]. Past the deadline they fail fast
//!   with a `SQLITE_BUSY`-shaped error, so callers' existing busy handling
//!   applies and the work is retried on a later pass.
//! - [`grant_waits_for`] gives one deliberate action (a worker shutdown) its
//!   own bounded deadline in place of a spent pass budget (cas-00d5).
//! - [`forbid_store_access`] marks a region that must not touch the store at
//!   all. A store access inside it is counted (see
//!   [`store_access_violations`]) and logged, so a test can prove a code path
//!   is store-free.
//! - [`busy_scope`] remembers that some step in it gave up on a busy database,
//!   even when the caller dropped that error. Work that is repeated as a whole,
//!   such as a cloud pull, checks it once before it counts as done (cas-0b93).
//!
//! All are plain thread-locals. They only work for code that stays on the
//! thread that set them: a future driven by `Runtime::block_on`, a std thread,
//! or synchronous code. A Tokio task that can migrate between worker threads
//! must not hold a guard across an `.await`.

use std::cell::Cell;
use std::fs::File;
use std::time::{Duration, Instant};

use rusqlite::ffi;

use crate::StoreError;

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static FORBID_DEPTH: Cell<u32> = const { Cell::new(0) };
    static VIOLATIONS: Cell<u64> = const { Cell::new(0) };
    /// Whether a step gave up on a busy database. `None` outside a scope.
    static GAVE_UP: Cell<Option<bool>> = const { Cell::new(None) };
    static LAST_VIOLATION: Cell<Option<&'static str>> = const { Cell::new(None) };
    static LONG_WAIT: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

/// Drops the notice [`on_long_wait`] set, if it never ran.
#[must_use = "the notice can run only while the guard is alive"]
pub struct LongWaitGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for LongWaitGuard {
    fn drop(&mut self) {
        LONG_WAIT.with(|cell| cell.set(None));
    }
}

/// Run `notice` once, when a write on this thread has waited
/// [`crate::SQLITE_BUSY_TIMEOUT`] for another process. The store retries past
/// that, so without a notice a foreground command looks stuck (cas-0b93).
pub fn on_long_wait(notice: impl FnOnce() + 'static) -> LongWaitGuard {
    LONG_WAIT.with(|cell| cell.set(Some(Box::new(notice))));
    LongWaitGuard {
        _not_send: std::marker::PhantomData,
    }
}

/// Restores the previous deadline when dropped.
#[must_use = "the wait bound lasts only while the guard is alive"]
pub struct WaitBudgetGuard {
    previous: Option<Instant>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for WaitBudgetGuard {
    fn drop(&mut self) {
        DEADLINE.with(|cell| cell.set(self.previous));
    }
}

/// Bound every store wait on this thread until `deadline`.
///
/// Nested guards keep the earlier deadline, so an inner scope can tighten the
/// bound but never extend it.
pub fn bound_waits_until(deadline: Instant) -> WaitBudgetGuard {
    let previous = DEADLINE.with(Cell::get);
    let effective = previous.map_or(deadline, |prev| prev.min(deadline));
    DEADLINE.with(|cell| cell.set(Some(effective)));
    WaitBudgetGuard {
        previous,
        _not_send: std::marker::PhantomData,
    }
}

/// [`bound_waits_until`] `now + budget`.
pub fn bound_waits_for(budget: Duration) -> WaitBudgetGuard {
    bound_waits_until(Instant::now() + budget)
}

/// Give a deliberate, rare action its own budget of `budget` from now,
/// replacing whatever is left of the deadline in force (cas-00d5).
///
/// A factory shutdown runs inside a loop pass whose budget earlier work may
/// already have spent; under [`bound_waits_until`] it could never wait at
/// all. The grant stays bounded, so contention still cannot freeze the
/// thread for long. An unbounded thread stays unbounded. The previous
/// deadline is restored when the guard drops.
pub fn grant_waits_for(budget: Duration) -> WaitBudgetGuard {
    let previous = DEADLINE.with(Cell::get);
    let granted = previous.map(|_| Instant::now() + budget);
    DEADLINE.with(|cell| cell.set(granted));
    WaitBudgetGuard {
        previous,
        _not_send: std::marker::PhantomData,
    }
}

/// The deadline in force on this thread, if any. It has passed once a
/// [`busy_scope`] gave up: its work runs again, so waiting more is no use.
pub fn wait_deadline() -> Option<Instant> {
    if gave_up_busy() {
        return Some(Instant::now());
    }
    DEADLINE.with(Cell::get)
}

/// Restores the enclosing scope when dropped.
#[must_use = "the scope lasts only while the guard is alive"]
pub struct BusyScope {
    enclosing: Option<bool>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for BusyScope {
    fn drop(&mut self) {
        GAVE_UP.with(|cell| cell.set(self.enclosing));
    }
}

/// Start watching this thread for a step that gives up on a busy database.
/// Every SQLite error is seen when it becomes a Cassy error, so a step cannot
/// hide one from [`gave_up_busy`] by ignoring or rewording it afterwards.
pub fn busy_scope() -> BusyScope {
    BusyScope {
        enclosing: GAVE_UP.with(|cell| cell.replace(Some(false))),
        _not_send: std::marker::PhantomData,
    }
}

/// Whether a step gave up on a busy database in the current [`busy_scope`].
pub fn gave_up_busy() -> bool {
    GAVE_UP.with(Cell::get) == Some(true)
}

pub(crate) fn note_gave_up() {
    GAVE_UP.with(|cell| cell.set(cell.get().map(|_| true)));
}

/// Called where a SQLite error becomes a Cassy error.
pub fn note_sqlite_error(error: &rusqlite::Error) {
    if crate::shared_db::is_busy_error(error) {
        note_gave_up();
    }
}

/// Run one attempt of a store call that its caller repeats while `retries`
/// accepts the error, so that only the last attempt counts as giving up. An
/// attempt that succeeds after it dropped a busy error still counts.
pub(crate) fn busy_attempt<T>(
    attempt: impl FnOnce() -> crate::Result<T>,
    retries: impl FnOnce(&StoreError) -> bool,
) -> crate::Result<T> {
    if GAVE_UP.with(Cell::get) != Some(false) {
        return attempt();
    }
    let scope = busy_scope();
    let result = attempt();
    let gave_up = gave_up_busy();
    drop(scope);
    if gave_up && !result.as_ref().is_err_and(retries) {
        note_gave_up();
    }
    result
}

/// How long this thread may still wait: `None` when unbounded.
pub fn remaining_wait() -> Option<Duration> {
    wait_deadline().map(|deadline| deadline.saturating_duration_since(Instant::now()))
}

/// True when this thread has a deadline and it has passed.
pub fn wait_budget_exhausted() -> bool {
    remaining_wait().is_some_and(|left| left.is_zero())
}

/// Clamp a planned sleep to the remaining budget. `None` means the budget is
/// spent and the caller must give up instead of sleeping.
pub fn clamp_wait(planned: Duration) -> Option<Duration> {
    match remaining_wait() {
        None => Some(planned),
        Some(left) if left.is_zero() => None,
        Some(left) => Some(planned.min(left)),
    }
}

/// Sleep between polls, waking on time when this thread has a deadline.
///
/// macOS may delay an ordinary sleep to group timer wakeups. In a throttled
/// process a 5 ms sleep woke 24 ms late at the median and 40 ms at p99, so a
/// 50 ms budget ran past 90 ms (cas-3eba372f). `NOTE_CRITICAL` opts one timer
/// out of that. Unbounded waits keep the ordinary, cheaper sleep.
pub(crate) fn sleep_on_time(duration: Duration) {
    #[cfg(target_os = "macos")]
    if wait_deadline().is_some() && critical_sleep(duration) {
        return;
    }
    std::thread::sleep(duration);
}

/// False when the kernel refused the timer and nothing was slept.
#[cfg(target_os = "macos")]
fn critical_sleep(duration: Duration) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: `kqueue` takes no arguments; a non-negative result is a new
    // descriptor that nothing else owns.
    let queue = unsafe {
        let fd = libc::kqueue();
        if fd < 0 {
            return false;
        }
        OwnedFd::from_raw_fd(fd)
    };
    let timer = libc::kevent {
        ident: 1,
        filter: libc::EVFILT_TIMER,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_NSECONDS | libc::NOTE_CRITICAL,
        data: isize::try_from(duration.as_nanos()).unwrap_or(isize::MAX),
        udata: std::ptr::null_mut(),
    };
    let mut fired = timer;
    // SAFETY: both pointers name one live `kevent`, matching the counts, and a
    // null timeout waits for the timer.
    if unsafe { libc::kevent(queue.as_raw_fd(), &timer, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        return false;
    }
    loop {
        let count = unsafe {
            libc::kevent(queue.as_raw_fd(), std::ptr::null(), 0, &mut fired, 1, std::ptr::null())
        };
        if count >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return count > 0;
        }
    }
}

/// A `SQLITE_BUSY` error that names the spent budget, so callers that already
/// treat busy as "retry later" do so here too.
pub fn budget_exhausted_error(what: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        ffi::Error::new(ffi::SQLITE_BUSY),
        Some(format!(
            "{what}: this thread's store wait budget is spent; retry on a later pass"
        )),
    )
}

/// [`budget_exhausted_error`] as a store error.
pub fn budget_exhausted_store_error(what: &str) -> StoreError {
    budget_exhausted_error(what).into()
}

/// Restores the previous forbid depth when dropped.
#[must_use = "the forbidden region lasts only while the guard is alive"]
pub struct ForbidStoreGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for ForbidStoreGuard {
    fn drop(&mut self) {
        FORBID_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Mark a region that must not touch the store. Accesses inside it are
/// counted and logged but still run, so production never fails on them.
pub fn forbid_store_access() -> ForbidStoreGuard {
    FORBID_DEPTH.with(|depth| depth.set(depth.get() + 1));
    ForbidStoreGuard {
        _not_send: std::marker::PhantomData,
    }
}

/// Restores the forbid depth that [`permit_store_access`] cleared.
#[must_use = "the permitted region lasts only while the guard is alive"]
pub struct PermitStoreGuard {
    previous_depth: u32,
    _report: crate::lane_guard::ModeGuard,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for PermitStoreGuard {
    fn drop(&mut self) {
        FORBID_DEPTH.with(|depth| depth.set(self.previous_depth));
    }
}

/// Lift [`forbid_store_access`] for a named exception inside a store-free
/// region, such as an operator command that arrives on the input path but is
/// not keystroke forwarding. The wait budget still applies. On an enforced
/// daemon lane the exception is reported, not enforced (factory loop v2 C6).
pub fn permit_store_access() -> PermitStoreGuard {
    let previous_depth = FORBID_DEPTH.with(|depth| depth.replace(0));
    PermitStoreGuard {
        previous_depth,
        _report: crate::lane_guard::report_here(),
        _not_send: std::marker::PhantomData,
    }
}

/// True inside a [`forbid_store_access`] region on this thread.
pub fn store_access_forbidden() -> bool {
    FORBID_DEPTH.with(Cell::get) > 0
}

/// Record a store access. Inside a forbidden region it counts as a violation.
/// On a daemon lane it is also reported to [`crate::lane_guard`].
#[track_caller]
pub fn note_store_access(what: &'static str) {
    crate::lane_guard::note_blocking_call(crate::lane_guard::BlockingKind::Store, what);
    if store_access_forbidden() {
        VIOLATIONS.with(|count| count.set(count.get() + 1));
        LAST_VIOLATION.with(|last| last.set(Some(what)));
        tracing::warn!(
            access = what,
            "store access inside a store-free region (GH #1165): the input/draw path must not \
             touch the store"
        );
    }
}

/// Number of forbidden-region store accesses on this thread so far.
pub fn store_access_violations() -> u64 {
    VIOLATIONS.with(Cell::get)
}

/// The most recent forbidden-region access on this thread.
pub fn last_store_access_violation() -> Option<&'static str> {
    LAST_VIOLATION.with(Cell::get)
}

/// Lock an in-process mutex, honouring this thread's wait budget.
///
/// Without a budget this is a plain blocking `lock` (a poisoned mutex is
/// recovered). With one, it polls `try_lock` until the deadline and then
/// returns `None`, so a UI thread never waits on another thread that holds
/// the mutex across its own store wait.
pub fn lock_mutex_within_budget<'a, T>(
    mutex: &'a std::sync::Mutex<T>,
    what: &'static str,
) -> Option<std::sync::MutexGuard<'a, T>> {
    note_store_access(what);
    if wait_deadline().is_none() {
        return Some(
            mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
    }
    let mut pause = Duration::from_micros(200);
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                return Some(poisoned.into_inner());
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        let sleep = clamp_wait(pause)?;
        sleep_on_time(sleep);
        pause = (pause * 2).min(Duration::from_millis(5));
    }
}

/// Take an exclusive `flock` on `file`, honouring this thread's wait budget.
///
/// Without a budget this is a plain blocking `lock_exclusive`. With one, it
/// polls `try_lock_exclusive` until the deadline and then returns
/// `WouldBlock`, so a UI thread never queues behind another process's lock.
pub fn lock_file_exclusive_within_budget(file: &File, what: &'static str) -> std::io::Result<()> {
    use fs2::FileExt;

    note_store_access(what);
    if wait_deadline().is_none() {
        return file.lock_exclusive();
    }
    let mut pause = Duration::from_millis(1);
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {}
            Err(error) => return Err(error),
        }
        let Some(sleep) = clamp_wait(pause) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!("{what} is held by another process; this thread's wait budget is spent"),
            ));
        };
        sleep_on_time(sleep);
        pause = (pause * 2).min(Duration::from_millis(10));
    }
}

/// SQLite busy handler for every pooled connection.
///
/// Matches SQLite's own `busy_timeout` schedule up to
/// [`crate::SQLITE_BUSY_TIMEOUT`], and also stops at this thread's deadline.
/// `count` is the number of earlier calls for the same lock attempt.
pub(crate) fn busy_handler(count: i32) -> bool {
    const DELAYS_MS: [u64; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];
    let count = usize::try_from(count).unwrap_or(0);
    let delay = DELAYS_MS[count.min(DELAYS_MS.len() - 1)];
    let waited: u64 = if count < DELAYS_MS.len() {
        DELAYS_MS[..count].iter().sum()
    } else {
        DELAYS_MS.iter().sum::<u64>() + (count - DELAYS_MS.len()) as u64 * 100
    };
    let timeout_ms = crate::SQLITE_BUSY_TIMEOUT.as_millis() as u64;
    if waited >= timeout_ms {
        if let Some(notice) = LONG_WAIT.with(Cell::take) {
            notice();
        }
        return false;
    }
    let planned = Duration::from_millis(delay.min(timeout_ms - waited));
    match clamp_wait(planned) {
        Some(sleep) => {
            sleep_on_time(sleep);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_nest_and_restore() {
        assert!(wait_deadline().is_none());
        let outer_deadline = Instant::now() + Duration::from_secs(10);
        let outer = bound_waits_until(outer_deadline);
        assert_eq!(wait_deadline(), Some(outer_deadline));
        {
            let _inner = bound_waits_until(outer_deadline + Duration::from_secs(5));
            assert_eq!(wait_deadline(), Some(outer_deadline), "inner never extends");
        }
        assert_eq!(wait_deadline(), Some(outer_deadline));
        drop(outer);
        assert!(wait_deadline().is_none());
    }

    #[test]
    fn a_grant_replaces_a_spent_pass_budget_and_restores_it_cas_00d5() {
        let spent = Instant::now();
        let _pass = bound_waits_until(spent);
        assert!(wait_budget_exhausted());
        {
            let _grant = grant_waits_for(Duration::from_secs(2));
            assert!(!wait_budget_exhausted(), "the granted action may wait");
            assert!(remaining_wait().unwrap() <= Duration::from_secs(2));
        }
        assert_eq!(wait_deadline(), Some(spent), "the pass deadline returns");
    }

    #[test]
    fn a_grant_never_bounds_an_unbounded_thread_cas_00d5() {
        let _grant = grant_waits_for(Duration::from_millis(1));
        assert!(wait_deadline().is_none());
    }

    #[test]
    fn spent_budget_refuses_to_sleep() {
        let _guard = bound_waits_until(Instant::now());
        assert!(wait_budget_exhausted());
        assert_eq!(clamp_wait(Duration::from_millis(5)), None);
        assert!(!busy_handler(0));
    }

    #[test]
    fn a_busy_scope_remembers_a_wait_that_was_given_up_cas_0b93() {
        use std::cell::Cell;
        let busy = || {
            let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
            StoreError::from(rusqlite::Error::SqliteFailure(code, None))
        };
        let attempts = Cell::new(0);
        let busy_for = |failures: u32| {
            attempts.set(0);
            crate::shared_db::with_write_retry(|| {
                attempts.set(attempts.get() + 1);
                if attempts.get() <= failures { Err(busy()) } else { Ok(()) }
            })
        };
        drop(busy());
        assert!(!gave_up_busy(), "nothing is remembered outside a scope");
        let _pass = busy_scope();
        assert!(!gave_up_busy(), "nor from before it");
        busy_for(2).unwrap();
        assert!(!gave_up_busy(), "a retry that succeeded gave up nothing");
        assert!(!wait_budget_exhausted());
        {
            let _nested = busy_scope();
            // The caller keeps only the text, or nothing at all.
            drop(busy().to_string());
            assert!(gave_up_busy());
            busy_for(u32::MAX).unwrap_err();
            assert_eq!(attempts.get(), 2, "the pass runs again, so it waits no more");
        }
        assert!(!gave_up_busy(), "a nested scope keeps its own answer");
        assert!(!wait_budget_exhausted());
        crate::shared_db::with_write_retry(|| {
            drop(busy());
            Ok(())
        })
        .unwrap();
        assert!(gave_up_busy(), "a step inside a successful write gave up");
    }

    /// The write lock's own wait ends in an error that is not a SQLite error.
    #[test]
    fn a_busy_scope_sees_a_write_lock_that_was_never_free_cas_0b93() {
        let temp = tempfile::TempDir::new().unwrap();
        let db = temp.path().join("busy.db");
        let holder = rusqlite::Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let shared = std::sync::Mutex::new(rusqlite::Connection::open(&db).unwrap());
        let wait = Duration::from_millis(1);
        let _pass = busy_scope();
        let error = crate::shared_db::begin_immediate_pooled_bounded(&shared, wait, wait).err();
        assert!(matches!(error, Some(StoreError::Other(_))), "{error:?}");
        assert!(gave_up_busy());
    }

    #[test]
    fn unbounded_busy_handler_gives_up_at_the_busy_timeout() {
        assert!(!busy_handler(i32::MAX));
    }

    #[test]
    fn forbidden_region_counts_accesses() {
        let before = store_access_violations();
        note_store_access("outside");
        assert_eq!(store_access_violations(), before);
        {
            let _forbid = forbid_store_access();
            note_store_access("inside");
        }
        assert_eq!(store_access_violations(), before + 1);
        assert_eq!(last_store_access_violation(), Some("inside"));
    }

    #[test]
    fn permitted_exception_is_not_a_violation() {
        let before = store_access_violations();
        let _forbid = forbid_store_access();
        {
            let _permit = permit_store_access();
            note_store_access("operator command");
        }
        assert_eq!(store_access_violations(), before);
        assert!(store_access_forbidden(), "the forbid scope resumes");
    }

    #[test]
    fn mutex_lock_gives_up_at_the_deadline() {
        let mutex = std::sync::Arc::new(std::sync::Mutex::new(0));
        let held = std::sync::Arc::clone(&mutex);
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        locked.recv().unwrap();
        {
            let _budget = bound_waits_for(Duration::from_millis(30));
            assert!(lock_mutex_within_budget(&mutex, "test mutex").is_none());
        }
        release.send(()).unwrap();
        holder.join().unwrap();
        let _budget = bound_waits_for(Duration::from_millis(30));
        assert!(lock_mutex_within_budget(&mutex, "test mutex").is_some());
    }

    #[test]
    fn file_lock_gives_up_at_the_deadline() {
        use fs2::FileExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.lock");
        let holder = File::create(&path).unwrap();
        holder.lock_exclusive().unwrap();
        let contender = File::open(&path).unwrap();
        let error = {
            let _guard = bound_waits_for(Duration::from_millis(30));
            lock_file_exclusive_within_budget(&contender, "test.lock").unwrap_err()
        };
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        holder.unlock().unwrap();
        let _guard = bound_waits_for(Duration::from_millis(30));
        lock_file_exclusive_within_budget(&contender, "test.lock").unwrap();
    }
}
