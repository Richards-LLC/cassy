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
    SubdirTestApp, SubdirTestCallbacks, SubdirTestMcpHooks,
};
use cas_types::Agent;
use clap::Parser;
use rmcp::handler::server::wrapper::Parameters;
use std::path::Path;

impl SubdirTestMcpHooks for SubdirTestApp {
    type Service = CasService;

    const CALLBACKS: SubdirTestCallbacks = SubdirTestCallbacks {
        awaiting_merge_source: |id| {
            lifecycle_prompt_source(LifecycleTransition::AwaitingMerge, id)
        },
        closed_source: |id| lifecycle_prompt_source(LifecycleTransition::Closed, id),
        verification_dispatch_source_prefix:
            supervisor_push::VERIFICATION_DISPATCH_SOURCE_PREFIX,
        emit_verification_dispatch_handoff: supervisor_push::emit_verification_dispatch_handoff,
        apply_factory_worker_metadata: crate::mcp::daemon::apply_factory_worker_metadata,
        register_agent: |root, id, name| {
            CasCore::with_daemon(root.to_path_buf(), None, None)
                .register_agent(id.into(), name.into(), None)
                .unwrap();
        },
        session_agent_models: |session| crate::hub::session_agent_models(session, &Default::default()),
        queued_message_provenance: message::queued_message_provenance,
        peer_copy_text: message::peer_copy_text,
        wake_attempt_narrative: message::wake_attempt_narrative,
        consume_provenance: crate::hooks::delivery_provenance::consume,
        render_surfaced:
            crate::hooks::handlers::handlers_middle::factory_inbox::render_surfaced,
        handle_user_prompt_submit: crate::hooks::handlers::handle_user_prompt_submit,
        execute_is_wedged: wedged::execute_is_wedged,
        execute_debug: wedged::execute_debug,
        execute_worker_hook: |event| {
            let cli = Cli::try_parse_from(["cas", "hook", event]).unwrap();
            let Some(Commands::Hook(args)) = &cli.command else {
                unreachable!()
            };
            hook::execute(args, &cli)
        },
    };

    async fn publish_test_review(root: &Path, task_id: &str, supervisor_id: &str) -> String {
        repeat_review::publish_test_review(root, task_id, supervisor_id).await
    }

    fn queue_inspector(root: &Path, supervisor_id: String) -> impl Fn(&str) -> String {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing(supervisor_id);
        move |worker| core.inspect_worker_task_queue(worker).unwrap()
    }

    fn service_for_owner(root: &Path, owner: &Agent) -> CasService {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.open_agent_store().unwrap().register(owner).unwrap();
        core.set_agent_id_for_testing(owner.id.clone());
        CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        )
    }

    async fn coordination(service: &CasService, request: serde_json::Value) {
        let request = serde_json::from_value(request).unwrap();
        service.coordination(Parameters(request)).await.unwrap();
    }
}
