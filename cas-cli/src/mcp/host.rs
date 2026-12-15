//! Bind the MCP entry points to the CLI and factory host implementations.

use std::path::Path;

use super::server::{ServerHooks, parent_watchdog::ParentState};
use super::tools::service::factory_remind::{ReminderHooks, WorkflowSelection};
#[cfg(feature = "mcp-proxy")]
use crate::cli::integrate::violet::load_machine_credentials_into_process_env_except;
use crate::ui::factory::{daemon::runtime::ci_watch, orphan_gc};

pub(super) const SERVER_HOOKS: ServerHooks = ServerHooks {
    classify_parent: |pid| match orphan_gc::parent_state(pid) {
        orphan_gc::ParentState::Alive => ParentState::Alive,
        orphan_gc::ParentState::Reaped => ParentState::Reaped,
        orphan_gc::ParentState::Gone => ParentState::Gone,
    },
    #[cfg(unix)]
    format_error: crate::cli::human_error_message,
    #[cfg(feature = "mcp-proxy")]
    load_proxy_credentials: load_machine_credentials_into_process_env_except,
};

pub(super) const REMINDER_HOOKS: ReminderHooks = ReminderHooks {
    filter_string: ci_watch::external_filter_string,
    normalize_target: ci_watch::normalize_external_target_branch,
    valid_ci_filter: |filter| ci_watch::parse_ci_completed(filter).is_ok(),
    resolve_workflow,
};

fn resolve_workflow(
    project: &Path,
    selector: &str,
    sha: &str,
) -> Result<WorkflowSelection, String> {
    let selection = ci_watch::GhCiTransport::from_project(project)
        .and_then(|transport| transport.resolve_workflow(selector, sha))
        .map_err(|error| error.to_string())?;
    Ok(match selection {
        ci_watch::WorkflowSelection::Resolved(id) => WorkflowSelection::Resolved(id),
        ci_watch::WorkflowSelection::Unknown => WorkflowSelection::Unknown,
        ci_watch::WorkflowSelection::Ambiguous(candidates) => {
            WorkflowSelection::Ambiguous(candidates)
        }
    })
}
