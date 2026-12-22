//! The Claude teams inbox files: where they live, the lock their writers share,
//! and making a stranded native copy inert.

use std::path::PathBuf;

#[cfg(test)]
mod tests;

/// The director agent name registered in the team config.
/// The daemon uses this identity when writing system/auto-prompt messages
/// to agent inboxes so that Claude Code recognizes the sender as a valid
/// team member.
pub const DIRECTOR_AGENT_NAME: &str = "director";

pub struct InboxFileLock<'a> {
    file: &'a std::fs::File,
    path: &'a std::path::Path,
}

impl<'a> InboxFileLock<'a> {
    /// Releases the lock [`open_locked_inbox`] took on `file` when dropped.
    pub fn held(file: &'a std::fs::File, path: &'a std::path::Path) -> Self {
        Self { file, path }
    }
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
pub fn mark_inbox_rows_inert(path: &std::path::Path, log_message: &'static str) -> usize {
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
