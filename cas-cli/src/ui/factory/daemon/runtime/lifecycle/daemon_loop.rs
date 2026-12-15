use super::{DAEMON_REFRESH_INTERVAL, delivery_ci::persist_ci_watch_results};
use crate::ui::factory::daemon::{imports::*, process, runtime};
use std::future::poll_fn;
use std::task::Poll;

/// How often the loop runs while an urgent inject is settling (cas-786a6).
const URGENT_INJECT_POLL_MS: u64 = 25;
/// Periodic control work with attached viewers and no terminal activity.
const ATTACHED_IDLE_POLL_MS: u64 = 80;
/// Cleanup gets the same grace as the director shutdown drain, never forever.
const WORKER_CLEANUP_EXIT_BUDGET: Duration = Duration::from_secs(10);

impl FactoryDaemon {
    pub fn new(config: DaemonConfig) -> anyhow::Result<Self> {
        crate::ui::factory::session::validate_daemon_start(
            &config.session_name,
            &config.factory_config.cwd,
        )?;
        #[cfg(not(target_os = "linux"))]
        crate::ui::factory::daemon::reexec::pin_startup_image(&config.session_name)?;
        // Get initial terminal size (default for daemon without terminal)
        let (cols, rows) = (120, 40);

        // Extract fields before factory_config is moved
        let project_dir = config.factory_config.cwd.to_string_lossy().to_string();
        let lead_session_id = config.factory_config.lead_session_id.clone();
        let session_summarizer = runtime::session_summarizer::SessionSummarizer::new(
            config.factory_config.ai_enrichment.clone(),
        );

        // Set factory session env var so PTY children (and their MCP servers) inherit it.
        // SAFETY: called before spawning any threads or async tasks in this process.
        unsafe { std::env::set_var("CAS_FACTORY_SESSION", &config.session_name) };

        // Create the factory app (this spawns Claude instances)
        let mut app = FactoryApp::new(config.factory_config)?;
        app.set_factory_session(config.session_name.clone());

        // Track factory session start
        crate::telemetry::track_factory_started("supervisor", app.worker_names().len());
        let initial_workers = app.worker_names().len().to_string();
        crate::telemetry::track(
            "factory_session_started",
            vec![
                ("mode", "daemon"),
                (
                    "worktrees_enabled",
                    if app.worktrees_enabled() {
                        "true"
                    } else {
                        "false"
                    },
                ),
                ("initial_workers", &initial_workers),
            ],
        );

        // Create socket
        let sock_path = socket_path(&config.session_name);

        // Ensure parent directory exists
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Create listener
        let listener = bind_factory_socket(&sock_path)?;
        listener.set_nonblocking(true)?;

        // Create GUI socket (for desktop GUI clients using JSON protocol)
        let gui_sock_path = gui_socket_path(&config.session_name);
        let gui_listener = bind_factory_socket(&gui_sock_path)?;
        gui_listener.set_nonblocking(true)?;

        // Bind WebSocket listener on localhost with OS-assigned port.
        // Use std TcpListener first (sync constructor), then convert to tokio in run().
        let ws_listener = match std::net::TcpListener::bind("127.0.0.1:0") {
            Ok(l) => {
                l.set_nonblocking(true)?;
                match tokio::net::TcpListener::from_std(l) {
                    Ok(tl) => Some(tl),
                    Err(e) => {
                        tracing::warn!("Failed to convert WS listener to tokio: {}", e);
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!("Failed to bind WS listener: {}", e);
                None
            }
        };
        let ws_port = ws_listener
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port());

        let session_manager = SessionManager::new();

        // Optionally start cloud phone-home client
        let cloud_handle = if config.phone_home {
            Self::try_start_cloud_client(&config.session_name)
        } else {
            None
        };

        // Remove orphaned team directories from previous crashed sessions
        runtime::teams::TeamsManager::cleanup_orphans();

        // Initialize native Agent Teams for inter-agent messaging (Claude CLI only).
        let teams = {
            let tm = runtime::teams::TeamsManager::new(&config.session_name);
            let worker_cwds: std::collections::HashMap<String, std::path::PathBuf> = app
                .worktree_manager()
                .map(|mgr| {
                    app.worker_names()
                        .iter()
                        .map(|name| (name.clone(), mgr.worktree_path_for_worker(name)))
                        .collect()
                })
                .unwrap_or_default();
            let lead_sid = lead_session_id.as_deref().unwrap_or(&config.session_name);
            match tm.init_team_config(
                app.worker_names(),
                app.project_path(),
                &worker_cwds,
                lead_sid,
            ) {
                Ok(()) => Some(tm),
                Err(e) => {
                    tracing::error!("Failed to init Teams config: {}", e);
                    None
                }
            }
        };

        // Bind notification socket for instant prompt queue wakeup
        let notify_rx = match cas_factory::DaemonNotifier::bind(app.cas_dir()) {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!(
                    "Failed to create notification socket, falling back to polling: {}",
                    e
                );
                None
            }
        };

        // Save session metadata (after teams init so team_name is included)
        let mut metadata = create_metadata(
            &config.session_name,
            std::process::id(),
            app.supervisor_name(),
            app.worker_names(),
            app.epic_state().epic_id(),
            Some(&project_dir),
            ws_port,
        );
        metadata.team_name = teams.as_ref().map(|t| t.team_name().to_string());
        session_manager.save_daemon_metadata(metadata, app.cas_dir())?;

        // cas-d2a2: the prompt queue's store work runs on its own job lanes.
        let queue_jobs = crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueJobs::start(app.cas_dir().to_path_buf(), app.project_scope());
        Ok(Self {
            session_name: config.session_name,
            app,
            listener,
            clients: HashMap::new(),
            next_client_id: 0,
            owner_client_id: None,
            owner_last_activity: Instant::now(),
            session_manager,
            shutdown: Arc::new(AtomicBool::new(false)),
            cols,
            rows,
            pending_resize: None,
            pending_resize_at: Instant::now(),
            compact_terminal: None,
            compact_cols: 0,
            compact_rows: 0,
            pending_spawns: VecDeque::new(),
            binding_intake: Default::default(),
            spawn_task: None,
            spawn_verifications: HashMap::new(),
            cloud_handle,
            phone_home: false,
            relay_clients: HashMap::new(),
            pane_watchers: HashMap::new(),
            pane_buffers: HashMap::new(),
            session_summarizer,
            gui_listener,
            gui_clients: HashMap::new(),
            next_gui_client_id: 0,
            ws_listener,
            ws_clients: HashMap::new(),
            terminal_exchange: Default::default(),
            next_ws_client_id: 0,
            relay_token: None,
            web_pane_sizes: HashMap::new(),
            teams,
            notify_rx,
            dead_workers: std::collections::HashSet::new(),
            recent_worker_exits: Vec::new(),
            autostaff: Default::default(),
            reported_unavailable_workers: std::collections::HashMap::new(),
            last_usage_limit_scan: None,
            open_operator_notices: std::collections::HashMap::new(),
            last_permission_request_scan: None,
            last_death_sweep: None,
            reported_permission_requests: std::collections::HashSet::new(),
            relay_jobs: Default::default(),
            last_commander_mirror_scan: None,
            work_events: Default::default(),
            queue_jobs,
        reported_auth_failed_workers: std::collections::HashMap::new(),
            last_auth_failure_scan: None,
            cancelled_spawns: std::collections::HashSet::new(),
            last_idle_message_times: HashMap::new(),
            stall_nudge_gate_checks: HashMap::new(),
            lifecycle_redelivery_attempts: HashMap::new(),
            lifecycle_redelivery_counts: HashMap::new(),
            inbox_deferred_writes: std::collections::HashMap::new(),
            urgent_wake_probes: HashMap::new(),
            urgent_injects: Default::default(),
            operator_refresh_requested: false,
            send_receipts: crate::ui::factory::daemon::runtime::send_dedupe::SendReceipts::default(),
            deferred_commander_sends: Vec::new(),
            supervisor_commands: Default::default(),
            normal_delivery_probes: HashMap::new(),
            last_pane_output_bytes: HashMap::new(),
            pane_silent_since: HashMap::new(),
            gate_activity_recorded_at: HashMap::new(),
            last_prompt_poison_sweep: Some(Instant::now()),
            resumed_epic_ids: std::collections::HashSet::new(),
            spawn_started_at: None,
            spawn_cancellation: None,
            last_spawn_queue_stall_scan: None,
            external_wake: Default::default(),
            reminder_scan_generation: 0,
            pending_ci_wakes: Vec::new(),
            reported_stalled_spawn_requests: std::collections::HashSet::new(),
        })
    }

    /// Get the shutdown flag for external control
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    /// Run the daemon main loop with TUI rendering
    pub async fn run(&mut self) -> anyhow::Result<()> {
        #[cfg(unix)]
        let _signals = process::shutdown_on_signals(Arc::clone(&self.shutdown))?;
        crate::factory_build_memory::protect_interactive_memory();
        // Backstop for every entry path: a gone client must not kill the
        // daemon (cas-5918). The process entry points set it earlier.
        crate::server_signals::ignore_sigpipe_for_server();
        // GH #1363: daemon.log otherwise holds only stderr, so a healthy
        // session that spawned no worker left it empty.
        crate::ui::factory::record_daemon_lifecycle(
            &self.session_name,
            "started",
            &format!(
                "daemon loop starting; runtime tracing goes to {}",
                self.app.cas_dir().join("logs").display()
            ),
        );
        // cas-ca22: mint this run's Commander relay token into the hub's
        // private directory; only the hub relay presenting it may carry
        // operator_verified. Without it every client is stored unverified.
        match crate::hub::HubRuntimePaths::default_for_user().and_then(|paths| {
            crate::ui::factory::relay_token::mint(paths.root(), &self.session_name)
        }) {
            Ok(token) => self.relay_token = Some(token),
            Err(error) => tracing::warn!(
                %error,
                "cas-ca22: no Commander relay token; operator messages will be stored unverified"
            ),
        }
        // Bind WebSocket listener if not already bound (fork-first and legacy paths
        // set ws_listener=None because they run before the Tokio runtime exists).
        if self.ws_listener.is_none() {
            match std::net::TcpListener::bind("127.0.0.1:0") {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    match tokio::net::TcpListener::from_std(l) {
                        Ok(tl) => {
                            let port = tl.local_addr().ok().map(|a| a.port());
                            self.ws_listener = Some(tl);
                            // Update session metadata with ws_port
                            if let Some(port) = port {
                                let meta_path =
                                    crate::ui::factory::session::metadata_path(&self.session_name);
                                if let Ok(data) = std::fs::read_to_string(&meta_path) {
                                    if let Ok(mut meta) =
                                        serde_json::from_str::<
                                            crate::ui::factory::protocol::SessionMetadata,
                                        >(&data)
                                    {
                                        meta.ws_port = Some(port);
                                        let _ = self.session_manager.save_metadata(&meta);
                                    }
                                }
                                tracing::info!("WS listener bound on 127.0.0.1:{}", port);
                            }
                        }
                        Err(e) => {
                            tracing::warn!("Failed to convert WS listener to tokio: {}", e);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to bind WS listener: {}", e);
                }
            }
        }

        // Start deferred cloud phone-home client (fork-first path defers this
        // because run_with_progress() runs before the Tokio runtime exists).
        if self.phone_home && self.cloud_handle.is_none() {
            self.cloud_handle = Self::try_start_cloud_client(&self.session_name);
        }

        let session_started_at = Instant::now();

        // Create buffer backend for rendering
        let backend = BufferBackend::with_hyperlinks(
            self.cols,
            self.rows,
            self.app.full_pane_hyperlink_map(),
        );
        let mut terminal = Terminal::new(backend)?;

        // Set initial terminal title
        set_terminal_title(self.app.project_path(), self.app.epic_state().epic_title());

        // Start recording if enabled
        if self.app.record_enabled() {
            if let Err(e) = self.app.start_recording().await {
                tracing::error!("Failed to start recording: {}", e);
            }
        }

        // Refresh intervals
        let mut last_refresh = std::time::Instant::now();
        let mut last_prompt_poll = std::time::Instant::now();
        // GitHub polling is intentionally decoupled from the two-second UI
        // refresh. The blocking CLI calls run on Tokio's blocking pool and
        // results are handed back to this loop for durable prompt enqueue.
        let mut last_ci_watch = std::time::Instant::now()
            .checked_sub(runtime::ci_watch::CI_WATCH_INTERVAL)
            .unwrap_or_else(std::time::Instant::now);
        let mut ci_watch_task: Option<
            JoinHandle<
                Result<
                    (
                        Vec<runtime::ci_watch::CiFailure>,
                        runtime::ci_watch::MergeQueuePoll,
                        Vec<(
                            runtime::ci_watch::MergeQueueEjection,
                            Option<String>,
                            bool,
                        )>,
                        Vec<runtime::ci_watch::DeliveryPrObservation>,
                        (Vec<runtime::ci_watch::CiWake>, bool),
                    ),
                    runtime::ci_watch::CiWatchError,
                >,
            >,
        > = None;
        let mut ci_watch_unavailable_reported = false;
        // cas-0f05: poll faster while a `ci_completed` reminder is pending.
        let mut ci_wake_pending = false;
        // Queue membership is intentionally process-local: the durable relay
        // key is the recovery boundary. A failed merge_group run also lets the
        // first poll after a daemon restart recover a real ejection.
        let mut last_merge_queue_membership = std::collections::BTreeSet::new();
        // Track the arm independently from queue membership. A clean PR can
        // lose both its auto-merge arm and queue entry without a merge-group
        // run, which still needs one supervisor wake.
        let mut last_auto_merge_membership = std::collections::BTreeSet::new();
        // cas-73fa: run-less queue exits awaiting their confirming poll.
        let mut last_held_queue_exits = std::collections::BTreeSet::new();
        // cas-f2ea: failed-run job and log lookups survive polls.
        let failed_run_lookups = runtime::merge_queue_ejection::FailedRunLookups::default();
        // cas-e753 (GH #1145): Violet push-wake. Claims run on the blocking
        // pool every 15 s; channel sweeps run as their own task so a slow
        // Violet read never holds up the next claim.
        let violet_wake = runtime::violet_activity::VioletWakeRuntime::start(
            self.app.cas_dir(),
            &self.session_name,
            self.app.supervisor_name(),
        )
        .map(std::sync::Arc::new);
        let mut last_violet_poll = std::time::Instant::now()
            .checked_sub(runtime::violet_activity::POLL_INTERVAL)
            .unwrap_or_else(std::time::Instant::now);
        let mut violet_error_reported = false;
        // cas-f9c7: messages from peer supervisors of this repo on other
        // machines, claimed from the Cassy Cloud peer mailbox every 15 s on
        // the blocking pool.
        let mut peer_mailbox = crate::cloud::peer_mailbox::PeerMailboxPoller::new(
            self.app.cas_dir(),
            &self.session_name,
        );
        let refresh_interval = DAEMON_REFRESH_INTERVAL;
        let poll_interval = Duration::from_millis(100);

        let mut prompt_notified = false;

        // cas-73b5 (GH #970): the loop records its progress; an OS thread
        // publishes it for `worker_status`, so a blocked pass is still seen.
        let loop_progress = runtime::loop_watchdog::LoopProgress::new();
        // cas-d2a2: the prompt queue's job lanes go into `loop.json` and the
        // wedge check.
        if let Some(lanes) = self.queue_jobs.job_lanes() {
            loop_progress.watch_jobs(lanes);
        }
        let _loop_watchdog = runtime::loop_watchdog::spawn_watchdog(
            std::sync::Arc::clone(&loop_progress),
            self.app.cas_dir().to_path_buf(),
            self.session_name.clone(),
            std::sync::Arc::clone(&self.shutdown),
        );
        // A worker's candidate request builds here, with no supervisor turn.
        let _candidate_queue = crate::factory_candidate_queue::spawn_runner(
            self.app.cas_dir().to_path_buf(),
            std::sync::Arc::clone(&self.shutdown),
        );
        let _footprint = crate::footprint_watchdog::spawn(
            self.app.cas_dir().to_path_buf(),
            self.session_name.clone(),
            std::sync::Arc::clone(&self.shutdown),
        );
        // cas-77f39 (GH #1210, factory loop v2 §5): output frames are capped
        // and coalesced; input echo is drawn at once. The caps are read once,
        // before this thread becomes a lane.
        // What the TUI draws besides pane contents, as of the last pass.
        let mut last_render_fingerprint = self.app.render_fingerprint();
        let mut render_scheduler = runtime::render_scheduler::RenderScheduler::new(
            runtime::render_scheduler::RenderCaps::from_config(
                &crate::config::Config::load(self.app.cas_dir()).unwrap_or_default(),
            ),
        );
        // cas-6931 (factory loop v2 §6): this thread is the daemon's io and
        // control lane. Steps marked below and inside the prompt queue and
        // the director apply reach the watchdog, and blocking calls made on
        // this thread are reported (report mode).
        // cas-786a6: the loop's prompt-queue handle is opened (schema init
        // once) before this thread becomes a lane, and claims a previous
        // daemon never handed off are released.
        self.app.resume_deferred_worker_cleanups();
        self.release_orphaned_claims_at_start();
        let _loop_lane = loop_progress.attach(runtime::loop_watchdog::Lane::Control);
        let mut last_reset_check = std::time::Instant::now();
        // GH #1165: store writes whose result the loop does not need on the
        // spot run on one ordered background thread, and the task-sync repair
        // the cached task store skips on open runs on its own schedule.
        let store_worker = runtime::store_worker::global();
        // cas-ee9ab / cas-223f: the refresh's store reads, health probes and
        // re-checks run as jobs on the daemon's one job runtime (the queue's),
        // never on this loop. Stall confirmation asks for probes instead of
        // running them.
        let mut director_refresh = runtime::director_refresh::DirectorRefresh::new();
        self.app.set_deferred_worker_health_probes(true);
        // cas-5e72: session-metadata writes (epic focus, worker holds) run on
        // the store worker.
        self.app.set_deferred_session_metadata_writes(true);
        let _task_sync_reconcile = runtime::store_worker::spawn_task_sync_reconcile(
            self.app.cas_dir().to_path_buf(),
            Arc::clone(&self.shutdown),
        );

        let mut pending_relay = None;
        let mut relay_open = self.cloud_handle.is_some();
        while !self.shutdown.load(Ordering::Relaxed) {
            // GH #1165: every store wait left on this thread (SQLite busy
            // handler and retries, the connection mutex, the task-sync flock)
            // shares one per-pass budget and fails fast past it. The loop
            // retries on a later pass and panels keep their last snapshot.
            // `run` is driven by `Runtime::block_on`, so this thread-local
            // scope stays on this thread across the awaits below.
            loop_progress.begin_pass();
            let pass_store_budget = cas_store::wait_budget::bound_waits_for(
                runtime::store_worker::PASS_STORE_WAIT_BUDGET,
            );
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::ClientInput);
            // Input forwarding and PTY exchange must not touch the store.
            let store_free_input = cas_store::wait_budget::forbid_store_access();
            // C6 (cas-9db0b): input forwarding and the PTY exchange are proven
            // clean, so this lane enforces here. Outside tests a blocking call
            // is recorded and logged once as an error; it never panics.
            let enforced_input = cas_store::lane_guard::enforce_here();
            // Error timeout must run in daemon mode too (not only local event loop path).
            let had_error = self.app.error_message.is_some();
            self.app.check_error_timeout();
            let error_cleared_by_timeout = had_error && self.app.error_message.is_none();

            // Accept new client connections (non-blocking)
            let new_clients = self.accept_clients()?;

            // Accept new GUI client connections (non-blocking)
            let new_gui_clients = self.accept_gui_clients();

            // Accept new WebSocket client connections (non-blocking)
            let new_ws_clients = self.accept_ws_clients().await;

            // Read and process input from clients
            let input_activity = self.process_client_input().await?;
            // cas-77f39: output from the pane that took input is its echo.
            let input_pane = input_activity
                .then(|| self.app.mux.focused_id().map(str::to_string))
                .flatten();

            // Read and process input from GUI clients
            let gui_activity = self.process_gui_client_input().await;

            // Keyframe requests join the terminal exchange, which owns capture,
            // PTY drain and frame enqueue under this loop's exclusive borrow.
            let ws_activity = self.process_ws_client_input().await;
            let bytes_processed = self.exchange_terminal(&loop_progress).await;
            let had_output = bytes_processed > 0;
            drop(enforced_input);
            drop(store_free_input);

            self.advance_queued_command();
            self.advance_reload_menu().await;
            self.refresh_supervisor_cassy_badge();
            self.advance_auto_reload();

            let summary_metadata = format!(
                "session={} role=supervisor task={}",
                self.session_name,
                self.app.epic_state().epic_title().unwrap_or("unassigned")
            );
            if let Some(summary) = self
                .session_summarizer
                .poll(&self.pane_buffers, &summary_metadata)
                .await
            {
                self.broadcast_daemon_message(
                    &crate::ui::factory::protocol::DaemonMessage::SessionSummary { summary },
                );
            }

            // Process relay events from cloud (remote terminal attach/input/detach)
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::Relay);
            self.process_relay_events(pending_relay.take()).await;

            // cas-1a4d: retry non-urgent PTY injects only after every attached
            // client surface had a chance to submit or clear its composer.
            // This stays outside process_prompt_queue so a deferred inject
            // never blocks the input loop that can make its target clean.
            // C6 (cas-9db0b): the C4a inject and C3 queue pass are proven
            // clean; the lane enforces until the queue pass ends.
            let enforced_queue = cas_store::lane_guard::enforce_here();
            self.app.mux.flush_deferred_injections().await;
            // cas-786a6 (factory loop v2 C4a): urgent injects whose pane has
            // settled type their payload now. A settle is a per-pane state;
            // no pass waits for one.
            self.advance_urgent_injects().await;

            // Poll prompt queue (on notification or timer)
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::PromptQueue);
            let prompt_tick = prompt_notified || last_prompt_poll.elapsed() >= poll_interval;
            if !prompt_tick && self.queue_jobs.has_ready() {
                // cas-d2a2: a QueueSelect finished between ticks; deliver it
                // now rather than on the next tick.
                let _ = self.process_prompt_queue().await;
            }
            if prompt_tick {
                if prompt_notified {
                    if let Some(ref mut notify) = self.notify_rx {
                        notify.drain();
                    }
                }
                let _ = self.process_prompt_queue().await;
                // The pass's sub-steps end here (cas-6931).
                loop_progress.enter(runtime::loop_watchdog::LoopPhase::PromptQueue);
                // cas-ecff: auto-drain pending lifecycle outbox (durable
                // task_lifecycle rows with prompt_delivered_at unset) so
                // partial failures recover without re-running task mutations.
                // GH #1165: on the store worker, at most one drain at a time.
                let cas_dir = self.app.cas_dir().to_path_buf();
                store_worker.submit_unique("lifecycle outbox drain", move || {
                    drain_lifecycle_outbox_once(&cas_dir)
                });
                last_prompt_poll = std::time::Instant::now();
                prompt_notified = false;
            }
            drop(enforced_queue);

            // cas-73b5: a supervisor's `restart_spawn_queue` request is applied
            // here, at most once a second.
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::SpawnQueue);
            if last_reset_check.elapsed() >= Duration::from_secs(1) {
                last_reset_check = std::time::Instant::now();
                if let Some(request) =
                    crate::factory_daemon_health::take_reset(self.app.cas_dir(), &self.session_name)
                {
                    let outcome = self.apply_spawn_queue_reset(&request);
                    loop_progress.record_reset(outcome);
                }
                self.take_supervisor_restart_request();
            }
            self.advance_supervisor_restart().await;

            // Poll spawn queue (enqueues requests, doesn't execute them)
            // Completion-driven acceptance; the ingress owns the 100ms cadence.
            if let Err(error) = self.enqueue_spawn_requests() {
                tracing::error!(%error, "cas-2702: could not accept spawn queue poll result");
            }

            // Process pending spawns (non-blocking: git ops run on background thread)
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::PendingSpawns);
            self.process_worker_control_tick().await;

            // Periodic Cassy data refresh
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::Refresh);
            let mut refreshed = false;
            // cas-786a6: Ctrl+R asks for the next snapshot now.
            let refresh_due = last_refresh.elapsed() >= refresh_interval
                || std::mem::take(&mut self.operator_refresh_requested);
            if refresh_due || director_refresh.has_finished(&mut self.queue_jobs) {
                // Collect a completed GitHub Actions snapshot in the background.
                // No supervisor action is required to notice a red run: the
                // completed result below becomes a lifecycle-wake relay.
                if ci_watch_task.is_none()
                    && last_ci_watch.elapsed()
                        >= runtime::ci_watch::ci_watch_interval(
                            ci_wake_pending,
                            !last_merge_queue_membership.is_empty(),
                        )
                {
                    let session_name = self.session_name.clone();
                    let project = self.app.project_path().to_path_buf();
                    // GH #1165: the AwaitingMerge read runs with the GitHub
                    // calls on the blocking pool, not on this loop.
                    let watch_cas_dir = self.app.cas_dir().to_path_buf();
                    let previously_queued = last_merge_queue_membership.clone();
                    let previously_armed = last_auto_merge_membership.clone();
                    let previously_held = last_held_queue_exits.clone();
                    let failed_run_lookups = failed_run_lookups.clone();
                    let mut watched_branches =
                        std::collections::BTreeSet::from(["main".to_string()]);
                    if let Some(manager) = self.app.worktree_manager() {
                        watched_branches.extend(
                            self.app
                                .worker_names()
                                .iter()
                                .map(|worker| manager.branch_name_for_worker(worker)),
                        );
                    } else if let Some(branch) = crate::cloud::presence::checked_out_branch(&project)
                        && branch.starts_with("factory/")
                    {
                        watched_branches.insert(branch);
                    }
                    let retry_runtime = tokio::runtime::Handle::current();
                    ci_watch_task = Some(tokio::task::spawn_blocking(move || {
                        // Durable merge intents are independent of reminders and
                        // model turns. Run normal admission on the blocking pool.
                        if let Err(error) = retry_runtime.block_on(
                            crate::factory_ci_retry::retry_pending(&watch_cas_dir, &session_name)
                        ) {
                            tracing::warn!(%error, "CI merge retry scan failed");
                        }
                        // GH #2282: parked deliveries already on their target close here.
                        if let Err(error) = retry_runtime.block_on(
                            crate::factory_delivery_wake::reconcile_contained(&watch_cas_dir, &session_name)
                        ) {
                            tracing::warn!(%error, "contained delivery reconcile deferred");
                        }
                        // cas-30c2: a worker's push to a parked delivery's branch.
                        if let Err(error) = crate::factory_delivery_wake::follow_parked_pushes(&watch_cas_dir, &session_name) {
                            tracing::warn!(%error, "parked push follow deferred");
                        }
                        // cas-c24e: the poll's GitHub reads, shared with
                        // `cas factory ci-watch-dry-run` so their cost is measurable.
                        let runtime::ci_watch::GithubPoll {
                            failures,
                            mut queue_poll,
                            ejections,
                            delivery_pr_observations,
                            ci_wakes,
                            ci_rearms,
                            retry_flakes,
                            completed_runs,
                        } = runtime::ci_watch::read_github(
                            &watch_cas_dir,
                            &project,
                            &session_name,
                            &watched_branches,
                            &previously_queued,
                            &previously_armed,
                            &previously_held,
                            &failed_run_lookups,
                        )?;
                        // cas-dab7: runner-caused queue exits go back in the queue.
                        let mut requeue_transport = None;
                        let ejections = runtime::merge_queue_ejection::requeue_infra_exits(&watch_cas_dir, ejections, |pr, head| {
                            if requeue_transport.is_none() {
                                requeue_transport = Some(runtime::ci_watch::GhCiTransport::from_project(&project)?);
                            }
                            requeue_transport.as_ref().expect("set above").requeue(pr, head)
                        });
                        runtime::merge_queue_ejection::file_retry_flakes(&watch_cas_dir, &retry_flakes);
                        // cas-a047: the same red twice on a shared branch holds it.
                        if !completed_runs.is_empty() {
                            match runtime::ci_watch::GhCiTransport::from_project(&project) {
                                Ok(transport) => crate::deterministic_red::observe(
                                    &watch_cas_dir, &session_name, &transport, &completed_runs,
                                ),
                                Err(error) => tracing::debug!(%error, "deterministic-red check skipped"),
                            }
                        }
                        // cas-30c2: a green parked tip nobody has merged.
                        if !completed_runs.is_empty()
                            && let Err(error) = crate::factory_delivery_wake::wake_green_unmerged(
                                &watch_cas_dir, &session_name, &completed_runs,
                            )
                        {
                            tracing::warn!(%error, "green unmerged delivery sweep deferred");
                        }
                        for (supervisor, task, filter) in ci_rearms {
                            if let Err(error) = crate::factory_delivery_wake::arm_event(
                                &watch_cas_dir, &supervisor, &task, "ci_completed", &filter, true,
                            ) {
                                tracing::error!(%task, %error, "CI rerun completion wake not armed");
                            }
                        }
                        // Reuse this existing bounded background read. Presence
                        // publishes the local snapshot; the control loop does
                        // no inventory I/O and adds no GitHub request.
                        crate::cloud::peers_detail::save_pr_snapshot(
                            &watch_cas_dir, std::mem::take(&mut queue_poll.observed_prs), chrono::Utc::now(),
                        );
                        Ok((failures, queue_poll, ejections, delivery_pr_observations, ci_wakes))
                    }));
                    last_ci_watch = std::time::Instant::now();
                }

                if ci_watch_task.as_ref().is_some_and(JoinHandle::is_finished) {
                    let task = ci_watch_task.take().expect("checked above");
                    match task.await {
                        Ok(Ok((
                            failures,
                            queue_poll,
                            ejections,
                            delivery_pr_observations,
                            (ci_wakes, pending),
                        ))) => {
                            ci_watch_unavailable_reported = false;
                            ci_wake_pending = pending;
                            self.pending_ci_wakes.extend(ci_wakes);
                            last_merge_queue_membership = queue_poll.queued_prs;
                            last_auto_merge_membership = queue_poll.auto_merge_prs;
                            last_held_queue_exits = queue_poll.held_exits;
                            // GH #1165: persisting the results is store work;
                            // it runs on the store worker, in order.
                            let cas_dir = self.app.cas_dir().to_path_buf();
                            let session_name = self.session_name.clone();
                            let lane_failures = queue_poll.pr_lane_failures;
                            store_worker.submit("ci watch results", move || {
                                persist_ci_watch_results(
                                    &cas_dir,
                                    &session_name,
                                    delivery_pr_observations,
                                    ejections,
                                    lane_failures,
                                    failures,
                                )
                            });
                        }
                        Ok(Err(error)) => {
                            if !ci_watch_unavailable_reported {
                                tracing::warn!(%error, "GitHub CI watcher unavailable; retrying silently on its next cadence");
                                ci_watch_unavailable_reported = true;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "GitHub CI watcher background task failed")
                        }
                    }
                }

                self.binding_intake.reap_sweep().await;
                if let Some(violet) = violet_wake.as_ref() {
                    // cas-9021: each tick and sweep reads the durable intake
                    // gate per channel; the v2 managed reader is never gated.
                    if self.binding_intake.tick.is_none()
                        && last_violet_poll.elapsed() >= runtime::violet_activity::POLL_INTERVAL
                    {
                        let violet = std::sync::Arc::clone(violet);
                        self.binding_intake.tick =
                            Some(tokio::task::spawn_blocking(move || violet.tick_blocking()));
                        last_violet_poll = std::time::Instant::now();
                    }
                    if self.binding_intake.tick.as_ref().is_some_and(JoinHandle::is_finished) {
                        match self.binding_intake.tick.take().expect("checked above").await {
                            Ok((report, sweeps, presence)) => {
                                if report.wakes > 0 {
                                    runtime::delivery::wake_daemon_after_enqueue(self.app.cas_dir());
                                    tracing::info!(
                                        wakes = report.wakes,
                                        admitted = report.admitted,
                                        "queued Violet Slack-activity wake for supervisor"
                                    );
                                }
                                if !report.denied.is_empty() {
                                    tracing::debug!(denied = ?report.denied, "Cloud denied Violet activity claim for project");
                                }
                                if report.errors.is_empty() {
                                    violet_error_reported = false;
                                } else if !violet_error_reported {
                                    tracing::warn!(errors = ?report.errors, "Violet activity relay unavailable; retrying silently on its next cadence");
                                    violet_error_reported = true;
                                }
                                if let Some(presence) = presence
                                    && self.binding_intake.sweep.is_none()
                                {
                                    let violet = std::sync::Arc::clone(violet);
                                    let cas_dir = self.app.cas_dir().to_path_buf();
                                    self.binding_intake.sweep = Some(tokio::spawn(async move {
                                        let registration = presence.agent_id.clone();
                                        if violet.sweep(sweeps, presence).await? > 0 {
                                            runtime::delivery::wake_daemon_after_enqueue(&cas_dir);
                                        }
                                        tokio::task::spawn_blocking(move || violet.reconcile_reactions(&registration))
                                            .await.map_err(|error| format!("source status pass did not finish: {error}"))?;
                                        Ok(())
                                    }));
                                }
                            }
                            Err(error) => {
                                self.binding_intake.failed(format!("legacy tick did not finish: {error}"));
                                tracing::warn!(%error, "Violet activity poll task failed")
                            }
                        }
                    }
                }

                self.finish_binding_intake_replies();

                if let Some(report) = peer_mailbox.poll(std::time::Instant::now()).await
                    && report.delivered > 0
                {
                    runtime::delivery::wake_daemon_after_enqueue(self.app.cas_dir());
                    tracing::info!(
                        delivered = report.delivered,
                        rejected = report.rejected,
                        "queued peer supervisor messages from Cassy Cloud"
                    );
                }

                // A successful PTY spawn is not a verified worker. Confirm the
                // harness reached Cassy registration (or surface a bounded
                // timeout) on the existing two-second lifecycle cadence.
                loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshSpawnVerify);
                self.reconcile_spawn_verifications().await;
                // cas-f9e8 telemetry: the gap between the previous refresh
                // and this one is Channel C's worst-case delivery latency
                // for director-generated events. Logged at debug; enable
                // via `RUST_LOG=cas::coordination=debug`.
                let tick_interval_ms = last_refresh.elapsed().as_secs_f64() * 1000.0;
                if refresh_due {
                    last_refresh = std::time::Instant::now();
                    // cas-1b4d: a closed rapid-response window back-fills its
                    // skipped checks; the store work runs off this loop.
                    let cas_dir = self.app.cas_dir().to_path_buf();
                    if cas_dir.join(crate::rapid_response::STATE_FILE).exists() {
                        let supervisor = self.app.supervisor_name().to_string();
                        let session = self.session_name.clone();
                        tokio::task::spawn_blocking(move || {
                            runtime::queue_and_events::backfill_closed_rapid_response_windows(
                                &cas_dir, &supervisor, &session,
                            )
                        });
                    }
                }
                // cas-ee9ab: the director reads run on a background thread.
                // This pass starts one when due and applies whichever read
                // has finished; panels are stale by at most one refresh.
                refreshed = self
                    .director_refresh_pass_with(
                        &mut director_refresh,
                        refresh_due,
                        store_worker,
                        &loop_progress,
                        tick_interval_ms,
                    )
                    .await;
            }

            // Apply debounced resize after 100ms of no new resize events
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::Render);
            let mut resize_applied = false;
            if let Some((cols, rows)) = self.pending_resize {
                if self.pending_resize_at.elapsed() >= Duration::from_millis(100) {
                    tracing::info!("Applying debounced resize: {}x{}", cols, rows);

                    // Determine if we have full-mode clients that need the full layout resize
                    let has_full_clients = self
                        .clients
                        .values()
                        .any(|c| c.view_mode == ClientViewMode::Full);

                    if has_full_clients {
                        // Use the largest full-mode client dimensions for the full layout
                        let (full_cols, full_rows) = self.dims_for_mode(ClientViewMode::Full);
                        if full_cols > 0 && full_rows > 0 {
                            self.cols = full_cols;
                            self.rows = full_rows;
                            let _ = self.app.handle_resize(full_cols, full_rows);
                        }
                    } else if cols >= COMPACT_WIDTH_THRESHOLD {
                        // No explicit full clients but this resize is full-sized
                        self.cols = cols;
                        self.rows = rows;
                        let _ = self.app.handle_resize(cols, rows);
                    }

                    // Update compact terminal dimensions if compact clients exist
                    let has_compact_clients = self
                        .clients
                        .values()
                        .any(|c| c.view_mode == ClientViewMode::Compact);

                    if has_compact_clients {
                        let (cc, cr) = self.dims_for_mode(ClientViewMode::Compact);
                        if cc > 0 && cr > 0 && (cc != self.compact_cols || cr != self.compact_rows)
                        {
                            self.compact_cols = cc;
                            self.compact_rows = cr;
                            // Resize supervisor PTY to fit compact layout if no full clients
                            // are connected (phone is the only viewer)
                            if !has_full_clients {
                                let sup_rows = cr.saturating_sub(1); // 1 for status bar
                                let sup_cols = cc;
                                let sup_name = self.app.supervisor_name().to_string();
                                if let Some(pane) = self.app.mux.get_mut(&sup_name) {
                                    let _ = pane.resize(sup_rows, sup_cols);
                                }
                            }
                            // Rebuild compact terminal
                            let backend = BufferBackend::with_hyperlinks(
                                cc,
                                cr,
                                self.app.compact_pane_hyperlink_map(),
                            );
                            self.compact_terminal = Some(Terminal::new(backend)?);
                        }
                    }

                    // Reconcile panes that also have GUI/WS/web viewers
                    // against the dashboard allocation.
                    self.reconcile_viewer_constrained_panes();

                    // Rebuild pane ring buffers from the virtual terminal's
                    // current state — after resize the vt reflows content to
                    // the new dimensions, so we snapshot that and re-encode
                    // as ANSI bytes. This preserves history for web viewers.
                    self.rebuild_pane_buffers_from_snapshots();

                    self.pending_resize = None;
                    resize_applied = true;
                }
            }

            // Check if full-mode clients need a full redraw
            let needs_full_redraw = self
                .clients
                .values()
                .any(|c| c.view_mode == ClientViewMode::Full && c.needs_full_redraw);
            if needs_full_redraw || resize_applied {
                // Resize the backend to match current dimensions
                terminal.backend_mut().resize(self.cols, self.rows);
                terminal.autoresize()?;
                // When a client needs a full redraw (new connection, buffer overflow),
                // reset the terminal's diff state so the next draw() produces a
                // complete frame. Without this, autoresize() is a no-op when dims
                // haven't changed, and draw() emits only a diff against the previous
                // frame—which the new client doesn't have (its screen is blank).
                if needs_full_redraw {
                    terminal.clear()?;
                }
                for client in self.clients.values_mut() {
                    if client.view_mode == ClientViewMode::Full {
                        client.needs_full_redraw = false;
                    }
                }
            }

            // Check if compact clients need a full redraw
            let needs_compact_redraw = self
                .clients
                .values()
                .any(|c| c.view_mode == ClientViewMode::Compact && c.needs_full_redraw);
            if needs_compact_redraw || resize_applied {
                if let Some(ref mut ct) = self.compact_terminal {
                    ct.backend_mut()
                        .resize(self.compact_cols, self.compact_rows);
                    ct.autoresize()?;
                    if needs_compact_redraw {
                        ct.clear()?;
                    }
                }
                for client in self.clients.values_mut() {
                    if client.view_mode == ClientViewMode::Compact {
                        client.needs_full_redraw = false;
                    }
                }
            }

            // Suppress rendering while a resize is pending (debouncing).
            // Rendering at the old size while the terminal is already a new size
            // produces visual garbage. Wait for the debounce to settle.
            let resize_pending = self.pending_resize.is_some();

            // Send periodic state updates to GUI and WS clients on refresh
            if refreshed && (!self.gui_clients.is_empty() || !self.ws_clients.is_empty()) {
                self.send_state_update();
            }

            let spawning = self.app.spawning_count > 0;
            // cas-6931: the watchdog's badge (worst slow step, or a live job
            // wedge). It changes at most once a second. This loop cannot show
            // its own wedge: when it gets here, the wedge is over.
            let loop_health_changed = self.app.set_loop_health(loop_progress.status_line());
            // cas-77f39 (GH #1210): a frame is drawn when the render scheduler
            // says so. Input and its echo draw now; other changes coalesce
            // within 16 ms; pane output is capped per focus and never draws
            // for a pane that is not on screen.
            let frame_now = std::time::Instant::now();
            if input_activity {
                render_scheduler.note_input(input_pane.as_deref(), frame_now);
            }
            for pane in self.terminal_exchange.take_output_panes() {
                let view = if !self.app.pane_on_screen(&pane) {
                    runtime::render_scheduler::PaneView::Hidden
                } else if self.app.mux.focused_id() == Some(pane.as_str()) {
                    runtime::render_scheduler::PaneView::Focused
                } else {
                    runtime::render_scheduler::PaneView::Unfocused
                };
                render_scheduler.note_output(&pane, view, frame_now);
            }
            let layout_changed = loop_health_changed
                || gui_activity
                || ws_activity
                || refreshed
                || new_clients
                || new_gui_clients
                || new_ws_clients
                || needs_full_redraw
                || needs_compact_redraw
                || resize_applied
                || error_cleared_by_timeout;
            // Spawn completion, crash banners and pane-set changes used to
            // ride on pane output (cas-77f39 review).
            let render_fingerprint = self.app.render_fingerprint();
            let state_changed = render_fingerprint != last_render_fingerprint;
            last_render_fingerprint = render_fingerprint;
            if layout_changed || state_changed {
                render_scheduler.note_layout();
            }
            // The spawn spinner and a loading dialog animate at <= 10 fps.
            if spawning || self.app.task_dialog_load.is_loading() {
                render_scheduler.note_animation();
            }
            // A pending resize keeps its causes for the frame after it.
            let frame = if resize_pending {
                None
            } else {
                render_scheduler.take_frame(frame_now)
            };
            let mut frame_bytes = 0usize;
            // GH #1165: drawing must not touch the store.
            let store_free_draw = cas_store::wait_budget::forbid_store_access();
            if frame.is_some() {
                // Render full TUI for full-mode clients (and relay clients)
                let has_full_clients = self
                    .clients
                    .values()
                    .any(|c| c.view_mode == ClientViewMode::Full);
                let has_relay = self.has_relay_clients();
                if has_full_clients || has_relay {
                    terminal.draw(|f| self.app.render(f))?;
                    if let Some(state) = self.app.full_host_cursor_state() {
                        terminal.backend_mut().set_cursor_style(state)?;
                    }
                    let output = terminal.backend_mut().take_buffer();
                    frame_bytes += output.len();
                    if !output.is_empty() {
                        if has_full_clients {
                            self.broadcast_output_to(&output, ClientViewMode::Full);
                        }
                        if has_relay {
                            self.broadcast_relay_output(&output);
                        }
                    }
                }

                // Render compact TUI for compact-mode clients
                let has_compact_clients = self
                    .clients
                    .values()
                    .any(|c| c.view_mode == ClientViewMode::Compact);
                if has_compact_clients {
                    if let Some(ref mut ct) = self.compact_terminal {
                        ct.draw(|f| self.app.render_compact(f))?;
                        if let Some(state) = self.app.compact_host_cursor_state() {
                            ct.backend_mut().set_cursor_style(state)?;
                        }
                        let output = ct.backend_mut().take_buffer();
                        frame_bytes += output.len();
                        if !output.is_empty() {
                            self.broadcast_output_to(&output, ClientViewMode::Compact);
                        }
                    }
                }
            }
            // An empty diff sends nothing and is not a frame.
            if let Some(frame) = frame
                && frame_bytes > 0
            {
                loop_progress.record_frame(frame.cause.name(), frame.coalesced, frame_bytes);
            }
            // Flush any pending client output even if nothing new was rendered
            if !self.clients.is_empty() && self.clients.values().any(|c| !c.output_buf.is_empty()) {
                self.flush_client_output();
            }

            // Flush pending GUI client output
            if !self.gui_clients.is_empty()
                && self.gui_clients.values().any(|c| !c.write_buf.is_empty())
            {
                self.flush_gui_client_output();
            }

            // Flush pending WebSocket client output
            self.serve_ws_clients().await;

            // GH #1196: an operator send can tell from loop.json that no
            // Commander client is connected.
            loop_progress.set_commander_clients(self.ws_clients.len());
            loop_progress.set_spawn_snapshot(
                self.pending_spawns.len(),
                self.spawn_task.as_ref().map(|(name, ..)| {
                    let started = self
                        .spawn_started_at
                        .map(|started| {
                            chrono::Utc::now()
                                - chrono::Duration::from_std(started.elapsed()).unwrap_or_default()
                        })
                        .unwrap_or_else(chrono::Utc::now);
                    (name.clone(), started)
                }),
            );
            drop(store_free_draw);
            loop_progress.complete_pass();
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::Idle);
            drop(pass_store_budget);

            let has_render_client = !self.clients.is_empty() || self.has_relay_clients();
            let has_any_client = has_render_client
                || !self.gui_clients.is_empty()
                || !self.ws_clients.is_empty();
            self.app.viewers_attached = has_any_client;
            let sleep_ms = if !has_any_client {
                500 // Headless: no rendering needed
            } else if had_output {
                4
            } else if input_activity || gui_activity || ws_activity {
                8
            } else if spawning || self.spawn_task.is_some() || !self.pending_spawns.is_empty() {
                16 // Poll for provisioning completion; frames still obey the spinner cap.
            } else if resize_pending || (has_render_client && render_scheduler.pending()) {
                8
            } else {
                ATTACHED_IDLE_POLL_MS
            };
            // cas-786a6: a settling urgent inject is advanced promptly; its
            // readiness is judged once per pass.
            let sleep_ms = if self.app.mux.has_pending_injects() {
                sleep_ms.min(URGENT_INJECT_POLL_MS)
            } else {
                sleep_ms
            };
            let sleep_dur = Duration::from_millis(sleep_ms);
            let wait_for_io = has_any_client && sleep_ms > 8;
            let notify = &mut self.notify_rx;
            let cloud = self.cloud_handle.as_ref();
            let local = self.clients.values().map(|client| &client.stream)
                .chain(self.gui_clients.values().map(|client| &client.stream));
            let ws_clients = &mut self.ws_clients;
            let mux = &mut self.app.mux;
            tokio::select! {
                biased;
                result = async { notify.as_mut().expect("notification enabled").recv().await },
                    if notify.is_some() =>
                {
                    if result.is_ok() {
                        prompt_notified = true;
                    }
                }
                event = async { cloud.expect("relay enabled").recv_relay().await },
                    if relay_open && wait_for_io =>
                {
                    relay_open = event.is_some();
                    pending_relay = event;
                }
                // Peek only while backed off. Live traffic retains its short
                // coalescing sleeps, and the regular input/PTY pass owns drains.
                _ = poll_fn(|cx| {
                    if local.clone().any(|stream| {
                        if let Poll::Ready(Ok(mut ready)) = stream.poll_read_ready(cx) {
                            ready.clear_ready();
                            true
                        } else {
                            false
                        }
                    })
                        || ws_clients.values_mut().any(|client| {
                            std::pin::Pin::new(&mut client.stream).poll_peek(cx).is_ready()
                        })
                        || mux.panes_mut().any(|pane| pane.poll_pty_ready(cx).is_ready())
                    {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                }), if wait_for_io => {}
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }
        crate::ui::factory::record_daemon_lifecycle(
            &self.session_name,
            "stopping",
            "shutdown requested (empty factory, confirmed Exit, quit or signal; the cause is in the runtime log); tearing down",
        );

        // End only this session's Violet watches before removing its liveness
        // receipt. Mark stopping without waiting for an in-flight HTTP claim;
        // that tick finishes retirement, and later ticks cannot reopen it.
        if let Some(violet) = violet_wake.as_ref() {
            let violet = std::sync::Arc::clone(violet);
            match tokio::task::spawn_blocking(move || violet.stop_blocking()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::warn!(%error, "could not stop session Violet watches"),
                Err(error) => tracing::warn!(%error, "Violet session stop task failed"),
            }
        }
        // cas-ef94: a cleanly stopped daemon leaves no consumer receipt.
        runtime::violet_consumer::retire(self.app.cas_dir(), &self.session_name);

        // cas-223f review M4: prompts waiting for their fresh re-check are not
        // dropped at shutdown. Finished re-checks are delivered as decided;
        // ones that never reported are re-checked here, as the inject loop
        // did before cas-223f.
        self.drain_director_deliveries_for_shutdown(
            &mut director_refresh, store_worker, Duration::from_secs(10),
        ).await;
        drop(director_refresh);
        // Keep warning writes alive while exit waits for owned filesystem jobs.
        // At the deadline, unfinished jobs detach with durable recovery intents.
        self.finish_worker_cleanup_jobs_for_exit(WORKER_CLEANUP_EXIT_BUDGET).await;
        self.finish_shutdown_writes(store_worker, Duration::from_secs(5));

        // Stop recording if it was enabled
        if self.app.record_enabled() {
            if let Err(e) = self.app.stop_recording().await {
                tracing::error!("Failed to stop recording: {}", e);
            }

            // Upload recordings to cloud (best-effort, before disconnect)
            self.upload_recordings();
        }

        // Cleanup
        let cleanup_result = self.cleanup().await;

        // Shutdown is outside the control loop. Keep store I/O on Blocking;
        // retirement events preserve worker exposure after registry cleanup.
        persist_communication_session_summary(self.app.cas_dir().to_path_buf(), self.session_name.clone()).await;

        let duration_secs = session_started_at.elapsed().as_secs().to_string();
        let final_workers = self.app.worker_names().len().to_string();
        crate::telemetry::track(
            "factory_session_ended",
            vec![
                ("mode", "daemon"),
                (
                    "status",
                    if cleanup_result.is_ok() {
                        "ok"
                    } else {
                        "error"
                    },
                ),
                ("duration_secs", &duration_secs),
                ("final_workers", &final_workers),
            ],
        );

        crate::ui::factory::record_daemon_lifecycle(
            &self.session_name,
            "exited",
            &match &cleanup_result {
                Ok(()) => "teardown complete".to_string(),
                Err(error) => format!("teardown finished with an error: {error}"),
            },
        );
        cleanup_result?;

        Ok(())
    }

    /// Run the worker-action phase of one real control-loop pass.
    pub(super) async fn process_worker_control_tick(&mut self) {
        // Incoming cleanup intents are independent of the spawn FIFO. Poll
        // their small metadata queue even when the daemon has no other work.
        if self.spawn_task.is_some() || !self.pending_spawns.is_empty() {
            // This path already polls before processing the spawn FIFO.
            self.process_pending_spawns().await;
        } else {
            self.poll_worker_cleanup_jobs_at(Instant::now());
        }
    }

    /// Drain owned cleanup without letting a hung job prevent daemon teardown.
    pub(super) async fn finish_worker_cleanup_jobs_for_exit(&mut self, budget: Duration) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + budget;
        while self.app.worker_cleanup_threads_running() {
            self.poll_worker_cleanup_jobs_at(Instant::now());
            if self.app.worker_cleanup_threads_running() {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() { return self.app.detach_unfinished_worker_cleanups(); }
                tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
            }
        }
        self.app.join_worker_worktree_cleanups();
        Vec::new()
    }

    /// Release daemon-owned resources and end this factory session.
    pub(super) async fn cleanup(&mut self) -> anyhow::Result<()> {
        // Teardown ends every queued command. Recording that is best-effort:
        // a failing receipt store must never skip the teardown below.
        if let Err(error) = self.abandon_queued_supervisor_commands() {
            tracing::warn!(%error, "could not record abandoned Commander commands");
        }
        // Stop the isolated provisioner before any asynchronous shutdown waits.
        // This group never contains the supervisor or live worker harnesses.
        self.cancel_provisioning();

        // cas-ca22: retire this run's Commander relay token.
        if self.relay_token.take().is_some()
            && let Ok(paths) = crate::hub::HubRuntimePaths::default_for_user()
        {
            crate::ui::factory::relay_token::remove(paths.root(), &self.session_name);
        }

        // Clean up notification socket
        if let Some(ref notify) = self.notify_rx {
            notify.cleanup();
        }

        // Clean up native Agent Teams directory
        if let Some(ref teams) = self.teams {
            teams.cleanup();
        }

        // Disconnect cloud phone-home client
        self.disconnect_cloud();

        // Retain the lane before worker registrations/panes are destroyed.
        if let Ok(agents) = open_agent_store(self.app.cas_dir())
            && let Ok(rows) = agents.list(None)
        {
            for agent in rows.iter().filter(|a| a.role == cas_types::AgentRole::Supervisor && a.factory_session.as_deref() == Some(self.session_name.as_str())) {
                if let Err(error) = crate::supervisor_continuity::record_end(self.app.cas_dir(), &agent.id, None) {
                    tracing::warn!(%error, "could not retain factory shutdown handoff");
                }
            }
        }

        // Kill all PTY process groups. Snapshot worker PGIDs first so their
        // durable ownership records can be removed only after death is
        // confirmed; any survivor stays visible to gc_report.
        let worker_names = self.app.worker_names().to_vec();
        let ownership = crate::ui::factory::process_groups::list(self.app.cas_dir())
            .unwrap_or_default().into_iter()
            .filter(|record| record.factory_session == self.session_name)
            .collect::<Vec<_>>();
        let mut names = worker_names;
        names.extend(ownership.iter().map(|record| record.worker_name.clone()));
        names.sort(); names.dedup();
        // Measure while registrations and worktrees still identify the work.
        let agents = open_agent_store(self.app.cas_dir()).and_then(|store| Ok(store.list(None)?))
            .unwrap_or_default();
        let worker_states: Vec<_> = names.iter().map(|name| {
            let rows: Vec<_> = agents.iter().filter(|agent| agent.name == *name
                && agent.factory_session.as_deref() == Some(self.session_name.as_str())).collect();
            let state = rows.iter().max_by_key(|agent| agent.last_heartbeat)
                .map(|agent| {
                    let state = crate::mcp::tools::service::factory_ops::worker_shutdown_state(self.app.cas_dir(), agent);
                    match agent.metadata.get("clone_path").and_then(|path| git_head(std::path::Path::new(path))) {
                        Some(tip) => format!("{state}; tip={tip}"),
                        None => state,
                    }
                })
                .unwrap_or_else(|| format!("{name}: tasks=unknown; dirty_files=unknown; unpushed_commits=unknown (registration unavailable)"));
            (name.clone(), state, rows.iter().map(|agent| agent.id.clone()).collect::<Vec<_>>())
        }).collect();
        let mut ended = crate::ui::factory::session::SessionEndOutcome {
            at: String::new(), reason: "unknown".into(),
            workers_stopped: Vec::new(), orphans: Vec::new(), unverified: Vec::new(),
            worker_states: Vec::new(),
        };
        // Hooks may already have unregistered the supervisor; retain their original reason.
        if let Ok(store) = cas_store::SqliteAgentStore::open(self.app.cas_dir())
            && let Ok(rows) = store.recent_session_ends(&cas_types::Agent::get_or_generate_machine_id(), 100)
            && let Ok(bytes) = std::fs::read(crate::ui::factory::session::metadata_path(&self.session_name))
            && let Ok(metadata) = serde_json::from_slice::<crate::ui::factory::protocol::SessionMetadata>(&bytes)
            && let Some(row) = rows.into_iter().find(|row| row.factory_session.as_deref() == Some(self.session_name.as_str())
                && row.name == self.app.supervisor_name()
                && crate::ui::factory::session::supervisor_end_is_current(
                    &metadata, self.app.mux.pane_process_group_id(self.app.supervisor_name()),
                    row.pid, row.pid_starttime, &row.registered_at))
        {
            ended.reason = row.reason;
        }
        self.app.mux.kill_all();
        for record in &ownership {
            self.app.untrack_worker_process_group_if_gone(record.pgid).await;
        }
        for (name, state, agent_ids) in worker_states {
            let records: Vec<_> = ownership.iter().filter(|record| record.worker_name == name).collect();
            use crate::ui::factory::process_groups::{ProcessGroupStatus, status};
            let outcome = if records.iter().any(|record| status(record) == ProcessGroupStatus::Live) {
                ended.orphans.push(name.clone());
                "still running; tasks retained".to_string()
            } else if !records.is_empty() && records.iter().all(|record| status(record) == ProcessGroupStatus::Gone) {
                ended.workers_stopped.push(name.clone());
                use crate::ui::factory::app::render_and_ops::epic_workers as bindings;
                let interruption = bindings::Interruption {
                    session: &self.session_name, reason: &ended.reason, evidence: &state,
                };
                let (mut held, mut released) = (0, 0);
                for holder in std::iter::once(&name).chain(agent_ids.iter().filter(|id| **id != name)) {
                    let settled = bindings::settle_interrupted_worker_tasks(self.app.cas_dir(), holder, &interruption);
                    (held, released) = (held + settled.held, released + settled.released);
                }
                format!("stopped; held_for_recovery={held}; released={released}")
            } else {
                ended.unverified.push(name.clone());
                "stop unverified; tasks retained for recovery".to_string()
            };
            ended.worker_states.push(format!("{state}; {outcome}"));
        }
        ended.at = chrono::Utc::now().to_rfc3339();
        let retained_workers: std::collections::HashSet<_> = ended.orphans.iter()
            .chain(&ended.unverified).cloned().collect();
        let shutdown_report = if ended.worker_states.is_empty() { String::new() } else {
            format!("\r\nFactory session ended ({}).\r\n{}\r\n", ended.reason, ended.worker_states.join("\r\n"))
        };
        if let Err(error) = self.session_manager.record_ended(&self.session_name, ended) {
            tracing::warn!(%error, "could not retain Commander session-end receipt");
        }

        // A shutdown ends every hold; cancel worker reminders before their
        // agents are unregistered.
        self.app.cancel_worker_reminders_at_shutdown(&self.session_name);

        // Unregister all factory agents (supervisor + workers)
        if let Ok(agent_store) = open_agent_store(self.app.cas_dir()) {
            // Collect all agent names to unregister
            let mut names_to_unregister = vec![self.app.supervisor_name().to_string()];
            names_to_unregister.extend(self.app.worker_names().iter().cloned());

            // Query agent store directly instead of using cached director_data
            // to ensure we find all agents, including those registered after cache refresh
            if let Ok(all_agents) = agent_store.list(None) {
                for name in &names_to_unregister {
                    if retained_workers.contains(name) {
                        continue; // Their task owner remains available for recovery.
                    }
                    for agent in all_agents.iter().filter(|a| {
                        a.name == *name
                            && a.factory_session.as_deref() == Some(self.session_name.as_str())
                    }) {
                        crate::cloud::shutdown::enqueue_supervisor_exit(self.app.cas_dir(), agent);
                        if let Err(e) = agent_store.unregister(&agent.id) {
                            tracing::warn!("Failed to unregister agent {}: {}", name, e);
                        }
                    }
                }
            }
        }

        // Remove session metadata
        self.session_manager.remove_metadata(&self.session_name)?;

        // Listener fields still hold both sockets until this daemon is dropped.
        // The kill caller (after exit), or subsequent discovery, reclaims them.
        // Drop WebSocket clients (connections will close on drop)
        self.ws_clients.clear();

        // Send leave alternate screen to all clients
        let cleanup = b"\x1b[?25h\x1b[?1049l";
        for client in self.clients.values_mut() {
            let _ = client.stream.get_mut().write_all(cleanup);
            let _ = client.stream.get_mut().write_all(shutdown_report.as_bytes());
        }

        Ok(())
    }
}

/// Drain the durable lifecycle outbox once (cas-ecff). Runs on the daemon's
/// store worker (GH #1165).
// gate[W-37 watchdog]: Lifecycle outbox drain
fn drain_lifecycle_outbox_once(cas_dir: &std::path::Path) {
    let Ok(sq) = crate::store::open_supervisor_queue_store(cas_dir) else {
        return;
    };
    let Ok(pq) = crate::store::open_prompt_queue_store(cas_dir) else {
        return;
    };
    let Ok(agents) = crate::store::open_agent_store(cas_dir) else {
        return;
    };
    match crate::mcp::tools::core::task::lifecycle::supervisor_push::drain_lifecycle_outbox_with_agents(
        sq.as_ref(),
        pq.as_ref(),
        agents.as_ref(),
        50,
    ) {
        Ok(report) if report.recovered > 0 || report.failed > 0 => {
            tracing::info!(
                recovered = report.recovered,
                failed = report.failed,
                attempted = report.attempted,
                "lifecycle outbox drain"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "lifecycle outbox drain failed");
        }
        _ => {}
    }
}

fn git_head(worktree: &std::path::Path) -> Option<String> {
    let output = crate::bounded_process::Command::new("git").arg("-C").arg(worktree)
        .args(["rev-parse", "--verify", "HEAD"]).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(super) async fn persist_communication_session_summary(cas_dir: std::path::PathBuf, session: String) {
    match tokio::task::spawn_blocking(move || {
        cas_store::communication_slo::write_session_end(&cas_dir, &session, chrono::Utc::now())
    }).await {
        Ok(Ok(summary)) => tracing::info!(summary = %summary.message(), "factory communication summary"),
        Ok(Err(error)) => tracing::warn!(%error, "factory communication summary unavailable"),
        Err(error) => tracing::warn!(%error, "factory communication summary job failed"),
    }
}
