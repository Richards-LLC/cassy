//! Local bridge server for external orchestrators (e.g., OpenClaw).

use anyhow::Result;
use clap::{Args, Subcommand};

use std::fmt;
use std::path::Path;

use crate::bridge::server::{BridgeServerHooks, BridgeServerHost};
use crate::cli::Cli;
use crate::ui::factory::daemon::runtime::{queue_and_events, work_events};
use crate::ui::factory::{self, SessionManager};

#[derive(Args, Debug, Clone)]
pub struct BridgeArgs {
    #[command(subcommand)]
    pub command: BridgeCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum BridgeCommands {
    /// Run a local HTTP server exposing a small control/status API
    Serve(ServeArgs),
}

#[derive(Args, Clone)]
pub struct ServeArgs {
    /// Bind address (default: 127.0.0.1)
    #[arg(long, default_value = "127.0.0.1")]
    pub bind: String,

    /// Port to listen on (0 = auto)
    #[arg(long, default_value = "0")]
    pub port: u16,

    /// Optional explicit Cassy root directory (path to a `.cas/` dir).
    ///
    /// This is used as a fallback when a session has no `project_dir` metadata, or when
    /// Cassy root detection fails for that `project_dir`.
    #[arg(long)]
    pub cas_root: Option<std::path::PathBuf>,

    /// Bearer token for authorization (default: auto-generate).
    ///
    /// Reads from the `CAS_SERVE_TOKEN` env var if not passed on argv. Prefer
    /// the env var: passing the token on argv exposes it via `/proc/<pid>/cmdline`,
    /// `systemctl status`, and `ps -ef`.
    #[arg(long, env = "CAS_SERVE_TOKEN", hide_env_values = true)]
    pub token: Option<String>,

    /// Disable authorization (not recommended; still binds to localhost by default)
    #[arg(long)]
    pub no_auth: bool,

    /// Set CORS allow-origin header (e.g., "*" or "https://openclaw.ai")
    #[arg(long)]
    pub cors_allow_origin: Option<String>,
}

pub fn execute(args: &BridgeArgs, cli: &Cli) -> Result<()> {
    match &args.command {
        BridgeCommands::Serve(s) => crate::bridge::server::serve(s, cli),
    }
}

impl BridgeServerHooks for BridgeServerHost {
    type SessionInfo = factory::SessionInfo;
    type SupervisorPhase = work_events::SupervisorPhase;

    fn list_sessions() -> std::io::Result<Vec<Self::SessionInfo>> {
        SessionManager::new().list_sessions()
    }

    fn find_session(name: &str) -> std::io::Result<Option<Self::SessionInfo>> {
        SessionManager::new().find_session(Some(name))
    }

    fn find_session_for_project(project: &str) -> std::io::Result<Option<Self::SessionInfo>> {
        SessionManager::new().find_session_for_project(None, project)
    }

    fn generate_session_name(project: &str) -> String {
        factory::generate_session_name(Some(project))
    }

    fn supervisor_phase_for_session(
        root: &Path,
        project: &Path,
        session: &str,
        supervisor: &str,
    ) -> Option<Self::SupervisorPhase> {
        work_events::supervisor_phase_for_session(root, project, session, supervisor)
    }

    fn enqueue_external_message(
        root: &Path,
        from: &str,
        target: &str,
        message: &str,
        no_wrap: bool,
    ) -> Result<i64> {
        factory::enqueue_external_message(root, from, target, message, no_wrap)
    }

    fn injection_status_reached_transport(status: &str) -> bool {
        queue_and_events::injection_status_reached_transport(status)
    }
}

#[cfg(test)]
mod test_hooks {
    use super::*;
    use crate::bridge::server::BridgeServerTestHooks;
    use crate::mcp::tools::core::task::lifecycle::close_ops;

    impl BridgeServerTestHooks for BridgeServerHost {
        type SessionMetadata = factory::SessionMetadata;
        type Observation = crate::mcp::tools::service::worker_liveness::Observation;
        type EpicStatusOptions = close_ops::EpicStatusOptions;
        type EpicStatusCollection = close_ops::EpicStatusCollection;

        fn create_metadata(
            name: &str,
            pid: u32,
            supervisor: &str,
            workers: &[String],
            epic: Option<&str>,
            project: Option<&str>,
            port: Option<u16>,
        ) -> Self::SessionMetadata {
            factory::create_metadata(name, pid, supervisor, workers, epic, project, port)
        }

        fn save_metadata(metadata: &Self::SessionMetadata) -> std::io::Result<()> {
            SessionManager::new().save_metadata(metadata)
        }

        fn metadata_path(name: &str) -> std::path::PathBuf {
            factory::metadata_path(name)
        }

        fn persist_session_metadata_pinned_epic_id_at(
            path: &Path,
            epic: Option<&str>,
        ) -> std::io::Result<()> {
            factory::persist_session_metadata_pinned_epic_id_at(path, epic)
        }

        fn apply_factory_worker_metadata(worker: &mut cas_types::Agent, clone_path: Option<&str>) {
            crate::mcp::daemon::apply_factory_worker_metadata(worker, clone_path)
        }

        fn worker_liveness_for_agent(
            root: &Path,
            worker: &cas_types::Agent,
            now: chrono::DateTime<chrono::Utc>,
            stall_secs: i64,
        ) -> Self::Observation {
            crate::mcp::tools::service::factory_ops::worker_liveness_for_agent(
                root, worker, now, stall_secs,
            )
        }

        fn forget_commit_facts() {
            close_ops::forget_commit_facts()
        }

        fn collect_epic_branch_statuses_with_options(
            tasks: &[cas_types::Task],
            branch: &str,
            repo: &Path,
            options: Self::EpicStatusOptions,
        ) -> Self::EpicStatusCollection {
            close_ops::collect_epic_branch_statuses_with_options(tasks, branch, repo, options)
        }
    }
}

// `--token` is a bearer; clap's derived Debug would print it whenever these
// args are logged or included in a panic message.
impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("bind", &self.bind)
            .field("port", &self.port)
            .field("cas_root", &self.cas_root)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod credential_redaction_tests {
    use super::*;

    #[test]
    fn the_serve_args_debug_never_prints_the_bearer() {
        let args = ServeArgs {
            bind: "127.0.0.1".to_string(),
            port: 0,
            cas_root: None,
            token: Some("SECRET-tok-9f3a1c".to_string()),
            no_auth: false,
            cors_allow_origin: None,
        };
        let rendered = format!("{args:?}");
        assert!(!rendered.contains("SECRET-tok-9f3a1c"), "{rendered}");
        assert!(rendered.contains("[redacted]"), "{rendered}");
        assert!(rendered.contains("127.0.0.1"), "{rendered}");
    }
}
