//! Shell parsing and task policies shared with the hook and MCP handlers.

pub(super) use crate::hooks::handlers::handlers_events::{
    shell_command_invocations, shell_heredocs,
};
pub(super) use crate::mcp::tools::core::task::lifecycle::review_loop::{
    FINDING_LABEL, origin_note,
};
pub(super) use crate::mcp::tools::core::task::repo_context::{
    default_child_work_target_from_epic, resolve_repo_context,
};
pub(super) use crate::mcp::tools::core::task::resolve_agent_identity;
