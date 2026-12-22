pub mod ci_watch;
mod violet_reactions;
pub mod external_wake;
pub mod merge_line;
pub mod merge_queue_ejection;
#[cfg(any(test, feature = "test-support"))]
pub mod busy_claude_delivery_tests;
mod client_input;
pub mod cloud;
pub mod commander_mirror;
mod quality_turns;
mod provider_refusal;
pub use quality_turns::{backfill_quality_turns, retired_agent};
pub use commander_mirror::MirrorScanState;
pub mod delivery;
pub mod director_refresh;
pub mod external_work_reconcile_jobs;
pub mod factory_jobs;
pub mod relay_jobs;
#[cfg(any(test, feature = "test-support"))]
pub mod relay_jobs_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod delivery_matrix_tests;
pub mod gui_client;
pub mod inject_commands;
#[cfg(any(test, feature = "test-support"))]
pub mod inject_command_tests;
pub mod injection_events;
pub mod lifecycle;
#[cfg(any(test, feature = "test-support"))]
pub mod loop_latency_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod peer_mailbox_wake_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod worker_reply_wake_tests;
pub mod loop_watchdog;
mod output;
pub mod pane_size;
#[cfg(any(test, feature = "test-support"))]
pub mod provisioning_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod reminder_wake_tests;
pub mod queue_and_events;
pub mod relay;
pub mod render_scheduler;
pub mod send_dedupe;
#[cfg(any(test, feature = "test-support"))]
pub mod shutdown_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod supervisor_auto_clear_tests;
pub mod session_summarizer;
pub mod store_worker;
pub mod jobs;
pub mod prompt_queue_jobs;
pub mod teams;
pub mod terminal_exchange;
pub mod violet_activity;
pub mod violet_consumer;
pub mod violet_intake;
pub mod violet_reader;
mod violet_body;
pub mod work_events;
mod ws_client;

/// cas-ac7e (GH #130): the daemon struct holds outstanding urgent wake probes,
/// so their type has to be nameable one level up.
pub use queue_and_events::{
    InboxDeferredWrite, NormalDeliveryProbe, ObservedWorkerExit, UrgentWakeProbe,
};

#[cfg(any(test, feature = "test-support"))]
pub mod supervisor_notice_tests;

pub mod queue_control_jobs;

pub mod delivery_probe_jobs;

pub mod poison_sweep_jobs;
pub mod progress_watchdog;

#[cfg(any(test, feature = "test-support"))]
pub mod supervisor_single_turn_tests;

pub mod supervisor_commands;

#[cfg(any(test, feature = "test-support"))]
pub mod reexec_tests;

/// Application fixtures shared by the daemon's integration-style unit tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_mcp_hooks {
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::{Arc, OnceLock};

    use cas_core::hooks::types::{HookInput, HookOutput, MachinePromptProvenance};
    use cas_mcp::types::{
        CoordinationRequest, FactoryRequest, TaskRequest, VerificationAddRequest,
    };
    use cas_store::{AgentStore, PromptQueueStore, QueuedPrompt, SupervisorQueueStore, TaskStore};
    use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, Verification, VerificationDispatch};
    use chrono::{DateTime, Utc};
    use rmcp::handler::server::wrapper::Parameters;

    use super::super::mcp_hooks::ContextUsage;
    use super::super::reexec::ReexecReceipt;

    pub type ToolResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;
    /// One tool call in flight, borrowing the handle that made it.
    pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolResult> + 'a>>;

    static TEST_HOST: crate::host_slot::Slot<dyn DaemonTestMcpHooks> = OnceLock::new();

    pub fn install<H: DaemonTestMcpHooks + 'static>(host: &'static H) {
        crate::host_slot::install(&TEST_HOST, host as &'static dyn DaemonTestMcpHooks, std::any::TypeId::of::<H>());
    }

    pub fn test_hooks() -> &'static dyn DaemonTestMcpHooks {
        crate::host_slot::get(&TEST_HOST).expect("Cassy daemon test MCP host is not installed")
    }

    /// A lifecycle transition pushed to the owning supervisor.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LifecycleTransition {
        Blocked,
        CloseRejected,
        AwaitingMerge,
        Closed,
    }

    /// The outcome of one lifecycle push.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum LifecyclePushResult {
        Enqueued { notification_id: i64 },
        Recovered { notification_id: i64 },
        AlreadyComplete { notification_id: i64 },
        Superseded,
        NoSupervisor,
    }

    /// The statusline fields read from Claude Code's hook input.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClaudeCodeInput {
        pub session_id: Option<String>,
        pub context_window_size: Option<u64>,
    }

    pub trait DaemonTestMcpHooks: Send + Sync {
        /// The application core over the store at `root`.
        fn core(&self, root: PathBuf) -> Box<dyn TestCore>;

        /// The tool service acting as `agent` in the store at `root`.
        fn service_for(&self, root: &Path, agent: String) -> Box<dyn TestService> {
            let core = self.core(root.to_path_buf());
            core.set_agent_id(agent);
            core.service()
        }

        fn record_blocker_ask(
            &self,
            root: &Path,
            worker: &Agent,
            task_id: &str,
            question: &str,
        ) -> Result<(), String>;
        fn record_supervisor_answer(
            &self,
            root: &Path,
            supervisor: &Agent,
            worker: &Agent,
            task_id: Option<&str>,
            message_id: i64,
        ) -> Result<(), String>;
        fn read_hold(
            &self,
            store: &dyn TaskStore,
            id: &str,
        ) -> Result<Option<TaskBlockedHold>, String>;
        fn verification_wait_note(&self, dispatch_id: &str) -> String;
        #[allow(clippy::too_many_arguments)]
        fn emit_task_lifecycle_transition(
            &self,
            outbox: &dyn SupervisorQueueStore,
            prompts: Option<&dyn PromptQueueStore>,
            agents: &dyn AgentStore,
            task_id: &str,
            title: &str,
            old_status: TaskStatus,
            new_status: TaskStatus,
            actor: &str,
            reason: Option<&str>,
            transition: LifecycleTransition,
            occurrence: &str,
        ) -> Result<LifecyclePushResult, String>;
        #[allow(clippy::too_many_arguments)]
        fn emit_verification_dispatch_handoff(
            &self,
            root: &Path,
            prompts: &dyn PromptQueueStore,
            dispatch_id: &str,
            task_id: &str,
            owner_agent_id: &str,
            deadline: DateTime<Utc>,
            worker: &str,
            close_reason: Option<&str>,
            bound_head: Option<&str>,
            approved_verdict_id: Option<&str>,
        ) -> Result<(), String>;
        fn peer_copy_text(&self, sender: &str, recipient: &str, text: &str) -> String;
        fn shutdown_guards(
            &self,
            root: &Path,
            workers: [&str; 1],
        ) -> Result<Vec<std::fs::File>, String>;
        fn worker_context_usage(
            &self,
            root: &Path,
            agent: &Agent,
            transcript: &Path,
        ) -> Option<ContextUsage>;
        fn transcript_has_in_flight_tool_call(
            &self,
            path: &Path,
            cli: cas_mux::SupervisorCli,
        ) -> bool;
        fn surface_factory_inbox(&self, root: Option<&Path>, input: &HookInput) -> Option<String>;
        fn record_turn_prompt_envelopes(
            &self,
            root: &Path,
            input: &HookInput,
            prompt: &str,
        ) -> Vec<QueuedPrompt>;
        fn handle_user_prompt_submit(
            &self,
            input: &HookInput,
            root: Option<&Path>,
        ) -> Result<HookOutput, cas_runtime::error::MemError>;
        fn cleanup_orphaned_tasks(&self, root: &Path) -> usize;
        fn consume_provenance(
            &self,
            root: &Path,
            recipient: &str,
            payload: &str,
        ) -> Option<MachinePromptProvenance>;
        fn reexec(&self, session: &str, binary: &Path) -> anyhow::Result<ReexecReceipt>;
        fn parse_claude_code_input(&self, input: &str) -> Option<ClaudeCodeInput>;
        /// A hub serving `session`: the relay token, an attach ticket and its router.
        #[allow(clippy::too_many_arguments)]
        fn idle_hub(
            &self,
            session: &str,
            supervisor: &str,
            root: &Path,
            daemon_port: u16,
            now: DateTime<Utc>,
            origin: &str,
            endpoint: &str,
        ) -> (String, String, axum::Router);
    }

    /// One application core; tool calls act as its registered agent.
    pub trait TestCore {
        fn set_agent_id(&self, agent: String);
        /// A tool service over a clone of this core.
        fn service(&self) -> Box<dyn TestService>;
        fn open_agent_store(&self) -> Result<Arc<dyn AgentStore>, rmcp::ErrorData>;
        fn open_task_store(&self) -> Result<Arc<dyn TaskStore>, rmcp::ErrorData>;
        #[allow(clippy::too_many_arguments)]
        fn push_task_lifecycle(
            &self,
            task_id: &str,
            title: &str,
            old_status: TaskStatus,
            new_status: TaskStatus,
            actor: &str,
            reason: Option<&str>,
            transition: LifecycleTransition,
            occurrence: &str,
        ) -> Result<LifecyclePushResult, String>;
        fn return_rejected_merged_delivery(&self, task_id: &str, verdict: &Verification) -> String;
        fn launch_automatic_verifier(
            &self,
            task: &Task,
            dispatch: &VerificationDispatch,
        ) -> Result<Option<std::thread::JoinHandle<()>>, String>;
        /// `request` is the task notes tool's JSON arguments.
        fn task_notes(&self, request: serde_json::Value) -> ToolFuture<'_>;
        fn verification_add(&self, request: Parameters<VerificationAddRequest>) -> ToolFuture<'_>;
    }

    /// One registered caller's tool service.
    pub trait TestService {
        fn coordination(&self, request: Parameters<CoordinationRequest>) -> ToolFuture<'_>;
        fn task(&self, request: Parameters<TaskRequest>) -> ToolFuture<'_>;
        fn factory_request(&self, request: Parameters<FactoryRequest>) -> ToolFuture<'_>;
    }
}
