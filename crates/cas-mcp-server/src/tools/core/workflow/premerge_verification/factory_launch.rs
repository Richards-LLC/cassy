//! Factory reviews start in the daemon, outside workers' credential-store userns.
use super::*;
use super::automatic::store_refusal;

/// The dispatch owner must be a live registered supervisor. cas-5d2e: a lookup
/// that failed, such as on a busy store connection, keeps its own cause and
/// code; only a caller who is not a live supervisor is reported as one.
/// cas-4fd6: a row still marked active whose process is gone is not live, and
/// a refusal names the agent and its status, never the whole row.
// gate[G-158 verifier-launch]: Verifier launch owner must be a live registered supervisor with a running process
fn owner_authority(core: &CasCore) -> Result<(), String> {
    use crate::daemon::{LivenessOutcome, evaluate_liveness, pid_alive, pid_matches_fingerprint};
    use crate::tools::core::task::lifecycle::close_ops::SupervisorAuthorityError;
    let owner = core.resolve_live_supervisor_authority().map_err(|error| match error {
        SupervisorAuthorityError::NotLive(agent) => format!(
            "verifier_factory_owner: live registered supervisor required (agent {} is {} with status {:?})",
            agent.id, agent.role, agent.status
        ),
        SupervisorAuthorityError::NotRegistered { caller_id, error } => format!(
            "verifier_factory_owner: live registered supervisor required (agent {caller_id} is not registered: {error})"
        ),
        SupervisorAuthorityError::StoreBusy(error) => format!("verifier_factory_store_busy: {error}"),
        SupervisorAuthorityError::Identity(error) | SupervisorAuthorityError::Store(error) => {
            format!("verifier_factory_owner_lookup: {error}")
        }
    })?;
    let local = owner
        .machine_id
        .as_deref()
        .is_none_or(|machine| machine == cas_types::Agent::get_or_generate_machine_id());
    if local
        && let LivenessOutcome::Dead { cc_pid, .. } =
            evaluate_liveness(&owner, pid_alive, pid_matches_fingerprint)
    {
        return Err(crate::gates::tag(
            "G-158",
            format!(
                "verifier_factory_owner: live registered supervisor required (agent {} process {cc_pid} is not running)",
                owner.id
            ),
        ));
    }
    Ok(())
}

/// The daemon's core acting as a review's owning supervisor.
pub(super) fn owner_core(root: &Path, owner: &str) -> Result<CasCore, String> {
    let daemon =
        crate::daemon::EmbeddedDaemon::new(crate::daemon::EmbeddedDaemonConfig {
            cas_root: root.to_path_buf(),
            ..Default::default()
        });
    let core = CasCore::with_daemon(root.to_path_buf(), None, Some(std::sync::Arc::new(daemon)));
    core.bind_agent_identity(owner.into(), crate::AgentIdentitySource::ServerInternal)
        .map_err(|e| e.to_string())?;
    Ok(core)
}

/// This local control carries identity only, never executable arguments or a root.
pub fn launch(
    root: &Path,
    session: &str,
    dispatch_id: &str,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    launch_with(root, session, dispatch_id, super::automatic::launch_local)
}

pub fn launch_with(
    root: &Path,
    session: &str,
    dispatch_id: &str,
    start: impl FnOnce(&CasCore, &Task, &VerificationDispatch) -> Result<Option<std::thread::JoinHandle<()>>, String>,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    let Some(dispatch) = super::automatic::launch_dispatch(root, dispatch_id, Some(session))? else {
        return Ok(None);
    };
    let owner = crate::store::open_agent_store(root)
        .map_err(|e| e.to_string())?
        .get(&dispatch.owner_agent_id)
        .map_err(|e| store_refusal(&e))?;
    let latest = cas_store::get_latest_verification_dispatch(root, &dispatch.task_id)
        .map_err(|e| e.to_string())?;
    if owner.factory_session.as_deref() != Some(session)
        || latest
            .as_ref()
            .map(|latest| latest.id.as_str())
            != Some(dispatch_id)
    {
        return Err(
            "verifier_factory_scope: dispatch does not belong to this session's current review"
                .into(),
        );
    }
    let core = owner_core(root, &owner.id)?;
    owner_authority(&core)?;
    let task = core
        .open_task_store()
        .map_err(|e| e.to_string())?
        .get(&dispatch.task_id)
        .map_err(|e| e.to_string())?;
    if task.is_terminal() {
        return Err("verifier_factory_task_terminal".into());
    }
    // Claim stays synchronous and exact; provider probes and the review run off-loop.
    start(&core, &task, &dispatch)
}

#[cfg(test)]
mod authority_tests {
    use super::*;
    use std::time::Duration;

    /// cas-5d2e: verifier launches for cas-c389 and cas-5a04 said "live
    /// registered supervisor required" while the owner was live, because the
    /// authority lookup hit a busy shared store connection.
    #[test]
    fn busy_owner_lookup_is_a_retryable_store_refusal_cas_5d2e() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut owner = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        owner.pid = Some(std::process::id());
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::AgentIdentitySource::ServerInternal)
            .unwrap();
        owner_authority(&core).expect("a live registered supervisor owns the dispatch");

        let shared = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let (held, holding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _operation = cas_store::shared_db::connection_operation("slow_close_fixture");
            let site = line!() + 1;
            let _guard = cas_store::shared_db::begin_immediate_pooled(&shared).unwrap();
            held.send(site).unwrap();
            released.recv().unwrap();
        });
        let site = holding.recv_timeout(Duration::from_secs(5)).unwrap();
        let refused = {
            let _budget = cas_store::wait_budget::bound_waits_for(Duration::from_millis(20));
            owner_authority(&core).unwrap_err()
        };
        release.send(()).unwrap();
        holder.join().unwrap();
        assert!(refused.starts_with("verifier_factory_store_busy:"), "{refused}");
        assert!(refused.contains("holder_operation=slow_close_fixture"), "{refused}");
        let holder_site = refused.split_whitespace().find_map(|field| field.strip_prefix("holder_site="));
        assert_eq!(holder_site, Some(format!("{}:{}", file!(), site).as_str()));
    }

    /// cas-4fd6: a supervisor row still marked active whose process is gone
    /// is not a live owner; the status alone said it was.
    #[test]
    fn owner_whose_process_is_gone_cannot_launch_cas_4fd6() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut harness = Command::new("sleep").arg("30").spawn().unwrap();
        let mut owner = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        owner.pid = Some(harness.id());
        crate::daemon::stamp_pid_fingerprint(&mut owner, harness.id());
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::AgentIdentitySource::ServerInternal)
            .unwrap();
        owner_authority(&core).expect("an owner whose process runs is live");
        harness.kill().unwrap();
        harness.wait().unwrap();
        let refused = owner_authority(&core).unwrap_err();
        assert!(refused.starts_with("verifier_factory_owner:"), "{refused}");
    }

    /// cas-4fd6: the refusal named the whole agent row with Debug, putting its
    /// metadata and account paths in the attention notice.
    #[test]
    fn refused_owner_is_named_by_id_not_by_its_whole_row_cas_4fd6() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut owner = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        owner.metadata.insert("account_dir".into(), "/accounts/unique-4fd6-secret".into());
        let agents = core.open_agent_store().unwrap();
        agents.register(&owner).unwrap();
        agents.graceful_shutdown(&owner.id).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::AgentIdentitySource::ServerInternal)
            .unwrap();
        let refused = owner_authority(&core).unwrap_err();
        assert!(refused.starts_with("verifier_factory_owner:"), "{refused}");
        assert!(refused.contains(&owner.id), "{refused}");
        assert!(!refused.contains("unique-4fd6-secret"), "{refused}");
    }
}
