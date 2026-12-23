//! Worker transcript resolution (Claude, Codex, Grok) and usage/auth evidence.

use super::*;
pub use cas_observe::transcripts::*;
pub use cas_observe::usage_limits::{
    auth_failure_evidence_at, read_transcript_tail, supervisor_auth_failure_evidence,
    worker_auth_failure_evidence,
};

/// `~/.claude/projects` — Claude Code's per-user transcript root.
/// Returns `None` if the user's home dir isn't resolvable.
#[cfg(test)]
pub(crate) fn default_claude_projects_dir() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("projects"))
}

/// A Grok worker's sessions root from its raw `/proc/<pid>/environ` bytes.
pub(super) fn grok_sessions_dir_from_environ(environ: &[u8]) -> Option<std::path::PathBuf> {
    let var = |name: &str| {
        environ.split(|byte| *byte == 0).find_map(|entry| {
            let value = std::str::from_utf8(entry).ok()?.strip_prefix(name)?.strip_prefix('=')?;
            (!value.is_empty()).then(|| std::path::PathBuf::from(value))
        })
    };
    var("GROK_HOME")
        .or_else(|| var("HOME").map(|home| home.join(".grok")))
        .map(|home| home.join("sessions"))
}

/// Render known reset instants without making provider requests during polling.
pub fn worker_usage_reset_lines(agent: &cas_types::Agent, transcript: Option<&std::path::Path>, now: chrono::DateTime<chrono::Utc>) -> String {
    let provider = match worker_cli_from_agent(agent) {
        cas_mux::SupervisorCli::Claude => crate::accounts::Provider::Claude,
        cas_mux::SupervisorCli::Codex => crate::accounts::Provider::Codex,
        _ => return String::new(),
    };
    let home = dirs::home_dir();
    let dir = agent.metadata.get("worker_account_dir").map(|path| normalized_worker_account_path(path))
        .or_else(|| home.as_ref().map(|home| home.join(if provider == crate::accounts::Provider::Claude { ".claude" } else { ".codex" })));
    // The home gateway's reading, when it's on, is the only source (cas-571f).
    if let Some(read) = home.as_ref().zip(dir.as_ref()).and_then(|(home, dir)| crate::account_registry::gateway_reading(home, provider, dir)) {
        return reset_lines(&read.windows, now);
    }
    let mut windows = dir.as_ref().and_then(|dir| crate::account_registry::usage::cached_account_usage(provider, dir))
        .map(|usage| usage.windows).unwrap_or_default();
    if windows.is_empty() {
        if let Some((_, tail)) = transcript.and_then(|path| super::super::worker_liveness::read_jsonl_tail(path, 256 * 1024)) {
            windows = tail.lines().rev().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .map(|record| crate::account_registry::usage::transcript_windows(&record)).find(|windows| !windows.is_empty()).unwrap_or_default();
        }
    }
    if windows.is_empty() && provider == crate::accounts::Provider::Codex {
        if let Some(dir) = dir { windows = status_codex_windows(&dir); }
    }
    reset_lines(&windows, now)
}

pub(super) fn reset_lines(windows: &[crate::account_registry::UsageWindow], now: chrono::DateTime<chrono::Utc>) -> String {
    ["5h", "weekly"].into_iter().map(|name| {
        let reset = windows.iter().find(|window| window.name == name).and_then(|window| window.resets_at);
        format!("\n    {name}: {}", crate::account_registry::usage::format_reset(reset, now))
    }).collect::<String>()
}

// Keep polling fallback separate from explicit account inventory collection.
pub const STATUS_ROLLOUT_ENTRIES: usize = 256;
pub const STATUS_ROLLOUT_FILES: usize = 8;
pub fn status_codex_rollout_entries(root: &std::path::Path) -> impl Iterator<Item = std::io::Result<std::fs::DirEntry>> {
    // Codex uses sessions/YYYY/MM/DD/rollout-*.jsonl. Prefer new calendar
    // folders and sort each day's filenames newest-first before applying the
    // unchanged 256-entry sample cap. Only one day's entries are materialized
    // for sorting; errors and non-file entries still count toward the cap.
    let mut pending = vec![(root.join("sessions"), 0)];
    let mut entries = Vec::new();
    while let Some((dir, depth)) = pending.pop() {
        let remaining = STATUS_ROLLOUT_ENTRIES - entries.len();
        if remaining == 0 { break; }
        let Ok(children) = std::fs::read_dir(dir) else { continue };

        if depth == 3 {
            let mut day_entries = children.collect::<Vec<_>>();
            day_entries.sort_unstable_by(|left, right| match (left, right) {
                (Err(_), Ok(_)) => std::cmp::Ordering::Less,
                (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
                (Err(_), Err(_)) => std::cmp::Ordering::Equal,
                (Ok(left), Ok(right)) => right.file_name().cmp(&left.file_name()),
            });
            entries.extend(day_entries.into_iter().take(remaining));
        } else {
            for entry in children.take(remaining) {
                if let Ok(entry) = &entry {
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        pending.push((entry.path(), depth + 1));
                    }
                }
                entries.push(entry);
            }
        }
        if entries.len() == STATUS_ROLLOUT_ENTRIES { break; }
        pending.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
    entries.into_iter()
}

pub(super) fn status_codex_windows(root: &std::path::Path) -> Vec<crate::account_registry::UsageWindow> {
    let mut candidates = status_codex_rollout_entries(root).filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()) && entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.cmp(a));
    for (_, path) in candidates.into_iter().take(STATUS_ROLLOUT_FILES) {
        let Some((_, tail)) = super::super::worker_liveness::read_jsonl_tail(&path, 256 * 1024) else { continue };
        if let Some(windows) = tail.lines().rev().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .map(|value| crate::account_registry::usage::transcript_windows(&value))
            .find(|windows| !windows.is_empty()) { return windows; }
    }
    Vec::new()
}

/// Whether a resolved Codex rollout records the terminal account-limit failure
/// that leaves its MCP child heartbeating while no harness turn can proceed.
///
/// This intentionally requires the exact user-facing terminal error and the
/// machine-readable exhausted-credit state in the same bounded tail. A generic
/// error, an old rate-limit record, or an unresolved rollout is not enough to
/// declare a live worker unavailable.
pub(crate) fn worker_reports_usage_limit(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> bool {
    matches!(
        worker_usage_limit_evidence(cas_root, agent),
        UsageLimitEvidence::Limited { .. }
    )
}

pub(super) fn codex_rollout_reports_usage_limit(
    rollout: Option<&std::path::Path>,
    cli: cas_mux::SupervisorCli,
) -> bool {
    matches!(
        codex_rollout_usage_limit_evidence(rollout, cli),
        UsageLimitEvidence::Limited { .. }
    )
}

/// The rollout of Cassy session `session`'s own Codex thread in the account it
/// runs under, by exact identity regardless of age (cas-8681a). A factory pane
/// is registered under a `codex-<name>-<uuid>` session that names no rollout,
/// so the thread is the one its own hook recorded; outside a factory the
/// session is the thread. The file name must end in `-<thread>.jsonl` and its
/// `session_meta` must name the same thread. A disagreeing file proves
/// nothing, and two proven files are refused.
pub fn resolve_codex_session_rollout(
    session: &str,
    account_dir: Option<&str>,
) -> Option<std::path::PathBuf> {
    let mut dirs = transcript_roots_for_worker(cas_mux::SupervisorCli::Codex, account_dir);
    let thread = cas_pty::codex_thread_in(dirs.first()?.parent()?, session)
        .unwrap_or_else(|| session.to_owned());
    let suffix = format!("-{thread}.jsonl");
    let mut found = None;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, kind) = (entry.path(), entry.file_type());
            if kind.as_ref().is_ok_and(std::fs::FileType::is_dir) {
                dirs.push(path);
            } else if kind.is_ok_and(|kind| kind.is_file())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                && codex_session_meta_id(&path).as_deref() == Some(thread.as_str())
                && found.replace(path).is_some()
            {
                return None;
            }
        }
    }
    found
}

/// The thread a Codex rollout's first line, its `session_meta`, names.
fn codex_session_meta_id(path: &std::path::Path) -> Option<String> {
    let mut reader = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&line).ok()?;
    (value["type"] == "session_meta")
        .then(|| value["payload"]["id"].as_str().map(str::to_owned))
        .flatten()
}

/// Only harnesses with a scan-based transcript resolver may use the shared
/// worker-status cache. In particular, a legacy Claude row must never be
/// treated as a Codex/Grok rollout merely because a same-name stale row used
/// a different harness.
pub(super) fn worker_status_uses_scanned_transcript(cli: cas_mux::SupervisorCli) -> bool {
    matches!(
        cli,
        cas_mux::SupervisorCli::Codex | cas_mux::SupervisorCli::Grok | cas_mux::SupervisorCli::Agy
    )
}

pub(super) fn hard_dead_worker_transcript_block(
    cached: Option<&WorkerStatusTranscriptResolution>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> String {
    cached.map_or_else(
        || format_transcript_block(clone_path, session_id, cli),
        |cached| render_transcript_block(&cached.resolution, session_id, cached.base_dir_resolved),
    )
}
