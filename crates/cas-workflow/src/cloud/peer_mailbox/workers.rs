//! The narrow own-account, same-repository, active-same-epic worker channel.
//! Both send and receive use fresh registry/claim observations and synced tasks.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use chrono::Utc;
use crate::cloud::{CloudConfig, CloudCoordinator, peers, peers_detail};
use crate::types::{Agent, AgentStatus, LeaseStatus, TaskType};
use super::*;

pub struct WorkerDirectory {
    workers: Vec<peers_detail::PeerWorkerRef>,
    owners: BTreeMap<String, BTreeSet<String>>,
    agents: Vec<crate::cloud::AgentInfo>,
    claims: Vec<crate::types::TaskLease>,
    epics: BTreeMap<String, BTreeMap<String, chrono::DateTime<Utc>>>,
}

impl WorkerDirectory {
    pub fn load(root: &Path, caller: &str) -> Result<Self, String> {
        let repo = crate::cloud::resolve_canonical_id(root).ok_or("project has no canonical id")?;
        let aliases = crate::cloud::project_aliases_from_config_toml(root);
        let coordinator = CloudCoordinator::new(CloudConfig::load_from_cas_dir(root).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?.with_timeout(peers::DISCOVERY_TIMEOUT)
            .with_canonical_id(Some(repo.clone()));
        let agents = coordinator.list_agent_infos().map_err(|e| e.to_string())?;
        // No account inference for worker authority: the registered local caller
        // must itself occur in the authenticated project directory.
        if !agents.iter().any(|a| a.id == caller) { return Err("worker peer caller is absent from the Cloud registry".into()); }
        let owner = peers::caller_user_id(&agents, Some(caller))?;
        let now = Utc::now();
        let mut supervisors = peers::repo_peers(&agents, &repo, &aliases, None, now);
        peers::mark_own(&mut supervisors, Some(&owner));
        supervisors.retain(|s| s.own == Some(true));
        // G-113: an ended owner's train workers stay reachable through the
        // slot successor that adopted their train.
        let mut ended = peers::repo_ended_peers(&agents, &repo, &aliases, None, now);
        ended.retain(|old| supervisors.iter().any(|new| crate::factory_session_scope::continues_owner(&agents, &old.agent_id, &new.agent_id, now)));
        let roster = supervisors.iter().chain(&ended).cloned().collect::<Vec<_>>();
        let workers = peers_detail::live_peer_workers(&roster, &agents, &aliases, now)
            .into_iter().filter(|worker| agents.iter().any(|a| a.id == worker.agent_id
                && a.user_id.as_deref() == Some(owner.as_str()))).collect::<Vec<_>>();
        let locks = coordinator.list_active_locks().map_err(|e| e.to_string())?;
        let tasks = crate::store::open_task_store_local(root).map_err(|e| e.to_string())?;
        let mut epics: BTreeMap<String, BTreeMap<String, chrono::DateTime<Utc>>> = BTreeMap::new();
        for worker in &workers {
            for lock in locks.iter().filter(|l| l.agent_id == worker.agent_id
                && l.status == LeaseStatus::Active && l.expires_at > now) {
                let Some(task_id) = peers_detail::task_id_for_peer(&lock.task_id, &worker.supervisor, &aliases) else { continue };
                let Ok(mut task) = tasks.get(task_id) else { continue };
                if task.is_terminal() { continue; }
                let mut seen = BTreeSet::new();
                while seen.insert(task.id.clone()) {
                    if task.task_type == TaskType::Epic && !task.is_terminal() {
                        epics.entry(worker.agent_id.clone()).or_default().entry(task.id.clone())
                            .and_modify(|expires| *expires = (*expires).max(lock.expires_at))
                            .or_insert(lock.expires_at);
                    }
                    match tasks.get_parent_epic(&task.id).map_err(|e| e.to_string())? {
                        Some(parent) if !parent.is_terminal() => task = parent,
                        _ => break,
                    }
                }
            }
        }
        let mut owners = BTreeMap::new();
        for worker in &workers {
            let agent = agents.iter().find(|a| a.id == worker.agent_id).unwrap();
            let Some(train) = agent.metadata.get("train").and_then(|id| tasks.get(id).ok()) else { continue };
            let Some(owner) = train.epic_verification_owner.as_deref() else { continue };
            let bound = worker.supervisor.agent_id.as_str();
            if train.is_terminal() || train.task_type != TaskType::Epic
                || agent.metadata.get("train_owner").map(String::as_str) != Some(bound)
                || agent.metadata.get("train_owner_generation") != Some(&crate::factory_session_scope::owner_generation(&train.id, bound))
            { continue; }
            let mut ids = BTreeSet::from([owner.to_string()]);
            if owner != bound {
                // Explicit adoption by the bound owner's own restart only.
                if !crate::factory_session_scope::continues_owner(&agents, bound, owner, now) { continue; }
            } else if let peers::SlotHolder::Successor { peer, .. } = peers::slot_holder(&supervisors, &worker.supervisor, !worker.supervisor.live) {
                ids.insert(peer.agent_id.clone());
            }
            owners.insert(worker.agent_id.clone(), ids);
        }
        Ok(Self { workers, owners, agents, claims: locks, epics })
    }

    pub fn matches_local(&self, local: &Agent) -> bool {
        matches!(local.status, AgentStatus::Active | AgentStatus::Idle)
            && self.workers.iter().any(|worker| worker.agent_id == local.id
                && worker.name == local.name
                && worker.supervisor.session == local.factory_session
                && worker.machine_id == local.machine_id)
    }

    /// Lifecycle authority survives a released claim, but never an owner-generation change.
    pub fn owner_of(&self, owner: &str, worker: &str) -> bool {
        self.owners.get(worker).is_some_and(|ids| ids.contains(owner))
    }

    pub fn owner_message(&self, message: &ClaimedPeerMessage, worker: &str) -> bool {
        self.owner_of(&message.sender_agent_id, worker) && self.sender_matches(message)
    }

    pub fn sender_matches(&self, message: &ClaimedPeerMessage) -> bool {
        self.agents.iter().any(|agent| agent.id == message.sender_agent_id
            && agent.machine_id == message.sender_machine_id
            && agent.metadata.get(peers::META_FACTORY_SESSION) == message.sender_session.as_ref())
    }

    pub fn claimed(&self, project: &str, task: &str) -> bool {
        let key = crate::cloud::peer_claims::claim_key(project, task);
        self.claims.iter().any(|claim| claim.expires_at > Utc::now() && (claim.task_id == task || claim.task_id == key))
    }

    pub fn resolve(&self, target: &str) -> Result<Option<&peers_detail::PeerWorkerRef>, String> {
        let found = self.workers.iter().filter(|worker| worker.matches(target)).collect::<Vec<_>>();
        match found.as_slice() {
            [] => Ok(None),
            [worker] => Ok(Some(*worker)),
            _ => Err(format!("worker peer '{target}' is ambiguous; use name@machine")),
        }
    }

    pub fn pair(&self, sender: &str, recipient: &str) -> Result<(&peers_detail::PeerWorkerRef, &peers_detail::PeerWorkerRef), String> {
        self.pair_for_receipt(sender, recipient)?
            .ok_or_else(|| "worker peers require active task claims under the same epic".into())
    }

    /// A missing claim observation is retryable on receipt, never permission.
    pub fn pair_for_receipt(&self, sender: &str, recipient: &str) -> Result<Option<(&peers_detail::PeerWorkerRef, &peers_detail::PeerWorkerRef)>, String> {
        let from = self.workers.iter().find(|w| w.agent_id == sender);
        let to = self.workers.iter().find(|w| w.agent_id == recipient);
        let (Some(from), Some(to)) = (from, to) else { return Err("both worker peers must be live registered workers of your account and repository".into()); };
        if from.agent_id == to.agent_id || from.machine_id == to.machine_id {
            return Err("remote worker peers must be on different machines".into());
        }
        let now = Utc::now();
        if !self.epics.get(sender).is_some_and(|mine| self.epics.get(recipient)
            .is_some_and(|theirs| mine.iter().any(|(epic, expires)| *expires > now
                && theirs.get(epic).is_some_and(|expires| *expires > now)))) {
            return Ok(None);
        }
        Ok(Some((from, to)))
    }

    // Observe only admitted contracts; stable keys collapse receiver retries.
    pub fn copy_to_supervisors(&self, root: &Path, queue: &dyn PromptQueueStore, message: &ClaimedPeerMessage) -> Result<(), String> {
        let (from, to) = self.pair(&message.sender_agent_id, &message.recipient_agent_id)?;
        // Owner-bound workers report only to their sole owner.
        if self.owners.contains_key(&from.agent_id) || self.owners.contains_key(&to.agent_id) { return Ok(()); }
        let (_, original) = split_message_intent(&message.body);
        let copy = format!("Peer worker message copy — from {}@{} to {}@{}.\n\n{}",
            from.name, from.machine, to.name, to.machine,
            crate::prompt_revalidation::neutralize_worker_authored_envelope_tags(original));
        let body = attach_message_intent(&copy, Some("receipt"), false)?;
        let mut local = message.clone();
        local.recipient_agent_id = to.supervisor.agent_id.clone();
        local.body = body.clone();
        queue.enqueue_idempotent(&format!("peer:{}@{}", from.name, from.machine), &to.supervisor.name,
            &render_prompt(&local), to.supervisor.session.as_deref(), message.summary.as_deref().map(|summary| summary_parts(summary).0),
            Some(NotificationPriority::Normal), &format!("peer-worker-copy:{}", message.id), Some(&QueueOrigin::Daemon))
            .map_err(|e| e.to_string())?;
        outbox::enqueue_and_send(root, PeerSend {
            project_id: message.project_id.clone(), sender_agent_id: to.agent_id.clone(),
            recipient_agent_id: from.supervisor.agent_id.clone(), body,
            summary: message.summary.clone(), in_reply_to: None,
            dedupe_key: format!("peer-worker-copy:{}", message.id),
            scope: PeerScope::Project, recipient_project_id: None,
        }, &from.supervisor.name).map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub(super) fn allowed_intent(body: &str) -> bool {
    let (kind, _) = split_message_intent(body);
    matches!(kind, None | Some(PeerMessageKind::Ask | PeerMessageKind::Answer | PeerMessageKind::Receipt | PeerMessageKind::Quiet))
}

pub(super) fn render_worker_prompt(message: &ClaimedPeerMessage) -> String {
    let (kind, original) = split_message_intent(&message.body);
    let (attachments, body) = split_attachments(original);
    let project = summary_project_name(message.summary.as_deref().unwrap_or_default());
    let safe = format!("{}{}", render_attachments(&attachments, project.as_deref().unwrap_or(&message.project_id)),
        crate::prompt_revalidation::neutralize_worker_authored_envelope_tags(body));
    let mut message = message.clone();
    message.body = attach_message_intent(&safe, kind.map(PeerMessageKind::as_str), false)
        .expect("parsed peer kind is valid");
    render_prompt(&message).replacen("Peer supervisor ", "Peer worker (advisory only; your supervisor retains assignment authority) ", 1)
}

/// Direct train authority uses the owner's address even while its pane is offline.
/// Advisory worker contracts continue through the separate active-claim path.
pub fn owned_route(root: &Path, sender: &Agent, target: &str) -> Result<Option<(String, String)>, String> {
    if sender.role == AgentRole::Worker {
        if !target.eq_ignore_ascii_case("supervisor") || !sender.metadata.contains_key("train_owner") { return Ok(None); }
        let host = crate::factory_session_scope::WorkerHost::current(root, sender.factory_session.as_deref())?
            .ok_or("Worker-host registration has no current owner binding")?;
        let directory = WorkerDirectory::load(root, &sender.id)?;
        if !directory.matches_local(sender) || !directory.owner_of(&host.owner, &sender.id) {
            return Err("Worker-host Cloud identity or train generation changed".into());
        }
        return Ok(Some((host.owner, format!("{}@{}", host.name, host.machine))));
    }
    if sender.role != AgentRole::Supervisor || target.starts_with("supervisor:") { return Ok(None); }
    if !target.contains('@') && crate::store::open_agent_store(root).ok().and_then(|store| store.list(None).ok())
        .is_some_and(|agents| agents.iter().any(|agent| agent.id == target || agent.name.eq_ignore_ascii_case(target)))
    { return Ok(None); }
    if !CloudConfig::load_from_cas_dir(root).is_ok_and(|config| config.is_logged_in()) { return Ok(None); }
    // This is an optional supervisor-to-worker route. If worker authority is
    // unavailable, ordinary peer discovery owns the target/error diagnosis.
    let Ok(directory) = WorkerDirectory::load(root, &sender.id) else { return Ok(None) };
    Ok(directory.resolve(target)?.filter(|worker| directory.owner_of(&sender.id, &worker.agent_id))
        .map(|worker| (worker.agent_id.clone(), format!("{}@{}", worker.name, worker.machine))))
}

/// Internal notices use the same authenticated route and the existing durable
/// outbox; their local id remains stable after Cloud has accepted the send.
pub fn notice_route(root: &Path, task: &cas_types::Task, target: &str) -> Result<Option<(Agent, String, String)>, String> {
    let Some(train) = train_parks::owner_train(root, task)? else { return Ok(None) };
    let agents = crate::store::open_agent_store(root).map_err(|e| e.to_string())?;
    let Some(owner) = agents.list(None).map_err(|e| e.to_string())?.into_iter()
        .filter(|actor| actor.role == AgentRole::Supervisor && actor.is_alive()
            && owns_recipient(root, actor, train.epic_verification_owner.as_deref().unwrap()))
        .max_by_key(|actor| actor.registered_at) else { return Ok(None) };
    Ok(owned_route(root, &owner, target)?.map(|(recipient, label)| (owner, recipient, label)))
}

pub fn worker_notice(root: &Path, task: &cas_types::Task, target: &str, key: &str, prompt: &str, summary: &str) -> Result<Option<i64>, String> {
    let Some((sender, recipient, label)) = notice_route(root, task, target)? else { return Ok(None) };
    let body = match train_parks::parked(task)? {
        Some(park) if park.worker == recipient => format!("{}{}", train_parks::TAG,
            serde_json::to_string(&train_parks::TrainMail::Result { park, cycle:task.deliverables.delivery_cycle,
                status:task.status, occurrence:key.into(), body:prompt.into() }).map_err(|e| e.to_string())?),
        _ => prompt.into(),
    };
    let project_id = crate::cloud::resolve_canonical_id(root).ok_or("Project has no canonical identity")?;
    let kind = if crate::supervisor_message_wakes::quiet(prompt) { "status" } else { "ask" };
    let message = PeerSend { project_id, sender_agent_id:sender.id, recipient_agent_id:recipient.clone(),
        body:attach_message_intent(&body, Some(kind), false)?, summary:Some(summary.into()),
        in_reply_to:None, dedupe_key:format!("{key}:{recipient}"), scope:PeerScope::Project, recipient_project_id:None };
    outbox::enqueue_notice(root, message, &label).map(Some)
}
