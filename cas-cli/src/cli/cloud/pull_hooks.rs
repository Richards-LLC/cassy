use std::path::Path;

use crate::cloud::CloudWorkflowHooks;
use crate::cloud::peer_mailbox::ClaimedPeerMessage;
use crate::mcp::tools::service::{agent_liveness, factory_ops, mutation_receipt};
use crate::ops::workflow_host::Host;

pub(super) use cas_mcp_server::cloud_syncer::verify_live_parked_source;

impl CloudWorkflowHooks for Host {
    fn is_slack_source(&self, source: &str) -> bool {
        crate::mcp::tools::core::task::source_claim::is_slack_source(source)
    }

    fn truncate_str(&self, text: &str, max_len: usize) -> String {
        crate::mcp::tools::truncate_str(text, max_len)
    }

    fn caller_prefix(&self) -> &'static str {
        crate::mcp::tools::core::guidance::caller_prefix()
    }

    fn supervisor_name(
        &self,
        agents: &dyn cas_store::AgentStore,
        session: Option<&str>,
    ) -> Option<String> {
        crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor(
            agents, session,
        )
        .map(|owner| owner.name)
    }

    fn preferred_epic_id(&self, session: &str) -> Option<String> {
        crate::ui::factory::preferred_epic_id_from_session_metadata_named(session)
    }

    fn supervisor_auth_failure_message(&self, root: &Path, agent: &cas_types::Agent) -> String {
        match crate::mcp::tools::service::factory_ops::supervisor_auth_failure_evidence(root, agent) {
            crate::factory_auth_health::AuthFailureEvidence::Failed { message, .. } => message,
            _ => String::new(),
        }
    }

    fn peer_legacy_approval(&self, message: &ClaimedPeerMessage) -> bool {
        crate::mcp::tools::core::workflow::premerge_verification::legacy_peer_approval(message)
    }

    fn peer_supervisor_is_live(&self, agent: &cas_types::Agent, stale_secs: i64) -> bool {
        agent_liveness::evaluate_supervision_liveness_with(
            agent,
            agent_liveness::agent_process_is_alive(agent),
            stale_secs,
        )
        .is_live()
    }

    fn peer_message_committed(&self, reference: &str) {
        mutation_receipt::message_ref_committed(reference)
    }

    fn peer_transcript(
        &self,
        agent: &cas_types::Agent,
        session: &str,
    ) -> Option<(std::path::PathBuf, cas_mux::SupervisorCli)> {
        let (cli, account_key) = if agent.role == cas_types::AgentRole::Worker {
            (
                factory_ops::worker_cli_from_agent(agent),
                "worker_account_dir",
            )
        } else {
            (
                factory_ops::supervisor_cli_from_agent(agent),
                "supervisor_account_dir",
            )
        };
        // Never match by shared cwd. Only this session, or the Codex thread its
        // own hook recorded in its account, can authorize a transcript.
        let account = agent.metadata.get(account_key).map(String::as_str);
        let thread = (cli == cas_mux::SupervisorCli::Codex)
            .then(|| factory_ops::recorded_codex_thread(session, account))
            .flatten();
        let path = factory_ops::resolve_worker_transcript_path_for_account(
            None,
            thread.as_deref().unwrap_or(session),
            cli,
            account,
        )?;
        Some((path, cli))
    }

    fn peer_redact_secrets(&self, text: String) -> String {
        crate::hooks::handlers::handlers_events::message_display::redact_secrets(text).0
    }
}
