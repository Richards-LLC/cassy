//! Factory dependencies of the MCP workflow operations, answered by the
//! installed application host.

use std::path::Path;

use super::workflow::FactoryWorktreeCleanup;
#[cfg(unix)]
use super::workflow::premerge_verification::LaunchError;
use super::workflow::premerge_verification::run_harness_with_timing;

pub(super) fn run_harness(
    root: &Path,
    dispatch: &cas_types::VerificationDispatch,
    command: &mut crate::bounded_process::Command,
    input: &Path,
    output: &Path,
    transcript: Option<&Path>,
    limit: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<std::process::Output, String> {
    run_harness_with_timing(
        root,
        dispatch,
        command,
        input,
        output,
        transcript,
        crate::host::host().dispatch_timing(),
        limit,
    )
}

#[cfg(unix)]
pub fn request_verifier(session: &str, dispatch: &str) -> Result<(), LaunchError> {
    crate::host::host().request_verifier(session, dispatch)
}

pub(super) struct NativeFactoryWorktreeCleanup;

impl FactoryWorktreeCleanup for NativeFactoryWorktreeCleanup {
    async fn reap_worker_groups(
        &self,
        cas_root: &Path,
        worker_name: &str,
        owner_session: Option<&str>,
    ) -> Result<(), String> {
        crate::host::host()
            .reap_worker_groups(cas_root, worker_name, owner_session)
            .await
    }
}
