mod attribution;
mod browser_tier_guard;
pub(crate) mod codemap;
pub(crate) mod docs_freshness;
pub(crate) mod message_display;
mod neon_sql_guard;
mod notifications;
pub(super) mod operator_credentials;
mod pre_tool;
mod slack_transport;
mod supervisor_foreground;
mod wait_loop;
mod worker_denied_tools;
pub(crate) use worker_denied_tools::glob_matches;
#[cfg(test)]
pub(crate) use worker_denied_tools::blocker_steps;
mod write_roots;
mod publication_gate;
pub(crate) mod project_overview;

pub use attribution::{capture_file_change_for_attribution, detect_and_link_git_commit};
#[cfg(test)]
pub(crate) use attribution::{
    compute_content_hash, extract_commit_hash, extract_commit_message, generate_file_change_id,
    is_git_commit_command,
};
#[cfg(test)]
pub use codemap::check_codemap_freshness;
pub use codemap::detect_codemap_structural_changes;
pub use message_display::handle_message_display;
pub use notifications::{handle_notification, handle_permission_request, handle_pre_compact};
pub use pre_tool::handle_pre_tool_use;
pub(crate) use pre_tool::{ShellGitPush, git_subcommand_index, shell_command_invocations, shell_git_pushes, shell_heredocs};
pub(crate) use pre_tool::{pre_tool_without_stores, record_demoted};
/// `cas violet post|thread` applies the same deliverable gate as a `violet_post` tool call.
pub(crate) use publication_gate::denial_with_overrides as violet_publication_check;
#[cfg(test)]
pub(crate) use publication_gate::denial as violet_publication_denial;
pub(crate) use publication_gate::release_notes_post as violet_release_notes_post;
pub(crate) use publication_gate::post_release_post_denial as violet_post_release_denial;
#[cfg(test)]
pub(crate) use pre_tool::is_harness_session_scratchpad;
