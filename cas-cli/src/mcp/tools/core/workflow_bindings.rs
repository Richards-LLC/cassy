//! Native factory bindings for MCP workflow operations: the verifier launch
//! transport on the factory GUI socket, and the factory fixtures the
//! application's MCP tests use.

#[cfg(unix)]
mod verifier_socket;
#[cfg(unix)]
pub(crate) use verifier_socket::request as request_verifier;

#[cfg(test)]
pub(crate) mod test_fixtures {
    use std::path::Path;

    use cas_store::QueuedPrompt;
    use chrono::{DateTime, Utc};

    use crate::mcp::host::task_tests::enqueue_operator_reply;
    use crate::ui::factory::daemon::runtime::ci_watch;
    use crate::ui::factory::daemon::runtime::queue_and_events::RowFacts;
    use crate::ui::factory::{MessageAttribution, SessionManager, SessionMetadata, create_metadata};

    pub(crate) use crate::ui::factory::daemon::runtime::lifecycle::DISPATCH_CEILING;
    pub(crate) use crate::ui::factory::daemon::runtime::teams::TeamsManager;
    pub(crate) use crate::ui::factory::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };

    /// Factory daemon services the MCP tests drive.
    pub(crate) struct FactoryTestHost;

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
            enqueue_operator_reply(root, session, target, words, ask, &attribution)
        }
    }
}
