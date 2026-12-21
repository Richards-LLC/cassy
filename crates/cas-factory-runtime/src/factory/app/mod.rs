//! Factory application state and orchestration

pub mod provisioning;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use cas_mux::{Mux, PaneKind};
use chrono::{DateTime, Utc};
use ratatui::layout::Rect;

use super::director::{
    DiffLine, DirectorData, DirectorEvent, DirectorEventDetector, DirectorStores,
    PanelAreas, Prompt, SidecarFocus, ViewMode,
    generate_prompt_at, revalidate_event_for_delivery_with_context,
    revalidate_event_for_delivery_with_focus, supervisor_actionable_state_with_classifiers,
};
use crate::store::open_prompt_queue_store;
use crate::types::Worktree;
use crate::factory::buffer_backend::HyperlinkMap;
use crate::factory::input::{InputMode, LayoutSizes};
use crate::factory::layout::{FactoryLayout, PaneGrid};
use crate::factory::notification::Notifier;
use crate::factory::protocol::SessionMetadata;
use crate::factory::session::metadata_path;
use crate::theme::ActiveTheme;
use crate::widgets::TreeItemType;
use crate::worktree::WorktreeManager;

use services::services;
type Observation = super::director::Observation;

mod epic_focus;
mod refresh;
mod session_metadata;
mod startup_prompts;
mod target_seed;
mod worker_spawn;

pub use startup_prompts::{
    enqueue_state_notice, queue_codex_worker_intro_prompt, queue_supervisor_intro_prompt,
    queue_supervisor_restart_prompt, queue_worker_target_seed_notice,
};
pub use worker_spawn::{WorkerSpawnPrep, WorkerSpawnResult, WorktreePrep};
pub use worker_spawn::verify_isolated_worker_branch;
#[cfg(any(test, feature = "test-support"))]
pub(super) use worker_spawn::with_spawn_available_bytes_for_test;
pub use target_seed::{
    TargetSeedStats, seed_review_target_from_worker, seed_worker_target_from_baseline,
};
pub use refresh::{PhantomWorkerTarget, queue_phantom_worker_teardowns};
pub use epic_focus::EpicStateChange;
pub use epic_focus::{
    EpicFocusSource, SessionEpicFocus, clear_session_metadata_epic_id_at, detect_epic_state,
    epic_branch_for_state, inferred_epic_is_displayable, persist_epic_focus_at,
    persist_session_metadata_epic_id_at, persist_session_metadata_pinned_epic_id_at,
    preferred_epic_focus_from_metadata, preferred_epic_focus_from_session_metadata,
    preferred_epic_focus_from_session_metadata_named, resolve_epic_state_for_focus,
    task_belongs_to_current_session,
};
#[cfg(any(test, feature = "test-support"))]
pub use epic_focus::{
    preferred_epic_id_from_metadata, preferred_epic_id_from_session_metadata_named,
};
pub use session_metadata::{
    SessionProgressRead, cancel_worker_reminders, persist_session_metadata_delivery_mode_at,
    persist_session_metadata_supervisor_stall_at, persist_session_metadata_worker_hold_at,
    record_supervisor_mcp_call, session_progress_named,
    supervisor_progress_from_session_metadata_named, update_session_metadata_at,
    worker_holds_from_session_metadata_named,
};

use refresh::{merge_director_data_preserving_git, unfiltered_snapshot_from};
use session_metadata::{session_metadata_named, stall_session_progress_named};
use startup_prompts::stamp_trusted_factory_supervisor;
use target_seed::target_seed_staleness_warning;

#[cfg(any(test, feature = "test-support"))]
use refresh::non_closed_task_ids;
#[cfg(any(test, feature = "test-support"))]
use session_metadata::{atomic_write_session_metadata, atomic_write_session_metadata_via_temp_path};
#[cfg(any(test, feature = "test-support"))]
use target_seed::{
    DEFAULT_TARGET_SEED_MAX_AGE_SECS, TARGET_SEED_METADATA_FILE, git_head, hardlink_seed_tree,
};
#[cfg(any(test, feature = "test-support"))]
use worker_spawn::admit_worker_spawn;

pub mod branch_visibility;
pub mod delivery_evidence;
#[cfg(any(test, feature = "test-support"))]
pub mod pending_delivery_tests;
pub mod director_refresh;
mod imports;
pub mod services;
#[cfg(unix)]
pub mod handoff;
pub mod init;
pub mod merge_alert;
#[cfg(any(test, feature = "test-support"))]
pub mod merge_alert_tests;
pub mod panels_and_modes;
pub mod render_and_ops;
pub mod sidecar_and_selection;
pub mod task_dialog_load;
pub use director_refresh::{
    timed as timed_refresh_step, DeliverabilityRequest, DeliveryInputs, DeliveryRequest,
    AssignmentRead, UnreadAssignmentOutcome, resolve_unread_assignment, DirectorRefreshLoad, DirectorRefreshRequest, IdleLivenessMap,
    IdleLivenessRequest, prompt_needs_inject_read,
};
pub use branch_visibility::BranchAheadBehind;
pub use branch_visibility::truncate_branch_middle;
use branch_visibility::{
    BranchVisibilityCache, branch_for_worker_title, format_pane_title_with_branch,
};

// Re-export from cas-factory for backward compatibility
pub use cas_factory::{AutoPromptConfig, EpicState, FactoryConfig};

// Re-export scroll / click dispatch types so callers can use them without
// reaching into the private `sidecar_and_selection` submodule. Constants
// (SCROLL_*_ARROWS / SCROLL_*_SGR / SCROLL_LINES) and
// `alt_screen_wheel_bytes` / `sgr_left_click_bytes` remain reachable via this
// module's children for tests; production daemon code uses
// `FactoryApp::alt_screen_scroll_payload` and `ClickAction` +
// `sgr_left_click_bytes` for cas-7f6f Stop-click forwarding.
pub use sidecar_and_selection::{
    ClickAction, ClientGeometryMode, GrokEscAction, ScrollAction, sgr_left_click_bytes,
};

fn git_is_ancestor(repo_root: &Path, ancestor: &str, descendant: &str) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo_root)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn last_close_rejection_reason(notes: &str) -> Option<String> {
    const MARKER: &str = "Close rejected: ";
    const END: &str = ". Task parked as awaiting_merge";
    notes.lines().rev().find_map(|line| {
        let reason = line.split_once(MARKER)?.1.split_once(END)?.0.trim();
        (!reason.is_empty()).then(|| reason.to_string())
    })
}

/// Booting state for a worker that is being spawned (after prepare, before finish)
#[derive(Debug, Clone)]
pub struct PendingWorkerState {
    /// Worker name
    pub name: String,
    /// When this worker entered the pending state
    pub started_at: Instant,
    /// Whether this spawn is using worktree isolation
    pub isolate: bool,
}

/// In-memory input to the off-loop provisioner. No Git or store access is
/// required to capture this snapshot.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerSpawnContext {
    pub worker_name: String,
    pub spawn_type: String,
    isolate: bool,
    pub task_id: Option<String>,
    project_path: PathBuf,
    cas_dir: PathBuf,
    worktree_repo_root: Option<PathBuf>,
    worktree_root: Option<PathBuf>,
    epic_branch: Option<String>,
    current_epic_id: Option<String>,
    factory_session: Option<String>,
}

/// The main factory application
pub struct FactoryApp {
    /// The terminal multiplexer
    pub mux: Mux,
    /// Cassy directory for data loading
    cas_dir: PathBuf,
    /// Cached store handles (avoid re-opening on every 2s refresh)
    director_stores: Option<DirectorStores>,
    /// cas-207e: lane CI of parked deliveries by (branch, tip). A settled
    /// result is final for its tip; a pending one is re-read after a minute.
    lane_ci_pending: delivery_evidence::LaneCiCache,
    /// cas-8c4f: the supervisor's live Cassy MCP build and when it loaded,
    /// refreshed off the render path; the status bar shows it until a reload.
    pub supervisor_cassy_badge: Option<String>,
    merge_alert_retries: merge_alert::Retries,
    /// Cached full epic-status containment, keyed by delivery and target tips.
    delivery_containment: delivery_evidence::DeliveryContainmentCache,
    /// Factory loop v2 (cas-223f): the store half of the supervisor-stall
    /// evidence for the focused epic's parked deliveries, read with each
    /// director snapshot on the read lane.
    parked_facts: delivery_evidence::ParkedFactsMap,
    /// The git half (delivery tips, lane CI, merged state), from the latest
    /// `CiStatus` job on the external lane. The stall check joins the two in
    /// memory and only looks them up.
    git_evidence: delivery_evidence::StallExternalEvidence,
    /// cas-3b16: the session metadata the supervisor-stall check reads, from
    /// the latest director snapshot job (never read on the loop).
    session_progress: SessionProgressRead,
    /// The supervisor-stall tracker this process last computed. Only this
    /// daemon writes it, and its write lands off the loop, so a snapshot read
    /// before the write lands must not roll it back.
    supervisor_stall_tracker: Option<crate::factory::director::SupervisorStallTracker>,
    /// A changed tracker waiting to be written to the session metadata
    /// ([`Self::take_supervisor_stall_write`]).
    pending_supervisor_stall_write:
        Option<(PathBuf, crate::factory::director::SupervisorStallTracker)>,
    /// cas-4491f: the session's epic focus as the latest snapshot job read
    /// it (`None` before the first one).
    session_focus: Option<SessionEpicFocus>,
    /// cas-4491f: non-live worker panes whose teardown requests wait to be
    /// queued off the loop ([`Self::take_phantom_teardowns`]).
    pending_phantom_teardowns: Vec<PhantomWorkerTarget>,
    /// cas-5e72: the daemon writes session metadata (the epic focus, a
    /// removed worker's hold) off the loop. Set, a focus change only records
    /// its write ([`Self::take_epic_focus_write`]) and a hold clear goes to
    /// the store worker; unset, both write in place.
    deferred_session_metadata_writes: bool,
    /// The latest epic-focus write not yet handed off: `(metadata path,
    /// focused epic or None to clear)`. A later change replaces an earlier
    /// one, so the last focus wins.
    pending_epic_focus_write: Option<(PathBuf, Option<String>)>,
    /// Actual pane roster last handed to the off-loop session writer.
    last_worker_roster_write: Option<Vec<(String, Option<u32>)>>,
    /// Director panel data. **Mutated in place** by
    /// `filter_director_agents_to_current_session()` on every `db_changed`
    /// tick — scoped to the currently-tracked epic for TUI display purposes.
    /// Do NOT feed this to `DirectorEventDetector::detect_changes` (see
    /// `unfiltered_director_data`).
    director_data: DirectorData,
    /// Canonical, NEVER-epic-filtered snapshot of the same load that seeds
    /// `director_data`. Refreshed alongside `director_data` on every
    /// `db_changed` tick but never mutated by the epic-scoping filter.
    ///
    /// Exists because `filter_director_agents_to_current_session` mutates
    /// `director_data` in place, and on a subsequent tick where `db_changed`
    /// is false (nothing changed in the DB) but `git_due` is true,
    /// `director_data` is NOT reloaded — it stays as the FILTERED leftover
    /// from the last `db_changed` tick. Feeding that stale-filtered snapshot
    /// into `detect_changes` makes every task belonging to a
    /// currently-untracked epic (a second epic being worked concurrently in
    /// the same session) look like it "disappeared from active sets",
    /// firing a fabricated `TaskCompleted` — the director broadcasts "has
    /// closed task X" for a task that never closed (cas-dbbe). Change
    /// detection and the `TaskCompleted` render-time safety net
    /// (`generate_prompt`, cas-6aaf) must always read the true, unfiltered
    /// task state via this field instead.
    unfiltered_director_data: DirectorData,
    /// Wall-clock instant `director_data` was last actually read from the task
    /// store (cas-ae6d / GH #100).
    ///
    /// `director_data` is only reloaded on a `db_changed` tick, so "now" is not
    /// a safe stand-in for its age. Notices that assert an ABSENCE — "no
    /// dispatchable tasks" — quote this instant so the claim is attributable to
    /// a real read instead of to render time.
    director_data_loaded_at: chrono::DateTime<chrono::Utc>,
    /// Current input mode
    pub input_mode: InputMode,
    /// Buffer for inject mode text input
    pub inject_buffer: String,
    /// Target pane for injection
    pub inject_target: Option<String>,
    /// Show help overlay
    pub show_help: bool,
    /// Show file changes dialog
    pub show_changes_dialog: bool,
    /// Selected file for changes dialog (source_path, file_path, source_name, agent_name)
    pub changes_dialog_file: Option<(PathBuf, String, String, Option<String>)>,
    /// Scroll offset for changes dialog diff
    pub changes_dialog_scroll: u16,
    /// Cached diff lines for changes dialog
    pub changes_dialog_diff: Vec<DiffLine>,
    /// Show task detail dialog
    pub show_task_dialog: bool,
    /// Selected task ID for task dialog
    pub task_dialog_id: Option<String>,
    /// Off-thread read of the dialog's task (GH #1165): the renderer never
    /// touches the store.
    pub task_dialog_load: task_dialog_load::TaskDialogLoad,
    /// Scroll offset for task dialog
    pub task_dialog_scroll: u16,
    /// Max scroll offset for task dialog (computed during render)
    pub task_dialog_max_scroll: u16,
    /// Show reminder detail dialog
    pub show_reminder_dialog: bool,
    /// Selected reminder index for reminder dialog
    pub reminder_dialog_idx: Option<usize>,
    /// Scroll offset for reminder dialog
    pub reminder_dialog_scroll: u16,
    /// Show terminal dialog (interactive shell)
    pub show_terminal_dialog: bool,
    /// Name of the shell pane in the mux
    pub terminal_pane_name: Option<String>,
    /// Show feedback dialog
    pub show_feedback_dialog: bool,
    /// Current feedback category
    pub feedback_category: super::input::FeedbackCategory,
    /// Feedback text buffer
    pub feedback_buffer: String,
    /// Last Cassy data refresh time
    last_refresh: Instant,
    /// Refresh interval for Cassy data
    refresh_interval: Duration,
    /// Last observed Cassy DB file fingerprint used for cheap change detection
    last_db_fingerprint: Option<CasDbFingerprint>,
    /// Last git refresh time
    last_git_refresh: Instant,
    /// Interval for expensive git refresh operations
    git_refresh_interval: Duration,
    /// Whether any client renders this factory. Git status and branch labels
    /// feed only rendered panels, so a headless daemon spawns no git for them.
    pub viewers_attached: bool,
    /// Cached branch labels and epic ahead/behind status for render paths.
    branch_visibility: BranchVisibilityCache,
    /// Theme for rendering
    theme: ActiveTheme,
    /// Worker names (for reference)
    worker_names: Vec<String>,
    /// Supervisor name (for reference)
    supervisor_name: String,
    worker_host: bool,
    /// Factory session name (for prompt queue isolation)
    factory_session: Option<String>,
    /// Factory session creation timestamp for elapsed-time display.
    session_created_at: Option<DateTime<Utc>>,
    /// Silence threshold before supervisor-owned forward motion becomes a stall.
    supervisor_stall_after_secs: u64,
    /// Supervisor CLI mode (claude/codex)
    supervisor_cli: cas_mux::SupervisorCli,
    /// Worker CLI mode (claude/codex)
    worker_cli: cas_mux::SupervisorCli,
    /// Error message to display (cleared on next key or after timeout)
    pub error_message: Option<String>,
    /// Number of workers currently being spawned (for loading indicator)
    pub spawning_count: usize,
    /// SELECT mode: client has disabled mouse capture so native terminal
    /// text selection works. Set via F10 toggle on the client.
    pub select_mode: bool,
    /// The daemon watchdog's status-line badge, `slow: <lane>/<step> <n> ms`
    /// or `wedged: <lane>/<step> for <n> s` (cas-6931).
    pub loop_health: Option<String>,
    /// Workers currently in the spawning pipeline (after prepare, before finish).
    /// These appear as booting panes in the layout.
    pub pending_workers: Vec<PendingWorkerState>,
    /// When the error message was set (for auto-dismiss)
    error_set_at: Option<Instant>,
    /// Sidebar collapsed state
    pub sidecar_collapsed: bool,
    /// Worktree manager for worker isolation (None if worktrees disabled)
    worktree_manager: Option<WorktreeManager>,
    /// cas-58a3 review H1: retired workers whose reap or worktree cleanup
    /// have not been applied yet. Their names stay reserved, so a respawn
    /// never reuses the cgroup scope or worktree the late cleanup acts on.
    crash_cleanups_pending: std::collections::HashMap<String, usize>,
    /// Target retirement and worktree removal run independently of control and delivery.
    /// Names remain reserved until these results have been applied.
    worktree_cleanup_jobs: Vec<render_and_ops::epic_workers::WorkerCleanupJob>,
    /// Modification time of the cleanup queue as of the last pass that left
    /// nothing to retry. An unchanged queue is not reopened on the next tick.
    worker_cleanup_queue_settled: Option<std::time::SystemTime>,
    /// Index of the currently selected worker tab (0-based, used in tabbed mode)
    pub selected_worker_tab: usize,
    /// Use tabbed worker view instead of side-by-side (config preference)
    tabbed_workers: bool,
    /// Actual tabbed mode active (accounts for auto-switch due to space constraints)
    is_tabbed: bool,
    /// Custom layout percentages (None = use defaults)
    pub layout_sizes: Option<LayoutSizes>,
    /// Spatial grid for pane navigation (rebuilt on layout change)
    pane_grid: PaneGrid,
    /// Currently selected pane in pane select mode
    selected_pane: Option<String>,
    /// Event detector for Cassy state changes
    event_detector: DirectorEventDetector,
    /// Notification manager
    notifier: Notifier,
    /// Current epic state
    epic_state: EpicState,
    /// Explicit current epic ID — set when supervisor creates/starts an epic.
    /// Takes priority over passive scanning in detect_epic_state().
    current_epic_id: Option<String>,
    /// Source of the current epic focus. Renderers stay source-blind; this is
    /// used while resolving focus so only inference-derived epics are gated.
    current_epic_source: Option<EpicFocusSource>,
    /// Sidecar panel focus
    pub sidecar_focus: SidecarFocus,
    /// Sidecar panel scroll/collapse state
    pub panels: super::director::PanelRegistry,
    /// Panel areas for click detection (updated during render)
    panel_areas: PanelAreas,
    /// Current view mode for the sidecar
    pub view_mode: ViewMode,
    /// Scroll offset for detail views
    detail_scroll: u16,
    /// Agent filter (None = show all)
    pub agent_filter: Option<String>,
    /// Cached diff content for FileDiff view (used by search)
    diff_cache: Vec<DiffLine>,
    /// Scroll offset for diff view (legacy, used by search jump)
    diff_scroll: u16,
    /// Parsed diff metadata for DiffWidget rendering
    diff_metadata: Option<cas_diffs::FileDiffMetadata>,
    /// Syntax highlighter for diff rendering
    syntax_highlighter: cas_diffs::highlight::SyntaxHighlighter,
    /// Scroll/hunk navigation state for DiffWidget
    diff_view_state: cas_diffs::widget::DiffViewState,
    /// Diff display style (unified vs split)
    diff_display_style: cas_diffs::iter::DiffStyle,
    /// Inline diff highlighting mode
    diff_inline_mode: cas_diffs::LineDiffType,
    /// Whether to show line numbers in diff view
    diff_show_line_numbers: bool,
    /// Expanded hunk regions (for expanding collapsed context)
    diff_expanded_hunks: std::collections::HashMap<usize, cas_diffs::iter::HunkExpansionRegion>,
    /// Whether all collapsed regions are expanded
    diff_expand_all: bool,
    /// Whether diff search input mode is active
    diff_search_mode: bool,
    /// Current diff search query
    diff_search_query: String,
    /// Line indices that match the search query
    diff_search_matches: Vec<usize>,
    /// Current match index (for n/N navigation)
    diff_search_current: usize,
    /// Collapsed epic IDs (epics whose subtasks are hidden)
    collapsed_epics: HashSet<String>,
    /// Collapsed directory paths in changes panel
    collapsed_dirs: HashSet<String>,
    /// Tree item types for changes panel (for scroll bounds)
    changes_item_types: Vec<TreeItemType>,
    /// Layout areas for click detection (updated during render)
    worker_tab_bar_area: Option<Rect>,
    worker_content_area: Option<Rect>,
    worker_areas: Vec<Rect>,
    supervisor_area: Option<Rect>,
    sidecar_area: Option<Rect>,
    /// Full-mode PTY content rects (bordered inners), updated by `render`.
    /// Kept separate from compact so simultaneous full+compact clients do not
    /// clobber each other (cas-7f6f).
    full_pty_content_areas: HashMap<String, Rect>,
    /// Compact-mode PTY content rects (borderless supervisor content), updated
    /// by `render_compact` only.
    compact_pty_content_areas: HashMap<String, Rect>,
    /// Panes that existed when the TUI was last drawn (cas-77f39). A pane
    /// missing from it is new, and counts as on screen until it is drawn.
    drawn_pane_ids: std::collections::HashSet<String>,
    /// Stored terminal dimensions (for daemon mode where crossterm::terminal::size() doesn't work)
    terminal_cols: u16,
    terminal_rows: u16,
    /// Auto-prompting configuration
    auto_prompt: AutoPromptConfig,
    /// Epic branch name (e.g., "epic/add-user-auth") - workers branch from this
    epic_branch: Option<String>,
    /// Whether recording is enabled for this session
    record_enabled: bool,
    /// Session ID for recordings (only set if record_enabled)
    recording_session_id: Option<String>,
    /// When recording started (for computing event timestamps)
    recording_start: Option<Instant>,
    /// Collected events during this session (for export)
    recorded_events: Vec<(Instant, DirectorEvent)>,
    /// UUID for the team lead's Claude Code session (for Teams config.json)
    lead_session_id: Option<String>,
    supervisor_boot_brief_digest: Option<[u8; 32]>,
    /// Project directory (for git operations)
    project_dir: PathBuf,
    /// Session ID to pane name mapping for interaction routing
    session_to_pane: HashMap<String, String>,
    /// Last time Ctrl+C was sent to a pane (debounce rapid repeated presses)
    pub last_interrupt_time: Option<Instant>,
    /// Top-level view mode (Panes vs Mission Control)
    pub factory_view_mode: crate::factory::renderer::FactoryViewMode,
    /// Which panel has focus in Mission Control view
    pub mc_focus: crate::factory::renderer::MissionControlFocus,
    /// Mission Control panel areas for click detection (updated during render)
    mc_workers_area: Rect,
    mc_tasks_area: Rect,
    mc_changes_area: Rect,
    mc_activity_area: Rect,
    /// Per-frame OSC 8 hyperlink metadata for the full terminal pipeline.
    full_pane_hyperlinks: HyperlinkMap,
    /// Per-frame OSC 8 hyperlink metadata for the compact terminal pipeline.
    compact_pane_hyperlinks: HyperlinkMap,
    /// cas-062b: a Commander message waits behind the operator's own
    /// unsubmitted supervisor-pane draft. The daemon clears it once the
    /// composer is clean.
    pub operator_draft_hold: bool,
    pub wake_draft_hold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CasDbFingerprint {
    db_mtime: Option<SystemTime>,
    wal_mtime: Option<SystemTime>,
}

impl CasDbFingerprint {
    fn from_cas_dir(cas_dir: &std::path::Path) -> Self {
        let db_path = cas_dir.join("cas.db");
        let wal_path = cas_dir.join("cas.db-wal");

        Self {
            db_mtime: file_mtime(&db_path),
            wal_mtime: file_mtime(&wal_path),
        }
    }
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

pub fn epic_branch_name(title: &str, epic_id: &str) -> String {
    services().epic_branch_name(title, epic_id)
}

impl FactoryApp {
    /// Set the watchdog badge; true when it changed and the frame is dirty.
    pub fn set_loop_health(&mut self, badge: Option<String>) -> bool {
        if self.loop_health == badge {
            return false;
        }
        self.loop_health = badge;
        true
    }

    /// cas-062b: the supervisor pane's one-line notice while a Commander
    /// message waits behind the operator's own unsubmitted draft.
    pub fn supervisor_draft_hold_notice(&self) -> Option<&'static str> {
        if !self.mux.pane_composer_dirty(&self.supervisor_name) {
            return None;
        }
        if self.operator_draft_hold {
            Some(" Commander message waiting: send or clear your draft ")
        } else {
            self.wake_draft_hold
                .then_some(" Supervisor updates waiting. Send or clear your draft. ")
        }
    }

    /// Name the factory session without its registration side effects
    /// (tests).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_factory_session_name_for_test(&mut self, session: &str) {
        self.factory_session = Some(session.to_string());
    }

    /// Remove a worker from the detector and its durable session hold set.
    /// This prevents a later worker that reuses the same friendly name from
    /// inheriting a hold it never received.
    /// cas-8563b: record that a pre-assigned spawn's task brief already told
    /// `worker` about `task_id`, so the director does not follow it with a
    /// duplicate `TaskAssigned` prompt.
    pub fn note_assignment_briefed(&mut self, task_id: &str, worker: &str) {
        self.event_detector.note_assignment_briefed(task_id, worker);
    }

    pub fn remove_worker_from_event_detector(&mut self, worker_name: &str) {
        let worker = worker_name.to_string();
        let known_ids = self
            .factory_session
            .as_deref()
            .map(|session| self.snapshot_agent_ids(session, std::slice::from_ref(&worker)))
            .unwrap_or_default();
        self.remove_worker_from_event_detector_with_known_ids(worker_name, &known_ids);
    }

    /// Remove a worker after its registry row may already have been deleted.
    /// `known_ids` must be captured from the session-scoped registry before
    /// shutdown; a later name-only snapshot cannot distinguish same-name
    /// workers in another factory session.
    pub fn remove_worker_from_event_detector_with_known_ids(
        &mut self,
        worker_name: &str,
        known_ids: &[String],
    ) {
        self.event_detector.remove_worker(worker_name);
        let Some(session_name) = self.factory_session.clone() else {
            return;
        };
        let path = metadata_path(&session_name);
        let worker = worker_name.to_string();
        let cas_dir = self.cas_dir().to_path_buf();
        let known_ids = known_ids.to_vec();
        let clear_hold = move || {
            if let Err(error) = persist_session_metadata_worker_hold_at(&path, &worker, false) {
                tracing::warn!(
                    worker = %worker,
                    factory_session = %session_name,
                    error = %error,
                    "failed to clear removed worker from durable hold set"
                );
            }
            cancel_worker_reminders(&cas_dir, &session_name, std::slice::from_ref(&worker), &known_ids);
        };
        // cas-5e72: a worker exit is handled inside the daemon's PTY
        // exchange; the session-metadata write runs on the store worker, in
        // order with the epic-focus writes.
        if self.deferred_session_metadata_writes {
            crate::factory::daemon::runtime::store_worker::global()
                .submit("worker hold clear", clear_hold);
        } else {
            clear_hold();
        }
    }

    /// cas-a9a7: director summaries are already filtered by
    /// `CAS_FACTORY_SESSION`, but `agent_id_to_name` has no session field.
    /// Only trust cached IDs when that load scope still matches this app's
    /// session, and read the scoped agent rows rather than matching the map by
    /// name across sessions.
    fn snapshot_agent_ids(&self, session_name: &str, workers: &[String]) -> Vec<String> {
        if self.factory_session.as_deref() != Some(session_name)
            || std::env::var("CAS_FACTORY_SESSION").ok().as_deref() != Some(session_name)
        {
            return Vec::new();
        }
        self.unfiltered_director_data
            .agents
            .iter()
            .filter(|agent| workers.contains(&agent.name))
            .map(|agent| agent.id.clone())
            .collect()
    }

    /// A session shutdown ends every worker wait before agents are unregistered.
    pub fn cancel_worker_reminders_at_shutdown(&self, session_name: &str) {
        let workers = self.worker_names.clone();
        cancel_worker_reminders(
            self.cas_dir(),
            session_name,
            &workers,
            &self.snapshot_agent_ids(session_name, &workers),
        );
    }

    /// Get the focused pane kind
    pub fn focused_kind(&self) -> Option<&PaneKind> {
        self.mux.focused().map(|p| p.kind())
    }

    /// Check if the supervisor pane is focused
    pub fn focused_is_supervisor(&self) -> bool {
        matches!(self.focused_kind(), Some(PaneKind::Supervisor))
    }

    /// Check if a worker pane is focused
    pub fn focused_is_worker(&self) -> bool {
        matches!(self.focused_kind(), Some(PaneKind::Worker))
    }

    /// Check if the focused pane accepts keyboard input
    ///
    /// Supervisor and worker panes accept keyboard input.
    pub fn focused_accepts_input(&self) -> bool {
        matches!(
            self.focused_kind(),
            Some(PaneKind::Supervisor | PaneKind::Worker | PaneKind::Shell)
        )
    }

    pub fn focused_pane_branch(&self) -> Option<String> {
        let pane = self.mux.focused()?;
        match pane.kind() {
            PaneKind::Supervisor => self.branch_visibility.branch_for_path(&self.project_dir),
            PaneKind::Worker => {
                let path = self
                    .worktree_manager
                    .as_ref()
                    .map(|manager| manager.worktree_path_for_worker(pane.id()));
                let path = path.as_deref().unwrap_or(&self.project_dir);
                self.branch_visibility.branch_for_path(path)
            }
            PaneKind::Director | PaneKind::Shell => None,
        }
    }

    pub fn focused_epic_branch_status(&self) -> Option<BranchAheadBehind> {
        let epic_id = self.current_epic_id.as_deref()?;
        self.branch_visibility.epic_ahead_behind(epic_id)
    }

    fn refresh_branch_visibility_cache(&mut self) {
        if !self.viewers_attached {
            return;
        }
        let worker_paths: Vec<(String, PathBuf)> = self
            .worktree_manager
            .as_ref()
            .map(|manager| manager.worker_cwds().into_iter().collect())
            .unwrap_or_default();
        let epic_branches = self.branch_visible_epics_for_ahead_behind();

        self.branch_visibility.refresh(
            &self.project_dir,
            &worker_paths,
            &epic_branches,
            Instant::now(),
        );
        self.sync_worker_pane_branch_titles();
    }

    fn branch_visible_epics_for_ahead_behind(&self) -> Vec<(String, String)> {
        let mut visible_epic_ids: HashSet<String> = self
            .current_epic_id
            .iter()
            .cloned()
            .chain(
                self.director_data
                    .ready_tasks
                    .iter()
                    .chain(self.director_data.in_progress_tasks.iter())
                    .filter_map(|task| task.epic.clone()),
            )
            .collect();

        self.director_data
            .epic_tasks
            .iter()
            .filter(|epic| visible_epic_ids.remove(&epic.id))
            .filter_map(|epic| {
                epic.branch
                    .as_ref()
                    .map(|branch| (epic.id.clone(), branch.clone()))
            })
            .collect()
    }

    pub fn sync_worker_pane_branch_titles(&mut self) {
        let worker_branches: HashMap<String, Option<String>> = self
            .worker_names
            .iter()
            .map(|worker| {
                let worktree_path = self
                    .worktree_manager
                    .as_ref()
                    .map(|manager| manager.worktree_path_for_worker(worker));
                let branch = branch_for_worker_title(
                    &self.branch_visibility,
                    worktree_path.as_deref(),
                    &self.project_dir,
                );
                (worker.clone(), branch)
            })
            .collect();

        for pane in self.mux.panes_mut() {
            if *pane.kind() == PaneKind::Worker {
                let branch = worker_branches
                    .get(pane.id())
                    .and_then(|branch| branch.as_deref());
                pane.set_title(format_pane_title_with_branch(pane.id(), branch));
            }
        }
    }

    /// Get all worker names for layout (real + pending booting workers)
    pub fn layout_worker_names(&self) -> Vec<String> {
        let mut names = self.worker_names.clone();
        for pw in &self.pending_workers {
            if !names.contains(&pw.name) {
                names.push(pw.name.clone());
            }
        }
        names
    }

    /// Check if a worker name is pending (still booting)
    pub fn is_pending_worker(&self, name: &str) -> bool {
        self.pending_workers.iter().any(|pw| pw.name == name)
    }

    /// Add a worker to the pending set (called after prepare_worker_spawn succeeds)
    pub fn add_pending_worker(&mut self, name: String, isolate: bool) {
        self.pending_workers.push(PendingWorkerState {
            name,
            started_at: Instant::now(),
            isolate,
        });
        // Rebuild pane grid is NOT needed — pending workers are not navigable
        // But we do need to sync layout sizes so the boot pane gets space
        let _ = self.sync_pane_sizes();
    }

    /// Remove a worker from the pending set (called on spawn success or failure)
    pub fn remove_pending_worker(&mut self, name: &str) {
        self.pending_workers.retain(|pw| pw.name != name);
    }

    /// Get worker names
    pub fn worker_names(&self) -> &[String] {
        &self.worker_names
    }

    /// Get the number of active workers
    pub fn worker_count(&self) -> usize {
        self.worker_names.len()
    }

    /// Select a worker tab by index (0-based)
    ///
    /// Returns true if the selection changed.
    pub fn select_worker_tab(&mut self, index: usize) -> bool {
        let total = self.layout_worker_names().len();
        if index < total && index != self.selected_worker_tab {
            self.selected_worker_tab = index;
            true
        } else {
            false
        }
    }

    /// Select a worker tab by 1-based number (for keyboard shortcuts)
    ///
    /// Returns true if the selection changed.
    pub fn select_worker_by_number(&mut self, number: usize) -> bool {
        let total = self.layout_worker_names().len();
        if number > 0 && number <= total {
            self.select_worker_tab(number - 1)
        } else {
            false
        }
    }

    /// Get the currently selected worker name
    pub fn selected_worker(&self) -> Option<&str> {
        self.worker_names
            .get(self.selected_worker_tab)
            .map(|s| s.as_str())
    }

    /// Ensure selected_worker_tab is valid after workers change
    fn clamp_selected_worker_tab(&mut self) {
        let total = self.layout_worker_names().len();
        if total > 0 && self.selected_worker_tab >= total {
            self.selected_worker_tab = total - 1;
        }
    }

    /// Get supervisor name
    pub fn is_worker_host(&self) -> bool { self.worker_host }

    pub fn supervisor_name(&self) -> &str {
        &self.supervisor_name
    }

    /// The launch profile and cwd used to diagnose a Codex registration timeout.
    pub fn worker_codex_trust_paths(&self, target: &str) -> Option<(PathBuf, PathBuf)> {
        if self.harness_for(target) != cas_mux::SupervisorCli::Codex {
            return None;
        }
        let home = self
            .mux
            .effective_worker_spec(target, None)
            .config_dir
            .filter(|home| !home.trim().is_empty())
            .map(PathBuf::from)
            .or_else(cas_pty::codex_home)?;
        let cwd = self
            .worktree_manager
            .as_ref()
            .and_then(|manager| manager.get_worker(target))
            .map(|worker| worker.path.clone())
            .unwrap_or_else(|| self.project_dir.clone());
        Some((home.join("config.toml"), cwd))
    }

    /// Resolve a delivery target name to the harness (CLI) it is running.
    ///
    /// This is the source of truth for *recipient-aware* message routing
    /// (cas-b68a): the daemon must decide whether to deliver via the Claude
    /// agent-teams inbox or via a direct PTY write based on the **recipient's**
    /// harness, not the supervisor's mode.
    ///
    /// - The logical name `"supervisor"` and the supervisor's pane name both
    ///   resolve to the supervisor's CLI.
    /// - Any other name is treated as a worker and resolved through the mux's
    ///   per-worker spec registry (`effective_worker_spec`), which falls back to
    ///   the Mux-wide default for unknown names.
    pub fn harness_for(&self, target: &str) -> cas_mux::SupervisorCli {
        if target == "supervisor" || target == self.supervisor_name {
            self.supervisor_cli
        } else {
            self.mux.effective_worker_spec(target, None).cli
        }
    }

    /// Get factory session name (for prompt queue isolation)
    pub fn factory_session(&self) -> Option<&str> {
        self.factory_session.as_deref()
    }

    /// Set factory session name
    pub fn set_factory_session(&mut self, name: String) {
        self.session_created_at = std::fs::read_to_string(metadata_path(&name))
            .ok()
            .and_then(|json| serde_json::from_str::<SessionMetadata>(&json).ok())
            .and_then(|metadata| {
                DateTime::parse_from_rfc3339(&metadata.created_at)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
            });
        if let Some(supervisor_session_id) = self
            .mux
            .get(&self.supervisor_name)
            .and_then(|pane| pane.harness_session_id())
        {
            match crate::store::open_agent_store(&self.cas_dir) {
                Ok(agent_store) => {
                    if let Err(error) = stamp_trusted_factory_supervisor(
                        &self.cas_dir,
                        agent_store.as_ref(),
                        &supervisor_session_id,
                        &self.supervisor_name,
                        &name,
                    ) {
                        tracing::error!(
                            supervisor = %self.supervisor_name,
                            session_id = %supervisor_session_id,
                            factory_session = %name,
                            error = %error,
                            "failed to stamp trusted factory supervisor identity"
                        );
                    }
                }
                Err(error) => tracing::error!(
                    supervisor = %self.supervisor_name,
                    session_id = %supervisor_session_id,
                    factory_session = %name,
                    error = %error,
                    "failed to open agent store for trusted supervisor identity"
                ),
            }
        } else if !self.worker_host {
            tracing::error!(
                supervisor = %self.supervisor_name,
                factory_session = %name,
                "factory supervisor pane has no harness session id to stamp"
            );
        }

        self.factory_session = Some(name);
        self.apply_session_metadata_worker_holds();
        for worker in self.worker_names.clone() {
            self.track_worker_process_group(&worker);
        }
    }

    /// Persist the process-group boundary created by the worker pane spawn.
    pub fn track_worker_process_group(&self, worker_name: &str) {
        let Some(factory_session) = self.factory_session.as_deref() else {
            return;
        };
        let Some(pgid) = self.mux.pane_process_group_id(worker_name) else {
            tracing::warn!(
                worker = %worker_name,
                "worker pane has no process group id to track"
            );
            return;
        };
        // cas-99f5 (GH #86): contain first, record second — the durable record
        // must name the scope that already holds the worker, so a teardown by a
        // later process (or after a daemon crash) can find and kill it.
        let cgroup =
            crate::factory::process_groups::contain_worker(worker_name, factory_session, pgid);
        if let Err(error) = crate::factory::process_groups::track_contained(
            self.cas_dir(),
            worker_name,
            factory_session,
            pgid,
            cgroup,
        ) {
            tracing::warn!(
                worker = %worker_name,
                pgid,
                error = %error,
                "failed to persist worker process-group ownership"
            );
        }
    }

    /// Drop a process-group record only after the group is confirmed gone.
    ///
    /// A survivor intentionally remains registered for `gc_report` rather
    /// than being silently forgotten.
    pub async fn untrack_worker_process_group_if_gone(&self, pgid: u32) {
        let record = crate::factory::process_groups::list(self.cas_dir())
            .unwrap_or_default()
            .into_iter()
            .find(|record| record.pgid == pgid);
        let Some(record) = record else {
            return;
        };
        // cas-99f5 (GH #86): `shutdown_workers` and session end reach this
        // after killpg has already run. killpg cannot touch descendants that
        // left the process group (Node's `detached: true` dev servers), so the
        // cgroup scope is torn down here too — and it reports what it reaped.
        crate::factory::process_groups::reap_cgroup_scope(&record);
        for _ in 0..20 {
            if !crate::factory::process_groups::is_live(&record) {
                if let Err(error) =
                    crate::factory::process_groups::untrack(self.cas_dir(), pgid)
                {
                    tracing::warn!(
                        pgid,
                        error = %error,
                        "failed to remove terminated worker process-group record"
                    );
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        tracing::warn!(
            pgid,
            worker = %record.worker_name,
            "worker process group survived teardown; retaining record for gc_report"
        );
    }

    /// Get the worktree manager (if worktrees are enabled)
    pub fn worktree_manager(&self) -> Option<&WorktreeManager> {
        self.worktree_manager.as_ref()
    }

    /// Get the worktree manager mutably (if worktrees are enabled)
    pub fn worktree_manager_mut(&mut self) -> Option<&mut WorktreeManager> {
        self.worktree_manager.as_mut()
    }

    /// Check if worktree-based isolation is enabled
    pub fn worktrees_enabled(&self) -> bool {
        self.worktree_manager.is_some()
    }

    /// Get the lead session ID (UUID for Teams config.json)
    pub fn lead_session_id(&self) -> Option<&str> {
        self.lead_session_id.as_deref()
    }

    /// Launch the supervisor under `cli` (tests: a Codex supervisor).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_supervisor_cli_for_test(&mut self, cli: cas_mux::SupervisorCli) {
        self.supervisor_cli = cli;
    }

    /// Get the Cassy directory path
    pub fn cas_dir(&self) -> &std::path::Path {
        &self.cas_dir
    }

    /// Get the theme
    pub fn theme(&self) -> &ActiveTheme {
        &self.theme
    }

    /// Get the notifier
    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    /// Send notifications for detected events
    pub fn notify_events(&self, events: &[DirectorEvent]) {
        for event in events {
            self.notifier.notify_event(event);
        }
    }

    /// Set an error message (auto-dismisses after 5 seconds)
    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.error_message = Some(msg.into());
        self.error_set_at = Some(Instant::now());
    }

    /// Clear the error message
    pub fn clear_error(&mut self) {
        self.error_message = None;
        self.error_set_at = None;
    }

    /// Check if error should be auto-dismissed (after 5 seconds)
    pub fn check_error_timeout(&mut self) {
        if let Some(set_at) = self.error_set_at {
            if set_at.elapsed() >= Duration::from_secs(5) {
                self.clear_error();
            }
        }
    }

    /// Toggle between Panes and MissionControl factory view modes.
    pub fn toggle_factory_view_mode(&mut self) {
        use crate::factory::renderer::FactoryViewMode;
        self.factory_view_mode = match self.factory_view_mode {
            FactoryViewMode::Panes => FactoryViewMode::MissionControl,
            FactoryViewMode::MissionControl => FactoryViewMode::Panes,
        };
    }

    /// Toggle sidebar collapsed state
    pub fn toggle_sidecar_collapsed(&mut self) {
        self.sidecar_collapsed = !self.sidecar_collapsed;
        // Recalculate PTY dimensions to match new layout
        let _ = self.handle_resize(self.terminal_cols, self.terminal_rows);
    }

    /// Handle resize event
    pub fn handle_resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()> {
        // Store terminal dimensions
        self.terminal_cols = cols;
        self.terminal_rows = rows;

        // Resize every real pane (supervisor and workers) to exactly the inner
        // content rect the render path draws it into. Pending workers are part
        // of the layout but have no PTY.
        for (name, (pane_cols, pane_rows)) in self.dashboard_pane_allocation() {
            if let Some(pane) = self.mux.get_mut(&name) {
                let _ = pane.resize(pane_rows, pane_cols);
            }
        }

        Ok(())
    }

    /// The `(cols, rows)` the local dashboard layout allocates to each real
    /// pane right now: the bordered inner rect of its slot in the current
    /// layout (terminal size, real and pending workers, tabbed mode, sidecar
    /// state, custom split sizes).
    ///
    /// This is computed from live layout state on every call, never cached.
    /// The daemon's pane-size reconciliation reads it to decide a pane's PTY
    /// geometry; a snapshot taken at the last terminal resize went stale as
    /// soon as workers spawned, and the next viewer attach re-applied the
    /// zero-worker supervisor width, so Claude laid out for 177 columns in a
    /// 74-column pane (cas-06a2).
    pub fn dashboard_pane_allocation(&self) -> Vec<(String, (u16, u16))> {
        // Include pending workers in layout so boot panes get space
        let all_names = self.layout_worker_names();

        // Must reserve the same identity-header rows as the render path,
        // otherwise PTYs are sized taller than the visible pane area.
        let area = Rect::new(0, 0, self.terminal_cols, self.terminal_rows);
        let layout = FactoryLayout::calculate_from_names_with_header_rows(
            area,
            &all_names,
            self.tabbed_workers,
            self.sidecar_collapsed,
            self.layout_sizes,
            Self::identity_header_rows(area),
        );
        let inner = |r: Rect| (r.width.saturating_sub(2), r.height.saturating_sub(2));

        let mut sizes = Vec::with_capacity(self.worker_names.len() + 1);
        sizes.push((self.supervisor_name.clone(), inner(layout.supervisor_area)));

        // Only REAL worker panes (pending workers have no PTY)
        if layout.is_tabbed {
            // Tabbed mode: all workers share the same viewport size
            if let Some(content_area) = layout.worker_content {
                for name in &self.worker_names {
                    sizes.push((name.clone(), inner(content_area)));
                }
            }
        } else {
            // Side-by-side mode: find each real worker's index in the combined list
            for name in &self.worker_names {
                if let Some(idx) = all_names.iter().position(|n| n == name) {
                    if let Some(worker_area) = layout.worker_areas.get(idx) {
                        sizes.push((name.clone(), inner(*worker_area)));
                    }
                }
            }
        }
        sizes
    }

    /// The `(cols, rows)` the local dashboard layout allocates to `pane_id`
    /// right now, or `None` if the pane has no slot in the layout.
    pub fn dashboard_pane_size(&self, pane_id: &str) -> Option<(u16, u16)> {
        self.dashboard_pane_allocation()
            .into_iter()
            .find(|(name, _)| name == pane_id)
            .map(|(_, size)| size)
    }

    /// Sync pane sizes with current terminal dimensions
    ///
    /// In daemon mode, crossterm::terminal::size() returns a default (80x24) instead
    /// of failing, so we prefer stored dimensions if they're set to something reasonable.
    pub fn sync_pane_sizes(&mut self) -> anyhow::Result<()> {
        // Use stored dimensions if they're set (indicates daemon mode with client-provided size)
        // Only fall back to crossterm if stored dimensions are at default (120x40)
        let (cols, rows) = if self.terminal_cols > 120 || self.terminal_rows > 40 {
            // We have real dimensions from a client resize event
            (self.terminal_cols, self.terminal_rows)
        } else {
            // Try crossterm, but validate the result
            match crossterm::terminal::size() {
                Ok((c, r)) if c > 80 || r > 24 => (c, r),
                _ => (self.terminal_cols, self.terminal_rows),
            }
        };
        tracing::info!(
            "sync_pane_sizes: using {}x{} (stored: {}x{})",
            cols,
            rows,
            self.terminal_cols,
            self.terminal_rows
        );
        self.handle_resize(cols, rows)
    }
}

/// The terminal a daemon lays its panes out in before any client reports one.
/// Without a terminal, crossterm's `size()` asks `tput`, whose 80x24 left a
/// Codex supervisor beside one worker 22 columns: too narrow for its empty
/// prompt to be read (cas-47995).
pub const HEADLESS_TERMINAL: (u16, u16) = (200, 50);

/// The real terminal's `(cols, rows)`, or [`HEADLESS_TERMINAL`] when there is none.
pub fn boot_terminal_size() -> (u16, u16) {
    crossterm::terminal::window_size().ok()
        .filter(|size| size.columns > 0 && size.rows > 0)
        .map_or(HEADLESS_TERMINAL, |size| (size.columns, size.rows))
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use std::collections::HashMap;

    use crate::test_env_guard::TestEnvGuard;
    use cas_factory::{EpicState, FileChangeInfo, GitFileStatus, SourceChangesInfo, TaskSummary};
    use cas_types::{Entry, Priority, Task, TaskStatus, TaskType};

    use super::{
        DirectorData, DirectorEvent, merge_director_data_preserving_git, non_closed_task_ids,
        queue_codex_worker_intro_prompt, queue_supervisor_intro_prompt,
        queue_supervisor_restart_prompt, stamp_trusted_factory_supervisor,
    };

    // app-test #[test]
    pub fn trusted_factory_spawn_stamps_existing_standard_session_as_supervisor() {
        use crate::store::open_agent_store;
        use crate::types::{Agent, AgentRole};

        let temp = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = open_agent_store(&cas_root).unwrap();
        let mut standard = Agent::new("spawned-session".to_string(), "wise-viper-85".to_string());
        standard.pid = Some(4242);
        standard.machine_id = Some("host".to_string());
        standard.metadata.insert("ppid_starttime".to_string(), "7".to_string());
        store.register(&standard).unwrap();

        stamp_trusted_factory_supervisor(
            &cas_root,
            store.as_ref(),
            "spawned-session",
            "wise-viper-85",
            "factory-live",
        )
        .unwrap();

        let stamped = store.get("spawned-session").unwrap();
        assert_eq!(stamped.role, AgentRole::Supervisor);
        assert_eq!(stamped.factory_session.as_deref(), Some("factory-live"));
        // cas-7a27: the session's own start wrote these; the stamp keeps them.
        assert_eq!((stamped.pid, stamped.machine_id.as_deref()), (Some(4242), Some("host")));
        assert_eq!(stamped.metadata.get("ppid_starttime").map(String::as_str), Some("7"));

        // MCP eager auto-registration later uses register() for the same id;
        // the store must retain the trusted role instead of reverting it to
        // AgentRole::Standard.
        let reregistered = Agent::new("spawned-session".to_string(), "wise-viper-85".to_string());
        store.register(&reregistered).unwrap();
        assert_eq!(
            store.get("spawned-session").unwrap().role,
            AgentRole::Supervisor
        );

        // cas-7a27: a factory re-exec stamps again after the session ended.
        // The stamp names a supervisor; it never brings an ended one back.
        let mut ended = store.get("spawned-session").unwrap();
        ended.status = crate::types::AgentStatus::Shutdown;
        store.update(&ended).unwrap();
        stamp_trusted_factory_supervisor(
            &cas_root,
            store.as_ref(),
            "spawned-session",
            "wise-viper-85",
            "factory-next",
        )
        .unwrap();
        let after = store.get("spawned-session").unwrap();
        assert_eq!(after.status, crate::types::AgentStatus::Shutdown);
        assert_eq!(after.factory_session, ended.factory_session);

        // Nor after the ended session's row was deleted.
        store.unregister("spawned-session").unwrap();
        stamp_trusted_factory_supervisor(
            &cas_root,
            store.as_ref(),
            "spawned-session",
            "wise-viper-85",
            "factory-next",
        )
        .unwrap();
        assert!(store.get("spawned-session").is_err());
    }

    /// cas-0263: the Claude launch surface is the queued intro prompt (Claude has
    /// no --rules/developer_instructions flag). This drives the ACTUAL enqueue
    /// path and proves the queued prompt carries the full canonical role
    /// contract — the Claude supervisor previously got nothing here, the worker
    /// only a skill pointer.
    // app-test #[test]
    pub fn test_claude_intro_prompts_carry_full_role_contract() {
        use crate::store::detect::open_prompt_queue_store;

        let tmp = tempfile::tempdir().unwrap();
        let cas_dir = tmp.path();

        queue_supervisor_intro_prompt(
            cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &["worker-a".to_string()],
            None,
            None,
        );
        queue_codex_worker_intro_prompt(cas_dir, "worker-a", cas_mux::SupervisorCli::Claude);
        // cas-131a: an over-budget startup row leaves the inline hook path
        // (the quiet-factory soak doubled its idle passes). The largest plain
        // row is a restart naming a default factory's 8 longest worker names.
        let names: Vec<String> = (90..98).map(|n| format!("watchful-cardinal-{n}")).collect();
        queue_supervisor_restart_prompt(cas_dir, "sup-next", cas_mux::SupervisorCli::Claude, &names, "s2", "f1");

        let queue = open_prompt_queue_store(cas_dir).unwrap();

        let sup = queue.peek_for_targets(&["sup"], None, 10).unwrap();
        assert_eq!(
            sup.len(),
            1,
            "Claude supervisor must receive a launch intro"
        );
        assert!(sup[0].prompt.starts_with(&cas_mux::claude_supervisor_contract("worker-a")));
        let restart = &queue.peek_for_targets(&["sup-next"], None, 10).unwrap()[0].prompt;
        let shown = restart.split("\n\n<cas-session-start-fallback>").next().unwrap();
        let framed = format!("[cas #1234567 agent-authored 120s first] [12:00 PM ET]\n{shown}");
        assert!(cas_store::fits_hook_surface(&framed), "{} chars", framed.chars().count());

        let wrk = queue.peek_for_targets(&["worker-a"], None, 10).unwrap();
        assert_eq!(wrk.len(), 1, "Claude worker must receive a launch intro");
        assert_eq!(wrk[0].prompt, cas_mux::claude_worker_contract("worker-a"));
    }

    // app-test #[test]
    pub fn supervisor_intro_is_idempotent_for_a_factory_session() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        for _ in 0..2 {
            queue_supervisor_intro_prompt(
                &cas_dir,
                "sup",
                cas_mux::SupervisorCli::Codex,
                &[],
                Some("session-9568"),
                Some("factory-9568"),
            );
        }

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["sup"], Some("factory-9568"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1, "same startup session must enqueue once");
    }

    /// cas-2085 / GH #290: Claude 2.1.231 did not dispatch SessionStart for a
    /// live factory supervisor even though its custom config dir and per-team
    /// `--settings` file both contained the hook. The guaranteed launch-time
    /// intro prompt must therefore carry the context bundle as a fallback.
    // app-test #[test]
    pub fn claude_custom_config_supervisor_intro_carries_context_fallback() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir, open_store};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let custom_config = project.path().join(".claude-support@example.test");
        let _guard = TestEnvGuard::with_vars(&[(
            "CLAUDE_CONFIG_DIR",
            custom_config.to_str().expect("UTF-8 config dir"),
        )]);

        let ranked_memory = "custom profile ambient memory sentinel";
        open_store(&cas_dir)
            .unwrap()
            .add(&Entry::new(
                "ambient-launch-shape".to_string(),
                ranked_memory.to_string(),
            ))
            .unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &[],
            Some("custom-config-factory"),
            Some("custom-config-factory"),
        );
        queue_supervisor_intro_prompt(
            &cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &[],
            Some("custom-config-factory"),
            Some("custom-config-factory"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["sup"], Some("custom-config-factory"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].prompt.matches("<cas-session-start-fallback>").count(),
            1,
            "startup fallback must appear once in the deduplicated envelope"
        );
        // The fallback is the SessionStart bundle for a launch whose hook did
        // not fire, so it carries what SessionStart carries. Since cas-71b2
        // that is the pull pointer, not a preloaded ranked memory list: the
        // list was measured unopened, and `search action=context` returns it.
        let prompt = &rows[0].prompt;
        assert!(
            cas_core::hooks::context::MEMORY_PULL_POINTER
                .lines()
                .next()
                .is_some_and(|heading| prompt.contains(heading)),
            "custom-config supervisor launch must receive the session-start context even when Claude skips SessionStart: {prompt}"
        );
        assert!(
            !prompt.contains(ranked_memory),
            "the fallback must match SessionStart and not preload ranked memories: {prompt}"
        );
    }

    /// Native Codex hooks own context; the queued intro is a readable trigger.
    // app-test #[test]
    pub fn codex_supervisor_intro_uses_native_context_and_compact_trigger() {
        use crate::store::{
            detect::open_prompt_queue_store, init_cas_dir, open_store, open_task_store_local,
        };

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[(crate::internal_llm::INTERNAL_LLM_ENV, None)]);
        let mut task = Task::new(
            "cas-codex-launch".to_string(),
            "Coordinate Codex release recovery audit".to_string(),
        );
        task.status = TaskStatus::InProgress;
        open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
        let mut entry = Entry::new(
            "codex-supervisor-ambient".to_string(),
            "Operator prefers Codex release recovery audit receipts that preserve intent".to_string(),
        );
        entry.title = Some("Current Codex release recovery guidance".to_string());
        // Exercise launch delivery with evidence the supervisor policy admits.
        entry.entry_type = crate::types::EntryType::Learning;
        entry.tags = vec!["handoff".to_string(), "role:supervisor".to_string()];
        let author = crate::types::Agent::new_with_role("codex-sup-session".into(), "codex-sup".into(), crate::types::AgentRole::Supervisor);
        cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        entry.importance = 0.95;
        open_store(&cas_dir).unwrap().add(&entry).unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "codex-sup",
            cas_mux::SupervisorCli::Codex,
            &[],
            Some("codex-session-start"),
            Some("codex-factory-session"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["codex-sup"], Some("codex-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let prompt = &rows[0].prompt;
        assert!(
            // pin: the old fallback marker must never enter the native launch prompt.
            !prompt.contains("<cas-queued-session-start>"),
            "Native Codex startup must not echo hook context into the pane: {prompt}"
        );
        assert!(
            !prompt.contains("codex-supervisor-ambient") && !prompt.contains("No hooks"),
            "Native hook context must remain off the queued operator surface: {prompt}"
        );
        // pin: startup names the context owner and the first identity call.
        for required in ["native SessionStart", "mcp__cs__coordination action=whoami"] {
            assert!(
                prompt.contains(required),
                "Codex startup missing {required}"
            );
        }
        assert!(!prompt.contains("/cas-supervisor-checklist"));
        // cas-ef39: startup triage comes from the resident core, not a full
        // skill load that compaction would make the supervisor repeat.
        // pin: this sentence is the routing instruction under test.
        let routes_to_core = prompt.contains("triage from the supervisor core in your developer instructions");
        assert!(routes_to_core, "Codex startup must point triage at the resident core: {prompt}");
        for skill in ["cas-supervisor", "cas-codex-supervisor-checklist"] {
            assert!(
                prompt.contains(skill),
                "Codex's queued startup payload must load {skill}: {prompt}"
            );
        }
        assert!(
            prompt.len() <= 700,
            "Codex's measured queued supervisor payload is {} bytes, over the 700B readable startup ceiling",
            prompt.len()
        );
    }

    /// Grok discards SessionStart hook stdout. Its queued startup intro is the
    /// harness-specific delivery path, so it must carry both the explicit
    /// supervisor skills and the saved session handoff.
    // app-test #[test]
    pub fn grok_supervisor_intro_carries_handoff_and_supervisor_skills() {
        use crate::store::{
            detect::open_prompt_queue_store, init_cas_dir, open_store, open_task_store_local,
        };

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[(crate::internal_llm::INTERNAL_LLM_ENV, None)]);
        let mut task = Task::new(
            "cas-grok-launch".to_string(),
            "Coordinate Grok release recovery audit".to_string(),
        );
        task.status = TaskStatus::InProgress;
        open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
        let mut entry = Entry::new(
            "grok-supervisor-handoff".to_string(),
            "Operator prefers Grok release recovery audit receipts that preserve intent".to_string(),
        );
        entry.title = Some("Current Grok release recovery guidance".to_string());
        entry.entry_type = crate::types::EntryType::Learning;
        entry.tags = vec!["handoff".to_string(), "role:supervisor".to_string()];
        let author = crate::types::Agent::new_with_role("grok-sup-session".into(), "grok-sup".into(), crate::types::AgentRole::Supervisor);
        cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        entry.importance = 0.95;
        open_store(&cas_dir).unwrap().add(&entry).unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "grok-sup",
            cas_mux::SupervisorCli::Grok,
            &[],
            Some("grok-session-start"),
            Some("grok-factory-session"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["grok-sup"], Some("grok-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let prompt = &rows[0].prompt;
        assert!(
            prompt.contains("grok-supervisor-handoff"),
            "Grok startup must retain the saved handoff: {prompt}"
        );
        for skill in ["cas-supervisor", "cas-supervisor-checklist"] {
            assert!(
                prompt.contains(skill),
                "Grok's SessionStart payload must load {skill}: {prompt}"
            );
        }
    }

    // app-test #[test]
    pub fn agy_supervisor_queued_context_names_the_agy_tool_prefix() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env = TestEnvGuard::with_optional_vars(&[
            (crate::internal_llm::INTERNAL_LLM_ENV, None),
            ("CAS_AGENT_ROLE", None),
            ("CAS_FACTORY_WORKER_CLI", None),
        ]);

        queue_supervisor_intro_prompt(
            &cas_dir,
            "agy-sup",
            cas_mux::SupervisorCli::Agy,
            &[],
            Some("agy-session-start"),
            Some("agy-factory-session"),
        );

        let rows = open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_for_targets(&["agy-sup"], Some("agy-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let (_, context) = rows[0].prompt.split_once("<cas-queued-session-start>").unwrap();
        assert!(context.contains("`mcp_cas_task`"), "{context}");
        assert!(!context.contains("mcp__cas__"), "{context}");
    }

    include!("tests/director_refresh.rs");
    include!("tests/epic_focus.rs");
}

/// Spawn-path isolation tests for EPIC cas-073f / task cas-5232.
///
/// These tests follow the test-first mandate from the task execution_note.
/// Two tests were written first (before the implementation):
///   - `reuse_branch_rejects_stale_non_worktree_directory`
///   - `post_spawn_assertion_fails_for_main_checkout`
/// Both failed until the corresponding implementation was added.
#[cfg(any(test, feature = "test-support"))]
pub mod pane_geometry_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod spawn_isolation_tests {
    include!("spawn_isolation_tests.rs");

    // app-test #[test]
    pub fn target_seed_staleness_warning_names_refresh_command() {
        let stats = TargetSeedStats {
            snapshot: "target-old".to_string(),
            source_commit: "abc123".to_string(),
            age_secs: DEFAULT_TARGET_SEED_MAX_AGE_SECS as u64 + 1,
            ..TargetSeedStats::default()
        };
        let warning = target_seed_staleness_warning(&stats).expect("old snapshot warning");
        assert!(warning.contains("target-old"), "{warning}");
        assert!(warning.contains("abc123"), "{warning}");
        assert!(
            warning.contains("scripts/refresh-worker-build-cache.sh"),
            "{warning}"
        );
    }
}
