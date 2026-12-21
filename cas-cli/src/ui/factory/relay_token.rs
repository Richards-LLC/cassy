//! The Commander relay token lives in `cas_factory_runtime`; this half binds
//! the hub's factory hooks to the factory runtime.
pub use cas_factory_runtime::factory::relay_token::*;

use std::path::{Path, PathBuf};

use super::daemon::runtime::supervisor_commands::Birth;
use super::model_catalog::{self, ModelList};
use super::supervisor_commands::{SupervisorCommand, SupervisorCommandPhase};
use super::{EndedSession, SessionInfo, SessionManager, SessionMetadata};
use crate::hub::factory_hooks::HubFactoryHooks;
use cas_mux::SupervisorCli;
use std::io;

struct HubFactoryHost;

static HUB_FACTORY_HOST: HubFactoryHost = HubFactoryHost;

/// Install this application as the hub's factory host. Loading the library
/// already did on Linux and macOS.
pub(crate) fn install_hub_factory_host() {
    use crate::hub::factory_hooks;
    factory_hooks::install_factory_host(&HUB_FACTORY_HOST);
    #[cfg(test)]
    factory_hooks::install_factory_test_host(&HUB_FACTORY_HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod hub_host_load_time_install {
    // The loader calls this before `main` and before any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_hub_factory_host();
    }
}

impl HubFactoryHooks for HubFactoryHost {
    fn list_sessions(&self) -> io::Result<Vec<SessionInfo>> {
        SessionManager::new().list_sessions()
    }

    fn sessions_with_ends(&self) -> io::Result<(Vec<SessionInfo>, Vec<EndedSession>)> {
        let manager = SessionManager::new();
        Ok((manager.list_sessions()?, manager.ended_sessions()?))
    }

    fn list_sessions_read_only(&self, home: &Path) -> io::Result<Vec<SessionInfo>> {
        SessionManager::for_home_read_only(home).list_sessions_read_only()
    }

    fn project_worker_names(&self, session: &SessionInfo) -> Vec<String> {
        session.project_worker_names()
    }

    fn recorded_birth(&self, session: &str) -> Option<SessionMetadata> {
        SessionManager::new().recorded_birth(session)
    }

    fn daemon_identity_is_live(&self, birth: &SessionMetadata) -> bool {
        super::daemon_identity_is_live(birth)
    }

    fn command_matches_birth(&self, saved: &Birth, birth: &SessionMetadata) -> bool {
        saved.matches(&Birth::of(birth))
    }

    fn needs_confirmation(&self, command: SupervisorCommand) -> bool {
        command.needs_confirmation()
    }

    fn audit_outcome(&self, phase: &SupervisorCommandPhase) -> &'static str {
        phase.audit_outcome()
    }

    fn relay_token(&self, root: &Path, session: &str) -> Option<String> {
        read(root, session)
    }

    fn upstream_request(
        &self,
        port: u16,
        token: Option<&str>,
    ) -> anyhow::Result<HandshakeRequest> {
        upstream_request(port, token)
    }

    fn wake_daemon_after_enqueue(&self, root: &Path) {
        super::daemon::runtime::delivery::wake_daemon_after_enqueue(root);
    }

    fn secret_turn_kind(&self) -> &'static str {
        super::OperatorTurnKind::Secret.as_str()
    }

    fn valid_secret_name(&self, name: &str) -> bool {
        super::valid_secret_name(name)
    }

    fn model_list(&self, cli: SupervisorCli, dir: Option<&Path>, gateway_root: Option<&Path>) -> Option<ModelList> {
        model_catalog::session_model_list(cli, dir, gateway_root, std::time::Duration::from_secs(15))
    }

    fn pick_is_session_only(&self, cli: SupervisorCli) -> bool {
        model_catalog::pick_is_session_only(cli)
    }

    fn valid_session_name(&self, name: &str) -> bool {
        super::valid_session_name(name)
    }

    fn generate_session_name(&self) -> String {
        super::generate_session_name(None)
    }

    fn metadata_exists(&self, name: &str) -> bool {
        super::metadata_path(name).exists()
    }

    fn daemon_log_path(&self, name: &str) -> PathBuf {
        super::daemon_log_path(name)
    }

    #[cfg(target_os = "linux")]
    fn create_daemon_scope(&self, name: &str) -> anyhow::Result<PathBuf> {
        use super::cgroup;
        let scope = cgroup::create_server_scope(name, "daemon").ok_or_else(|| {
            anyhow::anyhow!("no separate Cassy cgroup available after systemd-run failed")
        })?;
        if !cgroup::outside_current_scope(&scope) {
            cgroup::remove_scope(&scope);
            anyhow::bail!("separate Cassy cgroup is inside the hub's own scope");
        }
        Ok(scope)
    }

    #[cfg(target_os = "linux")]
    fn add_pid(&self, scope: &Path, pid: u32) -> io::Result<()> {
        super::cgroup::add_pid(scope, pid)
    }

    #[cfg(target_os = "linux")]
    fn remove_scope(&self, scope: &Path) {
        super::cgroup::remove_scope(scope);
    }
}

#[cfg(test)]
use crate::hub::factory_hooks::{HostFuture, HubFactoryTestHooks, RelayAccept, TestSessionManager};

#[cfg(test)]
impl HubFactoryTestHooks for HubFactoryHost {
    fn daemon_capabilities(&self) -> Vec<super::ProtocolCapability> {
        super::daemon_capabilities()
    }

    fn mint_relay_token(&self, root: &Path, session: &str) -> anyhow::Result<String> {
        mint(root, session)
    }

    fn accept_relay<'a>(
        &self,
        stream: tokio::net::TcpStream,
        expected: Option<&'a str>,
    ) -> HostFuture<'a, RelayAccept> {
        Box::pin(accept(stream, expected))
    }

    fn session_manager(&self) -> Box<dyn TestSessionManager> {
        Box::new(TestSessions(SessionManager::new()))
    }

    fn metadata_path(&self, name: &str) -> PathBuf {
        super::metadata_path(name)
    }

    fn worker_holds(&self, name: &str) -> Option<std::collections::HashSet<String>> {
        super::worker_holds_from_session_metadata_named(name)
    }

    fn create_metadata(
        &self,
        name: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        port: Option<u16>,
    ) -> SessionMetadata {
        super::create_metadata(name, pid, supervisor, workers, epic, project, port)
    }
}

/// The runtime's session registry behind the hub's test seam; both are
/// foreign to this crate, so the impl needs a local type.
#[cfg(test)]
struct TestSessions(SessionManager);

#[cfg(test)]
impl TestSessionManager for TestSessions {
    fn save_metadata(&self, metadata: &SessionMetadata) -> io::Result<()> {
        self.0.save_metadata(metadata)
    }

    fn save_daemon_metadata(
        &self,
        metadata: SessionMetadata,
        root: &Path,
    ) -> io::Result<SessionMetadata> {
        self.0.save_daemon_metadata(metadata, root)
    }

    fn record_ended(&self, name: &str, ended: super::SessionEndOutcome) -> io::Result<()> {
        self.0.record_ended(name, ended)
    }

    fn remove_metadata(&self, name: &str) -> io::Result<()> {
        self.0.remove_metadata(name)
    }

    fn find_session(&self, name: Option<&str>) -> io::Result<Option<SessionInfo>> {
        self.0.find_session(name)
    }

    fn list_sessions_read_only(&self) -> io::Result<Vec<SessionInfo>> {
        self.0.list_sessions_read_only()
    }
}

#[cfg(test)]
pub(crate) mod worker_tests {
    use std::path::Path;

    use cas_factory_runtime::factory::relay_token::worker_tests::{EpicWorkerTestHooks, Reply};
    use cas_mcp::{CoordinationRequest, FactoryRequest, TaskRequest};
    use cas_types::Agent;
    use rmcp::handler::server::wrapper::Parameters;

    use crate::mcp::tools::{IdRequest, TaskStartRequest, service};
    use crate::mcp::{CasCore, CasService};
    use crate::store::AgentStore;

    /// Keep a real service per agent across the worker takeover and recovery steps.
    pub(crate) struct WorkerMcp(CasService);

    fn core(root: &Path, agent: &str) -> CasCore {
        let core = CasCore::with_daemon(root.to_owned(), None, None);
        core.set_agent_id_for_testing(agent.to_owned());
        core
    }

    impl EpicWorkerTestHooks for WorkerMcp {
        fn new(root: &Path, agent: &str) -> Self {
            Self(CasService::new(
                core(root, agent),
                #[cfg(feature = "mcp-proxy")]
                None,
            ))
        }

        fn retire_dead_worker(root: &Path, name: &str) -> crate::Result<Option<usize>> {
            service::factory_ops::retire_dead_worker_for_shutdown(root, name, None)
        }

        fn recover_worker_vanished(
            root: &Path,
            agents: &dyn AgentStore,
            agent: &Agent,
            tasks: &[String],
            reason: &str,
        ) {
            service::orphan_recovery::recover_worker_vanished(root, agents, agent, tasks, reason);
        }

        fn project_syncer(
            cas_dir: &Path,
            config: crate::cloud::CloudConfig,
            project_id: &str,
        ) -> cas_cloud::CloudSyncer {
            let queue = std::sync::Arc::new(crate::cloud::SyncQueue::open(cas_dir).unwrap());
            queue.init().unwrap();
            crate::cloud::CloudSyncer::new_for_project(
                queue,
                config,
                crate::cloud::CloudSyncerConfig::default(),
                project_id.into(),
                cas_dir,
            )
            .0
        }

        async fn start(root: &Path, agent: &str, task: &str, brief: Option<bool>) -> Reply {
            let core = core(root, agent);
            let id = task.to_owned();
            if brief.is_some() {
                core.cas_task_start_with_options(Parameters(TaskStartRequest {
                    id,
                    brief,
                    force: None,
                }))
                .await
            } else {
                core.cas_task_start(Parameters(IdRequest { id })).await
            }
        }

        async fn task(&self, request: Parameters<TaskRequest>) -> Reply {
            self.0.task(request).await
        }

        async fn coordination(&self, request: Parameters<CoordinationRequest>) -> Reply {
            self.0.coordination(request).await
        }

        async fn factory(&self, request: Parameters<CoordinationRequest>) -> Reply {
            self.0.factory(request).await
        }

        async fn factory_request(&self, request: Parameters<FactoryRequest>) -> Reply {
            self.0.factory_request(request).await
        }
    }
}

