//! Real context reset for factory workers (cas-dffe, GH #145).
//!
//! # What was broken
//!
//! `factory action=clear_context` used to enqueue the four characters
//! `/clear` as an ordinary `prompt_queue` message. For a Claude worker under
//! native Agent Teams that row is routed to the team **inbox** (a file), so the
//! worker read the string "/clear" as a teammate message, acknowledged it, and
//! carried on with its entire conversation still loaded. The tool nonetheless
//! reported `Queued /clear for <worker>`, so the failure was invisible to the
//! supervisor: the checkpoint-and-clear discipline silently degraded into
//! working context to exhaustion.
//!
//! # What replaces it
//!
//! A context reset is a **control command**, not a message. It is queued with
//! the [`CONTEXT_RESET_CONTROL`] sentinel as its payload, and the factory daemon
//! recognises that sentinel *before* any message routing runs: it never reaches
//! an inbox, and instead of typing the payload it types the recipient harness's
//! own reset command ([`context_reset_command`]) into the pane over the PTY —
//! the same interrupt-and-inject channel urgent messages use.
//!
//! # Why `/clear` over the PTY is the harness's real command channel
//!
//! Measured live against `claude` 2.1.224 in a real PTY (see the task record):
//! writing the bytes `/clear` followed by a CR into a booted Claude Code TUI
//! opens its slash-command menu with `/clear` as the first entry and the CR
//! submits it — the command executes for real. Claude Code then starts a NEW
//! session: it writes a new transcript file, under a new session id, whose head
//! carries a literal [`CLEAR_COMMAND_MARKER`] record. That file is the
//! verifiable post-condition this module exposes to the caller
//! ([`detect_context_reset`]), so a reset can be **confirmed** rather than
//! assumed — and a reset that cannot be confirmed is reported as a failure
//! instead of a cheerful "queued".
//!
//! A harness with no verified in-place reset command (OpenCode) returns
//! `None` from [`context_reset_command`]: the caller must say so rather than
//! claim a success it cannot deliver.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cas_mux::SupervisorCli;

fn recycle_boundary_path(root: &Path, session: &str, worker: &str) -> PathBuf {
    use sha2::Digest;
    let key = sha2::Sha256::digest(format!("{session}\0{worker}").as_bytes());
    root.join("worker-context-boundaries").join(format!("{key:x}"))
}

/// Written after the predecessor stops and before the replacement launches.
pub(crate) fn record_worker_recycle_boundary(root: &Path, session: &str, worker: &str) -> std::io::Result<()> {
    let path = recycle_boundary_path(root, session, worker);
    std::fs::create_dir_all(path.parent().expect("boundary directory"))?;
    std::fs::write(path, chrono::Utc::now().to_rfc3339())
}

pub(crate) fn worker_recycle_boundary(root: &Path, session: &str, worker: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let value = std::fs::read_to_string(recycle_boundary_path(root, session, worker)).ok()?;
    chrono::DateTime::parse_from_rfc3339(value.trim()).ok().map(|at| at.with_timezone(&chrono::Utc))
}

/// Payload marking a `prompt_queue` row as a context-reset control command.
///
/// Deliberately not human prose: the daemon matches it exactly and hard-routes
/// the row to the PTY, so this text can never be delivered to a recipient as
/// readable content. The `\u{1}` sentinels keep it out of the space of things a
/// supervisor could type by hand into `action=message`.
pub const CONTEXT_RESET_CONTROL: &str = "\u{1}cas-control:context-reset\u{1}";

/// Summary shown for a queued context-reset row.
pub const CONTEXT_RESET_SUMMARY: &str = "context reset (control command)";

/// The literal record Claude Code writes into the transcript of the session a
/// `/clear` starts. Verified live (cas-dffe) and cross-checked against
/// pre-existing factory transcripts.
pub const CLEAR_COMMAND_MARKER: &str = "<command-name>/clear</command-name>";

/// How much of a candidate transcript's head is scanned for
/// [`CLEAR_COMMAND_MARKER`]. The marker lands within the first handful of
/// records (session mode, file-history snapshot, SessionStart hook attachments,
/// then the command itself), so a bounded read keeps this cheap even when the
/// projects directory holds multi-megabyte transcripts.
const TRANSCRIPT_HEAD_BYTES: usize = 64 * 1024;
/// Prompt-overflow failures are emitted near the tail of the current
/// transcript. Keep the scan bounded because clear_context is an operator
/// recovery command and must remain responsive on multi-megabyte sessions.
const TRANSCRIPT_FAILURE_TAIL_BYTES: u64 = 64 * 1024;

/// Whether a queued prompt is the context-reset control command.
pub fn is_context_reset_control(prompt: &str) -> bool {
    prompt.trim() == CONTEXT_RESET_CONTROL
}

/// The harness's own in-place context-reset command, if one has been verified.
///
/// `Some` only for harnesses where the command was actually measured against
/// the real binary. Returning `None` is a load-bearing answer: it is what makes
/// `clear_context` refuse rather than pretend (GH #145 AC2).
pub fn context_reset_command(cli: SupervisorCli) -> Option<&'static str> {
    match cli {
        SupervisorCli::Claude | SupervisorCli::Codex | SupervisorCli::Grok | SupervisorCli::Agy => Some("/clear"),
        // cas-a5da owns initial OpenCode factory policy; no reset is measured.
        SupervisorCli::OpenCode => None,
    }
}

/// Why a context reset is impossible for `cli`, phrased for the supervisor.
pub fn unsupported_reason(cli: SupervisorCli) -> String {
    format!(
        "context reset is unsupported for harness '{}': it has no verified in-place reset command, so Cassy cannot reset it \
         and will not report a reset it did not perform. Use shutdown_workers + spawn_workers \
         (same name/worktree) to recycle the worker instead.",
        cli.backend().name()
    )
}

/// The Claude config roots to search for a worker's transcripts, most specific
/// first.
///
/// A factory worker inherits `CLAUDE_CONFIG_DIR` from the supervisor that
/// spawned it (`spawn_workers` captures it at enqueue time), so the supervisor's
/// own value is the best guess; `~/.claude` is the default install location and
/// is always tried as well.
pub fn claude_config_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        let dir = dir.trim();
        if !dir.is_empty() {
            roots.push(PathBuf::from(dir));
        }
    }
    if let Some(home) = dirs::home_dir() {
        let default = home.join(".claude");
        if !roots.contains(&default) {
            roots.push(default);
        }
    }
    roots
}

/// Claude Code's project-directory name for a working directory: every `/` and
/// `.` collapsed to `-`. Mirrors `synthesized_transcript_path` in
/// `factory_ops`, kept here so the reset verifier does not depend on the MCP
/// tool module.
pub fn claude_project_slug(clone_path: &str) -> String {
    clone_path
        .chars()
        .map(|c| match c {
            '/' | '.' => '-',
            other => other,
        })
        .collect()
}

/// Every existing `<config-root>/projects/<slug>` directory for `clone_path`.
///
/// Returns all matches rather than the first: a worker's transcripts live under
/// exactly one root in practice, but which root that is depends on the
/// worker's inherited `CLAUDE_CONFIG_DIR`, which the agent record does not
/// carry. Watching both is cheap and cannot produce a false positive — the
/// evidence check requires a transcript that literally records a `/clear`.
pub fn transcript_dirs_for(clone_path: &str) -> Vec<PathBuf> {
    let slug = claude_project_slug(clone_path);
    claude_config_roots()
        .into_iter()
        .map(|root| root.join("projects").join(&slug))
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Snapshot the transcript files currently present in `dirs`.
///
/// The reset check is "a transcript that did not exist before, that records a
/// `/clear`" — so the caller takes this snapshot *before* queueing the control
/// command.
pub fn snapshot_transcripts(dirs: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut seen = BTreeSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                seen.insert(path);
            }
        }
    }
    seen
}

/// Whether a transcript's head records the `/clear` that started its session.
pub fn transcript_records_clear(path: &Path) -> bool {
    use std::io::Read;

    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; TRANSCRIPT_HEAD_BYTES];
    let Ok(read) = file.read(&mut buf) else {
        return false;
    };
    buf.truncate(read);
    String::from_utf8_lossy(&buf).contains(CLEAR_COMMAND_MARKER)
}

/// Whether a Claude transcript shows the harness in the terminal prompt-size
/// failure loop reported by GH #751. The paired failure markers avoid treating
/// an ordinary user sentence containing "prompt is too long" as a harness
/// failure.
pub fn transcript_has_prompt_overflow_failure(path: &Path) -> bool {
    let Some((_, tail)) = crate::mcp::tools::service::worker_liveness::read_jsonl_tail(
        path,
        TRANSCRIPT_FAILURE_TAIL_BYTES,
    ) else {
        return false;
    };
    let lower = tail.to_ascii_lowercase();
    lower.contains("prompt is too long")
        && (lower.contains("failurereason") || lower.contains("idlereason"))
}

/// Return the transcript that proves a worker is already in the prompt-size
/// failure loop, if any. Existing transcripts are intentionally included: the
/// caller invokes this before snapshotting and before queueing `/clear`.
pub fn prompt_overflow_failure_evidence(dirs: &[PathBuf]) -> Option<PathBuf> {
    snapshot_transcripts(dirs)
        .into_iter()
        .find(|path| transcript_has_prompt_overflow_failure(path))
}

/// Evidence that a context reset actually happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextResetEvidence {
    /// The session id of the conversation the reset started — the file stem of
    /// the new transcript, which is Claude Code's session UUID.
    pub session_id: String,
    /// Path to that transcript.
    pub transcript: PathBuf,
}

/// Look for a transcript that appeared after `before` was snapshotted and whose
/// head records a `/clear`.
///
/// Both conditions are required. "A new transcript exists" alone is not
/// evidence — a worker can start a fresh session for unrelated reasons — and
/// the marker alone is not evidence either, because a pre-existing transcript
/// may record a `/clear` from an earlier day.
pub fn detect_context_reset(
    dirs: &[PathBuf],
    before: &BTreeSet<PathBuf>,
) -> Option<ContextResetEvidence> {
    let mut candidates: Vec<PathBuf> = snapshot_transcripts(dirs)
        .into_iter()
        .filter(|path| !before.contains(path))
        .collect();
    // Newest first: if a worker somehow produced more than one new session,
    // the reset we asked for is the most recent one.
    candidates.sort_by_key(|path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    });
    candidates.reverse();

    candidates
        .into_iter()
        .find(|path| transcript_records_clear(path))
        .and_then(|transcript| {
            let session_id = transcript.file_stem()?.to_string_lossy().to_string();
            Some(ContextResetEvidence {
                session_id,
                transcript,
            })
        })
}

const AGY_DB_SCAN_BYTES: u64 = 4 * 1024 * 1024;

pub fn snapshot_agy_conversations(state: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(state.join("brain")) else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

fn protobuf_length_prefixed(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + 2);
    let mut len = text.len();
    while len >= 0x80 {
        bytes.push((len & 0x7f) as u8 | 0x80);
        len >>= 7;
    }
    bytes.push(len as u8);
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn agy_db_names_workspace(db: &Path, workspace: &str) -> bool {
    use std::io::Read;

    let needle = protobuf_length_prefixed(&format!("file://{workspace}"));
    let mut bytes = Vec::new();
    std::fs::File::open(db)
        .and_then(|file| file.take(AGY_DB_SCAN_BYTES).read_to_end(&mut bytes))
        .is_ok()
        && bytes.windows(needle.len()).any(|window| window == needle)
}

pub fn detect_agy_reset(
    state: &Path,
    workspace: &str,
    before: &BTreeSet<String>,
) -> Option<ContextResetEvidence> {
    snapshot_agy_conversations(state)
        .into_iter()
        .filter(|id| !before.contains(id))
        .find_map(|id| {
            let db = state.join("conversations").join(format!("{id}.db"));
            agy_db_names_workspace(&db, workspace).then_some(ContextResetEvidence {
                session_id: id,
                transcript: db,
            })
        })
}

pub fn grok_sessions_dir_for(sessions: &Path, clone_path: &str) -> PathBuf {
    sessions.join(urlencoding::encode(clone_path).into_owned())
}

pub struct GrokBaseline {
    pid_rows: BTreeSet<String>,
    session_dirs: BTreeSet<String>,
}

fn grok_pid_rows(active: &Path, pid: u32) -> Option<BTreeSet<String>> {
    let rows = serde_json::from_str::<Vec<serde_json::Value>>(&std::fs::read_to_string(active).ok()?).ok()?;
    Some(
        rows.iter()
            .filter(|row| row["pid"].as_u64() == Some(u64::from(pid)))
            .filter_map(|row| row["session_id"].as_str().map(str::to_owned))
            .collect(),
    )
}

fn grok_session_dirs(dir: &Path) -> Option<BTreeSet<String>> {
    std::fs::read_dir(dir)
        .ok()?
        .map(|entry| entry.ok())
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().ok())
        .collect()
}

pub fn grok_baseline(
    dir: &Path,
    active: &Path,
    pid: u32,
    session_id: &str,
) -> Result<GrokBaseline, String> {
    let pid_rows = grok_pid_rows(active, pid)
        .ok_or_else(|| format!("the open-session list {} is unreadable", active.display()))?;
    if !pid_rows.contains(session_id) {
        return Err(format!(
            "process {pid} is not listed in {} as holding this worker's session '{session_id}'",
            active.display()
        ));
    }
    let session_dirs = grok_session_dirs(dir)
        .ok_or_else(|| format!("the session folder {} cannot be listed", dir.display()))?;
    Ok(GrokBaseline { pid_rows, session_dirs })
}

pub fn detect_grok_reset(
    dir: &Path,
    active: &Path,
    pid: u32,
    before: &GrokBaseline,
    injected: bool,
) -> Option<ContextResetEvidence> {
    if !injected {
        return None;
    }
    let mut fresh = grok_pid_rows(active, pid)?;
    fresh.retain(|id| !before.pid_rows.contains(id));
    let [id] = <[String; 1]>::try_from(fresh.into_iter().collect::<Vec<_>>()).ok()?;
    (!before.session_dirs.contains(&id) && dir.join(&id).is_dir()).then(|| ContextResetEvidence {
        transcript: dir.join(&id).join("updates.jsonl"),
        session_id: id,
    })
}

pub enum ResetWatch {
    Claude {
        dirs: Vec<PathBuf>,
        before: BTreeSet<PathBuf>,
    },
    Grok {
        dir: PathBuf,
        active: PathBuf,
        pid: u32,
        before: GrokBaseline,
    },
    Agy {
        state: PathBuf,
        workspace: String,
        before: BTreeSet<String>,
    },
}

impl ResetWatch {
    pub fn claude(dirs: Vec<PathBuf>) -> Self {
        let before = snapshot_transcripts(&dirs);
        Self::Claude { dirs, before }
    }

    pub fn grok(dir: PathBuf, active: PathBuf, pid: u32, session_id: &str) -> Result<Self, String> {
        let before = grok_baseline(&dir, &active, pid, session_id)?;
        Ok(Self::Grok {
            dir,
            active,
            pid,
            before,
        })
    }

    pub fn agy(state: PathBuf, workspace: String) -> Self {
        let before = snapshot_agy_conversations(&state);
        Self::Agy {
            state,
            workspace,
            before,
        }
    }

    pub fn detect(&self, injected: bool) -> Option<ContextResetEvidence> {
        match self {
            Self::Claude { dirs, before } => detect_context_reset(dirs, before),
            Self::Grok {
                dir,
                active,
                pid,
                before,
            } => detect_grok_reset(dir, active, *pid, before, injected),
            Self::Agy {
                state,
                workspace,
                before,
            } => detect_agy_reset(state, workspace, before),
        }
    }

    pub fn expected(&self) -> String {
        match self {
            Self::Claude { dirs, .. } => format!(
                "new session transcript recording a /clear appeared under {}",
                dirs.iter()
                    .map(|dir| dir.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Grok { dir, active, pid, .. } => format!(
                "Grok process {pid} opened a new session listed in {} with a directory under {}",
                active.display(),
                dir.display()
            ),
            Self::Agy {
                state, workspace, ..
            } => format!(
                "new agy conversation for {workspace} appeared under {}",
                state.join("brain").display()
            ),
        }
    }
}

/// How long `clear_context` waits for the post-condition before declaring the
/// reset unconfirmed. Overridable via `CAS_CONTEXT_RESET_TIMEOUT_SECS` (tests
/// and impatient operators).
pub fn confirmation_timeout() -> std::time::Duration {
    const DEFAULT_SECS: u64 = 25;
    let secs = std::env::var("CAS_CONTEXT_RESET_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECS);
    std::time::Duration::from_secs(secs)
}

/// What the unconfirmed-reset reply says when it took the queued command back
/// before it was delivered (cas-3254).
pub const RESET_WITHDRAWN: &str = "withdrawn before it was delivered";

/// Poll interval while waiting for the post-condition.
pub const CONFIRMATION_POLL: std::time::Duration = std::time::Duration::from_millis(400);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_sentinel_is_not_plain_text() {
        // The regression this task exists for: a row whose payload is the
        // literal "/clear" is an ordinary message and will be delivered as
        // readable text. The control command must never be that shape.
        assert!(!is_context_reset_control("/clear"));
        assert!(!is_context_reset_control("please run /clear"));
        assert!(is_context_reset_control(CONTEXT_RESET_CONTROL));
        // Trailing whitespace from a round-trip through the queue is tolerated.
        assert!(is_context_reset_control(&format!(
            "{CONTEXT_RESET_CONTROL}\n"
        )));
    }

    #[test]
    fn every_measured_harness_has_a_reset_command_and_opencode_is_refused() {
        for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok, SupervisorCli::Agy] {
            assert_eq!(context_reset_command(cli), Some("/clear"));
        }
        assert_eq!(context_reset_command(SupervisorCli::OpenCode), None);
    }

    #[test]
    fn project_slug_matches_claude_code_layout() {
        assert_eq!(
            claude_project_slug("/home/u/Petra/cas-src/.cas/worktrees/rapid-dragon-50"),
            "-home-u-Petra-cas-src--cas-worktrees-rapid-dragon-50"
        );
    }

    fn write_transcript(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn reset_is_confirmed_only_by_a_new_transcript_that_records_the_clear() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        let dirs = vec![dir.clone()];

        // Pre-existing transcript, including one that recorded a /clear in a
        // previous life — neither may count as evidence for THIS reset.
        write_transcript(&dir, "old-session.jsonl", "{\"type\":\"user\"}\n");
        write_transcript(
            &dir,
            "older-clear.jsonl",
            &format!("{{\"content\":\"{CLEAR_COMMAND_MARKER}\"}}\n"),
        );
        let before = snapshot_transcripts(&dirs);
        assert_eq!(before.len(), 2);

        // Nothing new yet → unconfirmed.
        assert_eq!(detect_context_reset(&dirs, &before), None);

        // A new session that is NOT a clear (e.g. a resume) is not evidence.
        write_transcript(&dir, "unrelated-new.jsonl", "{\"type\":\"user\"}\n");
        assert_eq!(detect_context_reset(&dirs, &before), None);

        // The real thing.
        let expected = write_transcript(
            &dir,
            "9f0d2b7e-post-clear.jsonl",
            &format!("{{\"type\":\"mode\"}}\n{{\"content\":\"{CLEAR_COMMAND_MARKER}\"}}\n"),
        );
        let evidence = detect_context_reset(&dirs, &before).expect("reset must be confirmed");
        assert_eq!(evidence.transcript, expected);
        assert_eq!(evidence.session_id, "9f0d2b7e-post-clear");
    }

    #[test]
    fn agy_reset_is_confirmed_only_by_a_new_conversation_naming_the_workspace() {
        let state = tempfile::TempDir::new().unwrap();
        let workspace = "/work/clone-a";
        std::fs::create_dir_all(state.path().join("brain/old")).unwrap();
        std::fs::create_dir_all(state.path().join("conversations")).unwrap();
        let before = snapshot_agy_conversations(state.path());
        assert_eq!(detect_agy_reset(state.path(), workspace, &before), None);

        let start = |id: &str, cwd: &str| {
            std::fs::create_dir_all(state.path().join("brain").join(id)).unwrap();
            let mut db = b"\x01junk".to_vec();
            db.extend(protobuf_length_prefixed(&format!("file://{cwd}")));
            std::fs::write(state.path().join("conversations").join(format!("{id}.db")), db).unwrap();
        };
        start("other", "/work/clone-b");
        start("longer", "/work/clone-a2");
        assert_eq!(detect_agy_reset(state.path(), workspace, &before), None);

        start("fresh", workspace);
        let evidence = detect_agy_reset(state.path(), workspace, &before).expect("reset must be confirmed");
        assert_eq!(evidence.session_id, "fresh");
        assert_eq!(evidence.transcript, state.path().join("conversations/fresh.db"));
    }

    #[test]
    fn grok_reset_is_confirmed_only_by_a_new_session_of_the_target_process() {
        let home = tempfile::TempDir::new().unwrap();
        let sessions = home.path().join("sessions");
        let dir = grok_sessions_dir_for(&sessions, "/work/clone a");
        assert_eq!(dir, sessions.join("%2Fwork%2Fclone%20a"));
        let active = home.path().join("active_sessions.json");
        let open = |rows: &[(&str, u32)]| {
            let rows = rows
                .iter()
                .map(|(id, pid)| serde_json::json!({"session_id": id, "pid": pid, "cwd": "/work/clone a", "opened_at": 1}))
                .collect::<Vec<_>>();
            std::fs::write(&active, serde_json::to_string(&rows).unwrap()).unwrap();
        };
        let watch_for = |pid: u32, session: &str| ResetWatch::grok(dir.clone(), active.clone(), pid, session);
        std::fs::create_dir_all(dir.join("launch-id")).unwrap();
        std::fs::create_dir_all(dir.join("older-id")).unwrap();

        assert!(watch_for(4242, "launch-id").is_err(), "no session list");
        std::fs::write(&active, r#"[{"session_id":"launch-id","pid":42"#).unwrap();
        assert!(watch_for(4242, "launch-id").is_err(), "torn session list");
        open(&[("launch-id", 5151)]);
        assert!(watch_for(4242, "launch-id").is_err(), "the pid has no rows");
        open(&[("older-id", 4242)]);
        assert!(watch_for(4242, "launch-id").is_err(), "the pid's rows lack the registered session");
        open(&[("launch-id", 4242)]);
        assert!(ResetWatch::grok(dir.join("missing"), active.clone(), 4242, "launch-id").is_err(), "unlistable folder");

        let watch = watch_for(4242, "launch-id").unwrap();
        assert_eq!(watch.detect(true), None);

        std::fs::create_dir_all(dir.join("stray-id")).unwrap();
        assert_eq!(watch.detect(true), None, "a folder with no row");

        std::fs::create_dir_all(dir.join("other-id")).unwrap();
        open(&[("launch-id", 4242), ("other-id", 5151)]);
        assert_eq!(watch.detect(true), None, "another process's session");

        open(&[("launch-id", 4242), ("older-id", 4242)]);
        assert_eq!(watch.detect(true), None, "a session whose folder predates the baseline");

        open(&[("launch-id", 4242), ("ghost-id", 4242)]);
        assert_eq!(watch.detect(true), None, "a row without its folder");

        std::fs::write(&active, "[").unwrap();
        assert_eq!(watch.detect(true), None, "an unreadable list");

        std::fs::create_dir_all(dir.join("fresh-id")).unwrap();
        open(&[("launch-id", 4242), ("ghost-id", 4242), ("fresh-id", 4242)]);
        assert_eq!(watch.detect(true), None, "two new sessions are ambiguous");

        open(&[("launch-id", 4242), ("fresh-id", 4242)]);
        assert_eq!(watch.detect(false), None, "the reset was never typed");
        let evidence = watch.detect(true).expect("reset must be confirmed");
        assert_eq!(evidence.session_id, "fresh-id");
        assert_eq!(evidence.transcript, dir.join("fresh-id/updates.jsonl"));
    }

    #[test]
    fn confirmation_timeout_is_overridable() {
        let _env = crate::test_support::TestEnvGuard::with_vars(&[(
            "CAS_CONTEXT_RESET_TIMEOUT_SECS",
            "2",
        )]);
        assert_eq!(confirmation_timeout(), std::time::Duration::from_secs(2));
    }

    #[test]
    fn confirmation_timeout_override_is_restored_on_panic() {
        let _ambient =
            crate::test_env_guard::AmbientEnvRestore::set("CAS_CONTEXT_RESET_TIMEOUT_SECS", "7");
        let panic = std::panic::catch_unwind(|| {
            let _env = crate::test_support::TestEnvGuard::with_vars(&[(
                "CAS_CONTEXT_RESET_TIMEOUT_SECS",
                "2",
            )]);
            assert_eq!(confirmation_timeout(), std::time::Duration::from_secs(2));
            panic!("simulated assertion failure after timeout override");
        })
        .expect_err("the override fixture must unwind");

        // Reacquire the shared lock before inspecting the restored ambient
        // value; sibling tests may use their own overrides between scopes.
        // This lock drops before the ambient restore fixture does.
        let _lock = crate::hooks::test_env_lock();
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"simulated assertion failure after timeout override")
        );
        assert_eq!(confirmation_timeout(), std::time::Duration::from_secs(7));
    }

    #[test]
    fn prompt_overflow_failure_is_detected_from_bounded_transcript_tail() {
        let tmp = tempfile::TempDir::new().unwrap();
        let transcript = tmp.path().join("failed-session.jsonl");
        std::fs::write(
            &transcript,
            format!("{{\"idleReason\":\"failed\",\"failureReason\":\"Prompt is too long\"}}\n"),
        )
        .unwrap();
        assert!(transcript_has_prompt_overflow_failure(&transcript));
        assert_eq!(
            prompt_overflow_failure_evidence(&[tmp.path().to_path_buf()]),
            Some(transcript)
        );
    }

    #[test]
    fn ordinary_prompt_text_does_not_trigger_overflow_guard() {
        let tmp = tempfile::TempDir::new().unwrap();
        let transcript = tmp.path().join("healthy-session.jsonl");
        std::fs::write(&transcript, "{\"message\":\"Prompt is too long\"}\n").unwrap();
        assert!(!transcript_has_prompt_overflow_failure(&transcript));
    }
}
