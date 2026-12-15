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

    pub(crate) type ToolResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;
    /// One tool call in flight, borrowing the handle that made it.
    pub(crate) type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolResult> + 'a>>;

    static TEST_HOST: OnceLock<&'static dyn DaemonTestMcpHooks> = OnceLock::new();

    pub(crate) fn install(host: &'static dyn DaemonTestMcpHooks) {
        let _ = TEST_HOST.set(host);
    }

    pub(crate) fn test_hooks() -> &'static dyn DaemonTestMcpHooks {
        *TEST_HOST.get().expect("Cassy daemon test MCP host is not installed")
    }

    /// A lifecycle transition pushed to the owning supervisor.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum LifecycleTransition {
        Blocked,
        CloseRejected,
        AwaitingMerge,
        Closed,
    }

    /// The outcome of one lifecycle push.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum LifecyclePushResult {
        Enqueued { notification_id: i64 },
        Recovered { notification_id: i64 },
        AlreadyComplete { notification_id: i64 },
        Superseded,
        NoSupervisor,
    }

    /// The statusline fields read from Claude Code's hook input.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct ClaudeCodeInput {
        pub session_id: Option<String>,
        pub context_window_size: Option<u64>,
    }

    pub(crate) trait DaemonTestMcpHooks: Send + Sync {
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
    pub(crate) trait TestCore {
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
    pub(crate) trait TestService {
        fn coordination(&self, request: Parameters<CoordinationRequest>) -> ToolFuture<'_>;
        fn task(&self, request: Parameters<TaskRequest>) -> ToolFuture<'_>;
        fn factory_request(&self, request: Parameters<FactoryRequest>) -> ToolFuture<'_>;
    }
}
