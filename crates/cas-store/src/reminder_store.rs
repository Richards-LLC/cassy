//! Reminder storage for factory "Remind Me" feature
//!
//! Allows agents to schedule one-shot reminders that fire after a time delay,
//! when a specific DirectorEvent occurs, or when a durable external condition
//! becomes true. The factory daemon checks pending reminders on each tick and
//! delivers them via the prompt queue for PTY injection into the target
//! agent's session.

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

use crate::Result;
use crate::error::StoreError;

/// How a reminder is triggered
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReminderTriggerType {
    /// Fire after a time delay
    Time,
    /// Fire when a matching DirectorEvent occurs
    Event,
}

impl std::fmt::Display for ReminderTriggerType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Time => write!(f, "time"),
            Self::Event => write!(f, "event"),
        }
    }
}

impl std::str::FromStr for ReminderTriggerType {
    type Err = StoreError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "time" => Ok(Self::Time),
            "event" => Ok(Self::Event),
            _ => Err(StoreError::Parse(format!("Unknown trigger type: {s}"))),
        }
    }
}

/// Reminder lifecycle status
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReminderStatus {
    /// Waiting to fire
    Pending,
    /// Successfully delivered
    Fired,
    /// Cancelled by owner
    Cancelled,
    /// TTL exceeded without firing
    Expired,
    /// Paused while its target worker is held (cas-73b89). It neither fires
    /// nor expires; release re-arms it.
    Suspended,
}

/// Result of a daemon-budgeted stale-reminder expiry attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderExpiryOutcome {
    /// Expiry acquired the database within budget and updated this many rows.
    Expired(usize),
    /// The database was busy; the daemon should retry on its next tick.
    DeferredBusy,
}

impl std::fmt::Display for ReminderStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Fired => write!(f, "fired"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::Expired => write!(f, "expired"),
            Self::Suspended => write!(f, "suspended"),
        }
    }
}

impl std::str::FromStr for ReminderStatus {
    type Err = StoreError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "fired" => Ok(Self::Fired),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            "suspended" => Ok(Self::Suspended),
            _ => Err(StoreError::Parse(format!("Unknown reminder status: {s}"))),
        }
    }
}

/// A scheduled reminder
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    /// Unique reminder ID
    pub id: i64,
    /// Agent ID of whoever created this reminder
    pub owner_id: String,
    /// Agent ID of who should receive the reminder (may differ from owner
    /// when a supervisor sets a reminder for a worker)
    pub target_id: String,
    /// Message to deliver when fired
    pub message: String,
    /// How this reminder is triggered
    pub trigger_type: ReminderTriggerType,
    /// When to fire (time-based triggers only)
    pub trigger_at: Option<DateTime<Utc>>,
    /// Event type to match (event-based triggers only, e.g. "task_completed")
    pub trigger_event: Option<String>,
    /// JSON subset filter for event matching (e.g. {"task_id":"cas-a1b2"})
    pub trigger_filter: Option<serde_json::Value>,
    /// Current status
    pub status: ReminderStatus,
    /// Time-to-live in seconds before auto-expiry (0 = never). A time
    /// reminder's TTL counts from its due time; an event reminder's from
    /// creation.
    pub ttl_secs: i64,
    /// When the reminder was created
    pub created_at: DateTime<Utc>,
    /// When the reminder fired (if it did)
    pub fired_at: Option<DateTime<Utc>>,
    /// When the reminder was cancelled (if it was)
    pub cancelled_at: Option<DateTime<Utc>>,
    /// Event observed by this reminder, including a CI observation
    /// already delivered through another subscription.
    pub fired_event: Option<serde_json::Value>,
    /// Factory session that registered this reminder (`CAS_FACTORY_SESSION`).
    /// Event-based fires only match in this session (cas-fcd4 multi-factory).
    /// `None` = legacy / non-factory registration (any session may fire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Session that created this reminder (`CAS_SESSION_ID`). Session-scoped
    /// reminders are cancelled when this session ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session_id: Option<String>,
    /// Explicit opt-in for a reminder to survive its creator's SessionEnd.
    /// It also keeps a task-linked reminder alive when that task closes. Such
    /// deliveries carry origin and age context for stale-context triage.
    #[serde(default)]
    pub cross_session: bool,
    /// Task context active when this reminder was issued, if supplied by the
    /// caller. Task closure cancels linked reminders unless `cross_session` is
    /// explicitly set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl Reminder {
    /// A duplicate CI watch records the observation without issuing a wake.
    pub fn observed_completion(&self) -> bool {
        self.status == ReminderStatus::Fired
            || (self.status == ReminderStatus::Cancelled
                && self.fired_event.as_ref().is_some_and(|event| event["event_type"] == "ci_completed"))
    }
}

/// Wire prefix that marks a prompt-queue row as a fired-reminder delivery.
///
/// The prompt queue has no message-type column, so this prefix IS the
/// discriminator between "the daemon delivered a reminder" and "somebody sent
/// this worker a message" — and those two mean opposite things about a silent
/// worker (cas-f08d / GH #147). It lives here, beside the pair of functions
/// that write and read it, so the producer and every consumer share one
/// definition: changing the wording breaks compilation, not behaviour.
///
/// The durable fix is a message-type column on `prompt_queue`; that is a schema
/// migration and is deliberately out of scope for cas-f08d.
const REMINDER_DELIVERY_PREFIX: &str = "Reminder #";

/// Render a fired reminder as the prompt injected into the target's session.
///
/// `event_context` is the description of the DirectorEvent that fired an
/// event-based reminder; time-based reminders pass `None`.
pub fn format_reminder_delivery(id: i64, message: &str, event_context: Option<&str>) -> String {
    match event_context {
        Some(event) => format!("{REMINDER_DELIVERY_PREFIX}{id}: {message} (triggered by: {event})"),
        None => format!("{REMINDER_DELIVERY_PREFIX}{id}: {message}"),
    }
}

/// Add issue-time and task-state provenance to every fired reminder. This is
/// deliberately rendered at fire time: a reminder that was valid when armed
/// may no longer be actionable after its task changes state.
pub fn format_reminder_delivery_with_provenance(
    reminder: &Reminder,
    event_context: Option<&str>,
    task_status: Option<&str>,
) -> String {
    let mut delivery = format_reminder_delivery(reminder.id, &reminder.message, event_context);
    let age_minutes = (Utc::now() - reminder.created_at).num_minutes().max(0);
    let task_context = match (reminder.task_id.as_deref(), task_status) {
        (Some(task_id), Some(status)) => format!("task {task_id} ({status})"),
        (Some(task_id), None) => format!("task {task_id} (missing)"),
        (None, _) => "no task context".to_string(),
    };
    delivery.push_str(&format!(
        "\nProvenance: issued {age_minutes} min ago under {task_context}."
    ));
    delivery
}

/// Render an explicitly cross-session delivery without losing the durable
/// `Reminder #<id>:` prefix that downstream status logic parses.
pub fn format_cross_session_reminder_delivery(
    reminder: &Reminder,
    event_context: Option<&str>,
    task_status: Option<&str>,
) -> String {
    let mut delivery =
        format_reminder_delivery_with_provenance(reminder, event_context, task_status);
    let origin = reminder
        .origin_session_id
        .as_deref()
        .unwrap_or("unknown legacy session");
    delivery.push_str(&format!(
        "\n\n⚠ Cross-session reminder\nOrigin session: {origin}\nCreated at: {}",
        reminder.created_at.to_rfc3339()
    ));
    delivery
}

/// The reminder ID behind a delivery produced by [`format_reminder_delivery`],
/// or `None` when the prompt is ordinary mail.
///
/// The digits and the colon are both required: a message that merely opens with
/// the word "Reminder" is real mail, and treating it as a delivery would revive
/// exactly the false positive this pair exists to kill.
pub fn parse_reminder_delivery_id(prompt: &str) -> Option<i64> {
    let rest = prompt.trim_start().strip_prefix(REMINDER_DELIVERY_PREFIX)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || !rest[digits.len()..].starts_with(':') {
        return None;
    }
    digits.parse().ok()
}

/// Schema for reminders table
const REMINDER_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reminders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    supervisor_id TEXT NOT NULL,
    message TEXT NOT NULL,
    trigger_type TEXT NOT NULL,
    trigger_at TEXT,
    trigger_event TEXT,
    trigger_filter TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    ttl_secs INTEGER NOT NULL DEFAULT 3600,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    fired_at TEXT,
    cancelled_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_reminders_pending
    ON reminders(supervisor_id, status) WHERE status = 'pending';
CREATE INDEX IF NOT EXISTS idx_reminders_trigger_at
    ON reminders(trigger_at) WHERE status = 'pending' AND trigger_type = 'time';
CREATE INDEX IF NOT EXISTS idx_reminders_suspended
    ON reminders(created_at) WHERE status = 'suspended';
CREATE INDEX IF NOT EXISTS idx_reminders_fired_at
    ON reminders(fired_at) WHERE status = 'fired';
"#;

/// Migration to add target_id column (separate from supervisor_id/owner)
const MIGRATION_TARGET_ID: &str = "ALTER TABLE reminders ADD COLUMN target_id TEXT";

/// Migration to add fired_event column (stores triggering event JSON)
const MIGRATION_FIRED_EVENT: &str = "ALTER TABLE reminders ADD COLUMN fired_event TEXT";

/// Migration: factory session scope for event-based multi-session isolation (cas-fcd4)
const MIGRATION_SESSION_ID: &str = "ALTER TABLE reminders ADD COLUMN session_id TEXT";
/// Migration: creator-session lifecycle and explicit cross-session opt-in.
const MIGRATION_ORIGIN_SESSION_ID: &str = "ALTER TABLE reminders ADD COLUMN origin_session_id TEXT";
const MIGRATION_CROSS_SESSION: &str =
    "ALTER TABLE reminders ADD COLUMN cross_session INTEGER NOT NULL DEFAULT 0";
/// Migration: task context lets task-close quarantine stale reminders.
const MIGRATION_TASK_ID: &str = "ALTER TABLE reminders ADD COLUMN task_id TEXT";
/// Migration: when a worker hold suspended the reminder (cas-73b89).
const MIGRATION_SUSPENDED_AT: &str = "ALTER TABLE reminders ADD COLUMN suspended_at TEXT";
/// Migrations: the live supervisor registration that set the reminder in its
/// registered factory `session_id`, by machine, registration epoch and name
/// (cas-157e). NULL leaves the row unscoped.
const MIGRATION_SUPERVISOR_SCOPE: [(&str, &str); 3] = [
    ("supervisor_scope_machine", "ALTER TABLE reminders ADD COLUMN supervisor_scope_machine TEXT"),
    ("supervisor_scope_epoch", "ALTER TABLE reminders ADD COLUMN supervisor_scope_epoch TEXT"),
    ("supervisor_scope_name", "ALTER TABLE reminders ADD COLUMN supervisor_scope_name TEXT"),
];

const RECORD_SUPERVISOR_SCOPE_SQL: &str = "
UPDATE reminders
SET (supervisor_scope_machine, supervisor_scope_epoch, supervisor_scope_name) = (
    SELECT a.machine_id, a.registered_at, a.name FROM agents a
    WHERE a.id = reminders.supervisor_id AND a.role = 'supervisor'
      AND a.status IN ('active', 'idle') AND a.factory_session = reminders.session_id
      AND trim(coalesce(a.machine_id, '')) != '')
WHERE id = ?1";

const AGENT_MAY_CANCEL_SQL: &str = "
WITH RECURSIVE
  r AS (SELECT supervisor_id, session_id, supervisor_scope_machine AS machine,
               supervisor_scope_epoch AS epoch, supervisor_scope_name AS name
        FROM reminders WHERE id = ?1 AND status IN ('pending', 'suspended')),
  chain(agent_id, epoch) AS (
    SELECT supervisor_id, epoch FROM r WHERE machine IS NOT NULL
    UNION
    SELECT e.claimed_by, e.claimed_epoch
    FROM agent_session_ends e JOIN chain c ON e.agent_id = c.agent_id AND e.registered_at = c.epoch, r
    WHERE e.role = 'supervisor' AND e.machine_id = r.machine
      AND json_extract(e.payload, '$.factory_session') = r.session_id
      AND json_extract(e.payload, '$.name') = r.name)
SELECT EXISTS(SELECT 1 FROM r WHERE machine IS NULL AND supervisor_id = ?2)
    OR EXISTS(SELECT 1 FROM r, chain, agents a
              WHERE a.id = ?2 AND a.role = 'supervisor' AND a.status IN ('active', 'idle')
                AND a.factory_session = r.session_id AND a.machine_id = r.machine
                AND chain.agent_id = a.id AND chain.epoch = a.registered_at
                AND (a.name = r.name OR (a.id = r.supervisor_id AND a.registered_at = r.epoch)))";

fn has_agents_table(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agents')",
        [],
        |row| row.get(0),
    )?)
}

/// Trait for reminder storage operations
#[allow(clippy::too_many_arguments)]
pub trait ReminderStore: Send + Sync {
    /// Initialize the store (create tables)
    fn init(&self) -> Result<()>;

    /// Create a new reminder, returns its ID.
    /// `target_id` is the agent who should receive the reminder. If `None`,
    /// defaults to `owner_id` (self-reminder).
    /// `session_id` is the registering factory session (`CAS_FACTORY_SESSION`);
    /// event-based delivery is scoped to that session (cas-fcd4).
    fn create(
        &self,
        owner_id: &str,
        target_id: Option<&str>,
        message: &str,
        trigger_type: ReminderTriggerType,
        trigger_at: Option<DateTime<Utc>>,
        trigger_event: Option<&str>,
        trigger_filter: Option<&serde_json::Value>,
        ttl_secs: i64,
        session_id: Option<&str>,
    ) -> Result<i64>;

    /// Create a reminder with creator-session lifecycle metadata. Callers that
    /// omit this method retain legacy creation semantics through [`Self::create`].
    #[allow(clippy::too_many_arguments)]
    fn create_with_scope(
        &self,
        owner_id: &str,
        target_id: Option<&str>,
        message: &str,
        trigger_type: ReminderTriggerType,
        trigger_at: Option<DateTime<Utc>>,
        trigger_event: Option<&str>,
        trigger_filter: Option<&serde_json::Value>,
        ttl_secs: i64,
        session_id: Option<&str>,
        origin_session_id: Option<&str>,
        cross_session: bool,
        task_id: Option<&str>,
    ) -> Result<i64>;

    /// List pending reminders owned by a specific agent
    fn list_pending(&self, owner_id: &str) -> Result<Vec<Reminder>>;

    /// List pending reminders targeting a specific agent (set by others)
    fn list_pending_for_target(&self, target_id: &str) -> Result<Vec<Reminder>>;

    /// List all pending reminders (across all agents)
    fn list_all_pending(&self) -> Result<Vec<Reminder>>;

    /// All phases of a task's reminders, including completed wakes needed to
    /// distinguish a later CI attempt from an already delivered completion.
    fn list_for_task(&self, task_id: &str) -> Result<Vec<Reminder>>;

    /// List reminders fired within the last N seconds (across all agents)
    fn list_recently_fired(&self, within_secs: i64) -> Result<Vec<Reminder>>;

    /// Expired or cancelled reminders owned by or targeting an agent, touched
    /// within the last N seconds (newest first), so `remind_list` can show
    /// reminders that will no longer fire.
    fn list_recently_ended(&self, agent_id: &str, within_secs: i64) -> Result<Vec<Reminder>>;

    /// Get pending time-based reminders that are due (trigger_at <= now)
    fn get_due_time_reminders(&self) -> Result<Vec<Reminder>>;

    /// Get pending event-based reminders matching a specific event type
    fn get_event_reminders(&self, event_type: &str) -> Result<Vec<Reminder>>;

    /// Claim delivery and record the event. False consumes a duplicate CI
    /// observation without delivering another wake.
    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<bool>;

    /// Cancel a reminder by its recorded owner ID, for daemon and lifecycle
    /// paths. An agent's own request uses [`Self::cancel_for_agent`].
    fn cancel(&self, id: i64, owner_id: &str) -> Result<()>;

    /// Cancel at an agent's request (cas-157e). A reminder set by a live
    /// supervisor in its factory stays bound to that registration, factory,
    /// machine and the supervisor name it had then. A live supervisor there
    /// may cancel it when it is that registration, or when it has that name
    /// and reaches the registration through recorded handoff claims whose
    /// every session end has the same factory, machine and name. An unscoped
    /// reminder needs its exact owner.
    fn cancel_for_agent(&self, id: i64, agent_id: &str) -> Result<()>;

    /// Suspend every pending reminder that targets an agent (worker hold).
    ///
    /// A hold is a pause: the worker's own wakes must not fire through it,
    /// but cancelling them left a released worker with nothing to wake it
    /// (cas-73b89). Suspended rows neither fire nor expire until
    /// [`Self::resume_suspended_for_target`].
    fn suspend_pending_for_target(&self, target_id: &str) -> Result<usize>;

    /// Suspended reminders the agent owns or receives, or every suspended
    /// reminder for `None`, so lists show a held worker's waits (cas-c5ab).
    fn list_suspended(&self, agent_id: Option<&str>) -> Result<Vec<Reminder>>;

    /// Suspended event reminders for this event type, so a matching event
    /// during the hold can be recorded with [`Self::catch_suspended_event`].
    fn get_suspended_event_reminders(&self, event_type: &str) -> Result<Vec<Reminder>>;

    /// Record the first matching event that arrived while the reminder was
    /// suspended. Returns whether the row recorded it.
    fn catch_suspended_event(&self, id: i64, event: &serde_json::Value) -> Result<bool>;

    /// Re-arm every suspended reminder that targets an agent (worker release).
    ///
    /// A reminder whose event arrived, or whose time came, during the hold
    /// becomes a time reminder due now, so the next scan delivers it with the
    /// caught event. Other event reminders get the hold's length back on
    /// their TTL. Returns the number re-armed.
    fn resume_suspended_for_target(&self, target_id: &str) -> Result<usize>;

    /// Cancel pending default-scoped reminders created by a completed session.
    /// Explicit cross-session reminders are deliberately retained.
    fn cancel_pending_for_origin_session(&self, origin_session_id: &str) -> Result<usize>;

    /// Cancel pending reminders issued under a task that has just closed.
    /// Explicit cross-session opt-in keeps a reminder alive across this
    /// boundary, but its delivery is stamped with task status and age.
    /// Automatic delivery-phase watches retire with their task.
    fn cancel_pending_for_task(&self, task_id: &str) -> Result<usize>;

    /// Expire reminders past their TTL, returns count expired
    fn expire_stale(&self) -> Result<usize>;

    /// Expire one pending reminder regardless of its TTL, e.g. a durable
    /// cross-session wake whose owning and target sessions are gone (GH #1208).
    /// Returns whether a pending row changed.
    fn expire(&self, id: i64) -> Result<bool>;

    /// Delete non-pending reminders older than the given number of days
    fn prune(&self, older_than_days: i64) -> Result<usize>;

    /// Close the store
    fn close(&self) -> Result<()>;
}

/// SQLite-based reminder store
pub struct SqliteReminderStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteReminderStore {
    /// Read ended-reminder history using one captured clock, so mixed SQLite
    /// and RFC3339 timestamps have the same window at either side of midnight.
    pub fn list_recently_ended_at(
        &self,
        agent_id: &str,
        within_secs: i64,
        now: DateTime<Utc>,
    ) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let cutoff = (now - chrono::Duration::seconds(within_secs)).to_rfc3339();
        let sql = format!(
            "SELECT {} FROM reminders
             WHERE status IN ('expired', 'cancelled')
               AND (supervisor_id = ?1 OR target_id = ?1)
               AND MAX(julianday(created_at), COALESCE(julianday(cancelled_at), 0),
                       COALESCE(julianday(trigger_at), 0)) >= julianday(?2)
             ORDER BY id DESC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![agent_id, cutoff], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    /// A store on an existing connection, e.g. a
    /// [`crate::shared_db::dedicated_connection`] (cas-ee9ab). The caller owns
    /// schema setup; this never runs DDL.
    pub fn with_connection(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }
    /// Open or create a SQLite reminder store
    pub fn open(cas_dir: &Path) -> Result<Self> {
        let db_path = cas_dir.join("cas.db");
        let conn = crate::shared_db::shared_connection(&db_path)?;

        Ok(Self { conn })
    }

    fn parse_datetime(s: &str) -> Option<DateTime<Utc>> {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
            return Some(Utc.from_utc_datetime(&dt));
        }
        None
    }

    fn reminder_from_row(row: &rusqlite::Row) -> rusqlite::Result<Reminder> {
        let trigger_type_str: String = row.get(3)?;
        let trigger_type = trigger_type_str
            .parse::<ReminderTriggerType>()
            .unwrap_or(ReminderTriggerType::Time);

        let trigger_at_str: Option<String> = row.get(4)?;
        let trigger_at = trigger_at_str.and_then(|s| Self::parse_datetime(&s));

        let trigger_filter_str: Option<String> = row.get(6)?;
        let trigger_filter = trigger_filter_str.and_then(|s| serde_json::from_str(&s).ok());

        let status_str: String = row.get(7)?;
        let status = status_str
            .parse::<ReminderStatus>()
            .unwrap_or(ReminderStatus::Pending);

        let fired_at_str: Option<String> = row.get(10)?;
        let fired_at = fired_at_str.and_then(|s| Self::parse_datetime(&s));

        let cancelled_at_str: Option<String> = row.get(11)?;
        let cancelled_at = cancelled_at_str.and_then(|s| Self::parse_datetime(&s));

        // Column 12 is target_id (may be NULL for old rows)
        let owner_id: String = row.get(1)?;
        let target_id: Option<String> = row.get(12)?;

        // Column 13 is fired_event (may be NULL)
        let fired_event_str: Option<String> = row.get(13)?;
        let fired_event = fired_event_str.and_then(|s| serde_json::from_str(&s).ok());

        // Column 14 is session_id (may be NULL for pre-cas-fcd4 rows)
        let session_id: Option<String> = row.get(14)?;
        let session_id = session_id.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        });

        let origin_session_id: Option<String> = row.get(15)?;
        let origin_session_id = origin_session_id.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        });
        let cross_session: bool = row.get::<_, i64>(16)? != 0;
        let task_id: Option<String> = row.get(17)?;

        Ok(Reminder {
            id: row.get(0)?,
            target_id: target_id.unwrap_or_else(|| owner_id.clone()),
            owner_id,
            message: row.get(2)?,
            trigger_type,
            trigger_at,
            trigger_event: row.get(5)?,
            trigger_filter,
            status,
            ttl_secs: row.get(8)?,
            created_at: Self::parse_datetime(&row.get::<_, String>(9)?).unwrap_or_else(Utc::now),
            fired_at,
            cancelled_at,
            fired_event,
            session_id,
            origin_session_id,
            cross_session,
            task_id,
        })
    }

    /// Run migrations to add new columns if missing
    fn migrate(&self, conn: &Connection) -> Result<()> {
        if conn
            .prepare_cached("SELECT target_id FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_TARGET_ID)?;
        }

        if conn
            .prepare_cached("SELECT fired_event FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_FIRED_EVENT)?;
        }

        if conn
            .prepare_cached("SELECT session_id FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_SESSION_ID)?;
        }

        if conn
            .prepare_cached("SELECT origin_session_id FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_ORIGIN_SESSION_ID)?;
        }

        if conn
            .prepare_cached("SELECT cross_session FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_CROSS_SESSION)?;
        }

        if conn
            .prepare_cached("SELECT task_id FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_TASK_ID)?;
        }

        if conn
            .prepare_cached("SELECT suspended_at FROM reminders LIMIT 0")
            .is_err()
        {
            conn.execute_batch(MIGRATION_SUSPENDED_AT)?;
        }

        for (column, migration) in MIGRATION_SUPERVISOR_SCOPE {
            if conn
                .prepare(&format!("SELECT {column} FROM reminders LIMIT 0"))
                .is_err()
            {
                conn.execute_batch(migration)?;
            }
        }

        Ok(())
    }

    const SELECT_COLUMNS: &str = "id, supervisor_id, message, trigger_type, trigger_at, trigger_event, trigger_filter, status, ttl_secs, created_at, fired_at, cancelled_at, target_id, fired_event, session_id, origin_session_id, cross_session, task_id";
}

fn expire_stale_with_conn(conn: &Connection) -> Result<usize> {
    // Expire pending reminders whose TTL has run out. A zero TTL is the
    // durable, non-expiring form used by external-condition wakes.
    //
    // For a time reminder the TTL counts from its due time (trigger_at): it is
    // the grace window an overdue reminder may wait for delivery. Counting from
    // creation expired every reminder whose delay exceeded its TTL before it
    // could fire. A 24,900s delay under the default 3,600s TTL never fired
    // and left a time-critical task stalled for 11h (cas-57c1, GH #984).
    // Event reminders keep counting from creation.
    // Use datetime('now') on the RHS so both sides of the comparison use
    // SQLite's canonical 'YYYY-MM-DD HH:MM:SS' format. Previously the RHS
    // was RFC 3339, whose 'T' separator made every reminder compare stale.
    let rows = conn.execute(
        "UPDATE reminders SET status = 'expired'
         WHERE status = 'pending'
         AND ttl_secs > 0
         AND datetime(
             CASE WHEN trigger_type = 'time' AND trigger_at IS NOT NULL
                  THEN trigger_at ELSE created_at END,
             '+' || ttl_secs || ' seconds'
         ) < datetime('now')",
        [],
    )?;

    Ok(rows)
}

/// Expire stale reminders without letting database contention stall a daemon tick.
///
/// In-process connection contention defers immediately. External SQLite write
/// contention waits at most `busy_budget`; a busy result is returned as
/// [`ReminderExpiryOutcome::DeferredBusy`] so the daemon can retry next tick.
/// The shared connection's normal busy timeout is restored before returning.
pub fn expire_stale_bounded(
    cas_dir: &Path,
    busy_budget: Duration,
) -> Result<ReminderExpiryOutcome> {
    let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
    let conn = match conn.try_lock() {
        Ok(conn) => conn,
        Err(TryLockError::WouldBlock) => return Ok(ReminderExpiryOutcome::DeferredBusy),
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };

    // GH #1165: never wait past the calling thread's own store wait budget.
    let busy_budget = crate::wait_budget::remaining_wait()
        .map_or(busy_budget, |left| busy_budget.min(left));
    if busy_budget.is_zero() && crate::wait_budget::wait_deadline().is_some() {
        return Ok(ReminderExpiryOutcome::DeferredBusy);
    }
    conn.busy_timeout(busy_budget)?;
    let expiry_result = expire_stale_with_conn(&conn);
    crate::shared_db::install_busy_handler(&conn)?;

    match expiry_result {
        Ok(expired) => Ok(ReminderExpiryOutcome::Expired(expired)),
        Err(StoreError::Database(ref error)) if crate::shared_db::is_busy_error(error) => {
            Ok(ReminderExpiryOutcome::DeferredBusy)
        }
        Err(error) => Err(error),
    }
}

impl ReminderStore for SqliteReminderStore {
    fn init(&self) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        conn.execute_batch(REMINDER_SCHEMA)?;
        self.migrate(&conn)?;
        Ok(())
    }

    fn create(
        &self,
        owner_id: &str,
        target_id: Option<&str>,
        message: &str,
        trigger_type: ReminderTriggerType,
        trigger_at: Option<DateTime<Utc>>,
        trigger_event: Option<&str>,
        trigger_filter: Option<&serde_json::Value>,
        ttl_secs: i64,
        session_id: Option<&str>,
    ) -> Result<i64> {
        self.create_with_scope(
            owner_id,
            target_id,
            message,
            trigger_type,
            trigger_at,
            trigger_event,
            trigger_filter,
            ttl_secs,
            session_id,
            None,
            false,
            None,
        )
    }

    fn create_with_scope(
        &self,
        owner_id: &str,
        target_id: Option<&str>,
        message: &str,
        trigger_type: ReminderTriggerType,
        trigger_at: Option<DateTime<Utc>>,
        trigger_event: Option<&str>,
        trigger_filter: Option<&serde_json::Value>,
        ttl_secs: i64,
        session_id: Option<&str>,
        origin_session_id: Option<&str>,
        cross_session: bool,
        task_id: Option<&str>,
    ) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let trigger_at_str = trigger_at.map(|dt| dt.to_rfc3339());
        let trigger_filter_str = trigger_filter.map(|f| f.to_string());
        let resolved_target = target_id.unwrap_or(owner_id);
        let session_id = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let origin_session_id = origin_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let task_id = task_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // GH #2218: admission retries a foreign write lock on the pooled
        // budget (releasing the process mutex between attempts) instead of
        // failing after one busy window. The INSERT runs once, inside the
        // opened transaction, so a retry can never duplicate the reminder.
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            tx.execute(
                "INSERT INTO reminders (supervisor_id, message, trigger_type, trigger_at, trigger_event, trigger_filter, ttl_secs, created_at, target_id, session_id, origin_session_id, cross_session, task_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    owner_id,
                    message,
                    trigger_type.to_string(),
                    trigger_at_str,
                    trigger_event,
                    trigger_filter_str,
                    ttl_secs,
                    now,
                    resolved_target,
                    session_id,
                    origin_session_id,
                    cross_session,
                    task_id,
                ],
            )?;
            let id = tx.last_insert_rowid();
            if has_agents_table(tx)? {
                tx.execute(RECORD_SUPERVISOR_SCOPE_SQL, [id])?;
            }
            Ok(id)
        })
    }

    fn list_pending(&self, owner_id: &str) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE supervisor_id = ? AND status = 'pending' ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![owner_id], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn list_pending_for_target(&self, target_id: &str) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE target_id = ? AND status = 'pending' ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![target_id], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn list_all_pending(&self) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE status = 'pending' ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map([], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn list_for_task(&self, task_id: &str) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!("SELECT {} FROM reminders WHERE task_id = ? ORDER BY id", Self::SELECT_COLUMNS);
        let mut stmt = conn.prepare_cached(&sql)?;
        Ok(stmt.query_map(params![task_id], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn list_recently_fired(&self, within_secs: i64) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let cutoff = (Utc::now() - chrono::Duration::seconds(within_secs)).to_rfc3339();
        let sql = format!(
            "SELECT {} FROM reminders WHERE status = 'fired' AND fired_at >= ? ORDER BY fired_at DESC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![cutoff], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn list_recently_ended(&self, agent_id: &str, within_secs: i64) -> Result<Vec<Reminder>> {
        self.list_recently_ended_at(agent_id, within_secs, Utc::now())
    }

    fn get_due_time_reminders(&self) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now().to_rfc3339();
        let sql = format!(
            "SELECT {} FROM reminders WHERE trigger_type = 'time' AND status = 'pending' AND trigger_at <= ? ORDER BY trigger_at ASC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![now], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn get_event_reminders(&self, event_type: &str) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE trigger_type = 'event' AND status = 'pending' AND trigger_event = ? ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![event_type], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(reminders)
    }

    fn mark_fired(&self, id: i64, fired_event: Option<&serde_json::Value>) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let event_str = fired_event.map(|e| e.to_string());
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            // Competing daemons can claim different rows for the same target.
            // Compare the observed run/attempt pairs independent of list order.
            // A new attempt must still wake, even at the same commit.
            if fired_event.is_some_and(|event| event["event_type"] == "ci_completed")
                && tx.execute(
                    "UPDATE reminders AS pending
                     SET status = 'cancelled', cancelled_at = ?1, fired_event = ?2
                     WHERE id = ?3 AND status = 'pending' AND EXISTS (
                         SELECT 1 FROM reminders AS prior
                         WHERE prior.status = 'fired' AND prior.trigger_event = 'ci_completed'
                           AND coalesce(prior.target_id, prior.supervisor_id)
                               = coalesce(pending.target_id, pending.supervisor_id)
                           AND json_extract(prior.fired_event, '$.data.sha') = json_extract(?2, '$.data.sha')
                           AND json_extract(prior.fired_event, '$.data.workflow') IS json_extract(?2, '$.data.workflow')
                           AND NOT EXISTS (
                               SELECT json_extract(value, '$.id'), json_extract(value, '$.attempt')
                               FROM json_each(?2, '$.data.runs')
                               EXCEPT
                               SELECT json_extract(value, '$.id'), json_extract(value, '$.attempt')
                               FROM json_each(prior.fired_event, '$.data.runs')
                           )
                     )",
                    params![now, event_str, id],
                )? != 0
            {
                return Ok(false);
            }
            let rows = tx.execute(
                "UPDATE reminders SET status = 'fired', fired_at = ?, fired_event = ? WHERE id = ? AND status = 'pending'",
                params![now, event_str, id],
            )?;
            if rows == 0 {
                return Err(StoreError::NotFound(format!(
                    "Reminder not found or not pending: {id}"
                )));
            }
            Ok(true)
        })
    }

    fn cancel(&self, id: i64, owner_id: &str) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now().to_rfc3339();

        let rows = conn.execute(
            "UPDATE reminders SET status = 'cancelled', cancelled_at = ? WHERE id = ? AND supervisor_id = ? AND status IN ('pending', 'suspended')",
            params![now, id, owner_id],
        )?;

        if rows == 0 {
            return Err(StoreError::NotFound(format!(
                "Reminder not found, not pending, or not owned by this agent: {id}"
            )));
        }

        Ok(())
    }

    fn cancel_for_agent(&self, id: i64, agent_id: &str) -> Result<()> {
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            let allowed: bool =
                tx.query_row(AGENT_MAY_CANCEL_SQL, params![id, agent_id], |row| row.get(0))?;
            if !allowed
                || tx.execute(
                    "UPDATE reminders SET status = 'cancelled', cancelled_at = ?1 \
                     WHERE id = ?2 AND status IN ('pending', 'suspended')",
                    params![Utc::now().to_rfc3339(), id],
                )? == 0
            {
                return Err(StoreError::NotFound(format!(
                    "Reminder not found, not pending, or not cancellable by this agent: {id}"
                )));
            }
            Ok(())
        })
    }

    fn suspend_pending_for_target(&self, target_id: &str) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now().to_rfc3339();
        let rows = conn.execute(
            "UPDATE reminders SET status = 'suspended', suspended_at = ?1 \
             WHERE status = 'pending' AND (target_id = ?2 OR (target_id IS NULL AND supervisor_id = ?2))",
            params![now, target_id],
        )?;
        Ok(rows)
    }

    fn list_suspended(&self, agent_id: Option<&str>) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE status = 'suspended' \
             AND (?1 IS NULL OR supervisor_id = ?1 OR target_id = ?1) ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![agent_id], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(reminders)
    }

    fn get_suspended_event_reminders(&self, event_type: &str) -> Result<Vec<Reminder>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let sql = format!(
            "SELECT {} FROM reminders WHERE trigger_type = 'event' AND status = 'suspended' \
             AND trigger_event = ? AND fired_event IS NULL ORDER BY created_at ASC",
            Self::SELECT_COLUMNS
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let reminders = stmt
            .query_map(params![event_type], Self::reminder_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(reminders)
    }

    fn catch_suspended_event(&self, id: i64, event: &serde_json::Value) -> Result<bool> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let rows = conn.execute(
            "UPDATE reminders SET fired_event = ?1 \
             WHERE id = ?2 AND status = 'suspended' AND fired_event IS NULL",
            params![event.to_string(), id],
        )?;
        Ok(rows > 0)
    }

    fn resume_suspended_for_target(&self, target_id: &str) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now();
        let tx = conn.unchecked_transaction()?;
        let rows: Vec<(i64, String, Option<String>, String, bool, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, trigger_type, trigger_at, created_at, fired_event IS NOT NULL, suspended_at \
                 FROM reminders WHERE status = 'suspended' \
                 AND (target_id = ?1 OR (target_id IS NULL AND supervisor_id = ?1))",
            )?;
            stmt.query_map(params![target_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        for (id, trigger_type, trigger_at, created_at, caught, suspended_at) in &rows {
            let due_during_hold = trigger_at
                .as_deref()
                .and_then(Self::parse_datetime)
                .is_some_and(|at| at <= now);
            let (trigger_type, trigger_at, created_at) = if *caught || (trigger_type == "time" && due_during_hold) {
                // Fire on the next scan, with a fresh TTL grace window.
                ("time".to_string(), Some(now.to_rfc3339()), created_at.clone())
            } else if trigger_type == "event" {
                // The hold must not use up an event reminder's TTL.
                let held = suspended_at
                    .as_deref()
                    .and_then(Self::parse_datetime)
                    .map_or(chrono::Duration::zero(), |at| (now - at).max(chrono::Duration::zero()));
                let shifted = Self::parse_datetime(created_at)
                    .map_or_else(|| created_at.clone(), |at| (at + held).to_rfc3339());
                (trigger_type.clone(), trigger_at.clone(), shifted)
            } else {
                (trigger_type.clone(), trigger_at.clone(), created_at.clone())
            };
            tx.execute(
                "UPDATE reminders SET status = 'pending', suspended_at = NULL, \
                 trigger_type = ?1, trigger_at = ?2, created_at = ?3 WHERE id = ?4",
                params![trigger_type, trigger_at, created_at, id],
            )?;
        }
        tx.commit()?;
        Ok(rows.len())
    }

    fn cancel_pending_for_origin_session(&self, origin_session_id: &str) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now().to_rfc3339();
        let rows = conn.execute(
            "UPDATE reminders SET status = 'cancelled', cancelled_at = ?1 \
             WHERE status IN ('pending', 'suspended') AND origin_session_id = ?2 \
             AND COALESCE(cross_session, 0) = 0",
            params![now, origin_session_id],
        )?;
        Ok(rows)
    }

    fn cancel_pending_for_task(&self, task_id: &str) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let now = Utc::now().to_rfc3339();
        let rows = conn.execute(
            "UPDATE reminders SET status = 'cancelled', cancelled_at = ?1 \
             WHERE status IN ('pending', 'suspended') AND task_id = ?2 \
             AND (COALESCE(cross_session, 0) = 0 OR CASE WHEN json_valid(trigger_filter) \
             THEN json_type(trigger_filter, '$.delivery_wake') = 'true' ELSE 0 END)",
            params![now, task_id],
        )?;
        Ok(rows)
    }

    fn expire_stale(&self) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        expire_stale_with_conn(&conn)
    }

    fn expire(&self, id: i64) -> Result<bool> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let rows = conn.execute(
            "UPDATE reminders SET status = 'expired' WHERE id = ? AND status = 'pending'",
            params![id],
        )?;
        Ok(rows > 0)
    }

    fn prune(&self, older_than_days: i64) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let cutoff = (Utc::now() - chrono::Duration::days(older_than_days)).to_rfc3339();

        let rows = conn.execute(
            "DELETE FROM reminders WHERE status NOT IN ('pending', 'suspended') AND created_at < ?",
            params![cutoff],
        )?;

        Ok(rows)
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, SqliteReminderStore) {
        let temp = TempDir::new().unwrap();
        let store = SqliteReminderStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    #[test]
    fn test_create_time_reminder() {
        let (_temp, store) = create_test_store();

        let fire_at = Utc::now() + chrono::Duration::seconds(300);
        let id = store
            .create(
                "supervisor-1",
                None,
                "Check worker-3 progress",
                ReminderTriggerType::Time,
                Some(fire_at),
                None,
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        assert!(id > 0);

        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].message, "Check worker-3 progress");
        assert_eq!(pending[0].trigger_type, ReminderTriggerType::Time);
        assert!(pending[0].trigger_at.is_some());
        // Self-reminder: target defaults to owner
        assert_eq!(pending[0].owner_id, "supervisor-1");
        assert_eq!(pending[0].target_id, "supervisor-1");
    }

    /// GH #2218: a task-bound reminder requested while another factory
    /// connection holds the write lock longer than one busy window is
    /// admitted exactly once after the lock clears; a lock held through the
    /// whole retry budget is refused and leaves no row.
    #[test]
    fn task_bound_create_outlasts_one_busy_window_and_refuses_on_exhaustion() {
        let (temp, store) = create_test_store();
        let create = |store: &SqliteReminderStore| {
            store.create_with_scope(
                "worker-1", None, "check the package run", ReminderTriggerType::Time,
                Some(Utc::now() + chrono::Duration::seconds(90)), None, None, 3600,
                None, Some("session-1"), false, Some("cas-c17f"),
            )
        };
        // One busy window shorter than the foreign writer's hold.
        store.conn.lock().unwrap().busy_timeout(Duration::from_millis(20)).unwrap();
        let holder = Connection::open(temp.path().join("cas.db")).unwrap();
        holder.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;").unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            holder.execute_batch("COMMIT").unwrap();
            holder
        });
        create(&store).expect("transient contention must not lose the reminder");
        let holder = releaser.join().unwrap();
        assert_eq!(store.list_for_task("cas-c17f").unwrap().len(), 1);

        crate::shared_db::set_pooled_write_budget_for_tests(Duration::from_millis(200));
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();
        create(&store).expect_err("a lock held through the budget must be refused");
        holder.execute_batch("COMMIT").unwrap();
        assert_eq!(store.list_for_task("cas-c17f").unwrap().len(), 1, "no row on refusal");
    }

    /// GH #1208: a durable (TTL 0) event reminder can be expired by id; an
    /// already-ended row is left alone.
    #[test]
    fn expire_by_id_ends_only_the_pending_row() {
        let (_temp, store) = create_test_store();
        let create = |message: &str| {
            store
                .create(
                    "supervisor-1",
                    None,
                    message,
                    ReminderTriggerType::Event,
                    None,
                    Some("branch_contained_in"),
                    None,
                    0,
                    None,
                )
                .unwrap()
        };
        let stale = create("stale wake");
        let kept = create("kept wake");

        assert!(store.expire(stale).unwrap());
        assert!(!store.expire(stale).unwrap(), "an ended row stays ended");
        let pending = store.get_event_reminders("branch_contained_in").unwrap();
        assert_eq!(pending.iter().map(|r| r.id).collect::<Vec<_>>(), vec![kept]);
        let ended = store.list_recently_ended("supervisor-1", 60).unwrap();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].status, ReminderStatus::Expired);
    }

    /// cas-f08d (GH #147): the delivery wire format is a contract between the
    /// daemon that writes it and `worker_status`, which reads it to tell a
    /// reminder a worker already acted on from mail it never woke for. Writing
    /// and parsing must agree for every shape the daemon can produce.
    #[test]
    fn reminder_delivery_format_and_parse_round_trip() {
        let timed = format_reminder_delivery(44, "check CI again", None);
        assert_eq!(timed, "Reminder #44: check CI again");
        assert_eq!(parse_reminder_delivery_id(&timed), Some(44));

        let evented = format_reminder_delivery(7, "review the merge", Some("task cas-1 completed"));
        assert_eq!(
            evented,
            "Reminder #7: review the merge (triggered by: task cas-1 completed)"
        );
        assert_eq!(parse_reminder_delivery_id(&evented), Some(7));
    }

    #[test]
    fn cross_session_delivery_includes_origin_and_created_at() {
        let (_temp, store) = create_test_store();
        let id = store
            .create_with_scope(
                "supervisor-1",
                None,
                "check the landing train",
                ReminderTriggerType::Time,
                Some(Utc::now() + chrono::Duration::minutes(5)),
                None,
                None,
                3600,
                Some("factory-a"),
                Some("origin-session"),
                true,
                None,
            )
            .unwrap();
        let reminder = store.list_pending("supervisor-1").unwrap().pop().unwrap();
        assert_eq!(reminder.id, id);
        let delivery = format_cross_session_reminder_delivery(&reminder, None, None);

        assert!(delivery.contains("origin-session"));
        assert!(delivery.contains(&reminder.created_at.to_rfc3339()));
        assert_eq!(parse_reminder_delivery_id(&delivery), Some(id));
    }

    #[test]
    fn cancelling_creator_session_keeps_only_cross_session_opt_in() {
        let (_temp, store) = create_test_store();
        for cross_session in [false, true] {
            store
                .create_with_scope(
                    "supervisor-1",
                    None,
                    "session boundary test",
                    ReminderTriggerType::Time,
                    Some(Utc::now() + chrono::Duration::minutes(5)),
                    None,
                    None,
                    3600,
                    Some("factory-a"),
                    Some("origin-session"),
                    cross_session,
                    None,
                )
                .unwrap();
        }

        assert_eq!(
            store
                .cancel_pending_for_origin_session("origin-session")
                .unwrap(),
            1
        );
        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].cross_session);
        assert_eq!(
            pending[0].origin_session_id.as_deref(),
            Some("origin-session")
        );
    }

    #[test]
    fn closing_task_quarantines_default_reminders_but_keeps_explicit_opt_in() {
        let (_temp, store) = create_test_store();
        for cross_session in [false, true] {
            store
                .create_with_scope(
                    "worker-1",
                    None,
                    "recheck discarded draft",
                    ReminderTriggerType::Time,
                    Some(Utc::now() + chrono::Duration::minutes(5)),
                    None,
                    None,
                    3600,
                    Some("factory-a"),
                    Some("worker-session"),
                    cross_session,
                    Some("cas-issue-276"),
                )
                .unwrap();
        }

        store.create_with_scope("supervisor-1", None, "automatic delivery phase", ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"delivery_wake": true})),
            0, Some("factory-a"), None, true, Some("cas-issue-276")).unwrap();
        assert_eq!(store.cancel_pending_for_task("cas-issue-276").unwrap(), 2);
        let pending = store.list_pending("worker-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].cross_session);
        assert_eq!(pending[0].task_id.as_deref(), Some("cas-issue-276"));
        let history = store.list_for_task("cas-issue-276").unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history.iter().filter(|row| row.status == ReminderStatus::Cancelled).count(), 2);
        store.mark_fired(pending[0].id, None).unwrap();
        let reopened = SqliteReminderStore::open(_temp.path()).unwrap();
        assert_eq!(reopened.list_for_task("cas-issue-276").unwrap().iter()
            .filter(|row| row.status == ReminderStatus::Fired).count(), 1);
        assert!(reopened.list_for_task("cas-other").unwrap().is_empty());

        let delivery = format_reminder_delivery_with_provenance(&pending[0], None, Some("closed"));
        assert!(
            delivery.contains("cas-issue-276") && delivery.contains("closed"),
            "delivery must make closed task staleness visible: {delivery}"
        );
    }

    /// Ordinary mail must never parse as a delivery: mistaking a supervisor's
    /// message for a reminder the worker already handled would discount real
    /// unread work and silence a genuine wedge.
    #[test]
    fn ordinary_mail_is_not_parsed_as_a_reminder_delivery() {
        assert_eq!(
            parse_reminder_delivery_id("Reminder: stop polling and close the task"),
            None
        );
        assert_eq!(parse_reminder_delivery_id("Reminder #abc: malformed"), None);
        assert_eq!(
            parse_reminder_delivery_id("Reminder #12 without a colon"),
            None
        );
        assert_eq!(
            parse_reminder_delivery_id("Please set a Reminder #44: for the CI run"),
            None
        );
    }

    #[test]
    fn test_create_targeted_reminder() {
        let (_temp, store) = create_test_store();

        let fire_at = Utc::now() + chrono::Duration::seconds(60);
        let id = store
            .create(
                "supervisor-1",
                Some("worker-fox"),
                "Sync your branch",
                ReminderTriggerType::Time,
                Some(fire_at),
                None,
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        assert!(id > 0);

        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].owner_id, "supervisor-1");
        assert_eq!(pending[0].target_id, "worker-fox");
        assert_eq!(pending[0].message, "Sync your branch");
    }

    #[test]
    fn test_create_event_reminder() {
        let (_temp, store) = create_test_store();

        let filter = serde_json::json!({"task_id": "cas-a1b2"});
        let id = store
            .create(
                "supervisor-1",
                None,
                "Review task output",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                Some(&filter),
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        assert!(id > 0);

        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].trigger_event.as_deref(), Some("task_completed"));
        assert_eq!(
            pending[0].trigger_filter,
            Some(serde_json::json!({"task_id": "cas-a1b2"}))
        );
    }

    #[test]
    fn test_get_due_time_reminders() {
        let (_temp, store) = create_test_store();

        // Create a reminder that is already due (fire_at in the past)
        let past = Utc::now() - chrono::Duration::seconds(10);
        store
            .create(
                "supervisor-1",
                None,
                "Past reminder",
                ReminderTriggerType::Time,
                Some(past),
                None,
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        // Create a reminder that is not yet due (fire_at in the future)
        let future = Utc::now() + chrono::Duration::seconds(300);
        store
            .create(
                "supervisor-1",
                None,
                "Future reminder",
                ReminderTriggerType::Time,
                Some(future),
                None,
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        let due = store.get_due_time_reminders().unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].message, "Past reminder");
    }

    #[test]
    fn test_get_event_reminders() {
        let (_temp, store) = create_test_store();

        store
            .create(
                "supervisor-1",
                None,
                "On task complete",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        store
            .create(
                "supervisor-1",
                None,
                "On worker idle",
                ReminderTriggerType::Event,
                None,
                Some("worker_idle"),
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        let reminders = store.get_event_reminders("task_completed").unwrap();
        assert_eq!(reminders.len(), 1);
        assert_eq!(reminders[0].message, "On task complete");

        let reminders = store.get_event_reminders("worker_idle").unwrap();
        assert_eq!(reminders.len(), 1);
        assert_eq!(reminders[0].message, "On worker idle");

        let reminders = store.get_event_reminders("epic_completed").unwrap();
        assert!(reminders.is_empty());
    }

    #[test]
    fn test_mark_fired() {
        let (_temp, store) = create_test_store();

        let past = Utc::now() - chrono::Duration::seconds(10);
        let id = store
            .create(
                "supervisor-1",
                None,
                "Fire me",
                ReminderTriggerType::Time,
                Some(past),
                None,
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        let event = serde_json::json!({
            "event_type": "task_completed",
            "data": {"task_id": "cas-123", "worker": "swift-fox"},
            "description": "swift-fox completed task cas-123",
        });
        store.mark_fired(id, Some(&event)).unwrap();

        // Should no longer appear in pending
        let pending = store.list_pending("supervisor-1").unwrap();
        assert!(pending.is_empty());

        // Should no longer appear in due
        let due = store.get_due_time_reminders().unwrap();
        assert!(due.is_empty());

        // Fired event should be persisted in recently fired list
        let fired = store.list_recently_fired(60).unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(
            fired[0].fired_event.as_ref().unwrap()["event_type"],
            "task_completed"
        );

        // Double-fire should fail
        assert!(store.mark_fired(id, None).is_err());
    }

    #[test]
    fn test_cancel() {
        let (_temp, store) = create_test_store();

        let id = store
            .create(
                "supervisor-1",
                None,
                "Cancel me",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        // Cancel by wrong owner should fail
        assert!(store.cancel(id, "supervisor-2").is_err());

        // Cancel by correct owner should succeed
        store.cancel(id, "supervisor-1").unwrap();

        let pending = store.list_pending("supervisor-1").unwrap();
        assert!(pending.is_empty());

        // Double-cancel should fail
        assert!(store.cancel(id, "supervisor-1").is_err());

        use crate::AgentStore;
        use cas_types::{Agent, AgentRole};
        let (supervisor, gopher) = (AgentRole::Supervisor, "golden-gopher-64");
        for first_claimer in [Some(("other-factory", "other-supervisor")), Some(("factory", "renamed")), None] {
            let (temp, store) = create_test_store();
            let agents = crate::SqliteAgentStore::open(temp.path()).unwrap();
            agents.init().unwrap();
            let register = |id: &str, name: &str, role: AgentRole, factory: &str, machine: &str| {
                let mut agent = Agent::new_with_role(id.into(), name.into(), role);
                agent.machine_id = Some(machine.into());
                agent.factory_session = Some(factory.into());
                agents.register(&agent).unwrap();
                agent
            };
            let due = |owner: &str, factory: Option<&str>| {
                store
                    .create_with_scope(owner, None, "stale wake", ReminderTriggerType::Time,
                        Some(Utc::now() - chrono::Duration::minutes(1)), None, None, 3600,
                        factory, Some(owner), false, None)
                    .unwrap()
            };
            let fires = |id| store.get_due_time_reminders().unwrap().iter().any(|r| r.id == id);
            register("incumbent", "incumbent", supervisor, "factory", "host");
            register("session-a", gopher, supervisor, "factory", "host");
            let (scoped, chained, legacy, own) = (due("session-a", Some("factory")),
                due("session-a", Some("factory")), due("session-a", None), due("session-a", Some("factory")));
            store.cancel_for_agent(own, "session-a").unwrap();
            agents.graceful_shutdown("session-a").unwrap();
            assert!(store.cancel_for_agent(scoped, "incumbent").is_err(), "an older incumbent outlives A");
            if let Some((factory, name)) = first_claimer {
                let claimer = register("claimer", name, supervisor, factory, "host");
                for handoff in agents.claim_supervisor_handoffs(&claimer).unwrap() {
                    agents.mark_supervisor_handoff_queued(&handoff.id, &claimer).unwrap();
                }
                let unlinked = register("session-b", gopher, supervisor, "factory", "host");
                assert!(agents.claim_supervisor_handoffs(&unlinked).unwrap().is_empty());
                for caller in ["claimer", "session-b"] {
                    assert!(store.cancel_for_agent(scoped, caller).is_err(), "{caller} after {name} claimed A");
                }
                assert!(fires(scoped));
                continue;
            }
            register("elsewhere", gopher, supervisor, "factory", "other-host");
            register("worker", "worker", AgentRole::Worker, "factory", "host");
            for caller in ["elsewhere", "worker"] {
                assert!(store.cancel_for_agent(scoped, caller).is_err(), "{caller}");
            }
            for factory in ["other-factory", "factory"] {
                let mut reused = Agent::new_with_role("session-a".into(), "reused-id".into(), supervisor);
                (reused.machine_id, reused.factory_session) = (Some("host".into()), Some(factory.into()));
                reused.cc_session_id = Some(format!("harness-{factory}"));
                agents.register(&reused).unwrap();
                assert!(store.cancel_for_agent(scoped, "session-a").is_err(), "reused ID in {factory}");
            }
            let successor = register("session-b", gopher, supervisor, "factory", "host");
            let claimed = agents.claim_supervisor_handoffs(&successor).unwrap();
            assert_eq!(claimed.len(), 1);
            assert!(store.cancel_for_agent(legacy, "session-b").is_err(), "an unscoped row has no successor");
            assert!(fires(scoped));
            store.cancel_for_agent(scoped, "session-b").unwrap();
            assert!(!fires(scoped), "a cancelled reminder never fires");
            agents.mark_supervisor_handoff_queued(&claimed[0].id, &successor).unwrap();
            agents.graceful_shutdown("session-b").unwrap();
            let next = register("session-c", gopher, supervisor, "factory", "host");
            assert_eq!(agents.claim_supervisor_handoffs(&next).unwrap().len(), 1);
            store.cancel_for_agent(chained, "session-c").unwrap();
            assert!(!fires(chained));
            store.cancel(legacy, "session-a").unwrap();
        }
    }

    #[test]
    fn test_expire_stale() {
        let (_temp, store) = create_test_store();

        // Overdue with a very short TTL (1 second): the grace window after
        // its due time runs out without delivery.
        let future = Utc::now() + chrono::Duration::seconds(9999);
        let overdue = Utc::now() - chrono::Duration::seconds(10);
        store
            .create(
                "supervisor-1",
                None,
                "Will expire",
                ReminderTriggerType::Time,
                Some(overdue),
                None,
                None,
                1,    // 1 second TTL
                None, // session_id cas-fcd4
            )
            .unwrap();

        // Create with long TTL
        store
            .create(
                "supervisor-1",
                None,
                "Will not expire",
                ReminderTriggerType::Time,
                Some(future),
                None,
                None,
                99999,
                None, // session_id cas-fcd4
            )
            .unwrap();


        let expired = store.expire_stale().unwrap();
        assert_eq!(expired, 1);

        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].message, "Will not expire");
    }

    /// cas-73b89: a worker hold suspends the worker's reminders instead of
    /// cancelling them, and release re-arms each one: a time that came, or an
    /// event that arrived, during the hold is due at once; an event reminder
    /// still waiting gets the hold's length back on its TTL.
    #[test]
    fn worker_hold_suspends_reminders_and_release_rearms_them() {
        let (_temp, store) = create_test_store();
        let time = |message, at, ttl| {
            store
                .create("worker-1", None, message, ReminderTriggerType::Time, Some(at), None, None, ttl, None)
                .unwrap()
        };
        let event = |message| {
            store
                .create("worker-1", None, message, ReminderTriggerType::Event, None, Some("task_completed"), None, 3600, None)
                .unwrap()
        };
        let came_during_hold = time("time came", Utc::now() - chrono::Duration::seconds(120), 60);
        let caught = event("event came");
        let waiting = event("still waiting");
        let other = store
            .create("worker-2", None, "not held", ReminderTriggerType::Event, None, Some("task_completed"), None, 3600, None)
            .unwrap();

        assert_eq!(store.suspend_pending_for_target("worker-1").unwrap(), 3);
        assert!(store.get_due_time_reminders().unwrap().is_empty());
        assert_eq!(store.expire_stale().unwrap(), 0, "a suspended reminder never expires");
        let suspended: Vec<i64> = store
            .get_suspended_event_reminders("task_completed")
            .unwrap()
            .iter()
            .map(|reminder| reminder.id)
            .collect();
        assert_eq!(suspended, vec![caught, waiting]);
        let completed = serde_json::json!({"event_type": "task_completed", "description": "cas-1 done"});
        assert!(store.catch_suspended_event(caught, &completed).unwrap());
        // A two-hour hold would have used up the waiting reminder's TTL.
        let two_hours_ago = (Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE reminders SET created_at = ?1, suspended_at = ?1 WHERE id = ?2",
                params![two_hours_ago, waiting],
            )
            .unwrap();

        assert_eq!(store.resume_suspended_for_target("worker-1").unwrap(), 3);
        assert_eq!(store.expire_stale().unwrap(), 0);
        let mut due: Vec<(i64, Option<serde_json::Value>)> = store
            .get_due_time_reminders()
            .unwrap()
            .into_iter()
            .map(|reminder| (reminder.id, reminder.fired_event))
            .collect();
        due.sort_by_key(|(id, _)| *id);
        assert_eq!(due, vec![(came_during_hold, None), (caught, Some(completed))]);
        let mut waiting_events: Vec<i64> = store
            .get_event_reminders("task_completed")
            .unwrap()
            .iter()
            .map(|reminder| reminder.id)
            .collect();
        waiting_events.sort();
        assert_eq!(waiting_events, vec![waiting, other]);
    }

    /// cas-57c1 (GH #984): a delay longer than the TTL still fires. The TTL
    /// is the grace window after the due time, not a lifetime from creation.
    #[test]
    fn time_reminder_with_delay_beyond_its_ttl_stays_pending_until_due() {
        let (_temp, store) = create_test_store();
        let due = Utc::now() + chrono::Duration::seconds(24_900);
        let id = store
            .create(
                "supervisor-1",
                None,
                "overnight checkpoint",
                ReminderTriggerType::Time,
                Some(due),
                None,
                None,
                3600,
                None,
            )
            .unwrap();
        // Created 11h ago, due 1s ago: long past created_at + TTL, but not
        // past due + TTL, so it must still be pending and due.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE reminders SET created_at = ?, trigger_at = ? WHERE id = ?",
                params![
                    (Utc::now() - chrono::Duration::hours(11)).to_rfc3339(),
                    (Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
                    id
                ],
            )
            .unwrap();
        }

        assert_eq!(store.expire_stale().unwrap(), 0);
        let due_now = store.get_due_time_reminders().unwrap();
        assert_eq!(due_now.len(), 1);
        assert_eq!(due_now[0].id, id);
    }

    /// An event reminder's TTL still counts from creation.
    #[test]
    fn event_reminder_ttl_counts_from_creation() {
        let (_temp, store) = create_test_store();
        let id = store
            .create(
                "supervisor-1",
                None,
                "wait for completion",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                60,
                None,
            )
            .unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE reminders SET created_at = ? WHERE id = ?",
                params![(Utc::now() - chrono::Duration::hours(1)).to_rfc3339(), id],
            )
            .unwrap();
        assert_eq!(store.expire_stale().unwrap(), 1);
    }

    #[test]
    fn recently_ended_lists_expired_and_cancelled_for_owner_or_target() {
        let (_temp, store) = create_test_store();
        let overdue = Utc::now() - chrono::Duration::seconds(10);
        let expired = store
            .create(
                "supervisor-1",
                None,
                "stale",
                ReminderTriggerType::Time,
                Some(overdue),
                None,
                None,
                1,
                None,
            )
            .unwrap();
        let cancelled = store
            .create(
                "supervisor-1",
                Some("worker-1"),
                "for the worker",
                ReminderTriggerType::Time,
                Some(Utc::now() + chrono::Duration::hours(1)),
                None,
                None,
                3600,
                None,
            )
            .unwrap();
        let pending = store
            .create(
                "supervisor-1",
                None,
                "still pending",
                ReminderTriggerType::Time,
                Some(Utc::now() + chrono::Duration::hours(1)),
                None,
                None,
                3600,
                None,
            )
            .unwrap();
        assert_eq!(store.expire_stale().unwrap(), 1);
        store.cancel(cancelled, "supervisor-1").unwrap();

        let ids = |agent: &str| -> Vec<i64> {
            store
                .list_recently_ended(agent, 86_400)
                .unwrap()
                .into_iter()
                .map(|reminder| reminder.id)
                .collect()
        };
        assert_eq!(ids("supervisor-1"), vec![cancelled, expired]);
        assert_eq!(ids("worker-1"), vec![cancelled]);
        assert!(!ids("supervisor-1").contains(&pending));
    }

    #[test]
    fn zero_ttl_reminder_survives_stale_expiry() {
        let (_temp, store) = create_test_store();
        let id = store
            .create(
                "supervisor-1",
                None,
                "wait for branch to land",
                ReminderTriggerType::Event,
                None,
                Some("branch_contained_in"),
                Some(&serde_json::json!({
                    "commit": "abc123",
                    "target_branch": "main"
                })),
                0,
                Some("old-factory-session"),
            )
            .unwrap();
        // Make the row older than any finite TTL. Zero must remain pending.
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE reminders SET created_at = ? WHERE id = ?",
                params![(Utc::now() - chrono::Duration::days(30)).to_rfc3339(), id],
            )
            .unwrap();

        assert_eq!(store.expire_stale().unwrap(), 0);
        let pending = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].ttl_secs, 0);
    }

    #[test]
    fn bounded_expiry_defers_busy_within_budget_and_restores_default_timeout() {
        let (temp, store) = create_test_store();

        let local_guard = store.conn.lock().unwrap();
        let local_started = std::time::Instant::now();
        assert_eq!(
            expire_stale_bounded(temp.path(), Duration::from_millis(50)).unwrap(),
            ReminderExpiryOutcome::DeferredBusy
        );
        // GH #92: this bound only discriminates "deferred promptly" from
        // "inherited the shared 5s SQLITE_BUSY_TIMEOUT". Keep it far below 5s
        // but wide enough that a scheduler stall on a saturated test host
        // cannot fail a correct run.
        assert!(
            local_started.elapsed() < Duration::from_millis(2000),
            "in-process connection contention must defer without waiting"
        );
        drop(local_guard);

        let blocker = Connection::open(temp.path().join("cas.db")).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

        let busy_budget = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let outcome = expire_stale_bounded(temp.path(), busy_budget).unwrap();
        let elapsed = started.elapsed();

        assert_eq!(outcome, ReminderExpiryOutcome::DeferredBusy);
        // GH #92: same discrimination as above — 50ms budget vs the 5s shared
        // timeout. 2s tolerates load-induced stalls while still proving the
        // budget was not inherited.
        assert!(
            elapsed < Duration::from_millis(2000),
            "50ms SQLite budget must not inherit the shared 5s timeout; elapsed={elapsed:?}"
        );

        blocker.execute_batch("ROLLBACK").unwrap();
        assert!(matches!(
            expire_stale_bounded(temp.path(), busy_budget).unwrap(),
            ReminderExpiryOutcome::Expired(_)
        ));

        // The pooled connection's normal busy handler is back (GH #1165: a
        // budget-aware handler, so `PRAGMA busy_timeout` reads 0): a write
        // waits out a short foreign lock instead of failing at once.
        let blocker = Connection::open(temp.path().join("cas.db")).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            blocker.execute_batch("ROLLBACK").unwrap();
        });
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("BEGIN IMMEDIATE; COMMIT;")
            .unwrap();
        release.join().unwrap();
    }

    #[test]
    fn test_owner_scoping() {
        let (_temp, store) = create_test_store();

        store
            .create(
                "supervisor-1",
                None,
                "For sup 1",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        store
            .create(
                "supervisor-2",
                None,
                "For sup 2",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                None, // session_id cas-fcd4
            )
            .unwrap();

        let pending1 = store.list_pending("supervisor-1").unwrap();
        assert_eq!(pending1.len(), 1);
        assert_eq!(pending1[0].message, "For sup 1");

        let pending2 = store.list_pending("supervisor-2").unwrap();
        assert_eq!(pending2.len(), 1);
        assert_eq!(pending2[0].message, "For sup 2");

        // get_event_reminders returns all owners (daemon processes all)
        let all = store.get_event_reminders("task_completed").unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_session_id_persisted_on_create() {
        let (_temp, store) = create_test_store();
        let id = store
            .create(
                "sup-a",
                None,
                "session scoped",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                Some("factory-session-a"),
            )
            .unwrap();
        assert!(id > 0);
        let pending = store.list_pending("sup-a").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].session_id.as_deref(), Some("factory-session-a"));
    }

    #[test]
    fn test_session_id_empty_stored_as_none() {
        let (_temp, store) = create_test_store();
        store
            .create(
                "sup-a",
                None,
                "blank session",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                Some("   "),
            )
            .unwrap();
        let pending = store.list_pending("sup-a").unwrap();
        assert_eq!(pending[0].session_id, None);
    }

    #[test]
    fn test_event_reminders_from_two_sessions_both_listed() {
        // Store returns both; session filter is applied at fire time (daemon).
        let (_temp, store) = create_test_store();
        store
            .create(
                "sup-a",
                None,
                "from A",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                Some("session-a"),
            )
            .unwrap();
        store
            .create(
                "sup-b",
                None,
                "from B",
                ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                None,
                3600,
                Some("session-b"),
            )
            .unwrap();
        let all = store.get_event_reminders("task_completed").unwrap();
        assert_eq!(all.len(), 2);
        let sessions: Vec<_> = all.iter().filter_map(|r| r.session_id.as_deref()).collect();
        assert!(sessions.contains(&"session-a"));
        assert!(sessions.contains(&"session-b"));
    }
}
