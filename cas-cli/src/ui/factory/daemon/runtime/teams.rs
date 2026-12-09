//! Native Agent Teams integration for factory daemon.
//!
//! Manages Claude Code's native Agent Teams file structure:
//! - `$CLAUDE_CONFIG_DIR/teams/{team-name}/config.json` — team member registry
//! - `$CLAUDE_CONFIG_DIR/teams/{team-name}/inboxes/{agent-name}.json` — per-agent inbox files
//!
//! `$CLAUDE_CONFIG_DIR` defaults to `~/.claude`; two-account machines run
//! sessions under e.g. `~/.claude-alt` and the team tree must follow (cas-3585).
//!
//! This replaces the old prompt_queue + mux.inject (PTY stdin injection) transport
//! with native Teams mailbox writes that Claude Code polls internally.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Colors assigned to team members (matches Claude Code's palette).
const AGENT_COLORS: &[&str] = &["green", "blue", "yellow", "cyan", "magenta", "red", "white"];

/// The director agent name registered in the team config.
/// The daemon uses this identity when writing system/auto-prompt messages
/// to agent inboxes so that Claude Code recognizes the sender as a valid
/// team member.
pub const DIRECTOR_AGENT_NAME: &str = "director";

/// The inbox color used for director (automated coordinator) messages.
///
/// Must match the `color` field written to config.json for the director
/// `TeamMember` entry in [`TeamsManager::init_team_config`]. When
/// [`super::delivery::FactoryDaemon::deliver_to_worker`] calls
/// [`TeamsManager::write_to_inbox`] on behalf of the director it passes
/// this constant explicitly so the advertised color matches the config
/// record (cas-405f D-4).
pub const DIRECTOR_AGENT_COLOR: &str = "white";

/// Content-dedupe for identical (from, text) inbox writes (cas-7f57, cas-73c8).
///
/// The daemon can re-fire the same auto-prompt (e.g. "You have been assigned
/// cas-X") via event-detector resets, prompt_queue retries, outbox replays,
/// or SendMessage auto-route + native dual-write. A time-bounded window
/// (previously 10 minutes) still re-delivered handled messages after the
/// window expired with no redelivery marker (cas-73c8).
///
/// Guard: if the target's inbox already contains an identical `from` + `text`
/// entry (any age, still present in the file), skip the append. Intentional
/// redelivery must change the payload or include an explicit redelivery
/// marker so the text is no longer identical. Retention pruning eventually
/// drops old entries and allows a fresh identical send after cleanup.

/// Retention window for messages in the inbox file (task cas-7f57).
///
/// Inbox files are append-only today and `read: false` is never flipped to
/// true (see history comment on the field). Without pruning, every session
/// boot replays the entire accumulated history to Claude Code. On every
/// write we drop messages older than this window so the file stays bounded
/// and stale messages cannot haunt future sessions.
const INBOX_RETENTION: chrono::Duration = chrono::Duration::hours(2);

/// A single message in a Teams inbox file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxMessage {
    pub from: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub timestamp: String,
    pub color: String,
    pub read: bool,
    /// cas-ed6c: worker name a `WorkerIdle`-class alert concerns, if this
    /// row is one. `None` for every other message kind.
    ///
    /// WHY THIS EXISTS: `write_to_inbox` is a plain append to a file Claude
    /// Code only polls at ITS OWN turn boundaries (see `deliver_to_worker`'s
    /// doc comment on `TeamsInbox` delivery) — and `read` is never flipped
    /// to `true` by production code (see the field above), so a written row
    /// sits here, unmodified, until the recipient happens to read it. A
    /// `WorkerIdle` alert is generated and revalidated against LIVE state
    /// at write time (`revalidate_event_for_delivery_with_context`), but
    /// that only proves it was true THEN — if the named worker is
    /// subsequently assigned real work before the recipient's next turn
    /// boundary (which can be minutes away if the recipient is mid-turn),
    /// the already-written row is stale and nothing retracts it. Live
    /// incident: three workers (`interrupt-fixer`/`close-guardrail`/
    /// `activity-clock`) were announced idle/ready in one batch ~7 minutes
    /// after each had a genuine InProgress assignment — the alert content
    /// was true at ~21:22Z (before assignment) and false by the time the
    /// supervisor's client actually surfaced it at ~21:29Z.
    ///
    /// `prune_stale_idle_alerts` uses this tag to retract a queued alert
    /// proactively, before the recipient ever sees it, instead of relying
    /// on generation-time revalidation alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retract_worker: Option<String>,
    /// cas-e48f: task id a MERGE REQUIRED / `AwaitingMerge` alert concerns,
    /// if this row is one. `None` for every other message kind, including
    /// plain `WorkerIdle` rows (those use `retract_worker` instead).
    ///
    /// FOLLOW-ON to `retract_worker` above: MERGE REQUIRED alerts ride the
    /// identical write-once-and-stale mechanism, but the correct staleness
    /// predicate is NOT "has the named worker gained a real assignment" —
    /// a worker can be reassigned to other work while its OWN merge is
    /// still genuinely outstanding (that must stay queued), and a merge can
    /// land while the worker sits idle with no new assignment at all (that
    /// must be retracted). The live incident this fixes: an alert quoting
    /// "Live evidence: 1 unmerged commit... checked against epic tip
    /// 811377c" was delivered AFTER the merge had already landed at a newer
    /// tip — `worker_now_has_real_assignment` would not have caught this,
    /// since the worker never got a new task.
    ///
    /// `prune_stale_merge_alerts` re-checks this task's live unmerged-commit
    /// count against the CURRENT epic tip (re-read at sweep time, never the
    /// tip captured when the row was written) and retracts the row when the
    /// merge has already landed or the task is no longer `AwaitingMerge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retract_task: Option<String>,
    /// Epic id for an `EpicAllSubtasksClosed` notification. This occurrence
    /// identity lets a later director tick retract the unread row only when
    /// live state positively proves the epic has closed or a subtask reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retract_epic: Option<String>,
}

/// Team member entry in config.json.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub agent_id: String,
    pub name: String,
    pub agent_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_mode_required: Option<bool>,
    pub joined_at: u64,
    pub tmux_pane_id: String,
    pub cwd: String,
    #[serde(default)]
    pub subscriptions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_type: Option<String>,
}

/// Team config.json structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamConfig {
    pub name: String,
    pub description: String,
    pub created_at: u64,
    pub lead_agent_id: String,
    pub lead_session_id: String,
    pub members: Vec<TeamMember>,
    /// CAS ownership, independent of the HOME of a later cleanup process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cas_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cas_daemon_pid: Option<u32>,
}

struct InboxFileLock<'a> {
    file: &'a std::fs::File,
    path: &'a std::path::Path,
}

impl<'a> InboxFileLock<'a> {
    /// Releases the lock [`open_locked_inbox`] took on `file` when dropped.
    fn held(file: &'a std::fs::File, path: &'a std::path::Path) -> Self {
        Self { file, path }
    }
}

/// cas-c312: the file every CAS inbox writer locks, beside the inbox and
/// never renamed or removed. [`replace_inbox_file`] swaps the inbox itself,
/// so a lock on the inbox would be left on a replaced file while the next
/// writer locked the new one. A hidden `.cas-lock` name stays clear of
/// `*.json` inbox scans and of a `<inbox>.lock` that other tools may use.
pub(crate) fn inbox_lock_path(path: &std::path::Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.cas-lock"))
}

/// cas-c312: takes the exclusive lock that serializes CAS writers of `path`,
/// blocking until it is free. There is no retry or give-up path: the lock file
/// is stable, so holding it always means holding the inbox. Callers unlock
/// through [`InboxFileLock`].
pub(crate) fn open_locked_inbox(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    let lock_path = inbox_lock_path(path);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    if let Err(error) = fs2::FileExt::lock_exclusive(&file) {
        anyhow::bail!("Failed to lock inbox file {:?}: {}", path, error);
    }
    Ok(file)
}

/// cas-c312: writes an inbox as a whole new file renamed over `path`. Inbox
/// readers take no lock (the harness, `inbox_has_unread_copy`,
/// `unread_alerts`); truncating and then writing in place let one parse an
/// empty file (CI run 38948837325). Hold the lock from
/// [`open_locked_inbox`] across the read-modify-replace.
pub(crate) fn replace_inbox_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    if let Ok(existing) = std::fs::metadata(path) {
        file.as_file().set_permissions(existing.permissions())?;
    }
    file.write_all(contents)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

impl Drop for InboxFileLock<'_> {
    fn drop(&mut self) {
        if let Err(error) = fs2::FileExt::unlock(self.file) {
            // Never panic in Drop: this may run while propagating the
            // serialize/write error that caused us to leave the critical
            // section. A second panic during unwinding would abort Cassy.
            tracing::error!(
                inbox_path = %self.path.display(),
                error = %error,
                "failed to release teams inbox lock"
            );
        }
    }
}

/// Which unread inbox row a retraction judged (review round 1, M6): the
/// row's timestamp, sender and a hash of its text. A row written after the
/// decision has a different identity, so it is never removed by it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AlertIdentity {
    timestamp: String,
    from: String,
    text_hash: u64,
}

impl AlertIdentity {
    fn of(message: &InboxMessage) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        message.text.hash(&mut hasher);
        Self {
            timestamp: message.timestamp.clone(),
            from: message.from.clone(),
            text_hash: hasher.finish(),
        }
    }
}

/// One unread row that carries a retraction tag, read without the inbox lock
/// (factory loop v2, cas-d2a2). A retraction decides from these before it
/// takes the lock, so a slow freshness check (git) never runs while the lock
/// is held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnreadAlert {
    pub(crate) identity: AlertIdentity,
    pub(crate) retract_worker: Option<String>,
    pub(crate) retract_task: Option<String>,
    pub(crate) retract_epic: Option<String>,
}

/// Rows removed by one retraction, per alert kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retracted {
    pub(crate) idle: usize,
    pub(crate) merge: usize,
    pub(crate) epic: usize,
}

/// Prunes one session's Teams inboxes from a job lane. Cheap to clone and
/// `Send`; holds no lock between calls.
#[derive(Debug, Clone)]
pub(crate) struct InboxPruner {
    inboxes_dir: PathBuf,
}

impl InboxPruner {
    #[cfg(test)]
    pub(crate) fn for_dir(inboxes_dir: PathBuf) -> Self {
        Self { inboxes_dir }
    }

    /// `target`'s unread rows that carry a retraction tag, read without the
    /// lock. A missing or unreadable inbox has none.
    pub(crate) fn unread_alerts(&self, target: &str) -> Vec<UnreadAlert> {
        let path = self.inboxes_dir.join(format!("{target}.json"));
        let messages: Vec<InboxMessage> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_default();
        messages
            .iter()
            .filter(|message| {
                !message.read
                    && (message.retract_worker.is_some()
                        || message.retract_task.is_some()
                        || message.retract_epic.is_some())
            })
            .map(|message| UnreadAlert {
                identity: AlertIdentity::of(message),
                retract_worker: message.retract_worker.clone(),
                retract_task: message.retract_task.clone(),
                retract_epic: message.retract_epic.clone(),
            })
            .collect()
    }

    /// Remove exactly the judged rows `stale` names that are still unread,
    /// under the inbox lock (review round 1, M6). Rows written or read since
    /// the decision stay.
    pub(crate) fn retract_exact(
        &self,
        target: &str,
        stale: &std::collections::HashSet<AlertIdentity>,
    ) -> anyhow::Result<Retracted> {
        let mut retracted = Retracted::default();
        if stale.is_empty() {
            return Ok(retracted);
        }
        let inbox_path = self.inboxes_dir.join(format!("{target}.json"));
        if !inbox_path.exists() {
            return Ok(retracted);
        }
        TeamsManager::with_exclusive_inbox_lock(&inbox_path, || {
            let mut messages: Vec<InboxMessage> = {
                let content =
                    std::fs::read_to_string(&inbox_path).unwrap_or_else(|_| "[]".to_string());
                serde_json::from_str(&content).unwrap_or_default()
            };
            let before = messages.len();
            messages.retain(|message| {
                if message.read || !stale.contains(&AlertIdentity::of(message)) {
                    return true;
                }
                let kind = if message.retract_worker.is_some() {
                    retracted.idle += 1;
                    "WorkerIdle"
                } else if message.retract_task.is_some() {
                    retracted.merge += 1;
                    "MergeRequired"
                } else {
                    retracted.epic += 1;
                    "EpicAllSubtasksClosed"
                };
                tracing::info!(
                    target: "cas::coordination",
                    stage = "retract_stale_alert",
                    channel = "teams_inbox",
                    alert_kind = kind,
                    target_agent = target,
                    "retracting a queued alert judged stale by a fresh read before it was read"
                );
                false
            });
            if messages.len() != before {
                let json = serde_json::to_string_pretty(&messages)?;
                replace_inbox_file(&inbox_path, json.as_bytes())?;
            }
            Ok(retracted)
        })
    }
}

/// The lock/read/retain/write body shared by every stale-row prune.
#[cfg(test)]
fn prune_stale_rows_in(
    inboxes_dir: &std::path::Path,
    target: &str,
    extract_key: impl Fn(&InboxMessage) -> Option<&str>,
    is_stale: impl Fn(&str) -> bool,
    alert_kind: &'static str,
    log_reason: &'static str,
) -> anyhow::Result<usize> {
    let inbox_path = inboxes_dir.join(format!("{}.json", target));
    if !inbox_path.exists() {
        return Ok(0);
    }

    TeamsManager::with_exclusive_inbox_lock(&inbox_path, || {
        let mut messages: Vec<InboxMessage> = {
            let content =
                std::fs::read_to_string(&inbox_path).unwrap_or_else(|_| "[]".to_string());
            serde_json::from_str(&content).unwrap_or_default()
        };

        let before = messages.len();
        messages.retain(|m| {
            if m.read {
                return true;
            }
            match extract_key(m) {
                Some(key) if is_stale(key) => {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "retract_stale_alert",
                        channel = "teams_inbox",
                        alert_kind = alert_kind,
                        key = %key,
                        target_agent = target,
                        reason = log_reason,
                        "retracting queued alert before this row was read"
                    );
                    false
                }
                _ => true,
            }
        });
        let removed = before - messages.len();

        if removed > 0 {
            let json = serde_json::to_string_pretty(&messages)?;
            replace_inbox_file(&inbox_path, json.as_bytes())?;
        }

        Ok(removed)
    })
}

/// Manages the native Agent Teams file structure for a factory session.
pub struct TeamsManager {
    team_name: String,
    teams_dir: PathBuf,
    inboxes_dir: PathBuf,
    // Keep the spawn roster in the daemon, outside the deletable Claude tree.
    config: std::sync::Mutex<Option<TeamConfig>>,
}

/// Resolve the Claude config dir that owns the teams tree, from an explicit
/// `CLAUDE_CONFIG_DIR` value plus the home directory (cas-3585).
///
/// Claude Code reads `$CLAUDE_CONFIG_DIR/teams/...` when the variable is set,
/// so a factory launched by `cas claude alt` (which exports
/// `CLAUDE_CONFIG_DIR=~/.claude-alt` into this process before anything spawns)
/// must write its team dir, inboxes and `--settings` files there — otherwise
/// the agents are told about a team directory that does not exist.
///
/// A `~`-prefixed or relative env value is expanded against `home`, matching
/// [`crate::cli::hook::config_gen`] semantics (cas-5b96). Empty/whitespace
/// values fall back to the default `<home>/.claude`.
pub(crate) fn claude_config_dir_from(home: &std::path::Path, env_config_dir: Option<&str>) -> PathBuf {
    match env_config_dir.map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            if let Some(suffix) = raw.strip_prefix('~') {
                let suffix = suffix.trim_start_matches('/');
                if suffix.is_empty() {
                    home.to_path_buf()
                } else {
                    home.join(suffix)
                }
            } else {
                let candidate = PathBuf::from(raw);
                if candidate.is_absolute() {
                    candidate
                } else {
                    home.join(candidate)
                }
            }
        }
        _ => home.join(".claude"),
    }
}

/// `<active claude config dir>/teams` for the current process.
pub(crate) fn teams_root_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let env_config_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    claude_config_dir_from(&home, env_config_dir.as_deref()).join("teams")
}

fn daemon_pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    if pid <= 0 {
        return true;
    }
    // SAFETY: signal 0 probes existence without signalling the process.
    // EPERM and unexpected failures are not evidence that a daemon is dead.
    (unsafe { libc::kill(pid, 0) == 0 })
        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// cas-7aa2 (GH #176): neutralise Claude Code's NATIVE `SendMessage` copies
/// that were written into a config-dir teams tree the factory does not deliver
/// into.
///
/// WHY THIS EXISTS. The `SendMessage` auto-route
/// ([`crate::hooks::handlers::handlers_events::pre_tool`]) enqueues the message
/// onto the Cassy prompt queue and then returns `permissionDecision = "allow"`
/// (cas-73c8, so the sender sees a success receipt instead of an `<error>`
/// envelope). Allow means the harness's own `SendMessage` ALSO runs and appends
/// its own row to `$CLAUDE_CONFIG_DIR/teams/{team}/inboxes/{target}.json` —
/// in the SENDER's config dir.
///
/// When sender and daemon share a config dir that second row is harmless: it
/// lands in the very file the daemon writes to, and the `(from, text)` dedupe
/// guard in [`TeamsManager::write_to_inbox_impl`] collapses the pair (the
/// delivered text is `queued.prompt` verbatim, so the two rows really are
/// byte-identical).
///
/// A worker spawned with an explicit `config_dir` (two-account machines — see
/// `spawn_queue.worker_spec.config_dir`) has NO such luck. Its native copy goes
/// to a tree the daemon never writes to and no factory recipient ever reads,
/// so:
/// - the dedupe guard cannot see it (it only ever looks in the daemon's tree),
/// - nothing consumes it — `read` stays `false` forever, and
/// - retention (see [`INBOX_RETENTION`]) deliberately never prunes unread rows,
///   so the file grows without bound.
///
/// That stranded backlog is live ammunition: the moment any session named like
/// the recipient starts in that config dir under this team name, the harness
/// injects the whole accumulated history as one startup burst.
///
/// THE DISCRIMINATOR. A factory-owned tree always has `config.json` (written by
/// [`TeamsManager::init_team_config`]) alongside the per-role `*-settings.json`
/// files. A tree conjured purely by a native `SendMessage` write has only
/// `inboxes/`. So "no `config.json`" means "the daemon does not deliver here",
/// and every row in it is a native stray.
///
/// WHAT IT DOES. In a non-factory tree, flips `read: true` on unread rows —
/// inert (no harness injects a read row) and now eligible for retention
/// pruning — rather than deleting them, so the evidence survives a support
/// window. It never touches `own_inbox_names`: messages addressed to the
/// calling agent are left exactly as found, because the safe direction for an
/// inbox you might legitimately be the reader of is "do nothing".
///
/// Rows are rewritten through [`serde_json::Value`], NOT [`InboxMessage`]:
/// native rows carry `msgV` / `msg_id` / `type` fields that the typed struct
/// does not model and would silently drop on re-serialize.
///
/// Best-effort throughout — returns the number of rows made inert (0 on any
/// I/O or parse failure). A hook must never fail a tool call over housekeeping.
pub(crate) fn reap_stranded_native_inbox_copies(session: &str, own_inbox_names: &[String]) -> usize {
    reap_stranded_native_inbox_copies_in(&teams_root_dir().join(session), own_inbox_names)
}

/// Testable core of [`reap_stranded_native_inbox_copies`], against an explicit
/// `<teams root>/<session>` directory.
pub(crate) fn reap_stranded_native_inbox_copies_in(
    team_dir: &std::path::Path,
    own_inbox_names: &[String],
) -> usize {
    // The factory's own tree. The daemon delivers here and the dedupe guard
    // works — leave every row alone.
    if team_dir.join("config.json").exists() {
        return 0;
    }

    let inboxes_dir = team_dir.join("inboxes");
    let Ok(entries) = std::fs::read_dir(&inboxes_dir) else {
        return 0;
    };

    let mut reaped = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // Never touch an inbox the caller may legitimately be the reader of.
        if own_inbox_names.iter().any(|name| name == stem) {
            continue;
        }

        reaped += mark_inbox_rows_inert(
            &path,
            "cas-7aa2: marked native SendMessage copies inert in a non-factory teams tree",
        );
    }

    reaped
}

/// Flip `read: false` → `read: true` on every row of one inbox file, returning
/// how many rows were made inert (0 on any I/O or parse failure).
///
/// Shared by the cas-7aa2 non-factory-tree sweep and the cas-c73d mirrored-tree
/// provisioning, so "make a stranded native copy harmless" has exactly one
/// implementation. A read row is inert: no harness injects it, and retention
/// may finally prune it. Rows are rewritten through [`serde_json::Value`], NOT
/// [`InboxMessage`] — native rows carry `msgV` / `msg_id` / `type` fields the
/// typed struct does not model and would silently drop on re-serialize.
fn mark_inbox_rows_inert(path: &std::path::Path, log_message: &'static str) -> usize {
    // Rows go inert at most once; an inbox with nothing unread is never
    // locked or rewritten (and gains no lock file).
    let mark = |content: &str| -> Option<(usize, String)> {
        let mut rows = serde_json::from_str::<Vec<serde_json::Value>>(content).ok()?;
        let mut changed = 0usize;
        for row in rows.iter_mut() {
            let Some(obj) = row.as_object_mut() else {
                continue;
            };
            if obj.get("read").and_then(|v| v.as_bool()) == Some(false) {
                obj.insert("read".to_string(), serde_json::Value::Bool(true));
                changed += 1;
            }
        }
        if changed == 0 {
            return None;
        }
        serde_json::to_string_pretty(&rows).ok().map(|json| (changed, json))
    };
    let Some(_) = std::fs::read_to_string(path).ok().as_deref().and_then(mark) else {
        return 0;
    };
    // Same exclusive-lock discipline as every other inbox mutation. cas-c312:
    // re-read under the lock, so a row written since the check is kept.
    let mut changed = 0usize;
    let write = open_locked_inbox(path)
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|file| {
            let _lock = InboxFileLock::held(&file, path);
            let content = std::fs::read_to_string(path)?;
            let Some((count, json)) = mark(&content) else {
                return Ok(());
            };
            changed = count;
            replace_inbox_file(path, json.as_bytes())
        });
    match write {
        Ok(()) => {
            tracing::debug!(
                target: "cas::coordination",
                stage = "stranded_native_copy_reaped",
                channel = "teams_inbox",
                inbox = %path.file_stem().and_then(|s| s.to_str()).unwrap_or_default(),
                rows = changed,
                path = %path.display(),
                "{log_message}"
            );
            changed
        }
        Err(error) => {
            tracing::debug!(
                path = %path.display(),
                %error,
                "could not rewrite a stranded inbox — leaving it as found"
            );
            0
        }
    }
}

impl TeamsManager {
    /// Create a new TeamsManager for the given factory session.
    ///
    /// The team name is derived from the session name.
    /// Files are stored at `$CLAUDE_CONFIG_DIR/teams/{team-name}/`, defaulting
    /// to `~/.claude/teams/{team-name}/` when no config dir override is set.
    pub fn new(session_name: &str) -> Self {
        let teams_dir = teams_root_dir().join(session_name);
        let inboxes_dir = teams_dir.join("inboxes");

        Self {
            team_name: session_name.to_string(),
            teams_dir,
            inboxes_dir,
            config: std::sync::Mutex::new(None),
        }
    }

    /// Owned in-memory routing/roster snapshot for off-loop inbox work.
    pub(crate) fn snapshot(&self) -> Self {
        Self {
            team_name: self.team_name.clone(),
            teams_dir: self.teams_dir.clone(),
            inboxes_dir: self.inboxes_dir.clone(),
            config: std::sync::Mutex::new(self.config.lock().unwrap().clone()),
        }
    }

    /// Get the team name.
    pub fn team_name(&self) -> &str {
        &self.team_name
    }

    /// cas-c73d (GH #177): a view of THIS team's tree inside a DIFFERENT Claude
    /// config dir — the tree a worker spawned with `config_dir` actually reads.
    ///
    /// WHY THIS EXISTS. `TeamsManager::new` roots every path at
    /// [`teams_root_dir`], i.e. the DAEMON's `CLAUDE_CONFIG_DIR`. A worker
    /// spawned with an explicit `config_dir` (`spawn_queue.worker_spec
    /// .config_dir`, the two-account Slack route) runs its harness with
    /// `CLAUDE_CONFIG_DIR` pointing somewhere else, and Claude Code only ever
    /// polls `$CLAUDE_CONFIG_DIR/teams/{team}/inboxes/{self}.json`. So every
    /// inbox write the daemon made for that worker landed in a file its harness
    /// never opens: normal delivery produced no turn at all and only an urgent
    /// PTY interrupt could reach it.
    ///
    /// Returns `None` when the recipient resolves to the daemon's own tree
    /// (the overwhelmingly common case — nothing to redirect) or when
    /// `config_dir` is empty, so callers can `unwrap_or(primary)` and keep the
    /// single-account path byte-for-byte unchanged.
    pub fn view_for_config_dir(&self, config_dir: Option<&str>) -> Option<Self> {
        let config_dir = config_dir.map(str::trim).filter(|dir| !dir.is_empty())?;
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let teams_dir = claude_config_dir_from(&home, Some(config_dir))
            .join("teams")
            .join(&self.team_name);
        if teams_dir == self.teams_dir {
            return None;
        }
        Some(Self {
            team_name: self.team_name.clone(),
            inboxes_dir: teams_dir.join("inboxes"),
            teams_dir,
            config: std::sync::Mutex::new(self.config.lock().unwrap().clone()),
        })
    }

    /// cas-c73d: make this cross-config-dir view a real delivery tree for
    /// `recipient`, mirroring what `primary` (the daemon's own tree) knows.
    ///
    /// Three things have to be true before a write here is worth anything:
    /// 1. `inboxes/` exists and `recipient`'s file exists — otherwise the first
    ///    delivery races the harness's own lazy creation.
    /// 2. `config.json` matches the factory's. The harness reads the roster
    ///    from ITS config dir; with no roster it invents a phantom `team-lead`
    ///    mailbox (exactly what the 2026-08-08 specimen shows: zen-merlin-47's
    ///    replies piled up in `inboxes/team-lead.json`).
    /// 3. `config.json` is ALSO the discriminator
    ///    [`reap_stranded_native_inbox_copies_in`] uses for "the daemon does
    ///    not deliver here". Mirroring it keeps the cas-7aa2 dead-letter sweep
    ///    consistent with delivery: without it, any agent in that config dir
    ///    would mark this daemon's real, undelivered rows inert.
    ///
    /// Native `SendMessage` strays addressed to `supervisor` / `director` in
    /// this tree are made inert on the way past: neither ever runs here (the
    /// daemon's own tree is elsewhere by construction), so nothing will read
    /// them, and now that `config.json` exists the cas-7aa2 sweep will skip
    /// them forever.
    pub fn provision_mirror_from(&self, primary: &Self, recipient: &str) -> anyhow::Result<()> {
        primary.ensure_team_tree()?;
        std::fs::create_dir_all(&self.inboxes_dir)?;

        let source_config = primary.teams_dir.join("config.json");
        if let Ok(json) = std::fs::read_to_string(&source_config) {
            let mirrored_config = self.teams_dir.join("config.json");
            let stale = std::fs::read_to_string(&mirrored_config)
                .map(|current| current != json)
                .unwrap_or(true);
            if stale {
                std::fs::write(&mirrored_config, &json)?;
            }
        }

        self.ensure_inbox(recipient)?;

        for stray in ["supervisor", DIRECTOR_AGENT_NAME] {
            if stray == recipient {
                continue;
            }
            let path = self.inboxes_dir.join(format!("{stray}.json"));
            if path.exists() {
                mark_inbox_rows_inert(
                    &path,
                    "cas-c73d: made a native SendMessage stray inert in a mirrored teams tree",
                );
            }
        }

        Ok(())
    }

    /// Absolute path of this manager's team directory. Diagnostics only.
    pub fn teams_dir(&self) -> &std::path::Path {
        &self.teams_dir
    }

    /// Format an agent ID: `{name}@{team-name}`.
    pub fn agent_id_for(&self, name: &str) -> String {
        format!("{}@{}", name, self.team_name)
    }

    /// Build a teams_configs HashMap for MuxConfig before agents are spawned.
    ///
    /// This is a static method because it's called before TeamsManager is fully
    /// initialized (before `init_team_config`). It constructs the CLI flags map
    /// that Mux::factory() uses when spawning agent PTYs.
    /// Returns `(configs_map, lead_session_id)`.
    pub fn build_configs_for_mux(
        session_name: &str,
        supervisor_name: &str,
        worker_names: &[String],
    ) -> (
        std::collections::HashMap<String, cas_mux::TeamsSpawnConfig>,
        String,
    ) {
        let mut configs = std::collections::HashMap::new();
        let lead_session_id = uuid::Uuid::new_v4().to_string();

        // Supervisor settings path — auto-allow the filesystem tool families
        // so the supervisor's tool calls don't get forwarded to itself via
        // team permission routing (self-leadership deadlock). Workers get
        // the same treatment below via per-worker settings files (cas-e15d)
        // to avoid the symmetric phantom `team-lead` hang.
        //
        // The file is written *here*, eagerly, because the factory spawns the
        // supervisor PTY during `FactoryApp::new` — which runs *before*
        // `init_team_config` in the daemon boot sequence. If we deferred the
        // write, `claude` would be launched with `--settings <path>` pointing
        // at a file that doesn't yet exist and would silently skip our
        // allowlist, recreating the deadlock. Writing here keeps the
        // invariant "path in TeamsSpawnConfig implies file exists on disk".
        let supervisor_settings_path_buf = Self::supervisor_settings_path_for(session_name);
        let supervisor_settings_path = supervisor_settings_path_buf.to_string_lossy().to_string();
        if let Err(e) = Self::write_supervisor_settings_to(&supervisor_settings_path_buf) {
            // Downgrade to a warning so the factory still boots on transient
            // I/O issues; if the write fails the supervisor falls back to
            // the pre-fix (deadlock-prone) behavior but everything else
            // proceeds and the log makes post-hoc diagnosis obvious.
            tracing::warn!(
                "Failed to pre-write supervisor settings at {:?}: {}",
                supervisor_settings_path_buf,
                e
            );
        }

        // Supervisor — keyed by pane name for PTY lookup, but agent_name is
        // always "supervisor" so Claude identifies as "supervisor" in the team.
        configs.insert(
            supervisor_name.to_string(),
            cas_mux::TeamsSpawnConfig {
                team_name: session_name.to_string(),
                agent_id: format!("supervisor@{}", session_name),
                agent_name: "supervisor".to_string(),
                agent_color: "green".to_string(),
                agent_type: "team-lead".to_string(),
                parent_session_id: None,
                lead_session_id: Some(lead_session_id.clone()),
                settings_path: Some(supervisor_settings_path),
            },
        );

        // Workers — each gets its own per-worker settings file so
        // filesystem tool calls auto-approve instead of escalating to the
        // phantom `team-lead` mailbox. Same eager-write invariant as the
        // supervisor: the file must exist on disk *before* the PTY spawns
        // with `--settings <path>` or claude silently falls back to the
        // stock allowlist.
        for (i, name) in worker_names.iter().enumerate() {
            let worker_settings_path_buf = Self::worker_settings_path_for(session_name, name);
            let worker_settings_path =
                worker_settings_path_buf.to_string_lossy().to_string();
            if let Err(e) = Self::write_worker_settings_to(&worker_settings_path_buf, session_name, name) {
                tracing::warn!(
                    "Failed to pre-write worker settings for {} at {:?}: {}",
                    name,
                    worker_settings_path_buf,
                    e
                );
            }

            configs.insert(
                name.clone(),
                cas_mux::TeamsSpawnConfig {
                    team_name: session_name.to_string(),
                    agent_id: format!("{}@{}", name, session_name),
                    agent_name: name.clone(),
                    agent_color: Self::color_for_index(i).to_string(),
                    agent_type: "general-purpose".to_string(),
                    parent_session_id: Some(lead_session_id.clone()),
                    lead_session_id: None,
                    settings_path: Some(worker_settings_path),
                },
            );
        }

        (configs, lead_session_id)
    }

    /// Compute the on-disk path of the supervisor-only settings file for a
    /// given session name. The file lives alongside `config.json` under
    /// `$CLAUDE_CONFIG_DIR/teams/{session}/supervisor-settings.json` and is written by
    /// [`Self::build_configs_for_mux`] (eagerly, before PTY spawn) and
    /// re-written by [`Self::init_team_config`] (idempotent rewrite after the
    /// team directory is fully populated). See [`supervisor_settings_contents`]
    /// for the allowlist shape.
    pub fn supervisor_settings_path_for(session_name: &str) -> PathBuf {
        teams_root_dir()
            .join(session_name)
            .join("supervisor-settings.json")
    }

    /// Write `supervisor-settings.json` at the given absolute path, creating
    /// the parent directory if needed. Static variant used by
    /// [`Self::build_configs_for_mux`], which runs before any instance of
    /// `TeamsManager` is constructed. Idempotent and safe to call repeatedly.
    pub fn write_supervisor_settings_to(path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(&Self::supervisor_settings_contents())?;
        std::fs::write(path, body)?;
        tracing::info!("Wrote supervisor settings at {:?}", path);
        Ok(())
    }

    /// The JSON body of the supervisor settings file — a Claude Code
    /// `permissions.allow` list that auto-approves the four tool families
    /// whose approvals would otherwise route back to the supervisor itself,
    /// plus a `hooks` block wiring `PreToolUse` and `PermissionRequest` to
    /// `cas hook` so the factory auto-approve handlers actually run.
    ///
    /// Kept tight on purpose: no MCP tools, no network, no shell glob expansion
    /// beyond the base tool name. The deadlock only fires for tools that are
    /// not otherwise auto-allowed, and the factory supervisor already runs
    /// with `--dangerously-skip-permissions`, so this list is the minimum set
    /// observed to produce the routing-deadlock symptom.
    ///
    /// The `hooks` block is the load-bearing belt under Claude Code 2.1.x:
    /// the `permissions.allow` list alone does NOT short-circuit the
    /// team-mode UG9 escalation (see `pre_tool.rs` for the disassembly), so
    /// without these hook entries the supervisor self-deadlocks on every
    /// permission gate that is not otherwise auto-approved.
    pub fn supervisor_settings_contents() -> serde_json::Value {
        let mut body = serde_json::json!({
            "permissions": { "allow": Self::factory_allow_list() },
        });
        body.as_object_mut()
            .expect("object literal")
            .insert("hooks".to_string(), Self::factory_hooks_block());
        body
    }

    /// Compute the on-disk path of a worker's settings file. Lives alongside
    /// `config.json` under `$CLAUDE_CONFIG_DIR/teams/{session}/{worker_name}-settings.json`.
    /// Mirrors [`Self::supervisor_settings_path_for`] — same eager-write
    /// invariant applies.
    pub fn worker_settings_path_for(session_name: &str, worker_name: &str) -> PathBuf {
        teams_root_dir()
            .join(session_name)
            .join(format!("{worker_name}-settings.json"))
    }

    /// Write a worker settings file at the given absolute path, creating the
    /// parent directory if needed. Idempotent. Written at every spawn and
    /// recycle, so its sandbox grants `worker`'s current tasks (cas-f157).
    pub fn write_worker_settings_to(
        path: &std::path::Path,
        session: &str,
        worker: &str,
    ) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut body = Self::worker_settings_contents();
        let cas_root = crate::store::find_cas_root().ok();
        if let Some(plugins) = cas_root
            .as_deref()
            .and_then(std::path::Path::parent)
            .and_then(crate::claude_lsp::enabled_plugins)
        {
            body["enabledPlugins"] = plugins;
        }
        // cas-3751a: the launch adds the checkout's exact paths to this block
        // and removes the launch inputs.
        if let Some((sandbox, launch)) = cas_root.as_deref().and_then(|root| {
            crate::worker_sandbox_profile::worker_sandbox_settings(root, Some(session), worker)
        }) {
            body["sandbox"] = sandbox;
            body[cas_mux::worker_sandbox::LAUNCH_KEY] = launch;
        }
        let body = serde_json::to_string_pretty(&body)?;
        std::fs::write(path, body)?;
        tracing::info!("Wrote worker settings at {:?}", path);
        Ok(())
    }

    /// JSON body of a worker settings file. Covers the filesystem tool
    /// families whose approvals would otherwise escalate to the phantom
    /// `team-lead` mailbox (agentType misread as name, upstream) and hang.
    ///
    /// Kept to the same shape as [`Self::supervisor_settings_contents`] so
    /// both roles share one surface area review. Any tool added here should
    /// also be added to the supervisor list unless we have a specific reason
    /// to diverge.
    pub fn worker_settings_contents() -> serde_json::Value {
        let mut body = serde_json::json!({
            "permissions": { "allow": Self::factory_allow_list() },
        });
        body.as_object_mut()
            .expect("object literal")
            .insert("hooks".to_string(), Self::factory_hooks_block());
        body
    }

    /// Filesystem tool families whose approval would otherwise route to the
    /// phantom `team-lead` mailbox under Claude Code 2.1.x (see UG9 bug in
    /// `pre_tool.rs`). Used only by the `permissions.allow` list; the
    /// `PreToolUse` hook matcher also includes intercept-only tools that must
    /// not be auto-allowed.
    ///
    /// MUST stay in sync with `FACTORY_AUTO_APPROVE_TOOLS` in
    /// `cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs` — the hook
    /// handler reads that list to decide whether to auto-approve. If they
    /// diverge, ops in this list (but not the hook list) will hang anyway,
    /// and ops in the hook list (but not this matcher) will fire the hook
    /// for nothing.
    fn factory_allow_list() -> &'static [&'static str] {
        &["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"]
    }

    /// Tools that must reach the `PreToolUse` hook for factory-specific
    /// routing or denial, but must not be listed in `permissions.allow`.
    /// `Agent` is the current Claude Code spelling of the subagent tool. It is
    /// intercept-only so supervisor worktree spawns can be denied without
    /// auto-approving the call. `TodoWrite` and `EnterPlanMode` are intercepted
    /// so H-52 can refuse them.
    pub(crate) fn factory_pre_tool_intercept_list() -> &'static [&'static str] {
        &[
            "SendMessage",
            "Agent",
            "TodoWrite",
            "EnterPlanMode",
            crate::config::hooks::SLACK_POLICY_MATCHER,
        ]
    }

    /// `hooks` block for per-role settings files. Wires `PreToolUse` (belt
    /// #2) and `PermissionRequest` (belt #3) to `cas hook <event>`, which is
    /// what actually short-circuits the team-mode leader-escalation deadlock
    /// on Claude Code 2.1.x — the `permissions.allow` list alone does not.
    ///
    /// Emits shell-form `"command"` to match `cli/hook/config_gen.rs`
    /// (cas-c17b). The earlier exec-form emit (cas-9a60) was malformed
    /// (`"args": ["cas", ...]` with no `command` field) and tripped
    /// /doctor on every CC version, regardless of #58441 state.
    ///
    /// Defaults mirror `cli/hook/config_gen.rs`: 2000ms timeout for every
    /// command hook in this compact factory set, except the PreToolUse guard,
    /// which fails closed (`pre_tool_guard_handler`).
    /// `PreToolUse` matcher covers the filesystem allow list plus
    /// intercept-only tools like `SendMessage` and `Agent`; those
    /// intercept-only tools are deliberately omitted from `permissions.allow`.
    fn factory_hooks_block() -> serde_json::Value {
        let matcher = Self::factory_allow_list()
            .iter()
            .chain(Self::factory_pre_tool_intercept_list().iter())
            .copied()
            .collect::<Vec<_>>()
            .join("|");
        serde_json::json!({
            "PreToolUse": [
                {
                    "matcher": matcher,
                    "hooks": [
                        crate::config::hooks::pre_tool_guard_handler(
                            crate::config::hooks::PRE_TOOL_GUARD_TIMEOUT_SECS,
                        )
                    ]
                }
            ],
            "PermissionRequest": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PermissionRequest",
                            "timeout": 2000
                        }
                    ]
                }
            ],
            // cas-bd5c (GH #239): this is the context-injection seam. Team
            // members are launched with this per-team `--settings` file, not
            // the normal generated project settings. Omitting SessionStart
            // therefore made a team-spawned supervisor start without the
            // ambient memory/context bundle even though direct launches ran
            // `cas hook SessionStart` normally.
            //
            // Keep this deliberately narrow: factory settings still do not
            // mirror all of config_gen's hooks, only the hooks needed for
            // factory safety/delivery plus the session-start bundle.
            "SessionStart": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook SessionStart",
                            "timeout": 2000
                        }
                    ]
                }
            ],
            // cas-7a01 (GH #155): the turn-start seam. Without this event a
            // factory agent fires only PreToolUse and PermissionRequest, so
            // the inbox-surfacing handler in
            // `hooks::handlers::handle_user_prompt_submit` could be written
            // and still never run for the exact population that needed it —
            // the workers whose messages were being silently stranded.
            //
            // Native child events supply and retire the positive ownership
            // evidence used by worker SendMessage. They grant no CAS identity.
            "SubagentStart": [{"hooks": [{"type": "command", "command": "cas hook SubagentStart", "timeout": 2000}]}],
            "UserPromptSubmit": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook UserPromptSubmit",
                            "timeout": 2000
                        }
                    ]
                }
            ]
        })
    }

    /// Assign a color to an agent based on its index in the team.
    pub fn color_for_index(index: usize) -> &'static str {
        AGENT_COLORS[index % AGENT_COLORS.len()]
    }

    /// Initialize the team directory and write config.json with supervisor + initial workers.
    ///
    /// `worker_cwds` maps worker names to their actual working directories (worktree paths
    /// when worktrees are enabled). Workers not in the map use `project_cwd` as fallback.
    pub fn init_team_config(
        &self,
        worker_names: &[String],
        project_cwd: &std::path::Path,
        worker_cwds: &std::collections::HashMap<String, std::path::PathBuf>,
        lead_session_id: &str,
    ) -> anyhow::Result<()> {
        // Create directories
        std::fs::create_dir_all(&self.inboxes_dir)?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let project_cwd_str = project_cwd.to_string_lossy().to_string();

        let model = Some("claude-opus-5".to_string());

        // Supervisor is the team lead but also a teammate so it polls its inbox.
        // Always registered as "supervisor" regardless of the generated pane name.
        let mut members = vec![TeamMember {
            agent_id: self.agent_id_for("supervisor"),
            name: "supervisor".to_string(),
            agent_type: "team-lead".to_string(),
            model: model.clone(),
            prompt: None,
            color: Some("green".to_string()),
            plan_mode_required: None,
            joined_at: now,
            tmux_pane_id: "tmux".to_string(),
            cwd: project_cwd_str.clone(),
            subscriptions: Vec::new(),
            backend_type: Some("tmux".to_string()),
        }];

        // Director is the daemon's identity for system/auto-prompt messages.
        // Registered as a team member so Claude Code accepts messages from it.
        //
        // `backend_type` is `None` (not "tmux") because the director has no real
        // process or PTY — it is an automated coordinator, not a live peer. Setting
        // "tmux" here (cas-405f D-2) caused CC to render director messages as coming
        // from a live teammate rather than an automated system source. A missing/None
        // backend_type signals to CC that this is a non-interactive sender.
        //
        // `color` must stay "white" and must match `DIRECTOR_AGENT_COLOR` — the two
        // constants are intentionally kept in sync so inbox writes and the config
        // entry advertise the same color (cas-405f D-4).
        members.push(TeamMember {
            agent_id: self.agent_id_for(DIRECTOR_AGENT_NAME),
            name: DIRECTOR_AGENT_NAME.to_string(),
            agent_type: "director".to_string(),
            model: model.clone(),
            prompt: None,
            color: Some(DIRECTOR_AGENT_COLOR.to_string()),
            plan_mode_required: None,
            joined_at: now,
            tmux_pane_id: "tmux".to_string(),
            cwd: project_cwd_str.clone(),
            subscriptions: Vec::new(),
            backend_type: None,
        });

        // Add workers (each may have its own worktree path)
        for (i, worker_name) in worker_names.iter().enumerate() {
            let worker_cwd = worker_cwds
                .get(worker_name)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| project_cwd_str.clone());

            members.push(TeamMember {
                agent_id: self.agent_id_for(worker_name),
                name: worker_name.clone(),
                agent_type: "general-purpose".to_string(),
                model: model.clone(),
                prompt: None,
                color: Some(Self::color_for_index(i).to_string()),
                plan_mode_required: Some(false),
                joined_at: now,
                tmux_pane_id: "tmux".to_string(),
                cwd: worker_cwd,
                subscriptions: Vec::new(),
                backend_type: Some("tmux".to_string()),
            });
        }

        let config = TeamConfig {
            name: self.team_name.clone(),
            description: format!("Cassy factory session {}", self.team_name),
            created_at: now,
            lead_agent_id: self.agent_id_for("supervisor"),
            lead_session_id: lead_session_id.to_string(),
            members,
            cas_home: dirs::home_dir(),
            cas_daemon_pid: Some(std::process::id()),
        };

        let config_path = self.teams_dir.join("config.json");
        let json = serde_json::to_string_pretty(&config)?;
        std::fs::write(&config_path, json)?;
        *self.config.lock().unwrap() = Some(config);

        // Re-write the supervisor-only settings file. `build_configs_for_mux`
        // already wrote it eagerly (before `FactoryApp::new` spawned the
        // supervisor PTY, which is when `--settings <path>` needs to resolve).
        // We rewrite it here defensively so that code paths reaching
        // `init_team_config` without going through `build_configs_for_mux`
        // still end up with a valid file on disk. The write is idempotent.
        self.write_supervisor_settings()?;

        // Create empty inbox files for all agents
        self.ensure_inbox("supervisor")?;
        self.ensure_inbox(DIRECTOR_AGENT_NAME)?;
        for worker_name in worker_names {
            self.ensure_inbox(worker_name)?;
        }

        tracing::info!(
            "Initialized Teams config at {:?} with {} members",
            config_path,
            1 + worker_names.len()
        );

        Ok(())
    }

    /// Write `supervisor-settings.json` in the team directory. Safe to call
    /// multiple times; the content is fixed so repeated writes are idempotent.
    /// Delegates to [`Self::write_supervisor_settings_to`] so the eager-write
    /// path and the `init_team_config` rewrite share a single implementation.
    pub fn write_supervisor_settings(&self) -> anyhow::Result<()> {
        Self::write_supervisor_settings_to(&self.teams_dir.join("supervisor-settings.json"))
    }

    /// Add a new member to the team (e.g., when a worker is spawned dynamically).
    pub fn add_member(
        &self,
        name: &str,
        cwd: &std::path::Path,
        color_index: usize,
    ) -> anyhow::Result<()> {
        self.ensure_team_tree()?;
        let config_path = self.teams_dir.join("config.json");
        let json = std::fs::read_to_string(&config_path)?;
        let mut config: TeamConfig = serde_json::from_str(&json)?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        config.members.push(TeamMember {
            agent_id: self.agent_id_for(name),
            name: name.to_string(),
            agent_type: "general-purpose".to_string(),
            model: Some("claude-opus-5".to_string()),
            prompt: None,
            color: Some(Self::color_for_index(color_index).to_string()),
            plan_mode_required: Some(false),
            joined_at: now,
            tmux_pane_id: "tmux".to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            subscriptions: Vec::new(),
            backend_type: Some("tmux".to_string()),
        });

        let json = serde_json::to_string_pretty(&config)?;
        std::fs::write(&config_path, json)?;
        *self.config.lock().unwrap() = Some(config);

        self.ensure_inbox(name)?;

        tracing::info!("Added team member '{}' to {}", name, self.team_name);
        Ok(())
    }

    /// Name the session of a restarted team lead. Claude ignores its inbox
    /// unless `leadSessionId` matches its `--session-id`.
    pub fn set_lead_session(&self, lead_session_id: &str) -> anyhow::Result<()> {
        self.ensure_team_tree()?;
        let config_path = self.teams_dir.join("config.json");
        let json = std::fs::read_to_string(&config_path)?;
        let mut config: TeamConfig = serde_json::from_str(&json)?;
        config.lead_session_id = lead_session_id.to_string();
        let json = serde_json::to_string_pretty(&config)?;
        std::fs::write(&config_path, json)?;
        *self.config.lock().unwrap() = Some(config);
        Ok(())
    }

    /// Remove a member from the team (e.g., when a worker is shut down).
    pub fn remove_member(&self, name: &str) -> anyhow::Result<()> {
        self.ensure_team_tree()?;
        let config_path = self.teams_dir.join("config.json");
        let json = std::fs::read_to_string(&config_path)?;
        let mut config: TeamConfig = serde_json::from_str(&json)?;

        config.members.retain(|m| m.name != name);

        let json = serde_json::to_string_pretty(&config)?;
        std::fs::write(&config_path, json)?;
        *self.config.lock().unwrap() = Some(config);

        // Remove inbox file
        let inbox_path = self.inboxes_dir.join(format!("{}.json", name));
        let _ = std::fs::remove_file(&inbox_path);

        tracing::info!("Removed team member '{}' from {}", name, self.team_name);
        Ok(())
    }

    /// Write a message to a target agent's inbox file.
    ///
    /// Uses file locking to prevent corruption when multiple writers
    /// (daemon + agents) access the same inbox concurrently.
    pub fn write_to_inbox(
        &self,
        target: &str,
        from: &str,
        message: &str,
        summary: Option<&str>,
        color: Option<&str>,
    ) -> anyhow::Result<()> {
        self.write_to_inbox_impl(target, from, message, summary, color, None, None, None)
    }

    /// Like [`Self::write_to_inbox`], but tags the queued row with the
    /// worker name a `WorkerIdle`-class alert concerns (cas-ed6c). Use this
    /// ONLY for prompts generated from `DirectorEvent::WorkerIdle` — the tag
    /// is what lets [`Self::prune_stale_idle_alerts`] retract the row later
    /// if reality changes before the recipient ever reads it.
    pub fn write_to_inbox_for_worker_idle(
        &self,
        target: &str,
        from: &str,
        message: &str,
        summary: Option<&str>,
        color: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<()> {
        self.write_to_inbox_impl(
            target,
            from,
            message,
            summary,
            color,
            Some(worker),
            None,
            None,
        )
    }

    /// Like [`Self::write_to_inbox`], but tags the queued row with the task
    /// id a MERGE REQUIRED / `AwaitingMerge` alert concerns (cas-e48f). Use
    /// this ONLY for the actionable merge-queue prompt
    /// (`merge_required_idle_prompt_text`) — the tag is what lets
    /// [`Self::prune_stale_merge_alerts`] retract the row later if the merge
    /// lands (or the task moves off `AwaitingMerge`) before the recipient
    /// ever reads it. Deliberately separate from `retract_worker`: the
    /// worker-assignment predicate that retracts plain `WorkerIdle` rows is
    /// the WRONG staleness check for a merge alert (see `InboxMessage::
    /// retract_task` doc) — a merge alert must never be tagged with both.
    pub fn write_to_inbox_for_merge_alert(
        &self,
        target: &str,
        from: &str,
        message: &str,
        summary: Option<&str>,
        color: Option<&str>,
        task_id: &str,
    ) -> anyhow::Result<()> {
        self.write_to_inbox_impl(
            target,
            from,
            message,
            summary,
            color,
            None,
            Some(task_id),
            None,
        )
    }

    /// Persist an epic-completion occurrence with its epic id so an unread
    /// Teams row can be revalidated and retracted on a later director tick.
    pub fn write_to_inbox_for_epic_completion(
        &self,
        target: &str,
        from: &str,
        message: &str,
        summary: Option<&str>,
        color: Option<&str>,
        epic_id: &str,
    ) -> anyhow::Result<()> {
        self.write_to_inbox_impl(
            target,
            from,
            message,
            summary,
            color,
            None,
            None,
            Some(epic_id),
        )
    }

    fn with_exclusive_inbox_lock<T>(
        inbox_path: &std::path::Path,
        operation: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let file = open_locked_inbox(inbox_path)?;
        let _lock = InboxFileLock::held(&file, inbox_path);
        operation()
    }

    /// Does this inbox row carry exactly the `(from, text)` pair we wrote?
    /// Single definition shared by the write-time dedup guard and
    /// [`Self::inbox_has_unread_copy`] (cas-ceae).
    fn row_matches(row: &InboxMessage, from: &str, message: &str) -> bool {
        row.from == from && row.text == message
    }

    /// cas-ceae (GH #124/#123): is an UNREAD copy of `(from, message)` still
    /// sitting in `target`'s inbox file?
    ///
    /// The delivery path uses this to tell "the recipient hasn't picked the
    /// message up yet" from "the harness drained the row into the recipient's
    /// context". Only the second case is delivery, and it is invisible to the
    /// write-time dedup guard — which is exactly how one queue row turned into
    /// one fresh injected copy per harness drain (the reported 385x flood).
    ///
    /// A missing, unreadable, or unparseable inbox answers `false`. That is the
    /// safe direction: the caller then treats the message as delivered, and the
    /// worst case is a row consumed while its copy still sits in the inbox — the
    /// recipient still receives it exactly once. The opposite default would
    /// resume the storm whenever this file could not be read.
    pub fn inbox_has_unread_copy(&self, target: &str, from: &str, message: &str) -> bool {
        let inbox_path = self.inboxes_dir.join(format!("{}.json", target));
        let Ok(content) = std::fs::read_to_string(&inbox_path) else {
            return false;
        };
        let Ok(messages) = serde_json::from_str::<Vec<InboxMessage>>(&content) else {
            return false;
        };
        messages
            .iter()
            .any(|row| !row.read && Self::row_matches(row, from, message))
    }

    fn write_to_inbox_impl(
        &self,
        target: &str,
        from: &str,
        message: &str,
        summary: Option<&str>,
        color: Option<&str>,
        retract_worker: Option<&str>,
        retract_task: Option<&str>,
        retract_epic: Option<&str>,
    ) -> anyhow::Result<()> {
        self.ensure_team_tree()?;
        let inbox_path = self.inboxes_dir.join(format!("{}.json", target));

        self.ensure_inbox(target)?;

        Self::with_exclusive_inbox_lock(&inbox_path, || {
            // Read existing messages
            let mut messages: Vec<InboxMessage> = {
                let content =
                    std::fs::read_to_string(&inbox_path).unwrap_or_else(|_| "[]".to_string());
                serde_json::from_str(&content).unwrap_or_default()
            };

            let now_utc = chrono::Utc::now();
            let now = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let resolved_color = color.unwrap_or("green").to_string();

            // Always set summary — native Claude Code expects it.
            // Fall back to the message text when no explicit summary is provided.
            let resolved_summary = summary.unwrap_or(message).to_string();

            // Prune messages older than INBOX_RETENTION so the file cannot grow
            // unbounded across sessions — see cas-7f57 and the comment on
            // INBOX_RETENTION above.
            //
            // Unread messages (`read: false`) are preserved regardless of age
            // so a supervisor's recovery/unblock prompt to a wedged worker
            // cannot silently evaporate after the 2h window. See
            // memory `feedback_supervisor_stop_message_latency` — stale
            // STOP messages are already a known delivery hazard, and age-only
            // retention would strictly worsen that failure mode.
            let retention_cutoff = now_utc - INBOX_RETENTION;
            let messages_before_retain = messages.len();
            messages.retain(|m| {
                if !m.read {
                    return true;
                }
                match chrono::DateTime::parse_from_rfc3339(&m.timestamp) {
                    Ok(ts) => ts.with_timezone(&chrono::Utc) >= retention_cutoff,
                    // Unparseable timestamp: keep the message rather than
                    // silently drop real data; a future migration can clean
                    // these up.
                    Err(_) => true,
                }
            });
            let retention_pruned = messages.len() != messages_before_retain;

            // Dedup guard (cas-7f57 / cas-73c8): if an identical (from, text)
            // message is still present in the inbox, skip the append — no
            // time window. Prevents director/prompt_queue/outbox replay and
            // post-handle redelivery without an intentional redelivery marker.
            //
            // cas-ceae (GH #124): this guard can only see copies the harness
            // has NOT yet taken — it drains rows out of this file when it
            // injects them. `Self::inbox_has_unread_copy` is the deliberate
            // complement used by the delivery path to notice that drain and
            // consume the queue row instead of re-appending forever; the two
            // predicates must stay in sync, so both go through `row_matches`.
            let is_content_duplicate = messages
                .iter()
                .rev()
                .any(|m| Self::row_matches(m, from, message));

            if is_content_duplicate {
                tracing::debug!(
                    target: "cas::coordination",
                    stage = "dedup_skip",
                    channel = "teams_inbox",
                    from = from,
                    target_agent = target,
                    "inbox write skipped — identical message already present"
                );
                // Only re-serialize+write if the retention sweep actually
                // removed anything; otherwise this is a pure no-op and we
                // avoid a write storm on hot duplicate senders.
                if retention_pruned {
                    let json = serde_json::to_string_pretty(&messages)?;
                    replace_inbox_file(&inbox_path, json.as_bytes())?;
                }
                return Ok(());
            }

            messages.push(InboxMessage {
                from: from.to_string(),
                text: message.to_string(),
                summary: Some(resolved_summary),
                timestamp: now,
                color: resolved_color,
                read: false,
                retract_worker: retract_worker.map(str::to_string),
                retract_task: retract_task.map(str::to_string),
                retract_epic: retract_epic.map(str::to_string),
            });

            // Write back
            let json = serde_json::to_string_pretty(&messages)?;
            replace_inbox_file(&inbox_path, json.as_bytes())?;

            tracing::debug!("Wrote message to inbox: {} -> {}", from, target);

            Ok(())
        })
    }

    /// Retract stale `WorkerIdle`-class rows from `target`'s inbox (cas-ed6c).
    ///
    /// A `WorkerIdle` alert is revalidated against live state only at the
    /// moment it's WRITTEN (`revalidate_event_for_delivery_with_context`).
    /// The row then sits in this file, untouched, until Claude Code polls
    /// its inbox at ITS OWN turn boundary — which can be minutes away if the
    /// recipient is mid-turn. If the tagged worker gains a real assignment
    /// in that gap, the write-time revalidation can never catch it because
    /// it already ran. This sweep re-checks every UNREAD row carrying a
    /// `retract_worker` tag against a caller-supplied live predicate and
    /// drops any whose claim is now false — proactively, before the
    /// recipient ever sees it, rather than relying on a one-shot check at
    /// write time. Call once per director tick alongside prompt generation
    /// (see `revalidate_and_prompt_for_delivery`'s caller in `lifecycle.rs`),
    /// reusing the same live snapshot already loaded that tick.
    ///
    /// `worker_now_has_assignment(worker) == true` means the alert is now
    /// stale (the worker is no longer idle) and the row is removed. Rows
    /// without a `retract_worker` tag, or already marked `read`, are left
    /// untouched — this only ever retracts an alert of the specific kind it
    /// was built for, never a message a human might already have seen.
    ///
    /// Returns the number of rows retracted (0 if the inbox doesn't exist,
    /// can't be parsed, or nothing matched — never an error for a missing
    /// file, since "no inbox yet" is not a failure here).
    #[cfg(test)]
    pub fn prune_stale_idle_alerts(
        &self,
        target: &str,
        worker_now_has_assignment: impl Fn(&str) -> bool,
    ) -> anyhow::Result<usize> {
        self.prune_stale_rows_by_key(
            target,
            |m| m.retract_worker.as_deref(),
            worker_now_has_assignment,
            "WorkerIdle",
            "worker gained a real assignment before this row was read",
        )
    }

    /// Retract stale MERGE REQUIRED / `AwaitingMerge` rows from `target`'s
    /// inbox (cas-e48f, follow-on to `prune_stale_idle_alerts` above).
    ///
    /// Same write-once-and-stale mechanism as `WorkerIdle` alerts, but a
    /// DIFFERENT staleness predicate: a merge alert's claim isn't about the
    /// named worker's assignment state, it's about whether THIS task's
    /// factory branch still carries unmerged commits against the CURRENT
    /// epic tip. `merge_alert_is_stale(task_id) == true` means the merge has
    /// already landed (or the task moved off `AwaitingMerge` entirely) and
    /// the row should be removed before the recipient acts on stale "go
    /// merge this" instructions. Rows without a `retract_task` tag, or
    /// already marked `read`, are left untouched.
    ///
    /// Returns the number of rows retracted (0 if the inbox doesn't exist,
    /// can't be parsed, or nothing matched).
    #[cfg(test)]
    pub fn prune_stale_merge_alerts(
        &self,
        target: &str,
        merge_alert_is_stale: impl Fn(&str) -> bool,
    ) -> anyhow::Result<usize> {
        self.prune_stale_rows_by_key(
            target,
            |m| m.retract_task.as_deref(),
            merge_alert_is_stale,
            "MergeRequired",
            "merge already landed (or task left AwaitingMerge) before this row was read",
        )
    }

    /// Best-effort retraction for unread epic-completion rows. The caller's
    /// predicate must return true only for positively-proven stale state;
    /// uncertainty returns false and preserves the row.
    #[cfg(test)]
    pub fn prune_stale_epic_completion_alerts(
        &self,
        target: &str,
        epic_completion_is_stale: impl Fn(&str) -> bool,
    ) -> anyhow::Result<usize> {
        self.prune_stale_rows_by_key(
            target,
            |message| message.retract_epic.as_deref(),
            epic_completion_is_stale,
            "EpicAllSubtasksClosed",
            "epic closed or a subtask reopened before this row was read",
        )
    }

    /// Shared sweep body for [`Self::prune_stale_idle_alerts`],
    /// [`Self::prune_stale_merge_alerts`], and
    /// [`Self::prune_stale_epic_completion_alerts`]: all need
    /// the identical lock/read/retain/write dance over the same inbox file
    /// shape, differing only in which tag field they key on and what
    /// "stale" means for that tag. `extract_key` pulls the row's tag (if
    /// any); `is_stale(key) == true` removes the row. Already-`read` rows
    /// are NEVER touched by either caller (AC#3: a human who has seen a
    /// message must never have it retroactively vanish).
    #[cfg(test)]
    fn prune_stale_rows_by_key(
        &self,
        target: &str,
        extract_key: impl Fn(&InboxMessage) -> Option<&str>,
        is_stale: impl Fn(&str) -> bool,
        alert_kind: &'static str,
        log_reason: &'static str,
    ) -> anyhow::Result<usize> {
        prune_stale_rows_in(
            &self.inboxes_dir,
            target,
            extract_key,
            is_stale,
            alert_kind,
            log_reason,
        )
    }

    /// A manager rooted at `teams_dir` (tests).
    #[cfg(test)]
    pub(crate) fn rooted_at(teams_dir: PathBuf, name: &str) -> Self {
        Self {
            team_name: name.to_string(),
            inboxes_dir: teams_dir.join("inboxes"),
            teams_dir,
            config: std::sync::Mutex::new(None),
        }
    }

    /// A handle that prunes this session's inboxes off the loop (factory loop
    /// v2 `InboxPrune`, cas-d2a2): it carries only the inbox directory.
    pub(crate) fn inbox_pruner(&self) -> InboxPruner {
        InboxPruner {
            inboxes_dir: self.inboxes_dir.clone(),
        }
    }

    /// Ensure an inbox file exists for the given agent.
    fn ensure_inbox(&self, name: &str) -> anyhow::Result<()> {
        let inbox_path = self.inboxes_dir.join(format!("{}.json", name));
        if inbox_path.exists() {
            return Ok(());
        }
        // Publish a complete empty JSON document atomically. A competing
        // writer's inbox wins without being truncated or reset to [].
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new_in(&self.inboxes_dir)?;
        file.write_all(b"[]")?;
        match file.persist_noclobber(&inbox_path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.error.into()),
        }
        Ok(())
    }

    pub(crate) fn team_tree_missing(&self) -> bool {
        !self.teams_dir.join("config.json").is_file() || !self.inboxes_dir.is_dir()
    }

    /// Restore only missing files from the live spawn roster. Existing inbox
    /// contents and harness edits to config.json must survive a repair.
    pub(crate) fn ensure_team_tree(&self) -> anyhow::Result<()> {
        let config = self.config.lock().unwrap();
        if config.is_none() {
            // A manager that never spawned a team has no authoritative roster.
            return Ok(());
        }
        let missing = self.team_tree_missing();
        std::fs::create_dir_all(&self.inboxes_dir)?;
        if let Some(config) = config.as_ref() {
            let path = self.teams_dir.join("config.json");
            if !path.exists() {
                use std::io::Write;
                let mut file = tempfile::NamedTempFile::new_in(&self.teams_dir)?;
                file.write_all(serde_json::to_string_pretty(config)?.as_bytes())?;
                // Atomic publication; a concurrent harness-created config wins.
                match file.persist_noclobber(&path) {
                    Ok(_) => {}
                    Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.error.into()),
                }
            }
            for member in &config.members {
                self.ensure_inbox(&member.name)?;
            }
            if missing {
                self.write_supervisor_settings()?;
                tracing::error!(path = %self.teams_dir.display(),
                    "Claude team tree disappeared; restored from the live daemon roster");
            }
        }
        Ok(())
    }

    /// Clean up the team directory on shutdown.
    pub fn cleanup(&self) {
        if self.teams_dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&self.teams_dir) {
                tracing::warn!("Failed to clean up teams dir {:?}: {}", self.teams_dir, e);
            } else {
                tracing::info!("Cleaned up teams dir {:?}", self.teams_dir);
            }
        }
    }

    /// Remove orphaned team directories whose daemon is no longer running.
    ///
    /// Never compare a shared Claude tree with sockets in an unrelated HOME.
    /// Legacy trees without CAS ownership are left alone, as are live/recent
    /// trees. Called once at daemon startup after previous crashes.
    pub fn cleanup_orphans() {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let teams_root = teams_root_dir();
        Self::cleanup_orphans_in(&home, &teams_root, std::time::SystemTime::now());
    }

    fn cleanup_orphans_in(
        home: &std::path::Path,
        teams_root: &std::path::Path,
        now: std::time::SystemTime,
    ) {
        let (Ok(home), Ok(root)) = (home.canonicalize(), teams_root.canonicalize()) else {
            return;
        };
        if !root.starts_with(&home) {
            tracing::warn!(home = %home.display(), teams_root = %root.display(),
                "Refusing Claude team cleanup: config directory belongs to another HOME");
            return;
        }

        let entries = match std::fs::read_dir(teams_root) {
            Ok(entries) => entries,
            Err(_) => return, // No teams directory at all
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // Do not follow a team symlink outside the ownership boundary.
            if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                continue;
            }

            let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };

            let config_path = path.join("config.json");
            let Some(config) = std::fs::read_to_string(&config_path)
                .ok()
                .and_then(|json| serde_json::from_str::<TeamConfig>(&json).ok())
            else {
                continue;
            };
            if config.name != dir_name
                || config
                    .cas_home
                    .as_ref()
                    .and_then(|owner| owner.canonicalize().ok())
                    .as_ref()
                    != Some(&home)
            {
                continue;
            }
            if config.cas_daemon_pid.is_none_or(daemon_pid_alive) {
                continue;
            }
            // An absent socket during daemon startup is not a death receipt.
            let inboxes = path.join("inboxes");
            let mut touched_paths = vec![path.clone(), config_path, inboxes.clone()];
            if let Ok(entries) = std::fs::read_dir(&inboxes) {
                touched_paths.extend(entries.flatten().map(|entry| entry.path()));
            }
            let recently_touched = touched_paths.iter().any(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_none_or(|age| age < std::time::Duration::from_secs(3600))
            });
            if recently_touched {
                continue;
            }

            // Check sockets in the recorded owner's identity space.
            let sock_path = home.join(".cas").join(format!("factory-{dir_name}.sock"));

            if !sock_path.exists() {
                tracing::info!(
                    "Removing orphaned teams directory {:?} (no daemon socket)",
                    path
                );
                if let Err(e) = std::fs::remove_dir_all(&path) {
                    tracing::warn!("Failed to remove orphaned teams dir {:?}: {}", path, e);
                }
            }
        }
    }

    /// Build a `cas_mux::TeamsSpawnConfig` for spawning a new agent with native teams flags.
    ///
    /// Used for dynamically-added workers (agents added after the initial
    /// `init_team_config` call). Eagerly writes the per-worker settings file
    /// into `self.teams_dir` so the spawned `claude` invocation's
    /// `--settings <path>` resolves at PTY start — same invariant as the
    /// eager-write path in [`Self::build_configs_for_mux`].
    pub fn spawn_config_for(
        &self,
        name: &str,
        agent_type: &str,
        color: &str,
        parent_session_id: Option<&str>,
    ) -> cas_mux::TeamsSpawnConfig {
        if let Err(error) = self.ensure_team_tree() {
            tracing::error!(path = %self.teams_dir.display(), %error,
                "Failed to restore Claude team tree before spawning a teammate");
        }
        let worker_settings_path = self.teams_dir.join(format!("{name}-settings.json"));
        if let Err(e) = Self::write_worker_settings_to(&worker_settings_path, &self.team_name, name) {
            tracing::warn!(
                "Failed to write worker settings for {} at {:?}: {}",
                name,
                worker_settings_path,
                e
            );
        }

        cas_mux::TeamsSpawnConfig {
            team_name: self.team_name.clone(),
            agent_id: self.agent_id_for(name),
            agent_name: name.to_string(),
            agent_color: color.to_string(),
            agent_type: agent_type.to_string(),
            parent_session_id: parent_session_id.map(|s| s.to_string()),
            lead_session_id: None,
            settings_path: Some(worker_settings_path.to_string_lossy().to_string()),
        }
    }

    // ── Worker pre-commit guard (cas-bea2, LAYER 2) ───────────────────────

    /// Shell-form pre-commit hook content that hard-refuses commits on protected
    /// branches (main/master/staging). Installed into each isolated worker's
    /// git repo by [`Self::install_worker_pre_commit_hook`].
    ///
    /// Shell-form (`#!/bin/sh`) per the cas-7ecd scar — exec-form hooks trip
    /// Claude Code's /doctor validator regardless of Anthropic #58441 state.
    // gate[H-39 git-hook]: Worker pre-commit guard (layer 2)
    pub const WORKER_PRE_COMMIT_HOOK: &'static str = "#!/bin/sh
trap 'status=$?; if [ \"$status\" -ne 0 ]; then cas gates record-refusal --message \"[H-39]\" >/dev/null 2>&1 || true; fi; exit \"$status\"' EXIT
# Cassy factory worker guard — installed by `cas factory` when spawning isolated workers.
# Workers may ONLY commit on their own factory/<name> branch, or on their own
# per-task branch factory/<name>-<task-id> while factory/<name> is frozen for a
# parked delivery (cas-73b8). All other branches (main, master, staging, epic/*,
# arbitrary branches, and detached HEAD) are denied.
branch=$(git symbolic-ref --short HEAD 2>/dev/null)
expected=\"factory/$CAS_AGENT_NAME\"
own_task_branch() {
  case \"$1\" in
    \"$expected\"-*) suffix=${1#\"$expected\"-} ;;
    *) return 1 ;;
  esac
  case \"$suffix\" in
    \"\"|*[!A-Za-z0-9._-]*) return 1 ;;
    [A-Za-z]*-*) ;;
    *) return 1 ;;
  esac
  # cas-ea31: same grammar as Rust is_task_id_like: the character after the
  # first hyphen must be a letter or digit.
  case \"${suffix#*-}\" in
    [A-Za-z0-9]*) return 0 ;;
    *) return 1 ;;
  esac
}
# cas-c08d: the worker assigned the release cut may commit and push the one
# release/v<x.y.z> branch the project's release script recorded for this
# checkout; any other release/* or foreign branch stays refused.
release_cut_branch() {
  case \"$1\" in release/v*) ;; *) return 1 ;; esac
  record=$(git rev-parse --path-format=absolute --git-path cas/release-branch 2>/dev/null) || return 1
  [ \"$(cat \"$record\" 2>/dev/null)\" = \"$1\" ] || return 1
  cas hook WorkerReleaseCut >/dev/null
}
if [ -n \"$CAS_AGENT_NAME\" ] && release_cut_branch \"$branch\"; then
  exit 0
fi
if [ -n \"$CAS_AGENT_NAME\" ] && [ \"$branch\" != \"$expected\" ] && ! own_task_branch \"$branch\"; then
  echo \"Cassy COMMIT GUARD: worker '$CAS_AGENT_NAME' cannot commit from '$branch'.\" >&2
  echo \"Expected the exact worker branch '$expected', or your per-task branch '$expected-<task-id>'. The checkout may belong to another worker. [H-39]\" >&2
  exit 1
fi
case \"$branch\" in
  factory/*)
    exit 0
    ;;
  *)
    if [ -z \"$branch\" ]; then
      echo \"Cassy COMMIT GUARD: HEAD is detached — cannot determine branch.\" >&2
    else
      echo \"Cassy COMMIT GUARD: Cannot commit on '$branch'.\" >&2
    fi
    echo \"Workers may only commit on their factory/<name> branch. [H-39]\" >&2
    exit 1
    ;;
esac
";

    /// Push-time hard floor for cas-0efb / GH #337/#339. PreToolUse catches
    /// the ordinary model-visible path; this hook rechecks at Git's own push
    /// boundary, after any preceding command in a compound shell invocation.
    // gate[H-40 git-hook]: Worker pre-push guard
    pub const WORKER_PRE_PUSH_HOOK: &'static str = "#!/bin/sh
trap 'status=$?; if [ \"$status\" -ne 0 ]; then cas gates record-refusal --message \"[H-40]\" >/dev/null 2>&1 || true; fi; exit \"$status\"' EXIT
# Cassy factory worker push guard — installed by cas factory in the worker-private hooksPath.
branch=$(git symbolic-ref --short HEAD 2>/dev/null)
expected=\"factory/$CAS_AGENT_NAME\"
# cas-73b8: a worker's own per-task branch factory/<name>-<task-id> is also its
# own while factory/<name> is frozen for a parked delivery.
own_task_branch() {
  case \"$1\" in
    \"$expected\"-*) suffix=${1#\"$expected\"-} ;;
    *) return 1 ;;
  esac
  case \"$suffix\" in
    \"\"|*[!A-Za-z0-9._-]*) return 1 ;;
    [A-Za-z]*-*) ;;
    *) return 1 ;;
  esac
  # cas-ea31: same grammar as Rust is_task_id_like: the character after the
  # first hyphen must be a letter or digit.
  case \"${suffix#*-}\" in
    [A-Za-z0-9]*) return 0 ;;
    *) return 1 ;;
  esac
}
# cas-c08d: the worker assigned the release cut may commit and push the one
# release/v<x.y.z> branch the project's release script recorded for this
# checkout; any other release/* or foreign branch stays refused.
release_cut_branch() {
  case \"$1\" in release/v*) ;; *) return 1 ;; esac
  record=$(git rev-parse --path-format=absolute --git-path cas/release-branch 2>/dev/null) || return 1
  [ \"$(cat \"$record\" 2>/dev/null)\" = \"$1\" ] || return 1
  cas hook WorkerReleaseCut >/dev/null
}
record_push_rejection() {
  CAS_PUSH_GUARD_BRANCH=\"$branch\" CAS_PUSH_GUARD_REMOTE_REF=\"$1\" \\
    cas hook WorkerPushRejected 2>/dev/null || true
}
if [ -z \"$CAS_AGENT_NAME\" ]; then
  echo \"Cassy PUSH GUARD: CAS_AGENT_NAME is missing; cannot prove which factory branch this worker owns. [H-40]\" >&2
  exit 1
fi
if [ \"$branch\" != \"$expected\" ] && ! own_task_branch \"$branch\" && ! release_cut_branch \"$branch\"; then
  if record_push_rejection \"<head:$branch>\" | grep -qx 'supervisor-proof-route'; then
    echo \"Cassy PUSH GUARD: have the assigned worker publish '$branch' from its own session. [H-40]\" >&2
    echo 'If the worker sandbox blocks fast rows, run bash scripts/release-gate.sh --fast-rows --base <push-base> as the registered supervisor at the exact clean tip in the same Git common directory.' >&2
    echo 'Confirm the matching receipt and any required web proof, then have the worker run git push origin <owned-branch>. See the macOS sandbox instructions in cas-cli/docs/CONTRIBUTING.md.' >&2
    exit 1
  fi
  echo \"Cassy PUSH GUARD: worker '$CAS_AGENT_NAME' cannot push from '$branch' — this is not your branch.\" >&2
  echo \"Expected the exact worker branch '$expected' or your per-task branch '$expected-<task-id>'. Refusing to graft the current HEAD onto another branch. [H-40]\" >&2
  exit 1
fi
# Per-task work pushes only to its own name. On the reusable lane, also
# permit publishing an explicitly named preservation ref to that same name;
# HEAD:<another-task> must never turn this into a cross-task push.
refs=\"\"
zero_sha=0000000000000000000000000000000000000000
while read local_ref local_sha remote_ref remote_sha; do
  if [ \"$remote_ref\" != \"refs/heads/$branch\" ] && ! {
    [ \"$branch\" = \"$expected\" ] &&
    [ \"$local_ref\" = \"$remote_ref\" ] &&
    own_task_branch \"${remote_ref#refs/heads/}\";
  }; then
    record_push_rejection \"$remote_ref\" >/dev/null
    echo \"Cassy PUSH GUARD: worker '$CAS_AGENT_NAME' on '$branch' may push only to 'refs/heads/$branch', not '$remote_ref' — this is not your branch. [H-40]\" >&2
    exit 1
  fi
  # A checkpoint push is not a park. The CLI rechecks authoritative task,
  # delivery and review state before permitting this one non-FF exception.
  if [ \"$remote_sha\" != \"$zero_sha\" ] && {
    [ \"$local_sha\" = \"$zero_sha\" ] || ! git merge-base --is-ancestor \"$remote_sha\" \"$local_sha\";
  }; then
    if CAS_PUSH_GUARD_BRANCH=\"$branch\" CAS_PUSH_GUARD_REMOTE_REF=\"$remote_ref\" \\
      CAS_PUSH_GUARD_LOCAL_SHA=\"$local_sha\" CAS_PUSH_GUARD_REMOTE_SHA=\"$remote_sha\" \\
      cas hook WorkerCheckpointPush; then
      :
    else
      record_push_rejection \"$remote_ref\" >/dev/null
      if [ \"$local_sha\" = \"$zero_sha\" ]; then
        echo \"Cassy PUSH GUARD: deletion refused; only an unbound owned diagnostic ref may be removed. [H-40]\" >&2
      else
        echo \"Cassy PUSH GUARD: rewrite refused; only a verified InProgress checkpoint may be rebased. Merge the target into parked or reviewed deliveries. [H-40]\" >&2
      fi
      exit 1
    fi
  fi
  refs=\"$refs$local_ref $local_sha $remote_ref $remote_sha
\"
done
# cas-eac2 (operator D2): the repository's no-build fast rows run here, once,
# and lane CI no longer repeats them for factory pushes. The gate reuses a
# same-tip PASS receipt or runs the rows, and a missing tool fails the push.
fast_rows=\"$(git rev-parse --show-toplevel 2>/dev/null)/scripts/fast-rows-pre-push.sh\"
if [ -x \"$fast_rows\" ]; then
  printf '%s' \"$refs\" | \"$fast_rows\" \"$@\" || exit 1
fi
# cas-fee3: the project's declared cheap local gate (lint + touched tests),
# so failures stop here instead of costing a CI run. Unset means none.
local_gate=\"$(cas config get factory.worker_local_gate 2>/dev/null)\" || local_gate=\"\"
if [ -n \"$local_gate\" ]; then
  # A hung gate must not hold the push forever (default 10 minutes).
  limit=\"${CAS_LOCAL_GATE_TIMEOUT_SECS:-600}\"
  if command -v timeout >/dev/null 2>&1; then limiter=\"timeout $limit\";
  elif command -v gtimeout >/dev/null 2>&1; then limiter=\"gtimeout $limit\";
  else limiter=\"\"; echo \"Cassy PUSH GUARD: no timeout command; the local gate runs without a time limit.\" >&2; fi
  (cd \"$(git rev-parse --show-toplevel)\" && $limiter sh -c \"$local_gate\")
  gate_status=$?
  if [ \"$gate_status\" -eq 124 ] && [ -n \"$limiter\" ]; then
    echo \"Cassy PUSH GUARD: the project's local gate timed out after ${limit}s (factory.worker_local_gate: $local_gate). [H-40]\" >&2
    exit 1
  elif [ \"$gate_status\" -ne 0 ]; then
    echo \"Cassy PUSH GUARD: the project's local gate failed (factory.worker_local_gate: $local_gate). Fix it before pushing. [H-40]\" >&2
    exit 1
  fi
fi
exit 0
";

    /// Marker string that identifies a Cassy-installed guard hook (any version).
    const GUARD_MARKER: &'static str = "Cassy factory worker guard";

    /// The exact block header [`Self::write_guard_alongside`] appends when
    /// chaining the guard onto a pre-existing project hook. Also used by
    /// [`Self::cleanup_legacy_shared_guard`] to find where a chained Cassy
    /// block begins so it can be stripped without touching the project
    /// hook's own content. Keep these two in sync.
    const GUARD_SOURCING_HEADER: &'static str =
        "\n# Cassy factory worker guard (sourced by cas factory — do not remove)\n";

    /// Resolve an absolute path from a `git -C <dir> rev-parse --git-path <arg>`
    /// (or `--git-dir`) invocation. Relative results (as returned for plain,
    /// non-worktree repos) are joined against `dir` so callers always get an
    /// absolute path regardless of the process's own CWD.
    fn run_git_path(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<std::path::PathBuf> {
        let dir_str = dir.to_string_lossy();
        let mut full_args: Vec<&str> = vec!["-C", &dir_str];
        full_args.extend_from_slice(args);
        let output = crate::bounded_process::Command::new("git").args(&full_args).output()?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed in {:?}: {}",
                args,
                dir,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let p = std::path::Path::new(&raw);
        Ok(if p.is_absolute() {
            std::path::PathBuf::from(p)
        } else {
            dir.join(p)
        })
    }

    /// Run a `git -C <dir> <args...>` command for side effects only (config
    /// writes), bailing with stderr context on non-zero exit.
    fn run_git_ok(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<()> {
        let dir_str = dir.to_string_lossy();
        let mut full_args: Vec<&str> = vec!["-C", &dir_str];
        full_args.extend_from_slice(args);
        let output = crate::bounded_process::Command::new("git").args(&full_args).output()?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed in {:?}: {}",
                args,
                dir,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Write the composed guard hook at `hook_path` (inside `hooks_dir`),
    /// preserving `existing_content` (a pre-existing project pre-commit hook)
    /// by appending a sourcing line that dot-sources a sibling
    /// `pre-commit-cas-guard` file — mirrors the historical merge behavior so
    /// project hooks (e.g. a committed `.githooks/pre-commit` lint gate)
    /// still run.
    fn write_guard_alongside(
        hooks_dir: &std::path::Path,
        hook_path: &std::path::Path,
        existing_content: &str,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let guard_path = hooks_dir.join("pre-commit-cas-guard");
        std::fs::write(&guard_path, Self::WORKER_PRE_COMMIT_HOOK)?;
        std::fs::set_permissions(&guard_path, std::fs::Permissions::from_mode(0o755))?;

        let sourcing_line = format!(
            "{}_cas_guard=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-commit-cas-guard\"\n\
             [ -f \"$_cas_guard\" ] && . \"$_cas_guard\"\n",
            Self::GUARD_SOURCING_HEADER,
        );
        let mut updated = existing_content.to_string();
        updated.push_str(&sourcing_line);
        std::fs::write(hook_path, &updated)?;
        std::fs::set_permissions(hook_path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Put the Cassy pre-push guard before an existing project hook. Guard-first
    /// ordering is intentional: a project hook may exit successfully, which
    /// must not bypass the worker-identity check.
    fn write_push_guard_alongside(
        hooks_dir: &std::path::Path,
        hook_path: &std::path::Path,
        existing_content: &str,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let project_hook = hooks_dir.join("pre-push-project-hook");
        std::fs::write(&project_hook, existing_content)?;
        std::fs::set_permissions(&project_hook, std::fs::Permissions::from_mode(0o755))?;

        let guard = Self::WORKER_PRE_PUSH_HOOK
            .strip_suffix("exit 0\n")
            .unwrap_or(Self::WORKER_PRE_PUSH_HOOK);
        // The guard consumed git's ref lines; hand them on to the project hook.
        let wrapper = format!(
            "{guard}project_hook=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-push-project-hook\"\n\
             [ -f \"$project_hook\" ] || exit 0\n\
             printf '%s' \"$refs\" | \"$project_hook\" \"$@\"\n"
        );
        std::fs::write(hook_path, wrapper)?;
        std::fs::set_permissions(hook_path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Detect and remove a legacy Cassy worker guard that a pre-cas-2491 build
    /// wrote directly into the SHARED/common hooks directory.
    ///
    /// Before the worktree-scoping fix, `install_worker_pre_commit_hook`
    /// wrote unconditionally into whatever `git rev-parse --git-path hooks`
    /// reported — which, for the primary checkout, is the repo's real,
    /// permanent hooks directory. Any repo that ever ran an old `cas factory`
    /// session is left with a guard there that permanently blocks the
    /// owner's own commits on `main`/`master`, with no clean-shutdown path
    /// that would have removed it. This is a one-time migration: it runs
    /// every time a worker guard is (re)installed, targets the COMMON dir
    /// (not the worktree-private one), and is a no-op once the shared hook
    /// has been cleaned or never had a Cassy guard to begin with.
    ///
    /// - If the shared hook is guard-only (no evidence of a chained project
    ///   hook), the file is deleted outright — that matches exactly what the
    ///   pre-fix installer wrote when no project hook pre-existed.
    /// - If the guard was chained onto a project hook (contains
    ///   [`Self::GUARD_SOURCING_HEADER`]), only the appended Cassy block is
    ///   stripped and the sibling `pre-commit-cas-guard` file is removed;
    ///   the original project hook content is left untouched.
    fn cleanup_legacy_shared_guard(worktree_path: &std::path::Path) -> anyhow::Result<()> {
        let common_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-common-dir"])?;
        let shared_hooks_dir = common_dir.join("hooks");
        let shared_hook_path = shared_hooks_dir.join("pre-commit");

        if !shared_hook_path.exists() {
            return Ok(());
        }
        let content = match std::fs::read_to_string(&shared_hook_path) {
            Ok(c) => c,
            Err(_) => return Ok(()), // unreadable — not ours to touch
        };
        if !content.contains(Self::GUARD_MARKER) {
            return Ok(()); // not a Cassy guard (or already cleaned) — leave alone
        }

        if let Some(idx) = content.find(Self::GUARD_SOURCING_HEADER) {
            // Chained onto a project hook: keep everything before our
            // appended block, drop the sibling guard file.
            let stripped = content[..idx].to_string();
            std::fs::write(&shared_hook_path, &stripped)?;
            let sibling = shared_hooks_dir.join("pre-commit-cas-guard");
            if sibling.exists() {
                let _ = std::fs::remove_file(&sibling);
            }
            tracing::info!(
                "cas-2491 migration: stripped legacy Cassy guard chained onto project hook at {:?}",
                shared_hook_path
            );
        } else {
            // Guard-only file (the unconditional pre-cas-2491 case) — remove outright.
            std::fs::remove_file(&shared_hook_path)?;
            tracing::info!(
                "cas-2491 migration: removed legacy guard-only pre-commit hook at {:?}",
                shared_hook_path
            );
        }

        Ok(())
    }

    /// Install the Cassy worker commit and push guards, scoped to `worktree_path` alone.
    ///
    /// # Why not just `git rev-parse --git-path hooks` (cas-2491)
    ///
    /// Git worktrees are linked checkouts that share a single COMMON git dir —
    /// `git rev-parse --git-path hooks` resolves to that one shared hooks
    /// directory for the main checkout *and* every linked worktree alike. The
    /// original implementation installed straight into that shared path, so
    /// the guard it wrote for an isolated worker's worktree was, in fact, the
    /// *same file* backing `git commit` in the primary checkout. After the
    /// factory exited (or crashed) the guard stayed behind and silently
    /// blocked the repo owner's own commits on `main`/`master`.
    ///
    /// The fix scopes the guard using git's per-worktree config extension:
    /// each worktree gets a private hooks directory under its own
    /// (non-shared) git-dir — `$GIT_DIR/hooks-cas-guard`, where `$GIT_DIR` for
    /// a linked worktree is `<repo>/.git/worktrees/<name>` — and
    /// `core.hooksPath` is pointed at it via `git config --worktree`, which
    /// requires `extensions.worktreeConfig = true` to store the override in a
    /// worktree-private `config.worktree` file instead of the shared
    /// `.git/config`. This is scoping, not teardown: it holds even if the
    /// factory is killed with `SIGKILL` and shutdown never runs, and the
    /// override disappears automatically when the worktree itself is removed
    /// (`git worktree remove` deletes `$GIT_DIR/worktrees/<name>` outright).
    ///
    /// # Migration for already-leaked guards
    ///
    /// Scoping alone only stops *future* installs from leaking — it does
    /// nothing for a shared-hooks-dir guard a pre-fix build already wrote
    /// (which, on a real machine, silently blocks the owner's commits right
    /// now). Every call therefore starts with
    /// [`Self::cleanup_legacy_shared_guard`], which detects and removes that
    /// specific artifact before anything else runs.
    ///
    /// The push guard records blocked destinations as `WorkerPushBlocked`
    /// activity, so supervisors can see the incident even when the worker's
    /// harness never reaches its PreToolUse hook. Non-fatal failures are logged
    /// as warnings by callers — LAYER 1 (PreToolUse) and LAYER 3 (SessionStart)
    /// are the primary guards.
    pub fn install_worker_pre_commit_hook(
        worktree_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        // Migration (cas-2491): remove any guard a pre-fix build left behind
        // directly in the shared/common hooks dir, BEFORE inspecting that
        // location for a "pre-existing project hook" to preserve below —
        // otherwise a legacy Cassy guard would be mistaken for one and chained
        // into the new private hook instead of being cleaned up.
        Self::cleanup_legacy_shared_guard(worktree_path)?;

        // Private git-dir for this worktree: `.git` for a plain checkout, or
        // `.git/worktrees/<name>` for a linked worktree (never shared).
        let git_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-dir"])?;

        // Whatever hooks dir is *currently* effective (before we scope
        // anything) — on first install this is the shared/common dir; on
        // reinstall it's already our private dir from a prior call.
        let effective_hooks_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-path", "hooks"])?;

        let private_hooks_dir = git_dir.join("hooks-cas-guard");
        std::fs::create_dir_all(&private_hooks_dir)?;

        let hook_path = private_hooks_dir.join("pre-commit");
        let installed_hook = std::fs::read_to_string(&hook_path).unwrap_or_default();

        if installed_hook.contains(Self::GUARD_MARKER) {
            let (guard_path, installed_guard) =
                if installed_hook.contains(Self::GUARD_SOURCING_HEADER) {
                    let guard_path = private_hooks_dir.join("pre-commit-cas-guard");
                    let installed_guard = std::fs::read_to_string(&guard_path).unwrap_or_default();
                    (guard_path, installed_guard)
                } else {
                    (hook_path, installed_hook)
                };
            if installed_guard != Self::WORKER_PRE_COMMIT_HOOK {
                std::fs::write(&guard_path, Self::WORKER_PRE_COMMIT_HOOK)?;
                std::fs::set_permissions(&guard_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!("Refreshed Cassy worker pre-commit guard at {:?}", guard_path);
            }
        } else {
            let preexisting_project_hook = effective_hooks_dir.join("pre-commit");
            if preexisting_project_hook != hook_path && preexisting_project_hook.exists() {
                let existing = std::fs::read_to_string(&preexisting_project_hook)?;
                Self::write_guard_alongside(&private_hooks_dir, &hook_path, &existing)?;
                tracing::info!(
                    "Installed Cassy worker pre-commit guard at {:?} (chained to existing project hook {:?})",
                    hook_path,
                    preexisting_project_hook
                );
            } else {
                std::fs::write(&hook_path, Self::WORKER_PRE_COMMIT_HOOK)?;
                std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!("Installed Cassy worker pre-commit guard at {:?}", hook_path);
            }
        }

        let push_hook_path = private_hooks_dir.join("pre-push");
        let installed_push_guard = std::fs::read_to_string(&push_hook_path).unwrap_or_default();
        if installed_push_guard.contains("Cassy factory worker push guard") {
            // Refresh any installed guard in place, keeping its chain, so a
            // guard from a cas-38e7 build regains the fast-rows delegation.
            let chained = private_hooks_dir.join("pre-push-project-hook");
            if chained.exists() {
                let existing = std::fs::read_to_string(&chained)?;
                Self::write_push_guard_alongside(&private_hooks_dir, &push_hook_path, &existing)?;
            } else {
                std::fs::write(&push_hook_path, Self::WORKER_PRE_PUSH_HOOK)?;
            }
            tracing::info!("Refreshed Cassy worker pre-push guard at {:?}", push_hook_path);
        } else {
            let preexisting_project_hook = effective_hooks_dir.join("pre-push");
            if preexisting_project_hook.exists() {
                let existing = std::fs::read_to_string(&preexisting_project_hook)?;
                Self::write_push_guard_alongside(&private_hooks_dir, &push_hook_path, &existing)?;
                tracing::info!(
                    "Installed Cassy worker pre-push guard at {:?} (chained to existing project hook {:?})",
                    push_hook_path,
                    preexisting_project_hook
                );
            } else {
                std::fs::write(&push_hook_path, Self::WORKER_PRE_PUSH_HOOK)?;
                std::fs::set_permissions(&push_hook_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!(
                    "Installed Cassy worker pre-push guard at {:?}",
                    push_hook_path
                );
            }
        }

        // Scope core.hooksPath to THIS worktree only, so the guard never
        // leaks into the main checkout or sibling worktrees (cas-2491).
        Self::run_git_ok(
            worktree_path,
            &["config", "extensions.worktreeConfig", "true"],
        )?;
        Self::run_git_ok(
            worktree_path,
            &[
                "config",
                "--worktree",
                "core.hooksPath",
                &private_hooks_dir.to_string_lossy(),
            ],
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestEnvGuard;

    /// Point the manager at a temp directory instead of `~/.claude/teams/...`
    /// so the test doesn't collide with real factory sessions. We keep the
    /// production constructor in place and just override the internal paths;
    /// that also exercises the real file layout the supervisor CLI sees.
    fn manager_in(tmp: &std::path::Path, name: &str) -> TeamsManager {
        let teams_dir = tmp.join(".claude").join("teams").join(name);
        let inboxes_dir = teams_dir.join("inboxes");
        TeamsManager {
            team_name: name.to_string(),
            teams_dir,
            inboxes_dir,
            config: std::sync::Mutex::new(None),
        }
    }

    fn owned_team_in(home: &std::path::Path, name: &str, pid: u32) -> TeamsManager {
        let manager = manager_in(home, name);
        manager
            .init_team_config(
                &["first-worker".into()],
                home,
                &std::collections::HashMap::new(),
                "live-lead-session",
            )
            .unwrap();
        let mut config = manager.config.lock().unwrap();
        let roster = config.as_mut().unwrap();
        roster.cas_home = Some(home.to_path_buf());
        roster.cas_daemon_pid = Some(pid);
        std::fs::write(
            manager.teams_dir.join("config.json"),
            serde_json::to_string_pretty(roster).unwrap(),
        )
        .unwrap();
        drop(config);
        manager
    }

    #[test]
    fn foreign_home_cleanup_never_deletes_shared_claude_teams() {
        let owner = tempfile::tempdir().unwrap();
        let rig_home = tempfile::tempdir().unwrap();
        let manager = owned_team_in(owner.path(), "live-session", std::process::id());
        // Missing sockets in a QA HOME previously deleted this entire tree.
        let root = owner.path().join(".claude/teams");
        TeamsManager::cleanup_orphans_in(
            rig_home.path(),
            &root,
            std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
        );
        assert!(manager.teams_dir.join("config.json").is_file());
        assert!(manager.inboxes_dir.join("supervisor.json").is_file());
    }

    #[test]
    fn orphan_cleanup_requires_owner_dead_pid_and_old_tree() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".claude/teams");
        let live = owned_team_in(home.path(), "live", std::process::id());
        let dead_pid = i32::MAX as u32;
        assert!(!daemon_pid_alive(dead_pid));
        let dead = owned_team_in(home.path(), "dead", dead_pid);
        let socket = owned_team_in(home.path(), "socket", dead_pid);
        std::fs::create_dir_all(home.path().join(".cas")).unwrap();
        std::fs::write(
            home.path().join(".cas/factory-socket.sock"),
            "socket marker",
        )
        .unwrap();
        // A foreign or legacy Claude tree is never ours to reap.
        let legacy = owned_team_in(home.path(), "legacy", dead_pid);
        let mut config = legacy.config.lock().unwrap().clone().unwrap();
        config.cas_home = None;
        std::fs::write(
            legacy.teams_dir.join("config.json"),
            serde_json::to_string(&config).unwrap(),
        )
        .unwrap();

        TeamsManager::cleanup_orphans_in(home.path(), &root, std::time::SystemTime::now());
        assert!(
            dead.teams_dir.exists(),
            "recent startup without a socket is not orphaned"
        );
        TeamsManager::cleanup_orphans_in(
            home.path(),
            &root,
            std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
        );
        assert!(
            live.teams_dir.exists(),
            "a live PID wins over an absent socket"
        );
        assert!(
            !dead.teams_dir.exists(),
            "old owned dead teams can still be reclaimed"
        );
        assert!(socket.teams_dir.exists());
        assert!(legacy.teams_dir.exists());
    }

    #[test]
    fn deleted_team_tree_repairs_from_current_roster_on_next_merge_relay() {
        let home = tempfile::tempdir().unwrap();
        let manager = owned_team_in(home.path(), "relay-session", std::process::id());
        manager.add_member("parked-worker", home.path(), 1).unwrap();
        manager.remove_member("first-worker").unwrap();
        std::fs::remove_dir_all(&manager.teams_dir).unwrap();
        let start = std::time::Instant::now();
        manager
            .write_to_inbox_for_merge_alert(
                "supervisor",
                "parked-worker",
                "Ready for merge",
                Some("parked delivery"),
                None,
                "cas-5569",
            )
            .unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(60));
        let restored: TeamConfig = serde_json::from_str(
            &std::fs::read_to_string(manager.teams_dir.join("config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored.lead_session_id, "live-lead-session");
        assert!(
            restored
                .members
                .iter()
                .any(|member| member.name == "parked-worker")
        );
        assert!(
            !restored
                .members
                .iter()
                .any(|member| member.name == "first-worker")
        );
        assert!(manager.inboxes_dir.join("parked-worker.json").exists());
        assert!(manager.teams_dir.join("supervisor-settings.json").exists());
        manager
            .write_to_inbox_for_merge_alert(
                "supervisor",
                "parked-worker",
                "Ready for merge",
                Some("parked delivery"),
                None,
                "cas-5569",
            )
            .unwrap();
        let rows = read_rows(&manager.teams_dir, "supervisor");
        assert_eq!(rows.len(), 1, "recovery/retry must not duplicate the relay");
        assert_eq!(rows[0]["retract_task"], "cas-5569");
    }

    #[test]
    fn repair_preserves_unread_inboxes_and_existing_harness_config() {
        let home = tempfile::tempdir().unwrap();
        let manager = owned_team_in(home.path(), "partial-loss", std::process::id());
        manager
            .write_to_inbox("supervisor", "worker", "unread", None, None)
            .unwrap();
        std::fs::remove_file(manager.teams_dir.join("config.json")).unwrap();
        manager.ensure_team_tree().unwrap();
        assert_eq!(
            read_rows(&manager.teams_dir, "supervisor")[0]["text"],
            "unread"
        );
        let config_path = manager.teams_dir.join("config.json");
        let mut config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        config["harnessExtension"] = serde_json::json!("preserve me");
        let bytes = serde_json::to_vec(&config).unwrap();
        std::fs::write(&config_path, &bytes).unwrap();
        std::fs::remove_dir_all(&manager.inboxes_dir).unwrap();
        manager.ensure_team_tree().unwrap();
        assert_eq!(std::fs::read(&config_path).unwrap(), bytes);
        assert!(manager.inboxes_dir.join("supervisor.json").is_file());
    }

    #[test]
    fn teammate_spawn_restores_deleted_team_before_join_flags() {
        let home = tempfile::tempdir().unwrap();
        let manager = owned_team_in(home.path(), "spawn-session", std::process::id());
        std::fs::remove_dir_all(&manager.teams_dir).unwrap();
        let flags = manager.spawn_config_for("first-worker", "general-purpose", "blue", None);
        assert_eq!(flags.team_name, "spawn-session");
        assert!(manager.teams_dir.join("config.json").is_file());
        assert!(std::path::Path::new(flags.settings_path.as_ref().unwrap()).is_file());
    }

    // ---- cas-7aa2 (GH #176): the cross-config-dir dual-write shape ----
    //
    // Reproduces the live 2026-08-08 specimen: warm-stork-30 was spawned with
    // `config_dir: "~/.claude"` (spawn_queue id=582) while the daemon and the
    // supervisor ran under `~/.claude-alt`. Its native SendMessage rows piled
    // up unread in `~/.claude/teams/cas-src-zealous-finch-10/inboxes/
    // supervisor.json` — a tree holding nothing but `inboxes/`, no
    // `config.json` — where no reader has ever existed.

    /// Build a teams tree with no `config.json`: exactly what a native
    /// `SendMessage` conjures in a sender's config dir when the factory lives
    /// elsewhere. Rows carry the native-only `msgV`/`msg_id`/`type` fields the
    /// typed `InboxMessage` does not model, so the test also pins that the
    /// sweep does not silently drop them.
    fn stranded_tree(tmp: &std::path::Path, session: &str) -> std::path::PathBuf {
        let team_dir = tmp.join(".claude").join("teams").join(session);
        std::fs::create_dir_all(team_dir.join("inboxes")).expect("inboxes dir");
        team_dir
    }

    fn write_native_rows(team_dir: &std::path::Path, inbox: &str, rows: serde_json::Value) {
        std::fs::write(
            team_dir.join("inboxes").join(format!("{inbox}.json")),
            serde_json::to_string_pretty(&rows).expect("serialize"),
        )
        .expect("write inbox");
    }

    fn read_rows(team_dir: &std::path::Path, inbox: &str) -> Vec<serde_json::Value> {
        let content =
            std::fs::read_to_string(team_dir.join("inboxes").join(format!("{inbox}.json")))
                .expect("read inbox");
        serde_json::from_str(&content).expect("parse inbox")
    }

    fn native_row(from: &str, text: &str, read: bool) -> serde_json::Value {
        serde_json::json!({
            "from": from,
            "text": text,
            "summary": "s",
            "timestamp": "2026-08-08T01:05:35.531Z",
            "color": "magenta",
            "msgV": 1,
            "msg_id": "f73987b4-7acb-41a9-91b2-47acd433f109",
            "type": "message",
            "read": read,
        })
    }

    #[test]
    fn stranded_native_copies_in_a_non_factory_tree_are_made_inert_cas_7aa2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
        write_native_rows(
            &team_dir,
            "supervisor",
            serde_json::json!([
                native_row("warm-stork-30", "ACK cas-e679 — started.", false),
                native_row("warm-stork-30", "cas-e679 DONE.", false),
            ]),
        );

        let reaped = reap_stranded_native_inbox_copies_in(
            &team_dir,
            &["warm-stork-30".to_string()],
        );

        assert_eq!(reaped, 2, "both unread strays must be neutralised");
        let rows = read_rows(&team_dir, "supervisor");
        assert!(
            rows.iter().all(|r| r["read"] == serde_json::json!(true)),
            "a read row is never injected by the harness and becomes retention-eligible: {rows:?}"
        );
        assert_eq!(
            rows[0]["msg_id"],
            serde_json::json!("f73987b4-7acb-41a9-91b2-47acd433f109"),
            "native-only fields must survive the rewrite — reserializing through \
             InboxMessage would drop msgV/msg_id/type"
        );
        assert_eq!(
            rows[0]["text"],
            serde_json::json!("ACK cas-e679 — started."),
            "the evidence text is preserved, not deleted"
        );
    }

    /// THE REGRESSION GUARD. In the factory's own tree the daemon's delivery
    /// copy lives in these same files; marking it read would silently destroy
    /// real delivery. `config.json` is the discriminator.
    #[test]
    fn the_factory_owned_tree_is_never_swept_cas_7aa2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
        std::fs::write(team_dir.join("config.json"), "{}").expect("config.json");
        write_native_rows(
            &team_dir,
            "supervisor",
            serde_json::json!([native_row("brave-fox-53", "undelivered work", false)]),
        );

        let reaped = reap_stranded_native_inbox_copies_in(&team_dir, &[]);

        assert_eq!(reaped, 0, "presence of config.json means the daemon delivers here");
        let rows = read_rows(&team_dir, "supervisor");
        assert_eq!(
            rows[0]["read"],
            serde_json::json!(false),
            "an undelivered message in the factory's own tree must stay unread"
        );
    }

    #[test]
    fn the_callers_own_inboxes_are_left_exactly_as_found_cas_7aa2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
        write_native_rows(
            &team_dir,
            "warm-stork-30",
            serde_json::json!([native_row("brave-fox-53", "for you", false)]),
        );
        write_native_rows(
            &team_dir,
            "supervisor",
            serde_json::json!([native_row("warm-stork-30", "stray", false)]),
        );

        // The supervisor alias is passed alongside the pane name because that
        // is the file a supervisor's own mail arrives under.
        let reaped = reap_stranded_native_inbox_copies_in(
            &team_dir,
            &["warm-stork-30".to_string()],
        );

        assert_eq!(reaped, 1, "only the stray in another agent's inbox is swept");
        assert_eq!(
            read_rows(&team_dir, "warm-stork-30")[0]["read"],
            serde_json::json!(false),
            "an inbox the caller may legitimately read is never touched"
        );
        assert_eq!(
            read_rows(&team_dir, "supervisor")[0]["read"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn already_read_rows_are_not_recounted_and_a_missing_tree_is_a_noop_cas_7aa2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
        write_native_rows(
            &team_dir,
            "supervisor",
            serde_json::json!([native_row("warm-stork-30", "already inert", true)]),
        );

        assert_eq!(
            reap_stranded_native_inbox_copies_in(&team_dir, &[]),
            0,
            "the sweep is idempotent — a second pass reaps nothing"
        );
        assert_eq!(
            reap_stranded_native_inbox_copies_in(&tmp.path().join("no-such-tree"), &[]),
            0,
            "no tree at all is a silent no-op, never an error"
        );
    }

    // ---- cas-3585: team dir must follow the active CLAUDE_CONFIG_DIR ----

    #[test]
    fn config_dir_defaults_to_dot_claude_when_env_unset() {
        let home = std::path::Path::new("/home/tester");
        assert_eq!(
            claude_config_dir_from(home, None),
            home.join(".claude"),
            "no override must keep the historical ~/.claude layout"
        );
        assert_eq!(
            claude_config_dir_from(home, Some("   ")),
            home.join(".claude"),
            "blank override must not produce a bare-home teams tree"
        );
    }

    #[test]
    fn config_dir_expands_tilde_and_relative_overrides_against_home() {
        let home = std::path::Path::new("/home/tester");
        assert_eq!(
            claude_config_dir_from(home, Some("~/.claude-alt")),
            home.join(".claude-alt")
        );
        assert_eq!(
            claude_config_dir_from(home, Some(".claude-alt")),
            home.join(".claude-alt")
        );
        assert_eq!(
            claude_config_dir_from(home, Some("/srv/claude-cfg")),
            std::path::PathBuf::from("/srv/claude-cfg")
        );
    }

    /// AC1 + AC3: with `CLAUDE_CONFIG_DIR=~/.claude-alt` the team dir, inbox
    /// dir and every `--settings` path handed to `claude` live under the alt
    /// config dir — and nothing is written under the default `~/.claude`.
    #[test]
    fn team_paths_follow_non_default_config_dir() {
        let mut guard = TestEnvGuard::temp_home();
        let home = guard.home().to_path_buf();
        guard.set("CLAUDE_CONFIG_DIR", home.join(".claude-alt"));

        let session = "cas-src-alt-account-01";
        let alt_team_dir = home.join(".claude-alt").join("teams").join(session);

        let tm = TeamsManager::new(session);
        assert_eq!(tm.teams_dir, alt_team_dir);
        assert_eq!(tm.inboxes_dir, alt_team_dir.join("inboxes"));

        assert_eq!(
            TeamsManager::supervisor_settings_path_for(session),
            alt_team_dir.join("supervisor-settings.json")
        );
        assert_eq!(
            TeamsManager::worker_settings_path_for(session, "worker-1"),
            alt_team_dir.join("worker-1-settings.json")
        );

        // The eager pre-write invariant must hold in the alt dir too: the
        // `--settings` path in the spawn config has to exist on disk.
        let workers = vec!["worker-1".to_string()];
        let (configs, _lead) = TeamsManager::build_configs_for_mux(session, "supervisor", &workers);
        for (name, cfg) in &configs {
            let path = std::path::PathBuf::from(
                cfg.settings_path
                    .as_ref()
                    .unwrap_or_else(|| panic!("{name} has no settings path")),
            );
            assert!(
                path.starts_with(&alt_team_dir),
                "{name} settings path {path:?} escaped the alt config dir"
            );
            assert!(path.is_file(), "{name} settings file was not pre-written");
        }

        // GH #239: the director-message/team-spawn shape launches the
        // supervisor with this alt-profile `--settings` file. It must retain
        // the same SessionStart hook that a directly launched session gets,
        // or `handle_session_start` (and thus session context) has no
        // chance to run at all.
        let supervisor_settings = std::fs::read_to_string(
            alt_team_dir.join("supervisor-settings.json"),
        )
        .expect("alt-profile supervisor settings must be readable");
        let supervisor_settings: serde_json::Value =
            serde_json::from_str(&supervisor_settings).expect("settings must be valid JSON");
        let session_start_command = supervisor_settings["hooks"]["SessionStart"][0]["hooks"][0]
            ["command"]
            .as_str();
        assert_eq!(
            session_start_command,
            Some("cas hook SessionStart"),
            "the director-message alt-profile supervisor must invoke the same SessionStart handler as direct launches"
        );

        assert!(
            !home.join(".claude").join("teams").exists(),
            "nothing may be written under the default config dir when an override is active"
        );
    }

    /// AC3: with no override the historical `~/.claude/teams/...` layout is
    /// byte-for-byte unchanged.
    #[test]
    fn team_paths_default_to_dot_claude_without_override() {
        let mut guard = TestEnvGuard::temp_home();
        let home = guard.home().to_path_buf();
        guard.remove("CLAUDE_CONFIG_DIR");

        let session = "cas-src-default-account-01";
        let default_team_dir = home.join(".claude").join("teams").join(session);

        let tm = TeamsManager::new(session);
        assert_eq!(tm.teams_dir, default_team_dir);
        assert_eq!(tm.inboxes_dir, default_team_dir.join("inboxes"));
        assert_eq!(
            TeamsManager::supervisor_settings_path_for(session),
            default_team_dir.join("supervisor-settings.json")
        );
        assert_eq!(
            TeamsManager::worker_settings_path_for(session, "worker-1"),
            default_team_dir.join("worker-1-settings.json")
        );
    }

    // ---- cas-c73d (GH #177): deliver into the RECIPIENT's config dir --------
    //
    // Live specimen (2026-08-08, v2.52.0): spawn_queue id=605 spawned
    // zen-merlin-47 with `config_dir: "~/.claude"` while the daemon ran under
    // `~/.claude-alt`. Its inbox rows were written to the alt tree; its harness
    // polled `~/.claude/teams/<session>/inboxes/zen-merlin-47.json`, which the
    // daemon had never created. The worker booted deaf: three normal
    // deliveries produced no turn at all, and only an urgent PTY interrupt
    // reached it.

    /// A daemon rooted in `.claude-alt` plus the recipient's own `~/.claude`
    /// tree, both under one temp HOME.
    fn cross_config_dir_session(label: &str) -> (TestEnvGuard, TeamsManager, String) {
        let mut guard = TestEnvGuard::temp_home();
        let home = guard.home().to_path_buf();
        guard.set("CLAUDE_CONFIG_DIR", home.join(".claude-alt"));
        let session = format!("cas-c73d-{label}");
        let daemon = TeamsManager::new(&session);
        std::fs::create_dir_all(&daemon.inboxes_dir).expect("daemon inboxes");
        std::fs::write(daemon.teams_dir.join("config.json"), r#"{"name":"team"}"#)
            .expect("daemon config.json");
        (guard, daemon, session)
    }

    #[test]
    fn view_for_config_dir_is_none_for_the_daemons_own_tree_cas_c73d() {
        let (guard, daemon, _session) = cross_config_dir_session("same-tree");
        let home = guard.home().to_path_buf();

        assert!(
            daemon.view_for_config_dir(None).is_none(),
            "a worker with no config_dir override must keep using the daemon's tree"
        );
        assert!(
            daemon.view_for_config_dir(Some("   ")).is_none(),
            "a blank override must not redirect delivery"
        );
        assert!(
            daemon.view_for_config_dir(Some("~/.claude-alt")).is_none(),
            "the daemon's OWN config dir, spelled differently, is still the daemon's tree"
        );
        assert!(
            daemon
                .view_for_config_dir(Some(home.join(".claude-alt").to_str().unwrap()))
                .is_none(),
            "an absolute spelling of the daemon's config dir must also resolve to no redirect"
        );
    }

    /// The core fix: a normal (non-urgent) inbox write for a `config_dir`
    /// worker lands in the file that worker's harness polls, not the daemon's.
    #[test]
    fn normal_delivery_reaches_a_config_dir_workers_own_inbox_cas_c73d() {
        let (guard, daemon, session) = cross_config_dir_session("delivery");
        let home = guard.home().to_path_buf();
        let worker = "zen-merlin-47";

        let view = daemon
            .view_for_config_dir(Some("~/.claude"))
            .expect("a different config dir must produce a redirected view");
        view.provision_mirror_from(&daemon, worker)
            .expect("provision the recipient's tree");
        view.write_to_inbox(worker, DIRECTOR_AGENT_NAME, "start cas-aecf", None, None)
            .expect("write to the recipient's inbox");

        let recipient_inbox = home
            .join(".claude")
            .join("teams")
            .join(&session)
            .join("inboxes")
            .join(format!("{worker}.json"));
        let rows: Vec<InboxMessage> =
            serde_json::from_str(&std::fs::read_to_string(&recipient_inbox).expect("read inbox"))
                .expect("parse inbox");
        assert_eq!(rows.len(), 1, "the harness's own inbox file must hold the message");
        assert_eq!(rows[0].text, "start cas-aecf");
        assert!(!rows[0].read, "a fresh delivery must be unread");

        assert!(
            !daemon
                .inboxes_dir
                .join(format!("{worker}.json"))
                .exists(),
            "nothing may be written into the daemon's tree for a worker that never reads it"
        );
        // The presence check the deferred-consume path runs (cas-ceae) must
        // agree with the write, or a row the recipient has not seen is
        // consumed as delivered.
        assert!(
            view.inbox_has_unread_copy(worker, DIRECTOR_AGENT_NAME, "start cas-aecf"),
            "the receipt check must read the same tree the delivery wrote"
        );
        assert!(
            !daemon.inbox_has_unread_copy(worker, DIRECTOR_AGENT_NAME, "start cas-aecf"),
            "the daemon's tree knows nothing about this row — pinning why the check must be redirected"
        );
    }

    /// AC3: the cas-7aa2 dead-letter sweep must not reap a tree the daemon now
    /// delivers into. `config.json` is that sweep's discriminator, so the
    /// mirror has to carry it — otherwise another agent running in the
    /// recipient's config dir would mark real, undelivered rows read.
    #[test]
    fn mirrored_tree_is_off_limits_to_the_dead_letter_sweep_cas_c73d() {
        let (guard, daemon, session) = cross_config_dir_session("sweep");
        let home = guard.home().to_path_buf();
        let worker = "zen-merlin-47";

        let view = daemon.view_for_config_dir(Some("~/.claude")).expect("view");
        view.provision_mirror_from(&daemon, worker).expect("provision");
        view.write_to_inbox(worker, DIRECTOR_AGENT_NAME, "assignment", None, None)
            .expect("deliver");

        let mirrored = home.join(".claude").join("teams").join(&session);
        assert!(
            mirrored.join("config.json").is_file(),
            "the mirror must carry the factory's roster: the harness reads it, and the \
             cas-7aa2 sweep keys on it"
        );
        // A different agent in that config dir sweeping (its own inbox is not
        // the worker's) must leave the delivery alone.
        assert_eq!(
            reap_stranded_native_inbox_copies_in(&mirrored, &["someone-else".to_string()]),
            0,
            "a tree the daemon delivers into is not a dead-letter tree"
        );
        let rows: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mirrored.join("inboxes").join(format!("{worker}.json")))
                .expect("read"),
        )
        .expect("parse");
        assert!(!rows[0].read, "the sweep must not have made a live delivery inert");
    }

    /// Native `SendMessage` strays the worker's own harness wrote into its
    /// config dir (`inboxes/supervisor.json` — the supervisor never runs
    /// there) are made inert when the mirror is provisioned, because mirroring
    /// `config.json` permanently exempts this tree from the cas-7aa2 sweep.
    #[test]
    fn provisioning_the_mirror_neutralises_native_strays_cas_c73d() {
        let (_guard, daemon, _session) = cross_config_dir_session("strays");
        let worker = "zen-merlin-47";

        let view = daemon.view_for_config_dir(Some("~/.claude")).expect("view");
        std::fs::create_dir_all(&view.inboxes_dir).expect("inboxes");
        write_native_rows(
            &view.teams_dir,
            "supervisor",
            serde_json::json!([native_row(worker, "cas-aecf done", false)]),
        );

        view.provision_mirror_from(&daemon, worker).expect("provision");

        let rows = read_rows(&view.teams_dir, "supervisor");
        assert_eq!(
            rows[0].get("read").and_then(|v| v.as_bool()),
            Some(true),
            "a stray addressed to an agent that never runs in this tree must be inert"
        );
        assert_eq!(
            rows[0].get("msg_id").and_then(|v| v.as_str()),
            Some("f73987b4-7acb-41a9-91b2-47acd433f109"),
            "native-only fields must survive the rewrite"
        );
    }

    #[cfg(unix)]
    struct ForkedDescriptorHolder {
        pid: libc::pid_t,
        release_fd: libc::c_int,
    }

    #[cfg(unix)]
    impl Drop for ForkedDescriptorHolder {
        fn drop(&mut self) {
            let byte = 1u8;
            unsafe {
                let _ = libc::write(
                    self.release_fd,
                    (&byte as *const u8).cast::<libc::c_void>(),
                    1,
                );
                libc::close(self.release_fd);
                let mut status = 0;
                let _ = libc::waitpid(self.pid, &mut status, 0);
            }
        }
    }

    #[cfg(unix)]
    fn fork_while_lock_is_held() -> ForkedDescriptorHolder {
        let mut pipe_fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let child = unsafe { libc::fork() };
        assert!(
            child >= 0,
            "fork failed: {}",
            std::io::Error::last_os_error()
        );
        if child == 0 {
            unsafe {
                libc::close(pipe_fds[1]);
                let mut byte = 0u8;
                let _ = libc::read(
                    pipe_fds[0],
                    (&mut byte as *mut u8).cast::<libc::c_void>(),
                    1,
                );
                libc::close(pipe_fds[0]);
                libc::_exit(0);
            }
        }

        unsafe { libc::close(pipe_fds[0]) };
        ForkedDescriptorHolder {
            pid: child,
            release_fd: pipe_fds[1],
        }
    }

    #[cfg(unix)]
    #[test]
    fn inbox_lock_releases_after_post_lock_write_error_with_forked_child() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox_path = tmp.path().join("supervisor.json");
        std::fs::write(&inbox_path, "[]").unwrap();
        let invalid_write_target = tmp.path().join("write-target-is-a-directory");
        std::fs::create_dir(&invalid_write_target).unwrap();

        let mut child = None;
        let error = TeamsManager::with_exclusive_inbox_lock(&inbox_path, || {
            child = Some(fork_while_lock_is_held());
            std::fs::write(&invalid_write_target, "force an error after LOCK_EX")?;
            Ok(())
        })
        .unwrap_err();
        assert!(
            error.downcast_ref::<std::io::Error>().is_some(),
            "the injected post-lock failure must remain an I/O error: {error:#}"
        );

        // cas-c312: writers serialize on the stable sibling lock file.
        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(inbox_lock_path(&inbox_path))
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&contender)
            .expect("an error exit must release LOCK_EX even while a forked child retains the fd");
        fs2::FileExt::unlock(&contender).unwrap();
        drop(child.take());
    }

    fn c312_manager(root: &std::path::Path) -> TeamsManager {
        let inboxes_dir = root.join("inboxes");
        std::fs::create_dir_all(&inboxes_dir).unwrap();
        TeamsManager {
            team_name: "cas-src-test".to_string(),
            teams_dir: root.to_path_buf(),
            inboxes_dir,
            config: std::sync::Mutex::new(None),
        }
    }

    /// cas-c312: CI run 38948837325 read a worker inbox while a job thread
    /// was writing it and parsed an empty file ("EOF while parsing"). Readers
    /// take no lock (the harness, `inbox_has_unread_copy`, `unread_alerts`),
    /// so a write must replace the file whole, never truncate it first.
    #[test]
    fn concurrent_inbox_reader_never_sees_an_empty_or_partial_file_cas_c312() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let teams = c312_manager(tmp.path());
        teams.write_to_inbox("worker", "supervisor", "seed", None, None).unwrap();
        let path = teams.inboxes_dir.join("worker.json");
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let done = done.clone();
            std::thread::spawn(move || {
                let (mut reads, mut torn) = (0usize, Vec::new());
                while !done.load(Ordering::Acquire) {
                    reads += 1;
                    match std::fs::read_to_string(&path) {
                        Ok(content) => {
                            if serde_json::from_str::<Vec<InboxMessage>>(&content).is_err() {
                                torn.push(content.len());
                            }
                        }
                        Err(error) => torn.push(error.raw_os_error().unwrap_or(-1) as usize),
                    }
                }
                (reads, torn)
            })
        };
        let padding = "x".repeat(2048);
        for index in 0..300 {
            teams
                .write_to_inbox("worker", "supervisor", &format!("message {index} {padding}"), None, None)
                .unwrap();
        }
        done.store(true, Ordering::Release);
        let (reads, torn) = reader.join().unwrap();
        assert!(reads > 0, "the reader must have overlapped the writes");
        assert!(torn.is_empty(), "{} of {reads} reads saw a torn inbox: {torn:?}", torn.len());
    }

    /// cas-c312: replacing the file swaps its inode, so writers serialize on
    /// a stable sibling lock file instead. Every contended writer waits its
    /// turn and lands its row: none gives up, none overwrites another.
    #[test]
    fn concurrent_inbox_writers_keep_every_row_across_file_replacement_cas_c312() {
        let tmp = tempfile::tempdir().unwrap();
        c312_manager(tmp.path())
            .write_to_inbox("worker", "supervisor", "seed", None, None)
            .unwrap();
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let root = tmp.path().to_path_buf();
                std::thread::spawn(move || {
                    let teams = c312_manager(&root);
                    for index in 0..40 {
                        teams
                            .write_to_inbox("worker", "supervisor", &format!("writer {writer} row {index}"), None, None)
                            .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let rows: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("inboxes/worker.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(rows.len(), 1 + 8 * 40, "a concurrent write lost rows");
        // The inbox directory holds the inbox and its lock file, nothing staged.
        let mut entries: Vec<String> = std::fs::read_dir(tmp.path().join("inboxes"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries, [".worker.json.cas-lock", "worker.json"]);
    }

    /// cas-ceae (GH #124): the write-time dedup guard sees only copies the
    /// harness has NOT taken yet, so it cannot be the storm guard on its own.
    /// This pins the complementary signal the delivery path needs: the exact
    /// observed sequence — write, harness drains the file, daemon polls again —
    /// must report "no unread copy" so the queue row is consumed instead of
    /// re-appended, and `write_to_inbox` must indeed re-append once drained
    /// (which is the bug, and why the queue row has to be consumed first).
    #[test]
    fn drained_inbox_copy_is_reported_gone_so_the_row_can_be_consumed_cas_ceae() {
        let tmp = tempfile::tempdir().unwrap();
        let inboxes_dir = tmp.path().join("inboxes");
        std::fs::create_dir_all(&inboxes_dir).unwrap();
        let teams = TeamsManager {
            team_name: "cas-src-test".to_string(),
            teams_dir: tmp.path().to_path_buf(),
            inboxes_dir: inboxes_dir.clone(),
            config: std::sync::Mutex::new(None),
        };
        let worker = "loyal-heron-7";
        let text = "Start task cas-ceae — worker inbox storm.";

        assert!(
            !teams.inbox_has_unread_copy(worker, "supervisor", text),
            "nothing written yet: an absent inbox must never look like a pending copy"
        );

        teams
            .write_to_inbox(worker, "supervisor", text, None, None)
            .unwrap();
        assert!(
            teams.inbox_has_unread_copy(worker, "supervisor", text),
            "the copy we just wrote is unread — the row must stay pending"
        );
        assert!(
            !teams.inbox_has_unread_copy(worker, "supervisor", "a different message"),
            "presence is keyed on (from, text), like the write-time dedup guard"
        );
        assert!(
            !teams.inbox_has_unread_copy("proud-tiger-29", "supervisor", text),
            "another worker's inbox is not evidence about this recipient"
        );

        // Claude Code takes the row into its context and removes it — observed
        // every ~2s in the live reproduction.
        std::fs::write(inboxes_dir.join(format!("{worker}.json")), "[]").unwrap();
        assert!(
            !teams.inbox_has_unread_copy(worker, "supervisor", text),
            "after the drain the recipient HAS the message: this is what makes the \
             inbox write a completed delivery"
        );

        // And this is the 385x mechanism: with the row still pending, the very
        // next write appends a brand-new copy, because the dedup guard has
        // nothing left to match on.
        teams
            .write_to_inbox(worker, "supervisor", text, None, None)
            .unwrap();
        let rows: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(inboxes_dir.join(format!("{worker}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "a drained inbox accepts the identical message again — hence the queue row \
             must be consumed at the drain, not re-delivered"
        );
    }

    /// A row the harness marked read (rather than removing) is equally received:
    /// treating it as "still pending" would keep the row alive forever.
    #[test]
    fn a_read_inbox_copy_is_not_pending_cas_ceae() {
        let tmp = tempfile::tempdir().unwrap();
        let inboxes_dir = tmp.path().join("inboxes");
        std::fs::create_dir_all(&inboxes_dir).unwrap();
        let teams = TeamsManager {
            team_name: "cas-src-test".to_string(),
            teams_dir: tmp.path().to_path_buf(),
            inboxes_dir: inboxes_dir.clone(),
            config: std::sync::Mutex::new(None),
        };
        teams
            .write_to_inbox("supervisor", "wise-phoenix-2", "merge request", None, None)
            .unwrap();
        let path = inboxes_dir.join("supervisor.json");
        let mut rows: Vec<InboxMessage> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        rows[0].read = true;
        std::fs::write(&path, serde_json::to_string_pretty(&rows).unwrap()).unwrap();

        assert!(
            !teams.inbox_has_unread_copy("supervisor", "wise-phoenix-2", "merge request"),
            "a read row has been seen by the recipient — the queue row is done"
        );
    }

    /// `supervisor_settings_contents()` must cover every tool family whose
    /// approvals would otherwise hang on the phantom `team-lead` mailbox.
    /// Workers learned the same lesson (Read/Glob/Grep were the original
    /// screenshot's blockers), and the supervisor hits the same ops while
    /// auditing its own `.claude/settings.json`.
    #[test]
    fn supervisor_settings_contents_covers_expected_tools() {
        let body = TeamsManager::supervisor_settings_contents();
        let allow = body
            .get("permissions")
            .and_then(|p| p.get("allow"))
            .and_then(|a| a.as_array())
            .expect("permissions.allow present");
        let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
        for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
            assert!(
                names.contains(&tool),
                "supervisor allowlist must include {tool}, got {names:?}"
            );
        }
    }

    /// Worker allowlist must cover the same filesystem tool families so
    /// every Write/Edit/Read/Glob/Grep/Bash op auto-approves instead of
    /// escalating to the phantom `team-lead`.
    #[test]
    fn worker_settings_contents_covers_expected_tools() {
        let body = TeamsManager::worker_settings_contents();
        let allow = body
            .get("permissions")
            .and_then(|p| p.get("allow"))
            .and_then(|a| a.as_array())
            .expect("permissions.allow present");
        let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
        for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
            assert!(
                names.contains(&tool),
                "worker allowlist must include {tool}, got {names:?}"
            );
        }
        for tool in ["SendMessage", "Agent"] {
            assert!(
                !names.contains(&tool),
                "worker allowlist must not auto-allow intercept-only tool {tool}: {names:?}"
            );
        }
    }

    /// Both per-role settings bodies must wire the factory auto-approve
    /// hooks. Without these entries, `cas hook PreToolUse` and
    /// `cas hook PermissionRequest` are never invoked and the team-mode
    /// UG9 escalation self-deadlocks on every permission gate (the bug that
    /// regressed when `715891c` stripped project-level hooks expecting them
    /// to live in per-member settings, but the per-member settings writer
    /// never had them).
    ///
    /// Emitter must produce shell-form `"command": "cas hook <event>"` so
    /// /doctor accepts the entry on every CC version. The earlier exec-form
    /// shape (cas-9a60) put `"cas"` inside `args` with no `command` field,
    /// which is malformed regardless of #58441 state.
    #[test]
    fn settings_contents_wire_factory_auto_approve_hooks() {
        for (role, body) in [
            ("supervisor", TeamsManager::supervisor_settings_contents()),
            ("worker", TeamsManager::worker_settings_contents()),
        ] {
            let hooks = body
                .get("hooks")
                .unwrap_or_else(|| panic!("{role} settings missing `hooks` block: {body}"));

            assert_eq!(hooks["SubagentStart"][0]["hooks"][0]["command"], "cas hook SubagentStart");

            let pre = hooks
                .get("PreToolUse")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .unwrap_or_else(|| panic!("{role} hooks missing PreToolUse entry: {hooks}"));
            let pre_command = pre
                .get("hooks")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|h| h.get("command"))
                .and_then(|c| c.as_str())
                .unwrap_or_else(|| panic!("{role} PreToolUse missing shell-form command: {pre}"));
            assert_eq!(
                pre_command, "cas hook PreToolUse",
                "{role} PreToolUse must invoke `cas hook PreToolUse` via shell-form command"
            );
            assert_eq!(
                pre["hooks"][0]["onFailure"], "block",
                "{role} PreToolUse guard must fail closed (cas-9c16)"
            );
            let matcher = pre
                .get("matcher")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{role} PreToolUse missing matcher: {pre}"));
            for tool in [
                "Read",
                "Write",
                "Edit",
                "Glob",
                "Grep",
                "Bash",
                "NotebookEdit",
                "SendMessage",
                "Agent",
                "TodoWrite",
                "EnterPlanMode",
            ] {
                assert!(
                    matcher.contains(tool),
                    "{role} PreToolUse matcher must cover {tool}, got {matcher:?}"
                );
            }

            assert!(
                matcher.contains(crate::config::hooks::SLACK_POLICY_MATCHER),
                "{role} factory hook must reach Slack tools and CAS proxy dispatches"
            );

            let perm = hooks
                .get("PermissionRequest")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .unwrap_or_else(|| panic!("{role} hooks missing PermissionRequest entry: {hooks}"));
            let perm_command = perm
                .get("hooks")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|h| h.get("command"))
                .and_then(|c| c.as_str())
                .unwrap_or_else(|| {
                    panic!("{role} PermissionRequest missing shell-form command: {perm}")
                });
            assert_eq!(
                perm_command, "cas hook PermissionRequest",
                "{role} PermissionRequest must invoke `cas hook PermissionRequest` via shell-form command"
            );
        }
    }

    /// `build_configs_for_mux` must populate `settings_path` on every worker
    /// entry (not just the supervisor). Before this fix workers got `None` and
    /// every filesystem tool call escalated to `team-lead`, a mailbox that
    /// doesn't exist, and hung forever.
    #[test]
    fn build_configs_for_mux_sets_settings_path_on_every_worker() {
        let _env = TestEnvGuard::new();
        // Use unique session name so parallel test runs don't race.
        let uniq = format!(
            "worker-allowlist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let (configs, _lead) = TeamsManager::build_configs_for_mux(
            &uniq,
            "supervisor",
            &["worker-a".to_string(), "worker-b".to_string()],
        );

        for worker in ["worker-a", "worker-b"] {
            let w = configs.get(worker).expect("worker config");
            let path = w
                .settings_path
                .as_ref()
                .unwrap_or_else(|| panic!("worker {worker} must carry settings_path"));
            assert!(
                path.ends_with(&format!("{worker}-settings.json")),
                "worker {worker} settings_path should end with {worker}-settings.json, got {path}"
            );
            assert!(
                path.contains(&uniq),
                "worker {worker} settings_path must live under session dir, got {path}"
            );
        }

        // Cleanup
        let root = TeamsManager::supervisor_settings_path_for(&uniq);
        if let Some(dir) = root.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Worker settings files must be written to disk at the moment
    /// `build_configs_for_mux` returns — before any worker PTY is spawned.
    /// A missing file at spawn time means `claude --settings <path>` silently
    /// falls back to the stock allowlist, recreating the hang.
    #[test]
    fn build_configs_for_mux_writes_worker_settings_files_eagerly() {
        let _env = TestEnvGuard::new();
        let uniq = format!(
            "worker-eager-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let worker_a_path = TeamsManager::worker_settings_path_for(&uniq, "worker-a");
        let worker_b_path = TeamsManager::worker_settings_path_for(&uniq, "worker-b");
        assert!(!worker_a_path.exists(), "precondition: worker-a settings file absent");
        assert!(!worker_b_path.exists(), "precondition: worker-b settings file absent");

        let _ = TeamsManager::build_configs_for_mux(
            &uniq,
            "supervisor",
            &["worker-a".to_string(), "worker-b".to_string()],
        );

        assert!(
            worker_a_path.exists(),
            "worker-a settings must be written eagerly at {worker_a_path:?}"
        );
        assert!(
            worker_b_path.exists(),
            "worker-b settings must be written eagerly at {worker_b_path:?}"
        );

        // Cleanup
        if let Some(dir) = worker_a_path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn worker_settings_enable_the_projects_language_server_plugin_cas_c8ed5() {
        let mut env = TestEnvGuard::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut settings_for = |marker: &str| {
            let project = tmp.path().join(marker.replace(['.', '/'], "-"));
            std::fs::create_dir_all(project.join(".cas")).expect("project .cas");
            let marker_path = project.join(marker);
            std::fs::create_dir_all(marker_path.parent().expect("parent")).expect("marker dir");
            std::fs::write(marker_path, "").expect("marker");
            env.set("CAS_ROOT", project.join(".cas"));
            let path = project.join("worker-settings.json");
            TeamsManager::write_worker_settings_to(&path, "session", "worker").expect("write settings");
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).expect("read settings"))
                .expect("json")
        };

        let typescript = settings_for("tsconfig.json");
        assert_eq!(
            typescript["enabledPlugins"],
            serde_json::json!({ (crate::claude_lsp::TYPESCRIPT.plugin): true })
        );
        let nested = settings_for("apps/frontend/package.json");
        assert_eq!(nested["enabledPlugins"], typescript["enabledPlugins"]);
        let python = settings_for("pyproject.toml");
        assert_eq!(
            python["enabledPlugins"],
            serde_json::json!({ (crate::claude_lsp::PYTHON.plugin): true })
        );
        assert!(settings_for("Cargo.toml").get("enabledPlugins").is_none());
    }

    /// Dynamically-spawned workers go through `spawn_config_for` instead of
    /// `build_configs_for_mux`; that path must also write + populate
    /// `settings_path` or the deadlock recurs for runtime-added workers.
    #[test]
    fn spawn_config_for_writes_worker_settings_and_populates_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let uniq = "dynamic-worker-test";
        let tm = manager_in(tmp.path(), uniq);

        let config =
            tm.spawn_config_for("late-joiner", "general-purpose", "blue", Some("lead-xyz"));

        let path = config
            .settings_path
            .as_ref()
            .expect("spawn_config_for must populate settings_path for workers");
        assert!(path.ends_with("late-joiner-settings.json"));

        let on_disk = std::path::PathBuf::from(path);
        assert!(
            on_disk.exists(),
            "spawn_config_for must eagerly write the worker settings file at {on_disk:?}"
        );
    }

    #[test]
    fn init_team_config_writes_supervisor_settings_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tm = manager_in(tmp.path(), "deadlock-test-team");
        let (_configs, lead_session_id) =
            TeamsManager::build_configs_for_mux("deadlock-test-team", "supervisor", &[]);

        tm.init_team_config(&[], tmp.path(), &std::collections::HashMap::new(), &lead_session_id)
            .expect("init");

        let settings_path = tm.teams_dir.join("supervisor-settings.json");
        assert!(
            settings_path.exists(),
            "supervisor-settings.json should be written next to config.json"
        );

        let body = std::fs::read_to_string(&settings_path).expect("read settings");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
        let allow = parsed
            .get("permissions")
            .and_then(|p| p.get("allow"))
            .and_then(|a| a.as_array())
            .expect("permissions.allow array present");

        let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
        // Every filesystem tool family the routing deadlock is observed on.
        // The list was expanded from the original 4 (Write/Edit/Bash/
        // NotebookEdit) after cas-e15d: Read/Glob/Grep were also hanging
        // when the supervisor audited `.claude/settings.json`.
        for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
            assert!(
                names.contains(&tool),
                "supervisor allow must include {tool}, got {names:?}"
            );
        }
    }

    #[test]
    fn build_configs_for_mux_sets_supervisor_settings_path() {
        let _env = TestEnvGuard::new();
        let uniq = format!(
            "routing-supervisor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let (configs, _lead_session_id) = TeamsManager::build_configs_for_mux(
            &uniq,
            "supervisor",
            &["worker-1".to_string(), "worker-2".to_string()],
        );

        let sup = configs.get("supervisor").expect("supervisor config");
        let path = sup
            .settings_path
            .as_ref()
            .expect("supervisor must carry a settings_path so --settings is emitted");
        assert!(
            path.ends_with("supervisor-settings.json"),
            "settings_path should point at supervisor-settings.json, got {path}"
        );
        assert!(
            path.contains(&uniq),
            "settings_path should live under the session's team dir, got {path}"
        );

        // Cleanup
        let root = TeamsManager::supervisor_settings_path_for(&uniq);
        if let Some(dir) = root.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Core invariant: the supervisor settings file must exist on disk by the
    /// time `build_configs_for_mux` returns, because that's the latest moment
    /// before the factory calls `FactoryApp::new` → `Mux::factory` and spawns
    /// the supervisor PTY with `--settings <path>`. A missing file at spawn
    /// time means `claude` silently falls back to the stock allowlist and the
    /// deadlock recurs.
    #[test]
    fn build_configs_for_mux_writes_settings_file_eagerly() {
        let _env = TestEnvGuard::new();
        // Use a unique session name so parallel test runs don't race each
        // other on the same path in $HOME/.claude/teams/. The test cleans
        // up after itself at the end.
        let uniq = format!(
            "deadlock-eager-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let expected_path = TeamsManager::supervisor_settings_path_for(&uniq);
        assert!(
            !expected_path.exists(),
            "precondition: settings file must not exist before build_configs_for_mux"
        );

        let (_configs, _lead_id) =
            TeamsManager::build_configs_for_mux(&uniq, "supervisor", &[]);

        assert!(
            expected_path.exists(),
            "build_configs_for_mux must write supervisor-settings.json eagerly; \
             missing at {expected_path:?} would cause --settings to resolve to \
             nothing when the supervisor PTY spawns"
        );

        // Cleanup
        if let Some(dir) = expected_path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Cross-refresh replay: identical (from, text) writes must no-op while
    /// the original remains in the inbox. Core regression guard for
    /// cas-7f57 / cas-73c8 — workers observed "You have been assigned cas-X"
    /// messages replayed for tasks that were already Closed.
    #[test]
    fn write_to_inbox_dedups_identical_messages_within_window() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t1");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();
        mgr.ensure_inbox("swift-fox").unwrap();

        let msg = "You have been assigned cas-7f57\nTask: dup guard";
        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
            .unwrap();
        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
            .unwrap();
        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            inbox.len(),
            1,
            "identical writes must dedupe down to one entry; inbox={inbox:?}"
        );

        // A genuinely different payload still gets through.
        mgr.write_to_inbox(
            "swift-fox",
            DIRECTOR_AGENT_NAME,
            "Worker is idle — pick up a task",
            None,
            None,
        )
        .unwrap();
        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 2, "distinct payload must not be deduped");

        // Intentional redelivery marker changes text → allowed through.
        mgr.write_to_inbox(
            "swift-fox",
            DIRECTOR_AGENT_NAME,
            "[redelivery] You have been assigned cas-7f57\nTask: dup guard",
            None,
            None,
        )
        .unwrap();
        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            inbox.len(),
            3,
            "redelivery-marked payload must not be content-deduped"
        );
    }

    /// Writes from different senders with the same text are independent —
    /// dedup keys on (from, text). Guards against overly aggressive
    /// collapse that would swallow legitimate cross-sender broadcasts.
    #[test]
    fn write_to_inbox_dedup_is_per_sender() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t2");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();
        mgr.ensure_inbox("swift-fox").unwrap();

        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "ping", None, None)
            .unwrap();
        mgr.write_to_inbox("swift-fox", "supervisor", "ping", None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            inbox.len(),
            2,
            "same text from different senders must both be retained; inbox={inbox:?}"
        );
    }

    // --- cas-ed6c: write_to_inbox_for_worker_idle + prune_stale_idle_alerts -

    /// A tagged write carries `retract_worker` in the persisted row so a
    /// later sweep can find it.
    #[test]
    fn write_to_inbox_for_worker_idle_tags_the_row() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_tag");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker swift-fox is idle with no assigned tasks.",
            None,
            None,
            "swift-fox",
        )
        .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].retract_worker.as_deref(), Some("swift-fox"));
    }

    /// A plain (untagged) `write_to_inbox` write leaves `retract_worker`
    /// `None` — the tag is opt-in, not a default every message gets.
    #[test]
    fn write_to_inbox_plain_write_has_no_retract_worker_tag() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_notag");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox("supervisor", DIRECTOR_AGENT_NAME, "hello", None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox[0].retract_worker, None);
    }

    /// The core cas-ed6c fix: a queued, unread WorkerIdle-class alert about
    /// a worker who has since gained a real assignment is retracted by
    /// `prune_stale_idle_alerts` — this is the exact live-incident shape
    /// (three workers announced idle/ready ~7 minutes after each had a
    /// genuine InProgress assignment) reproduced at the inbox layer.
    #[test]
    fn prune_stale_idle_alerts_retracts_row_for_now_assigned_worker() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_prune");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker swift-fox is idle with no assigned tasks.",
            None,
            None,
            "swift-fox",
        )
        .unwrap();

        let removed = mgr
            .prune_stale_idle_alerts("supervisor", |worker| worker == "swift-fox")
            .unwrap();
        assert_eq!(removed, 1, "the stale swift-fox alert must be retracted");

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert!(
            inbox.is_empty(),
            "retracted row must be removed from the inbox file, got {inbox:?}"
        );
    }

    /// Negative control: a tagged alert for a worker who is STILL idle
    /// (predicate returns false) must survive the sweep — this must not
    /// trade false positives for silence (AC#3).
    #[test]
    fn prune_stale_idle_alerts_preserves_row_for_still_idle_worker() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_prune_keep");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker swift-fox is idle with no assigned tasks.",
            None,
            None,
            "swift-fox",
        )
        .unwrap();

        let removed = mgr
            .prune_stale_idle_alerts("supervisor", |_worker| false)
            .unwrap();
        assert_eq!(removed, 0, "a genuinely still-idle worker's alert must survive");

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 1);
    }

    /// Untagged messages (no `retract_worker`) and messages tagged for a
    /// DIFFERENT worker must never be touched by the sweep — it only ever
    /// retracts the specific kind of row it was built for.
    #[test]
    fn prune_stale_idle_alerts_ignores_untagged_and_other_worker_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_prune_selective");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox("supervisor", "supervisor", "an unrelated peer message", None, None)
            .unwrap();
        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker other-worker is idle with no assigned tasks.",
            None,
            None,
            "other-worker",
        )
        .unwrap();
        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker swift-fox is idle with no assigned tasks.",
            None,
            None,
            "swift-fox",
        )
        .unwrap();

        // Only swift-fox is now assigned; other-worker is still idle.
        let removed = mgr
            .prune_stale_idle_alerts("supervisor", |worker| worker == "swift-fox")
            .unwrap();
        assert_eq!(removed, 1);

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 2, "unrelated + other-worker rows must survive: {inbox:?}");
        assert!(inbox.iter().any(|m| m.text.contains("unrelated peer message")));
        assert!(inbox.iter().any(|m| m.text.contains("other-worker")));
        assert!(!inbox.iter().any(|m| m.text.contains("swift-fox")));
    }

    /// A `read: true` row must never be retracted even if it matches a
    /// stale predicate — once (hypothetically) marked read, a human may
    /// already have seen it; retracting it after the fact would be a
    /// different, worse bug than the one this fixes.
    #[test]
    fn prune_stale_idle_alerts_never_touches_read_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_prune_read");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        let seeded = vec![InboxMessage {
            from: DIRECTOR_AGENT_NAME.to_string(),
            text: "Worker swift-fox is idle with no assigned tasks.".to_string(),
            summary: None,
            timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            color: "green".to_string(),
            read: true,
            retract_worker: Some("swift-fox".to_string()),
            retract_task: None,
            retract_epic: None,
        }];
        let inbox_path = mgr.inboxes_dir.join("supervisor.json");
        std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        let removed = mgr
            .prune_stale_idle_alerts("supervisor", |_worker| true)
            .unwrap();
        assert_eq!(removed, 0, "a read row must never be retracted");
    }

    // --- cas-e48f: write_to_inbox_for_merge_alert + prune_stale_merge_alerts

    /// A tagged merge-alert write carries `retract_task` in the persisted
    /// row, and deliberately does NOT set `retract_worker` — the two tags
    /// are mutually exclusive (see `InboxMessage::retract_task` doc).
    #[test]
    fn write_to_inbox_for_merge_alert_tags_the_row_with_task_id() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_tag");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_merge_alert(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "MERGE REQUIRED for cas-1234",
            None,
            None,
            "cas-1234",
        )
        .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].retract_task.as_deref(), Some("cas-1234"));
        assert_eq!(
            inbox[0].retract_worker, None,
            "a merge alert row must not also carry retract_worker"
        );
    }

    /// The core cas-e48f fix: a queued, unread MERGE REQUIRED alert whose
    /// task the caller's predicate now reports stale (merge landed, or task
    /// left AwaitingMerge) is retracted by `prune_stale_merge_alerts`.
    #[test]
    fn prune_stale_merge_alerts_retracts_row_for_stale_task() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_prune");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_merge_alert(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "MERGE REQUIRED for cas-1234",
            None,
            None,
            "cas-1234",
        )
        .unwrap();

        let removed = mgr
            .prune_stale_merge_alerts("supervisor", |task_id| task_id == "cas-1234")
            .unwrap();
        assert_eq!(removed, 1, "the stale merge alert must be retracted");

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert!(
            inbox.is_empty(),
            "retracted row must be removed from the inbox file, got {inbox:?}"
        );
    }

    /// Negative control: a merge alert whose task is STILL genuinely
    /// AwaitingMerge (predicate returns false) must survive the sweep.
    #[test]
    fn prune_stale_merge_alerts_preserves_row_for_still_outstanding_task() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_prune_keep");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_merge_alert(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "MERGE REQUIRED for cas-1234",
            None,
            None,
            "cas-1234",
        )
        .unwrap();

        let removed = mgr
            .prune_stale_merge_alerts("supervisor", |_task_id| false)
            .unwrap();
        assert_eq!(removed, 0, "a genuinely still-outstanding merge alert must survive");

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 1);
    }

    /// Untagged messages and `WorkerIdle`-tagged (`retract_worker`) messages
    /// must never be touched by `prune_stale_merge_alerts` — it only keys on
    /// `retract_task`, and a plain WorkerIdle row about the SAME worker name
    /// as a stale task id must not be collaterally removed.
    #[test]
    fn prune_stale_merge_alerts_ignores_untagged_and_worker_idle_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_prune_selective");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox("supervisor", "supervisor", "an unrelated peer message", None, None)
            .unwrap();
        mgr.write_to_inbox_for_worker_idle(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "Worker swift-fox is idle with no assigned tasks.",
            None,
            None,
            "swift-fox",
        )
        .unwrap();
        mgr.write_to_inbox_for_merge_alert(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "MERGE REQUIRED for cas-1234",
            None,
            None,
            "cas-1234",
        )
        .unwrap();

        // Predicate would ALSO match "swift-fox" if it were consulted for
        // the WorkerIdle row — proving the sweep only ever looks at
        // `retract_task`, never `retract_worker`.
        let removed = mgr
            .prune_stale_merge_alerts("supervisor", |task_id| {
                task_id == "cas-1234" || task_id == "swift-fox"
            })
            .unwrap();
        assert_eq!(removed, 1);

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 2, "unrelated + WorkerIdle rows must survive: {inbox:?}");
        assert!(inbox.iter().any(|m| m.text.contains("unrelated peer message")));
        assert!(inbox.iter().any(|m| m.text.contains("swift-fox")));
        assert!(!inbox.iter().any(|m| m.text.contains("cas-1234")));
    }

    /// A `read: true` merge-alert row must never be retracted — same
    /// AC#3 guarantee as the WorkerIdle sweep.
    #[test]
    fn prune_stale_merge_alerts_never_touches_read_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_prune_read");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        let seeded = vec![InboxMessage {
            from: DIRECTOR_AGENT_NAME.to_string(),
            text: "MERGE REQUIRED for cas-1234".to_string(),
            summary: None,
            timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            color: "green".to_string(),
            read: true,
            retract_worker: None,
            retract_task: Some("cas-1234".to_string()),
            retract_epic: None,
        }];
        let inbox_path = mgr.inboxes_dir.join("supervisor.json");
        std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        let removed = mgr
            .prune_stale_merge_alerts("supervisor", |_task_id| true)
            .unwrap();
        assert_eq!(removed, 0, "a read row must never be retracted");
    }

    #[test]
    fn cas06ca_epic_completion_row_carries_identity_and_retracts_only_on_positive_staleness() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_epic_completion_prune");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        mgr.write_to_inbox_for_epic_completion(
            "supervisor",
            DIRECTOR_AGENT_NAME,
            "All subtasks of cas-epic are now closed.",
            None,
            None,
            "cas-epic",
        )
        .unwrap();

        let inbox_path = mgr.inboxes_dir.join("supervisor.json");
        let inbox: Vec<InboxMessage> =
            serde_json::from_str(&std::fs::read_to_string(&inbox_path).unwrap()).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].retract_epic.as_deref(), Some("cas-epic"));
        assert_eq!(inbox[0].retract_worker, None);
        assert_eq!(inbox[0].retract_task, None);

        let removed = mgr
            .prune_stale_epic_completion_alerts("supervisor", |_epic_id| false)
            .unwrap();
        assert_eq!(
            removed, 0,
            "current or unverifiable epic state must preserve the delivered row"
        );

        let removed = mgr
            .prune_stale_epic_completion_alerts("supervisor", |epic_id| epic_id == "cas-epic")
            .unwrap();
        assert_eq!(removed, 1, "positive stale evidence must retract the unread row");

        let inbox: Vec<InboxMessage> =
            serde_json::from_str(&std::fs::read_to_string(&inbox_path).unwrap()).unwrap();
        assert!(inbox.is_empty());
    }

    /// Missing inbox file: `prune_stale_merge_alerts` returns `Ok(0)`.
    #[test]
    fn prune_stale_merge_alerts_missing_inbox_is_a_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_merge_prune_missing");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        let removed = mgr
            .prune_stale_merge_alerts("nobody-home", |_task_id| true)
            .unwrap();
        assert_eq!(removed, 0);
    }

    /// Missing inbox file: `prune_stale_idle_alerts` returns `Ok(0)`, not an
    /// error — "no inbox yet" is not a failure.
    #[test]
    fn prune_stale_idle_alerts_missing_inbox_is_a_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_prune_missing");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        let removed = mgr
            .prune_stale_idle_alerts("nobody-home", |_worker| true)
            .unwrap();
        assert_eq!(removed, 0);
    }

    /// cas-73c8: identical (from, text) still present in the inbox is
    /// suppressed regardless of age. A time-bounded window re-delivered
    /// handled messages after 10+ minutes with no redelivery marker.
    #[test]
    fn write_to_inbox_dedups_identical_messages_regardless_of_age() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_expire");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        // Seed inbox with a 15-minute-old identical message (formerly
        // beyond the 10-min window — must still suppress).
        let old_ts = (chrono::Utc::now() - chrono::Duration::minutes(15))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let seeded = vec![InboxMessage {
            from: DIRECTOR_AGENT_NAME.to_string(),
            text: "ping".to_string(),
            summary: Some("ping".to_string()),
            timestamp: old_ts,
            color: "green".to_string(),
            // Marked read so retention is not the reason it stays —
            // dedup alone must suppress the re-write.
            read: true,
            retract_worker: None,
            retract_task: None,
            retract_epic: None,
        }];
        let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
        std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap())
            .unwrap();

        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "ping", None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(&inbox_path).unwrap(),
        )
        .unwrap();
        assert_eq!(
            inbox.len(),
            1,
            "identical content still in inbox must be suppressed even when older than 10 minutes"
        );
    }

    /// Unread messages (`read: false`) survive the retention sweep even
    /// when older than `INBOX_RETENTION`. Guards the cas-7f57 adversarial
    /// P1 finding: a supervisor recovery prompt to a wedged worker must
    /// not silently evaporate after 2h.
    #[test]
    fn write_to_inbox_retention_preserves_unread_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t_unread");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        // Seed a 3h-old UNREAD message (beyond 2h retention). Also seed
        // a 3h-old READ message to prove the distinction.
        let stale_ts = (chrono::Utc::now() - chrono::Duration::hours(3))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let seeded = vec![
            InboxMessage {
                from: "supervisor".to_string(),
                text: "unblock yourself".to_string(),
                summary: Some("unblock yourself".to_string()),
                timestamp: stale_ts.clone(),
                color: "green".to_string(),
                read: false,
                retract_worker: None,
                retract_task: None,
                retract_epic: None,
            },
            InboxMessage {
                from: DIRECTOR_AGENT_NAME.to_string(),
                text: "already-acked nag".to_string(),
                summary: Some("already-acked nag".to_string()),
                timestamp: stale_ts,
                color: "green".to_string(),
                read: true,
                retract_worker: None,
                retract_task: None,
                retract_epic: None,
            },
        ];
        let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
        std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap())
            .unwrap();

        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "fresh", None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(&inbox_path).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 2, "inbox should retain unread + fresh, got {inbox:?}");
        assert!(
            inbox.iter().any(|m| m.text == "unblock yourself" && !m.read),
            "unread supervisor recovery message must survive retention"
        );
        assert!(
            !inbox.iter().any(|m| m.text == "already-acked nag"),
            "stale read message must still be pruned"
        );
        assert!(
            inbox.iter().any(|m| m.text == "fresh"),
            "fresh write should have landed"
        );
    }

    /// Retention sweep: messages older than `INBOX_RETENTION` are dropped
    /// on every write so the inbox file cannot grow unbounded across
    /// sessions. Simulated by seeding a message with an old timestamp and
    /// then writing a fresh one.
    #[test]
    fn write_to_inbox_prunes_messages_older_than_retention() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager_in(tmp.path(), "t3");
        std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

        // Seed an inbox file with a stale message (3h ago, beyond the 2h
        // retention window).
        let stale_ts = (chrono::Utc::now() - chrono::Duration::hours(3))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let seeded = vec![InboxMessage {
            from: DIRECTOR_AGENT_NAME.to_string(),
            text: "ancient history".to_string(),
            summary: Some("ancient history".to_string()),
            timestamp: stale_ts,
            color: "green".to_string(),
            // Must be marked read — unread messages are preserved
            // regardless of age by design.
            read: true,
            retract_worker: None,
            retract_task: None,
            retract_epic: None,
        }];
        let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
        std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // One fresh write — the stale message should be swept on the same
        // lock pass.
        mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "fresh", None, None)
            .unwrap();

        let inbox: Vec<InboxMessage> = serde_json::from_str(
            &std::fs::read_to_string(&inbox_path).unwrap(),
        )
        .unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].text, "fresh");
    }

    // ── Worker pre-commit hook tests (cas-bea2, LAYER 2) ─────────────────

    fn make_git_repo_for_hook_test() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "t@t.com"],
            vec!["config", "user.name", "T"],
        ] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        std::fs::write(p.join("f.txt"), "x").unwrap();
        for args in [vec!["add", "."], vec!["commit", "-m", "init"]] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        tmp
    }

    fn make_parked_delivery_push_fixture() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let repo_tmp = make_git_repo_for_hook_test();
        let repo = repo_tmp.path();
        let worker_tmp = tempfile::tempdir().expect("worker worktree parent");
        let worker = worker_tmp.path().join("worker");
        let remote_tmp = tempfile::tempdir().expect("remote tempdir");
        let remote = remote_tmp.path().join("origin.git");
        let cas_root = tempfile::tempdir().expect("isolated CAS root");
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            output
        };
        git(remote_tmp.path(), &["init", "--bare", "-q", remote.to_str().unwrap()]);
        git(repo, &["remote", "add", "origin", remote.to_str().unwrap()]);
        let initial_main = crate::bounded_process::Command::new("git")
            .args(["push", "-q", "-u", "origin", "main"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(initial_main.status.success(), "initial main push: {}", String::from_utf8_lossy(&initial_main.stderr));
        git(repo, &["worktree", "add", "-q", "-b", "factory/w", worker.to_str().unwrap(), "main"]);
        std::fs::write(worker.join("delivery.txt"), "parked delivery\n").unwrap();
        git(&worker, &["add", "delivery.txt"]);
        git(&worker, &["commit", "-q", "-m", "feat(cas-a0a0): parked delivery"]);
        let initial = crate::bounded_process::Command::new("git")
            .args(["push", "-q", "-u", "origin", "factory/w"])
            .env("CAS_AGENT_NAME", "w")
            .env("CAS_ROOT", cas_root.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&worker)
            .output()
            .unwrap();
        assert!(initial.status.success(), "initial push: {}", String::from_utf8_lossy(&initial.stderr));
        std::fs::write(repo.join("target.txt"), "target update\n").unwrap();
        git(repo, &["add", "target.txt"]);
        git(repo, &["commit", "-q", "-m", "feat(cas-b0b0): target update"]);
        git(repo, &["push", "-q", "origin", "main"]);
        git(&worker, &["fetch", "-q", "origin"]);
        TeamsManager::install_worker_pre_commit_hook(&worker).expect("install worker push hook");
        (repo_tmp, worker_tmp, remote_tmp, cas_root)
    }

    /// `WORKER_PRE_COMMIT_HOOK` must contain the guard marker so the idempotent
    /// install check recognises an already-installed hook.
    #[test]
    fn worker_pre_commit_hook_content_has_marker() {
        assert!(
            TeamsManager::WORKER_PRE_COMMIT_HOOK.contains("Cassy factory worker guard"),
            "hook content must contain the guard marker for idempotent install"
        );
    }

    /// `WORKER_PRE_COMMIT_HOOK` must start with `#!/bin/sh` (shell-form).
    /// Exec-form hooks (`#!/usr/bin/env cas`) trip /doctor on every CC version.
    #[test]
    fn worker_pre_commit_hook_is_shell_form() {
        assert!(
            TeamsManager::WORKER_PRE_COMMIT_HOOK.starts_with("#!/bin/sh"),
            "pre-commit hook must use shell-form (#!/bin/sh)"
        );
    }

    #[test]
    fn worker_pre_push_hook_records_refused_pushes_for_worker_activity() {
        assert!(
            TeamsManager::WORKER_PRE_PUSH_HOOK.contains("cas hook WorkerPushRejected"),
            "pre-push refusals must emit a worker-activity incident"
        );
    }

    /// After installation, the pre-commit hook file must exist and be executable.
    #[test]
    fn install_worker_pre_commit_hook_creates_executable_hook() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        TeamsManager::install_worker_pre_commit_hook(p)
            .expect("install should succeed");

        // git rev-parse --git-path hooks may return a relative path (.git/hooks)
        // for plain repos; resolve against p to get the absolute location.
        let output = crate::bounded_process::Command::new("git")
            .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
            .output()
            .unwrap();
        let hooks_raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let hooks_dir = {
            let rp = std::path::Path::new(&hooks_raw);
            if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
        };
        let hook_path = hooks_dir.join("pre-commit");

        assert!(hook_path.exists(), "pre-commit hook must be created at {hook_path:?}");
        let perms = std::fs::metadata(&hook_path).unwrap().permissions();
        assert!(
            perms.mode() & 0o111 != 0,
            "pre-commit hook must be executable"
        );
    }

    #[test]
    fn installed_hook_blocks_commit_on_non_factory_branch() {
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        TeamsManager::install_worker_pre_commit_hook(p)
            .expect("install should succeed");

        std::fs::write(p.join("new.txt"), "change").unwrap();
        TeamsManager::run_git_ok(p, &["add", "new.txt"]).unwrap();

        for checkout in [
            ["checkout", "--quiet", "main"],
            ["checkout", "--detach", "HEAD"],
        ] {
            TeamsManager::run_git_ok(p, &checkout).unwrap();
            let result = crate::bounded_process::Command::new("git")
                .args(["commit", "-m", "fixture commit"])
                .env("CAS_AGENT_ROLE", "worker")
                .env("CAS_AGENT_NAME", "test-worker")
                .current_dir(p)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{checkout:?}: {result:?}");
            assert!(crate::gates::codes_in(&stderr).contains(&"H-39"), "{stderr}");
        }
    }

    /// Running `git commit` on a factory branch must succeed (hook allows it).
    #[test]
    fn installed_hook_allows_commit_on_worker_branch() {
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        // Create and switch to factory/test-worker
        crate::bounded_process::Command::new("git")
            .args(["checkout", "-b", "factory/test-worker"])
            .current_dir(p)
            .output()
            .unwrap();

        TeamsManager::install_worker_pre_commit_hook(p)
            .expect("install should succeed");

        std::fs::write(p.join("wip.txt"), "work").unwrap();
        crate::bounded_process::Command::new("git")
            .args(["add", "."])
            .current_dir(p)
            .output()
            .unwrap();

        let result = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "wip on worker branch"])
            .env("CAS_AGENT_NAME", "test-worker")
            .current_dir(p)
            .output()
            .unwrap();

        assert!(
            result.status.success(),
            "git commit on factory/test-worker should be allowed; stderr: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    /// Running `git commit` on an epic branch must exit non-zero (regression guard:
    /// epic/* used to bypass the denylist; the allowlist must close that gap).
    #[test]
    fn installed_hook_blocks_commit_on_epic_branch() {
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        // Switch to an epic branch before installing hook
        crate::bounded_process::Command::new("git")
            .args(["checkout", "-b", "epic/cas-073f"])
            .current_dir(p)
            .output()
            .unwrap();

        TeamsManager::install_worker_pre_commit_hook(p)
            .expect("install should succeed");

        std::fs::write(p.join("epic.txt"), "leak").unwrap();
        crate::bounded_process::Command::new("git")
            .args(["add", "."])
            .current_dir(p)
            .output()
            .unwrap();

        let result = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "should be blocked on epic branch"])
            .current_dir(p)
            .output()
            .unwrap();

        assert!(
            !result.status.success(),
            "git commit on epic/cas-073f should be blocked; exit code: {:?}",
            result.status.code()
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
    }

    /// Installing the hook twice must be idempotent (second install is a no-op).
    #[test]
    fn install_worker_pre_commit_hook_is_idempotent() {
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        TeamsManager::install_worker_pre_commit_hook(p).expect("first install");
        TeamsManager::install_worker_pre_commit_hook(p).expect("second install must not fail");

        // Should still have exactly one copy of the guard marker
        let output = crate::bounded_process::Command::new("git")
            .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
            .output()
            .unwrap();
        let hooks_raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let hooks_dir = {
            let rp = std::path::Path::new(&hooks_raw);
            if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
        };
        let content = std::fs::read_to_string(hooks_dir.join("pre-commit")).unwrap();
        let count = content.matches("Cassy factory worker guard").count();
        assert_eq!(
            count, 1,
            "guard marker must appear exactly once after two installs; found {count} occurrences"
        );
    }

    /// When an existing pre-commit hook is present, our guard must be appended
    /// without clobbering the original.
    ///
    /// Note (cas-2491): the guard now lives in a worktree-private hooks dir
    /// scoped via `core.hooksPath`, not the original (pre-scoping) location —
    /// so this test pre-creates the "project's" hook at the location that was
    /// effective *before* install runs, then re-resolves `--git-path hooks`
    /// *after* install to find where the merged hook actually landed. The
    /// original file at its original path is left untouched (that's the
    /// point — it's a separate project hook, not overwritten in place).
    #[test]
    fn install_worker_pre_commit_hook_appends_to_existing_hook() {
        let tmp = make_git_repo_for_hook_test();
        let p = tmp.path();

        // Pre-install a custom hook at the location that's effective before
        // our install call scopes core.hooksPath elsewhere.
        let pre_output = crate::bounded_process::Command::new("git")
            .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
            .output()
            .unwrap();
        let pre_hooks_raw = String::from_utf8_lossy(&pre_output.stdout).trim().to_string();
        let pre_hooks_dir = {
            let rp = std::path::Path::new(&pre_hooks_raw);
            if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
        };
        std::fs::create_dir_all(&pre_hooks_dir).unwrap();
        let existing_content = "#!/bin/sh\n# My existing hook\nexit 0\n";
        let original_hook_path = pre_hooks_dir.join("pre-commit");
        std::fs::write(&original_hook_path, existing_content).unwrap();

        TeamsManager::install_worker_pre_commit_hook(p).expect("install with existing hook");

        // Re-resolve --git-path hooks now that core.hooksPath is scoped to
        // our private dir; that's where the merged (original + guard) hook
        // must have landed.
        let post_output = crate::bounded_process::Command::new("git")
            .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
            .output()
            .unwrap();
        let post_hooks_raw = String::from_utf8_lossy(&post_output.stdout).trim().to_string();
        let post_hooks_dir = {
            let rp = std::path::Path::new(&post_hooks_raw);
            if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
        };
        let effective_hook_path = post_hooks_dir.join("pre-commit");
        assert_ne!(
            effective_hook_path, original_hook_path,
            "the guard must scope to a NEW private hooks dir, not the original project one"
        );

        let final_content = std::fs::read_to_string(&effective_hook_path).unwrap();
        assert!(
            final_content.contains("My existing hook"),
            "existing hook content must be preserved in the merged hook"
        );
        assert!(
            final_content.contains("Cassy factory worker guard"),
            "guard marker must be appended"
        );
    }

    /// Regression test for cas-2491: "Factory pre-commit guard is left
    /// installed in the MAIN repo and blocks the owner's own commits".
    ///
    /// Before the fix, `install_worker_pre_commit_hook` wrote into whatever
    /// `git rev-parse --git-path hooks` reported — which, for a *linked*
    /// worktree, is the single hooks dir SHARED with the main checkout (and
    /// every other worktree). Installing the guard for an isolated worker's
    /// worktree therefore also installed it for `main`, and nothing ever
    /// uninstalls it (there is no factory-shutdown teardown path for this
    /// hook at all — confirmed by repo search), so it strands the owner's
    /// repo the moment factory exits, cleanly or via `kill -9`.
    ///
    /// This test exercises a REAL linked worktree (not just a plain repo
    /// standing in for one, as the other tests above do) to prove:
    ///   AC1: installing the guard in the worker's worktree does not block a
    ///        commit on `main` in the primary checkout — with no teardown
    ///        call of any kind, simulating both a clean factory exit and an
    ///        abrupt crash (both leave the guard installed; the fix means
    ///        that no longer matters because it's scoped, not torn down).
    ///   AC2: the guard still blocks a worker committing off its
    ///        `factory/<name>` branch inside that same worker worktree.
    #[test]
    fn install_worker_pre_commit_hook_does_not_leak_into_main_checkout() {
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();

        // Create a linked worktree on a factory branch, exactly as the
        // daemon does for isolated workers (see app/mod.rs spawn_prep).
        let wt_path = repo
            .parent()
            .unwrap()
            .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
        let add_out = crate::bounded_process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/test-worker",
                &wt_path.to_string_lossy(),
                "main",
            ])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            add_out.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&add_out.stderr)
        );

        TeamsManager::install_worker_pre_commit_hook(&wt_path)
            .expect("install into worker worktree should succeed");

        // AC1 — no teardown of any kind runs here (simulating both a clean
        // exit that skips cleanup and an abrupt `kill -9`). The owner's
        // commit on `main` in the PRIMARY checkout must still succeed.
        std::fs::write(repo.join("owner-change.txt"), "owner commit").unwrap();
        crate::bounded_process::Command::new("git")
            .args(["add", "."])
            .current_dir(repo)
            .output()
            .unwrap();
        let main_commit = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "owner commit on main"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            main_commit.status.success(),
            "commit on main in the primary checkout must succeed after installing the worker \
             guard in a linked worktree (no shutdown/uninstall ran); stderr: {}",
            String::from_utf8_lossy(&main_commit.stderr)
        );

        // AC2 — the guard must still block a worker committing off its
        // factory/<name> branch inside the worker worktree itself.
        crate::bounded_process::Command::new("git")
            .args(["checkout", "-b", "not-a-factory-branch"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        std::fs::write(wt_path.join("wip.txt"), "off-branch change").unwrap();
        crate::bounded_process::Command::new("git")
            .args(["add", "."])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        let wt_commit = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "should be blocked off factory branch"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(
            !wt_commit.status.success(),
            "commit off factory/<name> inside the worker worktree must still be blocked"
        );
        let stderr = String::from_utf8_lossy(&wt_commit.stderr);

        // Best-effort cleanup so temp dirs don't linger as registered worktrees.
        let _ = crate::bounded_process::Command::new("git")
            .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
            .current_dir(repo)
            .output();
    }

    /// cas-eac2 (operator D2): a worker push runs the repository's fast-rows
    /// gate with git's ref lines, and its refusal stops the push. A guard
    /// installed by a cas-38e7 build (no delegation) is refreshed in place.
    #[test]
    fn worker_push_runs_the_repository_fast_rows_gate_cas_eac2() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();
        let hook_cas_root = tempfile::tempdir().unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            crate::bounded_process::Command::new("git")
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .current_dir(dir)
                .output()
                .unwrap()
        };
        let gate = repo.join("scripts/fast-rows-pre-push.sh");
        std::fs::create_dir_all(gate.parent().unwrap()).unwrap();
        std::fs::write(&gate, "#!/bin/sh\ncat > \"$(git rev-parse --git-common-dir)/gate-stdin\"\n\
            echo 'FIX version-literals: fixture refusal' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(git(repo, &["add", "scripts"]).status.success());
        assert!(git(repo, &["commit", "-qm", "ship the push gate"]).status.success());
        let remote = repo.join("remote.git");
        assert!(git(repo, &["init", "-q", "--bare", &remote.to_string_lossy()]).status.success());
        git(repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
        let wt = repo.parent().unwrap().join(format!(
            "{}-fast-rows-wt",
            repo.file_name().unwrap().to_string_lossy()
        ));
        assert!(git(repo, &["worktree", "add", "-q", "-b", "factory/w", &wt.to_string_lossy(), "main"]).status.success());

        // A guard from a cas-38e7 build, without the delegation.
        TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
        let hooks = git(&wt, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"]);
        let pre_push = std::path::PathBuf::from(String::from_utf8_lossy(&hooks.stdout).trim()).join("pre-push");
        std::fs::write(&pre_push, "#!/bin/sh\n# Cassy factory worker push guard (old)\nexit 0\n").unwrap();
        TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
        assert_eq!(std::fs::read_to_string(&pre_push).unwrap(), TeamsManager::WORKER_PRE_PUSH_HOOK);

        let push = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/w"])
            .env("CAS_AGENT_NAME", "w")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt)
            .output()
            .unwrap();
        assert!(!push.status.success());
        assert!(String::from_utf8_lossy(&push.stderr).contains("FIX version-literals: fixture refusal"));
        let tip = String::from_utf8_lossy(&git(&wt, &["rev-parse", "HEAD"]).stdout).trim().to_string();
        let stdin = std::fs::read_to_string(repo.join(".git/gate-stdin")).unwrap();
        assert!(stdin.contains(&format!("refs/heads/factory/w {tip} refs/heads/factory/w ")), "{stdin}");
        assert!(git(&remote, &["rev-parse", "--verify", "-q", "refs/heads/factory/w"]).stdout.is_empty());
        let _ = git(repo, &["worktree", "remove", "--force", &wt.to_string_lossy()]);
    }

    /// cas-fee3 (gabber CI audit): a worker push runs the project's declared
    /// cheap local gate (`factory.worker_local_gate`), so lint and test
    /// failures stop at the worker instead of costing a CI run.
    #[test]
    fn worker_push_runs_the_projects_declared_local_gate_cas_fee3() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();
        let hook_cas_root = tempfile::tempdir().unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            crate::bounded_process::Command::new("git")
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .current_dir(dir)
                .output()
                .unwrap()
        };
        let remote = repo.join("remote.git");
        assert!(git(repo, &["init", "-q", "--bare", &remote.to_string_lossy()]).status.success());
        git(repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
        let wt = repo.parent().unwrap().join(format!(
            "{}-local-gate-wt",
            repo.file_name().unwrap().to_string_lossy()
        ));
        assert!(git(repo, &["worktree", "add", "-q", "-b", "factory/w", &wt.to_string_lossy(), "main"]).status.success());
        TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
        // The project declares `pnpm ci:local`; this stub stands in for it.
        let bin = hook_cas_root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cas = bin.join("cas");
        std::fs::write(
            &cas,
            "#!/bin/sh\n[ \"$*\" = 'config get factory.worker_local_gate' ] && echo \"$LOCAL_GATE_CMD\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());

        let push = |gate: &str| {
            crate::bounded_process::Command::new("git")
                .args(["push", "origin", "factory/w"])
                .env("PATH", &path)
                .env("LOCAL_GATE_CMD", gate)
                .env("CAS_LOCAL_GATE_TIMEOUT_SECS", "1")
                .env("CAS_AGENT_NAME", "w")
                .env("CAS_ROOT", hook_cas_root.path())
                .env_remove("CAS_SESSION_ID")
                .env_remove("CAS_FACTORY_SESSION")
                .current_dir(&wt)
                .output()
                .unwrap()
        };
        let failed = push("echo LOCAL-GATE-RAN >&2; exit 1");
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(!failed.status.success(), "a failing local gate stops the push: {stderr}");
        assert!(stderr.contains("LOCAL-GATE-RAN"), "{stderr}");
        // verifier ver-6b51133654a4 (c): a hung gate is cut off, not waited on.
        let hung = push("sleep 30");
        let stderr = String::from_utf8_lossy(&hung.stderr);
        assert!(!hung.status.success(), "a hung local gate stops the push: {stderr}");

        assert!(git(&remote, &["rev-parse", "--verify", "-q", "refs/heads/factory/w"]).stdout.is_empty());
        let _ = git(repo, &["worktree", "remove", "--force", &wt.to_string_lossy()]);
    }

    /// GH #339: even an explicit refspec must not let a foreign checkout HEAD
    /// advance this worker's remote branch. The pre-push hook is the
    /// after-compound-command hard floor beneath the PreToolUse refusal.
    #[test]
    fn worker_pre_push_hook_refuses_foreign_head_graft_cas_0efb() {
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();
        // cas-1829: the pre-push hook runs `cas hook WorkerPushRejected`, which
        // records into $CAS_ROOT under $CAS_SESSION_ID. Inherited from a factory
        // shell, each run wrote fake 'credit-repairs' push blocks into the live
        // project, attributed to the supervisor. Pushes use a throwaway root.
        let hook_cas_root = tempfile::tempdir().unwrap();
        let remote = repo.join("remote.git");
        let init_remote = crate::bounded_process::Command::new("git")
            .args(["init", "--bare", &remote.to_string_lossy()])
            .output()
            .unwrap();
        assert!(init_remote.status.success());
        crate::bounded_process::Command::new("git")
            .args(["remote", "add", "origin", &remote.to_string_lossy()])
            .current_dir(repo)
            .output()
            .unwrap();

        let wt_path = repo.parent().unwrap().join(format!(
            "{}-push-wt",
            repo.file_name().unwrap().to_string_lossy()
        ));
        let add_out = crate::bounded_process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/credit-repairs",
                &wt_path.to_string_lossy(),
                "main",
            ])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(add_out.status.success());
        TeamsManager::install_worker_pre_commit_hook(&wt_path).unwrap();

        // Establish the legitimate remote worker branch first.
        let initial_push = crate::bounded_process::Command::new("git")
            .args(["push", "-u", "origin", "factory/credit-repairs"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(
            initial_push.status.success(),
            "{}",
            String::from_utf8_lossy(&initial_push.stderr)
        );

        // Release tags remain a supervisor/operator duty even when the
        // worker owns the source branch and created an annotated tag locally.
        let tag = crate::bounded_process::Command::new("git")
            .args(["tag", "-a", "v9.99.9", "-m", "release v9.99.9"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(tag.status.success());
        let tag_push = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "v9.99.9"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(!tag_push.status.success());
        let stderr = String::from_utf8_lossy(&tag_push.stderr);
        assert!(stderr.contains("refs/tags/v9.99.9"), "{stderr}");
        let remote_tag = crate::bounded_process::Command::new("git")
            .args(["ls-remote", "--tags", "--refs", "origin", "refs/tags/v9.99.9"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(remote_tag.status.success());
        assert!(remote_tag.stdout.is_empty());

        // A worker may push only its exact factory destination. Both the
        // ordinary HEAD:staging spelling and an explicit foreign source ref
        // must be refused even while HEAD remains correctly bound.
        let wrong_destination = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "HEAD:refs/heads/staging"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(!wrong_destination.status.success());
        let stderr = String::from_utf8_lossy(&wrong_destination.stderr);

        assert!(stderr.contains("refs/heads/staging"), "{stderr}");

        crate::bounded_process::Command::new("git")
            .args(["branch", "factory/support-triage"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        let foreign_source = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/support-triage:refs/heads/staging"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(!foreign_source.status.success());
        let stderr = String::from_utf8_lossy(&foreign_source.stderr);

        // Finally, switch HEAD away from the worker's own branch and ensure
        // even an otherwise valid destination is refused.
        crate::bounded_process::Command::new("git")
            .args(["switch", "factory/support-triage"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        let wrong_head = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "HEAD:refs/heads/factory/credit-repairs"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(!wrong_head.status.success());
        let stderr = String::from_utf8_lossy(&wrong_head.stderr);

        std::fs::write(wt_path.join("foreign.txt"), "foreign worker commit\n").unwrap();
        crate::bounded_process::Command::new("git")
            .args(["add", "foreign.txt"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        let foreign_commit = crate::bounded_process::Command::new("git")
            .args(["commit", "--no-verify", "-m", "foreign task commit"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(foreign_commit.status.success());

        let rejected = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "HEAD:refs/heads/factory/credit-repairs"])
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(
            !rejected.status.success(),
            "foreign HEAD push must be refused"
        );
        let stderr = String::from_utf8_lossy(&rejected.stderr);

        assert!(stderr.contains("support-triage"), "{stderr}");
        assert!(stderr.contains("credit-repairs"), "{stderr}");

        let remote_tip = crate::bounded_process::Command::new("git")
            .args(["rev-parse", "refs/heads/factory/credit-repairs"])
            .current_dir(&remote)
            .output()
            .unwrap();
        let local_parent = crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD^"])
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&remote_tip.stdout).trim(),
            String::from_utf8_lossy(&local_parent.stdout).trim(),
            "rejected push must leave the remote worker branch unchanged"
        );

        let _ = crate::bounded_process::Command::new("git")
            .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
            .current_dir(repo)
            .output();
    }

    #[test]
    fn worker_pre_push_hook_routes_registered_supervisor_to_worker_publication() {
        use cas_store::{EventStore, SqliteEventStore};
        use cas_types::{Agent, AgentRole, EventType};
        use clap::Parser;

        if std::env::var_os("CAS_TEST_PUSH_REFUSAL_HOOK_CHILD").is_some() {
            let cli = crate::cli::Cli::try_parse_from(["cas", "hook", "WorkerPushRejected"]).unwrap();
            let Some(crate::cli::Commands::Hook(args)) = &cli.command else {
                unreachable!();
            };
            crate::cli::hook::execute(args, &cli).unwrap();
            std::process::exit(0);
        }
        let _home = crate::test_support::TestEnvGuard::temp_home();
        let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
        let repo = worker_tmp.path().join("worker");
        let remote = remote_tmp.path().join("origin.git");
        let agents = crate::store::open_agent_store(cas_root.path()).unwrap();
        let events = SqliteEventStore::open(cas_root.path()).unwrap();
        let register = |name: &str, role| {
            let mut agent = Agent::new(format!("{name}-session"), name.into());
            agent.role = role;
            agents.register(&agent).unwrap();
            agent
        };
        let supervisor = register("proof-supervisor", AgentRole::Supervisor);
        let foreign_worker = register("foreign-worker", AgentRole::Worker);
        let owner = register("w", AgentRole::Worker);
        let bin = worker_tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
        crate::test_paths::warm_stub(&bin.join("cas"), &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerPushRejected\" ]; then\nCAS_TEST_PUSH_REFUSAL_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::tests::worker_pre_push_hook_routes_registered_supervisor_to_worker_publication --nocapture\nfi\nexit 0\n"
        ));
        let path = std::env::join_paths(
            std::iter::once(bin)
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let mut command = crate::bounded_process::Command::new("git");
            command
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null");
            command
        };
        let branch = "factory/w-cas-a0a0";
        assert!(git(&repo, &["branch", "-m", branch]).status().unwrap().success());
        assert!(git(&repo, &["status", "--porcelain"]).output().unwrap().stdout.is_empty());
        let push = |agent: &Agent, role_hint| {
            git(&repo, &["push", "origin", branch])
                .env("CAS_AGENT_NAME", &agent.name)
                .env("CAS_SESSION_ID", &agent.id)
                .env("CAS_AGENT_ROLE", role_hint)
                .env_remove("CAS_FACTORY_SESSION")
                .env("CAS_ROOT", cas_root.path())
                .env("PATH", &path)
                .output()
                .unwrap()
        };
        let remote_tip = || {
            git(&remote, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
                .output()
                .unwrap()
        };
        for caller in [&supervisor, &foreign_worker] {
            let refusal = push(caller, "supervisor");
            assert!(!refusal.status.success(), "{}", caller.name);
            assert!(String::from_utf8_lossy(&refusal.stderr).contains("[H-40]"));
            assert!(!remote_tip().status.success());
        }
        let blocked = events.list_by_type(EventType::WorkerPushBlocked, 10).unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].session_id.as_deref(), Some(foreign_worker.id.as_str()));

        let published = push(&owner, "worker");
        assert!(published.status.success(), "{}", String::from_utf8_lossy(&published.stderr));
        let local_tip = git(&repo, &["rev-parse", "HEAD"]).output().unwrap();
        assert_eq!(remote_tip().stdout, local_tip.stdout);
    }

    /// cas-ddde / GH #1894: ef33's checkpoint existed on origin before the
    /// supervisor requested a rebase. Exercise Git, the installed hook and
    /// the compiled CLI handler; a pushed commit-time anchor alone is not a park.
    #[test]
    fn worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde() {
        use clap::Parser;
        if std::env::var_os("CAS_TEST_CHECKPOINT_HOOK_CHILD").is_some() {
            let cli = crate::cli::Cli::try_parse_from(["cas", "hook", "WorkerCheckpointPush"]).unwrap();
            let Some(crate::cli::Commands::Hook(args)) = &cli.command else { unreachable!() };
            let result = crate::cli::hook::execute(args, &cli);
            if let Err(error) = &result { eprintln!("{error:#}"); }
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        }
        let _home = crate::test_support::TestEnvGuard::temp_home();
        for (case, status, reviewed, foreign_owner, bound, stale_lease, allow) in [
            ("ef33 checkpoint", cas_types::TaskStatus::InProgress, 0, false, true, false, true),
            ("parked", cas_types::TaskStatus::AwaitingMerge, 0, false, true, false, false),
            ("reviewed in progress", cas_types::TaskStatus::InProgress, 1, false, true, false, false),
            ("submitted receipt", cas_types::TaskStatus::InProgress, 2, false, true, false, false),
            ("bound QA review", cas_types::TaskStatus::InProgress, 3, false, true, false, false),
            ("unrelated start", cas_types::TaskStatus::InProgress, 4, false, true, false, false),
            ("foreign task owner", cas_types::TaskStatus::InProgress, 0, true, true, false, false),
            ("missing start binding", cas_types::TaskStatus::InProgress, 0, false, false, false, false),
            ("stale lease", cas_types::TaskStatus::InProgress, 0, false, true, true, false),
            // cas-c730 / GH #1912: a parked delivery returned on a merge conflict, then restarted.
            ("conflict-returned delivery", cas_types::TaskStatus::AwaitingMerge, 5, false, true, false, false),
        ] {
            let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
            let repo = worker_tmp.path().join("worker");
            let remote = remote_tmp.path().join("origin.git");
            let git = |dir: &std::path::Path, args: &[&str]| {
                let output = crate::bounded_process::Command::new("git").args(args)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
                    .current_dir(dir).output().unwrap();
                assert!(output.status.success(), "{case}: git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
                String::from_utf8(output.stdout).unwrap().trim().to_string()
            };
            let branch = if case == "parked" { "factory/w-cas-ef33-diag" } else { "factory/w-cas-ef33" };
            git(&repo, &["branch", "-m", branch]);
            let checkpoint = git(&repo, &["rev-parse", "HEAD"]);
            let base = git(&repo, &["rev-parse", "HEAD^"]);
            let store = crate::store::open_task_store(cas_root.path()).unwrap();
            let mut task = cas_types::Task::new("cas-ef33".into(), "Checkpoint repair".into());
            task.status = status;
            task.assignee = Some(if foreign_owner { "other" } else { "w" }.into());
            task.deliverables.parked_branch = Some(branch.into());
            task.deliverables.factory_branch_anchor = Some(checkpoint.clone());
            if bound {
                task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                    assignee: task.assignee.clone().unwrap(), branch: branch.into(), base_sha: if reviewed == 4 { git(&repo, &["rev-parse", "origin/main"]) } else { base.clone() },
                    work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
                });
            }
            if reviewed == 1 { task.deliverables.review_envelope = Some("reviewed".into()); }
            store.add(&task).unwrap();
            if reviewed == 2 || reviewed == 5 {
                let receipt = cas_store::build_worker_completion_receipt(&cas_types::WorkerCompletionReceiptInput {
                    task_id: task.id.clone(), worker_agent_id: "w".into(), repo_selector: "project:fixture".into(),
                    source_branch: branch.into(), commit_sha: checkpoint.clone(), merge_base_sha: base.clone(),
                    target_branch: "main".into(), target_sha: git(&repo, &["rev-parse", "origin/main"]),
                    proof_reference: "fixture".into(), scope_summary: "ef33 checkpoint".into(), artifact_path: None,
                }, "w", chrono::Utc::now());
                let state = if reviewed == 5 { cas_types::WorkerDeliveryState::AwaitingMerge } else { cas_types::WorkerDeliveryState::AwaitingVerification };
                cas_store::create_worker_delivery(cas_root.path(), &receipt, state, "w").unwrap();
            }
            if reviewed == 5 {
                cas_store::request_changes_for_parked_delivery(cas_root.path(), &task.id, "sup", "merge_conflicted").unwrap();
                let mut returned = store.get(&task.id).unwrap();
                assert_eq!(returned.status, cas_types::TaskStatus::Open);
                returned.status = cas_types::TaskStatus::InProgress;
                store.update(&returned).unwrap();
            }
            if reviewed == 3 {
                cas_store::open_qa_pass(cas_root.path(), &cas_store::NewQaPass {
                    task_id: &task.id, implementer_agent_id: "w", branch, bound_head: &checkpoint,
                    deadline_at: chrono::Utc::now() + chrono::Duration::hours(1), max_rounds: 3,
                }, chrono::Utc::now()).unwrap();
            }
            // Publish a per-task checkpoint, then bring in tonight's main sync.
            let bin = worker_tmp.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
            crate::test_paths::warm_stub(&bin.join("cas"), &format!(
                "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerCheckpointPush\" ]; then\nCAS_TEST_CHECKPOINT_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::tests::worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde --nocapture\nfi\nexit 0\n"
            ));
            let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
            let push = |args: &[&str]| crate::bounded_process::Command::new("git").args(args)
                .env("CAS_AGENT_NAME", "w").env("CAS_ROOT", cas_root.path()).env("PATH", &path)
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
                .current_dir(&repo).output().unwrap();
            assert!(push(&["push", "-q", "origin", branch]).status.success());
            // Only an unbound diagnostic branch may be deleted. Task-bound
            // checkpoints and parked/reviewed delivery refs keep their anchor.
            assert!(!push(&["push", "origin", "--delete", branch]).status.success());
            if case == "ef33 checkpoint" {
                let diagnostic = "factory/w-cas-ef33-diag";
                git(&repo, &["switch", "-c", diagnostic]);
                assert!(push(&["push", "origin", diagnostic]).status.success());
                let deleted = push(&["push", "origin", "--delete", diagnostic]);
                assert!(deleted.status.success(), "{}", String::from_utf8_lossy(&deleted.stderr));
                git(&repo, &["switch", branch]);
            }
            git(&repo, &["rebase", "-q", "origin/main"]);
            let rewritten = git(&repo, &["rev-parse", "HEAD"]);
            assert_ne!(checkpoint, rewritten);
            let lease = format!("--force-with-lease=refs/heads/{branch}:{}", if stale_lease { &base } else { &checkpoint });
            let result = push(&["push", &lease, "origin", branch]);
            assert_eq!(result.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&result.stderr));
            assert_eq!(git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]), if allow { rewritten } else { checkpoint });
        }
    }

    /// cas-c08d: the last release worker was refused committing on and
    /// pushing its release/v<version> branch. Through Git, the installed H-39/H-40 hooks and
    /// the compiled CLI handler: only the worker assigned the release cut may
    /// use the one release branch release.sh recorded.
    #[test]
    fn worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d() {
        use clap::Parser;
        if std::env::var_os("CAS_TEST_RELEASE_CUT_HOOK_CHILD").is_some() {
            let cli = crate::cli::Cli::try_parse_from(["cas", "hook", "WorkerReleaseCut"]).unwrap();
            let Some(crate::cli::Commands::Hook(args)) = &cli.command else { unreachable!() };
            let result = crate::cli::hook::execute(args, &cli);
            if let Err(error) = &result { eprintln!("{error:#}"); }
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        }
        let _home = crate::test_support::TestEnvGuard::temp_home();
        let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
        let repo = worker_tmp.path().join("worker");
        let remote = remote_tmp.path().join("origin.git");
        let store = crate::store::open_task_store(cas_root.path()).unwrap();
        for (id, assignee, labels) in [("cas-c0de", "w", vec!["release-cut".to_string()]), ("cas-c0df", "x", vec![])] {
            let mut task = cas_types::Task::new(id.into(), "fixture".into());
            task.status = cas_types::TaskStatus::InProgress;
            task.assignee = Some(assignee.into());
            task.labels = labels;
            store.add(&task).unwrap();
        }
        let bin = worker_tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
        crate::test_paths::warm_stub(&bin.join("cas"), &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerReleaseCut\" ]; then\nCAS_TEST_RELEASE_CUT_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::tests::worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d --nocapture\nfi\nexit 0\n"
        ));
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        let git = |worker: &str, args: &[&str]| crate::bounded_process::Command::new("git").args(args)
            .env("CAS_AGENT_NAME", worker).env("CAS_ROOT", cas_root.path()).env("PATH", &path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
            .current_dir(&repo).output().unwrap();
        let record = git("w", &["rev-parse", "--path-format=absolute", "--git-path", "cas/release-branch"]);
        let record = std::path::PathBuf::from(String::from_utf8(record.stdout).unwrap().trim());
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let release_branch = "release/v9.99.0";
        std::fs::write(&record, format!("{release_branch}\n")).unwrap();
        let hooks_dir =
            TeamsManager::run_git_path(&repo, &["rev-parse", "--git-path", "hooks"]).unwrap();
        let hook_path = hooks_dir.join("pre-commit");
        let stale_guard = format!(
            "#!/bin/sh\n# {}\n[ \"$(git symbolic-ref --short HEAD)\" = \"factory/$CAS_AGENT_NAME\" ]\n",
            TeamsManager::GUARD_MARKER
        );
        std::fs::write(&hook_path, &stale_guard).unwrap();
        TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
        assert!(
            git("w", &["switch", "-q", "-C", release_branch, "origin/main"])
                .status
                .success()
        );
        let commit = git("w", &["commit", "-q", "--allow-empty", "-m", "standalone guard"]);
        assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));

        TeamsManager::write_guard_alongside(
            &hooks_dir,
            &hook_path,
            "#!/bin/sh\ntouch project-hook-ran\n",
        )
        .unwrap();
        std::fs::write(hooks_dir.join("pre-commit-cas-guard"), stale_guard).unwrap();
        TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
        for (case, worker, branch, allow) in [
            ("another worker", "x", release_branch, false),
            ("unrecorded release branch", "w", "release/v9.99.1", false),
            ("release-cut worker", "w", release_branch, true),
        ] {
            assert!(git(worker, &["switch", "-q", "-C", branch, "origin/main"]).status.success(), "{case}");
            std::fs::write(repo.join("release.txt"), case).unwrap();
            assert!(git(worker, &["add", "release.txt"]).status.success(), "{case}");
            let commit = git(worker, &["commit", "-q", "-m", case]);
            assert_eq!(commit.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&commit.stderr));
            let push = git(worker, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
            assert_eq!(push.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&push.stderr));
            let published = crate::bounded_process::Command::new("git").args(["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
                .current_dir(&remote).output().unwrap();
            assert_eq!(published.status.success(), allow, "{case}");
        }
        assert!(repo.join("project-hook-ran").is_file());
        // The admitted release branch still cannot graft HEAD onto main.
        assert!(!git("w", &["push", "-q", "origin", "HEAD:refs/heads/main"]).status.success());
    }

    #[test]
    fn worker_pre_push_hook_allows_a_merge_in_that_preserves_the_parked_anchor() {
        let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
        let repo = worker_tmp.path().join("worker");
        let remote = remote_tmp.path().join("origin.git");
        let merge = crate::bounded_process::Command::new("git")
            .args(["merge", "--no-ff", "-q", "origin/main", "-m", "merge target into delivery"])
            .env("CAS_AGENT_NAME", "w")
            .env("CAS_ROOT", cas_root.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(merge.status.success(), "merge target: {}", String::from_utf8_lossy(&merge.stderr));
        let push = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/w"])
            .env("CAS_AGENT_NAME", "w")
            .env("CAS_ROOT", cas_root.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(push.status.success(), "merge-in push: {}", String::from_utf8_lossy(&push.stderr));
        let local_tip = String::from_utf8_lossy(
            &crate::bounded_process::Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&repo).output().unwrap().stdout,
        ).trim().to_string();
        let remote_tip = String::from_utf8_lossy(
            &crate::bounded_process::Command::new("git").args(["rev-parse", "refs/heads/factory/w"]).current_dir(&remote).output().unwrap().stdout,
        ).trim().to_string();
        assert_eq!(remote_tip, local_tip, "the preserved delivery merge should publish normally");
    }

    /// cas-73b8: while `factory/<name>` is frozen for a parked delivery, the
    /// worker commits and pushes its next task on `factory/<name>-<task-id>`.
    /// The hooks allow exactly that branch, pushed to its own name, and still
    /// refuse advancing the frozen branch, another worker's task branch, or a
    /// suffix that is not a task id.
    #[test]
    fn worker_hooks_allow_the_own_per_task_branch_cas_73b8() {
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();
        // cas-1829: the pre-push hook runs `cas hook WorkerPushRejected`, which
        // records into $CAS_ROOT under $CAS_SESSION_ID. Inherited from a factory
        // shell, each run wrote fake 'credit-repairs' push blocks into the live
        // project, attributed to the supervisor. Pushes use a throwaway root.
        let hook_cas_root = tempfile::tempdir().unwrap();
        let remote = repo.join("remote.git");
        assert!(
            crate::bounded_process::Command::new("git")
                .args(["init", "--bare", &remote.to_string_lossy()])
                .output()
                .unwrap()
                .status
                .success()
        );
        crate::bounded_process::Command::new("git")
            .args(["remote", "add", "origin", &remote.to_string_lossy()])
            .current_dir(repo)
            .output()
            .unwrap();
        let wt_path = repo.parent().unwrap().join(format!(
            "{}-task-wt",
            repo.file_name().unwrap().to_string_lossy()
        ));
        assert!(
            crate::bounded_process::Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    "factory/credit-repairs",
                    &wt_path.to_string_lossy(),
                    "main",
                ])
                .current_dir(repo)
                .output()
                .unwrap()
                .status
                .success()
        );
        TeamsManager::install_worker_pre_commit_hook(&wt_path).unwrap();
        let git = |args: &[&str]| {
            crate::bounded_process::Command::new("git")
                .args(args)
                .env("CAS_AGENT_NAME", "credit-repairs")
                .env("CAS_ROOT", hook_cas_root.path())
                .env_remove("CAS_SESSION_ID")
                .env_remove("CAS_FACTORY_SESSION")
                .current_dir(&wt_path)
                .output()
                .unwrap()
        };
        // The frozen delivery branch is on origin.
        let frozen = git(&["push", "-u", "origin", "factory/credit-repairs"]);
        assert!(frozen.status.success(), "{}", String::from_utf8_lossy(&frozen.stderr));

        // GH #1353: publishing the parked tip under its own stable name
        // while the original lane stays checked out must succeed.
        let archive = "factory/credit-repairs-cas-parked";
        assert!(git(&["branch", archive]).status.success());
        let archived = git(&["push", "origin", archive]);
        assert!(archived.status.success(), "{}", String::from_utf8_lossy(&archived.stderr));
        // A different task name cannot receive HEAD through a refspec.
        for destination in ["factory/credit-repairs-cas-other", "factory/support-triage-cas-parked"] {
            let refused = git(&["push", "origin", &format!("HEAD:refs/heads/{destination}")]);
            assert!(!refused.status.success(), "{destination}");
        }

        // Next task on the per-task branch: commit and push both succeed.
        assert!(git(&["switch", "-c", "factory/credit-repairs-cas-1185"]).status.success());
        std::fs::write(wt_path.join("next.txt"), "next task\n").unwrap();
        assert!(git(&["add", "next.txt"]).status.success());
        let commit = git(&["commit", "-m", "next task"]);
        assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));
        let push = git(&["push", "-u", "origin", "factory/credit-repairs-cas-1185"]);
        assert!(push.status.success(), "{}", String::from_utf8_lossy(&push.stderr));

        // It must not advance the frozen branch.
        let onto_frozen = git(&["push", "origin", "HEAD:refs/heads/factory/credit-repairs"]);
        assert!(!onto_frozen.status.success(), "the frozen branch must not move");
        let stderr = String::from_utf8_lossy(&onto_frozen.stderr);

        // Another worker's task branch, and a suffix that is not a task id,
        // stay refused at commit time.
        for foreign in ["factory/support-triage-cas-1185", "factory/credit-repairs-scratch"] {
            assert!(git(&["switch", "-c", foreign]).status.success(), "{foreign}");
            std::fs::write(wt_path.join("foreign.txt"), foreign).unwrap();
            assert!(git(&["add", "foreign.txt"]).status.success());
            let refused = git(&["commit", "-m", "foreign"]);
            assert!(!refused.status.success(), "{foreign} must be refused");
            let stderr = String::from_utf8_lossy(&refused.stderr);
        }

        let _ = crate::bounded_process::Command::new("git")
            .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
            .current_dir(repo)
            .output();
    }

    /// Migration regression test for cas-2491 fix round 2: a repo that ran an
    /// OLD (pre-fix) `cas factory` build has a guard-only, unconditional
    /// `pre-commit` sitting in the shared/common hooks dir — exactly the
    /// artifact found on the reporting machine (dated well before this fix).
    /// Scoping alone (fix round 1) only stops *future* leaks; it does nothing
    /// for that already-installed file, so `main` stays blocked forever
    /// unless something removes it. This seeds that exact legacy artifact,
    /// then asserts that installing the guard into a (separate) worker
    /// worktree also cleans up the shared leftover, and a commit on `main`
    /// in the primary checkout succeeds.
    #[test]
    fn install_worker_pre_commit_hook_cleans_up_legacy_guard_only_hook_in_shared_dir() {
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();

        // Seed the exact artifact the pre-fix installer left behind: an
        // unconditional guard written straight into the shared hooks dir,
        // with no chaining (no pre-existing project hook at the time).
        let shared_hooks_dir = repo.join(".git").join("hooks");
        std::fs::create_dir_all(&shared_hooks_dir).unwrap();
        let legacy_hook_path = shared_hooks_dir.join("pre-commit");
        std::fs::write(&legacy_hook_path, TeamsManager::WORKER_PRE_COMMIT_HOOK).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&legacy_hook_path, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        // Sanity check: before cleanup, main is indeed blocked by the legacy
        // artifact (guards against a fixture bug making this test vacuous).
        std::fs::write(repo.join("pre-fix-change.txt"), "x").unwrap();
        crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
        let blocked = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "should still be blocked before cleanup runs"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            !blocked.status.success(),
            "fixture bug: legacy guard should block main before install/cleanup runs"
        );

        // Install into a SEPARATE worker worktree — the cleanup must reach
        // into the shared dir regardless of which worktree triggered it.
        let wt_path = repo
            .parent()
            .unwrap()
            .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
        let add_out = crate::bounded_process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/legacy-cleanup-worker",
                &wt_path.to_string_lossy(),
                "main",
            ])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(add_out.status.success(), "git worktree add failed: {}", String::from_utf8_lossy(&add_out.stderr));

        TeamsManager::install_worker_pre_commit_hook(&wt_path)
            .expect("install should succeed and clean up the legacy shared guard");

        assert!(
            !legacy_hook_path.exists(),
            "legacy guard-only hook must be removed from the shared hooks dir"
        );

        // The owner's commit on main in the primary checkout must now succeed.
        std::fs::write(repo.join("post-fix-change.txt"), "y").unwrap();
        crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
        let main_commit = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "owner commit after legacy guard cleanup"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            main_commit.status.success(),
            "commit on main must succeed once the legacy shared guard is cleaned up; stderr: {}",
            String::from_utf8_lossy(&main_commit.stderr)
        );

        let _ = crate::bounded_process::Command::new("git")
            .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
            .current_dir(repo)
            .output();
    }

    /// Same migration as above, but the legacy guard was chained onto a
    /// pre-existing project hook (the `write_guard_alongside` shape): the
    /// shared `pre-commit` has the project's own content followed by the Cassy
    /// sourcing block, plus a sibling `pre-commit-cas-guard` file. Cleanup
    /// must strip only the Cassy-appended portion and remove the sibling,
    /// leaving the project's own hook content intact.
    #[test]
    fn install_worker_pre_commit_hook_cleans_up_legacy_guard_chained_onto_project_hook() {
        let tmp = make_git_repo_for_hook_test();
        let repo = tmp.path();

        let shared_hooks_dir = repo.join(".git").join("hooks");
        std::fs::create_dir_all(&shared_hooks_dir).unwrap();

        let project_hook_content = "#!/bin/sh\n# My existing project hook\necho project-hook-ran\n";
        let sibling_guard_path = shared_hooks_dir.join("pre-commit-cas-guard");
        std::fs::write(&sibling_guard_path, TeamsManager::WORKER_PRE_COMMIT_HOOK).unwrap();

        let chained_content = format!(
            "{project_hook_content}{}_cas_guard=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-commit-cas-guard\"\n\
             [ -f \"$_cas_guard\" ] && . \"$_cas_guard\"\n",
            TeamsManager::GUARD_SOURCING_HEADER,
        );
        let legacy_hook_path = shared_hooks_dir.join("pre-commit");
        std::fs::write(&legacy_hook_path, &chained_content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&legacy_hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&sibling_guard_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let wt_path = repo
            .parent()
            .unwrap()
            .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
        let add_out = crate::bounded_process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/legacy-cleanup-chained-worker",
                &wt_path.to_string_lossy(),
                "main",
            ])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(add_out.status.success(), "git worktree add failed: {}", String::from_utf8_lossy(&add_out.stderr));

        TeamsManager::install_worker_pre_commit_hook(&wt_path)
            .expect("install should succeed and clean up the chained legacy guard");

        assert!(
            !sibling_guard_path.exists(),
            "sibling pre-commit-cas-guard file must be removed"
        );
        let remaining = std::fs::read_to_string(&legacy_hook_path).unwrap();
        assert!(
            remaining.contains("My existing project hook"),
            "project hook content must survive cleanup: {remaining:?}"
        );
        assert!(
            !remaining.contains("Cassy factory worker guard"),
            "Cassy guard block must be fully stripped: {remaining:?}"
        );

        // The owner's commit on main must succeed (the remaining project
        // hook here is a no-op `echo`, so nothing else blocks it).
        std::fs::write(repo.join("post-fix-change.txt"), "z").unwrap();
        crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
        let main_commit = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "owner commit after chained legacy guard cleanup"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            main_commit.status.success(),
            "commit on main must succeed once the chained legacy guard is stripped; stderr: {}",
            String::from_utf8_lossy(&main_commit.stderr)
        );

        let _ = crate::bounded_process::Command::new("git")
            .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
            .current_dir(repo)
            .output();
    }

    // ---- SessionStart + turn-start hooks must be installed ----

    /// A handler that never fires is not a fix. Factory settings used to omit
    /// both SessionStart (ambient context, cas-bd5c / GH #239) and the
    /// turn-start seam before cas-7a01. Each must be emitted for both roles.
    #[test]
    fn factory_settings_wire_session_and_turn_start_hooks_for_both_roles() {
        for (role, body) in [
            ("worker", TeamsManager::worker_settings_contents()),
            ("supervisor", TeamsManager::supervisor_settings_contents()),
        ] {
            let session_start = body["hooks"]["SessionStart"]
                .as_array()
                .unwrap_or_else(|| panic!("{role} settings install no SessionStart hook"));
            let session_start_command = session_start[0]["hooks"][0]["command"]
                .as_str()
                .expect("hook entry must carry a shell command");
            assert_eq!(
                session_start_command, "cas hook SessionStart",
                "{role}: SessionStart must dispatch to the ambient context handler"
            );

            let entries = body["hooks"]["UserPromptSubmit"]
                .as_array()
                .unwrap_or_else(|| panic!("{role} settings install no UserPromptSubmit hook"));
            let command = entries[0]["hooks"][0]["command"]
                .as_str()
                .expect("hook entry must carry a shell command");
            assert_eq!(
                command, "cas hook UserPromptSubmit",
                "{role}: turn-start hook must dispatch to the cas handler"
            );
        }
    }

    /// Scope guard: the factory block deliberately carries only the five
    /// factory-critical events (cas-f1d6 added SubagentStart, the native child
    /// ownership evidence for worker SendMessage). `cli/hook/config_gen.rs` installs many more;
    /// auditing that difference is separate work, and silently widening this
    /// block would change factory behaviour beyond the named seams.
    #[test]
    fn factory_hooks_block_is_limited_to_factory_critical_events() {
        let body = TeamsManager::worker_settings_contents();
        let mut events: Vec<&str> = body["hooks"]
            .as_object()
            .expect("hooks block is an object")
            .keys()
            .map(String::as_str)
            .collect();
        events.sort_unstable();
        assert_eq!(
            events,
            vec![
                "PermissionRequest",
                "PreToolUse",
                "SessionStart",
                "SubagentStart",
                "UserPromptSubmit",
            ],
            "the factory hooks block must not drift beyond the five wired events"
        );
    }
}
