mod agent_worktree_block;
mod basic;
mod browser_tier_guard;
mod demoted_guards;
mod factory_auto_approve;
mod factory_inbox_surfacing;
mod formatter_scope_guard;
mod message_display;
mod neon_sql_guard;
mod permission_request_factory;
mod preferences_context;
mod process_signal_guard;
mod reload_skills;
mod remote_run_guard;
mod reviews;
mod ripple_path_scope;
mod role_tool_gates;
mod send_message_policy;
mod session_title;
mod slack_transport;
mod worker_denied_tools;
mod publication_gate;
mod stop_hook_active;
mod supervisor_foreground_guard;
mod tmpfs_guardrail;
mod unscoped_test_guard;

use crate::test_env_guard::TestEnvGuard;

/// Reuse the caller's guard so role and harness overrides share one lock and
/// are restored together, including if a handler assertion unwinds.
fn set_role_env(env: &mut TestEnvGuard, role: Option<&str>) {
    match role {
        Some(role) => env.set("CAS_AGENT_ROLE", role),
        None => env.remove("CAS_AGENT_ROLE"),
    }
}

fn set_supervisor_cli_env(env: &mut TestEnvGuard, cli: Option<&str>) {
    match cli {
        Some(cli) => env.set("CAS_FACTORY_SUPERVISOR_CLI", cli),
        None => env.remove("CAS_FACTORY_SUPERVISOR_CLI"),
    }
}

use super::pre_tool_test_helpers::{pretool_blocked as blocked, pretool_warned as warned};
