//! Bounded, caller-owned supervisor controls. PTY submission never means execution.
use cas_observe::transcripts::{resolve_transcript_in_roots, transcript_path_from_resolution};
use crate::factory::daemon::mcp_hooks::mcp;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use chrono::{DateTime, Utc};
pub use cas_delivery::factory_wire::supervisor_commands::{Birth, SavedRecord};
use crate::store::supervisor_commands as durable;
use crate::factory::{MessageAttribution, DaemonMessage};
use crate::factory::model_catalog::{ModelOption, session_model_list};
use crate::factory::supervisor_commands::{ModelEffort, ModelPick, ModelSpeed, ShellInput, SupervisorCommandEntry, SupervisorCommandRequest as Request};
use crate::factory::daemon::{FactoryDaemon, hooks};
use crate::factory::supervisor_commands::{SupervisorCommand as Command, SupervisorCommandKey as Key, SupervisorCommandPhase as Phase, SupervisorCommandReceipt as Receipt};
pub mod reload_menu;
use reload_menu::{End, Menu, Move, Seen, Stage};

type Owner = (String, String);
/// Reload admission either answered the caller or found an idle prompt to type into.
enum ReloadAdmission { Answered(DaemonMessage), TypeNow(Vec<u32>) }
/// Receipts held at once. Only a burst inside the replay window can reach it.
const RECEIPT_CAP: usize = 256;
/// A finished receipt answers replays of its reference for this long after its
/// last activity. Commander polls one reference for at most 95 seconds.
const REPLAY_WINDOW: Duration = Duration::from_secs(10 * 60);
const COMMAND_OUTCOME_DEADLINE: Duration = Duration::from_secs(90);
#[derive(Default)]
pub struct CommandState {
    restored: bool,
    pub records: HashMap<Owner, Record>,
    /// Native turn evidence is read off-loop; footer repaint is not a turn.
    pub readiness: Option<tokio::task::JoinHandle<Option<bool>>>,
    pub readiness_polled: Option<Instant>,
    /// The OpenCode plugin's latest model answer, read off-loop.
    opencode_answer: Option<tokio::task::JoinHandle<Option<OpenCodeReading>>>,
    opencode_answer_polled: Option<Instant>,
    /// The answer an earlier daemon may have left has been read.
    opencode_answer_read: bool,
    /// A deliberate restart between the kill and the replacement pane.
    pub restart: Option<PendingRestart>,
    /// The status bar's loaded-build badge, read off-loop (cas-8c4f).
    badge: Option<tokio::task::JoinHandle<Option<String>>>,
    badge_polled: Option<Instant>,
    /// Reload Cassy without a click once an install leaves the supervisor behind (cas-cc14).
    pub auto_reload: AutoReload,
    /// An MCP panel on screen that no Reload Cassy walk owns: the pane's input count and when it was
    /// first seen at that count. Nothing else closes such a panel, and it holds the pane (cas-1837).
    stray_panel: Option<(u64, Instant)>,
}
/// How often the daemon asks whether its supervisor's Cassy MCP still runs an older build than the installed one.
const AUTO_RELOAD_SCAN: Duration = Duration::from_secs(15);
/// An install replaces `cas` but a running Claude supervisor keeps its MCP process: the front
/// refuses to swap a backend whose tool schemas changed (front.rs `incompatibility`), which
/// nearly every release does, so only a reconnect moves it. The daemon types that reconnect
/// when the turn ends, once per installed build. Codex's reload costs its context and stays
/// the operator's confirmed Reload Cassy; Commander names any supervisor still behind.
#[derive(Default)]
pub struct AutoReload {
    pub waiting: Option<&'static str>,
    pub waiting_for_restart: bool,
    scan: Option<tokio::task::JoinHandle<Option<String>>>,
    pub scanned: Option<Instant>,
    /// The installed build the supervisor's MCP lags behind, as of the last scan.
    pub lagging: Option<String>,
    pub idle: Option<tokio::task::JoinHandle<Option<bool>>>,
    idle_polled: Option<Instant>,
    /// A reconnect that lands on some other build is reported, never retried in a loop.
    attempted: Option<String>,
}
/// How often the status bar re-reads which build the supervisor's MCP loaded.
const BADGE_POLL: Duration = Duration::from_secs(15);
pub struct PendingRestart { pub killed_at: Instant, pub exited: bool }
/// Replace the pane this long after the kill even if no exit was reported: a
/// descendant holding the PTY open must not leave the factory without a supervisor.
const RESTART_EXIT_DEADLINE: Duration = Duration::from_secs(10);
/// Fallback PTY silence when native turn completion is unavailable. Codex hides its busy text
/// while it streams a reply, so an idle-looking screen alone is insufficient;
/// Codex's own turn markers are the busy signal, this is a second guard.
pub const COMMAND_SETTLE: Duration = Duration::from_secs(2);
/// A completed reply may still be inside the silence window when its operator
/// sends a command. Give it time to settle, without waiting on a running turn.
const COMMAND_SETTLE_WAIT: Duration = Duration::from_secs(3);
/// OpenCode's plugin refuses a model request older than this, so a late one never changes a session
/// whose operator was already told that nothing was confirmed.
const OPENCODE_REQUEST_TTL: Duration = Duration::from_secs(10);
const OPENCODE_MODEL_DEADLINE: Duration = Duration::from_secs(20);
/// A late answer still settles its receipt this long after the request.
const OPENCODE_ANSWER_WATCH: Duration = Duration::from_secs(60);
const OPENCODE_ANSWER_POLL: Duration = Duration::from_millis(500);
const COMMAND_READINESS_POLL: Duration = Duration::from_millis(250);
/// The supervisor's native turn is open: queue the command for its end (cas-4e11).
#[derive(Debug)]
struct TurnOpen;
impl std::fmt::Display for TurnOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("The supervisor is busy: its native turn has not ended. Wait until its turn ends.") }
}
impl std::error::Error for TurnOpen {}
impl CommandState {
    /// Drop finished receipts past the replay window. An in-flight command or
    /// open chooser is never evicted, and nothing inside the window is, so a
    /// replayed reference still returns its stored receipt instead of re-running.
    fn evict_expired(&mut self) {
        self.records.retain(|_, record| {
            matches!(record.receipt.phase, Phase::Queued | Phase::Submitted) || record.receipt.interactive || record.started.elapsed() <= REPLAY_WINDOW
        });
    }
}
pub struct Record {
    pub receipt: Receipt,
    pub started: Instant,
    at: DateTime<Utc>,
    before: String,
    // Keep the pre-command history when chooser navigation replaces `before`.
    before_command: String,
    /// The typed line's physical write: its failure, and when its Enter reached the pane.
    write: Option<cas_mux::PayloadWrite>,
    /// The outcome and, for a `!` command, its output.
    hook: Option<tokio::task::JoinHandle<Option<(Phase, String, String)>>>,
    last_key: Option<Key>,
    /// Pane output stream position when the command was typed.
    output_from: u64,
    /// Reload Cassy's live registry PIDs at admission, newest first. The store keeps the newest.
    pub reload_before: Vec<u32>,
    /// What sent Reload Cassy, once it is sent ([`Record::reload_sent`]).
    sent: Option<Sent>,
    /// The daemon process that recorded this command.
    birth: Birth,
    /// A `!` line, kept in memory only to find its own output in the transcript.
    shell: Option<ShellInput>,
    /// The requested model/effort pick for `Command::Model`, kept in memory so
    /// observed outcomes across all harnesses persist to agent metadata and mux launch.
    model_pick: Option<ModelPick>,
    /// Reload Cassy's walk through Grok's or agy's MCP panel.
    pub menu: Option<Menu>,
    /// The harness's own reload did not start a new Cassy: the supervisor restarts once its prompt is quiet.
    reload_restart: bool,
    turn_running: bool,
}

/// A send's moment on the monotonic and wall clocks, both read when it happened.
type Stamp = (Instant, std::time::SystemTime);

/// A typed reconnect's Enter or a panel's reload key, sent once it reaches the pane; or the old
/// supervisor's teardown before a restart.
enum Sent { Key(cas_mux::PayloadWrite), Requested(Stamp) }

impl Sent {
    fn mark(&self) -> Option<u64> {
        start_clock_at(match self { Self::Key(write) => write.submitted_at()?, Self::Requested(at) => *at })
    }
}

fn current_birth() -> Birth {
    static CURRENT: std::sync::OnceLock<Birth> = std::sync::OnceLock::new();
    *CURRENT.get_or_init(|| {
        let daemon_pid = std::process::id();
        Birth { daemon_pid, daemon_pid_starttime: cas_runtime::process_liveness::read_pid_starttime(daemon_pid) }
    })
}

impl Record {
    fn outcome_overdue(&self) -> bool {
        self.receipt.phase == Phase::Submitted
            && self.started.elapsed() > if self.turn_running { REPLAY_WINDOW } else { COMMAND_OUTCOME_DEADLINE }
    }
    /// When Reload Cassy was sent, on the process-start clock. While its Enter or panel key is
    /// pending, after either failed, or before the old supervisor is torn down, nothing was sent
    /// and no Cassy proves the reload (cas-b8ab).
    pub fn reload_sent(&self) -> Option<u64> {
        self.sent.as_ref().and_then(Sent::mark)
    }
    fn saved(&self) -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::to_value(SavedRecord { receipt: self.receipt.clone(), at: self.at,
            before: self.before.clone(), before_command: self.before_command.clone(), reload_before: self.reload_before.first().copied(), birth: self.birth,
            panel: self.menu.as_ref().is_some_and(|menu| menu.stage != Stage::Verifying) })?)
    }
}

/// The supervisor's live Cassy MCP processes with a recorded version, newest first: none when
/// it is disconnected, several when a stale one outlives its replacement. `None` only when the
/// registry cannot be read.
pub fn registered_cassy_servers(root: &std::path::Path, session: &str, supervisor: &str) -> Option<Vec<crate::factory_binary_skew::ServerVersion>> {
    // No PATH/version probe: the observation is the live process's binary epoch.
    let snapshot = crate::factory_binary_skew::snapshot_with_installed(root, "", Utc::now()).ok()?;
    let mut servers = snapshot.servers.into_iter().filter(|server| {
        server.role == cas_types::AgentRole::Supervisor && server.name == supervisor
            && server.session.as_deref() == Some(session)
            && server.version.as_deref().is_some_and(|version| !version.trim().is_empty() && version != "unknown")
            && cas_runtime::process_liveness::pid_alive(server.pid)
    }).collect::<Vec<_>>();
    servers.sort_by_cached_key(|server| std::cmp::Reverse((crate::factory_binary_skew::process_started_at(server.pid), server.pid)));
    Some(servers)
}

/// The supervisor's one live Cassy MCP, if it has exactly one.
pub fn registered_cassy_server(root: &std::path::Path, session: &str, supervisor: &str) -> Option<crate::factory_binary_skew::ServerVersion> {
    let mut servers = registered_cassy_servers(root, session, supervisor)?;
    (servers.len() == 1).then(|| servers.remove(0))
}

/// `at` on the clock `read_pid_starttime` reads process starts from, so a start later than
/// this mark proves the process was born after `at`. Linux: boot-time clock ticks, never earlier
/// than `at`. macOS: the wall microseconds read at `at`, so a later clock change never moves it.
/// `None` where no comparable start is readable.
#[cfg(target_os = "linux")]
pub fn start_clock_at((at, _): Stamp) -> Option<u64> {
    // Read the age first: the clock read after it only moves the mark later.
    let ago = u64::try_from(at.elapsed().as_nanos()).ok()?;
    let mut now = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime only writes the timespec it is given.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, now.as_mut_ptr()) } != 0 { return None; }
    // SAFETY: a successful clock_gettime initialized it.
    let now = unsafe { now.assume_init() };
    // SAFETY: sysconf only reads the clock-tick rate /proc reports starts in.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|hz| *hz > 0)?;
    let nanos = u64::try_from(now.tv_sec).ok()?.checked_mul(1_000_000_000)?.checked_add(u64::try_from(now.tv_nsec).ok()?)?.checked_sub(ago)?;
    Some(nanos / (1_000_000_000 / hz))
}
#[cfg(target_os = "macos")]
pub fn start_clock_at((_, wall): Stamp) -> Option<u64> {
    u64::try_from(wall.duration_since(std::time::UNIX_EPOCH).ok()?.as_micros()).ok()
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn start_clock_at(_: Stamp) -> Option<u64> { None }

/// The installed build a reconnect would bring the supervisor to, if its live Cassy MCP runs another.
fn lagging_build(root: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli, attempted: Option<&str>) -> Option<String> {
    let server = registered_cassy_server(root, session, supervisor)?;
    let (version, build) = crate::factory_binary_skew::installed_identity()?;
    let installed = format!("{version} ({})", build.as_deref().unwrap_or("build hash unavailable"));
    if attempted == Some(installed.as_str()) || server.is_installed_build(&version, build.as_deref()) { return None; }
    // `/mcp reconnect` needs a Claude Code that has it; an unverified one is left to Commander.
    if cli == cas_mux::SupervisorCli::Claude { verify_claude_reload_version(root, session, supervisor).ok()?; }
    Some(installed)
}

fn front_note(server: &crate::factory_binary_skew::ServerVersion) -> String {
    server.front_skew().map_or_else(String::new, |front| format!(" (front {front})"))
}

/// The durable on-screen result: what this live MCP process loaded, and when.
pub fn loaded_badge(server: &crate::factory_binary_skew::ServerVersion) -> Option<String> {
    let version = server.version.as_deref()?;
    let at = crate::factory_binary_skew::process_started_at(server.pid)?;
    Some(format!("cassy {version}{} · loaded {}", front_note(server), cas_runtime::fs_stamp::eastern_time(at)))
}

/// A replacement process proves a reconnect; only the installed build proves a reload. The
/// replacement is the newest live Cassy MCP outside `before` born strictly after the reload was
/// `sent` ([`Record::reload_sent`]): no Cassy born before then, registered or not, ever stands in for it.
pub fn reload_observation(root: &std::path::Path, session: &str, supervisor: &str, before: &[u32], sent: Option<u64>) -> Option<(Phase, String)> {
    let sent = sent?;
    let server = registered_cassy_servers(root, session, supervisor)?.into_iter().find(|server| !before.contains(&server.pid)
        && cas_runtime::process_liveness::read_pid_starttime(server.pid).is_some_and(|started| started > sent))?;
    let running = server.version.clone()?;
    let installed = crate::factory_binary_skew::installed_identity();
    if !installed.as_ref().is_some_and(|(version, build)| server.is_installed_build(version, build.as_deref())) {
        let build = |version: &str, build: &Option<String>| build.as_ref().map_or(version.to_owned(), |build| format!("{version} ({build})"));
        return Some((Phase::Unconfirmed, format!("Cassy reconnected but runs {}{}, not the installed {}. Check which cas is first on PATH, then Reload Cassy again.",
            build(&running, &server.build), front_note(&server), installed.as_ref().map_or("version (unavailable)".to_owned(), |(version, hash)| build(version, hash)))));
    }
    let badge = loaded_badge(&server).unwrap_or_else(|| format!("cassy {running}"));
    let previous = before.first().map_or_else(|| "no live Cassy before".to_owned(), |pid| format!("previous PID {pid}"));
    Some((Phase::Observed, format!("Cassy reloaded: {badge} (PID {}, {previous}).", server.pid)))
}

impl FactoryDaemon {
    /// The command list every Welcome frame carries for this session's supervisor.
    pub(super) fn supervisor_command_entries(&self) -> Vec<SupervisorCommandEntry> {
        let (harness, transport) = self.app.mux.supervisor().map_or_else(
            || (self.app.harness_for(self.app.supervisor_name()), Default::default()), |pane| (pane.harness(), pane.transport_kind()));
        Command::entries(harness, transport)
    }

    pub fn restore_supervisor_commands(&mut self) -> anyhow::Result<()> {
        if self.supervisor_commands.restored { return Ok(()); }
        let rows = durable::load(self.app.cas_dir(), &self.session_name, self.app.supervisor_name())?;
        for row in rows {
            let mut saved: SavedRecord = match serde_json::from_value(row) {
                Ok(saved) => saved,
                Err(error) => { tracing::warn!(%error, "skipping unreadable Commander command receipt"); continue; },
            };
            // Another daemon's queue ended with it; never type it into this one.
            if saved.receipt.phase == Phase::Queued && !saved.birth.matches(&current_birth()) {
                saved.receipt.phase = Phase::Refused;
                saved.receipt.detail = "Command not sent: its factory session ended before it could be typed.".into();
                saved.at = Utc::now();
            }
            // Only never-typed work is replayable. Claim was committed before
            // the PTY write; a restarted daemon cannot know whether it completed.
            if saved.receipt.phase == Phase::Submitted || saved.receipt.interactive {
                saved.receipt.phase = Phase::Unconfirmed;
                saved.receipt.interactive = false;
                saved.receipt.detail = "The daemon restarted after command submission; execution is uncertain. Do not resend automatically.".into();
            }
            if saved.receipt.phase == Phase::Queued && saved.receipt.command == Command::ReloadCassy {
                saved.receipt.can_reload_now = self.app.mux.supervisor()
                    .is_some_and(|pane| supports_opencode_reconnect(self.app.cas_dir(), pane));
            }
            let elapsed = (Utc::now() - saved.at).to_std().unwrap_or_default();
            let panel = saved.panel && saved.receipt.command == Command::ReloadCassy;
            let owner = (saved.receipt.device_id.clone(), saved.receipt.client_ref.clone());
            self.supervisor_commands.records.insert(owner, Record { receipt: saved.receipt,
                started: Instant::now().checked_sub(elapsed).unwrap_or_else(Instant::now), at: saved.at,
                before: saved.before, before_command: saved.before_command, reload_before: saved.reload_before.into_iter().collect(), sent: None, birth: saved.birth,
                write: None, hook: None, last_key: None, output_from: 0, shell: None, model_pick: None, menu: panel.then(Menu::restored), reload_restart: false, turn_running: false });
        }
        self.persist_supervisor_commands()?;
        self.supervisor_commands.restored = true;
        Ok(())
    }

    fn persist_supervisor_commands(&self) -> anyhow::Result<()> {
        for record in self.supervisor_commands.records.values() {
            durable::write(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &record.saved()?, durable::Write::Update)?;
        }
        Ok(())
    }

    pub(super) fn abandon_queued_supervisor_commands(&mut self) -> anyhow::Result<()> {
        self.restore_supervisor_commands()?;
        for record in self.supervisor_commands.records.values_mut().filter(|record| record.receipt.phase == Phase::Queued) {
            record.receipt.phase = Phase::Refused;
            record.receipt.detail = "Command not sent: the supervisor session ended before it could be typed.".into();
            record.receipt.interactive = false;
            record.at = Utc::now();
            record.started = Instant::now();
        }
        self.persist_supervisor_commands()
    }
    /// Apply `factory action=restart_supervisor` (cas-b492): the daemon owns the
    /// supervisor's PTY, so it ends that pane and starts another while the loop
    /// and worker panes keep running. SIGKILL is deliberate. A SessionEnd hook
    /// would announce the supervisor's epics as orphaned and race its successor,
    /// whose registration already records this session's end and retires its row.
    pub fn take_supervisor_restart_request(&mut self) {
        let Some(request) = crate::factory_daemon_health::take_supervisor_restart(self.app.cas_dir(), &self.session_name, Utc::now()) else { return };
        let name = self.app.supervisor_name();
        let watchdog = request.requester == super::delivery_probe_jobs::SUPERVISOR_RESTART_REQUESTER;
        let automatic = watchdog || request.requester == crate::supervisor_auto_clear::SOURCE;
        if automatic
            && (self.app.mux.get(name).is_none_or(|pane| pane.has_exited() || !pane.ready_for_injection() || pane.is_composer_dirty())
                || self.app.mux.pane_inject_busy(name)
                || command_turn_idle(self.app.cas_dir(), &self.session_name, name, self.app.harness_for(name)) != Some(true))
        {
            if watchdog {
                // cas-30db: its row stays watched and asks again while unsettled.
                tracing::info!("delivery watchdog supervisor restart deferred: the supervisor is busy or holds a draft");
            } else if let Err(error) = crate::factory_daemon_health::request_supervisor_restart(self.app.cas_dir(), &self.session_name, &request.requester) {
                tracing::warn!(%error, "could not retain deferred automatic supervisor restart");
            }
            return;
        }
        if let Err(detail) = self.begin_supervisor_restart(&request.requester)
            && !automatic
        {
            let name = self.app.supervisor_name().to_string();
            let (root, session) = (self.app.cas_dir().to_path_buf(), self.session_name.clone());
            super::store_worker::submit_write("supervisor restart refusal", move || {
                let queue = crate::store::open_prompt_queue_store(&root).map_err(|error| error.to_string())?;
                queue.enqueue_with_session("daemon", &name, &detail, &session).map(|_| ()).map_err(|error| error.to_string())
            });
        }
    }

    /// End the supervisor's pane so [`Self::advance_supervisor_restart`]
    /// replaces it. `Ok(false)`: no live pane to replace.
    fn begin_supervisor_restart(&mut self, requester: &str) -> Result<bool, String> {
        if self.supervisor_commands.restart.is_some() { return Ok(true); }
        self.settle_opencode_model();
        self.app.sync_supervisor_launch_from_store();
        if let Err(error) = self.app.preflight_supervisor_restart() {
            let detail = format!("Supervisor restart refused; this session keeps running: {error}");
            tracing::warn!(%requester, "{detail}");
            return Err(detail);
        }
        let name = self.app.supervisor_name().to_string();
        let Some(pane) = self.app.mux.get_mut(&name).filter(|pane| !pane.has_exited()) else { return Ok(false) };
        tracing::info!(%requester, "Supervisor restart requested; replacing its pane");
        pane.kill_tree_force();
        self.supervisor_commands.restart = Some(PendingRestart { killed_at: Instant::now(), exited: false });
        Ok(true)
    }

    /// Whether this supervisor exit belongs to a requested restart.
    pub(super) fn absorb_supervisor_restart_exit(&mut self) -> bool {
        let Some(pending) = self.supervisor_commands.restart.as_mut() else { return false };
        pending.exited = true;
        true
    }

    pub(super) fn recover_supervisor_on_attach(&mut self) {
        if self.supervisor_commands.restart.is_none()
            && self.app.mux.supervisor().is_some_and(|pane| pane.has_exited())
        {
            self.supervisor_commands.restart = Some(PendingRestart { killed_at: Instant::now(), exited: true });
        }
    }

    pub(super) fn supervisor_exit_was_requested(&self) -> bool {
        self.supervisor_commands.records.values().any(|record| {
            record.receipt.command == Command::Exit && record.receipt.phase == Phase::Submitted
                && record.started.elapsed() <= COMMAND_OUTCOME_DEADLINE
        })
    }

    /// Start the replacement once the old pane has gone. The armed state clears
    /// first; if launch fails, another attach can retry without stopping workers.
    pub async fn advance_supervisor_restart(&mut self) {
        let Some(pending) = &self.supervisor_commands.restart else { return };
        if !pending.exited && pending.killed_at.elapsed() < RESTART_EXIT_DEADLINE { return; }
        if let Err(error) = self.restore_supervisor_commands() { tracing::warn!(%error, "command restore deferred before supervisor restart"); return; }
        self.supervisor_commands.restart = None;
        if self.shutdown.load(std::sync::atomic::Ordering::Relaxed) { return; }
        // The replacement starts on the model the old supervisor had moved to.
        self.settle_opencode_model();
        let name = self.app.supervisor_name().to_string();
        let lead = uuid::Uuid::new_v4().to_string();
        if let Some(teams) = &self.teams && let Err(error) = teams.set_lead_session(&lead) {
            tracing::warn!(%error, "could not record the restarted supervisor as team lead");
        }
        let torn_down = (Instant::now(), std::time::SystemTime::now());
        match self.app.restart_supervisor_pane(&lead) {
            Ok(previous) => {
                if let Some(mut metadata) = self.session_manager.live_metadata(&self.session_name)
                    && metadata.daemon_pid == std::process::id()
                {
                    metadata.supervisor_launch = Some(crate::factory_binary_skew::BuildIdentity::compiled());
                    if let Err(error) = self.session_manager.save_metadata(&metadata) {
                        tracing::warn!(%error, "could not record supervisor launch build");
                    }
                }
                // Dropping a PTY can stall on its terminal (GH #1363).
                if let Some(previous) = previous { tokio::task::spawn_blocking(move || drop(previous)); }
                self.pane_buffers.remove(&name);
                self.forget_probe_pane(&name);
                for record in self.supervisor_commands.records.values_mut() {
                    // A Codex reload is this restart; the replacement's MCP process proves it. A panel walk belonged to the pane that is gone.
                    if record.receipt.command == Command::ReloadCassy && record.receipt.phase == Phase::Submitted && record.menu.is_none() { record.sent = Some(Sent::Requested(torn_down)); continue; }
                    record.menu = None;
                    if matches!(record.receipt.phase, Phase::Queued | Phase::Submitted) || record.receipt.interactive {
                        let queued = record.receipt.phase == Phase::Queued && !record.reload_restart;
                        record.reload_restart = false;
                        record.receipt.phase = if queued { Phase::Refused } else { Phase::Unconfirmed };
                        record.receipt.interactive = false;
                        record.receipt.detail = if queued { "Command not sent: the supervisor restarted before it could be typed." }
                            else { "The supervisor restarted before this command was confirmed. Do not resend automatically." }.into();
                        record.at = Utc::now();
                        record.started = Instant::now();
                    }
                }
                if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "could not persist command restart receipts"); }
                if let Some(job) = self.supervisor_commands.readiness.take() { job.abort(); }
                self.gui_notify_pane_added(&name, cas_mux::PaneKind::Supervisor);
                self.send_state_update();
                if self.app.record_enabled() && let Err(error) = self.app.start_recording_for_pane(&name).await {
                    tracing::error!(%error, "could not start recording the restarted supervisor");
                }
                // Building the intro reads the context bundle; keep it off the loop.
                let (root, cli, workers, session) = (self.app.cas_dir().to_path_buf(), self.app.harness_for(&name), self.app.worker_names().to_vec(), self.session_name.clone());
                tokio::task::spawn_blocking(move || crate::factory::app::queue_supervisor_restart_prompt(&root, &name, cli, &workers, &lead, &session));
                tracing::info!(workers = self.app.worker_names().len(), "Supervisor restarted; workers kept running");
            }
            Err(error) => {
                let detail = format!("Could not start a replacement supervisor: {error}. Run `cas attach {}` to retry.", self.session_name);
                tracing::error!("{detail}");
                self.app.set_error(detail);
            }
        }
    }
}

pub(super) fn screen(pane: &cas_mux::Pane) -> String {
    (0..pane.rows()).filter_map(|row| pane.dump_live_row(row).ok()).collect::<Vec<_>>().join("\n")
}

/// A startup grace or a quiet PTY is insufficient: require a known empty native
/// prompt and refuse the harness's busy indicator or an existing modal.
fn idle_prompt(text: &str) -> bool {
    command_prompt(text, false)
}

/// A harness is mid-turn: its interrupt hint, or a spinner line with its ellipsis.
fn turn_running(text: &str) -> bool {
    text.to_lowercase().contains("esc to interrupt") || text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with(['✢', '✻', '✽', '✶', '✳', '✣', '·', '*']) && (line.contains('…') || line.contains("..."))
    })
}

/// A native picker is up only when its own screen says so: Rewind names itself on a screen that
/// did not have the word, and Usage shows Grok's panel tabs. A running turn, a typed draft and a
/// history line echoing `/rewind` are never a picker, so none of them is sent a key.
fn picker_open(command: Command, baseline: &str, screen: &str) -> bool {
    let names_rewind = |text: &str| text.lines().any(|line| {
        let line = line.trim_matches(|ch: char| ch == '│' || ch.is_whitespace()).to_lowercase();
        line.contains("rewind") && !line.starts_with(['❯', '›', '>', '/'])
    });
    !turn_running(screen) && match command {
        Command::Rewind => names_rewind(screen) && !names_rewind(baseline) || opencode_dialog(screen),
        Command::Usage => screen.to_lowercase().contains("usage limit"),
        _ => false,
    }
}

fn command_prompt(text: &str, native_idle: bool) -> bool {
    prompt_shown(text, native_idle, &['❯', '›', '>'], codex_placeholder)
}

/// `command_prompt` on the pane's live screen, the one that admits a command: Codex's prompt
/// reads as empty only where the pane draws its faint placeholder (cas-47995).
fn pane_prompt(pane: &cas_mux::Pane, native_idle: bool) -> bool {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
    // Older Claude Code draws `>`.
    let glyphs: &[char] = match pane.harness() {
        Codex => &['›'],
        Agy => &['>'],
        Claude => &['❯', '>'],
        Grok => &['❯'],
        OpenCode => return opencode_prompt(&screen(pane), native_idle),
    };
    prompt_shown(&screen(pane), native_idle, glyphs, |_, at| codex_live_placeholder(pane, at))
}

/// OpenCode draws a dialog over a composer that still looks empty, and the dialog takes every key.
/// Its first row is a title, or the text typed to search it, then `esc` at the far end.
pub(super) fn opencode_dialog(text: &str) -> bool {
    text.contains("╹▀") && text.lines().any(|line| line.trim().split("  ").skip(1).any(|cell| cell.trim() == "esc"))
}

/// OpenCode draws its composer as a `┃` box closed by a `╹▀▀` rule, with the agent and model in the
/// last row. It is empty when every other row is, or when the start screen shows its placeholder.
fn opencode_prompt(text: &str, native_idle: bool) -> bool {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let Some(rule) = lines.iter().rposition(|line| line.starts_with("╹▀")) else { return false };
    let mut rows = lines[..rule].iter().rev().map_while(|line| line.strip_prefix('┃')).map(str::trim);
    let footer = rows.next().is_some_and(|row| row.contains(" · "));
    let mut rows = rows.peekable();
    (native_idle || !text.to_lowercase().contains("esc interrupt")) && !opencode_dialog(text) && footer && rows.peek().is_some()
        && rows.all(|row| row.is_empty() || row.starts_with("Ask anything… \""))
}

/// Whether the composer, the last line in the bottom 12 that starts with one of the harness's
/// prompt `glyphs`, is empty. A prompt line above it is history and cannot vouch for a recalled
/// draft (cas-47995). `codex(lines, at)` judges a Codex composer, `› ` and its text.
fn prompt_shown(text: &str, native_idle: bool, glyphs: &[char], codex: impl Fn(&[&str], usize) -> bool) -> bool {
    let lower = text.to_lowercase();
    // Grok leaves "Compacting conversation…" in its history; its completion line follows it.
    let compacting = lower.rfind("compacting conversation").is_some_and(|at| lower.rfind("compaction completed in").is_none_or(|done| done < at));
    let lines: Vec<&str> = text.trim_end().lines().collect();
    // Grok draws its prompt inside a box, a `│` at each end. A `│` that is only typed text,
    // as in a recalled `› │`, is the draft's own.
    let unboxed = |line: &str| {
        let line = line.trim();
        line.strip_prefix('│').and_then(|inner| inner.strip_suffix('│')).map_or(line, str::trim).to_owned()
    };
    let composer = (lines.len().saturating_sub(12)..lines.len()).rev().find(|&at| unboxed(lines[at]).starts_with(glyphs));
    (native_idle || !turn_running(text)) && !lower.contains("select model")
        && !lower.contains("select a model") && !lower.contains("select effort")
        && !compacting && !lower.contains("esc to cancel")
        && composer.is_some_and(|at| {
            let line = unboxed(lines[at]);
            matches!(line.as_str(), "❯" | "›" | ">") || line.starts_with("❯ Try \"")
                || (line.starts_with("› ") && codex(lines.as_slice(), at))
        })
}

const CODEX_PLACEHOLDER: &str = "Ask Codex to do anything";

/// Codex's whole placeholder with nothing typed under it. Text alone cannot tell it from a typed
/// lookalike, so only observation reads it; a command waits for `codex_live_placeholder`.
fn codex_placeholder(lines: &[&str], at: usize) -> bool {
    lines[at].trim().strip_prefix("› ") == Some(CODEX_PLACEHOLDER)
        && !lines.get(at + 1).is_some_and(|next| next.starts_with("  ") && !next.trim().is_empty())
}

/// Codex's placeholder as the pane draws it: faint, unlike typed or recalled text. codex-cli
/// 0.177.3 cuts it one column short of the pane's edge (`› Ask Codex` at 12 columns,
/// `› Ask Codex to do any` at 22, whole from 27) and does not wrap it (cas-47995). A split one
/// counts only faint on both rows and completing the placeholder exactly.
fn codex_live_placeholder(pane: &cas_mux::Pane, row: usize) -> bool {
    let cols = usize::from(pane.cols());
    // The text after a row's two-column lead (`› ` or a continuation's indent), and whether
    // every column of it is faint.
    let row_text = |row: usize, lead: &str| -> Option<(String, bool)> {
        let row = u16::try_from(row).ok().filter(|row| *row < pane.rows())?;
        let (text, runs) = (pane.dump_live_row(row).ok()?, pane.live_row_style_runs(row).ok()?);
        let shown = text.strip_prefix(lead)?.trim_end().to_owned();
        let faint = (2..2 + shown.chars().count()).all(|col| runs.iter()
            .any(|run| run.style.faint && (usize::from(run.start_col)..usize::from(run.end_col)).contains(&col)));
        Some((shown, faint))
    };
    let Some((first, true)) = row_text(row, "› ") else { return false };
    if first.is_empty() || first.starts_with(' ') { return false; }
    match row_text(row + 1, "  ").filter(|(rest, _)| !rest.trim().is_empty()) {
        None => {
            // The cut can end on a space, which the row's trim dropped: `› Ask Codex ` at 13.
            let cut: String = CODEX_PLACEHOLDER.chars().take(cols.saturating_sub(3)).collect();
            first == CODEX_PLACEHOLDER || first == cut.trim_end()
        }
        Some((rest, faint)) => {
            let joined = |gap: &str| format!("{first}{gap}{rest}") == CODEX_PLACEHOLDER;
            faint && !rest.starts_with(' ') && (joined("") || joined(" "))
        }
    }
}

/// Why a queued command still waits, in its receipt's words, or `None` once it can be typed.
/// Without it a held command read "queued" forever with no cause (cas-47995).
fn queued_hold(idle: Option<bool>, pane: &cas_mux::Pane, injecting: bool, native_idle: bool) -> Option<&'static str> {
    Some(match idle {
        Some(false) => "the supervisor's turn has not ended",
        None => "the supervisor's turn state cannot be read",
        Some(true) if pane.has_exited() => "the supervisor has ended",
        Some(true) if !pane.ready_for_injection() => "the supervisor is not ready for input",
        Some(true) if pane.is_composer_dirty() => "an unsent draft is in the supervisor's prompt",
        Some(true) if injecting => "a message is being typed into the supervisor",
        Some(true) if !pane_prompt(pane, native_idle) => "the supervisor's empty prompt is not on screen",
        Some(true) => return None,
    })
}

fn slash(command: Command) -> String {
    format!("/{}", serde_json::to_value(command).ok().and_then(|name| name.as_str().map(str::to_owned)).unwrap_or_default())
}

/// `output` is what the pane emitted since the command was typed. A repeat command can leave the
/// screen unchanged while its old reply scrolls away, so a marker printed again is fresh even
/// when the screen already had it.
fn native_observation(command: Command, before: &str, current: &str, output: &str) -> Option<(String, bool)> {
    if before == current && output.is_empty() { return None; }
    let lower = current.to_lowercase();
    let output = output.to_lowercase();
    let fresh = |marker: &str| lower.contains(marker) && (!before.to_lowercase().contains(marker) || output.contains(marker));
    match command {
        Command::Compact if ["compacted (ctrl+o", "context compacted ·", "compaction completed in", "conversation compacted"].into_iter().any(fresh) =>
            Some(("Context compaction confirmed by the supervisor's harness.".into(), false)),
        Command::Clear if lower.contains("openai codex") && idle_prompt(current)
            && (fresh("tip: use the desktop app") || fresh("to get started, describe a task")) =>
                Some(("Codex returned to its fresh native welcome prompt after Clear.".into(), false)),
        Command::Clear if (fresh("use /dashboard to switch between sessions") || fresh("antigravity cli")) && idle_prompt(current) =>
            Some(("The harness started a fresh conversation after Clear.".into(), false)),
        Command::Clear if (fresh("ask anything… \"") || fresh("● new conversation")) && (idle_prompt(current) || opencode_prompt(current, false)) =>
            Some(("The harness started a fresh conversation after Clear.".into(), false)),
        Command::Rewind if current != before && picker_open(command, before, current) =>
            Some(("The harness opened its rewind picker. Choose a message in the pane, or close the picker here.".into(), true)),
        _ => None,
    }
}

/// Codex's native info cell, emitted after the model selection succeeds.
/// Source: openai/codex codex-rs/tui/src/app/event_dispatch.rs; the argument form
/// prints `for this session only` and, on the priority tier, a trailing `fast`.
fn codex_model_selection(current: &str) -> Option<(String, Option<String>)> {
    current.lines().rev().find_map(|line| line.trim().strip_prefix("• Model changed to ")).and_then(|selected| {
        let selected = selected.strip_suffix(" for this session only").or_else(|| selected.strip_suffix(" for this conversation")).unwrap_or(selected);
        let mut words = selected.split_whitespace().peekable();
        let model = words.next()?;
        if !model.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | ':')) { return None; }
        let effort = words.next_if(|level| matches!(*level, "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"));
        let _ = words.next_if_eq(&"fast");
        if words.next().is_some() { return None; }
        Some((model.to_owned(), effort.map(str::to_owned)))
    })
}

/// What a harness said to a typed model line. `output` is what the pane emitted since it was
/// typed: a repeated pick leaves the screen unchanged, so a line printed again is fresh.
fn model_outcome(cli: cas_mux::SupervisorCli, before: &str, current: &str, output: &str) -> Option<(Phase, String)> {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
    let (confirmed, refused): (&[&str], &[&str]) = match cli {
        Claude => (&["set model to ", "set effort level to "], &["model not changed"]),
        Codex => (&["• model changed to "], &["■ "]),
        Grok => (&["switched to "], &["unknown model:", "unknown effort level"]),
        Agy => (&["model set to ", "effort set to "], &["invalid model \"", "invalid effort \""]),
        _ => return None,
    };
    let (before, lower, output) = (before.to_lowercase(), current.to_lowercase(), output.to_lowercase());
    let fresh = |marker: &str| lower.contains(marker) && (!before.contains(marker) || output.contains(marker));
    let (phase, marker) = refused.iter().copied().find(|marker| fresh(marker)).map(|marker| (Phase::Rejected, marker))
        .or_else(|| confirmed.iter().copied().find(|marker| fresh(marker)).map(|marker| (Phase::Observed, marker)))?;
    let line = current.lines().rev().find(|line| line.to_lowercase().contains(marker))?;
    let line = line.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '⎿' | '•' | '■' | '✓'));
    Some((phase, super::work_events::redact(line).chars().take(240).collect()))
}

/// The one line a Model pick types. The id, effort and speed are checked against the served
/// list and the list's own id is typed, so no caller text reaches the pane.
fn model_line(cli: cas_mux::SupervisorCli, pick: &ModelPick, models: &[ModelOption]) -> Result<String, String> {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
    if pick.variant.is_some() { return Err("Only OpenCode accepts a named variant.".into()); }
    let effort = pick.effort.map(ModelEffort::as_str);
    let speed = pick.speed.map(ModelSpeed::as_str);
    let name = cli.display_name();
    if !matches!(cli, Claude | Codex | Grok | Agy) { return Err(format!("A model change is not available for {name}.")); }
    if models.is_empty() { return Err(format!("The {name} model list could not be read, so nothing was typed.")); }
    if speed.is_some() && cli != Codex { return Err(format!("A speed applies only to Codex, not {name}.")); }
    let listed = |id: &str| models.iter()
        .find(|model| model.id == id && model.id.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/' | '[' | ']')))
        .ok_or_else(|| format!("{:?} is not in the {name} model list.", id.chars().take(64).collect::<String>()));
    if cli == Claude {
        return match (pick.id.as_deref(), effort) {
            (Some(id), None) => Ok(format!("/model {}", listed(id)?.id)),
            (None, Some(effort)) if models.iter().any(|model| model.efforts.iter().any(|listed| listed == effort)) => Ok(format!("/effort {effort}")),
            (None, Some(effort)) => Err(format!("No {name} model lists the {effort} effort.")),
            _ => Err("A Claude change is a model or an effort, one at a time.".into()),
        };
    }
    let model = listed(pick.id.as_deref().ok_or_else(|| format!("A {name} change needs the model."))?)?;
    if let Some(effort) = effort && !model.efforts.iter().any(|listed| listed == effort) {
        return Err(format!("{} does not list the {effort} effort.", model.id));
    }
    match (cli, effort) {
        (Codex, _) => {
            let mut line = format!("/model {}", model.id);
            if let Some(effort) = effort { line.push_str(&format!(" --reasoning={effort}")); }
            if let Some(speed) = speed {
                if !model.speeds.iter().any(|listed| listed.id == speed) { return Err(format!("{} does not list the {speed} speed.", model.id)); }
                line.push_str(&format!(" --speed={speed}"));
            }
            Ok(line)
        }
        (Grok, Some(effort)) => Ok(format!("/model {} {effort}", model.id)),
        (Agy, Some(effort)) => Ok(format!("/model {}-{effort}", model.id)),
        (Agy, None) if !model.efforts.is_empty() => Err(format!("{} needs an effort: {}.", model.id, model.efforts.join(", "))),
        _ => Ok(format!("/model {}", model.id)),
    }
}

/// The `provider/model` an OpenCode pick asks its plugin for. The plugin alone can see the address
/// this session would use, so it checks that the model is local and loaded.
fn opencode_model(pick: &ModelPick) -> Result<(String, Option<String>), String> {
    if pick.speed.is_some() { return Err("OpenCode does not offer a speed setting.".into()); }
    if pick.variant.is_some() && pick.effort.is_some() { return Err("Choose one OpenCode reasoning level.".into()); }
    let variant = pick.variant.as_deref().or(pick.effort.map(ModelEffort::as_str));
    if variant.is_some_and(|v| v.is_empty() || v.len() > 1024 || v.trim() != v || v.chars().any(char::is_control)) {
        return Err("Invalid OpenCode variant.".into());
    }
    // A server's own name for a model may hold spaces.
    pick.id.as_deref().filter(|id| id.len() <= 1024 && id.trim() == *id && !id.chars().any(char::is_control)
        && id.split_once('/').is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty()))
        .map(|id| (id.to_owned(), variant.map(str::to_owned))).ok_or_else(|| "An OpenCode change needs a provider/model.".into())
}

/// What the plugin last answered, beside the model Cassy has on record for that session.
struct OpenCodeReading { answer: Option<cas_mux::OpenCodeModelAnswer>, recorded: Option<String>, recorded_effort: Option<String> }

/// `None` until the supervisor's session is registered.
fn read_opencode_answer(root: &std::path::Path, session: &str, supervisor: &str) -> Option<OpenCodeReading> {
    let agent = registered_supervisor(root, session, supervisor)?;
    let recorded = agent.metadata.get("supervisor_model").cloned();
    let recorded_effort = agent.metadata.get("supervisor_effort").cloned();
    Some(OpenCodeReading { recorded_effort, answer: cas_mux::opencode_model_answer(root, &agent.cc_session_id.unwrap_or(agent.id)), recorded })
}

fn opencode_model_outcome(answer: Option<&cas_mux::OpenCodeModelAnswer>, id: &str, variant: Option<&str>, waited: Duration) -> Option<(Phase, String)> {
    let clean = |text: &str| super::work_events::redact(text).chars().take(240).collect::<String>();
    match answer.filter(|answer| answer.id == id) {
        Some(answer) if answer.switched && variant.is_some() && answer.active_variant.as_deref() != variant =>
            Some((Phase::Unconfirmed, "OpenCode did not confirm the requested reasoning level.".into())),
        Some(answer) if answer.switched => {
            let level = answer.active_variant.as_deref().map(|v| format!(" · {}", clean(v))).unwrap_or_default();
            Some((Phase::Observed, format!("OpenCode switched this session to {}{level}.", clean(&answer.model))))
        }
        Some(answer) => Some((Phase::Rejected, format!("OpenCode kept its model: {}.", clean(&answer.detail)))),
        None if waited > OPENCODE_MODEL_DEADLINE => Some((Phase::Unconfirmed,
            "OpenCode did not confirm the model change. Check the model it shows in Raw output before picking again.".into())),
        None => None,
    }
}

fn record_supervisor_model(root: &std::path::Path, session: &str, supervisor: &str, model: Option<&str>, effort: Option<&str>) {
    let Some(agent) = registered_supervisor(root, session, supervisor) else { return };
    crate::agent_model::record(root, &agent.id, model, effort);
}

fn skill_name(command: Command) -> Option<&'static str> {
    match command { Command::Finish => Some("finish"), Command::Standby => Some("standby"), _ => None }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillTurn { Unseen, Running, Completed }

fn row_time(row: &serde_json::Value) -> Option<DateTime<Utc>> {
    row["timestamp_us"].as_i64().and_then(DateTime::from_timestamp_micros)
        .or_else(|| row["timestamp"].as_i64().and_then(|secs| DateTime::from_timestamp(secs, 0)))
        .or_else(|| cas_observe::harness_observation::json_timestamp(row))
        .or_else(|| cas_observe::harness_observation::agy_step_time(row))
}

fn row_since(row: &serde_json::Value, cli: cas_mux::SupervisorCli, after: DateTime<Utc>) -> bool {
    let whole = match cli {
        cas_mux::SupervisorCli::Agy => true,
        cas_mux::SupervisorCli::Grok => row["timestamp_us"].is_null() && row["timestamp"].is_i64(),
        _ => false,
    };
    row_time(row).is_some_and(|at| if whole { at.timestamp() >= after.timestamp() } else { at >= after })
}

/// A recorded request alone is still only submission. Observe its own native
/// turn end; never interpret the model's prose as proof of a successful wrap-up.
fn skill_turn(rows: &[serde_json::Value], cli: cas_mux::SupervisorCli, after: DateTime<Utc>, skill: &str) -> SkillTurn {
    use cas_observe::harness_observation::{AgyStep, agy_step, claude_is_turn_end, codex_turn_end_kind};
    let typed = |text: &str| { let text = text.trim(); text.strip_prefix('/').unwrap_or(text) == skill };
    let mut requested = false;
    for row in rows {
        if row["isSidechain"] == true || !row_since(row, cli, after) { continue; }
        match cli {
            cas_mux::SupervisorCli::Claude => {
                if row["type"] == "user" && row["isMeta"] != true {
                    requested |= row.pointer("/message/content").and_then(|v| v.as_str())
                        .is_some_and(|text| text.contains(&format!("<command-name>/{skill}</command-name>")));
                }
                if requested && row["type"] == "assistant" && row.pointer("/message/stop_reason").is_some_and(|v| v == "end_turn") { return SkillTurn::Completed; }
                if claude_is_turn_end(row) { requested = false; }
            }
            cas_mux::SupervisorCli::Codex => {
                if row["type"] == "response_item" && row["payload"]["type"] == "message" && row["payload"]["role"] == "user" {
                    let text = row["payload"]["content"].as_array().map(|blocks| blocks.iter()
                        .filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                    requested |= text.trim() == skill || text.trim().strip_prefix('$') == Some(skill);
                }
                if requested && row["type"] == "event_msg" && row["payload"]["type"] == "task_complete" { return SkillTurn::Completed; }
                let started = row["type"] == "event_msg" && matches!(row["payload"]["type"].as_str(), Some("task_started" | "turn_started"));
                if started || codex_turn_end_kind(row).is_some() { requested = false; }
            }
            cas_mux::SupervisorCli::OpenCode => {
                if row["type"] == "prompt" { requested |= row["text"].as_str().is_some_and(|text| text.trim() == skill); }
                if row["type"] == "turn_ended" {
                    if requested && row["outcome"] == "succeeded" { return SkillTurn::Completed; }
                    requested = false;
                }
            }
            cas_mux::SupervisorCli::Agy => {
                if row["type"] == "USER_INPUT" {
                    let text = row["content"].as_str().unwrap_or_default();
                    requested |= typed(text.split_once("<USER_REQUEST>").and_then(|(_, rest)| rest.split_once("</USER_REQUEST>")).map_or(text, |(body, _)| body));
                }
                if requested && agy_step(row) == AgyStep::TurnEnd { return SkillTurn::Completed; }
                if row["type"] == "PLANNER_RESPONSE" && row["status"] == "CANCELED" { requested = false; }
            }
            cas_mux::SupervisorCli::Grok => {
                let update = &row["params"]["update"];
                if update["sessionUpdate"] == "user_message_chunk" { requested |= update["content"]["text"].as_str().is_some_and(typed); }
                if update["sessionUpdate"] == "turn_completed" {
                    if requested && update["stop_reason"].as_str().is_some_and(|reason| !matches!(reason, "cancelled" | "error")) { return SkillTurn::Completed; }
                    requested = false;
                }
            }
        }
    }
    if requested { SkillTurn::Running } else { SkillTurn::Unseen }
}

fn registered_supervisor(cas_dir: &std::path::Path, session: &str, supervisor: &str) -> Option<cas_types::Agent> {
    let store = crate::store::open_agent_store(cas_dir).ok()?;
    store.list(None).ok()?.into_iter().filter(|agent|
        (agent.name == supervisor || agent.id == supervisor)
            && agent.role == cas_types::AgentRole::Supervisor
            && agent.factory_session.as_deref() == Some(session))
        .max_by_key(|agent| (agent.status == cas_types::AgentStatus::Active, agent.registered_at))
}

fn supports_opencode_reconnect(root: &std::path::Path, pane: &cas_mux::Pane) -> bool {
    pane.harness() == cas_mux::SupervisorCli::OpenCode && pane.harness_session_id().is_some_and(|own| {
        cas_observe::opencode_liveness::observe(root, &own, Utc::now().timestamp_millis() as u64, true)
            .is_some_and(|observation| observation.state.reload_supported)
    })
}

fn request_opencode_reconnect(root: &std::path::Path, pane: &cas_mux::Pane) -> anyhow::Result<()> {
    let own = pane.harness_session_id().ok_or_else(|| anyhow::anyhow!("OpenCode has no launch session ID"))?;
    cas_mux::request_opencode_reload(root, &own, (Utc::now() + OPENCODE_REQUEST_TTL).timestamp_millis())?;
    Ok(())
}

/// The Cassy session whose files the OpenCode supervisor's plugin reads and writes.
fn opencode_session(root: &std::path::Path, session: &str, supervisor: &str) -> Option<String> {
    let agent = registered_supervisor(root, session, supervisor)?;
    Some(agent.cc_session_id.unwrap_or(agent.id))
}

pub fn supervisor_transcript(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli) -> Option<std::path::PathBuf> {
    let agent = registered_supervisor(cas_dir, session, supervisor)?;
    if cli == cas_mux::SupervisorCli::Codex {
        if let Some(native) = agent.cc_session_id.as_deref().filter(|id| !id.starts_with("codex-")) {
            let path = cas_observe::transcripts::resolve_codex_mirror_transcript(
                Some(cas_dir.parent()?.to_str()?), agent.metadata.get("supervisor_account_dir").map(String::as_str),
                &|path| std::fs::File::open(path).ok()
                    .and_then(|file| std::io::BufRead::lines(std::io::BufReader::new(file)).next())
                    .and_then(Result::ok)
                    .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
                    .is_some_and(|row| row["type"] == "session_meta"
                        && row["payload"].get("id").or_else(|| row["payload"].get("session_id")).and_then(serde_json::Value::as_str) == Some(native)),
            );
            if path.is_some() { return path; }
        }
        let queue = crate::store::open_prompt_queue_store(cas_dir).ok()?;
        return super::commander_mirror::unbound_codex_supervisor_rollout(cas_dir.parent()?, queue.as_ref(), session, &agent);
    }
    if cli == cas_mux::SupervisorCli::Claude
        && let Some(account) = agent.metadata.get("supervisor_account_dir")
    {
        // Claude's generic worker resolver searches the daemon's ambient
        // roots. The supervisor's registered account is the launch authority.
        return transcript_path_from_resolution(resolve_transcript_in_roots(
            &[std::path::Path::new(account).join("projects")],
            cas_dir.parent()?.to_str(), agent.cc_session_id.as_deref()?, cli,
        ));
    }
    // OpenCode's plugin writes under the Cassy session id, which every registration has.
    let native = agent.cc_session_id.as_deref().or((cli == cas_mux::SupervisorCli::OpenCode).then_some(&agent.id))?;
    cas_observe::transcripts::session_transcript_path(
        cas_dir, cas_dir.parent()?.to_str(), native, cli,
        agent.metadata.get("supervisor_account_dir").map(String::as_str))
}

/// Read the running session, not `claude --version`: an install can replace
/// that executable while an older supervisor is still alive.
pub fn verify_claude_reload_version(root: &std::path::Path, session: &str, supervisor: &str) -> anyhow::Result<()> {
    const MINIMUM: [u64; 3] = [2, 1, 311];
    let observed = supervisor_transcript(root, session, supervisor, cas_mux::SupervisorCli::Claude)
        .and_then(|path| cas_observe::worker_liveness::read_jsonl_tail(&path, 256 * 1024))
        .and_then(|(_, tail)| tail.split_inclusive('\n').filter(|line| line.ends_with('\n')).rev()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|row| row.get("version").and_then(serde_json::Value::as_str).map(str::to_owned)));
    let parsed = observed.as_deref().and_then(|version| {
        let mut parts = version.split('.');
        let triple = [parts.next()?.parse::<u64>().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?];
        parts.next().is_none().then_some(triple)
    });
    anyhow::ensure!(parsed.is_some_and(|version| version >= MINIMUM),
        "Reload Cassy was not sent: Claude Code has an unverified version ({}). This action requires observed Claude Code 2.1.311 or newer.", observed.as_deref().unwrap_or("unknown"));
    Ok(())
}

/// Codex streams silently for seconds under an idle-looking prompt (cas-3980),
/// so its rollout decides: busy while the last turn marker is a start. Only the
/// last marker counts; a killed or forked session leaves earlier starts unclosed.
/// The window grows until it holds a marker, as one turn can outgrow any tail.
/// `None` means the rollout could not be read.
fn codex_turn_open(path: &std::path::Path) -> Option<bool> {
    const MAX_WINDOW: u64 = 64 * 1024 * 1024;
    let mut window = 256 * 1024;
    loop {
        let (start, tail) = cas_observe::worker_liveness::read_jsonl_tail(path, window)?;
        // A last line without its newline is still being written.
        let marker = tail.split_inclusive('\n').filter(|line| line.ends_with('\n')).rev()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|row| {
                if cas_observe::harness_observation::codex_turn_end_kind(&row).is_some() { return Some(false) }
                (row["type"] == "event_msg" && matches!(row["payload"]["type"].as_str(), Some("task_started" | "turn_started"))).then_some(true)
            });
        if marker.is_some() { return marker; }
        if start == 0 { return Some(false); }
        if window >= MAX_WINDOW { return None; }
        window *= 2;
    }
}

/// Positive native completion may release an idle prompt even while a shell
/// repaints the footer. A newer user turn keeps Finish queued (cas-88ca).
pub(super) fn command_turn_idle(root: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli) -> Option<bool> {
    if cli == cas_mux::SupervisorCli::OpenCode {
        use cas_mux::{OpenCodeLiveness, OpenCodeLivenessVerdict};

        let id = opencode_session(root, session, supervisor)?;
        let projection = cas_observe::opencode_liveness::observe(
            root, &id, Utc::now().timestamp_millis().max(0) as u64, true,
        )?;
        return match projection.verdict {
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle) => {
                Some(!cas_observe::opencode_liveness::active_tool(&projection))
            }
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Busy) => Some(false),
            _ => None,
        };
    }
    let path = supervisor_transcript(root, session, supervisor, cli)?;
    native_turn_idle(&path, cli)
}

fn native_turn_idle(path: &std::path::Path, cli: cas_mux::SupervisorCli) -> Option<bool> {
    if cli == cas_mux::SupervisorCli::Codex { return codex_turn_open(path).map(|open| !open); }
    let turns = cas_observe::harness_observation::latest_turn_observations(path, cli);
    if turns.completion.is_some() { Some(true) }
    else if turns.wake.is_some() { Some(false) }
    else { None }
}

fn transcript_rows(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli, after: DateTime<Utc>) -> Option<Vec<serde_json::Value>> {
    rows_since(&supervisor_transcript(cas_dir, session, supervisor, cli)?, cli, after)
}

fn rows_since(path: &std::path::Path, cli: cas_mux::SupervisorCli, after: DateTime<Utc>) -> Option<Vec<serde_json::Value>> {
    const MAX_WINDOW: u64 = 64 * 1024 * 1024;
    let mut window = 512 * 1024;
    loop {
        let (start, tail) = cas_observe::worker_liveness::read_jsonl_tail(path, window)?;
        let rows: Vec<serde_json::Value> = tail.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let reached = rows.iter().find(|row| row_time(row).is_some()).is_some_and(|row| !row_since(row, cli, after));
        if start == 0 || reached || window >= MAX_WINDOW { return Some(rows); }
        window *= 2;
    }
}

fn finish_observation(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli, after: DateTime<Utc>, skill: &str) -> Option<(Phase, String)> {
    match skill_turn(&transcript_rows(cas_dir, session, supervisor, cli, after)?, cli, after, skill) {
        SkillTurn::Unseen => None,
        SkillTurn::Running => Some((Phase::Submitted, format!("The supervisor is running /{skill}; its turn has not ended."))),
        SkillTurn::Completed => Some((Phase::Observed, format!("The harness completed the {skill} request. Review its reply for the wrap-up result; this does not imply the session exited."))),
    }
}

fn opencode_compacted(cas_dir: &std::path::Path, session: &str, supervisor: &str, after: DateTime<Utc>) -> Option<String> {
    transcript_rows(cas_dir, session, supervisor, cas_mux::SupervisorCli::OpenCode, after)?.iter()
        .any(|row| row["type"] == "compacted" && cas_observe::harness_observation::json_timestamp(row).is_some_and(|at| at >= after))
        .then(|| "Context compaction confirmed by the supervisor's harness.".into())
}

/// OpenCode records a `!` line and its output as one row.
fn opencode_shell_output(rows: &[serde_json::Value], after: DateTime<Utc>, input: &str) -> Option<String> {
    let row = rows.iter().find(|row| row["type"] == "shell" && row["command"].as_str().map(str::trim) == Some(input.trim())
        && cas_observe::harness_observation::json_timestamp(row).is_some_and(|at| at >= after))?;
    Some(row["output"].as_str().unwrap_or_default().trim_end().to_owned())
}

/// Claude Code's bash mode records the typed line, then its output, as two user
/// rows. `None` until both are there. The output arrives XML-escaped.
fn shell_output(rows: &[serde_json::Value], after: DateTime<Utc>, input: &str) -> Option<String> {
    let typed = format!("<bash-input>{input}</bash-input>");
    let mut ran = false;
    for row in rows {
        if row["type"] != "user" || row["isSidechain"] == true || !row["timestamp"].as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|at| at >= after) { continue; }
        let Some(text) = row.pointer("/message/content").and_then(|v| v.as_str()) else { continue };
        if !ran { ran = text == typed; continue; }
        if !text.starts_with("<bash-stdout>") { continue; }
        let section = |tag: &str| text.split_once(&format!("<{tag}>")).and_then(|(_, rest)| rest.split_once(&format!("</{tag}>"))).map_or("", |(body, _)| body);
        let output = [section("bash-stdout"), section("bash-stderr")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n");
        return Some(output.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&").trim_end().to_owned());
    }
    None
}

fn shell_detail(output: &str, turn_follows: bool) -> String {
    let said = if output.is_empty() { "The harness ran the shell command; it printed nothing." } else { "The harness ran the shell command. Its output is below." };
    if turn_follows { format!("{said} Claude then takes a model turn on it.") } else { said.to_owned() }
}

/// Codex, Grok and agy print a `!` line's output into their history, each in its own frame:
/// `• You ran cmd` then `└ out`, `┃  $  cmd` then `┃  out`, `● ! cmd` then `⎿  out`.
fn shell_screen_output(cli: cas_mux::SupervisorCli, screen: &str, input: &str) -> Option<String> {
    use cas_mux::SupervisorCli::{Agy, Codex, Grok};
    let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let typed = squash(input);
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines.iter().rposition(|line| {
        let line = squash(line.trim_start_matches(['┃', ' ']));
        match cli {
            Codex => line.strip_prefix("• You ran ").is_some_and(|ran| ran == typed),
            Grok => line.strip_prefix("$ ").is_some_and(|ran| ran == typed),
            Agy => line.strip_prefix("● ! ").is_some_and(|ran| ran == typed),
            _ => false,
        }
    })?;
    let mut output = Vec::new();
    for line in &lines[at + 1..] {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['─', '╭', '╰', '│']) || line.starts_with("Worked for") { break; }
        let line = line.trim_start_matches(['┃', '└', '⎿']).trim();
        if !(line.is_empty() && output.is_empty()) { output.push(line.to_owned()); }
    }
    Some(output.join("\n").trim_end().to_owned())
}

/// The hook is an independent source: SessionStart(source=compact|clear) says
/// the harness has created that context. Never infer it from command echo.
fn hook_observation(cas_dir: &std::path::Path, session: &str, supervisor: &str, command: Command, after: DateTime<Utc>) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let source = match command { Command::Compact => "compact", Command::Clear => "clear", _ => return None };
    for date in [after.date_naive(), Utc::now().date_naive()] {
        let path = cas_dir.join("logs").join(format!("factory-session-{date}.log"));
        let Ok(mut file) = std::fs::File::open(path) else { continue };
        let len = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(64 * 1024))).ok()?;
        let mut tail = String::new(); file.take(64 * 1024).read_to_string(&mut tail).ok()?;
        for line in tail.lines() {
            let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            if row["event"] == "session_start_fired" && row["factory_session"] == session
                && row["agent"] == supervisor && row["source"] == source
                && row["timestamp"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|at| at >= after) {
                return Some(format!("The harness started its {source} context (SessionStart hook)."));
            }
        }
    }
    None
}

impl FactoryDaemon {
    /// Keep the status bar's supervisor build badge current. The registry read
    /// runs off the loop; the badge changes only when a new process loads.
    pub fn refresh_supervisor_cassy_badge(&mut self) {
        if let Some(job) = self.supervisor_commands.badge.take_if(|job| job.is_finished()) {
            if let Some(Ok(badge)) = futures_util::FutureExt::now_or_never(job) { self.app.supervisor_cassy_badge = badge; }
        }
        if self.supervisor_commands.badge.is_some() || self.supervisor_commands.badge_polled.is_some_and(|at| at.elapsed() < BADGE_POLL) { return; }
        self.supervisor_commands.badge_polled = Some(Instant::now());
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        self.supervisor_commands.badge = Some(tokio::task::spawn_blocking(move ||
            registered_cassy_server(&root, &session, &supervisor).as_ref().and_then(loaded_badge)));
    }
    /// Reconnect a Claude or OpenCode supervisor still on an older Cassy MCP at its next quiet
    /// moment (cas-cc14): the same idle gates as a queued command, no receipt, and it
    /// yields to any operator command or restart in flight.
    pub fn advance_auto_reload(&mut self) {
        use cas_mux::SupervisorCli::{Claude, OpenCode};
        let auto = &mut self.supervisor_commands.auto_reload;
        let Some(cli @ (Claude | OpenCode)) = self.app.mux.supervisor().filter(|pane| !pane.has_exited()).map(|pane| pane.harness())
            else { auto.lagging = None; auto.waiting = None; return };
        if let Some(job) = auto.scan.take_if(|job| job.is_finished()) {
            auto.lagging = futures_util::FutureExt::now_or_never(job).and_then(Result::ok).flatten();
        }
        if auto.scan.is_none() && auto.scanned.is_none_or(|at| at.elapsed() >= AUTO_RELOAD_SCAN) {
            auto.scanned = Some(Instant::now());
            let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
            let attempted = auto.attempted.clone();
            auto.scan = Some(tokio::task::spawn_blocking(move || lagging_build(&root, &session, &supervisor, cli, attempted.as_deref())));
        }
        let Some(installed) = auto.lagging.clone().filter(|installed| auto.attempted.as_ref() != Some(installed)) else { auto.waiting = None; return };
        // Unrestored receipts may hold a queued command; a restart or an operator command in flight owns the prompt.
        // The idle sample is dropped with the block: the turn may reopen before it lifts, and a stale idle=true would type into it.
        if !self.supervisor_commands.restored || self.supervisor_commands.restart.is_some() || self.supervisor_commands.records.values()
            .any(|record| matches!(record.receipt.phase, Phase::Queued | Phase::Submitted) || record.receipt.interactive) { auto.idle = None; auto.waiting = None; return; }
        if auto.idle.as_ref().is_none_or(|job| !job.is_finished()) {
            if auto.idle.is_none() && auto.idle_polled.is_none_or(|at| at.elapsed() >= COMMAND_READINESS_POLL) {
                auto.idle_polled = Some(Instant::now());
                let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
                auto.idle = Some(tokio::task::spawn_blocking(move || command_turn_idle(&root, &session, &supervisor, cli)));
            }
            return;
        }
        let idle = auto.idle.take().and_then(|job| futures_util::FutureExt::now_or_never(job)).and_then(Result::ok).flatten();
        let Some(pane) = self.app.mux.supervisor() else { return };
        // Automatic reload also waits for a clear screen when the native turn has ended.
        let hold = queued_hold(idle, pane, self.app.mux.pane_inject_busy(pane.id()), false);
        let plugin = supports_opencode_reconnect(self.app.cas_dir(), pane);
        if cli == OpenCode {
            auto.waiting = hold;
            auto.waiting_for_restart = !plugin;
        }
        if hold.is_some() { return; }
        let reconnect = if plugin {
            request_opencode_reconnect(self.app.cas_dir(), pane)
        } else if cli == OpenCode {
            match self.begin_supervisor_restart("automatic Reload Cassy") {
                Ok(true) => Ok(()),
                Ok(false) => return,
                Err(detail) => Err(anyhow::anyhow!(detail)),
            }
        } else {
            pane.inject_command_tracked("/mcp reconnect cas").map(|_| ()).map_err(anyhow::Error::from)
        };
        match reconnect {
            Ok(()) => {
                tracing::info!(%installed, "installed build is newer than the supervisor's Cassy MCP; reconnecting it at the turn boundary");
                self.supervisor_commands.auto_reload.attempted = Some(installed);
                self.supervisor_commands.auto_reload.lagging = None;
            }
            Err(error) => tracing::warn!(%error, "automatic Reload Cassy could not start; retrying at the next quiet moment"),
        }
    }
    /// Record what OpenCode's plugin did with a model pick, whether or not a browser is still asking.
    pub fn advance_opencode_model(&mut self) {
        if !self.app.mux.supervisor().is_some_and(|pane| pane.harness() == cas_mux::SupervisorCli::OpenCode) { return; }
        if let Err(error) = self.restore_supervisor_commands() { tracing::warn!(%error, "command restore deferred"); return; }
        if let Some(job) = self.supervisor_commands.opencode_answer.take_if(|job| job.is_finished()) {
            if let Some(Ok(Some(reading))) = futures_util::FutureExt::now_or_never(job) { self.apply_opencode_reading(reading); }
            return;
        }
        let state = &self.supervisor_commands;
        let waiting = state.records.values().any(|record| record.receipt.command == Command::Model
            && matches!(record.receipt.phase, Phase::Submitted | Phase::Unconfirmed) && record.started.elapsed() < OPENCODE_ANSWER_WATCH);
        if state.opencode_answer.is_some() || !waiting && state.opencode_answer_read
            || state.opencode_answer_polled.is_some_and(|at| at.elapsed() < OPENCODE_ANSWER_POLL) { return; }
        self.supervisor_commands.opencode_answer_polled = Some(Instant::now());
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        self.supervisor_commands.opencode_answer = Some(tokio::task::spawn_blocking(move || read_opencode_answer(&root, &session, &supervisor)));
    }

    /// The same, at once.
    fn settle_opencode_model(&mut self) {
        if !self.app.mux.supervisor().is_some_and(|pane| pane.harness() == cas_mux::SupervisorCli::OpenCode) { return; }
        // A read already under way may be older than this one.
        self.supervisor_commands.opencode_answer = None;
        if let Some(reading) = read_opencode_answer(self.app.cas_dir(), &self.session_name, self.app.supervisor_name()) { self.apply_opencode_reading(reading); }
    }

    fn apply_opencode_reading(&mut self, OpenCodeReading { answer, recorded, recorded_effort }: OpenCodeReading) {
        self.supervisor_commands.opencode_answer_read = true;
        // The plugin names the model it holds the session to, whatever became of the latest pick.
        if let Some(answer) = &answer && let Some(active) = answer.active.as_deref() {
            let level = answer.active_variant.as_deref();
            if recorded.as_deref() != Some(active) || recorded_effort.as_deref() != level {
                record_supervisor_model(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), Some(active), level);
            }
            if self.app.mux.supervisor_launch().is_some_and(|launch| launch.model.as_deref() != Some(active) || launch.effort.as_deref() != level) {
                self.app.mux.set_supervisor_model(Some(active), level);
            }
        }
        let mut settled = false;
        for record in self.supervisor_commands.records.values_mut().filter(|record| record.receipt.command == Command::Model) {
            let id = format!("{}/{}", record.receipt.device_id, record.receipt.client_ref);
            let variant = record.model_pick.as_ref().and_then(|pick| pick.variant.as_deref().or(pick.effort.map(ModelEffort::as_str)));
            let Some((phase, detail)) = opencode_model_outcome(answer.as_ref(), &id, variant, record.started.elapsed()) else { continue };
            // A receipt that says nothing was confirmed changes only for the plugin's own answer.
            if record.receipt.phase != Phase::Submitted && (record.receipt.phase != Phase::Unconfirmed || phase == Phase::Unconfirmed) { continue; }
            record.receipt.phase = phase;
            record.receipt.detail = detail;
            settled = true;
        }
        if settled && let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "could not persist the model change receipt"); }
    }

    /// Keep an authenticated queued command until the current native turn ends.
    /// This runs independently of browser polling and never waits on the daemon loop.
    pub fn advance_queued_command(&mut self) {
        if let Err(error) = self.restore_supervisor_commands() { tracing::warn!(%error, "command restore deferred"); return; }
        if self.app.mux.supervisor().is_some_and(|pane| pane.has_exited()) {
            if let Err(error) = self.abandon_queued_supervisor_commands() { tracing::warn!(%error, "command abandonment deferred"); }
            return;
        }
        let Some(owner) = self.supervisor_commands.records.iter()
            .find(|(_, record)| record.receipt.phase == Phase::Queued).map(|(owner, _)| owner.clone()) else { return };
        if self.supervisor_commands.readiness.as_ref().is_none_or(|job| !job.is_finished()) {
            if self.supervisor_commands.readiness.is_none() {
                if self.supervisor_commands.readiness_polled.is_some_and(|at| at.elapsed() < COMMAND_READINESS_POLL) { return; }
                let root = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone();
                let supervisor = self.app.supervisor_name().to_owned();
                let cli = self.app.harness_for(&supervisor);
                self.supervisor_commands.readiness_polled = Some(Instant::now());
                self.supervisor_commands.readiness = Some(tokio::task::spawn_blocking(move || command_turn_idle(&root, &session, &supervisor, cli)));
            }
            return;
        }
        let idle = self.supervisor_commands.readiness.take()
            .and_then(|job| futures_util::FutureExt::now_or_never(job)).and_then(Result::ok).flatten();
        self.submit_queued_command(owner, idle, false);
    }

    fn submit_queued_command(&mut self, owner: Owner, idle: Option<bool>, reload_now: bool) {
        let Some(pane) = self.app.mux.supervisor() else { return };
        let command = self.supervisor_commands.records[&owner].receipt.command;
        let rerun = self.supervisor_commands.records[&owner].reload_restart;
        let reload = command == Command::ReloadCassy;
        // An ACP pane has no panel to walk.
        let plugin = reload && supports_opencode_reconnect(self.app.cas_dir(), pane);
        let restart = reload && !plugin && (matches!(pane.harness(), cas_mux::SupervisorCli::Codex | cas_mux::SupervisorCli::OpenCode)
            || pane.transport_kind() == cas_mux::transport::TransportKind::Acp || rerun);
        let walks = reload && !restart && matches!(pane.harness(), cas_mux::SupervisorCli::Grok | cas_mux::SupervisorCli::Agy);
        let text = command.mapping(pane.harness());
        if text.is_none() && !restart && !plugin { return; }
        if !(plugin && reload_now) && let Some(hold) = queued_hold(idle, pane, self.app.mux.pane_inject_busy(pane.id()), true) {
            let record = self.supervisor_commands.records.get_mut(&owner).expect("queued command remains owned");
            // A queued restart keeps its own account: its reload was typed before. Codex reloads
            // by restarting, so a queued reload is named, not given a slash command it never types.
            let name = if reload { "Reload Cassy".to_owned() } else { slash(command) };
            if !rerun { record.receipt.detail = format!("{name} is queued: {hold}. Nothing has been typed yet."); }
            return;
        }
        if walks && let Err(error) = self.app.preflight_supervisor_restart() {
            self.refuse_queued(&owner, format!("Reload Cassy was not sent: the supervisor could not be restarted if its own reload fails ({error}). Nothing was typed."));
            return;
        }
        let before = screen(pane);
        let output_from = self.pane_buffers.get(pane.id()).map_or(0, |buffer| buffer.position());
        // Commit the one-way claim before writing any bytes. Failure to acquire
        // the store leaves the queue untouched for the next pass. A restart that
        // follows a walk was claimed when its slash command was typed.
        if !rerun {
            let record = &self.supervisor_commands.records[&owner];
            let mut claimed = record.saved().expect("serializable command receipt");
            claimed["receipt"]["phase"] = serde_json::json!(Phase::Submitted);
            claimed["at"] = serde_json::json!(Utc::now());
            match durable::write(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &claimed, durable::Write::Claim) {
                Ok(true) => {},
                Ok(false) => {
                    let record = self.supervisor_commands.records.get_mut(&owner).unwrap();
                    record.receipt.phase = Phase::Unconfirmed;
                    record.receipt.detail = "Command was already claimed; execution is uncertain. Do not resend automatically.".into();
                    return;
                },
                Err(error) => { tracing::warn!(%error, "command claim deferred"); return; },
            }
        }
        if plugin {
            let at = (Instant::now(), std::time::SystemTime::now());
            let result = request_opencode_reconnect(self.app.cas_dir(), pane);
            let record = self.supervisor_commands.records.get_mut(&owner).unwrap();
            record.started = at.0;
            record.at = Utc::now();
            record.receipt.can_reload_now = false;
            match result {
                Ok(()) => {
                    let auto = &mut self.supervisor_commands.auto_reload;
                    if let Some(installed) = auto.lagging.take() { auto.attempted = Some(installed); }
                    auto.waiting = None;
                    record.sent = Some(Sent::Requested(at));
                    record.receipt.phase = Phase::Submitted;
                    record.receipt.detail = "OpenCode was asked to reconnect Cassy. Waiting for the installed build.".into();
                }
                Err(error) => {
                    record.receipt.phase = Phase::Refused;
                    record.receipt.detail = format!("OpenCode reconnect request failed: {error}");
                }
            }
            if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
            return;
        }
        if restart {
            self.restart_to_reload(&owner, if rerun { "The harness's own reload did not start a new Cassy process. Restarting the supervisor on the installed build; workers keep running." }
                else { "Restarting the supervisor on the installed build; workers keep running." });
            return;
        }
        let Some(text) = text else { return };
        let write = pane.inject_command_tracked(text);
        let record = self.supervisor_commands.records.get_mut(&owner).expect("queued command remains owned");
        match write {
            Ok(write) => {
                record.before_command = before.clone(); record.before = before;
                record.output_from = output_from;
                record.at = Utc::now(); record.started = Instant::now();
                record.sent = (reload && !walks).then(|| Sent::Key(write.clone()));
                record.write = Some(write);
                record.receipt.phase = Phase::Submitted;
                record.receipt.detail = "Command submitted; harness execution is not confirmed yet.".into();
                record.menu = walks.then(|| Menu::new(pane));
                if walks { pane.hold_for_panel_walk(true); }
            }
            Err(error) => {
                record.receipt.phase = Phase::Unconfirmed;
                record.receipt.detail = format!("Command write failed; execution is uncertain: {error}. Do not resend automatically.");
            }
        }
        if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
    }
    /// Reload Cassy by replacing the supervisor's pane; the replacement's MCP process proves it.
    fn restart_to_reload(&mut self, owner: &Owner, detail: &str) {
        let restarted = self.begin_supervisor_restart("Commander Reload Cassy");
        let Some(record) = self.supervisor_commands.records.get_mut(owner) else { return };
        record.sent = None; record.at = Utc::now(); record.started = Instant::now(); record.menu = None; record.reload_restart = false;
        match restarted {
            Ok(true) => { record.receipt.phase = Phase::Submitted; record.receipt.detail = detail.to_owned(); }
            Ok(false) => {
                record.receipt.phase = Phase::Refused;
                record.receipt.detail = "Reload Cassy was not sent: the supervisor has ended.".into();
            }
            Err(detail) => { record.receipt.phase = Phase::Refused; record.receipt.detail = detail; }
        }
        if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
    }
    /// A queued command that cannot be typed ends here, with nothing typed.
    fn refuse_queued(&mut self, owner: &Owner, detail: String) {
        let Some(record) = self.supervisor_commands.records.get_mut(owner) else { return };
        record.receipt.phase = Phase::Refused; record.receipt.detail = detail; record.menu = None;
        record.at = Utc::now(); record.started = Instant::now();
        if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
    }
    /// End a queued command, or the tracking of an open chooser, with nothing typed. `by` names
    /// what cancelled it when that was not Dismiss.
    fn cancel_held(&mut self, owner: &Owner, by: &str) {
        let Some(record) = self.supervisor_commands.records.get_mut(owner) else { return };
        record.receipt.detail = if record.reload_restart {
            format!("Queued restart cancelled{by}. The supervisor was not restarted and Cassy was not reloaded.")
        } else if record.receipt.phase == Phase::Queued {
            format!("Queued command cancelled{by}. Nothing was typed.")
        } else { "Chooser tracking cancelled. Nothing was typed; close the native chooser before sending another command.".into() };
        record.reload_restart = false;
        record.receipt.phase = Phase::Cancelled;
        record.receipt.interactive = false;
        record.started = Instant::now();
        record.at = Utc::now();
        if let Some(job) = record.hook.take() { job.abort(); }
        if let Some(job) = self.supervisor_commands.readiness.take() { job.abort(); }
        self.supervisor_commands.readiness_polled = None;
    }
    /// The harness's own reload did not start a new Cassy: the supervisor restarts at the next quiet
    /// moment any queued command waits for. The store keeps its submitted row, so a daemon restart
    /// reads it as uncertain rather than typing again.
    fn queue_reload_restart(&mut self, owner: &Owner) {
        let Some(record) = self.supervisor_commands.records.get_mut(owner) else { return };
        record.menu = None; record.reload_restart = true;
        record.receipt.phase = Phase::Queued;
        record.receipt.detail = "The harness's own reload did not start a new Cassy process. The supervisor restarts on the installed build once its prompt is empty and its turn has ended; nothing is closed before then, and workers keep running.".into();
        record.at = Utc::now(); record.started = Instant::now();
        self.supervisor_commands.readiness_polled = None;
        if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
    }
    /// Walk Grok's or agy's MCP panel for a submitted Reload Cassy, a key at a time. The walk owns
    /// the pane only while `Menu::lost` says so; the moment it does not, it sends nothing more.
    /// A panel that does not behave, or a restart the registry never shows, queues the supervisor
    /// restart behind the same idle gate as any command and never kills at once.
    pub async fn advance_reload_menu(&mut self) {
        enum Then { Wait, Save, Queue }
        let walking = self.supervisor_commands.records.values().any(|record| record.menu.as_ref().is_some_and(|menu| menu.stage != Stage::Verifying));
        let Some(pane) = self.app.mux.supervisor().filter(|pane| !pane.has_exited()) else {
            for record in self.supervisor_commands.records.values_mut() { record.menu = None; }
            return;
        };
        let owner = self.supervisor_commands.records.iter().find(|(_, record)| record.menu.is_some()).map(|(owner, _)| owner.clone());
        if owner.is_none() && !matches!(pane.harness(), cas_mux::SupervisorCli::Grok | cas_mux::SupervisorCli::Agy) { pane.hold_for_panel_walk(false); return; }
        let text = screen(pane);
        let visible = reload_menu::panel_visible(pane.harness(), &text);
        pane.hold_for_panel_walk(walking || visible);
        let stray = &mut self.supervisor_commands.stray_panel;
        let Some(owner) = owner else {
            // A cancelled walk, a daemon reexec or the operator's own /mcp can leave a panel up that
            // holds every delivery. Once nobody has typed for a grace, and no inject or turn is in
            // the pane, close it with the key a walk closes it with (cas-1837).
            let seq = pane.input_seq();
            match *stray {
                _ if !visible => *stray = None,
                Some((seen, since)) if seen == seq => {
                    if since.elapsed() >= reload_menu::STRAY_GRACE && !self.app.mux.pane_inject_busy(pane.id()) && !turn_running(&text) {
                        if let Err(error) = pane.deliver_panel_key(reload_menu::ESC).await { tracing::warn!(%error, "stray MCP panel not closed"); }
                        *stray = Some((seq, Instant::now()));
                    }
                }
                _ => *stray = Some((seq, Instant::now())),
            }
            return;
        };
        *stray = None;
        let seen = Seen { cli: pane.harness(), pane: (pane.id(), pane.spawned_at()), seq: pane.input_seq(),
            inject_pending: self.app.mux.inject_pending(pane.id()), restarting: self.supervisor_commands.restart.is_some(), screen: &text };
        let record = self.supervisor_commands.records.get_mut(&owner).expect("menu owner found");
        let detached = record.receipt.phase != Phase::Submitted;
        let menu = record.menu.as_mut().expect("menu owner found");
        if menu.pane.is_none() { menu.pane = Some((seen.pane.0.to_owned(), seen.pane.1)); menu.seq = seen.seq; }
        menu.opened |= reload_menu::panel_visible(seen.cli, &text);
        if let Some(reason) = menu.lost(&seen) {
            if !detached {
                record.receipt.phase = Phase::Cancelled;
                record.receipt.detail = format!("Reload Cassy stopped because {reason}. No further key was sent and nothing was restarted. Check the supervisor pane, then Reload Cassy again.");
                record.at = Utc::now(); record.started = Instant::now();
            }
            record.menu = None;
            if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); }
            return;
        }
        let then = 'walk: {
            if menu.stage == Stage::Verifying {
                if detached { record.menu = None; break 'walk Then::Save; }
                if let Some(job) = menu.check.take_if(|job| job.is_finished()) {
                    break 'walk match futures_util::FutureExt::now_or_never(job).and_then(Result::ok) {
                        Some(true) => { record.menu = None; Then::Wait }
                        _ if menu.entered.elapsed() >= reload_menu::VERIFY_WAIT => Then::Queue,
                        _ => Then::Wait,
                    };
                }
                if menu.check.is_none() && menu.acted.elapsed() >= reload_menu::VERIFY_POLL {
                    menu.acted = Instant::now();
                    let (root, session, supervisor, before, sent) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned(), record.reload_before.clone(), record.sent.as_ref().and_then(Sent::mark));
                    menu.check = Some(tokio::task::spawn_blocking(move || reload_observation(&root, &session, &supervisor, &before, sent).is_some_and(|(phase, _)| phase == Phase::Observed)));
                }
                break 'walk Then::Wait;
            }
            if menu.acted.elapsed() < reload_menu::KEY_PACE { break 'walk Then::Wait; }
            if detached { menu.end = menu.end.or(Some(End::Detached)); }
            let output = self.pane_buffers.get(pane.id()).and_then(|buffer| buffer.plain_text_since(record.output_from)).unwrap_or_default();
            let step = if menu.stage != Stage::Closing && (detached || menu.started.elapsed() > reload_menu::MENU_DEADLINE) { Move::Fail }
                else { reload_menu::next(seen.cli, menu.stage, &text, &output, menu.entered.elapsed(), menu.acted.elapsed()) };
            match step {
                Move::Wait => Then::Wait,
                Move::Press(keys, stage) => {
                    // The key that reloads Cassy, not the slash that opened the panel, is when it was sent.
                    match pane.deliver_panel_key(keys).await {
                        Ok(write) if stage == Stage::Working => record.sent = Some(Sent::Key(write)),
                        Ok(_) => {}
                        Err(error) => tracing::warn!(%error, "Reload Cassy panel key not delivered"),
                    }
                    menu.stage = stage; menu.entered = Instant::now(); menu.acted = Instant::now();
                    Then::Wait
                }
                Move::Again(keys) => {
                    if let Err(error) = pane.deliver_panel_key(keys).await { tracing::warn!(%error, "Reload Cassy panel key not delivered"); }
                    menu.acted = Instant::now();
                    Then::Wait
                }
                Move::Fail if menu.stage != Stage::Closing => {
                    menu.end = menu.end.or(Some(End::Restart));
                    if reload_menu::panel_visible(seen.cli, &text) {
                        if let Err(error) = pane.deliver_panel_key(reload_menu::ESC).await { tracing::warn!(%error, "Reload Cassy panel key not delivered"); }
                    }
                    menu.stage = Stage::Closing; menu.entered = Instant::now(); menu.acted = Instant::now();
                    Then::Wait
                }
                Move::Done | Move::Fail => match (menu.end, step == Move::Done) {
                    (None, true) => {
                        menu.stage = Stage::Verifying; menu.entered = Instant::now();
                        menu.acted = Instant::now().checked_sub(reload_menu::VERIFY_POLL).unwrap_or_else(Instant::now);
                        Then::Save
                    }
                    (Some(End::Detached), _) => { record.menu = None; Then::Save }
                    (Some(End::Restart), _) | (None, false) => Then::Queue,
                },
            }
        };
        match then {
            Then::Wait => {}
            Then::Save => if let Err(error) = self.persist_supervisor_commands() { tracing::warn!(%error, "command receipt update deferred"); },
            Then::Queue => self.queue_reload_restart(&owner),
        }
    }
    /// The poll loop's silence clock, plus no bytes it has not yet sampled.
    fn output_settled(&self, pane: &cas_mux::Pane) -> bool {
        self.last_pane_output_bytes.get(pane.id()) == Some(&pane.bytes_received())
            && self.pane_silent_since.get(pane.id()).is_some_and(|since| since.elapsed() >= COMMAND_SETTLE)
    }
    async fn wait_for_command_prompt(&mut self) -> anyhow::Result<()> {
        let cli = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?.harness();
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        let transcript = tokio::task::spawn_blocking(move || supervisor_transcript(&root, &session, &supervisor, cli)).await.ok().flatten();
        let progress = super::loop_watchdog::LoopProgress::new();
        loop {
            // This handler owns the daemon loop while it waits. Drain through
            // the normal exchange so fresh output resets silence, and retain
            // its buffering, client delivery and process-exit observations.
            self.exchange_terminal(&progress).await;
            let native_idle = if let Some(path) = transcript.clone() {
                tokio::task::spawn_blocking(move || native_turn_idle(&path, cli)).await.ok().flatten()
            } else { None };
            anyhow::ensure!(native_idle != Some(false), TurnOpen);
            let pane = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?;
            anyhow::ensure!(!pane.has_exited() && pane.ready_for_injection() && !pane.is_composer_dirty()
                && !self.app.mux.pane_inject_busy(pane.id()) && pane_prompt(pane, native_idle == Some(true)),
                "The supervisor is busy or its empty prompt is not confirmed. Wait until its turn ends.");
            let bytes = pane.bytes_received();
            if self.last_pane_output_bytes.insert(pane.id().to_owned(), bytes) != Some(bytes) || !self.pane_silent_since.contains_key(pane.id()) {
                self.pane_silent_since.insert(pane.id().to_owned(), Instant::now());
            }
            if native_idle == Some(true) || self.output_settled(pane) { return Ok(()); }
            let remaining = COMMAND_SETTLE.saturating_sub(self.pane_silent_since.get(pane.id()).map_or(Duration::ZERO, Instant::elapsed));
            tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        }
    }
    /// Hold an admitted command until the native turn ends; nothing is typed yet.
    fn queue_command(&mut self, owner: Owner, command: Command, reload_before: Vec<u32>, replaces: Option<&Owner>) -> anyhow::Result<DaemonMessage> {
        self.record_command(owner, command, reload_before, Phase::Queued,
            format!("{} is queued until the supervisor's current turn ends and its prompt is empty. Nothing has been typed yet.", slash(command)), replaces)
    }
    /// Reserve a receipt that types nothing now: queued work, or an outcome
    /// already known at admission. The queued command it `replaces` ends only once
    /// the reservation holds, and before the queue advances (cas-47995).
    pub fn record_command(&mut self, owner: Owner, command: Command, reload_before: Vec<u32>, phase: Phase, detail: String, replaces: Option<&Owner>) -> anyhow::Result<DaemonMessage> {
        let queued = phase == Phase::Queued;
        let receipt = Receipt { device_id: owner.0.clone(), client_ref: owner.1.clone(), command, phase, detail, output: String::new(), interactive: false,
            can_reload_now: queued && command == Command::ReloadCassy && self.app.mux.supervisor().is_some_and(|pane| supports_opencode_reconnect(self.app.cas_dir(), pane)) };
        let record = Record { receipt, started: Instant::now(), at: Utc::now(), before: String::new(), before_command: String::new(), write: None, hook: None, last_key: None, output_from: 0, reload_before, sent: None, birth: current_birth(), shell: None, model_pick: None, menu: None, reload_restart: false, turn_running: false };
        anyhow::ensure!(durable::write(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &record.saved()?, durable::Write::Reserve)?, "Command reference is already recorded; read its receipt before retrying.");
        if let Some(replaced) = replaces { self.cancel_held(replaced, &format!(" by {}", slash(command))); }
        self.supervisor_commands.records.insert(owner.clone(), record);
        if queued {
            self.supervisor_commands.readiness_polled = None;
            self.advance_queued_command();
        }
        Ok(DaemonMessage::SupervisorCommandReceipt { receipt: self.supervisor_commands.records[&owner].receipt.clone() })
    }
    /// Reload Cassy (cas-8c4f). A live MCP process already on the installed
    /// build needs nothing. Otherwise the reload waits for a quiet moment,
    /// never a running turn. Claude reconnects natively; Grok and agy restart
    /// Cassy from their own MCP panel; Codex 0.166 has no MCP reconnect
    /// (`/mcp [verbose | login <name>]`), so its supervisor restarts on the
    /// installed build while workers keep running, as does any other
    /// supervisor whose panel did not start a new Cassy process. The MCP front
    /// cannot do it: it refuses any swap whose tool schemas changed (front.rs
    /// `incompatibility`), which nearly every release does.
    async fn admit_reload(&mut self, owner: Owner, confirmed: bool) -> anyhow::Result<ReloadAdmission> {
        use cas_mux::SupervisorCli::Claude;
        let (cli, transport) = self.app.mux.supervisor().map(|pane| (pane.harness(), pane.transport_kind()))
            .ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?;
        anyhow::ensure!(!Command::restarts_on_reload(cli) || confirmed, "{} Confirm to continue.", Command::ReloadCassy.consequence(cli, transport).unwrap_or_else(|| "This restarts the supervisor.".into()));
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        let (servers, installed) = tokio::task::spawn_blocking(move || {
            if cli == Claude { verify_claude_reload_version(&root, &session, &supervisor)?; }
            Ok::<_, anyhow::Error>((registered_cassy_servers(&root, &session, &supervisor),
                crate::factory_binary_skew::installed_identity()))
        }).await??;
        let servers = servers.ok_or_else(|| anyhow::anyhow!("Reload Cassy was not sent: the supervisor's Cassy MCP registry could not be read."))?;
        // Only a lone live Cassy can be current. A disconnected supervisor (none) or a stale
        // duplicate is exactly what a reload recovers (cas-b8ab).
        if let ([server], Some((version, build))) = (servers.as_slice(), &installed)
            && server.is_installed_build(version, build.as_deref())
        {
            let badge = loaded_badge(server).unwrap_or_else(|| format!("cassy {version}"));
            return self.record_command(owner, Command::ReloadCassy, Vec::new(), Phase::Observed, format!("Already current: {badge}. Nothing was sent."), None)
                .map(ReloadAdmission::Answered);
        }
        let before = servers.iter().map(|server| server.pid).collect::<Vec<_>>();
        // An idle Claude prompt reconnects now; anything busy, and every Codex
        // restart, waits for the loop's native idle boundary instead of refusing.
        if cli == Claude && matches!(tokio::time::timeout(COMMAND_SETTLE_WAIT, self.wait_for_command_prompt()).await, Ok(Ok(()))) {
            return Ok(ReloadAdmission::TypeNow(before));
        }
        let now = confirmed && self.supervisor_commands.auto_reload.waiting.is_some()
            && self.app.mux.supervisor().is_some_and(|pane| supports_opencode_reconnect(self.app.cas_dir(), pane));
        let receipt = self.record_command(owner.clone(), Command::ReloadCassy, before, Phase::Queued,
            "Waiting for a quiet moment: Cassy reloads when the supervisor's turn ends. Nothing has been sent yet.".into(), None)?;
        if now && self.supervisor_commands.records[&owner].receipt.phase == Phase::Queued {
            self.submit_queued_command(owner.clone(), None, true);
            return Ok(ReloadAdmission::Answered(DaemonMessage::SupervisorCommandReceipt { receipt: self.supervisor_commands.records[&owner].receipt.clone() }));
        }
        Ok(ReloadAdmission::Answered(receipt))
    }
    /// Check a Model pick against the supervisor account's served list; an unreadable list types nothing.
    async fn checked_model_line(&self, pick: ModelPick) -> anyhow::Result<String> {
        let cli = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?.harness();
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        tokio::task::spawn_blocking(move || {
            let agent = registered_supervisor(&root, &session, &supervisor);
            let metadata = |key| agent.as_ref()?.metadata.get(key).map(String::as_str);
            let account = metadata("supervisor_account_dir").map(std::path::Path::new);
            let gateway = (metadata("supervisor_transport") == Some("gateway")).then_some(root.as_path());
            // The daemon and picker may have different cache ages. Check the current listing.
            let models = session_model_list(cli, account, gateway, Duration::ZERO).map_or_else(Vec::new, |list| list.models);
            model_line(cli, &pick, &models)
        }).await?.map_err(|reason| anyhow::anyhow!(reason))
    }
    pub async fn dispatch_supervisor_command(&mut self, request: Request, client_ref: String, attribution: MessageAttribution) -> anyhow::Result<DaemonMessage> {
        anyhow::ensure!(attribution.operator_verified, "Commands require an authenticated hub relay.");
        self.restore_supervisor_commands()?;
        let result = self.dispatch_supervisor_command_inner(request, client_ref, attribution).await;
        // The live receipt is in memory; a contended copy is rewritten on the
        // next persist and never turns an outcome into a failure (cas-8c4f).
        match self.persist_supervisor_commands() {
            Err(error) if super::delivery::lost_store_to_contention(&error) =>
                tracing::warn!(error = %format!("{error:#}"), "command receipt persist deferred by store contention"),
            persisted => persisted?,
        }
        result
    }
    async fn refresh_skill_turns(&mut self) {
        let Some(cli) = self.app.mux.supervisor().map(|pane| pane.harness()) else { return };
        let pending: Vec<_> = self.supervisor_commands.records.iter()
            .filter(|(_, record)| record.receipt.phase == Phase::Submitted)
            .filter_map(|(owner, record)| Some((owner.clone(), record.at, skill_name(record.receipt.command)?))).collect();
        for (owner, after, skill) in pending {
            let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
            let seen = tokio::task::spawn_blocking(move || finish_observation(&root, &session, &supervisor, cli, after, skill)).await.ok().flatten();
            let Some(record) = self.supervisor_commands.records.get_mut(&owner) else { continue };
            record.hook = None;
            record.turn_running = matches!(seen, Some((Phase::Submitted, _)));
            if let Some((phase, detail)) = seen { record.receipt.phase = phase; record.receipt.detail = detail; }
        }
    }
    async fn dispatch_supervisor_command_inner(&mut self, request: Request, client_ref: String, attribution: MessageAttribution) -> anyhow::Result<DaemonMessage> {
        let device = attribution.device_id.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| anyhow::anyhow!("missing command owner"))?;
        anyhow::ensure!(!client_ref.is_empty() && client_ref.len() <= 128 && client_ref.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "Invalid command reference.");
        let owner = (device.to_owned(), client_ref.clone());
        let run = match &request {
            Request::Run { command, confirmed } => Some((*command, *confirmed)),
            Request::Shell { .. } => Some((Command::Shell, false)),
            Request::Model { .. } => Some((Command::Model, false)),
            _ => None,
        };
        if let Some((command, confirmed)) = &run {
            self.refresh_skill_turns().await;
            // A chooser may have been closed in the native pane after Commander
            // stopped polling its observed receipt. Refresh it before admission.
            let live = self.app.mux.supervisor().filter(|pane| !pane.has_exited()).map(screen);
            for record in self.supervisor_commands.records.values_mut() {
                if record.receipt.interactive && live.as_deref().is_some_and(|text| !picker_open(record.receipt.command, &record.before_command, text)) {
                    record.receipt.phase = Phase::Observed;
                    record.receipt.interactive = false;
                    record.receipt.detail = "The native chooser is no longer open. No additional change was confirmed.".into();
                }
                if record.outcome_overdue() {
                    record.receipt.phase = Phase::Unconfirmed;
                    record.receipt.detail = if record.receipt.command == Command::ReloadCassy {
                        "Cassy reload timed out: no replacement live MCP process on the installed build was recorded. Check the supervisor pane, then Reload Cassy again."
                    } else { "The harness outcome was not observed. Check Raw output before sending another command." }.into();
                }
            }
            if let Some(record) = self.supervisor_commands.records.get(&owner) {
                anyhow::ensure!(record.receipt.command == *command, "Command reference already belongs to another command.");
                return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: record.receipt.clone() });
            }
            self.supervisor_commands.evict_expired();
            anyhow::ensure!(self.supervisor_commands.records.len() < RECEIPT_CAP, "Too many supervisor commands in the last 10 minutes. Try again shortly.");
            anyhow::ensure!(!command.needs_confirmation() || *confirmed, "This command needs confirmation.");
            // Exit takes the place of a queued command, which typed nothing and may never be
            // typable; the operator who wants out is not sent to Dismiss first (cas-47995).
            let replaceable = |r: &Record| *command == Command::Exit && r.receipt.phase == Phase::Queued && !r.receipt.interactive;
            let outlasted = |r: &Record| *command == Command::Exit && r.turn_running && r.started.elapsed() > COMMAND_OUTCOME_DEADLINE;
            if let Some(blocking) = self.supervisor_commands.records.values()
                .find(|r| (matches!(r.receipt.phase, Phase::Queued | Phase::Submitted) || r.receipt.interactive) && !replaceable(*r) && !outlasted(*r)) {
                let name = slash(blocking.receipt.command);
                if blocking.receipt.phase == Phase::Submitted {
                    anyhow::bail!("{name} has been submitted and is awaiting an outcome. Wait for it to finish; Dismiss cannot cancel a submitted command.");
                }
                anyhow::bail!("{name} is still pending. Use Dismiss command status on its card to cancel it. An open native chooser can also be closed with Close chooser.");
            }
            let replaced = self.supervisor_commands.records.iter().find(|(_, r)| replaceable(*r)).map(|(owner, _)| owner.clone());
            let shell_input = match &request { Request::Shell { input } => Some(input.clone()), _ => None };
            anyhow::ensure!((*command == Command::Shell) == shell_input.is_some(), "A ! command needs its text.");
            let pick = match &request { Request::Model { pick } => Some(pick.clone()), _ => None };
            anyhow::ensure!((*command == Command::Model) == pick.is_some(), "A model change needs a model or an effort.");
            let (harness, transport) = self.app.mux.supervisor().map(|pane| (pane.harness(), pane.transport_kind()))
                .ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?;
            let opencode_pick = pick.as_ref().filter(|_| harness == cas_mux::SupervisorCli::OpenCode)
                .map(opencode_model).transpose().map_err(|reason| anyhow::anyhow!(reason))?;
            if let Some(pick) = &pick
                && let Some(local) = cas_factory::spec_resolver::LocalConfig::load(self.app.cas_dir())?
            {
                local.check("supervisor", harness.backend().name(), pick.id.as_deref())
                    .map_err(anyhow::Error::msg)?;
            }
            let model_text = match pick.as_ref().filter(|_| opencode_pick.is_none()) {
                Some(pick) => Some(self.checked_model_line(pick.clone()).await?),
                None => None,
            };
            if let Some(reason) = command.unavailable(harness, transport) { anyhow::bail!(reason); }
            if matches!(*command, Command::Finish | Command::Standby) {
                anyhow::ensure!(self.app.mux.supervisor().is_some_and(|pane| !pane.has_exited()), "The supervisor has ended.");
                return self.queue_command(owner, *command, Vec::new(), None);
            }
            let reload_before = if *command == Command::ReloadCassy {
                match self.admit_reload(owner.clone(), *confirmed).await? {
                    ReloadAdmission::Answered(receipt) => return Ok(receipt),
                    ReloadAdmission::TypeNow(before) => before,
                }
            } else { Vec::new() };
            let queue = *command != Command::ReloadCassy && match tokio::time::timeout(COMMAND_SETTLE_WAIT, self.wait_for_command_prompt()).await
                .map_err(|_| anyhow::anyhow!("The supervisor is busy: its output did not settle within 3 seconds. Wait until its turn ends."))? {
                // A queued `!` line or model pick would sit in the store; the operator resends it instead.
                Err(error) if error.is::<TurnOpen>() && shell_input.is_none() && pick.is_none() => true,
                ready => { ready?; false }
            };
            // Only an admitted Exit whose own receipt is reserved replaces it; a refused one,
            // or one whose reservation fails, leaves it queued.
            if queue { return self.queue_command(owner, *command, Vec::new(), replaced.as_ref()); }
            let pane = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?;
            let text = match model_text {
                Some(line) => line,
                None if shell_input.is_some() || opencode_pick.is_some() => String::new(),
                None => command.mapping(pane.harness()).ok_or_else(|| anyhow::anyhow!("This harness does not support that command."))?.to_owned(),
            };
            let before = screen(pane);
            let output_from = self.pane_buffers.get(pane.id()).map_or(0, |buffer| buffer.position());
            let receipt = Receipt { device_id: device.to_owned(), client_ref: client_ref.clone(), command: *command, phase: Phase::Submitted,
                detail: "Command submitted; harness execution is not confirmed yet.".into(), output: String::new(), interactive: false, can_reload_now: false };
            let saved = serde_json::to_value(SavedRecord { receipt: receipt.clone(), at: Utc::now(), before: before.clone(), before_command: before.clone(), reload_before: reload_before.first().copied(), birth: current_birth(), panel: false })?;
            anyhow::ensure!(durable::write(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &saved, durable::Write::Reserve)?, "Command reference is already recorded; read its receipt before retrying.");
            let write = match (&opencode_pick, &shell_input) {
                (Some((model, variant)), _) => {
                    let root = self.app.cas_dir();
                    let agent = opencode_session(root, &self.session_name, self.app.supervisor_name()).ok_or_else(|| anyhow::anyhow!("The supervisor's OpenCode session is not registered yet."))?;
                    let expires_at = (Utc::now() + OPENCODE_REQUEST_TTL).timestamp_millis().max(0) as u64;
                    cas_mux::request_opencode_model(root, &agent, &cas_mux::OpenCodeModelRequest { id: format!("{device}/{client_ref}"), model: model.clone(), variant: variant.clone(), expires_at })?;
                    None
                }
                (None, Some(input)) => Some(pane.inject_shell_tracked(input.as_str())?),
                (None, None) => Some(pane.inject_command_tracked(&text)?),
            };
            let sent = write.clone().filter(|_| *command == Command::ReloadCassy).map(Sent::Key);
            if let Some(replaced) = &replaced { self.cancel_held(replaced, &format!(" by {}", slash(*command))); }
            self.supervisor_commands.records.insert(owner, Record { receipt: receipt.clone(), started: Instant::now(), at: Utc::now(), before_command: before.clone(), before, write, hook: None, last_key: None, output_from, reload_before, sent, birth: current_birth(), shell: shell_input, model_pick: pick, menu: None, reload_restart: false, turn_running: false });
            return Ok(DaemonMessage::SupervisorCommandReceipt { receipt });
        }
        anyhow::ensure!(self.supervisor_commands.records.contains_key(&owner), "The original command receipt is unavailable. Do not resend an uncertain command.");
        // Cancel before advancing queued Finish: Dismiss must never submit it,
        // even if the prompt became ready in the meantime. No PTY bytes here.
        if request == Request::Cancel {
            let record = &self.supervisor_commands.records[&owner];
            anyhow::ensure!(record.receipt.phase != Phase::Submitted, "This command has already been submitted. Wait for its outcome; Dismiss cannot cancel it.");
            if record.receipt.phase == Phase::Queued || record.receipt.interactive { self.cancel_held(&owner, ""); }
            return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: self.supervisor_commands.records[&owner].receipt.clone() });
        }
        if request == (Request::Step { key: Key::ReloadNow }) {
            let record = &self.supervisor_commands.records[&owner];
            anyhow::ensure!(record.receipt.command == Command::ReloadCassy, "This receipt is not a reload.");
            if record.receipt.phase == Phase::Queued {
                anyhow::ensure!(record.receipt.can_reload_now && self.app.mux.supervisor()
                    .is_some_and(|pane| !pane.has_exited() && supports_opencode_reconnect(self.app.cas_dir(), pane)),
                    "This supervisor cannot reconnect Cassy in place.");
                self.submit_queued_command(owner.clone(), None, true);
            }
            return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: self.supervisor_commands.records[&owner].receipt.clone() });
        }
        self.advance_queued_command();
        if self.supervisor_commands.records[&owner].receipt.command == Command::Model { self.settle_opencode_model(); }
        let record = self.supervisor_commands.records.get_mut(&owner).expect("command owner checked");
        if record.receipt.phase == Phase::Queued {
            anyhow::ensure!(matches!(request, Request::Status), "No native command chooser is open.");
            return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: record.receipt.clone() });
        }
        if !matches!(record.receipt.phase, Phase::Submitted | Phase::Unconfirmed) && !record.receipt.interactive {
            return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: record.receipt.clone() });
        }
        let pane = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor is unavailable; use the session-ended receipt."))?;
        if let Request::Step { key } = request {
            // A timeout is uncertain execution, not evidence that the picker closed.
            // Recovery only permits Close, and still checks the live view below.
            let recover = matches!(record.receipt.command, Command::Usage | Command::Rewind) && record.receipt.phase == Phase::Unconfirmed;
            anyhow::ensure!((record.receipt.interactive || recover) && matches!(record.receipt.command, Command::Usage | Command::Rewind), "No native command chooser is open.");
            // Close remains scoped to a screen that is not the idle prompt. A stale
            // browser cannot send a key after that picker disappeared.
            let current = screen(pane);
            if !picker_open(record.receipt.command, &record.before_command, &current) {
                record.receipt.phase = Phase::Observed;
                record.receipt.interactive = false;
                record.receipt.detail = "The native chooser is no longer open. No additional change was confirmed.".into();
                return Ok(DaemonMessage::SupervisorCommandReceipt { receipt: record.receipt.clone() });
            }
            pane.deliver_user_input(key.bytes().ok_or_else(|| anyhow::anyhow!("Not a chooser key"))?, cas_mux::UserInputKind::Key).await?;
            record.before = current;
            record.started = Instant::now();
            record.last_key = Some(key);
            record.receipt.phase = Phase::Submitted;
            record.receipt.interactive = false;
            record.receipt.detail = "Selection submitted; awaiting the harness's response.".into();
        }
        let mut observed_model_switch: Option<(Option<String>, Option<String>)> = None;
        if record.receipt.phase == Phase::Submitted || record.receipt.interactive
            // Finish may complete after the short confirmation deadline. A
            // caller-owned Status can still observe it without typing again.
            || record.receipt.phase == Phase::Unconfirmed && matches!(record.receipt.command, Command::Usage | Command::Rewind | Command::Finish | Command::Standby | Command::Shell) {
            let current = screen(pane);
            if pane.has_exited() && matches!(record.receipt.command, Command::Exit | Command::Finish) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = "Supervisor process ended. See the session-ended receipt.".into();
                record.receipt.interactive = false;
            } else if record.last_key == Some(Key::Cancel) && current != record.before && (idle_prompt(&current) || opencode_prompt(&current, false)) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = if record.receipt.command == Command::Usage && !record.receipt.output.is_empty() { "Grok usage read and recorded. The panel is closed." } else { "The native chooser closed." }.into();
                record.receipt.interactive = false;
            } else if record.receipt.interactive && !picker_open(record.receipt.command, &record.before_command, &current) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = "The native chooser is no longer open. No additional change was confirmed.".into();
                record.receipt.interactive = false;
            } else if let Some(Err(error)) = record.write.as_ref().and_then(cas_mux::PayloadWrite::result) {
                record.receipt.phase = Phase::Unconfirmed;
                record.receipt.detail = format!("Command write failed; execution is uncertain: {error}. Do not resend automatically.");
            } else if record.receipt.command == Command::Model {
                // The pane's own reply to the typed line: its confirmation or its error.
                let output = self.pane_buffers.get(pane.id()).and_then(|buffer| buffer.plain_text_since(record.output_from)).unwrap_or_default();
                // `apply_opencode_reading` settles OpenCode's.
                let outcome = if pane.harness() == cas_mux::SupervisorCli::OpenCode { None } else { model_outcome(pane.harness(), &record.before, &current, &output) };
                if let Some((phase, detail)) = outcome {
                    if phase == Phase::Observed {
                        let pick_selection = || {
                            record.model_pick.as_ref().map(|pick| {
                                (
                                    pick.id.clone(),
                                    pick.effort.map(|effort| effort.as_str().to_owned()),
                                )
                            })
                        };
                        let selection = if pane.harness() == cas_mux::SupervisorCli::Codex {
                            codex_model_selection(&current)
                                .map(|(model, effort)| (Some(model), effort))
                                .or_else(pick_selection)
                        } else {
                            pick_selection()
                        };
                        if let Some((model, effort)) = selection {
                            record_supervisor_model(
                                self.app.cas_dir(),
                                &self.session_name,
                                self.app.supervisor_name(),
                                model.as_deref(),
                                effort.as_deref(),
                            );
                            observed_model_switch = Some((model, effort));
                        }
                    }
                    record.receipt.phase = phase;
                    record.receipt.detail = detail;
                    record.receipt.output = super::work_events::redact(&current).chars().take(8 * 1024).collect();
                }
            } else if record.receipt.command == Command::Usage && record.last_key.is_none()
                && let Some(reading) = dirs::home_dir().and_then(|home| hooks().record_grok_usage(&home, &current, chrono::Local::now())) {
                // Grok prints plan usage nowhere else: the panel is read, then closed here.
                pane.deliver_user_input(b"\x1b", cas_mux::UserInputKind::Key).await?;
                record.before = current;
                record.started = Instant::now();
                record.last_key = Some(Key::Cancel);
                record.receipt.output = reading;
                record.receipt.detail = "Grok usage read and recorded; closing the panel.".into();
            } else if record.receipt.command == Command::Shell && pane.harness() != cas_mux::SupervisorCli::Claude && current != record.before && idle_prompt(&current)
                && let Some(output) = record.shell.as_ref().and_then(|input| shell_screen_output(pane.harness(), &current, input.as_str())) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = shell_detail(&output, false);
                record.receipt.output = super::work_events::redact(&output).chars().take(8 * 1024).collect();
            } else if let Some((detail, interactive)) = native_observation(record.receipt.command, &record.before, &current,
                &self.pane_buffers.get(pane.id()).and_then(|buffer| buffer.plain_text_since(record.output_from)).unwrap_or_default()) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = detail;
                record.receipt.interactive = interactive;
                record.receipt.output = super::work_events::redact(&current).chars().take(8 * 1024).collect();
            } else if record.hook.as_ref().is_some_and(|job| job.is_finished()) {
                let seen = record.hook.take().and_then(futures_util::FutureExt::now_or_never);
                record.turn_running = matches!(seen, Some(Ok(Some((Phase::Submitted, ..)))));
                if let Some(Ok(Some((phase, detail, output)))) = seen {
                    record.receipt.phase = phase;
                    record.receipt.detail = detail;
                    if !output.is_empty() { record.receipt.output = output; }
                    if record.receipt.command == Command::ReloadCassy && record.receipt.phase == Phase::Observed {
                        self.supervisor_commands.badge_polled = None;
                        crate::timings::reload_observed(&self.session_name, record.at.timestamp_millis());
                        crate::quality_ledger::intervention(self.app.cas_dir(), cas_store::InterventionKind::McpReconnect,
                            format!("commander_mcp|{}|{}", record.receipt.device_id, record.receipt.client_ref),
                            None, Some(&record.receipt.device_id), None);
                    }
                }
            } else if record.hook.is_none() && record.menu.is_none() && matches!(record.receipt.command, Command::Compact | Command::Clear | Command::Finish | Command::Standby | Command::ReloadCassy | Command::Shell)
                && (record.receipt.command != Command::Shell || matches!(pane.harness(), cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::OpenCode)) {
                let root = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone(); let supervisor = self.app.supervisor_name().to_owned();
                let command = record.receipt.command; let after = record.at;
                let (reload_before, sent) = (record.reload_before.clone(), record.reload_sent());
                let shell = record.shell.clone();
                let cli = pane.harness();
                record.hook = Some(tokio::task::spawn_blocking(move || {
                    if command == Command::ReloadCassy { return reload_observation(&root, &session, &supervisor, &reload_before, sent).map(|(phase, detail)| (phase, detail, String::new())); }
                    if command == Command::Shell {
                        let rows = transcript_rows(&root, &session, &supervisor, cli, after)?;
                        let opencode = cli == cas_mux::SupervisorCli::OpenCode;
                        let read = if opencode { opencode_shell_output } else { shell_output };
                        let output = read(&rows, after, shell?.as_str())?;
                        return Some((Phase::Observed, shell_detail(&output, !opencode), super::work_events::redact(&output).chars().take(8 * 1024).collect::<String>()));
                    }
                    if let Some(skill) = skill_name(command) {
                        return finish_observation(&root, &session, &supervisor, cli, after, skill).map(|(phase, detail)| (phase, detail, String::new()));
                    }
                    let detail = if command == Command::Compact && cli == cas_mux::SupervisorCli::OpenCode { opencode_compacted(&root, &session, &supervisor, after) }
                    else { hook_observation(&root, &session, &supervisor, command, after) };
                    detail.map(|detail| (Phase::Observed, detail, String::new()))
                }));
            }
            if record.outcome_overdue() {
                record.receipt.phase = Phase::Unconfirmed;
                record.receipt.detail = if record.receipt.command == Command::ReloadCassy {
                    "Cassy reload timed out: no replacement live MCP process on the installed build was recorded. Check the supervisor pane, then Reload Cassy again."
                } else { "The harness outcome was not observed. Check Raw output before sending another command." }.into();
            }
        }
        let receipt = record.receipt.clone();
        if let Some((model, effort)) = observed_model_switch {
            self.app.mux.set_supervisor_model(model.as_deref(), effort.as_deref());
        }
        Ok(DaemonMessage::SupervisorCommandReceipt { receipt })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
