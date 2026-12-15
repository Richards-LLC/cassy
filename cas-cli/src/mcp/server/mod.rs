//! The factory UI's subdirectory tests reach the MCP server through these
//! callbacks.

use crate::mcp::CasCore;
use crate::cli::{Cli, Commands, factory::wedged, hook};
use crate::mcp::tools::core::task::{
    lifecycle::supervisor_push::{self, LifecycleTransition, lifecycle_prompt_source},
    repeat_review,
};
use crate::mcp::tools::service::{CasService, agent_search_system::message};
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::{
    SubdirTestMcpHooks, SubdirTestService,
};
use cas_core::hooks::types::{HookInput, HookOutput, MachinePromptProvenance};
use cas_store::{ObservationStatus, PromptQueueStore, QueuedPrompt, WakeAttempt};
use cas_types::Agent;
use chrono::{DateTime, Utc};
use clap::Parser;
use rmcp::handler::server::wrapper::Parameters;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

struct SubdirHost;

static HOST: SubdirHost = SubdirHost;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before the test harness starts any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::install(
            &super::HOST,
        );
    }
}

/// The owner's registered service, answering coordination requests.
struct OwnerService(CasService);

impl SubdirTestService for OwnerService {
    fn coordination(
        &self,
        request: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(async move {
            let request = serde_json::from_value(request).unwrap();
            self.0.coordination(Parameters(request)).await.unwrap();
        })
    }
}

impl SubdirTestMcpHooks for SubdirHost {
    fn publish_test_review<'a>(
        &'a self,
        root: &'a Path,
        task_id: &'a str,
        supervisor_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = String> + 'a>> {
        Box::pin(repeat_review::publish_test_review(root, task_id, supervisor_id))
    }

    fn queue_inspector(&self, root: &Path, supervisor_id: String) -> Box<dyn Fn(&str) -> String> {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing(supervisor_id);
        Box::new(move |worker: &str| core.inspect_worker_task_queue(worker).unwrap())
    }

    fn service_for_owner(&self, root: &Path, owner: &Agent) -> Box<dyn SubdirTestService> {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.open_agent_store().unwrap().register(owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        Box::new(OwnerService(CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        )))
    }

    fn awaiting_merge_source(&self, id: i64) -> String {
        lifecycle_prompt_source(LifecycleTransition::AwaitingMerge, id)
    }

    fn closed_source(&self, id: i64) -> String {
        lifecycle_prompt_source(LifecycleTransition::Closed, id)
    }

    fn verification_dispatch_source_prefix(&self) -> &'static str {
        supervisor_push::VERIFICATION_DISPATCH_SOURCE_PREFIX
    }

    fn emit_verification_dispatch_handoff(
        &self,
        root: &Path,
        queue: &dyn PromptQueueStore,
        dispatch_id: &str,
        task_id: &str,
        owner_agent_id: &str,
        deadline: DateTime<Utc>,
        worker: &str,
        close_reason: Option<&str>,
        bound_head: Option<&str>,
        approved_verdict_id: Option<&str>,
    ) -> Result<(), String> {
        supervisor_push::emit_verification_dispatch_handoff(
            root,
            queue,
            dispatch_id,
            task_id,
            owner_agent_id,
            deadline,
            worker,
            close_reason,
            bound_head,
            approved_verdict_id,
        )
    }

    fn apply_factory_worker_metadata(&self, agent: &mut Agent, session: Option<&str>) {
        crate::mcp::daemon::apply_factory_worker_metadata(agent, session)
    }

    fn register_agent(&self, root: &Path, id: &str, name: &str) {
        CasCore::with_daemon(root.to_path_buf(), None, None)
            .register_agent(id.into(), name.into(), None)
            .unwrap();
    }

    fn session_agent_models(
        &self,
        session: &crate::ui::factory::SessionInfo,
    ) -> Vec<crate::agent_model::AgentModel> {
        crate::hub::session_agent_models(session, &Default::default())
    }

    fn queued_message_provenance(&self, message: &QueuedPrompt) -> String {
        message::queued_message_provenance(message)
    }

    fn peer_copy_text(&self, from: &str, to: &str, text: &str) -> String {
        message::peer_copy_text(from, to, text)
    }

    fn wake_attempt_narrative(&self, attempt: WakeAttempt, wake: ObservationStatus) -> String {
        message::wake_attempt_narrative(attempt, wake)
    }

    fn consume_provenance(
        &self,
        root: &Path,
        recipient: &str,
        payload: &str,
    ) -> Option<MachinePromptProvenance> {
        crate::hooks::delivery_provenance::consume(root, recipient, payload)
    }

    fn render_surfaced(&self, rows: &[QueuedPrompt]) -> String {
        crate::hooks::handlers::handlers_middle::factory_inbox::render_surfaced(rows)
    }

    fn handle_user_prompt_submit(
        &self,
        input: &HookInput,
        root: Option<&Path>,
    ) -> Result<HookOutput, cas_runtime::error::MemError> {
        crate::hooks::handlers::handle_user_prompt_submit(input, root)
    }

    fn execute_is_wedged(&self, root: Option<&Path>, worker: &str, json: bool) -> anyhow::Result<()> {
        wedged::execute_is_wedged(root, worker, json)
    }

    fn execute_debug(&self, root: Option<&Path>, worker: &str, tail: usize) -> anyhow::Result<()> {
        wedged::execute_debug(root, worker, tail)
    }

    fn execute_worker_hook(&self, event: &str) -> anyhow::Result<()> {
        let cli = Cli::try_parse_from(["cas", "hook", event]).unwrap();
        let Some(Commands::Hook(args)) = &cli.command else {
            unreachable!()
        };
        hook::execute(args, &cli)
    }
}
