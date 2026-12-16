//! Application adapters used by coordination.

pub(in crate::coordination) use crate::cli::violet_hub::{VioletError, decode_tool_result};
pub(in crate::coordination) use crate::mcp::tools::core::task::repo_context::{
    BoundedRepoProbe, resolve_repo_context_bounded,
};
pub(in crate::coordination) use crate::ui::factory::daemon::runtime::violet_intake::{
    PauseRequest, RuntimeIdentity,
};
pub(in crate::coordination) use crate::ui::factory::{
    ClientMessage, DaemonMessage, MAX_MESSAGE_SIZE, ProtocolCapability, SessionManager,
    SessionMetadata, encode_message, gui_socket_path, sessions_dir,
};

#[cfg(test)]
pub(in crate::coordination) use crate::ui::factory::daemon::runtime::{
    violet_activity::VioletWakeRuntime,
    violet_intake::{CurrentRuntimeIdentity, DrainAcknowledgement, IntakeReply},
};
#[cfg(test)]
pub(in crate::coordination) use crate::ui::factory::{
    create_metadata, metadata_path, record_supervisor_mcp_call,
};
