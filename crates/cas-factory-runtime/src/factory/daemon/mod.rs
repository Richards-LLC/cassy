//! Factory daemon - owns PTYs and runs TUI with PTY forwarding
//!
//! The daemon:
//! - Owns all PTY file descriptors for agents
//! - Runs the full TUI event loop
//! - Renders to a buffer and sends to connected clients
//! - Receives input from clients and processes it
//! - Persists across TUI attach/detach cycles

use crate::factory::app::{FactoryApp, FactoryConfig};
use crate::factory::buffer_backend::BufferBackend;
use crate::factory::session::SessionManager;
use ratatui::Terminal;
use std::collections::{HashMap, VecDeque};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

/// Special escape sequence prefix for control messages from client
/// Using OSC (Operating System Command) private sequence: ESC ] 777 ;
const CONTROL_PREFIX: &[u8] = b"\x1b]777;";
const CONTROL_SUFFIX: u8 = 0x07; // BEL

/// Max buffered output per client before forcing a full redraw.
const MAX_CLIENT_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// Seconds before another client can take input ownership.
const INPUT_OWNER_IDLE_SECS: u64 = 2;
/// How long a client's frame may stay open. A nonblocking writer that dropped its tail never sends
/// the BEL, and later keys are indistinguishable from the lost tail, so the stream is retired.
const PENDING_INPUT_LIMIT: Duration = Duration::from_secs(10);

/// Factory daemon configuration
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Session name
    pub session_name: String,
    /// Factory configuration
    pub factory_config: FactoryConfig,
    /// Run in foreground (don't daemonize)
    pub foreground: bool,
    /// Enable boot progress socket handshake before entering daemon loop.
    pub boot_progress: bool,
    /// Enable cloud phone-home (push state/events to Cassy Cloud)
    pub phone_home: bool,
}

/// Client view mode determines rendering layout
#[derive(Debug, Clone, Copy, PartialEq)]
enum ClientViewMode {
    /// Full factory TUI (desktop)
    Full,
    /// Compact supervisor-focused view (phone/narrow terminal)
    Compact,
}

/// Threshold below which a client is auto-assigned compact mode
const COMPACT_WIDTH_THRESHOLD: u16 = 80;

/// A connected TUI client
struct ClientConnection {
    /// Socket stream
    stream: tokio::io::unix::AsyncFd<UnixStream>,
    /// Input buffer for parsing control sequences
    input_buf: Vec<u8>,
    /// Buffered output for this client
    output_buf: VecDeque<u8>,
    /// Whether this client needs a full redraw
    needs_full_redraw: bool,
    /// Client's view mode
    view_mode: ClientViewMode,
    /// Client's terminal dimensions
    client_cols: u16,
    client_rows: u16,
    /// A framed Ctrl-Q detach permits this session to continue headless.
    detaching: bool,
    /// Bytes in `input_buf` waiting for the rest of their key or frame.
    pending: Option<PendingInput>,
}

/// A TUI client's partly read key or factory frame (cas-1837).
struct PendingInput {
    /// When it began; see [`PENDING_INPUT_LIMIT`].
    began: Instant,
    /// When the client last sent bytes. An unfinished key is whole once they stop.
    read_at: Instant,
    /// The pane this client could type into when it began. That pane alone is held meanwhile.
    target: Option<String>,
}

/// A connected GUI client (cas-desktop) using length-prefixed JSON protocol
struct GuiConnection {
    /// Socket stream
    stream: tokio::io::unix::AsyncFd<UnixStream>,
    /// Buffer for accumulating incoming bytes until a complete message is available
    read_buf: Vec<u8>,
    /// Buffered outgoing framed messages
    write_buf: VecDeque<u8>,
    /// Per-pane dimensions reported by this client (pane_id -> (cols, rows))
    pane_sizes: HashMap<String, (u16, u16)>,
}

/// A connected WebSocket client using tokio-tungstenite
struct WsConnection {
    /// Sink half of the split WebSocketStream (for sending messages)
    sink: futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        tokio_tungstenite::tungstenite::Message,
    >,
    /// Stream half of the split WebSocketStream (for receiving messages)
    stream: futures_util::stream::Peekable<
        futures_util::stream::SplitStream<
            tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        >,
    >,
    /// Per-pane dimensions reported by this client (pane_id -> (cols, rows))
    pane_sizes: HashMap<String, (u16, u16)>,
    /// cas-ca22: the handshake presented this daemon's relay token.
    relay_trusted: bool,
}

/// A single pending spawn action (one worker at a time)
#[derive(Debug)]
enum PendingSpawn {
    /// Spawn a worker with an auto-generated name
    Anonymous {
        /// Queue request that originated this spawn. `None` for GUI/WS spawns.
        request_id: Option<i64>,
        isolate: bool,
        spec: Option<cas_mux::WorkerSpec>,
        /// cas-6913: task to pre-assign once this worker finishes spawning.
        /// Only ever `Some` for single-worker requests — validated at the
        /// MCP layer (`factory_spawn_workers`) before enqueueing.
        task_id: Option<String>,
    },
    /// Spawn a worker with a specific name
    Named {
        /// Queue request that originated this spawn. `None` for GUI/WS spawns.
        request_id: Option<i64>,
        name: String,
        isolate: bool,
        spec: Option<cas_mux::WorkerSpec>,
        /// cas-6913: task to pre-assign once this worker finishes spawning.
        task_id: Option<String>,
    },
    /// Shutdown workers
    Shutdown {
        /// Queue request that issued this shutdown. `None` for GUI/WS shutdowns.
        request_id: Option<i64>,
        count: Option<usize>,
        names: Vec<String>,
        force: bool,
        expected_generation: Option<super::app::PhantomWorkerTarget>,
    },
    /// Respawn a crashed worker
    Respawn(String),
    /// Recycle an idle worker while retaining its worktree and recipe.
    Recycle {
        request_id: i64,
        name: String,
        spec: Option<cas_mux::WorkerSpec>,
        /// Recovery of a registry-dead worker must never stop a live successor.
        dead_worker_recovery: bool,
        stopped: bool,
        /// Set when a pending close or draining build first refused the stop:
        /// the request waits silently for that owner until this instant.
        hold_until: Option<Instant>,
    },
    /// Spawn a shell pane
    Shell { name: String, shell: Option<String> },
    /// Kill a shell pane
    KillShell { name: String },
}

/// A launched worker whose registration and initial boot window are tracked by
/// the daemon. Registration is not the end of verification: a harness can
/// register its MCP child and then immediately die while rejecting its model.
#[derive(Debug, Clone)]
struct SpawnVerification {
    request_id: Option<i64>,
    launched_at: Instant,
    /// When registration was first observed. Retaining this record for the
    /// post-registration window (through Claude's first-prompt grace when no
    /// turn has started) lets polling downgrade registration to a durable failure.
    registered_at: Option<Instant>,
    /// cas-28a4 (GH #84): task this spawn promised to pre-assign. Carried to
    /// registration so the binding is re-confirmed (and the worker briefed)
    /// at the only moment the worker is provably alive.
    task_id: Option<String>,
    /// cas-0f5b: wall-clock launch floor; the hook canary (SessionStart marker)
    /// must be written at or after it, so a previous worker's marker never
    /// counts. cas-2a49: captured BEFORE the PTY starts
    /// ([`crate::factory_hook_canary::launch_floor`]), never after the spawn
    /// call returns, or a hook that ran during the spawn's own bookkeeping
    /// reads as stale.
    launched_wall: std::time::SystemTime,
}

/// Factory daemon state
pub struct FactoryDaemon {
    /// Session name
    session_name: String,
    /// The factory app (owns the mux)
    app: FactoryApp,
    /// Socket listener
    listener: UnixListener,
    /// Connected clients
    clients: HashMap<usize, ClientConnection>,
    /// Next client ID
    next_client_id: usize,
    /// Client id that owns input/resize focus
    owner_client_id: Option<usize>,
    /// Last time the owner sent input
    owner_last_activity: Instant,
    /// Session manager
    session_manager: SessionManager,
    /// Shutdown flag
    shutdown: Arc<AtomicBool>,
    /// Terminal size (full mode)
    cols: u16,
    rows: u16,
    /// Resize debounce: pending resize event and when it was received
    pending_resize: Option<(u16, u16)>,
    pending_resize_at: Instant,
    /// Compact mode terminal (separate render target for compact clients)
    compact_terminal: Option<Terminal<BufferBackend>>,
    compact_cols: u16,
    compact_rows: u16,
    /// Pending spawn/shutdown actions (processed one per tick to avoid blocking TUI)
    pending_spawns: VecDeque<PendingSpawn>,
    binding_intake: runtime::violet_intake::IntakeController,
    /// In-flight background spawn task: (worker_name, queue request id, per-spawn
    /// spec override, task_id to pre-assign (cas-6913), join_handle).
    /// One at a time, runs git worktree ops off main thread.
    /// The spec/task_id carry the caller-supplied overrides through the async gap to
    /// finish_worker_spawn.
    spawn_task: Option<(
        String,
        Option<i64>,
        Option<cas_mux::WorkerSpec>,
        Option<String>,
        JoinHandle<anyhow::Result<crate::factory::app::provisioning::ProvisionedWorker>>,
    )>,
    /// Workers whose CLI was launched but whose Cassy registration is not confirmed yet.
    spawn_verifications: HashMap<String, SpawnVerification>,
    /// Cloud phone-home WebSocket client handle
    cloud_handle: Option<cloud_client::CloudClientHandle>,
    /// Whether cloud phone-home should be started (deferred from init for fork-first path)
    phone_home: bool,
    /// Remote relay clients connected via cloud WebSocket
    relay_clients: HashMap<String, runtime::relay::RelayClient>,
    /// Per-pane web watchers: pane_name -> set of watcher IDs
    pane_watchers: HashMap<String, std::collections::HashSet<String>>,
    /// Per-pane ring buffer of raw PTY bytes for replay on attach
    pane_buffers: HashMap<String, runtime::relay::PaneBuffer>,
    /// One opt-in summarizer per factory session; requests run once here and
    /// the resulting card is broadcast to every observer.
    session_summarizer: runtime::session_summarizer::SessionSummarizer,
    /// GUI socket listener (for desktop GUI clients using JSON protocol)
    gui_listener: UnixListener,
    /// Connected GUI clients
    gui_clients: HashMap<usize, GuiConnection>,
    /// Next GUI client ID
    next_gui_client_id: usize,
    /// WebSocket listener for network clients
    ws_listener: Option<tokio::net::TcpListener>,
    /// Connected WebSocket clients
    ws_clients: HashMap<usize, WsConnection>,
    /// Pending keyframes and the snapshot/delta exchange for WebSocket clients.
    terminal_exchange: runtime::terminal_exchange::TerminalExchange,
    /// Next WebSocket client ID
    next_ws_client_id: usize,
    /// cas-ca22: this daemon's Commander relay token; only a WebSocket client
    /// presenting it (the hub relay) may carry `operator_verified`.
    relay_token: Option<String>,
    /// Per-pane sizes reported by web viewers (pane_id -> (cols, rows))
    web_pane_sizes: HashMap<String, (u16, u16)>,
    /// Native Agent Teams manager for inter-agent messaging.
    /// When present, messages are delivered via Teams inbox files instead of PTY injection.
    teams: Option<runtime::teams::TeamsManager>,
    /// Notification socket for instant prompt queue wakeup.
    /// Falls back to pure polling if socket creation fails.
    notify_rx: Option<cas_factory::DaemonNotifier>,
    /// Workers that have been shut down or crashed — their queued messages are dropped.
    dead_workers: std::collections::HashSet<String>,
    /// cas-2ffe (GH #915): harness exits from the last few seconds, oldest
    /// first, kept to flag simultaneous deaths as one incident.
    recent_worker_exits: Vec<crate::factory::daemon::runtime::ObservedWorkerExit>,
    /// cas-0098b: when the director snapshot last changed for autostaff.
    autostaff: crate::factory_autostaff::Trigger,
    /// Workers whose harness has reported a terminal unavailable state in the
    /// current session. One supervisor relay per episode; removal permits a
    /// later recovered-and-exhausted worker to surface again.
    /// Agent generation -> stable evidence occurrence.  This survives a
    /// transient unreadable rollout in-process; the relay's idempotency key
    /// reconstructs the same episode after a daemon restart.
    reported_unavailable_workers: std::collections::HashMap<String, String>,
    /// Last bounded rollout scan for terminal harness availability evidence.
    last_usage_limit_scan: Option<Instant>,
    /// cas-e829: system notices (relay-watchdog alerts) Commander was shown
    /// while their relay was still unseen, by alert id -> relay id. Each one
    /// is announced resolved once, then dropped.
    open_operator_notices: std::collections::HashMap<i64, i64>,
    /// cas-4143: last scan of Claude's team-lead mailbox for teammate
    /// permission requests parked for a lead nobody plays.
    last_permission_request_scan: Option<Instant>,
    /// cas-26c8: when the recorded-worker-death sweep last read.
    last_death_sweep: Option<Instant>,
    /// cas-4143: permission request ids already relayed to the supervisor.
    reported_permission_requests: std::collections::HashSet<String>,
    /// cas-4491f: the relays' read and write jobs (`runtime::relay_jobs`).
    relay_jobs: crate::factory::daemon::runtime::relay_jobs::RelayJobs,
    /// Bounded supervisor transcript scan for Commander mirroring.
    last_commander_mirror_scan: Option<Instant>,
    /// cas-8f88: Commander work-event indexes and in-flight requests.
    work_events: runtime::work_events::WorkEventService,
    /// Factory loop v2 C3 (cas-d2a2): the prompt queue's selection, stamps,
    /// in-flight rows, inbox retraction and Commander mirror scan as jobs.
    queue_jobs: runtime::prompt_queue_jobs::QueueJobs,
    /// cas-8a55: workers whose harness refused a turn for an account reason
    /// (revoked Codex token, expired Claude session). Agent id -> evidence
    /// occurrence, so the supervisor is told once per failure rather than once
    /// per scan, and a re-authenticated worker can be reported again later.
    reported_auth_failed_workers: std::collections::HashMap<String, String>,
    /// Last bounded transcript scan for harness account failures.
    last_auth_failure_scan: Option<Instant>,
    /// In-flight spawns cancelled by a shutdown that targeted that specific
    /// generation. Entries are consumed when the matching spawn task finishes.
    cancelled_spawns: std::collections::HashSet<String>,
    /// Tracks last idle-like message time per worker source for dedup.
    /// Prevents idle spam when workers send repeated "standing by" / "ready" messages.
    last_idle_message_times: HashMap<String, std::time::Instant>,
    /// Next bounded nudge gate probe and its cheap pane signature. A pane
    /// transition bypasses backoff; steady busy panes do no nudge-specific I/O.
    /// The final counter bounds warnings/backoff for consecutive store errors.
    stall_nudge_gate_checks: HashMap<i64, (std::time::Instant, (bool, bool, bool), u32)>,
    /// cas-d732 (GH #119): when each still-pending lifecycle row was last
    /// delivered, keyed by `prompt_queue.id`.
    ///
    /// A wake-eligible lifecycle row is deliberately NOT consumed until it
    /// actually wakes the pane (cas-f02b), so it is re-selected on every queue
    /// poll — every ~100ms. Without this clock each of those passes re-wrote
    /// the inbox and re-nudged the pane with the identical block, which is the
    /// reported storm: one transition, ~50 byte-identical injections per turn.
    /// Entries are dropped when the row is finally consumed or suppressed.
    lifecycle_redelivery_attempts: HashMap<i64, std::time::Instant>,
    /// cas-7787 (GH #160): how many times each lifecycle row has actually
    /// been (re)delivered without arriving. Bounds the retry budget so an
    /// undelivered relay reaches a terminal failure instead of retrying
    /// forever at a recipient that is never coming back.
    lifecycle_redelivery_counts: HashMap<i64, u32>,
    /// cas-ceae (GH #124/#123): queue rows whose payload this daemon has
    /// already written into the recipient's Agent-Teams inbox and then left
    /// pending because the wake was deferred. Keyed by `prompt_queue.id`.
    ///
    /// The harness OWNS that inbox file and removes rows when it takes them
    /// into the recipient's context, so `TeamsManager`'s content dedup (the
    /// only previous guard against duplicate copies) goes blind the moment a
    /// row is drained and the next ~100ms poll appends a brand-new copy — one
    /// per drain, forever. Knowing we already wrote a row lets the delivery
    /// path check the inbox for the drain and stop re-writing.
    ///
    /// cas-ef14 (GH #139): the value carries the recipient pane's output byte
    /// count at write time. The drain alone is NOT evidence the recipient took
    /// a turn — Claude Code's teammate layer files the inbox row into its own
    /// pending-message store on a watcher, within a second, whether or not the
    /// recipient is idle — so consuming on it stranded exactly the messages
    /// the cas-f02b wake contract exists to deliver. Pane output after the
    /// write is the consume signal now.
    /// Entries are dropped when the row is consumed, suppressed or abandoned.
    inbox_deferred_writes: HashMap<i64, crate::factory::daemon::runtime::InboxDeferredWrite>,
    /// cas-ac7e (GH #130): urgent rows whose interrupt-and-inject has been
    /// written to the PTY but whose wake has not yet been corroborated by pane
    /// output. Keyed by `prompt_queue.id`.
    ///
    /// `Mux::interrupt_and_inject` returns `Result<()>`: it proves bytes were
    /// typed, never that the target's turn broke or that a new turn was
    /// granted. Consuming the row on that alone is how notification 7206 came
    /// to read `stage=delivered` with `wake: unobserved` while its recipient
    /// idled straight through it and acted only on a manual re-send. The probe
    /// records the pane's output byte count at inject time; a later poll
    /// resolves it against the pane's current count.
    urgent_wake_probes: HashMap<i64, crate::factory::daemon::runtime::UrgentWakeProbe>,
    /// cas-786a6 (factory loop v2 C4a): urgent injects between their turn
    /// break and their payload, by mux ticket, with who owns each outcome.
    urgent_injects: runtime::inject_commands::UrgentInjects,
    /// cas-786a6 (spec §3.3): the operator pressed Ctrl+R. The loop's next
    /// pass submits the `DirectorSnapshot` job instead of reading inline.
    operator_refresh_requested: bool,
    /// cas-bea6: receipts for recent Commander sends by `client_ref`, so a
    /// resent message is answered with its first receipt and queued once.
    send_receipts: runtime::send_dedupe::SendReceipts,
    /// cas-bcf50: Commander sends that lost the store to another thread, by
    /// WebSocket client, in arrival order. Each is retried on a later pass
    /// until it is enqueued; the sender is never told "Not sent" for it.
    deferred_commander_sends: Vec<(usize, runtime::delivery::CommanderControl)>,
    supervisor_commands: runtime::supervisor_commands::CommandState,
    /// cas-6e76 (GH #224): normal PTY writes are transport receipts, not proof
    /// that an idle harness surfaced a turn.  Keep a bounded probe until pane
    /// output corroborates it, then retry once and make residual silence loud.
    normal_delivery_probes: HashMap<i64, crate::factory::daemon::runtime::NormalDeliveryProbe>,
    /// cas-f02b (GH #101): last observed PTY output byte count per pane, sampled
    /// when a supervisor wake is evaluated. Equality across two evaluations is
    /// the evidence that the pane is not mid-render and is safe to type into.
    last_pane_output_bytes: HashMap<String, u64>,
    /// cas-45c4 (GH #102): when each pane's current run of PTY silence began.
    /// Wall-clock, because the queue poll is 100ms — counting polls would make
    /// "sustained silence" mean a third of a second.
    pane_silent_since: HashMap<String, std::time::Instant>,
    /// cas-d5ab: when a busy-recipient gate decline was last recorded as
    /// each worker's activity.
    gate_activity_recorded_at: HashMap<String, std::time::Instant>,
    /// Last bounded sweep that terminalized aged prompts for targets no
    /// longer belonging to this factory session.
    last_prompt_poison_sweep: Option<std::time::Instant>,
    /// Epic IDs already logged as "resuming" (prevents log spam every refresh cycle)
    resumed_epic_ids: std::collections::HashSet<String>,
    /// cas-2702: when the current `spawn_task` started provisioning. Bounds the
    /// background worktree build so a hung git process cannot wedge the spawn
    /// queue for the rest of the session (GH #59).
    spawn_started_at: Option<Instant>,
    spawn_cancellation:
        Option<std::sync::Arc<crate::factory::app::provisioning::ProvisioningCancellation>>,
    /// cas-2702: last scan for queue rows this daemon never drained (GH #58).
    last_spawn_queue_stall_scan: Option<Instant>,
    /// GH #1208: background scan of durable external reminder conditions;
    /// the loop only collects finished scans.
    external_wake: runtime::external_wake::ExternalWakeScanner,
    /// Generation of the last `ReminderScan` job.
    reminder_scan_generation: u64,
    /// cas-0f05: satisfied `ci_completed` reminders from the GitHub watcher,
    /// fired on the next reminder pass.
    pending_ci_wakes: Vec<runtime::ci_watch::CiWake>,
    /// cas-2702: spawn queue request ids already reported as stalled, so the
    /// warning is emitted once per request rather than every scan.
    reported_stalled_spawn_requests: std::collections::HashSet<i64>,
}

/// Parsed control events from client
#[derive(Debug)]
enum ControlEvent {
    Detach,
    RecoverSupervisor,
    Resize(u16, u16),
    SetMode(ClientViewMode),
    MouseScrollUp,
    MouseScrollDown,
    MouseClick {
        col: u16,
        row: u16,
    },
    DropImage {
        col: u16,
        row: u16,
        path: String,
    },
    /// Bracketed paste from the client. The client coalesces a paste into one
    /// event (stripping the terminal's \x1b[200~/\x1b[201~ markers), so we carry
    /// the literal payload here and re-wrap it as bracketed paste when injecting
    /// into the focused pane — otherwise embedded newlines reach the inner CLI as
    /// bare Enter keys and submit the prompt mid-paste (cas-5702).
    Paste {
        payload: String,
    },
    SetSelectMode(bool),
}

pub mod cloud_client;
mod fork_first;
mod imports;
pub mod mcp_hooks;
pub mod process;
pub mod reexec;
pub mod runtime;
pub mod services;

use services::hooks;

pub use fork_first::{DaemonInitPhase, ForkFirstResult, fork_first_daemon};
pub use process::{
    ForkResult, daemonize, fork_into_daemon, run_daemon, run_daemon_after_fork,
    run_daemon_with_boot_progress,
};

impl FactoryDaemon {
    fn cancel_provisioning(&mut self) {
        if let Some(cancellation) = self.spawn_cancellation.take() {
            cancellation.cancel();
        }
        if let Some((_, _, _, _, handle)) = self.spawn_task.take() {
            handle.abort();
        }
        self.spawn_started_at = None;
    }
}

impl Drop for FactoryDaemon {
    fn drop(&mut self) {
        self.cancel_provisioning();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::PendingSpawn;
    use cas_mux::{Effort, SupervisorCli, WorkerSpec};

    /// AC3 (cas-4cae): verify a codex spec stored in PendingSpawn reaches mux.add_worker.
    ///
    /// Simulates the routing chain introduced by T2:
    ///   ClientMessage::SpawnWorkers { specs: [Some(codex_spec)] }
    ///     → ws_client/gui_client handler → PendingSpawn::Named { spec: Some(..) }
    ///     → queue_and_events: spec extracted from spawn_task tuple
    ///     → finish_worker_spawn(result, teams, pending_spec)
    ///     → mux.add_worker(..., spec)                   ← tested via build_add_worker_config
    ///
    /// build_add_worker_config is the PTY-free test proxy for add_worker; it builds
    /// the PtyConfig that add_worker would spawn without touching real processes.
    // app-test #[test]
    pub fn pending_spawn_codex_spec_routes_to_mux_add_worker() {
        let codex_spec = WorkerSpec {
            name: Some("alice".to_string()),
            cli: SupervisorCli::Codex,
            model: Some("gpt-5o".to_string()),
            effort: Some(Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };

        // Step 1: handler pushes PendingSpawn with the spec (simulates ws_client / gui_client).
        let pending = PendingSpawn::Named {
            request_id: Some(42),
            name: "alice".to_string(),
            isolate: false,
            spec: Some(codex_spec.clone()),
            task_id: None,
        };

        // Step 2: queue_and_events extracts spec from spawn_task tuple after the blocking
        // prepare phase completes.  Verify PendingSpawn correctly preserves the spec.
        let extracted_spec = match pending {
            PendingSpawn::Named { spec, .. } => spec,
            _ => panic!("unexpected PendingSpawn variant"),
        };
        assert_eq!(
            extracted_spec,
            Some(codex_spec.clone()),
            "PendingSpawn::Named must preserve the caller-supplied WorkerSpec"
        );

        // Step 3: spec is forwarded to mux.add_worker (here via build_add_worker_config,
        // the PTY-free proxy used in tests).  Verify codex spec produces codex binary.
        let mut mux = cas_mux::Mux::new(24, 80);
        // Default is Claude — the spec override must win.
        mux.set_default_worker_spec(WorkerSpec {
            name: None,
            cli: SupervisorCli::Claude,
            model: None,
            effort: None,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        });
        let tmpdir = tempfile::TempDir::new().unwrap();
        let config = mux.build_add_worker_config(
            "alice",
            tmpdir.path().to_path_buf(),
            None,
            "supervisor",
            None,
            extracted_spec,
        );

        // When `nice` wraps the binary, the actual command is at args[2].
        // See cas-mux/src/mux_tests/tests.rs::effective_command for the same pattern.
        let effective_cmd = if config.command == "nice" {
            config.args.get(2).map(String::as_str).unwrap_or("nice")
        } else {
            &config.command
        };
        assert!(
            effective_cmd.contains("codex"),
            "codex WorkerSpec must reach mux.add_worker and select the codex binary; \
             got effective command: {:?} (command={:?}, args={:?})",
            effective_cmd,
            config.command,
            config.args
        );
    }

    /// A caller-selected spawn effort must survive the queued PendingSpawn
    /// handoff and override the daemon's config-derived default at the PTY.
    // app-test #[test]
    pub fn pending_spawn_claude_effort_override_reaches_pty_args() {
        // This test covers the daemon's routing contract, not live Claude CLI
        // feature detection. CI intentionally has no `claude` binary, so pin
        // the capability probe just as cas-pty's PTY argument tests do.
        let _env =
            crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_EFFORT_SUPPORTED", "1")]);
        let explicit_spec = WorkerSpec {
            name: Some("effort-worker".to_string()),
            cli: SupervisorCli::Claude,
            model: None,
            effort: Some(Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let pending = PendingSpawn::Named {
            request_id: Some(542),
            name: "effort-worker".to_string(),
            isolate: false,
            spec: Some(explicit_spec),
            task_id: None,
        };
        let spec = match pending {
            PendingSpawn::Named { spec, .. } => spec,
            _ => unreachable!("test constructs a named pending spawn"),
        };

        let mut mux = cas_mux::Mux::new(24, 80);
        mux.set_default_worker_spec(WorkerSpec {
            name: None,
            cli: SupervisorCli::Claude,
            model: None,
            effort: Some(Effort::Low),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        });
        let pty = mux.build_add_worker_config(
            "effort-worker",
            tempfile::TempDir::new().unwrap().path().to_path_buf(),
            None,
            "supervisor",
            None,
            spec,
        );
        let effort = pty
            .args
            .iter()
            .position(|arg| arg == "--effort")
            .and_then(|index| pty.args.get(index + 1))
            .expect("explicit Claude effort must reach PTY args");
        assert_eq!(effort, "medium");
    }

    /// cas-6913: verify a task_id survives the same PendingSpawn → spawn_task
    /// tuple routing chain as the WorkerSpec above, so `finish_worker_spawn`
    /// (which extracts it from the tuple, see queue_and_events.rs) actually
    /// receives it and can pre-assign the task once the worker is up.
    // app-test #[test]
    pub fn pending_spawn_task_id_survives_named_and_anonymous_variants() {
        let named = PendingSpawn::Named {
            request_id: Some(7),
            name: "alice".to_string(),
            isolate: false,
            spec: None,
            task_id: Some("cas-abc1".to_string()),
        };
        let extracted = match named {
            PendingSpawn::Named { task_id, .. } => task_id,
            _ => panic!("unexpected PendingSpawn variant"),
        };
        assert_eq!(
            extracted,
            Some("cas-abc1".to_string()),
            "PendingSpawn::Named must preserve the caller-supplied task_id"
        );

        let anonymous = PendingSpawn::Anonymous {
            request_id: Some(8),
            isolate: true,
            spec: None,
            task_id: Some("cas-xyz9".to_string()),
        };
        let extracted = match anonymous {
            PendingSpawn::Anonymous { task_id, .. } => task_id,
            _ => panic!("unexpected PendingSpawn variant"),
        };
        assert_eq!(
            extracted,
            Some("cas-xyz9".to_string()),
            "PendingSpawn::Anonymous must preserve the caller-supplied task_id"
        );
    }
}
