//! Prompt occupancy and context windows read from harness records.

use cas_factory_ops::worker_cli::worker_cli_from_agent;
use cas_workflow::supervisor_auto_clear::ContextOccupancy;

/// A transcript's latest prompt occupancy and, where the harness reports it,
/// its model's actual context window. Never infer the latter from a model
/// name; agy's declared Gemini 4 window (`agy_declared_window`) is the one exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub input_tokens: u64,
    pub model_context_window: Option<u64>,
}

/// A recorded supervisor turn's latest-call occupancy, as auto-clear reads it.
impl From<ContextUsage> for ContextOccupancy {
    fn from(usage: ContextUsage) -> Self {
        ContextOccupancy {
            input_tokens: usage.input_tokens,
            model_context_window: usage.model_context_window,
        }
    }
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
    if cli == cas_mux::SupervisorCli::OpenCode {
        // The plugin's row for one model call; cached input is counted apart.
        if value["type"] != "step_usage" {
            return None;
        }
        let tokens = &value["tokens"];
        return Some(ContextUsage {
            input_tokens: tokens["input"].as_u64()?
                .saturating_add(tokens["cache"]["read"].as_u64().unwrap_or(0))
                .saturating_add(tokens["cache"]["write"].as_u64().unwrap_or(0)),
            model_context_window: value["window"].as_u64(),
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

/// Read the bounded tail of a JSONL session transcript and return the total
/// input-token count from the most recent assistant message that carries usage.
///
/// **Why tail-only?** Session transcripts grow throughout a session and can
/// reach tens of MB. Reading the full file on every `worker_status` poll
/// would violate the latency AC (cas-573c). The tail approach reads a
/// bounded slice (`read_transcript_tail`, 256 KB) and scans it
/// backward for the latest assistant entry — the freshest usage snapshot.
///
/// Returns `None` when the file can't be opened, the tail has no parseable
/// assistant entry with a `usage` field, or any I/O error occurs.
pub fn read_context_usage_from_tail(path: &std::path::Path) -> Option<u64> {
    read_context_usage_from_tail_for_cli(path, cas_mux::SupervisorCli::Claude)
        .map(|usage| usage.input_tokens)
}

/// Harness-aware live-context reader. Without a reported window, observed
/// input is deliberately not classified as remaining capacity. Codex
/// reports both the latest prompt occupancy and its actual context window in
/// each rollout `token_count` event. Grok rows carry the running context size;
/// its window comes from the `signals.json` beside the transcript. OpenCode's
/// rows are the ones Cassy's plugin writes, with the model's own limit.
pub fn read_context_usage_from_tail_for_cli(
    path: &std::path::Path,
    cli: cas_mux::SupervisorCli,
) -> Option<ContextUsage> {
    let buf = crate::usage_limits::read_transcript_tail(path)?;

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
