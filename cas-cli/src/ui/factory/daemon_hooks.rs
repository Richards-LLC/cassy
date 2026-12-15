//! Bind the daemon's host callbacks at the factory boundary.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cas_store::{QueuedPrompt, Reminder};
use cas_types::Agent;
use chrono::{DateTime, Local};

use super::MessageAttribution;
use super::daemon::runtime::{
    delivery::{self, DeliveryHost},
    lifecycle::{self, DaemonLifecycleHooks},
};
use super::daemon::services::{self, Host};
use crate::cli::{self, factory::wedged};
use crate::hooks::{
    delivery_provenance,
    handlers::{
        handlers_events::message_display,
        handlers_middle::{self, factory_inbox},
    },
};
use crate::hub;
use crate::ops::fleet;

struct CliHost;

static HOST: CliHost = CliHost;

pub(crate) fn ensure_daemon_host_installed() {
    services::install(&HOST);
    delivery::install(&HOST);
    lifecycle::install(&HOST);
    #[cfg(test)]
    lifecycle::install_test_hooks(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_daemon_host_installed();
    }
}

impl Host for CliHost {
    fn supervise_spawned_daemon(&self, session: &str, child: std::process::Child) {
        if let Some(store) = hub::DaemonExitEvidenceStore::default_for_user() {
            let _ = hub::supervise_spawned_daemon(session, child, store);
        }
    }

    fn hub_root(&self) -> anyhow::Result<PathBuf> {
        hub::HubRuntimePaths::default_for_user().map(|paths| paths.root().to_path_buf())
    }

    fn released_requests(&self, root: &Path, session: &str) -> HashSet<i64> {
        hub::secret_auto_delete::released_requests(root, session)
    }

    fn preferred_worker_registration<'a>(
        &self,
        agents: &'a [Agent],
        name: &str,
    ) -> Option<&'a Agent> {
        wedged::preferred_worker_registration(agents, name)
    }

    fn transcript_has_in_flight_tool_call(&self, path: &Path, cli: cas_mux::SupervisorCli) -> bool {
        wedged::transcript_has_in_flight_tool_call(path, cli)
    }

    fn promotion_from_reminder(&self, root: &Path, reminder: &Reminder) -> anyhow::Result<()> {
        cli::release_adapters::promotion_from_reminder(root, reminder)
    }

    fn record_grok_usage(&self, home: &Path, screen: &str, now: DateTime<Local>) -> Option<String> {
        cli::limits::record_grok_usage(home, screen, now)
    }

    #[cfg(feature = "mcp-proxy")]
    fn violet_credentials(&self) -> std::collections::BTreeMap<String, String> {
        cli::integrate::violet::machine_credential_values().unwrap_or_default()
    }

    #[cfg(feature = "mcp-proxy")]
    fn source_reactions_pass_budget(&self) -> std::time::Duration {
        crate::coordination::source_reactions::PASS_BUDGET
    }

    #[cfg(feature = "mcp-proxy")]
    fn reconcile_source_reactions(
        &self,
        root: &Path,
        registration: &str,
        session: &str,
        deadline: crate::bounded_process::Deadline,
        call: &mut dyn FnMut(
            &str,
            serde_json::Value,
        ) -> Result<serde_json::Value, services::VioletFailure>,
    ) -> anyhow::Result<()> {
        crate::coordination::source_reactions::reconcile_until(
            root,
            registration,
            session,
            &chrono::Utc::now,
            deadline,
            &mut |tool, args| {
                call(tool, args).map_err(|failure| {
                    let mut error = cli::violet_hub::VioletError::local(failure.code, failure.message);
                    error.retryable = failure.retryable;
                    error
                })
            },
        )
    }

    fn redact_secrets(&self, text: String) -> String {
        message_display::redact_secrets(text).0
    }

    fn is_harness_prompt(&self, prompt: &str) -> bool {
        handlers_middle::is_harness_prompt(prompt)
    }

    fn envelope_ids(&self, prompt: &str) -> Vec<i64> {
        factory_inbox::envelope_ids(prompt)
    }

    fn wake_named_ids(&self, prompt: &str) -> Vec<i64> {
        factory_inbox::wake_named_ids(prompt)
    }

    fn inbox_label(
        &self,
        row: &QueuedPrompt,
        senders: &HashMap<String, String>,
        aliases: &[String],
    ) -> &'static str {
        factory_inbox::inbox_lane(row, senders, aliases).label()
    }

    fn register_provenance(
        &self,
        root: &Path,
        recipient: &str,
        payload: &str,
        source: &str,
        id: Option<i64>,
    ) -> std::io::Result<()> {
        delivery_provenance::register(
            root,
            recipient,
            payload,
            delivery_provenance::origin_for_source(source),
            id,
        )
    }
}

impl DeliveryHost for CliHost {
    fn enqueue_commander_message_with_client_ref(
        &self,
        cas_dir: &Path,
        factory_session: &str,
        target: &str,
        text: &str,
        summary: Option<&str>,
        urgent: bool,
        in_reply_to: Option<i64>,
        client_ref: Option<&str>,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome> {
        fleet::enqueue_commander_message_with_client_ref(
            cas_dir, factory_session, target, text, summary, urgent, in_reply_to, client_ref,
            attribution,
        )
    }

    fn operator_stamp(&self, attribution: &MessageAttribution) -> cas_store::OperatorStamp {
        fleet::operator_stamp(attribution)
    }

    fn resume_standby_as_operator(
        &self,
        cas_dir: &Path,
        session: &str,
    ) -> crate::factory_standby::ResumeFuture<'static> {
        let (root, session) = (cas_dir.to_path_buf(), session.to_owned());
        Box::pin(async move {
            let ctx = fleet::FleetContext::operator(&session);
            let core = crate::mcp::CasCore::with_daemon(root, None, None);
            crate::mcp::CasService::new(
                core,
                #[cfg(feature = "mcp-proxy")]
                None,
            )
            .standby_resume(&ctx, &session, None)
            .await
        })
    }

    fn is_reply_queued_ask_unconfirmed(&self, error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<fleet::ReplyQueuedAskUnconfirmed>()
            .is_some()
    }

    #[cfg(test)]
    fn with_reply_queued_marker(
        &self,
        marked: anyhow::Error,
        cause: anyhow::Error,
    ) -> Option<anyhow::Error> {
        let marker = marked.downcast::<fleet::ReplyQueuedAskUnconfirmed>().ok()?;
        Some(cause.context(marker))
    }

    #[cfg(test)]
    fn build_bridge_status(
        &self,
        session: &super::SessionInfo,
        cas_dir: &Path,
        activity_limit: usize,
    ) -> anyhow::Result<serde_json::Value> {
        let status =
            crate::bridge::server::session::build_status_json(session, cas_dir, activity_limit)?;
        Ok(serde_json::to_value(status)?)
    }
}

impl DaemonLifecycleHooks for CliHost {
    fn idle_supervisor_name(&self, root: &Path, session: Option<&str>) -> String {
        use crate::mcp::tools::core::task::lifecycle::supervisor_push;
        cas_project::store::open_agent_store(root)
            .map(|agents| supervisor_push::resolve_notice_recipient(agents.as_ref(), session).name)
            .unwrap_or_else(|_| "the supervisor".to_string())
    }
}

#[cfg(test)]
mod lifecycle_test_hooks {
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;

    use clap::Parser;
    use rmcp::handler::server::wrapper::Parameters;

    use super::CliHost;
    use crate::mcp::{CasCore, CasService};
    use crate::ui::factory::daemon::runtime::{
        lifecycle::{DaemonLifecycleTestHooks, LifecycleTestTools},
        test_mcp_hooks::ToolResult,
    };

    impl DaemonLifecycleTestHooks for CliHost {
        fn verifier_factory_request_timeout(&self) -> std::time::Duration {
            crate::mcp::tools::core::workflow::premerge_verification::VERIFIER_FACTORY_REQUEST_TIMEOUT
        }

        fn parse_cli(&self, argv: Vec<std::ffi::OsString>) -> Result<(), String> {
            crate::cli::Cli::try_parse_from(argv)
                .map(drop)
                .map_err(|error| error.to_string())
        }

        fn required_scope(&self, message: &crate::ui::factory::ClientMessage) -> Option<String> {
            crate::hub::required_scope(message).map(|scope| format!("{scope:?}"))
        }

        fn grok_usage(&self, home: &Path) -> crate::account_registry::usage::AccountUsage {
            crate::cli::limits::grok_usage(home)
        }

        fn read_hold(
            &self,
            store: &dyn cas_store::TaskStore,
            id: &str,
        ) -> Result<Option<cas_types::TaskBlockedHold>, String> {
            crate::mcp::tools::core::task::block_hold::read(store, id)
        }

        fn retire_dead_worker_for_shutdown(
            &self,
            root: &Path,
            name: &str,
            session: Option<&str>,
        ) -> crate::Result<Option<usize>> {
            crate::mcp::tools::service::factory_ops::retire_dead_worker_for_shutdown(
                root, name, session,
            )
        }

        fn record_close_refusal(
            &self,
            root: &Path,
            id: &str,
            result: &Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
        ) -> anyhow::Result<()> {
            crate::mcp::tools::core::task::close_refusal::record(root, id, result)
        }

        fn publish_test_review<'a>(
            &'a self,
            root: &'a Path,
            task_id: &'a str,
            supervisor_id: &'a str,
        ) -> Pin<Box<dyn Future<Output = String> + 'a>> {
            Box::pin(crate::mcp::tools::core::task::repeat_review::publish_test_review(
                root,
                task_id,
                supervisor_id,
            ))
        }

        fn task_tools(&self, root: &Path, agent_id: String) -> Box<dyn LifecycleTestTools> {
            let core = CasCore::with_daemon(root.to_path_buf(), None, None);
            core.set_agent_id_for_testing(agent_id);
            Box::new(TaskTools { core, service: std::cell::OnceCell::new() })
        }
    }

    /// The core answers close directly; the service is built from it once,
    /// on first use, as the tests built it before.
    struct TaskTools {
        core: CasCore,
        service: std::cell::OnceCell<CasService>,
    }

    impl TaskTools {
        fn service(&self) -> &CasService {
            self.service.get_or_init(|| {
                CasService::new(
                    self.core.clone(),
                    #[cfg(feature = "mcp-proxy")]
                    None,
                )
            })
        }
    }

    impl LifecycleTestTools for TaskTools {
        fn task_close(
            &self,
            request: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = ToolResult> + '_>> {
            Box::pin(self.core.cas_task_close(Parameters(serde_json::from_value(request).unwrap())))
        }

        fn factory(
            &self,
            request: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = ToolResult> + '_>> {
            Box::pin(self.service().factory(Parameters(serde_json::from_value(request).unwrap())))
        }

        fn task(&self, request: serde_json::Value) -> Pin<Box<dyn Future<Output = ToolResult> + '_>> {
            Box::pin(self.service().task(Parameters(serde_json::from_value(request).unwrap())))
        }
    }
}
