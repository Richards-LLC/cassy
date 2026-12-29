//! Factory loop v2 C3 gate tests (cas-d2a2, spec-4c5b §7).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cas_store::PromptQueueStore;

use super::super::jobs::{LaneWiring, WriteExecutor};
use super::super::queue_and_events::{QUEUE_SELECT_REPLIES_HOP, QUEUE_SELECT_ROWS_HOP};
use super::super::teams::InboxPruner;
use super::*;

pub type WriterJob = Box<dyn FnOnce() + Send + 'static>;

/// A single writer thread, like the StoreWorker, that records job entry before
/// the job can publish completion. With `gated`, jobs wait until [`TestWriter::open`].
pub struct TestWriter {
    pub sender: Mutex<mpsc::Sender<(&'static str, WriterJob)>>,
    pub ran: Arc<Mutex<Vec<(&'static str, String)>>>,
    /// How long each job held the writer (cas-b355).
    pub held: Arc<Mutex<Vec<(&'static str, Duration)>>>,
    pub gate: Arc<(Mutex<bool>, Condvar)>,
}

impl TestWriter {
    pub fn start(gated: bool) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel::<(&'static str, WriterJob)>();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(!gated), Condvar::new()));
        let thread_ran = Arc::clone(&ran);
        let held = Arc::new(Mutex::new(Vec::new()));
        let thread_held = Arc::clone(&held);
        let thread_gate = Arc::clone(&gate);
        std::thread::Builder::new()
            .name("test-store-writer".into())
            .spawn(move || {
                for (label, job) in receiver {
                    {
                        let (open, ready) = &*thread_gate;
                        let mut open = open.lock().unwrap();
                        while !*open {
                            open = ready.wait(open).unwrap();
                        }
                    }
                    let thread = std::thread::current().name().unwrap_or("").to_string();
                    thread_ran.lock().unwrap().push((label, thread));
                    let started = Instant::now();
                    job();
                    thread_held.lock().unwrap().push((label, started.elapsed()));
                }
            })
            .unwrap();
        Arc::new(Self {
            sender: Mutex::new(sender),
            ran,
            held,
            gate,
        })
    }

    pub fn open(&self) {
        let (open, ready) = &*self.gate;
        *open.lock().unwrap() = true;
        ready.notify_all();
    }

    pub fn ran(&self) -> Vec<(&'static str, String)> {
        self.ran.lock().unwrap().clone()
    }

    /// The longest any `label` job held the writer.
    pub fn max_held(&self, label: &str) -> Duration {
        self.held.lock().unwrap().iter().filter(|(ran, _)| *ran == label)
            .map(|(_, held)| *held).max().unwrap_or_default()
    }
}

pub struct SharedWriter(pub Arc<TestWriter>);

impl WriteExecutor for SharedWriter {
    fn execute(&self, label: &'static str, job: Box<dyn FnOnce() + Send + 'static>) -> bool {
        self.0.sender.lock().unwrap().send((label, job)).is_ok()
    }
}

pub fn jobs_on(writer: &Arc<TestWriter>) -> QueueJobs {
    QueueJobs::start_with(LaneWiring {
        reader: None,
        writer: Arc::new(SharedWriter(Arc::clone(writer))),
    })
}

pub fn project() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
    (root, cas_dir)
}

fn enqueue(cas_dir: &Path, target: &str, text: &str) -> i64 {
    crate::store::open_prompt_queue_store(cas_dir)
        .unwrap()
        .enqueue_with_session("supervisor", target, text, "s")
        .unwrap()
}

#[test]
pub fn stale_blocked_relay_escalates_once_cas_f66d() {
    use crate::prompt_revalidation::{LifecyclePromptDecision, LifecycleStaleOutcome};
    let (_root, cas_dir) = project();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let occurrence = chrono::DateTime::parse_from_rfc3339("2026-11-02T12:00:00Z")
        .unwrap().with_timezone(&chrono::Utc);
    let body = format!("<task-lifecycle transition=\"task_blocked\" task_id=\"cas-f66d\" old=\"in_progress\" new=\"blocked\" actor=\"worker-a\" notification_id=\"42\" occurrence=\"{}\">\nWaiting\n</task-lifecycle>", occurrence.to_rfc3339());
    let row = queue.enqueue_with_session("lifecycle-wake:42", "lead", &body, "s").unwrap();
    let decision = crate::prompt_revalidation::revalidate_lifecycle_prompt(
        &body, cas_types::TaskStatus::InProgress, occurrence + chrono::Duration::seconds(1),
    );
    assert_eq!(decision, LifecyclePromptDecision::SuppressStale { task_id: "cas-f66d".into() });
    assert_eq!(crate::prompt_revalidation::lifecycle_stale_outcome(&decision, true, false),
        LifecycleStaleOutcome::UndeliveredRelayFailure { task_id: "cas-f66d".into() });
    let stamp = QueueStamp::UndeliveredRelay {
        notice: crate::prompt_revalidation::undelivered_relay_notice("cas-f66d", None),
    };
    stamp.apply(queue.as_ref(), row, "lead").unwrap();
    stamp.apply(queue.as_ref(), row, "lead").unwrap();
    let selected = super::super::queue_and_events::run_queue_select(&request(&cas_dir), 1).unwrap();
    assert_eq!(selected.rows.len(), 1);
    let notice = &selected.rows[0];
    assert_ne!(notice.id, row);
    assert_eq!(notice.target, "lead");
    assert_eq!(notice.factory_session.as_deref(), Some("s"));
    assert_eq!(notice.origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(crate::factory::daemon::FactoryDaemon::supervisor_wake_class(
        &super::super::queue_and_events::WakeSender::Daemon, "lead", &notice.source, &notice.prompt,
    ), Some(super::super::queue_and_events::SupervisorWakeClass::Blocker));
    assert_eq!(queue.message_delivery_report(row).unwrap().unwrap().pending_reason,
        Some(cas_store::PendingReason::UndeliveredLifecycleRelay));
    assert!(queue.queued_prompt(row).unwrap().unwrap().processed_at.is_some());
}

#[test]
pub fn failed_relay_escalation_keeps_original_pending_cas_f66d() {
    let (_root, cas_dir) = project();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row = queue.enqueue_with_session("lifecycle-wake:43", "lead", "blocked relay", "s").unwrap();
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_notice BEFORE INSERT ON prompt_queue WHEN NEW.target = 'lead' BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
    let stamp = QueueStamp::UndeliveredRelay { notice: "notice".into() };
    assert!(stamp.apply(queue.as_ref(), row, "lead").is_err());
    assert!(queue.queued_prompt(row).unwrap().unwrap().processed_at.is_none());
    conn.execute_batch("DROP TRIGGER reject_notice;").unwrap();
    stamp.apply(queue.as_ref(), row, "lead").unwrap();
    assert!(queue.queued_prompt(row).unwrap().unwrap().processed_at.is_some());
}

pub fn request(cas_dir: &Path) -> QueueSelectRequest {
    QueueSelectRequest {
        cas_dir: cas_dir.to_path_buf(),
        session_name: "s".into(),
        supervisor_name: "lead".into(),
        supervisor_cli: cas_mux::SupervisorCli::Claude,
        worker_names: vec!["worker-a".into()],
        dead_workers: Default::default(),
        replacement_workers: Default::default(),
        limit: 10,
        operator_replies: false,
        deferred_operator_replies: Default::default(),
        adopt_operator_notices: false,
    }
}

#[test]
pub fn codex_snapshot_renders_only_for_rows_that_become_wakes_cas_7a05() {
    let (_root, cas_dir) = project();
    let codex = QueueSelectRequest { supervisor_cli: cas_mux::SupervisorCli::Codex, ..request(&cas_dir) };
    enqueue(&cas_dir, "lead", "unattributed mail stays whole");
    let whole = super::super::queue_and_events::run_queue_select(&codex, 1).unwrap();
    assert_eq!(whole.rows.len(), 1);
    assert!(whole.supervisor_state.is_none());
    crate::store::open_prompt_queue_store(&cas_dir).unwrap().enqueue_urgent_with_outcome(
        "director", "lead", "a daemon notice becomes a wake line", Some("s"), None, None, false,
        Some(&cas_store::QueueOrigin::Daemon),
    ).unwrap();
    let wake = super::super::queue_and_events::run_queue_select(&codex, 2).unwrap();
    assert!(wake.supervisor_state.is_some());
}

#[test]
pub fn recycle_queued_after_selection_snapshot_preserves_mail_until_failure_cas_c71e() {
    let (_root, cas_dir) = project();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut old = cas_types::Agent::new("old-id".into(), "worker-a".into());
    old.factory_session = Some("s".into());
    old.mark_shutdown();
    agents.register(&old).unwrap();
    let row = enqueue(&cas_dir, "worker-a", "resume the task");
    let snapshot = request(&cas_dir);
    let spawns = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let recycle = spawns.enqueue_recycle("worker-a", None, Some("s")).unwrap();
    let selected = super::super::queue_and_events::run_queue_select(&snapshot, 1).unwrap();
    assert!(selected.rows.iter().any(|prompt| prompt.id == row));
    assert!(!selected.shut_down_recipients.iter().any(|name| name == "worker-a"));
    spawns.record_spawn_state(recycle, cas_store::SpawnLifecycleState::Failed,
        Some("worker-a"), Some("launch refused")).unwrap();
    super::super::queue_and_events::run_queue_select(&snapshot, 2).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    assert_eq!(queue.message_delivery_report(row).unwrap().unwrap().pending_reason,
        Some(cas_store::PendingReason::ShutdownCancelled));
}

/// Apply completions until `done` holds or ten seconds pass.
pub fn settle(jobs: &mut QueueJobs, mut done: impl FnMut(&mut QueueJobs) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        jobs.apply_completions();
        if done(jobs) {
            return;
        }
        assert!(Instant::now() < deadline, "queue jobs did not finish in time");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn claim_source(cas_dir: &Path, row: i64, recipient: &str) -> Option<String> {
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.query_row(
        "SELECT source FROM prompt_queue_recipient_seen WHERE prompt_id = ? AND recipient = ?",
        rusqlite::params![row, recipient],
        |r| r.get(0),
    )
    .ok()
}

fn store_claim(cas_dir: &Path, row: i64, recipient: &str) -> anyhow::Result<Option<cas_store::ClaimToken>> {
    Ok(crate::store::open_prompt_queue_store(cas_dir)?.claim_recipient_transport_token(row, recipient)?)
}

fn receipts(cas_dir: &Path) -> i64 {
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.query_row("SELECT COUNT(*) FROM prompt_queue_recipient_seen", [], |r| r.get(0))
        .unwrap()
}

#[test]
pub fn flv2_queue_stamps_on_writer() {
    let (_root, cas_dir) = project();
    let delivered = enqueue(&cas_dir, "worker-a", "first");
    let released = enqueue(&cas_dir, "worker-a", "second");
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);

    let select_threads = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&select_threads);
    jobs.submit_select(request(&cas_dir), move |request, generation| {
        recorded
            .lock()
            .unwrap()
            .push(std::thread::current().name().unwrap_or("").to_string());
        super::super::queue_and_events::run_queue_select(request, generation)
    });
    assert!(jobs.select_in_flight());
    settle(&mut jobs, |jobs| !jobs.select_in_flight());
    let selection = jobs.take_selection().expect("the selection lands as a completion");
    assert_eq!(
        select_threads.lock().unwrap().as_slice(),
        ["factory-jobs-select"],
        "the selection ran on the select lane, not the caller or the writer"
    );
    let ids: Vec<i64> = selection.rows.iter().map(|row| row.id).collect();
    assert_eq!(ids, vec![delivered, released]);
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let selected_at: Option<String> = conn
        .query_row("SELECT selected_at FROM prompt_queue WHERE id = ?", [delivered], |r| r.get(0))
        .unwrap();
    assert!(selected_at.is_some(), "QueueSelect stamps the Selected stage");
    assert_eq!(receipts(&cas_dir), 0, "selection takes no claim (review round 1, H1)");

    // Control delivers the first row; the second is claimed, then gated.
    let cas = cas_dir.clone();
    let generation = match jobs
        .admit(delivered, "worker-a", Instant::now(), || store_claim(&cas, delivered, "worker-a"))
        .unwrap()
    {
        Admission::Inject { generation } => generation,
        other => panic!("the unclaimed row is admitted, got {other:?}"),
    };
    jobs.record_outcome(delivered, "worker-a", generation);
    jobs.stamp(&cas_dir, delivered, "worker-a", QueueStamp::TransportReceipt);
    jobs.stamp(&cas_dir, delivered, "worker-a", QueueStamp::TransportDelivered);
    let cas = cas_dir.clone();
    let gated = match jobs
        .admit(released, "worker-a", Instant::now(), || store_claim(&cas, released, "worker-a"))
        .unwrap()
    {
        Admission::Inject { generation } => generation,
        other => panic!("the second row is admitted, got {other:?}"),
    };
    jobs.release_inject_claim(&cas_dir, released, "worker-a");
    jobs.record_outcome(released, "worker-a", gated);
    jobs.settle_injects(&cas_dir);
    settle(&mut jobs, |jobs| jobs.in_flight().len() == 0);

    // Every selection write and stamp ran on the writer thread, none on the caller.
    let ran = writer.ran();
    assert_eq!(
        ran.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
        vec![QUEUE_SELECT_ROWS_HOP, QUEUE_SELECT_REPLIES_HOP, "QueueStamp", "QueueStamp", "QueueStamp", "QueueSettle", "QueueSettle"],
        "the selection's two writes, then receipt, delivered, release and two settles: {ran:?}"
    );
    assert!(ran.iter().all(|(_, thread)| thread == "test-store-writer"), "{ran:?}");

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row = queue.queued_prompt(delivered).unwrap().unwrap();
    assert!(row.processed_at.is_some(), "the delivered stamp landed");
    assert_eq!(claim_source(&cas_dir, released, "worker-a"), None, "the gated row's claim was released");
    let pending = queue.queued_prompt(released).unwrap().unwrap();
    assert!(pending.processed_at.is_none(), "the gated row stays pending");
}

#[test]
pub fn flv2_no_double_inject() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "only once");
    // Stamps are held at the writer, so they have not landed while the row
    // is selected a second time.
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);

    let t0 = Instant::now();
    let mut injects = 0;
    for pass in 0..2 {
        let cas = cas_dir.clone();
        let issued = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&issued);
        match jobs
            .admit(row_id, "worker-a", t0, move || {
                let token = store_claim(&cas, row_id, "worker-a")?;
                *seen.lock().unwrap() = token;
                Ok(token)
            })
            .unwrap()
        {
            Admission::Inject { generation } => {
                injects += 1;
                assert!(issued.lock().unwrap().is_some(), "the inject holds a real store claim");
                jobs.record_outcome(row_id, "worker-a", generation);
                jobs.stamp(&cas_dir, row_id, "worker-a", QueueStamp::TransportDelivered);
                // A repeated stamp for the same generation is not submitted.
                jobs.stamp(&cas_dir, row_id, "worker-a", QueueStamp::TransportDelivered);
            }
            Admission::InFlight => assert_eq!(pass, 1),
            Admission::NotClaimed => panic!("pass {pass}: nothing else holds the row"),
        }
        jobs.settle_injects(&cas_dir);
        jobs.apply_completions();
    }
    assert_eq!(injects, 1, "a row selected twice before its stamp lands is injected once");
    assert!(jobs.in_flight().holds_row(row_id));
    // Even without the in-flight set, the store claim refuses a second inject.
    assert_eq!(store_claim(&cas_dir, row_id, "worker-a").unwrap(), None);

    // A late release naming another claim never drops this one.
    jobs.stamp(
        &cas_dir,
        row_id,
        "worker-a",
        QueueStamp::ReleaseClaim { claim_token: cas_store::ClaimToken::never_issued() },
    );
    writer.open();
    settle(&mut jobs, |jobs| !jobs.in_flight().holds_row(row_id));
    settle(&mut jobs, |_| writer.ran().len() >= 3);
    assert_eq!(
        claim_source(&cas_dir, row_id, "worker-a").as_deref(),
        Some("transport_claimed"),
        "the delivered row keeps its claim"
    );
    let stale_release = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .release_recipient_transport_claim(row_id, "worker-a", cas_store::ClaimToken::never_issued())
        .unwrap();
    assert!(!stale_release, "a stale token releases nothing");
    assert_eq!(claim_source(&cas_dir, row_id, "worker-a").as_deref(), Some("transport_claimed"));

    // An inject whose outcome never arrives releases its own claim after the
    // outcome timeout (fake clock); the row can be claimed again.
    let lost = enqueue(&cas_dir, "worker-a", "outcome lost");
    let cas = cas_dir.clone();
    assert!(matches!(
        jobs.admit(lost, "worker-a", t0, move || store_claim(&cas, lost, "worker-a")).unwrap(),
        Admission::Inject { .. }
    ));
    jobs.settle_injects(&cas_dir);
    assert_eq!(jobs.expire_injects(&cas_dir, t0 + INJECT_OUTCOME_TIMEOUT - Duration::from_millis(1)), 0);
    assert!(jobs.in_flight().holds_row(lost));
    // A physical write still owned by the mux must not release its claim
    // and invite a second copy while the first writer is blocked.
    jobs.retain_owned_injects(t0 + INJECT_OUTCOME_TIMEOUT, |row| row == lost);
    assert_eq!(jobs.expire_injects(&cas_dir, t0 + INJECT_OUTCOME_TIMEOUT), 0);
    assert!(jobs.in_flight().holds_row(lost));
    // Once orphaned, the existing bounded missing-outcome timeout applies.
    assert_eq!(jobs.expire_injects(&cas_dir, t0 + 2 * INJECT_OUTCOME_TIMEOUT), 1);
    assert!(!jobs.in_flight().holds_row(lost));
    settle(&mut jobs, |_| claim_source(&cas_dir, lost, "worker-a").is_none());
    assert!(store_claim(&cas_dir, lost, "worker-a").unwrap().is_some());
}

/// Review round 1, H1: a selection that is never delivered (the daemon
/// stopped with it queued or unread, or crashed) leaves no claim, so the row
/// is still delivered, once, after restart.
#[test]
pub fn an_undelivered_selection_leaves_its_rows_deliverable() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "survive a restart");

    // Shutdown with a select queued behind a held writer.
    let held = TestWriter::start(true);
    let mut stopping = jobs_on(&held);
    stopping.submit_select(request(&cas_dir), super::super::queue_and_events::run_queue_select);
    held.open();
    assert!(stopping.drain_for_shutdown(&cas_dir, Duration::from_secs(10)));
    drop(stopping);
    assert_eq!(receipts(&cas_dir), 0, "the unread selection holds no claim");

    // Crash after a selection landed but before delivery.
    let writer = TestWriter::start(false);
    let mut crashed = jobs_on(&writer);
    crashed.submit_select(request(&cas_dir), super::super::queue_and_events::run_queue_select);
    settle(&mut crashed, |jobs| !jobs.select_in_flight());
    assert!(crashed.take_selection().is_some());
    drop(crashed);
    assert_eq!(receipts(&cas_dir), 0);

    // After restart the row is selected again and delivered exactly once.
    let mut restarted = jobs_on(&writer);
    restarted.submit_select(request(&cas_dir), super::super::queue_and_events::run_queue_select);
    settle(&mut restarted, |jobs| !jobs.select_in_flight());
    let rows = restarted.take_selection().unwrap().rows;
    assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), vec![row_id]);
    assert!(store_claim(&cas_dir, row_id, "worker-a").unwrap().is_some());
    assert!(store_claim(&cas_dir, row_id, "worker-a").unwrap().is_none());
}

/// Review round 1, M5: a settle that never completes stops holding its row.
#[test]
pub fn an_unsettled_inject_stops_holding_its_row() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "settle lost");
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    let cas = cas_dir.clone();
    let generation = match jobs
        .admit(row_id, "worker-a", Instant::now(), move || store_claim(&cas, row_id, "worker-a"))
        .unwrap()
    {
        Admission::Inject { generation } => generation,
        other => panic!("{other:?}"),
    };
    jobs.record_outcome(row_id, "worker-a", generation);
    jobs.settle_injects(&cas_dir);
    let now = Instant::now();
    jobs.expire_injects(&cas_dir, now);
    assert!(jobs.in_flight().holds_row(row_id), "a settle in progress holds the row");
    jobs.expire_injects(&cas_dir, now + SETTLE_TIMEOUT);
    assert!(!jobs.in_flight().holds_row(row_id), "a settle that never lands stops holding it");
    writer.open();
}

/// C2 shares this runtime; its RevalidateFresh jobs that panic must come
/// back to it, or its in-flight slot never clears.
#[test]
pub fn a_panicked_non_inbox_revalidation_is_handed_back() {
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    jobs.submit_external_read(
        super::super::jobs::JobSpec {
            kind: "RevalidateFresh",
            key: "RevalidateFresh:director:delivery".into(),
            lane: Lane::Read,
            criticality: super::super::jobs::Criticality::Refresh,
            generation: 7,
            budget: Duration::from_millis(250),
        },
        |_stores| panic!("director read failed"),
    );
    let mut done = Vec::new();
    settle(&mut jobs, |jobs| {
        done.extend(jobs.take_external_completions());
        !done.is_empty()
    });
    assert_eq!(done[0].key, "RevalidateFresh:director:delivery");
    assert_eq!(done[0].generation, 7);
    assert!(done[0].outcome.is_err());
}

fn task(id: &str, assignee: &str) -> cas_factory::TaskSummary {
    cas_factory::TaskSummary {
        id: id.to_string(),
        title: format!("Task {id}"),
        status: cas_types::TaskStatus::InProgress,
        priority: cas_types::Priority::MEDIUM,
        assignee: Some(assignee.to_string()),
        task_type: cas_types::TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn data(in_progress_tasks: Vec<cas_factory::TaskSummary>) -> DirectorData {
    DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks,
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: true,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

fn write_idle_alert(inboxes: &Path, worker: &str) {
    let rows = serde_json::json!([{
        "from": "director",
        "text": format!("{worker} is idle"),
        "timestamp": "2026-10-15T00:00:00Z",
        "color": "blue",
        "read": false,
        "retract_worker": worker,
    }]);
    std::fs::write(inboxes.join("supervisor.json"), rows.to_string()).unwrap();
}

fn unread_rows(inboxes: &Path) -> usize {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(inboxes.join("supervisor.json")).unwrap()).unwrap();
    rows.len()
}

#[test]
pub fn flv2_retraction_reads_fresh() {
    let inboxes = tempfile::tempdir().unwrap();
    write_idle_alert(inboxes.path(), "worker-a");
    let pruner = InboxPruner::for_dir(inboxes.path().to_path_buf());
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);

    // The cached snapshot is stale: it still shows worker-a assigned, so a
    // decision from it would retract a legitimate idle alert.
    let cached = data(vec![task("cas-old", "worker-a")]);
    assert!(crate::factory::director::worker_now_has_real_assignment(&cached, "worker-a"));

    // The fresh read shows worker-a idle: the row stays.
    let reads = Arc::new(AtomicUsize::new(0));
    let read_threads = Arc::new(Mutex::new(Vec::new()));
    let (counter, threads) = (Arc::clone(&reads), Arc::clone(&read_threads));
    jobs.submit_inbox_retraction(
        "supervisor",
        pruner.clone(),
        inboxes.path().to_path_buf(),
        Box::new(move |_stores| {
            counter.fetch_add(1, Ordering::SeqCst);
            threads
                .lock()
                .unwrap()
                .push(std::thread::current().name().unwrap_or("").to_string());
            Ok(data(Vec::new()))
        }),
    );
    settle(&mut jobs, |jobs| jobs.prunes_done == 1);
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the decision issued exactly one fresh read");
    assert_eq!(read_threads.lock().unwrap().as_slice(), ["factory-jobs-read"]);
    assert_eq!(unread_rows(inboxes.path()), 1, "a stale cached snapshot never retracts a live row");

    // A failed fresh read is uncertainty: the row stays.
    jobs.submit_inbox_retraction(
        "supervisor",
        pruner.clone(),
        inboxes.path().to_path_buf(),
        Box::new(|_stores| Err(anyhow::anyhow!("store busy"))),
    );
    settle(&mut jobs, |jobs| jobs.retractions.is_empty());
    assert_eq!(unread_rows(inboxes.path()), 1);

    // When the fresh read shows the assignment, the alert is retracted.
    jobs.submit_inbox_retraction(
        "supervisor",
        pruner,
        inboxes.path().to_path_buf(),
        Box::new(|_stores| Ok(data(vec![task("cas-new", "worker-a")]))),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while unread_rows(inboxes.path()) != 0 {
        jobs.apply_completions();
        assert!(Instant::now() < deadline, "the fresh-read retraction did not land");
        std::thread::sleep(Duration::from_millis(5));
    }
}


#[test]
pub fn another_childs_jobs_share_the_runtime_and_come_back_typed() {
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    let spec = |kind: &'static str, lane| super::super::jobs::JobSpec {
        kind,
        key: kind.to_string(),
        lane,
        criticality: super::super::jobs::Criticality::Refresh,
        generation: 1,
        budget: Duration::from_millis(250),
    };
    jobs.submit_external(spec("DirectorSnapshot", Lane::Blocking), || Box::new(41_u32));
    jobs.submit_external_read(spec("ReminderScan", Lane::Read), |stores| {
        Box::new(stores.is_none())
    });
    let mut done = Vec::new();
    settle(&mut jobs, |jobs| {
        done.extend(jobs.take_external_completions());
        done.len() == 2
    });
    done.sort_by_key(|result| result.kind);
    assert_eq!(done[0].kind, "DirectorSnapshot");
    let ExternalOutcome::Done(value) = done.remove(0).outcome.unwrap() else {
        panic!("the job ran");
    };
    assert_eq!(value.downcast_ref::<u32>(), Some(&41));
    let ExternalOutcome::Done(read) = done.remove(0).outcome.unwrap() else {
        panic!("the read ran");
    };
    assert_eq!(read.downcast_ref::<bool>(), Some(&true), "no read context is wired in this test");
    assert!(jobs.take_selection().is_none(), "external results never look like a selection");
}

/// Review round 1, M6: a retraction removes only the rows it judged. An
/// alert written after the decision stays, even for the same worker.
#[test]
pub fn retraction_removes_only_the_rows_it_judged() {
    let root = tempfile::tempdir().unwrap();
    let teams = super::super::teams::TeamsManager::rooted_at(root.path().join("t"), "t");
    std::fs::create_dir_all(root.path().join("t").join("inboxes")).unwrap();
    teams
        .write_to_inbox_for_worker_idle("supervisor", "director", "worker-a is idle (old)", None, None, "worker-a")
        .unwrap();
    let pruner = teams.inbox_pruner();
    let judged: std::collections::HashSet<_> = pruner
        .unread_alerts("supervisor")
        .into_iter()
        .map(|alert| alert.identity)
        .collect();
    assert_eq!(judged.len(), 1);
    teams
        .write_to_inbox_for_worker_idle("supervisor", "director", "worker-a is idle (new)", None, None, "worker-a")
        .unwrap();
    let retracted = pruner.retract_exact("supervisor", &judged).unwrap();
    assert_eq!(retracted.idle, 1);
    let left = pruner.unread_alerts("supervisor");
    assert_eq!(left.len(), 1, "the alert written after the decision stays");
    assert!(!judged.contains(&left[0].identity));
}

/// flv2_retraction_reads_fresh through the production wiring: the daemon's
/// own retraction call (lifecycle.rs), its fresh read of the real store and
/// the supervisor's real Teams inbox.
#[test]
pub fn flv2_retraction_reads_fresh_through_the_daemon() {
    let (_root, cas_dir) = project();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let teams_root = tempfile::tempdir().unwrap();
    let teams = super::super::teams::TeamsManager::rooted_at(teams_root.path().join("t"), "t");
    std::fs::create_dir_all(teams_root.path().join("t").join("inboxes")).unwrap();
    teams
        .write_to_inbox_for_worker_idle("supervisor", "director", "worker-a is idle", None, None, "worker-a")
        .unwrap();
    let pruner = teams.inbox_pruner();
    daemon.teams = Some(teams);
    // The cached snapshot is stale: it shows worker-a assigned.
    daemon.app.set_director_data_for_test(data(vec![task("cas-old", "worker-a")]));

    daemon.submit_supervisor_inbox_retraction();
    daemon.queue_jobs.apply_completions();
    daemon.queue_jobs.apply_completions();
    assert_eq!(daemon.queue_jobs.prunes_done, 1);
    assert_eq!(
        pruner.unread_alerts("supervisor").len(),
        1,
        "the fresh store read shows worker-a idle; the stale cache never retracts"
    );

    // The store now shows the assignment: the alert is retracted.
    let mut assigned = cas_types::Task::new("cas-live".into(), "live".into());
    assigned.status = cas_types::TaskStatus::InProgress;
    assigned.assignee = Some("worker-a".into());
    crate::store::open_task_store_local(&cas_dir).unwrap().add(&assigned).unwrap();
    daemon.app.set_director_data_for_test(data(Vec::new()));
    daemon.submit_supervisor_inbox_retraction();
    daemon.queue_jobs.apply_completions();
    daemon.queue_jobs.apply_completions();
    assert_eq!(daemon.queue_jobs.prunes_done, 2);
    assert!(pruner.unread_alerts("supervisor").is_empty(), "a fresh read showing the assignment retracts it");
}

/// cas-3b16 (C2 review round 1, L8): the refresh's delivery step is what
/// starts the retraction. One delivered batch, with no prompts at all, runs
/// it as a job against a fresh read; the stale cache never retracts.
#[tokio::test]
pub async fn c3b16_refresh_delivery_runs_the_inbox_retraction() {
    let (_root, cas_dir) = project();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let teams_root = tempfile::tempdir().unwrap();
    let teams = super::super::teams::TeamsManager::rooted_at(teams_root.path().join("t"), "t");
    std::fs::create_dir_all(teams_root.path().join("t").join("inboxes")).unwrap();
    teams
        .write_to_inbox_for_worker_idle("supervisor", "director", "worker-a is idle", None, None, "worker-a")
        .unwrap();
    let pruner = teams.inbox_pruner();
    daemon.teams = Some(teams);
    let mut assigned = cas_types::Task::new("cas-live".into(), "live".into());
    assigned.status = cas_types::TaskStatus::InProgress;
    assigned.assignee = Some("worker-a".into());
    crate::store::open_task_store_local(&cas_dir).unwrap().add(&assigned).unwrap();
    // The cached snapshot is stale: it does not show the assignment.
    daemon.app.set_director_data_for_test(data(Vec::new()));

    let mut refresh = super::super::director_refresh::DirectorRefresh::new();
    daemon
        .deliver_director_events(
            &mut refresh,
            Vec::new(),
            (Vec::new(), Vec::new(), None),
            std::time::Instant::now(),
            0.0,
            super::super::store_worker::global(),
            &super::super::loop_watchdog::LoopProgress::new(),
        )
        .await;
    daemon.queue_jobs.apply_completions();
    daemon.queue_jobs.apply_completions();
    assert_eq!(daemon.queue_jobs.prunes_done, 1, "the delivery step started the retraction");
    assert!(
        pruner.unread_alerts("supervisor").is_empty(),
        "decided from the fresh read, which shows worker-a assigned"
    );
}

/// Review round 2: a stamp the lane refuses (closed at shutdown) is handed
/// to the StoreWorker, never dropped and never written on the caller.
#[test]
pub fn a_refused_stamp_is_handed_to_the_store_worker() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "handed off");
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    jobs.close_lanes_for_test();
    jobs.stamp(&cas_dir, row_id, "worker-a", QueueStamp::TransportDelivered);
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while queue.queued_prompt(row_id).unwrap().unwrap().processed_at.is_none() {
        assert!(Instant::now() < deadline, "the refused stamp never landed");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(writer.ran().is_empty(), "the closed lane ran nothing");
}

/// Review round 2: a stamp that failed every retry is deferred, as
/// `persist_or_defer` did before C3.
#[test]
pub fn an_exhausted_stamp_is_deferred_not_dropped() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "deferred");
    let token = store_claim(&cas_dir, row_id, "worker-a").unwrap().unwrap();
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    // Every retry on the job lane fails; the stamp must still land.
    inject_stamp_failures(&cas_dir, 4);
    jobs.stamp(
        &cas_dir,
        row_id,
        "worker-a",
        QueueStamp::ReleaseClaim { claim_token: token },
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while claim_source(&cas_dir, row_id, "worker-a").is_some() {
        jobs.apply_completions();
        assert!(Instant::now() < deadline, "the exhausted release never landed");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !take_injected_stamp_failure(&cas_dir),
        "all four injected failures were consumed by the stamp's retries"
    );
    settle(&mut jobs, |_| writer.ran().len() == 1);
    assert_eq!(writer.ran()[0].0, "QueueStamp", "the job ran once on the lane; the StoreWorker landed it");
}

fn refresh_spec(kind: &'static str, key: &str, lane: Lane, generation: u64) -> super::super::jobs::JobSpec {
    super::super::jobs::JobSpec {
        kind,
        key: key.to_string(),
        lane,
        criticality: super::super::jobs::Criticality::Refresh,
        generation,
        budget: Duration::from_secs(5),
    }
}

/// C2 review: a full lane that drops a queued refresh job tells that job's
/// owner, not only the submitter that displaced it, so its in-flight slot
/// clears.
#[test]
pub fn a_dropped_job_is_reported_to_its_owner() {
    let writer = TestWriter::start(false);
    let mut jobs = QueueJobs::start_with_capacity(
        LaneWiring {
            reader: None,
            writer: Arc::new(SharedWriter(Arc::clone(&writer))),
        },
        1,
    );
    // Hold the blocking lane busy so the next jobs queue.
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    jobs.submit_external(refresh_spec("Busy", "busy", Lane::Blocking, 1), move || {
        let _ = started_tx.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv();
        Box::new(())
    });
    // Barrier: the busy job is running, so later submits queue behind it.
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    jobs.submit_external(
        refresh_spec("WorkerHealthProbe", "WorkerHealthProbe:worker-a", Lane::Blocking, 2),
        || Box::new(()),
    );
    // A third refresh job on the full lane displaces the queued probe.
    let displaced = jobs.submit_external(
        refresh_spec("DirectorSnapshot", "DirectorSnapshot", Lane::Blocking, 3),
        || Box::new(()),
    );
    assert_eq!(
        displaced,
        super::super::jobs::Submitted::QueuedDroppedOldest {
            dropped_key: "WorkerHealthProbe:worker-a".into(),
            dropped_generation: 2,
            key_still_queued: false,
        }
    );
    jobs.apply_completions();
    let dropped = jobs.take_external_completions();
    assert_eq!(dropped.len(), 1, "exactly the displaced job is reported");
    assert_eq!(dropped[0].key, "WorkerHealthProbe:worker-a");
    assert_eq!(dropped[0].kind, "WorkerHealthProbe");
    assert_eq!(dropped[0].generation, 2);
    assert!(matches!(dropped[0].outcome, Ok(ExternalOutcome::Dropped)));
    release.send(()).unwrap();

    // The queue's own owner: a dropped retraction read clears its slot, so
    // the next retraction is not refused forever.
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    jobs.submit_external_read(refresh_spec("Busy", "busy-read", Lane::Read, 4), move |_| {
        let _ = started_tx.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv();
        Box::new(())
    });
    // Barrier: the busy job is running, so later submits queue behind it.
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    let inboxes = tempfile::tempdir().unwrap();
    jobs.submit_inbox_retraction(
        "supervisor",
        InboxPruner::for_dir(inboxes.path().to_path_buf()),
        inboxes.path().to_path_buf(),
        Box::new(|_| Ok(data(Vec::new()))),
    );
    assert!(jobs.retractions.contains_key("supervisor"));
    jobs.submit_external_read(refresh_spec("ReminderScan", "ReminderScan", Lane::Read, 5), |_| {
        Box::new(())
    });
    jobs.apply_completions();
    assert!(
        !jobs.retractions.contains_key("supervisor"),
        "the dropped retraction no longer holds its slot"
    );
    release.send(()).unwrap();
}

/// cas-4272: a dropped key whose coalesced rerun is requeued is not
/// reported Dropped; the rerun reports Done with its own generation, and the
/// owner map forgets keys with nothing outstanding.
#[test]
pub fn a_dropped_key_with_a_requeued_rerun_reports_only_its_rerun() {
    let writer = TestWriter::start(false);
    let mut jobs = QueueJobs::start_with_capacity(
        LaneWiring {
            reader: None,
            writer: Arc::new(SharedWriter(Arc::clone(&writer))),
        },
        1,
    );
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    jobs.submit_external(refresh_spec("Busy", "busy", Lane::Blocking, 1), move || {
        let _ = started_tx.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv();
        Box::new(())
    });
    // Barrier: the busy job is running, so later submits queue behind it.
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    let probe = "WorkerHealthProbe:worker-a";
    jobs.submit_external(refresh_spec("WorkerHealthProbe", probe, Lane::Blocking, 10), || {
        Box::new(10_u64)
    });
    assert_eq!(
        jobs.submit_external(refresh_spec("WorkerHealthProbe", probe, Lane::Blocking, 11), || {
            Box::new(11_u64)
        }),
        super::super::jobs::Submitted::Coalesced { replaced_generation: None }
    );
    jobs.submit_external(refresh_spec("DirectorSnapshot", "DirectorSnapshot", Lane::Blocking, 12), || {
        Box::new(12_u64)
    });
    jobs.apply_completions();
    assert!(
        jobs.take_external_completions().is_empty(),
        "the dropped key's coalesced rerun is requeued, so no Dropped is reported"
    );

    release.send(()).unwrap();
    let mut done = Vec::new();
    settle(&mut jobs, |jobs| {
        done.extend(jobs.take_external_completions());
        done.len() == 3
    });
    let rerun = done.iter().find(|result| result.key == probe).expect("the rerun reports");
    assert_eq!(rerun.generation, 11, "the rerun reports its own generation");
    assert!(matches!(rerun.outcome, Ok(ExternalOutcome::Done(_))));
    assert!(jobs.job_owners.is_empty(), "keys with nothing outstanding are forgotten");
}

/// cas-4272: a stale mirror result (its drop already reported, a newer scan
/// in flight) never overwrites the newer scan's slot.
#[test]
pub fn a_stale_mirror_result_is_ignored() {
    // A gated writer holds the scans, so a stale result can arrive while a
    // newer scan is in flight.
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    let (stale_ran_tx, stale_ran) = mpsc::channel::<()>();
    let stale_ran_tx = Mutex::new(stale_ran_tx);
    jobs.submit_mirror_scan(move |_| {
        let _ = stale_ran_tx.lock().unwrap().send(());
    });
    let stale = jobs.mirror_generation;
    // Its drop is reported (as a full lane would): the slot frees and a
    // newer scan takes it, coalesced behind the stale one on the same key.
    jobs.mirror_failed(stale);
    assert!(!jobs.mirror_in_flight);
    let (release_current, current_held) = mpsc::channel::<()>();
    let current_held = Mutex::new(current_held);
    jobs.submit_mirror_scan(move |state| {
        let _ = current_held.lock().unwrap().recv();
        state.operator_messages.push(crate::factory::ConversationHistoryMessage {
            notification_id: 77, client_ref: None, target: "terminal-history".into(), text: "Typed in the terminal".into(),
            state: "delivered".into(), stamped: false, reply_to: None, device_id: "terminal".into(),
            pane_hold: None,
            operator_label: Some("Terminal".into()), session: "factory-1".into(), at: chrono::Utc::now().to_rfc3339(),
        });
    });
    let current = jobs.mirror_generation;
    assert!(current > stale && jobs.mirror_in_flight);
    // A stale drop report changes nothing either.
    jobs.mirror_failed(stale);
    assert!(jobs.mirror_in_flight, "a stale drop report must not free the newer scan's slot");
    writer.open();
    // The stale scan finishes; its result is posted before the current scan
    // starts (jobs.rs posts, then the lane takes the requeued rerun).
    stale_ran.recv_timeout(Duration::from_secs(10)).unwrap();
    settle(&mut jobs, |jobs| jobs.mirror_results_seen == 1);
    assert!(jobs.mirror_in_flight, "the stale result must not end the newer scan");
    assert!(jobs.mirror_state.is_none(), "the newer scan still holds the cursors");
    release_current.send(()).unwrap();
    settle(&mut jobs, |jobs| !jobs.mirror_in_flight);
    assert!(jobs.mirror_state.is_some(), "the current scan handed its cursors back");
    assert_eq!(jobs.take_operator_messages().iter().map(|row| row.notification_id).collect::<Vec<_>>(), vec![77]);
    assert!(jobs.take_operator_messages().is_empty(), "a completed scan publishes only once");
}

/// cas-4272: a terminal stamp now lands on the writer, so until it does the
/// row is held out of delivery; a re-read that still shows it pending must
/// not deliver it.
#[test]
pub fn a_row_with_a_terminal_stamp_in_flight_is_held_out_of_delivery() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "superseded");
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    jobs.stamp(
        &cas_dir,
        row_id,
        "worker-a",
        QueueStamp::Superseded { detail: "premise expired".into() },
    );
    let now = Instant::now();
    assert!(jobs.row_settling(row_id, now), "held while the stamp is queued");
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    assert!(queue.queued_prompt(row_id).unwrap().unwrap().processed_at.is_none());
    writer.open();
    settle(&mut jobs, |jobs| !jobs.row_settling(row_id, Instant::now()));
    assert!(queue.queued_prompt(row_id).unwrap().unwrap().processed_at.is_some());

    // A refused terminal stamp is deferred, and the row is held meanwhile.
    let other = enqueue(&cas_dir, "worker-a", "dropped");
    jobs.close_lanes_for_test();
    jobs.stamp(&cas_dir, other, "worker-a", QueueStamp::Dropped { detail: None });
    assert!(jobs.row_settling(other, Instant::now()));
    assert!(
        !jobs.row_settling(other, Instant::now() + SETTLING_DEFERRED_HOLD),
        "the hold ends after the deferred write had time to land"
    );
}

/// cas-4272 review M1: a job that finished but whose result is not collected
/// yet stays outstanding; when its requeued rerun is then dropped, the drop
/// is attributed to the rerun's own generation, and nothing is lost.
#[test]
pub fn a_drop_after_a_finished_uncollected_job_is_attributed_by_generation() {
    let writer = TestWriter::start(false);
    let mut jobs = QueueJobs::start_with_capacity(
        LaneWiring {
            reader: None,
            writer: Arc::new(SharedWriter(Arc::clone(&writer))),
        },
        1,
    );
    let probe = "WorkerHealthProbe:worker-a";
    // g10 runs and blocks; g11 coalesces as its rerun.
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    jobs.submit_external(refresh_spec("WorkerHealthProbe", probe, Lane::Blocking, 10), move || {
        let _ = started_tx.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv();
        Box::new(10_u64)
    });
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    // g11 is the rerun; it blocks too, so it is still queued when dropped.
    let (release_rerun, rerun_held) = mpsc::channel::<()>();
    let rerun_held = Mutex::new(rerun_held);
    assert_eq!(
        jobs.submit_external(refresh_spec("WorkerHealthProbe", probe, Lane::Blocking, 11), move || {
            let _ = rerun_held.lock().unwrap().recv();
            Box::new(11_u64)
        }),
        super::super::jobs::Submitted::Coalesced { replaced_generation: None }
    );
    // A second busy job queues behind, so g11 requeues behind it when g10
    // finishes; then g10's result is NOT collected (no apply yet).
    let (release_busy, busy_held) = mpsc::channel::<()>();
    let busy_held = Mutex::new(busy_held);
    jobs.submit_external(refresh_spec("Busy", "busy", Lane::Blocking, 20), move || {
        let _ = busy_held.lock().unwrap().recv();
        Box::new(())
    });
    release.send(()).unwrap();
    // Wait until g10 finished and released its key (g11 requeued): the lane
    // is now running "busy" or holding it, with g11 queued.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stats = match &jobs.exec {
            Exec::Lanes(runtime) => runtime.lane_stats(Lane::Blocking),
            Exec::Inline(_) => unreachable!(),
        };
        if stats.running.as_ref().is_some_and(|running| running.key == "busy") {
            break;
        }
        assert!(Instant::now() < deadline, "busy never started: {stats:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
    // A full-lane submit now drops the queued g11 (no rerun left behind it).
    let dropped = jobs.submit_external(refresh_spec("ReminderScan", "ReminderScan", Lane::Blocking, 30), || {
        Box::new(())
    });
    assert!(
        matches!(
            &dropped,
            super::super::jobs::Submitted::QueuedDroppedOldest { dropped_key, dropped_generation: 11, key_still_queued: false }
                if dropped_key == probe
        ),
        "{dropped:?}"
    );
    release_busy.send(()).unwrap();
    drop(release_rerun);
    let mut done = Vec::new();
    settle(&mut jobs, |jobs| {
        done.extend(jobs.take_external_completions());
        done.iter().any(|result| result.key == "ReminderScan")
            && done.iter().filter(|result| result.key == probe).count() == 2
    });
    let probe_results: Vec<(u64, bool)> = done
        .iter()
        .filter(|result| result.key == probe)
        .map(|result| (result.generation, matches!(result.outcome, Ok(ExternalOutcome::Dropped))))
        .collect();
    assert!(probe_results.contains(&(10, false)), "g10's Done is delivered: {probe_results:?}");
    assert!(probe_results.contains(&(11, true)), "g11's drop is reported as g11: {probe_results:?}");
    assert!(jobs.job_owners.get(probe).is_none(), "nothing is left outstanding for the key");
}

/// cas-b355 (soundwave gabber, Nov 20): QueueSelect held the store writer up
/// to 4.1 s while it read its rows' facts. With a 500-row queue and a facts
/// read stuck (git, held at its trace FIFO), the writer stays free and no
/// QueueSelect write holds it for 1 s.
#[test]
pub fn queue_select_reads_row_facts_off_the_store_writer_cas_b355() {
    let (root, cas_dir) = project();
    assert!(crate::bounded_process::Command::new("git").args(["init", "--quiet"]).current_dir(root.path())
        .status().unwrap().success());
    let sha = "a".repeat(40);
    enqueue(&cas_dir, "lead", &format!("<cas-merge-request>{{\"task_id\":\"cas-held\",\"branch_tip\":\"{sha}\",\"target_branch\":\"main\",\"target_branch_tip\":\"{sha}\"}}</cas-merge-request>"));
    for n in 1..500 {
        enqueue(&cas_dir, "lead", &format!("queued message {n}"));
    }
    // Git opens its trace before it does anything; a FIFO nobody reads holds it there.
    let trace = tempfile::tempdir().unwrap();
    let fifo = trace.path().join("git.trace");
    assert!(crate::bounded_process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE", &fifo);
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    jobs.submit_select(request(&cas_dir), super::super::queue_and_events::run_queue_select);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !writer.ran().iter().any(|(label, _)| *label == QUEUE_SELECT_ROWS_HOP) {
        assert!(Instant::now() < deadline, "the selection never wrote");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (ran, probe) = mpsc::channel();
    assert!(SharedWriter(Arc::clone(&writer)).execute("probe", Box::new(move || {
        let _ = ran.send(());
    })));
    let free = probe.recv_timeout(Duration::from_secs(1)).is_ok();
    // Release every git for the rest of the test.
    let drain = fifo.clone();
    std::thread::spawn(move || {
        while let Ok(mut trace) = std::fs::File::open(&drain) {
            let _ = std::io::copy(&mut trace, &mut std::io::sink());
        }
    });
    settle(&mut jobs, |jobs| !jobs.select_in_flight());
    let held = writer.max_held(QUEUE_SELECT_ROWS_HOP).max(writer.max_held(QUEUE_SELECT_REPLIES_HOP));
    // The measurement, for the replay receipt (nextest hides passing output).
    let line = format!("cas-b355 QueueSelect max writer hold: {} ms (500 rows)\n", held.as_millis());
    eprint!("{line}");
    let _ = std::io::Write::write_all(&mut std::fs::OpenOptions::new().create(true).append(true)
        .open(std::env::temp_dir().join("cas-b355-writer-holds.log")).unwrap(), line.as_bytes());
    assert!(free, "a selection reading its rows' facts held the store writer");
    assert!(held < Duration::from_secs(1), "QueueSelect held the writer {held:?}");
}

/// cas-4272 review L3, cas-9594c: a queued Retry stamp holds its row out of
/// delivery without holding QueueSelect; a selection submitted before the
/// stamp landed skips the row.
#[test]
pub fn a_retry_stamp_holds_its_row_without_holding_selection() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "retry later");
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    jobs.stamp(
        &cas_dir,
        row_id,
        "worker-a",
        QueueStamp::Retry { reason: cas_store::PendingReason::GatedNotReady, detail: None },
    );
    assert!(jobs.row_settling(row_id, Instant::now()), "the row is held while its Retry is queued");
    jobs.submit_select(request(&cas_dir), super::super::queue_and_events::run_queue_select);
    assert!(jobs.select_in_flight(), "selection does not wait for the stamp");

    writer.open();
    settle(&mut jobs, |jobs| !jobs.select_in_flight() && !jobs.row_settling(row_id, Instant::now()));
    let selection = jobs.take_selection().unwrap();
    let since = selection.submitted_at.unwrap();
    assert!(jobs.stamped_since(row_id, since), "the Retry landed after this selection was submitted");
}

/// cas-4272 review L2: a stamp job that panics holds its row only for the
/// deferral window; a panicked settle never
/// lowers a hold it did not raise.
#[test]
pub fn a_panicked_stamp_job_holds_its_row_briefly() {
    let (_root, cas_dir) = project();
    let row_id = enqueue(&cas_dir, "worker-a", "panics");
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    inject_stamp_panics(&cas_dir, 1);
    jobs.stamp(&cas_dir, row_id, "worker-a", QueueStamp::Dropped { detail: None });
    settle(&mut jobs, |jobs| jobs.stamp_landed_at.contains_key(&row_id));
    let now = Instant::now();
    assert!(jobs.row_settling(row_id, now), "held while a deferred write could still land");
    assert!(!jobs.row_settling(row_id, now + SETTLING_DEFERRED_HOLD), "the hold expires");

    // A second stamp on the same row raises the count; a panicked settle on
    // that key must not lower it.
    let other = enqueue(&cas_dir, "worker-a", "settle panics");
    let cas = cas_dir.clone();
    let generation = match jobs
        .admit(other, "worker-a", Instant::now(), move || store_claim(&cas, other, "worker-a"))
        .unwrap()
    {
        Admission::Inject { generation } => generation,
        admission => panic!("{admission:?}"),
    };
    jobs.record_outcome(other, "worker-a", generation);
    jobs.settle_injects(&cas_dir);
    settle(&mut jobs, |jobs| !jobs.in_flight().holds_row(other));
    assert!(!jobs.row_settling(other, Instant::now()), "a settle raised no hold and lowers none");
}

/// cas-786a6 review L4: a claim that came back but whose row was never
/// delivered is released after the claim TTL.
#[test]
pub fn an_untaken_claim_is_released_after_its_ttl() {
    let (_root, cas_dir) = project();
    let row = enqueue(&cas_dir, "worker-a", "claimed, never delivered");
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    jobs.claim_for_inject(&cas_dir, "s", row, "worker-a", "worker-a");
    // The claim job's result is back (not just its write).
    settle(&mut jobs, |jobs| jobs.claim_resolved(&cas_dir, "s", row, "worker-a", "worker-a"));
    jobs.expire_claims(&cas_dir, Instant::now());
    assert!(claim_source(&cas_dir, row, "worker-a").is_some(), "held within the TTL");
    jobs.expire_claims(&cas_dir, Instant::now() + CLAIM_READY_TTL + Duration::from_millis(10));
    settle(&mut jobs, |_| claim_source(&cas_dir, row, "worker-a").is_none());
    assert!(!jobs.has_claim(row, "worker-a"));
}

/// cas-20f6 (cas_bc4d, cas_1e7e2 lane flakes): a directed batch waits in the
/// carry for its passenger's claim while a QueueSelect, whose writes run ahead
/// of queued claims, re-reads that passenger as an unclaimed lone row. The
/// fresh copy must not take the passenger's claim and submit it as its own
/// turn; the carried leader delivers the whole batch once.
#[test]
pub fn a_carried_batch_keeps_its_passenger_out_of_a_fresh_selection() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, cas_dir) = project();
    let mut sender = cas_types::Agent::new_with_role(
        "carried-batch-sender".into(), "worker-a".into(), cas_types::AgentRole::Worker,
    );
    sender.factory_session = Some("s".into());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&sender).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let [lead, passenger] = ["First field report", "Second field report"]
        .map(|text| {
            let id = queue.enqueue_urgent_with_outcome(
                &sender.name, "lead", text, Some("s"), None, None, false,
                Some(&cas_store::QueueOrigin::RegisteredAgent { agent_id: sender.id.clone() }),
            ).unwrap().id();
            queue.queued_prompt(id).unwrap().unwrap()
        });
    // Use the real selection/batching producer, with the debounce already due.
    rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap().execute(
        "UPDATE prompt_queue SET created_at=?1,next_attempt_at=?1",
        [(chrono::Utc::now() - chrono::Duration::seconds(301)).to_rfc3339()],
    ).unwrap();
    let mut initial = super::super::queue_and_events::run_queue_select(&request(&cas_dir), 1).unwrap();
    assert_eq!(initial.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [lead.id]);
    let facts = initial.facts.remove(&lead.id).unwrap();
    assert_eq!(facts.message_batch.iter().map(|row| row.id).collect::<Vec<_>>(), [passenger.id]);
    let mut delayed = QueueSelection {
        rows: facts.message_batch.clone(),
        facts: HashMap::from([(passenger.id, initial.facts.remove(&passenger.id).unwrap())]),
        ..initial
    };
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    for row in [&lead, &passenger] {
        assert!(!jobs.claim_resolved(&cas_dir, "s", row.id, "lead", "lead"));
    }
    jobs.carry_claimed_row(lead.clone(), facts);
    jobs.submit_select(request(&cas_dir), move |_, generation| {
        delayed.generation = generation;
        Ok(delayed)
    });
    settle(&mut jobs, |jobs| !jobs.select_in_flight());
    let selection = jobs.take_selection().unwrap();
    assert!(selection.rows.is_empty(), "the carry owns its passenger: {:?}",
        selection.rows.iter().map(|row| row.id).collect::<Vec<_>>());

    writer.open();
    settle(&mut jobs, |jobs| [&lead, &passenger].iter()
        .all(|row| jobs.claim_resolved(&cas_dir, "s", row.id, "lead", "lead")));
    let batch = jobs.take_selection().expect("the carried batch comes back");
    assert_eq!(batch.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [lead.id]);
    assert_eq!(batch.facts[&lead.id].message_batch.iter().map(|row| row.id).collect::<Vec<_>>(), [passenger.id]);
    for row in [&lead, &passenger] {
        assert!(matches!(jobs.claim_for_inject(&cas_dir, "s", row.id, "lead", "lead"),
            ClaimStep::Claimed(_)), "all batch tokens are ready before consuming the leader");
    }
}


#[test]
pub fn cas_afe0_settled_broadcast_member_retires_without_fabricating_a_handoff() {
    let (_root, cas_dir) = project();
    let row = enqueue(&cas_dir, "all_workers", "Shared work");
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    queue.acknowledge_for_recipients(row, &["worker-a".into()], None).unwrap();
    let settled = run_claim_for_inject(&cas_dir, "s", row, "worker-a", "all_workers", 1);
    assert_eq!(settled.outcome, ClaimOutcome::HandedOff);
    assert_eq!(queue.recipient_receipt(row, "worker-a").unwrap(), None);
    assert!(!queue.recipient_handed_off(row, "worker-a").unwrap());
    let peer = run_claim_for_inject(&cas_dir, "s", row, "worker-b", "all_workers", 1);
    assert!(matches!(peer.outcome, ClaimOutcome::Claimed(_)));
    assert!(queue.queued_prompt(row).unwrap().unwrap().acked_at.is_none());
}

/// cas-062b: an operator turn parked behind the operator's own pane draft is
/// published as held, so Commander says so instead of a silent queue; its
/// later delivery is published too. Other parks publish nothing.
#[test]
pub fn cas_062b_a_turn_parked_behind_the_pane_draft_publishes_its_hold() {
    let (_root, cas_dir) = project();
    let stamp = cas_store::OperatorStamp {
        operator: "Daniel".into(),
        device_id: "chrome".into(),
        device_label: "Chrome".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    let id = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .enqueue_operator_message("commander:Daniel@Chrome", "supervisor", "slide two", Some("s"),
            None, None, false, None, &stamp)
        .unwrap()
        .id();
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    let park = |detail: &str| QueueStamp::ParkBusy { detail: detail.into(), recheck_at: chrono::Utc::now() };
    jobs.stamp(&cas_dir, id, "supervisor", park("pane has not been silent long enough"));
    jobs.stamp(&cas_dir, id, "supervisor", park(super::super::queue_and_events::COMPOSER_HOLD_DETAIL));
    settle(&mut jobs, |jobs| !jobs.operator_messages.is_empty());
    let held = jobs.take_operator_messages();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!((held[0].state.as_str(), held[0].pane_hold.as_deref()),
        ("acknowledged", Some("Held: your pane draft is unsent")));
    jobs.stamp(&cas_dir, id, "supervisor", QueueStamp::TransportDelivered);
    settle(&mut jobs, |jobs| !jobs.operator_messages.is_empty());
    let delivered = jobs.take_operator_messages();
    assert_eq!((delivered[0].state.as_str(), delivered[0].pane_hold.as_deref()), ("delivered", None));
}

/// GH #2227: stamps the store writer has not reached at the flush deadline
/// refuse reexec, and the refusal names every one of them, past any short
/// list. Once the writer drains, the same runtime flushes.
#[tokio::test(flavor = "current_thread")]
pub async fn reexec_flush_refusal_names_writes_stuck_behind_the_store_writer_gh2227() {
    let (_root, cas_dir) = project();
    let rows: Vec<i64> = (0..10).map(|n| enqueue(&cas_dir, "kind-spider-76", &format!("row {n}"))).collect();
    let writer = TestWriter::start(true);
    let mut jobs = jobs_on(&writer);
    for row in &rows {
        jobs.stamp(&cas_dir, *row, "kind-spider-76", QueueStamp::Dropped { detail: None });
    }

    let error = jobs.flush_for_reexec(&cas_dir, Duration::from_millis(200)).await.unwrap_err();
    let unflushed = error.downcast_ref::<UnflushedJobs>().expect("a typed flush refusal");
    let key = |row: &i64| format!("QueueStamp:{row}:kind-spider-76");
    assert!(unflushed.running.iter().any(|job| job.lane == Lane::Write
        && job.kind == "QueueStamp" && job.key == key(&rows[0]) && job.waiting_for_writer), "{error}");
    let mut waiting: Vec<&str> = unflushed.waiting.iter().map(|job| job.key.as_str()).collect();
    waiting.sort_unstable();
    let mut expected: Vec<String> = rows[1..].iter().map(key).collect();
    expected.sort_unstable();
    assert_eq!(waiting, expected, "{error}");
    let text = error.to_string();
    for row in &rows {
        assert!(text.contains(&key(row)), "{text}");
    }

    writer.open();
    jobs.flush_for_reexec(&cas_dir, Duration::from_secs(5)).await.unwrap();

    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let gated = |released: &Arc<Mutex<std::sync::mpsc::Receiver<()>>>| {
        let released = Arc::clone(released);
        move || -> Box<dyn std::any::Any + Send> {
            let _ = released.lock().unwrap().recv_timeout(Duration::from_secs(30));
            Box::new(())
        }
    };
    let mut read = super::super::factory_jobs::delivery_read_spec(1);
    read.lane = Lane::External;
    let (started, running) = std::sync::mpsc::channel();
    let hold_delivery = gated(&released);
    jobs.submit_external(read.clone(), move || {
        started.send(()).unwrap();
        hold_delivery()
    });
    running.recv_timeout(Duration::from_secs(5)).unwrap();
    read.generation = 2;
    jobs.submit_external(read, || Box::new(()));
    let (retried, retry) = std::sync::mpsc::channel();
    let mut relays = super::super::relay_jobs::RelayJobs::default();
    assert!(relays.submit_verifier_launch_retry(&mut jobs, move || {
        retried.send(()).unwrap();
        super::super::relay_jobs::RelayOutput::ProbeWritten
    }));
    jobs.flush_for_reexec(&cas_dir, Duration::from_secs(5)).await.unwrap();
    retry.try_recv().unwrap();
    let probe = super::super::factory_jobs::worker_health_spec;
    jobs.submit_external(probe("slow-worker", "cas-1", 1), gated(&released));
    jobs.submit_external(probe("next-worker", "cas-2", 1), || Box::new(()));
    jobs.flush_for_reexec(&cas_dir, Duration::from_millis(200)).await.unwrap();
    drop(release);
}

/// GH #3012: the mirror scan held the single writer while it read transcripts, so assignments
/// waited behind it. A held read now leaves the writer free, a failed reply write is retried, and
/// each reply is delivered once.
#[test]
pub fn a_held_transcript_read_leaves_the_writer_free_and_loses_no_reply() {
    use super::super::commander_mirror::{scan_supervisor_replies, tests::TurnFixture};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut fixture = TurnFixture::new(cas_mux::SupervisorCli::Claude);
    std::fs::remove_file(fixture.root.join("config.toml")).unwrap();
    let agent = &mut fixture.agents[0];
    agent.role = cas_types::AgentRole::Supervisor;
    for suffix in ["cli", "account_dir"] {
        let value = agent.metadata.remove(&format!("worker_{suffix}")).unwrap();
        agent.metadata.insert(format!("supervisor_{suffix}"), value);
    }
    let turn = |id: &str| {
        let at = chrono::Utc::now().to_rfc3339();
        [serde_json::json!({"type":"user","promptId":id,"uuid":id,"timestamp":at,"message":{"content":format!("question {id}")}}),
            serde_json::json!({"type":"assistant","timestamp":at,"message":{"role":"assistant","stop_reason":"end_turn",
                "content":[{"type":"text","text":format!("Answer {id}")}]}})]
    };
    let root = fixture.root.clone();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let replies = || db.prepare("SELECT json_extract(prompt, '$.message') FROM prompt_queue WHERE target = 'operator' ORDER BY id")
        .unwrap().query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    let scan = |jobs: &mut QueueJobs, hook: Option<Box<dyn FnOnce(&Path) + Send>>| {
        let (root, project, agents) = (root.clone(), fixture.temp.path().to_owned(), fixture.agents.clone());
        jobs.submit_mirror_scan(move |state| {
            state.turns.before_read = hook;
            let queue = job_thread_prompt_queue(&root).unwrap();
            scan_supervisor_replies(&root, &project, "factory-1", queue.as_ref(), &agents, state);
        });
    };

    fixture.append(&turn("first"));
    db.execute_batch("CREATE TRIGGER reply_down BEFORE INSERT ON prompt_queue WHEN NEW.target = 'operator'
        BEGIN SELECT RAISE(ABORT, 'store unavailable'); END").unwrap();
    let (reading_tx, reading) = mpsc::channel::<()>();
    let (release, held) = mpsc::channel::<()>();
    scan(&mut jobs, Some(Box::new(move |_| {
        reading_tx.send(()).unwrap();
        let _ = held.recv();
    })));
    reading.recv_timeout(Duration::from_secs(10)).unwrap();
    let assigned = root.clone();
    jobs.submit_external(refresh_spec("AssignmentWrite", "AssignmentWrite", Lane::Write, 1), move || {
        Box::new(enqueue(&assigned, "worker-a", "assignment"))
    });
    settle(&mut jobs, |jobs| !jobs.take_external_completions().is_empty());
    assert!(jobs.mirror_in_flight, "the assignment landed while the transcript read was still held");
    release.send(()).unwrap();
    settle(&mut jobs, |jobs| !jobs.mirror_in_flight);
    assert!(replies().is_empty(), "the reply write failed");

    db.execute_batch("DROP TRIGGER reply_down").unwrap();
    scan(&mut jobs, None);
    settle(&mut jobs, |jobs| !jobs.mirror_in_flight);
    assert_eq!(replies(), ["Answer first"], "an unchanged transcript is read again after a failed write");
    fixture.append(&turn("second"));
    for _ in 0..2 {
        scan(&mut jobs, None);
        settle(&mut jobs, |jobs| !jobs.mirror_in_flight);
    }
    assert_eq!(replies(), ["Answer first", "Answer second"]);
    let mirrored: Vec<_> = writer.ran().into_iter().filter(|(label, _)| *label == "MirrorWrite").collect();
    assert!(!mirrored.is_empty() && mirrored.iter().all(|(_, thread)| thread == "test-store-writer"), "{mirrored:?}");
}
