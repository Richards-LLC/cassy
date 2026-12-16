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
pub fn inbox_lock_path(path: &std::path::Path) -> std::path::PathBuf {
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
pub fn open_locked_inbox(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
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
pub fn replace_inbox_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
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
pub struct AlertIdentity {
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
pub struct UnreadAlert {
    pub identity: AlertIdentity,
    pub retract_worker: Option<String>,
    pub retract_task: Option<String>,
    pub retract_epic: Option<String>,
}

/// Rows removed by one retraction, per alert kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Retracted {
    pub idle: usize,
    pub merge: usize,
    pub epic: usize,
}

/// Prunes one session's Teams inboxes from a job lane. Cheap to clone and
/// `Send`; holds no lock between calls.
#[derive(Debug, Clone)]
pub struct InboxPruner {
    inboxes_dir: PathBuf,
}

impl InboxPruner {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_dir(inboxes_dir: PathBuf) -> Self {
        Self { inboxes_dir }
    }

    /// `target`'s unread rows that carry a retraction tag, read without the
    /// lock. A missing or unreadable inbox has none.
    pub fn unread_alerts(&self, target: &str) -> Vec<UnreadAlert> {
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
    pub fn retract_exact(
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
#[cfg(any(test, feature = "test-support"))]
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
/// the CLI hook configuration generator's semantics (cas-5b96). Empty/whitespace
/// values fall back to the default `<home>/.claude`.
pub fn claude_config_dir_from(home: &std::path::Path, env_config_dir: Option<&str>) -> PathBuf {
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
pub fn teams_root_dir() -> PathBuf {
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
/// in the pre-tool hook enqueues the message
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
pub fn reap_stranded_native_inbox_copies(session: &str, own_inbox_names: &[String]) -> usize {
    reap_stranded_native_inbox_copies_in(&teams_root_dir().join(session), own_inbox_names)
}

/// Testable core of [`reap_stranded_native_inbox_copies`], against an explicit
/// `<teams root>/<session>` directory.
pub fn reap_stranded_native_inbox_copies_in(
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
    pub fn snapshot(&self) -> Self {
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
    pub fn factory_pre_tool_intercept_list() -> &'static [&'static str] {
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
    #[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn rooted_at(teams_dir: PathBuf, name: &str) -> Self {
        Self {
            team_name: name.to_string(),
            inboxes_dir: teams_dir.join("inboxes"),
            teams_dir,
            config: std::sync::Mutex::new(None),
        }
    }

    /// A handle that prunes this session's inboxes off the loop (factory loop
    /// v2 `InboxPrune`, cas-d2a2): it carries only the inbox directory.
    pub fn inbox_pruner(&self) -> InboxPruner {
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

    pub fn team_tree_missing(&self) -> bool {
        !self.teams_dir.join("config.json").is_file() || !self.inboxes_dir.is_dir()
    }

    /// Restore only missing files from the live spawn roster. Existing inbox
    /// contents and harness edits to config.json must survive a repair.
    pub fn ensure_team_tree(&self) -> anyhow::Result<()> {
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
}

pub mod worker_hooks;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
