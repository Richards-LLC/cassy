//! Retire the registration, leases and mail of a worker that is already dead.

/// Retire registered dead workers without requiring a live pane. Returns
/// None for an unknown or still-live identity; no worktree or process is
/// removed. The daemon also uses this when a queued shutdown reaches a worker
/// whose pane was already removed by crash/recycle handling.
pub fn retire_dead_worker_for_shutdown(
    cas_root: &std::path::Path,
    name: &str,
    factory_session: Option<&str>,
) -> crate::Result<Option<usize>> {
    let agents = crate::store::open_agent_store(cas_root)?;
    let matching: Vec<_> = agents
        .list(None)?
        .into_iter()
        .filter(|agent| {
            agent.role == cas_types::AgentRole::Worker
                && agent.name == name
                && agent.visible_to_factory_session(factory_session)
        })
        .collect();
    if matching.is_empty() || cas_runtime::agent_liveness::has_live_agent_named(&matching, name) {
        return Ok(None);
    }
    cas_mux::port_slots::release(cas_root, name);
    // The MCP call can precede the daemon's queued shutdown. Stage the original
    // task facts once per registration before either path releases bindings;
    // the later daemon call must not replace them with an empty snapshot.
    crate::factory_isolation::stage_dead_worker_cleanup(cas_root, &matching)?;
    let queue = crate::store::open_prompt_queue_store(cas_root)?;
    let detail =
        format!("Cancelled: shutdown requested for dead worker {name}; its recipient is retired");
    let mut recipients = std::collections::BTreeSet::from([name.to_string()]);
    let mut retired = Vec::new();
    for agent in &matching {
        let held_task_ids = agents.graceful_shutdown(&agent.id)?;
        if agent.status != cas_types::AgentStatus::Shutdown {
            // cas-b06f: requested, so reported by the shutdown receipt.
            super::worker_deaths::recover_worker_retired_on_request(
                cas_root,
                agents.as_ref(),
                agent,
                &held_task_ids,
                "dead worker retired by shutdown request",
            );
        }
        recipients.insert(agent.id.clone());
        if let Some(session_id) = &agent.cc_session_id {
            recipients.insert(session_id.clone());
        }
        if !held_task_ids.is_empty() {
            retired.push((agent.id.clone(), held_task_ids));
        }
    }
    let mut cancelled = 0;
    for recipient in recipients {
        cancelled += queue.cancel_unread_for_shutdown(&recipient, factory_session, &detail)?;
    }
    crate::cloud::peer_claims::release_retired_worker_claims(cas_root, &retired);
    Ok(Some(cancelled))
}
