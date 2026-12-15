//! Application services used by hook handlers. The host supplies the original
//! record types so hook decisions and test fixtures share one representation.

use crate::config::operator_policy::InvocationClass;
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

pub(crate) struct Application;

pub(crate) trait HooksHost {
    type DaemonEvent;
    type DaemonResponse;
    type VerifierSpawnDenial;
    type WorkerGitStatus;
    type SessionManager;
    type SessionMetadata;
    type OrphanReport;
    type TrackedProcessGroup;
    #[cfg(feature = "mcp-proxy")]
    type VioletError;
    #[cfg(test)]
    type Cli;
    #[cfg(test)]
    type WriteRootsChange;
    #[cfg(test)]
    type WorkerPrUrl;
    #[cfg(test)]
    type RegisteredServer;
    #[cfg(test)]
    type ServerState;
    #[cfg(all(test, feature = "mcp-proxy"))]
    type ProxySnapshotCache;
    #[cfg(all(test, feature = "mcp-proxy"))]
    type ProxySnapshotState;

    const DIRECTOR_AGENT_NAME: &'static str;
    const SUPERVISOR_STARTUP_SOURCE: &'static str;

    fn recorded_branches(existing: &str) -> Option<(String, Vec<(String, String)>)>;
    fn recorded_production_branches(existing: &str) -> Option<(String, Vec<String>)>;
    fn classify_invocation(args: &[String]) -> InvocationClass;
    fn recorded_conflicts(root: &Path) -> Vec<String>;
    fn observe_promotion_merge(
        root: &Path,
        cwd: &Path,
        command: &str,
        owner: &str,
    ) -> Option<String>;
    fn session_start_channels(root: &Path, now: DateTime<Utc>) -> Option<String>;
    fn integrations_banner_text(repo_root: &Path) -> Option<String>;

    fn ensure_factory_process_owner(
        store: &dyn AgentStore,
        id: &str,
        incoming_pid: Option<u32>,
        incoming_ppid: Option<u32>,
    ) -> cas_store::Result<()>;
    fn parse_agent_role_hint(role: Option<&str>) -> Option<AgentRole>;
    fn register_session_start_agent(
        root: &Path,
        store: &dyn AgentStore,
        session_id: &str,
        agent_name: Option<&str>,
        agent_role: Option<&str>,
        cc_pid: u32,
        clone_path: Option<&str>,
    ) -> cas_store::Result<(Agent, bool)>;
    fn send_event(root: &Path, event: &Self::DaemonEvent) -> io::Result<Self::DaemonResponse>;
    fn verifier_spawn_denial(
        denial: Self::VerifierSpawnDenial,
        task_id: Option<&str>,
        prefix: &str,
    ) -> String;
    fn repo_answers_to(root: &Path, selector: &str) -> bool;
    fn has_live_agent_named<'a>(agents: impl IntoIterator<Item = &'a Agent>, name: &str) -> bool;
    fn verifier_is_running(agent: &Agent) -> bool;
    fn commander_reply_framing(row: &QueuedPrompt) -> Option<String>;
    fn first_message_provenance(row: &QueuedPrompt) -> String;
    fn collect_worker_git_status(worktree: &Path) -> Self::WorkerGitStatus;
    fn head_sha_for_display(sha: &str) -> &str;

    fn director_merge_alert_task_id(target: &str, text: &str) -> Option<String>;
    fn claude_config_dir_from(home: &Path, env_config_dir: Option<&str>) -> PathBuf;
    fn reap_stranded_native_inbox_copies(session: &str, own_inbox_names: &[String]) -> usize;
    fn scan_factory_orphans(
        root: &Path,
        live_sessions: &HashSet<String>,
        protected_pgids: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> Self::OrphanReport;
    fn process_group_is_live(record: &Self::TrackedProcessGroup) -> bool;
    fn list_process_groups(root: &Path) -> io::Result<Vec<Self::TrackedProcessGroup>>;
    fn metadata_path(session: &str) -> PathBuf;
    fn preferred_epic_id_from_session_metadata() -> Option<String>;
    fn record_supervisor_mcp_call();
    fn supervisor_actionable_idle_minutes(session: &str) -> Option<u64>;

    #[cfg(feature = "mcp-proxy")]
    fn cli_caller(root: Option<&Path>) -> ProxyCaller;
    #[cfg(feature = "mcp-proxy")]
    fn connect_config(root: Option<&Path>) -> Result<ProxyConfig, Self::VioletError>;
    #[cfg(feature = "mcp-proxy")]
    fn decode_tool_result(result: &Value) -> Result<Value, Self::VioletError>;
    #[cfg(feature = "mcp-proxy")]
    async fn install_proxy_policy(engine: &ProxyEngine, config: &ProxyConfig);
    #[cfg(feature = "mcp-proxy")]
    fn read_proxy_catalog_cache(root: &Path) -> io::Result<Vec<u8>>;

    #[cfg(test)]
    fn set_project_write_roots(
        value: &str,
        root: &Path,
        cgroup: &str,
    ) -> anyhow::Result<Self::WriteRootsChange>;
    #[cfg(test)]
    fn run_cli(cli: Self::Cli) -> anyhow::Result<()>;
    #[cfg(test)]
    fn create_metadata(
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        ws_port: Option<u16>,
    ) -> Self::SessionMetadata;
    #[cfg(test)]
    fn claude_teams_inbox_text(
        text: &str,
        body: &str,
        source: &str,
        notification_id: i64,
    ) -> String;
    #[cfg(test)]
    fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String;
    #[cfg(test)]
    fn prepare_pty_machine_delivery(
        root: &Path,
        recipient: &str,
        harness: cas_mux::SupervisorCli,
        source: &str,
        text: &str,
        notification_id: Option<i64>,
    ) -> String;
    #[cfg(test)]
    fn find_registered_server(
        root: &Path,
        handle: &str,
    ) -> io::Result<Option<Self::RegisteredServer>>;
    #[cfg(test)]
    fn write_server_record(root: &Path, record: &Self::RegisteredServer) -> io::Result<()>;
    #[cfg(all(test, feature = "mcp-proxy"))]
    fn proxy_config_fingerprint(config: &ProxyConfig) -> String;
}

pub(super) use cas_runtime::process_liveness::pid_alive;
pub(super) type DaemonEvent = <Application as HooksHost>::DaemonEvent;
pub(super) type DaemonResponse = <Application as HooksHost>::DaemonResponse;
pub(super) type VerifierSpawnDenial = <Application as HooksHost>::VerifierSpawnDenial;
pub(super) type WorkerGitStatus = <Application as HooksHost>::WorkerGitStatus;
pub(super) type SessionManager = <Application as HooksHost>::SessionManager;
pub(super) type SessionMetadata = <Application as HooksHost>::SessionMetadata;
pub(super) type OrphanReport = <Application as HooksHost>::OrphanReport;
pub(super) type TrackedProcessGroup = <Application as HooksHost>::TrackedProcessGroup;
#[cfg(feature = "mcp-proxy")]
pub(super) type VioletError = <Application as HooksHost>::VioletError;
#[cfg(test)]
pub(super) type Cli = <Application as HooksHost>::Cli;
#[cfg(test)]
pub(super) type WriteRootsChange = <Application as HooksHost>::WriteRootsChange;
#[cfg(test)]
pub(super) type WorkerPrUrl = <Application as HooksHost>::WorkerPrUrl;
#[cfg(test)]
pub(super) type RegisteredServer = <Application as HooksHost>::RegisteredServer;
#[cfg(test)]
pub(super) type ServerState = <Application as HooksHost>::ServerState;
#[cfg(all(test, feature = "mcp-proxy"))]
pub(super) type ProxySnapshotCache = <Application as HooksHost>::ProxySnapshotCache;
#[cfg(all(test, feature = "mcp-proxy"))]
pub(super) type ProxySnapshotState = <Application as HooksHost>::ProxySnapshotState;
pub(super) const DIRECTOR_AGENT_NAME: &str = Application::DIRECTOR_AGENT_NAME;
pub(super) const SUPERVISOR_STARTUP_SOURCE: &str = Application::SUPERVISOR_STARTUP_SOURCE;

pub(super) fn recorded_branches(existing: &str) -> Option<(String, Vec<(String, String)>)> {
    Application::recorded_branches(existing)
}

pub(super) fn recorded_production_branches(existing: &str) -> Option<(String, Vec<String>)> {
    Application::recorded_production_branches(existing)
}

pub(super) fn classify_invocation(args: &[String]) -> InvocationClass {
    Application::classify_invocation(args)
}

pub(super) fn recorded_conflicts(root: &Path) -> Vec<String> {
    Application::recorded_conflicts(root)
}

pub(super) fn observe_promotion_merge(
    root: &Path,
    cwd: &Path,
    command: &str,
    owner: &str,
) -> Option<String> {
    Application::observe_promotion_merge(root, cwd, command, owner)
}

pub(super) fn session_start_channels(root: &Path, now: DateTime<Utc>) -> Option<String> {
    Application::session_start_channels(root, now)
}

pub(super) fn integrations_banner_text(repo_root: &Path) -> Option<String> {
    Application::integrations_banner_text(repo_root)
}

pub(super) fn ensure_factory_process_owner(
    store: &dyn AgentStore,
    id: &str,
    incoming_pid: Option<u32>,
    incoming_ppid: Option<u32>,
) -> cas_store::Result<()> {
    Application::ensure_factory_process_owner(store, id, incoming_pid, incoming_ppid)
}

pub(super) fn parse_agent_role_hint(role: Option<&str>) -> Option<AgentRole> {
    Application::parse_agent_role_hint(role)
}

pub(super) fn register_session_start_agent(
    root: &Path,
    store: &dyn AgentStore,
    session_id: &str,
    agent_name: Option<&str>,
    agent_role: Option<&str>,
    cc_pid: u32,
    clone_path: Option<&str>,
) -> cas_store::Result<(Agent, bool)> {
    Application::register_session_start_agent(
        root, store, session_id, agent_name, agent_role, cc_pid, clone_path,
    )
}

pub(super) fn send_event(root: &Path, event: &DaemonEvent) -> io::Result<DaemonResponse> {
    Application::send_event(root, event)
}

pub(super) fn verifier_spawn_denial(
    denial: VerifierSpawnDenial,
    task_id: Option<&str>,
    prefix: &str,
) -> String {
    Application::verifier_spawn_denial(denial, task_id, prefix)
}

pub(super) fn repo_answers_to(root: &Path, selector: &str) -> bool {
    Application::repo_answers_to(root, selector)
}

pub(super) fn has_live_agent_named<'a>(
    agents: impl IntoIterator<Item = &'a Agent>,
    name: &str,
) -> bool {
    Application::has_live_agent_named(agents, name)
}

pub(super) fn verifier_is_running(agent: &Agent) -> bool {
    Application::verifier_is_running(agent)
}

pub(super) fn commander_reply_framing(row: &QueuedPrompt) -> Option<String> {
    Application::commander_reply_framing(row)
}

pub(super) fn first_message_provenance(row: &QueuedPrompt) -> String {
    Application::first_message_provenance(row)
}

pub(super) fn collect_worker_git_status(worktree: &Path) -> WorkerGitStatus {
    Application::collect_worker_git_status(worktree)
}

pub(super) fn head_sha_for_display(sha: &str) -> &str {
    Application::head_sha_for_display(sha)
}

pub(super) fn director_merge_alert_task_id(target: &str, text: &str) -> Option<String> {
    Application::director_merge_alert_task_id(target, text)
}

pub(super) fn claude_config_dir_from(home: &Path, env_config_dir: Option<&str>) -> PathBuf {
    Application::claude_config_dir_from(home, env_config_dir)
}

pub(super) fn reap_stranded_native_inbox_copies(
    session: &str,
    own_inbox_names: &[String],
) -> usize {
    Application::reap_stranded_native_inbox_copies(session, own_inbox_names)
}

pub(super) fn scan_factory_orphans(
    root: &Path,
    live_sessions: &HashSet<String>,
    protected_pgids: &HashSet<u32>,
    worktrees: &HashSet<PathBuf>,
) -> OrphanReport {
    Application::scan_factory_orphans(root, live_sessions, protected_pgids, worktrees)
}

pub(super) fn process_group_is_live(record: &TrackedProcessGroup) -> bool {
    Application::process_group_is_live(record)
}

pub(super) fn list_process_groups(root: &Path) -> io::Result<Vec<TrackedProcessGroup>> {
    Application::list_process_groups(root)
}

pub(super) fn metadata_path(session: &str) -> PathBuf {
    Application::metadata_path(session)
}

pub(super) fn preferred_epic_id_from_session_metadata() -> Option<String> {
    Application::preferred_epic_id_from_session_metadata()
}

pub(super) fn record_supervisor_mcp_call() {
    Application::record_supervisor_mcp_call()
}

pub(super) fn supervisor_actionable_idle_minutes(session: &str) -> Option<u64> {
    Application::supervisor_actionable_idle_minutes(session)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn cli_caller(root: Option<&Path>) -> ProxyCaller {
    Application::cli_caller(root)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn connect_config(root: Option<&Path>) -> Result<ProxyConfig, VioletError> {
    Application::connect_config(root)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn decode_tool_result(result: &Value) -> Result<Value, VioletError> {
    Application::decode_tool_result(result)
}

#[cfg(feature = "mcp-proxy")]
pub(super) async fn install_proxy_policy(engine: &ProxyEngine, config: &ProxyConfig) {
    Application::install_proxy_policy(engine, config).await
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn read_proxy_catalog_cache(root: &Path) -> io::Result<Vec<u8>> {
    Application::read_proxy_catalog_cache(root)
}

#[cfg(test)]
pub(super) fn set_project_write_roots(
    value: &str,
    root: &Path,
    cgroup: &str,
) -> anyhow::Result<WriteRootsChange> {
    Application::set_project_write_roots(value, root, cgroup)
}

#[cfg(test)]
pub(super) fn run_cli(cli: Cli) -> anyhow::Result<()> {
    Application::run_cli(cli)
}

#[cfg(test)]
pub(super) fn create_metadata(
    session: &str,
    pid: u32,
    supervisor: &str,
    workers: &[String],
    epic: Option<&str>,
    project: Option<&str>,
    ws_port: Option<u16>,
) -> SessionMetadata {
    Application::create_metadata(session, pid, supervisor, workers, epic, project, ws_port)
}

#[cfg(test)]
pub(super) fn claude_teams_inbox_text(
    text: &str,
    body: &str,
    source: &str,
    notification_id: i64,
) -> String {
    Application::claude_teams_inbox_text(text, body, source, notification_id)
}

#[cfg(test)]
pub(super) fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String {
    Application::pointer_wake_payload(source, notification_id)
}

#[cfg(test)]
pub(super) fn prepare_pty_machine_delivery(
    root: &Path,
    recipient: &str,
    harness: cas_mux::SupervisorCli,
    source: &str,
    text: &str,
    notification_id: Option<i64>,
) -> String {
    Application::prepare_pty_machine_delivery(
        root,
        recipient,
        harness,
        source,
        text,
        notification_id,
    )
}

#[cfg(test)]
pub(super) fn find_registered_server(
    root: &Path,
    handle: &str,
) -> io::Result<Option<RegisteredServer>> {
    Application::find_registered_server(root, handle)
}

#[cfg(test)]
pub(super) fn write_server_record(root: &Path, record: &RegisteredServer) -> io::Result<()> {
    Application::write_server_record(root, record)
}

#[cfg(all(test, feature = "mcp-proxy"))]
pub(super) fn proxy_config_fingerprint(config: &ProxyConfig) -> String {
    Application::proxy_config_fingerprint(config)
}
