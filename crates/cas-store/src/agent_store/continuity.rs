//! Retirement evidence is retained independently of disposable registry rows.
use super::SqliteAgentStore;
use crate::{Result, error::StoreError};
use cas_types::{Agent, AgentRole};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// One project/host-scoped lane snapshot. IDs and original ownership are evidence,
/// not an instruction to transfer live workers or overwrite current assignments.
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionEnd {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub reason: String,
    pub registered_at: String,
    pub factory_session: Option<String>,
    #[serde(default)]
    pub cc_session_id: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub ppid: Option<u32>,
    #[serde(default)]
    pub pid_starttime: Option<u64>,
    #[serde(default)]
    pub parent_starttime: Option<u64>,
    #[serde(default)]
    pub was_live: bool,
    #[serde(default)]
    pub direct_unregister: bool,
    /// The end this registration recovered from after a transport loss.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_session_end: Option<String>,
    pub tasks: Vec<Value>,
    pub workers: Vec<Value>,
    pub pending: Vec<Value>,
    /// Every same-session human direction (verified Commander send or
    /// terminal input), processed or not, newest occurrence first (cas-1dbd).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directions: Vec<Value>,
    /// cas-131a: the directions that ask for something, oldest first, each
    /// with its time, whether the supervisor answered it and the next step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operator_asks: Vec<Value>,
}

impl SessionEnd {
    pub fn is_transport_reason(reason: &str) -> bool {
        matches!(reason, "front_transport_closed" | "transport_eof" | "front_eof" | "parent_watchdog")
    }
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
            [table],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Only fixed internal SQL is accepted. Optional subsystems may never have been
/// initialized; their absence is empty evidence, while read failures abort capture.
fn rows(
    conn: &Connection,
    table: &str,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<Value>> {
    if !table_exists(conn, table)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    Ok(stmt
        .query_map(args, |row| {
            let mut object = serde_json::Map::new();
            for (index, name) in names.iter().enumerate() {
                let value = match row.get_ref(index)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(v) => Value::from(v),
                    ValueRef::Real(v) => Value::from(v),
                    ValueRef::Text(v) => Value::String(String::from_utf8_lossy(v).into_owned()),
                    ValueRef::Blob(_) => Value::Null,
                };
                object.insert(name.clone(), value);
            }
            Ok(Value::Object(object))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn capture(conn: &Connection, id: &str, reason: Option<&str>) -> Result<()> {
    capture_end(conn, id, reason, false)
}

/// A plain unregister after /clear is distinct from deletion following a
/// reasonless shutdown. Only the first capture can record this distinction.
pub(super) fn capture_unregister(conn: &Connection, id: &str) -> Result<()> {
    capture_end(conn, id, None, true)
}

fn capture_end(conn: &Connection, id: &str, reason: Option<&str>, direct_unregister: bool) -> Result<()> {
    let epoch: Option<String> = conn
        .query_row("SELECT registered_at FROM agents WHERE id=?", [id], |row| row.get(0))
        .optional()?;
    let Some(epoch) = epoch else {
        return Ok(());
    };
    let reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    let existing: Option<String> = conn
        .query_row(
            "SELECT reason FROM agent_session_ends WHERE agent_id=? AND registered_at=?",
            params![id, epoch],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(previous) = existing {
        return promote_end(conn, id, &epoch, &previous, reason);
    }
    let Some((mut handoff, role, machine)) = snapshot(conn, id, reason)? else {
        return Ok(());
    };
    handoff.direct_unregister = direct_unregister;
    let encoded = serde_json::to_string(&handoff).map_err(|e| StoreError::Other(e.to_string()))?;
    conn.execute("INSERT INTO agent_session_ends (id,agent_id,registered_at,machine_id,role,reason,payload,ended_at) VALUES (?,?,?,?,?,?,?,?)", params![handoff.id,id,epoch,machine,role,reason,encoded,Utc::now().to_rfc3339()])?;
    Ok(())
}

fn terminal(reason: &str) -> bool {
    reason != "unknown" && !SessionEnd::is_transport_reason(reason)
}

// Transport and SessionEnd can arrive in either order. The original snapshot
// and any handoff claims belong to this exact registration.
fn promote_end(conn: &Connection, id: &str, epoch: &str, previous: &str, reason: &str) -> Result<()> {
    if !terminal(previous) && terminal(reason) {
        conn.execute(
            "UPDATE agent_session_ends SET reason=? WHERE agent_id=? AND registered_at=?",
            params![reason, id, epoch],
        )?;
    }
    Ok(())
}

fn snapshot(
    conn: &Connection,
    id: &str,
    reason: &str,
) -> Result<Option<(SessionEnd, String, Option<String>)>> {
    let identity: Option<(String, String, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT name, role, registered_at, machine_id, factory_session FROM agents WHERE id=?",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((name, role, epoch, machine, session)) = identity else {
        return Ok(None);
    };
    let (pid, ppid, pid_starttime, metadata, was_live, cc_session_id) = conn.query_row(
        "SELECT pid,ppid,pid_starttime,metadata,status IN ('active','idle'),cc_session_id FROM agents WHERE id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<i64>>(2)?,
            row.get::<_, String>(3)?, row.get(4)?, row.get(5)?)),
    )?;
    let metadata = serde_json::from_str::<Value>(&metadata).unwrap_or_default();
    let parent_starttime = metadata["ppid_starttime"]
        .as_str()
        .and_then(|s| s.parse().ok());
    let mut handoff = SessionEnd {
        id: format!("{:x}", Sha256::digest(format!("{id}\0{epoch}").as_bytes())),
        agent_id: id.into(),
        name: name.clone(),
        reason: reason.into(),
        registered_at: epoch.clone(),
        factory_session: session.clone(),
        cc_session_id,
        pid,
        ppid,
        pid_starttime: pid_starttime.and_then(|value| u64::try_from(value).ok()),
        parent_starttime,
        was_live,
        direct_unregister: false,
        recovered_session_end: metadata["recovered_session_end"].as_str().map(str::to_owned),
        tasks: Vec::new(),
        workers: Vec::new(),
        pending: Vec::new(),
        directions: Vec::new(),
        operator_asks: Vec::new(),
    };
    if role == "supervisor" {
        handoff.workers = rows(
            conn,
            "agents",
            "SELECT id,name,status,pid,factory_session FROM agents WHERE role='worker' AND (parent_id=?1 OR (factory_session=?2 AND ?2 IS NOT NULL)) ORDER BY id",
            &[&id, &session],
        )?;
        // Preserve unadopted lane evidence across a chain of successors. Use
        // current task/worker rows for those IDs, never replay old ownership.
        let mut inherited_tasks = std::collections::HashSet::new();
        let mut inherited_workers = std::collections::HashSet::new();
        let mut inherited = conn.prepare(
            "SELECT id,payload,ended_at FROM agent_session_ends
             WHERE claimed_by=? AND claimed_epoch=? AND queued_at IS NOT NULL
             ORDER BY ended_at, id",
        )?;
        let inherited = inherited
            .query_map(params![id, epoch], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut inherited_receipts = Vec::new();
        let mut inherited_asks = InheritedAskContext {
            has_claimed_predecessor: !inherited.is_empty(),
            ..Default::default()
        };
        for (receipt, payload, ended_at) in inherited {
            let previous: SessionEnd =
                serde_json::from_str(&payload).map_err(|e| StoreError::Other(e.to_string()))?;
            for task in &previous.tasks {
                if let Some(id) = task["id"].as_str() {
                    inherited_tasks.insert(id.to_string());
                }
            }
            for worker in &previous.workers {
                if let Some(id) = worker["id"].as_str() {
                    inherited_workers.insert(id.to_string());
                }
            }
            let predecessor_id = previous.agent_id.clone();
            record_predecessor_handoff(
                &mut inherited_asks,
                previous,
                &ended_at,
                &handoff.factory_session,
            );
            inherited_receipts.push(
                serde_json::json!({"inherited_handoff":receipt,"predecessor":predecessor_id}),
            );
        }
        let current_workers = rows(
            conn,
            "agents",
            "SELECT id,name,status,pid,factory_session FROM agents WHERE role='worker' ORDER BY id",
            &[],
        )?;
        for worker in current_workers {
            if worker["id"]
                .as_str()
                .is_some_and(|id| inherited_workers.contains(id))
                && !handoff.workers.iter().any(|w| w["id"] == worker["id"])
            {
                handoff.workers.push(worker);
            }
        }
        let mut owners = vec![id.to_string(), name.clone()];
        for worker in &handoff.workers {
            for key in ["id", "name"] {
                if let Some(owner) = worker[key].as_str() {
                    owners.push(owner.to_string());
                }
            }
        }
        let epic_ids = rows(
            conn,
            "working_epics",
            "SELECT epic_id FROM working_epics WHERE agent_id=?",
            &[&id],
        )?;
        let leases = rows(
            conn,
            "task_leases",
            "SELECT task_id,agent_id,epoch,acquired_at,expires_at FROM task_leases WHERE agent_id=? AND status='active' ORDER BY task_id",
            &[&id],
        )?;
        handoff.tasks = rows(conn, "tasks", "SELECT id,title,status,assignee,epic_verification_owner,deliverables,external_ref,notes FROM tasks WHERE status NOT IN ('closed','cancelled') ORDER BY id", &[])?
            .into_iter().filter(|task| {
                ["assignee", "epic_verification_owner"].iter().any(|key| task[*key].as_str().is_some_and(|owner| owners.iter().any(|s| s == owner)))
                    || epic_ids.iter().any(|epic| epic["epic_id"] == task["id"])
                    || task["id"].as_str().is_some_and(|id| inherited_tasks.contains(id))
                    || leases.iter().any(|lease| lease["task_id"] == task["id"])
            }).collect();
        // Notes are retained in the receipt; put them last in startup projections
        // so a long timeline cannot conceal the delivery ref or PR.
        for task in &mut handoff.tasks {
            if let Some(lease) = leases.iter().find(|lease| lease["task_id"] == task["id"]) {
                task["retired_lease"] = lease.clone();
            }
            if let Some(encoded) = task["deliverables"].as_str()
                && let Ok(deliverables) = serde_json::from_str::<Value>(encoded)
            {
                task["deliverables"] = deliverables;
            }
        }
        capture_prompts(conn, &mut handoff, &inherited_asks)?;
        handoff.pending.extend(rows(conn, "supervisor_queue", "SELECT id,event_type,payload,created_at FROM supervisor_queue WHERE supervisor_id=? AND processed_at IS NULL ORDER BY id", &[&id])?);
        handoff.pending.extend(rows(conn, "reminders", "SELECT id,message,trigger_type,trigger_at,trigger_event,trigger_filter,created_at,task_id FROM reminders WHERE supervisor_id=?1 AND status IN ('pending','suspended') AND (session_id IS NULL OR session_id IS ?2 OR cross_session=1) ORDER BY id", &[&id, &session])?);
        // A delivered Commander ask is still open while its deadline reminder
        // is pending. Include its original body even after transport processed it.
        let mut ask_ids = std::collections::BTreeSet::new();
        for reminder in &handoff.pending {
            if let Some(filter) = reminder["trigger_filter"].as_str()
                && let Ok(filter) = serde_json::from_str::<Value>(filter)
                && let Some(ask_id) = filter["operator_ask"].as_i64()
            {
                ask_ids.insert(ask_id);
            }
        }
        for ask_id in ask_ids {
            if !handoff.pending.iter().any(|row| row["id"] == ask_id && row["prompt"].is_string()) {
                handoff.pending.extend(rows(
                    conn,
                    "prompt_queue",
                    "SELECT id,source,target,prompt,kind,created_at FROM prompt_queue
                     WHERE id=?1 AND factory_session IS ?2 AND source='supervisor' AND lower(target)='operator' AND kind='ask'",
                    &[&ask_id, &session],
                )?);
            }
        }
        handoff.pending.extend(inherited_receipts);
        preserve_active_objective(&mut handoff, &inherited_asks);
    }
    Ok(Some((handoff, role, machine)))
}

// Match whole IDs so cas-1234 never claims work for cas-12345.
fn names_task(text: &str, id: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|token| token.eq_ignore_ascii_case(id))
}

// Read the persisted wire formats for display only. A worker's tag follows
// its message, while Cloud puts the envelope and reply route before the body.
fn blocker_step(row: &Value, linked_task: &str) -> Option<String> {
    fn attribute<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
        let (_, rest) = tag.split_once(&format!(" {key}=\""))?;
        rest.split_once('"').map(|(value, _)| value)
    }

    let prompt = row["prompt"].as_str().unwrap_or_default().trim();
    let kind = row["kind"].as_str().or_else(|| row["event_type"].as_str()).unwrap_or_default();
    let typed = matches!(kind.rsplit(':').next(), Some("blocker" | "blocked" | "task_blocked"));
    let payload = row["payload"].as_str().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let data = payload.as_ref().unwrap_or(row);
    let (sender, message, task_id) = if let Some((body, tag)) = prompt.strip_suffix("</cas-blocker>")
        .and_then(|body| body.rsplit_once("<cas-blocker"))
        && let Some((attrs, inner)) = tag.split_once('>')
        && (attrs.is_empty() || attrs.starts_with(' '))
    {
        let body = body.trim_end();
        let message = if body.is_empty() { inner } else { body };
        (attribute(attrs, "worker"), message, attribute(attrs, "task_id"))
    } else if let Some((line, rest)) = prompt.split_once('\n')
        && line.starts_with("<cas-peer-message ") && line.ends_with("/>")
        && (typed || attribute(line, "kind") == Some("blocker"))
    {
        let body = prompt.split_once("\n\n").map_or(rest, |(_, body)| body);
        (attribute(line, "from"), body, None)
    } else if typed {
        (None, data["message"].as_str().unwrap_or(prompt), data["task_id"].as_str())
    } else {
        return None;
    };
    let message = strip_cas_reply_prefix(message);
    // A worker can send a blocker without task_id. Its assignment footer
    // still identifies the work, but belongs outside the displayed excerpt.
    if !task_id.map_or_else(|| names_task(message, linked_task), |id| id == linked_task) {
        return None;
    }
    let message = message.rsplit_once("\n\n[CAS current assignment: ")
        .filter(|(_, tail)| tail.ends_with("the worker is not unassigned.]"))
        .map_or(message, |(text, _)| text);
    let owner = sender.or_else(|| ["source", "actor", "worker_name", "agent_name"].iter()
        .find_map(|key| data[*key].as_str())).unwrap_or("supervisor");
    Some(format!("Resolve blocker #{} from {owner}: {}", row["id"], excerpt_ask(message)))
}

/// Reply receipts still suppress repeat replies. Only the snapshot needs to
/// distinguish an answer from completion of the work it describes.
fn preserve_active_objective(snapshot: &mut SessionEnd, inherited: &InheritedAskContext) {
    let asks = &mut snapshot.operator_asks;
    // The resolver normally drops already answered requests on the next hop.
    if let Some(previous) = inherited.previously_answered_ids.values()
        .filter(|ask| ask["status"] == "in_progress")
        .max_by_key(|ask| ask["id"].as_i64())
        && !asks.iter().any(|ask| ask_key_from_value(ask) == ask_key_from_value(previous))
    {
        asks.insert(0, previous.clone());
    }
    let active = snapshot.tasks.iter().filter(|task| {
        matches!(task["status"].as_str(), Some("blocked" | "awaiting_merge" | "in_progress"))
    });
    // Once established, the ask/task pair survives compaction and title
    // changes. Never substitute another task when the linked work ends.
    let next_step = |ask: &Value| -> Option<(String, String)> {
        let text = ask_key_from_value(ask);
        let id = ask["task_id"].as_str().or_else(|| {
            active.clone().filter_map(|task| task["id"].as_str())
                .find(|id| names_task(&text, id))
        }).or_else(|| {
            // A pending blocker may be the only remaining evidence of work.
            text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .find(|token| token.starts_with("cas-") && token.len() > 4)
        }).or_else(|| {
            // An operator can name a task by title. Require a unique match
            // and never infer a link from a question or from recency.
            if segment_has_question(&text) {
                return None;
            }
            let words = content_stems(&text);
            let mut matches = active.clone().filter_map(|task| {
                let title = content_stems(task["title"].as_str()?);
                let id = task["id"].as_str()?;
                (!title.is_empty() && title == words).then_some(id)
            });
            let id = matches.next()?;
            matches.next().is_none().then_some(id)
        })?;
        let next = if let Some(step) = snapshot.pending.iter().find_map(|row| blocker_step(row, id)) {
            step
        } else {
            let task = active.clone().find(|task| task["id"] == id)?;
            let owner = task["assignee"].as_str().unwrap_or("supervisor");
            match task["status"].as_str() {
                Some("blocked") => format!("Resolve the blocker on {id} with {owner}"),
                Some("awaiting_merge") => format!("Review {owner}'s parked delivery for {id} before merging"),
                _ => format!("Check progress on {id} with {owner}"),
            }
        };
        Some((id.to_owned(), next))
    };

    let continuing = asks.iter().rposition(|ask| ask["status"] == "in_progress");
    if let Some(index) = continuing {
        let (status, next) = status_and_next_step(true, None, None);
        asks[index]["status"] = status.into();
        asks[index]["next_step"] = next.into();
    }
    let others = (0..asks.len()).rev().filter(|i| Some(*i) != continuing);
    for index in continuing.into_iter().chain(others) {
        let ask = &mut asks[index];
        if !ask["answered_at"].is_null()
            && let Some((id, next)) = next_step(ask)
        {
            ask["task_id"] = id.into();
            ask["status"] = "in_progress".into();
            ask["next_step"] = next.into();
            break;
        }
    }
}

/// An open operator ask inherited from a claimed predecessor handoff and
/// independently verified against `prompt_queue` (cas-8069).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedOpenAsk {
    pub id: i64,
    pub key: String,
    pub factory_session: Option<String>,
    pub source: String,
    pub device_id: Option<String>,
    pub answered: bool,
    /// Older verified IDs for the same canonical ask key superseded by `id`,
    /// settled together when a reply answers `id`.
    pub related_ids: Vec<i64>,
    /// Verified inherited Commander ask IDs under this canonical key, keeping
    /// explicit-reply authorization intact after a newer repeat wins.
    inherited_commander_ids: Vec<i64>,
    /// Verified inherited terminal ask IDs under this canonical key.
    inherited_terminal_ids: Vec<i64>,
}

impl InheritedOpenAsk {
    pub fn is_terminal(&self) -> bool {
        self.source == "terminal"
    }

    pub fn is_commander(&self) -> bool {
        self.source.starts_with("commander:") && self.device_id.is_some()
    }

    /// Whether `id` is a verified Commander ask carried by this inherited entry
    /// (including older inherited repeats superseded by a newer identical ask).
    pub fn authorizes_commander(&self, id: i64) -> bool {
        (self.id == id && self.is_commander()) || self.inherited_commander_ids.contains(&id)
    }

    /// Whether `id` is a verified terminal ask carried by this inherited entry
    /// (including older inherited repeats superseded by a newer identical ask).
    pub fn authorizes_terminal(&self, id: i64) -> bool {
        (self.id == id && self.is_terminal()) || self.inherited_terminal_ids.contains(&id)
    }
}

/// Strip a leading `[CAS reply: ...]` envelope header and/or
/// `<cas-message-quiet/>` line so threaded and quiet copies normalize to the
/// same ask text (cas-8069).
pub fn strip_cas_reply_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    let without_reply = trimmed
        .strip_prefix("[CAS reply:")
        .and_then(|rest| rest.split_once('\n').map(|(_, body)| body))
        .unwrap_or(trimmed)
        .trim_start();
    without_reply
        .strip_prefix(crate::prompt_queue_store::QUIET_MESSAGE_MARKER)
        .map(str::trim_start)
        .unwrap_or(without_reply)
}

#[derive(Default)]
struct InheritedAskContext {
    open_asks: Vec<(Value, Option<String>)>,
    previously_answered_ids: std::collections::HashMap<i64, Value>,
    previously_answered_by_key: std::collections::HashMap<String, (String, i64, Value)>,
    has_claimed_predecessor: bool,
    same_session_cutoff: Option<String>,
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_timestamp(raw: &str) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|at| at.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S"))
                .map(|at| at.and_utc())
        })
        .ok()
}

pub(crate) fn ask_chrono_cmp(a_at: &str, a_id: i64, b_at: &str, b_id: i64) -> std::cmp::Ordering {
    match (parse_timestamp(a_at), parse_timestamp(b_at)) {
        (Some(a), Some(b)) => a.cmp(&b).then_with(|| a_id.cmp(&b_id)),
        _ => a_at.cmp(b_at).then_with(|| a_id.cmp(&b_id)),
    }
}

fn timestamp_cmp(a_at: &str, b_at: &str) -> std::cmp::Ordering {
    match (parse_timestamp(a_at), parse_timestamp(b_at)) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => a_at.cmp(b_at),
    }
}

fn timestamp_gt(a_at: &str, b_at: &str) -> bool {
    timestamp_cmp(a_at, b_at) == std::cmp::Ordering::Greater
}

fn timestamp_ge(a_at: &str, b_at: &str) -> bool {
    timestamp_cmp(a_at, b_at) != std::cmp::Ordering::Less
}

fn timestamp_le(a_at: &str, b_at: &str) -> bool {
    timestamp_cmp(a_at, b_at) != std::cmp::Ordering::Greater
}

fn record_predecessor_handoff(
    ctx: &mut InheritedAskContext,
    previous: SessionEnd,
    ended_at: &str,
    successor_session: &Option<String>,
) {
    if &previous.factory_session == successor_session {
        let newer = ctx.same_session_cutoff.as_deref().is_none_or(|prior| {
            ask_chrono_cmp(ended_at, 0, prior, 0) == std::cmp::Ordering::Greater
        });
        if newer {
            ctx.same_session_cutoff = Some(ended_at.to_owned());
        }
    }
    record_predecessor_asks(ctx, previous.operator_asks, &previous.factory_session);
}

fn load_inherited_ask_context(
    conn: &Connection,
    agent_id: &str,
    registered_at: &str,
    successor_session: &Option<String>,
) -> Result<InheritedAskContext> {
    if !table_exists(conn, "agent_session_ends")? {
        return Ok(InheritedAskContext::default());
    }
    let mut stmt = conn.prepare(
        "SELECT payload,reason,ended_at FROM agent_session_ends
         WHERE role='supervisor' AND claimed_by=? AND claimed_epoch=?
         ORDER BY ended_at, id",
    )?;
    let rows = stmt
        .query_map(params![agent_id, registered_at], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        return Ok(InheritedAskContext::default());
    }
    let mut ctx = InheritedAskContext {
        has_claimed_predecessor: true,
        ..Default::default()
    };
    for (payload, reason, ended_at) in rows {
        let previous = decode(payload, reason)?;
        record_predecessor_handoff(&mut ctx, previous, &ended_at, successor_session);
    }
    Ok(ctx)
}

fn ask_key_from_value(ask: &Value) -> String {
    ask["key"]
        .as_str()
        .map(|key| collapse_ws(key).to_lowercase())
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| collapse_ws(ask["ask"].as_str().unwrap_or_default()).to_lowercase())
}

fn record_predecessor_asks(
    ctx: &mut InheritedAskContext,
    asks: Vec<Value>,
    predecessor_session: &Option<String>,
) {
    for ask in asks {
        if !ask.is_object() {
            continue;
        }
        let Some(id) = ask["id"].as_i64() else {
            continue;
        };
        let at = ask["at"].as_str().unwrap_or_default().to_owned();
        let key = ask_key_from_value(&ask);
        if !ask["answered_at"].is_null() {
            ctx.previously_answered_ids.insert(id, ask.clone());
            if !key.is_empty() {
                let replace = ctx
                    .previously_answered_by_key
                    .get(&key)
                    .is_none_or(|(old_at, old_id, _)| {
                        ask_chrono_cmp(&at, id, old_at, *old_id) == std::cmp::Ordering::Greater
                    });
                if replace {
                    ctx.previously_answered_by_key.insert(key, (at, id, ask));
                }
            }
        } else {
            ctx.open_asks.push((ask, predecessor_session.clone()));
        }
    }
}

fn ask_status_rank(status: &str) -> u8 {
    match status {
        "answered" => 3,
        "surfaced" => 2,
        "uncertain" => 1,
        _ => 0,
    }
}

fn status_and_next_step(answered: bool, delivery: Option<&str>, prior_status: Option<&str>) -> (&'static str, &'static str) {
    if answered {
        return ("answered", "check the recorded answer before taking further action");
    }
    let effective = match (delivery, prior_status) {
        (Some("surfaced"), _) | (_, Some("surfaced")) => "surfaced",
        (Some("uncertain"), _) | (_, Some("uncertain")) => "uncertain",
        _ => "unanswered",
    };
    match effective {
        "surfaced" => ("surfaced", "verify the outcome with the operator. Do not replay"),
        "uncertain" => ("uncertain", "check with the operator before acting. Do not replay"),
        _ => ("unanswered", "check what remains before responding"),
    }
}

fn excerpt_ask(text: &str) -> String {
    let mut ask: String = text.chars().take(140).collect();
    if ask.len() < text.len() {
        ask.push('…');
    }
    ask
}

const OPERATOR_ACKS: &[&str] = &[
    "ok", "okay", "k", "yes", "yep", "yeah", "sure",
    "got it", "sounds good", "go", "go ahead", "no", "nope", "👍", "✅", "👌",
];

/// Reactions that carry neither a request nor a decision.
const OPERATOR_REACTIONS: &[&str] = &[
    "thanks", "thank you", "thx", "ty", "cool", "nice", "sweet", "excellent", "awesome",
    "love it", "i love it", "i love that", "lol", "haha", ":)", "<3", "🙏", "❤️", "🎉", "🔥", "😂",
];

/// Commands that only drive the harness session. Any other slash command may
/// be a skill the operator asked for, so it stays an open ask.
const SESSION_COMMANDS: &[&str] = &[
    "clear", "compact", "config", "context", "cost", "effort", "exit", "finish", "login",
    "logout", "mcp", "model", "quit", "resume", "status", "usage",
];

/// Operator input with nothing to resolve: a harness session command (typed or
/// as its transcript markup) or a bare reaction. History keeps it; it never
/// becomes an open ask.
pub fn is_session_noise(text: &str) -> bool {
    let text = collapse_ws(strip_cas_reply_prefix(text)).to_lowercase();
    let command = if text.starts_with("<command-") {
        text.split_once("<command-name>/").and_then(|(_, rest)| rest.split('<').next())
    } else {
        text.strip_prefix('/')
    };
    command.is_some_and(|name| SESSION_COMMANDS.contains(&name.trim()))
        || OPERATOR_REACTIONS.contains(&text.trim_end_matches(['.', '!']))
}

fn dedup_trailing_consonant(word: &mut String) {
    let bytes = word.as_bytes();
    if bytes.len() >= 3 {
        let last = bytes[bytes.len() - 1];
        let prev = bytes[bytes.len() - 2];
        let is_vowel = matches!(last, b'a' | b'e' | b'i' | b'o' | b'u');
        if last == prev
            && last.is_ascii_alphabetic()
            && !is_vowel
            && last != b's'
            && !(bytes.len() <= 4 && last == b'l')
        {
            word.pop();
        }
    }
}

fn stem_token(word: &str) -> String {
    let mut w = word.to_ascii_lowercase();
    if w.len() > 4 && (w.ends_with("ies") || w.ends_with("ied")) {
        w.truncate(w.len() - 3);
        w.push('y');
    } else if w.len() > 5 && w.ends_with("ing") {
        w.truncate(w.len() - 3);
        dedup_trailing_consonant(&mut w);
    } else if w.len() > 4 && w.ends_with("ed") {
        w.truncate(w.len() - 2);
        dedup_trailing_consonant(&mut w);
    } else if w.len() > 3
        && w.ends_with('s')
        && !w.ends_with("ss")
        && !w.ends_with("us")
        && !w.ends_with("is")
    {
        w.truncate(w.len() - 1);
    }
    if w.len() >= 4 && w.ends_with('e') {
        w.truncate(w.len() - 1);
    }
    w
}

fn content_stems(text: &str) -> std::collections::BTreeSet<String> {
    const STOP_WORDS: &[&str] = &[
        "a", "an", "and", "are", "as", "at", "be", "been", "being", "but", "by", "can", "could",
        "did", "do", "does", "for", "from", "had", "has", "have", "he", "her", "him", "his", "how",
        "i", "if", "in", "into", "is", "it", "its", "just", "me", "my", "no", "not", "now", "of",
        "on", "or", "our", "out", "please", "pls", "she", "should", "so", "some", "still", "that",
        "the", "their", "them", "then", "there", "these", "they", "this", "those", "to", "too",
        "up", "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will",
        "with", "would", "yes", "you", "your",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| tok.chars().count() >= 2)
        .map(str::to_lowercase)
        .filter(|tok| !STOP_WORDS.contains(&tok.as_str()))
        .map(|tok| stem_token(&tok))
        .filter(|stem| stem.chars().count() >= 2)
        .collect()
}

fn normalize_phrase_space(text: &str) -> String {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        String::new()
    } else {
        format!(" {} ", words.join(" "))
    }
}

fn starts_like_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("• ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && trimmed[digits..]
            .strip_prefix('.')
            .or_else(|| trimmed[digits..].strip_prefix(')'))
            .is_some_and(|rest| rest.starts_with(' '))
}

fn split_sentences(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'.' | b'!' | b'?')
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_whitespace()
        {
            let candidate = line[start..=i].trim();
            // Do not split on a numbered list prefix like "1. Export..."
            let is_list_num = bytes[i] == b'.'
                && candidate.len() <= 4
                && candidate[..candidate.len() - 1].bytes().all(|b| b.is_ascii_digit());
            if !is_list_num && !candidate.is_empty() {
                parts.push(candidate);
                start = i + 1;
            }
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn segment_has_question(segment: &str) -> bool {
    segment.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty()
            && split_sentences(trimmed)
                .iter()
                .any(|sentence| sentence.trim_end().ends_with('?'))
    })
}

fn is_non_final_segment(segment: &str, padded_ask: &str) -> bool {
    const NON_FINAL_PHRASES: &[&str] = &[
        "in progress", "not done", "not finished", "not complete", "not completed", "not yet",
        "not started", "haven t started", "hasn t started", "haven t finished", "hasn t finished",
        "haven t done", "hasn t done", "pending", "waiting on", "waiting for", "blocked on",
        "blocked by", "is blocked", "still blocked", "still working", "working on", "will do",
        "starting now", "running now", "queued to", "next step",
    ];
    if segment_has_question(segment) {
        return true;
    }
    let padded = normalize_phrase_space(segment);
    NON_FINAL_PHRASES.iter().any(|phrase| {
        let needle = format!(" {phrase} ");
        padded.contains(&needle) && !padded_ask.contains(&needle)
    })
}

fn required_overlap(total: usize) -> usize {
    match total {
        0 => usize::MAX,
        1 => 1,
        2 => 2,
        3 => 2,
        4 => 3,
        5 | 6 => 3,
        7 | 8 => 4,
        _ => 5.min(total.div_ceil(2)),
    }
}

fn stems_match_ask(
    seg_stems: &std::collections::BTreeSet<String>,
    stems: &std::collections::BTreeSet<String>,
    unique_stems: &[&String],
) -> bool {
    let total = stems.len();
    if total == 0 {
        return false;
    }
    let overlap = stems.iter().filter(|stem| seg_stems.contains(*stem)).count();
    if overlap < required_overlap(total) {
        return false;
    }
    unique_stems.is_empty() || unique_stems.iter().any(|stem| seg_stems.contains(*stem))
}

fn reply_matches_ask_keys(keys: &[&str], reply: &str) -> Vec<usize> {
    let trimmed = collapse_ws(reply);
    let lower = trimmed.to_lowercase();
    if lower.is_empty() || OPERATOR_ACKS.contains(&lower.trim_end_matches(['.', '!', '?'])) {
        return Vec::new();
    }
    let ask_stems: Vec<std::collections::BTreeSet<String>> =
        keys.iter().map(|key| content_stems(key)).collect();
    let padded_asks: Vec<String> = keys.iter().map(|key| normalize_phrase_space(key)).collect();
    let unique_stems_per_ask: Vec<Vec<&String>> = ask_stems
        .iter()
        .enumerate()
        .map(|(index, stems)| {
            stems
                .iter()
                .filter(|stem| {
                    ask_stems
                        .iter()
                        .enumerate()
                        .all(|(other, other_stems)| other == index || !other_stems.contains(*stem))
                })
                .collect()
        })
        .collect();
    let matches_other = |seg_stems: &std::collections::BTreeSet<String>, ask_index: usize| {
        (0..ask_stems.len()).any(|other| {
            other != ask_index
                && stems_match_ask(seg_stems, &ask_stems[other], &unique_stems_per_ask[other])
        })
    };
    let raw_lines: Vec<(usize, &str, std::collections::BTreeSet<String>)> = reply
        .lines()
        .filter_map(|line| {
            let trimmed_start = line.trim_start();
            let text = trimmed_start.trim_end();
            if text.is_empty() {
                return None;
            }
            let indent = line.len() - trimmed_start.len();
            Some((indent, text, content_stems(text)))
        })
        .collect();
    let is_checklist = raw_lines
        .iter()
        .any(|(_, text, _)| starts_like_list_item(text));
    let whole_reply = reply.trim();
    let whole_stems = (raw_lines.len() > 1 && !is_checklist).then(|| content_stems(whole_reply));
    let mut matched_indices = Vec::new();
    for (index, stems) in ask_stems.iter().enumerate() {
        if stems.is_empty() {
            continue;
        }
        let mut matched = false;
        for (line_idx, (indent, line_text, line_stems)) in raw_lines.iter().enumerate() {
            // Keep a heading or ask echo attached when the next line is a
            // non-final continuation or clarifying question for this item.
            let next_is_non_final_cont = raw_lines.get(line_idx + 1).is_some_and(
                |(next_indent, next_text, next_stems)| {
                    is_non_final_segment(next_text, &padded_asks[index])
                        && !matches_other(next_stems, index)
                        && (line_text.ends_with(':')
                            || *next_indent > *indent
                            || !starts_like_list_item(next_text))
                },
            );
            if next_is_non_final_cont {
                continue;
            }
            if !is_non_final_segment(line_text, &padded_asks[index])
                && stems_match_ask(line_stems, stems, &unique_stems_per_ask[index])
            {
                matched = true;
                break;
            }
            if !starts_like_list_item(line_text) {
                let sentences = split_sentences(line_text);
                if sentences.len() > 1 {
                    let sent_stems: Vec<std::collections::BTreeSet<String>> =
                        sentences.iter().map(|s| content_stems(s)).collect();
                    for (sent_idx, sentence) in sentences.iter().enumerate() {
                        // Do not split "Export the refund list. It is still in progress."
                        // or "Export the refund list. Did you want CSV or JSON?" into a
                        // standalone ask echo followed by a non-final continuation.
                        let mut followed_by_non_final = false;
                        for next_idx in (sent_idx + 1)..sentences.len() {
                            if matches_other(&sent_stems[next_idx], index) {
                                break;
                            }
                            if is_non_final_segment(sentences[next_idx], &padded_asks[index]) {
                                followed_by_non_final = true;
                                break;
                            }
                        }
                        if followed_by_non_final {
                            continue;
                        }
                        if !is_non_final_segment(sentence, &padded_asks[index])
                            && stems_match_ask(
                                &sent_stems[sent_idx],
                                stems,
                                &unique_stems_per_ask[index],
                            )
                        {
                            matched = true;
                            break;
                        }
                    }
                    if matched {
                        break;
                    }
                }
            }
        }
        if !matched
            && let Some(whole_stems) = whole_stems.as_ref()
            && !is_non_final_segment(whole_reply, &padded_asks[index])
            && stems_match_ask(whole_stems, stems, &unique_stems_per_ask[index])
        {
            matched = true;
        }
        if matched {
            matched_indices.push(index);
        }
    }
    matched_indices
}

/// Match a non-harness operator prompt against claimed-predecessor open
/// terminal asks (cas-8069). Exact whitespace-collapsed case-insensitive
/// match; newest `(at, id)` wins because `asks` is ordered oldest-first.
pub fn match_inherited_terminal_prompt<'a>(
    asks: &'a [InheritedOpenAsk],
    prompt: &str,
) -> Option<&'a InheritedOpenAsk> {
    let key = collapse_ws(prompt).to_lowercase();
    if key.is_empty() {
        return None;
    }
    asks.iter()
        .rev()
        .find(|ask| !ask.answered && ask.is_terminal() && ask.key == key)
}

/// Match an ordinary successor reply (without explicit `reply_to`) against
/// currently unanswered inherited asks (cas-8069). Unrelated replies,
/// `no_action` updates, questions (`?`), and non-final progress readbacks
/// (`in progress`, `pending`, `blocked`, etc.) return empty.
pub fn match_inherited_asks_in_reply<'a>(
    asks: &'a [InheritedOpenAsk],
    reply: &str,
) -> Vec<&'a InheritedOpenAsk> {
    let open: Vec<&InheritedOpenAsk> = asks.iter().filter(|ask| !ask.answered).collect();
    if open.is_empty() {
        return Vec::new();
    }
    let keys: Vec<&str> = open.iter().map(|ask| ask.key.as_str()).collect();
    reply_matches_ask_keys(&keys, reply)
        .into_iter()
        .map(|index| open[index])
        .collect()
}

struct RefreshedInheritedAsk {
    value: Value,
    answered_reply_id: Option<i64>,
    factory_session: Option<String>,
    predecessor_session: Option<String>,
    source: String,
    device_id: Option<String>,
}

struct MergedAskEntry {
    value: Value,
    answered_reply_id: Option<i64>,
    is_inherited_key: bool,
    origin_sessions: Vec<Option<String>>,
    factory_session: Option<String>,
    source: String,
    device_id: Option<String>,
    related_ids: Vec<i64>,
    inherited_commander_ids: Vec<i64>,
    inherited_terminal_ids: Vec<i64>,
}

fn answer_covers_ask(
    answered_at: &str,
    answered_reply_id: Option<i64>,
    ask_at: &str,
    ask_id: i64,
) -> bool {
    answered_reply_id.is_none_or(|reply_id| reply_id > ask_id) && timestamp_ge(answered_at, ask_at)
}

fn refresh_inherited_asks_live(
    conn: &Connection,
    name: &str,
    id: &str,
    session: &Option<String>,
    inherited: &InheritedAskContext,
) -> Result<Vec<RefreshedInheritedAsk>> {
    use crate::prompt_queue_store::SURFACED_RECEIPT_SOURCES_SQL;

    if inherited.open_asks.is_empty() {
        return Ok(Vec::new());
    }
    let has_queue = table_exists(conn, "prompt_queue")?;
    let mut refreshed = Vec::new();
    for (ask_val, predecessor_session) in &inherited.open_asks {
        let Some(ask_id) = ask_val["id"].as_i64() else {
            continue;
        };
        if inherited.previously_answered_ids.contains_key(&ask_id) {
            continue;
        }
        let prior_status = ask_val["status"].as_str();
        if has_queue {
            let row = conn
                .query_row(
                    &format!(
                        "WITH target AS (
                            SELECT id, factory_session FROM prompt_queue WHERE id = ?4
                         ), replies AS MATERIALIZED (
                            SELECT r.id, r.created_at, r.prompt, r.factory_session,
                                   COALESCE(r.kind, json_extract(r.prompt, '$.kind'), 'answer') AS reply_kind
                            FROM prompt_queue r, target t
                            WHERE (r.factory_session IS ?3
                                   OR r.factory_session IS t.factory_session
                                   OR r.factory_session IS ?5)
                              AND lower(r.target) = 'operator' AND r.source = 'supervisor'
                              AND json_valid(r.prompt)
                         ), links AS (
                            SELECT r.id, r.created_at, r.reply_kind, r.factory_session AS reply_session,
                                   json_extract(r.prompt, '$.reply_to') AS ask,
                                   json_extract(r.prompt, '$.reply_to_session') AS ask_session,
                                   1 AS check_session
                            FROM replies r
                            UNION ALL SELECT r.id, r.created_at, r.reply_kind, r.factory_session, j.value, NULL, 0
                              FROM replies r, json_each(r.prompt, '$.answered_ids') j
                            UNION ALL SELECT r.id, r.created_at, r.reply_kind, r.factory_session, a.prompt_id, NULL, 0
                              FROM replies r JOIN commander_explicit_answers a ON a.reply_id = r.id
                         )
                         SELECT q.source, q.target, q.prompt, q.created_at, q.factory_session,
                                COALESCE(NULLIF(trim(q.origin_agent_id), ''), NULLIF(trim(q.operator_device_id), '')) AS device_id,
                                CASE WHEN json_valid(q.attribution_json) THEN json_extract(q.attribution_json, '$.reply_text') END AS reply_text,
                                (SELECT l.created_at FROM links l
                                  WHERE l.ask = q.id AND l.id > q.id AND l.reply_kind IN ('answer', 'status')
                                    AND (l.check_session = 0
                                         OR (l.reply_session IS q.factory_session
                                             AND (l.ask_session IS NULL OR l.ask_session IS q.factory_session OR l.ask_session IS ?5))
                                         OR (l.reply_session IS ?5
                                             AND (l.ask_session IS NULL OR l.ask_session IS ?5 OR l.ask_session IS q.factory_session))
                                         OR (l.reply_session IS NOT q.factory_session
                                             AND (l.ask_session IS q.factory_session OR l.ask_session IS ?5)))
                                  ORDER BY l.created_at ASC, l.id ASC LIMIT 1) AS answered_at,
                                (SELECT l.id FROM links l
                                  WHERE l.ask = q.id AND l.id > q.id AND l.reply_kind IN ('answer', 'status')
                                    AND (l.check_session = 0
                                         OR (l.reply_session IS q.factory_session
                                             AND (l.ask_session IS NULL OR l.ask_session IS q.factory_session OR l.ask_session IS ?5))
                                         OR (l.reply_session IS ?5
                                             AND (l.ask_session IS NULL OR l.ask_session IS ?5 OR l.ask_session IS q.factory_session))
                                         OR (l.reply_session IS NOT q.factory_session
                                             AND (l.ask_session IS q.factory_session OR l.ask_session IS ?5)))
                                  ORDER BY l.created_at ASC, l.id ASC LIMIT 1) AS answered_reply_id,
                                (SELECT MIN(l.created_at) FROM links l
                                  WHERE l.ask = q.id AND l.id > q.id AND l.reply_kind = 'receipt'
                                    AND (l.check_session = 0
                                         OR (l.reply_session IS q.factory_session
                                             AND (l.ask_session IS NULL OR l.ask_session IS q.factory_session OR l.ask_session IS ?5))
                                         OR (l.reply_session IS ?5
                                             AND (l.ask_session IS NULL OR l.ask_session IS ?5 OR l.ask_session IS q.factory_session))
                                         OR (l.reply_session IS NOT q.factory_session
                                             AND (l.ask_session IS q.factory_session OR l.ask_session IS ?5)))) AS receipt_at,
                                q.highest_stage, q.acked_at, q.acked_via, q.processed_at, q.transport_delivered_at,
                                q.operator_verified, q.origin_kind, q.origin_agent_id,
                                EXISTS (SELECT 1 FROM prompt_queue_recipient_ack a
                                        WHERE a.prompt_id = q.id AND a.recipient IN (?1, ?2, q.target, 'supervisor')) AS recipient_acked,
                                EXISTS (SELECT 1 FROM prompt_queue_recipient_seen s
                                        WHERE s.prompt_id = q.id AND s.recipient IN (?1, ?2, q.target, 'supervisor')
                                          AND s.source IN {SURFACED_RECEIPT_SOURCES_SQL}) AS recipient_seen
                         FROM prompt_queue q
                         WHERE q.id = ?4"
                    ),
                    params![name, id, session, ask_id, predecessor_session],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, Option<String>>(7)?,
                            row.get::<_, Option<i64>>(8)?,
                            row.get::<_, Option<String>>(9)?,
                            row.get::<_, Option<String>>(10)?,
                            row.get::<_, Option<String>>(11)?,
                            row.get::<_, Option<String>>(12)?,
                            row.get::<_, Option<String>>(13)?,
                            row.get::<_, Option<String>>(14)?,
                            row.get::<_, Option<i64>>(15)?,
                            row.get::<_, Option<String>>(16)?,
                            row.get::<_, Option<String>>(17)?,
                            row.get::<_, bool>(18)?,
                            row.get::<_, bool>(19)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((
                source,
                target,
                prompt,
                created_at,
                row_session,
                device_id,
                reply_text,
                answered_at,
                answered_reply_id,
                receipt_at,
                highest_stage,
                acked_at,
                acked_via,
                processed_at,
                transport_delivered_at,
                operator_verified,
                origin_kind,
                origin_agent_id,
                recipient_acked,
                recipient_seen,
            )) = row
            {
                let verified_terminal =
                    source == "terminal" && target == "terminal-history" && processed_at.is_some();
                let verified_commander = source.starts_with("commander:")
                    && operator_verified == Some(1)
                    && origin_kind.as_deref() == Some("paired_device")
                    && origin_agent_id.as_deref().is_some_and(|v| !v.trim().is_empty());
                if !verified_terminal && !verified_commander {
                    continue;
                }
                let delivery = if answered_at.is_some() {
                    Some("answered")
                } else if verified_terminal {
                    None
                } else if matches!(
                    highest_stage.as_deref(),
                    Some("dropped" | "suppressed" | "abandoned")
                ) || recipient_acked
                {
                    Some("settled")
                } else if acked_via.as_deref() == Some("hook_surfaced")
                    || (receipt_at.is_some() && receipt_at == acked_at)
                {
                    Some("surfaced")
                } else if acked_at.is_some() || highest_stage.as_deref() == Some("confirmed") {
                    Some("settled")
                } else if recipient_seen {
                    Some("surfaced")
                } else if processed_at.is_some() || transport_delivered_at.is_some() {
                    Some("uncertain")
                } else {
                    Some("pending")
                };
                if delivery == Some("settled") {
                    continue;
                }
                let text = collapse_ws(
                    reply_text
                        .as_deref()
                        .unwrap_or_else(|| strip_cas_reply_prefix(&prompt)),
                );
                let key = text.to_lowercase();
                if key.is_empty() || OPERATOR_ACKS.contains(&key.trim_end_matches(['.', '!', '?'])) {
                    continue;
                }
                let (status, next_step) =
                    status_and_next_step(answered_at.is_some(), delivery, prior_status);
                refreshed.push(RefreshedInheritedAsk {
                    value: serde_json::json!({
                        "id": ask_id,
                        "key": key,
                        "ask": excerpt_ask(&text),
                        "at": created_at,
                        "status": status,
                        "answered_at": answered_at,
                        "next_step": next_step,
                    }),
                    answered_reply_id,
                    factory_session: row_session,
                    predecessor_session: predecessor_session.clone(),
                    source,
                    device_id: if verified_commander { device_id } else { None },
                });
                continue;
            }
        }
        // Fallback when the original prompt_queue row is absent (e.g. aged/synthetic receipt).
        let answered: Option<(i64, String)> = if has_queue {
            conn.query_row(
                "WITH replies AS MATERIALIZED (
                    SELECT id, created_at, prompt, factory_session,
                           COALESCE(kind, json_extract(prompt, '$.kind'), 'answer') AS reply_kind
                    FROM prompt_queue
                    WHERE (factory_session IS ?1 OR factory_session IS ?3)
                      AND lower(target) = 'operator' AND source = 'supervisor'
                      AND json_valid(prompt)
                 ), links AS (
                    SELECT r.id, r.created_at, r.reply_kind, r.factory_session AS reply_session,
                           json_extract(r.prompt, '$.reply_to') AS ask,
                           json_extract(r.prompt, '$.reply_to_session') AS ask_session,
                           1 AS check_session
                    FROM replies r
                    UNION ALL SELECT r.id, r.created_at, r.reply_kind, r.factory_session, j.value, NULL, 0
                      FROM replies r, json_each(r.prompt, '$.answered_ids') j
                    UNION ALL SELECT r.id, r.created_at, r.reply_kind, r.factory_session, a.prompt_id, NULL, 0
                      FROM replies r JOIN commander_explicit_answers a ON a.reply_id = r.id
                 )
                 SELECT id, created_at FROM links
                 WHERE ask = ?2 AND id > ?2 AND reply_kind IN ('answer', 'status')
                   AND (check_session = 0
                        OR (reply_session IS ?3 AND (ask_session IS NULL OR ask_session IS ?3))
                        OR (reply_session IS NOT ?3 AND ask_session IS ?3))
                 ORDER BY created_at ASC, id ASC
                 LIMIT 1",
                params![session, ask_id, predecessor_session],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        } else {
            None
        };
        let (answered_reply_id, answered_at) = match answered {
            Some((rid, at)) => (Some(rid), Some(at)),
            None => (None, None),
        };
        let mut carried = ask_val.clone();
        let key = ask_key_from_value(&carried);
        if key.is_empty() {
            continue;
        }
        carried["key"] = Value::String(key);
        let (status, next_step) = status_and_next_step(answered_at.is_some(), None, prior_status);
        carried["status"] = Value::String(status.into());
        carried["answered_at"] = answered_at.map(Value::String).unwrap_or(Value::Null);
        carried["next_step"] = Value::String(next_step.into());
        refreshed.push(RefreshedInheritedAsk {
            value: carried,
            answered_reply_id,
            factory_session: predecessor_session.clone(),
            predecessor_session: predecessor_session.clone(),
            source: String::new(),
            device_id: None,
        });
    }
    Ok(refreshed)
}

fn resolve_unbound_replies(
    conn: &Connection,
    session: &Option<String>,
    same_session_cutoff: Option<&str>,
    entries: &mut [MergedAskEntry],
) -> Result<()> {
    if !entries
        .iter()
        .any(|item| item.is_inherited_key && item.value["answered_at"].is_null())
        || !table_exists(conn, "prompt_queue")?
    {
        return Ok(());
    }
    let mut sessions_to_scan: Vec<Option<String>> = vec![session.clone()];
    for entry in entries
        .iter()
        .filter(|item| item.is_inherited_key && item.value["answered_at"].is_null())
    {
        for origin in &entry.origin_sessions {
            if !sessions_to_scan.contains(origin) {
                sessions_to_scan.push(origin.clone());
            }
        }
    }
    let mut stmt = conn.prepare(
        "SELECT r.id, r.created_at, json_extract(r.prompt, '$.message')
         FROM prompt_queue r
         WHERE r.factory_session IS ?1 AND lower(r.target) = 'operator' AND r.source = 'supervisor'
           AND json_valid(r.prompt)
           AND COALESCE(r.kind, json_extract(r.prompt, '$.kind'), 'answer') IN ('answer', 'status')
           AND json_extract(r.prompt, '$.reply_to') IS NULL
           AND COALESCE(json_array_length(json_extract(r.prompt, '$.answered_ids')), 0) = 0
           AND NOT EXISTS (SELECT 1 FROM commander_explicit_answers a WHERE a.reply_id = r.id)
         ORDER BY r.id ASC",
    )?;
    let mut unbound: Vec<(i64, String, Option<String>, String)> = Vec::new();
    for scan_session in sessions_to_scan {
        let is_current_session = &scan_session == session;
        let rows = stmt
            .query_map(params![scan_session], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (reply_id, reply_at, message) in rows {
            let Some(message) = message.filter(|m| !m.trim().is_empty()) else {
                continue;
            };
            if is_current_session
                && let Some(cutoff) = same_session_cutoff
                && !timestamp_gt(&reply_at, cutoff)
            {
                continue;
            }
            unbound.push((reply_id, reply_at, scan_session.clone(), message));
        }
    }
    unbound.sort_by_key(|(reply_id, _, _, _)| *reply_id);
    for (reply_id, reply_at, reply_session, message) in unbound {
        let is_current_session = &reply_session == session;
        let open_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.is_inherited_key
                    && item.value["answered_at"].is_null()
                    && (is_current_session || item.origin_sessions.contains(&reply_session))
                    && item.value["id"].as_i64().is_some_and(|ask_id| {
                        let ask_at = item.value["at"].as_str().unwrap_or_default();
                        answer_covers_ask(&reply_at, Some(reply_id), ask_at, ask_id)
                    })
            })
            .map(|(index, _)| index)
            .collect();
        if open_indices.is_empty() {
            continue;
        }
        let keys: Vec<&str> = open_indices
            .iter()
            .map(|&index| entries[index].value["key"].as_str().unwrap_or_default())
            .collect();
        for matched in reply_matches_ask_keys(&keys, &message) {
            let entry = &mut entries[open_indices[matched]];
            let (status, next_step) = status_and_next_step(true, None, None);
            entry.value["status"] = Value::String(status.into());
            entry.value["answered_at"] = Value::String(reply_at.clone());
            entry.value["next_step"] = Value::String(next_step.into());
            entry.answered_reply_id = Some(reply_id);
        }
    }
    Ok(())
}

struct SessionDirections {
    /// Current-session directions eligible for this registration (after
    /// `same_session_cutoff`, if any).
    eligible: Vec<Value>,
    /// Verified pending Commander rows at or before `same_session_cutoff` that
    /// remain retargetable in `prompt_queue`. Used solely to retain existing
    /// ID/key answered tombstones across same-session hops; never emitted as
    /// new ask candidates, `directions`, or `pending`.
    cutoff_pending_commander: Vec<Value>,
}

fn query_session_directions(
    conn: &Connection,
    name: &str,
    id: &str,
    session: &Option<String>,
    registered_floor: Option<&str>,
    same_session_cutoff: Option<&str>,
    as_of: Option<chrono::DateTime<Utc>>,
) -> Result<SessionDirections> {
    use crate::prompt_queue_store::SURFACED_RECEIPT_SOURCES_SQL;

    let commander_ceiling = as_of.unwrap_or_else(Utc::now).to_rfc3339();
    let mut directions = rows(
        conn,
        "prompt_queue",
        &format!("WITH replies AS MATERIALIZED (
            SELECT id,created_at,prompt,COALESCE(kind,json_extract(prompt,'$.kind'),'answer') AS reply_kind
            FROM prompt_queue WHERE factory_session IS ?3 AND lower(target)='operator' AND source='supervisor'
              AND json_valid(prompt)
         ), links AS (
            SELECT id,created_at,reply_kind,json_extract(prompt,'$.reply_to') AS ask FROM replies
              WHERE COALESCE(json_extract(prompt,'$.reply_to_session'),?3) IS ?3
            UNION ALL SELECT r.id,r.created_at,r.reply_kind,j.value FROM replies r, json_each(r.prompt,'$.answered_ids') j
            UNION ALL SELECT r.id,r.created_at,r.reply_kind,a.prompt_id FROM replies r
              JOIN commander_explicit_answers a ON a.reply_id=r.id
         ), answers AS (
            SELECT ask,
                   MIN(created_at) FILTER (WHERE reply_kind IN ('answer','status')) AS answered_at,
                   MIN(id) FILTER (WHERE reply_kind IN ('answer','status')) AS answered_reply_id,
                   MIN(created_at) FILTER (WHERE reply_kind='receipt') AS receipt_at
            FROM links WHERE id>ask AND typeof(ask)='integer' GROUP BY ask
         )
         SELECT q.id,source,target,prompt,kind,created_at,operator_device_id,answered_at,answered_reply_id,
            COALESCE(NULLIF(trim(origin_agent_id),''), NULLIF(trim(operator_device_id),'')) AS device_id,
            CASE WHEN json_valid(attribution_json) THEN json_extract(attribution_json,'$.reply_text') END AS reply_text,
            (source LIKE 'commander:%'
             AND processed_at IS NULL AND acked_at IS NULL AND transport_delivered_at IS NULL
             AND COALESCE(highest_stage,'') NOT IN ('dropped','suppressed','abandoned','confirmed')
             AND NOT EXISTS (SELECT 1 FROM prompt_queue_recipient_ack a
                             WHERE a.prompt_id=q.id AND a.recipient IN (?1,?2,'supervisor'))
             AND NOT EXISTS (SELECT 1 FROM prompt_queue_recipient_seen s
                             WHERE s.prompt_id=q.id AND s.recipient IN (?1,?2,'supervisor')
                               AND s.source IN {SURFACED_RECEIPT_SOURCES_SQL})) AS pending_commander,
            CASE WHEN answered_at IS NOT NULL THEN 'answered'
                 WHEN source='terminal' THEN NULL
                 WHEN highest_stage IN ('dropped','suppressed','abandoned')
                   OR EXISTS (SELECT 1 FROM prompt_queue_recipient_ack a
                              WHERE a.prompt_id=q.id AND a.recipient IN (?1,?2,'supervisor')) THEN 'settled'
                 WHEN acked_via='hook_surfaced' OR (receipt_at IS NOT NULL AND receipt_at=acked_at) THEN 'surfaced'
                 WHEN acked_at IS NOT NULL OR highest_stage='confirmed' THEN 'settled'
                 WHEN EXISTS (SELECT 1 FROM prompt_queue_recipient_seen s
                              WHERE s.prompt_id=q.id AND s.recipient IN (?1,?2,'supervisor')
                                AND s.source IN {SURFACED_RECEIPT_SOURCES_SQL}) THEN 'surfaced'
                 WHEN processed_at IS NOT NULL OR transport_delivered_at IS NOT NULL THEN 'uncertain'
                 ELSE 'pending' END AS delivery
          FROM prompt_queue q LEFT JOIN answers ON answers.ask=q.id
          WHERE factory_session IS ?3 AND (
            (source LIKE 'commander:%' AND operator_verified=1 AND origin_kind='paired_device'
             AND origin_agent_id IS NOT NULL AND (target IN (?1,?2) OR (target='supervisor' AND ?3 IS NOT NULL))
             AND julianday(created_at) <= julianday(?5)
             AND (?4 IS NULL OR ?6 IS NOT NULL OR julianday(created_at) >= julianday(?4)))
            OR (source='terminal' AND target='terminal-history' AND processed_at IS NOT NULL))
          ORDER BY julianday(created_at) DESC, id DESC"),
        &[
            &name,
            &id,
            session,
            &registered_floor,
            &commander_ceiling,
            &same_session_cutoff,
        ],
    )?;
    if let Some(cutoff) = as_of {
        let cutoff_str = cutoff.to_rfc3339();
        directions.retain(|row| {
            row["created_at"]
                .as_str()
                .is_some_and(|at| timestamp_le(at, &cutoff_str))
        });
    }
    let mut cutoff_pending_commander = Vec::new();
    if let Some(cutoff) = same_session_cutoff {
        let mut eligible = Vec::with_capacity(directions.len());
        for row in directions {
            if row["created_at"]
                .as_str()
                .is_some_and(|at| timestamp_gt(at, cutoff))
            {
                eligible.push(row);
            } else if row["pending_commander"].as_i64() == Some(1) {
                cutoff_pending_commander.push(row);
            }
        }
        directions = eligible;
    }
    Ok(SessionDirections {
        eligible: directions,
        cutoff_pending_commander,
    })
}

fn resolve_supervisor_asks(
    conn: &Connection,
    name: &str,
    id: &str,
    session: &Option<String>,
    registered_floor: Option<&str>,
    as_of: Option<chrono::DateTime<Utc>>,
    inherited: &InheritedAskContext,
) -> Result<(Vec<Value>, Vec<MergedAskEntry>)> {
    let session_dirs = query_session_directions(
        conn,
        name,
        id,
        session,
        registered_floor,
        inherited.same_session_cutoff.as_deref(),
        as_of,
    )?;
    let refreshed_inherited = refresh_inherited_asks_live(conn, name, id, session, inherited)?;
    let mut merged = merge_operator_asks(
        refreshed_inherited,
        &session_dirs.eligible,
        &session_dirs.cutoff_pending_commander,
        session,
        inherited,
    );
    resolve_unbound_replies(
        conn,
        session,
        inherited.same_session_cutoff.as_deref(),
        &mut merged,
    )?;
    Ok((session_dirs.eligible, merged))
}

/// Transport can finish while the pane is busy. Recover that input as evidence
/// only, using the same identity and answer receipts as the direction history.
fn capture_prompts(
    conn: &Connection,
    handoff: &mut SessionEnd,
    inherited: &InheritedAskContext,
) -> Result<()> {
    let session = &handoff.factory_session;
    let name = &handoff.name;
    let id = &handoff.agent_id;
    let registered_floor = (!inherited.has_claimed_predecessor
        || inherited.same_session_cutoff.is_some())
    .then_some(handoff.registered_at.as_str());
    handoff.pending = rows(
        conn,
        "prompt_queue",
        "SELECT id,source,target,prompt,kind,created_at FROM prompt_queue
         WHERE processed_at IS NULL AND acked_at IS NULL AND source NOT LIKE 'commander:%'
           AND COALESCE(highest_stage,'') NOT IN ('confirmed','dropped','suppressed','abandoned')
           AND (factory_session IS NULL OR factory_session IS ?3)
           AND (target IN (?1,?2) OR source IN (?1,?2)) ORDER BY id",
        &[name, id, session],
    )?;
    let (directions, merged) =
        resolve_supervisor_asks(conn, name, id, session, registered_floor, None, inherited)?;
    handoff.directions = directions;
    handoff.operator_asks = merged.into_iter().map(|entry| entry.value).collect();
    let mut answered_by_id: std::collections::HashMap<i64, String> = handoff
        .operator_asks
        .iter()
        .filter_map(|ask| {
            Some((
                ask["id"].as_i64()?,
                ask["answered_at"].as_str()?.to_owned(),
            ))
        })
        .collect();
    for (prev_id, prev_ask) in &inherited.previously_answered_ids {
        if let Some(at) = prev_ask["answered_at"].as_str() {
            answered_by_id.entry(*prev_id).or_insert_with(|| at.to_owned());
        }
    }
    let mut answered_by_key: std::collections::HashMap<String, (String, i64, String)> =
        std::collections::HashMap::new();
    for ask in &handoff.operator_asks {
        let Some(answered_at) = ask["answered_at"].as_str() else {
            continue;
        };
        let Some(ask_id) = ask["id"].as_i64() else {
            continue;
        };
        let key = ask_key_from_value(ask);
        if !key.is_empty() {
            let at = ask["at"].as_str().unwrap_or_default().to_owned();
            answered_by_key.insert(key, (at, ask_id, answered_at.to_owned()));
        }
    }
    for (key, (prev_at, prev_id, prev_ask)) in &inherited.previously_answered_by_key {
        let Some(answered_at) = prev_ask["answered_at"].as_str() else {
            continue;
        };
        let replace = answered_by_key.get(key).is_none_or(|(cur_at, cur_id, _)| {
            ask_chrono_cmp(prev_at, *prev_id, cur_at, *cur_id) == std::cmp::Ordering::Greater
        });
        if replace {
            answered_by_key.insert(
                key.clone(),
                (prev_at.clone(), *prev_id, answered_at.to_owned()),
            );
        }
    }
    // Exclude transient helper fields from both serialized views.
    for row in &mut handoff.directions {
        if let Some(id) = row["id"].as_i64()
            && row["answered_at"].is_null()
        {
            let matched_answered_at = answered_by_id.get(&id).cloned().or_else(|| {
                let text = row["reply_text"].as_str().unwrap_or_else(|| {
                    strip_cas_reply_prefix(row["prompt"].as_str().unwrap_or_default())
                });
                let key = collapse_ws(text).to_lowercase();
                let created_at = row["created_at"].as_str().unwrap_or_default();
                answered_by_key.get(&key).and_then(|(ans_at, ans_id, answered_at)| {
                    (ask_chrono_cmp(created_at, id, ans_at, *ans_id)
                        != std::cmp::Ordering::Greater)
                        .then(|| answered_at.clone())
                })
            });
            if let Some(answered_at) = matched_answered_at {
                row["answered_at"] = Value::String(answered_at);
                row["delivery"] = Value::String("answered".into());
            }
        }
        if let Some(fields) = row.as_object_mut() {
            fields.remove("reply_text");
            fields.remove("answered_reply_id");
            fields.remove("device_id");
            fields.remove("pending_commander");
            fields.retain(|_, v| !v.is_null());
        }
        if matches!(row["delivery"].as_str(), Some("uncertain" | "pending")) {
            handoff.pending.push(row.clone());
        }
    }
    Ok(())
}

fn retain_newer_tombstone(
    tombstones: &mut std::collections::HashMap<String, Value>,
    key: String,
    tomb: &Value,
) {
    let tomb_at = tomb["at"].as_str().unwrap_or_default();
    let tomb_id = tomb["id"].as_i64().unwrap_or_default();
    let replace = tombstones.get(&key).is_none_or(|cur| {
        ask_chrono_cmp(
            tomb_at,
            tomb_id,
            cur["at"].as_str().unwrap_or_default(),
            cur["id"].as_i64().unwrap_or_default(),
        ) == std::cmp::Ordering::Greater
    });
    if replace {
        tombstones.insert(key, tomb.clone());
    }
}

fn merge_operator_asks(
    inherited_asks: Vec<RefreshedInheritedAsk>,
    directions: &[Value],
    cutoff_pending_commander: &[Value],
    current_session: &Option<String>,
    inherited: &InheritedAskContext,
) -> Vec<MergedAskEntry> {
    let mut suppressed_unread_tombstones: std::collections::HashMap<String, Value> =
        std::collections::HashMap::new();
    let mut candidates: Vec<MergedAskEntry> = Vec::new();
    for item in inherited_asks {
        let mut origins = Vec::new();
        if let Some(sess) = item.factory_session.clone() {
            origins.push(Some(sess));
        }
        if !origins.contains(&item.predecessor_session) {
            origins.push(item.predecessor_session.clone());
        }
        let item_id = item.value["id"].as_i64();
        let inherited_commander_ids = if item.source.starts_with("commander:")
            && item.device_id.is_some()
        {
            item_id.into_iter().collect()
        } else {
            Vec::new()
        };
        let inherited_terminal_ids = if item.source == "terminal" {
            item_id.into_iter().collect()
        } else {
            Vec::new()
        };
        candidates.push(MergedAskEntry {
            value: item.value,
            answered_reply_id: item.answered_reply_id,
            is_inherited_key: true,
            origin_sessions: origins,
            factory_session: item.factory_session,
            source: item.source,
            device_id: item.device_id,
            related_ids: Vec::new(),
            inherited_commander_ids,
            inherited_terminal_ids,
        });
    }
    let mut check_suppressed = |row: &Value| -> Option<(i64, String, String)> {
        if row["delivery"] == "settled" {
            return None;
        }
        let id = row["id"].as_i64()?;
        let text = collapse_ws(row["reply_text"].as_str().unwrap_or_else(|| {
            strip_cas_reply_prefix(row["prompt"].as_str().unwrap_or_default())
        }));
        let key = text.to_lowercase();
        if key.is_empty() || OPERATOR_ACKS.contains(&key.trim_end_matches(['.', '!', '?'])) {
            return None;
        }
        let at = row["created_at"].as_str().unwrap_or_default();
        let needs_tombstone =
            row["answered_at"].is_null() || row["pending_commander"].as_i64() == Some(1);
        if let Some(tomb) = inherited.previously_answered_ids.get(&id) {
            if needs_tombstone {
                retain_newer_tombstone(&mut suppressed_unread_tombstones, key, tomb);
            }
            return None;
        }
        if let Some((prev_at, prev_id, tomb)) = inherited.previously_answered_by_key.get(&key)
            && ask_chrono_cmp(at, id, prev_at, *prev_id) != std::cmp::Ordering::Greater
        {
            if needs_tombstone {
                retain_newer_tombstone(&mut suppressed_unread_tombstones, key, tomb);
            }
            return None;
        }
        Some((id, text, key))
    };
    // Verified pending Commander rows at or before same_session_cutoff can still
    // be retargeted into a later cross-session successor, so let them retain
    // existing answered tombstones without ever creating new candidates.
    for row in cutoff_pending_commander {
        let _ = check_suppressed(row);
    }
    for direction in directions.iter().rev() {
        let Some((id, text, key)) = check_suppressed(direction) else {
            continue;
        };
        let (status, next_step) = status_and_next_step(
            !direction["answered_at"].is_null(),
            direction["delivery"].as_str(),
            None,
        );
        let source = direction["source"].as_str().unwrap_or_default().to_owned();
        let device_id = if source.starts_with("commander:") {
            direction["device_id"].as_str().map(str::to_owned)
        } else {
            None
        };
        candidates.push(MergedAskEntry {
            value: serde_json::json!({
                "id": id,
                "key": key,
                "ask": excerpt_ask(&text),
                "at": direction["created_at"],
                "status": status,
                "answered_at": direction["answered_at"],
                "next_step": next_step,
            }),
            answered_reply_id: direction["answered_reply_id"].as_i64(),
            is_inherited_key: false,
            origin_sessions: current_session.clone().into_iter().map(Some).collect(),
            factory_session: current_session.clone(),
            source,
            device_id,
            related_ids: Vec::new(),
            inherited_commander_ids: Vec::new(),
            inherited_terminal_ids: Vec::new(),
        });
    }

    let mut by_key: std::collections::HashMap<String, MergedAskEntry> =
        std::collections::HashMap::new();
    let mut best_answer_by_key: std::collections::HashMap<String, (String, Option<i64>)> =
        std::collections::HashMap::new();
    for cand in candidates {
        let Some(id) = cand.value["id"].as_i64() else {
            continue;
        };
        if inherited.previously_answered_ids.contains_key(&id) {
            continue;
        }
        let key = ask_key_from_value(&cand.value);
        // Receipts written before this filter can still carry noise.
        if key.is_empty() || is_session_noise(&key) {
            continue;
        }
        let at = cand.value["at"].as_str().unwrap_or_default();
        if let Some((prev_at, prev_id, _)) = inherited.previously_answered_by_key.get(&key)
            && ask_chrono_cmp(at, id, prev_at, *prev_id) != std::cmp::Ordering::Greater
        {
            continue;
        }
        if let Some(ans_at) = cand.value["answered_at"].as_str() {
            let replace = best_answer_by_key.get(&key).is_none_or(|(old_at, old_rid)| {
                ask_chrono_cmp(
                    ans_at,
                    cand.answered_reply_id.unwrap_or_default(),
                    old_at,
                    old_rid.unwrap_or_default(),
                ) == std::cmp::Ordering::Greater
            });
            if replace {
                best_answer_by_key.insert(key.clone(), (ans_at.to_owned(), cand.answered_reply_id));
            }
        }
        match by_key.get_mut(&key) {
            Some(existing) => {
                let existing_id = existing.value["id"].as_i64().unwrap_or_default();
                let existing_at = existing.value["at"].as_str().unwrap_or_default();
                let was_inherited = existing.is_inherited_key || cand.is_inherited_key;
                let mut combined_origins = existing.origin_sessions.clone();
                for origin in &cand.origin_sessions {
                    if !combined_origins.contains(origin) {
                        combined_origins.push(origin.clone());
                    }
                }
                let mut combined_related = existing.related_ids.clone();
                for rid in &cand.related_ids {
                    if !combined_related.contains(rid) {
                        combined_related.push(*rid);
                    }
                }
                let mut combined_cmd_auth = existing.inherited_commander_ids.clone();
                for cid in &cand.inherited_commander_ids {
                    if !combined_cmd_auth.contains(cid) {
                        combined_cmd_auth.push(*cid);
                    }
                }
                let mut combined_term_auth = existing.inherited_terminal_ids.clone();
                for tid in &cand.inherited_terminal_ids {
                    if !combined_term_auth.contains(tid) {
                        combined_term_auth.push(*tid);
                    }
                }
                if existing_id == id {
                    let cand_rank =
                        ask_status_rank(cand.value["status"].as_str().unwrap_or_default());
                    let cur_rank =
                        ask_status_rank(existing.value["status"].as_str().unwrap_or_default());
                    if cand_rank > cur_rank {
                        let original_at = existing.value["at"].clone();
                        let prev_source = existing.source.clone();
                        let prev_session = existing.factory_session.clone();
                        let prev_device = existing.device_id.clone();
                        *existing = cand;
                        if !original_at.is_null() {
                            existing.value["at"] = original_at;
                        }
                        if existing.source.is_empty() {
                            existing.source = prev_source;
                        }
                        if existing.factory_session.is_none() {
                            existing.factory_session = prev_session;
                        }
                        if existing.device_id.is_none() {
                            existing.device_id = prev_device;
                        }
                    }
                } else if ask_chrono_cmp(at, id, existing_at, existing_id)
                    == std::cmp::Ordering::Greater
                {
                    if !existing.source.is_empty() && !combined_related.contains(&existing_id) {
                        combined_related.push(existing_id);
                    }
                    *existing = cand;
                } else if !cand.source.is_empty() && !combined_related.contains(&id) {
                    combined_related.push(id);
                }
                let winner_id = existing.value["id"].as_i64().unwrap_or_default();
                combined_related.retain(|&rid| rid != winner_id);
                existing.is_inherited_key = was_inherited;
                existing.origin_sessions = combined_origins;
                existing.related_ids = combined_related;
                existing.inherited_commander_ids = combined_cmd_auth;
                existing.inherited_terminal_ids = combined_term_auth;
            }
            None => {
                by_key.insert(key, cand);
            }
        }
    }
    for (key, entry) in &mut by_key {
        if entry.value["answered_at"].is_null()
            && let Some((ans_at, ans_rid)) = best_answer_by_key.get(key)
            && let Some(winner_id) = entry.value["id"].as_i64()
        {
            let winner_at = entry.value["at"].as_str().unwrap_or_default();
            if answer_covers_ask(ans_at, *ans_rid, winner_at, winner_id) {
                let (status, next_step) = status_and_next_step(true, None, None);
                entry.value["status"] = Value::String(status.into());
                entry.value["answered_at"] = Value::String(ans_at.clone());
                entry.value["next_step"] = Value::String(next_step.into());
                entry.answered_reply_id = *ans_rid;
            }
        }
    }
    // Retain key-level answered tombstones while a matching superseded unread
    // row still exists in `directions`, so later hops never resurrect it.
    for (key, tomb) in suppressed_unread_tombstones {
        by_key.entry(key).or_insert_with(|| MergedAskEntry {
            value: tomb,
            answered_reply_id: None,
            is_inherited_key: false,
            origin_sessions: Vec::new(),
            factory_session: None,
            source: String::new(),
            device_id: None,
            related_ids: Vec::new(),
            inherited_commander_ids: Vec::new(),
            inherited_terminal_ids: Vec::new(),
        });
    }
    let mut asks: Vec<MergedAskEntry> = by_key.into_values().collect();
    asks.sort_by(|a, b| {
        ask_chrono_cmp(
            a.value["at"].as_str().unwrap_or_default(),
            a.value["id"].as_i64().unwrap_or_default(),
            b.value["at"].as_str().unwrap_or_default(),
            b.value["id"].as_i64().unwrap_or_default(),
        )
    });
    asks
}

pub(super) fn end_reason(conn: &Connection, id: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT reason FROM agent_session_ends WHERE agent_id=? ORDER BY ended_at DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "unknown".into()))
}

fn decode(payload: String, reason: String) -> Result<SessionEnd> {
    let mut handoff: SessionEnd =
        serde_json::from_str(&payload).map_err(|e| StoreError::Other(e.to_string()))?;
    handoff.reason = reason;
    Ok(handoff)
}

/// A heartbeat may advance between inspection and commit. A change of
/// incarnation, transcript, process or lane invalidates the ownership proof.
pub fn same_registration(a: &Agent, b: &Agent) -> bool {
    a.id == b.id && a.registered_at == b.registered_at && a.role == b.role
        && a.name == b.name && a.machine_id == b.machine_id && a.factory_session == b.factory_session
        && a.cc_session_id == b.cc_session_id && a.pid == b.pid && a.ppid == b.ppid
        && a.pid_starttime == b.pid_starttime
        && a.metadata.get("ppid_starttime") == b.metadata.get("ppid_starttime")
}

// SessionEnd belongs to the harness, which can outlive several MCP children.
// A direct SessionStart stores that same process in pid instead of ppid.
fn harness(agent: &Agent) -> (Option<u32>, Option<u64>) {
    match agent.ppid {
        Some(parent) => (Some(parent), agent.metadata.get("ppid_starttime").and_then(|v| v.parse().ok())),
        None => (agent.pid, agent.pid_starttime),
    }
}

fn same_harness(a: (Option<u32>, Option<u64>), b: (Option<u32>, Option<u64>)) -> bool {
    a.0 == b.0 && a.1.zip(b.1).is_none_or(|(x, y)| x == y)
}

fn receipt_harness(end: &SessionEnd) -> (Option<u32>, Option<u64>) {
    match end.ppid {
        Some(parent) => (Some(parent), end.parent_starttime),
        None => (end.pid, end.pid_starttime),
    }
}

fn matches_receipt(agent: &Agent, end: &SessionEnd) -> bool {
    agent.id == end.agent_id && agent.factory_session == end.factory_session
        && same_harness(harness(agent), receipt_harness(end))
}

/// Whether `owns` accepts `latest` or an end that automatic transport
/// recoveries carried forward to it. An explicit SessionStart drops the
/// marker, so its epoch begins a new lineage. Another transcript, factory or
/// harness ends the walk.
fn owned_in_lineage(
    conn: &Connection,
    latest: &SessionEnd,
    session: &str,
    follow: bool,
    owns: &dyn Fn(&SessionEnd) -> bool,
) -> Result<bool> {
    if owns(latest) {
        return Ok(true);
    }
    let mut seen = vec![latest.id.clone()];
    let mut link = latest.recovered_session_end.clone().filter(|_| follow);
    while let Some(id) = link.take().filter(|id| !seen.contains(id)) {
        let earlier = conn
            .query_row(
                "SELECT payload,reason FROM agent_session_ends
                 WHERE id=? AND agent_id=? AND role='supervisor'",
                params![id, latest.agent_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((payload, reason)) = earlier else {
            break;
        };
        let end = decode(payload, reason)?;
        if end.cc_session_id.as_deref().unwrap_or(&end.agent_id) != session
            || end.factory_session != latest.factory_session
            || !same_harness(receipt_harness(&end), receipt_harness(latest))
        {
            break;
        }
        if owns(&end) {
            return Ok(true);
        }
        seen.push(id);
        link = end.recovered_session_end;
    }
    Ok(false)
}

/// Run under the registration write lock, before the upsert can retire
/// another supervisor, move workers or publish a registration event.
pub(super) fn check_mcp_registration(
    conn: &Connection,
    agent: &Agent,
    prior: Option<&Agent>,
    retired: Option<&SessionEnd>,
    reconcile: bool,
) -> Result<()> {
    let changed = || StoreError::Other(format!("Registration changed for {}", agent.id));
    let current = SqliteAgentStore::get_with_conn(conn, &agent.id)?;
    match (prior, current.as_ref()) {
        (Some(old), Some(row)) if same_registration(old, row) && old.status == row.status => {
            if row.role == AgentRole::Supervisor && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_session_ends WHERE agent_id=? AND registered_at=?)",
                params![row.id, row.registered_at.to_rfc3339()], |r| r.get::<_, bool>(0),
            )? {
                return Err(changed());
            }
        }
        (None, None) => {
            // Promotion changes reason in place. The receipt id alone cannot
            // distinguish a transport loss from a subsequent harness exit.
            let latest = conn.query_row(
                "SELECT id,registered_at,reason FROM agent_session_ends
                 WHERE agent_id=? AND role='supervisor' ORDER BY ended_at DESC LIMIT 1",
                [&agent.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            ).optional()?;
            if latest.as_ref().map(|(id, epoch, reason)| (id, epoch, reason))
                != retired.map(|end| (&end.id, &end.registered_at, &end.reason))
            {
                return Err(changed());
            }
        }
        _ => return Err(changed()),
    }

    if !reconcile {
        return Ok(());
    }
    // Cached reconnects can supply a generic name. Check the original lane
    // as well as the one reconciliation would otherwise take over.
    if agent.role == AgentRole::Supervisor || retired.is_some()
        || prior.is_some_and(|row| row.role == AgentRole::Supervisor)
    {
        let lane = prior.map(|row| &row.name).or_else(|| retired.map(|end| &end.name));
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents a
             WHERE a.id<>?1 AND a.role='supervisor' AND a.status IN ('active','idle')
               AND ((a.name IN (?2,?3) AND a.machine_id IS ?4)
                 OR (a.name=?3 AND a.machine_id=?6)
                 OR EXISTS(SELECT 1 FROM agent_session_ends e WHERE e.id=?5 AND
                    ((e.claimed_by=a.id AND e.claimed_epoch=a.registered_at)
                      OR (a.name=?3 AND a.machine_id IS e.machine_id)))))",
            params![agent.id, agent.name, lane, agent.machine_id, retired.map(|end| &end.id),
                prior.and_then(|row| row.machine_id.as_deref())],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(changed());
        }
    }
    Ok(())
}

impl SqliteAgentStore {
    /// Record observed cause before any destructive retirement. Unknown stays
    /// unknown: heartbeat/PID absence alone cannot prove a crash or operator exit.
    pub fn record_session_end(&self, id: &str, reason: Option<&str>) -> Result<()> {
        self.capture_registration(id, reason, None).map(drop)
    }

    /// An orphan notice must not record a second end against a successor
    /// that reused the ID after the terminal hook captured its predecessor.
    pub fn record_registration_end(&self, agent: &Agent) -> Result<bool> {
        self.capture_registration(&agent.id, None, Some(agent))
    }

    fn capture_registration(&self, id: &str, reason: Option<&str>, expected: Option<&Agent>) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            if let Some(agent) = expected
                && !Self::get_with_conn(&tx, id)?.is_some_and(|row| same_registration(agent, &row))
            {
                return Ok(false);
            }
            capture(&tx, id, reason)?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Return the exact registration the hook may continue cleaning up.
    /// The front may have unregistered it before or after the hook's lookup.
    pub fn record_harness_end(
        &self,
        session: &str,
        observed: Option<&Agent>,
        reason: &str,
        owns_retired: impl Fn(&SessionEnd) -> bool,
    ) -> Result<Option<Agent>> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            if let Some(agent) = observed
                && let Some(current) = Self::get_with_conn(&tx, &agent.id)?
                && current.role == AgentRole::Supervisor
                && agent.cc_session_id.as_deref().unwrap_or(&agent.id) == session
                && current.registered_at == agent.registered_at
                && current.factory_session == agent.factory_session
                && current.cc_session_id.as_deref().unwrap_or(&current.id) == session
                && same_harness(harness(agent), harness(&current))
            {
                capture(&tx, &current.id, Some(reason))?;
                tx.commit()?;
                return Ok(Some(current));
            }

            let owns = |end: &SessionEnd| observed.map_or_else(
                || owns_retired(end),
                |agent| agent.registered_at.to_rfc3339() == end.registered_at
                    && matches_receipt(agent, end),
            );
            // A transport reconnect can replace the row between hook lookup
            // and capture, more than once. Follow the receipts back to the
            // observed epoch, or prove harness ownership of the latest one
            // if lookup found no row. An explicit SessionStart removes the
            // marker even for the same transcript. The recovered row can be
            // shut down or stale by now; the end is still its epoch's.
            let follow = observed.is_some();
            if terminal(reason) {
                let recovered = tx.query_row(
                    "SELECT a.id,e.payload,e.reason FROM agents a JOIN agent_session_ends e
                     ON e.id=json_extract(a.metadata,'$.recovered_session_end') AND e.agent_id=a.id
                     WHERE a.role='supervisor'
                       AND COALESCE(a.cc_session_id,a.id)=?1
                       AND COALESCE(json_extract(e.payload,'$.cc_session_id'),e.agent_id)=?1
                       AND (?2 IS NULL OR a.id=?2)",
                    params![session, observed.map(|a| &a.id)],
                    |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
                ).optional()?;
                if let Some((id, payload, previous)) = recovered
                    && let Some(current) = Self::get_with_conn(&tx, &id)?
                    && {
                        let end = decode(payload, previous)?;
                        matches_receipt(&current, &end)
                            && owned_in_lineage(&tx, &end, session, follow, &owns)?
                    }
                {
                    capture(&tx, &id, Some(reason))?;
                    tx.commit()?;
                    return Ok(Some(current));
                }
            }

            let retired = tx.query_row(
                "SELECT payload,reason FROM agent_session_ends e WHERE role='supervisor'
                 AND (agent_id=?1 OR json_extract(payload,'$.cc_session_id')=?1)
                 AND NOT EXISTS (SELECT 1 FROM agents a WHERE (a.id=e.agent_id OR a.cc_session_id=?1)
                    AND a.status IN ('active','idle'))
                 ORDER BY ended_at DESC LIMIT 1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if let Some((payload, previous)) = retired {
                let end = decode(payload, previous)?;
                if end.cc_session_id.as_deref().unwrap_or(&end.agent_id) == session
                    && (SessionEnd::is_transport_reason(&end.reason) || end.direct_unregister)
                    && owned_in_lineage(&tx, &end, session, follow, &owns)?
                {
                    promote_end(&tx, &end.agent_id, &end.registered_at, &end.reason, reason)?;
                }
            }
            tx.commit()?;
            Ok(None)
        })
    }

    /// A live supervisor's lane facts in the session-end receipt shape, with
    /// nothing recorded: its identity, leases and workers stay as they are.
    pub fn supervisor_lane_snapshot(&self, id: &str, reason: &str) -> Result<Option<SessionEnd>> {
        let conn = self.lock_conn()?;
        Ok(snapshot(&conn, id, reason)?
            .filter(|(_, role, _)| role == "supervisor")
            .map(|(handoff, _, _)| handoff))
    }

    /// One winner per predecessor, even with concurrent successor startups.
    /// Failed outbox publication remains retryable by that winner.
    pub fn claim_supervisor_handoffs(&self, successor: &Agent) -> Result<Vec<SessionEnd>> {
        if successor.role != AgentRole::Supervisor
            || !successor.is_alive()
            || successor.machine_id.is_none()
        {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let tx = crate::shared_db::ImmediateTx::new(&conn)?;
        let epoch = successor.registered_at.to_rfc3339();
        let mut stmt = tx.prepare(
            "SELECT e.id,e.payload,e.reason FROM agent_session_ends e
             WHERE e.role='supervisor' AND e.machine_id=?1 AND e.registered_at<?2
               AND e.queued_at IS NULL
               AND EXISTS (SELECT 1 FROM agents s WHERE s.id=?3 AND s.registered_at=?2 AND s.machine_id=?1 AND s.role='supervisor' AND s.status IN ('active','idle'))
               AND (e.claimed_by IS NULL OR (e.claimed_by=?3 AND e.claimed_epoch=?2)
                    OR NOT EXISTS (SELECT 1 FROM agents c WHERE c.id=e.claimed_by AND c.registered_at=e.claimed_epoch AND c.status IN ('active','idle')))
               AND NOT EXISTS (SELECT 1 FROM agents a WHERE a.id=e.agent_id AND a.registered_at=e.registered_at AND a.status IN ('active','idle'))
             ORDER BY e.ended_at")?;
        let candidates = stmt
            .query_map(params![successor.machine_id, epoch, successor.id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let mut result = Vec::new();
        for (id, payload, reason) in candidates {
            tx.execute(
                "UPDATE agent_session_ends SET claimed_by=?,claimed_epoch=? WHERE id=?",
                params![successor.id, epoch, id],
            )?;
            let end = decode(payload, reason)?;
            // A watchdog restart can inherit the same inbox. Reserve previously
            // delivered commands for reconciliation without claiming a body read
            // or an acknowledgement. The original receipt and its source survive.
            if end.factory_session == successor.factory_session
                && (!end.directions.is_empty() || !end.operator_asks.is_empty())
            {
                tx.execute(
                    "INSERT INTO prompt_queue_recipient_seen (prompt_id,recipient,seen_at,source,poll_settled)
                     SELECT DISTINCT q.id,q.target,COALESCE(q.transport_delivered_at,q.processed_at), 'transport_delivered', ?1
                     FROM (
                         SELECT json_extract(d.value,'$.id') AS id, json_extract(d.value,'$.delivery') AS state
                         FROM agent_session_ends e1, json_each(e1.payload,'$.directions') d
                         WHERE e1.id=?2
                         UNION
                         SELECT json_extract(a.value,'$.id') AS id, json_extract(a.value,'$.status') AS state
                         FROM agent_session_ends e2, json_each(e2.payload,'$.operator_asks') a
                         WHERE e2.id=?2
                     ) item
                     JOIN prompt_queue q ON q.id=item.id
                     WHERE item.state IN ('uncertain','surfaced','answered')
                       AND q.factory_session IS ?3 AND q.target IN (?4,?5,'supervisor')
                       AND q.origin_kind='paired_device' AND q.operator_verified=1 AND q.source LIKE 'commander:%'
                       AND (q.transport_delivered_at IS NOT NULL OR q.processed_at IS NOT NULL)
                     ON CONFLICT(prompt_id,recipient) DO UPDATE SET poll_settled=excluded.poll_settled",
                    params![crate::prompt_queue_store::HANDOFF_REFERENCE, id,
                        successor.factory_session, successor.name, successor.id],
                )?;
            }
            result.push(end);
        }
        tx.commit()?;
        Ok(result)
    }

    /// Every predecessor handoff this exact successor incarnation claimed,
    /// published or not. Reading it never changes a claim.
    pub fn supervisor_handoffs_claimed_by(&self, successor: &Agent) -> Result<Vec<SessionEnd>> {
        let conn = self.lock_conn()?;
        if !table_exists(&conn, "agent_session_ends")? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare("SELECT payload,reason FROM agent_session_ends WHERE role='supervisor' AND claimed_by=? AND claimed_epoch=? ORDER BY ended_at, id")?;
        let rows = stmt
            .query_map(
                params![successor.id, successor.registered_at.to_rfc3339()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(payload, reason)| decode(payload, reason))
            .collect()
    }

    /// Verified operator asks inherited from handoffs claimed by this exact
    /// successor incarnation, unified with eligible current-session repeats and
    /// deduplicated to newest `(original_time, id)` per key (cas-8069).
    pub fn inherited_asks_for_supervisor(
        &self,
        successor: &Agent,
    ) -> Result<Vec<InheritedOpenAsk>> {
        self.inherited_asks_for_supervisor_impl(successor, None)
    }

    /// Same as [`Self::inherited_asks_for_supervisor`], bounded to current-session
    /// repeats created at or before `as_of` so a mirrored reply never closes a
    /// repeat that arrived later (cas-8069).
    pub fn inherited_asks_for_supervisor_at(
        &self,
        successor: &Agent,
        as_of: chrono::DateTime<Utc>,
    ) -> Result<Vec<InheritedOpenAsk>> {
        self.inherited_asks_for_supervisor_impl(successor, Some(as_of))
    }

    fn inherited_asks_for_supervisor_impl(
        &self,
        successor: &Agent,
        as_of: Option<chrono::DateTime<Utc>>,
    ) -> Result<Vec<InheritedOpenAsk>> {
        let conn = self.lock_conn()?;
        let registered_at = successor.registered_at.to_rfc3339();
        let ctx = load_inherited_ask_context(
            &conn,
            &successor.id,
            &registered_at,
            &successor.factory_session,
        )?;
        if !ctx.has_claimed_predecessor {
            return Ok(Vec::new());
        }
        let registered_floor = ctx
            .same_session_cutoff
            .is_some()
            .then_some(registered_at.as_str());
        let (_directions, merged) = resolve_supervisor_asks(
            &conn,
            &successor.name,
            &successor.id,
            &successor.factory_session,
            registered_floor,
            as_of,
            &ctx,
        )?;
        Ok(merged
            .into_iter()
            .filter_map(|entry| {
                if !entry.is_inherited_key || entry.source.is_empty() {
                    return None;
                }
                let id = entry.value["id"].as_i64()?;
                let key = ask_key_from_value(&entry.value);
                if key.is_empty() {
                    return None;
                }
                Some(InheritedOpenAsk {
                    id,
                    key,
                    factory_session: entry.factory_session,
                    source: entry.source,
                    device_id: entry.device_id,
                    answered: !entry.value["answered_at"].is_null(),
                    related_ids: entry.related_ids,
                    inherited_commander_ids: entry.inherited_commander_ids,
                    inherited_terminal_ids: entry.inherited_terminal_ids,
                })
            })
            .collect())
    }

    pub fn ended_supervisor_session(
        &self,
        identity: &str,
        machine_id: Option<&str>,
    ) -> Result<Option<SessionEnd>> {
        let conn = self.lock_conn()?;
        if !table_exists(&conn, "agent_session_ends")? {
            return Ok(None);
        }
        conn.query_row(
            "SELECT payload,reason FROM agent_session_ends e
             WHERE e.role='supervisor' AND e.machine_id IS ?2
               AND (e.agent_id=?1 OR json_extract(e.payload,'$.name')=?1 OR json_extract(e.payload,'$.factory_session')=?1)
               AND NOT EXISTS (SELECT 1 FROM agents a WHERE a.role='supervisor'
                               AND (a.id=?1 OR a.name=?1 OR a.factory_session=?1))
             ORDER BY e.ended_at DESC LIMIT 1",
            params![identity, machine_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .map(|(payload, reason)| decode(payload, reason))
        .transpose()
    }

    pub fn mark_supervisor_handoff_queued(&self, id: &str, successor: &Agent) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("UPDATE agent_session_ends SET queued_at=? WHERE id=? AND claimed_by=? AND claimed_epoch=?", params![Utc::now().to_rfc3339(),id,successor.id,successor.registered_at.to_rfc3339()])?;
        Ok(())
    }

    /// Retained worker identity is authority even after optional activity-event
    /// retention. Keep exact process fingerprints so retirement cannot hide a
    /// still-running harness from a recovery request.
    pub fn retired_workers_named(&self, identity: &str) -> Result<Vec<SessionEnd>> {
        let conn = self.lock_conn()?;
        let mut statement = conn.prepare("SELECT payload,reason FROM agent_session_ends WHERE role='worker' AND (agent_id=?1 OR json_extract(payload,'$.name')=?1) ORDER BY ended_at DESC")?;
        let records = statement
            .query_map([identity], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        records
            .into_iter()
            .map(|(payload, reason)| decode(payload, reason))
            .collect()
    }

    /// Match the queued supervisor and its retirement receipt in one SQLite snapshot.
    pub fn current_supervisor_registration(&self, agent: &Agent) -> Result<bool> {
        let conn = self.lock_conn()?;
        Self::supervisor_matches(&conn, agent)
    }

    pub(super) fn supervisor_matches(conn: &Connection, agent: &Agent) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents a
             WHERE a.id=? AND a.role='supervisor' AND a.status IN ('active','idle')
               AND a.registered_at=? AND a.cc_session_id IS ? AND a.factory_session IS ?
               AND a.machine_id IS ? AND a.pid IS ? AND a.pid_starttime IS ?
               AND a.ppid IS ? AND json_extract(a.metadata,'$.ppid_starttime') IS ?
               AND a.name=?
               AND NOT EXISTS (SELECT 1 FROM agent_session_ends e
                               WHERE e.agent_id=a.id AND e.registered_at=a.registered_at))",
            params![
                agent.id, agent.registered_at.to_rfc3339(), agent.cc_session_id,
                agent.factory_session, agent.machine_id, agent.pid,
                agent.pid_starttime.map(|v| v as i64), agent.ppid,
                agent.metadata.get("ppid_starttime"), agent.name,
            ],
            |row| row.get(0),
        )?)
    }

    /// Exact ID only. A successor can reuse a supervisor name or factory slot.
    pub fn last_supervisor_end(&self, id: &str) -> Result<Option<(Option<String>, SessionEnd)>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT machine_id,payload,reason FROM agent_session_ends WHERE agent_id=? AND role='supervisor'
             ORDER BY ended_at DESC LIMIT 1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .map(|(machine, payload, reason)| Ok((machine, decode(payload, reason)?)))
        .transpose()
    }

    /// The harness session a retired agent row was last bound to. An MCP
    /// reconnect deletes the row at the old process's end, so the new process
    /// would otherwise fall back to the launch session and lose a `/clear`
    /// rebind (GH #1829).
    pub fn retired_cc_session_id(&self, agent_id: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        Ok(conn
            .query_row(
                "SELECT json_extract(metadata, '$.retired_agent.cc_session_id') FROM events
                 WHERE event_type = 'agent_shutdown' AND entity_id = ?
                 ORDER BY id DESC LIMIT 1",
                [agent_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Whether the agent row's current incarnation already recorded a session
    /// end (a retirement whose row deletion failed or has not happened yet).
    /// A `/clear` keeps the row without recording one (cas-ec5f).
    pub fn session_end_recorded(&self, agent_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        if !table_exists(&conn, "agent_session_ends")? {
            return Ok(false);
        }
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_session_ends e JOIN agents a
               ON a.id=e.agent_id AND a.registered_at=e.registered_at WHERE a.id=?)",
            [agent_id],
            |row| row.get(0),
        )?)
    }

    /// Delete up to `batch` aged session ends that nothing reads any more, in
    /// one IMMEDIATE transaction (cas-3ade). Kept at any age: an unpublished
    /// supervisor handoff, an end claimed by a live successor, an end whose
    /// agent row still exists, the newest supervisor end on its machine (the
    /// succession head) and the newest end per other role and name (the
    /// retired-worker recovery check).
    pub fn prune_superseded_session_ends_batch(
        &self,
        older_than_secs: i64,
        batch: usize,
    ) -> Result<usize> {
        if older_than_secs <= 0 {
            return Err(StoreError::Other(
                "prune_superseded_session_ends_batch requires a positive window".into(),
            ));
        }
        let batch = batch.clamp(1, crate::retention::RETENTION_MAX_BATCH);
        let cutoff = (Utc::now() - chrono::Duration::seconds(older_than_secs)).to_rfc3339();
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            if !table_exists(tx, "agent_session_ends")? {
                return Ok(0);
            }
            Ok(tx.execute(
                "DELETE FROM agent_session_ends WHERE id IN (
                   SELECT e.id FROM agent_session_ends e
                   WHERE e.ended_at < ?1
                     AND NOT (e.role = 'supervisor' AND e.queued_at IS NULL)
                     AND NOT EXISTS (SELECT 1 FROM agents c WHERE c.id = e.claimed_by
                         AND c.registered_at = e.claimed_epoch AND c.status IN ('active','idle'))
                     AND NOT EXISTS (SELECT 1 FROM agents a WHERE a.id = e.agent_id)
                     AND EXISTS (SELECT 1 FROM agent_session_ends n
                         WHERE n.role = e.role AND n.ended_at > e.ended_at
                           AND CASE WHEN e.role = 'supervisor' THEN n.machine_id IS e.machine_id
                               ELSE json_extract(n.payload, '$.name') IS json_extract(e.payload, '$.name') END)
                   LIMIT ?2)",
                params![cutoff, batch as i64],
            )?)
        })
    }

    pub fn recent_session_ends(&self, machine: &str, limit: usize) -> Result<Vec<SessionEnd>> {
        let conn = self.lock_conn()?;
        if !table_exists(&conn, "agent_session_ends")? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare("SELECT e.payload,e.reason FROM agent_session_ends e WHERE e.role='supervisor' AND e.machine_id=? ORDER BY e.ended_at DESC LIMIT ?")?;
        let rows = stmt
            .query_map(params![machine, limit as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(payload, reason)| decode(payload, reason))
            .collect()
    }
}

#[test]
fn continuity_blocker_keeps_replied_direction_active_until_idle() {
    use serde_json::json;
    let mut snapshot: SessionEnd = serde_json::from_value(json!({
        "id": "h", "agent_id": "sup", "name": "owl", "reason": "automatic context clear",
        "registered_at": "2026-12-15T00:00:00Z", "tasks": [], "workers": [],
        "pending": [{"id": 15, "source": "fox", "kind": "peer_message:blocker", "task_id": "cas-1234", "prompt": "Build failed"}],
        "operator_asks": [{"id": 7, "ask": "Ship the build for cas-1234", "status": "answered",
                           "answered_at": "2026-12-15T00:02:00Z"}]
    })).unwrap();
    let mut inherited = InheritedAskContext::default();
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Resolve blocker #15 from fox: Build failed");
    assert_eq!(snapshot.operator_asks[0]["status"], "in_progress");

    snapshot.tasks.push(json!({"id": "cas-1234", "status": "in_progress", "assignee": "fox"}));
    snapshot.pending = vec![json!({"id": 16, "source": "worker-id", "kind": null,
        "prompt": "Need approval\n\n[CAS current assignment: cas-1234 is InProgress for fox; the worker is not unassigned.]\n\n<cas-blocker worker=\"fox\">BLOCKED — fox is waiting on the supervisor.</cas-blocker>"})];
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Resolve blocker #16 from fox: Need approval");
    let mut other = snapshot.pending[0].clone();
    other["prompt"] = other["prompt"].as_str().unwrap()
        .replace("<cas-blocker ", "<cas-blocker task_id=\"cas-12345\" ").into();
    assert!(blocker_step(&other, "cas-1234").is_none());

    let peer = |task: &str| json!({"id": 17, "source": "peer:otter@box", "kind": null,
        "prompt": format!("<cas-peer-message v=\"1\" id=\"pm-17\" from=\"otter\" from_agent=\"sup\" machine=\"box\" repo=\"repo\" kind=\"blocker\"/>\n\
            Peer supervisor otter@box on repo, via Cassy Cloud.\nReply with coordination action=message target=otter@box\n\nRetry {task}")});
    snapshot.pending = vec![peer("cas-1234")];
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Resolve blocker #17 from otter: Retry cas-1234");

    record_predecessor_asks(&mut inherited, std::mem::take(&mut snapshot.operator_asks), &None);
    snapshot.operator_asks.push(json!({"id": 8, "ask": "What time is it?", "status": "answered",
                                       "answered_at": "2026-12-15T00:03:00Z"}));
    snapshot.tasks[0]["status"] = "awaiting_merge".into();
    snapshot.pending = vec![peer("cas-12345"), peer("cas-1234")];
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Resolve blocker #17 from otter: Retry cas-1234");
    snapshot.pending.pop();
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[1]["status"], "answered");
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Review fox's parked delivery for cas-1234 before merging");

    snapshot.operator_asks[0]["ask"] = "Ship the build".into();
    assert_eq!(snapshot.operator_asks[0]["task_id"], "cas-1234");
    record_predecessor_asks(&mut inherited, snapshot.operator_asks.drain(..1).collect(), &None);
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["ask"], "Ship the build");
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Review fox's parked delivery for cas-1234 before merging");
    assert_eq!(snapshot.operator_asks[1]["status"], "answered");
    snapshot.tasks[0]["id"] = "cas-12345".into();
    preserve_active_objective(&mut snapshot, &inherited);
    assert!(snapshot.operator_asks.iter().all(|ask| ask["status"] == "answered"));

    // A fresh direction can name its work by title, with a later unrelated
    // reply already present before the first handoff.
    snapshot.tasks[0]["title"] = "Fix release blocker".into();
    snapshot.pending.clear();
    snapshot.operator_asks[0] = json!({"id": 7, "ask": "Fix the release blocker", "status": "answered",
                                      "answered_at": "2026-12-15T00:02:00Z"});
    preserve_active_objective(&mut snapshot, &InheritedAskContext::default());
    assert_eq!(snapshot.operator_asks[0]["task_id"], "cas-12345");
    assert_eq!(snapshot.operator_asks[0]["status"], "in_progress");
    assert_eq!(snapshot.operator_asks[1]["status"], "answered");
    record_predecessor_asks(&mut inherited, snapshot.operator_asks.drain(..1).collect(), &None);
    snapshot.tasks[0]["title"] = "Renamed after handoff".into();
    snapshot.tasks[0]["assignee"] = "owl".into();
    preserve_active_objective(&mut snapshot, &inherited);
    assert_eq!(snapshot.operator_asks[0]["id"], 7);
    assert_eq!(snapshot.operator_asks[0]["next_step"], "Review owl's parked delivery for cas-12345 before merging");
    assert_eq!(snapshot.operator_asks[1]["status"], "answered");
    snapshot.tasks.clear();
    preserve_active_objective(&mut snapshot, &InheritedAskContext::default());
    assert!(snapshot.operator_asks.iter().all(|ask| ask["status"] == "answered"));
}
