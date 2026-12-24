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

/// Caller guidance for coordination's own actions, rendered against live
/// project configuration. Limits and kind lists are formatted from the values
/// `message_send`, `factory_remind`, and `peer_transcript` enforce (cas-e06d),
/// so a strict-schema agent is never refused for a value the schema offered.
pub(crate) fn coordination_descriptions_for_config(
    config: &crate::config::Config,
) -> Vec<(&'static str, String)> {
    use crate::cloud::peer_mailbox::transcript::{CONTEXT_MAX_LINES, PATTERN_MAX_BYTES};
    use crate::tools::service::agent_search_system::message::{
        OPERATOR_MESSAGE_KINDS, WORKER_MESSAGE_KINDS, WORKER_RESPAWN_COOLDOWN_SECS,
    };
    use crate::tools::service::factory_remind::{
        EXTERNAL_REMINDER_DEFAULT_TTL_SECS, REMINDER_DEFAULT_TTL_SECS,
        TASK_REMINDER_DEFAULT_TTL_SECS,
    };
    use crate::tools::traffic_limits::message_body_limit;
    let msg_cap = message_body_limit(config, false, false);
    let esc_cap = message_body_limit(config, true, false);
    let respawn_mins = WORKER_RESPAWN_COOLDOWN_SECS / 60;
    let fixed = [
        ("action", "inbox=inbox_poll. interrupt=urgent"),
        ("agent_type", "primary|sub_agent|worker|ci"),
        ("notification_ids", "message_ack batch, stops on error"),
        ("target", "agent|supervisor|all_workers|operator|commander:<label>; remind=self"),
        ("options", "Operator labels via in_reply_to"),
        ("scope", "peers all=own account"),
        (
            "remind_event",
            "remind_filter JSON: task_*(task_id),worker_idle,epic_completed,epic_split_decided(split_id). cross_session=true: branch_contained_in(commit,target_branch),tag_exists(tag),ci_completed(40-hex sha)",
        ),
    ];
    let mut descriptions: Vec<(&'static str, String)> = fixed
        .into_iter()
        .map(|(name, description)| (name, description.to_string()))
        .collect();
    descriptions.extend([
        (
            "remind_ttl_secs",
            format!(
                "{REMINDER_DEFAULT_TTL_SECS}, task {TASK_REMINDER_DEFAULT_TTL_SECS}, external {EXTERNAL_REMINDER_DEFAULT_TTL_SECS}. 0=never"
            ),
        ),
        (
            "message",
            format!(
                "Need summary. Max {msg_cap}/{esc_cap} blocker/merge. wake=false inbox. urgent drops work. peer_transcript: required regex <={PATTERN_MAX_BYTES}B + peer"
            ),
        ),
        (
            "kind",
            format!(
                "Worker: {}. Omit kind with blocker=true. Operator: {}. respawn: {respawn_mins}m limit.",
                WORKER_MESSAGE_KINDS.join("|"),
                OPERATOR_MESSAGE_KINDS.join("|"),
            ),
        ),
        (
            "peer",
            format!(
                "Worker: supervisor. Own name@machine. limit 0..{CONTEXT_MAX_LINES} (2)"
            ),
        ),
    ]);
    descriptions
}

#[allow(dead_code)]
pub(crate) fn coordination_descriptions() -> Vec<(&'static str, String)> {
    coordination_descriptions_for_config(&crate::config::Config::default())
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
fn narrow_split_tool(tool_name: &str, schema: &mut JsonObject, config: &crate::config::Config) {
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
        for (name, description) in coordination_descriptions_for_config(config) {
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

/// Return `tool` with a compact input schema rendered against default config.
pub(crate) fn compact_tool(tool: Tool) -> Tool {
    compact_tool_for_config(tool, &crate::config::Config::default())
}

/// Return `tool` with a compact input schema rendered against `config`, so
/// advertised caps and lease windows match what runtime handlers enforce.
pub(crate) fn compact_tool_for_config(mut tool: Tool, config: &crate::config::Config) -> Tool {
    let mut schema = fold_null_types(tool.input_schema.as_ref().clone());
    narrow_split_tool(tool.name.as_ref(), &mut schema, config);
    if tool.name == "task" {
        let note_cap = crate::tools::traffic_limits::note_body_limit(config);
        let lease = config.lease();
        tool.description = Some(std::borrow::Cow::Owned(format!(
            "Tasks and dependencies. Default note cap: {note_cap} characters."
        )));
        if let Some(Value::Object(properties)) = schema.get_mut("properties") {
            append_description(
                properties,
                "notes",
                &format!("Max {note_cap} characters per note."),
            );
            if let Some(Value::Object(action)) = properties.get_mut("action") {
                action.insert(
                    "description".to_string(),
                    Value::String(format!(
                        "get=show. start work, claim manual lease ({}s, max {}s), reset reopens and clears dead lease/assignee.",
                        lease.default_duration_secs(),
                        lease.max_duration_secs(),
                    )),
                );
            }
            if let Some(Value::Object(limit)) = properties.get_mut("limit") {
                use crate::tools::core::task::{TASK_PAGE_LIMIT, TASK_PAGE_MIN_LIMIT};
                limit.insert(
                    "description".to_string(),
                    Value::String(format!(
                        "List count; show/notes: {TASK_PAGE_MIN_LIMIT}..{TASK_PAGE_LIMIT} UTF-8 bytes (default {TASK_PAGE_LIMIT}), offset=next, tail=last page, full=all."
                    )),
                );
            }
        }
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

        // P5: every published number and value list agrees with its runtime enforcer.
        use crate::cloud::peer_mailbox::transcript::{CONTEXT_MAX_LINES, PATTERN_MAX_BYTES};
        use crate::tools::core::task::{TASK_PAGE_LIMIT, TASK_PAGE_MIN_LIMIT};
        use crate::tools::service::agent_search_system::message::WORKER_RESPAWN_COOLDOWN_SECS;
        use crate::tools::service::factory_remind::{
            EXTERNAL_REMINDER_DEFAULT_TTL_SECS, REMINDER_DEFAULT_TTL_SECS,
            TASK_REMINDER_DEFAULT_TTL_SECS,
        };
        let respawn_mins = WORKER_RESPAWN_COOLDOWN_SECS / 60;
        assert!(kind.contains(&format!("respawn: {respawn_mins}m limit")), "{kind}");
        let remind_ttl = description("coordination", "remind_ttl_secs");
        assert!(
            remind_ttl.contains(&format!(
                "{REMINDER_DEFAULT_TTL_SECS}, task {TASK_REMINDER_DEFAULT_TTL_SECS}, external {EXTERNAL_REMINDER_DEFAULT_TTL_SECS}"
            )),
            "{remind_ttl}"
        );
        for raw_schema in [
            serde_json::to_value(schemars::schema_for!(cas_mcp::types::CoordinationRequest))
                .expect("CoordinationRequest schema"),
            serde_json::to_value(schemars::schema_for!(cas_mcp::types::FactoryRequest))
                .expect("FactoryRequest schema"),
        ] {
            let raw_ttl = raw_schema["properties"]["remind_ttl_secs"]["description"]
                .as_str()
                .expect("raw remind_ttl_secs description");
            assert!(
                raw_ttl.contains(&format!(
                    "default: {TASK_REMINDER_DEFAULT_TTL_SECS} for task_completed/task_blocked with a task_id filter, {EXTERNAL_REMINDER_DEFAULT_TTL_SECS} for branch_contained_in/tag_exists/ci_completed, otherwise {REMINDER_DEFAULT_TTL_SECS}"
                )),
                "raw cas-mcp schema remind_ttl_secs drifted from factory_remind defaults: {raw_ttl}"
            );
        }
        assert!(
            description("coordination", "message").contains(&format!("<={PATTERN_MAX_BYTES}B")),
            "{}",
            description("coordination", "message")
        );
        assert!(
            description("coordination", "peer").contains(&format!("0..{CONTEXT_MAX_LINES}")),
            "{}",
            description("coordination", "peer")
        );
        assert!(
            description("task", "limit")
                .contains(&format!("{TASK_PAGE_MIN_LIMIT}..{TASK_PAGE_LIMIT} UTF-8 bytes (default {TASK_PAGE_LIMIT})")),
            "{}",
            description("task", "limit")
        );
        let default_lease = crate::config::Config::default().lease();
        assert!(
            description("task", "action").contains(&format!(
                "({}s, max {}s)",
                default_lease.default_duration_secs(),
                default_lease.max_duration_secs()
            )),
            "{}",
            description("task", "action")
        );
        let task_types: Vec<String> = [
            cas_types::TaskType::Task,
            cas_types::TaskType::Bug,
            cas_types::TaskType::Feature,
            cas_types::TaskType::Epic,
            cas_types::TaskType::Chore,
            cas_types::TaskType::Spike,
            cas_types::TaskType::Gate,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(description("task", "task_type"), task_types.join("|"));
        let agent_types: Vec<String> = [
            cas_types::AgentType::Primary,
            cas_types::AgentType::SubAgent,
            cas_types::AgentType::Worker,
            cas_types::AgentType::CI,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(description("coordination", "agent_type"), agent_types.join("|"));
    }

    /// P1 + P3: nondefault lease and traffic limits flow into compacted schemas.
    #[test]
    fn compact_tool_for_config_renders_nondefault_caps_and_lease_windows() {
        let mut config = crate::config::Config::default();
        let factory = config.factory.get_or_insert_with(Default::default);
        factory.note_max_chars = 1800;
        factory.message_max_chars = 900;
        factory.message_max_chars_escalation = 2200;
        let lease = config.lease.get_or_insert_with(Default::default);
        lease.default_duration_mins = 45;
        lease.max_duration_mins = 60;

        let raw_tools = crate::tools::CasService::tool_router().list_all();
        let tools: Vec<Tool> = raw_tools
            .into_iter()
            .map(|tool| compact_tool_for_config(tool, &config))
            .collect();
        let task = tools.iter().find(|t| t.name == "task").expect("task tool");
        let coordination = tools
            .iter()
            .find(|t| t.name == "coordination")
            .expect("coordination tool");

        assert!(
            task.description.as_deref().unwrap_or_default().contains("1800 characters"),
            "{:?}",
            task.description
        );
        assert!(
            task.input_schema["properties"]["notes"]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("Max 1800 characters per note"),
        );
        assert!(
            task.input_schema["properties"]["action"]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("(2700s, max 3600s)"),
        );
        assert!(
            coordination.input_schema["properties"]["message"]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("Max 900/2200 blocker/merge"),
        );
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
