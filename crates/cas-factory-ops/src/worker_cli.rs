/// The harness (`SupervisorCli`) a worker registered under, read from
/// `Agent.metadata["worker_cli"]` (cas-058f: persisted at registration time
/// from `CAS_FACTORY_WORKER_CLI`, mirroring the existing `worker_effort`
/// pattern — see `apply_factory_worker_metadata` in `mcp/daemon.rs`).
/// Defaults to `Claude` for legacy agents registered before this metadata
/// key existed, or any unparseable value — the same "no signal ⇒ don't
/// guess exotic" default the rest of the harness-detection code already
/// uses (`worker_harness_from_env`).
pub fn worker_cli_from_agent(agent: &cas_types::Agent) -> cas_mux::SupervisorCli {
    agent
        .metadata
        .get("worker_cli")
        .and_then(|s| s.parse::<cas_mux::SupervisorCli>().ok())
        .unwrap_or(cas_mux::SupervisorCli::Claude)
}
