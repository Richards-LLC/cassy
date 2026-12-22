//! Prompt occupancy and context windows read from harness records.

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
