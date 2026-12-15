//! Application services and data used across the hook boundary.

use crate::config::operator_policy::InvocationClass;
use cas_store::{AgentStore, QueuedPrompt};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};
#[cfg(feature = "mcp-proxy")]
use cmcp_core::{ProxyCaller, ProxyEngine, config::Config as ProxyConfig};
#[cfg(feature = "mcp-proxy")]
use serde_json::Value;
#[cfg(all(test, feature = "mcp-proxy"))]
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(feature = "mcp-proxy")]
use std::{future::Future, pin::Pin};

use std::sync::OnceLock;

static HOST: OnceLock<&'static dyn HooksHost> = OnceLock::new();

pub(crate) fn install(host: &'static dyn HooksHost) {
    let _ = HOST.set(host);
}

pub(super) fn host() -> &'static dyn HooksHost {
    *HOST.get().expect("Cassy hooks host is not installed")
}

pub(crate) enum DaemonEvent {
    SessionStart {
        session_id: String,
        agent_name: Option<String>,
        agent_role: Option<String>,
        cc_pid: u32,
        clone_path: Option<String>,
    },
    SessionEnd {
        session_id: String,
        cc_pid: Option<u32>,
    },
    WorkerActivity {
        session_id: String,
        event_type: String,
        description: String,
        entity_id: Option<String>,
    },
}

pub(crate) enum VerifierSpawnDenial {
    RegistryUnavailable,
    UnregisteredParent,
    InactiveParent,
    MissingPrompt,
    NoUniqueTask,
    DispatchOwnedElsewhere,
    DispatchDeadlineElapsed,
    NoActiveDispatch,
    DispatchUnreadable,
    MissingToolUseId,
    SpawnAlreadyPending,
    HandoffFailed,
}

/// The Git state used in a worker's Stop-hook checkpoint.
pub(crate) struct WorkerGitStatus {
    pub branch: String,
    pub head_sha: String,
    pub ahead: usize,
    pub behind: usize,
    pub base_branch: String,
    pub dirty: Option<bool>,
    pub stash_count: Option<usize>,
    pub pushed_ref: String,
    pub unpushed_commits: Option<usize>,
    pub push_state_label: String,
    pub pr_url: String,
}

pub(crate) struct OrphanReport {
    pub processes: Vec<OrphanProcess>,
    pub servers: Vec<OrphanServer>,
    pub squatted_ports: Vec<u16>,
}

impl OrphanReport {
    pub(super) fn is_empty(&self) -> bool {
        self.processes.is_empty() && self.servers.is_empty()
    }
}

pub(crate) struct OrphanProcess {
    pub pid: u32,
    pub command: String,
    pub disposition: &'static str,
}

pub(crate) struct OrphanServer {
    pub name: String,
    pub pid: u32,
    pub session: Option<String>,
    pub disposition: &'static str,
}

pub(crate) trait HooksHost: Send + Sync {
    fn director_agent_name(&self) -> &'static str;
    fn supervisor_startup_source(&self) -> &'static str;

    fn recorded_branches(&self, existing: &str) -> Option<(String, Vec<(String, String)>)>;
    fn recorded_production_branches(&self, existing: &str) -> Option<(String, Vec<String>)>;
    fn classify_invocation(&self, args: &[String]) -> InvocationClass;
    fn recorded_conflicts(&self, root: &Path) -> Vec<String>;
    fn observe_promotion_merge(
        &self,
        root: &Path,
        cwd: &Path,
        command: &str,
        owner: &str,
    ) -> Option<String>;
    fn session_start_channels(&self, root: &Path, now: DateTime<Utc>) -> Option<String>;
    fn integrations_banner_text(&self, repo_root: &Path) -> Option<String>;

    fn ensure_factory_process_owner(
        &self,
        store: &dyn AgentStore,
        id: &str,
        incoming_pid: Option<u32>,
        incoming_ppid: Option<u32>,
    ) -> cas_store::Result<()>;
    fn parse_agent_role_hint(&self, role: Option<&str>) -> Option<AgentRole>;
    fn register_session_start_agent(
        &self,
        root: &Path,
        store: &dyn AgentStore,
        session_id: &str,
        agent_name: Option<&str>,
        agent_role: Option<&str>,
        cc_pid: u32,
        clone_path: Option<&str>,
    ) -> cas_store::Result<(Agent, bool)>;
    fn send_event(&self, root: &Path, event: DaemonEvent) -> io::Result<()>;
    fn verifier_spawn_denial(
        &self,
        denial: VerifierSpawnDenial,
        task_id: Option<&str>,
        prefix: &str,
    ) -> String;
    fn repo_answers_to(&self, root: &Path, selector: &str) -> bool;
    fn has_live_agent_named<'a>(
        &self,
        agents: &mut dyn Iterator<Item = &'a Agent>,
        name: &str,
    ) -> bool;
    fn verifier_is_running(&self, agent: &Agent) -> bool;
    fn commander_reply_framing(&self, row: &QueuedPrompt) -> Option<String>;
    fn first_message_provenance(&self, row: &QueuedPrompt) -> String;
    fn collect_worker_git_status(&self, worktree: &Path) -> WorkerGitStatus;
    fn head_sha_for_display<'a>(&self, sha: &'a str) -> &'a str;

    fn director_merge_alert_task_id(&self, target: &str, text: &str) -> Option<String>;
    fn claude_config_dir_from(&self, home: &Path, env_config_dir: Option<&str>) -> PathBuf;
    fn reap_stranded_native_inbox_copies(&self, session: &str, own_inbox_names: &[String])
    -> usize;
    fn scan_factory_orphans(&self, root: &Path) -> OrphanReport;
    fn session_delivery_mode(&self, session: &str) -> Option<cas_types::DeliveryMode>;
    fn preferred_epic_id_from_session_metadata(&self) -> Option<String>;
    fn record_supervisor_mcp_call(&self);
    fn supervisor_actionable_idle_minutes(&self, session: &str) -> Option<u64>;

    #[cfg(feature = "mcp-proxy")]
    fn cli_caller(&self, root: Option<&Path>) -> ProxyCaller;
    #[cfg(feature = "mcp-proxy")]
    fn connect_config(&self, root: Option<&Path>) -> anyhow::Result<ProxyConfig>;
    #[cfg(feature = "mcp-proxy")]
    fn decode_tool_result(&self, result: &Value) -> anyhow::Result<Value>;
    #[cfg(feature = "mcp-proxy")]
    fn install_proxy_policy<'a>(
        &self,
        engine: &'a ProxyEngine,
        config: &'a ProxyConfig,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    #[cfg(feature = "mcp-proxy")]
    fn read_proxy_catalog_cache(&self, root: &Path) -> io::Result<Vec<u8>>;

    #[cfg(test)]
    fn set_project_write_roots(&self, value: &str, root: &Path, cgroup: &str)
    -> anyhow::Result<()>;
    #[cfg(test)]
    fn run_cli(&self, args: &[&str]) -> anyhow::Result<()>;
    #[cfg(test)]
    fn write_session_metadata(
        &self,
        session: &str,
        pid: u32,
        epic: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<()>;
    #[cfg(test)]
    fn session_has_supervisor_mcp_call(&self, session: &str) -> anyhow::Result<bool>;
    #[cfg(test)]
    fn claude_teams_inbox_text(
        &self,
        text: &str,
        body: &str,
        source: &str,
        notification_id: i64,
    ) -> String;
    #[cfg(test)]
    fn pointer_wake_payload(&self, source: &str, notification_id: Option<i64>) -> String;
    #[cfg(test)]
    fn prepare_pty_machine_delivery(
        &self,
        root: &Path,
        recipient: &str,
        harness: cas_mux::SupervisorCli,
        source: &str,
        text: &str,
        notification_id: Option<i64>,
    ) -> String;
    #[cfg(test)]
    fn register_orphan_server(
        &self,
        root: &Path,
        id: &str,
        name: &str,
        pid: u32,
        port: u16,
        session: &str,
    ) -> io::Result<()>;
    #[cfg(test)]
    fn server_is_registered(&self, root: &Path, id: &str) -> io::Result<bool>;
    #[cfg(all(test, feature = "mcp-proxy"))]
    fn write_proxy_snapshot_fixture(
        &self,
        root: &Path,
        config: &ProxyConfig,
        catalog: BTreeMap<String, Vec<String>>,
    ) -> anyhow::Result<()>;
}

pub(super) use cas_runtime::process_liveness::pid_alive;

pub(super) fn recorded_branches(existing: &str) -> Option<(String, Vec<(String, String)>)> {
    host().recorded_branches(existing)
}

pub(super) fn recorded_production_branches(existing: &str) -> Option<(String, Vec<String>)> {
    host().recorded_production_branches(existing)
}

pub(super) fn classify_invocation(args: &[String]) -> InvocationClass {
    host().classify_invocation(args)
}

pub(super) fn recorded_conflicts(root: &Path) -> Vec<String> {
    host().recorded_conflicts(root)
}

pub(super) fn observe_promotion_merge(
    root: &Path,
    cwd: &Path,
    command: &str,
    owner: &str,
) -> Option<String> {
    host().observe_promotion_merge(root, cwd, command, owner)
}

pub(super) fn session_start_channels(root: &Path, now: DateTime<Utc>) -> Option<String> {
    host().session_start_channels(root, now)
}

pub(super) fn integrations_banner_text(repo_root: &Path) -> Option<String> {
    host().integrations_banner_text(repo_root)
}

pub(super) fn ensure_factory_process_owner(
    store: &dyn AgentStore,
    id: &str,
    incoming_pid: Option<u32>,
    incoming_ppid: Option<u32>,
) -> cas_store::Result<()> {
    host().ensure_factory_process_owner(store, id, incoming_pid, incoming_ppid)
}

pub(super) fn parse_agent_role_hint(role: Option<&str>) -> Option<AgentRole> {
    host().parse_agent_role_hint(role)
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
    host().register_session_start_agent(
        root, store, session_id, agent_name, agent_role, cc_pid, clone_path,
    )
}

pub(super) fn send_event(root: &Path, event: DaemonEvent) -> io::Result<()> {
    host().send_event(root, event)
}

pub(super) fn verifier_spawn_denial(
    denial: VerifierSpawnDenial,
    task_id: Option<&str>,
    prefix: &str,
) -> String {
    host().verifier_spawn_denial(denial, task_id, prefix)
}

pub(super) fn repo_answers_to(root: &Path, selector: &str) -> bool {
    host().repo_answers_to(root, selector)
}

pub(super) fn has_live_agent_named<'a>(
    agents: impl IntoIterator<Item = &'a Agent>,
    name: &str,
) -> bool {
    host().has_live_agent_named(&mut agents.into_iter(), name)
}

pub(super) fn verifier_is_running(agent: &Agent) -> bool {
    host().verifier_is_running(agent)
}

pub(super) fn commander_reply_framing(row: &QueuedPrompt) -> Option<String> {
    host().commander_reply_framing(row)
}

pub(super) fn first_message_provenance(row: &QueuedPrompt) -> String {
    host().first_message_provenance(row)
}

pub(super) fn collect_worker_git_status(worktree: &Path) -> WorkerGitStatus {
    host().collect_worker_git_status(worktree)
}

pub(super) fn head_sha_for_display(sha: &str) -> &str {
    host().head_sha_for_display(sha)
}

pub(super) fn director_merge_alert_task_id(target: &str, text: &str) -> Option<String> {
    host().director_merge_alert_task_id(target, text)
}

pub(super) fn claude_config_dir_from(home: &Path, env_config_dir: Option<&str>) -> PathBuf {
    host().claude_config_dir_from(home, env_config_dir)
}

pub(super) fn reap_stranded_native_inbox_copies(
    session: &str,
    own_inbox_names: &[String],
) -> usize {
    host().reap_stranded_native_inbox_copies(session, own_inbox_names)
}

pub(super) fn preferred_epic_id_from_session_metadata() -> Option<String> {
    host().preferred_epic_id_from_session_metadata()
}

pub(super) fn record_supervisor_mcp_call() {
    host().record_supervisor_mcp_call()
}

pub(super) fn supervisor_actionable_idle_minutes(session: &str) -> Option<u64> {
    host().supervisor_actionable_idle_minutes(session)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn cli_caller(root: Option<&Path>) -> ProxyCaller {
    host().cli_caller(root)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn connect_config(root: Option<&Path>) -> anyhow::Result<ProxyConfig> {
    host().connect_config(root)
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn decode_tool_result(result: &Value) -> anyhow::Result<Value> {
    host().decode_tool_result(result)
}

#[cfg(feature = "mcp-proxy")]
pub(super) async fn install_proxy_policy(engine: &ProxyEngine, config: &ProxyConfig) {
    host().install_proxy_policy(engine, config).await
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn read_proxy_catalog_cache(root: &Path) -> io::Result<Vec<u8>> {
    host().read_proxy_catalog_cache(root)
}

#[cfg(test)]
pub(super) fn claude_teams_inbox_text(
    text: &str,
    body: &str,
    source: &str,
    notification_id: i64,
) -> String {
    host().claude_teams_inbox_text(text, body, source, notification_id)
}

#[cfg(test)]
pub(super) fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String {
    host().pointer_wake_payload(source, notification_id)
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
    host().prepare_pty_machine_delivery(root, recipient, harness, source, text, notification_id)
}
