//! Bind hooks to the CLI, MCP and factory services.

use cas_store::{AgentStore, QueuedPrompt};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};
#[cfg(feature = "mcp-proxy")]
use cmcp_core::{ProxyCaller, ProxyEngine, config::Config as ProxyConfig};
#[cfg(feature = "mcp-proxy")]
use serde_json::Value;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::cli;
use crate::config::operator_policy::{InvocationClass, InvocationClassifier};
use crate::hooks::integration::{Application, HooksHost};
#[cfg(feature = "mcp-proxy")]
use crate::mcp;
use crate::mcp::tools::core::task::{lifecycle::close_ops::gate_text, repo_context};
use crate::mcp::tools::service::{agent_liveness, agent_search_system::message, factory_ops};
use crate::mcp::{daemon, socket};
#[cfg(test)]
use crate::ui::factory::server_registry;
use crate::ui::factory::{
    self,
    daemon::runtime::{delivery, queue_and_events, teams},
    orphan_gc, process_groups,
};

impl HooksHost for Application {
    type DaemonEvent = socket::DaemonEvent;
    type DaemonResponse = socket::DaemonResponse;
    type VerifierSpawnDenial = gate_text::VerifierSpawnDenial;
    type WorkerGitStatus = factory_ops::WorkerGitStatus;
    type SessionManager = factory::SessionManager;
    type SessionMetadata = factory::SessionMetadata;
    type OrphanReport = orphan_gc::OrphanReport;
    type TrackedProcessGroup = process_groups::TrackedProcessGroup;
    #[cfg(feature = "mcp-proxy")]
    type VioletError = cli::violet_hub::VioletError;
    #[cfg(test)]
    type Cli = cli::Cli;
    #[cfg(test)]
    type WriteRootsChange = cli::config::operator_ops::WriteRootsChange;
    #[cfg(test)]
    type WorkerPrUrl = factory_ops::WorkerPrUrl;
    #[cfg(test)]
    type RegisteredServer = server_registry::RegisteredServer;
    #[cfg(test)]
    type ServerState = server_registry::ServerState;
    #[cfg(all(test, feature = "mcp-proxy"))]
    type ProxySnapshotCache = mcp::ProxySnapshotCache;
    #[cfg(all(test, feature = "mcp-proxy"))]
    type ProxySnapshotState = mcp::ProxySnapshotState;

    const DIRECTOR_AGENT_NAME: &'static str = teams::DIRECTOR_AGENT_NAME;
    const SUPERVISOR_STARTUP_SOURCE: &'static str = queue_and_events::SUPERVISOR_STARTUP_SOURCE;

    fn recorded_branches(existing: &str) -> Option<(String, Vec<(String, String)>)> {
        cli::integrate::neon::recorded_branches(existing)
    }

    fn recorded_production_branches(existing: &str) -> Option<(String, Vec<String>)> {
        cli::integrate::neon::recorded_production_branches(existing)
    }

    fn classify_invocation(args: &[String]) -> InvocationClass {
        cli::operator_classifier::CliInvocationClassifier.classify(args)
    }

    fn recorded_conflicts(root: &Path) -> Vec<String> {
        cli::project_files::recorded_conflicts(root)
    }

    fn observe_promotion_merge(
        root: &Path,
        cwd: &Path,
        command: &str,
        owner: &str,
    ) -> Option<String> {
        cli::release_adapters::observe_promotion_merge(root, cwd, command, owner)
    }

    fn session_start_channels(root: &Path, now: DateTime<Utc>) -> Option<String> {
        cli::session_start_channels(root, now)
    }

    fn integrations_banner_text(repo_root: &Path) -> Option<String> {
        use cli::integrate::doctor::{collect_reports, session_start_banner_text};
        session_start_banner_text(&collect_reports(repo_root), true)
    }

    fn ensure_factory_process_owner(
        store: &dyn AgentStore,
        id: &str,
        incoming_pid: Option<u32>,
        incoming_ppid: Option<u32>,
    ) -> cas_store::Result<()> {
        daemon::ensure_factory_process_owner(store, id, incoming_pid, incoming_ppid)
    }

    fn parse_agent_role_hint(role: Option<&str>) -> Option<AgentRole> {
        daemon::parse_agent_role_hint(role)
    }

    fn register_session_start_agent(
        root: &Path,
        store: &dyn AgentStore,
        session_id: &str,
        agent_name: Option<&str>,
        agent_role: Option<&str>,
        cc_pid: u32,
        clone_path: Option<&str>,
    ) -> cas_store::Result<(Agent, bool)> {
        daemon::register_session_start_agent(
            root, store, session_id, agent_name, agent_role, cc_pid, clone_path,
        )
    }

    fn send_event(root: &Path, event: &Self::DaemonEvent) -> io::Result<Self::DaemonResponse> {
        socket::send_event(root, event)
    }

    fn verifier_spawn_denial(
        denial: Self::VerifierSpawnDenial,
        task_id: Option<&str>,
        prefix: &str,
    ) -> String {
        gate_text::verifier_spawn_denial(denial, task_id, prefix)
    }

    fn repo_answers_to(root: &Path, selector: &str) -> bool {
        repo_context::repo_answers_to(root, selector)
    }

    fn has_live_agent_named<'a>(agents: impl IntoIterator<Item = &'a Agent>, name: &str) -> bool {
        agent_liveness::has_live_agent_named(agents, name)
    }

    fn verifier_is_running(agent: &Agent) -> bool {
        agent_liveness::verifier_is_running(agent)
    }

    fn commander_reply_framing(row: &QueuedPrompt) -> Option<String> {
        message::commander_reply_framing(row)
    }

    fn first_message_provenance(row: &QueuedPrompt) -> String {
        message::first_message_provenance(row)
    }

    fn collect_worker_git_status(worktree: &Path) -> Self::WorkerGitStatus {
        factory_ops::collect_worker_git_status(worktree)
    }

    fn head_sha_for_display(sha: &str) -> &str {
        factory_ops::head_sha_for_display(sha)
    }

    fn director_merge_alert_task_id(target: &str, text: &str) -> Option<String> {
        Some(
            delivery::parse_director_prompt(target, text)?
                .merge_alert?
                .task_id,
        )
    }

    fn claude_config_dir_from(home: &Path, env_config_dir: Option<&str>) -> PathBuf {
        teams::claude_config_dir_from(home, env_config_dir)
    }

    fn reap_stranded_native_inbox_copies(session: &str, own_inbox_names: &[String]) -> usize {
        teams::reap_stranded_native_inbox_copies(session, own_inbox_names)
    }

    fn scan_factory_orphans(
        root: &Path,
        live_sessions: &HashSet<String>,
        protected_pgids: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> Self::OrphanReport {
        orphan_gc::scan(root, live_sessions, protected_pgids, worktrees)
    }

    fn process_group_is_live(record: &Self::TrackedProcessGroup) -> bool {
        process_groups::is_live(record)
    }

    fn list_process_groups(root: &Path) -> io::Result<Vec<Self::TrackedProcessGroup>> {
        process_groups::list(root)
    }

    fn metadata_path(session: &str) -> PathBuf {
        factory::metadata_path(session)
    }

    fn preferred_epic_id_from_session_metadata() -> Option<String> {
        factory::preferred_epic_id_from_session_metadata()
    }

    fn record_supervisor_mcp_call() {
        factory::record_supervisor_mcp_call()
    }

    fn supervisor_actionable_idle_minutes(session: &str) -> Option<u64> {
        let (_, tracker) = factory::supervisor_progress_from_session_metadata_named(session)?;
        Some(tracker.actionable_idle_minutes_at(Utc::now()))
    }

    #[cfg(feature = "mcp-proxy")]
    fn cli_caller(root: Option<&Path>) -> ProxyCaller {
        cli::violet_hub::cli_caller(root)
    }

    #[cfg(feature = "mcp-proxy")]
    fn connect_config(root: Option<&Path>) -> Result<ProxyConfig, Self::VioletError> {
        cli::violet_hub::connect_config(root)
    }

    #[cfg(feature = "mcp-proxy")]
    fn decode_tool_result(result: &Value) -> Result<Value, Self::VioletError> {
        cli::violet_hub::decode_tool_result(result)
    }

    #[cfg(feature = "mcp-proxy")]
    async fn install_proxy_policy(engine: &ProxyEngine, config: &ProxyConfig) {
        mcp::install_proxy_policy(engine, config).await
    }

    #[cfg(feature = "mcp-proxy")]
    fn read_proxy_catalog_cache(root: &Path) -> io::Result<Vec<u8>> {
        mcp::read_proxy_catalog_cache(root)
    }

    #[cfg(test)]
    fn set_project_write_roots(
        value: &str,
        root: &Path,
        cgroup: &str,
    ) -> anyhow::Result<Self::WriteRootsChange> {
        cli::config::operator_ops::set_project_write_roots(value, root, cgroup)
    }

    #[cfg(test)]
    fn run_cli(cli: Self::Cli) -> anyhow::Result<()> {
        cli::run(cli)
    }

    #[cfg(test)]
    fn create_metadata(
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        ws_port: Option<u16>,
    ) -> Self::SessionMetadata {
        factory::create_metadata(session, pid, supervisor, workers, epic, project, ws_port)
    }

    #[cfg(test)]
    fn claude_teams_inbox_text(
        text: &str,
        body: &str,
        source: &str,
        notification_id: i64,
    ) -> String {
        delivery::claude_teams_inbox_text(text, body, source, notification_id)
    }

    #[cfg(test)]
    fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String {
        delivery::pointer_wake_payload(source, notification_id)
    }

    #[cfg(test)]
    fn prepare_pty_machine_delivery(
        root: &Path,
        recipient: &str,
        harness: cas_mux::SupervisorCli,
        source: &str,
        text: &str,
        notification_id: Option<i64>,
    ) -> String {
        delivery::prepare_pty_machine_delivery(
            root,
            recipient,
            harness,
            source,
            text,
            notification_id,
        )
    }

    #[cfg(test)]
    fn find_registered_server(
        root: &Path,
        handle: &str,
    ) -> io::Result<Option<Self::RegisteredServer>> {
        server_registry::find(root, handle)
    }

    #[cfg(test)]
    fn write_server_record(root: &Path, record: &Self::RegisteredServer) -> io::Result<()> {
        server_registry::write_record(root, record)
    }

    #[cfg(all(test, feature = "mcp-proxy"))]
    fn proxy_config_fingerprint(config: &ProxyConfig) -> String {
        mcp::proxy_config_fingerprint(config)
    }
}
