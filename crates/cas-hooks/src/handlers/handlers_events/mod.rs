mod attribution;
mod browser_tier_guard;
pub mod codemap;
pub mod docs_freshness;
pub mod message_display;
mod neon_sql_guard;
mod notifications;
pub(super) mod operator_credentials;
mod pre_tool;
mod slack_transport;
mod supervisor_foreground;
mod wait_loop;
mod worker_denied_tools;
pub use worker_denied_tools::glob_matches;
#[cfg(test)]
pub(crate) use worker_denied_tools::blocker_steps;
mod write_roots;
mod publication_gate;
pub mod project_overview;

pub use attribution::{capture_file_change_for_attribution, detect_and_link_git_commit};
pub(crate) use attribution::{CommitOutcome, commit_outcome};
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
/// Guard internals the `cas` application's hook tests drive directly.
#[cfg(any(test, feature = "test-support"))]
pub use neon_sql_guard::neon_production_write_denial;
#[cfg(any(test, feature = "test-support"))]
pub use notifications::send_webhook_notification;
#[cfg(any(test, feature = "test-support"))]
pub use pre_tool::{
    CASSY_CONFIG_DENIAL, OPERATOR_POLICY_COMMAND_DENIAL, WORKSPACE_CONTRACT_DENIAL,
    handle_pre_tool_use_inner, operator_policy_command_denial, shell_quote_path,
    with_test_verifier_handoff_secret,
};
pub use pre_tool::handle_pre_tool_use;
pub use pre_tool::{ShellGitPush, ShellHeredoc, shell_command_invocations, shell_git_pushes, shell_heredocs};
pub use pre_tool::{pre_tool_without_stores, record_demoted};
/// `cas violet post|thread` applies the same deliverable gate as a `violet_post` tool call.
pub use publication_gate::denial_with_overrides as violet_publication_check;
#[cfg(any(test, feature = "test-support"))]
pub use publication_gate::denial as violet_publication_denial;
pub use publication_gate::release_notes_post as violet_release_notes_post;
pub use publication_gate::post_release_post_denial as violet_post_release_denial;
#[cfg(test)]
pub(crate) use pre_tool::is_harness_session_scratchpad;
pub(crate) use pre_tool::ensure_codex_session_scratch;
