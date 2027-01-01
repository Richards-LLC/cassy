//! Capture supervisor terminal input and completed answers in the durable Commander lane.
//! The daemon observes Claude, Codex, Grok and agy transcripts; native harness
//! completions reach Commander even without a Claude Stop hook.

use crate::factory::daemon::hooks;
use crate::factory_daemon_health::MirrorAttachment;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use cas_store::PromptQueueStore;

use super::jobs::on_writer;
use super::prompt_queue_jobs::{MIRROR_WRITE, job_thread_prompt_queue};

mod transcript;

use transcript::{
    CodexTurnHead, claude_transcript_window, codex_transcript_window, completed_turns,
    progress_notes, terminal_inputs, text_blocks, transcript_tail,
};

const UNBOUND_CODEX_RETRY: Duration = Duration::from_secs(1);
const MAX_UNBOUND_CODEX_RETRY: Duration = Duration::from_secs(30);
const FINALIZED_RECEIPT_POLL: Duration = Duration::from_secs(30);
/// How far from a turn's start a recorded terminal question may be and still be the question that
/// turn answers.
const TERMINAL_TURN_MATCH_SECS: i64 = 120;

/// Only suppress complete, content-free updates. A real answer, or a status
/// containing another sentence, still belongs in the operator's history.
pub(super) fn no_action_reply(text: &str) -> bool {
    if crate::supervisor_message_wakes::pure_ack(text) {
        return true;
    }
    let text = text.to_ascii_lowercase();
    let sentences: Vec<_> = text.split(['.', '!', '\n']).map(str::trim)
        .filter(|sentence| !sentence.is_empty()).collect();
    !sentences.is_empty() && sentences.iter().all(|sentence| matches!(*sentence,
        "no new messages" | "no new messages from you" | "no unread messages"
        | "no action needed" | "no action required" | "nothing to do"
        | "still waiting" | "waiting for work" | "standing by" | "staying idle"))
}

fn activation_time(
    root: &Path,
    session: &str,
    first_pair_at: DateTime<Utc>,
    suffix: &str,
    known: &mut Option<(crate::fs_stamp::Stamp, DateTime<Utc>)>,
) -> Option<DateTime<Utc>> {
    let directory = root.join("commander-mirror");
    let hash = format!("{:x}", Sha256::digest(session.as_bytes()));
    let marker = directory.join(format!("{hash}.{suffix}"));
    let stamp = crate::fs_stamp::settled(&marker);
    if let Some(stamp) = stamp
        && let Some((seen, at)) = *known
        && seen == stamp
    {
        return Some(at);
    }
    std::fs::create_dir_all(&directory).ok()?;
    // First rollout should pick up a Commander turn that completed just
    // before this poll, without flooding the phone with an old session's
    // transcript. Later daemon restarts reuse the durable start watermark.
    let initial = first_pair_at.max(Utc::now() - chrono::Duration::minutes(2));
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        let _ = file.write_all(initial.to_rfc3339().as_bytes());
    }
    let at = std::fs::read_to_string(marker)
        .ok()
        .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
        .map(|at| at.with_timezone(&Utc));
    *known = stamp
        .filter(|stamp| *stamp != crate::fs_stamp::Stamp::default())
        .zip(at);
    at.or(Some(initial))
}

/// An explicit opt-out ends the capture window. Persist the resume floor so
/// neither daemon restarts nor terminal-answer backfill expose disabled turns.
fn resume_floor(
    root: &Path,
    session: &str,
    enabled: bool,
    policy_floor: Option<DateTime<Utc>>,
) -> std::io::Result<Option<DateTime<Utc>>> {
    let directory = root.join("commander-mirror");
    std::fs::create_dir_all(&directory)?;
    let hash = format!("{:x}", Sha256::digest(session.as_bytes()));
    let disabled = directory.join(format!("{hash}.disabled"));
    let resumed = directory.join(format!("{hash}.resumed"));
    if !enabled {
        std::fs::write(disabled, b"disabled\n")?;
        return Ok(None);
    }
    if disabled.exists() {
        let disabled_at = DateTime::<Utc>::from(std::fs::metadata(&disabled)?.modified()?);
        let floor = policy_floor
            .filter(|at| *at >= disabled_at)
            .unwrap_or_else(Utc::now);
        std::fs::write(&resumed, floor.to_rfc3339())?;
        std::fs::remove_file(disabled)?;
    }
    match std::fs::read_to_string(resumed) {
        Ok(at) => DateTime::parse_from_rfc3339(&at)
            .map(|at| Some(at.with_timezone(&Utc)))
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Pause after each queue write. A first scan stores a whole window of turns back to back, and a
/// store read waiting under a budget retries only every 5 ms: without a gap it never gets the
/// connection before its budget ends (GH #3012).
const QUEUE_WRITE_GAP: Duration = Duration::from_millis(6);

/// Run one queue write on the store writer, with the writer's own handle.
fn write_queue<R: Send + 'static>(
    root: &Path,
    write: impl FnOnce(&dyn PromptQueueStore) -> cas_store::Result<R> + Send + 'static,
) -> anyhow::Result<R> {
    let root = root.to_owned();
    let written = on_writer(MIRROR_WRITE, move || Ok(write(job_thread_prompt_queue(&root)?.as_ref())?));
    std::thread::sleep(QUEUE_WRITE_GAP);
    written?
}

type TranscriptSource = (String, cas_mux::SupervisorCli, Option<String>);

#[derive(Default)]
pub struct MirrorScanState {
    pub attachment: crate::factory_daemon_health::CommanderMirror,
    pub turns: super::quality_turns::Scanner,
    pub cursors: HashMap<String, TranscriptCursor>,
    pub codex_heads: HashMap<String, CodexTurnHead>,
    pub resolution_misses: HashMap<String, (TranscriptSource, Option<i64>, Instant, Duration)>,
    /// Supervisors already warned about for this source (cas-ce9d).
    pub unresolved_warned: HashMap<String, TranscriptSource>,
    pub codex_ownership: RefCell<HashMap<PathBuf, RolloutOwnership>>,
    pub activation: Option<(crate::fs_stamp::Stamp, DateTime<Utc>)>,
    pub notes_activation: Option<(crate::fs_stamp::Stamp, DateTime<Utc>)>,
    pub receipt_next_poll: HashMap<i64, Instant>,
    /// Terminal inputs recorded and broadcast, so an append does not write them again.
    pub published_inputs: HashSet<String>,
    /// Each turn's last stored payload digest. An append rereads every turn in the window; only a
    /// turn whose payload changed is written again (GH #3012).
    pub published_turns: HashMap<String, [u8; 32]>,
    pub published_notes: HashSet<String>,
    pub operator_messages: Vec<crate::factory::ConversationHistoryMessage>,
    pub pending_operator_receipts: HashSet<i64>,
    pub finished_operator_receipts: Vec<i64>,
    #[cfg(any(test, feature = "test-support"))]
    pub transcript_reads: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub resolution_scans: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub unresolved_warnings: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub receipt_reads: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub poll_clock: Option<std::time::Instant>,
}

struct TranscriptCursor {
    source: TranscriptSource,
    path: PathBuf,
    length: u64,
    modified: Option<SystemTime>,
}

#[derive(Default)]
pub(super) struct RolloutOwnership {
    offset: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    ids: HashSet<i64>,
    #[cfg(any(test, feature = "test-support"))]
    bytes_read: u64,
}

/// Incrementally index envelope IDs, then verify against the current recipient
/// and startup boundary. A miss never rereads unchanged tool output; ownership
/// can still precede the bounded reply tail by hours.
pub(super) fn codex_rollout_owns_recipient(
    path: &Path,
    queue: &dyn PromptQueueStore,
    session: &str,
    recipient: &str,
    startup_id: Option<i64>,
    supervisor_alias: bool,
    cache: &RefCell<HashMap<PathBuf, RolloutOwnership>>,
) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let Ok(metadata) = file.metadata() else { return false };
    let mut cache = cache.borrow_mut();
    // The resolver considers at most 200 recent rollouts. Bound historical
    // indexes as well when long-lived daemons move through many sessions.
    if cache.len() > 512 { cache.clear(); }
    let cursor = cache.entry(path.to_owned()).or_default();
    let created = metadata.created().ok();
    let modified = metadata.modified().ok();
    if cursor.created != created || metadata.len() < cursor.offset
        || (metadata.len() == cursor.offset && cursor.modified != modified) {
        *cursor = RolloutOwnership::default();
    }
    if file.seek(SeekFrom::Start(cursor.offset)).is_err() { return false; }
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(bytes) = reader.read_line(&mut line) else { break };
        if bytes == 0 || !line.ends_with('\n') { break; }
        cursor.offset += bytes as u64;
        #[cfg(any(test, feature = "test-support"))] { cursor.bytes_read += bytes as u64; }
        if !line.contains("[cas #") { continue; }
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        if value.get("type").and_then(Value::as_str) != Some("response_item")
            || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
            || value.pointer("/payload/role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(text) = text_blocks(&value, "/payload/content", "input_text") else { continue };
        let first = text.lines().next().unwrap_or("");
        let marker = first.strip_prefix("[cas #").or_else(|| {
            first.strip_prefix("Message from ")?.split_once(": [cas #").map(|(_, marker)| marker)
        });
        if let Some(id) = marker.and_then(|marker| marker.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<i64>().ok()) {
            cursor.ids.insert(id);
        }
    }
    cursor.created = created;
    cursor.modified = modified;
    cursor.ids.iter().any(|id| {
        if startup_id.is_some_and(|floor| *id < floor) { return false; }
        if startup_id == Some(*id) { return true; }
        queue.queued_prompt(*id).ok().flatten().is_some_and(|row| {
            row.factory_session.as_deref() == Some(session)
                && (row.target == recipient || (supervisor_alias && row.target == "supervisor"))
        })
    })
}

/// The rollout an eagerly registered (unbound) Codex supervisor is writing, chosen by the same cwd
/// and envelope-ownership rule the mirror uses.
pub(super) fn unbound_codex_supervisor_rollout(
    project_path: &Path,
    queue: &dyn PromptQueueStore,
    session: &str,
    agent: &cas_types::Agent,
) -> Option<PathBuf> {
    let startup_id = queue
        .latest_from_source_to_targets(super::queue_and_events::SUPERVISOR_STARTUP_SOURCE, &[&agent.name], Some(session))
        .ok()
        .flatten()
        .filter(|row| matches!(row.origin, Some(cas_store::QueueOrigin::Daemon)))
        .map(|row| row.id);
    let ownership = RefCell::new(HashMap::new());
    cas_observe::transcripts::resolve_codex_mirror_transcript(
        Some(project_path.to_str()?),
        agent.metadata.get("supervisor_account_dir").map(String::as_str),
        &|path| codex_rollout_owns_recipient(path, queue, session, &agent.name, startup_id, true, &ownership),
    )
}

pub fn scan_supervisor_replies(
    root: &Path,
    project_path: &Path,
    session: &str,
    queue: &dyn PromptQueueStore,
    agents: &[cas_types::Agent],
    state: &mut MirrorScanState,
) {
    state.turns.scan(root, project_path, session, queue, agents);
    let now = Instant::now();
    #[cfg(any(test, feature = "test-support"))]
    let now = state.poll_clock.unwrap_or(now);
    let attached = scan_transcripts(root, project_path, session, queue, agents, state, now);
    // Inbox reads and explicit answers can settle a message in another
    // process. Publish those durable changes to connected devices as well as
    // history pages, independently of optional assistant-reply mirroring.
    for id in std::mem::take(&mut state.pending_operator_receipts) {
        if state.receipt_next_poll.get(&id).is_some_and(|next| now < *next) {
            state.pending_operator_receipts.insert(id);
            continue;
        }
        state.receipt_next_poll.remove(&id);
        #[cfg(any(test, feature = "test-support"))]
        { state.receipt_reads += 1; }
        let row = match queue.queued_prompt(id) {
            Ok(row) => row,
            Err(_) => {
                state.pending_operator_receipts.insert(id);
                continue;
            }
        };
        let finalized = row.as_ref().is_some_and(|row| row.processed_at.is_some());
        let message = row.filter(|row| row.factory_session.as_deref() == Some(session))
            .map(|row| super::queue_and_events::commander_history_send(queue, row, session))
            .transpose();
        let Ok(message) = message else {
            // A failed answer lookup must not retire the only live refresh.
            state.pending_operator_receipts.insert(id);
            continue;
        };
        match message.flatten() {
            Some(message) if message.state == "acknowledged" => {
                // Old cleanup-only rows have no active transport left to
                // watch every second. Keep watching slowly: a later genuine
                // recipient receipt must still reach connected devices.
                if finalized {
                    state.receipt_next_poll.insert(id, now + FINALIZED_RECEIPT_POLL);
                }
                state.pending_operator_receipts.insert(id);
            }
            Some(message) => {
                state.operator_messages.push(message);
                state.finished_operator_receipts.push(id);
            }
            None => state.finished_operator_receipts.push(id),
        }
    }
    if let Err(error) = state.attachment.publish(root, session, attached) {
        tracing::warn!(%error, "could not publish Commander mirror attachment");
    }
}

fn scan_transcripts(
    root: &Path,
    project_path: &Path,
    session: &str,
    queue: &dyn PromptQueueStore,
    agents: &[cas_types::Agent],
    state: &mut MirrorScanState,
    now: Instant,
) -> Option<MirrorAttachment> {
    let config = crate::config::Config::load(root).ok()?;
    if !config.factory().commander_mirror_enabled {
        state.cursors.clear();
        state.resolution_misses.clear();
        let _ = resume_floor(root, session, false, None);
        return None;
    }
    let mut supervisors = agents
        .iter()
        .filter(|agent| {
            agent.role == cas_types::AgentRole::Supervisor
                && agent.factory_session.as_deref() == Some(session)
        })
        .collect::<Vec<_>>();
    supervisors.sort_by(|a, b| (a.registered_at, &a.id).cmp(&(b.registered_at, &b.id)));
    if supervisors.is_empty() {
        return None;
    }
    // P3: the local operator lane exists before its reader first sends a
    // message. Enrollment gates remote delivery, not local capture. Final
    // replies remain owed even if registration became Idle/Stale/Shutdown.
    let first_operator_at = queue
        .first_operator_activity_at(session)
        .ok()
        .flatten()
        .unwrap_or_else(|| Utc::now() - chrono::Duration::minutes(2));
    // Config saves persist this project-wide boundary even when the daemon
    // never observed false. A pending disable fails closed during the write.
    let policy_floor = crate::config::commander_mirror_resume_floor(root).ok()?;
    let local_floor = resume_floor(root, session, true, policy_floor).ok()?;
    let resumed_since = local_floor.into_iter().chain(policy_floor).max();
    let active_since = activation_time(root, session, first_operator_at, "started", &mut state.activation)?;
    // A session already running when notes shipped starts them here, so its
    // earlier notes do not arrive below answers they came before.
    let notes_since = activation_time(root, session, first_operator_at, "notes", &mut state.notes_activation)?
        .max(resumed_since.unwrap_or(DateTime::<Utc>::MIN_UTC));
    state
        .cursors
        .retain(|id, _| supervisors.iter().any(|agent| &agent.id == id));
    state.codex_heads.retain(|id, _| supervisors.iter().any(|agent| &agent.id == id));
    state.resolution_misses.retain(|id, _| supervisors.iter().any(|agent| &agent.id == id));
    state.unresolved_warned.retain(|id, _| supervisors.iter().any(|agent| &agent.id == id));
    let current = supervisors.iter().rev().find(|agent| agent.is_alive()).copied();
    let mut attachment = None;
    struct ResolvedSupervisor<'a> {
        agent: &'a cas_types::Agent,
        session_id: &'a str,
        cli: cas_mux::SupervisorCli,
        source: (String, cas_mux::SupervisorCli, Option<String>),
        path: PathBuf,
        cached_cursor: Option<(u64, Option<SystemTime>)>,
        publisher_ids: Vec<&'a str>,
    }
    let mut groups: Vec<ResolvedSupervisor<'_>> = Vec::new();
    let mut path_to_group: HashMap<PathBuf, usize> = HashMap::new();
    for agent in supervisors {
        // Supervisor registration persists its own harness under
        // `supervisor_cli`; `worker_cli` names the default child harness.
        // Eager registration can precede the MCP metadata write. The agy
        // launch ID already names the hook's conversation record.
        let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
        let cli = agent
            .metadata
            .get("supervisor_cli")
            .and_then(|value| value.parse::<cas_mux::SupervisorCli>().ok())
            .unwrap_or_else(|| if session_id.starts_with("agy-") {
                cas_mux::SupervisorCli::Agy
            } else {
                cas_mux::SupervisorCli::Claude
            });
        let account = agent.metadata.get("supervisor_account_dir").cloned();
        let source = (session_id.to_owned(), cli, account.clone());
        // Keep resolution out of the steady-state poll as well: scan-based
        // harness resolvers can themselves read transcript metadata. /clear,
        // account/harness changes, and a removed path invalidate this cache.
        let cached = state
            .cursors
            .get(&agent.id)
            .filter(|cursor| cursor.source == source && cursor.path.is_file());
        let unbound_codex = cli == cas_mux::SupervisorCli::Codex && session_id.starts_with("codex-");
        let startup_id = if unbound_codex && cached.is_none() {
            queue.latest_from_source_to_targets(
                super::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
                &[&agent.name], Some(session),
            ).ok().flatten().filter(|row| matches!(row.origin, Some(cas_store::QueueOrigin::Daemon))).map(|row| row.id)
        } else { None };
        let miss_held = state.resolution_misses.get(&agent.id).is_some_and(|(prior, floor, next, _)| {
            prior == &source && *floor == startup_id && now < *next
        });
        let path = cached
            // agy's `/clear` starts a new conversation under the same Cassy
            // session; only the record its hooks keep names it, so read that
            // each poll instead of holding the first conversation's path.
            .filter(|_| cli != cas_mux::SupervisorCli::Agy)
            .map(|cursor| cursor.path.clone())
            .or_else(|| {
                if miss_held { return None; }
                #[cfg(any(test, feature = "test-support"))]
                { state.resolution_scans += 1; }
                // Eagerly registered factory Codex ids are synthetic. Never cache a same-cwd guess
                // before this pane's rollout exists.
                if unbound_codex {
                    return cas_observe::transcripts::resolve_codex_mirror_transcript(
                        Some(project_path.to_str()?), account.as_deref(),
                        &|path| codex_rollout_owns_recipient(path, queue, session, &agent.name, startup_id, true, &state.codex_ownership),
                    );
                }
                cas_observe::transcripts::session_transcript_path(
                    root,
                    project_path.to_str(),
                    session_id,
                    cli,
                    account.as_deref(),
                )
            });
        let Some(path) = path else {
            state.cursors.remove(&agent.id);
            if !unbound_codex && state.unresolved_warned.get(&agent.id) != Some(&source) {
                tracing::warn!(
                    supervisor = %agent.name,
                    session_id,
                    cli = cli.backend().name(),
                    account = account.as_deref().unwrap_or("(default)"),
                    project = %project_path.display(),
                    "commander mirror: supervisor transcript not found; its pane answers cannot reach Commander"
                );
                state.unresolved_warned.insert(agent.id.clone(), source.clone());
                #[cfg(any(test, feature = "test-support"))]
                {
                    state.unresolved_warnings += 1;
                }
            }
            if unbound_codex && !miss_held {
                let delay = state.resolution_misses.get(&agent.id)
                    .filter(|(prior, floor, _, _)| prior == &source && *floor == startup_id)
                    .map(|(_, _, _, delay)| (*delay * 2).min(MAX_UNBOUND_CODEX_RETRY))
                    .unwrap_or(UNBOUND_CODEX_RETRY);
                state.resolution_misses.insert(agent.id.clone(), (source, startup_id, now + delay, delay));
            }
            continue;
        };
        state.resolution_misses.remove(&agent.id);
        state.unresolved_warned.remove(&agent.id);
        if current.is_some_and(|active| active.id == agent.id) {
            attachment = Some(MirrorAttachment {
                name: agent.name.clone(),
                transcript: path.clone(),
                agy_session: (cli == cas_mux::SupervisorCli::Agy).then(|| session_id.to_owned()),
            });
        }
        if let Some(&group_index) = path_to_group.get(&path) {
            groups[group_index].publisher_ids.push(agent.id.as_str());
            state.cursors.remove(&agent.id);
            continue;
        }
        let cached_cursor = state
            .cursors
            .get(&agent.id)
            .filter(|cursor| cursor.source == source && cursor.path == path && cursor.path.is_file())
            .map(|cursor| (cursor.length, cursor.modified));
        path_to_group.insert(path.clone(), groups.len());
        groups.push(ResolvedSupervisor {
            agent,
            session_id,
            cli,
            source,
            path,
            cached_cursor,
            publisher_ids: vec![agent.id.as_str()],
        });
    }
    for ResolvedSupervisor {
        agent,
        session_id,
        cli,
        source,
        path,
        cached_cursor,
        publisher_ids,
    } in groups
    {
        let Ok(metadata) = std::fs::metadata(&path) else {
            state.cursors.remove(&agent.id);
            continue;
        };
        let length = metadata.len();
        let modified = metadata.modified().ok();
        if cached_cursor.is_some_and(|(cached_length, cached_modified)| {
            cached_length == length
                && cached_modified == modified
                && modified.is_some()
        }) {
            continue;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            state.transcript_reads += 1;
        }
        let values = match cli {
            cas_mux::SupervisorCli::Claude => claude_transcript_window(&path),
            cas_mux::SupervisorCli::Codex => codex_transcript_window(
                &path, state.codex_heads.entry(agent.id.clone()).or_default()),
            _ => transcript_tail(&path),
        };
        let Ok(values) = values else {
            state.cursors.remove(&agent.id);
            continue;
        };
        let mut written = true;
        // agy numbers its steps per conversation, so a turn is also named by
        // the conversation whose log this is: after `/clear` two conversations
        // of one session must never share a durable key.
        let scoped = |key: &str| match path.ancestors().nth(3).and_then(Path::file_name)
            .filter(|_| cli == cas_mux::SupervisorCli::Agy) {
            Some(conversation) => format!("{}:{key}", conversation.to_string_lossy()),
            None => key.to_owned(),
        };
        for input in terminal_inputs(&values, cli) {
            if input.at < active_since || resumed_since.is_some_and(|floor| input.at < floor) {
                continue;
            }
            let key = scoped(&input.key);
            let published = format!("{session_id}:{key}");
            if state.published_inputs.contains(&published) {
                continue;
            }
            let (owned_session, owned_session_id) = (session.to_owned(), session_id.to_owned());
            match write_queue(root, move |queue| queue.record_terminal_transcript_turn(
                &owned_session, &owned_session_id, &key, &input.prompt, input.at,
            )) {
                Ok(id) => {
                    // Hook-created rows also need their first live broadcast.
                    // Read on this job's store lane, just like QueueStamp.
                    match queue.queued_prompt(id).and_then(|row| match row {
                        Some(row) => super::queue_and_events::commander_history_send(queue, row, session),
                        None => Ok(None),
                    }) {
                        Ok(Some(message)) => {
                            state.operator_messages.push(message);
                            state.published_inputs.insert(published);
                        }
                        _ => written = false,
                    }
                }
                Err(error) => {
                    written = false;
                    tracing::warn!(%error, "terminal Commander input capture failed");
                }
            }
        }
        let mut turns = completed_turns(&values, cli);
        if cli == cas_mux::SupervisorCli::Agy
            && let Err(error) = bind_agy_deliveries(queue, session, &agent.name, &mut turns)
        {
            // Retry this snapshot before persisting a turn with no reply_to.
            tracing::warn!(%error, "could not read Commander delivery receipts");
            state.cursors.remove(&agent.id);
            continue;
        }
        let agent_store = cas_store::SqliteAgentStore::open(root).ok();
        let has_claimed_handoffs = agent_store
            .as_ref()
            .and_then(|store| store.supervisor_handoffs_claimed_by(agent).ok())
            .is_some_and(|handoffs| !handoffs.is_empty());
        let tail_start = state.codex_heads.get(&agent.id).map_or(0, CodexTurnHead::retained_rows);
        let mut dispatch_note = |note: transcript::ProgressNote| {
            let questions = (cli == cas_mux::SupervisorCli::Codex)
                .then(|| transcript::codex_commentary_questions(&values[tail_start..note.row]))
                .unwrap_or_default();
            mirror_note(root, session, agent, &publisher_ids, note, questions, &mut state.published_notes)
        };
        let mut notes = progress_notes(&values, cli).into_iter()
            .filter(|note| note.at >= notes_since).peekable();
        'turn: for turn in turns {
            // Preserve transcript order even when several turns share a timestamp.
            while let Some(note) = notes.next_if(|note| note.row < turn.row) {
                written &= dispatch_note(note);
            }
            if resumed_since.is_some_and(|floor| turn.completed_at < floor) {
                continue;
            }
            let at_or_before = if cli == cas_mux::SupervisorCli::Agy {
                turn.completed_at + chrono::Duration::milliseconds(999)
            } else {
                turn.completed_at
            };
            let inherited_asks = if has_claimed_handoffs {
                agent_store
                    .as_ref()
                    .and_then(|store| store.inherited_asks_for_supervisor_at(agent, at_or_before).ok())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut inherited_terminal_session = None;
            let terminal_question = match turn.prompt.as_deref()
                .filter(|prompt| !cas_workflow::mail_text::is_harness_prompt(prompt))
                .map(|prompt| -> cas_store::Result<Option<i64>> {
                    let current = queue.terminal_operator_turn_near(
                        session, prompt, turn.started_at, TERMINAL_TURN_MATCH_SECS,
                    )?;
                    if current.is_some() {
                        Ok(current)
                    } else if let Some(inherited) =
                        cas_store::match_inherited_terminal_prompt(&inherited_asks, prompt)
                    {
                        inherited_terminal_session = inherited.factory_session.clone();
                        Ok(Some(inherited.id))
                    } else {
                        Ok(None)
                    }
                }).transpose()
            {
                Ok(id) => id.flatten(),
                Err(error) => {
                    tracing::warn!(%error, "could not verify terminal question");
                    written = false;
                    continue;
                }
            };
            let before_activation = turn.completed_at < active_since && terminal_question.is_none();
            // A first verified question can complete in its activation
            // second. agy's whole-second stamp loses the fractional part.
            if before_activation && (cli != cas_mux::SupervisorCli::Agy
                || turn.completed_at.timestamp() != active_since.timestamp()) {
                continue;
            }
            let mut prior = None;
            let mut answered = std::collections::BTreeSet::from_iter(terminal_question);
            for id in turn.commander_ids.iter().rev() {
                if answered.contains(id) {
                    continue;
                }
                let row = match queue.queued_prompt(*id) {
                    Ok(Some(row)) => row,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "could not verify Commander question");
                        written = false;
                        continue 'turn;
                    }
                };
                let same_session_target = row.factory_session.as_deref() == Some(session)
                    && (row.target == "supervisor" || row.target == agent.name);
                let inherited_commander = inherited_asks
                    .iter()
                    .any(|ask| ask.authorizes_commander(*id));
                if (same_session_target || inherited_commander)
                    && row.origin.as_ref().and_then(cas_store::QueueOrigin::verified_device_id).is_some()
                    && row.source.starts_with("commander:")
                {
                    // The answer goes to one device, so a Codex turn settles
                    // only that device's questions.
                    let device = |row: &cas_store::QueuedPrompt| row.origin.as_ref()
                        .and_then(cas_store::QueueOrigin::verified_device_id).map(str::to_owned);
                    if cli == cas_mux::SupervisorCli::Codex
                        && prior.as_ref().is_some_and(|prior| device(prior) != device(&row)) {
                        continue;
                    }
                    answered.insert(*id);
                    prior.get_or_insert(row);
                }
            }
            if before_activation && prior.is_none() {
                continue;
            }
            let text = crate::ai_enrichment::redact_secrets(turn.text).0;
            if text.is_empty()
                || (prior.is_none() && terminal_question.is_none() && no_action_reply(&text)) {
                continue;
            }
            let mut inherited_reply_to = None;
            let mut inherited_reply_session = None;
            let mut inherited_device = None;
            if prior.is_none() && terminal_question.is_none() && !inherited_asks.is_empty() {
                let mut combined = cas_store::match_inherited_asks_in_reply(&inherited_asks, &text);
                if !combined.is_empty() {
                    combined.sort_by_key(|ask| ask.id);
                    let initial_primary = combined
                        .iter()
                        .rev()
                        .find(|ask| ask.is_commander())
                        .or_else(|| combined.last())
                        .copied()
                        .expect("non-empty matched inherited asks");
                    if cli == cas_mux::SupervisorCli::Codex && initial_primary.device_id.is_some() {
                        let primary_device = initial_primary.device_id.as_deref();
                        combined.retain(|ask| {
                            ask.device_id.is_none() || ask.device_id.as_deref() == primary_device
                        });
                    }
                    let primary = combined
                        .iter()
                        .rev()
                        .find(|ask| ask.is_commander())
                        .or_else(|| combined.last())
                        .copied()
                        .expect("non-empty matched inherited asks");
                    inherited_reply_to = Some(primary.id);
                    inherited_reply_session = primary.factory_session.clone();
                    let devices: HashSet<Option<&str>> =
                        combined.iter().map(|ask| ask.device_id.as_deref()).collect();
                    if devices.len() == 1 {
                        inherited_device = primary.device_id.clone();
                    }
                    for ask in &combined {
                        answered.insert(ask.id);
                        answered.extend(ask.related_ids.iter().copied());
                    }
                }
            }
            let device = prior
                .as_ref()
                .and_then(|row| {
                    row.origin
                        .as_ref()
                        .and_then(cas_store::QueueOrigin::verified_device_id)
                })
                .or(inherited_device.as_deref())
                .unwrap_or("*");
            let summary: String = text
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect();
            let reply_to = prior
                .as_ref()
                .map(|row| row.id)
                .or(terminal_question)
                .or(inherited_reply_to);
            let kind = if reply_to.is_some() {
                crate::factory::OperatorTurnKind::Answer
            } else {
                crate::factory::OperatorTurnKind::Status
            };
            let reply_to_origin = if let Some(row) = prior.as_ref() {
                row.factory_session.as_deref()
            } else if terminal_question.is_some() {
                inherited_terminal_session.as_deref()
            } else {
                inherited_reply_session.as_deref()
            };
            let reply_to_session = reply_to_origin
                .filter(|origin_session| !origin_session.is_empty() && *origin_session != session)
                .map(str::to_owned);
            if let Some(primary) = reply_to {
                answered.remove(&primary);
            }
            let attachments = match resolve_mirrored_inline_attachments(
                root,
                session,
                &publisher_ids,
                &text,
            ) {
                Ok(attachments) => attachments,
                Err(error) => {
                    written = false;
                    tracing::warn!(%error, "could not verify mirrored inline artifact attachments");
                    continue;
                }
            };
            let payload = crate::factory::OperatorReplyPayload {
                schema_version: 2,
                reply_to,
                answered_ids: answered.into_iter().collect(),
                message: text,
                summary: summary.clone(),
                device_id: device.to_owned(),
                operator_label: None,
                kind,
                options: Vec::new(),
                // Inline Markdown images resolve via prompt_queue.attachments;
                // leaving payload.attachments empty avoids duplicate attachment cards.
                attachments: Vec::new(),
                reply_to_session,
                task_id: None,
            };
            let Ok(encoded) = serde_json::to_string(&payload) else {
                written = false;
                continue;
            };
            let key = format!("commander-mirror:{}:{}:{}", session, agent.id, scoped(&turn.key));
            let digest: [u8; 32] = Sha256::digest(encoded.as_bytes()).into();
            if state.published_turns.get(&key) == Some(&digest) {
                continue;
            }
            let (owned_session, owned_key, device) = (session.to_owned(), key.clone(), device.to_owned());
            // gate[N-34 notice]: Commander supervisor-turn mirror
            match write_queue(root, move |queue| queue.mirror_supervisor_turn(
                &owned_session,
                &owned_key,
                turn.started_at,
                turn.completed_at,
                &encoded,
                &summary,
                &device,
                kind.as_str(),
                &attachments,
            )) {
                Err(error) => {
                    written = false;
                    tracing::warn!(%error, "supervisor Commander mirror queue write failed");
                }
                // An explicit answer may already have reached the device.
                // Refresh its inputs without changing that immutable reply.
                Ok(created) => {
                    state.published_turns.insert(key, digest);
                    if reply_to.is_some() && created.is_none() {
                        for id in reply_to.into_iter().chain(payload.answered_ids) {
                            state.receipt_next_poll.remove(&id);
                            state.pending_operator_receipts.insert(id);
                        }
                    }
                }
            }
        }
        for note in notes {
            written &= dispatch_note(note);
        }
        // Only acknowledge a snapshot once its rows are durable. A failed
        // queue write retries on the next poll, with store dedupe intact.
        if written {
            state.cursors.insert(
                agent.id.clone(),
                TranscriptCursor {
                    source,
                    path,
                    length,
                    modified,
                },
            );
        } else {
            state.cursors.remove(&agent.id);
        }
    }
    // The oldest registration may own the current pane's shared cursor.
    attachment.filter(|pane| state.cursors.values().any(|cursor| cursor.path == pane.transcript))
}

/// Mirror ordinary progress locally and route a mid-turn answer to its verified sender.
fn mirror_note(
    root: &Path,
    session: &str,
    agent: &cas_types::Agent,
    publisher_ids: &[&str],
    note: transcript::ProgressNote,
    questions: Vec<i64>,
    published: &mut HashSet<String>,
) -> bool {
    let key = format!("commander-mirror:{session}:{}:note:{}", agent.id, note.key);
    if published.contains(&key) {
        return true;
    }
    let text = crate::ai_enrichment::redact_secrets(note.text).0;
    if !text.is_empty() && (!questions.is_empty() || !no_action_reply(&text)) {
        let attachments = match resolve_mirrored_inline_attachments(
            root,
            session,
            publisher_ids,
            &text,
        ) {
            Ok(attachments) => attachments,
            Err(error) => {
                tracing::warn!(%error, "could not verify progress note inline artifact attachments");
                return false;
            }
        };
        let (session, key, supervisor) = (session.to_owned(), key.clone(), agent.name.clone());
        if let Err(error) = write_queue(root, move |queue| {
            let mut destination = None;
            let mut answered_ids = Vec::new();
            for id in questions.into_iter().rev() {
                let Some(row) = queue.queued_prompt(id)? else { continue };
                let Some(device) = row.origin.as_ref().and_then(cas_store::QueueOrigin::verified_device_id)
                    else { continue };
                if row.factory_session.as_deref() != Some(&session)
                    || (row.target != "supervisor" && row.target != supervisor)
                    || !row.source.starts_with("commander:")
                    || queue.supervisor_answered(&session, id)?
                {
                    continue;
                }
                match &destination {
                    None => destination = Some((id, device.to_owned())),
                    Some((_, primary_device)) if primary_device == device => answered_ids.push(id),
                    _ => {}
                }
            }
            answered_ids.reverse();
            let (kind, reply_to, device) = match destination.as_ref() {
                Some((id, device)) => (crate::factory::OperatorTurnKind::Answer, Some(*id), device.as_str()),
                None if no_action_reply(&text) => return Ok(None),
                None => (crate::factory::OperatorTurnKind::Progress, None, "*"),
            };
            let summary: String = text.lines().next().unwrap_or("").chars().take(120).collect();
            let payload = serde_json::json!({
                "schema_version": 2, "reply_to": reply_to, "message": text, "summary": summary,
                "device_id": device, "kind": kind, "answered_ids": answered_ids, "attachments": [],
            });
            queue.mirror_supervisor_turn(&session, &key, note.at, note.at, &payload.to_string(),
                &summary, device, kind.as_str(), &attachments)
        }) {
            tracing::warn!(%error, "supervisor progress note queue write failed");
            return false;
        }
    }
    published.insert(key);
    true
}

/// Resolve only inline `![alt](artifact:<id>)` images that were published with
/// verified supervisor/session authority for this project and session.
/// Markdown prose is a candidate selector only, never authorization.
fn resolve_mirrored_inline_attachments(
    root: &Path,
    session: &str,
    publisher_ids: &[&str],
    text: &str,
) -> cas_store::Result<Vec<cas_types::ArtifactRef>> {
    let candidates = inline_artifact_image_ids(text);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let store = cas_store::SqliteArtifactStore::open(root)?;
    let mut attachments = Vec::new();
    for id in candidates {
        let Some(record) =
            store.get_published_by_supervisor_session(&id, session, publisher_ids)?
        else {
            continue;
        };
        if record.revocation.is_some()
            || !cas_factory_ops::artifacts::is_preview_image(&record.mime)
        {
            continue;
        }
        let servable = matches!(
            (record.status.as_str(), record.cloud_artifact_id.as_deref()),
            ("committed", Some(cloud_id)) if !cloud_id.trim().is_empty()
        ) || matches!(
            (record.status.as_str(), record.cloud_artifact_id.as_deref()),
            ("local", None)
        );
        if !servable {
            continue;
        }
        let artifact_ref = cas_types::ArtifactRef {
            artifact_id: record.id,
            name: record.name,
            mime: record.mime,
            size_bytes: record.size_bytes,
            sha256: record.sha256,
        };
        if artifact_ref.validate().is_ok() {
            attachments.push(artifact_ref);
        }
    }
    Ok(attachments)
}

/// Extract candidate artifact ids from Commander's inline image syntax
/// (`![alt](artifact:<id>)`), skipping fenced code blocks and inline code.
fn inline_artifact_image_ids(source: &str) -> Vec<String> {
    if !source.contains("artifact:") {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_block_artifact_images(source, true, &mut seen, &mut out);
    out
}

fn collect_block_artifact_images(
    source: &str,
    parse_callouts: bool,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if let Some((marker, open_len)) = is_opening_fence(line) {
            index += 1;
            while index < lines.len() && !is_closing_fence(lines[index], marker, open_len) {
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            continue;
        }
        if let Some(heading) = strip_heading_prefix(line) {
            extract_inline_artifact_images(heading, seen, out);
            index += 1;
            continue;
        }
        if parse_callouts && is_callout_start(line) {
            index += 1;
            let mut body = Vec::new();
            while index < lines.len() {
                let Some(stripped) = strip_quote_prefix(lines[index]) else {
                    break;
                };
                body.push(stripped);
                index += 1;
            }
            collect_block_artifact_images(&body.join("\n"), false, seen, out);
            continue;
        }
        if let Some(content) = strip_list_marker(line) {
            extract_inline_artifact_images(content, seen, out);
            index += 1;
            while index < lines.len()
                && !lines[index].trim().is_empty()
                && strip_list_marker(lines[index]).is_none()
                && lines[index].starts_with(|c: char| c.is_whitespace())
            {
                index += 1;
            }
            continue;
        }
        let mut paragraph = Vec::new();
        while index < lines.len()
            && !lines[index].trim().is_empty()
            && !is_block_start(lines[index], parse_callouts)
        {
            paragraph.push(lines[index]);
            index += 1;
        }
        if paragraph.is_empty() {
            paragraph.push(line);
            index += 1;
        }
        extract_inline_artifact_images(&paragraph.join("\n"), seen, out);
    }
}

fn parse_fence(line: &str) -> Option<(u8, usize, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let marker = *bytes.get(i)?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let start = i;
    while i < bytes.len() && bytes[i] == marker {
        i += 1;
    }
    let len = i - start;
    (len >= 3).then_some((marker, len, &line[i..]))
}

fn is_opening_fence(line: &str) -> Option<(u8, usize)> {
    let (marker, len, rest) = parse_fence(line)?;
    (!(marker == b'`' && rest.contains('`'))).then_some((marker, len))
}

fn is_closing_fence(line: &str, open_marker: u8, open_len: usize) -> bool {
    parse_fence(line).is_some_and(|(marker, len, rest)| {
        marker == open_marker && len >= open_len && rest.trim().is_empty()
    })
}

fn strip_heading_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let leading_ws = line.len() - trimmed.len();
    if line[..leading_ws].chars().count() > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() {
        return Some("");
    }
    let after = rest.trim_start();
    (after.len() < rest.len()).then_some(after)
}

fn strip_quote_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let leading_ws = line.len() - trimmed.len();
    if line[..leading_ws].chars().count() > 3 {
        return None;
    }
    let rest = trimmed.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')).unwrap_or(rest))
}

fn is_callout_start(line: &str) -> bool {
    let Some(rest) = strip_quote_prefix(line) else {
        return false;
    };
    let rest = rest.trim_end_matches([' ', '\t']);
    rest.eq_ignore_ascii_case("[!NOTE]")
        || rest.eq_ignore_ascii_case("[!WARNING]")
        || rest.eq_ignore_ascii_case("[!CAUTION]")
}

fn strip_list_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = if let Some(after) = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('+'))
        .or_else(|| trimmed.strip_prefix('*'))
    {
        after
    } else {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let after_digits = &trimmed[digits..];
        after_digits
            .strip_prefix('.')
            .or_else(|| after_digits.strip_prefix(')'))?
    };
    let content = rest.trim_start();
    (content.len() < rest.len()).then_some(content)
}

fn is_block_start(line: &str, parse_callouts: bool) -> bool {
    is_opening_fence(line).is_some()
        || strip_heading_prefix(line).is_some()
        || (parse_callouts && is_callout_start(line))
        || strip_list_marker(line).is_some()
}

fn is_safe_https_link(url: &str) -> bool {
    url.len() >= 8
        && url[..8].eq_ignore_ascii_case("https://")
        && !url.chars().any(|c| c.is_whitespace() || c == '<' || c == '>')
}

fn parse_artifact_image_url(raw: &str) -> Option<&str> {
    let value = raw.trim();
    let id = value.strip_prefix("artifact:")?;
    if id.is_empty()
        || id.len() > 200
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    Some(id)
}

fn extract_inline_artifact_images(
    source: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    let bytes = source.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'`'
            && let Some(rel_close) = source[index + 1..].find('`')
            && rel_close > 0
        {
            index = index + 1 + rel_close + 1;
            continue;
        }
        if bytes[index] == b'!'
            && bytes.get(index + 1) == Some(&b'[')
            && let Some(rel_label_end) = source[index + 2..].find("](")
        {
            let label_end = index + 2 + rel_label_end;
            if let Some(rel_url_end) = source[label_end + 2..].find(')') {
                let url_end = label_end + 2 + rel_url_end;
                if url_end > label_end + 2 {
                    if let Some(id) = parse_artifact_image_url(&source[label_end + 2..url_end])
                        && seen.insert(id.to_owned())
                    {
                        out.push(id.to_owned());
                    }
                    index = url_end + 1;
                    continue;
                }
            }
        }
        if bytes[index] == b'['
            && let Some(rel_label_end) = source[index + 1..].find("](")
        {
            let label_end = index + 1 + rel_label_end;
            if label_end > index + 1
                && let Some(rel_url_end) = source[label_end + 2..].find(')')
            {
                let url_end = label_end + 2 + rel_url_end;
                if url_end >= label_end + 2 {
                    let label = &source[index + 1..label_end];
                    let url = &source[label_end + 2..url_end];
                    if is_safe_https_link(url) {
                        extract_inline_artifact_images(label, seen, out);
                    }
                    index = url_end + 1;
                    continue;
                }
            }
        }
        let ch_len = source[index..].chars().next().map_or(1, char::len_utf8);
        index += ch_len;
    }
}

/// PreInvocation and inbox_poll deliver outside USER_INPUT. Never interpret
/// arbitrary tool output as a Commander envelope. Match the queue's body
/// receipts to the latest turn covering their second (agy truncates stamps).
fn bind_agy_deliveries(
    queue: &dyn PromptQueueStore,
    session: &str,
    name: &str,
    turns: &mut [transcript::CompletedTurn],
) -> cas_store::Result<()> {
    let (Some(first), Some(last)) = (turns.first(), turns.last()) else { return Ok(()) };
    let end = last.completed_at + chrono::Duration::seconds(1);
    let receipts = queue.supervisor_body_receipts(session, name, first.started_at, end)?;
    for (at, id) in receipts {
        let index = turns.partition_point(|turn| turn.started_at <= at);
        if let Some(turn) = turns[..index].last_mut()
            && at.timestamp() <= turn.completed_at.timestamp()
        {
            // Body renders follow the original pane envelope, oldest first.
            turn.commander_ids.push(id);
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
fn mirror_supervisor_replies(
    root: &Path,
    project_path: &Path,
    session: &str,
    queue: &dyn PromptQueueStore,
) {
    let agents = crate::store::open_agent_store(root)
        .ok()
        .and_then(|store| store.list(None).ok())
        .unwrap_or_default();
    scan_supervisor_replies(
        root,
        project_path,
        session,
        queue,
        &agents,
        &mut MirrorScanState::default(),
    );
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
