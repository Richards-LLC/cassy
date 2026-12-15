//! Terminal interface for the same external-thread authority service used by MCP.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::coordination::external_work::{
    ExternalWorkCommand, ExternalWorkService, HttpCloudCoordinationPort, OperationContext,
    RemoteError, SqliteRequestJournal, VioletThreadResolver,
};
use crate::mcp::tools::service::Application;

impl Application {
    pub(crate) fn confirm_secret_use(
        cas_dir: &Path,
        factory_session: &str,
        answered: i64,
    ) -> anyhow::Result<Vec<String>> {
        crate::hub::secret_auto_delete::confirm_use(cas_dir, factory_session, answered)
    }
}

// Clap's generated {usage} keeps required options on one line. These help-only
// templates retain their spelling without changing parsing or other commands.
const RESOURCE_CLAIM_HELP: &str = "\
{about}

{usage-heading} {bin} [OPTIONS]
    --resource-id <RESOURCE_ID>
    --expected-generation <EXPECTED_GENERATION>

{all-args}{after-help}";

const TRANSFER_CLAIM_HELP: &str = "\
{about}

{usage-heading} {bin} [OPTIONS]
    --resource-id <RESOURCE_ID>
    --expected-generation <EXPECTED_GENERATION>
    --to-slot-id <TO_SLOT_ID>

{all-args}{after-help}";

const ACCEPT_CLAIM_HELP: &str = "\
{about}

{usage-heading} {bin} [OPTIONS]
    --handoff-id <HANDOFF_ID>
    --expected-generation <EXPECTED_GENERATION>

{all-args}{after-help}";

#[derive(Debug, Clone, Subcommand)]
#[command(next_line_help = true)]
pub enum ExternalWorkCommands {
    /// Claim a Slack thread using its permalink.
    Claim {
        /// Slack thread permalink to claim.
        #[arg(long)]
        external_ref: String,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Reconcile a prior claim or mutation by its original request ID.
    ClaimStatus {
        /// Original request UUID to reconcile.
        #[arg(long)]
        request_id: String,
    },
    /// Release an external thread claim.
    #[command(help_template = RESOURCE_CLAIM_HELP)]
    ReleaseClaim {
        /// Thread resource UUID from the claim receipt.
        #[arg(long)]
        resource_id: String,
        /// Current positive generation from the claim receipt.
        #[arg(long)]
        expected_generation: u64,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Offer a claim to another eligible supervisor slot.
    #[command(help_template = TRANSFER_CLAIM_HELP)]
    TransferClaim {
        /// Thread resource UUID from the claim receipt.
        #[arg(long)]
        resource_id: String,
        /// Current positive generation from the claim receipt.
        #[arg(long)]
        expected_generation: u64,
        /// Eligible supervisor slot UUID receiving the offer.
        #[arg(long)]
        to_slot_id: String,
        /// Offer lifetime in seconds (default: 600).
        #[arg(long)]
        offer_ttl_secs: Option<u32>,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Accept a claim handoff offer.
    #[command(help_template = ACCEPT_CLAIM_HELP)]
    AcceptClaim {
        /// Handoff UUID from the transfer offer.
        #[arg(long)]
        handoff_id: String,
        /// Current positive generation from the handoff receipt.
        #[arg(long)]
        expected_generation: u64,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Extend a live claim's idle lease before it lapses.
    #[command(help_template = RESOURCE_CLAIM_HELP)]
    RenewClaim {
        /// Thread resource UUID from the claim receipt.
        #[arg(long)]
        resource_id: String,
        /// Current positive generation from the claim receipt.
        #[arg(long)]
        expected_generation: u64,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Register a reply intent and print its violet_post fields.
    #[command(help_template = RESOURCE_CLAIM_HELP)]
    ReplyIntent {
        /// Thread resource UUID from the claim receipt.
        #[arg(long)]
        resource_id: String,
        /// Current positive generation from the claim receipt.
        #[arg(long)]
        expected_generation: u64,
        /// Optional triggering event UUID for this reply.
        #[arg(long)]
        occurrence_id: Option<String>,
        /// Request UUID for safe retries (generated when omitted).
        #[arg(long)]
        request_id: Option<String>,
    },
}

pub fn execute(
    command: &ExternalWorkCommands,
    _cli: &super::Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    use crate::store::{AgentStore, open_agent_store};

    let session_id = std::env::var("CAS_SESSION_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| crate::agent_id::read_session_for_mcp(cas_root).ok())
        .context("No authenticated Cassy session; start a factory session first")?;
    let agents = open_agent_store(cas_root).context("Could not open the registered agent store")?;
    let agent = agents
        .get(&session_id)
        .context("The current Cassy session is not registered")?;
    if agent.role != crate::types::AgentRole::Supervisor {
        bail!("External thread authority is available only to the authenticated supervisor.");
    }
    let project_id = crate::cloud::resolve_canonical_id(cas_root)
        .context("This project has no canonical Cloud project identity")?;
    let cloud = crate::cloud::CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    let token = cloud
        .token
        .clone()
        .filter(|token| !token.is_empty())
        .context("External thread authority requires Cassy Cloud login")?;

    let caller = proxy_caller(&agents, &agent)?;
    let violet: Arc<dyn VioletThreadResolver> = build_violet(cas_root, caller)?;
    let journal =
        SqliteRequestJournal::open(cas_root).context("Could not open the request journal")?;
    let service = ExternalWorkService::new(
        journal,
        Arc::new(HttpCloudCoordinationPort::new(cloud.endpoint, token)),
        violet,
        OperationContext {
            project_id,
            registration_id: agent.id,
        },
    );
    let result = service.execute(to_command(command))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn to_command(command: &ExternalWorkCommands) -> ExternalWorkCommand {
    match command {
        ExternalWorkCommands::Claim {
            external_ref,
            request_id,
        } => ExternalWorkCommand::Claim {
            external_ref: external_ref.clone(),
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::ClaimStatus { request_id } => ExternalWorkCommand::ClaimStatus {
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::ReleaseClaim {
            resource_id,
            expected_generation,
            request_id,
        } => ExternalWorkCommand::ReleaseClaim {
            resource_id: resource_id.clone(),
            expected_generation: *expected_generation,
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::TransferClaim {
            resource_id,
            expected_generation,
            to_slot_id,
            offer_ttl_secs,
            request_id,
        } => ExternalWorkCommand::TransferClaim {
            resource_id: resource_id.clone(),
            expected_generation: *expected_generation,
            to_slot_id: to_slot_id.clone(),
            offer_ttl_secs: *offer_ttl_secs,
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::AcceptClaim {
            handoff_id,
            expected_generation,
            request_id,
        } => ExternalWorkCommand::AcceptClaim {
            handoff_id: handoff_id.clone(),
            expected_generation: *expected_generation,
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::RenewClaim {
            resource_id,
            expected_generation,
            request_id,
        } => ExternalWorkCommand::RenewClaim {
            resource_id: resource_id.clone(),
            expected_generation: *expected_generation,
            request_id: request_id.clone(),
        },
        ExternalWorkCommands::ReplyIntent {
            resource_id,
            expected_generation,
            occurrence_id,
            request_id,
        } => ExternalWorkCommand::ReplyIntent {
            resource_id: resource_id.clone(),
            expected_generation: *expected_generation,
            occurrence_id: occurrence_id.clone(),
            request_id: request_id.clone(),
        },
    }
}

#[cfg(feature = "mcp-proxy")]
fn proxy_caller(
    agents: &Arc<dyn crate::store::AgentStore>,
    agent: &crate::types::Agent,
) -> anyhow::Result<cmcp_core::ProxyCaller> {
    let mut active_task_ids = agents
        .list_agent_leases(&agent.id)
        .context("Could not read the supervisor's active task leases")?
        .into_iter()
        .map(|lease| lease.task_id)
        .collect::<Vec<_>>();
    active_task_ids.sort();
    Ok(cmcp_core::ProxyCaller {
        agent_id: agent.id.clone(),
        role: agent.role,
        session_id: agent.id.clone(),
        factory_session: agent.factory_session.clone(),
        active_task_ids,
    })
}

#[cfg(not(feature = "mcp-proxy"))]
fn proxy_caller(
    _agents: &Arc<dyn crate::store::AgentStore>,
    _agent: &crate::types::Agent,
) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(feature = "mcp-proxy")]
struct CliViolet {
    runtime: Mutex<tokio::runtime::Runtime>,
    proxy: Arc<cmcp_core::ProxyEngine>,
    caller: cmcp_core::ProxyCaller,
}

#[cfg(feature = "mcp-proxy")]
impl VioletThreadResolver for CliViolet {
    fn resolve(&self, external_ref: &str, timeout: Duration) -> Result<Value, RemoteError> {
        let args = serde_json::Map::from_iter([("external_ref".to_string(), json!(external_ref))]);
        let runtime = self
            .runtime
            .lock()
            .map_err(|_| RemoteError::unavailable("Violet runtime lock poisoned"))?;
        let result = runtime.block_on(async {
            tokio::time::timeout(
                timeout,
                self.proxy.call_tool(
                    &self.caller,
                    cmcp_core::config::VIOLET_SERVER,
                    "violet_read",
                    Some(args),
                ),
            )
            .await
        });
        // cas-85c1: the shared mapping, so a CLI claim or reconcile retries a
        // reconnecting upstream exactly as the MCP and daemon paths do.
        crate::coordination::external_work::violet_proxy_outcome(result)
    }
}

#[cfg(feature = "mcp-proxy")]
fn build_violet(
    cas_root: &Path,
    caller: cmcp_core::ProxyCaller,
) -> anyhow::Result<Arc<dyn VioletThreadResolver>> {
    let config = crate::mcp::load_proxy_config_for_process(cas_root)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let proxy =
        Arc::new(runtime.block_on(cmcp_core::ProxyEngine::from_configs(config.servers.clone()))?);
    runtime.block_on(crate::mcp::install_proxy_policy(&proxy, &config));
    Ok(Arc::new(CliViolet {
        runtime: Mutex::new(runtime),
        proxy,
        caller,
    }))
}

#[cfg(not(feature = "mcp-proxy"))]
fn build_violet(_cas_root: &Path, _caller: ()) -> anyhow::Result<Arc<dyn VioletThreadResolver>> {
    struct Unavailable;
    impl VioletThreadResolver for Unavailable {
        fn resolve(&self, _external_ref: &str, _timeout: Duration) -> Result<Value, RemoteError> {
            Err(RemoteError::unavailable(
                "this build has no MCP proxy; rebuild with mcp-proxy enabled",
            ))
        }
    }
    Ok(Arc::new(Unavailable))
}

#[cfg(test)]
mod message_test_hooks {
    use super::{Application, Path};
    use crate::hub::secret_auto_delete;
    use crate::ui::factory::daemon::runtime::{delivery, queue_and_events};
    use crate::ui::factory::{self, OperatorReplyPayload, OperatorTurnKind};

    impl Application {
        pub(crate) const OPERATOR_ANSWER: OperatorTurnKind = OperatorTurnKind::Answer;
        pub(crate) const OPERATOR_STATUS: OperatorTurnKind = OperatorTurnKind::Status;
        pub(crate) const OPERATOR_ASK: OperatorTurnKind = OperatorTurnKind::Ask;

        pub(crate) fn decode_operator_reply(
            prompt: &str,
        ) -> serde_json::Result<OperatorReplyPayload> {
            serde_json::from_str(prompt)
        }

        pub(crate) fn schedule_secret_after_use(
            cas_dir: &Path,
            name: &str,
            path: &Path,
            session: &str,
            request_id: i64,
            reply_id: i64,
        ) -> anyhow::Result<()> {
            secret_auto_delete::schedule(
                cas_dir,
                name,
                path,
                session,
                request_id,
                secret_auto_delete::AutoDelete::AfterUse,
            )?;
            secret_auto_delete::bind_reply(cas_dir, request_id, reply_id)
        }

        pub(crate) fn read_row_facts(
            cas_dir: &Path,
            queue: &dyn cas_store::PromptQueueStore,
            tasks: Option<&dyn cas_store::TaskStore>,
            agents: &[cas_types::Agent],
            row: &cas_store::QueuedPrompt,
        ) -> queue_and_events::RowFacts {
            queue_and_events::read_row_facts(cas_dir, queue, tasks, agents, row)
        }

        pub(crate) fn claude_teams_inbox_text(
            text: &str,
            body: &str,
            source: &str,
            notification_id: i64,
        ) -> String {
            delivery::claude_teams_inbox_text(text, body, source, notification_id)
        }

        pub(crate) fn enqueue_context_resume_brief(
            cas_dir: &Path,
            supervisor_name: &str,
            factory_session: Option<&str>,
            worker_name: &str,
        ) -> anyhow::Result<Option<i64>> {
            factory::enqueue_context_resume_brief(
                cas_dir,
                supervisor_name,
                factory_session,
                worker_name,
            )
        }

        pub(crate) fn delivery_marked_ready(task: &cas_types::Task, tip: &str) -> bool {
            factory::delivery_marked_ready(task, tip)
        }

        pub(crate) fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String {
            delivery::pointer_wake_payload(source, notification_id)
        }

        pub(crate) fn pointer_wake_payload_at(
            source: &str,
            notification_id: Option<i64>,
            observed_at: chrono::DateTime<chrono::Utc>,
        ) -> String {
            delivery::pointer_wake_payload_at(source, notification_id, observed_at)
        }

        pub(crate) fn assignment_stale_status(
            cas_dir: &Path,
            prompt: &str,
            recipient: &str,
        ) -> Option<(String, cas_types::TaskStatus)> {
            delivery::assignment_stale_status(cas_dir, prompt, recipient)
        }

        pub(crate) fn enqueue_external_message(
            cas_root: &Path,
            from: &str,
            target: &str,
            message: &str,
            no_wrap: bool,
        ) -> anyhow::Result<i64> {
            factory::enqueue_external_message(cas_root, from, target, message, no_wrap)
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use crate::cli::Cli;

    #[test]
    fn coordination_help_describes_flags_and_fits_eighty_columns() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set("COLUMNS", "60");
        let mut command = Cli::command().term_width(80);
        command.build();
        let coordination = command.find_subcommand("coordination").unwrap();
        let mut findings = Vec::new();
        for subcommand in coordination.get_subcommands() {
            if subcommand.get_name() == "help" {
                continue;
            }
            let error = Cli::command()
                .term_width(80)
                .try_get_matches_from(["cas", "coordination", subcommand.get_name(), "--help"])
                .expect_err("help should exit before dispatching a coordination operation");
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
            let help = error.to_string();
            let normalized = help.split_whitespace().collect::<Vec<_>>().join(" ");
            for line in help.lines().filter(|line| line.chars().count() > 80) {
                findings.push(format!("{}: over 80 columns: {line}", subcommand.get_name()));
            }
            for argument in subcommand
                .get_arguments()
                .filter(|argument| !argument.is_global_set() && argument.get_id() != "help")
            {
                let description = argument
                    .get_help()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
                if description.is_empty() || !normalized.contains(&description) {
                    findings.push(format!(
                        "{}: --{} has no rendered explanation",
                        subcommand.get_name(),
                        argument.get_long().unwrap()
                    ));
                }
                if argument.is_required_set() {
                    let usage = help.split("Options:").next().unwrap();
                    assert!(
                        usage.contains(&format!("--{}", argument.get_long().unwrap())),
                        "required flag missing from usage: {help}"
                    );
                }
            }
        }
        assert!(findings.is_empty(), "{}", findings.join("\n"));
    }
}
