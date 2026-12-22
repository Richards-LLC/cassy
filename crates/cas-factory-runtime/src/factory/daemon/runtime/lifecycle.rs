use crate::factory::daemon::mcp_hooks::mcp;
use crate::factory::daemon::imports::*;
use std::path::Path;

static HOST: crate::host_slot::Slot<dyn DaemonLifecycleHooks> = std::sync::OnceLock::new();

pub fn install<H: DaemonLifecycleHooks + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn DaemonLifecycleHooks, std::any::TypeId::of::<H>());
}

pub fn lifecycle_host() -> &'static dyn DaemonLifecycleHooks {
    crate::host_slot::get(&HOST).expect("Cassy daemon lifecycle host is not installed")
}

pub trait DaemonLifecycleHooks: Send + Sync {
    fn idle_supervisor_name(&self, root: &Path, session: Option<&str>) -> String;
}

#[cfg(any(test, feature = "test-support"))]
static TEST_HOST: crate::host_slot::Slot<dyn DaemonLifecycleTestHooks> = std::sync::OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
pub fn install_test_hooks<H: DaemonLifecycleTestHooks + 'static>(host: &'static H) {
    crate::host_slot::install(&TEST_HOST, host as &'static dyn DaemonLifecycleTestHooks, std::any::TypeId::of::<H>());
}

#[cfg(any(test, feature = "test-support"))]
pub fn lifecycle_test_hooks() -> &'static dyn DaemonLifecycleTestHooks {
    crate::host_slot::get(&TEST_HOST).expect("Cassy daemon lifecycle test host is not installed")
}

/// Exercise the application's real handlers and parser in daemon integration tests.
#[cfg(any(test, feature = "test-support"))]
pub trait DaemonLifecycleTestHooks: Send + Sync {
    fn verifier_factory_request_timeout(&self) -> Duration;

    /// Parse `argv` with the application's command-line parser.
    fn parse_cli(&self, argv: Vec<std::ffi::OsString>) -> Result<(), String>;
    /// The remote scope that admits `message`, rendered with `Debug`.
    fn required_scope(&self, message: &crate::factory::ClientMessage) -> Option<String>;
    fn grok_usage(&self, home: &Path) -> crate::account_registry::usage::AccountUsage;
    fn read_hold(
        &self,
        store: &dyn cas_store::TaskStore,
        id: &str,
    ) -> Result<Option<cas_types::TaskBlockedHold>, String>;
    fn retire_dead_worker_for_shutdown(
        &self,
        root: &Path,
        name: &str,
        session: Option<&str>,
    ) -> crate::Result<Option<usize>>;
    fn record_close_refusal(
        &self,
        root: &Path,
        id: &str,
        result: &Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
    ) -> anyhow::Result<()>;
    fn publish_test_review<'a>(
        &'a self,
        root: &'a Path,
        task_id: &'a str,
        supervisor_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + 'a>>;
    /// The task tools acting as `agent_id` in the store at `root`.
    fn task_tools(&self, root: &Path, agent_id: String) -> Box<dyn LifecycleTestTools>;
}

/// One registered caller's task tools; requests are the tools' JSON arguments.
#[cfg(any(test, feature = "test-support"))]
pub trait LifecycleTestTools {
    fn task_close(
        &self,
        request: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = super::test_mcp_hooks::ToolResult> + '_>>;
    fn factory(
        &self,
        request: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = super::test_mcp_hooks::ToolResult> + '_>>;
    fn task(
        &self,
        request: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = super::test_mcp_hooks::ToolResult> + '_>>;
}

impl FactoryDaemon {
    /// Run the daemon main loop with TUI rendering.
    pub async fn run(&mut self) -> anyhow::Result<()> {
        #[cfg(unix)]
        let _signals = super::super::process::shutdown_on_signals(Arc::clone(&self.shutdown))?;
        crate::factory_build_memory::protect_interactive_memory();
        // Backstop for every entry path: a gone client must not kill the
        // daemon (cas-5918). The process entry points set it earlier.
        crate::server_signals::ignore_sigpipe_for_server();
        self.run_loop().await
    }
}

/// The daemon's refresh tick: reminders and GitHub watcher results are
/// handled at this cadence.
pub(super) const DAEMON_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Stable identity for one alarm episode, independent of delivery retries.
/// Session scope belongs to the caller's outer key. Tuple encoding prevents
/// separators inside a kind or subject from aliasing a different episode.
pub fn attention_episode_key(
    kind: &str,
    subject: &str,
    episode_start: chrono::DateTime<chrono::Utc>,
) -> String {
    serde_json::json!([kind, subject, episode_start.to_rfc3339()]).to_string()
}

/// Route only typed routine nudges through the durable lane. The fallback
/// baseline is durable task state (or a fixed unknown baseline), never retry time.
/// With no baseline, UNIX_EPOCH coalesces unknown episodes for this worker/task/session
/// until a durable baseline becomes available.
fn enqueue_stall_nudge_prompt(
    cas_dir: &std::path::Path,
    session: &str,
    prompt: &crate::factory::director::Prompt,
    episode_start: Option<chrono::DateTime<chrono::Utc>>,
) -> anyhow::Result<Option<i64>> {
    let Some(task_id) = prompt.stall_nudge_task.as_deref() else { return Ok(None); };
    if mcp().route_held_no_delivery_close(cas_dir, task_id)? {
        return Ok(None);
    }
    let start = episode_start.unwrap_or_else(|| {
        let fallback = crate::store::open_task_store_local(cas_dir).ok()
            .and_then(|store| store.get(task_id).ok()).map(|task| task.updated_at)
            .unwrap_or(chrono::DateTime::UNIX_EPOCH);
        tracing::warn!(worker = %prompt.target, task_id, %fallback,
            "stall nudge missing episode baseline; using durable fallback");
        fallback
    });
    super::delivery::enqueue_worker_stall_nudge(cas_dir, session, &prompt.target, task_id,
        &prompt.text, start).map(Some)
}

/// Persist one worker-health incident and hand it to the supervisor's durable
/// prompt queue. The detector has already debounced the episode and the event
/// has already been delivery-revalidated when this runs.
#[cfg(any(test, feature = "test-support"))]
fn enqueue_worker_attention_relay(
    cas_dir: &std::path::Path,
    event: &crate::factory::director::DirectorEvent,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_for_episode(cas_dir, event, Some(chrono::DateTime::UNIX_EPOCH))
}

/// cas-7456 (GH #1302 D): the supervisor has left its idle page unanswered
/// past [`SUPERVISOR_IDLE_OPERATOR_PAGE_SECS`] while work waits, so the
/// operator hears it too. The tracker asks on every such wake; this records
/// one durable operator turn per silence `episode` (the supervisor's last
/// activity), so the stored row is the "already paged" mark (cas-b080).
///
/// [`SUPERVISOR_IDLE_OPERATOR_PAGE_SECS`]: crate::factory::director::SUPERVISOR_IDLE_OPERATOR_PAGE_SECS
// gate[W-04 watchdog]: Supervisor-idle operator page
fn page_operator_for_idle_supervisor(
    cas_dir: &std::path::Path,
    next_step: &crate::factory::director::SupervisorActionableState,
    episode: chrono::DateTime<chrono::Utc>,
) {
    let session = std::env::var("CAS_FACTORY_SESSION").unwrap_or_default();
    let supervisor = lifecycle_host().idle_supervisor_name(
        cas_dir, (!session.is_empty()).then_some(session.as_str()),
    );
    let hours = crate::factory::director::SUPERVISOR_IDLE_OPERATOR_PAGE_SECS / 3600;
    let summary = format!("Supervisor {supervisor} idle {hours}h+ with work waiting");
    let message = format!(
        "Cassy has recorded no MCP calls from supervisor {supervisor} for at least {hours} hours. Work is waiting.\n{}\nType in its pane to wake it, or take the work over.",
        next_step.next_step_text()
    );
    record_operator_page(
        cas_dir,
        "supervisor-idle-watchdog",
        &summary,
        message,
        &format!("supervisor-idle-page:{session}:{}", episode.to_rfc3339()),
    );
}

/// One durable, deduped blocker turn to the operator (Commander and the
/// operator route), stamped by the daemon. Shared by the supervisor-idle page
/// (cas-7456) and the progress watchdog (cas-ddae); `dedupe_key` names the
/// episode, so a repeat for the same episode records nothing. Returns whether
/// the turn is recorded (a duplicate counts).
pub(super) fn record_operator_page(
    cas_dir: &std::path::Path,
    source: &str,
    summary: &str,
    message: String,
    dedupe_key: &str,
) -> bool {
    let session = std::env::var("CAS_FACTORY_SESSION").unwrap_or_default();
    record_session_operator_page(cas_dir, &session, source, summary, message, dedupe_key)
}

/// [`record_operator_page`] for a caller that knows its factory session.
pub(super) fn record_session_operator_page(
    cas_dir: &std::path::Path,
    session: &str,
    source: &str,
    summary: &str,
    message: String,
    dedupe_key: &str,
) -> bool {
    let Ok(queue) = crate::store::open_prompt_queue_store(cas_dir) else {
        tracing::warn!(source, "prompt queue unavailable; operator page skipped");
        return false;
    };
    let payload = match serde_json::to_string(&crate::factory::OperatorReplyPayload {
        answered_ids: Vec::new(),
        schema_version: 2,
        reply_to: None,
        message,
        summary: summary.to_string(),
        device_id: "*".to_string(),
        operator_label: None,
        kind: crate::factory::OperatorTurnKind::Blocker,
        options: Vec::new(),
        attachments: Vec::new(),
        reply_to_session: None,
        task_id: None,
    }) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(%error, source, "failed to encode the operator page");
            return false;
        }
    };
    if let Err(error) = queue.record_operator_turn(&cas_store::OperatorTurn {
        source,
        target: "operator",
        prompt: &payload,
        factory_session: (!session.is_empty()).then_some(session),
        metadata: cas_store::OperatorTurnMetadata {
            summary: Some(summary),
            priority: Some(cas_store::NotificationPriority::High),
            origin: Some(&cas_store::QueueOrigin::Daemon),
            kind: Some("blocker"),
            dedupe_key: Some(dedupe_key),
            ..Default::default()
        },
    }) {
        tracing::warn!(%error, source, "failed to record the operator page");
        return false;
    }
    true
}

mod attention_relays;
mod daemon_loop;
mod delivery_ci;
mod director_delivery;
mod verification_dispatches;

#[cfg(any(test, feature = "test-support"))]
pub mod stall_nudge_routing_rework_tests;

use attention_relays::{
    delivery_relay_factory_session, enqueue_worker_attention_relay_detail, relay_delivery_events,
    worker_attention_relay_key,
};
#[cfg(any(test, feature = "test-support"))]
use attention_relays::enqueue_worker_attention_relay_for_episode;
pub use attention_relays::idle_wake_blocked;
pub(super) use attention_relays::{
    FoldedRelayAttempt, WorkerAttentionRelayOutcome, enqueue_blocked_pty_write_relay,
    enqueue_folded_worker_deaths_relay, enqueue_supervisor_unread_relay,
    enqueue_usage_limit_relay, enqueue_worker_approval_pending_relay,
    enqueue_worker_attention_relay_detail_with_key, enqueue_worker_delivery_stalled_relay,
    enqueue_worker_mcp_disconnect_relay, enqueue_worker_turn_refused_relay, inject_fold_copy_prompt,
    redrive_folded_worker_deaths_relay,
};
#[cfg(any(test, feature = "test-support"))]
pub(super) use {attention_relays::enqueue_correlated_worker_deaths_relay, delivery_ci::persist_ci_watch_results};
#[cfg(any(test, feature = "test-support"))]
use daemon_loop::persist_communication_session_summary;
pub use delivery_ci::apply_delivery_pr_observation;
pub(super) use delivery_ci::{
    MergeQueueExit, enqueue_merge_queue_ejection_relay, enqueue_pr_lane_failure_relay,
};
#[cfg(any(test, feature = "test-support"))]
use delivery_ci::{enqueue_delivery_pr_merged_wake, relay_delivery_pr_merge_timeouts};
pub use verification_dispatches::{
    DISPATCH_CEILING, DISPATCH_EXTENSION, DISPATCH_EXTENSION_LEAD,
};
pub(super) use verification_dispatches::{
    escalate_expired_verification_dispatches, launch_unlaunched_verification_dispatches,
};

#[cfg(any(test, feature = "test-support"))]
pub mod worker_attention_tests {
    use super::*;
    use cas_types::{Agent, AgentRole, AgentStatus};

    pub(crate) fn deliver_stall(cas_dir: &std::path::Path, event: &crate::factory::director::DirectorEvent) {
        assert!(matches!(
            enqueue_worker_attention_relay(cas_dir, event),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
    }

    fn register_supervisor(cas_dir: &std::path::Path, session: &str) {
        let agents = crate::store::open_agent_store(cas_dir).unwrap();
        let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
        supervisor.role = AgentRole::Supervisor;
        supervisor.status = AgentStatus::Active;
        supervisor.factory_session = Some(session.to_string());
        agents.register(&supervisor).unwrap();
    }

    pub(in super::super) fn record_bound_rejection(root: &std::path::Path, task_id: &str, verdict_id: &str) {
        record_bound_verdict(root, task_id, verdict_id, cas_types::VerificationStatus::Rejected);
    }

    fn record_bound_verdict(root: &std::path::Path, task_id: &str, verdict_id: &str, status: cas_types::VerificationStatus) {
        let owner = "supervisor-id";
        let dispatch = cas_store::create_verification_dispatch_bound(
            root, task_id, owner, owner, &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::new(verdict_id.into(), task_id.into());
        verdict.status = status;
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.into());
        verdict.issuer_agent_id = Some(owner.into());
        verdict.dispatch_id = Some(dispatch.id.clone());
        let connection = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let mut connection = connection.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        cas_store::add_verification_with_conn(&transaction, &verdict).unwrap();
        assert!(cas_store::resolve_verification_dispatch_with_conn(
            &transaction, &dispatch.id, owner, None, true,
        ).unwrap().is_some());
        transaction.commit().unwrap();
    }

    /// cas-b1a5: every worker-attention kind the daemon relays wakes the
    /// supervisor through the gate. The kinds come from the one list in
    /// cas_types; the relay writer debug-asserts its kind is in it, so a new
    /// producer that skips the list trips its own tests, and an undeclared kind
    /// is refused here.
    // app-test #[test]
    pub fn every_declared_attention_kind_wakes_the_supervisor_through_the_gate() {
        use super::super::queue_and_events::{SupervisorWakeClass, WakeSender};
        let source = "lifecycle-wake:worker-attention:42";
        let relay = |kind: &str| {
            format!("<worker-attention kind=\"{kind}\" worker=\"calm-owl\" task_id=\"cas-1\" notification_id=\"42\">\nbody\n</worker-attention>")
        };
        for &kind in cas_types::SUPERVISOR_WAKE_ATTENTION_KINDS {
            assert_eq!(
                FactoryDaemon::supervisor_wake_class(&WakeSender::Daemon, "supervisor", source, &relay(kind)),
                Some(SupervisorWakeClass::Lifecycle),
                "{kind}"
            );
        }
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(&WakeSender::Daemon, "supervisor", source, &relay("an_undeclared_kind")),
            None
        );
    }

    // app-test #[test]
    pub fn ct2_p2_second_idle_episode_relays() {
        use crate::factory::director::{
            AgentSummary, DirectorData, DirectorEvent, DirectorEventDetector,
        };
        let _env =
            crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "ct2-idle")]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "ct2-idle");
        let now = chrono::Utc::now();
        let tick = std::time::Instant::now();
        let mut data = DirectorData {
            ready_tasks: vec![],
            in_progress_tasks: vec![],
            epic_tasks: vec![],
            agents: vec![AgentSummary {
                id: "worker-id".into(),
                name: "gold-fox".into(),
                status: AgentStatus::Active,
                registered_at: now - chrono::Duration::minutes(10),
                current_task: Some("cas-work".into()),
                latest_activity: None,
                last_heartbeat: None,
                pending_messages: 0,
                pending_supervisor_messages: 0,
                latest_supervisor_message_at: None,
                active_lease: None,
                effort: None,
                qa_reviewer_between_rounds: false,
            }],
            activity: vec![],
            agent_id_to_name: [("worker-id".into(), "gold-fox".into())]
                .into_iter()
                .collect(),
            changes: vec![],
            git_loaded: true,
            reminders: vec![],
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
            merge_pipeline_states: Default::default(),
        };
        let mut detector = DirectorEventDetector::new(vec!["gold-fox".into()], "supervisor".into());
        detector.initialize(&data);
        let mut starts = vec![];
        for episode in 0..2 {
            data.agents[0].current_task = None;
            let mut idle = None;
            for offset in 0..2 {
                let seconds = episode * 600 + offset;
                let events = detector.detect_changes_at(
                    &data,
                    None,
                    tick + Duration::from_secs(seconds),
                    now + chrono::Duration::seconds(seconds as i64),
                );
                idle = events
                    .into_iter()
                    .find(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
                    .or(idle);
            }
            let event = idle.expect("sustained idle emits after debounce");
            let start = detector
                .worker_attention_episode_start(&event)
                .expect("idle episode start");
            starts.push(start);
            let first = enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(start));
            let duplicate =
                enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(start));
            assert!(matches!(
                first,
                WorkerAttentionRelayOutcome::Persisted { .. }
            ));
            assert_eq!(first, duplicate, "same episode must dedupe");
            data.agents[0].current_task = Some("cas-work".into());
            detector.detect_changes_at(
                &data,
                None,
                tick + Duration::from_secs(episode * 600 + 10),
                now + chrono::Duration::seconds((episode * 600 + 10) as i64),
            );
        }
        assert_ne!(starts[0], starts[1]);
        let notifications = crate::store::open_supervisor_queue_store(&cas_dir)
            .unwrap()
            .peek("supervisor-id", 10)
            .unwrap();
        assert_eq!(
            notifications.len(),
            2,
            "the second idle episode must produce a second durable relay"
        );
        let prompts = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(
            prompts.len(),
            2,
            "each episode reaches the real supervisor lane once"
        );
    }

    // app-test #[test]
    pub fn idle_factory_wake_waits_for_a_free_worker_slot_cas_47d4() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "idle-factory");
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "idle-factory");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut live = Agent::new("other-id".into(), "other-worker".into());
        live.role = AgentRole::Worker;
        live.pid = Some(std::process::id());
        agents.register(&live).unwrap();
        let set_project_cap = |cap| {
            let mut config = crate::config::Config::load(&cas_dir).unwrap();
            config.factory.get_or_insert_with(Default::default).max_workers = Some(cap);
            config.save(&cas_dir).unwrap();
        };
        let event = crate::factory::director::DirectorEvent::SupervisorStalled {
            next_step: crate::factory::director::SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-ready".into()], crown_holder: None },
            occurrence: chrono::Utc::now().to_rfc3339(),
            actionable_idle_secs: 600,
            operator_page_episode: None,
        };
        let relay = || enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(chrono::Utc::now()));

        set_project_cap(1);
        assert_eq!(relay(), WorkerAttentionRelayOutcome::NotApplicable);
        set_project_cap(2);
        assert!(matches!(relay(), WorkerAttentionRelayOutcome::Persisted { .. }));

        // cas-979c: the store-worker relay is the last place a wake can drop.
        // A dropped one raises the flag the loop drains to release the key the
        // tracker recorded, so the set wakes again one interval later; a
        // delivered one raises nothing and keeps its key.
        use crate::factory::director::{SupervisorActionableState, SupervisorStallDetector, SupervisorStallTracker};
        let now = chrono::Utc::now();
        let silent = Some(now - chrono::Duration::seconds(3600));
        let wake = |tracker: &mut SupervisorStallTracker, at: i64| {
            let idle = SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-ready".into()], crown_holder: None };
            tracker.observe(Some(idle), silent, false, now + chrono::Duration::seconds(at), 600).wake.is_some()
        };
        let dropped = std::sync::atomic::AtomicBool::new(false);
        let relayed = [(event.clone(), Some(now))];
        let mut tracker = SupervisorStallTracker::default();
        assert!(!wake(&mut tracker, 0));
        assert!(wake(&mut tracker, 600));
        set_project_cap(1);
        relay_delivery_events(&cas_dir, &relayed, &dropped);
        assert!(dropped.swap(false, std::sync::atomic::Ordering::AcqRel), "the relay dropped the wake");
        assert!(tracker.release_undelivered_idle_wake());
        assert!(!wake(&mut tracker, 700), "the retry waits one interval");
        assert!(wake(&mut tracker, 1200), "the dropped wake is retried");
        set_project_cap(2);
        relay_delivery_events(&cas_dir, &relayed, &dropped);
        assert!(!dropped.load(std::sync::atomic::Ordering::Acquire), "a delivered wake raises nothing");
        assert!(!wake(&mut tracker, 1800), "a delivered wake keeps its key");
    }

    // app-test #[test]
    pub fn ct2_p2_stall_episodes_relay_once_per_worker_task_cas_3e412() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "ct2-stall")]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "ct2-stall");
        let start = chrono::Utc::now();
        let stalled = |task_id: &str| crate::factory::director::DirectorEvent::WorkerStalled {
            worker: "gold-fox".into(), task_id: task_id.into(), elapsed_secs: 600, escalate: true,
        };
        let event = stalled("cas-same-task");
        for epoch in [start, start + chrono::Duration::minutes(10)] {
            let sent = enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(epoch));
            let retry = enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(epoch));
            assert!(matches!(sent, WorkerAttentionRelayOutcome::Persisted { .. }));
            assert_eq!(sent, retry);
        }
        let queue = crate::store::open_supervisor_queue_store(&cas_dir).unwrap();
        // cas-3e412 row 9: a second stall episode on the same task is the same alarm.
        assert_eq!(queue.peek("supervisor-id", 10).unwrap().len(), 1);
        assert_eq!(enqueue_worker_attention_relay_for_episode(&cas_dir, &event, None), WorkerAttentionRelayOutcome::Pending);
        let next = enqueue_worker_attention_relay_for_episode(&cas_dir, &stalled("cas-next-task"), Some(start));
        assert!(matches!(next, WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(queue.peek("supervisor-id", 10).unwrap().len(), 2);
        assert_ne!(attention_episode_key("a:b", "c", start), attention_episode_key("a", "b:c", start));
    }

    // app-test #[test]
    pub fn held_artifact_close_replaces_repeat_worker_stall_wakes() {
        use super::super::queue_and_events::{SupervisorWakeClass, WakeSender};
        use cas_types::{NoDeliveryCloseIntent, Task, TaskStatus, Verification, VerificationProvenance, VerificationStatus};

        let session = "artifact-close";
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", session)]);
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&root, session);
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task = Task::new("cas-artifact".into(), "Collect platform proof".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("gold-fox".into());
        tasks.add(&task).unwrap();
        let start = chrono::Utc::now();
        let dispatch = cas_store::create_verification_dispatch(
            &root, &task.id, "gold-fox", "supervisor-id", start + chrono::Duration::minutes(10),
        ).unwrap();
        task.deliverables.no_delivery_close_intent = Some(NoDeliveryCloseIntent {
            dispatch_id: dispatch.id.clone(), reason: "Platform proof".into(),
            assignee: task.assignee.clone(), no_code_proof: None,
        });
        task.notes = format!("CASSY NO-DELIVERY CLOSE HELD on dispatch {}: [G-113]", dispatch.id);
        tasks.update(&task).unwrap();
        let event = crate::factory::director::DirectorEvent::WorkerStalled {
            worker: "gold-fox".into(), task_id: task.id.clone(), elapsed_secs: 991, escalate: true,
        };
        assert!(matches!(enqueue_worker_attention_relay_for_episode(&root, &event, Some(start)),
            WorkerAttentionRelayOutcome::Persisted { .. }));

        let mut verdict = Verification::new("ver-artifact".into(), task.id.clone());
        verdict.status = VerificationStatus::Approved;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("supervisor-id".into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        let connection = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let mut connection = connection.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        cas_store::add_verification_with_conn(&transaction, &verdict).unwrap();
        assert!(cas_store::resolve_verification_dispatch_with_conn(
            &transaction, &dispatch.id, "supervisor-id", None, true,
        ).unwrap().is_some());
        transaction.commit().unwrap();
        drop(connection);

        let nudge = crate::factory::director::Prompt {
            merge_ready: false, merge_alert: None,
            target: "gold-fox".into(), text: "quiet".into(), stall_nudge_task: Some(task.id.clone()),
            retract_worker: None, retract_task: None, retract_epic: None,
            drop_if_worker_assigned: None, durable_retry: true,
        };
        for minutes in [10, 20] {
            let epoch = Some(start + chrono::Duration::minutes(minutes));
            assert_eq!(enqueue_stall_nudge_prompt(&root, session, &nudge, epoch).unwrap(), None);
            enqueue_worker_attention_relay_for_episode(&root, &event, epoch);
        }
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 2);
        let close = rows.iter().find(|row| row.summary.as_deref() == Some("verification_close_recovery")).unwrap();
        assert_eq!(close.target, "supervisor");
        assert_eq!(close.factory_session.as_deref(), Some(session));
        let sender = FactoryDaemon::wake_sender_from_origin(close.origin.as_ref(), None);
        assert_eq!(FactoryDaemon::supervisor_wake_class(&sender, "supervisor", &close.source, &close.prompt),
            Some(SupervisorWakeClass::Blocker));
        assert_eq!(FactoryDaemon::supervisor_wake_class(&WakeSender::Unattributed, "supervisor", &close.source, &close.prompt), None);
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap().id, verdict.id);
    }

    fn assert_recovery_class_requires_daemon(row: &cas_store::QueuedPrompt) {
        use super::super::queue_and_events::{PaneWakeState, SupervisorWakeClass, ToolCallEvidence, WakeSender};
        use crate::factory::director::{AgentSummary, DirectorData};
        let now = chrono::Utc::now();
        let data = DirectorData {
            ready_tasks: vec![],
            in_progress_tasks: vec![],
            epic_tasks: vec![],
            agents: vec![AgentSummary {
                id: "supervisor-id".into(),
                name: "supervisor".into(),
                status: AgentStatus::Idle,
                registered_at: now,
                current_task: None,
                latest_activity: None,
                last_heartbeat: None,
                pending_messages: 0,
                pending_supervisor_messages: 0,
                latest_supervisor_message_at: None,
                active_lease: None,
                effort: None,
                qa_reviewer_between_rounds: false,
            }],
            activity: vec![],
            agent_id_to_name: HashMap::new(),
            changes: vec![],
            git_loaded: true,
            reminders: vec![],
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
            merge_pipeline_states: Default::default(),
        };
        let pane = PaneWakeState {
            composer_dirty: false,
            ready_for_injection: true,
            silent_for: Some(std::time::Duration::from_secs(600)),
            tool_call: ToolCallEvidence::Idle,
        };
        let sender = FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None);
        let decision = FactoryDaemon::supervisor_wake_decision(
            &data,
            "supervisor",
            "supervisor",
            &sender,
            &row.source,
            &row.prompt,
            pane,
            now,
        );
        assert!(
            decision.allowed,
            "emitted recovery must wake: {} ({})",
            row.prompt, decision.reason
        );
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(&sender, "supervisor", &row.source, &row.prompt),
            Some(SupervisorWakeClass::Lifecycle),
        );
        for sender in [
            WakeSender::Unstamped,
            WakeSender::Unattributed,
            WakeSender::Unresolvable,
            WakeSender::Registered {
                role: AgentRole::Worker,
                name: "gold-fox".into(),
            },
        ] {
            let decision = FactoryDaemon::supervisor_wake_decision(
                &data,
                "supervisor",
                "supervisor",
                &sender,
                &row.source,
                &row.prompt,
                pane,
                now,
            );
            // An authenticated worker can send an ordinary directed message,
            // but quoting the relay cannot acquire the daemon's Lifecycle class.
            let expected = if matches!(sender, WakeSender::Registered { .. }) {
                Some(SupervisorWakeClass::DirectedMessage)
            } else { None };
            assert_eq!(
                FactoryDaemon::supervisor_wake_class(&sender, "supervisor", &row.source, &row.prompt),
                expected, "relay authority must follow the authenticated sender: {sender:?}",
            );
            assert_eq!(decision.allowed, expected.is_some(), "{sender:?}: {}", decision.reason);
        }
        for prompt in [
            format!("quoted text {}", row.prompt),
            "plain recovery instruction".into(),
        ] {
            assert!(
                !FactoryDaemon::supervisor_wake_decision(
                    &data,
                    "supervisor",
                    "supervisor",
                    &WakeSender::Daemon,
                    &row.source,
                    &prompt,
                    pane,
                    now,
                )
                .allowed,
                "free text must not wake"
            );
        }
    }

    // app-test #[test]
    pub fn gh_1163_delivery_stall_relays_coalesce_concurrent_messages_for_one_worker() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "worker-attention-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "worker-attention-test");
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-10T14:31:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (1190..1194)
                .map(|id| {
                    let cas_dir = &cas_dir;
                    scope.spawn(move || {
                        enqueue_worker_delivery_stalled_relay(cas_dir, "busy-codex", id, now)
                    })
                })
                .collect();
            for handle in handles {
                assert!(matches!(
                    handle.join().unwrap(),
                    WorkerAttentionRelayOutcome::Persisted { .. }
                ));
            }
        });
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        assert_eq!(
            queue.peek_all(20).unwrap().len(),
            1,
            "a burst of messages to the same worker is one incident"
        );
        assert!(matches!(
            enqueue_worker_delivery_stalled_relay(&cas_dir, "other-worker", 1200, now),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        assert_eq!(
            queue.peek_all(20).unwrap().len(),
            2,
            "workers retain separate incidents"
        );
        // A read/ack and reopening the stores do not reset the durable window.
        for row in queue.peek_all(20).unwrap() {
            queue.ack(row.id).unwrap();
            queue.mark_processed(row.id).unwrap();
        }
        assert!(matches!(
            enqueue_worker_delivery_stalled_relay(
                &cas_dir,
                "busy-codex",
                1201,
                now + chrono::Duration::seconds(10)
            ),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        assert_eq!(queue.peek_all(20).unwrap().len(), 0);
        assert!(matches!(
            enqueue_worker_delivery_stalled_relay(
                &cas_dir,
                "busy-codex",
                1202,
                now + chrono::Duration::minutes(5)
            ),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        assert_eq!(
            queue.peek_all(20).unwrap().len(),
            1,
            "a later window may report a new incident"
        );
    }

    /// cas-207e: a ready merge waiting on an actionable-idle supervisor wakes
    /// it as a blocker (Daemon-stamped cas-blocker envelope), not as routine.
    // app-test #[test]
    pub fn ready_merge_wakes_the_supervisor_as_a_blocker_cas_207e() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "ready-work-blocker-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "ready-work-blocker-test");
        let hold_path = cas_dir.join(cas_store::project_hold::STATE_FILE);
        std::fs::create_dir_all(hold_path.parent().unwrap()).unwrap();
        std::fs::write(&hold_path, r#"{"active":{"reason":"Review plan","operator":"fixture","set_at":"2026-11-03T14:00:00Z"},"history":[]}"#).unwrap();
        let held = enqueue_worker_attention_relay(&cas_dir,
            &crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step: crate::factory::director::SupervisorActionableState::MergeBranches {
                    branches: vec![("cas-ready".into(), "factory/calm-owl".into(), "tip".into())],
                }, occurrence: "held-episode".into(), actionable_idle_secs: 600,
                operator_page_episode: Some(chrono::Utc::now()),
            });
        assert!(matches!(held, WorkerAttentionRelayOutcome::NotApplicable));
        assert!(crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap().is_empty());
        std::fs::remove_file(hold_path).unwrap();
        let outcome = enqueue_worker_attention_relay(
            &cas_dir,
            &crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step: crate::factory::director::SupervisorActionableState::MergeBranches {
                    branches: vec![("cas-ready".into(), "factory/calm-owl".into(), "tip".into())],
                },
                occurrence: "episode-1".into(),
                actionable_idle_secs: 600,
                operator_page_episode: None,
            },
        );
        assert!(matches!(
            outcome,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        let rows = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].prompt.contains("cas-ready"));
        assert!(
            crate::prompt_revalidation::parse_blocker_envelope(&rows[0].prompt).is_some(),
            "{}",
            rows[0].prompt
        );
        assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    }

    // app-test #[test]
    pub fn sweep_recovers_daemon_repeat_notice_once_gh2373() {
        use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType, WorkTarget};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "repeat-review-sweep");
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&root, "repeat-review-sweep");
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut train = Task::new("cas-2373-train".into(), "Train".into());
        train.task_type = TaskType::Epic;
        train.labels.push("release-train".into());
        train.branch = Some("epic/release-train".into());
        train.epic_verification_owner = Some("supervisor-id".into());
        train.deliverables.work_target = Some(WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
        tasks.add(&train).unwrap();
        let mut task = Task::new("cas-2373-recovery".into(), "Recover repeated rejection".into());
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:fixture".into(), target_branch: "epic/release-train".into() });
        tasks.add(&task).unwrap();
        tasks.add_dependency(&Dependency::new(task.id.clone(), train.id.clone(), DependencyType::ParentChild)).unwrap();
        let latest = "ver-second";
        record_bound_rejection(&root, &task.id, "ver-first");
        record_bound_rejection(&root, &task.id, latest);
        // cas-7b48: a shelved task (open, unassigned) keeps its rejections but is not swept.
        let mut shelved = Task::new("cas-2373-shelved".into(), "Shelved after rejections".into());
        tasks.add(&shelved).unwrap();
        record_bound_rejection(&root, &shelved.id, "ver-shelved-first");
        record_bound_rejection(&root, &shelved.id, "ver-shelved-second");
        let shelved_key = format!("repeat-review:{}:ver-shelved-second", shelved.id);
        let notices = crate::store::open_supervisor_queue_store(&root).unwrap();
        let key = format!("repeat-review:{}:{latest}", task.id);
        assert!(notices.get_by_transition_key(&key).unwrap().is_none());
        let now = chrono::Utc::now();
        for at in [now, now + chrono::Duration::seconds(60)] {
            escalate_expired_verification_dispatches(&root, at);
        }
        let count = notices.poll("supervisor-id", 10).unwrap().into_iter()
            .filter(|notice| notice.transition_key.as_deref() == Some(key.as_str())).count();
        assert_eq!(count, 1, "the sweep must recover exactly one notice for {key}");
        assert!(notices.get_by_transition_key(&shelved_key).unwrap().is_none(), "a shelved task is not swept");
        shelved.status = TaskStatus::InProgress;
        shelved.assignee = Some("worker".into());
        tasks.update(&shelved).unwrap();
        escalate_expired_verification_dispatches(&root, now + chrono::Duration::seconds(120));
        assert!(notices.get_by_transition_key(&shelved_key).unwrap().is_some(), "starting it brings the sweep back");
        assert_eq!(tasks.get_parent_epic(&task.id).unwrap().unwrap().id, train.id);
        assert_eq!(tasks.get(&task.id).unwrap().deliverables.work_target, task.deliverables.work_target);
        let verifications = cas_store::SqliteVerificationStore::open(&root).unwrap();
        assert_eq!(verifications.latest_repeated_rejection(&task.id).unwrap().unwrap().0, latest);
    }

    /// cas-7456 (GH #1302 B): a verification dispatch expired overnight with
    /// no escalation. The sweep wakes the supervisor once per expired
    /// dispatch, and leaves due-later and day-old dispatches alone.
    // app-test #[test]
    pub fn an_expired_verification_dispatch_wakes_the_supervisor_once_gh1302() {
        use super::super::queue_and_events::SupervisorWakeClass;
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "dispatch-expiry-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "dispatch-expiry-test");
        let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
        for id in ["cas-b4d8", "cas-ancient", "cas-due-later", "cas-finished"] {
            tasks.add(&cas_types::Task::new(id.into(), id.into())).unwrap();
        }
        let now = chrono::Utc::now();
        let dispatch = |task: &str, deadline| {
            cas_store::create_verification_dispatch(&cas_dir, task, "worker-id", "supervisor-id", deadline)
                .unwrap()
        };
        let expired = dispatch("cas-b4d8", now - chrono::Duration::minutes(5));
        dispatch("cas-ancient", now - chrono::Duration::hours(30));
        dispatch("cas-missing", now - chrono::Duration::minutes(3));
        dispatch("cas-due-later", now + chrono::Duration::minutes(10));
        dispatch("cas-finished", now - chrono::Duration::minutes(1));
        cas_store::timeout_verification_dispatch(&cas_dir, "cas-finished", now).unwrap();
        let mut finished = tasks.get("cas-finished").unwrap();
        finished.status = cas_types::TaskStatus::Closed;
        tasks.update(&finished).unwrap();

        assert_eq!(escalate_expired_verification_dispatches(&cas_dir, now), 2);
        escalate_expired_verification_dispatches(&cas_dir, now);
        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        assert_eq!(rows.len(), 2, "one wake per expired dispatch, including a task absent locally: {rows:?}");
        assert!(rows.iter().any(|row| row.prompt.contains("cas-missing")));
        assert!(rows[0].prompt.contains(&expired.id) && rows[0].prompt.contains("cas-b4d8"), "{}", rows[0].prompt);
        // pin: the lifecycle-wake source makes the row a supervisor wake and puts it under the GH #894 operator watchdog
        assert!(rows[0].source.starts_with("lifecycle-wake:worker-attention:"), "{}", rows[0].source);
        // cas-b51b7: the source alone never wakes. The daemon gate must also
        // accept the envelope, or the High row is parked as a quiet event and
        // the supervisor is never typed to (abundant-mines row 24969, 10.6 h).
        for row in &rows {
            let sender = FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None);
            assert_eq!(
                FactoryDaemon::supervisor_wake_class(&sender, "supervisor", &row.source, &row.prompt),
                Some(SupervisorWakeClass::Lifecycle),
                "{}", row.prompt
            );
        }
    }

    /// cas-d4b7 replays cas-5597/cas-cff4/cas-4b22/cas-62c3: the verifier was
    /// still building behind admission when the ten-minute deadline passed.
    /// A live heartbeat or an active verifier lane keeps the dispatch out of
    /// the expiry relay; silence still expires; the ceiling is hard. cas-aeda:
    /// each expiry relay names whether no progress or the ceiling stopped it.
    // app-test #[test]
    pub fn a_progressing_verifier_keeps_its_dispatch_until_the_hard_cap_cas_d4b7() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_SESSION", "dispatch-progress-test"),
            ("CAS_FACTORY_DISABLE_TARGET_SEED", "1"),
        ]);
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").arg("-C").arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"]).args(args)
                .output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-q", "-m", "base"]);
        let head = git(&["rev-parse", "HEAD"]);
        let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
        register_supervisor(&cas_dir, "dispatch-progress-test");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut verifier = Agent::new("verifier-live".into(), "task-verifier".into());
        verifier.status = AgentStatus::Active;
        agents.register(&verifier).unwrap();
        let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
        let now = chrono::Utc::now();
        let proof = cas_types::VerificationProofBoundary::task_at(cas_types::RepositoryProofBoundary {
            peer_premerge: None, repository_root: repo.display().to_string(),
            worktree_root: repo.display().to_string(), head_commit: head.clone(),
            state_digest: String::new(), target_branch: None, anchor_commits: Vec::new(),
        });
        let dispatch = |task: &str| {
            tasks.add(&cas_types::Task::new(task.into(), task.into())).unwrap();
            cas_store::create_verification_dispatch_bound(&cas_dir, task, "worker-id", "supervisor-id",
                &proof, now + chrono::Duration::minutes(1), false).unwrap()
        };
        let heartbeat = dispatch("cas-heartbeat");
        cas_store::claim_verification_dispatch_bound(&cas_dir, &heartbeat.id, "supervisor-id", "verifier-live", "cap-live")
            .unwrap();
        let lane = dispatch("cas-lane");
        drop(crate::factory_review_scratch::create(&cas_dir, &repo, "cas-lane", Some(&lane.id), &head).unwrap());
        let silent = dispatch("cas-silent");
        // Its verifier claimed it and was never heard from again.
        cas_store::claim_verification_dispatch_bound(&cas_dir, &silent.id, "supervisor-id", "verifier-gone", "cap-gone")
            .unwrap();

        // The deadline passed 30 s ago; the sweep is the only expiry alarm.
        let swept = now + chrono::Duration::seconds(90);
        assert_eq!(escalate_expired_verification_dispatches(&cas_dir, swept), 1);
        let relays = |at| {
            escalate_expired_verification_dispatches(&cas_dir, at);
            crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap()
        };
        let rows = relays(swept);
        // pin: the relay names its exact dispatch id and machine cause code; that is the behavior under test
        assert!(rows.len() == 1 && rows[0].prompt.contains(&silent.id) && rows[0].prompt.contains("verifier_no_progress"),
            "only silence expires, naming why: {rows:?}");
        for id in [&heartbeat.id, &lane.id] {
            let extended = cas_store::get_verification_dispatch(&cas_dir, id).unwrap();
            assert_eq!(extended.deadline_at, swept + chrono::Duration::minutes(10), "{id}");
        }

        // Adversarial probe: a verifier that still heartbeats is extended to
        // the ceiling and no further; the extension never moves the deadline
        // into the past, and the relay names the ceiling.
        let ceiling = heartbeat.requested_at + DISPATCH_CEILING;
        let beat = |at| {
            let mut verifier = agents.get("verifier-live").unwrap();
            verifier.last_heartbeat = at;
            agents.update(&verifier).unwrap();
            relays(at)
        };
        beat(ceiling - chrono::Duration::minutes(1));
        assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &heartbeat.id).unwrap().deadline_at, ceiling);
        let rows = beat(ceiling + chrono::Duration::minutes(1));
        // pin: the relay names its exact dispatch id and machine cause code; that is the behavior under test
        assert!(rows.iter().any(|row| row.prompt.contains(&heartbeat.id) && row.prompt.contains("verifier_review_ceiling")),
            "the ceiling is hard: {rows:?}");
        assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &heartbeat.id).unwrap().deadline_at, ceiling);
    }

    /// cas-b080: more expiries in the window than one sweep relays. The
    /// sweep skips dispatches it already woke the supervisor for, so newer
    /// ones are reached on the next sweep instead of starving behind the
    /// oldest twenty forever.
    // app-test #[test]
    pub fn expired_dispatches_past_one_sweeps_cap_are_reached_on_the_next_sweep() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "dispatch-burst-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "dispatch-burst-test");
        let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
        let now = chrono::Utc::now();
        let dispatches = (0..25)
            .map(|n| {
                let id = format!("cas-burst{n:02}");
                tasks.add(&cas_types::Task::new(id.clone(), id.clone())).unwrap();
                cas_store::create_verification_dispatch(
                    &cas_dir,
                    &id,
                    "worker-id",
                    "supervisor-id",
                    now - chrono::Duration::minutes(60 - n),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        escalate_expired_verification_dispatches(&cas_dir, now);
        escalate_expired_verification_dispatches(&cas_dir, now);
        let queue = crate::store::open_supervisor_queue_store(&cas_dir).unwrap();
        let woken = dispatches
            .iter()
            .filter(|dispatch| {
                let key = worker_attention_relay_key(
                    Some("dispatch-burst-test"),
                    "verification_dispatch_expired",
                    "supervisor",
                    &dispatch.id,
                );
                queue
                    .get_by_transition_key(&key)
                    .unwrap()
                    .is_some_and(|relay| relay.prompt_delivered_at.is_some())
            })
            .count();
        assert_eq!(woken, 25, "the newest five must not starve behind the oldest twenty");
    }

    /// cas-7456 (GH #1302 D): a supervisor-idle page flagged for the operator
    /// becomes one durable operator turn naming the waiting work, alongside
    /// the supervisor's own wake. cas-b080: the tracker asks on every wake of
    /// the silence, so later pages of the same episode (new occurrences) must
    /// not page the operator again.
    // app-test #[test]
    pub fn an_operator_flagged_idle_page_reaches_the_operator_once_per_episode_gh1302() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "idle-page-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "idle-page-test");
        let episode = chrono::DateTime::parse_from_rfc3339("2026-10-20T01:05:00Z").unwrap().to_utc();
        for occurrence in ["2026-10-20T03:05:00Z", "2026-10-20T03:15:00Z"] {
            let event = crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step: crate::factory::director::SupervisorActionableState::MergeBranches {
                    branches: vec![("cas-ready".into(), "factory/calm-owl".into(), "tip".into())],
                },
                occurrence: occurrence.into(),
                actionable_idle_secs: 7200,
                operator_page_episode: Some(episode),
            };
            deliver_stall(&cas_dir, &event);
        }
        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        let operator = rows.iter().filter(|row| row.target == "operator").collect::<Vec<_>>();
        assert_eq!(operator.len(), 1, "{rows:?}");
        assert!(operator[0].prompt.contains("cas-ready") && operator[0].prompt.contains("calm-owl"), "{}", operator[0].prompt);
        assert!(rows.iter().any(|row| row.target != "operator"), "the supervisor is still woken: {rows:?}");
    }

    /// cas-58aa (GH #2201): a task-scoped delivery recovery relay reached the
    /// supervisor 13 minutes after the supervisor closed that task. The drain
    /// must see the relay's task and retire it once the task is terminal.
    // app-test #[test]
    pub fn cas_58aa_task_scoped_attention_relay_expires_when_its_task_closed() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-2201")]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "relay-2201");
        let mut worker = Agent::new_with_role("worker-id".into(), "calm-owl".into(), AgentRole::Worker);
        worker.factory_session = Some("relay-2201".into());
        crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut task = cas_types::Task::new("cas-2201".into(), "merged delivery".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        tasks.add(&task).unwrap();
        let key = "delivery-pr-merged:cas-2201:654:abc123";
        assert!(matches!(
            enqueue_worker_attention_relay_detail_with_key(&cas_dir, "worker_delivery_stalled", "calm-owl",
                Some("cas-2201"), None, |_| "PR #654 merged; supervisor recovery".into(), key, Some(key)),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        task.status = cas_types::TaskStatus::Closed;
        tasks.update(&task).unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let relay = queue.peek_all(10).unwrap().into_iter().find(|row| row.target == "supervisor").unwrap();
        let surfaced = queue.surface_for_recipient_within_budget(
            "supervisor", Some("relay-2201"), cas_store::HookDrain::Unseen, 10, 100_000).unwrap().rows;
        assert!(surfaced.iter().all(|row| row.id != relay.id), "closed task's relay surfaced: {surfaced:?}");
        assert_eq!(queue.message_delivery_report(relay.id).unwrap().unwrap().pending_reason,
            Some(cas_store::PendingReason::SupersededStale));
    }

    // app-test #[test]
    pub fn taskless_idle_and_escalated_stall_use_durable_wake_relay() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "worker-attention-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "worker-attention-test");

        let _ = enqueue_worker_attention_relay(
            &cas_dir,
            &crate::factory::director::DirectorEvent::WorkerIdle {
                worker: "calm-owl".to_string(),
                active_task: None,
            },
        );
        let _ = enqueue_worker_delivery_stalled_relay(&cas_dir, "silent-codex", 42, chrono::Utc::now());
        let _ = enqueue_usage_limit_relay(&cas_dir, "limited", "episode-2",
            "Worker limited, task cas-held: usage limit; waiting for reset. No restart queued.");
        let _ = enqueue_worker_attention_relay(
            &cas_dir,
            &crate::factory::director::DirectorEvent::WorkerStalled {
                worker: "steady-otter".to_string(),
                task_id: "cas-d4ae".to_string(),
                elapsed_secs: 300,
                escalate: true,
            },
        );

        let _ = enqueue_usage_limit_relay(&cas_dir, "limited", "episode-2",
            "Worker limited, task cas-held: usage limit; waiting for reset. No restart queued.");
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 4, "a persisted occurrence replays idempotently");
        // pin: find the limit notice by its worker subject before checking recovery guidance.
        let limited = rows.iter().find(|row| row.prompt.contains("Worker limited,")).unwrap();
        // pin: a stopped worker must retain supervisor recovery guidance.
        assert!(limited.prompt.contains("reassign or recover"), "{}", limited.prompt);
        assert!(rows.iter().all(|row| {
            row.target == "supervisor"
                && mcp().is_lifecycle_wake_source(&row.source)
                && crate::prompt_revalidation::is_supervisor_wake_envelope(&row.prompt)
        }));
        assert!(
            rows.iter()
                .any(|row| row.prompt.contains("kind=\"worker_idle\""))
        );
        assert!(rows.iter().any(|row| {
            row.prompt.contains("kind=\"worker_stalled\"") && row.prompt.contains("cas-d4ae")
        }));
        assert!(rows.iter().any(|row| {
            row.prompt.contains("kind=\"worker_delivery_stalled\"")
                && row.prompt.contains("silent-codex")
                && row.prompt.contains("normal message 42")
        }));
        // Only the escalated stall is an intervention, and replays are one row.
        let alerts = cas_store::quality_interventions_since(
            &cas_dir,
            cas_store::InterventionKind::StaleAlert,
            chrono::Utc::now() - chrono::Duration::minutes(5),
        )
        .unwrap();
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert_eq!(alerts[0].task_id.as_deref(), Some("cas-d4ae"));
    }

    /// cas-2ffe (GH #915): three simultaneous harness exits reach the
    /// supervisor as ONE incident naming every worker and exit status, and a
    /// replay of the same group stays one wake.
    // app-test #[test]
    pub fn simultaneous_worker_deaths_wake_the_supervisor_once_cas_2ffe() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "correlated-deaths-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "correlated-deaths-test");
        let t0 = chrono::Utc::now();
        let group = ["codex-a", "codex-b", "codex-c"]
            .iter()
            .enumerate()
            .map(|(index, worker)| super::super::queue_and_events::ObservedWorkerExit {
                at: t0 + chrono::Duration::milliseconds(600 * index as i64),
                worker: (*worker).to_string(),
                status: "exited with code 0".to_string(),
                death: None,
                recording: false,
            })
            .collect::<Vec<_>>();

        let first = enqueue_correlated_worker_deaths_relay(&cas_dir, &group);
        let replay = enqueue_correlated_worker_deaths_relay(&cas_dir, &group);
        assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(first, replay);

        let rows = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1, "one incident, one wake");
        let prompt = &rows[0].prompt;
        assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(prompt), "{prompt}");
        assert!(prompt.contains("kind=\"workers_died_together\""), "{prompt}");
        assert!(prompt.contains("3 worker harnesses exited within 1200 ms"), "{prompt}");
        for worker in ["codex-a", "codex-b", "codex-c"] {
            assert!(prompt.contains(&format!("{worker} (exited with code 0)")), "{prompt}");
        }
    }

    /// cas-26c8 (spec-6194 P2.6, ct2_p2_died_together_folds): workers that die
    /// unexpectedly together reach the supervisor as ONE Critical relay with
    /// one entry per worker (tasks and cleaned tail), not N worker_died relays
    /// plus a workers_died_together relay. A lone death is unchanged: one
    /// worker_died relay.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn ct2_p2_died_together_folds() {
        use super::super::queue_and_events::{DeferredWorkerDeath, ObservedWorkerExit};
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "provision-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "provision-test");
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let t0 = chrono::Utc::now() - chrono::Duration::seconds(30);
        let died_at = |name: &str, at: chrono::DateTime<chrono::Utc>| {
            let mut worker = Agent::new(format!("{name}-id"), name.to_string());
            worker.role = AgentRole::Worker;
            worker.status = AgentStatus::Active;
            worker.factory_session = Some("provision-test".to_string());
            agents.register(&worker).unwrap();
            let exit = crate::prompt_revalidation::WorkerExitCause {
                exit_code: Some(0),
                exit_signal: None,
                output_tail: Some(format!("{name} last line")),
            };
            let summary = mcp().recover_worker_deferring_relay(
                &cas_dir,
                agents.as_ref(),
                &worker,
                &[],
                "exited with code 0",
                Some(&exit),
            )
            .expect("an unexpected death is recorded with its relay held");
            ObservedWorkerExit {
                at,
                worker: name.to_string(),
                status: exit.status(),
                death: Some(DeferredWorkerDeath {
                    agent: worker,
                    summary,
                    reason: "exited with code 0".to_string(),
                    exit,
                }),
                recording: false,
            }
        };
        let died = |name: &str, offset_ms: i64| died_at(name, t0 + chrono::Duration::milliseconds(offset_ms));
        let notices = || {
            crate::store::open_supervisor_queue_store(&cas_dir)
                .unwrap()
                .list_pending("supervisor-id")
                .unwrap()
        };
        let prompt_rows = || {
            crate::store::open_prompt_queue_store(&cas_dir)
                .unwrap()
                .peek_all(50)
                .unwrap()
        };

        daemon.recent_worker_exits = vec![died("codex-a", 0), died("codex-b", 700), died("codex-c", 1_200)];
        // Review M: each held death is durable at once; only its prompt waits.
        assert_eq!(
            notices().iter().filter(|row| row.event_type == "worker_died").count(),
            3,
            "the deaths are recorded before the window closes"
        );
        // pin: review M contract: a held death has its durable row but no prompt yet.
        assert!(prompt_rows().is_empty(), "no prompt until the window closes");
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        let rows = notices();
        let kinds: Vec<&str> = rows.iter().map(|row| row.event_type.as_str()).collect();
        assert_eq!(kinds, ["workers_died_together"], "one folded relay, no per-worker relays");
        assert_eq!(rows[0].priority, cas_store::NotificationPriority::Critical);
        let prompts = prompt_rows();
        // pin: the AC is exactly one supervisor wake for the whole group.
        assert_eq!(prompts.len(), 1, "one wake: {prompts:?}");
        let body = &prompts[0].prompt;
        for worker in ["codex-a", "codex-b", "codex-c"] {
            let entry = format!("- {worker} (exited with code 0)");
            let tail = format!("> {worker} last line");
            // pin: one entry per worker naming its exit status (the folded per-worker relay).
            assert!(body.contains(&entry), "{body}");
            // pin: each entry quotes that worker's cleaned output tail.
            assert!(body.contains(&tail), "each entry carries the worker's cleaned tail: {body}");
        }
        assert!(daemon.recent_worker_exits.is_empty());

        daemon.recent_worker_exits = vec![died("codex-d", 0)];
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        let rows = notices();
        let lone: Vec<_> = rows.iter().filter(|row| row.event_type == "worker_died").collect();
        assert_eq!(lone.len(), 1, "a lone death relays as before: {rows:?}");
        // pin: review L: the lone death's PROMPT reaches the supervisor, not only its row.
        assert!(prompt_rows().iter().any(|row| row.prompt.contains("codex-d")), "lone prompt");
        assert!(lone[0].payload.contains("codex-d"), "{}", lone[0].payload);
        assert_eq!(lone[0].priority, cas_store::NotificationPriority::Critical);
        assert_eq!(
            rows.iter().filter(|row| row.event_type == "workers_died_together").count(),
            1,
            "a lone death adds no group relay"
        );

        // Review M: a daemon that stops or restarts inside the window loses
        // what it held in memory. While the window is open nothing is sent;
        // once nothing holds the deaths, the sweep injects their relays.
        let before = prompt_rows().len();
        let now = chrono::Utc::now();
        daemon.recent_worker_exits = vec![died_at("codex-e", now), died_at("codex-f", now)];
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        // pin: the sweep must skip deaths the live daemon still holds.
        assert_eq!(prompt_rows().len(), before, "held deaths wait for their window");
        daemon.recent_worker_exits.clear(); // the restarted daemon holds nothing
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        let injected = prompt_rows();
        assert_eq!(injected.len(), before + 2, "both deaths still reach the supervisor");
        for worker in ["codex-e", "codex-f"] {
            assert!(
                injected.iter().any(|row| row.prompt.contains(worker)),
                "{worker}: {injected:?}"
            );
        }
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        // pin: a second sweep must not inject the same deaths again.
        assert_eq!(prompt_rows().len(), before + 2, "the sweep injects each death once");
    }

    /// cas-26c8 review M1 crash test: the daemon stops after the folded
    /// relay's durable row is written (members stamped in that transaction)
    /// but before its prompt. The restarted sweep re-drives the folded prompt
    /// once and injects none of the folded per-worker relays. Review H1: a
    /// second factory sharing the database is left alone.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn folded_relay_survives_a_crash_before_its_prompt_cas_26c8() {
        use cas_store::SupervisorQueueStore;
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "provision-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "provision-test");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut other = Agent::new("other-supervisor-id".to_string(), "other-supervisor".to_string());
        other.role = AgentRole::Supervisor;
        other.status = AgentStatus::Active;
        other.factory_session = Some("other-factory".to_string());
        agents.register(&other).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let record = |name: &str, session: &str| {
            let mut worker = Agent::new(format!("{name}-id"), name.to_string());
            worker.role = AgentRole::Worker;
            worker.status = AgentStatus::Active;
            worker.factory_session = Some(session.to_string());
            agents.register(&worker).unwrap();
            mcp().recover_worker_deferring_relay(&cas_dir, agents.as_ref(), &worker, &[], "exited", None)
                .expect("recorded");
            mcp().death_incident_key(&worker)
        };
        let incidents = vec![record("codex-g", "provision-test"), record("codex-h", "provision-test")];
        record("other-w", "other-factory");

        // What the folded relay writes before its prompt, then the crash.
        let occurrence = "codex-g:1";
        let payload = serde_json::json!({
            "kind": "workers_died_together",
            "worker": "codex-g",
            "detail": "2 worker harnesses exited together: codex-g; codex-h",
            "factory_session": "provision-test",
            "occurrence": occurrence,
            "folded_incidents": incidents,
        });
        let queue = crate::store::open_supervisor_queue_store(&cas_dir).unwrap();
        queue
            .notify_idempotent_folding(
                "supervisor-id",
                "workers_died_together",
                &payload.to_string(),
                cas_store::NotificationPriority::Critical,
                &format!("worker-attention:provision-test:workers_died_together:codex-g:{occurrence}"),
                "worker_died",
                &incidents,
            )
            .unwrap();

        daemon.last_death_sweep = None;
        // cas-ff42 L4: another factory's crashed fold, in the same database.
        let other_payload = serde_json::json!({
            "kind": "workers_died_together",
            "worker": "other-w",
            "detail": "2 worker harnesses exited together: other-w; other-x",
            "factory_session": "other-factory",
            "occurrence": "other-w:1",
            "folded_incidents": [],
        });
        queue
            .notify_idempotent(
                "other-supervisor-id",
                "workers_died_together",
                &other_payload.to_string(),
                cas_store::NotificationPriority::Critical,
                "worker-attention:other-factory:workers_died_together:other-w:other-w:1",
            )
            .unwrap();

        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths(); // the restarted daemon holds nothing
        let prompts = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(20)
            .unwrap();
        let folded = prompts
            .iter()
            // pin: the folded relay is recognised by its worker-attention kind attribute.
            .filter(|row| row.prompt.contains("kind=\"workers_died_together\""))
            .count();
        // pin: exactly the folded prompt is re-driven after the crash.
        assert_eq!(folded, 1, "{prompts:?}");
        let per_worker = prompts
            .iter()
            .filter(|row| row.prompt.contains("worker-died") || row.summary.as_deref().is_some_and(|s| s.starts_with("worker died")))
            .count();
        assert_eq!(per_worker, 0, "folded members are never injected: {prompts:?}");
        assert!(
            !prompts.iter().any(|row| row.prompt.contains("other-w")),
            "another factory's held death and crashed fold are not swept: {prompts:?}"
        );
        daemon.last_death_sweep = None;
        daemon.relay_correlated_worker_deaths();
        let again = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(20).unwrap();
        // pin: review M1: a second sweep must not re-drive the fold again.
        assert_eq!(again.len(), prompts.len(), "the re-drive happens once");
    }

    /// cas-ff42 L3: a recorded death whose prompt never went out is given up
    /// on once it ages out of the sweep, with one warning and no late alarm.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn the_death_sweep_reports_giving_up_once_cas_ff42() {
        use cas_store::SupervisorQueueStore;
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "provision-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "provision-test");
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let queue = crate::store::open_supervisor_queue_store(&cas_dir).unwrap();
        let payload = serde_json::json!({
            "worker_id": "stale-w-id",
            "worker_name": "stale-w",
            "factory_session": "provision-test",
        });
        let cas_store::NotifyIdempotentResult::Created(id) = queue
            .notify_idempotent(
                "supervisor-id",
                "worker_died",
                &payload.to_string(),
                cas_store::NotificationPriority::Critical,
                "worker_died:stale-w-id:1:supervisor-id",
            )
            .unwrap()
        else {
            unreachable!()
        };
        let aged = (chrono::Utc::now() - chrono::Duration::minutes(40)).to_rfc3339();
        rusqlite::Connection::open(cas_dir.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE supervisor_queue SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![aged, id],
            )
            .unwrap();

        for _ in 0..2 {
            daemon.last_death_sweep = None;
            daemon.relay_correlated_worker_deaths();
        }
        assert!(daemon.relay_jobs.death_sweep_given_up.contains(&id), "the give-up is reported");
        assert_eq!(daemon.relay_jobs.death_sweep_given_up.len(), 1, "reported once");
        let prompts = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        // pin: cas-ff42 L3: giving up means no late per-worker alarm.
        assert!(prompts.is_empty(), "an aged-out death is not sent late: {prompts:?}");
    }

    /// cas-26c8 review L: pin the folded relay's L2 signal on the normal path.
    // app-test #[test]
    pub fn folded_relay_reports_its_prompt_enqueued_cas_26c8() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "folded-signal",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "folded-signal");
        let t0 = chrono::Utc::now();
        let group = ["codex-a", "codex-b"]
            .iter()
            .map(|worker| super::super::queue_and_events::ObservedWorkerExit {
                at: t0,
                worker: (*worker).to_string(),
                status: "exited with code 0".to_string(),
                death: None,
                recording: false,
            })
            .collect::<Vec<_>>();
        let attempt = enqueue_folded_worker_deaths_relay(&cas_dir, &group);
        assert!(
            matches!(attempt.outcome, WorkerAttentionRelayOutcome::Persisted { .. }),
            "{attempt:?}"
        );
        // pin: review L2 contract: a persisted fold reports prompt_enqueued=true.
        assert!(attempt.prompt_enqueued, "a persisted fold reports its prompt enqueued");
        // pin: cas-ff42 L1: a persisted fold reports its row committed.
        assert!(attempt.recorded, "a persisted fold reports its row recorded");
    }

    /// cas-26c8 review L1: every closed group is listed on its own, so a group
    /// whose folded relay is retried never holds back a later lone death.
    // app-test #[test]
    pub fn a_stuck_death_group_does_not_block_later_deaths_cas_26c8() {
        use super::super::queue_and_events::{
            ObservedWorkerExit, WORKER_DEATH_CORRELATION_WINDOW, closed_death_groups,
            death_group_key,
        };
        let t0 = chrono::Utc::now() - chrono::Duration::seconds(60);
        let exit = |worker: &str, offset_ms: i64| ObservedWorkerExit {
            at: t0 + chrono::Duration::milliseconds(offset_ms),
            worker: worker.to_string(),
            status: "exited with code 0".to_string(),
            death: None,
            recording: false,
        };
        let exits = vec![exit("stuck-a", 0), exit("stuck-b", 500), exit("lone-c", 20_000)];
        let groups = closed_death_groups(&exits, chrono::Utc::now(), WORKER_DEATH_CORRELATION_WINDOW);
        let names: Vec<Vec<&str>> = groups
            .iter()
            .map(|group| group.iter().map(|exit| exit.worker.as_str()).collect())
            .collect();
        assert_eq!(names, [vec!["stuck-a", "stuck-b"], vec!["lone-c"]]);
        assert_ne!(
            death_group_key(&groups[0]),
            death_group_key(&groups[1]),
            "each group has its own write key, so neither waits on the other"
        );
    }

    /// cas-26c8 review L2 / cas-ff42 L1 and L3: a committed fold is done once
    /// its prompt is queued or the death sweep re-drives its recipient. A
    /// fold to a recipient the sweep never re-drives (`operator`, or one
    /// outside the session) keeps retrying, then gives up with a warning. The
    /// per-worker fallback only covers a fold that never committed, so no
    /// path sends twice.
    // app-test #[test]
    pub fn folded_group_step_covers_every_recovery_path_cas_ff42() {
        use super::super::queue_and_events::{FoldedGroupStep, folded_group_step};
        let young = chrono::Duration::seconds(30);
        let old = chrono::Duration::minutes(11);
        // (recorded, prompt queued, sweep re-drives the recipient, age)
        assert_eq!(folded_group_step(true, true, false, young), FoldedGroupStep::Fold);
        assert_eq!(folded_group_step(true, false, true, young), FoldedGroupStep::Fold, "the sweep owns it");
        assert_eq!(folded_group_step(true, true, false, old), FoldedGroupStep::Fold, "no double send");
        assert_eq!(
            folded_group_step(true, false, false, young),
            FoldedGroupStep::Retry,
            "an operator fold whose prompt failed is retried, not marked done"
        );
        assert_eq!(folded_group_step(true, false, false, old), FoldedGroupStep::GiveUp);
        assert_eq!(folded_group_step(false, false, false, young), FoldedGroupStep::Retry);
        assert_eq!(folded_group_step(false, false, false, old), FoldedGroupStep::FallBack);
    }

    /// cas-ff42 review: the name fallback never marks a same-name respawn
    /// that registered after the exit as the dead worker.
    // app-test #[test]
    pub fn a_death_record_never_takes_a_later_same_name_respawn_cas_ff42() {
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let exit_at = chrono::Utc::now() - chrono::Duration::seconds(30);
        for (id, heartbeat) in [
            ("old-id", exit_at - chrono::Duration::seconds(5)),
            ("respawn-id", exit_at + chrono::Duration::seconds(10)),
        ] {
            let mut worker = Agent::new(id.to_string(), "codex-r".to_string());
            worker.role = AgentRole::Worker;
            worker.status = AgentStatus::Active;
            worker.factory_session = Some("provision-test".to_string());
            agents.register(&worker).unwrap();
            let mut stored = agents.get(id).unwrap();
            stored.last_heartbeat = heartbeat;
            agents.update(&stored).unwrap();
        }
        let death = super::super::queue_and_events::record_worker_death_io(
            &cas_dir,
            "provision-test",
            "codex-r",
            None,
            "exited with code 1",
            None,
            crate::factory::daemon::mcp_hooks::DeathRelay::Deferred,
            Some(exit_at),
        );
        // A live same-name successor means no death is reported (GH #924);
        // whatever is reported, it is never the respawn's.
        assert!(death.is_none_or(|death| death.agent.id == "old-id"));
        assert_eq!(agents.get("respawn-id").unwrap().status, AgentStatus::Active, "the respawn is untouched");
        assert_ne!(agents.get("old-id").unwrap().status, AgentStatus::Active, "the dead row is stale");
    }

    /// cas-ff42 review L2: a live Director that also gets worker deaths keeps
    /// a prompt of its own: the fold's per-recipient copy is prompted to it
    /// by the death sweep, and its per-worker rows are folded away.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn a_live_director_is_prompted_with_its_fold_copy_cas_ff42() {
        use super::super::queue_and_events::{DeferredWorkerDeath, ObservedWorkerExit};
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "provision-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "provision-test");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut director = Agent::new("director-id".to_string(), "director".to_string());
        director.role = AgentRole::Director;
        director.status = AgentStatus::Active;
        director.factory_session = Some("provision-test".to_string());
        agents.register(&director).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let t0 = chrono::Utc::now() - chrono::Duration::seconds(30);
        let died = |name: &str, offset_ms: i64| {
            let mut worker = Agent::new(format!("{name}-id"), name.to_string());
            worker.role = AgentRole::Worker;
            worker.status = AgentStatus::Active;
            worker.factory_session = Some("provision-test".to_string());
            agents.register(&worker).unwrap();
            let summary =
                mcp().recover_worker_deferring_relay(&cas_dir, agents.as_ref(), &worker, &[], "exited", None)
                    .expect("recorded");
            ObservedWorkerExit {
                at: t0 + chrono::Duration::milliseconds(offset_ms),
                worker: name.to_string(),
                status: "exited with code 0".to_string(),
                death: Some(DeferredWorkerDeath {
                    agent: worker,
                    summary,
                    reason: "exited".to_string(),
                    exit: Default::default(),
                }),
                recording: false,
            }
        };
        daemon.recent_worker_exits = vec![died("codex-p", 0), died("codex-q", 400)];
        for _ in 0..2 {
            daemon.last_death_sweep = None;
            daemon.relay_correlated_worker_deaths();
        }
        let prompts = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(20).unwrap();
        let folded_to = |target: &str| {
            prompts
                .iter()
                // pin: the folded relay is recognised by its worker-attention kind attribute.
                .filter(|row| row.target == target && row.prompt.contains("kind=\"workers_died_together\""))
                .count()
        };
        // pin: the supervisor and the Director each get exactly one folded prompt.
        assert_eq!(folded_to("supervisor"), 1, "{prompts:?}");
        assert_eq!(folded_to("director"), 1, "the Director is prompted with its copy: {prompts:?}");
        let pending = crate::store::open_supervisor_queue_store(&cas_dir)
            .unwrap()
            .list_pending("director-id")
            .unwrap();
        assert!(
            pending.iter().all(|row| row.event_type != "worker_died"),
            "the Director's per-worker rows are folded away: {pending:?}"
        );
    }


    /// cas-4143: a parked teammate permission request becomes one durable
    /// supervisor wake that names the worker, command and age and carries the
    /// approve/deny commands. Repeat scans replay it idempotently.
    // app-test #[test]
    pub fn a_pending_leader_approval_wakes_the_supervisor_once_cas_4143() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "approval-pending-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "approval-pending-test");
        let request = crate::factory_permission_relay::WorkerPermissionRequest {
            request_id: "perm-1790189281659-ph1zl7g".to_string(),
            worker: "solid-falcon-70".to_string(),
            tool_name: "Bash".to_string(),
            tool_use_id: Some("toolu_01Heredoc".to_string()),
            command_excerpt: "cd hub-web && python3 - <<'EOF'".to_string(),
            age_secs: 1680,
        };

        let first = enqueue_worker_approval_pending_relay(&cas_dir, &request);
        let replay = enqueue_worker_approval_pending_relay(&cas_dir, &request);
        assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(first, replay, "one wake per request id");

        let rows = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let prompt = &rows[0].prompt;
        assert_eq!(rows[0].target, "supervisor");
        assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(prompt), "{prompt}");
        assert!(prompt.contains("kind=\"worker_approval_pending\""), "{prompt}");
        assert!(prompt.contains("solid-falcon-70") && prompt.contains("1680s"), "{prompt}");
        assert!(prompt.contains("cd hub-web && python3 - <<'EOF'"), "{prompt}");
        assert!(
            prompt.contains("cas factory approve solid-falcon-70 --request perm-1790189281659-ph1zl7g")
                && prompt.contains("cas factory deny solid-falcon-70"),
            "{prompt}"
        );
    }

    // app-test #[test]
    pub fn lifecycle_recovery_stalled_close_uses_registered_recipient_harness() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_SESSION", "recovery-matrix"),
            ("CAS_FACTORY_SUPERVISOR_CLI", "opencode"),
            ("CAS_FACTORY_WORKER_CLI", "codex"),
        ]);
        for (harness, prefix) in [
            ("claude", "mcp__cas__"),
            ("codex", "mcp__cs__"),
            ("grok", "cas__"),
            ("opencode", "cas_"),
        ] {
            let temp = tempfile::TempDir::new().unwrap();
            let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
            register_supervisor(&cas_dir, "recovery-matrix");
            let agents = crate::store::open_agent_store(&cas_dir).unwrap();
            let mut supervisor = agents.get("supervisor-id").unwrap();
            supervisor
                .metadata
                .insert("supervisor_cli".into(), harness.into());
            agents.update(&supervisor).unwrap();
            let event = crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step:
                    crate::factory::director::SupervisorActionableState::MergeCloseBlocked {
                        tasks: vec![crate::factory::director::MergedCloseBlockedTask {
                            task_id: "cas-merged".into(),
                            factory_branch: "factory/gold-fox".into(),
                            anchor: "anchor-sha".into(),
                            target_branch: "epic/cas-epic".into(),
                            target_tip: "target-tip".into(),
                            close_rejection: "gate said \"retry\"\nthen inspect".into(),
                        }],
                    },
                occurrence: "episode-1".into(),
                actionable_idle_secs: 600,
                operator_page_episode: None,
            };
            if harness == "codex" {
                // Replay a durable-only notification after the registered
                // receiver changes harness; the unsent action must use Codex.
                let crate::factory::director::DirectorEvent::SupervisorStalled {
                    next_step,
                    ..
                } = &event
                else {
                    unreachable!()
                };
                let key = format!(
                    "worker-attention:recovery-matrix:merged_close_blocked:{}",
                    next_step.merged_close_blocked_relay_key().unwrap()
                );
                supervisor
                    .metadata
                    .insert("supervisor_cli".into(), "claude".into());
                agents.update(&supervisor).unwrap();
                let queue = crate::store::open_supervisor_queue_store(&cas_dir).unwrap();
                queue
                    .notify_idempotent(
                        "supervisor-id",
                        "merged_close_blocked",
                        &serde_json::json!({ "detail": event.description() }).to_string(),
                        cas_store::NotificationPriority::High,
                        &key,
                    )
                    .unwrap();
                supervisor
                    .metadata
                    .insert("supervisor_cli".into(), harness.into());
                agents.update(&supervisor).unwrap();
            }
            assert!(matches!(
                enqueue_worker_attention_relay(&cas_dir, &event),
                WorkerAttentionRelayOutcome::Persisted { .. }
            ));
            assert!(matches!(
                enqueue_worker_attention_relay(&cas_dir, &event),
                WorkerAttentionRelayOutcome::Persisted { .. }
            ));
            let rows = crate::store::open_prompt_queue_store(&cas_dir)
                .unwrap()
                .peek_all(10)
                .unwrap();
            assert_eq!(rows.len(), 1, "replay remains idempotent");
            let row = &rows[0];
            assert!(
                row.prompt
                    .contains(&format!("{prefix}task action=close id=cas-merged")),
                "{harness}: {}",
                row.prompt
            );
            assert!(
                row.prompt
                    .contains(&format!("{prefix}factory action=worker_status")),
                "{harness}: {}",
                row.prompt
            );
            for foreign in ["mcp__cas__task", "mcp__cs__task", "cas__task", "cas_task"] {
                if foreign != format!("{prefix}task") {
                    // Match the command boundary: Claude's prefix contains Grok's as a suffix.
                    assert!(
                        !row.prompt.contains(&format!("`{foreign} ")),
                        "{harness}: {}",
                        row.prompt
                    );
                }
            }
            assert!(
                row.prompt.contains("gate said \"retry\"\nthen inspect"),
                "rejection context stays verbatim"
            );
            assert!(
                row.prompt.contains(&format!(
                    "{prefix}task action=close id=cas-merged supervisor_override=true reason=\"merged delivery verified\""
                )),
                "audit reason must remain a valid argument: {}",
                row.prompt
            );
            assert_eq!(row.origin, Some(cas_store::QueueOrigin::Daemon));
            assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(
                &row.prompt
            ));
            assert_recovery_class_requires_daemon(row);
            let notifications = crate::store::open_supervisor_queue_store(&cas_dir)
                .unwrap()
                .peek("supervisor-id", 10)
                .unwrap();
            assert_eq!(notifications.len(), 1);
            assert!(
                !notifications[0].payload.contains("mcp__"),
                "durable facts must remain neutral"
            );
            let facts = event.to_json().to_string();
            assert!(
                !facts.contains("mcp__"),
                "stored event facts must be harness independent: {facts}"
            );
        }
    }

    // app-test #[test]
    pub fn lifecycle_recovery_missing_and_shutdown_recipient_route_to_operator() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_SESSION", "recovery-unknown"),
            ("CAS_FACTORY_SUPERVISOR_CLI", "codex"),
        ]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let event = crate::factory::director::DirectorEvent::WorkerIdle {
            worker: "gold-fox".into(),
            active_task: None,
        };
        assert!(matches!(
            enqueue_worker_attention_relay(&cas_dir, &event),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        let initial = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].target, "operator");
        assert_eq!(
            initial[0].factory_session.as_deref(),
            Some("recovery-unknown")
        );
        register_supervisor(&cas_dir, "recovery-unknown");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.status = AgentStatus::Shutdown;
        supervisor
            .metadata
            .insert("supervisor_cli".into(), "unknown".into());
        agents.update(&supervisor).unwrap();
        // A newly registered but shutdown row cannot capture the same event;
        // the operator fallback is idempotent and remains harness-neutral.
        assert!(matches!(
            enqueue_worker_attention_relay(&cas_dir, &event),
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        let rows = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, "operator");
        let payload: crate::factory::OperatorReplyPayload =
            serde_json::from_str(&rows[0].prompt).unwrap();
        // pin: operator fallback must provide the harness-neutral recovery command.
        assert!(payload.message.contains("`factory action=worker_status`"));
        assert!(!rows[0].prompt.contains("mcp__"));
        assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    }

    // app-test #[test]
    pub fn merged_close_blocked_supervisor_stall_relays_once_without_repeat_merge_demand() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "merged-close-blocked-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "merged-close-blocked-test");
        let next_step = crate::factory::director::SupervisorActionableState::MergeCloseBlocked {
            tasks: vec![crate::factory::director::MergedCloseBlockedTask {
                task_id: "cas-merged".to_string(),
                factory_branch: "factory/gold-fox".to_string(),
                anchor: "anchor-sha".to_string(),
                target_branch: "epic/cas-epic".to_string(),
                target_tip: "target-tip".to_string(),
                close_rejection: "ZERO-COMMIT after merged delivery".to_string(),
            }],
        };
        let first = enqueue_worker_attention_relay(
            &cas_dir,
            &crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step: next_step.clone(),
                occurrence: "2026-09-11T02:40:00Z".to_string(),
                actionable_idle_secs: 600,
                operator_page_episode: None,
            },
        );
        let replay = enqueue_worker_attention_relay(
            &cas_dir,
            &crate::factory::director::DirectorEvent::SupervisorStalled {
                next_step,
                occurrence: "2026-09-11T02:50:00Z".to_string(),
                actionable_idle_secs: 1200,
                operator_page_episode: None,
            },
        );
        assert!(matches!(
            first,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        assert!(matches!(
            replay,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));

        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1, "the merged close block is stable-deduped");
        assert!(rows[0].prompt.contains("kind=\"merged_close_blocked\""));
        assert!(rows[0]
            .prompt
            .contains("ZERO-COMMIT after merged delivery"));
        assert!(rows[0]
            .prompt
            .contains("task action=close id=cas-merged"));
        assert!(!rows[0]
            .prompt
            .contains("merge the ready delivery branch(es)"));
    }

    // app-test #[test]
    pub fn cas_f439_close_notices_dedupe_each_delivery_across_queue_changes() {
        use crate::factory::director::{DirectorEvent, MergedCloseBlockedTask, SupervisorActionableState};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "contained-close-test");
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "contained-close-test");
        let mut delivery = MergedCloseBlockedTask {
            task_id: "cas-first".into(), factory_branch: "factory/worker-cas-first".into(),
            anchor: "first-anchor".into(), target_branch: "epic/x".into(), target_tip: "target-a".into(),
            close_rejection: "MERGE REQUIRED".into(),
        };
        let event = |state, occurrence: &str| DirectorEvent::SupervisorStalled {
            next_step: state, occurrence: occurrence.into(), actionable_idle_secs: 600,
            operator_page_episode: None,
        };
        assert!(matches!(enqueue_worker_attention_relay(&cas_dir, &event(
            SupervisorActionableState::MergeCloseBlocked { tasks: vec![delivery.clone()] }, "first")),
            WorkerAttentionRelayOutcome::Persisted { .. }));
        delivery.target_tip = "target-b".into();
        let mut second = delivery.clone();
        second.task_id = "cas-second".into();
        second.anchor = "second-anchor".into();
        assert!(matches!(enqueue_worker_attention_relay(&cas_dir, &event(
            SupervisorActionableState::MergeCloseBlocked { tasks: vec![delivery, second] }, "later")),
            WorkerAttentionRelayOutcome::Persisted { .. }));
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 2, "each contained delivery gets one notice, even as the queue changes");
        for row in rows {
            // pin: the supervisor's delivered instruction must request close, not another merge (GH #1225).
            assert!(row.prompt.contains("awaiting worker close"));
            // pin: a contained delivery must never receive the executable merge-now instruction (GH #1225).
            assert!(!row.prompt.contains("merge the ready delivery branch(es)"));
        }
    }

    /// cas-d9a8: the fail-safe for supervisor traffic that is not wake-shaped.
    /// A blocker or verification handoff stays inbox-only — waking on those
    /// would mean waking on a keyword — so CAS reports the unread COUNT
    /// instead, on the one channel that does reach an idle pane.
    // app-test #[test]
    pub fn the_supervisor_unread_relay_is_wake_shaped_and_fires_once_per_backlog_head() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "supervisor-unread-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "supervisor-unread-test");

        let first = enqueue_supervisor_unread_relay(&cas_dir, "daring-marten-11", 24370, 3);
        assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
        // Same backlog head: no second alert. Repeating the same fact at the
        // daemon's scan cadence would be the noise this is meant to replace.
        let replay = enqueue_supervisor_unread_relay(&cas_dir, "daring-marten-11", 24370, 4);
        assert!(matches!(
            replay,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        // The head moved — the supervisor read the oldest and something is
        // still waiting. That is a new fact and is reported.
        let moved = enqueue_supervisor_unread_relay(&cas_dir, "swift-fox", 24371, 2);
        assert!(matches!(moved, WorkerAttentionRelayOutcome::Persisted { .. }));

        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 2, "one relay per distinct backlog head");
        for row in &rows {
            assert_eq!(row.target, "supervisor");
            // Must satisfy the real wake gate's Daemon class, or the fail-safe
            // is as silent as the traffic it is reporting.
            assert_eq!(row.origin, Some(cas_store::QueueOrigin::Daemon));
            assert!(mcp().is_lifecycle_wake_source(&row.source));
            assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(
                &row.prompt
            ));
        }
        assert!(
            rows.iter().any(|row| row.prompt.contains("3 messages")
                && row.prompt.contains("24370")
                && row.prompt.contains("daring-marten-11")),
            "the relay must name the count, the backlog head and its sender: {rows:?}"
        );
    }

    // app-test #[tokio::test]
    pub async fn late_listed_merge_queue_run_still_returns_task_for_repair_cas_738f() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "late-queue-run");
        let cas_dir = crate::store::init_cas_dir(env.home()).unwrap();
        register_supervisor(&cas_dir, "late-queue-run");
        let mut worker = Agent::new_with_role("worker-id".into(), "late-worker".into(), AgentRole::Worker);
        worker.factory_session = Some("late-queue-run".into());
        crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut task = cas_types::Task::new("cas-late-run".into(), "parked delivery".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some("late-worker".into());
        let head_sha = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
        task.deliverables.factory_branch_anchor = Some(head_sha.into());
        task_store.add(&task).unwrap();
        let eject = |run| enqueue_merge_queue_ejection_relay(
            &cas_dir, "cas-late-run", "late-worker", 556, run,
            "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
            MergeQueueExit { head_sha, group_mate_failed: false },
        );
        let first = eject(None);
        assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(task_store.get("cas-late-run").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
        record_bound_rejection(&cas_dir, &task.id, "ver-first");
        record_bound_rejection(&cas_dir, &task.id, "ver-second");
        let review = lifecycle_test_hooks().publish_test_review(
            &cas_dir, &task.id, "supervisor-id",
        ).await;
        // A delivery enters the queue on an approval, which settles its rejections.
        record_bound_verdict(&cas_dir, &task.id, "ver-approved", cas_types::VerificationStatus::Approved);

        let late = eject(Some(601));
        assert_eq!(task_store.get(&task.id).unwrap().status, cas_types::TaskStatus::Open);
        let WorkerAttentionRelayOutcome::Persisted { notification_id } = late else { panic!("{late:?}") };
        assert_ne!(late, first);
        assert_eq!(eject(Some(601)), late);
        let repaired = task_store.get(&task.id).unwrap();
        assert_eq!(repaired.notes.matches(&format!("merge-queue-repair run=601 head={head_sha}")).count(), 1);
        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == "supervisor"
            && row.prompt.contains(&format!("notification_id=\"{notification_id}\""))).count(), 1);
        assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains(&review)).count(), 1);
        assert_eq!(rows.len(), 4);
    }

    /// The approval that let the delivery into the queue settles its two
    /// rejections, so an ejection returns it. A rejection recorded after that
    /// approval owes the supervisor's ruling: only the supervisor hears of it.
    // app-test #[test]
    pub fn merge_queue_ejection_after_repeat_rejection_returns_worker_cas_09b9() {
        use cas_types::{TaskStatus, VerificationStatus::{Approved, Rejected}};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "repeat-review-ejection");
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        register_supervisor(&root, "repeat-review-ejection");
        let tasks = crate::store::open_task_store_cached(&root).unwrap();
        let head_sha = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
        for (case, verdicts, status) in [
            ("settled", [Rejected, Rejected, Approved], TaskStatus::Open),
            ("owed", [Rejected, Approved, Rejected], TaskStatus::AwaitingMerge),
        ] {
            let mut worker = Agent::new_with_role(format!("{case}-id"), format!("{case}-worker"), AgentRole::Worker);
            worker.factory_session = Some("repeat-review-ejection".into());
            crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
            let mut task = cas_types::Task::new(format!("cas-2373-{case}"), "Parked delivery".into());
            task.status = TaskStatus::AwaitingMerge;
            task.assignee = Some(worker.name.clone());
            task.deliverables.factory_branch_anchor = Some(head_sha.into());
            tasks.add(&task).unwrap();
            for (round, verdict) in verdicts.into_iter().enumerate() {
                record_bound_verdict(&root, &task.id, &format!("ver-{case}-{round}"), verdict);
            }

            let outcome = enqueue_merge_queue_ejection_relay(
                &root, &task.id, &worker.name, 556, Some(601),
                "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
                MergeQueueExit { head_sha, group_mate_failed: false },
            );
            assert!(matches!(outcome, WorkerAttentionRelayOutcome::Persisted { .. }), "{case}");
            assert_eq!(tasks.get(&task.id).unwrap().status, status, "{case}");
            let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
            let held = status == TaskStatus::AwaitingMerge;
            assert_eq!(rows.iter().any(|row| row.target == worker.name), !held, "{case}: {rows:?}");
            let notices: Vec<_> = rows.iter().filter(|row| row.target == "supervisor" && row.prompt.contains(&task.id)).collect();
            assert_eq!(notices.len(), 1, "{case}: {rows:?}");
            assert_eq!(notices[0].prompt.contains("G-172"), held, "{case}: {}", notices[0].prompt);
        }
    }

    /// cas-1909: the ejection already returned the task and queued its prompt,
    /// but a retired owner never read it. The same relay now relaunches it.
    // app-test #[test]
    pub fn merge_queue_ejection_relaunches_a_retired_owner_cas_1909() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "retired-owner-ejection");
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        register_supervisor(&root, "retired-owner-ejection");
        let mut worker = Agent::new_with_role("worker-id".into(), "retired-worker".into(), AgentRole::Worker);
        worker.factory_session = Some("retired-owner-ejection".into());
        worker.status = AgentStatus::Shutdown;
        crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
        let tasks = crate::store::open_task_store_cached(&root).unwrap();
        let head = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
        let mut task = cas_types::Task::new("cas-retired-eject".into(), "Parked delivery".into());
        (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some(worker.name.clone()));
        task.deliverables.factory_branch_anchor = Some(head.into());
        tasks.add(&task).unwrap();

        let outcome = enqueue_merge_queue_ejection_relay(
            &root, &task.id, &worker.name, 556, Some(601),
            "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
            MergeQueueExit { head_sha: head, group_mate_failed: false },
        );
        assert!(matches!(outcome, WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::Open);
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("601")).count(), 1, "{rows:?}");
        assert!(crate::store::open_spawn_queue_store(&root).unwrap()
            .has_pending_spawn(&worker.name, Some("retired-owner-ejection")).unwrap());
    }

    // app-test #[test]
    pub fn merge_queue_ejection_relays_to_supervisor_and_worker_once_and_notes_task() {
        let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_SESSION",
            "merge-queue-ejection-test",
        )]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "delivery-owner");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut watcher = Agent::new_with_role("watcher-id".into(), "watcher".into(), AgentRole::Supervisor);
        watcher.factory_session = Some("merge-queue-ejection-test".into());
        agents.register(&watcher).unwrap();
        let mut worker = Agent::new_with_role("worker-id".into(), "fast-jaguar-59".into(), AgentRole::Worker);
        worker.factory_session = Some("delivery-owner".into());
        agents.register(&worker).unwrap();
        let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut task = cas_types::Task::new("cas-fc35".to_string(), "parked delivery".to_string());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some("fast-jaguar-59".to_string());
        task.deliverables.factory_branch_anchor = Some("1111aaaa".to_string());
        task_store.add(&task).unwrap();
        let exit = |head_sha, group_mate_failed| MergeQueueExit { head_sha, group_mate_failed };

        let first = enqueue_merge_queue_ejection_relay(
            &cas_dir,
            "cas-fc35",
            "fast-jaguar-59",
            556,
            Some(32386300052),
            "queue-exit:2026-11-05T23:30:00Z",
            Some("Fast Validation — CI tiers › Test release publication guards"), exit("1111aaaa", false),
        );
        env.set("CAS_FACTORY_SESSION", "another-watcher");
        let replay = enqueue_merge_queue_ejection_relay(
            &cas_dir,
            "cas-fc35",
            "fast-jaguar-59",
            556,
            Some(32386300052),
            "queue-exit:2026-11-05T23:30:00Z",
            Some("Fast Validation — CI tiers › Test release publication guards"), exit("1111aaaa", false),
        );
        assert!(matches!(
            first,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        assert!(matches!(
            replay,
            WorkerAttentionRelayOutcome::Persisted { .. }
        ));
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(
            rows.len(),
            2,
            "one supervisor relay plus one worker inbox row"
        );
        assert!(rows.iter().all(|row| row.factory_session.as_deref() == Some("delivery-owner")),
            "both notices must carry the delivery owner session: {rows:?}");
        // cas-fd0a: one typed wake naming the PR and the failing job.
        assert!(rows.iter().any(|row| row.target == "supervisor"
            && row.prompt.contains("failed merge_group run 32386300052")
            && row.prompt.contains("PR #556")
            && row.prompt.contains(
                "Failing job: Fast Validation — CI tiers › Test release publication guards."
            )));
        // cas-25ce replays cas-83c3/cas-5597: the first failed ejection returns
        // the parked task Open to its own worker, which is woken to start it,
        // with the failing job as the change request; no supervisor round-trip.
        assert!(
            rows.iter()
                .any(|row| row.target == "fast-jaguar-59" && row.prompt.contains("PR #556")
                    && !crate::supervisor_message_wakes::quiet(&row.prompt))
        );
        let persisted = task_store.get("cas-fc35").unwrap();
        assert_eq!(persisted.status, cas_types::TaskStatus::Open);
        assert_eq!(persisted.assignee.as_deref(), Some("fast-jaguar-59"));
        assert_eq!(
            persisted
                .notes
                .matches("merge-queue-ejection occurrence=queue-exit:2026-11-05T23:30:00Z")
                .count(),
            1
        );
        // pin: the change request carries the failing job and the rule-176(5) cycle count
        assert!(persisted.notes.contains("Merge-queue repair cycle 1 of 1")
            && persisted.notes.contains("Test release publication guards"), "{}", persisted.notes);

        enqueue_delivery_pr_merged_wake(&cas_dir, "cas-fc35", "fast-jaguar-59", 556, "abcdef1234", false).unwrap();
        // A replayed ejection is one failure; the later merge is the pass.
        let outcomes: Vec<_> = cas_store::quality_events_for_task(&cas_dir, "cas-fc35")
            .unwrap()
            .into_iter()
            .map(|event| match event.payload {
                cas_store::QualityPayload::CheckRun {
                    stage: cas_store::CheckStage::Queue,
                    outcome,
                    ..
                } => outcome,
                other => panic!("not a queue check: {other:?}"),
            })
            .collect();
        assert_eq!(
            outcomes,
            [cas_store::CheckOutcome::Fail, cas_store::CheckOutcome::Pass]
        );

        // The worker re-delivers a new tip. Each later exit must be one
        // failed run of that tip before it can spend a repair cycle.
        let mut reparked = task_store.get("cas-fc35").unwrap();
        reparked.status = cas_types::TaskStatus::AwaitingMerge;
        reparked.deliverables.factory_branch_anchor = Some("2222bbbb".to_string());
        task_store.update(&reparked).unwrap();
        let operator = || queue.peek_all(50).unwrap().into_iter().filter(|row| row.target == "operator").collect::<Vec<_>>();
        let eject = |run, at: &str, exit: MergeQueueExit<'_>| enqueue_merge_queue_ejection_relay(
            &cas_dir, "cas-fc35", "fast-jaguar-59", 556, Some(run), &format!("queue-exit:{at}"), None, exit);
        // Adversarial probe: GitHub still lists the old red run after the
        // re-park, a group-mate ahead failed the same job, and a run of the
        // old head. None of these is this tip's second cycle.
        for (run, at, exit) in [
            (32386300052, "2026-11-06T00:10:00Z", exit("2222bbbb", false)),
            (32386300070, "2026-11-06T00:20:00Z", exit("2222bbbb", true)),
            (32386300080, "2026-11-06T00:25:00Z", exit("1111aaaa", false)),
        ] {
            assert!(matches!(eject(run, at, exit), WorkerAttentionRelayOutcome::Persisted { .. }));
            assert_eq!(task_store.get("cas-fc35").unwrap().status, cas_types::TaskStatus::AwaitingMerge, "run {run}");
            assert!(operator().is_empty(), "run {run} must not page: {:?}", operator());
        }
        // A real second failed run of the current tip pages once and stays parked.
        for _ in 0..2 {
            assert!(matches!(eject(32386300099, "2026-11-06T00:40:00Z", exit("2222bbbb", false)),
                WorkerAttentionRelayOutcome::Persisted { .. }));
        }
        assert_eq!(task_store.get("cas-fc35").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
        let paged = operator();
        // pin: one P0 page names the twice-ejected task
        assert!(paged.len() == 1 && paged[0].prompt.contains("cas-fc35"), "{paged:?}");
    }

    /// cas-f2ea: a task repaired by hand (an ejection note, no repair
    /// marker) is re-parked. GitHub still lists the old red run under a new
    /// queue exit; that is not a cycle. The next real failure is the first
    /// cycle, so the task returns Open instead of paging the operator.
    // app-test #[test]
    pub fn manual_repair_old_run_is_seen_and_the_next_failure_is_cycle_one_cas_f2ea() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "manual-repair")]);
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "manual-repair");
        let mut worker = Agent::new_with_role("worker-id".into(), "calm-owl".into(), AgentRole::Worker);
        worker.factory_session = Some("manual-repair".into());
        crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut task = cas_types::Task::new("cas-manual".into(), "hand-repaired delivery".into());
        (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some("calm-owl".into()));
        task.deliverables.factory_branch_anchor = Some("3333cccc".into());
        task.notes = "[2026-11-05 19:30] 🚫 BLOCKER Delivery PR #1537 for cas-manual left the merge queue after failed merge_group run 500. (merge-queue-ejection occurrence=queue-exit:2026-11-05T19:30:00Z).\n\n[2026-11-05 19:40] decision: changes requested by supervisor.".into();
        tasks.add(&task).unwrap();
        let eject = |run, at: &str| enqueue_merge_queue_ejection_relay(&cas_dir, "cas-manual", "calm-owl", 1537,
            Some(run), &format!("queue-exit:{at}"), None, MergeQueueExit { head_sha: "3333cccc", group_mate_failed: false });
        let operator = || crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(50).unwrap()
            .into_iter().filter(|row| row.target == "operator").count();

        assert!(matches!(eject(500, "2026-11-06T00:05:00Z"), WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(tasks.get("cas-manual").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
        assert_eq!(operator(), 0, "the old run is not a cycle");
        assert!(matches!(eject(501, "2026-11-06T00:30:00Z"), WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(tasks.get("cas-manual").unwrap().status, cas_types::TaskStatus::Open);
        assert_eq!(operator(), 0, "the first real failure returns the task, it does not page");
    }

    // app-test #[test]
    pub fn cas_160f_unregistered_or_sessionless_worker_cannot_wake_ambient_supervisor() {
        let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "local-watcher")]);
        for sessionless in [false, true] {
            let temp = tempfile::TempDir::new().unwrap();
            let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
            register_supervisor(&cas_dir, "local-watcher");
            if sessionless {
                env.remove("CAS_FACTORY_SESSION");
                let worker = Agent::new_with_role("worker-id".into(), "foreign-worker".into(), AgentRole::Worker);
                let agents = crate::store::open_agent_store(&cas_dir).unwrap();
                agents.register(&worker).unwrap();
                assert!(agents.get("worker-id").unwrap().factory_session.is_none());
                env.set("CAS_FACTORY_SESSION", "local-watcher");
            }
            let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
            tasks.add(&cas_types::Task::new("cas-foreign".into(), "Synced delivery".into())).unwrap();
            let result = enqueue_merge_queue_ejection_relay(
                &cas_dir, "cas-foreign", "foreign-worker", 1464, Some(41665277909),
                "merge-group-run:41665277909", None, MergeQueueExit::default()
            );
            assert!(matches!(result, WorkerAttentionRelayOutcome::Pending), "foreign ownership must remain pending: {result:?}");
            assert!(crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap().is_empty());
            assert!(crate::store::open_supervisor_queue_store(&cas_dir).unwrap().peek("supervisor-id", 10).unwrap().is_empty());
            assert!(tasks.get("cas-foreign").unwrap().notes.is_empty());
            assert!(cas_store::quality_events_for_task(&cas_dir, "cas-foreign").unwrap().is_empty());
        }
    }

    fn delivery_relay_fixture(local_worker: bool) -> (tempfile::TempDir, std::path::PathBuf) {
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        register_supervisor(&cas_dir, "delivery-owner");
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut watcher = Agent::new_with_role("watcher-id".into(), "watcher".into(), AgentRole::Supervisor);
        watcher.factory_session = Some("relay-watcher".into());
        agents.register(&watcher).unwrap();
        if local_worker {
            let mut worker = Agent::new_with_role("worker-id".into(), "delivery-worker".into(), AgentRole::Worker);
            worker.factory_session = Some("delivery-owner".into());
            agents.register(&worker).unwrap();
        }
        (temp, cas_dir)
    }

    // app-test #[test]
    pub fn pr_lane_failure_only_wakes_the_local_worker_owner_cas_6aa7() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
        for local_worker in [false, true] {
            let (_temp, cas_dir) = delivery_relay_fixture(local_worker);
            let failure = crate::factory::daemon::runtime::ci_watch::PrLaneFailure {
                branch: "factory/delivery-worker".into(), delivery: None,
                task_id: "cas-pr-lane".into(), worker: "delivery-worker".into(),
                pr_number: 659, head_sha: "current-head".into(), run_id: 33436155392,
                run_url: "https://github.test/runs/33436155392".into(),
                check_name: crate::factory::daemon::runtime::ci_watch::REQUIRED_PR_LANE_CHECK.into(),
            };
            let first = enqueue_pr_lane_failure_relay(&cas_dir, &failure);
            let replay = enqueue_pr_lane_failure_relay(&cas_dir, &failure);
            let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
            assert!(crate::store::open_supervisor_queue_store(&cas_dir).unwrap().peek("watcher-id", 10).unwrap().is_empty(),
                "the watcher must never receive another factory's delivery alert");
            if !local_worker {
                assert!(rows.is_empty(), "foreign delivery must not wake locally: {rows:?}");
                continue;
            }
            assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
            assert!(matches!(replay, WorkerAttentionRelayOutcome::Persisted { .. }));
            assert_eq!(rows.len(), 1, "replayed PR/head failure stays idempotent");
            assert_eq!(rows[0].target, "supervisor");
            assert_eq!(rows[0].factory_session.as_deref(), Some("delivery-owner"));
            // pin: this typed envelope kind selects the PR-lane recovery route.
            assert!(rows[0].prompt.contains("kind=\"pr_lane_failed\""));
            assert!(rows[0].prompt.contains("PR #659"));
            assert!(rows[0].prompt.contains("cas-pr-lane"));
            assert!(rows[0].prompt.contains(&failure.check_name));
            assert!(rows[0].prompt.contains("33436155392"));
            assert_recovery_class_requires_daemon(&rows[0]);
        }
    }

    /// cas-1909: a red required lane returns the parked task to the worker that
    /// delivered it with the failing run, no supervisor request_changes; a
    /// retired owner is relaunched under its own name first.
    // app-test #[test]
    pub fn red_pr_lane_returns_the_task_to_a_live_or_retired_owner_cas_1909() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
        for retired in [false, true] {
            let (_temp, cas_dir) = delivery_relay_fixture(false);
            let mut worker = Agent::new_with_role("owner-id".into(), "delivery-worker".into(), AgentRole::Worker);
            worker.factory_session = Some("delivery-owner".into());
            if retired {
                worker.status = AgentStatus::Shutdown;
            }
            crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
            let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
            let head = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
            let mut task = cas_types::Task::new("cas-lane-return".into(), "parked delivery".into());
            (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some(worker.name.clone()));
            task.deliverables.factory_branch_anchor = Some(head.into());
            tasks.add(&task).unwrap();
            let failure = crate::factory::daemon::runtime::ci_watch::PrLaneFailure {
                branch: "factory/delivery-worker".into(), delivery: None,
                task_id: task.id.clone(), worker: worker.name.clone(), pr_number: 659, head_sha: head.into(),
                run_id: 33436155392, run_url: "https://github.test/runs/33436155392".into(),
                check_name: crate::factory::daemon::runtime::ci_watch::REQUIRED_PR_LANE_CHECK.into(),
            };
            for _ in 0..2 {
                assert!(matches!(enqueue_pr_lane_failure_relay(&cas_dir, &failure), WorkerAttentionRelayOutcome::Persisted { .. }));
            }

            let returned = tasks.get(&task.id).unwrap();
            assert_eq!(returned.status, cas_types::TaskStatus::Open, "retired={retired}");
            assert_eq!(returned.assignee.as_deref(), Some("delivery-worker"));
            let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
            assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("33436155392")).count(), 1, "{rows:?}");
            assert_eq!(rows.iter().filter(|row| row.target == "supervisor").count(), 1);
            let relaunch = crate::store::open_spawn_queue_store(&cas_dir).unwrap()
                .has_pending_spawn(&worker.name, Some("delivery-owner")).unwrap();
            assert_eq!(relaunch, retired);

            // A corrected head that goes red returns once more, once; the same
            // head re-parked and red again stays with the supervisor.
            let second = crate::factory::daemon::runtime::ci_watch::PrLaneFailure {
                head_sha: "2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb".into(), run_id: 44436155392, ..failure.clone()
            };
            let repark = || {
                let mut parked = tasks.get(&task.id).unwrap();
                (parked.status, parked.deliverables.factory_branch_anchor) =
                    (cas_types::TaskStatus::AwaitingMerge, Some(second.head_sha.clone()));
                tasks.update(&parked).unwrap();
            };
            repark();
            for _ in 0..2 {
                assert!(matches!(enqueue_pr_lane_failure_relay(&cas_dir, &second), WorkerAttentionRelayOutcome::Persisted { .. }));
            }
            assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::Open, "retired={retired}");
            let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(20).unwrap();
            assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("44436155392")).count(), 1, "{rows:?}");
            repark();
            enqueue_pr_lane_failure_relay(&cas_dir, &second);
            assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::AwaitingMerge, "retired={retired}");
        }
    }

    // app-test #[test]
    pub fn merged_delivery_only_wakes_the_local_worker_and_records_once_cas_6aa7() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
        for local_worker in [false, true] {
            let (_temp, cas_dir) = delivery_relay_fixture(local_worker);
            let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
            let mut task = cas_types::Task::new("cas-7ea6".into(), "delivery".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.assignee = Some("delivery-worker".into());
            task_store.add(&task).unwrap();
            let verifications = crate::store::open_verification_store(&cas_dir).unwrap();
            verifications.add(&cas_types::Verification::approved(
                "ver-merged".into(), task.id.clone(), "Existing pre-merge approval".into(),
            )).unwrap();
            let observation = crate::factory::daemon::runtime::ci_watch::DeliveryPrObservation {
                task_id: task.id.clone(), worker: "delivery-worker".into(),
                branch: "factory/delivery-worker".into(), pr_number: 932,
                head_sha: "worker-tip".into(), merge_commit: Some("merge-tip".into()),
            };
            let first = apply_delivery_pr_observation(&cas_dir, &observation);
            let replay = apply_delivery_pr_observation(&cas_dir, &observation);
            let persisted = task_store.get(&task.id).unwrap();
            let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
            if !local_worker {
                assert!(first.is_err() && replay.is_err(), "unowned delivery stays retryable");
                assert!(rows.is_empty(), "foreign worker must not receive a local wake: {rows:?}");
                assert!(persisted.deliverables.delivery_pr_merge_commit.is_none(),
                    "a foreign daemon must not stamp the receipt before the owner's wake");
                assert!(cas_store::quality_events_for_task(&cas_dir, &task.id).unwrap().is_empty());
                continue;
            }
            first.unwrap();
            replay.unwrap();
            assert_eq!(persisted.deliverables.delivery_pr_number, Some(932));
            assert_eq!(persisted.deliverables.delivery_pr_merge_commit.as_deref(), Some("merge-tip"));
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].target, "delivery-worker");
            assert_eq!(rows[0].factory_session.as_deref(), Some("delivery-owner"));
            assert!(rows[0].prompt.contains(&task.id));
            assert!(crate::supervisor_message_wakes::quiet(&rows[0].prompt));
            assert!(rows[0].prompt.contains(&format!("merge_commit=\"{}\"", observation.merge_commit.as_deref().unwrap())));
            assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));

            // cas-ffd5: an absent verdict, or a new pending cycle after an older
            // approval, cannot ask the worker for a close that the guard refuses.
            for (id, old_approval) in [("cas-unreviewed", false), ("cas-new-cycle", true)] {
                let mut missing = cas_types::Task::new(id.into(), "Merged without reusable approval".into());
                missing.status = cas_types::TaskStatus::AwaitingMerge;
                missing.assignee = task.assignee.clone();
                missing.deliverables.factory_branch_anchor = Some("worker-tip".into());
                missing.deliverables.parked_branch = Some(observation.branch.clone());
                task_store.add(&missing).unwrap();
                if old_approval {
                    verifications.add(&cas_types::Verification::approved(
                        "ver-old".into(), id.into(), "Older cycle".into(),
                    )).unwrap();
                    cas_store::create_verification_dispatch(
                        &cas_dir, id, "worker-id", "supervisor-id",
                        chrono::Utc::now() + chrono::Duration::minutes(10),
                    ).unwrap();
                }
                let observed = crate::factory::daemon::runtime::ci_watch::DeliveryPrObservation {
                    task_id: id.into(), pr_number: 933, ..observation.clone()
                };
                apply_delivery_pr_observation(&cas_dir, &observed).unwrap();
                apply_delivery_pr_observation(&cas_dir, &observed).unwrap();
                let rows: Vec<_> = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(20).unwrap().into_iter()
                    .filter(|row| row.prompt.contains(id)).collect();
                assert_eq!(rows.len(), 1, "one recovery per immutable merge");
                assert_eq!(rows[0].target, "supervisor", "missing approval belongs to supervisor recovery");
                assert_eq!(rows[0].factory_session.as_deref(), Some("delivery-owner"));
                assert!(crate::store::open_supervisor_queue_store(&cas_dir).unwrap().peek("watcher-id", 10).unwrap().is_empty(),
                    "approval recovery must not wake the watcher supervisor");
                // pin: executable supervisor recovery must bind the exact delivery branch and task.
                assert!(rows[0].prompt.contains(&format!("factory action=worktree_merge id={} task_id={id}", observation.branch)));
                // pin: the incident was an impossible executable worker close instruction.
                assert!(!rows[0].prompt.contains(&format!("close {id} with commit_receipt=")));
                assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(&rows[0].prompt));
                assert_eq!(task_store.get(id).unwrap().status, cas_types::TaskStatus::AwaitingMerge);
            }
        }
    }

    // app-test #[test]
    pub fn delivery_merge_timeout_only_wakes_the_local_worker_owner_cas_6aa7() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
        for local_worker in [false, true] {
            let (_temp, cas_dir) = delivery_relay_fixture(local_worker);
            let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
            let mut task = cas_types::Task::new("cas-7ea6".into(), "delivery".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.assignee = Some("delivery-worker".into());
            task.deliverables.delivery_pr_number = Some(932);
            task.deliverables.delivery_pr_merge_commit = Some("merge-tip".into());
            task.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now() - chrono::Duration::minutes(10));
            task_store.add(&task).unwrap();
            relay_delivery_pr_merge_timeouts(&cas_dir);
            relay_delivery_pr_merge_timeouts(&cas_dir);
            let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
            assert!(crate::store::open_supervisor_queue_store(&cas_dir).unwrap().peek("watcher-id", 10).unwrap().is_empty(),
                "a replicated task must not wake the watcher supervisor");
            if !local_worker {
                assert!(rows.is_empty(), "foreign merge timeout must not wake locally: {rows:?}");
                continue;
            }
            assert_eq!(rows.len(), 1, "one escalation per owned merge receipt");
            assert_eq!(rows[0].target, "supervisor");
            assert_eq!(rows[0].factory_session.as_deref(), Some("delivery-owner"));
            // pin: this typed envelope kind selects merged-delivery recovery.
            assert!(rows[0].prompt.contains("kind=\"delivery_pr_merge_timeout\""));
            assert!(rows[0].prompt.contains("PR #932"));
            assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(&rows[0].prompt));
        }
    }

    /// cas-1d2a: the CI-watch persist job decoded every task, terminal ones
    /// included, on the store writer (gabber: 108 MB, held up to 5.9 s). The
    /// scan now reads live rows only, so a terminal row that cannot even be
    /// decoded must not stop a live merged delivery's escalation.
    // app-test #[test]
    pub fn delivery_merge_timeout_scan_never_reads_terminal_tasks_cas_1d2a() {
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
        let (_temp, cas_dir) = delivery_relay_fixture(true);
        let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut live = cas_types::Task::new("cas-1d2a-live".into(), "delivery".into());
        live.status = cas_types::TaskStatus::AwaitingMerge;
        live.assignee = Some("delivery-worker".into());
        live.deliverables.delivery_pr_number = Some(932);
        live.deliverables.delivery_pr_merge_commit = Some("merge-tip".into());
        live.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now() - chrono::Duration::minutes(10));
        task_store.add(&live).unwrap();
        let mut done = cas_types::Task::new("cas-1d2a-done".into(), "finished long ago".into());
        done.status = cas_types::TaskStatus::Closed;
        task_store.add(&done).unwrap();
        rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
            .execute("UPDATE tasks SET priority = 'unreadable' WHERE id = 'cas-1d2a-done'", []).unwrap();
        assert!(task_store.list(None).is_err(), "fixture: a scan of every task trips on the terminal row");

        relay_delivery_pr_merge_timeouts(&cas_dir);

        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        assert_eq!(rows.len(), 1, "the live merged delivery still escalates: {rows:?}");
        assert!(rows[0].prompt.contains("PR #932"));
    }

}

#[cfg(any(test, feature = "test-support"))]
pub mod communication_summary_tests {
    use super::lifecycle_test_hooks;

    // app-test #[tokio::test]
    pub async fn factory_teardown_reports_and_releases_unfinished_worker_cas_affc() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        for owned in [true, false] {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let repo = project.path();
        let outside = tempfile::tempdir().unwrap();
        let (writer, external, ready) = (outside.path().join("writer.sh"), outside.path().join("rows.log"), outside.path().join("ready"));
        std::fs::write(&writer, r#"i=$(( $(cat checkpoint.txt 2>/dev/null | wc -l) + 1 ))
while [ "$i" -le "$1" ]; do
  echo "row-$i" >> "$2" && echo "row-$i" >> checkpoint.txt && git add checkpoint.txt \
    && git -c core.hooksPath=/dev/null commit -qm "checkpoint row-$i" || exit 1
  i=$((i + 1))
done
"#).unwrap();
        assert!(crate::bounded_process::Command::new("mkfifo").arg(&ready).status().unwrap().success());
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        let worker = "unfinished-worker";
        let source = format!("factory/{worker}");
        git(&["init", "-b", source.as_str()]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        std::fs::write(repo.join("work.txt"), "parked\n").unwrap();
        git(&["add", "work.txt"]);
        git(&["commit", "-m", "parked"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let origin = tempfile::tempdir().unwrap();
        git(&["init", "--bare", origin.path().to_str().unwrap()]);
        git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(repo.join("dirty.txt"), "keep this\n").unwrap();
        // Ignore the store so the only dirty input is the operator's file.
        std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        let supervisor = daemon.app.supervisor_name().to_string();
        let session = daemon.session_name.clone();
        let metadata = crate::factory::session::create_metadata(
            &session, std::process::id(), &supervisor, &[], None, None, None,
        );
        daemon.session_manager.save_daemon_metadata(metadata, &root).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut lead = cas_types::Agent::new("lead-affc".into(), supervisor.clone());
        lead.role = cas_types::AgentRole::Supervisor;
        lead.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        lead.factory_session = Some(session.clone());
        agents.register(&lead).unwrap();
        crate::supervisor_continuity::record_end(&root, &lead.id, Some("prompt_input_exit")).unwrap();
        let batch = format!("sh '{}' 7 '{}'; echo $? > '{}'; exec sleep 300", writer.display(), external.display(), ready.display());
        let pty = cas_mux::Pty::spawn(worker, cas_mux::PtyConfig {
            command: "/bin/sh".into(), args: vec!["-c".into(), batch], cwd: Some(repo.to_path_buf()),
            env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        assert_eq!(std::fs::read_to_string(&ready).unwrap().trim(), "0", "7 of 31 writes checkpointed");
        let checkpoint = git(&["rev-parse", "HEAD"]);
        let worker_pid = pty.process_group_id().unwrap();
        if owned {
            crate::factory::process_groups::track(&root, worker, &session, worker_pid).unwrap();
        }
        daemon.app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
            worker, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex,
        ).unwrap());
        let mut agent = cas_types::Agent::new("worker-affc".into(), worker.into());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(session.clone());
        agent.pid = Some(worker_pid);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, worker_pid);
        agent.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.register(&agent).unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task = cas_types::Task::new("cas-unfinished".into(), "Unfinished work".into());
        task.assignee = Some(worker.into());
        task.status = cas_types::TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        agents.try_claim(&task.id, &agent.id, 1800, None).unwrap();
        daemon.listener.set_nonblocking(true).unwrap();
        let mut client = UnixStream::connect(root.join("test.sock")).unwrap();
        daemon.accept_clients().unwrap();
        // cas-7d2d: any teardown abandons a queued Commander command, and a
        // failing receipt store must not skip the teardown that follows.
        use crate::store::supervisor_commands as commands;
        let pid = std::process::id();
        let queued = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"queued-at-end","command":"compact","phase":"queued","detail":"","output":"","interactive":false},
            "at":chrono::Utc::now(),"before":"","before_command":"","reload_before":null,
            "birth":{"daemon_pid":pid,"daemon_pid_starttime":cas_runtime::process_liveness::read_pid_starttime(pid)}});
        assert!(commands::write(&root, &session, &supervisor, &queued, commands::Write::Reserve).unwrap());
        if !owned {
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute_batch("CREATE TRIGGER fail_command_receipts BEFORE UPDATE ON metadata
                WHEN new.key LIKE 'commander.command.v1.%' BEGIN SELECT RAISE(ABORT, 'forced receipt failure'); END;").unwrap();
        }
        let supervisor_name = supervisor.clone();
        daemon.cleanup().await.unwrap();
        let receipt = daemon.session_manager.ended_sessions().unwrap().remove(0);
        drop(daemon);
        let phase = commands::load(&root, &session, &supervisor_name).unwrap()[0]["receipt"]["phase"].clone();
        assert_eq!(phase, if owned { "refused" } else { "queued" }, "queued command after teardown (store failing: {})", !owned);
        let mut output = String::new();
        client.read_to_string(&mut output).unwrap();
        let recovered = tasks.get(&task.id).unwrap();
        let outcome = if owned { "stopped; held_for_recovery=1; released=0" }
            else { "stop unverified; tasks retained for recovery" };
        let mut failures = Vec::new();
        if !(output.contains(worker) && output.contains(&task.id)
            && output.contains("dirty_files=1") && output.contains("unpushed_commits=7")
            && output.contains(outcome)) {
            failures.push(format!("missing terminal teardown evidence: {output:?}"));
        }
        if owned && (recovered.status != cas_types::TaskStatus::Blocked || recovered.assignee.as_deref() != Some(worker)) {
            failures.push(format!("interrupted task not held: {:?} {:?}", recovered.status, recovered.assignee));
        }
        if owned {
            assert!(agents.get_lease(&task.id).unwrap().is_none(), "stopped worker's lease is released");
            let hold = lifecycle_test_hooks().read_hold(tasks.as_ref(), &task.id).unwrap().unwrap();
            assert_eq!(hold.who, format!("factory-session-end:{session}"));
            assert!(recovered.notes.contains(&checkpoint) && recovered.notes.contains(&repo.display().to_string()));
            assert!(tasks.list_ready().unwrap().iter().all(|ready| ready.id != task.id));
            let second = crate::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker_with_review(&root, &task.id, "second-writer");
            assert!(second.is_err(), "a replacement cannot take interrupted work anonymously");
            assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(worker));
            let mut successor = cas_types::Agent::new("successor-affc".into(), "successor-affc".into());
            successor.role = cas_types::AgentRole::Supervisor;
            agents.register(&successor).unwrap();
            env.set("CAS_AGENT_ROLE", "supervisor");
            let service = lifecycle_test_hooks().task_tools(&root, successor.id.clone());
            let payload = serde_json::json!({"branch": source, "head": checkpoint, "expected_remote": ""});
            let recover = serde_json::json!({
                "action": "recover_branch", "task_id": task.id, "payload": payload.to_string(),
            });
            service.factory(recover).await.unwrap();
            let published = crate::bounded_process::Command::new("git").arg("-C").arg(origin.path())
                .arg("rev-parse").arg(format!("refs/heads/factory/successor-affc-{}", task.id)).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&published.stdout).trim(), checkpoint);
            let receiver_path = root.join("worktrees/resumed-worker");
            git(&["worktree", "add", "-b", "factory/resumed-worker", receiver_path.to_str().unwrap(), "refs/remotes/origin/main"]);
            let mut receiver = cas_types::Agent::new("resumed-worker-id".into(), "resumed-worker".into());
            receiver.role = cas_types::AgentRole::Worker;
            receiver.parent_id = Some(successor.id.clone());
            receiver.metadata.insert("clone_path".into(), receiver_path.display().to_string());
            agents.register(&receiver).unwrap();
            let transfer = serde_json::json!({
                "action": "transfer", "id": task.id, "to_agent": receiver.name, "adopt_branch": true,
            });
            let transfer = service.task(transfer).await.unwrap();
            assert_ne!(transfer.is_error, Some(true), "{transfer:?}");
            let resumed = tasks.get(&task.id).unwrap();
            assert_eq!(resumed.assignee.as_deref(), Some("resumed-worker"));
            assert_eq!(resumed.status, cas_types::TaskStatus::Blocked, "resumption fabricates no completion");
            assert!(crate::bounded_process::Command::new("sh").arg(&writer).arg("31").arg(&external)
                .current_dir(&receiver_path).status().unwrap().success());
            let expected: Vec<_> = (1..=31).map(|row| format!("row-{row}")).collect();
            assert_eq!(std::fs::read_to_string(&external).unwrap().lines().collect::<Vec<_>>(), expected,
                "each external write lands once: 7 before the exit, 24 after adoption");
        } else {
            assert!(agents.get(&agent.id).is_ok(), "unverified stop retains its registered owner");
            assert_eq!(recovered.assignee.as_deref(), Some(worker));
        }
        if receipt.ended.reason != "prompt_input_exit" {
            failures.push(format!("wrong exit reason: {}", receipt.ended.reason));
        }
        let durable = serde_json::to_value(&receipt).unwrap();
        if !durable["ended"]["worker_states"].as_array().is_some_and(|rows| rows.iter().any(|row| {
            row.as_str().is_some_and(|line| line.contains(worker) && line.contains(&task.id)
                && line.contains("dirty_files=1") && line.contains("unpushed_commits=7")
                && line.contains(outcome))
        })) {
            failures.push(format!("missing durable worker state: {durable}"));
        }
        assert_eq!(std::fs::read_to_string(repo.join("dirty.txt")).unwrap(), "keep this\n");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        }
    }

    // app-test #[tokio::test]
    pub async fn idle_control_ticks_adopt_staged_cleanup_cas_70a2() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut agent = cas_types::Agent::new("idle-cleanup-id".into(), "idle-cleanup".into());
        agent.role = cas_types::AgentRole::Worker;
        agent.status = cas_types::AgentStatus::Shutdown;
        agent.pid = Some(i32::MAX as u32);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
        agent.metadata.insert("clone_path".into(), root.join("worktrees/idle-cleanup").display().to_string());
        agents.register(&agent).unwrap();
        lifecycle_test_hooks().retire_dead_worker_for_shutdown(&root, &agent.name, None).unwrap();
        let incoming = root.join("worker-cleanups/incoming");
        assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 1);
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        assert!(daemon.pending_spawns.is_empty() && daemon.spawn_task.is_none());
        assert!(!daemon.app.worker_worktree_cleanups_pending());
        for _ in 0..3 { daemon.process_worker_control_tick().await; }
        let remaining = std::fs::read_dir(incoming).unwrap().count();
        daemon.app.join_worker_worktree_cleanups();
        assert_eq!(remaining, 0, "an idle daemon must adopt the intent within three control ticks");
    }

    // app-test #[tokio::test]
    pub async fn factory_teardown_queues_the_supervisors_cloud_shutdown_cas_e14c() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        let mut config = crate::cloud::CloudConfig::default();
        config.endpoint = "http://127.0.0.1:9".into();
        config.token = Some("synthetic-test-token".into());
        config.save_to_cas_dir(&root).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        let supervisor = daemon.app.supervisor_name().to_string();
        let session = daemon.session_name.clone();
        let metadata = crate::factory::session::create_metadata(
            &session, std::process::id(), &supervisor, &[], None, None, None,
        );
        daemon.session_manager.save_daemon_metadata(metadata, &root).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let register = |id: &str, factory_session: &str| {
            let mut row = cas_types::Agent::new(id.into(), supervisor.clone());
            row.role = cas_types::AgentRole::Supervisor;
            row.factory_session = Some(factory_session.into());
            agents.register(&row).unwrap();
            agents.get(id).unwrap()
        };
        let ending = register("agy-supervisor", &session);
        let elsewhere = register("other-factory-supervisor", "another-factory");
        daemon.cleanup().await.unwrap();
        assert!(agents.get(&ending.id).is_err(), "teardown unregisters the supervisor");
        assert!(crate::cloud::shutdown::is_ended(&root, &ending).unwrap(), "its Cloud shutdown is queued");
        assert!(agents.get(&elsewhere.id).is_ok(), "another factory's supervisor stays registered");
        assert!(!crate::cloud::shutdown::is_ended(&root, &elsewhere).unwrap(), "and gets no shutdown");
    }

    // app-test #[tokio::test]
    pub async fn held_cleanup_cannot_hold_daemon_exit_past_budget_cas_af63() {
        use crate::factory::app::render_and_ops::epic_workers::{WorkerCleanupJob, CrashCleanupOutcome};
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        let (release, held) = std::sync::mpsc::channel::<()>();
        daemon.app.register_worker_cleanup(WorkerCleanupJob::new("held-worker".into(), std::thread::spawn(move || {
            let _ = held.recv();
            CrashCleanupOutcome { worktree: None }
        })));
        let result = tokio::time::timeout(std::time::Duration::from_secs(2),
            daemon.finish_worker_cleanup_jobs_for_exit(std::time::Duration::from_millis(100))).await;
        let still_reserved = daemon.app.crash_cleanup_pending("held-worker");
        drop(release);
        daemon.app.join_worker_worktree_cleanups();
        assert!(result.is_ok(), "held cleanup exceeded the daemon exit budget");
        assert_eq!(result.unwrap(), vec!["held-worker"]);
        assert!(still_reserved, "detaching must not allow name reuse during teardown");
    }

    // app-test #[tokio::test]
    pub async fn cas_7e24_factory_session_end_persists_summary() {
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        use cas_store::PromptQueueStore;
        let queue = cas_store::SqlitePromptQueueStore::open(&root).unwrap();
        queue.init().unwrap();
        queue.enqueue_with_session("supervisor", "worker", "body", "ended-session").unwrap();
        super::persist_communication_session_summary(root.clone(), "ended-session".into()).await;
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let summary: String = conn.query_row("SELECT summary_json FROM communication_slo_summaries WHERE factory_session='ended-session'", [], |r| r.get(0)).unwrap();
        let summary: cas_store::communication_slo::CommunicationSlos = serde_json::from_str(&summary).unwrap();
        assert_eq!(summary.lines().len(), 5);
        assert_eq!(summary.factory_session, "ended-session");
    }
}
