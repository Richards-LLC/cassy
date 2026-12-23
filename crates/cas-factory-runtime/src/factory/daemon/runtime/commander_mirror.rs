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

mod transcript;

use transcript::{
    CodexTurnHead, claude_transcript_window, codex_transcript_window, completed_turns,
    progress_notes, terminal_inputs, text_blocks, transcript_tail,
};

const MAX_REPLY_CHARS: usize = 4_000;
const UNBOUND_CODEX_RETRY: Duration = Duration::from_secs(1);
const MAX_UNBOUND_CODEX_RETRY: Duration = Duration::from_secs(30);
const FINALIZED_RECEIPT_POLL: Duration = Duration::from_secs(30);
/// How far from a turn's start a recorded terminal question may be and still
/// be the question that turn answers (cas-5c89).
const TERMINAL_TURN_MATCH_SECS: i64 = 120;

fn bounded_reply(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_REPLY_CHARS {
        return text.to_owned();
    }
    let cut: String = text.chars().take(MAX_REPLY_CHARS - 2).collect();
    let cut = cut.rsplit_once('\n').map(|(head, _)| head).unwrap_or(&cut);
    format!("{cut}\n…")
}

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
        // A CLI resume already opened the window. Don't move it forward to
        // this poll and discard replies completed since that config save.
        // A later raw-file opt-out still needs the observed-poll fallback.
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
    pub published_inputs: HashSet<i64>,
    pub published_answers: HashSet<String>,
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

/// cas-c1598: the rollout an eagerly registered (unbound) Codex supervisor is
/// writing, chosen by the same cwd and envelope-ownership rule the mirror uses.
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
    // cas-bfe3: two registrations of one pane share a transcript. The oldest
    // registration owns its turns, so each answer reaches Commander once.
    supervisors.sort_by(|a, b| (a.registered_at, &a.id).cmp(&(b.registered_at, &b.id)));
    let mut mirrored_paths = HashSet::new();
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
                // cas-4735: eagerly registered factory Codex ids are synthetic.
                // Never cache a same-cwd guess before this pane's rollout exists.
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
            // cas-ce9d: name an unreadable supervisor once per source rather
            // than leaving its pane answers silently unmirrored. An unbound
            // Codex rollout is expected while the pane boots.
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
        if !mirrored_paths.insert(path.clone()) {
            state.cursors.remove(&agent.id);
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            state.cursors.remove(&agent.id);
            continue;
        };
        let length = metadata.len();
        let modified = metadata.modified().ok();
        if cached.is_some_and(|cursor| {
            cursor.path == path
                && cursor.length == length
                && cursor.modified == modified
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
            match queue.record_terminal_transcript_turn(session, session_id, &scoped(&input.key), &input.prompt, input.at) {
                Ok(id) if !state.published_inputs.contains(&id) => {
                    // Hook-created rows also need their first live broadcast.
                    // Read on this job's store lane, just like QueueStamp.
                    match queue.queued_prompt(id).and_then(|row| match row {
                        Some(row) => super::queue_and_events::commander_history_send(queue, row, session),
                        None => Ok(None),
                    }) {
                        Ok(Some(message)) => {
                            state.operator_messages.push(message);
                            state.published_inputs.insert(id);
                        }
                        _ => written = false,
                    }
                }
                Ok(_) => {}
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
        let mut notes = progress_notes(&values, cli).into_iter()
            .filter(|note| note.at >= notes_since).peekable();
        'turn: for turn in turns {
            // Rows are read back in the order they are written.
            while let Some(note) = notes.next_if(|note| note.at < turn.completed_at) {
                written &= mirror_note(queue, session, &agent.id, note, &mut state.published_notes);
            }
            if resumed_since.is_some_and(|floor| turn.completed_at < floor) {
                continue;
            }
            // cas-5c89: the answer to a question the operator typed in the
            // terminal threads under that question, and is mirrored even if it
            // completed before mirroring started; other turns are not
            // backfilled, so first activation never floods an old transcript.
            let terminal_question = match turn.prompt.as_deref()
                .filter(|prompt| !cas_workflow::mail_text::is_harness_prompt(prompt))
                .map(|prompt| queue.terminal_operator_turn_near(
                    session, prompt, turn.started_at, TERMINAL_TURN_MATCH_SECS,
                )).transpose()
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
                if row.factory_session.as_deref() == Some(session)
                    && row.origin.as_ref().and_then(cas_store::QueueOrigin::verified_device_id).is_some()
                    && row.source.starts_with("commander:")
                    && (row.target == "supervisor" || row.target == agent.name)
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
            let device = prior
                .as_ref()
                .and_then(|row| {
                    row.origin
                        .as_ref()
                        .and_then(cas_store::QueueOrigin::verified_device_id)
                })
                .unwrap_or("*");
            let text = bounded_reply(&crate::ai_enrichment::redact_secrets(turn.text).0);
            if text.is_empty()
                || (prior.is_none() && terminal_question.is_none() && no_action_reply(&text)) {
                continue;
            }
            let summary: String = text
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect();
            let kind = if prior.is_some() || terminal_question.is_some() {
                crate::factory::OperatorTurnKind::Answer
            } else {
                crate::factory::OperatorTurnKind::Status
            };
            let reply_to = prior.as_ref().map(|row| row.id).or(terminal_question);
            if let Some(primary) = reply_to {
                answered.remove(&primary);
            }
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
                attachments: Vec::new(),
                reply_to_session: None,
                task_id: None,
            };
            let Ok(encoded) = serde_json::to_string(&payload) else {
                written = false;
                continue;
            };
            let key = format!("commander-mirror:{}:{}:{}", session, agent.id, scoped(&turn.key));
            // gate[N-34 notice]: Commander supervisor-turn mirror
            match queue.mirror_supervisor_turn(
                session,
                &key,
                turn.started_at,
                turn.completed_at,
                &encoded,
                &summary,
                device,
                kind.as_str(),
            ) {
                Err(error) => {
                    written = false;
                    tracing::warn!(%error, "supervisor Commander mirror queue write failed");
                }
                // An explicit answer may already have reached the device.
                // Refresh its inputs without changing that immutable reply.
                Ok(created) if reply_to.is_some() && state.published_answers.insert(key) => {
                    if created.is_none() {
                        for id in reply_to.into_iter().chain(payload.answered_ids) {
                            state.receipt_next_poll.remove(&id);
                            state.pending_operator_receipts.insert(id);
                        }
                    }
                }
                Ok(_) => {}
            }
        }
        for note in notes {
            written &= mirror_note(queue, session, &agent.id, note, &mut state.published_notes);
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

/// Queue one progress note for every paired device. It answers nothing, so it
/// carries no reply id. False when the row could not be written.
fn mirror_note(
    queue: &dyn PromptQueueStore,
    session: &str,
    agent_id: &str,
    note: transcript::ProgressNote,
    published: &mut HashSet<String>,
) -> bool {
    let key = format!("commander-mirror:{session}:{agent_id}:note:{}", note.key);
    if published.contains(&key) {
        return true;
    }
    let text = bounded_reply(&crate::ai_enrichment::redact_secrets(note.text).0);
    if !text.is_empty() && !no_action_reply(&text) {
        let kind = crate::factory::OperatorTurnKind::Progress;
        let summary: String = text.lines().next().unwrap_or("").chars().take(120).collect();
        let payload = serde_json::json!({
            "schema_version": 2, "reply_to": null, "message": text, "summary": summary,
            "device_id": "*", "kind": kind, "attachments": [],
        });
        if let Err(error) = queue.mirror_supervisor_turn(
            session, &key, note.at, note.at, &payload.to_string(), &summary, "*", kind.as_str(),
        ) {
            tracing::warn!(%error, "supervisor progress note queue write failed");
            return false;
        }
    }
    published.insert(key);
    true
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
