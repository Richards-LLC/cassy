//! Store work the factory daemon loop hands off its own thread (GH #1165).
//!
//! The daemon loop forwards keystrokes and renders the TUI. A store call on
//! it could queue behind another process's `task-sync-intents.lock` flock or
//! SQLite write lock for minutes. Three pieces keep the loop moving:
//!
//! - [`StoreWorker`]: one ordered background thread for store writes whose
//!   result the loop does not need on the spot (CI watch results, attention
//!   relays, the lifecycle outbox drain). Jobs run in submission order and
//!   wait out contention there, never on the loop.
//! - [`PASS_STORE_WAIT_BUDGET`]: the loop sets a per-pass deadline with
//!   [`cas_store::wait_budget`]. Store calls that stay on the loop fail fast
//!   past it and are retried on a later pass; panels show the last snapshot.
//! - [`spawn_task_sync_reconcile`]: the pending task-sync repair that every
//!   uncached `open_task_store` used to run, on a background schedule.
//!
//! Factory loop v2 (spec-4c5b §4) generalises this into the job framework in
//! [`super::jobs`]: lanes for reads (own connection), writes, local blocking
//! work and external calls, a completion queue, single-flight keys,
//! generations and bounded queues that never drop critical writes. Its write
//! lane runs on this [`StoreWorker`], so the daemon keeps one writer. New
//! off-loop work should use that API; children C2 and C3 move callers onto it
//! (cas-1240 adds the API only).

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Most time one loop pass may spend waiting on store contention: SQLite
/// busy waits, retries, the in-process connection mutex and the intents
/// flock, all together. Past it, waits fail fast.
pub(crate) const PASS_STORE_WAIT_BUDGET: Duration = Duration::from_millis(50);

/// Store-wait budget one worker shutdown gets on the loop thread, in place of
/// whatever is left of the pass budget (cas-00d5). A shutdown is a rare,
/// deliberate action: retiring the identity and deciding whether the worktree
/// is reclaimable must not fail just because earlier work in the same pass
/// spent [`PASS_STORE_WAIT_BUDGET`]. Bounded so contention still cannot
/// freeze the terminal for long (GH #1165).
pub(crate) const SHUTDOWN_STORE_WAIT_BUDGET: Duration = Duration::from_secs(2);

/// Store-wait budget one Commander `SendMessage` enqueue gets on the loop
/// thread, in place of whatever is left of the pass budget (cas-cd73). An
/// operator's send is a rare, deliberate human action; refusing it because
/// earlier work in the pass spent [`PASS_STORE_WAIT_BUDGET`] showed "Not sent"
/// on the phone during ordinary SQLite contention. Bounded like a shutdown, so
/// sustained contention stalls the loop for at most this long per send and
/// then fails back to the sender.
pub(crate) const COMMANDER_SEND_STORE_WAIT_BUDGET: Duration = Duration::from_secs(2);

/// How often the background thread runs the pending task-sync repair.
pub(crate) const TASK_SYNC_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

type Job = Box<dyn FnOnce() + Send + 'static>;

/// A job that holds the store worker longer than this is logged with its
/// label (cas-7678): every later job, write-lane jobs included, waits behind
/// it, and the watchdog names only the waiter.
const SLOW_JOB: Duration = Duration::from_secs(1);

/// One ordered background thread for daemon store writes. Jobs queued with
/// [`StoreWorker::execute_first`] run before the rest, in their own order.
pub(crate) struct StoreWorker {
    /// `None` jobs only wake the thread to run `first`.
    sender: Option<Sender<(Option<&'static str>, &'static str, Option<Job>)>>,
    first: Arc<Mutex<VecDeque<(&'static str, Job)>>>,
    pending: Arc<AtomicUsize>,
    in_flight: Arc<Mutex<HashSet<&'static str>>>,
    handle: Option<JoinHandle<()>>,
}

impl StoreWorker {
    pub(crate) fn start() -> Self {
        let (sender, receiver) = channel::<(Option<&'static str>, &'static str, Option<Job>)>();
        let first = Arc::new(Mutex::new(VecDeque::<(&'static str, Job)>::new()));
        let pending = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(Mutex::new(HashSet::new()));
        let thread_first = Arc::clone(&first);
        let thread_pending = Arc::clone(&pending);
        let thread_in_flight = Arc::clone(&in_flight);
        // Log to the starter's dispatcher, which is the global one in the daemon.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let handle = std::thread::Builder::new()
            .name("factory-store-worker".into())
            .spawn(move || tracing::dispatcher::with_default(&dispatch, || {
                let run = |key: Option<&'static str>, label: &'static str, job: Job| {
                    let _ = cas_store::shared_db::take_immediate_acquire_wait();
                    let started = Instant::now();
                    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    {
                        tracing::error!(?key, ?panic, "factory store job panicked");
                    }
                    let elapsed = started.elapsed();
                    let acquire_wait = cas_store::shared_db::take_immediate_acquire_wait();
                    if elapsed >= SLOW_JOB {
                        // cas-1da2: a hold that is mostly `BEGIN IMMEDIATE`
                        // waiting on a foreign write lock reads differently
                        // from one that is job work.
                        tracing::warn!(
                            target: "cas::loop_watchdog",
                            label,
                            elapsed_ms = elapsed.as_millis() as u64,
                            acquire_wait_ms = acquire_wait.as_millis() as u64,
                            work_ms = elapsed.saturating_sub(acquire_wait).as_millis() as u64,
                            queued = thread_pending.load(Ordering::Acquire).saturating_sub(1),
                            "factory store job held the store writer"
                        );
                    }
                    if let Some(key) = key {
                        thread_in_flight
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .remove(key);
                    }
                    thread_pending.fetch_sub(1, Ordering::AcqRel);
                };
                for (key, label, job) in receiver {
                    loop {
                        let next = thread_first
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .pop_front();
                        let Some((label, next)) = next else { break };
                        run(None, label, next);
                    }
                    let Some(job) = job else { continue };
                    run(key, label, job);
                }
            }));
        let (sender, handle) = match handle {
            Ok(handle) => (Some(sender), Some(handle)),
            Err(error) => {
                tracing::error!(%error, "could not start the factory store worker");
                (None, None)
            }
        };
        Self {
            sender,
            first,
            pending,
            in_flight,
            handle,
        }
    }

    /// Queue `job`. Returns false when the worker is gone. The job never runs
    /// on the caller's thread.
    pub(crate) fn submit(&self, label: &'static str, job: impl FnOnce() + Send + 'static) -> bool {
        self.send(None, label, Box::new(job))
    }

    /// Queue `job` ahead of every job not queued this way (cas-9594c).
    pub(crate) fn execute_first(&self, label: &'static str, job: Job) -> bool {
        let Some(sender) = self.sender.as_ref() else {
            tracing::warn!(label, "factory store worker unavailable; job dropped");
            return false;
        };
        self.pending.fetch_add(1, Ordering::AcqRel);
        let mut first = self.first.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        first.push_back((label, job));
        if sender.send((None, label, None)).is_err() {
            first.pop_back();
            self.pending.fetch_sub(1, Ordering::AcqRel);
            tracing::warn!(label, "factory store worker stopped; job dropped");
            return false;
        }
        true
    }

    /// Queue `job` unless a job with the same key is queued or running, so a
    /// periodic job never piles up behind a slow store.
    pub(crate) fn submit_unique(
        &self,
        key: &'static str,
        job: impl FnOnce() + Send + 'static,
    ) -> bool {
        if !self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key)
        {
            return false;
        }
        let queued = self.send(Some(key), key, Box::new(job));
        if !queued {
            self.in_flight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(key);
        }
        queued
    }

    fn send(&self, key: Option<&'static str>, label: &'static str, job: Job) -> bool {
        let Some(sender) = self.sender.as_ref() else {
            tracing::warn!(label, "factory store worker unavailable; job dropped");
            return false;
        };
        self.pending.fetch_add(1, Ordering::AcqRel);
        if sender.send((key, label, Some(job))).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            tracing::warn!(label, "factory store worker stopped; job dropped");
            return false;
        }
        true
    }

    /// Jobs queued or running.
    pub(crate) fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// Wait up to `timeout` for queued jobs to finish, still accepting new
    /// ones. Returns true when the queue emptied.
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        while self.pending() > 0 && started.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.pending() == 0
    }

    /// Stop accepting jobs and wait up to `timeout` for queued ones to finish.
    /// Used at shutdown, after the loop has stopped.
    pub(crate) fn drain(mut self, timeout: Duration) {
        drop(self.sender.take());
        let started = Instant::now();
        while self.pending() > 0 && started.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.pending() == 0
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        } else if self.pending() > 0 {
            tracing::warn!(
                pending = self.pending(),
                "factory store worker still busy at shutdown; leaving it to finish"
            );
        }
    }
}

/// Write-lane jobs of the factory loop v2 job framework run here, so the
/// daemon keeps one writer (cas-1240, review round 1 item 3).
impl super::jobs::WriteExecutor for StoreWorker {
    fn execute(&self, label: &'static str, job: Box<dyn FnOnce() + Send + 'static>) -> bool {
        self.submit(label, job)
    }

    fn execute_first(&self, label: &'static str, job: Box<dyn FnOnce() + Send + 'static>) -> bool {
        StoreWorker::execute_first(self, label, job)
    }
}

/// The daemon's store worker. One per process: the factory daemon runs one
/// loop per process, and its methods reach the worker without a struct field.
pub(crate) fn global() -> &'static StoreWorker {
    static WORKER: std::sync::OnceLock<StoreWorker> = std::sync::OnceLock::new();
    WORKER.get_or_init(StoreWorker::start)
}

/// How often a deferred write retries on the store worker before giving up.
const DEFERRED_WRITE_ATTEMPTS: u32 = 6;

/// What [`persist_or_defer`] did with a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Persisted {
    /// The write landed on the caller's thread.
    Now,
    /// The write hit the caller's wait budget (or failed) and was queued on
    /// the store worker, which retries it without a budget.
    Deferred,
    /// The write failed and the store worker could not take it.
    Dropped,
}

/// Run a store write that must not be lost. It is tried once on the caller's
/// thread, under any wait budget in force there. If it fails (a budget-spent
/// busy error, or any other error), the same write is queued on the store
/// worker and retried there without a budget. A write that follows an
/// irreversible action, such as a PTY injection, is therefore recorded later
/// rather than dropped (GH #1165).
///
/// `write` must be idempotent: it may run again after a partial failure.
pub(crate) fn persist_or_defer<E: std::fmt::Display>(
    label: &'static str,
    write: impl Fn() -> Result<(), E> + Send + 'static,
) -> Persisted {
    persist_or_defer_on(global(), label, write)
}

pub(crate) fn persist_or_defer_on<E: std::fmt::Display>(
    worker: &StoreWorker,
    label: &'static str,
    write: impl Fn() -> Result<(), E> + Send + 'static,
) -> Persisted {
    match write() {
        Ok(()) => Persisted::Now,
        Err(error) => defer_on(worker, label, &error.to_string(), write),
    }
}

/// Run a store write on the store worker from the start, never on the
/// caller's thread (factory loop v2 C4a): for writes the loop must not make.
/// Retried there like a deferred write; see [`persist_or_defer`].
pub(crate) fn submit_write<E: std::fmt::Display>(
    label: &'static str,
    write: impl Fn() -> Result<(), E> + Send + 'static,
) -> Persisted {
    defer_on(global(), label, "queued off the daemon loop", write)
}

/// Queue a write that already failed on the caller's thread, so the store
/// worker retries it without a budget. See [`persist_or_defer`].
pub(crate) fn defer<E: std::fmt::Display>(
    label: &'static str,
    first_error: &str,
    write: impl Fn() -> Result<(), E> + Send + 'static,
) -> Persisted {
    defer_on(global(), label, first_error, write)
}

fn defer_on<E: std::fmt::Display>(
    worker: &StoreWorker,
    label: &'static str,
    first_error: &str,
    write: impl Fn() -> Result<(), E> + Send + 'static,
) -> Persisted {
    tracing::debug!(label, error = %first_error, "store write deferred to the store worker");
    let queued = worker.submit(label, move || {
        let mut pause = Duration::from_millis(100);
        for attempt in 1..=DEFERRED_WRITE_ATTEMPTS {
            match write() {
                Ok(()) => return,
                Err(error) if attempt == DEFERRED_WRITE_ATTEMPTS => {
                    tracing::error!(label, attempt, %error, "deferred store write failed");
                }
                Err(error) => {
                    tracing::warn!(label, attempt, %error, "deferred store write failed; retrying");
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_secs(5));
                }
            }
        }
    });
    if queued {
        Persisted::Deferred
    } else {
        tracing::error!(label, error = %first_error, "store write failed and could not be deferred");
        Persisted::Dropped
    }
}

/// Run the pending task-sync repair every [`TASK_SYNC_RECONCILE_INTERVAL`]
/// on its own thread until `shutdown` is set. The daemon's cached task store
/// no longer runs it on open.
pub(crate) fn spawn_task_sync_reconcile(
    cas_dir: PathBuf,
    shutdown: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("factory-task-sync-reconcile".into())
        .spawn(move || {
            let mut next = Instant::now();
            while !shutdown.load(Ordering::Relaxed) {
                if Instant::now() >= next {
                    if let Err(error) = crate::store::reconcile_task_sync(&cas_dir) {
                        tracing::debug!(%error, "background task-sync reconcile failed; retrying");
                    }
                    next = Instant::now() + TASK_SYNC_RECONCILE_INTERVAL;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        })
        .map_err(|error| tracing::warn!(%error, "could not start task-sync reconcile thread"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_in_order_off_the_caller_thread() {
        let worker = StoreWorker::start();
        let caller = std::thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for n in 0..5 {
            let seen = Arc::clone(&seen);
            assert!(worker.submit("order", move || {
                assert_ne!(std::thread::current().id(), caller);
                seen.lock().unwrap().push(n);
            }));
        }
        worker.drain(Duration::from_secs(5));
        assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2, 3, 4]);
    }

    /// Condition for GH #1165: a write past the budget is never dropped. A
    /// real prompt-queue delivery ack and a `supervisor_injected` event row
    /// hit a held SQLite write lock under a spent budget, are deferred, and
    /// land once the lock is released.
    #[test]
    fn writes_past_the_budget_are_deferred_and_land_after_the_lock_clears() {
        use cas_store::{EventStore, PromptQueueStore};
        let dir = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let row = queue.enqueue("supervisor", "worker-a", "hello").unwrap();
        let events = crate::store::open_event_store(&cas_dir).unwrap();
        let before_events = events.list_recent(100).unwrap().len();

        assert_eq!(
            queue.message_status(row).unwrap(),
            Some(cas_store::MessageStatus::Pending)
        );
        let blocker = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let worker = StoreWorker::start();
        let started = Instant::now();
        let (ack, event) = {
            let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
            let ack_dir = cas_dir.clone();
            let ack = persist_or_defer_on(&worker, "delivery ack", move || {
                crate::store::open_prompt_queue_store(&ack_dir)
                    .map_err(|error| error.to_string())?
                    .mark_transport_delivered(row)
                    .map_err(|error| error.to_string())
            });
            let event_dir = cas_dir.clone();
            let event = persist_or_defer_on(&worker, "record injection", move || {
                let event = cas_types::Event::new(
                    cas_types::EventType::SupervisorInjected,
                    cas_types::EventEntityType::Agent,
                    "worker-a",
                    "Injected queued prompt".to_string(),
                );
                crate::store::open_event_store(&event_dir)
                    .map_err(|error| error.to_string())?
                    .record(&event)
                    .map(drop)
                    .map_err(|error| error.to_string())
            });
            (ack, event)
        };
        assert_eq!(ack, Persisted::Deferred);
        assert_eq!(event, Persisted::Deferred);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the caller returned at once: {:?}",
            started.elapsed()
        );
        // Still pending while the foreign writer holds the lock.
        std::thread::sleep(Duration::from_millis(50));
        assert!(worker.pending() > 0);

        blocker.execute_batch("ROLLBACK").unwrap();
        assert!(worker.wait_idle(Duration::from_secs(30)));
        assert_eq!(
            queue.message_status(row).unwrap(),
            Some(cas_store::MessageStatus::Delivered),
            "the deferred ack landed"
        );
        assert_eq!(events.list_recent(100).unwrap().len(), before_events + 1);
        worker.drain(Duration::from_secs(5));
    }

    /// cas-7678: gabber write jobs waited minutes for the store writer, and
    /// the trace named only the waiter. A job that holds the writer past 1 s
    /// is logged with its label; a quick one is not.
    #[test]
    fn a_job_that_holds_the_writer_past_a_second_logs_its_label() {
        use std::io::{Read, Seek};
        let mut log = tempfile::tempfile().unwrap();
        let capture = log.try_clone().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || capture.try_clone().unwrap())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let worker = StoreWorker::start();
        drop(guard);
        assert!(worker.submit("slow store job", || {
            std::thread::sleep(Duration::from_millis(1100))
        }));
        assert!(worker.submit("quick store job", || {}));
        worker.drain(Duration::from_secs(10));

        let mut text = String::new();
        log.rewind().unwrap();
        log.read_to_string(&mut text).unwrap();
        assert!(text.contains(r#"label="slow store job""#), "{text}");
        assert!(text.contains("elapsed_ms="), "{text}");
        assert!(!text.contains(r#"label="quick store job""#), "{text}");
    }

    /// cas-1da2: a hold spent waiting for a foreign `BEGIN IMMEDIATE` lock is
    /// logged as acquire wait, apart from the job's own work.
    #[test]
    fn a_hold_spent_waiting_for_the_write_lock_logs_the_acquire_wait() {
        use std::io::{Read, Seek};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lock.db");
        let blocker = rusqlite::Connection::open(&db).unwrap();
        blocker.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE").unwrap();
        // The hold starts when the writer job is about to ask for the lock, so
        // logger and worker setup cannot eat the margin before the asserted wait.
        let (about_to_acquire, acquire_signal) = channel::<()>();
        let release = std::thread::spawn(move || {
            let _ = acquire_signal.recv();
            std::thread::sleep(Duration::from_millis(1100));
            blocker.execute_batch("ROLLBACK").unwrap();
        });
        let mut log = tempfile::tempfile().unwrap();
        let capture = log.try_clone().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || capture.try_clone().unwrap())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let worker = StoreWorker::start();
        drop(guard);
        assert!(worker.submit("locked store job", move || {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.busy_timeout(Duration::from_secs(10)).unwrap();
            about_to_acquire.send(()).unwrap();
            cas_store::shared_db::ImmediateTx::new(&conn).unwrap();
        }));
        worker.drain(Duration::from_secs(10));
        release.join().unwrap();

        let mut text = String::new();
        log.rewind().unwrap();
        log.read_to_string(&mut text).unwrap();
        let field = |name: &str| -> u64 {
            let tail = text.split(&format!("{name}=")).nth(1).unwrap_or_else(|| panic!("{name}: {text}"));
            tail.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
        };
        assert!(field("acquire_wait_ms") >= 1000, "{text}");
        assert!(field("work_ms") < 1000, "{text}");
    }

    #[test]
    fn unique_jobs_do_not_pile_up() {
        let worker = StoreWorker::start();
        let (release, gate) = channel::<()>();
        assert!(worker.submit_unique("drain", move || {
            let _ = gate.recv_timeout(Duration::from_secs(5));
        }));
        assert!(
            !worker.submit_unique("drain", || {}),
            "a second drain is refused while the first is queued or running"
        );
        release.send(()).unwrap();
        let started = Instant::now();
        while worker.pending() > 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(worker.submit_unique("drain", || {}));
        worker.drain(Duration::from_secs(5));
    }
}
