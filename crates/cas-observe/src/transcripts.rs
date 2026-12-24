//! Worker transcript resolution (Claude, Codex, Grok, agy) and usage-limit evidence.

use cas_factory_ops::worker_cli::worker_cli_from_agent;

use crate::factory_context_reset::claude_project_slug as escaped_project_slug;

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
pub fn synthesized_transcript_path(clone_path: &str, session_id: &str) -> String {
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
pub const MAX_TRANSCRIPT_CANDIDATES: usize = 50;

/// Glob `<projects_dir>/*/<session-id>.jsonl` and return up to
/// `MAX_TRANSCRIPT_CANDIDATES` matches plus a `truncated` flag.
///
/// - `session_id` is glob-escaped before interpolation (adversarial
///   cas-900b P1): an agent that registers with a malicious
///   `session_id = "*"` must not broaden the search and leak every
///   transcript on the host into `worker_status` output.
/// - Malformed glob patterns and I/O errors collapse to an empty vec;
///   the caller's fallback path preserves supervisor agency.
pub fn glob_transcript_candidates(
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
pub fn resolve_transcript(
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
        // OpenCode's transcript is under the Cassy root, which this search does
        // not know: see `session_transcript_path`.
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

pub fn resolve_claude_transcript(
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
pub fn resolve_claude_transcript_in_roots(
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

/// Every `projects` root a Claude session on this host could have been
/// written under (cas-9e81): the default `~/.claude` plus the active
/// `CLAUDE_CONFIG_DIR`, deduplicated — the same set `cas hook` already keeps
/// hooked, so the two cannot drift apart on a two-account install.
pub fn default_claude_projects_dirs() -> Vec<std::path::PathBuf> {
    claude_projects_dirs_from(
        dirs::home_dir().as_deref(),
        std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(),
    )
}

/// Injectable half of [`default_claude_projects_dirs`].
pub fn claude_projects_dirs_from(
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
pub fn default_transcript_roots(cli: cas_mux::SupervisorCli) -> Vec<std::path::PathBuf> {
    match cli {
        cas_mux::SupervisorCli::Grok => default_grok_sessions_dir().into_iter().collect(),
        cas_mux::SupervisorCli::Codex => default_codex_sessions_dir().into_iter().collect(),
        cas_mux::SupervisorCli::Claude => default_claude_projects_dirs(),
        cas_mux::SupervisorCli::Agy => cas_pty::agy_state_dir().into_iter().collect(),
        cas_mux::SupervisorCli::OpenCode => Vec::new(),
    }
}

/// Return the rollout root for the account a Codex worker was actually
/// launched under.  `worker_account_dir` is durable spawn metadata, whereas
/// this process's `CODEX_HOME` belongs to whichever supervisor/daemon happens
/// to be answering an operator query.  Those are often different accounts.
pub fn codex_sessions_dir_for_worker_account(account_dir: Option<&str>) -> Option<std::path::PathBuf> {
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
pub fn transcript_roots_for_worker(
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
pub fn synthesized_unknown_clone_path(session_id: &str) -> String {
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
pub fn default_grok_sessions_dir() -> Option<std::path::PathBuf> {
    if let Ok(grok_home) = std::env::var("GROK_HOME") {
        return Some(std::path::PathBuf::from(grok_home).join("sessions"));
    }
    dirs::home_dir().map(|h| h.join(".grok").join("sessions"))
}

/// Reconstruct the legacy Grok transcript path:
/// `~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/updates.jsonl`.
pub fn synthesized_grok_transcript_path(clone_path: &str, session_id: &str) -> String {
    let encoded = urlencoding::encode(clone_path);
    format!("~/.grok/sessions/{encoded}/{session_id}/updates.jsonl")
}

pub fn synthesized_unknown_grok_clone_path(session_id: &str) -> String {
    format!("~/.grok/sessions/<cwd>/{session_id}/updates.jsonl (clone path unknown)")
}

/// Glob `<sessions_dir>/*/<session-uuid>/updates.jsonl` — Grok's session id
/// is a directory component, not a filename stem (unlike Claude's
/// `<session-id>.jsonl`). Same glob-escaping and candidate cap as
/// [`glob_transcript_candidates`], for the same reasons.
pub fn glob_grok_transcript_candidates(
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

pub fn resolve_grok_transcript(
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
pub fn default_codex_sessions_dir() -> Option<std::path::PathBuf> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        return Some(std::path::PathBuf::from(codex_home).join("sessions"));
    }
    dirs::home_dir().map(|h| h.join(".codex").join("sessions"))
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

/// The account directory a worker was actually spawned against, which is what
/// a remedy has to name on a host running several of them.
/// Account selectors share the backend's tilde expansion; canonical paths
/// also make symlink aliases compare as the same subscription directory.
pub fn normalized_worker_account_path(raw: &str) -> std::path::PathBuf {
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

pub fn codex_rollout_usage_limit_evidence(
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
    let Some((start, tail)) = super::worker_liveness::read_jsonl_tail(rollout, 256 * 1024) else {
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

pub fn synthesized_codex_transcript_path(clone_path: &str, session_id: &str) -> String {
    format!(
        "~/.codex/sessions/<YYYY/MM/DD>/rollout-*-*.jsonl (cwd={clone_path}; cas_session={session_id})"
    )
}

pub fn synthesized_unknown_codex_clone_path(session_id: &str) -> String {
    format!(
        "~/.codex/sessions/<YYYY/MM/DD>/rollout-*-*.jsonl (clone path unknown; cas_session={session_id})"
    )
}

#[derive(Debug, Default, Clone)]
pub struct CodexRolloutMetadata {
    pub cwd: Option<String>,
    pub originator: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodexRolloutKind {
    InteractiveCli,
    Exec,
    /// A native `spawn_agent` child: same cwd and originator as its parent,
    /// with the parent's history (and its envelopes) forked in (cas-cf2a).
    Subagent,
    Other,
}

impl CodexRolloutMetadata {
    pub fn kind(&self) -> CodexRolloutKind {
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
pub fn codex_rollout_metadata(path: &std::path::Path) -> CodexRolloutMetadata {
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

pub const MAX_KNOWN_CODEX_ROLLOUTS: usize = 4_096;

/// Scan budget for `**/rollout-*.jsonl` under the sessions root. Codex hosts
/// accumulate hundreds of historical rollouts; matching by cwd only needs
/// recent ones, so we mtime-sort and cap the walk (cas-c655 / cas-900b cap
/// spirit).
pub const MAX_CODEX_ROLLOUT_SCAN: usize = 200;

pub const WORKER_TRANSCRIPT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

pub const MAX_WORKER_TRANSCRIPT_CACHE_ENTRIES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkerTranscriptCacheKey {
    pub cli: &'static str,
    // cas-9e81: the full search-root set, not a single dir — Claude now
    // resolves across every known config dir's `projects` root.
    pub base_dirs: Vec<std::path::PathBuf>,
    pub clone_path: Option<String>,
    pub session_id: String,
}

#[derive(Debug, Clone)]
pub struct WorkerTranscriptCacheEntry {
    pub resolved_at: std::time::Instant,
    pub resolution: TranscriptResolution,
}

pub fn worker_transcript_cache() -> &'static std::sync::Mutex<
    std::collections::HashMap<WorkerTranscriptCacheKey, WorkerTranscriptCacheEntry>,
> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<WorkerTranscriptCacheKey, WorkerTranscriptCacheEntry>,
        >,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// A sessions tree as of its last listing: each settled directory's
/// modification time and subdirectories, and the newest rollouts found.
#[derive(Default)]
pub struct CodexRolloutIndex {
    pub listed_at: Option<std::time::Instant>,
    pub dirs: std::collections::HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<std::path::PathBuf>)>,
    pub newest: Vec<std::path::PathBuf>,
}

/// The whole tree is listed again this often, so an old rollout that Codex
/// appends to again rejoins the newest set.
pub const CODEX_ROLLOUT_RELIST: std::time::Duration = std::time::Duration::from_secs(60);

/// A directory time younger than this may still absorb a later write on a
/// filesystem with coarse timestamps, so such a directory is listed again.
pub const CODEX_ROLLOUT_DIR_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

impl CodexRolloutIndex {
    /// List only directories whose time moved; new rollouts land in a new
    /// file or directory, which moves the parent's time.
    pub fn visit(&mut self, dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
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
pub fn collect_codex_rollouts(sessions_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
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
pub fn codex_rollout_filename_matches_session(path: &std::path::Path, session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.contains(session_id))
}

pub fn resolve_codex_transcript(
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

pub fn worker_status_codex_path_from_resolution(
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

/// The transcript of any session under `cas_root`. OpenCode's is kept there;
/// every other harness keeps its own under its account.
pub fn session_transcript_path(
    cas_root: &std::path::Path,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> Option<std::path::PathBuf> {
    if cli == cas_mux::SupervisorCli::OpenCode {
        return crate::opencode_liveness::transcript_path(cas_root, session_id);
    }
    resolve_worker_transcript_path_for_account(clone_path, session_id, cli, account_dir)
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

pub fn worker_status_transcript_path_for_account(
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
        cas_mux::SupervisorCli::OpenCode => None,
    }
}

#[derive(Debug, Clone)]
pub struct WorkerStatusTranscriptResolution {
    pub resolution: TranscriptResolution,
    pub base_dir_resolved: bool,
}

pub fn worker_status_cached_transcript_resolution_for_account(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> WorkerStatusTranscriptResolution {
    // cas-9e81: same multi-root search as `resolve_worker_transcript_path`, so
    // `worker_status` and the daemon's wake gate cannot disagree about whether
    // a worker has a readable transcript.
    let roots = transcript_roots_for_worker(cli, account_dir);
    WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in_roots(
            &roots, clone_path, session_id, cli,
        ),
        base_dir_resolved: !roots.is_empty(),
    }
}

pub fn worker_status_path_from_resolution(
    resolution: TranscriptResolution,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    match cli {
        // Codex worker_status accepts only a resolved real rollout.
        // Synthesized paths are not evidence (cas-de95), and any residual
        // Ambiguous result remains unresolved rather than inventing an age.
        cas_mux::SupervisorCli::Codex => worker_status_codex_path_from_resolution(resolution),
        // Keep Grok aligned with is-wedged's historical ambiguity selection.
        cas_mux::SupervisorCli::Grok => transcript_path_from_resolution(resolution),
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Agy => {
            transcript_path_from_resolution(resolution)
        }
        cas_mux::SupervisorCli::OpenCode => None,
    }
}

/// Multi-root form of [`worker_status_cached_transcript_resolution_in`]
/// (cas-9e81). The cache key covers the whole root set, so a single-root and a
/// multi-root lookup for the same session can never alias.
pub fn worker_status_cached_transcript_resolution_in_roots(
    roots: &[std::path::PathBuf],
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    let key = WorkerTranscriptCacheKey {
        cli: cli.backend().name(),
        base_dirs: roots.to_vec(),
        clone_path: clone_path.map(str::to_owned),
        session_id: session_id.to_owned(),
    };
    if let Ok(cache) = worker_transcript_cache().lock()
        && let Some(entry) = cache.get(&key)
        && entry.resolved_at.elapsed() < WORKER_TRANSCRIPT_CACHE_TTL
    {
        return entry.resolution.clone();
    }

    let resolution = resolve_transcript_in_roots(roots, clone_path, session_id, cli);
    if let Ok(mut cache) = worker_transcript_cache().lock() {
        cache.retain(|_, entry| entry.resolved_at.elapsed() < WORKER_TRANSCRIPT_CACHE_TTL);
        if cache.len() >= MAX_WORKER_TRANSCRIPT_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(
            key,
            WorkerTranscriptCacheEntry {
                resolved_at: std::time::Instant::now(),
                resolution: resolution.clone(),
            },
        );
    }
    resolution
}

/// Historical live-worker path lookup used by Claude reporting.
///
/// Reconstructs the Claude-layout path from `clone_path` + `session_id` and
/// checks it with one `stat(2)`. Grok cannot use this path because its
/// transcript is `~/.grok/sessions/<encoded-cwd>/<session>/updates.jsonl`.
pub fn transcript_path_fast(clone_path: Option<&str>, session_id: &str) -> Option<std::path::PathBuf> {
    // cas-9e81: `synthesized_transcript_path` hardcodes `~/.claude/projects`,
    // so this stat missed every session written under a non-default
    // `CLAUDE_CONFIG_DIR`. Stat the same slug under each known projects root.
    let home = dirs::home_dir();
    let clone = clone_path?;
    let slug = escaped_project_slug(clone);
    let file = format!("{session_id}.jsonl");
    default_claude_projects_dirs()
        .into_iter()
        .map(|projects| projects.join(&slug).join(&file))
        .find(|path| path.exists())
        .or_else(|| transcript_path_fast_in(home.as_deref()?, clone_path, session_id))
}

pub fn transcript_path_fast_in(
    home: &std::path::Path,
    clone_path: Option<&str>,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    let clone = clone_path?;
    let synthesized = synthesized_transcript_path(clone, session_id);
    let relative = synthesized.strip_prefix("~/")?;
    let real = home.join(relative);
    if real.exists() { Some(real) } else { None }
}

/// cas-f53c: shared resolution for worker clone/worktree path used by both
/// `worker_status` and `sync_all_workers`.
///
/// Priority when a path exists on disk:
/// 1. `agent.metadata["clone_path"]` if present and exists
/// 2. Convention path `{cas_root}/worktrees/{worker_name}` if it exists
///
/// When nothing is on disk, returns `NotOnDisk` with the best candidate path
/// for messaging (metadata if set, else convention). Sync treats that as a
/// **retryable** skip (registration/provisioning lag), not a success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerClonePathResolve {
    /// Worktree path exists and is ready for git ops / status.
    Ready(std::path::PathBuf),
    /// No worktree on disk at metadata or convention path.
    NotOnDisk {
        candidate: std::path::PathBuf,
        /// True when `clone_path` metadata was set (even if the path is missing).
        had_metadata: bool,
    },
}

pub fn resolve_worker_clone_path(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> WorkerClonePathResolve {
    let metadata_path = agent
        .metadata
        .get("clone_path")
        .map(|s| std::path::PathBuf::from(s));
    let convention_path = cas_runtime::config::worktree_root_for_cas_root(cas_root).join(&agent.name);

    if let Some(ref meta) = metadata_path {
        if meta.exists() {
            return WorkerClonePathResolve::Ready(meta.clone());
        }
    }
    if convention_path.exists() {
        return WorkerClonePathResolve::Ready(convention_path);
    }

    WorkerClonePathResolve::NotOnDisk {
        candidate: metadata_path.unwrap_or(convention_path),
        had_metadata: agent.metadata.contains_key("clone_path"),
    }
}

/// Resolve a registered worker's concrete harness artifact using the same
/// clone-path fallback and harness-aware resolver as `worker_status`.
///
/// Factory agent rows created before clone-path metadata was persisted still
/// resolve through `{cas_root}/worktrees/{worker_name}`; message_status must
/// not silently lose rollout evidence for those legacy/live rows.
pub fn worker_transcript_path_for_agent(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> Option<std::path::PathBuf> {
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => path,
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => candidate,
    };
    let cli = worker_cli_from_agent(agent);
    let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
    if cli == cas_mux::SupervisorCli::OpenCode {
        return crate::opencode_liveness::transcript_path(cas_root, session_id);
    }
    worker_status_transcript_path_for_account(
        clone_path.to_str(),
        session_id,
        cli,
        agent.metadata.get("worker_account_dir").map(String::as_str),
    )
}

/// Age one session's cached resolutions past the TTL, as the clock would.
#[cfg(any(test, feature = "test-support"))]
pub fn expire_worker_transcript_resolution(session_id: &str) {
    for (key, entry) in worker_transcript_cache().lock().unwrap().iter_mut() {
        if key.session_id == session_id {
            entry.resolved_at = std::time::Instant::now() - WORKER_TRANSCRIPT_CACHE_TTL;
        }
    }
}

/// Resolve a live worker's real transcript/rollout path using the same
/// harness-aware resolver as `cas factory is-wedged`.
#[cfg(any(test, feature = "test-support"))]
pub fn resolve_worker_transcript_path(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    resolve_worker_transcript_path_for_account(clone_path, session_id, cli, None)
}

/// Resolve the activity/context path for `worker_status`.
///
/// Codex is the cas-fa69 fix: use the existing cli-aware resolver so a real
/// rollout is reachable. Grok is the cas-a9ea follow-up: its
/// directory-per-session layout must use the same harness-aware resolver as
/// `cas factory is-wedged`, otherwise this function stats a synthesized Claude
/// path and returns `None` while the wedged classifier finds `updates.jsonl`.
/// Claude alone retains the historical single-stat fast path.
#[cfg(any(test, feature = "test-support"))]
pub fn worker_status_transcript_path(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    worker_status_transcript_path_for_account(clone_path, session_id, cli, None)
}

#[cfg(any(test, feature = "test-support"))]
pub fn worker_status_codex_transcript_path_in(
    sessions_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    worker_status_codex_path_from_resolution(worker_status_cached_transcript_resolution_in(
        sessions_dir,
        clone_path,
        session_id,
        cas_mux::SupervisorCli::Codex,
    ))
}

/// Bounded-TTL transcript resolution shared by worker_status and
/// worker_activity for scan-based harnesses. Cache the rich resolution rather
/// than only its concrete path so hard-dead status can surface Synthesized and
/// Ambiguous salvage information without repeating the directory walk.
#[cfg(any(test, feature = "test-support"))]
pub fn worker_status_cached_transcript_resolution_in(
    base_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    let roots: Vec<std::path::PathBuf> = base_dir
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .collect();
    worker_status_cached_transcript_resolution_in_roots(&roots, clone_path, session_id, cli)
}

/// Injectable half of [`resolve_worker_transcript_path`] for deterministic
/// path-resolution and latency tests.
#[cfg(any(test, feature = "test-support"))]
pub fn resolve_worker_transcript_path_in(
    base_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    transcript_path_from_resolution(resolve_transcript(base_dir, clone_path, session_id, cli))
}

#[cfg(test)]
mod tests;
