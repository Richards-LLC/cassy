//! Application callbacks for mailbox delivery, transcript access and send receipts.
use crate::cloud::peer_mailbox::{MailboxHooks, PeerMailboxRuntime};
use crate::mcp::tools::service::{agent_liveness, factory_ops, mutation_receipt};
use cas_types::AgentRole;
use std::path::Path;

impl MailboxHooks {
    pub(crate) const APPLICATION: Self = Self {
        legacy_approval:
            crate::mcp::tools::core::workflow::premerge_verification::legacy_peer_approval,
        is_live: |agent, stale_secs| {
            agent_liveness::evaluate_supervision_liveness_with(
                agent,
                agent_liveness::agent_process_is_alive(agent),
                stale_secs,
            )
            .is_live()
        },
        message_committed: mutation_receipt::message_ref_committed,
        transcript: |agent, session| {
            let (cli, account_key) = if agent.role == AgentRole::Worker {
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
            // Never match by shared cwd. Only this session can authorize a transcript.
            let path = factory_ops::resolve_worker_transcript_path_for_account(
                None,
                session,
                cli,
                agent.metadata.get(account_key).map(String::as_str),
            )?;
            Some((path, cli))
        },
        redact_secrets: |text| {
            crate::hooks::handlers::handlers_events::message_display::redact_secrets(text).0
        },
    };
}

impl PeerMailboxRuntime {
    /// Always returns a runtime. Unavailable prerequisites are a retry state.
    pub fn start(cas_dir: &Path, factory_session: &str) -> Option<Self> {
        Some(Self::with_hooks(
            cas_dir,
            factory_session,
            &MailboxHooks::APPLICATION,
        ))
    }
}

#[cfg(test)]
mod tests;
