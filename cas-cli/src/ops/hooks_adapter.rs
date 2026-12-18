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
#[cfg(feature = "mcp-proxy")]
use std::{future::Future, pin::Pin};

use crate::cli;
use crate::config::operator_policy::{InvocationClass, InvocationClassifier};
use cas_hooks::integration::{
    self, DaemonEvent, HooksHost, OrphanProcess, OrphanReport, OrphanServer, VerifierSpawnDenial,
    WorkerGitStatus,
};
#[cfg(feature = "mcp-proxy")]
use crate::mcp;
use crate::mcp::tools::core::task::{lifecycle::close_ops::gate_text, repo_context};
use crate::mcp::tools::service::{agent_liveness, agent_search_system::message, factory_ops};
use crate::mcp::{daemon, socket};
use crate::ui::factory::{
    self,
    daemon::runtime::{delivery, queue_and_events, teams},
    orphan_gc, process_groups,
};

struct Host;

static HOST: Host = Host;

pub fn ensure_hooks_host_installed() {
    integration::install(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_hooks_host_installed();
    }
}

impl HooksHost for Host {
    fn director_agent_name(&self) -> &'static str {
        teams::DIRECTOR_AGENT_NAME
    }

    fn supervisor_startup_source(&self) -> &'static str {
        queue_and_events::SUPERVISOR_STARTUP_SOURCE
    }

    fn recorded_branches(&self, existing: &str) -> Option<(String, Vec<(String, String)>)> {
        cli::integrate::neon::recorded_branches(existing)
    }

    fn recorded_production_branches(&self, existing: &str) -> Option<(String, Vec<String>)> {
        cli::integrate::neon::recorded_production_branches(existing)
    }

    fn classify_invocation(&self, args: &[String]) -> InvocationClass {
        cli::operator_classifier::CliInvocationClassifier.classify(args)
    }

    fn recorded_conflicts(&self, root: &Path) -> Vec<String> {
        cli::project_files::recorded_conflicts(root)
    }

    fn observe_promotion_merge(
        &self,
        root: &Path,
        cwd: &Path,
        command: &str,
        owner: &str,
    ) -> Option<String> {
        cli::release_adapters::observe_promotion_merge(root, cwd, command, owner)
    }

    fn session_start_channels(&self, root: &Path, now: DateTime<Utc>) -> Option<String> {
        cli::session_start_channels(root, now)
    }

    fn integrations_banner_text(&self, repo_root: &Path) -> Option<String> {
        use cli::integrate::doctor::{collect_reports, session_start_banner_text};
        session_start_banner_text(&collect_reports(repo_root), true)
    }

    fn ensure_factory_process_owner(
        &self,
        store: &dyn AgentStore,
        id: &str,
        incoming_pid: Option<u32>,
        incoming_ppid: Option<u32>,
    ) -> cas_store::Result<()> {
        daemon::ensure_factory_process_owner(store, id, incoming_pid, incoming_ppid)
    }

    fn parse_agent_role_hint(&self, role: Option<&str>) -> Option<AgentRole> {
        daemon::parse_agent_role_hint(role)
    }

    fn register_session_start_agent(
        &self,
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

    fn send_event(&self, root: &Path, event: DaemonEvent) -> io::Result<()> {
        let event = match event {
            DaemonEvent::SessionStart {
                session_id,
                agent_name,
                agent_role,
                cc_pid,
                clone_path,
            } => socket::DaemonEvent::SessionStart {
                session_id,
                agent_name,
                agent_role,
                cc_pid,
                clone_path,
            },
            DaemonEvent::SessionEnd { session_id, cc_pid } => {
                socket::DaemonEvent::SessionEnd { session_id, cc_pid }
            }
            DaemonEvent::WorkerActivity {
                session_id,
                event_type,
                description,
                entity_id,
            } => socket::DaemonEvent::WorkerActivity {
                session_id,
                event_type,
                description,
                entity_id,
            },
        };
        socket::send_event(root, &event).map(|_| ())
    }

    fn verifier_spawn_denial(
        &self,
        denial: VerifierSpawnDenial,
        task_id: Option<&str>,
        prefix: &str,
    ) -> String {
        use gate_text::VerifierSpawnDenial as GateDenial;
        let denial = match denial {
            VerifierSpawnDenial::RegistryUnavailable => GateDenial::RegistryUnavailable,
            VerifierSpawnDenial::UnregisteredParent => GateDenial::UnregisteredParent,
            VerifierSpawnDenial::InactiveParent => GateDenial::InactiveParent,
            VerifierSpawnDenial::MissingPrompt => GateDenial::MissingPrompt,
            VerifierSpawnDenial::NoUniqueTask => GateDenial::NoUniqueTask,
            VerifierSpawnDenial::DispatchOwnedElsewhere => GateDenial::DispatchOwnedElsewhere,
            VerifierSpawnDenial::DispatchDeadlineElapsed => GateDenial::DispatchDeadlineElapsed,
            VerifierSpawnDenial::NoActiveDispatch => GateDenial::NoActiveDispatch,
            VerifierSpawnDenial::DispatchUnreadable => GateDenial::DispatchUnreadable,
            VerifierSpawnDenial::MissingToolUseId => GateDenial::MissingToolUseId,
            VerifierSpawnDenial::SpawnAlreadyPending => GateDenial::SpawnAlreadyPending,
            VerifierSpawnDenial::HandoffFailed => GateDenial::HandoffFailed,
        };
        gate_text::verifier_spawn_denial(denial, task_id, prefix)
    }

    fn repo_answers_to(&self, root: &Path, selector: &str) -> bool {
        repo_context::repo_answers_to(root, selector)
    }

    fn has_live_agent_named<'a>(
        &self,
        agents: &mut dyn Iterator<Item = &'a Agent>,
        name: &str,
    ) -> bool {
        agent_liveness::has_live_agent_named(agents, name)
    }

    fn verifier_is_running(&self, agent: &Agent) -> bool {
        agent_liveness::verifier_is_running(agent)
    }

    fn commander_reply_framing(&self, root: Option<&Path>, row: &QueuedPrompt) -> Option<String> {
        message::commander_reply_framing(root, row)
    }

    fn first_message_provenance(&self, row: &QueuedPrompt) -> String {
        message::first_message_provenance(row)
    }

    fn collect_worker_git_status(&self, worktree: &Path) -> WorkerGitStatus {
        let status = factory_ops::collect_worker_git_status(worktree);
        let push_state_label = status.push_state_label();
        WorkerGitStatus {
            branch: status.branch,
            head_sha: status.head_sha,
            ahead: status.ahead,
            behind: status.behind,
            base_branch: status.base_branch,
            dirty: status.dirty,
            stash_count: status.stash_count,
            pushed_ref: status.pushed_ref,
            unpushed_commits: status.upstream.map(|(ahead, _)| ahead),
            push_state_label,
            pr_url: status.pr_url.to_string(),
        }
    }

    fn head_sha_for_display<'a>(&self, sha: &'a str) -> &'a str {
        factory_ops::head_sha_for_display(sha)
    }

    fn director_merge_alert_task_id(&self, target: &str, text: &str) -> Option<String> {
        Some(
            delivery::parse_director_prompt(target, text)?
                .merge_alert?
                .task_id,
        )
    }

    fn claude_config_dir_from(&self, home: &Path, env_config_dir: Option<&str>) -> PathBuf {
        teams::claude_config_dir_from(home, env_config_dir)
    }

    fn reap_stranded_native_inbox_copies(
        &self,
        session: &str,
        own_inbox_names: &[String],
    ) -> usize {
        teams::reap_stranded_native_inbox_copies(session, own_inbox_names)
    }

    fn scan_factory_orphans(&self, root: &Path) -> OrphanReport {
        let live_sessions = factory::SessionManager::new()
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|session| session.is_running)
            .map(|session| session.name)
            .collect();
        let live_worker_pgids = process_groups::list(root)
            .unwrap_or_default()
            .into_iter()
            .filter(process_groups::is_live)
            .map(|group| group.pgid)
            .collect();
        let report = orphan_gc::scan(root, &live_sessions, &live_worker_pgids, &HashSet::new());
        OrphanReport {
            squatted_ports: report.squatted_ports(),
            processes: report
                .processes
                .into_iter()
                .map(|process| OrphanProcess {
                    pid: process.pid,
                    command: process.comm,
                    disposition: process.disposition.label(),
                })
                .collect(),
            servers: report
                .servers
                .into_iter()
                .map(|server| OrphanServer {
                    name: server.record.name,
                    pid: server.record.pid,
                    session: server.record.factory_session,
                    disposition: server.disposition.label(),
                })
                .collect(),
        }
    }

    fn session_delivery_mode(&self, session: &str) -> Option<cas_types::DeliveryMode> {
        read_session_metadata(session)
            .ok()
            .map(|metadata| metadata.delivery_mode)
    }

    fn preferred_epic_id_from_session_metadata(&self) -> Option<String> {
        factory::preferred_epic_id_from_session_metadata()
    }

    fn record_supervisor_mcp_call(&self) {
        factory::record_supervisor_mcp_call()
    }

    fn supervisor_actionable_idle_minutes(&self, session: &str) -> Option<u64> {
        let (_, tracker) = factory::supervisor_progress_from_session_metadata_named(session)?;
        Some(tracker.actionable_idle_minutes_at(Utc::now()))
    }

    #[cfg(feature = "mcp-proxy")]
    fn cli_caller(&self, root: Option<&Path>) -> ProxyCaller {
        cli::violet_hub::cli_caller(root)
    }

    #[cfg(feature = "mcp-proxy")]
    fn connect_config(&self, root: Option<&Path>) -> anyhow::Result<ProxyConfig> {
        Ok(cli::violet_hub::connect_config(root)?)
    }

    #[cfg(feature = "mcp-proxy")]
    fn decode_tool_result(&self, result: &Value) -> anyhow::Result<Value> {
        Ok(cli::violet_hub::decode_tool_result(result)?)
    }

    #[cfg(feature = "mcp-proxy")]
    fn install_proxy_policy<'a>(
        &self,
        engine: &'a ProxyEngine,
        config: &'a ProxyConfig,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(mcp::install_proxy_policy(engine, config))
    }

    #[cfg(feature = "mcp-proxy")]
    fn read_proxy_catalog_cache(&self, root: &Path) -> io::Result<Vec<u8>> {
        mcp::read_proxy_catalog_cache(root)
    }
}

fn read_session_metadata(session: &str) -> anyhow::Result<factory::SessionMetadata> {
    let data = std::fs::read_to_string(factory::metadata_path(session))?;
    Ok(serde_json::from_str(&data)?)
}
