//! Native factory dependencies for MCP workflow operations.

use std::collections::HashSet;
use std::path::Path;

use super::workflow::FactoryWorktreeCleanup;
use super::workflow::premerge_verification::{DispatchTiming, run_harness_with_timing};
use crate::mcp::daemon::{EmbeddedDaemon, EmbeddedDaemonConfig, KnowledgeSymbolLoader};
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

impl EmbeddedDaemon {
    /// Create an embedded daemon with the host's knowledge symbol loader.
    pub fn new(config: EmbeddedDaemonConfig) -> Self {
        Self::with_knowledge_symbols(config, &NativeKnowledgeSymbolLoader)
    }
}

struct NativeKnowledgeSymbolLoader;

impl KnowledgeSymbolLoader for NativeKnowledgeSymbolLoader {
    fn load_knowledge_symbols(
        &self,
        cas_root: &Path,
    ) -> (Vec<crate::knowledge::sources::SymbolLite>, bool) {
        let crate::cli::SymbolLoad { symbols, truncated } =
            crate::cli::knowledge_symbols_with_limit(cas_root, crate::cli::KNOWLEDGE_MAX_SYMBOLS);
        (symbols, truncated)
    }
}

#[cfg(test)]
pub(super) mod test_fixtures {
    use std::path::Path;

    use cas_store::QueuedPrompt;
    use chrono::{DateTime, Utc};

    use crate::mcp::daemon::FactoryTestHost;
    use crate::ui::factory::daemon::runtime::ci_watch;
    use crate::ui::factory::daemon::runtime::queue_and_events::RowFacts;
    use crate::ui::factory::{MessageAttribution, SessionManager, SessionMetadata, create_metadata};

    pub(in crate::mcp::tools::core) use crate::ui::factory::daemon::runtime::lifecycle::DISPATCH_CEILING;
    pub(in crate::mcp::tools::core) use crate::ui::factory::daemon::runtime::teams::TeamsManager;
    pub(in crate::mcp::tools::core) use crate::ui::factory::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };

    impl FactoryTestHost {
        pub(crate) fn create_metadata(
            session: &str,
            daemon_pid: u32,
            supervisor: &str,
            workers: &[String],
            epic_id: Option<&str>,
            project_dir: Option<&str>,
        ) -> SessionMetadata {
            create_metadata(
                session,
                daemon_pid,
                supervisor,
                workers,
                epic_id,
                project_dir,
                None,
            )
        }

        pub(crate) fn save_daemon_metadata(
            metadata: SessionMetadata,
            cas_root: &Path,
        ) -> std::io::Result<SessionMetadata> {
            SessionManager::new().save_daemon_metadata(metadata, cas_root)
        }

        pub(crate) fn schedule_wakes(
            root: &Path,
            session: &str,
            supervisor: &str,
            agents: &[cas_types::Agent],
            rows: &mut Vec<QueuedPrompt>,
            now: DateTime<Utc>,
        ) -> anyhow::Result<()> {
            let mut facts = rows
                .iter()
                .map(|row| (row.id, RowFacts::default()))
                .collect();
            crate::state_snapshot::host::schedule_wakes(
                root, session, supervisor, agents, rows, &mut facts, now,
            )
        }

        #[cfg(target_os = "linux")]
        pub(crate) fn sweep_progress_watchdog(root: &Path, session: &str, now: DateTime<Utc>) {
            crate::ui::factory::daemon::runtime::progress_watchdog::sweep(root, session, now);
        }

        #[cfg(target_os = "linux")]
        pub(crate) fn worker_health_confirmed(
            root: &Path,
            worker: &str,
            task: &str,
            now: DateTime<Utc>,
        ) -> bool {
            use crate::ui::factory::{WorkerHealthRequest, run_worker_health_probe};

            let request = WorkerHealthRequest {
                worker: worker.into(),
                task: task.into(),
                threshold_secs: 300,
                delay_secs: 5,
                requested_at: now,
            };
            run_worker_health_probe(Some(root), &request).confirmed
        }

        #[cfg(unix)]
        pub(crate) fn ci_transport(
            project: &Path,
        ) -> Result<ci_watch::GhCiTransport, ci_watch::CiWatchError> {
            ci_watch::GhCiTransport::from_project(project)
        }

        #[cfg(unix)]
        pub(crate) fn ci_completed_runs(
            transport: &ci_watch::GhCiTransport,
            filter: &serde_json::Value,
        ) -> Result<Option<Vec<ci_watch::CiRun>>, ci_watch::CiWatchError> {
            let condition = ci_watch::parse_ci_completed(filter).expect("valid CI reminder filter");
            ci_watch::ci_completed_runs(transport, &condition)
        }

        pub(crate) fn parse_external_wake_condition(
            event: &str,
            filter: &serde_json::Value,
        ) -> Result<ci_watch::ExternalWakeCondition, String> {
            ci_watch::parse_external_wake_condition(event, filter)
        }

        pub(crate) fn branch_contained(
            commit: &str,
            target: &str,
        ) -> ci_watch::ExternalWakeCondition {
            ci_watch::ExternalWakeCondition::BranchContained {
                commit: commit.into(),
                target_branch: target.into(),
            }
        }

        pub(crate) fn enqueue_verified_operator_reply(
            root: &Path,
            session: &str,
            target: &str,
            words: &str,
            ask: i64,
        ) -> anyhow::Result<cas_store::EnqueueOutcome> {
            let attribution = MessageAttribution {
                device_id: Some("device-fixture".into()),
                credential_id: Some("credential-fixture".into()),
                device_label: Some("Phone".into()),
                operator_label: Some("Operator".into()),
                controller_origin: None,
                request_id: None,
                scopes: vec!["message:send".into()],
                operator_verified: true,
            };
            crate::ops::fleet::enqueue_commander_message(
                root,
                session,
                target,
                words,
                None,
                false,
                Some(ask),
                &attribution,
            )
        }
    }
}
