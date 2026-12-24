use crate::Result;
use crate::agent_store::{AGENT_SCHEMA, SqliteAgentStore};
use crate::error::StoreError;
use crate::event_store::record_event_with_conn;
use crate::shared_db::ImmediateTx;
use cas_types::{
    Agent, AgentRole, AgentStatus, Event, EventEntityType, EventType,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

const FACTORY_SESSION_REHOMED_FROM_KEY: &str = "factory_session_rehomed_from";
const FACTORY_SESSION_REHOMED_AT_KEY: &str = "factory_session_rehomed_at";

/// Move the live fleet owned by a restarted logical supervisor to its new
/// factory session and retire the supervisor identities it replaces.
///
/// Factory session ids identify one supervisor *process lifetime*, not the
/// durable supervisor.  A restart therefore changes `factory_session` while
/// preserving `(project database, machine, supervisor name, role)`.  Leaving the old
/// rows active makes session-scoped status, activity, and prompt delivery lose
/// workers that never stopped running; later maintenance also mistakes the old
/// supervisor rows for dead workers.  Reconcile while registration still owns
/// the write transaction so readers can observe only the pre- or post-restart
/// registry, never a split fleet.
fn reconcile_restarted_factory_supervisor(
    conn: &Connection,
    agent: &Agent,
    factory_session: Option<&str>,
) -> Result<()> {
    if !matches!(agent.role, cas_types::AgentRole::Supervisor)
        || factory_session.is_none_or(str::is_empty)
    {
        return Ok(());
    }
    let factory_session = factory_session.expect("checked above");
    let role = agent.role.to_string();

    let mut prior_stmt = conn.prepare_cached(
        "SELECT DISTINCT factory_session
         FROM agents
         WHERE id <> ?1
           AND name = ?2
           AND role = ?3
           AND machine_id IS ?4
           AND status IN ('active', 'idle')
           AND factory_session IS NOT NULL",
    )?;
    let prior_sessions = prior_stmt
        .query_map(params![agent.id, agent.name, role, agent.machine_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(prior_stmt);

    let mut prior = conn.prepare(
        "SELECT id FROM agents
         WHERE id <> ?1 AND name = ?2 AND role = ?3 AND machine_id IS ?4
           AND ((status IN ('active', 'idle') AND factory_session IS NOT NULL)
                OR (status = 'stale' AND factory_session = ?5))",
    )?;
    let prior_ids = prior
        .query_map(
            params![agent.id, agent.name, role, agent.machine_id, factory_session],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(prior);

    if prior_sessions.is_empty() && prior_ids.is_empty() {
        return Ok(());
    }

    for id in prior_ids {
        super::continuity::capture(conn, &id, Some("supervisor_restart"))?;
    }

    let rehomed_at = Utc::now().to_rfc3339();
    for prior_session in prior_sessions
        .iter()
        .filter(|session| session.as_str() != factory_session)
    {
        let mut worker_stmt = conn.prepare_cached(
            "SELECT id, metadata
             FROM agents
             WHERE role = 'worker'
               AND status IN ('active', 'idle')
               AND factory_session = ?1",
        )?;
        let workers = worker_stmt
            .query_map(params![prior_session], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(worker_stmt);

        for (worker_id, metadata_json) in workers {
            let mut metadata =
                serde_json::from_str::<std::collections::HashMap<String, String>>(&metadata_json)
                    .unwrap_or_default();
            metadata.insert(
                FACTORY_SESSION_REHOMED_FROM_KEY.to_string(),
                prior_session.clone(),
            );
            metadata.insert(
                FACTORY_SESSION_REHOMED_AT_KEY.to_string(),
                rehomed_at.clone(),
            );
            let metadata_json = serde_json::to_string(&metadata).unwrap_or(metadata_json);
            conn.execute(
                "UPDATE agents
                 SET factory_session = ?1, metadata = ?2
                 WHERE id = ?3",
                params![factory_session, metadata_json, worker_id],
            )?;
        }
    }

    // `shutdown` is intentionally terminal for heartbeat and stale scans.  It
    // retains the forensic row without allowing maintenance to emit a
    // worker_died relay about the supervisor itself.
    conn.execute(
        "UPDATE agents
         SET status = 'shutdown'
         WHERE id <> ?1
           AND name = ?2
           AND role = ?3
           AND machine_id IS ?4
           AND ((status IN ('active', 'idle') AND factory_session IS NOT NULL)
                OR (status = 'stale' AND factory_session = ?5))",
        params![agent.id, agent.name, role, agent.machine_id, factory_session],
    )?;

    Ok(())
}

/// cas-ea31 (N1): factory names own `factory/<name>` and
/// `factory/<name>-<task-ref>`. A worker name that extends another worker's
/// name with `-` and any suffix (`ab-owner` beside `ab`) would let both own
/// `factory/ab-owner-cas-12`, so registration keeps worker namespaces
/// exclusive. Without the `-` boundary (`eager-panda-27` beside
/// `eager-panda-2`) the names cannot share a branch and are allowed.
/// Only workers commit on `factory/` branches, so supervisors and primaries
/// (`kevin-supervisor` beside worker `kevin`) cannot collide and are not checked.
/// The N1 rule itself: `longer` is `shorter` plus `-` plus a non-empty rest.
/// Spawn naming and `cas doctor` apply the same predicate (cas-dc08).
pub fn factory_name_extends(longer: &str, shorter: &str) -> bool {
    !shorter.is_empty()
        && longer
            .strip_prefix(shorter)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| !rest.is_empty())
}

fn ensure_factory_namespace_free(conn: &Connection, id: &str, name: &str, role: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || role != "worker" {
        return Ok(());
    }
    let extends = factory_name_extends;
    let mut statement = conn.prepare(
        "SELECT name FROM agents WHERE id != ?1 AND role = 'worker'",
    )?;
    for other in statement.query_map(params![id], |row| row.get::<_, String>(0))? {
        let other = other?;
        let other = other.trim();
        if !other.is_empty() && other != name && (extends(name, other) || extends(other, name)) {
            return Err(StoreError::Other(format!(
                "WORKER_NAME_OVERLAPS: '{name}' would share the branch namespace factory/{}-… \
                 with registered agent '{other}'. Choose a name that does not extend another \
                 worker name with a hyphen.",
                if name.len() < other.len() { name } else { other },
            )));
        }
    }
    Ok(())
}

pub(crate) fn register_agent_with_conn(conn: &Connection, agent: &Agent) -> Result<()> {
    upsert_agent(conn, agent, agent.is_alive())
}

/// Whether the row's current incarnation already recorded a session end.
fn ended_at_epoch(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_session_ends e JOIN agents a
           ON a.id=e.agent_id AND a.registered_at=e.registered_at WHERE a.id=?)",
        [id],
        |row| row.get(0),
    )?)
}

/// Register an ID that has no row, inside the caller's write transaction.
/// False when a row exists, which is left as it is, or when the ID is a
/// supervisor's that recorded a session end: that one returns only through
/// its own next start.
fn insert_absent(conn: &Connection, agent: &Agent) -> Result<bool> {
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1) OR EXISTS(SELECT 1
           FROM agent_session_ends WHERE agent_id=?1 AND role='supervisor')",
        [&agent.id],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    register_agent_with_conn(conn, agent)?;
    Ok(true)
}

fn upsert_agent(conn: &Connection, agent: &Agent, reconcile: bool) -> Result<()> {
    let effective_role: String = conn
        .query_row("SELECT role FROM agents WHERE id = ?1", params![agent.id], |row| row.get(0))
        .optional()?
        .unwrap_or_else(|| agent.role.to_string());
    ensure_factory_namespace_free(conn, &agent.id, &agent.name, &effective_role)?;
    let metadata_json = serde_json::to_string(&agent.metadata).unwrap_or_else(|_| "{}".to_string());
    let env_factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
    let factory_session = agent
        .factory_session
        .as_deref()
        .or(env_factory_session.as_deref());
    let existing = SqliteAgentStore::get_with_conn(conn, &agent.id)?;
    let existed = existing.is_some();
    // A start that names its harness session never continues an epoch that
    // ended: a shut down row, a recorded session end (a failed cleanup can
    // leave that row active), or the marker a transport recovery carried and
    // this start drops. The new epoch is strictly later even on a clock tie,
    // so an end still in flight for the old one finds nothing to retire, and
    // it is written the way every later reader spells it.
    let mut epoch = None;
    if let Some(row) = existing.as_ref().filter(|_| agent.cc_session_id.is_some()) {
        let marker = "recovered_session_end";
        if row.status == AgentStatus::Shutdown
            || (row.metadata.contains_key(marker) && !agent.metadata.contains_key(marker))
            || (row.role == AgentRole::Supervisor && ended_at_epoch(conn, &row.id)?)
        {
            let later = row.registered_at + chrono::Duration::milliseconds(1);
            epoch = Some(agent.registered_at.max(later).to_rfc3339());
        }
    }

    // Use INSERT ... ON CONFLICT for idempotent registration.
    // This allows SessionStart hook and MCP to both register without conflict.
    // On conflict (re-registration), we preserve startup_confirmed so that a
    // live agent that re-registers doesn't get falsely detected as failed-startup.
    conn.execute(
        "INSERT INTO agents (id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
         machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session, startup_confirmed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            agent_type = agents.agent_type,
            role = agents.role,
            status = excluded.status,
            pid = excluded.pid,
            ppid = excluded.ppid,
            -- cas-dffe: a registration that does not know its harness session
            -- id must not ERASE one that is already recorded. `clear_context`
            -- writes the post-reset Claude session id here so transcript
            -- resolution follows the live conversation; the MCP server
            -- re-registers with cc_session_id = NULL, which used to silently
            -- undo that. Mirrors the factory_session rule below.
            cc_session_id = COALESCE(excluded.cc_session_id, agents.cc_session_id),
            parent_id = excluded.parent_id,
            machine_id = excluded.machine_id,
            registered_at = COALESCE(?17, agents.registered_at),
            last_heartbeat = excluded.last_heartbeat,
            active_tasks = excluded.active_tasks,
            metadata = excluded.metadata,
            pid_starttime = excluded.pid_starttime,
            factory_session = COALESCE(excluded.factory_session, factory_session)",
        params![
            agent.id,
            agent.name,
            agent.agent_type.to_string(),
            agent.role.to_string(),
            agent.status.to_string(),
            agent.pid,
            agent.ppid,
            agent.cc_session_id,
            agent.parent_id,
            agent.machine_id,
            agent.registered_at.to_rfc3339(),
            agent.last_heartbeat.to_rfc3339(),
            agent.active_tasks,
            metadata_json,
            agent.pid_starttime.map(|v| v as i64),
            factory_session,
            epoch,
        ],
    )?;

    if reconcile {
        reconcile_restarted_factory_supervisor(conn, agent, factory_session)?;
    }

    if !existed {
        // Record event for sidecar activity feed
        let event = Event::new(
            EventType::AgentRegistered,
            EventEntityType::Agent,
            &agent.id,
            format!("Agent registered: {}", agent.name),
        )
        .with_session(agent.cc_session_id.as_deref().unwrap_or(&agent.id));
        let _ = record_event_with_conn(conn, &event); // Best-effort, don't fail on event recording
    }

    Ok(())
}

impl SqliteAgentStore {
    pub(crate) fn agent_init(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch(AGENT_SCHEMA)?;
        Ok(())
    }
    pub(crate) fn agent_register(&self, agent: &Agent) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            register_agent_with_conn(&tx, agent)?;
            tx.commit()?;
            Ok(())
        }) // with_write_retry
    }
    pub(crate) fn agent_register_absent(&self, agent: &Agent) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            let inserted = insert_absent(&tx, agent)?;
            tx.commit()?;
            Ok(inserted)
        })
    }
    pub(crate) fn agent_stamp_supervisor(
        &self,
        id: &str,
        name: &str,
        factory_session: &str,
    ) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            let stamped = match Self::get_with_conn(&tx, id)? {
                None => {
                    let mut agent = Agent::new(id.to_string(), name.to_string());
                    agent.role = AgentRole::Supervisor;
                    agent.factory_session = Some(factory_session.to_string());
                    let inserted = insert_absent(&tx, &agent)?;
                    if inserted {
                        // The row itself names no machine until its own server
                        // claims it, so match this machine's predecessor here.
                        agent.machine_id = Some(Agent::get_or_generate_machine_id());
                        reconcile_restarted_factory_supervisor(&tx, &agent, Some(factory_session))?;
                    }
                    inserted
                }
                Some(row) if row.status == AgentStatus::Shutdown || ended_at_epoch(&tx, id)? => {
                    false
                }
                // Only the three stamped columns: the process, transcript,
                // liveness and metadata belong to the session that wrote them.
                Some(_) => {
                    let changed = tx.execute(
                        "UPDATE agents SET name=?1, role='supervisor', factory_session=?2
                         WHERE id=?3 AND (name<>?1 OR role<>'supervisor' OR factory_session IS NOT ?2)",
                        params![name, factory_session, id],
                    )?;
                    if changed > 0
                        && let Some(mut stamped) = Self::get_with_conn(&tx, id)?
                        && stamped.is_alive()
                    {
                        if stamped.machine_id.is_none() {
                            stamped.machine_id = Some(Agent::get_or_generate_machine_id());
                        }
                        reconcile_restarted_factory_supervisor(&tx, &stamped, Some(factory_session))?;
                    }
                    true
                }
            };
            tx.commit()?;
            Ok(stamped)
        })
    }
    pub(crate) fn agent_register_mcp(
        &self,
        agent: &Agent,
        prior: Option<&Agent>,
        retired: Option<&super::continuity::SessionEnd>,
        configured_role: Option<AgentRole>,
        public: bool,
    ) -> Result<Agent> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            // A shutdown placeholder and a new public identity (possibly
            // just written by SessionStart) cannot take over another lane.
            // Reconnects still have to prove exclusive ownership.
            let fresh = public && retired.is_none()
                && agent.cc_session_id.as_deref() == Some(agent.id.as_str())
                && prior.is_none_or(|row| row.role != AgentRole::Supervisor
                    || (row.cc_session_id == agent.cc_session_id
                        && !row.metadata.contains_key("recovered_session_end")));
            // Repairing the caller's own incarnation takes over no lane.
            let in_place = prior.is_some_and(|row| row.role == AgentRole::Supervisor
                && row.registered_at == agent.registered_at && row.name == agent.name
                && row.factory_session == agent.factory_session
                && row.machine_id == agent.machine_id);
            let reconcile = agent.is_alive() && !fresh && !in_place;
            super::continuity::check_mcp_registration(&tx, agent, prior, retired, reconcile)?;
            // The same live incarnation keeps the claims its row records now.
            let mut agent = agent.clone();
            let env_session = std::env::var("CAS_FACTORY_SESSION").ok();
            let session = agent.factory_session.clone().or(env_session);
            if prior.is_some() && retired.is_none()
                && agent.role == AgentRole::Supervisor && agent.is_alive()
                && configured_role.is_none_or(|role| role == AgentRole::Supervisor)
                && let Some(current) = Self::get_with_conn(&tx, &agent.id)?
                && current.role == AgentRole::Supervisor && current.is_alive()
                && current.machine_id == agent.machine_id
                && current.factory_session == session
                && (!public || current.registered_at == agent.registered_at)
                && !(current.metadata.contains_key("recovered_session_end")
                    && !agent.metadata.contains_key("recovered_session_end"))
            {
                for key in ["cloud_focus_epic", "cloud_source_claims"] {
                    match current.metadata.get(key) {
                        Some(value) => agent.metadata.insert(key.to_string(), value.clone()),
                        None => agent.metadata.remove(key),
                    };
                }
            }
            let agent = &agent;
            upsert_agent(&tx, agent, reconcile)?;
            if let (Some(previous), Some(role)) = (prior, configured_role)
                && (previous.role != role || previous.agent_type != agent.agent_type)
            {
                tx.execute(
                    "UPDATE agents SET role=?, agent_type=? WHERE id=?",
                    params![role.to_string(), agent.agent_type.to_string(), agent.id],
                )?;
            }
            if prior.is_some_and(|row| !row.is_alive()) && agent.is_alive() {
                tx.execute("UPDATE agents SET startup_confirmed=1 WHERE id=?", [&agent.id])?;
            }
            let registered = Self::get_with_conn(&tx, &agent.id)?
                .ok_or_else(|| StoreError::NotFound(format!("Agent not found: {}", agent.id)))?;
            tx.commit()?;
            Ok(registered)
        })
    }
    pub(crate) fn agent_get(&self, id: &str) -> Result<Agent> {
        let conn = self.lock_conn()?;
        Self::get_with_conn(&conn, id)?
            .ok_or_else(|| StoreError::NotFound(format!("Agent not found: {id}")))
    }

    /// Locally retired supervisor rows proven superseded by `agent` within the
    /// same `(name, role=supervisor, machine_id, non-empty factory_session)`
    /// within `window_secs` of `now`, newest first (cas-6383).
    ///
    /// Returns `(retired_agent_rows_still_in_agents, all_proven_predecessor_ids)`.
    pub fn superseded_same_session_supervisors(
        &self,
        agent: &Agent,
        now: chrono::DateTime<Utc>,
        window_secs: i64,
    ) -> Result<(Vec<Agent>, Vec<String>)> {
        const MAX_PREDECESSORS: usize = 16;
        if agent.role != AgentRole::Supervisor || !agent.is_alive() {
            return Ok((Vec::new(), Vec::new()));
        }
        let Some(session) = agent
            .factory_session
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let Some(machine_id) = agent
            .machine_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let conn = self.lock_conn()?;
        let Some(current) = Self::get_with_conn(&conn, &agent.id)? else {
            return Ok((Vec::new(), Vec::new()));
        };
        if current.role != AgentRole::Supervisor
            || !current.is_alive()
            || !super::continuity::same_registration(agent, &current)
        {
            return Ok((Vec::new(), Vec::new()));
        }

        let mut stmt = conn.prepare(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
                    machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents
             WHERE id <> ?1
               AND role = 'supervisor'
               AND status = 'shutdown'
               AND machine_id = ?2
               AND factory_session = ?3",
        )?;
        let mut retired: Vec<Agent> = stmt
            .query_map(params![agent.id, machine_id, session], Self::agent_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|row| {
                row.name.eq_ignore_ascii_case(&agent.name)
                    && row.registered_at <= agent.registered_at
                    && (now - row.last_heartbeat).num_seconds() <= window_secs
            })
            .collect();
        drop(stmt);
        retired.sort_by(|a, b| {
            b.last_heartbeat
                .cmp(&a.last_heartbeat)
                .then_with(|| b.registered_at.cmp(&a.registered_at))
                .then_with(|| b.id.cmp(&a.id))
        });
        retired.truncate(MAX_PREDECESSORS);

        let mut ids: Vec<String> = retired.iter().map(|row| row.id.clone()).collect();
        let mut ends_stmt = conn.prepare(
            "SELECT e.agent_id, e.ended_at, e.payload
             FROM agent_session_ends e
             WHERE e.agent_id <> ?1
               AND e.role = 'supervisor'
               AND e.machine_id = ?2
               AND NOT EXISTS (
                   SELECT 1 FROM agents a
                   WHERE a.id = e.agent_id AND a.status IN ('active', 'idle')
               )
             ORDER BY e.ended_at DESC
             LIMIT 64",
        )?;
        let end_rows = ends_stmt
            .query_map(params![agent.id, machine_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(ends_stmt);

        for (pred_id, ended_at, payload) in end_rows {
            if ids.len() >= MAX_PREDECESSORS {
                break;
            }
            if ids.iter().any(|existing| existing == &pred_id) {
                continue;
            }
            let Ok(ended_at) = chrono::DateTime::parse_from_rfc3339(&ended_at) else {
                continue;
            };
            if (now - ended_at.with_timezone(&Utc)).num_seconds() > window_secs {
                continue;
            }
            let Ok(end) = serde_json::from_str::<super::continuity::SessionEnd>(&payload) else {
                continue;
            };
            let Ok(reg_at) = chrono::DateTime::parse_from_rfc3339(&end.registered_at) else {
                continue;
            };
            if end.name.eq_ignore_ascii_case(&agent.name)
                && end.factory_session.as_deref().map(str::trim) == Some(session)
                && reg_at.with_timezone(&Utc) <= agent.registered_at
            {
                ids.push(pred_id);
            }
        }

        Ok((retired, ids))
    }
    pub(super) fn get_with_conn(conn: &Connection, id: &str) -> Result<Option<Agent>> {
        Ok(conn.query_row(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents WHERE id = ?",
            params![id],
            Self::agent_from_row,
        ).optional()?)
    }
    pub(crate) fn agent_update(&self, agent: &Agent, read: Option<&Agent>) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            let conn = &*tx;
            // A whole-row write restores every column of its snapshot, so it
            // may only land on the registration and status that were read.
            if let Some(read) = read
                && !Self::get_with_conn(conn, &agent.id)?.is_some_and(|row| {
                    (row.status == read.status || (row.is_alive() && read.is_alive()))
                        && super::continuity::same_registration(read, &row)
                })
            {
                return Err(StoreError::Other(format!("Registration changed for {}", agent.id)));
            }
            // cas-ea31 (N1): a rename gets the registration namespace check.
            let stored_name: Option<String> = conn
                .query_row("SELECT name FROM agents WHERE id = ?1", params![agent.id], |row| row.get(0))
                .optional()?;
            if stored_name.as_deref().is_some_and(|stored| stored != agent.name) {
                ensure_factory_namespace_free(conn, &agent.id, &agent.name, &agent.role.to_string())?;
            }
            let metadata_json =
                serde_json::to_string(&agent.metadata).unwrap_or_else(|_| "{}".to_string());

            let rows = conn.execute(
                "UPDATE agents SET name = ?1, agent_type = ?2, role = ?3, status = ?4, pid = ?5,
             ppid = ?6, cc_session_id = ?7, parent_id = ?8, machine_id = ?9, last_heartbeat = ?10,
             active_tasks = ?11, metadata = ?12, pid_starttime = ?13, factory_session = COALESCE(?14, factory_session),
             registered_at = MAX(registered_at, ?16)
             WHERE id = ?15",
                params![
                    agent.name,
                    agent.agent_type.to_string(),
                    agent.role.to_string(),
                    agent.status.to_string(),
                    agent.pid,
                    agent.ppid,
                    agent.cc_session_id,
                    agent.parent_id,
                    agent.machine_id,
                    agent.last_heartbeat.to_rfc3339(),
                    agent.active_tasks,
                    metadata_json,
                    agent.pid_starttime.map(|v| v as i64),
                    agent.factory_session.as_deref(),
                    agent.id,
                    // Explicit SessionStart can advance a retained active row.
                    // UTC RFC3339 epochs sort chronologically; stale snapshots
                    // must not roll an already resumed incarnation backward.
                    agent.registered_at.to_rfc3339(),
                ],
            )?;

            if rows == 0 {
                return Err(StoreError::NotFound(format!(
                    "Agent not found: {}",
                    agent.id
                )));
            }
            tx.commit()?;
            Ok(())
        }) // with_write_retry
    }
    /// The row a reaper listed: the same registration, not heard from since.
    /// An ended supervisor whose row survived is still reaped, so this does
    /// not ask whether the session is current.
    fn as_listed(conn: &Connection, listed: &Agent) -> Result<Option<Agent>> {
        Ok(Self::get_with_conn(conn, &listed.id)?.filter(|row| {
            row.last_heartbeat == listed.last_heartbeat
                && super::continuity::same_registration(listed, row)
        }))
    }

    /// True when a row was deleted.
    pub(crate) fn agent_unregister(
        &self,
        id: &str,
        expected: Option<&Agent>,
        listed: Option<&Agent>,
    ) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;

            if let Some(expected) = expected
                && !Self::get_with_conn(&tx, id)?.is_some_and(|row| {
                    row.status == AgentStatus::Shutdown && super::continuity::same_registration(expected, &row)
                })
            {
                return Ok(false);
            }
            if let Some(listed) = listed
                && !Self::as_listed(&tx, listed)?.is_some_and(|row| !row.is_alive())
            {
                return Ok(false);
            }
            super::continuity::capture_unregister(&tx, id)?;
            let end_reason = super::continuity::end_reason(&tx, id)?;

            // Keep only routing identity in the retirement event: SessionEnd
            // deletes the registry row, but peer mail may still name this ID.
            let identity: Option<serde_json::Value> = tx.query_row(
                "SELECT name, role, machine_id, factory_session, registered_at, cc_session_id FROM agents WHERE id = ?",
                params![id], |row| Ok(serde_json::json!({
                    "name": row.get::<_, String>(0)?,
                    "role": row.get::<_, String>(1)?,
                    "machine_id": row.get::<_, Option<String>>(2)?,
                    "factory_session": row.get::<_, Option<String>>(3)?,
                    "registered_at": row.get::<_, String>(4)?,
                    // The harness session the row had been rebound to, so a
                    // reconnecting MCP can resume it (GH #1829).
                    "cc_session_id": row.get::<_, Option<String>>(5)?,
                })),
            ).optional()?;

            // Release all leases first (due to foreign key)
            tx.execute(
                "UPDATE task_leases SET status = 'released' WHERE agent_id = ?",
                params![id],
            )?;

            crate::qa_pass_store::release_qa_claims_for_agent_with_conn(&tx, id)?;

            let rows = tx.execute("DELETE FROM agents WHERE id = ?", params![id])?;
            if rows == 0 {
                // SessionEnd, MCP shutdown, and factory teardown can all race
                // to retire the same identity. Repeating unregister is a
                // successful no-op and must not emit another activity event.
                tx.commit()?;
                return Ok(false);
            }

            // Record event for sidecar activity feed (use name if available, else id)
            let display_name = identity
                .as_ref()
                .and_then(|v| v["name"].as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            let event = Event::new(
                EventType::AgentShutdown,
                EventEntityType::Agent,
                id,
                format!("Agent unregistered: {display_name}"),
            )
            .with_metadata(serde_json::json!({"retired_agent": identity, "end_reason": end_reason}));
            let _ = record_event_with_conn(&tx, &event);

            tx.commit()?;
            Ok(true)
        }) // with_write_retry
    }

    pub(crate) fn agent_list(&self, status: Option<AgentStatus>) -> Result<Vec<Agent>> {
        let conn = self.lock_conn()?;
        Self::list_with_conn(&conn, status)
    }

    /// Read agents from an already-open store without initializing the schema.
    pub fn list_with_conn(conn: &Connection, status: Option<AgentStatus>) -> Result<Vec<Agent>> {
        let (sql, params): (&str, Vec<String>) = match status {
            Some(s) => (
                "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
                 machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
                 FROM agents WHERE status = ? ORDER BY registered_at DESC",
                vec![s.to_string()],
            ),
            None => (
                "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
                 machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
                 FROM agents ORDER BY registered_at DESC",
                vec![],
            ),
        };

        let mut stmt = conn.prepare_cached(sql)?;
        let agents = if params.is_empty() {
            stmt.query_map([], Self::agent_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![params[0]], Self::agent_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };

        Ok(agents)
    }
    pub(crate) fn agent_list_stale(&self, timeout_secs: i64) -> Result<Vec<Agent>> {
        let conn = self.lock_conn()?;
        let cutoff = (Utc::now() - chrono::Duration::seconds(timeout_secs)).to_rfc3339();

        let mut stmt = conn.prepare_cached(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents
             WHERE status IN ('active', 'idle') AND last_heartbeat < ?
             ORDER BY last_heartbeat ASC",
        )?;

        let agents = stmt
            .query_map(params![cutoff], Self::agent_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(agents)
    }
    fn owns_heartbeat(conn: &Connection, owner: &Agent) -> Result<bool> {
        if owner.role == AgentRole::Supervisor {
            return Self::supervisor_matches(conn, owner);
        }
        Ok(Self::get_with_conn(conn, &owner.id)?.is_some_and(|row| {
            row.is_alive() && super::continuity::same_registration(owner, &row)
        }))
    }

    pub(crate) fn agent_restamp_worker(&self, agent: &Agent, pid: u32, start: u64) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            if agent.role == AgentRole::Supervisor || !Self::owns_heartbeat(&tx, agent)? {
                return Ok(false);
            }
            tx.execute(
                "UPDATE agents SET pid=?, pid_starttime=?, metadata=json_set(metadata,'$.pid_starttime',?) WHERE id=?",
                params![pid, start as i64, start.to_string(), agent.id],
            )?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Metadata is the only column a later writer may change, and only on
    /// the registration it read. The outer `None` means that registration
    /// was replaced or ended; otherwise the key's previous value.
    pub(crate) fn agent_patch_metadata(
        &self,
        owner: &Agent,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<Option<String>>> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            if !Self::owns_heartbeat(&tx, owner)? {
                return Ok(None);
            }
            let path = format!("$.\"{key}\"");
            let previous: Option<String> = tx.query_row(
                "SELECT json_extract(metadata,?1) FROM agents WHERE id=?2",
                params![path, owner.id],
                |row| row.get(0),
            )?;
            match value {
                Some(value) => tx.execute(
                    "UPDATE agents SET metadata=json_set(metadata,?1,?2) WHERE id=?3",
                    params![path, value, owner.id],
                )?,
                None => tx.execute(
                    "UPDATE agents SET metadata=json_remove(metadata,?1) WHERE id=?2",
                    params![path, owner.id],
                )?,
            };
            tx.commit()?;
            Ok(Some(previous))
        })
    }

    pub(crate) fn agent_heartbeat(&self, id: &str, expected: Option<&Agent>) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            // cas-1bc7: one write transaction for the heartbeat and both lease
            // renewals, as cas-85d9 intended. Three autocommit statements took
            // the write lock three times, each queued behind any other writer.
            let tx = ImmediateTx::new(&conn)?;
            if let Some(owner) = expected && !Self::owns_heartbeat(&tx, owner)? {
                return Ok(false);
            }
            let now_dt = Utc::now();
            let now = now_dt.to_rfc3339();

            // Only heartbeat agents in live states (active/idle). Agents that have been
            // explicitly shut down or marked stale should not be revived by a heartbeat —
            // their daemon may still be running briefly after the process was killed.
            // Also confirm startup on first heartbeat (startup_confirmed = 1).
            let rows = tx.execute(
            "UPDATE agents SET last_heartbeat = ?, status = 'active', startup_confirmed = 1 WHERE id = ? AND status IN ('active', 'idle')",
            params![now, id],
        )?;

            if rows == 0 {
                // Use a single query to check existence and get status,
                // providing a specific error message without a second round-trip.
                // We already know the UPDATE didn't match, so the agent either
                // doesn't exist or is in a non-live state.
                let status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM agents WHERE id = ?",
                        params![id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match status {
                    Some(s) if s == "shutdown" || s == "stale" => {
                        return Err(StoreError::Other(format!(
                            "Agent {id} is {s} — heartbeat ignored"
                        )));
                    }
                    Some(s) => {
                        return Err(StoreError::Other(format!(
                            "Agent {id} has unexpected status '{s}'"
                        )));
                    }
                    None => {
                        return Err(StoreError::NotFound(format!("Agent not found: {id}")));
                    }
                }
            }

            // Renew only still-assigned running task leases, plus worktree leases
            // in the SAME transaction as the heartbeat itself. Root-cause
            // fix for the "leases are never renewed" gap (cas-d165
            // finding).
            //
            // Task leases: nothing in production ever called `renew_lease`
            // for them at all, so any task held past its ~30min claim
            // duration lost its lease under a perfectly healthy,
            // heartbeating worker.
            //
            // Worktree leases: DID have a renewal call site —
            // `cas_agent_heartbeat` (the `mcp__cas__coordination
            // action=heartbeat` MCP handler,
            // agent_coordination/agent_management.rs) renews them via
            // `renew_worktree_lease`. But that handler is a *client-invoked
            // MCP tool call*; the actual high-frequency (~5-30s observed)
            // production heartbeat is a separate, purely internal loop —
            // the daemon's per-agent PID-liveness monitor
            // (`crates/cas-mcp-server/src/daemon.rs`) — which calls this very
            // `store.heartbeat()` method DIRECTLY and never goes anywhere
            // near the MCP handler layer. So worktree leases had the exact
            // same hole as task leases in practice: whether they ever got
            // renewed depended on whether an agent happened to also call
            // the `heartbeat` MCP action explicitly (uncertain/inconsistent
            // in the field), not on the daemon keeping the process alive.
            // Fixing renewal here, at the one method both paths actually
            // call, closes the gap for both lease types uniformly instead
            // of leaving worktree leases with a second, harder-to-notice
            // instance of the same bug right next to the one just fixed.
            //
            // Why heartbeat-renewal does NOT weaken dead-holder recovery
            // (the property the lease exists for): `agent_mark_stale`
            // (ops_agent.rs, a few lines below) already revokes ALL of an
            // agent's active task leases immediately and unconditionally
            // the moment heartbeat staleness is detected (~30-75s via
            // WORKER_STALE_SECS/WORKER_DEAD_SECS, well before this renewal
            // window could matter) — dead-holder recovery has never
            // actually depended on a lease's own `expires_at` timer
            // reaching zero; it is driven entirely by heartbeat staleness.
            // A worker whose process is truly dead stops heartbeating and
            // therefore stops renewing within seconds, same as today.
            //
            // A worker whose PROCESS is alive but whose WORK LOOP is
            // wedged (heartbeating, doing nothing) is a different failure
            // mode the lease's `expires_at` timer was never actually
            // catching either way — `mark_stale` only fires on heartbeat
            // *staleness*, and a wedged-but-heartbeating worker's
            // heartbeat stays fresh. That failure mode is the job of
            // `WorkerStalled` / `cas factory is-wedged` (checkpoint-age +
            // in-flight-tool-call evidence, cas-9829/cas-7e85/cas-d165),
            // which does not consult lease state at all. Renewing the
            // lease here does not make a wedged worker any harder to
            // detect or recover than it already is/was.
            //
            // Renewal window: extends `expires_at` to at least
            // `now + self.lease_renewal_secs` on every heartbeat without ever
            // shortening an already-longer lease. Configured from
            // `LeaseConfig::renewal_duration_secs()` by `open_sqlite_agent_store`.
            let target_until = now_dt + chrono::Duration::seconds(self.lease_renewal_secs);
            for lease in Self::renewable_task_leases(&tx, id)? {
                let renewed_until = lease.expires_at.max(target_until).to_rfc3339();
                tx.execute(
                    "UPDATE task_leases SET expires_at = ?, renewed_at = ?, renewal_count = renewal_count + 1
                     WHERE task_id = ? AND agent_id = ? AND status = 'active' AND epoch = ?",
                    params![renewed_until, now, lease.task_id, id, lease.epoch as i64],
                )?;
            }
            let wt_leases: Vec<(String, String)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT worktree_id, expires_at FROM worktree_leases WHERE agent_id = ? AND status = 'active'",
                )?;
                stmt.query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            for (worktree_id, existing_expires) in wt_leases {
                let renewed_until = Self::parse_datetime(&existing_expires)
                    .map_or(target_until, |existing| existing.max(target_until))
                    .to_rfc3339();
                tx.execute(
                    "UPDATE worktree_leases SET expires_at = ?, renewed_at = ?, renewal_count = renewal_count + 1
                     WHERE worktree_id = ? AND agent_id = ? AND status = 'active'",
                    params![renewed_until, now, worktree_id, id],
                )?;
            }
            tx.commit()?;

            Ok(true)
        }) // with_write_retry
    }
    pub(crate) fn agent_mark_stale(
        &self,
        id: &str,
        expected: Option<&Agent>,
        listed: Option<&Agent>,
    ) -> Result<bool> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let tx = ImmediateTx::new(&conn)?;
            if let Some(owner) = expected && !Self::owns_heartbeat(&tx, owner)? {
                return Ok(false);
            }
            if let Some(listed) = listed
                && !Self::as_listed(&tx, listed)?.is_some_and(|row| row.is_alive())
            {
                return Ok(false);
            }

            // Get all active leases for this agent before revoking
            let mut stmt = tx.prepare_cached(
                "SELECT task_id, epoch FROM task_leases WHERE agent_id = ? AND status = 'active'",
            )?;
            let leases_to_revoke: Vec<(String, i64)> = stmt
                .query_map(params![id], |row| {
                    Ok((row.get(0)?, row.get::<_, i64>(1).unwrap_or(1)))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(stmt);

            // A late pane-exit event must not reverse recycle's shutdown.
            tx.execute(
                "UPDATE agents SET status = 'stale' WHERE id = ? AND status <> 'shutdown'",
                params![id],
            )?;

            // Revoke all active task leases
            tx.execute(
            "UPDATE task_leases SET status = 'revoked' WHERE agent_id = ? AND status = 'active'",
            params![id],
        )?;

            // Revoke all active worktree leases
            tx.execute(
            "UPDATE worktree_leases SET status = 'revoked' WHERE agent_id = ? AND status = 'active'",
            params![id],
        )?;

            // Log revoked events for each lease
            for (task_id, epoch) in &leases_to_revoke {
                Self::log_lease_event(
                    &tx,
                    task_id,
                    id,
                    "revoked",
                    *epoch as u64,
                    None,
                    None,
                    Some("agent_stale"),
                )?;
            }

            tx.commit()?;
            Ok(true)
        }) // with_write_retry
    }
    pub(crate) fn agent_revive(&self, id: &str) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = self.lock_conn()?;
            let now = Utc::now().to_rfc3339();

            // Revive agent: set status to active, update heartbeat, and confirm startup.
            // Only works if agent exists and is in stale/shutdown/dead state.
            // Setting startup_confirmed = 1 prevents the agent from being immediately
            // re-detected as failed-startup after revival.
            let rows = conn.execute(
                "UPDATE agents SET status = 'active', last_heartbeat = ?, startup_confirmed = 1
             WHERE id = ? AND status IN ('dead', 'shutdown', 'stale')",
                params![now, id],
            )?;

            if rows == 0 {
                return Err(StoreError::NotFound(format!(
                    "Agent not found or already active: {id}"
                )));
            }

            Ok(())
        }) // with_write_retry
    }
    pub(crate) fn agent_list_failed_startup(&self, timeout_secs: i64) -> Result<Vec<Agent>> {
        let conn = self.lock_conn()?;
        let cutoff = (Utc::now() - chrono::Duration::seconds(timeout_secs)).to_rfc3339();

        let mut stmt = conn.prepare_cached(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents
             WHERE status IN ('active', 'idle') AND startup_confirmed = 0 AND registered_at < ?
             ORDER BY registered_at ASC",
        )?;

        let agents = stmt
            .query_map(params![cutoff], Self::agent_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(agents)
    }

    pub(crate) fn agent_get_by_cc_pid(&self, cc_pid: u32) -> Result<Option<Agent>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents WHERE ppid = ? AND status IN ('active', 'idle', 'stale', 'dead', 'shutdown')
             ORDER BY last_heartbeat DESC LIMIT 1",
        )?;

        stmt.query_row(params![cc_pid], Self::agent_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub(crate) fn agent_get_by_pid(&self, pid: u32) -> Result<Option<Agent>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents WHERE pid = ? AND status IN ('active', 'idle', 'stale', 'dead', 'shutdown')
             ORDER BY last_heartbeat DESC LIMIT 1",
        )?;

        stmt.query_row(params![pid], Self::agent_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub(crate) fn agent_get_by_cc_session_id(
        &self,
        cc_session_id: &str,
    ) -> Result<Option<Agent>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, name, agent_type, role, status, pid, ppid, cc_session_id, parent_id,
             machine_id, registered_at, last_heartbeat, active_tasks, metadata, pid_starttime, factory_session
             FROM agents WHERE cc_session_id = ?
             ORDER BY last_heartbeat DESC, registered_at DESC LIMIT 1",
        )?;

        stmt.query_row(params![cc_session_id], Self::agent_from_row)
            .optional()
            .map_err(Into::into)
    }
}
