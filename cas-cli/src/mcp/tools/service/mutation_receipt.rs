//! A commit observed by this request, never inferred from another call's row.
use std::future::Future;
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub(crate) struct Commit {
    pub description: String,
    pub notification_id: Option<i64>,
}

pub(crate) struct SpawnAdmission {
    pub request_id: i64,
    pub connector_notice: String,
}

pub(crate) struct Receipt {
    tool: String,
    action: String,
    task_id: Option<String>,
    pub commit: OnceLock<Commit>,
    pub(super) merge_response: OnceLock<super::merge_response::MutationResponseReceipt>,
    pub(super) merge_unconfirmed: std::sync::atomic::AtomicBool,
    pub spawn: OnceLock<SpawnAdmission>,
    /// cas-b1dd: when the request's own terminal mutation committed (a
    /// task's Closed write, a note append). An intermediate write (a gate
    /// note, a parked anchor) sets `commit` but never this, so an early
    /// answer can only ever describe the mutation the caller asked for.
    pub terminal: OnceLock<std::time::Instant>,
    pub close_gate_deadline: OnceLock<crate::bounded_process::Deadline>,
    pub close_gate_timeout: OnceLock<&'static str>,
    pub outcome: OnceLock<String>,
    /// Each failed park gate's bounded remedy, used if this close answers late.
    pub park_refusal_summary: OnceLock<String>,
    /// cas-3937 review: the outcome of the work after a merge's commit (its
    /// task close), for the note recorded once that work finishes.
    pub followup: std::sync::Mutex<Option<String>>,
    phases: std::sync::Mutex<Vec<(&'static str, std::time::Instant, Option<std::time::Duration>)>>,
}

tokio::task_local! { static CURRENT: Arc<Receipt>; }

impl Receipt {
    pub fn new(tool: &str, action: &str, task_id: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            tool: tool.into(),
            action: action.into(),
            task_id: task_id.map(str::to_string),
            commit: OnceLock::new(),
            merge_response: OnceLock::new(),
            merge_unconfirmed: std::sync::atomic::AtomicBool::new(false),
            spawn: OnceLock::new(),
            terminal: OnceLock::new(),
            close_gate_deadline: OnceLock::new(),
            close_gate_timeout: OnceLock::new(),
            outcome: OnceLock::new(),
            park_refusal_summary: OnceLock::new(),
            followup: std::sync::Mutex::new(None),
            phases: std::sync::Mutex::new(Vec::new()),
        })
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }
}

pub(crate) fn current() -> Option<Arc<Receipt>> {
    CURRENT.try_with(Arc::clone).ok()
}

pub(crate) async fn scope<F: Future>(receipt: Arc<Receipt>, future: F) -> F::Output {
    CURRENT.scope(receipt, future).await
}

/// cas-3b81 (GH #1142): run a handler whose body is synchronous Git and
/// SQLite work on the blocking pool, keeping this request's receipt in scope.
///
/// `task close` never yields on its ordinary path: run inline, it pinned a
/// runtime worker for its whole run (hundreds of Git spawns). Parallel closes
/// then queued behind each other and behind every other tool call while the
/// 55s budget ran, and the deadline could not cancel them anyway. On the
/// blocking pool, closes run side by side and the runtime stays free to answer
/// other calls and fire deadlines on time.
///
/// Task-locals do not follow `spawn_blocking`, so every request-scoped one
/// is carried over explicitly: the mutation receipt, and the caller's
/// recovery-guidance context, without which a close's guidance named the
/// process's own harness instead of the caller's (cas-0081d).
pub(crate) async fn run_on_blocking_pool<F, T>(future: F) -> Result<T, tokio::task::JoinError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    // cas-5dc9e: every wrapper below and Tokio's block_on move their future
    // by value, and each debug frame keeps its own copy. Unboxed, those
    // copies took 1.2 MB of the blocking thread's 2 MiB before a close
    // body began. Boxed, each layer moves a pointer.
    let future = Box::pin(future);
    let receipt = current();
    let caller = crate::mcp::tools::core::guidance::current_caller_context();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        crate::async_runtime::stack_probe::mark("blocking_pool");
        runtime.block_on(async move {
            let future = async move {
                match caller {
                    Some((prefix, supervisor)) => {
                        crate::mcp::tools::core::guidance::with_caller_prefix(
                            prefix, supervisor, future,
                        )
                        .await
                    }
                    None => future.await,
                }
            };
            match receipt {
                Some(receipt) => CURRENT.scope(receipt, future).await,
                None => future.await,
            }
        })
    })
    .await
}

/// Run synchronous work on the blocking pool with this request's receipt in
/// scope, so a message write inside it can record its commit (cas-cd0f).
pub(crate) fn spawn_blocking<F, T>(work: F) -> tokio::task::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let receipt = current();
    tokio::task::spawn_blocking(move || match receipt {
        Some(receipt) => CURRENT.sync_scope(receipt, work),
        None => work(),
    })
}

pub(crate) fn spawn_queued(request_id: i64, connector_notice: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "factory" && receipt.action == "spawn_workers"
    {
        let _ = receipt.spawn.set(SpawnAdmission {
            request_id,
            connector_notice: connector_notice.to_owned(),
        });
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

pub(crate) fn message_committed(id: i64) {
    if let Some(receipt) = current() {
        let _ = receipt.commit.set(Commit {
            description: format!("message enqueue committed; notification_id: {id}; query message_status before retrying"),
            notification_id: Some(id),
        });
    }
}

/// cas-cd0f: a message written somewhere other than the local prompt queue
/// (a peer outbox row, an external inbox notification), named by `reference`.
/// Every message write records its commit before any later fallible step, so
/// a send that errors without one wrote nothing.
pub(crate) fn message_ref_committed(reference: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "coordination"
    {
        let _ = receipt.commit.set(Commit {
            description: format!("message {reference} committed; do not resend"),
            notification_id: None,
        });
    }
}

/// cas-c475 (GH #2323): the supervisor's test receipt was recorded: its task
/// note and its check receipt are both written.
pub(crate) fn test_receipt_recorded(task_id: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "factory"
        && receipt.action == "record_test_receipt"
    {
        let _ = receipt.commit.set(Commit {
            description: format!("test receipt for task `{task_id}` recorded"),
            notification_id: None,
        });
    }
}

pub(crate) fn registration_committed(id: &str, session_id: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "coordination"
        && matches!(receipt.action(), "register" | "session_start")
    {
        let _ = receipt.commit.set(Commit {
            description: format!("agent `{id}` registered; harness session `{session_id}`"),
            notification_id: None,
        });
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

pub(crate) fn task_committed(id: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "task"
        && receipt
            .task_id
            .as_deref()
            .is_none_or(|expected| expected == id)
    {
        let _ = receipt.commit.set(Commit {
            description: format!("task `{id}` {} write committed; post-commit work may be incomplete; re-query before retrying", receipt.action),
            notification_id: None,
        });
    }
}

/// cas-b1dd: the request's terminal task mutation (close's Closed write, a
/// note append) committed. Marks the commit too, so a deadline after it
/// reports COMMITTED, and lets the dispatch answer once post-commit work
/// overruns its grace instead of holding the response hostage.
pub(crate) fn task_terminal_committed(id: &str) {
    task_disposition_committed(id, &format!("task `{id}` write committed"));
}

/// A checked park is the worker close request's committed disposition. It
/// awaits a merge; it must never be described as a completed task close.
pub(crate) fn task_disposition_committed(id: &str, outcome: &str) {
    task_committed(id);
    if let Some(receipt) = current()
        && receipt.tool == "task"
        && receipt.task_id.as_deref().is_none_or(|expected| expected == id)
    {
        let _ = receipt.outcome.set(outcome.to_string());
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

/// The immutable batch attestation is the requested mutation. Closing its
/// deliveries is subsequent work and must not hide that committed receipt.
pub(crate) fn batch_receipt_committed(label: &str, id: &str, staging: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "verification"
        && receipt.action == "batch_receipt"
    {
        let _ = receipt.commit.set(Commit {
            description: format!(
                "{label} {id} recorded at {staging}; delivery closes continue through \
                 their ordinary gates, with outcomes recorded on each task"
            ),
            notification_id: None,
        });
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

/// A verification add's durable verdict is the requested mutation; any
/// automatic merge or recovery after it is observable background work.
pub(crate) fn verification_add_committed(task_id: &str, verification_id: &str) {
    if let Some(receipt) = current()
        && receipt.tool == "verification"
        && receipt.action == "add"
        && receipt.task_id.as_deref().is_none_or(|expected| expected == task_id)
    {
        let _ = receipt.commit.set(Commit {
            description: format!(
                "verification `{verification_id}` recorded for task `{task_id}`; merge continuation may still be running"
            ),
            notification_id: None,
        });
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

/// cas-3937: a `worktree_merge` reached its merged, published (or not)
/// target. That is the request's terminal mutation; the task close and
/// verification dispatch after it are post-commit work.
pub(crate) fn merge_committed(commit: &str, target: &str, push_state: &str) {
    if let Some(receipt) = current()
        && receipt.action == "worktree_merge"
    {
        let published = receipt.commit.set(Commit {
            description: format!(
                "merge {commit} into {target}; push: {push_state}; the task close and \
                 verifier dispatch after it continue, and their result is recorded as a \
                 task note"
            ),
            notification_id: None,
        });
        if published.is_ok()
            && let Some(response) = receipt.merge_response.get()
            && let Some(commit) = receipt.commit.get()
        {
            response.merge_published(&receipt, &commit.description);
        }
        let _ = receipt.terminal.set(std::time::Instant::now());
    }
}

/// cas-3937 review: record what the task close after a merge concluded, so
/// the post-commit note says it rather than the merge's first answer line.
pub(crate) fn merge_followup(outcome: &str) {
    if let Some(receipt) = current()
        && receipt.action == "worktree_merge"
        && let Ok(mut followup) = receipt.followup.lock()
    {
        // cas-3fc8: a close that answered no text still gets a named outcome.
        let outcome = outcome.trim();
        *followup = Some(if outcome.is_empty() {
            "the close returned no text".to_string()
        } else {
            outcome.to_string()
        });
    }
}

/// cas-8f71: mark this merge's durable receipt as waiting on the target lock
/// at `path` until `deadline` (`None` clears it), so a replay past the
/// deadline reports a wedged handler instead of IN_PROGRESS.
pub(crate) fn merge_target_lock_wait(
    receipt: Option<&Receipt>,
    wait: Option<(&std::path::Path, chrono::DateTime<chrono::Utc>)>,
) {
    if let Some(response) = receipt.and_then(|receipt| receipt.merge_response.get())
        && receipt.is_some_and(|receipt| receipt.commit.get().is_none())
    {
        response.target_lock_wait(wait);
    }
}

pub(crate) fn merge_outcome_unconfirmed() {
    if let Some(receipt) = current()
        && receipt.tool == "factory"
        && receipt.action == "worktree_merge"
    {
        receipt.merge_unconfirmed.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Request-local elapsed phases. Nested phases are inclusive, not additive.
pub(crate) struct Phase {
    receipt: Option<Arc<Receipt>>,
    name: &'static str,
    started: std::time::Instant,
    index: Option<usize>,
}

pub(crate) fn phase(name: &'static str) -> Phase {
    let receipt = current();
    let started = std::time::Instant::now();
    let index = receipt.as_ref().and_then(|receipt| {
        let mut phases = receipt.phases.lock().ok()?;
        let index = phases.len();
        phases.push((name, started, None));
        Some(index)
    });
    Phase { receipt, name, started, index }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if let Some(receipt) = &self.receipt {
            let elapsed = self.started.elapsed();
            if let Some(index) = self.index
                && let Ok(mut phases) = receipt.phases.lock()
            {
                phases[index].2 = Some(elapsed);
            }
            tracing::info!(tool = receipt.tool, action = receipt.action,
                phase = self.name, elapsed_ms = elapsed.as_millis() as u64,
                "MCP mutation phase");
        }
    }
}

impl Receipt {
    pub(crate) fn refuse_running_delivery_gate(&self) -> Option<&'static str> {
        let phases = self.phases.lock().ok()?;
        self.close_gate_timeout.get().copied().or_else(|| {
            let gate = phases.iter().rev().find_map(|&(name, _, elapsed)| {
                (elapsed.is_none() && matches!(name, "G-55" | "G-56")).then_some(name)
            })?;
            Some(*self.close_gate_timeout.get_or_init(|| gate))
        })
    }

    pub(crate) fn timings(&self) -> String {
        let mut totals = std::collections::BTreeMap::new();
        for name in ["merge-tree", "push", "close_gates", "dispatch", "notes"] {
            totals.insert(name, (std::time::Duration::ZERO, false));
        }
        if let Ok(phases) = self.phases.lock() {
            for (name, started, elapsed) in phases.iter() {
                let entry = totals.entry(name).or_default();
                entry.0 += elapsed.unwrap_or_else(|| started.elapsed());
                entry.1 |= elapsed.is_none();
            }
        }
        totals.into_iter().map(|(name, (elapsed, running))| format!(
            "{name}={}ms{}", elapsed.as_millis(), if running { "+" } else { "" },
        )).collect::<Vec<_>>().join(", ")
    }

    pub(crate) fn action(&self) -> &str {
        &self.action
    }

    pub(crate) fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// cas-3b81 (GH #1142): with one runtime worker, two synchronous
    /// close-shaped handlers ran one after the other and a timer queued behind
    /// both. On the blocking pool they overlap, the runtime stays free, and
    /// the request's receipt still observes the handler's commit.
    /// cas-0081d: the caller's recovery-guidance context is request-scoped
    /// like the receipt, so the blocking pool must carry it too; otherwise a
    /// close renders guidance for the process's own harness.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn blocking_pool_keeps_caller_guidance_context_cas_0081d() {
        use crate::mcp::tools::core::guidance;
        let seen = guidance::with_caller_prefix("mcp__cs__", Some("mcp__cas__"), async {
            run_on_blocking_pool(async {
                (
                    guidance::current_caller_context(),
                    guidance::caller_prefix(),
                    guidance::supervisor_prefix(),
                )
            })
            .await
            .unwrap()
        })
        .await;
        assert_eq!(
            seen,
            (
                Some(("mcp__cs__", Some("mcp__cas__"))),
                "mcp__cs__",
                "mcp__cas__"
            )
        );
        let outside = run_on_blocking_pool(async { guidance::current_caller_context() })
            .await
            .unwrap();
        assert_eq!(outside, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn blocking_pool_handlers_overlap_and_keep_their_receipt_cas_3b81() {
        let started = Instant::now();
        let slow = |id: &'static str| {
            let receipt = Receipt::new("task", "close", Some(id));
            let observed = receipt.clone();
            let handle = tokio::spawn(scope(receipt, async move {
                run_on_blocking_pool(async move {
                    std::thread::sleep(Duration::from_millis(400));
                    task_terminal_committed(id);
                })
                .await
                .unwrap();
            }));
            (handle, observed)
        };
        let (first, first_receipt) = slow("cas-a");
        let (second, second_receipt) = slow("cas-b");
        let tick = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            started.elapsed()
        });
        let tick = tick.await.unwrap();
        first.await.unwrap();
        second.await.unwrap();
        let total = started.elapsed();
        assert!(
            tick < Duration::from_millis(300),
            "runtime pinned: timer fired after {tick:?}"
        );
        assert!(
            total < Duration::from_millis(750),
            "handlers serialized: {total:?}"
        );
        assert!(first_receipt.terminal.get().is_some());
        assert!(second_receipt.terminal.get().is_some());
        assert!(
            first_receipt
                .commit
                .get()
                .is_some_and(|commit| commit.description.contains("cas-a"))
        );
    }
}
