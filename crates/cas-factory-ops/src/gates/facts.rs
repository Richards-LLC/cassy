//! Refusals, overrides and false positives as countable facts keyed by gate code.
//!
//! Each fact is an `events` row: entity type `gate`, entity id the code, and
//! metadata naming the task, every code of the same refusal and the detail.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use cas_store::EventStore;
use cas_types::{Event, EventEntityType, EventType};
use chrono::{DateTime, Utc};

use super::{UNCODED, codes_in, find};

/// Rows read per fact kind when summarizing; far above any release's volume.
const SUMMARY_LIMIT: usize = 200_000;
/// Refusal rows searched for a task's latest refusal when attributing an override.
const OVERRIDE_LOOKBACK: usize = 2_000;

pub const KINDS: [EventType; 4] = [
    EventType::GateRefused,
    EventType::GateOverridden,
    EventType::GateFalsePositive,
    EventType::GateShadowed,
];

fn record(
    store: &dyn EventStore,
    kind: EventType,
    codes: &[&str],
    task_id: Option<&str>,
    detail: &str,
    context: Option<&serde_json::Value>,
) -> Result<()> {
    record_with(store, kind, codes, task_id, detail, context, serde_json::Map::new())
}

fn record_with(
    store: &dyn EventStore,
    kind: EventType,
    codes: &[&str],
    task_id: Option<&str>,
    detail: &str,
    context: Option<&serde_json::Value>,
    extra: serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    let detail: String = detail.chars().take(400).collect();
    let fact_id = uuid::Uuid::new_v4().to_string();
    for code in codes {
        let mut metadata = serde_json::json!({
            "task_id": task_id,
            "codes": codes,
            "detail": detail,
            "fact_id": fact_id,
            "actor": context.and_then(|c| c.get("actor")),
            "role": context.and_then(|c| c.get("role")),
            "harness": context.and_then(|c| c.get("harness")),
            "tool": context.and_then(|c| c.get("tool")),
            "action": context.and_then(|c| c.get("action")),
            "operation_ref": context.and_then(|c| c.get("operation_ref")),
        });
        metadata.as_object_mut().expect("object literal").extend(extra.clone());
        let event = Event::new(kind, EventEntityType::Gate, *code, format!("{kind} {code}"))
            .with_metadata(metadata);
        store.record(&event)?;
    }
    Ok(())
}

/// Record one refusal per code its text emits. A refusal with no registered
/// code is recorded under [`UNCODED`], so a missing code is itself countable.
pub fn record_refusal(store: &dyn EventStore, task_id: Option<&str>, text: &str) -> Result<Vec<&'static str>> {
    record_refusal_with_context(store, task_id, text, None)
}

fn record_refusal_with_context(store: &dyn EventStore, task_id: Option<&str>, text: &str, context: Option<&serde_json::Value>) -> Result<Vec<&'static str>> {
    let codes = codes_in(text);
    let recorded: Vec<&str> = if codes.is_empty() { vec![UNCODED] } else { codes.clone() };
    let heading = text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    record(store, EventType::GateRefused, &recorded, task_id, heading, context)?;
    Ok(codes)
}

/// Registered codes named anywhere in free text, bracketed or bare.
pub fn codes_named(text: &str) -> Vec<&'static str> {
    let mut codes = Vec::new();
    for token in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        if let Some(row) = find(token)
            && !codes.contains(&row.code)
        {
            codes.push(row.code);
        }
    }
    codes
}

/// Whether a stored `gate_refused` fact is a warning whose call proceeded.
/// A row without an outcome predates the field or records a refusal.
pub fn was_allowed(metadata: &serde_json::Value) -> bool {
    metadata["outcome"] == "allowed"
}

/// A demoted guard's warning. It is stored beside the refusals, and
/// `outcome: allowed` marks that the call proceeded; see [`was_allowed`].
pub fn record_allowed(
    store: &dyn EventStore,
    codes: &[&str],
    task_id: Option<&str>,
    actor: &str,
    harness: &str,
    detail: &str,
) -> Result<()> {
    let heading = detail.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    let extra = [("outcome", "allowed"), ("actor", actor), ("harness", harness)]
        .into_iter()
        .map(|(key, value)| (key.to_string(), serde_json::Value::from(value)))
        .collect();
    record_with(store, EventType::GateRefused, codes, task_id, heading, None, extra)
}

/// Codes of the latest recorded refusal of `task_id`, ignoring allowed warnings.
pub fn last_refused_codes(store: &dyn EventStore, task_id: &str) -> Result<Vec<String>> {
    let latest = store
        .list_by_type(EventType::GateRefused, OVERRIDE_LOOKBACK)?
        .into_iter()
        .find(|event| task_of(event).as_deref() == Some(task_id) && !event.metadata.as_ref().is_some_and(was_allowed));
    Ok(latest
        .and_then(|event| event.metadata)
        .and_then(|metadata| metadata.get("codes").cloned())
        .and_then(|codes| serde_json::from_value(codes).ok())
        .unwrap_or_default())
}

/// Record a successful supervisor override. The override is attributed to the
/// codes its reason names, else to the task's latest refusal, else [`UNCODED`].
pub fn record_override(store: &dyn EventStore, task_id: &str, reason: &str) -> Result<Vec<String>> {
    let mut codes: Vec<String> = codes_named(reason).into_iter().map(str::to_string).collect();
    if codes.is_empty() {
        codes = last_refused_codes(store, task_id)?;
    }
    if codes.is_empty() {
        codes.push(UNCODED.to_string());
    }
    let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
    record(store, EventType::GateOverridden, &refs, Some(task_id), reason, None)?;
    Ok(codes)
}

/// An override made at a boundary that already knows the affected checks,
/// including Git hooks without an associated task.
pub fn record_override_codes(
    store: &dyn EventStore,
    codes: &[String],
    task_id: Option<&str>,
    reason: &str,
) -> Result<()> {
    anyhow::ensure!(!codes.is_empty(), "an override requires a gate code");
    anyhow::ensure!(!reason.trim().is_empty(), "an override requires a reason");
    let mut registered = Vec::new();
    for code in codes {
        let row = find(code).ok_or_else(|| anyhow::anyhow!("{code} is not a registered gate code"))?;
        if !registered.contains(&row.code) {
            registered.push(row.code);
        }
    }
    record(store, EventType::GateOverridden, &registered, task_id, reason, None)
}

/// Record a supervisor-declared false positive of a registered code.
pub fn record_false_positive(
    store: &dyn EventStore,
    code: &str,
    task_id: Option<&str>,
    reason: &str,
) -> Result<()> {
    let Some(row) = find(code) else {
        anyhow::bail!("{code} is not a registered gate code; `cas gates list` prints them");
    };
    record(store, EventType::GateFalsePositive, &[row.code], task_id, reason, None)
}

fn task_of(event: &Event) -> Option<String> {
    event.metadata.as_ref()?.get("task_id")?.as_str().map(str::to_string)
}

/// Fact counts for one code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    pub refused: u64,
    /// Warnings of a demoted guard; the call proceeded.
    pub allowed: u64,
    pub overridden: u64,
    pub false_positive: u64,
    /// Would-deny of a text guard in sandbox shadow mode (cas-3751a).
    pub shadowed: u64,
}

/// Retired codes whose stored facts are reported under their successor.
const RETIRED_ALIASES: [(&str, &str); 1] = [("C-07", "H-38")];

/// Fact counts per code recorded at or after `since`.
pub fn summarize(store: &dyn EventStore, since: DateTime<Utc>) -> Result<BTreeMap<String, Counts>> {
    let mut counts = BTreeMap::<String, Counts>::new();
    for kind in KINDS {
        for event in store.list_by_type(kind, SUMMARY_LIMIT)? {
            if event.created_at < since || event.entity_type != EventEntityType::Gate {
                continue;
            }
            let mut code = event.entity_id.as_str();
            if let Some((_, successor)) = RETIRED_ALIASES.iter().find(|(alias, _)| *alias == code) {
                // The old script recorded one fact under both ids: the successor's
                // row counts it, so the alias row must not count it again.
                let paired = event.metadata.as_ref().and_then(|m| m.get("codes")).and_then(|codes| codes.as_array())
                    .is_some_and(|codes| codes.iter().any(|named| named.as_str() == Some(*successor)));
                if paired {
                    continue;
                }
                code = *successor;
            }
            let entry = counts.entry(code.to_string()).or_default();
            match kind {
                EventType::GateRefused if event.metadata.as_ref().is_some_and(was_allowed) => entry.allowed += 1,
                EventType::GateRefused => entry.refused += 1,
                EventType::GateOverridden => entry.overridden += 1,
                EventType::GateShadowed => entry.shadowed += 1,
                _ => entry.false_positive += 1,
            }
        }
    }
    Ok(counts)
}

/// Record that `code` would have refused a call the worker OS sandbox now
/// enforces (cas-3751a shadow mode). The call proceeds; the count decides
/// whether the text guard can be deleted after the shadow release.
pub fn record_shadowed(store: &dyn EventStore, code: &'static str, detail: &str) -> Result<()> {
    let heading = detail.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    record(store, EventType::GateShadowed, &[code], None, heading, None)
}

/// Open the project event store and record a tool refusal; failures only warn.
pub fn observe_refusal(cas_root: &Path, task_id: Option<&str>, text: &str) {
    let recorded = crate::store::open_event_store(cas_root)
        .map_err(anyhow::Error::from)
        .and_then(|store| record_refusal(store.as_ref(), task_id, text));
    if let Err(error) = recorded {
        tracing::warn!(%error, "could not record gate refusal fact");
    }
}

/// Digest of the arguments that say what a call addressed, so a later success can be told
/// from a retry without storing them. Never add free text or secret-bearing arguments.
fn operation_ref(arguments: Option<&serde_json::Map<String, serde_json::Value>>, task_id: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let addressed: Vec<_> = ["id", "target", "peer", "name", "to_id", "notification_id"]
        .into_iter()
        .filter_map(|key| Some((key, arguments?.get(key).filter(|value| !value.is_null())?)))
        // `id` and `task_id` both name the task, which the fact already records.
        .filter(|(key, value)| *key != "id" || value.as_str() != task_id)
        .collect();
    hex::encode(Sha256::digest(serde_json::json!(addressed).to_string()))
}

pub fn observe_tool_result(
    cas_root: &Path,
    arguments: Option<&serde_json::Map<String, serde_json::Value>>,
    result: &std::result::Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
) {
    observe_tool_result_as(cas_root, arguments, result, None, None);
}

/// A merge hold whose review Cassy runs and then continues is answered as a
/// pending merge, so it is not a refusal. A hold that still needs someone's
/// action stays counted.
fn review_continues_automatically(error: &rmcp::ErrorData) -> bool {
    error.data.as_ref().is_some_and(|data| data["production_batch_qa"].is_null()
        && matches!(data["reason"].as_str(), Some("candidate_preparation_pending"
            | "automatic_verifier_scheduled" | "automatic_verifier_running" | "verifier_replacement_scheduled")))
}

/// A close answered without an error while the task stays open for a review.
fn close_awaits_review(action: &str, text: &str) -> bool {
    action == "close" && (text.starts_with("PENDING: ") || text.starts_with("PARKED "))
}

pub fn observe_tool_result_as(
    cas_root: &Path,
    arguments: Option<&serde_json::Map<String, serde_json::Value>>,
    result: &std::result::Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
    actor: Option<&crate::agent_model::AgentModel>,
    tool: Option<&str>,
) {
    let (refused, text) = match result {
        Err(error) if review_continues_automatically(error) => return,
        Err(error) => (true, error.message.to_string()),
        Ok(answer) => (answer.is_error == Some(true), answer.content.iter().filter_map(|content| {
            match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            }
        }).collect::<Vec<_>>().join("\n")),
    };
    let value = |name: &str| arguments.and_then(|args| args.get(name));
    let task_id = value("task_id").and_then(|id| id.as_str())
        .or_else(|| value("id").and_then(|id| id.as_str()).filter(|id| id.starts_with("cas-")));
    let operation_ref = operation_ref(arguments, task_id);
    if refused || !super::refusal_codes_in(&text).is_empty() {
        let context = serde_json::json!({
            "actor": actor.map(|a| &a.id), "role": actor.map(|a| &a.role),
            "harness": actor.and_then(|a| a.harness.as_ref()), "tool": tool,
            "action": value("action").and_then(|action| action.as_str()),
            "operation_ref": operation_ref,
        });
        let recorded = crate::store::open_event_store(cas_root)
            .map_err(anyhow::Error::from)
            .and_then(|store| record_refusal_with_context(store.as_ref(), task_id, &text, Some(&context)));
        if let Err(error) = recorded {
            tracing::warn!(%error, "could not record gate refusal fact");
        }
    } else if !refused {
        if let (Some(actor), Some(tool), Some(action)) = (actor, tool, value("action").and_then(|a| a.as_str()))
            && !close_awaits_review(action, &text)
        {
            crate::host::host().tool_succeeded(cas_root, &actor.id, tool, action, task_id, &operation_ref);
        }
        let codes = super::override_codes_in(&text);
        if codes.is_empty() { return; }
        let reason = value("reason").and_then(|reason| reason.as_str()).unwrap_or(&text);
        let recorded = crate::store::open_event_store(cas_root)
            .map_err(anyhow::Error::from)
            .and_then(|store| record_override_codes(store.as_ref(),
                &codes.into_iter().map(str::to_string).collect::<Vec<_>>(), task_id, reason));
        if let Err(error) = recorded {
            tracing::warn!(%error, "could not record gate override fact");
        }
    }
}

/// The deny reason of a hook answer: a PreToolUse or PermissionRequest deny,
/// or a coded Stop-style `block`.
pub fn hook_denial(output: &cas_core::hooks::HookOutput) -> Option<&str> {
    use cas_core::hooks::HookSpecificOutput;
    match output.hook_specific_output.as_ref() {
        Some(HookSpecificOutput::PreToolUse {
            permission_decision: Some(decision),
            permission_decision_reason,
            ..
        }) if decision == "deny" => Some(permission_decision_reason.as_deref().unwrap_or_default()),
        Some(HookSpecificOutput::PermissionRequest {
            permission_decision,
            permission_decision_reason,
        }) if permission_decision == "deny" => Some(permission_decision_reason.as_deref().unwrap_or_default()),
        _ => output
            .decision
            .as_deref()
            .filter(|decision| *decision == "block")
            .and_then(|_| output.reason.as_deref())
            .filter(|reason| !codes_in(reason).is_empty()),
    }
}

/// Record a hook denial as a refusal fact of the guard codes it emits.
pub fn observe_hook_output(cas_root: &Path, output: &cas_core::hooks::HookOutput) {
    if let Some(reason) = hook_denial(output) {
        observe_refusal(cas_root, None, reason);
    } else if let Some(message) = output.system_message.as_deref() {
        observe_cli_output(cas_root, message);
    }
}

/// CLI producers share the MCP result classifier, including legacy advisory
/// refusals. Call once with the final tagged response, before printing it.
pub fn observe_cli_output(cas_root: &Path, text: &str) {
    observe_tool_result(cas_root, None, &Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(text)])));
}
