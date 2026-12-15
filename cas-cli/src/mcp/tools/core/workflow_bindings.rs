//! Native factory dependencies for MCP workflow operations.

use std::collections::HashSet;
use std::path::Path;

use super::workflow::FactoryWorktreeCleanup;
use super::workflow::premerge_verification::{DispatchTiming, run_harness_with_timing};
use crate::ui::factory::daemon::runtime::lifecycle::{
    DISPATCH_CEILING, DISPATCH_EXTENSION, DISPATCH_EXTENSION_LEAD,
};
use crate::ui::factory::{SessionManager, process_groups};

#[cfg(unix)]
mod verifier_socket;
#[cfg(unix)]
pub(super) use verifier_socket::request as request_verifier;

const DISPATCH_TIMING: DispatchTiming = DispatchTiming {
    ceiling: DISPATCH_CEILING,
    extension: DISPATCH_EXTENSION,
    extension_lead: DISPATCH_EXTENSION_LEAD,
};

pub(super) fn run_harness(
    root: &Path,
    dispatch: &cas_types::VerificationDispatch,
    command: &mut crate::bounded_process::Command,
    input: &Path,
    output: &Path,
    transcript: Option<&Path>,
) -> Result<std::process::Output, String> {
    run_harness_with_timing(
        root,
        dispatch,
        command,
        input,
        output,
        transcript,
        DISPATCH_TIMING,
    )
}

pub(super) struct NativeFactoryWorktreeCleanup;

impl FactoryWorktreeCleanup for NativeFactoryWorktreeCleanup {
    async fn reap_worker_groups(
        &self,
        cas_root: &Path,
        worker_name: &str,
        owner_session: Option<&str>,
    ) -> Result<(), String> {
        let running_sessions: HashSet<String> = SessionManager::new()
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|session| session.is_running)
            .map(|session| session.name)
            .collect();

        for record in process_groups::list(cas_root).unwrap_or_default() {
            if record.worker_name != worker_name {
                continue;
            }
            let belongs_to_lane = owner_session
                .is_some_and(|session| record.factory_session == session)
                || (owner_session.is_none() && !running_sessions.contains(&record.factory_session));
            if !belongs_to_lane {
                continue;
            }
            process_groups::reap(cas_root, &record)
                .await
                .map_err(|error| {
                    format!(
                        "worker process group {} could not be reaped before worktree removal: {error}",
                        record.pgid
                    )
                })?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod test_fixtures {
    pub(in crate::mcp::tools::core) use crate::ui::factory::daemon::runtime::lifecycle::DISPATCH_CEILING;
    pub(in crate::mcp::tools::core) use crate::ui::factory::daemon::runtime::teams::TeamsManager;
    #[cfg(target_os = "linux")]
    pub(in crate::mcp::tools::core) use crate::ui::factory::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
}
