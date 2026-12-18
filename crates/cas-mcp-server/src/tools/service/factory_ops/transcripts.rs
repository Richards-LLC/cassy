//! Worker transcript resolution (Claude, Codex, Grok) and usage/auth evidence.

use super::*;

/// Resolution outcome for a worker's Claude Code transcript file
/// (cas-900b — replaces the brittle reconstruct-only `derive_transcript_path`).
///
/// Claude Code persists each session's JSONL under
/// `~/.claude/projects/<escaped-cwd>/<session-id>.jsonl`. Session IDs are
/// stable UUIDs unique across all projects, so we can glob
/// `~/.claude/projects/*/<session-id>.jsonl` and surface whichever real path
/// actually exists — rather than reconstructing the `<escaped-cwd>` from the
/// worker's clone_path, which was observed from a single field sample and
/// breaks on spaces, unicode, colons, and any future CC escape change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptResolution {
    /// Exactly one `~/.claude/projects/*/<session-id>.jsonl` matched.
    /// The real on-disk path ready for the supervisor to open.
    Resolved(std::path::PathBuf),
    /// Zero matches. Could be: CC never wrote a transcript, the home dir
    /// lookup failed, or the worker died before SessionStart. Carries the
    /// reconstructed (legacy) path, labelled "likely" at the call site.
    Synthesized(String),
    /// More than one match — should be rare (session_id collisions or a
    /// user who manually copied transcripts between projects). Surface
    /// all candidates so the supervisor can pick. `truncated` is true
    /// when the glob walk hit `MAX_TRANSCRIPT_CANDIDATES`.
    Ambiguous {
        matches: Vec<std::path::PathBuf>,
        synthesized: String,
        truncated: bool,
    },
}

/// Reconstruct the legacy `<escaped-cwd>` path. Used as the fallback in the
/// `Synthesized` and `Ambiguous` branches of `TranscriptResolution`; also
/// kept for tests that want to pin the historical escape semantics.
///
/// Observed in the wild: every character other than an ASCII letter or digit
/// becomes `-` (GH #2343). Example:
/// `/home/a/.cas/worktrees/x_y` → `-home-a--cas-worktrees-x-y`.
pub(super) fn synthesized_transcript_path(clone_path: &str, session_id: &str) -> String {
    let escaped = escaped_project_slug(clone_path);
    format!("~/.claude/projects/{escaped}/{session_id}.jsonl")
}

/// Hard cap on glob candidate collection to bound the worst-case
/// `worker_status` latency (adversarial cas-900b P1). On a long-lived
/// host `~/.claude/projects/` can accumulate thousands of transcripts;
/// listing more than 50 for a single worker isn't useful anyway — the
/// supervisor needs to pick one, not read a thousand paths. If the cap
/// is ever hit the output notes the truncation so the supervisor knows
/// to grep manually.
pub(super) const MAX_TRANSCRIPT_CANDIDATES: usize = 50;

/// Glob `<projects_dir>/*/<session-id>.jsonl` and return up to
/// `MAX_TRANSCRIPT_CANDIDATES` matches plus a `truncated` flag.
///
/// - `session_id` is glob-escaped before interpolation (adversarial
///   cas-900b P1): an agent that registers with a malicious
///   `session_id = "*"` must not broaden the search and leak every
///   transcript on the host into `worker_status` output.
/// - Malformed glob patterns and I/O errors collapse to an empty vec;
///   the caller's fallback path preserves supervisor agency.
pub(super) fn glob_transcript_candidates(
    projects_dir: &std::path::Path,
    session_id: &str,
) -> (Vec<std::path::PathBuf>, bool) {
    let escaped_session = glob::Pattern::escape(session_id);
    let pattern = format!(
        "{}/*/{}.jsonl",
        projects_dir.to_string_lossy(),
        escaped_session
    );
    let iter = match glob::glob(&pattern) {
        Ok(it) => it,
        Err(_) => return (Vec::new(), false),
    };
    let mut out = Vec::new();
    let mut truncated = false;
    for result in iter {
        if let Ok(p) = result {
            if out.len() >= MAX_TRANSCRIPT_CANDIDATES {
                truncated = true;
                break;
            }
            out.push(p);
        }
    }
    (out, truncated)
}

/// Resolve the transcript location for a worker, dispatching by harness
/// (cas-058f, EPIC cas-8888 Phase 4). Claude (and Codex, which has no
/// dedicated transcript reader of its own and simply resolves to
/// `Synthesized`/never-matches — see module docs) use
/// `~/.claude/projects/*/<session-id>.jsonl`. Grok uses a structurally
/// different, directory-based layout — see [`resolve_grok_transcript`].
///
/// `base_dir` is the harness-appropriate root (`~/.claude/projects` or
/// `~/.grok/sessions`); callers pick it via [`default_claude_projects_dir`]
/// / [`default_grok_sessions_dir`] (or inject a temp dir in tests).
///
/// `clone_path == None` means the worker registered without cwd metadata;
/// the `Synthesized` / `Ambiguous` fallback paths omit the reconstructed
/// legacy escape in that case (there's nothing to reconstruct from), and
/// the caller must label the output accordingly.
pub(crate) fn resolve_transcript(
    base_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    match cli {
        cas_mux::SupervisorCli::Grok => resolve_grok_transcript(base_dir, clone_path, session_id),
        cas_mux::SupervisorCli::Codex => resolve_codex_transcript(base_dir, clone_path, session_id),
        cas_mux::SupervisorCli::Claude => {
            resolve_claude_transcript(base_dir, clone_path, session_id)
        }
        // cas-7296 owns CAS↔OpenCode transcript mapping; invent no real path.
        cas_mux::SupervisorCli::OpenCode => TranscriptResolution::Synthesized(String::new()),
        // agy mints its own conversation id, so the Cassy session id names no
        // transcript file: `base_dir` is agy's state directory and the session
        // resolves through the conversation its hooks recorded.
        cas_mux::SupervisorCli::Agy => base_dir
            .and_then(|state| cas_pty::agy_transcript_in(state, session_id))
            .map_or_else(
                || TranscriptResolution::Synthesized(String::new()),
                TranscriptResolution::Resolved,
            ),
    }
}

pub(super) fn resolve_claude_transcript(
    projects_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
) -> TranscriptResolution {
    let roots: Vec<std::path::PathBuf> = projects_dir
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .collect();
    resolve_claude_transcript_in_roots(&roots, clone_path, session_id)
}

/// cas-9e81: the same Claude resolution, but over EVERY projects root a
/// session could have been written under.
///
/// A two-subscription factory runs some panes under `CLAUDE_CONFIG_DIR`
/// (e.g. `~/.claude-alt`) and others under the default `~/.claude`, and
/// Claude Code writes each session's transcript beneath the config dir its
/// own process was launched with. A single hardcoded `~/.claude/projects`
/// root therefore resolves to `None` for every pane on the other account —
/// and `None` is not a neutral outcome downstream: the daemon's wake gate
/// reads an unresolvable transcript as "tool call in flight" and silently
/// refuses to wake that recipient forever.
///
/// Globbing several roots is safe and cheap: the match key is the session
/// UUID, which is unique across accounts, so extra roots can only ever add
/// the one true file (or nothing). Multiple hits still fall through to the
/// existing `Ambiguous` handling.
pub(super) fn resolve_claude_transcript_in_roots(
    projects_dirs: &[std::path::PathBuf],
    clone_path: Option<&str>,
    session_id: &str,
) -> TranscriptResolution {
    let synthesized = clone_path.map(|p| synthesized_transcript_path(p, session_id));
    if projects_dirs.is_empty() {
        return TranscriptResolution::Synthesized(
            synthesized.unwrap_or_else(|| synthesized_unknown_clone_path(session_id)),
        );
    }
    let mut matches: Vec<std::path::PathBuf> = Vec::new();
    let mut truncated = false;
    for projects in projects_dirs {
        let (found, hit_cap) = glob_transcript_candidates(projects, session_id);
        truncated |= hit_cap;
        for path in found {
            if matches.len() >= MAX_TRANSCRIPT_CANDIDATES {
                truncated = true;
                break;
            }
            if !matches.contains(&path) {
                matches.push(path);
            }
        }
    }
    match matches.len() {
        0 => TranscriptResolution::Synthesized(
            synthesized.unwrap_or_else(|| synthesized_unknown_clone_path(session_id)),
        ),
        1 => TranscriptResolution::Resolved(matches.remove(0)),
        _ => TranscriptResolution::Ambiguous {
            matches,
            synthesized: synthesized.unwrap_or_else(|| synthesized_unknown_clone_path(session_id)),
            truncated,
        },
    }
}

/// `~/.claude/projects` — Claude Code's per-user transcript root.
/// Returns `None` if the user's home dir isn't resolvable.
#[cfg(test)]
pub(crate) fn default_claude_projects_dir() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("projects"))
}

/// Every `projects` root a Claude session on this host could have been
/// written under (cas-9e81): the default `~/.claude` plus the active
/// `CLAUDE_CONFIG_DIR`, deduplicated — the same set `cas hook` already keeps
/// hooked, so the two cannot drift apart on a two-account install.
pub(crate) fn default_claude_projects_dirs() -> Vec<std::path::PathBuf> {
    claude_projects_dirs_from(
        dirs::home_dir().as_deref(),
        std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(),
    )
}

/// Injectable half of [`default_claude_projects_dirs`].
pub(crate) fn claude_projects_dirs_from(
    home: Option<&std::path::Path>,
    env_config_dir: Option<&str>,
) -> Vec<std::path::PathBuf> {
    cas_runtime::config::known_claude_config_dirs_from(home, env_config_dir)
        .into_iter()
        .map(|dir| dir.join("projects"))
        .collect()
}

/// Harness-appropriate transcript search roots. Claude may legitimately have
/// more than one (see [`default_claude_projects_dirs`]); Codex and Grok have a
/// single root each.
pub(super) fn default_transcript_roots(cli: cas_mux::SupervisorCli) -> Vec<std::path::PathBuf> {
    match cli {
        cas_mux::SupervisorCli::Grok => default_grok_sessions_dir().into_iter().collect(),
        cas_mux::SupervisorCli::Codex => default_codex_sessions_dir().into_iter().collect(),
        cas_mux::SupervisorCli::Claude => default_claude_projects_dirs(),
        cas_mux::SupervisorCli::Agy => cas_pty::agy_state_dir().into_iter().collect(),
        // cas-7296 owns OpenCode transcript roots; shared SQLite is not a transcript.
        cas_mux::SupervisorCli::OpenCode => Vec::new(),
    }
}

/// Return the rollout root for the account a Codex worker was actually
/// launched under.  `worker_account_dir` is durable spawn metadata, whereas
/// this process's `CODEX_HOME` belongs to whichever supervisor/daemon happens
/// to be answering an operator query.  Those are often different accounts.
pub(super) fn codex_sessions_dir_for_worker_account(account_dir: Option<&str>) -> Option<std::path::PathBuf> {
    let account_dir = account_dir?.trim();
    if account_dir.is_empty() {
        return None;
    }
    let expanded = normalized_worker_account_path(account_dir);
    Some(expanded.join("sessions"))
}

/// Harness transcript roots for one registered worker.  Codex is special:
/// each worker may have been spawned under a named `CODEX_HOME`, and querying
/// from a supervisor must not silently substitute the supervisor's account.
/// Claude searches its default roots plus the worker's own account (cas-7b23):
/// the daemon reads that account's transcript for delivery, so `is-wedged`
/// must not report `<unresolved>` for a worker on another account.
pub(super) fn transcript_roots_for_worker(
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> Vec<std::path::PathBuf> {
    if cli == cas_mux::SupervisorCli::Codex {
        return codex_sessions_dir_for_worker_account(account_dir)
            .or_else(default_codex_sessions_dir)
            .into_iter()
            .collect();
    }
    let mut roots = default_transcript_roots(cli);
    if cli == cas_mux::SupervisorCli::Claude {
        let account = account_dir.map(str::trim).filter(|dir| !dir.is_empty());
        if let Some(account) = account {
            let root = normalized_worker_account_path(account).join("projects");
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

/// [`resolve_transcript`] over a set of roots rather than a single one.
///
/// Only Claude actually searches more than one (cas-9e81); Codex and Grok keep
/// their existing single-root resolution byte-for-byte so this change cannot
/// alter their behavior.
pub fn resolve_transcript_in_roots(
    roots: &[std::path::PathBuf],
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    match cli {
        cas_mux::SupervisorCli::Claude => {
            resolve_claude_transcript_in_roots(roots, clone_path, session_id)
        }
        _ => resolve_transcript(
            roots.first().map(std::path::PathBuf::as_path),
            clone_path,
            session_id,
            cli,
        ),
    }
}

/// Placeholder synthesized path used when clone_path metadata is absent.
/// The label explicitly names the missing input so a supervisor reading
/// the output sees *why* the synthesized path is a placeholder (adversarial
/// cas-900b P3: don't conflate clone_path-absent with home_dir-absent).
pub(super) fn synthesized_unknown_clone_path(session_id: &str) -> String {
    format!("~/.claude/projects/<cwd>/{session_id}.jsonl (clone path unknown)")
}

// ---------------------------------------------------------------------------
// cas-058f (EPIC cas-8888 Phase 4): Grok transcript resolution.
//
// xAI Grok Build's on-disk layout is structurally different from Claude's —
// this is net-new resolution logic, not a match-arm addition:
//   Claude: ~/.claude/projects/<escaped-cwd non-alphanumeric→'-'>/<session-id>.jsonl
//   Grok:   ~/.grok/sessions/<URL-encoded-cwd>/<session-uuid>/{
//             updates.jsonl   (authoritative ACP log — the "transcript"),
//             chat_history.jsonl,
//             signals.json    (token/turn counters — a better activity
//                              signal than raw mtime, see classify_worker)
//           }
// `session_id` is a directory component here, not a filename stem, and the
// cwd is URL-encoded rather than collapsed to `-`. `GROK_HOME` overrides the
// base directory (mirrors Grok's own env-var convention). A cwd longer than
// 255 bytes gets a slug+hash directory name instead (with the original cwd
// stashed in a `.cwd` file) — that hash scheme isn't reverse-engineered, so
// long cwds fall back to the un-truncated encoding for the *synthesized*
// (best-guess) path and rely on the glob to find the real directory anyway.
// ---------------------------------------------------------------------------

/// `~/.grok/sessions` — xAI Grok Build's per-user transcript root.
/// `GROK_HOME` overrides the base directory when set; falls back to the
/// user's real home dir. Returns `None` if neither resolves.
pub(crate) fn default_grok_sessions_dir() -> Option<std::path::PathBuf> {
    if let Ok(grok_home) = std::env::var("GROK_HOME") {
        return Some(std::path::PathBuf::from(grok_home).join("sessions"));
    }
    dirs::home_dir().map(|h| h.join(".grok").join("sessions"))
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

/// Reconstruct the legacy Grok transcript path:
/// `~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/updates.jsonl`.
pub(super) fn synthesized_grok_transcript_path(clone_path: &str, session_id: &str) -> String {
    let encoded = urlencoding::encode(clone_path);
    format!("~/.grok/sessions/{encoded}/{session_id}/updates.jsonl")
}

pub(super) fn synthesized_unknown_grok_clone_path(session_id: &str) -> String {
    format!("~/.grok/sessions/<cwd>/{session_id}/updates.jsonl (clone path unknown)")
}

/// Glob `<sessions_dir>/*/<session-uuid>/updates.jsonl` — Grok's session id
/// is a directory component, not a filename stem (unlike Claude's
/// `<session-id>.jsonl`). Same glob-escaping and candidate cap as
/// [`glob_transcript_candidates`], for the same reasons.
pub(super) fn glob_grok_transcript_candidates(
    sessions_dir: &std::path::Path,
    session_id: &str,
) -> (Vec<std::path::PathBuf>, bool) {
    let escaped_session = glob::Pattern::escape(session_id);
    let pattern = format!(
        "{}/*/{}/updates.jsonl",
        sessions_dir.to_string_lossy(),
        escaped_session
    );
    let iter = match glob::glob(&pattern) {
        Ok(it) => it,
        Err(_) => return (Vec::new(), false),
    };
    let mut out = Vec::new();
    let mut truncated = false;
    for result in iter.flatten() {
        if out.len() >= MAX_TRANSCRIPT_CANDIDATES {
            truncated = true;
            break;
        }
        out.push(result);
    }
    (out, truncated)
}

pub(super) fn resolve_grok_transcript(
    sessions_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
) -> TranscriptResolution {
    let synthesized = clone_path.map(|p| synthesized_grok_transcript_path(p, session_id));
    let Some(dir) = sessions_dir else {
        return TranscriptResolution::Synthesized(
            synthesized.unwrap_or_else(|| synthesized_unknown_grok_clone_path(session_id)),
        );
    };
    let (mut matches, truncated) = glob_grok_transcript_candidates(dir, session_id);
    match matches.len() {
        0 => TranscriptResolution::Synthesized(
            synthesized.unwrap_or_else(|| synthesized_unknown_grok_clone_path(session_id)),
        ),
        1 => TranscriptResolution::Resolved(matches.remove(0)),
        _ => TranscriptResolution::Ambiguous {
            matches,
            synthesized: synthesized
                .unwrap_or_else(|| synthesized_unknown_grok_clone_path(session_id)),
            truncated,
        },
    }
}

// ---------------------------------------------------------------------------
// cas-c655: Codex rollout resolution.
//
// Codex does NOT use Claude's `~/.claude/projects/<escaped-cwd>/<session>.jsonl`
// layout. Factory workers get a Cassy session id of the form
// `codex-<name>-<uuid>` (see `PtyConfig::codex`), but on-disk rollouts live at:
//   ~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<rollout-uuid>.jsonl
// with `session_meta.payload.cwd` equal to the worker's clone_path and a
// different rollout UUID than the Cassy session id. Matching is therefore by
// cwd (primary) and by rollout UUID substring in the filename (secondary —
// useful only when the caller already knows the rollout id).
// ---------------------------------------------------------------------------

/// `~/.codex/sessions` — Codex CLI's per-user rollout root.
/// `CODEX_HOME` overrides the base directory when set (mirrors Codex's own
/// env-var convention). Returns `None` if neither resolves.
pub(crate) fn default_codex_sessions_dir() -> Option<std::path::PathBuf> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        return Some(std::path::PathBuf::from(codex_home).join("sessions"));
    }
    dirs::home_dir().map(|h| h.join(".codex").join("sessions"))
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

/// The rollout scanner has three states.  In particular, an unreadable or
/// unresolved rollout is not a recovery: callers retain a previously-open
/// episode until they have affirmative later-turn evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageLimitEvidence {
    Limited { first_evidence: String },
    Recovered,
    Unavailable,
}

pub fn worker_usage_limit_evidence(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> UsageLimitEvidence {
    let cli = worker_cli_from_agent(agent);
    let rollout = worker_transcript_path_for_agent(cas_root, agent);
    codex_rollout_usage_limit_evidence(rollout.as_deref(), cli)
}

/// Account health read from the worker's own transcript.
///
/// The sibling of [`worker_usage_limit_evidence`] for the failure that hides
/// even better than an exhausted account: a harness that cannot authenticate
/// ends its first turn in about a second and then heartbeats forever, so the
/// worker reads as live, assigned and merely slow (cas-8a55).
pub fn worker_auth_failure_evidence(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> crate::factory_auth_health::AuthFailureEvidence {
    auth_failure_evidence_at(
        worker_transcript_path_for_agent(cas_root, agent).as_deref(),
        worker_cli_from_agent(agent),
    )
}

/// GH #1319: account health of a supervisor's own harness, read from its
/// transcript. A logged-out supervisor heartbeats like a healthy one while
/// every turn it is given ends in "Login expired · Please run /login".
pub fn supervisor_auth_failure_evidence(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> crate::factory_auth_health::AuthFailureEvidence {
    let cli = supervisor_cli_from_agent(agent);
    let project = agent
        .metadata
        .get("clone_path")
        .filter(|path| !path.trim().is_empty())
        .cloned()
        .or_else(|| cas_root.parent().map(|path| path.to_string_lossy().into_owned()));
    let transcript = resolve_worker_transcript_path_for_account(
        project.as_deref(),
        agent.cc_session_id.as_deref().unwrap_or(&agent.id),
        cli,
        agent.metadata.get("supervisor_account_dir").map(String::as_str),
    );
    // cas-2db0: this runs on every presence heartbeat. Re-read the tail only
    // when the transcript's mtime or size moved since the last beat.
    type Seen = (std::time::SystemTime, u64, crate::factory_auth_health::AuthFailureEvidence);
    static SCANS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Seen>>,
    > = std::sync::LazyLock::new(Default::default);
    let Some(path) = transcript else {
        return auth_failure_evidence_at(None, cli);
    };
    let stamp = std::fs::metadata(&path)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    if let Some((modified, len)) = stamp
        && let Some((seen_modified, seen_len, evidence)) =
            SCANS.lock().ok().and_then(|scans| scans.get(&path).cloned())
        && (seen_modified, seen_len) == (modified, len)
    {
        return evidence;
    }
    let evidence = auth_failure_evidence_at(Some(&path), cli);
    if let (Some((modified, len)), Ok(mut scans)) = (stamp, SCANS.lock()) {
        // cas-ceeb: one entry per supervisor transcript this process has
        // seen; a session churn past the bound starts the cache afresh.
        const MAX_SCANS: usize = 64;
        if scans.len() >= MAX_SCANS && !scans.contains_key(&path) {
            scans.clear();
        }
        scans.insert(path, (modified, len, evidence.clone()));
    }
    evidence
}

pub(super) fn auth_failure_evidence_at(
    transcript: Option<&std::path::Path>,
    cli: cas_mux::SupervisorCli,
) -> crate::factory_auth_health::AuthFailureEvidence {
    use crate::factory_auth_health::AuthFailureEvidence;
    let Some(tail) = transcript.and_then(read_transcript_tail) else {
        return AuthFailureEvidence::Unavailable;
    };
    match cli {
        cas_mux::SupervisorCli::Codex => {
            crate::factory_auth_health::codex_rollout_auth_failure(&tail)
        }
        cas_mux::SupervisorCli::Claude => {
            crate::factory_auth_health::claude_transcript_auth_failure(&tail)
        }
        cas_mux::SupervisorCli::Agy => {
            crate::factory_auth_health::agy_transcript_auth_failure(&tail)
        }
        // Harnesses without a transcript reader must not be reported as
        // failing on evidence nobody collected.
        _ => AuthFailureEvidence::Unavailable,
    }
}

/// The account directory a worker was actually spawned against, which is what
/// a remedy has to name on a host running several of them.
/// Account selectors share the backend's tilde expansion; canonical paths
/// also make symlink aliases compare as the same subscription directory.
pub(super) fn normalized_worker_account_path(raw: &str) -> std::path::PathBuf {
    let path = std::path::PathBuf::from(cas_pty::expand_codex_home(raw));
    path.canonicalize().unwrap_or(path)
}

pub fn worker_account_dir(agent: &cas_types::Agent) -> Option<String> {
    agent
        .metadata
        .get("worker_account_dir")
        .map(|dir| dir.trim().to_string())
        .filter(|dir| !dir.is_empty())
}

/// Bounded tail read shared by the transcript scanners. A transcript can grow
/// without limit; the terminal records that matter are always at its end.
pub(super) fn read_transcript_tail(path: &std::path::Path) -> Option<String> {
    super::super::worker_liveness::read_jsonl_tail(path, 256 * 1024).map(|(_, tail)| tail)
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

pub(super) fn codex_rollout_usage_limit_evidence(
    rollout: Option<&std::path::Path>,
    cli: cas_mux::SupervisorCli,
) -> UsageLimitEvidence {
    if !matches!(
        cli,
        cas_mux::SupervisorCli::Codex
            | cas_mux::SupervisorCli::Claude
            | cas_mux::SupervisorCli::Agy
    ) {
        return UsageLimitEvidence::Recovered;
    }
    let Some(rollout) = rollout else {
        return UsageLimitEvidence::Unavailable;
    };
    // cas-b76b: the shared bounded reader survives a mid-character seek.
    let Some((start, tail)) = super::super::worker_liveness::read_jsonl_tail(rollout, 256 * 1024) else {
        return UsageLimitEvidence::Unavailable;
    };
    // Rollouts are append-only JSONL.  A limit line that is followed by a
    // successful terminal turn is historical rollout text, not a live outage.
    // Keep the record timestamp as the durable episode identity used by daemon
    // restarts and retry keys. A legacy record without one falls back to
    // `tail-<window start + line index>`: a position within the read window,
    // not a byte offset, counting from the first whole line after the cut.
    let mut latest_terminal = None;
    for (line_index, line) in tail.lines().enumerate() {
        // Read only harness records. A user quoting a limit is not an outage.
        let record = serde_json::from_str::<serde_json::Value>(line).ok();
        let (limited, completed) = match cli {
            cas_mux::SupervisorCli::Claude => {
                let assistant = record.as_ref().and_then(|r| r.get("type")).and_then(|v| v.as_str()) == Some("assistant");
                let api_error = record.as_ref().and_then(|r| r.get("isApiErrorMessage")).and_then(|v| v.as_bool()) == Some(true);
                let text = line.to_ascii_lowercase();
                (assistant && api_error && (text.contains("you've hit your limit") || text.contains("you've hit your usage limit")
                    || record.as_ref().and_then(|r| r.get("error")).and_then(|v| v.as_str()) == Some("rate_limit")), assistant && !api_error)
            }
            cas_mux::SupervisorCli::Agy => {
                let limited = record
                    .as_ref()
                    .and_then(crate::factory_auth_health::agy_error_record_text)
                    .is_some_and(|text| agy_text_is_usage_limit(&text));
                let completed = record
                    .as_ref()
                    .is_some_and(crate::factory_auth_health::agy_is_healthy_response);
                (limited, completed)
            }
            _ => (
                line.contains("You've hit your usage limit")
                    && (line.contains("\"has_credits\":false") || line.contains("\"has_credits\": false")),
                line.contains("\"type\":\"task_complete\"") || line.contains("\"type\": \"task_complete\""),
            ),
        };
        if limited {
            let timestamp = record
                .as_ref()
                .and_then(|value| {
                    value
                        .get("timestamp")
                        .or_else(|| value.get("created_at"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| format!("tail-{}", start + line_index as u64));
            if !matches!(latest_terminal, Some(UsageLimitEvidence::Limited { .. })) {
                latest_terminal = Some(UsageLimitEvidence::Limited { first_evidence: timestamp });
            }
        } else if completed {
            latest_terminal = Some(UsageLimitEvidence::Recovered);
        }
    }
    latest_terminal.unwrap_or(UsageLimitEvidence::Recovered)
}

fn agy_text_is_usage_limit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "resource_exhausted",
        "resource exhausted",
        "quota exceeded",
        "quota exhausted",
        "out of quota",
        "insufficient quota",
        "quota limit",
        "weekly limit",
        "five hour limit",
        "5-hour limit",
        "usage limit reached",
        "usage_limit_reached",
        "rate limit exceeded",
        "you've hit your limit",
        "you've hit your usage limit",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

pub(super) fn synthesized_codex_transcript_path(clone_path: &str, session_id: &str) -> String {
    format!(
        "~/.codex/sessions/<YYYY/MM/DD>/rollout-*-*.jsonl (cwd={clone_path}; cas_session={session_id})"
    )
}

pub(super) fn synthesized_unknown_codex_clone_path(session_id: &str) -> String {
    format!(
        "~/.codex/sessions/<YYYY/MM/DD>/rollout-*-*.jsonl (clone path unknown; cas_session={session_id})"
    )
}

#[derive(Debug, Default, Clone)]
pub(super) struct CodexRolloutMetadata {
    pub(super) cwd: Option<String>,
    pub(super) originator: Option<String>,
    pub(super) source: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CodexRolloutKind {
    InteractiveCli,
    Exec,
    /// A native `spawn_agent` child: same cwd and originator as its parent,
    /// with the parent's history (and its envelopes) forked in (cas-cf2a).
    Subagent,
    Other,
}

impl CodexRolloutMetadata {
    pub(super) fn kind(&self) -> CodexRolloutKind {
        // `source` is Codex's serialized SessionSource enum and is the
        // strongest signal. `originator` covers older rollouts where source
        // was absent and independently confirms today's cli/exec values.
        match self.source.as_deref() {
            Some(source) if source.eq_ignore_ascii_case("exec") => CodexRolloutKind::Exec,
            Some(source) if source.eq_ignore_ascii_case("subagent") => CodexRolloutKind::Subagent,
            Some(source) if source.eq_ignore_ascii_case("cli") => CodexRolloutKind::InteractiveCli,
            _ => match self.originator.as_deref() {
                Some(originator)
                    if originator.eq_ignore_ascii_case("codex_exec")
                        || originator.eq_ignore_ascii_case("codex-exec") =>
                {
                    CodexRolloutKind::Exec
                }
                Some(originator)
                    if originator.eq_ignore_ascii_case("codex-tui")
                        || originator.eq_ignore_ascii_case("codex_cli")
                        || originator.eq_ignore_ascii_case("codex-cli") =>
                {
                    CodexRolloutKind::InteractiveCli
                }
                _ => CodexRolloutKind::Other,
            },
        }
    }
}

/// Read the first Codex JSONL line's session metadata. Returns defaults on
/// parse/IO failure so callers can conservatively treat it as an unknown
/// rollout rather than an exec child.
///
/// Codex writes that line once, so a complete line is remembered per path and
/// the transcript resolvers never reopen a known rollout.
pub(super) fn codex_rollout_metadata(path: &std::path::Path) -> CodexRolloutMetadata {
    static KNOWN: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, CodexRolloutMetadata>>,
    > = std::sync::LazyLock::new(Default::default);
    if let Some(known) = KNOWN.lock().ok().and_then(|known| known.get(path).cloned()) {
        return known;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return CodexRolloutMetadata::default();
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    if std::io::BufRead::read_line(&mut reader, &mut line).is_err() {
        return CodexRolloutMetadata::default();
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return CodexRolloutMetadata::default();
    };
    // Be tolerant of missing/mismatched type — still try payload.cwd.
    let payload = value.get("payload");
    let metadata = CodexRolloutMetadata {
        cwd: payload
            .and_then(|p| p.get("cwd"))
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        originator: payload
            .and_then(|p| p.get("originator"))
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        // Unit variants serialize as a string, data variants as a one-key
        // object such as `{"subagent": {"thread_spawn": …}}`.
        source: payload
            .and_then(|p| p.get("source"))
            .and_then(|value| value.as_str().or_else(|| value.as_object()?.keys().next().map(String::as_str)))
            .map(str::to_owned),
    };
    if line.ends_with('\n') && let Ok(mut known) = KNOWN.lock() {
        if known.len() >= MAX_KNOWN_CODEX_ROLLOUTS {
            known.clear();
        }
        known.insert(path.to_path_buf(), metadata.clone());
    }
    metadata
}

pub(super) const MAX_KNOWN_CODEX_ROLLOUTS: usize = 4_096;

/// Scan budget for `**/rollout-*.jsonl` under the sessions root. Codex hosts
/// accumulate hundreds of historical rollouts; matching by cwd only needs
/// recent ones, so we mtime-sort and cap the walk (cas-c655 / cas-900b cap
/// spirit).
pub(super) const MAX_CODEX_ROLLOUT_SCAN: usize = 200;

pub(super) const WORKER_TRANSCRIPT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
pub(super) const MAX_WORKER_TRANSCRIPT_CACHE_ENTRIES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct WorkerTranscriptCacheKey {
    pub(super) cli: &'static str,
    // cas-9e81: the full search-root set, not a single dir — Claude now
    // resolves across every known config dir's `projects` root.
    pub(super) base_dirs: Vec<std::path::PathBuf>,
    pub(super) clone_path: Option<String>,
    pub(super) session_id: String,
}

#[derive(Debug, Clone)]
pub(super) struct WorkerTranscriptCacheEntry {
    pub(super) resolved_at: std::time::Instant,
    pub(super) resolution: TranscriptResolution,
}

pub(super) fn worker_transcript_cache() -> &'static std::sync::Mutex<
    std::collections::HashMap<WorkerTranscriptCacheKey, WorkerTranscriptCacheEntry>,
> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<WorkerTranscriptCacheKey, WorkerTranscriptCacheEntry>,
        >,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Age one session's cached resolutions past the TTL, as the clock would.
#[cfg(test)]
pub(crate) fn expire_worker_transcript_resolution(session_id: &str) {
    for (key, entry) in worker_transcript_cache().lock().unwrap().iter_mut() {
        if key.session_id == session_id {
            entry.resolved_at = std::time::Instant::now() - WORKER_TRANSCRIPT_CACHE_TTL;
        }
    }
}

/// A sessions tree as of its last listing: each settled directory's
/// modification time and subdirectories, and the newest rollouts found.
#[derive(Default)]
pub(super) struct CodexRolloutIndex {
    pub(super) listed_at: Option<std::time::Instant>,
    pub(super) dirs: std::collections::HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<std::path::PathBuf>)>,
    pub(super) newest: Vec<std::path::PathBuf>,
}

/// The whole tree is listed again this often, so an old rollout that Codex
/// appends to again rejoins the newest set.
pub(super) const CODEX_ROLLOUT_RELIST: std::time::Duration = std::time::Duration::from_secs(60);
/// A directory time younger than this may still absorb a later write on a
/// filesystem with coarse timestamps, so such a directory is listed again.
pub(super) const CODEX_ROLLOUT_DIR_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

impl CodexRolloutIndex {
    /// List only directories whose time moved; new rollouts land in a new
    /// file or directory, which moves the parent's time.
    pub(super) fn visit(&mut self, dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(modified) = std::fs::metadata(dir).and_then(|metadata| metadata.modified()) else {
            self.dirs.remove(dir);
            return;
        };
        if let Some((listed, subdirs)) = self.dirs.get(dir)
            && *listed == modified
        {
            for subdir in subdirs.clone() {
                self.visit(&subdir, found);
            }
            return;
        }
        let mut subdirs = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                self.visit(&path, found);
                subdirs.push(path);
            } else if path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                name.starts_with("rollout-") && name.ends_with(".jsonl")
            }) {
                found.push(path);
            }
        }
        if modified.elapsed().is_ok_and(|age| age >= CODEX_ROLLOUT_DIR_SETTLE) {
            self.dirs.insert(dir.to_path_buf(), (modified, subdirs));
        } else {
            self.dirs.remove(dir);
        }
    }
}

/// Collect recent rollout paths under `sessions_dir`, newest mtime first.
///
/// Callers poll this for every worker. Between full listings only changed
/// directories are read and only the retained rollouts are stat'ed again.
pub(super) fn collect_codex_rollouts(sessions_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    static INDEXES: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, CodexRolloutIndex>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut indexes = INDEXES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = indexes.entry(sessions_dir.to_path_buf()).or_default();
    if index.listed_at.is_none_or(|at| at.elapsed() >= CODEX_ROLLOUT_RELIST) {
        *index = CodexRolloutIndex { listed_at: Some(std::time::Instant::now()), ..Default::default() };
    }
    let mut candidates = std::mem::take(&mut index.newest);
    index.visit(sessions_dir, &mut candidates);
    candidates.sort_unstable();
    candidates.dedup();
    let mut dated: Vec<_> = candidates
        .into_iter()
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    dated.sort_unstable_by(|left, right| right.cmp(left));
    dated.truncate(MAX_CODEX_ROLLOUT_SCAN);
    index.newest = dated.into_iter().map(|(_, path)| path).collect();
    index.newest.clone()
}

/// Whether `path`'s filename contains `session_id` (rollout UUID match).
pub(super) fn codex_rollout_filename_matches_session(path: &std::path::Path, session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.contains(session_id))
}

pub(super) fn resolve_codex_transcript(
    sessions_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
) -> TranscriptResolution {
    let synthesized = clone_path
        .map(|p| synthesized_codex_transcript_path(p, session_id))
        .unwrap_or_else(|| synthesized_unknown_codex_clone_path(session_id));
    let Some(dir) = sessions_dir else {
        return TranscriptResolution::Synthesized(synthesized);
    };
    let candidates = collect_codex_rollouts(dir);
    let mut id_matches = Vec::new();
    let mut cli_matches = Vec::new();
    let mut fallback_matches = Vec::new();
    let mut truncated = false;
    for path in candidates {
        let metadata = codex_rollout_metadata(&path);
        let cwd_hit = clone_path
            .map(|cwd| metadata.cwd.as_deref() == Some(cwd))
            .unwrap_or(false);
        let id_hit = codex_rollout_filename_matches_session(&path, session_id);
        if id_hit {
            if id_matches.len() >= MAX_TRANSCRIPT_CANDIDATES {
                truncated = true;
                continue;
            }
            id_matches.push(path);
            continue;
        }
        if !cwd_hit {
            continue;
        }
        let destination = match metadata.kind() {
            CodexRolloutKind::InteractiveCli => &mut cli_matches,
            CodexRolloutKind::Exec | CodexRolloutKind::Subagent => continue,
            CodexRolloutKind::Other => &mut fallback_matches,
        };
        if destination.len() >= MAX_TRANSCRIPT_CANDIDATES {
            truncated = true;
            continue;
        }
        destination.push(path);
    }

    match id_matches.len() {
        1 => return TranscriptResolution::Resolved(id_matches.remove(0)),
        2.. => {
            return TranscriptResolution::Ambiguous {
                matches: id_matches,
                synthesized,
                truncated,
            };
        }
        0 => {}
    }

    // `collect_codex_rollouts` is newest-first. Choose freshness only after
    // excluding exec children, never across the raw cwd match set.
    if let Some(path) = cli_matches.into_iter().next() {
        return TranscriptResolution::Resolved(path);
    }
    if let Some(path) = fallback_matches.into_iter().next() {
        return TranscriptResolution::Resolved(path);
    }
    TranscriptResolution::Synthesized(synthesized)
}

pub(super) fn worker_status_codex_path_from_resolution(
    resolution: TranscriptResolution,
) -> Option<std::path::PathBuf> {
    match resolution {
        TranscriptResolution::Resolved(path) => Some(path),
        TranscriptResolution::Synthesized(_) | TranscriptResolution::Ambiguous { .. } => None,
    }
}

/// Pick the concrete evidence path from a transcript resolution.
///
/// This preserves `cas factory is-wedged`'s historical ambiguity behavior.
/// `worker_status` uses a stricter Resolved-only selector below. The Codex
/// resolver now disambiguates normal cli+exec cwd collisions before either
/// selector sees them, but exact-ID collisions can still be Ambiguous.
pub fn transcript_path_from_resolution(
    resolution: TranscriptResolution,
) -> Option<std::path::PathBuf> {
    match resolution {
        TranscriptResolution::Resolved(path) => Some(path),
        TranscriptResolution::Ambiguous { mut matches, .. } => {
            matches.sort_by_key(|path| {
                std::fs::metadata(path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
            });
            matches.pop()
        }
        TranscriptResolution::Synthesized(_) => None,
    }
}

/// Resolve a live worker's real transcript/rollout path using the same
/// harness-aware resolver as `cas factory is-wedged`.
#[cfg(test)]
pub(crate) fn resolve_worker_transcript_path(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    resolve_worker_transcript_path_for_account(clone_path, session_id, cli, None)
}

/// Account-aware form of [`resolve_worker_transcript_path`].  Callers that
/// have the agent row (is-wedged, debug, and worker_status) must use this so a
/// named Codex account resolves its own rollout tree.
pub fn resolve_worker_transcript_path_for_account(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> Option<std::path::PathBuf> {
    // cas-9e81: search every root this harness could have written under, not
    // just the default one. On a two-account factory the single-root lookup
    // returned None for every pane on the non-default `CLAUDE_CONFIG_DIR`, and
    // the daemon's wake gate treats an unresolvable transcript as evidence of
    // an in-flight tool call — a permanent, silent refusal to wake.
    transcript_path_from_resolution(resolve_transcript_in_roots(
        &transcript_roots_for_worker(cli, account_dir),
        clone_path,
        session_id,
        cli,
    ))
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

/// Find a pane's own rollout (never exec or a native subagent child) in this
/// Codex account that passes the caller's identity check. A recorded turn ID
/// is enough to resolve historical replay even when the original checkout is
/// gone or the store has been copied.
pub fn resolve_codex_mirror_transcript(
    clone_path: Option<&str>,
    account_dir: Option<&str>,
    accepts: &dyn Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    let roots = transcript_roots_for_worker(cas_mux::SupervisorCli::Codex, account_dir);
    collect_codex_rollouts(roots.first()?).into_iter().find(|path| {
        let metadata = codex_rollout_metadata(path);
        clone_path.is_none_or(|cwd| metadata.cwd.as_deref() == Some(cwd))
            && !matches!(metadata.kind(), CodexRolloutKind::Exec | CodexRolloutKind::Subagent)
            && accepts(path)
    })
}

/// Resolve the activity/context path for `worker_status`.
///
/// Codex is the cas-fa69 fix: use the existing cli-aware resolver so a real
/// rollout is reachable. Grok is the cas-a9ea follow-up: its
/// directory-per-session layout must use the same harness-aware resolver as
/// `cas factory is-wedged`, otherwise this function stats a synthesized Claude
/// path and returns `None` while the wedged classifier finds `updates.jsonl`.
/// Claude alone retains the historical single-stat fast path.
#[cfg(test)]
pub(super) fn worker_status_transcript_path(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    worker_status_transcript_path_for_account(clone_path, session_id, cli, None)
}

pub(super) fn worker_status_transcript_path_for_account(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> Option<std::path::PathBuf> {
    match cli {
        cas_mux::SupervisorCli::Codex
        | cas_mux::SupervisorCli::Grok
        | cas_mux::SupervisorCli::Agy => {
            let cached = worker_status_cached_transcript_resolution_for_account(
                clone_path,
                session_id,
                cli,
                account_dir,
            );
            worker_status_path_from_resolution(cached.resolution, cli)
        }
        cas_mux::SupervisorCli::Claude => match account_dir {
            Some(account) => {
                let path = normalized_worker_account_path(account).join("projects")
                    .join(escaped_project_slug(clone_path?)).join(format!("{session_id}.jsonl"));
                path.is_file().then_some(path)
            }
            None => transcript_path_fast(clone_path, session_id),
        },
        // cas-7296 owns OpenCode worker-status session mapping.
        cas_mux::SupervisorCli::OpenCode => None,
    }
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

#[derive(Debug, Clone)]
pub(super) struct WorkerStatusTranscriptResolution {
    pub(super) resolution: TranscriptResolution,
    pub(super) base_dir_resolved: bool,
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
