pub(crate) mod ci_watch;
mod violet_reactions;
pub(crate) mod external_wake;
pub(crate) mod merge_queue_ejection;
#[cfg(test)]
mod busy_claude_delivery_tests;
mod client_input;
mod cloud;
mod commander_mirror;
mod quality_turns;
pub(crate) use quality_turns::{backfill_quality_turns, retired_agent};
pub(crate) use commander_mirror::MirrorScanState;
pub(crate) mod delivery;
pub(crate) mod director_refresh;
pub(crate) mod external_work_reconcile_jobs;
pub(crate) mod factory_jobs;
pub(crate) mod relay_jobs;
#[cfg(test)]
mod relay_jobs_tests;
#[cfg(test)]
mod delivery_matrix_tests;
mod gui_client;
pub(crate) mod inject_commands;
#[cfg(test)]
mod inject_command_tests;
mod injection_events;
pub(crate) mod lifecycle;
#[cfg(test)]
mod loop_latency_tests;
#[cfg(test)]
mod peer_mailbox_wake_tests;
#[cfg(test)]
mod worker_reply_wake_tests;
pub(crate) mod loop_watchdog;
mod output;
pub(super) mod pane_size;
#[cfg(test)]
mod provisioning_tests;
#[cfg(test)]
mod reminder_wake_tests;
pub mod queue_and_events;
pub(super) mod relay;
pub(crate) mod render_scheduler;
pub(crate) mod send_dedupe;
#[cfg(test)]
mod shutdown_tests;
#[cfg(test)]
mod supervisor_auto_clear_tests;
pub(super) mod session_summarizer;
pub(crate) mod store_worker;
pub(crate) mod jobs;
pub(crate) mod prompt_queue_jobs;
pub(crate) mod teams;
pub(super) mod terminal_exchange;
pub(crate) mod violet_activity;
pub(crate) mod violet_consumer;
pub(crate) mod violet_intake;
pub(crate) mod violet_reader;
mod violet_body;
pub(crate) mod work_events;
mod ws_client;

/// cas-ac7e (GH #130): the daemon struct holds outstanding urgent wake probes,
/// so their type has to be nameable one level up.
pub(crate) use queue_and_events::{
    InboxDeferredWrite, NormalDeliveryProbe, ObservedWorkerExit, UrgentWakeProbe,
};

#[cfg(test)]
mod supervisor_notice_tests;

pub(crate) mod queue_control_jobs;

pub(crate) mod delivery_probe_jobs;

pub(crate) mod poison_sweep_jobs;
pub(crate) mod progress_watchdog;

#[cfg(test)]
mod supervisor_single_turn_tests;

pub(crate) mod supervisor_commands;

#[cfg(test)]
pub(super) mod reexec_tests;

/// Application fixtures shared by the daemon's integration-style unit tests.
#[cfg(test)]
pub(crate) mod test_mcp_hooks {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use cas_core::hooks::types::{HookInput, HookOutput, MachinePromptProvenance};
    use cas_mcp::types::{
        CoordinationRequest, FactoryRequest, TaskRequest, VerificationAddRequest,
    };
    use cas_store::{AgentStore, PromptQueueStore, QueuedPrompt, SupervisorQueueStore, TaskStore};
    use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, Verification, VerificationDispatch};
    use chrono::{DateTime, Utc};
    use rmcp::handler::server::wrapper::Parameters;

    use super::super::mcp_hooks::{ContextUsage, Liveness};
    use super::super::reexec::ReexecReceipt;

    pub(crate) struct TestApp;
    pub(crate) type ToolResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;

    pub(crate) trait DaemonTestMcpHooks: Sized {
        type Core;
        type Service;
        type NotesRequest;
        type LifecycleTransition;
        type LifecyclePushResult;
        type Observation;
        type SessionInfo;

        const CALLBACKS: TestCallbacks<Self>;

        fn service_for(root: &Path, agent: String) -> Self::Service {
            let core = (Self::CALLBACKS.core)(root.to_path_buf());
            (Self::CALLBACKS.set_agent_id)(&core, agent);
            (Self::CALLBACKS.service)(core)
        }

        async fn coordination(
            service: &Self::Service,
            request: Parameters<CoordinationRequest>,
        ) -> ToolResult;
        async fn task(service: &Self::Service, request: Parameters<TaskRequest>) -> ToolResult;
        async fn factory_request(
            service: &Self::Service,
            request: Parameters<FactoryRequest>,
        ) -> ToolResult;
        async fn task_notes(
            core: &Self::Core,
            request: Parameters<Self::NotesRequest>,
        ) -> ToolResult;
        async fn verification_add(
            core: &Self::Core,
            request: Parameters<VerificationAddRequest>,
        ) -> ToolResult;
    }

    pub(super) const TEST_HOOKS: TestCallbacks<TestApp> = TestApp::CALLBACKS;
    pub(super) type LifecycleTransition = <TestApp as DaemonTestMcpHooks>::LifecycleTransition;
    pub(super) type LifecyclePushResult = <TestApp as DaemonTestMcpHooks>::LifecyclePushResult;

    pub(crate) struct TestCallbacks<H: DaemonTestMcpHooks> {
        pub core: fn(PathBuf) -> H::Core,
        pub set_agent_id: fn(&H::Core, String),
        pub service: fn(H::Core) -> H::Service,
        pub open_agent_store: fn(&H::Core) -> Result<Arc<dyn AgentStore>, rmcp::ErrorData>,
        pub open_task_store: fn(&H::Core) -> Result<Arc<dyn TaskStore>, rmcp::ErrorData>,
        pub push_task_lifecycle: fn(
            &H::Core,
            &str,
            &str,
            TaskStatus,
            TaskStatus,
            &str,
            Option<&str>,
            H::LifecycleTransition,
            &str,
        ) -> Result<H::LifecyclePushResult, String>,
        pub return_rejected_merged_delivery: fn(&H::Core, &str, &Verification) -> String,
        pub launch_automatic_verifier: fn(
            &H::Core,
            &Task,
            &VerificationDispatch,
        )
            -> Result<Option<std::thread::JoinHandle<()>>, String>,
        pub record_blocker_ask: fn(&Path, &Agent, &str, &str) -> Result<(), String>,
        pub record_supervisor_answer:
            fn(&Path, &Agent, &Agent, Option<&str>, i64) -> Result<(), String>,
        pub read_hold: fn(&dyn TaskStore, &str) -> Result<Option<TaskBlockedHold>, String>,
        pub verification_wait_note: fn(&str) -> String,
        pub emit_task_lifecycle_transition: fn(
            &dyn SupervisorQueueStore,
            Option<&dyn PromptQueueStore>,
            &dyn AgentStore,
            &str,
            &str,
            TaskStatus,
            TaskStatus,
            &str,
            Option<&str>,
            H::LifecycleTransition,
            &str,
        ) -> Result<H::LifecyclePushResult, String>,
        pub emit_verification_dispatch_handoff: fn(
            &Path,
            &dyn PromptQueueStore,
            &str,
            &str,
            &str,
            DateTime<Utc>,
            &str,
            Option<&str>,
            Option<&str>,
            Option<&str>,
        ) -> Result<(), String>,
        pub peer_copy_text: fn(&str, &str, &str) -> String,
        pub shutdown_guards: fn(&Path, [&str; 1]) -> Result<Vec<std::fs::File>, String>,
        pub worker_observation: fn(Liveness, String) -> H::Observation,
        pub worker_context_usage: fn(&Path, &Agent, &Path) -> Option<ContextUsage>,
        pub transcript_has_in_flight_tool_call: fn(&Path, cas_mux::SupervisorCli) -> bool,
        pub surface_factory_inbox: fn(Option<&Path>, &HookInput) -> Option<String>,
        pub record_turn_prompt_envelopes: fn(&Path, &HookInput, &str) -> Vec<QueuedPrompt>,
        pub handle_user_prompt_submit:
            fn(&HookInput, Option<&Path>) -> Result<HookOutput, cas_runtime::error::MemError>,
        pub cleanup_orphaned_tasks: fn(&Path) -> usize,
        pub consume_provenance: fn(&Path, &str, &str) -> Option<MachinePromptProvenance>,
        pub reexec: fn(&str, &Path) -> anyhow::Result<ReexecReceipt>,
        pub parse_claude_code_input: fn(&str) -> Option<H::SessionInfo>,
        pub idle_hub:
            fn(&str, &str, &Path, u16, DateTime<Utc>, &str, &str) -> (String, String, axum::Router),
    }
}
