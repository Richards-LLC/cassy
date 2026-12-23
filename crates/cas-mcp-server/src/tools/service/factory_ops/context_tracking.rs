//! Worker context-window usage, notices and checkpoint status.

use super::*;
pub use cas_observe::context_usage::*;

// ============================================================================
// cas-573c: Context-usage indicator for worker_status
// ============================================================================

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
