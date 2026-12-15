//! Application services called by hooks.
//!
//! Keep dependencies on CLI, MCP and factory UI modules here while hook
//! handlers retain the decisions about when to call them.

use std::path::Path;

pub(super) use crate::cli::integrate::neon::{recorded_branches, recorded_production_branches};
pub(super) use crate::cli::operator_classifier::CliInvocationClassifier;
pub(super) use crate::cli::project_files::recorded_conflicts;
pub(super) use crate::cli::release_adapters::observe_promotion_merge;
pub(super) use crate::cli::session_start_channels;
#[cfg(feature = "mcp-proxy")]
pub(super) use crate::cli::violet_hub::{cli_caller, connect_config, decode_tool_result};
pub(super) use crate::mcp::daemon::{
    ensure_factory_process_owner, parse_agent_role_hint, pid_alive, register_session_start_agent,
};
pub(super) use crate::mcp::socket::{DaemonEvent, send_event};
pub(super) use crate::mcp::tools::core::task::lifecycle::close_ops::gate_text::{
    VerifierSpawnDenial, verifier_spawn_denial,
};
pub(super) use crate::mcp::tools::core::task::repo_context::repo_answers_to;
pub(super) use crate::mcp::tools::service::agent_liveness::{
    has_live_agent_named, verifier_is_running,
};
pub(super) use crate::mcp::tools::service::agent_search_system::message::{
    commander_reply_framing, first_message_provenance,
};
pub(super) use crate::mcp::tools::service::factory_ops::{
    collect_worker_git_status, head_sha_for_display,
};
#[cfg(feature = "mcp-proxy")]
pub(super) use crate::mcp::{install_proxy_policy, read_proxy_catalog_cache};
pub(super) use crate::ui::factory::daemon::runtime::delivery::parse_director_prompt;
pub(super) use crate::ui::factory::daemon::runtime::queue_and_events::SUPERVISOR_STARTUP_SOURCE;
pub(super) use crate::ui::factory::daemon::runtime::teams::{
    DIRECTOR_AGENT_NAME, claude_config_dir_from, reap_stranded_native_inbox_copies,
};
pub(super) use crate::ui::factory::orphan_gc::{OrphanReport, scan as scan_factory_orphans};
pub(super) use crate::ui::factory::process_groups::{
    is_live as process_group_is_live, list as list_process_groups,
};
pub(super) use crate::ui::factory::{
    SessionManager, SessionMetadata, metadata_path, preferred_epic_id_from_session_metadata,
    record_supervisor_mcp_call, supervisor_progress_from_session_metadata_named,
};

#[cfg(test)]
pub(super) use crate::cli::config::operator_ops::set_project_write_roots;
#[cfg(test)]
pub(super) use crate::cli::{Cli, run as run_cli};
#[cfg(test)]
pub(super) use crate::mcp::tools::service::factory_ops::{WorkerGitStatus, WorkerPrUrl};
#[cfg(all(test, feature = "mcp-proxy"))]
pub(super) use crate::mcp::{ProxySnapshotCache, ProxySnapshotState, proxy_config_fingerprint};
#[cfg(test)]
pub(super) use crate::ui::factory::create_metadata;
#[cfg(test)]
pub(super) use crate::ui::factory::daemon::runtime::delivery::{
    claude_teams_inbox_text, pointer_wake_payload, prepare_pty_machine_delivery,
};
#[cfg(test)]
pub(super) use crate::ui::factory::server_registry::{
    RegisteredServer, ServerState, find as find_registered_server,
    write_record as write_server_record,
};

pub(super) fn integrations_banner_text(repo_root: &Path) -> Option<String> {
    use crate::cli::integrate::doctor::{collect_reports, session_start_banner_text};

    session_start_banner_text(&collect_reports(repo_root), true)
}
