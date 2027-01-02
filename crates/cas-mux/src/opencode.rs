//! OpenCode role/config and session-activity projection.
//!
//! OpenCode has a different extension boundary from Claude Code: role
//! instructions and MCP wiring are supplied as inline config, while session
//! lifecycle and tool activity arrive through an asynchronous plugin event
//! stream.  This module keeps that translation deterministic and keeps the
//! Cassy↔OpenCode identity mapping independent from OpenCode's shared SQLite
//! database.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// OpenCode 2.x loads a plugin from a folder holding an `index.mjs`.
pub const OPENCODE_PLUGIN_DIRECTORY: &str = "opencode/cassy-opencode-plugin";
pub const OPENCODE_STATE_DIRECTORY: &str = "opencode/sessions";
pub const OPENCODE_STATE_SCHEMA_VERSION: u32 = 1;

/// OpenCode's own tools for subagents, worktrees, other sessions and scheduled
/// runs. A worker has one task in one worktree. Turned off whole: a permission
/// rule by tool name still leaves `worktree_remove`, which asks as an edit.
const WORKER_DISABLED_PLUGINS: [&str; 6] = [
    "opencode.tools",
    "opencode.tool.automation",
    "opencode.tool.codemode-agents",
    "opencode.tool.cross-session",
    "opencode.tool.session-interrupt",
    "opencode.tool.subagent",
];

/// The two generated OpenCode primary agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OpenCodeRole {
    Worker,
    Supervisor,
}

impl OpenCodeRole {
    pub const fn agent_name(self) -> &'static str {
        match self {
            Self::Worker => "cassy-worker",
            Self::Supervisor => "cassy-supervisor",
        }
    }

    pub const fn role_name(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Supervisor => "supervisor",
        }
    }
}

/// Inputs shared by the T1 launch adapter and the deterministic projection.
///
/// `model` and `variant` are kept as complete strings.  The OpenCode adapter
/// must not collapse a provider/model selector or invent a reasoning-effort
/// mapping before the model-aware policy layer has validated it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeProjectionSpec {
    pub role: OpenCodeRole,
    pub name: String,
    pub model: Option<String>,
    pub variant: Option<String>,
    pub cas_session_id: String,
    pub cas_root: PathBuf,
    pub directory: PathBuf,
    pub plugin_path: PathBuf,
}

impl OpenCodeProjectionSpec {
    pub fn new(
        role: OpenCodeRole,
        name: impl Into<String>,
        cas_session_id: impl Into<String>,
        cas_root: impl Into<PathBuf>,
        directory: impl Into<PathBuf>,
        plugin_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            role,
            name: name.into(),
            model: None,
            variant: None,
            cas_session_id: cas_session_id.into(),
            cas_root: cas_root.into(),
            directory: directory.into(),
            plugin_path: plugin_path.into(),
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_variant(mut self, variant: impl Into<String>) -> Self {
        self.variant = Some(variant.into());
        self
    }

    /// Adapt the shared factory spec without importing OpenCode into the
    /// selector enum.  The T1 adapter supplies the OpenCode selector and
    /// model-aware validation; this helper keeps the projection itself
    /// reusable while preserving the complete model and effort spellings.
    pub fn from_worker_spec(
        spec: &crate::WorkerSpec,
        role: OpenCodeRole,
        cas_session_id: impl Into<String>,
        cas_root: impl Into<PathBuf>,
        directory: impl Into<PathBuf>,
        plugin_path: impl Into<PathBuf>,
    ) -> Self {
        let name = spec
            .name
            .clone()
            .unwrap_or_else(|| role.agent_name().to_string());
        let mut projection =
            Self::new(role, name, cas_session_id, cas_root, directory, plugin_path);
        projection.model = spec.model.clone();
        projection.variant = spec.effort.map(|effort| effort.as_str().to_string());
        projection
    }
}

/// Render the complete process-local `OPENCODE_CONFIG_CONTENT` payload.
///
/// Both role agents are emitted on every launch so a supervisor can inspect
/// the same deterministic projection as a worker.  Only the selected agent
/// is passed through `--agent` by the launch adapter.
pub fn render_opencode_config(spec: &OpenCodeProjectionSpec) -> String {
    let mut agents = BTreeMap::new();
    agents.insert(
        OpenCodeRole::Supervisor.agent_name().to_string(),
        render_agent(OpenCodeRole::Supervisor, spec),
    );
    agents.insert(
        OpenCodeRole::Worker.agent_name().to_string(),
        render_agent(OpenCodeRole::Worker, spec),
    );

    let mut mcp = BTreeMap::new();
    mcp.insert(
        "cas".to_string(),
        json_object([
            ("type", Value::String("local".to_string())),
            (
                "command",
                Value::Array(vec![
                    Value::String("cas".to_string()),
                    Value::String("serve".to_string()),
                ]),
            ),
            ("enabled", Value::Bool(true)),
            // 2.x otherwise hides these tools behind its `execute` script tool.
            ("codemode", Value::Bool(false)),
        ]),
    );

    let mut root = BTreeMap::new();
    root.insert(
        "agent".to_string(),
        serde_json::to_value(agents).expect("agent config is serializable"),
    );
    root.insert(
        "mcp".to_string(),
        serde_json::to_value(mcp).expect("MCP config is serializable"),
    );
    let mut plugins = vec![spec.plugin_path.to_string_lossy().into_owned()];
    if spec.role == OpenCodeRole::Worker {
        plugins.extend(WORKER_DISABLED_PLUGINS.map(|id| format!("-{id}")));
    }
    root.insert("plugins".to_string(), plugins.into());
    let config = serde_json::to_string_pretty(&root).expect("OpenCode config is serializable");
    format!("{config}\n")
}

/// Overlay the live role/plugin projection onto the PTY adapter's inline
/// configuration without dropping route-specific provider settings.
///
/// `PtyConfig::opencode` owns the hosted endpoint and environment-key
/// substitution because the leaf PTY crate cannot depend on this crate. The
/// backend owns the generated role prompts and lifecycle plugin. Merging the
/// two at the backend seam keeps both contracts active in the actual launch
/// configuration instead of only in parity snapshots.
pub fn merge_opencode_projection(
    base: &str,
    spec: &OpenCodeProjectionSpec,
) -> Result<String, serde_json::Error> {
    let mut base: Value = serde_json::from_str(base)?;
    let projected: Value = serde_json::from_str(&render_opencode_config(spec))?;
    for key in ["mcp", "plugins"] {
        base[key] = projected[key].clone();
    }
    // Per agent, so the launcher's own entries (the title agent) survive.
    for (name, agent) in projected["agent"].as_object().into_iter().flatten() {
        base["agent"][name] = agent.clone();
    }
    serde_json::to_string(&base)
}

fn render_agent(role: OpenCodeRole, spec: &OpenCodeProjectionSpec) -> Value {
    let mut agent = BTreeMap::new();
    let role_name = if role == spec.role {
        spec.name.as_str()
    } else {
        role.agent_name()
    };
    agent.insert("mode".to_string(), Value::String("primary".to_string()));
    agent.insert(
        "prompt".to_string(),
        Value::String(role_prompt(role, role_name)),
    );
    if let Some(model) = &spec.model {
        agent.insert("model".to_string(), Value::String(model.clone()));
    }
    if let Some(variant) = &spec.variant {
        agent.insert("variant".to_string(), Value::String(variant.clone()));
    }

    let mut permission = BTreeMap::new();
    for (tool, decision) in [
        ("bash", "allow"),
        ("edit", "allow"),
        ("external_directory", "deny"),
        ("glob", "allow"),
        ("grep", "allow"),
        ("question", "deny"),
        ("read", "allow"),
    ] {
        permission.insert(tool.to_string(), Value::String(decision.to_string()));
    }
    if role == OpenCodeRole::Worker {
        // `deny` hides a skill from the listing and the skill tool; its
        // `--command` route still expands, and `skill action=show` serves it.
        let mut skill = Map::new();
        skill.insert("*".to_string(), Value::String("deny".to_string()));
        for name in cas_pty::WORKER_ROLE_SKILLS {
            skill.insert((*name).to_string(), Value::String("allow".to_string()));
        }
        permission.insert("skill".to_string(), Value::Object(skill));
    }
    agent.insert(
        "permission".to_string(),
        serde_json::to_value(permission).expect("permission config is serializable"),
    );
    serde_json::to_value(agent).expect("agent config is serializable")
}

pub fn opencode_supervisor_role_prompt() -> String {
    role_prompt(OpenCodeRole::Supervisor, "")
}

fn role_prompt(role: OpenCodeRole, name: &str) -> String {
    if role == OpenCodeRole::Supervisor {
        // The text `PtyConfig::opencode` launched with, so the merge changes nothing.
        return crate::rendered_contract_surface("opencode", crate::ContractRole::Supervisor);
    }
    // Reuse the canonical role contract from the leaf PTY crate so the
    // generated primary-agent prompt cannot drift from Claude/Codex/Grok.
    // OpenCode's MCP server name is `cas`, which the runtime sanitizes to
    // `cas_<tool>`; normalize only that intentional namespace difference.
    let contract = crate::claude_worker_contract(name).replace("mcp__cas__", "cas_");
    format!(
        "{contract} The OpenCode plugin records session identity, awaited tool attribution, and lifecycle signals; permission.ask is not a substitute for Cassy's pre-tool policy."
    )
}

fn json_object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut object = Map::new();
    for (key, value) in entries {
        object.insert(key.to_string(), value);
    }
    Value::Object(object)
}

/// The plugin installed through the inline OpenCode config. It is the only
/// writer of [`OpenCodeSessionState`]; the file is replaced atomically.
const OPENCODE_PLUGIN_SOURCE: &str = include_str!("opencode_plugin/index.mjs");

/// Where the plugin for every OpenCode session of one Cassy root lives.
pub fn opencode_plugin_path(cas_root: &Path) -> PathBuf {
    cas_root.join(OPENCODE_PLUGIN_DIRECTORY)
}

/// Names the session an ACP server opened, for the lifecycle plugin.
pub(crate) fn opencode_acp_session_path(cas_root: &Path, cas_session_id: &str) -> PathBuf {
    opencode_session_state_path(cas_root, cas_session_id).with_extension("acp-session")
}

/// ACP publishes its authoritative ID before the first prompt. On the TUI the
/// plugin follows /clear, so its latest state takes precedence over the launch ID.
pub(crate) fn previous_conversation(root: &Path, own: &str, transport: crate::transport::TransportKind) -> Option<String> {
    if transport == crate::transport::TransportKind::Acp {
        return fs::read_to_string(opencode_acp_session_path(root, own)).ok()
            .map(|id| id.trim().to_owned()).filter(|id| id.starts_with("ses_"));
    }
    load_opencode_session_state(&opencode_session_state_path(root, own)).ok()
        .and_then(|state| state.opencode_session_id)
}

pub fn request_opencode_reload(root: &Path, own: &str, expires_at: i64) -> std::io::Result<()> {
    write_json(&opencode_session_state_path(root, own).with_extension("reload-request.json"), &expires_at)
}

/// A stable filesystem location for one Cassy/OpenCode session's state.
pub fn opencode_session_state_path(cas_root: &Path, cas_session_id: &str) -> PathBuf {
    cas_root
        .join(OPENCODE_STATE_DIRECTORY)
        .join(format!("{cas_session_id}.json"))
}

/// The prompts, answers, tool calls and turn ends the plugin appends for one
/// session, one JSON row each.
pub fn opencode_session_transcript_path(cas_root: &Path, cas_session_id: &str) -> PathBuf {
    opencode_session_state_path(cas_root, cas_session_id).with_extension("jsonl")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeToolAttribution {
    pub name: String,
    pub call_id: Option<String>,
    pub started_at: u64,
    pub completed_at: Option<u64>,
    pub success: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenCodeLiveness {
    Unknown,
    Busy,
    Idle,
    Error,
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeLivenessVerdict {
    Signal(OpenCodeLiveness),
    ProcessAliveFallback,
    NotObserved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeSessionState {
    pub schema_version: u32,
    pub cas_session_id: String,
    pub opencode_session_id: Option<String>,
    pub directory: String,
    /// The worker's `OPENCODE_DB`, which its export must read too.
    #[serde(default)]
    pub database: Option<String>,
    /// Advertised by the running plugin when it can consume reconnect requests.
    #[serde(default)]
    pub reload_supported: bool,
    pub liveness: OpenCodeLiveness,
    pub last_event_at: u64,
    pub last_activity_at: Option<u64>,
    pub active_tool: Option<OpenCodeToolAttribution>,
    pub last_tool: Option<OpenCodeToolAttribution>,
}

impl OpenCodeSessionState {
    pub fn new(cas_session_id: impl Into<String>, directory: impl Into<String>) -> Self {
        Self {
            schema_version: OPENCODE_STATE_SCHEMA_VERSION,
            cas_session_id: cas_session_id.into(),
            opencode_session_id: None,
            directory: directory.into(),
            database: None,
            reload_supported: false,
            liveness: OpenCodeLiveness::Unknown,
            last_event_at: 0,
            last_activity_at: None,
            active_tool: None,
            last_tool: None,
        }
    }

    pub fn liveness_verdict(
        &self,
        now_ms: u64,
        signal_ttl_ms: u64,
        process_alive: bool,
    ) -> OpenCodeLivenessVerdict {
        if self.last_event_at > 0 && now_ms.saturating_sub(self.last_event_at) <= signal_ttl_ms {
            return OpenCodeLivenessVerdict::Signal(self.liveness);
        }
        if process_alive && self.liveness != OpenCodeLiveness::Deleted {
            OpenCodeLivenessVerdict::ProcessAliveFallback
        } else {
            OpenCodeLivenessVerdict::NotObserved
        }
    }
}

pub fn load_opencode_session_state(path: &Path) -> std::io::Result<OpenCodeSessionState> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Atomically persist a state snapshot.  The plugin uses the same temporary
/// file + rename contract in its generated JavaScript implementation.
pub fn persist_opencode_session_state(
    path: &Path,
    state: &OpenCodeSessionState,
) -> std::io::Result<()> {
    write_json(path, state)
}

fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "state path has no parent")
    })?;
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = path.with_extension(format!("json.tmp-{}-{suffix}", std::process::id()));
    fs::write(&temp, [&bytes[..], b"\n"].concat())?;
    fs::rename(temp, path)
}

/// A model Commander asks the session's plugin to switch to. The plugin checks
/// it, switches, and answers with [`OpenCodeModelAnswer`]; nothing is typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeModelRequest {
    pub id: String,
    /// `provider/model`; the model's own name may hold more slashes.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Unix milliseconds after which the plugin refuses it.
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeModelAnswer {
    pub id: String,
    pub model: String,
    pub switched: bool,
    /// Why it did not switch.
    pub detail: String,
    /// The model the plugin holds this session to, once a pick has moved it.
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_variant: Option<String>,
}

pub fn opencode_model_request_path(cas_root: &Path, cas_session_id: &str) -> PathBuf {
    opencode_session_state_path(cas_root, cas_session_id).with_extension("model-request.json")
}

pub fn opencode_model_answer_path(cas_root: &Path, cas_session_id: &str) -> PathBuf {
    opencode_session_state_path(cas_root, cas_session_id).with_extension("model-answer.json")
}

pub fn request_opencode_model(cas_root: &Path, cas_session_id: &str, request: &OpenCodeModelRequest) -> std::io::Result<()> {
    write_json(&opencode_model_request_path(cas_root, cas_session_id), request)
}

/// The plugin's latest answer; compare its `id` with the request's.
pub fn opencode_model_answer(cas_root: &Path, cas_session_id: &str) -> Option<OpenCodeModelAnswer> {
    serde_json::from_slice(&fs::read(opencode_model_answer_path(cas_root, cas_session_id)).ok()?).ok()
}

/// Install the plugin folder a launch config points at. OpenCode reloads a
/// plugin whose files change, so an identical one is left alone for the workers
/// already running it.
pub fn persist_opencode_plugin(directory: &Path) -> std::io::Result<()> {
    fs::create_dir_all(directory)?;
    let index = directory.join("index.mjs");
    if fs::read(&index).is_ok_and(|current| current == OPENCODE_PLUGIN_SOURCE.as_bytes()) {
        return Ok(());
    }
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    // Beside the folder, not inside it, so the reload never sees a partial file.
    let temp = directory.with_extension(format!("tmp-{}-{suffix}", std::process::id()));
    fs::write(&temp, OPENCODE_PLUGIN_SOURCE.as_bytes())?;
    fs::rename(temp, index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spec() -> OpenCodeProjectionSpec {
        OpenCodeProjectionSpec::new(
            OpenCodeRole::Worker,
            "worker-1",
            "cas-session-1",
            "/tmp/cas-root",
            "/tmp/worktree",
            "/tmp/cas-root/opencode/cassy-opencode-plugin",
        )
        .with_model("local/qwen3.8-max")
        .with_variant("xhigh")
    }

    #[test]
    fn projection_config_is_deterministic_and_contains_both_primary_agents() {
        let first = render_opencode_config(&spec());
        let second = render_opencode_config(&spec());
        assert_eq!(first, second, "projection is deterministic");
        let json: Value = serde_json::from_str(&first).expect("valid OPENCODE_CONFIG_CONTENT");
        // cas-2aef: structure, not prompt text. The prompt wording belongs to
        // the worker and supervisor contracts and is tested there.
        let permissions = serde_json::json!({
            "bash": "allow", "edit": "allow", "external_directory": "deny", "glob": "allow",
            "grep": "allow", "question": "deny", "read": "allow"
        });
        // A worker's listing is scoped; the supervisor keeps the full catalog.
        let mut worker_permissions = json["agent"]["cassy-worker"]["permission"].clone();
        assert_eq!(worker_permissions["skill"]["*"], "deny");
        worker_permissions.as_object_mut().unwrap().remove("skill");
        assert_eq!(worker_permissions, permissions, "worker permissions");
        for agent in ["cassy-worker", "cassy-supervisor"] {
            assert_eq!(json["agent"][agent]["mode"], "primary", "{agent} mode");
            assert_eq!(
                json["agent"][agent]["model"], "local/qwen3.8-max",
                "{agent} model"
            );
            assert_eq!(json["agent"][agent]["variant"], "xhigh", "{agent} variant");
            if agent == "cassy-supervisor" {
                assert_eq!(json["agent"][agent]["permission"], permissions, "{agent} permissions");
            }
            assert!(
                !json["agent"][agent]["prompt"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty(),
                "{agent} prompt"
            );
        }
        assert_eq!(
            json.as_object().map(|object| object.len()),
            Some(3),
            "agent, mcp and plugins only"
        );
        assert_eq!(
            json["mcp"]["cas"]["command"],
            serde_json::json!(["cas", "serve"])
        );
        assert_eq!(
            json["plugins"][0],
            "/tmp/cas-root/opencode/cassy-opencode-plugin"
        );
        let disabled = |json: &Value| json["plugins"].as_array().unwrap().contains(&"-opencode.tool.subagent".into());
        assert!(disabled(&json), "a worker starts no subagents");
        let lead = OpenCodeProjectionSpec { role: OpenCodeRole::Supervisor, ..spec() };
        assert!(!disabled(&serde_json::from_str(&render_opencode_config(&lead)).unwrap()));
        assert!(
            json["agent"]["cassy-worker"]["prompt"]
                .as_str()
                .unwrap()
                .contains("cas_task")
        );
    }

    #[test]
    fn projection_merge_preserves_hosted_provider_and_adds_live_plugin() {
        let base = serde_json::json!({
            "agent": {"cassy-worker": {"mode": "primary"}, "title": {"model": "local/qwen3.8-max"}},
            "compaction": {"background": false},
            "mcp": {"cas": {"type": "local", "command": ["cas", "serve"]}},
            "provider": {
                "qwencloud": {
                    "options": {
                        "baseURL": "https://token-plan.example/v1",
                        "apiKey": "{env:QWENCLOUD_TOKEN_PLAN_API_KEY}"
                    }
                }
            }
        })
        .to_string();
        let merged = merge_opencode_projection(&base, &spec()).unwrap();
        let json: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(
            json["provider"]["qwencloud"]["options"]["baseURL"],
            "https://token-plan.example/v1"
        );
        assert_eq!(
            json["provider"]["qwencloud"]["options"]["apiKey"],
            "{env:QWENCLOUD_TOKEN_PLAN_API_KEY}"
        );
        assert_eq!(
            json["plugins"][0],
            "/tmp/cas-root/opencode/cassy-opencode-plugin"
        );
        assert_eq!(json["agent"]["title"]["model"], "local/qwen3.8-max");
        assert_eq!(json["compaction"], serde_json::json!({"background": false}));
        // #3058: the merge used to replace the launch's supervisor contract with Claude's.
        let launched = cas_pty::PtyConfig::opencode("lead", "supervisor", PathBuf::from("/tmp"), None, None, None, None, None, None);
        let launched: Value = serde_json::from_str(&launched.env.iter().find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT").unwrap().1).unwrap();
        assert_eq!(json["agent"]["cassy-supervisor"]["prompt"], launched["agent"]["cassy-supervisor"]["prompt"]);
        assert_eq!(json["mcp"]["cas"]["codemode"], false);
        assert!(
            json["agent"]["cassy-worker"]["prompt"]
                .as_str()
                .unwrap()
                .contains("cas_task")
        );
    }

    #[test]
    fn worker_spec_projection_preserves_selector_fields() {
        let worker = crate::WorkerSpec {
            name: Some("opencode-worker".to_string()),
            cli: crate::SupervisorCli::Codex,
            model: Some("local/qwen3.8-max".to_string()),
            effort: Some(crate::Effort::High),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let projection = OpenCodeProjectionSpec::from_worker_spec(
            &worker,
            OpenCodeRole::Worker,
            "cas-session-1",
            "/tmp/cas-root",
            "/tmp/worktree",
            "/tmp/cas-root/opencode/cassy-opencode-plugin",
        );
        assert_eq!(projection.name, "opencode-worker");
        assert_eq!(projection.model.as_deref(), Some("local/qwen3.8-max"));
        assert_eq!(projection.variant.as_deref(), Some("high"));
    }

    #[test]
    fn stale_signals_degrade_to_process_evidence() {
        let mut state = OpenCodeSessionState::new("cas-1", "/tmp/project");
        state.last_event_at = 10;
        assert_eq!(
            state.liveness_verdict(100, 10, true),
            OpenCodeLivenessVerdict::ProcessAliveFallback
        );
        assert_eq!(
            state.liveness_verdict(100, 10, false),
            OpenCodeLivenessVerdict::NotObserved
        );
    }

    #[test]
    fn state_round_trips_through_atomic_file() {
        let temp = std::env::temp_dir().join(format!("cas-opencode-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        let path = opencode_session_state_path(&temp, "cas-1");
        let state = OpenCodeSessionState::new("cas-1", "/tmp/project");
        assert!(!state.reload_supported, "only the live plugin advertises reconnect");
        persist_opencode_session_state(&path, &state).unwrap();
        assert_eq!(load_opencode_session_state(&path).unwrap(), state);
        let _ = fs::remove_dir_all(temp);
    }

    #[allow(dead_code)]
    fn _path_is_pathbuf(_: PathBuf) {}
}
