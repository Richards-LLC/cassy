//! Worker context-window usage, notices and checkpoint status.

use super::*;

// ============================================================================
// cas-573c: Context-usage indicator for worker_status
// ============================================================================

/// A transcript's latest prompt occupancy and, where the harness reports it,
/// its model's actual context window. Never infer the latter from a model
/// name; agy's declared Gemini 4 window (`agy_declared_window`) is the one exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub input_tokens: u64,
    pub model_context_window: Option<u64>,
}

/// Classify live prompt occupancy against the worker's effective checkpoint
/// decision (`cas_workflow::worker_lifecycle::checkpoint_decision`).
///
/// At the default 80% threshold without rearm, `approaching` starts at 5/8 of
/// the checkpoint threshold (50% of the model window) and `near-limit` starts
/// at the checkpoint threshold (80%), preserving default 50/80 bands while
/// tracking configured thresholds and rearmed restart margins.
pub(super) fn context_band(
    input_tokens: u64,
    decision: cas_workflow::worker_lifecycle::CheckpointDecision,
) -> &'static str {
    match decision {
        cas_workflow::worker_lifecycle::CheckpointDecision::Checkpoint { .. } => "near-limit",
        cas_workflow::worker_lifecycle::CheckpointDecision::Hold { until } => {
            if u128::from(input_tokens) * 8 >= u128::from(until) * 5 {
                "approaching"
            } else {
                "ok"
            }
        }
        cas_workflow::worker_lifecycle::CheckpointDecision::Unarmed => "unarmed",
    }
}

/// Render context state without guessing a model window. A raw input-token
/// count alone does not establish how close a worker is to compaction.
pub(super) fn format_context_usage(
    root: &std::path::Path,
    agent: &cas_types::Agent,
    usage: ContextUsage,
    threshold_percent: u8,
) -> String {
    let ktok = usage.input_tokens / 1_000;
    match usage.model_context_window {
        Some(window) if window > 0 => {
            let occupancy = cas_workflow::supervisor_auto_clear::ContextOccupancy::from(usage);
            let decision = cas_workflow::worker_lifecycle::checkpoint_decision(
                root,
                agent,
                None,
                &occupancy,
                threshold_percent,
            );
            format_context_usage_with_decision(usage.input_tokens, window, decision)
        }
        _ => format!("\n    context input: ~{ktok}k tk (model window unavailable)"),
    }
}

fn format_context_usage_with_decision(
    input_tokens: u64,
    window: u64,
    decision: cas_workflow::worker_lifecycle::CheckpointDecision,
) -> String {
    let ktok = input_tokens / 1_000;
    let band = context_band(input_tokens, decision);
    let headroom = window
        .saturating_sub(input_tokens)
        .saturating_mul(100)
        / window;
    let checkpoint = match decision {
        cas_workflow::worker_lifecycle::CheckpointDecision::Checkpoint { threshold }
        | cas_workflow::worker_lifecycle::CheckpointDecision::Hold { until: threshold } => {
            format!("; checkpoint ~{}k tk", threshold / 1_000)
        }
        cas_workflow::worker_lifecycle::CheckpointDecision::Unarmed => String::new(),
    };
    format!(
        "\n    context: {band} (~{ktok}k / {}k tk; ~{headroom}% headroom{checkpoint})",
        window / 1_000,
    )
}

/// A worker's own measured occupancy, delivered through its authenticated MCP
/// response. Reuse worker_status accounting; never classify lifetime billing.
/// Bucket notices to avoid adding the same warning to every tool result.
/// cas-f030: only the lifecycle's checkpoint decision tells a worker to
/// checkpoint, so a restart held by its margin is never told to.
pub fn worker_context_notice(
    root: &std::path::Path,
    agent: &cas_types::Agent,
    transcript: Option<&std::path::Path>,
) -> Option<String> {
    if agent.role != cas_types::AgentRole::Worker { return None; }
    let percent = crate::config::Config::load(root).ok()?.factory()
        .worker_context_checkpoint_percent();
    let usage = transcript.and_then(|path| worker_context_usage(root, agent, path));
    let (bucket, text) = match usage {
        Some(ContextUsage { input_tokens, model_context_window: Some(window) }) if window > 0 => {
            let occupancy = cas_workflow::supervisor_auto_clear::ContextOccupancy {
                input_tokens,
                model_context_window: Some(window),
            };
            let cas_workflow::worker_lifecycle::CheckpointDecision::Checkpoint { threshold } =
                cas_workflow::worker_lifecycle::checkpoint_decision(root, agent, None, &occupancy, percent)
            else {
                context_notice_buckets().lock().ok()?.remove(&context_notice_key(root, agent));
                return None;
            };
            let used = input_tokens.saturating_mul(100) / window;
            (used / 5, format!("context used: {used}% ({input_tokens}/{window} input tokens, harness accounting). Checkpoint limit {threshold} input tokens; do not estimate context from cumulative tokens or tool output."))
        }
        Some(usage) => (u64::MAX, format!("context used: unknown ({} input tokens; harness window unavailable). Do not guess a percentage.", usage.input_tokens)),
        None => (u64::MAX, "context used: unknown (harness usage unavailable). Do not guess a percentage.".into()),
    };
    let mut buckets = context_notice_buckets().lock().ok()?;
    let key = context_notice_key(root, agent);
    if buckets.get(&key) == Some(&bucket) { return None; }
    // This map belongs to one MCP process; bound it even in long-lived facades.
    if buckets.len() >= 128 { buckets.clear(); }
    buckets.insert(key, bucket);
    Some(text)
}

pub(super) fn context_notice_key(root: &std::path::Path, agent: &cas_types::Agent) -> String {
    format!("{}|{}|{}", root.display(), agent.id, agent.cc_session_id.as_deref().unwrap_or_default())
}

pub fn worker_context_usage(
    root: &std::path::Path,
    agent: &cas_types::Agent,
    path: &std::path::Path,
) -> Option<ContextUsage> {
    let cli = worker_cli_from_agent(agent);
    if matches!(cli, cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex)
        && let Some(boundary) = agent.factory_session.as_deref().and_then(|session| {
            crate::factory_context_reset::worker_recycle_boundary(root, session, &agent.name)
        })
    {
        // Registration can follow a valid current-session usage record.
        // Only an actual stop/relaunch makes an older rollout predecessor data.
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        if chrono::DateTime::<chrono::Utc>::from(modified) < boundary {
            return None;
        }
    }
    let mut usage = read_context_usage_from_tail_for_cli(path, cli)?;
    // cas-f030: Claude transcripts carry no window; its statusline input
    // reports one per session, which the checkpoint limit is a percent of.
    if usage.model_context_window.is_none() {
        // A confirmed clear keeps the agent ID and moves cc_session_id.
        let session = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
        usage.model_context_window =
            cas_workflow::supervisor_auto_clear::harness_window(root, session);
    }
    Some(usage)
}

pub(super) fn context_notice_buckets() -> &'static std::sync::Mutex<std::collections::HashMap<String, u64>> {
    static BUCKETS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, u64>>> = std::sync::OnceLock::new();
    BUCKETS.get_or_init(Default::default)
}

/// Recommend recycle only when the worker is genuinely idle. Context pressure
/// on an assigned or active worker is information, not permission to interrupt
/// it; the supervisor can choose the lifecycle action after reviewing the row.
pub(super) fn context_recycle_recommendation(
    worker_name: &str,
    cli: cas_mux::SupervisorCli,
    usage: Option<ContextUsage>,
    threshold_percent: u8,
    idle: bool,
) -> String {
    let Some(usage) = usage else {
        return String::new();
    };
    let Some(window) = usage.model_context_window.filter(|window| *window > 0) else {
        return String::new();
    };
    if cli != cas_mux::SupervisorCli::Codex || !idle {
        return String::new();
    }
    let occupancy = usage.input_tokens.saturating_mul(100) / window;
    if occupancy < u64::from(threshold_percent) {
        return String::new();
    }
    format!(
        "\n    ⚠ RECYCLE RECOMMENDED: idle Codex context is ~{occupancy}% occupied (threshold {threshold_percent}%) — use factory action=recycle_worker target={worker_name}"
    )
}

/// Render the short-lived state left by Claude's PreCompact hook.  This is
/// deliberately metadata-backed: a normal worker heartbeat continues during
/// compaction, so timestamp age is the only portable indication that the
/// worker is still heads-down rather than merely having an old checkpoint.
///
/// No equivalent automatic state is claimed for Codex/Grok because those
/// harnesses do not publish a PreCompact event to Cassy.
pub(crate) fn format_context_checkpoint_status(
    metadata: &std::collections::HashMap<String, String>,
) -> String {
    if metadata.get("context_checkpoint_state").map(String::as_str) != Some("compacting") {
        return String::new();
    }
    let fresh = metadata
        .get("context_checkpoint_at")
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|at| (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_seconds() < 300)
        .unwrap_or(false);
    if !fresh {
        return String::new();
    }
    let task = metadata
        .get("context_checkpoint_task_id")
        .map(String::as_str)
        .unwrap_or("unknown task");
    let branch = metadata
        .get("context_checkpoint_branch")
        .map(String::as_str)
        .unwrap_or("unknown branch");
    format!("\n    state: compacting / heads-down — will resume {task} on {branch}")
}

/// Historical live-worker path lookup used by Claude reporting.
///
/// Reconstructs the Claude-layout path from `clone_path` + `session_id` and
/// checks it with one `stat(2)`. Grok cannot use this path because its
/// transcript is `~/.grok/sessions/<encoded-cwd>/<session>/updates.jsonl`.
pub(super) fn transcript_path_fast(clone_path: Option<&str>, session_id: &str) -> Option<std::path::PathBuf> {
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

pub(super) fn transcript_path_fast_in(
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

/// Read the last ≤ 8 KB of a JSONL session transcript and return the total
/// input-token count from the most recent assistant message that carries usage.
///
/// **Why tail-only?** Session transcripts grow throughout a session and can
/// reach tens of MB. Reading the full file on every `worker_status` poll
/// would violate the latency AC (cas-573c). The tail approach reads a
/// bounded slice (~8 KB, one `read(2)` after a `lseek(2)`) and scans it
/// backward for the latest assistant entry — the freshest usage snapshot.
///
/// Returns `None` when the file can't be opened, the tail has no parseable
/// assistant entry with a `usage` field, or any I/O error occurs.
pub(crate) fn read_context_usage_from_tail(path: &std::path::Path) -> Option<u64> {
    read_context_usage_from_tail_for_cli(path, cas_mux::SupervisorCli::Claude)
        .map(|usage| usage.input_tokens)
}

/// Harness-aware live-context reader. Without a reported window, observed
/// input is deliberately not classified as remaining capacity. Codex
/// reports both the latest prompt occupancy and its actual context window in
/// each rollout `token_count` event. Grok rows carry the running context size;
/// its window comes from the `signals.json` beside the transcript.
pub(crate) fn read_context_usage_from_tail_for_cli(
    path: &std::path::Path,
    cli: cas_mux::SupervisorCli,
) -> Option<ContextUsage> {
    // cas-189b: the shared bounded reader drops the line the seek cut, so a
    // split code point there cannot hide usage.
    let (_, buf) = super::super::worker_liveness::read_jsonl_tail(path, 8192)?;

    for line in buf.lines().rev() {
        if let Ok(value) = serde_json::from_str(line)
            && let Some(mut usage) = context_usage(&value, cli)
        {
            if cli == cas_mux::SupervisorCli::Grok {
                usage.model_context_window = grok_context_window(path);
            }
            return Some(usage);
        }
    }
    None
}

pub fn grok_context_window(updates: &std::path::Path) -> Option<u64> {
    let signals = std::fs::read_to_string(updates.with_file_name("signals.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&signals).ok()?["contextWindowTokens"].as_u64()
}

/// GH #2922: agy rows name the model (`PLANNER_RESPONSE.model`) but carry no
/// window. Antigravity's default auto-compaction ceiling for Gemini 4 models
/// is 512,000 input tokens (CLI 1.5.30 statusline `used_percentage` is input
/// over 512,000; its `context_window_size` 1,048,576 is raw capacity), so that
/// is their declared window. Other models stay unknown.
fn agy_declared_window(model: &str) -> Option<u64> {
    model.starts_with("gemini-4-").then_some(512_000)
}

pub fn context_usage(value: &serde_json::Value, cli: cas_mux::SupervisorCli) -> Option<ContextUsage> {
    if cli == cas_mux::SupervisorCli::Codex {
        if value.pointer("/payload/type").and_then(|v| v.as_str()) != Some("token_count") {
            return None;
        }
        let input_tokens = value
            .pointer("/payload/info/last_token_usage/input_tokens")
            .and_then(|v| v.as_u64())?;
        return Some(ContextUsage {
            input_tokens,
            model_context_window: value
                .pointer("/payload/info/model_context_window")
                .and_then(|v| v.as_u64()),
        });
    }
    if cli == cas_mux::SupervisorCli::Grok {
        return Some(ContextUsage {
            input_tokens: value.pointer("/params/_meta/totalTokens")?.as_u64()?,
            model_context_window: None,
        });
    }
    if cli == cas_mux::SupervisorCli::Agy {
        if value["type"] != "PLANNER_RESPONSE" {
            return None;
        }
        return Some(ContextUsage {
            input_tokens: value["input_tokens"].as_u64()?
                .saturating_add(value["cache_read_tokens"].as_u64().unwrap_or(0)),
            model_context_window: value["model"].as_str().and_then(agy_declared_window),
        });
    }
    if value["type"] != "assistant" || value["isApiErrorMessage"] == true {
        return None;
    }
    let usage = value.pointer("/message/usage")?;
    let input_tokens = usage["input_tokens"].as_u64()?
        .saturating_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or(0))
        .saturating_add(usage["cache_read_input_tokens"].as_u64().unwrap_or(0));
    Some(ContextUsage {
        input_tokens,
        model_context_window: value.get("model_context_window")
            .or_else(|| usage.get("model_context_window"))
            .and_then(|window| window.as_u64()),
    })
}
