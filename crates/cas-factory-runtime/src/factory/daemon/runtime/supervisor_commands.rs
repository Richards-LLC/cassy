//! Bounded, caller-owned supervisor controls. PTY submission never means execution.
use crate::factory::daemon::mcp_hooks::mcp;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use chrono::{DateTime, Utc};
pub use cas_delivery::factory_wire::supervisor_commands::{Birth, SavedRecord};
use crate::store::supervisor_commands as durable;
use crate::factory::{MessageAttribution, DaemonMessage};
use crate::factory::model_catalog::{ModelOption, model_list};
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
    records: HashMap<Owner, Record>,
    /// Native turn evidence is read off-loop; footer repaint is not a turn.
    readiness: Option<tokio::task::JoinHandle<Option<bool>>>,
    readiness_polled: Option<Instant>,
    /// A deliberate restart between the kill and the replacement pane.
    restart: Option<PendingRestart>,
    /// The status bar's loaded-build badge, read off-loop (cas-8c4f).
    badge: Option<tokio::task::JoinHandle<Option<String>>>,
    badge_polled: Option<Instant>,
    /// Reload Cassy without a click once an install leaves the supervisor behind (cas-cc14).
    auto_reload: AutoReload,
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
    scan: Option<tokio::task::JoinHandle<Option<String>>>,
    scanned: Option<Instant>,
    /// The installed build the supervisor's MCP lags behind, as of the last scan.
    lagging: Option<String>,
    idle: Option<tokio::task::JoinHandle<Option<bool>>>,
    idle_polled: Option<Instant>,
    /// A reconnect that lands on some other build is reported, never retried in a loop.
    attempted: Option<String>,
}
/// How often the status bar re-reads which build the supervisor's MCP loaded.
const BADGE_POLL: Duration = Duration::from_secs(15);
struct PendingRestart { killed_at: Instant, exited: bool }
/// Replace the pane this long after the kill even if no exit was reported: a
/// descendant holding the PTY open must not leave the factory without a supervisor.
const RESTART_EXIT_DEADLINE: Duration = Duration::from_secs(10);
/// Fallback PTY silence when native turn completion is unavailable. Codex hides its busy text
/// while it streams a reply, so an idle-looking screen alone is insufficient;
/// Codex's own turn markers are the busy signal, this is a second guard.
const COMMAND_SETTLE: Duration = Duration::from_secs(2);
/// A completed reply may still be inside the silence window when its operator
/// sends a command. Give it time to settle, without waiting on a running turn.
const COMMAND_SETTLE_WAIT: Duration = Duration::from_secs(3);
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
struct Record {
    receipt: Receipt,
    started: Instant,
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
    reload_before: Vec<u32>,
    /// What sent Reload Cassy, once it is sent ([`Record::reload_sent`]).
    sent: Option<Sent>,
    /// The daemon process that recorded this command.
    birth: Birth,
    /// A `!` line, kept in memory only to find its own output in the transcript.
    shell: Option<ShellInput>,
    /// Reload Cassy's walk through Grok's or agy's MCP panel.
    menu: Option<Menu>,
    /// The harness's own reload did not start a new Cassy: the supervisor restarts once its prompt is quiet.
    reload_restart: bool,
}

/// A send's moment on the monotonic and wall clocks, both read when it happened.
type Stamp = (Instant, std::time::SystemTime);

/// A typed reconnect's Enter or a panel's reload key, sent once it reaches the pane; or the old
/// supervisor's teardown before a restart.
enum Sent { Key(cas_mux::PayloadWrite), Restart(Stamp) }

impl Sent {
    fn mark(&self) -> Option<u64> {
        start_clock_at(match self { Self::Key(write) => write.submitted_at()?, Self::Restart(at) => *at })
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
    /// When Reload Cassy was sent, on the process-start clock. While its Enter or panel key is
    /// pending, after either failed, or before the old supervisor is torn down, nothing was sent
    /// and no Cassy proves the reload (cas-b8ab).
    fn reload_sent(&self) -> Option<u64> {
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
fn registered_cassy_servers(root: &std::path::Path, session: &str, supervisor: &str) -> Option<Vec<crate::factory_binary_skew::ServerVersion>> {
    // No PATH/version probe: the observation is the live process's binary epoch.
    let snapshot = crate::factory_binary_skew::snapshot_with_installed(root, "", Utc::now()).ok()?;
    let mut servers = snapshot.servers.into_iter().filter(|server| {
        server.role == cas_types::AgentRole::Supervisor && server.name == supervisor
            && server.session.as_deref() == Some(session)
            && server.version.as_deref().is_some_and(|version| !version.trim().is_empty() && version != "unknown")
            && cas_runtime::process_liveness::pid_alive(server.pid) && !cas_runtime::process_liveness::pid_is_zombie(server.pid)
    }).collect::<Vec<_>>();
    servers.sort_by_cached_key(|server| std::cmp::Reverse((crate::factory_binary_skew::process_started_at(server.pid), server.pid)));
    Some(servers)
}

/// The supervisor's one live Cassy MCP, if it has exactly one.
fn registered_cassy_server(root: &std::path::Path, session: &str, supervisor: &str) -> Option<crate::factory_binary_skew::ServerVersion> {
    let mut servers = registered_cassy_servers(root, session, supervisor)?;
    (servers.len() == 1).then(|| servers.remove(0))
}

/// `at` on the clock `read_pid_starttime` reads process starts from, so a start later than
/// this mark proves the process was born after `at`. Linux: boot-time clock ticks, never earlier
/// than `at`. macOS: the wall microseconds read at `at`, so a later clock change never moves it.
/// `None` where no comparable start is readable.
#[cfg(target_os = "linux")]
fn start_clock_at((at, _): Stamp) -> Option<u64> {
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
fn start_clock_at((_, wall): Stamp) -> Option<u64> {
    u64::try_from(wall.duration_since(std::time::UNIX_EPOCH).ok()?.as_micros()).ok()
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_clock_at(_: Stamp) -> Option<u64> { None }

/// The installed build a reconnect would bring the supervisor to, if its live Cassy MCP runs another.
fn lagging_build(root: &std::path::Path, session: &str, supervisor: &str, attempted: Option<&str>) -> Option<String> {
    let server = registered_cassy_server(root, session, supervisor)?;
    let (version, build) = crate::factory_binary_skew::installed_identity()?;
    let installed = format!("{version} ({})", build.as_deref().unwrap_or("build hash unavailable"));
    if attempted == Some(installed.as_str()) || server.is_installed_build(&version, build.as_deref()) { return None; }
    // `/mcp reconnect` needs a Claude Code that has it; an unverified one is left to Commander.
    verify_claude_reload_version(root, session, supervisor).ok()?;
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
fn reload_observation(root: &std::path::Path, session: &str, supervisor: &str, before: &[u32], sent: Option<u64>) -> Option<(Phase, String)> {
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
        let harness = self.app.mux.supervisor().map_or_else(|| self.app.harness_for(self.app.supervisor_name()), |pane| pane.harness());
        Command::entries(harness)
    }

    fn restore_supervisor_commands(&mut self) -> anyhow::Result<()> {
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
            let elapsed = (Utc::now() - saved.at).to_std().unwrap_or_default();
            let panel = saved.panel && saved.receipt.command == Command::ReloadCassy;
            let owner = (saved.receipt.device_id.clone(), saved.receipt.client_ref.clone());
            self.supervisor_commands.records.insert(owner, Record { receipt: saved.receipt,
                started: Instant::now().checked_sub(elapsed).unwrap_or_else(Instant::now), at: saved.at,
                before: saved.before, before_command: saved.before_command, reload_before: saved.reload_before.into_iter().collect(), sent: None, birth: saved.birth,
                write: None, hook: None, last_key: None, output_from: 0, shell: None, menu: panel.then(Menu::restored), reload_restart: false });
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
    pub(super) fn take_supervisor_restart_request(&mut self) {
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
                tracing::info!("delivery watchdog supervisor restart dropped: the supervisor is busy or holds a draft");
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
        if let Err(error) = self.app.mux.preflight_supervisor_restart(self.app.worker_names()) {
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
    pub(super) async fn advance_supervisor_restart(&mut self) {
        let Some(pending) = &self.supervisor_commands.restart else { return };
        if !pending.exited && pending.killed_at.elapsed() < RESTART_EXIT_DEADLINE { return; }
        if let Err(error) = self.restore_supervisor_commands() { tracing::warn!(%error, "command restore deferred before supervisor restart"); return; }
        self.supervisor_commands.restart = None;
        if self.shutdown.load(std::sync::atomic::Ordering::Relaxed) { return; }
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
                    if record.receipt.command == Command::ReloadCassy && record.receipt.phase == Phase::Submitted && record.menu.is_none() { record.sent = Some(Sent::Restart(torn_down)); continue; }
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

fn screen(pane: &cas_mux::Pane) -> String {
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
        Command::Rewind => names_rewind(screen) && !names_rewind(baseline),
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
        OpenCode => &['❯', '›', '>'],
    };
    prompt_shown(&screen(pane), native_idle, glyphs, |_, at| codex_live_placeholder(pane, at))
}

/// Whether the composer, the last line in the bottom 12 that starts with one of the harness's
/// prompt `glyphs`, is empty. A prompt line above it is history and cannot vouch for a recalled
/// draft (cas-47995). `codex(lines, at)` judges a Codex composer, `› ` and its text.
fn prompt_shown(text: &str, native_idle: bool, glyphs: &[char], codex: impl Fn(&[&str], usize) -> bool) -> bool {
    let lower = text.to_lowercase();
    // Grok leaves "Compacting conversation…" in its history; its completion line follows it.
    let compacting = lower.rfind("compacting conversation").is_some_and(|at| lower.rfind("compaction completed in").is_none_or(|done| done < at));
    let lines: Vec<&str> = text.lines().collect();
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
fn queued_hold(idle: Option<bool>, pane: &cas_mux::Pane, injecting: bool) -> Option<&'static str> {
    Some(match idle {
        Some(false) => "the supervisor's turn has not ended",
        None => "the supervisor's turn state cannot be read",
        Some(true) if pane.has_exited() => "the supervisor has ended",
        Some(true) if !pane.ready_for_injection() => "the supervisor is not ready for input",
        Some(true) if pane.is_composer_dirty() => "an unsent draft is in the supervisor's prompt",
        Some(true) if injecting => "a message is being typed into the supervisor",
        Some(true) if !pane_prompt(pane, true) => "the supervisor's empty prompt is not on screen",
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

fn record_supervisor_model(root: &std::path::Path, session: &str, supervisor: &str, model: &str, effort: Option<&str>) {
    let Some(agent) = crate::store::open_agent_store(root).ok().and_then(|store| store.list(None).ok())
        .and_then(|agents| agents.into_iter().filter(|agent| agent.role == cas_types::AgentRole::Supervisor
            && agent.name == supervisor && agent.factory_session.as_deref() == Some(session)).max_by_key(|agent| agent.registered_at)) else { return };
    crate::agent_model::record(root, &agent.id, Some(model), effort);
}

/// A recorded request alone is still only submission. Observe its own native
/// turn end; never interpret the model's prose as proof of a successful wrap-up.
fn finish_turn_handled(rows: &[serde_json::Value], cli: cas_mux::SupervisorCli, after: DateTime<Utc>, skill: &str) -> bool {
    let mut requested = false;
    for row in rows {
        if row["isSidechain"] == true || !row["timestamp"].as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|at| at >= after) { continue; }
        match cli {
            cas_mux::SupervisorCli::Claude => {
                if row["type"] == "user" && row["isMeta"] != true {
                    if let Some(text) = row.pointer("/message/content").and_then(|v| v.as_str()) {
                        requested = text.contains(&format!("<command-name>/{skill}</command-name>"));
                    }
                }
                if requested && row["type"] == "assistant" && row.pointer("/message/stop_reason").is_some_and(|v| v == "end_turn") { return true; }
            }
            cas_mux::SupervisorCli::Codex => {
                if row["type"] == "response_item" && row["payload"]["type"] == "message" && row["payload"]["role"] == "user" {
                    let text = row["payload"]["content"].as_array().map(|blocks| blocks.iter()
                        .filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                    requested = text.trim() == skill || text.trim().strip_prefix('$') == Some(skill);
                }
                if requested && row["type"] == "event_msg" && row["payload"]["type"] == "task_complete" { return true; }
            }
            _ => return false,
        }
    }
    false
}

fn registered_supervisor(cas_dir: &std::path::Path, session: &str, supervisor: &str) -> Option<cas_types::Agent> {
    let store = crate::store::open_agent_store(cas_dir).ok()?;
    store.list(None).ok()?.into_iter().filter(|agent|
        (agent.name == supervisor || agent.id == supervisor)
            && agent.role == cas_types::AgentRole::Supervisor
            && agent.factory_session.as_deref() == Some(session))
        .max_by_key(|agent| (agent.status == cas_types::AgentStatus::Active, agent.registered_at))
}

pub(super) fn supervisor_transcript(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli) -> Option<std::path::PathBuf> {
    let agent = registered_supervisor(cas_dir, session, supervisor)?;
    if cli == cas_mux::SupervisorCli::Codex {
        if let Some(native) = agent.cc_session_id.as_deref().filter(|id| !id.starts_with("codex-")) {
            let path = mcp().resolve_codex_mirror_transcript(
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
        return mcp().transcript_path_in_roots(
            &[std::path::Path::new(account).join("projects")],
            cas_dir.parent()?.to_str(), agent.cc_session_id.as_deref()?, cli,
        );
    }
    mcp().resolve_worker_transcript_path_for_account(
        cas_dir.parent()?.to_str(), agent.cc_session_id.as_deref()?, cli,
        agent.metadata.get("supervisor_account_dir").map(String::as_str))
}

/// Read the running session, not `claude --version`: an install can replace
/// that executable while an older supervisor is still alive.
fn verify_claude_reload_version(root: &std::path::Path, session: &str, supervisor: &str) -> anyhow::Result<()> {
    const MINIMUM: [u64; 3] = [2, 1, 311];
    let observed = supervisor_transcript(root, session, supervisor, cas_mux::SupervisorCli::Claude)
        .and_then(|path| mcp().read_jsonl_tail(&path, 256 * 1024))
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
        let (start, tail) = mcp().read_jsonl_tail(path, window)?;
        // A last line without its newline is still being written.
        let marker = tail.split_inclusive('\n').filter(|line| line.ends_with('\n')).rev()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|row| {
                if mcp().codex_turn_end_kind(&row).is_some() { return Some(false) }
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

        let agent = registered_supervisor(root, session, supervisor)?;
        let id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
        let projection = mcp().observe_opencode(
            root, id, Utc::now().timestamp_millis().max(0) as u64, true,
        )?;
        return match projection.verdict {
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle) => {
                Some(!mcp().opencode_active_tool(&projection))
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
    let turns = mcp().latest_turn_observations(path, cli);
    if turns.completion.is_some() { Some(true) }
    else if turns.wake.is_some() { Some(false) }
    else { None }
}

/// The newest rows of the supervisor's own transcript.
fn transcript_rows(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli) -> Option<Vec<serde_json::Value>> {
    use std::io::{Read, Seek, SeekFrom};
    let path = supervisor_transcript(cas_dir, session, supervisor, cli)?;
    let mut file = std::fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(512 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new(); file.take(512 * 1024).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).lines().skip(usize::from(start > 0))
        .filter_map(|line| serde_json::from_str(line).ok()).collect())
}

fn finish_observation(cas_dir: &std::path::Path, session: &str, supervisor: &str, cli: cas_mux::SupervisorCli, after: DateTime<Utc>, skill: &str) -> Option<String> {
    let rows = transcript_rows(cas_dir, session, supervisor, cli)?;
    finish_turn_handled(&rows, cli, after, skill).then(|| format!("The harness completed the {skill} request. Review its reply for the wrap-up result; this does not imply the session exited."))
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
    pub(super) fn refresh_supervisor_cassy_badge(&mut self) {
        if let Some(job) = self.supervisor_commands.badge.take_if(|job| job.is_finished()) {
            if let Some(Ok(badge)) = futures_util::FutureExt::now_or_never(job) { self.app.supervisor_cassy_badge = badge; }
        }
        if self.supervisor_commands.badge.is_some() || self.supervisor_commands.badge_polled.is_some_and(|at| at.elapsed() < BADGE_POLL) { return; }
        self.supervisor_commands.badge_polled = Some(Instant::now());
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        self.supervisor_commands.badge = Some(tokio::task::spawn_blocking(move ||
            registered_cassy_server(&root, &session, &supervisor).as_ref().and_then(loaded_badge)));
    }
    /// Reconnect a Claude supervisor still on an older Cassy MCP at its next quiet
    /// moment (cas-cc14): the same idle gates as a queued command, no receipt, and it
    /// yields to any operator command or restart in flight.
    pub(super) fn advance_auto_reload(&mut self) {
        let claude = self.app.mux.supervisor()
            .is_some_and(|pane| !pane.has_exited() && pane.harness() == cas_mux::SupervisorCli::Claude);
        let auto = &mut self.supervisor_commands.auto_reload;
        if !claude { auto.lagging = None; return; }
        if let Some(job) = auto.scan.take_if(|job| job.is_finished()) {
            auto.lagging = futures_util::FutureExt::now_or_never(job).and_then(Result::ok).flatten();
        }
        if auto.scan.is_none() && auto.scanned.is_none_or(|at| at.elapsed() >= AUTO_RELOAD_SCAN) {
            auto.scanned = Some(Instant::now());
            let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
            let attempted = auto.attempted.clone();
            auto.scan = Some(tokio::task::spawn_blocking(move || lagging_build(&root, &session, &supervisor, attempted.as_deref())));
        }
        let Some(installed) = auto.lagging.clone().filter(|installed| auto.attempted.as_ref() != Some(installed)) else { return };
        // Unrestored receipts may hold a queued command; a restart or an operator command in flight owns the prompt.
        // The idle sample is dropped with the block: the turn may reopen before it lifts, and a stale idle=true would type into it.
        if !self.supervisor_commands.restored || self.supervisor_commands.restart.is_some() || self.supervisor_commands.records.values()
            .any(|record| matches!(record.receipt.phase, Phase::Queued | Phase::Submitted) || record.receipt.interactive) { auto.idle = None; return; }
        if auto.idle.as_ref().is_none_or(|job| !job.is_finished()) {
            if auto.idle.is_none() && auto.idle_polled.is_none_or(|at| at.elapsed() >= COMMAND_READINESS_POLL) {
                auto.idle_polled = Some(Instant::now());
                let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
                auto.idle = Some(tokio::task::spawn_blocking(move || command_turn_idle(&root, &session, &supervisor, cas_mux::SupervisorCli::Claude)));
            }
            return;
        }
        let idle = auto.idle.take().and_then(|job| futures_util::FutureExt::now_or_never(job)).and_then(Result::ok).flatten();
        let Some(pane) = self.app.mux.supervisor() else { return };
        let Some(text) = Command::ReloadCassy.mapping(pane.harness()) else { return };
        // Unlike a queued command, no operator is waiting: a busy marker on the screen vetoes the reconnect.
        if idle != Some(true) || pane.has_exited() || !pane.ready_for_injection()
            || pane.is_composer_dirty() || self.app.mux.pane_inject_busy(pane.id()) || !pane_prompt(pane, false) { return; }
        match pane.inject_prompt_tracked(text) {
            Ok(_) => {
                tracing::info!(%installed, "installed build is newer than the supervisor's Cassy MCP; reconnecting it at the turn boundary");
                auto.attempted = Some(installed);
                auto.lagging = None;
            }
            Err(error) => tracing::warn!(%error, "automatic Reload Cassy could not be typed; retrying at the next quiet moment"),
        }
    }
    /// Keep an authenticated queued command until the current native turn ends.
    /// This runs independently of browser polling and never waits on the daemon loop.
    pub(super) fn advance_queued_command(&mut self) {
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
        let Some(pane) = self.app.mux.supervisor() else { return };
        let command = self.supervisor_commands.records[&owner].receipt.command;
        let rerun = self.supervisor_commands.records[&owner].reload_restart;
        let reload = command == Command::ReloadCassy;
        let restart = reload && (pane.harness() == cas_mux::SupervisorCli::Codex || rerun);
        let walks = reload && !restart && matches!(pane.harness(), cas_mux::SupervisorCli::Grok | cas_mux::SupervisorCli::Agy);
        let text = command.mapping(pane.harness());
        if text.is_none() && !restart { return; }
        if let Some(hold) = queued_hold(idle, pane, self.app.mux.pane_inject_busy(pane.id())) {
            let record = self.supervisor_commands.records.get_mut(&owner).expect("queued command remains owned");
            // A queued restart keeps its own account: its reload was typed before. Codex reloads
            // by restarting, so a queued reload is named, not given a slash command it never types.
            let name = if reload { "Reload Cassy".to_owned() } else { slash(command) };
            if !rerun { record.receipt.detail = format!("{name} is queued: {hold}. Nothing has been typed yet."); }
            return;
        }
        if walks && let Err(error) = self.app.mux.preflight_supervisor_restart(self.app.worker_names()) {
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
        if restart {
            self.restart_to_reload(&owner, if rerun { "The harness's own reload did not start a new Cassy process. Restarting the supervisor on the installed build; workers keep running." }
                else { "Restarting the Codex supervisor on the installed build; workers keep running." });
            return;
        }
        let Some(text) = text else { return };
        let write = pane.inject_prompt_tracked(text);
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
    pub(super) async fn advance_reload_menu(&mut self) {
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
    fn record_command(&mut self, owner: Owner, command: Command, reload_before: Vec<u32>, phase: Phase, detail: String, replaces: Option<&Owner>) -> anyhow::Result<DaemonMessage> {
        let queued = phase == Phase::Queued;
        let receipt = Receipt { device_id: owner.0.clone(), client_ref: owner.1.clone(), command, phase, detail, output: String::new(), interactive: false };
        let record = Record { receipt, started: Instant::now(), at: Utc::now(), before: String::new(), before_command: String::new(), write: None, hook: None, last_key: None, output_from: 0, reload_before, sent: None, birth: current_birth(), shell: None, menu: None, reload_restart: false };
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
        let cli = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?.harness();
        anyhow::ensure!(cli == Claude || confirmed, "{} Confirm to continue.", Command::ReloadCassy.consequence(cli).unwrap_or_else(|| "This restarts the supervisor.".into()));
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
        self.record_command(owner, Command::ReloadCassy, before, Phase::Queued,
            "Waiting for a quiet moment: Cassy reloads when the supervisor's turn ends. Nothing has been sent yet.".into(), None)
            .map(ReloadAdmission::Answered)
    }
    /// Check a Model pick against the supervisor account's served list; an unreadable list types nothing.
    async fn checked_model_line(&self, pick: ModelPick) -> anyhow::Result<String> {
        let cli = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?.harness();
        let (root, session, supervisor) = (self.app.cas_dir().to_path_buf(), self.session_name.clone(), self.app.supervisor_name().to_owned());
        tokio::task::spawn_blocking(move || {
            let account = registered_supervisor(&root, &session, &supervisor)
                .and_then(|agent| agent.metadata.get("supervisor_account_dir").map(std::path::PathBuf::from));
            let models = model_list(cli, account.as_deref()).map_or_else(Vec::new, |list| list.models);
            model_line(cli, &pick, &models)
        }).await?.map_err(|reason| anyhow::anyhow!(reason))
    }
    pub(super) async fn dispatch_supervisor_command(&mut self, request: Request, client_ref: String, attribution: MessageAttribution) -> anyhow::Result<DaemonMessage> {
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
            // A chooser may have been closed in the native pane after Commander
            // stopped polling its observed receipt. Refresh it before admission.
            let live = self.app.mux.supervisor().filter(|pane| !pane.has_exited()).map(screen);
            for record in self.supervisor_commands.records.values_mut() {
                if record.receipt.interactive && live.as_deref().is_some_and(|text| !picker_open(record.receipt.command, &record.before_command, text)) {
                    record.receipt.phase = Phase::Observed;
                    record.receipt.interactive = false;
                    record.receipt.detail = "The native chooser is no longer open. No additional change was confirmed.".into();
                }
                if record.receipt.phase == Phase::Submitted && record.started.elapsed() > COMMAND_OUTCOME_DEADLINE {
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
            if let Some(blocking) = self.supervisor_commands.records.values()
                .find(|r| (matches!(r.receipt.phase, Phase::Queued | Phase::Submitted) || r.receipt.interactive) && !replaceable(*r)) {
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
            let model_text = match pick {
                Some(pick) => Some(self.checked_model_line(pick).await?),
                None => None,
            };
            let harness = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?.harness();
            if let Some(reason) = command.unavailable(harness) { anyhow::bail!(reason); }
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
                Err(error) if error.is::<TurnOpen>() && shell_input.is_none() && model_text.is_none() => true,
                ready => { ready?; false }
            };
            // Only an admitted Exit whose own receipt is reserved replaces it; a refused one,
            // or one whose reservation fails, leaves it queued.
            if queue { return self.queue_command(owner, *command, Vec::new(), replaced.as_ref()); }
            let pane = self.app.mux.supervisor().ok_or_else(|| anyhow::anyhow!("The supervisor has not started."))?;
            let text = match (&shell_input, model_text) {
                (Some(input), _) => format!("!{}", input.as_str()),
                (None, Some(line)) => line,
                (None, None) => command.mapping(pane.harness()).ok_or_else(|| anyhow::anyhow!("This harness does not support that command."))?.to_owned(),
            };
            let before = screen(pane);
            let output_from = self.pane_buffers.get(pane.id()).map_or(0, |buffer| buffer.position());
            let receipt = Receipt { device_id: device.to_owned(), client_ref: client_ref.clone(), command: *command, phase: Phase::Submitted,
                detail: "Command submitted; harness execution is not confirmed yet.".into(), output: String::new(), interactive: false };
            let saved = serde_json::to_value(SavedRecord { receipt: receipt.clone(), at: Utc::now(), before: before.clone(), before_command: before.clone(), reload_before: reload_before.first().copied(), birth: current_birth(), panel: false })?;
            anyhow::ensure!(durable::write(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &saved, durable::Write::Reserve)?, "Command reference is already recorded; read its receipt before retrying.");
            let write = pane.inject_prompt_tracked(&text)?;
            let sent = (*command == Command::ReloadCassy).then(|| Sent::Key(write.clone()));
            if let Some(replaced) = &replaced { self.cancel_held(replaced, &format!(" by {}", slash(*command))); }
            self.supervisor_commands.records.insert(owner, Record { receipt: receipt.clone(), started: Instant::now(), at: Utc::now(), before_command: before.clone(), before, write: Some(write), hook: None, last_key: None, output_from, reload_before, sent, birth: current_birth(), shell: shell_input, menu: None, reload_restart: false });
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
        self.advance_queued_command();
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
            pane.deliver_user_input(key.bytes(), cas_mux::UserInputKind::Key).await?;
            record.before = current;
            record.started = Instant::now();
            record.last_key = Some(key);
            record.receipt.phase = Phase::Submitted;
            record.receipt.interactive = false;
            record.receipt.detail = "Selection submitted; awaiting the harness's response.".into();
        }
        if record.receipt.phase == Phase::Submitted || record.receipt.interactive
            // Finish may complete after the short confirmation deadline. A
            // caller-owned Status can still observe it without typing again.
            || record.receipt.phase == Phase::Unconfirmed && matches!(record.receipt.command, Command::Usage | Command::Rewind | Command::Finish | Command::Standby | Command::Shell) {
            let current = screen(pane);
            if pane.has_exited() && matches!(record.receipt.command, Command::Exit | Command::Finish) {
                record.receipt.phase = Phase::Observed;
                record.receipt.detail = "Supervisor process ended. See the session-ended receipt.".into();
                record.receipt.interactive = false;
            } else if record.last_key == Some(Key::Cancel) && current != record.before && idle_prompt(&current) {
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
                if let Some((phase, detail)) = model_outcome(pane.harness(), &record.before, &current, &output) {
                    if phase == Phase::Observed && pane.harness() == cas_mux::SupervisorCli::Codex
                        && let Some((model, effort)) = codex_model_selection(&current)
                    {
                        record_supervisor_model(self.app.cas_dir(), &self.session_name, self.app.supervisor_name(), &model, effort.as_deref());
                    }
                    record.receipt.phase = phase;
                    record.receipt.detail = detail;
                    record.receipt.output = super::work_events::redact(&current).chars().take(8 * 1024).collect();
                }
            } else if record.receipt.command == Command::Usage && record.last_key.is_none()
                && let Some(reading) = dirs::home_dir().and_then(|home| hooks().record_grok_usage(&home, &current, chrono::Local::now())) {
                // Grok prints plan usage nowhere else: the panel is read, then closed here.
                pane.deliver_user_input(Key::Cancel.bytes(), cas_mux::UserInputKind::Key).await?;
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
                if let Some(Ok(Some((phase, detail, output)))) = record.hook.take().map(|job| futures_util::FutureExt::now_or_never(job)).flatten() {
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
                && (record.receipt.command != Command::Shell || pane.harness() == cas_mux::SupervisorCli::Claude) {
                let root = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone(); let supervisor = self.app.supervisor_name().to_owned();
                let command = record.receipt.command; let after = record.at;
                let (reload_before, sent) = (record.reload_before.clone(), record.reload_sent());
                let shell = record.shell.clone();
                let cli = pane.harness();
                record.hook = Some(tokio::task::spawn_blocking(move || {
                    if command == Command::ReloadCassy { return reload_observation(&root, &session, &supervisor, &reload_before, sent).map(|(phase, detail)| (phase, detail, String::new())); }
                    if command == Command::Shell {
                        let rows = transcript_rows(&root, &session, &supervisor, cli)?;
                        let output = shell_output(&rows, after, shell?.as_str())?;
                        return Some((Phase::Observed, shell_detail(&output, true), super::work_events::redact(&output).chars().take(8 * 1024).collect::<String>()));
                    }
                    let detail = if command == Command::Finish { finish_observation(&root, &session, &supervisor, cli, after, "finish") }
                    else if command == Command::Standby { finish_observation(&root, &session, &supervisor, cli, after, "standby") }
                    else { hook_observation(&root, &session, &supervisor, command, after) };
                    detail.map(|detail| (Phase::Observed, detail, String::new()))
                }));
            }
            if record.receipt.phase == Phase::Submitted && record.started.elapsed() > COMMAND_OUTCOME_DEADLINE {
                record.receipt.phase = Phase::Unconfirmed;
                record.receipt.detail = if record.receipt.command == Command::ReloadCassy {
                    "Cassy reload timed out: no replacement live MCP process on the installed build was recorded. Check the supervisor pane, then Reload Cassy again."
                } else { "The harness outcome was not observed. Check Raw output before sending another command." }.into();
            }
        }
        Ok(DaemonMessage::SupervisorCommandReceipt { receipt: record.receipt.clone() })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::super::lifecycle::lifecycle_test_hooks;
    use super::super::supervisor_single_turn_tests::known_build_hash;
    use super::*;

    // app-test #[test]
    pub fn opencode_supervisor_idle_boundary_uses_its_projected_session() {
        use cas_mux::{OpenCodeLiveness, OpenCodeSessionState, SupervisorCli};

        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let mut agent = cas_types::Agent::new_with_role(
            "opencode-lead".into(), "lead".into(), cas_types::AgentRole::Supervisor,
        );
        agent.factory_session = Some("factory-a".into());
        crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
        let idle = |session| command_turn_idle(&root, session, "lead", SupervisorCli::OpenCode);
        assert_eq!(idle("factory-a"), None);

        let path = cas_mux::opencode_session_state_path(&root, &agent.id);
        let mut state = OpenCodeSessionState::new(&agent.id, dir.path().to_string_lossy());
        state.opencode_session_id = Some("ses_lead".into());
        for (liveness, expected) in [(OpenCodeLiveness::Busy, false), (OpenCodeLiveness::Idle, true)] {
            state.liveness = liveness;
            state.last_event_at = Utc::now().timestamp_millis() as u64;
            cas_mux::persist_opencode_session_state(&path, &state).unwrap();
            assert_eq!(idle("factory-a"), Some(expected));
        }
        assert_eq!(idle("factory-b"), None);
    }

    // app-test #[test]
    pub fn a_grok_turn_end_from_before_the_newest_turn_start_does_not_make_it_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (updates, events) = (dir.path().join("updates.jsonl"), dir.path().join("events.jsonl"));
        let row = |kind: &str, time: &str| format!("{{\"type\":\"{kind}\",\"timestamp\":\"2026-12-10T{time}:00Z\"}}\n");
        std::fs::write(&updates, row("turn_started", "13:00") + &row("turn_started", "13:02")).unwrap();
        std::fs::write(&events, row("turn_ended", "13:01")).unwrap();
        assert_eq!(native_turn_idle(&updates, cas_mux::SupervisorCli::Grok), Some(false));
        std::fs::write(&events, row("turn_ended", "13:01") + &row("turn_ended", "13:03")).unwrap();
        assert_eq!(native_turn_idle(&updates, cas_mux::SupervisorCli::Grok), Some(true));
    }

    /// Claude Code's rewind menu as its docs list the options: an open native picker with no prompt.
    fn rewind_picker() -> &'static str {
        "\x1bc\x1b[8;1HRewind\r\n\r\n  Restore code and conversation\r\n  Restore conversation\r\n  Restore code\r\n  Summarize from here\r\n  Never mind"
    }
    struct Child(std::process::Child);
    impl Drop for Child { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
    fn process() -> Child { Child(crate::bounded_process::Command::new("/bin/sleep").arg("120").spawn().unwrap()) }
    /// A child that exited and is not reaped until dropped: it keeps its PID and start time.
    fn zombie() -> Child {
        let child = Child(crate::bounded_process::Command::new("/bin/true").spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cas_runtime::process_liveness::pid_is_zombie(child.0.id()) {
            assert!(Instant::now() < deadline, "the child exits unreaped");
            std::thread::sleep(Duration::from_millis(1));
        }
        child
    }
    /// Register `pid` as the supervisor's live Cassy MCP, running `version`.
    fn record(daemon: &FactoryDaemon, pid: u32, version: Option<&str>) {
        use cas_store::HistoryStore;
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.pid = Some(pid);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, pid);
        store.update(&agent).unwrap();
        let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), known_build_hash());
        epoch.pid = Some(pid.into()); epoch.version = version.map(str::to_owned);
        cas_store::SqliteHistoryStore::open(daemon.app.cas_dir()).unwrap().record_epoch(&epoch).unwrap();
    }
    /// The daemon's poll loop samples PTY silence; these fixtures do not run it.
    fn quiet_for(daemon: &mut FactoryDaemon, name: &str, quiet: Duration) {
        let bytes = daemon.app.mux.pane_bytes_received(name).unwrap();
        daemon.last_pane_output_bytes.insert(name.into(), bytes);
        daemon.pane_silent_since.insert(name.into(), Instant::now() - quiet);
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        fn restart(mut daemon: FactoryDaemon) -> FactoryDaemon {
            let root = daemon.app.cas_dir().to_path_buf();
            let name = daemon.app.supervisor_name().to_owned();
            let pane = daemon.app.mux.remove_pane(&name);
            drop(daemon);
            for socket in ["test.sock", "gui.sock"] { std::fs::remove_file(root.join(socket)).unwrap(); }
            let mut daemon = super::super::provisioning_tests::daemon(&root);
            if let Some(pane) = pane { daemon.app.mux.add_pane(pane); }
            daemon
        }
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("command-restart".into()); store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let transcript = projects.join("command-restart.jsonl");
        let open = serde_json::json!({"type":"user","timestamp":Utc::now(),"message":{"role":"user","content":"work"}});
        std::fs::write(&transcript, format!("{open}\n")).unwrap();
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let run = Request::Run { command: Command::Compact, confirmed: false };
        let queued = daemon.dispatch_supervisor_command(run.clone(), "restart-queue".into(), owner.clone()).await.unwrap();
        assert!(matches!(queued, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        // A same-named earlier birth (reused PID, different start) left a queued
        // row, and a malformed row exists. Neither may be typed or block restore.
        let earlier = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"earlier-birth","command":"compact","phase":"queued","detail":"","output":"","interactive":false},
            "at":Utc::now(),"before":"","before_command":"","reload_before":null,"birth":{"daemon_pid":std::process::id(),"daemon_pid_starttime":0}});
        let malformed = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"malformed"}});
        for row in [earlier, malformed] {
            assert!(durable::write(daemon.app.cas_dir(), &daemon.session_name, &name, &row, durable::Write::Reserve).unwrap());
        }
        daemon = restart(daemon);
        let restored = daemon.dispatch_supervisor_command(Request::Status, "restart-queue".into(), owner.clone()).await.unwrap();
        assert!(matches!(restored, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        let earlier = daemon.dispatch_supervisor_command(Request::Status, "earlier-birth".into(), owner.clone()).await.unwrap();
        assert!(matches!(earlier, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
        // Stored terminal, so retention can collect it.
        assert!(durable::load(daemon.app.cas_dir(), &daemon.session_name, &name).unwrap().iter()
            .any(|row| row["receipt"]["client_ref"] == "earlier-birth" && row["receipt"]["phase"] == "refused"));
        let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
        assert!(daemon.dispatch_supervisor_command(Request::Status, "restart-queue".into(), foreign).await.is_err());
        daemon.dispatch_supervisor_command(run.clone(), "restart-queue".into(), owner.clone()).await.unwrap();
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        let end = serde_json::json!({"type":"assistant","timestamp":Utc::now(),"message":{"role":"assistant","stop_reason":"end_turn"}});
        std::fs::write(&transcript, format!("{open}\n{end}\n")).unwrap();
        assert_eq!(command_turn_idle(daemon.app.cas_dir(), &daemon.session_name, &name, cas_mux::SupervisorCli::Claude), Some(true));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                // Recovery and delivery must work without browser polling.
                daemon.advance_queued_command();
                if std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let input = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&input).matches("/compact").count(), 1);
        daemon = restart(daemon);
        let replay = daemon.dispatch_supervisor_command(run, "restart-queue".into(), owner.clone()).await.unwrap();
        assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯ draft".as_bytes()).unwrap();
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "never-sent".into(), owner.clone()).await.unwrap();
        // A long-running turn must not expire its fresh terminal refusal.
        let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "never-sent".into())).unwrap();
        record.at -= chrono::Duration::minutes(11);
        record.started -= Duration::from_secs(11 * 60);
        daemon.app.mux.get_mut(&name).unwrap().mark_exited(Some(0));
        let abandoned = daemon.dispatch_supervisor_command(Request::Status, "never-sent".into(), owner.clone()).await.unwrap();
        assert!(matches!(abandoned, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
        drop(daemon.app.mux.remove_pane(&name));
        daemon = restart(daemon);
        let abandoned = daemon.dispatch_supervisor_command(Request::Status, "never-sent".into(), owner).await.unwrap();
        assert!(matches!(abandoned, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
        // PTY teardown may write newline/EOT; neither is a command replay.
        let input = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&input).matches("/compact").count(), 1);
        assert!(!input.windows(b"/finish".len()).any(|bytes| bytes == b"/finish"));
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn reload_cassy_requires_a_replacement_live_registry_pid_and_version() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        use cas_store::HistoryStore;
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::reload_cassy_requires_a_replacement_live_registry_pid_and_version") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        // cas-8c4f: proof is the installed build, so the fixture names one.
        *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
        // The fixture servers record this test binary's own build hash.
        *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
        let command: Command = serde_json::from_str("\"mcp\"").unwrap();
        let owner = MessageAttribution { device_id: Some("reload-owner".into()), operator_verified: true, ..Default::default() };
        for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok, cas_mux::SupervisorCli::OpenCode] {
            let (root, mut daemon) = fixture_for(cli).await;
            let name = daemon.app.supervisor_name().to_owned();
            // Each harness's own empty prompt: Codex draws `›`.
            let prompt = if cli == cas_mux::SupervisorCli::Codex { "\x1bc\x1b[20;1H›" } else { "\x1bc\x1b[20;1H❯" };
            daemon.app.mux.get_mut(&name).unwrap().feed(prompt.as_bytes()).unwrap();
            quiet_for(&mut daemon, &name, COMMAND_SETTLE);
            let run = Request::Run { command, confirmed: false };
            if cli != cas_mux::SupervisorCli::Claude {
                // Codex, Grok and agy may restart their supervisor, so they are confirmed first; others are unsupported.
                let error = daemon.dispatch_supervisor_command(run, "reload".into(), owner.clone()).await.unwrap_err();
                assert!(daemon.supervisor_commands.records.is_empty(), "nothing is admitted: {error}");
                assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
                if cli == cas_mux::SupervisorCli::Codex {
                    // Confirmed, it waits for the rollout's turn end, then restarts
                    // the pane instead of typing anything into it.
                    let old = process();
                    record(&daemon, old.0.id(), Some("9.99.1"));
                    let sid = "019f84af-3121-7950-ba14-b01db2dad6c8";
                    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
                    let mut agent = store.get("single-sup").unwrap();
                    agent.cc_session_id = Some(sid.into());
                    agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
                    store.update(&agent).unwrap();
                    std::fs::create_dir_all(root.path().join("sessions")).unwrap();
                    let rollout = root.path().join(format!("sessions/rollout-{sid}.jsonl"));
                    let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
                    let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}});
                    std::fs::write(&rollout, format!("{meta}\n{}\n", turn("task_started"))).unwrap();
                    let confirmed = Request::Run { command, confirmed: true };
                    let receipt = daemon.dispatch_supervisor_command(confirmed, "reload-codex".into(), owner.clone()).await.unwrap();
                    assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
                    assert!(daemon.supervisor_commands.restart.is_none(), "an open Codex turn is never restarted");
                    std::fs::write(&rollout, format!("{meta}\n{}\n{}\n", turn("task_started"), turn("task_complete"))).unwrap();
                    let receipt = tokio::time::timeout(Duration::from_secs(5), async {
                        loop {
                            let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload-codex".into(), owner.clone()).await.unwrap()
                                else { panic!("status returns a receipt") };
                            if receipt.phase != Phase::Queued { break receipt; }
                            tokio::task::yield_now().await;
                        }
                    }).await.expect("the queued Codex reload acts at the turn end");
                    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "a Codex reload types nothing");
                    match receipt.phase {
                        Phase::Submitted => assert!(daemon.supervisor_commands.restart.is_some(), "{}", receipt.detail),
                        Phase::Refused => assert!(daemon.supervisor_commands.restart.is_none() && !daemon.app.mux.supervisor().unwrap().has_exited(), "a refused restart keeps the pane: {}", receipt.detail),
                        phase => panic!("unexpected Codex reload phase {phase:?}: {}", receipt.detail),
                    }
                }
                continue;
            }
            let old = process();
            record(&daemon, old.0.id(), Some("9.99.1"));
            let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
            let mut agent = store.get("single-sup").unwrap();
            agent.cc_session_id = Some("reload-version".into());
            store.update(&agent).unwrap();
            let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
            std::fs::create_dir_all(&projects).unwrap();
            let transcript = projects.join("reload-version.jsonl");
            for version in [None, Some("2.1.310")] {
                std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"user","sessionId":"reload-version","version":version}))).unwrap();
                let error = daemon.dispatch_supervisor_command(run.clone(), "reload-unverified".into(), owner.clone()).await.unwrap_err();

                assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
            }
            for version in ["2.1.311", "2.1.316"] {
                std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"user","sessionId":"reload-version","version":version}))).unwrap();
                verify_claude_reload_version(daemon.app.cas_dir(), &daemon.session_name, &name)
                    .unwrap_or_else(|error| panic!("live-proved Claude {version} must permit reload: {error}"));
            }
            // cas-4e11: /mcp sent while the native turn is open (a Stop hook
            // re-opened it) queues, then is typed once when that turn ends.
            let at = Utc::now();
            let row = |kind: &str, message: serde_json::Value, ms: i64| serde_json::json!({"type":kind,"sessionId":"reload-version","version":"2.1.316","timestamp":at + chrono::Duration::milliseconds(ms),"message":message});
            let open = row("user", serde_json::json!({"role":"user","content":"Stop hook feedback"}), 0);
            std::fs::write(&transcript, format!("{open}\n")).unwrap();
            let receipt = daemon.dispatch_supervisor_command(run.clone(), "reload".into(), owner.clone()).await.unwrap();
            assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
            daemon.dispatch_supervisor_command(run, "reload".into(), owner.clone()).await.unwrap();
            assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "an open turn receives no command");
            std::fs::write(&transcript, format!("{open}\n{}\n", row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"}), 1))).unwrap();
            let key = ("reload-owner".to_owned(), "reload".to_owned());
            tokio::time::timeout(Duration::from_secs(5), async {
                while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") || daemon.supervisor_commands.records[&key].reload_sent().is_none() {
                    daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
                    tokio::task::yield_now().await;
                }
            }).await.expect("the queued /mcp is delivered at the turn boundary");
            let writes = std::fs::read(root.path().join("input")).unwrap();
            assert_eq!(String::from_utf8_lossy(&writes).matches("/mcp reconnect cas").count(), 1, "one native command, even on replay");
            daemon.app.mux.get_mut(&name).unwrap().feed("\x1bcSuccessfully reconnected to cas\r\n❯".as_bytes()).unwrap();
            // cas-7894: a brief holder of the shared connection, on a pass whose
            // budget is spent, must not turn this poll into a failure.
            let shared = cas_store::shared_db::shared_connection(&daemon.app.cas_dir().join("cas.db")).unwrap();
            let (held_tx, held) = std::sync::mpsc::channel();
            let holder = std::thread::spawn(move || {
                let _guard = shared.lock().unwrap();
                held_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(40));
            });
            held.recv().unwrap();
            let echo = {
                let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
                daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
            };
            holder.join().unwrap();
            assert!(matches!(echo, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
            // Same PID and then an unversioned replacement both fail to prove reload.
            let sent = daemon.supervisor_commands.records[&key].reload_sent();
            assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_none());
            let replacement = process();
            record(&daemon, replacement.0.id(), None);
            assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_none());
            // A replacement that is not the installed build fails, with a next step.
            let stale = process();
            record(&daemon, stale.0.id(), Some("9.99.0"));
            assert!(matches!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent), Some((Phase::Unconfirmed, _))));
            record(&daemon, replacement.0.id(), None);
            // GH #2183: the replacement records its startup epoch while
            // another factory process holds the write lock. Daemon startup
            // logs a failed epoch write and serves on (daemon.rs:1096), so
            // the outcome is judged by what status and Reload Cassy see.
            let db = daemon.app.cas_dir().join("cas.db");
            let (held, release) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                let other = rusqlite::Connection::open(db).unwrap();
                other.execute_batch("BEGIN IMMEDIATE").unwrap();
                other.execute("INSERT INTO history_epochs (epoch_kind, started_at, pid, recorded_at)
                    VALUES ('daemon_start', '2026-11-19T20:47:00Z', 7, '2026-11-19T20:47:00Z')", []).unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                other.execute_batch("COMMIT").unwrap();
            });
            release.recv().unwrap();
            let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), known_build_hash());
            epoch.pid = Some(replacement.0.id().into()); epoch.version = Some("9.99.2".into());
            let _ = cas_store::SqliteHistoryStore::open(daemon.app.cas_dir()).unwrap().record_epoch(&epoch);
            writer.join().unwrap();
            let status = crate::factory_binary_skew::snapshot_with_installed(daemon.app.cas_dir(), "9.99.2", Utc::now()).unwrap();
            let shown = status.servers.iter().filter(|server| server.name == name).map(|server| (server.pid, server.version.clone(), server.session.clone())).collect::<Vec<_>>();
            let reload = registered_cassy_server(daemon.app.cas_dir(), &daemon.session_name, &name).map(|server| (server.pid, server.version, server.session));
            assert_eq!(shown, [(replacement.0.id(), Some("9.99.2".to_owned()), Some(daemon.session_name.clone()))], "status names the replacement");
            assert_eq!(reload.as_ref(), shown.first(), "Reload Cassy selects the server status shows");
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let response = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
                    if let DaemonMessage::SupervisorCommandReceipt { receipt } = response {
                        if receipt.phase == Phase::Observed { break; }
                    }
                    tokio::task::yield_now().await;
                }
            }).await.expect("registry replacement must complete the original receipt");
            let replay = Request::Run { command, confirmed: false };
            let timeout_owner = ("reload-owner".into(), "reload".into());
            // Exercise an expired submitted receipt without issuing a second
            // native command while the original paced input is still draining.
            let record = daemon.supervisor_commands.records.get_mut(&timeout_owner).unwrap();
            record.receipt.phase = Phase::Submitted;
            record.started -= Duration::from_secs(91);
            let run_timeout = daemon.dispatch_supervisor_command(replay, "reload".into(), owner.clone()).await.unwrap();
            let DaemonMessage::SupervisorCommandReceipt { receipt: run_timeout } = run_timeout else { panic!("owned reload receipt") };
            assert_eq!(run_timeout.phase, Phase::Unconfirmed);

            daemon.supervisor_commands.records.get_mut(&timeout_owner).unwrap().receipt.phase = Phase::Submitted;
            let status_timeout = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
            assert!(matches!(status_timeout, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed && receipt.detail == run_timeout.detail));
            // On the installed build already: the badge says so and nothing is typed.
            let typed = std::fs::read(root.path().join("input")).unwrap();
            let current = daemon.dispatch_supervisor_command(Request::Run { command, confirmed: false }, "reload-current".into(), owner.clone()).await.unwrap();
            assert!(matches!(current, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
            assert_eq!(std::fs::read(root.path().join("input")).unwrap(), typed);
            // The status bar keeps the loaded build until the next reload.
            daemon.refresh_supervisor_cassy_badge();
            tokio::time::timeout(Duration::from_secs(5), async {
                while daemon.app.supervisor_cassy_badge.is_none() { tokio::task::yield_now().await; daemon.refresh_supervisor_cassy_badge(); }
            }).await.expect("status bar badge");
            assert!(daemon.app.supervisor_cassy_badge.as_deref().is_some_and(|badge| badge.contains("9.99.2")));
            // cas-724e: a rebuild installed at the same version is not current.
            *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = Some("another-build".into());
            let rebuilt = daemon.dispatch_supervisor_command(Request::Run { command, confirmed: false }, "reload-rebuild".into(), owner.clone()).await.unwrap();
            assert!(matches!(rebuilt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase != Phase::Observed));
            assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_some_and(|(phase, _)| phase == Phase::Unconfirmed),
                "the same-version replacement on the old build does not prove the reload");
        }
    }
    /// cas-b8ab: a supervisor whose Cassy MCP disconnected (no live row) or left a stale
    /// duplicate (two live rows on the installed build) is reloaded, never refused or called
    /// current, and only a Cassy born after the reload was sent (Claude: its Enter written) proves it.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab") { return; }
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        // A Codex reload restarts the supervisor; a stand-in codex takes the relaunch.
        let bin = tempfile::tempdir().unwrap();
        for (tool, script) in [("codex", "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.0.0-test'; exit 0; fi\nif [ \"$1\" = login ]; then exit 0; fi\nexec /bin/sleep 300\n"),
            ("codex-code-mode-host", "#!/bin/sh\nexit 0\n")] {
            std::fs::write(bin.path().join(tool), script).unwrap();
            std::fs::set_permissions(bin.path().join(tool), <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755)).unwrap();
        }
        env.set("PATH", std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap());
        *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
        *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
        // The harness is the parent of every Cassy it starts, so each recorded child is live for it.
        fn adopt(daemon: &FactoryDaemon) {
            let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
            let mut agent = store.get("single-sup").unwrap();
            agent.pid = Some(std::process::id());
            cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
            store.update(&agent).unwrap();
        }
        async fn observed(daemon: &mut FactoryDaemon, owner: &MessageAttribution) {
            let mut last = String::new();
            let done = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
                        else { panic!("status returns a receipt") };
                    if receipt.phase == Phase::Observed { break; }
                    last = format!("{:?}: {}", receipt.phase, receipt.detail);
                    tokio::task::yield_now().await;
                }
            }).await;
            assert!(done.is_ok(), "the replacement completes the receipt; last {last}");
        }
        let owner = MessageAttribution { device_id: Some("reload-owner".into()), operator_verified: true, ..Default::default() };
        let key = ("reload-owner".to_owned(), "reload".to_owned());
        let run = Request::Run { command: Command::ReloadCassy, confirmed: true };
        for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
            for duplicated in [false, true] {
                let (root, mut daemon) = fixture_for(cli).await;
                let (cas, session, name) = (daemon.app.cas_dir().to_path_buf(), daemon.session_name.clone(), daemon.app.supervisor_name().to_owned());
                let prompt = if cli == cas_mux::SupervisorCli::Codex { "\x1bc\x1b[20;1H›" } else { "\x1bc\x1b[20;1H❯" };
                daemon.app.mux.get_mut(&name).unwrap().feed(prompt.as_bytes()).unwrap();
                quiet_for(&mut daemon, &name, COMMAND_SETTLE);
                let first = daemon.app.mux.pane_process_group_id(&name);
                if cli == cas_mux::SupervisorCli::Codex {
                    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch { name: name.clone(), cwd: root.path().into(), cas_root: Some(cas.clone()),
                        cli, worker_cli: cli, model: None, effort: None, teams: None });
                }
                let stale = process();
                // A later clock tick, so `current` is the newest by start time.
                std::thread::sleep(Duration::from_millis(20));
                let current = process();
                let dead = zombie();
                record(&daemon, dead.0.id(), Some("9.99.2"));
                adopt(&daemon);
                if duplicated {
                    record(&daemon, stale.0.id(), Some("9.99.2"));
                    record(&daemon, current.0.id(), Some("9.99.2"));
                    adopt(&daemon);
                }
                assert_eq!(registered_cassy_servers(&cas, &session, &name).unwrap().iter().map(|server| server.pid).collect::<Vec<_>>(),
                    if duplicated { vec![current.0.id(), stale.0.id()] } else { Vec::new() }, "only live rows, newest first");
                assert!(registered_cassy_server(&cas, &session, &name).is_none(), "the pre-fix admission found no single live Cassy");
                // Claude at an idle prompt reconnects at once, as in the incident. Otherwise the
                // reload waits for the open turn to end; Codex then restarts.
                let queued = cli == cas_mux::SupervisorCli::Codex || duplicated;
                let store = crate::store::open_agent_store(&cas).unwrap();
                let mut agent = store.get("single-sup").unwrap();
                let (transcript, open, ended) = if cli == cas_mux::SupervisorCli::Claude {
                    agent.cc_session_id = Some("reload-recover".into());
                    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
                    std::fs::create_dir_all(&projects).unwrap();
                    let row = |kind: &str, message: serde_json::Value| serde_json::json!({"type":kind,"sessionId":"reload-recover","version":"2.1.316","timestamp":Utc::now(),"message":message}).to_string();
                    (projects.join("reload-recover.jsonl"), row("user", serde_json::json!({"role":"user","content":"work"})),
                        row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"})))
                } else {
                    let sid = "019f84af-3121-7950-ba14-b01db2dad6c8";
                    agent.cc_session_id = Some(sid.into());
                    agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
                    std::fs::create_dir_all(root.path().join("sessions")).unwrap();
                    let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
                    let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}}).to_string();
                    (root.path().join(format!("sessions/rollout-{sid}.jsonl")), format!("{meta}\n{}", turn("task_started")), turn("task_complete"))
                };
                store.update(&agent).unwrap();
                std::fs::write(&transcript, if queued { format!("{open}\n") } else { format!("{open}\n{ended}\n") }).unwrap();
                // A Cassy born before the reload is sent, which the admission never saw, is the racer.
                let mut racer = process();
                let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(run.clone(), "reload".into(), owner.clone()).await.unwrap()
                    else { panic!("reload returns a receipt") };
                assert_eq!(receipt.phase, if queued { Phase::Queued } else { Phase::Submitted }, "{cli:?} duplicated={duplicated}: {}", receipt.detail);
                if queued {
                    // The turn ends. The readiness read that lets the reload go completes, then the
                    // racer is born, then the next pass consumes that read and sends the reload.
                    std::fs::write(&transcript, format!("{open}\n{ended}\n")).unwrap();
                    if let Some(job) = daemon.supervisor_commands.readiness.take() { job.abort(); }
                    daemon.supervisor_commands.readiness_polled = None;
                    daemon.advance_queued_command();
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while !daemon.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
                    }).await.expect("the readiness read completes");
                    racer = process();
                    daemon.advance_queued_command();
                    let receipt = &daemon.supervisor_commands.records[&key].receipt;
                    assert_eq!(receipt.phase, Phase::Submitted, "the ended turn sends the reload: {}", receipt.detail);
                }
                record(&daemon, racer.0.id(), Some("9.99.2"));
                if duplicated { adopt(&daemon); }
                let before = if duplicated { vec![current.0.id(), stale.0.id()] } else { Vec::new() };
                assert_eq!(daemon.supervisor_commands.records[&key].reload_before, before);
                let _typed = if cli == cas_mux::SupervisorCli::Claude {
                    // The reconnect is typed; its Enter waits out the pane's settle delay on this
                    // thread's runtime. A Cassy born a clock tick later, before that Enter, is no replacement.
                    std::thread::sleep(Duration::from_millis(20));
                    let typed = process();
                    record(&daemon, typed.0.id(), Some("9.99.2"));
                    if duplicated { adopt(&daemon); }
                    assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a pending Enter has sent nothing");
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") || daemon.supervisor_commands.records[&key].reload_sent().is_none() {
                            tokio::task::yield_now().await;
                        }
                    }).await.expect("the reconnect is typed and submitted");
                    assert_eq!(String::from_utf8(std::fs::read(root.path().join("input")).unwrap()).unwrap().matches("/mcp reconnect cas").count(), 1);
                    Some(typed)
                } else {
                    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "a Codex reload types nothing");
                    // The reload is a restart. A Cassy born before the old supervisor is torn down is no replacement.
                    let torn = process();
                    record(&daemon, torn.0.id(), Some("9.99.2"));
                    if duplicated { adopt(&daemon); }
                    assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a pending restart has sent nothing");
                    tokio::time::timeout(Duration::from_secs(15), async {
                        while daemon.supervisor_commands.restart.is_some() {
                            let (_, events) = daemon.app.mux.poll_batch();
                            for event in events { daemon.handle_mux_event(event).await; }
                            daemon.advance_supervisor_restart().await;
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }).await.expect("the supervisor restarts");
                    assert!(daemon.app.mux.pane_process_group_id(&name).is_some_and(|pid| Some(pid) != first), "a new supervisor replaced the old one");
                    Some(torn)
                };
                // Neither racer nor a pre-reload duplicate, on the installed build and live, is the replacement.
                let sent = daemon.supervisor_commands.records[&key].reload_sent();
                assert!(sent.is_some(), "the reload marks when it was sent");
                assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "a Cassy born before the reload was sent never proves it");
                let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
                    else { panic!("status returns a receipt") };
                assert_eq!(receipt.phase, Phase::Submitted, "no replacement yet: {}", receipt.detail);
                if duplicated {
                    // The newest pre-reload Cassy exits: an older one is no replacement either.
                    drop(current);
                    assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "an older pre-reload duplicate never proves the reload");
                }
                // A later clock tick than the mark: the genuine replacement is born after the reload was sent.
                std::thread::sleep(Duration::from_millis(20));
                let exited = zombie();
                record(&daemon, exited.0.id(), Some("9.99.2"));
                adopt(&daemon);
                assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "a Cassy that exited after the send never proves the reload");
                let replacement = process();
                record(&daemon, replacement.0.id(), Some("9.99.2"));
                if duplicated { adopt(&daemon); }
                let previous = before.first().map_or("no live Cassy before".to_owned(), |pid| format!("previous PID {pid}"));
                assert!(reload_observation(&cas, &session, &name, &before, sent)
                    .is_some_and(|(phase, detail)| phase == Phase::Observed && detail.contains(&format!("PID {}, {previous}", replacement.0.id()))));
                // Negative control: sent after the replacement was born, it no longer proves the reload.
                assert!(reload_observation(&cas, &session, &name, &before, start_clock_at((Instant::now(), std::time::SystemTime::now()))).is_none());
                observed(&mut daemon, &owner).await;
                if cli == cas_mux::SupervisorCli::Claude && !duplicated {
                    // Now the lone live Cassy runs the installed build, so a second reload sends nothing.
                    let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(run.clone(), "reload-again".into(), owner.clone()).await.unwrap()
                        else { panic!("reload returns a receipt") };
                    assert!(receipt.phase == Phase::Observed && receipt.detail.starts_with("Already current"), "{}", receipt.detail);
                }
            }
        }
        // Grok reloads from its MCP panel. Its reload key sends the reload once it reaches the pane, so
        // a Cassy born while that key waits behind a stalled pane is no replacement.
        let (_root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Grok).await;
        let (cas, session, name) = (daemon.app.cas_dir().to_path_buf(), daemon.session_name.clone(), daemon.app.supervisor_name().to_owned());
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[3;1H  MCP Servers\r\n\r\n  › cas [ready]\r\n  Tab tabs | r refresh | x remove\x1b[20;1H│ ❯ │".as_bytes()).unwrap();
        daemon.restore_supervisor_commands().unwrap();
        daemon.record_command(key.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
        let mut menu = Menu::new(daemon.app.mux.get(&name).unwrap());
        menu.acted -= reload_menu::KEY_PACE;
        daemon.supervisor_commands.records.get_mut(&key).unwrap().menu = Some(menu);
        let child = libc::pid_t::try_from(daemon.app.mux.pane_process_group_id(&name).unwrap()).unwrap();
        // SAFETY: stops this fixture's own pane process; it resumes below.
        assert_eq!(unsafe { libc::kill(child, libc::SIGSTOP) }, 0);
        daemon.app.mux.get(&name).unwrap().write(&vec![b' '; 192 * 1024]).await.unwrap();
        daemon.advance_reload_menu().await;
        assert_eq!(daemon.supervisor_commands.records[&key].menu.as_ref().map(|menu| menu.stage), Some(Stage::Working), "the reload key is sent");
        let pressed = process();
        record(&daemon, pressed.0.id(), Some("9.99.2"));
        assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a queued key has sent nothing");
        // SAFETY: resumes the process stopped above.
        assert_eq!(unsafe { libc::kill(child, libc::SIGCONT) }, 0);
        tokio::time::timeout(Duration::from_secs(10), async {
            while daemon.supervisor_commands.records[&key].reload_sent().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the reload key reaches the pane");
        let sent = daemon.supervisor_commands.records[&key].reload_sent();
        assert!(reload_observation(&cas, &session, &name, &[], sent).is_none(), "a Cassy born before the key landed never proves it");
        std::thread::sleep(Duration::from_millis(20));
        let replacement = process();
        record(&daemon, replacement.0.id(), Some("9.99.2"));
        let menu = daemon.supervisor_commands.records.get_mut(&key).unwrap().menu.as_mut().unwrap();
        menu.stage = Stage::Verifying;
        menu.acted -= reload_menu::VERIFY_POLL;
        tokio::time::timeout(Duration::from_secs(10), async {
            while daemon.supervisor_commands.records[&key].menu.is_some() {
                daemon.advance_reload_menu().await;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the walk sees the replacement");
        observed(&mut daemon, &owner).await;
    }
    /// Grok prints plan usage only in its `/usage` panel: Commander types it, reads the panel,
    /// records the snapshot, and closes the panel itself.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Grok).await;
        let name = daemon.app.supervisor_name().to_owned();
        let idle = "\x1bc\x1b[20;1H│ ❯ │";
        daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        let sent = daemon.dispatch_supervisor_command(Request::Run { command: Command::Usage, confirmed: false }, "grok-usage".into(), owner.clone()).await.unwrap();
        assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.app.mux.pane_inject_busy(&name) || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/usage").count(), 1);
        let panel = "\x1bc\x1b[3;1H  Weekly limit (X Premium+)\r\n\r\n  ░░░░░░░░  12%\r\n  Resets: December 17, 08:25\r\n\r\n  Credits: $100.00\x1b[20;1H│ ❯ │";
        daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
        let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "grok-usage".into(), owner.clone()).await.unwrap()
            else { panic!("status returns a receipt") };
        assert!(receipt.phase == Phase::Submitted && receipt.output.contains("12% used"), "{receipt:?}");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\x1b") { tokio::task::yield_now().await; }
        }).await.expect("the panel is closed with Escape");
        let home = dirs::home_dir().unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(home.join(".grok/.cas-grok-usage.json")).unwrap()).unwrap();
        assert_eq!(stored["windows"][0]["used_percent"].as_f64(), Some(12.0));
        assert!(lifecycle_test_hooks().grok_usage(&home).observed_at.is_some(), "the reader finds what the daemon wrote");
        daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
        let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "grok-usage".into(), owner).await.unwrap()
            else { panic!("status returns a receipt") };
        assert!(receipt.phase == Phase::Observed && !receipt.interactive, "{receipt:?}");
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Agy).await;
        let name = daemon.app.supervisor_name().to_owned();
        let owner: Owner = ("device-a".into(), "reload".into());
        let panel = "\x1bc\x1b[3;1HMCP Servers\r\n\r\n>  ✓ cas\r\n\r\nKeyboard: ↑/↓ Navigate  enter Actions  esc Exit\x1b[20;1H│ ❯ │";
        let idle = "\x1bc\x1b[20;1H│ ❯ │";
        let held = |daemon: &FactoryDaemon| daemon.app.mux.get(&name).unwrap().is_composer_dirty();
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[3;1H● The agy panel lists:\r\nMCP Servers\r\n  cas, violet\x1b[20;1H│ ❯ │".as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(!held(&daemon), "the heading as transcript text is not a panel (cas-1837)");
        daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(held(&daemon), "a panel no record knows of, as after a daemon reexec");
        daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(!held(&daemon), "the panel is gone");
        daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
        daemon.record_command(owner.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
        let menu = Menu::new(daemon.app.mux.get(&name).unwrap());
        daemon.supervisor_commands.records.get_mut(&owner).unwrap().menu = Some(menu);
        daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x1b[B", cas_mux::UserInputKind::KeyStream).await.unwrap();
        for _ in 0..2 {
            daemon.advance_reload_menu().await;
            let record = &daemon.supervisor_commands.records[&owner];
            assert!(record.receipt.phase == Phase::Cancelled && record.menu.is_none(), "{:?}", record.receipt);
            assert!(held(&daemon), "the walk lost the pane and its panel is still up");
        }
        daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(!held(&daemon), "the panel is gone");

        // cas-1837, as on prowl: the panel redraws away mid-restart, the walk is cancelled, and the
        // panel is back with nobody walking it. Nothing closed it, so it held every message for 53 minutes.
        let incident: Owner = ("device-a".into(), "reload-2".into());
        daemon.record_command(incident.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
        let mut menu = Menu::new(daemon.app.mux.get(&name).unwrap());
        (menu.stage, menu.opened) = (Stage::Working, true);
        daemon.supervisor_commands.records.get_mut(&incident).unwrap().menu = Some(menu);
        daemon.advance_reload_menu().await;
        assert!(daemon.supervisor_commands.records[&incident].receipt.detail.contains("MCP panel was closed"), "{:?}", daemon.supervisor_commands.records[&incident].receipt);
        daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
        let input = || std::fs::read(root.path().join("input")).unwrap();
        let backdate = |daemon: &mut FactoryDaemon| daemon.supervisor_commands.stray_panel.as_mut().unwrap().1 = Instant::now().checked_sub(reload_menu::STRAY_GRACE).unwrap();
        daemon.advance_reload_menu().await;
        assert!(held(&daemon), "a stray panel still holds the pane through its grace");
        backdate(&mut daemon);
        daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x1b[B", cas_mux::UserInputKind::KeyStream).await.unwrap();
        daemon.advance_reload_menu().await;
        assert!(held(&daemon) && !input().ends_with(b"\x1b"), "an operator who just typed in the panel keeps it");
        backdate(&mut daemon);
        daemon.advance_reload_menu().await;
        tokio::time::timeout(Duration::from_secs(5), async { while !input().ends_with(b"\x1b") { tokio::task::yield_now().await; } }).await
            .expect("a panel nobody touched for the grace is closed with Escape");
        assert!(input().ends_with(b"\x1b[B\x1b"), "one Escape, and none while the operator was in the panel");
        daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(!held(&daemon), "the closed panel releases the pane");

        // cas-1837: at 46 columns the recorded actions panel's key footer wraps before `esc Cancel`;
        // it is still the live panel.
        let actions = include_str!("fixtures/native-models/agy-085218-mcp-actions2.txt");
        let rows = &actions[actions.find("MCP Servers").unwrap()..actions.find("esc Cancel").unwrap() + "esc Cancel".len()];
        let pane = daemon.app.mux.get_mut(&name).unwrap();
        pane.resize(24, 46).unwrap();
        pane.feed(format!("\x1bc{}", rows.replace('\n', "\r\n")).as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(held(&daemon), "a wrapped key footer is still the panel's");
    }
    /// cas-cc14: an install leaves a supervisor that is always mid-turn on its old Cassy MCP, and
    /// the front cannot swap it (the tool schemas changed). The daemon reconnects it once per
    /// installed build, at the turn boundary and never into an open turn.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
        *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Claude).await;
        let name = daemon.app.supervisor_name().to_owned();
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let old = process();
        record(&daemon, old.0.id(), Some("9.99.1"));
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("auto-reload".into());
        store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let transcript = projects.join("auto-reload.jsonl");
        let at = Utc::now();
        let row = |kind: &str, message: serde_json::Value, ms: i64| serde_json::json!({"type":kind,"sessionId":"auto-reload","version":"2.1.316","timestamp":at + chrono::Duration::milliseconds(ms),"message":message});
        let open = row("user", serde_json::json!({"role":"user","content":"keep working"}), 0);
        std::fs::write(&transcript, format!("{open}\n")).unwrap();
        let typed = || std::fs::read(root.path().join("input")).unwrap();
        // The daemon loop's order: restore receipts, then look at the build.
        async fn pass(daemon: &mut FactoryDaemon) {
            daemon.advance_queued_command();
            daemon.advance_auto_reload();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.supervisor_commands.auto_reload.lagging.is_none() { pass(&mut daemon).await; }
        }).await.expect("the lagging build is found while the turn is open");
        for _ in 0..60 { pass(&mut daemon).await; }
        assert!(typed().is_empty(), "an open turn receives no reconnect");
        // An idle sample finished before an operator command (here a restart) took the prompt is dropped
        // with the block: the turn is open again when the block lifts, and the old verdict must not type into it.
        daemon.supervisor_commands.auto_reload.idle = Some(tokio::task::spawn_blocking(|| Some(true)));
        while !daemon.supervisor_commands.auto_reload.idle.as_ref().is_some_and(|job| job.is_finished()) { tokio::time::sleep(Duration::from_millis(5)).await; }
        daemon.supervisor_commands.restart = Some(PendingRestart { killed_at: Instant::now(), exited: false });
        daemon.advance_auto_reload();
        daemon.supervisor_commands.restart = None;
        for _ in 0..60 { pass(&mut daemon).await; }
        assert!(typed().is_empty(), "an idle sample from before the operator command never reconnects the reopened turn");
        // A busy marker on the screen vetoes the reconnect even when the transcript says the turn ended.
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1b[19;1H✻ Cogitating… (3s · esc to interrupt)".as_bytes()).unwrap();
        std::fs::write(&transcript, format!("{open}\n{}\n", row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"}), 1))).unwrap();
        for _ in 0..60 { pass(&mut daemon).await; }
        assert!(typed().is_empty(), "a busy screen refuses the reconnect");
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !typed().ends_with(b"\r") { pass(&mut daemon).await; }
        }).await.expect("the reconnect is typed at the turn boundary");
        // The old server is still registered: a later scan finds it behind and types nothing more.
        daemon.supervisor_commands.auto_reload.scanned = None;
        for _ in 0..60 { pass(&mut daemon).await; }
        assert_eq!(String::from_utf8_lossy(&typed()).matches("/mcp reconnect cas").count(), 1, "one reconnect per installed build");
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        for mode in ["idle", "busy", "unknown"] {
            let mid_turn = mode == "busy";
            let (root, mut daemon) = fixture().await;
            let name = daemon.app.supervisor_name().to_owned();
            let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
            let mut agent = store.get("single-sup").unwrap();
            agent.cc_session_id = Some("finish-background".into());
            store.update(&agent).unwrap();
            let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
            std::fs::create_dir_all(&projects).unwrap();
            let at = Utc::now() - chrono::Duration::seconds(2);
            let start = serde_json::json!({"type":"user","timestamp":at,"message":{"role":"user","content":"Prior work"}});
            let end = serde_json::json!({"type":"assistant","timestamp":at + chrono::Duration::seconds(1),"message":{"role":"assistant","stop_reason":"end_turn"}});
            let transcript = projects.join("finish-background.jsonl");
            std::fs::write(&transcript, if mid_turn { format!("{start}\n") } else { format!("{start}\n{end}\n") }).unwrap();
            if mode == "unknown" { std::fs::remove_file(&transcript).unwrap(); }
            let pty = cas_mux::Pty::spawn(&name, cas_mux::PtyConfig {
                command: "/bin/sh".into(),
                args: vec!["-c".into(), "stty raw -echo; printf '\\033cPrevious turn: ✢ Working… esc to interrupt\\033[20;1H❯'; (while :; do printf '\\0337\\033[24;1H1 running background task\\0338'; sleep 0.05; done) & repaint=$!; trap 'kill \"$repaint\"' EXIT; cat > \"$1\"".into(),
                    "fixture".into(), root.path().join("finish-input").to_str().unwrap().into()],
                cwd: Some(root.path().into()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
            }).unwrap();
            let mut pane = cas_mux::Pane::with_pty(&name, cas_mux::PaneKind::Supervisor, pty, 24, 80, cas_mux::SupervisorCli::Claude).unwrap();
            pane.backdate_spawn_for_test(Duration::from_secs(6));
            daemon.app.mux.add_pane(pane);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let pane = daemon.app.mux.get_mut(&name).unwrap();
                    pane.drain_output();
                    if pane.dump_row(19).unwrap().trim() == "❯" && screen(pane).contains("running background task") && root.path().join("finish-input").exists() { break; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            if mode == "unknown" { quiet_for(&mut daemon, &name, COMMAND_SETTLE); }
            if mode == "idle" {
                // cas-99e7: /exit and /mcp share this admission path. Old
                // spinner text and shell repaint cannot contradict native end.
                tokio::time::timeout(COMMAND_SETTLE_WAIT, daemon.wait_for_command_prompt())
                    .await.expect("native idle admits the first request")
                    .expect("completed Claude turn must admit commands despite old busy text");
            } else {
                assert!(daemon.wait_for_command_prompt().await.is_err(), "busy or unknown native state cannot override the busy screen");
            }
            let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
            let receipt = daemon.dispatch_supervisor_command(
                Request::Run { command: Command::Finish, confirmed: true }, "finish-background".into(),
                owner.clone(),
            ).await.expect("native turn ended and the prompt is empty: background repaint must not refuse Finish");
            assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
            if mid_turn || mode == "unknown" {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !daemon.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
                }).await.unwrap();
                let pending = daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), owner.clone()).await.unwrap();
                assert!(matches!(pending, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
                assert!(std::fs::read(root.path().join("finish-input")).unwrap().is_empty(), "a truly active turn receives no command");
                if mode == "unknown" { continue; }
                let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
                assert!(daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), foreign).await.is_err());
                // Waiting on a long turn cannot expire the not-yet-submitted command.
                daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-background".into())).unwrap().started = Instant::now() - REPLAY_WINDOW - Duration::from_secs(1);
                assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "another-command".into(), owner.clone()).await.is_err());
                // Replay is caller-owned and cannot create another queued mutation.
                daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "finish-background".into(), owner.clone()).await.unwrap();
                std::fs::write(&transcript, format!("{start}\n{end}\n")).unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while !std::fs::read(root.path().join("finish-input")).unwrap().ends_with(b"\r") {
                    daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), owner.clone()).await.unwrap();
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("finish-input")).unwrap()).matches("/finish").count(), 1);
        }
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn command_immediately_after_real_reply_waits_for_silence_then_sends() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::command_immediately_after_real_reply_waits_for_silence_then_sends") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        // A real PTY reply, not feed() or a backdated silence sample. The
        // command arrives as soon as the reply's empty prompt is visible.
        let pty = cas_mux::Pty::spawn(&name, cas_mux::PtyConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "stty raw -echo; printf '\\033c\\033[20;1HReply complete\\r\\n❯'; exec cat > \"$1\"".into(),
                "fixture".into(), root.path().join("command-input").to_str().unwrap().into()],
            cwd: Some(root.path().into()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        let mut pane = cas_mux::Pane::with_pty(&name, cas_mux::PaneKind::Supervisor, pty, 24, 80, cas_mux::SupervisorCli::Claude).unwrap();
        // Only skip harness startup grace; command silence still uses real time.
        pane.backdate_spawn_for_test(Duration::from_secs(6));
        daemon.app.mux.add_pane(pane);
        daemon.last_pane_output_bytes.remove(&name);
        daemon.pane_silent_since.remove(&name);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pane = daemon.app.mux.get_mut(&name).unwrap();
                pane.drain_output();
                if idle_prompt(&screen(pane)) && root.path().join("command-input").exists() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let replied = Instant::now();
        let receipt = tokio::time::timeout(Duration::from_secs(4), daemon.dispatch_supervisor_command(
            Request::Run { command: Command::Exit, confirmed: true }, "cmd-after-reply".into(),
            MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() },
        )).await.expect("idle command must settle within a short bound").expect("a fresh idle reply must not cause a final busy refusal");
        assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        assert!(replied.elapsed() >= COMMAND_SETTLE, "do not type before real silence is observed");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("command-input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        let input = std::fs::read(root.path().join("command-input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&input).matches("/exit").count(), 1);
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let finish = Request::Run { command: Command::Finish, confirmed: true };
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯ draft".as_bytes()).unwrap();
        let queued = daemon.dispatch_supervisor_command(finish.clone(), "stuck-finish".into(), owner.clone()).await.unwrap();
        assert!(matches!(queued, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        daemon.supervisor_commands.records.get_mut(&("device-a".into(), "stuck-finish".into())).unwrap().started -= REPLAY_WINDOW;
        let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
        assert!(daemon.dispatch_supervisor_command(Request::Cancel, "stuck-finish".into(), foreign).await.is_err());
        let cancelled = daemon.dispatch_supervisor_command(Request::Cancel, "stuck-finish".into(), owner.clone()).await.unwrap();
        assert!(matches!(cancelled, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled && !receipt.interactive));
        // Cancellation and a replay must never type the queued Finish.
        let replay = daemon.dispatch_supervisor_command(finish, "stuck-finish".into(), owner.clone()).await.unwrap();
        assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled));
        daemon.advance_queued_command();
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "dismiss-chooser".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.app.mux.pane_inject_busy(&name) || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        let input = std::fs::read(root.path().join("input")).unwrap();
        daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
        let chooser = daemon.dispatch_supervisor_command(Request::Status, "dismiss-chooser".into(), owner.clone()).await.unwrap();
        assert!(matches!(chooser, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && receipt.interactive));
        let cancelled = daemon.dispatch_supervisor_command(Request::Cancel, "dismiss-chooser".into(), owner.clone()).await.unwrap();
        assert!(matches!(cancelled, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled && !receipt.interactive));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
        // Dismiss does not type Escape or bypass a real native modal.
        assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "modal-exit".into(), owner.clone()).await.is_err());
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let exit = daemon.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "exit-after-cancel".into(), owner.clone()).await.unwrap();
        assert!(matches!(exit, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        // Dismiss cannot release a genuinely submitted command for another mutation.
        assert!(daemon.dispatch_supervisor_command(Request::Cancel, "exit-after-cancel".into(), owner.clone()).await.is_err());
        assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "blocked-finish".into(), owner).await.is_err());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap()[input.len()..].ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        let exit_input = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&exit_input[input.len()..]).matches("/exit").count(), 1);
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let request = Request::Run { command: Command::Rewind, confirmed: true };
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H✢ Flambéing… (7s · ↓ 633 tokens)\r\n❯".as_bytes()).unwrap();
        assert!(daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), owner.clone()).await.is_err());
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let mut untrusted = owner.clone(); untrusted.operator_verified = false;
        assert!(daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), untrusted).await.is_err());
        let first = daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), owner.clone()).await.unwrap();
        assert!(matches!(first, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        daemon.dispatch_supervisor_command(request, "cmd-panel".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        let writes = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&writes).matches("/rewind").count(), 1);
        let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
        assert!(daemon.dispatch_supervisor_command(Request::Status, "cmd-panel".into(), foreign).await.is_err());
        daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
        let opened = daemon.dispatch_supervisor_command(Request::Status, "cmd-panel".into(), owner.clone()).await.unwrap();
        assert!(matches!(opened, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && receipt.interactive));
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        // cas-f1a2: Commander stops polling observed choosers. A new Run must
        // discover that the native pane closed it without a Step or Status.
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "cmd-rewind".into(), owner).await.unwrap();
        let closed = &daemon.supervisor_commands.records[&("device-a".into(), "cmd-panel".into())].receipt;
        assert_eq!(closed.phase, Phase::Observed);
        assert!(!closed.interactive);
        // Pane names are human names; the registry's primary key is a different ID.
        let cas_dir = daemon.app.cas_dir();
        let store = crate::store::open_agent_store(cas_dir).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("finish-fixture".into()); store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let at = Utc::now();
        std::fs::write(projects.join("finish-fixture.jsonl"), format!("{}\n{}\n",
            serde_json::json!({"type":"user","timestamp":at,"message":{"content":"<command-name>/finish</command-name>"}}),
            serde_json::json!({"type":"assistant","timestamp":at,"message":{"stop_reason":"end_turn"}}))).unwrap();
        assert!(finish_observation(cas_dir, &daemon.session_name, &name, cas_mux::SupervisorCli::Claude, at, "finish").is_some());
        assert!(finish_observation(cas_dir, "another-session", &name, cas_mux::SupervisorCli::Claude, at, "finish").is_none());
        let (root, mut codex) = super::super::supervisor_single_turn_tests::fixture_for(cas_mux::SupervisorCli::Codex).await;
        let name = codex.app.supervisor_name().to_owned();
        codex.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[19;1H• Model changed to old-model high for this conversation\r\n›".as_bytes()).unwrap();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        // Codex can pause past the silence window under an idle-looking
        // prompt. Its real rollout must still refuse a command (cas-3980).
        let store = crate::store::open_agent_store(codex.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        let sid = "019f84af-3121-7950-ba14-b01db2dad6c7";
        agent.cc_session_id = Some(sid.into());
        agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
        store.update(&agent).unwrap();
        let sessions = root.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let rollout = sessions.join(format!("rollout-{sid}.jsonl"));
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
        let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}});
        std::fs::write(&rollout, format!("{meta}\n{}\n", turn("task_started"))).unwrap();
        assert!(supervisor_transcript(codex.app.cas_dir(), &codex.session_name, &name, cas_mux::SupervisorCli::Codex).is_some());
        quiet_for(&mut codex, &name, COMMAND_SETTLE);
        let input = std::fs::read(root.path().join("input")).unwrap();
        let streaming = codex.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "cmd-streaming".into(), owner.clone()).await.unwrap();
        assert!(matches!(streaming, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "a streaming turn must receive no command");
        codex.dispatch_supervisor_command(Request::Cancel, "cmd-streaming".into(), owner.clone()).await.unwrap();
        std::fs::write(&rollout, format!("{meta}\n{}\n{}\n", turn("task_started"), turn("task_complete"))).unwrap();
        quiet_for(&mut codex, &name, COMMAND_SETTLE);
        agent.metadata.insert("supervisor_model".into(), "old-model".into());
        store.update(&agent).unwrap();
        // Only a model and effort the account's list holds reach the pane (cas-b8cf).
        std::fs::write(root.path().join("models_cache.json"), serde_json::json!({"models":[
            {"slug":"gpt-6.1-sol","display_name":"GPT-6.1-Sol","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"xhigh"}]},
        ]}).to_string()).unwrap();
        let pick = |id: &str, effort| Request::Model { pick: ModelPick { id: Some(id.into()), effort, speed: None } };
        for unlisted in [pick("not-a-model", None), pick("gpt-6.1-sol", Some(ModelEffort::Low))] {
            assert!(codex.dispatch_supervisor_command(unlisted, "cmd-unlisted".into(), owner.clone()).await.is_err());
        }
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "an unlisted pick types nothing");
        codex.dispatch_supervisor_command(pick("gpt-6.1-sol", Some(ModelEffort::Xhigh)), "cmd-select".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/model gpt-6.1-sol --reasoning=xhigh").count(), 1);
        // The old history line already on screen is not this pick's answer.
        let waiting = codex.dispatch_supervisor_command(Request::Status, "cmd-select".into(), owner.clone()).await.unwrap();
        assert!(matches!(waiting, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        assert_eq!(store.get("single-sup").unwrap().metadata.get("supervisor_model").map(String::as_str), Some("old-model"));
        let changed = "\x1bc\x1b[19;1H• Model changed to gpt-6.1-sol xhigh for this session only\r\n›";
        codex.app.mux.get_mut(&name).unwrap().feed(changed.as_bytes()).unwrap();
        codex.buffer_pane_output(&name, changed.as_bytes());
        let settled = codex.dispatch_supervisor_command(Request::Status, "cmd-select".into(), owner.clone()).await.unwrap();
        assert!(matches!(settled, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Observed), "{settled:?}");
        let observed = store.get("single-sup").unwrap();
        assert_eq!(observed.metadata.get("supervisor_model").map(String::as_str), Some("gpt-6.1-sol"));
        assert_eq!(observed.metadata.get("supervisor_effort").map(String::as_str), Some("xhigh"));
        // cas-47995: a headless 80x24 daemon left this pane 22 columns beside one worker, where
        // codex-cli 0.177.3 cuts its faint placeholder one column short of the edge. Finish is
        // still typed there.
        fn shows_prompt(codex: &mut FactoryDaemon, name: &str, screen: &str) -> bool {
            codex.app.mux.get_mut(name).unwrap().feed(screen.as_bytes()).unwrap();
            pane_prompt(codex.app.mux.get(name).unwrap(), true)
        }
        let rule = "─".repeat(22);
        let composer = |lines: &str| format!("\x1bc\x1b[19;1H{rule}\r\n{lines}\r\n{rule}\r\n  gpt-6.1-sol xhigh");
        let faint = |text: &str| format!("\x1b[2m{text}\x1b[0m");
        let placeholder = |shown: &str| composer(format!("› {}", faint(shown)).as_str());
        // Typed or recalled text is not faint: the review's recalled `› Ask Codex` and a typed
        // copy of the whole placeholder on a wide pane are drafts.
        codex.app.mux.get_mut(&name).unwrap().resize(24, 80).unwrap();
        assert!(shows_prompt(&mut codex, &name, &placeholder("Ask Codex to do anything")));
        assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do anything")), "a typed copy of the placeholder");
        assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex")), "a recalled prefix");
        assert!(!shows_prompt(&mut codex, &name, &placeholder("Ask Codex")), "a faint prefix short of the edge is not cut");
        codex.app.mux.get_mut(&name).unwrap().resize(24, 22).unwrap();
        assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do any")), "a typed lookalike exactly the cut width");
        assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do\r\n  anything")), "codex-cli 0.177.3 draws a typed draft of the placeholder's words so");
        assert!(shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do anyt"), faint("hing")).as_str())), "split mid-word");
        assert!(shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do"), faint("anything")).as_str())), "split at a word");
        assert!(!shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  hing", faint("Ask Codex to do anyt")).as_str())), "typed text under a faint row");
        assert!(!shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do"), faint("anything more")).as_str())), "a split that runs past the placeholder");
        // Only the composer, the last prompt line, is judged: one above it is history.
        let recalled = |history: &str| format!("\x1bc\x1b[17;1H{history}\r\n{rule}\r\n› fix it\r\n{rule}\r\n  gpt-6.1-sol xhigh");
        for history in [format!("› {}", faint("Ask Codex to do any")), "›".into(), ">".into(), "❯".into(), "❯ Try \"fix lint errors\"".into()] {
            assert!(!shows_prompt(&mut codex, &name, &recalled(&history)), "{history:?} above a recalled draft");
        }
        codex.app.mux.get_mut(&name).unwrap().resize(24, 13).unwrap();
        assert!(shows_prompt(&mut codex, &name, &placeholder("Ask Codex ")), "a cut that ends on a space");
        codex.app.mux.get_mut(&name).unwrap().resize(24, 22).unwrap();
        let cut = placeholder("Ask Codex to do any");
        let typed = |from: usize| String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()[from..]).into_owned();
        let from = std::fs::read(root.path().join("input")).unwrap().len();
        codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
        codex.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "cmd-finish".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while codex.app.mux.pane_inject_busy(&name) || !typed(from).ends_with('\r') {
                codex.advance_queued_command();
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert!(typed(from).contains("finish") && !typed(from).contains("$finish"), "Codex's skill picker must not consume the command submit");
        codex.supervisor_commands.records.get_mut(&("device-a".into(), "cmd-finish".into())).unwrap().receipt.phase = Phase::Observed;
        // A wrapped draft holds the next Finish, and its receipt says why.
        let from = std::fs::read(root.path().join("input")).unwrap().len();
        codex.app.mux.get_mut(&name).unwrap().feed(composer("› Ask Codex to do\r\n  anything else").as_bytes()).unwrap();
        codex.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "cmd-held".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !codex.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
        }).await.unwrap();
        let held = codex.dispatch_supervisor_command(Request::Status, "cmd-held".into(), owner.clone()).await.unwrap();
        let hold = "/finish is queued: the supervisor's empty prompt is not on screen. Nothing has been typed yet.";
        assert!(matches!(held, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued && receipt.detail == hold), "{held:?}");
        // A recalled `› │` is a draft, not Grok's boxed prompt: no keystroke marked the composer
        // dirty, and still nothing is typed.
        codex.app.mux.get_mut(&name).unwrap().feed(composer("› │").as_bytes()).unwrap();
        assert!(!codex.app.mux.get(&name).unwrap().is_composer_dirty());
        codex.supervisor_commands.readiness_polled = None;
        codex.advance_queued_command();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !codex.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
        }).await.unwrap();
        let held = codex.dispatch_supervisor_command(Request::Status, "cmd-held".into(), owner.clone()).await.unwrap();
        assert!(matches!(held, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued && receipt.detail == hold), "{held:?}");
        assert!(typed(from).is_empty() && !codex.app.mux.pane_inject_busy(&name), "nothing is sent behind a recalled `› │`");
        // An Exit whose own receipt cannot be reserved leaves the held Finish queued, whether it
        // would be typed now or queued behind a turn.
        let taken = serde_json::json!({"receipt": {"device_id": "device-a", "client_ref": "cmd-exit-taken"}});
        assert!(durable::write(codex.app.cas_dir(), &codex.session_name, &name, &taken, durable::Write::Reserve).unwrap());
        let exit_taken = || Request::Run { command: Command::Exit, confirmed: true };
        codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
        assert!(codex.dispatch_supervisor_command(exit_taken(), "cmd-exit-taken".into(), owner.clone()).await.is_err(), "typed now");
        std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"))).unwrap();
        assert!(codex.dispatch_supervisor_command(exit_taken(), "cmd-exit-taken".into(), owner.clone()).await.is_err(), "queued");
        let held = &codex.supervisor_commands.records[&("device-a".into(), "cmd-held".into())].receipt;
        assert_eq!((held.phase.clone(), held.detail.as_str(), typed(from)), (Phase::Queued, hold, String::new()));
        // Exit takes the held command's place while a turn runs, and is typed once it ends.
        std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"))).unwrap();
        let exit = codex.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "cmd-exit".into(), owner).await.unwrap();
        assert!(matches!(exit, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued), "{exit:?}");
        let held = &codex.supervisor_commands.records[&("device-a".into(), "cmd-held".into())].receipt;
        assert_eq!(held.phase, Phase::Cancelled);
        assert_eq!(held.detail, "Queued command cancelled by /exit. Nothing was typed.");
        codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
        std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"), turn("task_complete"))).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !typed(from).ends_with('\r') {
                codex.advance_queued_command();
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!((typed(from).matches("/exit").count(), typed(from).matches("finish").count()), (1, 0));
    }
    /// cas-7629: receipts past the replay window are evicted, so command 257
    /// still runs, while a replay inside the window returns its stored receipt.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let compact = Request::Run { command: Command::Compact, confirmed: false };
        let aged = Instant::now().checked_sub(REPLAY_WINDOW + Duration::from_secs(1)).unwrap();
        for n in 0..=RECEIPT_CAP {
            let reference = format!("cmd-{n}");
            let sent = daemon.dispatch_supervisor_command(compact.clone(), reference.clone(), owner.clone()).await
                .unwrap_or_else(|error| panic!("command {n} refused: {error:#}"));
            assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
            tokio::time::timeout(Duration::from_secs(5), async {
                while daemon.app.mux.pane_inject_busy(&name) { tokio::task::yield_now().await; }
            }).await.unwrap();
            // The harness outcome was observed; all but the newest are past the window.
            let record = daemon.supervisor_commands.records.get_mut(&("device-a".to_owned(), reference)).unwrap();
            record.receipt.phase = Phase::Observed;
            if n < RECEIPT_CAP { record.started = aged; }
        }
        let runs = || String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/compact").count();
        tokio::time::timeout(Duration::from_secs(5), async { while runs() < RECEIPT_CAP + 1 { tokio::task::yield_now().await; } }).await.unwrap();
        assert_eq!(runs(), RECEIPT_CAP + 1);
        let newest = format!("cmd-{RECEIPT_CAP}");
        let replay = daemon.dispatch_supervisor_command(compact, newest, owner).await.unwrap();
        assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed),
            "a replay inside the window returns the stored receipt");
        assert_eq!(runs(), RECEIPT_CAP + 1, "a replay inside the window must not run the command again");
    }
    /// cas-4039: Commander's `!` line is typed once, exactly as the operator would type it.
    /// Claude's own transcript brings the unescaped output back; Codex's screen does the same
    /// for its history cell.
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        // The line from the live Claude Code 2.1.332 probe: stdout, stderr and a failing status.
        let line = r#"echo "a<b>&c" >&2; printf "one\ntwo\n"; false"#;
        let bang = || Request::Shell { input: ShellInput::try_from(line.to_owned()).unwrap() };

        let (codex_root, mut codex) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        let codex_name = codex.app.supervisor_name().to_owned();
        codex.app.mux.get_mut(&codex_name).unwrap().feed("\x1bc\x1b[20;1H› \x1b[2mAsk Codex to do anything\x1b[0m".as_bytes()).unwrap();
        quiet_for(&mut codex, &codex_name, COMMAND_SETTLE);
        codex.dispatch_supervisor_command(bang(), "bang-codex".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while codex.app.mux.pane_inject_busy(&codex_name) || !std::fs::read(codex_root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        let typed = String::from_utf8_lossy(&std::fs::read(codex_root.path().join("input")).unwrap()).into_owned();
        assert_eq!(typed.matches(&format!("!{line}")).count(), 1, "{typed:?}");
        let ran = format!("\x1bc• You ran {line}\r\n  └ a<b>&c\r\n    one\r\n    two\r\n\x1b[20;1H› Ask Codex to do anything");
        codex.app.mux.get_mut(&codex_name).unwrap().feed(ran.as_bytes()).unwrap();
        let DaemonMessage::SupervisorCommandReceipt { receipt } = codex.dispatch_supervisor_command(Request::Status, "bang-codex".into(), owner.clone()).await.unwrap()
            else { panic!("status returns a receipt") };
        assert!(receipt.phase == Phase::Observed && receipt.output == "a<b>&c\none\ntwo", "{}", receipt.detail);
        assert_eq!(receipt.detail, shell_detail(&receipt.output, false));

        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("bang-claude".into()); store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let path = projects.join("bang-claude.jsonl");
        let user = |at: DateTime<Utc>, content: &str| serde_json::json!({"type":"user","timestamp":at,"message":{"role":"user","content":content}});
        let ended = serde_json::json!({"type":"assistant","timestamp":Utc::now() - chrono::Duration::seconds(10),"message":{"role":"assistant","stop_reason":"end_turn"}});
        // An earlier run of the very same line is not this run's output. Its turn has ended.
        let stale = format!("{}\n{}\n", user(Utc::now() - chrono::Duration::seconds(20), &format!("<bash-input>{line}</bash-input>")),
            user(Utc::now() - chrono::Duration::seconds(20), "<bash-stdout>stale</bash-stdout><bash-stderr></bash-stderr>"));
        std::fs::write(&path, format!("{stale}{ended}\n")).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();

        let sent = daemon.dispatch_supervisor_command(bang(), "bang-claude".into(), owner.clone()).await.unwrap();
        assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.command == Command::Shell && receipt.phase == Phase::Submitted && receipt.output.is_empty()));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.dispatch_supervisor_command(Request::Status, "bang-claude".into(), owner.clone()).await.unwrap();
                if !daemon.app.mux.pane_inject_busy(&name) && std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let typed = String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).into_owned();
        assert_eq!(typed.matches(&format!("!{line}")).count(), 1, "{typed:?}");
        // Neither the durable receipt nor its debug form carries the line.
        assert!(!format!("{:?}", bang()).contains("printf"));
        assert!(!durable::load(daemon.app.cas_dir(), &daemon.session_name, &name).unwrap().iter().any(|row| row.to_string().contains("printf")));

        let at = daemon.supervisor_commands.records[&("device-a".to_owned(), "bang-claude".to_owned())].at;
        let later = at + chrono::Duration::seconds(1);
        std::fs::write(&path, format!("{stale}{ended}\n{}\n{}\n", user(later, &format!("<bash-input>{line}</bash-input>")),
            user(later, "<bash-stdout></bash-stdout><bash-stderr>a&lt;b&gt;&amp;c\none\ntwo\n</bash-stderr>"))).unwrap();
        let receipt = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "bang-claude".into(), owner.clone()).await.unwrap()
                    else { panic!("status returns a receipt") };
                if receipt.phase != Phase::Submitted { break receipt; }
                tokio::task::yield_now().await;
            }
        }).await.expect("the shell run is read back from the harness transcript");
        assert_eq!(receipt.phase, Phase::Observed, "{}", receipt.detail);
        assert_eq!(receipt.output, "a<b>&c\none\ntwo");
        assert_eq!(receipt.detail, shell_detail(&receipt.output, true));
        assert_ne!(shell_detail(&receipt.output, true), shell_detail(&receipt.output, false));
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("finish-late".into()); store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let path = projects.join("finish-late.jsonl");
        let prior = serde_json::json!({"type":"assistant","timestamp":Utc::now() - chrono::Duration::seconds(2),"message":{"role":"assistant","stop_reason":"end_turn"}});
        std::fs::write(&path, format!("{prior}\n")).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "finish-late".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
                if !daemon.app.mux.pane_inject_busy(&name) && std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap();
        // Incident: Finish arrived at 21:39:20.866 and ended at 21:41:04.029.
        let at = record.at;
        record.started -= Duration::from_secs(104);
        let prompt = serde_json::json!({"type":"user","timestamp":at,"message":{"content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}});
        std::fs::write(&path, format!("{prompt}\n")).unwrap();
        let pending = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
        assert!(matches!(pending, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
        // Drain the first observation: absence of a completion must stay uncertain.
        if let Some(job) = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap().hook.take() {
            assert!(job.await.unwrap().is_none());
        }
        let done = serde_json::json!({"type":"assistant","timestamp":at + chrono::Duration::seconds(104),"message":{"stop_reason":"end_turn"}});
        std::fs::write(&path, format!("{prompt}\n{done}\n")).unwrap();
        daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
        let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap();
        let job = record.hook.as_mut().expect("late Finish must still read its native outcome");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !job.is_finished() { tokio::task::yield_now().await; }
        }).await.unwrap();
        let observed = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner).await.unwrap();
        assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
        assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/finish").count(), 1);
    }
    // app-test #[test]
    pub fn finish_needs_its_own_completed_harness_turn_not_an_echo_or_unrelated_reply() {
        use cas_mux::SupervisorCli::{Claude, Codex};
        use serde_json::json;
        let at = Utc::now();
        for (cli, prompt, done) in [
            (Claude, json!({"type":"user","timestamp":at,"message":{"content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}}),
                json!({"type":"assistant","timestamp":at,"message":{"stop_reason":"end_turn"}})),
            (Codex, json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"finish"}]}}),
                json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_complete"}})),
        ] {
            assert!(!finish_turn_handled(&[prompt.clone()], cli, at, "finish"));
            assert!(!finish_turn_handled(&[done.clone()], cli, at, "finish"));
            assert!(finish_turn_handled(&[prompt.clone(), done.clone()], cli, at, "finish"));
            // The standby request is its own turn: a finish turn never satisfies it.
            assert!(!finish_turn_handled(&[prompt.clone(), done.clone()], cli, at, "standby"));
            assert!(!finish_turn_handled(&[prompt, done], cli, at + chrono::Duration::seconds(1), "finish"));
        }
    }
    // app-test #[test]
    pub fn codex_rollout_is_busy_from_turn_start_until_its_end_even_past_one_tail_window() {
        use std::io::Write;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let event = |kind: &str, turn: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}}).to_string() + "\n";
        // A killed earlier turn left its start unclosed; the last marker decides.
        std::fs::write(&path, event("task_started", "killed") + &event("task_started", "t1") + &event("task_complete", "t1")).unwrap();
        assert_eq!(codex_turn_open(&path), Some(false));
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        // Streamed output larger than the first tail window, quoting an end marker as text.
        let text = format!("{} \"type\":\"task_complete\"", "7\n".repeat(200 * 1024));
        let item = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"text":text}}}).to_string() + "\n";
        write!(file, "{}{item}", event("task_started", "t2")).unwrap();
        assert_eq!(codex_turn_open(&path), Some(true), "Codex is mid-turn while its output is silent");
        write!(file, "{}", event("task_complete", "t2")).unwrap();
        assert_eq!(codex_turn_open(&path), Some(false));
    }
    // app-test #[test]
    pub fn command_echo_is_not_execution_and_codex_model_selection_reads_only_its_own_info_cell() {
        let reload: Command = serde_json::from_str("\"mcp\"").expect("Commander must accept its semantic Reload Cassy command");
        assert_eq!(reload.mapping(cas_mux::SupervisorCli::Claude), Some("/mcp reconnect cas"));
        assert_eq!((reload.mapping(cas_mux::SupervisorCli::Grok), reload.mapping(cas_mux::SupervisorCli::Agy)), (Some("/mcps"), Some("/mcp")));
        for cli in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::OpenCode] {
            assert_eq!(reload.mapping(cli), None);
        }
        for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok, cas_mux::SupervisorCli::Agy] {
            assert_eq!(Command::Clear.mapping(cli), Some("/clear"));
        }
        assert_eq!(Command::Clear.mapping(cas_mux::SupervisorCli::OpenCode), None);
        assert!(native_observation(reload, "❯", "❯ /mcp reconnect cas\nSuccessfully reconnected to cas\n❯", "").is_none(), "only registry process/version evidence may confirm reload");
        assert!(native_observation(Command::Rewind, "❯", "Rewind\nRestore conversation\nNever mind", "").is_some_and(|(_, open)| open));
        assert!(native_observation(Command::Rewind, "│ ❯ │", "│ ❯ │\nSelect a message to rewind to", "").is_some_and(|(_, open)| open), "Grok keeps its prompt drawn under an overlay");
        assert!(native_observation(Command::Rewind, "❯", "❯", "").is_none(), "an unchanged idle prompt opened nothing");
        assert!(native_observation(Command::Rewind, ">", "> /rewind\n>", "").is_none(), "agy echoes the typed line, which is not a picker");
        for (cli, capture) in [
            (cas_mux::SupervisorCli::Codex, include_str!("fixtures/native-models/codex-082842-shell.txt")),
            (cas_mux::SupervisorCli::Grok, include_str!("fixtures/native-models/grok-083113-shell.txt")),
            (cas_mux::SupervisorCli::Agy, include_str!("fixtures/native-models/agy-083344-shell.txt")),
        ] {
            assert_eq!(shell_screen_output(cli, capture, "echo probe-shell").as_deref(), Some("probe-shell"), "{cli:?}");
            assert_eq!(shell_screen_output(cli, capture, "echo another-line"), None, "{cli:?}: another line's run is not this one's output");
        }
        for (command, capture) in [
            (Command::Compact, include_str!("fixtures/native-models/grok-083108-compact.txt")),
            (Command::Compact, include_str!("fixtures/native-models/agy-083329-compact.txt")),
            (Command::Clear, include_str!("fixtures/native-models/grok-083120-clear.txt")),
            (Command::Clear, include_str!("fixtures/native-models/agy-083347-clear.txt")),
        ] {
            assert!(native_observation(command, "", capture, "").is_some(), "{command:?}: {capture}");
        }
        assert!(native_observation(Command::Compact, "❯", "❯ /compact\n❯", "").is_none());
        assert!(native_observation(Command::Compact, "›", "• Context compacted · 44s\n›", "").is_some());
        for (text, expected) in [
            ("• Model changed to gpt-6.1-sol xhigh for this conversation\n›", ("gpt-6.1-sol", Some("xhigh"))),
            ("• Model changed to gpt-6.2-sol high fast for this session only\n›", ("gpt-6.2-sol", Some("high"))),
            ("• Model changed to gpt-6-luna for this session only\n›", ("gpt-6-luna", None)),
        ] {
            assert_eq!(codex_model_selection(text), Some((expected.0.to_owned(), expected.1.map(str::to_owned))), "{text}");
        }
        for text in ["Select model\ngpt-6.1-sol", "› /model gpt-6.1-sol", "Model changed to gpt-6.1-sol xhigh", "• Failed to save default model: error"] {
            assert!(codex_model_selection(text).is_none(), "{text}");
        }
        assert_eq!(
            codex_model_selection("• Model changed to gpt-6-sol high for this session only\n• Model changed to gpt-6-luna medium for this session only\n›"),
            Some(("gpt-6-luna".to_owned(), Some("medium".to_owned()))), "the newest confirmation on screen is this pick");
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn a_rewind_picker_can_be_observed_and_closed_even_after_timeout() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_rewind_picker_can_be_observed_and_closed_even_after_timeout") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "rewind-capture".into(), owner.clone()).await.unwrap();
        // A real view can only open after the paced command submit reaches
        // the harness. Do not race that submit with this fixture's Escape.
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.app.mux.pane_inject_busy(&name)
                || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        // The original 90-second outcome expired before the picker arrived.
        daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap().started -= Duration::from_secs(91);
        let expired = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
        assert!(matches!(expired, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
        daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
        let observed = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
        assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Observed && receipt.interactive), "{observed:?}");
        // Commander stops polling at Unconfirmed: its recovery Close must work
        // without first receiving the late observation above.
        let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap();
        record.receipt.phase = Phase::Unconfirmed;
        record.receipt.interactive = false;
        daemon.dispatch_supervisor_command(Request::Step { key: Key::Cancel }, "rewind-capture".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\x1b") { tokio::task::yield_now().await; }
        }).await.unwrap();
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
        let closed = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
        assert!(matches!(closed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && !receipt.interactive));
        let input = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&input).matches("/rewind").count(), 1, "Close must not replay the uncertain command");
        // A stale recovery control must not send Escape to the idle prompt, nor into a turn the
        // operator started after the picker closed.
        for stale in ["\x1bc\x1b[10;1H✢ Working… (esc to interrupt)\x1b[20;1H❯", "\x1bc\x1b[20;1H❯"] {
            daemon.app.mux.get_mut(&name).unwrap().feed(stale.as_bytes()).unwrap();
            daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap().receipt.phase = Phase::Unconfirmed;
            daemon.dispatch_supervisor_command(Request::Step { key: Key::Cancel }, "rewind-capture".into(), owner.clone()).await.unwrap();
            assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "{stale:?}");
        }
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "rewind-next".into(), owner).await.unwrap();
    }
    // app-test #[tokio::test(flavor = "current_thread")]
    pub async fn native_clear_and_a_repeat_codex_compact_are_observed() {
        use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
        if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::native_clear_and_a_repeat_codex_compact_are_observed") { return; }
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        let name = daemon.app.supervisor_name().to_owned();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1HREADY\r\n›".as_bytes()).unwrap();
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let submitted = daemon.dispatch_supervisor_command(
            Request::Run { command: Command::Clear, confirmed: true }, "cmd-clear".into(), owner.clone(),
        ).await.unwrap();
        assert!(matches!(submitted, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        daemon.app.mux.get_mut(&name).unwrap().feed(
            "\x1bc\x1b[1;1HOpenAI Codex (v0.165.0)\r\nTip: Use the desktop app.\r\n\x1b[20;1H› Ask Codex to do anything".as_bytes(),
        ).unwrap();
        let observed = daemon.dispatch_supervisor_command(Request::Status, "cmd-clear".into(), owner.clone()).await.unwrap();
        assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
        // A repeat /compact prints the same cell; its old copy scrolls away and
        // the screen is unchanged, so only the pane's new output proves it (cas-7ec8).
        let status = "\x1bc\x1b[12;1H• Context compacted · 44s\r\n\x1b[20;1H› \x1b[2mAsk Codex to do anything\x1b[0m";
        daemon.app.mux.get_mut(&name).unwrap().feed(status.as_bytes()).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        let input = std::fs::read(root.path().join("input")).unwrap().len();
        daemon.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "cmd-status".into(), owner.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap()[input..].ends_with(b"\r") { tokio::task::yield_now().await; }
        }).await.unwrap();
        async fn daemon_status(daemon: &mut FactoryDaemon, client_ref: &str, owner: &MessageAttribution) -> Phase {
            match daemon.dispatch_supervisor_command(Request::Status, client_ref.into(), owner.clone()).await.unwrap() {
                DaemonMessage::SupervisorCommandReceipt { receipt } => receipt.phase,
                _ => unreachable!(),
            }
        }
        daemon.app.mux.get_mut(&name).unwrap().feed(status.as_bytes()).unwrap();
        assert_eq!(daemon_status(&mut daemon, "cmd-status", &owner).await, Phase::Submitted, "an unchanged screen alone proves nothing");
        daemon.buffer_pane_output(&name, status.as_bytes());
        assert_eq!(daemon_status(&mut daemon, "cmd-status", &owner).await, Phase::Observed);
    }
    // app-test #[test]
    pub fn a_model_pick_types_only_what_the_served_list_holds_in_each_harness_own_form() {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
        let model = |id: &str, efforts: &[&str], speeds: &[&str]| ModelOption {
            id: id.into(), label: id.into(), group: String::new(),
            efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
            speeds: speeds.iter().map(|speed| crate::factory::model_catalog::ModelSpeed { id: (*speed).to_owned(), label: (*speed).to_owned() }).collect(),
        };
        let list = [model("alpha", &["low", "high"], &["standard", "priority"]), model("beta", &[], &[])];
        let pick = |id: Option<&str>, effort: Option<ModelEffort>, speed: Option<ModelSpeed>| ModelPick { id: id.map(str::to_owned), effort, speed };
        let (low, high, priority) = (Some(ModelEffort::Low), Some(ModelEffort::High), Some(ModelSpeed::Priority));
        for (cli, picked, typed) in [
            (Claude, pick(Some("alpha"), None, None), "/model alpha"),
            (Claude, pick(None, high, None), "/effort high"),
            (Codex, pick(Some("alpha"), high, priority), "/model alpha --reasoning=high --speed=priority"),
            (Codex, pick(Some("beta"), None, None), "/model beta"),
            (Grok, pick(Some("alpha"), low, None), "/model alpha low"),
            (Agy, pick(Some("alpha"), high, None), "/model alpha-high"),
            (Agy, pick(Some("beta"), None, None), "/model beta"),
        ] {
            assert_eq!(model_line(cli, &picked, &list), Ok(typed.to_owned()), "{cli:?}");
        }
        for (cli, picked) in [
            (Claude, pick(Some("gamma"), None, None)),
            (Claude, pick(Some("alpha\r/exit"), None, None)),
            (Claude, pick(Some("alpha"), high, None)),
            (Claude, pick(None, None, None)),
            (Claude, pick(None, Some(ModelEffort::Xhigh), None)),
            (Codex, pick(None, high, None)),
            (Codex, pick(Some("alpha"), Some(ModelEffort::Xhigh), None)),
            (Codex, pick(Some("beta"), None, priority)),
            (Grok, pick(Some("alpha"), high, priority)),
            (Agy, pick(Some("alpha"), None, None)),
            (OpenCode, pick(Some("alpha"), None, None)),
        ] {
            assert!(model_line(cli, &picked, &list).is_err(), "{cli:?} {picked:?}");
        }
        assert!(model_line(Codex, &pick(Some("alpha"), None, None), &[]).is_err(), "an unreadable list types nothing");
    }
    // app-test #[test]
    pub fn each_harness_settles_a_typed_model_line_on_its_own_captured_reply() {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
        macro_rules! capture { ($file:literal) => { include_str!(concat!("fixtures/native-models/", $file, ".txt")) }; }
        // The pane's output since the line was typed is the screen's new lines.
        let reply = |cli, before: &str, current: &str| {
            let new = current.lines().filter(|line| !before.lines().any(|old| old == *line)).collect::<Vec<_>>().join("\n");
            model_outcome(cli, before, current, &new)
        };
        for (cli, before, current, phase, detail) in [
            (Codex, capture!("codex-082703-model-arg-entered"), capture!("codex-082714-model-arg-reasoning"), Phase::Observed, "Model changed to gpt-6-sol high for this session only"),
            (Codex, capture!("codex-082714-model-arg-reasoning"), capture!("codex-082722-model-arg-only"), Phase::Observed, "Model changed to gpt-6-luna medium for this session only"),
            (Codex, capture!("codex-082722-model-arg-only"), capture!("codex-082726-model-arg-bogus"), Phase::Rejected, "Model 'not-a-model' is unavailable."),
            (Claude, capture!("claude-084111-iso-boot"), capture!("claude-084119-iso-model-arg"), Phase::Observed, "Set model to Sonnet 5.5 and saved"),
            (Claude, capture!("claude-084119-iso-model-arg"), capture!("claude-084124-iso-effort"), Phase::Observed, "Set effort level to high"),
            (Claude, capture!("claude-084124-iso-effort"), capture!("claude-082405-effort-set"), Phase::Rejected, "API error: 400 unknown provider for model not-a-model"),
            (Grok, "", capture!("grok-082940-model-arg"), Phase::Observed, "Switched to Grok 4.6 (high effort)"),
            (Grok, capture!("grok-082940-model-arg"), capture!("grok-082948-model-arg-effort"), Phase::Rejected, "unknown effort level 'xhigh'"),
            (Grok, capture!("grok-082948-model-arg-effort"), capture!("grok-082951-model-bogus"), Phase::Rejected, "Unknown model: not-a-model"),
            (Agy, "", capture!("agy-083227-model-arg"), Phase::Observed, "Model set to Gemini 4 Hydrogen (Medium)"),
            (Agy, capture!("agy-083227-model-arg"), capture!("agy-083235-model-bogus"), Phase::Rejected, "Invalid model \"not-a-model\""),
            (Agy, capture!("agy-084001-model-arg2"), capture!("agy-084011-effort-arg2"), Phase::Observed, "Effort set to medium"),
            (Agy, capture!("agy-084011-effort-arg2"), capture!("agy-084015-effort-bogus"), Phase::Rejected, "Invalid effort \"bogus\""),
        ] {
            let (settled, said) = reply(cli, before, current).unwrap_or_else(|| panic!("{cli:?}: {detail}"));
            assert!(settled == phase && said.starts_with(detail), "{cli:?}: {settled:?} {said}");
        }
        let echoed = capture!("claude-084119-iso-model-arg");
        assert!(model_outcome(Claude, echoed, echoed, "").is_none(), "an unchanged screen and no new output prove nothing");
        assert!(model_outcome(Claude, echoed, &format!("{echoed}\n❯ /model sonnet"), "❯ /model sonnet").is_none(), "the typed echo is not a reply");
    }
    // app-test #[test]
    pub fn prompt_readiness_refuses_busy_and_modal_screens() {
        assert!(idle_prompt("Switched to Grok 4.5 (low effort)\n╭──╮\n│ ❯                │\n╰──╯\nShift+Tab:mode"), "Grok boxes its prompt");
        assert!(!idle_prompt("╭──╮\n│ ❯ draft          │\n╰──╯"));
        assert!(idle_prompt("──\n>\n──\n? for shortcuts"), "agy's prompt is a bare >");
        assert!(!idle_prompt("> /model draft\n──"));
        assert!(idle_prompt("A reply\n❯\n? for shortcuts"));
        assert!(idle_prompt("❯ Try \"fix lint errors\"\n? for shortcuts"));
        assert!(!idle_prompt("✽ Compacting conversation… (14s · ↓ 975 tokens)\n❯"));
        assert!(!idle_prompt("✢ Flambéing… (7s · ↓ 633 tokens)\n❯"));
        assert!(!idle_prompt("· Flambéing… (8s · ↓ 640 tokens)\n❯"), "Claude's `·` spinner frame is busy (cas-1a93)");
        assert!(idle_prompt("✻ Cooked for 20s · done 11:21 PM\n❯"));
        assert!(!idle_prompt("Working · esc to interrupt\n❯"));
        assert!(!idle_prompt("Select model\n❯"));
        assert!(!idle_prompt("Still booting"));
        assert!(!idle_prompt("Compacting conversation…\n│ ❯                │"), "Grok mid-compaction");
        assert!(idle_prompt("Compacting conversation…\nCompaction completed in 5.5s.\n│ ❯                │"), "Grok's finished compaction leaves its start line in history");
        // cas-47995: text admits only Codex's whole placeholder with nothing typed under it; a cut
        // or split one needs the pane's faint cells (native dispatch test).
        assert!(idle_prompt("──────────────────────\n› Ask Codex to do anything\n──────────────────────\n  gpt-5.5 high"));
        assert!(!idle_prompt("──────────────────────\n› Ask Codex to do any\n──────────────────────\n  gpt-5.5 high"), "a typed lookalike");
        assert!(!idle_prompt("› Ask Codex to do\n  anything\n──"), "codex-cli 0.177.3 draws a typed draft of the placeholder's words so");
        assert!(!idle_prompt("› Ask Codex to do anything\n  please\n──"), "draft text under the whole placeholder");
        assert!(!idle_prompt("› Ask\n──"));
        assert!(!idle_prompt("❯\nreply\n❯ draft\n? for shortcuts"), "a prompt in history above a draft");
        assert!(!idle_prompt("› Ask Codex to do anything\n──\n› fix it\n──"), "a placeholder in history above a draft");
    }
}
