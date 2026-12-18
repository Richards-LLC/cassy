//! Compact the tool list sent on `tools/list`.
//!
//! Every optional field carries `#[serde(default)]`, and Cassy has always
//! folded `["T", "null"]` types with schemars' `AddNullable` transform. That
//! adds `"default": null` and `"nullable": true` (an OpenAPI 3.0 keyword, not
//! JSON Schema 2020-12) to each optional parameter, plus schemars' non-standard
//! integer `format`s and a per-tool `$schema`, `title` and root description
//! that repeats the tool description. None of it changes what a client may
//! send, and it was about 16% of the payload. [`compact_tool`] strips it.

use rmcp::model::{JsonObject, Tool};
use serde_json::Value;
use std::sync::Arc;

/// Formats defined by JSON Schema 2020-12. Any other `format` (schemars'
/// `uint`, `int64`, `float`, ...) is dropped; `minimum`/`maximum` stay.
const STANDARD_FORMATS: &[&str] = &[
    "date-time",
    "date",
    "time",
    "duration",
    "email",
    "idn-email",
    "hostname",
    "idn-hostname",
    "ipv4",
    "ipv6",
    "uri",
    "uri-reference",
    "iri",
    "iri-reference",
    "uuid",
    "uri-template",
    "json-pointer",
    "relative-json-pointer",
    "regex",
];

/// Keywords whose value is a map from names to subschemas; the map keys are
/// property names, never keywords, so they must not be stripped.
const SCHEMA_MAP_KEYWORDS: &[&str] = &["properties", "patternProperties", "$defs", "definitions"];

/// Parameters the agent-facing `coordination` tool publishes (D2 split,
/// cas-8563b). The shared request union is projected to the fields this tool
/// accepts so supervisor parameters do not load into every worker's context.
pub(crate) const COORDINATION_FIELDS: &[&str] = &[
    "action",
    "id",
    "target",
    "message",
    "summary",
    "blocker",
    "merge_request",
    "urgent",
    "in_reply_to",
    "kind",
    "wake",
    "options",
    "attachment",
    "supersede_key",
    "sticky",
    "task_id",
    "notification_id",
    "notification_ids",
    "limit",
    "full",
    "name",
    "agent_type",
    "parent_id",
    "session_id",
    "remind_message",
    "remind_delay_secs",
    "remind_event",
    "remind_filter",
    "remind_id",
    "remind_ttl_secs",
    "cross_session",
    // cas-2a5a: `peers scope=all` lists the account's supervisors.
    "scope",
    "peer",
];

/// Caller guidance for coordination's own actions. Limits and kind lists
/// are formatted from the values `message_send` and `peer_transcript`
/// enforce (cas-e06d), so a strict-schema agent is never refused for a value
/// the schema offered.
pub(crate) fn coordination_descriptions() -> Vec<(&'static str, String)> {
    use crate::cloud::peer_mailbox::transcript::{CONTEXT_MAX_LINES, PATTERN_MAX_BYTES};
    use crate::config::{
        DEFAULT_MESSAGE_MAX_CHARS, DEFAULT_MESSAGE_MAX_CHARS_ESCALATION,
    };
    use crate::tools::service::agent_search_system::message::{
        OPERATOR_MESSAGE_KINDS, WORKER_MESSAGE_KINDS,
    };
    let fixed = [
        ("action", "`inbox` is an alias of `inbox_poll`. interrupt sets urgent"),
        ("agent_type", "primary|sub_agent|worker|ci"),
        ("notification_ids", "message_ack batch instead of notification_id. Stops at first error."),
        ("target", "agent|supervisor|all_workers|operator|commander:<label>; remind=self"),
        ("options", "Operator label returns with in_reply_to"),
        ("scope", "peers all=own account"),
        (
            "remind_event",
            "Events (remind_filter JSON keys): task_* (task_id), worker_idle, epic_completed, epic_split_decided (split_id), branch_contained_in (commit,target_branch), tag_exists (tag), ci_completed (40-hex sha, optional workflow name/file/ID). Last 3 need cross_session=true.",
        ),
        ("remind_ttl_secs", "3600 default, 0 task-bound, 604800 external; 0=never"),
    ];
    let mut descriptions: Vec<(&'static str, String)> = fixed
        .into_iter()
        .map(|(name, description)| (name, description.to_string()))
        .collect();
    descriptions.extend([
        (
            "message",
            format!(
                "Needs summary. Caps {DEFAULT_MESSAGE_MAX_CHARS}/{DEFAULT_MESSAGE_MAX_CHARS_ESCALATION} blocker or merge. wake=false inbox only; urgent discards in-flight work. peer_transcript: required regex <={PATTERN_MAX_BYTES} B."
            ),
        ),
        (
            "kind",
            format!(
                "Worker: {}. Operator: {}. respawn: 10m limit.",
                WORKER_MESSAGE_KINDS.join("|"),
                OPERATOR_MESSAGE_KINDS.join("|"),
            ),
        ),
        (
            "peer",
            format!(
                "Own-account name@machine; limit 0..{CONTEXT_MAX_LINES} (default 2)"
            ),
        ),
    ]);
    descriptions
}

/// Messaging and reminder parameters the supervisor `factory` tool does not
/// publish: they belong to `coordination`.
pub(crate) const FACTORY_HIDDEN_FIELDS: &[&str] = &[
    "message",
    "summary",
    "blocker",
    "merge_request",
    "urgent",
    "in_reply_to",
    "kind",
    "wake",
    "options",
    "attachment",
    "supersede_key",
    "sticky",
    "notification_ids",
    "remind_message",
    "remind_delay_secs",
    "remind_event",
    "remind_filter",
    "remind_id",
    "remind_ttl_secs",
    "cross_session",
    "scope",
];

/// Narrow the shared `CoordinationRequest` schema to the tool publishing it:
/// its own action enum and its own parameters.
fn narrow_split_tool(tool_name: &str, schema: &mut JsonObject) {
    fn coordination_keeps(field: &str) -> bool {
        COORDINATION_FIELDS.contains(&field)
    }
    fn factory_keeps(field: &str) -> bool {
        !FACTORY_HIDDEN_FIELDS.contains(&field)
    }
    let (actions, keep): (&[&str], fn(&str) -> bool) = match tool_name {
        "coordination" => (cas_mcp::actions::COORDINATION_ACTIONS, coordination_keeps),
        "factory" => (cas_mcp::actions::FACTORY_ACTIONS, factory_keeps),
        _ => return,
    };
    let Some(Value::Object(properties)) = schema.get_mut("properties") else {
        return;
    };
    let hidden: Vec<String> = properties
        .keys()
        .filter(|name| !keep(name))
        .cloned()
        .collect();
    for name in hidden {
        properties.remove(&name);
    }
    if tool_name == "coordination" {
        // Shared descriptions also cover the supervisor-only factory actions.
        for property in properties.values_mut().filter_map(Value::as_object_mut) {
            property.remove("description");
        }
        for (name, description) in coordination_descriptions() {
            if let Some(Value::Object(property)) = properties.get_mut(name) {
                property.insert("description".to_string(), Value::String(description));
            }
        }
    }
    if tool_name == "factory" {
        append_description(
            properties,
            "spawn_brief",
            &format!(
                "Max {} characters.",
                crate::tools::service::factory_ops::SPAWN_BRIEF_MAX_CHARS
            ),
        );
    }
    if tool_name == "factory"
        && let Some(Value::Object(reason)) = properties.get_mut("reason")
    {
        reason.insert(
            "description".to_string(),
            Value::String("loop_cancel reason.".to_string()),
        );
    }
    if tool_name == "factory"
        && let Some(Value::Object(decision)) = properties.get_mut("decision")
    {
        decision.insert(
            "description".to_string(),
            Value::String("epic_split id=<split>: accept, reject, cancel or status.".to_string()),
        );
    }
    if let Some(Value::Object(action)) = properties.get_mut("action") {
        action.insert(
            "enum".to_string(),
            Value::Array(
                actions
                    .iter()
                    .map(|action| Value::String((*action).to_string()))
                    .collect(),
            ),
        );
    }
}

/// Append an enforced limit to a property's description (cas-e06d).
fn append_description(properties: &mut JsonObject, name: &str, limit: &str) {
    if let Some(Value::Object(property)) = properties.get_mut(name) {
        let description = match property.get("description").and_then(Value::as_str) {
            Some(existing) => format!("{existing} {limit}"),
            None => limit.to_string(),
        };
        property.insert("description".to_string(), Value::String(description));
    }
}

/// Return `tool` with a compact input schema.
pub(crate) fn compact_tool(mut tool: Tool) -> Tool {
    let mut schema = fold_null_types(tool.input_schema.as_ref().clone());
    narrow_split_tool(tool.name.as_ref(), &mut schema);
    if tool.name == "task"
        && let Some(Value::Object(properties)) = schema.get_mut("properties")
    {
        append_description(
            properties,
            "notes",
            &format!(
                "Max {} characters per note.",
                crate::config::DEFAULT_NOTE_MAX_CHARS
            ),
        );
    }
    for keyword in ["$schema", "title", "description"] {
        schema.remove(keyword);
    }
    compact_schema(&mut schema);
    tool.input_schema = Arc::new(schema);
    tool
}

/// Claude Code's per-tool `_meta` key that exempts a tool from tool-search
/// deferral. A client that does not know it ignores it.
const ALWAYS_LOAD_KEY: &str = "anthropic/alwaysLoad";

/// Publish the tools `role` calls first as always loaded, so they are callable
/// without a ToolSearch step; every other tool stays deferred (cas-2c0f).
/// Measured on Claude Code 2.1.339 this adds about 6k first-request tokens,
/// where `alwaysLoad` on the whole server adds about 20k (and, per the Claude
/// Code docs, makes startup wait for the server's tools).
pub(crate) fn mark_always_loaded(mut tools: Vec<Tool>, role: &str) -> Vec<Tool> {
    let always = cas_types::tool_contract::always_loaded_tools(role);
    for tool in &mut tools {
        if always.iter().any(|name| tool.name == *name) {
            tool.meta
                .get_or_insert_with(Default::default)
                .0
                .insert(ALWAYS_LOAD_KEY.to_string(), Value::Bool(true));
        }
    }
    tools
}

/// rmcp 3 stopped applying `AddNullable` when it generates input schemas.
/// Applying it here keeps the exact schemas clients have always received:
/// `["T", "null"]` becomes `"T"` and a null-only branch becomes
/// `"const": null`; the `nullable` marker it adds is stripped below.
fn fold_null_types(schema: JsonObject) -> JsonObject {
    use schemars::transform::Transform;
    let mut schema = schemars::Schema::from(schema);
    schemars::transform::AddNullable::default().transform(&mut schema);
    match schema.to_value() {
        Value::Object(schema) => schema,
        _ => unreachable!("a schema built from an object stays an object"),
    }
}

fn compact_schema(schema: &mut JsonObject) {
    schema.remove("nullable");
    schema.remove("title");
    if schema.get("default").is_some_and(Value::is_null) {
        schema.remove("default");
    }
    if schema
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|format| !STANDARD_FORMATS.contains(&format))
    {
        schema.remove("format");
    }

    for (keyword, value) in schema.iter_mut() {
        if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) {
            if let Value::Object(named) = value {
                for subschema in named.values_mut() {
                    compact_value(subschema);
                }
            }
        } else if keyword != "enum" && keyword != "const" && keyword != "default" {
            compact_value(value);
        }
    }
}

fn compact_value(value: &mut Value) {
    match value {
        Value::Object(schema) => compact_schema(schema),
        Value::Array(items) => items.iter_mut().for_each(compact_value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool_with(schema: Value) -> Tool {
        let Value::Object(schema) = schema else {
            panic!("fixture must be an object");
        };
        Tool::new("fixture", "fixture tool", Arc::new(schema))
    }

    #[test]
    fn strips_boilerplate_but_keeps_property_names_and_constraints() {
        let tool = compact_tool(tool_with(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "FixtureRequest",
            "description": "Repeats the tool description",
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {"type": "string", "enum": ["a", "b"], "description": "Operation"},
                "title": {"default": null, "type": ["string", "null"], "description": "A property named title"},
                "limit": {"default": null, "type": ["integer", "null"], "format": "uint", "minimum": 0},
                "targets": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                "when": {"type": "string", "format": "date-time"},
                "flag": {"type": "boolean", "default": false}
            }
        })));
        let schema = Value::Object(tool.input_schema.as_ref().clone());
        assert_eq!(
            schema,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {"type": "string", "enum": ["a", "b"], "description": "Operation"},
                    "title": {"type": "string", "description": "A property named title"},
                    "limit": {"type": "integer", "minimum": 0},
                    "targets": {"anyOf": [{"type": "string"}, {"const": null}]},
                    "when": {"type": "string", "format": "date-time"},
                    "flag": {"type": "boolean", "default": false}
                }
            })
        );
        assert_eq!(tool.description.as_deref(), Some("fixture tool"));
    }

    /// cas-8563b (D2): the two tools sharing `CoordinationRequest` publish
    /// disjoint action enums. Slack-thread authority actions and their fields
    /// stay on the supervisor factory tool, outside the worker-loaded schema.
    #[test]
    fn coordination_and_factory_publish_their_own_actions_and_params() {
        let tools = crate::tools::CasService::tool_definitions_for_build();
        let schema_of = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} tool is not registered"))
                .input_schema
                .as_ref()
                .clone()
        };
        let enum_of = |schema: &JsonObject| -> Vec<String> {
            schema["properties"]["action"]["enum"]
                .as_array()
                .expect("action enum")
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        };
        let coordination = schema_of("coordination");
        let factory = schema_of("factory");
        assert_eq!(enum_of(&coordination), cas_mcp::actions::COORDINATION_ACTIONS);
        assert_eq!(enum_of(&factory), cas_mcp::actions::FACTORY_ACTIONS);

        for action in cas_mcp::actions::EXTERNAL_WORK_ACTIONS {
            assert!(
                !enum_of(&coordination).iter().any(|published| published == action),
                "coordination still publishes external-work action {action}"
            );
            assert!(
                enum_of(&factory).iter().any(|published| published == action),
                "factory does not publish external-work action {action}"
            );
        }

        let coordination_params: Vec<&String> =
            coordination["properties"].as_object().unwrap().keys().collect();
        for param in &coordination_params {
            assert!(COORDINATION_FIELDS.contains(&param.as_str()), "{param}");
        }
        // cas-b1e7: role contracts tell workers to send FYIs with wake=false;
        // a strict-schema client rejects any parameter the tool does not publish.
        assert!(coordination["properties"].as_object().unwrap().contains_key("wake"));
        assert!(coordination["properties"].as_object().unwrap().contains_key("full"));
        assert_eq!(coordination["properties"]["notification_ids"]["type"], "array");
        assert!(factory["properties"].get("notification_ids").is_none());
        assert!(factory["properties"].as_object().unwrap().contains_key("full"));
        assert!(!factory["properties"].as_object().unwrap().contains_key("wake"));
        for supervisor_only in ["count", "worker_names", "config_dir", "workers", "allow_trunk", "command", "port"] {
            assert!(
                !coordination["properties"].as_object().unwrap().contains_key(supervisor_only),
                "coordination still publishes {supervisor_only}"
            );
            assert!(
                factory["properties"].as_object().unwrap().contains_key(supervisor_only),
                "factory must publish {supervisor_only}"
            );
        }
        for external_work_param in [
            "external_ref",
            "request_id",
            "resource_id",
            "handoff_id",
            "expected_generation",
            "to_slot_id",
            "offer_ttl_secs",
        ] {
            assert!(
                !coordination["properties"]
                    .as_object()
                    .unwrap()
                    .contains_key(external_work_param),
                "coordination still publishes external-work parameter {external_work_param}"
            );
            assert!(
                factory["properties"]
                    .as_object()
                    .unwrap()
                    .contains_key(external_work_param),
                "factory does not publish external-work parameter {external_work_param}"
            );
        }
        for messaging in ["message", "summary", "remind_message"] {
            assert!(
                !factory["properties"].as_object().unwrap().contains_key(messaging),
                "factory still publishes {messaging}"
            );
        }
    }

    /// cas-e06d: Codex and agy read only the schema. Every kind it offers a
    /// worker passes the worker check `message_send` runs; a kind that check
    /// refuses is published only for operator turns; and each enforced cap or
    /// required field is stated on the field it applies to.
    #[test]
    fn published_kinds_and_limits_match_what_the_server_enforces() {
        use crate::tools::service::agent_search_system::message::{
            OPERATOR_MESSAGE_KINDS, worker_kind_refusal,
        };
        let tools = crate::tools::CasService::tool_definitions_for_build();
        let description = |tool: &str, field: &str| -> String {
            let tool = tools.iter().find(|candidate| candidate.name == tool).expect(tool);
            tool.input_schema["properties"][field]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("{field} has no description"))
                .to_string()
        };
        let listed = |text: &str, label: &str, end: char| -> Vec<String> {
            let tail = text.split_once(label).unwrap_or_else(|| panic!("{label} in {text}")).1;
            tail[..tail.find(end).unwrap()].split('|').map(str::to_string).collect()
        };

        let kind = description("coordination", "kind");
        let worker = listed(&kind, "Worker: ", '.');
        let operator = listed(&kind, "Operator: ", '.');
        assert!(worker.iter().any(|kind| kind == "blocker"), "{kind}");
        for published in &worker {
            assert_eq!(worker_kind_refusal(published), None, "worker offered refused kind {published}");
        }
        assert_eq!(operator, OPERATOR_MESSAGE_KINDS);
        // Negative control: the operator-only kind is refused to a worker.
        assert!(worker_kind_refusal("secret").is_some());
        assert!(!worker.iter().any(|kind| kind == "secret"));

        let spawn_brief = crate::tools::service::factory_ops::SPAWN_BRIEF_MAX_CHARS;
        assert!(description("factory", "spawn_brief").contains(&format!("Max {spawn_brief} characters")));
        let notes = crate::config::DEFAULT_NOTE_MAX_CHARS;
        assert!(description("task", "notes").contains(&format!("Max {notes} characters per note")));
        assert!(description("coordination", "message").contains("peer_transcript: required regex"));
        assert!(description("system", "title").starts_with("report_cas_bug (required)"));
        assert!(description("system", "actual").starts_with("report_cas_bug (required)"));
        assert!(description("system", "description").starts_with("report_cas_bug (optional)"));
    }

    /// cas-2c0f: a worker's four core tools publish `anthropic/alwaysLoad` so
    /// Claude Code lists them without a ToolSearch step; a supervisor adds
    /// `factory`, and no other tool is marked.
    #[test]
    fn core_tools_publish_always_load_by_role() {
        use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};
        use std::collections::BTreeSet;

        let tools = crate::tools::CasService::tool_definitions_for_build();
        let marked = |role: &str| -> BTreeSet<String> {
            mark_always_loaded(tools.clone(), role)
                .into_iter()
                .filter(|tool| {
                    serde_json::to_value(tool).unwrap()["_meta"]["anthropic/alwaysLoad"] == true
                })
                .map(|tool| tool.name.into_owned())
                .collect()
        };
        let named = |names: &[&str]| -> BTreeSet<String> { names.iter().map(|name| name.to_string()).collect() };
        assert_eq!(marked("worker"), named(WORKER_TOOLS));
        assert_eq!(marked(""), named(WORKER_TOOLS));
        assert_eq!(marked("supervisor"), named(SUPERVISOR_TOOLS));
    }
}
