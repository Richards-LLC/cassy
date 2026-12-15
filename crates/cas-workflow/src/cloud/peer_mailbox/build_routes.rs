//! A routed build ask carries its route key, so a receiver that cannot staff
//! the task refuses back mechanically and its sender settles the route
//! (re-route or local), instead of a chat promise that dies with a session.
use super::*;

pub(crate) const ASK: &str = "CAS_BUILD_ROUTE_V1 ";
const REFUSED: &str = "CAS_BUILD_ROUTE_REFUSED_V1 ";

#[derive(Serialize, Deserialize)]
struct RouteTag {
    key: String,
    task: String,
}

/// The first body line of a routed ask.
pub(crate) fn ask_tag(key: &str, task: &str) -> String {
    format!("{ASK}{}", serde_json::json!({ "key": key, "task": task }))
}

/// A received routed ask: enough to refuse it back to its requester.
struct ReceivedAsk {
    id: String,
    project_id: String,
    requester_agent_id: String,
    /// `name@machine`.
    requester: String,
    tag: String,
    task: String,
}

impl ReceivedAsk {
    fn refuse(&self, root: &Path, refuser: &str, reason: &str) -> Result<(), String> {
        let refusal = PeerSend {
            project_id: self.project_id.clone(),
            sender_agent_id: refuser.to_string(),
            recipient_agent_id: self.requester_agent_id.clone(),
            body: attach_message_intent(&format!("{REFUSED}{}\n{reason}", self.tag), Some("status"), false)?,
            summary: Some(format!("Build route refused: {}", self.task)),
            in_reply_to: Some(self.id.clone()),
            dedupe_key: format!("build-route-refusal:{}", self.id),
            scope: PeerScope::Project,
            recipient_project_id: None,
        };
        outbox::enqueue_notice(root, refusal, &self.requester).map(drop)
    }
}

pub(crate) fn ingest(
    root: &Path,
    session: &str,
    recipient: &crate::types::Agent,
    message: &ClaimedPeerMessage,
) -> Result<Option<PeerAckOutcome>, String> {
    let (_, body) = split_message_intent(&message.body);
    let first = body.lines().next().unwrap_or_default();
    if let Some(json) = first.strip_prefix(REFUSED) {
        let Ok(route) = serde_json::from_str::<RouteTag>(json) else { return Ok(Some(PeerAckOutcome::Rejected)) };
        if message.scope != PeerScope::Project
            || crate::cloud::resolve_canonical_id(root).as_deref() != Some(message.project_id.as_str())
        {
            return Ok(Some(PeerAckOutcome::Rejected));
        }
        let refused_by = Some((message.sender_agent_id.as_str(), message.in_reply_to.as_deref()));
        return if crate::factory_build_routing::reclaim(root, session, &route.key, refused_by)? {
            Ok(Some(PeerAckOutcome::Delivered))
        } else {
            Err("project is held; the build-route refusal settles after release".into())
        };
    }
    let Some(json) = first.strip_prefix(ASK) else { return Ok(None) };
    let Ok(route) = serde_json::from_str::<RouteTag>(json) else { return Ok(None) };
    let tasks = crate::store::open_task_store_local(root).map_err(|error| error.to_string())?;
    match tasks.get(&route.task) {
        Ok(_) => Ok(None),
        Err(crate::store::StoreError::TaskNotFound(_) | crate::store::StoreError::NotFound(_)) => {
            let ask = ReceivedAsk {
                id: message.id.clone(),
                project_id: message.project_id.clone(),
                requester_agent_id: message.sender_agent_id.clone(),
                requester: format!("{}@{}", message.sender_name, message.sender_machine()),
                tag: json.to_string(),
                task: route.task,
            };
            let reason = format!("Build task {} is not in this store yet, so it cannot be staffed here.", ask.task);
            ask.refuse(root, &recipient.id, &reason)?;
            Ok(Some(PeerAckOutcome::Rejected))
        }
        Err(error) => Err(error.to_string()),
    }
}

/// A spawn for `task_id` failed here: refuse the newest routed ask for it back
/// to its requester, whose daemon re-routes or staffs the task. Returns the
/// requester (`name@machine`), or `None` when no routed ask for it arrived.
pub(crate) fn refuse_failed_spawn(root: &Path, task_id: &str, reason: &str) -> Result<Option<String>, String> {
    let task_json = serde_json::to_string(task_id).map_err(|error| error.to_string())?;
    let rows: Vec<(String, String)> = {
        let conn = cas_store::shared_db::shared_connection(&root.join("cas.db")).map_err(|error| error.to_string())?;
        let conn = conn.lock().map_err(|_| "prompt queue lock poisoned".to_string())?;
        let mut query = conn.prepare(
            "SELECT target, prompt FROM prompt_queue WHERE origin_kind='daemon'
               AND instr(prompt, ?1)>0 AND instr(prompt, ?2)>0 ORDER BY id DESC LIMIT 20",
        ).map_err(|error| error.to_string())?;
        query.query_map(rusqlite::params![ASK, format!("\"task\":{task_json}")], |row| Ok((row.get(0)?, row.get(1)?)))
            .and_then(Iterator::collect)
            .map_err(|error| error.to_string())?
    };
    let Some((target, ask)) = rows.into_iter().find_map(|(target, prompt)| {
        let envelope = parse_envelope(&prompt)?;
        let tag = prompt.lines().find_map(|line| line.strip_prefix(ASK)
            .filter(|json| serde_json::from_str::<RouteTag>(json).is_ok_and(|route| route.task == task_id)))?;
        Some((target, ReceivedAsk {
            requester: format!("{}@{}", envelope.sender_name, envelope.machine),
            id: envelope.id,
            project_id: envelope.repo,
            requester_agent_id: envelope.sender_agent_id,
            tag: tag.to_string(),
            task: task_id.to_string(),
        }))
    }) else { return Ok(None) };
    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?;
    let refuser = agents.list(None).map_err(|error| error.to_string())?.into_iter()
        .find(|agent| agent.role == AgentRole::Supervisor && agent.name == target)
        .ok_or_else(|| format!("no local supervisor {target} received the build route for {task_id}"))?;
    ask.refuse(root, &refuser.id, reason)?;
    Ok(Some(ask.requester))
}

/// Spawn request `request_id` failed here: refuse each routed task it carried
/// (its pre-assigned task and its ordered backlog) back to the requester.
pub(crate) fn refuse_failed_request(root: &Path, request_id: i64, reason: &str) -> Result<(), String> {
    let tasks: Vec<String> = {
        let conn = cas_store::shared_db::shared_connection(&root.join("cas.db")).map_err(|error| error.to_string())?;
        let conn = conn.lock().map_err(|_| "spawn queue lock poisoned".to_string())?;
        let mut query = conn.prepare(
            "SELECT task_id FROM spawn_queue WHERE id=?1 AND task_id IS NOT NULL
             UNION SELECT value FROM spawn_task_queues, json_each(task_ids) WHERE request_id=?1",
        ).map_err(|error| error.to_string())?;
        query.query_map([request_id], |row| row.get(0))
            .and_then(Iterator::collect)
            .map_err(|error| error.to_string())?
    };
    let mut result = Ok(());
    for task in tasks {
        if let Err(error) = refuse_failed_spawn(root, &task, reason) {
            result = Err(error);
        }
    }
    result
}
