//! Directed supervisor messages use the existing queue selection, claims and transport.
pub use crate::state_snapshot::host::{
    record_wake as record, record_wake_started as record_started, report_wakes as report,
    retain_wake_senders as retain_batch_senders, schedule_wakes as schedule,
};
use cas_project::store;
use cas_runtime::config::Config;
use cas_store::{PromptQueueStore, QueueOrigin, QueuedPrompt};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const QUIET: &str = cas_store::QUIET_MESSAGE_MARKER;
pub const DEBOUNCE_DETAIL: &str = "directed supervisor message burst debounce";

// One warning per project per minute, shared across selection job threads.
// Expired entries are removed on the next failure so retired projects do not
// accumulate in a long-lived daemon. Suppression never changes delivery.
pub const FAILURE_LOG_INTERVAL: Duration = Duration::from_secs(60);
static FAILURE_WARNINGS: LazyLock<Mutex<HashMap<PathBuf, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn warn_batching_failure(cas: &Path, error: &anyhow::Error, now: Instant) {
    let emit = {
        let mut warnings = FAILURE_WARNINGS.lock().unwrap_or_else(|error| error.into_inner());
        warnings.retain(|_, last| now.saturating_duration_since(*last) < FAILURE_LOG_INTERVAL);
        if warnings.contains_key(cas) {
            false
        } else {
            warnings.insert(cas.to_path_buf(), now);
            true
        }
    };
    if emit {
        tracing::warn!(
            target: "cas::coordination", stage = "supervisor_message_batching_failed", %error,
            "supervisor message batching unavailable; continuing normal queue delivery"
        );
    }
}

/// Conservative acknowledgement vocabulary. Any substantive word or question
/// retains the wake. Replies are not acknowledgements merely because they reply.
pub fn pure_ack(text: &str) -> bool {
    if text.contains('?') {
        return false;
    }
    let text = text.trim();
    let text = text
        .strip_prefix("[CAS reply:")
        .and_then(|s| s.split_once('\n').map(|(_, s)| s))
        .unwrap_or(text);
    let text = text.split("<cas-worker-action ").next().unwrap_or(text);
    let text = text.split(WAKING_KIND_TAG).next().unwrap_or(text);
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    !words.is_empty()
        && words.len() <= 8
        && words.iter().all(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "ack"
                    | "acknowledged"
                    | "thanks"
                    | "thank"
                    | "you"
                    | "received"
                    | "got"
                    | "it"
                    | "ok"
                    | "okay"
                    | "noted"
                    | "understood"
            )
        })
}

pub fn quiet(text: &str) -> bool {
    let text = text
        .strip_prefix("[CAS reply:")
        .and_then(|s| s.split_once('\n').map(|(_, text)| text))
        .unwrap_or(text);
    let unframed = text.strip_prefix(QUIET).unwrap_or(text).trim_start();
    if cas_types::parse_lifecycle_envelope(unframed)
        .is_some_and(|event| event.new_status == cas_types::TaskStatus::Blocked) {
        return false;
    }
    text.starts_with(QUIET) || pure_ack(text)
}

/// Identity stays on the authenticated queue origin, never the sender's source label.
pub fn sender(
    row: &QueuedPrompt, supervisor: &str, agents: &[cas_types::Agent], is_peer_copy: fn(&str) -> bool,
) -> Option<String> {
    if row.origin == Some(QueueOrigin::Daemon) && crate::cloud::peer_mailbox::train_parks::ready_wake(&row.source, &row.prompt) { return None; }
    sender_fields(&row.prompt, &row.target, row.urgent, row.origin.as_ref(), supervisor, agents, is_peer_copy)
}

fn sender_fields(
    prompt: &str, target: &str, urgent: bool, origin: Option<&QueueOrigin>,
    supervisor: &str, agents: &[cas_types::Agent], is_peer_copy: fn(&str) -> bool,
) -> Option<String> {
    if is_peer_copy(prompt) {
        return None;
    }
    if urgent || target != "supervisor" && target != supervisor {
        return None;
    }
    match origin? {
        QueueOrigin::RegisteredAgent { agent_id } => agents
            .iter()
            .find(|agent| agent.id == *agent_id && !agent.name.eq_ignore_ascii_case(supervisor))
            .filter(|agent| {
                matches!(
                    agent.role,
                    cas_types::AgentRole::Supervisor
                        | cas_types::AgentRole::Worker
                        | cas_types::AgentRole::Director
                )
            })
            .map(|agent| agent.id.clone()),
        QueueOrigin::Daemon => crate::cloud::peer_mailbox::parse_envelope(prompt)
            .map(|peer| format!("cloud:{}:{}", peer.repo, peer.sender_agent_id)),
        _ => None,
    }
}

fn wants_wake(row: &QueuedPrompt) -> bool {
    wants_wake_text(&row.prompt)
}

const WAKING_KIND_TAG: &str = "<cas-message-kind kind=\"";

/// cas-922d: carry a local sender's `kind=ask|answer` on its row. Appended,
/// so an answer that is a pure acknowledgement stays quiet.
pub fn attach_waking_kind(message: &str, kind: &str) -> String {
    format!("{message}\n{WAKING_KIND_TAG}{kind}\"/>")
}

pub fn is_ask(prompt: &str) -> bool {
    prompt.contains(&format!("{WAKING_KIND_TAG}ask\"/>"))
}

/// cas-73f7: asks, answers and blockers are the conversation itself, so the
/// sender-pair cap never holds them. It bounds status chatter only.
/// cas-922d: nor does the burst debounce delay them, and a local worker's
/// kind counts as a peer's does.
/// cas-eea8: ready handoffs and merge requests also need immediate action.
fn waking_kind(prompt: &str) -> bool {
    use crate::cloud::peer_mailbox::PeerMessageKind::{Answer, Ask, Blocker, Ready, Secret};
    prompt.contains("<cas-blocker ")
        || crate::prompt_revalidation::parse_worker_action_envelope(prompt)
            .is_some_and(|action| action.kind == crate::prompt_revalidation::WorkerActionKind::Ready)
        || crate::prompt_revalidation::parse_merge_request_envelope(prompt).is_some()
        || prompt.contains(&format!("{WAKING_KIND_TAG}ask\"/>"))
        || prompt.contains(&format!("{WAKING_KIND_TAG}answer\"/>"))
        || crate::cloud::peer_mailbox::parse_envelope(prompt)
            .is_some_and(|peer| peer.in_reply_to.is_some()
                || matches!(peer.kind, Some(Ask | Answer | Blocker | Ready | Secret)))
}

fn wants_wake_text(prompt: &str) -> bool {
    if let Some(peer) = crate::cloud::peer_mailbox::parse_envelope(prompt) {
        peer.wakes_idle()
    } else {
        !quiet(prompt)
    }
}

/// GH #2949: the wake a directed supervisor message asked for, read from the
/// stored kind, origin and markers enqueue and QueueSelect read. Status reports
/// it apart from what the daemon did and from a later hook surfacing. `None`
/// for rows classified elsewhere, such as CAS events and interrupts.
pub fn wake_request(
    row: &QueuedPrompt, supervisor: &str, agents: &[cas_types::Agent], is_peer_copy: fn(&str) -> bool,
) -> Option<String> {
    if sender(row, supervisor, agents, is_peer_copy).is_none() {
        // Retirement leaves the stored class intact. Never infer sender settings from it.
        let QueueOrigin::RegisteredAgent { agent_id } = row.origin.as_ref()? else { return None };
        let kind = row.kind.as_deref()?;
        if cas_store::delivery_class(kind) == cas_store::DeliveryClass::State
            && !row.urgent
            && (row.target == "supervisor" || row.target == supervisor)
            && !is_peer_copy(&row.prompt)
            && !agents.iter().any(|agent| agent.id == *agent_id)
        {
            return Some(format!(
                "state ({kind}): stored without a wake, sender settings unknown (registration unavailable)"
            ));
        }
        return None;
    }
    // The daemon never selects a state row; the next turn's hook shows it.
    if let Some(kind) = row.kind.as_deref()
        .filter(|kind| cas_store::delivery_class(kind) != cas_store::DeliveryClass::Wake)
    {
        return Some(format!("state ({kind}): stored without a wake; read at the recipient's next turn"));
    }
    Some(if !wants_wake(row) {
        "quiet (wake=false, kind=receipt or a pure acknowledgement): no wake; read at the recipient's next turn"
    } else if waking_kind(&row.prompt) {
        "immediate (ask, answer, blocker, ready or merge request): wakes an idle supervisor at once, past the burst debounce and sender-pair cap"
    } else {
        "debounced (directed message or actionable status): wakes an idle supervisor after the burst debounce unless the sender-pair cap holds it"
    }.into())
}

/// A daemon-local legacy hold can remove a passenger after QueueSelect.
/// Charge only the eligible sender pairs still represented in this handoff.
pub fn filter_batch_senders(
    senders: &mut Vec<String>, lead: &QueuedPrompt, passengers: &[QueuedPrompt],
    supervisor: &str, agents: &[cas_types::Agent], is_peer_copy: fn(&str) -> bool,
) {
    senders.retain(|id| std::iter::once(lead).chain(passengers).any(|row| {
        wants_wake(row) && sender(row, supervisor, agents, is_peer_copy).as_ref() == Some(id)
    }));
}

pub fn open_ledger(cas: &Path) -> anyhow::Result<Arc<Mutex<Connection>>> {
    let connection = cas_store::shared_db::open_writable(&cas.join("cas.db"))?;
    connection.busy_timeout(std::time::Duration::from_millis(50))?;
    connection.execute_batch("CREATE TABLE IF NOT EXISTS supervisor_message_wakes (
            lead_id INTEGER PRIMARY KEY, recipient TEXT NOT NULL, created_at TEXT NOT NULL,
            injected_at TEXT NOT NULL, started_at TEXT, input_tokens INTEGER, output_tokens INTEGER,
            usage_evidence TEXT);
            CREATE INDEX IF NOT EXISTS supervisor_message_wakes_recipient ON supervisor_message_wakes(recipient,injected_at);
            CREATE TABLE IF NOT EXISTS supervisor_message_wake_pairs (
                lead_id INTEGER NOT NULL, sender TEXT NOT NULL, recipient TEXT NOT NULL,
                PRIMARY KEY(lead_id,sender));
            CREATE INDEX IF NOT EXISTS supervisor_message_wake_pair ON supervisor_message_wake_pairs(sender,recipient,lead_id);")?;
    Ok(Arc::new(Mutex::new(connection)))
}

/// One durable row per submitted turn, even if many messages travelled in it.
/// Injection proves an attempted wake; transcript matching separately proves a
/// started turn and its usage. Retrying the same handoff never consumes the cap twice.
pub fn record_in(
    db: &Mutex<Connection>,
    lead: i64,
    recipient: &str,
    senders: &[String],
    created_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let mut conn = db
        .lock()
        .map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
    let tx = conn.transaction()?;
    tx.execute("INSERT OR IGNORE INTO supervisor_message_wakes(lead_id,recipient,created_at,injected_at) VALUES (?1,?2,?3,?4)",
        params![lead,recipient,created_at.to_rfc3339(),now.to_rfc3339()])?;
    for sender in senders {
        tx.execute("INSERT OR IGNORE INTO supervisor_message_wake_pairs(lead_id,sender,recipient) VALUES (?1,?2,?3)", params![lead,sender,recipient])?;
    }
    tx.commit()?;
    Ok(())
}

pub fn record_started_in(
    db: &Mutex<Connection>, lead: i64, recipient: &str, at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let conn = db.lock().map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
    conn.execute("UPDATE supervisor_message_wakes SET started_at=?1 WHERE lead_id=?2 AND recipient=?3
        AND started_at IS NULL AND julianday(injected_at)<=julianday(?1)",
        params![at.to_rfc3339(), lead, recipient])?;
    Ok(())
}

fn notify_held_sender(
    cas: &Path, queue: &dyn PromptQueueStore, row: &QueuedPrompt,
    supervisor: &str, session: &str, agents: &[cas_types::Agent],
    cap: u64, retry_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let body = format!(
        "Message {} to {supervisor} is held by the {cap}/hour wake cap. Earliest cap retry: {}. It may arrive sooner with another turn.",
        crate::cloud::peer_mailbox::parse_envelope(&row.prompt)
            .map(|peer| peer.id).unwrap_or_else(|| row.id.to_string()),
        retry_at.to_rfc3339(),
    );
    if row.origin == Some(QueueOrigin::Daemon) {
        use crate::cloud::peer_mailbox::{self, PeerScope, PeerSend};
        let peer = peer_mailbox::parse_envelope(&row.prompt)
            .ok_or_else(|| anyhow::anyhow!("held peer message has no envelope"))?;
        let author = agents.iter().find(|agent| {
            agent.role == cas_types::AgentRole::Supervisor
                && (agent.name.eq_ignore_ascii_case(supervisor) || agent.id == supervisor)
                && agent.factory_session.as_deref() == Some(session)
        }).ok_or_else(|| anyhow::anyhow!("held peer message has no registered receiving supervisor"))?;
        peer_mailbox::enqueue_feedback(cas, PeerSend {
            project_id: crate::cloud::resolve_canonical_id(cas)
                .ok_or_else(|| anyhow::anyhow!("held peer message has no project identity"))?,
            sender_agent_id: author.id.clone(), recipient_agent_id: peer.sender_agent_id,
            body: peer_mailbox::attach_message_intent(&body, Some("answer"), false)
                .map_err(anyhow::Error::msg)?,
            summary: Some("Peer message held by wake cap".into()),
            in_reply_to: Some(peer.id.clone()), dedupe_key: format!("wake-cap-held:{}", peer.id),
            scope: peer.scope,
            recipient_project_id: (peer.scope == PeerScope::User).then_some(peer.repo),
        }, &peer.sender_name).map_err(|error| anyhow::anyhow!(error))?;
    } else if let Some(QueueOrigin::RegisteredAgent { agent_id }) = &row.origin
        && let Some(sender) = agents.iter().find(|agent| agent.id == *agent_id)
    {
        queue.enqueue_idempotent(
            "supervisor-wake-cap", &sender.name, &attach_waking_kind(&body, "answer"),
            sender.factory_session.as_deref(), Some("Message held by wake cap"), None,
            &format!("wake-cap-held:{}", row.id), Some(&QueueOrigin::Daemon),
        )?;
    }
    Ok(())
}

/// QueueSelect's per-row revalidation and the batch data it hands to delivery.
pub trait BatchFacts {
    fn can_batch(&self, id: i64) -> bool;
    fn set_senders(&mut self, id: i64, senders: Vec<String>);
    fn set_batch(&mut self, id: i64, passengers: Vec<QueuedPrompt>, senders: Vec<String>);
}

/// One queue row's revalidation facts, as the application's QueueSelect records them.
pub trait RowBatchFacts: Default {
    /// Whether no revalidation holds the row out of a directed-message batch.
    fn can_batch(&self) -> bool;
    fn set_senders(&mut self, senders: Vec<String>);
    fn set_batch(&mut self, passengers: Vec<QueuedPrompt>, senders: Vec<String>);
}

impl<F: RowBatchFacts> BatchFacts for std::collections::HashMap<i64, F> {
    fn can_batch(&self, id: i64) -> bool {
        self.get(&id).is_some_and(RowBatchFacts::can_batch)
    }

    fn set_senders(&mut self, id: i64, senders: Vec<String>) {
        self.entry(id).or_default().set_senders(senders);
    }

    fn set_batch(&mut self, id: i64, passengers: Vec<QueuedPrompt>, senders: Vec<String>) {
        let fact = self.get_mut(&id).unwrap();
        fact.set_batch(passengers, senders);
    }
}

pub struct SelectionServices {
    pub open_queue: fn(&Path) -> anyhow::Result<Arc<dyn PromptQueueStore>>,
    pub open_ledger: fn(&Path) -> anyhow::Result<Arc<Mutex<Connection>>>,
    pub is_peer_copy: fn(&str) -> bool,
}

/// QueueSelect runs on the store job lane. Only ordinary directed messages are
/// batched here; envelopes requiring per-task revalidation retain their own row.
/// Such action events still use the existing wake slot and pane safety gate.
// gate[N-06 notice]: Directed-message burst wake
pub fn schedule_selection(
    cas: &Path,
    session: &str,
    supervisor: &str,
    agents: &[cas_types::Agent],
    rows: &mut Vec<QueuedPrompt>,
    facts: &mut impl BatchFacts,
    now: DateTime<Utc>,
    services: &SelectionServices,
) -> anyhow::Result<()> {
    let is_peer_copy = services.is_peer_copy;
    let candidates: Vec<_> = rows
        .iter()
        .filter_map(|row| sender(row, supervisor, agents, is_peer_copy).map(|sender| (row.clone(), sender)))
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let config = Config::load(cas)?.factory();
    let debounce =
        chrono::Duration::seconds(config.supervisor_message_debounce_secs.min(300) as i64);
    let cap = config.supervisor_message_wakes_per_hour.max(1);
    let queue = (services.open_queue)(cas)?;
    let db = (services.open_ledger)(cas)?;
    let conn = db
        .lock()
        .map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
    let mut capped = HashMap::new();
    let mut pair_capped = |sender: &str| -> anyhow::Result<Option<DateTime<Utc>>> {
        if let Some(capped) = capped.get(sender) {
            return Ok(*capped);
        }
        // The cap-th newest wake must expire before another wake is allowed,
        // including when exempt conversations have exceeded the cap.
        let injected: Option<String> = conn.query_row("SELECT w.injected_at FROM supervisor_message_wake_pairs p JOIN supervisor_message_wakes w USING(lead_id)
            WHERE p.sender=?1 AND p.recipient=?2 AND w.injected_at>?3
            ORDER BY w.injected_at DESC LIMIT 1 OFFSET ?4",
            params![sender, supervisor, (now-chrono::Duration::hours(1)).to_rfc3339(), cap.min(i64::MAX as u64) as i64 - 1], |row| row.get(0)).optional()?;
        let held = injected.map(|at| DateTime::parse_from_rfc3339(&at)
            .map(|at| at.with_timezone(&Utc) + chrono::Duration::hours(1))).transpose()?;
        capped.insert(sender.to_string(), held);
        Ok(held)
    };
    for (_, sender) in &candidates {
        pair_capped(sender)?;
    }
    // A parked leader is invisible to normal QueueSelect until its deadline.
    // New arrivals join that deadline, without draining/claiming the leader or
    // scanning other sessions. Validate origin and pair cap as for fresh rows.
    struct WaitingMessage {
        deadline: String,
        prompt: String,
        target: String,
        urgent: bool,
        origin: Option<QueueOrigin>,
    }
    let waiting: Vec<WaitingMessage> = conn.prepare(
        "SELECT q.next_attempt_at,q.prompt,q.target,q.urgent,q.origin_agent_id,q.origin_kind FROM prompt_queue q
         WHERE q.processed_at IS NULL AND q.acked_at IS NULL
           AND q.last_pending_detail=?1 AND q.next_attempt_at>?4
           AND (q.factory_session=?2 OR q.factory_session IS NULL)
           AND q.target IN ('supervisor',?3)
           AND NOT EXISTS (SELECT 1 FROM prompt_queue_recipient_seen seen
               WHERE seen.prompt_id=q.id AND seen.recipient=q.target)
         ORDER BY q.next_attempt_at,q.id LIMIT 64"
    )?.query_map(params![DEBOUNCE_DETAIL,session,supervisor,now.to_rfc3339()], |row| {
        let kind: Option<String> = row.get(5)?;
        Ok(WaitingMessage {
            deadline: row.get(0)?, prompt: row.get(1)?, target: row.get(2)?, urgent: row.get(3)?,
            origin: QueueOrigin::from_columns(row.get(4)?, kind.as_deref()),
        })
    })?.collect::<Result<_,_>>()?;
    let mut inherited_deadline: Option<DateTime<Utc>> = None;
    for row in waiting {
        // One malformed historical deadline must not disable healthy batching.
        let Ok(deadline) = DateTime::parse_from_rfc3339(&row.deadline) else { continue };
        let deadline = deadline.with_timezone(&Utc);
        let Some(sender) = sender_fields(&row.prompt, &row.target, row.urgent, row.origin.as_ref(), supervisor, agents, is_peer_copy) else { continue };
        if wants_wake_text(&row.prompt) && (waking_kind(&row.prompt) || pair_capped(&sender)?.is_none()) {
            inherited_deadline = Some(inherited_deadline.map_or(deadline, |prior| prior.min(deadline)));
        }
    }
    drop(conn);
    let held = |row: &QueuedPrompt, sender: &String| {
        capped[sender].is_some() && wants_wake(row) && !waking_kind(&row.prompt)
    };
    for (row, sender) in &candidates {
        // gate[N-07 notice]: Wake-cap notice
        if held(row, sender) {
            let notice = format!(
                "Wake cap: messages from {} to {supervisor} reached {cap} wakes/hour. Batched into this turn; read the pending messages before replying.",
                row.source
            );
            queue.enqueue_idempotent(
                "supervisor-wake-cap",
                &row.target,
                &notice,
                Some(session),
                Some("Supervisor message wake cap"),
                None,
                &format!(
                    "supervisor-wake-cap:{sender}:{supervisor}:{}",
                    now.timestamp() / 3600
                ),
                Some(&QueueOrigin::Daemon),
            )?;
        }
    }
    let wakers: Vec<_> = candidates
        .iter()
        .filter(|(row, sender)| wants_wake(row) && !held(row, sender))
        .collect();
    let deadline = wakers
        .iter()
        .map(|(row, _)| {
            row.created_at + if waking_kind(&row.prompt) { chrono::Duration::zero() } else { debounce }
        })
        .chain(inherited_deadline).min();
    let due = deadline.is_some_and(|deadline| now >= deadline);
    let ids: HashSet<_> = candidates.iter().map(|(row, _)| row.id).collect();
    rows.retain(|row| !ids.contains(&row.id));
    if !due {
        for (row, sender) in &candidates {
            let (detail, recheck) = if held(row, sender) {
                // If feedback cannot be persisted, the existing batching-error
                // fallback delivers normally rather than silently holding it.
                notify_held_sender(cas, queue.as_ref(), row, supervisor, session, agents,
                    cap, capped[sender].expect("held sender has a cap expiry"))?;
                (
                    "directed supervisor message held by sender-pair wake cap",
                    now + chrono::Duration::minutes(1),
                )
            } else if wants_wake(row) {
                (
                    DEBOUNCE_DETAIL,
                    deadline.unwrap_or(row.created_at + debounce),
                )
            } else {
                (
                    "quiet acknowledgement or wake=false; readable in the next turn",
                    now + chrono::Duration::hours(1),
                )
            };
            queue.park_for_busy_recipient(row.id, Some(detail), recheck)?;
        }
        return Ok(());
    }
    // A capped sender or acknowledgement may ride in an already-needed turn
    // for free. Task-bound envelopes retain separate rows and revalidation.
    let can_batch = |row: &QueuedPrompt| {
        facts.can_batch(row.id) && !row.prompt.contains("<cas-blocker ")
            && !row.prompt.contains("<cas-verification-dispatch ")
    };
    let batchable: HashSet<_> = candidates
        .iter()
        .filter(|(row, _)| can_batch(row))
        .map(|(row, _)| row.id)
        .collect();
    let batch_wakers: Vec<_> = wakers
        .iter()
        .filter(|(row, _)| batchable.contains(&row.id))
        .collect();
    let lead_id = batch_wakers
        .iter()
        .min_by_key(|(row, _)| (row.created_at, row.id))
        .map(|(row, _)| row.id);
    let mut passengers = Vec::new();
    for (row, sender) in &candidates {
        if batchable.contains(&row.id) {
            if Some(row.id) == lead_id {
                rows.push(row.clone());
            } else if lead_id.is_some() {
                passengers.push(row.clone());
            }
        } else if wants_wake(row) && !held(row, sender) {
            facts.set_senders(row.id, vec![sender.clone()]);
            rows.push(row.clone());
        }
    }
    if let Some(lead_id) = lead_id {
        let mut senders: Vec<_> = batch_wakers
            .into_iter()
            .map(|(_, sender)| sender.clone())
            .collect();
        senders.sort();
        senders.dedup();
        facts.set_batch(lead_id, passengers, senders);
    }

    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub started: Option<DateTime<Utc>>,
    pub complete: bool,
}

fn machine_turn_names(text: &str, id: i64, wake_names: fn(&str) -> Vec<i64>) -> bool {
    let mut text = text.trim_start().trim_start_matches("\x1b[200~");
    if text.starts_with("<pasted_content ") {
        let Some((_, body)) = text.split_once('>') else {
            return false;
        };
        text = body.trim_start();
    }
    if text.starts_with("Message from ") {
        let Some((_, body)) = text.split_once(": ") else {
            return false;
        };
        text = body.trim_start();
    }
    text.starts_with(&format!("[cas #{id} "))
        // cas-7aca: a typed supervisor wake line names its message by handle.
        || wake_names(text).first() == Some(&id)
}

/// Bounded tail, read once per status call; unknown/truncated records stay
/// unmeasured. Claude streaming copies share message.id and count once.
pub fn transcript_usage(
    path: &Path,
    ids: &HashSet<i64>,
    wake_names: fn(&str) -> Vec<i64>,
) -> anyhow::Result<HashMap<i64, Usage>> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(8 * 1024 * 1024);
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    if offset > 0 {
        let mut partial = String::new();
        reader.read_line(&mut partial)?;
    }
    let mut result: HashMap<i64, Usage> = HashMap::new();
    let mut current = None;
    let mut cumulative: Option<(u64, u64)> = (offset == 0).then_some((0, 0));
    let mut baseline = None;
    let mut claude_messages: HashMap<String, (u64, u64)> = HashMap::new();
    for line in reader.lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if value.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let at = value
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        let kind = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let payload = value.get("payload");
        let payload_kind = payload
            .and_then(|p| p.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let user_content = if kind == "user" {
            value.pointer("/message/content")
        } else if kind == "response_item"
            && value.pointer("/payload/role").and_then(|v| v.as_str()) == Some("user")
        {
            value.pointer("/payload/content")
        } else {
            None
        };
        if let Some(content) = user_content {
            let texts: Vec<_> = content
                .as_str()
                .into_iter()
                .chain(content.as_array().into_iter().flatten().filter_map(|part| {
                    matches!(
                        part.get("type").and_then(|v| v.as_str()),
                        Some("text" | "input_text")
                    )
                    .then(|| part.get("text").and_then(|v| v.as_str()))
                    .flatten()
                }))
                .collect();
            // Tool-result user records do not delimit the turn.
            if !texts.is_empty() {
                current = ids
                    .iter()
                    .filter(|id| !result.contains_key(id))
                    .find(|id| texts.iter().any(|text| machine_turn_names(text, **id, wake_names)))
                    .copied();
                baseline = cumulative;
                claude_messages.clear();
                if let Some(id) = current {
                    result.entry(id).or_default().started = at;
                }
            }
        }
        if payload_kind == "token_count" {
            if let Some(total) = value.pointer("/payload/info/total_token_usage") {
                let next = (
                    total.get("input_tokens").and_then(|v| v.as_u64()),
                    total.get("output_tokens").and_then(|v| v.as_u64()),
                );
                if let (Some(input), Some(output)) = next {
                    cumulative = Some((input, output));
                    if let (Some(id), Some((before_input, before_output))) = (current, baseline) {
                        if input >= before_input && output >= before_output {
                            let usage = result.entry(id).or_default();
                            usage.input = input - before_input;
                            usage.output = output - before_output;
                        }
                    }
                }
            }
        }
        if kind == "assistant"
            && let (Some(id), Some(usage), Some(message_id)) = (
                current,
                value.pointer("/message/usage"),
                value.pointer("/message/id").and_then(|v| v.as_str()),
            )
        {
            if let (Some(input), Some(output)) = (
                usage.get("input_tokens").and_then(|v| v.as_u64()),
                usage.get("output_tokens").and_then(|v| v.as_u64()),
            ) {
                let input = input
                    + usage
                        .get("cache_read_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                    + usage
                        .get("cache_creation_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                claude_messages.insert(message_id.into(), (input, output));
                let measured = result.entry(id).or_default();
                measured.input = claude_messages.values().map(|(i, _)| i).sum();
                measured.output = claude_messages.values().map(|(_, o)| o).sum();
            }
        }
        if let Some(id) = current
            && (matches!(payload_kind, "task_complete" | "turn_completed")
                || kind == "system"
                    && value.get("subtype").and_then(|v| v.as_str()) == Some("turn_duration")
                || value
                    .pointer("/message/stop_reason")
                    .and_then(|v| v.as_str())
                    == Some("end_turn"))
        {
            let usage = result.entry(id).or_default();
            usage.complete = usage.input > 0 || usage.output > 0;
        }
    }
    Ok(result)
}

/// Read-only diagnostic work is charged to the requesting MCP call, never the
/// 100ms daemon loop. Persist completed measurements so unchanged turns are not
/// scanned again. A missing harness artifact is explicitly unmeasured.
pub fn collect_report(
    cas: &Path,
    recipient: &str,
    db: Arc<Mutex<Connection>>,
    transcript_path: fn(&Path, &cas_types::Agent) -> Option<PathBuf>,
    wake_names: fn(&str) -> Vec<i64>,
) -> anyhow::Result<String> {
    let pending: HashSet<i64> = {
        let conn = db
            .lock()
            .map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
        let mut query=conn.prepare("SELECT lead_id FROM supervisor_message_wakes WHERE recipient=?1 AND input_tokens IS NULL ORDER BY injected_at DESC LIMIT 64")?;
        query
            .query_map([recipient], |row| row.get(0))?
            .collect::<Result<_, _>>()?
    };
    if !pending.is_empty() {
        let agents = store::open_agent_store(cas)?.list(None)?;
        if let Some(agent) = agents
            .iter()
            .filter(|agent| agent.name == recipient)
            .max_by_key(|agent| agent.registered_at)
            && let Some(path) = transcript_path(cas, agent)
            && let Ok(measurements) = transcript_usage(&path, &pending, wake_names)
        {
            let conn = db
                .lock()
                .map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
            for (id, usage) in measurements {
                if usage.complete && usage.started.is_some() {
                    conn.execute("UPDATE supervisor_message_wakes SET started_at=?1,input_tokens=?2,output_tokens=?3,usage_evidence=?4 WHERE lead_id=?5 AND input_tokens IS NULL",
                        params![usage.started.map(|at|at.to_rfc3339()), i64::try_from(usage.input)?,i64::try_from(usage.output)?,path.display().to_string(),id])?;
                }
            }
        }
    }
    let conn = db
        .lock()
        .map_err(|_| anyhow::anyhow!("wake ledger lock poisoned"))?;
    let since = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let wakes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM supervisor_message_wakes WHERE recipient=?1 AND injected_at>?2",
        params![recipient, since],
        |row| row.get(0),
    )?;
    let mut query=conn.prepare("SELECT input_tokens+output_tokens FROM supervisor_message_wakes WHERE recipient=?1 AND injected_at>?2 AND input_tokens IS NOT NULL ORDER BY input_tokens+output_tokens")?;
    let totals: Vec<i64> = query
        .query_map(params![recipient, since], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let median = if totals.is_empty() {
        "unmeasured".into()
    } else {
        let mid = totals.len() / 2;
        if totals.len() % 2 == 0 {
            ((totals[mid - 1] + totals[mid]) / 2).to_string()
        } else {
            totals[mid].to_string()
        }
    };
    let latency: Option<f64>=conn.query_row("SELECT MAX((julianday(started_at)-julianday(created_at))*86400000) FROM supervisor_message_wakes WHERE recipient=?1 AND injected_at>?2",params![recipient,since],|row|row.get(0))?;
    Ok(format!(
        "directed_message_wakes_last_hour: {wakes}\nmedian_tokens_per_woken_turn: {median}; measured_turns: {}\nmax_observed_start_latency_ms: {}\n",
        totals.len(),
        latency
            .map(|n| format!("{n:.0}"))
            .unwrap_or_else(|| "unmeasured".into())
    ))
}
