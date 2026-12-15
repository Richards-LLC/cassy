//! Factory TUI - Native terminal multiplexer for Cassy factory mode
//!
//! Spawns and manages worker/supervisor agents directly using cas-mux,
//! with an integrated Director panel for monitoring Cassy tasks/agents/activity.
//!
//! # Architecture
//!
//! The factory TUI uses a daemon + client architecture for session persistence:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────┐
//! │                    FACTORY DAEMON                        │
//! │  (persistent process, owns PTYs, manages sessions)      │
//! │                                                         │
//! │  ┌──────────────┐ ┌──────────────┐ ┌──────────────┐    │
//! │  │ PTY: super   │ │ PTY: worker1 │ │ PTY: worker2 │    │
//! │  │ ┌──────────┐ │ │ ┌──────────┐ │ │ ┌──────────┐ │    │
//! │  │ │ Agent    │ │ │ │ Agent    │ │ │ │ Agent    │ │    │
//! │  │ └──────────┘ │ │ └──────────┘ │ │ └──────────┘ │    │
//! │  └──────────────┘ └──────────────┘ └──────────────┘    │
//! │                                                         │
//! │  Socket: ~/.cas/factory-{session}.sock                  │
//! └─────────────────────────────────────────────────────────┘
//!            ▲
//!            │ attach/detach (socket protocol)
//!            ▼
//! ┌─────────────────────────────────────────────────────────┐
//! │                    TUI (client)                          │
//! │  - Renders terminal output from daemon                  │
//! │  - Sends keyboard input to daemon                       │
//! │  - Can disconnect without killing daemon                │
//! └─────────────────────────────────────────────────────────┘
//! ```
//!
//! # Layout
//!
//! ```text
//! ┌──────────────────┬──────────────────┬────────────────────────────┐
//! │    WORKERS       │   SUPERVISOR     │      DIRECTOR              │
//! │   (Stacked)      │                  │    (Native Widgets)        │
//! │ ┌──────────────┐ │ ┌──────────────┐ │  ┌────────────────────┐   │
//! │ │ swift-fox    │ │ │ wise-eagle   │ │  │ Tasks (ready/prog) │   │
//! │ │ (Agent CLI)  │ │ │ (Agent CLI)  │ │  ├────────────────────┤   │
//! │ ├──────────────┤ │ │              │ │  │ Agents (status)    │   │
//! │ │ calm-owl     │ │ │              │ │  ├────────────────────┤   │
//! │ │ (Agent CLI)  │ │ │              │ │  │ Activity (events)  │   │
//! │ └──────────────┘ │ └──────────────┘ │  └────────────────────┘   │
//! └──────────────────┴──────────────────┴────────────────────────────┘
//! ```
//!
//! # Key constraints
//!
//! - Workers and supervisor accept keyboard input when focused
//! - Inject mode ('i') allows programmatic prompt injection to any pane
//! - Detach with Ctrl+D keeps daemon running

mod app;
mod app_services;
use app_services::CliHost as AppHost;
pub(crate) use app::{preferred_epic_focus_from_session_metadata_named, session_progress_named};
pub(crate) use app::provisioning::{provisioner_executable, strip_deleted_suffix};
pub(crate) use app::provisioning::{
    installed_provisioner_build_hash, pin_daemon_provisioner, pinned_provisioner_build_hash,
};
pub use app::provisioning::run_internal_provisioner;
#[doc(hidden)]
pub use app::provisioning::launch_provisioner_for_test;
pub(crate) use app::render_and_ops::epic_workers::{enqueue_context_resume_brief, preflight_spawn_base, spawn_worktree_repo_root};
#[cfg(test)]
pub(crate) use app::render_and_ops::epic_workers::{
    WorkerRetirement, assign_task_to_new_worker_with_review, settle_retired_worker_bindings,
};
mod boot;
mod buffer_backend;
mod client;
pub(crate) mod daemon;
mod daemon_hooks;
use daemon_hooks::CliHost as DaemonHost;
mod director;
#[cfg(test)]
pub(crate) use director::{run_worker_health_probe, WorkerHealthRequest};
pub(crate) use director::{effective_stall_threshold_secs, notes_await_decision, SUPERVISOR_STALL_REFIRE_SECS};
pub(crate) use director::DirectorData;
#[cfg(test)]
pub(crate) use director::delivery_marked_ready;
pub(crate) use director::{enqueue_external_message, enqueue_external_message_for_session, external_response_hint};
pub(crate) mod cgroup;
mod input;
mod layout;
pub mod model_catalog;
mod notification;
pub(crate) mod orphan_gc;
pub(crate) mod phoenix;
pub(crate) mod process_groups;
mod protocol;
pub mod supervisor_commands;
pub(crate) mod relay_token;
pub mod renderer;
/// cas-7c93 (GH #87): sanctioned lifecycle for servers that outlive a task.
pub(crate) mod server_registry;
mod session;
mod status_bar;
pub(crate) use app::{
    persist_session_metadata_delivery_mode_at, persist_session_metadata_pinned_epic_id_at,
    persist_session_metadata_worker_hold_at, record_supervisor_mcp_call,
    seed_worker_target_from_baseline, seed_review_target_from_worker, supervisor_progress_from_session_metadata_named,
    worker_holds_from_session_metadata_named,
};

/// The pinned/default epic is shared session state, not only a TUI concern.
/// Keep the private focus-source detail inside `app`; hook consumers only need
/// the resolved identifier for bounded domain conditioning.
pub(crate) fn preferred_epic_id_from_session_metadata() -> Option<String> {
    app::preferred_epic_focus_from_session_metadata().epic_id
}

/// The same resolution for a NAMED session rather than this process's own
/// (cas-5087).
///
/// Session metadata lives in one shared `~/.cas/sessions/` directory, so a
/// supervisor can read what another live supervisor on this clone declared it
/// is running. That is the whole point: `worker_status` is read before a gate,
/// and "who else is here" is only half the answer without "and what are they
/// in the middle of".
pub(crate) fn preferred_epic_id_from_session_metadata_named(session: &str) -> Option<String> {
    app::preferred_epic_focus_from_session_metadata_named(session).epic_id
}

/// Resolve the durable metadata path for an explicitly named factory session.
/// Callers must still validate the session/project binding in the file.
pub(crate) fn session_metadata_path_named(session: &str) -> std::path::PathBuf {
    session::metadata_path(session)
}
// cas-bd9d: the parity conformance gate drives these launch intro-prompt paths.
pub use app::{FactoryApp, FactoryConfig};
#[cfg(test)]
pub(crate) use app::{queue_codex_worker_intro_prompt, queue_supervisor_intro_prompt};
pub use boot::{BootConfig, run_boot_screen_client};
pub use client::{
    attach, find_session_for_project, list_session_summaries, list_session_summaries_for_project,
    list_sessions, list_sessions_for_project,
};
/// The delivery wake gate's argument and verdict types (cas-5087), exported
/// alongside [`FactoryDaemon::supervisor_wake_decision`] so acceptance tests
/// and diagnostics can drive the real gate instead of restating its rules.
pub use daemon::runtime::queue_and_events::{
    PaneWakeState, SILENCE_FOR_ACTIVE_RECIPIENT_WAKE, SupervisorWakeClass, ToolCallEvidence,
    WakeDecision, WakeOutcome, WakeSender,
};
pub use daemon::{
    DaemonConfig, DaemonInitPhase, FactoryDaemon, ForkFirstResult, ForkResult, daemonize,
    fork_first_daemon, fork_into_daemon, run_daemon, run_daemon_after_fork,
    run_daemon_with_boot_progress,
};
pub use layout::{Direction, MissionControlLayout, PANE_SIDECAR, PaneGrid};
pub use notification::{Notifier, NotifyBackend, NotifyConfig};
#[cfg(test)]
pub(crate) use protocol::{DaemonWelcome, SupervisorCommandReceiptFrame};
pub(crate) use protocol::{
    COMMANDER_REPLAY_BYTES_PER_PANE, MAX_MESSAGE_SIZE, encode_message, local_gui_capabilities,
};
pub(crate) use session::{gui_socket_path, sessions_dir, valid_session_name, validate_daemon_start};
pub use protocol::{
    ClientMessage, ConversationHistoryMessage, ConversationHistoryReply, DaemonMessage, OperatorNotice,
    MessageAttribution, OperatorReplyPayload, OperatorTurnKind, PROTOCOL_VERSION, PaneBootstrap,
    PaneInfo, PaneKind, PaneSizeAuthority, ProtocolCapability, SessionMetadata, SessionState,
    WORK_EVENT_PAGE_SIZE, WORK_EVENT_SCHEMA_VERSION, WorkEvent, WorkEventKind, WorkTool, WorkToolCounts, WorkLifecycle, WorkReasoning,
    WorkChangedFile, WorkChangedFiles, WorkLineCounts, daemon_capabilities, valid_secret_name,
};
pub use renderer::{FactoryViewMode, MissionControlFocus};
#[cfg(all(test, target_os = "linux"))]
pub(crate) use session::session_fixtures;
pub use session::{
    SessionInfo, SessionManager, SessionEndOutcome, create_metadata, daemon_log_path, daemon_trace_log_path,
    generate_session_name, metadata_path, panic_log_path, provisioner_pin_path, session_log_dir,
    socket_path, tui_log_path,
};
pub(crate) use session::{EndedSession, daemon_identity_is_live, record_daemon_lifecycle};
use std::io;
use std::path::Path;

use crossterm::{execute, terminal::SetTitle};

/// Build the terminal title string for factory mode
///
/// Format: "Cassy Factory - [Project] - [Epic]" or "Cassy Factory - [Project]" if no epic
fn build_terminal_title(project_dir: &Path, epic_title: Option<&str>) -> String {
    let project_name = project_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Unknown");

    match epic_title {
        Some(epic) => format!("Cassy Factory - {project_name} - {epic}"),
        None => format!("Cassy Factory - {project_name}"),
    }
}

/// Set the terminal window/tab title
///
/// Uses OSC escape sequence to set the title, supported by most terminal emulators.
pub fn set_terminal_title(project_dir: &Path, epic_title: Option<&str>) {
    let title = build_terminal_title(project_dir, epic_title);
    let _ = execute!(io::stdout(), SetTitle(title));
}

pub(crate) use protocol::{FRAME_HEADER_SIZE, decode_length};

pub use daemon::reexec::{handoff_check as daemon_handoff_check, resume_inherited_daemon};
